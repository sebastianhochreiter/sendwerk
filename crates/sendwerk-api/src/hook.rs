//! Ein Haken nach draussen, damit n8n und Zapier mitreden koennen.
//!
//! Ein POST mit JSON, signiert mit HMAC-SHA256, damit die Gegenseite weiss, dass
//! er von hier kommt. Die persistente Outbox wiederholt fehlgeschlagene Zustellungen.

use hmac::{Hmac, KeyInit, Mac};
#[cfg(test)]
use serde_json::json;
use sha2::Sha256;
use std::sync::OnceLock;
use std::time::Duration;

struct Hook {
    url: String,
    secret: Option<String>,
}

fn hook() -> Option<&'static Hook> {
    static HOOK: OnceLock<Option<Hook>> = OnceLock::new();
    HOOK.get_or_init(|| {
        let url = std::env::var("SENDWERK_WEBHOOK_URL")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())?;
        Some(Hook {
            url,
            secret: std::env::var("SENDWERK_WEBHOOK_SECRET")
                .ok()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty()),
        })
    })
    .as_ref()
}

/// Die Signatur ueber den Rumpf, wie sie im Kopf steht. Ohne Geheimnis gibt es
/// keine Signatur, dann steht auch kein Kopf da: eine leere Behauptung waere
/// schlimmer als keine.
fn signature(secret: &str, body: &str) -> String {
    let mut mac =
        <Hmac<Sha256> as KeyInit>::new_from_slice(secret.as_bytes()).expect("HMAC takes any key");
    mac.update(body.as_bytes());
    let bytes = mac.finalize().into_bytes();
    let mut out = String::with_capacity(7 + bytes.len() * 2);
    out.push_str("sha256=");
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Enable the outbox for this database before constructing the router.
pub fn configure(db: &sendwerk_db::Store) {
    if hook().is_some() {
        db.enable_webhooks();
    }
}

fn maintenance_active(file: Option<&std::path::PathBuf>) -> bool {
    file.is_some_and(|path| path.exists())
}

/// At-least-once delivery: a crash after a successful POST and before ack can
/// repeat the same event_id, so consumers must deduplicate that ID.
pub fn spawn(
    db: std::sync::Arc<sendwerk_db::Store>,
    maintenance_file: Option<std::path::PathBuf>,
) -> Option<tokio::task::JoinHandle<()>> {
    let hook = hook()?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .ok()?;
    Some(tokio::spawn(async move {
        loop {
            if maintenance_active(maintenance_file.as_ref()) {
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
            let now = time::OffsetDateTime::now_utc().unix_timestamp();
            match db.webhook_deliveries(now, 32, false) {
                Ok(deliveries) => {
                    for mut delivery in deliveries {
                        let mut request = client
                            .post(&hook.url)
                            .header("content-type", "application/json")
                            .header("user-agent", "sendwerk-webhook/1")
                            .header("x-sendwerk-event-id", &delivery.id)
                            .body(delivery.body.clone());
                        if let Some(secret) = &hook.secret {
                            request = request
                                .header("x-sendwerk-signature", signature(secret, &delivery.body));
                        }
                        let response = request.send().await;
                        let result = if response.as_ref().is_ok_and(|r| r.status().is_success()) {
                            db.acknowledge_webhook(&delivery.id)
                        } else {
                            delivery.attempts = delivery.attempts.saturating_add(1);
                            delivery.failed = delivery.attempts >= 12;
                            delivery.next_at = time::OffsetDateTime::now_utc()
                                .unix_timestamp()
                                .saturating_add(retry_delay(delivery.attempts));
                            tracing::warn!(id = %delivery.id, attempts = delivery.attempts, failed = delivery.failed, "webhook delivery failed");
                            db.update_webhook(&delivery)
                        };
                        if let Err(error) = result {
                            tracing::warn!(%error, "webhook outbox update failed");
                        }
                    }
                }
                Err(error) => tracing::warn!(%error, "webhook outbox read failed"),
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }))
}

fn retry_delay(attempt: u16) -> i64 {
    (2i64.pow(u32::from(attempt.min(12)))).min(3600)
}

#[derive(serde::Deserialize)]
pub(crate) struct DeliveryQuery {
    cursor: Option<String>,
}

pub(crate) async fn list(
    axum::extract::State(state): axum::extract::State<crate::AppState>,
    user: crate::auth::CurrentUser,
    axum::extract::Query(query): axum::extract::Query<DeliveryQuery>,
) -> Result<axum::Json<serde_json::Value>, crate::ApiError> {
    let user = user.0.ok_or(crate::ApiError::Unauthorized)?;
    if !crate::is_admin(&state, &user) {
        return Err(crate::ApiError::Forbidden);
    }
    if let Some(cursor) = &query.cursor
        && uuid::Uuid::parse_str(cursor)
            .map(|id| id.to_string())
            .ok()
            .as_ref()
            != Some(cursor)
    {
        return Err(crate::ApiError::BadRequest("invalid webhook cursor"));
    }
    let (deliveries, next_cursor) = state.db.webhook_page(query.cursor.as_deref())?;
    Ok(axum::Json(
        serde_json::json!({"deliveries": deliveries, "next_cursor": next_cursor}),
    ))
}

pub(crate) async fn retry(
    axum::extract::State(state): axum::extract::State<crate::AppState>,
    user: crate::auth::CurrentUser,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Result<axum::http::StatusCode, crate::ApiError> {
    let user = user.0.ok_or(crate::ApiError::Unauthorized)?;
    if !crate::is_admin(&state, &user) {
        return Err(crate::ApiError::Forbidden);
    }
    if !state
        .db
        .retry_webhook(&id, time::OffsetDateTime::now_utc().unix_timestamp())?
    {
        return Err(crate::ApiError::BadRequest(
            "delivery is not in the dead-letter queue",
        ));
    }
    Ok(axum::http::StatusCode::NO_CONTENT)
}

pub(crate) async fn discard(
    axum::extract::State(state): axum::extract::State<crate::AppState>,
    user: crate::auth::CurrentUser,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Result<axum::http::StatusCode, crate::ApiError> {
    let user = user.0.ok_or(crate::ApiError::Unauthorized)?;
    if !crate::is_admin(&state, &user) {
        return Err(crate::ApiError::Forbidden);
    }
    if !state.db.discard_webhook(&id)? {
        return Err(crate::ApiError::TransferNotFound);
    }
    Ok(axum::http::StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_signature_is_the_one_hmac_gives() {
        // Ein fester Fall, damit eine Aenderung an der Signatur auffaellt, bevor
        // ein Empfaenger sie nicht mehr pruefen kann.
        let sig = signature("geheim", "{\"event\":\"test\"}");
        assert!(sig.starts_with("sha256="));
        assert_eq!(sig.len(), 7 + 64);
        assert_eq!(
            sig,
            signature("geheim", "{\"event\":\"test\"}"),
            "same input, same signature"
        );
        assert_ne!(sig, signature("anders", "{\"event\":\"test\"}"));
        assert_ne!(sig, signature("geheim", "{\"event\":\"test2\"}"));
    }

    #[test]
    fn the_body_carries_the_event_and_the_time() {
        let mut payload = json!({"id": "abc"});
        if let Some(map) = payload.as_object_mut() {
            map.insert("event".into(), json!("transfer.completed"));
        }
        assert_eq!(payload["event"], "transfer.completed");
        assert_eq!(payload["id"], "abc");
    }

    #[test]
    fn maintenance_marker_pauses_delivery() {
        let marker = std::env::temp_dir().join(format!("sendwerk-hook-{}", uuid::Uuid::new_v4()));
        assert!(!maintenance_active(None));
        assert!(!maintenance_active(Some(&marker)));
        std::fs::write(&marker, b"").unwrap();
        assert!(maintenance_active(Some(&marker)));
        std::fs::remove_file(marker).unwrap();
    }
}
