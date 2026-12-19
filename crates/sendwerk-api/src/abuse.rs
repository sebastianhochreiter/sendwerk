//! Die Seite, die ein IT-Leiter sucht, bevor er einen Dienst freigibt.
//!
//! Ein Meldeformular braucht keinen Account, keinen Tracker und keine Datenbank
//! voller Meldungen: es schickt eine Mail an den Betreiber und sagt der Person,
//! dass es angekommen ist. Wer den Empfaenger nicht gesetzt hat, sieht den
//! Hinweis, dass diese Instanz keine Adresse bekanntgibt, statt eines toten
//! Formulars.

use axum::extract::{Form, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use serde::Deserialize;
use std::collections::HashMap;

use crate::{AppState, html, lang_of, prefix_of};

/// Wohin eine Meldung geht. Ohne Adresse gibt es kein Formular, sondern einen
/// Satz, der sagt warum.
pub fn contact() -> Option<String> {
    std::env::var("SENDWERK_ABUSE_EMAIL")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .or_else(|| {
            std::env::var("SENDWERK_ADMIN_EMAILS")
                .ok()
                .and_then(|value| {
                    value
                        .split(',')
                        .next()
                        .map(|first| first.trim().to_string())
                })
                .filter(|value| !value.is_empty())
        })
}

struct Texts {
    title: &'static str,
    lead: &'static str,
    name: &'static str,
    mail: &'static str,
    link: &'static str,
    reason: &'static str,
    send: &'static str,
    thanks: &'static str,
    missing: &'static str,
    required: &'static str,
    nomail: &'static str,
    too_many: &'static str,
}

fn texts(lang: &str) -> Texts {
    if lang == "en" {
        Texts {
            title: "Report abuse",
            lead: "If a link on this instance is used to spread something illegal, say so here. A person reads it, not a ticket system.",
            name: "Your name",
            mail: "Your address, so we can answer",
            link: "The link you mean",
            reason: "What is wrong with it",
            send: "Send report",
            thanks: "Thank you. Your report arrived and will be looked at.",
            missing: "This instance has no abuse address configured, so there is nobody to write to. Whoever runs it should set SENDWERK_ABUSE_EMAIL.",
            nomail: "This instance cannot send mail, so the report cannot reach anybody. Whoever runs it should configure SENDWERK_SMTP_HOST and the address SENDWERK_ABUSE_EMAIL.",
            required: "A link and a description are needed, otherwise nobody can act.",
            too_many: "Too many reports from this network just now. Please try again later.",
        }
    } else {
        Texts {
            title: "Missbrauch melden",
            lead: "Wenn ein Link auf dieser Instanz für etwas Rechtswidriges benutzt wird, steht es hier. Das liest ein Mensch, kein Ticketsystem.",
            name: "Ihr Name",
            mail: "Ihre Adresse, damit wir antworten können",
            link: "Um welchen Link es geht",
            reason: "Was daran nicht stimmt",
            send: "Meldung senden",
            thanks: "Danke. Ihre Meldung ist angekommen und wird angesehen.",
            missing: "Auf dieser Instanz ist keine Missbrauchsadresse hinterlegt, es gibt also niemanden, der die Meldung liest. Wer sie betreibt, sollte SENDWERK_ABUSE_EMAIL setzen.",
            nomail: "Diese Instanz kann keine Mail verschicken, die Meldung erreicht also niemanden. Wer sie betreibt, sollte SENDWERK_SMTP_HOST und SENDWERK_ABUSE_EMAIL setzen.",
            required: "Ein Link und eine Beschreibung werden gebraucht, sonst kann niemand etwas tun.",
            too_many: "Zu viele Meldungen aus diesem Netz in kurzer Zeit. Bitte später erneut versuchen.",
        }
    }
}

const STYLE: &str = r##"
.abuse{max-width:560px;margin:0 auto}
.abuse label{display:block;font-size:13px;color:var(--muted);margin:14px 0 4px}
.abuse input,.abuse textarea{width:100%;padding:10px 12px;border:1px solid var(--line);border-radius:8px;font:inherit;background:#fff}
.abuse textarea{min-height:110px;resize:vertical}
.abuse button{margin-top:16px}
"##;

fn page(lang: &str, pre: &str, body: &str) -> String {
    let t = texts(lang);
    let back = if lang == "en" { "Back" } else { "Zurück" };
    format!(
        r##"<!doctype html><html lang="{lang}"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1"><title>{title}</title>
<style nonce="{nonce}">
:root{{--ink:#151a1f;--muted:#5c6673;--line:#e2e6eb;--accent:#1f5eff}}
body{{margin:0;font:15px/1.6 system-ui,-apple-system,"Segoe UI",sans-serif;color:var(--ink);background:#f5f6f8}}
main{{max-width:640px;margin:0 auto;padding:40px 20px}}
h1{{font-size:24px;margin:0 0 10px}}
.card{{background:#fff;border:1px solid var(--line);border-radius:14px;padding:22px;margin-top:18px}}
a{{color:var(--accent)}}
.muted{{color:#5c6673;font-size:14px}}
{style}
</style></head><body><main><div class="abuse"><h1>{title}</h1><div class="card">{body}</div>
<p><a href="{pre}/">{back}</a></p></div></main></body></html>"##,
        lang = if lang == "en" { "en" } else { "de" },
        title = t.title,
        nonce = crate::page_nonce(),
        style = STYLE,
        body = body,
        pre = pre,
    )
}

/// GET /abuse
pub async fn page_get(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let lang = lang_of(&headers, &HashMap::new());
    let t = texts(&lang);
    let pre = prefix_of(&headers);

    // Eine Demo nimmt keine Meldungen an, sie ist selbst nur ein Schaufenster.
    // Statt eines toten Formulars steht hier, wo eine Meldung hingehoert.
    if state.demo {
        let text = if lang == "en" {
            r#"This is a demo instance: it keeps nothing and answers nobody. If something here is used for abuse, or if you want to report a problem with the software, write to the project: <a href="https://github.com/sebastianhochreiter/sendwerk/issues">github.com/sebastianhochreiter/sendwerk</a>."#
        } else {
            r#"Dies ist eine Demo-Instanz: sie behält nichts und antwortet niemandem. Wenn hier etwas missbraucht wird oder Sie ein Problem mit der Software melden wollen, schreiben Sie an das Projekt: <a href="https://github.com/sebastianhochreiter/sendwerk/issues">github.com/sebastianhochreiter/sendwerk</a>."#
        };
        return Html(page(&lang, &pre, &format!(r##"<p>{text}</p>"##))).into_response();
    }

    let Some(address) = contact() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Html(page(&lang, &pre, &format!(r##"<p>{}</p>"##, t.missing))),
        )
            .into_response();
    };

    let body = format!(
        r##"<p>{lead}</p>
<p class="muted">{address}</p>
<form method="post" action="{pre}/abuse">
  <label for="link">{link}</label>
  <input id="link" name="link" required placeholder="https://">
  <label for="reason">{reason}</label>
  <textarea id="reason" name="reason" required></textarea>
  <label for="name">{name}</label>
  <input id="name" name="name" autocomplete="name">
  <label for="mail">{mail}</label>
  <input id="mail" name="mail" type="email" autocomplete="email">
  <button type="submit">{send}</button>
</form>"##,
        lead = t.lead,
        address = address,
        link = t.link,
        reason = t.reason,
        name = t.name,
        mail = t.mail,
        send = t.send,
        pre = pre,
    );
    Html(page(&lang, &pre, &body)).into_response()
}

#[derive(Debug, Deserialize)]
pub struct Report {
    #[serde(default)]
    link: String,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    mail: String,
}

/// POST /abuse
pub async fn page_post(
    State(state): State<AppState>,
    crate::auth::Peer(peer): crate::auth::Peer,
    headers: HeaderMap,
    Form(report): Form<Report>,
) -> Response {
    let lang = lang_of(&headers, &HashMap::new());
    let t = texts(&lang);
    let pre = prefix_of(&headers);

    let link = report.link.trim();
    let reason = report.reason.trim();
    if link.is_empty() || reason.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Html(page(&lang, &pre, &format!(r##"<p>{}</p>"##, t.required))),
        )
            .into_response();
    }

    // The form needs no account, and every report becomes a mail to the
    // operator, so it is a way to flood a mailbox. Five per network and hour,
    // and a length that fits a report and not a novel.
    let key = format!("abuse|{}", state.block_of(&headers, peer));
    if let Err(wait) = state.unlock_limit.check_with(
        &key,
        time::OffsetDateTime::now_utc().unix_timestamp(),
        5,
        3600,
    ) {
        let mut response = (
            StatusCode::TOO_MANY_REQUESTS,
            Html(page(&lang, &pre, &format!(r##"<p>{}</p>"##, t.too_many))),
        )
            .into_response();
        if let Ok(value) = wait.to_string().parse() {
            response
                .headers_mut()
                .insert(axum::http::header::RETRY_AFTER, value);
        }
        return response;
    }
    let link: String = link.chars().take(2_000).collect();
    let reason: String = reason.chars().take(8_000).collect();
    let link = link.as_str();
    let reason = reason.as_str();

    let Some(address) = contact() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Html(page(&lang, &pre, t.missing)),
        )
            .into_response();
    };

    // Was hier ankommt, geht in eine Mail und nirgendwo sonst hin: keine
    // Datenbank voller Meldungen, keine Adressen, die niemand bestellt hat.
    let mut text = format!(
        "Meldung über das Formular\n\nLink: {link}\n\nWas nicht stimmt:\n{reason}\n\nVon: {} <{}>\n",
        if report.name.trim().is_empty() {
            "ohne Namen"
        } else {
            report.name.trim()
        },
        if report.mail.trim().is_empty() {
            "ohne Adresse"
        } else {
            report.mail.trim()
        },
    );
    if let Some(mailer) = state.mailer.as_ref() {
        text.push_str(&format!("\nInstanz: {}\n", mailer.base_url));
    }

    let Some(mailer) = state.mailer.clone() else {
        tracing::warn!("abuse report arrived but the instance cannot send mail");
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Html(page(&lang, &pre, t.nomail)),
        )
            .into_response();
    };
    let subject = if lang == "en" {
        "Abuse report".to_string()
    } else {
        "Missbrauchsmeldung".to_string()
    };
    if let Err(error) = crate::mail::send_notice(&mailer, &address, &subject, &text).await {
        tracing::warn!(%error, "abuse report could not be sent");
        return (StatusCode::BAD_GATEWAY, Html(page(&lang, &pre, t.missing))).into_response();
    }
    html(page(&lang, &pre, &format!(r##"<p>{}</p>"##, t.thanks))).into_response()
}
