//! Admin-only diagnostics. Secrets remain in process environment, never in the
//! page, responses, audit or configuration database.
use super::*;

#[derive(Deserialize)]
pub(crate) struct TestMail {
    kind: String,
    lang: Option<String>,
}

fn admin(state: &AppState, user: auth::CurrentUser) -> Result<User, ApiError> {
    let user = user.0.ok_or(ApiError::Unauthorized)?;
    if !is_admin(state, &user) || state.demo {
        return Err(ApiError::Forbidden);
    }
    Ok(user)
}

pub(crate) async fn page(
    State(state): State<AppState>,
    user: auth::CurrentUser,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let user = admin(&state, user)?;
    let lang = lang_of(&headers, &HashMap::new());
    let copy = ui::copy_for(&lang);
    let prefix = prefix_of(&headers);
    let en = lang == "en";
    let choose = |de: &'static str, en_text: &'static str| if en { en_text } else { de };
    let status = state
        .mailer
        .as_ref()
        .map(|m| m.backend.label())
        .unwrap_or(choose("Nicht konfiguriert", "Not configured"));
    let connection = state
        .mailer
        .as_ref()
        .map(|m| match m.backend {
            mail::MailBackend::Smtp(_) => {
                format!("{}:{} ({:?})", m.host, m.port, m.smtp_security())
            }
            _ => m.backend.label().to_string(),
        })
        .unwrap_or_default();
    let sender = state
        .mailer
        .as_ref()
        .map(|m| m.from.as_str())
        .unwrap_or("—");
    let body = format!(
        r#"<h1>{title}</h1>
<p><a href="{prefix}/admin">{back}</a></p>
<div class="card"><h2>{current}</h2><p>{status} · {connection}</p><p>{from}: {sender}</p>
<p>{to}: <strong>{email}</strong></p><p>{delivery_note}</p>
<div class="actions">
<button type="button" data-kind="connection">{check}</button>
<button type="button" data-kind="basic">{basic}</button>
<button type="button" data-kind="transfer">{transfer}</button>
<button type="button" data-kind="code">{code}</button>
<button type="button" data-kind="reminder">{reminder}</button>
<button type="button" data-kind="newsletter">{newsletter}</button>
</div><p role="status" id="mail-result" aria-live="polite"></p></div>
<div class="card"><h2>{setup}</h2><p>{setup_note}</p>
<h3>{werkmail_title}</h3><p>{werkmail_note}</p>
<p><a href="https://werkmail.eu/join" target="_blank" rel="noopener noreferrer">{werkmail_signup}</a> · <a href="https://werkmail.eu/start" target="_blank" rel="noopener noreferrer">{werkmail_wizard}</a></p>
<pre id="werkmail-config">SENDWERK_MAIL_TRANSPORT=smtp
SENDWERK_SMTP_HOST=smtp.werkmail.eu
SENDWERK_SMTP_PORT=587
SENDWERK_SMTP_TLS=starttls
SENDWERK_SMTP_USER=...
SENDWERK_SMTP_PASS=...
SENDWERK_MAIL_FROM=sender@example.org</pre>
<button type="button" id="copy-werkmail">{copy_config}</button><p id="copy-result" role="status" aria-live="polite"></p>
<p>{werkmail_steps}</p>
<h3>SMTP (STARTTLS)</h3><pre>SENDWERK_MAIL_TRANSPORT=smtp
SENDWERK_SMTP_HOST=smtp.example.org
SENDWERK_SMTP_PORT=587
SENDWERK_SMTP_TLS=starttls
SENDWERK_SMTP_USER=...
SENDWERK_SMTP_PASS=...
SENDWERK_MAIL_FROM=sender@example.org</pre>
<h3>SMTP (TLS / 465)</h3><pre>SENDWERK_SMTP_TLS=tls
SENDWERK_SMTP_PORT=465</pre>
<h3>Resend / Brevo API</h3><pre>SENDWERK_MAIL_TRANSPORT=resend
SENDWERK_MAIL_API_KEY=...
SENDWERK_MAIL_FROM=sender@example.org</pre>
<p>{api_note}</p><p>{restart}</p></div>"#,
        title = choose("Mail-Anbindung", "Mail integration"),
        back = choose("Verwaltung", "Administration"),
        current = choose("Aktive Anbindung", "Active integration"),
        from = choose("Absender", "Sender"),
        sender = ui::escape(sender),
        connection = ui::escape(&connection),
        to = choose("Testempfänger", "Test recipient"),
        email = ui::escape(&user.email),
        delivery_note = choose(
            "Testmails gehen nur an Ihre Konto-Adresse. Annahme durch den Maildienst ist keine Garantie für Zustellung im Posteingang.",
            "Test messages go only to your account address. Provider acceptance does not guarantee inbox delivery."
        ),
        check = choose("Verbindung prüfen", "Check connection"),
        basic = choose("Testmail senden", "Send test email"),
        transfer = choose("Transfermail testen", "Test transfer email"),
        code = choose("Einmalcode testen", "Test access code"),
        reminder = choose("Erinnerung testen", "Test reminder"),
        newsletter = choose("Newsletter testen", "Test newsletter"),
        setup = choose("Einrichtung", "Setup"),
        setup_note = choose(
            "Hinterlegen Sie die Werte in der Server-Umgebung oder Docker-Secrets-Konfiguration. Passwörter und API-Schlüssel werden hier nie angezeigt.",
            "Set these values in the server environment or container secret configuration. Passwords and API keys are never displayed here."
        ),
        werkmail_title = choose("Empfehlung: Werkmail", "Recommended: Werkmail"),
        werkmail_note = choose(
            "Werkmail.eu ist eine sichere europäische Mail-Infrastruktur mit verschlüsselter SMTP-Anbindung. Ideal für Transfermails und Zugangscodes.",
            "Werkmail.eu is secure European email infrastructure with encrypted SMTP submission, ideal for transfer emails and access codes."
        ),
        werkmail_signup = choose("Werkmail-Konto erstellen", "Create a Werkmail account"),
        werkmail_wizard = choose("Einrichtungswizard öffnen", "Open setup wizard"),
        copy_config = choose("SMTP-Vorlage kopieren", "Copy SMTP template"),
        werkmail_steps = choose(
            "Im Wizard die Absenderdomain bestätigen und einen eigenen SMTP-Zugang für Sendwerk erstellen. Vorlage in die Serverkonfiguration übernehmen, Zugangsdaten und Absender ergänzen, Sendwerk neu starten und oben testen. Für Newsletter gelten die Versandfreigaben von Werkmail.",
            "Verify the sender domain in the wizard and create a dedicated SMTP login for Sendwerk. Copy the template into your server configuration, enter credentials and sender, restart Sendwerk and test above. Newsletters are subject to Werkmail's sending permissions."
        ),
        api_note = choose(
            "Für Brevo: brevo statt resend wählen. Verwenden Sie eine beim Anbieter bestätigte Absenderadresse.",
            "For Brevo, select brevo instead of resend. Use a provider-verified sender address."
        ),
        restart = choose(
            "Nach der Änderung Sendwerk neu starten und eine Testmail senden.",
            "Restart Sendwerk after changing settings, then send a test message."
        )
    );
    let script = r#"
const buttons = [...document.querySelectorAll('button[data-kind]')];
const result = document.querySelector('#mail-result');
const en = document.documentElement.lang === 'en';
document.querySelector('#copy-werkmail').addEventListener('click', async () => {
  const result = document.querySelector('#copy-result');
  try {
    await navigator.clipboard.writeText(document.querySelector('#werkmail-config').textContent);
    result.textContent = en ? 'Template copied' : 'Vorlage kopiert';
  } catch { result.textContent = en ? 'Select and copy the template manually.' : 'Vorlage bitte manuell markieren und kopieren.'; }
});
for (const button of buttons) button.addEventListener('click', async () => {
  buttons.forEach(b => b.disabled = true);
  result.textContent = en ? 'Testing…' : 'Test läuft…';
  try {
    const response = await fetch(location.pathname.replace(/\/$/,'') + '/test', {
      method:'POST', headers:{'Content-Type':'application/json'},
      body: JSON.stringify({kind:button.dataset.kind,lang:document.documentElement.lang})
    });
    const data = await response.json();
    result.textContent = data.message || response.statusText;
  } catch { result.textContent = en ? 'Request failed' : 'Anfrage fehlgeschlagen'; }
  finally { buttons.forEach(b => b.disabled = false); }
});
"#;
    Ok(html(ui::shell(&copy, &body, script)))
}

pub(crate) async fn test(
    State(state): State<AppState>,
    user: auth::CurrentUser,
    Json(body): Json<TestMail>,
) -> Result<Response, ApiError> {
    let user = admin(&state, user)?;
    let config = state
        .mailer
        .as_ref()
        .ok_or(ApiError::BadRequest("mail is not configured"))?;
    if !matches!(
        body.kind.as_str(),
        "connection" | "basic" | "transfer" | "code" | "reminder" | "newsletter"
    ) {
        return Err(ApiError::BadRequest("unknown mail test"));
    }
    state
        .login_limit
        .check_with(
            &format!("mail-test:{}", user.id),
            OffsetDateTime::now_utc().unix_timestamp(),
            12,
            300,
        )
        .map_err(|retry| ApiError::TooManyRequests { retry })?;
    let result = if body.kind == "connection" {
        config.check_connection().await.map(str::to_string)
    } else {
        mail::test_message(
            config,
            &user.email,
            &body.kind,
            mail::Lang::parse(body.lang.as_deref().unwrap_or("de")),
        )
        .await
        .map(|()| "Test message accepted by mail service; please check your inbox".to_string())
    };
    let (status, message) = match result {
        Ok(message) => (StatusCode::OK, message),
        Err(message) => (StatusCode::BAD_GATEWAY, message),
    };
    let _ = state.db.record_event(
        if status.is_success() {
            "mail.test.ok"
        } else {
            "mail.test.failed"
        },
        &user.email,
        &body.kind,
    );
    Ok((
        status,
        Json(json!({"ok":status.is_success(),"message":message})),
    )
        .into_response())
}
