//! Moving data in and out: a project's traces, logs, prompts, datasets and experiment runs as one NDJSON stream.
//! Every line is a JSON object tagged with "t" (project, prompt, price, dataset, item, run, run_item, span, log, score, end).
//! ClickHouse writes span and log lines itself and they stream through unparsed, so exports run at disk speed.
//! The same stream feeds a file download, another Klepsydra (or a project of this one), or an external log store:
//! Grafana Loki, Elasticsearch / OpenSearch (Kibana) and any OpenTelemetry (OTLP/HTTP JSON) endpoint, which covers
//! Azure Monitor, Datadog, Honeycomb and the rest through an OpenTelemetry Collector.

use crate::{auth::Admin, bad, internal, logs, ApiError, AppState, R};
use axum::{
    body::{Body, Bytes},
    extract::{Query, State},
    http::header,
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, Utc};
use futures_util::{Stream, StreamExt};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use tokio::sync::mpsc;
use uuid::Uuid;

const BATCH: usize = 5_000; // rows per insert or push request

#[derive(Deserialize, Clone)]
pub struct Selection {
    #[serde(default)]
    projects: Vec<Uuid>,
    #[serde(default = "yes")]
    traces: bool,
    #[serde(default = "yes")]
    logs: bool,
    /// Prompts, model prices, datasets and experiment runs.
    #[serde(default = "yes")]
    config: bool,
}

fn yes() -> bool {
    true
}

// ---------- export ----------

type Chunks = mpsc::Receiver<Result<Bytes, std::io::Error>>;

/// Starts writing the selection as NDJSON into a channel; the last line is {"t":"end"} only if everything was written.
fn export(st: AppState, sel: Selection) -> Chunks {
    let (tx, rx) = mpsc::channel(16);
    tokio::spawn(async move {
        let end = match write_export(&st, &sel, &tx).await {
            Ok(()) => json!({ "t": "end" }),
            Err(e) => json!({ "t": "error", "message": e.1 }),
        };
        let _ = tx.send(Ok(Bytes::from(end.to_string() + "\n"))).await;
    });
    rx
}

async fn write_export(st: &AppState, sel: &Selection, tx: &mpsc::Sender<Result<Bytes, std::io::Error>>) -> Result<(), ApiError> {
    let send = |b: Bytes| async move { tx.send(Ok(b)).await.map_err(|_| internal("export reader went away")) };
    for &p in &sel.projects {
        let Some(name) = sqlx::query_scalar::<_, String>("select name from projects where id = $1").bind(p).fetch_optional(&st.db).await? else {
            continue;
        };
        send(Bytes::from(json!({ "t": "project", "id": p, "name": name }).to_string() + "\n")).await?;
        if sel.config {
            // children after parents, so an import can map dataset and run ids as it goes
            for (t, sql) in [
                ("prompt", "select to_jsonb(x) from prompts x where project_id = $1 order by name, version"),
                ("price", "select to_jsonb(x) from model_prices x where project_id = $1"),
                ("dataset", "select to_jsonb(x) from datasets x where project_id = $1"),
                ("item", "select to_jsonb(i) from dataset_items i join datasets d on d.id = i.dataset_id where d.project_id = $1"),
                ("run", "select to_jsonb(r) from runs r join datasets d on d.id = r.dataset_id where d.project_id = $1"),
                ("run_item", "select to_jsonb(ri) from run_items ri join runs r on r.id = ri.run_id join datasets d on d.id = r.dataset_id where d.project_id = $1"),
            ] {
                let rows: Vec<Value> = sqlx::query_scalar(sql).bind(p).fetch_all(&st.db).await?;
                let mut out = String::new();
                for mut row in rows {
                    row["t"] = t.into();
                    out += &row.to_string();
                    out.push('\n');
                }
                if !out.is_empty() {
                    send(Bytes::from(out)).await?;
                }
            }
        }
        for (on, sql) in [
            (sel.traces, "SELECT 'span' AS t, * EXCEPT (ingested_at) FROM spans FINAL WHERE project_id = {p:UUID}"),
            (sel.logs, "SELECT 'log' AS t, * EXCEPT (ingested_at) FROM logs FINAL WHERE project_id = {p:UUID}"),
            // after the spans: scores belong to traces
            (sel.traces, "SELECT 'score' AS t, * EXCEPT (ingested_at) FROM scores FINAL WHERE project_id = {p:UUID}"),
        ] {
            if !on {
                continue;
            }
            let mut r = st.ch.stream(sql, &[("p", p.to_string())]).await?;
            while let Some(chunk) = r.chunk().await.map_err(internal)? {
                send(chunk).await?;
            }
        }
    }
    Ok(())
}

fn as_stream(rx: Chunks) -> impl Stream<Item = Result<Bytes, std::io::Error>> {
    futures_util::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|c| (c, rx)) })
}

/// GET /admin/export?projects=a,b&traces=true&logs=true&config=true: a download of the selection.
#[derive(Deserialize)]
pub struct ExportQuery {
    projects: String,
    traces: Option<bool>,
    logs: Option<bool>,
    config: Option<bool>,
}

pub async fn download(_: Admin, State(st): State<AppState>, Query(q): Query<ExportQuery>) -> Result<Response, ApiError> {
    let projects = q.projects.split(',').filter(|s| !s.is_empty()).map(|s| s.parse().map_err(|_| bad("bad project id"))).collect::<Result<Vec<Uuid>, _>>()?;
    if projects.is_empty() {
        return Err(bad("pick at least one project"));
    }
    let sel = Selection { projects, traces: q.traces.unwrap_or(true), logs: q.logs.unwrap_or(true), config: q.config.unwrap_or(true) };
    let file = format!("klepsydra-{}.ndjson", Utc::now().format("%Y%m%d-%H%M%S"));
    Ok((
        [(header::CONTENT_TYPE, "application/x-ndjson".to_string()), (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{file}\""))],
        Body::from_stream(as_stream(export(st, sel))),
    ).into_response())
}

// ---------- import ----------

#[derive(Deserialize)]
pub struct ImportQuery {
    /// Put everything into this project. Without it, projects keep their ids and are created when missing.
    into: Option<Uuid>,
}

/// POST /admin/import: an export stream (a file, or another Klepsydra pushing to this one).
pub async fn import(_: Admin, State(st): State<AppState>, Query(q): Query<ImportQuery>, body: Body) -> R {
    let report = consume(body.into_data_stream(), Consumer::Import(Importer::new(st, q.into))).await?;
    Ok(Json(report))
}

/// Feeds an NDJSON byte stream to a line consumer.
async fn consume<S, E>(mut s: S, mut c: Consumer) -> Result<Value, ApiError>
where
    S: Stream<Item = Result<Bytes, E>> + Unpin,
    E: std::fmt::Display,
{
    let mut buf: Vec<u8> = Vec::new();
    while let Some(chunk) = s.next().await {
        buf.extend_from_slice(&chunk.map_err(internal)?);
        let mut start = 0;
        while let Some(i) = buf[start..].iter().position(|&b| b == b'\n') {
            c.line(&buf[start..start + i]).await?;
            start += i + 1;
        }
        buf.drain(..start);
    }
    if !buf.is_empty() {
        c.line(&buf).await?;
    }
    c.finish().await
}

/// Where export lines go: an enum, not a trait, so the handlers' futures stay Send.
// one Consumer lives per request, so the size difference between variants costs nothing
#[allow(clippy::large_enum_variant)]
enum Consumer {
    Import(Importer),
    Push(Pusher),
}

impl Consumer {
    async fn line(&mut self, line: &[u8]) -> Result<(), ApiError> {
        match self {
            Consumer::Import(i) => i.line(line).await,
            Consumer::Push(p) => p.line(line).await,
        }
    }

    async fn finish(self) -> Result<Value, ApiError> {
        match self {
            Consumer::Import(i) => i.finish().await,
            Consumer::Push(p) => p.finish().await,
        }
    }
}

fn parse_line(line: &[u8]) -> Result<Option<Value>, ApiError> {
    let line = line.trim_ascii();
    if line.is_empty() {
        return Ok(None);
    }
    let v: Value = serde_json::from_slice(line).map_err(|e| bad(&format!("not an export line: {e}")))?;
    if v["t"] == "error" {
        return Err(internal(format!("the export failed at its source: {}", v["message"])));
    }
    Ok(Some(v))
}

struct Importer {
    st: AppState,
    into: Option<Uuid>,
    project: Option<Uuid>, // the target of the lines being read
    datasets: HashMap<Uuid, Uuid>,
    runs: HashMap<Uuid, Uuid>,
    run_ds: HashMap<Uuid, Uuid>, // source run -> target dataset
    spans: (String, usize),
    logs: (String, usize),
    scores: (String, usize),
    counts: HashMap<String, u64>,
    ended: bool,
}

impl Importer {
    fn new(st: AppState, into: Option<Uuid>) -> Self {
        Importer { st, into, project: None, datasets: HashMap::new(), runs: HashMap::new(), run_ds: HashMap::new(), spans: (String::new(), 0), logs: (String::new(), 0), scores: (String::new(), 0), counts: HashMap::new(), ended: false }
    }

    async fn flush(&mut self) -> Result<(), ApiError> {
        for (table, buf) in [("spans", &mut self.spans), ("logs", &mut self.logs), ("scores", &mut self.scores)] {
            if buf.1 > 0 {
                let body = std::mem::take(&mut buf.0);
                buf.1 = 0;
                self.st.ch.send(body, Some(&format!("INSERT INTO {table} FORMAT JSONEachRow")), &[], true).await?;
            }
        }
        Ok(())
    }

    fn target(&self) -> Result<Uuid, ApiError> {
        self.project.ok_or_else(|| bad("the stream must start with a project line"))
    }
}

impl Importer {
    async fn line(&mut self, line: &[u8]) -> Result<(), ApiError> {
        let Some(mut v) = parse_line(line)? else { return Ok(()) };
        let t = v["t"].as_str().unwrap_or("").to_string();
        *self.counts.entry(t.clone()).or_default() += 1;
        let db = self.st.db.clone(); // a pool handle: cheap, and frees self for flush()
        let db = &db;
        let uuid = |v: &Value, k: &str| v[k].as_str().and_then(|s| s.parse::<Uuid>().ok()).ok_or_else(|| bad(&format!("{t} line without {k}")));
        match t.as_str() {
            "project" => {
                self.flush().await?;
                let id = match self.into {
                    Some(id) => id,
                    None => uuid(&v, "id")?,
                };
                sqlx::query("insert into projects (id, name) values ($1, $2) on conflict (id) do nothing")
                    .bind(id).bind(v["name"].as_str().unwrap_or("imported")).execute(db).await?;
                if self.into.is_some() && !sqlx::query_scalar::<_, bool>("select exists(select 1 from projects where id = $1)").bind(id).fetch_one(db).await? {
                    return Err(bad("the target project does not exist"));
                }
                self.project = Some(id);
            }
            "span" | "log" | "score" => {
                v["project_id"] = self.target()?.to_string().into();
                v.as_object_mut().unwrap().remove("t");
                let buf = match t.as_str() { "span" => &mut self.spans, "log" => &mut self.logs, _ => &mut self.scores };
                buf.0 += &v.to_string();
                buf.0.push('\n');
                buf.1 += 1;
                if buf.1 >= BATCH {
                    self.flush().await?;
                }
            }
            "prompt" => {
                sqlx::query("insert into prompts (project_id, name, version, template, config, labels, created_at)
                             values ($1, $2, $3, $4, $5, coalesce((select array_agg(x) from jsonb_array_elements_text($6) x), '{}'), coalesce($7::timestamptz, now()))
                             on conflict do nothing")
                    .bind(self.target()?).bind(v["name"].as_str()).bind(v["version"].as_i64().map(|n| n as i32)).bind(&v["template"])
                    .bind(&v["config"]).bind(&v["labels"]).bind(v["created_at"].as_str()).execute(db).await?;
            }
            "price" => {
                sqlx::query("insert into model_prices (project_id, model, input_per_mtok, output_per_mtok) values ($1, $2, $3, $4)
                             on conflict (project_id, model) do update set input_per_mtok = excluded.input_per_mtok, output_per_mtok = excluded.output_per_mtok")
                    .bind(self.target()?).bind(v["model"].as_str()).bind(v["input_per_mtok"].as_f64()).bind(v["output_per_mtok"].as_f64()).execute(db).await?;
            }
            "dataset" => {
                // same name in the target project: merge into that dataset
                let id: Uuid = sqlx::query_scalar("insert into datasets (id, project_id, name, description) values ($1, $2, $3, $4)
                                                   on conflict (project_id, name) do update set name = excluded.name returning id")
                    .bind(Uuid::new_v4()).bind(self.target()?).bind(v["name"].as_str()).bind(v["description"].as_str()).fetch_one(db).await?;
                self.datasets.insert(uuid(&v, "id")?, id);
            }
            "item" => {
                let ds = *self.datasets.get(&uuid(&v, "dataset_id")?).ok_or_else(|| bad("item before its dataset"))?;
                sqlx::query("insert into dataset_items (id, dataset_id, input, expected_output, metadata, created_at)
                             values ($1, $2, $3, $4, $5, coalesce($6::timestamptz, now())) on conflict (id) do nothing")
                    .bind(item_id(uuid(&v, "id")?, ds)).bind(ds).bind(&v["input"]).bind(v.get("expected_output").filter(|x| !x.is_null()))
                    .bind(v.get("metadata").filter(|x| !x.is_null())).bind(v["created_at"].as_str()).execute(db).await?;
            }
            "run" => {
                let ds = *self.datasets.get(&uuid(&v, "dataset_id")?).ok_or_else(|| bad("run before its dataset"))?;
                self.run_ds.insert(uuid(&v, "id")?, ds);
                let id: Uuid = sqlx::query_scalar("insert into runs (id, dataset_id, name, metadata) values ($1, $2, $3, $4)
                                                   on conflict (dataset_id, name) do update set name = excluded.name returning id")
                    .bind(Uuid::new_v4()).bind(ds).bind(v["name"].as_str()).bind(v.get("metadata").filter(|x| !x.is_null())).fetch_one(db).await?;
                self.runs.insert(uuid(&v, "id")?, id);
            }
            "run_item" => {
                let src_run = uuid(&v, "run_id")?;
                let run = *self.runs.get(&src_run).ok_or_else(|| bad("run item before its run"))?;
                let ds = self.run_ds[&src_run];
                sqlx::query("insert into run_items (run_id, item_id, trace_id, output, scores) values ($1, $2, $3, $4, $5) on conflict do nothing")
                    .bind(run).bind(item_id(uuid(&v, "item_id")?, ds)).bind(v["trace_id"].as_str().and_then(|s| s.parse::<Uuid>().ok()))
                    .bind(v.get("output").filter(|x| !x.is_null())).bind(&v["scores"]).execute(db).await?;
            }
            "end" => self.ended = true,
            other => return Err(bad(&format!("unknown export line type {other:?}"))),
        }
        Ok(())
    }

    async fn finish(mut self) -> Result<Value, ApiError> {
        self.flush().await?;
        if !self.ended {
            return Err(bad("the export is incomplete (no end line): whatever came before it was imported, run it again to finish"));
        }
        self.counts.remove("end");
        Ok(json!({ "imported": self.counts }))
    }
}

/// A copied dataset item's id: unique per target dataset (ids are global, so a copy inside one instance must not
/// reuse the original's) and the same on every run, so copying twice adds nothing.
fn item_id(source: Uuid, target_dataset: Uuid) -> Uuid {
    let (a, b) = (source.as_u128(), target_dataset.as_u128());
    Uuid::from_u128(a ^ b)
}

// ---------- transfer ----------

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum Dest {
    /// Another Klepsydra (url + its admin token), or this one when url is empty (then `into` names the target project).
    Klepsydra { url: Option<String>, token: Option<String>, into: Option<Uuid> },
    Loki { url: String },
    Elasticsearch { url: String, index: Option<String> },
    Otlp { url: String },
}

#[derive(Deserialize)]
pub struct Transfer {
    #[serde(flatten)]
    sel: Selection,
    to: Dest,
    /// Extra request headers for the destination, e.g. {"Authorization": "Basic …"} or {"X-Scope-OrgID": "…"}.
    #[serde(default)]
    headers: HashMap<String, String>,
    /// "move" deletes the copied data from this instance once the destination has all of it.
    #[serde(default)]
    mode: String,
}

pub async fn transfer(_: Admin, State(st): State<AppState>, Json(b): Json<Transfer>) -> R {
    if b.sel.projects.is_empty() {
        return Err(bad("pick at least one project"));
    }
    let moving = match b.mode.as_str() {
        "" | "copy" => false,
        "move" => true,
        _ => return Err(bad("mode is copy or move")),
    };
    let rx = export(st.clone(), b.sel.clone());
    let report = match b.to {
        Dest::Klepsydra { url, token, into } => match url.filter(|u| !u.trim().is_empty()) {
            None => {
                let into = into.ok_or_else(|| bad("pick the project to copy into"))?;
                if b.sel.projects.contains(&into) {
                    return Err(bad("the target project is one of the sources"));
                }
                consume(as_stream(rx).boxed(), Consumer::Import(Importer::new(st.clone(), Some(into)))).await?
            }
            Some(url) => {
                let mut req = st.http.post(format!("{}/admin/import", url.trim_end_matches('/')))
                    .header(header::CONTENT_TYPE, "application/x-ndjson")
                    .body(reqwest::Body::wrap_stream(as_stream(rx)));
                if let Some(t) = token.filter(|t| !t.is_empty()) {
                    req = req.bearer_auth(t);
                }
                if let Some(i) = into {
                    req = req.query(&[("into", i.to_string())]);
                }
                for (k, v) in &b.headers {
                    req = req.header(k, v);
                }
                let r = req.send().await.map_err(|e| bad(&format!("cannot reach {url}: {e}")))?;
                let ok = r.status().is_success();
                let body: Value = r.json().await.unwrap_or(Value::Null);
                if !ok {
                    return Err(bad(&format!("{url} refused the import: {}", body["error"].as_str().unwrap_or("no reason given"))));
                }
                body
            }
        },
        Dest::Loki { url } => consume(as_stream(rx).boxed(), Consumer::Push(Pusher::new(&st, Sink::Loki(url), b.headers))).await?,
        Dest::Elasticsearch { url, index } => consume(as_stream(rx).boxed(), Consumer::Push(Pusher::new(&st, Sink::Elastic(url, index.unwrap_or_else(|| "klepsydra".into())), b.headers))).await?,
        Dest::Otlp { url } => consume(as_stream(rx).boxed(), Consumer::Push(Pusher::new(&st, Sink::Otlp(url), b.headers))).await?,
    };
    if moving {
        for &p in &b.sel.projects {
            delete_data(&st, p, &b.sel).await?;
        }
    }
    Ok(Json(json!({ "ok": true, "moved": moving, "report": report })))
}

/// The data of a move's source project; the project itself, its API keys and members stay.
async fn delete_data(st: &AppState, p: Uuid, sel: &Selection) -> Result<(), ApiError> {
    let params = [("p", p.to_string())];
    if sel.traces {
        st.ch.send("DELETE FROM spans WHERE project_id = {p:UUID}".into(), None, &params, true).await?;
        st.ch.send("DELETE FROM scores WHERE project_id = {p:UUID}".into(), None, &params, true).await?;
    }
    if sel.logs {
        st.ch.send("DELETE FROM logs WHERE project_id = {p:UUID}".into(), None, &params, true).await?;
    }
    if sel.config {
        for sql in ["delete from prompts where project_id = $1", "delete from datasets where project_id = $1", "delete from model_prices where project_id = $1"] {
            sqlx::query(sql).bind(p).execute(&st.db).await?;
        }
    }
    Ok(())
}

// ---------- external log stores ----------

enum Sink {
    Loki(String),
    Elastic(String, String),
    Otlp(String),
}

/// Sends spans and logs to an external store in batches. Prompts and datasets have no place there and are skipped.
struct Pusher {
    http: reqwest::Client,
    sink: Sink,
    headers: HashMap<String, String>,
    project: String,
    spans: Vec<Value>,
    logs: Vec<Value>,
    sent: (u64, u64),
    ended: bool,
}

impl Pusher {
    fn new(st: &AppState, sink: Sink, headers: HashMap<String, String>) -> Self {
        Pusher { http: st.http.clone(), sink, headers, project: String::new(), spans: vec![], logs: vec![], sent: (0, 0), ended: false }
    }

    async fn post(&self, url: String, ct: &str, body: String) -> Result<String, ApiError> {
        let mut req = self.http.post(&url).header(header::CONTENT_TYPE, ct).body(body);
        for (k, v) in &self.headers {
            req = req.header(k, v);
        }
        let r = req.send().await.map_err(|e| bad(&format!("cannot reach {url}: {e}")))?;
        let ok = r.status().is_success();
        let text = r.text().await.unwrap_or_default();
        if !ok {
            return Err(bad(&format!("{url} refused the data: {}", text.chars().take(300).collect::<String>())));
        }
        Ok(text)
    }

    async fn flush(&mut self) -> Result<(), ApiError> {
        let (spans, logs) = (std::mem::take(&mut self.spans), std::mem::take(&mut self.logs));
        if spans.is_empty() && logs.is_empty() {
            return Ok(());
        }
        self.sent.0 += spans.len() as u64;
        self.sent.1 += logs.len() as u64;
        match &self.sink {
            Sink::Loki(url) => {
                let mut streams: HashMap<(String, String), Vec<Value>> = HashMap::new();
                for l in &logs {
                    let line = json!({ "message": l["message"], "attributes": unjson(&l["attributes"]), "trace_id": l["trace_id"], "span_id": l["span_id"] });
                    streams.entry((txt(&l["service"]), txt(&l["level"]))).or_default().push(json!([nanos(&l["ts"]).to_string(), line.to_string()]));
                }
                for s in &spans {
                    streams.entry(("klepsydra-traces".into(), if s["error"].is_null() { "info".into() } else { "error".into() }))
                        .or_default().push(json!([nanos(&s["start_time"]).to_string(), span_doc(s).to_string()]));
                }
                let streams: Vec<Value> = streams.into_iter().map(|((service, level), values)| json!({
                    "stream": { "service_name": if service.is_empty() { "unknown".into() } else { service }, "level": level, "klepsydra_project": self.project },
                    "values": values,
                })).collect();
                self.post(format!("{}/loki/api/v1/push", url.trim_end_matches('/')), "application/json", json!({ "streams": streams }).to_string()).await?;
            }
            Sink::Elastic(url, index) => {
                let mut body = String::new();
                for (suffix, docs) in [("logs", logs.iter().map(log_doc).collect::<Vec<_>>()), ("spans", spans.iter().map(span_doc).collect())] {
                    for mut d in docs {
                        d["klepsydra_project"] = self.project.clone().into();
                        body += &json!({ "index": { "_index": format!("{index}-{suffix}") } }).to_string();
                        body.push('\n');
                        body += &d.to_string();
                        body.push('\n');
                    }
                }
                let r: Value = serde_json::from_str(&self.post(format!("{}/_bulk", url.trim_end_matches('/')), "application/x-ndjson", body).await?).unwrap_or_default();
                if r["errors"] == true {
                    let why = r["items"].as_array().into_iter().flatten().find_map(|i| i["index"]["error"]["reason"].as_str()).unwrap_or("unknown");
                    return Err(bad(&format!("Elasticsearch rejected some documents: {why}")));
                }
            }
            Sink::Otlp(url) => {
                let base = url.trim_end_matches('/').trim_end_matches("/v1/logs").trim_end_matches("/v1/traces").to_string();
                if !logs.is_empty() {
                    let mut by_service: HashMap<String, Vec<Value>> = HashMap::new();
                    for l in &logs {
                        let mut attrs = otlp_attrs(&unjson(&l["attributes"]));
                        attrs.push(json!({ "key": "klepsydra.project", "value": { "stringValue": self.project } }));
                        by_service.entry(txt(&l["service"])).or_default().push(json!({
                            "timeUnixNano": nanos(&l["ts"]).to_string(), "severityText": l["level"], "severityNumber": severity(&txt(&l["level"])),
                            "body": { "stringValue": l["message"] }, "attributes": attrs,
                            "traceId": hex_id(&l["trace_id"], 32), "spanId": hex_id(&l["span_id"], 16),
                        }));
                    }
                    let rl: Vec<Value> = by_service.into_iter().map(|(svc, records)| json!({
                        "resource": { "attributes": [{ "key": "service.name", "value": { "stringValue": svc } }] },
                        "scopeLogs": [{ "scope": { "name": "klepsydra" }, "logRecords": records }],
                    })).collect();
                    self.post(format!("{base}/v1/logs"), "application/json", json!({ "resourceLogs": rl }).to_string()).await?;
                }
                if !spans.is_empty() {
                    let otlp_spans: Vec<Value> = spans.iter().map(|s| {
                        let mut attrs = vec![json!({ "key": "klepsydra.project", "value": { "stringValue": self.project } })];
                        for k in ["kind", "model", "session_id", "user_id", "input", "output", "metadata"] {
                            if let Some(v) = s.get(k).filter(|v| !v.is_null() && *v != "") {
                                attrs.push(json!({ "key": format!("klepsydra.{k}"), "value": { "stringValue": txt(v) } }));
                            }
                        }
                        for k in ["input_tokens", "output_tokens"] {
                            if let Some(n) = s[k].as_i64() {
                                attrs.push(json!({ "key": format!("gen_ai.usage.{k}"), "value": { "intValue": n.to_string() } }));
                            }
                        }
                        if let Some(c) = s["cost"].as_f64() {
                            attrs.push(json!({ "key": "klepsydra.cost_usd", "value": { "doubleValue": c } }));
                        }
                        let end = if s["end_time"].is_null() { &s["start_time"] } else { &s["end_time"] };
                        json!({
                            "traceId": hex_id(&s["trace_id"], 32), "spanId": hex_id(&s["id"], 16), "parentSpanId": hex_id(&s["parent_id"], 16),
                            "name": s["name"], "startTimeUnixNano": nanos(&s["start_time"]).to_string(), "endTimeUnixNano": nanos(end).to_string(),
                            "attributes": attrs,
                            "status": if s["error"].is_null() { json!({ "code": 1 }) } else { json!({ "code": 2, "message": s["error"] }) },
                        })
                    }).collect();
                    let body = json!({ "resourceSpans": [{
                        "resource": { "attributes": [{ "key": "service.name", "value": { "stringValue": "klepsydra" } }] },
                        "scopeSpans": [{ "scope": { "name": "klepsydra" }, "spans": otlp_spans }],
                    }] });
                    self.post(format!("{base}/v1/traces"), "application/json", body.to_string()).await?;
                }
            }
        }
        Ok(())
    }
}

impl Pusher {
    async fn line(&mut self, line: &[u8]) -> Result<(), ApiError> {
        let Some(v) = parse_line(line)? else { return Ok(()) };
        match v["t"].as_str() {
            Some("project") => {
                self.flush().await?;
                self.project = txt(&v["name"]);
            }
            Some("span") => self.spans.push(v),
            Some("log") => self.logs.push(v),
            Some("end") => self.ended = true,
            _ => {} // prompts, datasets and runs have no place in a log store
        }
        if self.spans.len() + self.logs.len() >= BATCH {
            self.flush().await?;
        }
        Ok(())
    }

    async fn finish(mut self) -> Result<Value, ApiError> {
        self.flush().await?;
        if !self.ended {
            return Err(internal("the export stopped before its end"));
        }
        Ok(json!({ "sent": { "spans": self.sent.0, "logs": self.sent.1 } }))
    }
}

fn txt(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        o => o.to_string(),
    }
}

/// Stored JSON text (attributes, span input/output) back to JSON.
fn unjson(v: &Value) -> Value {
    match v.as_str() {
        Some("") | None => Value::Null,
        Some(s) => serde_json::from_str(s).unwrap_or_else(|_| s.into()),
    }
}

fn nanos(v: &Value) -> i64 {
    v.as_str().and_then(|s| s.parse::<DateTime<Utc>>().ok().or_else(|| DateTime::parse_from_rfc3339(s).ok().map(|t| t.to_utc())))
        .and_then(|t| t.timestamp_nanos_opt()).unwrap_or(0)
}

fn severity(level: &str) -> u8 {
    match level { "trace" => 1, "debug" => 5, "warn" => 13, "error" => 17, "fatal" => 21, _ => 9 }
}

/// A UUID (or OTLP hex id) as the hex id OTLP wants; spans have 8-byte ids, so a span UUID keeps its first half.
fn hex_id(v: &Value, len: usize) -> String {
    let s = txt(v).replace('-', "");
    if s.len() >= len && s.chars().all(|c| c.is_ascii_hexdigit()) { s[..len].to_string() } else { String::new() }
}

fn otlp_attrs(v: &Value) -> Vec<Value> {
    v.as_object().into_iter().flatten().map(|(k, v)| json!({ "key": k, "value": { "stringValue": txt(v) } })).collect()
}

fn log_doc(l: &Value) -> Value {
    json!({ "@timestamp": l["ts"], "message": l["message"], "log.level": l["level"], "service.name": l["service"],
            "attributes": unjson(&l["attributes"]), "trace.id": l["trace_id"], "span.id": l["span_id"] })
}

fn span_doc(s: &Value) -> Value {
    let mut d = s.clone();
    let o = d.as_object_mut().unwrap();
    o.remove("t");
    o.remove("project_id");
    for k in ["input", "output", "metadata"] {
        let v = unjson(&o.get(k).cloned().unwrap_or(Value::Null));
        o.insert(k.into(), v);
    }
    o.insert("@timestamp".into(), s["start_time"].clone());
    d
}

// ---------- pull from external log stores ----------

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum Source {
    /// `query` is a LogQL stream selector, e.g. {service_name="api"}.
    Loki { url: String, query: String },
    /// `index` is an index name or pattern, e.g. logs-*.
    Elasticsearch { url: String, index: String },
}

#[derive(Deserialize)]
pub struct Pull {
    from: Source,
    into: Uuid,
    #[serde(default)]
    headers: HashMap<String, String>,
    /// How far back to read.
    hours: Option<f64>,
}

/// POST /admin/pull: reads logs out of Loki or Elasticsearch into a project, in pages, oldest first.
pub async fn pull(_: Admin, State(st): State<AppState>, Json(b): Json<Pull>) -> R {
    if !sqlx::query_scalar::<_, bool>("select exists(select 1 from projects where id = $1)").bind(b.into).fetch_one(&st.db).await? {
        return Err(bad("the target project does not exist"));
    }
    let hours = b.hours.unwrap_or(24.0).clamp(0.01, 24.0 * 3650.0);
    let get = |url: String, body: Option<Value>| {
        let mut req = match body {
            Some(b) => st.http.post(&url).json(&b),
            None => st.http.get(&url),
        };
        for (k, v) in &b.headers {
            req = req.header(k, v);
        }
        async move {
            let r = req.send().await.map_err(|e| bad(&format!("cannot reach {url}: {e}")))?;
            let ok = r.status().is_success();
            let v: Value = r.json().await.unwrap_or_default();
            if !ok {
                return Err(bad(&format!("{url} answered with an error: {}", v.to_string().chars().take(300).collect::<String>())));
            }
            Ok(v)
        }
    };
    let mut total = 0usize;
    match &b.from {
        Source::Loki { url, query } => {
            let end = Utc::now().timestamp_nanos_opt().unwrap_or(0);
            let mut start = end - (hours * 3.6e12) as i64;
            loop {
                let q = format!("{}/loki/api/v1/query_range?query={}&start={start}&end={end}&limit={BATCH}&direction=forward",
                    url.trim_end_matches('/'), urlencode(query));
                let v = get(q, None).await?;
                let mut rows = Vec::new();
                let mut last = start;
                for s in v["data"]["result"].as_array().into_iter().flatten() {
                    let labels: Map<String, Value> = s["stream"].as_object().cloned().unwrap_or_default();
                    for e in s["values"].as_array().into_iter().flatten() {
                        let ns: i64 = e[0].as_str().and_then(|x| x.parse().ok()).unwrap_or(0);
                        last = last.max(ns);
                        let mut rec = Map::new();
                        rec.insert("ts".into(), ns.to_string().into());
                        for k in ["service_name", "service", "app", "job"] {
                            if let Some(s) = labels.get(k) {
                                rec.insert("service".into(), s.clone());
                                break;
                            }
                        }
                        if let Some(l) = labels.get("level").or(labels.get("detected_level")) {
                            rec.insert("level".into(), l.clone());
                        }
                        // a JSON line keeps its fields; anything else is the message
                        match serde_json::from_str::<Value>(e[1].as_str().unwrap_or("")) {
                            Ok(Value::Object(o)) => rec.extend(o),
                            _ => { rec.insert("message".into(), e[1].clone()); }
                        }
                        rec.entry("attributes").or_insert(Value::Object(labels.clone()));
                        rows.push(logs::record(Value::Object(rec)));
                    }
                }
                let n = rows.len();
                total += logs::store(&st, b.into, rows).await?;
                if n < BATCH {
                    break;
                }
                start = last + 1;
            }
        }
        Source::Elasticsearch { url, index } => {
            let base = url.trim_end_matches('/');
            let pit = get(format!("{base}/{index}/_pit?keep_alive=2m"), Some(json!({}))).await?["id"].clone();
            let mut after: Option<Value> = None;
            loop {
                let mut q = json!({
                    "size": BATCH, "pit": { "id": pit, "keep_alive": "2m" }, "sort": [{ "@timestamp": "asc" }],
                    "query": { "range": { "@timestamp": { "gte": format!("now-{}m", (hours * 60.0) as u64) } } },
                });
                if let Some(a) = &after {
                    q["search_after"] = a.clone();
                }
                let v = get(format!("{base}/_search"), Some(q)).await?;
                let hits = v["hits"]["hits"].as_array().cloned().unwrap_or_default();
                after = hits.last().map(|h| h["sort"].clone());
                let n = hits.len();
                total += logs::store(&st, b.into, hits.into_iter().map(|h| logs::record(h["_source"].clone())).collect()).await?;
                if n < BATCH {
                    break;
                }
            }
        }
    }
    Ok(Json(json!({ "ok": true, "imported": { "log": total } })))
}

fn urlencode(s: &str) -> String {
    s.bytes().map(|b| match b {
        b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
        _ => format!("%{b:02X}"),
    }).collect()
}
