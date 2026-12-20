// Provision the freshly created, loopback-only CI fixture, never a real IdP.
const assert = require("node:assert/strict");
const { IDP, ACS, AUDIENCE } = require("./saml_authentik_helpers");
const { AUTHENTIK_TOKEN: token, AUTHENTIK_TEST_PASSWORD: password,
  AUTHENTIK_DISPOSABLE: disposable } = process.env;
assert(disposable === "1" && token && password, "Disposable fixture credentials required");

async function api(method, path, body) {
  const response = await fetch(IDP + "/api/v3" + path, {
    method, redirect: "error", signal: AbortSignal.timeout(10000),
    headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  if (!response.ok) {
    // Never print response values or credentials. Validation keys aid debugging.
    let fields = [];
    try { fields = Object.keys(await response.json()); } catch {}
    throw Error(method + " " + path + " -> " + response.status + " fields=" + fields.join(","));
  }
  return response.status === 204 ? null : response.json();
}

async function list(path) {
  const response = await api("GET", path + "?page_size=100");
  assert(Array.isArray(response.results), "Expected paginated results");
  return response.results;
}

function unique(rows, predicate, label) {
  const matches = rows.filter(predicate);
  assert(matches.length === 1, "Expected exactly one " + label);
  return matches[0];
}

async function defaults() {
  const flows = await list("/flows/instances/");
  const auth = unique(flows, f => f.slug === "default-authentication-flow", "authentication flow");
  const authorize = unique(flows, f => f.slug === "default-provider-authorization-implicit-consent", "authorization flow");
  const invalidate = unique(flows, f => f.slug === "default-provider-invalidation-flow", "invalidation flow");
  const mappings = await list("/propertymappings/provider/saml/");
  const email = unique(mappings, m => m.name === "authentik default SAML Mapping: Email", "email mapping");
  const certs = await list("/crypto/certificatekeypairs/");
  const signing = unique(certs, c => c.private_key_available && c.key_type === "rsa"
    && c.name === "authentik Self-signed Certificate", "fixture signing certificate");
  return { auth, authorize, invalidate, email, signing };
}

async function main() {
  let setup, lastError;
  for (let i = 0; i < 120; i++) {
    try {
      setup = await defaults();
      break;
    } catch (error) {
      lastError = error;
      await new Promise(resolve => setTimeout(resolve, 3000));
    }
  }
  if (!setup) throw Error("Authentik bootstrap did not finish: " + lastError?.message);
  const { auth, authorize, invalidate, email, signing } = setup;
  const mapping = email.pm_uuid || email.pk;
  assert(mapping && signing.pk, "Fixture mapping or certificate missing");
  const user = await api("POST", "/core/users/", {
    username: "alice", name: "Sendwerk fixture", email: "alice@example.test",
    is_active: true, type: "internal",
  });
  assert(user.pk && !user.is_superuser, "Expected unprivileged fixture user");
  await api("POST", "/core/users/" + user.pk + "/set_password/", { password });
  const provider = await api("POST", "/providers/saml/", {
    name: "Sendwerk disposable fixture",
    authentication_flow: auth.pk, authorization_flow: authorize.pk,
    invalidation_flow: invalidate.pk, acs_url: ACS, audience: AUDIENCE,
    issuer_override: IDP + "/application/saml/sendwerk/metadata/",
    assertion_valid_not_before: "seconds=-60",
    assertion_valid_not_on_or_after: "seconds=300",
    session_valid_not_on_or_after: "hours=1",
    property_mappings: [mapping], name_id_mapping: mapping,
    signing_kp: signing.pk, sign_assertion: true, sign_response: true,
    verification_kp: null, encryption_kp: null, sp_binding: "post",
    digest_algorithm: "http://www.w3.org/2001/04/xmlenc#sha256",
    signature_algorithm: "http://www.w3.org/2001/04/xmldsig-more#rsa-sha256",
    default_name_id_policy: "urn:oasis:names:tc:SAML:1.1:nameid-format:emailAddress",
  });
  assert(Number.isSafeInteger(provider.pk) && provider.pk > 0, "Invalid provider ID");
  await api("POST", "/core/applications/", { name: "Sendwerk", slug: "sendwerk", provider: provider.pk });
  process.stdout.write(String(provider.pk));
}

main().catch(error => {
  console.error(String(error.message).replaceAll(token, "[REDACTED]").replaceAll(password, "[REDACTED]"));
  process.exitCode = 1;
});
