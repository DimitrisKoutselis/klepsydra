//! Server-side experiments: run a registry prompt over a dataset with the configured model, then score each output
//! by exact match, contains, or an LLM judge. Every item becomes a trace, so its cost and latency show like any other.
//! The model is an OpenAI-compatible endpoint (LLM_BASE_URL) or Azure OpenAI (AZURE_OPENAI_ENDPOINT).

use crate::{auth::Project, bad, ch, internal, ApiError, AppState, R};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::{sync::Arc, time::Duration};
use uuid::Uuid;

const LLM_TIMEOUT: Duration = Duration::from_secs(180);
const CONCURRENCY: usize = 4;
pub const SCORERS: [&str; 3] = ["exact_match", "contains", "llm_judge"];
const DEFAULT_CRITERIA: &str = "Is the output correct, and does it fully answer the input? \
When an expected output is given, judge the output against it: the meaning must match, the wording may differ.";

pub struct Llm {
    azure: bool,
    base: String,
    key: Option<String>,
    api_version: String,
    pub default_model: Option<String>,
}

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

impl Llm {
    /// Azure OpenAI when AZURE_OPENAI_ENDPOINT is set, else any OpenAI-compatible LLM_BASE_URL; None turns UI runs and
    /// the judge off.
    pub fn from_env() -> Option<Self> {
        let default_model = env("LLM_DEFAULT_MODEL");
        if let Some(endpoint) = env("AZURE_OPENAI_ENDPOINT") {
            return Some(Llm {
                azure: true,
                base: endpoint.trim_end_matches('/').into(),
                key: Some(env("AZURE_OPENAI_API_KEY").expect("AZURE_OPENAI_API_KEY is required with AZURE_OPENAI_ENDPOINT")),
                api_version: env("OPENAI_API_VERSION").unwrap_or_else(|| "2024-10-21".into()),
                default_model,
            });
        }
        env("LLM_BASE_URL").map(|base| Llm {
            azure: false,
            base: base.trim_end_matches('/').into(),
            key: env("LLM_API_KEY"), // optional: local servers such as Ollama take none
            api_version: String::new(),
            default_model,
        })
    }
}

pub struct Reply {
    text: String,
    model: String,
    input_tokens: Option<u32>,
    cached_input_tokens: Option<u32>,
    output_tokens: Option<u32>,
}

/// One chat completion. `model` is the model name, or the deployment name on Azure.
async fn chat(st: &AppState, llm: &Llm, model: &str, messages: &Value) -> Result<Reply, String> {
    let req = if llm.azure {
        st.http.post(format!("{}/openai/deployments/{model}/chat/completions?api-version={}", llm.base, llm.api_version))
            .header("api-key", llm.key.as_deref().unwrap_or_default())
            .json(&json!({ "messages": messages }))
    } else {
        let r = st.http.post(format!("{}/chat/completions", llm.base)).json(&json!({ "model": model, "messages": messages }));
        match &llm.key {
            Some(k) => r.bearer_auth(k),
            None => r,
        }
    };
    let resp = req.timeout(LLM_TIMEOUT).send().await.map_err(|e| format!("model call failed: {e}"))?;
    let status = resp.status();
    let body: Value = resp.json().await.map_err(|e| format!("model returned no JSON ({status}): {e}"))?;
    if !status.is_success() {
        return Err(format!("model error {status}: {}", body["error"]["message"].as_str().unwrap_or(&body.to_string())));
    }
    let text = body["choices"][0]["message"]["content"].as_str().ok_or("model reply has no content")?.to_string();
    let tok = |k: &str| body["usage"][k].as_u64().map(|n| n as u32);
    Ok(Reply {
        text,
        model: body["model"].as_str().unwrap_or(model).to_string(),
        input_tokens: tok("prompt_tokens"),
        cached_input_tokens: body["usage"]["prompt_tokens_details"]["cached_tokens"].as_u64().map(|n| n as u32),
        output_tokens: tok("completion_tokens"),
    })
}

/// Names of the {{variables}} in a text, in order of first use.
fn var_names(text: &str, out: &mut Vec<String>) {
    let mut rest = text;
    while let Some(i) = rest.find("{{") {
        let Some(j) = rest[i..].find("}}") else { break };
        let name = rest[i + 2..i + j].trim().to_string();
        if !name.is_empty() && !out.contains(&name) {
            out.push(name);
        }
        rest = &rest[i + j + 2..];
    }
}

fn fill(text: &str, vars: &Map<String, Value>) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(i) = rest.find("{{") {
        let Some(j) = rest[i..].find("}}") else { break };
        out.push_str(&rest[..i]);
        match vars.get(rest[i + 2..i + j].trim()) {
            Some(v) => out.push_str(&as_text(v)),
            None => out.push_str(&rest[i..i + j + 2]), // unknown variable: left visible, not silently dropped
        }
        rest = &rest[i + j + 2..];
    }
    out + rest
}

fn as_text(v: &Value) -> String {
    v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string())
}

/// The chat messages for one dataset item. An object input fills variables by key; any other input fills the
/// template's only variable. `{{input}}` is always the whole input.
fn render(template: &Value, input: &Value) -> Result<Value, String> {
    let msgs: Vec<(String, String)> = match template {
        Value::String(s) => vec![("user".into(), s.clone())],
        Value::Array(a) => a.iter().map(|m| (m["role"].as_str().unwrap_or("user").to_string(), as_text(&m["content"]))).collect(),
        _ => return Err("prompt template must be text or chat messages".into()),
    };
    let mut names = Vec::new();
    msgs.iter().for_each(|(_, c)| var_names(c, &mut names));
    let mut vars = input.as_object().cloned().unwrap_or_default();
    if !input.is_object() && names.len() == 1 {
        vars.insert(names[0].clone(), input.clone());
    }
    vars.entry("input").or_insert_with(|| input.clone());
    if let Some(missing) = names.iter().find(|n| !vars.contains_key(*n)) {
        return Err(format!("the item has no value for {{{{{missing}}}}}"));
    }
    Ok(msgs.into_iter().map(|(role, c)| json!({ "role": role, "content": fill(&c, &vars) })).collect())
}

fn exact_match(output: &str, expected: &Value) -> f64 {
    (output.trim() == as_text(expected).trim()) as u8 as f64
}

/// Case-insensitive: does the output contain the expected text?
fn contains(output: &str, expected: &Value) -> f64 {
    output.to_lowercase().contains(as_text(expected).trim().to_lowercase().as_str()) as u8 as f64
}

/// Asks the model to grade the output from 0 to 1. Returns the score, the reason and the judge's own reply for its span.
async fn judge(st: &AppState, llm: &Llm, model: &str, criteria: &str, input: &Value, output: &str, expected: Option<&Value>)
    -> Result<(f64, String, Value, Reply), String> {
    let mut case = format!("INPUT:\n{}\n\nOUTPUT:\n{output}", as_text(input));
    if let Some(e) = expected.filter(|e| !e.is_null()) {
        case.push_str(&format!("\n\nEXPECTED OUTPUT:\n{}", as_text(e)));
    }
    let messages = json!([
        { "role": "system", "content": format!(
            "You grade the OUTPUT of an AI system. Criteria: {criteria}\n\
             Reply with JSON only: {{\"score\": <number from 0 to 1>, \"reason\": \"<one sentence>\"}}") },
        { "role": "user", "content": case },
    ]);
    let r = chat(st, llm, model, &messages).await?;
    // The first {...} in the reply: models sometimes wrap JSON in a code fence.
    let parsed: Value = r.text.find('{').zip(r.text.rfind('}'))
        .and_then(|(a, b)| serde_json::from_str(&r.text[a..=b]).ok())
        .ok_or_else(|| format!("judge reply is not JSON: {}", r.text))?;
    let score = parsed["score"].as_f64().ok_or_else(|| format!("judge reply has no score: {}", r.text))?.clamp(0.0, 1.0);
    Ok((score, parsed["reason"].as_str().unwrap_or_default().to_string(), messages, r))
}

pub async fn llm_info(_: Project, State(st): State<AppState>) -> R {
    Ok(Json(match &st.llm {
        Some(l) => json!({ "configured": true, "provider": if l.azure { "azure" } else { "openai" }, "default_model": l.default_model }),
        None => json!({ "configured": false }),
    }))
}

fn need_llm(st: &AppState) -> Result<Arc<Llm>, ApiError> {
    st.llm.clone().ok_or_else(|| bad("no model is configured on the server: set LLM_BASE_URL or AZURE_OPENAI_ENDPOINT"))
}

fn pick_model(llm: &Llm, model: Option<String>) -> Result<String, ApiError> {
    model.filter(|m| !m.trim().is_empty()).or_else(|| llm.default_model.clone())
        .ok_or_else(|| bad("model required (no LLM_DEFAULT_MODEL set)"))
}

#[derive(Deserialize)]
pub struct JudgeReq {
    input: Value,
    output: Value,
    expected_output: Option<Value>,
    model: Option<String>,
    criteria: Option<String>,
}

/// The SDK's llm_judge evaluator calls this, so judging uses the server's model credentials.
pub async fn judge_one(_: Project, State(st): State<AppState>, Json(b): Json<JudgeReq>) -> R {
    let llm = need_llm(&st)?;
    let model = pick_model(&llm, b.model)?;
    let criteria = b.criteria.as_deref().filter(|c| !c.trim().is_empty()).unwrap_or(DEFAULT_CRITERIA);
    let (score, reason, ..) = judge(&st, &llm, &model, criteria, &b.input, &as_text(&b.output), b.expected_output.as_ref()).await
        .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, e))?;
    Ok(Json(json!({ "score": score, "reason": reason })))
}

/// Online evaluation: the judge grades a sample of the project's finished traces (projects.judge_sample_rate), in the
/// background, as each root span arrives. The score is named llm_judge, its comment is the judge's reason.
/// shortcut: the judge's own model call is not traced, so its cost shows nowhere; add it as a span if that matters.
pub(crate) async fn judge_live(st: &AppState, p: Uuid, spans: &[ch::SpanIn]) {
    let Some(llm) = st.llm.clone() else { return };
    // finished roots with an output, not experiment items (those are scored by their run)
    let roots: Vec<&ch::SpanIn> = spans.iter().filter(|s| s.parent_id.is_none() && s.end_time.is_some() && s.output.is_some()
        && !s.name.starts_with("experiment:") && !s.metadata.as_ref().is_some_and(|m| m.get("run_id").is_some())).collect();
    if roots.is_empty() {
        return;
    }
    let settings: Option<(f64, Option<String>, Option<String>)> = match sqlx::query_as(
        "select judge_sample_rate, judge_criteria, judge_model from projects where id = $1 and judge_sample_rate > 0",
    ).bind(p).fetch_optional(&st.db).await {
        Ok(s) => s,
        Err(e) => return eprintln!("online judge: {e}"),
    };
    let Some((rate, criteria, model)) = settings else { return };
    let Ok(model) = pick_model(&llm, model) else { return eprintln!("online judge: no model (set one on the project or LLM_DEFAULT_MODEL)") };
    let criteria = criteria.filter(|c| !c.trim().is_empty()).unwrap_or_else(|| DEFAULT_CRITERIA.into());
    for r in roots {
        // Sampled by trace id, so a root sent twice is judged at most once (and its score keeps the same id).
        if (r.trace_id.as_u128() % 1_000_000) as f64 >= rate * 1_000_000.0 {
            continue;
        }
        let (st, llm, model, criteria) = (st.clone(), llm.clone(), model.clone(), criteria.clone());
        let (trace, input, output) = (r.trace_id, r.input.clone().unwrap_or(Value::Null), as_text(r.output.as_ref().unwrap()));
        tokio::spawn(async move {
            match judge(&st, &llm, &model, &criteria, &input, &output, None).await {
                // the trace id doubles as the score id: one online judge score per trace
                Ok((score, reason, ..)) => if let Err(e) = crate::scores::store(&st, p, trace, trace, None, "llm_judge", score, &reason, "judge").await {
                    eprintln!("online judge: cannot store the score: {}", e.1);
                },
                Err(e) => eprintln!("online judge, trace {trace}: {e}"),
            }
        });
    }
}

#[derive(Deserialize)]
pub struct NewExperiment {
    name: Option<String>,
    prompt: String,
    version: Option<i32>,
    model: Option<String>,
    #[serde(default)]
    scorers: Vec<String>,
    judge_model: Option<String>,
    criteria: Option<String>,
}

struct Plan {
    project: Uuid,
    run: Uuid,
    name: String,
    prompt: String,
    template: Value,
    model: String,
    scorers: Vec<String>,
    judge_model: String,
    criteria: String,
}

/// Starts a run in the background and returns it at once; its metadata.status goes running -> done.
pub async fn start(Project(p): Project, State(st): State<AppState>, Path(ds): Path<String>, Json(b): Json<NewExperiment>) -> R {
    let llm = need_llm(&st)?;
    let model = pick_model(&llm, b.model)?;
    if let Some(s) = b.scorers.iter().find(|s| !SCORERS.contains(&s.as_str())) {
        return Err(bad(&format!("unknown scorer {s:?}: use exact_match, contains, llm_judge")));
    }
    let (version, template): (i32, Value) = sqlx::query_as(
        "select version, template from prompts where project_id = $1 and name = $2 and ($3::int is null or version = $3)
         order by version desc limit 1",
    )
    .bind(p).bind(&b.prompt).bind(b.version).fetch_optional(&st.db).await?
    .ok_or(ApiError(StatusCode::NOT_FOUND, "prompt version not found".into()))?;
    let items: Vec<(Uuid, Value, Option<Value>)> = sqlx::query_as(
        "select i.id, i.input, i.expected_output from dataset_items i join datasets d on d.id = i.dataset_id
         where d.project_id = $1 and d.name = $2 order by i.created_at",
    )
    .bind(p).bind(&ds).fetch_all(&st.db).await?;
    if items.is_empty() {
        return Err(bad("the dataset has no items"));
    }
    // Fail fast on a template the items cannot fill, before any model call is paid for.
    render(&template, &items[0].1).map_err(|e| bad(&e))?;
    let name = b.name.filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| format!("{}-v{version}-{}", b.prompt, Utc::now().format("%Y%m%d-%H%M%S")));
    let judge_model = b.judge_model.filter(|m| !m.trim().is_empty()).unwrap_or_else(|| model.clone());
    let criteria = b.criteria.filter(|c| !c.trim().is_empty()).unwrap_or_else(|| DEFAULT_CRITERIA.into());
    let meta = json!({ "source": "server", "status": "running", "prompt": b.prompt, "version": version, "model": model,
                       "scorers": b.scorers, "judge_model": b.scorers.iter().any(|s| s == "llm_judge").then_some(&judge_model),
                       "criteria": b.scorers.iter().any(|s| s == "llm_judge").then_some(&criteria), "total": items.len() });
    let run: Value = sqlx::query_scalar(
        "insert into runs (dataset_id, name, metadata) select id, $3, $4 from datasets where project_id = $1 and name = $2
         returning to_jsonb(runs)",
    )
    .bind(p).bind(&ds).bind(&name).bind(&meta).fetch_one(&st.db).await?;
    let plan = Arc::new(Plan {
        project: p,
        run: run["id"].as_str().and_then(|s| s.parse().ok()).ok_or_else(|| internal("run without id"))?,
        name, prompt: b.prompt, template, model, scorers: b.scorers, judge_model, criteria,
    });
    st.live(p, "run", Some(plan.run));
    tokio::spawn(execute(st, llm, plan, items));
    Ok(Json(run))
}

async fn execute(st: AppState, llm: Arc<Llm>, plan: Arc<Plan>, items: Vec<(Uuid, Value, Option<Value>)>) {
    let gate = Arc::new(tokio::sync::Semaphore::new(CONCURRENCY));
    let mut jobs = tokio::task::JoinSet::new();
    for (id, input, expected) in items {
        let (st, llm, plan, gate) = (st.clone(), llm.clone(), plan.clone(), gate.clone());
        jobs.spawn(async move {
            let _slot = gate.acquire_owned().await;
            run_item(&st, &llm, &plan, id, input, expected).await
        });
    }
    let mut errors = 0;
    while let Some(r) = jobs.join_next().await {
        if !matches!(r, Ok(Ok(()))) {
            errors += 1;
        }
    }
    let done = json!({ "status": "done", "errors": errors });
    if let Err(e) = sqlx::query("update runs set metadata = coalesce(metadata, '{}') || $2 where id = $1")
        .bind(plan.run).bind(done).execute(&st.db).await {
        eprintln!("experiment {}: cannot mark done: {e}", plan.run);
    }
    st.live(plan.project, "run", Some(plan.run));
}

/// One item: render, call the model, score, and store a trace (task span, model span, judge span) plus the run item.
async fn run_item(st: &AppState, llm: &Llm, plan: &Plan, item: Uuid, input: Value, expected: Option<Value>) -> Result<(), String> {
    let trace = Uuid::new_v4();
    let started = Utc::now();
    let mut spans = Vec::new();
    let mut scores = Map::new();
    let mut error = None;
    let mut output = None;
    match render(&plan.template, &input) {
        Err(e) => error = Some(e),
        Ok(messages) => {
            let t0 = Utc::now();
            match chat(st, llm, &plan.model, &messages).await {
                Err(e) => error = Some(e),
                Ok(r) => {
                    spans.push(ch::SpanIn {
                        id: Uuid::new_v4(), trace_id: trace, kind: Some("generation".into()), name: plan.prompt.clone(),
                        model: Some(r.model), input: Some(messages), output: Some(json!(r.text)),
                        metadata: Some(json!({ "klepsydra_prompt": plan.prompt })),
                        start_time: t0, end_time: Some(Utc::now()),
                        input_tokens: r.input_tokens, cached_input_tokens: r.cached_input_tokens, output_tokens: r.output_tokens, ..Default::default()
                    });
                    output = Some(r.text);
                }
            }
        }
    }
    if let Some(out) = &output {
        let exp = expected.as_ref().filter(|e| !e.is_null());
        for s in &plan.scorers {
            match (s.as_str(), exp) {
                ("exact_match", Some(e)) => { scores.insert(s.clone(), json!(exact_match(out, e))); }
                ("contains", Some(e)) => { scores.insert(s.clone(), json!(contains(out, e))); }
                ("llm_judge", _) => {
                    let t0 = Utc::now();
                    match judge(st, llm, &plan.judge_model, &plan.criteria, &input, out, exp).await {
                        Ok((score, reason, messages, r)) => {
                            scores.insert(s.clone(), json!(score));
                            spans.push(ch::SpanIn {
                                id: Uuid::new_v4(), trace_id: trace, kind: Some("generation".into()), name: "llm_judge".into(),
                                model: Some(r.model), input: Some(messages), output: Some(json!({ "score": score, "reason": reason })),
                                metadata: Some(json!({ "klepsydra_capture": false })),
                                start_time: t0, end_time: Some(Utc::now()),
                                input_tokens: r.input_tokens, cached_input_tokens: r.cached_input_tokens, output_tokens: r.output_tokens, ..Default::default()
                            });
                        }
                        Err(e) => error = Some(format!("judge: {e}")),
                    }
                }
                _ => {} // exact_match / contains need an expected output
            }
        }
    }
    let root = Uuid::new_v4();
    for s in &mut spans {
        s.parent_id = Some(root);
    }
    spans.push(ch::SpanIn {
        id: root, trace_id: trace, kind: Some("chain".into()), name: format!("experiment:{}", plan.name),
        input: Some(input), output: output.as_ref().map(|o| json!(o)), error: error.clone(),
        metadata: Some(json!({ "run": plan.name, "run_id": plan.run, "item_id": item, "scores": scores })),
        start_time: started, end_time: Some(Utc::now()), ..Default::default()
    });
    ch::store_spans(st, plan.project, &spans).await.map_err(|e| e.1)?;
    sqlx::query(
        "insert into run_items (run_id, item_id, trace_id, output, scores) values ($1, $2, $3, $4, $5)
         on conflict (run_id, item_id) do update set trace_id = excluded.trace_id, output = excluded.output, scores = excluded.scores",
    )
    .bind(plan.run).bind(item).bind(trace).bind(output.map(|o| json!(o))).bind(Value::Object(scores))
    .execute(&st.db).await.map_err(|e| e.to_string())?;
    st.live(plan.project, "run", Some(plan.run));
    error.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_and_scores() {
        let tpl = json!([{ "role": "system", "content": "Be brief." }, { "role": "user", "content": "Capital of {{country}}?" }]);
        assert_eq!(render(&tpl, &json!("France")).unwrap()[1]["content"], "Capital of France?");
        assert_eq!(render(&tpl, &json!({ "country": "Italy" })).unwrap()[1]["content"], "Capital of Italy?");
        assert!(render(&json!("{{a}} {{b}}"), &json!("x")).is_err()); // two variables, a plain input fills neither
        assert_eq!(render(&json!("Q: {{input}}"), &json!({ "q": 1 })).unwrap()[0]["content"], r#"Q: {"q":1}"#);
        assert_eq!(exact_match(" Paris\n", &json!("Paris")), 1.0);
        assert_eq!(exact_match("paris", &json!("Paris")), 0.0);
        assert_eq!(contains("The capital is PARIS.", &json!("paris")), 1.0);
        assert_eq!(contains("Rome", &json!("paris")), 0.0);
    }
}
