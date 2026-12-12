//! A request for files: one person asks another for something specific, with
//! rules about what is wanted, and a deadline.

use serde::{Deserialize, Serialize};
use time::{Duration, OffsetDateTime};

/// How long a request may stay open. Long enough for a grant call, short enough
/// that nobody leaves a public upload page lying around for a year.
pub const MAX_REQUEST_DAYS: u16 = 90;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RequestError {
    #[error("a request needs a title")]
    NoTitle,
    #[error("the deadline must be between 1 and {MAX_REQUEST_DAYS} days")]
    BadDeadline,
    #[error("the maximum size is smaller than the minimum")]
    SizeRange,
}

/// What the requester wants. Zero means "no limit" everywhere, so the empty
/// struct is the permissive default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestRules {
    pub max_files: u16,
    pub min_bytes: u64,
    pub max_bytes: u64,
    /// Extensions without the dot, lowercase. Empty means any kind.
    pub allowed: Vec<String>,
    /// Extensions that are refused even when `allowed` is empty.
    pub blocked: Vec<String>,
    /// Whether the requester may look at a file in the browser before
    /// downloading it.
    pub preview: bool,
    /// Days before the deadline on which the recipient gets a reminder. 0 is off.
    pub remind_days_before: u16,
    /// Mail to the requester when files arrive. On by default, because a request
    /// nobody notices is a request nobody answers.
    pub notify_on_upload: bool,
    /// Ceiling over everything this request may take, all files together. Zero
    /// means the instance default, which is never unlimited: a link is a door.
    #[serde(default)]
    pub total_bytes: u64,
    /// How often what arrived may be downloaded. Zero is unlimited.
    #[serde(default)]
    pub max_downloads: u32,
    /// Argon2 hash, empty when the link alone is enough. With a password the
    /// link is not enough: a forwarded mail does not hand out the files.
    #[serde(default)]
    pub password_hash: String,
}

impl Default for RequestRules {
    fn default() -> Self {
        Self {
            max_files: 0,
            min_bytes: 0,
            max_bytes: 0,
            allowed: Vec::new(),
            blocked: Vec::new(),
            preview: true,
            remind_days_before: 0,
            notify_on_upload: true,
            total_bytes: 0,
            max_downloads: 0,
            password_hash: String::new(),
        }
    }
}

/// The extension of a name, lowercase, without the dot. Empty for "README" and
/// for names that end in a dot.
#[must_use]
pub fn extension(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    match base.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => ext.to_ascii_lowercase(),
        _ => String::new(),
    }
}

fn normalise(list: &[String]) -> Vec<String> {
    list.iter()
        .map(|item| item.trim().trim_start_matches('.').to_ascii_lowercase())
        .filter(|item| !item.is_empty())
        .collect()
}

impl RequestRules {
    /// Brings a form's input into shape: lowercase extensions without dots,
    /// duplicate removal, sizes as bytes.
    #[must_use]
    pub fn normalised(mut self) -> Self {
        self.allowed = normalise(&self.allowed);
        self.blocked = normalise(&self.blocked);
        self.allowed.dedup();
        self.blocked.dedup();
        self
    }

    pub fn validate(&self) -> Result<(), RequestError> {
        if self.max_bytes != 0 && self.min_bytes > self.max_bytes {
            return Err(RequestError::SizeRange);
        }
        Ok(())
    }

    /// Whether a file with this name and size may be uploaded.
    pub fn accepts(&self, name: &str, size: u64) -> Result<(), String> {
        let ext = extension(name);
        if !self.allowed.is_empty() && !self.allowed.contains(&ext) {
            return Err(format!(
                "only these kinds are wanted: {}",
                self.allowed.join(", ")
            ));
        }
        if self.blocked.contains(&ext) {
            return Err(format!("files of this kind are not accepted: .{ext}"));
        }
        if self.min_bytes > 0 && size < self.min_bytes {
            return Err(format!("at least {} bytes expected", self.min_bytes));
        }
        if self.max_bytes > 0 && size > self.max_bytes {
            return Err(format!("at most {} bytes accepted", self.max_bytes));
        }
        Ok(())
    }

    /// A sentence for a human, the same on the page and in the mail.
    #[must_use]
    pub fn describe(&self, lang: &str) -> Vec<String> {
        let mut lines = Vec::new();
        if lang == "en" {
            if self.max_files > 0 {
                lines.push(format!("at most {} files", self.max_files));
            }
            if self.max_bytes > 0 {
                lines.push(format!("at most {} per file", bytes(self.max_bytes)));
            }
            if self.min_bytes > 0 {
                lines.push(format!("at least {} per file", bytes(self.min_bytes)));
            }
            if self.total_bytes > 0 {
                lines.push(format!("{} in total", bytes(self.total_bytes)));
            }
            if !self.allowed.is_empty() {
                lines.push(format!("only: {}", self.allowed.join(", ")));
            }
            if !self.blocked.is_empty() {
                lines.push(format!("not: {}", self.blocked.join(", ")));
            }
        } else {
            if self.max_files > 0 {
                lines.push(format!("höchstens {} Dateien", self.max_files));
            }
            if self.max_bytes > 0 {
                lines.push(format!("höchstens {} pro Datei", bytes(self.max_bytes)));
            }
            if self.min_bytes > 0 {
                lines.push(format!("mindestens {} pro Datei", bytes(self.min_bytes)));
            }
            if self.total_bytes > 0 {
                lines.push(format!("{} insgesamt", bytes(self.total_bytes)));
            }
            if !self.allowed.is_empty() {
                lines.push(format!("nur: {}", self.allowed.join(", ")));
            }
            if !self.blocked.is_empty() {
                lines.push(format!("nicht: {}", self.blocked.join(", ")));
            }
        }
        lines
    }
}

fn default_lang() -> String {
    "de".to_string()
}

#[must_use]
pub fn bytes(value: u64) -> String {
    const UNITS: [(&str, u64); 3] = [("GB", 1 << 30), ("MB", 1 << 20), ("KB", 1 << 10)];
    for (unit, factor) in UNITS {
        if value >= factor && value.is_multiple_of(factor) {
            return format!("{} {unit}", value / factor);
        }
    }
    format!("{value} B")
}

/// One request for files.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileRequest {
    pub id: String,
    /// Secret in the public link. Unguessable, so it is the only key the
    /// recipient needs.
    pub token: String,
    pub owner: String,
    pub owner_email: String,
    pub title: String,
    pub message: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub closed: bool,
    pub rules: RequestRules,
    pub invited: Vec<String>,
    /// The language of the mails and the page, chosen when the request is made.
    #[serde(default = "default_lang")]
    pub lang: String,
    /// Set once the reminder before the deadline went out, so the sweep sends it
    /// once and not every five minutes.
    #[serde(default)]
    pub reminded: bool,
    /// Set when the owner was told about the last upload, for the same reason.
    #[serde(default)]
    pub last_notice: Option<i64>,
    /// The transfers that arrived through this request, newest last.
    #[serde(default)]
    pub submissions: Vec<String>,
}

impl FileRequest {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: String,
        token: String,
        owner: String,
        owner_email: String,
        title: String,
        message: String,
        days: u16,
        rules: RequestRules,
    ) -> Result<Self, RequestError> {
        // Eight arguments is a lot, but they are all part of one record and a
        // builder for this would be more code than it saves.
        let title = title.trim().to_string();
        if title.is_empty() {
            return Err(RequestError::NoTitle);
        }
        if days == 0 || days > MAX_REQUEST_DAYS {
            return Err(RequestError::BadDeadline);
        }
        let now = OffsetDateTime::now_utc();
        Ok(Self {
            id,
            token,
            owner,
            owner_email,
            title: title.chars().take(120).collect(),
            message: message.trim().chars().take(2000).collect(),
            created_at: now.unix_timestamp(),
            expires_at: (now + Duration::days(i64::from(days))).unix_timestamp(),
            closed: false,
            rules: rules.normalised(),
            invited: Vec::new(),
            lang: "de".to_string(),
            reminded: false,
            last_notice: None,
            submissions: Vec::new(),
        })
    }

    #[must_use]
    pub fn open_at(&self, now: i64) -> bool {
        !self.closed && now < self.expires_at
    }

    #[must_use]
    pub fn days_left(&self, now: i64) -> i64 {
        ((self.expires_at - now) as f64 / 86_400.0).ceil() as i64
    }

    /// The link the recipient gets.
    #[must_use]
    pub fn link(&self, base: &str) -> String {
        let base = base.trim_end_matches('/');
        if base.is_empty() {
            format!("/r/{}", self.token)
        } else {
            format!("{base}/r/{}", self.token)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_extension_is_lowercase_and_without_the_dot() {
        assert_eq!(extension("Vertrag.PDF"), "pdf");
        assert_eq!(extension("a/b/c.tar.gz"), "gz");
        assert_eq!(extension("README"), "");
        assert_eq!(extension("seltsam."), "");
        assert_eq!(extension(".hidden"), "");
    }

    #[test]
    fn the_rules_refuse_what_they_should() {
        let rules = RequestRules {
            allowed: vec!["PDF".into(), ".docx".into()],
            blocked: vec!["docx".into()],
            min_bytes: 1024,
            max_bytes: 10 * 1024 * 1024,
            max_files: 3,
            ..RequestRules::default()
        }
        .normalised();

        assert_eq!(
            rules.allowed,
            vec!["pdf", "docx"],
            "normalised on the way in"
        );
        assert!(rules.accepts("vertrag.pdf", 2048).is_ok());
        assert!(rules.accepts("vertrag.docx", 2048).is_err(), "blocked wins");
        assert!(rules.accepts("bild.jpg", 2048).is_err(), "not in the list");
        assert!(rules.accepts("vertrag.pdf", 10).is_err(), "too small");
        assert!(
            rules.accepts("vertrag.pdf", 20 * 1024 * 1024).is_err(),
            "too large"
        );
    }

    #[test]
    fn an_empty_rule_set_takes_anything() {
        let rules = RequestRules::default();
        assert!(rules.accepts("irgendwas.bin", 0).is_ok());
        assert!(rules.accepts("ohne.endung", 1 << 40).is_ok());
        assert!(rules.describe("de").is_empty());
    }

    #[test]
    fn the_description_reads_like_a_sentence() {
        let rules = RequestRules {
            allowed: vec!["pdf".into()],
            max_bytes: 5 * 1024 * 1024,
            max_files: 2,
            ..RequestRules::default()
        };
        let de = rules.describe("de");
        assert!(de.iter().any(|line| line.contains("höchstens 2 Dateien")));
        assert!(de.iter().any(|line| line.contains("5 MB")));
        assert!(de.iter().any(|line| line.contains("nur: pdf")));
        let en = rules.describe("en");
        assert!(en.iter().any(|line| line.contains("at most 2 files")));
    }

    #[test]
    fn a_request_needs_a_title_and_a_sane_deadline() {
        let make = |title: &str, days: u16| {
            FileRequest::new(
                "id".into(),
                "token".into(),
                "owner".into(),
                "owner@example.org".into(),
                title.into(),
                "text".into(),
                days,
                RequestRules::default(),
            )
        };
        assert_eq!(make("  ", 7).unwrap_err(), RequestError::NoTitle);
        assert_eq!(make("Titel", 0).unwrap_err(), RequestError::BadDeadline);
        assert_eq!(make("Titel", 91).unwrap_err(), RequestError::BadDeadline);
        let request = make("Titel", 7).expect("request");
        assert!(request.open_at(request.created_at + 3600));
        assert!(!request.open_at(request.expires_at + 1));
        assert_eq!(request.days_left(request.created_at), 7);
    }

    #[test]
    fn the_link_survives_a_base_url_with_or_without_slash() {
        let request = FileRequest::new(
            "id".into(),
            "tok".into(),
            "owner".into(),
            "o@example.org".into(),
            "Titel".into(),
            String::new(),
            3,
            RequestRules::default(),
        )
        .expect("request");
        assert_eq!(
            request.link("https://files.example.org"),
            "https://files.example.org/r/tok"
        );
        assert_eq!(
            request.link("https://files.example.org/"),
            "https://files.example.org/r/tok"
        );
        assert_eq!(request.link(""), "/r/tok");
    }

    #[test]
    fn a_size_range_the_wrong_way_round_is_refused() {
        let rules = RequestRules {
            min_bytes: 10,
            max_bytes: 5,
            ..RequestRules::default()
        };
        assert_eq!(rules.validate(), Err(RequestError::SizeRange));
    }
}
