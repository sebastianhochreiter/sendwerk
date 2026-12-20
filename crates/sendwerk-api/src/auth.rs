//! Accounts and sessions.
//!
//! Two ways in, and the user picks on the login page:
//!
//! * an address and a password, hashed with Argon2id, never stored in clear
//! * an identity provider, which is handled in `oidc.rs` (SAML is announced on
//!   the login page but not implemented, its routes answer 501)
//!
//! A session is a random token in an HttpOnly cookie. Only its SHA-256 hash is
//! stored in the embedded database, so a copy of the database file does not hand
//! out working sessions. Tokens are 32 bytes from the operating system; there is
//! nothing to guess.

use argon2::Argon2;
use argon2::password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash};
use axum::extract::FromRequestParts;
use axum::http::header;
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use sendwerk_db::{Store, User};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use time::{Duration, OffsetDateTime};

pub const SESSION_COOKIE: &str = "sendwerk_session";
const SESSION_DAYS: i64 = 30;

/// How many sign in attempts one network may make, and in which window. Ten in
/// fifteen minutes leaves room for typos and a shared office line, and makes
/// guessing a password pointless.
pub const LOGIN_LIMIT: u32 = 10;
pub const LOGIN_WINDOW_SECONDS: i64 = 900;

/// Attempts are counted per network block, never per address: a client with
/// rotating IPv6 privacy addresses would otherwise get a fresh allowance per
/// connection, which is the same as no limit at all.
pub struct LoginLimiter {
    seen: Mutex<HashMap<String, (u32, i64)>>,
}

impl Default for LoginLimiter {
    fn default() -> Self {
        Self::new()
    }
}

impl LoginLimiter {
    #[must_use]
    pub fn new() -> Self {
        Self {
            seen: Mutex::new(HashMap::new()),
        }
    }

    /// `Ok` while the block may try, `Err(seconds)` once it may not.
    pub fn check(&self, block: &str, now: i64) -> Result<(), i64> {
        self.check_with(block, now, LOGIN_LIMIT, LOGIN_WINDOW_SECONDS)
    }

    /// The same count with a limit and a window of the caller's choosing, for
    /// the other places that need a brake (link passwords, the newsletter).
    pub fn check_with(&self, block: &str, now: i64, limit: u32, window: i64) -> Result<(), i64> {
        let mut seen = match self.seen.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        // A map that only ever grows is a slow memory leak under a spray of
        // addresses, so drop what has run out before adding another key.
        if seen.len() > 10_000 {
            seen.retain(|_, (_, start)| now - *start < window);
        }
        let entry = seen.entry(block.to_string()).or_insert((0, now));
        if now - entry.1 >= window {
            *entry = (1, now);
            return Ok(());
        }
        entry.0 += 1;
        if entry.0 > limit {
            return Err((entry.1 + window - now).max(1));
        }
        Ok(())
    }

    /// A successful sign in clears the count, so one typo does not sit on the
    /// account for a quarter of an hour.
    pub fn forget(&self, block: &str) {
        let mut seen = match self.seen.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        seen.remove(block);
    }
}

/// The address the request really came from. The proxy in front of us overwrites
/// both headers, so neither can be set by the client. The first
/// `X-Forwarded-For` value would be client supplied, which is why it is the last
/// one that counts.
#[must_use]
pub fn client_ip(headers: &HeaderMap) -> Option<String> {
    if let Some(value) = headers.get("x-real-ip").and_then(|v| v.to_str().ok()) {
        let value = value.trim();
        if !value.is_empty() {
            return Some(value.to_string());
        }
    }
    headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|value| value.split(',').next_back())
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Loopback, private (RFC 1918), link-local and unique-local addresses.
#[must_use]
pub fn is_private_peer(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(ip) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
        std::net::IpAddr::V6(ip) => {
            ip.is_loopback()
                || (ip.segments()[0] & 0xfe00) == 0xfc00
                || (ip.segments()[0] & 0xffc0) == 0xfe80
                || ip
                    .to_ipv4_mapped()
                    .is_some_and(|v4| v4.is_loopback() || v4.is_private() || v4.is_link_local())
        }
    }
}

/// The network block a request counts against. Behind a reverse proxy the
/// forwarding headers are the truth; on an instance that faces the internet
/// directly they are whatever the client wrote, so `trust_proxy` can be turned
/// off and the address of the socket is used instead. Without either, all
/// requests share one block: a limit that is too strict is a nuisance, a limit
/// that can be skipped is no limit.
#[must_use]
pub fn client_block(
    headers: &HeaderMap,
    peer: Option<std::net::IpAddr>,
    trust_proxy: bool,
) -> String {
    // The headers count only when the connection comes from a proxy that sits on
    // this machine or in a private network, which is where a reverse proxy
    // lives. A connection from a public address is the client itself, and
    // whatever it wrote in `X-Real-IP` is a lie that would give every request a
    // fresh counter and switch every limit off.
    let from_proxy = peer.is_none_or(is_private_peer);
    let from_header = if trust_proxy && from_proxy {
        client_ip(headers)
    } else {
        None
    };
    from_header
        .or_else(|| peer.map(|ip| ip.to_string()))
        .map_or_else(|| "unknown".to_string(), |ip| net_block(&ip))
}

/// The address of the connection itself, when the server was started with
/// connection info. Tests that call the router directly have none.
pub struct Peer(pub Option<std::net::IpAddr>);

impl FromRequestParts<super::AppState> for Peer {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        _state: &super::AppState,
    ) -> Result<Self, Self::Rejection> {
        Ok(Peer(
            parts
                .extensions
                .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
                .map(|info| info.0.ip()),
        ))
    }
}

/// Compares two secrets without stopping at the first difference.
#[must_use]
pub fn ct_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0_u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// How long an access cookie works.
pub const ACCESS_TTL_SECONDS: i64 = 30 * 24 * 3600;

/// What the access cookie carries: the time it was issued and a keyed hash of
/// that time and the code. The key is random per process and never leaves it,
/// so a stolen cookie cannot be used to guess the code offline, differs from
/// browser to browser and day to day, and stops working after 30 days or at the
/// next restart.
#[must_use]
pub fn access_token(secret: &str, code: &str, issued: i64) -> String {
    use hmac::{Hmac, KeyInit, Mac};
    let mut mac = <Hmac<sha2::Sha256> as KeyInit>::new_from_slice(secret.as_bytes())
        .expect("HMAC takes any key");
    mac.update(format!("access|{issued}|{code}").as_bytes());
    let mut out = format!("{issued}.");
    for byte in mac.finalize().into_bytes() {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Whether a cookie value is a token this process issued for this code and has
/// not run out.
#[must_use]
pub fn access_token_valid(secret: &str, code: &str, token: &str, now: i64) -> bool {
    let Some((issued, _)) = token.split_once('.') else {
        return false;
    };
    let Ok(issued) = issued.parse::<i64>() else {
        return false;
    };
    if issued > now + 60 || now - issued > ACCESS_TTL_SECONDS {
        return false;
    }
    ct_eq(token, &access_token(secret, code, issued))
}

/// Spends the time a password check takes when there is nobody to check
/// against, so an unknown address answers as slowly as a known one.
pub fn spend_verify_time(password: &str) {
    static DUMMY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let hash = DUMMY.get_or_init(|| hash_password("sendwerk dummy").unwrap_or_default());
    let _ = verify_password(password, hash);
}

/// IPv4 keeps its first three bytes, IPv6 its first four groups. IPv4 mapped
/// IPv6 falls back to the IPv4 rule, otherwise the same client would count twice.
#[must_use]
pub fn net_block(ip: &str) -> String {
    match ip.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(address)) => v4_block(address),
        Ok(std::net::IpAddr::V6(address)) => match address.to_ipv4_mapped() {
            Some(mapped) => v4_block(mapped),
            None => {
                let group = address.segments();
                format!(
                    "{:x}:{:x}:{:x}:{:x}::/64",
                    group[0], group[1], group[2], group[3]
                )
            }
        },
        Err(_) => ip.to_string(),
    }
}

fn v4_block(address: std::net::Ipv4Addr) -> String {
    let octet = address.octets();
    format!("{}.{}.{}.0/24", octet[0], octet[1], octet[2])
}

pub fn hash_password(password: &str) -> Result<String, String> {
    // Seit password-hash 0.6 erzeugt der Hasher das Salz selbst und zieht es aus
    // seiner eigenen Zufallsquelle. Ein Salz von Hand zu setzen ist nicht mehr
    // noetig, und damit auch kein OsRng im Aufrufer.
    Argon2::default()
        .hash_password(password.as_bytes())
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
    use rand::TryRng;
    let mut bytes = [0u8; 32];
    rand::rngs::SysRng
        .try_fill_bytes(&mut bytes)
        .expect("OS randomness unavailable");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The `Secure` flag is only set when the request really came over TLS, so a
/// plain local run on 127.0.0.1 still works while every proxied request gets it.
pub fn session_cookie(token: &str, secure: bool) -> String {
    format!(
        "{SESSION_COOKIE}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}{}",
        SESSION_DAYS * 24 * 3600,
        if secure { "; Secure" } else { "" }
    )
}

pub fn clear_cookie(secure: bool) -> String {
    format!(
        "{SESSION_COOKIE}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0{}",
        if secure { "; Secure" } else { "" }
    )
}

/// True when a reverse proxy in front of us says the request arrived over TLS.
/// The proxy overwrites both headers, so a client cannot talk its way in.
#[must_use]
pub fn is_https(headers: &HeaderMap) -> bool {
    let proto = headers
        .get("x-forwarded-proto")
        .and_then(|value| value.to_str().ok())
        .map(|value| value.split(',').next().unwrap_or(value).trim());
    proto.is_some_and(|value| value.eq_ignore_ascii_case("https"))
}

/// The key a session is stored under. The token itself never touches the disk.
#[must_use]
pub fn token_key(token: &str) -> String {
    sendwerk_core::sha256_hex(token.as_bytes())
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
    db.create_session(&token_key(&token), &user.id, expires)
        .map_err(|e| e.to_string())?;
    Ok(token)
}

/// The signed in user, if the request carries a session that has not run out.
pub async fn current_user(db: &Arc<Store>, headers: &HeaderMap) -> Option<User> {
    // Long lived API key first: an automated client usually sends no cookie.
    if crate::apikeys::bearer(headers).is_some() {
        return None;
    }
    let key = token_key(&token_from(headers)?);
    let (user_id, expires_at) = db.session_user(&key).ok()??;
    if expires_at < OffsetDateTime::now_utc().unix_timestamp() {
        let _ = db.delete_session(&key);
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
        if let Some(auth) = parts.extensions.get::<crate::apikeys::AuthenticatedKey>() {
            return Ok(CurrentUser(Some(auth.user.clone())));
        }
        Ok(CurrentUser(current_user(&state.db, &parts.headers).await))
    }
}

// Keep memory-hard work off Tokio's I/O threads. The blocking job owns the
// permit even if the HTTP task is cancelled while Argon2 is running.
async fn password_job<T: Send + 'static>(
    job: impl FnOnce() -> T + Send + 'static,
) -> Result<T, String> {
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    let permit = SLOTS.acquire().await.map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        job()
    })
    .await
    .map_err(|e| e.to_string())
}

pub async fn hash_async(password: &str) -> Result<String, String> {
    let password = password.to_owned();
    password_job(move || hash_password(&password)).await?
}

pub async fn verify_async(password: &str, hash: &str) -> bool {
    let password = password.to_owned();
    let hash = hash.to_owned();
    password_job(move || verify_password(&password, &hash))
        .await
        .unwrap_or(false)
}

pub async fn dummy_async(password: &str) {
    let password = password.to_owned();
    let _ = password_job(move || spend_verify_time(&password)).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_tokens_are_256_bit_hex() {
        let token = new_token();
        assert_eq!(token.len(), 64);
        assert!(token.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_ne!(token, new_token());
    }

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(*name, value.parse().expect("header"));
        }
        map
    }

    /// Ten attempts are allowed, the eleventh is refused with a wait, and a
    /// success clears the count.
    #[test]
    fn the_limiter_counts_down_and_lets_go_after_success() {
        let limiter = LoginLimiter::new();
        for attempt in 1..=LOGIN_LIMIT {
            assert!(
                limiter.check("203.0.113.0/24", 1_000).is_ok(),
                "attempt {attempt} should pass"
            );
        }
        let wait = limiter
            .check("203.0.113.0/24", 1_000)
            .expect_err("eleventh");
        assert!(wait > 0 && wait <= LOGIN_WINDOW_SECONDS, "wait was {wait}");

        limiter.forget("203.0.113.0/24");
        assert!(limiter.check("203.0.113.0/24", 1_010).is_ok());
    }

    #[test]
    fn one_block_does_not_block_another() {
        let limiter = LoginLimiter::new();
        for _ in 0..=LOGIN_LIMIT {
            let _ = limiter.check("203.0.113.0/24", 1_000);
        }
        assert!(limiter.check("198.51.100.0/24", 1_000).is_ok());
    }

    #[test]
    fn the_window_reopens() {
        let limiter = LoginLimiter::new();
        for _ in 0..=LOGIN_LIMIT {
            let _ = limiter.check("203.0.113.0/24", 1_000);
        }
        assert!(
            limiter
                .check("203.0.113.0/24", 1_000 + LOGIN_WINDOW_SECONDS)
                .is_ok()
        );
    }

    /// A rotating IPv6 privacy address must land in the same block, otherwise
    /// every connection gets its own allowance.
    #[test]
    fn rotating_ipv6_addresses_share_one_block() {
        assert_eq!(
            net_block("2001:db8:1:2:aaaa:bbbb:cccc:dddd"),
            net_block("2001:db8:1:2:1111:2222:3333:4444")
        );
        assert_ne!(net_block("2001:db8:1:2::1"), net_block("2001:db8:1:3::1"));
    }

    #[test]
    fn ipv4_is_grouped_by_24_and_mapped_v6_follows() {
        assert_eq!(net_block("203.0.113.7"), net_block("203.0.113.200"));
        assert_ne!(net_block("203.0.113.7"), net_block("203.0.114.7"));
        assert_eq!(net_block("::ffff:203.0.113.7"), net_block("203.0.113.7"));
    }

    /// The proxy overwrites `X-Real-IP`; the first `X-Forwarded-For` value is
    /// whatever the client sent, so it must not win.
    #[test]
    fn the_real_address_wins_over_a_spoofed_forwarded_for() {
        let map = headers(&[
            ("x-real-ip", "203.0.113.7"),
            ("x-forwarded-for", "1.2.3.4, 203.0.113.7"),
        ]);
        assert_eq!(client_ip(&map).as_deref(), Some("203.0.113.7"));

        let map = headers(&[("x-forwarded-for", "1.2.3.4, 203.0.113.7")]);
        assert_eq!(client_ip(&map).as_deref(), Some("203.0.113.7"));
    }

    #[test]
    fn the_block_comes_from_the_socket_when_the_proxy_is_not_trusted() {
        let spoofed = headers(&[("x-real-ip", "1.2.3.4")]);
        let peer = Some("203.0.113.9".parse().expect("ip"));
        // A public address is the client itself: its header is not believed,
        // whatever the setting says.
        assert_eq!(client_block(&spoofed, peer, true), "203.0.113.0/24");
        assert_eq!(client_block(&spoofed, peer, false), "203.0.113.0/24");
        // A proxy on this machine or in a private network is believed.
        for proxy in [
            "127.0.0.1",
            "10.0.0.5",
            "172.18.0.2",
            "192.168.1.1",
            "::1",
            "fd00::2",
        ] {
            let ip: std::net::IpAddr = proxy.parse().expect("ip");
            let proxy = Some(ip);
            assert_eq!(
                client_block(&spoofed, proxy, true),
                "1.2.3.0/24",
                "{proxy:?}"
            );
            assert_eq!(
                client_block(&spoofed, proxy, false),
                net_block(&ip.to_string())
            );
        }
        assert_eq!(client_block(&HeaderMap::new(), None, false), "unknown");
        assert_eq!(
            client_block(&HeaderMap::new(), peer, true),
            "203.0.113.0/24"
        );
    }

    #[test]
    fn secrets_compare_equal_only_when_they_are_equal() {
        assert!(ct_eq("abc", "abc"));
        assert!(!ct_eq("abc", "abd"));
        assert!(!ct_eq("abc", "abcd"));
        assert!(!ct_eq("", "a"));
    }

    #[test]
    fn the_access_cookie_does_not_hold_the_code() {
        let token = access_token("key", "open sesame", 1_000);
        assert!(!token.contains("sesame"));
        assert_ne!(token, access_token("key", "open sesame!", 1_000));
        assert_ne!(token, access_token("other key", "open sesame", 1_000));
    }

    #[test]
    fn an_access_token_is_valid_for_its_code_key_and_time_only() {
        let token = access_token("key", "code", 1_000);
        assert!(access_token_valid("key", "code", &token, 1_000));
        assert!(access_token_valid(
            "key",
            "code",
            &token,
            1_000 + ACCESS_TTL_SECONDS
        ));
        assert!(!access_token_valid(
            "key",
            "code",
            &token,
            1_001 + ACCESS_TTL_SECONDS
        ));
        assert!(!access_token_valid("other", "code", &token, 1_000));
        assert!(!access_token_valid("key", "changed", &token, 1_000));
        assert!(!access_token_valid("key", "code", "1000.deadbeef", 1_000));
        assert!(!access_token_valid("key", "code", "not-a-token", 1_000));
        // A token from the future is not believed either.
        let future = access_token("key", "code", 9_999);
        assert!(!access_token_valid("key", "code", &future, 1_000));
    }

    #[test]
    fn a_custom_window_counts_on_its_own_terms() {
        let limiter = LoginLimiter::new();
        for _ in 0..3 {
            assert!(limiter.check_with("a", 100, 3, 60).is_ok());
        }
        assert!(limiter.check_with("a", 100, 3, 60).is_err());
        assert!(limiter.check_with("a", 160, 3, 60).is_ok());
    }

    #[test]
    fn a_session_is_stored_under_its_hash() {
        assert_ne!(token_key("abc"), "abc");
        assert_eq!(token_key("abc").len(), 64);
        assert_eq!(token_key("abc"), token_key("abc"));
    }

    #[test]
    fn the_secure_flag_follows_the_proxy_header() {
        assert!(is_https(&headers(&[("x-forwarded-proto", "https")])));
        assert!(!is_https(&headers(&[("x-forwarded-proto", "http")])));
        assert!(!is_https(&HeaderMap::new()));
        assert!(session_cookie("t", true).ends_with("; Secure"));
        assert!(!session_cookie("t", false).contains("Secure"));
    }
}
