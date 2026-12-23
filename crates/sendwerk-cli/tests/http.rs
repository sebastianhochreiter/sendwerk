//! Exercise the shipped CLI against a small, loopback-only HTTP fixture.
//! Each exchange specifies the expected method/path and the response. No
//! network service or environment credentials are needed.
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("sendwerk-cli-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Exchange {
    request: &'static str,
    status: &'static str,
    headers: &'static str,
    response: String,
    check: fn(&str, &[u8]),
}
fn exchange(request: &'static str, response: Value) -> Exchange {
    Exchange {
        request,
        status: "200 OK",
        headers: "Content-Type: application/json\r\n",
        response: response.to_string(),
        check: |_, _| {},
    }
}
fn fixture(exchanges: Vec<Exchange>) -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let handle = thread::spawn(move || {
        for exchange in exchanges {
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            Instant::now() < deadline,
                            "missing request {}",
                            exchange.request
                        );
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => panic!("accept: {e}"),
                }
            };
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            socket
                .set_write_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(&mut socket);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line.trim_end(), format!("{} HTTP/1.1", exchange.request));
            let mut headers = String::new();
            loop {
                line.clear();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                headers.push_str(&line.to_ascii_lowercase());
            }
            let len = headers
                .lines()
                .find_map(|s| s.strip_prefix("content-length:"))
                .map_or(0, |s| s.trim().parse::<usize>().unwrap());
            let mut body = vec![0; len];
            reader.read_exact(&mut body).unwrap();
            (exchange.check)(&headers, &body);
            write!(
                socket,
                "HTTP/1.1 {}\r\nConnection: close\r\nContent-Length: {}\r\n{}\r\n{}",
                exchange.status,
                exchange.response.len(),
                exchange.headers,
                exchange.response
            )
            .unwrap();
        }
    });
    (url, handle)
}
fn cli(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sendwerk-cli"))
        .env_remove("SENDWERK_API_KEY")
        .env_remove("SENDWERK_ACCESS_CODE")
        .env_remove("SENDWERK_SERVER")
        .env("NO_PROXY", "127.0.0.1")
        .env("no_proxy", "127.0.0.1")
        .args(args)
        .output()
        .unwrap()
}
fn success(out: Output) -> Value {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}
const ABC_SHA: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

#[test]
fn new_upload_sends_bytes_and_independent_digest() {
    let dir = Scratch::new();
    let path = dir.path().join("a.txt");
    std::fs::write(&path, b"abc").unwrap();
    let mut create = exchange("POST /rest/transfer", json!({"id":"t","files":[]}));
    create.check = |headers, body| {
        assert!(headers.contains("authorization: bearer test-key\r\n"));
        assert_eq!(
            serde_json::from_slice::<Value>(body).unwrap(),
            json!({"validity_days":3,"recipients":["a@example.org"],"description":"test"})
        );
    };
    let mut file = exchange(
        "POST /rest/transfer/t/file",
        json!({"file_id":"f","chunk_size":2,"chunks":2}),
    );
    file.check = |_, body| {
        assert_eq!(
            serde_json::from_slice::<Value>(body).unwrap(),
            json!({"name":"a.txt","size":3})
        )
    };
    let mut chunk0 = exchange("PUT /rest/transfer/t/file/f/chunk/0", json!({}));
    chunk0.check = |_, body| assert_eq!(body, b"ab");
    let mut chunk1 = exchange("PUT /rest/transfer/t/file/f/chunk/1", json!({}));
    chunk1.check = |_, body| assert_eq!(body, b"c");
    let mut complete = exchange(
        "POST /rest/transfer/t/complete",
        json!({"state":"available","expires_at":"later"}),
    );
    complete.check = |_, body| {
        assert_eq!(
            serde_json::from_slice::<Value>(body).unwrap(),
            json!({"sha256":{"f":ABC_SHA}})
        )
    };
    let (base, server) = fixture(vec![
        create,
        file,
        exchange(
            "GET /rest/transfer/t",
            json!({"files":[{"file_id":"f","missing":[0,1]}]}),
        ),
        chunk0,
        chunk1,
        complete,
    ]);
    let out = cli(&[
        "--server",
        &base,
        "--api-key=test-key",
        "--parallel=1",
        "--days=3",
        "--recipients= a@example.org, ",
        "--description=test",
        "--json",
        "upload",
        path.to_str().unwrap(),
    ]);
    server.join().unwrap();
    let result = success(out);
    assert_eq!(result["state"], "available");
    assert_eq!(result["url"], format!("{base}/t/t"));
    assert_eq!(result["files"][0]["sha256"], ABC_SHA);
}

#[test]
fn resume_upload_reuses_file_and_sends_only_missing_chunk() {
    let dir = Scratch::new();
    let path = dir.path().join("a.txt");
    std::fs::write(&path, b"abc").unwrap();
    let view = json!({"state":"uploading","files":[{"name":"a.txt","size":3,"file_id":"f","chunk_size":2,"chunks":2,"missing":[1]}]});
    let mut chunk = exchange("PUT /rest/transfer/t/file/f/chunk/1", json!({}));
    chunk.check = |_, body| assert_eq!(body, b"c");
    let (base, server) = fixture(vec![
        exchange("GET /rest/transfer/t", view.clone()),
        exchange("GET /rest/transfer/t", view),
        chunk,
        exchange(
            "POST /rest/transfer/t/complete",
            json!({"state":"available"}),
        ),
    ]);
    let result = success(cli(&[
        "--server",
        &base,
        "--resume=t",
        "--json",
        "upload",
        path.to_str().unwrap(),
    ]));
    server.join().unwrap();
    assert_eq!(result["id"], "t");
}

#[test]
fn download_resumes_with_range_checks_digest_and_skips_complete_file() {
    let dir = Scratch::new();
    std::fs::write(dir.path().join("a.txt.part"), b"a").unwrap();
    std::fs::write(dir.path().join("done.txt"), b"abc").unwrap();
    let view = json!({"files":[{"file_id":"f","name":"a.txt","size":3,"sha256":ABC_SHA},{"file_id":"d","name":"done.txt","size":3}]});
    let download = Exchange {
        request: "GET /download/t/f",
        status: "206 Partial Content",
        headers: "Content-Range: bytes 1-2/3\r\n",
        response: "bc".into(),
        check: |headers, _| assert!(headers.contains("range: bytes=1-\r\n")),
    };
    let (base, server) = fixture(vec![exchange("GET /rest/transfer/t", view), download]);
    let result = success(cli(&[
        "--server",
        &base,
        "--out",
        dir.path().to_str().unwrap(),
        "--json",
        "download",
        "t",
    ]));
    server.join().unwrap();
    assert_eq!(std::fs::read(dir.path().join("a.txt")).unwrap(), b"abc");
    assert!(!dir.path().join("a.txt.part").exists());
    assert_eq!(result["downloaded"][0]["resumed_from"], 1);
    assert_eq!(result["downloaded"][1]["already_complete"], true);
}

#[test]
fn download_with_wrong_digest_keeps_partial_file_and_refuses_success() {
    let dir = Scratch::new();
    let download = Exchange {
        request: "GET /download/t/f",
        status: "200 OK",
        headers: "",
        response: "bad".into(),
        check: |headers, _| assert!(!headers.contains("range:")),
    };
    let view = json!({"files":[{"file_id":"skip","name":"skip.txt","size":1},{"file_id":"f","name":"a.txt","size":3,"sha256":ABC_SHA}]});
    let (base, server) = fixture(vec![exchange("GET /rest/transfer/t", view), download]);
    let out = cli(&[
        "--server",
        &base,
        "--out",
        dir.path().to_str().unwrap(),
        "--file-id=f",
        "download",
        "t",
    ]);
    server.join().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("sha256 mismatch"));
    assert_eq!(
        std::fs::read(dir.path().join("a.txt.part")).unwrap(),
        b"bad"
    );
    assert!(!dir.path().join("a.txt").exists());
    assert!(!dir.path().join("skip.txt").exists());
}

#[test]
fn status_uses_gate_cookie_and_reports_http_errors() {
    let access = Exchange {
        request: "POST /access",
        status: "200 OK",
        headers: "Set-Cookie: sendwerk_access=fixture; Path=/\r\n",
        response: String::new(),
        check: |_, body| assert_eq!(body, b"code=example"),
    };
    let mut status = exchange(
        "GET /rest/transfer/t",
        json!({"error":"not_found","message":"missing"}),
    );
    status.status = "404 Not Found";
    status.check = |headers, _| assert!(headers.contains("cookie: sendwerk_access=fixture\r\n"));
    let (base, server) = fixture(vec![access, status]);
    let out = cli(&["--server", &base, "--access-code=example", "status", "t"]);
    server.join().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("404 Not Found not_found: missing"));
}

#[test]
fn cli_usage_errors_have_stable_exit_codes() {
    for (args, code, message) in [
        (vec!["--help"], 0, "Commands:"),
        (vec![], 2, "Commands:"),
        (vec!["--parallel=bad"], 2, "--parallel needs a number"),
        (vec!["--days=bad"], 2, "--days needs a number"),
        (vec!["--server"], 2, "--server needs a value"),
        (vec!["--unknown"], 2, "unknown option"),
        (vec!["unknown"], 1, "unknown command"),
        (
            vec!["verify-receipt", "receipt.json"],
            1,
            "requires --public-key",
        ),
        (vec!["verify-receipt"], 1, "needs a JSON file"),
        (vec!["status"], 1, "needs a transfer id"),
        (vec!["download"], 1, "needs a transfer id"),
        (vec!["upload"], 1, "needs at least one file"),
    ] {
        let out = cli(&args);
        assert_eq!(out.status.code(), Some(code), "{args:?}");
        assert!(
            format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
            .contains(message),
            "{args:?}"
        );
    }
}

#[test]
fn a_transient_chunk_error_is_retried_but_a_client_error_is_not() {
    let dir = Scratch::new();
    let path = dir.path().join("a.txt");
    std::fs::write(&path, b"abc").unwrap();
    let view = json!({"state":"uploading","files":[{"name":"a.txt","size":3,"file_id":"f","chunk_size":3,"chunks":1,"missing":[0]}]});
    let mut unavailable = exchange(
        "PUT /rest/transfer/t/file/f/chunk/0",
        json!({"error":"retry","message":"temporary failure"}),
    );
    unavailable.status = "503 Service Unavailable";
    unavailable.check = |_, body| assert_eq!(body, b"abc");
    let mut refused = exchange(
        "PUT /rest/transfer/t/file/f/chunk/0",
        json!({"error":"bad_chunk","message":"refused"}),
    );
    refused.status = "400 Bad Request";
    refused.check = |_, body| assert_eq!(body, b"abc");
    let (base, server) = fixture(vec![
        exchange("GET /rest/transfer/t", view.clone()),
        exchange("GET /rest/transfer/t", view),
        unavailable,
        refused,
    ]);
    let out = cli(&[
        "--server",
        &base,
        "--resume=t",
        "upload",
        path.to_str().unwrap(),
    ]);
    server.join().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&out.stderr)
            .contains("chunk 0: 400 Bad Request bad_chunk: refused")
    );
}

#[test]
fn completed_resume_skips_chunks_and_closed_resume_is_refused() {
    let dir = Scratch::new();
    let path = dir.path().join("a.txt");
    std::fs::write(&path, b"abc").unwrap();
    let view = json!({"state":"uploading","files":[{"name":"a.txt","size":3,"file_id":"f","chunk_size":3,"chunks":1,"missing":[]}]});
    let (base, server) = fixture(vec![
        exchange("GET /rest/transfer/t", view.clone()),
        exchange("GET /rest/transfer/t", view),
        exchange(
            "POST /rest/transfer/t/complete",
            json!({"state":"available"}),
        ),
    ]);
    let out = cli(&[
        "--server",
        &base,
        "--resume=t",
        "upload",
        path.to_str().unwrap(),
    ]);
    server.join().unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains(&format!("{base}/t/t")));
    assert!(String::from_utf8_lossy(&out.stderr).contains("all chunks present"));
    let (base, server) = fixture(vec![exchange(
        "GET /rest/transfer/t",
        json!({"state":"closed"}),
    )]);
    let out = cli(&[
        "--server",
        &base,
        "--resume=t",
        "upload",
        path.to_str().unwrap(),
    ]);
    server.join().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("not uploading any more"));
}

#[test]
fn refused_access_and_plain_text_errors_are_reported() {
    let (base, server) = fixture(vec![Exchange {
        request: "POST /access",
        status: "403 Forbidden",
        headers: "",
        response: "denied".into(),
        check: |_, _| {},
    }]);
    let out = cli(&["--server", &base, "--access-code=wrong", "status", "t"]);
    server.join().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("access code refused (403 Forbidden)"));
    let (base, server) = fixture(vec![Exchange {
        request: "GET /rest/transfer/t",
        status: "502 Bad Gateway",
        headers: "",
        response: "storage down".into(),
        check: |_, _| {},
    }]);
    let out = cli(&["--server", &base, "status", "t"]);
    server.join().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("502 Bad Gateway: storage down"));
    let (base, server) = fixture(vec![exchange(
        "GET /rest/transfer/t",
        json!({"state":"uploading"}),
    )]);
    let out = cli(&["--server", &base, "status", "t"]);
    server.join().unwrap();
    assert_eq!(success(out)["state"], "uploading");
}

#[test]
fn receipt_cli_requires_trusted_key_and_distinguishes_tampering() {
    use base64::Engine;
    use ring::rand::SystemRandom;
    use ring::signature::{Ed25519KeyPair, KeyPair};
    let dir = Scratch::new();
    let path = dir.path().join("receipt.json");
    let name = path.to_str().unwrap();
    let key = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
    let pair = Ed25519KeyPair::from_pkcs8(key.as_ref()).unwrap();
    let trusted: String = pair
        .public_key()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let receipt = json!({"transfer_id":"t"});
    let canonical = receipt.to_string();
    let signature =
        base64::engine::general_purpose::STANDARD.encode(pair.sign(canonical.as_bytes()).as_ref());
    let envelope = json!({"public_key":trusted,"receipt":receipt,"receipt_json":canonical,"signature":signature});
    std::fs::write(&path, envelope.to_string()).unwrap();
    let result = success(cli(&[
        "verify-receipt",
        name,
        "--public-key",
        &trusted,
        "--json",
    ]));
    assert_eq!(result["valid"], true);
    let out = cli(&["verify-receipt", name, "--public-key", &trusted]);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("Receipt valid."));
    let out = cli(&["verify-receipt", name, "--public-key", &"00".repeat(32)]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("untrusted key"));
    for (field, val, msg) in [
        ("public_key", json!("bad"), "not a valid Ed25519"),
        ("receipt", json!({}), "receipt and receipt_json differ"),
        ("signature", json!("bogus!"), "sendwerk-cli:"),
    ] {
        let mut tampered = envelope.clone();
        tampered[field] = val;
        std::fs::write(&path, tampered.to_string()).unwrap();
        let out = cli(&["verify-receipt", name, "--public-key", &trusted]);
        assert_eq!(out.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&out.stderr).contains(msg));
    }
}

#[test]
fn upload_refuses_missing_files_and_unusable_server_replies() {
    let dir = Scratch::new();
    let path = dir.path().join("a.txt");
    let missing = dir.path().join("missing.txt");
    let (base, server) = fixture(vec![]);
    for raw in [missing.as_path(), dir.path()] {
        let out = cli(&["--server", &base, "upload", raw.to_str().unwrap()]);
        assert_eq!(out.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&out.stderr).contains(raw.to_str().unwrap()));
    }
    server.join().unwrap();
    std::fs::write(&path, b"abc").unwrap();
    let create = || exchange("POST /rest/transfer", json!({"id":"t","files":[]}));
    for (steps, want) in [
        (
            vec![exchange("POST /rest/transfer", json!({}))],
            "no transfer id",
        ),
        (
            vec![create(), exchange("POST /rest/transfer/t/file", json!({}))],
            "no file_id",
        ),
        (
            vec![
                create(),
                exchange("POST /rest/transfer/t/file", json!({"file_id":"f"})),
            ],
            "no chunk_size",
        ),
        (
            vec![
                create(),
                exchange(
                    "POST /rest/transfer/t/file",
                    json!({"file_id":"f","chunk_size":4}),
                ),
            ],
            "no chunks",
        ),
    ] {
        let (base, server) = fixture(steps);
        let out = cli(&[
            &format!("--server={base}"),
            "upload",
            path.to_str().unwrap(),
        ]);
        server.join().unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&out.stderr).contains(want));
    }
}

#[test]
fn a_download_that_never_progresses_remains_partial() {
    let dir = Scratch::new();
    let mut exchanges = vec![exchange(
        "GET /rest/transfer/t",
        json!({"files":[{"file_id":"f","name":"example.txt","size":3}]}),
    )];
    for _ in 0..6 {
        exchanges.push(Exchange {
            request: "GET /download/t/f",
            status: "200 OK",
            headers: "",
            response: String::new(),
            check: |_, _| {},
        });
    }
    let (base, server) = fixture(exchanges);
    let out = cli(&[
        &format!("--server={base}"),
        "download",
        "t",
        "--out",
        dir.path().to_str().unwrap(),
    ]);
    server.join().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("server sent no more bytes at 0"));
    assert!(!dir.path().join("example.txt").exists());
    assert_eq!(
        std::fs::metadata(dir.path().join("example.txt.part"))
            .unwrap()
            .len(),
        0
    );
}
