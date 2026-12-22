//! A loopback OIDC provider issuing real RS256 tokens. Exercise the browser
//! redirect, PKCE verifier, one-use state, signature and account binding.
use axum::{
    Form, Json, Router,
    body::Body,
    extract::State,
    http::{Request, StatusCode},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::{
    rand::SystemRandom,
    signature::{RSA_PKCS1_SHA256, RsaKeyPair},
};
use sendwerk_api::{AppState, router};
use sendwerk_db::{Store, User};
use sendwerk_storage::FileSystemChunked;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    net::TcpListener,
    path::PathBuf,
    process::Command,
    sync::{Arc, Mutex},
};
use tower::ServiceExt;

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn openssl(args: &[&str]) -> Vec<u8> {
    let output = Command::new("openssl").args(args).output().unwrap();
    assert!(
        output.status.success(),
        "openssl: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

struct Provider {
    issuer: String,
    signing: RsaKeyPair,
    jwks: Value,
    pending: Mutex<(String, String, Value)>,
}
async fn discovery(State(p): State<Arc<Provider>>) -> Json<Value> {
    Json(
        json!({"issuer":p.issuer,"authorization_endpoint":format!("{}/authorize?existing=yes",p.issuer),"token_endpoint":format!("{}/token",p.issuer),"jwks_uri":format!("{}/jwks",p.issuer)}),
    )
}
async fn jwks(State(p): State<Arc<Provider>>) -> Json<Value> {
    Json(p.jwks.clone())
}
async fn token(
    State(p): State<Arc<Provider>>,
    Form(form): Form<HashMap<String, String>>,
) -> Json<Value> {
    let (nonce, challenge, overrides) = &*p.pending.lock().unwrap();
    assert_eq!(form["grant_type"], "authorization_code");
    assert_eq!(form["code"], "fixture-code");
    assert_eq!(form["client_id"], "sendwerk-test");
    assert_eq!(form["client_secret"], "fixture-secret");
    assert_eq!(form["redirect_uri"], "https://sp.test/auth/oidc/callback");
    let digest = ring::digest::digest(&ring::digest::SHA256, form["code_verifier"].as_bytes());
    assert_eq!(&URL_SAFE_NO_PAD.encode(digest.as_ref()), challenge);
    let mut claims = json!({"iss":p.issuer,"aud":"sendwerk-test","exp":time::OffsetDateTime::now_utc().unix_timestamp()+300,"nonce":nonce,"email":"Owner@example.org","email_verified":true,"name":"OIDC user","sub":"fixture-user"});
    if let Some(fields) = overrides.as_object() {
        for (key, value) in fields {
            claims[key] = value.clone();
        }
    }
    let head = URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","kid":"fixture"}"#);
    let body = URL_SAFE_NO_PAD.encode(claims.to_string());
    let signed = format!("{head}.{body}");
    let mut signature = vec![0; p.signing.public().modulus_len()];
    p.signing
        .sign(
            &RSA_PKCS1_SHA256,
            &SystemRandom::new(),
            signed.as_bytes(),
            &mut signature,
        )
        .unwrap();
    Json(json!({"id_token":format!("{signed}.{}",URL_SAFE_NO_PAD.encode(signature))}))
}

async fn call(app: &Router, path: &str, cookie: &str) -> axum::response::Response {
    app.clone()
        .oneshot(
            Request::get(path)
                .header("cookie", cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
}
async fn begin(app: &Router, p: &Provider, claims: Value) -> (String, String) {
    let response = call(app, "/auth/oidc/start", "sendwerk_lang=en").await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let url = reqwest::Url::parse(response.headers()["location"].to_str().unwrap()).unwrap();
    let query: HashMap<_, _> = url.query_pairs().into_owned().collect();
    assert_eq!(query["existing"], "yes");
    assert_eq!(query["code_challenge_method"], "S256");
    assert_eq!(query["scope"], "openid email profile");
    assert_eq!(query["response_type"], "code");
    assert_eq!(query["redirect_uri"], "https://sp.test/auth/oidc/callback");
    assert_eq!(query["nonce"].len(), 22);
    assert_eq!(query["code_challenge"].len(), 43);
    *p.pending.lock().unwrap() = (
        query["nonce"].clone(),
        query["code_challenge"].clone(),
        claims,
    );
    let cookie = response.headers()["set-cookie"].to_str().unwrap();
    assert!(cookie.contains("HttpOnly; SameSite=Lax; Max-Age=600"));
    (
        format!(
            "/auth/oidc/callback?code=fixture-code&state={}",
            query["state"]
        ),
        cookie.split(';').next().unwrap().to_string(),
    )
}

#[test]
fn signed_oidc_flow_checks_claims_binding_and_existing_accounts() {
    let dir = Scratch(std::env::temp_dir().join(format!("sendwerk-oidc-{}", uuid::Uuid::new_v4())));
    std::fs::create_dir_all(&dir.0).unwrap();
    let key = dir.0.join("fixture.pem");
    let key_path = key.to_str().unwrap();
    openssl(&[
        "genpkey",
        "-algorithm",
        "RSA",
        "-pkeyopt",
        "rsa_keygen_bits:2048",
        "-out",
        key_path,
    ]);
    let der = openssl(&[
        "pkcs8", "-topk8", "-nocrypt", "-in", key_path, "-outform", "DER",
    ]);
    let modulus =
        String::from_utf8(openssl(&["rsa", "-in", key_path, "-modulus", "-noout"])).unwrap();
    let hex = modulus.trim().strip_prefix("Modulus=").unwrap();
    let n: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let issuer = format!("http://{}", listener.local_addr().unwrap());
    // This integration test is the only one in its process. Set configuration
    // before creating any runtime or starting the provider.
    unsafe {
        std::env::set_var("SENDWERK_OIDC_ISSUER", &issuer);
        std::env::set_var("SENDWERK_OIDC_CLIENT_ID", "sendwerk-test");
        std::env::set_var("SENDWERK_OIDC_CLIENT_SECRET", "fixture-secret");
        std::env::set_var("SENDWERK_OIDC_ALLOWED_DOMAINS", " @EXAMPLE.ORG,  ");
        std::env::set_var("SENDWERK_OIDC_ADMIN_DOMAINS", "example.org");
        std::env::set_var("SENDWERK_OIDC_REQUIRE_VERIFIED", "true");
        std::env::set_var("SENDWERK_OIDC_SCOPES", "openid email profile");
        std::env::set_var(
            "SENDWERK_OIDC_REDIRECT_URI",
            "https://sp.test/auth/oidc/callback",
        );
        std::env::set_var("NO_PROXY", "127.0.0.1");
        std::env::set_var("no_proxy", "127.0.0.1");
    }
    let p = Arc::new(Provider {
        issuer,
        signing: RsaKeyPair::from_pkcs8(&der).unwrap(),
        jwks: json!({"keys":[{"kty":"EC","kid":"fixture"},{"kty":"RSA","kid":"wrong","alg":"RS256"},{"kty":"RSA","kid":"fixture","alg":"RS256","n":URL_SAFE_NO_PAD.encode(n),"e":"AQAB"}]}),
        pending: Mutex::new((String::new(), String::new(), Value::Null)),
    });
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let server = Router::new()
                .route("/.well-known/openid-configuration", get(discovery))
                .route("/token", post(token))
                .route("/jwks", get(jwks))
                .with_state(Arc::clone(&p));
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            let task = tokio::spawn(async move {
                axum::serve(listener, server).await.unwrap();
            });
            let db = Arc::new(Store::open(dir.0.join("db")).unwrap());
            let mut existing = User::new(
                "owner@example.org",
                "Existing",
                Some("old-password-hash".into()),
            );
            db.upsert_user(&existing).unwrap();
            let other = User::new("other@example.org", "Other", None);
            db.upsert_user(&other).unwrap();
            let expires = time::OffsetDateTime::now_utc().unix_timestamp() + 3600;
            db.create_session("old-session", &existing.id, expires)
                .unwrap();
            db.create_session("other-session", &other.id, expires)
                .unwrap();
            let store = FileSystemChunked::new(dir.0.join("chunks")).await.unwrap();
            let app = router(AppState::new(
                Arc::new(store),
                Arc::clone(&db),
                None,
                1024,
                None,
                true,
            ));
            assert_eq!(
                call(&app, "/auth/oidc/callback?error=access_denied", "")
                    .await
                    .status(),
                StatusCode::UNAUTHORIZED
            );
            assert_eq!(
                call(&app, "/auth/oidc/callback", "").await.status(),
                StatusCode::UNAUTHORIZED
            );
            let (path, cookie) = begin(&app, &p, json!({})).await;
            assert_eq!(
                call(&app, &path, "sendwerk_oidc=wrong").await.status(),
                StatusCode::UNAUTHORIZED
            );
            assert_eq!(
                call(&app, &path, &cookie).await.status(),
                StatusCode::UNAUTHORIZED,
                "state spent even with wrong browser"
            );
            for claims in [
                json!({"exp":0}),
                json!({"iss":"https://wrong.test"}),
                json!({"aud":"different"}),
                json!({"nonce":"different"}),
                json!({"nonce":null}),
                json!({"email_verified":false}),
                json!({"email_verified":null}),
                json!({"email":"outsider@other.example"}),
                json!({"email":null}),
                json!({"email":"not-an-address"}),
            ] {
                let (path, cookie) = begin(&app, &p, claims.clone()).await;
                assert_eq!(
                    call(&app, &path, &cookie).await.status(),
                    StatusCode::UNAUTHORIZED,
                    "accepted {claims}"
                );
            }
            assert_eq!(
                db.user_by_email("owner@example.org")
                    .unwrap()
                    .unwrap()
                    .password_hash,
                existing.password_hash
            );
            let (path, cookie) = begin(&app, &p, json!({"aud":["other","sendwerk-test"]})).await;
            let response = call(&app, &path, &cookie).await;
            assert_eq!(response.status(), StatusCode::SEE_OTHER);
            assert_eq!(response.headers()["location"], "/my");
            assert!(
                response.headers()["set-cookie"]
                    .to_str()
                    .unwrap()
                    .starts_with("sendwerk_session=")
            );
            let linked = db.user_by_email("owner@example.org").unwrap().unwrap();
            assert_eq!(linked.id, existing.id);
            assert!(linked.password_hash.is_none());
            assert!(db.session_user("old-session").unwrap().is_none());
            assert!(db.session_user("other-session").unwrap().is_some());
            assert_eq!(linked.subject.as_deref(), Some("fixture-user"));
            assert!(linked.admin);
            let (path, cookie) = begin(&app, &p, json!({"email_verified":null})).await;
            assert_eq!(
                call(&app, &path, &cookie).await.status(),
                StatusCode::SEE_OTHER,
                "known identity can return"
            );
            existing = linked;
            existing.disabled = true;
            db.upsert_user(&existing).unwrap();
            let (path, cookie) = begin(&app, &p, json!({})).await;
            assert_eq!(
                call(&app, &path, &cookie).await.status(),
                StatusCode::UNAUTHORIZED
            );
            let (path, cookie) = begin(
                &app,
                &p,
                json!({"email":null,"preferred_username":"guest@example.org","sub":"guest"}),
            )
            .await;
            assert_eq!(
                call(&app, &path, &cookie).await.status(),
                StatusCode::SEE_OTHER
            );
            let guest = db.user_by_email("guest@example.org").unwrap().unwrap();
            assert!(!guest.admin, "preferred_username must not confer admin");
            task.abort();
        });
}
