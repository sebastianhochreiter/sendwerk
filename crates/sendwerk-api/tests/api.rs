//! End to end tests over the HTTP surface, using the same requests a client
//! would send. The interesting case is the second test: completion is asked for
//! while a chunk is still missing, and the transfer has to stay uploadable
//! afterwards instead of ending up in a dead state.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use sendwerk_api::{AppState, router};
use sendwerk_db::Store;
use sendwerk_storage::FileSystemChunked;
use serde_json::{Value, json};
use std::sync::Arc;
use tower::ServiceExt;

async fn app_at(database: &std::path::Path) -> (axum::Router, std::path::PathBuf) {
    let root = database.with_extension("chunks");
    let store = FileSystemChunked::new(&root).await.expect("store");
    let db = Arc::new(Store::open(database).expect("db"));
    let state = AppState::new(
        Arc::new(store),
        db,
        None,
        sendwerk_core::chunk::DEFAULT_CHUNK_SIZE,
        None,
        false,
    );
    (router(state), root)
}

/// The landing page posts `?lang=en` from its English version. Every sentence
/// the newsletter hands back has to follow that, including the ones in error
/// cases that never reach the mail server.
#[tokio::test]
async fn the_newsletter_answers_in_the_language_of_the_link() {
    let (app, root) = app().await;

    let (status, body) = send(
        &app,
        post_json("/news/subscribe?lang=en", json!({ "email": "nope" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["message"], "Please enter a valid email address.");

    let (status, body) = send(
        &app,
        post_json("/news/subscribe", json!({ "email": "nope" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body["message"],
        "Bitte geben Sie eine gültige E-Mail-Adresse an."
    );

    std::fs::remove_dir_all(root).ok();
}

/// The page behind the confirmation link has no stored language, it takes it
/// from the link the mail carried.
#[tokio::test]
async fn the_confirm_page_follows_the_language_in_the_link() {
    let (app, root) = app().await;

    for (body, want_lang, want_title) in [
        ("t=unbekannt&lang=en", "en", "Unknown link"),
        ("t=unbekannt", "de", "Unbekannter Link"),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::post("/news/confirm")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(body))
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        let page = String::from_utf8(bytes.to_vec()).expect("utf8");
        assert!(
            page.contains(&format!(r#"<html lang="{want_lang}">"#)),
            "wrong lang attribute in {page}"
        );
        assert!(page.contains(want_title), "missing title in {page}");
        assert!(
            page.contains("href=\"/\""),
            "the home link should fall back to / without a base url: {page}"
        );
    }

    std::fs::remove_dir_all(root).ok();
}

async fn app() -> (axum::Router, std::path::PathBuf) {
    let database = std::env::temp_dir().join(format!("sendwerk-api-{}", uuid::Uuid::new_v4()));
    app_at(&database).await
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

fn post_json(uri: &str, body: Value) -> Request<Body> {
    Request::post(uri)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .expect("request")
}

fn put_bytes(uri: &str, body: &[u8]) -> Request<Body> {
    Request::put(uri)
        .body(Body::from(body.to_vec()))
        .expect("request")
}

#[tokio::test]
async fn a_transfer_becomes_available_after_every_chunk() {
    let (app, root) = app().await;

    let (status, transfer) = send(&app, post_json("/rest/transfer", json!({}))).await;
    assert_eq!(status, StatusCode::OK);
    let id = transfer["id"].as_str().expect("id").to_string();
    assert_eq!(transfer["state"], "uploading");

    let (status, file) = send(
        &app,
        post_json(
            &format!("/rest/transfer/{id}/file"),
            json!({ "name": "report.txt", "size": 10, "chunk_size": 4 }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(file["chunks"], 3);
    let file_id = file["file_id"].as_str().expect("file").to_string();

    for (index, bytes) in [
        (0, b"abcd".as_slice()),
        (1, b"efgh".as_slice()),
        (2, b"ij".as_slice()),
    ] {
        let (status, _) = send(
            &app,
            put_bytes(
                &format!("/rest/transfer/{id}/file/{file_id}/chunk/{index}"),
                bytes,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "chunk {index}");
    }

    let (status, view) = send(
        &app,
        post_json(&format!("/rest/transfer/{id}/complete"), json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(view["state"], "available");

    let response = app
        .clone()
        .oneshot(
            Request::get(format!("/download/{id}/{file_id}"))
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("download");
    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    assert_eq!(&body[..], b"abcdefghij");

    tokio::fs::remove_dir_all(&root).await.ok();
}

#[tokio::test]
async fn a_premature_complete_answers_409_and_keeps_the_transfer_uploadable() {
    let (app, root) = app().await;

    let (_, transfer) = send(&app, post_json("/rest/transfer", json!({}))).await;
    let id = transfer["id"].as_str().expect("id").to_string();

    let (_, file) = send(
        &app,
        post_json(
            &format!("/rest/transfer/{id}/file"),
            json!({ "name": "big.bin", "size": 10, "chunk_size": 4 }),
        ),
    )
    .await;
    let file_id = file["file_id"].as_str().expect("file").to_string();

    send(
        &app,
        put_bytes(
            &format!("/rest/transfer/{id}/file/{file_id}/chunk/0"),
            b"abcd",
        ),
    )
    .await;

    let (status, body) = send(
        &app,
        post_json(&format!("/rest/transfer/{id}/complete"), json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"], "transfer_files_incomplete");
    assert_eq!(body["pending_files"][0].as_str().expect("pending"), file_id);

    let (_, view) = send(
        &app,
        Request::get(format!("/rest/transfer/{id}"))
            .body(Body::empty())
            .expect("request"),
    )
    .await;
    assert_eq!(view["state"], "uploading");
    assert_eq!(view["files"][0]["missing"], json!([1, 2]));

    send(
        &app,
        put_bytes(
            &format!("/rest/transfer/{id}/file/{file_id}/chunk/1"),
            b"efgh",
        ),
    )
    .await;
    send(
        &app,
        put_bytes(
            &format!("/rest/transfer/{id}/file/{file_id}/chunk/2"),
            b"ij",
        ),
    )
    .await;

    let (status, view) = send(
        &app,
        post_json(&format!("/rest/transfer/{id}/complete"), json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "second attempt succeeds");
    assert_eq!(view["state"], "available");

    tokio::fs::remove_dir_all(&root).await.ok();
}

#[tokio::test]
async fn a_chunk_of_the_default_size_gets_through_the_body_limit() {
    // axum refuses bodies over 2 MB unless the limit is raised, and the default
    // chunk size is 5 MB. The grid and the body limit have to agree, otherwise
    // every upload past two megabytes dies as 413 while the API still hands out
    // five megabyte chunks.
    let (app, root) = app().await;
    let (_, transfer) = send(&app, post_json("/rest/transfer", json!({}))).await;
    let id = transfer["id"].as_str().expect("id").to_string();
    let (_, file) = send(
        &app,
        post_json(
            &format!("/rest/transfer/{id}/file"),
            json!({ "name": "big.bin", "size": 2 * sendwerk_core::chunk::DEFAULT_CHUNK_SIZE }),
        ),
    )
    .await;
    let file_id = file["file_id"].as_str().expect("file").to_string();
    assert_eq!(
        file["chunk_size"],
        json!(sendwerk_core::chunk::DEFAULT_CHUNK_SIZE)
    );

    let chunk = vec![7u8; sendwerk_core::chunk::DEFAULT_CHUNK_SIZE as usize];
    let (status, _) = send(
        &app,
        put_bytes(
            &format!("/rest/transfer/{id}/file/{file_id}/chunk/0"),
            &chunk,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "a full chunk is accepted");

    tokio::fs::remove_dir_all(&root).await.ok();
}

// Regression: axum refuses bodies over 2 MB unless the limit is raised, and a
// chunk is 5 MB by default. Every upload past the second megabyte died as 413
// while the API kept handing out 5 MB chunks.
#[tokio::test]
async fn a_chunk_of_the_default_size_is_accepted() {
    let (app, root) = app().await;
    let (_, transfer) = send(&app, post_json("/rest/transfer", json!({}))).await;
    let id = transfer["id"].as_str().expect("id").to_string();
    let chunk = sendwerk_core::chunk::DEFAULT_CHUNK_SIZE;
    let (_, file) = send(
        &app,
        post_json(
            &format!("/rest/transfer/{id}/file"),
            json!({ "name": "big.bin", "size": chunk * 2 }),
        ),
    )
    .await;
    assert_eq!(
        file["chunk_size"].as_u64(),
        Some(chunk),
        "server hands out its default"
    );
    let file_id = file["file_id"].as_str().expect("file").to_string();

    let payload = vec![7u8; chunk as usize];
    let (status, _) = send(
        &app,
        put_bytes(
            &format!("/rest/transfer/{id}/file/{file_id}/chunk/0"),
            &payload,
        ),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NO_CONTENT,
        "a full size chunk must fit the body limit"
    );

    tokio::fs::remove_dir_all(&root).await.ok();
}

#[tokio::test]
async fn a_chunk_of_the_wrong_length_is_refused() {
    let (app, root) = app().await;
    let (_, transfer) = send(&app, post_json("/rest/transfer", json!({}))).await;
    let id = transfer["id"].as_str().expect("id").to_string();
    let (_, file) = send(
        &app,
        post_json(
            &format!("/rest/transfer/{id}/file"),
            json!({ "name": "a.bin", "size": 10, "chunk_size": 4 }),
        ),
    )
    .await;
    let file_id = file["file_id"].as_str().expect("file").to_string();

    let (status, body) = send(
        &app,
        put_bytes(
            &format!("/rest/transfer/{id}/file/{file_id}/chunk/0"),
            b"toolong",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "chunk_length_mismatch");

    let (_, view) = send(
        &app,
        Request::get(format!("/rest/transfer/{id}"))
            .body(Body::empty())
            .expect("request"),
    )
    .await;
    assert_eq!(view["files"][0]["missing"], json!([0, 1, 2]));

    tokio::fs::remove_dir_all(&root).await.ok();
}

#[tokio::test]
async fn a_download_limit_is_enforced() {
    let (app, root) = app().await;
    let (_, transfer) = send(
        &app,
        post_json("/rest/transfer", json!({ "max_downloads": 1 })),
    )
    .await;
    let id = transfer["id"].as_str().expect("id").to_string();
    let (_, file) = send(
        &app,
        post_json(
            &format!("/rest/transfer/{id}/file"),
            json!({ "name": "a.bin", "size": 4, "chunk_size": 4 }),
        ),
    )
    .await;
    let file_id = file["file_id"].as_str().expect("file").to_string();
    send(
        &app,
        put_bytes(
            &format!("/rest/transfer/{id}/file/{file_id}/chunk/0"),
            b"abcd",
        ),
    )
    .await;
    send(
        &app,
        post_json(&format!("/rest/transfer/{id}/complete"), json!({})),
    )
    .await;

    let first = app
        .clone()
        .oneshot(
            Request::get(format!("/download/{id}/{file_id}"))
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("first");
    assert_eq!(first.status(), StatusCode::OK);

    let second = app
        .clone()
        .oneshot(
            Request::get(format!("/download/{id}/{file_id}"))
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("second");
    assert_eq!(second.status(), StatusCode::FORBIDDEN);

    tokio::fs::remove_dir_all(&root).await.ok();
}

#[tokio::test]
async fn status_reports_the_service_as_healthy() {
    let (app, root) = app().await;
    let (status, body) = send(
        &app,
        Request::get("/status")
            .body(Body::empty())
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ok");
    tokio::fs::remove_dir_all(&root).await.ok();
}

#[tokio::test]
async fn a_transfer_survives_a_restart() {
    let database = std::env::temp_dir().join(format!("sendwerk-restart-{}", uuid::Uuid::new_v4()));

    let (id, file_id) = {
        let (app, _) = app_at(&database).await;
        let (_, transfer) = send(&app, post_json("/rest/transfer", json!({}))).await;
        let id = transfer["id"].as_str().expect("id").to_string();
        let (_, file) = send(
            &app,
            post_json(
                &format!("/rest/transfer/{id}/file"),
                json!({ "name": "a.bin", "size": 4, "chunk_size": 4 }),
            ),
        )
        .await;
        let file_id = file["file_id"].as_str().expect("file").to_string();
        send(
            &app,
            put_bytes(
                &format!("/rest/transfer/{id}/file/{file_id}/chunk/0"),
                b"abcd",
            ),
        )
        .await;
        let (status, _) = send(
            &app,
            post_json(&format!("/rest/transfer/{id}/complete"), json!({})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        (id, file_id)
    };

    // New process, same database file and same storage directory.
    let (app, root) = app_at(&database).await;
    let (status, view) = send(
        &app,
        Request::get(format!("/rest/transfer/{id}"))
            .body(Body::empty())
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(view["state"], "available");
    assert_eq!(view["files"][0]["missing"], json!([]));

    let response = app
        .clone()
        .oneshot(
            Request::get(format!("/download/{id}/{file_id}"))
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("download");
    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    assert_eq!(&body[..], b"abcd");

    tokio::fs::remove_dir_all(&root).await.ok();
    tokio::fs::remove_file(&database).await.ok();
}

#[tokio::test]
async fn a_local_account_can_sign_in_and_create_a_transfer() {
    let database = std::env::temp_dir().join(format!("sendwerk-auth-{}", uuid::Uuid::new_v4()));
    let (app, root) = app_at(&database).await;

    let form = Request::post("/auth/register")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from(
            "name=Test&email=test%40example.org&password=langespasswort1",
        ))
        .expect("request");
    let response = app.clone().oneshot(form).await.expect("register");
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let cookie = response
        .headers()
        .get("set-cookie")
        .and_then(|value| value.to_str().ok())
        .expect("session cookie")
        .split(';')
        .next()
        .expect("pair")
        .to_string();
    assert!(cookie.starts_with("sendwerk_session="));

    let create = Request::post("/rest/transfer")
        .header("content-type", "application/json")
        .header("cookie", cookie.clone())
        .body(Body::from("{}"))
        .expect("request");
    let response = app.clone().oneshot(create).await.expect("create");
    assert_eq!(response.status(), StatusCode::OK);

    // Without the cookie the same call still works while auth is optional.
    let anonymous = Request::post("/rest/transfer")
        .header("content-type", "application/json")
        .body(Body::from("{}"))
        .expect("request");
    let response = app.clone().oneshot(anonymous).await.expect("create");
    assert_eq!(response.status(), StatusCode::OK);

    // Signing out clears the cookie.
    let logout = Request::post("/auth/logout")
        .body(Body::empty())
        .expect("request");
    let response = app.clone().oneshot(logout).await.expect("logout");
    assert_eq!(response.status(), StatusCode::SEE_OTHER);

    tokio::fs::remove_dir_all(&root).await.ok();
    tokio::fs::remove_file(&database).await.ok();
}

#[tokio::test]
async fn a_wrong_password_is_refused() {
    let database = std::env::temp_dir().join(format!("sendwerk-auth2-{}", uuid::Uuid::new_v4()));
    let (app, root) = app_at(&database).await;

    let form = Request::post("/auth/register")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from(
            "name=Test&email=zwei%40example.org&password=langespasswort1",
        ))
        .expect("request");
    app.clone().oneshot(form).await.expect("register");

    let attempt = Request::post("/auth/login")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from("email=zwei%40example.org&password=falschfalsch"))
        .expect("request");
    let response = app.clone().oneshot(attempt).await.expect("login");
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response.headers().get("set-cookie").is_none());

    let good = Request::post("/auth/login")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from(
            "email=zwei%40example.org&password=langespasswort1",
        ))
        .expect("request");
    let response = app.clone().oneshot(good).await.expect("login");
    assert_eq!(response.status(), StatusCode::SEE_OTHER);

    tokio::fs::remove_dir_all(&root).await.ok();
    tokio::fs::remove_file(&database).await.ok();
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
    let response = app.clone().oneshot(request).await.expect("register");
    response
        .headers()
        .get("set-cookie")
        .and_then(|value| value.to_str().ok())
        .expect("cookie")
        .split(';')
        .next()
        .expect("pair")
        .to_string()
}

#[tokio::test]
async fn transfers_belong_to_one_account() {
    let database = std::env::temp_dir().join(format!("sendwerk-own-{}", uuid::Uuid::new_v4()));
    let (app, root) = app_at(&database).await;

    let first = register(&app, "eins@example.org").await;
    let second = register(&app, "zwei@example.org").await;

    let create = Request::post("/rest/transfer")
        .header("content-type", "application/json")
        .header("cookie", first.clone())
        .body(Body::from("{}"))
        .expect("request");
    let response = app.clone().oneshot(create).await.expect("create");
    let body = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).expect("json");
    let id = json["id"].as_str().expect("id").to_string();

    let mine = Request::get("/rest/transfers")
        .header("cookie", first.clone())
        .body(Body::empty())
        .expect("request");
    let response = app.clone().oneshot(mine).await.expect("list");
    let body = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(json["transfers"].as_array().expect("list").len(), 1);

    let theirs = Request::get("/rest/transfers")
        .header("cookie", second.clone())
        .body(Body::empty())
        .expect("request");
    let response = app.clone().oneshot(theirs).await.expect("list");
    let body = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(json["transfers"].as_array().expect("list").len(), 0);

    let trespass = Request::delete(format!("/rest/transfer/{id}"))
        .header("cookie", second.clone())
        .body(Body::empty())
        .expect("request");
    let response = app.clone().oneshot(trespass).await.expect("delete");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    let own = Request::delete(format!("/rest/transfer/{id}"))
        .header("cookie", first.clone())
        .body(Body::empty())
        .expect("request");
    let response = app.clone().oneshot(own).await.expect("delete");
    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    tokio::fs::remove_dir_all(&root).await.ok();
    tokio::fs::remove_file(&database).await.ok();
}

/// Hilft beim Aufbau eines fertigen Transfers mit einem File.
async fn a_file(app: &axum::Router, payload: &[u8], chunk_size: u64) -> (String, String) {
    let (_, transfer) = send(app, post_json("/rest/transfer", json!({}))).await;
    let id = transfer["id"].as_str().expect("id").to_string();
    let (_, file) = send(
        app,
        post_json(
            &format!("/rest/transfer/{id}/file"),
            json!({ "name": "teil.bin", "size": payload.len(), "chunk_size": chunk_size }),
        ),
    )
    .await;
    let file_id = file["file_id"].as_str().expect("file").to_string();
    assert!(
        file["file_id"].is_string(),
        "the add response carries file_id"
    );
    for (index, start) in (0..payload.len()).step_by(chunk_size as usize).enumerate() {
        let end = (start + chunk_size as usize).min(payload.len());
        let (status, _) = send(
            app,
            put_bytes(
                &format!("/rest/transfer/{id}/file/{file_id}/chunk/{index}"),
                &payload[start..end],
            ),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }
    let (status, _) = send(
        app,
        post_json(&format!("/rest/transfer/{id}/complete"), json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    (id, file_id)
}

async fn raw(
    app: &axum::Router,
    request: Request<Body>,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let response = app.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let headers = response.headers().clone();
    let body = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes()
        .to_vec();
    (status, headers, body)
}

async fn raw_text(
    app: &axum::Router,
    request: Request<Body>,
) -> (StatusCode, axum::http::HeaderMap, String) {
    let (status, headers, body) = raw(app, request).await;
    (status, headers, String::from_utf8_lossy(&body).into_owned())
}

#[tokio::test]
async fn a_range_request_returns_only_that_part() {
    let (app, root) = app().await;
    let payload: Vec<u8> = (0..20u8).collect();
    let (id, file_id) = a_file(&app, &payload, 4).await;

    let (status, headers, body) = raw(
        &app,
        Request::get(format!("/download/{id}/{file_id}"))
            .header("range", "bytes=2-5")
            .body(Body::empty())
            .expect("request"),
    )
    .await;

    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(body, payload[2..=5].to_vec());
    assert_eq!(headers["content-range"], "bytes 2-5/20");
    assert_eq!(headers["content-length"], "4");
    assert_eq!(headers["accept-ranges"], "bytes");

    tokio::fs::remove_dir_all(&root).await.ok();
}

#[tokio::test]
async fn a_suffix_range_returns_the_tail() {
    let (app, root) = app().await;
    let payload: Vec<u8> = (0..20u8).collect();
    let (id, file_id) = a_file(&app, &payload, 4).await;

    let (status, headers, body) = raw(
        &app,
        Request::get(format!("/download/{id}/{file_id}"))
            .header("range", "bytes=-3")
            .body(Body::empty())
            .expect("request"),
    )
    .await;

    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(body, payload[17..].to_vec());
    assert_eq!(headers["content-range"], "bytes 17-19/20");

    tokio::fs::remove_dir_all(&root).await.ok();
}

#[tokio::test]
async fn an_unsatisfiable_range_answers_416() {
    let (app, root) = app().await;
    let payload: Vec<u8> = (0..20u8).collect();
    let (id, file_id) = a_file(&app, &payload, 4).await;

    let (status, headers, _) = raw(
        &app,
        Request::get(format!("/download/{id}/{file_id}"))
            .header("range", "bytes=99-")
            .body(Body::empty())
            .expect("request"),
    )
    .await;

    assert_eq!(status, StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(headers["content-range"], "bytes */20");

    tokio::fs::remove_dir_all(&root).await.ok();
}

#[tokio::test]
async fn a_whole_download_still_works_and_offers_ranges() {
    let (app, root) = app().await;
    let payload: Vec<u8> = (0..20u8).collect();
    let (id, file_id) = a_file(&app, &payload, 4).await;

    let (status, headers, body) = raw(
        &app,
        Request::get(format!("/download/{id}/{file_id}"))
            .body(Body::empty())
            .expect("request"),
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, payload);
    assert_eq!(headers["accept-ranges"], "bytes");
    assert!(headers.get("content-range").is_none());

    tokio::fs::remove_dir_all(&root).await.ok();
}

#[tokio::test]
async fn a_chunk_that_is_gone_answers_410_not_a_broken_stream() {
    let (app, root) = app().await;
    let payload: Vec<u8> = (0..20u8).collect();
    let (id, file_id) = a_file(&app, &payload, 4).await;

    // Den Speicher unter dem Dienst wegziehen, wie es ein Wechsel des Backends tut.
    let chunks = root.join(id.as_str()).join(file_id.as_str());
    tokio::fs::remove_dir_all(&chunks)
        .await
        .expect("remove chunks");

    let (status, _, body) = raw(
        &app,
        Request::get(format!("/download/{id}/{file_id}"))
            .body(Body::empty())
            .expect("request"),
    )
    .await;

    assert_eq!(status, StatusCode::GONE);
    let text = String::from_utf8_lossy(&body);
    assert!(
        text.contains("configured for"),
        "the message has to say what happened: {text}"
    );

    tokio::fs::remove_dir_all(&root).await.ok();
}

#[tokio::test]
async fn a_validity_beyond_the_limit_answers_400_with_a_message() {
    let (app, root) = app().await;

    for days in [0, 21, 400, 100_000] {
        let (status, body) = send(
            &app,
            post_json("/rest/transfer", json!({ "validity_days": days })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "validity {days}");
        assert_eq!(body["error"], "invalid_validity", "validity {days}");
    }

    tokio::fs::remove_dir_all(&root).await.ok();
}

#[tokio::test]
async fn the_file_view_carries_the_same_id_twice() {
    let (app, root) = app().await;
    let (_, transfer) = send(&app, post_json("/rest/transfer", json!({}))).await;
    let id = transfer["id"].as_str().expect("id").to_string();
    let (_, file) = send(
        &app,
        post_json(
            &format!("/rest/transfer/{id}/file"),
            json!({ "name": "x.bin", "size": 4, "chunk_size": 4 }),
        ),
    )
    .await;
    let (_, view) = send(
        &app,
        Request::get(format!("/rest/transfer/{id}"))
            .body(Body::empty())
            .expect("request"),
    )
    .await;

    assert_eq!(view["files"][0]["id"], file["file_id"]);
    assert_eq!(view["files"][0]["file_id"], file["file_id"]);

    tokio::fs::remove_dir_all(&root).await.ok();
}

// Die Auswahl auf der Downloadseite: was angehakt ist, geht ins Archiv, alles
// andere bleibt draussen. Ohne Auswahl bleibt es beim ganzen Transfer.
#[tokio::test]
async fn only_the_marked_files_go_into_the_archive() {
    let (app, _dir) = app().await;
    let (_, transfer) = send(&app, post_json("/rest/transfer", json!({}))).await;
    let id = transfer["id"].as_str().expect("id").to_string();

    let mut ids = Vec::new();
    for (name, body) in [
        ("eins.png", b"aaaa".as_slice()),
        ("zwei.png", b"bbbb".as_slice()),
    ] {
        let (_, file) = send(
            &app,
            post_json(
                &format!("/rest/transfer/{id}/file"),
                json!({ "name": name, "size": body.len(), "chunk_size": body.len() }),
            ),
        )
        .await;
        let file_id = file["file_id"].as_str().expect("file_id").to_string();
        let (status, _) = send(
            &app,
            put_bytes(&format!("/rest/transfer/{id}/file/{file_id}/chunk/0"), body),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        ids.push(file_id);
    }
    let (status, _) = send(
        &app,
        post_json(&format!("/rest/transfer/{id}/complete"), json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Die Seite selbst: Masonry-Kasten, Haken, Leiste.
    let request = Request::builder()
        .uri(format!("/t/{id}/"))
        .body(Body::empty())
        .expect("request");
    let (status, headers, page) = raw(&app, request).await;
    assert_eq!(status, StatusCode::OK);
    let page = String::from_utf8_lossy(&page);
    assert!(
        page.contains("class=\"shots\" data-zipbase"),
        "the gallery is a masonry box"
    );
    assert!(
        page.contains("type=\"checkbox\""),
        "every picture can be marked"
    );
    assert!(
        page.contains("data-zip"),
        "there is a button for the selection"
    );
    let csp = headers["content-security-policy"].to_str().expect("csp");
    let nonce = csp
        .split_once("script-src 'nonce-")
        .expect("script policy")
        .1
        .split_once('\'')
        .expect("nonce")
        .0;
    assert!(!nonce.is_empty());
    assert!(page.contains(&format!("<script nonce=\"{nonce}\">")));
    assert!(!page.contains("<script>"));
    assert!(
        page.contains("class=\"lightbox\" hidden"),
        "the page carries a lightbox"
    );
    assert!(
        page.contains("type=\"button\" data-full="),
        "a tile opens the lightbox"
    );
    assert!(
        !page.contains("target=\"_blank\" rel=\"noopener\"><img"),
        "tiles do not leave the page in a new tab"
    );

    // Nur eins angehakt: nur eins im Archiv.
    let request = Request::builder()
        .uri(format!("/t/{id}/zip?files={}", ids[0]))
        .body(Body::empty())
        .expect("request");
    let (status, _, archive) = raw(&app, request).await;
    assert_eq!(status, StatusCode::OK);
    let text = String::from_utf8_lossy(&archive);
    assert!(
        text.contains("eins.png"),
        "the marked file is in the archive"
    );
    assert!(!text.contains("zwei.png"), "the unmarked file is not");

    // Eine Auswahl, die nichts trifft, ist ein Fehler und kein leeres Archiv.
    let request = Request::builder()
        .uri(format!("/t/{id}/zip?files=gibtesnicht"))
        .body(Body::empty())
        .expect("request");
    let (status, _, _) = raw(&app, request).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

// Ordner kommen mit, Ausbrueche nicht.
#[tokio::test]
async fn a_folder_comes_along_but_a_path_upward_does_not() {
    let (app, _dir) = app().await;
    let (_, transfer) = send(&app, post_json("/rest/transfer", json!({}))).await;
    let id = transfer["id"].as_str().expect("id").to_string();

    let (status, file) = send(
        &app,
        post_json(
            &format!("/rest/transfer/{id}/file"),
            json!({ "name": "urlaub/strand.png", "size": 4, "chunk_size": 4 }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "a folder in the name is allowed");
    let file_id = file["file_id"].as_str().expect("file_id").to_string();
    let (status, _) = send(
        &app,
        put_bytes(
            &format!("/rest/transfer/{id}/file/{file_id}/chunk/0"),
            b"aaaa",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // Ein Pfad nach oben ist keine Datei, sondern ein Versuch.
    for name in ["../evil.png", "urlaub/../../evil.png", "..", ""] {
        let (status, _) = send(
            &app,
            post_json(
                &format!("/rest/transfer/{id}/file"),
                json!({ "name": name, "size": 4, "chunk_size": 4 }),
            ),
        )
        .await;
        assert!(
            status == StatusCode::BAD_REQUEST || status == StatusCode::UNPROCESSABLE_ENTITY,
            "{name:?} must be refused, got {status}"
        );
    }

    let (status, _) = send(
        &app,
        post_json(&format!("/rest/transfer/{id}/complete"), json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let request = Request::builder()
        .uri(format!("/t/{id}/"))
        .body(Body::empty())
        .expect("request");
    let (status, _, page) = raw(&app, request).await;
    assert_eq!(status, StatusCode::OK);
    let page = String::from_utf8_lossy(&page);
    assert!(
        page.contains(r#"class="group">urlaub"#),
        "the folder heads the group"
    );
}

// --- regression tests for the findings of the code review -------------------

async fn app_with_code(code: &str) -> (axum::Router, std::path::PathBuf) {
    let base = std::env::temp_dir().join(format!("sendwerk-code-{}", uuid::Uuid::new_v4()));
    let root = base.with_extension("chunks");
    let store = FileSystemChunked::new(&root).await.expect("store");
    let db = Arc::new(Store::open(base.with_extension("db")).expect("db"));
    let state = AppState::new(
        Arc::new(store),
        db,
        Some(code.to_string()),
        sendwerk_core::chunk::DEFAULT_CHUNK_SIZE,
        None,
        false,
    );
    (router(state), root)
}

fn get(uri: &str) -> Request<Body> {
    Request::get(uri).body(Body::empty()).expect("request")
}

/// A finished transfer is final. Before, any chunk could be put again, which
/// replaced the bytes after the scan and after the link had gone out.
#[tokio::test]
async fn a_finished_transfer_takes_no_more_chunks() {
    let (app, root) = app().await;
    let (id, file_id) = a_file(&app, b"abcd", 4).await;

    let (status, body) = send(
        &app,
        put_bytes(
            &format!("/rest/transfer/{id}/file/{file_id}/chunk/0"),
            b"EVIL",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"], "transfer_not_uploading");

    let (status, _, bytes) = raw(&app, get(&format!("/download/{id}/{file_id}"))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, b"abcd", "the stored bytes are untouched");

    tokio::fs::remove_dir_all(&root).await.ok();
}

/// Chunks that arrive at the same moment are all recorded. The row used to be
/// read, changed and written back by every request, and the last writer won.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chunks_that_arrive_together_are_all_kept() {
    let (app, root) = app().await;
    let (_, transfer) = send(&app, post_json("/rest/transfer", json!({}))).await;
    let id = transfer["id"].as_str().expect("id").to_string();
    let (_, file) = send(
        &app,
        post_json(
            &format!("/rest/transfer/{id}/file"),
            json!({ "name": "p.bin", "size": 40, "chunk_size": 1 }),
        ),
    )
    .await;
    let file_id = file["file_id"].as_str().expect("file").to_string();

    let mut tasks = Vec::new();
    for index in 0..40_u64 {
        let app = app.clone();
        let uri = format!("/rest/transfer/{id}/file/{file_id}/chunk/{index}");
        tasks.push(tokio::spawn(async move {
            send(&app, put_bytes(&uri, b"x")).await.0
        }));
    }
    for task in tasks {
        assert_eq!(task.await.expect("task"), StatusCode::NO_CONTENT);
    }

    let (status, view) = send(
        &app,
        post_json(&format!("/rest/transfer/{id}/complete"), json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "no chunk was lost: {view}");
    tokio::fs::remove_dir_all(&root).await.ok();
}

/// One download left, eight requests at once: exactly one gets it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_last_download_goes_to_one_request_only() {
    let (app, root) = app().await;
    let (_, transfer) = send(
        &app,
        post_json("/rest/transfer", json!({ "max_downloads": 1 })),
    )
    .await;
    let id = transfer["id"].as_str().expect("id").to_string();
    let (_, file) = send(
        &app,
        post_json(
            &format!("/rest/transfer/{id}/file"),
            json!({ "name": "a.bin", "size": 4, "chunk_size": 4 }),
        ),
    )
    .await;
    let file_id = file["file_id"].as_str().expect("file").to_string();
    send(
        &app,
        put_bytes(
            &format!("/rest/transfer/{id}/file/{file_id}/chunk/0"),
            b"abcd",
        ),
    )
    .await;
    send(
        &app,
        post_json(&format!("/rest/transfer/{id}/complete"), json!({})),
    )
    .await;

    let mut tasks = Vec::new();
    for _ in 0..8 {
        let app = app.clone();
        let uri = format!("/download/{id}/{file_id}");
        tasks.push(tokio::spawn(async move { raw(&app, get(&uri)).await.0 }));
    }
    let mut granted = 0;
    for task in tasks {
        if task.await.expect("task") == StatusCode::OK {
            granted += 1;
        }
    }
    assert_eq!(granted, 1);
    tokio::fs::remove_dir_all(&root).await.ok();
}

/// The preview is not a second door: when the downloads are used up it closes.
#[tokio::test]
async fn the_preview_closes_with_the_download_limit() {
    let (app, root) = app().await;
    let (_, transfer) = send(
        &app,
        post_json("/rest/transfer", json!({ "max_downloads": 1 })),
    )
    .await;
    let id = transfer["id"].as_str().expect("id").to_string();
    let (_, file) = send(
        &app,
        post_json(
            &format!("/rest/transfer/{id}/file"),
            json!({ "name": "bild.png", "size": 4, "chunk_size": 4 }),
        ),
    )
    .await;
    let file_id = file["file_id"].as_str().expect("file").to_string();
    send(
        &app,
        put_bytes(
            &format!("/rest/transfer/{id}/file/{file_id}/chunk/0"),
            b"abcd",
        ),
    )
    .await;
    send(
        &app,
        post_json(&format!("/rest/transfer/{id}/complete"), json!({})),
    )
    .await;

    // A link with a limit has no preview: a look at the whole file would not
    // be counted, so "one download" would be one download and endless looks.
    let view = format!("/t/{id}/view/{file_id}");
    let (status, _, _) = raw(&app, get(&view)).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "no preview on a limited link"
    );
    let (_, _, page) = raw_text(&app, get(&format!("/t/{id}"))).await;
    assert!(
        !page.contains("/view/"),
        "the page offers no preview either"
    );

    let (status, _, _) = raw(&app, get(&format!("/download/{id}/{file_id}"))).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = raw(&app, get(&format!("/download/{id}/{file_id}"))).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "the limit holds");
    tokio::fs::remove_dir_all(&root).await.ok();
}

/// A file that can carry script is never shown inline from our origin.
#[tokio::test]
async fn an_svg_is_not_shown_inline() {
    let (app, root) = app().await;
    let (_, transfer) = send(&app, post_json("/rest/transfer", json!({}))).await;
    let id = transfer["id"].as_str().expect("id").to_string();
    let (_, file) = send(
        &app,
        post_json(
            &format!("/rest/transfer/{id}/file"),
            json!({ "name": "x.svg", "size": 4, "chunk_size": 4 }),
        ),
    )
    .await;
    let file_id = file["file_id"].as_str().expect("file").to_string();
    send(
        &app,
        put_bytes(
            &format!("/rest/transfer/{id}/file/{file_id}/chunk/0"),
            b"<svg",
        ),
    )
    .await;
    send(
        &app,
        post_json(&format!("/rest/transfer/{id}/complete"), json!({})),
    )
    .await;

    let (_, headers, _) = raw(&app, get(&format!("/t/{id}/view/{file_id}"))).await;
    let kind = headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    assert_ne!(kind, "image/svg+xml");

    let (_, _, page) = raw(&app, get(&format!("/t/{id}/"))).await;
    let page = String::from_utf8_lossy(&page);
    assert!(
        !page.contains("/view/"),
        "the page offers no preview for it"
    );
    tokio::fs::remove_dir_all(&root).await.ok();
}

#[tokio::test]
async fn every_page_carries_the_protective_headers() {
    let (app, root) = app().await;
    let (_, headers, _) = raw(&app, get("/")).await;
    let value = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string()
    };
    assert_eq!(value("cache-control"), "no-store");
    assert_eq!(value("x-frame-options"), "DENY");
    assert_eq!(value("x-content-type-options"), "nosniff");
    assert_eq!(value("referrer-policy"), "no-referrer");
    let csp = value("content-security-policy");
    assert!(!csp.contains("unsafe-inline"));
    assert!(csp.contains("object-src 'none'"));
    assert!(csp.contains("frame-ancestors 'none'"), "csp was: {csp}");
    tokio::fs::remove_dir_all(&root).await.ok();
}

/// The code goes in a form body, comes back as a digest in the cookie, and the
/// address a visitor lands on afterwards does not carry it.
#[tokio::test]
async fn the_access_code_never_travels_in_the_address_or_the_cookie() {
    let (app, root) = app_with_code("sesame-open").await;

    // The old way still lets an old bookmark in, but takes the code out of the URL.
    let (status, headers, _) = raw(&app, get("/?code=sesame-open")).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers.get("location").expect("location"), "/");
    let cookie = headers
        .get("set-cookie")
        .and_then(|v| v.to_str().ok())
        .expect("cookie")
        .to_string();
    assert!(!cookie.contains("sesame"), "cookie was: {cookie}");

    // A wrong code is refused with a page, and sets nothing.
    let wrong = Request::post("/access")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from("code=nope"))
        .expect("request");
    let (status, headers, _) = raw(&app, wrong).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(headers.get("set-cookie").is_none());

    // The right one, in the body.
    let right = Request::post("/access")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from("code=sesame-open"))
        .expect("request");
    let (status, headers, _) = raw(&app, right).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(headers.get("location").expect("location"), "/");
    let cookie = headers
        .get("set-cookie")
        .and_then(|v| v.to_str().ok())
        .expect("cookie")
        .to_string();
    let pair = cookie.split(';').next().expect("pair").to_string();

    // The cookie opens the door, the bare code in a cookie does not.
    let with_cookie = Request::post("/rest/transfer")
        .header("content-type", "application/json")
        .header("cookie", pair)
        .body(Body::from("{}"))
        .expect("request");
    assert_eq!(send(&app, with_cookie).await.0, StatusCode::OK);

    let with_raw_code = Request::post("/rest/transfer")
        .header("content-type", "application/json")
        .header("cookie", "sendwerk_access=sesame-open")
        .body(Body::from("{}"))
        .expect("request");
    assert_eq!(send(&app, with_raw_code).await.0, StatusCode::UNAUTHORIZED);

    // Scripts keep the query parameter.
    let by_query = post_json("/rest/transfer?code=sesame-open", json!({}));
    assert_eq!(send(&app, by_query).await.0, StatusCode::OK);

    tokio::fs::remove_dir_all(&root).await.ok();
}

#[tokio::test]
async fn guessing_the_access_code_is_slowed_down() {
    let (app, root) = app_with_code("sesame-open").await;
    let mut last = StatusCode::OK;
    for _ in 0..12 {
        let attempt = Request::post("/access")
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from("code=guess"))
            .expect("request");
        last = raw(&app, attempt).await.0;
    }
    assert_eq!(last, StatusCode::TOO_MANY_REQUESTS);
    tokio::fs::remove_dir_all(&root).await.ok();
}

/// A link password of four characters is only worth something if guessing it
/// is slow.
#[tokio::test]
async fn guessing_a_link_password_is_slowed_down() {
    let (app, root) = app().await;
    let (_, transfer) = send(
        &app,
        post_json("/rest/transfer", json!({ "password": "abcd" })),
    )
    .await;
    let id = transfer["id"].as_str().expect("id").to_string();

    let mut statuses = Vec::new();
    for _ in 0..12 {
        let attempt = Request::post(format!("/t/{id}/unlock"))
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from("password=wrong"))
            .expect("request");
        statuses.push(raw(&app, attempt).await.0);
    }
    assert_eq!(statuses[0], StatusCode::UNAUTHORIZED);
    assert_eq!(
        *statuses.last().expect("last"),
        StatusCode::TOO_MANY_REQUESTS
    );
    tokio::fs::remove_dir_all(&root).await.ok();
}

/// The form takes any address, so the network is counted as well.
#[tokio::test]
async fn the_newsletter_form_is_limited_per_network_not_only_per_address() {
    let (app, root) = app().await;
    let mut last = StatusCode::OK;
    for n in 0..12 {
        let request = Request::post("/news/subscribe")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "email": format!("person{n}@example.org") }).to_string(),
            ))
            .expect("request");
        last = raw(&app, request).await.0;
    }
    assert_eq!(last, StatusCode::TOO_MANY_REQUESTS);
    tokio::fs::remove_dir_all(&root).await.ok();
}

/// A client may pick its own chunk size. One byte per chunk on a 2 GiB file is
/// two billion chunks, and the list of missing ones is built from them on every
/// status request, which ended the process in an out-of-memory abort.
#[tokio::test]
async fn a_chunk_size_that_makes_billions_of_chunks_is_refused() {
    let (app, root) = app().await;
    let (_, transfer) = send(&app, post_json("/rest/transfer", json!({}))).await;
    let id = transfer["id"].as_str().expect("id").to_string();
    let (status, body) = send(
        &app,
        post_json(
            &format!("/rest/transfer/{id}/file"),
            json!({ "name": "a.bin", "size": 2_147_483_648u64, "chunk_size": 1 }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, _) = send(&app, get(&format!("/rest/transfer/{id}"))).await;
    assert_eq!(status, StatusCode::OK, "the transfer is still readable");
    let (status, _) = send(
        &app,
        post_json(
            &format!("/rest/transfer/{id}/file"),
            json!({ "name": "b.bin", "size": 10, "chunk_size": 0 }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    tokio::fs::remove_dir_all(&root).await.ok();
}

#[tokio::test]
async fn file_names_with_line_breaks_or_control_characters_are_refused() {
    let (app, root) = app().await;
    let (_, transfer) = send(&app, post_json("/rest/transfer", json!({}))).await;
    let id = transfer["id"].as_str().expect("id").to_string();
    for name in ["a\nb.txt", "a\u{7}b.txt", "x\r.txt", "../up.txt"] {
        let (status, _) = send(
            &app,
            post_json(
                &format!("/rest/transfer/{id}/file"),
                json!({ "name": name, "size": 1, "chunk_size": 1 }),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name:?}");
    }
    tokio::fs::remove_dir_all(&root).await.ok();
}

#[tokio::test]
async fn more_than_twenty_recipients_are_refused() {
    let (app, root) = app().await;
    let many: Vec<String> = (0..21).map(|n| format!("p{n}@example.org")).collect();
    let (status, _) = send(
        &app,
        post_json("/rest/transfer", json!({ "recipients": many })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let few: Vec<String> = (0..20).map(|n| format!("p{n}@example.org")).collect();
    let (status, _) = send(
        &app,
        post_json("/rest/transfer", json!({ "recipients": few })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    tokio::fs::remove_dir_all(&root).await.ok();
}

/// The file names of a finished, password protected transfer are for people who
/// know the password, not for people who know the address.
#[tokio::test]
async fn a_protected_transfer_does_not_list_its_file_names_to_strangers() {
    let (app, root) = app().await;
    let (_, transfer) = send(
        &app,
        post_json("/rest/transfer", json!({ "password": "abcdef" })),
    )
    .await;
    let id = transfer["id"].as_str().expect("id").to_string();
    let (_, file) = send(
        &app,
        post_json(
            &format!("/rest/transfer/{id}/file"),
            json!({ "name": "geheim.pdf", "size": 4, "chunk_size": 4 }),
        ),
    )
    .await;
    let file_id = file["file_id"].as_str().expect("file").to_string();
    send(
        &app,
        put_bytes(
            &format!("/rest/transfer/{id}/file/{file_id}/chunk/0"),
            b"abcd",
        ),
    )
    .await;
    // While it is loading, the uploader needs the list to resume.
    let (_, during) = send(&app, get(&format!("/rest/transfer/{id}"))).await;
    assert_eq!(during["files"][0]["name"], "geheim.pdf");

    send(
        &app,
        post_json(&format!("/rest/transfer/{id}/complete"), json!({})),
    )
    .await;
    let (status, after) = send(&app, get(&format!("/rest/transfer/{id}"))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(after["files"][0]["name"], "", "{after}");
    tokio::fs::remove_dir_all(&root).await.ok();
}

/// A guess in the query string counts like a guess in the form.
#[tokio::test]
async fn guessing_the_access_code_in_the_address_is_slowed_down() {
    let (app, root) = app_with_code("sesame-open").await;
    let mut last = StatusCode::OK;
    for _ in 0..12 {
        let attempt = Request::post("/rest/transfer?code=wrong")
            .header("content-type", "application/json")
            .body(Body::from("{}"))
            .expect("request");
        last = raw(&app, attempt).await.0;
    }
    assert_eq!(last, StatusCode::TOO_MANY_REQUESTS);
    tokio::fs::remove_dir_all(&root).await.ok();
}

fn from_public_address(mut request: Request<Body>, address: &str) -> Request<Body> {
    let peer: std::net::SocketAddr = format!("{address}:40000").parse().expect("address");
    request
        .extensions_mut()
        .insert(axum::extract::ConnectInfo(peer));
    request
}

/// A client that writes its own `X-Real-IP` got a fresh counter on every
/// request, which switched every brake off.
#[tokio::test]
async fn a_made_up_real_ip_header_does_not_reset_the_brake() {
    let (app, root) = app_with_code("sesame-open").await;
    let mut last = StatusCode::OK;
    for n in 0..12 {
        let attempt = Request::post("/access")
            .header("content-type", "application/x-www-form-urlencoded")
            .header("x-real-ip", format!("10.{n}.0.1"))
            .body(Body::from("code=guess"))
            .expect("request");
        last = raw(&app, from_public_address(attempt, "203.0.113.50"))
            .await
            .0;
    }
    assert_eq!(last, StatusCode::TOO_MANY_REQUESTS);
    tokio::fs::remove_dir_all(&root).await.ok();
}

/// A proxy in a private network, which is where one lives, is believed: two
/// visitors behind it are counted apart.
#[tokio::test]
async fn behind_a_private_proxy_the_forwarded_address_counts() {
    let (app, root) = app_with_code("sesame-open").await;
    for n in 0..12 {
        let attempt = Request::post("/access")
            .header("content-type", "application/x-www-form-urlencoded")
            .header("x-real-ip", format!("198.51.{n}.7"))
            .body(Body::from("code=guess"))
            .expect("request");
        let status = raw(&app, from_public_address(attempt, "172.18.0.2"))
            .await
            .0;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "visitor {n}");
    }
    tokio::fs::remove_dir_all(&root).await.ok();
}

#[tokio::test]
async fn a_forwarded_prefix_cannot_carry_markup_or_another_host() {
    let (app, root) = app().await;
    for prefix in [
        "\"><script>alert(1)</script>",
        "//evil.example",
        "/a/../b",
        "/ok path",
    ] {
        let request = Request::get("/login")
            .header("x-forwarded-prefix", prefix)
            .body(Body::empty())
            .expect("request");
        let (_, _, body) = raw_text(&app, request).await;
        assert!(!body.contains("<script>alert"), "{prefix}");
        assert!(!body.contains("evil.example"), "{prefix}");
    }
    let request = Request::get("/login")
        .header("x-forwarded-prefix", "/files")
        .body(Body::empty())
        .expect("request");
    let (_, _, body) = raw_text(&app, request).await;
    assert!(body.contains("/files/"), "a plain prefix still works");
    tokio::fs::remove_dir_all(&root).await.ok();
}

#[tokio::test]
async fn registering_is_limited_and_takes_no_absurd_password() {
    let (app, root) = app().await;
    let long = "x".repeat(300);
    let request = Request::post("/auth/register")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from(format!(
            "email=a%40example.org&password={long}&name="
        )))
        .expect("request");
    let (status, _, _) = raw_text(&app, request).await;
    assert_ne!(
        status,
        StatusCode::SEE_OTHER,
        "no session for a 300 character password"
    );

    let mut last = StatusCode::OK;
    for n in 0..12 {
        let request = Request::post("/auth/register")
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from(format!(
                "email=p{n}%40example.org&password=long-enough-password&name="
            )))
            .expect("request");
        last = raw(&app, request).await.0;
    }
    assert_eq!(last, StatusCode::TOO_MANY_REQUESTS);
    tokio::fs::remove_dir_all(&root).await.ok();
}

async fn app_with_store() -> (axum::Router, Arc<Store>, std::path::PathBuf) {
    let base = std::env::temp_dir().join(format!("sendwerk-news-{}", uuid::Uuid::new_v4()));
    let root = base.with_extension("chunks");
    let store = FileSystemChunked::new(&root).await.expect("store");
    let db = Arc::new(Store::open(base.with_extension("db")).expect("db"));
    let state = AppState::new(
        Arc::new(store),
        Arc::clone(&db),
        None,
        sendwerk_core::chunk::DEFAULT_CHUNK_SIZE,
        None,
        false,
    );
    (router(state), db, root)
}

fn news_form(uri: &str, body: &str) -> Request<Body> {
    Request::post(uri)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from(body.to_string()))
        .expect("request")
}

/// A mail scanner opens every link in a mail. If opening confirmed, the double
/// opt in would be decided by a robot.
#[tokio::test]
async fn opening_the_confirm_link_does_not_confirm() {
    let (app, db, root) = app_with_store().await;
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    db.news_pending("a@example.org", "tok1", "ok", now)
        .expect("pending");

    let (status, _, page) = raw_text(&app, get("/news/confirm?t=tok1&lang=en")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(page.contains("<form method=\"post\""), "{page}");
    assert_eq!(
        db.news_by_token("tok1").expect("read").expect("row").state,
        "pending",
        "a GET changes nothing"
    );

    let (_, _, page) = raw_text(&app, news_form("/news/confirm", "t=tok1&lang=en")).await;
    assert!(page.contains("Confirmed"), "{page}");
    assert_eq!(
        db.news_by_token("tok1").expect("read").expect("row").state,
        "confirmed"
    );
    std::fs::remove_dir_all(root).ok();
}

#[tokio::test]
async fn opening_the_unsubscribe_link_does_not_unsubscribe() {
    let (app, db, root) = app_with_store().await;
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    db.news_pending("a@example.org", "tok2", "ok", now)
        .expect("pending");
    db.news_set_state("a@example.org", "confirmed")
        .expect("state");

    raw_text(&app, get("/news/unsubscribe?t=tok2")).await;
    assert_eq!(
        db.news_by_token("tok2").expect("read").expect("row").state,
        "confirmed"
    );
    raw_text(&app, news_form("/news/unsubscribe", "t=tok2")).await;
    assert_eq!(
        db.news_by_token("tok2").expect("read").expect("row").state,
        "out"
    );
    std::fs::remove_dir_all(root).ok();
}

/// An old confirmation link must not bring back an address that has left, and a
/// link that is older than two days is not a consent any more.
#[tokio::test]
async fn an_old_or_spent_confirm_link_confirms_nothing() {
    let (app, db, root) = app_with_store().await;
    let now = time::OffsetDateTime::now_utc().unix_timestamp();

    db.news_pending("old@example.org", "tok3", "ok", now - 49 * 3600)
        .expect("pending");
    raw_text(&app, news_form("/news/confirm", "t=tok3")).await;
    assert_eq!(
        db.news_by_token("tok3").expect("read").expect("row").state,
        "pending",
        "older than 48 hours"
    );

    db.news_pending("gone@example.org", "tok4", "ok", now)
        .expect("pending");
    raw_text(&app, news_form("/news/unsubscribe", "t=tok4")).await;
    raw_text(&app, news_form("/news/confirm", "t=tok4")).await;
    assert_eq!(
        db.news_by_token("tok4").expect("read").expect("row").state,
        "out"
    );
    std::fs::remove_dir_all(root).ok();
}

/// Typing someone else's address into the form must not break their unsubscribe
/// link.
#[tokio::test]
async fn resubmitting_a_confirmed_address_keeps_its_token() {
    let (_app, db, root) = app_with_store().await;
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    db.news_pending("a@example.org", "first", "ok", now)
        .expect("pending");
    db.news_set_state("a@example.org", "confirmed")
        .expect("state");
    let used = db
        .news_pending("a@example.org", "second", "ok", now)
        .expect("again");
    assert_eq!(used, "first");
    assert!(db.news_by_token("first").expect("read").is_some());
    assert!(db.news_by_token("second").expect("read").is_none());
    std::fs::remove_dir_all(root).ok();
}

/// An answer that differs for an account without a password tells a stranger
/// which addresses have an account.
#[tokio::test]
async fn sign_in_answers_the_same_for_unknown_and_password_less_accounts() {
    let (app, db, root) = app_with_store().await;
    db.upsert_user(&sendwerk_db::User::new("sso@example.org", "Sso", None))
        .expect("user");
    let attempt = |email: &str| {
        Request::post("/auth/login")
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from(format!("email={email}&password=whatever-long")))
            .expect("request")
    };
    let (known_status, _, known) = raw_text(&app, attempt("sso%40example.org")).await;
    let (unknown_status, _, unknown) = raw_text(&app, attempt("nobody%40example.org")).await;
    assert_eq!(known_status, unknown_status);
    // The style nonce must change, but every other byte must match.
    fn split_nonce(page: &str) -> (&str, &str, &str) {
        let (before, tail) = page.split_once("<style nonce=\"").expect("style");
        let (nonce, after) = tail.split_once('"').expect("nonce");
        assert_eq!(nonce.len(), 64);
        assert!(nonce.bytes().all(|b| b.is_ascii_hexdigit()));
        (before, nonce, after)
    }
    let (a, first, b) = split_nonce(&known);
    let (c, second, d) = split_nonce(&unknown);
    assert_ne!(first, second);
    assert_eq!((a, b), (c, d));
    std::fs::remove_dir_all(root).ok();
}

async fn finished_transfer_of(app: &axum::Router, cookie: &str, days: u8) -> String {
    let create = Request::post("/rest/transfer")
        .header("content-type", "application/json")
        .header("cookie", cookie)
        .body(Body::from(json!({ "validity_days": days }).to_string()))
        .expect("request");
    let (_, _, body) = raw(app, create).await;
    let id = serde_json::from_slice::<Value>(&body).expect("json")["id"]
        .as_str()
        .expect("id")
        .to_string();
    let (_, file) = send(
        app,
        post_json(
            &format!("/rest/transfer/{id}/file"),
            json!({ "name": "a.bin", "size": 1, "chunk_size": 1 }),
        ),
    )
    .await;
    let file_id = file["file_id"].as_str().expect("file").to_string();
    send(
        app,
        put_bytes(&format!("/rest/transfer/{id}/file/{file_id}/chunk/0"), b"x"),
    )
    .await;
    send(
        app,
        post_json(&format!("/rest/transfer/{id}/complete"), json!({})),
    )
    .await;
    id
}

fn with_cookie(mut request: Request<Body>, cookie: &str) -> Request<Body> {
    request
        .headers_mut()
        .insert("cookie", cookie.parse().expect("cookie"));
    request
}

#[tokio::test]
async fn an_owner_extends_a_transfer_up_to_twenty_days_from_today() {
    let (app, root) = app().await;
    let owner = register(&app, "eins@example.org").await;
    let other = register(&app, "zwei@example.org").await;
    let id = finished_transfer_of(&app, &owner, 3).await;

    let expires = |app: &axum::Router, id: &str| {
        let app = app.clone();
        let uri = format!("/rest/transfer/{id}");
        async move {
            let (_, v) = send(&app, get(&uri)).await;
            time::OffsetDateTime::parse(
                v["expires_at"].as_str().expect("date"),
                &time::format_description::well_known::Rfc3339,
            )
            .expect("parse")
        }
    };
    let before = expires(&app, &id).await;

    let extend = |cookie: &str| {
        with_cookie(
            Request::post(format!("/my/{id}/extend"))
                .body(Body::empty())
                .expect("request"),
            cookie,
        )
    };
    let (status, headers, _) = raw(&app, extend(&owner)).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(
        headers["location"]
            .to_str()
            .expect("loc")
            .ends_with("ok=extended")
    );
    let after = expires(&app, &id).await;
    assert!(
        after >= before + time::Duration::days(7),
        "{before} -> {after}"
    );

    // Someone else's transfer is not theirs to extend.
    let (_, headers, _) = raw(&app, extend(&other)).await;
    assert!(
        headers["location"]
            .to_str()
            .expect("loc")
            .ends_with("ok=denied")
    );

    // Again and again until the ceiling, then the answer says so.
    let mut last = String::new();
    for _ in 0..4 {
        let (_, headers, _) = raw(&app, extend(&owner)).await;
        last = headers["location"].to_str().expect("loc").to_string();
    }
    assert!(last.ends_with("ok=limit"), "{last}");
    let end = expires(&app, &id).await;
    assert!(
        end <= time::OffsetDateTime::now_utc() + time::Duration::days(20),
        "never more than 20 days ahead: {end}"
    );
    tokio::fs::remove_dir_all(&root).await.ok();
}

#[tokio::test]
async fn the_link_of_a_transfer_is_a_qr_code() {
    let (app, root) = app().await;
    let owner = register(&app, "eins@example.org").await;
    let id = finished_transfer_of(&app, &owner, 3).await;

    let (status, headers, body) = raw_text(&app, get(&format!("/t/{id}/qr.svg"))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "image/svg+xml");
    assert!(body.contains("<svg"), "{body}");

    let unknown = uuid::Uuid::new_v4();
    let (status, _, _) = raw(&app, get(&format!("/t/{unknown}/qr.svg"))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    tokio::fs::remove_dir_all(&root).await.ok();
}

/// What the server does with a transfer whose files the browser encrypted: it
/// holds ciphertext under opaque names and refuses what needs plaintext.
#[tokio::test]
async fn an_encrypted_transfer_is_opaque_to_the_server() {
    let (app, root) = app().await;

    // A mail would carry a link without the key.
    let (status, body) = send(
        &app,
        post_json(
            "/rest/transfer",
            json!({ "encrypted": true, "recipients": ["a@example.org"] }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let (status, body) = send(
        &app,
        post_json(
            "/rest/transfer",
            json!({ "encrypted": true, "code_email": "a@example.org" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let (status, transfer) = send(
        &app,
        post_json("/rest/transfer", json!({ "encrypted": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let id = transfer["id"].as_str().expect("id").to_string();

    // A plain name with a folder is not an opaque name; base64url is.
    let add = |name: &str| {
        post_json(
            &format!("/rest/transfer/{id}/file"),
            json!({ "name": name, "size": 38, "chunk_size": 38 }),
        )
    };
    let (status, _) = send(&app, add("ordner/vertrag.pdf")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "plain names are refused");
    let long = "A".repeat(400);
    let (status, file) = send(&app, add(&long)).await;
    assert_eq!(status, StatusCode::OK, "{file}");
    let file_id = file["file_id"].as_str().expect("file").to_string();

    send(
        &app,
        put_bytes(
            &format!("/rest/transfer/{id}/file/{file_id}/chunk/0"),
            &[7u8; 38],
        ),
    )
    .await;
    let (status, _) = send(
        &app,
        post_json(&format!("/rest/transfer/{id}/complete"), json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Nothing that needs plaintext is offered.
    for uri in [
        format!("/t/{id}/zip"),
        format!("/t/{id}/view/{file_id}"),
        format!("/t/{id}/qr.svg"),
    ] {
        let (status, _, _) = raw(&app, get(&uri)).await;
        assert!(
            status == StatusCode::FORBIDDEN || status == StatusCode::NOT_FOUND,
            "{uri} answered {status}"
        );
    }
    // The page asks the browser to decrypt instead of offering a link.
    let (status, _, page) = raw_text(&app, get(&format!("/t/{id}/"))).await;
    assert_eq!(status, StatusCode::OK);
    assert!(page.contains("class=\"ghost dec\""), "{page}");
    assert!(!page.contains("/zip"), "no archive link");
    // The bytes themselves download as they are.
    let (status, _, bytes) = raw(&app, get(&format!("/download/{id}/{file_id}"))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, vec![7u8; 38]);
    // A continuation is bound to the exact file and counts only once.
    let uri = format!("/download/{id}/{file_id}");
    let (status, headers, _) = raw(
        &app,
        Request::get(&uri)
            .header("x-sendwerk-resume", "new")
            .body(Body::empty())
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let ticket = headers["x-sendwerk-resume"]
        .to_str()
        .expect("ticket")
        .to_string();
    let resume = || {
        Request::get(&uri)
            .header("x-sendwerk-resume", &ticket)
            .header("range", "bytes=10-")
            .body(Body::empty())
            .expect("request")
    };
    let (status, headers, bytes) = raw(&app, resume()).await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(headers["content-range"], "bytes 10-37/38");
    assert_eq!(bytes, vec![7u8; 28]);
    assert_eq!(raw(&app, resume()).await.0, StatusCode::FORBIDDEN);
    let (_, info) = send(&app, get(&format!("/rest/transfer/{id}"))).await;
    assert_eq!(info["downloads"], 2);
    tokio::fs::remove_dir_all(&root).await.ok();
}

/// A link belongs to exactly one transfer. A file id from another transfer,
/// or an attempt to move through the path with dot segments, must never reach
/// a chunk that was not meant for that transfer.
#[tokio::test]
async fn a_link_cannot_reach_a_file_from_another_transfer_or_leave_its_directory() {
    let (app, root) = app().await;

    async fn complete_file(app: &axum::Router, name: &str, bytes: &[u8]) -> (String, String) {
        let (_, transfer) = send(
            app,
            post_json("/rest/transfer", json!({ "validity_days": 1 })),
        )
        .await;
        let id = transfer["id"].as_str().expect("id").to_string();
        let (_, file) = send(
            app,
            post_json(
                &format!("/rest/transfer/{id}/file"),
                json!({ "name": name, "size": bytes.len() }),
            ),
        )
        .await;
        let file_id = file["file_id"].as_str().expect("file").to_string();
        let (status, _) = send(
            app,
            put_bytes(
                &format!("/rest/transfer/{id}/file/{file_id}/chunk/0"),
                bytes,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = send(
            app,
            post_json(&format!("/rest/transfer/{id}/complete"), json!({})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        (id, file_id)
    }

    let (first, _first_file) = complete_file(&app, "first.txt", b"first").await;
    let (second, second_file) = complete_file(&app, "second.txt", b"second").await;

    for uri in [
        format!("/download/{first}/{second_file}"),
        format!("/t/{first}/view/{second_file}"),
        format!("/t/{first}/zip?files={second_file}"),
        format!("/download/{first}/..%2f..%2fetc%2fpasswd"),
        format!("/download/%2e%2e%2f{second}/{second_file}"),
    ] {
        let response = app
            .clone()
            .oneshot(Request::get(&uri).body(Body::empty()).expect("request"))
            .await
            .expect("response");
        assert!(
            response.status().is_client_error(),
            "a foreign or traversing request must not succeed: {uri} returned {}",
            response.status()
        );
    }

    // A name that tries to leave a directory is refused when the file is
    // registered, long before any path is built from it.
    let (_, transfer) = send(
        &app,
        post_json("/rest/transfer", json!({ "validity_days": 1 })),
    )
    .await;
    let id = transfer["id"].as_str().expect("id");
    for name in ["../evil.txt", "..", "a/../../evil.txt", "..\\evil.txt"] {
        let (status, _) = send(
            &app,
            post_json(
                &format!("/rest/transfer/{id}/file"),
                json!({ "name": name, "size": 1 }),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "name {name}");
    }

    // The chunks on disk are only under the two UUID pairs, never under a
    // file name or outside the storage root.
    for entry in std::fs::read_dir(&root).expect("chunks dir") {
        let entry = entry
            .expect("entry")
            .file_name()
            .to_string_lossy()
            .to_string();
        assert!(
            entry == first || entry == second,
            "unexpected storage entry {entry}"
        );
    }
    assert!(!root.join("..").join("evil.txt").exists());

    tokio::fs::remove_dir_all(&root).await.ok();
}

#[tokio::test]
async fn a_file_digest_is_verified_at_upload_and_served_with_the_download() {
    let (app, root) = app().await;
    let content = b"abc";
    let known = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    async fn begin(app: &axum::Router, content: &[u8]) -> (String, String) {
        let (_, transfer) = send(
            app,
            post_json("/rest/transfer", json!({ "validity_days": 1 })),
        )
        .await;
        let id = transfer["id"].as_str().expect("id").to_string();
        let (_, file) = send(
            app,
            post_json(
                &format!("/rest/transfer/{id}/file"),
                json!({ "name": "abc.txt", "size": content.len() }),
            ),
        )
        .await;
        let file_id = file["file_id"].as_str().expect("file").to_string();
        let (status, _) = send(
            app,
            put_bytes(
                &format!("/rest/transfer/{id}/file/{file_id}/chunk/0"),
                content,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        (id, file_id)
    }

    let (id, file_id) = begin(&app, content).await;
    let (status, done) = send(
        &app,
        post_json(
            &format!("/rest/transfer/{id}/complete"),
            json!({ "sha256": { file_id.clone(): known } }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "matching digest accepted: {done}");
    assert_eq!(done["files"][0]["sha256"], known);

    let response = app
        .clone()
        .oneshot(
            Request::get(format!("/download/{id}/{file_id}"))
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get("x-sendwerk-sha256")
            .and_then(|value| value.to_str().ok()),
        Some(known)
    );
    let body = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    assert_eq!(body.as_ref(), content);

    // One changed byte, claimed under the old digest, closes the transfer.
    let (bad_id, bad_file) = begin(&app, content).await;
    let (status, bad) = send(
        &app,
        post_json(
            &format!("/rest/transfer/{bad_id}/complete"),
            json!({ "sha256": { bad_file: "0".repeat(64) } }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(bad["error"], "digest_mismatch");

    tokio::fs::remove_dir_all(&root).await.ok();
}
