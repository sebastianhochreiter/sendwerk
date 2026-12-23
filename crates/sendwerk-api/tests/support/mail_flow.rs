//! Local SMTP and one-time code tests.
use crate::mail::*;
use sendwerk_core::Transfer;

pub(super) fn config() -> MailerConfig {
    MailerConfig {
        backend: crate::mail::MailBackend::Smtp(crate::mail::SmtpSecurity::Auto),
        host: "127.0.0.1".into(),
        port: 587,
        username: "u".into(),
        password: "p".into(),
        from: "sendwerk@example.org".into(),
        from_name: "Sendwerk".into(),
        base_url: "https://files.example.org/sendwerk".into(),
    }
}

// Loopback SMTP fixture: exercises actual MIME construction and delivery,
// not only the text helpers. Timeouts bound failures in the fake relay.
pub(super) async fn relay() -> (
    u16,
    tokio::sync::mpsc::UnboundedReceiver<(String, String)>,
    tokio::task::JoinHandle<()>,
) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (send, receive) = tokio::sync::mpsc::unbounded_channel();
    let task = tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let send = send.clone();
            tokio::spawn(async move {
                let (read, mut write) = stream.into_split();
                let mut read = BufReader::new(read);
                write
                    .write_all(b"220 localhost test relay\r\n")
                    .await
                    .unwrap();
                let mut recipient = String::new();
                let mut line = String::new();
                loop {
                    line.clear();
                    if read.read_line(&mut line).await.unwrap() == 0 {
                        break;
                    }
                    let command = line.trim_end();
                    let response = if command.starts_with("EHLO ") {
                        "250-localhost\r\n250 AUTH PLAIN\r\n"
                    } else if command.starts_with("AUTH PLAIN ") {
                        "235 Authentication successful\r\n"
                    } else if command.starts_with("MAIL FROM:") {
                        "250 Sender accepted\r\n"
                    } else if command.starts_with("RCPT TO:") {
                        recipient = command.to_string();
                        "250 Recipient accepted\r\n"
                    } else if command == "DATA" {
                        write.write_all(b"354 Send mail\r\n").await.unwrap();
                        let mut message = String::new();
                        loop {
                            line.clear();
                            assert_ne!(read.read_line(&mut line).await.unwrap(), 0);
                            if line == ".\r\n" {
                                break;
                            }
                            message.push_str(&line);
                        }
                        send.send((recipient.clone(), message)).unwrap();
                        "250 Queued\r\n"
                    } else if command == "QUIT" {
                        write.write_all(b"221 Goodbye\r\n").await.unwrap();
                        break;
                    } else if command == "RSET" || command == "NOOP" {
                        "250 OK\r\n"
                    } else {
                        panic!("unexpected SMTP command: {command}");
                    };
                    write.write_all(response.as_bytes()).await.unwrap();
                }
            });
        }
    });
    (port, receive, task)
}

#[tokio::test]
async fn messages_are_delivered_with_individual_links_and_no_code_mail_secrets() {
    let (port, mut messages, server) = relay().await;
    let mut config = config();
    config.port = port;
    let mut transfer = Transfer::new(
        sendwerk_core::Validity::default(),
        sendwerk_core::DownloadPolicy::new(4),
    );
    assert_eq!(send_links(&config, &transfer, Lang::En).await.unwrap(), 0);
    send_code(&config, &transfer, "12345678", Lang::En)
        .await
        .unwrap();
    transfer.add_file("private&<report>.txt", 0, 4).unwrap();
    transfer
        .set_recipients(vec!["a@example.org".into(), "b@example.org".into()])
        .unwrap();
    transfer.ensure_grants(
        &[
            ("a@example.org".into(), "individual-a".into()),
            ("b@example.org".into(), "individual-b".into()),
        ],
        time::OffsetDateTime::now_utc(),
    );
    transfer.complete().unwrap();
    let now = time::OffsetDateTime::now_utc();
    transfer.register_download(now).unwrap();
    assert!(download_notice(&transfer, &Lang::En).contains("So far 1 of 4"));
    assert!(download_notice(&transfer, &Lang::De).contains("Bisher 1 von 4"));
    assert!(download_subject(&Lang::De).contains("heruntergeladen"));
    assert!(download_subject(&Lang::En).contains("downloaded"));
    assert!(
        expiry_notice_sender(&transfer, "https://example.org", Lang::En)
            .1
            .contains("1")
    );
    assert!(
        expiry_notice_sender(&transfer, "https://example.org", Lang::De)
            .1
            .contains("1")
    );
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
        assert_eq!(send_links(&config, &transfer, Lang::En).await.unwrap(), 2);
        assert_eq!(send_links(&config, &transfer, Lang::De).await.unwrap(), 2);
        transfer
            .set_code_recipient(Some("code@example.org".into()))
            .unwrap();
        transfer.set_reference(Some("Case-123".into()));
        send_code(&config, &transfer, "12345678", Lang::En)
            .await
            .unwrap();
        send_news_confirmation(&config, "news@example.org", "registration-token", Lang::En)
            .await
            .unwrap();
        send_news_farewell(&config, "news@example.org", Lang::En)
            .await
            .unwrap();
        send_news_farewell(&config, "news@example.org", Lang::De)
            .await
            .unwrap();
    })
    .await
    .expect("SMTP fixture timed out");
    for (address, grant) in [
        ("a@example.org", "individual-a"),
        ("b@example.org", "individual-b"),
        ("a@example.org", "individual-a"),
        ("b@example.org", "individual-b"),
    ] {
        let (to, raw) = messages.try_recv().unwrap();
        assert!(to.contains(address));
        let mime = raw.replace("=\r\n", "").replace("=3D", "=");
        assert!(mime.contains(&format!("?g={grant}")), "{mime}");
        assert!(mime.contains("multipart/alternative"));
        assert!(
            mime.contains("private&amp;&lt;report>"),
            "escaped HTML filename: {mime}"
        );
    }
    let (to, raw) = messages.try_recv().unwrap();
    assert!(to.contains("code@example.org"));
    assert!(raw.contains("12345678"));
    assert!(raw.contains("Case-123"));
    assert!(!raw.contains("private"));
    assert!(!raw.contains("individual-a"));
    assert!(!raw.contains(&transfer.id().to_string()));
    let (to, raw) = messages.try_recv().unwrap();
    assert!(to.contains("news@example.org"));
    assert!(raw.contains("registration-token"));
    for _ in 0..2 {
        let (to, raw) = messages.try_recv().unwrap();
        assert!(to.contains("news@example.org"));
        assert!(!raw.contains("registration-token"));
    }
    assert!(messages.try_recv().is_err());
    server.abort();
}

#[tokio::test]
async fn byte_sizes_are_readable_at_each_boundary() {
    let (port, mut messages, server) = relay().await;
    let mut mailer = config();
    mailer.port = port;
    let mut transfer = Transfer::new(
        sendwerk_core::Validity::default(),
        sendwerk_core::DownloadPolicy::default(),
    );
    transfer
        .set_recipients(vec!["recipient@example.org".into()])
        .unwrap();
    for (name, size) in [
        ("small.txt", 1023),
        ("kilobyte.txt", 1024),
        ("megabyte.txt", 1 << 20),
        ("gigabyte.txt", 1 << 30),
    ] {
        let file = transfer.add_file(name, size, size).unwrap();
        transfer.receive_chunk(file, 0).unwrap();
    }
    transfer.complete().unwrap();
    assert_eq!(send_links(&mailer, &transfer, Lang::En).await.unwrap(), 1);
    let (_, raw) = tokio::time::timeout(std::time::Duration::from_secs(5), messages.recv())
        .await
        .unwrap()
        .unwrap();
    let raw = raw.replace("=\r\n", "");
    for text in [
        "small.txt (1023 B)",
        "kilobyte.txt (1.0 KB)",
        "megabyte.txt (1.0 MB)",
        "gigabyte.txt (1.00 GB)",
    ] {
        assert!(raw.contains(text), "{text}: {raw}");
    }
    server.abort();
}

#[tokio::test]
async fn one_time_codes_can_be_mailed_spent_and_renewed_without_exposing_files() {
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use http_body_util::BodyExt;
    use sendwerk_db::TransferRepository;
    use std::sync::Arc;
    use tower::ServiceExt;
    let (port, mut messages, smtp) = relay().await;
    let mut mailer = config();
    mailer.port = port;
    let path = std::env::temp_dir().join(format!("sendwerk-codeflow-{}", uuid::Uuid::new_v4()));
    let chunks = sendwerk_storage::FileSystemChunked::new(&path)
        .await
        .unwrap();
    let db_path = path.join("db");
    let db = Arc::new(sendwerk_db::Store::open(&db_path).unwrap());
    let app = crate::router(crate::AppState::new(
        Arc::new(chunks),
        Arc::clone(&db),
        None,
        1024,
        Some(mailer),
        false,
    ));
    let request = |method: &str, uri: &str, content_type: &str, body: String, cookie: &str| {
        Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", content_type)
            .header("cookie", cookie)
            .body(Body::from(body))
            .unwrap()
    };
    let json_post = |uri: &str, json: serde_json::Value| {
        request("POST", uri, "application/json", json.to_string(), "")
    };
    let form = |uri: &str, body: &str| {
        request(
            "POST",
            uri,
            "application/x-www-form-urlencoded",
            body.into(),
            "",
        )
    };
    let run = |req| app.clone().oneshot(req);
    let response = run(json_post(
        "/rest/transfer",
        serde_json::json!({"code_email":"READER@example.org","reference":"Case-7","lang":"en"}),
    ))
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let json: serde_json::Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let id = json["id"].as_str().unwrap();
    let typed_id: sendwerk_core::TransferId = id.parse().unwrap();
    let response = run(json_post(
        &format!("/rest/transfer/{id}/file"),
        serde_json::json!({"name":"private-report.txt","size":3,"chunk_size":3}),
    ))
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let file: serde_json::Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let file_id = file["file_id"].as_str().unwrap();
    let response = run(request(
        "PUT",
        &format!("/rest/transfer/{id}/file/{file_id}/chunk/0"),
        "application/octet-stream",
        "abc".into(),
        "",
    ))
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        run(json_post(
            &format!("/rest/transfer/{id}/complete"),
            serde_json::json!({})
        ))
        .await
        .unwrap()
        .status(),
        StatusCode::OK
    );
    async fn read_code(
        messages: &mut tokio::sync::mpsc::UnboundedReceiver<(String, String)>,
    ) -> String {
        let (to, raw) = tokio::time::timeout(std::time::Duration::from_secs(10), messages.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(to.contains("reader@example.org"));
        assert!(!raw.contains("private-report.txt"));
        let raw = raw.replace("=\r\n", "");
        let code: String = raw
            .split("Access code: ")
            .nth(1)
            .unwrap()
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        assert_eq!(code.len(), 8);
        code
    }
    let code = read_code(&mut messages).await;
    let receipt = format!("/t/{id}/receipt.json");
    assert_eq!(
        run(request("GET", &receipt, "", String::new(), ""))
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        run(request(
            "GET",
            "/code?sent=1&lang=en",
            "",
            String::new(),
            ""
        ))
        .await
        .unwrap()
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        run(form("/code", "email=&code=bad"))
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        run(form(
            "/code",
            &format!("email=other@example.org&code={code}")
        ))
        .await
        .unwrap()
        .status(),
        StatusCode::UNAUTHORIZED
    );
    let wrong = if code == "00000000" {
        "11111111"
    } else {
        "00000000"
    };
    for _ in 0..5 {
        assert_eq!(
            run(form(
                "/code",
                &format!("email=reader@example.org&code={wrong}")
            ))
            .await
            .unwrap()
            .status(),
            StatusCode::UNAUTHORIZED
        );
    }
    assert!(db.get(typed_id).unwrap().unwrap().code_locked());
    let response = run(form(
        "/code",
        &format!("email=reader@example.org&code={code}"),
    ))
    .await
    .unwrap();
    assert_eq!(
        response.status(),
        StatusCode::UNAUTHORIZED,
        "locked code cannot unlock"
    );
    let response = run(form("/code/resend", "email=reader@example.org"))
        .await
        .unwrap();
    assert_eq!(response.headers()["location"], "/code?sent=1");
    assert!(messages.try_recv().is_err(), "resend cooldown");
    db.modify(typed_id, &mut |t| {
        t.issue_code(
            t.code_hash().unwrap().to_string(),
            time::OffsetDateTime::now_utc() - time::Duration::seconds(61),
        );
        Ok(())
    })
    .unwrap();
    assert_eq!(
        run(form("/code/resend", "email=reader@example.org"))
            .await
            .unwrap()
            .status(),
        StatusCode::SEE_OTHER
    );
    let code = read_code(&mut messages).await;
    let response = run(form(
        "/code",
        &format!("email=reader@example.org&code={code}"),
    ))
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()["location"], format!("/t/{id}/"));
    let cookie = response.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    assert!(db.get(typed_id).unwrap().unwrap().code_used_at().is_some());
    let response = run(request(
        "GET",
        &format!("/download/{id}/{file_id}"),
        "",
        String::new(),
        &cookie,
    ))
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .as_ref(),
        b"abc"
    );
    assert_eq!(
        run(form(
            "/code",
            &format!("email=reader@example.org&code={code}")
        ))
        .await
        .unwrap()
        .status(),
        StatusCode::UNAUTHORIZED
    );
    smtp.abort();
    drop(app);
    drop(db);
    std::fs::remove_dir_all(path).unwrap();
}

#[tokio::test]
async fn newsletter_only_confirms_on_post_and_unsubscribes_with_a_farewell() {
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use std::sync::Arc;
    use tower::ServiceExt;
    let (port, mut messages, server) = relay().await;
    let mut mailer = config();
    mailer.port = port;
    let path = std::env::temp_dir().join(format!("sendwerk-news-flow-{}", uuid::Uuid::new_v4()));
    let chunks = sendwerk_storage::FileSystemChunked::new(&path)
        .await
        .unwrap();
    let db = Arc::new(sendwerk_db::Store::open(path.join("db")).unwrap());
    let app = crate::router(crate::AppState::new(
        Arc::new(chunks),
        Arc::clone(&db),
        None,
        1024,
        Some(mailer),
        false,
    ));
    let req = |method: &str, uri: &str, kind: &str, body: String| {
        Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", kind)
            .body(Body::from(body))
            .unwrap()
    };
    let run = |r| app.clone().oneshot(r);
    let response=run(req("POST","/news/subscribe?lang=en","application/json",serde_json::json!({"email":" LEARN@example.org ","source":"fixture","consent_text":"I agree"}).to_string())).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let (to, raw) = tokio::time::timeout(std::time::Duration::from_secs(5), messages.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(to.contains("learn@example.org"));
    let raw = raw.replace("=\r\n", "").replace("=3D", "=");
    let token: String = raw
        .split("/news/confirm?t=")
        .nth(1)
        .unwrap()
        .chars()
        .take_while(char::is_ascii_hexdigit)
        .collect();
    assert_eq!(token.len(), 32);
    assert_eq!(db.news_by_token(&token).unwrap().unwrap().state, "pending");
    assert_eq!(db.news_confirmed_count().unwrap(), 0);
    assert_eq!(
        run(req(
            "GET",
            &format!("/news/confirm?t={token}&lang=en"),
            "",
            String::new()
        ))
        .await
        .unwrap()
        .status(),
        StatusCode::OK
    );
    assert_eq!(db.news_confirmed_count().unwrap(), 0);
    let body = format!("t={token}&lang=en");
    assert_eq!(
        run(req(
            "POST",
            "/news/confirm",
            "application/x-www-form-urlencoded",
            body.clone()
        ))
        .await
        .unwrap()
        .status(),
        StatusCode::OK
    );
    assert_eq!(db.news_confirmed_count().unwrap(), 1);
    assert_eq!(
        run(req(
            "GET",
            &format!("/news/unsubscribe?t={token}&lang=en"),
            "",
            String::new()
        ))
        .await
        .unwrap()
        .status(),
        StatusCode::OK
    );
    assert_eq!(db.news_confirmed_count().unwrap(), 1);
    assert_eq!(
        run(req(
            "POST",
            "/news/unsubscribe",
            "application/x-www-form-urlencoded",
            body.clone()
        ))
        .await
        .unwrap()
        .status(),
        StatusCode::OK
    );
    assert_eq!(db.news_confirmed_count().unwrap(), 0);
    assert_eq!(db.news_by_token(&token).unwrap().unwrap().state, "out");
    let (to, mail) = tokio::time::timeout(std::time::Duration::from_secs(5), messages.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(to.contains("learn@example.org"));
    assert!(mail.contains("Unsubscribed: Sendwerk newsletter"));
    assert_eq!(
        run(req(
            "POST",
            "/news/confirm",
            "application/x-www-form-urlencoded",
            body
        ))
        .await
        .unwrap()
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        db.news_confirmed_count().unwrap(),
        0,
        "spent link cannot subscribe again"
    );
    assert_eq!(
        run(req(
            "POST",
            "/news/subscribe",
            "application/json",
            serde_json::json!({"email":"bot@example.org","website":"bot"}).to_string()
        ))
        .await
        .unwrap()
        .status(),
        StatusCode::OK
    );
    assert!(
        messages.try_recv().is_err(),
        "honeypot submission cannot send mail"
    );
    server.abort();
    drop(app);
    drop(db);
    std::fs::remove_dir_all(path).unwrap();
}

#[tokio::test]
async fn request_sweep_mails_reminders_and_expiry_exactly_once() {
    use sendwerk_core::{FileRequest, RequestRules};
    use sendwerk_db::{RequestRepository, Store};
    let (port, mut messages, server) = relay().await;
    let mut mailer = config();
    mailer.port = port;
    let path = std::env::temp_dir().join(format!("sendwerk-sweep-mail-{}", uuid::Uuid::new_v4()));
    let db = Store::open(&path).unwrap();
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    for (id, lang, expired, invited) in [
        ("a", "en", false, true),
        ("b", "de", false, false),
        ("c", "en", true, false),
        ("d", "de", true, false),
    ] {
        let rules = RequestRules {
            remind_days_before: 2,
            ..Default::default()
        };
        let mut req = FileRequest::new(
            id.into(),
            format!("token-{id}"),
            "owner".into(),
            format!("{id}@example.org"),
            format!("Project {id}"),
            "Please upload".into(),
            2,
            rules,
        )
        .unwrap();
        req.lang = lang.into();
        req.expires_at = if expired { now - 60 } else { now + 3600 };
        if invited {
            req.invited = vec!["invite@example.org".into()];
        }
        db.insert_request(&req).unwrap();
    }
    let mailer = Some(mailer);
    assert_eq!(
        crate::sweep::sweep_requests(&db, &mailer, "https://example.org").await,
        4
    );
    let mut seen = std::collections::BTreeMap::new();
    for _ in 0..4 {
        let (to, raw) = tokio::time::timeout(std::time::Duration::from_secs(5), messages.recv())
            .await
            .unwrap()
            .unwrap();
        seen.insert(to, raw.replace("=\r\n", "").replace("=3D", "="));
    }
    for (address, link) in [
        ("invite@example.org", "/r/token-a"),
        ("b@example.org", "/r/token-b"),
        ("c@example.org", "/requests/c"),
        ("d@example.org", "/requests/d"),
    ] {
        let raw = seen.iter().find(|(to, _)| to.contains(address)).unwrap().1;
        assert!(raw.contains(link), "{address}: {raw}");
    }
    assert!(db.get_request("a").unwrap().unwrap().reminded);
    assert!(db.get_request("b").unwrap().unwrap().reminded);
    assert!(db.get_request("c").unwrap().unwrap().closed);
    assert!(db.get_request("d").unwrap().unwrap().closed);
    assert_eq!(
        crate::sweep::sweep_requests(&db, &mailer, "https://example.org").await,
        0
    );
    assert!(messages.try_recv().is_err());
    server.abort();
    drop(db);
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn periodic_sweep_sends_transfer_reminders_and_purges_sessions_once() {
    use sendwerk_core::{DownloadPolicy, Validity};
    use sendwerk_db::{Store, TransferRepository, User};
    use std::{sync::Arc, time::Duration};
    let (port, mut messages, server) = relay().await;
    let mut mailer = config();
    mailer.port = port;
    let path = std::env::temp_dir().join(format!("sendwerk-reminders-{}", uuid::Uuid::new_v4()));
    let chunk_path = path.with_extension("chunks");
    let store = Arc::new(
        sendwerk_storage::FileSystemChunked::new(&chunk_path)
            .await
            .unwrap(),
    );
    let db = Arc::new(Store::open(&path).unwrap());
    let user = User::new("sender@example.org", "Sender", None);
    db.upsert_user(&user).unwrap();
    let mut t = Transfer::new(Validity::new(1).unwrap(), DownloadPolicy::new(0));
    t.set_owner(user.id.clone());
    t.set_recipients(vec!["receiver@example.org".into()])
        .unwrap();
    t.set_lang("en");
    t.add_file("sample.txt", 0, 4).unwrap();
    t.complete().unwrap();
    db.insert(&t).unwrap();
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    db.create_session("expired-fixture", &user.id, now - 1)
        .unwrap();
    db.create_session("valid-fixture", &user.id, now + 3600)
        .unwrap();
    let sweep = crate::sweep::spawn(
        db.clone(),
        store,
        Duration::from_millis(50),
        db.clone(),
        Some(mailer),
        "https://example.org".into(),
        crate::sweep::SweepPolicy {
            draft_hours: 48,
            retention_days: 30,
        },
    );
    let mut addresses = Vec::new();
    for _ in 0..2 {
        let (to, raw) = tokio::time::timeout(Duration::from_secs(5), messages.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(raw.replace("=\r\n", "").contains(&t.id().to_string()));
        addresses.push(to);
    }
    assert!(
        addresses
            .iter()
            .any(|to| to.contains("receiver@example.org"))
    );
    assert!(addresses.iter().any(|to| to.contains("sender@example.org")));
    tokio::time::timeout(Duration::from_secs(5), async {
        while db.session_user("expired-fixture").unwrap().is_some() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(db.session_user("valid-fixture").unwrap().is_some());
    assert!(
        tokio::time::timeout(Duration::from_millis(250), messages.recv())
            .await
            .is_err(),
        "a later sweep must not repeat reminders"
    );
    sweep.abort();
    let _ = sweep.await;
    server.abort();
    drop(db);
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir_all(chunk_path).unwrap();
}
