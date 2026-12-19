// Background script: Thunderbird FileLink (cloudFile) provider for Sendwerk.
//
// Thunderbird 128+ ships a native WebExtension cloudFile API (manifest key
// "cloud_file", browser.cloudFile.onFileUpload, ...). No bootstrapped/XPCOM
// experiment is needed; this is a plain Manifest V2 MailExtension.

import {
  DEFAULT_BASE_URL,
  DEFAULT_VALIDITY_DAYS,
  PARALLEL_CHUNKS,
  deleteTransfer,
  isConfigured,
  normalizeConfig,
  uploadAttachment,
} from "./lib/sendwerk.js";

const MAX_STATUS_ENTRIES = 20;
const STATUS_KEEP_MS = 10 * 60 * 1000;

/** accountId:fileId -> AbortController while that upload runs. */
const controllers = new Map();
/** accountId:fileId -> live status object shown in the status popup. */
const statuses = new Map();

function uploadKey(accountId, fileId) {
  return `${accountId}:${fileId}`;
}

function pruneStatuses() {
  const now = Date.now();
  for (const [key, status] of statuses) {
    const finished = status.stage === "complete" || status.stage === "failed" || status.stage === "cancelled";
    if (finished && now - status.updatedAt > STATUS_KEEP_MS) statuses.delete(key);
  }
  while (statuses.size > MAX_STATUS_ENTRIES) {
    const oldest = [...statuses.entries()].sort((a, b) => a[1].updatedAt - b[1].updatedAt)[0];
    if (!oldest) break;
    statuses.delete(oldest[0]);
  }
}

function updateStatus(key, patch = {}) {
  const current = statuses.get(key);
  if (!current) return;
  for (const [field, value] of Object.entries(patch)) {
    if (value !== undefined) current[field] = value;
  }
  current.updatedAt = Date.now();
  if (Number.isFinite(current.totalBytes) && current.totalBytes > 0 && Number.isFinite(current.sentBytes)) {
    current.percent = Math.max(0, Math.min(100, Math.round((current.sentBytes / current.totalBytes) * 100)));
  }
  if (current.stage === "complete") {
    current.percent = 100;
    current.sentBytes = current.totalBytes;
  }
  if (current.stage === "failed" || current.stage === "cancelled") {
    // Keep the percentage reached so far.
  }
  pruneStatuses();
}

async function rememberFinal(status) {
  try {
    await browser.storage.local.set({
      lastUpload: {
        name: status.name,
        stage: status.stage,
        error: status.error || "",
        url: status.url || "",
        updatedAt: status.updatedAt,
      },
    });
  } catch (error) {
    console.warn("Sendwerk: could not store last upload status:", error?.message || error);
  }
}

/** Reads the account config from storage and returns a normalized config. */
async function loadConfig(accountId) {
  const { accounts = {} } = await browser.storage.local.get("accounts");
  const account = accounts[accountId] || {};
  const raw = {
    baseUrl: account.baseUrl || DEFAULT_BASE_URL,
    apiKey: account.apiKey || "",
    accessCode: account.accessCode || "",
    validityDays: account.validityDays ?? DEFAULT_VALIDITY_DAYS,
    recipients: account.recipients || [],
    description: account.description || "",
  };
  if (!String(raw.apiKey).trim() && !String(raw.accessCode).trim()) {
    throw new Error(
      "Sendwerk is not configured. Open the Sendwerk Filelink settings in Thunderbird and enter the server address and API key.",
    );
  }
  let cfg;
  try {
    cfg = normalizeConfig(raw);
  } catch (error) {
    throw new Error(`Sendwerk settings are not usable: ${error.message}`);
  }
  return cfg;
}

/**
 * Thunderbird keeps cloudFileAccount.configured in memory only; after every
 * start (and whenever the settings change) it has to be restored from storage,
 * otherwise the account shows a setup warning and is not offered for uploads.
 */
async function restoreConfiguredState() {
  const { accounts = {} } = await browser.storage.local.get("accounts");
  let accountList = [];
  try {
    accountList = await browser.cloudFile.getAllAccounts();
  } catch (error) {
    console.warn("Sendwerk: could not list cloud file accounts:", error?.message || error);
    return;
  }
  for (const account of accountList) {
    const configured = isConfigured(accounts[account.id]);
    if (account.configured !== configured) {
      try {
        await browser.cloudFile.updateAccount(account.id, { configured });
      } catch (error) {
        console.warn("Sendwerk: could not update account state:", error?.message || error);
      }
    }
  }
}

browser.cloudFile.onFileUpload.addListener(async (account, fileInfo, tab) => {
  const key = uploadKey(account.id, fileInfo.id);
  const controller = new AbortController();
  controllers.set(key, controller);

  const totalBytes = fileInfo.data?.size ?? 0;
  statuses.set(key, {
    key,
    accountId: account.id,
    fileId: fileInfo.id,
    name: fileInfo.name,
    stage: "starting",
    sentBytes: 0,
    totalBytes,
    percent: 0,
    chunksDone: 0,
    chunksTotal: 0,
    error: "",
    url: "",
    startedAt: Date.now(),
    updatedAt: Date.now(),
  });
  pruneStatuses();

  let inProgressKey = null;
  let resume = null;
  try {
    const config = await loadConfig(account.id);
    inProgressKey = `inprogress:${account.id}:${fileInfo.id}`;
    const { [inProgressKey]: saved } = await browser.storage.local.get(inProgressKey);
    if (
      saved?.transferId &&
      saved?.fileId &&
      saved.name === fileInfo.name &&
      Number(saved.size) === totalBytes &&
      saved.baseUrl === config.baseUrl
    ) {
      resume = { transferId: saved.transferId, fileId: saved.fileId };
    }
    // Resume hint: an interrupted upload of the same attachment continues on
    // the existing transfer, uploading only the chunks the server lists as
    // missing in GET /rest/transfer/{id}.
    const result = await uploadAttachment(config, {
      name: fileInfo.name,
      data: fileInfo.data,
      validityDays: config.validityDays,
      recipients: config.recipients,
      description: config.description,
      signal: controller.signal,
      parallel: PARALLEL_CHUNKS,
      resume,
      onProgress: (progress) => updateStatus(key, progress),
      onTransferCreated: async ({ transferId, fileId }) => {
        await browser.storage.local.set({
          [inProgressKey]: {
            transferId,
            fileId,
            name: fileInfo.name,
            size: totalBytes,
            baseUrl: config.baseUrl,
            createdAt: Date.now(),
          },
        });
      },
    });

    updateStatus(key, {
      stage: "complete",
      sentBytes: result.size,
      totalBytes: result.size,
      url: result.url,
      transferId: result.transferId,
      serverFileId: result.fileId,
      expiresAt: result.expiresAt,
    });
    await rememberFinal(statuses.get(key));

    try {
      const recordKey = `upload:${account.id}:${fileInfo.id}`;
      await browser.storage.local.set({
        [recordKey]: {
          transferId: result.transferId,
          serverFileId: result.fileId,
          name: fileInfo.name,
          url: result.url,
          createdAt: Date.now(),
        },
      });
      if (inProgressKey) await browser.storage.local.remove(inProgressKey);
    } catch (error) {
      console.warn("Sendwerk: could not store upload record:", error?.message || error);
    }

    const templateInfo = { service_name: "Sendwerk", service_url: config.baseUrl };
    const expiry = result.expiresAt ? Date.parse(result.expiresAt) : NaN;
    if (Number.isFinite(expiry)) {
      templateInfo.download_expiry_date = { timestamp: expiry, format: { dateStyle: "long" } };
    }
    return { url: result.url, templateInfo };
  } catch (error) {
    if (controller.signal.aborted || error?.name === "AbortError") {
      updateStatus(key, { stage: "cancelled", error: "" });
      await rememberFinal(statuses.get(key));
      // Best-effort cleanup: drop the half-uploaded transfer on the server so
      // it does not sit there until the sweep removes it.
      if (inProgressKey) {
        try {
          const { [inProgressKey]: saved } = await browser.storage.local.get(inProgressKey);
          if (saved?.transferId) {
            const config = await loadConfig(account.id);
            await deleteTransfer(config, saved.transferId).catch(() => {});
          }
          await browser.storage.local.remove(inProgressKey);
        } catch {
          // ignore cleanup errors; the server sweeps abandoned uploads
        }
      }
      // Thunderbird treats aborted:true like its own Cancel Upload (no alert).
      return { aborted: true };
    }
    const message = error?.message || String(error);
    updateStatus(key, { stage: "failed", error: message });
    await rememberFinal(statuses.get(key));
    console.warn("Sendwerk upload failed:", message);
    // The message is shown by Thunderbird in the compose window.
    return { error: message };
  } finally {
    controllers.delete(key);
  }
});

browser.cloudFile.onFileUploadAbort.addListener((account, fileId) => {
  controllers.get(uploadKey(account.id, fileId))?.abort();
});

browser.cloudFile.onFileDeleted.addListener(async (account, fileId) => {
  const key = uploadKey(account.id, fileId);
  statuses.delete(key);
  const recordKey = `upload:${account.id}:${fileId}`;
  const inProgressKey = `inprogress:${account.id}:${fileId}`;
  let record;
  let inProgress;
  try {
    ({ [recordKey]: record, [inProgressKey]: inProgress } = await browser.storage.local.get([recordKey, inProgressKey]));
  } catch {
    return;
  }
  const transferId = record?.transferId || inProgress?.transferId;
  const cleanupKeys = [recordKey, inProgressKey];
  if (transferId) {
    try {
      const config = await loadConfig(account.id);
      await deleteTransfer(config, transferId);
    } catch (error) {
      console.warn("Sendwerk: could not delete the transfer on the server:", error?.message || error);
      return;
    }
  }
  try {
    await browser.storage.local.remove(cleanupKeys);
  } catch {
    // ignore
  }
});

browser.cloudFile.onAccountDeleted.addListener(async (accountId) => {
  try {
    const all = await browser.storage.local.get(null);
    const accounts = all.accounts || {};
    delete accounts[accountId];
    await browser.storage.local.set({ accounts });
    const stale = Object.keys(all).filter((key) => key.startsWith(`upload:${accountId}:`));
    if (stale.length) await browser.storage.local.remove(stale);
  } catch (error) {
    console.warn("Sendwerk: could not clean up after account removal:", error?.message || error);
  }
  for (const key of [...statuses.keys()]) {
    if (key.startsWith(`${accountId}:`)) statuses.delete(key);
  }
});

browser.runtime.onMessage.addListener((message) => {
  if (!message || typeof message !== "object") return undefined;
  if (message.type === "sendwerk:status") {
    pruneStatuses();
    return Promise.resolve({
      uploads: [...statuses.values()].sort((a, b) => a.startedAt - b.startedAt),
      parallel: PARALLEL_CHUNKS,
    });
  }
  return undefined;
});

browser.storage.onChanged.addListener((changes, area) => {
  if (area === "local" && changes.accounts) {
    restoreConfiguredState().catch((error) => console.warn("Sendwerk:", error?.message || error));
  }
});

restoreConfiguredState().then(() => pruneStatuses()).catch((error) => console.warn("Sendwerk:", error?.message || error));
