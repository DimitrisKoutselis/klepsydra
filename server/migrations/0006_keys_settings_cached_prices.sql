-- API keys get an id and a recognisable prefix, so admins can list and revoke them. Keys made before this have no prefix.
alter table api_keys add column id uuid not null default gen_random_uuid() unique;
alter table api_keys add column prefix text;

-- Per-project settings, edited by admins on the Admin page.
alter table projects add column retention_days int check (retention_days > 0);            -- null: keep traces, logs and scores forever
alter table projects add column judge_sample_rate double precision not null default 0
    check (judge_sample_rate between 0 and 1);                                              -- share of finished traces the LLM judge grades
alter table projects add column judge_criteria text;                                        -- null: the default criteria
alter table projects add column judge_model text;                                           -- null: LLM_DEFAULT_MODEL

-- Cached input tokens (prompt-cache reads) are charged at this rate; null charges them at the input rate.
alter table model_prices add column cached_input_per_mtok double precision check (cached_input_per_mtok >= 0);

-- OpenAI and xAI: the global-deployment cached rates of the Azure retail price list (2026-12-11), whose input and
-- output rates match the defaults above for every model listed here.
update model_prices p set cached_input_per_mtok = v.c
from (values
    ('gpt-6-luna', 0.01), ('gpt-6-sol', 0.2), ('gpt-6-astra', 1), ('gpt-6.1-sol', 0.1), ('gpt-6.1-terra', 0.05),
    ('gpt-6.2-sol', 0.1), ('gpt-6.2-astra', 0.4), ('gpt-5.6-luna', 0.02), ('gpt-5.6-terra', 0.2), ('gpt-5.5', 0.5),
    ('gpt-5.4', 0.25), ('gpt-5.4-mini', 0.075), ('gpt-5.4-nano', 0.02), ('gpt-5.3', 0.175), ('gpt-5.2', 0.175),
    ('gpt-5.1', 0.125), ('gpt-5', 0.125), ('gpt-5-mini', 0.025), ('gpt-5-nano', 0.005), ('gpt-5.1-codex-mini', 0.025),
    ('o3', 0.5), ('o3-mini', 0.55), ('o4-mini', 0.275),
    ('gpt-4o', 1.25), ('gpt-4.1', 0.5), ('gpt-4.1-mini', 0.1), ('gpt-4.1-nano', 0.025),
    ('grok-4.7', 0.5), ('grok-4.6', 0.5), ('grok-4.3', 0.2),
    -- DeepSeek: cache hits cost a tenth of a miss
    ('deepseek-chat', 0.028), ('deepseek-reasoner', 0.028)
) v(model, c)
where p.project_id is null and p.model = v.model;

-- Anthropic: a cache read costs a tenth of the base input rate. Cache writes (1.25x) are not modelled.
update model_prices set cached_input_per_mtok = input_per_mtok / 10 where project_id is null and model like 'claude-%';
