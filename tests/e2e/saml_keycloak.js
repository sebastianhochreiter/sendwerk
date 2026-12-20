// Independent SAML IdP interoperability, including a real cross-site HTTPS POST.
const { chromium } = require("playwright");
const { spawn, execFileSync } = require("child_process");
const fs = require("fs");
const os = require("os");
const path = require("path");
const http = require("http");
const https = require("https");
const assert = require("assert/strict");

const work = fs.mkdtempSync(path.join(os.tmpdir(), "sendwerk-keycloak-"));
const sp = "https://127.0.0.1:8989";
const idp = "http://localhost:8988/realms/sendwerk-ci";
let browser, server, proxy;
const sleep = (ms) => new Promise(resolve => setTimeout(resolve, ms));
(async () => {
  let metadata;
  for (let i = 0; i < 120; i++) {
    try {
      const response = await fetch("http://127.0.0.1:8988/realms/sendwerk-ci/protocol/saml/descriptor");
      if (response.ok) { metadata = await response.text(); break; }
    } catch {}
    await sleep(1000);
  }
  assert(metadata, "Keycloak metadata not ready");
  fs.writeFileSync(path.join(work, "metadata.xml"), metadata);
  const key = path.join(work, "key.pem"), cert = path.join(work, "cert.pem");
  execFileSync("openssl", ["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
    "-subj", "/CN=127.0.0.1", "-keyout", key, "-out", cert], { stdio: "ignore" });
  server = spawn(process.argv[2], [], { env: {
    ...process.env, SENDWERK_ADDR: "127.0.0.1:8990",
    SENDWERK_STORAGE: path.join(work, "chunks"), SENDWERK_DB: path.join(work, "db.redb"),
    SENDWERK_BASE_URL: sp, SENDWERK_AUTH_REQUIRED: "1",
    SENDWERK_SAML_IDP_ENTITY_ID: idp, SENDWERK_SAML_IDP_METADATA: path.join(work, "metadata.xml"),
    SENDWERK_SAML_ALLOWED_DOMAINS: "example.test", SENDWERK_TRUST_PROXY: "1",
  }, stdio: "inherit" });
  proxy = https.createServer({ key: fs.readFileSync(key), cert: fs.readFileSync(cert) }, (req, res) => {
    const upstream = http.request("http://127.0.0.1:8990" + req.url, {
      method: req.method, headers: { ...req.headers, "x-forwarded-proto": "https", "x-real-ip": "127.0.0.1" },
    }, reply => { res.writeHead(reply.statusCode, reply.headers); reply.pipe(res); });
    upstream.on("error", () => { res.writeHead(502); res.end(); });
    req.pipe(upstream);
  });
  await new Promise(resolve => proxy.listen(8989, "127.0.0.1", resolve));
  let ready = false;
  for (let i = 0; i < 100; i++) {
    try { if ((await fetch("http://127.0.0.1:8990/status")).ok) { ready = true; break; } } catch {}
    await sleep(200);
  }
  assert(ready, "Sendwerk not ready");
  browser = await chromium.launch();
  const context = await browser.newContext({ ignoreHTTPSErrors: true });
  const page = await context.newPage();
  await page.goto(sp + "/auth/saml/login");
  await page.locator("#username").fill("alice");
  await page.locator("#password").fill("test-only-password");
  const acs = page.waitForResponse(response => response.url() === sp + "/auth/saml/acs"
    && response.request().method() === "POST");
  await page.locator("#kc-login").click();
  assert.equal((await acs).status(), 303);
  await page.waitForURL(sp + "/my**");
  assert((await context.cookies(sp)).some(cookie => cookie.name === "sendwerk_session" && cookie.secure && cookie.httpOnly));
  // /my does not render the account email. Assert a protected REST endpoint
  // works with the actual browser session and is denied without it.
  const signedIn = await page.request.get(sp + "/rest/transfers");
  assert.equal(signedIn.status(), 200);
  const anonymous = await browser.newContext({ ignoreHTTPSErrors: true });
  const denied = await anonymous.request.get(sp + "/rest/transfers", { maxRedirects: 0 });
  assert.equal(denied.status(), 401);
  await anonymous.close();
  console.log("Independent Keycloak SAML login and cross-site browser POST passed");
})().catch(error => { console.error(error); process.exitCode = 1; }).finally(async () => {
  if (browser) await browser.close();
  if (proxy) { proxy.closeAllConnections(); proxy.close(); }
  if (server) server.kill();
  fs.rmSync(work, { recursive: true, force: true });
});
