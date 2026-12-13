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
use sendwerk_db::{DbError, Store, TransferRepository, User};
use sendwerk_storage::{ChunkStore, FileSystemChunked, S3Chunked, StoreError};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;
use time::OffsetDateTime;

mod abuse;
mod auth;
mod hook;
mod mail;
mod oidc;
mod requests;
mod scan;
mod sweep;
mod ui;
mod zip;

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
    auth_required: bool,
    oidc: Option<oidc::Config>,
    saml: bool,
    /// How many chunks may be read from storage at the same time. Without
    /// this, one download per connection would each hold a chunk and a burst
    /// of downloads would multiply straight into memory use.
    read_slots: Arc<tokio::sync::Semaphore>,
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
        Self {
            transfers: Arc::clone(&db) as Arc<dyn TransferRepository>,
            db,
            store,
            access_code,
            chunk_size,
            mailer: if demo_flag { None } else { mailer },
            scanner: scan::from_env(),
            auth_required,
            oidc: oidc::Config::from_env(&std::env::var("SENDWERK_BASE_URL").unwrap_or_default()),
            saml: std::env::var("SENDWERK_SAML_IDP_METADATA").is_ok(),
            news_seen: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            base_url: std::env::var("SENDWERK_BASE_URL")
                .unwrap_or_default()
                .trim_end_matches('/')
                .to_string(),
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
        let entry = seen.entry(email.to_string()).or_insert((0, now));
        if now - entry.1 > 3600 {
            *entry = (1, now);
            return true;
        }
        entry.0 += 1;
        entry.0 <= 3
    }

    /// Without a configured code every request is allowed, which is what a test
    /// instance behind a private network wants. With a code, writes need either
    /// the cookie or the `code` query parameter.
    fn is_authorized(&self, headers: &HeaderMap, query: Option<&str>) -> bool {
        let Some(expected) = self.access_code.as_deref() else {
            return true;
        };
        if let Some(cookies) = headers.get(header::COOKIE).and_then(|v| v.to_str().ok()) {
            for cookie in cookies.split(';') {
                let cookie = cookie.trim();
                if let Some(value) = cookie.strip_prefix("sendwerk_access=")
                    && value == expected
                {
                    return true;
                }
            }
        }
        query.is_some_and(|value| value == expected)
    }
}

async fn require_access(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let from_query = request
        .uri()
        .query()
        .and_then(|query| query.split('&').find_map(|pair| pair.strip_prefix("code=")));
    if state.is_authorized(request.headers(), from_query) {
        next.run(request).await
    } else {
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
        response.headers_mut().insert(header::SET_COOKIE, value);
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

    let provided = query.get("code").map(String::as_str);
    if !state.is_authorized(&headers, provided) {
        return with_lang_cookie(html(ui::login_page(&copy)), &lang, &headers);
    }
    // The cookie for a correct code has to be set before the redirect to the
    // login page, otherwise the code is forgotten the moment a sign in is
    // required and the visitor has to type it twice.
    let granted = match (&state.access_code, query.get("code")) {
        (Some(expected), Some(entered)) if entered == expected => {
            let secure = if auth::is_https(&headers) {
                "; Secure"
            } else {
                ""
            };
            Some(format!(
                "sendwerk_access={expected}; Path=/; HttpOnly; SameSite=Lax; Max-Age=2592000{secure}"
            ))
        }
        _ => None,
    };

    if state.auth_required && auth::current_user(&state.db, &headers).await.is_none() {
        let mut response = redirect_with_cookie(&format!("{}/login", prefix_of(&headers)), "");
        if let Some(cookie) = granted
            && let Ok(value) = cookie.parse()
        {
            response.headers_mut().append(header::SET_COOKIE, value);
        }
        return response;
    }

    let mut page = with_lang_cookie(
        Html(ui::upload_page(&copy)).into_response(),
        &lang,
        &headers,
    );
    if let Some(cookie) = granted
        && let Ok(value) = cookie.parse()
    {
        page.headers_mut().append(header::SET_COOKIE, value);
    }
    page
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

    if !share_unlocked(&headers, &transfer) {
        return (
            StatusCode::UNAUTHORIZED,
            with_lang_cookie(
                html(ui::lock_page(
                    &copy,
                    &prefix_of(&headers),
                    id.as_ref(),
                    false,
                )),
                &lang,
                &headers,
            ),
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
            let showable = kind != "application/octet-stream";
            ui::DownloadFile {
                name: file.name().to_string(),
                size_label: human_size(file.size()),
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

    let page = ui::download_page(
        &copy,
        copy.download_title,
        &lead,
        &files,
        &format!("{}/t/{id}/zip", prefix_of(&headers)),
        &meta,
        notice,
    );
    with_lang_cookie(html(page), &lang, &headers)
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
    headers
        .get("x-forwarded-prefix")
        .and_then(|value| value.to_str().ok())
        .map(|value| value.trim_end_matches('/').to_string())
        .unwrap_or_default()
}

/// Cookie eines entsperrten Links. Der Wert haengt an Transfer und Hash, gilt
/// also nur fuer diesen einen Transfer.
const SHARE_COOKIE: &str = "sendwerk_share";

fn share_value(id: TransferId, hash: &str) -> String {
    sendwerk_core::sha256_hex(format!("{id}:{hash}").as_bytes())
}

fn share_unlocked(headers: &HeaderMap, transfer: &sendwerk_core::Transfer) -> bool {
    match transfer.password_hash() {
        None => true,
        Some(hash) => {
            let wanted = share_value(transfer.id(), hash);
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
    headers: HeaderMap,
    Form(form): Form<UnlockForm>,
) -> Response {
    use axum::response::IntoResponse as _;
    let lang = lang_of(&headers, &HashMap::new());
    let copy = ui::copy_for(&lang);
    let prefix = prefix_of(&headers);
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
    if !auth::verify_password(&form.password, hash) {
        return (
            StatusCode::UNAUTHORIZED,
            html(ui::lock_page(&copy, &prefix, id.as_ref(), true)),
        )
            .into_response();
    }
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

async fn transfer_redirect(State(_state): State<AppState>, request: Request) -> Response {
    let path = format!(
        "{}{}/",
        prefix_of(request.headers()),
        request.uri().path().trim_end_matches('/')
    );
    match axum::http::HeaderValue::from_str(&path) {
        Ok(location) => (
            StatusCode::MOVED_PERMANENTLY,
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
    headers: HeaderMap,
    Form(form): Form<LoginForm>,
) -> Response {
    let lang = lang_of(&headers, &HashMap::new());
    let copy = ui::copy_for(&lang);

    // Before anything expensive: ten attempts per network per quarter hour.
    let block = auth::client_ip(&headers)
        .map(|ip| auth::net_block(&ip))
        .unwrap_or_else(|| "unknown".to_string());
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
        return html(ui::sign_in_page(
            &copy,
            state.oidc.is_some(),
            state.saml,
            Some(copy.err_no_password),
            &prefix_of(&headers),
        ));
    };

    if !auth::verify_password(&form.password, &hash) {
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
    headers: HeaderMap,
    Form(form): Form<Credentials>,
) -> Response {
    let lang = lang_of(&headers, &HashMap::new());
    let copy = ui::copy_for(&lang);

    if state.demo {
        return demo_account_page(&headers, &lang);
    }

    if !state.is_authorized(&headers, None) {
        return redirect_with_cookie(&format!("{}/login", prefix_of(&headers)), "");
    }

    let email = form.email.trim().to_lowercase();
    if !email.contains('@') || form.password.chars().count() < 10 {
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

    let Ok(hash) = auth::hash_password(&form.password) else {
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

/// The login page offers these buttons as soon as the matching variable is set,
/// but the flows themselves are not written yet. A 404 in the face of the user
/// would look like a broken deployment, so both say what is going on.
async fn provider_not_ready(State(_state): State<AppState>, headers: HeaderMap) -> Response {
    let lang = lang_of(&headers, &HashMap::new());
    let copy = ui::copy_for(&lang);
    let mut response = html(ui::error_page(
        &copy,
        copy.provider_title,
        copy.provider_text,
    ));
    *response.status_mut() = StatusCode::NOT_IMPLEMENTED;
    response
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

fn home_url(state: &AppState, headers: &HeaderMap) -> String {
    match &state.access_code {
        Some(code) => format!("{}/?code={}", prefix_of(headers), code),
        None => format!("{}/", prefix_of(headers)),
    }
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
    let flash = query.get("ok").map(String::as_str);
    html(ui::my_page(&copy, &rows, &prefix, flash))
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
    if transfer.owner() != Some(user.id.as_str()) && !is_admin(&state, &user) {
        return redirect_with_cookie(&format!("{prefix}/my?ok=denied"), "");
    }

    let mut message = "sent";
    if transfer.recipients().is_empty() {
        message = "norecipients";
    } else if let Some(mailer) = state.mailer.clone() {
        let snapshot = transfer.clone();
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
    let Some(transfer) = state.transfers.get(id).ok().flatten() else {
        return redirect_with_cookie(&format!("{prefix}/my?ok=notfound"), "");
    };
    if transfer.owner() != Some(user.id.as_str()) && !is_admin(&state, &user) {
        return redirect_with_cookie(&format!("{prefix}/my?ok=denied"), "");
    }

    let _ = state.store.delete_transfer(id).await;
    let _ = state.transfers.delete(id);
    let _ = state
        .db
        .record_event("transfer.deleted", &user.email, id.as_ref());
    redirect_with_cookie(&format!("{prefix}/my?ok=deleted"), "")
}

async fn list_mine(
    State(state): State<AppState>,
    user: auth::CurrentUser,
) -> Result<Json<serde_json::Value>, ApiError> {
    let user = user.0.ok_or(ApiError::Unauthorized)?;
    let items: Vec<serde_json::Value> = state
        .transfers
        .list_owned(&user.id)?
        .into_iter()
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
    Path(id): Path<TransferId>,
) -> Result<StatusCode, ApiError> {
    let user = user.0.ok_or(ApiError::Unauthorized)?;
    let transfer = state.transfers.get(id)?.ok_or(ApiError::TransferNotFound)?;
    if transfer.owner() != Some(user.id.as_str()) && !is_admin(&state, &user) {
        return Err(ApiError::Forbidden);
    }
    state.store.delete_transfer(id).await?;
    state.transfers.delete(id)?;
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
            transfers: transfers
                .iter()
                .filter(|transfer| transfer.owner() == Some(entry.id.as_str()))
                .count(),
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
    Path(target): Path<String>,
) -> Response {
    let prefix = prefix_of(&HeaderMap::new());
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
    Path(target): Path<String>,
    Form(form): Form<QuotaForm>,
) -> Response {
    let prefix = prefix_of(&HeaderMap::new());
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

// --- newsletter -------------------------------------------------------------
//
// The landing page is static and lives on GitHub Pages, so the form cannot post
// to werkmail directly: that endpoint sends no CORS headers. This route is a
// thin, rate limited proxy that forwards one address and the consent wording.

#[derive(Debug, Deserialize)]
struct SubscribeForm {
    email: String,
    #[serde(default)]
    consent_text: Option<String>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    website: Option<String>,
}

fn allowed_origin(headers: &HeaderMap) -> Option<String> {
    let origin = headers.get(header::ORIGIN)?.to_str().ok()?;
    let allowed = std::env::var("SENDWERK_NEWS_ORIGINS").unwrap_or_else(|_| {
        "https://sebastianhochreiter.github.io,http://127.0.0.1:8899,http://localhost:8899".into()
    });
    allowed
        .split(',')
        .map(str::trim)
        .find(|entry| *entry == origin)
        .map(str::to_string)
}

fn with_cors(mut response: Response, headers: &HeaderMap) -> Response {
    if let Some(origin) = allowed_origin(headers)
        && let Ok(value) = origin.parse()
    {
        response
            .headers_mut()
            .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, value);
        if let Ok(value) = "content-type".parse() {
            response
                .headers_mut()
                .insert(header::ACCESS_CONTROL_ALLOW_HEADERS, value);
        }
        if let Ok(value) = "POST, OPTIONS".parse() {
            response
                .headers_mut()
                .insert(header::ACCESS_CONTROL_ALLOW_METHODS, value);
        }
    }
    response
}

async fn news_preflight(headers: HeaderMap) -> Response {
    with_cors(StatusCode::NO_CONTENT.into_response(), &headers)
}

/// Every sentence the newsletter hands back, in both languages. Keeping them in
/// one table means a new message cannot be added in only one language.
struct NewsText {
    check_inbox: &'static str,
    invalid_email: &'static str,
    too_many: &'static str,
    not_configured: &'static str,
    failed: &'static str,
    page_unknown_link: &'static str,
    page_error: &'static str,
    page_confirmed: &'static str,
    page_unsubscribed: &'static str,
    missing_token: &'static str,
    missing_token_retry: &'static str,
    link_expired: &'static str,
    store_failed: &'static str,
    read_failed: &'static str,
    confirmed: &'static str,
    unsubscribed: &'static str,
    home: &'static str,
}

const NEWS_DE: NewsText = NewsText {
    check_inbox: "Bitte bestätigen Sie die Mail in Ihrem Postfach.",
    invalid_email: "Bitte geben Sie eine gültige E-Mail-Adresse an.",
    too_many: "Zu viele Anfragen. Bitte später erneut.",
    not_configured: "Der Versand ist gerade nicht eingerichtet. Bitte später erneut.",
    failed: "Das hat nicht geklappt. Bitte später erneut.",
    page_unknown_link: "Unbekannter Link",
    page_error: "Fehler",
    page_confirmed: "Eingetragen",
    page_unsubscribed: "Ausgetragen",
    missing_token: "Diesem Link fehlt die Kennung.",
    missing_token_retry: "Diesem Link fehlt die Kennung. Bitte fordern Sie die Mail erneut an.",
    link_expired: "Dieser Link ist nicht mehr gültig.",
    store_failed: "Der Eintrag konnte nicht gespeichert werden. Bitte später erneut.",
    read_failed: "Der Eintrag konnte nicht gelesen werden. Bitte später erneut.",
    confirmed: "Danke, Ihre Anmeldung ist bestätigt. Sie hören von uns, wenn es etwas zu berichten gibt, und sonst nicht.",
    unsubscribed: "Ihre Adresse ist entfernt. Es kommt nichts mehr.",
    home: "Zur Startseite",
};

const NEWS_EN: NewsText = NewsText {
    check_inbox: "Please confirm the mail in your inbox.",
    invalid_email: "Please enter a valid email address.",
    too_many: "Too many requests. Please try again later.",
    not_configured: "Sending is not set up right now. Please try again later.",
    failed: "That did not work. Please try again later.",
    page_unknown_link: "Unknown link",
    page_error: "Error",
    page_confirmed: "Confirmed",
    page_unsubscribed: "Unsubscribed",
    missing_token: "This link carries no identifier.",
    missing_token_retry: "This link carries no identifier. Please request the mail again.",
    link_expired: "This link is no longer valid.",
    store_failed: "The entry could not be saved. Please try again later.",
    read_failed: "The entry could not be read. Please try again later.",
    confirmed: "Thank you, your subscription is confirmed. You hear from us when there is something to report, and otherwise not.",
    unsubscribed: "Your address is removed. Nothing more will arrive.",
    home: "Go to the start page",
};

fn news_text(lang: mail::Lang) -> &'static NewsText {
    match lang {
        mail::Lang::De => &NEWS_DE,
        mail::Lang::En => &NEWS_EN,
    }
}

async fn news_subscribe(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(body): Json<SubscribeForm>,
) -> Response {
    let lang = mail::Lang::parse(&lang_of(&headers, &query));
    let text = news_text(lang);
    let answer = |status: StatusCode, message: &str| {
        with_cors(
            (status, Json(json!({ "message": message }))).into_response(),
            &headers,
        )
    };

    // A hidden field only a script fills. Silent success, so a bot learns nothing.
    if body
        .website
        .as_deref()
        .is_some_and(|value| !value.trim().is_empty())
    {
        return answer(StatusCode::OK, text.check_inbox);
    }

    let consent = body.consent_text.clone().unwrap_or_else(|| {
        match lang {
            mail::Lang::De => "Ich möchte den Sendwerk-Newsletter erhalten.",
            mail::Lang::En => "I want to receive the Sendwerk newsletter.",
        }
        .to_string()
    });
    let source = body.source.clone().unwrap_or_else(|| "landing".to_string());

    let email = body.email.trim().to_lowercase();
    let plausible = email.len() >= 6
        && email.matches('@').count() == 1
        && !email.contains(char::is_whitespace)
        && email
            .split('@')
            .nth(1)
            .is_some_and(|domain| domain.contains('.'));
    if !plausible {
        return answer(StatusCode::BAD_REQUEST, text.invalid_email);
    }

    if !state.note_subscribe(email.as_str()) {
        return answer(StatusCode::TOO_MANY_REQUESTS, text.too_many);
    }

    let Some(mailer) = state.mailer.clone() else {
        return answer(StatusCode::SERVICE_UNAVAILABLE, text.not_configured);
    };

    let token = uuid::Uuid::new_v4().simple().to_string();
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    if let Err(error) = state.db.news_pending(&email, &token, &consent, now) {
        tracing::warn!(%error, "newsletter could not be stored");
        return answer(StatusCode::INTERNAL_SERVER_ERROR, text.failed);
    }

    match mail::send_news_confirmation(&mailer, &email, &token, lang).await {
        Ok(()) => {
            let _ = state.db.record_event("news.requested", &source, &email);
            answer(StatusCode::OK, text.check_inbox)
        }
        Err(error) => {
            tracing::warn!(%error, "newsletter confirmation mail failed");
            answer(StatusCode::BAD_GATEWAY, text.failed)
        }
    }
}

/// The consent page behind the link in the confirmation mail.
async fn news_confirm(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let lang = mail::Lang::parse(&lang_of(&headers, &query));
    let text = news_text(lang);

    let Some(token) = query.get("t").map(String::as_str) else {
        return news_page(
            &state,
            lang,
            text.page_unknown_link,
            text.missing_token_retry,
        );
    };

    match state.db.news_by_token(token) {
        Ok(Some(record)) => {
            if state.db.news_set_state(&record.email, "confirmed").is_err() {
                return news_page(&state, lang, text.page_error, text.store_failed);
            }
            let _ = state
                .db
                .record_event("news.confirmed", "landing", &record.email);
            news_page(&state, lang, text.page_confirmed, text.confirmed)
        }
        Ok(None) => news_page(&state, lang, text.page_unknown_link, text.link_expired),
        Err(_) => news_page(&state, lang, text.page_error, text.read_failed),
    }
}

/// One click out, no questions asked.
async fn news_unsubscribe(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let lang = mail::Lang::parse(&lang_of(&headers, &query));
    let text = news_text(lang);

    let Some(token) = query.get("t").map(String::as_str) else {
        return news_page(&state, lang, text.page_unknown_link, text.missing_token);
    };

    match state.db.news_by_token(token) {
        Ok(Some(record)) => {
            let _ = state.db.news_set_state(&record.email, "out");
            let _ = state
                .db
                .record_event("news.unsubscribed", "landing", &record.email);
            if let Some(mailer) = state.mailer.clone() {
                let address = record.email.clone();
                tokio::spawn(async move {
                    let _ = mail::send_news_farewell(&mailer, &address, lang).await;
                });
            }
            news_page(&state, lang, text.page_unsubscribed, text.unsubscribed)
        }
        Ok(None) => news_page(&state, lang, text.page_unknown_link, text.link_expired),
        Err(_) => news_page(&state, lang, text.page_error, text.read_failed),
    }
}

fn news_page(state: &AppState, lang: mail::Lang, title: &str, message: &str) -> Response {
    let home = if state.base_url.is_empty() {
        "/".to_string()
    } else {
        format!("{}/", state.base_url)
    };
    let home_label = news_text(lang).home;
    html(format!(
        r#"<!DOCTYPE html><html lang="{code}"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{title} · Sendwerk</title>
<style>
body{{margin:0;background:#f5f6f8;color:#151a1f;font:16px/1.6 -apple-system,BlinkMacSystemFont,"Segoe UI",Helvetica,Arial,sans-serif}}
main{{max-width:560px;margin:12vh auto;padding:36px;background:#fff;border:1px solid #e2e6eb;border-radius:16px}}
h1{{font-size:24px;margin:0 0 12px}}p{{margin:0 0 18px;color:#5c6673}}
a{{display:inline-block;padding:11px 16px;border-radius:10px;background:#0e4a3a;color:#fff;text-decoration:none;font-weight:600}}
</style></head><body><main><h1>{title}</h1><p>{message}</p><a href="{home}">{home_label}</a></main></body></html>"#,
        code = lang.code()
    ))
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
        .route("/download/{id}/{file_id}", get(download))
        .route("/t/{id}", get(transfer_redirect))
        .route("/t/{id}/", get(transfer_page))
        .route("/t/{id}/zip", get(zip_download))
        .route("/t/{id}/unlock", post(unlock_transfer))
        .route("/t/{id}/view/{file_id}", get(view_file))
        .route("/login", get(login_page))
        .route("/register", get(register_page))
        .route("/auth/login", post(login_submit))
        .route("/abuse", get(abuse::page_get).post(abuse::page_post))
        .route("/openapi.json", get(openapi))
        .route("/auth/oidc/login", get(oidc::start))
        .route("/auth/oidc/start", get(oidc::start))
        .route("/auth/saml/login", get(provider_not_ready))
        .route("/auth/oidc/callback", get(oidc::callback))
        .route("/auth/saml/acs", post(provider_not_ready))
        .route("/auth/register", post(register_submit))
        .route("/auth/logout", post(logout_submit))
        .route(
            "/news/subscribe",
            post(news_subscribe).options(news_preflight),
        )
        .route("/news/confirm", get(news_confirm))
        .route("/news/unsubscribe", get(news_unsubscribe))
        .route("/my", get(my_page))
        .route("/my/{id}/resend", post(my_resend))
        .route("/my/{id}/delete", post(my_delete))
        .route("/admin", get(admin_page))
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
        .with_state(state)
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
            })
            .collect(),
    }
}

async fn status(State(state): State<AppState>) -> impl IntoResponse {
    let transfers = state.transfers.count().unwrap_or(0);
    Json(json!({
        "status": "ok",
        "version": env!("CARGO_PKG_VERSION"),
        "transfers": transfers,
        "time": OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default(),
    }))
}

async fn create_transfer(
    State(state): State<AppState>,
    user: auth::CurrentUser,
    Json(body): Json<CreateTransfer>,
) -> Result<Json<TransferView>, ApiError> {
    if state.auth_required && user.0.is_none() {
        return Err(ApiError::Unauthorized);
    }
    let validity = match body.validity_days {
        Some(days) => match u8::try_from(days) {
            // In der Demo gibt es keine langen Fristen: was hier liegt, ist zum
            // Anschauen da und wird ohnehin regelmaessig geloescht.
            Ok(days) => Validity::new(if state.demo { days.min(1) } else { days })?,
            Err(_) => return Err(ApiError::InvalidValidity(u8::MAX)),
        },
        None if state.demo => Validity::new(1)?,
        None => Validity::default(),
    };
    let policy = DownloadPolicy::new(body.max_downloads.unwrap_or(0));
    let mut transfer = Transfer::new(validity, policy);
    transfer.set_recipients(body.recipients)?;
    transfer.set_description(body.description.clone());
    if let Some(lang) = body.lang.as_deref() {
        transfer.set_lang(lang);
    }

    if let Some(user) = &user.0 {
        transfer.set_owner(user.id.clone());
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
        match auth::hash_password(password) {
            Ok(hash) => transfer.set_password_hash(Some(hash)),
            Err(_) => return Err(ApiError::BadRequest("the password could not be stored")),
        }
    }

    state.transfers.insert(&transfer)?;
    let actor = user
        .0
        .as_ref()
        .map(|u| u.email.clone())
        .unwrap_or_else(|| "anonymous".into());
    let _ = state
        .db
        .record_event("transfer.created", &actor, transfer.id().as_ref());
    hook::send(
        "transfer.created",
        serde_json::json!({
            "id": transfer.id().as_ref(),
            "files": transfer.files().len(),
            "expires_at": transfer.expires_at().unix_timestamp(),
        }),
    );
    Ok(Json(view(&transfer)))
}

async fn get_transfer(
    State(state): State<AppState>,
    Path(id): Path<TransferId>,
) -> Result<Json<TransferView>, ApiError> {
    let transfer = state.transfers.get(id)?.ok_or(ApiError::TransferNotFound)?;
    Ok(Json(view(&transfer)))
}

#[derive(Debug, Deserialize)]
struct AddFile {
    name: String,
    size: u64,
    chunk_size: Option<u64>,
}

#[derive(Debug, Serialize)]
struct AddFileResponse {
    file_id: FileId,
    chunk_size: u64,
    chunks: u64,
}

async fn add_file(
    State(state): State<AppState>,
    Path(id): Path<TransferId>,
    headers: HeaderMap,
    Json(body): Json<AddFile>,
) -> Result<Json<AddFileResponse>, ApiError> {
    let chunk_size = body.chunk_size.unwrap_or(state.chunk_size);

    // Die Bremse sitzt beim Anlegen, nicht beim ersten Byte: wer zu viel will,
    // erfaehrt es, bevor er etwas hochlaedt.
    if let Some(ip) = auth::client_ip(&headers) {
        let block = auth::net_block(&ip);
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

    let mut transfer = state.transfers.get(id)?.ok_or(ApiError::TransferNotFound)?;

    if let Some(owner) = transfer.owner().map(str::to_string)
        && let Some(user) = state.db.user_by_id(&owner)?
        && let Some(limit) = user.quota_bytes
    {
        let used: u64 = state
            .transfers
            .list_owned(&owner)?
            .iter()
            .flat_map(|t| t.files())
            .map(|f| f.size())
            .sum();
        if used + body.size > limit {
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
    let name = sanitise_file_name(&body.name)?;
    let file_id = transfer.add_file(name, body.size, chunk_size)?;
    state.transfers.update(&transfer)?;
    let file = transfer.file(file_id).ok_or(ApiError::FileNotFound)?;
    Ok(Json(AddFileResponse {
        file_id,
        chunk_size,
        chunks: file.grid().chunk_count(),
    }))
}

/// Nimmt an, was ein Browser schickt, und gibt zurueck, was wir speichern:
/// Ordner ja, Ausbruch aus dem eigenen Verzeichnis nein.
fn sanitise_file_name(raw: &str) -> Result<String, ApiError> {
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
        && !parts.iter().any(|part| part.contains('\0'));
    if !usable {
        return Err(ApiError::BadRequest("the file name is not usable"));
    }
    Ok(joined)
}

async fn put_chunk(
    State(state): State<AppState>,
    Path((id, file_id, index)): Path<(TransferId, FileId, u64)>,
    body: Bytes,
) -> Result<StatusCode, ApiError> {
    let mut transfer = state.transfers.get(id)?.ok_or(ApiError::TransferNotFound)?;
    let expected = transfer
        .file(file_id)
        .ok_or(ApiError::FileNotFound)?
        .grid()
        .chunk_len(index)
        .map_err(|_| ApiError::Transfer(TransferError::ChunkNotInFile { index }))?;

    if body.len() as u64 != expected {
        return Err(ApiError::ChunkLength {
            actual: body.len() as u64,
            expected,
        });
    }

    state.store.put_chunk(id, file_id, index, &body).await?;
    transfer
        .file_mut(file_id)
        .ok_or(ApiError::FileNotFound)?
        .mark_chunk(index)?;
    state.transfers.update(&transfer)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn complete(
    State(state): State<AppState>,
    Path(id): Path<TransferId>,
) -> Result<Json<TransferView>, ApiError> {
    let mut transfer = state.transfers.get(id)?.ok_or(ApiError::TransferNotFound)?;

    match transfer.complete() {
        Ok(()) => {
            // Vor dem Link wird geprueft, nicht danach: was schon als krank
            // bekannt ist, geht nicht raus.
            if let Some(scanner) = state.scanner.clone() {
                match scan::scan_transfer(&scanner, &state.store, &transfer).await {
                    Ok(scan::Verdict::Clean) => {}
                    Ok(scan::Verdict::Infected(what)) => {
                        tracing::warn!(%what, "upload refused by the scanner");
                        transfer.close();
                        state.transfers.update(&transfer)?;
                        return Err(ApiError::Infected(what));
                    }
                    Err(error) => {
                        // Ein nicht erreichbarer Scanner darf keinen Upload
                        // stillschweigend durchlassen.
                        tracing::warn!(%error, "the scanner failed, refusing the upload");
                        transfer.close();
                        state.transfers.update(&transfer)?;
                        return Err(ApiError::ScanUnavailable(error.to_string()));
                    }
                }
            }
            state.transfers.update(&transfer)?;

            hook::send(
                "transfer.completed",
                serde_json::json!({
                    "id": id.as_ref(),
                    "files": transfer.files().len(),
                    "bytes": transfer.files().iter().map(sendwerk_core::FileEntry::size).sum::<u64>(),
                    "expires_at": transfer.expires_at().unix_timestamp(),
                }),
            );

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
            pending: transfer.incomplete(),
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
    (from < to).then(|| bytes[from..to].to_vec())
}

/// One chunk on its way, index and task.
type PendingChunk = (u64, tokio::task::JoinHandle<Result<Vec<u8>, String>>);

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
    match serve_file(state, id, file_id, headers.clone(), false).await {
        Ok(response) => response,
        Err(error) => error_for(error, &copy, &headers),
    }
}

async fn serve_file(
    state: AppState,
    id: TransferId,
    file_id: FileId,
    headers: HeaderMap,
    count: bool,
) -> Result<Response, ApiError> {
    let (size, name, chunk_size) = {
        let mut transfer = state.transfers.get(id)?.ok_or(ApiError::TransferNotFound)?;
        if !share_unlocked(&headers, &transfer) {
            return Err(ApiError::Locked);
        }
        if !matches!(transfer.state(), sendwerk_core::TransferState::Available) {
            return Err(ApiError::Transfer(
                sendwerk_core::TransferError::NotAvailable,
            ));
        }
        transfer.expire_if_due(OffsetDateTime::now_utc());
        let file = transfer.file(file_id).ok_or(ApiError::FileNotFound)?;
        (
            file.size(),
            file.name().to_string(),
            file.grid().chunk_size(),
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

    if count {
        let mut transfer = state.transfers.get(id)?.ok_or(ApiError::TransferNotFound)?;
        let now = OffsetDateTime::now_utc();
        transfer.expire_if_due(now);
        transfer.register_download(now)?;

        // Ein Absender, der nie erfaehrt, dass es angekommen ist, ruft an. Genau
        // einmal, beim ersten Download, damit hinterher niemand zugeschuettet wird.
        let first = transfer.downloads() == 1 && !transfer.notified_download();
        if first {
            hook::send(
                "transfer.downloaded",
                serde_json::json!({
                    "id": id.as_ref(),
                    "downloads": transfer.downloads(),
                    "max_downloads": transfer.policy().max_downloads(),
                }),
            );
        }
        if first
            && let (Some(mailer), Some(owner)) = (state.mailer.clone(), transfer.owner())
            && let Ok(Some(user)) = state.db.user_by_id(owner)
        {
            transfer.mark_download_notified();
            let snapshot = transfer.clone();
            let to = user.email.clone();
            let lang = mail::Lang::parse(transfer.lang().unwrap_or("de"));
            tokio::spawn(async move {
                let text = mail::download_notice(&snapshot, &lang);
                let subject = mail::download_subject(&lang);
                if let Err(error) = mail::send_notice(&mailer, &to, &subject, &text).await {
                    tracing::warn!(%error, "download notice failed");
                }
            });
        }
        state.transfers.update(&transfer)?;
    }

    let store = Arc::clone(&state.store);
    let slots = Arc::clone(&state.read_slots);
    let body = async_stream::stream! {
        if let Some(part) = slice_chunk(first, first_index * chunk_size, start, end) {
            yield Ok::<Vec<u8>, std::io::Error>(part);
        }
        let mut queued = first_index + 1;
        let mut pending: std::collections::VecDeque<PendingChunk> =
            std::collections::VecDeque::new();
        while queued <= last_index && pending.len() < DOWNLOAD_PREFETCH {
            pending.push_back((
                queued,
                spawn_chunk(Arc::clone(&store), Arc::clone(&slots), id, file_id, queued),
            ));
            queued += 1;
        }
        while let Some((index, handle)) = pending.pop_front() {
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
            if queued <= last_index {
                pending.push_back((
                    queued,
                    spawn_chunk(Arc::clone(&store), Arc::clone(&slots), id, file_id, queued),
                ));
                queued += 1;
            }
        }
    };

    // Ein Ereignis je Download, damit die eigene Seite die Historie zeigen kann.
    // Die Mail dagegen geht genau einmal raus, beim ersten Download, im Block
    // oben: eine Mail pro Download ist Spam, keine Mail ist schlimmer.
    if count
        && let Ok(Some(transfer)) = state.transfers.get(id)
        && let Some(owner) = transfer.owner().map(str::to_string)
    {
        let _ = state.db.record_event("transfer.downloaded", &name, &owner);
    }

    let length = range.map_or(size, ByteRange::len);
    let stream = axum::body::Body::from_stream(body);
    Ok(if count {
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
    })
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
            "svg" => "image/svg+xml",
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
        if !share_unlocked(&headers, &transfer) {
            return Err(ApiError::Locked);
        }
        if !matches!(transfer.state(), sendwerk_core::TransferState::Available) {
            return Err(ApiError::Transfer(
                sendwerk_core::TransferError::NotAvailable,
            ));
        }
        let now = OffsetDateTime::now_utc();
        transfer.expire_if_due(now);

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

        transfer.register_download(now)?;
        state.transfers.update(&transfer)?;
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
    let demo = matches!(
        std::env::var("SENDWERK_DEMO").as_deref(),
        Ok("1" | "true" | "yes")
    );
    if demo {
        let email =
            std::env::var("SENDWERK_DEMO_EMAIL").unwrap_or_else(|_| "demo@sendwerk.local".into());
        let password = std::env::var("SENDWERK_DEMO_PASSWORD").unwrap_or_else(|_| "demo".into());
        match db.user_by_email(&email) {
            Ok(Some(mut user)) => {
                if let Ok(hash) = auth::hash_password(&password) {
                    user.password_hash = Some(hash);
                    let _ = db.upsert_user(&user);
                }
            }
            _ => {
                if let Ok(hash) = auth::hash_password(&password) {
                    let mut user = sendwerk_db::User::new(&email, "Demo", Some(hash));
                    user.admin = true;
                    let _ = db.upsert_user(&user);
                    tracing::info!(%email, "demo account created");
                }
            }
        }
    }

    let auth_required_early = std::env::var("SENDWERK_AUTH_REQUIRED")
        .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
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
    let mailer = mail::MailerConfig::from_env();
    if mailer.is_some() {
        tracing::info!("mail is configured");
    }
    let base_url = std::env::var("SENDWERK_BASE_URL")
        .unwrap_or_default()
        .trim_end_matches('/')
        .to_string();

    let sweep_seconds = std::env::var("SENDWERK_SWEEP_SECONDS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(300);

    sweep::spawn(
        Arc::clone(&db) as Arc<dyn TransferRepository>,
        Arc::clone(&store),
        std::time::Duration::from_secs(sweep_seconds.max(5)),
        Arc::clone(&db),
        mailer.clone(),
        base_url.clone(),
        std::env::var("SENDWERK_DRAFT_HOURS")
            .ok()
            .and_then(|value| value.parse::<i64>().ok())
            .unwrap_or(48),
    );

    let chunk_size = std::env::var("SENDWERK_CHUNK_SIZE")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(sendwerk_core::chunk::DEFAULT_CHUNK_SIZE);

    // Ein offener Dienst ist der Ausnahmefall, nicht der Anfangszustand: wer
    // die Instanz ins Netz stellt und nichts setzt, bekommt eine Tuer mit
    // Schloss. Zum Aufmachen steht `0` da, wie in jeder Anleitung.
    let auth_required = std::env::var("SENDWERK_AUTH_REQUIRED").map_or(true, |value| {
        !(value == "0" || value.eq_ignore_ascii_case("false") || value.eq_ignore_ascii_case("no"))
    });

    let app = router(AppState::new(
        store,
        db,
        access_code,
        chunk_size,
        mailer,
        auth_required,
    ));
    let listener = tokio::net::TcpListener::bind(address).await?;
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
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            if *finished.borrow() {
                return;
            }
            let _ = finished.changed().await;
        })
        .await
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
    // 96 bits from the OS, hex, which is what an operator can copy without
    // mistyping it.
    use std::fmt::Write as _;
    let mut bytes = [0u8; 12];
    if getrandom_fill(&mut bytes).is_err() {
        // Better a weak code than an instance nobody can enter; the operator sees
        // the warning in the log.
        tracing::error!("no randomness from the OS, falling back to a weak access code");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        bytes.copy_from_slice(&now.to_le_bytes()[..12]);
    }
    let mut out = String::with_capacity(24);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn getrandom_fill(buffer: &mut [u8]) -> std::io::Result<()> {
    use std::io::Read;
    std::fs::File::open("/dev/urandom")?.read_exact(buffer)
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

#[cfg(test)]
mod first_run_tests {
    use super::*;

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
