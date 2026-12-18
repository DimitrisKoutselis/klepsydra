"""klepsydra.wrap against fake OpenAI / Anthropic clients: no network, no vendor packages.

    python sdk/python/tests/test_wrap.py
"""

import asyncio
import os
import sys
import types

sys.path.insert(0, os.path.join(os.path.dirname(__file__), ".."))
import klepsydra as k  # noqa: E402

sent = []
k._emit = sent.append  # capture spans instead of sending them
NS = types.SimpleNamespace


class Completions:
    def create(self, **kw):
        if kw.get("stream"):
            return iter([NS(choices=[NS(delta=NS(content="Hel"))], model="gpt-x", usage=None),
                         NS(choices=[NS(delta=NS(content="lo"))], model="gpt-x",
                            usage=NS(prompt_tokens=5, completion_tokens=2, prompt_tokens_details=None))])
        return NS(choices=[NS(message=NS(content="hi", tool_calls=None))], model="gpt-x",
                  usage=NS(prompt_tokens=7, completion_tokens=1, prompt_tokens_details=NS(cached_tokens=3)))


class Messages:
    async def create(self, **kw):
        return NS(content=[NS(type="thinking", text=None), NS(type="text", text="yo")], model="claude-x",
                  usage=NS(input_tokens=10, cache_read_input_tokens=4, cache_creation_input_tokens=1, output_tokens=2))


class Failing:
    def create(self, **kw):
        raise ValueError("boom")


oc = k.wrap(NS(chat=NS(completions=Completions())))
assert oc.chat.completions.create(model="gpt-x", messages=[{"role": "user", "content": "q"}]).choices[0].message.content == "hi"
s = sent[-1]
assert (s["kind"], s["output"], s["input_tokens"], s["cached_input_tokens"]) == ("generation", "hi", 7, 3), s

assert "".join(c.choices[0].delta.content for c in oc.chat.completions.create(model="gpt-x", messages=[], stream=True)) == "Hello"
assert (sent[-1]["output"], sent[-1]["input_tokens"], sent[-1]["output_tokens"]) == ("Hello", 5, 2), sent[-1]

ac = k.wrap(NS(messages=Messages()))
asyncio.run(ac.messages.create(model="claude-x", system="be brief", messages=[{"role": "user", "content": "q"}]))
s = sent[-1]
# cache reads and writes count inside input_tokens; the system prompt shows as the first message
assert (s["output"], s["input_tokens"], s["cached_input_tokens"], s["input"][0]["role"]) == ("yo", 15, 4, "system"), s

bc = k.wrap(NS(chat=NS(completions=Failing())))
try:
    bc.chat.completions.create(model="m", messages=[])
    raise AssertionError("the error must pass through")
except ValueError:
    pass
assert "boom" in sent[-1]["error"]

try:
    k.wrap(NS())
    raise AssertionError("an unknown client must be refused")
except TypeError:
    pass
print("ok: wrap")
