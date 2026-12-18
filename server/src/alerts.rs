//! Alerts, the "alerts" module: a dashboard query (any source and measure a diagram can show, over the last N hours)
//! checked every KLEPSYDRA_ALERT_INTERVAL seconds (default 60) against a threshold. When an alert starts or stops
//! firing it posts to its webhooks and emails its addresses through the SMTP settings. A webhook is any incoming-webhook
//! URL: Slack, Discord, Microsoft Teams, Google Chat, Telegram and ntfy get their own message format, picked from the
//! URL's host; any other URL (Mattermost, Rocket.Chat, your own) gets {"text": ...}. Several replicas share the work:
//! each alert is claimed by one.

use crate::auth::{Project, User};
use crate::{bad, dashboards, internal, ApiError, AppState, R};
use axum::{
    extract::{Path, State},
    routing::{get, post, put},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use reqwest::Url;
use std::time::Duration;
use uuid::Uuid;

pub fn routes() -> Router<AppState> {
    if !crate::modules::M.on("alerts") {
        return Router::new();
    }
    Router::new()
        .route("/v1/alerts", get(list).post(create))
        .route("/v1/alerts/{id}", put(update).delete(remove))
        .route("/v1/alerts/{id}/test", post(test))
}

fn interval() -> u64 {
    std::env::var("KLEPSYDRA_ALERT_INTERVAL").ok().and_then(|v| v.parse().ok()).unwrap_or(60).max(10)
}

/// An average, rate, percentile or score decides nothing over fewer items than this (KLEPSYDRA_ALERT_MIN_SAMPLES,
/// default 10): one failed trace out of three is not a 33% error rate worth waking someone for.
fn min_samples() -> u64 {
    std::env::var("KLEPSYDRA_ALERT_MIN_SAMPLES").ok().and_then(|v| v.parse().ok()).unwrap_or(10).max(1)
}

/// Starts the checker when the module is on.
pub fn start(st: AppState) {
    if !crate::modules::M.on("alerts") {
        return;
    }
    tokio::spawn(async move {
        let every = interval();
        loop {
            if let Err(e) = tick(&st, every).await {
                eprintln!("alerts: {}", e.1);
            }
            tokio::time::sleep(Duration::from_secs(every)).await;
        }
    });
}

#[derive(Deserialize)]
pub struct AlertIn {
    name: String,
    query: Value,
    op: String,
    threshold: f64,
    webhook: Option<String>,
    #[serde(default)]
    emails: Vec<String>,
    #[serde(default = "yes")]
    enabled: bool,
}

fn yes() -> bool {
    true
}

/// The alert's query as one number: a diagram without group-by or split.
fn spec(query: &Value) -> Result<dashboards::Spec, ApiError> {
    let mut q = query.clone();
    let o = q.as_object_mut().ok_or_else(|| bad("query must be an object"))?;
    o.remove("by");
    o.remove("split");
    serde_json::from_value(q).map_err(|e| bad(&format!("query: {e}")))
}

fn check(p: Uuid, b: &AlertIn) -> Result<(), ApiError> {
    if b.name.trim().is_empty() {
        return Err(bad("name required"));
    }
    if !["<", ">"].contains(&b.op.as_str()) || !b.threshold.is_finite() {
        return Err(bad("op must be < or > and threshold a number"));
    }
    dashboards::build(p, &spec(&b.query)?)?;
    for w in hooks(b.webhook.as_deref()) {
        let u = Url::parse(w).ok().filter(|u| matches!(u.scheme(), "http" | "https"))
            .ok_or_else(|| bad(&format!("webhook {w} is not an http(s) URL")))?;
        if kind(&u) == "telegram" && !u.query_pairs().any(|(k, _)| k == "chat_id") {
            return Err(bad("a Telegram webhook is https://api.telegram.org/bot<token>/sendMessage?chat_id=<chat>"));
        }
    }
    if b.emails.iter().any(|e| !e.contains('@')) {
        return Err(bad("emails must be addresses"));
    }
    Ok(())
}

async fn list(Project(p): Project, State(st): State<AppState>) -> R {
    let v = sqlx::query_scalar("select coalesce(json_agg(a order by a.created_at), '[]') from alerts a where project_id = $1")
        .bind(p).fetch_one(&st.db).await?;
    Ok(Json(v))
}

/// Who may change alerts: a project API key (checked by Project) or a signed-in admin, not every member, because
/// an alert makes the server send requests and emails to addresses it names.
pub struct Manager;

impl axum::extract::FromRequestParts<AppState> for Manager {
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut axum::http::request::Parts, st: &AppState) -> Result<Self, ApiError> {
        if parts.headers.contains_key(axum::http::header::AUTHORIZATION) {
            return Ok(Manager);
        }
        let user = User::from_request_parts(parts, st).await?;
        if !user.is_admin {
            return Err(ApiError(axum::http::StatusCode::FORBIDDEN, "admins manage alerts".into()));
        }
        Ok(Manager)
    }
}

async fn create(_: Manager, Project(p): Project, State(st): State<AppState>, Json(b): Json<AlertIn>) -> R {
    check(p, &b)?;
    let v = sqlx::query_scalar(
        "insert into alerts (project_id, name, query, op, threshold, webhook, emails, enabled) values ($1, $2, $3, $4, $5, $6, $7, $8)
         returning to_jsonb(alerts)",
    )
    .bind(p).bind(b.name.trim()).bind(&b.query).bind(&b.op).bind(b.threshold)
    .bind(b.webhook.filter(|w| !w.is_empty())).bind(&b.emails).bind(b.enabled)
    .fetch_one(&st.db).await?;
    st.live(p, "alerts", None);
    Ok(Json(v))
}

async fn update(_: Manager, Project(p): Project, State(st): State<AppState>, Path(id): Path<Uuid>, Json(b): Json<AlertIn>) -> R {
    check(p, &b)?;
    // a changed rule starts over: not firing, checked at the next tick
    let v = sqlx::query_scalar(
        "update alerts set name = $3, query = $4, op = $5, threshold = $6, webhook = $7, emails = $8, enabled = $9,
                firing = false, checked_at = null, last_error = null
         where project_id = $1 and id = $2 returning to_jsonb(alerts)",
    )
    .bind(p).bind(id).bind(b.name.trim()).bind(&b.query).bind(&b.op).bind(b.threshold)
    .bind(b.webhook.filter(|w| !w.is_empty())).bind(&b.emails).bind(b.enabled)
    .fetch_one(&st.db).await?;
    st.live(p, "alerts", None);
    Ok(Json(v))
}

async fn remove(_: Manager, Project(p): Project, State(st): State<AppState>, Path(id): Path<Uuid>) -> R {
    sqlx::query("delete from alerts where project_id = $1 and id = $2").bind(p).bind(id).execute(&st.db).await?;
    st.live(p, "alerts", None);
    Ok(Json(json!({ "ok": true })))
}

/// The value now, and a test message to the alert's webhook and emails.
async fn test(_: Manager, Project(p): Project, State(st): State<AppState>, Path(id): Path<Uuid>) -> R {
    let a: Row = sqlx::query_as(&format!("{SELECT} where project_id = $1 and id = $2")).bind(p).bind(id).fetch_one(&st.db).await?;
    let r = value(&st, &a).await?;
    let m = a.query["measure"].as_str().unwrap_or("");
    let few = if r.decides() { String::new() } else { format!(" Too few to decide: it needs at least {}.", min_samples()) };
    let text = format!("Test of alert \"{}\": {} is {} now; it fires when {} {}{}.{few}", a.name, measure_name(&a.query), show(m, r.value),
                       side(&a.op), show(m, Some(a.threshold)), r.from(&a.query));
    let errors = notify(&st, &a, &format!("[Klepsydra] test: {}", a.name), &text).await;
    Ok(Json(json!({ "value": r.value, "samples": r.samples, "errors": errors })))
}

const SELECT: &str = "select id, project_id, name, query, op, threshold, webhook, emails, firing from alerts";

#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    project_id: Uuid,
    name: String,
    query: Value,
    op: String,
    threshold: f64,
    webhook: Option<String>,
    emails: Vec<String>,
    firing: bool,
}

/// Measures that count things are 0 over a window with no data; averages, rates and latencies have no value then.
fn zero_when_empty(measure: &str) -> bool {
    !(measure.starts_with("latency") || measure.starts_with("score_") || measure.ends_with("_rate"))
}

/// An alert's value now, and for an average, rate, percentile or score how many items it was computed from.
struct Reading {
    value: Option<f64>,
    samples: Option<u64>,
}

impl Reading {
    /// Whether the value is enough to change the alert's state.
    fn decides(&self) -> bool {
        self.value.is_some() && self.samples.is_none_or(|n| n >= min_samples())
    }

    fn from(&self, q: &Value) -> String {
        let what = match q["source"].as_str() { Some("logs") => "log lines", Some(s) => s, None => "items" };
        self.samples.map(|n| format!(" (from {n} {what})")).unwrap_or_default()
    }
}

async fn one(st: &AppState, p: Uuid, q: &Value) -> Result<Option<f64>, ApiError> {
    let (sql, params, _) = dashboards::build(p, &spec(q)?)?;
    Ok(st.ch.rows(&sql, &params).await?.first().and_then(|r| r["y"].as_f64()))
}

async fn value(st: &AppState, a: &Row) -> Result<Reading, ApiError> {
    let m = a.query["measure"].as_str().unwrap_or("");
    if zero_when_empty(m) {
        return Ok(Reading { value: Some(one(st, a.project_id, &a.query).await?.unwrap_or(0.0)), samples: None });
    }
    let mut count = a.query.clone();
    count["measure"] = json!("count");
    let samples = one(st, a.project_id, &count).await?.unwrap_or(0.0) as u64;
    let value = if samples == 0 { None } else { one(st, a.project_id, &a.query).await? };
    Ok(Reading { value, samples: Some(samples) })
}

fn fires(op: &str, threshold: f64, v: Option<f64>) -> Option<bool> {
    let v = v?;
    Some(if op == "<" { v < threshold } else { v > threshold })
}

fn side(op: &str) -> &'static str {
    if op == "<" { "below" } else { "above" }
}

/// A value in the measure's unit: seconds, a percentage, dollars, or a plain number.
fn show(measure: &str, v: Option<f64>) -> String {
    let Some(v) = v else { return "no data".into() };
    let n = |v: f64| if v.fract() == 0.0 { format!("{v}") } else { format!("{:.4}", v).trim_end_matches('0').trim_end_matches('.').to_string() };
    if measure.starts_with("latency") {
        format!("{} s", n((v * 100.0).round() / 100.0))
    } else if measure.ends_with("_rate") {
        format!("{}%", n((v * 1000.0).round() / 10.0))
    } else if measure == "cost" {
        format!("${}", n((v * 100.0).round() / 100.0))
    } else {
        n(v)
    }
}

fn measure_name(q: &Value) -> String {
    format!("{} of {} over the last {} h", q["measure"].as_str().unwrap_or("?"), q["source"].as_str().unwrap_or("?"), q["hours"].as_f64().unwrap_or(24.0))
}

/// The alert's webhook field holds one or more URLs, separated by spaces, commas or new lines.
fn hooks(field: Option<&str>) -> impl Iterator<Item = &str> {
    field.unwrap_or("").split(|c: char| c.is_whitespace() || c == ',').filter(|w| !w.is_empty())
}

/// Which service a webhook URL belongs to, from its host.
fn kind(u: &Url) -> &'static str {
    let host = u.host_str().unwrap_or("");
    let is = |d: &str| host == d || host.ends_with(&format!(".{d}"));
    if is("hooks.slack.com") {
        "slack"
    } else if is("discord.com") || is("discordapp.com") {
        // Discord's /slack and /github URLs take those services' formats
        if u.path().ends_with("/slack") { "slack" } else if u.path().ends_with("/github") { "text" } else { "discord" }
    } else if is("webhook.office.com") || is("outlook.office.com") || is("logic.azure.com") || is("powerplatform.com") || is("powerautomate.com") {
        "teams"
    } else if is("chat.googleapis.com") {
        "google"
    } else if is("api.telegram.org") {
        "telegram"
    } else if host == "ntfy.sh" || host.starts_with("ntfy.") {
        "ntfy"
    } else {
        "text"
    }
}

/// The request for one webhook: where it goes and the JSON in the service's own format.
fn message(u: &Url, subject: &str, text: &str, link: &str) -> (Url, Value) {
    let line = |s: String| if link.is_empty() { s } else { format!("{s}\n{link}") };
    let mut u = u.clone();
    let body = match kind(&u) {
        "slack" => json!({ "text": line(format!("*{subject}*\n{text}")) }),
        "discord" => json!({ "content": line(format!("**{subject}**\n{text}")).chars().take(2000).collect::<String>() }),
        "google" => json!({ "text": line(format!("*{subject}*\n{text}")) }),
        // Teams Workflows ("post to a channel when a webhook request is received") and the older connectors both take a card
        "teams" => json!({ "type": "message", "attachments": [{ "contentType": "application/vnd.microsoft.card.adaptive", "content": {
            "$schema": "http://adaptivecards.io/schemas/adaptive-card.json", "type": "AdaptiveCard", "version": "1.4",
            "body": [{ "type": "TextBlock", "text": subject, "weight": "Bolder", "size": "Medium", "wrap": true },
                     { "type": "TextBlock", "text": text, "wrap": true }],
            "actions": if link.is_empty() { json!([]) } else { json!([{ "type": "Action.OpenUrl", "title": "Open in Klepsydra", "url": link }]) } } }] }),
        "telegram" => {
            let chat = u.query_pairs().find(|(k, _)| k == "chat_id").map(|(_, v)| v.into_owned());
            if !u.path().ends_with("/sendMessage") {
                let path = format!("{}/sendMessage", u.path().trim_end_matches('/'));
                u.set_path(&path);
            }
            u.set_query(None);
            json!({ "chat_id": chat, "text": line(format!("{subject}\n{text}")), "disable_web_page_preview": true })
        }
        "ntfy" => {
            // JSON publishing goes to the server's root with the topic in the body
            let topic = u.path().trim_matches('/').to_string();
            u.set_path("/");
            u.set_query(None);
            json!({ "topic": topic, "title": subject, "message": text, "click": link, "tags": ["bell"] })
        }
        _ => json!({ "text": line(format!("{subject}\n{text}")) }),
    };
    (u, body)
}

/// Every channel is tried; the failures come back as text.
async fn notify(st: &AppState, a: &Row, subject: &str, text: &str) -> Vec<String> {
    let mut errors = Vec::new();
    let link = std::env::var("KLEPSYDRA_PUBLIC_URL").map(|u| format!("{}/#alerts", u.trim_end_matches('/'))).unwrap_or_default();
    for w in hooks(a.webhook.as_deref()) {
        let Ok(u) = Url::parse(w) else { continue };
        let (to, body) = message(&u, subject, text, &link);
        let name = match kind(&u) { "text" => "webhook", k => k };
        match st.http.post(to).json(&body).send().await {
            Ok(r) if r.status().is_success() => {}
            Ok(r) => errors.push(format!("{name}: {}", r.status())),
            Err(e) => errors.push(format!("{name}: {}", e.without_url())),
        }
    }
    for to in &a.emails {
        let link = if link.is_empty() { link.clone() } else { format!("\n{link}") };
        if let Err(e) = crate::auth::send_mail(st, to, subject, format!("{text}{link}\n")).await {
            errors.push(format!("email to {to}: {e}"));
        }
    }
    errors
}

/// Checks every due alert once. Claiming sets checked_at first, so replicas never check one alert twice.
async fn tick(st: &AppState, every: u64) -> Result<(), ApiError> {
    let due: Vec<Row> = sqlx::query_as(
        "update alerts set checked_at = now() where id in (
           select id from alerts where enabled and (checked_at is null or checked_at < now() - make_interval(secs => $1))
           for update skip locked)
         returning id, project_id, name, query, op, threshold, webhook, emails, firing",
    )
    .bind(every as f64 * 0.9).fetch_all(&st.db).await?;
    for a in due {
        let (r, err) = match value(st, &a).await {
            Ok(r) => (r, None),
            Err(e) => (Reading { value: None, samples: None }, Some(e.1)),
        };
        let v = r.value;
        // no data, too few items or a failed query keeps the current state rather than flapping
        let now = if r.decides() { fires(&a.op, a.threshold, v).unwrap_or(a.firing) } else { a.firing };
        let mut errors: Vec<String> = err.into_iter().collect();
        if now != a.firing {
            let project: String = sqlx::query_scalar("select name from projects where id = $1").bind(a.project_id).fetch_one(&st.db).await?;
            let m = a.query["measure"].as_str().unwrap_or("");
            let (state, how) = if now { ("FIRING", "") } else { ("resolved", "no longer ") };
            let subject = format!("[Klepsydra] {state}: {} ({project})", a.name);
            let text = format!("{}: {} is {}, {how}{} {}{}.", a.name, measure_name(&a.query), show(m, v), side(&a.op),
                               show(m, Some(a.threshold)), r.from(&a.query));
            errors.extend(notify(st, &a, &subject, &text).await);
        }
        sqlx::query(
            "update alerts set firing = $2, last_value = $3, last_error = $4, fired_at = case when $2 and not firing then now() else fired_at end
             where id = $1",
        )
        .bind(a.id).bind(now).bind(v).bind((!errors.is_empty()).then(|| errors.join("; "))).execute(&st.db).await.map_err(internal)?;
        if now != a.firing {
            st.live(a.project_id, "alerts", Some(a.id));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decides_firing() {
        assert_eq!(fires(">", 10.0, Some(11.0)), Some(true));
        assert_eq!(fires(">", 10.0, Some(10.0)), Some(false));
        assert_eq!(fires("<", 0.7, Some(0.5)), Some(true));
        assert_eq!(fires("<", 0.7, None), None);
        assert_eq!((show("latency_p95", Some(17.4508)), show("error_rate", Some(0.05)), show("cost", Some(50.0))), ("17.45 s".into(), "5%".into(), "$50".into()));
        assert_eq!(show("tokens", Some(1000000.0)), "1000000");
        let few = Reading { value: Some(0.5), samples: Some(3) };
        assert!(!few.decides() && Reading { value: Some(0.5), samples: Some(10) }.decides() && Reading { value: Some(0.0), samples: None }.decides());
        assert_eq!(few.from(&json!({ "source": "traces" })), " (from 3 traces)");
        assert!(zero_when_empty("cost") && zero_when_empty("errors") && !zero_when_empty("error_rate") && !zero_when_empty("score_avg"));
        let s = spec(&json!({ "source": "traces", "measure": "cost", "by": "model", "hours": 24 })).unwrap();
        assert!(dashboards::build(Uuid::nil(), &s).is_ok());
        assert!(spec(&json!("x")).is_err());
    }

    #[test]
    fn shapes_webhooks() {
        let m = |u: &str| message(&Url::parse(u).unwrap(), "S", "T", "http://k/#alerts");
        assert_eq!(m("https://hooks.slack.com/services/a").1["text"], "*S*\nT\nhttp://k/#alerts");
        assert_eq!(m("https://discord.com/api/webhooks/1/x").1["content"], "**S**\nT\nhttp://k/#alerts");
        assert_eq!(m("https://discord.com/api/webhooks/1/x/slack").1["text"], "*S*\nT\nhttp://k/#alerts");
        assert_eq!(m("https://prod-1.westeurope.logic.azure.com/workflows/x").1["attachments"][0]["content"]["body"][0]["text"], "S");
        let (u, b) = m("https://api.telegram.org/bot1:AB/sendMessage?chat_id=-100");
        assert_eq!((u.as_str(), b["chat_id"].as_str()), ("https://api.telegram.org/bot1:AB/sendMessage", Some("-100")));
        let (u, b) = m("https://ntfy.sh/my-alerts");
        assert_eq!((u.as_str(), b["topic"].as_str()), ("https://ntfy.sh/", Some("my-alerts")));
        assert_eq!(m("https://mm.example.com/hooks/x").1["text"], "S\nT\nhttp://k/#alerts");
        assert_eq!(hooks(Some("https://a, https://b\nhttps://c")).count(), 3);
    }
}
