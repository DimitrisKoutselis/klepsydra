export class KlepsydraError extends Error {}

export interface Span {
  id: string;
  trace_id: string;
  parent_id: string | null;
  name: string;
  kind: string;
  input?: unknown;
  output?: unknown;
  metadata?: unknown;
  error?: string;
  model?: string;
  input_tokens?: number;
  cached_input_tokens?: number;
  output_tokens?: number;
  /** USD; leave unset to have the server price the tokens. */
  cost?: number;
}

export interface SpanOptions {
  kind?: 'span' | 'chain' | 'generation' | 'tool' | 'retriever' | string;
  input?: unknown;
  metadata?: unknown;
  sessionId?: string;
  userId?: string;
}

/** Reads KLEPSYDRA_HOST and KLEPSYDRA_API_KEY unless given. */
export function init(opts?: { host?: string; apiKey?: string }): void;
export function flush(): Promise<void>;
export function span<T>(name: string, fn: (span: Span) => T | Promise<T>, opts?: SpanOptions): Promise<T>;
export function observe<A extends unknown[], R>(fn: (...args: A) => R | Promise<R>, opts?: { name?: string; kind?: string }): (...args: A) => Promise<R>;
export function currentTraceId(): string | null;
export function score(name: string, value: number | boolean, opts?: { traceId?: string; comment?: string; source?: string; id?: string }): Promise<{ id: string }>;
/** Traces an OpenAI-style client or an Anthropic client in place, and returns it. */
export function wrap<C>(client: C): C;
