//! SAML 2.0 Web Browser SSO as a Service Provider.
//!
//! Built on `saml-rs`: the SP-initiated redirect flow, signature verification
//! against the IdP certificate from its metadata, audience/recipient/time
//! checks and replay protection are the library's; this module only holds the
//! configuration, the pending request per browser and the account mapping.
//!
//! Configuration:
//! - `SENDWERK_SAML_IDP_METADATA`: path to the IdP metadata XML (or the XML itself)
//! - `SENDWERK_SAML_IDP_ENTITY_ID`: optional, otherwise read from the metadata
//! - `SENDWERK_SAML_ALLOWED_DOMAINS` / `SENDWERK_SAML_ADMIN_DOMAINS`

use super::*;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use saml_rs::{
    EntityId, FormField, IdpDescriptor, InMemoryReplayCache, MetadataTrustPolicy,
    PendingAuthnRequest, PendingAuthnRequestSnapshot, ServiceProvider, SsoSession,
};
use std::collections::HashMap;
use std::sync::Mutex;

pub const COOKIE: &str = "sendwerk_saml";
const MAX_PENDING: usize = 1024;

pub struct SamlState {
    sp: ServiceProvider,
    idp: IdpDescriptor,
    entity_id: String,
    issuer: String,
    allowed_domains: Vec<String>,
    admin_domains: Vec<String>,
    pending: Mutex<HashMap<String, (PendingAuthnRequestSnapshot, i64)>>,
    replay: Mutex<InMemoryReplayCache>,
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

fn entity_id_from_metadata(xml: &str) -> Option<String> {
    // The root element opens with <EntityDescriptor or <EntitiesDescriptor and
    // carries entityID="..." on it (or on the first nested EntityDescriptor).
    let marker = "entityID=\"";
    let start = xml.find("<EntityDescriptor")?;
    let tail = &xml[start..];
    let at = tail.find(marker)?;
    let rest = &tail[at + marker.len()..];
    rest.find('"').map(|end| rest[..end].to_string())
}

impl SamlState {
    pub fn from_env(base_url: &str) -> Option<Self> {
        let raw = env("SENDWERK_SAML_IDP_METADATA")?;
        let xml = if raw.contains('<') {
            raw
        } else {
            match std::fs::read_to_string(&raw) {
                Ok(text) => text,
                Err(error) => {
                    tracing::warn!(%error, path = %raw, "SAML metadata file not readable");
                    return None;
                }
            }
        };
        let idp_entity = env("SENDWERK_SAML_IDP_ENTITY_ID")
            .or_else(|| entity_id_from_metadata(&xml))
            .unwrap_or_default();
        let base = base_url.trim_end_matches('/');
        if !base.starts_with("https://") {
            tracing::warn!("SAML requires an HTTPS public base URL");
            return None;
        }
        let entity_id =
            env("SENDWERK_SAML_ENTITY_ID").unwrap_or_else(|| format!("{base}/auth/saml/metadata"));
        let acs_url =
            env("SENDWERK_SAML_ACS_URL").unwrap_or_else(|| format!("{base}/auth/saml/acs"));

        if !acs_url.starts_with("https://") {
            tracing::warn!("SAML ACS must use HTTPS");
            return None;
        }

        let sp = match ServiceProvider::builder(entity_id.clone())
            .acs_post(acs_url.clone())
            .build()
        {
            Ok(sp) => sp,
            Err(error) => {
                tracing::warn!(%error, "SAML service provider configuration refused");
                return None;
            }
        };
        let idp = match EntityId::try_new(idp_entity.clone()) {
            Ok(entity) => match IdpDescriptor::from_metadata_xml(
                entity,
                &xml,
                MetadataTrustPolicy::Unverified,
            ) {
                Ok(idp) => idp,
                Err(error) => {
                    tracing::warn!(%error, "SAML IdP metadata refused");
                    return None;
                }
            },
            Err(error) => {
                tracing::warn!(%error, "SAML IdP entity id invalid");
                return None;
            }
        };
        Some(Self {
            sp,
            idp,
            entity_id,
            issuer: format!("saml:{idp_entity}"),
            allowed_domains: list("SENDWERK_SAML_ALLOWED_DOMAINS"),
            admin_domains: list("SENDWERK_SAML_ADMIN_DOMAINS"),
            pending: Mutex::new(HashMap::new()),
            replay: Mutex::new(InMemoryReplayCache::new()),
        })
    }

    fn prune(&self, now: i64) {
        if let Ok(mut map) = self.pending.lock() {
            map.retain(|_, (_, expires)| *expires > now);
        }
    }

    /// Email from the assertion: an explicit mail attribute wins, the NameID is
    /// the fallback. Attribute names differ per IdP (mail, email, OID, claims).
    fn email_of(session: &SsoSession) -> Option<String> {
        let candidates = [
            "mail",
            "email",
            "urn:oid:0.9.2342.19200300.100.1.3",
            "http://schemas.xmlsoap.org/ws/2005/05/identity/claims/emailaddress",
        ];
        for name in candidates {
            if let Some(attribute) = session.attributes().get(name)
                && let Ok(values) = attribute.text_values()
                && let Some(value) = values.first()
                && value.contains('@')
            {
                return Some(value.trim().to_lowercase());
            }
        }
        session
            .name_id()
            .map(|name| name.value().trim().to_lowercase())
            .filter(|value| value.contains('@'))
    }

    async fn sign_in(
        &self,
        state: &AppState,
        session: &SsoSession,
    ) -> Result<sendwerk_db::User, String> {
        let email =
            Self::email_of(session).ok_or("the identity provider sent no usable email address")?;
        if !self.allowed_domains.is_empty() {
            let domain = email.rsplit('@').next().unwrap_or_default().to_string();
            if !self
                .allowed_domains
                .iter()
                .any(|allowed| allowed == &domain)
            {
                return Err(format!("{domain} is not on the list for this instance"));
            }
        }
        let admin = !self.admin_domains.is_empty()
            && self
                .admin_domains
                .iter()
                .any(|domain| email.ends_with(&format!("@{domain}")));
        let subject = session
            .name_id()
            .map(|name| name.value().to_string())
            .ok_or("the identity provider sent no stable NameID")?;
        if email.len() > 254
            || email.matches('@').count() != 1
            || email.starts_with('@')
            || email.ends_with('@')
            || email.chars().any(|c| c.is_whitespace() || c.is_control())
            || subject.is_empty()
            || subject.len() > 1024
        {
            return Err("invalid SAML identity".into());
        }
        state
            .db
            .saml_user(&email, &self.issuer, &subject, admin)
            .map_err(|e| e.to_string())
    }
}

/// GET /auth/saml/metadata: the SP metadata an IdP administrator imports.
pub(crate) async fn metadata(State(state): State<AppState>) -> Response {
    let Some(saml) = state.saml_state.as_ref() else {
        return (StatusCode::NOT_IMPLEMENTED, "SAML is not configured").into_response();
    };
    let mut response = (StatusCode::OK, saml.sp.metadata_xml().to_string()).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/samlmetadata+xml"),
    );
    response
}

fn saml_cookie(headers: &HeaderMap, nonce: &str) -> String {
    let _ = headers;
    format!("{COOKIE}={nonce}; Path=/; HttpOnly; SameSite=None; Secure; Max-Age=600")
}

fn nonce_from(headers: &HeaderMap) -> Option<String> {
    let cookies = headers.get(header::COOKIE)?.to_str().ok()?;
    cookies.split(';').find_map(|cookie| {
        cookie
            .trim()
            .strip_prefix(COOKIE)
            .and_then(|rest| rest.strip_prefix('='))
            .map(str::to_string)
            .filter(|value| !value.is_empty())
    })
}

/// GET /auth/saml/login: starts SP-initiated SSO and redirects to the IdP.
pub(crate) async fn start(
    State(state): State<AppState>,
    headers: HeaderMap,
    auth::Peer(peer): auth::Peer,
) -> Response {
    let Some(saml) = state.saml_state.as_ref() else {
        return (StatusCode::NOT_IMPLEMENTED, "SAML is not configured").into_response();
    };
    let now = OffsetDateTime::now_utc().unix_timestamp();
    saml.prune(now);
    let block = state.block_of(&headers, peer);
    if state
        .login_limit
        .check_with(&format!("saml:{block}"), now, 30, 600)
        .is_err()
    {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }
    let started = match saml.sp.identity_provider(&saml.idp).login().redirect() {
        Ok(started) => started,
        Err(error) => {
            tracing::warn!(%error, "starting SAML SSO failed");
            return (StatusCode::INTERNAL_SERVER_ERROR, "SAML start failed").into_response();
        }
    };
    let snapshot = started.pending.snapshot();
    let redirect = match started.outbound.redirect_url() {
        Ok(url) => url.to_string(),
        Err(error) => {
            tracing::warn!(%error, "SAML redirect url missing");
            return (StatusCode::INTERNAL_SERVER_ERROR, "SAML redirect failed").into_response();
        }
    };
    let nonce = auth::new_token();
    {
        let Ok(mut map) = saml.pending.lock() else {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        };
        if map.len() >= MAX_PENDING {
            return StatusCode::TOO_MANY_REQUESTS.into_response();
        }
        map.insert(nonce.clone(), (snapshot, now + 600));
    }
    let mut response = Redirect::to(&redirect).into_response();
    if let Ok(value) = saml_cookie(&headers, &nonce).parse() {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }
    response
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(value) => {
                        out.push(value);
                        i += 3;
                    }
                    Err(_) => {
                        out.push(bytes[i]);
                        i += 1;
                    }
                }
            }
            other => {
                out.push(other);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

/// POST /auth/saml/acs: verifies the signed assertion and signs the visitor in.
pub(crate) async fn acs(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let Some(saml) = state.saml_state.as_ref() else {
        return (StatusCode::NOT_IMPLEMENTED, "SAML is not configured").into_response();
    };
    if body.len() > 256 * 1024
        || !headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.split(';').next() == Some("application/x-www-form-urlencoded"))
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let now = OffsetDateTime::now_utc().unix_timestamp();
    saml.prune(now);
    let Some(nonce) = nonce_from(&headers) else {
        return (
            StatusCode::UNAUTHORIZED,
            "SAML sign in lost its state, start again",
        )
            .into_response();
    };
    let snapshot = match saml.pending.lock() {
        Ok(mut map) => map.remove(&nonce).map(|(snapshot, _)| snapshot),
        Err(_) => None,
    };
    let Some(snapshot) = snapshot else {
        return (StatusCode::UNAUTHORIZED, "unknown or expired SAML request").into_response();
    };
    let pending = match PendingAuthnRequest::from_snapshot(snapshot) {
        Ok(pending) => pending,
        Err(error) => {
            tracing::warn!(%error, "stored SAML pending request is not usable");
            return (StatusCode::BAD_REQUEST, "SAML state invalid").into_response();
        }
    };
    let Ok(text) = std::str::from_utf8(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let mut fields = Vec::new();
    let mut response_seen = false;
    let mut relay_seen = false;
    for pair in text.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        let key = percent_decode(key);
        match key.as_str() {
            "SAMLResponse" if !response_seen => response_seen = true,
            "RelayState" if !relay_seen => relay_seen = true,
            _ => return StatusCode::BAD_REQUEST.into_response(),
        }
        fields.push(FormField::new(key, percent_decode(value)));
    }
    if !response_seen {
        return (StatusCode::BAD_REQUEST, "SAML response missing").into_response();
    }
    // Do not block a Tokio worker or allow an unbounded queue of XML/signature
    // verification work. The replay cache is serialized deliberately.
    static VERIFY_SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let Ok(permit) = VERIFY_SLOT.try_acquire() else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    let verifier = Arc::clone(saml);
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let mut replay = verifier
            .replay
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        verifier
            .sp
            .identity_provider(&verifier.idp)
            .finish_login(&pending)
            .post(fields, &mut *replay)
    })
    .await;
    let session = match result {
        Ok(Ok(session)) => session,
        Ok(Err(error)) => {
            tracing::warn!(%error, "SAML response refused");
            return (StatusCode::UNAUTHORIZED, "SAML response refused").into_response();
        }
        Err(error) => {
            tracing::warn!(%error, "SAML verification failed");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    match saml.sign_in(&state, &session).await {
        Ok(user) => match auth::start_session(&state.db, &user) {
            Ok(token) => {
                let _ = state
                    .db
                    .record_event("user.saml_login", &user.email, &saml.entity_id);
                let mut response = Redirect::to(&crate::prefixed(&headers, "/my")).into_response();
                for value in [
                    auth::session_cookie(&token, auth::is_https(&headers)),
                    format!("{COOKIE}=; Path=/; HttpOnly; SameSite=None; Secure; Max-Age=0"),
                ] {
                    if let Ok(parsed) = value.parse() {
                        response.headers_mut().append(header::SET_COOKIE, parsed);
                    }
                }
                response
            }
            Err(error) => {
                tracing::warn!(%error, "SAML session failed");
                (StatusCode::INTERNAL_SERVER_ERROR, "session failed").into_response()
            }
        },
        Err(error) => {
            tracing::warn!(%error, "SAML sign in refused");
            (StatusCode::UNAUTHORIZED, "SAML sign in refused").into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entity_id_is_read_from_the_metadata_root() {
        let xml = r#"<?xml version="1.0"?><EntityDescriptor xmlns="urn:oasis:names:tc:SAML:2.0:metadata" entityID="https://idp.example.at/entity" validUntil="2030-01-01T00:00:00Z"></EntityDescriptor>"#;
        assert_eq!(
            entity_id_from_metadata(xml).as_deref(),
            Some("https://idp.example.at/entity")
        );
    }
}
