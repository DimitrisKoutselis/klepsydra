//! Klepsydra: LLM tracing, prompt registry, datasets and experiments.
//! Spans live in ClickHouse (ch.rs); tenants, users, prompts and datasets in Postgres, which builds those
//! JSON responses itself (json_agg / to_jsonb), so the server holds no row structs.

mod alerts;
mod auth;
mod ch;
mod dashboards;
mod experiments;
mod gelf;
mod live;
mod llm;
mod logs;
mod mask;
mod modules;
mod otlp;
mod playground;
mod retention;
mod review;
mod scores;
mod transfer;

use auth::{Admin, Project};
use axum::{
    extract::{DefaultBodyLimit, Path, Query, State},
    http::StatusCode,
    response::{Html, IntoResponse, Response},
    routing::{delete, get, post, put},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{postgres::PgPoolOptions, PgPool};
use std::{
    collections::HashMap,
    sync::{Arc, RwLock},
};
use uuid::Uuid;

#[derive(Clone)]
pub struct AppState {
    db: PgPool,
    ch: ch::Ch,
    http: reqwest::Client,
    auth: Arc<auth::AuthConfig>,
    admin_hash: Option<String>,
    // key hash -> (project, when cached). Entries expire after auth::KEY_CACHE, so a key revoked on another
    // replica stops working there within that time; this replica drops it at once.
    keys: Arc<RwLock<HashMap<String, (Uuid, std::time::Instant)>>>,
    // the model for server-side experiments and the LLM judge; None when not configured
    llm: Option<Arc<llm::Llm>>,
    // "something changed in project X": fans out to every open UI through /v1/live
    events: tokio::sync::broadcast::Sender<live::Change>,
}

#[tokio::main]
async fn main() {
    let auth = Arc::new(auth::AuthConfig::from_env());
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL is required");
    let max_conn = std::env::var("KLEPSYDRA_DB_POOL").ok().and_then(|v| v.parse().ok()).unwrap_or(20);
    let db = PgPoolOptions::new().max_connections(max_conn).connect(&url).await.expect("cannot connect to Postgres");
    sqlx::migrate!().run(&db).await.expect("migration failed");
    auth::bootstrap_admin(&db).await;
    let http = reqwest::Client::builder().timeout(std::time::Duration::from_secs(30)).build().unwrap();
    let ch = ch::Ch::connect(http.clone(), modules::M.clickhouse()).await;

    let admin_hash = std::env::var("KLEPSYDRA_ADMIN_TOKEN").ok().filter(|t| !t.is_empty()).map(|t| sha(&t));
    eprintln!("sign-in method: {} (self sign-up: {})", auth.method, auth.signup());
    let llm = llm::Llm::from_env().map(Arc::new);
    eprintln!("modules: {}", modules::M.list().join(", "));
    eprintln!("model providers: {}", llm.as_ref().map_or("off (set LLM_BASE_URL, AZURE_OPENAI_ENDPOINT, ANTHROPIC_API_KEY or AWS_REGION + keys)".into(), |l| l.names().join(", ")));
    let st = AppState { db, ch, http, auth, admin_hash, keys: Default::default(), llm, events: tokio::sync::broadcast::channel(1024).0 };

    live::listen(st.clone()).await;
    alerts::start(st.clone());
    if modules::M.on("logs") {
        gelf::start(st.clone()).await;
    }
    if modules::M.clickhouse() {
        tokio::spawn(retention::run(st.clone()));
    }

    let m = &*modules::M;
    // always on: sign-in, users, projects and their API keys
    let mut app = Router::new()
        .route("/health", get(|| async { "ok" }))
        .route("/auth/config", get(auth::config))
        .route("/auth/me", get(auth::me))
        .route("/auth/logout", post(auth::logout))
        .route("/auth/password", post(auth::login_password))
        .route("/auth/change-password", post(auth::change_password))
        .route("/auth/otp/request", post(auth::otp_request))
        .route("/auth/otp/verify", post(auth::otp_verify))
        .route("/auth/signup/request", post(auth::signup_request))
        .route("/auth/signup", post(auth::signup))
        .route("/auth/azure/login", get(auth::azure_login))
        .route("/auth/azure/callback", get(auth::azure_callback))
        .route("/admin/projects", get(list_projects).post(create_project))
        .route("/admin/projects/{id}", put(update_project))
        .route("/admin/projects/{id}/keys", get(list_keys).post(create_key))
        .route("/admin/projects/{id}/keys/{key}", delete(revoke_key))
        .route("/admin/users", get(auth::list_users).post(auth::create_user))
        .route("/admin/users/{id}", put(auth::update_user).delete(auth::delete_user));
    if m.on("ui") {
        app = app.route("/", get(|| async { Html(include_str!("../ui/index.html")) })).route("/v1/live", get(live::stream));
    }
    if m.spans() {
        app = app
            .route("/v1/ingest", post(ch::ingest))
            .route("/v1/models", get(list_models).post(set_model_price))
            .route("/v1/models/recompute", post(ch::recompute_costs))
            .route("/v1/scores", post(scores::create))
            .route("/v1/scores/{id}", delete(scores::remove));
    }
    // POST is OTLP trace ingest (an exporter's {endpoint}/v1/traces); GET lists traces
    match (m.spans(), m.on("traces")) {
        (true, true) => app = app.route("/v1/traces", get(ch::list_traces).post(otlp::ingest)),
        (true, false) => app = app.route("/v1/traces", post(otlp::ingest)),
        _ => {}
    }
    if m.on("traces") {
        app = app.route("/v1/traces/{id}", get(ch::get_trace));
    }
    if m.on("sessions") {
        app = app.route("/v1/sessions", get(ch::list_sessions));
    }
    if m.on("logs") {
        app = app.route("/v1/logs", get(logs::list).post(logs::ingest));
    }
    if m.on("prompts") {
        app = app
            .route("/v1/prompts", get(list_prompts).post(create_prompt))
            .route("/v1/prompts/{name}", get(get_prompt))
            .route("/v1/prompts/{name}/versions", get(list_prompt_versions))
            .route("/v1/prompts/{name}/labels", post(set_prompt_labels));
    }
    if m.on("datasets") {
        app = app
            .route("/v1/datasets", get(list_datasets).post(create_dataset))
            .route("/v1/datasets/{name}", get(get_dataset))
            .route("/v1/datasets/{name}/items", post(add_dataset_items));
    }
    if m.on("experiments") || m.on("playground") {
        app = app.route("/v1/llm", get(experiments::llm_info));
    }
    if m.on("experiments") {
        app = app
            .route("/v1/judge", post(experiments::judge_one))
            .route("/v1/datasets/{name}/experiments", post(experiments::start))
            .route("/v1/datasets/{name}/runs", get(list_runs).post(create_run))
            .route("/v1/runs", get(list_all_runs))
            .route("/v1/runs/{id}", get(get_run))
            .route("/v1/runs/{id}/items", post(add_run_item));
    }
    if m.on("transfer") {
        app = app
            .route("/admin/export", get(transfer::download))
            .route("/admin/import", post(transfer::import))
            .route("/admin/transfer", post(transfer::transfer))
            .route("/admin/pull", post(transfer::pull));
    }
    let app = app
        .merge(dashboards::routes())
        .merge(alerts::routes())
        .merge(review::routes())
        .merge(playground::routes())
        .layer(DefaultBodyLimit::max(20 * 1024 * 1024))
        .with_state(st);

    let addr = std::env::var("KLEPSYDRA_ADDR").unwrap_or_else(|_| "0.0.0.0:3000".into());
    let listener = tokio::net::TcpListener::bind(&addr).await.expect("cannot bind");
    eprintln!("klepsydra listening on {addr}");
    axum::serve(listener, app)
        .with_graceful_shutdown(async { tokio::signal::ctrl_c().await.ok(); live::stop(); })
        .await
        .unwrap();
}


// ---------- errors & helpers ----------

#[derive(Debug)]
pub struct ApiError(pub StatusCode, pub String);
pub type R = Result<Json<Value>, ApiError>;

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

impl From<sqlx::Error> for ApiError {
    fn from(e: sqlx::Error) -> Self {
        if let sqlx::Error::RowNotFound = e {
            return ApiError(StatusCode::NOT_FOUND, "not found".into());
        }
        if let sqlx::Error::Database(d) = &e {
            match d.code().as_deref() {
                Some("23505") => return ApiError(StatusCode::CONFLICT, d.message().into()),
                // 22xxx bad value, 23502 missing field, 23503 unknown reference: all caller errors
                Some(c) if c.starts_with("22") || c == "23502" || c == "23503" => {
                    return ApiError(StatusCode::BAD_REQUEST, d.message().into())
                }
                _ => {}
            }
        }
        internal(e)
    }
}

/// Logs the cause; the caller only sees "internal error".
pub fn internal(e: impl std::fmt::Display) -> ApiError {
    eprintln!("error: {e}");
    ApiError(StatusCode::INTERNAL_SERVER_ERROR, "internal error".into())
}
pub fn bad(msg: &str) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, msg.into())
}
pub fn sha(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}

#[derive(Deserialize)]
pub struct Page {
    session_id: Option<String>,
    limit: Option<i64>,
    offset: Option<i64>,
    /// Case-insensitive text search (traces: name, input, output, user, session; sessions: session id).
    q: Option<String>,
    /// Traces: "error" or "ok".
    status: Option<String>,
    /// Only the last N hours.
    since_h: Option<u32>,
    min_latency: Option<f64>,
    min_cost: Option<f64>,
    /// A column name from the endpoint's whitelist; "asc" or "desc".
    sort: Option<String>,
    dir: Option<String>,
}
impl Page {
    pub(crate) fn order(&self, allowed: &[(&str, &str)], default: &str) -> String {
        let col = self.sort.as_deref().and_then(|s| allowed.iter().find(|(k, _)| *k == s)).map_or(default, |(_, e)| e);
        let dir = if self.dir.as_deref() == Some("asc") { "ASC" } else { "DESC" };
        format!("{col} {dir}")
    }
    fn limit(&self) -> i64 {
        self.limit.unwrap_or(50).clamp(1, 500)
    }
    fn offset(&self) -> i64 {
        self.offset.unwrap_or(0).max(0)
    }
}

// ---------- admin: tenants ----------

#[derive(Deserialize)]
struct NewProject {
    name: String,
}

async fn new_key(db: &PgPool, project: Uuid) -> Result<String, ApiError> {
    let key = format!("ak_{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    // the prefix (32 of the key's 244 random bits) lets people tell their keys apart; it cannot rebuild the key
    sqlx::query("insert into api_keys (hash, project_id, prefix) values ($1, $2, $3)")
        .bind(sha(&key)).bind(project).bind(&key[..11]).execute(db).await?;
    Ok(key)
}

async fn list_keys(_: Admin, State(st): State<AppState>, Path(id): Path<Uuid>) -> R {
    let v = sqlx::query_scalar(
        "select coalesce(json_agg(json_build_object('id', id, 'prefix', prefix, 'created_at', created_at) order by created_at), '[]')
         from api_keys where project_id = $1",
    )
    .bind(id).fetch_one(&st.db).await?;
    Ok(Json(v))
}

/// Revokes at once on this replica; other replicas stop accepting the key when their cache entry expires.
async fn revoke_key(_: Admin, State(st): State<AppState>, Path((id, key)): Path<(Uuid, Uuid)>) -> R {
    let hash: String = sqlx::query_scalar("delete from api_keys where project_id = $1 and id = $2 returning hash")
        .bind(id).bind(key).fetch_one(&st.db).await?;
    st.keys.write().unwrap().remove(&hash);
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct ProjectSettings {
    /// None: keep data forever.
    retention_days: Option<i32>,
    #[serde(default)]
    judge_sample_rate: f64,
    judge_criteria: Option<String>,
    judge_model: Option<String>,
}

/// PUT /admin/projects/{id}: replaces the project's settings.
async fn update_project(_: Admin, State(st): State<AppState>, Path(id): Path<Uuid>, Json(b): Json<ProjectSettings>) -> R {
    let blank = |s: Option<String>| s.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let v: Value = sqlx::query_scalar(
        "update projects set retention_days = $2, judge_sample_rate = $3, judge_criteria = $4, judge_model = $5 where id = $1
         returning to_jsonb(projects)",
    )
    .bind(id).bind(b.retention_days).bind(b.judge_sample_rate).bind(blank(b.judge_criteria)).bind(blank(b.judge_model))
    .fetch_one(&st.db).await?;
    if let (Some(days), true) = (b.retention_days, modules::M.clickhouse()) {
        let st = st.clone();
        tokio::spawn(async move { retention::apply(&st, id, days).await });
    }
    Ok(Json(v))
}

async fn create_project(_: Admin, State(st): State<AppState>, Json(b): Json<NewProject>) -> R {
    let id: Uuid = sqlx::query_scalar("insert into projects (name) values ($1) returning id").bind(&b.name).fetch_one(&st.db).await?;
    let key = new_key(&st.db, id).await?;
    Ok(Json(json!({ "project_id": id, "name": b.name, "api_key": key })))
}

async fn create_key(_: Admin, State(st): State<AppState>, Path(id): Path<Uuid>) -> R {
    Ok(Json(json!({ "project_id": id, "api_key": new_key(&st.db, id).await? })))
}

async fn list_projects(_: Admin, State(st): State<AppState>) -> R {
    let v = sqlx::query_scalar("select coalesce(json_agg(p order by p.created_at), '[]') from projects p").fetch_one(&st.db).await?;
    Ok(Json(v))
}

// ---------- prompts ----------

#[derive(Deserialize)]
struct NewPrompt {
    name: String,
    template: Value,
    config: Option<Value>,
    #[serde(default)]
    labels: Vec<String>,
}

async fn create_prompt(Project(p): Project, State(st): State<AppState>, Json(b): Json<NewPrompt>) -> R {
    if !(b.template.is_string() || b.template.is_array()) {
        return Err(bad("template must be a string or a list of chat messages"));
    }
    // A label moves: strip it from older versions, then insert the next version carrying it.
    let v = sqlx::query_scalar(
        r#"with strip as (
             update prompts set labels = array(select unnest(labels) except select unnest($5::text[]))
             where project_id = $1 and name = $2 and labels && $5::text[])
           insert into prompts (project_id, name, version, template, config, labels)
           select $1, $2, coalesce(max(version), 0) + 1, $3, coalesce($4, '{}'::jsonb), array(select distinct unnest($5::text[]))
           from prompts where project_id = $1 and name = $2
           returning to_jsonb(prompts) - 'project_id'"#,
    )
    .bind(p).bind(&b.name).bind(&b.template).bind(&b.config).bind(&b.labels)
    .fetch_one(&st.db).await?;
    Ok(Json(v))
}

#[derive(Deserialize)]
struct PromptQuery {
    version: Option<i32>,
    label: Option<String>,
}

async fn get_prompt(Project(p): Project, State(st): State<AppState>, Path(name): Path<String>, Query(q): Query<PromptQuery>) -> R {
    // No version or label: the latest version.
    let v = sqlx::query_scalar(
        r#"select to_jsonb(p) - 'project_id' from prompts p
           where project_id = $1 and name = $2 and ($3::int is null or version = $3) and ($4::text is null or $4 = any(labels))
           order by version desc limit 1"#,
    )
    .bind(p).bind(&name).bind(q.version).bind(&q.label)
    .fetch_one(&st.db).await?;
    Ok(Json(v))
}

async fn list_prompt_versions(Project(p): Project, State(st): State<AppState>, Path(name): Path<String>) -> R {
    let v = sqlx::query_scalar(
        "select coalesce(json_agg(to_jsonb(p) - 'project_id' order by version desc), '[]') from prompts p where project_id = $1 and name = $2",
    )
    .bind(p).bind(&name).fetch_one(&st.db).await?;
    Ok(Json(v))
}

async fn list_prompts(Project(p): Project, State(st): State<AppState>) -> R {
    let v = sqlx::query_scalar(
        r#"select coalesce(json_agg(t order by t.name), '[]') from (
             select p.name, max(p.version) latest_version, max(p.created_at) updated_at,
                    coalesce(jsonb_object_agg(l.label, p.version) filter (where l.label is not null), '{}') labels
             from prompts p left join lateral unnest(p.labels) l(label) on true
             where p.project_id = $1 group by p.name) t"#,
    )
    .bind(p).fetch_one(&st.db).await?;
    Ok(Json(v))
}

#[derive(Deserialize)]
struct SetLabels {
    version: i32,
    labels: Vec<String>,
}

async fn set_prompt_labels(Project(p): Project, State(st): State<AppState>, Path(name): Path<String>, Json(b): Json<SetLabels>) -> R {
    let v = sqlx::query_scalar(
        r#"with strip as (
             update prompts set labels = array(select unnest(labels) except select unnest($4::text[]))
             where project_id = $1 and name = $2 and version <> $3 and labels && $4::text[])
           update prompts set labels = array(select distinct unnest(labels || $4::text[]))
           where project_id = $1 and name = $2 and version = $3
           returning to_jsonb(prompts) - 'project_id'"#,
    )
    .bind(p).bind(&name).bind(b.version).bind(&b.labels)
    .fetch_one(&st.db).await?;
    Ok(Json(v))
}

// ---------- datasets & experiments ----------

#[derive(Deserialize)]
struct NewDataset {
    name: String,
    description: Option<String>,
}

async fn create_dataset(Project(p): Project, State(st): State<AppState>, Json(b): Json<NewDataset>) -> R {
    let v = sqlx::query_scalar(
        "insert into datasets (project_id, name, description) values ($1, $2, $3) returning to_jsonb(datasets) - 'project_id'",
    )
    .bind(p).bind(&b.name).bind(&b.description).fetch_one(&st.db).await?;
    Ok(Json(v))
}

async fn list_datasets(Project(p): Project, State(st): State<AppState>) -> R {
    let v = sqlx::query_scalar(
        r#"select coalesce(json_agg(to_jsonb(d) - 'project_id'
                    || jsonb_build_object('items', (select count(*) from dataset_items i where i.dataset_id = d.id))
                    order by d.created_at desc), '[]')
           from datasets d where project_id = $1"#,
    )
    .bind(p).fetch_one(&st.db).await?;
    Ok(Json(v))
}

/// The dataset with `item_count` and its items, oldest first. `limit`/`offset` page the items (the UI); without
/// `limit` every item comes back, which the SDK's run_experiment relies on.
async fn get_dataset(Project(p): Project, State(st): State<AppState>, Path(name): Path<String>, Query(q): Query<Page>) -> R {
    let v = sqlx::query_scalar(
        r#"select to_jsonb(d) - 'project_id' || jsonb_build_object(
                 'item_count', (select count(*) from dataset_items i where i.dataset_id = d.id),
                 'items', coalesce((select jsonb_agg(to_jsonb(i) - 'dataset_id' order by i.created_at, i.id) from (
                     select * from dataset_items i where i.dataset_id = d.id order by i.created_at, i.id limit $3 offset $4) i), '[]'))
           from datasets d where project_id = $1 and name = $2"#,
    )
    .bind(p).bind(&name).bind(q.limit.map(|l| l.clamp(1, 500))).bind(q.offset()).fetch_one(&st.db).await?;
    Ok(Json(v))
}

async fn add_dataset_items(Project(p): Project, State(st): State<AppState>, Path(name): Path<String>, Json(b): Json<Value>) -> R {
    let items = b.get("items").and_then(Value::as_array).ok_or_else(|| bad(r#"body must be {"items": [...]}"#))?;
    let n = sqlx::query(
        r#"insert into dataset_items (dataset_id, input, expected_output, metadata)
           select d.id, x.input, x.expected_output, x.metadata
           from datasets d, jsonb_to_recordset($3::jsonb) x(input jsonb, expected_output jsonb, metadata jsonb)
           where d.project_id = $1 and d.name = $2"#,
    )
    .bind(p).bind(&name).bind(&b["items"])
    .execute(&st.db).await?.rows_affected();
    if n == 0 && !items.is_empty() {
        return Err(ApiError(StatusCode::NOT_FOUND, "dataset not found".into()));
    }
    st.live(p, "dataset", None);
    Ok(Json(json!({ "added": n })))
}

#[derive(Deserialize)]
struct NewRun {
    name: String,
    metadata: Option<Value>,
}

async fn create_run(Project(p): Project, State(st): State<AppState>, Path(ds): Path<String>, Json(b): Json<NewRun>) -> R {
    let v = sqlx::query_scalar(
        r#"insert into runs (dataset_id, name, metadata) select id, $3, $4 from datasets where project_id = $1 and name = $2
           returning to_jsonb(runs)"#,
    )
    .bind(p).bind(&ds).bind(&b.name).bind(&b.metadata)
    .fetch_one(&st.db).await?;
    st.live(p, "run", None);
    Ok(Json(v))
}

async fn list_runs(Project(p): Project, State(st): State<AppState>, Path(ds): Path<String>) -> R {
    runs_json(&st, p, Some(&ds)).await.map(Json)
}

/// Every run of the project, newest first: the Experiments page.
async fn list_all_runs(Project(p): Project, State(st): State<AppState>) -> R {
    runs_json(&st, p, None).await.map(Json)
}

fn sum_mean(vals: impl Iterator<Item = Option<f64>> + Clone) -> (Value, Value) {
    let v: Vec<f64> = vals.flatten().collect();
    if v.is_empty() {
        return (Value::Null, Value::Null);
    }
    let s: f64 = v.iter().sum();
    (json!(s), json!(s / v.len() as f64))
}

/// Per run: mean of each score and failed items (Postgres), then cost, tokens and mean latency of its traces (ClickHouse).
async fn runs_json(st: &AppState, p: Uuid, ds: Option<&str>) -> Result<Value, ApiError> {
    let mut runs: Value = sqlx::query_scalar(
        r#"select coalesce(json_agg(t order by t.created_at desc), '[]') from (
             select r.id, r.name, r.metadata, r.created_at, d.name dataset,
                    (select count(*) from run_items x where x.run_id = r.id) items,
                    (select count(*) from run_items x where x.run_id = r.id and x.output is null) failed,
                    (select coalesce(jsonb_object_agg(k, a), '{}') from (
                        select e.key k, avg(e.value::text::float8) a
                        from run_items x, jsonb_each(x.scores) e where x.run_id = r.id group by e.key) z) avg_scores,
                    (select coalesce(array_agg(x.trace_id) filter (where x.trace_id is not null), '{}')
                     from run_items x where x.run_id = r.id) trace_ids
             from runs r join datasets d on d.id = r.dataset_id
             where d.project_id = $1 and ($2::text is null or d.name = $2)) t"#,
    )
    .bind(p).bind(ds).fetch_one(&st.db).await?;
    let runs_arr = runs.as_array_mut().unwrap();
    let traces: Vec<Uuid> = runs_arr.iter()
        .flat_map(|r| r["trace_ids"].as_array().into_iter().flatten().filter_map(|t| t.as_str()?.parse().ok()))
        .collect();
    let stats = ch::trace_stats(st, p, &traces).await?;
    for run in runs_arr.iter_mut() {
        let mine: Vec<ch::TraceStat> = run["trace_ids"].as_array().into_iter().flatten()
            .filter_map(|t| stats.get(&t.as_str()?.parse().ok()?).copied()).collect();
        let obj = run.as_object_mut().unwrap();
        obj.remove("trace_ids");
        obj.insert("cost".into(), sum_mean(mine.iter().map(|s| s.cost)).0);
        obj.insert("avg_latency_s".into(), sum_mean(mine.iter().map(|s| s.latency)).1);
        obj.insert("input_tokens".into(), sum_mean(mine.iter().map(|s| s.input_tokens)).0);
        obj.insert("output_tokens".into(), sum_mean(mine.iter().map(|s| s.output_tokens)).0);
    }
    Ok(runs)
}

async fn get_run(Project(p): Project, State(st): State<AppState>, Path(id): Path<Uuid>) -> R {
    let mut v: Value = sqlx::query_scalar(
        r#"select to_jsonb(r) || jsonb_build_object('dataset', d.name, 'items', coalesce((
                 select jsonb_agg(jsonb_build_object('item_id', i.id, 'input', i.input, 'expected_output', i.expected_output,
                                  'output', x.output, 'scores', x.scores, 'trace_id', x.trace_id) order by i.created_at)
                 from run_items x join dataset_items i on i.id = x.item_id where x.run_id = r.id), '[]'))
           from runs r join datasets d on d.id = r.dataset_id where r.id = $2 and d.project_id = $1"#,
    )
    .bind(p).bind(id).fetch_one(&st.db).await?;
    // Each item's cost, tokens and latency, from its trace.
    let items = v["items"].as_array_mut().unwrap();
    let traces: Vec<Uuid> = items.iter().filter_map(|i| i["trace_id"].as_str()?.parse().ok()).collect();
    let stats = ch::trace_stats(&st, p, &traces).await?;
    for i in items.iter_mut() {
        let s = i["trace_id"].as_str().and_then(|t| t.parse().ok()).and_then(|t: Uuid| stats.get(&t).copied()).unwrap_or_default();
        let o = i.as_object_mut().unwrap();
        o.insert("cost".into(), json!(s.cost));
        o.insert("latency_s".into(), json!(s.latency));
        o.insert("input_tokens".into(), json!(s.input_tokens));
        o.insert("output_tokens".into(), json!(s.output_tokens));
    }
    Ok(Json(v))
}

#[derive(Deserialize)]
struct RunItem {
    item_id: Uuid,
    trace_id: Option<Uuid>,
    output: Option<Value>,
    #[serde(default)]
    scores: serde_json::Map<String, Value>,
}

async fn add_run_item(Project(p): Project, State(st): State<AppState>, Path(id): Path<Uuid>, Json(b): Json<RunItem>) -> R {
    if !b.scores.values().all(Value::is_number) {
        return Err(bad("scores must map names to numbers"));
    }
    // The item must belong to the run's own dataset, which must belong to this tenant.
    let run: Option<String> = sqlx::query_scalar(
        r#"insert into run_items (run_id, item_id, trace_id, output, scores)
           select r.id, i.id, $4, $5, $6 from runs r
           join datasets d on d.id = r.dataset_id and d.project_id = $1
           join dataset_items i on i.id = $3 and i.dataset_id = r.dataset_id
           where r.id = $2
           on conflict (run_id, item_id) do update set trace_id = excluded.trace_id, output = excluded.output, scores = excluded.scores
           returning (select name from runs where id = $2)"#,
    )
    .bind(p).bind(id).bind(b.item_id).bind(b.trace_id).bind(&b.output).bind(Value::Object(b.scores.clone()))
    .fetch_optional(&st.db).await?;
    let Some(run) = run else {
        return Err(ApiError(StatusCode::NOT_FOUND, "run or dataset item not found".into()));
    };
    if let Some(trace) = b.trace_id.filter(|_| modules::M.clickhouse()) {
        scores::store_run(&st, p, trace, &run, &b.scores).await?;
    }
    st.live(p, "run", Some(id));
    Ok(Json(json!({ "ok": true })))
}

// ---------- model prices ----------

#[derive(Deserialize)]
struct Price {
    model: String,
    input_per_mtok: f64,
    cached_input_per_mtok: Option<f64>,
    output_per_mtok: f64,
}

async fn list_models(Project(p): Project, State(st): State<AppState>) -> R {
    let v = sqlx::query_scalar(
        r#"select coalesce(json_agg(jsonb_build_object('model', model, 'input_per_mtok', input_per_mtok,
                  'cached_input_per_mtok', cached_input_per_mtok, 'output_per_mtok', output_per_mtok, 'scope', case when project_id is null then 'global' else 'project' end)
                  order by model), '[]')
           from model_prices where project_id is null or project_id = $1"#,
    )
    .bind(p).fetch_one(&st.db).await?;
    Ok(Json(v))
}

async fn set_model_price(Project(p): Project, State(st): State<AppState>, Json(b): Json<Price>) -> R {
    if b.model.is_empty() || b.input_per_mtok < 0.0 || b.output_per_mtok < 0.0 || b.cached_input_per_mtok.is_some_and(|c| c < 0.0) {
        return Err(bad("model must be non-empty and prices non-negative"));
    }
    // Applies to spans ingested from now on; POST /v1/models/recompute reprices the stored ones.
    sqlx::query(
        r#"insert into model_prices (project_id, model, input_per_mtok, cached_input_per_mtok, output_per_mtok) values ($1, $2, $3, $4, $5)
           on conflict (project_id, model) do update set input_per_mtok = excluded.input_per_mtok,
               cached_input_per_mtok = excluded.cached_input_per_mtok, output_per_mtok = excluded.output_per_mtok"#,
    )
    .bind(p).bind(&b.model).bind(b.input_per_mtok).bind(b.cached_input_per_mtok).bind(b.output_per_mtok)
    .execute(&st.db).await?;
    Ok(Json(json!({ "ok": true })))
}
