use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use http_body_util::BodyExt;
use sendwerk_api::{AppState, router};
use sendwerk_db::{Store, TransferRepository, User};
use sendwerk_storage::{ChunkStore, FileSystemChunked};
use serde_json::{Value, json};
use std::sync::Arc;
use tower::ServiceExt;

async fn call(
    app: &axum::Router,
    method: &str,
    path: &str,
    user: &str,
    body: Value,
) -> (StatusCode, Value) {
    let (status, bytes) = raw(app, method, path, user, body.to_string()).await;
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn raw(
    app: &axum::Router,
    method: &str,
    path: &str,
    user: &str,
    body: String,
) -> (StatusCode, Vec<u8>) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("cookie", format!("sendwerk_session={user}"))
                .header("content-type", "application/json")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    (
        status,
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
}

async fn bearer(app: &axum::Router, method: &str, path: &str, user: &str) -> StatusCode {
    app.clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("Authorization", format!("Bearer swk_{user}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
        .status()
}

#[tokio::test]
async fn organization_roles_team_isolation_revocation_and_retention_are_enforced() {
    let path = std::env::temp_dir().join(format!("sendwerk-org-{}", uuid::Uuid::new_v4()));
    let root = path.with_extension("chunks");
    let db = Arc::new(Store::open(&path).unwrap());
    for name in ["owner", "admin", "member", "viewer", "outsider"] {
        let mut u = User::new(&format!("{name}@example.org"), name, None);
        u.admin = name == "owner" || name == "outsider";
        db.upsert_user(&u).unwrap();
        db.create_session(&sendwerk_core::sha256_hex(name.as_bytes()), &u.id, i64::MAX)
            .unwrap();
        db.insert_api_key(&sendwerk_db::ApiKey {
            id: format!("key-{name}"),
            owner: u.id.clone(),
            email: u.email.clone(),
            name: "fixture".into(),
            key_hash: sendwerk_core::sha256_hex(format!("swk_{name}").as_bytes()),
            scopes: vec!["admin".into()],
            created_at: 0,
            expires_at: None,
            revoked_at: None,
            last_used_at: None,
        })
        .unwrap();
    }
    let store = Arc::new(FileSystemChunked::new(&root).await.unwrap());
    let app = router(AppState::new(
        store.clone(),
        db.clone(),
        None,
        4,
        None,
        false,
    ));
    let base = "/rest/organizations";
    for (user, body, expected) in [
        ("", json!({"name":"A"}), StatusCode::UNAUTHORIZED),
        ("owner", json!({"name":" "}), StatusCode::BAD_REQUEST),
    ] {
        assert_eq!(call(&app, "POST", base, user, body).await.0, expected);
    }
    let (status, org) = call(
        &app,
        "POST",
        base,
        "owner",
        json!({"name":"Research <team>"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{org}");
    let id = org["id"].as_str().unwrap();
    let org_path = format!("{base}/{id}");
    let members = format!("{org_path}/members");
    let teams = format!("{org_path}/teams");
    let retention = format!("{org_path}/retention");
    let transfers = format!("{org_path}/transfers");
    for (actor, target, role, expected) in [
        ("outsider", "owner", "member", StatusCode::FORBIDDEN),
        ("owner", "owner", "member", StatusCode::FORBIDDEN),
        ("owner", "admin", "admin", StatusCode::OK),
        ("admin", "member", "admin", StatusCode::FORBIDDEN),
        ("admin", "member", "member", StatusCode::OK),
        ("admin", "viewer", "viewer", StatusCode::OK),
        ("member", "outsider", "member", StatusCode::FORBIDDEN),
    ] {
        let (status, value) = call(
            &app,
            "POST",
            &members,
            actor,
            json!({"email":format!("{target}@example.org"),"role":role}),
        )
        .await;
        assert_eq!(status, expected, "{actor}: {value}");
    }
    assert_eq!(
        call(
            &app,
            "POST",
            &members,
            "owner",
            json!({"email":"member@example.org"})
        )
        .await
        .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        call(
            &app,
            "POST",
            &members,
            "owner",
            json!({"email":"no@example.org","role":"member"})
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        call(&app, "POST", &teams, "member", json!({"name":"secret"}))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let (status, org) = call(&app, "POST", &teams, "admin", json!({"name":"Private"})).await;
    assert_eq!(status, StatusCode::OK);
    let team = org["teams"].as_object().unwrap().keys().next().unwrap();
    let team_members = format!("{teams}/{team}/members");
    for (target, role, expected) in [
        ("outsider", "member", StatusCode::BAD_REQUEST),
        ("member", "admin", StatusCode::BAD_REQUEST),
        ("viewer", "member", StatusCode::OK),
        ("member", "viewer", StatusCode::OK),
    ] {
        assert_eq!(
            call(
                &app,
                "POST",
                &team_members,
                "admin",
                json!({"email":format!("{target}@example.org"),"role":role})
            )
            .await
            .0,
            expected
        );
    }
    let policy = json!({"max_transfer_days":3,"metadata_days":2,"draft_hours":1});
    assert_eq!(
        call(
            &app,
            "POST",
            &retention,
            "owner",
            json!({"max_transfer_days":0,"metadata_days":2,"draft_hours":1})
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        call(&app, "POST", &retention, "member", policy.clone())
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(&app, "POST", &retention, "admin", policy.clone())
            .await
            .0,
        StatusCode::OK
    );
    let (_, list) = call(&app, "GET", base, "member", Value::Null).await;
    assert_eq!(list[0]["members"].as_object().unwrap().len(), 1);
    let (_, list) = call(&app, "GET", base, "outsider", Value::Null).await;
    assert_eq!(list, json!([]));
    let create = "/rest/transfer";
    for (user, body, expected) in [
        ("", json!({"organization_id":id}), StatusCode::UNAUTHORIZED),
        ("member", json!({"team_id":team}), StatusCode::BAD_REQUEST),
        (
            "outsider",
            json!({"organization_id":id}),
            StatusCode::FORBIDDEN,
        ),
        (
            "member",
            json!({"organization_id":id,"team_id":team}),
            StatusCode::FORBIDDEN,
        ),
        (
            "viewer",
            json!({"organization_id":id}),
            StatusCode::FORBIDDEN,
        ),
        (
            "owner",
            json!({"organization_id":id,"team_id":"wrong"}),
            StatusCode::FORBIDDEN,
        ),
        (
            "owner",
            json!({"organization_id":id,"validity_days":4}),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        assert_eq!(call(&app, "POST", create, user, body).await.0, expected);
    }
    let (status, t) = call(
        &app,
        "POST",
        create,
        "owner",
        json!({"organization_id":id,"team_id":team}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{t}");
    assert_eq!(t["validity_days"], 3);
    let tid = t["id"].as_str().unwrap();
    let transfer = format!("{create}/{tid}");
    let file = format!("{transfer}/file");
    let complete = format!("{transfer}/complete");
    for user in ["outsider", "viewer", "member"] {
        assert_eq!(
            call(&app, "POST", &file, user, json!({"name":"a.txt","size":4}))
                .await
                .0,
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        call(&app, "GET", &transfer, "outsider", Value::Null)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(&app, "GET", &transfer, "viewer", Value::Null).await.0,
        StatusCode::OK
    );
    assert_eq!(
        call(
            &app,
            "POST",
            &team_members,
            "owner",
            json!({"email":"member@example.org","role":"member"})
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        bearer(&app, "GET", &transfer, "viewer").await,
        StatusCode::OK
    );
    assert_eq!(
        call(
            &app,
            "POST",
            &team_members,
            "owner",
            json!({"email":"member@example.org"})
        )
        .await
        .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        bearer(&app, "GET", &transfer, "outsider").await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        bearer(&app, "DELETE", &transfer, "viewer").await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        bearer(&app, "GET", base, "owner").await,
        StatusCode::FORBIDDEN
    );
    let (status, f) = call(
        &app,
        "POST",
        &file,
        "member",
        json!({"name":"a.txt","size":4,"chunk_size":4}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{f}");
    let chunk = format!("{file}/{}/chunk/0", f["file_id"].as_str().unwrap());
    assert_eq!(
        raw(&app, "PUT", &chunk, "viewer", "data".into()).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        raw(&app, "PUT", &chunk, "member", "data".into()).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        raw(&app, "PUT", &chunk, "member", "data".into()).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        raw(&app, "PUT", &chunk, "member", "evil".into()).await.0,
        StatusCode::BAD_REQUEST
    );
    let parsed_file = f["file_id"].as_str().unwrap().parse().unwrap();
    assert_eq!(
        store
            .get_chunk(tid.parse().unwrap(), parsed_file, 0)
            .await
            .unwrap(),
        b"data"
    );
    assert_eq!(
        call(&app, "POST", &complete, "viewer", json!({})).await.0,
        StatusCode::FORBIDDEN
    );
    // Simulate revocation after the initial permission check and before publish.
    let actor = db.user_by_email("member@example.org").unwrap().unwrap().id;
    let parsed = tid.parse().unwrap();
    assert!(
        db.organization(id)
            .unwrap()
            .unwrap()
            .role(&actor, Some(team))
            .unwrap()
            .write()
    );
    assert_eq!(
        call(
            &app,
            "POST",
            &team_members,
            "owner",
            json!({"email":"member@example.org","role":null})
        )
        .await
        .0,
        StatusCode::OK
    );
    db.enable_webhooks();
    let mut publish = |t: &mut sendwerk_core::Transfer| {
        t.complete()?;
        t.set_receipt(Some("would-be receipt".into()));
        Ok(Some(sendwerk_db::AuditEntry {
            at: 1,
            transfer_id: tid.into(),
            kind: "transfer.completed".into(),
            actor: actor.clone(),
            file_id: None,
            file_name: None,
            detail: None,
        }))
    };
    assert!(matches!(
        db.modify_audited_as(parsed, Some(&actor), &mut publish),
        Err(sendwerk_db::ModifyError::Forbidden)
    ));
    let unpublished = db.get(parsed).unwrap().unwrap();
    assert_eq!(unpublished.state(), sendwerk_core::TransferState::Uploading);
    assert!(unpublished.receipt().is_none());
    assert!(
        !db.audit_for(tid)
            .unwrap()
            .iter()
            .any(|entry| entry.kind == "transfer.completed")
    );
    assert!(db.webhook_page(None).unwrap().0.is_empty());
    assert!(matches!(
        db.modify_as(parsed, Some(&actor), &mut |transfer| {
            transfer.close();
            Ok(())
        }),
        Err(sendwerk_db::ModifyError::Forbidden)
    ));
    assert_eq!(
        db.get(parsed).unwrap().unwrap().state(),
        sendwerk_core::TransferState::Uploading
    );
    assert_eq!(
        call(
            &app,
            "POST",
            &team_members,
            "owner",
            json!({"email":"member@example.org","role":"member"})
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        call(&app, "POST", &complete, "member", json!({})).await.0,
        StatusCode::OK
    );
    assert_eq!(
        db.audit_for(tid)
            .unwrap()
            .iter()
            .find(|entry| entry.kind == "transfer.completed")
            .unwrap()
            .actor,
        actor
    );
    assert_eq!(
        call(&app, "GET", &transfers, "outsider", Value::Null)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let (_, list) = call(&app, "GET", &transfers, "viewer", Value::Null).await;
    assert_eq!(list["transfers"][0]["id"], tid);
    assert_eq!(
        call(
            &app,
            "GET",
            &format!("{transfer}/audit"),
            "viewer",
            Value::Null
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        call(&app, "DELETE", &transfer, "viewer", Value::Null)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let (status, page) = raw(
        &app,
        "GET",
        &format!("/?organization={id}&team={team}"),
        "member",
        String::new(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let page = String::from_utf8(page).unwrap();
    assert!(page.contains("Research &lt;team&gt; · Private"));
    for lang in ["de", "en"] {
        assert!(page.contains(&format!(
            "href=\"?lang={lang}&amp;organization={id}&amp;team={team}\""
        )));
    }
    assert!(!page.contains("<option value=\"7\""));
    let (status, dashboard) = raw(&app, "GET", "/organizations", "owner", String::new()).await;
    assert_eq!(status, StatusCode::OK);
    let dashboard = String::from_utf8(dashboard).unwrap();
    assert!(dashboard.contains("<script nonce=\""));
    assert!(dashboard.contains("load().catch("));
    assert_eq!(
        raw(&app, "GET", "/organizations", "", String::new())
            .await
            .0,
        StatusCode::SEE_OTHER
    );
    assert_eq!(
        call(
            &app,
            "POST",
            &members,
            "admin",
            json!({"email":"member@example.org","role":null})
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        call(&app, "GET", &transfers, "member", Value::Null).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(&app, "DELETE", &transfer, "member", Value::Null)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let (_, owner_list) = call(&app, "GET", base, "owner", Value::Null).await;
    assert_eq!(owner_list[0]["my_role"], "owner");
    assert_eq!(owner_list[0]["member_emails"].as_object().unwrap().len(), 3);
    assert_eq!(
        bearer(&app, "DELETE", &transfer, "member").await,
        StatusCode::FORBIDDEN
    );
    let parsed = tid.parse().unwrap();
    let mut stored = db.get(parsed).unwrap().unwrap();
    assert_eq!(stored.retention().unwrap().max_transfer_days, 3);
    assert!(stored.extend(1, time::OffsetDateTime::now_utc()).is_err());
    // Changes apply to new transfers, never to existing retention promises.
    assert_eq!(
        call(
            &app,
            "POST",
            &retention,
            "owner",
            json!({"max_transfer_days":1,"metadata_days":1,"draft_hours":1})
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        db.get(parsed)
            .unwrap()
            .unwrap()
            .retention()
            .unwrap()
            .max_transfer_days,
        3
    );
    assert_eq!(
        call(&app, "GET", "/admin/webhooks", "member", Value::Null)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let (status, page) = call(&app, "GET", "/admin/webhooks", "owner", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["deliveries"].as_array().unwrap().len(), 1);
    assert!(page["next_cursor"].is_null());
    let delivery_id = page["deliveries"][0]["id"].as_str().unwrap();
    assert_eq!(
        call(
            &app,
            "DELETE",
            &format!("/admin/webhooks/{delivery_id}"),
            "member",
            Value::Null
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let mut failed = db.webhook_page(None).unwrap().0.remove(0);
    failed.failed = true;
    failed.attempts = 12;
    db.update_webhook(&failed).unwrap();
    assert_eq!(
        call(
            &app,
            "DELETE",
            &format!("/admin/webhooks/{delivery_id}"),
            "owner",
            Value::Null
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        call(
            &app,
            "GET",
            "/admin/webhooks?cursor=invalid",
            "owner",
            Value::Null
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        call(
            &app,
            "POST",
            "/admin/webhooks/unknown/retry",
            "owner",
            Value::Null
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    // Owner closes the transfer; metadata survives for the retention window.
    let mut owner = db.user_by_email("owner@example.org").unwrap().unwrap();
    owner.quota_bytes = Some(4);
    db.upsert_user(&owner).unwrap();
    let (_, next) = call(&app, "POST", create, "owner", json!({"organization_id":id})).await;
    let next_id = next["id"].as_str().unwrap();
    let next_file = format!("{create}/{next_id}/file");
    let add = json!({"name":"next.txt","size":4,"chunk_size":4});
    assert_eq!(
        call(&app, "POST", &next_file, "owner", add.clone()).await.0,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert_eq!(
        call(&app, "DELETE", &transfer, "owner", Value::Null)
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    let closed = db.get(parsed).unwrap().unwrap();
    assert_eq!(closed.state(), sendwerk_core::TransferState::Closed);
    assert!(closed.contents_deleted());
    assert_eq!(closed.files()[0].size(), 4);
    assert_eq!(
        call(&app, "POST", &next_file, "owner", add.clone()).await.0,
        StatusCode::OK
    );
    assert_eq!(
        raw(
            &app,
            "POST",
            &format!("/my/{next_id}/delete"),
            "owner",
            String::new()
        )
        .await
        .0,
        StatusCode::SEE_OTHER
    );
    assert!(
        db.get(next_id.parse().unwrap())
            .unwrap()
            .unwrap()
            .contents_deleted()
    );
    let (_, third) = call(&app, "POST", create, "owner", json!({"organization_id":id})).await;
    assert_eq!(
        call(
            &app,
            "POST",
            &format!("{create}/{}/file", third["id"].as_str().unwrap()),
            "owner",
            add
        )
        .await
        .0,
        StatusCode::OK
    );
    drop(app);
    drop(db);
    let reopened = Store::open(&path).unwrap();
    assert!(reopened.get(parsed).unwrap().unwrap().contents_deleted());
    assert_eq!(
        reopened
            .get(parsed)
            .unwrap()
            .unwrap()
            .organization()
            .unwrap()
            .organization_id,
        id
    );
    assert!(reopened.organization(id).unwrap().is_some());
    reopened.purge(parsed).unwrap();
    assert!(reopened.get(parsed).unwrap().is_none());
    assert!(reopened.audit_for(tid).unwrap().is_empty());
    drop(reopened);
    std::fs::remove_dir_all(root).ok();
    std::fs::remove_file(path).ok();
}
