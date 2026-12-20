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
        // A relay on this machine is spoken to in the clear: tests and a local
        // sendmail sidecar do not carry a trusted certificate. Any other host
        // goes through STARTTLS or gets no credentials at all.
        let local = matches!(self.host.as_str(), "localhost" | "127.0.0.1" | "::1");
        if local {
            return AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&self.host)
                .port(self.port)
                .credentials(credentials)
                .build();
        }
        match AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&self.host) {
            Ok(builder) => builder.port(self.port).credentials(credentials).build(),
            // No TLS possible for this host name. Credentials are sent in the
            // clear only to a relay on this machine; for any other host the
            // login is left out, so a typo in the host name cannot hand the
            // password to the network. The server will refuse the mail, which
            // is what the log line says.
            Err(error) => {
                tracing::error!(
                    %error,
                    host = %self.host,
                    "SMTP over TLS is not possible for this host"
                );
                AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&self.host)
                    .port(self.port)
                    .build()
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

    let transport = config.transport();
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
        let (subject, text, html) = match lang {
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
                html_body("Dateien für Sie", &link, transfer, &files, "Herunterladen"),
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
                html_body("Files for you", &link, transfer, &files, "Download"),
            ),
        };
        let from_address = config
            .from
            .parse()
            .map_err(|e: lettre::address::AddressError| e.to_string())?;
        let message = Message::builder()
            .from(Mailbox::new(Some(config.from_name.clone()), from_address))
            .to(recipient
                .parse()
                .map_err(|e: lettre::address::AddressError| e.to_string())?)
            .subject(subject)
            .multipart(
                MultiPart::alternative()
                    .singlepart(
                        SinglePart::builder()
                            .header(ContentType::TEXT_PLAIN)
                            .body(text),
                    )
                    .singlepart(
                        SinglePart::builder()
                            .header(ContentType::TEXT_HTML)
                            .body(html),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> MailerConfig {
        MailerConfig {
            host: "127.0.0.1".into(),
            port: 587,
            username: "u".into(),
            password: "p".into(),
            from: "sendwerk@example.org".into(),
            from_name: "Sendwerk".into(),
            base_url: "https://files.example.org/sendwerk".into(),
        }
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
            .set_code_recipient(Some("sachbearbeitung@versicherung.example".into()))
            .expect("address");
        transfer.set_reference(Some("Schaden-123456".into()));
        transfer.set_description(Some("Patientin Erika Mustermann, Diagnose X".into()));
        let file = transfer
            .add_file("Befund-Erkaeltung.pdf", 4, 4)
            .expect("file");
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
        for forbidden in ["Befund", "Erkaeltung", "Erika", "Muster", "/t/"] {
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
