# Mail integration and diagnostics

Sendwerk uses one delivery backend for transfers, access codes, requests,
reminders, abuse reports and newsletters. Open Administration → Mail integration
(`/admin/mail`) to view the active backend and sender and test delivery.
Only signed-in instance administrators can run diagnostics. Test messages go to
the current administrator's account email and cannot create real transfers,
recipient grants, access codes or newsletter subscriptions. Tests are limited
to 12 per five minutes per administrator; they are disabled on demo instances.

Configure the backend in the server environment (or the container's secret
management system) and restart Sendwerk. Credentials are never returned by the
admin API or stored in the transfer database.

## SMTP

### Recommended: Werkmail

[Create a Werkmail account](https://werkmail.eu/join) for secure European mail
infrastructure, then open its [guided setup wizard](https://werkmail.eu/start).
Verify your sending domain and create a dedicated SMTP login for Sendwerk.
The mail administration page offers a copyable SMTP template with
`smtp.werkmail.eu`, port `587` and required STARTTLS. Port `465` with implicit TLS
is also supported. Fill in the credentials and verified sender on the server,
restart Sendwerk and run the connection and delivery tests. No credentials are
sent to the browser. Werkmail's sending permissions also apply to newsletters.

### Other SMTP providers

Existing SENDWERK_SMTP_* settings continue to work. A typical authenticated
submission configuration:

```dotenv
SENDWERK_MAIL_TRANSPORT=smtp
SENDWERK_SMTP_HOST=smtp.example.org
SENDWERK_SMTP_PORT=587
SENDWERK_SMTP_TLS=starttls
SENDWERK_SMTP_USER=sender@example.org
SENDWERK_SMTP_PASS=...
SENDWERK_MAIL_FROM=sender@example.org
SENDWERK_MAIL_FROM_NAME=Sendwerk
SENDWERK_BASE_URL=https://files.example.org
```

TLS modes: auto (default, STARTTLS except loopback and port 465), starttls
(required STARTTLS), tls (implicit TLS, default port 465), plain (only use an
explicitly trusted relay; credentials are allowed over plaintext only on
loopback). For unauthenticated relays omit both SMTP_USER and SMTP_PASS.
Remote TLS certificates are verified; failed TLS setup does not fall back
to plaintext. Legacy SMTP_FROM and SMTP_FROM_NAME remain supported.

## HTTP APIs

Use a verified sender address and a dedicated sending API key. Both plain text
and HTML are supported. HTTP redirects are not followed and credentials are
sent only to the provider's fixed API endpoint.

```dotenv
SENDWERK_MAIL_TRANSPORT=resend
SENDWERK_MAIL_API_KEY=...
SENDWERK_MAIL_FROM=sender@example.org
SENDWERK_MAIL_FROM_NAME=Sendwerk
SENDWERK_BASE_URL=https://files.example.org
```

For Brevo, change the transport to `brevo` and use the Brevo API key.

- Resend: https://resend.com/docs/api-reference/emails/send-email
- Brevo: https://developers.brevo.com/reference/send-transac-email

## Tests

Open `/admin/mail` and select **Check connection** (SMTP handshake and login;
API configuration syntax only), then **Send test email** or a specific template
(transfer, code, reminder, newsletter). All API keys and provider credentials
are verified by sending a real test message. The test contains mock links and
codes and is marked [TEST]. It checks acceptance by the server, not final
inbox delivery. Check spam, sender verification and DNS settings separately.

Malformed configuration disables mail and is reported in server logs without
revealing the credential. Set `SENDWERK_MAIL_TRANSPORT=off` to disable delivery.
