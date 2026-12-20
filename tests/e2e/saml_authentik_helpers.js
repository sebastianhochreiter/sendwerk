// Guardrails for the manually invoked Authentik interoperability fixture.
const assert = require("node:assert/strict");

const IDP = "http://localhost:8988";
const SP = "https://127.0.0.1:8989";
const ACS = SP + "/auth/saml/acs";
const AUDIENCE = SP + "/auth/saml/metadata";

function config(env) {
  assert(env.AUTHENTIK_DISPOSABLE === "1",
    "Set AUTHENTIK_DISPOSABLE=1 only for a throwaway local Authentik instance");
  assert(/^[1-9]\d*$/.test(env.AUTHENTIK_PROVIDER_ID || "")
    && Number.isSafeInteger(Number(env.AUTHENTIK_PROVIDER_ID)),
  "Set AUTHENTIK_PROVIDER_ID to the exact numeric test provider ID");
  assert(env.AUTHENTIK_TOKEN?.trim(), "Set AUTHENTIK_TOKEN to a test-only API token");
  assert(env.AUTHENTIK_TEST_PASSWORD, "Set AUTHENTIK_TEST_PASSWORD");
  return {
    providerId: Number(env.AUTHENTIK_PROVIDER_ID),
    token: env.AUTHENTIK_TOKEN.trim(),
    username: env.AUTHENTIK_TEST_USER || "alice",
    password: env.AUTHENTIK_TEST_PASSWORD,
  };
}

// A clean environment for every subprocess: never inherit AUTHENTIK_TOKEN,
// AUTHENTIK_TEST_PASSWORD, SENDWERK_* or unrelated CI credentials.
function childEnv(env) {
  return Object.fromEntries(["PATH", "HOME", "USER", "LANG", "LC_ALL", "TMPDIR",
    "XDG_CACHE_HOME", "PLAYWRIGHT_BROWSERS_PATH"].filter(key => env[key] !== undefined)
    .map(key => [key, env[key]]));
}

async function verifyProvider(api, providerId) {
  const app = await api("GET", "/core/applications/sendwerk/");
  assert(app.slug === "sendwerk" && Number(app.provider) === providerId,
    "The sendwerk application is not bound to the explicit test provider");
  const provider = await api("GET", "/providers/saml/" + providerId + "/");
  assert(Number(provider.pk) === providerId && provider.acs_url === ACS
    && provider.audience === AUDIENCE, "Test provider must have the local ACS and audience");
  assert(typeof provider.assertion_valid_not_on_or_after === "string",
    "Test provider must expose its assertion validity setting");
  return provider;
}

// Restore even if the PATCH times out after it was applied, or the test fails.
async function withOverride(api, providerId, field, value, test) {
  assert(["audience", "assertion_valid_not_on_or_after"].includes(field));
  const endpoint = "/providers/saml/" + providerId + "/";
  const current = await api("GET", endpoint);
  const original = current[field];
  assert(typeof original === "string", "Cannot snapshot provider setting");
  console.log("Temporary provider change; recovery if interrupted: "
    + JSON.stringify({ providerId, [field]: original }));
  try {
    await api("PATCH", endpoint, { [field]: value });
    const changed = await api("GET", endpoint);
    assert(changed[field] === value, "Override was not applied");
    return await test();
  } finally {
    await api("PATCH", endpoint, { [field]: original });
    const restored = await api("GET", endpoint);
    assert(restored[field] === original, "Provider restoration failed; discard the test instance");
  }
}

module.exports = { IDP, SP, ACS, AUDIENCE, config, childEnv, verifyProvider, withOverride };
