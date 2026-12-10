//! Application logs from any app, beside the LLM traces, in ClickHouse.
//! POST /v1/logs takes OTLP/HTTP JSON (so any OpenTelemetry SDK or collector can export here), a JSON list or
//! object, NDJSON, or plain text lines; field names are matched loosely so most log shippers work unchanged.

use crate::{auth::Project, bad, ApiError, AppState, R};
use axum::{
    body::Bytes,
    extract::{Query, State},
    http::{header, HeaderMap, StatusCode},
    Json,
};
use chrono::{DateTime, TimeZone, Utc};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use uuid::Uuid;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS logs (
    project_id UUID,
    id UUID,
    ts DateTime64(6, 'UTC'),
    level LowCardinality(String),     -- trace, debug, info, warn, error or fatal
    service LowCardinality(String),
    message String CODEC(ZSTD(3)),
    attributes String CODEC(ZSTD(3)), -- JSON object text, '' when absent
    trace_id String,                  -- a Klepsydra trace id (UUID text) when the log came from inside a trace
    span_id String,
    ingested_at DateTime64(3, 'UTC') DEFAULT now64(3),
    INDEX idx_trace trace_id TYPE bloom_filter GRANULARITY 1,
    INDEX idx_msg lower(message) TYPE ngrambf_v1(3, 65536, 2, 0) GRANULARITY 4
) ENGINE = ReplacingMergeTree(ingested_at)
PARTITION BY toYYYYMM(ts)
ORDER BY (project_id, ts, id)
"#;

/// One log line, before it gets its project and id.
#[derive(Default)]
pub(crate) struct LogRow {
    pub ts: Option<DateTime<Utc>>,
    pub level: String,
    pub service: String,
    pub message: String,
    pub attributes: Map<String, Value>,
    pub trace_id: String,
    pub span_id: String,
}

pub async fn ingest(Project(p): Project, State(st): State<AppState>, headers: HeaderMap, body: Bytes) -> R {
    let ct = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("");
    if ct.contains("protobuf") {
        return Err(ApiError(StatusCode::UNSUPPORTED_MEDIA_TYPE, "send OTLP as JSON: set the exporter protocol to http/json".into()));
    }
    let rows = parse(&body)?;
    let n = store(&st, p, rows).await?;
    Ok(Json(json!({ "ingested": n })))
}

pub(crate) async fn store(st: &AppState, p: Uuid, rows: Vec<LogRow>) -> Result<usize, ApiError> {
    if rows.is_empty() {
        return Ok(0);
    }
    let now = Utc::now();
    let mut body = String::with_capacity(rows.len() * 256);
    for r in &rows {
        let attrs = if r.attributes.is_empty() { String::new() } else { Value::Object(r.attributes.clone()).to_string() };
        body.push_str(&json!({
            "project_id": p, "id": Uuid::new_v4(), "ts": r.ts.unwrap_or(now), "level": r.level, "service": r.service,
            "message": r.message, "attributes": attrs, "trace_id": r.trace_id, "span_id": r.span_id,
        }).to_string());
        body.push('\n');
    }
    st.ch.send(body, Some("INSERT INTO logs FORMAT JSONEachRow"), &[], true).await?;
    Ok(rows.len())
}

pub(crate) fn parse(body: &[u8]) -> Result<Vec<LogRow>, ApiError> {
    let text = std::str::from_utf8(body).map_err(|_| bad("logs must be UTF-8 text"))?;
    let t = text.trim_start();
    if t.starts_with('{') || t.starts_with('[') {
        if let Ok(v) = serde_json::from_str::<Value>(text) {
            if v.get("resourceLogs").is_some() {
                return Ok(otlp(&v));
            }
            return Ok(match v {
                Value::Array(a) => a.into_iter().map(record).collect(),
                Value::Object(mut o) => match o.remove("logs") {
                    Some(Value::Array(a)) => a.into_iter().map(record).collect(),
                    Some(_) => return Err(bad("logs must be a list")),
                    None => vec![record(Value::Object(o))],
                },
                other => vec![record(other)],
            });
        }
    }
    // NDJSON, or plain text: one record per line
    Ok(text.lines().filter(|l| !l.trim().is_empty())
        .map(|l| match serde_json::from_str::<Value>(l) {
            Ok(v @ Value::Object(_)) => record(v),
            _ => record(json!({ "message": l })),
        })
        .collect())
}

/// A log record from loosely named JSON fields; unknown fields become attributes.
pub(crate) fn record(v: Value) -> LogRow {
    let Value::Object(mut o) = v else { return LogRow { message: text(&v), level: "info".into(), ..Default::default() } };
    let mut take = |keys: &[&str]| keys.iter().find_map(|k| o.remove(*k)).filter(|v| !v.is_null());
    let ts = take(&["ts", "timestamp", "@timestamp", "time", "date", "asctime"]).and_then(|v| time(&v));
    let level = take(&["level", "severity", "levelname", "lvl", "severity_text", "log.level"]).map(|v| norm_level(&text(&v))).unwrap_or_else(|| "info".into());
    let service = take(&["service", "service.name", "service_name", "app", "application"]).map(|v| text(&v)).unwrap_or_default();
    let message = take(&["message", "msg", "body", "log", "text", "event"]).map(|v| text(&v)).unwrap_or_default();
    let trace_id = take(&["trace_id", "traceId", "trace.id"]).map(|v| norm_trace(&text(&v))).unwrap_or_default();
    let span_id = take(&["span_id", "spanId", "span.id"]).map(|v| text(&v)).unwrap_or_default();
    let mut attributes = match o.remove("attributes") {
        Some(Value::Object(a)) => a,
        _ => Map::new(),
    };
    attributes.extend(o);
    LogRow { ts, level, service, message, attributes, trace_id, span_id }
}

/// OTLP/HTTP JSON logs (ExportLogsServiceRequest).
fn otlp(v: &Value) -> Vec<LogRow> {
    let mut out = Vec::new();
    for rl in v["resourceLogs"].as_array().into_iter().flatten() {
        let resource = kv(&rl["resource"]["attributes"]);
        let service = resource.get("service.name").map(text).unwrap_or_default();
        for sl in rl["scopeLogs"].as_array().into_iter().flatten() {
            for r in sl["logRecords"].as_array().into_iter().flatten() {
                let mut attributes = kv(&r["attributes"]);
                for (k, v) in &resource {
                    if k != "service.name" {
                        attributes.entry(format!("resource.{k}")).or_insert(v.clone());
                    }
                }
                let level = match r["severityText"].as_str().filter(|s| !s.is_empty()) {
                    Some(s) => norm_level(s),
                    None => match r["severityNumber"].as_u64().unwrap_or(9) {
                        0..=4 => "trace", 5..=8 => "debug", 9..=12 => "info", 13..=16 => "warn", 17..=20 => "error", _ => "fatal",
                    }.into(),
                };
                let ts = [&r["timeUnixNano"], &r["observedTimeUnixNano"]].into_iter().find_map(|t| time(t).filter(|t| t.timestamp() > 0));
                out.push(LogRow {
                    ts, level, service: service.clone(), message: text(&any(&r["body"])), attributes,
                    trace_id: norm_trace(r["traceId"].as_str().unwrap_or("")), span_id: r["spanId"].as_str().unwrap_or("").into(),
                });
            }
        }
    }
    out
}

/// OTLP AnyValue to plain JSON.
fn any(v: &Value) -> Value {
    if let Some(s) = v.get("stringValue") { return s.clone(); }
    if let Some(i) = v.get("intValue") { return i.as_str().and_then(|s| s.parse::<i64>().ok()).map(Value::from).unwrap_or(i.clone()); }
    if let Some(d) = v.get("doubleValue") { return d.clone(); }
    if let Some(b) = v.get("boolValue") { return b.clone(); }
    if let Some(a) = v.get("arrayValue") { return Value::Array(a["values"].as_array().into_iter().flatten().map(any).collect()); }
    if let Some(k) = v.get("kvlistValue") { return Value::Object(kv(&k["values"])); }
    if let Some(b) = v.get("bytesValue") { return b.clone(); }
    Value::Null
}

fn kv(list: &Value) -> Map<String, Value> {
    list.as_array().into_iter().flatten()
        .filter_map(|e| Some((e["key"].as_str()?.to_string(), any(&e["value"]))))
        .collect()
}

fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// RFC 3339 text, or a number of seconds, milliseconds, microseconds or nanoseconds since 1970 (as JSON or as text).
fn time(v: &Value) -> Option<DateTime<Utc>> {
    let n = match v {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => match s.parse::<f64>() {
            Ok(n) => n,
            Err(_) => return DateTime::parse_from_rfc3339(s).ok().map(|t| t.with_timezone(&Utc))
                .or_else(|| s.parse::<DateTime<Utc>>().ok()),
        },
        _ => return None,
    };
    let nanos = if n > 1e17 { n } else if n > 1e14 { n * 1e3 } else if n > 1e11 { n * 1e6 } else { n * 1e9 };
    Some(Utc.timestamp_nanos(nanos as i64))
}

pub(crate) fn norm_level(s: &str) -> String {
    match s.trim().to_ascii_lowercase().as_str() {
        "trace" | "verbose" => "trace",
        "debug" | "dbg" => "debug",
        "warn" | "warning" => "warn",
        "error" | "err" | "exception" => "error",
        "fatal" | "critical" | "crit" | "panic" | "emergency" | "alert" => "fatal",
        _ => "info",
    }.into()
}

/// OTLP hex trace ids become UUID text, so a log links to the Klepsydra trace it belongs to.
fn norm_trace(s: &str) -> String {
    match Uuid::try_parse(s) {
        Ok(u) => u.to_string(),
        Err(_) => s.to_string(),
    }
}

#[derive(Deserialize)]
pub struct LogQuery {
    q: Option<String>,
    /// Comma-separated levels, e.g. "warn,error".
    level: Option<String>,
    service: Option<String>,
    trace_id: Option<String>,
    hours: Option<f64>,
    limit: Option<u32>,
    offset: Option<u32>,
}

pub async fn list(Project(p): Project, State(st): State<AppState>, Query(q): Query<LogQuery>) -> R {
    let mut sql = "SELECT ts, id, level, service, message, attributes, trace_id, span_id FROM logs FINAL WHERE project_id = {p:UUID}".to_string();
    let mut params = vec![("p", p.to_string())];
    if let Some(h) = q.hours.filter(|h| *h > 0.0) {
        sql += " AND ts > now64(6) - toIntervalSecond({secs:UInt64})";
        params.push(("secs", ((h * 3600.0) as u64).to_string()));
    }
    if let Some(l) = q.level.as_deref().filter(|s| !s.is_empty()) {
        sql += " AND has(splitByChar(',', {levels:String}), level)";
        params.push(("levels", l.to_string()));
    }
    if let Some(s) = q.service.as_deref().filter(|s| !s.is_empty()) {
        sql += " AND service = {svc:String}";
        params.push(("svc", s.to_string()));
    }
    if let Some(t) = q.trace_id.as_deref().filter(|s| !s.is_empty()) {
        sql += " AND trace_id = {tid:String}";
        params.push(("tid", t.to_string()));
    }
    if let Some(text) = q.q.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        // LIKE on lower(message) can use the ngram index; % and _ typed by the user are literal
        sql += " AND lower(message) LIKE {like:String}";
        let esc = text.to_lowercase().replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
        params.push(("like", format!("%{esc}%")));
    }
    sql += " ORDER BY ts DESC LIMIT {limit:UInt32} OFFSET {offset:UInt32}";
    params.push(("limit", q.limit.unwrap_or(100).clamp(1, 1000).to_string()));
    params.push(("offset", q.offset.unwrap_or(0).to_string()));
    let mut logs = st.ch.rows(&sql, &params).await?;
    for row in logs.iter_mut() {
        if let Some(Value::String(s)) = row.get("attributes") {
            row["attributes"] = if s.is_empty() { Value::Null } else { serde_json::from_str(s).unwrap_or(Value::Null) };
        }
    }
    // the service filter's choices: the services that logged in the last 7 days
    let services: Vec<Value> = st.ch.rows(
        "SELECT service, count() AS n FROM logs FINAL WHERE project_id = {p:UUID} AND ts > now64(6) - INTERVAL 7 DAY GROUP BY service ORDER BY n DESC LIMIT 100",
        &[("p", p.to_string())],
    ).await?;
    Ok(Json(json!({ "logs": logs, "services": services.iter().map(|r| r["service"].clone()).collect::<Vec<_>>() })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_every_shape() {
        let otlp = br#"{"resourceLogs":[{"resource":{"attributes":[{"key":"service.name","value":{"stringValue":"api"}}]},
          "scopeLogs":[{"logRecords":[{"timeUnixNano":"1700000000000000000","severityNumber":17,"body":{"stringValue":"boom"},
          "traceId":"5b8efff798038103d269b633813fc60c","attributes":[{"key":"n","value":{"intValue":"3"}}]}]}]}]}"#;
        let r = &parse(otlp).unwrap()[0];
        assert_eq!((r.level.as_str(), r.service.as_str(), r.message.as_str()), ("error", "api", "boom"));
        assert_eq!(r.trace_id, "5b8efff7-9803-8103-d269-b633813fc60c");
        assert_eq!(r.attributes["n"], 3);
        assert_eq!(r.ts.unwrap().timestamp(), 1_700_000_000);

        let list = parse(br#"[{"msg":"hi","levelname":"WARNING","app":"web","user":"u1","ts":1700000000123}]"#).unwrap();
        assert_eq!((list[0].level.as_str(), list[0].service.as_str()), ("warn", "web"));
        assert_eq!(list[0].attributes["user"], "u1");
        assert_eq!(list[0].ts.unwrap().timestamp_millis(), 1_700_000_000_123);

        let lines = parse(b"plain line\n{\"message\":\"json line\",\"level\":\"critical\"}\n\n").unwrap();
        assert_eq!(lines.len(), 2);
        assert_eq!((lines[0].message.as_str(), lines[1].level.as_str()), ("plain line", "fatal"));
    }
}
