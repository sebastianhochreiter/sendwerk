//! Housekeeping.
//!
//! Two things go stale on a file transfer service: transfers that ran out of
//! time, and chunks belonging to them. The read path already answers 410 for an
//! expired transfer, but nothing would ever free the bytes. This task is that
//! something.
//!
//! It runs in the same process, wakes every `SENDWERK_SWEEP_SECONDS` (default
//! 300) and does one pass: mark what expired, then delete the chunks of
//! transfers that are expired or closed. Deleting is idempotent, so a pass that
//! is interrupted halfway simply finishes on the next one.

use crate::mail::{self, MailerConfig};
use sendwerk_core::TransferState;
use sendwerk_db::{Store, TransferRepository};
use sendwerk_storage::ChunkStore;
use std::sync::Arc;
use std::time::Duration;
use time::OffsetDateTime;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct SweepReport {
    pub expired: usize,
    pub removed: usize,
}

/// One pass over the table. Returns what it changed, which is what the tests
/// and the log line use.
pub async fn sweep(
    repository: &dyn TransferRepository,
    store: &dyn ChunkStore,
    now: OffsetDateTime,
) -> Result<SweepReport, String> {
    let mut report = SweepReport::default();

    let transfers = repository.list().map_err(|e| e.to_string())?;
    for mut transfer in transfers {
        let changed = transfer.expire_if_due(now);
        if changed {
            repository.update(&transfer).map_err(|e| e.to_string())?;
            report.expired += 1;
        }

        let removable = matches!(
            transfer.state(),
            TransferState::Expired | TransferState::Closed
        );
        if removable {
            store
                .delete_transfer(transfer.id())
                .await
                .map_err(|e| e.to_string())?;
            report.removed += transfer.files().len();
        }
        let _ = changed;
    }

    Ok(report)
}

/// Starts the periodic task. Returns immediately; the task lives as long as the
/// process.
/// Tells the sender one day before a transfer runs out, once per transfer.
async fn remind_expiring(
    db: &Store,
    repository: &dyn TransferRepository,
    mailer: &Option<MailerConfig>,
) {
    let Some(mailer) = mailer else {
        return;
    };
    let now = OffsetDateTime::now_utc();
    let Ok(transfers) = repository.list() else {
        return;
    };
    for transfer in transfers {
        if transfer.state() != TransferState::Available {
            continue;
        }
        let left = transfer.expires_at() - now;
        if left > time::Duration::days(1) || left <= time::Duration::ZERO {
            continue;
        }
        let Some(owner) = transfer.owner().map(str::to_string) else {
            continue;
        };
        let key = format!("reminder:{}", transfer.id());
        if !matches!(db.mark_once(&key), Ok(true)) {
            continue;
        }
        let Ok(Some(user)) = db.user_by_id(&owner) else {
            continue;
        };
        let link = mailer.link(&transfer);
        let to = user.email.clone();
        let text = format!(
            "Guten Tag\n\nIhr Transfer läuft morgen ab und wird danach gelöscht.\n\n{link}\n"
        );
        if let Err(error) =
            mail::send_notice(mailer, &to, "Ihr Transfer läuft morgen ab", &text).await
        {
            tracing::warn!(%error, "expiry reminder failed");
        }
    }
}

pub fn spawn(
    repository: Arc<dyn TransferRepository>,
    store: Arc<dyn ChunkStore>,
    interval: Duration,
    db: Arc<Store>,
    mailer: Option<MailerConfig>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        ticker.tick().await;
        loop {
            ticker.tick().await;
            let now = OffsetDateTime::now_utc();
            match sweep(repository.as_ref(), store.as_ref(), now).await {
                Ok(report) if report.expired > 0 || report.removed > 0 => {
                    tracing::info!(expired = report.expired, removed = report.removed, "sweep");
                }
                Ok(_) => {}
                Err(error) => tracing::warn!(%error, "sweep failed"),
            }
            remind_expiring(&db, repository.as_ref(), &mailer).await;
            match db.purge_expired_sessions(now.unix_timestamp()) {
                Ok(0) => {}
                Ok(count) => tracing::info!(sessions = count, "expired sessions removed"),
                Err(error) => tracing::warn!(%error, "purging sessions failed"),
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sendwerk_core::{DownloadPolicy, Transfer, Validity};
    use sendwerk_db::Store;
    use sendwerk_storage::FileSystemChunked;
    use time::Duration as TimeDuration;

    async fn setup() -> (
        Arc<Store>,
        Arc<FileSystemChunked>,
        std::path::PathBuf,
        std::path::PathBuf,
    ) {
        let base = std::env::temp_dir().join(format!("sendwerk-sweep-{}", uuid::Uuid::new_v4()));
        let database = base.with_extension("db");
        let chunks = base.with_extension("chunks");
        let repository = Arc::new(Store::open(&database).expect("db"));
        let store = Arc::new(FileSystemChunked::new(&chunks).await.expect("store"));
        (repository, store, database, chunks)
    }

    #[tokio::test]
    async fn an_expired_transfer_loses_its_chunks() {
        let (repository, store, database, chunks) = setup().await;

        let mut transfer = Transfer::new(Validity::default(), DownloadPolicy::default());
        let file = transfer.add_file("a.bin", 4, 4).expect("file");
        store
            .put_chunk(transfer.id(), file, 0, b"abcd")
            .await
            .expect("put");
        transfer
            .file_mut(file)
            .expect("file")
            .mark_chunk(0)
            .expect("chunk");
        transfer.complete().expect("complete");
        repository.insert(&transfer).expect("insert");

        let later = transfer.expires_at() + TimeDuration::hours(1);
        let report = sweep(repository.as_ref(), store.as_ref(), later)
            .await
            .expect("sweep");

        assert_eq!(report.expired, 1);
        assert_eq!(report.removed, 1);
        let loaded = repository
            .get(transfer.id())
            .expect("get")
            .expect("present");
        assert_eq!(loaded.state(), TransferState::Expired);
        assert_eq!(store.transfer_bytes(transfer.id()).await.expect("bytes"), 0);

        std::fs::remove_file(&database).ok();
        std::fs::remove_dir_all(&chunks).ok();
    }

    #[tokio::test]
    async fn a_fresh_transfer_is_left_alone() {
        let (repository, store, database, chunks) = setup().await;

        let mut transfer = Transfer::new(Validity::default(), DownloadPolicy::default());
        let file = transfer.add_file("a.bin", 4, 4).expect("file");
        store
            .put_chunk(transfer.id(), file, 0, b"abcd")
            .await
            .expect("put");
        transfer
            .file_mut(file)
            .expect("file")
            .mark_chunk(0)
            .expect("chunk");
        transfer.complete().expect("complete");
        repository.insert(&transfer).expect("insert");

        let report = sweep(repository.as_ref(), store.as_ref(), transfer.created_at())
            .await
            .expect("sweep");
        assert_eq!(report, SweepReport::default());
        assert_eq!(store.transfer_bytes(transfer.id()).await.expect("bytes"), 4);

        std::fs::remove_file(&database).ok();
        std::fs::remove_dir_all(&chunks).ok();
    }
}
