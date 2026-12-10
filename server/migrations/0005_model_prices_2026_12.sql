-- Default prices (USD per 1M tokens, standard tier) for the most used models, as of 2026-12.
-- Source: LiteLLM's model_prices_and_context_window.json; GPT-6 Luna checked against public pricing pages.
-- Global rows only (project_id null): a project's own price for the same model still wins.
-- Matching is the longest model prefix, so dated snapshots and deployment names that start with
-- the model name (gpt-6-luna-2026-09-22, gpt-6-luna-myazure) use these prices.
-- shortcut: cached-input, batch and long-context rates are not modelled; all input tokens are charged
-- at the standard rate. Ship a new migration like this one when vendors change prices.
insert into model_prices (project_id, model, input_per_mtok, output_per_mtok) values
    -- OpenAI
    (null, 'gpt-6-luna', 0.1, 0.5), (null, 'gpt-6-sol', 2, 10), (null, 'gpt-6-astra', 10, 50),
    (null, 'gpt-6-cyber', 20, 100), (null, 'gpt-6-rosalind', 10, 50),
    (null, 'gpt-6.1-sol', 2, 10), (null, 'gpt-6.1-terra', 1, 5),
    (null, 'gpt-6.2-sol', 2, 10), (null, 'gpt-6.2-astra', 8, 40),
    (null, 'gpt-5.6', 5, 30), (null, 'gpt-5.6-luna', 0.2, 1.2), (null, 'gpt-5.6-terra', 2, 12),
    (null, 'gpt-5.6-cyber', 12.5, 75),
    (null, 'gpt-5.5', 5, 30), (null, 'gpt-5.5-cyber', 12.5, 75),
    (null, 'gpt-5.4', 2.5, 15), (null, 'gpt-5.4-mini', 0.75, 4.5), (null, 'gpt-5.4-nano', 0.2, 1.25),
    (null, 'gpt-5.3', 1.75, 14), (null, 'gpt-5.2', 1.75, 14), (null, 'gpt-5.1', 1.25, 10),
    (null, 'gpt-5', 1.25, 10), (null, 'gpt-5-mini', 0.25, 2), (null, 'gpt-5-nano', 0.05, 0.4),
    (null, 'o3', 2, 8), (null, 'o3-mini', 1.1, 4.4), (null, 'o4-mini', 1.1, 4.4),
    -- pricier variants that would otherwise match their cheaper base by prefix
    (null, 'gpt-5-pro', 15, 120), (null, 'gpt-5.2-pro', 21, 168), (null, 'gpt-5.4-pro', 30, 180),
    (null, 'gpt-5.5-pro', 30, 180), (null, 'gpt-5.1-codex-mini', 0.25, 2),
    (null, 'o3-pro', 20, 80), (null, 'o3-deep-research', 10, 40), (null, 'o4-mini-deep-research', 2, 8),
    -- Anthropic
    (null, 'claude-fable-5', 10, 50), (null, 'claude-fable-5-1', 10, 50), (null, 'claude-fable-5-2', 8, 40),
    (null, 'claude-opus-5', 5, 25), (null, 'claude-opus-5-5', 4, 20),
    (null, 'claude-sonnet-5', 2, 10), (null, 'claude-haiku-5-5', 0.1, 0.5),
    (null, 'claude-opus-4', 15, 75), (null, 'claude-opus-4-5', 5, 25), (null, 'claude-opus-4-6', 5, 25),
    (null, 'claude-opus-4-7', 5, 25), (null, 'claude-opus-4-8', 5, 25),
    -- Google
    (null, 'gemini-4-argon', 4, 20), (null, 'gemini-4-carbon', 4, 20), (null, 'gemini-4-neon', 3, 15),
    (null, 'gemini-4-hydrogen', 1.5, 7.5),
    (null, 'gemini-3.8-flash', 0.75, 3.75), (null, 'gemini-3.7-flash', 0.75, 3.75), (null, 'gemini-3.6-flash', 0.75, 3.75),
    (null, 'gemini-3.5-flash', 1.5, 9), (null, 'gemini-3.5-flash-lite', 0.3, 2.5), (null, 'gemini-3.1-flash-lite', 0.25, 1.5),
    (null, 'gemini-2.5-pro', 1.25, 10), (null, 'gemini-2.5-flash', 0.3, 2.5), (null, 'gemini-2.5-flash-lite', 0.1, 0.4),
    -- xAI, Mistral, DeepSeek
    (null, 'grok-4.7', 2, 6), (null, 'grok-4.6', 2, 6), (null, 'grok-4.5', 2, 6),
    (null, 'grok-4.3', 1.25, 2.5), (null, 'grok-4.20', 1.25, 2.5),
    (null, 'mistral-large-latest', 0.7, 2.1), (null, 'mistral-medium-latest', 1.5, 7.5), (null, 'mistral-small-latest', 0.15, 0.6),
    (null, 'deepseek-chat', 0.28, 0.42), (null, 'deepseek-reasoner', 0.28, 0.42)
on conflict (project_id, model) do update
    set input_per_mtok = excluded.input_per_mtok, output_per_mtok = excluded.output_per_mtok;
