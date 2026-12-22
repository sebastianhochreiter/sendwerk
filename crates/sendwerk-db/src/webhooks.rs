//! Durable outbox. Sending is deliberately outside the database transaction.
use super::*;

const WEBHOOKS: TableDefinition<&str, &str> = TableDefinition::new("webhook_outbox");
const MAX_WEBHOOK_DELIVERIES: u64 = 200_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebhookDelivery {
    pub id: String,
    pub body: String,
    pub attempts: u16,
    pub next_at: i64,
    pub failed: bool,
    #[serde(default)]
    pub created_at: i64,
}

fn prune_webhooks(table: &mut redb::Table<'_, &str, &str>, maximum: u64) -> Result<(), DbError> {
    if table.len()? < maximum {
        return Ok(());
    }
    while table.len()? >= maximum {
        let mut oldest: Option<(String, i64)> = None;
        for row in table.iter()? {
            let (key, value) = row?;
            let delivery: WebhookDelivery = serde_json::from_str(value.value())?;
            if delivery.failed
                && oldest
                    .as_ref()
                    .is_none_or(|(_, created)| delivery.created_at < *created)
            {
                oldest = Some((key.value().to_string(), delivery.created_at));
            }
        }
        let Some((id, _)) = oldest else {
            return Err(DbError::Backend(
                "webhook outbox capacity reached; resolve pending deliveries".into(),
            ));
        };
        table.remove(id.as_str())?;
    }
    Ok(())
}

impl Store {
    pub(crate) fn ensure_webhook_table(&self) -> Result<(), DbError> {
        let w = self.database.begin_write()?;
        {
            w.open_table(WEBHOOKS)?;
        }
        w.commit()?;
        Ok(())
    }

    pub fn enable_webhooks(&self) {
        self.webhooks_enabled
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// The audit and outbox record are committed with the transfer update.
    pub(crate) fn enqueue_transfer_event(
        &self,
        w: &redb::WriteTransaction,
        t: &Transfer,
        audit: &AuditEntry,
    ) -> Result<(), DbError> {
        if !self
            .webhooks_enabled
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Ok(());
        }
        let event = match audit.kind.as_str() {
            "transfer.created" => "transfer.created",
            "transfer.completed" => "transfer.completed",
            "file.download_started" | "archive.download_started" if t.downloads() == 1 => {
                "transfer.downloaded"
            }
            _ => return Ok(()),
        };
        let id = uuid::Uuid::new_v4().to_string();
        let now = OffsetDateTime::now_utc().unix_timestamp();
        let mut body =
            serde_json::json!({"event": event, "event_id": id, "sent_at": now, "id": t.id()});
        if event == "transfer.downloaded" {
            body["downloads"] = serde_json::json!(t.downloads());
            body["max_downloads"] = serde_json::json!(t.policy().max_downloads());
        } else {
            body["files"] = serde_json::json!(t.files().len());
            body["expires_at"] = serde_json::json!(t.expires_at().unix_timestamp());
            if event == "transfer.completed" {
                body["bytes"] =
                    serde_json::json!(t.files().iter().map(FileEntry::size).sum::<u64>());
            }
        }
        let delivery = WebhookDelivery {
            id,
            body: body.to_string(),
            attempts: 0,
            next_at: now,
            failed: false,
            created_at: now,
        };
        let mut table = w.open_table(WEBHOOKS)?;
        prune_webhooks(&mut table, MAX_WEBHOOK_DELIVERIES)?;
        table.insert(
            delivery.id.as_str(),
            serde_json::to_string(&delivery)?.as_str(),
        )?;
        Ok(())
    }

    pub fn webhook_deliveries(
        &self,
        now: i64,
        limit: usize,
        include_failed: bool,
    ) -> Result<Vec<WebhookDelivery>, DbError> {
        let r = self.database.begin_read()?;
        let table = r.open_table(WEBHOOKS)?;
        let mut result = Vec::new();
        for row in table.iter()? {
            let (_, val) = row?;
            let delivery: WebhookDelivery = serde_json::from_str(val.value())?;
            if include_failed || (!delivery.failed && delivery.next_at <= now) {
                result.push(delivery);
                if result.len() >= limit {
                    break;
                }
            }
        }
        Ok(result)
    }

    pub fn acknowledge_webhook(&self, id: &str) -> Result<(), DbError> {
        let w = self.database.begin_write()?;
        {
            w.open_table(WEBHOOKS)?.remove(id)?;
        }
        w.commit()?;
        Ok(())
    }

    pub fn discard_webhook(&self, id: &str) -> Result<bool, DbError> {
        let w = self.database.begin_write()?;
        let removed = {
            let mut table = w.open_table(WEBHOOKS)?;
            let failed = table
                .get(id)?
                .map(|value| serde_json::from_str::<WebhookDelivery>(value.value()))
                .transpose()?
                .is_some_and(|delivery| delivery.failed);
            failed && table.remove(id)?.is_some()
        };
        w.commit()?;
        Ok(removed)
    }

    /// Admin-only listing in stable key order, including failed and future deliveries.
    pub fn webhook_page(
        &self,
        cursor: Option<&str>,
    ) -> Result<(Vec<WebhookDelivery>, Option<String>), DbError> {
        use std::ops::Bound::{Excluded, Unbounded};
        let r = self.database.begin_read()?;
        let table = r.open_table(WEBHOOKS)?;
        let range = (cursor.map_or(Unbounded, Excluded), Unbounded);
        let mut page = Vec::new();
        for row in table.range::<&str>(range)?.take(101) {
            let (_, val) = row?;
            page.push(serde_json::from_str::<WebhookDelivery>(val.value())?);
        }
        let next_cursor = if page.len() > 100 {
            page.pop();
            page.last().map(|delivery| delivery.id.clone())
        } else {
            None
        };
        Ok((page, next_cursor))
    }

    pub fn update_webhook(&self, delivery: &WebhookDelivery) -> Result<(), DbError> {
        let w = self.database.begin_write()?;
        {
            let mut table = w.open_table(WEBHOOKS)?;
            if table.get(delivery.id.as_str())?.is_some() {
                table.insert(
                    delivery.id.as_str(),
                    serde_json::to_string(delivery)?.as_str(),
                )?;
            }
        }
        w.commit()?;
        Ok(())
    }
}

impl Store {
    pub fn retry_webhook(&self, id: &str, now: i64) -> Result<bool, DbError> {
        let w = self.database.begin_write()?;
        {
            let mut table = w.open_table(WEBHOOKS)?;
            let raw = table.get(id)?.map(|v| v.value().to_owned());
            let Some(raw) = raw else {
                return Ok(false);
            };
            let mut delivery: WebhookDelivery = serde_json::from_str(&raw)?;
            if !delivery.failed {
                return Ok(false);
            }
            delivery.failed = false;
            delivery.attempts = 0;
            delivery.next_at = now;
            table.insert(id, serde_json::to_string(&delivery)?.as_str())?;
        }
        w.commit()?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sendwerk_core::{DownloadPolicy, Validity};

    #[test]
    fn admin_cursor_reaches_every_delivery_even_if_previous_cursor_is_removed() {
        let path = std::env::temp_dir().join(format!("sendwerk-pages-{}.db", uuid::Uuid::new_v4()));
        let db = Store::open(&path).unwrap();
        let w = db.database.begin_write().unwrap();
        {
            let mut table = w.open_table(WEBHOOKS).unwrap();
            for index in 0..103 {
                let id = uuid::Uuid::from_u128(index).to_string();
                let delivery = WebhookDelivery {
                    id: id.clone(),
                    body: "{}".into(),
                    attempts: 12,
                    next_at: i64::MAX,
                    failed: true,
                    created_at: index as i64,
                };
                table
                    .insert(
                        id.as_str(),
                        serde_json::to_string(&delivery).unwrap().as_str(),
                    )
                    .unwrap();
            }
        }
        w.commit().unwrap();
        let (first, cursor) = db.webhook_page(None).unwrap();
        assert_eq!(first.len(), 100);
        assert_eq!(cursor.as_deref(), Some(first[99].id.as_str()));
        db.acknowledge_webhook(cursor.as_deref().unwrap()).unwrap();
        let (second, end) = db.webhook_page(cursor.as_deref()).unwrap();
        assert_eq!(second.len(), 3);
        assert!(end.is_none());
        assert_eq!(second[0].id, uuid::Uuid::from_u128(100).to_string());
        assert!(db.webhook_page(Some(&second[2].id)).unwrap().0.is_empty());
        assert!(db.discard_webhook(&second[0].id).unwrap());
        assert!(!db.discard_webhook(&second[0].id).unwrap());
        drop(db);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn pruning_discards_the_oldest_failure_and_never_grows_past_capacity() {
        let path = std::env::temp_dir().join(format!("sendwerk-bound-{}.db", uuid::Uuid::new_v4()));
        let db = Store::open(&path).unwrap();
        let w = db.database.begin_write().unwrap();
        {
            let mut table = w.open_table(WEBHOOKS).unwrap();
            for index in 0..3 {
                let id = uuid::Uuid::from_u128(index).to_string();
                let delivery = WebhookDelivery {
                    id: id.clone(),
                    body: "{}".into(),
                    attempts: 12,
                    next_at: 0,
                    failed: true,
                    created_at: index as i64 + 1,
                };
                table
                    .insert(
                        id.as_str(),
                        serde_json::to_string(&delivery).unwrap().as_str(),
                    )
                    .unwrap();
            }
            prune_webhooks(&mut table, 2).unwrap();
            assert_eq!(table.len().unwrap(), 1);
        }
        w.commit().unwrap();
        drop(db);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn outbox_commits_with_actions_and_retains_failed_events_for_replay() {
        let path =
            std::env::temp_dir().join(format!("sendwerk-outbox-{}.db", uuid::Uuid::new_v4()));
        let db = Store::open(&path).unwrap();
        db.enable_webhooks();
        let mut transfer = Transfer::new(Validity::default(), DownloadPolicy::default());
        let audit = |kind: &str| AuditEntry {
            at: OffsetDateTime::now_utc().unix_timestamp(),
            transfer_id: transfer.id().to_string(),
            kind: kind.into(),
            actor: "actor".into(),
            file_id: None,
            file_name: None,
            detail: None,
        };
        db.insert_created(&transfer, &audit("transfer.created"), None)
            .unwrap();
        let id = transfer.id();
        let events = db.webhook_deliveries(i64::MAX, 10, true).unwrap();
        let original = &events[0];
        assert!(!db.discard_webhook(&original.id).unwrap());
        assert!(!db.retry_webhook(&original.id, 0).unwrap());
        let mut failed = original.clone();
        failed.attempts = 12;
        failed.failed = true;
        failed.next_at = i64::MAX;
        db.update_webhook(&failed).unwrap();
        assert!(
            db.webhook_deliveries(i64::MAX, 10, false)
                .unwrap()
                .is_empty()
        );
        drop(db);
        let db = Store::open(&path).unwrap();
        db.enable_webhooks();
        assert!(db.retry_webhook(&failed.id, 100).unwrap());
        assert!(db.webhook_deliveries(99, 10, false).unwrap().is_empty());
        let pending = db.webhook_deliveries(100, 10, false).unwrap();
        assert_eq!(pending[0].body, original.body);
        assert_eq!(pending[0].attempts, 0);
        db.acknowledge_webhook(&failed.id).unwrap();
        db.update_webhook(&failed).unwrap();
        assert!(
            db.webhook_deliveries(i64::MAX, 10, true)
                .unwrap()
                .is_empty()
        );
        let file = transfer.add_file("fixture", 1, 1).unwrap();
        transfer.receive_chunk(file, 0).unwrap();
        db.update(&transfer).unwrap();
        let entry = AuditEntry {
            at: 1,
            transfer_id: id.to_string(),
            kind: "transfer.completed".into(),
            actor: "actor".into(),
            file_id: None,
            file_name: None,
            detail: None,
        };
        db.modify_audited(id, &mut |t| {
            t.complete()?;
            Ok(Some(entry.clone()))
        })
        .unwrap();
        for _ in 0..2 {
            db.modify_audited(id, &mut |t| {
                t.register_download(OffsetDateTime::now_utc())?;
                Ok(Some(AuditEntry {
                    kind: "archive.download_started".into(),
                    ..entry.clone()
                }))
            })
            .unwrap();
        }
        let bodies: Vec<serde_json::Value> = db
            .webhook_deliveries(i64::MAX, 10, false)
            .unwrap()
            .iter()
            .map(|d| serde_json::from_str(&d.body).unwrap())
            .collect();
        assert_eq!(bodies.len(), 2);
        assert!(
            bodies
                .iter()
                .any(|b| b["event"] == "transfer.completed" && b["bytes"] == 1)
        );
        assert!(
            bodies
                .iter()
                .any(|b| b["event"] == "transfer.downloaded" && b["downloads"] == 1)
        );
        assert_eq!(db.audit_for(&entry.transfer_id).unwrap().len(), 4);
        drop(db);
        std::fs::remove_file(path).ok();
    }
}
