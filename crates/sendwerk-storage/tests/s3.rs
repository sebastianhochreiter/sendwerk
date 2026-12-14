//! The S3 backend against a small fake of the S3 API, running in this process.
//! It answers like a bucket does: objects in a map, listings in pages, errors as
//! XML with a status. That is enough to see what the backend sends and how it
//! reads what comes back, without a bucket and without a network.

use sendwerk_core::{FileId, TransferId};
use sendwerk_storage::{ChunkStore, S3Chunked, S3Config, StoreError};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[derive(Debug, Clone)]
struct Seen {
    method: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

#[derive(Default)]
struct Bucket {
    objects: BTreeMap<String, Vec<u8>>,
    seen: Vec<Seen>,
    /// A status to answer every request with, to play a bucket that refuses us.
    refuse: Option<u16>,
}

struct Fake {
    endpoint: String,
    bucket: Arc<Mutex<Bucket>>,
}

/// `page` is how many keys one listing returns, so the tests can make a
/// transfer span several pages without a thousand objects.
async fn fake(page: usize) -> Fake {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let endpoint = format!("http://{}", listener.local_addr().expect("addr"));
    let bucket = Arc::new(Mutex::new(Bucket::default()));
    let shared = Arc::clone(&bucket);
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let bucket = Arc::clone(&shared);
            tokio::spawn(async move {
                let _ = answer(stream, bucket, page).await;
            });
        }
    });
    Fake { endpoint, bucket }
}

fn decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%'
            && at + 2 < bytes.len()
            && let Ok(byte) = u8::from_str_radix(&value[at + 1..at + 3], 16)
        {
            out.push(byte);
            at += 3;
        } else {
            out.push(bytes[at]);
            at += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

async fn answer(
    mut stream: TcpStream,
    bucket: Arc<Mutex<Bucket>>,
    page: usize,
) -> std::io::Result<()> {
    let mut raw = Vec::new();
    let mut buffer = [0u8; 8192];
    let head_end = loop {
        let n = stream.read(&mut buffer).await?;
        if n == 0 {
            return Ok(());
        }
        raw.extend_from_slice(&buffer[..n]);
        if let Some(at) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break at + 4;
        }
    };
    let head = String::from_utf8_lossy(&raw[..head_end]).into_owned();
    let mut lines = head.lines();
    let request_line = lines.next().unwrap_or_default().to_string();
    let mut parts = request_line.split(' ');
    let method = parts.next().unwrap_or_default().to_string();
    let target = parts.next().unwrap_or_default().to_string();
    let headers: HashMap<String, String> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
        .collect();
    let length: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    while raw.len() < head_end + length {
        let n = stream.read(&mut buffer).await?;
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buffer[..n]);
    }
    let body = raw[head_end..].to_vec();

    let (path, query) = target.split_once('?').unwrap_or((target.as_str(), ""));
    let key = decode(
        path.trim_start_matches('/')
            .split_once('/')
            .map_or("", |(_, k)| k),
    );
    let params: HashMap<String, String> = query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (k.to_string(), decode(v))
        })
        .collect();

    let (status, payload, extra) = {
        let mut bucket = bucket.lock().expect("bucket");
        bucket.seen.push(Seen {
            method: method.clone(),
            headers: headers.clone(),
            body: body.clone(),
        });
        if let Some(status) = bucket.refuse {
            (
                status,
                b"<Error><Code>AccessDenied</Code></Error>".to_vec(),
                String::new(),
            )
        } else {
            match method.as_str() {
                "PUT" => {
                    bucket.objects.insert(key, body);
                    (200, Vec::new(), String::new())
                }
                "GET" if key.is_empty() => {
                    let prefix = params.get("prefix").cloned().unwrap_or_default();
                    let after = params.get("continuation-token").cloned();
                    let keys: Vec<(&String, &Vec<u8>)> = bucket
                        .objects
                        .iter()
                        .filter(|(k, _)| k.starts_with(&prefix))
                        .filter(|(k, _)| after.as_ref().is_none_or(|a| k.as_str() > a.as_str()))
                        .collect();
                    let truncated = keys.len() > page;
                    let shown = &keys[..keys.len().min(page)];
                    let mut xml = String::from("<ListBucketResult>");
                    for (k, v) in shown {
                        xml.push_str(&format!(
                            "<Contents><Key>{k}</Key><Size>{}</Size></Contents>",
                            v.len()
                        ));
                    }
                    if truncated {
                        let last = shown.last().map(|(k, _)| (*k).clone()).unwrap_or_default();
                        xml.push_str(&format!(
                            "<IsTruncated>true</IsTruncated>\
                             <NextContinuationToken>{last}</NextContinuationToken>"
                        ));
                    } else {
                        xml.push_str("<IsTruncated>false</IsTruncated>");
                    }
                    xml.push_str("</ListBucketResult>");
                    (200, xml.into_bytes(), String::new())
                }
                "GET" => match bucket.objects.get(&key) {
                    Some(data) => (200, data.clone(), String::new()),
                    None => (
                        404,
                        b"<Error><Code>NoSuchKey</Code></Error>".to_vec(),
                        String::new(),
                    ),
                },
                "HEAD" => match bucket.objects.get(&key) {
                    Some(data) => (
                        200,
                        Vec::new(),
                        format!("Content-Length: {}\r\n", data.len()),
                    ),
                    None => (404, Vec::new(), String::new()),
                },
                "DELETE" => {
                    bucket.objects.remove(&key);
                    (204, Vec::new(), String::new())
                }
                _ => (405, Vec::new(), String::new()),
            }
        }
    };
    let content_length = if method == "HEAD" && extra.is_empty() {
        String::new()
    } else if method == "HEAD" {
        extra
    } else {
        format!("Content-Length: {}\r\n", payload.len())
    };
    let head = format!("HTTP/1.1 {status} X\r\n{content_length}Connection: close\r\n\r\n");
    stream.write_all(head.as_bytes()).await?;
    if method != "HEAD" {
        stream.write_all(&payload).await?;
    }
    stream.shutdown().await
}

fn config(endpoint: &str, prefix: &str) -> S3Config {
    S3Config {
        endpoint: endpoint.to_string(),
        region: "eu-central-1".into(),
        bucket: "chunks".into(),
        access_key: "AKIATEST".into(),
        secret_key: "secret".into(),
        prefix: prefix.to_string(),
    }
}

#[tokio::test]
async fn a_chunk_goes_in_and_comes_out_signed() {
    let fake = fake(1000).await;
    let store = S3Chunked::new(config(&fake.endpoint, ""));
    let (transfer, file) = (TransferId::new(), FileId::new());

    store
        .put_chunk(transfer, file, 0, b"hello")
        .await
        .expect("put");
    assert_eq!(
        store.get_chunk(transfer, file, 0).await.expect("get"),
        b"hello"
    );
    assert_eq!(store.chunk_len(transfer, file, 0).await.expect("len"), 5);

    let bucket = fake.bucket.lock().expect("bucket");
    let put = bucket
        .seen
        .iter()
        .find(|s| s.method == "PUT")
        .expect("a PUT");
    let authorization = &put.headers["authorization"];
    assert!(
        authorization.starts_with("AWS4-HMAC-SHA256 Credential=AKIATEST/"),
        "{authorization}"
    );
    assert!(authorization.contains("/eu-central-1/s3/aws4_request"));
    assert!(authorization.contains("SignedHeaders=host;x-amz-content-sha256;x-amz-date"));
    let signature = authorization
        .rsplit("Signature=")
        .next()
        .expect("signature");
    assert_eq!(signature.len(), 64);
    assert!(signature.chars().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(
        put.headers["x-amz-content-sha256"],
        Sha256::digest(&put.body)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>(),
        "the payload hash is the hash of what was sent"
    );
    assert_eq!(put.headers["x-amz-date"].len(), 16);
}

#[tokio::test]
async fn a_missing_chunk_is_not_found_and_a_refusing_bucket_is_an_s3_error() {
    let fake = fake(1000).await;
    let store = S3Chunked::new(config(&fake.endpoint, ""));
    let (transfer, file) = (TransferId::new(), FileId::new());

    assert!(matches!(
        store.get_chunk(transfer, file, 3).await,
        Err(StoreError::NotFound { index: 3, .. })
    ));
    assert!(matches!(
        store.chunk_len(transfer, file, 3).await,
        Err(StoreError::NotFound { .. })
    ));

    fake.bucket.lock().expect("bucket").refuse = Some(403);
    match store.put_chunk(transfer, file, 0, b"x").await {
        Err(StoreError::S3 { status, message }) => {
            assert_eq!(status, 403);
            assert!(message.contains("AccessDenied"));
        }
        other => panic!("expected an S3 error, got {other:?}"),
    }
    assert!(store.delete_transfer(transfer).await.is_err());
}

/// More chunks than one listing page holds. A listing that stops after the first
/// page leaves the rest in the bucket for ever and under-reports the size.
#[tokio::test]
async fn a_transfer_larger_than_one_listing_page_is_removed_completely() {
    let fake = fake(2).await;
    let store = S3Chunked::new(config(&fake.endpoint, ""));
    let (transfer, other) = (TransferId::new(), TransferId::new());
    let file = FileId::new();

    for index in 0..7 {
        store
            .put_chunk(transfer, file, index, b"abc")
            .await
            .expect("put");
    }
    store
        .put_chunk(other, file, 0, b"keep")
        .await
        .expect("put other");

    assert_eq!(store.transfer_bytes(transfer).await.expect("bytes"), 21);

    store.delete_transfer(transfer).await.expect("delete");
    assert_eq!(store.transfer_bytes(transfer).await.expect("bytes"), 0);
    assert_eq!(
        store.get_chunk(other, file, 0).await.expect("other"),
        b"keep",
        "another transfer's chunks are not touched"
    );
    assert_eq!(fake.bucket.lock().expect("bucket").objects.len(), 1);
}

/// A prefix and keys with characters that need escaping travel and come back.
#[tokio::test]
async fn a_prefix_with_awkward_characters_still_signs_and_finds_its_chunks() {
    let fake = fake(1000).await;
    let store = S3Chunked::new(config(&fake.endpoint, "my files/ü+x/"));
    let (transfer, file) = (TransferId::new(), FileId::new());

    store
        .put_chunk(transfer, file, 1, b"zwei")
        .await
        .expect("put");
    assert_eq!(
        store.get_chunk(transfer, file, 1).await.expect("get"),
        b"zwei"
    );
    assert_eq!(store.transfer_bytes(transfer).await.expect("bytes"), 4);
    store.delete_transfer(transfer).await.expect("delete");
    assert!(fake.bucket.lock().expect("bucket").objects.is_empty());
}
