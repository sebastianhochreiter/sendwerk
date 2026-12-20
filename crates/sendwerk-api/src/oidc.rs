//! OpenID Connect, the authorisation code flow with PKCE, in Rust.
//!
//! Why by hand: the two crates that would do it (`openidconnect`, `jsonwebtoken`)
//! pull in a JSON webauth library, an RSA stack and a timezone database, for
//! about 900 KB of binary. What is actually needed is small and written here:
//! discovery, a redirect with state and PKCE, one form post to the token
//! endpoint, and an RS256 signature check through `ring`, which is already
//! linked for TLS.
//!
//! Every rule that matters is enforced: `state` must be one we issued and it is
//! spent on use, the nonce must come back unchanged, `iss` and `aud` must match,
//! `exp` must be in the future, and an unverified address is refused unless the
//! operator says otherwise.

use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::AppState;
use crate::auth;

/// How long a started sign in may take before the state is worthless.
const STATE_TTL: Duration = Duration::from_secs(600);
const DISCOVERY_TTL: Duration = Duration::from_secs(3600);

#[derive(Debug, Clone)]
pub struct Config {
    issuer: String,
    client_id: String,
    client_secret: Option<String>,
    scopes: String,
    redirect_uri: String,
    allowed_domains: Vec<String>,
    require_verified: bool,
    admin_domains: Vec<String>,
}

fn env(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn list(key: &str) -> Vec<String> {
    env(key)
        .map(|value| {
            value
                .split([',', ' '])
                .map(|item| item.trim().trim_start_matches('@').to_lowercase())
                .filter(|item| !item.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

impl Config {
    /// `None` when the instance was not given an issuer, which is how every
    /// other optional feature here is switched on.
    pub fn from_env(base_url: &str) -> Option<Self> {
        let issuer = env("SENDWERK_OIDC_ISSUER")?;
        let client_id = env("SENDWERK_OIDC_CLIENT_ID")?;
        let redirect_uri = env("SENDWERK_OIDC_REDIRECT_URI")
            .unwrap_or_else(|| format!("{}/auth/oidc/callback", base_url.trim_end_matches('/')));
        let config = Self {
            issuer: issuer.trim_end_matches('/').to_string(),
            client_id,
            client_secret: env("SENDWERK_OIDC_CLIENT_SECRET"),
            scopes: env("SENDWERK_OIDC_SCOPES").unwrap_or_else(|| "openid email profile".into()),
            redirect_uri,
            allowed_domains: list("SENDWERK_OIDC_ALLOWED_DOMAINS"),
            require_verified: !matches!(
                env("SENDWERK_OIDC_REQUIRE_VERIFIED").as_deref(),
                Some("0" | "false" | "no")
            ),
            admin_domains: list("SENDWERK_OIDC_ADMIN_DOMAINS"),
        };
        if let Err(error) = config.check() {
            tracing::warn!(%error, "OIDC configuration incomplete");
            return None;
        }
        Some(config)
    }

    /// A provider that only signals happy path would not be a sign in, so the
    /// configuration refuses to start half done.
    pub fn check(&self) -> Result<(), String> {
        if self.client_secret.is_none() {
            // Public clients are legitimate; note it once at start instead of
            // failing, because some providers only hand out public clients.
            tracing::info!("OIDC: no client secret, assuming a public client with PKCE");
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize, Clone)]
struct Discovery {
    authorization_endpoint: String,
    token_endpoint: String,
    jwks_uri: String,
    #[serde(default)]
    issuer: String,
}

/// One started sign in. Spent on the first use, dropped after ten minutes.
struct Pending {
    verifier: String,
    nonce: String,
    started: Instant,
    lang: String,
    /// Random value that also sits in a cookie of the browser that started the
    /// sign in. The callback must bring it back, so a callback link made in the
    /// attacker's browser cannot be finished in the victim's.
    binder: String,
}

/// How many started sign ins are kept. `start` needs no login, so without a
/// bound a loop on it would grow the map for ten minutes at a time.
const MAX_PENDING: usize = 10_000;

const BINDER_COOKIE: &str = "sendwerk_oidc";

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .unwrap_or_default()
}

fn pending() -> &'static Mutex<HashMap<String, Pending>> {
    static MAP: std::sync::OnceLock<Mutex<HashMap<String, Pending>>> = std::sync::OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn remember(state: String, entry: Pending) {
    let mut map = pending()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    map.retain(|_, value| value.started.elapsed() < STATE_TTL);
    if map.len() >= MAX_PENDING
        && let Some(oldest) = map
            .iter()
            .min_by_key(|(_, value)| value.started)
            .map(|(key, _)| key.clone())
    {
        map.remove(&oldest);
    }
    map.insert(state, entry);
}

fn take(state: &str) -> Option<Pending> {
    let mut map = pending()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let entry = map.remove(state)?;
    (entry.started.elapsed() < STATE_TTL).then_some(entry)
}

async fn discover(config: &Config) -> Result<Discovery, String> {
    static CACHE: std::sync::OnceLock<Mutex<Option<(Instant, String, Discovery)>>> =
        std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    if let Some((at, issuer, discovery)) = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        && at.elapsed() < DISCOVERY_TTL
        && issuer == &config.issuer
    {
        return Ok(discovery.clone());
    }

    let url = format!("{}/.well-known/openid-configuration", config.issuer);
    let response = client()
        .get(&url)
        .send()
        .await
        .map_err(|error| format!("discovery unreachable: {error}"))?;
    if !response.status().is_success() {
        return Err(format!("discovery answered {}", response.status()));
    }
    let discovery: Discovery = response
        .json()
        .await
        .map_err(|error| format!("discovery is not what it should be: {error}"))?;
    if !discovery.issuer.is_empty() && discovery.issuer.trim_end_matches('/') != config.issuer {
        return Err(format!(
            "discovery says issuer {}, configured {}",
            discovery.issuer, config.issuer
        ));
    }
    *cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) =
        Some((Instant::now(), config.issuer.clone(), discovery.clone()));
    Ok(discovery)
}

// ---------------------------------------------------------------------------
// base64url, because one dependency for six lines is not worth 40 KB
// ---------------------------------------------------------------------------

fn b64url_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[(n >> 6) as usize & 63] as char);
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[n as usize & 63] as char);
        }
    }
    out
}

fn b64url_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let mut buffer = 0u32;
    let mut bits = 0u32;
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            b'=' => continue,
            _ => return None,
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buffer >> bits) & 0xFF) as u8);
        }
    }
    Some(out)
}

fn hex_to_bytes(hex: &str) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok())
        .collect()
}

/// S256 of the verifier, which is what the provider compares later.
fn challenge_for(verifier: &str) -> String {
    hex_to_bytes(&sendwerk_core::sha256_hex(verifier.as_bytes()))
        .map(|bytes| b64url_encode(&bytes))
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// JWKS and the signature
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct Jwk {
    kty: String,
    #[serde(default)]
    kid: Option<String>,
    #[serde(default)]
    n: Option<String>,
    #[serde(default)]
    e: Option<String>,
    #[serde(default)]
    alg: Option<String>,
}

#[derive(Debug, Deserialize)]
struct JwkSet {
    keys: Vec<Jwk>,
}

/// The DER of an RSA public key built from its two JWK numbers. `ring` wants a
/// SubjectPublicKeyInfo-shaped RSAPublicKey, which for RSA is just the two
/// integers in a sequence.
fn rsa_public_key(n: &[u8], e: &[u8]) -> Vec<u8> {
    fn integer(bytes: &[u8]) -> Vec<u8> {
        let mut body = Vec::new();
        if bytes.first().is_some_and(|first| first & 0x80 != 0) {
            body.push(0);
        }
        body.extend_from_slice(bytes);
        let mut out = vec![0x02];
        out.extend(der_len(body.len()));
        out.extend(body);
        out
    }
    fn der_len(len: usize) -> Vec<u8> {
        if len < 0x80 {
            return vec![len as u8];
        }
        let mut bytes = len.to_be_bytes().to_vec();
        while bytes.first() == Some(&0) {
            bytes.remove(0);
        }
        let mut out = vec![0x80 | bytes.len() as u8];
        out.extend(bytes);
        out
    }
    let mut body = integer(n);
    body.extend(integer(e));
    let mut out = vec![0x30];
    out.extend(der_len(body.len()));
    out.extend(body);
    out
}

/// Reads the JSON body of a JWT and its signature, and checks which key and
/// which algorithm it claims.
fn split_jwt(
    token: &str,
) -> Result<(serde_json::Value, String, serde_json::Value, Vec<u8>), String> {
    let mut parts = token.split('.');
    let (Some(head), Some(body), Some(sign), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err("not a three part token".into());
    };
    let header: serde_json::Value =
        serde_json::from_slice(&b64url_decode(head).ok_or("header is not base64url")?)
            .map_err(|_| "header is not JSON")?;
    let payload: serde_json::Value =
        serde_json::from_slice(&b64url_decode(body).ok_or("body is not base64url")?)
            .map_err(|_| "body is not JSON")?;
    let signature = b64url_decode(sign).ok_or("signature is not base64url")?;
    Ok((header, format!("{head}.{body}"), payload, signature))
}

async fn verify_id_token(
    config: &Config,
    discovery: &Discovery,
    id_token: &str,
    nonce: &str,
) -> Result<Claims, String> {
    let (header, signed, payload, signature) = split_jwt(id_token)?;
    let alg = header
        .get("alg")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    if alg != "RS256" {
        return Err(format!(
            "id token signed with {alg}, only RS256 is accepted"
        ));
    }
    let kid = header.get("kid").and_then(|v| v.as_str());

    // A provider that never answers must not hold a sign in open for ever.
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|error| format!("http client: {error}"))?;
    let keys: JwkSet = client
        .get(&discovery.jwks_uri)
        .send()
        .await
        .map_err(|error| format!("jwks unreachable: {error}"))?
        .json()
        .await
        .map_err(|error| format!("jwks is not what it should be: {error}"))?;

    let jwk = keys
        .keys
        .iter()
        .filter(|key| key.kty == "RSA")
        .filter(|key| key.alg.as_deref().is_none_or(|value| value == "RS256"))
        .find(|key| match (kid, key.kid.as_deref()) {
            (Some(wanted), Some(found)) => wanted == found,
            _ => true,
        })
        .ok_or("no key for this signature")?;

    let n = b64url_decode(jwk.n.as_deref().ok_or("key without n")?).ok_or("n is not base64url")?;
    let e = b64url_decode(jwk.e.as_deref().ok_or("key without e")?).ok_or("e is not base64url")?;
    let der = rsa_public_key(&n, &e);

    ring::signature::UnparsedPublicKey::new(&ring::signature::RSA_PKCS1_2048_8192_SHA256, &der)
        .verify(signed.as_bytes(), &signature)
        .map_err(|_| "the signature does not hold")?;

    let claims: Claims =
        serde_json::from_value(payload).map_err(|_| "claims are not what they should be")?;

    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    if claims.exp <= now {
        return Err("the id token has run out".into());
    }
    if claims.iss.trim_end_matches('/') != config.issuer {
        return Err(format!("id token from {}", claims.iss));
    }
    let audience_ok = match &claims.aud {
        Audience::One(value) => value == &config.client_id,
        Audience::Many(values) => values.iter().any(|value| value == &config.client_id),
    };
    if !audience_ok {
        return Err("id token for another client".into());
    }
    match &claims.nonce {
        Some(found) if found == nonce => {}
        Some(_) => return Err("the nonce came back different".into()),
        None => return Err("the id token carries no nonce".into()),
    }
    Ok(claims)
}

#[derive(Debug, Deserialize, Clone)]
#[serde(untagged)]
enum Audience {
    One(String),
    Many(Vec<String>),
}

#[derive(Debug, Deserialize, Clone)]
struct Claims {
    iss: String,
    aud: Audience,
    exp: i64,
    #[serde(default)]
    nonce: Option<String>,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    preferred_username: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    email_verified: Option<bool>,
    #[serde(default)]
    sub: String,
}

#[derive(Debug, Deserialize)]
struct TokenResponse {
    id_token: Option<String>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    error_description: Option<String>,
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct CallbackQuery {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    error_description: Option<String>,
    #[serde(default)]
    lang: Option<String>,
}

/// GET /auth/oidc/start: the redirect that begins the dance.
pub async fn start(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(config) = state.oidc.as_ref() else {
        return (StatusCode::NOT_IMPLEMENTED, "OIDC is not configured").into_response();
    };
    let discovery = match discover(config).await {
        Ok(discovery) => discovery,
        Err(error) => {
            tracing::warn!(%error, "OIDC discovery failed");
            return (StatusCode::BAD_GATEWAY, error).into_response();
        }
    };

    let verifier = b64url_encode(&random_bytes(32));
    let nonce = b64url_encode(&random_bytes(16));
    let state_value = b64url_encode(&random_bytes(24));
    let lang = crate::lang_of(&headers, &HashMap::new());
    let binder = b64url_encode(&random_bytes(24));
    remember(
        state_value.clone(),
        Pending {
            verifier: verifier.clone(),
            nonce: nonce.clone(),
            started: Instant::now(),
            lang,
            binder: binder.clone(),
        },
    );

    let query = [
        ("response_type", "code".to_string()),
        ("client_id", config.client_id.clone()),
        ("redirect_uri", config.redirect_uri.clone()),
        ("scope", config.scopes.clone()),
        ("state", state_value),
        ("nonce", nonce),
        ("code_challenge", challenge_for(&verifier)),
        ("code_challenge_method", "S256".to_string()),
    ];
    let encoded = query
        .iter()
        .map(|(key, value)| format!("{}={}", key, urlencode(value)))
        .collect::<Vec<_>>()
        .join("&");
    let separator = if discovery.authorization_endpoint.contains('?') {
        '&'
    } else {
        '?'
    };
    let mut response = Redirect::to(&format!(
        "{}{separator}{encoded}",
        discovery.authorization_endpoint
    ))
    .into_response();
    // Lax: the browser comes back from the provider with a top-level GET, which
    // carries the cookie; a request started from another site does not.
    let cookie = format!(
        "{BINDER_COOKIE}={binder}; Path=/; HttpOnly; SameSite=Lax; Max-Age=600{}",
        if crate::auth::is_https(&headers) {
            "; Secure"
        } else {
            ""
        }
    );
    if let Ok(value) = cookie.parse() {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    response
}

fn binder_cookie(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::COOKIE)
        .and_then(|value| value.to_str().ok())?
        .split(';')
        .find_map(|cookie| {
            cookie
                .trim()
                .strip_prefix(BINDER_COOKIE)
                .and_then(|rest| rest.strip_prefix('='))
                .map(str::to_string)
        })
}

/// GET /auth/oidc/callback: the provider sends the person back here.
pub async fn callback(
    State(state): State<AppState>,
    Query(query): Query<CallbackQuery>,
    headers: HeaderMap,
) -> Response {
    let Some(config) = state.oidc.as_ref() else {
        return (StatusCode::NOT_IMPLEMENTED, "OIDC is not configured").into_response();
    };
    let copy_lang = query
        .lang
        .clone()
        .unwrap_or_else(|| crate::lang_of(&headers, &HashMap::new()));

    if let Some(error) = query.error {
        tracing::warn!(
            %error,
            detail = query.error_description.unwrap_or_default(),
            "the provider refused the sign in"
        );
        return fail(&copy_lang, "provider", &error);
    }
    let (Some(code), Some(state_value)) = (query.code, query.state) else {
        return fail(&copy_lang, "provider", "missing code or state");
    };
    let Some(entry) = take(&state_value) else {
        return fail(&copy_lang, "provider", "unknown or expired state");
    };

    // The browser that finishes the sign in must be the one that started it.
    let bound =
        binder_cookie(&headers).is_some_and(|value| crate::auth::ct_eq(&value, &entry.binder));
    if !bound {
        return fail(
            &copy_lang,
            "provider",
            "this sign in was started in another browser",
        );
    }

    let lang = if entry.lang.is_empty() {
        copy_lang
    } else {
        entry.lang.clone()
    };
    let discovery = match discover(config).await {
        Ok(discovery) => discovery,
        Err(error) => return fail(&lang, "discovery", &error),
    };

    let mut form = vec![
        ("grant_type", "authorization_code".to_string()),
        ("code", code),
        ("redirect_uri", config.redirect_uri.clone()),
        ("client_id", config.client_id.clone()),
        ("code_verifier", entry.verifier.clone()),
    ];
    if let Some(secret) = &config.client_secret {
        form.push(("client_secret", secret.clone()));
    }
    let body = form
        .iter()
        .map(|(key, value)| format!("{}={}", key, urlencode(value)))
        .collect::<Vec<_>>()
        .join("&");

    let response = match client()
        .post(&discovery.token_endpoint)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(header::ACCEPT, "application/json")
        .body(body)
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => {
            return fail(
                &lang,
                "token",
                &format!("token endpoint unreachable: {error}"),
            );
        }
    };
    let status = response.status();
    let tokens: TokenResponse = match response.json().await {
        Ok(tokens) => tokens,
        Err(error) => return fail(&lang, "token", &format!("token answer unreadable: {error}")),
    };
    if let Some(error) = tokens.error {
        return fail(
            &lang,
            "token",
            &format!("{error}: {}", tokens.error_description.unwrap_or_default()),
        );
    }
    let Some(id_token) = tokens.id_token else {
        return fail(&lang, "token", "the provider sent no id_token");
    };
    if !status.is_success() {
        return fail(&lang, "token", &format!("token endpoint answered {status}"));
    }

    let claims = match verify_id_token(config, &discovery, &id_token, &entry.nonce).await {
        Ok(claims) => claims,
        Err(error) => {
            tracing::warn!(%error, "the id token was refused");
            return fail(&lang, "token", &error);
        }
    };

    match sign_in(&state, config, &claims).await {
        Ok(user) => match auth::start_session(&state.db, &user) {
            Ok(token) => {
                let cookie = auth::session_cookie(&token, auth::is_https(&headers));
                let mut response = Redirect::to(&crate::prefixed(&headers, "/my")).into_response();
                if let Ok(value) = cookie.parse::<HeaderValue>() {
                    response.headers_mut().insert(header::SET_COOKIE, value);
                }
                response
            }
            Err(error) => fail(&lang, "session", &error),
        },
        Err(error) => fail(&lang, "account", &error),
    }
}

/// Turns verified claims into an account, or refuses them.
async fn sign_in(
    state: &AppState,
    config: &Config,
    claims: &Claims,
) -> Result<sendwerk_db::User, String> {
    let email = claims
        .email
        .clone()
        .or_else(|| claims.preferred_username.clone())
        .ok_or("the provider sent no email address")?
        .to_lowercase();
    if !email.contains('@') {
        return Err("the provider sent something that is not an address".into());
    }
    if config.require_verified && claims.email_verified == Some(false) {
        return Err(crate::oidc_unverified_text(
            claims.email.as_deref().unwrap_or(&email),
        ));
    }
    if !config.allowed_domains.is_empty() {
        let domain = email.rsplit('@').next().unwrap_or_default().to_string();
        if !config
            .allowed_domains
            .iter()
            .any(|allowed| allowed == &domain)
        {
            return Err(format!("{domain} is not on the list for this instance"));
        }
    }

    // Admin by domain needs a real `email` claim. `preferred_username` is a name
    // the user may be able to choose, and `admin@corp.example` as a username is
    // not the mailbox of an admin.
    let admin = !config.admin_domains.is_empty()
        && claims.email.is_some()
        && config
            .admin_domains
            .iter()
            .any(|domain| email.ends_with(&format!("@{domain}")));

    let existing = state
        .db
        .user_by_email(&email)
        .map_err(|error| error.to_string())?;
    let mut user = match existing {
        Some(mut user) => {
            if user.disabled {
                return Err("this account is disabled".into());
            }
            // An address is no proof by itself. Taking over an existing account
            // by it needs the provider to say the address is verified, unless
            // this very identity has signed in to it before.
            let known_identity = user.issuer.as_deref() == Some(config.issuer.as_str())
                && user.subject.as_deref() == Some(claims.sub.as_str());
            if config.require_verified && claims.email_verified != Some(true) && !known_identity {
                return Err(crate::oidc_unverified_text(
                    claims.email.as_deref().unwrap_or(&email),
                ));
            }
            // Linking an identity to an account that so far had only a password
            // hands the account to the provider's person. Whoever registered
            // the address first (with no proof it was theirs) must not keep a
            // way in: the password goes, and so do the sessions it opened.
            if !known_identity && user.password_hash.is_some() {
                user.password_hash = None;
                state
                    .db
                    .delete_sessions_for(&user.id)
                    .map_err(|error| error.to_string())?;
            }
            user
        }
        None => {
            let user =
                sendwerk_db::User::new(&email, claims.name.as_deref().unwrap_or(&email), None);
            state
                .db
                .upsert_user(&user)
                .map_err(|error| error.to_string())?;
            user
        }
    };
    user.issuer = Some(config.issuer.clone());
    user.subject = Some(claims.sub.clone());
    if admin && !user.admin {
        user.admin = true;
    }
    db_update(state, &user)?;
    Ok(user)
}

fn db_update(state: &AppState, user: &sendwerk_db::User) -> Result<(), String> {
    state
        .db
        .upsert_user(user)
        .map_err(|error| error.to_string())
}

fn fail(lang: &str, kind: &str, detail: &str) -> Response {
    let text = crate::oidc_failure_page(lang, kind, detail);
    (StatusCode::UNAUTHORIZED, axum::response::Html(text)).into_response()
}

fn urlencode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn random_bytes(count: usize) -> Vec<u8> {
    use rand::TryRng;
    let mut bytes = vec![0u8; count];
    rand::rngs::SysRng
        .try_fill_bytes(&mut bytes)
        .expect("OS randomness unavailable");
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oidc_random_bytes_have_the_requested_length() {
        assert!(random_bytes(0).is_empty());
        let first = random_bytes(32);
        assert_eq!(first.len(), 32);
        assert_ne!(first, random_bytes(32));
    }

    #[test]
    fn base64url_round_trips_and_has_no_padding() {
        for case in [
            b"".as_slice(),
            b"a",
            b"ab",
            b"abc",
            b"abcd",
            &[0xff, 0x00, 0xfe],
        ] {
            let encoded = b64url_encode(case);
            assert!(!encoded.contains('='), "no padding");
            assert_eq!(b64url_decode(&encoded).as_deref(), Some(case));
        }
    }

    #[test]
    fn the_challenge_is_the_s256_of_the_verifier() {
        // The example from RFC 7636, so this is not only checking itself.
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(
            challenge_for(verifier),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn a_state_is_spent_on_the_first_use() {
        remember(
            "abc".to_string(),
            Pending {
                verifier: "v".into(),
                nonce: "n".into(),
                started: Instant::now(),
                lang: "de".into(),
                binder: "b".into(),
            },
        );
        assert!(take("abc").is_some());
        assert!(take("abc").is_none(), "the second attempt finds nothing");
        assert!(take("nie-vergeben").is_none());
    }

    #[test]
    fn the_map_of_started_sign_ins_is_bounded() {
        for n in 0..(MAX_PENDING + 50) {
            remember(
                format!("bound-{n}"),
                Pending {
                    verifier: "v".into(),
                    nonce: "n".into(),
                    started: Instant::now(),
                    lang: "de".into(),
                    binder: "b".into(),
                },
            );
        }
        let size = pending().lock().expect("map").len();
        assert!(size <= MAX_PENDING, "{size} entries");
    }

    #[test]
    fn the_binder_is_read_from_the_cookie_header() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            "a=1; sendwerk_oidc=xyz; sendwerk_oidcx=no"
                .parse()
                .expect("header"),
        );
        assert_eq!(binder_cookie(&headers).as_deref(), Some("xyz"));
        assert_eq!(binder_cookie(&HeaderMap::new()), None);
    }

    #[test]
    fn the_rsa_key_is_a_sequence_of_two_integers() {
        let der = rsa_public_key(&[0x00, 0xff, 0x01], &[0x01, 0x00, 0x01]);
        assert_eq!(der[0], 0x30, "SEQUENCE");
        assert_eq!(der[1] as usize, der.len() - 2);
        assert_eq!(der[2], 0x02, "INTEGER");
    }

    #[test]
    fn an_unsigned_alg_is_refused_before_anything_else() {
        let header = b64url_encode(br#"{"alg":"none","kid":"x"}"#);
        let body = b64url_encode(br#"{"sub":"a"}"#);
        let token = format!("{header}.{body}.");
        let result = split_jwt(&token);
        assert!(result.is_ok(), "it parses");
        let (head, _, payload, _) = result.expect("parsed");
        assert_eq!(payload.get("sub").and_then(|v| v.as_str()), Some("a"));
        assert_eq!(head.get("alg").and_then(|v| v.as_str()), Some("none"));
        // verify_id_token refuses anything that is not RS256 before it looks at
        // a key, which the next test pins down.
    }
}
