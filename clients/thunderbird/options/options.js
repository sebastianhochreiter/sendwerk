// Settings page for one Sendwerk cloud file account.
// Thunderbird loads management_url with ?accountId=<cloudFileAccountId>.

import {
  DEFAULT_BASE_URL,
  DEFAULT_VALIDITY_DAYS,
  normalizeConfig,
  originPattern,
  parseRecipients,
  parseValidityDays,
  testConnection,
} from "../lib/sendwerk.js";

const params = new URLSearchParams(location.search);
let accountId = params.get("accountId");

const $ = (id) => document.getElementById(id);

const DEFAULTS = {
  baseUrl: DEFAULT_BASE_URL,
  apiKey: "",
  accessCode: "",
  validityDays: DEFAULT_VALIDITY_DAYS,
  recipients: [],
  description: "",
};

function setStatus(text, kind = "") {
  const el = $("status");
  el.textContent = text;
  el.classList.toggle("error", kind === "error");
  el.classList.toggle("ok", kind === "ok");
}

async function resolveAccountId() {
  if (accountId) return accountId;
  try {
    const accounts = await browser.cloudFile.getAllAccounts();
    if (accounts.length) {
      accountId = accounts[0].id;
      return accountId;
    }
  } catch (error) {
    console.warn("Sendwerk: could not list cloud file accounts:", error?.message || error);
  }
  accountId = "default";
  return accountId;
}

async function loadAccount() {
  const id = await resolveAccountId();
  const { accounts = {} } = await browser.storage.local.get("accounts");
  const stored = accounts[id] || {};
  return {
    ...DEFAULTS,
    ...stored,
    recipients: Array.isArray(stored.recipients)
      ? stored.recipients
      : String(stored.recipients ?? ""),
    validityDays: stored.validityDays ?? DEFAULTS.validityDays,
  };
}

// Serialize writes so overlapping saves cannot drop a field.
let saving = Promise.resolve();
function saveAccount(patch) {
  const run = saving.then(async () => {
    const id = await resolveAccountId();
    const { accounts = {} } = await browser.storage.local.get("accounts");
    accounts[id] = { ...(accounts[id] || {}), ...patch };
    await browser.storage.local.set({ accounts });
    return accounts[id];
  });
  saving = run.catch(() => {});
  return run;
}

/** Reads and validates the form. Throws a SendwerkError with a readable message. */
function readForm() {
  const raw = {
    baseUrl: $("baseUrl").value,
    apiKey: $("apiKey").value,
    accessCode: $("accessCode").value,
    validityDays: $("validityDays").value,
    recipients: $("recipients").value,
    description: $("description").value,
  };
  const recipients = parseRecipients(raw.recipients);
  return {
    ...normalizeConfig(raw),
    recipients,
    description: raw.description.trim(),
  };
}

function fillForm(account) {
  $("baseUrl").value = account.baseUrl || DEFAULT_BASE_URL;
  $("apiKey").value = account.apiKey || "";
  $("accessCode").value = account.accessCode || "";
  $("validityDays").value = account.validityDays ?? DEFAULT_VALIDITY_DAYS;
  $("recipients").value = Array.isArray(account.recipients)
    ? account.recipients.join(", ")
    : String(account.recipients ?? "");
  $("description").value = account.description || "";
}

async function requestHostPermission(baseUrl) {
  const origins = [originPattern(baseUrl)];
  try {
    const already = await browser.permissions.contains({ origins });
    if (already) return true;
    return await browser.permissions.request({ origins });
  } catch (error) {
    console.warn("Sendwerk: permission request failed:", error?.message || error);
    return false;
  }
}

async function renderLastUpload() {
  try {
    const { lastUpload } = await browser.storage.local.get("lastUpload");
    const el = $("last-upload");
    if (!lastUpload) {
      el.textContent = "No upload in this session.";
      return;
    }
    const when = lastUpload.updatedAt ? new Date(lastUpload.updatedAt).toLocaleString() : "";
    let line;
    if (lastUpload.stage === "complete") line = `Last upload: ${lastUpload.name} — completed ${when}`;
    else if (lastUpload.stage === "failed") line = `Last upload: ${lastUpload.name} — failed: ${lastUpload.error || "unknown error"} (${when})`;
    else if (lastUpload.stage === "cancelled") line = `Last upload: ${lastUpload.name} — cancelled (${when})`;
    else line = `Last upload: ${lastUpload.name} — ${lastUpload.stage} (${when})`;
    el.textContent = line;
    el.classList.toggle("status", false);
  } catch {
    // ignore storage errors on the status line
  }
}

$("settings-form").addEventListener("submit", async (event) => {
  event.preventDefault();
  let config;
  try {
    config = readForm();
  } catch (error) {
    setStatus(error.message, "error");
    return;
  }
  $("save-btn").disabled = true;
  try {
    // Must happen while the click still counts as a user gesture.
    const granted = await requestHostPermission(config.baseUrl);
    if (!granted) {
      setStatus("Permission to contact that server was denied. Thunderbird needs it to upload attachments.", "error");
      return;
    }
    const id = await resolveAccountId();
    const saved = await saveAccount(config);
    try {
      await browser.cloudFile.updateAccount(id, { configured: true });
    } catch (error) {
      console.warn("Sendwerk: could not mark the account configured:", error?.message || error);
    }
    fillForm(saved);
    setStatus("Saved. Attach a large file and choose Sendwerk as the Filelink provider.", "ok");
    $("saved").textContent = "Saved.";
    setTimeout(() => ($("saved").textContent = ""), 4000);
  } catch (error) {
    setStatus(error?.message || String(error), "error");
  } finally {
    $("save-btn").disabled = false;
  }
});

$("test-btn").addEventListener("click", async () => {
  let config;
  try {
    config = readForm();
  } catch (error) {
    setStatus(error.message, "error");
    return;
  }
  if (!config.apiKey && !config.accessCode) {
    setStatus("Enter an API key (or the instance access code) first.", "error");
    return;
  }
  $("test-btn").disabled = true;
  setStatus("Checking server…");
  try {
    const granted = await requestHostPermission(config.baseUrl);
    if (!granted) {
      setStatus("Permission to contact that server was denied.", "error");
      return;
    }
    await testConnection(config);
    setStatus("Connection works: the server accepted the credentials. Save to use them.", "ok");
  } catch (error) {
    setStatus(error?.message || String(error), "error");
  } finally {
    $("test-btn").disabled = false;
  }
});

$("status-btn").addEventListener("click", () => {
  browser.tabs.create({ url: browser.runtime.getURL("status/status.html") });
});

browser.storage.onChanged.addListener((changes, area) => {
  if (area === "local" && changes.lastUpload) renderLastUpload();
});

(async () => {
  try {
    const account = await loadAccount();
    fillForm(account);
  } catch (error) {
    setStatus(error?.message || String(error), "error");
  }
  renderLastUpload();
})();
