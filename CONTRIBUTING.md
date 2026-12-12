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
```

All three run in CI. A pull request with a red check is not reviewed.

## Commits

One thought per commit, a sentence in the imperative mood, no tool signatures,
no generated-by trailers. Write it as if a person will read it in two years,
because that person is you.

## Tests

A change to behaviour needs a test that fails without it. Upload, complete and
download paths have end to end tests in `crates/sendwerk-api/tests`; use them as
the pattern.

## Licensing

By sending a pull request you agree that your contribution is licensed under the
BSD-3-Clause licence of this repository.
