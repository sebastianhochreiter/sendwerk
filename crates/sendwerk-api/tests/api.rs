//! End to end tests over the HTTP surface, using the same requests a client
//! would send. The interesting case is the second test: completion is asked for
//! while a chunk is still missing, and the transfer has to stay uploadable
//! afterwards instead of ending up in a dead state.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use sendwerk_api::{router, AppState};
use sendwerk_db::Store;
use sendwerk_storage::FileSystemChunked;
use serde_json::{json, Value};
use std::sync::Arc;
use tower::ServiceExt;

async fn app_at(database: &std::path::Path) -> (axum::Router, std::path::PathBuf) {
    let root = database.with_extension("chunks");
    let store = FileSystemChunked::new(&root).await.expect("store");
    let transfers = Store::open(database).expect("db");
    let state = AppState::new(Arc::new(store), Arc::new(transfers), None, sendwerk_core::chunk::DEFAULT_CHUNK_SIZE, None);
    (router(state), root)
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

    for (index, bytes) in [(0, b"abcd".as_slice()), (1, b"efgh".as_slice()), (2, b"ij".as_slice())] {
        let (status, _) = send(
            &app,
            put_bytes(&format!("/rest/transfer/{id}/file/{file_id}/chunk/{index}"), bytes),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "chunk {index}");
    }

    let (status, view) = send(&app, post_json(&format!("/rest/transfer/{id}/complete"), json!({}))).await;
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
    let body = response.into_body().collect().await.expect("body").to_bytes();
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

    send(&app, put_bytes(&format!("/rest/transfer/{id}/file/{file_id}/chunk/0"), b"abcd")).await;

    let (status, body) = send(&app, post_json(&format!("/rest/transfer/{id}/complete"), json!({}))).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"], "transfer_files_incomplete");
    assert_eq!(body["pending_files"][0].as_str().expect("pending"), file_id);

    let (_, view) = send(&app, Request::get(format!("/rest/transfer/{id}")).body(Body::empty()).expect("request")).await;
    assert_eq!(view["state"], "uploading");
    assert_eq!(view["files"][0]["missing"], json!([1, 2]));

    send(&app, put_bytes(&format!("/rest/transfer/{id}/file/{file_id}/chunk/1"), b"efgh")).await;
    send(&app, put_bytes(&format!("/rest/transfer/{id}/file/{file_id}/chunk/2"), b"ij")).await;

    let (status, view) = send(&app, post_json(&format!("/rest/transfer/{id}/complete"), json!({}))).await;
    assert_eq!(status, StatusCode::OK, "second attempt succeeds");
    assert_eq!(view["state"], "available");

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
        put_bytes(&format!("/rest/transfer/{id}/file/{file_id}/chunk/0"), b"toolong"),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "chunk_length_mismatch");

    let (_, view) = send(&app, Request::get(format!("/rest/transfer/{id}")).body(Body::empty()).expect("request")).await;
    assert_eq!(view["files"][0]["missing"], json!([0, 1, 2]));

    tokio::fs::remove_dir_all(&root).await.ok();
}

#[tokio::test]
async fn a_download_limit_is_enforced() {
    let (app, root) = app().await;
    let (_, transfer) = send(&app, post_json("/rest/transfer", json!({ "max_downloads": 1 }))).await;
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
    send(&app, put_bytes(&format!("/rest/transfer/{id}/file/{file_id}/chunk/0"), b"abcd")).await;
    send(&app, post_json(&format!("/rest/transfer/{id}/complete"), json!({}))).await;

    let first = app
        .clone()
        .oneshot(Request::get(format!("/download/{id}/{file_id}")).body(Body::empty()).expect("request"))
        .await
        .expect("first");
    assert_eq!(first.status(), StatusCode::OK);

    let second = app
        .clone()
        .oneshot(Request::get(format!("/download/{id}/{file_id}")).body(Body::empty()).expect("request"))
        .await
        .expect("second");
    assert_eq!(second.status(), StatusCode::FORBIDDEN);

    tokio::fs::remove_dir_all(&root).await.ok();
}

#[tokio::test]
async fn status_reports_the_service_as_healthy() {
    let (app, root) = app().await;
    let (status, body) = send(&app, Request::get("/status").body(Body::empty()).expect("request")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ok");
    tokio::fs::remove_dir_all(&root).await.ok();
}

#[tokio::test]
async fn a_transfer_survives_a_restart() {
    let database =
        std::env::temp_dir().join(format!("sendwerk-restart-{}", uuid::Uuid::new_v4()));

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
        send(&app, put_bytes(&format!("/rest/transfer/{id}/file/{file_id}/chunk/0"), b"abcd")).await;
        let (status, _) = send(&app, post_json(&format!("/rest/transfer/{id}/complete"), json!({}))).await;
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
    let body = response.into_body().collect().await.expect("body").to_bytes();
    assert_eq!(&body[..], b"abcd");

    tokio::fs::remove_dir_all(&root).await.ok();
    tokio::fs::remove_file(&database).await.ok();
}
