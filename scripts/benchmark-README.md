# Sendwerk benchmark harness

`scripts/benchmark.py` measures the same upload and download flow the web UI and
REST API use, with parallel workers, and writes a JSON report. It needs only the
Python standard library (no pip packages).

## Quick run

```bash
python3 scripts/benchmark.py \
  --base https://files.sendwerk.eu \
  --api-key "$SENDWERK_ACCESS_CODE" \
  --size-mb 100 \
  --parallel 1,3,8 \
  --out result.json
```

Authentication, pick one:

* `--api-key CODE` sends the documented `X-Access-Code` header.
* `--access-code CODE` posts `code=CODE` as `application/x-www-form-urlencoded`
  to `POST /access` and reuses the resulting `sendwerk_access` session cookie.

Useful options:

* `--pid PID`: sample `/proc/<PID>/status` after each phase (`VmHWM` peak and
  current `VmRSS`) of a local Sendwerk process.
* `--metrics-cmd 'ssh host ...'`: any shell command whose output contains
  `VmHWM:`/`VmRSS:` or an RSS integer in KiB.
* `--rss-url URL`: fetch a JSON endpoint and look for `rss_kib`, `rss_mb`,
  `rss_bytes`, `vm_rss_kib`, etc. Sendwerk's own `/status` does not expose
  memory, so this only records a value when a deployment adds one.
* `--chunk-size-bytes N`: override the server default; otherwise the harness
  sends `chunk_size` only if given and uses the `chunk_size` returned by
  `POST /rest/transfer/{id}/file` (normally 5 MiB).
* `--insecure`: skip TLS verification for test instances.

Without any of `--pid`, `--metrics-cmd` or `--rss-url`, the report still records
the benchmark client's own peak RSS via `resource.getrusage(RUSAGE_SELF)` and
states that server RSS was not measured.

## Methodology

For each value in `--parallel` the harness repeats a complete transfer:

1. Create a transfer with `POST /rest/transfer` (`validity_days: 1`,
   `max_downloads: 0`).
2. Declare one file with `POST /rest/transfer/{id}/file` and read `file_id`,
   `chunk_size` and `chunks` from the answer.
3. Generate deterministic chunk content from `--seed` (the first 8 bytes of a
   chunk carry its index so misplaced chunks fail the checksum) and compute the
   whole-file SHA-256 locally.
4. Upload all chunks with N parallel worker threads. Each worker sends one
   `PUT /rest/transfer/{id}/file/{file_id}/chunk/{index}` at a time with exact
   chunk length and `application/octet-stream`. Failed chunks are retried up to
   `--attempts` times (exponential backoff); deterministic 4xx answers are not
   retried. Upload wall time covers the chunk PUTs only.
5. Call `POST /rest/transfer/{id}/complete` with
   `{"sha256": {"<file_id>": "<hex>"}}`; the time and resulting transfer state
   are recorded separately.
6. Download the file N times concurrently via
   `GET /download/{id}/{file_id}`, hash every stream, compare with the expected
   SHA-256 and with `X-Sendwerk-SHA256` if present. The download phase reports
   aggregate throughput over all N full-file transfers and checks
   `verified: true`.
7. Delete the transfer (`DELETE /rest/transfer/{id}`) so cleanup is part of the
   measured run.

Throughput is MiB/s (`1024 * 1024` bytes), calculated from wall time measured
with `time.perf_counter()`. The report includes size, chunk size, chunk count,
per-phase wall time, retries, checksums and peak RSS snapshots per phase.

## What Sendwerk measures

Sendwerk is a single static binary (`sendwerk`), so "server RSS" is the resident
memory of that one process, not a PHP-FPM pool or a separate worker fleet. The
relevant figures are in `/proc/<pid>/status`:

* `VmHWM`: peak resident set size over the lifetime of the process (the peak
  RSS to report for a benchmark run).
* `VmRSS`: current resident set size at sampling time.

`VmHWM` covers the whole process lifetime including upload and download. For a
clean peak per run, start a fresh Sendwerk instance (or pass a PID whose only
load is this benchmark). Keep the storage backend, read slots and instance
settings identical between runs; note them next to the numbers. Local loopback
runs on CI hosts are not sizing guidance for remote production or S3 storage.

Example for a local binary:

```bash
SENDWERK_ADDR=127.0.0.1:8973 \
SENDWERK_STORAGE=/tmp/sw-bench/chunks \
SENDWERK_DB=/tmp/sw-bench/db.redb \
SENDWERK_AUTH_REQUIRED=0 \
SENDWERK_ACCESS_CODE=bench-secret \
SENDWERK_BASE_URL=http://127.0.0.1:8973 \
target/x86_64-unknown-linux-musl/release/sendwerk &
PID=$!

python3 scripts/benchmark.py \
  --base http://127.0.0.1:8973 \
  --api-key bench-secret \
  --pid "$PID" \
  --size-mb 100 --parallel 1,3,8 --out result.json
```

Use `--access-code bench-secret` instead of `--api-key` to exercise the
`POST /access` session-cookie path. `POST /access` needs the configured code
whenever one is set.

## Comparing with FileSender

`--url-to-compare URL` prints the command matrix for a FileSender instance and
runs nothing. It never fabricates comparison numbers: run the printed commands
on the same host/network with the same file size and record the results beside
the Sendwerk report.

```bash
python3 scripts/benchmark.py \
  --size-mb 100 --parallel 1,3,8 \
  --url-to-compare https://filesender.example.org
```

The printed commands use the official FileSender Python client
(`scripts/client/filesender.py`, shipped in the FileSender release; also
downloadable from a user's profile page as "Python CLI Client"). Relevant flags
are `-b base_url`, `-u username`, `-a apikey`, `-r recipient`, `-f from_address`,
`--threads N`, `--retries`, `--timeout`, `-p`.

Honest limitations of that comparison:

* **TeraSender** is FileSender's browser web-worker upload module. The official
  Python CLI only turns `--threads` into parallel chunk uploads when the server
  reports `terasender_enabled=true`; it is not the same code path as a browser
  TeraSender run. For a strict TeraSender measurement, use the browser UI and
  time it there, or state clearly that the CLI parallel upload was measured.
* **TeraReceiver** is the browser web-worker download module. It requires
  FileSender 3.11+ (with `terareceiver_enabled` / `terareceiver_allowed`) and has
  no official CLI invocation. The printed curl matrix measures concurrent
  single-stream downloads, not TeraReceiver; say so in any comparison.
* FileSender's upload chunk size comes from the server's `/info`
  (`upload_chunk_size`); verify it matches the Sendwerk chunk size (normally
  5 MiB) before comparing throughput.
* FileSender is a PHP application with a database and web server; RSS must be
  sampled for the relevant PHP-FPM/web process, and the deployment details
  belong in the report. Do not compare a Sendwerk static-binary RSS figure with a
  full FileSender stack without noting what each number covers.

## Report shape

The JSON report contains `host` (platform, Python version, CPU count), Vienna
local time (`Europe/Vienna` when zoneinfo is available), the run configuration,
`throughput_unit`, one `results[]` entry per parallel setting with `upload` and
`download` phase blocks, and `notes`. Failed runs still write the report with an
`error` field so the cause is preserved.
