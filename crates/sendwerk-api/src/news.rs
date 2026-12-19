//! The newsletter of the project site.
//!
//! The landing page is a static site, so its form posts here. Everything below
//! is the double opt in: a request that mails a confirmation, a confirm page and
//! a one click unsubscribe. It is rate limited per address and per network.

use super::*;

// --- newsletter -------------------------------------------------------------
//
// The landing page is static and lives on GitHub Pages, so the form cannot post
// to werkmail directly: that endpoint sends no CORS headers. This route is a
// thin, rate limited proxy that forwards one address and the consent wording.

#[derive(Debug, Deserialize)]
pub(crate) struct SubscribeForm {
    email: String,
    #[serde(default)]
    consent_text: Option<String>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    website: Option<String>,
}

fn allowed_origin(headers: &HeaderMap) -> Option<String> {
    let origin = headers.get(header::ORIGIN)?.to_str().ok()?;
    let allowed = std::env::var("SENDWERK_NEWS_ORIGINS").unwrap_or_else(|_| {
        "https://sendwerk.eu,https://sebastianhochreiter.github.io,http://127.0.0.1:8899,http://localhost:8899".into()
    });
    allowed
        .split(',')
        .map(str::trim)
        .find(|entry| *entry == origin)
        .map(str::to_string)
}

fn with_cors(mut response: Response, headers: &HeaderMap) -> Response {
    if let Some(origin) = allowed_origin(headers)
        && let Ok(value) = origin.parse()
    {
        response
            .headers_mut()
            .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, value);
        if let Ok(value) = "content-type".parse() {
            response
                .headers_mut()
                .insert(header::ACCESS_CONTROL_ALLOW_HEADERS, value);
        }
        if let Ok(value) = "POST, OPTIONS".parse() {
            response
                .headers_mut()
                .insert(header::ACCESS_CONTROL_ALLOW_METHODS, value);
        }
    }
    response
}

pub(crate) async fn news_preflight(headers: HeaderMap) -> Response {
    with_cors(StatusCode::NO_CONTENT.into_response(), &headers)
}

/// Every sentence the newsletter hands back, in both languages. Keeping them in
/// one table means a new message cannot be added in only one language.
struct NewsText {
    check_inbox: &'static str,
    invalid_email: &'static str,
    too_many: &'static str,
    not_configured: &'static str,
    failed: &'static str,
    page_unknown_link: &'static str,
    page_error: &'static str,
    page_confirmed: &'static str,
    page_unsubscribed: &'static str,
    missing_token: &'static str,
    missing_token_retry: &'static str,
    link_expired: &'static str,
    store_failed: &'static str,
    read_failed: &'static str,
    confirmed: &'static str,
    unsubscribed: &'static str,
    home: &'static str,
}

const NEWS_DE: NewsText = NewsText {
    check_inbox: "Bitte bestätigen Sie die Mail in Ihrem Postfach.",
    invalid_email: "Bitte geben Sie eine gültige E-Mail-Adresse an.",
    too_many: "Zu viele Anfragen. Bitte später erneut.",
    not_configured: "Der Versand ist gerade nicht eingerichtet. Bitte später erneut.",
    failed: "Das hat nicht geklappt. Bitte später erneut.",
    page_unknown_link: "Unbekannter Link",
    page_error: "Fehler",
    page_confirmed: "Eingetragen",
    page_unsubscribed: "Ausgetragen",
    missing_token: "Diesem Link fehlt die Kennung.",
    missing_token_retry: "Diesem Link fehlt die Kennung. Bitte fordern Sie die Mail erneut an.",
    link_expired: "Dieser Link ist nicht mehr gültig.",
    store_failed: "Der Eintrag konnte nicht gespeichert werden. Bitte später erneut.",
    read_failed: "Der Eintrag konnte nicht gelesen werden. Bitte später erneut.",
    confirmed: "Danke, Ihre Anmeldung ist bestätigt. Sie hören von uns, wenn es etwas zu berichten gibt, und sonst nicht.",
    unsubscribed: "Ihre Adresse ist entfernt. Es kommt nichts mehr.",
    home: "Zur Startseite",
};

const NEWS_EN: NewsText = NewsText {
    check_inbox: "Please confirm the mail in your inbox.",
    invalid_email: "Please enter a valid email address.",
    too_many: "Too many requests. Please try again later.",
    not_configured: "Sending is not set up right now. Please try again later.",
    failed: "That did not work. Please try again later.",
    page_unknown_link: "Unknown link",
    page_error: "Error",
    page_confirmed: "Confirmed",
    page_unsubscribed: "Unsubscribed",
    missing_token: "This link carries no identifier.",
    missing_token_retry: "This link carries no identifier. Please request the mail again.",
    link_expired: "This link is no longer valid.",
    store_failed: "The entry could not be saved. Please try again later.",
    read_failed: "The entry could not be read. Please try again later.",
    confirmed: "Thank you, your subscription is confirmed. You hear from us when there is something to report, and otherwise not.",
    unsubscribed: "Your address is removed. Nothing more will arrive.",
    home: "Go to the start page",
};

fn news_text(lang: mail::Lang) -> &'static NewsText {
    match lang {
        mail::Lang::De => &NEWS_DE,
        mail::Lang::En => &NEWS_EN,
    }
}

pub(crate) async fn news_subscribe(
    State(state): State<AppState>,
    auth::Peer(peer): auth::Peer,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(body): Json<SubscribeForm>,
) -> Response {
    let lang = mail::Lang::parse(&lang_of(&headers, &query));
    let text = news_text(lang);
    let answer = |status: StatusCode, message: &str| {
        with_cors(
            (status, Json(json!({ "message": message }))).into_response(),
            &headers,
        )
    };

    // A hidden field only a script fills. Silent success, so a bot learns nothing.
    if body
        .website
        .as_deref()
        .is_some_and(|value| !value.trim().is_empty())
    {
        return answer(StatusCode::OK, text.check_inbox);
    }

    let consent = body.consent_text.clone().unwrap_or_else(|| {
        match lang {
            mail::Lang::De => "Ich möchte den Sendwerk-Newsletter erhalten.",
            mail::Lang::En => "I want to receive the Sendwerk newsletter.",
        }
        .to_string()
    });
    let source = body.source.clone().unwrap_or_else(|| "landing".to_string());

    let email = body.email.trim().to_lowercase();
    let plausible = email.len() >= 6
        && email.matches('@').count() == 1
        && !email.contains(char::is_whitespace)
        && email
            .split('@')
            .nth(1)
            .is_some_and(|domain| domain.contains('.'));
    if !plausible {
        return answer(StatusCode::BAD_REQUEST, text.invalid_email);
    }

    // The address in the form is free to invent, so the network is counted too:
    // otherwise this form mails a confirmation to anybody, as often as it likes.
    let block = state.block_of(&headers, peer);
    if state
        .news_block_limit
        .check_with(&block, OffsetDateTime::now_utc().unix_timestamp(), 10, 3600)
        .is_err()
    {
        return answer(StatusCode::TOO_MANY_REQUESTS, text.too_many);
    }
    if !state.note_subscribe(email.as_str()) {
        return answer(StatusCode::TOO_MANY_REQUESTS, text.too_many);
    }

    let Some(mailer) = state.mailer.clone() else {
        return answer(StatusCode::SERVICE_UNAVAILABLE, text.not_configured);
    };

    let token = uuid::Uuid::new_v4().simple().to_string();
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let token = match state.db.news_pending(&email, &token, &consent, now) {
        Ok(token) => token,
        Err(error) => {
            tracing::warn!(%error, "newsletter could not be stored");
            return answer(StatusCode::INTERNAL_SERVER_ERROR, text.failed);
        }
    };

    match mail::send_news_confirmation(&mailer, &email, &token, lang).await {
        Ok(()) => {
            let _ = state.db.record_event("news.requested", &source, &email);
            answer(StatusCode::OK, text.check_inbox)
        }
        Err(error) => {
            tracing::warn!(%error, "newsletter confirmation mail failed");
            answer(StatusCode::BAD_GATEWAY, text.failed)
        }
    }
}

/// How long the link in a confirmation mail works.
const CONFIRM_WINDOW_SECONDS: i64 = 48 * 3600;

#[derive(Debug, serde::Deserialize)]
pub(crate) struct NewsAction {
    t: String,
    lang: Option<String>,
}

/// GET /news/confirm: only shows the button. A mail scanner that opens every
/// link in a mail would otherwise confirm (or unsubscribe) on its own, which
/// makes the double opt in worth nothing. Acting needs a POST.
pub(crate) async fn news_confirm_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    news_ask(&state, &headers, &query, "confirm")
}

pub(crate) async fn news_unsubscribe_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    news_ask(&state, &headers, &query, "unsubscribe")
}

fn news_ask(
    state: &AppState,
    headers: &HeaderMap,
    query: &HashMap<String, String>,
    action: &str,
) -> Response {
    let lang = mail::Lang::parse(&lang_of(headers, query));
    let text = news_text(lang);
    let Some(token) = query.get("t").map(String::as_str) else {
        let message = if action == "confirm" {
            text.missing_token_retry
        } else {
            text.missing_token
        };
        return news_page(state, lang, text.page_unknown_link, message);
    };
    let token: String = token.chars().filter(char::is_ascii_alphanumeric).collect();
    let (title, button) = match (action, lang) {
        ("confirm", mail::Lang::De) => ("Anmeldung bestätigen", "Ja, anmelden"),
        ("confirm", mail::Lang::En) => ("Confirm your subscription", "Yes, subscribe me"),
        (_, mail::Lang::De) => ("Abmelden", "Ja, abmelden"),
        (_, mail::Lang::En) => ("Unsubscribe", "Yes, unsubscribe me"),
    };
    let prefix = crate::prefix_of(headers);
    html(format!(
        r#"<!DOCTYPE html><html lang="{code}"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{title} · Sendwerk</title>
<style nonce="{nonce}">
body{{margin:0;background:#f5f6f8;color:#151a1f;font:16px/1.6 -apple-system,BlinkMacSystemFont,"Segoe UI",Helvetica,Arial,sans-serif}}
main{{max-width:560px;margin:12vh auto;padding:36px;background:#fff;border:1px solid #e2e6eb;border-radius:16px}}
h1{{font-size:24px;margin:0 0 18px}}
button{{padding:11px 16px;border:0;border-radius:10px;background:#0e4a3a;color:#fff;font:inherit;font-weight:600;cursor:pointer}}
</style></head><body><main><h1>{title}</h1>
<form method="post" action="{prefix}/news/{action}"><input type="hidden" name="t" value="{token}"><input type="hidden" name="lang" value="{code}"><button type="submit">{button}</button></form></main></body></html>"#,
        nonce = crate::page_nonce(),
        code = lang.code()
    ))
}

/// POST /news/confirm: the consent itself. Only a pending address, only within
/// 48 hours of the mail, so an old link cannot bring back an address that has
/// since left.
pub(crate) async fn news_confirm(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<NewsAction>,
) -> Response {
    let query: HashMap<String, String> = form
        .lang
        .iter()
        .map(|lang| ("lang".to_string(), lang.clone()))
        .collect();
    let lang = mail::Lang::parse(&lang_of(&headers, &query));
    let text = news_text(lang);

    match state.db.news_by_token(&form.t) {
        Ok(Some(record)) => {
            let now = OffsetDateTime::now_utc().unix_timestamp();
            if record.state == "confirmed" {
                return news_page(&state, lang, text.page_confirmed, text.confirmed);
            }
            if record.state != "pending" || now - record.at > CONFIRM_WINDOW_SECONDS {
                return news_page(&state, lang, text.page_unknown_link, text.link_expired);
            }
            if state.db.news_set_state(&record.email, "confirmed").is_err() {
                return news_page(&state, lang, text.page_error, text.store_failed);
            }
            let _ = state
                .db
                .record_event("news.confirmed", "landing", &record.email);
            news_page(&state, lang, text.page_confirmed, text.confirmed)
        }
        Ok(None) => news_page(&state, lang, text.page_unknown_link, text.link_expired),
        Err(_) => news_page(&state, lang, text.page_error, text.read_failed),
    }
}

/// POST /news/unsubscribe: one click out, no questions asked.
pub(crate) async fn news_unsubscribe(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<NewsAction>,
) -> Response {
    let query: HashMap<String, String> = form
        .lang
        .iter()
        .map(|lang| ("lang".to_string(), lang.clone()))
        .collect();
    let lang = mail::Lang::parse(&lang_of(&headers, &query));
    let text = news_text(lang);

    match state.db.news_by_token(&form.t) {
        Ok(Some(record)) => {
            let _ = state.db.news_set_state(&record.email, "out");
            let _ = state
                .db
                .record_event("news.unsubscribed", "landing", &record.email);
            if let Some(mailer) = state.mailer.clone() {
                let address = record.email.clone();
                tokio::spawn(async move {
                    let _ = mail::send_news_farewell(&mailer, &address, lang).await;
                });
            }
            news_page(&state, lang, text.page_unsubscribed, text.unsubscribed)
        }
        Ok(None) => news_page(&state, lang, text.page_unknown_link, text.link_expired),
        Err(_) => news_page(&state, lang, text.page_error, text.read_failed),
    }
}

fn news_page(state: &AppState, lang: mail::Lang, title: &str, message: &str) -> Response {
    let home = if state.base_url.is_empty() {
        "/".to_string()
    } else {
        format!("{}/", state.base_url)
    };
    let home_label = news_text(lang).home;
    html(format!(
        r#"<!DOCTYPE html><html lang="{code}"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{title} · Sendwerk</title>
<style nonce="{nonce}">
body{{margin:0;background:#f5f6f8;color:#151a1f;font:16px/1.6 -apple-system,BlinkMacSystemFont,"Segoe UI",Helvetica,Arial,sans-serif}}
main{{max-width:560px;margin:12vh auto;padding:36px;background:#fff;border:1px solid #e2e6eb;border-radius:16px}}
h1{{font-size:24px;margin:0 0 12px}}p{{margin:0 0 18px;color:#5c6673}}
a{{display:inline-block;padding:11px 16px;border-radius:10px;background:#0e4a3a;color:#fff;text-decoration:none;font-weight:600}}
</style></head><body><main><h1>{title}</h1><p>{message}</p><a href="{home}">{home_label}</a></main></body></html>"#,
        nonce = crate::page_nonce(),
        code = lang.code()
    ))
}
