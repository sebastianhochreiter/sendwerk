use sendwerk_core::{
    DownloadPolicy, FileId, FileRequest, MAX_VOUCHER_USES, RequestRules, Transfer, TransferError,
    TransferId, TransferState, Validity, ValidityError, Voucher, VoucherError,
};
use time::{Duration, OffsetDateTime};

#[test]
fn recipient_links_keep_independent_budgets_and_revocation_is_idempotent() {
    let now = OffsetDateTime::UNIX_EPOCH;
    let mut t = Transfer::new(Validity::default(), DownloadPolicy::new(2));
    t.ensure_grants(
        &[
            ("a@example.org".into(), "a".into()),
            ("b@example.org".into(), "b".into()),
        ],
        now,
    );
    t.ensure_grants(
        &[("A@example.org".into(), "replacement".into())],
        now + Duration::seconds(1),
    );
    assert_eq!(t.grants().len(), 2);
    assert_eq!(t.grant("A@example.org").unwrap().token, "a");
    assert!(t.grant_by_token("replacement").is_none());
    assert_eq!(
        t.set_grant_limit("missing", 1),
        Err(TransferError::GrantUnknown)
    );
    assert_eq!(
        t.revoke_grant("missing", now),
        Err(TransferError::GrantUnknown)
    );
    assert_eq!(
        t.register_grant_download("missing", now),
        Err(TransferError::GrantUnknown)
    );
    t.set_grant_limit("A@example.org", 1).unwrap();
    let first = t.register_grant_download("a", now).unwrap();
    assert_eq!(first.downloads, 1);
    assert_eq!(first.last_download_at, Some(0));
    assert!(first.active());
    assert_eq!(
        t.register_grant_download("a", now),
        Err(TransferError::GrantLimitReached)
    );
    assert_eq!(t.register_grant_download("b", now).unwrap().downloads, 1);
    assert_eq!(t.register_grant_download("b", now).unwrap().downloads, 2);
    assert_eq!(
        t.register_grant_download("b", now),
        Err(TransferError::GrantLimitReached)
    );
    t.revoke_grant("a@example.org", now).unwrap();
    t.revoke_grant("A@example.org", now + Duration::seconds(99))
        .unwrap();
    assert_eq!(t.grant_by_token("a").unwrap().revoked_at, Some(0));
    assert!(!t.grant_by_token("a").unwrap().active());
    assert_eq!(
        t.register_grant_download("a", now),
        Err(TransferError::GrantRevoked)
    );
    assert_eq!(
        t.downloads(),
        0,
        "grant accounting is independent of transfer accounting"
    );
}

#[test]
fn invalid_recipients_do_not_partially_replace_existing_recipients() {
    let mut t = Transfer::new(Validity::default(), DownloadPolicy::default());
    t.set_recipients(vec!["  Person@example.org ".into(), "  ".into()])
        .unwrap();
    assert_eq!(t.recipients(), &["Person@example.org"]);
    for invalid in [
        "no-at",
        "@example.org",
        "a@",
        "a@b@c.org",
        "a@example",
        "a\nb@example.org",
        "a b@example.org",
    ] {
        assert_eq!(
            t.set_recipients(vec!["ok@example.org".into(), invalid.into()]),
            Err(TransferError::InvalidRecipient(invalid.into()))
        );
        assert_eq!(t.recipients(), &["Person@example.org"]);
    }
    assert!(matches!(
        t.set_recipients(vec!["a@example.org".into(); 1000]),
        Err(TransferError::TooManyRecipients(_))
    ));
    let very_long = format!("{}@example.org", "a".repeat(255));
    assert!(matches!(
        t.set_recipients(vec![very_long]),
        Err(TransferError::InvalidRecipient(_))
    ));
}

#[test]
fn domain_state_rejects_repeated_completion_and_unknown_files() {
    let mut t = Transfer::new(Validity::default(), DownloadPolicy::default());
    assert_eq!(
        t.register_download(t.created_at()),
        Err(TransferError::NotAvailable)
    );
    assert!(t.file(FileId::new()).is_none());
    assert!(t.file_mut(FileId::new()).is_none());
    t.complete().unwrap();
    assert_eq!(t.complete(), Err(TransferError::NotUploading));
    t.close();
    assert_eq!(t.state(), TransferState::Closed);
    assert_eq!(t.state().as_str(), "closed");
    assert!(!t.expire_if_due(t.expires_at()));
    assert_eq!(Validity::from_stored(0), Err(ValidityError::OutOfRange(0)));
    assert_eq!(Validity::from_stored(35).unwrap().days(), 35);
}

#[test]
fn typed_ids_preserve_uuid_and_type_labels() {
    let transfer = TransferId::default();
    let file = FileId::default();
    assert_eq!(TransferId::from(transfer.as_uuid()), transfer);
    assert_eq!(FileId::from(file.as_uuid()), file);
    assert_eq!(transfer.as_ref(), "transfer");
    assert_eq!(file.as_ref(), "file");
    assert_eq!(file.to_string().parse::<FileId>().unwrap(), file);
    assert!("not-a-uuid".parse::<FileId>().is_err());
    assert!("not-a-uuid".parse::<TransferId>().is_err());
}

#[test]
fn request_rules_explain_limits_in_both_languages_and_legacy_requests_load() {
    let rules = RequestRules {
        max_files: 2,
        min_bytes: 1024,
        max_bytes: 1 << 20,
        total_bytes: 1 << 30,
        allowed: vec![" .PDF ".into(), "pdf".into(), ".".into()],
        blocked: vec![".EXE".into()],
        ..Default::default()
    }
    .normalised();
    assert_eq!(rules.allowed, vec!["pdf"]);
    assert_eq!(rules.blocked, vec!["exe"]);
    assert_eq!(
        rules.describe("en"),
        vec![
            "at most 2 files",
            "at most 1 MB per file",
            "at least 1 KB per file",
            "1 GB in total",
            "only: pdf",
            "not: exe"
        ]
    );
    assert_eq!(
        rules.describe("de"),
        vec![
            "höchstens 2 Dateien",
            "höchstens 1 MB pro Datei",
            "mindestens 1 KB pro Datei",
            "1 GB insgesamt",
            "nur: pdf",
            "nicht: exe"
        ]
    );
    assert!(RequestRules::default().describe("en").is_empty());
    assert!(RequestRules::default().describe("de").is_empty());
    assert_eq!(sendwerk_core::request::bytes(1025), "1025 B");
    let mut request = FileRequest::new(
        "r".into(),
        "token".into(),
        "owner".into(),
        "owner@example.org".into(),
        " title ".into(),
        " message ".into(),
        2,
        rules,
    )
    .unwrap();
    assert_eq!(request.title, "title");
    assert_eq!(request.days_left(request.expires_at - 1), 1);
    assert_eq!(request.days_left(request.expires_at), 0);
    assert!(!request.open_at(request.expires_at));
    request.closed = true;
    assert!(!request.open_at(request.created_at));
    let mut old = serde_json::to_value(&request).unwrap();
    old.as_object_mut().unwrap().remove("lang");
    old.as_object_mut().unwrap().remove("submissions");
    for name in ["total_bytes", "password_hash", "max_downloads"] {
        old["rules"].as_object_mut().unwrap().remove(name);
    }
    let old: FileRequest = serde_json::from_value(old).unwrap();
    assert_eq!(old.lang, "de");
    assert!(old.submissions.is_empty());
    assert_eq!(old.rules.total_bytes, 0);
    assert!(old.rules.password_hash.is_empty());
    assert_eq!(old.rules.max_downloads, 0);
    assert_eq!(old.link(""), "/r/token");
}

#[test]
fn voucher_rejects_excessive_uses_and_supports_relative_links() {
    let create = |uses| {
        Voucher::new(
            "id".into(),
            "secret".into(),
            "issuer".into(),
            "e@example.org".into(),
            &"ä".repeat(100),
            1,
            uses,
        )
    };
    assert_eq!(create(MAX_VOUCHER_USES + 1), Err(VoucherError::BadUses));
    let v = create(MAX_VOUCHER_USES).unwrap();
    assert_eq!(v.label.chars().count(), 80);
    assert_eq!(v.link(""), "/v/secret");
}

#[test]
fn legacy_zero_chunk_grid_is_repaired_and_invalid_new_files_leave_no_entry() {
    use sendwerk_core::chunk::{ChunkGrid, DEFAULT_CHUNK_SIZE};
    let grid = ChunkGrid::with_chunk_size(0, DEFAULT_CHUNK_SIZE + 1);
    assert_eq!(grid.chunk_size(), DEFAULT_CHUNK_SIZE);
    assert_eq!(grid.chunk_count(), 2);
    let mut t = Transfer::new(Validity::default(), DownloadPolicy::new(0));
    assert!(t.add_file("invalid.txt", 1, 0).is_err());
    assert!(t.files().is_empty());
    t.set_code_recipient(Some("reader@example.org".into()))
        .unwrap();
    assert!(t.has_code());
    t.set_code_recipient(None).unwrap();
    assert!(!t.has_code());
    assert_eq!(t.code_recipient(), None);
    let mut hasher = sendwerk_core::digest::Sha256Hasher::default();
    hasher.update(b"a");
    hasher.update(b"bc");
    assert_eq!(
        hasher.finish_hex(),
        sendwerk_core::digest::sha256_hex(b"abc")
    );
}
