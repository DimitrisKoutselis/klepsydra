"""End-to-end check against a running server: tracing, sessions, cost, prompts, experiments, tenant isolation.

    KLEPSYDRA_HOST=http://localhost:3000 KLEPSYDRA_ADMIN_TOKEN=... python tests/e2e_test.py
Needs: pip install -e sdk/python langgraph
"""

import json
import os
import urllib.request
from typing import TypedDict

HOST = os.environ.get("KLEPSYDRA_HOST", "http://localhost:3000")


def admin_new_project(name):
    req = urllib.request.Request(HOST + "/admin/projects", data=json.dumps({"name": name}).encode(), method="POST",
                                 headers={"Authorization": "Bearer " + os.environ["KLEPSYDRA_ADMIN_TOKEN"],
                                          "Content-Type": "application/json"})
    return json.load(urllib.request.urlopen(req))["api_key"]


os.environ["KLEPSYDRA_API_KEY"] = admin_new_project("e2e")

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
