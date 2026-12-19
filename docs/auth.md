# Authentication for agents

Sendwerk has two surfaces, and they differ.

## Reading the project

Nothing on `sendwerk.eu` needs a credential. The landing page, `llms.txt`, the
security page and this file are plain public files. An agent can read and quote
them; `robots.txt` states the preference (search and answering yes, training no).

## Using a running instance

A self hosted Sendwerk decides for itself. Two things exist in the software:

- `SENDWERK_ACCESS_CODE`: one shared code at the door, for small instances.
- Accounts with an email and a password (Argon2id), or single sign on through
  OIDC (authorisation code flow with PKCE), configured by the operator with
  `SENDWERK_OIDC_ISSUER` and friends.

There is no central registration, and no service of ours hands out credentials:
every instance is its own island. If you meet an instance that asks for a code,
that code comes from its operator, not from here.

## Writing to a transfer

The HTTP API is described at `https://files.sebastianhochreiter.at/sendwerk/openapi.json`.
Uploads are chunked and need a transfer id, a file id and a session cookie; the
OpenAPI file names every step. Machine readable pointers live in
`/.well-known/api-catalog`.

## Browser responses

Since 0.9.1 the application sends a fresh content security policy nonce with
each HTML page. Forward the CSP header and the response body together. Do not
cache login pages, transfer links or downloads. See the [proxy upgrade notes](https://github.com/sebastianhochreiter/sendwerk/blob/main/DEPLOY.md#upgrading-to-091).

## Reporting a vulnerability

Not here. Use `https://github.com/sebastianhochreiter/sendwerk/security/advisories/new`
or the contact in `/.well-known/security.txt`.
