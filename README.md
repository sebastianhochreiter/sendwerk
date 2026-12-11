# Sendwerk

A file transfer service in Rust, built along the behaviour of FileSender 3.x.

Sendwerk is a separate project, not a fork. It speaks the same REST vocabulary
where a client can already see it, keeps the same defaults (5 MiB chunks, 7 days
validity, 20 days at most, download limit zero means unlimited), and fixes three
things on the way that FileSender 3.16 gets wrong or cannot do.

Status: foundation. The domain model, the chunk store and the HTTP surface are
written and tested. There is no web interface, no database, no authentication
and no mail yet.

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
crates/sendwerk-api       axum router, REST endpoints, binary
reference/filesender      upstream clone, read only, for behaviour and API shape
```

Forty tests cover the chunk arithmetic (last chunk shorter, exact multiples,
empty files, index bounds), the state machine (completion only when every chunk
arrived, download limits, expiry), the store (round trip, overwrite without
temporary files left behind, delete) and the HTTP surface end to end (a
premature complete answers 409 with the pending files and the transfer stays
uploadable, a wrong chunk length is refused, a download limit holds).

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

## Roadmap

1. **Persistence.** Transfers live in memory, chunks live on disk. A restart
   loses the transfer table, which is fine for the current stage and wrong for
   the next one. Next step is a store behind a trait, with a Postgres
   implementation and an in memory one for tests.
2. **Authentication.** Local accounts and SAML, the latter because that is what
   research networks use. A `fake` backend for tests, as FileSender has.
3. **Web interface.** Upload with progress, download page, the same three steps
   as the current client.
4. **Guest vouchers and download receipts**, then mail.
5. **S3 backend** behind the same `ChunkStore` trait. The keys are paths, so the
   mapping is direct.

## Licence

BSD-3-Clause, the same as FileSender, so code can move in either direction.
