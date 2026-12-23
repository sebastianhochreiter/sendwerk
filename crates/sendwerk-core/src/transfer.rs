//! Transfers, files and their state machine.
//!
//! The rules are the ones users already know from FileSender:
//!
//! * a transfer starts as `uploading` and only becomes `available` when every
//!   chunk of every file has arrived
//! * validity is 7 days by default and never more than 20
//! * a download limit of zero means unlimited
//! * an expired or closed transfer cannot be downloaded
//!
//! One behaviour is deliberately stricter than FileSender 3.16 before #2951:
//! asking a transfer to complete while a file still has chunks missing returns
//! the list of those files instead of a bare failure, and the state stays
//! `uploading` so a later attempt can succeed. That is the bug this model was
//! written against.

use crate::chunk::{ChunkError, ChunkGrid};
use crate::ids::{FileId, TransferId};
use std::collections::BTreeSet;
use time::{Duration, OffsetDateTime};

pub const DEFAULT_DAYS_VALID: u8 = 7;
pub const MAX_DAYS_VALID: u8 = 20;

/// Most addresses one transfer is mailed to.
pub const MAX_RECIPIENTS: usize = 20;

/// Length of the access code that is mailed to one bound recipient.
pub const CODE_LENGTH: usize = 8;
/// How long a code may be entered after it was sent.
pub const CODE_TTL_SECONDS: i64 = 15 * 60;
/// Wrong codes allowed before the transfer locks and a new code has to be issued.
pub const CODE_MAX_ATTEMPTS: u8 = 5;
/// Longest neutral reference (a claim number) that travels in the code mail.
pub const MAX_REFERENCE_CHARS: usize = 80;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ValidityError {
    #[error("validity must be between 1 and {MAX_DAYS_VALID} days, got {0}")]
    OutOfRange(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Validity {
    days: u8,
}

impl Validity {
    pub fn new(days: u8) -> Result<Self, ValidityError> {
        if days == 0 || days > MAX_DAYS_VALID {
            return Err(ValidityError::OutOfRange(days));
        }
        Ok(Self { days })
    }

    /// A validity read back from storage. A transfer that was extended has
    /// more than 20 days counted from its creation, although it never ends more
    /// than 20 days after the extension, so reading it back must accept that.
    pub fn from_stored(days: u8) -> Result<Self, ValidityError> {
        if days == 0 {
            return Err(ValidityError::OutOfRange(days));
        }
        Ok(Self { days })
    }

    #[must_use]
    pub fn days(self) -> u8 {
        self.days
    }
}

impl Default for Validity {
    fn default() -> Self {
        Self {
            days: DEFAULT_DAYS_VALID,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DownloadPolicy {
    max_downloads: u32,
}

impl DownloadPolicy {
    /// Zero means unlimited, as in `max_transfer_downloads`.
    #[must_use]
    pub fn new(max_downloads: u32) -> Self {
        Self { max_downloads }
    }

    #[must_use]
    pub fn max_downloads(self) -> u32 {
        self.max_downloads
    }

    #[must_use]
    pub fn allows(self, downloads_so_far: u32) -> bool {
        self.max_downloads == 0 || downloads_so_far < self.max_downloads
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferState {
    Uploading,
    Available,
    Expired,
    Closed,
}

impl TransferState {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Uploading => "uploading",
            Self::Available => "available",
            Self::Expired => "expired",
            Self::Closed => "closed",
        }
    }

    #[must_use]
    pub fn can_download(self) -> bool {
        matches!(self, Self::Available)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TransferError {
    #[error("transfer is not uploading")]
    NotUploading,
    #[error("transfer is not available")]
    NotAvailable,
    #[error("download limit reached")]
    DownloadLimitReached,
    #[error("transfer has expired")]
    Expired,
    #[error("file {file_id} is missing {missing} of {total} chunks")]
    IncompleteFile {
        file_id: FileId,
        missing: u64,
        total: u64,
    },
    #[error("chunk index {index} is not part of this file")]
    ChunkNotInFile { index: u64 },
    #[error("a file with that name already exists in this transfer")]
    DuplicateFileName,
    #[error("not a usable email address: {0}")]
    InvalidRecipient(String),
    #[error("this transfer already runs as long as it may")]
    AtTheLimit,
    #[error("at most {0} recipients per transfer")]
    TooManyRecipients(usize),
    #[error("this recipient link is unknown")]
    GrantUnknown,
    #[error("this recipient link was revoked")]
    GrantRevoked,
    #[error("this recipient reached its download limit")]
    GrantLimitReached,
    #[error(transparent)]
    Chunk(#[from] ChunkError),
}

/// One recipient of a transfer with its own capability link. The token is the
/// secret in that link; it can be revoked, and it may carry its own download
/// budget independent of the transfer level limit (zero means it inherits the
/// transfer policy).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RecipientGrant {
    pub email: String,
    pub token: String,
    #[serde(default)]
    pub max_downloads: u32,
    #[serde(default)]
    pub downloads: u32,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub revoked_at: Option<i64>,
    #[serde(default)]
    pub last_download_at: Option<i64>,
}

impl RecipientGrant {
    #[must_use]
    pub fn active(&self) -> bool {
        self.revoked_at.is_none()
    }

    #[must_use]
    pub fn effective_max(&self, policy: DownloadPolicy) -> u32 {
        if self.max_downloads > 0 {
            self.max_downloads
        } else {
            policy.max_downloads()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    id: FileId,
    name: String,
    grid: ChunkGrid,
    received: BTreeSet<u64>,
    sha256: Option<String>,
}

impl FileEntry {
    pub fn new(name: impl Into<String>, size: u64, chunk_size: u64) -> Result<Self, ChunkError> {
        Ok(Self {
            id: FileId::new(),
            name: name.into(),
            grid: ChunkGrid::new(chunk_size, size)?,
            received: BTreeSet::new(),
            sha256: None,
        })
    }

    /// Rebuilds an entry from stored state. The chunk indices are trusted as
    /// given, so callers must come from the database and not from a request.
    #[must_use]
    pub fn restore(
        id: FileId,
        name: String,
        size: u64,
        chunk_size: u64,
        received: BTreeSet<u64>,
    ) -> Self {
        Self {
            id,
            name,
            grid: ChunkGrid::with_chunk_size(chunk_size, size),
            received,
            sha256: None,
        }
    }

    /// SHA-256 over the stored bytes, once the upload was completed and
    /// verified. `None` for transfers created before the digest existed.
    #[must_use]
    pub fn sha256(&self) -> Option<&str> {
        self.sha256.as_deref()
    }

    pub fn set_sha256(&mut self, digest: Option<String>) {
        self.sha256 = digest;
    }

    #[must_use]
    pub fn id(&self) -> FileId {
        self.id
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    #[must_use]
    pub fn grid(&self) -> ChunkGrid {
        self.grid
    }

    #[must_use]
    pub fn size(&self) -> u64 {
        self.grid.total_size()
    }

    /// Empty files count as complete, they have nothing to upload.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.received.len() as u64 == self.grid.chunk_count()
    }

    #[must_use]
    pub fn has_chunk(&self, index: u64) -> bool {
        self.received.contains(&index)
    }

    /// Chunk indices that have not arrived yet, in order.
    #[must_use]
    pub fn missing(&self) -> Vec<u64> {
        self.grid
            .indices()
            .filter(|i| !self.received.contains(i))
            .collect()
    }

    /// Records that a chunk arrived. An empty chunk is only accepted when the
    /// grid says it is the empty tail of an empty file, everything else is
    /// rejected by the storage layer on length.
    pub fn mark_chunk(&mut self, index: u64) -> Result<(), TransferError> {
        if index >= self.grid.chunk_count() {
            return Err(TransferError::ChunkNotInFile { index });
        }
        self.received.insert(index);
        Ok(())
    }

    /// Digest over the bytes, given in chunk order. The caller passes the
    /// stored bytes so the digest covers what is on disk or in the bucket.
    #[must_use]
    pub fn digest(&self, chunks: &[Vec<u8>]) -> Option<String> {
        if !self.is_complete() || chunks.len() as u64 != self.grid.chunk_count() {
            return None;
        }
        let mut hasher = crate::digest::Sha256Hasher::new();
        for chunk in chunks {
            hasher.update(chunk);
        }
        Some(hasher.finish_hex())
    }
}

#[derive(Debug, Clone)]
pub struct Transfer {
    id: TransferId,
    files: Vec<FileEntry>,
    state: TransferState,
    validity: Validity,
    policy: DownloadPolicy,
    downloads: u32,
    created_at: OffsetDateTime,
    recipients: Vec<String>,
    owner: Option<String>,
    lang: Option<String>,
    /// A line the sender writes for the recipient, shown above the files.
    description: Option<String>,
    /// Argon2 hash of the password for the share link, empty when there is none.
    password_hash: Option<String>,
    /// The browser encrypted the files; the server holds only ciphertext and
    /// never sees the key.
    encrypted: bool,
    /// Set once the owner was told that the first download happened.
    notified_download: bool,
    last_download_at: Option<OffsetDateTime>,
    /// Neutral reference for the code mail, such as a claim number.
    reference: Option<String>,
    /// When set, the transfer is opened with a mailed one-time code instead of
    /// a link. Exactly one address, the only place the code goes.
    code_recipient: Option<String>,
    /// Argon2 hash of the current one-time code, empty until one was issued.
    code_hash: Option<String>,
    code_expires_at: Option<OffsetDateTime>,
    code_attempts: u8,
    code_used_at: Option<OffsetDateTime>,
    code_locked: bool,
    /// When the current code was last sent, for the resend throttle.
    code_sent_at: Option<OffsetDateTime>,
    /// Per-recipient capability links, each revocable and limited on its own.
    grants: Vec<RecipientGrant>,
    /// Named operating profile of the instance when the transfer was created
    /// ("scan-first", "e2ee-first", "standard").
    profile: Option<String>,
    /// The signed handover receipt, as the JSON envelope that is served and can
    /// be verified without this server.
    receipt: Option<String>,
    organization: Option<crate::TransferOrganization>,
    retention: Option<crate::Retention>,
    contents_deleted: bool,
}

impl Transfer {
    #[must_use]
    pub fn new(validity: Validity, policy: DownloadPolicy) -> Self {
        Self {
            id: TransferId::new(),
            files: Vec::new(),
            state: TransferState::Uploading,
            validity,
            policy,
            downloads: 0,
            created_at: OffsetDateTime::now_utc(),
            recipients: Vec::new(),
            owner: None,
            lang: None,
            description: None,
            password_hash: None,
            encrypted: false,
            notified_download: false,
            last_download_at: None,
            reference: None,
            code_recipient: None,
            code_hash: None,
            code_expires_at: None,
            code_attempts: 0,
            code_used_at: None,
            code_locked: false,
            code_sent_at: None,
            grants: Vec::new(),
            profile: None,
            receipt: None,
            organization: None,
            retention: None,
            contents_deleted: false,
        }
    }

    /// Rebuilds a transfer from persisted state.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn restore(
        id: TransferId,
        files: Vec<FileEntry>,
        state: TransferState,
        validity: Validity,
        policy: DownloadPolicy,
        downloads: u32,
        created_at: OffsetDateTime,
        recipients: Vec<String>,
        owner: Option<String>,
        lang: Option<String>,
        description: Option<String>,
        password_hash: Option<String>,
        notified_download: bool,
        last_download_at: Option<OffsetDateTime>,
        reference: Option<String>,
        code_recipient: Option<String>,
        code_hash: Option<String>,
        code_expires_at: Option<OffsetDateTime>,
        code_attempts: u8,
        code_used_at: Option<OffsetDateTime>,
        code_locked: bool,
        code_sent_at: Option<OffsetDateTime>,
    ) -> Self {
        Self {
            id,
            files,
            state,
            validity,
            policy,
            downloads,
            created_at,
            recipients,
            owner,
            lang,
            description,
            password_hash,
            encrypted: false,
            notified_download,
            last_download_at,
            reference,
            code_recipient,
            code_hash,
            code_expires_at,
            code_attempts,
            code_used_at,
            code_locked,
            code_sent_at,
            grants: Vec::new(),
            profile: None,
            receipt: None,
            organization: None,
            retention: None,
            contents_deleted: false,
        }
    }

    /// Per-recipient links of this transfer.
    pub fn organization(&self) -> Option<&crate::TransferOrganization> {
        self.organization.as_ref()
    }

    pub fn set_organization(&mut self, organization: Option<crate::TransferOrganization>) {
        self.organization = organization;
    }

    pub fn retention(&self) -> Option<crate::Retention> {
        self.retention
    }

    pub fn set_retention(&mut self, retention: Option<crate::Retention>) {
        self.retention = retention;
    }

    /// Retained metadata no longer reserves storage after confirmed chunk removal.
    pub fn contents_deleted(&self) -> bool {
        self.contents_deleted
    }

    pub fn mark_contents_deleted(&mut self) {
        if matches!(self.state, TransferState::Closed | TransferState::Expired) {
            self.contents_deleted = true;
        }
    }

    #[must_use]
    pub fn grants(&self) -> &[RecipientGrant] {
        &self.grants
    }

    pub fn set_grants(&mut self, grants: Vec<RecipientGrant>) {
        self.grants = grants;
    }

    #[must_use]
    pub fn grant(&self, email: &str) -> Option<&RecipientGrant> {
        self.grants
            .iter()
            .find(|grant| grant.email.eq_ignore_ascii_case(email))
    }

    #[must_use]
    pub fn grant_by_token(&self, token: &str) -> Option<&RecipientGrant> {
        self.grants.iter().find(|grant| grant.token == token)
    }

    /// Creates one grant per recipient that does not have one yet. Existing
    /// grants keep their token and counters, so calling this twice never
    /// invalidates a link that was already mailed.
    pub fn ensure_grants(&mut self, tokens: &[(String, String)], now: OffsetDateTime) {
        for (email, token) in tokens {
            if self.grant(email).is_some() {
                continue;
            }
            self.grants.push(RecipientGrant {
                email: email.clone(),
                token: token.clone(),
                max_downloads: 0,
                downloads: 0,
                created_at: now.unix_timestamp(),
                revoked_at: None,
                last_download_at: None,
            });
        }
    }

    pub fn set_grant_limit(
        &mut self,
        email: &str,
        max_downloads: u32,
    ) -> Result<(), TransferError> {
        let grant = self
            .grants
            .iter_mut()
            .find(|grant| grant.email.eq_ignore_ascii_case(email))
            .ok_or(TransferError::GrantUnknown)?;
        grant.max_downloads = max_downloads;
        Ok(())
    }

    pub fn revoke_grant(&mut self, email: &str, now: OffsetDateTime) -> Result<(), TransferError> {
        let grant = self
            .grants
            .iter_mut()
            .find(|grant| grant.email.eq_ignore_ascii_case(email))
            .ok_or(TransferError::GrantUnknown)?;
        if grant.revoked_at.is_none() {
            grant.revoked_at = Some(now.unix_timestamp());
        }
        Ok(())
    }

    /// Counts a download against one recipient link. Refuses a revoked or
    /// exhausted grant before the transfer level counter is touched.
    pub fn register_grant_download(
        &mut self,
        token: &str,
        now: OffsetDateTime,
    ) -> Result<RecipientGrant, TransferError> {
        let policy = self.policy;
        let grant = self
            .grants
            .iter_mut()
            .find(|grant| grant.token == token)
            .ok_or(TransferError::GrantUnknown)?;
        if grant.revoked_at.is_some() {
            return Err(TransferError::GrantRevoked);
        }
        let max = grant.effective_max(policy);
        if max > 0 && grant.downloads >= max {
            return Err(TransferError::GrantLimitReached);
        }
        grant.downloads += 1;
        grant.last_download_at = Some(now.unix_timestamp());
        Ok(grant.clone())
    }

    #[must_use]
    pub fn profile(&self) -> Option<&str> {
        self.profile.as_deref()
    }

    pub fn set_profile(&mut self, profile: Option<String>) {
        self.profile = profile;
    }

    #[must_use]
    pub fn receipt(&self) -> Option<&str> {
        self.receipt.as_deref()
    }

    pub fn set_receipt(&mut self, receipt: Option<String>) {
        self.receipt = receipt;
    }

    #[must_use]
    pub fn description(&self) -> Option<&str> {
        self.description.as_deref()
    }

    pub fn set_description(&mut self, text: Option<String>) {
        self.description = text
            .map(|text| text.trim().chars().take(400).collect::<String>())
            .filter(|text| !text.is_empty());
    }

    /// The hash of the password that protects the link, if there is one.
    #[must_use]
    pub fn password_hash(&self) -> Option<&str> {
        self.password_hash.as_deref()
    }

    pub fn set_password_hash(&mut self, hash: Option<String>) {
        self.password_hash = hash;
    }

    /// A neutral label for the code mail, for example a claim number. Control
    /// characters are dropped so it can never break a mail header or a line.
    #[must_use]
    pub fn reference(&self) -> Option<&str> {
        self.reference.as_deref()
    }

    pub fn set_reference(&mut self, text: Option<String>) {
        self.reference = text
            .map(|value| {
                value
                    .chars()
                    .filter(|c| !c.is_control())
                    .collect::<String>()
                    .trim()
                    .chars()
                    .take(MAX_REFERENCE_CHARS)
                    .collect::<String>()
            })
            .filter(|value| !value.is_empty());
    }

    /// The one address the code is mailed to, when the transfer uses a code.
    #[must_use]
    pub fn code_recipient(&self) -> Option<&str> {
        self.code_recipient.as_deref()
    }

    /// Binds the transfer to one address for the one-time code. Only one
    /// address, and only one that looks like an address: the code is the only
    /// key to this transfer, so the mail target must not be a list or a header.
    pub fn set_code_recipient(&mut self, email: Option<String>) -> Result<(), TransferError> {
        let Some(raw) = email else {
            self.code_recipient = None;
            return Ok(());
        };
        let value = raw.trim();
        let valid = value.len() <= 254
            && !value.contains(|c: char| c.is_whitespace() || c.is_control())
            && value.matches('@').count() == 1
            && !value.starts_with('@')
            && !value.ends_with('@')
            && value
                .split('@')
                .nth(1)
                .is_some_and(|domain| domain.contains('.'));
        if !valid {
            return Err(TransferError::InvalidRecipient(value.to_string()));
        }
        self.code_recipient = Some(value.to_ascii_lowercase());
        Ok(())
    }

    /// True when this transfer is opened with a mailed one-time code.
    #[must_use]
    pub fn has_code(&self) -> bool {
        self.code_recipient.is_some()
    }

    #[must_use]
    pub fn code_hash(&self) -> Option<&str> {
        self.code_hash.as_deref()
    }

    #[must_use]
    pub fn code_expires_at(&self) -> Option<OffsetDateTime> {
        self.code_expires_at
    }

    #[must_use]
    pub fn code_attempts(&self) -> u8 {
        self.code_attempts
    }

    #[must_use]
    pub fn code_used_at(&self) -> Option<OffsetDateTime> {
        self.code_used_at
    }

    #[must_use]
    pub fn code_locked(&self) -> bool {
        self.code_locked
    }

    #[must_use]
    pub fn code_sent_at(&self) -> Option<OffsetDateTime> {
        self.code_sent_at
    }

    /// Stores a freshly hashed code. Every new code resets the failed attempts,
    /// the lock and the single-use marker: a locked transfer is opened again by
    /// asking for a new code, as the process requires.
    pub fn issue_code(&mut self, hash: String, now: OffsetDateTime) {
        self.code_hash = Some(hash);
        self.code_expires_at = Some(now + Duration::seconds(CODE_TTL_SECONDS));
        self.code_attempts = 0;
        self.code_used_at = None;
        self.code_locked = false;
        self.code_sent_at = Some(now);
    }

    /// Whether the current code can still be entered right now: issued, not
    /// locked, not used, and inside its 15 minute window.
    #[must_use]
    pub fn code_usable(&self, now: OffsetDateTime) -> bool {
        self.code_hash.is_some()
            && !self.code_locked
            && self.code_used_at.is_none()
            && self.code_expires_at.is_some_and(|expires| now < expires)
    }

    /// Records the successful entry. The code itself is spent afterwards; the
    /// cookie derived from its hash is what carries the opened link.
    pub fn mark_code_used(&mut self, now: OffsetDateTime) {
        self.code_used_at = Some(now);
        self.code_attempts = 0;
    }

    /// Counts a wrong code. Returns true when this attempt locks the transfer.
    /// The sender or the recipient then asks for a new code, which clears it.
    pub fn register_code_failure(&mut self) -> bool {
        self.code_attempts = self.code_attempts.saturating_add(1);
        if self.code_attempts >= CODE_MAX_ATTEMPTS {
            self.code_locked = true;
        }
        self.code_locked
    }

    /// Whether the files were encrypted in the browser. The server cannot read,
    /// scan, preview or archive such a transfer.
    #[must_use]
    pub fn is_encrypted(&self) -> bool {
        self.encrypted
    }

    pub fn set_encrypted(&mut self, encrypted: bool) {
        self.encrypted = encrypted;
    }

    #[must_use]
    pub fn notified_download(&self) -> bool {
        self.notified_download
    }

    /// Marks that the owner was told, so the next download does not mail again.
    pub fn mark_download_notified(&mut self) {
        self.notified_download = true;
    }

    #[must_use]
    pub fn last_download_at(&self) -> Option<OffsetDateTime> {
        self.last_download_at
    }

    #[must_use]
    pub fn id(&self) -> TransferId {
        self.id
    }

    #[must_use]
    pub fn state(&self) -> TransferState {
        self.state
    }

    #[must_use]
    pub fn validity(&self) -> Validity {
        self.validity
    }

    #[must_use]
    pub fn policy(&self) -> DownloadPolicy {
        self.policy
    }

    #[must_use]
    pub fn downloads(&self) -> u32 {
        self.downloads
    }

    #[must_use]
    pub fn files(&self) -> &[FileEntry] {
        &self.files
    }

    #[must_use]
    pub fn created_at(&self) -> OffsetDateTime {
        self.created_at
    }

    #[must_use]
    pub fn recipients(&self) -> &[String] {
        &self.recipients
    }

    /// The account a transfer belongs to. `None` for anonymous uploads on
    /// instances that do not ask for a sign in.
    #[must_use]
    pub fn owner(&self) -> Option<&str> {
        self.owner.as_deref()
    }

    pub fn set_owner(&mut self, owner: impl Into<String>) {
        self.owner = Some(owner.into());
    }

    /// Language the sender used, so the mail that goes out on completion
    /// matches it.
    #[must_use]
    pub fn lang(&self) -> Option<&str> {
        self.lang.as_deref()
    }

    pub fn set_lang(&mut self, lang: impl Into<String>) {
        self.lang = Some(lang.into());
    }

    /// Addresses the link goes to once the transfer is available. Deliberately
    /// narrow: one `@`, no spaces, no line breaks, which is what keeps a header
    /// injection out of the mail path.
    pub fn set_recipients(&mut self, recipients: Vec<String>) -> Result<(), TransferError> {
        // Each address gets a mail from the operator's sender, so an open list is
        // a way to send spam in the operator's name.
        if recipients.len() > MAX_RECIPIENTS {
            return Err(TransferError::TooManyRecipients(MAX_RECIPIENTS));
        }
        let mut clean = Vec::new();
        for raw in recipients {
            let value = raw.trim();
            if value.is_empty() {
                continue;
            }
            let valid = value.len() <= 254
                && !value.contains(|c: char| c.is_whitespace() || c.is_control())
                && value.matches('@').count() == 1
                && !value.starts_with('@')
                && !value.ends_with('@')
                && value
                    .split('@')
                    .nth(1)
                    .is_some_and(|domain| domain.contains('.'));
            if !valid {
                return Err(TransferError::InvalidRecipient(value.to_string()));
            }
            clean.push(value.to_string());
        }
        self.recipients = clean;
        Ok(())
    }

    /// Moves the end of an available transfer back by `days`, so that it runs
    /// out `days` after the later of now and its current end. The 20 day limit
    /// holds from today: a transfer can be extended again and again, but never
    /// ends more than 20 days from the moment of the request.
    pub fn extend(&mut self, days: u8, now: OffsetDateTime) -> Result<(), TransferError> {
        if self.state != TransferState::Available || now >= self.expires_at() {
            return Err(TransferError::NotAvailable);
        }
        let base = self.expires_at();
        let wanted = base + Duration::days(i64::from(days));
        let ceiling = match self.retention {
            Some(policy) => self.created_at + Duration::days(i64::from(policy.max_transfer_days)),
            None => now + Duration::days(i64::from(MAX_DAYS_VALID)),
        };
        let end = wanted.min(ceiling);
        // Whole days from creation, rounded down: the end then never lies past
        // the ceiling. A request that would gain less than a day gains nothing,
        // which is how the ceiling shows itself.
        let total = (end - self.created_at).whole_days();
        let total = u8::try_from(total).unwrap_or(u8::MAX);
        if total <= self.validity.days {
            return Err(TransferError::AtTheLimit);
        }
        self.validity = Validity { days: total };
        Ok(())
    }

    #[must_use]
    pub fn expires_at(&self) -> OffsetDateTime {
        self.created_at + Duration::days(i64::from(self.validity.days()))
    }

    pub fn add_file(
        &mut self,
        name: impl Into<String>,
        size: u64,
        chunk_size: u64,
    ) -> Result<FileId, TransferError> {
        if self.state != TransferState::Uploading {
            return Err(TransferError::NotUploading);
        }
        let name = name.into();
        if self.files.iter().any(|f| f.name == name) {
            return Err(TransferError::DuplicateFileName);
        }
        let file = FileEntry::new(name, size, chunk_size)?;
        let id = file.id();
        self.files.push(file);
        Ok(id)
    }

    pub fn file_mut(&mut self, id: FileId) -> Option<&mut FileEntry> {
        self.files.iter_mut().find(|f| f.id == id)
    }

    /// Records a chunk of one file. Only a transfer that is still uploading takes
    /// chunks: once it is available, closed or expired the bytes are final, and
    /// a late chunk would replace what the scanner has already passed.
    pub fn receive_chunk(&mut self, file: FileId, index: u64) -> Result<(), TransferError> {
        if self.state != TransferState::Uploading {
            return Err(TransferError::NotUploading);
        }
        self.file_mut(file)
            .ok_or(TransferError::ChunkNotInFile { index })?
            .mark_chunk(index)
    }

    #[must_use]
    pub fn file(&self, id: FileId) -> Option<&FileEntry> {
        self.files.iter().find(|f| f.id == id)
    }

    /// Files that still have chunks missing.
    #[must_use]
    pub fn incomplete(&self) -> Vec<FileId> {
        self.files
            .iter()
            .filter(|f| !f.is_complete())
            .map(FileEntry::id)
            .collect()
    }

    /// Moves the transfer to `available` when every chunk of every file has
    /// arrived. Called by the client after the last upload and, independently,
    /// by the maintenance task, so a client that disappears mid transfer does
    /// not leave a finished upload stuck in `uploading`.
    pub fn complete(&mut self) -> Result<(), TransferError> {
        if self.state != TransferState::Uploading {
            return Err(TransferError::NotUploading);
        }
        if let Some(file) = self.files.iter().find(|f| !f.is_complete()) {
            return Err(TransferError::IncompleteFile {
                file_id: file.id(),
                missing: file.grid.chunk_count() - file.received.len() as u64,
                total: file.grid.chunk_count(),
            });
        }
        self.state = TransferState::Available;
        Ok(())
    }

    /// Counts a download if the transfer allows it.
    pub fn register_download(&mut self, now: OffsetDateTime) -> Result<(), TransferError> {
        if self.state == TransferState::Expired || now >= self.expires_at() {
            self.state = TransferState::Expired;
            return Err(TransferError::Expired);
        }
        if !self.state.can_download() {
            return Err(TransferError::NotAvailable);
        }
        if !self.policy.allows(self.downloads) {
            return Err(TransferError::DownloadLimitReached);
        }
        self.downloads += 1;
        self.last_download_at = Some(now);
        Ok(())
    }

    /// Applies expiry. Returns true when the state changed.
    pub fn expire_if_due(&mut self, now: OffsetDateTime) -> bool {
        if matches!(
            self.state,
            TransferState::Uploading | TransferState::Available
        ) && now >= self.expires_at()
        {
            self.state = TransferState::Expired;
            return true;
        }
        false
    }

    pub fn close(&mut self) {
        self.state = TransferState::Closed;
    }
}

#[cfg(test)]
mod tests {
    use crate::digest::sha256_hex;

    #[test]
    fn extending_moves_the_end_but_never_past_twenty_days_from_now() {
        use time::Duration as D;
        let mut t = Transfer::new(Validity::new(3).expect("v"), DownloadPolicy::new(0));
        let id = t.add_file("a", 1, 1).expect("file");
        t.receive_chunk(id, 0).expect("chunk");
        t.complete().expect("complete");
        let now = t.expires_at() - D::days(1);
        let before = t.expires_at();

        t.extend(5, now).expect("extend");
        assert!(
            t.expires_at() >= before + D::days(5),
            "moved by the days asked"
        );
        assert!(t.expires_at() <= now + D::days(20));

        // Asked for more than fits: it stops at 20 days from now.
        t.extend(20, now).expect("extend");
        let end = t.expires_at();
        assert!(end <= now + D::days(20), "{end}");
        assert!(end >= now + D::days(19), "reaches the ceiling");

        // At the ceiling there is nothing left to give.
        assert_eq!(t.extend(1, now), Err(TransferError::AtTheLimit));
    }

    #[test]
    fn an_expired_or_unfinished_transfer_cannot_be_extended() {
        use time::Duration as D;
        let mut uploading = Transfer::new(Validity::default(), DownloadPolicy::new(0));
        assert_eq!(
            uploading.extend(1, OffsetDateTime::now_utc()),
            Err(TransferError::NotAvailable)
        );
        let mut done = Transfer::new(Validity::new(1).expect("v"), DownloadPolicy::new(0));
        let id = done.add_file("a", 1, 1).expect("file");
        done.receive_chunk(id, 0).expect("chunk");
        done.complete().expect("complete");
        let late = done.expires_at() + D::seconds(1);
        assert_eq!(done.extend(3, late), Err(TransferError::NotAvailable));
    }

    use super::*;
    use crate::chunk::DEFAULT_CHUNK_SIZE;

    fn transfer_with_one_file(size: u64, chunk_size: u64) -> (Transfer, FileId) {
        let mut t = Transfer::new(Validity::default(), DownloadPolicy::default());
        let id = t
            .add_file("report.pdf", size, chunk_size)
            .expect("file added");
        (t, id)
    }

    #[test]
    fn validity_defaults_to_seven_days() {
        assert_eq!(Validity::default().days(), DEFAULT_DAYS_VALID);
    }

    #[test]
    fn validity_rejects_zero_and_twenty_one() {
        assert!(Validity::new(0).is_err());
        assert!(Validity::new(21).is_err());
        assert_eq!(Validity::new(20).expect("valid").days(), 20);
    }

    #[test]
    fn a_transfer_starts_uploading_and_is_not_downloadable() {
        let (t, _) = transfer_with_one_file(10, 4);
        assert_eq!(t.state(), TransferState::Uploading);
        assert!(!t.state().can_download());
    }

    #[test]
    fn duplicate_file_names_are_rejected() {
        let mut t = Transfer::new(Validity::default(), DownloadPolicy::default());
        t.add_file("a.bin", 10, 4).expect("first");
        assert_eq!(
            t.add_file("a.bin", 10, 4),
            Err(TransferError::DuplicateFileName)
        );
    }

    #[test]
    fn completion_needs_every_chunk() {
        let (mut t, file) = transfer_with_one_file(10, 4);
        t.file_mut(file)
            .expect("file")
            .mark_chunk(0)
            .expect("chunk 0");
        t.file_mut(file)
            .expect("file")
            .mark_chunk(1)
            .expect("chunk 1");
        assert!(matches!(
            t.complete(),
            Err(TransferError::IncompleteFile {
                missing: 1,
                total: 3,
                ..
            })
        ));
        assert_eq!(t.state(), TransferState::Uploading);
    }

    #[test]
    fn completion_succeeds_once_the_last_chunk_arrives() {
        let (mut t, file) = transfer_with_one_file(10, 4);
        for index in 0..3 {
            t.file_mut(file)
                .expect("file")
                .mark_chunk(index)
                .expect("ok");
        }
        assert!(t.complete().is_ok());
        assert_eq!(t.state(), TransferState::Available);
    }

    #[test]
    fn an_empty_file_is_complete_immediately() {
        let (mut t, file) = transfer_with_one_file(0, DEFAULT_CHUNK_SIZE);
        assert!(t.file(file).expect("file").is_complete());
        assert!(t.complete().is_ok());
    }

    #[test]
    fn a_chunk_outside_the_grid_is_rejected() {
        let (mut t, file) = transfer_with_one_file(10, 4);
        assert_eq!(
            t.file_mut(file).expect("file").mark_chunk(3),
            Err(TransferError::ChunkNotInFile { index: 3 })
        );
    }

    #[test]
    fn only_an_uploading_transfer_takes_chunks() {
        let (mut t, file) = transfer_with_one_file(4, 4);
        t.receive_chunk(file, 0).expect("while uploading");
        t.complete().expect("complete");
        assert_eq!(t.receive_chunk(file, 0), Err(TransferError::NotUploading));

        let (mut closed, file) = transfer_with_one_file(4, 4);
        closed.close();
        assert_eq!(
            closed.receive_chunk(file, 0),
            Err(TransferError::NotUploading)
        );

        let (mut t, _) = transfer_with_one_file(4, 4);
        assert_eq!(
            t.receive_chunk(FileId::new(), 0),
            Err(TransferError::ChunkNotInFile { index: 0 })
        );
    }

    #[test]
    fn a_completed_transfer_cannot_take_more_files() {
        let (mut t, file) = transfer_with_one_file(4, 4);
        t.file_mut(file).expect("file").mark_chunk(0).expect("ok");
        t.complete().expect("complete");
        assert_eq!(
            t.add_file("late.bin", 4, 4),
            Err(TransferError::NotUploading)
        );
    }

    #[test]
    fn downloads_are_counted_while_available() {
        let (mut t, file) = transfer_with_one_file(4, 4);
        t.file_mut(file).expect("file").mark_chunk(0).expect("ok");
        t.complete().expect("complete");
        t.register_download(OffsetDateTime::now_utc())
            .expect("first");
        assert_eq!(t.downloads(), 1);
    }

    #[test]
    fn a_limit_of_zero_means_unlimited() {
        let policy = DownloadPolicy::new(0);
        assert!(policy.allows(1_000_000));
    }

    #[test]
    fn a_finite_limit_is_enforced() {
        let mut t = Transfer::new(Validity::default(), DownloadPolicy::new(1));
        let file = t.add_file("a.bin", 4, 4).expect("file");
        t.file_mut(file).expect("file").mark_chunk(0).expect("ok");
        t.complete().expect("complete");
        let now = OffsetDateTime::now_utc();
        t.register_download(now).expect("first");
        assert_eq!(
            t.register_download(now),
            Err(TransferError::DownloadLimitReached)
        );
    }

    #[test]
    fn an_expired_transfer_cannot_be_downloaded() {
        let (mut t, file) = transfer_with_one_file(4, 4);
        t.file_mut(file).expect("file").mark_chunk(0).expect("ok");
        t.complete().expect("complete");
        let later = t.expires_at() + Duration::seconds(1);
        assert_eq!(t.register_download(later), Err(TransferError::Expired));
        assert_eq!(t.state(), TransferState::Expired);
    }

    #[test]
    fn expiry_settles_uploading_transfers_too() {
        let (mut t, _) = transfer_with_one_file(10, 4);
        let later = t.expires_at() + Duration::seconds(1);
        assert!(t.expire_if_due(later));
        assert_eq!(t.state(), TransferState::Expired);
    }

    #[test]
    fn digest_covers_all_bytes_in_order() {
        let (mut t, file) = transfer_with_one_file(5, 3);
        let entry = t.file_mut(file).expect("file");
        entry.mark_chunk(0).expect("0");
        entry.mark_chunk(1).expect("1");
        let digest = entry
            .digest(&[b"abc".to_vec(), b"de".to_vec()])
            .expect("digest");
        assert_eq!(digest, sha256_hex(b"abcde"));
    }

    #[test]
    fn digest_is_none_while_chunks_are_missing() {
        let (mut t, file) = transfer_with_one_file(5, 3);
        let entry = t.file_mut(file).expect("file");
        entry.mark_chunk(0).expect("0");
        assert!(entry.digest(&[b"abc".to_vec()]).is_none());
    }

    #[test]
    fn a_password_and_the_download_notice_live_on_the_transfer() {
        let mut transfer = Transfer::new(Validity::default(), DownloadPolicy::default());
        assert!(transfer.password_hash().is_none(), "no password by default");
        transfer.set_password_hash(Some("$argon2id$hash".to_string()));
        assert_eq!(transfer.password_hash(), Some("$argon2id$hash"));

        let file = transfer.add_file("a.bin", 2, 2).expect("file");
        transfer
            .file_mut(file)
            .expect("file")
            .mark_chunk(0)
            .expect("chunk");
        transfer.complete().expect("complete");

        assert!(!transfer.notified_download(), "nothing to tell yet");
        assert!(transfer.last_download_at().is_none());

        let now = OffsetDateTime::now_utc();
        transfer.register_download(now).expect("download");
        assert_eq!(transfer.last_download_at(), Some(now));
        assert_eq!(transfer.downloads(), 1);
        assert!(!transfer.notified_download());

        transfer.mark_download_notified();
        assert!(transfer.notified_download(), "told once, and only once");
    }

    #[test]
    fn a_code_is_single_use_short_lived_and_locked_after_five_misses() {
        let mut transfer = Transfer::new(Validity::default(), DownloadPolicy::default());
        assert!(!transfer.has_code(), "no code by default");
        transfer
            .set_code_recipient(Some("  Sachbearbeitung@Example.AT ".to_string()))
            .expect("address");
        assert_eq!(
            transfer.code_recipient(),
            Some("sachbearbeitung@example.at")
        );
        assert!(
            !transfer.code_usable(OffsetDateTime::now_utc()),
            "no code yet"
        );

        let now = OffsetDateTime::now_utc();
        transfer.issue_code("$argon2id$one".to_string(), now);
        assert_eq!(
            transfer.code_expires_at(),
            Some(now + Duration::seconds(CODE_TTL_SECONDS))
        );
        assert!(transfer.code_usable(now));
        assert!(!transfer.code_usable(now + Duration::seconds(CODE_TTL_SECONDS)));

        // Five wrong codes lock the transfer; the sixth correct one does not work.
        for attempt in 1..CODE_MAX_ATTEMPTS {
            assert!(!transfer.register_code_failure(), "attempt {attempt}");
        }
        assert!(transfer.register_code_failure(), "fifth miss locks");
        assert!(transfer.code_locked());
        assert!(!transfer.code_usable(now));

        // A new code clears the lock, the counter and the old spend marker.
        transfer.issue_code("$argon2id$two".to_string(), now);
        assert!(!transfer.code_locked());
        assert_eq!(transfer.code_attempts(), 0);
        assert_eq!(transfer.code_hash(), Some("$argon2id$two"));
        assert!(transfer.code_usable(now));
        transfer.mark_code_used(now);
        assert!(!transfer.code_usable(now), "a used code is spent");
        assert_eq!(transfer.code_used_at(), Some(now));

        // Rejecting an address that could smuggle a header or a second recipient.
        assert!(matches!(
            transfer.set_code_recipient(Some("a@b.at, c@d.at".to_string())),
            Err(TransferError::InvalidRecipient(_))
        ));
        assert!(matches!(
            transfer.set_code_recipient(Some("a@b.at\r\nBcc: x@y.at".to_string())),
            Err(TransferError::InvalidRecipient(_))
        ));
    }

    #[test]
    fn the_neutral_reference_drops_control_characters_and_is_capped() {
        let mut transfer = Transfer::new(Validity::default(), DownloadPolicy::default());
        transfer.set_reference(Some("Schaden-123456\r\nSubject: Diagnose".to_string()));
        assert_eq!(
            transfer.reference(),
            Some("Schaden-123456Subject: Diagnose")
        );
        transfer.set_reference(Some("x".repeat(200)));
        assert_eq!(
            transfer.reference().map(str::len),
            Some(MAX_REFERENCE_CHARS)
        );
        transfer.set_reference(Some("   ".to_string()));
        assert!(transfer.reference().is_none());
    }
}
