# Sendwerk Filelink for Thunderbird

A Thunderbird 128+ add-on that adds **Sendwerk** as a FileLink provider. Large
attachments are uploaded to a Sendwerk instance in chunks and replaced in the
mail by a transfer link (`<server>/t/<transfer id>`).

## How it is built (and why there is no `experiments/`)

Thunderbird ships a native WebExtension **`cloudFile` API** since TB 65
(`cloud_file` manifest key, `browser.cloudFile.onFileUpload` and friends). The
current generation of FileLink providers (the WebDAV/Nextcloud/GARR-style
add-ons) are therefore plain Manifest V2 MailExtensions and do not use a
bootstrapped XPCOM provider or a WebExtension Experiment. This add-on follows
that path: it is a normal MV2 extension with `strict_min_version` 128.0 and
needs no legacy `mailcloud` component. (`manifest.json` → `cloud_file` →
`management_url` opens `options/options.html` inside the account settings and
receives `?accountId=<id>`.)

Layout:

```
manifest.json            cloud_file provider, background module, toolbar popup
background.js            cloudFile listeners, config/resume storage, status map
lib/sendwerk.js          REST client, chunk upload, SHA-256, retries, resume (no browser APIs)
options/options.html|js|css   settings UI (server URL, API key, validity, recipients, description)
status/status.html|js|css     live upload progress popup / status page
icons/icon.svg
tests/sendwerk.test.mjs  unit tests against an in-process REST test double
tests/fake-sendwerk.mjs  the test double
tests/live.test.mjs      integration tests against a real Sendwerk binary (optional)
```

## Install

1. Open Thunderbird → Tools → Developer Tools → **Debug Add-ons**.
2. Click **Load Temporary Add-on…** and pick `clients/thunderbird/manifest.json`.
   (Or package the runtime files into a `.xpi` zip: `manifest.json`,
   `background.js`, `lib/`, `options/`, `status/`, `icons/`.)
3. Open Thunderbird Settings → General → **Files & Attachments** (FileLink).
   Add/choose **Sendwerk** and open its settings.
4. Enter the server URL (default `https://files.sendwerk.eu`), an API key, the
   validity in days (1–20) and optionally recipients/description. **Save**
   asks for permission to contact that server (host permissions are optional,
   per server, granted on Save/Test). **Test connection** creates and deletes
   an empty transfer to verify the credentials.

### Authentication

* **API key** (preferred): created under `/my` on the instance, looks like
  `swk_<64 hex>`, sent as `Authorization: Bearer <key>`. The key needs the
  scopes `transfer:create`, `transfer:read` and `transfer:write`; add
  `transfer:delete` so that removing an attachment (or cancelling an upload)
  can delete the transfer on the server. Without that scope the uploads still
  work, but `DELETE /rest/transfer/{id}` answers 403 and the transfer is left
  to expire.
* **Instance access code** (fallback for instances without API keys, or when
  no API key is entered): sent as `?code=<code>` on requests, which is the
  fallback documented in the main README (`require_access` in
  `crates/sendwerk-api/src/lib.rs`). An `X-Access-Code` header is sent as well.
  Note that an instance with `SENDWERK_ACCESS_CODE` and sign-in required still
  needs a session for `POST /rest/transfer`; the `?code=` fallback works on an
  instance that also has `SENDWERK_AUTH_REQUIRED=0`.

Settings are stored in `browser.storage.local` (the Thunderbird profile) in
plain text; do not use a shared profile with a valuable key.

## Upload flow (`lib/sendwerk.js`)

1. Read the file once, compute its SHA-256 (lowercase hex) over the plaintext
   bytes with `crypto.subtle.digest("SHA-256", …)`.
2. `POST /rest/transfer` with `{validity_days, recipients?, description?}`.
3. `POST /rest/transfer/{id}/file` with `{name, size}` → `{file_id, chunk_size, chunks}`.
   `chunk_size` comes from the server (default 5 MiB = 5242880); every chunk is
   an exact slice (`chunk_size` bytes, the last chunk the remainder), so the
   server's length check is deterministic.
4. `GET /rest/transfer/{id}` → `files[].missing` (chunk indices the server still
   needs). This is the resume source; a freshly created transfer lists all
   indices.
5. `PUT /rest/transfer/{id}/file/{file_id}/chunk/{index}` with the raw bytes,
   at most **3 chunks in parallel** (bounded worker pool, `PARALLEL_CHUNKS = 3`).
   Network errors, 408/429 and 5xx are retried up to 4 times with exponential
   backoff (honouring `Retry-After`).
6. `POST /rest/transfer/{id}/complete` with
   `{"sha256": {"<file_id>": "<hex>"}}`. A `409 transfer_files_incomplete`
   (`pending_files`) is not fatal: the client re-reads `GET /rest/transfer/{id}`,
   uploads the missing chunks and completes once more, matching the server's
   promise that a premature complete stays uploadable.
7. The link: the server's `TransferView` (`view()` in `sendwerk-api/src/lib.rs`)
   has **no** `link`/`url` field, so the client builds `${baseUrl}/t/${id}`. If a
   newer server does return `link`, `url` or `share_url` (https only), that
   value is preferred.

### Resume / cancel / delete

* After the file is declared, `background.js` persists
  `inprogress:<accountId>:<fileId>` with `{transferId, fileId, name, size, baseUrl}`.
  If the same attachment is uploaded again (same name, size, server — e.g. after
  a network failure or a Thunderbird restart), the client resumes on that
  transfer and only PUTs the chunks the server lists as missing.
* Thunderbird's Cancel Upload triggers `onFileUploadAbort`; the running fetch is
  aborted via `AbortController`, the add-on returns `{aborted: true}` and
  best-effort deletes the half-uploaded transfer.
* Removing a cloud attachment fires `onFileDeleted`; the add-on calls
  `DELETE /rest/transfer/{id}` so the transfer does not stay on the server.
* `onAccountDeleted` removes stored settings and upload records.

### Progress and errors

* Thunderbird's compose window shows its own uploading indicator and displays
  the string returned in `{error}` from `onFileUpload`.
* A toolbar button (**Sendwerk uploads**) and the options page link open
  `status/status.html`, which polls `background.js` every 500 ms and shows per
  upload: file name, stage (`Preparing`, `Hashing file`, `Uploading (3/24 chunks)`,
  `Finishing transfer`, `Upload complete`, `Cancelled`, `Upload failed`), percentage,
  bytes sent/total, error text and the final link. It never uses `innerHTML`,
  `alert` or `confirm`.
* `lastUpload` in storage keeps the last result for the options page.

## Verification: what was tested, what was not

Tested in this repository checkout (Node 22, Linux):

* `node --check` on every `.js`/`.mjs` file (background, lib, options, status,
  tests) — all pass.
* `npm test` → `node --test tests/*.test.mjs`: **19/19 pass** (15 in
  `tests/sendwerk.test.mjs` against `tests/fake-sendwerk.mjs`, a REST test
  double that mirrors the real JSON shapes: `missing` lists, no `link` key, 409
  `pending_files`, 422 `digest_mismatch`, 204 chunk PUTs; plus 4 in
  `tests/background.test.mjs`, which loads the real `background.js` against a
  fake Thunderbird WebExtension API and checks configured-state restore,
  `onFileUpload` … link/templateInfo/storage, status messages,
  `onFileUploadAbort` cleanup, `onFileDeleted` deletion and error reporting).
  Covered: URL/config validation, SHA-256, 3-worker bound (observed max
  concurrency = 3), byte-identical reconstruction, retries on 503, 409
  re-upload, resume via `missing`, abort + resume, zero-byte file, access-code
  `?code=` fallback, Bearer header, error messages, test connection, delete.
* `SENDWERK_BIN=… node --test tests/live.test.mjs`: **3/3 pass** against a real
  build of this repo (`target/debug/sendwerk`, source version 0.9.4). Covered:
  full 12 MiB+123 chunked upload through `POST /rest/transfer` … `/complete`,
  byte-identical download with matching `X-Sendwerk-SHA256`, `/t/{id}` page 200,
  access-code `?code=` upload, partial upload → real 409 `pending_files` → resume
  via `missing` → download identical, zero-byte upload, delete handling.
  Note: the prebuilt `target/x86_64-unknown-linux-musl/release/sendwerk` in this
  checkout is an older 0.9.0 build without SHA-256 recording or `/t/` link
  behaviour, so the live tests need a freshly built binary.

Not tested / not working here:

* **Inside Thunderbird itself.** No Thunderbird binary is installed in this
  environment. The add-on follows the documented TB 128+ `cloudFile` API and a
  working reference add-on for self-hosted FileLink providers, but loading it
  in Thunderbird, the options page, the toolbar popup, the compose window's
  upload UI, `onFileUploadAbort`, `onFileDeleted`, permission prompts and
  account-configured state restore have **not** been exercised in a live
  Thunderbird. Treat 0.1.0 as untested-in-host.
* **API-key authentication end to end against a live server.** The server tree
  now contains `crates/sendwerk-api/src/apikeys.rs` (Bearer `swk_…` keys with
  scopes `transfer:create`, `transfer:write`, `transfer:read`, `transfer:delete`
  and a few more). The client sends `Authorization: Bearer …`, handles 401/403,
  and the Bearer path is covered by the test double, but the live tests here
  ran against an open instance (`SENDWERK_AUTH_REQUIRED=0`) and the `?code=`
  fallback because they do not create an account and API key via `/my`. The
  prebuilt `target/debug/sendwerk` used for the live run also predates or may
  not include the API-key routes; rebuild the server and create a key under
  `/my` to exercise that path for real.
* **`transfer:delete` on the server.** `DELETE /rest/transfer/{id}` requires a
  signed-in user (API key owner counts) and the `transfer:delete` scope; the
  open-instance live test therefore saw 401 on delete and the test accepts
  that. With a proper API key and scope, removal should delete the transfer.
* **End-to-end encryption.** The add-on does not implement Sendwerk's optional
  AES-256-GCM browser encryption; transfers are created with the REST default
  `encrypted: false`, so the server can see the files. Do not use it for
  content that must stay unreadable to the server operator.
* **Renaming** an uploaded cloud attachment (`onFileRename`) is not supported;
  Sendwerk's REST API has no rename call for a declared file. Deleting and
  re-attaching uploads again.

## Known limitations

* One transfer per attachment (the FileLink API calls `onFileUpload` per file).
* SHA-256 via `crypto.subtle.digest` needs the whole file in memory once; very
  large attachments use about their own size in RAM. (The bytes are then sent
  as slices of that buffer.)
* If recipients are configured, Sendwerk mails the link to them on `complete`
  in addition to the link Thunderbird inserts into the message.
* `validityDays` is limited to 1–20 in the UI (the server itself accepts up to
  90 days for account users; the demo clamps to 1).
* Host permission is requested per server origin on Save/Test. A server behind
  a redirect will not be followed for requests carrying the API key
  (`redirect: "error"`), so enter the final `https://` address directly.

## Development

```bash
cd clients/thunderbird
npm run check          # node --check on all runtime JS files
npm test               # unit tests against the test double
SENDWERK_BIN=/path/to/sendwerk node --test tests/live.test.mjs   # real binary
```

Licence: AGPL-3.0-or-later, same as Sendwerk.
