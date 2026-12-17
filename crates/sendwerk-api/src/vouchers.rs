//! Guest vouchers: an account holder creates a link that lets a guest send a
//! normal transfer without an account. The transfer is owned by the issuer and
//! counts against the issuer's quota; the voucher limits time and uses.

use crate::auth::CurrentUser;
use crate::{ApiError, AppState, prefix_of, ui};
use axum::Form;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use sendwerk_core::Voucher;
use sendwerk_db::{VoucherModifyError, VoucherRepository};
use serde::Deserialize;
use std::collections::HashMap;
use time::OffsetDateTime;
use uuid::Uuid;

pub(crate) const COOKIE: &str = "sendwerk_voucher";

fn token_from(headers: &HeaderMap) -> Option<String> {
    let cookies = headers.get(header::COOKIE)?.to_str().ok()?;
    cookies.split(';').find_map(|cookie| {
        cookie
            .trim()
            .strip_prefix(COOKIE)
            .and_then(|rest| rest.strip_prefix('='))
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToString::to_string)
    })
}

/// The voucher behind the request's cookie, whether or not it is still usable.
pub(crate) fn presented_from_headers(state: &AppState, headers: &HeaderMap) -> Option<Voucher> {
    let token = token_from(headers)?;
    state.db.voucher_by_token(&token).ok().flatten()
}

/// The voucher behind the request's cookie, if it still may be used.
pub(crate) fn active_from_headers(state: &AppState, headers: &HeaderMap) -> Option<Voucher> {
    let voucher = presented_from_headers(state, headers)?;
    voucher
        .active_at(OffsetDateTime::now_utc().unix_timestamp())
        .then_some(voucher)
}

/// Requests carrying a known, not revoked voucher cookie may use the write
/// routes even without the instance access code. Expired or exhausted vouchers
/// still let an already created transfer finish uploading; create_transfer
/// checks `active_at` before it makes a new one.
pub(crate) fn access_allowed(state: &AppState, headers: &HeaderMap) -> bool {
    let Some(token) = token_from(headers) else {
        return false;
    };
    state
        .db
        .voucher_by_token(&token)
        .ok()
        .flatten()
        .is_some_and(|voucher| !voucher.closed)
}

/// Spends one voucher use for a transfer being created. The database does the
/// check and increment in one write transaction, so two guests cannot both
/// spend the last use.
pub(crate) fn consume(
    state: &AppState,
    token: &str,
    transfer_id: &str,
) -> Result<Voucher, ApiError> {
    let now = OffsetDateTime::now_utc().unix_timestamp();
    state
        .db
        .modify_voucher(token, &mut |voucher| voucher.register_use(now, transfer_id))
        .map_err(|error| match error {
            VoucherModifyError::NotFound => ApiError::Forbidden,
            VoucherModifyError::Rule(_) => ApiError::Forbidden,
            VoucherModifyError::Db(error) => ApiError::Db(error),
        })
}

#[derive(Debug, Deserialize)]
pub struct VoucherForm {
    label: Option<String>,
    days: Option<u16>,
    max_uses: Option<u16>,
}

/// POST /vouchers: an account holder creates a guest voucher.
pub async fn create(
    State(state): State<AppState>,
    user: CurrentUser,
    headers: HeaderMap,
    Form(form): Form<VoucherForm>,
) -> Response {
    let prefix = prefix_of(&headers);
    let Some(account) = user.0 else {
        return Redirect::to(&format!("{prefix}/login")).into_response();
    };
    let voucher = Voucher::new(
        Uuid::new_v4().to_string(),
        crate::random_code(),
        account.id.clone(),
        account.email.clone(),
        form.label.as_deref().unwrap_or(""),
        form.days.unwrap_or(7),
        form.max_uses.unwrap_or(1),
    );
    let voucher = match voucher {
        Ok(voucher) => voucher,
        Err(_) => {
            return Redirect::to(&format!("{prefix}/my?ok=bad_voucher")).into_response();
        }
    };
    if let Err(error) = state.db.insert_voucher(&voucher) {
        tracing::warn!(%error, "voucher insert failed");
        return Redirect::to(&format!("{prefix}/my?ok=bad_voucher")).into_response();
    }
    let _ = state
        .db
        .record_event("voucher.created", &account.email, &voucher.id);
    Redirect::to(&format!("{prefix}/my?ok=voucher_created#vouchers")).into_response()
}

/// POST /vouchers/{id}/revoke: the issuer closes a voucher immediately.
pub async fn revoke(
    State(state): State<AppState>,
    user: CurrentUser,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let prefix = prefix_of(&headers);
    let Some(account) = user.0 else {
        return Redirect::to(&format!("{prefix}/login")).into_response();
    };
    let voucher = match state.db.get_voucher(&id) {
        Ok(Some(voucher)) if voucher.issuer == account.id => voucher,
        Ok(_) => return Redirect::to(&format!("{prefix}/my?ok=voucher_denied")).into_response(),
        Err(error) => {
            tracing::warn!(%error, "voucher lookup failed");
            return Redirect::to(&format!("{prefix}/my?ok=bad_voucher")).into_response();
        }
    };
    let changed = state.db.modify_voucher(&voucher.token, &mut |voucher| {
        voucher.revoke();
        Ok(())
    });
    if changed.is_ok() {
        let _ = state
            .db
            .record_event("voucher.revoked", &account.email, &voucher.id);
    }
    Redirect::to(&format!("{prefix}/my?ok=voucher_revoked#vouchers")).into_response()
}

/// GET /v/{token}: validates the voucher, sets the guest cookie, then sends the
/// guest to the normal upload page. On the upload page the cookie is what makes
/// the upload form available without an account.
pub async fn open(
    State(state): State<AppState>,
    Path(token): Path<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let lang = crate::lang_of(&headers, &query);
    let copy = ui::copy_for(&lang);
    let prefix = prefix_of(&headers);
    let now = OffsetDateTime::now_utc().unix_timestamp();
    let voucher = state.db.voucher_by_token(&token).ok().flatten();
    let Some(voucher) = voucher.filter(|voucher| voucher.active_at(now)) else {
        let de = copy.lang != "en";
        let text = if de {
            "Dieser Gastzugang ist ungültig, abgelaufen oder widerrufen."
        } else {
            "This guest voucher is invalid, expired or revoked."
        };
        let mut response = Html(ui::error_page(&copy, "Gastzugang", text)).into_response();
        *response.status_mut() = StatusCode::NOT_FOUND;
        return response;
    };
    let max_age = (voucher.expires_at - now).max(1);
    let cookie = format!(
        "{COOKIE}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}{}",
        if crate::auth::is_https(&headers) {
            "; Secure"
        } else {
            ""
        }
    );
    crate::with_lang_cookie(
        crate::redirect_with_cookie(&format!("{prefix}/"), &cookie),
        &lang,
        &headers,
    )
}

/// Renders the upload page for a guest with a valid voucher cookie.
pub(crate) fn upload_page(voucher: &Voucher, copy: &ui::Copy) -> String {
    let remaining = voucher.remaining_uses();
    let expires = OffsetDateTime::from_unix_timestamp(voucher.expires_at)
        .ok()
        .and_then(|value| value.format(&crate::DATE_FORMAT).ok())
        .unwrap_or_default();
    ui::voucher_upload_page(copy, &voucher.label, remaining, &expires)
}
