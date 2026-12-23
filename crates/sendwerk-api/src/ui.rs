//! The user interface.
//!
//! Two pages, because a transfer has two sides: the person sending and the
//! person receiving. Everything technical stays behind the API. The sender sees
//! files, progress and a link. The recipient sees files, sizes and a button.

const STYLE: &str = r##"
.logo{height:26px;width:auto;display:block}
.demobar{background:#0f2a24;color:#d8f0e6;font-size:13.5px;padding:9px 16px;text-align:center}
.demobar strong{color:#7fe3bb}
.shots{column-count:3;column-gap:10px;margin-top:10px}
@media(max-width:820px){.shots{column-count:2}}
.shot{display:block;position:relative;break-inside:avoid;margin:0 0 10px;border:1px solid var(--line);border-radius:10px;overflow:hidden;background:#000}
.shot img{width:100%;height:auto;display:block}
.shot .tick{position:absolute;top:8px;left:8px;width:24px;height:24px;margin:0;appearance:none;border:1px solid #fff;border-radius:7px;background:rgba(0,0,0,.45);cursor:pointer}
.shot .tick:checked{background:#127a52;border-color:#127a52}
.shot .tick:checked::after{content:"\2713";color:#fff;font-size:15px;line-height:22px;display:block;text-align:center}
.shot.picked{outline:2px solid #127a52;outline-offset:-2px}
.group{break-inside:avoid;margin:12px 0 6px;font-size:12px;letter-spacing:.04em;text-transform:uppercase;color:#666}
.shot .open{display:block;width:100%;padding:0;border:0;background:none;cursor:zoom-in}
.lightbox{position:fixed;inset:0;z-index:50;background:rgba(8,10,14,.94);display:flex;align-items:center;justify-content:center}
.lightbox[hidden]{display:none}
.lightbox img{max-width:92vw;max-height:88vh;border-radius:8px;box-shadow:0 20px 60px rgba(0,0,0,.6)}
.lightbox button{position:absolute;background:rgba(255,255,255,.12);color:#fff;border:0;border-radius:50%;width:44px;height:44px;font-size:24px;line-height:1;cursor:pointer}
.lightbox button:hover{background:rgba(255,255,255,.22)}
.lb-close{top:16px;right:16px}
.lb-prev{left:16px;top:50%;transform:translateY(-50%)}
.lb-next{right:16px;top:50%;transform:translateY(-50%)}
.lb-raw{position:absolute;bottom:14px;left:50%;transform:translateX(-50%);color:#cfe;font-size:13px}
@media(max-width:520px){.lightbox button{width:38px;height:38px;font-size:20px}}
.bar{display:flex;gap:8px;align-items:center;flex-wrap:wrap;margin-top:12px}
.bar .ghost,.bar .primary{margin:0}
.bar .picked-count{font-size:13px;color:#666}
:root{color-scheme:light;--ink:#151a1f;--muted:#5c6673;--line:#e2e6eb;--bg:#f5f6f8;
--card:#fff;--accent:#1f5eff;--accent-soft:#eef3ff;--danger:#b3261e;--ok:#137a3f}
*{box-sizing:border-box}
html,body{margin:0}
body{font:16px/1.55 -apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,Helvetica,Arial,sans-serif;
background:var(--bg);color:var(--ink);-webkit-font-smoothing:antialiased}
a{color:var(--accent)}
.wrap{max-width:760px;margin:0 auto;padding:0 20px}
header.top{padding:22px 0 0}
.brand{display:flex;align-items:center;gap:10px;font-weight:700;font-size:17px;letter-spacing:-.01em}
.mark{width:26px;height:26px;border-radius:7px;background:var(--accent);display:grid;place-items:center;color:#fff;font-size:14px;font-weight:700}
.lang{margin-left:auto;font-size:13px;color:var(--muted)}
.lang a{color:inherit;text-decoration:none;padding:4px 8px;border-radius:6px}
.lang a[aria-current]{background:#e9edf2;color:var(--ink)}
main{padding:28px 0 60px}
h1{font-size:32px;line-height:1.15;letter-spacing:-.02em;margin:0 0 8px}
.lead{color:var(--muted);margin:0 0 26px;font-size:17px}
.card{background:var(--card);border:1px solid var(--line);border-radius:14px;padding:22px}
.drop{border:1.5px dashed #c6ccd4;border-radius:12px;padding:34px 20px;text-align:center;
background:#fafbfc;transition:.15s;cursor:pointer}
.drop:hover,.drop.over{border-color:var(--accent);background:var(--accent-soft)}
.drop strong{display:block;font-size:16px;margin-bottom:4px}
.drop span{color:var(--muted);font-size:14px}
ul.files{list-style:none;margin:16px 0 0;padding:0}
ul.files li{display:flex;align-items:center;gap:12px;padding:11px 0;border-top:1px solid var(--line);font-size:15px}
ul.files li:first-child{border-top:0}
.fname{flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.fsize{color:var(--muted);font-size:13px;font-variant-numeric:tabular-nums}
.fstate{font-size:12px;color:var(--muted);min-width:74px;text-align:right}
.fstate.done{color:var(--ok)}
.fstate.fail{color:var(--danger)}
.rm{border:0;background:none;color:var(--muted);cursor:pointer;font-size:18px;line-height:1;padding:2px 4px}
.opts{display:grid;grid-template-columns:1fr 1fr;gap:14px;margin-top:18px}
label.field{display:block;font-size:13px;font-weight:600;color:var(--muted);margin-bottom:6px}
select,input[type=email],input[type=text],input[type=password]{width:100%;padding:10px 11px;font:inherit;
border:1px solid #d4d9e0;border-radius:9px;background:#fff;color:var(--ink)}
button.primary{width:100%;margin-top:20px;padding:14px;border:0;border-radius:10px;background:var(--accent);
color:#fff;font:inherit;font-weight:600;cursor:pointer;transition:.15s}
button.primary:disabled{background:#a9bcf5;cursor:default}
button.ghost{padding:10px 16px;border:1px solid var(--line);border-radius:9px;background:#fff;font:inherit;
font-weight:600;cursor:pointer;color:var(--ink);text-decoration:none;display:inline-block}
.progress{height:6px;background:#e8ecf1;border-radius:99px;overflow:hidden;margin-top:18px}
.progress>i{display:block;height:100%;width:0;background:var(--accent);transition:width .12s linear}
.hint{margin-top:10px;font-size:14px;color:var(--muted);min-height:20px}
.hint.err{color:var(--danger)}
.linkbox{display:flex;gap:8px;margin:12px 0 6px}
.linkbox input{flex:1;font-family:ui-monospace,SFMono-Regular,Menlo,monospace;font-size:14px;padding:11px}
.meta{color:var(--muted);font-size:14px;margin-top:10px}
.dl{display:flex;align-items:center;gap:14px;padding:13px 0;border-top:1px solid var(--line)}
.dl:first-of-type{border-top:0}
.dl .fname{font-weight:500}
.dl a{font-weight:600;text-decoration:none;white-space:nowrap}
footer{border-top:1px solid var(--line);padding:18px 0 34px;color:var(--muted);font-size:13px}
a.button{padding:11px 16px;border-radius:9px;background:var(--accent);color:#fff;text-decoration:none;font-weight:600;display:inline-block}
ul.transfers,ul.events{list-style:none;margin:14px 0 0;padding:0}
ul.transfers li.transfer{padding:14px 0;border-top:1px solid var(--line)}
ul.transfers li.transfer:first-child{border-top:0}
.tline{display:flex;justify-content:space-between;gap:12px;align-items:baseline}
.actions{display:flex;gap:8px;flex-wrap:wrap;margin-top:10px}
.actions input{width:auto}
button.danger{color:var(--danger);border-color:#efd3d0}
ul.events li{padding:8px 0;border-top:1px solid var(--line);font-size:14px}
ul.events li:first-child{border-top:0}
@media(max-width:520px){.opts{grid-template-columns:1fr}h1{font-size:26px}}
body .center-link{display:block;text-align:center;margin-top:10px}
body .check-line{display:flex;gap:8px;align-items:center;font-weight:600}
body .inline-form{display:inline}
body .small-button{font-size:13px;padding:6px 10px}
body .mb0{margin-bottom:0}
body .welcome{margin-bottom:16px;border-color:#bfe3d1;background:#f2fbf6}
body .resume-card{margin-bottom:16px;border-color:#cfdcff;background:#f4f7ff}
body .mr16{margin-right:16px}
body .mt0{margin-top:0}
body .mt10{margin-top:10px}
body .qr-frame{margin-top:10px;border:1px solid var(--line);border-radius:10px}
body .mt12{margin-top:12px}
body .mt14{margin-top:14px}
body .mt16{margin-top:16px}
body .mt18{margin-top:18px}
body .form-stack{margin-top:18px;display:grid;gap:10px}
body .mt20{margin-top:20px}
body .mt8{margin-top:8px}
body .no-margin{margin:0}
body .panel-heading{margin:0 0 4px;font-size:20px}
body .intro{margin:0 0 8px}
body .resume-title{margin:0;font-weight:600}
body .resume-actions{margin:14px 0 0;display:flex;gap:8px}
body .account-links{margin:16px 0 0;text-align:right}
body .invite-hint{margin:22px 0 6px;text-align:center;color:var(--muted);font-size:13px}
body .gap6{margin:6px 0 0}
body .resume-hint{margin:6px 0 0;color:var(--muted);font-size:14px}
body .gap8{margin:8px 0 0}
body .quota-input{width:84px;display:inline-block;padding:6px 8px}
"##;

const SHA256_JS: &str = r##"
class Sha256 {
  constructor() {
    this.h = new Uint32Array([0x6a09e667,0xbb67ae85,0x3c6ef372,0xa54ff53a,0x510e527f,0x9b05688c,0x1f83d9ab,0x5be0cd19]);
    this.buf = new Uint8Array(64);
    this.used = 0;
    this.bytes = 0;
  }
  _block(data, off) {
    const w = new Uint32Array(64);
    for (let i = 0; i < 16; i++) {
      const j = off + i * 4;
      w[i] = ((data[j] << 24) | (data[j+1] << 16) | (data[j+2] << 8) | data[j+3]) >>> 0;
    }
    for (let i = 16; i < 64; i++) {
      const x = w[i-15], y = w[i-2];
      const s0 = ((x >>> 7) | (x << 25)) ^ ((x >>> 18) | (x << 14)) ^ (x >>> 3);
      const s1 = ((y >>> 17) | (y << 15)) ^ ((y >>> 19) | (y << 13)) ^ (y >>> 10);
      w[i] = (w[i-16] + s0 + w[i-7] + s1) >>> 0;
    }
    let a=this.h[0], b=this.h[1], c=this.h[2], d=this.h[3], e=this.h[4], f=this.h[5], g=this.h[6], h=this.h[7];
    for (let i = 0; i < 64; i++) {
      const S1 = ((e >>> 6) | (e << 26)) ^ ((e >>> 11) | (e << 21)) ^ ((e >>> 25) | (e << 7));
      const ch = (e & f) ^ (~e & g);
      const t1 = (h + S1 + ch + SHA256_K[i] + w[i]) >>> 0;
      const S0 = ((a >>> 2) | (a << 30)) ^ ((a >>> 13) | (a << 19)) ^ ((a >>> 22) | (a << 10));
      const maj = (a & b) ^ (a & c) ^ (b & c);
      const t2 = (S0 + maj) >>> 0;
      h=g; g=f; f=e; e=(d+t1)>>>0; d=c; c=b; b=a; a=(t1+t2)>>>0;
    }
    this.h[0]=(this.h[0]+a)>>>0; this.h[1]=(this.h[1]+b)>>>0; this.h[2]=(this.h[2]+c)>>>0; this.h[3]=(this.h[3]+d)>>>0;
    this.h[4]=(this.h[4]+e)>>>0; this.h[5]=(this.h[5]+f)>>>0; this.h[6]=(this.h[6]+g)>>>0; this.h[7]=(this.h[7]+h)>>>0;
  }
  update(data) {
    let off = 0;
    this.bytes += data.length;
    if (this.used) {
      const take = Math.min(64 - this.used, data.length);
      this.buf.set(data.subarray(0, take), this.used);
      this.used += take; off += take;
      if (this.used === 64) { this._block(this.buf, 0); this.used = 0; }
    }
    while (data.length - off >= 64) { this._block(data, off); off += 64; }
    if (off < data.length) { this.buf.set(data.subarray(off), 0); this.used = data.length - off; }
  }
  hex() {
    const bits = this.bytes * 8;
    const tail = new Uint8Array(128);
    tail.set(this.buf.subarray(0, this.used), 0);
    tail[this.used] = 0x80;
    const padLen = this.used < 56 ? 64 : 128;
    const hi = Math.floor(bits / 4294967296) >>> 0;
    const lo = bits >>> 0;
    tail[padLen-8] = hi >>> 24; tail[padLen-7] = hi >>> 16; tail[padLen-6] = hi >>> 8; tail[padLen-5] = hi;
    tail[padLen-4] = lo >>> 24; tail[padLen-3] = lo >>> 16; tail[padLen-2] = lo >>> 8; tail[padLen-1] = lo;
    this._block(tail, 0);
    if (padLen === 128) this._block(tail, 64);
    return [...this.h].map(x => x.toString(16).padStart(8, '0')).join('');
  }
}
const SHA256_K = new Uint32Array([
  0x428a2f98,0x71374491,0xb5c0fbcf,0xe9b5dba5,0x3956c25b,0x59f111f1,0x923f82a4,0xab1c5ed5,
  0xd807aa98,0x12835b01,0x243185be,0x550c7dc3,0x72be5d74,0x80deb1fe,0x9bdc06a7,0xc19bf174,
  0xe49b69c1,0xefbe4786,0x0fc19dc6,0x240ca1cc,0x2de92c6f,0x4a7484aa,0x5cb0a9dc,0x76f988da,
  0x983e5152,0xa831c66d,0xb00327c8,0xbf597fc7,0xc6e00bf3,0xd5a79147,0x06ca6351,0x14292967,
  0x27b70a85,0x2e1b2138,0x4d2c6dfc,0x53380d13,0x650a7354,0x766a0abb,0x81c2c92e,0x92722c85,
  0xa2bfe8a1,0xa81a664b,0xc24b8b70,0xc76c51a3,0xd192e819,0xd6990624,0xf40e3585,0x106aa070,
  0x19a4c116,0x1e376c08,0x2748774c,0x34b0bcb5,0x391c0cb3,0x4ed8aa4a,0x5b9cca4f,0x682e6ff3,
  0x748f82ee,0x78a5636f,0x84c87814,0x8cc70208,0x90befffa,0xa4506ceb,0xbef9a3f7,0xc67178f2
]);

"##;

const UPLOAD_JS: &str = r##"
const PARALLEL_UPLOADS = 3;
const fmt = (n) => n < 1024 ? n + " B" : n < 1048576 ? (n/1024).toFixed(1) + " KB" :
  n < 1073741824 ? (n/1048576).toFixed(1) + " MB" : (n/1073741824).toFixed(2) + " GB";
const $ = (s) => document.querySelector(s);
// Text aus einem <template>. Ein fehlendes Template darf die Seite nicht
// mit einer Ausnahme anhalten, es faellt nur auf einen leeren Text zurueck.
const tpl = (id) => { const el = document.getElementById(id); return el ? el.content.textContent : ""; };
const scope = new URLSearchParams(location.search);
const scopeSuffix = scope.has("organization") ? ":" + scope.get("organization") + ":" + (scope.get("team") || "") : "";
const KEY = "sendwerk-pending" + scopeSuffix, KEY_SECRET = "sendwerk-pending-key" + scopeSuffix;

// Verschluesselung im Browser: AES-256-GCM je Chunk, der Schluessel steht nur im
// Teil des Links nach dem #, den ein Server nie sieht. Ein Chunk besteht aus
// 12 Byte IV, dem Geheimtext und 16 Byte Tag, also 28 Byte mehr als der Klartext.
// Die Position und die Chunk-Zahl stecken im AAD, damit der Server Chunks weder
// vertauschen noch abschneiden kann, ohne dass das Entschluesseln scheitert.
const PLAIN_CHUNK = 4 * 1024 * 1024, OVERHEAD = 28;
const enc = new TextEncoder();
const b64u = (bytes) => { let s = ""; for (const b of bytes) s += String.fromCharCode(b);
  return btoa(s).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, ""); };
const unb64u = (text) => Uint8Array.from(atob(text.replace(/-/g, "+").replace(/_/g, "/")), (c) => c.charCodeAt(0));
async function newSecret() {
  const key = await crypto.subtle.generateKey({ name: "AES-GCM", length: 256 }, true, ["encrypt", "decrypt"]);
  return { key, text: b64u(new Uint8Array(await crypto.subtle.exportKey("raw", key))) };
}
async function secretFrom(text) {
  const raw = unb64u(text);
  if (raw.length !== 32) throw new Error("the key is not 32 bytes");
  const key = await crypto.subtle.importKey("raw", raw, "AES-GCM", false, ["encrypt", "decrypt"]);
  return { key, text };
}
async function seal(secret, bytes, aad) {
  const iv = crypto.getRandomValues(new Uint8Array(12));
  const sealed = new Uint8Array(await crypto.subtle.encrypt(
    { name: "AES-GCM", iv, additionalData: enc.encode(aad) }, secret.key, bytes));
  const out = new Uint8Array(12 + sealed.length);
  out.set(iv); out.set(sealed, 12);
  return out;
}
let picked = [];
const list = $("#files"), go = $("#go"), hint = $("#hint");

function render() {
  list.innerHTML = "";
  picked.forEach((item, index) => {
    const li = document.createElement("li");
    li.innerHTML = '<span class="fname"></span><span class="fsize">' + fmt(item.file.size) +
      '</span><span class="fstate"></span><button class="rm" type="button" aria-label="remove">&times;</button>';
    li.querySelector(".fname").textContent = pathOf(item.file);
    li.querySelector(".fstate").textContent = item.label || "";
    li.querySelector(".rm").addEventListener("click", () => {
      if (item.busy) return;
      picked.splice(index, 1);
      render();
    });
    list.appendChild(li);
  });
  go.disabled = picked.length === 0 || picked.some((i) => i.busy);
  $("#summary").textContent = picked.length
    ? picked.length + " · " + fmt(picked.reduce((a, i) => a + i.file.size, 0))
    : "";
}

// Ein Ordner kommt als webkitRelativePath ("urlaub/strand.jpg"), einzelne
// Dateien ohne. Der Pfad ist der Name, damit Gruppen auf der Downloadseite
// wiedererkennbar sind.
const pathOf = (file) => file.webkitRelativePath || file.name;

function add(files) {
  for (const file of files) {
    if (picked.some((i) => pathOf(i.file) === pathOf(file) && i.file.size === file.size)) continue;
    picked.push({ file, busy: false, label: "" });
  }
  render();
}

function syncE2ee() {
  $("#e2ee-hint").hidden = !$("#e2ee").checked;
  $("#recipients").disabled = $("#e2ee").checked;
}
$("#e2ee").addEventListener("change", syncE2ee);
syncE2ee();
$("#drop").addEventListener("click", () => $("#file").click());
$("#pickdir").addEventListener("click", (e) => { e.preventDefault(); $("#dir").click(); });
$("#dir").addEventListener("change", (e) => add(e.target.files));
$("#file").addEventListener("change", (e) => add(e.target.files));
["dragover", "dragenter"].forEach((t) => $("#drop").addEventListener(t, (e) => {
  e.preventDefault(); $("#drop").classList.add("over");
}));
["dragleave", "drop"].forEach((t) => $("#drop").addEventListener(t, (e) => {
  e.preventDefault(); $("#drop").classList.remove("over");
}));
$("#drop").addEventListener("drop", (e) => add(e.dataTransfer.files));
$("#drop").addEventListener("keydown", (e) => { if (e.key === "Enter" || e.key === " ") $("#file").click(); });

function remember(id, entries, secretText) {
  try { localStorage.setItem(KEY, JSON.stringify({ id, entries, encrypted: !!secretText, at: Date.now() })); } catch {}
  // The key never goes to localStorage; sessionStorage lasts for this tab.
  try {
    if (secretText) sessionStorage.setItem(KEY_SECRET, secretText);
    else sessionStorage.removeItem(KEY_SECRET);
  } catch {}
}
function forget() {
  try { localStorage.removeItem(KEY); sessionStorage.removeItem(KEY_SECRET); } catch {}
}

async function hashFile(file) {
  const hasher = new Sha256();
  const step = 4 * 1024 * 1024;
  for (let offset = 0; offset < file.size; offset += step) {
    const part = new Uint8Array(await file.slice(offset, Math.min(offset + step, file.size)).arrayBuffer());
    hasher.update(part);
  }
  return hasher.hex();
}

async function send(transferId, entries, secret) {
  const view = await get("rest/transfer/" + transferId);
  const total = picked.reduce((a, i) => a + i.file.size, 0);
  const hashes = {};
  let sent = 0;
  let sentAtStart = 0;

  $("#progress").hidden = false;
  $("#bar").style.width = "0%";
  $("#pause").hidden = false;
  startedAt = Date.now();

  for (let index = 0; index < picked.length; index++) {
    const item = picked[index];
    const entry = entries.find((e) => e.name === pathOf(item.file) && e.size === item.file.size) ||
      view.files.find((f) => f.name === pathOf(item.file));
    if (!entry) continue;

    item.busy = true;
    render();

    const missing = view.files.find((f) => f.id === entry.file_id).missing;
    const doneBefore = entry.chunks - missing.length;
    if (!secret) {
      hashes[entry.file_id] = await hashFile(item.file);
    }
    sent += doneBefore * entry.chunk_size;
    if (index === 0) sentAtStart = sent;
    item.label = Math.round((doneBefore / entry.chunks) * 100) + " %";
    let finished = doneBefore;

    // Plain uploads run in parallel; fresh encrypted uploads hash the exact
    // ciphertext in order before finalisation.
    const cipherHash = secret && doneBefore === 0 ? new Sha256() : null;
    const controller = new AbortController();
    const uploadOne = async (part) => {
      await whilePaused(controller.signal);
      let blob;
      if (secret) {
        const plainSize = entry.chunk_size - OVERHEAD;
        const start = part * plainSize;
        const plain = new Uint8Array(await item.file.slice(start, Math.min(start + plainSize, item.file.size)).arrayBuffer());
        blob = new Blob([await seal(secret, plain, "chunk|" + transferId + "|" + entry.file_id + "|" + part + "|" + entry.chunks)]);
      } else {
        const start = part * entry.chunk_size;
        blob = item.file.slice(start, Math.min(start + entry.chunk_size, item.file.size));
      }
      if (cipherHash) cipherHash.update(new Uint8Array(await blob.arrayBuffer()));
      await putWithRetry("rest/transfer/" + transferId + "/file/" + entry.file_id + "/chunk/" + part, blob, item, controller.signal);
      sent += blob.size;
      finished += 1;
      $("#bar").style.width = Math.min(100, Math.round((sent / total) * 100)) + "%";
      item.label = Math.round((finished / entry.chunks) * 100) + " %";
      showSpeed(sent - sentAtStart, total - sent);
      render();
    };
    const workers = cipherHash ? 1 : Math.min(PARALLEL_UPLOADS, Math.max(1, missing.length));
    let next = 0, failure = null;
    await Promise.all(Array.from({ length: workers }, async () => {
      try {
        while (!failure && next < missing.length) await uploadOne(missing[next++]);
      } catch (error) {
        failure ??= error;
        controller.abort(failure);
      }
    }));
    if (failure) throw failure;
    if (cipherHash) hashes[entry.file_id] = cipherHash.hex();

    item.busy = false;
    item.label = tpl("label_done");
    render();
  }

  $("#pause").hidden = true;
  paused = false;
  const done = await post("rest/transfer/" + transferId + "/complete", { sha256: hashes });
  forget();
  show(done, secret ? secret.text : null);
  hint.textContent = tpl("done_text");
  picked = [];
  render();
}

go.addEventListener("click", async () => {
  go.disabled = true;
  hint.className = "hint";
  hint.textContent = "";
  $("#result").hidden = true;

  try {
    const recipients = ($("#recipients").value || "").split(",").map((s) => s.trim()).filter(Boolean);
    const secret = $("#e2ee").checked ? await newSecret() : null;
    const transfer = await post("rest/transfer", {
      validity_days: Number($("#days").value),
      organization_id: new URLSearchParams(location.search).get("organization"),
      team_id: new URLSearchParams(location.search).get("team"),
      max_downloads: Number($("#limit").value),
      encrypted: !!secret,
      recipients: secret ? [] : recipients,
      password: ($("#password").value || "").trim() || null,
      lang: document.documentElement.lang,
    });

    const entries = [];
    for (const [index, item] of picked.entries()) {
      let body = { name: pathOf(item.file), size: item.file.size };
      if (secret) {
        const parts = Math.max(1, Math.ceil(item.file.size / PLAIN_CHUNK));
        body = {
          name: b64u(await seal(secret, enc.encode(pathOf(item.file)), "name|" + transfer.id + "|" + index)),
          size: item.file.size + parts * OVERHEAD,
          chunk_size: PLAIN_CHUNK + OVERHEAD,
        };
      }
      const entry = await post("rest/transfer/" + transfer.id + "/file", body);
      entries.push({ ...entry, name: pathOf(item.file), size: item.file.size });
    }
    remember(transfer.id, entries, secret && secret.text);

    await send(transfer.id, entries, secret);
  } catch (error) {
    hint.className = "hint err";
    hint.textContent = error.message;
    picked.forEach((i) => { if (i.busy) { i.busy = false; i.label = "unterbrochen"; } });
    render();
  } finally {
    $("#progress").hidden = true;
    $("#pause").hidden = true;
    paused = false;
  }
});

// Wiederaufnahme: ein unterbrochener Transfer liegt im Speicher des Browsers.
// Die Dateien muessen erneut gewaehlt werden, weil der Browser sie nach einem
// Neuladen nicht mehr herausgibt; hochgeladen wird nur, was noch fehlt.
async function offerResume() {
  let saved = null;
  try { saved = JSON.parse(localStorage.getItem(KEY) || "null"); } catch {}
  if (!saved || !saved.id) return;
  let savedKey = null;
  if (saved.encrypted) {
    try { savedKey = sessionStorage.getItem(KEY_SECRET); } catch {}
    // Without the key in this tab the upload cannot be continued; starting over
    // is better than sending plaintext chunks into an encrypted transfer.
    if (!savedKey) { forget(); return; }
  }
  try {
    const view = await get("rest/transfer/" + saved.id);
    if (view.state !== "uploading") { forget(); return; }
    const banner = $("#resume");
    banner.hidden = false;
    $("#resume-text").textContent = tpl("resume_text")
      .replace("{n}", String(saved.entries.length));
    $("#resume-pick").addEventListener("change", async (event) => {
      const files = [...event.target.files];
      const matching = files.filter((file) =>
        saved.entries.some((e) => e.name === pathOf(file) && e.size === file.size));
      if (!matching.length) { hint.className = "hint err"; hint.textContent = tpl("files_mismatch"); return; }
      picked = matching.map((file) => ({ file, busy: false, label: "" }));
      render();
      banner.hidden = true;
      try { await send(saved.id, saved.entries, savedKey ? await secretFrom(savedKey) : null); } catch (error) {
        hint.className = "hint err"; hint.textContent = error.message;
      }
    });
    $("#resume-continue").addEventListener("click", () => $("#resume-pick").click());
    $("#resume-discard").addEventListener("click", () => { forget(); banner.hidden = true; });
  } catch { forget(); }
}

function show(transfer, secretText) {
  let url = new URL("t/" + transfer.id, location.href).href;
  if (secretText) url += "#k=" + secretText;
  $("#result").hidden = false;
  $("#link").value = url;
  $("#meta").textContent = tpl("meta_text")
    .replace("{date}", new Date(transfer.expires_at).toLocaleDateString(document.documentElement.lang));
  $("#open").href = url;
  // The QR code is made on the server, which must not see the key.
  $("#qr").hidden = !!secretText;
  if (!secretText) $("#qr").src = new URL("t/" + transfer.id + "/qr.svg", location.href).href;
  $("#copy").onclick = async () => {
    try { await navigator.clipboard.writeText(url); $("#copy").textContent = tpl("copied"); }
    catch { $("#link").select(); }
  };
}

async function get(path) {
  const response = await fetch(path, { headers: { accept: "application/json" } });
  if (!response.ok) throw new Error(await describe(response));
  return response.json();
}
async function post(path, body) {
  const response = await fetch(path, {
    method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body),
  });
  if (!response.ok) throw new Error(await describe(response));
  return response.json();
}
async function put(path, blob, signal) {
  const response = await fetch(path, { method: "PUT", body: blob, signal });
  if (!response.ok) {
    const error = new Error(await describe(response));
    error.status = response.status;
    error.retryAfter = Number(response.headers.get("retry-after")) || 0;
    throw error;
  }
}

// Ein Upload von Gigabytes ueberlebt ein Funkloch: bei einem Netzfehler, 429 oder
// 5xx wird derselbe Chunk wiederholt (1, 2, 4 ... bis 30 Sekunden), und ohne
// Netz wird gewartet, bis der Browser wieder online ist. Eine Absage des
// Servers (4xx) ist endgueltig, sie wird nicht wiederholt.
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const waitOnline = async (signal) => {
  while (navigator.onLine === false) {
    signal.throwIfAborted();
    await sleep(200);
  }
  signal.throwIfAborted();
};
const retryable = (error) => error.status === undefined || error.status === 429 || error.status >= 500;

async function putWithRetry(path, blob, item, signal) {
  for (let attempt = 0; ; attempt++) {
    await waitOnline(signal);
    try {
      await put(path, blob, signal);
      return;
    } catch (error) {
      if (signal.aborted || !retryable(error) || attempt >= 8) throw error;
      const wait = Math.max(error.retryAfter || 0, Math.min(30, 2 ** attempt));
      for (let left = wait; left > 0; left--) {
        signal.throwIfAborted();
        item.label = tpl("retry_text").replace("{n}", String(left));
        render();
        await sleep(1000);
      }
    }
  }
}

// Pause: der laufende Chunk wird zu Ende geschickt, danach wartet der Upload.
let paused = false;
let startedAt = 0;
async function whilePaused(signal) {
  while (paused) {
    signal.throwIfAborted();
    await sleep(200);
  }
  signal.throwIfAborted();
}
$("#pause").addEventListener("click", () => {
  paused = !paused;
  $("#pause").textContent = tpl(paused ? "continue_label" : "pause_label");
});

const clock = (seconds) => {
  const s = Math.max(0, Math.round(seconds));
  return Math.floor(s / 60) + ":" + String(s % 60).padStart(2, "0");
};
function showSpeed(bytesSoFar, bytesLeft) {
  const seconds = (Date.now() - startedAt) / 1000;
  if (seconds < 2 || bytesSoFar <= 0) return;
  const rate = bytesSoFar / seconds;
  hint.className = "hint";
  hint.textContent = tpl("eta_text")
    .replace("{speed}", fmt(rate) + "/s")
    .replace("{time}", clock(bytesLeft / rate));
}
async function describe(response) {
  try { const p = await response.json(); return p.error ? p.error : response.statusText; }
  catch { return response.status + " " + response.statusText; }
}

offerResume();
"##;

/// Copy in German and English. The project this replaces serves universities in
/// both languages, so the interface ships with both from the start.
pub struct Copy {
    pub lang: &'static str,
    pub title: &'static str,
    pub tagline: &'static str,
    pub drop_title: &'static str,
    pub drop_hint: &'static str,
    /// Der Weg zum Ordner-Upload, direkt unter dem Feld.
    pub folder_hint: &'static str,
    pub days: &'static str,
    pub day: &'static str,
    pub days_plural: &'static str,
    pub limit: &'static str,
    pub unlimited: &'static str,
    pub send: &'static str,
    pub done_text: &'static str,
    pub copy: &'static str,
    pub copied: &'static str,
    pub open: &'static str,
    pub meta_text: &'static str,
    pub footer: &'static str,
    pub download_title: &'static str,
    pub download_lead: &'static str,
    pub download_all: &'static str,
    pub valid_until: &'static str,
    pub downloads: &'static str,
    pub popup_expired: &'static str,
    pub popup_limit: &'static str,
    pub popup_closed: &'static str,
    pub popup_missing: &'static str,
    pub popup_locked: &'static str,
    pub popup_failed: &'static str,
    pub access_hint: &'static str,
    pub access_label: &'static str,
    pub access_button: &'static str,
    pub download: &'static str,
    pub link_label: &'static str,
    pub recipients: &'static str,
    pub recipients_hint: &'static str,
    pub e2ee_label: &'static str,
    pub e2ee_hint: &'static str,
    pub e2ee_download: &'static str,
    pub e2ee_failed: &'static str,
    pub e2ee_nokey: &'static str,
    pub resume_text: &'static str,
    pub resume_hint: &'static str,
    pub resume_continue: &'static str,
    pub resume_discard: &'static str,
    pub err_bad_credentials: &'static str,
    pub err_session: &'static str,
    pub err_register_invalid: &'static str,
    pub err_email_taken: &'static str,
    pub err_hash: &'static str,
    pub err_account: &'static str,
    pub err_too_many: &'static str,
    pub provider_title: &'static str,
    pub label_email: &'static str,
    pub label_password: &'static str,
    pub sign_in: &'static str,
    pub no_account: &'static str,
    pub create_account: &'static str,
    pub password_hint: &'static str,
    pub or_word: &'static str,
    pub continue_oidc: &'static str,
    pub continue_saml: &'static str,
    pub label_done: &'static str,
    pub pause_label: &'static str,
    pub continue_label: &'static str,
    pub retry_text: &'static str,
    pub eta_text: &'static str,
    pub files_mismatch: &'static str,
}

pub fn copy_for(lang: &str) -> Copy {
    if lang == "en" {
        Copy {
            lang: "en",
            title: "Send files",
            tagline: "Upload, share a link, done. Files are removed when the transfer expires.",
            drop_title: "Drop files here",
            drop_hint: "or click to choose, several at once is fine",
            folder_hint: "or take a whole folder, the structure comes along",
            days: "Valid for",
            day: "day",
            days_plural: "days",
            limit: "Downloads",
            unlimited: "unlimited",
            send: "Create transfer",
            done_text: "Transfer ready. The link works for the recipients.",
            copy: "Copy",
            copied: "Copied",
            open: "Open download page",
            meta_text: "Valid until {date}.",
            footer: "Files are stored on this server and removed when the transfer expires.",
            download_title: "Files for you",
            download_lead: "Pick a file, or take all of them as one archive.",
            download_all: "Download all as ZIP",
            valid_until: "Valid until",
            downloads: "Downloads",
            popup_expired: "This transfer has expired and its files have been deleted.",
            popup_limit: "The download limit for this transfer has been reached.",
            popup_closed: "The sender closed this link. Nothing is left to download.",
            popup_missing: "This transfer does not exist.",
            popup_locked: "This link is protected. Ask the sender for the password.",
            popup_failed: "That did not work. Reload the page and try again.",
            access_hint: "This instance needs an access code.",
            access_label: "Access code",
            access_button: "Continue",
            download: "Download",
            link_label: "Link for the recipients",
            recipients: "Send the link by mail to",
            recipients_hint: "one address, or several separated by commas, optional",
            e2ee_label: "Encrypt in the browser (on by default)",
            e2ee_hint: "The server cannot read the files. Share the full link, including the part after #: whoever has it can open the files, nobody else, not even we. For that reason there is no mail, virus scan, preview, QR code or ZIP. Untick this to use those.",
            e2ee_download: "Decrypt and download",
            e2ee_failed: "Decrypting failed. The link may be incomplete or the file was changed.",
            e2ee_nokey: "This link is missing its key (the part after #). Ask the sender for the full link.",
            resume_text: "{n} file(s) were interrupted. You can finish the upload.",
            resume_hint: "Choose the same files again, only the missing parts are sent.",
            resume_continue: "Continue",
            resume_discard: "Discard",
            err_bad_credentials: "The address or the password is wrong.",
            err_session: "The sign in could not be stored. Please try again.",
            err_register_invalid: "Please enter a valid address and a password of at least 10 characters.",
            err_email_taken: "This address already has an account.",
            err_hash: "The password could not be stored.",
            err_account: "The account could not be created.",
            err_too_many: "Too many attempts. Please try again in {n} minutes.",
            provider_title: "Identity provider not ready",
            label_email: "Email",
            label_password: "Password",
            sign_in: "Sign in",
            no_account: "No account yet?",
            create_account: "Create account",
            password_hint: "at least 10 characters",
            or_word: "or",
            continue_oidc: "Continue with the identity provider (OIDC)",
            continue_saml: "Continue with SAML",
            label_done: "done",
            pause_label: "Pause",
            continue_label: "Continue",
            retry_text: "connection lost, trying again in {n} s",
            eta_text: "{speed} · {time} left",
            files_mismatch: "These files do not belong to the transfer.",
        }
    } else {
        Copy {
            lang: "de",
            title: "Dateien senden",
            tagline: "Hochladen, Link weitergeben, fertig. Nach Ablauf werden die Dateien gelöscht.",
            drop_title: "Dateien hierher ziehen",
            drop_hint: "oder klicken zum Auswählen, mehrere Dateien auf einmal sind kein Problem",
            folder_hint: "oder einen ganzen Ordner nehmen, die Struktur kommt mit",
            days: "Gültig für",
            day: "Tag",
            days_plural: "Tage",
            limit: "Downloads",
            unlimited: "unbegrenzt",
            send: "Transfer erstellen",
            done_text: "Transfer bereit. Der Link funktioniert für die Empfänger.",
            copy: "Kopieren",
            copied: "Kopiert",
            open: "Download-Seite öffnen",
            meta_text: "Gültig bis {date}.",
            footer: "Die Dateien liegen nur auf diesem Server und werden nach Ablauf entfernt.",
            download_title: "Dateien für Sie",
            download_lead: "Datei auswählen, oder alles zusammen als Archiv.",
            download_all: "Alle als ZIP herunterladen",
            valid_until: "Gültig bis",
            downloads: "Downloads",
            popup_expired: "Dieser Transfer ist abgelaufen, die Dateien wurden gelöscht.",
            popup_limit: "Das Download-Limit dieses Transfers ist erreicht.",
            popup_closed: "Der Absender hat diesen Link geschlossen. Es gibt nichts mehr zu laden.",
            popup_missing: "Diesen Transfer gibt es nicht.",
            popup_locked: "Dieser Link ist geschützt. Fragen Sie den Absender nach dem Passwort.",
            popup_failed: "Das hat nicht geklappt. Laden Sie die Seite neu, und versuchen Sie es noch einmal.",
            access_hint: "Diese Instanz ist zugangsbeschränkt.",
            access_label: "Zugangscode",
            access_button: "Weiter",
            download: "Herunterladen",
            link_label: "Link für die Empfänger",
            recipients: "Link per Mail an",
            recipients_hint: "eine Adresse, oder mehrere durch Komma getrennt, optional",
            e2ee_label: "Im Browser verschlüsseln (standardmäßig an)",
            e2ee_hint: "Der Server kann die Dateien nicht lesen. Geben Sie den vollständigen Link weiter, mit dem Teil nach dem #: Wer ihn hat, kann die Dateien öffnen, sonst niemand, auch wir nicht. Deshalb gibt es keine Mail, keinen Virenscan, keine Vorschau, keinen QR-Code und kein ZIP. Haken entfernen, wenn Sie das brauchen.",
            e2ee_download: "Entschlüsseln und laden",
            e2ee_failed: "Entschlüsseln hat nicht geklappt. Der Link ist vielleicht unvollständig, oder die Datei wurde verändert.",
            e2ee_nokey: "Diesem Link fehlt der Schlüssel (der Teil nach dem #). Bitte den Absender um den vollständigen Link.",
            resume_text: "{n} Datei(en) wurden unterbrochen. Der Upload lässt sich fortsetzen.",
            resume_hint: "Wählen Sie dieselben Dateien erneut, gesendet wird nur was fehlt.",
            resume_continue: "Fortsetzen",
            resume_discard: "Verwerfen",
            err_bad_credentials: "E-Mail oder Passwort ist falsch.",
            err_session: "Die Anmeldung konnte nicht gespeichert werden.",
            err_register_invalid: "Bitte eine gültige Adresse und ein Passwort mit mindestens 10 Zeichen.",
            err_email_taken: "Für diese Adresse gibt es schon ein Konto.",
            err_hash: "Das Passwort konnte nicht gesichert werden.",
            err_account: "Das Konto konnte nicht angelegt werden.",
            err_too_many: "Zu viele Versuche. Bitte in {n} Minuten erneut.",
            provider_title: "Anmeldedienst noch nicht fertig",
            label_email: "E-Mail",
            label_password: "Passwort",
            sign_in: "Anmelden",
            no_account: "Noch kein Konto?",
            create_account: "Konto erstellen",
            password_hint: "mindestens 10 Zeichen",
            or_word: "oder",
            continue_oidc: "Weiter mit dem Identity Provider (OIDC)",
            continue_saml: "Weiter mit SAML",
            label_done: "fertig",
            pause_label: "Pause",
            continue_label: "Fortsetzen",
            retry_text: "Verbindung unterbrochen, neuer Versuch in {n} s",
            eta_text: "{speed} · noch {time}",
            files_mismatch: "Die Dateien passen nicht zum Transfer.",
        }
    }
}

/// Wie die Instanz heisst und aussieht. Aus der Umgebung, einmal gelesen: eine
/// Agentur setzt drei Variablen und muss nichts hochladen, um ihre Marke zu sehen.
struct Brand {
    name: String,
    color: String,
    logo: Option<String>,
    footer: Option<String>,
}

fn brand() -> &'static Brand {
    static BRAND: std::sync::OnceLock<Brand> = std::sync::OnceLock::new();
    BRAND.get_or_init(|| {
        let env = |key: &str| {
            std::env::var(key)
                .ok()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
        };
        Brand {
            name: env("SENDWERK_BRAND_NAME").unwrap_or_else(|| "Sendwerk".to_string()),
            color: env("SENDWERK_BRAND_COLOR").unwrap_or_else(|| "#1f5eff".to_string()),
            logo: env("SENDWERK_BRAND_LOGO"),
            footer: env("SENDWERK_BRAND_FOOTER"),
        }
    })
}

/// Ist diese Instanz eine Demo? Dann sagt die Seite das, statt es zu verstecken.
fn demo_mode() -> bool {
    static DEMO: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *DEMO.get_or_init(|| {
        matches!(
            std::env::var("SENDWERK_DEMO").as_deref(),
            Ok("1" | "true" | "yes")
        )
    })
}

pub(crate) fn shell(copy: &Copy, body: &str, script: &str) -> String {
    shell_with_scope(copy, body, script, "")
}

fn shell_with_scope(copy: &Copy, body: &str, script: &str, scope_query: &str) -> String {
    let brand = brand();
    let style = format!("{STYLE}\n:root{{--accent:{}}}\n", brand.color);
    let mark = match &brand.logo {
        Some(url) => format!(r##"<img class="logo" src="{}" alt="">"##, escape(url)),
        None => r##"<span class="mark">S</span>"##.to_string(),
    };
    let footer = brand
        .footer
        .as_deref()
        .map_or_else(|| copy.footer.to_string(), str::to_string);
    // Was hier steht, muss stimmen: der Balken behauptet, mit welchem Konto man
    // hineinkommt. Ein erfundenes Passwort schickt jeden Besucher ins Nichts,
    // also kommt es aus derselben Umgebung, aus der das Konto angelegt wird.
    let demo = if demo_mode() {
        let email = std::env::var("SENDWERK_DEMO_EMAIL")
            .unwrap_or_else(|_| "demo@sendwerk.local".to_string());
        let password = std::env::var("SENDWERK_DEMO_PASSWORD").unwrap_or_default();
        let open = matches!(
            std::env::var("SENDWERK_AUTH_REQUIRED").as_deref(),
            Ok("0") | Ok("false") | Ok("no")
        );
        if open {
            if copy.lang == "en" {
                r##"<div class="demobar"><strong>Demo.</strong> No sign-in needed: enter the access code and upload. Nothing leaves this instance, everything is wiped hourly, files are capped.</div>"##.to_string()
            } else {
                r##"<div class="demobar"><strong>Demo.</strong> Kein Login nötig: Zugangscode eingeben und hochladen. Nichts verlässt diese Instanz, alles wird stündlich gelöscht, Dateien sind begrenzt.</div>"##.to_string()
            }
        } else {
            let who = if password.is_empty() {
                format!("<b>{}</b>", escape(&email))
            } else {
                format!("<b>{}</b> / <b>{}</b>", escape(&email), escape(&password))
            };
            if copy.lang == "en" {
                format!(
                    r##"<div class="demobar"><strong>Demo.</strong> Sign in with {who}. Nothing leaves this instance, everything is wiped hourly, files are capped.</div>"##
                )
            } else {
                format!(
                    r##"<div class="demobar"><strong>Demo.</strong> Anmelden mit {who}. Nichts verlässt diese Instanz, alles wird stündlich gelöscht, Dateien sind begrenzt.</div>"##
                )
            }
        }
    } else {
        String::new()
    };
    format!(
        r##"<!doctype html>
<html lang="{lang}">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="robots" content="noindex">
<title>{title} · {name}</title>
<style nonce="{nonce}">{style}</style>
</head>
<body>
{demo}
<header class="top"><div class="wrap"><div class="brand">{mark}{name}
<span class="lang"><a href="?lang=de{scope_query}"{de}>DE</a><a href="?lang=en{scope_query}"{en}>EN</a></span></div></div></header>
<main><div class="wrap">{body}</div></main>
<footer><div class="wrap">{footer}</div></footer>
{script}
</body>
</html>"##,
        lang = copy.lang,
        title = copy.title,
        name = escape(&brand.name),
        mark = mark,
        demo = demo,
        nonce = crate::page_nonce(),
        style = style,
        body = body,
        footer = escape(&footer),
        script = script,
        de = if copy.lang == "de" {
            r##" aria-current="true""##
        } else {
            ""
        },
        en = if copy.lang == "en" {
            r##" aria-current="true""##
        } else {
            ""
        },
    )
}

pub fn upload_page(copy: &Copy) -> String {
    upload_page_inner(copy, None, true, 20, "")
}

/// Upload page for someone without an account, on an instance that does not
/// require sign-in. It carries no account links because there is nothing to
/// open them with; the access code is the only gate.
pub fn open_upload_page(copy: &Copy) -> String {
    upload_page_inner(copy, None, false, 20, "")
}

/// Upload page shown to a guest who arrived through a voucher link. It carries
/// the voucher notice and no account links, because the guest has no account.
pub fn voucher_upload_page(copy: &Copy, label: &str, remaining: u16, expires: &str) -> String {
    let de = copy.lang != "en";
    let label = label.trim();
    let mut text = if de {
        format!("Gastzugang · noch {remaining} Transfer(s), gültig bis {expires}.")
    } else {
        format!("Guest access · {remaining} transfer(s) left, valid until {expires}.")
    };
    if !label.is_empty() {
        let prefix = if de { "Für: " } else { "For: " };
        text = format!("{prefix}{label} · {text}");
    }
    upload_page_inner(copy, Some(&text), false, 20, "")
}

/// Browser encryption and server-side virus scanning are mutually exclusive:
/// the scanner needs the plaintext. When a scanner is configured, the safe
/// mode is scan-first; the operator can opt into unscanned encryption with
/// SENDWERK_ALLOW_UNSCANNED_ENCRYPTED=1.
fn e2ee_allowed() -> bool {
    let scanner = std::env::var("SENDWERK_CLAMAV_ADDR")
        .ok()
        .is_some_and(|value| !value.trim().is_empty());
    let allow = matches!(
        std::env::var("SENDWERK_ALLOW_UNSCANNED_ENCRYPTED").as_deref(),
        Ok("1" | "true" | "yes")
    );
    match std::env::var("SENDWERK_PROFILE")
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "scan-first" | "scan" => false,
        "e2ee-first" | "e2ee" => true,
        "standard" => !scanner || allow,
        _ => !scanner || allow,
    }
}

pub(crate) fn organization_upload_page(
    copy: &Copy,
    name: &str,
    max_days: u8,
    scope: &sendwerk_core::TransferOrganization,
) -> String {
    // Both IDs have been resolved against the database and are generated UUIDs.
    let mut query = format!("&amp;organization={}", escape(&scope.organization_id));
    if let Some(team) = &scope.team_id {
        query.push_str(&format!("&amp;team={}", escape(team)));
    }
    upload_page_inner(copy, Some(name), true, max_days, &query)
}

fn upload_page_inner(
    copy: &Copy,
    voucher_notice: Option<&str>,
    signed_in: bool,
    max_days: u8,
    scope_query: &str,
) -> String {
    let mut day_options = String::new();
    let mut choices: Vec<u8> = [1u8, 3, 7, 14, 20]
        .into_iter()
        .filter(|d| *d <= max_days)
        .collect();
    if !choices.contains(&max_days) {
        choices.push(max_days);
    }
    for days in choices {
        let label = if days == 1 {
            format!("1 {}", copy.day)
        } else {
            format!("{days} {}", copy.days_plural)
        };
        let selected = if days == 7.min(max_days) {
            " selected"
        } else {
            ""
        };
        day_options.push_str(&format!(
            r##"<option value="{days}"{selected}>{label}</option>"##
        ));
    }

    let mut limit_options = format!(
        r##"<option value="0" selected>{}</option>"##,
        copy.unlimited
    );
    for limit in [1u32, 5, 10, 25] {
        limit_options.push_str(&format!(r##"<option value="{limit}">{limit}</option>"##));
    }

    let notice = voucher_notice
        .map(|text| {
            format!(
                r##"<div class="card welcome"><strong>{}</strong></div>"##,
                escape(text)
            )
        })
        .unwrap_or_default();
    let e2ee_block = if e2ee_allowed() {
        format!(
            r##"<div class="mt14"><label class="check-line"><input id="e2ee" type="checkbox" checked> {}</label>
    <p class="fsize gap6" id="e2ee-hint" hidden>{}</p>
  </div>"##,
            copy.e2ee_label, copy.e2ee_hint
        )
    } else {
        let note = if copy.lang == "en" {
            "Virus scanning is active on this instance: uploads are scanned before a link is created. Browser encryption is off here because the scanner cannot see encrypted files."
        } else {
            "Der Virenscan ist auf dieser Instanz aktiv: Uploads werden geprüft, bevor ein Link entsteht. Die Verschlüsselung im Browser ist hier aus, weil der Scanner verschlüsselte Dateien nicht sehen kann."
        };
        format!(
            r##"<div class="mt14"><input id="e2ee" type="checkbox" hidden><p class="fsize gap6">{}</p>
    <p class="fsize gap6" id="e2ee-hint" hidden></p>
  </div>"##,
            escape(note)
        )
    };
    let account_row = if voucher_notice.is_some() || !signed_in {
        String::new()
    } else {
        r##"<p class="account-links"><a href="my" class="mr16">Meine Transfers</a><form method="post" action="auth/logout" class="inline-form"><button class="ghost small-button" type="submit">Abmelden</button></form></p>"##.to_string()
    };
    let body = format!(
        r##"<h1>{title}</h1>
<p class="lead">{tagline}</p>{notice}
<div class="card resume-card" id="resume" hidden>
  <p id="resume-text" class="resume-title"></p>
  <p class="resume-hint">{resume_hint}</p>
  <input id="resume-pick" type="file" multiple hidden>
  <p class="resume-actions">
    <button class="ghost" id="resume-continue" type="button">{resume_continue}</button>
    <button class="ghost" id="resume-discard" type="button">{resume_discard}</button>
  </p>
</div>
<div class="card">
  <div class="drop" id="drop" role="button" tabindex="0">
    <strong>{drop_title}</strong><span>{drop_hint}</span>
  </div>
  <input id="file" type="file" multiple hidden>
  <input id="dir" type="file" webkitdirectory directory multiple hidden>
  <p class="fsize gap8"><a href="#" id="pickdir">{folder_hint}</a></p>
  <ul class="files" id="files"></ul>
  <p class="fsize" id="summary"></p>
  {account_row}
  <div class="opts">
    <div><label class="field" for="days">{days_label}</label><select id="days">{day_options}</select></div>
    <div><label class="field" for="limit">{limit_label}</label><select id="limit">{limit_options}</select></div>
  </div>
  <div class="opts mt14">
    <div><label class="field" for="password">{password_label}</label>
      <input id="password" type="password" autocomplete="new-password" placeholder="{password_hint}"></div>
    <div></div>
  </div>
  {e2ee_block}
  <div class="mt14"><label class="field" for="recipients">{recipients_label}</label>
    <input id="recipients" type="text" placeholder="name@example.org" autocomplete="off">
    <p class="fsize gap6">{recipients_hint}</p>
  </div>
  <button class="primary" id="go" type="button" disabled>{send}</button>
  <div class="progress" id="progress" hidden><i id="bar"></i></div>
  <button class="ghost mt12" id="pause" type="button" hidden>{pause_label}</button>
  <p class="hint" id="hint"></p>
  <div id="result" hidden>
    <label class="field" for="link">{link_label}</label>
    <div class="linkbox">
      <input id="link" type="text" readonly>
      <button class="ghost" id="copy" type="button">{copy_label}</button>
    </div>
    <img id="qr" alt="QR" width="160" height="160" hidden class="qr-frame">
    <p class="meta" id="meta"></p>
    <p><a id="open" href="#" class="ghost">{open}</a></p>
  </div>
</div>"##,
        title = copy.title,
        tagline = copy.tagline,
        notice = notice,
        account_row = account_row,
        e2ee_block = e2ee_block,
        drop_title = copy.drop_title,
        drop_hint = copy.drop_hint,
        folder_hint = copy.folder_hint,
        days_label = copy.days,
        day_options = day_options,
        limit_label = copy.limit,
        limit_options = limit_options,
        resume_hint = copy.resume_hint,
        resume_continue = copy.resume_continue,
        resume_discard = copy.resume_discard,
        recipients_label = copy.recipients,
        recipients_hint = copy.recipients_hint,
        password_label = if copy.lang == "de" {
            "Passwort für den Link"
        } else {
            "Password for the link"
        },
        password_hint = if copy.lang == "de" {
            "leer heißt, der Link genügt"
        } else {
            "empty means the link is enough"
        },
        send = copy.send,
        pause_label = copy.pause_label,
        link_label = copy.link_label,
        copy_label = copy.copy,
        open = copy.open,
    );

    let js = format!("{}\n{}", SHA256_JS, UPLOAD_JS);
    let script = format!(
        r##"<template id="done_text">{done}</template>
<template id="meta_text">{meta}</template>
<template id="copied">{copied}</template>
<template id="resume_text">{resume_text}</template>
<template id="label_done">{label_done}</template>
<template id="files_mismatch">{files_mismatch}</template>
<template id="pause_label">{pause_label}</template>
<template id="continue_label">{continue_label}</template>
<template id="retry_text">{retry_text}</template>
<template id="eta_text">{eta_text}</template>
<script nonce="{nonce}">{js}</script>"##,
        nonce = crate::page_nonce(),
        done = copy.done_text,
        meta = copy.meta_text,
        copied = copy.copied,
        resume_text = copy.resume_text,
        label_done = copy.label_done,
        files_mismatch = copy.files_mismatch,
        pause_label = copy.pause_label,
        continue_label = copy.continue_label,
        retry_text = copy.retry_text,
        eta_text = copy.eta_text,
        js = js,
    );

    shell_with_scope(copy, &body, &script, scope_query)
}

/// The download page of an encrypted transfer. The file names on it are
/// ciphertext; the script reads the key from the part of the address after `#`,
/// decrypts the names, and decrypts each file while it downloads.
pub fn encrypted_download_page(
    copy: &Copy,
    title: &str,
    lead: &str,
    files: &[DownloadFile],
    meta: &str,
    notice: Option<&str>,
    transfer_id: &str,
) -> String {
    let rows: String = files
        .iter()
        .map(|file| {
            format!(
                r##"<div class="dl"><span class="fname" data-name="{name}">&hellip;</span><span class="fsize">{size}</span><button class="ghost dec" type="button" data-href="{href}" data-bytes="{bytes}" data-sha256="{sha}">{label}</button></div>"##,
                name = escape(&file.name),
                size = escape(&file.size_label),
                href = escape(&file.href),
                bytes = file.bytes,
                sha = file.sha256.as_deref().unwrap_or(""),
                label = escape(copy.e2ee_download),
            )
        })
        .collect();
    let notice = notice
        .map(|text| format!(r##"<p class="hint err">{}</p>"##, escape(text)))
        .unwrap_or_default();
    let js = format!("{}\n{}", SHA256_JS, DECRYPT_JS);
    let body = format!(
        r##"<h1>{title}</h1>
<p class="lead">{lead}</p>
<div class="card" id="e2ee" data-transfer="{transfer_id}">
  {rows}
  <p class="meta">{meta}</p>
  <p class="hint" id="e2ee-status"></p>
  {notice}
</div>
<template id="e2ee_failed">{failed}</template>
<template id="e2ee_nokey">{nokey}</template>
<script nonce="{nonce}">{js}</script>"##,
        nonce = crate::page_nonce(),
        title = escape(title),
        lead = escape(lead),
        rows = rows,
        meta = escape(meta),
        notice = notice,
        transfer_id = escape(transfer_id),
        failed = escape(copy.e2ee_failed),
        nokey = escape(copy.e2ee_nokey),
        js = js,
    );
    shell(copy, &body, "")
}

const DECRYPT_JS: &str = r##"
(() => {
  const PLAIN_CHUNK = 4 * 1024 * 1024, OVERHEAD = 28, CIPHER_CHUNK = PLAIN_CHUNK + OVERHEAD;
  const enc = new TextEncoder(), dec = new TextDecoder();
  const unb64u = (t) => Uint8Array.from(atob(t.replace(/-/g, "+").replace(/_/g, "/")), (c) => c.charCodeAt(0));
  const text = (id) => { const el = document.getElementById(id); return el ? el.content.textContent : ""; };
  const status = document.getElementById("e2ee-status");
  const buttons = [...document.querySelectorAll(".dec")];
  const fail = (message) => { status.className = "hint err"; status.textContent = message; };

  const transferId = document.getElementById("e2ee").dataset.transfer || "";
  const keyText = new URLSearchParams(location.hash.slice(1)).get("k");
  let rawKey = null;
  try { const raw = unb64u(keyText || ""); if (raw.length === 32) rawKey = raw; } catch {}
  if (!rawKey) {
    buttons.forEach((b) => { b.disabled = true; });
    fail(text(keyText ? "e2ee_failed" : "e2ee_nokey"));
    return;
  }

  let keyPromise = null;
  const getKey = () => keyPromise || (keyPromise =
    crypto.subtle.importKey("raw", rawKey, "AES-GCM", false, ["decrypt"]));

  const open = async (bytes, aad) => {
    const iv = bytes.slice(0, 12), sealed = bytes.slice(12);
    return new Uint8Array(await crypto.subtle.decrypt(
      { name: "AES-GCM", iv, additionalData: enc.encode(aad) }, await getKey(), sealed));
  };

  // Die Namen stehen als Geheimtext in der Seite, gebunden an Transfer und Position.
  document.querySelectorAll(".dl").forEach((row, index) => {
    const el = row.querySelector(".fname[data-name]");
    if (!el) return;
    (async () => {
      try { el.textContent = dec.decode(await open(unb64u(el.dataset.name), "name|" + transferId + "|" + index)); }
      catch { el.textContent = "?"; fail(text("e2ee_failed")); }
    })();
  });

  buttons.forEach((button) => button.addEventListener("click", async () => {
    const row = button.closest(".dl");
    const fullName = row.querySelector(".fname").textContent;
    const name = fullName.split("/").pop() || "file";
    const fileId = new URL(button.dataset.href, location.href).pathname.split("/").pop() || "";
    const total = Number(button.dataset.bytes);
    const count = Math.max(1, Math.ceil(total / CIPHER_CHUNK));
    const expected = button.dataset.sha256 || "";
    const hasher = expected ? new Sha256() : null;
    button.disabled = true; status.className = "hint"; status.textContent = "";
    let sink = null, parts = [];
    try {
      if (total > 1024 ** 3 && window.showSaveFilePicker) {
        const handle = await window.showSaveFilePicker({ suggestedName: name });
        sink = await handle.createWritable();
      }
      let pos = 0, index = 0, filled = 0, token = "new", attempt = 0;
      let cipher = new Uint8Array(Math.min(CIPHER_CHUNK, total));
      while (pos < total) {
        const headers = { "x-sendwerk-resume": token };
        if (pos > 0) headers.Range = "bytes=" + pos + "-";
        const response = await fetch(button.dataset.href, { headers, cache: "no-store" });
        if (pos === 0 ? response.status !== 200 :
            response.status !== 206 || response.headers.get("content-range") !== "bytes " + pos + "-" + (total - 1) + "/" + total) {
          throw new Error("invalid download response");
        }
        if (Number(response.headers.get("content-length")) !== total - pos) throw new Error("length");
        token = response.headers.get("x-sendwerk-resume");
        const reader = response.body.getReader();
        let interrupted = false;
        for (;;) {
          let result;
          try { result = await reader.read(); } catch { interrupted = true; break; }
          if (result.done) break;
          const value = result.value;
          if (pos + value.length > total) throw new Error("oversize");
          let off = 0;
          while (off < value.length) {
            const take = Math.min(value.length - off, cipher.length - filled);
            cipher.set(value.subarray(off, off + take), filled);
            off += take; filled += take; pos += take;
            if (filled === cipher.length) {
              if (hasher) hasher.update(cipher);
              const plain = await open(cipher, "chunk|" + transferId + "|" + fileId + "|" + index + "|" + count);
              if (sink) await sink.write(plain); else parts.push(plain);
              index++; filled = 0;
              cipher = new Uint8Array(Math.min(CIPHER_CHUNK, total - pos));
            }
          }
        }
        if (!interrupted && pos === total) break;
        if (!token || pos === 0 || ++attempt > 6) throw new Error("interrupted");
        await new Promise((r) => setTimeout(r, Math.min(8000, 400 * 2 ** attempt)));
      }
      if (pos !== total || index !== count || filled !== 0) throw new Error("short download");
      if (hasher && hasher.hex() !== expected) {
        throw new Error("digest");
      }

      if (sink) { await sink.close(); }
      else {
        const link = document.createElement("a");
        link.href = URL.createObjectURL(new Blob(parts));
        link.download = name;
        document.body.appendChild(link); link.click(); link.remove();
        setTimeout(() => URL.revokeObjectURL(link.href), 60000);
      }
    } catch (error) {
      if (sink) { try { await sink.abort(); } catch {} }
      fail(text("e2ee_failed"));
    } finally {
      button.disabled = false;
    }
  }));
})();
"##;

pub struct DownloadFile {
    pub name: String,
    pub size_label: String,
    pub href: String,
    /// Size in bytes, which the decrypting page needs to count the chunks.
    pub bytes: u64,
    /// SHA-256 of the stored bytes, when the uploader or server provided it.
    pub sha256: Option<String>,
    /// Where to look at the file in the browser, for kinds a browser can show.
    pub view_href: Option<String>,
    /// Images become a thumbnail, everything else becomes a link.
    pub is_image: bool,
}

pub fn download_page(
    copy: &Copy,
    title: &str,
    lead: &str,
    files: &[DownloadFile],
    zip_href: &str,
    meta: &str,
    notice: Option<&str>,
) -> String {
    let rows: String = files
        .iter()
        .map(|file| {
            let look = match &file.view_href {
                Some(href) => format!(
                    r##"<a href="{href}" target="_blank" rel="noopener">{label}</a>"##,
                    label = if copy.lang == "en" { "look" } else { "ansehen" }
                ),
                None => String::new(),
            };
            let verify = file
                .sha256
                .as_deref()
                .map(|sha| format!(r##" data-sha256="{sha}" data-name="{}""##, escape(&file.name)))
                .unwrap_or_default();
            format!(
                r##"<div class="dl"><span class="fname">{name}</span><span class="fsize">{size}</span>
{look}<a href="{href}" download{verify}>{download}</a></div>"##,
                name = escape(&file.name),
                size = escape(&file.size_label),
                href = file.href,
                look = look,
                download = copy.download,
                verify = verify,
            )
        })
        .collect();

    // Die Galerie: was ein Browser zeigen kann, wird gezeigt. Das ist der
    // Unterschied zwischen "ZIP herunterladen und schauen" und "ansehen".
    let tiles: Vec<(Option<String>, String)> = files
        .iter()
        .filter(|file| file.is_image)
        .filter_map(|file| file.view_href.as_ref().map(|href| (file, href)))
        .map(|(file, href)| {
            // Ein Ordner im Namen wird zur Ueberschrift, damit "urlaub" und
            // "arbeit" nicht als eine Wand aus Bildern verschwimmen.
            let folder = file
                .name
                .rsplit_once('/')
                .map(|(dir, _)| dir.to_string());
            // Die Kachel ist eine Wahl, nicht nur ein Bild: der Haken liegt auf
            // dem Bild, der Klick aufs Bild oeffnet weiter die Vorschau.
            let tile = format!(
                r##"<div class="shot"><input class="tick" type="checkbox" value="{value}" aria-label="{alt}"><button class="open" type="button" data-full="{href}" aria-label="{alt}"><img src="{href}" alt="{alt}" loading="lazy"></button></div>"##,
                value = escape(file.href.rsplit('/').next().unwrap_or_default()),
                href = href,
                alt = escape(&file.name),
            );
            (folder, tile)
        })
        .collect();

    // Die Ueberschrift erscheint einmal, dort wo der Ordner wechselt.
    let mut pictures = String::new();
    let mut open: Option<String> = None;
    for (folder, tile) in tiles {
        if folder != open {
            if let Some(name) = &folder {
                pictures.push_str(&format!(r##"<p class="group">{}</p>"##, escape(name)));
            }
            open = folder;
        }
        pictures.push_str(&tile);
    }
    let gallery = if pictures.is_empty() {
        String::new()
    } else {
        let (label, all, none, chosen, empty) = if copy.lang == "en" {
            (
                "Pick what you want, look at the rest",
                "all",
                "none",
                "Download the selection",
                "Nothing chosen yet.",
            )
        } else {
            (
                "Auswählen, was mit soll",
                "alle",
                "keine",
                "Auswahl herunterladen",
                "Noch nichts ausgewählt.",
            )
        };
        format!(
            r##"<div class="card"><p class="meta">{label}</p>
<div class="bar"><button class="ghost" type="button" data-pick="all">{all}</button><button class="ghost" type="button" data-pick="none">{none}</button><span class="picked-count"></span><button class="primary" type="button" data-zip data-empty="{empty}">{chosen}</button></div>
<div class="shots" data-zipbase="{zip}">{pictures}</div>
<div class="lightbox" hidden>
  <button class="lb-close" type="button" aria-label="Close">&times;</button>
  <button class="lb-prev" type="button" aria-label="Previous">&#8249;</button>
  <img alt="">
  <button class="lb-next" type="button" aria-label="Next">&#8250;</button>
  <a class="lb-raw" target="_blank" rel="noopener">{raw}</a>
</div></div>"##,
            label = label,
            all = all,
            none = none,
            chosen = chosen,
            empty = empty,
            raw = if copy.lang == "en" {
                "open the original"
            } else {
                "Original öffnen"
            },
            zip = zip_href,
            pictures = pictures,
        )
    };

    let notice = notice
        .map(|text| format!(r##"<p class="hint err">{}</p>"##, escape(text)))
        .unwrap_or_default();

    let zip = if files.is_empty() {
        String::new()
    } else {
        format!(
            r##"<p class="mt20"><a class="ghost" href="{zip}">{label}</a></p>"##,
            zip = zip_href,
            label = escape(copy.download_all),
        )
    };

    let body = format!(
        r##"<h1>{title}</h1>
<p class="lead">{lead}</p>
{gallery}
<div class="card">
  {rows}
  {zip}
  <p class="meta">{meta}</p>
  {notice}
</div>"##,
        title = escape(title),
        lead = escape(lead),
        gallery = gallery,
        rows = rows,
        zip = zip,
        meta = escape(meta),
        notice = notice,
    );

    let nonce = crate::page_nonce();
    let script = format!(
        "{}{}",
        VERIFY_JS
            .replace("PAGE_NONCE", &nonce)
            .replace("/*SHA256*/", SHA256_JS),
        GALLERY_SCRIPT.replace("PAGE_NONCE", &nonce)
    );
    shell(copy, &body, &script)
}

const VERIFY_JS: &str = r#"
<script nonce="PAGE_NONCE">
/*SHA256*/
(() => {
  const en = document.documentElement.lang === "en";
  const bad = en
    ? "The downloaded file did not match the expected SHA-256 and was not saved."
    : "Die heruntergeladene Datei entspricht nicht dem erwarteten SHA-256 und wurde nicht gespeichert.";
  const failed = en ? "The download could not be verified." : "Der Download konnte nicht geprüft werden.";
  const checking = en ? "Checking file..." : "Datei wird geprüft...";
  document.addEventListener("click", async (event) => {
    const link = event.target.closest("a[download][data-sha256]");
    if (!link) return;
    event.preventDefault();
    const expected = link.dataset.sha256;
    const name = link.dataset.name || "download";
    const label = link.textContent;
    link.style.pointerEvents = "none";
    link.textContent = checking;
    try {
      const response = await fetch(link.href, { credentials: "same-origin" });
      if (!response.ok) throw new Error("http " + response.status);
      const header = (response.headers.get("x-sendwerk-sha256") || "").toLowerCase();
      if (header && header !== expected) throw new Error("header");
      const reader = response.body.getReader();
      const hasher = new Sha256();
      const parts = [];
      for (;;) {
        const { done, value } = await reader.read();
        if (done) break;
        hasher.update(value);
        parts.push(value);
      }
      if (hasher.hex() !== expected) {
        alert(bad);
        return;
      }
      const url = URL.createObjectURL(new Blob(parts));
      const a = document.createElement("a");
      a.href = url;
      a.download = name;
      document.body.appendChild(a);
      a.click();
      a.remove();
      setTimeout(() => URL.revokeObjectURL(url), 60000);
    } catch (error) {
      alert(failed);
    } finally {
      link.style.pointerEvents = "";
      link.textContent = label;
    }
  });
})();
</script>
"#;

/// Auswahl und Vorschau brauchen ein paar Zeilen JavaScript. Sie stehen hier
/// als Konstante ohne `format!`, weil geschweifte Klammern in JavaScript sonst
/// maskiert werden muessten und der Code unlesbar wird.
const GALLERY_SCRIPT: &str = r#"
<script nonce="PAGE_NONCE">
(() => {
  const box = document.querySelector('.shots[data-zipbase]');
  if (!box) return;
  const card = box.closest('.card');
  const counter = card.querySelector('.picked-count');
  const ticks = () => [...box.querySelectorAll('.tick')];

  const sync = () => {
    const tiles = [...box.querySelectorAll('.shot')];
    tiles.forEach((tile) => {
      const tick = tile.querySelector('.tick');
      tile.classList.toggle('picked', !!(tick && tick.checked));
    });
    const picked = ticks().filter((t) => t.checked).length;
    counter.textContent = picked ? picked + ' / ' + tiles.length : '';
  };

  box.addEventListener('change', (event) => {
    if (event.target.classList.contains('tick')) sync();
  });

  card.querySelectorAll('[data-pick]').forEach((button) => {
    button.addEventListener('click', () => {
      const on = button.dataset.pick === 'all';
      ticks().forEach((tick) => { tick.checked = on; });
      sync();
    });
  });

  const go = card.querySelector('[data-zip]');
  if (go) go.addEventListener('click', () => {
    const all = ticks();
    const ids = all.filter((t) => t.checked).map((t) => t.value);
    if (!ids.length) { alert(go.dataset.empty); return; }
    const base = box.dataset.zipbase;
    window.location.assign(ids.length === all.length
      ? base
      : base + '?files=' + encodeURIComponent(ids.join(',')));
  });

  // Lightbox: dasselbe Bild, gross, ohne neuen Tab und ohne Verlassen der Seite.
  const lb = card.querySelector('.lightbox');
  const shots = [...box.querySelectorAll('.open')];
  const big = lb ? lb.querySelector('img') : null;
  const raw = lb ? lb.querySelector('.lb-raw') : null;
  let at = 0;

  const show = (index) => {
    if (!big || !shots.length) return;
    at = (index + shots.length) % shots.length;
    const source = shots[at].dataset.full;
    big.src = source;
    big.alt = shots[at].getAttribute('aria-label') || '';
    if (raw) raw.href = source;
    lb.hidden = false;
    document.body.style.overflow = 'hidden';
  };
  const close = () => {
    if (!lb) return;
    lb.hidden = true;
    big.removeAttribute('src');
    document.body.style.overflow = '';
  };

  shots.forEach((shot, index) => {
    shot.addEventListener('click', () => show(index));
  });
  if (lb) {
    lb.addEventListener('click', (event) => {
      if (event.target === lb || event.target.classList.contains('lb-close')) close();
    });
    lb.querySelector('.lb-prev').addEventListener('click', (e) => { e.stopPropagation(); show(at - 1); });
    lb.querySelector('.lb-next').addEventListener('click', (e) => { e.stopPropagation(); show(at + 1); });
  }
  document.addEventListener('keydown', (event) => {
    if (!lb || lb.hidden) return;
    if (event.key === 'Escape') close();
    if (event.key === 'ArrowLeft') show(at - 1);
    if (event.key === 'ArrowRight') show(at + 1);
  });

  sync();
})();
</script>
"#;

pub fn login_page(copy: &Copy) -> String {
    let body = format!(
        r##"<h1>Sendwerk</h1>
<p class="lead">{hint}</p>
<div class="card">
  <form method="post" action="access">
    <label class="field" for="code">{label}</label>
    <input id="code" name="code" type="password" autofocus>
    <button class="primary" type="submit">{send}</button>
  </form>
</div>"##,
        hint = copy.access_hint,
        label = copy.access_label,
        send = copy.access_button,
    );
    shell(copy, &body, "")
}

pub fn error_page(copy: &Copy, title: &str, text: &str) -> String {
    let body = format!(
        r##"<h1>{}</h1><p class="lead">{}</p><p><a href="./">Sendwerk</a></p>"##,
        escape(title),
        escape(text)
    );
    shell(copy, &body, "")
}

/// The page that asks for the password of a protected link.
pub fn lock_page(copy: &Copy, prefix: &str, id: &str, wrong: bool) -> String {
    let de = copy.lang != "en";
    let note = if wrong {
        if de {
            "<p class=\"hint\">Das Passwort stimmt nicht.</p>"
        } else {
            "<p class=\"hint\">That password is not right.</p>"
        }
    } else {
        ""
    };
    let body = format!(
        r##"<h1>{title}</h1><p class="lead">{lead}</p>{note}
<div class="card">
<form method="post" action="{prefix}/t/{id}/unlock">
  <label for="pw">{label}</label>
  <input id="pw" name="password" type="password" autocomplete="current-password" autofocus required>
  <p class="mt16"><button class="button" type="submit">{open}</button></p>
</form>
</div>"##,
        title = if de {
            "Dieser Link ist geschützt"
        } else {
            "This link is protected"
        },
        lead = if de {
            "Der Link allein genügt nicht. Fragen Sie die Person, die ihn geschickt hat, nach dem Passwort."
        } else {
            "The link alone is not enough. Ask the person who sent it for the password."
        },
        note = note,
        prefix = prefix,
        id = escape(id),
        label = if de { "Passwort" } else { "Password" },
        open = if de { "Öffnen" } else { "Open" },
    );
    shell(copy, &body, "")
}

/// The page where the recipient enters the address and the 8-digit code from
/// the mail. Nothing on it names a transfer: the address in the form is the key
/// that finds the matching transfer, and the code has to match it too.
pub fn code_entry_page(copy: &Copy, prefix: &str, error: Option<&str>, sent: bool) -> String {
    let de = copy.lang != "en";
    let note = error
        .map(|text| format!(r##"<p class="hint err">{}</p>"##, escape(text)))
        .unwrap_or_default();
    let ok = if sent {
        if de {
            r##"<p class="hint ok">Falls für diese Adresse Unterlagen vorliegen, ist ein neuer Code unterwegs. Er gilt 15 Minuten.</p>"##
        } else {
            r##"<p class="hint ok">If documents are waiting for this address, a new code is on its way. It is valid for 15 minutes.</p>"##
        }
    } else {
        ""
    };
    let body = format!(
        r##"<h1>{title}</h1><p class="lead">{lead}</p>{note}{ok}
<div class="card">
<form method="post" action="{prefix}/code">
  <label class="field" for="email">{email}</label>
  <input id="email" name="email" type="email" autocomplete="email" required>
  <div class="mt12"><label class="field" for="code">{code}</label>
  <input id="code" name="code" type="text" inputmode="numeric" pattern="[0-9]{{8}}" maxlength="8" autocomplete="one-time-code" required></div>
  <button class="primary" type="submit">{open}</button>
</form>
<p class="meta mt18">{resend_hint}</p>
<form method="post" action="{prefix}/code/resend">
  <label class="field" for="email_resend">{email}</label>
  <input id="email_resend" name="email" type="email" autocomplete="email" required>
  <p class="mt10"><button class="ghost" type="submit">{resend}</button></p>
</form>
</div>"##,
        title = if de {
            "Zugangscode eingeben"
        } else {
            "Enter access code"
        },
        lead = if de {
            "Geben Sie die E-Mail-Adresse ein, an die die Nachricht ging, und den 8-stelligen Code daraus."
        } else {
            "Enter the email address the message was sent to, and the 8-digit code from it."
        },
        note = note,
        ok = ok,
        prefix = prefix,
        email = if de {
            "E-Mail-Adresse"
        } else {
            "Email address"
        },
        code = if de { "Zugangscode" } else { "Access code" },
        open = if de { "Öffnen" } else { "Open" },
        resend_hint = if de {
            "Code abgelaufen oder gesperrt? Dann lassen Sie sich einen neuen Code an dieselbe Adresse schicken."
        } else {
            "Code expired or locked? Have a new code sent to the same address."
        },
        resend = if de {
            "Neuen Code anfordern"
        } else {
            "Request a new code"
        },
    );
    shell(copy, &body, "")
}

pub(crate) fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Login page. Offers a password form and, when configured, the providers.
pub fn sign_in_page(
    copy: &Copy,
    oidc: bool,
    saml: bool,
    error: Option<&str>,
    prefix: &str,
) -> String {
    let notice = error
        .map(|text| format!(r#"<p class="hint err">{}</p>"#, escape(text)))
        .unwrap_or_default();

    let providers = if oidc || saml {
        let mut buttons = String::new();
        if oidc {
            buttons.push_str(&format!(
                r#"<a class="ghost center-link" href="{prefix}/auth/oidc/login">{label}</a>"#,
                prefix = prefix,
                label = copy.continue_oidc
            ));
        }
        if saml {
            buttons.push_str(&format!(
                r#"<a class="ghost center-link" href="{prefix}/auth/saml/login">{label}</a>"#,
                prefix = prefix,
                label = copy.continue_saml
            ));
        }
        format!(
            r#"<div class="invite-hint">{or}</div>{buttons}"#,
            or = copy.or_word,
            buttons = buttons
        )
    } else {
        String::new()
    };

    let body = format!(
        r#"<h1>{title}</h1>
<p class="lead">{lead}</p>
<div class="card">
  <form method="post" action="{prefix}/auth/login">
    <label class="field" for="email">{lbl_email}</label>
    <input id="email" name="email" type="email" autocomplete="username" required>
    <div class="mt12"><label class="field" for="password">{lbl_password}</label>
    <input id="password" name="password" type="password" autocomplete="current-password" required></div>
    <button class="primary" type="submit">{sign_in}</button>
  </form>
  {providers}
  {notice}
  <p class="meta">{no_account} <a href="{prefix}/register">{create_account}</a></p>
</div>"#,
        title = if copy.lang == "de" {
            "Anmelden"
        } else {
            "Sign in"
        },
        lead = if copy.lang == "de" {
            "Mit Passwort oder über Ihre Einrichtung."
        } else {
            "With a password, or through your organisation."
        },
        lbl_email = copy.label_email,
        lbl_password = copy.label_password,
        sign_in = copy.sign_in,
        no_account = copy.no_account,
        create_account = copy.create_account,
        providers = providers,
        notice = notice,
        prefix = prefix,
    );
    shell(copy, &body, "")
}

pub fn register_page(copy: &Copy, error: Option<&str>, prefix: &str) -> String {
    let notice = error
        .map(|text| format!(r#"<p class="hint err">{}</p>"#, escape(text)))
        .unwrap_or_default();
    let body = format!(
        r#"<h1>{title}</h1>
<p class="lead">{lead}</p>
<div class="card">
  <form method="post" action="{prefix}/auth/register">
    <label class="field" for="name">Name</label>
    <input id="name" name="name" type="text" autocomplete="name" required>
    <div class="mt12"><label class="field" for="email">{lbl_email}</label>
    <input id="email" name="email" type="email" autocomplete="username" required></div>
    <div class="mt12"><label class="field" for="password">{lbl_password}</label>
    <input id="password" name="password" type="password" minlength="10" autocomplete="new-password" required>
    <p class="fsize gap6">{password_hint}</p></div>
    <button class="primary" type="submit">{create_account}</button>
  </form>
  {notice}
</div>"#,
        title = if copy.lang == "de" {
            "Konto erstellen"
        } else {
            "Create account"
        },
        lead = if copy.lang == "de" {
            "Damit sehen Sie Ihre eigenen Transfers und können sie verwalten."
        } else {
            "So your transfers belong to you and you can manage them."
        },
        lbl_email = copy.label_email,
        lbl_password = copy.label_password,
        password_hint = copy.password_hint,
        create_account = copy.create_account,
        notice = notice,
        prefix = prefix,
    );
    shell(copy, &body, "")
}

/// One row on the "my transfers" page.
pub struct MyTransfer {
    pub id: String,
    pub state: String,
    pub files: usize,
    pub bytes: u64,
    pub downloads: u32,
    pub expires: String,
    pub link: String,
    pub grants: Vec<MyGrant>,
}

/// One recipient link in the account list.
pub struct MyGrant {
    pub email: String,
    pub link: String,
    pub downloads: u32,
    pub max_downloads: u32,
    pub revoked: bool,
}

/// One API key in the account list (never the secret itself).
pub struct MyKey {
    pub id: String,
    pub name: String,
    pub scopes: String,
    pub created: String,
    pub last_used: String,
    pub revoked: bool,
}

/// One guest voucher on the "my transfers" page.
pub struct MyVoucher {
    pub id: String,
    pub label: String,
    pub link: String,
    pub expires: String,
    pub uses: u16,
    pub max_uses: u16,
    pub active: bool,
    pub revoked: bool,
}

pub fn my_page(
    copy: &Copy,
    rows: &[MyTransfer],
    vouchers: &[MyVoucher],
    keys: &[MyKey],
    prefix: &str,
    flash: Option<&str>,
) -> String {
    let note = flash
        .map(|code| {
            let de = copy.lang != "en";
            let text = match code {
                "deleted" => {
                    if de {
                        "Transfer und Dateien sind gelöscht."
                    } else {
                        "Transfer and files are deleted."
                    }
                }
                "sent" => {
                    if de {
                        "Die Mail ist erneut unterwegs."
                    } else {
                        "The mail is on its way again."
                    }
                }
                "norecipients" => {
                    if de {
                        "Für diesen Transfer gibt es keine Empfänger."
                    } else {
                        "This transfer has no recipients."
                    }
                }
                "nomail" => {
                    if de {
                        "Der Mailversand ist auf dieser Instanz nicht eingerichtet."
                    } else {
                        "Mail is not configured on this instance."
                    }
                }
                "denied" => {
                    if de {
                        "Das ist nicht Ihr Transfer."
                    } else {
                        "That transfer belongs to someone else."
                    }
                }
                "extended" => {
                    if de {
                        "Der Transfer läuft jetzt länger."
                    } else {
                        "The transfer now lasts longer."
                    }
                }
                "limit" => {
                    if de {
                        "Länger als 20 Tage ab heute geht nicht."
                    } else {
                        "It cannot last longer than 20 days from today."
                    }
                }
                "gone" => {
                    if de {
                        "Der Transfer ist abgelaufen oder noch nicht fertig, er lässt sich nicht verlängern."
                    } else {
                        "The transfer has expired or is not finished, it cannot be extended."
                    }
                }
                "voucher_created" => {
                    if de {
                        "Der Gastzugang ist angelegt."
                    } else {
                        "The guest voucher is created."
                    }
                }
                "voucher_revoked" => {
                    if de {
                        "Der Gastzugang ist widerrufen."
                    } else {
                        "The guest voucher is revoked."
                    }
                }
                "voucher_denied" => {
                    if de {
                        "Diesen Gastzugang dürfen Sie nicht ändern."
                    } else {
                        "You cannot change that guest voucher."
                    }
                }
                "bad_voucher" => {
                    if de {
                        "Bitte prüfen Sie die Angaben für den Gastzugang."
                    } else {
                        "Please check the guest voucher fields."
                    }
                }
                "notfound" => {
                    if de {
                        "Den Transfer gibt es nicht mehr."
                    } else {
                        "That transfer does not exist."
                    }
                }
                "recipient_revoked" => {
                    if de {
                        "Der Empfängerlink ist widerrufen."
                    } else {
                        "The recipient link is revoked."
                    }
                }
                "recipient_limit" => {
                    if de {
                        "Das Downloadlimit des Empfängerlinks ist gespeichert."
                    } else {
                        "The download limit of the recipient link is saved."
                    }
                }
                "recipient_unknown" => {
                    if de {
                        "Diesen Empfänger gibt es bei dem Transfer nicht."
                    } else {
                        "There is no such recipient on that transfer."
                    }
                }
                "bad_key" => {
                    if de {
                        "Bitte einen Namen und mindestens einen Scope wählen."
                    } else {
                        "Please choose a name and at least one scope."
                    }
                }
                "key_revoked" => {
                    if de {
                        "Der API-Schlüssel ist widerrufen."
                    } else {
                        "The API key is revoked."
                    }
                }
                "key_denied" => {
                    if de {
                        "Diesen API-Schlüssel dürfen Sie nicht ändern."
                    } else {
                        "You cannot change that API key."
                    }
                }
                other => other,
            };
            format!(r#"<p class="hint">{}</p>"#, escape(text))
        })
        .unwrap_or_default();

    let body = if rows.is_empty() {
        format!(
            r#"<h1>{title}</h1><p class="lead">{lead}</p>
<div class="card"><p class="meta">{empty}</p><p class="mt14"><a class="button" href="{prefix}/">{send}</a> <a class="button ghost" href="{prefix}/requests">{ask}</a></p></div>"#,
            title = if copy.lang == "de" {
                "Meine Transfers"
            } else {
                "My transfers"
            },
            lead = if copy.lang == "de" {
                "Alles, was Sie von diesem Konto aus verschickt haben."
            } else {
                "Everything you have sent from this account."
            },
            empty = if copy.lang == "de" {
                "Noch nichts verschickt."
            } else {
                "Nothing sent yet."
            },
            send = if copy.lang == "de" {
                "Dateien senden"
            } else {
                "Send files"
            },
            ask = if copy.lang == "de" {
                "Dateien anfordern"
            } else {
                "Ask for files"
            },
            prefix = prefix,
        )
    } else {
        let mut items = String::new();
        for row in rows {
            items.push_str(&format!(
                r#"<li class="transfer">
  <div class="tline"><strong>{state}</strong><span class="meta">{date}</span></div>
  <div class="meta">{files} · {size} · {downloads}</div>
  <div class="actions">
    <button class="ghost copy" type="button" data-link="{link}">{copy_label}</button>
    <form method="post" action="{prefix}/my/{id}/extend" class="inline-form"><button class="ghost" type="submit">{extend}</button></form>
    <a class="button ghost" href="{prefix}/t/{id}/qr.svg" target="_blank" rel="noopener">{qr}</a>
    <form method="post" action="{prefix}/my/{id}/resend" class="inline-form"><button class="ghost" type="submit">{resend}</button></form>
    <a class="button ghost" href="{prefix}/my/{id}/receipt.json" target="_blank" rel="noopener">{receipt}</a>
    <a class="button ghost" href="{prefix}/my/{id}/audit.csv">{audit}</a>
    <form method="post" action="{prefix}/my/{id}/delete" data-confirm="{confirm}" class="inline-form"><button class="ghost danger" type="submit">{delete}</button></form>
  </div>
  {grants}
</li>"#,
                state = escape(&row.state),
                date = escape(&row.expires),
                files = if copy.lang == "de" {
                    format!("{} Datei(en)", row.files)
                } else {
                    format!("{} file(s)", row.files)
                },
                size = human(row.bytes),
                downloads = if row.downloads == 0 {
                    if copy.lang == "de" { "noch nicht geladen".to_string() } else { "not downloaded yet".to_string() }
                } else if copy.lang == "de" {
                    format!("{} mal geladen", row.downloads)
                } else {
                    format!("downloaded {} time(s)", row.downloads)
                },
                link = escape(&row.link),
                copy_label = if copy.lang == "de" { "Link kopieren" } else { "Copy link" },
                resend = if copy.lang == "de" { "Mail erneut senden" } else { "Send mail again" },
                extend = if copy.lang == "de" { "7 Tage verlängern" } else { "Extend by 7 days" },
                qr = "QR",
                delete = if copy.lang == "de" { "Löschen" } else { "Delete" },
                confirm = if copy.lang == "de" {
                    "Diesen Transfer und alle Dateien löschen?"
                } else {
                    "Delete this transfer and all its files?"
                },
                id = row.id,
                prefix = prefix,
                receipt = if copy.lang == "de" { "Beleg" } else { "Receipt" },
                audit = "Audit CSV",
                grants = render_grants(copy, row, prefix),
            ));
        }
        format!(
            r#"<h1>{title}</h1><p class="lead">{lead}</p>
<div class="card"><ul class="transfers">{items}</ul>
<p class="mt16"><a class="button" href="{prefix}/">{send}</a> <a class="button ghost" href="{prefix}/requests">{ask}</a></p></div>
<script nonce="{nonce}">
document.querySelectorAll('form[data-confirm]').forEach(function (form) {{
  form.addEventListener('submit', function (event) {{
    if (!confirm(form.dataset.confirm)) event.preventDefault();
  }});
}});
document.querySelectorAll('.copy').forEach(function (button) {{
  button.addEventListener('click', function () {{
    navigator.clipboard.writeText(button.dataset.link).then(function () {{
      var old = button.textContent; button.textContent = '{copied}';
      setTimeout(function () {{ button.textContent = old; }}, 1600);
    }});
  }});
}});
</script>"#,
            nonce = crate::page_nonce(),
            title = if copy.lang == "de" {
                "Meine Transfers"
            } else {
                "My transfers"
            },
            lead = if copy.lang == "de" {
                "Alles, was Sie von diesem Konto aus verschickt haben."
            } else {
                "Everything you have sent from this account."
            },
            items = items,
            send = if copy.lang == "de" {
                "Dateien senden"
            } else {
                "Send files"
            },
            copied = if copy.lang == "de" {
                "Kopiert"
            } else {
                "Copied"
            },
            ask = if copy.lang == "de" {
                "Dateien anfordern"
            } else {
                "Ask for files"
            },
            prefix = prefix,
        )
    };

    let de = copy.lang != "en";
    let mut voucher_items = String::new();
    for voucher in vouchers {
        let status = if voucher.revoked {
            if de { "widerrufen" } else { "revoked" }
        } else if voucher.active {
            if de { "aktiv" } else { "active" }
        } else if de {
            "abgelaufen"
        } else {
            "expired"
        };
        let title = if voucher.label.is_empty() {
            if de { "Gastzugang" } else { "Guest access" }
        } else {
            voucher.label.as_str()
        };
        let copy_button = if voucher.revoked {
            String::new()
        } else {
            format!(
                r##" <button class="ghost copy" type="button" data-link="{link}">{copy}</button>"##,
                link = escape(&voucher.link),
                copy = if de { "Link kopieren" } else { "Copy link" },
            )
        };
        let revoke = if !voucher.revoked {
            format!(
                r##" <form method="post" action="{prefix}/vouchers/{id}/revoke" class="inline-form"><button class="ghost danger" type="submit">{revoke}</button></form>"##,
                prefix = prefix,
                id = escape(&voucher.id),
                revoke = if de { "Widerrufen" } else { "Revoke" },
            )
        } else {
            String::new()
        };
        voucher_items.push_str(&format!(
            r##"<li class="transfer">
  <div class="tline"><strong>{title}</strong><span class="meta">{status}</span></div>
  <div class="meta">{uses}/{max} {uses_label} · {expires}</div>
  <div class="actions">{copy_button}{revoke}</div>
</li>"##,
            title = escape(title),
            status = status,
            uses = voucher.uses,
            max = voucher.max_uses,
            uses_label = if de { "Transfers" } else { "transfers" },
            expires = escape(&voucher.expires),
        ));
    }
    let empty_vouchers = if de {
        "Noch keine Gastzugänge angelegt."
    } else {
        "No guest vouchers yet."
    };
    let mut day_options = String::new();
    for days in [1u16, 3, 7, 14, 30, 90] {
        let selected = if days == 7 { " selected" } else { "" };
        day_options.push_str(&format!(
            r#"<option value="{days}"{selected}>{days}</option>"#
        ));
    }
    let mut use_options = String::new();
    for uses in [1u16, 3, 5, 10, 20] {
        let selected = if uses == 1 { " selected" } else { "" };
        use_options.push_str(&format!(
            r#"<option value="{uses}"{selected}>{uses}</option>"#
        ));
    }
    let voucher_section = format!(
        r##"<div class="card mt18" id="vouchers">
<h2 class="panel-heading">{title}</h2>
<p class="meta intro">{intro}</p>
<ul class="transfers">{items}{empty}</ul>
<form method="post" action="{prefix}/vouchers" class="form-stack">
  <div><label class="field" for="voucher-label">{label}</label>
    <input id="voucher-label" name="label" type="text" maxlength="80" placeholder="{label_ph}"></div>
  <div class="opts mt0">
    <div><label class="field" for="voucher-days">{days}</label><select id="voucher-days" name="days">{day_options}</select></div>
    <div><label class="field" for="voucher-uses">{uses}</label><select id="voucher-uses" name="max_uses">{use_options}</select></div>
  </div>
  <button class="primary mt0" type="submit">{create}</button>
</form>
<p class="meta mb0">{hint}</p>
</div>"##,
        title = if de { "Gastzugänge" } else { "Guest vouchers" },
        intro = if de {
            "Ein Gastzugang ist ein Link, mit dem jemand ohne Konto einen Transfer senden kann. Der Transfer läuft auf Ihr Konto und zählt auf Ihr Kontingent."
        } else {
            "A guest voucher is a link that lets someone send a transfer without an account. The transfer belongs to your account and counts against your quota."
        },
        items = voucher_items,
        empty = if voucher_items.is_empty() {
            format!(r#"<li class="transfer"><p class="meta no-margin">{empty_vouchers}</p></li>"#)
        } else {
            String::new()
        },
        prefix = prefix,
        label = if de { "Bezeichnung" } else { "Label" },
        label_ph = if de {
            "z. B. Steuerunterlagen"
        } else {
            "e.g. tax documents"
        },
        days = if de {
            "Gültig für Tage"
        } else {
            "Valid for days"
        },
        uses = if de {
            "Anzahl Transfers"
        } else {
            "Number of transfers"
        },
        day_options = day_options,
        use_options = use_options,
        create = if de {
            "Gastzugang anlegen"
        } else {
            "Create guest voucher"
        },
        hint = if de {
            "Der Link erscheint danach in der Liste. Widerrufen sperrt ihn sofort."
        } else {
            "The link appears in the list below. Revoking blocks it immediately."
        },
    );
    let mut key_items = String::new();
    for key in keys {
        let status = if key.revoked {
            if de { "widerrufen" } else { "revoked" }
        } else {
            if de { "aktiv" } else { "active" }
        };
        let revoke = if key.revoked {
            String::new()
        } else {
            format!(
                r##"<form method="post" action="{prefix}/apikeys/{id}/revoke" class="inline-form"><button class="ghost danger" type="submit">{revoke}</button></form>"##,
                prefix = prefix,
                id = escape(&key.id),
                revoke = if de { "Widerrufen" } else { "Revoke" },
            )
        };
        key_items.push_str(&format!(
            r##"<li class="transfer">
  <div class="tline"><strong>{name}</strong><span class="meta">{status}</span></div>
  <div class="meta">{scopes}</div>
  <div class="meta">{created} · {last}</div>
  <div class="actions">{revoke}</div>
</li>"##,
            name = escape(&key.name),
            status = status,
            scopes = escape(&key.scopes),
            created = escape(&key.created),
            last = if key.last_used.is_empty() {
                if de {
                    "noch nicht verwendet".to_string()
                } else {
                    "not used yet".to_string()
                }
            } else if de {
                format!("zuletzt {}", key.last_used)
            } else {
                format!("last used {}", key.last_used)
            },
        ));
    }
    let mut scope_boxes = String::new();
    for scope in crate::apikeys::ALL_SCOPES {
        let hint = match (scope, de) {
            ("transfer:create", true) => "Transfer anlegen",
            ("transfer:create", false) => "Create a transfer",
            ("transfer:write", true) => "Dateien und Chunks hochladen, abschließen",
            ("transfer:write", false) => "Upload files and chunks, complete",
            ("transfer:read", true) => "Transfer, Empfänger und Beleg lesen",
            ("transfer:read", false) => "Read transfer, recipients and receipt",
            ("transfer:delete", true) => "Transfer löschen",
            ("transfer:delete", false) => "Delete a transfer",
            ("audit:read", true) => "Audit-Trail lesen und exportieren",
            ("audit:read", false) => "Read and export the audit trail",
            ("admin", true) => "Alles",
            ("admin", false) => "Everything",
            _ => scope,
        };
        let checked = if matches!(
            scope,
            "transfer:create" | "transfer:write" | "transfer:read"
        ) {
            " checked"
        } else {
            ""
        };
        scope_boxes.push_str(&format!(
            r#"<label class="check-line"><input type="checkbox" name="scope" value="{scope}"{checked}> {hint}</label>"#,
            scope = escape(scope),
            checked = checked,
            hint = escape(hint),
        ));
    }
    let key_section = format!(
        r##"<div class="card mt18" id="keys">
<h2 class="panel-heading">{title}</h2>
<p class="meta intro">{intro}</p>
<ul class="transfers">{items}{empty}</ul>
<form method="post" action="{prefix}/apikeys" class="form-stack">
  <div><label class="field" for="key-name">{name_label}</label>
    <input id="key-name" name="name" type="text" maxlength="80" placeholder="{name_ph}"></div>
  <div class="opts mt0">
    <div><label class="field" for="key-days">{days}</label><select id="key-days" name="days"><option value="90">90</option><option value="365" selected>365</option><option value="0">{never}</option></select></div>
  </div>
  <div class="opts mt0">{scopes}</div>
  <button class="primary mt0" type="submit">{create}</button>
</form>
<p class="meta mb0">{hint}</p>
</div>"##,
        title = if de { "API-Schlüssel" } else { "API keys" },
        intro = if de {
            "Langlebige Schlüssel für Skripte, CLI und Mail-Clients. Sie werden einmal angezeigt und nur als Hash gespeichert."
        } else {
            "Long lived keys for scripts, the CLI and mail clients. They are shown once and stored as a hash only."
        },
        items = key_items,
        empty = if key_items.is_empty() {
            if de {
                "<li class=\"transfer\"><p class=\"meta no-margin\">Noch keine API-Schlüssel.</p></li>"
            } else {
                "<li class=\"transfer\"><p class=\"meta no-margin\">No API keys yet.</p></li>"
            }
        } else {
            ""
        },
        prefix = prefix,
        name_label = if de { "Bezeichnung" } else { "Label" },
        name_ph = if de {
            "z. B. Nacht-Backup"
        } else {
            "e.g. nightly backup"
        },
        days = if de { "Gültig" } else { "Valid" },
        never = if de { "unbegrenzt" } else { "no expiry" },
        scopes = scope_boxes,
        create = if de {
            "API-Schlüssel anlegen"
        } else {
            "Create API key"
        },
        hint = if de {
            "Der Schlüssel wird als Authorization: Bearer <schlüssel> gesendet."
        } else {
            "Send the key as Authorization: Bearer <key>."
        },
    );
    let body = format!("{body}{voucher_section}{key_section}{note}");
    let body = format!(
        "<p><a href=\"{prefix}/organizations\">{}</a></p>{body}",
        if copy.lang == "en" {
            "Organizations"
        } else {
            "Organisationen"
        }
    );
    shell(copy, &body, "")
}

fn render_grants(copy: &Copy, row: &MyTransfer, prefix: &str) -> String {
    if row.grants.is_empty() {
        return String::new();
    }
    let de = copy.lang != "en";
    let mut items = String::new();
    for grant in &row.grants {
        let status = if grant.revoked {
            if de { "widerrufen" } else { "revoked" }.to_string()
        } else if grant.max_downloads == 0 {
            if de {
                "Limit: wie Transfer"
            } else {
                "limit: as transfer"
            }
            .to_string()
        } else {
            format!("{} / {}", grant.downloads, grant.max_downloads)
        };
        let actions = if grant.revoked {
            String::new()
        } else {
            format!(
                r##"<button class="ghost copy" type="button" data-link="{link}">{copy}</button>
    <form method="post" action="{prefix}/my/{id}/recipients/{email}/limit" class="inline-form"><input name="max_downloads" type="number" min="0" max="10000" value="{max}" class="quota-input" title="{limit_hint}"><button class="ghost" type="submit">{set}</button></form>
    <form method="post" action="{prefix}/my/{id}/recipients/{email}/revoke" class="inline-form"><button class="ghost danger" type="submit">{revoke}</button></form>"##,
                link = escape(&grant.link),
                copy = if de { "Link kopieren" } else { "Copy link" },
                prefix = prefix,
                id = escape(&row.id),
                email = escape(&grant.email),
                max = grant.max_downloads,
                limit_hint = if de {
                    "0 = Limit des Transfers"
                } else {
                    "0 = transfer limit"
                },
                set = if de { "Limit setzen" } else { "Set limit" },
                revoke = if de { "Widerrufen" } else { "Revoke" },
            )
        };
        items.push_str(&format!(
            r##"<li class="recipient"><strong>{email}</strong> <span class="meta">{status}</span><div class="actions">{actions}</div></li>"##,
            email = escape(&grant.email),
            status = status,
            actions = actions,
        ));
    }
    format!(
        r##"<ul class="recipients"><li class="meta">{label}</li>{items}</ul>"##,
        label = if de {
            "Empfängerlinks (eigener Token, einzeln widerrufbar)"
        } else {
            "Recipient links (own token, revocable separately)"
        },
        items = items,
    )
}

/// Page shown once after an API key is created: the secret is never stored or
/// shown again.
pub fn api_key_created_page(
    copy: &Copy,
    prefix: &str,
    secret: &str,
    name: &str,
    scopes: &[String],
) -> String {
    let de = copy.lang != "en";
    let body = format!(
        r##"<h1>{title}</h1>
<p class="lead">{lead}</p>
<div class="card">
<p class="meta">{name}</p>
<p><code style="display:block;overflow-wrap:anywhere;padding:12px;background:#f4f6f9;border-radius:8px">{secret}</code></p>
<p class="meta">{scopes}</p>
<p class="hint">{warn}</p>
<p class="mt16"><a class="button" href="{prefix}/my#keys">{back}</a></p>
</div>"##,
        title = if de {
            "API-Schlüssel angelegt"
        } else {
            "API key created"
        },
        lead = if de {
            "Kopieren Sie den Schlüssel jetzt: er wird nur dieses eine Mal angezeigt und ist nur als Hash gespeichert."
        } else {
            "Copy the key now: it is shown only this once and stored as a hash."
        },
        name = escape(name),
        secret = escape(secret),
        scopes = escape(&scopes.join(", ")),
        warn = if de {
            "Weitergeben wie ein Passwort; bei Verdacht unter „Meine Transfers“ widerrufen."
        } else {
            "Handle it like a password; revoke it on the My transfers page if it leaks."
        },
        prefix = prefix,
        back = if de {
            "Zurück zu Meine Transfers"
        } else {
            "Back to My transfers"
        },
    );
    shell(copy, &body, "")
}

/// Public verification page for a handover receipt.
pub fn receipt_page(
    copy: &Copy,
    prefix: &str,
    id: &str,
    valid: bool,
    key_id: &str,
    receipt_pretty: &str,
    note: &str,
) -> String {
    let de = copy.lang != "en";
    let verdict = if valid {
        if de {
            "Signatur gültig"
        } else {
            "Signature valid"
        }
    } else if de {
        "Signatur ungültig"
    } else {
        "Signature invalid"
    };
    let note = if note.is_empty() {
        String::new()
    } else {
        format!(r##"<p class="hint">{}</p>"##, escape(note))
    };
    let body = format!(
        r##"<h1>{title}</h1>
<p class="lead">{lead}</p>
<div class="card">
<p><strong>{verdict}</strong> · key {key_id}</p>
{note}
<pre style="white-space:pre-wrap;overflow-wrap:anywhere;font-size:13px">{receipt}</pre>
<p class="meta">{hint}</p>
<p class="mt16"><a class="button ghost" href="{prefix}/t/{id}/receipt.json">receipt.json</a> <a class="button ghost" href="{prefix}/verify/{id}">verify</a></p>
</div>"##,
        title = if de {
            "Übergabebeleg"
        } else {
            "Handover receipt"
        },
        lead = if de {
            "Ed25519-signiertes JSON mit Transfer-ID, Dateinamen, SHA-256, Größe, Zeitpunkt, Empfängern und Scan-Ergebnis."
        } else {
            "Ed25519-signed JSON with transfer id, file names, SHA-256, size, time, recipients and scan result."
        },
        verdict = verdict,
        key_id = escape(key_id),
        note = note,
        receipt = escape(receipt_pretty),
        hint = if de {
            "Offline prüfbar mit dem unabhängig bezogenen öffentlichen Schlüssel des Betreibers (sendwerk-cli verify-receipt --public-key HEX)."
        } else {
            "Verify offline using the operator’s independently trusted public key (sendwerk-cli verify-receipt --public-key HEX)."
        },
        prefix = prefix,
        id = escape(id),
    );
    shell(copy, &body, "")
}

pub struct AdminUser {
    pub id: String,
    pub email: String,
    pub name: String,
    pub created: String,
    pub transfers: usize,
    pub disabled: bool,
    pub quota: String,
}

pub fn admin_page(
    copy: &Copy,
    users: &[AdminUser],
    events: &[(String, String, String)],
    transfers: usize,
    bytes: u64,
    prefix: &str,
) -> String {
    let mut rows = String::new();
    for user in users {
        rows.push_str(&format!(
            r#"<li class="transfer">
  <div class="tline"><strong>{email}</strong><span class="meta">{created}</span></div>
  <div class="meta">{name} · {transfers} Transfer(s) · {quota}</div>
  <div class="actions">
    <form method="post" action="{prefix}/admin/users/{id}/toggle" class="inline-form"><button class="ghost" type="submit">{toggle}</button></form>
    <form method="post" action="{prefix}/admin/users/{id}/quota" class="inline-form"><input name="megabytes" type="number" min="1" max="1000000" placeholder="MB" class="quota-input"><button class="ghost" type="submit">{quota_set}</button></form>
  </div>
</li>"#,
            email = escape(&user.email),
            created = escape(&user.created),
            name = escape(&user.name),
            transfers = user.transfers,
            quota = escape(&user.quota),
            toggle = if user.disabled {
                if copy.lang == "de" { "Freigeben" } else { "Enable" }
            } else if copy.lang == "de" { "Sperren" } else { "Disable" },
            quota_set = if copy.lang == "de" { "Kontingent" } else { "Quota" },
            id = user.id,
            prefix = prefix,
        ));
    }

    let mut log = String::new();
    for (at, kind, subject) in events {
        log.push_str(&format!(
            "<li><span class=\"meta\">{at}</span> <strong>{kind}</strong> <span class=\"meta\">{subject}</span></li>",
            at = escape(at),
            kind = escape(kind),
            subject = escape(subject),
        ));
    }

    let body = format!(
        r#"<h1>{title}</h1>
<p><a href="{prefix}/admin/mail">{mail_label}</a></p>
<div class="card"><div class="tline"><strong>{users_label}</strong><span class="meta">{user_count}</span></div>
<div class="tline mt8"><strong>{transfers_label}</strong><span class="meta">{transfers}</span></div>
<div class="tline mt8"><strong>{bytes_label}</strong><span class="meta">{bytes}</span></div></div>
<div class="card"><h2 class="mt0">{users_heading}</h2><ul class="transfers">{rows}</ul></div>
<div class="card"><h2 class="mt0">{log_heading}</h2><ul class="events">{log}</ul></div>"#,
        title = if copy.lang == "de" {
            "Verwaltung"
        } else {
            "Administration"
        },
        mail_label = if copy.lang == "de" {
            "Mail-Anbindung"
        } else {
            "Mail integration"
        },
        users_label = if copy.lang == "de" {
            "Konten"
        } else {
            "Accounts"
        },
        transfers_label = "Transfers",
        bytes_label = if copy.lang == "de" {
            "Gespeichert"
        } else {
            "Stored"
        },
        users_heading = if copy.lang == "de" {
            "Konten"
        } else {
            "Accounts"
        },
        log_heading = if copy.lang == "de" {
            "Letzte Vorgänge"
        } else {
            "Recent events"
        },
        user_count = users.len(),
        transfers = transfers,
        bytes = human(bytes),
        rows = rows,
        log = log,
    );
    shell(copy, &body, "")
}

fn human(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{} {}", bytes, UNITS[0])
    } else {
        format!("{value:.1} {}", UNITS[unit]).replace('.', ",")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ein Template wird ueber seine Id gelesen, und wenn es fehlt, gibt es
    /// einen leeren Text statt einer Ausnahme. Der Fehler, der dazu gefuehrt
    /// hat: `$("label_done")` ohne Raute sucht ein Element mit diesem Tag,
    /// findet nichts, und `.content` warf "Cannot read properties of null".
    #[test]
    fn templates_are_read_through_the_helper_and_never_directly() {
        assert!(
            UPLOAD_JS.contains("tpl(\"label_done\")"),
            "the done label goes through tpl()"
        );
        for broken in [
            "$(\"label_done\")",
            "$(\"files_mismatch\")",
            "$(\"done_text\")",
        ] {
            assert!(
                !UPLOAD_JS.contains(broken),
                "a template read without a leading # or without the helper: {broken}"
            );
        }
        assert!(
            UPLOAD_JS.contains("const tpl = (id) =>"),
            "the helper itself is defined"
        );
    }

    #[test]
    fn an_open_upload_page_has_no_account_links() {
        let copy = copy_for("en");
        let signed_in = upload_page(&copy);
        assert!(
            signed_in.contains("Meine Transfers"),
            "the signed-in page keeps the account links"
        );
        let anonymous = open_upload_page(&copy);
        assert!(
            !anonymous.contains("Meine Transfers"),
            "no account link without an account"
        );
        assert!(
            !anonymous.contains("Abmelden"),
            "no sign-out button without a session"
        );
    }

    #[test]
    fn every_page_that_uses_the_helper_ships_the_templates() {
        let copy = copy_for("de");
        let page = upload_page(&copy);
        for id in [
            "done_text",
            "meta_text",
            "copied",
            "resume_text",
            "label_done",
            "files_mismatch",
            "pause_label",
            "continue_label",
            "retry_text",
            "eta_text",
        ] {
            assert!(
                page.contains(&format!("<template id=\"{id}\">")),
                "template {id} is missing from the upload page"
            );
        }
    }

    #[test]
    fn the_code_page_asks_for_address_and_code_and_speaks_the_right_language() {
        let de = copy_for("de");
        let page = code_entry_page(&de, "/sendwerk", None, false);
        assert!(
            page.contains(r#"action="/sendwerk/code""#),
            "form keeps the prefix"
        );
        assert!(page.contains(r#"action="/sendwerk/code/resend""#));
        assert!(page.contains(r#"name="email""#));
        assert!(page.contains(r#"name="code""#));
        assert!(
            page.contains(r#"pattern="[0-9]{8}""#),
            "eight digits asked for"
        );
        assert!(page.contains("Zugangscode eingeben"));
        assert!(!page.contains("Enter access code"));

        let en = copy_for("en");
        let page = code_entry_page(&en, "", None, false);
        assert!(page.contains("Enter access code"));
        for german in [
            "Zugangscode",
            "E-Mail-Adresse",
            "Öffnen",
            "anfordern",
            "Stunden",
        ] {
            assert!(!page.contains(german), "English page shows {german}");
        }

        let sent = code_entry_page(&en, "", None, true);
        assert!(sent.contains("a new code is on its way"));
        let error = code_entry_page(&de, "", Some("Der Code passt nicht."), false);
        assert!(error.contains("Der Code passt nicht."));
    }
}
