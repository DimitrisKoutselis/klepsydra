"""Trace a model client without LangChain: `client = klepsydra.wrap(OpenAI())` or `klepsydra.wrap(Anthropic())`.

Each chat call becomes a `generation` span (model, messages, reply, tokens; the server prices it), nested under the
span open at the time. Works for the sync and async clients of `openai` (and every OpenAI-compatible client built on
it: Azure OpenAI, Groq, Together...) and `anthropic` (also AnthropicBedrock / AnthropicVertex), streamed or not.
Only `create` calls are traced: `client.messages.stream(...)` helpers are not.
"""

from __future__ import annotations

import functools
import inspect


def _get(o, *path, default=None):
    for p in path:
        if o is None:
            return default
        o = o.get(p) if isinstance(o, dict) else getattr(o, p, None)
    return default if o is None else o


def _openai_reply(r) -> dict:
    msg = _get(r, "choices", default=[None])[0]
    msg = _get(msg, "message")
    text = _get(msg, "content")
    calls = _get(msg, "tool_calls")
    out = text if not calls else {"content": text, "tool_calls": [c.model_dump() if hasattr(c, "model_dump") else c for c in calls]}
    return {"output": out, "model": _get(r, "model"), "input_tokens": _get(r, "usage", "prompt_tokens"),
            "cached_input_tokens": _get(r, "usage", "prompt_tokens_details", "cached_tokens"),
            "output_tokens": _get(r, "usage", "completion_tokens")}


def _anthropic_tokens(u) -> dict:
    cached = _get(u, "cache_read_input_tokens") or 0
    inp = _get(u, "input_tokens")
    # Anthropic counts cache reads and writes apart from input_tokens; Klepsydra wants them inside it
    total = None if inp is None else inp + cached + (_get(u, "cache_creation_input_tokens") or 0)
    return {"input_tokens": total, "cached_input_tokens": cached or None, "output_tokens": _get(u, "output_tokens")}


def _anthropic_reply(r) -> dict:
    blocks = _get(r, "content", default=[])
    text = "".join(_get(b, "text", default="") for b in blocks if _get(b, "type") == "text")
    tools = [b.model_dump() if hasattr(b, "model_dump") else b for b in blocks if _get(b, "type") == "tool_use"]
    return {"output": {"content": text, "tool_use": tools} if tools else text, "model": _get(r, "model"), **_anthropic_tokens(_get(r, "usage"))}


class _Stream:
    """Passes chunks through and records the reply; the span is sent when the stream ends or is closed."""

    def __init__(self, inner, s, vendor):
        self._inner, self._s, self._vendor, self._parts, self._done = inner, s, vendor, [], False

    def _see(self, c):
        s = self._s
        if self._vendor == "openai":
            for ch in _get(c, "choices", default=[]):
                self._parts.append(_get(ch, "delta", "content", default=""))
            s["model"] = _get(c, "model") or s.get("model")
            if _get(c, "usage"):  # with stream_options={"include_usage": True}
                s.update({k: v for k, v in _openai_reply(c).items() if k.endswith("tokens")})
        else:
            t = _get(c, "type")
            if t == "message_start":
                m = _get(c, "message")
                s["model"] = _get(m, "model") or s.get("model")
                s.update(_anthropic_tokens(_get(m, "usage")))
            elif t == "content_block_delta":
                self._parts.append(_get(c, "delta", "text", default=""))
            elif t == "message_delta":
                s["output_tokens"] = _get(c, "usage", "output_tokens") or s.get("output_tokens")

    def _end(self, err=None):
        if not self._done:
            self._done = True
            self._s["output"] = "".join(self._parts)
            if err is not None:
                self._s["error"] = repr(err)
            from . import _emit, _now
            self._s["end_time"] = _now()
            _emit(self._s)

    def __iter__(self):
        try:
            for c in self._inner:
                self._see(c)
                yield c
        except BaseException as e:
            self._end(e)
            raise
        self._end()

    async def __aiter__(self):
        try:
            async for c in self._inner:
                self._see(c)
                yield c
        except BaseException as e:
            self._end(e)
            raise
        self._end()

    def __enter__(self):
        return self

    def __exit__(self, *a):
        self._end()
        close = getattr(self._inner, "close", None)
        return close() if close else None

    async def __aenter__(self):
        return self

    async def __aexit__(self, *a):
        self._end()
        close = getattr(self._inner, "close", None)
        if close:
            r = close()
            if inspect.isawaitable(r):
                await r

    def __getattr__(self, k):
        return getattr(self._inner, k)


def _patch(owner, vendor: str):
    from . import _current, _emit, _new_span, _now
    create = owner.create
    reply = _openai_reply if vendor == "openai" else _anthropic_reply

    def start(kwargs):
        inp = kwargs.get("messages")
        if vendor == "anthropic" and kwargs.get("system") is not None:
            inp = [{"role": "system", "content": kwargs["system"]}, *(inp or [])]
        s = _new_span(kwargs.get("model") or vendor, "generation", inp,
                      {k: v for k, v in kwargs.items() if k in ("temperature", "max_tokens", "tools", "tool_choice", "top_p")} or None,
                      _current.get())
        s["model"] = kwargs.get("model")
        return s

    def finish(s, r=None, err=None):
        if err is not None:
            s["error"] = repr(err)
        elif r is not None:
            s.update({k: v for k, v in reply(r).items() if v is not None})
        s["end_time"] = _now()
        _emit(s)

    if inspect.iscoroutinefunction(create):
        @functools.wraps(create)
        async def acreate(*args, **kwargs):
            s = start(kwargs)
            try:
                r = await create(*args, **kwargs)
            except BaseException as e:
                finish(s, err=e)
                raise
            if kwargs.get("stream"):
                return _Stream(r, s, vendor)
            finish(s, r)
            return r
        owner.create = acreate
    else:
        @functools.wraps(create)
        def screate(*args, **kwargs):
            s = start(kwargs)
            try:
                r = create(*args, **kwargs)
            except BaseException as e:
                finish(s, err=e)
                raise
            if kwargs.get("stream"):
                return _Stream(r, s, vendor)
            finish(s, r)
            return r
        owner.create = screate


def wrap(client):
    """Trace the client's chat calls; returns the same client."""
    if getattr(client, "_klepsydra_wrapped", False):
        return client
    completions = _get(client, "chat", "completions")
    messages = _get(client, "messages")
    if completions is not None and hasattr(completions, "create"):
        _patch(completions, "openai")
    elif messages is not None and hasattr(messages, "create"):
        _patch(messages, "anthropic")
    else:
        raise TypeError("klepsydra.wrap: expected an OpenAI-style client (client.chat.completions) or an Anthropic client (client.messages)")
    client._klepsydra_wrapped = True
    return client
