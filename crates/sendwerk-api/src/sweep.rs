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
    for snapshot in transfers {
        let id = snapshot.id();
        let mut due = snapshot.clone();
        if due.expire_if_due(now) {
            // Changed in one transaction, so a download counted at this very
            // moment is not written over by the row read a moment ago.
            let marked = repository.modify(id, &mut |t| {
                t.expire_if_due(now);
                Ok(())
            });
            match marked {
                Ok(_) => report.expired += 1,
                Err(error) => {
                    tracing::warn!(%error, %id, "could not mark a transfer as expired");
                    continue;
                }
            }
        }

        if matches!(due.state(), TransferState::Expired | TransferState::Closed) {
            // One bucket that refuses a delete must not hold back every other
            // transfer: log it, go on, and the next pass tries again.
            match store.delete_transfer(id).await {
                Ok(()) => report.removed += due.files().len(),
                Err(error) => tracing::warn!(%error, %id, "could not remove the chunks"),
            }
        }
    }

    Ok(report)
}

/// Starts the periodic task. Returns immediately; the task lives as long as the
/// process.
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
) {
    let Some(mailer) = mailer else {
        return;
    };
    let now = OffsetDateTime::now_utc();
    let Ok(transfers) = repository.list() else {
        return;
    };
    for transfer in transfers {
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

/// Raeumt angefangene Uploads weg, die niemand mehr fortsetzt.
///
/// Ein Upload, der nicht zu Ende geht, haelt Platz bis zum Ablauf, und der liegt
/// bei einer Anfrage so weit entfernt wie deren Frist. Nach `hours` Stunden ohne
/// Abschluss ist die Wahrscheinlichkeit, dass noch jemand weitermacht, klein
/// genug, um den Platz zurueckzuholen.
pub async fn sweep_drafts(
    repository: &dyn TransferRepository,
    store: &dyn ChunkStore,
    now: OffsetDateTime,
    hours: i64,
) -> Result<usize, String> {
    if hours <= 0 {
        return Ok(0);
    }
    let mut removed = 0;
    for transfer in repository.list().map_err(|e| e.to_string())? {
        if transfer.state() != TransferState::Uploading {
            continue;
        }
        if now - transfer.created_at() < time::Duration::hours(hours) {
            continue;
        }
        let id = transfer.id();
        if let Err(error) = store.delete_transfer(id).await {
            tracing::warn!(%error, %id, "could not remove an abandoned upload");
            continue;
        }
        let closed = repository.modify(id, &mut |t| {
            if t.state() == TransferState::Uploading {
                t.close();
            }
            Ok(())
        });
        match closed {
            Ok(_) => removed += 1,
            Err(error) => tracing::warn!(%error, %id, "could not close an abandoned upload"),
        }
    }
    Ok(removed)
}

/// Removes the rows of transfers that have been over for `days` days. Their
/// chunks are gone by then; what is left is a line in the table that only makes
/// every later pass longer. `0` keeps them for ever.
pub async fn purge_rows(
    repository: &dyn TransferRepository,
    store: &dyn ChunkStore,
    now: OffsetDateTime,
    days: i64,
) -> Result<usize, String> {
    if days <= 0 {
        return Ok(0);
    }
    let mut purged = 0;
    for transfer in repository.list().map_err(|e| e.to_string())? {
        if !matches!(
            transfer.state(),
            TransferState::Expired | TransferState::Closed
        ) {
            continue;
        }
        if now - transfer.expires_at() < time::Duration::days(days) {
            continue;
        }
        let id = transfer.id();
        if let Err(error) = store.delete_transfer(id).await {
            tracing::warn!(%error, %id, "could not remove the chunks before purging the row");
            continue;
        }
        match repository.delete(id) {
            Ok(()) => purged += 1,
            Err(error) => tracing::warn!(%error, %id, "could not purge a row"),
        }
    }
    Ok(purged)
}

/// How long things are kept before the sweep removes them.
#[derive(Debug, Clone, Copy)]
pub struct SweepPolicy {
    /// Hours after which an upload that never finished is given up.
    pub draft_hours: i64,
    /// Days a finished transfer's row stays after it expired, `0` for ever.
    pub retention_days: i64,
}

pub fn spawn(
    repository: Arc<dyn TransferRepository>,
    store: Arc<dyn ChunkStore>,
    interval: Duration,
    db: Arc<Store>,
    mailer: Option<MailerConfig>,
    base_url: String,
    policy: SweepPolicy,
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
            match sweep_drafts(repository.as_ref(), store.as_ref(), now, policy.draft_hours).await {
                Ok(0) => {}
                Ok(count) => tracing::info!(drafts = count, "abandoned uploads removed"),
                Err(error) => tracing::warn!(%error, "sweeping drafts failed"),
            }
            match purge_rows(
                repository.as_ref(),
                store.as_ref(),
                now,
                policy.retention_days,
            )
            .await
            {
                Ok(0) => {}
                Ok(count) => tracing::info!(rows = count, "old transfer rows purged"),
                Err(error) => tracing::warn!(%error, "purging old rows failed"),
            }
            remind_expiring(&db, repository.as_ref(), &mailer).await;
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

        // Far enough ahead that the first one has been over for more than 30 days
        // while the live one has simply expired a day ago.
        let now = old.expires_at() + TimeDuration::days(31);
        let purged = purge_rows(repository.as_ref(), store.as_ref(), now, 30)
            .await
            .expect("purge");
        assert_eq!(purged, 1, "only the closed one is old enough");
        assert!(repository.get(old.id()).expect("get").is_none());
        assert!(
            repository.get(live.id()).expect("get").is_some(),
            "an available transfer is never purged, the sweep expires it first"
        );

        let none = purge_rows(repository.as_ref(), store.as_ref(), now, 0)
            .await
            .expect("purge");
        assert_eq!(none, 0, "zero days keeps every row");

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
        let report = sweep(repository.as_ref(), store.as_ref(), later)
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
        let report = sweep_drafts(
            repository.as_ref(),
            store.as_ref(),
            transfer.created_at() + TimeDuration::hours(1),
            48,
        )
        .await
        .expect("sweep");
        assert_eq!(report, 0);
        assert_eq!(store.transfer_bytes(transfer.id()).await.expect("bytes"), 4);

        // Nach zwei Tagen ohne Abschluss: weg, und der Platz ist zurueck.
        let report = sweep_drafts(
            repository.as_ref(),
            store.as_ref(),
            transfer.created_at() + TimeDuration::hours(49),
            48,
        )
        .await
        .expect("sweep");
        assert_eq!(report, 1);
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
