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

## Release automation

The GitHub Actions workflow [Sync stable release](../.github/workflows/release-sync.yml)
maintains these templates and the separate [Sendwerk Runtipi store](https://github.com/sebastianhochreiter/sendwerk-appstore).
External catalogues have their own submission and approval process. Their
maintainers control publication. Railway builds from source and Elestio uses
the root Compose file. The installer and update service resolve GitHub's
latest release and select the asset for the host.

### One-time setup

Set the Sendwerk Actions secret `RELEASE_SYNC_TOKEN` to a fine-grained token
limited to `sendwerk` and `sendwerk-appstore`. Grant Contents and Pull requests
read/write and Checks read if available. The account must be able to merge
in both repositories. Use a short expiry and rotate before expiry. Do not
grant administration or workflow write access. Keep branch protection on.
The normal Actions token cannot write to the other repository and PRs it
opens require manual approval before CI runs. A missing secret fails the
publish step with a setup message.

### Preparing a version

1. Add a heading like `## 1.2.3 (2027-01-02)` to CHANGELOG.md followed by a
   blank line, one short plain-text summary (up to 220 characters), another
   blank line and the detailed notes. This summary feeds the public pages.
   Document changes to configuration or upgrade procedures alongside the code.
2. Run `python3 scripts/release_sync.py prepare 1.2.3` from the root with
   Python 3.11 or newer. Commit the workspace, lockfile, API and changelog
   changes through the normal PR process. CI rejects mismatched stable tags.
3. Tag the merged commit with the corresponding stable version (`v1.2.3`).
   The tag workflow packages both native Linux builds, tests their runtime
   images, publishes the multi-platform version and attaches the checksums,
   Sigstore bundles and SBOM. Only the current stable release advances latest.
   Reserve v-prefixed tags for stable versions.

The sync runs on publication, after the tag workflow completes and daily.
The completion hook covers releases GitHub Actions creates itself. To retry
after fixing a failed run, run **Sync stable release** on main. The job
checks both signatures and checksums, the SBOM and the remote platform list.
It pins Umbrel by digest and updates the Runtipi revision, CasaOS, Easypanel
changelog, Compose, deployment docs, README, banner, structured metadata,
landing and security pages and machine-readable summaries. Historical
measurements keep their original version. New features still need an
accurate description in the changelog.

Each changed repository gets a PR. Automation waits for CI and only merges
the generated commit while the base and latest release are unchanged.
Failures remain visible in Actions. A repeat with identical input makes no
commit. GitHub Pages deploys the merged documentation as usual.
