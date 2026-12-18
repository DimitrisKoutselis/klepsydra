-- Alerts (the "alerts" module): a dashboard query over a time window, checked every minute against a threshold.
create table alerts (
    id uuid primary key default gen_random_uuid(),
    project_id uuid not null references projects on delete cascade,
    name text not null,
    query jsonb not null,               -- a dashboard diagram query without group-by: source, measure, filters, hours
    op text not null check (op in ('>', '<')),
    threshold double precision not null,
    webhook text,                       -- POSTed {"text": ...}, which Slack, Teams and most chat tools accept
    emails text[] not null default '{}',
    enabled boolean not null default true,
    firing boolean not null default false,
    last_value double precision,
    checked_at timestamptz,             -- also the claim that keeps replicas from checking one alert twice
    fired_at timestamptz,
    last_error text,
    created_at timestamptz not null default now()
);
create index alerts_project on alerts (project_id);

-- Review queues (the "review" module): traces waiting for a person to score them.
create table review_queues (
    id uuid primary key default gen_random_uuid(),
    project_id uuid not null references projects on delete cascade,
    name text not null,
    scores text[] not null default '{}', -- the score names a reviewer fills in, each 0 to 1
    created_at timestamptz not null default now(),
    unique (project_id, name)
);

create table review_items (
    queue_id uuid not null references review_queues on delete cascade,
    trace_id uuid not null,
    status text not null default 'pending' check (status in ('pending', 'done', 'skipped')),
    locked_by uuid,                     -- the reviewer who has it open; free again after 15 minutes
    locked_at timestamptz,
    done_by uuid,
    done_at timestamptz,
    created_at timestamptz not null default now(),
    primary key (queue_id, trace_id)
);
create index review_items_next on review_items (queue_id, status, created_at);
