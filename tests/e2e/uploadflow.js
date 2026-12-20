// Der Upload im echten Browser: Wiederholung nach Netzfehlern, Pause, Restzeit,
// Link am Ende und ein Download, der Byte fuer Byte gleich ist.
//
// Aufruf: node tests/e2e/uploadflow.js <binary>
// Braucht Playwright (require('playwright')); ohne es wird uebersprungen.
const { spawn } = require("child_process");
const fs = require("fs");
const os = require("os");
const path = require("path");
const crypto = require("crypto");

let chromium;
try { ({ chromium } = require("playwright")); } catch { console.log("skip: playwright is not installed"); process.exit(0); }

const bin = process.argv[2];
const port = 8961;
const base = `http://127.0.0.1:${port}`;
const work = fs.mkdtempSync(path.join(os.tmpdir(), "sendwerk-up-"));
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
  const payload = crypto.randomBytes(12 * 1024 * 1024 + 123);
  const file = path.join(work, "daten.bin");
  fs.writeFileSync(file, payload);

  const browser = await chromium.launch();
  const page = await browser.newPage();
  await page.addInitScript(() => {
    window.policyViolations = [];
    document.addEventListener("securitypolicyviolation", (event) => {
      window.policyViolations.push(event.effectiveDirective);
    });
  });
  const first = await page.goto(base + "/?lang=en");
  const policy = first.headers()["content-security-policy"] || "";
  const nonce = await page.locator("script").first().evaluate((el) => el.nonce);
  report("the script is authorized by the page policy",
    !!nonce && policy.includes("'nonce-" + nonce + "'") && !policy.includes("unsafe-inline"));
  await page.reload();
  const next = await page.locator("script").first().evaluate((el) => el.nonce);
  report("each response gets a fresh nonce", !!next && nonce !== next);
  // Encryption is on by default; this flow covers the plain path and its QR code.
  if (await page.isChecked("#e2ee")) await page.uncheck("#e2ee");

  // Die ersten zwei Chunk-Uploads scheitern am Netz, einer mit 503.
  let puts = 0, failed = 0;
  await page.route("**/chunk/*", async (route) => {
    puts++;
    if (failed === 0) { failed++; return route.abort("connectionreset"); }
    if (failed === 1) { failed++; return route.fulfill({ status: 503, body: "{}" }); }
    return route.continue();
  });

  await page.setInputFiles("#file", file);
  await page.click("#go");

  await page.waitForFunction(() => document.querySelector(".fstate")?.textContent.includes("trying again"), null, { timeout: 15000 })
    .then(() => report("a lost connection shows a countdown", true))
    .catch(() => report("a lost connection shows a countdown", false));

  // Pause waehrend des Uploads: der Knopf ist da und wechselt seine Beschriftung.
  const pauseVisible = await page.isVisible("#pause");
  report("the pause button is shown while sending", pauseVisible);
  await page.click("#pause");
  report("pause turns into continue", (await page.textContent("#pause")) === "Continue");
  await page.click("#pause");

  await page.waitForSelector("#result:not([hidden])", { timeout: 60000 })
    .then(() => report("the upload finishes after the retries", true))
    .catch(() => report("the upload finishes after the retries", false));
  report("the failed chunks were sent again", puts >= 5, `${puts} PUT requests for 3 chunks`);

  const link = await page.inputValue("#link");
  const qrLoaded = await page.$eval("#qr", (img) => img.complete && img.naturalWidth > 0);
  report("the link is also shown as a QR code", qrLoaded);
  const id = link.split("/t/")[1];
  const view = await (await fetch(`${base}/rest/transfer/${id}`)).json();
  const downloaded = Buffer.from(await (await fetch(`${base}/download/${id}/${view.files[0].id}`)).arrayBuffer());
  report("the download is identical byte for byte", downloaded.equals(payload), `${downloaded.length} bytes`);

  const violations = await page.evaluate(() => window.policyViolations);
  report("upload has no CSP violations", violations.length === 0, violations.join(", "));
  // A non-retryable response cancels the other workers and prevents completion.
  const failedPage = await browser.newPage();
  await failedPage.goto(base + "/?lang=en");
  if (await failedPage.isChecked("#e2ee")) await failedPage.uncheck("#e2ee");
  const bigFile = path.join(work, "fatal-worker.bin");
  fs.writeFileSync(bigFile, Buffer.alloc(24 * 1024 * 1024, 17));
  let fatalPuts = 0, completions = 0;
  await failedPage.route("**/complete", route => { completions++; return route.continue(); });
  await failedPage.route("**/chunk/*", async route => {
    fatalPuts++;
    if (fatalPuts === 1) return route.fulfill({ status: 400, body: "{}" });
    await new Promise(resolve => setTimeout(resolve, 300));
    try { await route.continue(); } catch {}
  });
  await failedPage.setInputFiles("#file", bigFile);
  await failedPage.click("#go");
  await failedPage.waitForFunction(() => !document.querySelector("#go").disabled);
  await new Promise(resolve => setTimeout(resolve, 500));
  report("fatal upload cancels parallel workers before completion",
    fatalPuts >= 1 && fatalPuts <= 3 && completions === 0 && await failedPage.isHidden("#result"));
  await failedPage.close();
  await browser.close();
})().catch((error) => { console.log("  FAIL", error.message); results.push(false); })
  .finally(() => {
    server.kill();
    fs.rmSync(work, { recursive: true, force: true });
    const bad = results.filter((r) => !r).length;
    console.log(`\n${results.length - bad}/${results.length} ok`);
    process.exit(bad ? 1 : 0);
  });
