# Authentik SAML interoperability test

The CI suite runs independent Keycloak and Authentik browser flows. The Authentik job creates a disposable local IdP with random fixture credentials via `run_authentik_ci.sh`, executes the positive and negative cases and removes its containers and volumes. It never uses an operator instance or stored production secrets. Nothing in this harness is shipped in the Sendwerk binary. The instructions below describe an alternative manual fixture.

## Fixture

Use an isolated, throwaway Authentik instance (the original interoperability
run used Authentik 2026.11.1). Publish Authentik on loopback only at
http://localhost:8988. Do not reuse a staging or production installation,
provider, token, or credentials. Create:

- A SAML application with slug **sendwerk**, bound to its own SAML provider.
- ACS URL: https://127.0.0.1:8989/auth/saml/acs (POST).
- Audience / SP entity ID: https://127.0.0.1:8989/auth/saml/metadata.
- Signed document and signed assertion with a fixture signing certificate;
  unencrypted assertions; include an authentication statement and a valid
  email NameID or email attribute.
- A normal positive assertion validity interval (e.g. five minutes).
- A local test user **alice**, with email in the reserved example.test domain,
  a disposable password and permission to access the application. Use the
  standard identification/password flow without additional MFA for this fixture.
- A test-only API token allowed to read the application and read/update exactly
  this SAML provider. Record the provider's numeric ID from the admin UI or API.

Ensure ports 8989 and 8990 are free for the HTTPS test proxy and Sendwerk.
Use a trusted local Sendwerk build with default SAML features. Install Node
(with native fetch), OpenSSL and Playwright's pinned Chromium:

    cargo build --locked --release -p sendwerk-api
    npm ci --prefix tests/e2e
    tests/e2e/node_modules/.bin/playwright install chromium

Set the test-only secrets interactively (not as literal command-line arguments
or committed files) and run from the repository root, for example in Bash:

    export AUTHENTIK_DISPOSABLE=1
    export AUTHENTIK_PROVIDER_ID=42 # replace with the exact fixture ID
    read -rsp 'Fixture API token: ' AUTHENTIK_TOKEN; echo; export AUTHENTIK_TOKEN
    read -rsp 'Fixture user password: ' AUTHENTIK_TEST_PASSWORD; echo; export AUTHENTIK_TEST_PASSWORD
    node tests/e2e/saml_authentik.js target/release/sendwerk
    unset AUTHENTIK_TOKEN AUTHENTIK_TEST_PASSWORD AUTHENTIK_DISPOSABLE AUTHENTIK_PROVIDER_ID

Set AUTHENTIK_TEST_USER to override alice if required. The script creates an
ephemeral database, storage and self-signed HTTPS proxy on loopback; the browser
certificate exception is for that fixture only. It does not forward the test
secrets to the Sendwerk process or browser environment.

## Checks and recovery

The harness validates a real signed assertion, cross-site SAML POST, secure
session and protected API; then it rejects a replay, a newly signed wrong
audience, a newly signed expired assertion and a fresh tampered signature.
Each negative case must reach the ACS with the expected response content and
rejection body. A final sign-in checks that the original fixture works again.

The test temporarily changes only the explicitly selected provider's audience
and assertion validity. It prints each original setting before attempting the
override and restores it in a finally block, including after a lost response.
If the process or IdP is killed, manual recovery may still be necessary:
discard/recreate the disposable fixture, or restore the printed settings in
the Authentik admin UI before retrying. Never run two copies simultaneously
against the same fixture.

Guardrail tests can also run without an Authentik instance:

    node --check tests/e2e/saml_authentik.js
    node --test tests/e2e/saml_authentik_helpers.test.js
