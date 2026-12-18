//! The models behind server-side experiments, the playground and the LLM judge. Every provider whose settings are
//! present is on, so one server can compare models across providers:
//!   openai     any OpenAI-compatible API: OpenAI, xAI Grok, Gemini, Mistral, Groq, DeepSeek, OpenRouter, Together,
//!              Ollama, vLLM, LiteLLM, Azure AI Foundry's /openai/v1, Bedrock's OpenAI endpoint (LLM_BASE_URL, LLM_API_KEY)
//!   azure      Azure OpenAI deployments (AZURE_OPENAI_ENDPOINT, AZURE_OPENAI_API_KEY, OPENAI_API_VERSION)
//!   anthropic  the Anthropic Messages API, also Claude on Azure AI Foundry (ANTHROPIC_API_KEY, ANTHROPIC_BASE_URL)
//!   bedrock    Amazon Bedrock Converse, any Bedrock model (AWS_REGION plus AWS keys or AWS_BEARER_TOKEN_BEDROCK,
//!              BEDROCK_BASE_URL for a VPC endpoint)
//! A model written `provider:model` (e.g. `bedrock:meta.llama3-3-70b-instruct-v1:0`) goes to that provider; a bare
//! model name goes to LLM_PROVIDER, or to the first one on in the order azure, openai, anthropic, bedrock.

use crate::AppState;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::time::Duration;

const LLM_TIMEOUT: Duration = Duration::from_secs(180);
const ANTHROPIC_VERSION: &str = "2026-10-21";

struct AwsKeys {
    id: String,
    secret: String,
    token: Option<String>,
}

enum Provider {
    OpenAi,
    Azure { api_version: String },
    Anthropic,
    /// `aws` is None when `key` holds a Bedrock API key, sent as a bearer token.
    Bedrock { region: String, aws: Option<AwsKeys> },
}

struct Endpoint {
    provider: Provider,
    base: String,
    key: Option<String>,
}

impl Endpoint {
    fn name(&self) -> &'static str {
        match self.provider {
            Provider::OpenAi => "openai",
            Provider::Azure { .. } => "azure",
            Provider::Anthropic => "anthropic",
            Provider::Bedrock { .. } => "bedrock",
        }
    }
}

pub struct Llm {
    /// In default order; the first is the default unless LLM_PROVIDER names another.
    endpoints: Vec<Endpoint>,
    max_tokens: Option<u32>,
    pub default_model: Option<String>,
}

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

fn need(k: &str, provider: &str) -> String {
    env(k).unwrap_or_else(|| panic!("{k} is required for the {provider} model provider"))
}

fn url(k: &str, default: &str) -> String {
    env(k).unwrap_or_else(|| default.into()).trim_end_matches('/').to_string()
}

impl Llm {
    /// None turns UI runs, the playground and the judge off.
    pub fn from_env() -> Option<Self> {
        let chosen = env("LLM_PROVIDER").map(|p| p.to_lowercase());
        let wants = |name: &str, present: bool| present || chosen.as_deref() == Some(name);
        let mut endpoints = Vec::new();
        if wants("azure", env("AZURE_OPENAI_ENDPOINT").is_some()) {
            endpoints.push(Endpoint {
                provider: Provider::Azure { api_version: env("OPENAI_API_VERSION").unwrap_or_else(|| "2024-10-21".into()) },
                base: need("AZURE_OPENAI_ENDPOINT", "azure").trim_end_matches('/').to_string(),
                key: Some(need("AZURE_OPENAI_API_KEY", "azure")),
            });
        }
        if wants("openai", env("LLM_BASE_URL").is_some()) {
            // the key is optional: local servers such as Ollama take none
            endpoints.push(Endpoint { provider: Provider::OpenAi, base: url("LLM_BASE_URL", "https://api.openai.com/v1"), key: env("LLM_API_KEY") });
        }
        if wants("anthropic", env("ANTHROPIC_API_KEY").is_some()) {
            endpoints.push(Endpoint {
                provider: Provider::Anthropic,
                base: url("ANTHROPIC_BASE_URL", "https://api.anthropic.com"),
                key: Some(need("ANTHROPIC_API_KEY", "anthropic")),
            });
        }
        let aws_present = env("AWS_BEARER_TOKEN_BEDROCK").is_some() || env("AWS_ACCESS_KEY_ID").is_some();
        if wants("bedrock", aws_present && (env("AWS_REGION").is_some() || env("AWS_DEFAULT_REGION").is_some())) {
            let region = env("AWS_REGION").or_else(|| env("AWS_DEFAULT_REGION")).unwrap_or_else(|| need("AWS_REGION", "bedrock"));
            let key = env("AWS_BEARER_TOKEN_BEDROCK");
            // shortcut: static keys from the environment only (no profiles, no instance or task roles); use a Bedrock
            // API key, or add a credentials refresher, when keys rotate.
            let aws = key.is_none().then(|| AwsKeys {
                id: need("AWS_ACCESS_KEY_ID", "bedrock"),
                secret: need("AWS_SECRET_ACCESS_KEY", "bedrock"),
                token: env("AWS_SESSION_TOKEN"),
            });
            let base = url("BEDROCK_BASE_URL", &format!("https://bedrock-runtime.{region}.amazonaws.com"));
            endpoints.push(Endpoint { provider: Provider::Bedrock { region, aws }, base, key });
        }
        if let Some(c) = &chosen {
            let i = endpoints.iter().position(|e| e.name() == c)
                .unwrap_or_else(|| panic!("LLM_PROVIDER={c} is unknown: use openai, azure, anthropic or bedrock"));
            let first = endpoints.remove(i);
            endpoints.insert(0, first);
        }
        if endpoints.is_empty() {
            return None;
        }
        let max_tokens = env("LLM_MAX_TOKENS").map(|v| v.parse().expect("LLM_MAX_TOKENS must be a number"));
        Some(Llm { endpoints, max_tokens, default_model: env("LLM_DEFAULT_MODEL") })
    }

    /// The default provider's name.
    pub fn name(&self) -> &'static str {
        self.endpoints[0].name()
    }

    /// Every provider that is on, the default first.
    pub fn names(&self) -> Vec<&'static str> {
        self.endpoints.iter().map(Endpoint::name).collect()
    }

    /// The endpoint for a model and the model name it knows: `provider:model` picks a provider that is on.
    fn route<'a>(&self, model: &'a str) -> (&Endpoint, &'a str) {
        if let Some((p, m)) = model.split_once(':') {
            if let Some(e) = self.endpoints.iter().find(|e| e.name() == p) {
                return (e, m);
            }
        }
        (&self.endpoints[0], model)
    }
}

pub struct Reply {
    pub text: String,
    pub model: String,
    /// All input tokens, cached ones included, as the cost formula expects.
    pub input_tokens: Option<u32>,
    pub cached_input_tokens: Option<u32>,
    pub output_tokens: Option<u32>,
}

/// System texts apart, and the other turns with consecutive same-role turns merged: Anthropic and Bedrock take the
/// system prompt as a separate field, and Bedrock wants the roles to alternate.
fn split(messages: &Value) -> (String, Vec<(&'static str, String)>) {
    let mut system = Vec::new();
    let mut turns: Vec<(&'static str, String)> = Vec::new();
    for m in messages.as_array().into_iter().flatten() {
        let text = m["content"].as_str().map(str::to_string).unwrap_or_else(|| m["content"].to_string());
        let role = match m["role"].as_str() {
            Some("system" | "developer") => {
                system.push(text);
                continue;
            }
            Some("assistant") => "assistant",
            _ => "user",
        };
        match turns.last_mut() {
            Some((r, t)) if *r == role => {
                t.push_str("\n\n");
                t.push_str(&text);
            }
            _ => turns.push((role, text)),
        }
    }
    (system.join("\n\n"), turns)
}

fn n(v: &Value) -> Option<u32> {
    v.as_u64().map(|n| n as u32)
}

/// One chat call. `model` is the model name: the deployment name on Azure, a model or inference profile id on Bedrock.
pub async fn chat(st: &AppState, llm: &Llm, model: &str, messages: &Value) -> Result<Reply, String> {
    let (e, model) = llm.route(model);
    let req = match &e.provider {
        Provider::OpenAi => {
            let r = st.http.post(format!("{}/chat/completions", e.base)).json(&json!({ "model": model, "messages": messages }));
            match &e.key {
                Some(k) => r.bearer_auth(k),
                None => r,
            }
        }
        Provider::Azure { api_version } => st.http
            .post(format!("{}/openai/deployments/{model}/chat/completions?api-version={api_version}", e.base))
            .header("api-key", e.key.as_deref().unwrap_or_default())
            .json(&json!({ "messages": messages })),
        Provider::Anthropic => {
            let (system, turns) = split(messages);
            let mut body = json!({
                "model": model,
                "max_tokens": llm.max_tokens.unwrap_or(16000),
                "messages": turns.iter().map(|(r, t)| json!({ "role": r, "content": t })).collect::<Vec<_>>(),
            });
            if !system.is_empty() {
                body["system"] = json!(system);
            }
            st.http.post(format!("{}/v1/messages", e.base))
                .header("x-api-key", e.key.as_deref().unwrap_or_default())
                .header("anthropic-version", ANTHROPIC_VERSION)
                .json(&body)
        }
        Provider::Bedrock { region, aws } => {
            let (system, turns) = split(messages);
            let mut body = json!({
                "messages": turns.iter().map(|(r, t)| json!({ "role": r, "content": [{ "text": t }] })).collect::<Vec<_>>(),
            });
            if !system.is_empty() {
                body["system"] = json!([{ "text": system }]);
            }
            if let Some(m) = llm.max_tokens {
                body["inferenceConfig"] = json!({ "maxTokens": m }); // unset: the model's own default
            }
            let url = reqwest::Url::parse(&format!("{}/model/{}/converse", e.base, enc(model))).map_err(|e| e.to_string())?;
            let body = serde_json::to_vec(&body).map_err(|e| e.to_string())?;
            let mut r = st.http.post(url.clone()).header("content-type", "application/json");
            match aws {
                Some(k) => {
                    let host = url.host_str().unwrap_or_default().to_string() + &url.port().map(|p| format!(":{p}")).unwrap_or_default();
                    for (h, v) in sigv4(k, region, &host, url.path(), &body, Utc::now()) {
                        r = r.header(h, v);
                    }
                }
                None => r = r.bearer_auth(e.key.as_deref().unwrap_or_default()),
            }
            r.body(body)
        }
    };
    let resp = req.timeout(LLM_TIMEOUT).send().await.map_err(|e| format!("model call failed: {e}"))?;
    let status = resp.status();
    let body: Value = resp.json().await.map_err(|e| format!("model returned no JSON ({status}): {e}"))?;
    if !status.is_success() {
        let msg = body["error"]["message"].as_str().or(body["message"].as_str()).or(body["Message"].as_str())
            .or(body["error"].as_str()).map(str::to_string).unwrap_or_else(|| body.to_string());
        return Err(format!("model error {status}: {msg}"));
    }
    parse(&e.provider, model, &body)
}

fn parse(provider: &Provider, model: &str, body: &Value) -> Result<Reply, String> {
    let texts = |blocks: &Value| -> String {
        blocks.as_array().into_iter().flatten().filter_map(|b| b["text"].as_str()).collect()
    };
    match provider {
        Provider::OpenAi | Provider::Azure { .. } => Ok(Reply {
            text: body["choices"][0]["message"]["content"].as_str().ok_or("model reply has no content")?.to_string(),
            model: body["model"].as_str().unwrap_or(model).to_string(),
            input_tokens: n(&body["usage"]["prompt_tokens"]),
            cached_input_tokens: n(&body["usage"]["prompt_tokens_details"]["cached_tokens"]),
            output_tokens: n(&body["usage"]["completion_tokens"]),
        }),
        Provider::Anthropic => {
            if body["stop_reason"] == "refusal" {
                return Err(format!("model refused: {}", body["stop_details"]["explanation"].as_str().unwrap_or("no reason given")));
            }
            let u = &body["usage"];
            let cached = n(&u["cache_read_input_tokens"]);
            Ok(Reply {
                text: texts(&body["content"]), // text blocks only: thinking blocks are skipped
                model: body["model"].as_str().unwrap_or(model).to_string(),
                // Anthropic counts cache reads and writes apart from input_tokens
                input_tokens: n(&u["input_tokens"]).map(|i| i + cached.unwrap_or(0) + n(&u["cache_creation_input_tokens"]).unwrap_or(0)),
                cached_input_tokens: cached,
                output_tokens: n(&u["output_tokens"]),
            })
        }
        Provider::Bedrock { .. } => {
            let u = &body["usage"];
            let cached = n(&u["cacheReadInputTokens"]);
            Ok(Reply {
                text: texts(&body["output"]["message"]["content"]),
                model: model.to_string(),
                input_tokens: n(&u["inputTokens"]).map(|i| i + cached.unwrap_or(0) + n(&u["cacheWriteInputTokens"]).unwrap_or(0)),
                cached_input_tokens: cached,
                output_tokens: n(&u["outputTokens"]),
            })
        }
    }
}

/// AWS URI encoding: everything but A-Z a-z 0-9 - _ . ~ as %XX.
fn enc(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn hmac(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let inner = Sha256::new().chain_update(k.map(|b| b ^ 0x36)).chain_update(data).finalize();
    Sha256::new().chain_update(k.map(|b| b ^ 0x5c)).chain_update(inner).finalize().into()
}

fn signing_key(secret: &str, date: &str, region: &str, service: &str) -> [u8; 32] {
    let k = hmac(format!("AWS4{secret}").as_bytes(), date.as_bytes());
    let k = hmac(&k, region.as_bytes());
    let k = hmac(&k, service.as_bytes());
    hmac(&k, b"aws4_request")
}

/// AWS Signature Version 4 headers for a JSON POST to Bedrock. `path` is the request path as sent (already encoded);
/// AWS signs each segment encoded once more.
fn sigv4(k: &AwsKeys, region: &str, host: &str, path: &str, body: &[u8], now: DateTime<Utc>) -> Vec<(&'static str, String)> {
    let stamp = now.format("%Y%m%dT%H%M%SZ").to_string();
    let date = &stamp[..8];
    let mut headers = vec![("content-type", "application/json".to_string()), ("host", host.to_string()), ("x-amz-date", stamp.clone())];
    if let Some(t) = &k.token {
        headers.push(("x-amz-security-token", t.clone()));
    }
    let signed = headers.iter().map(|h| h.0).collect::<Vec<_>>().join(";");
    let canonical = format!(
        "POST\n{}\n\n{}\n{signed}\n{}",
        path.split('/').map(enc).collect::<Vec<_>>().join("/"),
        headers.iter().map(|(h, v)| format!("{h}:{v}\n")).collect::<String>(),
        hex::encode(Sha256::digest(body)),
    );
    let scope = format!("{date}/{region}/bedrock/aws4_request");
    let to_sign = format!("AWS4-HMAC-SHA256\n{stamp}\n{scope}\n{}", hex::encode(Sha256::digest(canonical.as_bytes())));
    let sig = hex::encode(hmac(&signing_key(&k.secret, date, region, "bedrock"), to_sign.as_bytes()));
    headers.push(("authorization", format!("AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed}, Signature={sig}", k.id)));
    headers.retain(|h| h.0 != "host" && h.0 != "content-type"); // reqwest sets host; the caller sets content-type
    headers
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_and_signing_key_match_published_vectors() {
        // RFC 4231 test case 2
        assert_eq!(hex::encode(hmac(b"Jefe", b"what do ya want for nothing?")),
                   "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
        // AWS docs, "deriving the signing key"
        assert_eq!(hex::encode(signing_key("wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY", "20120215", "us-east-1", "iam")),
                   "f4780e2d9f65fa895f9c67b32ce1baf0b0d8a43505a000a1a9e090d414db404d");
        assert_eq!(enc("anthropic.claude-v2:1"), "anthropic.claude-v2%3A1");
        // the same request signed by botocore 1.40 (SigV4Auth, service bedrock)
        let k = AwsKeys { id: "AKID".into(), secret: "SECRET".into(), token: Some("TOK".into()) };
        let now = DateTime::parse_from_rfc3339("2026-12-18T07:55:36Z").unwrap().with_timezone(&Utc);
        let h = sigv4(&k, "us-east-1", "bedrock-runtime.us-east-1.amazonaws.com", "/model/anthropic.claude-v2%3A1/converse",
                      br#"{"messages":[]}"#, now);
        assert_eq!(h.iter().find(|x| x.0 == "authorization").unwrap().1,
            "AWS4-HMAC-SHA256 Credential=AKID/20261218/us-east-1/bedrock/aws4_request, \
             SignedHeaders=content-type;host;x-amz-date;x-amz-security-token, \
             Signature=39ad2ac0282071b090010ff45f9bfb33048189050f5c747ac4fb04e97d5ca940");
    }

    #[test]
    fn routes_by_provider_prefix() {
        let ep = |provider| Endpoint { provider, base: String::new(), key: None };
        let llm = Llm { endpoints: vec![ep(Provider::OpenAi), ep(Provider::Bedrock { region: "r".into(), aws: None })], max_tokens: None, default_model: None };
        let (e, m) = llm.route("bedrock:meta.llama3-3-70b-instruct-v1:0");
        assert_eq!((e.name(), m), ("bedrock", "meta.llama3-3-70b-instruct-v1:0"));
        let (e, m) = llm.route("llama3:8b"); // not a provider: the whole name goes to the default
        assert_eq!((e.name(), m), ("openai", "llama3:8b"));
        let (e, m) = llm.route("anthropic:claude"); // anthropic is off: the default gets it as written
        assert_eq!((e.name(), m), ("openai", "anthropic:claude"));
        assert_eq!(llm.names(), ["openai", "bedrock"]);
    }

    #[test]
    fn splits_system_and_merges_turns() {
        let (s, t) = split(&json!([{ "role": "system", "content": "Be brief." }, { "role": "user", "content": "a" },
                                    { "role": "user", "content": "b" }, { "role": "assistant", "content": "c" }]));
        assert_eq!(s, "Be brief.");
        assert_eq!(t, vec![("user", "a\n\nb".to_string()), ("assistant", "c".to_string())]);
    }

    #[test]
    fn parses_each_provider() {
        let a = parse(&Provider::Anthropic, "m", &json!({ "model": "claude", "content": [{ "type": "thinking", "thinking": "" }, { "type": "text", "text": "hi" }],
            "usage": { "input_tokens": 10, "cache_read_input_tokens": 5, "cache_creation_input_tokens": 2, "output_tokens": 3 } })).unwrap();
        assert_eq!((a.text.as_str(), a.input_tokens, a.cached_input_tokens, a.output_tokens), ("hi", Some(17), Some(5), Some(3)));
        assert!(parse(&Provider::Anthropic, "m", &json!({ "stop_reason": "refusal", "content": [] })).is_err());
        let b = parse(&Provider::Bedrock { region: "r".into(), aws: None }, "m",
            &json!({ "output": { "message": { "content": [{ "text": "ok" }] } }, "usage": { "inputTokens": 4, "outputTokens": 1 } })).unwrap();
        assert_eq!((b.text.as_str(), b.input_tokens, b.output_tokens), ("ok", Some(4), Some(1)));
    }
}
