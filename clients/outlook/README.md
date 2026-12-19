# Sendwerk Outlook add-in

An Office Add-in for **Outlook compose** windows (Mailbox requirement set **1.8**). It uploads
mail attachments or files picked from disk to a [Sendwerk](../../README.md) server over the
documented REST API and writes the download link into the mail body.

> **Status:** built and checked against a local mock of the REST contract (see
> [Verification](#verification)). It has **not been run inside a live Outlook tenant** and
> **not against a live Sendwerk server with bearer keys**. Treat it as a v1 that needs one
> real-tenant pass before it is handed to users.

## Files

| File | Purpose |
| --- | --- |
| `manifest.xml` | Office Add-in manifest: Mail app, Mailbox 1.8, `MessageComposeCommandSurface` button, task pane + icons. |
| `taskpane.html` | Task pane markup and styles (no framework, no bundler). |
| `taskpane.js` | All logic: settings, attachment access, upload workers, SHA-256 progress, body insertion. |
| `sha256.js` | Incremental SHA-256 (classic script; also `require`-able under Node for tests). WebCrypto cannot hash a Blob chunk by chunk, so the add-in ships its own. |
| `commands.html` | Function file the manifest requires; empty because the add-in only uses `ShowTaskpane`. |
| `assets/icon-{16,32,64,80}.png` | PNG icons (the manifest does not accept SVG). |
| `scripts/make-icons.py` | Regenerates the PNGs with stdlib `zlib`/`struct`. |
| `tests/verify_static.py` | XML/manifest, asset, URL and DOM-id checks. |
| `tests/sha256.test.js` | Compares `sha256.js` with Node's `crypto`. |
| `tests/mock_server.py` | In-memory mock of the REST endpoints used here, with CORS and bearer auth. |

## How the upload works

Base URL comes from the "Sendwerk server URL" field (default `https://files.sendwerk.eu`).
Every call sends `Authorization: Bearer <api key>`; the key is expected to carry the scopes
`transfer:create`, `transfer:read` and `transfer:write`.

1. `POST /rest/transfer`
   ```json
   {"validity_days": 7, "recipients": [], "description": "<mail subject, max 400 chars>"}
   ```
   Answer: a `TransferView` with `id`, `state`, `expires_at`, `validity_days`, `max_downloads`,
   `downloads`, `files` (keys taken from `view()` in `crates/sendwerk-api/src/lib.rs`).
   `recipients` is only filled when the checkbox is ticked; it contains the mail's To/Cc/Bcc
   addresses. The server then also mails the link, which is normally redundant because the
   link goes into the body.
2. `POST /rest/transfer/{id}/file` — `{"name": ..., "size": ...}` →
   `{"file_id": ..., "chunk_size": ..., "chunks": ...}` (`chunks` is optional in older
   answers; the add-in derives it from `size`/`chunk_size` if it is missing).
3. `PUT /rest/transfer/{id}/file/{file_id}/chunk/{index}` — raw octets, exactly the grid's chunk
   length, answer `204`. Each chunk is retried up to 4 times with exponential backoff on
   network errors, `429` and `5xx`; other statuses fail immediately.
4. `POST /rest/transfer/{id}/complete` — `{"sha256": {"<file_id>": "<hex sha256>"}}`.
   The server re-hashes the stored bytes and answers with a `TransferView`; a mismatch is
   `422 digest_mismatch`, missing chunks are `409`.
5. The download link is **built client-side** as `<server>/t/<id>` — `view()` has no `link`
   field (the server builds the same URL in `qr_svg()`). It is shown in the result box and
   appended to the mail body with `item.body.getAsync(Html)` + `item.body.setAsync(html)`.
   If the body already contains the URL, it is not added a second time.

Uploads run with a **3-lane worker pool** over all chunks of all files of one transfer, while a
separate incremental **SHA-256 pass per file** runs at the same time and updates
`SHA-256 x/y` per file. A zero-byte file has 0 chunks and completes with the SHA-256 of the
empty string.

Attachments: the list comes from `item.getAttachmentsAsync()` (falls back to `item.attachments`).
Content is read per file with `item.getAttachmentContentAsync(id)`:
`base64` and `eml` are uploaded as-is; `url` (cloud/reference attachment) is fetched with
`fetch()`, which only works when that URL allows CORS; anything else (e.g. `iCal`) is refused
with a clear message. Inline attachments (signature logos) are listed with an `inline` badge
and are **not** selected by default; "Select all" selects them too.

Settings (server URL, API key, validity days 1–90, recipients checkbox) live in `localStorage`
under `sendwerk.outlook.settings.v1`. The API key is stored there in clear text for the
browser profile — do not use the add-in on shared machines with a privileged key.

## Hosting and manifest values

The manifest currently points at the placeholder origin `https://localhost:3000` (Outlook
requires HTTPS for add-in pages). Before sideloading:

1. Serve this folder from any HTTPS static host, for example
   `https://files.sendwerk.eu/outlook/` on your Sendwerk domain.
2. Replace every `https://localhost:3000` in `manifest.xml` with that origin (the
   `SourceLocation`s; `IconUrl`/`HighResolutionIconUrl`; and the `Commands.Url`,
   `Taskpane.Url`, `Icon.*` resources). Add the origin to `<AppDomains>` if the pane ever
   navigates there.
3. **CORS:** the task pane (origin A) calls the Sendwerk server (origin B). The `/rest/*`
   routes in the checked-out v0.9.4 tree send no CORS headers, so either
   * host the pane on the **same origin** as the Sendwerk server (no CORS needed), or
   * make the server answer preflights and add `Access-Control-Allow-Origin: <pane origin>`,
     `Access-Control-Allow-Headers: Authorization, Content-Type`,
     `Access-Control-Allow-Methods: GET, POST, PUT, OPTIONS` for `/rest/*`
     (the add-in sends `Authorization` and `Content-Type: application/json`, which triggers a
     preflight for every POST, and `PUT` is never a "simple" method).
   `tests/mock_server.py` shows the headers that are needed.

## Sideloading

### Outlook on the web (classic and new Outlook) — for your own mailbox

1. Open Outlook on the web → **Settings (gear)** → **Mail** → **Custom apps** →
   **Get Add-ins** (the page is also known as *My add-ins*).
2. In the left bar choose **My add-ins**.
3. Under **Custom add-ins** choose **Add a custom add-in** → **Add from file…**.
4. Select `manifest.xml`. If Outlook warns that the add-in is not from the store, confirm the
   prompt.
5. Open a new message (compose). The **Sendwerk** button appears in the ribbon; click it to open
   the task pane. If it does not show up, close and reopen the compose window once, and confirm
   that the manifest URLs are reachable over HTTPS from your browser.

### New Outlook / Outlook desktop (Windows, Mac)

* New Outlook: **Apps** → **Get add-ins** → **My add-ins** → **Custom add-ins** → **Add a
  custom add-in** → **Add from file…**.
* Classic Windows desktop: **File** → **Manage Add-ins** opens the web portal, then as above.
  Add-ins are then available in the compose ribbon under **Apps / Sendwerk**.
* Mac desktop: **Get Add-ins** toolbar button → **My add-ins** → **Custom add-ins** →
  **Add a custom add-in** → **Add from file…**.

A manifest sideloaded from a file is personal to that account. For a team or the whole tenant
an administrator has to upload the same manifest in the **Microsoft 365 admin center** →
**Settings** → **Integrated apps** → **Upload custom apps** (§ Outlook add-in), or distribute it
through the Microsoft commercial marketplace.

## Verification

What was actually run (all on Linux, no Outlook present):

* `node --check clients/outlook/taskpane.js` and `node --check clients/outlook/sha256.js` — pass.
* `python3 clients/outlook/tests/verify_static.py` — pass:
  * `manifest.xml` parses with `xml.etree.ElementTree`, root `OfficeApp`, `xsi:type="MailApp"`,
    `Permissions` = `ReadWriteItem`, `Hosts` = `Mailbox`, requirement set `Mailbox` 1.8,
    VersionOverrides with `MessageComposeCommandSurface`;
  * all six local URLs in the manifest exist (`taskpane.html`, `commands.html`,
    `assets/icon-{16,32,64,80}.png`); icons have the right pixel sizes (16, 32, 64, 80);
  * all 29 element ids that `taskpane.js` looks up exist in `taskpane.html`.
* `node clients/outlook/tests/sha256.test.js` — `sha256.js` matches Node's `crypto` for the
  FIPS vectors, block boundaries (55/56/57, 63/64/65 bytes), random split feeds and a 3 MiB
  file fed in 64 KiB slices.
* **Mock run in headless Chromium** (`tests/mock_server.py --chunk-size 524288`, static server
  for this folder, `Office` replaced by a stub that implements `getAttachmentsAsync`,
  `getAttachmentContentAsync`, `body.getAsync`/`setAsync`):
  * attachment `report.txt` (base64): transfer created with `validity_days` 5, To/Cc
    recipients and the subject as `description`; SHA-256 matched the server-computed digest;
    status "Complete"; link shown; `body.setAsync` received the old body plus a
    `<p><strong>Download:</strong> <a href="…/t/…">` block; `bodyStatus` = "Link inserted into
    the mail body."
  * four picked files (2 600 000 B / 700 000 B / 100 B / 0 B): 8 chunks uploaded, all four
    SHA-256 values equal to `crypto.subtle.digest` of the original bytes, zero-byte file
    completed with `e3b0c442…b855`; second link was appended next to the first.
  * slowed mock (`--put-delay 0.2`, three files / 7 chunks): `max_active_puts` on the mock
    reached **3** and never more — the 3-worker limit holds and all digests verified at
    `complete`.
  * wrong API key: message and per-file row show `Missing or wrong bearer token (HTTP 401)`;
    upload button is usable again and an immediate retry with the right key succeeds.
  * "Select all" ↔ "Select none" toggles the checkboxes; inline attachments start unchecked.
    Screenshot of the pane was inspected for layout.

**Not verified:** loading the manifest into a real Outlook client, the behaviour of
`getAttachmentsAsync` / `getAttachmentContentAsync` on real compose items (new Outlook, classic
web, desktop differ in what they expose, especially for just-added or cloud attachments), and
talking to a real Sendwerk server that accepts bearer API keys.

### API keys on the server

The add-in sends `Authorization: Bearer swk_…` and expects a key with the scopes
`transfer:create`, `transfer:read` and `transfer:write`. The working tree of this checkout
contains that API-key support in `crates/sendwerk-api/src/apikeys.rs` (tokens start with
`swk_`, stored as SHA-256; `create_transfer` checks `transfer:create`, `add_file`/`put_chunk`/
`complete` check `transfer:write`, `get_transfer` checks `transfer:read`). HEAD (`v0.9.4`)
does not have that file yet and only knows the session cookie and access code, so against an
older binary every call answers `401`. `openapi.json` in the tree also still describes the
cookie/access-code schemes only.

### Running the mock yourself

```sh
# terminal 1: mock API on http://127.0.0.1:8899 with 512 KiB chunks
python3 clients/outlook/tests/mock_server.py --port 8899 --key test-key --chunk-size 524288

# terminal 2: static files for the pane (HTTPS is required only inside Outlook)
python3 -m http.server 3011 --directory clients/outlook

# then open http://127.0.0.1:3011/taskpane.html in a browser; without Outlook only the
# "Files from this computer" part is useful. GET http://127.0.0.1:8899/_debug/state shows
# stored transfers, digests and the highest number of concurrent chunk PUTs.
```

## Limits and notes

* One transfer per upload, plain (non-encrypted) transfers only. Password protection
  (`password`), E2EE (`encrypted`) and one-time codes (`code_email`) are not exposed by the pane.
* Validity must be a whole number between 1 and 90 days (server limit).
* Files are read through Blob slices in the browser, so memory use stays bounded by the chunk
  size plus one hash block; attachment content, however, arrives as one base64 string from
  Outlook and is decoded into memory in one piece. Very large attachments can hit browser or
  host limits.
* The pane does not call the Microsoft Graph API itself; it only uses the Office.js mailbox
  APIs (Mailbox 1.8), which is what Outlook on the web / new Outlook and desktop expose. Entra
  ID SSO or Graph-based sending is not implemented.
* If an upload fails after the transfer was created, that transfer stays on the server in the
  `uploading` state until it expires; there is no "cancel/delete transfer" button yet.
