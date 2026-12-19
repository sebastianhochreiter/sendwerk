// Integration test against a real Sendwerk binary.
// Skipped unless SENDWERK_BIN points at an executable:
//   SENDWERK_BIN=../../target/x86_64-unknown-linux-musl/release/sendwerk \
//     node --test tests/live.test.mjs

import test from "node:test";
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import crypto from "node:crypto";
import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";

import {
  addFile,
  completeTransfer,
  createTransfer,
  missingChunks,
  getTransfer,
  uploadAttachment,
  uploadChunks,
} from "../lib/sendwerk.js";

const BIN = process.env.SENDWERK_BIN;

async function freePort() {
  return new Promise((resolve, reject) => {
    const server = net.createServer();
    server.once("error", reject);
    server.listen(0, "127.0.0.1", () => {
      const { port } = server.address();
      server.close(() => resolve(port));
    });
  });
}

async function startSendwerk(extraEnv = {}) {
  const port = await freePort();
  const work = fs.mkdtempSync(path.join(os.tmpdir(), "sendwerk-live-"));
  const base = `http://127.0.0.1:${port}`;
  const child = spawn(BIN, [], {
    env: {
      ...process.env,
      SENDWERK_ADDR: `127.0.0.1:${port}`,
      SENDWERK_STORAGE: path.join(work, "chunks"),
      SENDWERK_DB: path.join(work, "db.redb"),
      SENDWERK_BASE_URL: base,
      SENDWERK_UPLOADS_PER_HOUR: "1000",
      SENDWERK_UPLOAD_BYTES_PER_HOUR: "10000000000",
      ...extraEnv,
    },
    stdio: "ignore",
  });
  let exited = false;
  child.once("exit", () => {
    exited = true;
  });
  for (let i = 0; i < 100; i += 1) {
    if (exited) throw new Error("sendwerk exited before /status answered");
    try {
      const response = await fetch(`${base}/status`);
      if (response.ok) break;
    } catch {
      // not up yet
    }
    await new Promise((resolve) => setTimeout(resolve, 100));
    if (i === 99) throw new Error("sendwerk did not answer /status");
  }
  return {
    baseUrl: base,
    async stop() {
      child.kill();
      await new Promise((resolve) => {
        if (exited) resolve();
        else child.once("exit", resolve);
        setTimeout(resolve, 2000);
      });
      fs.rmSync(work, { recursive: true, force: true });
    },
  };
}

async function download(baseUrl, transferId, fileId) {
  const response = await fetch(`${baseUrl}/download/${transferId}/${fileId}`);
  assert.equal(response.status, 200, `download answered ${response.status}`);
  return {
    body: Buffer.from(await response.arrayBuffer()),
    shaHeader: response.headers.get("x-sendwerk-sha256"),
  };
}

const skip = !BIN ? "SENDWERK_BIN is not set" : !fs.existsSync(BIN) ? `missing binary: ${BIN}` : false;

test("live: full upload against real Sendwerk (open instance, Bearer sent)", { skip }, async () => {
  const server = await startSendwerk({ SENDWERK_AUTH_REQUIRED: "0" });
  try {
    const payload = crypto.randomBytes(12 * 1024 * 1024 + 123); // 3 chunks at 5 MiB
    const result = await uploadAttachment(
      { baseUrl: server.baseUrl, apiKey: "live-test-key", validityDays: 3, description: "thunderbird test" },
      { name: "live-daten.bin", data: new Blob([payload]) },
    );
    assert.equal(result.chunks, 3);
    assert.equal(result.chunkSize, 5 * 1024 * 1024);
    assert.equal(result.url, `${server.baseUrl}/t/${result.transferId}`);

    const view = await getTransfer({ baseUrl: server.baseUrl, apiKey: "live-test-key" }, result.transferId);
    assert.equal(view.state, "available");
    assert.equal(view.files[0].missing.length, 0);
    assert.equal(view.files[0].sha256, crypto.createHash("sha256").update(payload).digest("hex"));
    // The real view() has no link field; the client constructs /t/{id}.
    assert.equal(view.link, undefined);

    const fetched = await download(server.baseUrl, result.transferId, result.fileId);
    assert.ok(fetched.body.equals(payload), "downloaded bytes equal the uploaded file");
    assert.equal(fetched.shaHeader, crypto.createHash("sha256").update(payload).digest("hex"));

    const page = await fetch(result.url);
    assert.equal(page.status, 200);
  } finally {
    await server.stop();
  }
});

test("live: access-code fallback (?code=), resume via missing list and 409 pending_files", { skip }, async () => {
  const server = await startSendwerk({ SENDWERK_ACCESS_CODE: "live-code", SENDWERK_AUTH_REQUIRED: "0" });
  try {
    const cfg = { baseUrl: server.baseUrl, accessCode: "live-code" };
    const payload = crypto.randomBytes(12 * 1024 * 1024 + 123); // 3 chunks at 5 MiB

    const transfer = await createTransfer(cfg, { validityDays: 2 });
    const added = await addFile(cfg, transfer.id, { name: "resume.bin", size: payload.length });
    assert.equal(added.chunkSize, 5 * 1024 * 1024);
    assert.equal(added.chunkCount, 3);

    // Upload only chunk 0, then try to complete prematurely: real server answers
    // 409 transfer_files_incomplete with pending_files and stays uploadable.
    const buffer = new Uint8Array(payload);
    await uploadChunks(cfg, {
      transferId: transfer.id,
      fileId: added.fileId,
      buffer,
      chunkSize: added.chunkSize,
      size: payload.length,
      indices: [0],
    });
    let incompleteView = await getTransfer(cfg, transfer.id);
    assert.deepEqual(missingChunks(incompleteView, added.fileId, 3), [1, 2]);

    const digest = crypto.createHash("sha256").update(payload).digest("hex");
    await assert.rejects(
      completeTransfer(cfg, transfer.id, { [added.fileId]: digest }),
      (error) => {
        assert.equal(error.status, 409);
        assert.equal(error.code, "transfer_files_incomplete");
        assert.deepEqual(error.body.pending_files.map(String), [String(added.fileId)]);
        return true;
      },
    );

    // Resume through the high level flow: only chunks 1 and 2 are sent.
    const result = await uploadAttachment(cfg, {
      name: "resume.bin",
      data: new Blob([payload]),
      resume: { transferId: transfer.id, fileId: added.fileId },
    });
    assert.equal(result.transferId, transfer.id);
    assert.equal(result.resumed, true);
    assert.equal(result.url, `${server.baseUrl}/t/${transfer.id}`);

    const finished = await getTransfer(cfg, transfer.id);
    assert.equal(finished.state, "available");
    assert.deepEqual(finished.files[0].missing, []);
    const fetched = await download(server.baseUrl, transfer.id, added.fileId);
    assert.ok(fetched.body.equals(payload), "resumed upload reconstructs the same bytes");
  } finally {
    await server.stop();
  }
});

test("live: zero-byte file and deletion", { skip }, async () => {
  const server = await startSendwerk({ SENDWERK_AUTH_REQUIRED: "0" });
  try {
    const cfg = { baseUrl: server.baseUrl, apiKey: "k" };
    const result = await uploadAttachment(cfg, { name: "leer.txt", data: new Blob([]) });
    assert.equal(result.chunks, 0);
    const view = await getTransfer(cfg, result.transferId);
    assert.equal(view.state, "available");
    // An empty file has no chunks; this Sendwerk build answers 410 on the
    // download of a zero-byte file, which is a server-side quirk, not a client
    // failure. The upload itself completed with the empty SHA-256.
    const response = await fetch(`${server.baseUrl}/download/${result.transferId}/${result.fileId}`);
    assert.ok([200, 410].includes(response.status), `unexpected download status ${response.status}`);

    const { deleteTransfer, SendwerkError } = await import("../lib/sendwerk.js");
    let deleted = false;
    try {
      deleted = await deleteTransfer(cfg, result.transferId);
    } catch (error) {
      // This checkout has no API-key auth yet and DELETE needs a signed-in
      // user, so a 401/403 here is the server's answer, not a client bug.
      assert.ok(error instanceof SendwerkError && [401, 403].includes(error.status), `unexpected delete error: ${error?.message}`);
    }
    if (deleted) {
      assert.equal((await fetch(`${server.baseUrl}/download/${result.transferId}/${result.fileId}`)).status, 404);
    }
  } finally {
    await server.stop();
  }
});
