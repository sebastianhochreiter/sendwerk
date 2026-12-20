//! Signed handover receipts and the per-transfer audit export.
//!
//! The receipt is a small JSON object that names the transfer, every file with
//! its size and SHA-256, the sender, the recipients and whether a virus scan
//! ran. It is signed with Ed25519; the private key is generated once and kept
//! in the database file, the public key travels inside the envelope so a
//! recipient can verify it without asking this server. The signature covers the
//! exact bytes of `receipt_json`, never a re-serialisation of the parsed JSON.

use base64::Engine;
use ring::rand::SystemRandom;
use ring::signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey};
use sendwerk_core::{RecipientGrant, Transfer};
use serde_json::{Value, json};
use time::OffsetDateTime;

pub struct ReceiptKey {
    pair: Ed25519KeyPair,
    key_id: String,
}

impl ReceiptKey {
    /// Reads the stored key or creates a new one. The private key lives in the
    /// instance database, which is already the file the operator backs up and
    /// keeps at 0700.
    pub fn load_or_create(db: &sendwerk_db::Store) -> Result<Self, String> {
        if let Some(stored) = db
            .meta_get("receipt_key_pkcs8")
            .map_err(|e| e.to_string())?
        {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(stored)
                .map_err(|e| e.to_string())?;
            return Self::from_pkcs8(&bytes).ok_or_else(|| "invalid receipt key".to_string());
        }
        let rng = SystemRandom::new();
        let document = Ed25519KeyPair::generate_pkcs8(&rng).map_err(|e| e.to_string())?;
        let bytes = document.as_ref().to_vec();
        let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
        db.meta_set("receipt_key_pkcs8", &encoded)
            .map_err(|e| e.to_string())?;
        Self::from_pkcs8(&bytes).ok_or_else(|| "invalid generated receipt key".to_string())
    }

    fn from_pkcs8(bytes: &[u8]) -> Option<Self> {
        let pair = Ed25519KeyPair::from_pkcs8(bytes).ok()?;
        let digest = sendwerk_core::sha256_hex(pair.public_key().as_ref());
        Some(Self {
            pair,
            key_id: digest[..16].to_string(),
        })
    }

    pub fn public_key(&self) -> Vec<u8> {
        self.pair.public_key().as_ref().to_vec()
    }

    pub fn key_id(&self) -> String {
        self.key_id.clone()
    }

    pub fn sign(&self, message: &[u8]) -> Vec<u8> {
        self.pair.sign(message).as_ref().to_vec()
    }
}

/// The receipt object itself. Kept free of secrets: no password hash, no access
/// code, only what a recipient or an auditor needs to identify the handover.
pub fn receipt_object(
    transfer: &Transfer,
    completed_at: i64,
    profile: &str,
    scan: &str,
) -> Value {
    let created = transfer
        .created_at()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default();
    let completed = OffsetDateTime::from_unix_timestamp(completed_at)
        .ok()
        .and_then(|value| {
            value
                .format(&time::format_description::well_known::Rfc3339)
                .ok()
        })
        .unwrap_or_default();
    let files: Vec<Value> = transfer
        .files()
        .iter()
        .map(|file| {
            json!({
                "file_id": file.id().to_string(),
                "name": file.name(),
                "size": file.size(),
                "sha256": file.sha256(),
            })
        })
        .collect();
    json!({
        "version": 2,
        "transfer_id": transfer.id().to_string(),
        "created_at": created,
        "completed_at": completed,
        "sent_at": completed_at,
        "recipient_count": transfer.grants().len(),
        "profile": profile,
        "scan": scan,
        "encrypted": transfer.is_encrypted(),
        "files": files,
        "downloads_total": transfer.downloads(),
    })
}

/// Wraps the receipt in a self-contained envelope: the pretty copy for humans,
/// the exact signed bytes and the public key for verifiers.
pub fn signed_envelope(key: &ReceiptKey, receipt: &Value) -> Result<String, String> {
    let canonical = serde_json::to_string(receipt).map_err(|e| e.to_string())?;
    let signature = key.sign(canonical.as_bytes());
    let envelope = json!({
        "algorithm": "ed25519",
        "key_id": key.key_id(),
        "public_key": hex(&key.public_key()),
        "receipt": receipt,
        "receipt_json": canonical,
        "signature": base64::engine::general_purpose::STANDARD.encode(signature),
    });
    serde_json::to_string_pretty(&envelope).map_err(|e| e.to_string())
}

/// Verifies an envelope without touching the database. Returns the parsed
/// receipt when the signature matches the signed bytes.
pub fn verify_envelope(envelope: &Value) -> Result<Value, String> {
    if envelope.get("algorithm").and_then(Value::as_str) != Some("ed25519") {
        return Err("unsupported receipt signature algorithm".into());
    }
    let canonical = envelope
        .get("receipt_json")
        .and_then(Value::as_str)
        .ok_or("envelope has no receipt_json")?;
    let public_hex = envelope
        .get("public_key")
        .and_then(Value::as_str)
        .ok_or("envelope has no public_key")?;
    let signature = envelope
        .get("signature")
        .and_then(Value::as_str)
        .ok_or("envelope has no signature")?;
    let public = unhex(public_hex).ok_or("public_key is not hex")?;
    if public.len() != 32
        || envelope.get("key_id").and_then(Value::as_str)
            != Some(&sendwerk_core::sha256_hex(&public)[..16])
    {
        return Err("invalid receipt key or fingerprint".into());
    }
    let signature = base64::engine::general_purpose::STANDARD
        .decode(signature)
        .map_err(|e| e.to_string())?;
    let parsed: Value = serde_json::from_str(canonical).map_err(|e| e.to_string())?;
    let shown = envelope.get("receipt").cloned().unwrap_or(Value::Null);
    if parsed != shown {
        return Err("receipt and receipt_json differ".into());
    }
    UnparsedPublicKey::new(&ED25519, public)
        .verify(canonical.as_bytes(), &signature)
        .map_err(|_| "signature does not match the receipt".to_string())?;
    Ok(parsed)
}

/// Verify against the independently trusted public key of this instance.
pub fn verify_envelope_with_key(envelope: &Value, expected: &[u8]) -> Result<Value, String> {
    if envelope
        .get("public_key")
        .and_then(Value::as_str)
        .and_then(unhex)
        .as_deref()
        != Some(expected)
    {
        return Err("untrusted receipt key".into());
    }
    verify_envelope(envelope)
}

pub fn recipient_rows(grants: &[RecipientGrant]) -> Vec<Value> {
    grants
        .iter()
        .map(|grant| {
            json!({
                "email": grant.email,
                "token": grant.token,
                "downloads": grant.downloads,
                "max_downloads": grant.max_downloads,
                "revoked": grant.revoked_at.is_some(),
            })
        })
        .collect()
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
        .collect()
}

/// CET/CEST without pulling a time zone database into the binary. The switch
/// is the last Sunday of March and October at 01:00 UTC.
fn vienna_offset(utc: OffsetDateTime) -> time::UtcOffset {
    let year = utc.year();
    let march_last_sunday = last_sunday(year, time::Month::March);
    let october_last_sunday = last_sunday(year, time::Month::October);
    let start = date_utc(year, time::Month::March, march_last_sunday, 1);
    let end = date_utc(year, time::Month::October, october_last_sunday, 1);
    if utc >= start && utc < end {
        time::UtcOffset::from_hms(2, 0, 0).unwrap_or(time::UtcOffset::UTC)
    } else {
        time::UtcOffset::from_hms(1, 0, 0).unwrap_or(time::UtcOffset::UTC)
    }
}

fn last_sunday(year: i32, month: time::Month) -> u8 {
    let first = time::Date::from_calendar_date(year, month, 1).unwrap_or_else(|_| {
        time::Date::from_calendar_date(1970, time::Month::January, 1).expect("epoch")
    });
    let last_day = month.length(year);
    let last = time::Date::from_calendar_date(year, month, last_day).unwrap_or(first);
    let weekday = last.weekday().number_from_sunday();
    last_day - (weekday - 1)
}

fn date_utc(year: i32, month: time::Month, day: u8, hour: u8) -> OffsetDateTime {
    time::Date::from_calendar_date(year, month, day)
        .and_then(|date| date.with_hms(hour, 0, 0))
        .map(|dt| dt.assume_utc())
        .unwrap_or(OffsetDateTime::UNIX_EPOCH)
}

/// RFC-3339 in Vienna local time, the way the operator and the recipient read
/// the clock.
pub fn vienna_time(unix: i64) -> String {
    let utc = OffsetDateTime::from_unix_timestamp(unix).unwrap_or(OffsetDateTime::UNIX_EPOCH);
    utc.to_offset(vienna_offset(utc))
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

fn csv_field(text: &str) -> String {
    let safe;
    let text = if text.starts_with(['\t', '\r', '\n'])
        || text.trim_start().starts_with(['=', '+', '-', '@'])
    {
        safe = format!("'{text}");
        safe.as_str()
    } else {
        text
    };
    if text.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_string()
    }
}

/// CSV export of the per-transfer audit trail. Columns are stable so a
/// spreadsheet or an auditor's script can read them without guessing.
pub fn audit_csv(entries: &[sendwerk_db::AuditEntry]) -> String {
    let mut out =
        String::from("time_vienna,time_utc,transfer_id,kind,actor,file_name,file_id,detail\n");
    for entry in entries {
        let detail = entry
            .detail
            .as_ref()
            .map(|value| value.to_string())
            .unwrap_or_default();
        out.push_str(&format!(
            "{},{},{},{},{},{},{},{}\n",
            csv_field(&vienna_time(entry.at)),
            csv_field(
                &OffsetDateTime::from_unix_timestamp(entry.at)
                    .ok()
                    .and_then(|value| value
                        .format(&time::format_description::well_known::Rfc3339)
                        .ok())
                    .unwrap_or_default()
            ),
            csv_field(&entry.transfer_id),
            csv_field(&entry.kind),
            csv_field(&entry.actor),
            csv_field(entry.file_name.as_deref().unwrap_or("")),
            csv_field(entry.file_id.as_deref().unwrap_or("")),
            csv_field(&detail),
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> ReceiptKey {
        let rng = SystemRandom::new();
        let document = Ed25519KeyPair::generate_pkcs8(&rng).expect("key");
        ReceiptKey::from_pkcs8(document.as_ref()).expect("key")
    }

    #[test]
    fn a_receipt_verifies_and_a_changed_byte_breaks_the_signature() {
        let key = key();
        let transfer = Transfer::new(
            sendwerk_core::Validity::default(),
            sendwerk_core::DownloadPolicy::default(),
        );
        let receipt = receipt_object(
            &transfer,
            1_700_000_000,
            "scan-first",
            "clean",
        );
        let envelope: Value =
            serde_json::from_str(&signed_envelope(&key, &receipt).expect("sign")).expect("json");
        assert!(verify_envelope(&envelope).is_ok());

        let mut tampered = envelope.clone();
        tampered["receipt_json"] = Value::String(
            envelope["receipt_json"]
                .as_str()
                .expect("string")
                .replace("scan-first", "standard"),
        );
        tampered["receipt"]["profile"] = Value::String("standard".into());
        assert!(verify_envelope(&tampered).is_err());
    }

    #[test]
    fn rejects_untrusted_keys_and_malformed_hex() {
        let signer = key();
        let other = key();
        let envelope: Value =
            serde_json::from_str(&signed_envelope(&signer, &json!({"test": true})).expect("sign"))
                .expect("json");
        assert!(verify_envelope_with_key(&envelope, &signer.public_key()).is_ok());
        assert!(verify_envelope_with_key(&envelope, &other.public_key()).is_err());
        assert!(unhex("aéa").is_none());
        assert_eq!(csv_field(" =1+1"), "' =1+1");
    }

    #[test]
    fn vienna_time_switches_between_cet_and_cest() {
        // 1 July 2026 is CEST (UTC+2), 1 January 2026 is CET (UTC+1).
        assert!(vienna_time(1_782_864_000).ends_with("+02:00"));
        assert!(vienna_time(1_767_225_600).ends_with("+01:00"));
    }

    #[test]
    fn audit_csv_quotes_commas_and_quotes() {
        let entry = sendwerk_db::AuditEntry {
            at: 1_767_225_600,
            transfer_id: "t1".into(),
            kind: "transfer.downloaded".into(),
            actor: "a@example.at".into(),
            file_id: Some("f1".into()),
            file_name: Some("a,\"b\".pdf".into()),
            detail: Some(json!({ "bytes": 1 })),
        };
        let csv = audit_csv(&[entry]);
        assert!(csv.contains("\"a,\"\"b\"\".pdf\""));
        assert_eq!(csv.lines().count(), 2);
    }
}
