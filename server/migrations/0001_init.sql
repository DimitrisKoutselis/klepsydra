-- Tenancy: one project = one tenant. Every data row carries project_id; API keys resolve to exactly one project.
create table projects (
    id uuid primary key default gen_random_uuid(),
    name text not null,
    created_at timestamptz not null default now()
);

create table api_keys (
    hash text primary key, -- sha256 of the key; the key itself is never stored
    project_id uuid not null references projects on delete cascade,
    created_at timestamptz not null default now()
);

-- One row per span (chain, llm generation, tool, retriever, custom function).
-- A trace = all spans sharing trace_id; its root has parent_id null. A session = all spans sharing session_id.
create table spans (
    project_id uuid not null references projects on delete cascade,
    id uuid not null,
    trace_id uuid not null,
    parent_id uuid,
    session_id text,
    user_id text,
    kind text not null default 'span',
    name text not null,
    model text,
    input jsonb,
    output jsonb,
    metadata jsonb,
    error text,
    start_time timestamptz not null,
    end_time timestamptz,
    input_tokens int,
    output_tokens int,
    cost double precision, -- USD
    primary key (project_id, id)
);
create index spans_trace on spans (project_id, trace_id);
create index spans_roots on spans (project_id, start_time desc) where parent_id is null;
create index spans_session on spans (project_id, session_id) where session_id is not null;

-- USD per 1M tokens. project_id null = global default; a project row overrides it.
-- A span's model matches the longest price row whose model is a prefix of it.
create table model_prices (
    project_id uuid references projects on delete cascade,
    model text not null,
    input_per_mtok double precision not null,
    output_per_mtok double precision not null,
    unique nulls not distinct (project_id, model)
);
-- shortcut: seed list prices as of 2026; edit via POST /v1/models when vendors change them.
insert into model_prices (model, input_per_mtok, output_per_mtok) values
    ('gpt-4o', 2.5, 10), ('gpt-4o-mini', 0.15, 0.6),
    ('gpt-4.1', 2, 8), ('gpt-4.1-mini', 0.4, 1.6), ('gpt-4.1-nano', 0.1, 0.4),
    ('claude-sonnet-4', 3, 15), ('claude-3-5-haiku', 0.8, 4), ('claude-haiku-4-5', 1, 5);

-- Prompt registry: immutable versions per name; a label (e.g. production) sits on at most one version.
create table prompts (
    project_id uuid not null references projects on delete cascade,
    name text not null,
    version int not null,
    template jsonb not null, -- a string, or a list of {role, content} chat messages
    config jsonb not null default '{}',
    labels text[] not null default '{}',
    created_at timestamptz not null default now(),
    primary key (project_id, name, version)
);

create table datasets (
    id uuid primary key default gen_random_uuid(),
    project_id uuid not null references projects on delete cascade,
    name text not null,
    description text,
    created_at timestamptz not null default now(),
    unique (project_id, name)
);

create table dataset_items (
    id uuid primary key default gen_random_uuid(),
    dataset_id uuid not null references datasets on delete cascade,
    input jsonb not null,
    expected_output jsonb,
    metadata jsonb,
    created_at timestamptz not null default now()
);
create index dataset_items_ds on dataset_items (dataset_id, created_at);

-- An experiment run = one pass of a task over a dataset; each item links to the trace it produced.
create table runs (
    id uuid primary key default gen_random_uuid(),
    dataset_id uuid not null references datasets on delete cascade,
    name text not null,
    metadata jsonb,
    created_at timestamptz not null default now(),
    unique (dataset_id, name)
);

create table run_items (
    run_id uuid not null references runs on delete cascade,
    item_id uuid not null references dataset_items on delete cascade,
    trace_id uuid,
    output jsonb,
    scores jsonb not null default '{}', -- {"metric": number}
    created_at timestamptz not null default now(),
    primary key (run_id, item_id)
);
