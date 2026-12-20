const test = require("node:test");
const assert = require("node:assert/strict");
const { config, childEnv, verifyProvider, withOverride, ACS, AUDIENCE } = require("./saml_authentik_helpers");

const valid = {
  AUTHENTIK_DISPOSABLE: "1", AUTHENTIK_PROVIDER_ID: "42",
  AUTHENTIK_TOKEN: "fake-test-token", AUTHENTIK_TEST_PASSWORD: "fixture-password",
};
test("manual harness requires explicit isolated fixture and secrets", () => {
  for (const key of Object.keys(valid)) {
    assert.throws(() => config({ ...valid, [key]: "" }));
  }
  for (const id of ["0", "-1", "42/../", "1.5", "9007199254740992"]) {
    assert.throws(() => config({ ...valid, AUTHENTIK_PROVIDER_ID: id }));
  }
  assert.equal(config(valid).providerId, 42);
});
test("subprocesses inherit no fixture or application secrets", () => {
  assert.deepEqual(childEnv({ ...valid, SENDWERK_API_KEY: "secret", GITHUB_TOKEN: "secret",
    PATH: "/usr/bin", LANG: "C" }), { PATH: "/usr/bin", LANG: "C" });
});
test("provider must belong to the exact local app and ACS", async () => {
  let app = { slug: "sendwerk", provider: 42 };
  let provider = { pk: 42, acs_url: ACS, audience: AUDIENCE, assertion_valid_not_on_or_after: "seconds=300" };
  const api = async (_, path) => path.startsWith("/core/") ? app : provider;
  await verifyProvider(api, 42);
  app = { ...app, provider: 43 };
  await assert.rejects(verifyProvider(api, 42));
  app.provider = 42;
  provider = { ...provider, acs_url: "https://production.invalid/acs" };
  await assert.rejects(verifyProvider(api, 42));
});
test("restore provider after a rejected test or lost PATCH response", async () => {
  for (const loseResponse of [false, true]) {
    const state = { audience: AUDIENCE };
    let calls = 0;
    const api = async (method, path, body) => {
      assert.equal(path, "/providers/saml/42/");
      if (method === "PATCH") {
        Object.assign(state, body);
        if (++calls === 1 && loseResponse) throw Error("connection lost after write");
      }
      return { ...state };
    };
    await assert.rejects(withOverride(api, 42, "audience", "foreign", async () => {
      assert.equal(state.audience, "foreign");
      throw Error("test failure");
    }));
    assert.equal(state.audience, AUDIENCE);
    assert.equal(calls, 2);
  }
});
test("successful override restores expiry", async () => {
  const state = { assertion_valid_not_on_or_after: "seconds=300" };
  const api = async (method, _, body) => {
    if (method === "PATCH") Object.assign(state, body);
    return { ...state };
  };
  assert.equal(await withOverride(api, 42, "assertion_valid_not_on_or_after", "seconds=-600", async () => {
    assert.equal(state.assertion_valid_not_on_or_after, "seconds=-600");
    return "passed";
  }), "passed");
  assert.equal(state.assertion_valid_not_on_or_after, "seconds=300");
});
