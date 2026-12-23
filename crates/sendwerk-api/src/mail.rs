//! Mail.
//!
//! One message per recipient, plain text plus a small HTML part, no tracking,
//! no images, no external assets. The link is the whole point of the message,
//! so the text around it stays short.
//!
//! Every message uses the selected SMTP or transactional HTTP mail provider.
//! Credentials are configured through the environment and never exposed by the UI.

use lettre::message::header::ContentType;
use lettre::message::{Mailbox, MultiPart};
use lettre::transport::smtp::authentication::Credentials;
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use sendwerk_core::Transfer;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SmtpSecurity {
    Auto,
    StartTls,
    Tls,
    Plain,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MailBackend {
    Smtp(SmtpSecurity),
    Resend,
    Brevo,
}

#[derive(Clone)]
pub struct MailerConfig {
    pub backend: MailBackend,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    pub from: String,
    pub from_name: String,
    pub base_url: String,
}

impl std::fmt::Debug for MailerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MailerConfig")
            .field("backend", &self.backend)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("from", &self.from)
            .finish_non_exhaustive()
    }
}

impl MailBackend {
    pub fn label(self) -> &'static str {
        match self {
            Self::Smtp(_) => "SMTP",
            Self::Resend => "Resend API",
            Self::Brevo => "Brevo API",
        }
    }
}

impl MailerConfig {
    pub fn from_env() -> Result<Option<Self>, String> {
        Self::from_settings(|key| std::env::var(key).ok())
    }

    fn from_settings(get: impl Fn(&str) -> Option<String>) -> Result<Option<Self>, String> {
        let value = |key| get(key).filter(|s| !s.trim().is_empty());
        let host = value("SENDWERK_SMTP_HOST");
        let transport = value("SENDWERK_MAIL_TRANSPORT");
        let tls = value("SENDWERK_SMTP_TLS");
        let legacy_loopback = transport.is_none()
            && matches!(host.as_deref(), Some("localhost" | "127.0.0.1" | "::1"));
        let backend =
            match transport
                .as_deref()
                .unwrap_or(if host.is_some() { "smtp" } else { "off" })
            {
                "off" => return Ok(None),
                "smtp" => MailBackend::Smtp(match tls.as_deref() {
                    None if legacy_loopback => SmtpSecurity::Plain,
                    None if transport.is_none() => SmtpSecurity::StartTls,
                    None | Some("auto") => SmtpSecurity::Auto,
                    Some("starttls") => SmtpSecurity::StartTls,
                    Some("tls") => SmtpSecurity::Tls,
                    Some("plain") => SmtpSecurity::Plain,
                    _ => {
                        return Err("invalid SENDWERK_SMTP_TLS (auto, starttls, tls, plain)".into());
                    }
                }),
                "resend" => MailBackend::Resend,
                "brevo" => MailBackend::Brevo,
                _ => {
                    return Err("invalid SENDWERK_MAIL_TRANSPORT (smtp, resend, brevo, off)".into());
                }
            };
        let smtp = matches!(backend, MailBackend::Smtp(_));
        let default_port = if backend == MailBackend::Smtp(SmtpSecurity::Tls) {
            465
        } else {
            587
        };
        let config = Self {
            backend,
            host: host.unwrap_or_default(),
            port: if smtp {
                match value("SENDWERK_SMTP_PORT") {
                    Some(port) => port.parse().unwrap_or(default_port),
                    None => default_port,
                }
            } else {
                0
            },
            username: if smtp {
                value("SENDWERK_SMTP_USER").unwrap_or_default()
            } else {
                String::new()
            },
            password: if smtp {
                get("SENDWERK_SMTP_PASS").unwrap_or_default()
            } else {
                value("SENDWERK_MAIL_API_KEY").unwrap_or_default()
            },
            from: value("SENDWERK_MAIL_FROM")
                .or_else(|| value("SENDWERK_SMTP_FROM"))
                .ok_or("mail sender address is missing")?,
            from_name: value("SENDWERK_MAIL_FROM_NAME")
                .or_else(|| value("SENDWERK_SMTP_FROM_NAME"))
                .unwrap_or_else(|| "Sendwerk".into()),
            base_url: value("SENDWERK_BASE_URL").unwrap_or_else(|| "http://127.0.0.1:8080".into()),
        };
        config.validate()?;
        Ok(Some(config))
    }

    fn local(&self) -> bool {
        matches!(self.host.as_str(), "localhost" | "127.0.0.1" | "::1")
    }

    pub(crate) fn smtp_security(&self) -> SmtpSecurity {
        match self.backend {
            MailBackend::Smtp(SmtpSecurity::Auto) if self.local() => SmtpSecurity::Plain,
            MailBackend::Smtp(SmtpSecurity::Auto) if self.port == 465 => SmtpSecurity::Tls,
            MailBackend::Smtp(SmtpSecurity::Auto) => SmtpSecurity::StartTls,
            MailBackend::Smtp(mode) => mode,
            _ => SmtpSecurity::StartTls,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        self.from
            .parse::<lettre::Address>()
            .map_err(|_| "invalid sender address")?;
        if self.from_name.chars().any(char::is_control) {
            return Err("invalid sender name".into());
        }
        if matches!(self.backend, MailBackend::Smtp(_)) {
            if self.host.is_empty() || self.port == 0 {
                return Err("SMTP host and port are required".into());
            }
            if self.username.is_empty() != self.password.is_empty() {
                return Err("SMTP username and password must both be set or both empty".into());
            }
            if self.smtp_security() == SmtpSecurity::Plain
                && !self.local()
                && !self.password.is_empty()
            {
                return Err("plaintext SMTP authentication is only allowed on loopback".into());
            }
        } else if self.password.trim().is_empty() {
            return Err("SENDWERK_MAIL_API_KEY is missing".into());
        }
        Ok(())
    }

    fn transport(&self) -> Result<AsyncSmtpTransport<Tokio1Executor>, String> {
        self.validate()?;
        let mut builder = match self.smtp_security() {
            SmtpSecurity::Tls => AsyncSmtpTransport::<Tokio1Executor>::relay(&self.host)
                .map_err(|_| "invalid SMTP TLS host")?,
            SmtpSecurity::StartTls => {
                AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&self.host)
                    .map_err(|_| "invalid SMTP STARTTLS host")?
            }
            _ => AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&self.host),
        }
        .port(self.port)
        .timeout(Some(std::time::Duration::from_secs(10)));
        if !self.username.is_empty() {
            builder = builder.credentials(Credentials::new(
                self.username.clone(),
                self.password.clone(),
            ));
        }
        Ok(builder.build())
    }

    pub async fn check_connection(&self) -> Result<&'static str, String> {
        self.validate()?;
        if matches!(self.backend, MailBackend::Smtp(_)) {
            if self
                .transport()?
                .test_connection()
                .await
                .map_err(|_| "SMTP connection or authentication failed")?
            {
                Ok("SMTP connection and authentication accepted")
            } else {
                Err("SMTP connection failed".into())
            }
        } else {
            Ok("API settings valid; send a test message to verify the API key and sender")
        }
    }

    async fn send_api_at(
        &self,
        endpoint: &str,
        to: &str,
        subject: &str,
        text: &str,
        html: Option<&str>,
    ) -> Result<(), String> {
        self.validate()?;
        to.parse::<lettre::Address>()
            .map_err(|_| "invalid recipient address")?;
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| "could not initialize mail API")?;
        let request = match self.backend {
            MailBackend::Resend => {
                let from = Mailbox::new(
                    Some(self.from_name.clone()),
                    self.from.parse().map_err(|_| "invalid sender address")?,
                )
                .to_string();
                let mut payload =
                    serde_json::json!({"from":from,"to":[to],"subject":subject,"text":text});
                if let Some(html) = html {
                    payload["html"] = serde_json::json!(html);
                }
                client
                    .post(endpoint)
                    .bearer_auth(&self.password)
                    .json(&payload)
            }
            MailBackend::Brevo => {
                let mut payload = serde_json::json!({"sender":{"email":self.from,"name":self.from_name},"to":[{"email":to}],"subject":subject,"textContent":text});
                if let Some(html) = html {
                    payload["htmlContent"] = serde_json::json!(html);
                }
                let mut key = reqwest::header::HeaderValue::from_str(&self.password)
                    .map_err(|_| "invalid mail API key format")?;
                key.set_sensitive(true);
                client.post(endpoint).header("api-key", key).json(&payload)
            }
            _ => return Err("not an HTTP mail provider".into()),
        };
        let response = request
            .send()
            .await
            .map_err(|_| "mail API connection failed")?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(format!(
                "mail API rejected message (HTTP {})",
                response.status().as_u16()
            ))
        }
    }

    async fn send_message(
        &self,
        to: &str,
        subject: &str,
        text: &str,
        html: Option<&str>,
    ) -> Result<(), String> {
        match self.backend {
            MailBackend::Resend => {
                self.send_api_at("https://api.resend.com/emails", to, subject, text, html)
                    .await
            }
            MailBackend::Brevo => {
                self.send_api_at(
                    "https://api.brevo.com/v3/smtp/email",
                    to,
                    subject,
                    text,
                    html,
                )
                .await
            }
            MailBackend::Smtp(_) => {
                let builder = Message::builder()
                    .from(Mailbox::new(
                        Some(self.from_name.clone()),
                        self.from.parse().map_err(|_| "invalid sender address")?,
                    ))
                    .to(to.parse().map_err(|_| "invalid recipient address")?)
                    .subject(subject);
                let message = match html {
                    Some(html) => builder.multipart(MultiPart::alternative_plain_html(
                        text.to_string(),
                        html.to_string(),
                    )),
                    None => builder
                        .header(ContentType::TEXT_PLAIN)
                        .body(text.to_string()),
                }
                .map_err(|_| "could not construct message")?;
                self.transport()?
                    .send(message)
                    .await
                    .map(|_| ())
                    .map_err(|_| "SMTP rejected message or connection failed".into())
            }
        }
    }

    /// The confirmation link for a newsletter signup. The language travels in
    /// the link, so the page behind it answers in the language the subscriber
    /// signed up in, without storing that language next to the address.
    #[must_use]
    pub fn news_link(&self, token: &str, action: &str, lang: Lang) -> String {
        format!(
            "{}/news/{}?t={}&lang={}",
            self.base_url.trim_end_matches('/'),
            action,
            token,
            lang.code()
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

    /// The code used in links and query parameters.
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Self::De => "de",
            Self::En => "en",
        }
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

    let base_link = config.link(transfer);
    let files: Vec<String> = transfer
        .files()
        .iter()
        .map(|file| format!("{} ({})", file.name(), human(file.size())))
        .collect();

    let mut sent = 0;
    for recipient in recipients {
        // Each recipient gets their own capability link: revocable, counted and
        // traceable on its own. Grants without a token fall back to the shared
        // transfer link, which is what older transfers have.
        let link = transfer
            .grant(recipient)
            .map(|grant| format!("{base_link}?g={}", grant.token))
            .unwrap_or_else(|| base_link.clone());
        let (subject, text, html) = link_content(transfer, &files, &link, lang);
        config
            .send_message(recipient, &subject, &text, Some(&html))
            .await?;
        sent += 1;
    }
    Ok(sent)
}

fn link_content(
    transfer: &Transfer,
    files: &[String],
    link: &str,
    lang: Lang,
) -> (String, String, String) {
    match lang {
        Lang::De => (
            format!("{} Datei(en) für Sie", files.len()),
            format!(
                "Guten Tag\n\njemand hat Ihnen {} Datei(en) über Sendwerk geschickt:\n\n{}\
\n\n             Herunterladen: {}\n\nDer Link ist bis {} gültig.\n",
                files.len(),
                files.join("\n"),
                link,
                date(transfer)
            ),
            html_body(
                "Dateien für Sie",
                link,
                transfer,
                files,
                "Herunterladen",
                lang,
            ),
        ),
        Lang::En => (
            format!("{} file(s) for you", files.len()),
            format!(
                "Hello\n\nsomeone sent you {} file(s) with Sendwerk:\n\n{}\
\n\n             Download: {}\n\nThe link is valid until {}.\n",
                files.len(),
                files.join("\n"),
                link,
                date(transfer)
            ),
            html_body("Files for you", link, transfer, files, "Download", lang),
        ),
    }
}

fn html_body(
    heading: &str,
    link: &str,
    transfer: &Transfer,
    files: &[String],
    cta: &str,
    lang: Lang,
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
<p style="margin:0 0 14px;color:#5c6673">{valid} {date}</p>
<ul style="margin:0 0 20px;padding-left:18px">{items}</ul>
<p style="margin:0 0 22px"><a href="{link}" style="display:inline-block;padding:12px 20px;background:#1f5eff;color:#fff;text-decoration:none;border-radius:9px;font-weight:600">{cta}</a></p>
<p style="margin:0;color:#5c6673;font-size:13px">{expiry} {date}. {deletion}</p>
</td></tr></table></body></html>"#,
        heading = heading,
        valid = if lang == Lang::De {
            "Gültig bis"
        } else {
            "Valid until"
        },
        expiry = if lang == Lang::De {
            "Der Link ist gültig bis"
        } else {
            "The link is valid until"
        },
        deletion = if lang == Lang::De {
            "Danach werden die Dateien gelöscht."
        } else {
            "The files will be deleted afterwards."
        },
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
/// Meldung an den Absender, dass der erste Download passiert ist.
#[must_use]
pub fn download_subject(lang: &Lang) -> String {
    match lang {
        Lang::De => "Ihre Dateien wurden heruntergeladen".to_string(),
        Lang::En => "Your files were downloaded".to_string(),
    }
}

#[must_use]
pub fn download_notice(transfer: &Transfer, lang: &Lang) -> String {
    let files = transfer
        .files()
        .iter()
        .map(sendwerk_core::FileEntry::name)
        .collect::<Vec<_>>();
    let list = files.join(", ");
    let when = transfer
        .last_download_at()
        .map(|moment| {
            let format =
                time::macros::format_description!("[day].[month].[year] [hour]:[minute] UTC");
            moment.format(&format).unwrap_or_default()
        })
        .unwrap_or_default();
    match lang {
        Lang::De => format!(
            "Guten Tag\n\nIhr Transfer wurde zum ersten Mal heruntergeladen ({when}).\n\n{list}\n\nBisher {count} von {limit} erlaubten Downloads.\n",
            count = transfer.downloads(),
            limit = transfer.policy().max_downloads(),
        ),
        Lang::En => format!(
            "Hello\n\nyour transfer was downloaded for the first time ({when}).\n\n{list}\n\nSo far {count} of {limit} allowed downloads.\n",
            count = transfer.downloads(),
            limit = transfer.policy().max_downloads(),
        ),
    }
}

/// What an expiring transfer says to its sender. It tells whether anyone has
/// picked the files up yet, which is what a sender wants to know.
#[must_use]
pub fn expiry_notice_sender(transfer: &Transfer, link: &str, lang: Lang) -> (String, String) {
    let downloads = transfer.downloads();
    match lang {
        Lang::De => {
            let status = if downloads == 0 {
                "Bisher hat niemand die Dateien abgeholt.".to_string()
            } else {
                format!("Die Dateien wurden bisher {downloads}-mal abgeholt.")
            };
            (
                "Ihr Transfer läuft morgen ab".to_string(),
                format!(
                    "Guten Tag\n\nIhr Transfer läuft morgen ab und wird danach gelöscht.\n{status}\n\n{link}\n"
                ),
            )
        }
        Lang::En => {
            let status = if downloads == 0 {
                "Nobody has picked up the files yet.".to_string()
            } else {
                format!("The files have been picked up {downloads} time(s) so far.")
            };
            (
                "Your transfer expires tomorrow".to_string(),
                format!(
                    "Hello\n\nYour transfer expires tomorrow and is deleted after that.\n{status}\n\n{link}\n"
                ),
            )
        }
    }
}

/// What a recipient gets who has not picked the files up and whose link is
/// about to run out.
#[must_use]
pub fn expiry_notice_recipient(link: &str, days_left: i64, lang: Lang) -> (String, String) {
    match lang {
        Lang::De => (
            "Erinnerung: Dateien warten auf Sie".to_string(),
            format!(
                "Guten Tag\n\nfür Sie liegen Dateien bereit, die Sie noch nicht abgeholt haben. Der Link läuft in {days_left} Tag(en) ab.\n\n{link}\n"
            ),
        ),
        Lang::En => (
            "Reminder: files are waiting for you".to_string(),
            format!(
                "Hello\n\nfiles are waiting for you that you have not picked up yet. The link expires in {days_left} day(s).\n\n{link}\n"
            ),
        ),
    }
}

pub async fn send_notice(
    config: &MailerConfig,
    to: &str,
    subject: &str,
    text: &str,
) -> Result<(), String> {
    let html = format!(
        "<div style=\"font-family:Arial,Helvetica,sans-serif;font-size:15px;line-height:1.5;color:#151a1f\">{}</div>",
        text.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('\n', "<br>")
    );
    config.send_message(to, subject, text, Some(&html)).await
}

/// Sends the double opt-in mail. Nothing is stored as confirmed before the
/// recipient opens the link, which is what the consent wording promises.
/// Subject and body of the confirmation mail. Separate from sending it, so the
/// wording can be checked without an SMTP server.
#[must_use]
pub fn news_confirmation_text(
    config: &MailerConfig,
    token: &str,
    lang: Lang,
) -> (&'static str, String) {
    let confirm = config.news_link(token, "confirm", lang);
    let stop = config.news_link(token, "unsubscribe", lang);
    match lang {
        Lang::De => (
            "Bitte bestätigen: Sendwerk-Newsletter",
            format!(
                "Hallo,\n\n\
                 bitte bestätigen Sie, dass Sie den Sendwerk-Newsletter erhalten möchten:\n\n\
                 {confirm}\n\n\
                 Ohne Klick auf diesen Link tragen wir nichts ein, und die Adresse wird nicht verwendet.\n\n\
                 Abmelden können Sie sich jederzeit hier:\n{stop}\n\n\
                 Sendwerk\n"
            ),
        ),
        Lang::En => (
            "Please confirm: Sendwerk newsletter",
            format!(
                "Hello,\n\n\
                 please confirm that you want to receive the Sendwerk newsletter:\n\n\
                 {confirm}\n\n\
                 Without a click on that link we store nothing and the address is not used.\n\n\
                 You can unsubscribe at any time here:\n{stop}\n\n\
                 Sendwerk\n"
            ),
        ),
    }
}

pub async fn send_news_confirmation(
    config: &MailerConfig,
    to: &str,
    token: &str,
    lang: Lang,
) -> Result<(), String> {
    let (subject, body) = news_confirmation_text(config, token, lang);
    deliver(config, to, subject, body).await
}

/// Tells an address that it is off the list.
pub async fn send_news_farewell(config: &MailerConfig, to: &str, lang: Lang) -> Result<(), String> {
    let (subject, body) = match lang {
        Lang::De => (
            "Ausgetragen: Sendwerk-Newsletter",
            "Sie wurden aus dem Sendwerk-Newsletter ausgetragen. Es kommt nichts mehr.\n\nSendwerk\n",
        ),
        Lang::En => (
            "Unsubscribed: Sendwerk newsletter",
            "You have been removed from the Sendwerk newsletter. Nothing more will arrive.\n\nSendwerk\n",
        ),
    };
    deliver(config, to, subject, body.to_string()).await
}

/// Sends the one-time access code to the single address the transfer is bound
/// to. Nothing else travels in this mail: no file names, no description, no
/// link to the transfer. The recipient opens the code page and enters the code.
pub async fn send_code(
    config: &MailerConfig,
    transfer: &Transfer,
    code: &str,
    lang: Lang,
) -> Result<(), String> {
    let Some(to) = transfer.code_recipient() else {
        return Ok(());
    };
    let subject = code_subject(transfer, lang);
    let text = code_text(transfer, code, &config.base_url, lang);
    send_notice(config, to, &subject, &text).await
}

/// Neutral subject line: only the word for documents and the reference, never
/// a file name, a patient name or a diagnosis.
#[must_use]
pub fn code_subject(transfer: &Transfer, lang: Lang) -> String {
    match (lang, transfer.reference()) {
        (Lang::De, Some(reference)) => format!("Unterlagen {reference}"),
        (Lang::De, None) => "Unterlagen".to_string(),
        (Lang::En, Some(reference)) => format!("Documents {reference}"),
        (Lang::En, None) => "Documents".to_string(),
    }
}

/// The body of the code mail. Pure, so the wording and the promise not to leak
/// anything beyond the reference can be checked without an SMTP server.
#[must_use]
pub fn code_text(transfer: &Transfer, code: &str, base_url: &str, lang: Lang) -> String {
    let page = format!("{}/code", base_url.trim_end_matches('/'));
    match lang {
        Lang::De => {
            let head = match transfer.reference() {
                Some(reference) => {
                    format!("für Sie liegen Unterlagen bereit (Schadennummer: {reference}).")
                }
                None => "für Sie liegen Unterlagen bereit.".to_string(),
            };
            format!(
                "Guten Tag\n\n{head}\n\nZugangscode: {code}\n\nGeben Sie den Code zusammen mit der E-Mail-Adresse, an die diese Nachricht ging, unter {page} ein. Der Code ist 15 Minuten gültig und lässt sich einmal verwenden.\n\nWar es nicht Ihre Anfrage, ignorieren Sie diese Nachricht.\n"
            )
        }
        Lang::En => {
            let head = match transfer.reference() {
                Some(reference) => {
                    format!("documents are ready for you (claim number: {reference}).")
                }
                None => "documents are ready for you.".to_string(),
            };
            format!(
                "Hello\n\n{head}\n\nAccess code: {code}\n\nEnter the code together with the email address this message was sent to at {page}. The code is valid for 15 minutes and can be used once.\n\nIf this was not your request, ignore this message.\n"
            )
        }
    }
}

async fn deliver(
    config: &MailerConfig,
    to: &str,
    subject: &str,
    body: String,
) -> Result<(), String> {
    config.send_message(to, subject, &body, None).await
}

/// No real transfer, grant, code or subscription is created by a diagnostic.
pub(crate) async fn test_message(
    config: &MailerConfig,
    to: &str,
    kind: &str,
    lang: Lang,
) -> Result<(), String> {
    let mut sample = config.clone();
    sample.base_url = "https://example.invalid".into();
    let transfer = Transfer::new(
        sendwerk_core::Validity::default(),
        sendwerk_core::DownloadPolicy::default(),
    );
    let link = sample.link(&transfer);
    let (subject, text, html) = match kind {
        "transfer" => {
            let (subject, text, html) =
                link_content(&transfer, &["example.txt (1 KB)".into()], &link, lang);
            (subject, text, Some(html))
        }
        "code" => (
            code_subject(&transfer, lang),
            code_text(&transfer, "00000000", &sample.base_url, lang),
            None,
        ),
        "reminder" => {
            let (subject, text) = expiry_notice_recipient(&link, 2, lang);
            (subject, text, None)
        }
        "newsletter" => {
            let (subject, text) = news_confirmation_text(&sample, "invalid-test-token", lang);
            (subject.to_string(), text, None)
        }
        _ => (
            "Sendwerk mail integration".into(),
            "This is a test message from your Sendwerk instance.".into(),
            None,
        ),
    };
    let disclaimer = if lang == Lang::De {
        "TEST — keine echten Dateien, Links oder Zugangscodes."
    } else {
        "TEST — no real files, links or access codes."
    };
    let text = format!("{disclaimer}\n\n{text}");
    let html = html.map(|html| {
        html.replacen(
            "<tr><td style=\"padding:26px\">",
            &format!("<tr><td style=\"padding:26px\"><p>{disclaimer}</p>"),
            1,
        )
    });
    config
        .send_message(to, &format!("[TEST] {subject}"), &text, html.as_deref())
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> MailerConfig {
        MailerConfig {
            backend: MailBackend::Smtp(SmtpSecurity::Auto),
            host: "127.0.0.1".into(),
            port: 587,
            username: "u".into(),
            password: "p".into(),
            from: "sendwerk@example.org".into(),
            from_name: "Sendwerk".into(),
            base_url: "https://files.example.org/sendwerk".into(),
        }
    }

    #[test]
    fn configuration_supports_legacy_smtp_tls_relays_and_api_without_leaking_keys() {
        let parse = |settings: &[(&str, &str)]| {
            MailerConfig::from_settings(|key| {
                settings
                    .iter()
                    .find(|(k, _)| *k == key)
                    .map(|(_, v)| v.to_string())
            })
        };
        assert!(parse(&[]).unwrap().is_none());
        let legacy = parse(&[
            ("SENDWERK_SMTP_HOST", "smtp.example.org"),
            ("SENDWERK_SMTP_USER", "u"),
            ("SENDWERK_SMTP_PASS", "fixture-only"),
            ("SENDWERK_SMTP_FROM", "mail@example.org"),
        ])
        .unwrap()
        .unwrap();
        assert_eq!(legacy.smtp_security(), SmtpSecurity::StartTls);
        assert_eq!(legacy.port, 587);
        assert!(!format!("{legacy:?}").contains("fixture-only"));
        let legacy_loopback = parse(&[
            ("SENDWERK_SMTP_HOST", "127.0.0.1"),
            ("SENDWERK_SMTP_FROM", "mail@example.org"),
        ])
        .unwrap()
        .unwrap();
        assert_eq!(legacy_loopback.smtp_security(), SmtpSecurity::Plain);
        let legacy_465 = parse(&[
            ("SENDWERK_SMTP_HOST", "smtp.example.org"),
            ("SENDWERK_SMTP_PORT", "465"),
            ("SENDWERK_SMTP_FROM", "mail@example.org"),
        ])
        .unwrap()
        .unwrap();
        assert_eq!(legacy_465.smtp_security(), SmtpSecurity::StartTls);
        let automatic_465 = parse(&[
            ("SENDWERK_MAIL_TRANSPORT", "smtp"),
            ("SENDWERK_SMTP_HOST", "smtp.example.org"),
            ("SENDWERK_SMTP_PORT", "465"),
            ("SENDWERK_SMTP_FROM", "mail@example.org"),
        ])
        .unwrap()
        .unwrap();
        assert_eq!(automatic_465.smtp_security(), SmtpSecurity::Tls);
        let tls = parse(&[
            ("SENDWERK_MAIL_TRANSPORT", "smtp"),
            ("SENDWERK_SMTP_TLS", "tls"),
            ("SENDWERK_SMTP_HOST", "smtp.example.org"),
            ("SENDWERK_MAIL_FROM", "mail@example.org"),
        ])
        .unwrap()
        .unwrap();
        assert_eq!(tls.port, 465);
        assert!(tls.transport().is_ok());
        let plain = parse(&[
            ("SENDWERK_MAIL_TRANSPORT", "smtp"),
            ("SENDWERK_SMTP_TLS", "plain"),
            ("SENDWERK_SMTP_HOST", "relay.internal"),
            ("SENDWERK_MAIL_FROM", "mail@example.org"),
        ])
        .unwrap()
        .unwrap();
        assert!(plain.transport().is_ok());
        let legacy_bad_port = parse(&[
            ("SENDWERK_SMTP_HOST", "smtp.example.org"),
            ("SENDWERK_SMTP_PORT", "oops"),
            ("SENDWERK_SMTP_FROM", "mail@example.org"),
        ])
        .unwrap()
        .unwrap();
        assert_eq!(legacy_bad_port.port, 587);
        for settings in [
            vec![("SENDWERK_MAIL_TRANSPORT", "invalid")],
            vec![
                ("SENDWERK_MAIL_TRANSPORT", "smtp"),
                ("SENDWERK_SMTP_TLS", "bad"),
            ],
            vec![("SENDWERK_SMTP_HOST", "smtp.example.org")],
            vec![
                ("SENDWERK_SMTP_HOST", "smtp.example.org"),
                ("SENDWERK_SMTP_FROM", "bad"),
            ],
            vec![
                ("SENDWERK_SMTP_HOST", "smtp.example.org"),
                ("SENDWERK_SMTP_FROM", "mail@example.org"),
                ("SENDWERK_SMTP_USER", "u"),
            ],
            vec![
                ("SENDWERK_SMTP_HOST", "smtp.example.org"),
                ("SENDWERK_SMTP_FROM", "mail@example.org"),
                ("SENDWERK_SMTP_TLS", "plain"),
                ("SENDWERK_SMTP_USER", "u"),
                ("SENDWERK_SMTP_PASS", "p"),
            ],
            vec![
                ("SENDWERK_MAIL_TRANSPORT", "resend"),
                ("SENDWERK_MAIL_FROM", "mail@example.org"),
            ],
        ] {
            assert!(parse(&settings).is_err(), "{settings:?}");
        }
        for (provider, backend) in [
            ("resend", MailBackend::Resend),
            ("brevo", MailBackend::Brevo),
        ] {
            let config = parse(&[
                ("SENDWERK_MAIL_TRANSPORT", provider),
                ("SENDWERK_MAIL_FROM", "mail@example.org"),
                ("SENDWERK_MAIL_API_KEY", "test-token-not-a-key"),
            ])
            .unwrap()
            .unwrap();
            assert_eq!(config.backend, backend);
            assert!(!format!("{config:?}").contains("test-token-not-a-key"));
        }
    }

    #[tokio::test]
    async fn http_providers_use_their_own_authenticated_payload_and_sanitize_errors() {
        use axum::{
            Json, Router,
            extract::State,
            http::{HeaderMap, StatusCode},
            routing::post,
        };
        use tokio::sync::mpsc::unbounded_channel;
        let (tx, mut rx) = unbounded_channel::<(HeaderMap, serde_json::Value)>();
        async fn receive(
            State(tx): State<tokio::sync::mpsc::UnboundedSender<(HeaderMap, serde_json::Value)>>,
            headers: HeaderMap,
            Json(body): Json<serde_json::Value>,
        ) -> StatusCode {
            let status = if body["subject"] == "reject" {
                StatusCode::UNAUTHORIZED
            } else {
                StatusCode::CREATED
            };
            tx.send((headers, body)).unwrap();
            status
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mail", listener.local_addr().unwrap());
        let worker = tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new().route("/mail", post(receive)).with_state(tx),
            )
            .await
            .unwrap()
        });
        let mut config = config();
        for backend in [MailBackend::Resend, MailBackend::Brevo] {
            config.backend = backend;
            assert!(
                config
                    .check_connection()
                    .await
                    .unwrap()
                    .contains("API settings valid")
            );
            config
                .send_api_at(
                    &url,
                    "test@example.org",
                    "subject",
                    "plain",
                    Some("<p>html</p>"),
                )
                .await
                .unwrap();
            let (headers, body) = rx.recv().await.unwrap();
            if backend == MailBackend::Resend {
                assert_eq!(headers["authorization"], "Bearer p");
                assert_eq!(body["to"][0], "test@example.org");
                assert_eq!(body["text"], "plain");
                assert_eq!(body["html"], "<p>html</p>");
            } else {
                assert_eq!(headers["api-key"], "p");
                assert_eq!(body["to"][0]["email"], "test@example.org");
                assert_eq!(body["textContent"], "plain");
                assert_eq!(body["htmlContent"], "<p>html</p>");
            }
            assert_eq!(
                config
                    .send_api_at(&url, "test@example.org", "reject", "plain", None)
                    .await
                    .unwrap_err(),
                "mail API rejected message (HTTP 401)"
            );
            let (_, body) = rx.recv().await.unwrap();
            assert!(body.get("html").is_none() && body.get("htmlContent").is_none());
        }
        assert!(
            config
                .send_api_at(&url, "bad", "subject", "plain", None)
                .await
                .is_err()
        );
        worker.abort();
    }

    /// The language has to travel in the link, otherwise the page behind it
    /// cannot know which language the subscriber signed up in.
    #[test]
    fn the_sender_is_told_whether_anyone_picked_the_files_up() {
        let transfer = Transfer::new(
            sendwerk_core::Validity::default(),
            sendwerk_core::DownloadPolicy::new(0),
        );
        let (subject, text) = expiry_notice_sender(&transfer, "https://x/t/1", Lang::En);
        assert!(subject.contains("tomorrow"));
        assert!(text.contains("Nobody has picked up"), "{text}");
        assert!(text.contains("https://x/t/1"));
        let (_, text) = expiry_notice_sender(&transfer, "https://x/t/1", Lang::De);
        assert!(text.contains("niemand"), "{text}");
    }

    #[test]
    fn the_recipient_reminder_names_the_days_and_the_link() {
        let (subject, text) = expiry_notice_recipient("https://x/t/1", 2, Lang::De);
        assert!(subject.contains("Erinnerung"));
        assert!(
            text.contains("2 Tag(en)") && text.contains("https://x/t/1"),
            "{text}"
        );
        let (_, text) = expiry_notice_recipient("https://x/t/1", 1, Lang::En);
        assert!(text.contains("1 day(s)"), "{text}");
    }

    #[test]
    fn newsletter_links_carry_the_language() {
        let link = config().news_link("abc", "confirm", Lang::En);
        assert_eq!(
            link,
            "https://files.example.org/sendwerk/news/confirm?t=abc&lang=en"
        );
        let link = config().news_link("abc", "unsubscribe", Lang::De);
        assert_eq!(
            link,
            "https://files.example.org/sendwerk/news/unsubscribe?t=abc&lang=de"
        );
    }

    /// The mail itself has to be in the same language as the link it carries.
    #[test]
    fn the_confirmation_mail_is_written_in_the_language_of_the_link() {
        let (subject, body) = news_confirmation_text(&config(), "abc", Lang::En);
        assert_eq!(subject, "Please confirm: Sendwerk newsletter");
        assert!(body.contains("please confirm that you want to receive"));
        assert!(body.contains("news/confirm?t=abc&lang=en"));
        assert!(body.contains("news/unsubscribe?t=abc&lang=en"));
        assert!(!body.contains("bestätigen"));

        let (subject, body) = news_confirmation_text(&config(), "abc", Lang::De);
        assert_eq!(subject, "Bitte bestätigen: Sendwerk-Newsletter");
        assert!(body.contains("news/confirm?t=abc&lang=de"));
    }

    #[test]
    fn only_en_is_english() {
        assert_eq!(Lang::parse("en").code(), "en");
        assert_eq!(Lang::parse("de").code(), "de");
        assert_eq!(Lang::parse("fr").code(), "de");
        assert_eq!(Lang::parse("").code(), "de");
    }

    #[test]
    fn the_code_mail_carries_only_the_code_and_the_reference() {
        let mut transfer = Transfer::new(
            sendwerk_core::Validity::default(),
            sendwerk_core::DownloadPolicy::new(5),
        );
        transfer
            .set_code_recipient(Some("recipient@example.invalid".into()))
            .expect("address");
        transfer.set_reference(Some("Schaden-123456".into()));
        transfer.set_description(Some("Kundin Testperson, vertraulicher Vorgang".into()));
        let file = transfer.add_file("Vertrag-intern.pdf", 4, 4).expect("file");
        transfer
            .file_mut(file)
            .expect("file")
            .mark_chunk(0)
            .expect("chunk");
        transfer.complete().expect("complete");

        let base = config().base_url;
        let subject = code_subject(&transfer, Lang::De);
        assert_eq!(subject, "Unterlagen Schaden-123456");
        let body = code_text(&transfer, "12345678", &base, Lang::De);
        assert!(body.contains("Zugangscode: 12345678"), "{body}");
        assert!(body.contains("15 Minuten"), "{body}");
        assert!(body.contains("einmal"), "{body}");
        assert!(body.contains("Schadennummer: Schaden-123456"), "{body}");
        assert!(
            body.contains("https://files.example.org/sendwerk/code"),
            "{body}"
        );
        // Neither the file name, the description, nor a direct transfer link.
        for forbidden in ["Vertrag", "intern", "Testperson", "vertraulich", "/t/"] {
            assert!(!subject.contains(forbidden), "subject leaked {forbidden}");
            assert!(!body.contains(forbidden), "body leaked {forbidden}");
        }

        let subject = code_subject(&transfer, Lang::En);
        assert_eq!(subject, "Documents Schaden-123456");
        let body = code_text(&transfer, "12345678", &base, Lang::En);
        assert!(body.contains("Access code: 12345678"), "{body}");
        assert!(!body.contains("Zugangscode"), "{body}");
        assert!(!body.contains("Erika"), "{body}");
    }
}
