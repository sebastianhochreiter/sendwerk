//! Smoke-test the actual service process, including startup configuration,
//! durable first-run credentials and SIGTERM shutdown.
#![cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::{
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
struct Server {
    child: Child,
    url: String,
}
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Server {
    fn start(dir: &Path, env: &[(&str, &str)]) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_sendwerk"));
        for (key, _) in std::env::vars().filter(|(key, _)| key.starts_with("SENDWERK_")) {
            command.env_remove(key);
        }
        command
            .env("SENDWERK_ADDR", "127.0.0.1:0")
            .env("SENDWERK_DB", dir.join("transfers.db"))
            .env("SENDWERK_STORAGE", dir.join("chunks"))
            .env("RUST_LOG", "info")
            .env("NO_COLOR", "1")
            .envs(env.iter().copied())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        let child = command.spawn().unwrap();
        let mut server = Self {
            child,
            url: String::new(),
        };
        let stdout = server.child.stdout.take().unwrap();
        let (send, recv) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Some((_, address)) = line.split_once("listening on ") {
                    let address = address.split_whitespace().next().unwrap();
                    let _ = send.send(address.to_string());
                }
            }
        });
        let address = recv
            .recv_timeout(Duration::from_secs(15))
            .expect("the binary must start");
        server.url = format!("http://{address}");
        server
    }
    fn stop(mut self) {
        assert!(
            Command::new("kill")
                .args(["-TERM", &self.child.id().to_string()])
                .status()
                .unwrap()
                .success()
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert!(status.success(), "graceful exit: {status}");
                break;
            }
            assert!(Instant::now() < deadline, "graceful shutdown timed out");
            thread::sleep(Duration::from_millis(10));
        }
    }
}

#[tokio::test]
async fn first_run_code_is_private_persistent_and_the_process_shuts_down_cleanly() {
    let dir =
        Scratch(std::env::temp_dir().join(format!("sendwerk-server-{}", uuid::Uuid::new_v4())));
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let server = Server::start(&dir.0, &[]);
    let status: serde_json::Value = client
        .get(format!("{}/status", server.url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["status"], "ok");
    let path = dir.0.join("access-code.txt");
    let code = std::fs::read_to_string(&path).unwrap();
    assert_eq!(code.trim().len(), 24);
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        client
            .post(format!("{}/rest/transfer", server.url))
            .json(&serde_json::json!({}))
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::UNAUTHORIZED
    );
    server.stop();
    let server = Server::start(&dir.0, &[]);
    let new_status: serde_json::Value = client
        .get(format!("{}/status", server.url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        new_status["receipt_public_key"],
        status["receipt_public_key"]
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), code);
    server.stop();
}

#[tokio::test]
async fn webhook_is_signed_over_the_actual_body_sent_by_the_server() {
    use axum::{Router, body::Bytes, extract::State, http::HeaderMap, routing::post};
    use hmac::{Hmac, KeyInit, Mac};
    use sha2::Sha256;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::mpsc::unbounded_channel;
    static ATTEMPTS: AtomicUsize = AtomicUsize::new(0);
    let dir =
        Scratch(std::env::temp_dir().join(format!("sendwerk-webhook-{}", uuid::Uuid::new_v4())));
    let (sender, mut receiver) = unbounded_channel();
    async fn receive(
        State(sender): State<tokio::sync::mpsc::UnboundedSender<(HeaderMap, Bytes)>>,
        headers: HeaderMap,
        body: Bytes,
    ) -> axum::http::StatusCode {
        sender.send((headers, body)).unwrap();
        if ATTEMPTS.fetch_add(1, Ordering::SeqCst) == 0 {
            axum::http::StatusCode::SERVICE_UNAVAILABLE
        } else {
            axum::http::StatusCode::OK
        }
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hook = format!("http://{}/hook", listener.local_addr().unwrap());
    let webhook = Router::new()
        .route("/hook", post(receive))
        .with_state(sender);
    let task = tokio::spawn(async move {
        axum::serve(listener, webhook).await.unwrap();
    });
    let config = [
        ("SENDWERK_AUTH_REQUIRED", "0"),
        ("SENDWERK_WEBHOOK_URL", &hook),
        ("SENDWERK_WEBHOOK_SECRET", "fixture-secret"),
        ("SENDWERK_NEWS_ORIGINS", "https://allowed.example"),
        ("NO_PROXY", "127.0.0.1"),
        ("no_proxy", "127.0.0.1"),
    ];
    let server = Server::start(&dir.0, &config);
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    for (origin, allowed) in [
        ("https://allowed.example", true),
        ("https://evil.example", false),
    ] {
        let preflight = client
            .request(
                reqwest::Method::OPTIONS,
                format!("{}/news/subscribe", server.url),
            )
            .header("origin", origin)
            .send()
            .await
            .unwrap();
        assert_eq!(preflight.status(), reqwest::StatusCode::NO_CONTENT);
        assert_eq!(
            preflight
                .headers()
                .get("access-control-allow-origin")
                .and_then(|v| v.to_str().ok()),
            allowed.then_some(origin)
        );
        if allowed {
            assert_eq!(
                preflight.headers()["access-control-allow-methods"],
                "POST, OPTIONS"
            );
            assert_eq!(
                preflight.headers()["access-control-allow-headers"],
                "content-type"
            );
        }
    }
    let response = client
        .post(format!("{}/rest/transfer", server.url))
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let transfer: serde_json::Value = response.json().await.unwrap();
    let (headers, body) = tokio::time::timeout(Duration::from_secs(10), receiver.recv())
        .await
        .unwrap()
        .unwrap();
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(b"fixture-secret").unwrap();
    mac.update(&body);
    let signature: String = mac
        .finalize()
        .into_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(
        headers["x-sendwerk-signature"],
        format!("sha256={signature}")
    );
    assert_eq!(headers["user-agent"], "sendwerk-webhook/1");
    let payload: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(payload["event"], "transfer.created");
    assert_eq!(payload["id"], transfer["id"]);
    assert!(payload["sent_at"].is_i64());
    assert_eq!(transfer["state"], "uploading");
    assert_eq!(
        headers["x-sendwerk-event-id"].to_str().unwrap(),
        payload["event_id"].as_str().unwrap()
    );
    server.stop();
    let restarted = Server::start(&dir.0, &config);
    let (retry_headers, retry_body) =
        tokio::time::timeout(Duration::from_secs(10), receiver.recv())
            .await
            .unwrap()
            .unwrap();
    assert_eq!(retry_body, body);
    assert_eq!(
        retry_headers["x-sendwerk-event-id"],
        headers["x-sendwerk-event-id"]
    );
    assert_eq!(
        retry_headers["x-sendwerk-signature"],
        headers["x-sendwerk-signature"]
    );
    // The successful retry is acknowledged; the following restart will not redeliver it.
    tokio::time::sleep(Duration::from_millis(300)).await;
    restarted.stop();
    let db = sendwerk_db::Store::open(dir.0.join("transfers.db")).unwrap();
    assert!(
        db.webhook_deliveries(i64::MAX, 10, true)
            .unwrap()
            .is_empty()
    );
    task.abort();
}

#[tokio::test]
async fn demo_configuration_is_applied_and_account_survives_restart() {
    let dir = Scratch(std::env::temp_dir().join(format!("sendwerk-demo-{}", uuid::Uuid::new_v4())));
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let config = [
        ("SENDWERK_DEMO", "1"),
        ("SENDWERK_AUTH_REQUIRED", "true"),
        ("SENDWERK_ACCESS_CODE", "fixture-access"),
        ("SENDWERK_DEMO_EMAIL", "demo@example.org"),
        ("SENDWERK_DEMO_PASSWORD", "demo-fixture"),
        ("SENDWERK_BRAND_NAME", "Example Files"),
        ("SENDWERK_BRAND_LOGO", "https://example.org/logo.svg"),
        ("SENDWERK_BRAND_COLOR", "#334455"),
        ("SENDWERK_BASE_URL", "https://example.org/files"),
        ("SENDWERK_PROFILE", "scan-first"),
        ("SENDWERK_CLAMAV_ADDR", "127.0.0.1:1"),
        ("SENDWERK_READ_SLOTS", "2"),
        ("SENDWERK_CHUNK_SIZE", "4"),
        ("SENDWERK_MAX_FILES", "2"),
        ("SENDWERK_MAX_TRANSFER_BYTES", "8"),
        ("SENDWERK_REQUEST_MAX_BYTES", "8"),
        ("SENDWERK_UPLOADS_PER_HOUR", "10"),
        ("SENDWERK_UPLOAD_BYTES_PER_HOUR", "20"),
        ("SENDWERK_SWEEP_SECONDS", "5"),
        ("SENDWERK_RETENTION_DAYS", "2"),
        ("SENDWERK_DRAFT_HOURS", "1"),
        ("SENDWERK_SHUTDOWN_GRACE", "5"),
        ("SENDWERK_TRUST_PROXY", "0"),
    ];
    let mut first_user_id: Option<String> = None;
    for _ in 0..2 {
        let server = Server::start(&dir.0, &config);
        let response = client
            .get(format!("{}/?code=fixture-access", server.url))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::SEE_OTHER);
        let access = response.headers()["set-cookie"]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        let response = client
            .post(format!("{}/auth/login", server.url))
            .header("cookie", &access)
            .header("content-type", "application/x-www-form-urlencoded")
            .body("email=demo%40example.org&password=demo-fixture")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::SEE_OTHER);
        let session = response.headers()["set-cookie"]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        let cookie = format!("{access}; {session}");
        for lang in ["en", "de"] {
            let page = client
                .get(format!("{}/?lang={lang}", server.url))
                .header("cookie", &cookie)
                .send()
                .await
                .unwrap();
            assert_eq!(page.status(), reqwest::StatusCode::OK);
            let page = page.text().await.unwrap();
            assert!(page.contains("Example Files"));
            assert!(page.contains("https://example.org/logo.svg"));
            assert!(page.contains("demo@example.org"));
            assert!(page.contains(if lang == "en" {
                "Virus scanning is active"
            } else {
                "Der Virenscan ist auf dieser Instanz aktiv"
            }));
            let page = client
                .get(format!("{}/abuse", server.url))
                .header("cookie", format!("sendwerk_lang={lang}"))
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap();
            assert!(page.contains("github.com/sebastianhochreiter/sendwerk/issues"));
        }
        let status: serde_json::Value = client
            .get(format!("{}/status", server.url))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(status["profile"], "scan-first");
        assert_eq!(status["scanner"], true);
        assert_eq!(status["encryption"], false);
        let response = client
            .post(format!("{}/rest/transfer", server.url))
            .header("cookie", &cookie)
            .json(&serde_json::json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let transfer: serde_json::Value = response.json().await.unwrap();
        let response = client
            .post(format!(
                "{}/rest/transfer/{}/file",
                server.url,
                transfer["id"].as_str().unwrap()
            ))
            .header("cookie", &cookie)
            .json(&serde_json::json!({"name":"example.txt","size":8}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let file: serde_json::Value = response.json().await.unwrap();
        assert_eq!(file["chunk_size"], 4);
        assert_eq!(file["chunks"], 2);
        server.stop();
        let db = sendwerk_db::Store::open(dir.0.join("transfers.db")).unwrap();
        let users = db.list_users().unwrap();
        assert_eq!(users.len(), 1);
        match &first_user_id {
            Some(first) => assert_eq!(&users[0].id, first, "the account must survive a restart"),
            None => first_user_id = Some(users[0].id.clone()),
        }
    }
    let db = sendwerk_db::Store::open(dir.0.join("transfers.db")).unwrap();
    let users = db.list_users().unwrap();
    assert_eq!(users.len(), 1);
    assert!(users[0].admin);
    assert_eq!(Some(&users[0].id), first_user_id.as_ref());
}
