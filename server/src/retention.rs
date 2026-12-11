//! Data retention per project (projects.retention_days, set by admins): traces, logs and scores older than that are
//! deleted every hour, and at once when an admin saves the setting. A ClickHouse table TTL would apply one period to
//! every project, so this runs the deletes itself. Every replica runs it; the deletes are idempotent.

use crate::AppState;
use std::time::Duration;
use uuid::Uuid;

const EVERY: Duration = Duration::from_secs(3600);

pub async fn run(st: AppState) {
    let mut tick = tokio::time::interval(EVERY);
    loop {
        tick.tick().await;
        let projects: Vec<(Uuid, i32)> = match sqlx::query_as("select id, retention_days from projects where retention_days is not null")
            .fetch_all(&st.db).await {
            Ok(p) => p,
            Err(e) => { eprintln!("retention: {e}"); continue; }
        };
        for (p, days) in projects {
            apply(&st, p, days).await;
        }
    }
}

/// Deletes one project's data older than `days`. Errors are logged; the next hour tries again.
pub async fn apply(st: &AppState, p: Uuid, days: i32) {
    let params = [("p", p.to_string()), ("d", days.max(1).to_string())];
    for (table, col) in [("spans", "start_time"), ("logs", "ts"), ("scores", "created_at")] {
        let sql = format!("DELETE FROM {table} WHERE project_id = {{p:UUID}} AND {col} < now64(3) - toIntervalDay({{d:UInt32}})");
        if let Err(e) = st.ch.send(sql, None, &params, true).await {
            eprintln!("retention: project {p}, {table}: {}", e.1);
        }
    }
}
