//! The named operating profiles switch the scan/encryption trade explicitly.
//! This file is its own test binary, so the process environment is set once
//! before any AppState exists and cannot disturb other tests.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use sendwerk_api::{AppState, router};
use sendwerk_db::Store;
use sendwerk_storage::FileSystemChunked;
use serde_json::{Value, json};
use std::sync::Arc;
use tower::ServiceExt;

async fn make_app() -> (axum::Router, std::path::PathBuf) {
    let database = std::env::temp_dir().join(format!("sendwerk-profile-{}", uuid::Uuid::new_v4()));
    let root = database.with_extension("chunks");
    let store = FileSystemChunked::new(&root).await.expect("store");
    let db = Arc::new(Store::open(&database).expect("db"));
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

async fn status_json(app: &axum::Router) -> Value {
    let response = app
        .clone()
        .oneshot(
            Request::get("/status")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("status");
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    serde_json::from_slice(&bytes).expect("json")
}

async fn create_encrypted(app: &axum::Router) -> StatusCode {
    app.clone()
        .oneshot(
            Request::post("/rest/transfer")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "validity_days": 1, "encrypted": true }).to_string(),
                ))
                .expect("request"),
        )
        .await
        .expect("response")
        .status()
}

#[tokio::test]
async fn scan_first_refuses_encryption_while_e2ee_first_allows_it() {
    unsafe {
        std::env::remove_var("SENDWERK_CLAMAV_ADDR");
        std::env::set_var("SENDWERK_PROFILE", "scan-first");
    }
    let (app, root) = make_app().await;
    let status = status_json(&app).await;
    assert_eq!(status["profile"], "scan-first");
    assert_eq!(status["encryption"], false);
    assert_eq!(create_encrypted(&app).await, StatusCode::BAD_REQUEST);
    tokio::fs::remove_dir_all(&root).await.ok();

    unsafe {
        std::env::set_var("SENDWERK_PROFILE", "e2ee-first");
    }
    let (app, root) = make_app().await;
    let status = status_json(&app).await;
    assert_eq!(status["profile"], "e2ee-first");
    assert_eq!(status["encryption"], true);
    assert_eq!(status["scanner"], false, "a scanner needs plaintext");
    assert_eq!(create_encrypted(&app).await, StatusCode::OK);
    tokio::fs::remove_dir_all(&root).await.ok();

    unsafe {
        std::env::set_var("SENDWERK_PROFILE", "standard");
    }
    let (app, root) = make_app().await;
    assert_eq!(status_json(&app).await["profile"], "standard");
    assert_eq!(create_encrypted(&app).await, StatusCode::OK);
    tokio::fs::remove_dir_all(&root).await.ok();
}
