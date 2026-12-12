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

- the image `ghcr.io/sebastianhochreiter/sendwerk:v0.3.1`, pinned, never `latest`
- one volume on `/data` for chunks and the database
- `SENDWERK_AUTH_REQUIRED=1`, because every one of these platforms puts the app on
  the internet from the first second
- the container runs as uid and gid 10001, which is why the Runtipi template sets
  `uid`/`gid` to that and why the Umbrel service repeats it
- `SENDWERK_BASE_URL` is only set where the public address is known (Runtipi,
  Easypanel); without it the links in the mails fall back to relative paths

## Status

- Easypanel: pull request open, `#1772`
- Runtipi, Umbrel, CasaOS: prepared and validated as YAML and JSON, not yet run
  inside those systems
- Railway: `railway.json` at the repository root sets the healthcheck and restart policy; the template itself is created in their dashboard, which needs the account

## Version bump

The image tag appears in `easypanel/meta.yaml`, `runtipi/.../config.json` and
`runtipi/.../docker-compose.yml`, `umbrel/.../docker-compose.yml` (tag plus
digest) and `casaos/.../docker-compose.yml`. Also bump `tipi_version` in the
Runtipi config, or Runtipi will not offer the update.
