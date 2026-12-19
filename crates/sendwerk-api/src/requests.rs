//! Requests for files.
//!
//! One person asks another for specific files. The requester gets a link or an
//! invitation by mail, the recipient opens a page that says who is asking and
//! what is wanted, and uploads without an account. Every upload becomes a normal
//! transfer owned by the requester, so it shows up in `/my` like anything else.

use crate::mail;
use crate::{ApiError, AppState, prefix_of};
use axum::Form;
use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use sendwerk_core::{FileId, FileRequest, RequestRules, Transfer, TransferId, Validity};
use sendwerk_db::RequestRepository;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use time::OffsetDateTime;
use uuid::Uuid;

const STYLE: &str = r#"
:root{--green:#0e4a3a;--mint:#e9f6ef;--ink:#12233a;--muted:#5c6673;--line:#dde3e1}
*{box-sizing:border-box}
body{margin:0;font:16px/1.55 -apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,Helvetica,Arial,sans-serif;color:var(--ink);background:#f6f7f9}
header.top{background:var(--green);color:#fff;padding:14px 0}
.wrap{max-width:760px;margin:0 auto;padding:0 20px}
.brand{font-weight:600;letter-spacing:-.2px}
main{padding:28px 0 40px}
.card{background:#fff;border:1px solid var(--line);border-radius:14px;padding:24px;margin:0 0 18px}
h1{font-size:24px;letter-spacing:-.5px;margin:0 0 6px}
h2{font-size:17px;margin:22px 0 8px}
p{margin:0 0 12px}
small,.muted{color:var(--muted)}
label{display:block;font-size:14px;margin:14px 0 4px;font-weight:600}
input[type=text],input[type=number],input[type=email],textarea,select{width:100%;padding:9px 11px;border:1px solid var(--line);border-radius:8px;font:inherit;background:#fff}
textarea{min-height:90px;resize:vertical}
.row{display:flex;gap:14px;flex-wrap:wrap}
.row>div{flex:1 1 180px}
.btn{display:inline-block;background:var(--green);color:#fff;border:0;border-radius:8px;padding:11px 18px;font:inherit;font-weight:600;cursor:pointer;text-decoration:none}
.btn.ghost{background:#fff;color:var(--green);border:1px solid var(--green)}
.chip{display:inline-block;background:var(--mint);color:var(--green);border-radius:999px;padding:3px 10px;font-size:13px;margin:0 6px 6px 0}
.drop{border:2px dashed #b9c9c2;border-radius:12px;padding:26px;text-align:center;background:#fbfdfc}
.drop.hot{border-color:var(--green);background:var(--mint)}
table{width:100%;border-collapse:collapse;font-size:14px}
td,th{text-align:left;padding:7px 6px;border-bottom:1px solid var(--line);vertical-align:top}
.err{color:#a1251b}
.ok{color:var(--green)}
ul{margin:6px 0 12px 20px;padding:0}
li{margin:2px 0}
code{background:#f1f3f4;border-radius:5px;padding:1px 5px;word-break:break-all}
footer{padding:18px 0;color:var(--muted);font-size:13px}
body .hidden-picker{display:none}
body .regular{font-weight:400}
body .mt14{margin-top:14px}
body .remove-file{padding:2px 8px}
"#;

/// Wie viel ein Netzbereich an einer öffentlichen Anfrage hochladen darf.
///
/// Ein Link ist eine Tür. Ohne Deckel kann jeder, der ihn hat, den Datenträger
/// füllen, und auf `/r/` sitzt keine Anmeldung, die das bremsen würde. Gezählt
/// wird je Netzbereich, nicht je Adresse, weil eine Adresse mit wechselnden
/// IPv6-Endungen sonst nie an eine Grenze stößt.
const UPLOAD_WINDOW_SECONDS: i64 = 3600;
const UPLOAD_BEGINS: u32 = 20;
const UPLOAD_BYTES: u64 = 2 << 30;

#[derive(Debug, Default)]
pub struct UploadLimiter {
    seen: std::sync::Mutex<HashMap<String, (i64, u32, u64)>>,
}

impl UploadLimiter {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Meldet eine geplante Ladung an. `Err(seconds)` heißt warten.
    pub fn reserve(&self, block: &str, bytes: u64, now: i64) -> Result<(), i64> {
        self.reserve_with(block, bytes, now, UPLOAD_BEGINS, UPLOAD_BYTES)
    }

    /// Dasselbe mit Grenzen, die die Instanz vorgibt. Ein offener Demo-Pfad
    /// braucht andere Zahlen als eine Kanzlei, die ihre eigenen Leute bedient.
    pub fn reserve_with(
        &self,
        block: &str,
        bytes: u64,
        now: i64,
        begins_cap: u32,
        bytes_cap: u64,
    ) -> Result<(), i64> {
        let mut seen = match self.seen.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if seen.len() > 10_000 {
            seen.retain(|_, (start, _, _)| now - *start < UPLOAD_WINDOW_SECONDS);
        }
        let entry = seen.entry(block.to_string()).or_insert((now, 0, 0));
        if now - entry.0 >= UPLOAD_WINDOW_SECONDS {
            *entry = (now, 0, 0);
        }
        let retry = (entry.0 + UPLOAD_WINDOW_SECONDS - now).max(1);
        if entry.1 + 1 > begins_cap {
            return Err(retry);
        }
        if entry.2.saturating_add(bytes) > bytes_cap {
            return Err(retry);
        }
        entry.1 += 1;
        entry.2 += bytes;
        Ok(())
    }
}

/// Cookie, das ein entsperrtes Passwort traegt. Der Wert ist aus Token und
/// Hash abgeleitet, also fuer diese eine Anfrage gueltig.
const REQ_COOKIE: &str = "sendwerk_req";

fn unlock_value(token: &str, hash: &str) -> String {
    sendwerk_core::sha256_hex(format!("{token}:{hash}").as_bytes())
}

fn is_unlocked(headers: &HeaderMap, request: &FileRequest) -> bool {
    if request.rules.password_hash.is_empty() {
        return true;
    }
    let Some(cookies) = headers
        .get(header::COOKIE)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    let wanted = unlock_value(&request.token, &request.rules.password_hash);
    cookies.split(';').any(|cookie| {
        cookie
            .trim()
            .strip_prefix(REQ_COOKIE)
            .and_then(|rest| rest.strip_prefix('='))
            .is_some_and(|value| value == wanted)
    })
}

#[derive(Debug, Deserialize)]
pub struct UnlockForm {
    password: String,
}

/// POST /r/{token}/unlock: das Passwort vor der Seite.
pub async fn unlock(
    State(state): State<AppState>,
    crate::auth::Peer(peer): crate::auth::Peer,
    Path(token): Path<String>,
    headers: HeaderMap,
    Form(form): Form<UnlockForm>,
) -> Response {
    let prefix = prefix_of(&headers);
    let lang = lang_of(&headers, None);
    let t = Texts::new(lang);
    // The password of a request link is guessable like any other, so the tries
    // are counted per network and link.
    let key = format!("{}|r|{token}", state.block_of(&headers, peer));
    if let Err(wait) = state.unlock_limit.check_with(
        &key,
        OffsetDateTime::now_utc().unix_timestamp(),
        crate::auth::LOGIN_LIMIT,
        crate::auth::LOGIN_WINDOW_SECONDS,
    ) {
        let mut response = (
            StatusCode::TOO_MANY_REQUESTS,
            page(
                t.password_title,
                lang,
                &format!(
                    "<div class=\"card\"><p class=\"err\">{}</p></div>",
                    esc(&crate::ui::copy_for(lang)
                        .err_too_many
                        .replace("{n}", &((wait + 59) / 60).to_string()))
                ),
                "",
            ),
        )
            .into_response();
        if let Ok(value) = wait.to_string().parse() {
            response.headers_mut().insert(header::RETRY_AFTER, value);
        }
        return response;
    }
    let Ok(Some(request)) = state.db.request_by_token(&token) else {
        return not_found(lang, &t);
    };
    if !request.open_at(OffsetDateTime::now_utc().unix_timestamp()) {
        return not_found(lang, &t);
    }
    if !crate::auth::verify_async(&form.password, &request.rules.password_hash).await {
        let body = format!(
            r#"<div class="card"><h1>{title}</h1><p class="err">{wrong}</p>
<form method="post" action="{prefix}/r/{token}/unlock">
  <label>{label}</label><input type="password" name="password" autofocus>
  <p><button class="btn" type="submit">{open}</button></p>
</form></div>"#,
            title = esc(&request.title),
            wrong = t.wrong_password,
            prefix = esc(&prefix),
            token = esc(&token),
            label = t.password_label,
            open = t.unlock,
        );
        return (
            StatusCode::UNAUTHORIZED,
            page(t.password_title, lang, &body, ""),
        )
            .into_response();
    }
    let value = unlock_value(&request.token, &request.rules.password_hash);
    let secure = crate::auth::is_https(&headers);
    let mut response = Redirect::to(&format!("{prefix}/r/{token}")).into_response();
    let cookie = format!(
        "{REQ_COOKIE}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}{}",
        30 * 24 * 3600,
        if secure { "; Secure" } else { "" }
    );
    if let Ok(header) = cookie.parse() {
        response.headers_mut().insert(header::SET_COOKIE, header);
    }
    response
}

fn esc(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn page(title: &str, lang: &str, body: &str, script: &str) -> Html<String> {
    Html(format!(
        r#"<!doctype html>
<html lang="{lang}">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="robots" content="noindex">
<title>{title} · Sendwerk</title>
<style nonce="{nonce}">{STYLE}</style>
</head>
<body>
<header class="top"><div class="wrap"><span class="brand">Sendwerk</span></div></header>
<main><div class="wrap">{body}</div></main>
<footer><div class="wrap">Sendwerk · AGPL-3.0</div></footer>
{script}
</body>
</html>"#,
        nonce = crate::page_nonce(),
        title = esc(title),
        lang = esc(lang),
        body = body,
        script = script,
    ))
}

fn lang_of(headers: &HeaderMap, query: Option<&str>) -> &'static str {
    if let Some(lang) = query {
        return if lang.starts_with("en") { "en" } else { "de" };
    }
    if let Some(cookie) = headers.get(header::COOKIE).and_then(|v| v.to_str().ok())
        && let Some(pos) = cookie.find("sendwerk_lang=")
    {
        let rest = &cookie[pos + "sendwerk_lang=".len()..];
        let value = rest.split(';').next().unwrap_or("");
        return if value.starts_with("en") { "en" } else { "de" };
    }
    "de"
}

fn backend(state: &AppState) -> String {
    if state.base_url.is_empty() {
        String::new()
    } else {
        state.base_url.clone()
    }
}

// ------------------------------------------------------------------ formular

/// Fields of the create form. Everything comes in as text, because a browser
/// sends text and the counting happens here.
#[derive(Debug, Deserialize)]
pub struct NewRequestForm {
    title: String,
    message: Option<String>,
    days: Option<u16>,
    max_files: Option<u16>,
    min_kb: Option<u64>,
    max_mb: Option<u64>,
    total_mb: Option<u64>,
    max_downloads: Option<u32>,
    password: Option<String>,
    allowed: Option<String>,
    blocked: Option<String>,
    preview: Option<String>,
    remind_days: Option<u16>,
    notify: Option<String>,
    invited: Option<String>,
    lang: Option<String>,
}

fn split_list(value: &Option<String>) -> Vec<String> {
    value
        .as_deref()
        .unwrap_or("")
        .split([',', ';', ' ', '\n', '\r'])
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(ToString::to_string)
        .collect()
}

fn addresses(value: &Option<String>) -> Vec<String> {
    // Every address gets a mail in the operator's name, so the list is bounded.
    split_list(value)
        .into_iter()
        .filter(|item| item.contains('@') && item.len() > 5 && item.len() <= 254)
        .filter(|item| !item.contains(|c: char| c.is_whitespace() || c.is_control()))
        .take(sendwerk_core::transfer::MAX_RECIPIENTS)
        .collect()
}

/// GET /requests/new
pub async fn page_new(headers: HeaderMap, user: crate::auth::CurrentUser) -> Response {
    let lang = lang_of(&headers, None);
    let prefix = prefix_of(&headers);
    let Some(account) = user.0 else {
        return Redirect::to(&format!("{prefix}/login")).into_response();
    };
    let t = Texts::new(lang);
    let body = format!(
        r##"<div class="card">
<h1>{new_title}</h1>
<p class="muted">{new_intro}</p>
<form method="post" action="{prefix}/requests">
  <label>{f_title}</label>
  <input type="text" name="title" required maxlength="120" placeholder="{f_title_ph}">
  <label>{f_message}</label>
  <textarea name="message" maxlength="2000" placeholder="{f_message_ph}"></textarea>
  <div class="row">
    <div><label>{f_days}</label><input type="number" name="days" value="14" min="1" max="90"></div>
    <div><label>{f_max_files}</label><input type="number" name="max_files" value="0" min="0" max="500"></div>
    <div><label>{f_remind}</label><input type="number" name="remind_days" value="2" min="0" max="30"></div>
  </div>
  <div class="row">
    <div><label>{f_min}</label><input type="number" name="min_kb" value="0" min="0"></div>
    <div><label>{f_max}</label><input type="number" name="max_mb" value="0" min="0"></div>
    <div><label>{f_total}</label><input type="number" name="total_mb" value="0" min="0"></div>
  </div>
  <div class="row">
    <div><label>{f_allowed}</label><input type="text" name="allowed" placeholder="pdf, docx, jpg"></div>
    <div><label>{f_blocked}</label><input type="text" name="blocked" placeholder="exe, zip"></div>
  </div>
  <div class="row">
    <div><label>{f_downloads}</label><input type="number" name="max_downloads" value="0" min="0"></div>
    <div><label>{f_password}</label><input type="text" name="password" placeholder="{f_password_ph}"></div>
  </div>
  <label>{f_invited}</label>
  <textarea name="invited" placeholder="anna@uni-wien.ac.at, benz@example.org"></textarea>
  <p><label class="regular"><input type="checkbox" name="preview" value="1" checked> {f_preview}</label></p>
  <p><label class="regular"><input type="checkbox" name="notify" value="1" checked> {f_notify}</label></p>
  <input type="hidden" name="lang" value="{lang}">
  <button class="btn" type="submit">{f_submit}</button>
</form>
<p class="muted mt14">{new_signed}</p>
</div>"##,
        prefix = esc(&prefix),
        lang = lang,
        new_title = t.new_title,
        new_intro = t.new_intro,
        f_title = t.f_title,
        f_title_ph = t.f_title_ph,
        f_message = t.f_message,
        f_message_ph = t.f_message_ph,
        f_days = t.f_days,
        f_max_files = t.f_max_files,
        f_remind = t.f_remind,
        f_min = t.f_min,
        f_max = t.f_max,
        f_total = t.f_total,
        f_downloads = t.f_downloads,
        f_password = t.f_password,
        f_password_ph = t.f_password_ph,
        f_allowed = t.f_allowed,
        f_blocked = t.f_blocked,
        f_invited = t.f_invited,
        f_preview = t.f_preview,
        f_notify = t.f_notify,
        f_submit = t.f_submit,
        new_signed = t.new_signed.replace("{email}", &esc(&account.email)),
    );
    page(t.new_title, lang, &body, "").into_response()
}

/// POST /requests
pub async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    user: crate::auth::CurrentUser,
    Form(form): Form<NewRequestForm>,
) -> Response {
    let lang = form.lang.as_deref().map_or_else(
        || lang_of(&headers, None),
        |v| if v == "en" { "en" } else { "de" },
    );
    let prefix = prefix_of(&headers);
    let Some(account) = user.0 else {
        return Redirect::to(&format!("{prefix}/login")).into_response();
    };
    let t = Texts::new(lang);

    let rules = RequestRules {
        max_files: form.max_files.unwrap_or(0),
        min_bytes: form.min_kb.unwrap_or(0) * 1024,
        max_bytes: form.max_mb.unwrap_or(0) * 1024 * 1024,
        allowed: split_list(&form.allowed),
        blocked: split_list(&form.blocked),
        preview: form.preview.is_some(),
        remind_days_before: form.remind_days.unwrap_or(0),
        notify_on_upload: form.notify.is_some(),
        total_bytes: form.total_mb.unwrap_or(0) * 1024 * 1024,
        max_downloads: form.max_downloads.unwrap_or(0),
        password_hash: match form.password.as_deref().map(str::trim) {
            Some(password) if !password.is_empty() => match crate::auth::hash_async(password).await
            {
                Ok(hash) => hash,
                Err(_) => return error_page_at(lang, &t, t.err_storage, &prefix),
            },
            _ => String::new(),
        },
    }
    .normalised();
    if let Err(error) = rules.validate() {
        return error_page_at(lang, &t, &error.to_string(), &prefix);
    }

    let request = match FileRequest::new(
        Uuid::new_v4().to_string(),
        crate::random_code(),
        account.id.clone(),
        account.email.clone(),
        form.title.clone(),
        form.message.clone().unwrap_or_default(),
        form.days.unwrap_or(14),
        rules,
    ) {
        Ok(request) => request,
        Err(error) => return error_page_at(lang, &t, &error.to_string(), &prefix),
    };

    let mut request = request;
    request.invited = addresses(&form.invited);
    request.lang = lang.to_string();
    if let Err(error) = state.db.insert_request(&request) {
        tracing::warn!(%error, "could not store the request");
        return error_page_at(lang, &t, t.err_storage, &prefix);
    }

    // Einladungen gehen einzeln raus, eine Mail pro Adresse, mit demselben Link.
    if let Some(mailer) = state.mailer.clone() {
        let base = backend(&state);
        let link = request.link(&base);
        for to in &request.invited {
            let text = invite_text(&request, &link, &request.lang.clone());
            let to = to.clone();
            let mailer = mailer.clone();
            let subject = t.invite_subject.replace("{title}", &request.title);
            tokio::spawn(async move {
                if let Err(error) = mail::send_notice(&mailer, &to, &subject, &text).await {
                    tracing::warn!(%error, "invitation could not be sent");
                }
            });
        }
    }

    Redirect::to(&format!("{prefix}/requests/{}", request.id)).into_response()
}

fn error_page_at(lang: &str, t: &Texts, message: &str, prefix: &str) -> Response {
    let body = format!(
        r#"<div class="card"><h1>{}</h1><p class="err">{}</p><p><a class="btn ghost" href="{prefix}/requests/new">{}</a></p></div>"#,
        t.err_title,
        esc(message),
        t.back,
        prefix = esc(prefix)
    );
    page(t.err_title, lang, &body, "").into_response()
}

// ------------------------------------------------------------------- oeffentlich

#[derive(Debug, Deserialize)]
pub struct LinkQuery {
    lang: Option<String>,
}

/// GET /r/{token}: the page the recipient sees.
pub async fn page_public(
    State(state): State<AppState>,
    Path(token): Path<String>,
    Query(query): Query<LinkQuery>,
    headers: HeaderMap,
) -> Response {
    let lang = lang_of(&headers, query.lang.as_deref());
    let t = Texts::new(lang);
    let request = match state.db.request_by_token(&token) {
        Ok(Some(request)) => request,
        Ok(None) => return not_found(lang, &t),
        Err(error) => {
            tracing::warn!(%error, "request lookup failed");
            return not_found(lang, &t);
        }
    };
    let now = OffsetDateTime::now_utc().unix_timestamp();
    if !request.open_at(now) {
        let body = format!(
            r#"<div class="card"><h1>{title}</h1><p class="muted">{closed}</p></div>"#,
            title = esc(&request.title),
            closed = t.closed,
        );
        return page(&request.title, lang, &body, "").into_response();
    }

    if !is_unlocked(&headers, &request) {
        let prefix = prefix_of(&headers);
        let body = format!(
            r#"<div class="card"><h1>{title}</h1>
<p class="muted">{intro}</p>
<form method="post" action="{prefix}/r/{token}/unlock">
  <label>{label}</label><input type="password" name="password" autofocus>
  <p><button class="btn" type="submit">{open}</button></p>
</form></div>"#,
            title = esc(&request.title),
            intro = t.password_intro,
            prefix = esc(&prefix),
            token = esc(&request.token),
            label = t.password_label,
            open = t.unlock,
        );
        return (
            StatusCode::UNAUTHORIZED,
            page(t.password_title, lang, &body, ""),
        )
            .into_response();
    }

    let rules = request
        .rules
        .describe(lang)
        .into_iter()
        .map(|line| format!("<span class=\"chip\">{}</span>", esc(&line)))
        .collect::<String>();
    let days = request.days_left(now).max(0);
    let deadline = if lang == "en" {
        format!("open for {days} more days")
    } else {
        format!("noch {days} Tage offen")
    };
    let message = if request.message.is_empty() {
        String::new()
    } else {
        format!("<p>{}</p>", esc(&request.message).replace('\n', "<br>"))
    };
    let who = if lang == "en" {
        format!("{} is asking you for files.", esc(&request.owner_email))
    } else {
        format!("{} bittet Sie um Dateien.", esc(&request.owner_email))
    };

    let prefix = prefix_of(&headers);
    let body = format!(
        r##"<div class="card">
<h1>{title}</h1>
<p class="muted">{who}</p>
{message}
<p>{rules}</p>
<p class="muted">{deadline}</p>
</div>
<div class="card">
<h2>{upload_title}</h2>
<div class="drop" id="drop">
  <p><strong>{drop_title}</strong></p>
  <p class="muted">{drop_hint}</p>
  <input type="file" id="pick" multiple class="hidden-picker">
  <button class="btn ghost" id="choose" type="button">{choose}</button>
</div>
<ul id="list"></ul>
<p><button class="btn" id="send" disabled>{send}</button></p>
<p id="msg" class="muted"></p>
</div>
<script nonce="{nonce}">
const pre = {prefix_json};
const token = {token_json};
const maxFiles = {max_files};
const drop = document.getElementById('drop');
const pick = document.getElementById('pick');
const list = document.getElementById('list');
const send = document.getElementById('send');
const msg = document.getElementById('msg');
let chosen = [];
document.getElementById('choose').onclick = () => pick.click();
drop.addEventListener('dragover', e => {{ e.preventDefault(); drop.classList.add('hot'); }});
drop.addEventListener('dragleave', () => drop.classList.remove('hot'));
drop.addEventListener('drop', e => {{ e.preventDefault(); drop.classList.remove('hot'); add([...e.dataTransfer.files]); }});
pick.addEventListener('change', () => add([...pick.files]));
function add(files) {{
  for (const file of files) {{
    if (maxFiles && chosen.length >= maxFiles) {{ msg.textContent = {too_many_json}; break; }}
    chosen.push(file);
  }}
  render();
}}
function render() {{
  list.innerHTML = chosen.map((f, i) => `<li>${{escape(f.name)}} <span class="muted">${{size(f.size)}}</span> <button class="btn ghost remove-file" type="button" data-remove="${{i}}">×</button></li>`).join('');
  send.disabled = chosen.length === 0;
}}
list.addEventListener('click', event => {{
  const button = event.target.closest('button[data-remove]');
  if (!button) return;
  chosen.splice(Number(button.dataset.remove), 1);
  render();
}});
function escape(s) {{ return s.replace(/[&<>"]/g, c => ({{'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;'}})[c]); }}
function size(b) {{ return b > 1048576 ? (b/1048576).toFixed(1)+' MB' : Math.max(1, Math.round(b/1024))+' KB'; }}
send.onclick = async () => {{
  send.disabled = true;
  msg.className = 'muted';
  msg.textContent = {sending_json};
  try {{
    const begin = await fetch(`${{pre}}/r/${{token}}/begin`, {{
      method: 'POST', headers: {{'Content-Type': 'application/json'}},
      body: JSON.stringify({{files: chosen.map(f => ({{name: f.name, size: f.size}}))}})
    }});
    const plan = await begin.json();
    if (!begin.ok) throw new Error(plan.message || plan.error || 'begin failed');
    for (let i = 0; i < chosen.length; i++) {{
      const slot = plan.files[i];
      const file = chosen[i];
      let part = 0;
      for (let start = 0; start < file.size || (file.size === 0 && part === 0); start += slot.chunk_size) {{
        const blob = file.slice(start, start + slot.chunk_size);
        const put = await fetch(`${{pre}}/r/${{token}}/${{slot.file_id}}/${{part}}`, {{method: 'PUT', body: blob}});
        if (!put.ok) {{
          const detail = await put.text();
          throw new Error(detail || `chunk ${{part}} failed`);
        }}
        part++;
        msg.textContent = `${{escape(file.name)}}: ${{Math.min(part * slot.chunk_size, file.size)}} / ${{file.size}}`;
      }}
    }}
    const done = await fetch(`${{pre}}/r/${{token}}/done`, {{
      method: 'POST', headers: {{'Content-Type': 'application/json'}},
      body: JSON.stringify({{transfer: plan.transfer}})
    }});
    if (!done.ok) {{ const detail = await done.json(); throw new Error(detail.message || 'done failed'); }}
    msg.className = 'ok';
    msg.textContent = {sent_json};
    chosen = []; render();
  }} catch (error) {{
    msg.className = 'err';
    msg.textContent = String(error.message || error);
    send.disabled = false;
  }}
}};
</script>"##,
        nonce = crate::page_nonce(),
        title = esc(&request.title),
        who = who,
        message = message,
        rules = rules,
        deadline = deadline,
        upload_title = t.upload_title,
        drop_title = t.drop_title,
        drop_hint = t.drop_hint,
        choose = t.choose,
        send = t.send,
        prefix_json = serde_json::to_string(&prefix).unwrap_or_else(|_| "\"\"".into()),
        token_json = serde_json::to_string(&request.token).unwrap_or_else(|_| "\"\"".into()),
        max_files = request.rules.max_files,
        too_many_json = serde_json::to_string(&t.too_many).unwrap_or_else(|_| "\"\"".into()),
        sending_json = serde_json::to_string(&t.sending).unwrap_or_else(|_| "\"\"".into()),
        sent_json = serde_json::to_string(&t.sent).unwrap_or_else(|_| "\"\"".into()),
    );
    page(&request.title, lang, &body, "").into_response()
}

fn not_found(lang: &str, t: &Texts) -> Response {
    let body = format!(
        r#"<div class="card"><h1>{}</h1><p class="muted">{}</p></div>"#,
        t.not_found, t.not_found_hint
    );
    (StatusCode::NOT_FOUND, page(t.not_found, lang, &body, "")).into_response()
}

#[derive(Debug, Deserialize)]
pub struct BeginFile {
    name: String,
    size: u64,
}

#[derive(Debug, Deserialize)]
pub struct BeginBody {
    files: Vec<BeginFile>,
}

#[derive(Debug, Serialize)]
pub struct PlannedFile {
    file_id: FileId,
    chunk_size: u64,
    chunks: u64,
}

#[derive(Debug, Serialize)]
pub struct BeginResponse {
    transfer: TransferId,
    files: Vec<PlannedFile>,
}

/// Most files one `begin` may announce.
const MAX_FILES_PER_BEGIN: usize = 1000;

/// POST /r/{token}/begin: legt den Transfer an und prueft die Regeln.
pub async fn begin(
    State(state): State<AppState>,
    crate::auth::Peer(peer): crate::auth::Peer,
    Path(token): Path<String>,
    headers: HeaderMap,
    Json(body): Json<BeginBody>,
) -> Result<Json<BeginResponse>, ApiError> {
    let request = state
        .db
        .request_by_token(&token)
        .map_err(ApiError::Db)?
        .ok_or(ApiError::TransferNotFound)?;
    let now = OffsetDateTime::now_utc().unix_timestamp();
    if !request.open_at(now) {
        return Err(ApiError::RequestClosed);
    }
    if !is_unlocked(&headers, &request) {
        return Err(ApiError::Unauthorized);
    }
    if body.files.is_empty() {
        return Err(ApiError::BadRequest("no files"));
    }

    // Ohne Obergrenze waere eine Liste mit Hunderttausenden Dateien ein Weg,
    // einen Worker zu blockieren und eine riesige Zeile abzulegen.
    if body.files.len() > MAX_FILES_PER_BEGIN {
        return Err(ApiError::TooManyFiles(MAX_FILES_PER_BEGIN));
    }

    // Wie viele Dateien sind schon da, und passen die neuen noch hinein?
    // Summen mit `saturating_add`: im Release-Build laeuft eine Addition sonst
    // still ueber, und zwei Dateien mit 2^63 Bytes wuerden als 0 gezaehlt.
    let mut existing = 0u16;
    for id in &request.submissions {
        if let Ok(Some(transfer)) = state.transfers.get(id.parse().unwrap_or_default()) {
            existing =
                existing.saturating_add(u16::try_from(transfer.files().len()).unwrap_or(u16::MAX));
        }
    }
    let incoming = u16::try_from(body.files.len()).unwrap_or(u16::MAX);
    if request.rules.max_files > 0 && existing.saturating_add(incoming) > request.rules.max_files {
        return Err(ApiError::RequestFull);
    }
    // Namen aus einer Anfrage sind genauso Behauptungen wie die aus dem Browser.
    let mut names = Vec::with_capacity(body.files.len());
    for file in &body.files {
        let name = crate::sanitise_file_name(&file.name)?;
        if let Err(reason) = request.rules.accepts(&name, file.size) {
            return Err(ApiError::RuleRefused(reason));
        }
        names.push(name);
    }

    let declared: u64 = body
        .files
        .iter()
        .fold(0u64, |sum, file| sum.saturating_add(file.size));

    // Gesamtkontingent: was schon da ist, plus das, was jetzt kommt.
    let cap = if request.rules.total_bytes > 0 {
        request.rules.total_bytes
    } else {
        state.request_cap
    };
    if cap > 0 {
        let mut already = 0u64;
        for id in &request.submissions {
            if let Ok(Some(transfer)) = state.transfers.get(id.parse().unwrap_or_default()) {
                already = already.saturating_add(
                    transfer
                        .files()
                        .iter()
                        .fold(0u64, |sum, file| sum.saturating_add(file.size())),
                );
            }
        }
        if already.saturating_add(declared) > cap {
            return Err(ApiError::RequestTooBig);
        }
    }

    // Drossel je Netzbereich, damit ein geteilter Link nicht die Platte fuellt.
    {
        let block = state.block_of(&headers, peer);
        if let Err(retry) = state.upload_limit.reserve(&block, declared, now) {
            tracing::warn!(%block, "upload refused by the rate limit");
            return Err(ApiError::TooManyRequests { retry });
        }
    }

    let left = request.days_left(now);
    let validity = Validity::new(u8::try_from(left.clamp(1, 20)).unwrap_or(7)).unwrap_or_default();
    let mut transfer = Transfer::new(
        validity,
        sendwerk_core::DownloadPolicy::new(request.rules.max_downloads),
    );
    transfer.set_owner(request.owner.clone());
    transfer.set_lang("de");
    state.transfers.insert(&transfer)?;

    let mut planned = Vec::new();
    for (file, name) in body.files.iter().zip(&names) {
        let file_id = transfer.add_file(name, file.size, state.chunk_size)?;
        let grid = transfer.file(file_id).ok_or(ApiError::FileNotFound)?.grid();
        planned.push(PlannedFile {
            file_id,
            chunk_size: grid.chunk_size(),
            chunks: grid.chunk_count(),
        });
    }
    state.transfers.update(&transfer)?;

    // Die Zuordnung steht vor dem ersten Byte fest, damit ein Abbruch mitten im
    // Upload trotzdem beim Requester als offener Eingang sichtbar bleibt.
    let mut request = request;
    request.submissions.push(transfer.id().to_string());
    state.db.update_request(&request).map_err(ApiError::Db)?;

    Ok(Json(BeginResponse {
        transfer: transfer.id(),
        files: planned,
    }))
}

/// PUT /r/{token}/{file_id}/{index}
pub async fn put_chunk(
    State(state): State<AppState>,
    Path((token, file_id, index)): Path<(String, FileId, u64)>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<StatusCode, ApiError> {
    let request = state
        .db
        .request_by_token(&token)
        .map_err(ApiError::Db)?
        .ok_or(ApiError::TransferNotFound)?;
    if !request.open_at(OffsetDateTime::now_utc().unix_timestamp()) {
        return Err(ApiError::RequestClosed);
    }
    if !is_unlocked(&headers, &request) {
        return Err(ApiError::Unauthorized);
    }
    // Nur Transfers, die zu dieser Anfrage gehoeren, duerfen hier schreiben.
    let transfer_id = request
        .submissions
        .iter()
        .filter_map(|id| id.parse::<TransferId>().ok())
        .find(|id| {
            state
                .transfers
                .get(*id)
                .ok()
                .flatten()
                .is_some_and(|transfer| transfer.file(file_id).is_some())
        })
        .ok_or(ApiError::FileNotFound)?;

    let transfer = state
        .transfers
        .get(transfer_id)?
        .ok_or(ApiError::TransferNotFound)?;
    // Waehrend `done` scannt, ist der Transfer noch "Uploading". Ein Chunk, der
    // jetzt einen schon geprueften ersetzt, wuerde ungeprueft veroeffentlicht.
    if state.is_completing(transfer_id) {
        return Err(ApiError::Transfer(
            sendwerk_core::TransferError::NotUploading,
        ));
    }
    // Wie beim normalen Weg: Chunks nimmt nur ein Transfer an, der noch laedt.
    if !matches!(transfer.state(), sendwerk_core::TransferState::Uploading) {
        return Err(ApiError::Transfer(
            sendwerk_core::TransferError::NotUploading,
        ));
    }
    let expected = transfer
        .file(file_id)
        .ok_or(ApiError::FileNotFound)?
        .grid()
        .chunk_len(index)
        .map_err(|_| ApiError::Transfer(sendwerk_core::TransferError::ChunkNotInFile { index }))?;
    if body.len() as u64 != expected {
        return Err(ApiError::ChunkLength {
            actual: body.len() as u64,
            expected,
        });
    }
    state
        .store
        .put_chunk(transfer_id, file_id, index, &body)
        .await?;
    state
        .transfers
        .modify(transfer_id, &mut |t| t.receive_chunk(file_id, index))?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
pub struct DoneBody {
    transfer: String,
}

#[derive(Debug, Serialize)]
pub struct DoneResponse {
    ok: bool,
    files: usize,
}

/// POST /r/{token}/done
pub async fn done(
    State(state): State<AppState>,
    Path(token): Path<String>,
    headers: HeaderMap,
    Json(body): Json<DoneBody>,
) -> Result<Json<DoneResponse>, ApiError> {
    let mut request = state
        .db
        .request_by_token(&token)
        .map_err(ApiError::Db)?
        .ok_or(ApiError::TransferNotFound)?;
    if !is_unlocked(&headers, &request) {
        return Err(ApiError::Unauthorized);
    }
    if !request.submissions.contains(&body.transfer) {
        return Err(ApiError::TransferNotFound);
    }
    let transfer_id: TransferId = body.transfer.parse().unwrap_or_default();
    let transfer = state
        .transfers
        .get(transfer_id)?
        .ok_or(ApiError::TransferNotFound)?;
    let pending = transfer
        .files()
        .iter()
        .filter(|f| !f.missing().is_empty())
        .count();
    if pending > 0 {
        return Err(ApiError::Incomplete {
            pending: transfer
                .files()
                .iter()
                .filter(|f| !f.missing().is_empty())
                .map(sendwerk_core::FileEntry::id)
                .collect(),
        });
    }
    // What arrives through a request link is scanned like any other upload. The
    // sender is a stranger by definition, so this path needs it more than most.
    let Some(_completing) = state.begin_completing(transfer_id) else {
        return Err(ApiError::Transfer(
            sendwerk_core::TransferError::NotUploading,
        ));
    };
    if let Some(scanner) = state.scanner.clone() {
        let mut checked = transfer.clone();
        checked.complete()?;
        let refuse = match crate::scan::scan_transfer(&scanner, &state.store, &checked).await {
            Ok(crate::scan::Verdict::Clean) => None,
            Ok(crate::scan::Verdict::Infected(what)) => {
                tracing::warn!(%what, "upload through a request refused by the scanner");
                Some(ApiError::Infected(what))
            }
            Err(error) => {
                tracing::warn!(%error, "the scanner failed, refusing the upload");
                Some(ApiError::ScanUnavailable(error.to_string()))
            }
        };
        if let Some(error) = refuse {
            state.transfers.modify(transfer_id, &mut |t| {
                t.close();
                Ok(())
            })?;
            return Err(error);
        }
    }
    let transfer = state.transfers.modify(transfer_id, &mut |t| t.complete())?;
    let _ = state.db.record_event(
        "request.uploaded",
        &request.owner_email,
        transfer.id().as_ref(),
    );

    if request.rules.notify_on_upload
        && let Some(mailer) = state.mailer.clone()
    {
        let files = transfer
            .files()
            .iter()
            .map(|file| {
                format!(
                    "{} ({})",
                    file.name(),
                    sendwerk_core::request::bytes(file.size())
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        let base = backend(&state);
        let link = format!("{base}/requests/{}", request.id);
        let to = request.owner_email.clone();
        let title = request.title.clone();
        let lang = request.lang.clone();
        tokio::spawn(async move {
            let (subject, text) = if lang == "en" {
                (
                    "Files arrived for your request".to_string(),
                    format!(
                        "Hello\n\nfiles arrived for your request \"{title}\": {files}\n\n{link}\n"
                    ),
                )
            } else {
                (
                    "Dateien für Ihre Anfrage".to_string(),
                    format!(
                        "Guten Tag\n\nfür Ihre Anfrage \"{title}\" sind Dateien eingegangen: {files}\n\n{link}\n"
                    ),
                )
            };
            if let Err(error) = mail::send_notice(&mailer, &to, &subject, &text).await {
                tracing::warn!(%error, "upload notice failed");
            }
        });
        request.last_notice = Some(OffsetDateTime::now_utc().unix_timestamp());
        let _ = state.db.update_request(&request);
    }

    Ok(Json(DoneResponse {
        ok: true,
        files: transfer.files().len(),
    }))
}

// ------------------------------------------------------------------- besitzer

/// GET /requests/{id}
pub async fn page_mine(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    user: crate::auth::CurrentUser,
) -> Response {
    let lang = lang_of(&headers, None);
    let t = Texts::new(lang);
    let prefix = prefix_of(&headers);
    let Some(account) = user.0 else {
        return Redirect::to(&format!("{prefix}/login")).into_response();
    };
    let request = match state.db.get_request(&id) {
        Ok(Some(request)) if request.owner == account.id => request,
        Ok(_) => return not_found(lang, &t),
        Err(error) => {
            tracing::warn!(%error, "request lookup failed");
            return not_found(lang, &t);
        }
    };
    let now = OffsetDateTime::now_utc().unix_timestamp();
    let base = backend(&state);
    let link = request.link(&base);

    let mut rows = String::new();
    let mut files = 0;
    let mut total = 0u64;
    for (index, submission) in request.submissions.iter().enumerate() {
        let Ok(Some(transfer)) = state.transfers.get(submission.parse().unwrap_or_default()) else {
            continue;
        };
        for file in transfer.files() {
            files += 1;
            total += file.size();
            let preview = if request.rules.preview {
                format!(
                    r#" · <a href="{prefix}/r/{token}/file/{fid}/view">{view}</a>"#,
                    token = esc(&request.token),
                    fid = file.id(),
                    view = t.view
                )
            } else {
                String::new()
            };
            rows.push_str(&format!(
                r#"<tr><td>{n}.</td><td>{name}</td><td>{size}</td><td><a href="{prefix}/download/{tid}/{fid}">{download}</a>{preview}</td></tr>"#,
                n = index + 1,
                name = esc(file.name()),
                size = sendwerk_core::request::bytes(file.size()),
                tid = transfer.id(),
                fid = file.id(),
                download = t.download,
                preview = preview,
            ));
        }
    }
    if rows.is_empty() {
        rows = format!(
            r#"<tr><td colspan="4" class="muted">{}</td></tr>"#,
            t.nothing_yet
        );
    }

    let chips = request
        .rules
        .describe(lang)
        .into_iter()
        .map(|line| format!("<span class=\"chip\">{}</span>", esc(&line)))
        .collect::<String>();
    let invited = if request.invited.is_empty() {
        String::new()
    } else {
        format!(
            "<p class=\"muted\">{}: {}</p>",
            t.invited_to,
            esc(&request.invited.join(", "))
        )
    };
    let state_line = if request.open_at(now) {
        format!("{} {}", t.open_until, request.days_left(now).max(0))
    } else {
        t.closed.to_string()
    };

    let prefix = prefix_of(&headers);
    let body = format!(
        r##"<div class="card">
<h1>{title}</h1>
<p class="muted">{who_line}</p>
<p><code>{link}</code></p>
<p>{chips}</p>
{invited}
<p class="muted">{state_line} · {files} {files_word} · {total}</p>
<form method="post" action="{prefix}/requests/{id}/close"><button class="btn ghost" type="submit">{close}</button></form>
</div>
<div class="card">
<h2>{files_title}</h2>
<table><tbody>{rows}</tbody></table>
</div>
<p><a class="btn ghost" href="{prefix}/my">{to_my}</a></p>"##,
        title = esc(&request.title),
        who_line = t.who_line.replace("{email}", &esc(&request.owner_email)),
        link = esc(&link),
        chips = chips,
        invited = invited,
        state_line = esc(&state_line),
        files = files,
        files_word = if lang == "en" { "files" } else { "Dateien" },
        total = sendwerk_core::request::bytes(total),
        close = t.close,
        files_title = t.files_title,
        rows = rows,
        to_my = t.to_my,
        prefix = esc(&prefix),
        id = esc(&request.id),
    );
    page(&request.title, lang, &body, "").into_response()
}

/// POST /requests/{id}/close
pub async fn close(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    user: crate::auth::CurrentUser,
) -> Response {
    let prefix = prefix_of(&headers);
    let Some(account) = user.0 else {
        return Redirect::to(&format!("{prefix}/login")).into_response();
    };
    if let Ok(Some(mut request)) = state.db.get_request(&id)
        && request.owner == account.id
    {
        request.closed = true;
        let _ = state.db.update_request(&request);
    }
    Redirect::to(&format!("{prefix}/requests/{id}")).into_response()
}

/// GET /r/{token}/file/{file_id}/view: ansehen statt herunterladen.
pub async fn view_file(
    State(state): State<AppState>,
    Path((token, file_id)): Path<(String, FileId)>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let request = state
        .db
        .request_by_token(&token)
        .map_err(ApiError::Db)?
        .ok_or(ApiError::TransferNotFound)?;
    if !is_unlocked(&headers, &request) {
        return Err(ApiError::Unauthorized);
    }
    if !request.rules.preview {
        return Err(ApiError::FileNotFound);
    }
    let (transfer_id, name) = request
        .submissions
        .iter()
        .filter_map(|id| id.parse::<TransferId>().ok())
        .find_map(|id| {
            state.transfers.get(id).ok().flatten().and_then(|transfer| {
                // A file that is still arriving, was closed by the scanner or
                // has expired is not shown, like on the normal download page.
                if !matches!(transfer.state(), sendwerk_core::TransferState::Available)
                    || transfer.expires_at() <= OffsetDateTime::now_utc()
                {
                    return None;
                }
                transfer
                    .file(file_id)
                    .map(|file| (id, file.name().to_string()))
            })
        })
        .ok_or(ApiError::FileNotFound)?;

    let kind = match sendwerk_core::request::extension(&name).as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "pdf" => "application/pdf",
        "txt" | "md" | "csv" | "log" | "json" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    };

    let store = std::sync::Arc::clone(&state.store);
    let slots = std::sync::Arc::clone(&state.read_slots);
    let body = download_body(state.clone(), transfer_id, file_id, store, slots).await?;
    let inline = format!(
        "inline; filename=\"{}\"",
        name.replace(['"', '\r', '\n'], "")
    );
    let mut response = body.into_response();
    if let Ok(value) = kind.parse() {
        response.headers_mut().insert(header::CONTENT_TYPE, value);
    }
    if let Ok(value) = inline.parse() {
        response
            .headers_mut()
            .insert(header::CONTENT_DISPOSITION, value);
    }
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        axum::http::HeaderValue::from_static("nosniff"),
    );
    Ok(response)
}

/// Der Rumpf eines Downloads, ohne die Zaehlung des oeffentlichen Downloads.
async fn download_body(
    state: AppState,
    transfer_id: TransferId,
    file_id: FileId,
    store: std::sync::Arc<dyn sendwerk_storage::ChunkStore>,
    slots: std::sync::Arc<tokio::sync::Semaphore>,
) -> Result<axum::body::Body, ApiError> {
    let transfer = state
        .transfers
        .get(transfer_id)?
        .ok_or(ApiError::TransferNotFound)?;
    let chunks = transfer
        .file(file_id)
        .ok_or(ApiError::FileNotFound)?
        .grid()
        .chunk_count();
    let body = async_stream::stream! {
        for index in 0..chunks {
            let Ok(permit) = slots.clone().acquire_owned().await else { break };
            let chunk = store.get_chunk(transfer_id, file_id, index).await;
            drop(permit);
            match chunk {
                Ok(bytes) => yield Ok::<Vec<u8>, std::io::Error>(bytes),
                Err(error) => {
                    yield Err(std::io::Error::other(error.to_string()));
                    break;
                }
            }
        }
    };
    Ok(axum::body::Body::from_stream(body))
}

fn invite_text(request: &FileRequest, link: &str, lang: &str) -> String {
    if lang == "en" {
        format!(
            "Hello\n\n{} is asking you for files: \"{}\"\n\n{}\n\nUpload here: {link}\n\nOpen for {} days.\n",
            request.owner_email,
            request.title,
            request.message,
            request
                .days_left(OffsetDateTime::now_utc().unix_timestamp())
                .max(0),
        )
    } else {
        format!(
            "Guten Tag\n\n{} bittet Sie um Dateien: \"{}\"\n\n{}\n\nHochladen hier: {link}\n\nNoch {} Tage offen.\n",
            request.owner_email,
            request.title,
            request.message,
            request
                .days_left(OffsetDateTime::now_utc().unix_timestamp())
                .max(0),
        )
    }
}

// --------------------------------------------------------------------- texte

struct Texts {
    new_title: &'static str,
    new_intro: &'static str,
    new_signed: &'static str,
    f_title: &'static str,
    f_title_ph: &'static str,
    f_message: &'static str,
    f_message_ph: &'static str,
    f_days: &'static str,
    f_max_files: &'static str,
    f_remind: &'static str,
    f_min: &'static str,
    f_max: &'static str,
    f_total: &'static str,
    f_downloads: &'static str,
    f_password: &'static str,
    f_password_ph: &'static str,
    password_title: &'static str,
    password_intro: &'static str,
    password_label: &'static str,
    unlock: &'static str,
    wrong_password: &'static str,
    f_allowed: &'static str,
    f_blocked: &'static str,
    f_invited: &'static str,
    f_preview: &'static str,
    f_notify: &'static str,
    f_submit: &'static str,
    upload_title: &'static str,
    drop_title: &'static str,
    drop_hint: &'static str,
    choose: &'static str,
    send: &'static str,
    sending: &'static str,
    sent: &'static str,
    too_many: &'static str,
    closed: &'static str,
    not_found: &'static str,
    not_found_hint: &'static str,
    err_title: &'static str,
    err_storage: &'static str,
    back: &'static str,
    invite_subject: &'static str,
    who_line: &'static str,
    open_until: &'static str,
    files_title: &'static str,
    nothing_yet: &'static str,
    invited_to: &'static str,
    close: &'static str,
    view: &'static str,
    download: &'static str,
    to_my: &'static str,
    list_title: &'static str,
    list_intro: &'static str,
    f_new: &'static str,
    open: &'static str,
    closed_short: &'static str,
}

impl Texts {
    fn new(lang: &'static str) -> Self {
        if lang == "en" {
            Self {
                new_title: "Ask for files",
                new_intro: "You get a link you can send, or the addresses you enter get the link by mail. Whoever opens it sees what you want and uploads without an account.",
                new_signed: "Signed in as {email}.",
                f_title: "What do you need?",
                f_title_ph: "Signed contract, page 4",
                f_message: "Message to the recipient",
                f_message_ph: "Please send the signed version until Friday.",
                f_days: "Open for how many days",
                f_max_files: "At most how many files (0 = no limit)",
                f_remind: "Remind the recipient this many days before the deadline (0 = never)",
                f_min: "At least this many KB per file (0 = no limit)",
                f_max: "At most this many MB per file (0 = no limit)",
                f_total: "Whole request in MB at most (0 = the instance default)",
                f_downloads: "How often the files may be downloaded (0 = no limit)",
                f_password: "Password for the link (optional)",
                f_password_ph: "empty means the link is enough",
                password_title: "This request is protected",
                password_intro: "The link alone is not enough. Ask the person who sent it for the password.",
                password_label: "Password",
                unlock: "Open",
                wrong_password: "That password is not right.",
                f_allowed: "Only these extensions (comma separated, empty = any)",
                f_blocked: "Never these extensions",
                f_invited: "Invite by mail (comma separated, optional)",
                f_preview: "I want to look at files in the browser before downloading",
                f_notify: "Mail me when files arrive",
                f_submit: "Create the request",
                upload_title: "Upload",
                drop_title: "Drop files here",
                drop_hint: "or pick them. Nothing is sent until you press the button.",
                choose: "Choose files",
                send: "Send",
                sending: "Uploading…",
                sent: "Thank you, everything arrived.",
                too_many: "That is more files than this request accepts.",
                closed: "This request is closed. Nothing can be uploaded any more.",
                not_found: "Not found",
                not_found_hint: "This link does not exist, or the request was removed.",
                err_title: "That did not work",
                err_storage: "The request could not be stored.",
                back: "Back",
                invite_subject: "Files requested: {title}",
                who_line: "{email} asked for files.",
                open_until: "still open for",
                files_title: "Arrived",
                nothing_yet: "Nothing has arrived yet.",
                invited_to: "Invited",
                close: "Close the request",
                view: "look at it",
                download: "download",
                to_my: "My transfers",
                list_title: "File requests",
                list_intro: "What you asked for, and what arrived.",
                f_new: "New request",
                open: "open",
                closed_short: "closed",
            }
        } else {
            Self {
                new_title: "Dateien anfordern",
                new_intro: "Sie bekommen einen Link zum Weitergeben, oder die Adressen, die Sie eintragen, bekommen ihn per Mail. Wer ihn öffnet, sieht was gebraucht wird, und lädt ohne Konto hoch.",
                new_signed: "Angemeldet als {email}.",
                f_title: "Was brauchen Sie?",
                f_title_ph: "Unterschriebener Vertrag, Seite 4",
                f_message: "Nachricht an den Empfänger",
                f_message_ph: "Bitte bis Freitag die unterschriebene Fassung.",
                f_days: "Wie viele Tage offen",
                f_max_files: "Höchstens wie viele Dateien (0 = kein Limit)",
                f_remind: "So viele Tage vor Ablauf erinnern (0 = nie)",
                f_min: "Mindestens so viele KB pro Datei (0 = kein Limit)",
                f_max: "Höchstens so viele MB pro Datei (0 = kein Limit)",
                f_total: "Ganze Anfrage höchstens in MB (0 = Vorgabe der Instanz)",
                f_downloads: "Wie oft darf heruntergeladen werden (0 = kein Limit)",
                f_password: "Passwort für den Link (optional)",
                f_password_ph: "leer heißt, der Link genügt",
                password_title: "Diese Anfrage ist geschützt",
                password_intro: "Der Link allein genügt nicht. Fragen Sie die Person, die ihn geschickt hat, nach dem Passwort.",
                password_label: "Passwort",
                unlock: "Öffnen",
                wrong_password: "Das Passwort stimmt nicht.",
                f_allowed: "Nur diese Endungen (Komma, leer = alle)",
                f_blocked: "Nie diese Endungen",
                f_invited: "Per Mail einladen (Komma, optional)",
                f_preview: "Dateien im Browser ansehen, bevor ich sie herunterlade",
                f_notify: "Mich per Mail benachrichtigen, wenn Dateien ankommen",
                f_submit: "Anfrage anlegen",
                upload_title: "Hochladen",
                drop_title: "Dateien hierher ziehen",
                drop_hint: "oder auswählen. Gesendet wird erst mit dem Knopf.",
                choose: "Dateien wählen",
                send: "Senden",
                sending: "Wird hochgeladen…",
                sent: "Danke, alles ist angekommen.",
                too_many: "Das sind mehr Dateien, als diese Anfrage annimmt.",
                closed: "Diese Anfrage ist geschlossen. Es kann nichts mehr hochgeladen werden.",
                not_found: "Nicht gefunden",
                not_found_hint: "Diesen Link gibt es nicht, oder die Anfrage wurde entfernt.",
                err_title: "Das hat nicht geklappt",
                err_storage: "Die Anfrage konnte nicht gespeichert werden.",
                back: "Zurück",
                invite_subject: "Dateien angefragt: {title}",
                who_line: "{email} bittet um Dateien.",
                open_until: "noch offen",
                files_title: "Angekommen",
                nothing_yet: "Es ist noch nichts angekommen.",
                invited_to: "Eingeladen",
                close: "Anfrage schließen",
                view: "ansehen",
                download: "herunterladen",
                to_my: "Meine Transfers",
                list_title: "Dateianfragen",
                list_intro: "Was Sie angefragt haben, und was angekommen ist.",
                f_new: "Neue Anfrage",
                open: "offen",
                closed_short: "geschlossen",
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_network_block_can_only_start_so_many_uploads() {
        let limiter = UploadLimiter::new();
        for attempt in 1..=UPLOAD_BEGINS {
            assert!(
                limiter.reserve("203.0.113.0/24", 10, 1_000).is_ok(),
                "attempt {attempt} should pass"
            );
        }
        let retry = limiter
            .reserve("203.0.113.0/24", 10, 1_000)
            .expect_err("one too many");
        assert!(retry > 0 && retry <= UPLOAD_WINDOW_SECONDS, "retry {retry}");
        assert!(
            limiter.reserve("198.51.100.0/24", 10, 1_000).is_ok(),
            "another block is not affected"
        );
        // Nach dem Fenster geht es wieder.
        assert!(
            limiter
                .reserve("203.0.113.0/24", 10, 1_000 + UPLOAD_WINDOW_SECONDS)
                .is_ok()
        );
    }

    #[test]
    fn the_bytes_of_a_block_are_capped_too() {
        let limiter = UploadLimiter::new();
        let half = UPLOAD_BYTES / 2;
        assert!(limiter.reserve("203.0.113.0/24", half, 0).is_ok());
        assert!(limiter.reserve("203.0.113.0/24", half, 0).is_ok());
        assert!(
            limiter.reserve("203.0.113.0/24", 1, 0).is_err(),
            "the byte budget is spent"
        );
    }
}

/// Ein Blick von aussen: gibt es diese Anfrage und ist sie offen?
#[derive(Debug, Serialize)]
pub struct RequestSummary {
    pub id: String,
    pub title: String,
    pub open: bool,
    pub files: usize,
}

/// Sammelt die Anfragen eines Angemeldeten fuer `/my`.
pub fn summary_for(state: &AppState, owner: &str) -> Vec<RequestSummary> {
    let now = OffsetDateTime::now_utc().unix_timestamp();
    let Ok(requests) = state.db.requests_owned(owner) else {
        return Vec::new();
    };
    requests
        .into_iter()
        .map(|request| {
            let files = request
                .submissions
                .iter()
                .filter_map(|id| {
                    state
                        .transfers
                        .get(id.parse().unwrap_or_default())
                        .ok()
                        .flatten()
                })
                .map(|transfer| transfer.files().len())
                .sum();
            let open = request.open_at(now);
            RequestSummary {
                id: request.id,
                title: request.title,
                open,
                files,
            }
        })
        .collect()
}

/// GET /requests: alle Anfragen dieses Kontos.
pub async fn page_index(
    State(state): State<AppState>,
    headers: HeaderMap,
    user: crate::auth::CurrentUser,
) -> Response {
    let lang = lang_of(&headers, None);
    let t = Texts::new(lang);
    let prefix = prefix_of(&headers);
    let Some(account) = user.0 else {
        return Redirect::to(&format!("{prefix}/login")).into_response();
    };
    let items = summary_for(&state, &account.id);
    let mut rows = String::new();
    for item in &items {
        let status = if item.open { t.open } else { t.closed_short };
        rows.push_str(&format!(
            r#"<tr><td><a href="{prefix}/requests/{id}">{title}</a></td><td>{status}</td><td>{files}</td></tr>"#,
            prefix = esc(&prefix),
            id = esc(&item.id),
            title = esc(&item.title),
            status = status,
            files = item.files,
        ));
    }
    if rows.is_empty() {
        rows = format!(
            r#"<tr><td colspan="3" class="muted">{}</td></tr>"#,
            t.nothing_yet
        );
    }
    let prefix = prefix_of(&headers);
    let body = format!(
        r##"<div class="card">
<h1>{title}</h1>
<p class="muted">{intro}</p>
<p><a class="btn" href="{prefix}/requests/new">{new}</a></p>
</div>
<div class="card"><table><tbody>{rows}</tbody></table></div>"##,
        title = t.list_title,
        intro = t.list_intro,
        new = t.f_new,
        prefix = esc(&prefix),
        rows = rows,
    );
    page(t.list_title, lang, &body, "").into_response()
}
