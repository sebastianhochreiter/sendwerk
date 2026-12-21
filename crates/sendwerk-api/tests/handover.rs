//! HTTP tests for the verifiable handover: signed receipts, audit export,
//! per-recipient links and scoped API keys.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use sendwerk_api::{AppState, router, verify_receipt_envelope};
use sendwerk_db::Store;
use sendwerk_storage::FileSystemChunked;
use serde_json::{Value, json};
use std::sync::Arc;
use tower::ServiceExt;

async fn app() -> (axum::Router, std::path::PathBuf) {
    let (app, root, _) = app_with_db().await;
    (app, root)
}

async fn app_with_db() -> (axum::Router, std::path::PathBuf, Arc<Store>) {
    let database = std::env::temp_dir().join(format!("sendwerk-handover-{}", uuid::Uuid::new_v4()));
    let root = database.with_extension("chunks");
    let store = FileSystemChunked::new(&root).await.expect("store");
    let db = Arc::new(Store::open(&database).expect("db"));
    let state = AppState::new(
        Arc::new(store),
        Arc::clone(&db),
        None,
        sendwerk_core::chunk::DEFAULT_CHUNK_SIZE,
        None,
        false,
    );
    (router(state), root, db)
}

async fn send(app: &axum::Router, request: Request<Body>) -> (StatusCode, Value) {
    let response = app.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, value)
}

async fn send_text(
    app: &axum::Router,
    request: Request<Body>,
) -> (StatusCode, String, Option<String>) {
    let response = app.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let cookie = if response.headers().get_all("set-cookie").iter().count() > 0 {
        Some(
            response
                .headers()
                .get_all("set-cookie")
                .iter()
                .filter_map(|value| value.to_str().ok())
                .collect::<Vec<_>>()
                .join(", "),
        )
    } else {
        None
    };
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    (status, String::from_utf8_lossy(&bytes).to_string(), cookie)
}

fn post_json_auth(uri: &str, body: Value, header: (&str, String)) -> Request<Body> {
    Request::post(uri)
        .header("content-type", "application/json")
        .header(header.0, header.1)
        .body(Body::from(body.to_string()))
        .expect("request")
}

fn get(uri: &str, cookie: Option<&str>) -> Request<Body> {
    let mut builder = Request::get(uri);
    if let Some(cookie) = cookie {
        builder = builder.header("cookie", cookie);
    }
    builder.body(Body::empty()).expect("request")
}

async fn register(app: &axum::Router, email: &str) -> String {
    let body = format!(
        "name=Test&email={}&password=langespasswort1",
        email.replace('@', "%40")
    );
    let request = Request::post("/auth/register")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from(body))
        .expect("request");
    let (status, _, cookie) = send_text(app, request).await;
    assert_eq!(status, StatusCode::SEE_OTHER, "register {email}");
    let cookie = cookie.expect("session cookie");
    cookie
        .split(',')
        .next()
        .unwrap_or(&cookie)
        .split(';')
        .next()
        .expect("pair")
        .to_string()
}

async fn create_complete(
    app: &axum::Router,
    cookie: &str,
    recipients: &[&str],
    content: &[u8],
) -> (String, String) {
    create_complete_with_password(app, cookie, recipients, content, None).await
}

async fn create_complete_with_password(
    app: &axum::Router,
    cookie: &str,
    recipients: &[&str],
    content: &[u8],
    password: Option<&str>,
) -> (String, String) {
    let (status, transfer) = send(
        app,
        Request::post("/rest/transfer")
            .header("content-type", "application/json")
            .header("cookie", cookie)
            .body(Body::from(
                json!({ "validity_days": 1, "recipients": recipients, "password": password })
                    .to_string(),
            ))
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let id = transfer["id"].as_str().expect("id").to_string();
    let (status, file) = send(
        app,
        Request::post(format!("/rest/transfer/{id}/file"))
            .header("content-type", "application/json")
            .header("cookie", cookie)
            .body(Body::from(
                json!({ "name": "vertrag.pdf", "size": content.len(), "chunk_size": content.len() })
                    .to_string(),
            ))
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let file_id = file["file_id"].as_str().expect("file").to_string();
    let (status, _) = send(
        app,
        Request::put(format!("/rest/transfer/{id}/file/{file_id}/chunk/0"))
            .header("cookie", cookie)
            .body(Body::from(content.to_vec()))
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let digest = sendwerk_core::sha256_hex(content);
    let (status, _) = send(
        app,
        Request::post(format!("/rest/transfer/{id}/complete"))
            .header("content-type", "application/json")
            .header("cookie", cookie)
            .body(Body::from(
                json!({ "sha256": { &file_id: digest } }).to_string(),
            ))
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    (id, file_id)
}

#[tokio::test]
async fn the_receipt_is_signed_and_names_files_hashes_recipients_and_scan() {
    let (app, root) = app().await;
    let owner = register(&app, "owner@example.at").await;
    let content = b"exact bytes of the contract";
    let (id, _) = create_complete(&app, &owner, &[], content).await;

    let response = app
        .clone()
        .oneshot(get(&format!("/t/{id}/receipt.json"), None))
        .await
        .expect("receipt");
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let text = String::from_utf8(bytes.to_vec()).expect("utf8");
    let verified = verify_receipt_envelope(&text).expect("valid signature");
    assert_eq!(verified["transfer_id"], id);
    assert_eq!(verified["files"][0]["name"], "vertrag.pdf");
    assert_eq!(verified["files"][0]["size"], content.len());
    assert_eq!(
        verified["files"][0]["sha256"],
        sendwerk_core::sha256_hex(content)
    );
    assert_eq!(verified["recipient_count"], 0);
    assert!(verified.get("sender").is_none());
    assert_eq!(verified["scan"], "not_configured");
    assert_eq!(verified["profile"], "standard");

    // A changed receipt no longer verifies.
    let tampered = text.replace("vertrag.pdf", "vertrag2.pdf");
    assert!(
        verify_receipt_envelope(&tampered).is_err(),
        "a changed receipt must not verify"
    );

    // The verify page reports the valid signature.
    let (status, body, _) = send_text(&app, get(&format!("/verify/{id}"), None)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Signatur gültig") || body.contains("Signature valid"));

    tokio::fs::remove_dir_all(&root).await.ok();
}

#[tokio::test]
async fn recipient_links_are_individual_revocable_limited_and_audited() {
    let (app, root) = app().await;
    let owner = register(&app, "owner@example.at").await;
    let content = b"hello recipient";
    let (id, file_id) =
        create_complete(&app, &owner, &["a@example.at", "b@example.at"], content).await;

    let (status, recipients) = send(
        &app,
        get(&format!("/rest/transfer/{id}/recipients"), Some(&owner)),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let list = recipients["recipients"].as_array().expect("array");
    assert_eq!(list.len(), 2);
    let token_a = list[0]["token"].as_str().expect("token a").to_string();
    let token_b = list[1]["token"].as_str().expect("token b").to_string();
    assert_ne!(token_a, token_b, "each recipient has an own token");

    // A bare UUID is not a recipient capability.
    for path in [
        format!("/t/{id}/"),
        format!("/t/{id}/receipt.json"),
        format!("/verify/{id}"),
        format!("/download/{id}/{file_id}"),
        format!("/t/{id}/view/{file_id}"),
    ] {
        let response = app
            .clone()
            .oneshot(get(&path, None))
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
    }
    let redirect = app
        .clone()
        .oneshot(get(&format!("/t/{id}?g={token_a}"), None))
        .await
        .expect("redirect");
    assert_eq!(redirect.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(
        redirect.headers()["location"],
        format!("/t/{id}/?g={token_a}")
    );

    // Recipient opens the individual link; the page exchanges the token for a cookie.
    let (status, _, cookie) = send_text(&app, get(&format!("/t/{id}/?g={token_a}"), None)).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let cookie = cookie.expect("grant cookie");
    let at = cookie
        .find("sendwerk_grant=")
        .expect("grant cookie in headers");
    let grant_cookie = cookie[at..].split(';').next().expect("pair").to_string();

    let (status, _, _) = send_text(
        &app,
        get(&format!("/t/{id}/receipt.json"), Some(&grant_cookie)),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // First download from a counts against a.
    let (status, _, _) = send_text(
        &app,
        get(&format!("/download/{id}/{file_id}"), Some(&grant_cookie)),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (_, recipients) = send(
        &app,
        get(&format!("/rest/transfer/{id}/recipients"), Some(&owner)),
    )
    .await;
    assert_eq!(recipients["recipients"][0]["downloads"], 1);
    assert_eq!(recipients["recipients"][1]["downloads"], 0);

    // Revoke a; the same cookie answers 410 from now on.
    let (status, _, _) = send_text(
        &app,
        Request::post(format!("/my/{id}/recipients/a@example.at/revoke"))
            .header("cookie", &owner)
            .body(Body::empty())
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let response = app
        .clone()
        .oneshot(get(
            &format!("/download/{id}/{file_id}"),
            Some(&grant_cookie),
        ))
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::GONE);
    let (status, _, _) = send_text(
        &app,
        get(&format!("/t/{id}/receipt.json"), Some(&grant_cookie)),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // b gets its own budget of one download.
    let (status, body) = send(
        &app,
        Request::post(format!("/rest/transfer/{id}/recipients/b@example.at/limit"))
            .header("content-type", "application/json")
            .header("cookie", &owner)
            .body(Body::from(json!({ "max_downloads": 1 }).to_string()))
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, _, cookie_b) = send_text(&app, get(&format!("/t/{id}/?g={token_b}"), None)).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let cookie_b = cookie_b.expect("cookie b");
    let at = cookie_b.find("sendwerk_grant=").expect("grant cookie b");
    let grant_b = cookie_b[at..].split(';').next().expect("pair").to_string();
    let (status, _, _) = send_text(
        &app,
        get(&format!("/t/{id}/view/{file_id}"), Some(&grant_b)),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, _) = send_text(
        &app,
        get(&format!("/download/{id}/{file_id}"), Some(&grant_b)),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = send(
        &app,
        get(&format!("/download/{id}/{file_id}"), Some(&grant_b)),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"], "recipient_download_limit");

    // Audit export names recipient, file and time.
    let (status, csv, _) = send_text(&app, get(&format!("/my/{id}/audit.csv"), Some(&owner))).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        csv.starts_with("time_vienna,time_utc,transfer_id,kind,actor"),
        "{csv}"
    );
    assert!(csv.contains("file.download_started"), "{csv}");
    assert!(csv.contains("a@example.at"), "{csv}");
    assert!(csv.contains("b@example.at"), "{csv}");
    assert!(csv.contains("vertrag.pdf"), "{csv}");
    assert!(csv.contains("recipient.revoked"), "{csv}");
    assert!(csv.contains("recipient.limit"), "{csv}");

    let (status, audit_json) = send(
        &app,
        get(&format!("/my/{id}/audit?format=json"), Some(&owner)),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let entries = audit_json.as_array().expect("array");
    assert!(entries.len() >= 4, "{audit_json}");

    // The signed receipt is the immutable snapshot taken at completion: it
    // names both recipients with their own tokens, while later downloads and
    // revocations live in the audit trail exported above.
    let (status, receipt) = send(
        &app,
        get(&format!("/rest/transfer/{id}/receipt"), Some(&owner)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{receipt}");
    let verified = verify_receipt_envelope(&receipt.to_string()).expect("signature");
    assert_eq!(verified["recipient_count"], 2);
    assert!(verified.get("recipients").is_none());
    assert!(verified.get("sender").is_none());
    assert_eq!(verified["downloads_total"], 0);

    tokio::fs::remove_dir_all(&root).await.ok();
}

#[tokio::test]
async fn password_and_recipient_grant_are_both_required() {
    let (app, root) = app().await;
    let owner = register(&app, "owner@example.at").await;
    let (id, file_id) = create_complete_with_password(
        &app,
        &owner,
        &["a@example.at"],
        b"protected",
        Some("secret-password"),
    )
    .await;
    let (_, info) = send(
        &app,
        get(&format!("/rest/transfer/{id}/recipients"), Some(&owner)),
    )
    .await;
    let token = info["recipients"][0]["token"].as_str().expect("token");
    let (status, _, cookie) = send_text(&app, get(&format!("/t/{id}/?g={token}"), None)).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let cookie = cookie.expect("cookie");
    let grant = cookie.split(';').next().expect("pair");
    let file = format!("/download/{id}/{file_id}");
    assert_eq!(
        send_text(&app, get(&file, Some(grant))).await.0,
        StatusCode::UNAUTHORIZED
    );
    let (status, _, password) = send_text(
        &app,
        Request::post(format!("/t/{id}/unlock"))
            .header("content-type", "application/x-www-form-urlencoded")
            .header("cookie", grant)
            .body(Body::from("password=secret-password"))
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let password = password.expect("password cookie");
    let password = password.split(';').next().expect("pair");
    assert_eq!(
        send_text(&app, get(&file, Some(password))).await.0,
        StatusCode::UNAUTHORIZED
    );
    let both = format!("{grant}; {password}");
    assert_eq!(
        send_text(&app, get(&file, Some(&both))).await.0,
        StatusCode::OK
    );
    tokio::fs::remove_dir_all(&root).await.ok();
}

#[tokio::test]
async fn api_keys_carry_scopes_and_stop_working_after_revocation() {
    let (app, root) = app().await;
    let owner = register(&app, "owner@example.at").await;

    // Create a key with create/write/read through the account form.
    let (status, page, _) = send_text(
        &app,
        Request::post("/apikeys")
            .header("content-type", "application/x-www-form-urlencoded")
            .header("cookie", &owner)
            .body(Body::from(
                "name=ci&days=30&scope=transfer%3Acreate&scope=transfer%3Awrite&scope=transfer%3Aread",
            ))
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let start = page.find("swk_").expect("secret on page");
    let secret: String = page[start..].chars().take(68).collect();
    assert_eq!(secret.len(), 68);
    assert!(secret[4..].chars().all(|c| c.is_ascii_hexdigit()));

    // Bearer alone authenticates the REST call without session or access code.
    let bearer = ("authorization", format!("Bearer {secret}"));
    let (status, transfer) = send(
        &app,
        post_json_auth(
            "/rest/transfer",
            json!({ "validity_days": 1 }),
            bearer.clone(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{transfer}");
    let id = transfer["id"].as_str().expect("id").to_string();
    let (status, file) = send(
        &app,
        post_json_auth(
            &format!("/rest/transfer/{id}/file"),
            json!({ "name": "backup.bin", "size": 4, "chunk_size": 4 }),
            bearer.clone(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{file}");
    let file_id = file["file_id"].as_str().expect("file_id").to_string();
    let (status, _) = send(
        &app,
        Request::put(format!("/rest/transfer/{id}/file/{file_id}/chunk/0"))
            .header("authorization", bearer.1.clone())
            .body(Body::from(b"data".to_vec()))
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let digest = sendwerk_core::sha256_hex(b"data");
    let (status, _) = send(
        &app,
        post_json_auth(
            &format!("/rest/transfer/{id}/complete"),
            json!({ "sha256": { &file_id: digest } }),
            bearer.clone(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // The key has read but not audit:read.
    let request = Request::get(format!("/rest/transfer/{id}/audit"))
        .header("authorization", bearer.1.clone())
        .body(Body::empty())
        .expect("request");
    let response = app.clone().oneshot(request).await.expect("response");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    let request = Request::get(format!("/rest/transfer/{id}/recipients"))
        .header("authorization", bearer.1.clone())
        .body(Body::empty())
        .expect("request");
    let response = app.clone().oneshot(request).await.expect("response");
    assert_eq!(response.status(), StatusCode::OK);

    // A read-only key may not create a transfer.
    let (status, page, _) = send_text(
        &app,
        Request::post("/apikeys")
            .header("content-type", "application/x-www-form-urlencoded")
            .header("cookie", &owner)
            .body(Body::from("name=readonly&days=30&scope=transfer%3Aread"))
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let start = page.find("swk_").expect("secret");
    let read_secret: String = page[start..].chars().take(68).collect();
    let (status, _) = send(
        &app,
        post_json_auth(
            "/rest/transfer",
            json!({ "validity_days": 1 }),
            ("authorization", format!("Bearer {read_secret}")),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // A key must never gain access to another account's transfer.
    let other = register(&app, "other@example.at").await;
    let (other_id, _) = create_complete(&app, &other, &[], b"private").await;
    let (status, _) = send(
        &app,
        Request::get(format!("/rest/transfer/{other_id}"))
            .header("authorization", bearer.1.clone())
            .body(Body::empty())
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // A read-only key cannot mint another credential through a browser route.
    let response = app
        .clone()
        .oneshot(
            Request::post("/apikeys")
                .header("authorization", format!("Bearer {read_secret}"))
                .body(Body::from("name=escalated&scope=admin"))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    // Revoke the first key through the account page and prove it stops working.
    let (_, my, _) = send_text(&app, get("/my", Some(&owner))).await;
    let mut ids: Vec<String> = Vec::new();
    let mut rest = my.as_str();
    while let Some(start) = rest.find("/apikeys/") {
        rest = &rest[start + "/apikeys/".len()..];
        if let Some(end) = rest.find("/revoke") {
            ids.push(rest[..end].to_string());
            rest = &rest[end + "/revoke".len()..];
        }
    }
    assert_eq!(ids.len(), 2, "two revoke forms expected: {ids:?}");
    for key_id in &ids {
        let (status, _, _) = send_text(
            &app,
            Request::post(format!("/apikeys/{key_id}/revoke"))
                .header("cookie", &owner)
                .body(Body::empty())
                .expect("request"),
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
    }

    let request = Request::get("/rest/transfers")
        .header("authorization", bearer.1.clone())
        .body(Body::empty())
        .expect("request");
    let response = app.clone().oneshot(request).await.expect("response");
    assert!(
        matches!(
            response.status(),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
        ),
        "revoked key answered {}",
        response.status()
    );

    tokio::fs::remove_dir_all(&root).await.ok();
}

#[tokio::test]
async fn management_routes_refuse_strangers_and_audit_recipient_changes() {
    let (app, root, db) = app_with_db().await;
    let owner = register(&app, "manage@example.org").await;
    let outsider = register(&app, "outsider@example.org").await;
    let (id, _) = create_complete(&app, &owner, &["reader@example.org"], b"data").await;
    let missing = uuid::Uuid::new_v4().to_string();
    for path in [
        format!("/my/{id}/receipt.json"),
        format!("/my/{id}/audit.csv"),
        format!("/rest/transfer/{id}/audit"),
        format!("/rest/transfer/{id}/receipt"),
        format!("/rest/transfer/{id}/recipients"),
    ] {
        assert_eq!(
            send_text(&app, get(&path, None)).await.0,
            StatusCode::UNAUTHORIZED,
            "{path}"
        );
        assert_eq!(
            send_text(&app, get(&path, Some(&outsider))).await.0,
            StatusCode::FORBIDDEN,
            "{path}"
        );
        assert_eq!(
            send_text(&app, get(&path, Some(&owner))).await.0,
            StatusCode::OK,
            "{path}"
        );
        assert_eq!(
            send_text(&app, get(&path.replace(&id, &missing), Some(&owner)))
                .await
                .0,
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }
    let (status, csv, _) = send_text(
        &app,
        get(
            &format!("/rest/transfer/{id}/audit?format=csv"),
            Some(&owner),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(csv.contains("transfer.completed"));
    assert_eq!(
        send_text(&app, get(&format!("/verify/{missing}"), None))
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        send_text(&app, get(&format!("/t/{missing}/receipt.json"), None))
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    let browser_limit = format!("/my/{id}/recipients/reader@example.org/limit");
    let set_limit = |cookie: &str| {
        Request::post(&browser_limit)
            .header("cookie", cookie)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from("max_downloads=2"))
            .unwrap()
    };
    for (cookie, flash) in [
        ("", "/login"),
        (&outsider, "denied"),
        (&owner, "recipient_limit"),
    ] {
        let response = app.clone().oneshot(set_limit(cookie)).await.unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert!(
            response.headers()["location"]
                .to_str()
                .unwrap()
                .contains(flash)
        );
    }
    let revoke = format!("/rest/transfer/{id}/recipients/reader@example.org/revoke");
    for (cookie, status) in [
        ("", StatusCode::UNAUTHORIZED),
        (&outsider, StatusCode::FORBIDDEN),
        (&owner, StatusCode::OK),
    ] {
        assert_eq!(
            send(
                &app,
                post_json_auth(&revoke, json!({}), ("cookie", cookie.to_string()))
            )
            .await
            .0,
            status
        );
    }
    let (_, recipients) = send(
        &app,
        get(&format!("/rest/transfer/{id}/recipients"), Some(&owner)),
    )
    .await;
    assert_eq!(recipients["recipients"][0]["max_downloads"], 2);
    assert_eq!(recipients["recipients"][0]["revoked"], true);
    let (status, audit) = send(
        &app,
        get(&format!("/rest/transfer/{id}/audit"), Some(&owner)),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let entries = audit.as_array().unwrap();
    assert_eq!(
        entries
            .iter()
            .filter(|e| e["kind"] == "recipient.limit")
            .count(),
        1
    );
    assert_eq!(
        entries
            .iter()
            .filter(|e| e["kind"] == "recipient.revoked")
            .count(),
        1
    );
    assert_eq!(
        send_text(&app, get("/admin/audit.csv", None)).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        send_text(&app, get("/admin/audit.csv", Some(&outsider)))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let mut admin = db.user_by_email("manage@example.org").unwrap().unwrap();
    admin.admin = true;
    db.upsert_user(&admin).unwrap();
    let (status, csv, _) = send_text(&app, get("/admin/audit.csv", Some(&owner))).await;
    assert_eq!(status, StatusCode::OK);
    assert!(csv.contains(&id));
    tokio::fs::remove_dir_all(&root).await.ok();
}
