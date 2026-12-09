-- Spans moved to ClickHouse (see src/ch.rs). Postgres keeps tenants, users, prompts, datasets and experiments.
drop table spans;

-- Every login method (password, Azure SSO, email code) signs in an existing user; only admins create users.
create table users (
    id uuid primary key default gen_random_uuid(),
    email text not null unique check (email = lower(email)),
    name text,
    password_hash text, -- argon2id; null = this user cannot use password login
    is_admin boolean not null default false, -- admins see every project and manage users
    created_at timestamptz not null default now()
);

-- Which projects (tenants) a non-admin user can see in the UI.
create table memberships (
    user_id uuid not null references users on delete cascade,
    project_id uuid not null references projects on delete cascade,
    primary key (user_id, project_id)
);

create table login_sessions (
    hash text primary key, -- sha256 of the session cookie value
    user_id uuid not null references users on delete cascade,
    expires_at timestamptz not null
);

-- At most one live email code per address.
create table otp_codes (
    email text primary key,
    code_hash text not null,
    attempts int not null default 0,
    expires_at timestamptz not null,
    created_at timestamptz not null default now()
);
