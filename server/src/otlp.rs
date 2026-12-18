//! POST /v1/traces: OpenTelemetry traces over OTLP/HTTP (protobuf or JSON), so any language or framework with an
//! OpenTelemetry exporter can send traces. LLM fields are read from the GenAI semantic conventions (gen_ai.*), from
//! OpenLLMetry's indexed gen_ai.prompt.N.* attributes and from OpenInference (llm.*, input.value); every other
//! attribute is kept as metadata.

use crate::{
    auth::Project,
    bad,
    ch::{store_spans, SpanIn},
    logs::{gunzip, kv, norm_trace, time, PROTOBUF},
    ApiError, AppState, R,
};
use axum::{
    body::Bytes,
    extract::State,
    http::{header, HeaderMap, StatusCode},
    Json,
};
use serde_json::{json, Map, Value};
use uuid::Uuid;

pub async fn ingest(Project(p): Project, State(st): State<AppState>, headers: HeaderMap, body: Bytes) -> R {
    let head = |h| headers.get(h).and_then(|v: &header::HeaderValue| v.to_str().ok()).unwrap_or("");
    let body = if head(header::CONTENT_ENCODING).eq_ignore_ascii_case("gzip") { Bytes::from(gunzip(&body)?) } else { body };
    let v = if head(header::CONTENT_TYPE).contains("protobuf") {
        if !*PROTOBUF {
            return Err(ApiError(StatusCode::UNSUPPORTED_MEDIA_TYPE, "OTLP protobuf is off on this server (KLEPSYDRA_OTLP_PROTOBUF): set the exporter protocol to http/json".into()));
        }
        pb::to_json(&body)?
    } else {
        serde_json::from_slice(&body).map_err(|_| bad("expected OTLP traces: protobuf, or JSON with resourceSpans"))?
    };
    let mut spans = spans(&v);
    crate::mask::spans(&mut spans);
    store_spans(&st, p, &spans).await?;
    Ok(Json(json!({ "ingested": spans.len() })))
}

/// An 8-byte OTLP span id as a UUID: the id in the first half, zeros after (the reverse of the OTLP export's mapping).
fn span_uuid(hex: &str) -> Option<Uuid> {
    let hex = hex.trim();
    if hex.is_empty() || hex.chars().all(|c| c == '0') {
        return None;
    }
    Uuid::try_parse(hex).ok().or_else(|| Uuid::try_parse(&format!("{hex:0<32}")).ok())
}

fn int(v: Option<&Value>) -> Option<u32> {
    v.and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok())).map(|n| n.min(u32::MAX as u64) as u32)
}

/// JSON text stays text unless it parses.
fn json_text(v: Value) -> Value {
    match &v {
        Value::String(s) if s.starts_with('{') || s.starts_with('[') => serde_json::from_str(s).unwrap_or(v),
        _ => v,
    }
}

/// OpenLLMetry's gen_ai.prompt.0.role / gen_ai.prompt.0.content / ... as a list of messages.
fn indexed(attrs: &mut Map<String, Value>, prefix: &str) -> Option<Value> {
    let mut msgs: Vec<(usize, Map<String, Value>)> = Vec::new();
    let keys: Vec<String> = attrs.keys().filter(|k| k.starts_with(prefix)).cloned().collect();
    for k in keys {
        let Some((i, field)) = k[prefix.len()..].split_once('.') else { continue };
        let Ok(i) = i.parse::<usize>() else { continue };
        let v = attrs.remove(&k).unwrap();
        match msgs.iter_mut().find(|(j, _)| *j == i) {
            Some((_, m)) => { m.insert(field.into(), v); }
            None => msgs.push((i, Map::from_iter([(field.to_string(), v)]))),
        }
    }
    msgs.sort_by_key(|(i, _)| *i);
    (!msgs.is_empty()).then(|| Value::Array(msgs.into_iter().map(|(_, m)| Value::Object(m)).collect()))
}

/// OTLP/HTTP JSON traces (ExportTraceServiceRequest) as Klepsydra spans.
pub(crate) fn spans(v: &Value) -> Vec<SpanIn> {
    let mut out = Vec::new();
    for rs in v["resourceSpans"].as_array().into_iter().flatten() {
        let resource = kv(&rs["resource"]["attributes"]);
        for ss in rs["scopeSpans"].as_array().into_iter().flatten() {
            for s in ss["spans"].as_array().into_iter().flatten() {
                let (Ok(trace_id), Some(id)) = (Uuid::try_parse(&norm_trace(s["traceId"].as_str().unwrap_or(""))), span_uuid(s["spanId"].as_str().unwrap_or(""))) else { continue };
                let Some(start_time) = time(&s["startTimeUnixNano"]) else { continue };
                let mut a = kv(&s["attributes"]);
                let mut take = |keys: &[&str]| keys.iter().find_map(|k| a.remove(*k)).filter(|v| !v.is_null());
                let model = take(&["gen_ai.response.model", "gen_ai.request.model", "llm.model_name"]);
                let input_tokens = int(take(&["gen_ai.usage.input_tokens", "gen_ai.usage.prompt_tokens", "llm.token_count.prompt"]).as_ref());
                let output_tokens = int(take(&["gen_ai.usage.output_tokens", "gen_ai.usage.completion_tokens", "llm.token_count.completion"]).as_ref());
                let cached_input_tokens = int(take(&["gen_ai.usage.cache_read.input_tokens", "gen_ai.usage.cache_read_input_tokens",
                                                      "llm.token_count.prompt_details.cache_read"]).as_ref());
                let session_id = take(&["session.id", "gen_ai.conversation.id"]).map(|v| crate::logs::text(&v));
                let user_id = take(&["user.id", "enduser.id"]).map(|v| crate::logs::text(&v));
                let op = take(&["gen_ai.operation.name"]).map(|v| crate::logs::text(&v));
                let oi_kind = take(&["openinference.span.kind"]).map(|v| crate::logs::text(&v).to_ascii_uppercase());
                let mut input = take(&["gen_ai.input.messages", "gen_ai.prompt", "input.value"]).map(json_text);
                let mut output = take(&["gen_ai.output.messages", "gen_ai.completion", "output.value"]).map(json_text);
                input = input.or_else(|| indexed(&mut a, "gen_ai.prompt."));
                output = output.or_else(|| indexed(&mut a, "gen_ai.completion."));
                // older GenAI conventions put the messages in span events
                let mut ev_in = Vec::new();
                for e in s["events"].as_array().into_iter().flatten() {
                    let name = e["name"].as_str().unwrap_or("");
                    let mut ea = kv(&e["attributes"]);
                    if let Some(role) = name.strip_prefix("gen_ai.").and_then(|n| n.strip_suffix(".message")) {
                        let content = ea.remove("content").map(json_text).unwrap_or(Value::Object(ea));
                        ev_in.push(json!({ "role": role, "content": content }));
                    } else if name == "gen_ai.choice" && output.is_none() {
                        output = Some(ea.remove("message").map(json_text).unwrap_or(Value::Object(ea)));
                    } else if name == "gen_ai.content.prompt" && input.is_none() {
                        input = ea.remove("gen_ai.prompt").map(json_text);
                    } else if name == "gen_ai.content.completion" && output.is_none() {
                        output = ea.remove("gen_ai.completion").map(json_text);
                    }
                }
                if input.is_none() && !ev_in.is_empty() {
                    input = Some(Value::Array(ev_in));
                }
                let kind = match (op.as_deref(), oi_kind.as_deref()) {
                    (Some("chat" | "text_completion" | "generate_content" | "embeddings"), _) | (_, Some("LLM" | "EMBEDDING")) => "generation",
                    (Some("execute_tool"), _) | (_, Some("TOOL")) => "tool",
                    (_, Some("RETRIEVER")) => "retriever",
                    (Some("invoke_agent" | "create_agent"), _) | (_, Some("CHAIN" | "AGENT")) => "chain",
                    _ => "span",
                };
                // status code 2 is ERROR
                let error = (s["status"]["code"].as_u64() == Some(2) || s["status"]["code"].as_str() == Some("STATUS_CODE_ERROR"))
                    .then(|| s["status"]["message"].as_str().filter(|m| !m.is_empty()).unwrap_or("error").to_string());
                if let Some(svc) = resource.get("service.name") {
                    a.entry("service").or_insert(svc.clone());
                }
                out.push(SpanIn {
                    id, trace_id, parent_id: span_uuid(s["parentSpanId"].as_str().unwrap_or("")),
                    session_id, user_id, kind: Some(kind.into()), name: s["name"].as_str().unwrap_or("span").into(),
                    model: model.map(|v| crate::logs::text(&v)), input, output,
                    metadata: (!a.is_empty()).then_some(Value::Object(a)), error, start_time,
                    end_time: time(&s["endTimeUnixNano"]).filter(|t| t.timestamp() > 0),
                    input_tokens, cached_input_tokens, output_tokens, cost: None,
                });
            }
        }
    }
    out
}

/// OTLP protobuf traces (ExportTraceServiceRequest), only the fields Klepsydra keeps, turned into the OTLP JSON shape.
mod pb {
    use crate::logs::pb::{kvs, KeyValue, Resource};
    use crate::{bad, ApiError};
    use prost::Message;
    use serde_json::{json, Value};

    #[derive(Clone, PartialEq, Message)]
    pub struct Request { #[prost(message, repeated, tag = "1")] pub resource_spans: Vec<ResourceSpans> }
    #[derive(Clone, PartialEq, Message)]
    pub struct ResourceSpans {
        #[prost(message, optional, tag = "1")] pub resource: Option<Resource>,
        #[prost(message, repeated, tag = "2")] pub scope_spans: Vec<ScopeSpans>,
    }
    #[derive(Clone, PartialEq, Message)]
    pub struct ScopeSpans { #[prost(message, repeated, tag = "2")] pub spans: Vec<Span> }
    #[derive(Clone, PartialEq, Message)]
    pub struct Span {
        #[prost(bytes = "vec", tag = "1")] pub trace_id: Vec<u8>,
        #[prost(bytes = "vec", tag = "2")] pub span_id: Vec<u8>,
        #[prost(bytes = "vec", tag = "4")] pub parent_span_id: Vec<u8>,
        #[prost(string, tag = "5")] pub name: String,
        #[prost(fixed64, tag = "7")] pub start_time_unix_nano: u64,
        #[prost(fixed64, tag = "8")] pub end_time_unix_nano: u64,
        #[prost(message, repeated, tag = "9")] pub attributes: Vec<KeyValue>,
        #[prost(message, repeated, tag = "11")] pub events: Vec<Event>,
        #[prost(message, optional, tag = "15")] pub status: Option<Status>,
    }
    #[derive(Clone, PartialEq, Message)]
    pub struct Event {
        #[prost(string, tag = "2")] pub name: String,
        #[prost(message, repeated, tag = "3")] pub attributes: Vec<KeyValue>,
    }
    #[derive(Clone, PartialEq, Message)]
    pub struct Status {
        #[prost(string, tag = "2")] pub message: String,
        #[prost(int32, tag = "3")] pub code: i32,
    }

    pub fn to_json(body: &[u8]) -> Result<Value, ApiError> {
        let req = Request::decode(body).map_err(|_| bad("not an OTLP traces protobuf (ExportTraceServiceRequest)"))?;
        Ok(json!({ "resourceSpans": req.resource_spans.iter().map(|rs| json!({
            "resource": { "attributes": kvs(rs.resource.as_ref().map_or(&[][..], |r| &r.attributes)) },
            "scopeSpans": rs.scope_spans.iter().map(|ss| json!({ "spans": ss.spans.iter().map(|s| json!({
                "traceId": hex::encode(&s.trace_id), "spanId": hex::encode(&s.span_id), "parentSpanId": hex::encode(&s.parent_span_id),
                "name": s.name, "startTimeUnixNano": s.start_time_unix_nano.to_string(), "endTimeUnixNano": s.end_time_unix_nano.to_string(),
                "attributes": kvs(&s.attributes),
                "events": s.events.iter().map(|e| json!({ "name": e.name, "attributes": kvs(&e.attributes) })).collect::<Vec<_>>(),
                "status": s.status.as_ref().map_or(Value::Null, |st| json!({ "code": st.code, "message": st.message })),
            })).collect::<Vec<_>>() })).collect::<Vec<_>>(),
        })).collect::<Vec<_>>() }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use prost::Message;

    #[test]
    fn maps_genai_spans() {
        let body = br#"{"resourceSpans":[{"resource":{"attributes":[{"key":"service.name","value":{"stringValue":"bot"}}]},
          "scopeSpans":[{"spans":[
            {"traceId":"5b8efff798038103d269b633813fc60c","spanId":"eee19b7ec3c1b174","name":"agent",
             "startTimeUnixNano":"1700000000000000000","endTimeUnixNano":"1700000001000000000",
             "attributes":[{"key":"session.id","value":{"stringValue":"s1"}}]},
            {"traceId":"5b8efff798038103d269b633813fc60c","spanId":"eee19b7ec3c1b175","parentSpanId":"eee19b7ec3c1b174","name":"chat gpt-5",
             "startTimeUnixNano":"1700000000100000000","endTimeUnixNano":"1700000000900000000","status":{"code":2,"message":"boom"},
             "attributes":[{"key":"gen_ai.operation.name","value":{"stringValue":"chat"}},
               {"key":"gen_ai.response.model","value":{"stringValue":"gpt-5-2025"}},
               {"key":"gen_ai.usage.input_tokens","value":{"intValue":"120"}},
               {"key":"gen_ai.usage.cache_read.input_tokens","value":{"intValue":"100"}},
               {"key":"gen_ai.usage.output_tokens","value":{"intValue":"7"}},
               {"key":"gen_ai.prompt.0.role","value":{"stringValue":"user"}},
               {"key":"gen_ai.prompt.0.content","value":{"stringValue":"hi"}},
               {"key":"temperature","value":{"doubleValue":0.2}}]}]}]}]}"#;
        let s = spans(&serde_json::from_slice(body).unwrap());
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].trace_id.to_string(), "5b8efff7-9803-8103-d269-b633813fc60c");
        assert_eq!((s[0].parent_id, s[0].session_id.as_deref(), s[0].kind.as_deref()), (None, Some("s1"), Some("span")));
        assert_eq!(s[1].parent_id, Some(s[0].id));
        assert_eq!((s[1].kind.as_deref(), s[1].model.as_deref(), s[1].error.as_deref()), (Some("generation"), Some("gpt-5-2025"), Some("boom")));
        assert_eq!((s[1].input_tokens, s[1].cached_input_tokens, s[1].output_tokens), (Some(120), Some(100), Some(7)));
        assert_eq!(s[1].input, Some(json!([{ "role": "user", "content": "hi" }])));
        let meta = s[1].metadata.as_ref().unwrap();
        assert_eq!((meta["temperature"].as_f64(), meta["service"].as_str()), (Some(0.2), Some("bot")));
        assert!(meta.get("gen_ai.usage.input_tokens").is_none());
    }

    #[test]
    fn decodes_protobuf() {
        let req = pb::Request { resource_spans: vec![pb::ResourceSpans { resource: None, scope_spans: vec![pb::ScopeSpans { spans: vec![pb::Span {
            trace_id: vec![0x5b; 16], span_id: vec![0x11; 8], name: "root".into(),
            start_time_unix_nano: 1_700_000_000_000_000_000, end_time_unix_nano: 1_700_000_001_000_000_000,
            status: Some(pb::Status { code: 2, message: "bad".into() }), ..Default::default()
        }] }] }] };
        let s = spans(&pb::to_json(&req.encode_to_vec()).unwrap());
        assert_eq!(s[0].id.to_string(), "11111111-1111-1111-0000-000000000000");
        assert_eq!((s[0].parent_id, s[0].error.as_deref()), (None, Some("bad")));
        assert_eq!(s[0].end_time.unwrap().timestamp(), 1_700_000_001);
    }
}
