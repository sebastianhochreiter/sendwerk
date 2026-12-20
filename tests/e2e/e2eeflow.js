// Verschluesselung im Browser, von Ende zu Ende: hochladen, pruefen dass der
// Server nur Geheimtext sieht, mit dem Link in einem frischen Browser entschluesseln,
// und pruefen dass ein veraenderter Chunk oder ein fehlender Schluessel scheitert.
//
// Aufruf: node tests/e2e/e2eeflow.js <binary>
const { spawn } = require("child_process");
const fs = require("fs");
const os = require("os");
const path = require("path");
const crypto = require("crypto");
const http = require("http");

let chromium;
try { ({ chromium } = require("playwright")); } catch { console.log("skip: playwright is not installed"); process.exit(0); }

const bin = process.argv[2];
const port = 8962;
const base = `http://127.0.0.1:${port}`;
const work = fs.mkdtempSync(path.join(os.tmpdir(), "sendwerk-e2ee-"));
const results = [];
const report = (name, ok, detail = "") => { results.push(ok); console.log(`  ${ok ? "ok  " : "FAIL"} ${name}${detail ? " — " + detail : ""}`); };

const server = spawn(bin, [], {
  env: { ...process.env, SENDWERK_ADDR: `127.0.0.1:${port}`, SENDWERK_STORAGE: path.join(work, "chunks"),
    SENDWERK_DB: path.join(work, "db.redb"), SENDWERK_AUTH_REQUIRED: "0", SENDWERK_BASE_URL: base,
    SENDWERK_UPLOADS_PER_HOUR: "1000", SENDWERK_UPLOAD_BYTES_PER_HOUR: "10000000000" },
  stdio: "ignore",
});

(async () => {
  for (let i = 0; i < 80; i++) {
    try { if ((await fetch(base + "/status")).ok) break; } catch {}
    await new Promise((r) => setTimeout(r, 200));
  }
  const marker = Buffer.from("PLAINTEXT-MARKER-0123456789");
  const payload = Buffer.concat([marker, crypto.randomBytes(9 * 1024 * 1024), marker]);
  const file = path.join(work, "geheimer-vertrag.bin");
  fs.writeFileSync(file, payload);

  const browser = await chromium.launch();
  const sender = await browser.newPage();
  await sender.goto(base + "/?lang=en");
  report("encryption is on by default", await sender.isChecked("#e2ee"));
  report("the recipients field is off while encrypting", await sender.isDisabled("#recipients"));
  await sender.setInputFiles("#file", file);
  await sender.click("#go");
  await sender.waitForSelector("#result:not([hidden])", { timeout: 60000 });
  const link = await sender.inputValue("#link");
  report("the link carries the key after #", /#k=[A-Za-z0-9_-]{43}$/.test(link), link.slice(-12));
  report("no QR code for an encrypted link", await sender.isHidden("#qr"));

  const id = link.split("/t/")[1].split("#")[0];
  const view = await (await fetch(`${base}/rest/transfer/${id}`)).json();
  report("the server does not know the file name", !JSON.stringify(view).includes("geheimer-vertrag"), view.files[0].name.slice(0, 16) + "…");
  const stored = Buffer.from(await (await fetch(`${base}/download/${id}/${view.files[0].id}`)).arrayBuffer());
  report("the server holds ciphertext, not the file", !stored.includes(marker) && stored.length > payload.length, `${stored.length} bytes`);
  const refused = await fetch(`${base}/t/${id}/zip`);
  report("no ZIP and no preview for ciphertext", refused.status === 403 && (await fetch(`${base}/t/${id}/view/${view.files[0].id}`)).status === 403);
  report("no QR code from the server either", (await fetch(`${base}/t/${id}/qr.svg`)).status === 404);

  // Ein frischer Browser ohne jeden Zustand, nur mit dem Link.
  const context = await browser.newContext({ acceptDownloads: true });
  const recipient = await context.newPage();
  await recipient.goto(link);
  await recipient.waitForFunction(() => document.querySelector(".fname")?.textContent.includes("geheimer-vertrag"), null, { timeout: 15000 })
    .then(() => report("the recipient sees the decrypted name", true))
    .catch(() => report("the recipient sees the decrypted name", false));
  const [download] = await Promise.all([recipient.waitForEvent("download", { timeout: 60000 }), recipient.click(".dec")]);
  const got = fs.readFileSync(await download.path());
  report("the decrypted file is identical byte for byte", got.equals(payload), `${got.length} bytes, name ${download.suggestedFilename()}`);

  // A real interrupted TCP body, after receipt of the initial headers and
  // ciphertext bytes. The browser must resume and count one logical download.
  let interrupted = false, resumed = false;
  const proxy = http.createServer((req, res) => {
    const upstream = http.request(base + req.url, { method: req.method, headers: req.headers }, (reply) => {
      res.writeHead(reply.statusCode, reply.headers);
      if (req.url.startsWith("/download/") && !interrupted) {
        interrupted = true;
        let sent = 0;
        reply.on("data", (chunk) => {
          if (sent >= 256 * 1024) return;
          res.write(chunk);
          sent += chunk.length;
          if (sent >= 256 * 1024) {
            reply.pause();
            setTimeout(() => { res.destroy(); reply.destroy(); }, 150);
          }
        });
        reply.on("error", () => {});
      } else {
        if (req.url.startsWith("/download/") && req.headers.range && req.headers["x-sendwerk-resume"]) {
          resumed = true;
        }
        reply.pipe(res);
      }
    });
    upstream.on("error", () => res.destroy());
    req.pipe(upstream);
  });
  await new Promise((resolve) => proxy.listen(0, "127.0.0.1", resolve));
  try {
    const before = (await (await fetch(`${base}/rest/transfer/${id}`)).json()).downloads;
    const resumedPage = await context.newPage();
    await resumedPage.goto(link.replace(base, "http://127.0.0.1:" + proxy.address().port));
    await resumedPage.waitForFunction(() => document.querySelector(".fname")?.textContent.includes("geheimer"));
    const [download] = await Promise.all([
      resumedPage.waitForEvent("download", { timeout: 60000 }),
      resumedPage.click(".dec"),
    ]);
    const after = (await (await fetch(`${base}/rest/transfer/${id}`)).json()).downloads;
    report("interrupted ciphertext download resumes exactly once", interrupted && resumed &&
      fs.readFileSync(await download.path()).equals(payload) && after === before + 1);
    await resumedPage.close();
  } finally {
    proxy.closeAllConnections();
    proxy.close();
  }

  // Ohne Schluessel geht nichts.
  const keyless = await context.newPage();
  await keyless.goto(link.split("#")[0]);
  report("without the key nothing can be opened", await keyless.isDisabled(".dec"));
  report("it says why", (await keyless.textContent("#e2ee-status")).length > 10);

  // Ein falscher Schluessel.
  const wrong = await context.newPage();
  await wrong.goto(link.split("#")[0] + "#k=" + crypto.randomBytes(32).toString("base64url"));
  await wrong.waitForFunction(() => document.querySelector(".fname")?.textContent === "?", null, { timeout: 15000 })
    .then(() => report("a wrong key decrypts nothing", true)).catch(() => report("a wrong key decrypts nothing", false));

  // Ein Chunk auf der Platte wird veraendert: Entschluesseln muss scheitern.
  const chunkDir = path.join(work, "chunks");
  const find = (dir) => fs.readdirSync(dir, { withFileTypes: true }).flatMap((e) => e.isDirectory() ? find(path.join(dir, e.name)) : [path.join(dir, e.name)]);
  const chunks = find(chunkDir).filter((f) => fs.statSync(f).size > 1000);
  const victim = chunks[0];
  const bytes = fs.readFileSync(victim);
  bytes[100] ^= 0xff;
  fs.writeFileSync(victim, bytes);
  const tampered = await context.newPage();
  await tampered.goto(link);
  await tampered.waitForFunction(() => document.querySelector(".fname")?.textContent.includes("geheimer"), null, { timeout: 15000 });
  await tampered.click(".dec");
  await tampered.waitForSelector("#e2ee-status.err", { timeout: 60000 })
    .then(() => report("a changed chunk is detected", true)).catch(() => report("a changed chunk is detected", false));

  await browser.close();
})().catch((error) => { console.log("  FAIL", error.message); results.push(false); })
  .finally(() => {
    server.kill();
    fs.rmSync(work, { recursive: true, force: true });
    const bad = results.filter((r) => !r).length;
    console.log(`\n${results.length - bad}/${results.length} ok`);
    process.exit(bad ? 1 : 0);
  });
