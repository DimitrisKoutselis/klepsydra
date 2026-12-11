//! Scores on traces: a user's thumbs up, a reviewer's annotation, the online LLM judge's grade. Stored in ClickHouse
//! beside the spans, so dashboards can chart them and retention removes them with their traces.

use crate::{auth::Project, bad, ApiError, AppState, R};
use axum::{
    extract::{Path, State},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

#[derive(Deserialize)]
pub struct NewScore {
    /// Give one to replace an earlier score (say, a user changes their vote).
    id: Option<Uuid>,
    trace_id: Uuid,
    span_id: Option<Uuid>,
    name: String,
    /// A number, or true / false (1 / 0).
    value: Value,
    comment: Option<String>,
    source: Option<String>,
}

pub async fn create(Project(p): Project, State(st): State<AppState>, Json(b): Json<NewScore>) -> R {
    let value = match &b.value {
        Value::Bool(v) => *v as u8 as f64,
        v => v.as_f64().filter(|v| v.is_finite()).ok_or_else(|| bad("value must be a number or true/false"))?,
    };
    let name = b.name.trim();
    if name.is_empty() || name.len() > 100 {
        return Err(bad("name must be 1 to 100 characters"));
    }
    let id = b.id.unwrap_or_else(Uuid::new_v4);
    let source: String = b.source.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("api").chars().take(32).collect();
    store(&st, p, id, b.trace_id, b.span_id, name, value, b.comment.as_deref().unwrap_or(""), &source).await?;
    Ok(Json(json!({ "id": id })))
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn store(st: &AppState, p: Uuid, id: Uuid, trace: Uuid, span: Option<Uuid>, name: &str, value: f64, comment: &str, source: &str)
    -> Result<(), ApiError> {
    let row = json!({ "project_id": p, "id": id, "trace_id": trace, "span_id": span, "name": name, "value": value,
                      "comment": comment, "source": source });
    st.ch.send(format!("{row}\n"), Some("INSERT INTO scores FORMAT JSONEachRow"), &[], true).await?;
    st.live(p, "traces", Some(trace));
    Ok(())
}

pub async fn remove(Project(p): Project, State(st): State<AppState>, Path(id): Path<Uuid>) -> R {
    st.ch.send("DELETE FROM scores WHERE project_id = {p:UUID} AND id = {id:UUID}".into(), None,
               &[("p", p.to_string()), ("id", id.to_string())], true).await?;
    st.live(p, "traces", None);
    Ok(Json(json!({ "ok": true })))
}
