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
use sendwerk_db::{RequestRepository, Store, TransferRepository};
use sendwerk_storage::ChunkStore;
use std::sync::Arc;
use std::time::Duration;
use time::OffsetDateTime;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct SweepReport {
    pub expired: usize,
    pub removed: usize,
    drafts: usize,
    purged: usize,
    reminders: Vec<sendwerk_core::TransferId>,
}

/// One pass over the table. Returns what it changed, which is what the tests
/// and the log line use.
#[cfg(test)]
async fn sweep(
    repository: &dyn TransferRepository,
    store: &dyn ChunkStore,
    now: OffsetDateTime,
    policy: SweepPolicy,
) -> Result<SweepReport, String> {
    sweep_with_locks(repository, store, now, policy, None).await
}

async fn sweep_with_locks(
    repository: &dyn TransferRepository,
    store: &dyn ChunkStore,
    now: OffsetDateTime,
    policy: SweepPolicy,
    state: Option<&crate::AppState>,
) -> Result<SweepReport, String> {
    let mut report = SweepReport::default();
    for mut transfer in repository.list().map_err(|e| e.to_string())? {
        let id = transfer.id();
        // A chunk upload holds the read side through storage and its database
        // commit. Housekeeping takes the write side, so it cannot mark quota as
        // released while an admitted chunk is still being written.
        let _upload_guard = match state {
            Some(state) => Some(state.upload_lock(id).write_owned().await),
            None => None,
        };
        let draft_hours = transfer
            .retention()
            .map_or(policy.draft_hours, |p| i64::from(p.draft_hours));
        let retention_days = transfer
            .retention()
            .map_or(policy.retention_days, |p| i64::from(p.metadata_days));
        let draft = draft_hours > 0
            && transfer.state() == TransferState::Uploading
            && now - transfer.created_at() >= time::Duration::hours(draft_hours);
        if transfer.expire_if_due(now) || draft {
            // Recheck under the write lock: completion or extension may have
            // won the race since the snapshot. Only clean up a committed state.
            let changed = repository.modify(id, &mut |t| {
                if !t.expire_if_due(now) && draft && t.state() == TransferState::Uploading {
                    t.close();
                }
                Ok(())
            });
            match changed {
                Ok(updated) => transfer = updated,
                Err(error) => {
                    tracing::warn!(%error, %id, "could not update transfer during sweep");
                    continue;
                }
            }
            match transfer.state() {
                TransferState::Expired => report.expired += 1,
                TransferState::Closed => report.drafts += 1,
                _ => continue,
            }
        }
        let due = reminders_due(&transfer, now);
        if due.sender || due.recipients {
            report.reminders.push(id);
        }
        if !matches!(
            transfer.state(),
            TransferState::Expired | TransferState::Closed
        ) {
            continue;
        }
        if let Err(error) = store.delete_transfer(id).await {
            tracing::warn!(%error, %id, "could not remove the chunks");
            continue;
        }
        report.removed += transfer.files().len();
        if transfer.organization().is_some()
            && !transfer.contents_deleted()
            && let Err(error) = repository.modify(id, &mut |t| {
                t.mark_contents_deleted();
                Ok(())
            })
        {
            tracing::warn!(%error, %id, "could not mark removed chunks");
            continue;
        }
        if retention_days > 0 && now - transfer.expires_at() >= time::Duration::days(retention_days)
        {
            match if transfer.organization().is_some() {
                repository.purge(id)
            } else {
                repository.delete(id)
            } {
                Ok(()) => report.purged += 1,
                Err(error) => tracing::warn!(%error, %id, "could not purge a row"),
            }
        }
    }
    Ok(report)
}

/// Who has to be reminded about a transfer right now.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Reminders {
    /// The sender, one day before the end.
    pub sender: bool,
    /// The recipients who have not picked anything up, two days before the end.
    pub recipients: bool,
}

/// Pure, so the rules can be tested without a mail server. Only an available
/// transfer that has not run out yet is a candidate. Recipients are reminded
/// only while nothing has been downloaded: a reminder to someone who already
/// has the files is noise.
pub(crate) fn reminders_due(transfer: &sendwerk_core::Transfer, now: OffsetDateTime) -> Reminders {
    let none = Reminders {
        sender: false,
        recipients: false,
    };
    if transfer.state() != TransferState::Available {
        return none;
    }
    let left = transfer.expires_at() - now;
    if left <= time::Duration::ZERO {
        return none;
    }
    Reminders {
        sender: left <= time::Duration::days(1) && transfer.owner().is_some(),
        recipients: left <= time::Duration::days(2)
            && transfer.downloads() == 0
            && !transfer.recipients().is_empty()
            && !transfer.has_code(),
    }
}

/// Tells the sender one day before a transfer runs out and the recipients who
/// have not picked it up two days before, once each.
async fn remind_expiring(
    db: &Store,
    repository: &dyn TransferRepository,
    mailer: &Option<MailerConfig>,
    ids: Vec<sendwerk_core::TransferId>,
) {
    let Some(mailer) = mailer else {
        return;
    };
    let now = OffsetDateTime::now_utc();
    for id in ids {
        let Ok(Some(transfer)) = repository.get(id) else {
            continue;
        };
        let due = reminders_due(&transfer, now);
        let lang = mail::Lang::parse(transfer.lang().unwrap_or("de"));
        let link = mailer.link(&transfer);

        if due.recipients
            && matches!(
                db.mark_once(&format!("reminder-recipients:{}", transfer.id())),
                Ok(true)
            )
        {
            let days = ((transfer.expires_at() - now).whole_hours() + 23) / 24;
            let (subject, text) = mail::expiry_notice_recipient(&link, days.max(1), lang);
            for address in transfer.recipients() {
                if let Err(error) = mail::send_notice(mailer, address, &subject, &text).await {
                    tracing::warn!(%error, "recipient reminder failed");
                }
            }
        }

        if !due.sender {
            continue;
        }
        let Some(owner) = transfer.owner().map(str::to_string) else {
            continue;
        };
        if !matches!(
            db.mark_once(&format!("reminder:{}", transfer.id())),
            Ok(true)
        ) {
            continue;
        }
        let Ok(Some(user)) = db.user_by_id(&owner) else {
            continue;
        };
        let (subject, text) = mail::expiry_notice_sender(&transfer, &link, lang);
        if let Err(error) = mail::send_notice(mailer, &user.email, &subject, &text).await {
            tracing::warn!(%error, "expiry reminder failed");
        }
    }
}

/// Schliesst abgelaufene Anfragen und erinnert einmal vor dem Ablauf.
///
/// Eine Anfrage ist ein Versprechen mit Datum. Läuft sie ab, sagt der Dienst das
/// beiden Seiten: dem Besitzer, dass nichts mehr kommt, und den Eingeladenen
/// vorher, dass die Zeit knapp wird.
pub async fn sweep_requests(db: &Store, mailer: &Option<MailerConfig>, base_url: &str) -> usize {
    let Ok(requests) = db.requests_all() else {
        return 0;
    };
    let now = OffsetDateTime::now_utc();
    let stamp = now.unix_timestamp();
    let mut changed = 0;

    for mut request in requests {
        if request.closed {
            continue;
        }

        // Noch offen: nur die Erinnerung vor dem Ablauf, genau einmal.
        if stamp < request.expires_at {
            if request.reminded || request.rules.remind_days_before == 0 {
                continue;
            }
            let window = i64::from(request.rules.remind_days_before) * 86_400;
            if stamp < request.expires_at - window {
                continue;
            }
            if let Some(mailer) = mailer {
                let link = request.link(base_url);
                let en = request.lang == "en";
                let subject = if en {
                    format!("Reminder: {}", request.title)
                } else {
                    format!("Erinnerung: {}", request.title)
                };
                let text = if en {
                    format!(
                        "Hello\n\njust a reminder: \"{}\" is still open, but not for long.\n\n{}\n\n{link}\n",
                        request.title, request.message
                    )
                } else {
                    format!(
                        "Guten Tag\n\nkurze Erinnerung: \"{}\" ist noch offen, aber nicht mehr lange.\n\n{}\n\n{link}\n",
                        request.title, request.message
                    )
                };
                let recipients: Vec<String> = if request.invited.is_empty() {
                    vec![request.owner_email.clone()]
                } else {
                    request.invited.clone()
                };
                for to in recipients {
                    let subject = subject.clone();
                    let text = text.clone();
                    let mailer = mailer.clone();
                    tokio::spawn(async move {
                        if let Err(error) = mail::send_notice(&mailer, &to, &subject, &text).await {
                            tracing::warn!(%error, "request reminder failed");
                        }
                    });
                }
            }
            request.reminded = true;
            if db.update_request(&request).is_ok() {
                changed += 1;
            }
            continue;
        }

        // Abgelaufen: schliessen und dem Besitzer sagen.
        request.closed = true;
        if db.update_request(&request).is_ok() {
            changed += 1;
            if let Some(mailer) = mailer {
                let to = request.owner_email.clone();
                let title = request.title.clone();
                let mailer = mailer.clone();
                let link = format!("{base_url}/requests/{}", request.id);
                let en = request.lang == "en";
                tokio::spawn(async move {
                    let (subject, text) = if en {
                        (
                            "Request expired".to_string(),
                            format!(
                                "Hello\n\nyour request \"{title}\" reached its deadline and is closed. What arrived before that stays available:\n\n{link}\n"
                            ),
                        )
                    } else {
                        (
                            "Anfrage abgelaufen".to_string(),
                            format!(
                                "Guten Tag\n\nIhre Anfrage \"{title}\" ist abgelaufen und geschlossen. Was bis dahin eingegangen ist, bleibt abrufbar:\n\n{link}\n"
                            ),
                        )
                    };
                    if let Err(error) = mail::send_notice(&mailer, &to, &subject, &text).await {
                        tracing::warn!(%error, "request closed notice failed");
                    }
                });
            }
        }
    }
    changed
}

/// How long things are kept before the sweep removes them.
#[derive(Debug, Default, Clone, Copy)]
pub struct SweepPolicy {
    /// Hours after which an upload that never finished is given up.
    pub draft_hours: i64,
    /// Days a finished transfer's row stays after it expired, `0` for ever.
    pub retention_days: i64,
}

#[cfg(test)]
pub fn spawn(
    repository: Arc<dyn TransferRepository>,
    store: Arc<dyn ChunkStore>,
    interval: Duration,
    db: Arc<Store>,
    mailer: Option<MailerConfig>,
    base_url: String,
    policy: SweepPolicy,
) -> tokio::task::JoinHandle<()> {
    spawn_inner(
        repository, store, interval, db, mailer, base_url, policy, None,
    )
}

pub fn spawn_with_state(
    state: crate::AppState,
    interval: Duration,
    policy: SweepPolicy,
) -> tokio::task::JoinHandle<()> {
    spawn_inner(
        Arc::clone(&state.transfers),
        Arc::clone(&state.store),
        interval,
        Arc::clone(&state.db),
        state.mailer.clone(),
        state.base_url.clone(),
        policy,
        Some(state),
    )
}

#[allow(clippy::too_many_arguments)]
fn spawn_inner(
    repository: Arc<dyn TransferRepository>,
    store: Arc<dyn ChunkStore>,
    interval: Duration,
    db: Arc<Store>,
    mailer: Option<MailerConfig>,
    base_url: String,
    policy: SweepPolicy,
    state: Option<crate::AppState>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        ticker.tick().await;
        loop {
            ticker.tick().await;
            if state
                .as_ref()
                .is_some_and(crate::AppState::maintenance_active)
            {
                continue;
            }
            let now = OffsetDateTime::now_utc();
            match sweep_with_locks(
                repository.as_ref(),
                store.as_ref(),
                now,
                policy,
                state.as_ref(),
            )
            .await
            {
                Ok(report) => {
                    tracing::debug!(
                        expired = report.expired,
                        removed = report.removed,
                        drafts = report.drafts,
                        purged = report.purged,
                        "sweep"
                    );
                    remind_expiring(&db, repository.as_ref(), &mailer, report.reminders).await;
                }
                Err(error) => tracing::warn!(%error, "sweep failed"),
            }
            sweep_requests(&db, &mailer, &base_url).await;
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
    use time::Duration as TD;

    fn mailed(recipients: &[&str], downloads: u32) -> sendwerk_core::Transfer {
        let mut transfer = sendwerk_core::Transfer::new(
            sendwerk_core::Validity::default(),
            sendwerk_core::DownloadPolicy::new(0),
        );
        transfer.set_owner("owner");
        transfer
            .set_recipients(recipients.iter().map(ToString::to_string).collect())
            .expect("recipients");
        let id = transfer.add_file("a.bin", 1, 1).expect("file");
        transfer.receive_chunk(id, 0).expect("chunk");
        transfer.complete().expect("complete");
        for _ in 0..downloads {
            transfer
                .register_download(OffsetDateTime::now_utc())
                .expect("download");
        }
        transfer
    }

    #[test]
    fn nothing_is_reminded_far_from_the_end() {
        let transfer = mailed(&["a@example.org"], 0);
        let now = transfer.expires_at() - TD::days(5);
        assert_eq!(
            super::reminders_due(&transfer, now),
            super::Reminders {
                sender: false,
                recipients: false
            }
        );
    }

    #[test]
    fn recipients_come_first_two_days_out_and_the_sender_one_day_out() {
        let transfer = mailed(&["a@example.org"], 0);
        let two = transfer.expires_at() - TD::hours(47);
        assert_eq!(
            super::reminders_due(&transfer, two),
            super::Reminders {
                sender: false,
                recipients: true
            }
        );
        let one = transfer.expires_at() - TD::hours(20);
        assert_eq!(
            super::reminders_due(&transfer, one),
            super::Reminders {
                sender: true,
                recipients: true
            }
        );
    }

    #[test]
    fn a_recipient_who_has_the_files_is_not_reminded() {
        let transfer = mailed(&["a@example.org"], 1);
        let one = transfer.expires_at() - TD::hours(20);
        assert_eq!(
            super::reminders_due(&transfer, one),
            super::Reminders {
                sender: true,
                recipients: false
            }
        );
    }

    #[test]
    fn a_transfer_without_recipients_or_after_the_end_reminds_no_one() {
        let transfer = mailed(&[], 0);
        let one = transfer.expires_at() - TD::hours(20);
        assert!(!super::reminders_due(&transfer, one).recipients);
        let gone = transfer.expires_at() + TD::hours(1);
        let with = mailed(&["a@example.org"], 0);
        assert_eq!(
            super::reminders_due(&with, gone),
            super::Reminders {
                sender: false,
                recipients: false
            }
        );
    }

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

    /// The row of a transfer that has been over for a long time goes, the row of
    /// a recent or a live one stays.
    #[tokio::test]
    async fn old_rows_are_purged_and_recent_ones_stay() {
        let (repository, store, database, chunks) = setup().await;

        let finished = |closed: bool| {
            let mut transfer = Transfer::new(Validity::default(), DownloadPolicy::default());
            let file = transfer.add_file("a.bin", 1, 1).expect("file");
            transfer
                .file_mut(file)
                .expect("file")
                .mark_chunk(0)
                .expect("chunk");
            transfer.complete().expect("complete");
            if closed {
                transfer.close();
            }
            transfer
        };
        let old = finished(true);
        let live = finished(false);
        repository.insert(&old).expect("insert");
        repository.insert(&live).expect("insert");

        let now = old.expires_at() + TimeDuration::days(31);
        let policy = SweepPolicy::default();
        let kept = sweep(repository.as_ref(), store.as_ref(), now, policy)
            .await
            .expect("sweep");
        assert_eq!(kept.purged, 0, "zero days keeps every row");
        assert_eq!(kept.expired, 1);
        let policy = SweepPolicy {
            retention_days: 30,
            ..policy
        };
        let report = sweep(repository.as_ref(), store.as_ref(), now, policy)
            .await
            .expect("purge");
        assert_eq!(report.purged, 2);
        assert!(repository.get(old.id()).expect("get").is_none());
        assert!(repository.get(live.id()).expect("get").is_none());

        std::fs::remove_file(&database).ok();
        std::fs::remove_dir_all(&chunks).ok();
    }

    /// A pass over an expired transfer marks it without writing over the row
    /// with an older copy.
    #[tokio::test]
    async fn the_sweep_marks_expiry_and_keeps_the_count() {
        let (repository, store, database, chunks) = setup().await;
        let mut transfer = Transfer::new(Validity::default(), DownloadPolicy::default());
        let file = transfer.add_file("a.bin", 1, 1).expect("file");
        transfer
            .file_mut(file)
            .expect("file")
            .mark_chunk(0)
            .expect("chunk");
        transfer.complete().expect("complete");
        transfer
            .register_download(OffsetDateTime::now_utc())
            .expect("download");
        repository.insert(&transfer).expect("insert");

        let later = transfer.expires_at() + TimeDuration::seconds(1);
        let policy = SweepPolicy::default();
        let report = sweep(repository.as_ref(), store.as_ref(), later, policy)
            .await
            .expect("sweep");
        assert_eq!(report.expired, 1);
        let loaded = repository.get(transfer.id()).expect("get").expect("row");
        assert_eq!(loaded.state(), TransferState::Expired);
        assert_eq!(loaded.downloads(), 1);

        std::fs::remove_file(&database).ok();
        std::fs::remove_dir_all(&chunks).ok();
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
        let policy = SweepPolicy::default();
        let report = sweep(repository.as_ref(), store.as_ref(), later, policy)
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

        let now = transfer.created_at();
        let policy = SweepPolicy::default();
        let report = sweep(repository.as_ref(), store.as_ref(), now, policy)
            .await
            .expect("sweep");
        assert_eq!(report, SweepReport::default());
        assert_eq!(store.transfer_bytes(transfer.id()).await.expect("bytes"), 4);

        std::fs::remove_file(&database).ok();
        std::fs::remove_dir_all(&chunks).ok();
    }

    #[tokio::test]
    async fn an_abandoned_upload_gives_its_space_back() {
        let (repository, store, database, chunks) = setup().await;

        let mut transfer = Transfer::new(Validity::default(), DownloadPolicy::default());
        let file = transfer.add_file("halb.bin", 4, 4).expect("file");
        store
            .put_chunk(transfer.id(), file, 0, b"abcd")
            .await
            .expect("put");
        repository.insert(&transfer).expect("insert");

        // Frisch: nichts passiert.
        let report = sweep(
            repository.as_ref(),
            store.as_ref(),
            transfer.created_at() + TimeDuration::hours(1),
            SweepPolicy {
                draft_hours: 48,
                ..SweepPolicy::default()
            },
        )
        .await
        .expect("sweep");
        assert_eq!(report.drafts, 0);
        assert_eq!(store.transfer_bytes(transfer.id()).await.expect("bytes"), 4);

        // Nach zwei Tagen ohne Abschluss: weg, und der Platz ist zurueck.
        let report = sweep(
            repository.as_ref(),
            store.as_ref(),
            transfer.created_at() + TimeDuration::hours(49),
            SweepPolicy {
                draft_hours: 48,
                ..SweepPolicy::default()
            },
        )
        .await
        .expect("sweep");
        assert_eq!(report.drafts, 1);
        assert_eq!(store.transfer_bytes(transfer.id()).await.expect("bytes"), 0);
        assert_eq!(
            repository
                .get(transfer.id())
                .expect("get")
                .expect("present")
                .state(),
            TransferState::Closed
        );

        std::fs::remove_file(&database).ok();
        std::fs::remove_dir_all(&chunks).ok();
    }

    #[tokio::test]
    async fn organization_retention_overrides_defaults_and_purges_audit() {
        let (repository, store, database, chunks) = setup().await;
        let mut transfer = Transfer::new(Validity::new(1).unwrap(), DownloadPolicy::default());
        transfer.set_organization(Some(sendwerk_core::TransferOrganization {
            organization_id: "org".into(),
            team_id: None,
        }));
        transfer.set_retention(Some(sendwerk_core::Retention {
            max_transfer_days: 1,
            metadata_days: 2,
            draft_hours: 1,
        }));
        let f = transfer.add_file("old", 4, 4).unwrap();
        store.put_chunk(transfer.id(), f, 0, b"data").await.unwrap();
        repository.insert(&transfer).unwrap();
        repository
            .record_audit(&sendwerk_db::AuditEntry {
                at: 1,
                transfer_id: transfer.id().to_string(),
                kind: "transfer.created".into(),
                actor: "fixture".into(),
                file_id: None,
                file_name: None,
                detail: None,
            })
            .unwrap();
        let policy = SweepPolicy {
            draft_hours: 48,
            retention_days: 30,
        };
        let report = sweep(
            repository.as_ref(),
            store.as_ref(),
            transfer.created_at() + TimeDuration::hours(2),
            policy,
        )
        .await
        .unwrap();
        assert_eq!(report.drafts, 1);
        assert!(repository.get(transfer.id()).unwrap().is_some());
        assert!(
            repository
                .get(transfer.id())
                .unwrap()
                .unwrap()
                .contents_deleted()
        );
        assert_eq!(store.transfer_bytes(transfer.id()).await.unwrap(), 0);
        let report = sweep(
            repository.as_ref(),
            store.as_ref(),
            transfer.expires_at() + TimeDuration::days(2),
            policy,
        )
        .await
        .unwrap();
        assert_eq!(report.purged, 1);
        assert!(repository.get(transfer.id()).unwrap().is_none());
        let id = transfer.id().to_string();
        assert!(repository.audit_for(&id).unwrap().is_empty());
        drop(repository);
        std::fs::remove_file(database).ok();
        std::fs::remove_dir_all(chunks).ok();
    }

    #[tokio::test]
    async fn housekeeping_waits_for_an_inflight_chunk_writer() {
        let (repository, store, database, chunks) = setup().await;
        let mut transfer = Transfer::new(Validity::default(), DownloadPolicy::default());
        transfer.set_organization(Some(sendwerk_core::TransferOrganization {
            organization_id: "org".into(),
            team_id: None,
        }));
        transfer.set_retention(Some(sendwerk_core::Retention {
            max_transfer_days: 1,
            metadata_days: 2,
            draft_hours: 1,
        }));
        repository.insert(&transfer).unwrap();
        let state = crate::AppState::new(store.clone(), repository.clone(), None, 4, None, false);
        let writer = state.upload_lock(transfer.id()).read_owned().await;
        let policy = SweepPolicy {
            draft_hours: 48,
            retention_days: 30,
        };
        assert!(
            tokio::time::timeout(
                Duration::from_millis(20),
                sweep_with_locks(
                    repository.as_ref(),
                    store.as_ref(),
                    transfer.created_at() + TimeDuration::hours(2),
                    policy,
                    Some(&state),
                ),
            )
            .await
            .is_err()
        );
        drop(writer);
        let report = sweep_with_locks(
            repository.as_ref(),
            store.as_ref(),
            transfer.created_at() + TimeDuration::hours(2),
            policy,
            Some(&state),
        )
        .await
        .unwrap();
        assert_eq!(report.drafts, 1);
        assert!(
            repository
                .get(transfer.id())
                .unwrap()
                .unwrap()
                .contents_deleted()
        );
        drop(state);
        drop(repository);
        std::fs::remove_file(database).ok();
        std::fs::remove_dir_all(chunks).ok();
    }

    #[tokio::test]
    async fn a_request_reminds_once_and_closes_after_the_deadline() {
        let (repository, _store, database, chunks) = setup().await;
        let now = OffsetDateTime::now_utc().unix_timestamp();
        let make = |id: &str, expires_in: i64| {
            let mut request = sendwerk_core::FileRequest::new(
                id.to_string(),
                format!("token-{id}"),
                "owner".into(),
                "owner@example.org".into(),
                "Vertrag".into(),
                "bitte".into(),
                1,
                sendwerk_core::RequestRules {
                    remind_days_before: 1,
                    ..sendwerk_core::RequestRules::default()
                },
            )
            .expect("request");
            request.expires_at = now + expires_in;
            request
        };

        // Fuenf Stunden vor Schluss: die Erinnerung geht raus, genau einmal.
        let soon = make("soon", 5 * 3600);
        repository.insert_request(&soon).expect("insert");
        assert_eq!(sweep_requests(repository.as_ref(), &None, "").await, 1);
        let loaded = repository
            .get_request("soon")
            .expect("get")
            .expect("present");
        assert!(loaded.reminded, "reminder is marked");
        assert!(!loaded.closed, "still open");
        assert_eq!(sweep_requests(repository.as_ref(), &None, "").await, 0);

        // Nach dem Ablauf: zu, und der Besitzer wird einmal informiert.
        let late = make("late", -10);
        repository.insert_request(&late).expect("insert");
        assert_eq!(sweep_requests(repository.as_ref(), &None, "").await, 1);
        let loaded = repository
            .get_request("late")
            .expect("get")
            .expect("present");
        assert!(loaded.closed, "closed after the deadline");
        assert_eq!(sweep_requests(repository.as_ref(), &None, "").await, 0);

        std::fs::remove_file(&database).ok();
        std::fs::remove_dir_all(&chunks).ok();
    }
}
