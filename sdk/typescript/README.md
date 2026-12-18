# klepsydra (Node.js)

Send traces from a Node.js app to a [Klepsydra](https://github.com/DimitrisKoutselis/klepsydra) server. No
dependencies; Node 18 or newer.

```sh
npm install klepsydra
```

```js
import * as klepsydra from 'klepsydra';
import OpenAI from 'openai';

klepsydra.init();                                   // reads KLEPSYDRA_HOST and KLEPSYDRA_API_KEY
const openai = klepsydra.wrap(new OpenAI());        // or an Anthropic client: model, tokens and cost on every call

const answer = await klepsydra.span('answer', async (s) => {
  const r = await openai.chat.completions.create({ model: 'gpt-4o-mini', messages: [{ role: 'user', content: 'Hi' }] });
  s.output = r.choices[0].message.content;          // calls inside nest under this span
  return s.output;
});

await klepsydra.score('thumbs_up', true, { traceId: klepsydra.currentTraceId() });
await klepsydra.flush();                            // before a short script exits
```

- `span(name, fn, opts)`: a span around `fn`; `opts` takes `kind`, `input`, `metadata`, `sessionId`, `userId`.
- `observe(fn)`: the same, as a wrapper for a function.
- `wrap(client)`: traces `chat.completions.create` (OpenAI and compatible clients) or `messages.create` (Anthropic),
  streamed calls included. A streamed call is sent when its stream is read to the end or closed.
- `score(name, value, opts)`: attach a number or true/false to a trace.

Spans are sent in the background in batches. Apache-2.0.
