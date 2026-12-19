# Easypanel template

`easypanel-io/templates` holds one folder per one-click app, so this folder is
ready to be copied into their repository as `templates/sendwerk/`.

## What the template does

- one app service from `ghcr.io/sebastianhochreiter/sendwerk`, pinned to a tag
- a named volume on `/data` for chunks and the database, so an update or a
  restart does not lose transfers
- `SENDWERK_AUTH_REQUIRED=1` with a generated access code, because the pod is on
  the public internet from the first second
- `SENDWERK_BASE_URL=https://$(PRIMARY_DOMAIN)`, otherwise the links in the mails
  point at `localhost`
- a ceiling for file requests, 5 GB unless the user changes it

## How to submit

```bash
git clone --depth 1 https://github.com/easypanel-io/templates.git
cp -r deploy/easypanel easypanel-templates/templates/sendwerk
cd easypanel-templates
npm ci
npm run build          # their README asks for this before a PR
npx prettier --write templates/sendwerk
```

Then open `npm run dev` for the playground, check the generated JSON, and send
the pull request with one folder added and nothing else touched.

The template names its volume `sendwerk-data`, so two installs in one project do
not share a volume.

## After the release

[Release sync](../APPSTORES.md#release-automation) updates the pinned
`appServiceImage` and `changeLog` here. Upstream publication requires the
template repository's approval.
