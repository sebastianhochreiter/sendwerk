// Independent Authentik SAML interoperability test for Sendwerk.
// Not part of CI (Authentik is a heavy stack). Requires a running Authentik at
// http://localhost:8988 with app slug "sendwerk", user alice/example.test and
// admin token in AUTHENTIK_TOKEN.
const { chromium } = require("/data/work/sendwerk/tests/e2e/node_modules/playwright");
const { spawn, execFileSync } = require("child_process");
const fs = require("fs");
const os = require("os");
const path = require("path");
const http = require("http");
const https = require("https");
const assert = require("assert/strict");

const work = fs.mkdtempSync(path.join(os.tmpdir(), "sendwerk-ak-"));
let metadata;
const sp = "https://127.0.0.1:8989";
const idpEntity = "http://localhost:8988/application/saml/sendwerk/metadata/";
const token = process.env.AUTHENTIK_TOKEN || fs.readFileSync("/opt/authentik-token", "utf8").trim();
let browser, server, proxy;

const sleep = (ms) => new Promise(r => setTimeout(r, ms));
async function api(method, path, body) {
  const response = await fetch("http://localhost:8988/api/v3" + path, {
    method,
    headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  assert(response.ok, `${method} ${path} -> ${response.status}`);
  return response.json();
}
function rawPost(url, body, cookie) {
  return new Promise((resolve, reject) => {
    const target = new URL(url);
    const req = https.request({ hostname: target.hostname, port: target.port, path: target.pathname,
      method: "POST", rejectUnauthorized: false,
      headers: { "content-type": "application/x-www-form-urlencoded", "content-length": Buffer.byteLength(body), cookie } },
      res => { let data = ""; res.on("data", c => data += c); res.on("end", () => resolve({ status: res.statusCode, body: data })); });
    req.on("error", reject);
    req.end(body);
  });
}
async function loginFlow(options = {}) {
  const context = await browser.newContext({ ignoreHTTPSErrors: true });
  const page = await context.newPage();
  let acsRequest = null;
  if (options.tamper) {
    await page.route("**/auth/saml/acs", async route => {
      const request = route.request();
      acsRequest = { postData: request.postData(), cookie: (await context.cookies(sp)).map(c => `${c.name}=${c.value}`).join("; ") };
      await route.abort();
    });
  }
  await page.goto(sp + "/auth/saml/login");
  await page.locator("#ak-identifier-input").waitFor({ timeout: 30000 });
  await page.locator("#ak-identifier-input").fill("alice");
  await page.locator("#ak-identifier-input").press("Enter");
  await page.locator("#ak-stage-password-input").waitFor({ state: "visible", timeout: 30000 });
  await page.locator("#ak-stage-password-input").fill("test-only-password");
  if (!options.tamper) {
    const acs = page.waitForResponse(r => r.url() === sp + "/auth/saml/acs" && r.request().method() === "POST", { timeout: 30000 });
    const stateCookie = (await context.cookies(sp)).find(c => c.name === "sendwerk_saml");
    await page.locator("#ak-stage-password-input").press("Enter");
    const response = await acs;
    const request = response.request();
    return { context, page, response, request, stateCookie };
  } else {
    await page.locator("#ak-stage-password-input").press("Enter");
    for (let i = 0; i < 100 && !acsRequest; i++) await sleep(100);
    assert(acsRequest, "ACS request was not intercepted");
    const params = new URLSearchParams(acsRequest.postData);
    const xml = Buffer.from(params.get("SAMLResponse"), "base64").toString("utf8");
    // Flip characters inside the first SignatureValue element.
    const tampered = xml.replace(/<([^:>]*:)?SignatureValue>([^<]+)<\/([^:>]*:)?SignatureValue>/, (m, p1, value, p2) => {
      const flipped = (value[10] === "A" ? "B" : "A");
      return `<${p1 || ""}SignatureValue>${value.slice(0, 10)}${flipped}${value.slice(11)}</${p2 || ""}SignatureValue>`;
    });
    assert.notEqual(tampered, xml, "signature value found");
    params.set("SAMLResponse", Buffer.from(tampered, "utf8").toString("base64"));
    const result = await rawPost(sp + "/auth/saml/acs", params.toString(), acsRequest.cookie);
    await context.close();
    return { status: result.status, body: result.body };
  }
}

(async () => {
  const response = await fetch("http://localhost:8988/application/saml/sendwerk/metadata/");
  assert(response.ok, "Authentik metadata not reachable");
  metadata = path.join(work, "metadata.xml");
  fs.writeFileSync(metadata, await response.text());
  const key = path.join(work, "key.pem"), cert = path.join(work, "cert.pem");
  execFileSync("openssl", ["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
    "-subj", "/CN=127.0.0.1", "-keyout", key, "-out", cert], { stdio: "ignore" });
  server = spawn(process.argv[2] || "/data/work/sendwerk/target/debug/sendwerk", [], { env: {
    ...process.env, SENDWERK_ADDR: "127.0.0.1:8990",
    SENDWERK_STORAGE: path.join(work, "chunks"), SENDWERK_DB: path.join(work, "db.redb"),
    SENDWERK_BASE_URL: sp, SENDWERK_AUTH_REQUIRED: "1",
    SENDWERK_SAML_IDP_METADATA: metadata, SENDWERK_SAML_IDP_ENTITY_ID: idpEntity,
    SENDWERK_SAML_ALLOWED_DOMAINS: "example.test", SENDWERK_TRUST_PROXY: "1",
    RUST_LOG: "warn",
  }, stdio: ["ignore", "inherit", "inherit"] });
  proxy = https.createServer({ key: fs.readFileSync(key), cert: fs.readFileSync(cert) }, (req, res) => {
    const upstream = http.request("http://127.0.0.1:8990" + req.url, {
      method: req.method, headers: { ...req.headers, "x-forwarded-proto": "https", "x-real-ip": "127.0.0.1" },
    }, reply => { res.writeHead(reply.statusCode, reply.headers); reply.pipe(res); });
    upstream.on("error", () => { res.writeHead(502); res.end(); });
    req.pipe(upstream);
  });
  await new Promise(r => proxy.listen(8989, "127.0.0.1", r));
  for (let i = 0; i < 100; i++) {
    try { if ((await fetch("http://127.0.0.1:8990/status")).ok) break; } catch {}
    await sleep(200);
  }
  browser = await chromium.launch(process.env.CHROMIUM_PATH ? { executablePath: process.env.CHROMIUM_PATH } : {});

  // 1. Positive: real login, signed assertion, cross-site POST, session.
  const ok = await loginFlow();
  assert.equal(ok.response.status(), 303);
  await ok.page.waitForURL(sp + "/my**");
  assert((await ok.context.cookies(sp)).some(c => c.name === "sendwerk_session" && c.secure && c.httpOnly));
  const signedIn = await ok.page.request.get(sp + "/rest/transfers");
  assert.equal(signedIn.status(), 200);
  const anonymous = await browser.newContext({ ignoreHTTPSErrors: true });
  assert.equal((await anonymous.request.get(sp + "/rest/transfers", { maxRedirects: 0 })).status(), 401);
  await anonymous.close();
  console.log("1. Authentik login, signed assertion and cross-site POST: OK");

  // 2. Replay: the exact same SAMLResponse and state cookie a second time.
  const replayCookie = `sendwerk_saml=${ok.stateCookie.value}`;
  const replay = await rawPost(sp + "/auth/saml/acs", ok.request.postData(), replayCookie);
  assert.equal(replay.status, 401);
  console.log("2. Replayed SAML response refused: 401");

  // 3. Wrong audience: Authentik signs for a foreign SP entity id.
  const providers = await api("GET", "/providers/saml/?search=Sendwerk");
  const provider = providers.results[0];
  const originalAudience = provider.audience;
  await api("PATCH", `/providers/saml/${provider.pk}/`, { audience: "https://wrong.example.test/auth/saml/metadata" });
  try {
    const wrong = await loginFlow();
    assert.equal(wrong.response.status(), 401);
    console.log("3. Signed assertion with wrong audience refused: 401");
    await wrong.context.close();
  } finally {
    await api("PATCH", `/providers/saml/${provider.pk}/`, { audience: originalAudience });
  }

  // 4. Expired assertion: Authentik signs a condition that is already past.
  const originalValid = provider.assertion_valid_not_on_or_after;
  await api("PATCH", `/providers/saml/${provider.pk}/`, { assertion_valid_not_on_or_after: "seconds=-600" });
  try {
    const expired = await loginFlow();
    assert.equal(expired.response.status(), 401);
    console.log("4. Signed assertion with expired condition refused: 401");
    await expired.context.close();
  } finally {
    await api("PATCH", `/providers/saml/${provider.pk}/`, { assertion_valid_not_on_or_after: originalValid });
  }

  // 5. Tampered signature in a freshly signed assertion.
  const tampered = await loginFlow({ tamper: true });
  assert.equal(tampered.status, 401);
  console.log("5. Tampered XML signature refused: 401");

  console.log("Authentik SAML test passed");
})().catch(error => { console.error(error); process.exitCode = 1; }).finally(async () => {
  if (browser) await browser.close();
  if (proxy) { proxy.closeAllConnections(); proxy.close(); }
  if (server) server.kill();
  fs.rmSync(work, { recursive: true, force: true });
});
