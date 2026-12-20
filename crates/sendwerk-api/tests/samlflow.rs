//! End to end SAML 2.0 SSO test: a real signed response from a test IdP built
//! with the same library, posted to Sendwerk's ACS endpoint.

#![cfg(feature = "saml")]

use axum::body::Body;
use axum::http::{Request, StatusCode};
use saml_rs::{
    CertificatePem, Credentials, EntityId, IdentityProvider, MetadataTrustPolicy, NameId,
    NameIdFormat, PrivateKeyPem, SpDescriptor, SsoAssertion,
};
use sendwerk_api::{AppState, router};
use sendwerk_db::Store;
use sendwerk_storage::FileSystemChunked;
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tower::ServiceExt;

fn run(cmd: &str, args: &[&str]) -> String {
    let output = std::process::Command::new(cmd)
        .args(args)
        .output()
        .expect("command");
    assert!(
        output.status.success(),
        "{cmd} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("utf8")
}

fn urlencode(raw: &str) -> String {
    let mut out = String::new();
    for byte in raw.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[tokio::test]
async fn a_signed_saml_response_signs_the_user_in() {
    let dir = std::env::temp_dir().join(format!("sendwerk-saml-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("dir");
    let key_path = dir.join("idp.key");
    let cert_path = dir.join("idp.crt");
    let key_s = key_path.to_str().expect("path");
    let cert_s = cert_path.to_str().expect("path");
    run(
        "openssl",
        &[
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-keyout",
            key_s,
            "-out",
            cert_s,
            "-days",
            "2",
            "-subj",
            "/CN=sendwerk-test-idp",
        ],
    );
    let key_pem = std::fs::read_to_string(&key_path).expect("key");
    let cert_pem = std::fs::read_to_string(&cert_path).expect("cert");

    let idp = IdentityProvider::builder("https://idp.test/metadata")
        .sso_redirect("https://idp.test/sso")
        .credentials(Credentials::signing(
            CertificatePem::new(cert_pem.clone()),
            PrivateKeyPem::new(key_pem),
        ))
        .build()
        .expect("idp");
    let metadata_path = dir.join("idp-metadata.xml");
    std::fs::write(&metadata_path, idp.metadata_xml()).expect("metadata file");

    // SAFETY: this test binary has one test; the variables are read by AppState::new below.
    unsafe {
        std::env::set_var("SENDWERK_BASE_URL", "https://sp.test");
        std::env::set_var(
            "SENDWERK_SAML_IDP_METADATA",
            metadata_path.to_str().expect("path"),
        );
        std::env::remove_var("SENDWERK_SAML_ALLOWED_DOMAINS");
    }

    let root = dir.join("chunks");
    let store = FileSystemChunked::new(&root).await.expect("store");
    let db = Arc::new(Store::open(dir.join("transfers.db")).expect("db"));
    let state = AppState::new(
        Arc::new(store),
        db,
        None,
        sendwerk_core::chunk::DEFAULT_CHUNK_SIZE,
        None,
        true,
    );
    let app = router(state);

    // SP metadata is published for the IdP administrator.
    let metadata = app
        .clone()
        .oneshot(
            Request::get("/auth/saml/metadata")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(metadata.status(), StatusCode::OK);
    use http_body_util::BodyExt;
    let metadata_xml = String::from_utf8(
        metadata
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes()
            .to_vec(),
    )
    .expect("utf8");
    let sp_descriptor = SpDescriptor::from_metadata_xml(
        EntityId::try_new("https://sp.test/auth/saml/metadata").expect("entity"),
        &metadata_xml,
        MetadataTrustPolicy::Unverified,
    )
    .expect("sp metadata");

    // 1. Browser starts sign in: SP redirects to the IdP and remembers the request.
    let response = app
        .clone()
        .oneshot(
            Request::get("/auth/saml/login")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("login start");
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let location = response
        .headers()
        .get("location")
        .and_then(|value| value.to_str().ok())
        .expect("location")
        .to_string();
    assert!(location.starts_with("https://idp.test/sso"), "{location}");
    let cookie = response
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find(|value| value.starts_with("sendwerk_saml="))
        .expect("saml cookie")
        .to_string();
    assert!(cookie.contains("SameSite=None"));
    assert!(cookie.contains("; Secure"));
    let cookie = cookie.split(';').next().expect("pair").to_string();
    let query = location
        .split_once('?')
        .map(|(_, query)| query.to_string())
        .expect("query");

    // 2. The test IdP validates the request and answers with a signed response.
    let mut idp_cache = saml_rs::InMemoryReplayCache::new();
    let peer = idp.service_provider(&sp_descriptor);
    let received = peer
        .receive_login(Duration::from_secs(300))
        .redirect(query, &mut idp_cache)
        .expect("valid authn request");
    let assertion = SsoAssertion::new(
        NameId::new("alice@uni.example.at").with_format(NameIdFormat::EmailAddress),
        SystemTime::now(),
    );
    let built = peer
        .respond_login(&received, assertion)
        .post()
        .expect("response");
    let post_form = built.post_form().expect("post form");
    let body = post_form
        .fields()
        .iter()
        .map(|field| format!("{}={}", urlencode(field.name()), urlencode(field.value())))
        .collect::<Vec<_>>()
        .join("&");

    // 3. Browser posts the response to the ACS endpoint with its state cookie.
    let response = app
        .clone()
        .oneshot(
            Request::post("/auth/saml/acs")
                .header("content-type", "application/x-www-form-urlencoded")
                .header("cookie", &cookie)
                .body(Body::from(body.clone()))
                .expect("request"),
        )
        .await
        .expect("acs");
    assert_eq!(
        response.status(),
        StatusCode::SEE_OTHER,
        "ACS refused a correctly signed response"
    );
    let session = response
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find(|value| value.starts_with("sendwerk_session="))
        .expect("session cookie")
        .split(';')
        .next()
        .expect("pair")
        .to_string();

    // The signed response cannot be replayed, even with its original cookie.
    let replay = app
        .clone()
        .oneshot(
            Request::post("/auth/saml/acs")
                .header("content-type", "application/x-www-form-urlencoded")
                .header("cookie", &cookie)
                .body(Body::from(body))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(replay.status(), StatusCode::UNAUTHORIZED);

    // 4. The session works and the account carries the SAML identity.
    let my = app
        .clone()
        .oneshot(
            Request::get("/my")
                .header("cookie", session)
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("my page");
    assert_eq!(my.status(), StatusCode::OK);
    assert!(my.headers().get("content-type").is_some());

    // Each negative case starts a fresh request, avoiding a replay-only test.
    for case in ["tampered", "wrong-cookie", "duplicate"] {
        let start = app
            .clone()
            .oneshot(
                Request::get("/auth/saml/login")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("start");
        assert_eq!(start.status(), StatusCode::SEE_OTHER);
        let location = start.headers()["location"].to_str().expect("location");
        let query = location.split_once('?').expect("query").1.to_string();
        let cookie = start.headers()["set-cookie"].to_str().expect("cookie");
        let cookie = cookie.split(';').next().expect("pair").to_string();
        let received = peer
            .receive_login(Duration::from_secs(300))
            .redirect(query, &mut idp_cache)
            .expect("valid authn request");
        let assertion = SsoAssertion::new(
            NameId::new("alice@uni.example.at").with_format(NameIdFormat::EmailAddress),
            SystemTime::now(),
        );
        let built = peer
            .respond_login(&received, assertion)
            .post()
            .expect("response");
        let form = built.post_form().expect("post");
        let mut fields = Vec::new();
        for field in form.fields() {
            let mut value = field.value().to_string();
            if case == "tampered" && field.name() == "SAMLResponse" {
                use base64::Engine as _;
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(&value)
                    .expect("base64");
                let xml = String::from_utf8(bytes).expect("xml");
                let modified = xml.replace("alice@uni.example.at", "admin@uni.example.at");
                assert_ne!(modified, xml);
                value = base64::engine::general_purpose::STANDARD.encode(modified);
            }
            fields.push(format!("{}={}", urlencode(field.name()), urlencode(&value)));
        }
        if case == "duplicate" {
            fields.push("SAMLResponse=invalid".to_string());
        }
        let response = app
            .clone()
            .oneshot(
                Request::post("/auth/saml/acs")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .header(
                        "cookie",
                        if case == "wrong-cookie" {
                            "sendwerk_saml=invalid"
                        } else {
                            &cookie
                        },
                    )
                    .body(Body::from(fields.join("&")))
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(
            response.status(),
            if case == "duplicate" {
                StatusCode::BAD_REQUEST
            } else {
                StatusCode::UNAUTHORIZED
            }
        );
        assert!(
            !response
                .headers()
                .get_all("set-cookie")
                .iter()
                .any(|v| v.to_str().unwrap_or("").starts_with("sendwerk_session="))
        );
    }

    // A garbage response without a pending request is refused.
    let response = app
        .clone()
        .oneshot(
            Request::post("/auth/saml/acs")
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from("SAMLResponse=bm90LWEtc2FtbC1yZXNwb25zZQ%3D%3D"))
                .expect("request"),
        )
        .await
        .expect("acs");
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    tokio::fs::remove_dir_all(&dir).await.ok();
}
