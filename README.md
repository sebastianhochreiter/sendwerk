<p align="center">
  <img src="docs/banner.svg" alt="Sendwerk, a file transfer service in Rust" width="100%">
</p>

<p align="center">
  <a href="https://www.bestpractices.dev/projects/18119"><img alt="OpenSSF Best Practices" src="https://www.bestpractices.dev/projects/18119/badge"></a>
  <a href="https://github.com/sebastianhochreiter/sendwerk/releases/latest"><img alt="Release" src="https://img.shields.io/github/v/release/sebastianhochreiter/sendwerk?style=flat-square&color=127a52"></a>
  <a href="https://github.com/sebastianhochreiter/sendwerk/actions/workflows/checks.yml"><img alt="Checks" src="https://img.shields.io/github/actions/workflow/status/sebastianhochreiter/sendwerk/checks.yml?branch=main&label=checks&style=flat-square"></a>
  <a href="LICENSE"><img alt="License" src="https://img.shields.io/badge/license-AGPL--3.0--or--later-127a52?style=flat-square"></a>
  <img alt="Binary size" src="https://img.shields.io/badge/binary-7.37%20MiB-127a52?style=flat-square">
  <img alt="Rust" src="https://img.shields.io/badge/rust-1.89%2B-b7410e?style=flat-square&logo=rust&logoColor=white">
  <img alt="Platform" src="https://img.shields.io/badge/platform-linux%20x86__64%20%2B%20aarch64-4a5568?style=flat-square&logo=linux&logoColor=white">
</p>

<p align="center">
  <b>Where it runs</b><br>
  <img alt="Docker" src="https://img.shields.io/badge/ghcr.io-sebastianhochreiter%2Fsendwerk-2496ed?style=flat-square&logo=docker&logoColor=white">
  <img alt="systemd" src="https://img.shields.io/badge/one--line%20installer-systemd-4a5568?style=flat-square&logo=linux&logoColor=white">
  <img alt="storage" src="https://img.shields.io/badge/storage-disk%20or%20S3-4a5568?style=flat-square">
  <img alt="Easypanel" src="https://img.shields.io/badge/Easypanel-template-c9a227?style=flat-square">
  <img alt="PikaPods" src="https://img.shields.io/badge/PikaPods-request%20sent-c9a227?style=flat-square">
</p>

<p align="center">
  <b>Built with</b><br>
  <img alt="axum" src="https://img.shields.io/badge/axum-http-4a5568?style=flat-square">
  <img alt="tokio" src="https://img.shields.io/badge/tokio-async-4a5568?style=flat-square">
  <img alt="redb" src="https://img.shields.io/badge/redb-embedded%20db-4a5568?style=flat-square">
  <img alt="rustls" src="https://img.shields.io/badge/rustls-tls-4a5568?style=flat-square">
  <img alt="lettre" src="https://img.shields.io/badge/lettre-smtp-4a5568?style=flat-square">
  <img alt="no C" src="https://img.shields.io/badge/C%20dependencies-ring%20only-127a52?style=flat-square">
</p>

<p align="center">
  <a href="https://demo.sendwerk.eu/"><img alt="Live demo" src="https://img.shields.io/badge/live%20demo-open%20it-127a52?style=for-the-badge&logo=firefoxbrowser&logoColor=white"></a>
</p>

<p align="center">
  <b><a href="https://demo.sendwerk.eu/">Open the demo</a></b> &middot;
  access code <code>e974b8b16adf18d75425d21a</code> &middot;
  no account, no sign-in
</p>
<p align="center">
  Nothing leaves the instance, 60 MB per transfer, twelve files, wiped every hour
</p>

<p align="center">
  <a href="https://securityscorecards.dev/viewer/?uri=github.com/sebastianhochreiter/sendwerk"><img alt="OpenSSF Scorecard" src="https://api.securityscorecards.dev/projects/github.com/sebastianhochreiter/sendwerk/badge"></a>
  <a href="https://github.com/sebastianhochreiter/sendwerk/actions/workflows/checks.yml"><img alt="coverage" src="https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2Fsebastianhochreiter%2Fsendwerk%2Fbadges%2Fcoverage.json&style=flat-square"></a>
  <a href="https://github.com/sebastianhochreiter/sendwerk/actions/workflows/checks.yml"><img alt="Tests" src="https://github.com/sebastianhochreiter/sendwerk/actions/workflows/checks.yml/badge.svg?branch=main"></a>
</p>

# Sendwerk

**File transfer you can actually verify.** Send and collect files on your own
server. End-to-end encrypted by default, written in Rust, open source.

Landing page: <https://sendwerk.eu/>

## Why Sendwerk

- **Encrypted before it leaves the browser.** Files and file names are encrypted
  with AES-256-GCM, which is currently considered quantum-resistant: Grover's
  algorithm halves the effective key to 128 bits, and that remains out of reach.
  The key stays in the part of the link after `#`, which is never sent to the
  server. Your disk holds ciphertext.
- **Built in Rust, on purpose.** Sendwerk was written in Rust from day one to
  rule out whole classes of memory errors by design. Our server code contains no
  unsafe blocks outside tests.
- **Small enough to review.** One binary. No PHP, no database server, no CDN, no
  trackers. Fewer moving parts mean less to patch and less to trust.
- **Traceable releases.** Releases are built in public CI, signed with Sigstore
  and shipped with a software bill of materials.

## Don't trust us. Check.

Every release can be verified against the public GitHub Actions workflow that
built it:

```bash
cosign verify-blob \
  --bundle sendwerk-x86_64-unknown-linux-musl.sigstore.json \
  --certificate-identity-regexp '^https://github.com/sebastianhochreiter/sendwerk/' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  sendwerk-x86_64-unknown-linux-musl
```

[Source code](https://github.com/sebastianhochreiter/sendwerk) ·
[Security policy](SECURITY.md) ·
[CI results](https://github.com/sebastianhochreiter/sendwerk/actions) ·
[SBOM](https://github.com/sebastianhochreiter/sendwerk/releases/latest/download/sendwerk-sbom.cdx.json)

## What we protect, and what we don't

- Encrypted transfers cannot be virus scanned, previewed, zipped or sent by
  Sendwerk's mail. You can switch encryption off per transfer, and the server
  then sees the files.
- Sizes, timestamps and file counts remain visible to the server.
- The encryption code is delivered by your server. A compromised server could
  tamper with it.
- Anyone with the full link can open the files. Lose the link and they are gone.
- Sendwerk has not yet had an independent security audit, and it has not reached
  version 1.0.

## Guest vouchers

An account holder can hand out a limited upload link without giving away an
account. On `/my`, "Guest vouchers" creates a link with a label, an expiry of at
most 90 days and at most 20 uploads. The guest opens the link, needs neither
the instance access code nor an account, and every transfer they create belongs
to the issuing account. Each new transfer spends one use; an exhausted, expired
or revoked voucher stops the next transfer. The issuer can revoke it at any
time from `/my`; the link then returns 404 and already created transfers finish
on their own. Vouchers work with the normal upload page and with browser
encryption. The token is a capability key, so treat the link like a password.

## Who this is for

Universities, associations, law firms and public bodies that have to hand files
to people outside their own network and must be able to say where those files
are. The receiver needs nothing but a browser.

Who it is not for: anyone who wants a collaboration suite. There are no folders,
no calendars, no editing, no search over content. If you want a platform, take
Nextcloud. If you want to send 40 GB today and be able to explain afterwards what
happened to it, this is the smaller tool.

It pays off from about the point where the transfer is someone's job: a
department that exchanges exam papers with 300 students, a firm that sends case
files, an association that collects grant documents. For two people sending a
photo, WeTransfer is the better answer and we do not pretend otherwise.

## Status

<!-- release:start -->
[Sendwerk 0.9.4](CHANGELOG.md#094-2026-12-19) — Browser download verification on plain links actually has the SHA-256 helper.
<!-- release:end -->

See the [deployment and upgrade notes](DEPLOY.md).
See [release automation](deploy/APPSTORES.md#release-automation) for packaging and downstream updates.

- upload in chunks with resume after a broken connection, streamed download,
  ZIP of a whole transfer
- end-to-end encryption in the browser, on by default: AES-256-GCM per chunk,
  the key lives only in the link's `#` fragment, the server stores ciphertext
- accounts (Argon2id), sessions, `/my` panel, `/admin` with quotas per account,
  blocking and an event log
- guest vouchers: limited upload links with a label, expiry and use limit, owned
  and revocable from `/my`
- link by mail, per recipient, in the language the sender used, through your own
  SMTP server; a notice when someone downloads, a reminder one day before expiry
- expiry and download limits, enforced on read and swept in the background
- storage on disk or in any S3 compatible bucket (Garage, MinIO, Hetzner, R2,
  Bunny, AWS), SigV4, path style
- German and English interface, newsletter signup with double opt-in
- AGPL-3.0-or-later, one commercial licence alongside

A link can also be more than a link:

- a password in front of it (Argon2; the cookie opens that one link only)
- a one-time code by mail instead of a link: bind the transfer to one address
  (`code_email` plus an optional neutral `reference`, for example a claim
  number). Only that address gets an 8-digit code, valid 15 minutes, single
  use, five attempts, then the transfer locks until a new code is requested.
  The recipient enters address and code under `/code`, no link, file name or
  description travels in that mail. Every download and failed attempt is in the
  event log.
- a line of text from the sender, shown above the files
- a gallery: pictures as a masonry wall with a lightbox, so a click shows the
  photograph instead of a new tab. Tick what belongs together and the archive
  contains only that; a look is not a download and does not move the counter.
- folders: take a whole directory and the structure comes along, on the page as
  group headings and in the archive as folders.
- a mail to the sender on the first download, once, with the file names and how
  many of the allowed downloads are used
- file integrity: the upload client sends a SHA-256 per file, the server hashes the
  stored bytes before the link exists, and a mismatch closes the transfer with
  `422 digest_mismatch`. Downloads carry `X-Sendwerk-SHA256`; the browser checks
  the hash before saving a single file or an encrypted download. For encrypted
  transfers the digest covers the ciphertext, while AES-GCM authenticates the
  plaintext.
- a virus scan before the link exists: point `SENDWERK_CLAMAV_ADDR` at a clamd,
  every completed upload is scanned, a hit closes the transfer. The protocol is
  spoken directly, so there is no C library and no daemon in the image. While a
  scanner is configured, encrypted uploads are refused by default because the
  scanner cannot see ciphertext; set `SENDWERK_ALLOW_UNSCANNED_ENCRYPTED=1` only
  when you explicitly accept unscanned files.
- the name, colour, logo and footer of your own brand, in four variables.

Single sign on:

- OIDC, the authorisation code flow with PKCE, written in the crate instead of
  pulled in. Set `SENDWERK_OIDC_ISSUER`, `SENDWERK_OIDC_CLIENT_ID` and, for a
  confidential client, the secret. `SENDWERK_OIDC_ALLOWED_DOMAINS` keeps it to
  the universities you mean, `SENDWERK_OIDC_ADMIN_DOMAINS` makes their staff
  admins on first sign in. An address the provider calls unverified is refused.
- webhooks for n8n and Zapier: one signed POST per event.
- an OpenAPI description under `/openapi.json`, shipped inside the binary.
- `/abuse` with `SENDWERK_ABUSE_EMAIL`, and `install.sh --check-mail` which reads
  the zone of your sending domain and names what is missing.

Verifiable handover and CLI:

- **Signed handover receipt (Ed25519).** On completion the instance signs a JSON
  receipt with transfer id, every file with size and SHA-256, recipient count,
  profile and the actual completion-time scan result, without email addresses.
  `GET /t/{id}/receipt.json` and `/verify/{id}` require link authorization;
  `sendwerk-cli verify-receipt <file> --public-key HEX` checks the signature
  against an independently trusted instance key.
- **Audit export.** Every creation, completion, download and revocation lands in
  a per-transfer audit trail. `GET /my/{id}/audit.csv` (or `?format=json`), the
  owner page and `/admin/audit.csv` export it; download-start events identify
  the authorized actor, file and time (Europe/Vienna and UTC), not proof of delivery.
- **Per-recipient links.** Every recipient gets an own token (`/t/{id}?g=...`),
  which can be revoked and limited separately, with counters and audit lines.
  The recipient mails carry the individual link.
- **API keys with scopes.** `/my` creates long lived keys (`swk_...`, stored as
  SHA-256 only, shown once) with scopes `transfer:create`, `transfer:write`,
  `transfer:read`, `transfer:delete`, `audit:read`, `admin`; used as
  `Authorization: Bearer`.
- **SAML 2.0 SSO** as a Service Provider (`SENDWERK_SAML_IDP_METADATA`, SP
  metadata under `/auth/saml/metadata`, ACS `/auth/saml/acs`). LDAP/AD is covered
  through an OIDC broker (for example Keycloak), not by a native LDAP client.
  The standard server includes SAML. For a smaller source build use
  `cargo build --release --locked -p sendwerk-api --no-default-features`.
  SAML requires HTTPS and does not auto-link existing accounts by email.
  For Keycloak enable signed documents, signed assertions, Include AuthnStatement,
  POST binding, and an email NameID or email attribute; configure the explicit
  IdP entity ID when importing namespaced or multi-entity metadata.
  Interoperability is checked in CI against Keycloak 26.8.2; a manual harness
  (`tests/e2e/saml_authentik.js`) checks Authentik: sign-in, replay, wrong
  audience, expired assertion and tampered signature.
- **Operating profiles** `scan-first`, `e2ee-first`, `standard` via
  `SENDWERK_PROFILE` (also reported by `/status`), so the scan/encryption trade
  is a named decision instead of env side effects.
- **CLI.** `sendwerk-cli` (upload with `--parallel`, resume via
  `--resume`, download with Range resume and SHA-256 check, JSON output,
  `verify-receipt`).
- **Parallel upload and resumable encrypted download.** The browser uploads with
  three bounded workers; encrypted downloads fetch chunks with Range and retry
  from the last received byte. A benchmark harness lives under
  `scripts/benchmark.py`.

Not there yet, and not pretending to be:

- a native LDAP/AD client (use an OIDC broker), multi tenancy, deduplication
- packages beyond the container image and the one-line installer

## Asking for files

Sending is one direction. The other is asking: you need a signed contract, three
photos, a CSV export, and you need them until Friday.

`/requests/new` creates such a request. You get a link, and you can have it sent
to one or more addresses. Whoever opens it sees who is asking, what is wanted and
until when, and uploads without an account. Everything that arrives is a normal
transfer in your account, with the same expiry, download counter and ZIP.

What can be set per request:

- a title and a message that the other person reads first
- a deadline between 1 and 90 days
- at most how many files, and the smallest and largest size per file
- a ceiling over the whole request, so a shared link cannot fill the disk
- only certain extensions, or everything except certain extensions
- whether you want to look at a file in the browser before downloading it
- how often what arrived may be downloaded
- a password, so the link alone is not enough
- a reminder to the recipient some days before the deadline
- a mail to you when files arrive

When the deadline passes, the request closes itself and both sides are told once.
Uploads are checked against the rules before the first byte is stored, so a wrong
type is refused with a sentence and not discovered after 200 MB.

Because the page needs no account, the size ceiling matters: a request without one
falls back to `SENDWERK_REQUEST_MAX_BYTES` (5 GB by default), and every network
block may start 20 uploads and move 2 GB per hour. Abandoned uploads lose their
chunks after `SENDWERK_DRAFT_HOURS` (48 by default) instead of sitting there until
the deadline.

## Why another one

The three things it does differently from FileSender 3.16, which is the project
this follows in behaviour and API:

**A premature completion is not a dead end.** When a client calls `complete`
while a chunk is still missing, FileSender 3.16 answers 500 and leaves the
transfer in `uploading` forever. Sendwerk answers 409 with `pending_files` and
keeps the transfer uploadable, so the next attempt after the missing PUT works.

**A chunk of the wrong length is refused before it is stored.** The grid knows
how many bytes chunk `i` carries. A body that does not match is answered with 400
and never reaches the volume.

**Expiry is applied on read.** A transfer that ran out answers 410 even if the
sweep has not run yet, so the answer does not depend on cron timing.

Downloads share a budget of four speculative chunks. When all four slots are
busy, other clients can still request the next chunk they need. Each active
stream also uses memory for its current chunk and network buffers.

## One language

The server is one Rust binary: four crates, no `build.rs`, no C file, no
JavaScript runtime next to it, no PHP. The page it serves is HTML, CSS and plain
JavaScript without a framework, a bundler or a package manager, because that is
what a browser speaks; nothing in the build needs Node. The one C part of the
build is `ring`, which `rustls` uses for TLS. It is compiled once while building
and does not run as a separate process or service.

## Where it runs

Two things decide it: a process that keeps running, and one writable directory
that survives a restart. Everything else is a port and environment variables.

Works today, no container:

- any Linux VPS with systemd: Hetzner Cloud, DigitalOcean Droplet, AWS EC2,
  Contabo, Netcup, IONOS, Scaleway, OVH. Copy the static binary, one unit file,
  done. This is what `DEPLOY.md` walks through.

Works with the container image (`docker-compose.yml`, one volume):

- PikaPods, Elestio, Fly.io, Railway, Render, Kubernetes, Docker on any host.
- AWS ECS: EFS for the data directory, or EBS on a standalone task. Fargate's own
  disk is ephemeral.
- Elestio and the platforms listed there attach volumes on Lightsail, DigitalOcean,
  Scaleway, Vultr, Linode, Hetzner and OVH.

Does not work as it stands:

- DigitalOcean App Platform: the local filesystem is ephemeral, and only Spaces
  and managed databases persist. The redb file would be gone on every deploy. With
  chunks in Spaces and the database still on disk, it is still not enough.
- Shared hosting with PHP, and serverless like Lambda or Cloud Functions: this is
  a long-running server with a background sweep, not a request handler.
- 32-bit ARM boards. On Raspberry Pi 4 and 5 use the 64-bit OS and the native installer.

Either way the volume holds one file, the redb database, plus the chunks when
they are not in a bucket. With `SENDWERK_S3_*` set, the volume only carries the
database, which is a few megabytes.

## Install

On a fresh Debian or Ubuntu server with systemd, one line:

```bash
curl -fsSL https://raw.githubusercontent.com/sebastianhochreiter/sendwerk/main/install.sh | sudo bash
```

It checks the machine, downloads the release binary for x86_64 or aarch64,
verifies its checksum, asks for a hostname and a mail address once, sets up the
service, nginx and a certificate, and prints the address and the access code at
the end. Running it again upgrades and keeps the data; `--uninstall` removes the
program and keeps the data; `--check` only prints what it would do.

If `curl` is missing, `apt-get install -y curl` once, or use `wget -qO- <url> | sudo bash`.

If you would rather read it before running it, which is the right instinct:

```bash
curl -fsSL -O https://raw.githubusercontent.com/sebastianhochreiter/sendwerk/main/install.sh
less install.sh && sudo bash install.sh
```

On Runtipi, add this store in Settings, then App stores, and install Sendwerk
from there:

```
https://github.com/sebastianhochreiter/sendwerk-appstore
```

## Build from source

On Debian or Ubuntu, install the musl target and build tools as described in
[DEPLOY.md](DEPLOY.md#1-build). The resulting binary is statically linked.

```bash
cargo build --release --locked --target x86_64-unknown-linux-musl
install -m 755 target/x86_64-unknown-linux-musl/release/sendwerk /opt/sendwerk/sendwerk
```

Then a systemd unit, an environment file and a reverse proxy. `DEPLOY.md` has the
whole path with the unit, the nginx snippet for a path prefix and the checklist
for going live. `deploy/` holds both files ready to copy.

```bash
cp deploy/sendwerk.service /etc/systemd/system/
cp .env.example /etc/sendwerk/sendwerk.env    # then edit it, mode 600
systemctl enable --now sendwerk
```

### Try it in two minutes

No service, no proxy, no account on a throwaway port:

```bash
SENDWERK_ADDR=127.0.0.1:8080 SENDWERK_STORAGE=./data/chunks \
  ./target/x86_64-unknown-linux-musl/release/sendwerk
```

Open <http://127.0.0.1:8080/>, pick a file, copy the link. `curl -s
127.0.0.1:8080/status` answers when it is up. Nothing is written outside
`./data`.

### First run, and who is the administrator

There is no installer and no wizard, which means the first account has to be
made on purpose:

0. On a platform that starts the container for you, set nothing else: signing in
   is required unless `SENDWERK_AUTH_REQUIRED=0` says otherwise, and the first
   start generates an access code, keeps it in `access-code.txt` next to the
   database and prints it once. Read it from the container log.
1. Before the first start, put your own address in `SENDWERK_ADMIN_EMAILS`.
2. Open the page. If `SENDWERK_ACCESS_CODE` is set, enter it once.
3. Register with that address. The account that matches `SENDWERK_ADMIN_EMAILS`
   sees `/admin` and can set the quota of every other account there.
4. Hand out the access code, not accounts. Registration needs the same code, so
   an instance with a code does not create accounts for whoever finds
   `/register`.

With `SENDWERK_AUTH_REQUIRED=0` and without `SENDWERK_ACCESS_CODE`, anyone who
reaches the port can create an account, and an account without a quota can fill
the disk. That is the one setting to check before the service is reachable from
the internet, which is why the default is the other way round.

### Requirements

Rust 1.89 or newer to build (edition 2024 alone needs 1.85, the dependency tree
raises it to 1.89). CI checks compatibility with 1.89.0 and tests with 1.100.1. Linux x86_64 and aarch64 are what the
releases are built and tested for. The release binary is static, so the target
host needs no C library, no Rust and no package manager.

## Configuration

Everything comes from the environment. Sign in is required by default; with
`SENDWERK_AUTH_REQUIRED=0` the instance is open to anyone who can reach it, which
is fine for a test on 127.0.0.1 and wrong for the internet.

| variable | default | meaning |
| --- | --- | --- |
| `SENDWERK_ADDR` | `127.0.0.1:8080` | listen address |
| `SENDWERK_STORAGE` | `data/chunks` | chunk directory, when no S3 is set |
| `SENDWERK_DB` | `data/transfers.db` | the redb file: transfers, accounts, sessions, events |
| `SENDWERK_CHUNK_SIZE` | `5242880` | chunk size in bytes, must fit the proxy body limit |
| `SENDWERK_SWEEP_SECONDS` | `300` | interval of the housekeeping pass |
| `SENDWERK_RETENTION_DAYS` | `30` | days a finished transfer's row is kept after it expired, `0` keeps it |
| `SENDWERK_TRUST_PROXY` | trusted | forwarding headers (`X-Real-IP`, `X-Forwarded-For`) are believed only from a loopback or private address, which is where a proxy sits; `0` ignores them always |
| `SENDWERK_READ_SLOTS` | `8` | concurrent storage reads across downloads, independent of the prefetch budget |
| `SENDWERK_SHUTDOWN_GRACE` | `20` | seconds a stop may take to finish open connections before the process leaves |
| `SENDWERK_BASE_URL` | unset | public address with prefix, used for links in mail and on the newsletter pages |
| `SENDWERK_AUTH_REQUIRED` | unset | sign in mandatory for uploads |
| `SENDWERK_ACCESS_CODE` | unset | shared code instead of, or before, an account |
| `SENDWERK_ADMIN_EMAILS` | unset | comma separated, these accounts see `/admin` |
| `SENDWERK_SMTP_HOST` `_PORT` `_USER` `_PASS` `_FROM` `_FROM_NAME` | unset | mail, without them nothing is sent |
| `SENDWERK_S3_BUCKET` `_ENDPOINT` `_ACCESS_KEY` `_SECRET_KEY` `_REGION` `_PREFIX` | unset | chunks go to the bucket instead of the disk |
| `SENDWERK_CLAMAV_ADDR` | unset | clamd TCP address, for example `127.0.0.1:3310`; enables scanning before a link exists and disables encrypted uploads unless allowed below |
| `SENDWERK_ALLOW_UNSCANNED_ENCRYPTED` | unset | `1` allows browser-encrypted transfers while a scanner is configured; those files are not scanned |
| `SENDWERK_NEWS_ORIGINS` | the GitHub Pages origin | allowed origins for the newsletter form |
| `SENDWERK_PROFILE` | from scanner | `scan-first`, `e2ee-first` or `standard`; scan-first refuses encrypted uploads, e2ee-first ignores the scanner |
| `SENDWERK_OIDC_ISSUER` | unset | OIDC issuer, login page offers the button |
| `SENDWERK_SAML_IDP_METADATA` | unset | path to IdP metadata XML (or the XML itself); fixes the entity id unless `SENDWERK_SAML_IDP_ENTITY_ID` is set |
| `SENDWERK_SAML_ENTITY_ID` `SENDWERK_SAML_ACS_URL` | derived from `SENDWERK_BASE_URL` | SP entity id and ACS URL for `/auth/saml/metadata` |
| `SENDWERK_SAML_ALLOWED_DOMAINS` `SENDWERK_SAML_ADMIN_DOMAINS` | unset | comma separated mail domains allowed to sign in / become admin |

## Security

The model in one paragraph: files are reachable by link, not by account, so the
link is the secret. Uploads are gated by `SENDWERK_AUTH_REQUIRED` or
`SENDWERK_ACCESS_CODE`. Passwords are Argon2id. Session tokens are 32 random
bytes in an HttpOnly, SameSite=Lax cookie with `Secure` behind TLS, and only
their SHA-256 hash is stored. Sign in is throttled per network block, ten
attempts per fifteen minutes, not per address, because an address with rotating
IPv6 privacy extensions would never reach a per-address limit. Downloads and
archives are streamed with a bounded number of chunks in memory.

Further rules that hold on every instance:

- A transfer takes chunks only while it is uploading. Once it is available,
  closed or expired its bytes are final, so a chunk cannot be swapped in after
  the scan or after the link went out.
- Checking a download limit and counting the download happen in one database
  transaction, as does recording a chunk, so parallel requests cannot overrun
  the limit or lose each other's updates.
- The preview of a file obeys expiry and the download limit like a download.
  SVG is never shown inline.
- Every answer carries `X-Frame-Options: DENY`, `X-Content-Type-Options`,
  `Referrer-Policy: no-referrer` and a default of `Cache-Control: no-store`.
  HTML pages use a fresh nonce for scripts and styles. Password hashing and
  verification run outside the HTTP worker threads, two jobs at a time.
- The access code is entered through a form (`POST /access`), is compared in
  constant time, and the cookie holds a digest of it, never the code. A code in
  the address (`/?code=`) is still accepted for old bookmarks and scripts, and
  is removed from the URL at once. Guessing it is throttled like a sign in.
- Link passwords, newsletter requests and sign ins are throttled per network
  block. An unknown address takes as long to refuse as a known one.
- With `SENDWERK_TRUST_PROXY=0` the limits use the address of the connection
  instead of the forwarding headers.
- Uploads that arrive through a request link are scanned like any other.
- An existing account is taken over by an OIDC sign in only when the provider
  calls the address verified, unless that identity has signed in before.

Known limits, stated plainly: a transfer's metadata is rewritten as one row per
chunk, so very large files cost more per chunk than small ones; a download is
counted when it starts, so resuming with a `Range` request counts again; and
`SENDWERK_READ_SLOTS` limits concurrent reads, not total process memory.

End-to-end encryption in the browser is on by default on an instance without a
virus scanner: the box "Encrypt in the browser" is ticked, and the browser
encrypts every chunk and the file names with AES-256-GCM under a random 256-bit
key before they leave it. On an instance with `SENDWERK_CLAMAV_ADDR` set, the
safe default is scan-first: browser encryption is off and encrypted API requests
are refused unless `SENDWERK_ALLOW_UNSCANNED_ENCRYPTED=1` is set. The scanner
needs plaintext; an encrypted transfer bypasses it. AES-256-GCM is
currently considered quantum-resistant: Grover's algorithm halves the effective
key to 128 bits, which remains out of reach. A fresh 96-bit IV
per chunk, the transfer id, file id, chunk position and total chunk count in the
authenticated data, so the server cannot reorder, truncate or swap chunks
unnoticed. The key is in the part of the link after `#`, which no server
receives, so even an operator who reads the disk sees only ciphertext. The meta
the server needs stays visible: sizes, times, number of files and downloads.

The price is stated, not hidden: an encrypted transfer is not mailed (the mail
would lack the key), cannot use the mailed access code, is not virus scanned
(ciphertext cannot be), has no preview, QR code or ZIP, and is lost for good if
the link is lost. Untick the box for those; then the server sees the files.
Whoever has the full link can open it, so share it over a channel you trust.
Over REST the flag is `encrypted: true`; there the default stays false so
existing integrations keep working.

What this does not give you: encryption at rest for ordinary transfers, or
protection against an operator who reads the disk when a transfer is not
encrypted. If that is the requirement, say so before deploying.

Report a vulnerability privately via GitHub or to info@sendwerk.eu. See
`SECURITY.md`. Please do not open a public issue.

## Numbers, with their method

The [0.9.1 release](https://github.com/sebastianhochreiter/sendwerk/releases/tag/v0.9.1)
built a 4,461,640-byte (4.25 MiB) static x86_64 musl binary. All 196 Rust
tests and 14 end-to-end flows passed. Both x86_64 and aarch64 are tested.

To reproduce the Linux download benchmark, run:

```bash
python3 tests/e2e/download_bench.py target/x86_64-unknown-linux-musl/release/sendwerk
```

With eight clients, server peak RSS was 19,524 KiB, compared with 26,168 KiB
[in the baseline](https://github.com/sebastianhochreiter/sendwerk/actions/runs/50482180510).
The test uses 24 MiB per client, 2 MiB chunks, four read slots, local disk and
loopback. RSS covers the whole server process, including upload. These runs
used different CI hosts. They are not sizing guidance for production or S3.

## Licence

AGPL-3.0-or-later. Run it, change it, pass it on. If you offer it to other people
over a network, section 13 asks you to offer them the source of the version you
run, including your changes. That keeps a hosted fork open instead of turning it
into a closed product. A commercial licence is available if the AGPL does not
fit.

Contributions need the CLA in `CLA.md`, because dual licensing only works while
one party holds the rights to the whole code base.

### Minimal Linux binary

Release assets `sendwerk-minimal-x86_64-unknown-linux-musl` and
`sendwerk-minimal-aarch64-unknown-linux-musl` omit optional SAML support; the
standard binaries and container retain it. Both variants are statically linked,
smoke-tested, checksummed and signed. Use the same Sigstore verification procedure
as for the standard binary. The standard installer selects the standard binary.
For offline receipt verification, obtain the trusted `receipt_public_key` from
`/status` through an independently trusted operator channel, then use
`sendwerk-cli verify-receipt receipt.json --public-key HEX`.
Receipts record the completion-time scan only and omit email addresses; recipient
identities remain in owner-only audit data. A download-start event is not proof
that the recipient received every byte.
