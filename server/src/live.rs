//! Live updates for the UI: writers announce "this kind of data changed in project X" on a broadcast channel,
//! and GET /v1/live streams the announcements for one project as Server-Sent Events. Events carry no data, only
//! what changed; the page reloads what it shows through the normal API, so access rules stay in one place.
//! shortcut: in-process channel, so with several server replicas a page only hears its own replica's writes;
//! move to Postgres LISTEN/NOTIFY when the server runs more than one replica.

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
    /// "traces", "logs", "run" or "dataset"; "all" when this stream fell behind and missed some.
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<Uuid>,
}

// Set on shutdown: ends every open stream, which graceful shutdown would otherwise wait on forever.
static STOP: LazyLock<watch::Sender<bool>> = LazyLock::new(|| watch::channel(false).0);

pub fn stop() {
    STOP.send_replace(true);
}

impl AppState {
    /// Announces a change. Never fails: with no page listening there is nobody to tell.
    pub fn live(&self, project: Uuid, kind: &'static str, id: Option<Uuid>) {
        let _ = self.events.send(Change { project, kind, id });
    }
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
                Ok(c) if c.project == p => serde_json::to_string(&c).unwrap_or_default(),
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
