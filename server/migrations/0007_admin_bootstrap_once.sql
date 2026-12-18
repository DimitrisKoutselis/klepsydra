-- One-time facts about this deployment, such as "the first admin was created".
create table server_state (
    key text primary key,
    created_at timestamptz not null default now()
);

-- KLEPSYDRA_ADMIN_EMAIL is created only on the first start, so an admin who deletes or demotes that account keeps
-- it that way across restarts and upgrades. A deployment that already has users is past its first start.
insert into server_state (key) select 'admin_bootstrapped' where exists (select 1 from users);
