# Sendwerk

A file transfer service in Rust, built along the behaviour of FileSender 3.x.

Sendwerk is a separate project, not a fork. It speaks the same REST vocabulary
where a client can already see it, keeps the same defaults (5 MiB chunks, 7 days
validity, 20 days at most, download limit zero means unlimited), and fixes three
things on the way that FileSender 3.16 gets wrong or cannot do.

Status: foundation. The domain model, the chunk store, the transfer table and
the HTTP surface are written and tested. There is no web interface, no
authentication and no mail yet.

## Why

FileSender is PHP with SimpleSAMLphp on top and a database underneath. That is a
working stack and it is used by a lot of institutions, but it carries things a
file mover does not need: a full framework at runtime, a template engine, a
web server with a PHP module, and a database connection for every request.

The transfer itself is simple: a file becomes a handful of chunks, each chunk is
a PUT, and the whole thing becomes downloadable when the last one arrives. That
shape fits a compiled, single binary service with async IO, and it fits the way
the service has to be operated: one process, one volume, no state beyond the
chunks on disk.

## What is here

```
crates/sendwerk-core      domain: ids, chunk grid, transfer state machine, digests
crates/sendwerk-storage   ChunkStore trait and a filesystem implementation
crates/sendwerk-db        TransferRepository trait and an embedded store (redb)
crates/sendwerk-api       axum router, REST endpoints, sweep task, one page, binary
reference/filesender      upstream clone, read only, for behaviour and API shape
```

Fourty six tests cover the chunk arithmetic (last chunk shorter, exact multiples,
empty files, index bounds), the state machine (completion only when every chunk
arrived, download limits, expiry), the store (round trip, overwrite without
temporary files left behind, delete), the transfer table (a transfer survives
a round trip and a reopen of the database file, state changes are persisted)
and the HTTP surface end to end (a premature complete answers 409 with the
pending files and the transfer stays uploadable, a wrong chunk length is
refused, a download limit holds, and a transfer that was completed before a
restart still downloads afterwards).

## Three behaviours that differ from 3.16

**A premature completion is not a dead end.** When a client calls `complete`
while a chunk is still missing, FileSender 3.16 throws away the state, answers
500 and leaves the transfer in `uploading` forever. Sendwerk answers 409 with
`pending_files` and keeps the transfer uploadable, so the client's next attempt
after the missing PUT succeeds. That is issue #2951 upstream, where the same
fix is proposed as a patch.

**A chunk of the wrong length is refused before it is stored.** The grid knows
exactly how many bytes chunk `i` carries. A body that does not match is answered
with 400 and never reaches the volume, instead of being written and discovered
during download.

**Expiry is applied on read.** A transfer that ran out is answered with 410 even
if the sweeping task has not run yet, so the answer does not depend on cron
timing.

## Building

The container has no C toolchain and no root, so the build uses the musl target
with the linker that ships with Rust, and `zig cc` as the C compiler for build
scripts:

```
export PATH="$HOME/bin:$HOME/.cargo/bin:$PATH"   # ~/bin/cc wraps zig cc
cargo build --release --target x86_64-unknown-linux-musl
```

On a normal machine with a C toolchain, a plain `cargo build` works and produces
a dynamic binary; the musl target is preferred because the result is a single
static file.

## Running

```
SENDWERK_ADDR=127.0.0.1:8080 SENDWERK_STORAGE=./data/chunks ./target/x86_64-unknown-linux-musl/release/sendwerk
```

```
curl -s -X POST localhost:8080/rest/transfer -H 'content-type: application/json' -d '{}'
curl -s -X POST localhost:8080/rest/transfer/$ID/file -H 'content-type: application/json' \
  -d '{"name":"report.pdf","size":10485760}'
curl -s -X PUT  localhost:8080/rest/transfer/$ID/file/$FILE/chunk/0 --data-binary @part0
curl -s -X POST localhost:8080/rest/transfer/$ID/complete
curl -s localhost:8080/status
```

## Persistence

Chunks live on the volume, the transfer table lives in an embedded key value
store, `redb`, one file next to the chunks. It is pure Rust, so the build needs
no C compiler and the binary stays a single static file. Every write is a
transaction, which is what makes "this chunk arrived" and "this transfer is now
complete" survive a hard stop.

`TransferRepository` is the seam: a Postgres implementation goes there when a
deployment needs more than one instance.

## Mail

`SENDWERK_SMTP_HOST`, `_PORT`, `_USER`, `_PASS`, `_FROM`, `_FROM_NAME` and
`SENDWERK_BASE_URL` point at an authenticated SMTP endpoint. When a transfer is
completed and it has recipients, one message per recipient goes out with the
link, in plain text and HTML, in the language the sender used. Without the
variables the feature is off and nothing is sent.

The test instance uses its own werkmail workspace: domain
`sendwerk.sebastianhochreiter.at`, DKIM verified, own SMTP credential, sender
`Sendwerk <sendwerk@sendwerk.sebastianhochreiter.at>`.

## Resuming an upload

The browser keeps the id of a transfer that was interrupted in `localStorage`.
On the next visit the page offers to continue, asks for the same files again
(the browser does not hand them out after a reload) and sends only the parts
that are still missing, which the server reports per file.

## Downloads are streamed

A download reads one chunk, yields it, and releases it again, with at most
`SENDWERK_READ_SLOTS` (default 8) chunks in memory across all connections.
Measured on the test instance with 1 MiB chunks: 100 parallel downloads of a
20 MB file peak at 18 MB of resident memory, 40 peak at 16 MB. Before this the
same test peaked at 368 MB, because the whole file was assembled in memory.

## Accounts, panel and administration

`/login` and `/register` create local accounts (Argon2id, 30 day session cookie).
`/my` lists the transfers of the signed in account with download count, copy
button, resend and delete. `/admin` shows accounts, quotas in megabytes, storage
total and the last events; `SENDWERK_ADMIN_EMAILS` names the administrators.
`SENDWERK_AUTH_REQUIRED=1` makes a sign in mandatory.

The sender gets a mail when a file is downloaded and one day before a transfer
expires, each at most once per transfer.

## Object storage

Set `SENDWERK_S3_BUCKET`, `SENDWERK_S3_ENDPOINT`, `SENDWERK_S3_ACCESS_KEY` and
`SENDWERK_S3_SECRET_KEY` (optionally `SENDWERK_S3_REGION`, default
`us-east-1`, and `SENDWERK_S3_PREFIX`) and every chunk goes to the bucket under
`<transfer>/<file>/chunk-<index>` instead of the disk. Any S3 compatible service
works: Garage, MinIO, AWS, Hetzner, Bunny, Cloudflare R2. Requests are signed
with signature version 4, path style addressing, no C dependencies.

`cargo run -p sendwerk-storage --example s3_probe` checks put, read, size, list
and delete against whatever the environment points at.

## Housekeeping

`sweep` runs inside the process every `SENDWERK_SWEEP_SECONDS` (default 300). It
marks transfers that ran out and deletes their chunks. Deleting is idempotent,
so an interrupted pass finishes on the next one.

## The page

`GET /` serves one page: pick a file, watch it upload in chunks, get a link. The
chunking happens in the browser, so the path that matters is exercised rather
than a form post. If `SENDWERK_ACCESS_CODE` is set, the page asks for it and the
write endpoints answer 401 without the cookie it sets.

## Roadmap

1. **Authentication.** Local accounts and SAML, the latter because that is what
   research networks use. A `fake` backend for tests, as FileSender has.
3. **Web interface.** Upload with progress, download page, the same three steps
   as the current client.
4. **Guest vouchers and download receipts**, then mail.
5. **S3 backend** behind the same `ChunkStore` trait. The keys are paths, so the
   mapping is direct.

## Configuration

| variable | default | meaning |
| --- | --- | --- |
| `SENDWERK_ADDR` | `127.0.0.1:8080` | listen address |
| `SENDWERK_STORAGE` | `data/chunks` | chunk directory |
| `SENDWERK_DB` | `data/transfers.db` | transfer table file |
| `SENDWERK_CHUNK_SIZE` | `5242880` | default chunk size in bytes |
| `SENDWERK_SWEEP_SECONDS` | `300` | interval of the housekeeping pass |
| `SENDWERK_ACCESS_CODE` | unset | gate for the page and the write endpoints |

The test instance on our server runs with a chunk size of 1 MiB, because the
reverse proxy in front of it refuses bodies above about 2 MB. On a host where the
proxy allows more, the 5 MiB default is the right value.

## Licence

AGPL-3.0-or-later. You can run Sendwerk, change it and pass it on. If you offer
it to other people over a network, section 13 asks you to offer them the source
of the version you run, including your changes. That keeps a hosted fork open
instead of turning it into a closed product.

Running Sendwerk for yourself, for a university or for a club is free and needs
nothing from us. If you want to build a commercial service on it without the
AGPL obligations, a commercial licence is available on request.

Contributions need a signed CLA, because dual licensing only works while one
party holds the rights to the whole code base. See `CLA.md`.
