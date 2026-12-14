//! The abuse form. It reads its recipient from the environment, so these tests
//! live in their own binary: the variable is set once, before any request, and
//! no other test in this process looks at it.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use sendwerk_api::{AppState, router};
use sendwerk_db::Store;
use sendwerk_storage::FileSystemChunked;
use std::sync::{Arc, Once};
use tower::ServiceExt;

static ENV: Once = Once::new();

async fn app() -> axum::Router {
    ENV.call_once(|| {
        // SAFETY: runs once, before the first request of this binary builds any
        // state, and every test in this file wants the same value.
        unsafe { std::env::set_var("SENDWERK_ABUSE_EMAIL", "abuse@example.org") };
    });
    let base = std::env::temp_dir().join(format!("sendwerk-abuse-{}", uuid::Uuid::new_v4()));
    let store = FileSystemChunked::new(&base).await.expect("store");
    let db = Arc::new(Store::open(base.with_extension("db")).expect("db"));
    router(AppState::new(
        Arc::new(store),
        db,
        None,
        sendwerk_core::chunk::DEFAULT_CHUNK_SIZE,
        None,
        false,
    ))
}

async fn send(app: &axum::Router, request: Request<Body>) -> (StatusCode, String) {
    let response = app.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let body = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    (status, String::from_utf8_lossy(&body).into_owned())
}

fn report(body: &str) -> Request<Body> {
    Request::post("/abuse")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from(body.to_string()))
        .expect("request")
}

#[tokio::test]
async fn the_form_names_where_the_report_goes() {
    let app = app().await;
    let (status, page) = send(
        &app,
        Request::get("/abuse").body(Body::empty()).expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(page.contains("abuse@example.org"));
    assert!(page.contains(r#"name="link""#) && page.contains(r#"name="reason""#));
}

#[tokio::test]
async fn a_report_needs_a_link_and_a_reason() {
    let app = app().await;
    let (status, page) = send(&app, report("link=&reason=")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(page.contains("Link"));
    let (status, _) = send(&app, report("link=https%3A%2F%2Fx.example%2Ft%2F1&reason=")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

/// A valid report on an instance that cannot send mail says so, rather than
/// pretending it arrived.
#[tokio::test]
async fn a_report_is_not_acknowledged_when_nothing_can_carry_it() {
    let app = app().await;
    let (status, page) = send(
        &app,
        report("link=https%3A%2F%2Fx.example%2Ft%2F1&reason=Das+ist+Schadsoftware"),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(page.contains("SENDWERK_SMTP_HOST"));
}

/// Anybody can post this form, and each report is a mail: five an hour per
/// network, then a wait.
#[tokio::test]
async fn the_form_cannot_be_used_to_flood_a_mailbox() {
    let app = app().await;
    let mut last = (StatusCode::OK, String::new());
    for n in 0..7 {
        last = send(
            &app,
            report(&format!("link=https%3A%2F%2Fx.example%2F{n}&reason=spam")),
        )
        .await;
    }
    assert_eq!(last.0, StatusCode::TOO_MANY_REQUESTS);
}
