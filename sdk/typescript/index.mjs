// Klepsydra SDK for Node.js 18+ (TypeScript types in index.d.ts). No dependencies, no build step.
//
//   import * as klepsydra from 'klepsydra';
//   klepsydra.init();                               // KLEPSYDRA_HOST, KLEPSYDRA_API_KEY
//   const openai = klepsydra.wrap(new OpenAI());    // every chat call is a traced generation
//   await klepsydra.span('answer', async (s) => { s.output = await work(); return s.output; });
//
// Spans are batched and sent every second, and when the process is about to exit.
import { AsyncLocalStorage } from 'node:async_hooks';
import { randomUUID } from 'node:crypto';

const cfg = { host: null, key: null };
const queue = [];
const current = new AsyncLocalStorage();
let timer = null;

export class KlepsydraError extends Error {}

export function init({ host = process.env.KLEPSYDRA_HOST, apiKey = process.env.KLEPSYDRA_API_KEY } = {}) {
  if (!host || !apiKey) throw new KlepsydraError('klepsydra.init: set KLEPSYDRA_HOST and KLEPSYDRA_API_KEY, or pass host and apiKey');
  cfg.host = host.replace(/\/+$/, '');
  cfg.key = apiKey;
  if (!timer) {
    timer = setInterval(() => { flush().catch(() => {}); }, 1000);
    timer.unref?.();
    process.once('beforeExit', () => { flush().catch(() => {}); });
  }
}

async function request(method, path, body) {
  if (!cfg.host) throw new KlepsydraError('klepsydra.init() first');
  const r = await fetch(cfg.host + path, {
    method, headers: { authorization: 'Bearer ' + cfg.key, 'content-type': 'application/json' },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const data = await r.json().catch(() => ({}));
  if (!r.ok) throw new KlepsydraError(`${method} ${path}: ${r.status} ${data.error || ''}`.trim());
  return data;
}

/** Sends every queued span now. */
export async function flush() {
  while (queue.length) {
    const batch = queue.splice(0, 500);
    try { await request('POST', '/v1/ingest', { spans: batch }); } catch (e) {
      // a failed send keeps its spans for the next try, up to a bound so a dead server cannot fill memory
      if (queue.length < 50_000) queue.unshift(...batch);
      throw e;
    }
  }
}

const now = () => new Date().toISOString();
const clean = (v) => { try { return v === undefined ? null : JSON.parse(JSON.stringify(v)); } catch { return String(v); } };

function newSpan(name, kind, { input, metadata, sessionId, userId } = {}) {
  const parent = current.getStore();
  return {
    id: randomUUID(), trace_id: parent?.trace_id ?? randomUUID(), parent_id: parent?.id ?? null,
    session_id: sessionId ?? parent?.session_id ?? null, user_id: userId ?? parent?.user_id ?? null,
    kind, name, input: clean(input), metadata: clean(metadata), start_time: now(),
  };
}

function emit(s) {
  s.end_time ??= now();
  s.output = clean(s.output);
  if (queue.length < 100_000) queue.push(s);
}

/**
 * Runs fn(span) as a span; spans and wrapped model calls inside it become its children. Set span.output,
 * span.model, span.input_tokens, span.output_tokens or span.cost on it.
 */
export async function span(name, fn, opts = {}) {
  const s = newSpan(name, opts.kind || 'span', opts);
  try {
    return await current.run(s, () => fn(s));
  } catch (e) {
    s.error = String(e?.stack || e);
    throw e;
  } finally {
    emit(s);
  }
}

/** Wraps a function so each call is a span with its arguments and return value. */
export function observe(fn, { name = fn.name || 'function', kind = 'span' } = {}) {
  return (...args) => span(name, async (s) => (s.output = await fn(...args)), { kind, input: { args } });
}

export const currentTraceId = () => current.getStore()?.trace_id ?? null;

/** Scores a trace (by default the one being recorded here): a user's vote, a check, a grade. */
export async function score(name, value, { traceId = currentTraceId(), comment, source = 'api', id } = {}) {
  if (!traceId) throw new KlepsydraError('score: no trace here; pass traceId');
  return request('POST', '/v1/scores', { id, trace_id: traceId, name, value, comment, source });
}

// ---------- model clients ----------

const openaiReply = (r) => {
  const m = r?.choices?.[0]?.message;
  return { output: m?.tool_calls?.length ? { content: m.content, tool_calls: m.tool_calls } : m?.content, model: r?.model,
    input_tokens: r?.usage?.prompt_tokens, cached_input_tokens: r?.usage?.prompt_tokens_details?.cached_tokens, output_tokens: r?.usage?.completion_tokens };
};
// Anthropic counts cache reads and writes apart from input_tokens; Klepsydra wants them inside it
const anthropicTokens = (u) => u?.input_tokens == null ? {} : {
  input_tokens: u.input_tokens + (u.cache_read_input_tokens || 0) + (u.cache_creation_input_tokens || 0),
  cached_input_tokens: u.cache_read_input_tokens || undefined, output_tokens: u.output_tokens,
};
const anthropicReply = (r) => {
  const text = (r?.content || []).filter(b => b.type === 'text').map(b => b.text).join('');
  const tools = (r?.content || []).filter(b => b.type === 'tool_use');
  return { output: tools.length ? { content: text, tool_use: tools } : text, model: r?.model, ...anthropicTokens(r?.usage) };
};

async function* traced(stream, s, vendor) {
  const parts = [];
  try {
    for await (const c of stream) {
      if (vendor === 'openai') {
        for (const ch of c?.choices || []) parts.push(ch?.delta?.content || '');
        s.model = c?.model || s.model;
        if (c?.usage) Object.assign(s, Object.fromEntries(Object.entries(openaiReply(c)).filter(([k]) => k.endsWith('tokens'))));
      } else if (c?.type === 'message_start') {
        s.model = c.message?.model || s.model;
        Object.assign(s, anthropicTokens(c.message?.usage));
      } else if (c?.type === 'content_block_delta') parts.push(c.delta?.text || '');
      else if (c?.type === 'message_delta') s.output_tokens = c.usage?.output_tokens ?? s.output_tokens;
      yield c;
    }
  } catch (e) { s.error = String(e?.stack || e); throw e; } finally { s.output = parts.join(''); emit(s); }
}

function patch(owner, vendor) {
  const create = owner.create.bind(owner);
  const reply = vendor === 'openai' ? openaiReply : anthropicReply;
  owner.create = async (params = {}, ...rest) => {
    const input = vendor === 'anthropic' && params.system != null ? [{ role: 'system', content: params.system }, ...(params.messages || [])] : params.messages;
    const meta = Object.fromEntries(['temperature', 'max_tokens', 'tools', 'tool_choice', 'top_p'].filter(k => params[k] !== undefined).map(k => [k, params[k]]));
    const s = newSpan(params.model || vendor, 'generation', { input, metadata: Object.keys(meta).length ? meta : undefined });
    s.model = params.model;
    let r;
    try { r = await create(params, ...rest); } catch (e) { s.error = String(e?.stack || e); emit(s); throw e; }
    if (params.stream) return traced(r, s, vendor);
    for (const [k, v] of Object.entries(reply(r))) if (v != null) s[k] = v;
    emit(s);
    return r;
  };
}

/** Traces an OpenAI-style client (client.chat.completions) or an Anthropic client (client.messages). Returns it. */
export function wrap(client) {
  if (client.__klepsydra) return client;
  if (client?.chat?.completions?.create) patch(client.chat.completions, 'openai');
  else if (client?.messages?.create) patch(client.messages, 'anthropic');
  else throw new TypeError('klepsydra.wrap: expected an OpenAI-style client (client.chat.completions) or an Anthropic client (client.messages)');
  Object.defineProperty(client, '__klepsydra', { value: true });
  return client;
}

/** Test hook: the spans waiting to be sent. */
export const _queued = () => queue;
