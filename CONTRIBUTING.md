# Contributing

Thanks for taking a look. This project is small on purpose, so the rules are
short.

## Before you write code

Open an issue and say what you want to change and why. For anything larger than
a typo or a test, wait for an answer first. That avoids two people building the
same thing in opposite directions.

## The shape of the project

- `crates/sendwerk-core` holds the domain: transfers, files, chunks, digests.
  It has no HTTP, no storage, no database.
- `crates/sendwerk-storage` is the chunk store trait plus the filesystem and S3
  implementations.
- `crates/sendwerk-db` is the embedded store for transfers, accounts and events.
- `crates/sendwerk-api` is the HTTP layer: routes, pages, mail, housekeeping.

Keep it that way. A feature that needs SQL in `core` belongs in `api` or `db`.

## Checks

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all
cargo test --target x86_64-unknown-linux-musl   # the target that ships
cargo deny check                                 # vulnerabilities and licences
tests/e2e/run.sh                                 # real HTTP, real signatures
```

All of them run in CI. A pull request with a red check is not reviewed.

`tests/e2e/run.sh` starts real instances and talks to them over HTTP: a password
on a link, a gallery that must not count as a download, an EICAR file against a
fake clamd, an OIDC provider that signs with a throwaway RSA key, a webhook whose
signature is recomputed. It takes about a minute and it has caught things the
unit tests could not see, including a closed transfer that still served files.
The `size` job fails the build when the binary grows past 5 MiB, because that
budget is the promise the small pods rely on.

The musl target matters: that is the binary an operator runs, and a test that
passes on glibc proves nothing about it. `deny.toml` lists the licences we can
ship under; a dependency outside that list fails on purpose.

## Commits

One thought per commit, a sentence in the imperative mood, no tool signatures,
no generated-by trailers. Write it as if a person will read it in two years,
because that person is you.

## Tests

A change to behaviour needs a test that fails without it. Upload, complete and
download paths have end to end tests in `crates/sendwerk-api/tests`; use them as
the pattern.

To measure the same workspace line coverage as CI, install `cargo-llvm-cov`
and the `llvm-tools-preview` Rust component, then run:

```bash
cargo llvm-cov --workspace --all-targets --locked
```

The CI floor is 90%. Prefer observable results, failure cases and security
invariants over assertions that only execute a line. Keep new integration tests
and large test fixtures under `tests/` so their own lines do not inflate the
application coverage report. Local protocol fixtures bind to loopback and do
not require a real SMTP relay, identity provider, or object-storage account.

## Licensing

Sendwerk is licensed under AGPL-3.0-or-later. Before a change is merged you sign
`CLA.md`, which lets the maintainer keep offering commercial licences next to the
AGPL. Without that, the project could never be dual licensed again once your code
is in it. The CLA does not take your copyright away, and you can still use your
own contribution anywhere.
