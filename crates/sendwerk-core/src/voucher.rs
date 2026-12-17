//! Guest vouchers: an account holder lets a guest send a transfer without an
//! account, within the voucher's lifetime and use count and the issuer's quota.

use serde::{Deserialize, Serialize};
use time::{Duration, OffsetDateTime};

pub const MAX_VOUCHER_DAYS: u16 = 90;
pub const MAX_VOUCHER_USES: u16 = 20;
pub const MAX_VOUCHER_LABEL_CHARS: usize = 80;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum VoucherError {
    #[error("the voucher lifetime must be between 1 and {MAX_VOUCHER_DAYS} days")]
    BadDays,
    #[error("a voucher must allow between 1 and {MAX_VOUCHER_USES} transfers")]
    BadUses,
    #[error("this voucher has been revoked")]
    Revoked,
    #[error("this voucher has expired")]
    Expired,
    #[error("this voucher has no transfers left")]
    Exhausted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Voucher {
    pub id: String,
    /// Secret in the guest link. Unguessable, so the link is the key.
    pub token: String,
    /// Account that issued the voucher and owns transfers created with it.
    pub issuer: String,
    pub issuer_email: String,
    /// Optional note for the issuer and the guest, never a secret.
    #[serde(default)]
    pub label: String,
    pub created_at: i64,
    pub expires_at: i64,
    /// How many transfers a guest may create with this voucher.
    pub max_uses: u16,
    #[serde(default)]
    pub uses: u16,
    #[serde(default)]
    pub closed: bool,
    /// Transfers created with this voucher, newest last.
    #[serde(default)]
    pub transfers: Vec<String>,
}

impl Voucher {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: String,
        token: String,
        issuer: String,
        issuer_email: String,
        label: &str,
        days: u16,
        max_uses: u16,
    ) -> Result<Self, VoucherError> {
        if days == 0 || days > MAX_VOUCHER_DAYS {
            return Err(VoucherError::BadDays);
        }
        if max_uses == 0 || max_uses > MAX_VOUCHER_USES {
            return Err(VoucherError::BadUses);
        }
        let now = OffsetDateTime::now_utc();
        Ok(Self {
            id,
            token,
            issuer,
            issuer_email,
            label: label.trim().chars().take(MAX_VOUCHER_LABEL_CHARS).collect(),
            created_at: now.unix_timestamp(),
            expires_at: (now + Duration::days(i64::from(days))).unix_timestamp(),
            max_uses,
            uses: 0,
            closed: false,
            transfers: Vec::new(),
        })
    }

    #[must_use]
    pub fn active_at(&self, now: i64) -> bool {
        !self.closed && self.uses < self.max_uses && now < self.expires_at
    }

    #[must_use]
    pub fn remaining_uses(&self) -> u16 {
        self.max_uses.saturating_sub(self.uses)
    }

    /// Records one transfer created with this voucher. Refuses a revoked,
    /// expired or exhausted voucher, and never lets `uses` pass `max_uses`.
    pub fn register_use(&mut self, now: i64, transfer_id: &str) -> Result<(), VoucherError> {
        if self.closed {
            return Err(VoucherError::Revoked);
        }
        if now >= self.expires_at {
            return Err(VoucherError::Expired);
        }
        if self.uses >= self.max_uses {
            return Err(VoucherError::Exhausted);
        }
        self.uses += 1;
        self.transfers.push(transfer_id.to_string());
        Ok(())
    }

    pub fn revoke(&mut self) {
        self.closed = true;
    }

    #[must_use]
    pub fn link(&self, base: &str) -> String {
        let base = base.trim_end_matches('/');
        if base.is_empty() {
            format!("/v/{}", self.token)
        } else {
            format!("{base}/v/{}", self.token)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn voucher() -> Voucher {
        Voucher::new(
            "v1".into(),
            "token".into(),
            "user-1".into(),
            "owner@example.org".into(),
            "  Steuerunterlagen  ",
            7,
            2,
        )
        .expect("voucher")
    }

    #[test]
    fn a_voucher_has_a_label_limit_and_an_expiry() {
        let v = voucher();
        assert_eq!(v.label, "Steuerunterlagen");
        assert_eq!(v.max_uses, 2);
        assert!(v.active_at(v.created_at));
        assert!(!v.active_at(v.expires_at));
        assert_eq!(v.remaining_uses(), 2);
        assert_eq!(
            v.link("https://sendwerk.eu/"),
            "https://sendwerk.eu/v/token"
        );
    }

    #[test]
    fn uses_are_counted_and_stopped_at_the_limit() {
        let mut v = voucher();
        let now = v.created_at;
        v.register_use(now, "t1").expect("first");
        v.register_use(now, "t2").expect("second");
        assert_eq!(v.remaining_uses(), 0);
        assert_eq!(v.register_use(now, "t3"), Err(VoucherError::Exhausted));
        assert_eq!(v.uses, 2);
        assert_eq!(v.transfers, vec!["t1", "t2"]);
    }

    #[test]
    fn revoked_and_expired_vouchers_refuse_use() {
        let mut v = voucher();
        v.revoke();
        assert!(!v.active_at(v.created_at));
        assert_eq!(
            v.register_use(v.created_at, "t1"),
            Err(VoucherError::Revoked)
        );

        let mut v = voucher();
        assert_eq!(
            v.register_use(v.expires_at, "t1"),
            Err(VoucherError::Expired)
        );
        assert_eq!(v.uses, 0);
    }

    #[test]
    fn bad_days_and_uses_are_refused() {
        assert_eq!(
            Voucher::new("v".into(), "t".into(), "u".into(), "e".into(), "", 0, 1),
            Err(VoucherError::BadDays)
        );
        assert_eq!(
            Voucher::new("v".into(), "t".into(), "u".into(), "e".into(), "", 7, 0),
            Err(VoucherError::BadUses)
        );
        assert_eq!(
            Voucher::new(
                "v".into(),
                "t".into(),
                "u".into(),
                "e".into(),
                "",
                MAX_VOUCHER_DAYS + 1,
                1
            ),
            Err(VoucherError::BadDays)
        );
    }
}
