// Exercises background.js end to end against a fake Thunderbird WebExtension
// API and the in-process Sendwerk REST test double (no Thunderbird required).

import test from "node:test";
import assert from "node:assert/strict";
import crypto from "node:crypto";

import { startFakeSendwerk } from "./fake-sendwerk.mjs";

function event() {
  return {
    listeners: [],
    addListener(fn) {
      this.listeners.push(fn);
    },
    async emit(...args) {
      const results = [];
      for (const listener of this.listeners) results.push(await listener(...args));
      return results;
    },
  };
}

function makeBrowser() {
  const data = {};
  const accountUpdates = [];
  const storageChanged = event();
  const local = {
    async get(keys) {
      if (keys === null || keys === undefined) return { ...data };
      if (typeof keys === "string") return keys in data ? { [keys]: data[keys] } : {};
      if (Array.isArray(keys)) {
        const out = {};
        for (const key of keys) if (key in data) out[key] = data[key];
        return out;
      }
      throw new Error("unsupported storage.get");
    },
    async set(values) {
      const changes = {};
      for (const [key, value] of Object.entries(values)) {
        changes[key] = { oldValue: data[key], newValue: value };
        data[key] = value;
      }
      await storageChanged.emit(changes, "local");
    },
    async remove(keys) {
      const changes = {};
      for (const key of Array.isArray(keys) ? keys : [keys]) {
        if (key in data) {
          changes[key] = { oldValue: data[key] };
          delete data[key];
        }
      }
      if (Object.keys(changes).length) await storageChanged.emit(changes, "local");
    },
  };

  const browser = {
    cloudFile: {
      onFileUpload: event(),
      onFileUploadAbort: event(),
      onFileDeleted: event(),
      onFileRenamed: event(),
      onAccountDeleted: event(),
      onAccountAdded: event(),
      async getAllAccounts() {
        return [{ id: "acc1", configured: false, name: "Sendwerk" }];
      },
      async updateAccount(id, patch) {
        accountUpdates.push({ id, patch });
        return { id, ...patch };
      },
    },
    storage: { local, onChanged: storageChanged },
    runtime: { onMessage: event() },
  };
  return { browser, data, accountUpdates };
}

const { browser, data, accountUpdates } = makeBrowser();
globalThis.browser = browser;

const background = await import("../background.js");

async function configure(server, extras = {}) {
  await browser.storage.local.set({
    accounts: {
      acc1: {
        baseUrl: server.baseUrl,
        apiKey: "test-key",
        validityDays: 4,
        recipients: [],
        description: "",
        ...extras,
      },
    },
  });
}

test("background restores configured state from storage", async () => {
  const server = await startFakeSendwerk({ chunkSize: 1024 * 1024, putDelayMs: 0 });
  try {
    await configure(server, { recipients: ["empf@example.org"], description: "aus Thunderbird" });
    // storage.onChanged triggered restoreConfiguredState asynchronously.
    await new Promise((resolve) => setTimeout(resolve, 20));
    assert.ok(
      accountUpdates.some((entry) => entry.id === "acc1" && entry.patch.configured === true),
      "account was marked configured",
    );

    const statusListener = browser.runtime.onMessage.listeners[0];
    assert.ok(statusListener, "status message listener registered");
    const status = await statusListener({ type: "sendwerk:status" });
    assert.ok(Array.isArray(status.uploads));
    assert.equal(status.parallel, 3);
  } finally {
    await server.close();
  }
});

test("onFileUpload uploads, reports progress/status and returns the link", async () => {
  const server = await startFakeSendwerk({ chunkSize: 1024 * 1024, putDelayMs: 5 });
  try {
    await configure(server, { recipients: ["empf@example.org"], description: "aus Thunderbird" });
    const payload = crypto.randomBytes(3 * 1024 * 1024 + 77);
    const account = { id: "acc1", name: "Sendwerk" };
    const tab = { id: 7 };
    const fileInfo = { id: 1, name: "anhang.bin", data: new Blob([payload]) };

    const results = await browser.cloudFile.onFileUpload.emit(account, fileInfo, tab);
    const result = results[0];
    assert.ok(result.url, `expected a url, got ${JSON.stringify(result)}`);
    assert.equal(result.error, undefined);
    const transferId = result.url.split("/t/")[1];
    assert.equal(server.transfers.get(transferId).state, "available");
    assert.ok(server.storedFile(transferId, `fi1`).equals(payload));
    assert.equal(result.templateInfo.service_name, "Sendwerk");
    assert.ok(result.templateInfo.download_expiry_date?.timestamp > Date.now());

    assert.ok(data["upload:acc1:1"], "upload record stored");
    assert.equal(data["upload:acc1:1"].transferId, transferId);
    assert.equal(data["inprogress:acc1:1"], undefined, "inprogress record cleared after success");
    assert.equal(data.lastUpload.stage, "complete");
    assert.equal(data.lastUpload.name, "anhang.bin");

    const status = await browser.runtime.onMessage.listeners[0]({ type: "sendwerk:status" });
    const entry = status.uploads.find((item) => item.key === "acc1:1");
    assert.ok(entry, "status entry exists");
    assert.equal(entry.stage, "complete");
    assert.equal(entry.percent, 100);
    assert.equal(entry.url, result.url);
    assert.equal(entry.error, "");

    // Removing the attachment deletes the transfer on the server.
    await browser.cloudFile.onFileDeleted.emit(account, 1, tab);
    assert.equal(server.transfers.has(transferId), false);
    assert.equal(data["upload:acc1:1"], undefined);
  } finally {
    await server.close();
  }
});

test("onFileUploadAbort cancels the upload, cleans up and returns aborted:true", async () => {
  const server = await startFakeSendwerk({ chunkSize: 1024 * 1024, putDelayMs: 80 });
  try {
    await configure(server);
    const payload = crypto.randomBytes(5 * 1024 * 1024 + 5);
    const account = { id: "acc1", name: "Sendwerk" };
    const fileInfo = { id: 2, name: "abbruch.bin", data: new Blob([payload]) };
    const uploadPromise = browser.cloudFile.onFileUpload.emit(account, fileInfo, { id: 8 });

    // Wait until at least one chunk request has reached the server.
    for (let i = 0; i < 200; i += 1) {
      if (server.log.some((entry) => entry.method === "PUT" && entry.path.includes("/chunk/"))) break;
      await new Promise((resolve) => setTimeout(resolve, 10));
    }
    await browser.cloudFile.onFileUploadAbort.emit(account, 2);
    const [result] = await uploadPromise;
    assert.deepEqual(result, { aborted: true });

    // Cleanup deletes the half-uploaded transfer and its inprogress record.
    for (let i = 0; i < 100 && Object.keys(data).some((key) => key.startsWith("inprogress:acc1:2")); i += 1) {
      await new Promise((resolve) => setTimeout(resolve, 10));
    }
    assert.equal(data["inprogress:acc1:2"], undefined);
    assert.equal([...server.transfers.values()].filter((t) => t.state === "uploading").length, 0);
    assert.equal(data.lastUpload.stage, "cancelled");
  } finally {
    await server.close();
  }
});

test("onFileUpload returns a readable error when the key is rejected", async () => {
  const server = await startFakeSendwerk({ chunkSize: 1024, putDelayMs: 0, apiKey: "the-right-key" });
  try {
    await browser.storage.local.set({
      accounts: {
        acc1: { baseUrl: server.baseUrl, apiKey: "wrong-key", validityDays: 4, recipients: [], description: "" },
      },
    });
    const [result] = await browser.cloudFile.onFileUpload.emit(
      { id: "acc1", name: "Sendwerk" },
      { id: 3, name: "fehler.bin", data: new Blob([Buffer.from("x")]) },
      { id: 9 },
    );
    assert.equal(result.aborted, undefined);
    assert.match(result.error, /API key/i);
    assert.equal(data.lastUpload.stage, "failed");
    assert.match(data.lastUpload.error, /API key/i);
  } finally {
    await server.close();
  }
});
