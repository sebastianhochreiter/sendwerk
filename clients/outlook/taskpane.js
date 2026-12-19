/*
 * Sendwerk Outlook add-in — compose task pane logic.
 * Plain browser JavaScript, no bundler, no framework. Loaded after sha256.js.
 *
 * Flow (see crates/sendwerk-api/openapi.json):
 *   POST /rest/transfer                                {validity_days, recipients?, description?} -> {id, ...}
 *   POST /rest/transfer/{id}/file                      {name, size}                             -> {file_id, chunk_size, chunks}
 *   PUT  /rest/transfer/{id}/file/{file_id}/chunk/{i}  raw octet-stream chunk                   -> 204
 *   POST /rest/transfer/{id}/complete                  {sha256: {file_id: hex}}                 -> TransferView
 *   download link = <server>/t/<id>
 * Every request carries "Authorization: Bearer <api key>".
 */
(function () {
  "use strict";

  var DEFAULT_SERVER = "https://files.sendwerk.eu";
  var SETTINGS_KEY = "sendwerk.outlook.settings.v1";
  var VALIDITY_MIN = 1;
  var VALIDITY_MAX = 90;
  var VALIDITY_DEFAULT = 7;
  var WORKERS = 3;
  var MAX_ATTEMPTS = 4; // per chunk, for network errors, 429 and 5xx
  var MAX_DESCRIPTION = 400;
  var HASH_READ_BYTES = 4 * 1024 * 1024;

  var state = {
    settings: { server: DEFAULT_SERVER, apiKey: "", days: VALIDITY_DEFAULT, sendRecipients: false },
    attachments: [],
    busy: false,
    job: null,
    lastLink: "",
    lastExpiresAt: ""
  };

  // ------------------------------------------------------------------ helpers

  function $(id) { return document.getElementById(id); }

  function enc(part) { return encodeURIComponent(String(part)); }

  function delay(ms) { return new Promise(function (resolve) { setTimeout(resolve, ms); }); }

  function formatBytes(n) {
    n = Number(n) || 0;
    if (n < 1024) return n + " B";
    var units = ["KB", "MB", "GB", "TB"];
    var v = n, i = -1;
    do { v /= 1024; i++; } while (v >= 1024 && i < units.length - 1);
    return (v >= 10 ? v.toFixed(1) : v.toFixed(2)) + " " + units[i];
  }

  function escapeHtml(text) {
    return String(text)
      .replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;").replace(/'/g, "&#39;");
  }

  function formatExpiry(iso) {
    var d = new Date(iso);
    if (isNaN(d.getTime())) return String(iso || "");
    try {
      return d.toLocaleString(undefined, { year: "numeric", month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
    } catch (e) {
      return d.toISOString();
    }
  }

  function logLine(text) {
    var el = $("log");
    if (!el) return;
    var now = new Date();
    var stamp = ("0" + now.getHours()).slice(-2) + ":" + ("0" + now.getMinutes()).slice(-2) + ":" + ("0" + now.getSeconds()).slice(-2);
    el.textContent += (el.textContent ? "\n" : "") + stamp + " " + text;
    el.scrollTop = el.scrollHeight;
  }

  function setMessage(text, kind) {
    var el = $("message");
    el.textContent = text || "";
    el.className = "message" + (kind ? " " + kind : "");
  }

  function setSettingsHint(text, isError) {
    var el = $("settingsHint");
    el.textContent = text;
    el.style.color = isError ? "var(--danger)" : "";
  }

  // ------------------------------------------------------ Outlook accessors

  function getItem() {
    if (typeof Office === "undefined" || !Office.context || !Office.context.mailbox) return null;
    return Office.context.mailbox.item || null;
  }

  function succeeded(result) {
    if (!result) return false;
    var ok = "succeeded";
    if (typeof Office !== "undefined" && Office.AsyncResultStatus && Office.AsyncResultStatus.Succeeded) {
      ok = Office.AsyncResultStatus.Succeeded;
    }
    return result.status === ok;
  }

  function errorText(result, fallback) {
    return (result && result.error && result.error.message) || fallback || "unknown error";
  }

  function composeRecipients() {
    var item = getItem();
    if (!item) return [];
    var seen = {};
    var out = [];
    ["to", "cc", "bcc"].forEach(function (field) {
      var list = item[field];
      if (!Array.isArray(list)) return;
      list.forEach(function (entry) {
        if (!entry) return;
        var address = typeof entry === "string" ? entry : (entry.emailAddress || entry.address || "");
        address = String(address).trim();
        if (!address || address.indexOf("@") < 1) return;
        var key = address.toLowerCase();
        if (seen[key]) return;
        seen[key] = true;
        out.push(address);
      });
    });
    return out;
  }

  function composeDescription() {
    var item = getItem();
    var subject = "";
    try {
      if (item && typeof item.subject === "string") subject = item.subject;
    } catch (e) { /* subject can be unavailable while the item loads */ }
    subject = subject.replace(/\s+/g, " ").trim().slice(0, MAX_DESCRIPTION);
    return subject || "Files sent from Outlook";
  }

  // ---------------------------------------------------------------- settings

  function normalizeServer(value) {
    var s = String(value == null ? "" : value).trim();
    if (!s) return DEFAULT_SERVER;
    if (!/^https?:\/\//i.test(s)) s = "https://" + s;
    return s.replace(/\/+$/, "");
  }

  function loadSettings() {
    try {
      var raw = localStorage.getItem(SETTINGS_KEY);
      if (!raw) return;
      var parsed = JSON.parse(raw);
      if (!parsed || typeof parsed !== "object") return;
      if (typeof parsed.server === "string" && parsed.server.trim()) state.settings.server = normalizeServer(parsed.server);
      if (typeof parsed.apiKey === "string") state.settings.apiKey = parsed.apiKey;
      var days = Number(parsed.days);
      if (isFinite(days)) state.settings.days = Math.min(VALIDITY_MAX, Math.max(VALIDITY_MIN, Math.round(days)));
      state.settings.sendRecipients = !!parsed.sendRecipients;
    } catch (e) {
      logLine("Stored settings were unreadable and are ignored.");
    }
  }

  function persistSettings() {
    try {
      localStorage.setItem(SETTINGS_KEY, JSON.stringify(state.settings));
      return true;
    } catch (e) {
      setSettingsHint("Could not write to localStorage: " + (e && e.message ? e.message : e), true);
      return false;
    }
  }

  /** Reads the form. Returns settings plus `problem` (null when usable). */
  function readFormSettings(requireKey) {
    var server = normalizeServer($("server").value);
    var apiKey = $("apiKey").value.trim();
    var daysText = $("days").value.trim();
    var days = Number(daysText);
    var problem = null;
    if (!/^https?:\/\/[^/\s]+/i.test(server)) {
      problem = "The server URL must start with http:// or https://.";
    } else if (!/^https?:\/\/[^/\s]+/i.test(server) || /\s/.test(server)) {
      problem = "The server URL is not valid.";
    }
    if (!problem && requireKey && !apiKey) problem = "Enter a Sendwerk API key first.";
    if (!problem && (!Number.isInteger(days) || days < VALIDITY_MIN || days > VALIDITY_MAX)) {
      problem = "Validity must be a whole number of days between " + VALIDITY_MIN + " and " + VALIDITY_MAX + ".";
    }
    return {
      server: server,
      apiKey: apiKey,
      days: Number.isInteger(days) ? days : VALIDITY_DEFAULT,
      sendRecipients: !!$("sendRecipients").checked,
      problem: problem
    };
  }

  function fillForm() {
    $("server").value = state.settings.server;
    $("apiKey").value = state.settings.apiKey;
    $("days").value = state.settings.days;
    $("sendRecipients").checked = !!state.settings.sendRecipients;
  }

  function onSaveSettings() {
    var form = readFormSettings(false);
    if (form.problem) {
      setSettingsHint(form.problem, true);
      return;
    }
    state.settings = { server: form.server, apiKey: form.apiKey, days: form.days, sendRecipients: form.sendRecipients };
    if (!persistSettings()) return;
    $("server").value = form.server;
    $("days").value = form.days;
    $("savedHint").textContent = "Saved";
    setTimeout(function () { $("savedHint").textContent = ""; }, 2500);
    setSettingsHint("Stored in this browser profile only (localStorage).", false);
  }

  function autoSaveOnChange() {
    var form = readFormSettings(false);
    if (form.problem) {
      setSettingsHint(form.problem, true);
      return;
    }
    state.settings = { server: form.server, apiKey: form.apiKey, days: form.days, sendRecipients: form.sendRecipients };
    persistSettings();
    $("savedHint").textContent = "Saved";
    setSettingsHint("Stored in this browser profile only (localStorage).", false);
    setTimeout(function () { $("savedHint").textContent = ""; }, 2000);
  }

  function testConnection() {
    var form = readFormSettings(false);
    if (form.problem) { setSettingsHint(form.problem, true); return; }
    setSettingsHint("Contacting " + form.server + " …", false);
    fetch(form.server + "/status", { cache: "no-store" }).then(function (res) {
      if (!res.ok) throw new Error("HTTP " + res.status);
      return res.json().catch(function () { return {}; });
    }).then(function (data) {
      var version = data && data.version ? " " + data.version : "";
      setSettingsHint("Server answers" + (version ? " (Sendwerk" + version + ")" : "") + ".", false);
    }).catch(function (err) {
      setSettingsHint("Server not reachable: " + (err && err.message ? err.message : err), true);
    });
  }

  // ------------------------------------------------------------- attachments

  function setAttachments(list) {
    state.attachments = (list || []).map(function (a, i) {
      return {
        id: a.id || ("local-" + i),
        name: a.name || ("attachment-" + (i + 1)),
        size: Number(a.size) || 0,
        isInline: !!a.isInline,
        selected: !a.isInline
      };
    });
    renderAttachments();
  }

  function loadAttachments() {
    var item = getItem();
    if (!item) {
      state.attachments = [];
      renderAttachments();
      return;
    }
    if (typeof item.getAttachmentsAsync === "function") {
      item.getAttachmentsAsync(function (result) {
        if (succeeded(result)) {
          setAttachments(result.value || []);
        } else {
          logLine("getAttachmentsAsync failed: " + errorText(result));
          setAttachments(item.attachments || []);
        }
      });
    } else {
      setAttachments(item.attachments || []);
    }
  }

  function renderAttachments() {
    var list = $("attachList");
    list.textContent = "";
    var inOutlook = !!getItem();
    if (!inOutlook) {
      var note = document.createElement("div");
      note.className = "empty";
      note.textContent = "Open this pane from a mail you are composing to see its attachments.";
      list.appendChild(note);
    } else if (!state.attachments.length) {
      var empty = document.createElement("div");
      empty.className = "empty";
      empty.textContent = "No attachments in this mail yet. Add one, then press Refresh.";
      list.appendChild(empty);
    } else {
      state.attachments.forEach(function (att, index) {
        var li = document.createElement("li");
        var box = document.createElement("input");
        box.type = "checkbox";
        box.checked = !!att.selected;
        box.setAttribute("data-index", String(index));
        box.setAttribute("aria-label", "Select " + att.name);
        box.disabled = state.busy;
        var name = document.createElement("span");
        name.className = "aname";
        name.textContent = att.name;
        name.title = att.name;
        var size = document.createElement("span");
        size.className = "asize";
        size.textContent = formatBytes(att.size);
        li.appendChild(box);
        li.appendChild(name);
        if (att.isInline) {
          var badge = document.createElement("span");
          badge.className = "badge";
          badge.textContent = "inline";
          badge.title = "Inline image (for example a signature logo)";
          li.appendChild(badge);
        }
        li.appendChild(size);
        list.appendChild(li);
      });
    }
    updateAttachmentButtons();
  }

  function selectedAttachments() {
    return state.attachments.filter(function (a) { return a.selected; });
  }

  function updateAttachmentButtons() {
    var inOutlook = !!getItem();
    var selected = selectedAttachments().length;
    var uploadBtn = $("uploadAttachments");
    uploadBtn.textContent = selected
      ? "Upload selected attachments (" + selected + ")"
      : "Upload selected attachments";
    uploadBtn.disabled = state.busy || !inOutlook || selected === 0;
    $("refreshAttachments").disabled = state.busy;
    $("selectAll").disabled = state.busy || !inOutlook || state.attachments.length === 0;
    var allSelected = state.attachments.length > 0 && selected === state.attachments.length;
    $("selectAll").textContent = allSelected ? "Select none" : "Select all";
    $("filePicker").disabled = state.busy;
    updatePickedButton();
  }

  function toggleSelectAll() {
    var allSelected = state.attachments.length > 0 && selectedAttachments().length === state.attachments.length;
    state.attachments.forEach(function (a) { a.selected = !allSelected; });
    renderAttachments();
  }

  function refreshComposeInfo() {
    var item = getItem();
    var banner = $("officeBanner");
    var info = $("composeInfo");
    if (!item) {
      banner.hidden = false;
      banner.textContent = "Not running inside an Outlook compose window. Settings and local files work here, but mail attachments and inserting the link into the body need Outlook (Mailbox 1.8+).";
      info.textContent = "";
      state.attachments = [];
      renderAttachments();
      return;
    }
    banner.hidden = true;
    var subject = "";
    try { if (typeof item.subject === "string") subject = item.subject.trim(); } catch (e) { /* ignore */ }
    var recipients = composeRecipients();
    var bits = [];
    bits.push(subject ? "Subject: " + subject : "No subject yet");
    bits.push(recipients.length + (recipients.length === 1 ? " recipient" : " recipients"));
    info.textContent = bits.join(" · ");
    loadAttachments();
  }

  function base64ToBytes(b64) {
    var clean = String(b64).replace(/\s+/g, "");
    var bin = atob(clean);
    var out = new Uint8Array(bin.length);
    for (var i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
    return out;
  }

  /** Turns one attachment from the compose window into a Blob (Promise). */
  function attachmentToBlob(att) {
    return new Promise(function (resolve, reject) {
      var item = getItem();
      if (!item || typeof item.getAttachmentContentAsync !== "function") {
        reject(new Error("This Outlook version cannot read attachment contents (Mailbox 1.8 is required)."));
        return;
      }
      item.getAttachmentContentAsync(att.id, function (result) {
        if (!succeeded(result)) {
          reject(new Error("Could not read \"" + att.name + "\": " + errorText(result)));
          return;
        }
        var value = result.value || {};
        var format = String(value.format || "").toLowerCase();
        var content = value.content || "";
        try {
          if (format === "base64") {
            resolve(new Blob([base64ToBytes(content)], { type: "application/octet-stream" }));
          } else if (format === "eml") {
            resolve(new Blob([content], { type: "message/rfc822" }));
          } else if (format === "url") {
            // Reference attachments (cloud links) only work if the URL allows CORS.
            fetch(content, { credentials: "omit" }).then(function (res) {
              if (!res.ok) throw new Error("HTTP " + res.status);
              return res.blob();
            }).then(resolve, function () {
              reject(new Error("Attachment \"" + att.name + "\" is a cloud link that could not be read (CORS). Attach it as a regular file or pick it locally."));
            });
          } else {
            reject(new Error("Unsupported attachment content format \"" + format + "\" for \"" + att.name + "\"."));
          }
        } catch (err) {
          reject(new Error("Could not decode \"" + att.name + "\": " + (err && err.message ? err.message : err)));
        }
      });
    });
  }

  function attachmentSource(att) {
    return {
      kind: "attachment",
      name: att.name,
      size: att.size,
      readBlob: function () { return attachmentToBlob(att); }
    };
  }

  function localSource(file) {
    return {
      kind: "file",
      name: file.name,
      size: file.size,
      readBlob: function () { return Promise.resolve(file); }
    };
  }

  // ------------------------------------------------------------- HTTP client

  function api(settings, method, path, opts) {
    opts = opts || {};
    var headers = { "Authorization": "Bearer " + settings.apiKey, "Accept": "application/json" };
    var init = { method: method, headers: headers, cache: "no-store" };
    if (opts.json !== undefined) {
      headers["Content-Type"] = "application/json";
      init.body = JSON.stringify(opts.json);
    } else if (opts.body !== undefined) {
      init.body = opts.body;
    }
    return fetch(settings.server + path, init).then(function (res) {
      if (res.status === 204) return null;
      return res.text().then(function (text) {
        var data = null;
        if (text) {
          try { data = JSON.parse(text); } catch (e) { data = null; }
        }
        if (!res.ok) {
          var detail = data && (data.message || data.error);
          var err = new Error(detail ? detail + " (HTTP " + res.status + ")" : "Server answered HTTP " + res.status);
          err.status = res.status;
          err.data = data;
          throw err;
        }
        if (data === null && text) {
          var parseErr = new Error("The server sent an answer that is not JSON.");
          parseErr.status = res.status;
          throw parseErr;
        }
        return data;
      });
    }, function (netErr) {
      var err = new Error("Network error (" + (netErr && netErr.message ? netErr.message : "request failed") + "). Check the server URL and CORS.");
      err.network = true;
      throw err;
    });
  }

  function putWithRetry(settings, transferId, fileId, index, blob) {
    var path = "/rest/transfer/" + enc(transferId) + "/file/" + enc(fileId) + "/chunk/" + index;
    var attempt = 0;
    function go() {
      attempt++;
      return api(settings, "PUT", path, { body: blob }).catch(function (err) {
        var retriable = !err.status || err.status === 429 || err.status >= 500;
        if (!retriable || attempt >= MAX_ATTEMPTS) throw err;
        var wait = 400 * Math.pow(2, attempt - 1);
        return delay(wait).then(go);
      });
    }
    return go();
  }

  /** Runs fn over tasks with `workers` parallel lanes; stops picking new tasks after the first failure. */
  function runPool(tasks, workers, fn) {
    var next = 0;
    var failed = null;
    function lane() {
      if (failed) return Promise.reject(failed);
      if (next >= tasks.length) return Promise.resolve();
      var task = tasks[next++];
      return fn(task).then(lane, function (err) {
        failed = failed || err;
        throw err;
      });
    }
    var lanes = [];
    for (var i = 0; i < Math.min(workers, tasks.length); i++) lanes.push(lane());
    return Promise.all(lanes);
  }

  // ---------------------------------------------------------------- UI: job

  function renderJobRows(job) {
    var host = $("fileRows");
    host.textContent = "";
    job.entries.forEach(function (entry) {
      var root = document.createElement("div");
      root.className = "frow";
      var head = document.createElement("div");
      head.className = "fhead";
      var name = document.createElement("span");
      name.className = "fname";
      name.textContent = entry.name;
      name.title = entry.name;
      var pct = document.createElement("span");
      pct.className = "fpct";
      pct.textContent = "0%";
      head.appendChild(name);
      head.appendChild(pct);
      var bar = document.createElement("div");
      bar.className = "fbar";
      var fill = document.createElement("div");
      bar.appendChild(fill);
      var meta = document.createElement("div");
      meta.className = "fmeta";
      meta.textContent = formatBytes(entry.size) + " · waiting";
      root.appendChild(head);
      root.appendChild(bar);
      root.appendChild(meta);
      host.appendChild(root);
      entry.row = { root: root, pct: pct, fill: fill, meta: meta };
    });
  }

  function renderRow(entry) {
    if (!entry || !entry.job || entry.job !== state.job || !entry.row) return;
    var el = entry.row;
    var chunks = entry.chunks || 0;
    var declared = entry.fileId !== null && entry.fileId !== undefined;
    var uploadFrac = chunks > 0 ? entry.chunksDone / chunks : (declared ? 1 : 0);
    var hashFrac = chunks > 0 ? entry.hashDone / chunks : (entry.hashHex ? 1 : 0);
    var frac = entry.error ? uploadFrac : (declared ? (uploadFrac + hashFrac) / 2 : 0);
    var complete = !entry.error && declared && entry.chunksDone >= chunks && !!entry.hashHex;
    if (complete) frac = 1;
    frac = Math.max(0, Math.min(1, frac));
    el.fill.style.width = Math.round(frac * 100) + "%";
    el.pct.textContent = Math.round(frac * 100) + "%";
    if (entry.error) {
      el.meta.textContent = "Failed: " + entry.error;
    } else if (!declared) {
      el.meta.textContent = formatBytes(entry.size) + " · " + (entry.status === "reading" ? "reading…" : "waiting…");
    } else {
      var hashLabel = "SHA-256 " + entry.hashDone + "/" + chunks + (entry.hashHex ? " ✓" : "");
      if (entry.status === "completing") hashLabel = "SHA-256 ✓";
      var uploadLabel = entry.chunksDone >= chunks && chunks > 0 ? "Chunks " + chunks + "/" + chunks + " ✓" : "Chunks " + entry.chunksDone + "/" + chunks;
      if (chunks === 0) uploadLabel = "Empty file";
      el.meta.textContent = formatBytes(entry.size) + " · " + uploadLabel + " · " + hashLabel;
    }
    el.root.classList.toggle("failed", !!entry.error);
    el.root.classList.toggle("done", complete);
    if (complete) el.pct.textContent = "100%";
  }

  function updateProgress(job) {
    if (!job || job !== state.job) return;
    var total = job.totalBytes || 0;
    var frac = total > 0 ? job.sentBytes / total : (job.completed ? 1 : 0);
    if (job.completed) frac = 1;
    frac = Math.max(0, Math.min(1, frac));
    $("overallFill").style.width = Math.round(frac * 100) + "%";
    $("overallText").textContent = formatBytes(job.sentBytes) + " / " + formatBytes(total) + (job.completed ? " · complete" : "");
  }

  function showProgress(visible) {
    $("progressSection").hidden = !visible;
  }

  // ----------------------------------------------------------- upload phases

  /**
   * One job = one transfer.
   * 1. create the transfer
   * 2. read + declare every file (sequential, cheap)
   * 3. hash every file and PUT its chunks with WORKERS parallel lanes
   * 4. complete the transfer with the sha256 map
   */
  function runJob(job) {
    var settings = job.settings;
    var createBody = {
      validity_days: settings.days,
      recipients: settings.sendRecipients ? composeRecipients() : [],
      description: composeDescription()
    };

    return api(settings, "POST", "/rest/transfer", { json: createBody }).then(function (created) {
      if (!created || !created.id) throw new Error("The server did not return a transfer id.");
      job.transferId = created.id;
      logLine("Transfer " + created.id + " created (validity " + settings.days + " days).");

      return job.entries.reduce(function (chain, entry) {
        return chain.then(function () {
          if (job.cancelled) throw job.cancelled;
          entry.status = "reading";
          renderRow(entry);
          return entry.readBlob().then(function (blob) {
            if (!(blob instanceof Blob)) throw new Error("No readable data for " + entry.name + ".");
            entry.blob = blob;
            entry.size = blob.size;
            job.totalBytes = job.entries.reduce(function (sum, e) { return sum + (e.size || 0); }, 0);
            logLine("Declaring " + entry.name + " (" + formatBytes(entry.size) + ").");
            return api(settings, "POST", "/rest/transfer/" + enc(job.transferId) + "/file", {
              json: { name: entry.name, size: entry.size }
            });
          }).then(function (declared) {
            if (!declared || !declared.file_id) throw new Error("The server did not return a file_id for " + entry.name + ".");
            entry.fileId = declared.file_id;
            entry.chunkSize = Number(declared.chunk_size) || 0;
            entry.chunks = Number(declared.chunks);
            if (!(entry.chunkSize > 0) || !Number.isInteger(entry.chunks) || entry.chunks < 0) {
              // Very old servers answer with file_id and chunk_size only: derive the grid.
              entry.chunks = entry.chunkSize > 0 ? Math.ceil(entry.size / entry.chunkSize) : 0;
            }
            if (entry.chunks > 0 && entry.chunkSize * entry.chunks < entry.size) {
              entry.chunks = Math.ceil(entry.size / entry.chunkSize);
            }
            entry.status = "uploading";
            renderRow(entry);
            logLine(entry.name + ": file_id " + entry.fileId + ", " + entry.chunks + " chunks of " + formatBytes(entry.chunkSize) + ".");
          });
        });
      }, Promise.resolve());
    }).then(function () {
      // Phase 3: hashing and chunk uploads run side by side.
      var hashPromises = job.entries.map(function (entry) { return hashEntry(job, entry); });
      var tasks = [];
      job.entries.forEach(function (entry) {
        for (var i = 0; i < entry.chunks; i++) {
          tasks.push({
            entry: entry,
            index: i,
            start: i * entry.chunkSize,
            end: Math.min((i + 1) * entry.chunkSize, entry.size)
          });
        }
      });
      var uploads = runPool(tasks, WORKERS, function (task) { return uploadChunk(job, task); });
      return Promise.all([uploads, Promise.all(hashPromises)]);
    }).then(function () {
      if (job.cancelled) throw job.cancelled;
      var hashes = {};
      job.entries.forEach(function (entry) {
        if (!entry.hashHex) throw new Error("SHA-256 is missing for " + entry.name + ".");
        hashes[entry.fileId] = entry.hashHex;
      });
      job.entries.forEach(function (entry) { entry.status = "completing"; renderRow(entry); });
      logLine("All chunks uploaded, closing transfer " + job.transferId + ".");
      return api(settings, "POST", "/rest/transfer/" + enc(job.transferId) + "/complete", { json: { sha256: hashes } });
    });
  }

  /** Incremental SHA-256 over the blob, one hash block at a time, updating the row. */
  function hashEntry(job, entry) {
    if (job.cancelled) return Promise.resolve();
    var hasher = new Sha256();
    entry.hashDone = 0;
    if (entry.chunks === 0) {
      hasher.update(new Uint8Array(0));
      entry.hashHex = hasher.hex();
      renderRow(entry);
      return Promise.resolve();
    }
    // Read at most HASH_READ_BYTES per step (or one chunk when chunks are
    // bigger) and map the bytes hashed onto the chunk counter for the row.
    var step = Math.min(Math.max(entry.chunkSize, 1) * 8, HASH_READ_BYTES);
    function next(offset) {
      if (job.cancelled) return Promise.resolve();
      if (offset >= entry.size) {
        entry.hashHex = hasher.hex();
        entry.hashDone = entry.chunks;
        renderRow(entry);
        return Promise.resolve();
      }
      var end = Math.min(offset + step, entry.size);
      return entry.blob.slice(offset, end).arrayBuffer().then(function (buf) {
        hasher.update(new Uint8Array(buf));
        entry.hashDone = entry.size > 0
          ? Math.min(entry.chunks, Math.floor((end / entry.size) * entry.chunks))
          : entry.chunks;
        renderRow(entry);
        return next(end);
      });
    }
    return next(0).catch(function (err) {
      throw new Error("SHA-256 failed for " + entry.name + ": " + (err && err.message ? err.message : err));
    });
  }

  function uploadChunk(job, task) {
    if (job.cancelled) throw job.cancelled;
    var entry = task.entry;
    if (task.end <= task.start) {
      entry.chunksDone += 1;
      renderRow(entry);
      return Promise.resolve();
    }
    var blob = entry.blob.slice(task.start, task.end);
    return putWithRetry(job.settings, job.transferId, entry.fileId, task.index, blob).then(function () {
      entry.chunksDone += 1;
      job.sentBytes += blob.size;
      updateProgress(job);
      renderRow(entry);
    }, function (err) {
      entry.error = err && err.message ? err.message : String(err);
      renderRow(entry);
      throw new Error("Chunk " + (task.index + 1) + " of \"" + entry.name + "\": " + entry.error);
    });
  }

  // ------------------------------------------------------------ job results

  function resetResults() {
    $("resultSection").hidden = true;
    $("linkInput").value = "";
    $("resultHint").textContent = "";
    $("bodyStatus").textContent = "";
    $("fileRows").textContent = "";
    $("overallFill").style.width = "0%";
    $("overallText").textContent = "";
    state.lastLink = "";
    state.lastExpiresAt = "";
  }

  function onJobDone(job, view) {
    job.completed = true;
    var id = (view && view.id) || job.transferId;
    var link = job.settings.server + "/t/" + enc(id);
    var expiresAt = (view && view.expires_at) || "";
    state.lastLink = link;
    state.lastExpiresAt = expiresAt;
    job.entries.forEach(function (entry) { entry.status = "done"; renderRow(entry); });
    updateProgress(job);

    $("resultSection").hidden = false;
    $("linkInput").value = link;
    var until = expiresAt ? formatExpiry(expiresAt) : "";
    $("resultHint").textContent = job.entries.length + (job.entries.length === 1 ? " file" : " files") +
      " · " + formatBytes(job.totalBytes) + (until ? " · link valid until " + until : "");
    setMessage("Upload complete. The download link is ready.", "ok");
    logLine("Complete. Link: " + link);

    if (!getItem()) {
      $("bodyStatus").textContent = "Not in Outlook: copy the link and paste it into your mail.";
      return;
    }
    $("bodyStatus").textContent = "Inserting the link into the mail body…";
    insertLinkIntoBody(link, expiresAt).then(function (outcome) {
      $("bodyStatus").textContent = outcome === "present"
        ? "The link is already in the mail body."
        : "Link inserted into the mail body.";
    }, function (err) {
      $("bodyStatus").textContent = "Could not insert the link automatically: " + (err && err.message ? err.message : err);
    });
  }

  function onJobFailed(job, err) {
    var text = err && err.message ? err.message : String(err);
    job.entries.forEach(function (entry) {
      if (!entry.error && entry.status !== "done" && !perEntryComplete(entry)) {
        entry.error = text;
        renderRow(entry);
      }
    });
    setMessage("Upload failed: " + text, "error");
    logLine("Failed: " + text);
  }

  function perEntryComplete(entry) {
    return entry.fileId != null && !!entry.hashHex && entry.chunksDone >= (entry.chunks || 0) && !entry.error;
  }

  function startUpload(sources) {
    if (state.busy) return;
    if (!sources || !sources.length) {
      setMessage("Nothing selected to upload.", "warn");
      return;
    }
    var settings = readFormSettings(true);
    if (settings.problem) {
      setMessage(settings.problem, "error");
      return;
    }
    // Keep the stored settings in sync with what is being used.
    state.settings = { server: settings.server, apiKey: settings.apiKey, days: settings.days, sendRecipients: settings.sendRecipients };
    persistSettings();

    state.busy = true;
    setMessage("", "");
    resetResults();
    showProgress(true);

    var entries = sources.map(function (src, i) {
      return {
        index: i,
        name: src.name,
        size: src.size,
        readBlob: src.readBlob,
        blob: null,
        fileId: null,
        chunkSize: 0,
        chunks: 0,
        chunksDone: 0,
        hashDone: 0,
        hashHex: null,
        status: "queued",
        error: null,
        row: null,
        job: null
      };
    });
    var job = {
      settings: settings,
      entries: entries,
      transferId: null,
      cancelled: null,
      completed: false,
      totalBytes: entries.reduce(function (sum, e) { return sum + (e.size || 0); }, 0),
      sentBytes: 0
    };
    entries.forEach(function (entry) { entry.job = job; });
    state.job = job;
    renderJobRows(job);
    updateProgress(job);
    updateAttachmentButtons();
    updateBusyUi();

    runJob(job).then(function (view) {
      state.busy = false;
      updateBusyUi();
      onJobDone(job, view);
    }, function (err) {
      job.cancelled = err || new Error("cancelled");
      state.busy = false;
      updateBusyUi();
      onJobFailed(job, err);
    });
  }

  function updateBusyUi() {
    $("uploadPicked").disabled = state.busy || !($("filePicker").files && $("filePicker").files.length);
    $("refreshAttachments").disabled = state.busy;
    $("filePicker").disabled = state.busy;
    renderAttachments();
  }

  // --------------------------------------------------------------- mail body

  function buildLinkHtml(url, expiresAt) {
    var safe = escapeHtml(url);
    var until = expiresAt ? formatExpiry(expiresAt) : "";
    var note = until ? '<br><span style="color:#5c6673;font-size:12px">Link valid until ' + escapeHtml(until) + ".</span>" : "";
    return '<p style="margin:16px 0 0;font-family:Segoe UI,Arial,sans-serif;font-size:14px;color:#151a1f">' +
      '<strong>Download:</strong> <a href="' + safe + '">' + safe + "</a>" + note + "</p>";
  }

  /** Appends the link to the HTML body via body.getAsync + body.setAsync. Resolves with "inserted" or "present". */
  function insertLinkIntoBody(url, expiresAt) {
    return new Promise(function (resolve, reject) {
      var item = getItem();
      if (!item || !item.body || typeof item.body.getAsync !== "function" || typeof item.body.setAsync !== "function") {
        reject(new Error("The mail body is not available in this host."));
        return;
      }
      var coercion = (typeof Office !== "undefined" && Office.CoercionType && Office.CoercionType.Html) || "html";
      item.body.getAsync(coercion, function (res) {
        if (!succeeded(res)) {
          reject(new Error("Could not read the mail body: " + errorText(res)));
          return;
        }
        var current = (res && typeof res.value === "string") ? res.value : "";
        if (current.indexOf(url) !== -1 || current.indexOf(escapeHtml(url)) !== -1) {
          resolve("present");
          return;
        }
        var snippet = buildLinkHtml(url, expiresAt);
        var lower = current.toLowerCase();
        var cut = lower.lastIndexOf("</body>");
        var next = cut >= 0 ? current.slice(0, cut) + snippet + current.slice(cut) : current + snippet;
        item.body.setAsync(next, { coercionType: coercion }, function (setRes) {
          if (succeeded(setRes)) resolve("inserted");
          else reject(new Error("Could not change the mail body: " + errorText(setRes)));
        });
      });
    });
  }

  function onInsertLink() {
    if (!state.lastLink) return;
    if (!getItem()) {
      $("bodyStatus").textContent = "Not in Outlook: copy the link and paste it into your mail.";
      return;
    }
    $("bodyStatus").textContent = "Inserting the link into the mail body…";
    insertLinkIntoBody(state.lastLink, state.lastExpiresAt).then(function (outcome) {
      $("bodyStatus").textContent = outcome === "present"
        ? "The link is already in the mail body."
        : "Link inserted into the mail body.";
    }, function (err) {
      $("bodyStatus").textContent = "Could not insert the link: " + (err && err.message ? err.message : err);
    });
  }

  function onCopyLink() {
    var input = $("linkInput");
    var link = input.value;
    if (!link) return;
    function fallback() {
      input.focus();
      input.select();
      var ok = false;
      try { ok = document.execCommand("copy"); } catch (e) { ok = false; }
      $("bodyStatus").textContent = ok ? "Link copied." : "Copy failed — select the link and copy it manually.";
    }
    if (navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
      navigator.clipboard.writeText(link).then(function () {
        $("bodyStatus").textContent = "Link copied.";
      }, fallback);
    } else {
      fallback();
    }
  }

  // --------------------------------------------------------------- UI events

  function updatePickedButton() {
    var picker = $("filePicker");
    var files = picker.files ? Array.prototype.slice.call(picker.files) : [];
    var btn = $("uploadPicked");
    btn.disabled = state.busy || files.length === 0;
    $("pickedHint").textContent = files.length
      ? files.length + (files.length === 1 ? " file" : " files") + " · " + formatBytes(files.reduce(function (sum, f) { return sum + f.size; }, 0))
      : "";
  }

  function onUploadPicked() {
    var picker = $("filePicker");
    var files = picker.files ? Array.prototype.slice.call(picker.files) : [];
    if (!files.length) {
      setMessage("Pick one or more files first.", "warn");
      return;
    }
    var sources = files.map(localSource);
    startUpload(sources);
    // The File objects stay referenced by the job; clear the picker so the same
    // selection is not uploaded twice by accident.
    try { picker.value = ""; } catch (e) { /* ignore */ }
    updatePickedButton();
  }

  function onUploadAttachments() {
    var selected = selectedAttachments();
    if (!selected.length) {
      setMessage("Select at least one attachment.", "warn");
      return;
    }
    startUpload(selected.map(attachmentSource));
  }

  function bindEvents() {
    $("saveSettings").addEventListener("click", onSaveSettings);
    ["server", "apiKey", "days", "sendRecipients"].forEach(function (id) {
      $(id).addEventListener("change", autoSaveOnChange);
    });
    $("testConnection").addEventListener("click", testConnection);

    $("refreshAttachments").addEventListener("click", refreshComposeInfo);
    $("selectAll").addEventListener("click", toggleSelectAll);
    $("attachList").addEventListener("change", function (event) {
      var box = event.target;
      if (!box || box.type !== "checkbox") return;
      var index = Number(box.getAttribute("data-index"));
      if (Number.isInteger(index) && state.attachments[index]) {
        state.attachments[index].selected = !!box.checked;
        updateAttachmentButtons();
      }
    });
    $("uploadAttachments").addEventListener("click", onUploadAttachments);

    $("filePicker").addEventListener("change", updatePickedButton);
    $("uploadPicked").addEventListener("click", onUploadPicked);

    $("copyLink").addEventListener("click", onCopyLink);
    $("insertLink").addEventListener("click", onInsertLink);
    $("linkInput").addEventListener("focus", function () { $("linkInput").select(); });
  }

  // -------------------------------------------------------------------- init

  var officeResolved = false;

  function officeReady() {
    if (officeResolved) return;
    officeResolved = true;
    refreshComposeInfo();
  }

  function init() {
    loadSettings();
    fillForm();
    bindEvents();
    renderAttachments();
    updatePickedButton();

    if (typeof Office !== "undefined" && typeof Office.onReady === "function") {
      try {
        Office.onReady(function () { officeReady(); });
        // Outside Outlook onReady may never call back; do not leave the pane blank.
        setTimeout(officeReady, 2500);
      } catch (e) {
        officeReady();
      }
    } else {
      officeReady();
    }
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", init);
  } else {
    init();
  }

  // Small surface for diagnostics and automated checks (not used by the UI).
  window.SendwerkAddin = {
    version: "1.0.0",
    refreshComposeInfo: refreshComposeInfo,
    insertLinkIntoBody: insertLinkIntoBody,
    buildLinkHtml: buildLinkHtml,
    getState: function () { return state; }
  };
})();
