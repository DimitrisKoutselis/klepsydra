# klepsydra

Python SDK for [Klepsydra](https://github.com/DimitrisKoutselis/klepsydra): tracing, prompts, datasets and
experiments for LangChain / LangGraph apps. It needs a running Klepsydra server
(`docker pull dimitriskoytselis/klepsydra`, see the main repository).

```sh
pip install "klepsydra[langchain]"
export KLEPSYDRA_HOST=http://localhost:3000 KLEPSYDRA_API_KEY=ak_...
```

```python
import klepsydra
klepsydra.init()   # from here on every LangChain / LangGraph run is traced: no callbacks to pass

@klepsydra.observe                       # trace your own functions
def handle(question): ...

with klepsydra.session("chat-42", user_id="u1"):
    handle("hi")

client = klepsydra.wrap(OpenAI())       # or Anthropic(): every chat call is traced, without LangChain

p = klepsydra.get_prompt("qa", label="production")    # prompt registry, cached 60 s
klepsydra.run_experiment("capitals", task=handle, evaluators=[klepsydra.exact_match])
```

Without the `langchain` extra the SDK has no dependencies: `@observe`, `session`, prompts and experiments
still work. Full documentation: https://github.com/DimitrisKoutselis/klepsydra#readme
