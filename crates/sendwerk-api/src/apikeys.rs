//! Long lived API keys with scopes for automated handovers.
//!
//! A key looks like `swk_<64 hex>`. Only its SHA-256 is stored, keyed by that
//! hash, so a copy of the database does not hand out working credentials. The
//! plain key is shown once, at creation. Requests authenticate with
//! `Authorization: Bearer swk_...`; an API key also counts as the instance
//! access code for the REST routes it is allowed to use.

use crate::{ApiError, AppState, auth};
use axum::extract::FromRequestParts;
use axum::http::header;
use axum::http::request::Parts;
use sendwerk_db::{ApiKey, Store};
use time::OffsetDateTime;

pub const SCOPE_CREATE: &str = "transfer:create";
pub const SCOPE_WRITE: &str = "transfer:write";
pub const SCOPE_READ: &str = "transfer:read";
pub const SCOPE_DELETE: &str = "transfer:delete";
pub const SCOPE_AUDIT: &str = "audit:read";
pub const SCOPE_ADMIN: &str = "admin";

/// Every scope a user can tick on the page, in the order the page shows them.
pub const ALL_SCOPES: [&str; 6] = [
    SCOPE_CREATE,
    SCOPE_WRITE,
    SCOPE_READ,
    SCOPE_DELETE,
    SCOPE_AUDIT,
    SCOPE_ADMIN,
];

pub fn bearer(headers: &axum::http::HeaderMap) -> Option<String> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let token = raw
        .strip_prefix("Bearer ")
        .or_else(|| raw.strip_prefix("bearer "))?;
    let token = token.trim();
    token.starts_with("swk_").then(|| token.to_string())
}

fn hash_key(token: &str) -> String {
    sendwerk_core::sha256_hex(token.as_bytes())
}

/// The active key behind the Authorization header, if any. Also records the
/// last use (at most every five minutes, so a busy key is not a write per
/// request).
#[derive(Clone)]
pub struct AuthenticatedKey {
    pub key: ApiKey,
    pub user: sendwerk_db::User,
}

pub fn active_key(db: &Store, headers: &axum::http::HeaderMap) -> Option<AuthenticatedKey> {
    let token = bearer(headers)?;
    let mut key = db.api_key_by_hash(&hash_key(&token)).ok().flatten()?;
    let user = db.user_by_id(&key.owner).ok().flatten()?;
    if user.disabled {
        return None;
    }
    let now = OffsetDateTime::now_utc().unix_timestamp();
    if !key.active_at(now) {
        return None;
    }
    db.touch_api_key(&mut key);
    Some(AuthenticatedKey { key, user })
}

/// Creates a new key. Returns the stored row and the one time plain secret.
pub fn create_key(
    state: &AppState,
    owner: &str,
    email: &str,
    name: &str,
    scopes: Vec<String>,
    days: Option<i64>,
) -> Result<(ApiKey, String), String> {
    let clean_name = name.trim().chars().take(80).collect::<String>();
    let clean_name = if clean_name.is_empty() {
        "API key".to_string()
    } else {
        clean_name
    };
    let mut clean_scopes: Vec<String> = Vec::new();
    for scope in scopes {
        if ALL_SCOPES.contains(&scope.as_str()) && !clean_scopes.contains(&scope) {
            clean_scopes.push(scope);
        }
    }
    if clean_scopes.is_empty() {
        return Err("choose at least one scope".into());
    }
    let token = format!("swk_{}", auth::new_token());
    let now = OffsetDateTime::now_utc().unix_timestamp();
    let key = ApiKey {
        id: uuid::Uuid::new_v4().to_string(),
        owner: owner.to_string(),
        email: email.to_string(),
        name: clean_name,
        key_hash: hash_key(&token),
        scopes: clean_scopes,
        created_at: now,
        expires_at: days
            .filter(|days| *days > 0)
            .map(|days| now.saturating_add(days.min(3650) * 86_400)),
        revoked_at: None,
        last_used_at: None,
    };
    state
        .db
        .insert_api_key(&key)
        .map_err(|error| error.to_string())?;
    Ok((key, token))
}

/// Extractor for the scopes of the API key on this request. `None` means the
/// request authenticated with a session cookie or the access code, which is
/// the owner in person and therefore carries every scope.
pub struct ApiScopes(pub Option<Vec<String>>);

impl FromRequestParts<AppState> for ApiScopes {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        _state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        Ok(ApiScopes(bearer(&parts.headers).map(|_| {
            parts
                .extensions
                .get::<AuthenticatedKey>()
                .map(|auth| auth.key.scopes.clone())
                .unwrap_or_default()
        })))
    }
}

/// Refuses an API key that lacks the scope. Session users are not restricted.
pub fn require(scopes: &ApiScopes, wanted: &str, signed_in: bool) -> Result<(), ApiError> {
    let Some(granted) = &scopes.0 else {
        return Ok(());
    };
    // A request that came only with a Bearer token has no session; if the
    // handler would otherwise allow an anonymous write (open demo instance),
    // an API key must still not act without a scope.
    if !signed_in {
        return Err(ApiError::Unauthorized);
    }
    if granted
        .iter()
        .any(|scope| scope == wanted || scope == SCOPE_ADMIN)
    {
        Ok(())
    } else {
        Err(ApiError::Forbidden)
    }
}

/// Bearer credentials may access only scoped API routes and owned transfers.
pub(crate) async fn guard(
    axum::extract::State(state): axum::extract::State<AppState>,
    mut request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse as _;

    if bearer(request.headers()).is_none() {
        return next.run(request).await;
    }
    let Some(auth) = active_key(&state.db, request.headers()) else {
        return ApiError::Unauthorized.into_response();
    };
    let path = request.uri().path();
    if path == "/rest/transfer" || path == "/rest/transfers" {
        request.extensions_mut().insert(auth);
        return next.run(request).await;
    }
    let id = path
        .strip_prefix("/rest/transfer/")
        .or_else(|| path.strip_prefix("/download/"))
        .and_then(|tail| tail.split('/').next())
        .and_then(|raw| raw.parse::<sendwerk_core::TransferId>().ok());
    let Some(id) = id else {
        return ApiError::Forbidden.into_response();
    };
    let Ok(Some(transfer)) = state.transfers.get(id) else {
        return ApiError::TransferNotFound.into_response();
    };
    let allowed = if transfer.organization().is_some() {
        if request.method() == axum::http::Method::GET {
            crate::organizations::can_read(&state, &auth.user, &transfer)
        } else {
            crate::organizations::can_manage(&state, &auth.user, &transfer)
        }
    } else {
        transfer.owner() == Some(auth.key.owner.as_str())
    };
    if !allowed {
        return ApiError::Forbidden.into_response();
    }
    if path.starts_with("/download/")
        && !auth
            .key
            .scopes
            .iter()
            .any(|scope| scope == SCOPE_READ || scope == SCOPE_ADMIN)
    {
        return ApiError::Forbidden.into_response();
    }
    request.extensions_mut().insert(auth);
    next.run(request).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_swk_bearer_tokens_are_api_keys() {
        use axum::http::HeaderMap;
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            "Bearer swk_abc".parse().expect("header"),
        );
        assert_eq!(bearer(&headers).as_deref(), Some("swk_abc"));
        headers.insert(
            header::AUTHORIZATION,
            "Bearer normal-session".parse().expect("header"),
        );
        assert!(bearer(&headers).is_none());
        let empty = HeaderMap::new();
        assert!(bearer(&empty).is_none());
    }

    #[test]
    fn a_key_without_the_scope_is_refused_but_a_session_is_not_restricted() {
        let open = ApiScopes(None);
        assert!(require(&open, SCOPE_CREATE, true).is_ok());
        let limited = ApiScopes(Some(vec![SCOPE_READ.to_string()]));
        assert!(require(&limited, SCOPE_READ, true).is_ok());
        assert!(require(&limited, SCOPE_CREATE, true).is_err());
        let admin = ApiScopes(Some(vec![SCOPE_ADMIN.to_string()]));
        assert!(require(&admin, SCOPE_DELETE, true).is_ok());
    }
}
