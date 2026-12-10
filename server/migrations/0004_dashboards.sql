-- Dashboards. Created even when KLEPSYDRA_DASHBOARDS is off, so turning the feature on later needs no migration.

-- Roles pick which dashboards a user starts with. Permissions stay with users.is_admin.
-- 'admin' and 'member' always exist; a user with no role uses one of them, by is_admin.
create table roles (
    name text primary key,
    created_at timestamptz not null default now()
);
insert into roles (name) values ('admin'), ('member');

alter table users add column role text references roles on update cascade on delete set null;

-- A dashboard belongs to a role (its default, edited by admins) or to one user. A user who changes a role dashboard
-- gets a personal copy (source = the role dashboard) that replaces it for them only.
create table dashboards (
    id uuid primary key default gen_random_uuid(),
    name text not null,
    role text references roles on update cascade on delete cascade,
    owner uuid references users on delete cascade,
    source uuid references dashboards on delete set null,
    layout jsonb not null default '{"cards": []}', -- cards, each with its diagrams and their queries, in display order
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now(),
    check ((role is null) <> (owner is null))
);
create unique index dashboards_copy on dashboards (owner, source) where source is not null;

-- Saved cards, reusable in any dashboard.
create table card_templates (
    id uuid primary key default gen_random_uuid(),
    name text not null,
    card jsonb not null,
    created_by uuid references users on delete set null,
    created_at timestamptz not null default now()
);
