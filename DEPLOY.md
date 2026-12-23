# Deploying Sendwerk

One host, one binary, one directory. This is the path that takes ten minutes,
written for Debian or Ubuntu. Everything here has been run on a real host, not
copied from a template.

## Mail integration

See [mail setup and diagnostics](docs/mail.md) for SMTP, Resend and Brevo.
The administration page at `/admin/mail` checks the active configuration and
sends clearly marked test messages to the current administrator only.

## Organization and webhook database upgrade

See [organizations, retention and webhook operations](docs/organizations.md) for
configuration, roles, delivery guarantees and admin API usage.

Back up the redb file and file storage together before installing this version.
New organization and webhook tables are created automatically; existing personal
transfers retain their behavior. Do not downgrade to a binary without
organization support after creating organization transfers: it cannot enforce
these membership restrictions. Restore the matching backup if a rollback is
necessary. Keep the configured webhook URL and secret stable during upgrades;
the outbox survives restarts and uses the active configuration.

## Upgrading to 0.9.1

Back up the redb file and chunks together before upgrading. Keep the existing
volume and environment. The database format is unchanged. At startup Sendwerk
reads the transfer table once to rebuild its owner and code-recipient indexes.
Allow extra startup time and memory on installations with many transfers.

Use the updated [nginx example](deploy/nginx-sendwerk.conf). Pass through the
application's Content-Security-Policy and Cache-Control headers. Avoid a second
static CSP on the same routes. Each page authorizes its own scripts and styles
with a new nonce, so a proxy must never cache the HTML separately from its
headers. After restarting, load the upload page twice, check for different
nonces and test an upload and a download through the public URL.

Standard builds support log levels and target directives such as
`RUST_LOG=info,sendwerk_api=debug`. If you filter on span names or fields,
add `--features advanced-logging` to the Cargo build command.

## 0a. The one liner

On a fresh Debian or Ubuntu with systemd:

```bash
curl -fsSL https://raw.githubusercontent.com/sebastianhochreiter/sendwerk/main/install.sh | sudo bash
```

It runs the checks in this document itself: distribution, architecture, systemd,
free space, memory, then downloads the binary for the release, verifies the
checksum against the `.sha256` asset, creates the user and the directory, writes
`/etc/sendwerk/sendwerk.env` with mode 600, installs the unit, starts the
service, waits until `/status` answers, sets up nginx and a certificate when you
give it a hostname, and prints the address and the access code.

```
--domain <name>   public hostname, certificate included
--email <addr>    certificate and first admin account
--port <n>        port when there is no hostname (default 8080)
--version <v>     release to install
--no-tls          nginx without a certificate
--yes             no questions
--check           print the plan, change nothing
--uninstall       remove program and unit, keep the data
--purge           with --uninstall: delete the data too
```

Running it again is the upgrade path: it keeps `sendwerk.env`, the database and
the chunks, and replaces the binary.

A minimal image without `curl`: `apt-get install -y curl` first, or swap in
`wget -qO- <url> | sudo bash`. Everything else the script installs itself.

Measured on a bare Ubuntu 24.04 with systemd: three seconds from the one liner to
a running instance that answers on `/status`. With a hostname and a certificate
it takes as long as certbot needs, about half a minute.

## 0b. The short way, in a container

If you would rather not touch systemd, the image does the same thing with one
volume. It runs as user 10001, listens on 8080 and carries nothing but the
binary.

```bash
docker run -d --name sendwerk \
  -p 8080:8080 \
  -v sendwerk-data:/data \
  -e SENDWERK_BASE_URL=https://files.example.org \
  -e SENDWERK_AUTH_REQUIRED=1 \
  -e SENDWERK_ACCESS_CODE="$(openssl rand -hex 16)" \
  -e SENDWERK_ADMIN_EMAILS=you@example.org \
  ghcr.io/sebastianhochreiter/sendwerk:latest
```

`docker-compose.yml` in the repository spells out the same settings, including the SMTP
block. Build it yourself with `docker build -t sendwerk .` if you prefer your own
copy.

The volume is not optional: it holds `transfers.db`, the redb file with accounts,
transfers and sessions. Without it every restart starts an empty instance. With
`SENDWERK_S3_*` set, the chunks go to the bucket and the volume carries only that
one file.

On a stop, `docker stop` sends SIGTERM and the process finishes the downloads that
are still running, up to `SENDWERK_SHUTDOWN_GRACE` seconds (20 by default). Give
the container a `stop_grace_period` above that value, as `docker-compose.yml` does, or
docker kills it mid transfer.

Behind a reverse proxy, keep the paths as they are and do not strip the prefix;
`SENDWERK_BASE_URL` must match the address users see, or the links in the mail
and the newsletter pages point at the wrong place.

## 0c. PikaPods, Elestio and similar

Platforms that start a container for you need four values and nothing else. Every
one of them asks for these in its own words:

| what they ask | value |
| --- | --- |
| image | `ghcr.io/sebastianhochreiter/sendwerk:v0.11.0` |
| port | `8080` (HTTP inside the container) |
| volume, mount path | `/data`, any size from 5 GB, or 1 GB with chunks in a bucket |
| health check path | `/status` |

Sign in is on by default in the image. The first start generates an access code,
writes it to `/data/access-code.txt` and prints it to the log once; that code is
the way in until you have created the first account. Then set
`SENDWERK_ADMIN_EMAILS` to that address, restart, and the account sees `/admin`.

**Elestio** reads `deploy/elestio.yml` from a repository and builds from
`docker-compose.yml` next to it, both of which are here. Copy `elestio.yml` into a
repository of your own, point Elestio at it, and it fills in the domain and the
mail settings. Elestio attaches real volumes on Lightsail, DigitalOcean, Scaleway,
Vultr, Linode, Hetzner and OVH, which is what `/data` needs.

**PikaPods** runs the catalog and, for anything else, the image you name. Their
requirements for a catalog entry are public: an open source licence that allows
commercial hosting (AGPL is named explicitly), an official unmodified image, one
container with one HTTP port, sign in on by default, active development, and no
potential for abuse. What is missing for a catalogue entry is demand and time, not
a file in this repository; the way in is their form for app authors.

Two things do not work there and are worth saying before someone tries: a platform
that keeps the filesystem in memory or throws it away on deploy (DigitalOcean App
Platform) loses the database on every restart, and serverless has no long running
process to sweep expired transfers.

## 1. Build

The binary is statically linked against musl, so the target host needs no C
library and no Rust:

```bash
rustup target add x86_64-unknown-linux-musl
cargo build --release --locked --target x86_64-unknown-linux-musl
ls -l target/x86_64-unknown-linux-musl/release/sendwerk   # about 7.65 MiB
```

On a Raspberry Pi 4 or 5 with 64-bit Raspberry Pi OS use
`aarch64-unknown-linux-musl` instead of the x86_64 target, and
`aarch64-linux-musl-gcc` (or the `zig cc` wrapper) for `ring`. The release page
also carries `sendwerk-aarch64-unknown-linux-musl` with its checksum and Sigstore
bundle.

On a host without a C toolchain, `zig cc` as the linker works the same way. A
plain `cargo build` also works but produces a dynamic binary.

## 2. User and directory

```bash
useradd --system --home /var/lib/sendwerk --shell /usr/sbin/nologin sendwerk
install -d -o sendwerk -g sendwerk -m 750 /var/lib/sendwerk
install -d -o sendwerk -g sendwerk -m 750 /var/lib/sendwerk/chunks
install -d -m 755 /opt/sendwerk
install -m 755 sendwerk /opt/sendwerk/sendwerk
```

## 3. Configuration

```bash
install -d -m 700 /etc/sendwerk
install -m 600 .env.example /etc/sendwerk/sendwerk.env
$EDITOR /etc/sendwerk/sendwerk.env
```

Set at least `SENDWERK_AUTH_REQUIRED=1`, a long `SENDWERK_ACCESS_CODE`, the SMTP
credentials and `SENDWERK_BASE_URL` with the path prefix you will serve under.
Without the first two, anyone who reaches the port can fill the disk. Put your
own address into `SENDWERK_ADMIN_EMAILS`: the account with that address is the
administrator, and there is no other way to become one.

Every secret belongs in this file. Do not put an access code or a password into
the unit file: `systemctl cat` prints it, and so does any backup of `/etc`.

## 4. Service

```bash
install -m 644 deploy/sendwerk.service /etc/systemd/system/sendwerk.service
systemctl daemon-reload
systemctl enable --now sendwerk
systemctl status sendwerk
curl -s http://127.0.0.1:8080/status
```

The unit hardens the process (`ProtectSystem=strict`, `ProtectHome`,
`PrivateDevices`, `RestrictAddressFamilies`, `SystemCallFilter=@system-service`,
`MemoryDenyWriteExecute`) and allows writing to `/var/lib/sendwerk` only. If the
service refuses to start after an edit, `journalctl -u sendwerk -n 50` names the
call or the path that was denied.

## 4b. The first account

There is no wizard. The first account is made on purpose:

1. `systemctl start sendwerk`, then open the page.
2. Enter the access code if one is set.
3. Register with the address from `SENDWERK_ADMIN_EMAILS`. That account sees
   `/admin` and sets the quota of every other account there.
4. Hand out the access code, not accounts. Registration asks for the same code,
   so the code is the gate for accounts as well as for uploads.

An account without a quota has no limit. Set one in `/admin` before you invite
people, or the first large upload fills the volume.

## 5. Reverse proxy

Copy the location block from `deploy/nginx-sendwerk.conf` into the `server {}`
that holds your certificate, adjust the prefix and the port, then:

```bash
nginx -t && systemctl restart nginx
```

`restart`, not `reload`: a reload keeps the old workers serving the old
configuration, and you end up debugging the wrong thing.

The prefix has to be passed on. Sendwerk builds every link from
`X-Forwarded-Prefix`, and without it the page's own form targets and redirects
point at the host root.

## 6. Prove it works

Do not trust a green `systemctl status`. These are the checks that found real
problems on the first deployment:

```bash
B=https://files.example.org/sendwerk

# the write path is closed without credentials
curl -s -o /dev/null -w '%{http_code}\n' -X POST -H 'content-type: application/json' -d '{}' $B/rest/transfer   # 401
curl -s -o /dev/null -w '%{http_code}\n' $B/my                                                                  # 303 to login

# headers really arrive at the client
curl -s -D- -o /dev/null $B/ | grep -iE 'strict-transport|x-frame|content-security|x-content-type'

# the throttle answers instead of the password check
for i in $(seq 1 12); do
  curl -s -o /dev/null -w '%{http_code} ' -X POST -d "email=nobody@example.org&password=x$i" $B/auth/login
done; echo    # ten 200, then 429

# a real transfer, end to end
ID=$(curl -s -X POST $B/rest/transfer -H 'content-type: application/json' -d '{}' | sed -n 's/.*"id":"\([^"]*\)".*/\1/p')
```

Then upload a file through the browser page and download the ZIP of the
transfer: a broken archive looks fine in `curl` and fails in the unzip step, so
open it once.

## 7. Backup

Two things hold state: the redb file and the chunk directory.

```bash
tar czf /var/backups/sendwerk-$(date +%F).tar.gz /var/lib/sendwerk
```

A backup is only a backup once it has been restored somewhere. Restoring means:
stop the service, put the directory back, start it, download a transfer that
existed before the backup.

## 7b. Why this stays on redb 2.6

The database file has a format version, and redb 5 only opens version 3. A
database written by Sendwerk v0.5.x is version 2, so an upgrade to redb 5 would
leave every existing installation unable to read its own transfers:

```
store: Manual upgrade required. Expected file format version 3, but file is version 2
```

The code change is one import, the data change is a migration nobody asked for.
redb 2.6 has no known vulnerability and no feature we are missing, so the honest
choice is to stay where the files already are. If a reason to move appears, the
route is an export to JSONL with the old binary, then a fresh database and an
import, with a checked backup before it.

## 8. Going live checklist

- [ ] `SENDWERK_AUTH_REQUIRED=1` or a long `SENDWERK_ACCESS_CODE`
- [ ] `SENDWERK_ADMIN_EMAILS` set, first account registered, quotas given
- [ ] every secret in `/etc/sendwerk/sendwerk.env`, mode 600, none in the unit
- [ ] TLS with a valid certificate, `Secure` cookies arrive (check the cookie)
- [ ] HSTS, `X-Frame-Options`, CSP present in the response
- [ ] SPF and DKIM for the sending domain, one test mail per provider you care
      about (Gmail, Outlook, a university mailbox), delivered to the inbox
- [ ] throttle measured with twelve attempts, ten 200 then 429
- [ ] a 1 GB transfer uploaded and downloaded, ZIP opened once
- [ ] restore from the backup tried once
- [ ] disk space and the sweep interval known, `/status` reachable


## Automatic updates

`deploy/sendwerk-update.sh` pulls the newest GitHub release, verifies the
published `.sha256`, drains and stops the running service, saves the previous
binary, installs the new one and starts it behind a persistent maintenance
marker. The new process rejects every request except `/status` and pauses the
webhook worker and housekeeping until the health check succeeds. Stopping the
old process before the backup and swap ensures that no request is acknowledged
between those steps. When `/status` does not answer `"status":"ok"` within ten
seconds, the service remains gated instead of performing a binary-only
rollback: a previous
binary cannot safely interpret data written by a newer organization-aware
release. The drop-in and `/var/lib/sendwerk-update/sendwerk.maintenance` marker
survive a reboot, and a repeated updater run rechecks a gated installation even
when the binary checksum is already current. On failure, repair the new version or
restore a matching binary and data backup before removing the marker.
The release job publishes assets on every tag, so no configuration change is
needed on the host.

Install it once (the defaults target `/opt/sendwerk/sendwerk`, unit `sendwerk`
and `http://127.0.0.1:8093/status`; override with `Environment=` lines for a
second instance):

```bash
sudo install -m 755 deploy/sendwerk-update.sh /usr/local/sbin/sendwerk-update.sh
sudo install -m 644 deploy/sendwerk-update.service /etc/systemd/system/
sudo install -m 644 deploy/sendwerk-update.timer /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now sendwerk-update.timer
sudo systemctl start sendwerk-update.service   # one run now
journalctl -u sendwerk-update.service -n 20
```

The timer runs daily at 05:30 with up to fifteen minutes of jitter, and five
minutes after boot. The previous binary stays as `sendwerk.prev` beside the
running one for a manual rollback with the matching data backup.

### Minimal Linux binary

Release assets `sendwerk-minimal-x86_64-unknown-linux-musl` and
`sendwerk-minimal-aarch64-unknown-linux-musl` omit optional SAML support; the
standard binaries and container retain it. Both variants are statically linked,
smoke-tested, checksummed and signed. Use the same Sigstore verification procedure
as for the standard binary. The standard installer selects the standard binary.
For offline receipt verification, obtain the trusted `receipt_public_key` from
`/status` through an independently trusted operator channel, then use
`sendwerk-cli verify-receipt receipt.json --public-key HEX`.
Receipts record the completion-time scan only and omit email addresses; recipient
identities remain in owner-only audit data. A download-start event is not proof
that the recipient received every byte.
