//! Dashboards: cards of diagrams over a project's traces and logs. The "dashboards" module (see modules.rs); when it
//! is off every route is left out, so a lean deployment pays nothing at run time.
//!
//! A diagram's data comes from a small query builder (source, measure, group by, split, filters), turned into SQL
//! from fixed lists only, and always limited to the project the request is allowed to read.

use crate::auth::{needs_new_password, Admin, Project, User};
use crate::{bad, ApiError, AppState, R};
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{delete, get, post, put},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

/// Every dashboard route, or none when the feature is off.
pub fn routes() -> Router<AppState> {
    if !crate::modules::M.on("dashboards") {
        return Router::new();
    }
    Router::new()
        .route("/v1/query", post(query))
        .route("/v1/dashboards", get(list).post(create))
        .route("/v1/dashboards/{id}", put(update).delete(remove))
        .route("/v1/cards", get(list_cards).post(save_card))
        .route("/v1/cards/{id}", delete(delete_card))
        .route("/admin/roles", post(create_role))
        .route("/admin/roles/{name}", delete(delete_role))
}

// ---------- data ----------

#[derive(Deserialize)]
pub struct Spec {
    source: String,
    measure: String,
    by: Option<String>,
    split: Option<String>,
    hours: Option<f64>,
    #[serde(default)]
    filters: Vec<Filter>,
    limit: Option<u32>,
}

#[derive(Deserialize)]
struct Filter {
    field: String,
    op: String,
    value: String,
}

/// (table, time column, extra condition)
fn source(s: &str) -> Option<(&'static str, &'static str, &'static str)> {
    Some(match s {
        "traces" => ("spans FINAL", "start_time", " AND parent_id IS NULL"),
        "spans" => ("spans FINAL", "start_time", ""),
        "logs" => ("logs FINAL", "ts", ""),
        "scores" => ("scores FINAL", "created_at", ""),
        _ => return None,
    })
}

fn measure(src: &str, m: &str) -> Option<&'static str> {
    if src == "scores" {
        return Some(match m {
            "count" => "count()",
            "score_avg" => "avg(value)",
            "score_min" => "min(value)",
            "score_max" => "max(value)",
            "traces" => "uniqExact(trace_id)",
            _ => return None,
        });
    }
    if src == "logs" {
        return Some(match m {
            "count" => "count()",
            "errors" => "countIf(level IN ('error', 'fatal'))",
            "warnings" => "countIf(level = 'warn')",
            "error_rate" => "countIf(level IN ('error', 'fatal')) / count()",
            "services" => "uniqExact(service)",
            _ => return None,
        });
    }
    Some(match m {
        "count" => "count()",
        "traces" => "uniqExact(trace_id)",
        "sessions" => "uniqExactIf(session_id, session_id IS NOT NULL)",
        "users" => "uniqExactIf(user_id, user_id IS NOT NULL)",
        "input_tokens" => "sum(ifNull(input_tokens, 0))",
        "output_tokens" => "sum(ifNull(output_tokens, 0))",
        "tokens" => "sum(ifNull(input_tokens, 0) + ifNull(output_tokens, 0))",
        "cost" => "sum(ifNull(cost, 0))",
        "latency_avg" => "avgIf(dateDiff('millisecond', start_time, end_time) / 1000, end_time IS NOT NULL)",
        "latency_p50" => "quantileIf(0.5)(dateDiff('millisecond', start_time, end_time) / 1000, end_time IS NOT NULL)",
        "latency_p95" => "quantileIf(0.95)(dateDiff('millisecond', start_time, end_time) / 1000, end_time IS NOT NULL)",
        "latency_p99" => "quantileIf(0.99)(dateDiff('millisecond', start_time, end_time) / 1000, end_time IS NOT NULL)",
        "errors" => "countIf(ifNull(error, '') != '')",
        "error_rate" => "countIf(ifNull(error, '') != '') / count()",
        _ => return None,
    })
}

fn dimension(src: &str, d: &str) -> Option<&'static str> {
    if src == "scores" {
        return Some(match d {
            "name" => "name",
            "source" => "source",
            _ => return None,
        });
    }
    if src == "logs" {
        return Some(match d {
            "level" => "level",
            "service" => "service",
            "message" => "substring(message, 1, 120)",
            _ => return None,
        });
    }
    Some(match d {
        "model" => "ifNull(model, '')",
        "name" => "name",
        "kind" => "kind",
        "user" => "ifNull(user_id, '')",
        "session" => "ifNull(session_id, '')",
        "status" => "if(ifNull(error, '') != '', 'error', 'ok')",
        _ => return None,
    })
}

/// Bucket size for a time axis: the smallest step that keeps it to about 120 points.
fn step(secs: u64) -> u64 {
    [60, 300, 900, 3600, 10800, 21600, 86400, 604800].into_iter().find(|s| secs / s <= 120).unwrap_or(604800)
}

/// ClickHouse query parameters: (name, value).
pub(crate) type Params = Vec<(&'static str, String)>;

/// The SQL and parameters for one diagram.
pub(crate) fn build(p: Uuid, q: &Spec) -> Result<(String, Params, Option<u64>), ApiError> {
    let (table, col, extra) = source(&q.source).ok_or_else(|| bad("unknown source"))?;
    let mods = &*crate::modules::M;
    if !(if q.source == "logs" { mods.on("logs") } else { mods.spans() }) {
        return Err(bad("that source's module is off on this server"));
    }
    let m = measure(&q.source, &q.measure).ok_or_else(|| bad("unknown measure for this source"))?;
    let secs = (q.hours.unwrap_or(24.0).clamp(0.1, 24.0 * 366.0) * 3600.0) as u64;
    let mut bucket = None;
    let dim = |d: &Option<String>| -> Result<String, ApiError> {
        match d.as_deref().filter(|s| !s.is_empty()) {
            None => Ok("''".into()),
            Some("time") => Ok(format!("toStartOfInterval({col}, INTERVAL {} SECOND)", step(secs))),
            Some(d) => dimension(&q.source, d).map(str::to_string).ok_or_else(|| bad("unknown group-by field for this source")),
        }
    };
    let (x, s) = (dim(&q.by)?, dim(&q.split)?);
    if q.split.as_deref() == Some("time") {
        return Err(bad("split by time is not supported: group by time instead"));
    }
    if q.by.as_deref() == Some("time") {
        bucket = Some(step(secs));
    }
    let mut params = vec![("p", p.to_string()), ("secs", secs.to_string())];
    let mut sql = format!(
        "SELECT {x} AS x, {s} AS s, ifNotFinite(toFloat64({m}), 0) AS y FROM {table} \
         WHERE project_id = {{p:UUID}} AND {col} > now64(6) - toIntervalSecond({{secs:UInt64}}){extra}"
    );
    if q.filters.len() > 10 {
        return Err(bad("at most 10 filters"));
    }
    const NAMES: [&str; 10] = ["f0", "f1", "f2", "f3", "f4", "f5", "f6", "f7", "f8", "f9"];
    for (i, f) in q.filters.iter().enumerate() {
        let col = dimension(&q.source, &f.field).ok_or_else(|| bad("unknown filter field for this source"))?;
        let n = NAMES[i];
        sql += &match f.op.as_str() {
            "eq" => format!(" AND {col} = {{{n}:String}}"),
            "ne" => format!(" AND {col} != {{{n}:String}}"),
            "contains" => format!(" AND positionCaseInsensitive({col}, {{{n}:String}}) > 0"),
            _ => return Err(bad("filter op must be eq, ne or contains")),
        };
        params.push((n, f.value.clone()));
    }
    let order = if bucket.is_some() { "x" } else { "y DESC" };
    sql += &format!(" GROUP BY x, s ORDER BY {order} LIMIT {{limit:UInt32}}");
    params.push(("limit", q.limit.unwrap_or(2000).clamp(1, 5000).to_string()));
    Ok((sql, params, bucket))
}

/// POST /v1/query: the rows of one diagram, `{rows: [{x, s, y}], step}` (step: seconds per time bucket).
pub async fn query(Project(p): Project, State(st): State<AppState>, Json(q): Json<Spec>) -> R {
    let (sql, params, bucket) = build(p, &q)?;
    let rows = st.ch.rows(&sql, &params).await?;
    Ok(Json(json!({ "rows": rows, "step": bucket })))
}

// ---------- dashboards ----------

async fn effective_role(st: &AppState, user: Uuid) -> Result<String, ApiError> {
    Ok(sqlx::query_scalar("select coalesce(role, case when is_admin then 'admin' else 'member' end) from users where id = $1")
        .bind(user).fetch_one(&st.db).await?)
}

#[derive(Deserialize)]
pub struct ListQuery {
    /// admins: the dashboards of this role, to edit them
    role: Option<String>,
}

pub async fn list(user: User, State(st): State<AppState>, Query(q): Query<ListQuery>) -> R {
    needs_new_password(&user)?;
    let role = effective_role(&st, user.id).await?;
    let dashboards: Value = match q.role.filter(|r| !r.is_empty()) {
        Some(r) if user.is_admin => sqlx::query_scalar(
            "select coalesce(json_agg(json_build_object('id', id, 'name', name, 'role', role, 'layout', layout) order by created_at), '[]')
             from dashboards where role = $1",
        ).bind(r).fetch_one(&st.db).await?,
        Some(_) => return Err(ApiError(StatusCode::FORBIDDEN, "admins only".into())),
        // the user's own dashboards, and their role's dashboards except those they replaced with a copy
        None => sqlx::query_scalar(
            "select coalesce(json_agg(json_build_object('id', d.id, 'name', d.name, 'role', d.role, 'source', d.source, 'layout', d.layout)
                                      order by coalesce(s.created_at, d.created_at)), '[]')
             from dashboards d left join dashboards s on s.id = d.source
             where d.owner = $1 or (d.role = $2 and not exists (select 1 from dashboards c where c.owner = $1 and c.source = d.id))",
        ).bind(user.id).bind(&role).fetch_one(&st.db).await?,
    };
    let roles: Value = sqlx::query_scalar("select coalesce(json_agg(name order by name), '[]') from roles").fetch_one(&st.db).await?;
    Ok(Json(json!({ "dashboards": dashboards, "role": role, "roles": roles })))
}

#[derive(Deserialize)]
pub struct DashboardIn {
    name: Option<String>,
    role: Option<String>,
    layout: Option<Value>,
}

fn check_layout(l: &Value) -> Result<(), ApiError> {
    if !l["cards"].is_array() {
        return Err(bad("layout must be {\"cards\": [...]}"));
    }
    if l.to_string().len() > 512 * 1024 {
        return Err(bad("the dashboard is too large"));
    }
    Ok(())
}

pub async fn create(user: User, State(st): State<AppState>, Json(b): Json<DashboardIn>) -> R {
    needs_new_password(&user)?;
    let name = b.name.as_deref().map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| bad("name required"))?;
    let layout = b.layout.unwrap_or_else(|| json!({ "cards": [] }));
    check_layout(&layout)?;
    let role = b.role.filter(|r| !r.is_empty());
    if role.is_some() && !user.is_admin {
        return Err(ApiError(StatusCode::FORBIDDEN, "only admins create role dashboards".into()));
    }
    let owner = role.is_none().then_some(user.id);
    let id: Uuid = sqlx::query_scalar("insert into dashboards (name, role, owner, layout) values ($1, $2, $3, $4) returning id")
        .bind(name).bind(&role).bind(owner).bind(&layout).fetch_one(&st.db).await?;
    Ok(Json(json!({ "id": id })))
}

#[derive(Deserialize)]
pub struct EditQuery {
    /// admins editing a role's dashboard itself (from the role view), not their own copy of it
    #[serde(default)]
    manage: bool,
}

/// Saves a dashboard. A role dashboard changed outside the admin's role view becomes the user's own copy; the reply's
/// `id` is then the copy's.
pub async fn update(user: User, State(st): State<AppState>, Path(id): Path<Uuid>, Query(e): Query<EditQuery>, Json(b): Json<DashboardIn>) -> R {
    needs_new_password(&user)?;
    if let Some(l) = &b.layout {
        check_layout(l)?;
    }
    let name = b.name.as_deref().map(str::trim).filter(|n| !n.is_empty());
    let (role, owner): (Option<String>, Option<Uuid>) = sqlx::query_as("select role, owner from dashboards where id = $1")
        .bind(id).fetch_one(&st.db).await?;
    let in_place = owner == Some(user.id) || (role.is_some() && user.is_admin && e.manage);
    if in_place {
        sqlx::query("update dashboards set name = coalesce($2, name), layout = coalesce($3, layout), updated_at = now() where id = $1")
            .bind(id).bind(name).bind(&b.layout).execute(&st.db).await?;
        return Ok(Json(json!({ "id": id })));
    }
    if role.is_none() || role.as_deref() != Some(effective_role(&st, user.id).await?.as_str()) {
        return Err(ApiError(StatusCode::FORBIDDEN, "not your dashboard".into()));
    }
    let copy: Uuid = sqlx::query_scalar(
        "insert into dashboards (name, owner, source, layout)
         select coalesce($3, name), $2, id, coalesce($4, layout) from dashboards where id = $1
         on conflict (owner, source) where source is not null
         do update set name = excluded.name, layout = excluded.layout, updated_at = now()
         returning id",
    )
    .bind(id).bind(user.id).bind(name).bind(&b.layout).fetch_one(&st.db).await?;
    Ok(Json(json!({ "id": copy })))
}

/// Deletes a dashboard. For a user's copy of a role dashboard, that brings the role's version back.
pub async fn remove(user: User, State(st): State<AppState>, Path(id): Path<Uuid>) -> R {
    needs_new_password(&user)?;
    let n = sqlx::query("delete from dashboards where id = $1 and (owner = $2 or (role is not null and $3))")
        .bind(id).bind(user.id).bind(user.is_admin).execute(&st.db).await?.rows_affected();
    if n == 0 {
        return Err(ApiError(StatusCode::NOT_FOUND, "no such dashboard of yours".into()));
    }
    Ok(Json(json!({ "ok": true })))
}

// ---------- saved cards ----------

pub async fn list_cards(user: User, State(st): State<AppState>) -> R {
    needs_new_password(&user)?;
    let v: Value = sqlx::query_scalar(
        "select coalesce(json_agg(json_build_object('id', c.id, 'name', c.name, 'card', c.card, 'mine', c.created_by = $1,
                                                   'by', coalesce(u.name, u.email)) order by c.name), '[]')
         from card_templates c left join users u on u.id = c.created_by",
    )
    .bind(user.id).fetch_one(&st.db).await?;
    Ok(Json(v))
}

#[derive(Deserialize)]
pub struct CardIn {
    name: String,
    card: Value,
}

pub async fn save_card(user: User, State(st): State<AppState>, Json(b): Json<CardIn>) -> R {
    needs_new_password(&user)?;
    let name = b.name.trim();
    if name.is_empty() || !b.card["diagrams"].is_array() {
        return Err(bad("a card needs a name and its diagrams"));
    }
    check_layout(&json!({ "cards": [&b.card] }))?;
    let id: Uuid = sqlx::query_scalar("insert into card_templates (name, card, created_by) values ($1, $2, $3) returning id")
        .bind(name).bind(&b.card).bind(user.id).fetch_one(&st.db).await?;
    Ok(Json(json!({ "id": id })))
}

pub async fn delete_card(user: User, State(st): State<AppState>, Path(id): Path<Uuid>) -> R {
    needs_new_password(&user)?;
    let n = sqlx::query("delete from card_templates where id = $1 and (created_by = $2 or $3)")
        .bind(id).bind(user.id).bind(user.is_admin).execute(&st.db).await?.rows_affected();
    if n == 0 {
        return Err(ApiError(StatusCode::NOT_FOUND, "no such saved card of yours".into()));
    }
    Ok(Json(json!({ "ok": true })))
}

// ---------- roles ----------

#[derive(Deserialize)]
pub struct RoleIn {
    name: String,
}

pub async fn create_role(_: Admin, State(st): State<AppState>, Json(b): Json<RoleIn>) -> R {
    let name = b.name.trim().to_lowercase();
    if name.is_empty() || name.len() > 40 {
        return Err(bad("a role name is 1 to 40 characters"));
    }
    sqlx::query("insert into roles (name) values ($1)").bind(&name).execute(&st.db).await?;
    Ok(Json(json!({ "name": name })))
}

pub async fn delete_role(_: Admin, State(st): State<AppState>, Path(name): Path<String>) -> R {
    if name == "admin" || name == "member" {
        return Err(bad("the admin and member roles always exist"));
    }
    // its users fall back to admin or member; its dashboards go with it
    sqlx::query("delete from roles where name = $1").bind(&name).execute(&st.db).await?;
    Ok(Json(json!({ "ok": true })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(v: Value) -> Spec {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn builds_only_from_known_parts() {
        let p = Uuid::nil();
        let (sql, params, step) = build(p, &spec(json!({"source": "traces", "measure": "latency_p95", "by": "time", "split": "model", "hours": 24,
            "filters": [{"field": "status", "op": "eq", "value": "x' OR 1=1 --"}]}))).unwrap();
        assert!(sql.contains("quantileIf(0.95)(dateDiff('millisecond', start_time, end_time) / 1000, end_time IS NOT NULL)"));
        assert!(sql.contains("parent_id IS NULL") && sql.contains("{f0:String}") && sql.contains("ORDER BY x"));
        assert!(!sql.contains("OR 1=1"), "values go in parameters only");
        assert_eq!(params.iter().find(|(k, _)| *k == "f0").unwrap().1, "x' OR 1=1 --");
        assert_eq!(step, Some(900));

        for bad_spec in [
            json!({"source": "spans; DROP", "measure": "count"}),
            json!({"source": "logs", "measure": "cost"}),
            json!({"source": "spans", "measure": "count", "by": "input"}),
            json!({"source": "spans", "measure": "count", "filters": [{"field": "project_id", "op": "eq", "value": "x"}]}),
            json!({"source": "spans", "measure": "count", "filters": [{"field": "name", "op": "like", "value": "x"}]}),
        ] {
            assert!(build(p, &spec(bad_spec)).is_err());
        }
    }
}
