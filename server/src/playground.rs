//! The playground, the "playground" module: fill a prompt's {{variables}}, send it to any configured model, see the
//! reply. With a spans module on, each try is a trace too, so its cost and tokens show with the rest.

use crate::auth::Project;
use crate::{bad, ch, experiments, ApiError, AppState, R};
use axum::{extract::State, http::StatusCode, routing::post, Json, Router};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

pub fn routes() -> Router<AppState> {
    if !crate::modules::M.on("playground") {
        return Router::new();
    }
    Router::new().route("/v1/playground", post(run))
}

#[derive(Deserialize)]
pub struct Try {
    /// Text, or chat messages [{role, content}], as a prompt version holds it.
    template: Value,
    #[serde(default)]
    variables: serde_json::Map<String, Value>,
    model: Option<String>,
    /// The prompt it came from, shown on the trace.
    prompt: Option<String>,
}

async fn run(Project(p): Project, State(st): State<AppState>, Json(b): Json<Try>) -> R {
    let llm = st.llm.clone().ok_or_else(|| bad("no model is configured on the server"))?;
    let model = b.model.filter(|m| !m.trim().is_empty()).or_else(|| llm.default_model.clone()).ok_or_else(|| bad("model required"))?;
    let messages = experiments::render(&b.template, &Value::Object(b.variables)).map_err(|e| bad(&e))?;
    let t0 = Utc::now();
    let r = crate::llm::chat(&st, &llm, &model, &messages).await.map_err(|e| ApiError(StatusCode::BAD_GATEWAY, e))?;
    let t1 = Utc::now();
    let mut trace_id = None;
    if crate::modules::M.spans() {
        let id = Uuid::new_v4();
        let span = ch::SpanIn {
            id: Uuid::new_v4(), trace_id: id, kind: Some("generation".into()), name: "playground".into(), model: Some(r.model.clone()),
            input: Some(messages), output: Some(json!(r.text)),
            // not captured as a prompt, not graded by the online judge
            metadata: Some(json!({ "klepsydra_capture": false, "klepsydra_playground": true, "prompt": b.prompt })),
            start_time: t0, end_time: Some(t1), input_tokens: r.input_tokens, cached_input_tokens: r.cached_input_tokens,
            output_tokens: r.output_tokens, ..Default::default()
        };
        ch::store_spans(&st, p, &[span]).await?;
        trace_id = Some(id);
    }
    Ok(Json(json!({
        "output": r.text, "model": r.model, "input_tokens": r.input_tokens, "output_tokens": r.output_tokens,
        "latency_s": (t1 - t0).num_milliseconds() as f64 / 1000.0, "trace_id": trace_id,
    })))
}
