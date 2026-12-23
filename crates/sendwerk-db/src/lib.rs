//! Persistence for transfers.
//!
//! Chunks live on the volume, the transfer table lives in an embedded key value
//! store. One file, no server, no connection pool, and the writes are
//! transactional, which is what makes "a chunk arrived" and "this transfer is
//! now complete" survive a hard stop.
//!
//! `redb` is used rather than SQLite because it is pure Rust: the build needs no
//! C compiler and the resulting binary stays a single static file. The trait is
//! the seam where a Postgres implementation goes when a deployment needs more
//! than one instance.

use redb::{Database, DatabaseError, ReadableTable, ReadableTableMetadata, TableDefinition};
use sendwerk_core::{
    DownloadPolicy, FileEntry, FileId, RecipientGrant, Transfer, TransferError, TransferId,
    TransferState, Validity, Voucher, VoucherError,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::Path;
use time::OffsetDateTime;

const TRANSFERS: TableDefinition<&str, &str> = TableDefinition::new("transfers");

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("store: {0}")]
    Redb(#[from] DatabaseError),
    #[error("store: {0}")]
    Backend(String),
    #[error("stored value is not valid: {0}")]
    Invalid(String),
}

impl From<redb::TransactionError> for DbError {
    fn from(value: redb::TransactionError) -> Self {
        Self::Backend(value.to_string())
    }
}

impl From<redb::TableError> for DbError {
    fn from(value: redb::TableError) -> Self {
        Self::Backend(value.to_string())
    }
}

impl From<redb::StorageError> for DbError {
    fn from(value: redb::StorageError) -> Self {
        Self::Backend(value.to_string())
    }
}

impl From<redb::CommitError> for DbError {
    fn from(value: redb::CommitError) -> Self {
        Self::Backend(value.to_string())
    }
}

impl From<serde_json::Error> for DbError {
    fn from(value: serde_json::Error) -> Self {
        Self::Invalid(value.to_string())
    }
}

/// Why a [`TransferRepository::modify`] did not change anything.
#[derive(Debug, thiserror::Error)]
pub enum ModifyError {
    #[error("transfer not found")]
    NotFound,
    #[error("organization write access denied")]
    Forbidden,
    /// The change itself was refused, nothing was written.
    #[error(transparent)]
    Rule(TransferError),
    #[error(transparent)]
    Db(#[from] DbError),
}

pub trait TransferRepository: Send + Sync {
    fn insert(&self, transfer: &Transfer) -> Result<(), DbError>;
    /// Overwrites the whole row. Only right for a transfer nobody else can be
    /// changing at the same moment; everything that reads, changes and writes
    /// back must use [`TransferRepository::modify`], or two requests lose each
    /// other's update.
    fn update(&self, transfer: &Transfer) -> Result<(), DbError>;
    /// Reads, changes and writes one transfer inside a single write
    /// transaction. Writers are serialised, so two chunks arriving together both
    /// end up recorded and a download limit cannot be overrun by a race. When
    /// `change` returns an error nothing is written.
    fn modify(
        &self,
        id: TransferId,
        change: &mut dyn FnMut(&mut Transfer) -> Result<(), TransferError>,
    ) -> Result<Transfer, ModifyError> {
        self.modify_as(id, None, change)
    }
    /// With an actor, recheck organization write access in the same write
    /// transaction as the change. `None` is reserved for internal operations.
    fn modify_as(
        &self,
        id: TransferId,
        actor: Option<&str>,
        change: &mut dyn FnMut(&mut Transfer) -> Result<(), TransferError>,
    ) -> Result<Transfer, ModifyError>;
    /// Like [`TransferRepository::modify`], but commits a returned audit entry
    /// in the same write transaction, so the evidence survives or the change
    /// rolls back with it.
    fn modify_audited(
        &self,
        id: TransferId,
        change: &mut dyn FnMut(&mut Transfer) -> Result<Option<AuditEntry>, TransferError>,
    ) -> Result<Transfer, ModifyError> {
        self.modify_audited_as(id, None, change)
    }
    /// With an actor, recheck organization write access in the same write
    /// transaction as the change. `None` is reserved for internal operations.
    fn modify_audited_as(
        &self,
        id: TransferId,
        actor: Option<&str>,
        change: &mut dyn FnMut(&mut Transfer) -> Result<Option<AuditEntry>, TransferError>,
    ) -> Result<Transfer, ModifyError>;
    fn get(&self, id: TransferId) -> Result<Option<Transfer>, DbError>;
    fn list(&self) -> Result<Vec<Transfer>, DbError>;
    fn list_owned(&self, owner: &str) -> Result<Vec<Transfer>, DbError>;
    fn list_recipient(&self, email: &str) -> Result<Vec<Transfer>, DbError> {
        Ok(self
            .list()?
            .into_iter()
            .filter(|t| t.code_recipient() == Some(email))
            .collect())
    }
    fn delete(&self, id: TransferId) -> Result<(), DbError>;
    fn purge(&self, id: TransferId) -> Result<(), DbError> {
        self.delete(id)
    }
    fn count(&self) -> Result<u64, DbError>;
}

/// The row as it is written. Kept separate from the domain type so a change in
/// the model does not silently change the on disk format.
#[derive(Debug, Serialize, Deserialize)]
struct Row {
    id: String,
    state: String,
    validity_days: u8,
    max_downloads: u32,
    downloads: u32,
    created_at: i64,
    #[serde(default)]
    recipients: Vec<String>,
    #[serde(default)]
    owner: Option<String>,
    #[serde(default)]
    lang: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    password_hash: Option<String>,
    #[serde(default)]
    encrypted: bool,
    #[serde(default)]
    notified_download: bool,
    #[serde(default)]
    last_download_at: Option<i64>,
    #[serde(default)]
    reference: Option<String>,
    #[serde(default)]
    code_recipient: Option<String>,
    #[serde(default)]
    code_hash: Option<String>,
    #[serde(default)]
    code_expires_at: Option<i64>,
    #[serde(default)]
    code_attempts: u8,
    #[serde(default)]
    code_used_at: Option<i64>,
    #[serde(default)]
    code_locked: bool,
    #[serde(default)]
    code_sent_at: Option<i64>,
    #[serde(default)]
    grants: Vec<RecipientGrant>,
    #[serde(default)]
    profile: Option<String>,
    #[serde(default)]
    receipt: Option<String>,
    #[serde(default)]
    organization: Option<sendwerk_core::TransferOrganization>,
    #[serde(default)]
    retention: Option<sendwerk_core::Retention>,
    #[serde(default)]
    contents_deleted: bool,
    files: Vec<FileRow>,
}

#[derive(Debug, Serialize, Deserialize)]
struct FileRow {
    id: String,
    name: String,
    size: u64,
    chunk_size: u64,
    received: Vec<u64>,
    #[serde(default)]
    sha256: Option<String>,
}

impl Row {
    fn from_transfer(transfer: &Transfer) -> Self {
        Self {
            id: transfer.id().to_string(),
            state: transfer.state().as_str().to_string(),
            validity_days: transfer.validity().days(),
            max_downloads: transfer.policy().max_downloads(),
            downloads: transfer.downloads(),
            created_at: transfer.created_at().unix_timestamp(),
            recipients: transfer.recipients().to_vec(),
            owner: transfer.owner().map(str::to_string),
            lang: transfer.lang().map(str::to_string),
            description: transfer.description().map(str::to_string),
            password_hash: transfer.password_hash().map(str::to_string),
            encrypted: transfer.is_encrypted(),
            notified_download: transfer.notified_download(),
            last_download_at: transfer
                .last_download_at()
                .map(OffsetDateTime::unix_timestamp),
            reference: transfer.reference().map(str::to_string),
            code_recipient: transfer.code_recipient().map(str::to_string),
            code_hash: transfer.code_hash().map(str::to_string),
            code_expires_at: transfer
                .code_expires_at()
                .map(OffsetDateTime::unix_timestamp),
            code_attempts: transfer.code_attempts(),
            code_used_at: transfer.code_used_at().map(OffsetDateTime::unix_timestamp),
            code_locked: transfer.code_locked(),
            code_sent_at: transfer.code_sent_at().map(OffsetDateTime::unix_timestamp),
            grants: transfer.grants().to_vec(),
            profile: transfer.profile().map(str::to_string),
            receipt: transfer.receipt().map(str::to_string),
            organization: transfer.organization().cloned(),
            retention: transfer.retention(),
            contents_deleted: transfer.contents_deleted(),
            files: transfer
                .files()
                .iter()
                .map(|file| FileRow {
                    id: file.id().to_string(),
                    name: file.name().to_string(),
                    size: file.size(),
                    chunk_size: file.grid().chunk_size(),
                    received: file
                        .grid()
                        .indices()
                        .filter(|index| !file.missing().contains(index))
                        .collect(),
                    sha256: file.sha256().map(str::to_string),
                })
                .collect(),
        }
    }

    fn into_transfer(self) -> Result<Transfer, DbError> {
        let id: TransferId = self
            .id
            .parse()
            .map_err(|e: uuid::Error| DbError::Invalid(e.to_string()))?;
        let state = match self.state.as_str() {
            "uploading" => TransferState::Uploading,
            "available" => TransferState::Available,
            "expired" => TransferState::Expired,
            "closed" => TransferState::Closed,
            other => return Err(DbError::Invalid(format!("unknown state {other}"))),
        };
        let validity = Validity::from_stored(self.validity_days)
            .map_err(|e| DbError::Invalid(e.to_string()))?;

        let mut files = Vec::with_capacity(self.files.len());
        for file in self.files {
            let file_id: FileId = file
                .id
                .parse()
                .map_err(|e: uuid::Error| DbError::Invalid(e.to_string()))?;
            let received: BTreeSet<u64> = file.received.into_iter().collect();
            let mut entry =
                FileEntry::restore(file_id, file.name, file.size, file.chunk_size, received);
            entry.set_sha256(file.sha256);
            files.push(entry);
        }

        let encrypted = self.encrypted;
        let mut transfer = Transfer::restore(
            id,
            files,
            state,
            validity,
            DownloadPolicy::new(self.max_downloads),
            self.downloads,
            OffsetDateTime::from_unix_timestamp(self.created_at)
                .unwrap_or_else(|_| OffsetDateTime::now_utc()),
            self.recipients,
            self.owner,
            self.lang,
            self.description,
            self.password_hash,
            self.notified_download,
            self.last_download_at
                .and_then(|stamp| OffsetDateTime::from_unix_timestamp(stamp).ok()),
            self.reference,
            self.code_recipient,
            self.code_hash,
            self.code_expires_at
                .and_then(|stamp| OffsetDateTime::from_unix_timestamp(stamp).ok()),
            self.code_attempts,
            self.code_used_at
                .and_then(|stamp| OffsetDateTime::from_unix_timestamp(stamp).ok()),
            self.code_locked,
            self.code_sent_at
                .and_then(|stamp| OffsetDateTime::from_unix_timestamp(stamp).ok()),
        );
        transfer.set_encrypted(encrypted);
        transfer.set_grants(self.grants);
        transfer.set_profile(self.profile);
        transfer.set_receipt(self.receipt);
        transfer.set_organization(self.organization);
        transfer.set_retention(self.retention);
        if self.contents_deleted {
            transfer.mark_contents_deleted();
        }
        Ok(transfer)
    }
}

// Derived, never persisted: a downgrade can still write the same database.
// Only the two indexed fields are decoded at startup.
#[derive(Deserialize, PartialEq, Eq)]
struct Lookup {
    owner: Option<String>,
    code_recipient: Option<String>,
}

impl Lookup {
    fn keys(&self, id: &str) -> impl Iterator<Item = String> {
        [
            self.owner.as_deref().map(|s| format!("o{s}\0{id}")),
            self.code_recipient
                .as_deref()
                .map(|s| format!("r{s}\0{id}")),
        ]
        .into_iter()
        .flatten()
    }
}

pub struct Store {
    database: Database,
    index: std::sync::RwLock<BTreeSet<String>>,
    webhooks_enabled: std::sync::atomic::AtomicBool,
}

fn require_organization_write(
    write: &redb::WriteTransaction,
    actor: Option<&str>,
    transfer: &Transfer,
) -> Result<(), ModifyError> {
    if let (Some(actor), Some(scope)) = (actor, transfer.organization())
        && !organizations::read_in_write(write, &scope.organization_id)?
            .and_then(|org| org.role(actor, scope.team_id.as_deref()))
            .is_some_and(sendwerk_core::Role::write)
    {
        return Err(ModifyError::Forbidden);
    }
    Ok(())
}

fn write_audit(write: &redb::WriteTransaction, entry: &AuditEntry) -> Result<(), DbError> {
    let raw = serde_json::to_string(entry)?;
    let mut table = write.open_table(AUDIT)?;
    let transfers = write.open_table(TRANSFERS)?;
    let organization = transfers
        .get(entry.transfer_id.as_str())?
        .map(|value| serde_json::from_str::<Row>(value.value()))
        .transpose()?
        .and_then(|row| row.organization.map(|scope| scope.organization_id));
    let protected = organization.is_some();
    let mut index = write.open_table(AUDIT_BY_TRANSFER)?;
    let mut meta = write.open_table(META)?;
    let mut protected_entries = meta
        .get(AUDIT_RETAINED_COUNT)?
        .and_then(|value| value.value().parse::<u64>().ok())
        .unwrap_or(0);
    if protected {
        let organization_key = format!("@{}", organization.as_deref().unwrap_or_default());
        let security = entry.kind == "recipient.revoked";
        let mut retained = 0;
        for row in
            index.range((entry.transfer_id.as_str(), 0)..=(entry.transfer_id.as_str(), u64::MAX))?
        {
            row?;
            retained += 1;
        }
        let transfer_limit =
            MAX_RETAINED_AUDIT_PER_TRANSFER - if security { 0 } else { SECURITY_AUDIT_RESERVE };
        if retained >= transfer_limit {
            if !security {
                return Err(DbError::Backend("audit capacity reached".into()));
            }
            let stamp = index
                .range((entry.transfer_id.as_str(), 0)..=(entry.transfer_id.as_str(), u64::MAX))?
                .next()
                .transpose()?
                .map(|(key, _)| key.value().1)
                .ok_or_else(|| DbError::Backend("audit index is inconsistent".into()))?;
            table.remove(stamp)?;
            index.remove((entry.transfer_id.as_str(), stamp))?;
            index.remove((organization_key.as_str(), stamp))?;
            index.remove((RETAINED_AUDIT, stamp))?;
            protected_entries = protected_entries.saturating_sub(1);
        }
        let mut organization_entries = 0;
        for row in
            index.range((organization_key.as_str(), 0)..=(organization_key.as_str(), u64::MAX))?
        {
            row?;
            organization_entries += 1;
        }
        let organization_limit =
            MAX_RETAINED_AUDIT_PER_ORGANIZATION - if security { 0 } else { SECURITY_AUDIT_RESERVE };
        if organization_entries >= organization_limit {
            if !security {
                return Err(DbError::Backend("audit capacity reached".into()));
            }
            let stamp = index
                .range((organization_key.as_str(), 0)..=(organization_key.as_str(), u64::MAX))?
                .next()
                .transpose()?
                .map(|(key, _)| key.value().1)
                .ok_or_else(|| DbError::Backend("audit index is inconsistent".into()))?;
            let removed = table
                .remove(stamp)?
                .map(|value| serde_json::from_str::<AuditEntry>(value.value()))
                .transpose()?;
            index.remove((organization_key.as_str(), stamp))?;
            index.remove((RETAINED_AUDIT, stamp))?;
            protected_entries = protected_entries.saturating_sub(1);
            if let Some(removed) = removed {
                index.remove((removed.transfer_id.as_str(), stamp))?;
            }
        }
        if protected_entries >= MAX_AUDIT - GLOBAL_AUDIT_RESERVE {
            let own = index
                .range((organization_key.as_str(), 0)..=(organization_key.as_str(), u64::MAX))?
                .next()
                .transpose()?
                .map(|(key, _)| key.value().1);
            // Ordinary organization events never evict another organization's
            // evidence; at the global ceiling they shrink their own partition or
            // are refused. A revocation remains admissible: if its organization
            // has no row left (for example after purges), it replaces the oldest
            // retained organization row.
            let candidate = match own {
                Some(stamp) => Some(stamp),
                None if security => index
                    .range((RETAINED_AUDIT, 0)..=(RETAINED_AUDIT, u64::MAX))?
                    .next()
                    .transpose()?
                    .map(|(key, _)| key.value().1),
                None => None,
            };
            let stamp = match candidate {
                Some(stamp) => stamp,
                None if security => {
                    return Err(DbError::Backend("audit index is inconsistent".into()));
                }
                None => return Err(DbError::Backend("audit capacity reached".into())),
            };
            let removed = table
                .remove(stamp)?
                .map(|value| serde_json::from_str::<AuditEntry>(value.value()))
                .transpose()?;
            index.remove((RETAINED_AUDIT, stamp))?;
            protected_entries = protected_entries.saturating_sub(1);
            if let Some(removed) = removed {
                index.remove((removed.transfer_id.as_str(), stamp))?;
                if let Some(removed_organization) = transfers
                    .get(removed.transfer_id.as_str())?
                    .map(|value| serde_json::from_str::<Row>(value.value()))
                    .transpose()?
                    .and_then(|row| row.organization.map(|scope| scope.organization_id))
                {
                    let removed_key = format!("@{removed_organization}");
                    index.remove((removed_key.as_str(), stamp))?;
                }
            }
        }
    }
    // Keep retained organization evidence, but never let the audit table grow
    // without bound. Personal entries also have a chronological sentinel in
    // the existing transfer index, so selecting one never scans retained rows.
    while table.len()? >= MAX_AUDIT {
        let personal = index
            .range((EVICTABLE_AUDIT, 0)..=(EVICTABLE_AUDIT, u64::MAX))?
            .next()
            .transpose()?
            .map(|(key, _)| key.value().1);
        let Some(stamp) = personal else {
            return Err(DbError::Backend("audit capacity reached".into()));
        };
        let removed = table
            .remove(stamp)?
            .map(|value| serde_json::from_str::<AuditEntry>(value.value()))
            .transpose()?;
        index.remove((EVICTABLE_AUDIT, stamp))?;
        if let Some(removed) = removed {
            index.remove((removed.transfer_id.as_str(), stamp))?;
        }
    }
    let mut stamp = time::OffsetDateTime::now_utc().unix_timestamp_nanos() as u64;
    while table.get(stamp)?.is_some() {
        stamp = stamp.wrapping_add(1);
    }
    table.insert(stamp, raw.as_str())?;
    index.insert((entry.transfer_id.as_str(), stamp), ())?;
    if !protected {
        index.insert((EVICTABLE_AUDIT, stamp), ())?;
    } else if let Some(organization) = organization {
        let organization_key = format!("@{organization}");
        index.insert((organization_key.as_str(), stamp), ())?;
        index.insert((RETAINED_AUDIT, stamp), ())?;
        protected_entries = protected_entries.saturating_add(1);
    }
    let protected_entries = protected_entries.to_string();
    meta.insert(AUDIT_RETAINED_COUNT, protected_entries.as_str())?;
    Ok(())
}

impl Store {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, DbError> {
        let database = Database::create(path)?;
        let write = database.begin_write()?;
        {
            let _transfer = write.open_table(TRANSFERS)?;
            let _requests = write.open_table(REQUESTS)?;
            let _tokens = write.open_table(REQUEST_TOKENS)?;
            let _vouchers = write.open_table(VOUCHERS)?;
            let _voucher_tokens = write.open_table(VOUCHER_TOKENS)?;
        }
        write.commit()?;
        let mut index = BTreeSet::new();
        let read = database.begin_read()?;
        for entry in read.open_table(TRANSFERS)?.iter()? {
            let (id, value) = entry?;
            let lookup: Lookup = serde_json::from_str(value.value())?;
            index.extend(lookup.keys(id.value()));
        }
        let store = Self {
            database,
            index: std::sync::RwLock::new(index),
            webhooks_enabled: std::sync::atomic::AtomicBool::new(false),
        };
        store.ensure_tables()?;
        store.ensure_organization_tables()?;
        store.ensure_webhook_table()?;
        Ok(store)
    }

    // Writers already hold redb's single writer transaction. Hold the lock
    // across commit and index publication so readers see one consistent snapshot.
    fn commit_indexed(
        &self,
        write: redb::WriteTransaction,
        id: &str,
        old: Option<Lookup>,
        new: Option<Lookup>,
    ) -> Result<(), DbError> {
        if old == new {
            write.commit()?;
            return Ok(());
        }
        let mut index = self.index.write().expect("transfer index");
        write.commit()?;
        if let Some(old) = old {
            for key in old.keys(id) {
                index.remove(&key);
            }
        }
        if let Some(new) = new {
            index.extend(new.keys(id));
        }
        Ok(())
    }

    fn lookup(&self, kind: char, value: &str) -> Result<Vec<Transfer>, DbError> {
        let prefix = format!("{kind}{value}\0");
        let index = self.index.read().expect("transfer index");
        let read = self.database.begin_read()?;
        let ids: Vec<_> = index
            .range(prefix.clone()..)
            .map_while(|key| key.strip_prefix(&prefix).map(str::to_owned))
            .collect();
        drop(index);
        let table = read.open_table(TRANSFERS)?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            let Some(data) = table.get(id.as_str())? else {
                continue;
            };
            let row: Row = serde_json::from_str(data.value())?;
            let transfer = row.into_transfer()?;
            let field = match kind {
                'o' => transfer.owner(),
                _ => transfer.code_recipient(),
            };
            if field == Some(value) {
                out.push(transfer);
            }
        }
        Ok(out)
    }

    pub fn insert_created(
        &self,
        transfer: &Transfer,
        audit: &AuditEntry,
        voucher_token: Option<&str>,
    ) -> Result<(), VoucherModifyError> {
        let write = self.database.begin_write().map_err(DbError::from)?;
        if let Some(scope) = transfer.organization() {
            let org = organizations::read_in_write(&write, &scope.organization_id)?;
            if !org.as_ref().is_some_and(|org| {
                transfer
                    .owner()
                    .and_then(|owner| org.role(owner, scope.team_id.as_deref()))
                    .is_some_and(sendwerk_core::Role::write)
                    && transfer.retention() == Some(org.retention)
            }) {
                return Err(VoucherModifyError::NotFound);
            }
        }
        if let Some(token) = voucher_token {
            let id = {
                let tokens = write.open_table(VOUCHER_TOKENS).map_err(DbError::from)?;
                tokens
                    .get(token)
                    .map_err(DbError::from)?
                    .map(|v| v.value().to_owned())
                    .ok_or(VoucherModifyError::NotFound)?
            };
            let mut table = write.open_table(VOUCHERS).map_err(DbError::from)?;
            let raw = table
                .get(id.as_str())
                .map_err(DbError::from)?
                .map(|v| v.value().to_owned())
                .ok_or(VoucherModifyError::NotFound)?;
            let mut voucher: Voucher = serde_json::from_str(&raw).map_err(DbError::from)?;
            if transfer.owner() != Some(voucher.issuer.as_str()) {
                return Err(VoucherModifyError::NotFound);
            }
            let transfer_id = transfer.id().to_string();
            voucher.register_use(OffsetDateTime::now_utc().unix_timestamp(), &transfer_id)?;
            table
                .insert(
                    id.as_str(),
                    serde_json::to_string(&voucher)
                        .map_err(DbError::from)?
                        .as_str(),
                )
                .map_err(DbError::from)?;
        }
        let row = Row::from_transfer(transfer);
        let key = row.id.clone();
        {
            let mut table = write.open_table(TRANSFERS).map_err(DbError::from)?;
            table
                .insert(
                    key.as_str(),
                    serde_json::to_string(&row).map_err(DbError::from)?.as_str(),
                )
                .map_err(DbError::from)?;
        }
        write_audit(&write, audit)?;
        self.enqueue_transfer_event(&write, transfer, audit)?;
        self.commit_indexed(
            write,
            &key,
            None,
            Some(Lookup {
                owner: row.owner,
                code_recipient: row.code_recipient,
            }),
        )?;
        Ok(())
    }

    fn write(&self, transfer: &Transfer) -> Result<(), DbError> {
        let row = Row::from_transfer(transfer);
        let json = serde_json::to_string(&row)?;
        let key = row.id.clone();

        let write = self.database.begin_write()?;
        let old = {
            let mut table = write.open_table(TRANSFERS)?;
            table
                .insert(key.as_str(), json.as_str())?
                .map(|data| serde_json::from_str(data.value()))
                .transpose()?
        };
        let new = Lookup {
            owner: row.owner,
            code_recipient: row.code_recipient,
        };
        self.commit_indexed(write, &key, old, Some(new))
    }
}

impl TransferRepository for Store {
    fn insert(&self, transfer: &Transfer) -> Result<(), DbError> {
        self.write(transfer)
    }

    fn update(&self, transfer: &Transfer) -> Result<(), DbError> {
        self.write(transfer)
    }

    fn modify_as(
        &self,
        id: TransferId,
        actor: Option<&str>,
        change: &mut dyn FnMut(&mut Transfer) -> Result<(), TransferError>,
    ) -> Result<Transfer, ModifyError> {
        let key = id.to_string();
        let write = self.database.begin_write().map_err(DbError::from)?;
        let (changed, old, new) = {
            let mut table = write.open_table(TRANSFERS).map_err(DbError::from)?;
            let current = table
                .get(key.as_str())
                .map_err(DbError::from)?
                .map(|value| value.value().to_string())
                .ok_or(ModifyError::NotFound)?;
            let row: Row = serde_json::from_str(&current).map_err(DbError::from)?;
            let old = Lookup {
                owner: row.owner.clone(),
                code_recipient: row.code_recipient.clone(),
            };
            let mut transfer = row.into_transfer()?;
            require_organization_write(&write, actor, &transfer)?;
            change(&mut transfer).map_err(ModifyError::Rule)?;
            let json =
                serde_json::to_string(&Row::from_transfer(&transfer)).map_err(DbError::from)?;
            table
                .insert(key.as_str(), json.as_str())
                .map_err(DbError::from)?;
            let new = Lookup {
                owner: transfer.owner().map(str::to_owned),
                code_recipient: transfer.code_recipient().map(str::to_owned),
            };
            (transfer, old, new)
        };
        self.commit_indexed(write, &key, Some(old), Some(new))?;
        Ok(changed)
    }

    fn modify_audited_as(
        &self,
        id: TransferId,
        actor: Option<&str>,
        change: &mut dyn FnMut(&mut Transfer) -> Result<Option<AuditEntry>, TransferError>,
    ) -> Result<Transfer, ModifyError> {
        let key = id.to_string();
        let write = self.database.begin_write().map_err(DbError::from)?;
        let (changed, old, new, audit) = {
            let mut table = write.open_table(TRANSFERS).map_err(DbError::from)?;
            let current = table
                .get(key.as_str())
                .map_err(DbError::from)?
                .map(|value| value.value().to_string())
                .ok_or(ModifyError::NotFound)?;
            let row: Row = serde_json::from_str(&current).map_err(DbError::from)?;
            let old = Lookup {
                owner: row.owner.clone(),
                code_recipient: row.code_recipient.clone(),
            };
            let mut transfer = row.into_transfer()?;
            require_organization_write(&write, actor, &transfer)?;
            let audit = change(&mut transfer).map_err(ModifyError::Rule)?;
            let json =
                serde_json::to_string(&Row::from_transfer(&transfer)).map_err(DbError::from)?;
            table
                .insert(key.as_str(), json.as_str())
                .map_err(DbError::from)?;
            let new = Lookup {
                owner: transfer.owner().map(str::to_owned),
                code_recipient: transfer.code_recipient().map(str::to_owned),
            };
            (transfer, old, new, audit)
        };
        if let Some(entry) = audit {
            write_audit(&write, &entry)?;
            self.enqueue_transfer_event(&write, &changed, &entry)?;
        }
        self.commit_indexed(write, &key, Some(old), Some(new))?;
        Ok(changed)
    }

    fn get(&self, id: TransferId) -> Result<Option<Transfer>, DbError> {
        let read = self.database.begin_read()?;
        let table = read.open_table(TRANSFERS)?;
        let key = id.to_string();
        let Some(value) = table.get(key.as_str())? else {
            return Ok(None);
        };
        let row: Row = serde_json::from_str(value.value())?;
        Ok(Some(row.into_transfer()?))
    }

    fn list(&self) -> Result<Vec<Transfer>, DbError> {
        let read = self.database.begin_read()?;
        let table = read.open_table(TRANSFERS)?;
        let mut out = Vec::new();
        for entry in table.iter()? {
            let (_, value) = entry?;
            let row: Row = serde_json::from_str(value.value())?;
            out.push(row.into_transfer()?);
        }
        Ok(out)
    }

    fn list_owned(&self, owner: &str) -> Result<Vec<Transfer>, DbError> {
        self.lookup('o', owner)
    }

    fn list_recipient(&self, email: &str) -> Result<Vec<Transfer>, DbError> {
        self.lookup('r', email)
    }

    fn delete(&self, id: TransferId) -> Result<(), DbError> {
        let write = self.database.begin_write()?;
        let key = id.to_string();
        let old = {
            let mut table = write.open_table(TRANSFERS)?;
            table
                .remove(key.as_str())?
                .map(|data| serde_json::from_str(data.value()))
                .transpose()?
        };
        self.commit_indexed(write, &key, old, None)
    }

    fn purge(&self, id: TransferId) -> Result<(), DbError> {
        let write = self.database.begin_write()?;
        let key = id.to_string();
        let old: Option<Row> = {
            let mut table = write.open_table(TRANSFERS)?;
            table
                .remove(key.as_str())?
                .map(|data| serde_json::from_str(data.value()))
                .transpose()?
        };
        let organization_key = old
            .as_ref()
            .and_then(|row| row.organization.as_ref())
            .map(|scope| format!("@{}", scope.organization_id));
        let old_lookup = old.as_ref().map(|row| Lookup {
            owner: row.owner.clone(),
            code_recipient: row.code_recipient.clone(),
        });
        {
            let mut index = write.open_table(AUDIT_BY_TRANSFER)?;
            let mut audits = write.open_table(AUDIT)?;
            let mut keys = Vec::new();
            for entry in index.range((key.as_str(), 0)..=(key.as_str(), u64::MAX))? {
                let (k, _) = entry?;
                keys.push(k.value().1);
            }
            let removed_audits = keys.len() as u64;
            for n in keys {
                index.remove((key.as_str(), n))?;
                index.remove((EVICTABLE_AUDIT, n))?;
                if let Some(organization_key) = &organization_key {
                    index.remove((organization_key.as_str(), n))?;
                }
                index.remove((RETAINED_AUDIT, n))?;
                audits.remove(n)?;
            }
            if organization_key.is_some() {
                let mut meta = write.open_table(META)?;
                let retained = meta
                    .get(AUDIT_RETAINED_COUNT)?
                    .and_then(|value| value.value().parse::<u64>().ok())
                    .unwrap_or(0)
                    .saturating_sub(removed_audits)
                    .to_string();
                meta.insert(AUDIT_RETAINED_COUNT, retained.as_str())?;
            }
        }
        self.commit_indexed(write, &key, old_lookup, None)
    }

    fn count(&self) -> Result<u64, DbError> {
        let read = self.database.begin_read()?;
        let table = read.open_table(TRANSFERS)?;
        Ok(table.len()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn organization_audit_survives_the_global_personal_history_cap() {
        let path = std::env::temp_dir().join(format!(
            "sendwerk-retained-audit-{}.db",
            uuid::Uuid::new_v4()
        ));
        let store = Store::open(&path).unwrap();
        let mut transfer = Transfer::new(Validity::default(), DownloadPolicy::default());
        transfer.set_organization(Some(sendwerk_core::TransferOrganization {
            organization_id: "org".into(),
            team_id: None,
        }));
        store.insert(&transfer).unwrap();
        let transfer_id = transfer.id().to_string();
        let retained = AuditEntry {
            at: 1,
            transfer_id: transfer_id.clone(),
            kind: "transfer.created".into(),
            actor: "member".into(),
            file_id: None,
            file_name: None,
            detail: None,
        };
        store.record_audit(&retained).unwrap();
        for index in 0..(MAX_AUDIT + 10) {
            store
                .record_audit(&AuditEntry {
                    at: index as i64,
                    transfer_id: format!("personal-{index}"),
                    kind: "personal".into(),
                    actor: "fixture".into(),
                    file_id: None,
                    file_name: None,
                    detail: None,
                })
                .unwrap();
        }
        let kept = store.audit_for(&transfer_id).unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].kind, retained.kind);
        let general_limit = MAX_RETAINED_AUDIT_PER_TRANSFER - SECURITY_AUDIT_RESERVE;
        for index in 1..general_limit {
            let mut retained = retained.clone();
            retained.at = index as i64;
            retained.kind = format!("retained-{index}");
            store.record_audit(&retained).unwrap();
        }
        assert!(store.record_audit(&retained).is_err());
        for index in general_limit..MAX_RETAINED_AUDIT_PER_TRANSFER {
            let mut security = retained.clone();
            security.at = index as i64;
            security.kind = "recipient.revoked".into();
            store.record_audit(&security).unwrap();
        }
        let mut security = retained.clone();
        security.kind = "recipient.revoked".into();
        store.record_audit(&security).unwrap();
        assert_eq!(
            store.audit_for(&transfer_id).unwrap().len(),
            MAX_RETAINED_AUDIT_PER_TRANSFER
        );
        let mut second = Transfer::new(Validity::default(), DownloadPolicy::default());
        second.set_organization(Some(sendwerk_core::TransferOrganization {
            organization_id: "org".into(),
            team_id: None,
        }));
        store.insert(&second).unwrap();
        for index in 0..MAX_RETAINED_AUDIT_PER_TRANSFER {
            let mut security = retained.clone();
            security.at = index as i64;
            security.transfer_id = second.id().to_string();
            security.kind = "recipient.revoked".into();
            store.record_audit(&security).unwrap();
        }
        for index in 0..(MAX_AUDIT + 10) {
            let mut personal = retained.clone();
            personal.at = index as i64;
            personal.transfer_id = format!("new-personal-{index}");
            personal.kind = "personal".into();
            store.record_audit(&personal).unwrap();
        }
        assert!(store.recent_audit(100).unwrap().len() <= MAX_AUDIT as usize);
        store.purge(transfer.id()).unwrap();
        assert!(store.audit_for(&transfer_id).unwrap().is_empty());
        drop(store);
        std::fs::remove_file(path).ok();
    }

    fn sample() -> Transfer {
        let mut transfer = Transfer::new(Validity::default(), DownloadPolicy::new(3));
        let file = transfer.add_file("report.pdf", 10, 4).expect("file");
        transfer
            .file_mut(file)
            .expect("file")
            .mark_chunk(0)
            .expect("chunk");
        transfer
    }

    fn path() -> std::path::PathBuf {
        std::env::temp_dir().join(format!("sendwerk-db-{}", uuid::Uuid::new_v4()))
    }

    #[test]
    fn revocation_is_admitted_after_its_organization_audit_was_evicted() {
        let path = std::env::temp_dir().join(format!(
            "sendwerk-empty-org-audit-{}.db",
            uuid::Uuid::new_v4()
        ));
        let store = Store::open(&path).unwrap();
        let event = |transfer_id: &str, kind: &str| AuditEntry {
            at: 1,
            transfer_id: transfer_id.to_string(),
            kind: kind.into(),
            actor: "member".into(),
            file_id: None,
            file_name: None,
            detail: None,
        };
        // Organization a has two transfers; purging the first removes its only
        // audit row while the second transfer (and its organization) stays.
        let mut a_old = Transfer::new(Validity::default(), DownloadPolicy::default());
        a_old.set_organization(Some(sendwerk_core::TransferOrganization {
            organization_id: "a".into(),
            team_id: None,
        }));
        store.insert(&a_old).unwrap();
        let id_old = a_old.id().to_string();
        store
            .record_audit(&event(&id_old, "transfer.created"))
            .unwrap();
        let mut a = Transfer::new(Validity::default(), DownloadPolicy::default());
        a.set_organization(Some(sendwerk_core::TransferOrganization {
            organization_id: "a".into(),
            team_id: None,
        }));
        store.insert(&a).unwrap();
        let id_a = a.id().to_string();
        store.purge(a_old.id()).unwrap();
        assert!(store.audit_for(&id_a).unwrap().is_empty());
        // Organization b fills the retained audit ceiling using two transfers.
        let mut b_transfers = Vec::new();
        for _ in 0..2 {
            let mut b = Transfer::new(Validity::default(), DownloadPolicy::default());
            b.set_organization(Some(sendwerk_core::TransferOrganization {
                organization_id: "b".into(),
                team_id: None,
            }));
            store.insert(&b).unwrap();
            b_transfers.push(b.id().to_string());
        }
        for index in 0..MAX_RETAINED_AUDIT_PER_ORGANIZATION {
            store
                .record_audit(&event(
                    &b_transfers[index % b_transfers.len()],
                    "recipient.revoked",
                ))
                .unwrap();
        }
        // Organization a has no partition left; the revocation is still admitted
        // by replacing the oldest retained organization row.
        store
            .record_audit(&event(&id_a, "recipient.revoked"))
            .unwrap();
        assert!(
            store
                .audit_for(&id_a)
                .unwrap()
                .iter()
                .any(|entry| entry.kind == "recipient.revoked")
        );
        drop(store);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn audit_index_rebuilds_legacy_rows_and_filters_by_transfer() {
        let path = path();
        let store = Store::open(&path).expect("open");
        let entry = |id: &str| AuditEntry {
            at: 1,
            transfer_id: id.into(),
            kind: "test".into(),
            actor: "actor".into(),
            file_id: None,
            file_name: None,
            detail: None,
        };
        let write = store.database.begin_write().expect("write");
        {
            let mut table = write.open_table(AUDIT).expect("audit");
            let raw = serde_json::to_string(&entry("old")).expect("json");
            table.insert(1, raw.as_str()).expect("legacy row");
        }
        write.commit().expect("commit");
        drop(store);
        let store = Store::open(&path).expect("reopen");
        store.record_audit(&entry("other")).expect("audit");
        store.record_audit(&entry("old")).expect("audit");
        assert_eq!(store.audit_for("old").expect("old").len(), 2);
        assert_eq!(store.audit_for("other").expect("other").len(), 1);
        assert!(store.audit_for("absent").expect("absent").is_empty());
        drop(store);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn stale_api_key_touch_cannot_restore_revoked_credentials() {
        let path = path();
        let store = Store::open(&path).expect("open");
        let mut key = ApiKey {
            id: "key".into(),
            owner: "owner".into(),
            email: "owner@example.org".into(),
            name: "test".into(),
            key_hash: "hash".into(),
            scopes: vec!["transfer:read".into()],
            created_at: 1,
            expires_at: None,
            revoked_at: None,
            last_used_at: None,
        };
        store.insert_api_key(&key).expect("key");
        assert!(store.revoke_api_key("owner", "key", 2).expect("revoke"));
        store.touch_api_key(&mut key);
        let persisted = store.api_key_by_hash("hash").expect("read").expect("key");
        assert_eq!(persisted.revoked_at, Some(2));
        drop(store);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn saml_provisioning_never_replaces_an_existing_or_disabled_account() {
        let path = path();
        let store = Store::open(&path).expect("open");
        let local = User::new("local@example.org", "local", Some("hash".into()));
        store.upsert_user(&local).expect("local");
        assert!(
            store
                .saml_user(&local.email, "idp", "subject", false)
                .is_err()
        );
        let mut federated = store
            .saml_user("saml@example.org", "idp", "subject", false)
            .expect("new identity");
        assert_eq!(
            store
                .saml_user(&federated.email, "idp", "subject", false)
                .expect("same")
                .id,
            federated.id
        );
        assert!(
            store
                .saml_user(&federated.email, "idp", "other", false)
                .is_err()
        );
        federated.disabled = true;
        store.upsert_user(&federated).expect("disable");
        assert!(
            store
                .saml_user(&federated.email, "idp", "subject", false)
                .is_err()
        );
        drop(store);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn owned_lists_exclude_other_accounts_and_unowned_transfers() {
        let path = path();
        let store = Store::open(&path).expect("open");
        let mut mine = sample();
        mine.set_owner("alice");
        let mut other = sample();
        other.set_owner("bob");
        store.insert(&mine).expect("mine");
        store.insert(&other).expect("other");
        store.insert(&sample()).expect("unowned");

        let owned = store.list_owned("alice").expect("owned");
        assert_eq!(owned.len(), 1);
        assert_eq!(owned[0].id(), mine.id());
        assert_eq!(store.list().expect("all").len(), 3);
        drop(store);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn indexes_follow_changes_and_reopen() {
        let path = path();
        let store = Store::open(&path).expect("open");
        let mut mine = sample();
        mine.set_owner("alice");
        let email = "test@example.org";
        store.insert(&mine).expect("insert");
        store
            .modify(mine.id(), &mut |t| {
                t.set_owner("bob");
                t.set_code_recipient(Some(email.into()))
            })
            .expect("modify");
        assert!(store.list_owned("alice").expect("old").is_empty());
        assert_eq!(store.list_recipient(email).expect("mail").len(), 1);
        drop(store);
        let store = Store::open(&path).expect("reopen");
        assert_eq!(store.list_owned("bob").expect("new").len(), 1);
        assert_eq!(store.list_recipient(email).expect("mail").len(), 1);
        store.update(&mine).expect("replace");
        assert!(store.list_recipient(email).expect("old mail").is_empty());
        store.delete(mine.id()).expect("delete");
        assert!(store.index.read().expect("index").is_empty());
        drop(store);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn a_transfer_survives_a_round_trip() {
        let path = path();
        let store = Store::open(&path).expect("open");
        let transfer = sample();
        store.insert(&transfer).expect("insert");

        let loaded = store.get(transfer.id()).expect("get").expect("present");
        assert_eq!(loaded.id(), transfer.id());
        assert_eq!(loaded.state(), TransferState::Uploading);
        assert_eq!(loaded.validity().days(), 7);
        assert_eq!(loaded.policy().max_downloads(), 3);
        assert_eq!(loaded.files().len(), 1);
        assert_eq!(loaded.files()[0].name(), "report.pdf");
        assert_eq!(loaded.files()[0].missing(), vec![1, 2]);

        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn state_changes_are_persisted() {
        let path = path();
        let store = Store::open(&path).expect("open");
        let mut transfer = sample();
        let file = transfer.files()[0].id();
        store.insert(&transfer).expect("insert");

        transfer
            .file_mut(file)
            .expect("file")
            .mark_chunk(1)
            .expect("1");
        transfer
            .file_mut(file)
            .expect("file")
            .mark_chunk(2)
            .expect("2");
        transfer.complete().expect("complete");
        store.update(&transfer).expect("update");

        let loaded = store.get(transfer.id()).expect("get").expect("present");
        assert_eq!(loaded.state(), TransferState::Available);
        assert!(loaded.files()[0].is_complete());

        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn an_unknown_transfer_is_none() {
        let path = path();
        let store = Store::open(&path).expect("open");
        assert!(store.get(TransferId::new()).expect("get").is_none());
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn the_count_follows_the_rows() {
        let path = path();
        let store = Store::open(&path).expect("open");
        assert_eq!(store.count().expect("count"), 0);
        store.insert(&sample()).expect("insert");
        store.insert(&sample()).expect("insert");
        assert_eq!(store.count().expect("count"), 2);
        std::fs::remove_file(&path).ok();
    }

    /// A session row is only removed when its token shows up again; without the
    /// purge, sessions of people who never return stay in the file forever.
    #[test]
    fn expired_sessions_are_purged_and_fresh_ones_survive() {
        let path = path();
        let store = Store::open(&path).expect("open");
        store
            .create_session("old", "user-1", 1_000)
            .expect("create");
        store
            .create_session("new", "user-2", 9_000)
            .expect("create");

        let removed = store.purge_expired_sessions(5_000).expect("purge");

        assert_eq!(removed, 1);
        assert!(
            store.session_user("old").expect("read").is_none(),
            "expired session still there"
        );
        assert!(
            store.session_user("new").expect("read").is_some(),
            "a valid session was removed"
        );
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn data_survives_reopening_the_file() {
        let path = path();
        let transfer = sample();
        {
            let store = Store::open(&path).expect("open");
            store.insert(&transfer).expect("insert");
        }
        {
            let store = Store::open(&path).expect("reopen");
            let loaded = store.get(transfer.id()).expect("get").expect("present");
            assert_eq!(loaded.files()[0].name(), "report.pdf");
            assert_eq!(store.count().expect("count"), 1);
        }
        std::fs::remove_file(&path).ok();
    }

    /// Two chunks that arrive together must both be recorded. With a separate
    /// read and write, the second writer put back the row it had read before the
    /// first one finished, and a chunk went missing.
    #[test]
    fn concurrent_modifications_do_not_lose_each_other() {
        let path = path();
        let store = std::sync::Arc::new(Store::open(&path).expect("open"));
        let mut transfer = Transfer::new(Validity::default(), DownloadPolicy::default());
        let file = transfer.add_file("big.bin", 64, 1).expect("file");
        store.insert(&transfer).expect("insert");
        let id = transfer.id();

        let workers: Vec<_> = (0..8_u64)
            .map(|worker| {
                let store = std::sync::Arc::clone(&store);
                std::thread::spawn(move || {
                    for step in 0..8_u64 {
                        let index = worker * 8 + step;
                        store
                            .modify(id, &mut |t| {
                                t.file_mut(file).expect("file").mark_chunk(index)
                            })
                            .expect("modify");
                    }
                })
            })
            .collect();
        for worker in workers {
            worker.join().expect("worker");
        }

        let loaded = store.get(id).expect("get").expect("present");
        assert!(
            loaded.files()[0].missing().is_empty(),
            "every chunk is kept"
        );
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn the_encrypted_flag_survives_a_restart() {
        let path = path();
        let store = Store::open(&path).expect("open");
        let mut transfer = Transfer::new(Validity::default(), DownloadPolicy::new(0));
        transfer.set_encrypted(true);
        let id = transfer.id();
        store.insert(&transfer).expect("insert");
        drop(store);
        let store = Store::open(&path).expect("reopen");
        assert!(store.get(id).expect("get").expect("row").is_encrypted());
        std::fs::remove_file(&path).ok();
    }

    /// A transfer that was extended counts more than 20 days from its creation.
    /// It must still load, or the extension would make it unreadable.
    #[test]
    fn an_extended_transfer_loads_again() {
        let path = path();
        let store = Store::open(&path).expect("open");
        let mut transfer = Transfer::new(Validity::new(15).expect("v"), DownloadPolicy::new(0));
        let file = transfer.add_file("a.bin", 1, 1).expect("file");
        transfer.receive_chunk(file, 0).expect("chunk");
        transfer.complete().expect("complete");
        let now = transfer.expires_at() - time::Duration::days(1);
        transfer.extend(20, now).expect("extend");
        assert!(transfer.validity().days() > 20);
        let id = transfer.id();
        store.insert(&transfer).expect("insert");
        drop(store);

        let store = Store::open(&path).expect("reopen");
        let again = store.get(id).expect("get").expect("row");
        assert_eq!(again.validity().days(), transfer.validity().days());
        std::fs::remove_file(&path).ok();
    }

    /// A download limit is checked and counted in one step.
    #[test]
    fn a_limit_of_one_survives_a_race() {
        let path = path();
        let store = std::sync::Arc::new(Store::open(&path).expect("open"));
        let mut transfer = Transfer::new(Validity::default(), DownloadPolicy::new(1));
        let file = transfer.add_file("a.bin", 1, 1).expect("file");
        transfer
            .file_mut(file)
            .expect("file")
            .mark_chunk(0)
            .expect("chunk");
        transfer.complete().expect("complete");
        store.insert(&transfer).expect("insert");
        let id = transfer.id();

        let workers: Vec<_> = (0..8)
            .map(|_| {
                let store = std::sync::Arc::clone(&store);
                std::thread::spawn(move || {
                    store
                        .modify(id, &mut |t| t.register_download(OffsetDateTime::now_utc()))
                        .is_ok()
                })
            })
            .collect();
        let granted = workers
            .into_iter()
            .map(|worker| worker.join().expect("worker"))
            .filter(|ok| *ok)
            .count();
        assert_eq!(granted, 1, "exactly one download passes");
        assert_eq!(store.get(id).expect("get").expect("row").downloads(), 1);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn a_refused_change_writes_nothing_and_an_unknown_id_is_not_found() {
        let path = path();
        let store = Store::open(&path).expect("open");
        let transfer = sample();
        store.insert(&transfer).expect("insert");

        let refused = store.modify(transfer.id(), &mut |t| {
            t.set_description(Some("changed".into()));
            Err(TransferError::NotAvailable)
        });
        assert!(matches!(
            refused,
            Err(ModifyError::Rule(TransferError::NotAvailable))
        ));
        let loaded = store.get(transfer.id()).expect("get").expect("row");
        assert!(loaded.description().is_none(), "the refused change is gone");

        let missing = store.modify(TransferId::new(), &mut |_| Ok(()));
        assert!(matches!(missing, Err(ModifyError::NotFound)));
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn a_user_is_found_by_id_also_after_a_restart() {
        let path = path();
        let user = User::new("a@example.org", "A", None);
        {
            let store = Store::open(&path).expect("open");
            store.upsert_user(&user).expect("upsert");
            let found = store.user_by_id(&user.id).expect("lookup").expect("user");
            assert_eq!(found.email, "a@example.org");
            assert!(store.user_by_id("nobody").expect("lookup").is_none());
        }
        let store = Store::open(&path).expect("reopen");
        assert!(store.user_by_id(&user.id).expect("lookup").is_some());
        std::fs::remove_file(&path).ok();
    }
}

// --- users and sessions -----------------------------------------------------

const USERS: TableDefinition<&str, &str> = TableDefinition::new("users");
const SESSIONS: TableDefinition<&str, &str> = TableDefinition::new("sessions");
const EVENTS: TableDefinition<u64, &str> = TableDefinition::new("events");
/// Id to email, because the users table is keyed by email and a lookup by id
/// used to read every user on every authenticated request.
const USER_IDS: TableDefinition<&str, &str> = TableDefinition::new("user_ids");
/// The audit trail is for the admin page, not an archive: it keeps the newest.
const MAX_EVENTS: u64 = 10_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct User {
    pub id: String,
    pub email: String,
    pub name: String,
    /// None for accounts that only ever sign in through an identity provider.
    pub password_hash: Option<String>,
    pub created_at: i64,
    #[serde(default)]
    pub disabled: bool,
    #[serde(default)]
    pub admin: bool,
    #[serde(default)]
    pub quota_bytes: Option<u64>,
    #[serde(default)]
    pub issuer: Option<String>,
    #[serde(default)]
    pub subject: Option<String>,
}

impl User {
    pub fn new(email: &str, name: &str, password_hash: Option<String>) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            email: email.to_lowercase(),
            name: name.to_string(),
            password_hash,
            created_at: time::OffsetDateTime::now_utc().unix_timestamp(),
            disabled: false,
            admin: false,
            quota_bytes: None,
            issuer: None,
            subject: None,
        }
    }
}

impl Store {
    /// Creates every table once, when the file is opened. It used to run before
    /// each call, which made every read (a session lookup on every request) a
    /// durable write transaction.
    fn ensure_tables(&self) -> Result<(), DbError> {
        let write = self.database.begin_write()?;
        {
            let users = write.open_table(USERS)?;
            let mut ids = write.open_table(USER_IDS)?;
            // Rebuilt on every start: cheap, and it repairs a file written by a
            // version that had no index.
            let mut pairs = Vec::new();
            for entry in users.iter()? {
                let (email, value) = entry.map_err(|e| DbError::Backend(e.to_string()))?;
                if let Ok(user) = serde_json::from_str::<User>(value.value()) {
                    pairs.push((user.id, email.value().to_string()));
                }
            }
            for (id, email) in pairs {
                ids.insert(id.as_str(), email.as_str())?;
            }
        }
        {
            let _ = write.open_table(USERS)?;
            let _ = write.open_table(SESSIONS)?;
            let _ = write.open_table(EVENTS)?;
            let _ = write.open_table(MARKS)?;
            // Without this the table only exists once someone has subscribed, and
            // the first click on a stale confirm or unsubscribe link reports a read
            // error instead of "unknown link".
            let _ = write.open_table(NEWS)?;
            let _ = write.open_table(VOUCHERS)?;
            let _ = write.open_table(VOUCHER_TOKENS)?;
            let table = write.open_table(AUDIT)?;
            let mut index = write.open_table(AUDIT_BY_TRANSFER)?;
            let mut meta = write.open_table(META)?;
            let rebuild = meta.get("audit_index_v3")?.is_none()
                || meta.get(AUDIT_RETAINED_COUNT)?.is_none()
                || index.len()? < table.len()?;
            if rebuild {
                let transfers = write.open_table(TRANSFERS)?;
                index.retain(|_, _| false)?;
                let mut retained_count = 0u64;
                for row in table.iter()? {
                    let (stamp, value) = row?;
                    let entry: AuditEntry = serde_json::from_str(value.value())?;
                    index.insert((entry.transfer_id.as_str(), stamp.value()), ())?;
                    let organization = transfers
                        .get(entry.transfer_id.as_str())?
                        .map(|value| serde_json::from_str::<Row>(value.value()))
                        .transpose()?
                        .and_then(|row| row.organization.map(|scope| scope.organization_id));
                    if let Some(organization) = organization {
                        let organization_key = format!("@{organization}");
                        index.insert((organization_key.as_str(), stamp.value()), ())?;
                        index.insert((RETAINED_AUDIT, stamp.value()), ())?;
                        retained_count = retained_count.saturating_add(1);
                    } else {
                        index.insert((EVICTABLE_AUDIT, stamp.value()), ())?;
                    }
                }
                meta.insert("audit_index_v3", "1")?;
                let retained_count = retained_count.to_string();
                meta.insert(AUDIT_RETAINED_COUNT, retained_count.as_str())?;
            }
            let _ = write.open_table(API_KEYS)?;
        }
        write.commit()?;
        Ok(())
    }

    pub fn upsert_user(&self, user: &User) -> Result<(), DbError> {
        let json = serde_json::to_string(user)?;
        let write = self.database.begin_write()?;
        {
            let mut table = write.open_table(USERS)?;
            if let Some(value) = table.get(user.email.as_str())? {
                let current: User = serde_json::from_str(value.value())?;
                if current.id != user.id {
                    return Err(DbError::Backend("email already registered".into()));
                }
            }
            table.insert(user.email.as_str(), json.as_str())?;
            let mut ids = write.open_table(USER_IDS)?;
            ids.insert(user.id.as_str(), user.email.as_str())?;
        }
        write.commit()?;
        Ok(())
    }

    /// Resolve and provision a federated identity in one durable transaction.
    pub fn saml_user(
        &self,
        email: &str,
        issuer: &str,
        subject: &str,
        admin: bool,
    ) -> Result<User, DbError> {
        let write = self.database.begin_write()?;
        let user;
        {
            let mut table = write.open_table(USERS)?;
            let existing = table
                .get(email)?
                .map(|value| serde_json::from_str::<User>(value.value()))
                .transpose()?;
            let mut found = match existing {
                Some(user)
                    if !user.disabled
                        && user.issuer.as_deref() == Some(issuer)
                        && user.subject.as_deref() == Some(subject) =>
                {
                    user
                }
                Some(_) => return Err(DbError::Backend("identity not linked or disabled".into())),
                None => User::new(email, email, None),
            };
            found.issuer = Some(issuer.to_string());
            found.subject = Some(subject.to_string());
            found.admin = admin;
            let raw = serde_json::to_string(&found)?;
            table.insert(found.email.as_str(), raw.as_str())?;
            let mut ids = write.open_table(USER_IDS)?;
            ids.insert(found.id.as_str(), found.email.as_str())?;
            user = found;
        }
        write.commit()?;
        Ok(user)
    }

    pub fn list_users(&self) -> Result<Vec<User>, DbError> {
        let read = self.database.begin_read()?;
        let table = read.open_table(USERS)?;
        let mut users: Vec<User> = Vec::new();
        for entry in table.iter()? {
            let (_, value) = entry.map_err(|e| DbError::Backend(e.to_string()))?;
            users.push(serde_json::from_str(value.value())?);
        }
        users.sort_by_key(|user| std::cmp::Reverse(user.created_at));
        Ok(users)
    }

    pub fn record_event(&self, kind: &str, actor: &str, subject: &str) -> Result<(), DbError> {
        let stamp = time::OffsetDateTime::now_utc().unix_timestamp_nanos() as u64;
        let json = serde_json::json!({
            "at": time::OffsetDateTime::now_utc().unix_timestamp(),
            "kind": kind,
            "actor": actor,
            "subject": subject,
        })
        .to_string();
        let write = self.database.begin_write()?;
        {
            let mut table = write.open_table(EVENTS)?;
            table.insert(stamp, json.as_str())?;
            while table.len()? > MAX_EVENTS {
                table.pop_first()?;
            }
        }
        write.commit()?;
        Ok(())
    }

    pub fn recent_events(&self, limit: usize) -> Result<Vec<serde_json::Value>, DbError> {
        let read = self.database.begin_read()?;
        let table = read.open_table(EVENTS)?;
        let mut out: Vec<serde_json::Value> = Vec::new();
        for entry in table.iter()?.rev().take(limit) {
            let (_, value) = entry.map_err(|e| DbError::Backend(e.to_string()))?;
            out.push(serde_json::from_str(value.value())?);
        }
        Ok(out)
    }

    pub fn user_by_email(&self, email: &str) -> Result<Option<User>, DbError> {
        let read = self.database.begin_read()?;
        let table = read.open_table(USERS)?;
        let key = email.to_lowercase();
        let Some(value) = table.get(key.as_str())? else {
            return Ok(None);
        };
        Ok(Some(serde_json::from_str(value.value())?))
    }

    pub fn create_session(
        &self,
        token: &str,
        user_id: &str,
        expires_at: i64,
    ) -> Result<(), DbError> {
        let json = serde_json::json!({ "user_id": user_id, "expires_at": expires_at }).to_string();
        let write = self.database.begin_write()?;
        {
            let mut table = write.open_table(SESSIONS)?;
            table.insert(token, json.as_str())?;
        }
        write.commit()?;
        Ok(())
    }

    /// Sessions of people who never come back are never seen again, so nothing
    /// would ever delete them. One pass over the table keeps it small.
    pub fn purge_expired_sessions(&self, now: i64) -> Result<usize, DbError> {
        let write = self.database.begin_write()?;
        let mut removed = 0;
        {
            let mut table = write.open_table(SESSIONS)?;
            let expired: Vec<String> = table
                .iter()?
                .filter_map(|entry| {
                    let (key, value) = entry.ok()?;
                    let row: serde_json::Value = serde_json::from_str(value.value()).ok()?;
                    let expires = row.get("expires_at").and_then(|v| v.as_i64()).unwrap_or(0);
                    (expires < now).then(|| key.value().to_string())
                })
                .collect();
            for key in expired {
                table.remove(key.as_str())?;
                removed += 1;
            }
        }
        write.commit()?;
        Ok(removed)
    }

    /// Ends every session of one user. Used when the way into an account
    /// changes under it, so whoever held the old way is out at once.
    pub fn delete_sessions_for(&self, user_id: &str) -> Result<usize, DbError> {
        let write = self.database.begin_write()?;
        let mut removed = 0;
        {
            let mut table = write.open_table(SESSIONS)?;
            let own: Vec<String> = table
                .iter()?
                .filter_map(|entry| {
                    let (key, value) = entry.ok()?;
                    let row: serde_json::Value = serde_json::from_str(value.value()).ok()?;
                    (row.get("user_id").and_then(|v| v.as_str()) == Some(user_id))
                        .then(|| key.value().to_string())
                })
                .collect();
            for key in own {
                table.remove(key.as_str())?;
                removed += 1;
            }
        }
        write.commit()?;
        Ok(removed)
    }

    pub fn session_user(&self, token: &str) -> Result<Option<(String, i64)>, DbError> {
        let read = self.database.begin_read()?;
        let table = read.open_table(SESSIONS)?;
        let Some(value) = table.get(token)? else {
            return Ok(None);
        };
        let row: serde_json::Value = serde_json::from_str(value.value())?;
        let user_id = row
            .get("user_id")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        let expires_at = row.get("expires_at").and_then(|v| v.as_i64()).unwrap_or(0);
        Ok(Some((user_id, expires_at)))
    }

    pub fn delete_session(&self, token: &str) -> Result<(), DbError> {
        let write = self.database.begin_write()?;
        {
            let mut table = write.open_table(SESSIONS)?;
            table.remove(token)?;
        }
        write.commit()?;
        Ok(())
    }

    pub fn user_by_id(&self, id: &str) -> Result<Option<User>, DbError> {
        let read = self.database.begin_read()?;
        let ids = read.open_table(USER_IDS)?;
        let Some(email) = ids.get(id)?.map(|value| value.value().to_string()) else {
            return Ok(None);
        };
        let users = read.open_table(USERS)?;
        let Some(value) = users.get(email.as_str())? else {
            return Ok(None);
        };
        Ok(Some(serde_json::from_str(value.value())?))
    }
}

impl Store {
    /// Marks a key as seen. Returns true the first time, false afterwards.
    /// Used for things that must happen once, like an expiry reminder.
    pub fn mark_once(&self, key: &str) -> Result<bool, DbError> {
        let write = self.database.begin_write()?;
        let first = {
            let mut table = write.open_table(MARKS)?;
            let exists = table.get(key)?.is_some();
            if !exists {
                table.insert(key, "1")?;
            }
            !exists
        };
        write.commit()?;
        Ok(first)
    }
}

const MARKS: TableDefinition<&str, &str> = TableDefinition::new("marks");
const NEWS: TableDefinition<&str, &str> = TableDefinition::new("news");

/// One newsletter address and where its consent stands.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Subscriber {
    pub email: String,
    pub token: String,
    /// "pending", "confirmed" or "out".
    pub state: String,
    /// The wording the address agreed to, kept as proof of consent.
    #[serde(default)]
    pub consent: String,
    pub at: i64,
}

impl Store {
    /// Stores a pending address and returns the token to put in the mail. An
    /// address that already confirmed keeps its token: a third party who types
    /// the address into the form must not be able to break the unsubscribe link
    /// of the person who owns it.
    pub fn news_pending(
        &self,
        email: &str,
        token: &str,
        consent: &str,
        at: i64,
    ) -> Result<String, DbError> {
        let used = token.to_string();
        let write = self.database.begin_write()?;
        {
            let mut table = write.open_table(NEWS)?;
            let existing = table
                .get(email)?
                .map(|value| serde_json::from_str::<Subscriber>(value.value()))
                .transpose()?;
            if let Some(entry) = existing.as_ref().filter(|entry| entry.state == "confirmed") {
                // Nothing to change for an address that is in already.
                return Ok(entry.token.clone());
            }
            let record = Subscriber {
                email: email.to_string(),
                token: used.clone(),
                state: "pending".to_string(),
                consent: consent.to_string(),
                at,
            };
            table.insert(email, serde_json::to_string(&record)?.as_str())?;
        }
        write.commit()?;
        Ok(used)
    }

    /// Returns the address that belongs to a confirmation link.
    pub fn news_by_token(&self, token: &str) -> Result<Option<Subscriber>, DbError> {
        let read = self.database.begin_read()?;
        let table = read.open_table(NEWS)?;
        for entry in table.iter()? {
            let (_, value) = entry.map_err(|e| DbError::Backend(e.to_string()))?;
            let record: Subscriber = serde_json::from_str(value.value())?;
            if record.token == token {
                return Ok(Some(record));
            }
        }
        Ok(None)
    }

    /// Moves an address to "confirmed" or "out".
    pub fn news_set_state(&self, email: &str, state: &str) -> Result<(), DbError> {
        let write = self.database.begin_write()?;
        {
            let mut table = write.open_table(NEWS)?;
            let existing = table
                .get(email)?
                .map(|value| serde_json::from_str::<Subscriber>(value.value()))
                .transpose()?;
            if let Some(mut record) = existing {
                record.state = state.to_string();
                table.insert(email, serde_json::to_string(&record)?.as_str())?;
            }
        }
        write.commit()?;
        Ok(())
    }

    /// How many addresses confirmed, for the admin page.
    pub fn news_confirmed_count(&self) -> Result<usize, DbError> {
        let read = self.database.begin_read()?;
        let table = read.open_table(NEWS)?;
        let mut count = 0;
        for entry in table.iter()? {
            let (_, value) = entry.map_err(|e| DbError::Backend(e.to_string()))?;
            let record: Subscriber = serde_json::from_str(value.value())?;
            if record.state == "confirmed" {
                count += 1;
            }
        }
        Ok(count)
    }
}

const REQUESTS: TableDefinition<&str, &str> = TableDefinition::new("requests");
const REQUEST_TOKENS: TableDefinition<&str, &str> = TableDefinition::new("request_tokens");

/// Requests for files, stored beside the transfers they produce.
pub trait RequestRepository: Send + Sync {
    fn insert_request(&self, request: &sendwerk_core::FileRequest) -> Result<(), DbError>;
    fn update_request(&self, request: &sendwerk_core::FileRequest) -> Result<(), DbError>;
    fn get_request(&self, id: &str) -> Result<Option<sendwerk_core::FileRequest>, DbError>;
    fn request_by_token(&self, token: &str) -> Result<Option<sendwerk_core::FileRequest>, DbError>;
    fn requests_owned(&self, owner: &str) -> Result<Vec<sendwerk_core::FileRequest>, DbError>;
    fn requests_all(&self) -> Result<Vec<sendwerk_core::FileRequest>, DbError>;
    fn delete_request(&self, id: &str) -> Result<(), DbError>;
}

impl RequestRepository for Store {
    fn insert_request(&self, request: &sendwerk_core::FileRequest) -> Result<(), DbError> {
        let body = serde_json::to_string(request)?;
        let write = self.database.begin_write()?;
        {
            let mut table = write.open_table(REQUESTS)?;
            table.insert(request.id.as_str(), body.as_str())?;
            let mut tokens = write.open_table(REQUEST_TOKENS)?;
            tokens.insert(request.token.as_str(), request.id.as_str())?;
        }
        write.commit()?;
        Ok(())
    }

    fn update_request(&self, request: &sendwerk_core::FileRequest) -> Result<(), DbError> {
        let body = serde_json::to_string(request)?;
        let write = self.database.begin_write()?;
        {
            let mut table = write.open_table(REQUESTS)?;
            table.insert(request.id.as_str(), body.as_str())?;
            let mut tokens = write.open_table(REQUEST_TOKENS)?;
            tokens.insert(request.token.as_str(), request.id.as_str())?;
        }
        write.commit()?;
        Ok(())
    }

    fn get_request(&self, id: &str) -> Result<Option<sendwerk_core::FileRequest>, DbError> {
        let read = self.database.begin_read()?;
        let table = read.open_table(REQUESTS)?;
        match table.get(id)? {
            Some(value) => Ok(Some(serde_json::from_str(value.value())?)),
            None => Ok(None),
        }
    }

    fn request_by_token(&self, token: &str) -> Result<Option<sendwerk_core::FileRequest>, DbError> {
        let id = {
            let read = self.database.begin_read()?;
            let table = read.open_table(REQUEST_TOKENS)?;
            let found: Option<String> = table.get(token)?.map(|value| value.value().to_string());
            found
        };
        match id {
            Some(id) => RequestRepository::get_request(self, &id),
            None => Ok(None),
        }
    }

    fn requests_owned(&self, owner: &str) -> Result<Vec<sendwerk_core::FileRequest>, DbError> {
        let mut out: Vec<sendwerk_core::FileRequest> = Vec::new();
        for request in self.requests_all()? {
            if request.owner == owner {
                out.push(request);
            }
        }
        out.sort_by_key(|request| std::cmp::Reverse(request.created_at));
        Ok(out)
    }

    fn requests_all(&self) -> Result<Vec<sendwerk_core::FileRequest>, DbError> {
        let read = self.database.begin_read()?;
        let table = read.open_table(REQUESTS)?;
        let mut out: Vec<sendwerk_core::FileRequest> = Vec::new();
        for entry in table.iter()? {
            let (_, value) = entry?;
            out.push(serde_json::from_str(value.value())?);
        }
        Ok(out)
    }

    fn delete_request(&self, id: &str) -> Result<(), DbError> {
        let token = {
            let read = self.database.begin_read()?;
            let table = read.open_table(REQUESTS)?;
            let found: Option<sendwerk_core::FileRequest> = table
                .get(id)?
                .map(|value| serde_json::from_str(value.value()))
                .transpose()?;
            found.map(|request| request.token)
        };
        let write = self.database.begin_write()?;
        {
            let mut table = write.open_table(REQUESTS)?;
            table.remove(id)?;
            if let Some(token) = token {
                let mut tokens = write.open_table(REQUEST_TOKENS)?;
                tokens.remove(token.as_str())?;
            }
        }
        write.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod request_tests {
    use super::*;
    use sendwerk_core::{FileRequest, RequestRules};

    fn a_request(id: &str, token: &str) -> FileRequest {
        FileRequest::new(
            id.to_string(),
            token.to_string(),
            "owner".into(),
            "owner@example.org".into(),
            "Vertrag".into(),
            "bitte unterschrieben".into(),
            7,
            RequestRules::default(),
        )
        .expect("request")
    }

    #[test]
    fn a_request_survives_a_restart_and_is_found_by_its_token() {
        let path =
            std::env::temp_dir().join(format!("sendwerk-requests-{}.db", std::process::id()));
        std::fs::remove_file(&path).ok();
        {
            let store = Store::open(&path).expect("open");
            store
                .insert_request(&a_request("r1", "tok1"))
                .expect("insert");
            store
                .insert_request(&a_request("r2", "tok2"))
                .expect("insert");
        }
        let store = Store::open(&path).expect("reopen");

        let found = store
            .request_by_token("tok2")
            .expect("lookup")
            .expect("present");
        assert_eq!(found.id, "r2");
        assert_eq!(found.title, "Vertrag");
        assert_eq!(store.requests_owned("owner").expect("owned").len(), 2);
        assert!(store.request_by_token("nope").expect("lookup").is_none());

        store.delete_request("r2").expect("delete");
        assert!(store.request_by_token("tok2").expect("lookup").is_none());
        assert_eq!(store.requests_all().expect("all").len(), 1);

        std::fs::remove_file(&path).ok();
    }
}

// --- guest vouchers ---------------------------------------------------------

const VOUCHERS: TableDefinition<&str, &str> = TableDefinition::new("vouchers");
const VOUCHER_TOKENS: TableDefinition<&str, &str> = TableDefinition::new("voucher_tokens");

/// Why changing a voucher failed. `NotFound` means the token does not exist or
/// was already removed; `Rule` comes from the voucher itself.
#[derive(Debug, thiserror::Error)]
pub enum VoucherModifyError {
    #[error("voucher not found")]
    NotFound,
    #[error(transparent)]
    Rule(#[from] VoucherError),
    #[error(transparent)]
    Db(#[from] DbError),
}

pub trait VoucherRepository: Send + Sync {
    fn insert_voucher(&self, voucher: &Voucher) -> Result<(), DbError>;
    fn update_voucher(&self, voucher: &Voucher) -> Result<(), DbError>;
    fn get_voucher(&self, id: &str) -> Result<Option<Voucher>, DbError>;
    fn voucher_by_token(&self, token: &str) -> Result<Option<Voucher>, DbError>;
    fn vouchers_owned(&self, issuer: &str) -> Result<Vec<Voucher>, DbError>;
    /// Reads, changes and writes one voucher in a single write transaction, so
    /// two guests cannot spend the last use at the same time.
    fn modify_voucher(
        &self,
        token: &str,
        change: &mut dyn FnMut(&mut Voucher) -> Result<(), VoucherError>,
    ) -> Result<Voucher, VoucherModifyError>;
}

impl VoucherRepository for Store {
    fn insert_voucher(&self, voucher: &Voucher) -> Result<(), DbError> {
        let body = serde_json::to_string(voucher)?;
        let write = self.database.begin_write()?;
        {
            let mut table = write.open_table(VOUCHERS)?;
            table.insert(voucher.id.as_str(), body.as_str())?;
            let mut tokens = write.open_table(VOUCHER_TOKENS)?;
            tokens.insert(voucher.token.as_str(), voucher.id.as_str())?;
        }
        write.commit()?;
        Ok(())
    }

    fn update_voucher(&self, voucher: &Voucher) -> Result<(), DbError> {
        self.insert_voucher(voucher)
    }

    fn get_voucher(&self, id: &str) -> Result<Option<Voucher>, DbError> {
        let read = self.database.begin_read()?;
        let table = read.open_table(VOUCHERS)?;
        match table.get(id)? {
            Some(value) => Ok(Some(serde_json::from_str(value.value())?)),
            None => Ok(None),
        }
    }

    fn voucher_by_token(&self, token: &str) -> Result<Option<Voucher>, DbError> {
        let id = {
            let read = self.database.begin_read()?;
            let table = read.open_table(VOUCHER_TOKENS)?;
            let found: Option<String> = table.get(token)?.map(|value| value.value().to_string());
            found
        };
        match id {
            Some(id) => self.get_voucher(&id),
            None => Ok(None),
        }
    }

    fn vouchers_owned(&self, issuer: &str) -> Result<Vec<Voucher>, DbError> {
        let read = self.database.begin_read()?;
        let table = read.open_table(VOUCHERS)?;
        let mut out: Vec<Voucher> = Vec::new();
        for entry in table.iter()? {
            let (_, value) = entry?;
            let voucher: Voucher = serde_json::from_str(value.value())?;
            if voucher.issuer == issuer {
                out.push(voucher);
            }
        }
        out.sort_by_key(|voucher| std::cmp::Reverse(voucher.created_at));
        Ok(out)
    }

    fn modify_voucher(
        &self,
        token: &str,
        change: &mut dyn FnMut(&mut Voucher) -> Result<(), VoucherError>,
    ) -> Result<Voucher, VoucherModifyError> {
        let write = self.database.begin_write().map_err(DbError::from)?;
        let changed: Result<Voucher, VoucherModifyError> = (|| {
            let id = {
                let tokens = write.open_table(VOUCHER_TOKENS).map_err(DbError::from)?;
                let value = tokens.get(token).map_err(DbError::from)?;
                match value {
                    Some(value) => value.value().to_string(),
                    None => return Err(VoucherModifyError::NotFound),
                }
            };
            let mut table = write.open_table(VOUCHERS).map_err(DbError::from)?;
            let current = {
                let current = table.get(id.as_str()).map_err(DbError::from)?;
                match current {
                    Some(value) => value.value().to_string(),
                    None => return Err(VoucherModifyError::NotFound),
                }
            };
            let mut voucher: Voucher = serde_json::from_str(&current).map_err(DbError::from)?;
            change(&mut voucher)?;
            let body = serde_json::to_string(&voucher).map_err(DbError::from)?;
            table
                .insert(id.as_str(), body.as_str())
                .map_err(DbError::from)?;
            Ok(voucher)
        })();
        let voucher = changed?;
        write.commit().map_err(DbError::from)?;
        Ok(voucher)
    }
}

#[cfg(test)]
mod voucher_tests {
    use super::*;

    fn voucher() -> Voucher {
        Voucher::new(
            "v1".into(),
            "tok-v1".into(),
            "issuer-1".into(),
            "owner@example.org".into(),
            "Steuer",
            7,
            2,
        )
        .expect("voucher")
    }

    #[test]
    fn a_voucher_survives_a_restart_and_counts_uses_atomically() {
        let path = std::env::temp_dir().join(format!(
            "sendwerk-vouchers-{}-{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        {
            let store = Store::open(&path).expect("open");
            store.insert_voucher(&voucher()).expect("insert");
            let found = store
                .voucher_by_token("tok-v1")
                .expect("lookup")
                .expect("present");
            assert_eq!(found.issuer, "issuer-1");
            assert_eq!(store.vouchers_owned("issuer-1").expect("owned").len(), 1);
            assert!(store.vouchers_owned("other").expect("owned").is_empty());
        }
        let store = Store::open(&path).expect("reopen");
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let changed = store
            .modify_voucher("tok-v1", &mut |v| v.register_use(now, "transfer-1"))
            .expect("use");
        assert_eq!(changed.uses, 1);
        assert_eq!(changed.transfers, vec!["transfer-1"]);
        let _ = store
            .modify_voucher("tok-v1", &mut |v| v.register_use(now, "transfer-2"))
            .expect("second use");
        assert!(matches!(
            store.modify_voucher("tok-v1", &mut |v| v.register_use(now, "transfer-3")),
            Err(VoucherModifyError::Rule(VoucherError::Exhausted))
        ));
        let revoked = store
            .modify_voucher("tok-v1", &mut |v| {
                v.revoke();
                Ok(())
            })
            .expect("revoke");
        assert!(revoked.closed);
        assert!(matches!(
            store.modify_voucher("nope", &mut |_| Ok(())),
            Err(VoucherModifyError::NotFound)
        ));
        std::fs::remove_file(&path).ok();
    }
}

// --- per-transfer audit trail -------------------------------------------------

const AUDIT: TableDefinition<u64, &str> = TableDefinition::new("audit");
const AUDIT_BY_TRANSFER: TableDefinition<(&str, u64), ()> =
    TableDefinition::new("audit_by_transfer");
const EVICTABLE_AUDIT: &str = "";
const RETAINED_AUDIT: &str = "\0";
const AUDIT_RETAINED_COUNT: &str = "audit_retained_count_v1";
/// The detailed per-transfer trail. Kept far longer than the admin event log
/// because a handover proof may be asked for months later.
#[cfg(not(test))]
const MAX_AUDIT: u64 = 200_000;
#[cfg(test)]
const MAX_AUDIT: u64 = 32;
#[cfg(not(test))]
const MAX_RETAINED_AUDIT_PER_TRANSFER: usize = 10_000;
#[cfg(test)]
const MAX_RETAINED_AUDIT_PER_TRANSFER: usize = 16;
#[cfg(not(test))]
const SECURITY_AUDIT_RESERVE: usize = 32;
#[cfg(test)]
const SECURITY_AUDIT_RESERVE: usize = 4;
#[cfg(not(test))]
const MAX_RETAINED_AUDIT_PER_ORGANIZATION: usize = 20_000;
#[cfg(test)]
const MAX_RETAINED_AUDIT_PER_ORGANIZATION: usize = 24;
#[cfg(not(test))]
const GLOBAL_AUDIT_RESERVE: u64 = 20_000;
#[cfg(test)]
const GLOBAL_AUDIT_RESERVE: u64 = 8;

/// One line of the per-transfer audit trail: who did what, to which file, at
/// which second. Storing it as JSON keeps the schema open for new fields.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEntry {
    pub at: i64,
    pub transfer_id: String,
    pub kind: String,
    pub actor: String,
    #[serde(default)]
    pub file_id: Option<String>,
    #[serde(default)]
    pub file_name: Option<String>,
    #[serde(default)]
    pub detail: Option<serde_json::Value>,
}

impl Store {
    /// Appends one audit line. A nanosecond stamp is usually unique; when two
    /// writes land in the same nanosecond the key is advanced instead of
    /// silently replacing the earlier line.
    pub fn record_audit(&self, entry: &AuditEntry) -> Result<(), DbError> {
        let write = self.database.begin_write()?;
        write_audit(&write, entry)?;
        write.commit()?;
        Ok(())
    }

    /// All audit lines of one transfer, oldest first.
    pub fn audit_for(&self, transfer_id: &str) -> Result<Vec<AuditEntry>, DbError> {
        let read = self.database.begin_read()?;
        let table = read.open_table(AUDIT)?;
        let mut out: Vec<AuditEntry> = Vec::new();
        let index = read.open_table(AUDIT_BY_TRANSFER)?;
        for entry in index.range((transfer_id, 0)..=(transfer_id, u64::MAX))? {
            let (key, _) = entry.map_err(|e| DbError::Backend(e.to_string()))?;
            if let Some(value) = table.get(key.value().1)? {
                out.push(serde_json::from_str(value.value())?);
            }
        }
        out.sort_by_key(|entry| entry.at);
        Ok(out)
    }

    /// Newest audit lines across all transfers, for the admin export.
    pub fn recent_audit(&self, limit: usize) -> Result<Vec<AuditEntry>, DbError> {
        let read = self.database.begin_read()?;
        let table = read.open_table(AUDIT)?;
        let mut out: Vec<AuditEntry> = Vec::new();
        for entry in table.iter()?.rev().take(limit) {
            let (_, value) = entry.map_err(|e| DbError::Backend(e.to_string()))?;
            out.push(serde_json::from_str(value.value())?);
        }
        Ok(out)
    }
}

// --- long lived API keys ------------------------------------------------------

const API_KEYS: TableDefinition<&str, &str> = TableDefinition::new("api_keys");

/// A long lived credential for automated handovers. Only the SHA-256 of the
/// key is stored under its own hash; the key itself is shown once at creation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiKey {
    pub id: String,
    pub owner: String,
    pub email: String,
    pub name: String,
    pub key_hash: String,
    pub scopes: Vec<String>,
    pub created_at: i64,
    #[serde(default)]
    pub expires_at: Option<i64>,
    #[serde(default)]
    pub revoked_at: Option<i64>,
    #[serde(default)]
    pub last_used_at: Option<i64>,
}

impl ApiKey {
    pub fn active_at(&self, now: i64) -> bool {
        self.revoked_at.is_none() && self.expires_at.is_none_or(|end| end > now)
    }
}

impl Store {
    fn open_api_keys(&self) -> Result<(), DbError> {
        let write = self.database.begin_write()?;
        {
            let _ = write.open_table(API_KEYS)?;
        }
        write.commit()?;
        Ok(())
    }

    pub fn insert_api_key(&self, key: &ApiKey) -> Result<(), DbError> {
        let _ = self.open_api_keys();
        let raw = serde_json::to_string(key)?;
        let write = self.database.begin_write()?;
        {
            let mut table = write.open_table(API_KEYS)?;
            table.insert(key.key_hash.as_str(), raw.as_str())?;
        }
        write.commit()?;
        Ok(())
    }

    pub fn api_key_by_hash(&self, hash: &str) -> Result<Option<ApiKey>, DbError> {
        let read = self.database.begin_read()?;
        let table = match read.open_table(API_KEYS) {
            Ok(table) => table,
            Err(_) => return Ok(None),
        };
        let Some(value) = table.get(hash)? else {
            return Ok(None);
        };
        Ok(Some(serde_json::from_str(value.value())?))
    }

    pub fn api_keys_owned(&self, owner: &str) -> Result<Vec<ApiKey>, DbError> {
        let read = self.database.begin_read()?;
        let table = match read.open_table(API_KEYS) {
            Ok(table) => table,
            Err(_) => return Ok(Vec::new()),
        };
        let mut out: Vec<ApiKey> = Vec::new();
        for entry in table.iter()? {
            let (_, value) = entry.map_err(|e| DbError::Backend(e.to_string()))?;
            let key: ApiKey = serde_json::from_str(value.value())?;
            if key.owner == owner {
                out.push(key);
            }
        }
        out.sort_by_key(|key| std::cmp::Reverse(key.created_at));
        Ok(out)
    }

    pub fn revoke_api_key(&self, owner: &str, id: &str, now: i64) -> Result<bool, DbError> {
        let read = self.database.begin_read()?;
        let table = match read.open_table(API_KEYS) {
            Ok(table) => table,
            Err(_) => return Ok(false),
        };
        let mut found: Option<ApiKey> = None;
        for entry in table.iter()? {
            let (_, value) = entry.map_err(|e| DbError::Backend(e.to_string()))?;
            let key: ApiKey = serde_json::from_str(value.value())?;
            if key.id == id && key.owner == owner {
                found = Some(key);
                break;
            }
        }
        drop(table);
        drop(read);
        let Some(mut key) = found else {
            return Ok(false);
        };
        key.revoked_at = Some(now);
        let raw = serde_json::to_string(&key)?;
        let write = self.database.begin_write()?;
        {
            let mut table = write.open_table(API_KEYS)?;
            table.insert(key.key_hash.as_str(), raw.as_str())?;
        }
        write.commit()?;
        Ok(true)
    }

    pub fn touch_api_key(&self, key: &mut ApiKey) {
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        if key.last_used_at.is_some_and(|last| now - last < 300) {
            return;
        }
        let Ok(write) = self.database.begin_write() else {
            return;
        };
        {
            let Ok(mut table) = write.open_table(API_KEYS) else {
                return;
            };
            let current = {
                let Ok(Some(value)) = table.get(key.key_hash.as_str()) else {
                    return;
                };
                serde_json::from_str::<ApiKey>(value.value())
            };
            let Ok(mut current) = current else {
                return;
            };
            if !current.active_at(now) {
                return;
            }
            current.last_used_at = Some(now);
            let Ok(raw) = serde_json::to_string(&current) else {
                return;
            };
            if table.insert(key.key_hash.as_str(), raw.as_str()).is_err() {
                return;
            }
            *key = current;
        }
        let _ = write.commit();
    }
}

// --- small key value settings (receipt signing key) ------------------------

const META: TableDefinition<&str, &str> = TableDefinition::new("meta");

impl Store {
    pub fn meta_get(&self, key: &str) -> Result<Option<String>, DbError> {
        let read = self.database.begin_read()?;
        let table = match read.open_table(META) {
            Ok(table) => table,
            Err(_) => return Ok(None),
        };
        Ok(table.get(key)?.map(|value| value.value().to_string()))
    }

    pub fn meta_set(&self, key: &str, value: &str) -> Result<(), DbError> {
        let write = self.database.begin_write()?;
        {
            let mut table = write.open_table(META)?;
            table.insert(key, value)?;
        }
        write.commit()?;
        Ok(())
    }
}

mod organizations;
pub use organizations::OrganizationError;
mod webhooks;
pub use webhooks::WebhookDelivery;
