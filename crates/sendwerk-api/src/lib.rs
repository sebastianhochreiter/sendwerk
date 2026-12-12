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

use axum::body::Bytes;
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use std::collections::HashMap;
use sendwerk_core::{
    ChunkError, DownloadPolicy, FileId, Transfer, TransferError, TransferId, Validity,
    ValidityError,
};
use sendwerk_db::{DbError, TransferRepository};
use sendwerk_storage::{ChunkStore, FileSystemChunked};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;
use time::OffsetDateTime;

mod mail;
mod sweep;
mod ui;
mod zip;

#[derive(Clone)]
pub struct AppState {
    transfers: Arc<dyn TransferRepository>,
    store: Arc<dyn ChunkStore>,
    access_code: Option<String>,
    chunk_size: u64,
    mailer: Option<mail::MailerConfig>,
}

impl AppState {
    pub fn new(
        store: Arc<dyn ChunkStore>,
        transfers: Arc<dyn TransferRepository>,
        access_code: Option<String>,
        chunk_size: u64,
        mailer: Option<mail::MailerConfig>,
    ) -> Self {
        Self {
            transfers,
            store,
            access_code,
            chunk_size,
            mailer,
        }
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
                if let Some(value) = cookie.strip_prefix("sendwerk_access=") {
                    if value == expected {
                        return true;
                    }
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
    if let Some(value) = query.get("lang") {
        if value == "de" || value == "en" {
            return value.clone();
        }
    }
    if let Some(cookies) = headers.get(header::COOKIE).and_then(|v| v.to_str().ok()) {
        for cookie in cookies.split(';') {
            let cookie = cookie.trim();
            if let Some(value) = cookie.strip_prefix("sendwerk_lang=") {
                if value == "de" || value == "en" {
                    return value.to_string();
                }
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
    if !wanted {
        if let Ok(value) = format!("sendwerk_lang={lang}; Path=/; SameSite=Lax; Max-Age=31536000").parse() {
            response.headers_mut().insert(header::SET_COOKIE, value);
        }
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

    let page = Html(ui::upload_page(&copy)).into_response();
    let page = with_lang_cookie(page, &lang, &headers);

    match (&state.access_code, query.get("code")) {
        (Some(expected), Some(entered)) if entered == expected => {
            let cookie = format!(
                "sendwerk_access={expected}; Path=/; HttpOnly; SameSite=Lax; Max-Age=2592000"
            );
            let mut page = page;
            if let Ok(value) = cookie.parse() {
                page.headers_mut().append(header::SET_COOKIE, value);
            }
            page
        }
        _ => page,
    }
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
                    html(ui::error_page(&copy, &copy.download_title, copy.popup_missing)),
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

    let now = OffsetDateTime::now_utc();
    let expired = matches!(transfer.state(), sendwerk_core::TransferState::Expired)
        || now >= transfer.expires_at();
    let limit_reached = !transfer.policy().allows(transfer.downloads())
        || !matches!(transfer.state(), sendwerk_core::TransferState::Available);

    let files: Vec<ui::DownloadFile> = transfer
        .files()
        .iter()
        .map(|file| ui::DownloadFile {
            name: file.name().to_string(),
            size_label: human_size(file.size()),
            href: format!("{}/download/{id}/{}", prefix_of(&headers), file.id()),
        })
        .collect();

    let expires = transfer.expires_at();
    let date = if copy.lang == "en" {
        format!("{} {} {}", expires.day(), month_en(expires.month()), expires.year())
    } else {
        format!("{:02}.{:02}.{}", expires.day(), u8::from(expires.month()), expires.year())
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

    let notice = if expired {
        Some(copy.popup_expired)
    } else if limit_reached {
        Some(copy.popup_limit)
    } else {
        None
    };

    let page = ui::download_page(
        &copy,
        copy.download_title,
        copy.download_lead,
        &files,
        &format!("{}/t/{id}/zip", prefix_of(&headers)),
        &meta,
        notice,
    );
    with_lang_cookie(html(page), &lang, &headers)
}

fn prefix_of(headers: &HeaderMap) -> String {
    headers
        .get("x-forwarded-prefix")
        .and_then(|value| value.to_str().ok())
        .map(|value| value.trim_end_matches('/').to_string())
        .unwrap_or_default()
}

async fn transfer_redirect(State(_state): State<AppState>, request: Request) -> Response {
    let path = format!(
        "{}{}/",
        prefix_of(request.headers()),
        request.uri().path().trim_end_matches('/')
    );
    match axum::http::HeaderValue::from_str(&path) {
        Ok(location) => (StatusCode::MOVED_PERMANENTLY, [(header::LOCATION, location)]).into_response(),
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
        .route_layer(middleware::from_fn_with_state(state.clone(), require_access));

    Router::new()
        .route("/", get(index))
        .route("/status", get(status))
        .route("/rest/transfer/{id}", get(get_transfer))
        .route("/download/{id}/{file_id}", get(download))
        .route("/t/{id}", get(transfer_redirect))
        .route("/t/{id}/", get(transfer_page))
        .route("/t/{id}/zip", get(zip_download))
        .merge(writes)
        .with_state(state)
}

#[derive(Debug, thiserror::Error)]
enum ApiError {
    #[error("transfer not found")]
    TransferNotFound,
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
    Store(#[from] sendwerk_storage::StoreError),
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<ValidityError> for ApiError {
    fn from(_: ValidityError) -> Self {
        Self::InvalidValidity(sendwerk_core::MAX_DAYS_VALID)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code) = match &self {
            Self::TransferNotFound => (StatusCode::NOT_FOUND, "transfer_not_found"),
            Self::FileNotFound => (StatusCode::NOT_FOUND, "file_not_found"),
            Self::InvalidValidity(_) => (StatusCode::BAD_REQUEST, "invalid_validity"),
            Self::ChunkLength { .. } => (StatusCode::BAD_REQUEST, "chunk_length_mismatch"),
            Self::Incomplete { .. } => (StatusCode::CONFLICT, "transfer_files_incomplete"),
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
            Self::Store(_) => (StatusCode::INTERNAL_SERVER_ERROR, "storage_error"),
            Self::Db(_) => (StatusCode::INTERNAL_SERVER_ERROR, "storage_error"),
        };

        let body = match &self {
            Self::Incomplete { pending } => json!({
                "error": code,
                "message": "not every file has all of its chunks yet",
                "pending_files": pending,
            }),
            other => json!({ "error": code, "message": other.to_string() }),
        };
        (status, Json(body)).into_response()
    }
}

#[derive(Debug, Default, Deserialize)]
struct CreateTransfer {
    validity_days: Option<u8>,
    max_downloads: Option<u32>,
    #[serde(default)]
    recipients: Vec<String>,
    lang: Option<String>,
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
    id: FileId,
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
    Json(body): Json<CreateTransfer>,
) -> Result<Json<TransferView>, ApiError> {
    let validity = match body.validity_days {
        Some(days) => Validity::new(days)?,
        None => Validity::default(),
    };
    let policy = DownloadPolicy::new(body.max_downloads.unwrap_or(0));
    let mut transfer = Transfer::new(validity, policy);
    transfer.set_recipients(body.recipients)?;
    state.transfers.insert(&transfer)?;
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
    Json(body): Json<AddFile>,
) -> Result<Json<AddFileResponse>, ApiError> {
    let chunk_size = body.chunk_size.unwrap_or(state.chunk_size);

    let mut transfer = state.transfers.get(id)?.ok_or(ApiError::TransferNotFound)?;
    let file_id = transfer.add_file(body.name, body.size, chunk_size)?;
    state.transfers.update(&transfer)?;
    let file = transfer.file(file_id).ok_or(ApiError::FileNotFound)?;
    Ok(Json(AddFileResponse {
        file_id,
        chunk_size,
        chunks: file.grid().chunk_count(),
    }))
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
            state.transfers.update(&transfer)?;

            if let Some(mailer) = state.mailer.clone() {
                let snapshot = transfer.clone();
                let lang = mail::Lang::De;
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

async fn download(
    State(state): State<AppState>,
    Path((id, file_id)): Path<(TransferId, FileId)>,
) -> Result<Response, ApiError> {
    let (chunks, size, name) = {
        let mut transfer = state.transfers.get(id)?.ok_or(ApiError::TransferNotFound)?;
        let now = OffsetDateTime::now_utc();
        transfer.expire_if_due(now);
        transfer.register_download(now)?;
        let file = transfer.file(file_id).ok_or(ApiError::FileNotFound)?;
        let values = (file.grid().chunk_count(), file.size(), file.name().to_string());
        state.transfers.update(&transfer)?;
        values
    };

    let mut out = Vec::with_capacity(size as usize);
    for index in 0..chunks {
        out.extend_from_slice(&state.store.get_chunk(id, file_id, index).await?);
    }
    Ok(attachment(out, &name, "application/octet-stream"))
}

fn attachment(body: Vec<u8>, name: &str, content_type: &str) -> Response {
    let safe = name.replace('"', "").replace('\r', "").replace('\n', "");
    let disposition = format!("attachment; filename=\"{safe}\"; filename*=UTF-8''{}", encode(&safe));
    let mut response = body.into_response();
    let headers = response.headers_mut();
    if let Ok(value) = content_type.parse() {
        headers.insert(header::CONTENT_TYPE, value);
    }
    if let Ok(value) = disposition.parse() {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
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
) -> Result<Response, ApiError> {
    let (files, transfer_name) = {
        let mut transfer = state.transfers.get(id)?.ok_or(ApiError::TransferNotFound)?;
        let now = OffsetDateTime::now_utc();
        transfer.expire_if_due(now);
        transfer.register_download(now)?;
        state.transfers.update(&transfer)?;
        let files: Vec<(FileId, String)> = transfer
            .files()
            .iter()
            .map(|file| (file.id(), file.name().to_string()))
            .collect();
        (files, format!("sendwerk-{}.zip", &id.to_string()[..8]))
    };

    let mut archive = zip::Zip::new();
    for (file_id, name) in files {
        let transfer = state.transfers.get(id)?.ok_or(ApiError::TransferNotFound)?;
        let entry = transfer.file(file_id).ok_or(ApiError::FileNotFound)?;
        let mut data = Vec::with_capacity(entry.size() as usize);
        for index in 0..entry.grid().chunk_count() {
            data.extend_from_slice(&state.store.get_chunk(id, file_id, index).await?);
        }
        archive.add(&name, data);
    }

    Ok(attachment(archive.finish(), &transfer_name, "application/zip"))
}

pub async fn serve(
    store: Arc<dyn ChunkStore>,
    transfers: Arc<dyn TransferRepository>,
    address: &str,
) -> std::io::Result<()> {
    let access_code = std::env::var("SENDWERK_ACCESS_CODE")
        .ok()
        .filter(|code| !code.trim().is_empty());
    let sweep_seconds = std::env::var("SENDWERK_SWEEP_SECONDS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(300);

    sweep::spawn(
        Arc::clone(&transfers),
        Arc::clone(&store),
        std::time::Duration::from_secs(sweep_seconds.max(5)),
    );

    let chunk_size = std::env::var("SENDWERK_CHUNK_SIZE")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(sendwerk_core::chunk::DEFAULT_CHUNK_SIZE);

    let mailer = mail::MailerConfig::from_env();
    if mailer.is_some() {
        tracing::info!("mail is configured");
    }
    let app = router(AppState::new(store, transfers, access_code, chunk_size, mailer));
    let listener = tokio::net::TcpListener::bind(address).await?;
    tracing::info!("listening on {}", listener.local_addr()?);
    axum::serve(listener, app).await
}

pub async fn filesystem_store() -> std::io::Result<Arc<dyn ChunkStore>> {
    let root = std::env::var("SENDWERK_STORAGE").unwrap_or_else(|_| "data/chunks".to_string());
    let store = FileSystemChunked::new(root)
        .await
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    Ok(Arc::new(store))
}
