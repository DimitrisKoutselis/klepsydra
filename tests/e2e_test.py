"""End-to-end check against a running server: tracing, sessions, cost, prompts, experiments, tenant isolation.

    KLEPSYDRA_HOST=http://localhost:3000 KLEPSYDRA_ADMIN_TOKEN=... python tests/e2e_test.py
Needs: pip install -e sdk/python langgraph
"""

import json
import os
import urllib.request
from typing import TypedDict

HOST = os.environ.get("KLEPSYDRA_HOST", "http://localhost:3000")


def admin(method, path, body=None):
    req = urllib.request.Request(HOST + path, data=None if body is None else json.dumps(body).encode(), method=method,
                                 headers={"Authorization": "Bearer " + os.environ["KLEPSYDRA_ADMIN_TOKEN"],
                                          "Content-Type": "application/json"})
    return json.load(urllib.request.urlopen(req))


def admin_new_project(name):
    return admin("POST", "/admin/projects", {"name": name})["api_key"]


PROJECT = admin("POST", "/admin/projects", {"name": "e2e"})
os.environ["KLEPSYDRA_API_KEY"] = PROJECT["api_key"]

import klepsydra  # noqa: E402
from klepsydra import _request  # noqa: E402
from langchain_core.language_models import BaseChatModel  # noqa: E402
from langchain_core.messages import AIMessage  # noqa: E402
from langchain_core.outputs import ChatGeneration, ChatResult  # noqa: E402
from langchain_core.tools import tool  # noqa: E402
from langgraph.graph import END, START, StateGraph  # noqa: E402

klepsydra.init()


class FakeLLM(BaseChatModel):
    """Answers with the last message upper-cased and reports usage like a real provider."""

    @property
    def _llm_type(self):
        return "fake"

    def _generate(self, messages, stop=None, run_manager=None, **kw):
        msg = AIMessage(content=str(messages[-1].content).upper(),
                        usage_metadata={"input_tokens": 1000, "output_tokens": 500, "total_tokens": 1500},
                        response_metadata={"model_name": "gpt-4o-mini-2024-07-18"})
        return ChatResult(generations=[ChatGeneration(message=msg)])


@tool
def lookup(q: str) -> str:
    """Look something up."""
    return f"facts about {q}"


class State(TypedDict):
    question: str
    answer: str


llm = FakeLLM()
prompt = klepsydra.create_prompt("qa", [{"role": "system", "content": "Be brief."},
                                     {"role": "user", "content": "{{question}} {{facts}}"}], labels=["production"])
klepsydra.create_prompt("qa", [{"role": "user", "content": "draft {{question}}"}])  # v2, unlabeled


def answer(state: State):
    p = klepsydra.get_prompt("qa", label="production")
    facts = lookup.invoke(state["question"])
    return {"answer": llm.invoke(p.to_langchain().invoke({"question": state["question"], "facts": facts})).content}


graph = StateGraph(State).add_node("answer", answer).add_edge(START, "answer").add_edge("answer", END).compile()

# 1. LangGraph run, session from thread_id, nothing but init() wired up
graph.invoke({"question": "rust"}, config={"configurable": {"thread_id": "chat-1"}})
graph.invoke({"question": "tokio"}, config={"configurable": {"thread_id": "chat-1"}})


# 2. @observe wrapping a graph call, inside an explicit session
@klepsydra.observe
def handle(question):
    return graph.invoke({"question": question})["answer"]


with klepsydra.session("chat-2", user_id="u1"):
    assert handle("axum") == "AXUM FACTS ABOUT AXUM"
klepsydra.flush()

sessions = {s["session_id"]: s for s in _request("GET", "/v1/sessions")}
assert sessions["chat-1"]["traces"] == 2, sessions
assert sessions["chat-2"]["traces"] == 1, sessions
# gpt-4o-mini: 1000 * 0.15/1M + 500 * 0.6/1M = 0.00045 per call
assert abs(sessions["chat-1"]["cost"] - 0.0009) < 1e-9, sessions["chat-1"]

traces = _request("GET", "/v1/traces?session_id=chat-2")
assert len(traces) == 1 and traces[0]["name"] == "handle", traces
spans = _request("GET", f"/v1/traces/{traces[0]['trace_id']}")["spans"]
kinds = sorted(s["kind"] for s in spans)
assert "generation" in kinds and "tool" in kinds and "chain" in kinds, kinds
gen = next(s for s in spans if s["kind"] == "generation")
assert gen["model"] == "gpt-4o-mini-2024-07-18" and gen["input_tokens"] == 1000, gen
assert all(s["session_id"] == "chat-2" and s["user_id"] == "u1" for s in spans), spans
by_id = {s["id"]: s for s in spans}
assert all(s["parent_id"] in by_id for s in spans if s["parent_id"]), "orphan span"
assert "Be brief." in json.dumps(gen["input"]), gen["input"]

# 3. prompt labels: production stays on v1, moving it to v2 removes it from v1
assert klepsydra.get_prompt("qa", label="production").version == 1
assert klepsydra.get_prompt("qa", cache_ttl=0).version == 2
_request("POST", "/v1/prompts/qa/labels", {"version": 2, "labels": ["production"]})
assert klepsydra.get_prompt("qa", label="production", cache_ttl=0).version == 2
assert _request("GET", "/v1/prompts")[0]["labels"] == {"production": 2}

# 4. dataset + experiment
klepsydra.create_dataset("capitals", [{"input": "paris", "expected_output": "PARIS"},
                                   {"input": "rome", "expected_output": "ROME"},
                                   {"input": "oslo", "expected_output": "nope"}])


def exact(inp, out, expected):
    return out == expected


summary = klepsydra.run_experiment("capitals", lambda q: llm.invoke(q).content, [exact], name="upper-v1")
assert summary["items"] == 3 and abs(summary["avg_scores"]["exact"] - 2 / 3) < 1e-9, summary
assert abs(summary["cost"] - 3 * 0.00045) < 1e-9, summary

# 6. system prompts are captured into the registry, named by LangGraph node, versioned only when they change.
#    "Be brief." above came from the qa prompt, so it was not captured again.
assert [p["name"] for p in _request("GET", "/v1/prompts")] == ["qa"]
from langchain_core.messages import HumanMessage, SystemMessage  # noqa: E402

sys_prompt = {"text": "You are a pirate."}
pirate = StateGraph(State).add_node("pirate", lambda s: {"answer": llm.invoke(
    [SystemMessage(sys_prompt["text"]), HumanMessage(s["question"])]).content}) \
    .add_edge(START, "pirate").add_edge("pirate", END).compile()
for q in ("hi", "hello"):  # same system prompt twice: one version
    pirate.invoke({"question": q})
sys_prompt["text"] = "You are a polite pirate."
pirate.invoke({"question": "ahoy"})
klepsydra.flush()
versions = _request("GET", "/v1/prompts/pirate/versions")
assert [(v["version"], v["template"][0]["content"]) for v in versions] == [
    (2, "You are a polite pirate."), (1, "You are a pirate.")], versions
assert versions[0]["config"]["source"] == "trace" and versions[0]["config"]["trace_id"], versions[0]

# 7. built-in evaluators, and experiments the server runs itself (needs LLM_BASE_URL, e.g. tests/mock_llm.py)
assert klepsydra.exact_match(None, " PARIS\n", "PARIS") == 1.0 and klepsydra.exact_match(None, "x", None) is None
assert klepsydra.contains(None, "It is Paris.", "paris") == 1.0 and klepsydra.contains(None, "Rome", "paris") == 0.0
if _request("GET", "/v1/llm")["configured"]:
    import time  # noqa: E402

    assert klepsydra.llm_judge(model="mock-model")("q", "THE ANSWER IS PARIS", "paris") == 1.0
    klepsydra.create_prompt("capital", [{"role": "system", "content": "Answer with the city only."},
                                     {"role": "user", "content": "{{country}}"}])
    klepsydra.create_dataset("countries", [{"input": "paris", "expected_output": "PARIS"},
                                        {"input": {"country": "rome"}, "expected_output": "ROME"},
                                        {"input": "oslo", "expected_output": "nope"}])
    run = _request("POST", "/v1/datasets/countries/experiments",
                   {"prompt": "capital", "model": "mock-model", "scorers": ["exact_match", "contains", "llm_judge"]})
    assert run["metadata"]["status"] == "running", run
    for _ in range(60):
        run = _request("GET", f"/v1/runs/{run['id']}")
        if run["metadata"]["status"] == "done":
            break
        time.sleep(0.5)
    assert run["metadata"] == {**run["metadata"], "status": "done", "errors": 0, "total": 3}, run["metadata"]
    scores = sorted((i["output"], i["scores"]["exact_match"], i["scores"]["llm_judge"]) for i in run["items"])
    assert scores == [("OSLO", 0.0, 0.0), ("PARIS", 1.0, 1.0), ("ROME", 1.0, 1.0)], scores
    spans = _request("GET", f"/v1/traces/{run['items'][0]['trace_id']}")["spans"]
    assert sorted(s["name"] for s in spans) == ["capital", "experiment:" + run["name"], "llm_judge"], spans
    gen = next(s for s in spans if s["name"] == "capital")
    assert gen["model"] == "mock-model" and gen["input_tokens"] == 10, gen
    bad = urllib.request.Request(HOST + "/v1/datasets/countries/experiments", method="POST",
                                 data=json.dumps({"prompt": "capital", "scorers": ["bleu"]}).encode(),
                                 headers={"Authorization": "Bearer " + os.environ["KLEPSYDRA_API_KEY"],
                                          "Content-Type": "application/json"})
    try:
        urllib.request.urlopen(bad)
        raise AssertionError("unknown scorer accepted")
    except urllib.error.HTTPError as e:
        assert e.code == 400
else:
    print("skipped server-side experiments: no LLM_BASE_URL on the server")

# 8. cached input tokens are priced at the cached rate. gpt-5-mini: input 0.25, cached 0.025, output 2 per 1M.
class CachedLLM(FakeLLM):
    def _generate(self, messages, stop=None, run_manager=None, **kw):
        msg = AIMessage(content="ok", usage_metadata={"input_tokens": 1000, "output_tokens": 500, "total_tokens": 1500,
                                                      "input_token_details": {"cache_read": 800}},
                        response_metadata={"model_name": "gpt-5-mini-2025-08-07"})
        return ChatResult(generations=[ChatGeneration(message=msg)])


with klepsydra.span("cached") as root:
    CachedLLM().invoke("hi")
klepsydra.flush()
spans = _request("GET", f"/v1/traces/{root['trace_id']}")["spans"]
gen = next(s for s in spans if s["kind"] == "generation")
assert gen["cached_input_tokens"] == 800, gen
assert abs(gen["cost"] - (200 * 0.25 + 800 * 0.025 + 500 * 2) / 1e6) < 1e-12, gen

# 9. scores: from the SDK, replace by id, shown on the trace and in the list
sid = klepsydra.score("thumbs_up", True, trace_id=root["trace_id"], comment="nice")
klepsydra.score("thumbs_up", 0, trace_id=root["trace_id"], id=sid)  # the user changed their mind
with klepsydra.span("scored-inside"):
    inside = klepsydra.score("check", 0.5)
got = _request("GET", f"/v1/traces/{root['trace_id']}")["scores"]
assert [(x["name"], x["value"], x["source"]) for x in got] == [("thumbs_up", 0.0, "api")], got
listed = {t["trace_id"]: t for t in _request("GET", "/v1/traces?limit=10")}
assert listed[root["trace_id"]]["scores"] == {"thumbs_up": 0.0}, listed[root["trace_id"]]
_request("DELETE", f"/v1/scores/{sid}")
assert _request("GET", f"/v1/traces/{root['trace_id']}")["scores"] == []
try:
    _request("POST", "/v1/scores", {"trace_id": root["trace_id"], "name": "x", "value": "high"})
    raise AssertionError("non-numeric score accepted")
except klepsydra.KlepsydraError as e:
    assert " 400 " in str(e), e

# 10. OpenTelemetry traces over OTLP/HTTP JSON, GenAI conventions
otlp = {"resourceSpans": [{"resource": {"attributes": [{"key": "service.name", "value": {"stringValue": "node-bot"}}]},
        "scopeSpans": [{"spans": [
            {"traceId": "0af7651916cd43dd8448eb211c80319c", "spanId": "b7ad6b7169203331", "name": "chat gpt-5-mini",
             "startTimeUnixNano": "1700000000000000000", "endTimeUnixNano": "1700000002000000000",
             "attributes": [{"key": "gen_ai.operation.name", "value": {"stringValue": "chat"}},
                            {"key": "gen_ai.request.model", "value": {"stringValue": "gpt-5-mini"}},
                            {"key": "gen_ai.usage.input_tokens", "value": {"intValue": "1000"}},
                            {"key": "gen_ai.usage.output_tokens", "value": {"intValue": "500"}},
                            {"key": "session.id", "value": {"stringValue": "otel-1"}}]}]}]}]}
assert _request("POST", "/v1/traces", otlp) == {"ingested": 1}
t = _request("GET", "/v1/traces/0af76519-16cd-43dd-8448-eb211c80319c")["spans"][0]
assert (t["kind"], t["model"], t["session_id"], t["metadata"]["service"]) == ("generation", "gpt-5-mini", "otel-1", "node-bot"), t
assert abs(t["cost"] - (1000 * 0.25 + 500 * 2) / 1e6) < 1e-12, t

# 11. async tasks in run_experiment
async def shout(q):
    return (await llm.ainvoke(q)).content


summary = klepsydra.run_experiment("capitals", shout, [exact], name="upper-async")
assert summary["items"] == 3 and abs(summary["avg_scores"]["exact"] - 2 / 3) < 1e-9, summary

# 12. recompute stored costs after a price change (a ClickHouse mutation: poll)
import time  # noqa: E402

_request("POST", "/v1/models", {"model": "gpt-5-mini", "input_per_mtok": 1, "output_per_mtok": 1})
_request("POST", "/v1/models/recompute", {})
for _ in range(40):
    gen = next(s for s in _request("GET", f"/v1/traces/{root['trace_id']}")["spans"] if s["kind"] == "generation")
    if abs(gen["cost"] - 1500 / 1e6) < 1e-12:
        break
    time.sleep(0.5)
assert abs(gen["cost"] - 1500 / 1e6) < 1e-12, gen  # no cached rate on the new price: cached tokens at the input rate

# 13. project settings, online judge (with the mock model) and retention
pid = PROJECT["project_id"]
settings = admin("PUT", f"/admin/projects/{pid}", {"retention_days": 3650, "judge_sample_rate": 1, "judge_model": "mock-model"})
assert (settings["retention_days"], settings["judge_sample_rate"]) == (3650, 1), settings
if _request("GET", "/v1/llm")["configured"]:
    with klepsydra.span("judged", input="paris") as judged:
        judged["output"] = "THE ANSWER IS PARIS"
    klepsydra.flush()
    for _ in range(40):
        got = _request("GET", f"/v1/traces/{judged['trace_id']}")["scores"]
        if got:
            break
        time.sleep(0.5)
    assert [(x["name"], x["source"]) for x in got] == [("llm_judge", "judge")], got
admin("PUT", f"/admin/projects/{pid}", {"retention_days": None, "judge_sample_rate": 0})

# 14. API keys: listed by prefix, and a revoked key stops working at once
keys = admin("GET", f"/admin/projects/{pid}/keys")
assert len(keys) == 1 and os.environ["KLEPSYDRA_API_KEY"].startswith(keys[0]["prefix"]), keys
spare = admin("POST", f"/admin/projects/{pid}/keys")["api_key"]
spare_req = urllib.request.Request(HOST + "/v1/prompts", headers={"Authorization": "Bearer " + spare})
urllib.request.urlopen(spare_req)  # works, and is now cached
spare_id = next(k["id"] for k in admin("GET", f"/admin/projects/{pid}/keys") if spare.startswith(k["prefix"]))
admin("DELETE", f"/admin/projects/{pid}/keys/{spare_id}")
try:
    urllib.request.urlopen(spare_req)
    raise AssertionError("revoked key accepted")
except urllib.error.HTTPError as e:
    assert e.code == 401

# 15. playground, alerts and review queues (each only when its module is on)
mods = _request("GET", "/auth/config")["modules"]
if "playground" in mods and _request("GET", "/v1/llm")["configured"]:
    r = _request("POST", "/v1/playground", {"template": [{"role": "user", "content": "Capital of {{c}}?"}],
                                            "variables": {"c": "France"}, "model": "mock-model"})
    assert r["output"] and r["trace_id"], r
if "alerts" in mods:
    a = _request("POST", "/v1/alerts", {"name": "cost", "query": {"source": "traces", "measure": "cost", "hours": 24},
                                        "op": ">", "threshold": 1e9})
    assert _request("POST", f"/v1/alerts/{a['id']}/test", {})["value"] is not None
    assert [x["name"] for x in _request("GET", "/v1/alerts")] == ["cost"]
    try:
        _request("POST", "/v1/alerts", {"name": "bad", "query": {"source": "traces", "measure": "nope"}, "op": ">", "threshold": 1})
        raise AssertionError("bad measure accepted")
    except klepsydra.KlepsydraError:
        pass
    _request("DELETE", f"/v1/alerts/{a['id']}")
if "review" in mods:
    q = _request("POST", "/v1/review", {"name": "qa", "scores": ["correct"]})
    assert _request("POST", f"/v1/review/{q['id']}/items", {"trace_ids": [root["trace_id"]], "sample": 5})["added"] >= 1
    assert _request("POST", f"/v1/review/{q['id']}/items", {"trace_ids": [root["trace_id"]]})["added"] == 0  # no duplicates
    assert next(x for x in _request("GET", "/v1/review") if x["id"] == q["id"])["pending"] >= 1
    _request("DELETE", f"/v1/review/{q['id']}")

# 5. tenant isolation: a second project sees none of it
other = admin_new_project("other")
req = urllib.request.Request(HOST + "/v1/traces", headers={"Authorization": "Bearer " + other})
assert json.load(urllib.request.urlopen(req)) == []
try:
    urllib.request.urlopen(urllib.request.Request(HOST + "/v1/traces", headers={"Authorization": "Bearer ak_bad"}))
    raise AssertionError("bad key accepted")
except urllib.error.HTTPError as e:
    assert e.code == 401

print("e2e OK")
