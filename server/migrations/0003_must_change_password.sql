-- A password an admin set (new user or reset) is temporary: the user must replace it right after signing in.
alter table users add column must_change_password boolean not null default false;
