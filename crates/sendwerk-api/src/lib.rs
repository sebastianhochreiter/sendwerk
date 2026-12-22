//! HTTP surface.
//!
//! The routes and their payloads follow the FileSender REST API closely enough
//! that an existing client can be pointed at this server: create a transfer,
//! add files, PUT every chunk, then call `complete`. Three behaviours differ
//! from 3.16 on purpose, and all three come from bugs this project started
//! against:
//!
//! * a premature `complete` answers 409 with the files that still miss chunks,
//!   and the transfer stays uploadable, instead of failing with a 500 (#2951)
//! * a chunk whose length does not match the grid is refused before it is
//!   stored, not discovered after the upload (#2893)
//! * expiry is applied on read, so a transfer that ran out cannot be
//!   downloaded even if nothing has swept the table

use axum::Form;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use sendwerk_core::{
    ChunkError, DownloadPolicy, FileId, Transfer, TransferError, TransferId, TransferState,
    Validity, ValidityError,
};
use sendwerk_db::{DbError, ModifyError, Store, TransferRepository, User, VoucherRepository};
use sendwerk_storage::{ChunkStore, FileSystemChunked, S3Chunked, StoreError};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;
use time::OffsetDateTime;

mod abuse;
mod apikeys;
mod auth;
mod handover;
mod hook;
mod mail;
mod mail_admin;
mod news;
mod oidc;
mod organizations;
mod receipt;
mod requests;
#[cfg(feature = "saml")]
mod saml;
#[cfg(not(feature = "saml"))]
#[path = "saml_disabled.rs"]
mod saml;
mod scan;
mod sweep;
mod ui;
mod vouchers;
mod zip;

/// Named operating profile of an instance. It makes the encryption/scanning
/// trade explicit instead of leaving it to a pile of environment variables.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    /// Virus scanner on, browser encryption off: maximum malware safety.
    ScanFirst,
    /// Browser encryption on, scanner off: maximum confidentiality.
    E2eeFirst,
    /// Neutral default: scan when a scanner is configured, otherwise allow
    /// (E2EE by default) as before.
    Standard,
}

impl Profile {
    fn from_env(scanner: bool) -> Self {
        match std::env::var("SENDWERK_PROFILE")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "scan-first" | "scan" => Self::ScanFirst,
            "e2ee-first" | "e2ee" => Self::E2eeFirst,
            "standard" => Self::Standard,
            _ => {
                if scanner {
                    Self::ScanFirst
                } else {
                    Self::Standard
                }
            }
        }
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ScanFirst => "scan-first",
            Self::E2eeFirst => "e2ee-first",
            Self::Standard => "standard",
        }
    }
}

type UploadLocks = HashMap<TransferId, std::sync::Weak<tokio::sync::RwLock<()>>>;

#[derive(Clone)]
pub struct AppState {
    db: Arc<Store>,
    transfers: Arc<dyn TransferRepository>,
    store: Arc<dyn ChunkStore>,
    access_code: Option<String>,
    chunk_size: u64,
    mailer: Option<mail::MailerConfig>,
    /// Address of a clamd, when the instance was told to scan uploads.
    scanner: Option<String>,
    /// An encrypted transfer never reaches the scanner. It stays off while a
    /// scanner is configured unless the operator explicitly accepts that.
    allow_unscanned_encrypted: bool,
    auth_required: bool,
    oidc: Option<oidc::Config>,
    saml: bool,
    saml_state: Option<Arc<saml::SamlState>>,
    /// Operating profile: scan-first, e2ee-first or standard.
    profile: Profile,
    /// Ed25519 key that signs handover receipts.
    receipt_key: Arc<receipt::ReceiptKey>,
    resume_tickets: Arc<std::sync::Mutex<HashMap<String, ResumeTicket>>>,
    /// How many chunks may be read from storage at the same time. Without
    /// this, one download per connection would each hold a chunk and a burst
    /// of downloads would multiply straight into memory use.
    read_slots: Arc<tokio::sync::Semaphore>,
    // Separate speculative reads from demand reads. A slow client may fill
    // this queue but must never prevent another stream from making progress.
    prefetch_slots: Arc<tokio::sync::Semaphore>,
    /// Addresses that asked for the newsletter, with the minute they did.
    news_seen: Arc<std::sync::Mutex<std::collections::HashMap<String, (u32, i64)>>>,
    /// The public address of this instance, with the path prefix it runs under.
    /// The newsletter pages link home from here instead of from `/`, which is
    /// wrong behind a prefix.
    base_url: String,
    /// Sign in attempts per network, in memory and per process. A restart
    /// forgives everyone, which is the right trade for a brute force brake.
    login_limit: Arc<auth::LoginLimiter>,
    /// Deckel fuer oeffentliche Anfragen: Gesamtkontingent und Drossel je Netzbereich.
    request_cap: u64,
    /// Limits that apply to this instance, not to an account: a demo has no
    /// accounts, and an open door still needs a maximum.
    max_files: usize,
    max_transfer_bytes: u64,
    /// Demo mode: one day, no mail, everything is temporary and says so.
    demo: bool,
    /// Wie oft und wie viel ein Netzbereich in einer Stunde hochladen darf.
    /// Die Dateianfrage hat das laengst; der normale Weg hatte es nicht, und
    /// damit war eine offene Instanz eine offene Leitung. Die Zahlen gelten fuer
    /// beide Wege, weil das Limit am Netz haengt und nicht am Formular.
    upload_begins: u32,
    upload_bytes: u64,
    upload_limit: Arc<requests::UploadLimiter>,
    /// Whether `X-Real-IP` and `X-Forwarded-For` say who is calling. True behind
    /// a reverse proxy, which is how this is meant to run; an instance that
    /// faces the internet itself sets `SENDWERK_TRUST_PROXY=0` and counts by the
    /// address of the connection.
    trust_proxy: bool,
    /// Attempts at a link password, per network block and transfer.
    /// Key of the access cookie. Random per process.
    access_secret: Arc<str>,
    unlock_limit: Arc<auth::LoginLimiter>,
    /// Entries and resends of the emailed one-time code, per network block.
    code_limit: Arc<auth::LoginLimiter>,
    /// Newsletter requests per network block, whatever the address in the form.
    news_block_limit: Arc<auth::LoginLimiter>,
    /// Transfers that are being completed right now (the scan can take a while).
    /// They take no more chunks in that time.
    completing: Arc<std::sync::Mutex<std::collections::HashSet<TransferId>>>,
    upload_locks: Arc<std::sync::Mutex<UploadLocks>>,
    chunk_writes: Arc<[tokio::sync::Mutex<()>; 64]>,
    maintenance_file: Option<std::path::PathBuf>,
}

impl AppState {
    pub fn new(
        store: Arc<dyn ChunkStore>,
        db: Arc<Store>,
        access_code: Option<String>,
        chunk_size: u64,
        mailer: Option<mail::MailerConfig>,
        auth_required: bool,
    ) -> Self {
        let demo_flag = matches!(
            std::env::var("SENDWERK_DEMO").as_deref(),
            Ok("1" | "true" | "yes")
        );
        let scanner = scan::from_env();
        let profile = Profile::from_env(scanner.is_some());
        // e2ee-first switches the scanner off on purpose: a scanner needs the
        // plaintext, and this profile chose confidentiality over scanning.
        let scanner = if profile == Profile::E2eeFirst {
            None
        } else {
            scanner
        };
        let receipt_key =
            Arc::new(receipt::ReceiptKey::load_or_create(&db).expect("receipt signing key"));
        let base_url = std::env::var("SENDWERK_BASE_URL")
            .unwrap_or_default()
            .trim_end_matches('/')
            .to_string();
        let saml_state = saml::SamlState::from_env(&base_url).map(Arc::new);
        hook::configure(&db);
        Self {
            transfers: Arc::clone(&db) as Arc<dyn TransferRepository>,
            db,
            store,
            access_code,
            chunk_size,
            mailer: if demo_flag { None } else { mailer },
            scanner,
            profile,
            receipt_key,
            resume_tickets: Arc::new(std::sync::Mutex::new(HashMap::new())),
            allow_unscanned_encrypted: matches!(
                std::env::var("SENDWERK_ALLOW_UNSCANNED_ENCRYPTED").as_deref(),
                Ok("1" | "true" | "yes")
            ),
            auth_required,
            oidc: oidc::Config::from_env(&std::env::var("SENDWERK_BASE_URL").unwrap_or_default()),
            saml: saml_state.is_some(),
            saml_state,
            news_seen: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            base_url,
            login_limit: Arc::new(auth::LoginLimiter::new()),
            max_files: std::env::var("SENDWERK_MAX_FILES")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(0),
            max_transfer_bytes: std::env::var("SENDWERK_MAX_TRANSFER_BYTES")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(0),
            demo: matches!(
                std::env::var("SENDWERK_DEMO").as_deref(),
                Ok("1" | "true" | "yes")
            ),
            upload_begins: std::env::var("SENDWERK_UPLOADS_PER_HOUR")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(if demo_flag { 12 } else { 60 }),
            upload_bytes: std::env::var("SENDWERK_UPLOAD_BYTES_PER_HOUR")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(if demo_flag {
                    300 * 1024 * 1024
                } else {
                    2 * 1024 * 1024 * 1024
                }),
            request_cap: std::env::var("SENDWERK_REQUEST_MAX_BYTES")
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .unwrap_or(5 * 1024 * 1024 * 1024),
            upload_limit: Arc::new(requests::UploadLimiter::new()),
            trust_proxy: !matches!(
                std::env::var("SENDWERK_TRUST_PROXY").as_deref(),
                Ok("0" | "false" | "no")
            ),
            access_secret: format!(
                "{}{}",
                uuid::Uuid::new_v4().simple(),
                uuid::Uuid::new_v4().simple()
            )
            .into(),
            unlock_limit: Arc::new(auth::LoginLimiter::new()),
            code_limit: Arc::new(auth::LoginLimiter::new()),
            news_block_limit: Arc::new(auth::LoginLimiter::new()),
            completing: Arc::new(std::sync::Mutex::new(std::collections::HashSet::new())),
            upload_locks: Arc::new(std::sync::Mutex::new(HashMap::new())),
            chunk_writes: Arc::new(std::array::from_fn(|_| tokio::sync::Mutex::new(()))),
            maintenance_file: maintenance_file_from_env(),
            prefetch_slots: Arc::new(tokio::sync::Semaphore::new(DOWNLOAD_PREFETCH)),
            read_slots: Arc::new(tokio::sync::Semaphore::new(
                std::env::var("SENDWERK_READ_SLOTS")
                    .ok()
                    .and_then(|value| value.parse::<usize>().ok())
                    .filter(|value| *value > 0)
                    .unwrap_or(8),
            )),
        }
    }

    /// Three subscription attempts per address per hour, counted in memory.
    fn note_subscribe(&self, email: &str) -> bool {
        let now = OffsetDateTime::now_utc().unix_timestamp();
        let mut seen = match self.news_seen.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        // Addresses are free to invent, so the table must not grow with them.
        if seen.len() > 10_000 {
            seen.retain(|_, (_, start)| now - *start <= 3600);
        }
        let entry = seen.entry(email.to_string()).or_insert((0, now));
        if now - entry.1 > 3600 {
            *entry = (1, now);
            return true;
        }
        entry.0 += 1;
        entry.0 <= 3
    }

    fn maintenance_active(&self) -> bool {
        self.maintenance_file
            .as_ref()
            .is_some_and(|path| path.exists())
    }

    /// Without a configured code every request is allowed, which is what a test
    /// instance behind a private network wants. With a code, writes need either
    /// the cookie or the `code` query parameter.
    fn is_authorized(&self, headers: &HeaderMap, query: Option<&str>) -> bool {
        let Some(expected) = self.access_code.as_deref() else {
            return true;
        };
        let now = OffsetDateTime::now_utc().unix_timestamp();
        if let Some(cookies) = headers.get(header::COOKIE).and_then(|v| v.to_str().ok()) {
            for cookie in cookies.split(';') {
                let cookie = cookie.trim();
                if let Some(value) = cookie.strip_prefix("sendwerk_access=")
                    && auth::access_token_valid(&self.access_secret, expected, value, now)
                {
                    return true;
                }
            }
        }
        query.is_some_and(|value| auth::ct_eq(value, expected))
    }

    /// Whether browser encryption is allowed under the active profile.
    fn encryption_allowed(&self) -> bool {
        match self.profile {
            Profile::ScanFirst => false,
            Profile::E2eeFirst => true,
            Profile::Standard => self.scanner.is_none() || self.allow_unscanned_encrypted,
        }
    }

    /// Builds and signs the receipt for a completed transfer and stores it.
    fn sign_receipt_for(
        &self,
        transfer: &sendwerk_core::Transfer,
        scan: &str,
    ) -> Result<String, ApiError> {
        let completed_at = OffsetDateTime::now_utc().unix_timestamp();
        let receipt = receipt::receipt_object(transfer, completed_at, self.profile.as_str(), scan);
        receipt::signed_envelope(&self.receipt_key, &receipt)
            .map_err(|_| ApiError::BadRequest("the receipt could not be signed"))
    }

    fn upload_lock(&self, id: TransferId) -> Arc<tokio::sync::RwLock<()>> {
        let mut locks = self
            .upload_locks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(lock) = locks.get(&id).and_then(std::sync::Weak::upgrade) {
            return lock;
        }
        locks.retain(|_, lock| lock.strong_count() > 0);
        let lock = Arc::new(tokio::sync::RwLock::new(()));
        locks.insert(id, Arc::downgrade(&lock));
        lock
    }

    fn is_completing(&self, id: TransferId) -> bool {
        self.completing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&id)
    }

    /// Marks a transfer as being completed. `None` when another request is
    /// already doing it. The mark goes when the guard is dropped.
    fn begin_completing(&self, id: TransferId) -> Option<CompletingGuard> {
        let inserted = self
            .completing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id);
        inserted.then(|| CompletingGuard {
            set: Arc::clone(&self.completing),
            id,
        })
    }

    /// Where a request is counted: by the proxy header or by the connection.
    fn block_of(&self, headers: &HeaderMap, peer: Option<std::net::IpAddr>) -> String {
        auth::client_block(headers, peer, self.trust_proxy)
    }
}

fn maintenance_file_from_env() -> Option<std::path::PathBuf> {
    std::env::var_os("SENDWERK_UPDATE_MAINTENANCE_FILE")
        .or_else(|| std::env::var_os("SENDWERK_MAINTENANCE_FILE"))
        .map(std::path::PathBuf::from)
}

struct CompletingGuard {
    set: Arc<std::sync::Mutex<std::collections::HashSet<TransferId>>>,
    id: TransferId,
}

impl Drop for CompletingGuard {
    fn drop(&mut self) {
        self.set
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.id);
    }
}

/// Sign-in is required unless the operator switched it off with `0`, `false`
/// or `no`.
fn auth_required_from_env() -> bool {
    std::env::var("SENDWERK_AUTH_REQUIRED").map_or(true, |value| {
        !(value == "0" || value.eq_ignore_ascii_case("false") || value.eq_ignore_ascii_case("no"))
    })
}

/// The cookie that remembers a correct access code. It carries a digest of the
/// code, not the code.
fn access_cookie(state: &AppState, code: &str, secure: bool) -> String {
    let issued = OffsetDateTime::now_utc().unix_timestamp();
    format!(
        "sendwerk_access={}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}{}",
        auth::access_token(&state.access_secret, code, issued),
        auth::ACCESS_TTL_SECONDS,
        if secure { "; Secure" } else { "" }
    )
}

async fn require_access(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let from_query = request
        .uri()
        .query()
        .and_then(|query| query.split('&').find_map(|pair| pair.strip_prefix("code=")));
    if request
        .extensions()
        .get::<apikeys::AuthenticatedKey>()
        .is_some()
        || state.is_authorized(request.headers(), from_query)
        || vouchers::access_allowed(&state, request.headers())
    {
        return next.run(request).await;
    }
    // A wrong code in the query string is a guess like any other, so it counts
    // against the same limit as the form. Without this the API was an unlimited
    // oracle for the access code.
    if from_query.is_some() {
        let peer = request
            .extensions()
            .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
            .map(|info| info.0.ip());
        let block = state.block_of(request.headers(), peer);
        let now = OffsetDateTime::now_utc().unix_timestamp();
        if let Err(wait) = state.login_limit.check(&block, now) {
            let mut response = (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({ "error": "too_many_attempts", "message": "too many wrong codes, try later" })),
            )
                .into_response();
            if let Ok(value) = wait.to_string().parse() {
                response.headers_mut().insert(header::RETRY_AFTER, value);
            }
            return response;
        }
    }
    {
        (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "access_code_required", "message": "this instance needs an access code" })),
        )
            .into_response()
    }
}

fn lang_of(headers: &HeaderMap, query: &HashMap<String, String>) -> String {
    if let Some(value) = query.get("lang")
        && (value == "de" || value == "en")
    {
        return value.clone();
    }
    if let Some(cookies) = headers.get(header::COOKIE).and_then(|v| v.to_str().ok()) {
        for cookie in cookies.split(';') {
            let cookie = cookie.trim();
            if let Some(value) = cookie.strip_prefix("sendwerk_lang=")
                && (value == "de" || value == "en")
            {
                return value.to_string();
            }
        }
    }
    "de".to_string()
}

fn with_lang_cookie(mut response: Response, lang: &str, headers: &HeaderMap) -> Response {
    let wanted = headers
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|cookies| cookies.contains(&format!("sendwerk_lang={lang}")));
    if !wanted
        && let Ok(value) =
            format!("sendwerk_lang={lang}; Path=/; SameSite=Lax; Max-Age=31536000").parse()
    {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    response
}

async fn index(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let lang = lang_of(&headers, &query);
    let copy = ui::copy_for(&lang);

    let current = auth::current_user(&state.db, &headers).await;
    // A voucher link is its own invitation, so a guest does not need the
    // instance access code to use it. The voucher route is still checked in
    // create_transfer and in the write middleware.
    if current.is_none()
        && let Some(voucher) = vouchers::active_from_headers(&state, &headers)
    {
        let page = vouchers::upload_page(&voucher, &copy);
        return with_lang_cookie(Html(page).into_response(), &lang, &headers);
    }

    let provided = query.get("code").map(String::as_str);
    if !state.is_authorized(&headers, provided) {
        return with_lang_cookie(html(ui::login_page(&copy)), &lang, &headers);
    }
    // A code in the address (an old bookmark, a script) becomes the cookie and
    // leaves the URL at once, so it does not stay in history, logs or the
    // Referer of the next page.
    if let (Some(entered), Some(code)) = (provided, state.access_code.as_deref())
        && auth::ct_eq(entered, code)
    {
        return redirect_with_cookie(
            &format!("{}/", prefix_of(&headers)),
            &access_cookie(&state, code, auth::is_https(&headers)),
        );
    }
    if state.auth_required && current.is_none() {
        return redirect_with_cookie(&format!("{}/login", prefix_of(&headers)), "");
    }

    let page = if query.contains_key("organization") || query.contains_key("team") {
        match organizations::scope_for_create(
            &state,
            current.as_ref(),
            query.get("organization").cloned(),
            query.get("team").cloned(),
        ) {
            Ok(Some((scope, policy))) => {
                let Ok(Some(org)) = state.db.organization(&scope.organization_id) else {
                    return ApiError::Forbidden.into_response();
                };
                let name = match scope.team_id.as_ref().and_then(|id| org.teams.get(id)) {
                    Some(team) => format!("{} · {}", org.name, team.name),
                    None => org.name,
                };
                ui::organization_upload_page(&copy, &name, policy.max_transfer_days, &scope)
            }
            Err(error) => return error.into_response(),
            Ok(None) => return ApiError::Forbidden.into_response(),
        }
    } else if current.is_some() {
        ui::upload_page(&copy)
    } else {
        ui::open_upload_page(&copy)
    };
    with_lang_cookie(Html(page).into_response(), &lang, &headers)
}

#[derive(Deserialize)]
struct AccessForm {
    code: String,
}

/// POST /access: the code goes in the body, not in the address.
async fn access_submit(
    State(state): State<AppState>,
    auth::Peer(peer): auth::Peer,
    headers: HeaderMap,
    Form(form): Form<AccessForm>,
) -> Response {
    let lang = lang_of(&headers, &HashMap::new());
    let copy = ui::copy_for(&lang);
    let prefix = prefix_of(&headers);
    let Some(expected) = state.access_code.as_deref() else {
        return redirect_with_cookie(&format!("{prefix}/"), "");
    };
    let block = state.block_of(&headers, peer);
    if let Err(wait) = state
        .login_limit
        .check(&block, OffsetDateTime::now_utc().unix_timestamp())
    {
        let text = copy
            .err_too_many
            .replace("{n}", &((wait + 59) / 60).to_string());
        let mut response = html(ui::error_page(&copy, copy.provider_title, &text));
        *response.status_mut() = StatusCode::TOO_MANY_REQUESTS;
        if let Ok(value) = wait.to_string().parse() {
            response.headers_mut().insert(header::RETRY_AFTER, value);
        }
        return response;
    }
    if auth::ct_eq(form.code.trim(), expected) {
        state.login_limit.forget(&block);
        return redirect_with_cookie(
            &format!("{prefix}/"),
            &access_cookie(&state, expected, auth::is_https(&headers)),
        );
    }
    let mut response = html(ui::login_page(&copy));
    *response.status_mut() = StatusCode::UNAUTHORIZED;
    response
}

/// The page a recipient opens. It carries no secrets, so it works without the
/// access code the sender needed.
async fn transfer_page(
    State(state): State<AppState>,
    Path(id): Path<TransferId>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let lang = lang_of(&headers, &query);
    let copy = ui::copy_for(&lang);

    let transfer = match state.transfers.get(id) {
        Ok(Some(transfer)) => transfer,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                with_lang_cookie(
                    html(ui::error_page(
                        &copy,
                        copy.download_title,
                        copy.popup_missing,
                    )),
                    &lang,
                    &headers,
                ),
            )
                .into_response();
        }
        Err(error) => {
            tracing::warn!(%error, "transfer lookup failed");
            return (StatusCode::INTERNAL_SERVER_ERROR, "storage error").into_response();
        }
    };

    if transfer.organization().is_some()
        && transfer.state() == TransferState::Uploading
        && !auth::current_user(&state.db, &headers)
            .await
            .as_ref()
            .is_some_and(|user| organizations::can_read(&state, user, &transfer))
    {
        return ApiError::Forbidden.into_response();
    }

    // A recipient link carries its token as ?g=... once; the page turns it
    // into a cookie so download and archive links work without the parameter.
    if let Some(token) = query.get("g") {
        let Some(grant) = transfer.grant_by_token(token) else {
            return ApiError::Locked.into_response();
        };
        let max_age = (transfer.expires_at() - OffsetDateTime::now_utc()).whole_seconds();
        if grant.revoked_at.is_some() || max_age <= 0 {
            return StatusCode::GONE.into_response();
        }
        let cookie = grant_cookie_header(id, token, max_age, auth::is_https(&headers));
        return redirect_with_cookie(&format!("{}/t/{id}/", prefix_of(&headers)), &cookie);
    }

    if !transfer.grants().is_empty() && grant_from_headers(&headers, &transfer).is_none() {
        return ApiError::Locked.into_response();
    }

    if grant_from_headers(&headers, &transfer).is_some_and(|grant| grant.revoked_at.is_some()) {
        return StatusCode::GONE.into_response();
    }
    if !link_unlocked(&headers, &transfer) {
        let page = if transfer.has_code() {
            ui::code_entry_page(&copy, &prefix_of(&headers), None, false)
        } else {
            ui::lock_page(&copy, &prefix_of(&headers), id.as_ref(), false)
        };
        return (
            StatusCode::UNAUTHORIZED,
            with_lang_cookie(html(page), &lang, &headers),
        )
            .into_response();
    }

    let now = OffsetDateTime::now_utc();
    let expired = matches!(transfer.state(), sendwerk_core::TransferState::Expired)
        || now >= transfer.expires_at();
    let closed = matches!(transfer.state(), sendwerk_core::TransferState::Closed);
    let limit_reached = !transfer.policy().allows(transfer.downloads())
        || (!closed && !matches!(transfer.state(), sendwerk_core::TransferState::Available));

    let lead = transfer
        .description()
        .map_or_else(|| copy.download_lead.to_string(), str::to_string);

    // Ein geschlossener Link zeigt keine Dateien: sonst stuende eine Liste da,
    // die kein Download mehr bedient.
    let files: Vec<ui::DownloadFile> = transfer
        .files()
        .iter()
        .map(|file| {
            let kind = content_type_for(file.name());
            // A link with a download limit shows nothing inline: a look at the
            // whole file is the download, and it would not be counted.
            let showable = kind != "application/octet-stream"
                && transfer.policy().max_downloads() == 0
                && grant_from_headers(&headers, &transfer)
                    .is_none_or(|grant| grant.effective_max(transfer.policy()) == 0);
            ui::DownloadFile {
                name: file.name().to_string(),
                size_label: human_size(file.size()),
                bytes: file.size(),
                sha256: file.sha256().map(str::to_string),
                href: format!("{}/download/{id}/{}", prefix_of(&headers), file.id()),
                view_href: showable
                    .then(|| format!("{}/t/{id}/view/{}", prefix_of(&headers), file.id())),
                is_image: kind.starts_with("image/") && kind != "image/svg+xml",
            }
        })
        .filter(|_| !closed)
        .collect();

    let expires = transfer.expires_at();
    let date = if copy.lang == "en" {
        format!(
            "{} {} {}",
            expires.day(),
            month_en(expires.month()),
            expires.year()
        )
    } else {
        format!(
            "{:02}.{:02}.{}",
            expires.day(),
            u8::from(expires.month()),
            expires.year()
        )
    };
    let downloads = if transfer.policy().max_downloads() == 0 {
        format!("{}", transfer.downloads())
    } else {
        format!(
            "{} / {}",
            transfer.downloads(),
            transfer.policy().max_downloads()
        )
    };
    let meta = format!(
        "{}: {} · {}: {}",
        copy.valid_until, date, copy.downloads, downloads
    );

    let notice = if closed {
        Some(copy.popup_closed)
    } else if expired {
        Some(copy.popup_expired)
    } else if limit_reached {
        Some(copy.popup_limit)
    } else {
        None
    };

    let finish = |page: String| with_lang_cookie(html(page), &lang, &headers);
    if transfer.is_encrypted() {
        let id_text = id.to_string();
        let page = ui::encrypted_download_page(
            &copy,
            copy.download_title,
            &lead,
            &files,
            &meta,
            notice,
            &id_text,
        );
        return finish(page);
    }
    let page = ui::download_page(
        &copy,
        copy.download_title,
        &lead,
        &files,
        &format!("{}/t/{id}/zip", prefix_of(&headers)),
        &meta,
        notice,
    );
    finish(page)
}

/// Die Beschreibung der API, mitgeliefert statt irgendwo gehostet. Sie liegt als
/// Datei im Binary, weil sie sich mit dem Code aendern soll und nicht daneben.
async fn openapi() -> Response {
    (
        [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
        include_str!("../openapi.json"),
    )
        .into_response()
}

/// Ein Pfad unter dem Prefix, unter dem die Instanz haengt.
fn prefixed(headers: &HeaderMap, path: &str) -> String {
    format!("{}{path}", prefix_of(headers))
}

/// Warum eine Anmeldung nicht geklappt hat, in der Sprache der Seite und ohne
/// Interna. Der Grund fuer den Betrieb steht im Log, nicht auf dem Schirm.
fn oidc_failure_page(lang: &str, kind: &str, detail: &str) -> String {
    let copy = ui::copy_for(lang);
    let text = if copy.lang == "de" {
        format!(
            "Die Anmeldung über den Identitätsanbieter hat nicht geklappt. Bitte versuchen Sie es noch einmal oder melden Sie sich mit Passwort an.\n\nStelle: {kind}"
        )
    } else {
        format!(
            "Signing in through the identity provider did not work. Try again, or sign in with a password.\n\nStep: {kind}"
        )
    };
    let _ = detail; // steht im Log, nicht auf dem Schirm
    ui::error_page(&copy, copy.provider_title, &text)
}

fn oidc_unverified_text(email: &str) -> String {
    format!("{email} is not confirmed by the provider, so it is not taken as proof")
}

fn prefix_of(headers: &HeaderMap) -> String {
    let prefix = headers
        .get("x-forwarded-prefix")
        .and_then(|value| value.to_str().ok())
        .map(|value| value.trim_end_matches('/').to_string())
        .unwrap_or_default();
    // The prefix lands in attributes and in `Location`. A proxy that passes the
    // client's header through would otherwise let anyone write `"><script>` or
    // `//evil.example` there, so only plain path segments count.
    let plain = prefix.split('/').skip(1).all(|part| {
        !part.is_empty()
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    });
    if prefix.is_empty() || (prefix.starts_with('/') && plain && !prefix.contains("..")) {
        prefix
    } else {
        String::new()
    }
}

/// Cookie eines entsperrten Links. Der Wert haengt an Transfer und Hash, gilt
/// also nur fuer diesen einen Transfer.
const SHARE_COOKIE: &str = "sendwerk_share";

fn share_value(id: TransferId, hash: &str) -> String {
    sendwerk_core::sha256_hex(format!("{id}:{hash}").as_bytes())
}

fn share_cookie_matches(headers: &HeaderMap, id: TransferId, hash: &str) -> bool {
    let wanted = share_value(id, hash);
    headers
        .get(header::COOKIE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|cookies| {
            cookies.split(';').any(|cookie| {
                cookie
                    .trim()
                    .strip_prefix(SHARE_COOKIE)
                    .and_then(|rest| rest.strip_prefix('='))
                    .is_some_and(|value| value == wanted)
            })
        })
}

fn share_cookie_header(id: TransferId, hash: &str, max_age: i64, secure: bool) -> String {
    format!(
        "{SHARE_COOKIE}={}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}{}",
        share_value(id, hash),
        max_age.max(0),
        if secure { "; Secure" } else { "" }
    )
}

/// Per-recipient linkage cookie. It carries a digest of transfer id and token,
/// so only this one recipient link of this one transfer matches.
pub(crate) const GRANT_COOKIE: &str = "sendwerk_grant";

fn grant_value(id: TransferId, token: &str) -> String {
    sendwerk_core::sha256_hex(format!("{id}:grant:{token}").as_bytes())
}

fn grant_cookie_matches(headers: &HeaderMap, id: TransferId, token: &str) -> bool {
    let wanted = grant_value(id, token);
    headers
        .get(header::COOKIE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|cookies| {
            cookies.split(';').any(|cookie| {
                cookie
                    .trim()
                    .strip_prefix(GRANT_COOKIE)
                    .and_then(|rest| rest.strip_prefix('='))
                    .is_some_and(|value| value == wanted)
            })
        })
}

fn grant_cookie_header(id: TransferId, token: &str, max_age: i64, secure: bool) -> String {
    format!(
        "{GRANT_COOKIE}={}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}{}",
        grant_value(id, token),
        max_age.max(0),
        if secure { "; Secure" } else { "" }
    )
}

/// The grant that belongs to this browser, if it carries one. Revoked grants
/// are returned too so the caller can answer with a clear refusal instead of
/// falling through to the general link.
pub(crate) fn grant_from_headers(
    headers: &HeaderMap,
    transfer: &sendwerk_core::Transfer,
) -> Option<sendwerk_core::RecipientGrant> {
    transfer
        .grants()
        .iter()
        .find(|grant| grant_cookie_matches(headers, transfer.id(), &grant.token))
        .cloned()
}

/// Password or code and, when configured, an individual recipient grant are required.
fn link_unlocked(headers: &HeaderMap, transfer: &sendwerk_core::Transfer) -> bool {
    share_unlocked(headers, transfer)
        && (transfer.grants().is_empty() || grant_from_headers(headers, transfer).is_some())
}

/// A transfer with a mailed one-time code never opens from the link alone:
/// the cookie derived from the code hash is the only way in, exactly like a
/// password, except that the code itself is spent once it was entered.
fn share_unlocked(headers: &HeaderMap, transfer: &sendwerk_core::Transfer) -> bool {
    if transfer.has_code() {
        return transfer
            .code_hash()
            .is_some_and(|hash| share_cookie_matches(headers, transfer.id(), hash));
    }
    match transfer.password_hash() {
        None => true,
        Some(hash) => share_cookie_matches(headers, transfer.id(), hash),
    }
}

#[derive(Deserialize)]
struct UnlockForm {
    password: String,
}

/// POST /t/{id}/unlock: das Passwort vor dem Link.
async fn unlock_transfer(
    State(state): State<AppState>,
    Path(id): Path<TransferId>,
    auth::Peer(peer): auth::Peer,
    headers: HeaderMap,
    Form(form): Form<UnlockForm>,
) -> Response {
    use axum::response::IntoResponse as _;
    let lang = lang_of(&headers, &HashMap::new());
    let copy = ui::copy_for(&lang);
    let prefix = prefix_of(&headers);
    // A link password can be as short as four characters, so guessing it has to
    // be slow: ten tries per network and transfer in a quarter of an hour.
    let key = format!("{}|{id}", state.block_of(&headers, peer));
    if let Err(wait) = state.unlock_limit.check_with(
        &key,
        OffsetDateTime::now_utc().unix_timestamp(),
        auth::LOGIN_LIMIT,
        auth::LOGIN_WINDOW_SECONDS,
    ) {
        let mut response = html(ui::error_page(
            &copy,
            copy.download_title,
            &copy
                .err_too_many
                .replace("{n}", &((wait + 59) / 60).to_string()),
        ));
        *response.status_mut() = StatusCode::TOO_MANY_REQUESTS;
        if let Ok(value) = wait.to_string().parse() {
            response.headers_mut().insert(header::RETRY_AFTER, value);
        }
        return response;
    }
    let Ok(Some(transfer)) = state.transfers.get(id) else {
        return (
            StatusCode::NOT_FOUND,
            html(ui::error_page(
                &copy,
                copy.download_title,
                copy.popup_missing,
            )),
        )
            .into_response();
    };
    let Some(hash) = transfer.password_hash() else {
        return axum::response::Redirect::to(&format!("{prefix}/t/{id}/")).into_response();
    };
    if !auth::verify_async(&form.password, hash).await {
        return (
            StatusCode::UNAUTHORIZED,
            html(ui::lock_page(&copy, &prefix, id.as_ref(), true)),
        )
            .into_response();
    }
    state.unlock_limit.forget(&key);
    let cookie = format!(
        "{SHARE_COOKIE}={}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}{}",
        share_value(id, hash),
        30 * 24 * 3600,
        if auth::is_https(&headers) {
            "; Secure"
        } else {
            ""
        }
    );
    let mut response = axum::response::Redirect::to(&format!("{prefix}/t/{id}/")).into_response();
    if let Ok(value) = cookie.parse() {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }
    response
}

/// Eight decimal digits from the operating system's randomness. Rejection
/// sampling over 0..250 keeps every digit equally likely; a fixed modulo would
/// make six digits a bit more common than the other four.
fn random_digits(count: usize) -> String {
    use rand::TryRng;
    let mut out = String::with_capacity(count);
    // Batch the reads: normally one OS call is enough for the eight-digit code.
    while out.len() < count {
        let mut bytes = [0u8; 16];
        rand::rngs::SysRng
            .try_fill_bytes(&mut bytes)
            .expect("OS randomness unavailable");
        for byte in bytes {
            if byte < 250 {
                out.push(char::from(b'0' + byte % 10));
                if out.len() == count {
                    break;
                }
            }
        }
    }
    out
}

#[derive(Deserialize)]
struct CodeForm {
    email: String,
    code: String,
}

#[derive(Deserialize)]
struct CodeResendForm {
    email: String,
}

fn code_invalid_text(copy: &ui::Copy) -> &'static str {
    if copy.lang == "en" {
        "That code is not valid. Maybe it has expired or was already used. Request a new one if you still need the documents."
    } else {
        "Der Code passt nicht, ist abgelaufen oder wurde schon verwendet. Lassen Sie sich bei Bedarf einen neuen Code schicken."
    }
}

/// GET /code: enter the address and the 8-digit code from the mail.
async fn code_page(
    State(_state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let lang = lang_of(&headers, &query);
    let copy = ui::copy_for(&lang);
    let sent = query.get("sent").is_some_and(|value| value == "1");
    with_lang_cookie(
        html(ui::code_entry_page(&copy, &prefix_of(&headers), None, sent)),
        &lang,
        &headers,
    )
}

/// POST /code: looks up the transfers bound to that address, checks the code
/// against the argon2 hash, spends it and sets the one transfer cookie.
async fn code_submit(
    State(state): State<AppState>,
    auth::Peer(peer): auth::Peer,
    headers: HeaderMap,
    Form(form): Form<CodeForm>,
) -> Response {
    let lang = lang_of(&headers, &HashMap::new());
    let copy = ui::copy_for(&lang);
    let prefix = prefix_of(&headers);
    let now = OffsetDateTime::now_utc();
    let block = state.block_of(&headers, peer);
    let key = format!("{block}|code");
    if let Err(wait) = state.code_limit.check_with(
        &key,
        now.unix_timestamp(),
        auth::LOGIN_LIMIT,
        auth::LOGIN_WINDOW_SECONDS,
    ) {
        let mut response = html(ui::code_entry_page(
            &copy,
            &prefix,
            Some(
                &copy
                    .err_too_many
                    .replace("{n}", &((wait + 59) / 60).to_string()),
            ),
            false,
        ));
        *response.status_mut() = StatusCode::TOO_MANY_REQUESTS;
        if let Ok(value) = wait.to_string().parse() {
            response.headers_mut().insert(header::RETRY_AFTER, value);
        }
        return response;
    }

    let email = form.email.trim().to_ascii_lowercase();
    let code = form.code.trim();
    let invalid = || -> Response {
        let mut response = html(ui::code_entry_page(
            &copy,
            &prefix,
            Some(code_invalid_text(&copy)),
            false,
        ));
        *response.status_mut() = StatusCode::UNAUTHORIZED;
        response
    };
    if email.is_empty()
        || code.len() != sendwerk_core::CODE_LENGTH
        || !code.bytes().all(|byte| byte.is_ascii_digit())
    {
        return invalid();
    }

    let Ok(transfers) = state.transfers.list_recipient(&email) else {
        return (StatusCode::INTERNAL_SERVER_ERROR, "storage error").into_response();
    };
    // Only transfers that are still available, have a code and are bound to
    // exactly this address. No other address can ever match.
    let candidates: Vec<Transfer> = transfers
        .into_iter()
        .filter(|t| {
            t.has_code()
                && t.code_recipient() == Some(email.as_str())
                && matches!(t.state(), TransferState::Available)
                && t.expires_at() > now
        })
        .collect();

    let mut matched = None;
    for candidate in &candidates {
        if let Some(hash) = candidate.code_hash()
            && auth::verify_async(code, hash).await
        {
            matched = Some(candidate);
            break;
        }
    }

    if let Some(found) = matched {
        if !found.code_usable(now) {
            let _ = state
                .db
                .record_event("code.failed", &email, found.id().as_ref());
            return invalid();
        }
        let Some(hash) = found.code_hash().map(str::to_string) else {
            return invalid();
        };
        let updated = match state.transfers.modify(found.id(), &mut |t| {
            let checked = OffsetDateTime::now_utc();
            if t.code_hash() != Some(hash.as_str())
                || !t.code_usable(checked)
                || t.state() != TransferState::Available
                || t.expires_at() <= checked
            {
                return Err(TransferError::NotAvailable);
            }
            t.mark_code_used(checked);
            Ok(())
        }) {
            Ok(transfer) => transfer,
            Err(ModifyError::Rule(_)) => return invalid(),
            Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "storage error").into_response(),
        };
        state.code_limit.forget(&key);
        let _ = state
            .db
            .record_event("code.used", &email, updated.id().as_ref());
        let max_age = (updated.expires_at() - now)
            .whole_seconds()
            .clamp(0, 30 * 24 * 3600);
        let cookie = share_cookie_header(updated.id(), &hash, max_age, auth::is_https(&headers));
        let mut response =
            axum::response::Redirect::to(&format!("{prefix}/t/{}/", updated.id())).into_response();
        if let Ok(value) = cookie.parse() {
            response.headers_mut().insert(header::SET_COOKIE, value);
        }
        return response;
    }

    // Wrong code: count it on every matching transfer whose code is still
    // active, so five misses lock it and a new code has to be requested.
    let mut recorded = false;
    for candidate in &candidates {
        if !candidate.code_usable(now) {
            continue;
        }
        if let Ok(updated) = state.transfers.modify(candidate.id(), &mut |t| {
            let _ = t.register_code_failure();
            Ok(())
        }) {
            recorded = true;
            let _ = state
                .db
                .record_event("code.failed", &email, updated.id().as_ref());
            if updated.code_locked() {
                let _ = state
                    .db
                    .record_event("code.locked", &email, updated.id().as_ref());
            }
        }
    }
    if !recorded {
        let _ = state.db.record_event("code.failed", &email, "-");
    }
    invalid()
}

/// POST /code/resend: sends a fresh code to the bound address. The answer is
/// the same whether or not anything matched, so the page cannot be used to
/// find out which addresses have documents waiting.
async fn code_resend(
    State(state): State<AppState>,
    auth::Peer(peer): auth::Peer,
    headers: HeaderMap,
    Form(form): Form<CodeResendForm>,
) -> Response {
    let prefix = prefix_of(&headers);
    let now = OffsetDateTime::now_utc();
    let block = state.block_of(&headers, peer);
    let key = format!("{block}|resend");
    if state
        .code_limit
        .check_with(&key, now.unix_timestamp(), 5, auth::LOGIN_WINDOW_SECONDS)
        .is_err()
    {
        let lang = lang_of(&headers, &HashMap::new());
        let copy = ui::copy_for(&lang);
        let mut response = html(ui::code_entry_page(
            &copy,
            &prefix,
            Some(
                &copy
                    .err_too_many
                    .replace("{n}", &((auth::LOGIN_WINDOW_SECONDS + 59) / 60).to_string()),
            ),
            false,
        ));
        *response.status_mut() = StatusCode::TOO_MANY_REQUESTS;
        return response;
    }
    let email = form.email.trim().to_ascii_lowercase();
    if !email.is_empty()
        && let Ok(transfers) = state.transfers.list_recipient(&email)
    {
        for transfer in transfers.into_iter().filter(|t| {
            t.has_code()
                && t.code_recipient() == Some(email.as_str())
                && matches!(t.state(), TransferState::Available)
                && t.expires_at() > now
        }) {
            // One code per minute and transfer: a page reload must not burn
            // through SMS-like limits on the recipient's mailbox.
            if transfer
                .code_sent_at()
                .is_some_and(|sent| now - sent < time::Duration::seconds(60))
            {
                continue;
            }
            let code = random_digits(sendwerk_core::CODE_LENGTH);
            let Ok(hash) = auth::hash_async(&code).await else {
                continue;
            };
            let Ok(updated) = state.transfers.modify(transfer.id(), &mut |t| {
                t.issue_code(hash.clone(), now);
                Ok(())
            }) else {
                continue;
            };
            let _ = state
                .db
                .record_event("code.resent", "system", updated.id().as_ref());
            if let Some(mailer) = state.mailer.clone() {
                let snapshot = updated.clone();
                let lang = mail::Lang::parse(updated.lang().unwrap_or("de"));
                tokio::spawn(async move {
                    if let Err(error) = mail::send_code(&mailer, &snapshot, &code, lang).await {
                        tracing::warn!(%error, "sending a resent code failed");
                    }
                });
            }
        }
    }
    let lang = lang_of(&headers, &HashMap::new());
    with_lang_cookie(
        axum::response::Redirect::to(&format!("{prefix}/code?sent=1")).into_response(),
        &lang,
        &headers,
    )
}

async fn transfer_redirect(State(_state): State<AppState>, request: Request) -> Response {
    let path = format!(
        "{}{}/",
        prefix_of(request.headers()),
        request.uri().path().trim_end_matches('/')
    );
    let path = match request.uri().query() {
        Some(query) => format!("{path}?{query}"),
        None => path,
    };
    match axum::http::HeaderValue::from_str(&path) {
        Ok(location) => (
            StatusCode::TEMPORARY_REDIRECT,
            [(header::LOCATION, location)],
        )
            .into_response(),
        Err(_) => (StatusCode::BAD_REQUEST, "bad path").into_response(),
    }
}

fn month_en(month: time::Month) -> &'static str {
    use time::Month::*;
    match month {
        January => "Jan",
        February => "Feb",
        March => "Mar",
        April => "Apr",
        May => "May",
        June => "Jun",
        July => "Jul",
        August => "Aug",
        September => "Sep",
        October => "Oct",
        November => "Nov",
        December => "Dec",
    }
}

async fn login_page(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let lang = lang_of(&headers, &query);
    let copy = ui::copy_for(&lang);
    if state.demo && !state.auth_required {
        return redirect_with_cookie(&format!("{}/", prefix_of(&headers)), "");
    }
    html(ui::sign_in_page(
        &copy,
        state.oidc.is_some(),
        state.saml,
        None,
        &prefix_of(&headers),
    ))
}

/// In der Demo gibt es keinen eigenen Zugang: Registrierung ist zu, und die
/// Seite nennt den einen Zugang, der da ist.
pub(crate) fn demo_account_page(headers: &HeaderMap, lang: &str) -> Response {
    let copy = ui::copy_for(lang);
    let text = if copy.lang == "en" {
        "This is a demo, so there is nothing to sign up for. Use the demo account:<br><br><b>demo@sendwerk.local</b><br><b>demo</b>"
    } else {
        "Das ist eine Demo, es gibt nichts zu registrieren. Nehmen Sie den Demo-Zugang:<br><br><b>demo@sendwerk.local</b><br><b>demo</b>"
    };
    let mut response = html(ui::error_page(&copy, copy.provider_title, text));
    *response.status_mut() = StatusCode::FORBIDDEN;
    let _ = headers;
    response
}

async fn register_page(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let lang = lang_of(&headers, &query);
    let copy = ui::copy_for(&lang);
    if state.demo {
        if !state.auth_required {
            return redirect_with_cookie(&format!("{}/", prefix_of(&headers)), "");
        }
        return demo_account_page(&headers, &lang);
    }
    // An instance that hands out an access code hands out accounts with it.
    // Without this, registering would be the open back door next to a locked
    // front door, and every account can fill the disk.
    if !state.is_authorized(&headers, None) {
        return redirect_with_cookie(&format!("{}/login", prefix_of(&headers)), "");
    }
    html(ui::register_page(&copy, None, &prefix_of(&headers)))
}

#[derive(Debug, Deserialize)]
struct Credentials {
    email: String,
    password: String,
    #[serde(default)]
    name: String,
}

#[derive(Debug, Deserialize)]
struct LoginForm {
    email: String,
    password: String,
}

async fn login_submit(
    State(state): State<AppState>,
    auth::Peer(peer): auth::Peer,
    headers: HeaderMap,
    Form(form): Form<LoginForm>,
) -> Response {
    let lang = lang_of(&headers, &HashMap::new());
    let copy = ui::copy_for(&lang);
    if state.demo && !state.auth_required {
        return redirect_with_cookie(&format!("{}/", prefix_of(&headers)), "");
    }

    // Before anything expensive: ten attempts per network per quarter hour.
    let block = state.block_of(&headers, peer);
    if let Err(wait) = state
        .login_limit
        .check(&block, OffsetDateTime::now_utc().unix_timestamp())
    {
        let text = copy
            .err_too_many
            .replace("{n}", &((wait + 59) / 60).to_string());
        let mut response = html(ui::sign_in_page(
            &copy,
            state.oidc.is_some(),
            state.saml,
            Some(&text),
            &prefix_of(&headers),
        ));
        *response.status_mut() = StatusCode::TOO_MANY_REQUESTS;
        if let Ok(value) = wait.to_string().parse() {
            response.headers_mut().insert(header::RETRY_AFTER, value);
        }
        return response;
    }

    let user = match state.db.user_by_email(&form.email) {
        Ok(Some(user)) => user,
        _ => {
            // Same wait as for a real account, so the answer does not tell
            // whether the address exists.
            auth::dummy_async(&form.password).await;
            return html(ui::sign_in_page(
                &copy,
                state.oidc.is_some(),
                state.saml,
                Some(copy.err_bad_credentials),
                &prefix_of(&headers),
            ));
        }
    };

    let Some(hash) = user.password_hash.clone() else {
        auth::dummy_async(&form.password).await;
        return html(ui::sign_in_page(
            &copy,
            state.oidc.is_some(),
            state.saml,
            // The same words as for a wrong password: an answer that differs
            // tells a stranger which addresses have an account here.
            Some(copy.err_bad_credentials),
            &prefix_of(&headers),
        ));
    };

    if !auth::verify_async(&form.password, &hash).await {
        return html(ui::sign_in_page(
            &copy,
            state.oidc.is_some(),
            state.saml,
            Some(copy.err_bad_credentials),
            &prefix_of(&headers),
        ));
    }
    state.login_limit.forget(&block);

    match auth::start_session(&state.db, &user) {
        Ok(token) => {
            let cookie = auth::session_cookie(&token, auth::is_https(&headers));
            redirect_with_cookie(&home_url(&state, &headers), &cookie)
        }
        Err(_) => html(ui::sign_in_page(
            &copy,
            state.oidc.is_some(),
            state.saml,
            Some(copy.err_session),
            &prefix_of(&headers),
        )),
    }
}

async fn register_submit(
    State(state): State<AppState>,
    auth::Peer(peer): auth::Peer,
    headers: HeaderMap,
    Form(form): Form<Credentials>,
) -> Response {
    let lang = lang_of(&headers, &HashMap::new());
    let copy = ui::copy_for(&lang);

    if state.demo {
        if !state.auth_required {
            return redirect_with_cookie(&format!("{}/", prefix_of(&headers)), "");
        }
        return demo_account_page(&headers, &lang);
    }

    if !state.is_authorized(&headers, None) {
        return redirect_with_cookie(&format!("{}/login", prefix_of(&headers)), "");
    }

    // Every registration costs an Argon2id hash (memory and CPU) and a row in the
    // database, so an open form is a way to fill the one and starve the other.
    // The same brake as for the abuse form: a handful per network and hour.
    {
        let block = state.block_of(&headers, peer);
        let now = OffsetDateTime::now_utc().unix_timestamp();
        if let Err(wait) =
            state
                .unlock_limit
                .check_with(&format!("register|{block}"), now, 10, 3600)
        {
            let text = copy
                .err_too_many
                .replace("{n}", &((wait + 59) / 60).to_string());
            let mut response = html(ui::error_page(&copy, copy.provider_title, &text));
            *response.status_mut() = StatusCode::TOO_MANY_REQUESTS;
            if let Ok(value) = wait.to_string().parse() {
                response.headers_mut().insert(header::RETRY_AFTER, value);
            }
            return response;
        }
    }

    let email = form.email.trim().to_lowercase();
    // The upper bound keeps one request from making the hash run on megabytes.
    let length = form.password.chars().count();
    if !email.contains('@') || email.len() > 254 || !(10..=256).contains(&length) {
        return html(ui::register_page(
            &copy,
            Some(copy.err_register_invalid),
            &prefix_of(&headers),
        ));
    }
    if matches!(state.db.user_by_email(&email), Ok(Some(_))) {
        return html(ui::register_page(
            &copy,
            Some(copy.err_email_taken),
            &prefix_of(&headers),
        ));
    }

    let Ok(hash) = auth::hash_async(&form.password).await else {
        return html(ui::register_page(
            &copy,
            Some(copy.err_hash),
            &prefix_of(&headers),
        ));
    };
    let name = if form.name.trim().is_empty() {
        email.clone()
    } else {
        form.name.trim().to_string()
    };
    let user = User::new(&email, &name, Some(hash));
    if state.db.upsert_user(&user).is_err() {
        return html(ui::register_page(
            &copy,
            Some(copy.err_account),
            &prefix_of(&headers),
        ));
    }

    match auth::start_session(&state.db, &user) {
        Ok(token) => {
            let cookie = auth::session_cookie(&token, auth::is_https(&headers));
            redirect_with_cookie(&home_url(&state, &headers), &cookie)
        }
        Err(_) => html(ui::register_page(
            &copy,
            Some(copy.err_session),
            &prefix_of(&headers),
        )),
    }
}

async fn logout_submit(State(state): State<AppState>, headers: HeaderMap) -> Response {
    // Clearing the cookie alone would leave a copied token valid for 30 days.
    if let Some(token) = auth::token_from(&headers) {
        let _ = state.db.delete_session(&auth::token_key(&token));
    }
    redirect_with_cookie(
        &home_url(&state, &headers),
        &auth::clear_cookie(auth::is_https(&headers)),
    )
}

/// Where a sign in lands. The access code is not part of the address: the
/// cookie that was set when the code was entered already carries it.
fn home_url(_state: &AppState, headers: &HeaderMap) -> String {
    format!("{}/", prefix_of(headers))
}

fn redirect_with_cookie(location: &str, cookie: &str) -> Response {
    let mut response = StatusCode::SEE_OTHER.into_response();
    if let Ok(value) = location.parse() {
        response.headers_mut().insert(header::LOCATION, value);
    }
    // An empty value used to travel as an empty Set-Cookie header, which is
    // noise every proxy and every reviewer asks about.
    if !cookie.is_empty()
        && let Ok(value) = cookie.parse()
    {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    response
}

fn is_admin(_state: &AppState, user: &User) -> bool {
    if user.admin {
        return true;
    }
    std::env::var("SENDWERK_ADMIN_EMAILS")
        .ok()
        .map(|list| {
            list.split(',')
                .any(|entry| entry.trim().eq_ignore_ascii_case(&user.email))
        })
        .unwrap_or(false)
}

fn state_label(transfer: &Transfer, lang: &str) -> &'static str {
    let de = lang != "en";
    match transfer.state() {
        TransferState::Uploading => {
            if de {
                "wird hochgeladen"
            } else {
                "uploading"
            }
        }
        TransferState::Available => {
            if transfer.expires_at() < OffsetDateTime::now_utc() {
                if de { "abgelaufen" } else { "expired" }
            } else if de {
                "verfügbar"
            } else {
                "available"
            }
        }
        TransferState::Expired => {
            if de {
                "abgelaufen"
            } else {
                "expired"
            }
        }
        TransferState::Closed => {
            if de {
                "geschlossen"
            } else {
                "closed"
            }
        }
    }
}

fn my_rows(state: &AppState, user: &User, lang: &str) -> Vec<ui::MyTransfer> {
    let mut rows: Vec<ui::MyTransfer> = state
        .transfers
        .list_owned(&user.id)
        .unwrap_or_default()
        .into_iter()
        .filter(|transfer| organizations::can_manage(state, user, transfer))
        .map(|transfer| {
            let bytes = transfer.files().iter().map(|file| file.size()).sum();
            ui::MyTransfer {
                id: transfer.id().to_string(),
                state: state_label(&transfer, lang).to_string(),
                files: transfer.files().len(),
                bytes,
                downloads: transfer.downloads(),
                expires: transfer
                    .expires_at()
                    .format(&DATE_FORMAT)
                    .unwrap_or_default(),
                link: state
                    .mailer
                    .as_ref()
                    .map(|mailer| mailer.link(&transfer))
                    .unwrap_or_else(|| format!("/t/{}", transfer.id())),
                grants: transfer
                    .grants()
                    .iter()
                    .map(|grant| {
                        let base = state
                            .mailer
                            .as_ref()
                            .map(|mailer| mailer.link(&transfer))
                            .unwrap_or_else(|| format!("/t/{}", transfer.id()));
                        ui::MyGrant {
                            email: grant.email.clone(),
                            link: format!("{base}?g={}", grant.token),
                            downloads: grant.downloads,
                            max_downloads: grant.max_downloads,
                            revoked: grant.revoked_at.is_some(),
                        }
                    })
                    .collect(),
            }
        })
        .collect();
    rows.sort_by(|a, b| b.id.cmp(&a.id));
    rows
}

const DATE_FORMAT: &[time::format_description::FormatItem<'static>] =
    time::macros::format_description!("[day].[month].[year]");

async fn my_page(
    State(state): State<AppState>,
    user: auth::CurrentUser,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let lang = lang_of(&headers, &query);
    let copy = ui::copy_for(&lang);
    let prefix = prefix_of(&headers);

    let Some(user) = user.0 else {
        return redirect_with_cookie(&format!("{prefix}/login"), "");
    };

    let rows = my_rows(&state, &user, &lang);
    let now = OffsetDateTime::now_utc().unix_timestamp();
    let base = if state.base_url.is_empty() {
        String::new()
    } else {
        state.base_url.clone()
    };
    let vouchers = state
        .db
        .vouchers_owned(&user.id)
        .unwrap_or_default()
        .into_iter()
        .map(|voucher| ui::MyVoucher {
            id: voucher.id.clone(),
            label: voucher.label.clone(),
            link: voucher.link(&base),
            expires: OffsetDateTime::from_unix_timestamp(voucher.expires_at)
                .ok()
                .and_then(|value| value.format(&DATE_FORMAT).ok())
                .unwrap_or_default(),
            uses: voucher.uses,
            max_uses: voucher.max_uses,
            active: voucher.active_at(now),
            revoked: voucher.closed,
        })
        .collect::<Vec<_>>();
    let keys = handover::keys_for(&state, &user)
        .into_iter()
        .map(|key| ui::MyKey {
            id: key.id,
            name: key.name,
            scopes: key.scopes.join(", "),
            created: OffsetDateTime::from_unix_timestamp(key.created_at)
                .ok()
                .map(|value| value.format(&DATE_FORMAT).unwrap_or_default())
                .unwrap_or_default(),
            last_used: key
                .last_used_at
                .and_then(|stamp| OffsetDateTime::from_unix_timestamp(stamp).ok())
                .map(|value| value.format(&DATE_FORMAT).unwrap_or_default())
                .unwrap_or_default(),
            revoked: key.revoked_at.is_some(),
        })
        .collect::<Vec<_>>();
    let flash = query.get("ok").map(String::as_str);
    html(ui::my_page(&copy, &rows, &vouchers, &keys, &prefix, flash))
}

async fn my_resend(
    State(state): State<AppState>,
    user: auth::CurrentUser,
    headers: HeaderMap,
    Path(id): Path<TransferId>,
) -> Response {
    let prefix = prefix_of(&headers);
    let Some(user) = user.0 else {
        return redirect_with_cookie(&format!("{prefix}/login"), "");
    };
    let Some(transfer) = state.transfers.get(id).ok().flatten() else {
        return redirect_with_cookie(&format!("{prefix}/my?ok=notfound"), "");
    };
    if !organizations::can_manage(&state, &user, &transfer) {
        return redirect_with_cookie(&format!("{prefix}/my?ok=denied"), "");
    }

    let mut message = "sent";
    if transfer.has_code() {
        if let Some(mailer) = state.mailer.clone() {
            if matches!(transfer.state(), TransferState::Available)
                && transfer.expires_at() > OffsetDateTime::now_utc()
            {
                let code = random_digits(sendwerk_core::CODE_LENGTH);
                if let Ok(hash) = auth::hash_async(&code).await {
                    let now = OffsetDateTime::now_utc();
                    if let Ok(updated) = state.transfers.modify_as(id, Some(&user.id), &mut |t| {
                        t.issue_code(hash.clone(), now);
                        Ok(())
                    }) {
                        let _ = state
                            .db
                            .record_event("code.resent", &user.email, id.as_ref());
                        let snapshot = updated.clone();
                        let lang = mail::Lang::parse(updated.lang().unwrap_or("de"));
                        tokio::spawn(async move {
                            if let Err(error) =
                                mail::send_code(&mailer, &snapshot, &code, lang).await
                            {
                                tracing::warn!(%error, "resending the access code failed");
                            }
                        });
                    } else {
                        message = "failed";
                    }
                } else {
                    message = "failed";
                }
            } else {
                message = "notactive";
            }
        } else {
            message = "nomail";
        }
    } else if transfer.recipients().is_empty() {
        message = "norecipients";
    } else if let Some(mailer) = state.mailer.clone() {
        let snapshot = match state
            .transfers
            .modify_as(id, Some(&user.id), &mut |_| Ok(()))
        {
            Ok(snapshot) => snapshot,
            Err(_) => {
                return redirect_with_cookie(&format!("{prefix}/my?ok=denied"), "");
            }
        };
        let lang = mail::Lang::parse(&lang_of(&headers, &HashMap::new()));
        tokio::spawn(async move {
            if let Err(error) = mail::send_links(&mailer, &snapshot, lang).await {
                tracing::warn!(%error, "resending links failed");
            }
        });
        let _ = state
            .db
            .record_event("transfer.resent", &user.email, id.as_ref());
    } else {
        message = "nomail";
    }

    redirect_with_cookie(&format!("{prefix}/my?ok={message}"), "")
}

/// GET /t/{id}/qr.svg: the link of a transfer as a QR code, for a phone that
/// is not the computer the link was made on. The code holds the same address
/// the page has, nothing else, so it reveals nothing the link does not.
async fn qr_svg(
    State(state): State<AppState>,
    Path(id): Path<TransferId>,
    headers: HeaderMap,
) -> Response {
    // The key sits in the part of the link after `#`, which a server never
    // sees. A code made here would open a link that cannot decrypt anything.
    match state.transfers.get(id) {
        Ok(Some(transfer)) if !transfer.is_encrypted() => {}
        _ => return StatusCode::NOT_FOUND.into_response(),
    }
    let base = if state.base_url.is_empty() {
        let host = headers
            .get(header::HOST)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("localhost");
        let scheme = if auth::is_https(&headers) {
            "https"
        } else {
            "http"
        };
        format!("{scheme}://{host}{}", prefix_of(&headers))
    } else {
        state.base_url.trim_end_matches('/').to_string()
    };
    let link = format!("{base}/t/{id}");
    match qrcode::QrCode::new(link.as_bytes()) {
        Ok(code) => {
            let svg = code
                .render::<qrcode::render::svg::Color>()
                .min_dimensions(220, 220)
                .quiet_zone(true)
                .build();
            ([(header::CONTENT_TYPE, "image/svg+xml")], svg).into_response()
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Gives an available transfer 7 more days, up to 20 days from today.
async fn my_extend(
    State(state): State<AppState>,
    user: auth::CurrentUser,
    headers: HeaderMap,
    Path(id): Path<TransferId>,
) -> Response {
    let prefix = prefix_of(&headers);
    let Some(user) = user.0 else {
        return redirect_with_cookie(&format!("{prefix}/login"), "");
    };
    let Some(transfer) = state.transfers.get(id).ok().flatten() else {
        return redirect_with_cookie(&format!("{prefix}/my?ok=notfound"), "");
    };
    if !organizations::can_manage(&state, &user, &transfer) {
        return redirect_with_cookie(&format!("{prefix}/my?ok=denied"), "");
    }
    let now = OffsetDateTime::now_utc();
    let message = match state
        .transfers
        .modify_as(id, Some(&user.id), &mut |t| t.extend(7, now))
    {
        Ok(_) => {
            let _ = state
                .db
                .record_event("transfer.extended", &user.email, id.as_ref());
            "extended"
        }
        Err(ModifyError::Rule(TransferError::AtTheLimit)) => "limit",
        Err(ModifyError::Rule(_) | ModifyError::NotFound) => "gone",
        Err(ModifyError::Forbidden) => "denied",
        Err(ModifyError::Db(_)) => "notfound",
    };
    redirect_with_cookie(&format!("{prefix}/my?ok={message}"), "")
}

async fn my_delete(
    State(state): State<AppState>,
    user: auth::CurrentUser,
    headers: HeaderMap,
    Path(id): Path<TransferId>,
) -> Response {
    let prefix = prefix_of(&headers);
    let Some(user) = user.0 else {
        return redirect_with_cookie(&format!("{prefix}/login"), "");
    };
    let upload_lock = state.upload_lock(id);
    let _upload_guard = upload_lock.write().await;
    let Some(transfer) = state.transfers.get(id).ok().flatten() else {
        return redirect_with_cookie(&format!("{prefix}/my?ok=notfound"), "");
    };
    if !organizations::can_manage(&state, &user, &transfer) {
        return redirect_with_cookie(&format!("{prefix}/my?ok=denied"), "");
    }

    if transfer.organization().is_some() {
        if let Err(error) = state.transfers.modify_as(id, Some(&user.id), &mut |t| {
            t.close();
            Ok(())
        }) {
            return ApiError::from(error).into_response();
        }
        if let Err(error) = state.store.delete_transfer(id).await {
            return ApiError::from(error).into_response();
        }
        if let Err(error) = state.transfers.modify(id, &mut |t| {
            t.mark_contents_deleted();
            Ok(())
        }) {
            return ApiError::from(error).into_response();
        }
    } else {
        let _ = state.store.delete_transfer(id).await;
        let _ = state.transfers.delete(id);
    }
    let _ = state
        .db
        .record_event("transfer.deleted", &user.email, id.as_ref());
    redirect_with_cookie(&format!("{prefix}/my?ok=deleted"), "")
}

async fn list_mine(
    State(state): State<AppState>,
    user: auth::CurrentUser,
    scopes: apikeys::ApiScopes,
) -> Result<Json<serde_json::Value>, ApiError> {
    apikeys::require(&scopes, apikeys::SCOPE_READ, user.0.is_some())?;
    let user = user.0.ok_or(ApiError::Unauthorized)?;
    let items: Vec<serde_json::Value> = state
        .transfers
        .list_owned(&user.id)?
        .into_iter()
        .filter(|transfer| organizations::can_read(&state, &user, transfer))
        .map(|transfer| {
            json!({
                "id": transfer.id(),
                "state": transfer.state().as_str(),
                "downloads": transfer.downloads(),
                "expires_at": transfer.expires_at(),
                "files": transfer.files().len(),
                "bytes": transfer.files().iter().map(|f| f.size()).sum::<u64>(),
            })
        })
        .collect();
    Ok(Json(json!({ "transfers": items })))
}

async fn delete_transfer(
    State(state): State<AppState>,
    user: auth::CurrentUser,
    scopes: apikeys::ApiScopes,
    Path(id): Path<TransferId>,
) -> Result<StatusCode, ApiError> {
    apikeys::require(&scopes, apikeys::SCOPE_DELETE, user.0.is_some())?;
    let user = user.0.ok_or(ApiError::Unauthorized)?;
    let upload_lock = state.upload_lock(id);
    let _upload_guard = upload_lock.write().await;
    let transfer = state.transfers.get(id)?.ok_or(ApiError::TransferNotFound)?;
    if !organizations::can_manage(&state, &user, &transfer) {
        return Err(ApiError::Forbidden);
    }
    if transfer.organization().is_some() {
        state.transfers.modify_as(id, Some(&user.id), &mut |t| {
            t.close();
            Ok(())
        })?;
        state.store.delete_transfer(id).await?;
        state.transfers.modify(id, &mut |t| {
            t.mark_contents_deleted();
            Ok(())
        })?;
    } else {
        state.store.delete_transfer(id).await?;
        state.transfers.delete(id)?;
    }
    let _ = state
        .db
        .record_event("transfer.deleted", &user.email, id.as_ref());
    Ok(StatusCode::NO_CONTENT)
}

async fn admin_page(
    State(state): State<AppState>,
    user: auth::CurrentUser,
    headers: HeaderMap,
) -> Response {
    let prefix = prefix_of(&headers);
    let Some(user) = user.0 else {
        return redirect_with_cookie(&format!("{prefix}/login"), "");
    };
    if !is_admin(&state, &user) {
        return StatusCode::FORBIDDEN.into_response();
    }

    let users = state.db.list_users().unwrap_or_default();
    let transfers = state.transfers.list().unwrap_or_default();
    let bytes = transfers
        .iter()
        .flat_map(|transfer| transfer.files())
        .map(|file| file.size())
        .sum();

    let mut counts = HashMap::<&str, usize>::new();
    for owner in transfers.iter().filter_map(|transfer| transfer.owner()) {
        *counts.entry(owner).or_default() += 1;
    }

    let rows: Vec<ui::AdminUser> = users
        .iter()
        .map(|entry| ui::AdminUser {
            id: entry.id.clone(),
            email: entry.email.clone(),
            name: entry.name.clone(),
            created: time::OffsetDateTime::from_unix_timestamp(entry.created_at)
                .ok()
                .and_then(|stamp| stamp.format(&DATE_FORMAT).ok())
                .unwrap_or_default(),
            transfers: counts.get(entry.id.as_str()).copied().unwrap_or_default(),
            disabled: entry.disabled,
            quota: entry
                .quota_bytes
                .map(|limit| format!("{:.0} MB", limit as f64 / 1_048_576.0))
                .unwrap_or_else(|| "kein Kontingent".to_string()),
        })
        .collect();

    let events: Vec<(String, String, String)> = state
        .db
        .recent_events(40)
        .unwrap_or_default()
        .into_iter()
        .map(|event| {
            let at = event.get("at").and_then(|v| v.as_i64()).unwrap_or(0);
            let stamp = time::OffsetDateTime::from_unix_timestamp(at)
                .ok()
                .map(|value| {
                    value
                        .format(time::macros::format_description!(
                            "[day].[month].[year] [hour]:[minute]"
                        ))
                        .unwrap_or_default()
                })
                .unwrap_or_default();
            (
                stamp,
                event
                    .get("kind")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                format!(
                    "{} {}",
                    event
                        .get("actor")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default(),
                    event
                        .get("subject")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                ),
            )
        })
        .collect();

    let lang = lang_of(&headers, &HashMap::new());
    let copy = ui::copy_for(&lang);
    html(ui::admin_page(
        &copy,
        &rows,
        &events,
        transfers.len(),
        bytes,
        &prefix,
    ))
}

async fn admin_toggle(
    State(state): State<AppState>,
    user: auth::CurrentUser,
    headers: HeaderMap,
    Path(target): Path<String>,
) -> Response {
    let prefix = prefix_of(&headers);
    let Some(user) = user.0 else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if !is_admin(&state, &user) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Ok(Some(mut entry)) = state.db.user_by_id(&target) {
        entry.disabled = !entry.disabled;
        let _ = state.db.upsert_user(&entry);
        let _ = state.db.record_event(
            if entry.disabled {
                "user.disabled"
            } else {
                "user.enabled"
            },
            &user.email,
            &entry.email,
        );
    }
    redirect_with_cookie(&format!("{prefix}/admin"), "")
}

#[derive(Debug, Deserialize)]
struct QuotaForm {
    megabytes: f64,
}

async fn admin_quota(
    State(state): State<AppState>,
    user: auth::CurrentUser,
    headers: HeaderMap,
    Path(target): Path<String>,
    Form(form): Form<QuotaForm>,
) -> Response {
    let prefix = prefix_of(&headers);
    let Some(user) = user.0 else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if !is_admin(&state, &user) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Ok(Some(mut entry)) = state.db.user_by_id(&target) {
        entry.quota_bytes = if form.megabytes > 0.0 {
            Some((form.megabytes * 1_048_576.0) as u64)
        } else {
            None
        };
        let _ = state.db.upsert_user(&entry);
        let _ = state.db.record_event(
            "user.quota",
            &user.email,
            &format!("{} -> {} MB", entry.email, form.megabytes),
        );
    }
    redirect_with_cookie(&format!("{prefix}/admin"), "")
}

fn html(body: String) -> Response {
    Html(body).into_response()
}

fn human_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let value = bytes as f64;
    if value < KB {
        format!("{bytes} B")
    } else if value < KB * KB {
        format!("{:.1} KB", value / KB)
    } else if value < KB * KB * KB {
        format!("{:.1} MB", value / (KB * KB))
    } else {
        format!("{:.2} GB", value / (KB * KB * KB))
    }
}

/// Verifies a signed handover receipt envelope without touching the database.
/// Useful for scripts and tests: feed it the JSON from `/t/{id}/receipt.json`.
pub fn verify_receipt_envelope(json: &str) -> Result<serde_json::Value, String> {
    let envelope: serde_json::Value =
        serde_json::from_str(json).map_err(|error| error.to_string())?;
    receipt::verify_envelope(&envelope)
}

pub fn router(state: AppState) -> Router {
    let writes = Router::new()
        .route("/rest/transfer", post(create_transfer))
        .route("/rest/transfer/{id}/file", post(add_file))
        .route(
            "/rest/transfer/{id}/file/{file_id}/chunk/{index}",
            put(put_chunk),
        )
        .route("/rest/transfer/{id}/complete", post(complete))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            require_access,
        ));

    Router::new()
        .route("/", get(index))
        .route("/status", get(status))
        .route("/rest/transfer/{id}", get(get_transfer))
        .route("/rest/transfer/{id}/receipt", get(handover::rest_receipt))
        .route("/rest/transfer/{id}/audit", get(handover::rest_audit))
        .route(
            "/rest/transfer/{id}/recipients",
            get(handover::rest_recipients),
        )
        .route(
            "/rest/transfer/{id}/recipients/{email}/revoke",
            post(handover::rest_grant_revoke),
        )
        .route(
            "/rest/transfer/{id}/recipients/{email}/limit",
            post(handover::rest_grant_limit),
        )
        .route("/download/{id}/{file_id}", get(download))
        .route("/t/{id}", get(transfer_redirect))
        .route("/t/{id}/", get(transfer_page))
        .route("/t/{id}/zip", get(zip_download))
        .route("/t/{id}/unlock", post(unlock_transfer))
        .route("/t/{id}/view/{file_id}", get(view_file))
        .route("/t/{id}/receipt.json", get(handover::receipt_json))
        .route("/verify/{id}", get(handover::verify_page))
        .route("/login", get(login_page))
        .route("/register", get(register_page))
        .route("/access", post(access_submit))
        .route("/auth/login", post(login_submit))
        .route("/abuse", get(abuse::page_get).post(abuse::page_post))
        .route("/code", get(code_page).post(code_submit))
        .route("/code/resend", post(code_resend))
        .route("/openapi.json", get(openapi))
        .route("/auth/oidc/login", get(oidc::start))
        .route("/auth/oidc/start", get(oidc::start))
        .route("/auth/saml/login", get(saml::start))
        .route("/auth/saml/metadata", get(saml::metadata))
        .route("/auth/oidc/callback", get(oidc::callback))
        .route(
            "/auth/saml/acs",
            post(saml::acs).layer(DefaultBodyLimit::max(256 * 1024)),
        )
        .route("/auth/register", post(register_submit))
        .route("/auth/logout", post(logout_submit))
        .route(
            "/news/subscribe",
            post(news::news_subscribe).options(news::news_preflight),
        )
        .route(
            "/news/confirm",
            get(news::news_confirm_page).post(news::news_confirm),
        )
        .route(
            "/news/unsubscribe",
            get(news::news_unsubscribe_page).post(news::news_unsubscribe),
        )
        .route("/my", get(my_page))
        .route("/organizations", get(organizations::page))
        .route(
            "/rest/organizations",
            get(organizations::list).post(organizations::create),
        )
        .route(
            "/rest/organizations/{id}/members",
            post(organizations::membership),
        )
        .route(
            "/rest/organizations/{id}/teams",
            post(organizations::create_team),
        )
        .route(
            "/rest/organizations/{id}/teams/{team}/members",
            post(organizations::team_membership),
        )
        .route(
            "/rest/organizations/{id}/retention",
            post(organizations::retention),
        )
        .route(
            "/rest/organizations/{id}/transfers",
            get(organizations::transfers),
        )
        .route("/my/{id}/resend", post(my_resend))
        .route("/my/{id}/delete", post(my_delete))
        .route("/my/{id}/extend", post(my_extend))
        .route("/my/{id}/receipt.json", get(handover::my_receipt))
        .route("/my/{id}/audit.csv", get(handover::my_audit))
        .route("/my/{id}/audit", get(handover::my_audit))
        .route(
            "/my/{id}/recipients/{email}/revoke",
            post(handover::grant_revoke),
        )
        .route(
            "/my/{id}/recipients/{email}/limit",
            post(handover::grant_limit),
        )
        .route("/apikeys", post(handover::create_key))
        .route("/apikeys/{id}/revoke", post(handover::revoke_key))
        .route("/admin/audit.csv", get(handover::admin_audit))
        .route("/vouchers", post(vouchers::create))
        .route("/vouchers/{id}/revoke", post(vouchers::revoke))
        .route("/v/{token}", get(vouchers::open))
        .route("/t/{id}/qr.svg", get(qr_svg))
        .route("/admin", get(admin_page))
        .route("/admin/mail", get(mail_admin::page))
        .route("/admin/mail/test", post(mail_admin::test))
        .route("/admin/webhooks", get(hook::list))
        .route("/admin/webhooks/{id}", delete(hook::discard))
        .route("/admin/webhooks/{id}/retry", post(hook::retry))
        .route("/admin/users/{id}/toggle", post(admin_toggle))
        .route("/admin/users/{id}/quota", post(admin_quota))
        .route("/requests/new", get(requests::page_new))
        .route(
            "/requests",
            post(requests::create).get(requests::page_index),
        )
        .route("/requests/{id}", get(requests::page_mine))
        .route("/requests/{id}/close", post(requests::close))
        .route("/r/{token}", get(requests::page_public))
        .route("/r/{token}/unlock", post(requests::unlock))
        .route("/r/{token}/begin", post(requests::begin))
        .route("/r/{token}/done", post(requests::done))
        .route("/r/{token}/{file_id}/{index}", put(requests::put_chunk))
        .route("/r/{token}/file/{file_id}/view", get(requests::view_file))
        .route("/rest/transfers", get(list_mine))
        .route("/rest/transfer/{id}", delete(delete_transfer))
        .merge(writes)
        // axum refuses any body over 2 MB by default, and a chunk is 5 MB unless
        // the operator changed it. Without this every upload past the second
        // megabyte died as 413 in the browser and in the REST client alike, while
        // the API kept handing out 5 MB chunks. The limit follows the chunk size
        // plus a megabyte of slack for the small forms.
        .layer(DefaultBodyLimit::max(
            state.chunk_size.saturating_add(1024 * 1024) as usize,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            apikeys::guard,
        ))
        .layer(middleware::from_fn(security_headers))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            maintenance_guard,
        ))
        .with_state(state)
}

tokio::task_local! {
    static PAGE_NONCE: std::cell::RefCell<Option<String>>;
}

// Only trusted templates call this. Never add nonces by scanning rendered HTML.
fn page_nonce() -> String {
    PAGE_NONCE
        .try_with(|cell| {
            cell.borrow_mut()
                .get_or_insert_with(auth::new_token)
                .clone()
        })
        .unwrap_or_default()
}

async fn maintenance_guard(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    if request.uri().path() != "/status" && state.maintenance_active() {
        return (StatusCode::SERVICE_UNAVAILABLE, "maintenance").into_response();
    }
    next.run(request).await
}

/// Headers for every answer. Nothing here changes what a page does; it closes
/// doors a browser would otherwise leave open: framing the pages, guessing a
/// content type, passing the address on in the Referer, and running script that
/// somebody managed to put in a page or a file.
async fn security_headers(request: Request, next: Next) -> Response {
    let (mut response, nonce) = PAGE_NONCE
        .scope(std::cell::RefCell::new(None), async {
            let response = next.run(request).await;
            (response, PAGE_NONCE.with(std::cell::RefCell::take))
        })
        .await;
    let headers = response.headers_mut();
    let kind = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let is_html = kind.starts_with("text/html");
    let is_preview = kind.starts_with("image/")
        || kind.starts_with("video/")
        || kind.starts_with("audio/")
        || kind.starts_with("text/plain");
    // Transfer links, account pages and range responses can all carry private data.
    headers
        .entry(header::CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("no-store"));
    headers
        .entry(header::X_CONTENT_TYPE_OPTIONS)
        .or_insert(HeaderValue::from_static("nosniff"));
    headers
        .entry(header::REFERRER_POLICY)
        .or_insert(HeaderValue::from_static("no-referrer"));
    headers
        .entry(header::X_FRAME_OPTIONS)
        .or_insert(HeaderValue::from_static("DENY"));
    if !headers.contains_key(header::CONTENT_SECURITY_POLICY) {
        if is_html {
            let sources = nonce.map_or_else(|| "'none'".to_owned(), |n| format!("'nonce-{n}'"));
            let policy = format!(
                "default-src 'self'; script-src {sources}; script-src-attr 'none'; \
                 style-src {sources}; style-src-attr 'none'; img-src 'self' data: blob:; \
                 frame-ancestors 'none'; base-uri 'none'; object-src 'none'; form-action 'self'"
            );
            headers.insert(
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_str(&policy).expect("ASCII nonce"),
            );
        } else if is_preview {
            // A file shown inline is content, not a page of ours.
            headers.insert(
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static("default-src 'none'; sandbox"),
            );
        }
    }
    response
}

#[derive(Debug, thiserror::Error)]
enum ApiError {
    #[error("transfer not found")]
    TransferNotFound,
    #[error("this instance needs a signed in user")]
    Unauthorized,
    #[error("this link is protected, ask the sender for the password")]
    Locked,
    #[error("the scanner found {0}, so this upload was not taken")]
    Infected(String),
    #[error("the scanner is not reachable, so this upload was not taken: {0}")]
    ScanUnavailable(String),
    #[error(
        "the uploaded bytes do not match the expected SHA-256 for {file}, so this upload was not taken"
    )]
    DigestMismatch { file: String },
    #[error("this instance takes at most {0} files per transfer")]
    TooManyFiles(usize),

    #[error("this instance takes at most {limit} bytes per transfer, this one is {wanted}")]
    TransferTooLarge { limit: u64, wanted: u64 },
    #[error("not allowed")]
    Forbidden,
    #[error("storage quota exceeded")]
    QuotaExceeded,
    #[error("the archive would exceed 4 GB, download the files one by one")]
    ArchiveTooLarge,
    #[error("this request is closed")]
    RequestClosed,
    #[error("this request does not accept more files")]
    RequestFull,
    #[error("this request has reached its size limit")]
    RequestTooBig,
    #[error("{0}")]
    RuleRefused(String),
    #[error("{0}")]
    BadRequest(&'static str),
    #[error("too much in a short time, try again in {retry} seconds")]
    TooManyRequests { retry: i64 },
    #[error("file not found")]
    FileNotFound,
    #[error("validity must be between 1 and {0} days")]
    InvalidValidity(u8),
    #[error("chunk has {actual} bytes but the grid says {expected}")]
    ChunkLength { actual: u64, expected: u64 },
    #[error("transfer still has files without all chunks: {}", pending.len())]
    Incomplete { pending: Vec<FileId> },
    #[error(transparent)]
    Transfer(#[from] TransferError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<ModifyError> for ApiError {
    fn from(error: ModifyError) -> Self {
        match error {
            ModifyError::NotFound => Self::TransferNotFound,
            ModifyError::Forbidden => Self::Forbidden,
            ModifyError::Rule(rule) => Self::Transfer(rule),
            ModifyError::Db(db) => Self::Db(db),
        }
    }
}

impl From<ValidityError> for ApiError {
    fn from(_: ValidityError) -> Self {
        Self::InvalidValidity(sendwerk_core::MAX_DAYS_VALID)
    }
}

impl ApiError {
    /// Derselbe Code, den die JSON-Antwort traegt, fuer die HTML-Seite.
    fn status(&self) -> StatusCode {
        let (status, _) = self.parts();
        status
    }

    fn parts(&self) -> (StatusCode, &'static str) {
        match self {
            Self::TransferNotFound => (StatusCode::NOT_FOUND, "transfer_not_found"),
            Self::Unauthorized => (StatusCode::UNAUTHORIZED, "sign_in_required"),
            Self::Locked => (StatusCode::UNAUTHORIZED, "link_locked"),
            Self::Infected(_) => (StatusCode::UNPROCESSABLE_ENTITY, "infected"),
            Self::ScanUnavailable(_) => (StatusCode::SERVICE_UNAVAILABLE, "scan_unavailable"),
            Self::DigestMismatch { .. } => (StatusCode::UNPROCESSABLE_ENTITY, "digest_mismatch"),
            Self::TooManyFiles(_) => (StatusCode::UNPROCESSABLE_ENTITY, "too_many_files"),

            Self::TransferTooLarge { .. } => {
                (StatusCode::UNPROCESSABLE_ENTITY, "transfer_too_large")
            }
            Self::Forbidden => (StatusCode::FORBIDDEN, "not_allowed"),
            Self::QuotaExceeded => (StatusCode::PAYLOAD_TOO_LARGE, "quota_exceeded"),
            Self::ArchiveTooLarge => (StatusCode::PAYLOAD_TOO_LARGE, "archive_too_large"),
            Self::FileNotFound => (StatusCode::NOT_FOUND, "file_not_found"),
            Self::InvalidValidity(_) => (StatusCode::BAD_REQUEST, "invalid_validity"),
            Self::ChunkLength { .. } => (StatusCode::BAD_REQUEST, "chunk_length_mismatch"),
            Self::Incomplete { .. } => (StatusCode::CONFLICT, "transfer_files_incomplete"),
            Self::RequestClosed => (StatusCode::GONE, "request_closed"),
            Self::RequestFull => (StatusCode::CONFLICT, "request_full"),
            Self::RequestTooBig => (StatusCode::CONFLICT, "request_size_limit"),
            Self::RuleRefused(_) => (StatusCode::UNPROCESSABLE_ENTITY, "rule_refused"),
            Self::BadRequest(_) => (StatusCode::BAD_REQUEST, "bad_request"),
            Self::TooManyRequests { .. } => (StatusCode::TOO_MANY_REQUESTS, "too_many_requests"),
            Self::Transfer(TransferError::NotUploading) => {
                (StatusCode::CONFLICT, "transfer_not_uploading")
            }
            Self::Transfer(TransferError::NotAvailable) => {
                (StatusCode::CONFLICT, "transfer_not_available")
            }
            Self::Transfer(TransferError::DownloadLimitReached) => {
                (StatusCode::FORBIDDEN, "download_limit_reached")
            }
            Self::Transfer(TransferError::Expired) => (StatusCode::GONE, "transfer_expired"),
            Self::Transfer(TransferError::ChunkNotInFile { .. }) => {
                (StatusCode::BAD_REQUEST, "chunk_not_in_file")
            }
            Self::Transfer(TransferError::DuplicateFileName) => {
                (StatusCode::CONFLICT, "duplicate_file_name")
            }
            Self::Transfer(TransferError::InvalidRecipient(_)) => {
                (StatusCode::BAD_REQUEST, "invalid_recipient")
            }
            Self::Transfer(TransferError::AtTheLimit) => (StatusCode::CONFLICT, "at_the_limit"),
            Self::Transfer(TransferError::TooManyRecipients(_)) => {
                (StatusCode::BAD_REQUEST, "too_many_recipients")
            }
            Self::Transfer(TransferError::GrantUnknown) => {
                (StatusCode::NOT_FOUND, "recipient_link_unknown")
            }
            Self::Transfer(TransferError::GrantRevoked) => {
                (StatusCode::GONE, "recipient_link_revoked")
            }
            Self::Transfer(TransferError::GrantLimitReached) => {
                (StatusCode::FORBIDDEN, "recipient_download_limit")
            }
            Self::Transfer(TransferError::IncompleteFile { .. }) => {
                (StatusCode::CONFLICT, "transfer_files_incomplete")
            }
            Self::Transfer(TransferError::Chunk(ChunkError::IndexOutOfRange { .. })) => {
                (StatusCode::BAD_REQUEST, "chunk_not_in_file")
            }
            Self::Transfer(TransferError::Chunk(_)) => {
                (StatusCode::BAD_REQUEST, "invalid_chunk_grid")
            }
            // A bucket that refuses us is not this server's fault and not the
            // client's either, so it is a 502 and the operator gets a sentence
            // they can act on instead of the raw XML from the vendor.
            Self::Store(StoreError::S3 { .. }) => (StatusCode::BAD_GATEWAY, "storage_unavailable"),
            Self::Store(StoreError::NotFound { .. }) => (StatusCode::GONE, "chunks_gone"),
            Self::Store(_) => (StatusCode::INTERNAL_SERVER_ERROR, "storage_error"),
            Self::Db(_) => (StatusCode::INTERNAL_SERVER_ERROR, "database_error"),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code) = self.parts();

        let body = match &self {
            Self::Incomplete { pending } => json!({
                "error": code,
                "message": "not every file has all of its chunks yet",
                "pending_files": pending,
            }),
            // A chunk that is missing while the transfer says it is there means
            // somebody changed the storage backend, not that the client did
            // anything wrong. Say that, instead of "chunk 3 does not exist".
            Self::Store(StoreError::NotFound { .. }) => json!({
                "error": code,
                "message": "the chunks of this file are not in the storage this instance is \
                            configured for. A backend switch does not move existing transfers."
            }),
            Self::Store(StoreError::S3 { status, .. }) => json!({
                "error": code,
                "message": format!(
                    "the bucket answered {status}. Check SENDWERK_S3_* and whether the S3 API is \
                     enabled for the zone; the vendor response is in the service log."
                )
            }),
            Self::TooManyRequests { retry } => json!({
                "error": code,
                "message": format!("too much in a short time, try again in {retry} seconds"),
                "retry_after": retry,
            }),
            other => json!({ "error": code, "message": other.to_string() }),
        };
        let mut response = (status, Json(body)).into_response();
        if let Self::TooManyRequests { retry } = &self
            && let Ok(value) = retry.to_string().parse()
        {
            response.headers_mut().insert(header::RETRY_AFTER, value);
        }
        response
    }
}

#[derive(Debug, Default, Deserialize)]
struct CreateTransfer {
    organization_id: Option<String>,
    team_id: Option<String>,
    // u32 und nicht u8: serde lehnt 400 schon beim Lesen ab und axum antwortet
    // dann mit 422, waehrend 0 mit 400 kommt. Dieselbe Regel soll denselben Code
    // geben, also wird hier breit gelesen und selbst geprueft.
    validity_days: Option<u32>,
    max_downloads: Option<u32>,
    #[serde(default)]
    recipients: Vec<String>,
    lang: Option<String>,
    /// Optional. With a password the link alone is not enough.
    password: Option<String>,
    /// Optional. One line for the recipient, shown above the files.
    description: Option<String>,
    /// Optional. Mails an 8-digit access code to exactly this address instead
    /// of sending the link. The recipient opens /code and enters address+code.
    code_email: Option<String>,
    /// Optional neutral reference in the code mail, for example a claim number.
    reference: Option<String>,
    /// The browser encrypts every file and the key stays in the link's `#`
    /// part. The server then holds ciphertext only.
    #[serde(default)]
    encrypted: bool,
}

#[derive(Debug, Serialize)]
struct TransferView {
    id: TransferId,
    state: &'static str,
    expires_at: String,
    validity_days: u8,
    max_downloads: u32,
    downloads: u32,
    files: Vec<FileView>,
}

#[derive(Debug, Serialize)]
struct FileView {
    /// The same value as `file_id` below. Kept because clients written against
    /// 0.1 used it, and the two names cost nothing.
    id: FileId,
    file_id: FileId,
    name: String,
    size: u64,
    chunk_size: u64,
    chunks: u64,
    missing: Vec<u64>,
    sha256: Option<String>,
}

fn view(transfer: &Transfer) -> TransferView {
    TransferView {
        id: transfer.id(),
        state: transfer.state().as_str(),
        expires_at: transfer
            .expires_at()
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default(),
        validity_days: transfer.validity().days(),
        max_downloads: transfer.policy().max_downloads(),
        downloads: transfer.downloads(),
        files: transfer
            .files()
            .iter()
            .map(|file| FileView {
                id: file.id(),
                file_id: file.id(),
                name: file.name().to_string(),
                size: file.size(),
                chunk_size: file.grid().chunk_size(),
                chunks: file.grid().chunk_count(),
                missing: file.missing(),
                sha256: file.sha256().map(str::to_string),
            })
            .collect(),
    }
}

async fn status(State(state): State<AppState>) -> impl IntoResponse {
    let transfers = state.transfers.count().unwrap_or(0);
    Json(json!({
        "status": "ok",
        "version": env!("CARGO_PKG_VERSION"),
        "profile": state.profile.as_str(),
        "scanner": state.scanner.is_some(),
        "encryption": state.encryption_allowed(),
        "receipt_key_id": state.receipt_key.key_id(),
        "receipt_public_key": receipt::hex(&state.receipt_key.public_key()),
        "transfers": transfers,
        "time": OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default(),
    }))
}

async fn create_transfer(
    State(state): State<AppState>,
    user: auth::CurrentUser,
    scopes: apikeys::ApiScopes,
    headers: HeaderMap,
    Json(body): Json<CreateTransfer>,
) -> Result<Json<TransferView>, ApiError> {
    apikeys::require(&scopes, apikeys::SCOPE_CREATE, user.0.is_some())?;
    let presented = if user.0.is_none() {
        vouchers::presented_from_headers(&state, &headers)
    } else {
        None
    };
    let now = OffsetDateTime::now_utc().unix_timestamp();
    let voucher = presented
        .as_ref()
        .filter(|voucher| voucher.active_at(now))
        .cloned();
    if state.auth_required && user.0.is_none() && voucher.is_none() {
        return Err(if presented.is_some() {
            ApiError::Forbidden
        } else {
            ApiError::Unauthorized
        });
    }
    if body.encrypted && !state.encryption_allowed() {
        return Err(ApiError::BadRequest(
            "encrypted transfers are disabled on this instance (profile scan-first); ask the operator",
        ));
    }
    let scope = organizations::scope_for_create(
        &state,
        user.0.as_ref(),
        body.organization_id,
        body.team_id,
    )?;
    let cap = scope.as_ref().map(|(_, p)| p.max_transfer_days);
    if cap.is_some_and(|cap| body.validity_days.is_some_and(|days| days > u32::from(cap))) {
        return Err(ApiError::BadRequest(
            "validity exceeds organization retention policy",
        ));
    }
    let validity = match body.validity_days {
        Some(days) => match u8::try_from(days) {
            // In der Demo gibt es keine langen Fristen: was hier liegt, ist zum
            // Anschauen da und wird ohnehin regelmaessig geloescht.
            Ok(days) => Validity::new(if state.demo { days.min(1) } else { days })?,
            Err(_) => return Err(ApiError::InvalidValidity(u8::MAX)),
        },
        None if state.demo => Validity::new(1)?,
        None => Validity::new(
            Validity::default()
                .days()
                .min(cap.unwrap_or(sendwerk_core::MAX_DAYS_VALID)),
        )?,
    };
    let policy = DownloadPolicy::new(body.max_downloads.unwrap_or(0));
    let mut transfer = Transfer::new(validity, policy);
    if let Some((organization, retention)) = scope {
        transfer.set_organization(Some(organization));
        transfer.set_retention(Some(retention));
    }
    if body.encrypted {
        // A mail would carry a link without the key, which cannot open anything;
        // the same holds for a one-time code: the key never reaches the server.
        if !body.recipients.is_empty() {
            return Err(ApiError::BadRequest(
                "an encrypted transfer is not mailed: the key lives only in the link you share",
            ));
        }
        if body
            .code_email
            .as_deref()
            .map(str::trim)
            .is_some_and(|value| !value.is_empty())
        {
            return Err(ApiError::BadRequest(
                "an encrypted transfer cannot use a code mail: the key lives only in the link",
            ));
        }
        transfer.set_encrypted(true);
    }
    transfer.set_recipients(body.recipients)?;
    transfer.set_profile(Some(state.profile.as_str().to_string()));
    let now = OffsetDateTime::now_utc();
    let tokens: Vec<(String, String)> = transfer
        .recipients()
        .iter()
        .map(|email| (email.clone(), auth::new_token()[..32].to_string()))
        .collect();
    transfer.ensure_grants(&tokens, now);
    transfer.set_description(body.description.clone());
    if let Some(lang) = body.lang.as_deref() {
        transfer.set_lang(lang);
    }

    if let Some(user) = &user.0 {
        transfer.set_owner(user.id.clone());
    } else if let Some(voucher) = &voucher {
        transfer.set_owner(voucher.issuer.clone());
    }
    if let Some(password) = body
        .password
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        if password.len() < 4 {
            return Err(ApiError::BadRequest(
                "the password needs at least four characters",
            ));
        }
        match auth::hash_async(password).await {
            Ok(hash) => transfer.set_password_hash(Some(hash)),
            Err(_) => return Err(ApiError::BadRequest("the password could not be stored")),
        }
    }

    if let Some(email) = body
        .code_email
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        if !transfer.recipients().is_empty() || transfer.password_hash().is_some() {
            return Err(ApiError::BadRequest(
                "code_email cannot be combined with recipients or a password",
            ));
        }
        if state.mailer.is_none() {
            return Err(ApiError::BadRequest("code_email needs a configured mailer"));
        }
        transfer.set_code_recipient(Some(email.to_string()))?;
        transfer.set_reference(body.reference.clone());
    }

    let transfer_id = transfer.id().to_string();
    let actor = user
        .0
        .as_ref()
        .map(|u| u.email.clone())
        .or_else(|| {
            voucher
                .as_ref()
                .map(|voucher| format!("guest:{}", voucher.id))
        })
        .unwrap_or_else(|| "anonymous".into());
    state.db.insert_created(&transfer, &sendwerk_db::AuditEntry {
        at: OffsetDateTime::now_utc().unix_timestamp(),
        transfer_id: transfer_id.clone(),
        kind: "transfer.created".to_string(),
        actor: actor.clone(),
        file_id: None,
        file_name: None,
        detail: Some(json!({
            "validity_days": transfer.validity().days(),
            "recipients": transfer.grants().iter().map(|grant| grant.email.clone()).collect::<Vec<_>>(),
            "encrypted": transfer.is_encrypted(),
            "profile": transfer.profile(),
        })),
    }, voucher.as_ref().map(|v| v.token.as_str())).map_err(|error| match error {
        sendwerk_db::VoucherModifyError::Db(error) => ApiError::Db(error),
        _ => ApiError::Forbidden,
    })?;
    let _ = state
        .db
        .record_event("transfer.created", &actor, &transfer_id);
    if let Some(voucher) = &voucher {
        let _ = state.db.record_event("voucher.used", &actor, &voucher.id);
    }
    Ok(Json(view(&transfer)))
}

async fn get_transfer(
    State(state): State<AppState>,
    user: auth::CurrentUser,
    scopes: apikeys::ApiScopes,
    Path(id): Path<TransferId>,
    headers: HeaderMap,
) -> Result<Json<TransferView>, ApiError> {
    apikeys::require(&scopes, apikeys::SCOPE_READ, user.0.is_some())?;
    let transfer = state.transfers.get(id)?.ok_or(ApiError::TransferNotFound)?;
    if transfer.organization().is_some()
        && transfer.state() == TransferState::Uploading
        && !user
            .0
            .as_ref()
            .is_some_and(|u| organizations::can_read(&state, u, &transfer))
    {
        return Err(ApiError::Forbidden);
    }
    let mut shown = view(&transfer);
    // The uploader needs the chunk list to resume while the transfer is still
    // loading. Once it is finished, the file names of a protected link are for
    // whoever knows the password, not for whoever knows the address.
    if !matches!(transfer.state(), TransferState::Uploading)
        && !user
            .0
            .as_ref()
            .is_some_and(|u| organizations::can_read(&state, u, &transfer))
        && (!link_unlocked(&headers, &transfer)
            || grant_from_headers(&headers, &transfer).is_some_and(|g| g.revoked_at.is_some())
            || OffsetDateTime::now_utc() >= transfer.expires_at())
    {
        for file in &mut shown.files {
            file.name = String::new();
            file.sha256 = None;
        }
    }
    Ok(Json(shown))
}

#[derive(Debug, Deserialize)]
struct AddFile {
    name: String,
    size: u64,
    chunk_size: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
struct CompleteBody {
    /// SHA-256 of each file, over the bytes exactly as stored. Optional for
    /// older clients; when present a mismatch closes the transfer.
    #[serde(default)]
    sha256: HashMap<String, String>,
}

#[derive(Debug, Serialize)]
struct AddFileResponse {
    file_id: FileId,
    chunk_size: u64,
    chunks: u64,
}

async fn add_file(
    State(state): State<AppState>,
    user: auth::CurrentUser,
    scopes: apikeys::ApiScopes,
    auth::Peer(peer): auth::Peer,
    Path(id): Path<TransferId>,
    headers: HeaderMap,
    Json(body): Json<AddFile>,
) -> Result<Json<AddFileResponse>, ApiError> {
    apikeys::require(&scopes, apikeys::SCOPE_WRITE, user.0.is_some())?;
    let upload_lock = state.upload_lock(id);
    let _upload_guard = upload_lock.write().await;
    let chunk_size = body.chunk_size.unwrap_or(state.chunk_size);
    // The client may pick the chunk size, but not so small that one file turns
    // into billions of chunks: the list of missing chunks is built from it on
    // every status request, and the process aborts when memory runs out.
    let chunks = sendwerk_core::chunk::ChunkGrid::new(chunk_size, body.size)
        .map_err(|_| ApiError::BadRequest("the chunk size is not usable"))?
        .chunk_count();
    if chunks > MAX_CHUNKS_PER_FILE {
        return Err(ApiError::BadRequest(
            "the chunk size is too small for this file",
        ));
    }

    // Die Bremse sitzt beim Anlegen, nicht beim ersten Byte: wer zu viel will,
    // erfaehrt es, bevor er etwas hochlaedt.
    // Without a usable address the request still counts, against a shared block.
    {
        let block = state.block_of(&headers, peer);
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        if let Err(retry) = state.upload_limit.reserve_with(
            &block,
            body.size,
            now,
            state.upload_begins,
            state.upload_bytes,
        ) {
            return Err(ApiError::TooManyRequests { retry });
        }
    }

    let transfer = state.transfers.get(id)?.ok_or(ApiError::TransferNotFound)?;
    organizations::require_write(&state, user.0.as_ref(), &transfer)?;
    let actor = user.0.as_ref().map(|user| user.id.as_str());

    if let Some(owner) = transfer.owner().map(str::to_string)
        && let Some(user) = state.db.user_by_id(&owner)?
        && let Some(limit) = user.quota_bytes
    {
        let used: u64 = state
            .transfers
            .list_owned(&owner)?
            .iter()
            .filter(|t| !t.contents_deleted())
            .flat_map(|t| t.files())
            .map(|f| f.size())
            .sum();
        if used.saturating_add(body.size) > limit {
            return Err(ApiError::QuotaExceeded);
        }
    }
    if state.max_files > 0 && transfer.files().len() >= state.max_files {
        return Err(ApiError::TooManyFiles(state.max_files));
    }
    if state.max_transfer_bytes > 0 {
        let wanted: u64 = transfer
            .files()
            .iter()
            .map(sendwerk_core::FileEntry::size)
            .sum::<u64>()
            .saturating_add(body.size);
        if wanted > state.max_transfer_bytes {
            return Err(ApiError::TransferTooLarge {
                limit: state.max_transfer_bytes,
                wanted,
            });
        }
    }

    // Ein Name aus dem Browser ist eine Behauptung. Ein Ordner darf mitkommen
    // ("urlaub/strand.jpg"), ein Pfad nach oben nicht.
    // The name of an encrypted file is ciphertext in base64url, longer than a
    // plain one and without any folder structure.
    let name = if transfer.is_encrypted() {
        sanitise_opaque_name(&body.name)?
    } else {
        sanitise_file_name(&body.name)?
    };
    let mut file_id = None;
    let transfer = state.transfers.modify_as(id, actor, &mut |t| {
        file_id = Some(t.add_file(name.clone(), body.size, chunk_size)?);
        Ok(())
    })?;
    let file_id = file_id.ok_or(ApiError::FileNotFound)?;
    let file = transfer.file(file_id).ok_or(ApiError::FileNotFound)?;
    Ok(Json(AddFileResponse {
        file_id,
        chunk_size,
        chunks: file.grid().chunk_count(),
    }))
}

/// The stored name of a file in an encrypted transfer: base64url text only.
fn sanitise_opaque_name(raw: &str) -> Result<String, ApiError> {
    let name = raw.trim();
    let usable = !name.is_empty()
        && name.len() <= 1024
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if usable {
        Ok(name.to_string())
    } else {
        Err(ApiError::BadRequest("the file name is not usable"))
    }
}

/// Most chunks one file may be cut into (500 GB at the default chunk size).
const MAX_CHUNKS_PER_FILE: u64 = 100_000;

/// Nimmt an, was ein Browser schickt, und gibt zurueck, was wir speichern:
/// Ordner ja, Ausbruch aus dem eigenen Verzeichnis nein.
pub(crate) fn sanitise_file_name(raw: &str) -> Result<String, ApiError> {
    let cleaned = raw.trim().replace('\\', "/");
    let parts: Vec<&str> = cleaned
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    let joined = parts.join("/");
    let usable = !parts.is_empty()
        && parts.len() <= 16
        && !parts.contains(&"..")
        && joined.chars().count() <= 255
        && !parts.iter().any(|part| part.chars().any(char::is_control));
    if !usable {
        return Err(ApiError::BadRequest("the file name is not usable"));
    }
    Ok(joined)
}

/// Chunks are taken while a transfer is uploading and not a moment longer.
/// Afterwards the bytes are final: they have been scanned, mailed about and
/// possibly downloaded, and replacing one would swap the file under all of that.
async fn put_chunk(
    State(state): State<AppState>,
    user: auth::CurrentUser,
    scopes: apikeys::ApiScopes,
    Path((id, file_id, index)): Path<(TransferId, FileId, u64)>,
    body: Bytes,
) -> Result<StatusCode, ApiError> {
    apikeys::require(&scopes, apikeys::SCOPE_WRITE, user.0.is_some())?;
    let upload_lock = state.upload_lock(id);
    let _upload_guard = upload_lock.read().await;
    // Chunks remain parallel, but two requests for the same chunk are ordered.
    // This makes an accepted chunk immutable even if membership is revoked
    // while another request for that index is already in flight.
    let stripe = (file_id.as_uuid().as_u128() as usize ^ index as usize) & 63;
    let _chunk_guard = state.chunk_writes[stripe].lock().await;
    let mut transfer = state.transfers.get(id)?.ok_or(ApiError::TransferNotFound)?;
    organizations::require_write(&state, user.0.as_ref(), &transfer)?;
    let actor = user.0.as_ref().map(|user| user.id.as_str());
    if transfer.expire_if_due(OffsetDateTime::now_utc()) {
        return Err(ApiError::Transfer(TransferError::Expired));
    }
    if state.is_completing(id) {
        return Err(ApiError::Transfer(TransferError::NotUploading));
    }
    let expected = transfer
        .file(file_id)
        .ok_or(ApiError::FileNotFound)?
        .grid()
        .chunk_len(index)
        .map_err(|_| ApiError::Transfer(TransferError::ChunkNotInFile { index }))?;
    // Checked again inside the transaction below; this one keeps the bytes of a
    // refused chunk off the disk in the usual case.
    if !matches!(transfer.state(), TransferState::Uploading) {
        return Err(ApiError::Transfer(TransferError::NotUploading));
    }

    if body.len() as u64 != expected {
        return Err(ApiError::ChunkLength {
            actual: body.len() as u64,
            expected,
        });
    }

    if transfer.organization().is_some()
        && transfer
            .file(file_id)
            .is_some_and(|file| file.has_chunk(index))
    {
        if state.store.get_chunk(id, file_id, index).await?.as_slice() == body.as_ref() {
            return Ok(StatusCode::NO_CONTENT);
        }
        return Err(ApiError::BadRequest("chunk already received"));
    }

    state.store.put_chunk(id, file_id, index, &body).await?;
    state
        .transfers
        .modify_as(id, actor, &mut |t| t.receive_chunk(file_id, index))?;
    Ok(StatusCode::NO_CONTENT)
}

async fn complete(
    State(state): State<AppState>,
    user: auth::CurrentUser,
    scopes: apikeys::ApiScopes,
    Path(id): Path<TransferId>,
    body: Bytes,
) -> Result<Json<TransferView>, ApiError> {
    apikeys::require(&scopes, apikeys::SCOPE_WRITE, user.0.is_some())?;
    let upload_lock = state.upload_lock(id);
    let _upload_guard = upload_lock.write().await;
    let expected: CompleteBody = if body.is_empty() {
        CompleteBody::default()
    } else {
        serde_json::from_slice(&body)
            .map_err(|_| ApiError::BadRequest("the complete body is not valid JSON"))?
    };
    // While the scan runs no chunk may be replaced, and a second `complete` for
    // the same transfer has nothing to add.
    let Some(_completing) = state.begin_completing(id) else {
        return Err(ApiError::Transfer(TransferError::NotUploading));
    };
    let transfer = state.transfers.get(id)?.ok_or(ApiError::TransferNotFound)?;
    organizations::require_write(&state, user.0.as_ref(), &transfer)?;
    let actor = user.0.as_ref().map(|user| user.id.as_str());
    let mut checked = transfer.clone();

    match checked.complete() {
        Ok(()) => {
            let mut actual_hashes: HashMap<FileId, String> = HashMap::new();
            if !expected.sha256.is_empty() {
                for file in checked.files() {
                    let key = file.id().to_string();
                    if let Some(want) = expected.sha256.get(&key) {
                        let want = want.trim();
                        if want.len() != 64 || !want.bytes().all(|b| b.is_ascii_hexdigit()) {
                            return Err(ApiError::BadRequest(
                                "the sha256 value is not a hex digest",
                            ));
                        }
                    }
                }
                let known: Vec<String> = checked
                    .files()
                    .iter()
                    .map(|file| file.id().to_string())
                    .collect();
                if expected
                    .sha256
                    .keys()
                    .any(|key| !known.iter().any(|id| id == key))
                {
                    return Err(ApiError::BadRequest(
                        "the sha256 map names a file that is not in this transfer",
                    ));
                }
            }
            for file in checked.files() {
                let mut hasher = sendwerk_core::digest::Sha256Hasher::new();
                for index in 0..file.grid().chunk_count() {
                    let permit =
                        state
                            .read_slots
                            .clone()
                            .acquire_owned()
                            .await
                            .map_err(|error| {
                                ApiError::Store(StoreError::Io {
                                    path: std::path::PathBuf::from("read slots"),
                                    source: std::io::Error::other(error.to_string()),
                                })
                            })?;
                    let bytes = state.store.get_chunk(id, file.id(), index).await?;
                    drop(permit);
                    hasher.update(&bytes);
                }
                let actual = hasher.finish_hex();
                if let Some(want) = expected.sha256.get(&file.id().to_string()) {
                    let want = want.trim().to_ascii_lowercase();
                    if want != actual {
                        tracing::warn!(
                            file = %file.name(),
                            expected = %want,
                            actual = %actual,
                            "upload digest mismatch"
                        );
                        state.transfers.modify_as(id, actor, &mut |t| {
                            t.close();
                            Ok(())
                        })?;
                        return Err(ApiError::DigestMismatch {
                            file: file.name().to_string(),
                        });
                    }
                }
                actual_hashes.insert(file.id(), actual);
            }
            // Vor dem Link wird geprueft, nicht danach: was schon als krank
            // bekannt ist, geht nicht raus.
            // Ciphertext cannot be scanned: for an encrypted transfer the scan is
            // skipped, which is the price of the server never seeing the files.
            let scanner = state.scanner.clone().filter(|_| !checked.is_encrypted());
            if let Some(scanner) = scanner {
                match scan::scan_transfer(&scanner, &state.store, &checked).await {
                    Ok(scan::Verdict::Clean) => {}
                    Ok(scan::Verdict::Infected(what)) => {
                        tracing::warn!(%what, "upload refused by the scanner");
                        state.transfers.modify_as(id, actor, &mut |t| {
                            t.close();
                            Ok(())
                        })?;
                        return Err(ApiError::Infected(what));
                    }
                    Err(error) => {
                        // Ein nicht erreichbarer Scanner darf keinen Upload
                        // stillschweigend durchlassen.
                        tracing::warn!(%error, "the scanner failed, refusing the upload");
                        state.transfers.modify_as(id, actor, &mut |t| {
                            t.close();
                            Ok(())
                        })?;
                        return Err(ApiError::ScanUnavailable(error.to_string()));
                    }
                }
            }
            // Sign the checked snapshot before making it available; publish both atomically.
            for (file_id, hash) in &actual_hashes {
                if let Some(file) = checked.file_mut(*file_id) {
                    file.set_sha256(Some(hash.clone()));
                }
            }
            let scan_state = if checked.is_encrypted() {
                "not_applicable_encrypted"
            } else if state.scanner.is_some() {
                "clean"
            } else {
                "not_configured"
            };
            let envelope = state.sign_receipt_for(&checked, scan_state)?;
            let actor = user.0.as_ref().map_or("", |u| u.id.as_str());
            let transfer = state
                .transfers
                .modify_audited_as(id, Some(actor), &mut |t| {
                    for (file_id, hash) in &actual_hashes {
                        if let Some(file) = t.file_mut(*file_id) {
                            file.set_sha256(Some(hash.clone()));
                        }
                    }
                    t.complete()?;
                    t.set_receipt(Some(envelope.clone()));
                    Ok(Some(sendwerk_db::AuditEntry {
                        at: OffsetDateTime::now_utc().unix_timestamp(),
                        transfer_id: id.to_string(),
                        kind: "transfer.completed".to_string(),
                        actor: if t.organization().is_some() {
                            actor.to_string()
                        } else {
                            t.owner().unwrap_or("anonymous").to_string()
                        },
                        file_id: None,
                        file_name: None,
                        detail: Some(json!({
                            "files": t.files().iter().map(|file| json!({
                                "name": file.name(),
                                "size": file.size(),
                                "sha256": file.sha256(),
                            })).collect::<Vec<_>>(),
                            "scan": scan_state,
                            "profile": state.profile.as_str(),
                        })),
                    }))
                })?;

            if transfer.has_code() {
                // A code transfer never mails the link. A fresh 8-digit code is
                // issued and only its argon2 hash is stored; the mail carries
                // the code and the neutral reference, nothing else.
                let code = random_digits(sendwerk_core::CODE_LENGTH);
                let hash = match auth::hash_async(&code).await {
                    Ok(hash) => hash,
                    Err(_) => {
                        return Err(ApiError::BadRequest("the access code could not be stored"));
                    }
                };
                let issued = OffsetDateTime::now_utc();
                let transfer = state.transfers.modify(id, &mut |t| {
                    t.issue_code(hash.clone(), issued);
                    Ok(())
                })?;
                let _ = state.db.record_event("code.issued", "system", id.as_ref());
                if let Some(mailer) = state.mailer.clone() {
                    let snapshot = transfer.clone();
                    let lang = mail::Lang::parse(transfer.lang().unwrap_or("de"));
                    tokio::spawn(async move {
                        match mail::send_code(&mailer, &snapshot, &code, lang).await {
                            Ok(()) => tracing::info!("access code mail sent"),
                            Err(error) => tracing::warn!(%error, "sending the access code failed"),
                        }
                    });
                }
                return Ok(Json(view(&transfer)));
            }

            if let Some(mailer) = state.mailer.clone() {
                let snapshot = transfer.clone();
                let lang = mail::Lang::parse(transfer.lang().unwrap_or("de"));
                tokio::spawn(async move {
                    match mail::send_links(&mailer, &snapshot, lang).await {
                        Ok(0) => {}
                        Ok(count) => tracing::info!(count, "link mails sent"),
                        Err(error) => tracing::warn!(%error, "sending link mails failed"),
                    }
                });
            }

            Ok(Json(view(&transfer)))
        }
        Err(TransferError::IncompleteFile { .. }) => Err(ApiError::Incomplete {
            pending: checked.incomplete(),
        }),
        Err(other) => Err(ApiError::Transfer(other)),
    }
}

/// How many chunks are read ahead while one is being written out. Four hides the
/// round trip to a bucket without holding much: four chunks of 5 MB is 20 MB, and
/// the read slots still cap the total. With one chunk at a time a download from
/// S3 ran at 12 MB/s, because every chunk cost a request and nothing overlapped.
const DOWNLOAD_PREFETCH: usize = 4;

/// One byte range, inclusive on both ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ByteRange {
    start: u64,
    end: u64,
}

impl ByteRange {
    fn len(self) -> u64 {
        self.end - self.start + 1
    }
}

/// `Range: bytes=...`. A single range is honoured, a multi range request gets the
/// whole file, which is a legal answer and saves the multipart encoding. `Err`
/// means the range cannot be satisfied and the caller answers 416.
fn parse_range(headers: &HeaderMap, size: u64) -> Result<Option<ByteRange>, ()> {
    let Some(raw) = headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok())
    else {
        return Ok(None);
    };
    let Some(spec) = raw.trim().strip_prefix("bytes=") else {
        return Ok(None);
    };
    if size == 0 || spec.contains(',') {
        return Ok(None);
    }
    let (from, to) = spec.split_once('-').ok_or(())?;
    let (from, to) = (from.trim(), to.trim());
    if from.is_empty() {
        // "bytes=-500": the last 500 bytes.
        let wanted: u64 = to.parse().map_err(|_| ())?;
        if wanted == 0 {
            return Err(());
        }
        let len = wanted.min(size);
        return Ok(Some(ByteRange {
            start: size - len,
            end: size - 1,
        }));
    }
    let start: u64 = from.parse().map_err(|_| ())?;
    if start >= size {
        return Err(());
    }
    let end = if to.is_empty() {
        size - 1
    } else {
        to.parse::<u64>().map_err(|_| ())?.min(size - 1)
    };
    if end < start {
        return Err(());
    }
    Ok(Some(ByteRange { start, end }))
}

/// Cuts the part of one chunk that falls inside the requested range.
fn slice_chunk(bytes: Vec<u8>, chunk_start: u64, start: u64, end: u64) -> Option<Vec<u8>> {
    let from = start.saturating_sub(chunk_start) as usize;
    let to = (end + 1)
        .saturating_sub(chunk_start)
        .min(bytes.len() as u64) as usize;
    // Move whole chunks into the stream. Copy only boundary fragments so
    // a small range does not keep a whole chunk alive while the client reads.
    if from >= to {
        None
    } else if from == 0 && to == bytes.len() {
        Some(bytes)
    } else {
        Some(bytes[from..to].to_vec())
    }
}

/// One chunk on its way, index and task.
type PendingChunk = (
    u64,
    tokio::task::JoinHandle<Result<Vec<u8>, String>>,
    tokio::sync::OwnedSemaphorePermit,
);

fn spawn_chunk(
    store: Arc<dyn ChunkStore>,
    slots: Arc<tokio::sync::Semaphore>,
    id: TransferId,
    file_id: FileId,
    index: u64,
) -> tokio::task::JoinHandle<Result<Vec<u8>, String>> {
    tokio::spawn(async move {
        let permit = slots.acquire_owned().await.map_err(|e| e.to_string())?;
        let out = store
            .get_chunk(id, file_id, index)
            .await
            .map_err(|error| error.to_string());
        drop(permit);
        out
    })
}

async fn download(
    State(state): State<AppState>,
    Path((id, file_id)): Path<(TransferId, FileId)>,
    headers: HeaderMap,
) -> Response {
    let copy = ui::copy_for(&lang_of(&headers, &HashMap::new()));
    match serve_file(state, id, file_id, headers.clone(), true).await {
        Ok(response) => response,
        Err(error) => error_for(error, &copy, &headers),
    }
}

/// Ein Browser, der auf einen Link klickt, will eine Seite sehen, kein JSON.
/// Vorher stand nach dem erreichten Downloadlimit ein roher JSON-Rumpf im
/// Fenster, waehrend dieselbe Lage auf der Seite als Satz stand.
fn wants_html(headers: &HeaderMap) -> bool {
    headers
        .get(header::ACCEPT)
        .and_then(|value| value.to_str().ok())
        // Ohne Accept-Kopf ist es ein Skript oder curl, und die wollen JSON.
        // Nur was ausdruecklich HTML will, bekommt eine Seite.
        .is_some_and(|accept| accept.contains("text/html"))
}

fn error_for(error: ApiError, copy: &ui::Copy, headers: &HeaderMap) -> Response {
    if !wants_html(headers) {
        return error.into_response();
    }
    let text = match &error {
        ApiError::Locked => copy.popup_locked,
        ApiError::Transfer(sendwerk_core::TransferError::DownloadLimitReached) => copy.popup_limit,
        ApiError::Transfer(sendwerk_core::TransferError::Expired) => copy.popup_expired,
        ApiError::Transfer(sendwerk_core::TransferError::NotAvailable) => copy.popup_closed,
        ApiError::TransferNotFound => copy.popup_missing,
        _ => copy.popup_failed,
    };
    let mut response = html(ui::error_page(copy, copy.download_title, text));
    *response.status_mut() = error.status();
    response
}

/// GET /t/{id}/view/{file_id}: ansehen statt herunterladen. Zaehlt nicht als
/// Download, sonst waere ein Blick auf ein Foto ein verbrauchter Download.
async fn view_file(
    State(state): State<AppState>,
    Path((id, file_id)): Path<(TransferId, FileId)>,
    headers: HeaderMap,
) -> Response {
    let copy = ui::copy_for(&lang_of(&headers, &HashMap::new()));
    // Viewing is free of the counter, so on a link with a limit it is not
    // offered: "one download" would otherwise mean one download and any number
    // of looks at the full file.
    match state.transfers.get(id) {
        Ok(Some(transfer)) if transfer.policy().max_downloads() > 0 || transfer.is_encrypted() => {
            return error_for(ApiError::Forbidden, &copy, &headers);
        }
        _ => {}
    }
    match serve_file(state, id, file_id, headers.clone(), false).await {
        Ok(response) => response,
        Err(error) => error_for(error, &copy, &headers),
    }
}

// A bounded, single-use continuation of one counted encrypted download.
struct ResumeTicket {
    transfer: TransferId,
    file: FileId,
    expires: i64,
    offset: u64,
    retries: u8,
}

async fn serve_file(
    state: AppState,
    id: TransferId,
    file_id: FileId,
    headers: HeaderMap,
    count: bool,
) -> Result<Response, ApiError> {
    let mut grant_actor: Option<String> = None;
    let (size, name, chunk_size, sha256, encrypted) = {
        let mut transfer = state.transfers.get(id)?.ok_or(ApiError::TransferNotFound)?;
        if !link_unlocked(&headers, &transfer) {
            return Err(ApiError::Locked);
        }
        if let Some(grant) = grant_from_headers(&headers, &transfer) {
            if grant.revoked_at.is_some() {
                return Err(ApiError::Transfer(TransferError::GrantRevoked));
            }
            if !count {
                let max = grant.effective_max(transfer.policy());
                if max > 0 {
                    return Err(ApiError::Transfer(TransferError::GrantLimitReached));
                }
            }
        }
        // Expiry is applied here, on read: a transfer that ran out is gone even
        // when the sweep has not marked it yet.
        if transfer.state() == TransferState::Expired
            || transfer.expire_if_due(OffsetDateTime::now_utc())
        {
            return Err(ApiError::Transfer(TransferError::Expired));
        }
        if !matches!(transfer.state(), TransferState::Available) {
            return Err(ApiError::Transfer(TransferError::NotAvailable));
        }
        // A look at a file is no download, but it is not a way around the limit
        // either: once the downloads are used up, the preview is closed as well.
        if !count && transfer.policy().max_downloads() > 0 {
            return Err(ApiError::Transfer(TransferError::DownloadLimitReached));
        }
        let file = transfer.file(file_id).ok_or(ApiError::FileNotFound)?;
        (
            file.size(),
            file.name().to_string(),
            file.grid().chunk_size(),
            file.sha256().map(str::to_string),
            transfer.is_encrypted(),
        )
    };

    let range = match parse_range(&headers, size) {
        Ok(range) => range,
        Err(()) => {
            let mut response = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
            if let Ok(value) = format!("bytes */{size}").parse() {
                response.headers_mut().insert(header::CONTENT_RANGE, value);
            }
            return Ok(response);
        }
    };
    let (start, end) = range.map_or((0, size.saturating_sub(1)), |r| (r.start, r.end));
    let resume_header = headers
        .get("x-sendwerk-resume")
        .and_then(|v| v.to_str().ok());
    let mut continuation = None;
    let now = OffsetDateTime::now_utc().unix_timestamp();
    if let Some(token) = resume_header.filter(|token| *token != "new") {
        if !count || !encrypted || range.is_none() || start == 0 || end != size - 1 {
            return Err(ApiError::Forbidden);
        }
        let mut tickets = state
            .resume_tickets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let valid = tickets.get(token).is_some_and(|ticket| {
            ticket.transfer == id
                && ticket.file == file_id
                && ticket.expires > now
                && ticket.retries > 0
                && start >= ticket.offset
        });
        if !valid {
            return Err(ApiError::Forbidden);
        }
        let mut ticket = tickets.remove(token).ok_or(ApiError::Forbidden)?;
        ticket.offset = start;
        ticket.retries -= 1;
        continuation = Some(ticket);
    }
    let resumed = continuation.is_some();
    let first_index = start / chunk_size;
    let last_index = end / chunk_size;

    // The first chunk is read before the response exists. If it is gone, the
    // client gets a 410 with a sentence instead of a stream that dies halfway,
    // and the transfer is not counted as downloaded.
    let first = {
        let permit = state
            .read_slots
            .clone()
            .acquire_owned()
            .await
            .map_err(|error| {
                ApiError::Store(StoreError::Io {
                    path: std::path::PathBuf::from("read slots"),
                    source: std::io::Error::other(error.to_string()),
                })
            })?;
        let bytes = state.store.get_chunk(id, file_id, first_index).await?;
        drop(permit);
        bytes
    };

    let mut counted: Option<Transfer> = None;
    if count && !resumed {
        // Check and count in one transaction: two downloads at the same moment
        // cannot both take the last one.
        let now = OffsetDateTime::now_utc();
        let mut notify = false;
        let grant_token = grant_from_headers(
            &headers,
            &state.transfers.get(id)?.ok_or(ApiError::TransferNotFound)?,
        )
        .map(|grant| grant.token);
        let after = state.transfers.modify_audited(id, &mut |transfer| {
            transfer.expire_if_due(now);
            if !transfer.grants().is_empty() && grant_token.is_none() {
                return Err(TransferError::GrantUnknown);
            }
            if let Some(token) = &grant_token {
                let registered = transfer.register_grant_download(token, now)?;
                grant_actor = Some(registered.email);
            }
            transfer.register_download(now)?;
            // Ein Absender, der nie erfaehrt, dass es angekommen ist, ruft an.
            // Genau einmal, beim ersten Download, damit hinterher niemand
            // zugeschuettet wird.
            notify = state.mailer.is_some()
                && transfer.downloads() == 1
                && !transfer.notified_download()
                && transfer.owner().is_some();
            if notify {
                transfer.mark_download_notified();
            }
            let actor = grant_actor
                .clone()
                .or_else(|| transfer.code_recipient().map(str::to_string))
                .unwrap_or_else(|| "link".to_string());
            Ok(Some(sendwerk_db::AuditEntry {
                at: now.unix_timestamp(),
                transfer_id: id.to_string(),
                kind: "file.download_started".to_string(),
                actor,
                file_id: Some(file_id.to_string()),
                file_name: Some(name.clone()),
                detail: Some(json!({
                    "downloads": transfer.downloads(),
                    "bytes": range.map_or(size, ByteRange::len),
                })),
            }))
        })?;
        if notify
            && let (Some(mailer), Some(owner)) = (state.mailer.clone(), after.owner())
            && let Ok(Some(user)) = state.db.user_by_id(owner)
        {
            let snapshot = after.clone();
            let to = user.email.clone();
            let lang = mail::Lang::parse(after.lang().unwrap_or("de"));
            tokio::spawn(async move {
                let text = mail::download_notice(&snapshot, &lang);
                let subject = mail::download_subject(&lang);
                if let Err(error) = mail::send_notice(&mailer, &to, &subject, &text).await {
                    tracing::warn!(%error, "download notice failed");
                }
            });
        }
        counted = Some(after);
    }

    let store = Arc::clone(&state.store);
    let slots = Arc::clone(&state.read_slots);
    let prefetch = Arc::clone(&state.prefetch_slots);
    let body = async_stream::stream! {
        if let Some(part) = slice_chunk(first, first_index * chunk_size, start, end) {
            yield Ok::<Vec<u8>, std::io::Error>(part);
        }
        let mut queued = first_index + 1;
        let mut pending: std::collections::VecDeque<PendingChunk> =
            std::collections::VecDeque::new();
        while queued <= last_index || !pending.is_empty() {
            while queued <= last_index && pending.len() < DOWNLOAD_PREFETCH {
                let Ok(permit) = prefetch.clone().try_acquire_owned() else {
                    break;
                };
                pending.push_back((
                    queued,
                    spawn_chunk(Arc::clone(&store), Arc::clone(&slots), id, file_id, queued),
                    permit,
                ));
                queued += 1;
            }
            let (index, handle) = if let Some((index, task, permit)) = pending.pop_front() {
                drop(permit);
                (index, task)
            } else {
                let index = queued;
                queued += 1;
                (index, spawn_chunk(Arc::clone(&store), Arc::clone(&slots), id, file_id, index))
            };
            match handle.await {
                Ok(Ok(bytes)) => {
                    if let Some(part) = slice_chunk(bytes, index * chunk_size, start, end) {
                        yield Ok(part);
                    }
                }
                Ok(Err(error)) => {
                    tracing::warn!(%error, "reading a chunk failed mid download");
                    yield Err(std::io::Error::other(error));
                    break;
                }
                Err(error) => {
                    tracing::warn!(%error, "chunk task failed");
                    yield Err(std::io::Error::other(error.to_string()));
                    break;
                }
            }
        }
    };

    // Ein Ereignis je Download, damit die eigene Seite die Historie zeigen kann.
    // Die Mail dagegen geht genau einmal raus, beim ersten Download, im Block
    // oben: eine Mail pro Download ist Spam, keine Mail ist schlimmer.
    if let Some(transfer) = counted {
        let actor = grant_actor
            .clone()
            .or_else(|| transfer.code_recipient().map(str::to_string))
            .unwrap_or_else(|| "link".to_string());
        if let Some(recipient) = transfer.code_recipient() {
            // The audit trail asks who downloaded and when. For a code transfer
            // the bound address is the closest thing to a person, and the
            // transfer id is the subject.
            let _ = state
                .db
                .record_event("transfer.downloaded", recipient, transfer.id().as_ref());
        } else if let Some(owner) = transfer.owner().map(str::to_string) {
            let _ = state.db.record_event("transfer.downloaded", &actor, &owner);
        }
    }

    let resume_token =
        if count && encrypted && (resumed || (resume_header == Some("new") && range.is_none())) {
            let ticket = continuation.unwrap_or(ResumeTicket {
                transfer: id,
                file: file_id,
                expires: now + 1800,
                offset: 0,
                retries: 6,
            });
            let mut tickets = state
                .resume_tickets
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            tickets.retain(|_, ticket| ticket.expires > now);
            if tickets.len() < 4096 && ticket.retries > 0 {
                let token = auth::new_token();
                tickets.insert(token.clone(), ticket);
                Some(token)
            } else {
                None
            }
        } else {
            None
        };
    let length = range.map_or(size, ByteRange::len);
    let stream = axum::body::Body::from_stream(body);
    let mut response = if count {
        attachment_with_range(
            stream,
            &name,
            "application/octet-stream",
            length,
            range,
            size,
        )
    } else {
        inline_with_range(stream, &name, content_type_for(&name), length, range, size)
    };
    if let Some(token) = resume_token.and_then(|token| token.parse().ok()) {
        response.headers_mut().insert("x-sendwerk-resume", token);
    }
    if let Some(sha256) = sha256
        && let Ok(value) = sha256.parse()
    {
        response.headers_mut().insert("x-sendwerk-sha256", value);
    }
    Ok(response)
}

/// Was ein Browser anzeigen kann, ohne dass es heruntergeladen wird.
fn content_type_for(name: &str) -> &'static str {
    match name
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
    {
        Some(ext) => match ext.as_str() {
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "gif" => "image/gif",
            "webp" => "image/webp",
            "avif" => "image/avif",
            // Deliberately not here: an SVG can carry script, and shown inline
            // from this origin it would run with the visitor's session.
            "pdf" => "application/pdf",
            "mp4" | "m4v" => "video/mp4",
            "webm" => "video/webm",
            "mp3" => "audio/mpeg",
            "m4a" => "audio/mp4",
            "ogg" => "audio/ogg",
            "txt" | "md" | "csv" | "log" | "json" | "xml" => "text/plain; charset=utf-8",
            _ => "application/octet-stream",
        },
        None => "application/octet-stream",
    }
}

fn inline_with_range(
    body: axum::body::Body,
    name: &str,
    content_type: &'static str,
    length: u64,
    range: Option<ByteRange>,
    total: u64,
) -> Response {
    let safe = name.replace(['"', '\r', '\n'], "");
    let mut response = body.into_response();
    let headers = response.headers_mut();
    if let Ok(value) = content_type.parse() {
        headers.insert(header::CONTENT_TYPE, value);
    }
    if let Ok(value) = format!("inline; filename=\"{safe}\"").parse() {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    if let Ok(value) = length.to_string().parse() {
        headers.insert(header::CONTENT_LENGTH, value);
    }
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if let Some(range) = range {
        *response.status_mut() = StatusCode::PARTIAL_CONTENT;
        let value: Result<HeaderValue, _> =
            format!("bytes {}-{}/{total}", range.start, range.end).parse();
        if let Ok(value) = value {
            response.headers_mut().insert(header::CONTENT_RANGE, value);
        }
    }
    response
}

/// The response for a file, whole or as one range. `Accept-Ranges` is what tells
/// a client that it may ask for a part and resume where it stopped.
fn attachment_with_range(
    body: axum::body::Body,
    name: &str,
    content_type: &str,
    length: u64,
    range: Option<ByteRange>,
    total: u64,
) -> Response {
    let mut response = attachment_stream(body, name, content_type, length);
    response
        .headers_mut()
        .insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Some(range) = range {
        *response.status_mut() = StatusCode::PARTIAL_CONTENT;
        if let Ok(value) = format!("bytes {}-{}/{total}", range.start, range.end).parse() {
            response.headers_mut().insert(header::CONTENT_RANGE, value);
        }
    }
    response
}

fn attachment_stream(
    body: axum::body::Body,
    name: &str,
    content_type: &str,
    size: u64,
) -> Response {
    let safe = name.replace(['"', '\r', '\n'], "");
    let disposition = format!(
        "attachment; filename=\"{safe}\"; filename*=UTF-8''{}",
        encode(&safe)
    );
    let mut response = body.into_response();
    let headers = response.headers_mut();
    if let Ok(value) = content_type.parse() {
        headers.insert(header::CONTENT_TYPE, value);
    }
    if let Ok(value) = disposition.parse() {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    headers.insert(header::CONTENT_LENGTH, size.into());
    response
}

/// Minimal percent encoding for the filename parameter of Content-Disposition.
fn encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char);
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// Everything in one archive. Counts as one download, because it is one action
/// from the recipient's side.
async fn zip_download(
    State(state): State<AppState>,
    Path(id): Path<TransferId>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    // Ohne Auswahl ist es der ganze Transfer, mit Auswahl nur das Angehakte.
    // Die Reihenfolge bleibt die des Transfers, nicht die der Klicks.
    let wanted: Option<Vec<String>> = query
        .get("files")
        .map(|list| {
            list.split(',')
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_string)
                .collect()
        })
        .filter(|ids: &Vec<String>| !ids.is_empty());
    let copy = ui::copy_for(&lang_of(&headers, &HashMap::new()));
    match zip_inner(state, id, headers.clone(), wanted).await {
        Ok(response) => response,
        Err(error) => error_for(error, &copy, &headers),
    }
}

async fn zip_inner(
    state: AppState,
    id: TransferId,
    headers: HeaderMap,
    wanted: Option<Vec<String>>,
) -> Result<Response, ApiError> {
    let (files, transfer_name, length) = {
        let mut transfer = state.transfers.get(id)?.ok_or(ApiError::TransferNotFound)?;
        if !link_unlocked(&headers, &transfer) {
            return Err(ApiError::Locked);
        }
        if let Some(grant) = grant_from_headers(&headers, &transfer)
            && grant.revoked_at.is_some()
        {
            return Err(ApiError::Transfer(TransferError::GrantRevoked));
        }
        // An archive of ciphertext opens nothing. Each file is decrypted in the
        // browser, one by one.
        if transfer.is_encrypted() {
            return Err(ApiError::Forbidden);
        }
        let now = OffsetDateTime::now_utc();
        if transfer.state() == TransferState::Expired || transfer.expire_if_due(now) {
            return Err(ApiError::Transfer(TransferError::Expired));
        }
        if !matches!(transfer.state(), TransferState::Available) {
            return Err(ApiError::Transfer(TransferError::NotAvailable));
        }

        let files: Vec<(FileId, String, u64, u64)> = transfer
            .files()
            .iter()
            .filter(|file| match &wanted {
                Some(ids) => ids.iter().any(|id| id == &file.id().to_string()),
                None => true,
            })
            .map(|file| {
                (
                    file.id(),
                    file.name().to_string(),
                    file.size(),
                    file.grid().chunk_count(),
                )
            })
            .collect();

        // Eine Auswahl, die nichts trifft, ist ein Tippfehler in der URL und
        // keine leere Datei: lieber ein Fehler als ein Archiv mit nichts drin.
        if files.is_empty() {
            return Err(ApiError::BadRequest(
                "the selection matches no file in this transfer",
            ));
        }

        // Refuse before the download is counted: an archive that cannot be
        // written correctly should not cost the sender one of their downloads.
        let planned: Vec<(String, u64)> = files
            .iter()
            .map(|(_, name, size, _)| (name.clone(), *size))
            .collect();
        let length = zip::archive_size(&planned);
        if length > zip::MAX_ARCHIVE_BYTES {
            return Err(ApiError::ArchiveTooLarge);
        }

        let grant_token = grant_from_headers(
            &headers,
            &state.transfers.get(id)?.ok_or(ApiError::TransferNotFound)?,
        )
        .map(|grant| grant.token);
        let mut zip_actor: Option<String> = None;
        state.transfers.modify_audited(id, &mut |t| {
            if !t.grants().is_empty() && grant_token.is_none() {
                return Err(TransferError::GrantUnknown);
            }
            if let Some(token) = &grant_token {
                zip_actor = Some(t.register_grant_download(token, now)?.email);
            }
            t.register_download(now)?;
            Ok(Some(sendwerk_db::AuditEntry {
                at: now.unix_timestamp(),
                transfer_id: id.to_string(),
                kind: "archive.download_started".to_string(),
                actor: zip_actor.clone().unwrap_or_else(|| "link".to_string()),
                file_id: None,
                file_name: None,
                detail: Some(json!({
                    "files": files.iter().map(|(_, name, _, _)| name.clone()).collect::<Vec<_>>(),
                })),
            }))
        })?;
        (
            files,
            format!("sendwerk-{}.zip", &id.to_string()[..8]),
            length,
        )
    };

    // One chunk at a time, never the whole transfer: the archive is written as
    // it is read.
    let store = Arc::clone(&state.store);
    let slots = Arc::clone(&state.read_slots);
    let body = async_stream::stream! {
        let mut archive = zip::Zip::new();
        for (file_id, name, _, chunks) in files {
            yield Ok::<Vec<u8>, std::io::Error>(archive.begin(&name));
            let mut crc = zip::Crc32::new();
            let mut written = 0u64;
            let mut failed = false;
            for index in 0..chunks {
                let permit = slots.clone().acquire_owned().await;
                let chunk = store.get_chunk(id, file_id, index).await;
                drop(permit);
                match chunk {
                    Ok(bytes) => {
                        crc.update(&bytes);
                        written += bytes.len() as u64;
                        yield Ok(bytes);
                    }
                    Err(error) => {
                        tracing::warn!(%error, "reading a chunk failed while zipping");
                        yield Err(std::io::Error::other(error.to_string()));
                        failed = true;
                        break;
                    }
                }
            }
            if failed {
                break;
            }
            yield Ok(archive.end_entry(crc.finish(), written));
        }
        yield Ok(archive.finish());
    };

    Ok(attachment_stream(
        axum::body::Body::from_stream(body),
        &transfer_name,
        "application/zip",
        length,
    ))
}

pub async fn serve(
    store: Arc<dyn ChunkStore>,
    db: Arc<Store>,
    address: &str,
) -> std::io::Result<()> {
    // On a platform that starts the container for someone else (PikaPods, Elestio,
    // a stack file) nobody sets an access code by hand before the first start.
    // Without one, a pod with authentication on would have no way in: the register
    // page is behind the gate. So the first start writes a random code next to the
    // database and prints it once, and every later start reads it back. Removing
    // the file and dropping the flag is the way back to an open instance.
    // Eine Demo hat einen fertigen Zugang, keinen offenen. Wer ihn teilt, teilt
    // eine Instanz, die jede Stunde leer ist, also nichts, was jemandem gehoert.
    let auth_required_early = auth_required_from_env();
    let demo = matches!(
        std::env::var("SENDWERK_DEMO").as_deref(),
        Ok("1" | "true" | "yes")
    );
    if demo && auth_required_early {
        let email =
            std::env::var("SENDWERK_DEMO_EMAIL").unwrap_or_else(|_| "demo@sendwerk.local".into());
        let password = std::env::var("SENDWERK_DEMO_PASSWORD").unwrap_or_else(|_| "demo".into());
        match db.user_by_email(&email) {
            Ok(Some(mut user)) => {
                if let Ok(hash) = auth::hash_async(&password).await {
                    user.password_hash = Some(hash);
                    let _ = db.upsert_user(&user);
                }
            }
            _ => {
                if let Ok(hash) = auth::hash_async(&password).await {
                    let mut user = sendwerk_db::User::new(&email, "Demo", Some(hash));
                    user.admin = true;
                    let _ = db.upsert_user(&user);
                    tracing::info!(%email, "demo account created");
                }
            }
        }
    }

    // The same default as `auth_required` below: closed unless switched off. The
    // two used to differ, so a bare start had no access code but also no
    // sign-in wall, and anyone could register.
    let access_code = match std::env::var("SENDWERK_ACCESS_CODE")
        .ok()
        .filter(|code| !code.trim().is_empty())
    {
        Some(code) => Some(code),
        None => first_run_access_code(
            auth_required_early,
            std::path::Path::new(
                &std::env::var("SENDWERK_DB").unwrap_or_else(|_| "data/transfers.db".to_string()),
            ),
        ),
    };
    let mailer = match mail::MailerConfig::from_env() {
        Ok(config) => config,
        Err(error) => {
            tracing::warn!(%error, "mail configuration invalid; mail disabled");
            None
        }
    };
    if mailer.is_some() {
        tracing::info!("mail is configured");
    }
    let sweep_seconds = std::env::var("SENDWERK_SWEEP_SECONDS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(300);

    let chunk_size = std::env::var("SENDWERK_CHUNK_SIZE")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(sendwerk_core::chunk::DEFAULT_CHUNK_SIZE);

    // Ein offener Dienst ist der Ausnahmefall, nicht der Anfangszustand: wer
    // die Instanz ins Netz stellt und nichts setzt, bekommt eine Tuer mit
    // Schloss. Zum Aufmachen steht `0` da, wie in jeder Anleitung.
    let auth_required = auth_required_from_env();

    let state = AppState::new(
        Arc::clone(&store),
        Arc::clone(&db),
        access_code,
        chunk_size,
        mailer,
        auth_required,
    );
    sweep::spawn_with_state(
        state.clone(),
        std::time::Duration::from_secs(sweep_seconds.max(5)),
        sweep::SweepPolicy {
            draft_hours: std::env::var("SENDWERK_DRAFT_HOURS")
                .ok()
                .and_then(|value| value.parse::<i64>().ok())
                .unwrap_or(48),
            // How long the row of a finished transfer stays after it expired.
            retention_days: std::env::var("SENDWERK_RETENTION_DAYS")
                .ok()
                .and_then(|value| value.parse::<i64>().ok())
                .unwrap_or(30),
        },
    );

    let maintenance_file = state.maintenance_file.clone();
    let app = router(state);
    let listener = tokio::net::TcpListener::bind(address).await?;
    let webhook_worker = hook::spawn(db, maintenance_file);
    tracing::info!("listening on {}", listener.local_addr()?);

    // systemd and `docker stop` both send SIGTERM and then wait. Without this the
    // process drops every open connection at once: a download starts again from
    // the beginning and an upload loses the chunk it was in the middle of.
    let (stop, stop_rx) = tokio::sync::watch::channel(false);
    let grace = std::env::var("SENDWERK_SHUTDOWN_GRACE")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(20);
    tokio::spawn(async move {
        shutdown_signal().await;
        let _ = stop.send(true);
        // A streamed download can hold its connection for minutes. After the
        // deadline the process leaves anyway; the client resumes, which is
        // cheaper than a unit that never stops.
        tokio::time::sleep(std::time::Duration::from_secs(grace)).await;
        tracing::warn!("shutdown deadline of {grace}s reached, leaving now");
        std::process::exit(0);
    });

    let mut finished = stop_rx.clone();
    let result = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        if *finished.borrow() {
            return;
        }
        let _ = finished.changed().await;
    })
    .await;
    if let Some(worker) = webhook_worker {
        worker.abort();
    }
    result
}

/// SIGTERM from systemd or a container runtime, SIGINT from a terminal.
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = term.recv() => tracing::info!("SIGTERM, finishing what is in flight"),
                    _ = tokio::signal::ctrl_c() => tracing::info!("interrupt, finishing what is in flight"),
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// The access code of a pod nobody configured by hand: generated once, kept
/// beside the database, printed once so the first visitor can copy it out of the
/// container log.
fn first_run_access_code(auth_required: bool, db_path: &std::path::Path) -> Option<String> {
    if !auth_required {
        return None;
    }
    let dir = db_path
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    let file = dir.join("access-code.txt");
    if let Ok(code) = std::fs::read_to_string(&file) {
        let code = code.trim().to_string();
        if !code.is_empty() {
            tracing::info!("access code read from {}", file.display());
            return Some(code);
        }
    }
    let code = random_code();
    if let Err(error) = write_private(&file, &code) {
        tracing::warn!(
            "could not store the access code in {}: {error}",
            file.display()
        );
        return Some(code);
    }
    tracing::warn!(
        "no SENDWERK_ACCESS_CODE set, so this instance made one: {code}\n\
         it is stored in {} and needed once to create the first account",
        file.display()
    );
    Some(code)
}

pub(crate) fn random_code() -> String {
    // 96 bits from the operating system, hex, which is what an operator can copy
    // without mistyping it. If the system has no randomness there is no honest
    // code to hand out, so this stops instead of printing a guessable one.
    use rand::TryRng;
    use std::fmt::Write as _;
    let mut bytes = [0u8; 12];
    rand::rngs::SysRng
        .try_fill_bytes(&mut bytes)
        .expect("OS randomness unavailable");
    let mut out = String::with_capacity(24);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn write_private(path: &std::path::Path, content: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(content.as_bytes())?;
    file.write_all(b"\n")?;
    file.sync_all()
}

/// Chunks go to object storage when it is configured, otherwise to the disk.
pub async fn chunk_store() -> std::io::Result<Arc<dyn ChunkStore>> {
    if let Some(s3) = S3Chunked::from_env() {
        tracing::info!("chunks are kept in object storage");
        return Ok(Arc::new(s3));
    }
    filesystem_store().await
}

pub async fn filesystem_store() -> std::io::Result<Arc<dyn ChunkStore>> {
    let root = std::env::var("SENDWERK_STORAGE").unwrap_or_else(|_| "data/chunks".to_string());
    let store = FileSystemChunked::new(root)
        .await
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    Ok(Arc::new(store))
}

#[test]
fn chunk_ranges_reuse_whole_buffers_and_clip_the_edges() {
    let bytes = vec![1, 2, 3, 4];
    let ptr = bytes.as_ptr();
    let whole = slice_chunk(bytes, 4, 2, 9).expect("whole chunk");
    assert_eq!(whole.as_ptr(), ptr);
    assert_eq!(slice_chunk(whole, 4, 5, 6), Some(vec![2, 3]));
    assert_eq!(slice_chunk(vec![1, 2], 4, 0, 3), None);
    assert_eq!(slice_chunk(vec![1, 2], 4, 6, 8), None);
}

#[cfg(test)]
mod first_run_tests {
    use super::*;

    #[test]
    fn random_decimal_codes_have_the_requested_format() {
        for count in [0, 1, 8, 16, 33] {
            let digits = random_digits(count);
            assert_eq!(digits.len(), count);
            assert!(digits.bytes().all(|b| b.is_ascii_digit()));
        }
    }

    // A pod nobody configured by hand needs a way in that survives a restart.
    #[test]
    fn the_access_code_is_created_once_and_kept() {
        let dir = std::env::temp_dir().join(format!("sendwerk-code-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let db = dir.join("transfers.db");

        let first = first_run_access_code(true, &db).expect("a code");
        let second = first_run_access_code(true, &db).expect("the same code");

        assert_eq!(first, second, "a restart must not lock the operator out");
        assert_eq!(first.len(), 24, "twelve bytes as hex");
        assert!(first.chars().all(|c| c.is_ascii_hexdigit()));

        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.join("access-code.txt"))
            .expect("file")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "only the service user may read it");

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_open_instance_gets_no_code() {
        let dir = std::env::temp_dir().join(format!("sendwerk-open-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        assert!(first_run_access_code(false, &dir.join("transfers.db")).is_none());
        assert!(!dir.join("access-code.txt").exists());
        std::fs::remove_dir_all(&dir).ok();
    }
}

#[cfg(test)]
#[path = "../tests/support/http_error_contract.rs"]
mod http_error_contract_tests;

#[cfg(test)]
#[path = "../tests/support/mail_flow.rs"]
mod mail_coverage_tests;

#[cfg(test)]
#[path = "../tests/support/regression_matrix.rs"]
mod regression_matrix_tests;
