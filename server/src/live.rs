//! Live updates for the UI: writers announce "this kind of data changed in project X" on a broadcast channel,
//! and GET /v1/live streams the announcements for one project as Server-Sent Events. Events carry no data, only
//! what changed; the page reloads what it shows through the normal API, so access rules stay in one place.
//! With several server replicas set KLEPSYDRA_LIVE_SHARED=true: announcements then travel through Postgres
//! LISTEN/NOTIFY, so every replica's pages hear every write. Off by default: one replica needs no round trip.

use crate::{auth::Project, AppState};
use axum::{
    extract::State,
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse,
    },
};
use serde::Serialize;
use std::{convert::Infallible, sync::LazyLock};
use tokio::sync::{broadcast::error::RecvError, watch};
use uuid::Uuid;

#[derive(Clone, Serialize)]
pub struct Change {
    #[serde(skip)]
    project: Uuid,
    /// One of KINDS; "all" when this stream fell behind and missed some.
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<Uuid>,
}

// Set on shutdown: ends every open stream, which graceful shutdown would otherwise wait on forever.
static STOP: LazyLock<watch::Sender<bool>> = LazyLock::new(|| watch::channel(false).0);

pub fn stop() {
    STOP.send_replace(true);
}

const KINDS: [&str; 7] = ["traces", "logs", "run", "dataset", "review", "alerts", "all"];
const CHANNEL: &str = "klepsydra_live";

static SHARED: LazyLock<bool> = LazyLock::new(|| {
    matches!(std::env::var("KLEPSYDRA_LIVE_SHARED").unwrap_or_default().to_ascii_lowercase().as_str(), "true" | "1" | "on" | "yes")
});

impl AppState {
    /// Announces a change. Never fails: with no page listening there is nobody to tell.
    pub fn live(&self, project: Uuid, kind: &'static str, id: Option<Uuid>) {
        if !*SHARED {
            let _ = self.events.send(Change { project, kind, id });
            return;
        }
        let db = self.db.clone();
        let msg = format!("{project}|{kind}|{}", id.map(|i| i.to_string()).unwrap_or_default());
        tokio::spawn(async move {
            if let Err(e) = sqlx::query("select pg_notify($1, $2)").bind(CHANNEL).bind(msg).execute(&db).await {
                eprintln!("live: cannot notify: {e}");
            }
        });
    }
}

fn decode(msg: &str) -> Option<Change> {
    let mut parts = msg.split('|');
    let project = parts.next()?.parse().ok()?;
    let kind = parts.next()?;
    let kind = KINDS.iter().find(|k| **k == kind).copied().unwrap_or("all");
    Some(Change { project, kind, id: parts.next().and_then(|i| i.parse().ok()) })
}

/// With KLEPSYDRA_LIVE_SHARED on: passes every replica's announcements to this replica's pages.
pub async fn listen(st: AppState) {
    if !*SHARED {
        return;
    }
    tokio::spawn(async move {
        loop {
            let mut l = match sqlx::postgres::PgListener::connect_with(&st.db).await {
                Ok(l) => l,
                Err(e) => { eprintln!("live: cannot listen: {e}"); tokio::time::sleep(std::time::Duration::from_secs(5)).await; continue; }
            };
            if let Err(e) = l.listen(CHANNEL).await {
                eprintln!("live: cannot listen: {e}");
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                continue;
            }
            loop {
                match l.try_recv().await {
                    Ok(Some(n)) => { if let Some(c) = decode(n.payload()) { let _ = st.events.send(c); } }
                    // the connection dropped and is back: changes may have been missed, so every page reloads
                    Ok(None) => { let _ = st.events.send(Change { project: Uuid::nil(), kind: "all", id: None }); }
                    Err(e) => { eprintln!("live: {e}"); break; }
                }
            }
        }
    });
}

/// GET /v1/live: the project's changes as SSE. Access is checked once, when the stream opens.
pub async fn stream(Project(p): Project, State(st): State<AppState>) -> impl IntoResponse {
    let events = futures_util::stream::unfold((st.events.subscribe(), STOP.subscribe()), move |(mut rx, mut stop)| async move {
        loop {
            let got = tokio::select! {
                r = rx.recv() => r,
                _ = stop.wait_for(|s| *s) => return None,
            };
            let data = match got {
                Ok(c) if c.project == p || c.project.is_nil() => serde_json::to_string(&c).unwrap_or_default(),
                Ok(_) => continue,
                // Too slow to keep up: tell the page to reload, instead of silently missing changes.
                Err(RecvError::Lagged(_)) => r#"{"kind":"all"}"#.into(),
                Err(RecvError::Closed) => return None,
            };
            return Some((Ok::<_, Infallible>(Event::default().data(data)), (rx, stop)));
        }
    });
    // nginx and similar proxies buffer responses unless told not to, which would hold events back.
    ([("x-accel-buffering", "no")], Sse::new(events).keep_alive(KeepAlive::default()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn decodes_notifications() {
        let p = uuid::Uuid::new_v4();
        let c = super::decode(&format!("{p}|run|")).unwrap();
        assert_eq!((c.project, c.kind, c.id), (p, "run", None));
        assert_eq!(super::decode(&format!("{p}|nonsense|")).unwrap().kind, "all");
        assert!(super::decode("garbage").is_none());
    }
}
