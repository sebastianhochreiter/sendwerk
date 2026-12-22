//! Exercise real router, repository and storage together, with isolated state.
use super::*;
use axum::body::Body;
use axum::http::Request;
use http_body_util::BodyExt;
use tower::ServiceExt;

struct Site {
    state: AppState,
    root: std::path::PathBuf,
}
impl Drop for Site {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
impl Site {
    async fn new() -> Self {
        let root = std::env::temp_dir().join(format!("sendwerk-matrix-{}", uuid::Uuid::new_v4()));
        let store = sendwerk_storage::FileSystemChunked::new(root.join("chunks"))
            .await
            .unwrap();
        let db = Arc::new(Store::open(root.join("db")).unwrap());
        Self {
            state: AppState::new(Arc::new(store), db, None, 4, None, false),
            root,
        }
    }
    async fn call(
        &self,
        method: &str,
        path: &str,
        body: &str,
        headers: &[(&str, &str)],
    ) -> (StatusCode, HeaderMap, String) {
        let mut req = Request::builder().method(method).uri(path);
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let response = router(self.state.clone())
            .oneshot(req.body(Body::from(body.to_owned())).unwrap())
            .await
            .unwrap();
        let (parts, body) = response.into_parts();
        let bytes = body.collect().await.unwrap().to_bytes();
        (
            parts.status,
            parts.headers,
            String::from_utf8_lossy(&bytes).into_owned(),
        )
    }
    async fn json(
        &self,
        path: &str,
        body: serde_json::Value,
        cookie: &str,
    ) -> (StatusCode, serde_json::Value) {
        let (status, _, reply) = self
            .call(
                "POST",
                path,
                &body.to_string(),
                &[("content-type", "application/json"), ("cookie", cookie)],
            )
            .await;
        (status, serde_json::from_str(&reply).unwrap_or_default())
    }
    fn user(&self, email: &str, admin: bool) -> (User, String) {
        let mut user = User::new(email, "Test user", None);
        user.admin = admin;
        self.state.db.upsert_user(&user).unwrap();
        let token = auth::start_session(&self.state.db, &user).unwrap();
        (user, format!("sendwerk_session={token}"))
    }
    fn seed(&self, t: &Transfer) {
        self.state.transfers.insert(t).unwrap();
    }
}
fn transfer(limit: u32) -> Transfer {
    Transfer::new(Validity::default(), DownloadPolicy::new(limit))
}

#[tokio::test]
async fn update_maintenance_allows_health_checks_but_rejects_other_requests() {
    let mut site = Site::new().await;
    let marker = site.root.join("update-maintenance");
    std::fs::write(&marker, b"").unwrap();
    site.state.maintenance_file = Some(marker.clone());

    assert_eq!(
        site.call("GET", "/status", "", &[]).await.0,
        StatusCode::OK
    );
    assert_eq!(
        site.call("GET", "/", "", &[]).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );

    std::fs::remove_file(marker).unwrap();
    assert_ne!(
        site.call("GET", "/", "", &[]).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
}

#[tokio::test]
async fn upload_limits_and_invalid_manifest_leave_transfer_unchanged() {
    let mut site = Site::new().await;
    site.state.max_files = 2;
    site.state.max_transfer_bytes = 8;
    let (owner, cookie) = site.user("owner@example.org", false);
    for body in [
        json!({"password":"abc"}),
        json!({"code_email":"recipient@example.org"}),
        json!({"code_email":"recipient@example.org","password":"abcd"}),
        json!({"recipients":["not-an-email"]}),
    ] {
        let (status, body) = site.json("/rest/transfer", body, &cookie).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
    assert!(
        site.state
            .transfers
            .list_owned(&owner.id)
            .unwrap()
            .is_empty()
    );
    let (status, t) = site.json("/rest/transfer", json!({}), &cookie).await;
    assert_eq!(status, StatusCode::OK);
    let id = t["id"].as_str().unwrap();
    let path = format!("/rest/transfer/{id}/file");
    let (status, f) = site
        .json(&path, json!({"name":"a.txt","size":4}), &cookie)
        .await;
    assert_eq!(status, StatusCode::OK);
    let fid = f["file_id"].as_str().unwrap();
    for (name, size, code) in [
        ("a.txt", 4, "duplicate_file_name"),
        ("b.txt", 5, "transfer_too_large"),
    ] {
        let (_, body) = site
            .json(&path, json!({"name":name,"size":size}), &cookie)
            .await;
        assert_eq!(body["error"], code);
    }
    let (status, second) = site
        .json(&path, json!({"name":"b.txt","size":4}), &cookie)
        .await;
    assert_eq!(status, StatusCode::OK);
    let second_id = second["file_id"].as_str().unwrap();
    assert_eq!(
        site.call("PUT", &format!("{path}/{second_id}/chunk/0"), "efgh", &[])
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        site.json(&path, json!({"name":"c.txt","size":0}), &cookie)
            .await
            .1["error"],
        "too_many_files"
    );
    assert_eq!(
        site.call("PUT", &format!("{path}/{fid}/chunk/1"), "abcd", &[])
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        site.call("PUT", &format!("{path}/{fid}/chunk/0"), "abcd", &[])
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    let complete = format!("/rest/transfer/{id}/complete");
    for body in ["{", &format!(r#"{{"sha256":{{"{fid}":"bad"}}}}"#)] {
        assert_eq!(
            site.call("POST", &complete, body, &[]).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    let list = site
        .call("GET", "/rest/transfers", "", &[("cookie", &cookie)])
        .await;
    assert_eq!(list.0, StatusCode::OK);
    let data: serde_json::Value = serde_json::from_str(&list.2).unwrap();
    assert_eq!(data["transfers"][0]["bytes"], 8);
    let stored = site.state.transfers.list_owned(&owner.id).unwrap();
    assert_eq!(stored[0].files().len(), 2);
    assert_eq!(stored[0].state(), TransferState::Uploading);
    let mut owner = owner;
    owner.quota_bytes = Some(8);
    site.state.db.upsert_user(&owner).unwrap();
    let (_, t) = site.json("/rest/transfer", json!({}), &cookie).await;
    let next = format!("/rest/transfer/{}/file", t["id"].as_str().unwrap());
    assert_eq!(
        site.json(&next, json!({"name":"extra.txt","size":1}), &cookie)
            .await
            .1["error"],
        "quota_exceeded"
    );
    site.state.upload_begins = 1;
    assert_eq!(
        site.json(&next, json!({"name":"extra.txt","size":1}), &cookie)
            .await
            .0,
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[tokio::test]
async fn admin_controls_and_owner_deletion_have_persistent_effects() {
    let site = Site::new().await;
    let (admin, admin_cookie) = site.user("admin@example.org", true);
    let (user, cookie) = site.user("member@example.org", false);
    let mut t = transfer(0);
    t.set_owner(user.id.clone());
    t.add_file("example.txt", 0, 4).unwrap();
    t.complete().unwrap();
    site.seed(&t);
    let id = t.id();
    let quota = format!("/admin/users/{}/quota", user.id);
    let toggle = format!("/admin/users/{}/toggle", user.id);
    for (path, body) in [(&quota, "megabytes=2"), (&toggle, "")] {
        for (c, status) in [
            ("", StatusCode::UNAUTHORIZED),
            (cookie.as_str(), StatusCode::FORBIDDEN),
            (admin_cookie.as_str(), StatusCode::SEE_OTHER),
        ] {
            assert_eq!(
                site.call(
                    "POST",
                    path,
                    body,
                    &[
                        ("cookie", c),
                        ("content-type", "application/x-www-form-urlencoded")
                    ]
                )
                .await
                .0,
                status
            );
        }
    }
    let entry = site.state.db.user_by_id(&user.id).unwrap().unwrap();
    assert!(entry.disabled);
    assert_eq!(entry.quota_bytes, Some(2 * 1024 * 1024));
    let page = site
        .call("GET", "/admin?lang=en", "", &[("cookie", &admin_cookie)])
        .await;
    assert_eq!(page.0, StatusCode::OK);
    assert!(page.2.contains(&user.email));
    assert!(page.2.contains("user.quota"));
    assert_eq!(
        site.call("POST", &toggle, "", &[("cookie", &admin_cookie)])
            .await
            .0,
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        site.call(
            "POST",
            &quota,
            "megabytes=0",
            &[
                ("cookie", &admin_cookie),
                ("content-type", "application/x-www-form-urlencoded")
            ]
        )
        .await
        .0,
        StatusCode::SEE_OTHER
    );
    let entry = site.state.db.user_by_id(&user.id).unwrap().unwrap();
    assert!(!entry.disabled);
    assert_eq!(entry.quota_bytes, None);
    assert!(site.state.db.user_by_id(&admin.id).unwrap().unwrap().admin);
    let (_, new_cookie) = {
        let token = auth::start_session(&site.state.db, &entry).unwrap();
        (entry, format!("sendwerk_session={token}"))
    };
    let page = site
        .call("GET", "/my?lang=en", "", &[("cookie", &new_cookie)])
        .await;
    assert_eq!(page.0, StatusCode::OK);
    assert!(page.2.contains(&id.to_string()));
    assert!(page.2.contains("available"));
    let path = format!("/rest/transfer/{id}");
    let (_, other) = site.user("other@example.org", false);
    assert_eq!(
        site.call("DELETE", &path, "", &[("cookie", &other)])
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        site.call("DELETE", &path, "", &[("cookie", &new_cookie)])
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert!(site.state.transfers.get(id).unwrap().is_none());
}

#[tokio::test]
async fn recipient_pages_obey_lock_expiry_and_download_limit() {
    let site = Site::new().await;
    let mut t = transfer(1);
    let fid = t.add_file("example.txt", 4, 4).unwrap();
    site.state
        .store
        .put_chunk(t.id(), fid, 0, b"test")
        .await
        .unwrap();
    t.receive_chunk(fid, 0).unwrap();
    t.complete().unwrap();
    let password = auth::new_token();
    t.set_password_hash(Some(auth::hash_async(&password).await.unwrap()));
    site.seed(&t);
    let id = t.id();
    let page = format!("/t/{id}/?lang=en");
    let download = format!("/download/{id}/{fid}");
    let view = format!("/t/{id}/view/{fid}");
    let zip = format!("/t/{id}/zip");
    assert_eq!(
        site.call("GET", &page, "", &[]).await.0,
        StatusCode::UNAUTHORIZED
    );
    for path in [&download, &zip] {
        let r = site.call("GET", path, "", &[("accept", "text/html")]).await;
        assert_eq!(r.0, StatusCode::UNAUTHORIZED);
        assert!(r.1["content-type"].to_str().unwrap().contains("text/html"));
    }
    let r = site
        .call(
            "POST",
            &format!("/t/{id}/unlock"),
            &format!("password={password}"),
            &[
                ("content-type", "application/x-www-form-urlencoded"),
                ("x-forwarded-proto", "https"),
            ],
        )
        .await;
    assert_eq!(r.0, StatusCode::SEE_OTHER);
    let set = r.1["set-cookie"].to_str().unwrap();
    assert!(set.contains("Secure"));
    let cookie = set.split(';').next().unwrap();
    let headers = [("cookie", cookie), ("accept", "text/html")];
    let r = site.call("GET", &page, "", &headers).await;
    assert_eq!(r.0, StatusCode::OK);
    assert!(r.2.contains("0 / 1"));
    assert_eq!(
        site.call("GET", &view, "", &headers).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(site.call("GET", &download, "", &headers).await.2, "test");
    assert_eq!(
        site.call("GET", &download, "", &headers).await.0,
        StatusCode::FORBIDDEN
    );
    assert!(
        site.call("GET", &page, "", &headers)
            .await
            .2
            .contains("1 / 1")
    );
    site.state
        .transfers
        .modify(id, &mut |t| {
            t.close();
            Ok(())
        })
        .unwrap();
    assert_eq!(
        site.call("GET", &download, "", &headers).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        site.call("GET", &zip, "", &headers).await.0,
        StatusCode::CONFLICT
    );
    let mut expired = transfer(0);
    let f = expired.add_file("old.txt", 0, 4).unwrap();
    expired.complete().unwrap();
    expired.expire_if_due(expired.expires_at() + time::Duration::seconds(1));
    site.seed(&expired);
    for path in [
        format!("/download/{}/{f}", expired.id()),
        format!("/t/{}/zip", expired.id()),
    ] {
        assert_eq!(
            site.call("GET", &path, "", &[("accept", "text/html")])
                .await
                .0,
            StatusCode::GONE
        );
    }
    let unknown = format!("/t/{}/", transfer(0).id());
    assert_eq!(
        site.call("GET", &unknown, "", &[]).await.0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn scanner_verdict_is_required_before_publication() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    for (reply, status, expected) in [
        ("stream: OK\0", StatusCode::OK, TransferState::Available),
        (
            "stream: test-signature FOUND\0",
            StatusCode::UNPROCESSABLE_ENTITY,
            TransferState::Closed,
        ),
        (
            "unrecognized\0",
            StatusCode::SERVICE_UNAVAILABLE,
            TransferState::Closed,
        ),
    ] {
        let mut site = Site::new().await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        site.state.scanner = Some(listener.local_addr().unwrap().to_string());
        site.state.profile = Profile::ScanFirst;
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut command = [0; 10];
            socket.read_exact(&mut command).await.unwrap();
            assert_eq!(&command, b"zINSTREAM\0");
            let mut data = Vec::new();
            loop {
                let len = socket.read_u32().await.unwrap();
                if len == 0 {
                    break;
                }
                let mut block = vec![0; len as usize];
                socket.read_exact(&mut block).await.unwrap();
                data.extend(block);
            }
            assert_eq!(data, b"test");
            socket.write_all(reply.as_bytes()).await.unwrap();
        });
        let mut t = transfer(0);
        let f = t.add_file("sample.txt", 4, 4).unwrap();
        site.state
            .store
            .put_chunk(t.id(), f, 0, b"test")
            .await
            .unwrap();
        t.receive_chunk(f, 0).unwrap();
        site.seed(&t);
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            site.json(
                &format!("/rest/transfer/{}/complete", t.id()),
                json!({}),
                "",
            ),
        )
        .await
        .unwrap();
        assert_eq!(result.0, status, "{}", result.1);
        task.await.unwrap();
        let stored = site.state.transfers.get(t.id()).unwrap().unwrap();
        assert_eq!(stored.state(), expected);
        assert_eq!(
            stored.receipt().is_some(),
            expected == TransferState::Available
        );
    }
}

#[tokio::test]
async fn demo_access_and_rate_limits_are_isolated_by_state() {
    let mut site = Site::new().await;
    site.state.demo = true;
    for (method, path) in [
        ("GET", "/register"),
        ("GET", "/login"),
        ("POST", "/auth/register"),
        ("POST", "/auth/login"),
    ] {
        let response = site
            .call(
                method,
                path,
                "email=demo@example.org&password=abcd",
                &[("content-type", "application/x-www-form-urlencoded")],
            )
            .await;
        assert_eq!(response.0, StatusCode::SEE_OTHER);
    }
    for body in [json!({}), json!({"validity_days":20})] {
        let (status, data) = site.json("/rest/transfer", body, "").await;
        assert_eq!(status, StatusCode::OK);
        let id: TransferId = serde_json::from_value(data["id"].clone()).unwrap();
        assert_eq!(
            site.state
                .transfers
                .get(id)
                .unwrap()
                .unwrap()
                .validity()
                .days(),
            1
        );
    }
    site.state.auth_required = true;
    assert_eq!(
        site.call("GET", "/register?lang=en", "", &[]).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        site.call(
            "POST",
            "/auth/register",
            "email=demo@example.org&password=abcd",
            &[("content-type", "application/x-www-form-urlencoded")]
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(site.call("GET", "/", "", &[]).await.1["location"], "/login");
    site.state.access_code = Some("test-access".into());
    assert_eq!(site.call("GET", "/", "", &[]).await.0, StatusCode::OK);
    let resp = site
        .call(
            "GET",
            "/?code=test-access",
            "",
            &[("x-forwarded-proto", "https")],
        )
        .await;
    assert_eq!(resp.0, StatusCode::SEE_OTHER);
    assert!(resp.1["set-cookie"].to_str().unwrap().contains("Secure"));
    let now = OffsetDateTime::now_utc().unix_timestamp();
    let block = site.state.block_of(&HeaderMap::new(), None);
    for _ in 0..auth::LOGIN_LIMIT {
        site.state.login_limit.check(&block, now).unwrap();
    }
    let response = site
        .call(
            "POST",
            "/auth/login",
            "email=demo@example.org&password=abcd",
            &[("content-type", "application/x-www-form-urlencoded")],
        )
        .await;
    assert_eq!(response.0, StatusCode::TOO_MANY_REQUESTS);
    assert!(response.1.contains_key("retry-after"));
    for (suffix, limit, path, body) in [
        (
            "code",
            auth::LOGIN_LIMIT,
            "/code",
            "email=a@example.org&code=12345678",
        ),
        ("resend", 5, "/code/resend", "email=a@example.org"),
    ] {
        for _ in 0..limit {
            site.state
                .code_limit
                .check_with(
                    &format!("{block}|{suffix}"),
                    now,
                    limit,
                    auth::LOGIN_WINDOW_SECONDS,
                )
                .unwrap();
        }
        assert_eq!(
            site.call(
                "POST",
                path,
                body,
                &[("content-type", "application/x-www-form-urlencoded")]
            )
            .await
            .0,
            StatusCode::TOO_MANY_REQUESTS
        );
    }
}

#[test]
fn display_units_months_and_media_types_are_stable() {
    use time::Month::*;
    for (month, expected) in [
        (January, "Jan"),
        (February, "Feb"),
        (March, "Mar"),
        (April, "Apr"),
        (May, "May"),
        (June, "Jun"),
        (July, "Jul"),
        (August, "Aug"),
        (September, "Sep"),
        (October, "Oct"),
        (November, "Nov"),
        (December, "Dec"),
    ] {
        assert_eq!(month_en(month), expected);
    }
    for (bytes, want) in [
        (1, "1 B"),
        (1024, "1.0 KB"),
        (1048576, "1.0 MB"),
        (1073741824, "1.00 GB"),
    ] {
        assert_eq!(human_size(bytes), want);
    }
    for (name, kind) in [
        ("x.JPG", "image/jpeg"),
        ("x.gif", "image/gif"),
        ("x.webp", "image/webp"),
        ("x.avif", "image/avif"),
        ("x.pdf", "application/pdf"),
        ("x.m4v", "video/mp4"),
        ("x.webm", "video/webm"),
        ("x.mp3", "audio/mpeg"),
        ("x.m4a", "audio/mp4"),
        ("x.ogg", "audio/ogg"),
        ("x.csv", "text/plain; charset=utf-8"),
    ] {
        assert_eq!(content_type_for(name), kind);
    }
}

#[tokio::test]
async fn request_uploads_enforce_password_budget_and_preview_lifecycle() {
    use sendwerk_db::RequestRepository;
    let site = Site::new().await;
    let (owner, cookie) = site.user("requester@example.org", false);
    let password = auth::new_token();
    let mut request = sendwerk_core::FileRequest::new(
        "request-id".into(),
        "request-token".into(),
        owner.id.clone(),
        owner.email.clone(),
        "Example request".into(),
        "Send files".into(),
        10,
        sendwerk_core::RequestRules {
            total_bytes: 8,
            password_hash: auth::hash_async(&password).await.unwrap(),
            ..Default::default()
        },
    )
    .unwrap();
    request.lang = "en".into();
    site.state.db.insert_request(&request).unwrap();
    let base = "/r/request-token";
    let begin = format!("{base}/begin");
    let done = format!("{base}/done");
    assert_eq!(
        site.json(&begin, json!({"files":[]}), "").await.0,
        StatusCode::UNAUTHORIZED
    );
    let unlock = site
        .call(
            "POST",
            &format!("{base}/unlock"),
            &format!("password={password}"),
            &[
                ("content-type", "application/x-www-form-urlencoded"),
                ("x-forwarded-proto", "https"),
                ("cookie", "sendwerk_lang=en"),
            ],
        )
        .await;
    assert_eq!(unlock.0, StatusCode::SEE_OTHER);
    let set = unlock.1["set-cookie"].to_str().unwrap();
    assert!(set.contains("Secure"));
    let guest = set.split(';').next().unwrap();
    let headers = [("cookie", guest)];
    assert_eq!(
        site.json(&begin, json!({"files":[]}), guest).await.0,
        StatusCode::BAD_REQUEST
    );
    let (status, result) = site
        .json(
            &begin,
            json!({"files":[{"name":"a.jpg","size":4},{"name":"b.txt","size":4}]}),
            guest,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let id = result["transfer"].as_str().unwrap();
    assert_eq!(
        site.json(&begin, json!({"files":[{"name":"c.txt","size":1}]}), guest)
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        site.json(&done, json!({"transfer":id}), guest).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        site.json(&done, json!({"transfer":id}), "").await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        site.json(&done, json!({"transfer":transfer(0).id()}), guest)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    for f in result["files"].as_array().unwrap() {
        let fid = f["file_id"].as_str().unwrap();
        let put = format!("{base}/{fid}/0");
        let preview = format!("{base}/file/{fid}/view");
        assert_eq!(
            site.call("GET", &preview, "", &headers).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            site.call("PUT", &put, "test", &[]).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            site.call("PUT", &put, "test", &headers).await.0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            site.call("PUT", &format!("{base}/{fid}/1"), "test", &headers)
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        site.json(&done, json!({"transfer":id}), guest).await.0,
        StatusCode::OK
    );
    for (f, kind) in result["files"]
        .as_array()
        .unwrap()
        .iter()
        .zip(["image/jpeg", "text/plain; charset=utf-8"])
    {
        let fid = f["file_id"].as_str().unwrap();
        let preview = format!("{base}/file/{fid}/view");
        let r = site.call("GET", &preview, "", &headers).await;
        assert_eq!(r.0, StatusCode::OK);
        assert_eq!(r.1["content-type"], kind);
        assert_eq!(r.2, "test");
        assert_eq!(
            site.call("GET", &preview, "", &[]).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            site.call("PUT", &format!("{base}/{fid}/0"), "test", &headers)
                .await
                .0,
            StatusCode::CONFLICT
        );
    }
    let close = "/requests/request-id/close";
    assert_eq!(
        site.call("POST", close, "", &[]).await.0,
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        site.call("POST", close, "", &[("cookie", &cookie)]).await.0,
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        site.json(
            &begin,
            json!({"files":[{"name":"new.txt","size":1}]}),
            guest
        )
        .await
        .0,
        StatusCode::GONE
    );
    assert!(
        site.state
            .db
            .request_by_token("request-token")
            .unwrap()
            .unwrap()
            .closed
    );
}

#[test]
fn account_messages_are_localized_and_unknown_values_are_escaped() {
    let translations = [
        (
            "deleted",
            "Transfer und Dateien sind gelöscht.",
            "Transfer and files are deleted.",
        ),
        (
            "sent",
            "Die Mail ist erneut unterwegs.",
            "The mail is on its way again.",
        ),
        (
            "norecipients",
            "Für diesen Transfer gibt es keine Empfänger.",
            "This transfer has no recipients.",
        ),
        (
            "nomail",
            "Der Mailversand ist auf dieser Instanz nicht eingerichtet.",
            "Mail is not configured on this instance.",
        ),
        (
            "denied",
            "Das ist nicht Ihr Transfer.",
            "That transfer belongs to someone else.",
        ),
        (
            "extended",
            "Der Transfer läuft jetzt länger.",
            "The transfer now lasts longer.",
        ),
        (
            "limit",
            "Länger als 20 Tage ab heute geht nicht.",
            "It cannot last longer than 20 days from today.",
        ),
        (
            "gone",
            "Der Transfer ist abgelaufen oder noch nicht fertig, er lässt sich nicht verlängern.",
            "The transfer has expired or is not finished, it cannot be extended.",
        ),
        (
            "voucher_created",
            "Der Gastzugang ist angelegt.",
            "The guest voucher is created.",
        ),
        (
            "voucher_revoked",
            "Der Gastzugang ist widerrufen.",
            "The guest voucher is revoked.",
        ),
        (
            "voucher_denied",
            "Diesen Gastzugang dürfen Sie nicht ändern.",
            "You cannot change that guest voucher.",
        ),
        (
            "bad_voucher",
            "Bitte prüfen Sie die Angaben für den Gastzugang.",
            "Please check the guest voucher fields.",
        ),
        (
            "notfound",
            "Den Transfer gibt es nicht mehr.",
            "That transfer does not exist.",
        ),
        (
            "recipient_revoked",
            "Der Empfängerlink ist widerrufen.",
            "The recipient link is revoked.",
        ),
        (
            "recipient_limit",
            "Das Downloadlimit des Empfängerlinks ist gespeichert.",
            "The download limit of the recipient link is saved.",
        ),
        (
            "recipient_unknown",
            "Diesen Empfänger gibt es bei dem Transfer nicht.",
            "There is no such recipient on that transfer.",
        ),
        (
            "bad_key",
            "Bitte einen Namen und mindestens einen Scope wählen.",
            "Please choose a name and at least one scope.",
        ),
        (
            "key_revoked",
            "Der API-Schlüssel ist widerrufen.",
            "The API key is revoked.",
        ),
        (
            "key_denied",
            "Diesen API-Schlüssel dürfen Sie nicht ändern.",
            "You cannot change that API key.",
        ),
    ];
    for (code, de, en) in translations {
        for (lang, message) in [("de", de), ("en", en)] {
            let page = ui::my_page(&ui::copy_for(lang), &[], &[], &[], "/files", Some(code));
            assert!(page.contains(message), "{lang}: {code}");
        }
    }
    let page = ui::my_page(
        &ui::copy_for("en"),
        &[],
        &[],
        &[],
        "",
        Some("<script>alert(1)</script>"),
    );
    assert!(page.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    assert!(!page.contains("<script>alert(1)</script>"));
}

#[tokio::test]
async fn revoked_recipient_links_lose_access_even_with_an_existing_cookie() {
    let site = Site::new().await;
    let (owner, cookie) = site.user("sender@example.org", false);
    let mut t = transfer(0);
    t.set_owner(owner.id.clone());
    t.set_recipients(vec!["receiver@example.org".into()])
        .unwrap();
    t.ensure_grants(
        &[("receiver@example.org".into(), "guest-token".into())],
        OffsetDateTime::now_utc(),
    );
    let f = t.add_file("hidden.txt", 4, 4).unwrap();
    site.state
        .store
        .put_chunk(t.id(), f, 0, b"test")
        .await
        .unwrap();
    t.receive_chunk(f, 0).unwrap();
    t.complete().unwrap();
    site.seed(&t);
    let id = t.id();
    let page = format!("/t/{id}/");
    assert_eq!(
        site.call("GET", &format!("{page}?g=wrong"), "", &[])
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    let resp = site
        .call(
            "GET",
            &format!("{page}?g=guest-token"),
            "",
            &[("x-forwarded-proto", "https")],
        )
        .await;
    assert_eq!(resp.0, StatusCode::SEE_OTHER);
    let set = resp.1["set-cookie"].to_str().unwrap();
    assert!(set.contains("Secure"));
    let guest = set.split(';').next().unwrap();
    assert!(
        site.call("GET", &page, "", &[("cookie", guest)])
            .await
            .2
            .contains("hidden.txt")
    );
    site.state
        .transfers
        .modify(id, &mut |t| {
            t.revoke_grant("receiver@example.org", OffsetDateTime::now_utc())
        })
        .unwrap();
    assert_eq!(
        site.call("GET", &format!("{page}?g=guest-token"), "", &[])
            .await
            .0,
        StatusCode::GONE
    );
    for path in [
        &page,
        &format!("/t/{id}/zip"),
        &format!("/download/{id}/{f}"),
    ] {
        assert_eq!(
            site.call("GET", path, "", &[("cookie", guest)]).await.0,
            StatusCode::GONE
        );
    }
    let rest = format!("/rest/transfer/{id}");
    let guest_view = site.call("GET", &rest, "", &[("cookie", guest)]).await;
    assert!(!guest_view.2.contains("hidden.txt"));
    let owner_view = site.call("GET", &rest, "", &[("cookie", &cookie)]).await;
    assert!(owner_view.2.contains("hidden.txt"));
    assert_eq!(
        site.state.transfers.get(id).unwrap().unwrap().downloads(),
        0
    );
}

#[tokio::test]
async fn incomplete_and_missing_transfers_cannot_be_extended_or_resent() {
    let site = Site::new().await;
    let (owner, cookie) = site.user("sender@example.org", false);
    let mut t = transfer(0);
    t.set_owner(owner.id);
    t.add_file("pending.txt", 4, 4).unwrap();
    site.seed(&t);
    let id = t.id();
    for action in ["resend", "extend", "delete"] {
        assert_eq!(
            site.call("POST", &format!("/my/{id}/{action}"), "", &[])
                .await
                .1["location"],
            "/login"
        );
        assert_eq!(
            site.call(
                "POST",
                &format!("/my/{}/{action}", transfer(0).id()),
                "",
                &[("cookie", &cookie)]
            )
            .await
            .1["location"],
            "/my?ok=notfound"
        );
    }
    assert_eq!(
        site.call(
            "POST",
            &format!("/my/{id}/resend"),
            "",
            &[("cookie", &cookie)]
        )
        .await
        .1["location"],
        "/my?ok=norecipients"
    );
    assert_eq!(
        site.call(
            "POST",
            &format!("/my/{id}/extend"),
            "",
            &[("cookie", &cookie)]
        )
        .await
        .1["location"],
        "/my?ok=gone"
    );
    assert_eq!(
        site.call(
            "POST",
            &format!("/my/{id}/delete"),
            "",
            &[("cookie", &cookie)]
        )
        .await
        .1["location"],
        "/my?ok=deleted"
    );
    assert!(site.state.transfers.get(id).unwrap().is_none());
}

#[test]
fn revoked_actions_and_links_are_not_rendered_in_the_account_page() {
    let vouchers = [
        ui::MyVoucher {
            id: "active-id".into(),
            label: "".into(),
            link: "https://example.org/active".into(),
            expires: "2027".into(),
            uses: 0,
            max_uses: 2,
            active: true,
            revoked: false,
        },
        ui::MyVoucher {
            id: "revoked-id".into(),
            label: "Revoked invitation".into(),
            link: "https://example.org/revoked".into(),
            expires: "2027".into(),
            uses: 1,
            max_uses: 2,
            active: false,
            revoked: true,
        },
        ui::MyVoucher {
            id: "expired-id".into(),
            label: "Expired invitation".into(),
            link: "https://example.org/expired".into(),
            expires: "2025".into(),
            uses: 0,
            max_uses: 2,
            active: false,
            revoked: false,
        },
    ];
    let keys = [
        ui::MyKey {
            id: "key-active".into(),
            name: "Automation".into(),
            scopes: "transfer:read".into(),
            created: "2026".into(),
            last_used: "2026".into(),
            revoked: false,
        },
        ui::MyKey {
            id: "key-revoked".into(),
            name: "Old key".into(),
            scopes: "transfer:read".into(),
            created: "2026".into(),
            last_used: "".into(),
            revoked: true,
        },
    ];
    let row = ui::MyTransfer {
        id: "example-transfer".into(),
        state: "available".into(),
        files: 1,
        bytes: 1024,
        downloads: 1,
        expires: "2027".into(),
        link: "https://example.org/t/test".into(),
        grants: vec![
            ui::MyGrant {
                email: "active@example.org".into(),
                link: "https://example.org/recipient-active".into(),
                downloads: 1,
                max_downloads: 3,
                revoked: false,
            },
            ui::MyGrant {
                email: "default@example.org".into(),
                link: "https://example.org/recipient-default".into(),
                downloads: 0,
                max_downloads: 0,
                revoked: false,
            },
            ui::MyGrant {
                email: "revoked@example.org".into(),
                link: "https://example.org/recipient-revoked".into(),
                downloads: 0,
                max_downloads: 0,
                revoked: true,
            },
        ],
    };
    for lang in ["de", "en"] {
        let page = ui::my_page(
            &ui::copy_for(lang),
            std::slice::from_ref(&row),
            &vouchers,
            &keys,
            "/files",
            None,
        );
        for visible in [
            "/files/vouchers/active-id/revoke",
            "/files/apikeys/key-active/revoke",
            "https://example.org/recipient-active",
            "1 / 3",
            "Revoked invitation",
            "Expired invitation",
        ] {
            assert!(page.contains(visible), "{visible}");
        }
        for hidden in [
            "/files/vouchers/revoked-id/revoke",
            "https://example.org/revoked",
            "/files/apikeys/key-revoked/revoke",
            "https://example.org/recipient-revoked",
        ] {
            assert!(!page.contains(hidden), "{hidden}");
        }
    }
}

#[tokio::test]
async fn request_invitations_and_upload_notices_reach_the_right_mailboxes() {
    use sendwerk_db::RequestRepository;
    let (port, mut messages, relay) = super::mail_coverage_tests::relay().await;
    let mut site = Site::new().await;
    let mut mailer = super::mail_coverage_tests::config();
    mailer.port = port;
    site.state.mailer = Some(mailer);
    site.state.base_url = "https://example.org/files".into();
    let (owner, cookie) = site.user("requester@example.org", false);
    for lang in ["de", "en"] {
        let form = format!(
            "title=Example+{lang}&days=5&notify=1&preview=1&invited=guest%40example.org%2Cinvalid&lang={lang}"
        );
        let resp = site
            .call(
                "POST",
                "/requests",
                &form,
                &[
                    ("cookie", &cookie),
                    ("content-type", "application/x-www-form-urlencoded"),
                ],
            )
            .await;
        assert_eq!(resp.0, StatusCode::SEE_OTHER);
        let id = resp.1["location"]
            .to_str()
            .unwrap()
            .rsplit('/')
            .next()
            .unwrap();
        let request = site.state.db.get_request(id).unwrap().unwrap();
        assert_eq!(request.owner, owner.id);
        assert_eq!(request.invited, vec!["guest@example.org"]);
        let (to, raw) = tokio::time::timeout(std::time::Duration::from_secs(5), messages.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(to.contains("guest@example.org"));
        assert!(
            raw.replace("=\r\n", "")
                .contains(&format!("/r/{}", request.token))
        );
        let base = format!("/r/{}", request.token);
        let (status, result) = site
            .json(
                &format!("{base}/begin"),
                json!({"files":[{"name":"example.txt","size":4}]}),
                "",
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        let tid = result["transfer"].as_str().unwrap();
        let fid = result["files"][0]["file_id"].as_str().unwrap();
        assert_eq!(
            site.call("PUT", &format!("{base}/{fid}/0"), "test", &[])
                .await
                .0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            site.json(&format!("{base}/done"), json!({"transfer":tid}), "")
                .await
                .0,
            StatusCode::OK
        );
        let (to, raw) = tokio::time::timeout(std::time::Duration::from_secs(5), messages.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(to.contains("requester@example.org"));
        let raw = raw.replace("=\r\n", "");
        assert!(raw.contains("example.txt"));
        assert!(raw.contains(&format!("/requests/{id}")));
        assert!(
            site.state
                .db
                .get_request(id)
                .unwrap()
                .unwrap()
                .last_notice
                .is_some()
        );
    }
    relay.abort();
}

#[tokio::test]
async fn sender_can_resend_recipient_links_and_receives_only_one_download_notice() {
    let (port, mut messages, relay) = super::mail_coverage_tests::relay().await;
    let mut site = Site::new().await;
    let mut mailer = super::mail_coverage_tests::config();
    mailer.port = port;
    site.state.mailer = Some(mailer);
    let (_owner, cookie) = site.user("sender@example.org", false);
    let (status, t) = site
        .json(
            "/rest/transfer",
            json!({"recipients":["recipient@example.org"],"lang":"en"}),
            &cookie,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let id = t["id"].as_str().unwrap();
    let typed_id: TransferId = id.parse().unwrap();
    let (status, f) = site
        .json(
            &format!("/rest/transfer/{id}/file"),
            json!({"name":"example.txt","size":4}),
            &cookie,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let fid = f["file_id"].as_str().unwrap();
    assert_eq!(
        site.call(
            "PUT",
            &format!("/rest/transfer/{id}/file/{fid}/chunk/0"),
            "test",
            &[]
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        site.json(&format!("/rest/transfer/{id}/complete"), json!({}), &cookie)
            .await
            .0,
        StatusCode::OK
    );
    let grant = site
        .state
        .transfers
        .get(typed_id)
        .unwrap()
        .unwrap()
        .grants()[0]
        .token
        .clone();
    for i in 0..2 {
        let (to, raw) = tokio::time::timeout(std::time::Duration::from_secs(5), messages.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(to.contains("recipient@example.org"));
        assert!(raw.replace("=\r\n", "").contains(&grant));
        if i == 0 {
            assert_eq!(
                site.call(
                    "POST",
                    &format!("/my/{id}/resend"),
                    "",
                    &[("cookie", &cookie)]
                )
                .await
                .1["location"],
                "/my?ok=sent"
            );
        }
    }
    let resp = site
        .call("GET", &format!("/t/{id}/?g={grant}"), "", &[])
        .await;
    let guest = resp.1["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    for _ in 0..2 {
        assert_eq!(
            site.call(
                "GET",
                &format!("/download/{id}/{fid}"),
                "",
                &[("cookie", guest)]
            )
            .await
            .2,
            "test"
        );
    }
    let (to, raw) = tokio::time::timeout(std::time::Duration::from_secs(5), messages.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(to.contains("sender@example.org"));
    assert!(raw.contains("Your files were downloaded"));
    assert!(raw.contains("example.txt"));
    assert!(
        site.state
            .transfers
            .get(typed_id)
            .unwrap()
            .unwrap()
            .notified_download()
    );
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(250), messages.recv())
            .await
            .is_err()
    );
    relay.abort();
}

#[tokio::test]
async fn mail_diagnostics_are_admin_only_rate_limited_and_use_the_configured_relay() {
    let mut site = Site::new().await;
    let (port, mut messages, relay) = crate::mail_coverage_tests::relay().await;
    let mut config = crate::mail_coverage_tests::config();
    config.port = port;
    config.password = auth::new_token();
    let secret = config.password.clone();
    site.state.mailer = Some(config);
    let (_, admin) = site.user("mail-admin@example.org", true);
    let (_, member) = site.user("member@example.org", false);
    for (cookie, expected) in [
        ("", StatusCode::UNAUTHORIZED),
        (member.as_str(), StatusCode::FORBIDDEN),
    ] {
        assert_eq!(
            site.call("GET", "/admin/mail", "", &[("cookie", cookie)])
                .await
                .0,
            expected
        );
        assert_eq!(
            site.json("/admin/mail/test", json!({"kind":"basic"}), cookie)
                .await
                .0,
            expected
        );
    }
    let (status, _, page) = site
        .call("GET", "/admin/mail", "", &[("cookie", &admin)])
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(page.contains("mail-admin@example.org"));
    assert!(page.contains("Resend") && page.contains("Brevo"));
    assert!(page.contains("https://werkmail.eu/join"));
    assert!(page.contains("https://werkmail.eu/start"));
    assert!(page.contains("SENDWERK_SMTP_HOST=smtp.werkmail.eu"));
    assert!(page.contains("id=\"copy-werkmail\""));
    assert!(!page.contains(&secret));
    assert_eq!(
        site.json("/admin/mail/test", json!({"kind":"invalid"}), &admin)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    let (status, json) = site
        .json("/admin/mail/test", json!({"kind":"connection"}), &admin)
        .await;
    assert_eq!(status, StatusCode::OK, "{json}");
    for kind in ["basic", "transfer", "code", "reminder", "newsletter"] {
        let (status, json) = site
            .json(
                "/admin/mail/test",
                json!({"kind":kind,"lang":"en","to":"outsider@example.org"}),
                &admin,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{json}");
        let (recipient, message) =
            tokio::time::timeout(std::time::Duration::from_secs(3), messages.recv())
                .await
                .unwrap()
                .unwrap();
        assert!(recipient.contains("mail-admin@example.org"), "{recipient}");
        assert!(message.contains("[TEST]"), "{message}");
        assert!(!message.contains("outsider@example.org"));
    }
    assert_eq!(site.state.db.count().unwrap(), 0);
    for _ in 0..6 {
        assert_eq!(
            site.json("/admin/mail/test", json!({"kind":"connection"}), &admin)
                .await
                .0,
            StatusCode::OK
        );
    }
    assert_eq!(
        site.json("/admin/mail/test", json!({"kind":"basic"}), &admin)
            .await
            .0,
        StatusCode::TOO_MANY_REQUESTS
    );
    site.state.mailer = None;
    assert_eq!(
        site.json("/admin/mail/test", json!({"kind":"basic"}), &admin)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    site.state.demo = true;
    assert_eq!(
        site.call("GET", "/admin/mail", "", &[("cookie", &admin)])
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    relay.abort();
}
