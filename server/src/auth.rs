//! Who is calling: an SDK (project API key), an automation (admin token) or a person in the UI (session cookie).
//! People sign in by ONE method per deployment (KLEPSYDRA_AUTH_METHOD): password, Azure SSO (OIDC code flow + PKCE) or an
//! emailed one-time code. With password (when SMTP is set) and with otp, people can create their own account by proving
//! they own the email with a code; a new account sees no project until an admin adds it to one. Azure users are added by admins.

use crate::{bad, internal, sha, ApiError, AppState, R};
use argon2::{
    password_hash::{rand_core::OsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
    Argon2,
};
use axum::{
    extract::{FromRequestParts, Path, Query, State},
    http::{header, request::Parts, HeaderMap, StatusCode},
    response::{AppendHeaders, IntoResponse, Redirect, Response},
    Json,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use lettre::{
    message::Mailbox, transport::smtp::authentication::Credentials, AsyncSmtpTransport, AsyncTransport, Message,
    Tokio1Executor,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};
use uuid::Uuid;

const SESSION_COOKIE: &str = "klepsydra_session";
const OIDC_COOKIE: &str = "klepsydra_oidc";
const SESSION_DAYS: i64 = 7;
const MAX_FAILURES: u32 = 10; // password failures per email per FAILURE_WINDOW
const FAILURE_WINDOW: Duration = Duration::from_secs(15 * 60);
/// How long a replica trusts a cached API key before checking it again (a revoke elsewhere takes this long to reach it).
pub const KEY_CACHE: Duration = Duration::from_secs(60);

pub struct AuthConfig {
    pub method: String,
    public_url: String,
    secure_cookie: bool,
    azure: Option<Azure>,
    smtp: Option<Smtp>,
    dummy_hash: String, // verified against when the email is unknown, so timing does not reveal which emails exist
    failures: Mutex<HashMap<String, (u32, Instant)>>,
}

struct Azure {
    authority: String,
    tenant: String,
    client_id: String,
    client_secret: String,
}

struct Smtp {
    transport: AsyncSmtpTransport<Tokio1Executor>,
    from: Mailbox,
}

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}
fn required(k: &str, method: &str) -> String {
    env(k).unwrap_or_else(|| panic!("{k} is required when KLEPSYDRA_AUTH_METHOD is {method}"))
}

impl AuthConfig {
    /// Reads and checks the configuration; a method that is enabled but misconfigured stops the server at startup.
    pub fn from_env() -> Self {
        assert!(env("KLEPSYDRA_AUTH_METHODS").is_none(), "KLEPSYDRA_AUTH_METHODS was renamed to KLEPSYDRA_AUTH_METHOD and takes one method: password, azure or otp");
        let method = env("KLEPSYDRA_AUTH_METHOD").unwrap_or_else(|| "password".into()).to_lowercase();
        assert!(["password", "azure", "otp"].contains(&method.as_str()), "KLEPSYDRA_AUTH_METHOD must be one of password, azure, otp, not {method:?}");
        let public_url = env("KLEPSYDRA_PUBLIC_URL").unwrap_or_else(|| "http://localhost:3000".into()).trim_end_matches('/').to_string();
        let azure = (method == "azure").then(|| {
            let tenant = required("AZURE_TENANT_ID", "azure");
            // A fixed tenant id: with common/organizations any Azure tenant could assert any email address.
            assert!(Uuid::parse_str(&tenant).is_ok(), "AZURE_TENANT_ID must be your tenant's GUID (Directory ID)");
            Azure {
                authority: env("AZURE_AUTHORITY").unwrap_or_else(|| "https://login.microsoftonline.com".into()).trim_end_matches('/').to_string(),
                tenant,
                client_id: required("AZURE_CLIENT_ID", "azure"),
                client_secret: required("AZURE_CLIENT_SECRET", "azure"),
            }
        });
        // otp needs SMTP; password uses it, when set, for self sign-up and password resets; alerts email through it.
        let smtp = (method == "otp" || env("SMTP_HOST").is_some()).then(|| {
            let host = required("SMTP_HOST", &method);
            let builder = match env("SMTP_TLS").as_deref().unwrap_or("starttls") {
                "tls" => AsyncSmtpTransport::<Tokio1Executor>::relay(&host).expect("bad SMTP_HOST"),
                "starttls" => AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&host).expect("bad SMTP_HOST"),
                "none" => AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&host),
                other => panic!("SMTP_TLS must be starttls, tls or none, not {other:?}"),
            };
            let builder = match env("SMTP_PORT") {
                Some(p) => builder.port(p.parse().expect("SMTP_PORT must be a number")),
                None => builder,
            };
            let builder = match env("SMTP_USERNAME") {
                Some(u) => builder.credentials(Credentials::new(u, env("SMTP_PASSWORD").unwrap_or_default())),
                None => builder,
            };
            Smtp { transport: builder.build(), from: required("SMTP_FROM", &method).parse().expect("SMTP_FROM must be an email address") }
        });
        AuthConfig {
            secure_cookie: public_url.starts_with("https://"),
            public_url,
            method,
            azure,
            smtp,
            dummy_hash: hash_password("dummy-password-for-timing"),
            failures: Mutex::default(),
        }
    }

    fn require(&self, method: &str) -> Result<(), ApiError> {
        if self.method == method {
            Ok(())
        } else {
            Err(ApiError(StatusCode::NOT_FOUND, format!("{method} login is not enabled")))
        }
    }

    /// Whether people can create their own account (and, with password, reset it) by an emailed code.
    pub fn signup(&self) -> bool {
        self.smtp.is_some() && self.method != "azure"
    }

    fn cookie(&self, name: &str, value: &str, path: &str, max_age: i64) -> String {
        let secure = if self.secure_cookie { "; Secure" } else { "" };
        format!("{name}={value}; Path={path}; HttpOnly; SameSite=Lax; Max-Age={max_age}{secure}")
    }
}

pub fn hash_password(pw: &str) -> String {
    Argon2::default().hash_password(pw.as_bytes(), &SaltString::generate(&mut OsRng)).expect("argon2").to_string()
}

fn verify_password(pw: &str, hash: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|h| Argon2::default().verify_password(pw.as_bytes(), &h).is_ok())
}

/// 244 random bits (two v4 UUIDs come from the OS CSPRNG).
fn random_token() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

fn bearer(parts: &Parts) -> Option<&str> {
    parts.headers.get(header::AUTHORIZATION)?.to_str().ok()?.strip_prefix("Bearer ")
}

fn read_cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get_all(header::COOKIE).iter().filter_map(|h| h.to_str().ok()).flat_map(|h| h.split(';'))
        .find_map(|c| c.trim().strip_prefix(name)?.strip_prefix('='))
}

// ---------- extractors ----------

/// A signed-in person.
pub struct User {
    pub id: Uuid,
    pub is_admin: bool,
    /// Signed in with a password an admin set: only /auth/me, /auth/change-password and logout work until it is replaced.
    pub must_change_password: bool,
}

impl FromRequestParts<AppState> for User {
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, st: &AppState) -> Result<Self, ApiError> {
        let token = read_cookie(&parts.headers, SESSION_COOKIE).ok_or_else(not_signed_in)?;
        let (id, is_admin, must_change_password): (Uuid, bool, bool) = sqlx::query_as(
            "select u.id, u.is_admin, u.must_change_password from login_sessions s join users u on u.id = s.user_id
             where s.hash = $1 and s.expires_at > now()",
        )
        .bind(sha(token)).fetch_optional(&st.db).await?.ok_or_else(not_signed_in)?;
        Ok(User { id, is_admin, must_change_password })
    }
}

fn not_signed_in() -> ApiError {
    ApiError(StatusCode::UNAUTHORIZED, "not signed in".into())
}

/// A signed-in user who still has to replace an admin-set password gets nothing else.
pub(crate) fn needs_new_password(user: &User) -> Result<(), ApiError> {
    if user.must_change_password {
        return Err(ApiError(StatusCode::FORBIDDEN, "change your password first".into()));
    }
    Ok(())
}

/// The tenant a /v1 request acts on: from a project API key, or from a signed-in user's X-Klepsydra-Project header.
pub struct Project(pub Uuid);

impl FromRequestParts<AppState> for Project {
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, st: &AppState) -> Result<Self, ApiError> {
        if let Some(key) = bearer(parts) {
            let h = sha(key);
            let cached = st.keys.read().unwrap().get(&h).copied();
            if let Some((id, _)) = cached.filter(|(_, at)| at.elapsed() < KEY_CACHE) {
                return Ok(Project(id));
            }
            let id: Option<Uuid> = sqlx::query_scalar("select project_id from api_keys where hash = $1").bind(&h).fetch_optional(&st.db).await?;
            let Some(id) = id else {
                st.keys.write().unwrap().remove(&h);
                return Err(ApiError(StatusCode::UNAUTHORIZED, "invalid API key".into()));
            };
            st.keys.write().unwrap().insert(h, (id, Instant::now()));
            return Ok(Project(id));
        }
        let user = User::from_request_parts(parts, st).await?;
        needs_new_password(&user)?;
        let project: Uuid = parts.headers.get("x-klepsydra-project").and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok())
            .ok_or_else(|| bad("X-Klepsydra-Project header required"))?;
        let allowed: bool = user.is_admin || sqlx::query_scalar("select exists(select 1 from memberships where user_id = $1 and project_id = $2)")
            .bind(user.id).bind(project).fetch_one(&st.db).await?;
        if !allowed {
            return Err(ApiError(StatusCode::FORBIDDEN, "no access to this project".into()));
        }
        Ok(Project(project))
    }
}

/// An admin user (cookie) or an automation holding KLEPSYDRA_ADMIN_TOKEN. `user` is None for the token.
pub struct Admin {
    pub user: Option<Uuid>,
}

impl FromRequestParts<AppState> for Admin {
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, st: &AppState) -> Result<Self, ApiError> {
        if let Some(t) = bearer(parts) {
            // comparing hashes, not raw tokens, so timing reveals nothing about the token
            return match &st.admin_hash {
                Some(want) if &sha(t) == want => Ok(Admin { user: None }),
                _ => Err(ApiError(StatusCode::UNAUTHORIZED, "invalid admin token".into())),
            };
        }
        let user = User::from_request_parts(parts, st).await?;
        needs_new_password(&user)?;
        if !user.is_admin {
            return Err(ApiError(StatusCode::FORBIDDEN, "admins only".into()));
        }
        Ok(Admin { user: Some(user.id) })
    }
}

// ---------- sessions ----------

async fn start_session(st: &AppState, user: Uuid) -> Result<String, ApiError> {
    let token = random_token();
    sqlx::query("delete from login_sessions where expires_at < now()").execute(&st.db).await?;
    sqlx::query("insert into login_sessions (hash, user_id, expires_at) values ($1, $2, now() + make_interval(days => $3))")
        .bind(sha(&token)).bind(user).bind(SESSION_DAYS as i32).execute(&st.db).await?;
    Ok(st.auth.cookie(SESSION_COOKIE, &token, "/", SESSION_DAYS * 86400))
}

async fn signed_in(st: &AppState, user: Uuid) -> Result<Response, ApiError> {
    let cookie = start_session(st, user).await?;
    Ok((AppendHeaders([(header::SET_COOKIE, cookie)]), Json(json!({ "ok": true }))).into_response())
}

pub async fn config(State(st): State<AppState>) -> R {
    Ok(Json(json!({ "method": st.auth.method, "signup": st.auth.signup(), "modules": crate::modules::M.list() })))
}

pub async fn me(user: User, State(st): State<AppState>) -> R {
    let mut v: Value = sqlx::query_scalar(
        r#"select json_build_object('id', u.id, 'email', u.email, 'name', u.name, 'is_admin', u.is_admin,
                  'must_change_password', u.must_change_password,
                  'role', coalesce(u.role, case when u.is_admin then 'admin' else 'member' end),
                  'projects', coalesce((select json_agg(json_build_object('id', p.id, 'name', p.name) order by p.name)
                                        from projects p
                                        where u.is_admin or exists(select 1 from memberships m where m.user_id = u.id and m.project_id = p.id)), '[]'))
           from users u where u.id = $1"#,
    )
    .bind(user.id).fetch_one(&st.db).await?;
    v["modules"] = json!(crate::modules::M.list());
    Ok(Json(v))
}

pub async fn logout(State(st): State<AppState>, headers: HeaderMap) -> Result<Response, ApiError> {
    if let Some(token) = read_cookie(&headers, SESSION_COOKIE) {
        sqlx::query("delete from login_sessions where hash = $1").bind(sha(token)).execute(&st.db).await?;
    }
    Ok((AppendHeaders([(header::SET_COOKIE, st.auth.cookie(SESSION_COOKIE, "", "/", 0))]), Json(json!({ "ok": true }))).into_response())
}

// ---------- password ----------

#[derive(Deserialize)]
pub struct PasswordLogin {
    email: String,
    password: String,
}

pub async fn login_password(State(st): State<AppState>, Json(b): Json<PasswordLogin>) -> Result<Response, ApiError> {
    st.auth.require("password")?;
    let email = b.email.trim().to_lowercase();
    {
        let mut f = st.auth.failures.lock().unwrap();
        if f.len() > 10_000 {
            f.retain(|_, (_, since)| since.elapsed() < FAILURE_WINDOW);
        }
        if f.get(&email).is_some_and(|(n, since)| *n >= MAX_FAILURES && since.elapsed() < FAILURE_WINDOW) {
            return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "too many failed attempts, try again in 15 minutes".into()));
        }
    }
    let row: Option<(Uuid, Option<String>)> = sqlx::query_as("select id, password_hash from users where email = $1")
        .bind(&email).fetch_optional(&st.db).await?;
    let hash = row.as_ref().and_then(|r| r.1.clone());
    let has_hash = hash.is_some();
    let hash = hash.unwrap_or_else(|| st.auth.dummy_hash.clone());
    let ok = tokio::task::spawn_blocking(move || verify_password(&b.password, &hash)).await.map_err(internal)? && has_hash;
    match row {
        Some((id, _)) if ok => {
            st.auth.failures.lock().unwrap().remove(&email);
            signed_in(&st, id).await
        }
        _ => {
            let mut f = st.auth.failures.lock().unwrap();
            let e = f.entry(email).or_insert((0, Instant::now()));
            if e.1.elapsed() >= FAILURE_WINDOW {
                *e = (0, Instant::now());
            }
            e.0 += 1;
            Err(ApiError(StatusCode::UNAUTHORIZED, "wrong email or password".into()))
        }
    }
}

// ---------- emailed codes: otp sign-in, and password sign-up / reset ----------

#[derive(Deserialize)]
pub struct CodeRequest {
    email: String,
}

/// Emails a 6-digit code valid 10 minutes, at most one per minute per address. The code proves the person owns the
/// address, so it is sent to unknown addresses too: that is how new accounts are created.
async fn send_code(st: &AppState, email: &str) -> R {
    let reply = Json(json!({ "ok": true, "message": "A code is on its way. Check your inbox." }));
    if !email.contains('@') {
        return Err(bad("valid email required"));
    }
    let recent: bool = sqlx::query_scalar("select exists(select 1 from otp_codes where email = $1 and created_at > now() - interval '60 seconds')")
        .bind(email).fetch_one(&st.db).await?;
    if recent {
        return Ok(reply);
    }
    let to = email.parse().map_err(|_| bad("invalid email address"))?;
    let code = format!("{:06}", Uuid::new_v4().as_u128() % 1_000_000);
    sqlx::query(
        r#"insert into otp_codes (email, code_hash, attempts, expires_at, created_at) values ($1, $2, 0, now() + interval '10 minutes', now())
           on conflict (email) do update set code_hash = excluded.code_hash, attempts = 0, expires_at = excluded.expires_at, created_at = now()"#,
    )
    .bind(email).bind(sha(&format!("{email}:{code}"))).execute(&st.db).await?;
    let smtp = st.auth.smtp.as_ref().ok_or_else(|| bad("email is not configured"))?;
    let msg = Message::builder()
        .from(smtp.from.clone())
        .to(to)
        .subject("Your Klepsydra code")
        .body(format!("Your Klepsydra code is {code}\n\nIt expires in 10 minutes. If you did not ask for it, ignore this email.\n"))
        .map_err(internal)?;
    smtp.transport.send(msg).await.map_err(internal)?;
    Ok(reply)
}

/// Sends a plain-text email through the configured SMTP server: used by alerts.
pub(crate) async fn send_mail(st: &AppState, to: &str, subject: &str, body: String) -> Result<(), String> {
    let smtp = st.auth.smtp.as_ref().ok_or("email is not configured (SMTP_HOST)")?;
    let msg = Message::builder()
        .from(smtp.from.clone())
        .to(to.parse().map_err(|_| format!("invalid email address {to:?}"))?)
        .subject(subject)
        .body(body)
        .map_err(|e| e.to_string())?;
    smtp.transport.send(msg).await.map(|_| ()).map_err(|e| e.to_string())
}

/// Consumes the emailed code: each guess uses one of 5 attempts, counted before comparing.
async fn check_code(st: &AppState, email: &str, code: &str) -> Result<(), ApiError> {
    let invalid = || ApiError(StatusCode::UNAUTHORIZED, "invalid or expired code".into());
    let stored: String = sqlx::query_scalar(
        "update otp_codes set attempts = attempts + 1 where email = $1 and expires_at > now() and attempts < 5 returning code_hash",
    )
    .bind(email).fetch_optional(&st.db).await?.ok_or_else(invalid)?;
    if stored != sha(&format!("{email}:{}", code.trim())) {
        return Err(invalid());
    }
    sqlx::query("delete from otp_codes where email = $1").bind(email).execute(&st.db).await?;
    Ok(())
}

pub async fn otp_request(State(st): State<AppState>, Json(b): Json<CodeRequest>) -> R {
    st.auth.require("otp")?;
    send_code(&st, &b.email.trim().to_lowercase()).await
}

#[derive(Deserialize)]
pub struct OtpVerify {
    email: String,
    code: String,
}

/// Signs in, creating the account on first use. A new account has no projects until an admin grants one.
pub async fn otp_verify(State(st): State<AppState>, Json(b): Json<OtpVerify>) -> Result<Response, ApiError> {
    st.auth.require("otp")?;
    let email = b.email.trim().to_lowercase();
    check_code(&st, &email, &b.code).await?;
    let id: Uuid = sqlx::query_scalar("insert into users (email) values ($1) on conflict (email) do update set email = excluded.email returning id")
        .bind(&email).fetch_one(&st.db).await?;
    signed_in(&st, id).await
}

pub async fn signup_request(State(st): State<AppState>, Json(b): Json<CodeRequest>) -> R {
    st.auth.require("password")?;
    if !st.auth.signup() {
        return Err(ApiError(StatusCode::NOT_FOUND, "sign-up is off: ask an admin for an account".into()));
    }
    send_code(&st, &b.email.trim().to_lowercase()).await
}

#[derive(Deserialize)]
pub struct Signup {
    email: String,
    code: String,
    password: String,
    name: Option<String>,
}

/// Creates the account, or sets a new password on an existing one (the code proves the email is theirs), then signs in.
pub async fn signup(State(st): State<AppState>, Json(b): Json<Signup>) -> Result<Response, ApiError> {
    st.auth.require("password")?;
    if !st.auth.signup() {
        return Err(ApiError(StatusCode::NOT_FOUND, "sign-up is off: ask an admin for an account".into()));
    }
    let email = b.email.trim().to_lowercase();
    let hash = password_hash(Some(b.password)).await?; // checked before the code is spent
    check_code(&st, &email, &b.code).await?;
    let name = b.name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
    let id: Uuid = sqlx::query_scalar(
        "insert into users (email, name, password_hash) values ($1, $2, $3)
         on conflict (email) do update set password_hash = excluded.password_hash, must_change_password = false,
                                           name = coalesce(users.name, excluded.name) returning id",
    )
    .bind(&email).bind(name).bind(hash).fetch_one(&st.db).await?;
    st.auth.failures.lock().unwrap().remove(&email);
    signed_in(&st, id).await
}

// ---------- Azure SSO (Microsoft Entra ID) ----------

pub async fn azure_login(State(st): State<AppState>) -> Result<Response, ApiError> {
    st.auth.require("azure")?;
    let az = st.auth.azure.as_ref().unwrap();
    let (state, nonce, verifier) = (random_token(), random_token(), random_token());
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let url = reqwest::Url::parse_with_params(
        &format!("{}/{}/oauth2/v2.0/authorize", az.authority, az.tenant),
        &[
            ("client_id", az.client_id.as_str()),
            ("response_type", "code"),
            ("response_mode", "query"),
            ("redirect_uri", &format!("{}/auth/azure/callback", st.auth.public_url)),
            ("scope", "openid profile email"),
            ("state", &state),
            ("nonce", &nonce),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
        ],
    )
    .map_err(internal)?;
    let cookie = st.auth.cookie(OIDC_COOKIE, &format!("{state}.{nonce}.{verifier}"), "/auth/azure", 600);
    Ok((AppendHeaders([(header::SET_COOKIE, cookie)]), Redirect::to(url.as_str())).into_response())
}

#[derive(Deserialize)]
pub struct Callback {
    code: Option<String>,
    state: Option<String>,
    error_description: Option<String>,
}

pub async fn azure_callback(State(st): State<AppState>, headers: HeaderMap, Query(q): Query<Callback>) -> Response {
    let clear = st.auth.cookie(OIDC_COOKIE, "", "/auth/azure", 0);
    match azure_user(&st, &headers, q).await {
        Ok(user) => match start_session(&st, user).await {
            Ok(session) => (AppendHeaders([(header::SET_COOKIE, clear), (header::SET_COOKIE, session)]), Redirect::to("/")).into_response(),
            Err(e) => e.into_response(),
        },
        Err(msg) => {
            let msg: String = reqwest::Url::parse_with_params("x:/", &[("login_error", msg)]).map(|u| u.query().unwrap_or("").into()).unwrap_or_default();
            (AppendHeaders([(header::SET_COOKIE, clear)]), Redirect::to(&format!("/#{msg}"))).into_response()
        }
    }
}

/// Exchanges the code and returns the matching Klepsydra user. The id_token comes straight from the token endpoint
/// over TLS, which OIDC Core 3.1.3.7 accepts in place of checking its signature; its claims are still checked.
async fn azure_user(st: &AppState, headers: &HeaderMap, q: Callback) -> Result<Uuid, String> {
    if let Some(e) = q.error_description {
        return Err(e);
    }
    let az = st.auth.azure.as_ref().ok_or("Azure login is not enabled")?;
    let saved = read_cookie(headers, OIDC_COOKIE).ok_or("The sign-in took too long. Try again.")?;
    let [state, nonce, verifier]: [&str; 3] = saved.split('.').collect::<Vec<_>>().try_into().map_err(|_| "Bad sign-in state. Try again.")?;
    if q.state.as_deref() != Some(state) {
        return Err("Sign-in state mismatch. Try again.".into());
    }
    let redirect = format!("{}/auth/azure/callback", st.auth.public_url);
    let resp: Value = st.http.post(format!("{}/{}/oauth2/v2.0/token", az.authority, az.tenant))
        .form(&[
            ("client_id", az.client_id.as_str()),
            ("client_secret", az.client_secret.as_str()),
            ("grant_type", "authorization_code"),
            ("code", q.code.as_deref().unwrap_or_default()),
            ("redirect_uri", &redirect),
            ("code_verifier", verifier),
        ])
        .send().await.map_err(|e| format!("Cannot reach Microsoft: {e}"))?
        .json().await.map_err(|e| format!("Bad token response: {e}"))?;
    let id_token = resp["id_token"].as_str()
        .ok_or_else(|| resp["error_description"].as_str().unwrap_or("No id_token from Microsoft").to_string())?;
    let payload = id_token.split('.').nth(1).ok_or("Malformed id_token")?;
    let claims: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).map_err(|_| "Malformed id_token")?)
        .map_err(|_| "Malformed id_token")?;
    let now = chrono::Utc::now().timestamp();
    if claims["aud"].as_str() != Some(&az.client_id)
        || claims["tid"].as_str() != Some(&az.tenant)
        || claims["nonce"].as_str() != Some(nonce)
        || claims["exp"].as_i64().is_none_or(|exp| exp < now)
    {
        return Err("The Microsoft token failed validation.".into());
    }
    let email = claims["email"].as_str().or(claims["preferred_username"].as_str()).ok_or("Your Microsoft account has no email address.")?.to_lowercase();
    sqlx::query_scalar("select id from users where email = $1").bind(&email).fetch_optional(&st.db).await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("{email} has no Klepsydra account. Ask an admin to add you."))
}

// ---------- admin: users ----------

pub async fn list_users(_: Admin, State(st): State<AppState>) -> R {
    let v = sqlx::query_scalar(
        r#"select coalesce(json_agg(json_build_object('id', u.id, 'email', u.email, 'name', u.name, 'is_admin', u.is_admin,
                  'has_password', u.password_hash is not null, 'role', u.role,
                  'projects', coalesce((select json_agg(m.project_id) from memberships m where m.user_id = u.id), '[]'))
                  order by u.email), '[]')
           from users u"#,
    )
    .fetch_one(&st.db).await?;
    Ok(Json(v))
}

#[derive(Deserialize)]
pub struct UserChange {
    email: Option<String>,
    name: Option<String>,
    password: Option<String>,
    is_admin: Option<bool>,
    project_ids: Option<Vec<Uuid>>,
    /// a custom role for dashboards; "" clears it (the user then counts as admin or member)
    role: Option<String>,
}

async fn password_hash(pw: Option<String>) -> Result<Option<String>, ApiError> {
    match pw {
        Some(p) if p.chars().count() < 8 => Err(bad("password must be at least 8 characters")),
        Some(p) => Ok(Some(tokio::task::spawn_blocking(move || hash_password(&p)).await.map_err(internal)?)),
        None => Ok(None),
    }
}

pub async fn create_user(_: Admin, State(st): State<AppState>, Json(b): Json<UserChange>) -> R {
    let email = b.email.as_deref().map(|e| e.trim().to_lowercase()).filter(|e| e.contains('@')).ok_or_else(|| bad("valid email required"))?;
    let hash = password_hash(b.password).await?;
    let mut tx = st.db.begin().await?;
    let id: Uuid = sqlx::query_scalar(
        "insert into users (email, name, password_hash, is_admin, must_change_password, role) values ($1, $2, $3, $4, $3 is not null, nullif($5, '')) returning id",
    )
    .bind(&email).bind(&b.name).bind(&hash).bind(b.is_admin.unwrap_or(false)).bind(&b.role).fetch_one(&mut *tx).await?;
    sqlx::query("insert into memberships (user_id, project_id) select $1, unnest($2::uuid[])")
        .bind(id).bind(b.project_ids.unwrap_or_default()).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(json!({ "id": id, "email": email })))
}

pub async fn update_user(admin: Admin, State(st): State<AppState>, Path(id): Path<Uuid>, Json(b): Json<UserChange>) -> R {
    if admin.user == Some(id) && b.is_admin == Some(false) {
        return Err(bad("you cannot remove your own admin rights"));
    }
    let hash = password_hash(b.password).await?;
    let mut tx = st.db.begin().await?;
    let n = sqlx::query(
        "update users set name = coalesce($2, name), password_hash = coalesce($3, password_hash), is_admin = coalesce($4, is_admin),
                          must_change_password = case when $3::text is null then must_change_password else $5 end,
                          role = case when $6::text is null then role else nullif($6, '') end
         where id = $1",
    )
    // an admin resetting someone else's password hands out a temporary one; their own is final
    .bind(id).bind(&b.name).bind(&hash).bind(b.is_admin).bind(admin.user != Some(id)).bind(&b.role).execute(&mut *tx).await?.rows_affected();
    if n == 0 {
        return Err(ApiError(StatusCode::NOT_FOUND, "user not found".into()));
    }
    if let Some(projects) = b.project_ids {
        sqlx::query("delete from memberships where user_id = $1").bind(id).execute(&mut *tx).await?;
        sqlx::query("insert into memberships (user_id, project_id) select $1, unnest($2::uuid[])").bind(id).bind(projects).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct NewPassword {
    password: String,
}

/// Replaces the admin-set password of the signed-in user. Only while a change is pending: without the current
/// password, an open session must not be enough to change it at any other time.
pub async fn change_password(user: User, State(st): State<AppState>, Json(b): Json<NewPassword>) -> R {
    if !user.must_change_password {
        return Err(bad("no password change is pending"));
    }
    let old: Option<String> = sqlx::query_scalar("select password_hash from users where id = $1").bind(user.id).fetch_one(&st.db).await?;
    let pw = b.password.clone();
    if let Some(old) = old {
        if tokio::task::spawn_blocking(move || verify_password(&pw, &old)).await.map_err(internal)? {
            return Err(bad("choose a password different from the one the admin gave you"));
        }
    }
    let hash = password_hash(Some(b.password)).await?;
    sqlx::query("update users set password_hash = $2, must_change_password = false where id = $1")
        .bind(user.id).bind(hash).execute(&st.db).await?;
    Ok(Json(json!({ "ok": true })))
}

pub async fn delete_user(admin: Admin, State(st): State<AppState>, Path(id): Path<Uuid>) -> R {
    if admin.user == Some(id) {
        return Err(bad("you cannot delete yourself"));
    }
    sqlx::query("delete from users where id = $1").bind(id).execute(&st.db).await?;
    Ok(Json(json!({ "ok": true })))
}

/// Creates KLEPSYDRA_ADMIN_EMAIL as an admin on the deployment's first start only, so a fresh install has someone who
/// can sign in. Later starts and upgrades leave users alone: an admin account that was deleted or demoted stays so.
pub async fn bootstrap_admin(db: &sqlx::PgPool) {
    let Some(email) = env("KLEPSYDRA_ADMIN_EMAIL").map(|e| e.to_lowercase()) else { return };
    let hash = env("KLEPSYDRA_ADMIN_PASSWORD").map(|p| hash_password(&p));
    let mut tx = db.begin().await.expect("cannot create the admin user");
    // The marker and the user commit together; with several replicas starting at once, one of them wins.
    let first = sqlx::query("insert into server_state (key) values ('admin_bootstrapped') on conflict do nothing")
        .execute(&mut *tx).await.expect("cannot create the admin user").rows_affected() == 1;
    if first {
        sqlx::query("insert into users (email, password_hash, is_admin) values ($1, $2, true) on conflict (email) do update set is_admin = true")
            .bind(&email).bind(hash).execute(&mut *tx).await.expect("cannot create the admin user");
        eprintln!("first start: created the admin {email}");
    }
    tx.commit().await.expect("cannot create the admin user");
}
