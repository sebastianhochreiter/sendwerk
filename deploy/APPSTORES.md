# App stores and catalogues

Each folder mirrors the layout of the repository it belongs to, so submitting is a
copy of one directory and nothing else.

| folder | repository | path in their repository |
| --- | --- | --- |
| `easypanel/` | `easypanel-io/templates` | `templates/sendwerk/` |
| `runtipi/` | `runtipi/runtipi-appstore` | `apps/sendwerk/` |
| `umbrel/` | `getumbrel/umbrel-apps` | `sendwerk/` |
| `casaos/` | `IceWhaleTech/CasaOS-AppStore` | `Apps/Sendwerk/` |
| `../railway.json` | none, Railway reads it from the repository root | `railway.json` |
| `elestio.yml` | none, Elestio's catalogue is curated by their team | |

## What every definition assumes

- the image `ghcr.io/sebastianhochreiter/sendwerk:v0.9.1`, pinned, never `latest`
- one volume on `/data` for chunks and the database
- `SENDWERK_AUTH_REQUIRED=1`, because every one of these platforms puts the app on
  the internet from the first second
- the container runs as uid and gid 10001, which is why the Runtipi template sets
  `uid`/`gid` to that and why the Umbrel service repeats it
- `SENDWERK_BASE_URL` is only set where the public address is known (Runtipi,
  Easypanel); without it the links in the mails fall back to relative paths

## Status

- Easypanel: `#1772` open, preview build green, no review yet
- Runtipi: `#13175` open. Their automated review asked for two things, both fixed:
  a `random` field may not be `required`, and `files` is not a category their
  schema knows (`data` and `utilities` are). Their CI waits for a maintainer to
  approve the first run from a new contributor.
- Umbrel: `#6563` closed on purpose. The lint asked for four things, all fixed:
  port 8080 belongs to `lnd`, `submitter` and `submission` are expected,
  `releaseNotes` must be empty for a new app, and the bind mount needs its
  directory committed. What was left is a real gap: their lint requires a
  multi-platform manifest for linux/amd64 and linux/arm64, and the image is amd64
  only. The branch is kept in the fork, so the work is not lost.
- CasaOS: `#1224` open and green. `x-casaos.id` was missing; added
  `org.icewhale.sendwerk` and checked against their own validator script.
- Railway: `railway.json` at the repository root sets the healthcheck and restart
  policy; the template itself is created in their dashboard, which needs the account

## What arm64 would take

Their lint wants one manifest that carries both architectures. That means an
`aarch64-unknown-linux-musl` build (cross-compiled, `ring` needs a C compiler for
the target), two images built separately, combined with `docker manifest create`,
and a Dockerfile that accepts a prebuilt binary instead of compiling inside the
image. It would also be the honest answer for Raspberry Pi users, which is the
Umbrel audience.

## Version bump

Umbrel stays on its last verified image until the new GHCR manifest is
available. Update its tag, digest and app version together after publication.
Never reuse the previous digest with a new tag.

The image tag appears in `easypanel/meta.yaml`, `runtipi/.../config.json` and
`runtipi/.../docker-compose.yml`, `umbrel/.../docker-compose.yml` (tag plus
digest) and `casaos/.../docker-compose.yml`. Also bump `tipi_version` in the
Runtipi config, or Runtipi will not offer the update.
