//! Spans in ClickHouse, over its HTTP interface. Queries use server-side parameters ({name:Type}), never string pasting.

use crate::{auth::Project, internal, ApiError, AppState, Page, R};
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    Json,
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use uuid::Uuid;

#[derive(Clone)]
pub struct Ch {
    http: reqwest::Client,
    url: String,
    db: String,
    user: String,
    password: String,
}

// shortcut: idempotent DDL at startup instead of versioned ClickHouse migrations; add those on the first schema change.
const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS spans (
    project_id UUID,
    id UUID,
    trace_id UUID,
    parent_id Nullable(UUID),
    session_id Nullable(String),
    user_id Nullable(String),
    kind LowCardinality(String),
    name String,
    model LowCardinality(Nullable(String)),
    input String CODEC(ZSTD(3)),     -- JSON text, '' when absent
    output String CODEC(ZSTD(3)),
    metadata String CODEC(ZSTD(3)),
    error Nullable(String),
    start_time DateTime64(6, 'UTC'),
    end_time Nullable(DateTime64(6, 'UTC')),
    input_tokens Nullable(UInt32),
    output_tokens Nullable(UInt32),
    cost Nullable(Float64),           -- USD
    ingested_at DateTime64(3, 'UTC') DEFAULT now64(3),
    INDEX idx_trace trace_id TYPE bloom_filter GRANULARITY 1,
    INDEX idx_session session_id TYPE bloom_filter GRANULARITY 1
) ENGINE = ReplacingMergeTree(ingested_at)
PARTITION BY toYYYYMM(start_time)
ORDER BY (project_id, toDate(start_time), trace_id, id)
"#;

// Columns added after the first release: tables made by an older version get them at startup.
const ALTERS: [&str; 2] = [
    // the part of input_tokens read from a prompt cache
    "ALTER TABLE spans ADD COLUMN IF NOT EXISTS cached_input_tokens Nullable(UInt32) AFTER input_tokens",
    // the client sent the cost itself: recomputing prices leaves it alone
    "ALTER TABLE spans ADD COLUMN IF NOT EXISTS cost_given Bool DEFAULT false AFTER cost",
];

/// Scores on traces: user feedback, human annotations, the online LLM judge. Upserted by id.
const SCORES: &str = r#"
CREATE TABLE IF NOT EXISTS scores (
    project_id UUID,
    id UUID,
    trace_id UUID,
    span_id Nullable(UUID),
    name LowCardinality(String),
    value Float64,
    comment String,
    source LowCardinality(String),    -- api, human or judge
    created_at DateTime64(3, 'UTC') DEFAULT now64(3),
    ingested_at DateTime64(3, 'UTC') DEFAULT now64(3)
) ENGINE = ReplacingMergeTree(ingested_at)
ORDER BY (project_id, trace_id, id)
"#;

impl Ch {
    /// With `needed` false (no module stores traces or logs) ClickHouse is never contacted.
    pub async fn connect(http: reqwest::Client, needed: bool) -> Self {
        let env = |k: &str, d: &str| std::env::var(k).unwrap_or_else(|_| d.into());
        let ch = Ch {
            http,
            url: env("CLICKHOUSE_URL", "http://clickhouse:8123"),
            db: env("CLICKHOUSE_DB", "klepsydra"),
            user: env("CLICKHOUSE_USER", "default"),
            password: env("CLICKHOUSE_PASSWORD", ""),
        };
        assert!(ch.db.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'), "CLICKHOUSE_DB must be a plain identifier");
        if !needed {
            eprintln!("clickhouse: not used by the modules that are on");
            return ch;
        }
        for attempt in 1.. {
            match ch.send(format!("CREATE DATABASE IF NOT EXISTS {}", ch.db), None, &[], false).await {
                Ok(_) => break,
                Err(_) if attempt < 30 => tokio::time::sleep(std::time::Duration::from_secs(2)).await,
                Err(e) => panic!("cannot reach ClickHouse at {}: {e:?}", ch.url),
            }
        }
        ch.send(SCHEMA.into(), None, &[], true).await.expect("cannot create the ClickHouse schema");
        for sql in ALTERS {
            ch.send(sql.into(), None, &[], true).await.expect("cannot update the ClickHouse spans table");
        }
        ch.send(SCORES.into(), None, &[], true).await.expect("cannot create the ClickHouse scores table");
        ch.send(crate::logs::SCHEMA.into(), None, &[], true).await.expect("cannot create the ClickHouse logs table");
        ch
    }

    /// Streams a SELECT's JSONEachRow output without buffering it: exports read whole projects this way.
    pub(crate) async fn stream(&self, sql: &str, params: &[(&str, String)]) -> Result<reqwest::Response, ApiError> {
        let r = self.http.post(&self.url).query(&self.query_params(None, params, true))
            .header("X-ClickHouse-User", &self.user).header("X-ClickHouse-Key", &self.password)
            .body(format!("{sql} FORMAT JSONEachRow")).send().await.map_err(internal)?;
        if !r.status().is_success() {
            return Err(internal(format!("clickhouse: {}", r.text().await.unwrap_or_default())));
        }
        Ok(r)
    }

    pub(crate) async fn send(&self, body: String, query: Option<&str>, params: &[(&str, String)], use_db: bool) -> Result<String, ApiError> {
        let q = self.query_params(query, params, use_db);
        let r = self.http.post(&self.url).query(&q)
            .header("X-ClickHouse-User", &self.user).header("X-ClickHouse-Key", &self.password)
            .body(body).send().await.map_err(internal)?;
        let ok = r.status().is_success();
        let text = r.text().await.map_err(internal)?;
        if !ok {
            return Err(internal(format!("clickhouse: {text}")));
        }
        Ok(text)
    }

    fn query_params(&self, query: Option<&str>, params: &[(&str, String)], use_db: bool) -> Vec<(String, String)> {
        let mut q: Vec<(String, String)> = vec![
            ("date_time_input_format".into(), "best_effort".into()),
            ("date_time_output_format".into(), "iso".into()),
            ("output_format_json_quote_64bit_integers".into(), "0".into()),
        ];
        if use_db {
            q.push(("database".into(), self.db.clone()));
        }
        if let Some(sql) = query {
            q.push(("query".into(), sql.into()));
            // ClickHouse batches small inserts from many clients itself; wait so a 200 means stored.
            q.push(("async_insert".into(), "1".into()));
            q.push(("wait_for_async_insert".into(), "1".into()));
        }
        q.extend(params.iter().map(|(k, v)| (format!("param_{k}"), v.clone())));
        q
    }

    pub(crate) async fn rows(&self, sql: &str, params: &[(&str, String)]) -> Result<Vec<Value>, ApiError> {
        let text = self.send(format!("{sql} FORMAT JSONEachRow"), None, params, true).await?;
        text.lines().filter(|l| !l.is_empty()).map(|l| serde_json::from_str(l).map_err(internal)).collect()
    }
}

/// Stored JSON text back to JSON.
fn unpack(mut rows: Vec<Value>) -> Vec<Value> {
    for row in rows.iter_mut() {
        for k in ["input", "output", "metadata"] {
            if let Some(Value::String(s)) = row.get(k) {
                let v = if s.is_empty() { Value::Null } else { serde_json::from_str(s).unwrap_or(Value::String(s.clone())) };
                row[k] = v;
            }
        }
    }
    rows
}

#[derive(Deserialize, Default)]
pub struct SpanIn {
    pub(crate) id: Uuid,
    pub(crate) trace_id: Uuid,
    pub(crate) parent_id: Option<Uuid>,
    pub(crate) session_id: Option<String>,
    pub(crate) user_id: Option<String>,
    pub(crate) kind: Option<String>,
    pub(crate) name: String,
    pub(crate) model: Option<String>,
    pub(crate) input: Option<Value>,
    pub(crate) output: Option<Value>,
    pub(crate) metadata: Option<Value>,
    pub(crate) error: Option<String>,
    pub(crate) start_time: DateTime<Utc>,
    pub(crate) end_time: Option<DateTime<Utc>>,
    pub(crate) input_tokens: Option<u32>,
    /// The part of input_tokens read from a prompt cache, charged at the cached rate.
    pub(crate) cached_input_tokens: Option<u32>,
    pub(crate) output_tokens: Option<u32>,
    pub(crate) cost: Option<f64>,
}

#[derive(Deserialize)]
pub struct Ingest {
    spans: Vec<SpanIn>,
}

pub async fn ingest(Project(p): Project, State(st): State<AppState>, Json(mut b): Json<Ingest>) -> R {
    crate::mask::spans(&mut b.spans);
    store_spans(&st, p, &b.spans).await?;
    Ok(Json(json!({ "ingested": b.spans.len() })))
}

/// Prices, stores and mines spans: used by /v1/ingest and by server-side experiments.
pub(crate) async fn store_spans(st: &AppState, p: Uuid, spans: &[SpanIn]) -> Result<(), ApiError> {
    if spans.is_empty() {
        return Ok(());
    }
    write_spans(st, p, spans).await?;
    // Best effort: a failed capture must not lose the spans, which are already stored.
    if let Err(e) = capture_system_prompts(st, p, spans).await {
        eprintln!("prompt capture failed: {}", e.1);
    }
    crate::experiments::judge_live(st, p, spans).await;
    Ok(())
}

/// Prices and stores spans, nothing more: the online judge writes its own span through this.
pub(crate) async fn write_spans(st: &AppState, p: Uuid, spans: &[SpanIn]) -> Result<(), ApiError> {
    let prices = prices(st, p).await?;
    let text = |v: &Option<Value>| v.as_ref().map(Value::to_string).unwrap_or_default();
    let mut body = String::new();
    for s in spans {
        let cost = s.cost.or_else(|| {
            if s.input_tokens.is_none() && s.output_tokens.is_none() {
                return None;
            }
            let pr = prices.iter().find(|pr| s.model.as_deref().is_some_and(|m| m.starts_with(pr.model.as_str())))?;
            Some(pr.cost(s.input_tokens.unwrap_or(0), s.cached_input_tokens.unwrap_or(0), s.output_tokens.unwrap_or(0)))
        });
        let row = json!({
            "project_id": p, "id": s.id, "trace_id": s.trace_id, "parent_id": s.parent_id,
            "session_id": s.session_id, "user_id": s.user_id, "kind": s.kind.as_deref().unwrap_or("span"),
            "name": s.name, "model": s.model, "input": text(&s.input), "output": text(&s.output),
            "metadata": text(&s.metadata), "error": s.error, "start_time": s.start_time, "end_time": s.end_time,
            "input_tokens": s.input_tokens, "cached_input_tokens": s.cached_input_tokens, "output_tokens": s.output_tokens,
            "cost": cost, "cost_given": s.cost.is_some(),
        });
        body.push_str(&row.to_string());
        body.push('\n');
    }
    st.ch.send(body, Some("INSERT INTO spans FORMAT JSONEachRow"), &[], true).await?;
    st.live(p, "traces", None);
    Ok(())
}

/// A model's price per 1M tokens.
pub(crate) struct Price {
    model: String,
    input: f64,
    cached: Option<f64>,
    output: f64,
}

impl Price {
    /// USD. Cached tokens are part of the input tokens; without a cached rate they cost the input rate.
    fn cost(&self, input: u32, cached: u32, output: u32) -> f64 {
        let cached = cached.min(input);
        ((input - cached) as f64 * self.input + cached as f64 * self.cached.unwrap_or(self.input) + output as f64 * self.output) / 1e6
    }
}

/// The project's prices first, then the global ones; within each the longest model prefix first, so the first match wins.
async fn prices(st: &AppState, p: Uuid) -> Result<Vec<Price>, ApiError> {
    let rows: Vec<(String, f64, Option<f64>, f64)> = sqlx::query_as(
        "select model, input_per_mtok, cached_input_per_mtok, output_per_mtok from model_prices where project_id = $1 or project_id is null
         order by project_id nulls last, length(model) desc",
    )
    .bind(p).fetch_all(&st.db).await?;
    Ok(rows.into_iter().map(|(model, input, cached, output)| Price { model, input, cached, output }).collect())
}

/// POST /v1/models/recompute: prices every stored span again with today's prices, except costs the client sent.
/// A ClickHouse mutation: it returns at once and finishes in the background.
pub async fn recompute_costs(Project(p): Project, State(st): State<AppState>) -> R {
    let prices = prices(&st, p).await?;
    let mut params = vec![("p".to_string(), p.to_string())];
    let mut arms = String::new();
    for (k, pr) in prices.iter().enumerate() {
        arms += &format!("startsWith(ifNull(model, ''), {{m{k}:String}}), (greatest(toInt64(ifNull(input_tokens, 0)) - toInt64(ifNull(cached_input_tokens, 0)), 0) * {{i{k}:Float64}} \
                          + least(ifNull(cached_input_tokens, 0), ifNull(input_tokens, 0)) * {{c{k}:Float64}} + ifNull(output_tokens, 0) * {{o{k}:Float64}}) / 1e6, ");
        params.push((format!("m{k}"), pr.model.clone()));
        params.push((format!("i{k}"), pr.input.to_string()));
        params.push((format!("c{k}"), pr.cached.unwrap_or(pr.input).to_string()));
        params.push((format!("o{k}"), pr.output.to_string()));
    }
    let sql = format!(
        "ALTER TABLE spans UPDATE cost = multiIf({arms}NULL) WHERE project_id = {{p:UUID}} AND NOT cost_given \
         AND (input_tokens IS NOT NULL OR output_tokens IS NOT NULL)"
    );
    let params: Vec<(&str, String)> = params.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
    st.ch.send(sql, None, &params, true).await?;
    Ok(Json(json!({ "started": true, "prices": prices.len() })))
}

/// The system message of a generation's input: LangChain dumps carry `type`, OpenAI-style dicts carry `role`.
fn system_text(input: &Value) -> Option<String> {
    let msg = input.as_array()?.iter().find(|m| m["type"] == "system" || m["role"] == "system")?;
    let text = match &msg["content"] {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts.iter().filter_map(|p| p.as_str().or(p["text"].as_str())).collect::<Vec<_>>().join("\n"),
        _ => return None,
    };
    let text = text.trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// Saves each distinct system prompt seen in generation spans to the prompt registry. The name is
/// metadata.klepsydra_prompt, else the LangGraph node, else the span name; metadata.klepsydra_capture = false opts a span out. A new version is added only when the text
/// is in no prompt of the project yet, so a prompt fetched with get_prompt, or one already captured, adds nothing.
async fn capture_system_prompts(st: &AppState, p: Uuid, spans: &[SpanIn]) -> Result<(), ApiError> {
    let mut seen = std::collections::HashSet::new();
    for s in spans.iter().filter(|s| s.kind.as_deref() == Some("generation")) {
        let meta = s.metadata.as_ref();
        if meta.is_some_and(|m| m["klepsydra_capture"] == false) {
            continue; // e.g. the experiment judge, whose rubric is not an app prompt
        }
        let Some(text) = s.input.as_ref().and_then(system_text) else { continue };
        let name = meta.and_then(|m| m["klepsydra_prompt"].as_str().or(m["langgraph_node"].as_str())).unwrap_or(&s.name).to_string();
        if !seen.insert((name.clone(), text.clone())) {
            continue;
        }
        let template = json!([{ "role": "system", "content": text }]);
        let config = json!({ "source": "trace", "trace_id": s.trace_id, "model": s.model });
        sqlx::query(
            r#"insert into prompts (project_id, name, version, template, config)
               select $1, $2, coalesce(max(version), 0) + 1, $3, $4 from prompts where project_id = $1 and name = $2
               having not exists(select 1 from prompts where project_id = $1 and (template @> $3 or template = to_jsonb($5::text)))
               on conflict do nothing"#,
        )
        .bind(p).bind(&name).bind(&template).bind(&config).bind(&text)
        .execute(&st.db).await?;
    }
    Ok(())
}

pub async fn list_traces(Project(p): Project, State(st): State<AppState>, Query(q): Query<Page>) -> R {
    let mut params = vec![("p", p.to_string()), ("limit", q.limit().to_string()), ("offset", q.offset().to_string())];
    let (mut root, mut outer) = (String::new(), vec!["1".to_string()]);
    if let Some(sid) = &q.session_id {
        root += " AND session_id = {sid:String}";
        params.push(("sid", sid.clone()));
    }
    if let Some(text) = q.q.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        root += " AND (positionCaseInsensitiveUTF8(name, {q:String}) > 0 OR positionCaseInsensitiveUTF8(input, {q:String}) > 0
                  OR positionCaseInsensitiveUTF8(output, {q:String}) > 0 OR positionCaseInsensitiveUTF8(ifNull(user_id, ''), {q:String}) > 0
                  OR positionCaseInsensitiveUTF8(ifNull(session_id, ''), {q:String}) > 0)";
        params.push(("q", text.to_string()));
    }
    match q.status.as_deref() {
        Some("error") => root += " AND ifNull(error, '') != ''",
        Some("ok") => root += " AND ifNull(error, '') = ''",
        _ => {}
    }
    if let Some(h) = q.since_h {
        root += " AND start_time >= now64(6) - toIntervalHour({since:UInt32})";
        params.push(("since", h.to_string()));
    }
    if let Some(v) = q.min_latency {
        outer.push("latency_s >= {minlat:Float64}".into());
        params.push(("minlat", v.to_string()));
    }
    if let Some(v) = q.min_cost {
        outer.push("cost >= {mincost:Float64}".into());
        params.push(("mincost", v.to_string()));
    }
    let order = q.order(
        &[("name", "name"), ("spans", "spans"), ("tokens", "input_tokens + output_tokens"), ("cost", "cost"),
          ("latency", "latency_s"), ("start_time", "start_time"), ("session", "session_id")],
        "start_time",
    );
    // Newest-first with no aggregate filter: page the roots before aggregating, so the common case stays cheap.
    let early = order == "start_time DESC" && outer.len() == 1;
    let (inner_page, outer_page) = if early { ("ORDER BY start_time DESC LIMIT {limit:UInt32} OFFSET {offset:UInt32}", "") }
        else { ("", "LIMIT {limit:UInt32} OFFSET {offset:UInt32}") };
    // Every row carries the match count, for the UI's "Page X of Y". The early path pages roots first, so it counts them apart.
    let total = if early { format!("(SELECT count() FROM spans FINAL WHERE project_id = {{p:UUID}} AND parent_id IS NULL {root})") }
        else { "count() OVER ()".to_string() };
    let sql = format!(
        r#"WITH roots AS (
             SELECT trace_id, name, session_id, user_id, start_time, end_time, input, output, error,
                    dateDiff('microsecond', start_time, end_time) / 1e6 AS latency_s
             FROM spans FINAL WHERE project_id = {{p:UUID}} AND parent_id IS NULL {root} {inner_page})
           SELECT *, {total} AS total FROM (
             SELECT j.*, sc.scores AS scores FROM (
               SELECT roots.*, a.spans AS spans, a.input_tokens AS input_tokens, a.output_tokens AS output_tokens, a.cost AS cost
               FROM roots LEFT JOIN (
                 SELECT trace_id, count() AS spans, sum(input_tokens) AS input_tokens, sum(output_tokens) AS output_tokens, sum(cost) AS cost
                 FROM spans FINAL WHERE project_id = {{p:UUID}} AND trace_id IN (SELECT trace_id FROM roots) GROUP BY trace_id
               ) AS a USING trace_id
             ) AS j LEFT JOIN (
               SELECT trace_id, mapFromArrays(groupArray(name), groupArray(v)) AS scores FROM (
                 SELECT trace_id, name, avg(value) AS v FROM scores FINAL
                 WHERE project_id = {{p:UUID}} AND trace_id IN (SELECT trace_id FROM roots) GROUP BY trace_id, name)
               GROUP BY trace_id
             ) AS sc USING trace_id)
           WHERE {} ORDER BY {order}, start_time DESC {outer_page}"#,
        outer.join(" AND ")
    );
    Ok(Json(Value::Array(unpack(st.ch.rows(&sql, &params).await?))))
}

pub async fn get_trace(Project(p): Project, State(st): State<AppState>, Path(id): Path<Uuid>) -> R {
    let rows = st.ch.rows(
        "SELECT * EXCEPT (project_id, ingested_at) FROM spans FINAL WHERE project_id = {p:UUID} AND trace_id = {t:UUID} ORDER BY start_time",
        &[("p", p.to_string()), ("t", id.to_string())],
    ).await?;
    if rows.is_empty() {
        return Err(ApiError(StatusCode::NOT_FOUND, "trace not found".into()));
    }
    let scores = st.ch.rows(
        "SELECT id, span_id, name, value, comment, source, created_at FROM scores FINAL
         WHERE project_id = {p:UUID} AND trace_id = {t:UUID} ORDER BY created_at",
        &[("p", p.to_string()), ("t", id.to_string())],
    ).await?;
    Ok(Json(json!({ "trace_id": id, "spans": unpack(rows), "scores": scores })))
}

pub async fn list_sessions(Project(p): Project, State(st): State<AppState>, Query(q): Query<Page>) -> R {
    let mut params = vec![("p", p.to_string()), ("limit", q.limit().to_string()), ("offset", q.offset().to_string())];
    let (mut filter, mut having) = (String::new(), "1".to_string());
    if let Some(text) = q.q.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        filter += " AND positionCaseInsensitiveUTF8(session_id, {q:String}) > 0";
        params.push(("q", text.to_string()));
    }
    if let Some(h) = q.since_h {
        having += " AND last >= now64(6) - toIntervalHour({since:UInt32})";
        params.push(("since", h.to_string()));
    }
    if let Some(v) = q.min_cost {
        having += " AND cost >= {mincost:Float64}";
        params.push(("mincost", v.to_string()));
    }
    let order = q.order(
        &[("session", "session_id"), ("traces", "traces"), ("tokens", "input_tokens + output_tokens"), ("cost", "cost"),
          ("duration", "dateDiff('microsecond', first, last)"), ("first", "first"), ("last", "last")],
        "last",
    );
    let rows = st.ch.rows(
        &format!(r#"SELECT session_id, uniqExact(trace_id) AS traces, min(start_time) AS first,
                  max(coalesce(end_time, start_time)) AS last, sum(input_tokens) AS input_tokens,
                  sum(output_tokens) AS output_tokens, sum(cost) AS cost, count() OVER () AS total
           FROM spans FINAL WHERE project_id = {{p:UUID}} AND session_id IS NOT NULL {filter}
           GROUP BY session_id HAVING {having} ORDER BY {order}, last DESC LIMIT {{limit:UInt32}} OFFSET {{offset:UInt32}}"#),
        &params,
    ).await?;
    Ok(Json(Value::Array(rows)))
}

/// Per trace: total cost and root-span latency in seconds. Feeds the experiment-run summaries.
/// Per trace: total cost and tokens, and the root span's latency in seconds.
#[derive(Default, Clone, Copy)]
pub struct TraceStat {
    pub cost: Option<f64>,
    pub latency: Option<f64>,
    pub input_tokens: Option<f64>,
    pub output_tokens: Option<f64>,
}

pub async fn trace_stats(st: &AppState, p: Uuid, traces: &[Uuid]) -> Result<HashMap<Uuid, TraceStat>, ApiError> {
    if traces.is_empty() {
        return Ok(HashMap::new());
    }
    let ids = format!("[{}]", traces.iter().map(|t| format!("'{t}'")).collect::<Vec<_>>().join(","));
    let rows = st.ch.rows(
        r#"SELECT trace_id, sum(cost) AS cost, sum(input_tokens) AS input_tokens, sum(output_tokens) AS output_tokens,
                  anyIf(dateDiff('microsecond', start_time, end_time) / 1e6, parent_id IS NULL AND end_time IS NOT NULL) AS latency
           FROM spans FINAL WHERE project_id = {p:UUID} AND trace_id IN {ids:Array(UUID)} GROUP BY trace_id"#,
        &[("p", p.to_string()), ("ids", ids)],
    ).await?;
    Ok(rows.iter().filter_map(|r| {
        let id = r["trace_id"].as_str()?.parse().ok()?;
        Some((id, TraceStat {
            cost: r["cost"].as_f64(), latency: r["latency"].as_f64(),
            input_tokens: r["input_tokens"].as_f64(), output_tokens: r["output_tokens"].as_f64(),
        }))
    }).collect())
}
