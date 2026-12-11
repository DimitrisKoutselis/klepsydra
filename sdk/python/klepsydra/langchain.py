"""LangChain / LangGraph callback handler. `klepsydra.init()` registers it globally; pass it in callbacks=[...] only to
set a session or user per call."""

from __future__ import annotations

import os
from contextvars import ContextVar
from typing import Any
from uuid import UUID

from langchain_core.callbacks import BaseCallbackHandler
from langchain_core.tracers.context import register_configure_hook

from . import _current, _emit, _new_span, _now

_runs: dict[UUID, dict] = {}    # open LangChain run id -> span
_hidden: dict[UUID, Any] = {}   # LangGraph internal run id -> its parent run id (internal runs are not traced)


class KlepsydraCallbackHandler(BaseCallbackHandler):
    run_inline = True  # run in the caller's context, so @observe spans and session() are visible

    def __init__(self, session_id: str | None = None, user_id: str | None = None):
        self.session_id, self.user_id = session_id, user_id

    def _start(self, run_id, parent_run_id, name, kind, input, tags=None, metadata=None, model=None):
        if tags and "langsmith:hidden" in tags:
            _hidden[run_id] = parent_run_id
            return
        while parent_run_id in _hidden:
            parent_run_id = _hidden[parent_run_id]
        parent = _runs.get(parent_run_id) if parent_run_id else None
        meta = metadata or {}
        session = None if parent else self.session_id or meta.get("session_id") or meta.get("thread_id")
        s = _new_span(name, kind, input, meta or None, parent or _current.get(),
                      session and str(session), self.user_id or meta.get("user_id"))
        if model:
            s["model"] = model
        _runs[run_id] = s

    def _end(self, run_id, output=None, error=None):
        s = _runs.pop(run_id, None)
        if s is None:
            _hidden.pop(run_id, None)
            return
        s["output"], s["end_time"] = output, _now()
        if error is not None:
            s["error"] = repr(error)
        _emit(s)

    # chains, graphs and graph nodes
    def on_chain_start(self, serialized, inputs, *, run_id, parent_run_id=None, tags=None, metadata=None, **kw):
        self._start(run_id, parent_run_id, kw.get("name") or _name(serialized, "chain"), "chain", inputs, tags, metadata)

    def on_chain_end(self, outputs, *, run_id, **kw):
        self._end(run_id, outputs)

    def on_chain_error(self, error, *, run_id, **kw):
        self._end(run_id, error=error)

    # models
    def on_chat_model_start(self, serialized, messages, *, run_id, parent_run_id=None, tags=None, metadata=None, **kw):
        self._start(run_id, parent_run_id, kw.get("name") or _name(serialized, "chat_model"), "generation",
                    messages[0] if len(messages) == 1 else messages, tags, metadata, _model(metadata, kw))

    def on_llm_start(self, serialized, prompts, *, run_id, parent_run_id=None, tags=None, metadata=None, **kw):
        self._start(run_id, parent_run_id, kw.get("name") or _name(serialized, "llm"), "generation",
                    prompts[0] if len(prompts) == 1 else prompts, tags, metadata, _model(metadata, kw))

    def on_llm_end(self, response, *, run_id, **kw):
        s = _runs.get(run_id)
        if s is not None:
            gen = response.generations[0][0] if response.generations and response.generations[0] else None
            msg = getattr(gen, "message", None)
            usage = getattr(msg, "usage_metadata", None) or {}
            legacy = (response.llm_output or {}).get("token_usage") or {}
            s["input_tokens"] = usage.get("input_tokens", legacy.get("prompt_tokens"))
            s["output_tokens"] = usage.get("output_tokens", legacy.get("completion_tokens"))
            # tokens read from the provider's prompt cache (part of input_tokens), priced at the cached rate
            cached = (usage.get("input_token_details") or {}).get("cache_read")
            if cached is None:
                cached = (legacy.get("prompt_tokens_details") or {}).get("cached_tokens")
            if cached:
                s["cached_input_tokens"] = cached
            # the model the provider reports (often a dated snapshot) beats the requested one
            s["model"] = (getattr(msg, "response_metadata", None) or {}).get("model_name") \
                or (response.llm_output or {}).get("model_name") or s.get("model")
            self._end(run_id, msg if msg is not None else getattr(gen, "text", None))
        else:
            self._end(run_id)

    def on_llm_error(self, error, *, run_id, **kw):
        self._end(run_id, error=error)

    # tools and retrievers
    def on_tool_start(self, serialized, input_str, *, run_id, parent_run_id=None, tags=None, metadata=None, inputs=None, **kw):
        self._start(run_id, parent_run_id, kw.get("name") or _name(serialized, "tool"), "tool", inputs or input_str, tags, metadata)

    def on_tool_end(self, output, *, run_id, **kw):
        self._end(run_id, output)

    def on_tool_error(self, error, *, run_id, **kw):
        self._end(run_id, error=error)

    def on_retriever_start(self, serialized, query, *, run_id, parent_run_id=None, tags=None, metadata=None, **kw):
        self._start(run_id, parent_run_id, kw.get("name") or _name(serialized, "retriever"), "retriever", query, tags, metadata)

    def on_retriever_end(self, documents, *, run_id, **kw):
        self._end(run_id, documents)

    def on_retriever_error(self, error, *, run_id, **kw):
        self._end(run_id, error=error)


def _name(serialized, fallback: str) -> str:
    if not serialized:
        return fallback
    return serialized.get("name") or (serialized.get("id") or [fallback])[-1]


def _model(metadata, kw) -> str | None:
    params = kw.get("invocation_params") or {}
    return (metadata or {}).get("ls_model_name") or params.get("model") or params.get("model_name") \
        or params.get("deployment_name")


_handler_var: ContextVar = ContextVar("klepsydra_langchain_handler", default=None)
_registered = False


def instrument() -> None:
    """Attach KlepsydraCallbackHandler to every LangChain / LangGraph run in this process."""
    global _registered
    if not _registered:
        register_configure_hook(_handler_var, True, KlepsydraCallbackHandler, "KLEPSYDRA_TRACING")
        _registered = True
    os.environ["KLEPSYDRA_TRACING"] = "true"
