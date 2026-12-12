//! Mail.
//!
//! One message per recipient, plain text plus a small HTML part, no tracking,
//! no images, no external assets. The link is the whole point of the message,
//! so the text around it stays short.
//!
//! Submission goes through an authenticated SMTP endpoint (STARTTLS on 587). The
//! configuration comes from the environment so a deployment can point it at any
//! relay without a rebuild.

use lettre::message::header::ContentType;
use lettre::message::{Mailbox, MultiPart, SinglePart};
use lettre::transport::smtp::authentication::Credentials;
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use sendwerk_core::Transfer;

#[derive(Clone, Debug)]
pub struct MailerConfig {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    pub from: String,
    pub from_name: String,
    pub base_url: String,
}

impl MailerConfig {
    pub fn from_env() -> Option<Self> {
        let host = std::env::var("SENDWERK_SMTP_HOST").ok()?;
        let username = std::env::var("SENDWERK_SMTP_USER").ok()?;
        let password = std::env::var("SENDWERK_SMTP_PASS").ok()?;
        let from = std::env::var("SENDWERK_SMTP_FROM").ok()?;
        Some(Self {
            host,
            port: std::env::var("SENDWERK_SMTP_PORT")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(587),
            username,
            password,
            from,
            from_name: std::env::var("SENDWERK_SMTP_FROM_NAME")
                .unwrap_or_else(|_| "Sendwerk".to_string()),
            base_url: std::env::var("SENDWERK_BASE_URL")
                .unwrap_or_else(|_| "http://127.0.0.1:8080".to_string()),
        })
    }

    fn transport(&self) -> AsyncSmtpTransport<Tokio1Executor> {
        let credentials = Credentials::new(self.username.clone(), self.password.clone());
        match AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&self.host) {
            Ok(builder) => builder.port(self.port).credentials(credentials).build(),
            Err(_) => AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&self.host)
                .port(self.port)
                .credentials(credentials)
                .build(),
        }
    }

    /// The confirmation link for a newsletter signup.
    #[must_use]
    pub fn news_link(&self, token: &str, action: &str) -> String {
        format!(
            "{}/news/{}?t={}",
            self.base_url.trim_end_matches('/'),
            action,
            token
        )
    }

    #[must_use]
    pub fn link(&self, transfer: &Transfer) -> String {
        format!(
            "{}/t/{}",
            self.base_url.trim_end_matches('/'),
            transfer.id()
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    De,
    En,
}

impl Lang {
    #[must_use]
    pub fn parse(value: &str) -> Self {
        if value == "en" { Self::En } else { Self::De }
    }
}

/// Sends the download link to every recipient of a transfer. Returns how many
/// messages went out, so the caller can log it.
pub async fn send_links(
    config: &MailerConfig,
    transfer: &Transfer,
    lang: Lang,
) -> Result<usize, String> {
    let recipients = transfer.recipients();
    if recipients.is_empty() {
        return Ok(0);
    }

    let transport = config.transport();
    let link = config.link(transfer);
    let files: Vec<String> = transfer
        .files()
        .iter()
        .map(|file| format!("{} ({})", file.name(), human(file.size())))
        .collect();

    let (subject, text, html) = match lang {
        Lang::De => (
            format!("{} Datei(en) für Sie", files.len()),
            format!(
                "Guten Tag\n\njemand hat Ihnen {} Datei(en) über Sendwerk geschickt:\n\n{}\n\n\
                 Herunterladen: {}\n\nDer Link ist bis {} gültig.\n",
                files.len(),
                files.join("\n"),
                link,
                date(transfer)
            ),
            html_body("Dateien für Sie", &link, transfer, &files, "Herunterladen"),
        ),
        Lang::En => (
            format!("{} file(s) for you", files.len()),
            format!(
                "Hello\n\nsomeone sent you {} file(s) with Sendwerk:\n\n{}\n\n\
                 Download: {}\n\nThe link is valid until {}.\n",
                files.len(),
                files.join("\n"),
                link,
                date(transfer)
            ),
            html_body("Files for you", &link, transfer, &files, "Download"),
        ),
    };

    let mut sent = 0;
    for recipient in recipients {
        let from_address = config
            .from
            .parse()
            .map_err(|e: lettre::address::AddressError| e.to_string())?;
        let message = Message::builder()
            .from(Mailbox::new(Some(config.from_name.clone()), from_address))
            .to(recipient
                .parse()
                .map_err(|e: lettre::address::AddressError| e.to_string())?)
            .subject(subject.clone())
            .multipart(
                MultiPart::alternative()
                    .singlepart(
                        SinglePart::builder()
                            .header(ContentType::TEXT_PLAIN)
                            .body(text.clone()),
                    )
                    .singlepart(
                        SinglePart::builder()
                            .header(ContentType::TEXT_HTML)
                            .body(html.clone()),
                    ),
            )
            .map_err(|e| e.to_string())?;

        transport.send(message).await.map_err(|e| e.to_string())?;
        sent += 1;
    }
    Ok(sent)
}

fn html_body(
    heading: &str,
    link: &str,
    transfer: &Transfer,
    files: &[String],
    cta: &str,
) -> String {
    let items: String = files
        .iter()
        .map(|file| {
            format!(
                r#"<li style="margin:0 0 6px">{}</li>"#,
                file.replace('&', "&amp;").replace('<', "&lt;")
            )
        })
        .collect();
    format!(
        r#"<!doctype html><html><body style="margin:0;padding:24px;background:#f5f6f8;font:16px/1.5 -apple-system,Segoe UI,Roboto,sans-serif;color:#151a1f">
<table role="presentation" cellpadding="0" cellspacing="0" width="100%" style="max-width:520px;margin:0 auto;background:#fff;border:1px solid #e2e6eb;border-radius:12px">
<tr><td style="padding:26px">
<h1 style="font-size:22px;margin:0 0 10px">{heading}</h1>
<p style="margin:0 0 14px;color:#5c6673">Gültig bis {date}</p>
<ul style="margin:0 0 20px;padding-left:18px">{items}</ul>
<p style="margin:0 0 22px"><a href="{link}" style="display:inline-block;padding:12px 20px;background:#1f5eff;color:#fff;text-decoration:none;border-radius:9px;font-weight:600">{cta}</a></p>
<p style="margin:0;color:#5c6673;font-size:13px">Der Link ist bis {date} gültig. Danach werden die Dateien gelöscht.</p>
</td></tr></table></body></html>"#,
        heading = heading,
        date = date(transfer),
        items = items,
        link = link,
        cta = cta,
    )
}

fn date(transfer: &Transfer) -> String {
    let expires = transfer.expires_at();
    format!(
        "{:02}.{:02}.{}",
        expires.day(),
        u8::from(expires.month()),
        expires.year()
    )
}

fn human(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let value = bytes as f64;
    if value < KB {
        format!("{bytes} B")
    } else if value < KB * KB {
        format!("{:.1} KB", value / KB)
    } else if value < KB * KB * KB {
        format!("{:.1} MB", value / (KB * KB))
    } else {
        format!("{:.2} GB", value / (KB * KB * KB))
    }
}

/// One short message, same shape as the others: text plus minimal HTML.
pub async fn send_notice(
    config: &MailerConfig,
    to: &str,
    subject: &str,
    text: &str,
) -> Result<(), String> {
    let transport = config.transport();
    let html = format!(
        "<div style=\"font-family:Arial,Helvetica,sans-serif;font-size:15px;line-height:1.5;color:#151a1f\">{}</div>",
        text.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('\n', "<br>")
    );
    let message = Message::builder()
        .from(Mailbox::new(
            Some(config.from_name.clone()),
            config
                .from
                .parse()
                .map_err(|e: lettre::address::AddressError| e.to_string())?,
        ))
        .to(to
            .parse()
            .map_err(|e: lettre::address::AddressError| e.to_string())?)
        .subject(subject)
        .multipart(MultiPart::alternative_plain_html(text.to_string(), html))
        .map_err(|e| e.to_string())?;

    transport
        .send(message)
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Sends the double opt-in mail. Nothing is stored as confirmed before the
/// recipient opens the link, which is what the consent wording promises.
pub async fn send_news_confirmation(
    config: &MailerConfig,
    to: &str,
    token: &str,
) -> Result<(), String> {
    let confirm = config.news_link(token, "confirm");
    let stop = config.news_link(token, "unsubscribe");
    let body = format!(
        "Hallo,\n\n\
         bitte bestätigen Sie, dass Sie den Sendwerk-Newsletter erhalten möchten:\n\n\
         {confirm}\n\n\
         Ohne Klick auf diesen Link tragen wir nichts ein, und die Adresse wird nicht verwendet.\n\n\
         Abmelden können Sie sich jederzeit hier:\n{stop}\n\n\
         Sendwerk\n"
    );
    deliver(config, to, "Bitte bestätigen: Sendwerk-Newsletter", body).await
}

/// Tells an address that it is off the list.
pub async fn send_news_farewell(config: &MailerConfig, to: &str) -> Result<(), String> {
    deliver(
        config,
        to,
        "Ausgetragen: Sendwerk-Newsletter",
        "Sie wurden aus dem Sendwerk-Newsletter ausgetragen. Es kommt nichts mehr.\n\nSendwerk\n"
            .to_string(),
    )
    .await
}

async fn deliver(
    config: &MailerConfig,
    to: &str,
    subject: &str,
    body: String,
) -> Result<(), String> {
    let from = config
        .from
        .parse()
        .map_err(|e: lettre::address::AddressError| e.to_string())?;
    let to = to
        .parse()
        .map_err(|e: lettre::address::AddressError| e.to_string())?;
    let message = Message::builder()
        .from(from)
        .to(to)
        .subject(subject)
        .header(lettre::message::header::ContentType::TEXT_PLAIN)
        .body(body)
        .map_err(|e| e.to_string())?;
    config
        .transport()
        .send(message)
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}
