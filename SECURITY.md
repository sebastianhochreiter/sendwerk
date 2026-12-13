# Security policy

## Reporting

Please do not open a public issue for a vulnerability. Use GitHub's private
vulnerability reporting on this repository, or write to
info@sebastianhochreiter.eu with the subject line `Sendwerk security`.

Include what you did, what happened, and what you expected. A proof of concept
helps. We will confirm receipt within three working days and tell you how the
report will be handled.

## Supported versions

Only the current `main` branch receives fixes. There are no maintained release
branches yet.

## What belongs in scope

- the server binary in `crates/`
- the HTTP API and the pages it serves
- the S3 signing code
- the password hashing and session handling

## What is out of scope

- misconfigured deployments, for example an instance without TLS or with the
  access code published
- denial of service through sheer volume
- reports from automated scanners without a plausible path to impact

## For operators

Sendwerk keeps secrets in the environment, never in the repository. A
deployment needs at least `SENDWERK_ACCESS_CODE`, the SMTP credentials and the
S3 credentials set outside of version control, in a file readable only by the
service user. Rotate any credential that ever appeared in a commit, a log or a
screenshot.

## How fast we answer

Receipt within three working days. A critical issue (remote code execution, a
way past the password gate, a bypass of the storage boundary) gets a fix within
seven days. Everything else acknowledged gets a fix within 60 days, or an
explanation of why it will not be fixed and what the workaround is.

These are commitments, not estimates. If we miss one, say so in the same thread
and we will say what happened.
