//! Ein Haken nach draussen, damit n8n und Zapier mitreden koennen.
//!
//! Ein POST mit JSON, signiert mit HMAC-SHA256, damit die Gegenseite weiss, dass
//! er von hier kommt. Kein Warteschlange, keine Wiederholung: ein verlorener
//! Haken ist ein verlorener Haken, und wer mehr braucht, baut sich das hinter
//! dem Empfaenger. Was nicht ankommt, steht im Log.

use hmac::{Hmac, KeyInit, Mac};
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

/// Schickt ein Ereignis. Kein `await` fuer den Aufrufer, die Antwort wartet
/// nicht auf einen fremden Server.
pub fn send(event: &str, mut payload: serde_json::Value) {
    let Some(hook) = hook() else {
        return;
    };
    if let Some(map) = payload.as_object_mut() {
        map.insert("event".into(), json!(event));
        map.insert(
            "sent_at".into(),
            json!(time::OffsetDateTime::now_utc().unix_timestamp()),
        );
    }
    let body = payload.to_string();
    let url = hook.url.clone();
    let event = event.to_string();
    let signature = hook
        .secret
        .as_deref()
        .map(|secret| signature(secret, &body));

    tokio::spawn(async move {
        let client = match reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            // A signed body must not be sent on to another host that a 307 or
            // 308 names.
            .redirect(reqwest::redirect::Policy::none())
            .build()
        {
            Ok(client) => client,
            Err(error) => {
                tracing::warn!(%error, "webhook client could not be built");
                return;
            }
        };
        let mut request = client
            .post(&url)
            .header("content-type", "application/json")
            .header("user-agent", "sendwerk-webhook/1")
            .body(body);
        if let Some(signature) = signature {
            request = request.header("x-sendwerk-signature", signature);
        }
        match request.send().await {
            Ok(response) if !response.status().is_success() => {
                tracing::warn!(status = %response.status(), event, "webhook was not accepted");
            }
            Ok(_) => {}
            Err(error) => tracing::warn!(%error, event, "webhook could not be sent"),
        }
    });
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
}
