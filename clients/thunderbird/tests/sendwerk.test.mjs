// Unit tests for the Sendwerk client against an in-process REST test double.
// Run: node --test tests/

import test from "node:test";
import assert from "node:assert/strict";
import crypto from "node:crypto";

import {
  DEFAULT_BASE_URL,
  SendwerkError,
  addFile,
  completeTransfer,
  createTransfer,
  deleteTransfer,
  getTransfer,
  isConfigured,
  linkForTransfer,
  missingChunks,
  normalizeBaseUrl,
  normalizeConfig,
  originPattern,
  parseRecipients,
  parseValidityDays,
  sha256Hex,
  testConnection,
  uploadAttachment,
  uploadChunks,
} from "../lib/sendwerk.js";
import { startFakeSendwerk } from "./fake-sendwerk.mjs";

const hex = (buffer) => crypto.createHash("sha256").update(buffer).digest("hex");

test("URL normalisation keeps a path prefix and drops trailing slashes", () => {
  assert.equal(normalizeBaseUrl("https://files.sendwerk.eu/"), "https://files.sendwerk.eu");
  assert.equal(normalizeBaseUrl("  files.sendwerk.eu  "), "https://files.sendwerk.eu");
  assert.equal(normalizeBaseUrl("http://127.0.0.1:8080/sendwerk///"), "http://127.0.0.1:8080/sendwerk");
  assert.equal(normalizeBaseUrl("https://example.org/files?x=1#y"), "https://example.org/files");
  assert.equal(originPattern("https://files.sendwerk.eu:8443/prefix"), "https://files.sendwerk.eu/*");
  assert.throws(() => normalizeBaseUrl(""), /server address/i);
  assert.throws(() => normalizeBaseUrl("ftp://example.org"), /https/i);
  assert.throws(() => normalizeBaseUrl("https://user:pw@example.org"), /API key/i);
});

test("settings validation and defaults", () => {
  assert.equal(parseValidityDays(undefined), 7);
  assert.equal(parseValidityDays("20"), 20);
  assert.equal(parseValidityDays(1), 1);
  assert.throws(() => parseValidityDays(0), /between 1 and 20/);
  assert.throws(() => parseValidityDays(21), /between 1 and 20/);
  assert.throws(() => parseValidityDays(2.5), /whole number/);

  assert.deepEqual(parseRecipients("a@example.org, b@example.org; A@example.org\n"), ["a@example.org", "b@example.org"]);
  assert.deepEqual(parseRecipients(""), []);
  assert.throws(() => parseRecipients("not-an-address"), /not an email address/);

  const cfg = normalizeConfig({ baseUrl: "files.sendwerk.eu/", apiKey: " k ", validityDays: "5", recipients: "a@b.co" });
  assert.equal(cfg.baseUrl, "https://files.sendwerk.eu");
  assert.equal(cfg.apiKey, "k");
  assert.equal(cfg.validityDays, 5);
  assert.deepEqual(cfg.recipients, ["a@b.co"]);
  assert.equal(DEFAULT_BASE_URL, "https://files.sendwerk.eu");
  assert.equal(isConfigured({ baseUrl: "https://x.example", apiKey: "key" }), true);
  assert.equal(isConfigured({ baseUrl: "https://x.example" }), false);
  assert.equal(isConfigured({ baseUrl: "https://x.example", accessCode: "code" }), true);
});

test("sha256Hex matches node:crypto and handles empty input", async () => {
  assert.equal(await sha256Hex(new TextEncoder().encode("abc")), hex(Buffer.from("abc")));
  assert.equal(await sha256Hex(new Uint8Array(0)), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
  const view = new Uint8Array([1, 2, 3, 4]).subarray(1, 3);
  assert.equal(await sha256Hex(view), hex(Buffer.from([2, 3])));
});

test("missingChunks understands the server's missing list and a received list", () => {
  const view = { files: [{ file_id: "fi1", id: "fi1", missing: [3, 1, 99, 1] }, { file_id: "fi2", chunks: 2, received: [1] }] };
  assert.deepEqual(missingChunks(view, "fi1", 5), [1, 3]);
  assert.deepEqual(missingChunks(view, "fi2", 2), [0]);
  assert.deepEqual(missingChunks({ files: [{ file_id: "fi3" }] }, "fi3", 3), [0, 1, 2]);
  assert.throws(() => missingChunks(view, "nope", 3), /not part of the transfer/);
});

test("full upload with Bearer key, 3 parallel chunk workers and SHA-256", async () => {
  const server = await startFakeSendwerk({ chunkSize: 1024 * 1024, putDelayMs: 20 });
  try {
    const payload = crypto.randomBytes(4 * 1024 * 1024 + 12345); // 5 chunks
    const blob = new Blob([payload]);
    const events = [];
    const created = [];
    const result = await uploadAttachment(
      { baseUrl: server.baseUrl, apiKey: "test-key", validityDays: 9, recipients: ["a@example.org"], description: "Zeug" },
      {
        name: "daten.bin",
        data: blob,
        onProgress: (event) => events.push(event),
        onTransferCreated: (info) => created.push(info),
      },
    );

    assert.equal(result.url, `${server.baseUrl}/t/${result.transferId}`);
    assert.equal(result.size, payload.length);
    assert.equal(result.chunks, 5);
    assert.equal(result.chunkSize, 1024 * 1024);
    assert.equal(result.sha256, hex(payload));
    assert.ok(result.expiresAt);
    assert.equal(created.length, 1);
    assert.equal(created[0].transferId, result.transferId);
    assert.equal(created[0].resumed, false);

    const transfer = server.transfers.get(result.transferId);
    assert.equal(transfer.state, "available");
    assert.equal(transfer.validity_days, 9);
    assert.deepEqual(transfer.recipients, ["a@example.org"]);
    assert.equal(transfer.description, "Zeug");
    assert.ok(server.storedFile(result.transferId, result.fileId).equals(payload), "stored bytes equal the payload");

    // Bounded workers: 5 chunks, 3 workers, each PUT takes 20 ms.
    assert.equal(server.maxConcurrentPuts, 3);
    const puts = server.log.filter((entry) => entry.method === "PUT");
    assert.equal(puts.length, 5);
    assert.ok(puts.every((entry) => entry.authorization === "Bearer test-key"));

    // Progress reports stages and ends at 100%.
    const stages = events.map((event) => event.stage);
    assert.ok(stages.includes("hashing"));
    assert.ok(stages.includes("uploading"));
    assert.equal(stages.at(-1), "complete");
    const uploading = events.filter((event) => event.stage === "uploading");
    assert.ok(uploading.length >= 5);
    assert.equal(uploading.at(-1).chunksDone, 5);
    assert.equal(uploading.at(-1).sentBytes, payload.length);
    for (let i = 1; i < uploading.length; i += 1) {
      assert.ok(uploading[i].sentBytes >= uploading[i - 1].sentBytes, "progress never goes backwards");
    }
  } finally {
    await server.close();
  }
});

test("a server link/url field is preferred over the constructed /t/ link", async () => {
  const server = await startFakeSendwerk({ chunkSize: 1024, includeLinkField: true, putDelayMs: 0 });
  try {
    assert.equal(linkForTransfer({ baseUrl: "https://x.example" }, "tr1", { link: "https://x.example/custom" }), "https://x.example/custom");
    assert.equal(linkForTransfer({ baseUrl: "https://x.example" }, "tr1", { url: "https://x.example/url" }), "https://x.example/url");
    assert.equal(linkForTransfer({ baseUrl: "https://x.example" }, "tr1", { link: "javascript:alert(1)" }), "https://x.example/t/tr1");
    assert.equal(linkForTransfer({ baseUrl: "https://x.example" }, "tr1", {}), "https://x.example/t/tr1");

    const result = await uploadAttachment(
      { baseUrl: server.baseUrl, apiKey: "test-key" },
      { name: "x.bin", data: new Blob([Buffer.from("hello")]) },
    );
    assert.match(result.url, /\/t\/tr\d+$/);
  } finally {
    await server.close();
  }
});

test("resume uploads only the chunks the server lists as missing", async () => {
  const server = await startFakeSendwerk({ chunkSize: 1024, putDelayMs: 0 });
  try {
    const payload = crypto.randomBytes(5 * 1024 + 17); // 6 chunks
    const seeded = server.seedTransfer({ name: "resume.bin", payload, chunkSize: 1024, present: [0, 2, 4] });
    const cfg = { baseUrl: server.baseUrl, apiKey: "test-key" };

    const view = await getTransfer(cfg, seeded.transferId);
    assert.deepEqual(missingChunks(view, seeded.fileId, seeded.chunkCount), [1, 3, 5]);

    const result = await uploadAttachment(cfg, {
      name: "resume.bin",
      data: new Blob([payload]),
      resume: { transferId: seeded.transferId, fileId: seeded.fileId },
    });

    assert.equal(result.transferId, seeded.transferId);
    assert.equal(result.resumed, true);
    assert.equal(server.transfers.size, 1, "no second transfer was created");
    const puts = server.log.filter((entry) => entry.method === "PUT");
    assert.equal(puts.length, 3, "only missing chunks 1, 3 and 5 were sent");
    assert.ok(server.storedFile(seeded.transferId, seeded.fileId).equals(payload));
    assert.equal(server.transfers.get(seeded.transferId).state, "available");
  } finally {
    await server.close();
  }
});

test("interrupted upload resumes after an abort and finishes byte-identical", async () => {
  const server = await startFakeSendwerk({ chunkSize: 1024, putDelayMs: 5 });
  try {
    const payload = crypto.randomBytes(8 * 1024 + 5); // 9 chunks
    const cfg = { baseUrl: server.baseUrl, apiKey: "test-key" };
    const controller = new AbortController();
    let created = null;
    await assert.rejects(
      uploadAttachment(cfg, {
        name: "abort.bin",
        data: new Blob([payload]),
        signal: controller.signal,
        parallel: 1,
        onTransferCreated: (info) => {
          created = info;
        },
        onProgress: (event) => {
          if (event.stage === "uploading" && event.chunksDone >= 2) controller.abort();
        },
      }),
      (error) => error.name === "AbortError",
    );
    assert.ok(created, "transfer was created before the abort");
    const transfer = server.transfers.get(created.transferId);
    assert.equal(transfer.state, "uploading");
    const before = transfer.files.get(created.fileId).chunks.size;
    assert.ok(before >= 1 && before < 9, `expected a partial upload, had ${before} chunks`);

    const result = await uploadAttachment(cfg, {
      name: "abort.bin",
      data: new Blob([payload]),
      resume: { transferId: created.transferId, fileId: created.fileId },
    });
    assert.equal(result.transferId, created.transferId);
    assert.equal(result.resumed, true);
    const putsAfter = server.log.filter((entry) => entry.method === "PUT" && entry.path.includes(created.fileId)).length;
    assert.equal(putsAfter - before, 9 - before, "only the chunks that were still missing were uploaded");
    assert.ok(server.storedFile(created.transferId, created.fileId).equals(payload));
    assert.equal(server.transfers.get(created.transferId).state, "available");
  } finally {
    await server.close();
  }
});

test("a premature complete (409 pending_files) re-uploads the missing chunk and succeeds", async () => {
  const server = await startFakeSendwerk({ chunkSize: 1024, putDelayMs: 0, incompleteOnce: true });
  try {
    const payload = crypto.randomBytes(3 * 1024 + 100);
    const result = await uploadAttachment(
      { baseUrl: server.baseUrl, apiKey: "test-key" },
      { name: "twice.bin", data: new Blob([payload]), parallel: 2 },
    );
    assert.equal(server.transfers.get(result.transferId).state, "available");
    const puts = server.log.filter((entry) => entry.method === "PUT");
    assert.equal(puts.length, 5, "4 chunks plus one re-upload after the 409");
    assert.ok(server.storedFile(result.transferId, result.fileId).equals(payload));

    const completes = server.log.filter((entry) => entry.method === "POST" && entry.path.endsWith("/complete"));
    assert.equal(completes.length, 2);
  } finally {
    await server.close();
  }
});

test("a failed chunk PUT (503) is retried and succeeds", async () => {
  const server = await startFakeSendwerk({ chunkSize: 1024, putDelayMs: 0 });
  try {
    server.config.failPuts.set("fi1:1", 2);
    const payload = crypto.randomBytes(2 * 1024 + 10);
    const result = await uploadAttachment(
      { baseUrl: server.baseUrl, apiKey: "test-key" },
      { name: "retry.bin", data: new Blob([payload]) },
    );
    assert.equal(server.transfers.get(result.transferId).state, "available");
    const chunk1Puts = server.log.filter((entry) => entry.method === "PUT" && entry.path.endsWith("/chunk/1"));
    assert.equal(chunk1Puts.length, 3, "two failures and one success for chunk 1");
    assert.ok(server.storedFile(result.transferId, result.fileId).equals(payload));
  } finally {
    await server.close();
  }
});

test("a zero-byte file creates no chunk uploads and completes with the empty digest", async () => {
  const server = await startFakeSendwerk({ chunkSize: 1024, putDelayMs: 0 });
  try {
    const result = await uploadAttachment(
      { baseUrl: server.baseUrl, apiKey: "test-key" },
      { name: "empty.txt", data: new Blob([]) },
    );
    assert.equal(result.chunks, 0);
    assert.equal(result.sha256, "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
    assert.equal(server.log.filter((entry) => entry.method === "PUT").length, 0);
    assert.equal(server.transfers.get(result.transferId).state, "available");
    assert.equal(server.storedFile(result.transferId, result.fileId).length, 0);
  } finally {
    await server.close();
  }
});

test("access-code fallback sends ?code= and no Authorization header", async () => {
  const server = await startFakeSendwerk({ chunkSize: 1024, putDelayMs: 0, auth: "code", accessCode: "geheim" });
  try {
    const cfg = normalizeConfig({ baseUrl: server.baseUrl, accessCode: "geheim" });
    const payload = Buffer.from("hello world");
    const result = await uploadAttachment(cfg, { name: "code.txt", data: new Blob([payload]) });
    assert.equal(server.transfers.get(result.transferId).state, "available");
    const apiCalls = server.log.filter((entry) => entry.path.startsWith("/rest/"));
    assert.ok(apiCalls.length > 0);
    assert.ok(apiCalls.every((entry) => entry.search === "?code=geheim"));
    assert.ok(apiCalls.every((entry) => entry.authorization === null));
  } finally {
    await server.close();
  }
});

test("errors map to readable SendwerkError messages", async () => {
  const server = await startFakeSendwerk({ chunkSize: 1024, putDelayMs: 0 });
  try {
    await assert.rejects(
      createTransfer({ baseUrl: server.baseUrl, apiKey: "wrong-key" }, { validityDays: 1 }),
      (error) => {
        assert.ok(error instanceof SendwerkError);
        assert.equal(error.status, 401);
        assert.match(error.message, /API key/i);
        return true;
      },
    );

    // Direct digest mismatch on complete.
    const cfg = { baseUrl: server.baseUrl, apiKey: "test-key" };
    const transfer = await createTransfer(cfg, { validityDays: 1 });
    const added = await addFile(cfg, transfer.id, { name: "d.bin", size: 3 });
    const payload = Buffer.from("abc");
    await uploadChunks(cfg, {
      transferId: transfer.id,
      fileId: added.fileId,
      buffer: payload,
      chunkSize: added.chunkSize,
      size: 3,
      indices: [0],
    });
    await assert.rejects(
      completeTransfer(cfg, transfer.id, { [added.fileId]: "0".repeat(64) }),
      (error) => {
        assert.equal(error.code, "digest_mismatch");
        assert.equal(error.status, 422);
        assert.match(error.message, /SHA-256/);
        return true;
      },
    );

    await assert.rejects(
      uploadAttachment({ baseUrl: "http://127.0.0.1:1", apiKey: "k" }, { name: "x", data: new Blob(["x"]) }),
      (error) => error instanceof SendwerkError && /Could not reach/.test(error.message),
    );
    await assert.rejects(
      testConnection({ baseUrl: server.baseUrl, apiKey: "" }),
      /API key/,
    );
  } finally {
    await server.close();
  }
});

test("testConnection creates and removes an empty transfer", async () => {
  const server = await startFakeSendwerk({ chunkSize: 1024, putDelayMs: 0 });
  try {
    const result = await testConnection({ baseUrl: server.baseUrl, apiKey: "test-key" });
    assert.equal(result.ok, true);
    assert.equal(server.transfers.size, 0);
    assert.ok(server.log.some((entry) => entry.method === "DELETE"));
  } finally {
    await server.close();
  }
});

test("deleteTransfer treats 404 as already gone", async () => {
  const server = await startFakeSendwerk({ chunkSize: 1024, putDelayMs: 0 });
  try {
    const cfg = { baseUrl: server.baseUrl, apiKey: "test-key" };
    const transfer = await createTransfer(cfg, { validityDays: 1 });
    assert.equal(await deleteTransfer(cfg, transfer.id), true);
    assert.equal(await deleteTransfer(cfg, transfer.id), false);
  } finally {
    await server.close();
  }
});
