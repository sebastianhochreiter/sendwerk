# Changelog

## 0.11.0 (2026-12-23)

Organizations with roles, a durable signed webhook outbox, per-organization retention and mail relay diagnostics.

### Added

- SMTP STARTTLS, implicit TLS and relay support, Resend/Brevo HTTP APIs, and admin mail connection and delivery tests.

- Organization and team shared transfers with owner/admin/member/viewer roles.
- Durable signed webhook outbox with exponential retries, stable event IDs and manual dead-letter requeue.
- Per-organization retention for transfer lifetime, incomplete uploads, receipts and audit metadata.

## 0.10.1 (2026-12-20)

Audit entries commit with the action they describe, and audit exports report read errors instead of returning an empty history.

## 0.10.0 (2026-12-20)

Verifiable handover with signed receipts, audit export, recipient links, API keys, SAML SSO, profiles and the CLI.

### Added

- Signed handover receipt (Ed25519, key generated once and kept in the database):
  `GET /t/{id}/receipt.json`, `/verify/{id}`, `GET /rest/transfer/{id}/receipt`,
  `sendwerk-cli verify-receipt --public-key HEX`. Covers transfer id, recipient
  count, each file with size and SHA-256, profile and actual scan result without emails.
- Per-transfer audit trail with export as CSV and JSON
  (`/my/{id}/audit.csv`, `/rest/transfer/{id}/audit`, `/admin/audit.csv`); each
  download-start line names actor, file and time in Europe/Vienna and UTC.
- Per-recipient links with own token, revocation, download budget and counters;
  mail uses the individual link; REST under `/rest/transfer/{id}/recipients`.
- API keys with scopes, shown once and stored as SHA-256, Bearer auth for REST,
  used as `Authorization: Bearer`; revoked keys stop working immediately.
- SAML 2.0 SSO as Service Provider (metadata, login redirect, signed assertion
  verification, replay cache, attribute/nameid mapping, allowed/admin domains).
- Operating profiles `SENDWERK_PROFILE=scan-first|e2ee-first|standard`, exposed
  in `/status`.
- `sendwerk-cli`: upload with bounded parallel workers and resume, download with
  Range resume and SHA-256 check, JSON output, offline receipt verification.
- Benchmark harness.
- Plain browser uploads use three parallel workers; fresh encrypted uploads
  hash ciphertext in order. Encrypted downloads stream once and resume with
  bounded single-use tickets, with exact Range and digest verification.
- Static minimal Linux release assets without SAML for amd64 and arm64,
  with checksums, signatures and native smoke tests; standard releases keep SAML.
- Indexed audit lookups with automatic migration and isolated SAML provisioning.
- Independent Keycloak browser SSO and main-vs-PR concurrent load comparison in CI.

## 0.9.4 (2026-12-19)

Browser download verification on plain links actually has the SHA-256 helper.

### Fixed

- The plain download page called `new Sha256()` without loading the helper into
  that page, so every verified single-file download showed "The download could
  not be verified" while ZIP still worked. The helper is now embedded in the same
  script as the verification code.

## 0.9.3 (2026-12-19)

Upload and download integrity checks with SHA-256.

### Added

- A client may send a per-file SHA-256 map with `POST /rest/transfer/{id}/complete`.
  The server hashes the stored bytes before scanning or publishing the link. A
  mismatch closes the transfer and answers `422 digest_mismatch`.
- Every file view now carries `sha256`, and downloads return `X-Sendwerk-SHA256`.
  The plain download page and the encrypted download page verify the received
  bytes in the browser and do not save a file on a mismatch. For encrypted
  transfers the digest covers the ciphertext; AES-GCM still authenticates the
  plaintext.
- Regression tests for matching and mismatching upload digests and the download
  header.

### Upgrade

Existing transfers keep `sha256: null`; new uploads record the digest automatically.
No database migration is needed.

## 0.9.2 (2026-12-19)

Virus scanning is enforced before links when clamd is configured; encrypted uploads are off by default.

### Security

- When `SENDWERK_CLAMAV_ADDR` is configured, browser-encrypted transfers are
  refused by default because ClamAV cannot inspect ciphertext. The upload page
  hides the encryption option and explains that the scanner needs plaintext.
  Set `SENDWERK_ALLOW_UNSCANNED_ENCRYPTED=1` only when unscanned encrypted
  transfers are explicitly wanted.
- Add an HTTP regression test that a link to one transfer cannot download,
  preview or ZIP a file of another transfer, and that dot-segment paths and
  traversal file names are rejected.

### Upgrade

No database migration is needed.

Newest first. This file starts with the work that led up to the first public
state, because there were no releases before it.

## 0.9.1 (2026-12-19)

Browser security and lower memory use during parallel downloads.

### Security

- Give each HTML response a fresh nonce for scripts and styles. Remove inline
  event handlers, set `Cache-Control: no-store` by default and align the nginx
  example with the application's referrer and content security policies.
- Recheck one-time code validity in the transaction that consumes the code.
  Run Argon2 work off the HTTP runtime with at most two concurrent jobs.
- Build the container binary with Rust 1.100.1. The minimum supported Rust
  version remains 1.89.

### Performance

- Reuse full download buffers, share a four-chunk prefetch budget across
  downloads and verify concurrent downloads in a Linux loopback benchmark.
- Index owners and code recipients in memory. Count transfers once per owner
  on the admin page and scan the transfer table once per cleanup cycle.
  Cleanup checks the committed transfer state before removing chunks.
- Reduce the static binary size with linker optimizations and simpler default
  log filtering. Build with `--features advanced-logging` for span and field
  filters in `RUST_LOG`.

### Demo

- The public demo at `https://demo.sendwerk.eu/` needs only the access code:
  no sign-up, no account and no sign-in. Upload limits, the 60 MB cap, hourly
  wipe and the abuse page stay as before.

### Upgrade

No database migration is needed. The indexes rebuild on startup. If your
proxy sets its own Content-Security-Policy, follow the [upgrade notes](DEPLOY.md#upgrading-to-091)
and verify that it forwards Sendwerk's policy unchanged.

## 0.9.0 (2026-12-17)

### Added

- Guest vouchers. An account holder creates a link on `/my` with a label, an
  expiry of at most 90 days and at most 20 uses. The guest opens `/v/<token>`,
  needs neither the instance access code nor an account, and uploads ordinary
  or end-to-end encrypted transfers that belong to the issuing account. Every
  created transfer spends one use atomically in the database; expired, exhausted
  or revoked vouchers refuse the next one. `/my` lists uses, remaining uses and
  expiry and can revoke a voucher; a revoked link returns 404 at once and the
  write routes stop accepting its cookie, while an already created transfer can
  finish uploading. Covered by `tests/e2e/voucherflow.py` on an instance with
  `SENDWERK_AUTH_REQUIRED=1` and a known access code.
- Raspberry Pi and other 64-bit ARM Linux hosts. Releases now carry
  `sendwerk-aarch64-unknown-linux-musl` beside the x86_64 binary, with checksum
  and Sigstore bundle. The CI job `musl-arm64` builds and runs the test suite on
  a native `ubuntu-24.04-arm` runner and starts the binary to check `/status`.
  `install.sh` picks the artefact from `uname -m` and accepts `x86_64` and
  `aarch64`; `deploy/sendwerk-update.sh` selects the asset for the machine it
  runs on and can be overridden with `SENDWERK_ARCH` or `SENDWERK_ASSET`.
  `.cargo/config.toml` links aarch64 musl builds with `rust-lld`. The container
  image remains x86_64; the 32-bit ARMv6 boards are not supported.

### Notes

- A voucher link is its own invitation: a guest with an active voucher cookie
  reaches the upload page without the instance access code. Requests with a
  known, not revoked voucher cookie pass the write middleware so an already
  created transfer can complete after the last use is spent; `create_transfer`
  still enforces `active_at`.

## 0.8.0 (2026-12-16)

### Added

- End-to-end encryption in the browser, on by default. AES-256-GCM per 4 MB
  chunk and for the file names, random 256-bit key that lives only in the part
  of the link after `#`. Every chunk's authenticated data binds transfer id,
  file id, position and total count, and names bind transfer id and position.
  On the download page the browser decrypts names and streams the plaintext, and
  writes files above 1 GiB straight to disk where `showSaveFilePicker` exists.
  The server stores ciphertext only. Encrypted transfers cannot be mailed, use
  the code mail, be previewed, scanned, zipped or given a QR code. Untick the
  box for those. Added `tests/e2e/e2eeflow.js`.
- The resume key stays in `sessionStorage` for the tab, never in `localStorage`;
  without the key in the tab an encrypted upload is not resumed.

## 0.7.0 (2026-12-16)

### Added

- Access code by mail instead of a link: `code_email` binds a transfer to one
  address, `reference` sets a neutral label (claim number). On completion an
  8-digit code is generated (argon2 hash stored only), valid 15 minutes, single
  use, five wrong attempts lock the transfer until a new code is requested via
  `/code/resend` or from `/my`. The mail carries the code and the reference and
  nothing else; the recipient enters address and code at `/code`; a successful
  entry sets the one-transfer cookie. Events `code.issued`, `code.used`,
  `code.failed`, `code.locked` and `code.resent` and the download events go to
  the audit log. Covered by `tests/e2e/codeflow.py` against a recording SMTP
  server.
- Upload in the browser survives a bad connection: a chunk that fails on the
  network, with 429 or with a 5xx is sent again (1, 2, 4 ... 30 seconds, up to
  eight times) and the list shows a countdown. Without a network the upload
  waits until the browser is online again. A refusal by the server (4xx) is not
  retried. There is a pause button, and the page shows speed and time left.
- Reminders: recipients who have not picked anything up get a mail two days
  before the link ends, once. The sender's reminder one day before the end now
  says whether anyone has picked the files up, and follows the language of the
  transfer. Nothing is sent to a recipient who already downloaded.
- A transfer can be extended by 7 days from `/my` ("Extend by 7 days"), as
  often as wanted, but never to more than 20 days from the day of the request.
  The 20 day rule counts from today now, so a stored validity may be longer
  than 20 days and loads again.
- The link of a transfer is a QR code (`GET /t/{id}/qr.svg`), shown after the
  upload and from `/my`. It holds the same address as the link and nothing else.
- End-to-end encryption, optional per transfer ("Encrypt in the browser"). The
  browser encrypts every chunk with AES-256-GCM and the file name with the same
  key; the key lives only in the part of the link after `#`, which a server
  never receives. The server holds ciphertext under opaque names, and the
  recipient's browser decrypts while downloading (straight into a file above
  1 GiB where the browser allows it). Position and chunk count are part of the
  authenticated data, so reordering or truncating chunks is detected. What it
  costs, on purpose: no mail (the link would lack the key), no virus scan, no
  preview, no QR code and no ZIP for such a transfer, and nobody can recover the
  files if the link is lost.
- `tests/e2e/e2eeflow.js` checks that in a real browser: the server sees no
  plaintext and no file name, a fresh browser decrypts byte for byte, and a
  missing key, a wrong key or a changed chunk fails.
- `tests/e2e/uploadflow.js` drives the upload page in a real browser: failing
  chunks, pause, the link at the end, and a download that is identical byte for
  byte. CI installs a pinned Playwright for it.

## 0.6.1

### Security

Found by a review of the live code; each has a regression test.

- A client could choose a chunk size of 1 byte for a large file. The list of
  missing chunks (built on every status request) then allocated billions of
  entries and the process aborted. A file may now have at most 100 000 chunks.
- Request links added file sizes with a wrapping sum: two files of 2^63 bytes
  counted as 0, which skipped the size cap and the hourly byte limit. Sums
  saturate now. A `begin` takes at most 1000 files, and file names go through
  the same checks as in the normal upload (no `..`, no line breaks or control
  characters, length).
- File names with line breaks or other control characters are refused on the
  normal upload too.
- Request uploads accepted chunks while `done` was scanning, so a scanned chunk
  could be replaced by an unscanned one. Chunks are refused during the scan.
- The request preview served files of transfers that were still uploading,
  closed by the scanner or expired. It serves only available ones now.
- Rate limits could be skipped by sending a made-up `X-Real-IP` header. The
  forwarding headers count only when the connection comes from a loopback or
  private address, which is where a reverse proxy lives. A connection from a
  public address is counted by its own address.
- The access code could be guessed without limit through `?code=` on the API.
  Wrong guesses count against the same limit as the form.
- Registration is limited to 10 per network and hour and takes passwords of at
  most 256 characters (each one costs an Argon2id hash).
- OIDC: the browser that finishes a sign in must be the one that started it (a
  cookie binds them), which closes login fixation. Linking an identity to an
  account that so far had only a password removes the password and ends its
  sessions, so whoever registered the address first does not keep a way in. Admin
  by domain needs a real `email` claim. Requests to the provider time out after
  10 seconds, and the list of started sign ins is bounded.
- With no environment set, the first start had no access code and no sign-in
  wall at once, so anyone could register. Both now default to closed.
- The file names of a finished, password protected transfer are no longer
  listed by `GET /rest/transfer/{id}` to someone without the password.
- `X-Forwarded-Prefix` is reflected into pages and redirects, so it is
  validated: plain path segments only.
- At most 20 recipients per transfer and per request invitation list.
- SMTP: when TLS cannot be set up for the host name, the login is no longer
  sent in the clear, except to a relay on this machine.
- Webhooks do not follow redirects, so a signed body is not forwarded to another
  host.
- CI: the coverage job no longer leaves the write token in `.git/config` while
  it runs pull request code, a manual run pushes the image only from `main`, and
  the base commit is passed through `env`.
- Deployment: `docker-compose.yml` publishes only on `127.0.0.1` and runs
  read only without capabilities and without new privileges. **Change:** to
  publish without a proxy, write `8080:8080` and set `SENDWERK_TRUST_PROXY=0`.
  The systemd unit has an empty capability set and more `Protect*` switches.

- Newsletter: the links in the mails open a page with a button, and the action
  is a POST. A mail scanner that opens every link can no longer confirm or
  unsubscribe on its own. A confirmation link works for 48 hours and only for a
  pending address, so an old link cannot bring back one that has left. Typing a
  confirmed address into the form keeps its token, so the owner's unsubscribe
  link is not broken. Links already sent keep working.
- The access cookie is a keyed hash of the issue time and the code, with a key
  that is random per process. It differs per browser, stops after 30 days, and
  does not let a stolen cookie be used to guess the code offline. **Change:**
  everyone enters the access code once more after a restart.

- ClamAV: a file goes to the scanner as one stream (up to 25 MiB, or
  `SENDWERK_CLAMAV_STREAM_MAX` when clamd's `StreamMaxLength` was raised), so
  signatures across what were chunk boundaries and archives are seen. Larger
  files are scanned chunk by chunk with 1 MiB of the previous chunk in front.
  A scan that does not finish in 10 minutes per file ends with an error instead
  of holding the transfer.
- Sign in gives the same answer for an account without a password (OIDC only)
  as for a wrong password.
- A link with a download limit has no inline preview. A look at the whole file
  was not counted, so "one download" meant one download and unlimited looks.
  **Change:** previews are gone for links with a limit.

### Known and not changed here

- A password registration of an address in `SENDWERK_ADMIN_EMAILS` is admin as
  documented. With sign-in required (the default) registering needs the access
  code; with it switched off, register that address before the instance is
  public.

### Fixed

- S3 backend: listing a transfer read only the first 1000 keys. Deleting a
  large transfer left the remaining chunks in the bucket, and its size was
  under-reported. The listing now follows the continuation token.
- The abuse report form (`POST /abuse`) could be used by anyone to trigger any
  number of mails. It is limited to 5 reports per network and hour, and the
  link and reason are cut to a sane length.

### Changed

- Line coverage rose from 55 % to about 74 % (request links, accounts, admin,
  abuse form, S3 against an in-process fake). The CI floor is now 65 %.

## 0.6.0

### Added

- The download page shows pictures as a masonry wall (CSS columns, no layout
  script) with a selection: tick what you want and the archive contains only
  that. A lightbox opens a picture in place. Without a selection the archive is
  still the whole transfer.
- A CI job reads `Cargo.lock` and fails when `redb` is not on major 2. The file
  format on disk is the one every installation has, and a binary built on
  redb 5 cannot open it (see DEPLOY.md, why this stays on redb 2.6).

Findings of a code review, fixed together with a regression test each. Opening a
database written by 0.5.0 was checked against a real file: transfers and
sessions survive, and 0.5.0 still opens a file this version has touched. People
who entered the access code before enter it once more, because the cookie value
changed.

### Security

- A transfer took chunks in every state. A chunk could replace the bytes of a
  finished transfer after the virus scan and after the link had gone out. Only a
  transfer that is still uploading takes chunks now, on the normal path and on
  the request-link path, and none while `complete` is scanning.
- Uploads through a request link were never scanned. They are now.
- The preview (`/t/{id}/view/...`) ignored the download limit and, until the
  next sweep, expiry. It obeys both now. SVG is not shown inline any more, a
  file shown inline is sent with a sandboxing Content-Security-Policy, and every
  answer carries frame, sniffing and referrer headers plus a CSP for pages.
- The access code travelled in the address after every sign in and sat in the
  cookie in clear text, compared with `==`. It is entered through `POST /access`,
  the cookie holds a digest, the comparison is constant time, the redirect no
  longer carries it, and guessing it is throttled.
- Link passwords (transfers and request links) had no throttle. Ten tries per
  network and link in fifteen minutes now.
- The newsletter form could be used to mail a confirmation to any number of
  different addresses. It is limited per network as well, and its table no longer
  grows without bound.
- Signing in with an unknown address answered faster than with a known one. It
  spends the same time now.
- Taking over an existing account through OIDC needs a verified address, unless
  that identity has signed in before. The JWKS request has a timeout.
- `SENDWERK_TRUST_PROXY=0` makes every limit count by the address of the
  connection, for instances without a proxy in front. Without a usable address
  the upload throttle used to be skipped; it counts against a shared block now.

### Fixed

- Parallel requests lost each other's changes: every handler read the transfer,
  changed it and wrote it back. Chunks, downloads, adding files, completing and
  the sweep now change a transfer inside one write transaction
  (`TransferRepository::modify`). Eight parallel downloads of a one download
  transfer used to be able to all succeed.
- The sweep stopped at the first storage error and never removed a row. It goes
  on, logs, and removes the rows of transfers that have been over for
  `SENDWERK_RETENTION_DAYS` days (30 by default).
- The admin actions redirected without the URL prefix behind a sub path.

### Added

- A `security` workflow (weekly, and on changes to `Cargo.lock` or the
  `Dockerfile`): OSV-Scanner on `Cargo.lock`, Trivy on the built image
  (fixable high and critical findings fail), and a weekly `cargo-mutants` run
  on the core and database crates that reports which changes no test notices.

### Changed

- The demo bar names the password that actually works.
- Every read opened a durable write transaction to create tables. They are
  created once when the file is opened. Users are looked up by id through an
  index instead of a scan, the transfer count no longer walks the table, and the
  event log keeps the newest 10 000 entries.
- The Dockerfile takes its base images from the AWS public mirror of the Docker
  official images and builds on `rust:slim`, because one layer of the full Rust
  image kept stalling on CI, whichever registry served it.
- The newsletter handlers moved to their own module.
- The access code of a fresh pod now comes from the operating system's random
  source only, with no time based fallback.

## 0.5.0

### Added

- OIDC sign in, the authorisation code flow with PKCE, written here rather than
  pulled in. Discovery with a one hour cache, state and nonce with a ten minute
  life and spent on first use, S256 challenge, one form post to the token
  endpoint, RS256 verified through `ring` (already linked for TLS). `iss`, `aud`,
  `exp` and the nonce are checked, and an address the provider calls unverified
  is refused unless `SENDWERK_OIDC_REQUIRE_VERIFIED=0`. Optional domain allow
  list and admin domains. A test provider signs real tokens with openssl and
  plays the whole dance: 15 checks, six of them refusal.
- `/abuse`: a report form with no account and no tracker. The report becomes one
  mail to `SENDWERK_ABUSE_EMAIL` (or the first admin address) and goes nowhere
  else. Without an address, or without a mailer, the page says which of the two
  is missing.
- `install.sh --check-mail`: reads SPF, DKIM for a given selector, DMARC, MX and
  STARTTLS of the sending domain, through dig, host or DNS over HTTPS. Exits
  non-zero when something is missing, so a rollout can gate on it.
- webhooks: `SENDWERK_WEBHOOK_URL` gets one JSON POST per event
  (`transfer.created`, `transfer.completed`, `transfer.downloaded`), signed with
  HMAC-SHA256 in `X-Sendwerk-Signature`. No queue and no retry, deliberately.
- `/openapi.json`: the API description, shipped inside the binary so it cannot
  drift away from the code.

### Changed

- the release profile optimises for size: `opt-level = "z"`, fat LTO, one codegen
  unit, `panic = "abort"`, symbols stripped. 11.0 MB became 4.24 MB, and the
  binary still starts in milliseconds because the work is in the pages it serves,
  not in the startup.


## 0.4.0

Four things the paid plans of the others are built on, built so that they do not
cost a database, a daemon or a byte of memory per file.

### Added

- a link can carry a password. Argon2, and the cookie that unlocks it is derived
  from the transfer id and the hash, so it opens that one link and nothing else.
  It guards the page, the download and the archive, not just the page.
- the sender hears once, on the first download: which files, when, and how many
  of the allowed downloads are used. Marked on the transfer, so there is no mail
  per download and none missing.
- the share page shows the files before anyone downloads them: pictures as a
  grid, everything a browser can display with a look link, video and audio with
  range support. A look is not a download and does not move the counter.
- virus scanning: `SENDWERK_CLAMAV_ADDR` points at any clamd, uploads are
  scanned when they are completed, a hit closes the transfer instead of handing
  it out. The ClamAV protocol is spoken directly (`zINSTREAM`), so there is no C
  library and no daemon inside the image. An unreachable scanner refuses the
  upload rather than silently letting it through.
- branding in three variables: `SENDWERK_BRAND_NAME`, `SENDWERK_BRAND_COLOR`,
  `SENDWERK_BRAND_LOGO`, `SENDWERK_BRAND_FOOTER`. And a line per transfer
  (`description`) that the sender writes for the recipient.

### Fixed

- the mail per download is gone. It went out for every single download, which is
  exactly the spam nobody wants.
- a closed transfer no longer lists its files: the page says the sender closed
  the link, and the download, the archive and the preview refuse.

## 0.3.1

### Changed

- signing in is required by default: an instance that is put on the internet
  without any configuration now has a door with a lock instead of an open one.
  `SENDWERK_AUTH_REQUIRED=0` opens it, and without a given access code the first
  start prints one and writes it next to the database. Hosting catalogues ask for
  this (PikaPods: "ship with login enabled by default") and it is the right
  default regardless.

### Added

- `deploy/easypanel/`: a ready one-click template for `easypanel-io/templates`,
  built and checked against their repository (their `build-templates` passes, the
  generated JSON has the volume, the domain and a generated access code)

## 0.3.0

### Added

- a ceiling over a whole request (`total_mb`), falling back to
  `SENDWERK_REQUEST_MAX_BYTES` (5 GB) so that a request without limits is not an
  open door
- a rate limit for public uploads per network block: 20 uploads and 2 GB per hour,
  answered with `429` and `Retry-After`
- a password per request: the link alone is then not enough, the cookie that
  unlocks it is derived from token and hash and lives 30 days
- `max_downloads` per request, applied to every transfer that arrives through it
- `SENDWERK_DRAFT_HOURS` (48): an upload that never finished gives its chunks back
  instead of holding them until the deadline
- an `#install` section on both landing pages, with the prerequisites and the four
  things the script does

### Fixed

- a request that hit its size ceiling said "does not accept more files"; it now
  says `request_size_limit`
- the mails of a request (invitation, arrival, reminder, expiry) follow the
  language the request was made in instead of always German

## 0.2.1

### Fixed

- the upload script on the public request page ignored the path prefix, so behind
  `/sendwerk` its three calls went to the site root and the browser tried to read
  an HTML error page as JSON ("Unexpected token '<'"). All three now carry the
  prefix, checked against a live instance under nginx

## 0.2.0

### Added

- file requests: `/requests/new` asks one or more people for specific files. The
  recipient gets a link or a mail, uploads without an account, and everything
  that arrives lands in the requester's account as a normal transfer
- per request: title and message, a deadline of 1 to 90 days, at most how many
  files, smallest and largest size per file, an allow list and a deny list of
  extensions, an optional browser view of what arrived, a reminder to the
  recipient before the deadline, and a mail to the requester when files arrive
- a request closes itself when the deadline passes, and both sides are told once
- the rules are checked at `begin`, before the first byte is stored
- `GET /r/{token}` is the public page, `POST /r/{token}/begin`, `PUT
  /r/{token}/{file_id}/{index}` and `POST /r/{token}/done` are its API
- `/requests` lists what you asked for, `/requests/{id}` shows what arrived with
  download links and a "look at it" link for images, text and PDF

### Fixed

- request links and forms respect `X-Forwarded-Prefix`, so an instance under
  `/sendwerk` produces correct links

## 0.1.3

### Added

- `install.sh`: one line on a fresh Debian or Ubuntu does what `DEPLOY.md` does by
  hand, checks the machine first, verifies the release checksum, sets up nginx and
  a certificate when given a hostname, and prints the address and access code.
  `--check` prints the plan, a second run upgrades, `--uninstall` keeps the data.
- the release job attaches the static binary and its `.sha256` to every tag, and a
  shellcheck job guards the script

### Changed

- measured on a bare Ubuntu 24.04: three seconds from the line to an instance
  that answers, so the page says minutes where it said an hour

## 0.1.2

### Added

- the first start with `SENDWERK_AUTH_REQUIRED=1` and no access code generates
  one, keeps it in `access-code.txt` next to the database (0600) and prints it
  once. A pod that nobody prepared by hand still has a way in, and a restart does
  not lock the operator out.
- `deploy/elestio.yml`, written against Elestio's own template format
- `DEPLOY.md` section 0c: the four values PikaPods, Elestio and similar ask for,
  and what does not work there

### Changed

- `compose.yaml` is `docker-compose.yml`, because the older tooling on hosting
  platforms only reads that name
- the image turns authentication on by default

## 0.1.1

### Added

- `Dockerfile` with a two stage build: Rust 1.89 compiles the static musl binary,
  the runtime is Alpine with the binary and an empty `/data`, user 10001, a
  healthcheck on `/status`. 24.6 MB, starts in half a second.
- `docker-compose.yml` with the environment a real instance needs and the volume that
  carries the database.
- a CI job that builds the image on every push, starts it once and only pushes to
  ghcr.io for a tag or a manual run
- `README.md` gained "Where it runs": which platforms work with systemd, which
  with the image, and which do not work at all (App Platform, serverless, arm64)

### Fixed

- uploads over 2 MB failed with 413. axum refuses bodies larger than 2 MB unless
  the limit is raised, and a chunk is 5 MB by default, so the browser and the
  REST client both lost every chunk past the second megabyte while the API kept
  handing out 5 MB chunks. The limit now follows the configured chunk size. A
  test uploads a full size chunk so this cannot come back.
- SIGTERM dropped every open connection at once. A stop during a download began
  the file again from zero. The server now finishes what is in flight, and leaves
  after `SENDWERK_SHUTDOWN_GRACE` seconds (20 by default) no matter what.

## Unreleased

### Added

- accounts (Argon2id), sessions, `/my` panel, `/admin` with quotas, blocking and
  an event log
- mail: link per recipient in the sender's language, download notice, expiry
  reminder, newsletter with double opt-in, all through your own SMTP server
- S3 compatible storage next to the local disk, SigV4, path style
- German and English interface, including the newsletter pages behind the
  confirmation link
- a streaming ZIP of a whole transfer
- `DEPLOY.md`, `deploy/sendwerk.service`, `deploy/nginx-sendwerk.conf`,
  `.env.example`, `CLA.md`, `SECURITY.md`

### Security

- sign in throttled per network block, ten attempts per fifteen minutes, before
  the password is checked (as reported by an operator measuring a live instance)
- session tokens stored as SHA-256 hashes, `Secure` on the cookie behind TLS,
  logout ends the session server side, expired sessions purged by the sweep
- HSTS, `X-Frame-Options` and a CSP documented for the reverse proxy
- the SAML and OIDC buttons answer 501 with an explanation instead of a 404
- a stale confirm link in a fresh database reports "unknown link" instead of a
  read error

### Changed

- licence AGPL-3.0-or-later, with a commercial option and a CLA for
  contributions
- the landing page is bilingual, German by default, English under `/en/`

### Fixed

- archive offsets counted the header but not the data, which produced a ZIP that
  unpacks as garbage for every file after the first
- the newsletter pages linked home with `/`, which is the host root, not the
  instance
