"""Klepsydra SDK: trace LangChain / LangGraph apps and your own functions, fetch prompts, run experiments.

    import klepsydra
    klepsydra.init()                 # reads KLEPSYDRA_HOST and KLEPSYDRA_API_KEY; auto-traces every LangChain/LangGraph run and sends the app's logs

    @klepsydra.observe
    def answer(q): ...

    with klepsydra.session("chat-42", user_id="u1"):
        graph.invoke(...)         # a LangGraph thread_id is used as the session automatically
"""

from __future__ import annotations

import asyncio
import atexit
import contextvars
import dataclasses
import functools
import inspect
import json
import logging
import os
import queue
import re
import sys
import threading
import time
import urllib.error
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from datetime import datetime, timezone
from urllib.parse import quote, urlencode
from uuid import uuid4

__all__ = [
    "init", "observe", "span", "session", "flush", "get_prompt", "create_prompt", "Prompt",
    "create_dataset", "add_dataset_items", "run_experiment", "exact_match", "contains", "llm_judge", "KlepsydraError",
    "LogHandler", "score", "current_trace_id", "wrap",
]

log = logging.getLogger("klepsydra")
_cfg: dict = {"host": None, "key": None}
_queue: queue.Queue = queue.Queue(maxsize=100_000)
_log_queue: queue.Queue = queue.Queue(maxsize=100_000)
_worker_started = False
_lock = threading.Lock()

# The span currently open in this context, and the session set by `session()`.
_current: contextvars.ContextVar[dict | None] = contextvars.ContextVar("klepsydra_span", default=None)
_session: contextvars.ContextVar[tuple | None] = contextvars.ContextVar("klepsydra_session", default=None)


class KlepsydraError(RuntimeError):
    pass


def init(host: str | None = None, api_key: str | None = None, langchain: bool = True,
         logs: bool | int | str | None = None, service: str | None = None) -> None:
    """Configure the client. With langchain=True every LangChain/LangGraph run is traced, no callbacks needed.

    It also sends the app's logs: every `logging` record at INFO and up, Python warnings, and uncaught exceptions
    (main thread and other threads), tagged with `service` (default: $OTEL_SERVICE_NAME, else the script name).
    logs=False (or KLEPSYDRA_LOGS=false) turns that off; a level (logging.DEBUG, "DEBUG") changes the threshold."""
    global _worker_started
    key = api_key or os.environ.get("KLEPSYDRA_API_KEY")
    if not key:
        raise KlepsydraError("pass api_key or set KLEPSYDRA_API_KEY")
    _cfg["host"] = (host or os.environ.get("KLEPSYDRA_HOST", "http://127.0.0.1:3000")).rstrip("/")
    _cfg["key"] = key
    with _lock:
        if not _worker_started:
            threading.Thread(target=_worker, args=(_queue, "/v1/ingest", "spans"), name="klepsydra-sender", daemon=True).start()
            threading.Thread(target=_worker, args=(_log_queue, "/v1/logs", "logs"), name="klepsydra-log-sender", daemon=True).start()
            atexit.register(flush)
            _worker_started = True
    level = _log_level(os.environ.get("KLEPSYDRA_LOGS", "true") if logs is None else logs)
    if level is not None and not any(isinstance(h, LogHandler) for h in logging.getLogger().handlers):
        _capture_logs(LogHandler(service=service, level=level))
    if langchain:
        try:
            from .langchain import instrument
        except ImportError:
            return  # langchain-core not installed: nothing to instrument
        instrument()


def _log_level(v) -> int | None:
    """None when logs are off, else the lowest level sent."""
    if v is True:
        return logging.INFO
    if v is False:
        return None
    if isinstance(v, int):
        return v
    s = str(v).strip().upper()
    if s in ("", "0", "FALSE", "OFF", "NO"):
        return None
    if s in ("1", "TRUE", "ON", "YES"):
        return logging.INFO
    level = logging.getLevelName(s)
    if not isinstance(level, int):
        raise KlepsydraError(f"logs: unknown level {v!r}")
    return level


def _capture_logs(handler: LogHandler) -> None:
    root = logging.getLogger()
    # lowering the root level must not make the app's own console handlers print more than before
    shown = root.getEffectiveLevel()
    for h in root.handlers:
        if h.level == logging.NOTSET:
            h.setLevel(shown)
    root.addHandler(handler)
    if handler.level < shown:
        root.setLevel(handler.level)
    logging.captureWarnings(True)  # warnings.warn(...) arrive as WARNING records of "py.warnings"

    crash = logging.getLogger("uncaught")
    crash.propagate = False  # Python prints the traceback itself; send it only to Klepsydra
    crash.addHandler(handler)
    prev_sys, prev_thread = sys.excepthook, threading.excepthook

    def on_crash(kind, value, tb):
        if not issubclass(kind, KeyboardInterrupt):
            crash.critical("uncaught %s: %s", kind.__name__, value, exc_info=(kind, value, tb))
        prev_sys(kind, value, tb)

    def on_thread_crash(args):
        if args.exc_type is not SystemExit:
            crash.critical("uncaught %s in thread %s: %s", args.exc_type.__name__,
                           getattr(args.thread, "name", "?"), args.exc_value,
                           exc_info=(args.exc_type, args.exc_value, args.exc_traceback))
        prev_thread(args)

    sys.excepthook, threading.excepthook = on_crash, on_thread_crash


def _ensure() -> None:
    if not _cfg["key"]:
        init()


# ---------- transport ----------

def _request(method: str, path: str, body=None):
    _ensure()
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(
        _cfg["host"] + path, data=data, method=method,
        headers={"Authorization": "Bearer " + _cfg["key"], "Content-Type": "application/json"},
    )
    try:
        with urllib.request.urlopen(req, timeout=30) as r:
            return json.loads(r.read() or b"null")
    except urllib.error.HTTPError as e:
        try:
            msg = json.loads(e.read()).get("error")
        except Exception:
            msg = e.reason
        raise KlepsydraError(f"{method} {path}: {e.code} {msg}") from None


def _worker(q: queue.Queue, path: str, field: str) -> None:
    while True:
        batch = [q.get()]
        deadline = time.monotonic() + 0.5
        while len(batch) < 500:
            try:
                batch.append(q.get(timeout=max(0.0, deadline - time.monotonic())))
            except queue.Empty:
                break
        for attempt in (1, 2):
            try:
                _request("POST", path, {field: batch})
                break
            except Exception as e:  # tracing must never break the app: log and drop
                if attempt == 2:
                    log.warning("klepsydra: dropped %d %s: %s", len(batch), field, e)
                else:
                    time.sleep(1)
        for _ in batch:
            q.task_done()


def flush() -> None:
    """Block until every finished span and log record has been sent."""
    if _worker_started:
        _queue.join()
        _log_queue.join()


class LogHandler(logging.Handler):
    """A `logging` handler that sends records to Klepsydra in batches, in the background.

    A record logged inside a traced span carries that trace, so it links to the trace in the UI. Never blocks the app:
    when the queue is full the record is dropped."""

    _skip = ("klepsydra", "urllib3", "urllib.request")

    def __init__(self, service: str | None = None, level: int = logging.NOTSET):
        super().__init__(level)
        self.service = service or os.environ.get("OTEL_SERVICE_NAME") or os.path.splitext(os.path.basename(sys.argv[0] or "python"))[0]

    def emit(self, record: logging.LogRecord) -> None:
        if record.name.startswith(self._skip):
            return  # our own transport logs would loop
        try:
            _ensure()
            message = record.getMessage()
            if record.exc_info:
                message += "\n" + logging.Formatter().formatException(record.exc_info)
            attrs = {"logger": record.name, "file": record.pathname, "line": record.lineno, "function": record.funcName}
            attrs.update({k: _clean(v) for k, v in record.__dict__.items() if k not in _RECORD_FIELDS})
            entry = {"ts": record.created, "level": record.levelname, "service": self.service, "message": message, "attributes": attrs}
            cur = _current.get()
            if cur:
                entry["trace_id"], entry["span_id"] = cur["trace_id"], cur["id"]
            _log_queue.put_nowait(entry)
        except queue.Full:
            pass
        except Exception:
            self.handleError(record)


# attributes every LogRecord has; anything else came from `extra=`
_RECORD_FIELDS = set(vars(logging.LogRecord("", 0, "", 0, "", (), None))) | {"message", "asctime", "taskName"}


def _default(o):
    try:
        if hasattr(o, "model_dump"):
            return o.model_dump(exclude_none=True)
        if dataclasses.is_dataclass(o) and not isinstance(o, type):
            return dataclasses.asdict(o)
    except Exception:
        pass
    if isinstance(o, (set, frozenset, tuple)):
        return list(o)
    return repr(o)


def _clean(v):
    """Make any value JSON-safe now, so later mutation of the object does not change what was traced."""
    try:
        return json.loads(json.dumps(v, default=_default))
    except Exception:
        return repr(v)


def _now() -> str:
    return datetime.now(timezone.utc).isoformat()


def _emit(s: dict) -> None:
    for k in ("input", "output", "metadata"):
        if s.get(k) is not None:
            s[k] = _clean(s[k])
    try:
        _queue.put_nowait(s)
    except queue.Full:
        log.warning("klepsydra: queue full, span dropped")


# ---------- spans ----------

def _new_span(name: str, kind: str, input=None, metadata=None, parent: dict | None = None,
              session_id: str | None = None, user_id: str | None = None) -> dict:
    sess, uid = _session.get() or (None, None)
    return {
        "id": str(uuid4()),
        "trace_id": parent["trace_id"] if parent else str(uuid4()),
        "parent_id": parent["id"] if parent else None,
        "session_id": session_id or (parent or {}).get("session_id") or sess,
        "user_id": user_id or (parent or {}).get("user_id") or uid,
        "kind": kind, "name": name, "input": input, "metadata": metadata, "start_time": _now(),
    }


@contextmanager
def span(name: str, kind: str = "span", input=None, metadata=None, session_id=None, user_id=None):
    """Open a span; nested spans and LangChain runs inside it become its children.

    The yielded dict is the span: set s["output"], s["model"], s["input_tokens"], s["cached_input_tokens"],
    s["output_tokens"] or s["cost"] on it.
    """
    s = _new_span(name, kind, input, metadata, _current.get(), session_id, user_id)
    token = _current.set(s)
    try:
        yield s
    except BaseException as e:
        s["error"] = repr(e)
        raise
    finally:
        _current.reset(token)
        s["end_time"] = _now()
        _emit(s)


def observe(fn=None, *, name: str | None = None, kind: str = "span"):
    """Decorator: trace a function's arguments, return value, errors and duration. Use @observe or @observe(name=...)."""
    def deco(f):
        label = name or f.__qualname__
        sig = inspect.signature(f)

        def capture(args, kwargs):
            try:
                bound = sig.bind_partial(*args, **kwargs).arguments
                return {k: v for k, v in bound.items() if k not in ("self", "cls")}
            except TypeError:
                return {"args": args, "kwargs": kwargs}

        if inspect.iscoroutinefunction(f):
            @functools.wraps(f)
            async def awrapper(*args, **kwargs):
                with span(label, kind, capture(args, kwargs)) as s:
                    s["output"] = await f(*args, **kwargs)
                    return s["output"]
            return awrapper

        @functools.wraps(f)
        def wrapper(*args, **kwargs):
            with span(label, kind, capture(args, kwargs)) as s:
                s["output"] = f(*args, **kwargs)
                return s["output"]
        return wrapper

    return deco(fn) if fn else deco


@contextmanager
def session(session_id: str, user_id: str | None = None):
    """Group every trace started inside this block under one session."""
    token = _session.set((session_id, user_id))
    try:
        yield
    finally:
        _session.reset(token)


def current_trace_id() -> str | None:
    """The id of the trace being recorded in this context, to score it later (say, when the user votes)."""
    cur = _current.get()
    return cur["trace_id"] if cur else None


def score(name: str, value: float | bool, trace_id: str | None = None, comment: str | None = None,
          span_id: str | None = None, id: str | None = None) -> str:
    """Score a trace: user feedback, a reviewer's grade, your own check. Returns the score id.

    trace_id defaults to the trace being recorded in this context. Pass the id of an earlier score to replace it.

        klepsydra.score("thumbs_up", True, trace_id=tid, comment="exactly what I needed")
    """
    trace_id = trace_id or current_trace_id()
    if not trace_id:
        raise KlepsydraError("score: no trace_id given and no trace is being recorded here")
    body = {"trace_id": trace_id, "name": name, "value": value, "comment": comment, "span_id": span_id, "id": id}
    return _request("POST", "/v1/scores", {k: v for k, v in body.items() if v is not None})["id"]


# ---------- prompts ----------

class Prompt:
    def __init__(self, d: dict):
        self.name, self.version = d["name"], d["version"]
        self.template, self.config, self.labels = d["template"], d.get("config") or {}, d.get("labels") or []

    def compile(self, **variables):
        """Fill {{variables}}. Returns a string, or a list of chat messages for a chat prompt."""
        def sub(text: str) -> str:
            return re.sub(r"\{\{\s*(\w+)\s*\}\}",
                          lambda m: str(variables[m.group(1)]) if m.group(1) in variables else m.group(0), text)
        if isinstance(self.template, str):
            return sub(self.template)
        return [{**m, "content": sub(m["content"])} if isinstance(m.get("content"), str) else m for m in self.template]

    def to_langchain(self):
        """A LangChain PromptTemplate / ChatPromptTemplate using the same {{variables}}."""
        from langchain_core.prompts import ChatPromptTemplate, PromptTemplate
        if isinstance(self.template, str):
            return PromptTemplate.from_template(self.template, template_format="mustache")
        return ChatPromptTemplate.from_messages([(m["role"], m["content"]) for m in self.template], template_format="mustache")

    def __repr__(self):
        return f"Prompt({self.name!r}, v{self.version}, labels={self.labels})"


_prompt_cache: dict = {}


def get_prompt(name: str, label: str | None = None, version: int | None = None, cache_ttl: float = 60) -> Prompt:
    """Fetch a prompt by label or version (default: latest). Cached; serves the stale copy if the server is down."""
    key = (name, label, version)
    hit = _prompt_cache.get(key)
    if hit and time.monotonic() - hit[0] < cache_ttl:
        return hit[1]
    params = urlencode({k: v for k, v in (("label", label), ("version", version)) if v is not None})
    try:
        p = Prompt(_request("GET", f"/v1/prompts/{quote(name, safe='')}" + (f"?{params}" if params else "")))
    except Exception:
        if hit:
            log.warning("klepsydra: serving cached prompt %s", name)
            return hit[1]
        raise
    _prompt_cache[key] = (time.monotonic(), p)
    return p


def create_prompt(name: str, template, config: dict | None = None, labels: list[str] = ()) -> Prompt:
    """Store a new version. template: a string, or a list of {"role", "content"} messages; use {{var}} placeholders."""
    return Prompt(_request("POST", "/v1/prompts", {"name": name, "template": template, "config": config, "labels": list(labels)}))


# ---------- datasets & experiments ----------

def create_dataset(name: str, items: list[dict] = (), description: str | None = None) -> dict:
    """items: [{"input": ..., "expected_output": ..., "metadata": ...}]"""
    ds = _request("POST", "/v1/datasets", {"name": name, "description": description})
    if items:
        add_dataset_items(name, items)
    return ds


def add_dataset_items(name: str, items: list[dict]) -> int:
    return _request("POST", f"/v1/datasets/{quote(name, safe='')}/items", {"items": _clean(list(items))})["added"]


def run_experiment(dataset: str, task, evaluators=(), name: str | None = None, metadata: dict | None = None,
                   concurrency: int = 4) -> dict:
    """Run task(input) on every dataset item, trace each call, score it, and return the run summary.

    An evaluator is evaluator(input, output, expected_output) -> number | bool | {"metric": number}.
    The task may be async (an async def, or a function returning an awaitable): each call then runs in its own event loop.
    """
    ds_path = f"/v1/datasets/{quote(dataset, safe='')}"
    ds = _request("GET", ds_path)
    name = name or f"{getattr(task, '__name__', 'run')}-{time.strftime('%Y%m%d-%H%M%S')}"
    run = _request("POST", ds_path + "/runs", {"name": name, "metadata": metadata})

    def one(item):
        out = None
        with span(f"experiment:{name}", input=item["input"],
                  metadata={"dataset": dataset, "run": name, "item_id": item["id"]}) as s:
            try:
                out = task(item["input"])
                if inspect.isawaitable(out):
                    out = asyncio.run(_wait(out))  # worker threads have no running loop, so this is safe
                s["output"] = out
            except Exception as e:
                s["error"] = repr(e)
        scores = {}
        for ev in evaluators:
            try:
                r = ev(item["input"], out, item.get("expected_output"))
            except Exception as e:
                log.warning("klepsydra: evaluator %s failed: %s", getattr(ev, "__name__", ev), e)
                continue
            if isinstance(r, dict):
                scores.update({k: float(v) for k, v in r.items()})
            elif r is not None:
                scores[getattr(ev, "__name__", "score")] = float(r)
        _request("POST", f"/v1/runs/{run['id']}/items",
                 {"item_id": item["id"], "trace_id": s["trace_id"], "output": _clean(out), "scores": scores})

    with ThreadPoolExecutor(max(1, concurrency)) as ex:
        list(ex.map(one, ds["items"]))
    flush()  # cost and latency in the summary come from the traces
    return next(r for r in _request("GET", ds_path + "/runs") if r["id"] == run["id"])


async def _wait(awaitable):
    return await awaitable


# ---------- built-in evaluators (the same scorers the server uses for experiments run from the UI) ----------

def _text(v) -> str:
    return v if isinstance(v, str) else json.dumps(v, ensure_ascii=False)


def exact_match(input, output, expected):
    """1 when the output equals the expected output (surrounding whitespace ignored); skipped without one."""
    return None if expected is None else float(_text(output).strip() == _text(expected).strip())


def contains(input, output, expected):
    """1 when the output contains the expected output, case-insensitive; skipped without one."""
    return None if expected is None else float(_text(expected).strip().lower() in _text(output).lower())


def llm_judge(criteria: str | None = None, model: str | None = None):
    """An evaluator that has the server's model grade each output from 0 to 1 (see LLM_BASE_URL in the README).

    run_experiment("qa", task, [exact_match, llm_judge("Is it polite and correct?")])
    """
    def llm_judge(input, output, expected):
        return _request("POST", "/v1/judge", {"input": _clean(input), "output": _clean(output),
                                              "expected_output": _clean(expected), "model": model,
                                              "criteria": criteria})["score"]
    return llm_judge


from .wrap import wrap  # noqa: E402  (after the span helpers it uses)
