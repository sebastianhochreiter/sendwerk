// Independent Authentik SAML interoperability test. Manual, disposable loopback fixture only.
// See tests/e2e/AUTHENTIK.md for setup and recovery instructions.
const { chromium } = require("playwright");
const { spawn, execFileSync } = require("child_process");
const fs = require("fs");
const os = require("os");
const path = require("path");
const http = require("http");
const https = require("https");
const { inflateRawSync } = require("node:zlib");
const assert = require("assert/strict");

const { IDP, SP: sp, ACS, AUDIENCE, config, childEnv, verifyProvider, withOverride } = require("./saml_authentik_helpers");
const fixture = config(process.env);
assert(process.argv[2], "Usage: node tests/e2e/saml_authentik.js path/to/sendwerk");
const binary = path.resolve(process.argv[2]);
fs.accessSync(binary, fs.constants.X_OK);
const env = childEnv(process.env);
const work = fs.mkdtempSync(path.join(os.tmpdir(), "sendwerk-ak-"));
const idpEntity = IDP + "/application/saml/sendwerk/metadata/";
let browser, server, proxy, parser;
const seenIds = new Set();

const sleep = (ms) => new Promise(r => setTimeout(r, ms));
async function api(method, path, body) {
  const response = await fetch(IDP + "/api/v3" + path, {
    redirect: "error", signal: AbortSignal.timeout(15000),
    method,
    headers: { Authorization: `Bearer ${fixture.token}`, "Content-Type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  assert(response.ok, `${method} ${path} -> ${response.status}`);
  return response.json();
}
function rawPost(body, cookie) {
  return new Promise((resolve, reject) => {
    // The certificate exception is deliberately confined to our own test proxy.
    const target = new URL(ACS);
    const req = https.request({ hostname: target.hostname, port: target.port, path: target.pathname,
      method: "POST", rejectUnauthorized: false,
      headers: { "content-type": "application/x-www-form-urlencoded", "content-length": Buffer.byteLength(body), cookie } },
      res => { let data = ""; res.on("data", c => data += c); res.on("end", () => resolve({ status: res.statusCode, body: data })); });
    req.on("error", reject);
    req.setTimeout(15000, () => req.destroy(new Error("ACS request timed out")));
    req.end(body);
  });
}
// Check the actual fresh response, not merely the resulting HTTP status. XML
// inspection here does not replace Sendwerk's cryptographic validation.
async function inspectResponse(postData, { audience = AUDIENCE, expired = false } = {}, outbound) {
  const params = new URLSearchParams(postData);
  assert(params.get("SAMLResponse") && outbound?.get("SAMLRequest"), "SAML request/response missing");
  // RelayState is optional in SAML; if sent by the SP it must come back unchanged.
  if (outbound.has("RelayState")) {
    assert(params.get("RelayState") === outbound.get("RelayState"), "RelayState did not match");
  }
  const requestXml = inflateRawSync(Buffer.from(outbound.get("SAMLRequest"), "base64"),
    { maxOutputLength: 1024 * 1024 }).toString("utf8");
  const requestId = await parser.evaluate(xml => {
    const root = new DOMParser().parseFromString(xml, "text/xml").documentElement;
    if (root.localName !== "AuthnRequest" || root.namespaceURI !== "urn:oasis:names:tc:SAML:2.0:protocol") return null;
    return root.getAttribute("ID");
  }, requestXml);
  assert(requestId, "No outbound AuthnRequest ID");
  const xml = Buffer.from(params.get("SAMLResponse"), "base64").toString("utf8");
  const result = await parser.evaluate(xml => {
    const doc = new DOMParser().parseFromString(xml, "text/xml");
    const assertionNS = "urn:oasis:names:tc:SAML:2.0:assertion";
    const protocolNS = "urn:oasis:names:tc:SAML:2.0:protocol";
    const signatureNS = "http://www.w3.org/2000/09/xmldsig#";
    const asserts = [...doc.getElementsByTagNameNS(assertionNS, "Assertion")];
    const response = doc.documentElement;
    if (response.localName !== "Response" || response.namespaceURI !== protocolNS || asserts.length !== 1) return null;
    const assertion = asserts[0];
    const conditions = assertion.getElementsByTagNameNS(assertionNS, "Conditions")[0];
    const status = response.getElementsByTagNameNS(protocolNS, "StatusCode")[0];
    return {
      assertionId: assertion.getAttribute("ID"), responseId: response.getAttribute("ID"),
      inResponseTo: response.getAttribute("InResponseTo"),
      destination: response.getAttribute("Destination"),
      success: status?.getAttribute("Value") === "urn:oasis:names:tc:SAML:2.0:status:Success",
      signed: [...assertion.children].some(child => child.localName === "Signature" && child.namespaceURI === signatureNS),
      audiences: [...assertion.getElementsByTagNameNS(assertionNS, "Audience")].map(a => a.textContent),
      expiry: Date.parse(conditions?.getAttribute("NotOnOrAfter")),
    };
  }, xml);
  assert(result?.success && result.signed && result.inResponseTo === requestId,
    "Expected signed assertion correlated to the fresh SP request");
  assert.equal(result.destination, ACS);
  assert.deepEqual(result.audiences, [audience]);
  assert(Number.isFinite(result.expiry) && (expired ? result.expiry < Date.now() : result.expiry > Date.now()),
    "The signed assertion did not contain the expected validity condition");
  for (const id of [result.assertionId, result.responseId]) {
    assert(id && !seenIds.has(id), "Expected new response and assertion IDs");
    seenIds.add(id);
  }
  return xml;
}
async function loginFlow(options = {}) {
  const context = await browser.newContext({ ignoreHTTPSErrors: true, serviceWorkers: "block" });
  // Do not allow this test browser (with the fixture password) to visit a remote IdP.
  await context.route("**/*", route => {
    const url = new URL(route.request().url());
    return [IDP, sp].includes(url.origin) ? route.continue() : route.abort();
  });
  const page = await context.newPage();
  let acsRequest = null, outbound = null;
  page.on("request", request => {
    const url = new URL(request.url());
    if (url.origin === IDP && url.searchParams.has("SAMLRequest")) outbound = url.searchParams;
  });
  if (options.tamper) {
    await page.route(ACS, async route => {
      const request = route.request();
      acsRequest = { postData: request.postData(), cookie: (await context.cookies(sp)).map(c => `${c.name}=${c.value}`).join("; ") };
      await route.abort();
    });
  }
  await page.goto(sp + "/auth/saml/login");
  await page.locator("#ak-identifier-input").waitFor({ timeout: 30000 });
  await page.locator("#ak-identifier-input").fill(fixture.username);
  await page.locator("#ak-identifier-input").press("Enter");
  await page.locator("#ak-stage-password-input").waitFor({ state: "visible", timeout: 30000 });
  await page.locator("#ak-stage-password-input").fill(fixture.password);
  if (!options.tamper) {
    const acs = page.waitForResponse(r => r.url() === sp + "/auth/saml/acs" && r.request().method() === "POST", { timeout: 30000 });
    const stateCookie = (await context.cookies(sp)).find(c => c.name === "sendwerk_saml");
    await page.locator("#ak-stage-password-input").press("Enter");
    const response = await acs;
    const request = response.request();
    assert(stateCookie?.value, "Fresh SAML state cookie missing");
    await inspectResponse(request.postData(), options, outbound);
    return { context, page, response, request, stateCookie };
  } else {
    await page.locator("#ak-stage-password-input").press("Enter");
    for (let i = 0; i < 100 && !acsRequest; i++) await sleep(100);
    assert(acsRequest, "ACS request was not intercepted");
    const params = new URLSearchParams(acsRequest.postData);
    const xml = await inspectResponse(acsRequest.postData, {}, outbound);
    assert(acsRequest.cookie.includes("sendwerk_saml="), "Fresh SAML state cookie missing");
    // Flip characters inside the first SignatureValue element.
    const tampered = xml.replace(/<([^:>]*:)?SignatureValue>([^<]+)<\/([^:>]*:)?SignatureValue>/, (m, p1, value, p2) => {
      const flipped = (value[10] === "A" ? "B" : "A");
      return `<${p1 || ""}SignatureValue>${value.slice(0, 10)}${flipped}${value.slice(11)}</${p2 || ""}SignatureValue>`;
    });
    assert.notEqual(tampered, xml, "signature value found");
    params.set("SAMLResponse", Buffer.from(tampered, "utf8").toString("base64"));
    const result = await rawPost(params.toString(), acsRequest.cookie);
    await context.close();
    return { status: result.status, body: result.body };
  }
}

(async () => {
  await verifyProvider(api, fixture.providerId);
  console.log("Authentik provider configuration verified");
  // Authentik's public metadata endpoint redirects to its download API.
  // Never send credentials or follow a redirect outside this disposable IdP.
  let url = new URL(idpEntity), response;
  for (let hop = 0; hop < 4; hop++) {
    response = await fetch(url, { redirect: "manual", signal: AbortSignal.timeout(15000) })
      .catch(error => { throw Error("Authentik metadata request failed: " + (error.cause?.code || error.name)); });
    if (![301, 302, 303, 307, 308].includes(response.status)) break;
    const location = response.headers.get("location");
    assert(location, "Metadata redirect has no location");
    url = new URL(location, url);
    assert(url.origin === IDP && !url.username && !url.password, "Metadata redirect left the local fixture");
    await response.body?.cancel();
  }
  assert(response.ok, "Authentik metadata not reachable: HTTP " + response.status);
  const metadata = path.join(work, "metadata.xml");
  fs.writeFileSync(metadata, await response.text());
  const key = path.join(work, "key.pem"), cert = path.join(work, "cert.pem");
  execFileSync("openssl", ["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
    "-subj", "/CN=127.0.0.1", "-keyout", key, "-out", cert], { stdio: "ignore", env });
  server = spawn(binary, [], { env: {
    ...env, SENDWERK_ADDR: "127.0.0.1:8990",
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
  await new Promise((resolve, reject) => {
    proxy.once("error", reject);
    proxy.listen(8989, "127.0.0.1", resolve);
  });
  let ready = false;
  for (let i = 0; i < 100; i++) {
    assert(server.exitCode === null && server.signalCode === null, "Sendwerk exited before startup");
    try {
      if ((await fetch("http://127.0.0.1:8990/status", { signal: AbortSignal.timeout(1000) })).ok) {
        ready = true; break;
      }
    } catch {}
    await sleep(200);
  }
  assert(ready, "Sendwerk not ready");
  browser = await chromium.launch({ env, ...(process.env.CHROMIUM_PATH
    ? { executablePath: process.env.CHROMIUM_PATH } : {}) });
  parser = await browser.newPage();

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
  const replay = await rawPost(ok.request.postData(), replayCookie);
  assert.equal(replay.status, 401);
  assert(replay.body === "unknown or expired SAML request", "Replay was not rejected by pending-state validation");
  await ok.context.close();
  console.log("2. Replayed SAML response refused: 401");

  // 3. Wrong audience: Authentik signs for a foreign SP entity id.
  const foreign = "https://wrong.example.test/auth/saml/metadata";
  await withOverride(api, fixture.providerId, "audience", foreign, async () => {
    const wrong = await loginFlow({ audience: foreign });
    try {
      assert.equal(wrong.response.status(), 401);
      assert(await wrong.response.text() === "SAML response refused", "Wrong audience did not reach SAML validation");
      assert(!(await wrong.context.cookies(sp)).some(c => c.name === "sendwerk_session"));
      console.log("3. Signed assertion with wrong audience refused: 401");
    } finally { await wrong.context.close(); }
  });

  // 4. Expired assertion: Authentik signs a condition that is already past.
  await withOverride(api, fixture.providerId, "assertion_valid_not_on_or_after", "seconds=-600", async () => {
    const expired = await loginFlow({ expired: true });
    try {
      assert.equal(expired.response.status(), 401);
      assert(await expired.response.text() === "SAML response refused", "Expired assertion did not reach SAML validation");
      assert(!(await expired.context.cookies(sp)).some(c => c.name === "sendwerk_session"));
      console.log("4. Signed assertion with expired condition refused: 401");
    } finally { await expired.context.close(); }
  });

  // 5. Tampered signature in a freshly signed assertion.
  const tampered = await loginFlow({ tamper: true });
  assert.equal(tampered.status, 401);
  assert(tampered.body === "SAML response refused", "Tampered signature did not reach SAML validation");
  console.log("5. Tampered XML signature refused: 401");

  // A fresh successful sign-in proves the fixture settings were restored.
  await verifyProvider(api, fixture.providerId);
  const restored = await loginFlow();
  assert.equal(restored.response.status(), 303);
  await restored.page.waitForURL(sp + "/my**");
  assert.equal((await restored.page.request.get(sp + "/rest/transfers")).status(), 200);
  await restored.context.close();
  console.log("Authentik SAML test passed");
})().catch(error => {
  // Browser error diagnostics can contain filled form values. Never log the
  // raw Error object, authorization header, XML assertion, or password.
  const message = String(error.message || "test failed")
    .replaceAll(fixture.token, "[REDACTED]")
    .replaceAll(fixture.password, "[REDACTED]");
  console.error(message);
  process.exitCode = 1;
}).finally(async () => {
  if (browser) await browser.close();
  if (proxy) { proxy.closeAllConnections(); proxy.close(); }
  if (server) server.kill();
  fs.rmSync(work, { recursive: true, force: true });
});
