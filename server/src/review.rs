//! Review queues, the "review" module: traces waiting for a person to score them. A queue names the scores its
//! reviewers fill in (each 0 to 1); traces get in by hand (a trace's "Add to review") or as a random sample. Each
//! reviewer is handed the next free trace, held for them 15 minutes, so two reviewers never score the same one. The
//! scores land beside every other score (source "review"), so traces, dashboards and alerts see them.

use crate::auth::{Project, User};
use crate::{bad, ApiError, AppState, R};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    routing::{delete, get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use uuid::Uuid;

pub fn routes() -> Router<AppState> {
    if !crate::modules::M.on("review") {
        return Router::new();
    }
    Router::new()
        .route("/v1/review", get(list).post(create))
        .route("/v1/review/{queue}", delete(remove))
        .route("/v1/review/{queue}/items", post(add))
        .route("/v1/review/{queue}/next", post(next))
        .route("/v1/review/{queue}/items/{trace}", post(finish))
}

async fn list(Project(p): Project, State(st): State<AppState>) -> R {
    let v = sqlx::query_scalar(
        r#"select coalesce(json_agg(q order by q.created_at), '[]') from (
             select q.id, q.name, q.scores, q.created_at,
                    count(i.*) filter (where i.status = 'pending') pending,
                    count(i.*) filter (where i.status = 'done') done,
                    count(i.*) filter (where i.status = 'skipped') skipped
             from review_queues q left join review_items i on i.queue_id = q.id
             where q.project_id = $1 group by q.id) q"#,
    )
    .bind(p).fetch_one(&st.db).await?;
    Ok(Json(v))
}

#[derive(Deserialize)]
pub struct NewQueue {
    name: String,
    scores: Vec<String>,
}

async fn create(Project(p): Project, State(st): State<AppState>, Json(b): Json<NewQueue>) -> R {
    let scores: Vec<String> = b.scores.iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    if b.name.trim().is_empty() || scores.is_empty() || scores.iter().any(|s| s.len() > 100) {
        return Err(bad("a queue needs a name and at least one score name (up to 100 characters each)"));
    }
    let v = sqlx::query_scalar("insert into review_queues (project_id, name, scores) values ($1, $2, $3) returning to_jsonb(review_queues)")
        .bind(p).bind(b.name.trim()).bind(&scores).fetch_one(&st.db).await?;
    st.live(p, "review", None);
    Ok(Json(v))
}

async fn remove(Project(p): Project, State(st): State<AppState>, Path(q): Path<Uuid>) -> R {
    sqlx::query("delete from review_queues where project_id = $1 and id = $2").bind(p).bind(q).execute(&st.db).await?;
    st.live(p, "review", None);
    Ok(Json(json!({ "ok": true })))
}

/// The queue, if it belongs to the project: (score names).
async fn queue(st: &AppState, p: Uuid, q: Uuid) -> Result<Vec<String>, ApiError> {
    sqlx::query_scalar("select scores from review_queues where project_id = $1 and id = $2").bind(p).bind(q)
        .fetch_optional(&st.db).await?.ok_or(ApiError(StatusCode::NOT_FOUND, "review queue not found".into()))
}

#[derive(Deserialize)]
pub struct AddItems {
    /// These traces...
    #[serde(default)]
    trace_ids: Vec<Uuid>,
    /// ...and/or this many random traces of the last `hours` (default 24), optionally only "error" or "ok" ones.
    sample: Option<u32>,
    hours: Option<u32>,
    status: Option<String>,
}

async fn add(Project(p): Project, State(st): State<AppState>, Path(q): Path<Uuid>, Json(b): Json<AddItems>) -> R {
    queue(&st, p, q).await?;
    let mut ids = b.trace_ids;
    if let Some(n) = b.sample.filter(|n| *n > 0) {
        let status = match b.status.as_deref() {
            Some("error") => " AND ifNull(error, '') != ''",
            Some("ok") => " AND ifNull(error, '') = ''",
            _ => "",
        };
        let rows = st.ch.rows(
            &format!("SELECT DISTINCT trace_id FROM spans FINAL WHERE project_id = {{p:UUID}} AND parent_id IS NULL \
                      AND start_time > now64(6) - toIntervalHour({{h:UInt32}}){status} ORDER BY rand() LIMIT {{n:UInt32}}"),
            &[("p", p.to_string()), ("h", b.hours.unwrap_or(24).clamp(1, 24 * 366).to_string()), ("n", n.min(1000).to_string())],
        ).await?;
        ids.extend(rows.iter().filter_map(|r| r["trace_id"].as_str()?.parse::<Uuid>().ok()));
    }
    if ids.len() > 5000 {
        return Err(bad("at most 5000 traces at once"));
    }
    // a trace already in the queue stays as it is, done or not
    let added = sqlx::query("insert into review_items (queue_id, trace_id) select $1, unnest($2::uuid[]) on conflict do nothing")
        .bind(q).bind(&ids).execute(&st.db).await?.rows_affected();
    st.live(p, "review", Some(q));
    Ok(Json(json!({ "added": added })))
}

/// Hands this reviewer the oldest pending trace nobody else holds: `{trace_id}`, or `{trace_id: null}` when none is left.
async fn next(user: User, Project(p): Project, State(st): State<AppState>, Path(q): Path<Uuid>) -> R {
    queue(&st, p, q).await?;
    let trace: Option<Uuid> = sqlx::query_scalar(
        r#"update review_items set locked_by = $2, locked_at = now()
           where (queue_id, trace_id) = (
             select queue_id, trace_id from review_items
             where queue_id = $1 and status = 'pending'
               and (locked_by is null or locked_by = $2 or locked_at < now() - interval '15 minutes')
             order by (locked_by = $2) desc nulls last, created_at limit 1
             for update skip locked)
           returning trace_id"#,
    )
    .bind(q).bind(user.id).fetch_optional(&st.db).await?;
    Ok(Json(json!({ "trace_id": trace })))
}

#[derive(Deserialize)]
pub struct Done {
    #[serde(default)]
    scores: Map<String, Value>,
    comment: Option<String>,
    /// Leave it unscored (a trace that is gone, or one the reviewer cannot judge).
    #[serde(default)]
    skip: bool,
}

async fn finish(user: User, Project(p): Project, State(st): State<AppState>, Path((q, trace)): Path<(Uuid, Uuid)>, Json(b): Json<Done>) -> R {
    let names = queue(&st, p, q).await?;
    if !b.skip {
        let mut rows = String::new();
        for name in &names {
            let Some(v) = b.scores.get(name) else { continue };
            let v = v.as_f64().filter(|v| (0.0..=1.0).contains(v)).ok_or_else(|| bad(&format!("{name} must be a number from 0 to 1")))?;
            // one score per queue, trace and name: reviewing again replaces it
            let h = <sha2::Sha256 as sha2::Digest>::digest(format!("{q}:{trace}:{name}").as_bytes());
            rows += &json!({ "project_id": p, "id": Uuid::from_slice(&h[..16]).unwrap(), "trace_id": trace, "span_id": null,
                             "name": name, "value": v, "comment": b.comment.as_deref().unwrap_or(""), "source": "review" }).to_string();
            rows.push('\n');
        }
        if rows.is_empty() {
            return Err(bad("give at least one score, or skip"));
        }
        st.ch.send(rows, Some("INSERT INTO scores FORMAT JSONEachRow"), &[], true).await?;
        st.live(p, "traces", Some(trace));
    }
    let n = sqlx::query("update review_items set status = $3, done_by = $4, done_at = now(), locked_by = null where queue_id = $1 and trace_id = $2")
        .bind(q).bind(trace).bind(if b.skip { "skipped" } else { "done" }).bind(user.id).execute(&st.db).await?.rows_affected();
    if n == 0 {
        return Err(ApiError(StatusCode::NOT_FOUND, "that trace is not in this queue".into()));
    }
    st.live(p, "review", Some(q));
    Ok(Json(json!({ "ok": true })))
}
