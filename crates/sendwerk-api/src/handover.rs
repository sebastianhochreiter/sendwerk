//! Handover receipts, audit exports, per-recipient links and API keys.
//!
//! Everything here belongs to the verifiable handover: a signed proof of what
//! was transferred, who downloaded it and when, and the credentials that let
//! scripts and mail clients do the same over the REST API.

use super::*;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use sendwerk_core::TransferError;
use sendwerk_db::{ApiKey, AuditEntry, User};
use serde_json::json;

fn can_manage(state: &AppState, user: &User, transfer: &sendwerk_core::Transfer) -> bool {
    crate::organizations::can_manage(state, user, transfer)
}

fn json_attachment(body: String, filename: &str, content_type: &str) -> Response {
    let mut response = (StatusCode::OK, body).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_str(content_type)
            .unwrap_or_else(|_| header::HeaderValue::from_static("application/octet-stream")),
    );
    if let Ok(value) =
        header::HeaderValue::from_str(&format!("attachment; filename=\"{filename}\""))
    {
        response
            .headers_mut()
            .insert(header::CONTENT_DISPOSITION, value);
    }
    response
}

/// Only receipts recorded at completion are evidence of the scan at that time.
fn ensure_receipt(_state: &AppState, transfer: &sendwerk_core::Transfer) -> Option<String> {
    transfer.receipt().map(ToString::to_string)
}

fn receipt_access(headers: &HeaderMap, transfer: &sendwerk_core::Transfer) -> bool {
    link_unlocked(headers, transfer)
        && matches!(transfer.state(), TransferState::Available)
        && OffsetDateTime::now_utc() < transfer.expires_at()
        && grant_from_headers(headers, transfer).is_none_or(|grant| grant.revoked_at.is_none())
}

/// GET /t/{id}/receipt.json: the signed handover receipt of a link. Open to
/// whoever may open the link (password, code or recipient grant).
pub(crate) async fn receipt_json(
    State(state): State<AppState>,
    Path(id): Path<TransferId>,
    headers: HeaderMap,
) -> Response {
    let transfer = match state.transfers.get(id) {
        Ok(Some(transfer)) => transfer,
        Ok(None) => return (StatusCode::NOT_FOUND, "transfer not found").into_response(),
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    if !receipt_access(&headers, &transfer) {
        return ApiError::Locked.into_response();
    }
    let Some(envelope) = ensure_receipt(&state, &transfer) else {
        return (
            StatusCode::NOT_FOUND,
            "this transfer has no receipt yet (it is not complete)",
        )
            .into_response();
    };
    let mut response = (StatusCode::OK, envelope).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/json"),
    );
    response
}

/// GET /verify/{id}: the page a recipient or an auditor opens to see the
/// receipt and whether its signature matches. The same access rules as the
/// link apply, so a protected transfer is not exposed by this page.
pub(crate) async fn verify_page(
    State(state): State<AppState>,
    Path(id): Path<TransferId>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let lang = lang_of(&headers, &query);
    let copy = ui::copy_for(&lang);
    let transfer = match state.transfers.get(id) {
        Ok(Some(transfer)) => transfer,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                html(ui::error_page(
                    &copy,
                    copy.download_title,
                    copy.popup_missing,
                )),
            )
                .into_response();
        }
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    if !receipt_access(&headers, &transfer) {
        return ApiError::Locked.into_response();
    }
    let Some(envelope) = ensure_receipt(&state, &transfer) else {
        return (
            StatusCode::NOT_FOUND,
            html(ui::error_page(
                &copy,
                "Receipt",
                "No receipt exists yet: the transfer is not complete.",
            )),
        )
            .into_response();
    };
    let parsed: serde_json::Value =
        serde_json::from_str(&envelope).unwrap_or(serde_json::Value::Null);
    let (valid, note) =
        match receipt::verify_envelope_with_key(&parsed, &state.receipt_key.public_key()) {
            Ok(_) => (true, String::new()),
            Err(error) => (false, error),
        };
    let key_id = parsed
        .get("key_id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("-")
        .to_string();
    let pretty = parsed
        .get("receipt")
        .map(|value| serde_json::to_string_pretty(value).unwrap_or_default())
        .unwrap_or(envelope);
    let id_text = id.to_string();
    let page = ui::receipt_page(
        &copy,
        &prefix_of(&headers),
        &id_text,
        valid,
        &key_id,
        &pretty,
        &note,
    );
    html(page)
}

/// GET /my/{id}/receipt.json: the owner's copy, independent of the link
/// password and even after the transfer expired.
pub(crate) async fn my_receipt(
    State(state): State<AppState>,
    user: auth::CurrentUser,
    Path(id): Path<TransferId>,
) -> Response {
    let Some(user) = user.0 else {
        return ApiError::Unauthorized.into_response();
    };
    let transfer = match state.transfers.get(id) {
        Ok(Some(transfer)) => transfer,
        Ok(None) => return ApiError::TransferNotFound.into_response(),
        Err(error) => return ApiError::Db(error).into_response(),
    };
    if !crate::organizations::can_read(&state, &user, &transfer) {
        return ApiError::Forbidden.into_response();
    }
    let Some(envelope) = ensure_receipt(&state, &transfer) else {
        return ApiError::BadRequest("this transfer has no receipt yet").into_response();
    };
    let mut response = (StatusCode::OK, envelope).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/json"),
    );
    response
}

/// GET /my/{id}/audit.csv and /my/{id}/audit.json: the detailed per-transfer
/// trail (created, completed, every download with recipient and file).
pub(crate) async fn my_audit(
    State(state): State<AppState>,
    user: auth::CurrentUser,
    Path(id): Path<TransferId>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let Some(user) = user.0 else {
        return ApiError::Unauthorized.into_response();
    };
    let transfer = match state.transfers.get(id) {
        Ok(Some(transfer)) => transfer,
        Ok(None) => return ApiError::TransferNotFound.into_response(),
        Err(error) => return ApiError::Db(error).into_response(),
    };
    if !crate::organizations::can_read(&state, &user, &transfer) {
        return ApiError::Forbidden.into_response();
    }
    let id_text = id.to_string();
    let entries = match state.db.audit_for(&id_text) {
        Ok(entries) => entries,
        Err(error) => return ApiError::Db(error).into_response(),
    };
    if query.get("format").is_some_and(|value| value == "json") {
        let body = serde_json::to_string_pretty(&entries).unwrap_or_default();
        json_attachment(body, &format!("audit-{id}.json"), "application/json")
    } else {
        json_attachment(
            receipt::audit_csv(&entries),
            &format!("audit-{id}.csv"),
            "text/csv; charset=utf-8",
        )
    }
}

/// GET /admin/audit.csv: the newest lines across all transfers, for the admin.
pub(crate) async fn admin_audit(
    State(state): State<AppState>,
    user: auth::CurrentUser,
) -> Response {
    let Some(user) = user.0 else {
        return ApiError::Unauthorized.into_response();
    };
    if !is_admin(&state, &user) {
        return ApiError::Forbidden.into_response();
    }
    let entries = match state.db.recent_audit(20_000) {
        Ok(entries) => entries,
        Err(error) => return ApiError::Db(error).into_response(),
    };
    json_attachment(
        receipt::audit_csv(&entries),
        "audit-all.csv",
        "text/csv; charset=utf-8",
    )
}

/// POST /my/{id}/recipients/{email}/revoke: closes one recipient link only.
pub(crate) async fn grant_revoke(
    State(state): State<AppState>,
    user: auth::CurrentUser,
    headers: HeaderMap,
    Path((id, email)): Path<(TransferId, String)>,
) -> Response {
    let prefix = prefix_of(&headers);
    let Some(user) = user.0 else {
        return redirect_with_cookie(&format!("{prefix}/login"), "");
    };
    let transfer = match state.transfers.get(id) {
        Ok(Some(transfer)) => transfer,
        Ok(_) => return redirect_with_cookie(&format!("{prefix}/my?ok=notfound"), ""),
        Err(_) => return redirect_with_cookie(&format!("{prefix}/my?ok=notfound"), ""),
    };
    if !can_manage(&state, &user, &transfer) {
        return redirect_with_cookie(&format!("{prefix}/my?ok=denied"), "");
    }
    let now = OffsetDateTime::now_utc();
    let message = match state
        .transfers
        .modify_audited_as(id, Some(&user.id), &mut |t| {
            let unchanged = t.grant(&email).is_some_and(|grant| !grant.active());
            t.revoke_grant(&email, now)?;
            if unchanged {
                return Ok(None);
            }
            Ok(Some(AuditEntry {
                at: now.unix_timestamp(),
                transfer_id: id.to_string(),
                kind: "recipient.revoked".to_string(),
                actor: user.email.clone(),
                file_id: None,
                file_name: None,
                detail: Some(json!({ "email": email })),
            }))
        }) {
        Ok(updated) => {
            let _ = updated;
            "recipient_revoked"
        }
        Err(ModifyError::Rule(TransferError::GrantUnknown)) => "recipient_unknown",
        Err(_) => "notfound",
    };
    redirect_with_cookie(&format!("{prefix}/my?ok={message}#{id}"), "")
}

#[derive(Debug, Deserialize)]
pub(crate) struct LimitForm {
    max_downloads: Option<u32>,
}

/// POST /my/{id}/recipients/{email}/limit: sets the download budget of one
/// recipient link (0 inherits the transfer limit).
pub(crate) async fn grant_limit(
    State(state): State<AppState>,
    user: auth::CurrentUser,
    headers: HeaderMap,
    Path((id, email)): Path<(TransferId, String)>,
    Form(form): Form<LimitForm>,
) -> Response {
    let prefix = prefix_of(&headers);
    let Some(user) = user.0 else {
        return redirect_with_cookie(&format!("{prefix}/login"), "");
    };
    let transfer = match state.transfers.get(id) {
        Ok(Some(transfer)) => transfer,
        Ok(_) => return redirect_with_cookie(&format!("{prefix}/my?ok=notfound"), ""),
        Err(_) => return redirect_with_cookie(&format!("{prefix}/my?ok=notfound"), ""),
    };
    if !can_manage(&state, &user, &transfer) {
        return redirect_with_cookie(&format!("{prefix}/my?ok=denied"), "");
    }
    let max = form.max_downloads.unwrap_or(0).min(10_000);
    let now = OffsetDateTime::now_utc();
    let message = match state
        .transfers
        .modify_audited_as(id, Some(&user.id), &mut |t| {
            let unchanged = t
                .grant(&email)
                .is_some_and(|grant| grant.max_downloads == max);
            t.set_grant_limit(&email, max)?;
            if unchanged {
                return Ok(None);
            }
            Ok(Some(AuditEntry {
                at: now.unix_timestamp(),
                transfer_id: id.to_string(),
                kind: "recipient.limit".to_string(),
                actor: user.email.clone(),
                file_id: None,
                file_name: None,
                detail: Some(json!({ "email": email, "max_downloads": max })),
            }))
        }) {
        Ok(_) => "recipient_limit",
        Err(ModifyError::Rule(TransferError::GrantUnknown)) => "recipient_unknown",
        Err(_) => "notfound",
    };
    redirect_with_cookie(&format!("{prefix}/my?ok={message}#{id}"), "")
}

// --- REST endpoints for scripts -------------------------------------------------

/// GET /rest/transfer/{id}/recipients
pub(crate) async fn rest_recipients(
    State(state): State<AppState>,
    user: auth::CurrentUser,
    scopes: apikeys::ApiScopes,
    Path(id): Path<TransferId>,
) -> Result<Json<serde_json::Value>, ApiError> {
    apikeys::require(&scopes, apikeys::SCOPE_READ, user.0.is_some())?;
    let user = user.0.ok_or(ApiError::Unauthorized)?;
    let transfer = state.transfers.get(id)?.ok_or(ApiError::TransferNotFound)?;
    if !can_manage(&state, &user, &transfer) {
        return Err(ApiError::Forbidden);
    }
    Ok(Json(json!({
        "id": transfer.id().to_string(),
        "recipients": receipt::recipient_rows(transfer.grants()),
    })))
}

/// POST /rest/transfer/{id}/recipients/{email}/revoke
pub(crate) async fn rest_grant_revoke(
    State(state): State<AppState>,
    user: auth::CurrentUser,
    scopes: apikeys::ApiScopes,
    Path((id, email)): Path<(TransferId, String)>,
) -> Result<Json<serde_json::Value>, ApiError> {
    apikeys::require(&scopes, apikeys::SCOPE_WRITE, user.0.is_some())?;
    let user = user.0.ok_or(ApiError::Unauthorized)?;
    let transfer = state.transfers.get(id)?.ok_or(ApiError::TransferNotFound)?;
    if !can_manage(&state, &user, &transfer) {
        return Err(ApiError::Forbidden);
    }
    let now = OffsetDateTime::now_utc();
    let updated = state
        .transfers
        .modify_audited_as(id, Some(&user.id), &mut |t| {
            let unchanged = t.grant(&email).is_some_and(|grant| !grant.active());
            t.revoke_grant(&email, now)?;
            if unchanged {
                return Ok(None);
            }
            Ok(Some(AuditEntry {
                at: now.unix_timestamp(),
                transfer_id: id.to_string(),
                kind: "recipient.revoked".to_string(),
                actor: user.email.clone(),
                file_id: None,
                file_name: None,
                detail: Some(json!({ "email": email })),
            }))
        })?;
    Ok(Json(
        json!({ "recipients": receipt::recipient_rows(updated.grants()) }),
    ))
}

#[derive(Debug, Deserialize)]
pub(crate) struct RestLimit {
    max_downloads: u32,
}

/// POST /rest/transfer/{id}/recipients/{email}/limit
pub(crate) async fn rest_grant_limit(
    State(state): State<AppState>,
    user: auth::CurrentUser,
    scopes: apikeys::ApiScopes,
    Path((id, email)): Path<(TransferId, String)>,
    Json(body): Json<RestLimit>,
) -> Result<Json<serde_json::Value>, ApiError> {
    apikeys::require(&scopes, apikeys::SCOPE_WRITE, user.0.is_some())?;
    let user = user.0.ok_or(ApiError::Unauthorized)?;
    let transfer = state.transfers.get(id)?.ok_or(ApiError::TransferNotFound)?;
    if !can_manage(&state, &user, &transfer) {
        return Err(ApiError::Forbidden);
    }
    let max = body.max_downloads.min(10_000);
    let now = OffsetDateTime::now_utc();
    let updated = state
        .transfers
        .modify_audited_as(id, Some(&user.id), &mut |t| {
            let unchanged = t
                .grant(&email)
                .is_some_and(|grant| grant.max_downloads == max);
            t.set_grant_limit(&email, max)?;
            if unchanged {
                return Ok(None);
            }
            Ok(Some(AuditEntry {
                at: now.unix_timestamp(),
                transfer_id: id.to_string(),
                kind: "recipient.limit".to_string(),
                actor: user.email.clone(),
                file_id: None,
                file_name: None,
                detail: Some(json!({ "email": email, "max_downloads": max })),
            }))
        })?;
    Ok(Json(
        json!({ "recipients": receipt::recipient_rows(updated.grants()) }),
    ))
}

/// GET /rest/transfer/{id}/audit (JSON) — needs the audit:read scope.
pub(crate) async fn rest_audit(
    State(state): State<AppState>,
    user: auth::CurrentUser,
    scopes: apikeys::ApiScopes,
    Path(id): Path<TransferId>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if let Err(error) = apikeys::require(&scopes, apikeys::SCOPE_AUDIT, user.0.is_some()) {
        return error.into_response();
    }
    let Some(user) = user.0 else {
        return ApiError::Unauthorized.into_response();
    };
    let transfer = match state.transfers.get(id) {
        Ok(Some(transfer)) => transfer,
        Ok(None) => return ApiError::TransferNotFound.into_response(),
        Err(error) => return ApiError::Db(error).into_response(),
    };
    if !crate::organizations::can_read(&state, &user, &transfer) {
        return ApiError::Forbidden.into_response();
    }
    let id_text = id.to_string();
    let entries = match state.db.audit_for(&id_text) {
        Ok(entries) => entries,
        Err(error) => return ApiError::Db(error).into_response(),
    };
    if query.get("format").is_some_and(|value| value == "csv") {
        json_attachment(
            receipt::audit_csv(&entries),
            &format!("audit-{id}.csv"),
            "text/csv; charset=utf-8",
        )
    } else {
        let body = serde_json::to_string_pretty(&entries).unwrap_or_default();
        let mut response = (StatusCode::OK, body).into_response();
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static("application/json"),
        );
        response
    }
}

/// GET /rest/transfer/{id}/receipt (JSON) — needs transfer:read or audit:read.
pub(crate) async fn rest_receipt(
    State(state): State<AppState>,
    user: auth::CurrentUser,
    scopes: apikeys::ApiScopes,
    Path(id): Path<TransferId>,
) -> Response {
    if let Err(error) = apikeys::require(&scopes, apikeys::SCOPE_READ, user.0.is_some()) {
        return error.into_response();
    }
    let Some(user) = user.0 else {
        return ApiError::Unauthorized.into_response();
    };
    let transfer = match state.transfers.get(id) {
        Ok(Some(transfer)) => transfer,
        Ok(None) => return ApiError::TransferNotFound.into_response(),
        Err(error) => return ApiError::Db(error).into_response(),
    };
    if !crate::organizations::can_read(&state, &user, &transfer) {
        return ApiError::Forbidden.into_response();
    }
    let Some(envelope) = ensure_receipt(&state, &transfer) else {
        return ApiError::BadRequest("this transfer has no receipt yet").into_response();
    };
    let mut response = (StatusCode::OK, envelope).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/json"),
    );
    response
}

// --- API keys on the account page ---------------------------------------------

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

/// Parses the urlencoded key form. Repeated `scope` fields come in as
/// `scope=a&scope=b`; serde_urlencoded would keep only one of them.
fn parse_key_form(body: &str) -> (String, Option<i64>, Vec<String>) {
    let mut name = String::new();
    let mut days = None;
    let mut scopes = Vec::new();
    for pair in body.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        let value = percent_decode(value);
        match percent_decode(key).as_str() {
            "name" => name = value,
            "days" => days = value.trim().parse().ok(),
            "scope" => scopes.push(value),
            _ => {}
        }
    }
    (name, days, scopes)
}

/// POST /apikeys: creates a key and shows the secret exactly once.
pub(crate) async fn create_key(
    State(state): State<AppState>,
    user: auth::CurrentUser,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let Some(user) = user.0 else {
        return redirect_with_cookie(&format!("{}/login", prefix_of(&headers)), "");
    };
    let (name, days, scopes) = parse_key_form(&String::from_utf8_lossy(&body));
    match apikeys::create_key(&state, &user.id, &user.email, &name, scopes, days) {
        Ok((key, secret)) => {
            let _ = state
                .db
                .record_event("apikey.created", &user.email, &key.id);
            let copy = ui::copy_for(&lang_of(&headers, &HashMap::new()));
            html(ui::api_key_created_page(
                &copy,
                &prefix_of(&headers),
                &secret,
                &key.name,
                &key.scopes,
            ))
        }
        Err(_) => redirect_with_cookie(&format!("{}/my?ok=bad_key#keys", prefix_of(&headers)), ""),
    }
}

/// POST /apikeys/{id}/revoke
pub(crate) async fn revoke_key(
    State(state): State<AppState>,
    user: auth::CurrentUser,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let prefix = prefix_of(&headers);
    let Some(user) = user.0 else {
        return redirect_with_cookie(&format!("{prefix}/login"), "");
    };
    let now = OffsetDateTime::now_utc().unix_timestamp();
    let done = state.db.revoke_api_key(&user.id, &id, now).unwrap_or(false);
    if done {
        let _ = state.db.record_event("apikey.revoked", &user.email, &id);
        redirect_with_cookie(&format!("{prefix}/my?ok=key_revoked#keys"), "")
    } else {
        redirect_with_cookie(&format!("{prefix}/my?ok=key_denied#keys"), "")
    }
}

/// Public helper for the account page: the active and revoked keys of a user.
pub(crate) fn keys_for(state: &AppState, user: &User) -> Vec<ApiKey> {
    state.db.api_keys_owned(&user.id).unwrap_or_default()
}
