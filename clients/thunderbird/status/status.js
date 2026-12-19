// Upload status popup / page. Shows live progress reported by background.js
// through a runtime message; never renders server text as HTML.

const $ = (id) => document.getElementById(id);

function formatBytes(value) {
  const bytes = Number(value) || 0;
  if (bytes < 1024) return `${bytes} B`;
  const units = ["KiB", "MiB", "GiB", "TiB"];
  let amount = bytes;
  let unit = -1;
  do {
    amount /= 1024;
    unit += 1;
  } while (amount >= 1024 && unit < units.length - 1);
  return `${amount.toFixed(amount >= 100 ? 0 : amount >= 10 ? 1 : 2)} ${units[unit]}`;
}

function stageText(status) {
  switch (status.stage) {
    case "starting":
    case "preparing":
      return "Preparing…";
    case "hashing":
      return "Hashing file…";
    case "uploading": {
      const chunks = status.chunksTotal ? ` (${status.chunksDone}/${status.chunksTotal} chunks)` : "";
      return `Uploading${chunks}`;
    }
    case "completing":
      return "Finishing transfer on the server…";
    case "complete":
      return "Upload complete";
    case "cancelled":
      return "Cancelled";
    case "failed":
      return "Upload failed";
    default:
      return status.stage || "Working…";
  }
}

function renderUploads(uploads) {
  const list = $("uploads");
  const empty = $("empty");
  list.replaceChildren();
  empty.hidden = uploads.length > 0;
  if (!uploads.length) empty.textContent = "No upload in this session.";

  for (const status of uploads) {
    const item = document.createElement("li");

    const name = document.createElement("div");
    name.className = "name";
    name.textContent = status.name || "Attachment";
    item.append(name);

    const state = document.createElement("div");
    state.className = "state";
    if (status.stage === "complete") state.classList.add("ok");
    if (status.stage === "failed") state.classList.add("error");
    let text = stageText(status);
    if (status.totalBytes > 0) {
      text += ` — ${formatBytes(status.sentBytes)} of ${formatBytes(status.totalBytes)} (${status.percent ?? 0}%)`;
    }
    state.textContent = text;
    item.append(state);

    const bar = document.createElement("div");
    bar.className = "bar";
    const fill = document.createElement("span");
    fill.style.width = `${Math.max(0, Math.min(100, status.percent ?? 0))}%`;
    if (status.stage === "failed") fill.style.background = "var(--error)";
    bar.append(fill);
    item.append(bar);

    if (status.stage === "failed" && status.error) {
      const error = document.createElement("div");
      error.className = "state error";
      error.textContent = status.error;
      item.append(error);
    }
    if (status.stage === "complete" && status.url) {
      const url = document.createElement("div");
      url.className = "url";
      url.textContent = status.url;
      item.append(url);
    }

    list.append(item);
  }
}

async function poll() {
  try {
    const response = await browser.runtime.sendMessage({ type: "sendwerk:status" });
    if (response && Array.isArray(response.uploads)) renderUploads(response.uploads);
  } catch {
    // Background may be restarting; keep the last rendered state.
  }
}

async function renderLast() {
  try {
    const { lastUpload } = await browser.storage.local.get("lastUpload");
    const el = $("last");
    if (!lastUpload) {
      el.textContent = "";
      return;
    }
    const when = lastUpload.updatedAt ? new Date(lastUpload.updatedAt).toLocaleString() : "";
    el.textContent = `Last: ${lastUpload.name || "upload"} — ${lastUpload.stage}${when ? ` (${when})` : ""}`;
  } catch {
    // ignore
  }
}

browser.storage.onChanged.addListener((changes, area) => {
  if (area === "local" && changes.lastUpload) renderLast();
});

const timer = setInterval(poll, 500);
window.addEventListener("unload", () => clearInterval(timer));

poll();
renderLast();
