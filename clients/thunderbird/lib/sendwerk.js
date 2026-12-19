// Sendwerk REST client and chunked upload implementation.
//
// Deliberately free of any Thunderbird/WebExtension APIs so it can be unit
// tested in Node against a fake server and against a real Sendwerk binary.
//
// Flow (see crates/sendwerk-api/openapi.json and src/lib.rs):
//   POST /rest/transfer                              -> { id, files, ... }
//   POST /rest/transfer/{id}/file                    -> { file_id, chunk_size, chunks }
//   GET  /rest/transfer/{id}                         -> files[].missing (chunk indices)
//   PUT  /rest/transfer/{id}/file/{file_id}/chunk/{i} raw bytes, exact chunk length
//   POST /rest/transfer/{id}/complete { sha256: { <file_id>: <hex> } } -> transfer view
//
// The server's TransferView has no link field (view() in lib.rs), the public
// link is always `${base}/t/${id}`; a `link`/`url` field is honoured if a
// newer server adds one.

export const DEFAULT_BASE_URL = "https://files.sendwerk.eu";
export const DEFAULT_VALIDITY_DAYS = 7;
export const MIN_VALIDITY_DAYS = 1;
export const MAX_VALIDITY_DAYS = 20;
export const PARALLEL_CHUNKS = 3;
export const MAX_CHUNK_RETRIES = 4;
export const FALLBACK_CHUNK_SIZE = 5 * 1024 * 1024;
export const MAX_DESCRIPTION_LENGTH = 400;

export class SendwerkError extends Error {
  constructor(message, { status = 0, code = "", body = null, retryAfter = null, cause = null } = {}) {
    super(message, cause ? { cause } : undefined);
    this.name = "SendwerkError";
    this.status = status;
    this.code = code;
    this.body = body;
    this.retryAfter = retryAfter;
  }
}

export function abortError() {
  const message = "Upload cancelled.";
  if (typeof DOMException === "function") return new DOMException(message, "AbortError");
  const error = new Error(message);
  error.name = "AbortError";
  return error;
}

function isAbort(error, signal) {
  return Boolean(signal?.aborted) || error?.name === "AbortError";
}

/** Trim, require http(s), drop a trailing slash, keep a base path prefix. */
export function normalizeBaseUrl(raw) {
  const trimmed = String(raw ?? "").trim();
  if (!trimmed) {
    throw new SendwerkError("Enter the Sendwerk server address, for example https://files.sendwerk.eu");
  }
  const withScheme = /^[a-z][a-z0-9+.-]*:\/\//i.test(trimmed) ? trimmed : `https://${trimmed}`;
  let url;
  try {
    url = new URL(withScheme);
  } catch {
    throw new SendwerkError(`"${trimmed}" is not a valid server address.`);
  }
  if (url.protocol !== "https:" && url.protocol !== "http:") {
    throw new SendwerkError("The server address must start with https:// (or http:// for a local test server).");
  }
  if (url.username || url.password) {
    throw new SendwerkError("Put credentials in the API key field, not in the server address.");
  }
  const path = url.pathname.replace(/\/+$/, "");
  return `${url.protocol}//${url.host}${path}`;
}

/** Match pattern origin for browser.permissions.request (patterns have no port). */
export function originPattern(baseUrl) {
  const url = new URL(normalizeBaseUrl(baseUrl));
  return `${url.protocol}//${url.hostname}/*`;
}

export function parseRecipients(input) {
  const parts = Array.isArray(input) ? input : String(input ?? "").split(/[\s,;]+/);
  const out = [];
  const seen = new Set();
  for (const raw of parts) {
    const value = String(raw ?? "").trim();
    if (!value) continue;
    if (!/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(value)) {
      throw new SendwerkError(`"${value}" is not an email address.`);
    }
    const key = value.toLowerCase();
    if (!seen.has(key)) {
      seen.add(key);
      out.push(value);
    }
  }
  return out;
}

export function parseValidityDays(value) {
  if (value === undefined || value === null || value === "") return DEFAULT_VALIDITY_DAYS;
  const days = typeof value === "number" ? value : Number(String(value).trim());
  if (!Number.isInteger(days) || days < MIN_VALIDITY_DAYS || days > MAX_VALIDITY_DAYS) {
    throw new SendwerkError(
      `Link validity must be a whole number between ${MIN_VALIDITY_DAYS} and ${MAX_VALIDITY_DAYS} days.`,
    );
  }
  return days;
}

/** Accepts either plain fields or an already-normalized config; always returns a fresh object. */
export function normalizeConfig(config = {}) {
  return {
    baseUrl: normalizeBaseUrl(config.baseUrl ?? DEFAULT_BASE_URL),
    apiKey: String(config.apiKey ?? "").trim(),
    accessCode: String(config.accessCode ?? "").trim(),
    validityDays: parseValidityDays(config.validityDays),
    recipients: parseRecipients(config.recipients ?? []),
    description: String(config.description ?? "").trim().slice(0, MAX_DESCRIPTION_LENGTH),
  };
}

export function isConfigured(config) {
  if (!config) return false;
  const hasAuth = Boolean(String(config.apiKey ?? "").trim() || String(config.accessCode ?? "").trim());
  if (!hasAuth) return false;
  try {
    normalizeBaseUrl(config.baseUrl);
    parseValidityDays(config.validityDays);
    return true;
  } catch {
    return false;
  }
}

/** SHA-256 over the plaintext bytes, lowercase hex. Uses WebCrypto (crypto.subtle). */
export async function sha256Hex(data) {
  const bytes = data instanceof Uint8Array
    ? data
    : data instanceof ArrayBuffer
      ? new Uint8Array(data)
      : new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
  const digest = await crypto.subtle.digest("SHA-256", bytes);
  return [...new Uint8Array(digest)].map((b) => b.toString(16).padStart(2, "0")).join("");
}

function endpoint(config, path) {
  let url = `${config.baseUrl}${path}`;
  // Fallback for instances without API keys: the access code in ?code= is
  // accepted by require_access() in sendwerk-api. Only used when no API key
  // is set, so the key is never sent alongside it.
  if (!config.apiKey && config.accessCode) {
    url += `${url.includes("?") ? "&" : "?"}code=${encodeURIComponent(config.accessCode)}`;
  }
  return url;
}

function responseError(response, parsed, text, config) {
  const status = response.status;
  const code = parsed?.error || "";
  let message = parsed?.message || "";
  if (!message && text && text.length <= 300 && !/<html/i.test(text)) message = text.trim();
  if (!message) message = `Sendwerk answered HTTP ${status}.`;

  if (status === 401) {
    if (config.apiKey && !/^swk_/.test(config.apiKey)) {
      message = "The Sendwerk server did not accept this API key (HTTP 401). API keys start with swk_ and are created under /my.";
    } else if (config.apiKey) {
      message = "The Sendwerk server rejected the API key (HTTP 401). Check the key and its scopes in the add-on settings.";
    } else {
      message = "The Sendwerk server wants a signed-in user, an API key or an access code (HTTP 401).";
    }
  } else if (status === 403 && !parsed?.message) {
    message = "This Sendwerk API key is not allowed to do that (HTTP 403). It needs the transfer:create, transfer:read and transfer:write scopes, plus transfer:delete for removing attachments.";
  } else if (status === 404 && code === "transfer_not_found") {
    message = "The transfer no longer exists on the Sendwerk server (expired or deleted).";
  } else if (code === "digest_mismatch") {
    message = "Sendwerk rejected the upload: the SHA-256 of the stored file does not match the bytes sent.";
  } else if (code === "quota_exceeded") {
    message = "The Sendwerk account quota is used up.";
  } else if (code === "transfer_too_large" || code === "payload too large") {
    message = "This file is larger than the Sendwerk instance allows.";
  } else if (status === 413) {
    message = "The Sendwerk server refused the chunk as too large (HTTP 413).";
  }

  const retryAfter = Number(response.headers.get("retry-after"));
  return new SendwerkError(message, {
    status,
    code,
    body: parsed,
    retryAfter: Number.isFinite(retryAfter) && retryAfter > 0 ? retryAfter : null,
  });
}

async function request(config, path, { method = "GET", json, body, signal, headers } = {}) {
  if (signal?.aborted) throw abortError();
  const finalHeaders = new Headers(headers || {});
  if (config.apiKey) finalHeaders.set("Authorization", `Bearer ${config.apiKey}`);
  else if (config.accessCode) finalHeaders.set("X-Access-Code", config.accessCode);

  let payload = body;
  if (json !== undefined) {
    finalHeaders.set("Content-Type", "application/json");
    payload = JSON.stringify(json);
  }

  let response;
  try {
    response = await fetch(endpoint(config, path), {
      method,
      headers: finalHeaders,
      body: payload,
      signal,
      // Do not let a request carrying the API key follow a redirect elsewhere.
      redirect: "error",
      cache: "no-store",
    });
  } catch (error) {
    if (isAbort(error, signal)) throw abortError();
    throw new SendwerkError(
      `Could not reach the Sendwerk server at ${config.baseUrl}: ${error?.message || error}. Check the server address and your connection.`,
      { cause: error },
    );
  }

  if (response.status === 204) return null;
  const text = await response.text();
  let parsed = null;
  if (text) {
    try {
      parsed = JSON.parse(text);
    } catch {
      parsed = null;
    }
  }
  if (!response.ok) throw responseError(response, parsed, text, config);
  if (parsed === null) {
    throw new SendwerkError(`The Sendwerk server answered HTTP ${response.status} without JSON.`);
  }
  return parsed;
}

export async function createTransfer(config, options = {}) {
  const cfg = normalizeConfig(config);
  const validityDays = parseValidityDays(options.validityDays ?? cfg.validityDays);
  const recipients = parseRecipients(options.recipients ?? cfg.recipients);
  const description = String(options.description ?? cfg.description ?? "").trim().slice(0, MAX_DESCRIPTION_LENGTH);
  const body = { validity_days: validityDays };
  if (recipients.length) body.recipients = recipients;
  if (description) body.description = description;
  const transfer = await request(cfg, "/rest/transfer", { method: "POST", json: body, signal: options.signal });
  if (!transfer?.id) throw new SendwerkError("The Sendwerk server did not return a transfer id.");
  return transfer;
}

export async function addFile(config, transferId, { name, size, chunkSize, signal } = {}) {
  const cfg = normalizeConfig(config);
  const cleanName = String(name ?? "").trim();
  if (!cleanName) throw new SendwerkError("The attachment has no file name.");
  if (!Number.isSafeInteger(size) || size < 0) throw new SendwerkError("The attachment size is not usable.");
  const body = { name: cleanName, size };
  if (Number.isSafeInteger(chunkSize) && chunkSize > 0) body.chunk_size = chunkSize;
  const added = await request(cfg, `/rest/transfer/${encodeURIComponent(transferId)}/file`, {
    method: "POST",
    json: body,
    signal,
  });
  const fileId = added?.file_id ?? added?.id;
  const returnedChunkSize = Number(added?.chunk_size) || FALLBACK_CHUNK_SIZE;
  if (!fileId) throw new SendwerkError("The Sendwerk server did not return a file id.");
  const chunkCount = Number.isSafeInteger(added?.chunks)
    ? added.chunks
    : Math.ceil(size / returnedChunkSize);
  return { fileId, chunkSize: returnedChunkSize, chunkCount };
}

export async function getTransfer(config, transferId, { signal } = {}) {
  const cfg = normalizeConfig(config);
  return request(cfg, `/rest/transfer/${encodeURIComponent(transferId)}`, { method: "GET", signal });
}

export async function deleteTransfer(config, transferId, { signal } = {}) {
  const cfg = normalizeConfig(config);
  try {
    await request(cfg, `/rest/transfer/${encodeURIComponent(transferId)}`, { method: "DELETE", signal });
    return true;
  } catch (error) {
    if (error instanceof SendwerkError && (error.status === 404 || error.status === 410)) return false;
    throw error;
  }
}

/**
 * Which chunk indices still have to be uploaded, according to GET /rest/transfer/{id}.
 * The current server sends files[].missing; received/received_chunks is handled too
 * in case a deployment returns the complement.
 */
export function missingChunks(transferView, fileId, chunkCount) {
  const files = Array.isArray(transferView?.files) ? transferView.files : [];
  const file = files.find((entry) => {
    const id = entry?.file_id ?? entry?.id;
    return id !== undefined && String(id) === String(fileId);
  });
  if (!file) {
    throw new SendwerkError("The file is not part of the transfer on the server anymore. Upload it again.");
  }
  const all = Array.from({ length: chunkCount }, (_, index) => index);
  const inRange = (value) => Number.isInteger(value) && value >= 0 && value < chunkCount;
  if (Array.isArray(file.missing)) {
    return [...new Set(file.missing.map(Number).filter(inRange))].sort((a, b) => a - b);
  }
  const received = Array.isArray(file.received)
    ? file.received
    : Array.isArray(file.received_chunks)
      ? file.received_chunks
      : Array.isArray(file.uploaded)
        ? file.uploaded
        : null;
  if (received) {
    const have = new Set(received.map(Number).filter(inRange));
    return all.filter((index) => !have.has(index));
  }
  return all;
}

function chunkLength(size, chunkSize, index) {
  const start = index * chunkSize;
  return Math.min(size, start + chunkSize) - start;
}

function sleep(ms, signal) {
  return new Promise((resolve, reject) => {
    if (signal?.aborted) return reject(abortError());
    const timer = setTimeout(() => {
      signal?.removeEventListener("abort", onAbort);
      resolve();
    }, ms);
    const onAbort = () => {
      clearTimeout(timer);
      reject(abortError());
    };
    signal?.addEventListener("abort", onAbort, { once: true });
  });
}

function retryable(error) {
  if (!(error instanceof SendwerkError)) return false;
  if (error.status === 0) return true; // network error / connection reset
  if (error.status === 408 || error.status === 429) return true;
  return error.status >= 500;
}

async function putChunkWithRetry(config, transferId, fileId, index, bytes, { signal } = {}) {
  let lastError;
  for (let attempt = 0; attempt <= MAX_CHUNK_RETRIES; attempt += 1) {
    if (signal?.aborted) throw abortError();
    try {
      await request(
        config,
        `/rest/transfer/${encodeURIComponent(transferId)}/file/${encodeURIComponent(fileId)}/chunk/${index}`,
        {
          method: "PUT",
          body: bytes,
          headers: { "Content-Type": "application/octet-stream" },
          signal,
        },
      );
      return;
    } catch (error) {
      if (isAbort(error, signal)) throw abortError();
      lastError = error;
      if (!retryable(error) || attempt === MAX_CHUNK_RETRIES) throw error;
      const base = error.retryAfter ? error.retryAfter * 1000 : 400 * 2 ** attempt;
      const delay = Math.min(8000, base) + Math.floor(Math.random() * 150);
      await sleep(delay, signal);
    }
  }
  throw lastError;
}

/**
 * Uploads the given chunk indices with a bounded worker pool. `buffer` holds the
 * plaintext file bytes; chunks are exact slices of it so lengths always match the
 * server's grid (chunk_size for every chunk except the last).
 */
export async function uploadChunks(config, { transferId, fileId, buffer, chunkSize, size, indices, signal, onProgress, parallel = PARALLEL_CHUNKS }) {
  const cfg = normalizeConfig(config);
  if (!Number.isSafeInteger(size) || size < 0) throw new SendwerkError("The attachment size is not usable.");
  if (!Number.isSafeInteger(chunkSize) || chunkSize <= 0) throw new SendwerkError("The server sent an unusable chunk size.");
  const bytes = buffer instanceof Uint8Array ? buffer : new Uint8Array(buffer);
  const totalChunks = size === 0 ? 0 : Math.ceil(size / chunkSize);
  const queue = [];
  const seen = new Set();
  for (const raw of indices) {
    const index = Number(raw);
    if (!Number.isInteger(index) || index < 0 || index >= totalChunks || seen.has(index)) continue;
    seen.add(index);
    queue.push(index);
  }
  queue.sort((a, b) => a - b);

  let doneBytes = size;
  for (const index of queue) doneBytes -= chunkLength(size, chunkSize, index);
  let chunksDone = totalChunks - queue.length;
  const report = (stage = "uploading") => {
    if (typeof onProgress !== "function") return;
    try {
      onProgress({ stage, sentBytes: doneBytes, totalBytes: size, chunksDone, chunksTotal: totalChunks });
    } catch {
      // A broken progress callback must never fail the upload.
    }
  };
  report(queue.length ? "uploading" : "completing");

  const workers = [];
  const workerCount = Math.max(1, Math.min(Math.floor(parallel) || PARALLEL_CHUNKS, queue.length));
  if (queue.length) {
    for (let w = 0; w < workerCount; w += 1) {
      workers.push((async () => {
        while (queue.length) {
          if (signal?.aborted) throw abortError();
          const index = queue.shift();
          const start = index * chunkSize;
          const length = chunkLength(size, chunkSize, index);
          const slice = bytes.subarray(start, start + length);
          await putChunkWithRetry(cfg, transferId, fileId, index, slice, { signal });
          doneBytes += length;
          chunksDone += 1;
          report();
        }
      })());
    }
    const results = await Promise.allSettled(workers);
    const failure = results.find((entry) => entry.status === "rejected");
    if (failure) throw failure.reason;
  }
  return { chunksDone, chunksTotal: totalChunks };
}

export async function completeTransfer(config, transferId, sha256Map, { signal } = {}) {
  const cfg = normalizeConfig(config);
  const body = { sha256: sha256Map };
  return request(cfg, `/rest/transfer/${encodeURIComponent(transferId)}/complete`, {
    method: "POST",
    json: body,
    signal,
  });
}

export function linkForTransfer(config, transferId, completedView) {
  const candidate = completedView?.link ?? completedView?.url ?? completedView?.share_url;
  if (typeof candidate === "string" && /^https?:\/\//i.test(candidate)) return candidate;
  return `${config.baseUrl}/t/${encodeURIComponent(transferId)}`;
}

function viewExpiry(completedView) {
  const value = completedView?.expires_at;
  if (typeof value !== "string" || !value) return null;
  return Number.isFinite(Date.parse(value)) ? value : null;
}

/**
 * Full flow for one attachment: hash the plaintext, create a transfer, declare
 * the file, upload missing chunks with at most `parallel` workers, complete with
 * the SHA-256 map, and return the public link. Handles 409 pending_files once
 * more (the server keeps the transfer uploadable on a premature complete).
 */
export async function uploadAttachment(config, {
  name,
  data,
  validityDays,
  recipients,
  description,
  signal,
  onProgress,
  onTransferCreated,
  resume = null,
  parallel = PARALLEL_CHUNKS,
} = {}) {
  if (!data || typeof data.arrayBuffer !== "function") {
    throw new SendwerkError("The attachment data is not readable.");
  }
  const cfg = normalizeConfig(config);
  const days = parseValidityDays(validityDays ?? cfg.validityDays);
  const rcpts = parseRecipients(recipients ?? cfg.recipients);
  const desc = String(description ?? cfg.description ?? "").trim().slice(0, MAX_DESCRIPTION_LENGTH);
  const size = data.size;
  if (!Number.isSafeInteger(size) || size < 0) throw new SendwerkError("The attachment size is not usable.");

  const report = (patch) => {
    if (typeof onProgress !== "function") return;
    try {
      onProgress(patch);
    } catch {
      // ignore listener errors
    }
  };

  report({ stage: "hashing", sentBytes: 0, totalBytes: size });
  if (signal?.aborted) throw abortError();
  const whole = await data.arrayBuffer();
  if (signal?.aborted) throw abortError();
  const buffer = new Uint8Array(whole);
  if (buffer.byteLength !== size) {
    throw new SendwerkError("The attachment changed while it was being read. Attach it again.");
  }
  const digest = await sha256Hex(buffer);
  if (signal?.aborted) throw abortError();

  report({ stage: "preparing", sentBytes: 0, totalBytes: size });

  let transferId = null;
  let added = null;
  let view = null;
  let resumed = false;

  // Resume an interrupted upload when the caller still knows its transfer and
  // file id. Only if the transfer is still uploading and declares the same file
  // name and size; otherwise fall through to a fresh transfer.
  if (resume?.transferId && resume?.fileId) {
    try {
      const prior = await getTransfer(cfg, resume.transferId, { signal });
      const file = (prior?.files || []).find((entry) => {
        const id = entry?.file_id ?? entry?.id;
        return id !== undefined && String(id) === String(resume.fileId);
      });
      if (file && Number(file.size) === size && String(file.name ?? name) === String(name)) {
        if (prior.state && prior.state !== "uploading") {
          const url = linkForTransfer(cfg, resume.transferId, prior);
          report({ stage: "complete", sentBytes: size, totalBytes: size });
          return {
            url,
            transferId: resume.transferId,
            fileId: resume.fileId,
            name,
            size,
            chunks: Number(file.chunks) || (size === 0 ? 0 : Math.ceil(size / (Number(file.chunk_size) || FALLBACK_CHUNK_SIZE))),
            chunkSize: Number(file.chunk_size) || FALLBACK_CHUNK_SIZE,
            sha256: digest,
            expiresAt: viewExpiry(prior),
            resumed: true,
            alreadyComplete: true,
          };
        }
        if (!prior.state || prior.state === "uploading") {
          const chunkSize = Number(file.chunk_size) || FALLBACK_CHUNK_SIZE;
          const chunkCount = Number.isSafeInteger(file.chunks)
            ? file.chunks
            : size === 0
              ? 0
              : Math.ceil(size / chunkSize);
          transferId = resume.transferId;
          added = { fileId: resume.fileId, chunkSize, chunkCount };
          view = prior;
          resumed = true;
        }
      }
    } catch (error) {
      if (isAbort(error, signal)) throw abortError();
      // 404/410 or anything else: the old transfer is gone, start fresh.
    }
  }

  if (!transferId) {
    const transfer = await createTransfer(cfg, {
      validityDays: days,
      recipients: rcpts,
      description: desc,
      signal,
    });
    transferId = transfer.id;
    added = await addFile(cfg, transferId, { name, size, signal });
    // Ask the server which chunks are still missing instead of assuming a fresh
    // transfer is empty.
    view = await getTransfer(cfg, transferId, { signal });
  }

  if (typeof onTransferCreated === "function") {
    try {
      await onTransferCreated({
        transferId,
        fileId: added.fileId,
        chunkSize: added.chunkSize,
        chunkCount: added.chunkCount,
        resumed,
      });
    } catch {
      // Persisting a resume hint must never fail the upload.
    }
  }

  const { fileId, chunkSize, chunkCount } = added;
  let missing = missingChunks(view, fileId, chunkCount);
  let uploaded = await uploadChunks(cfg, {
    transferId,
    fileId,
    buffer,
    chunkSize,
    size,
    indices: missing,
    signal,
    onProgress,
    parallel,
  });
  if (uploaded.chunksTotal !== chunkCount) {
    // Server and client disagree about the grid; trust the server's chunk count.
    throw new SendwerkError("The Sendwerk server reported a different chunk grid for this file. Upload it again.");
  }

  report({ stage: "completing", sentBytes: size, totalBytes: size });
  let completed;
  try {
    completed = await completeTransfer(cfg, transferId, { [fileId]: digest }, { signal });
  } catch (error) {
    // 409 transfer_files_incomplete: the transfer stays uploadable. Fetch the
    // pending file ids, re-upload whatever is missing, and complete once more.
    if (!(error instanceof SendwerkError) || error.status !== 409 || error.code !== "transfer_files_incomplete") throw error;
    const fresh = await getTransfer(cfg, transferId, { signal });
    missing = missingChunks(fresh, fileId, chunkCount);
    await uploadChunks(cfg, {
      transferId,
      fileId,
      buffer,
      chunkSize,
      size,
      indices: missing,
      signal,
      onProgress,
      parallel,
    });
    completed = await completeTransfer(cfg, transferId, { [fileId]: digest }, { signal });
  }

  const url = linkForTransfer(cfg, transferId, completed);
  report({ stage: "complete", sentBytes: size, totalBytes: size });
  return {
    url,
    transferId,
    fileId,
    name,
    size,
    chunks: chunkCount,
    chunkSize,
    sha256: digest,
    expiresAt: viewExpiry(completed),
    resumed,
  };
}

/**
 * Checks server reachability and credentials. Creates an empty transfer and
 * deletes it again; if the key lacks transfer:write the empty transfer is left
 * to expire (the link still works, the key itself is proven by the create).
 */
export async function testConnection(config, { signal } = {}) {
  const cfg = normalizeConfig(config);
  if (!cfg.apiKey && !cfg.accessCode) {
    throw new SendwerkError("Enter an API key (or the instance access code) first.");
  }
  const transfer = await createTransfer(cfg, { validityDays: 1, recipients: [], description: "", signal });
  try {
    await deleteTransfer(cfg, transfer.id, { signal });
  } catch (error) {
    if (error instanceof SendwerkError && error.status !== 403) throw error;
  }
  return { ok: true, transferId: transfer.id };
}
