# OpenSSF Best Practices, Stufe Passing, Projekt 18119

Je Kriterium: Status, den du anklickst, und der Text für das Begründungsfeld.
Alles, was hier steht, ist im Repo nachprüfbar; wo wir etwas nicht erfüllen,
steht das dabei und nicht eine Ausrede.

Basis-URL für Belege: https://github.com/sebastianhochreiter/sendwerk

## General (Projektprofil)

- **name**: Sendwerk
- **description**: Self-hosted file transfer in a single 4.5 MB Rust binary. Links expire, transfers can be password protected, scanned for malware and notified on download. No database server, no PHP, no external queue.
- **homepage**: https://sebastianhochreiter.github.io/sendwerk/
- **repo**: https://github.com/sebastianhochreiter/sendwerk
- **license**: AGPL-3.0-or-later
- **languages**: Rust

## Basics

| Kriterium | Status | Begründung |
|---|---|---|
| description_good | Met | The README states in its first paragraph what the project does, who it is for and what it deliberately does not need: a single binary, no database server, no PHP. The same text is the first section of the landing page at https://sebastianhochreiter.github.io/sendwerk/ . |
| interact | Met | Bug reports, questions and feature requests go to the issue tracker at https://github.com/sebastianhochreiter/sendwerk/issues ; the README and CONTRIBUTING name it. The demo instance at https://files.sebastianhochreiter.at/sendwerk-demo/ lets anyone try the software before opening an issue. |
| contribution | Met | CONTRIBUTING.md describes the route from fork to pull request, the checks a change has to pass, and the CLA. |
| contribution_requirements | Met | CONTRIBUTING.md lists the requirements: `cargo fmt`, `cargo clippy -- -D warnings`, `cargo test`, and a note in the changelog. CLA.md states the licence terms for contributions. |
| floss_license | Met | AGPL-3.0-or-later, a FLOSS licence approved by both OSI and FSF. |
| floss_license_osi | Met | AGPL-3.0 is on the OSI approved list. The identifier is in Cargo.toml and in the README badge. |
| license_location | Met | LICENSE holds the full AGPL text; NOTICE names the copyright holder. Both sit in the repository root. |
| documentation_basics | Met | README plus DEPLOY.md cover install, configuration, the environment variables and the API. |
| documentation_interface | Met | The HTTP interface is documented as OpenAPI at /openapi.json, which the binary serves itself, and in DEPLOY.md. The file requests and the transfer API are described there field by field. |
| sites_https | Met | Landing page (GitHub Pages), repository, demo and documentation are all served over HTTPS only. |
| discussion | Met | GitHub issues serve as the discussion channel; the README points there. There is no separate mailing list, and none is needed to reach the maintainer. |
| english | Met | The documentation, the source comments, the commit messages and the user interface are in English. German exists as a second language under /de/. |
| maintained | Met | Commits within the last week, releases up to v0.6.1, dependabot active, CI on every push. |
| repo_public | Met | The repository is public and readable without an account. |
| repo_track | Met | Git history with meaningful commit messages; every change goes through a pull request. |
| repo_interim | Met | Work happens in branches and pull requests, not as a single commit per release. |
| repo_distributed | Met | Git, distributed by design. |
| version_unique | Met | Every release is a unique identifier: v0.1.0 through v0.6.1, each tagged. |
| version_semver | Met | Semantic versioning, 0.x with the usual reading: breaking changes bump the minor until 1.0. |
| version_tags | Met | Annotated git tags on every release, see https://github.com/sebastianhochreiter/sendwerk/tags |
| release_notes | Met | CHANGELOG.md lists each version with what changed; GitHub releases carry the same text. |
| release_notes_vulns | Met | The changelog states security fixes explicitly. To date there are none, and the release notes say so rather than staying silent. |

## Change control

| Kriterium | Status | Begründung |
|---|---|---|
| report_process | Met | CONTRIBUTING.md and the issue templates describe how to report a bug: what to include, where it goes. |
| report_tracker | Met | GitHub issues, https://github.com/sebastianhochreiter/sendwerk/issues |
| report_responses | Met | Committed in CONTRIBUTING.md: an initial response within two weeks, usually within days. |
| enhancement_responses | Met | Feature requests are answered with a decision, not left open: built, declined with a reason, or parked. |
| report_archive | Met | Public archive of reports and answers: https://github.com/sebastianhochreiter/sendwerk/issues?q=is%3Aissue . Published advisories: https://github.com/sebastianhochreiter/sendwerk/security/advisories . Nothing is deleted, issues are closed with a comment. |
| vulnerability_report_process | Met | The process is published on the project site: https://sebastianhochreiter.github.io/sendwerk/security.html (also in SECURITY.md). |
| vulnerability_report_private | Met | Private reports go through https://github.com/sebastianhochreiter/sendwerk/security/advisories/new , which is enabled on the repository and documented at https://sebastianhochreiter.github.io/sendwerk/security.html . |
| vulnerability_report_response | Met | Three working days to confirm receipt, seven for a critical fix, 60 for the rest, stated at https://sebastianhochreiter.github.io/sendwerk/security.html . |

## Quality

| Kriterium | Status | Begründung |
|---|---|---|
| build | Met | `cargo build --release` builds the service from a clean checkout; DEPLOY.md documents the toolchain and the musl target. |
| build_common_tools | Met | Cargo, the standard Rust toolchain, nothing proprietary. |
| build_floss_tools | Met | The whole toolchain is FLOSS. |
| test | Met | 110 tests: unit tests per crate plus integration tests against the running HTTP API, run on every push. |
| test_invocation | Met | `cargo test` is the documented and only invocation; DEPLOY.md and CONTRIBUTING.md name it. |
| test_most | Met | The core is covered: storage, database, chunking, ranges, password gate, request rules, error mapping. Line coverage is measured in CI at about 48 percent; the end-to-end runs exercise the binary from outside and do not count towards that number, so the figure understates what is actually tested. |
| test_continuous_integration | Met | .github/workflows/checks.yml runs test, musl, msrv, e2e, size, audit and licences on every push and pull request, as required status checks. |
| test_policy | Met | CONTRIBUTING.md requires a test for new behaviour; a pull request without one is not merged. |
| tests_are_added | Met | Recent pull requests show tests arriving with the change, for example the template helper fix with its two regression tests. |
| tests_documented_added | Met | CHANGELOG.md notes tests where they matter, and CONTRIBUTING.md names the expectation. |
| warnings | Met | The compiler warnings are on by default in Rust; CI treats warnings as errors. |
| warnings_fixed | Met | Zero warnings at the time of writing, because the build fails otherwise. |
| warnings_strict | Met | `cargo clippy --all-targets -- -D warnings` is a required CI job: any warning fails the build. |

## Security

| Kriterium | Status | Begründung |
|---|---|---|
| know_secure_design | Met | The maintainers can explain the design decisions that matter here: all file access goes through token to id to stored path, never through a user supplied path; tokens are compared in constant time; passwords are hashed with Argon2id; the scanner runs before a link is issued; upload limits are per network, not per address, so a single address cannot exhaust a subnet. |
| know_common_errors | Met | The team knows the classes this kind of service falls into: path traversal, token guessing, unbounded uploads, decompression bombs, SSRF through webhook targets, open redirects, and the confusion of "authenticated" with "authorised". Each has a countermeasure in the code. |
| crypto_published | Met | No invented cryptography. TLS via rustls, signatures via ring, password hashing via Argon2id, digests via SHA-256, all published algorithms. |
| crypto_call | Met | The project calls proven libraries instead of implementing primitives; ring provides the primitives, rustls the protocol. |
| crypto_floss | Met | All of them are FLOSS and written in Rust or C with a long review history. |
| crypto_keylength | Met | 256-bit symmetric keys, RSA-2048 or larger for OIDC token signatures, Argon2id defaults for passwords. |
| crypto_working | Met | No broken cryptographic algorithm is used anywhere. |
| crypto_weaknesses | Met | No MD4, MD5, SHA-1 or DES; no ECB mode; no static IVs. |
| crypto_pfs | Met | TLS 1.2 and 1.3 only, with ephemeral key exchange, so a later compromise of the key does not decrypt recorded traffic. |
| crypto_password_storage | Met | Passwords are stored as Argon2id hashes with a per-password salt, never in plaintext and never with a fast hash. |
| crypto_random | Met | Random values come from the operating system through ring and getrandom; no `rand::thread_rng` for tokens. |
| delivery_mitm | Met | Source, releases, container image and documentation are fetched over HTTPS; install.sh refuses a download it cannot verify. |
| delivery_unsigned | Met | Release assets carry a SHA-256 checksum and, since v0.5.x, a keyless sigstore signature over the binary, so a download can be verified against the workflow identity that built it. |
| vulnerabilities_fixed_60_days | Met | No known vulnerability is open. SECURITY.md commits to fixing an acknowledged issue within 60 days. |
| vulnerabilities_critical_fixed | Met | SECURITY.md commits to a fix for critical issues within seven days, ahead of any other work. |
| no_leaked_credentials | Met | Secret scanning and push protection are enabled on the repository; credentials live in files outside version control and are never in test fixtures. |
| static_analysis | Met | Clippy runs on every push and pull request with warnings as errors, plus `cargo deny` for advisories and licences. |
| static_analysis_common_vulnerabilities | Met | Clippy with `-D warnings` covers the classes that exist in this code: unhandled errors, integer overflow in size arithmetic, unbounded reads, and misuse of the HTTP layer. `cargo audit` covers known vulnerable dependencies. |
| static_analysis_fixed | Met | Findings are fixed rather than ignored, and the build fails on any new warning, so a finding cannot simply stay. |
| static_analysis_often | Met | On every push and every pull request, and again weekly through the scheduled dependency and scorecard runs. |
| dynamic_analysis | Met | The end-to-end suite runs the built binary and drives it over HTTP: upload, chunk, range request, password gate, download limit, requests, webhooks. |
| dynamic_analysis_unsafe | N/A | There is no memory-unsafe code to exercise: the service is Rust with no `unsafe` block in our own crates. |
| dynamic_analysis_enable_assertions | Met | Tests run in debug configuration by default, so overflow checks and debug assertions are active. |
| dynamic_analysis_fixed | N/A | Same reason: no unsafe memory handling, so there is nothing of that class to detect. |
