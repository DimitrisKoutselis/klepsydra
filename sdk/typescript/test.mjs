// node sdk/typescript/test.mjs: spans, nesting, wrap and flush against a fake fetch. No network.
import assert from 'node:assert/strict';
import * as k from './index.mjs';

const posted = [];
globalThis.fetch = async (url, init) => { posted.push({ url, body: JSON.parse(init.body) }); return new Response('{"ingested":1}', { status: 200 }); };
k.init({ host: 'http://x/', apiKey: 'ak_test' });

const openai = k.wrap({ chat: { completions: { create: async (p) => p.stream
  ? (async function* () { yield { choices: [{ delta: { content: 'Hel' } }], model: 'gpt-x' }; yield { choices: [{ delta: { content: 'lo' } }], usage: { prompt_tokens: 5, completion_tokens: 2 } }; })()
  : { choices: [{ message: { content: 'hi' } }], model: 'gpt-x', usage: { prompt_tokens: 7, completion_tokens: 1, prompt_tokens_details: { cached_tokens: 3 } } } } } });
const anthropic = k.wrap({ messages: { create: async () => ({ content: [{ type: 'text', text: 'yo' }], model: 'claude-x',
  usage: { input_tokens: 10, cache_read_input_tokens: 4, cache_creation_input_tokens: 1, output_tokens: 2 } }) } });

const out = await k.span('answer', async (s) => {
  const r = await openai.chat.completions.create({ model: 'gpt-x', messages: [{ role: 'user', content: 'q' }] });
  let text = '';
  for await (const c of await openai.chat.completions.create({ model: 'gpt-x', messages: [], stream: true })) text += c.choices[0].delta.content;
  await anthropic.messages.create({ model: 'claude-x', system: 'be brief', messages: [{ role: 'user', content: 'q' }] });
  s.output = r.choices[0].message.content + ' ' + text;
  return s.output;
}, { sessionId: 'chat-1' });
assert.equal(out, 'hi Hello');

const q = k._queued();
const root = q.find(s => s.name === 'answer'), gens = q.filter(s => s.kind === 'generation');
assert.equal(gens.length, 3);
assert.ok(gens.every(g => g.parent_id === root.id && g.trace_id === root.trace_id && g.session_id === 'chat-1'), 'model calls nest under the open span');
assert.deepEqual([gens[0].output, gens[0].input_tokens, gens[0].cached_input_tokens], ['hi', 7, 3]);
assert.deepEqual([gens[1].output, gens[1].input_tokens, gens[1].output_tokens], ['Hello', 5, 2]);
assert.deepEqual([gens[2].output, gens[2].input_tokens, gens[2].cached_input_tokens, gens[2].input[0].role], ['yo', 15, 4, 'system']);

await assert.rejects(k.span('fails', async () => { throw new Error('boom'); }), /boom/);
assert.match(k._queued().at(-1).error, /boom/);

await k.flush();
assert.equal(k._queued().length, 0);
assert.equal(posted.at(-1).url, 'http://x/v1/ingest');
assert.equal(posted.at(-1).body.spans.length, 5);
assert.throws(() => k.wrap({}), TypeError);
console.log('ok: typescript sdk');
