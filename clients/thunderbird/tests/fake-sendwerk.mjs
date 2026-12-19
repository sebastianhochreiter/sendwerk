// Minimal in-process Sendwerk REST test double, used by tests/sendwerk.test.mjs.
// It follows crates/sendwerk-api: TransferView has no link field, GET
// /rest/transfer/{id} exposes files[].missing, complete accepts a sha256 map and
// verifies it against the stored bytes.

import http from "node:http";
import crypto from "node:crypto";

const sha256 = (buffer) => crypto.createHash("sha256").update(buffer).digest("hex");

export async function startFakeSendwerk(options = {}) {
  const config = {
    chunkSize: options.chunkSize ?? 1024 * 1024,
    auth: options.auth ?? "bearer", // "bearer" | "code" | "none"
    apiKey: options.apiKey ?? "test-key",
    accessCode: options.accessCode ?? "test-code",
    putDelayMs: options.putDelayMs ?? 10,
    failPuts: options.failPuts ?? new Map(), // `${fileId}:${index}` -> remaining failures (503)
    incompleteOnce: options.incompleteOnce ?? false,
    includeLinkField: options.includeLinkField ?? false,
  };

  let transferCounter = 0;
  let fileCounter = 0;
  const transfers = new Map();
  const log = [];
  let concurrentPuts = 0;
  let maxConcurrentPuts = 0;
  let incompleteInjected = false;

  const view = (transfer) => ({
    id: transfer.id,
    state: transfer.state,
    expires_at: new Date(Date.now() + transfer.validity_days * 86400000).toISOString(),
    validity_days: transfer.validity_days,
    max_downloads: 0,
    downloads: 0,
    files: [...transfer.files.values()].map((file) => {
      const chunkCount = file.size === 0 ? 0 : Math.ceil(file.size / file.chunk_size);
      const missing = [];
      for (let index = 0; index < chunkCount; index += 1) {
        if (!file.chunks.has(index)) missing.push(index);
      }
      return {
        id: file.id,
        file_id: file.id,
        name: file.name,
        size: file.size,
        chunk_size: file.chunk_size,
        chunks: chunkCount,
        missing,
        sha256: file.sha256 ?? null,
      };
    }),
  });

  const chunkLength = (file, index) => {
    const start = index * file.chunk_size;
    return Math.min(file.size, start + file.chunk_size) - start;
  };

  const authorized = (req, url) => {
    if (config.auth === "none") return true;
    if (config.auth === "bearer") {
      return req.headers.authorization === `Bearer ${config.apiKey}`;
    }
    if (config.auth === "code") {
      return url.searchParams.get("code") === config.accessCode;
    }
    return false;
  };

  const readBody = async (req) => {
    const parts = [];
    for await (const part of req) parts.push(part);
    return Buffer.concat(parts);
  };

  const send = (res, status, body) => {
    if (body === undefined) {
      res.writeHead(status);
      res.end();
      return;
    }
    const payload = JSON.stringify(body);
    res.writeHead(status, { "Content-Type": "application/json", "Content-Length": Buffer.byteLength(payload) });
    res.end(payload);
  };

  const server = http.createServer(async (req, res) => {
    const url = new URL(req.url, "http://127.0.0.1");
    const path = url.pathname;
    log.push({ method: req.method, path, search: url.search, authorization: req.headers.authorization || null });

    try {
      if (req.method === "GET" && path === "/status") {
        send(res, 200, { status: "ok" });
        return;
      }
      if (!authorized(req, url)) {
        send(res, 401, { error: "sign_in_required", message: "sign in first" });
        return;
      }

      let match;
      if (req.method === "POST" && path === "/rest/transfer") {
        const body = JSON.parse((await readBody(req)).toString("utf8") || "{}");
        const days = body.validity_days ?? 7;
        if (!Number.isInteger(days) || days < 1 || days > 90) {
          send(res, 400, { error: "invalid_validity", message: "validity out of range" });
          return;
        }
        transferCounter += 1;
        const transfer = {
          id: `tr${transferCounter}`,
          state: "uploading",
          validity_days: days,
          recipients: body.recipients || [],
          description: body.description || "",
          files: new Map(),
        };
        transfers.set(transfer.id, transfer);
        send(res, 200, view(transfer));
        return;
      }

      if ((match = path.match(/^\/rest\/transfer\/([^/]+)\/file$/)) && req.method === "POST") {
        const transfer = transfers.get(match[1]);
        if (!transfer) return send(res, 404, { error: "transfer_not_found", message: "transfer not found" });
        if (transfer.state !== "uploading") {
          return send(res, 409, { error: "transfer_not_uploading", message: "not uploading" });
        }
        const body = JSON.parse((await readBody(req)).toString("utf8"));
        const chunkSize = body.chunk_size || config.chunkSize;
        fileCounter += 1;
        const file = {
          id: `fi${fileCounter}`,
          name: body.name,
          size: body.size,
          chunk_size: chunkSize,
          chunks: new Map(),
        };
        const chunkCount = file.size === 0 ? 0 : Math.ceil(file.size / chunkSize);
        transfer.files.set(file.id, file);
        send(res, 200, { file_id: file.id, chunk_size: chunkSize, chunks: chunkCount });
        return;
      }

      if ((match = path.match(/^\/rest\/transfer\/([^/]+)\/file\/([^/]+)\/chunk\/(\d+)$/)) && req.method === "PUT") {
        concurrentPuts += 1;
        maxConcurrentPuts = Math.max(maxConcurrentPuts, concurrentPuts);
        const transfer = transfers.get(match[1]);
        const file = transfer?.files.get(match[2]);
        const index = Number(match[3]);
        const body = await readBody(req);
        try {
          if (config.putDelayMs) await new Promise((resolve) => setTimeout(resolve, config.putDelayMs));
          if (!transfer || !file) return send(res, 404, { error: "file_not_found", message: "file not found" });
          if (transfer.state !== "uploading") {
            return send(res, 409, { error: "transfer_not_uploading", message: "not uploading" });
          }
          const failKey = `${file.id}:${index}`;
          const remainingFailures = config.failPuts.get(failKey) || 0;
          if (remainingFailures > 0) {
            config.failPuts.set(failKey, remainingFailures - 1);
            return send(res, 503, { error: "storage_error", message: "test failure" });
          }
          const expected = chunkLength(file, index);
          if (body.length !== expected) {
            return send(res, 400, { error: "chunk_length_mismatch", message: "chunk has the wrong length" });
          }
          file.chunks.set(index, body);
          send(res, 204);
        } finally {
          concurrentPuts -= 1;
        }
        return;
      }

      if ((match = path.match(/^\/rest\/transfer\/([^/]+)\/complete$/)) && req.method === "POST") {
        const transfer = transfers.get(match[1]);
        if (!transfer) return send(res, 404, { error: "transfer_not_found", message: "transfer not found" });
        const bodyText = (await readBody(req)).toString("utf8");
        const body = bodyText ? JSON.parse(bodyText) : {};
        if (config.incompleteOnce && !incompleteInjected) {
          // Simulate a lost chunk write to exercise the 409 pending_files path.
          const first = [...transfer.files.values()][0];
          if (first && first.chunks.size > 0) {
            const lastIndex = Math.max(...first.chunks.keys());
            first.chunks.delete(lastIndex);
            incompleteInjected = true;
            return send(res, 409, {
              error: "transfer_files_incomplete",
              message: "not every file has all of its chunks yet",
              pending_files: [first.id],
            });
          }
        }
        for (const file of transfer.files.values()) {
          const chunkCount = file.size === 0 ? 0 : Math.ceil(file.size / file.chunk_size);
          if (file.chunks.size !== chunkCount) {
            return send(res, 409, {
              error: "transfer_files_incomplete",
              message: "not every file has all of its chunks yet",
              pending_files: [file.id],
            });
          }
        }
        for (const file of transfer.files.values()) {
          const ordered = [];
          const chunkCount = file.size === 0 ? 0 : Math.ceil(file.size / file.chunk_size);
          for (let index = 0; index < chunkCount; index += 1) ordered.push(file.chunks.get(index));
          const actual = sha256(Buffer.concat(ordered));
          const wanted = body.sha256?.[file.id];
          if (wanted && wanted.toLowerCase() !== actual) {
            transfer.state = "closed";
            return send(res, 422, {
              error: "digest_mismatch",
              message: `the uploaded bytes do not match the expected SHA-256 for ${file.name}`,
            });
          }
          file.sha256 = actual;
        }
        transfer.state = "available";
        const responseView = view(transfer);
        if (config.includeLinkField) responseView.link = `http://127.0.0.1/t/${transfer.id}`;
        send(res, 200, responseView);
        return;
      }

      if ((match = path.match(/^\/rest\/transfer\/([^/]+)$/)) && req.method === "GET") {
        const transfer = transfers.get(match[1]);
        if (!transfer) return send(res, 404, { error: "transfer_not_found", message: "transfer not found" });
        send(res, 200, view(transfer));
        return;
      }

      if ((match = path.match(/^\/rest\/transfer\/([^/]+)$/)) && req.method === "DELETE") {
        const existed = transfers.delete(match[1]);
        send(res, existed ? 200 : 404, existed ? {} : { error: "transfer_not_found", message: "transfer not found" });
        return;
      }

      send(res, 404, { error: "not_found", message: `no route for ${req.method} ${path}` });
    } catch (error) {
      send(res, 500, { error: "test_server_error", message: error.message });
    }
  });

  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const address = server.address();
  const baseUrl = `http://127.0.0.1:${address.port}`;

  return {
    baseUrl,
    transfers,
    log,
    get maxConcurrentPuts() {
      return maxConcurrentPuts;
    },
    get config() {
      return config;
    },
    storedFile(transferId, fileId) {
      const file = transfers.get(transferId)?.files.get(fileId);
      if (!file) return null;
      const chunkCount = file.size === 0 ? 0 : Math.ceil(file.size / file.chunk_size);
      const ordered = [];
      for (let index = 0; index < chunkCount; index += 1) ordered.push(file.chunks.get(index));
      return Buffer.concat(ordered);
    },
    seedTransfer({ name, payload, chunkSize = config.chunkSize, present = [] }) {
      transferCounter += 1;
      const transfer = {
        id: `tr${transferCounter}`,
        state: "uploading",
        validity_days: 7,
        recipients: [],
        description: "",
        files: new Map(),
      };
      fileCounter += 1;
      const file = {
        id: `fi${fileCounter}`,
        name,
        size: payload.length,
        chunk_size: chunkSize,
        chunks: new Map(),
      };
      const chunkCount = payload.length === 0 ? 0 : Math.ceil(payload.length / chunkSize);
      for (const index of present) {
        const start = index * chunkSize;
        const end = Math.min(payload.length, start + chunkSize);
        file.chunks.set(index, Buffer.from(payload.subarray(start, end)));
      }
      transfer.files.set(file.id, file);
      transfers.set(transfer.id, transfer);
      return { transferId: transfer.id, fileId: file.id, chunkCount };
    },
    async close() {
      await new Promise((resolve) => server.close(resolve));
    },
  };
}
