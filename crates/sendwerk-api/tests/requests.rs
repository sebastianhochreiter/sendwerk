//! The file request flow and the account pages, driven over HTTP the way a
//! browser and a script would drive them. The python flows in `tests/e2e` cover
//! the same ground against a real binary; these run on every `cargo test` and
//! count towards coverage.

use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use http_body_util::BodyExt;
use sendwerk_api::{AppState, router};
use sendwerk_db::{Store, TransferRepository, User, VoucherRepository};
use sendwerk_storage::FileSystemChunked;
use serde_json::{Value, json};
use std::sync::Arc;
use tower::ServiceExt;

struct Site {
    app: axum::Router,
    db: Arc<Store>,
    dir: std::path::PathBuf,
}

impl Drop for Site {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.dir).ok();
        std::fs::remove_file(self.dir.with_extension("db")).ok();
    }
}

async fn site() -> Site {
    site_with_auth(false).await
}

async fn site_with_auth(auth_required: bool) -> Site {
    let base = std::env::temp_dir().join(format!("sendwerk-req-{}", uuid::Uuid::new_v4()));
    let store = FileSystemChunked::new(&base).await.expect("store");
    let db = Arc::new(Store::open(base.with_extension("db")).expect("db"));
    let state = AppState::new(
        Arc::new(store),
        Arc::clone(&db),
        None,
        sendwerk_core::chunk::DEFAULT_CHUNK_SIZE,
        None,
        auth_required,
    );
    Site {
        app: router(state),
        db,
        dir: base,
    }
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Reply {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
    fn location(&self) -> String {
        self.headers
            .get("location")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string()
    }
}

async fn call(site: &Site, request: Request<Body>) -> Reply {
    let response = site.app.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let headers = response.headers().clone();
    let body = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes()
        .to_vec();
    Reply {
        status,
        headers,
        body,
    }
}

fn form(uri: &str, cookie: &str, body: &str) -> Request<Body> {
    Request::post(uri)
        .header("content-type", "application/x-www-form-urlencoded")
        .header("cookie", cookie)
        .body(Body::from(body.to_string()))
        .expect("request")
}

fn get(uri: &str, cookie: &str) -> Request<Body> {
    Request::get(uri)
        .header("cookie", cookie)
        .body(Body::empty())
        .expect("request")
}

fn json_post(uri: &str, cookie: &str, body: Value) -> Request<Body> {
    Request::post(uri)
        .header("content-type", "application/json")
        .header("cookie", cookie)
        .body(Body::from(body.to_string()))
        .expect("request")
}

fn put(uri: &str, cookie: &str, bytes: &[u8]) -> Request<Body> {
    Request::put(uri)
        .header("cookie", cookie)
        .body(Body::from(bytes.to_vec()))
        .expect("request")
}

/// The `name=value` part of the cookie a reply sets, or an empty string.
fn cookie_of(reply: &Reply, name: &str) -> String {
    reply
        .headers
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|v| v.starts_with(&format!("{name}=")))
        .and_then(|v| v.split(';').next())
        .unwrap_or_default()
        .to_string()
}

async fn register(site: &Site, email: &str) -> String {
    let reply = call(
        site,
        form(
            "/auth/register",
            "",
            &format!("email={email}&password=ein-langes-passwort"),
        ),
    )
    .await;
    assert_eq!(reply.status, StatusCode::SEE_OTHER, "register {email}");
    let cookie = cookie_of(&reply, "sendwerk_session");
    assert!(!cookie.is_empty(), "a session cookie for {email}");
    cookie
}

const REQUEST_FORM: &str = "title=Vertrag+Seite+4&message=Bitte+zur%C3%BCck&days=10&max_files=1\
    &min_kb=0&max_mb=1&allowed=pdf&blocked=exe&preview=1&notify=1&remind_days=2&lang=de";

/// Creates a request as `cookie` and returns (owner id, public token).
async fn new_request(site: &Site, cookie: &str, extra: &str) -> (String, String) {
    new_request_from(site, cookie, &format!("{REQUEST_FORM}{extra}")).await
}

async fn new_request_from(site: &Site, cookie: &str, body: &str) -> (String, String) {
    let reply = call(site, form("/requests", cookie, body)).await;
    assert_eq!(reply.status, StatusCode::SEE_OTHER, "{}", reply.text());
    let id = reply
        .location()
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_string();
    let owner_page = call(site, get(&format!("/requests/{id}"), cookie)).await;
    assert_eq!(owner_page.status, StatusCode::OK);
    let page = owner_page.text();
    let at = page
        .find("/r/")
        .expect("the owner page shows the public link");
    let token: String = page[at + 3..]
        .chars()
        .take_while(char::is_ascii_hexdigit)
        .collect();
    assert!(token.len() >= 12, "token was {token:?}");
    (id, token)
}

#[tokio::test]
async fn a_request_takes_a_file_that_follows_its_rules() {
    let site = site().await;
    let cookie = register(&site, "owner@example.org").await;

    let form_page = call(&site, get("/requests/new", &cookie)).await;
    assert_eq!(form_page.status, StatusCode::OK);

    let (owner_id, token) = new_request(&site, &cookie, "").await;

    let public = call(&site, get(&format!("/r/{token}"), "")).await;
    assert_eq!(public.status, StatusCode::OK);
    assert!(public.text().contains("Vertrag Seite 4"));

    // Wrong type and too big are refused before a byte is sent.
    let wrong_type = call(
        &site,
        json_post(
            &format!("/r/{token}/begin"),
            "",
            json!({ "files": [{ "name": "text.txt", "size": 12 }] }),
        ),
    )
    .await;
    assert_eq!(wrong_type.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(wrong_type.json()["error"], "rule_refused");

    let too_big = call(
        &site,
        json_post(
            &format!("/r/{token}/begin"),
            "",
            json!({ "files": [{ "name": "gross.pdf", "size": 2 * 1024 * 1024 }] }),
        ),
    )
    .await;
    assert_eq!(too_big.status, StatusCode::UNPROCESSABLE_ENTITY);

    // The real upload.
    let data = [b"%PDF-1.4\n".as_slice(), &[b'x'; 5000]].concat();
    let begin = call(
        &site,
        json_post(
            &format!("/r/{token}/begin"),
            "",
            json!({ "files": [{ "name": "vertrag.pdf", "size": data.len() }] }),
        ),
    )
    .await;
    assert_eq!(begin.status, StatusCode::OK, "{}", begin.text());
    let plan = begin.json();
    let transfer = plan["transfer"].as_str().expect("transfer").to_string();
    let slot = &plan["files"][0];
    let file_id = slot["file_id"].as_str().expect("file").to_string();
    let chunk_size = slot["chunk_size"].as_u64().expect("chunk size") as usize;

    // A chunk of the wrong length is refused.
    let short = call(&site, put(&format!("/r/{token}/{file_id}/0"), "", b"short")).await;
    assert_eq!(short.status, StatusCode::BAD_REQUEST);

    for (index, piece) in data.chunks(chunk_size).enumerate() {
        let reply = call(
            &site,
            put(&format!("/r/{token}/{file_id}/{index}"), "", piece),
        )
        .await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT, "chunk {index}");
    }

    let done = call(
        &site,
        json_post(
            &format!("/r/{token}/done"),
            "",
            json!({ "transfer": transfer }),
        ),
    )
    .await;
    assert_eq!(done.status, StatusCode::OK, "{}", done.text());
    assert_eq!(done.json()["files"], 1);

    // Finished means final: a late chunk is refused and the bytes stay.
    let late = call(
        &site,
        put(
            &format!("/r/{token}/{file_id}/0"),
            "",
            &vec![b'E'; chunk_size.min(data.len())],
        ),
    )
    .await;
    assert_eq!(late.status, StatusCode::CONFLICT);

    // The owner sees it, can preview it, and gets the same bytes back.
    let mine = call(&site, get(&format!("/requests/{owner_id}"), &cookie)).await;
    assert!(mine.text().contains("vertrag.pdf"));
    let index = call(&site, get("/requests", &cookie)).await;
    assert_eq!(index.status, StatusCode::OK);

    let view = call(
        &site,
        get(&format!("/r/{token}/file/{file_id}/view"), &cookie),
    )
    .await;
    assert_eq!(view.status, StatusCode::OK);
    assert!(
        view.headers["content-disposition"]
            .to_str()
            .expect("header")
            .starts_with("inline")
    );
    assert_eq!(view.body, data);

    let download = call(&site, get(&format!("/download/{transfer}/{file_id}"), "")).await;
    assert_eq!(download.body, data);

    // The limit of one file holds.
    let second = call(
        &site,
        json_post(
            &format!("/r/{token}/begin"),
            "",
            json!({ "files": [{ "name": "zweite.pdf", "size": 10 }] }),
        ),
    )
    .await;
    assert_eq!(second.status, StatusCode::CONFLICT);
    assert_eq!(second.json()["error"], "request_full");

    // Closing it turns the public page into a notice and refuses new uploads.
    let close = call(
        &site,
        form(&format!("/requests/{owner_id}/close"), &cookie, ""),
    )
    .await;
    assert!(close.status.is_redirection() || close.status.is_success());
    let after = call(&site, get(&format!("/r/{token}"), "")).await;
    assert!(after.text().contains("geschlossen"));
    let refused = call(
        &site,
        json_post(
            &format!("/r/{token}/begin"),
            "",
            json!({ "files": [{ "name": "spaet.pdf", "size": 10 }] }),
        ),
    )
    .await;
    assert_eq!(refused.status, StatusCode::GONE);
}

#[tokio::test]
async fn unknown_links_and_anonymous_visitors_get_nothing() {
    let site = site().await;
    assert_eq!(
        call(&site, get("/r/000000000000", "")).await.status,
        StatusCode::NOT_FOUND
    );
    let begin = call(
        &site,
        json_post("/r/000000000000/begin", "", json!({ "files": [] })),
    )
    .await;
    assert_eq!(begin.status, StatusCode::NOT_FOUND);

    // The owner pages send an anonymous visitor to the sign in.
    for path in ["/requests", "/requests/new", "/my", "/admin"] {
        let reply = call(&site, get(path, "")).await;
        assert!(
            reply.status.is_redirection() || reply.status == StatusCode::UNAUTHORIZED,
            "{path} answered {}",
            reply.status
        );
    }
    let create = call(&site, form("/requests", "", REQUEST_FORM)).await;
    assert!(create.status.is_redirection());
    assert!(create.location().contains("/login"));
}

#[tokio::test]
async fn a_request_with_a_password_needs_it_first() {
    let site = site().await;
    let cookie = register(&site, "locked@example.org").await;
    let (_, token) = new_request(&site, &cookie, "&password=geheim99").await;

    let locked = call(&site, get(&format!("/r/{token}"), "")).await;
    assert_eq!(locked.status, StatusCode::UNAUTHORIZED);

    let begin = call(
        &site,
        json_post(
            &format!("/r/{token}/begin"),
            "",
            json!({ "files": [{ "name": "a.pdf", "size": 4 }] }),
        ),
    )
    .await;
    assert_eq!(
        begin.status,
        StatusCode::UNAUTHORIZED,
        "no upload without the password"
    );

    let wrong = call(
        &site,
        form(&format!("/r/{token}/unlock"), "", "password=falsch"),
    )
    .await;
    assert_eq!(wrong.status, StatusCode::UNAUTHORIZED);

    let right = call(
        &site,
        form(&format!("/r/{token}/unlock"), "", "password=geheim99"),
    )
    .await;
    assert_eq!(right.status, StatusCode::SEE_OTHER);
    let unlock = right
        .headers
        .get("set-cookie")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .expect("unlock cookie")
        .to_string();
    let open = call(&site, get(&format!("/r/{token}"), &unlock)).await;
    assert_eq!(open.status, StatusCode::OK);

    // Guessing is slowed down.
    let mut last = StatusCode::OK;
    for _ in 0..12 {
        last = call(
            &site,
            form(&format!("/r/{token}/unlock"), "", "password=raten"),
        )
        .await
        .status;
    }
    assert_eq!(last, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn a_request_refuses_what_its_rules_forbid() {
    let site = site().await;
    let cookie = register(&site, "rules@example.org").await;

    // Inverted limits are caught when the request is made, not when it is used:
    // the owner gets the form's error page and no request exists afterwards.
    let bad = call(
        &site,
        form(
            "/requests",
            &cookie,
            "title=Falsch&days=5&min_kb=2048&max_mb=1&lang=en",
        ),
    )
    .await;
    assert!(
        bad.location().is_empty(),
        "no redirect to a new request, got {}",
        bad.location()
    );
    assert!(bad.text().contains("class=\"err\""), "{}", bad.text());
    let listed = call(&site, get("/requests", &cookie)).await;
    assert!(!listed.text().contains("Falsch"));

    let blocked = call(
        &site,
        form(
            "/requests",
            &cookie,
            "title=Ohne+Exe&days=5&blocked=exe&lang=en",
        ),
    )
    .await;
    assert_eq!(blocked.status, StatusCode::SEE_OTHER);
    let id = blocked
        .location()
        .rsplit('/')
        .next()
        .expect("id")
        .to_string();
    let page = call(&site, get(&format!("/requests/{id}"), &cookie)).await;
    let text = page.text();
    let at = text.find("/r/").expect("link");
    let token: String = text[at + 3..]
        .chars()
        .take_while(char::is_ascii_hexdigit)
        .collect();
    let exe = call(
        &site,
        json_post(
            &format!("/r/{token}/begin"),
            "",
            json!({ "files": [{ "name": "setup.exe", "size": 10 }] }),
        ),
    )
    .await;
    assert_eq!(exe.status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn an_account_manages_its_transfers_and_nobody_elses() {
    let site = site().await;
    let alice = register(&site, "alice@example.org").await;
    let bob = register(&site, "bob@example.org").await;

    let created = call(
        &site,
        json_post(
            "/rest/transfer",
            &alice,
            json!({ "recipients": ["empfaenger@example.org"], "description": "Hallo" }),
        ),
    )
    .await;
    assert_eq!(created.status, StatusCode::OK);
    let id = created.json()["id"].as_str().expect("id").to_string();

    // The list shows it to its owner only.
    let mine = call(&site, get("/rest/transfers", &alice)).await;
    assert_eq!(mine.json()["transfers"].as_array().expect("list").len(), 1);
    let theirs = call(&site, get("/rest/transfers", &bob)).await;
    assert!(
        theirs.json()["transfers"]
            .as_array()
            .expect("list")
            .is_empty()
    );
    let anonymous = call(&site, get("/rest/transfers", "")).await;
    assert_eq!(anonymous.status, StatusCode::UNAUTHORIZED);

    let page = call(&site, get("/my", &alice)).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.text().contains(&id));

    // Bob may neither resend nor delete it.
    let resend = call(&site, form(&format!("/my/{id}/resend"), &bob, "")).await;
    assert!(resend.location().contains("denied"));
    let delete = call(&site, form(&format!("/my/{id}/delete"), &bob, "")).await;
    assert!(delete.location().contains("denied"));
    let api_delete = call(
        &site,
        Request::delete(format!("/rest/transfer/{id}"))
            .header("cookie", &bob)
            .body(Body::empty())
            .expect("request"),
    )
    .await;
    assert_eq!(api_delete.status, StatusCode::FORBIDDEN);

    // Alice can resend (this instance has no mailer) and delete.
    let resend = call(&site, form(&format!("/my/{id}/resend"), &alice, "")).await;
    assert!(
        resend.location().contains("nomail"),
        "{}",
        resend.location()
    );
    let unknown = call(
        &site,
        form(
            "/my/00000000-0000-0000-0000-000000000000/delete",
            &alice,
            "",
        ),
    )
    .await;
    assert!(unknown.location().contains("notfound"));
    let delete = call(&site, form(&format!("/my/{id}/delete"), &alice, "")).await;
    assert!(delete.location().contains("deleted"));
    let gone = call(&site, get(&format!("/rest/transfer/{id}"), "")).await;
    assert_eq!(gone.status, StatusCode::NOT_FOUND);

    // Signing out ends the session for good.
    let out = call(&site, form("/auth/logout", &alice, "")).await;
    assert_eq!(out.status, StatusCode::SEE_OTHER);
    let after = call(&site, get("/rest/transfers", &alice)).await;
    assert_eq!(after.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn an_admin_can_disable_an_account_and_set_its_quota() {
    let site = site().await;
    let user_cookie = register(&site, "plain@example.org").await;

    // Not an admin: the page is closed.
    let closed = call(&site, get("/admin", &user_cookie)).await;
    assert_eq!(closed.status, StatusCode::FORBIDDEN);
    let toggle = call(
        &site,
        form("/admin/users/anything/toggle", &user_cookie, ""),
    )
    .await;
    assert_eq!(toggle.status, StatusCode::FORBIDDEN);

    // An admin is an account with the flag.
    let mut admin = User::new("chef@example.org", "Chef", None);
    admin.admin = true;
    admin.password_hash = Some(
        // Argon2 hash of "ein-langes-passwort", made through the registration path.
        {
            let probe = register(&site, "probe@example.org").await;
            drop(probe);
            site.db
                .user_by_email("probe@example.org")
                .expect("lookup")
                .expect("probe user")
                .password_hash
                .expect("hash")
        },
    );
    site.db.upsert_user(&admin).expect("admin");
    let login = call(
        &site,
        form(
            "/auth/login",
            "",
            "email=chef%40example.org&password=ein-langes-passwort",
        ),
    )
    .await;
    assert_eq!(login.status, StatusCode::SEE_OTHER);
    let admin_cookie = cookie_of(&login, "sendwerk_session");

    let page = call(&site, get("/admin", &admin_cookie)).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.text().contains("plain@example.org"));

    let target = site
        .db
        .user_by_email("plain@example.org")
        .expect("lookup")
        .expect("user");
    let quota = call(
        &site,
        form(
            &format!("/admin/users/{}/quota", target.id),
            &admin_cookie,
            "megabytes=50",
        ),
    )
    .await;
    assert_eq!(quota.status, StatusCode::SEE_OTHER);
    let after = site
        .db
        .user_by_id(&target.id)
        .expect("lookup")
        .expect("user");
    assert_eq!(after.quota_bytes, Some(50 * 1_048_576));

    // The quota is enforced on the next file.
    let transfer = call(&site, json_post("/rest/transfer", &user_cookie, json!({}))).await;
    let id = transfer.json()["id"].as_str().expect("id").to_string();
    let over = call(
        &site,
        json_post(
            &format!("/rest/transfer/{id}/file"),
            &user_cookie,
            json!({ "name": "gross.bin", "size": 60 * 1_048_576_u64 }),
        ),
    )
    .await;
    assert_eq!(over.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(over.json()["error"], "quota_exceeded");

    let off = call(
        &site,
        form(
            &format!("/admin/users/{}/toggle", target.id),
            &admin_cookie,
            "",
        ),
    )
    .await;
    assert_eq!(off.status, StatusCode::SEE_OTHER);
    let blocked = call(&site, get("/rest/transfers", &user_cookie)).await;
    assert_eq!(
        blocked.status,
        StatusCode::UNAUTHORIZED,
        "a disabled account is out at once"
    );
}

#[tokio::test]
async fn registration_and_sign_in_refuse_what_they_should() {
    let site = site().await;

    let short = call(
        &site,
        form(
            "/auth/register",
            "",
            "email=kurz%40example.org&password=zukurz",
        ),
    )
    .await;
    assert_eq!(
        short.status,
        StatusCode::OK,
        "the form comes back with an error"
    );
    assert!(cookie_of(&short, "sendwerk_session").is_empty());

    register(&site, "doppelt@example.org").await;
    let twice = call(
        &site,
        form(
            "/auth/register",
            "",
            "email=doppelt%40example.org&password=ein-langes-passwort",
        ),
    )
    .await;
    assert_eq!(twice.status, StatusCode::OK);
    assert!(cookie_of(&twice, "sendwerk_session").is_empty());

    let unknown = call(
        &site,
        form(
            "/auth/login",
            "",
            "email=niemand%40example.org&password=egal",
        ),
    )
    .await;
    assert_eq!(unknown.status, StatusCode::OK);

    // The pages that exist for people who are not signed in yet.
    for (path, want) in [
        ("/login", StatusCode::OK),
        ("/register", StatusCode::OK),
        ("/openapi.json", StatusCode::OK),
        ("/status", StatusCode::OK),
        // No abuse address configured: the page says so instead of a dead form.
        ("/abuse", StatusCode::SERVICE_UNAVAILABLE),
        // SAML is announced but not built: a sentence, not a 404.
        ("/auth/saml/login", StatusCode::NOT_IMPLEMENTED),
    ] {
        assert_eq!(call(&site, get(path, "")).await.status, want, "{path}");
    }
    let spec = call(&site, get("/openapi.json", "")).await;
    assert!(spec.json()["openapi"].is_string());
    let oidc = call(&site, get("/auth/oidc/login", "")).await;
    assert_eq!(
        oidc.status,
        StatusCode::NOT_IMPLEMENTED,
        "no provider configured"
    );
}

/// A request with no limits of its own: what stands between a stranger with the
/// link and the disk is the code, not the owner's settings.
const OPEN_FORM: &str = "title=Offen&message=&days=10&max_files=0&min_kb=0&max_mb=0\
    &allowed=&blocked=&preview=0&notify=0&remind_days=0&lang=de";

/// Two files of 2^63 bytes add up to 2^64, which is 0 in a wrapping sum. The
/// declared total then looked like nothing, and the size cap and the hourly
/// byte limit were skipped, after which the chunk length (5 MB against a file of
/// 2^63) let anyone upload without end.
#[tokio::test]
async fn sizes_that_add_up_past_the_end_of_the_number_line_are_refused() {
    let site = site().await;
    let cookie = register(&site, "owner@example.org").await;
    let (_, token) = new_request_from(&site, &cookie, OPEN_FORM).await;

    let huge = 1u64 << 63;
    let reply = call(
        &site,
        json_post(
            &format!("/r/{token}/begin"),
            "",
            json!({ "files": [
                { "name": "a.bin", "size": huge },
                { "name": "b.bin", "size": huge },
            ] }),
        ),
    )
    .await;
    assert_ne!(reply.status, StatusCode::OK, "{}", reply.text());
    assert!(
        reply.status == StatusCode::CONFLICT
            || reply.status == StatusCode::TOO_MANY_REQUESTS
            || reply.status == StatusCode::UNPROCESSABLE_ENTITY,
        "{} {}",
        reply.status,
        reply.text()
    );
}

#[tokio::test]
async fn a_request_refuses_a_flood_of_files_and_names_that_are_not_names() {
    let site = site().await;
    let cookie = register(&site, "owner@example.org").await;
    let (_, token) = new_request_from(&site, &cookie, OPEN_FORM).await;

    let many: Vec<Value> = (0..1001)
        .map(|n| json!({ "name": format!("f{n}.bin"), "size": 1 }))
        .collect();
    let reply = call(
        &site,
        json_post(&format!("/r/{token}/begin"), "", json!({ "files": many })),
    )
    .await;
    assert_eq!(
        reply.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        reply.text()
    );

    for name in ["../../etc/passwd", "line\nbreak.bin", "a/../b.bin"] {
        let reply = call(
            &site,
            json_post(
                &format!("/r/{token}/begin"),
                "",
                json!({ "files": [{ "name": name, "size": 1 }] }),
            ),
        )
        .await;
        assert_eq!(
            reply.status,
            StatusCode::BAD_REQUEST,
            "{name}: {}",
            reply.text()
        );
    }
}

#[tokio::test]
async fn guest_vouchers_enforce_ownership_and_the_last_use_without_stranding_uploads() {
    let site = site_with_auth(true).await;
    let issuer = register(&site, "issuer@example.org").await;
    let other = register(&site, "other@example.org").await;
    let user = site
        .db
        .user_by_email("issuer@example.org")
        .unwrap()
        .unwrap();
    let reply = call(&site, form("/vouchers", "", "days=1&max_uses=1")).await;
    assert_eq!(reply.location(), "/login");
    let reply = call(&site, form("/vouchers", &issuer, "days=0&max_uses=1")).await;
    assert!(reply.location().contains("bad_voucher"));
    let reply = call(
        &site,
        form(
            "/vouchers",
            &issuer,
            "label=Guest+project&days=1&max_uses=1",
        ),
    )
    .await;
    assert!(reply.location().contains("voucher_created"));
    let vouchers = site.db.vouchers_owned(&user.id).unwrap();
    assert_eq!(vouchers.len(), 1);
    let voucher = &vouchers[0];
    let revoke = format!("/vouchers/{}/revoke", voucher.id);
    assert!(
        call(&site, form(&revoke, &other, ""))
            .await
            .location()
            .contains("voucher_denied")
    );
    assert!(!site.db.get_voucher(&voucher.id).unwrap().unwrap().closed);
    let url = format!("/v/{}", voucher.token);
    let reply = call(&site, get(&url, "")).await;
    assert_eq!(reply.status, StatusCode::SEE_OTHER);
    let guest = cookie_of(&reply, "sendwerk_voucher");
    assert!(!guest.is_empty());
    let home = call(&site, get("/", &guest)).await;
    assert_eq!(home.status, StatusCode::OK);
    assert!(home.text().contains("Guest project"));
    let first = call(&site, json_post("/rest/transfer", &guest, json!({}))).await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.text());
    let id = first.json()["id"].as_str().unwrap().to_string();
    let spent = site.db.get_voucher(&voucher.id).unwrap().unwrap();
    assert_eq!(spent.uses, 1);
    assert_eq!(spent.transfers, vec![id.clone()]);
    assert_eq!(
        call(&site, json_post("/rest/transfer", &guest, json!({})))
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(&site, get(&url, "")).await.status,
        StatusCode::NOT_FOUND
    );
    let file = call(
        &site,
        json_post(
            &format!("/rest/transfer/{id}/file"),
            &guest,
            json!({"name":"guest.txt","size":3,"chunk_size":3}),
        ),
    )
    .await;
    assert_eq!(file.status, StatusCode::OK, "{}", file.text());
    let file_id = file.json()["file_id"].as_str().unwrap().to_string();
    assert_eq!(
        call(
            &site,
            put(
                &format!("/rest/transfer/{id}/file/{file_id}/chunk/0"),
                &guest,
                b"abc"
            )
        )
        .await
        .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        call(
            &site,
            json_post(&format!("/rest/transfer/{id}/complete"), &guest, json!({}))
        )
        .await
        .status,
        StatusCode::OK
    );
    let stored = site.db.get(id.parse().unwrap()).unwrap().unwrap();
    assert_eq!(stored.owner(), Some(user.id.as_str()));
    assert_eq!(stored.state(), sendwerk_core::TransferState::Available);
    let reply = call(&site, form(&revoke, &issuer, "")).await;
    assert!(reply.location().contains("voucher_revoked"));
    assert!(site.db.get_voucher(&voucher.id).unwrap().unwrap().closed);
    let unknown = call(&site, get("/v/unknown?lang=en", "")).await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
    assert!(unknown.text().contains("This guest voucher is invalid"));
}
