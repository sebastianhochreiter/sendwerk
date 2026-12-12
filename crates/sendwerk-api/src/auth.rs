//! Accounts and sessions.
//!
//! Two ways in, and the user picks on the login page:
//!
//! * an address and a password, hashed with Argon2id, never stored in clear
//! * an identity provider, which is handled in `oidc.rs` and `saml.rs`
//!
//! A session is a random token in an HttpOnly cookie, stored in the same
//! embedded database as everything else. Tokens are 32 bytes from the operating
//! system and are compared as strings; there is nothing to guess.

use argon2::Argon2;
use argon2::password_hash::{
    PasswordHash, PasswordHasher, PasswordVerifier, SaltString, rand_core::OsRng,
};
use axum::extract::FromRequestParts;
use axum::http::header;
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use sendwerk_db::{Store, User};
use std::sync::Arc;
use time::{Duration, OffsetDateTime};

pub const SESSION_COOKIE: &str = "sendwerk_session";
const SESSION_DAYS: i64 = 30;

pub fn hash_password(password: &str) -> Result<String, String> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|e| e.to_string())
}

pub fn verify_password(password: &str, hash: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(hash) else {
        return false;
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

pub fn new_token() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn session_cookie(token: &str) -> String {
    format!(
        "{SESSION_COOKIE}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}",
        SESSION_DAYS * 24 * 3600
    )
}

pub fn clear_cookie() -> String {
    format!("{SESSION_COOKIE}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0")
}

pub fn token_from(headers: &HeaderMap) -> Option<String> {
    let cookies = headers.get(header::COOKIE)?.to_str().ok()?;
    cookies.split(';').find_map(|cookie| {
        cookie
            .trim()
            .strip_prefix(&format!("{SESSION_COOKIE}="))
            .map(str::to_string)
    })
}

pub fn start_session(db: &Store, user: &User) -> Result<String, String> {
    let token = new_token();
    let expires = (OffsetDateTime::now_utc() + Duration::days(SESSION_DAYS)).unix_timestamp();
    db.create_session(&token, &user.id, expires)
        .map_err(|e| e.to_string())?;
    Ok(token)
}

/// The signed in user, if the request carries a session that has not run out.
pub async fn current_user(db: &Arc<Store>, headers: &HeaderMap) -> Option<User> {
    let token = token_from(headers)?;
    let (user_id, expires_at) = db.session_user(&token).ok()??;
    if expires_at < OffsetDateTime::now_utc().unix_timestamp() {
        let _ = db.delete_session(&token);
        return None;
    }
    let user = db.user_by_id(&user_id).ok()??;
    if user.disabled {
        return None;
    }
    Some(user)
}

/// Extractor so handlers can simply ask for the user.
pub struct CurrentUser(pub Option<User>);

impl FromRequestParts<super::AppState> for CurrentUser {
    type Rejection = StatusCode;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &super::AppState,
    ) -> Result<Self, Self::Rejection> {
        Ok(CurrentUser(current_user(&state.db, &parts.headers).await))
    }
}
