# Changelog

Newest first. This file starts with the work that led up to the first public
state, because there were no releases before it.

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
