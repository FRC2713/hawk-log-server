# Running the Hawk Log Server

The team's shared library runs in a Proxmox LXC at home. Caddy on the suite's
Linode serves it at `https://logs.<domain>` through the suite's
`hawk-log-server-link` container. The Linode initiates a WireGuard tunnel to
a dedicated UDP listener on the home server. Nightly
backups go to Cloudflare R2.

```
Internet -> Caddy -> hawk-log-server-link -> WireGuard -> 10.88.0.2:8750 HTTP and MCP
                                                      -> 10.88.0.2:9494 Quack
```

Everything here runs once, by hand, except upgrades and the nightly backup.

## 1. The container

Create an unprivileged LXC from the Debian 13 or Ubuntu 24.04 template. The release
binary needs x86-64 and glibc 2.35 or newer. Leave **nesting** on (the default),
since systemd's sandboxing needs it.

- 2 vCPUs, 8 GB memory, swap 0 to 1 GB.
- Root disk 8 GB. A separate mount point at `/var/lib/hawk-log-server` of about 60 GB,
  enough for the library plus a backup's local copy, which is the same size again.

Inside the container:

```sh
apt update && apt install -y curl rclone python3 ca-certificates wireguard-tools iptables openssh-server
```

## 2. Install

Each push to main here builds and tests the server and publishes it as a GitHub
release named `server-<commit>`. The container downloads and installs releases
itself, so GitHub and the Linode never connect to it to deploy.

Install the first release, which also installs `hawk-log-server-update` for later
ones:

```sh
curl -fsSL -o /tmp/hawk-log-server-update https://raw.githubusercontent.com/FRC2713/hawk-log-server/main/deploy/update.sh
sudo sh /tmp/hawk-log-server-update && rm /tmp/hawk-log-server-update
```

It checks the archive against the release's `SHA256SUMS` and runs the archive's
`install.sh`. The first install creates the `hawk-log-server` user, `/var/lib/hawk-log-server`,
and `/etc/hawk-log-server/serve.env` and `backup.env` from the examples. It doesn't start
the server; finish the settings and WireGuard setup first.

`install.sh` also works by hand with an archive and its `SHA256SUMS`, for a
machine that can't reach GitHub.

## 3. Settings

Edit `/etc/hawk-log-server/serve.env`:

- `HAWK_LOG_PUBLIC_URL`: `https://logs.<domain>`.
- `HAWK_LOG_SUITE_ISSUER`: `https://apps.<domain>/`, with the trailing slash.
- `HAWK_LOG_SUITE_TEAM`: the suite's Slack workspace ID (`HAWK_AUTH_SLACK_TEAM_ID`).
- `/etc/hawk-log-server/suite-public-key.pem`: the gateway's public key. Decode the
  suite's `HAWK_AUTH_PUBLIC_KEY_BASE64` into it (`base64 -d`), mode 644. It's the
  public half only.

Use `HAWK_LOG_DATA=/var/lib/hawk-log-server/logs` for a fresh library. The server creates the directory on first use. Import original logs from the browser.

Keep `HAWK_LOG_QUACK_PORT=9494` and `HAWK_LOG_QUACK_EXTENSIONS=/opt/hawk-log-server/current/extensions` for the packaged routes. The supplied settings share two DuckDB workers, 3072 MiB of buffers and 8192 MiB of temporary disk space across all clients. The service has a 6 GiB memory limit. Four browser or MCP reads and 16 Quack connections are allowed by default.

### Match videos

Server updates preserve the video directory. Downloading recordings also requires FFmpeg and a current [yt-dlp](https://github.com/yt-dlp/yt-dlp/wiki/Installation) on the service PATH. On Debian or Ubuntu, run these commands as root for a dedicated installation.

```sh
apt update && apt install -y ffmpeg python3-venv
python3 -m venv /opt/hawk-log-server/video-tools
/opt/hawk-log-server/video-tools/bin/pip install -U 'yt-dlp[default]'
ln -s /opt/hawk-log-server/video-tools/bin/yt-dlp /usr/local/bin/yt-dlp
sudo -u hawk-log-server yt-dlp --version
sudo -u hawk-log-server ffmpeg -version
```

For full YouTube support, install [Deno on the service PATH](https://github.com/yt-dlp/yt-dlp/wiki/EJS). Keep the executables outside home directories. Repeat the pip command to update yt-dlp. Use **Import logs → Pull video** to test one match before **Pull all videos**. Allow up to 256 MiB per match under `$HAWK_LOG_DATA/videos`. Anyone with library access can request frames. Back up this directory separately from the nightly snapshot.

## 4. Connect the suite

Caddy reaches the server over WireGuard. The suite runs the Linode's end in its
`hawk-log-server-link` container, which dials the home endpoint and sends a
keepalive every 25 seconds. The link carries only `10.88.0.1` (Linode) and `10.88.0.2`
(here), and accepts only TCP ports 8750 and 9494 from the Linode. Your personal tailnet isn't
involved.

1. Point the public `logs` DNS record at the Linode. Use a separate dynamic
   DNS name that resolves to the selected home WAN for WireGuard.
2. Run:
   ```sh
   sudo hawk-log-server-link
   ```
   It makes both ends' keys, writes `/etc/wireguard/hawk-log-server.conf`, starts
   `wg-quick@hawk-log-server` and prints two values.
3. Add them in the suite's GitHub repository under Settings > Secrets and
   variables > Actions: the secret `HAWK_LOG_WG_PRIVATE_KEY` and the variable
   `HAWK_LOG_WG_PEER`. The secret is printed once and not kept here.
4. Set the suite variable `HAWK_LOG_WG_ENDPOINT` to the home WAN hostname
   and port, for example `home.example.org:51820`. On the home router forward
   UDP 51820 on that WAN to UDP 51820 on this server, allowing only the
   Linode's public IPv4 address. Keep TCP 8750 and 9494 private.
5. Run the suite's Deploy. It adds the link and the `logs.<domain>` site.

## 5. Start the server

```sh
sudo systemctl enable --now hawk-log-server
curl -fsS http://127.0.0.1:8750/health
```

The unit starts after WireGuard. It adds HTTP on `10.88.0.2:8750` and explicitly
enables Quack on `10.88.0.2:9494` with `--quack-on-wireguard`. Both ports also
listen on loopback with the same authentication. Caddy terminates public TLS,
strips cookies and identity headers on Quack requests and sends only
`POST /quack` to port 9494. The two private connections use HTTP inside the
encrypted tunnel. Keep these ports off the public network. DuckDB clients use
`quack:logs.<domain>:443` with a personal token.

Run `sudo hawk-log-server-link` again to check the handshake. Open
`https://logs.<domain>/` and sign in with Slack. Try **Import logs**, then
check **Library** and **SQL**. **Tokens** creates a personal token for an
event laptop. Set `HAWK_LOG_CLOUD_URL=https://logs.<domain>` and `HAWK_LOG_CLOUD_TOKEN`
on the laptop, then start the server to send recordings. See the
[server guide](../README.md) for the upload flow.

Caddy requires a Suite session for the console, its assets, `/tokens` and
`/oauth/authorize`. The same-origin browser API checks both the signed session
and Origin. When a caller supplies Authorization, the gateway removes cookies
on API requests. Transfers into the server (`/manifest` and `/receive`),
`/align` and `/mcp` require tokens. Health and OAuth discovery remain available
without a session. The gateway forwards the full `/api/*` path and sends
signed-in pages and assets to the log server. The app returns 404 for unknown
paths. Add new browser operations under `/api/` in the app.

For the move to `/api/`, deploy the Suite gateway first, then install the log
server release and refresh any open tabs. Update scripts using the browser
API to include the new prefix. The transfer, MCP and Quack paths stay the same.

To replace the keys, run `sudo hawk-log-server-link --new-keys`, update both values
in the suite and run its Deploy.

To read the bug reports and suggestions that agents have sent, run this on the
server. It prints JSON and works while the service is running:

```sh
sudo -u hawk-log-server /opt/hawk-log-server/current/hawk-log-server \
  --data /var/lib/hawk-log-server/logs feedback
```

## 6. Backups

1. Create an R2 bucket, `hawk-log-server-backups`, and an R2 API token limited to it
   with Object Read & Write.
2. In the bucket's settings, add an object lifecycle rule: prefix `snapshots/`,
   delete objects 30 days after upload. Leave `originals/` without a rule.
3. Fill in `/etc/hawk-log-server/backup.env`: the account ID in the endpoint and the
   token's access key and secret.
4. Run one now and turn on the timer:
   ```sh
   systemctl start hawk-log-server-backup && journalctl -u hawk-log-server-backup -n 30
   systemctl enable --now hawk-log-server-backup.timer
   ```

The backup unit stops the writer while `--backup-to` verifies and copies
the originals and writes a manifest of their metadata and agent feedback. It restarts the service before
uploading to R2, including after a failed snapshot if the server was running.
Expect a brief outage during the local copy. Snapshot and upload run as
`hawk-log-server`. Each snapshot shares immutable originals with earlier snapshots.
R2 expires manifests after 30 days, so check `systemctl --failed` regularly.

The backup excludes decoded tables, personal credentials, OAuth grants and
transfer receipts. A restore decodes the originals again. Reissue personal
tokens and reconnect clients after switching directories. Protect the bucket
as private team data.

### Restoring

Load the settings, download the newest snapshot that has a `COMPLETE` file plus
the originals, and restore into a new folder. The restore checks every file's
SHA-256, and ignores originals the snapshot doesn't
list.

```sh
set -a; . /etc/hawk-log-server/serve.env; . /etc/hawk-log-server/backup.env; set +a
rclone lsf r2:hawk-log-server-backups/snapshots                   # pick the newest <stamp>
rclone lsf r2:hawk-log-server-backups/snapshots/<stamp>/COMPLETE  # must exist
mkdir -p /var/lib/hawk-log-server/restore/backup/originals
rclone copy r2:hawk-log-server-backups/snapshots/<stamp> /var/lib/hawk-log-server/restore/backup --exclude COMPLETE
rclone copy r2:hawk-log-server-backups/originals /var/lib/hawk-log-server/restore/backup/originals
chown -R hawk-log-server:hawk-log-server /var/lib/hawk-log-server/restore
sudo -u hawk-log-server /opt/hawk-log-server/current/hawk-log-server \
  --data /var/lib/hawk-log-server/logs-restored --restore-from /var/lib/hawk-log-server/restore/backup
```

To switch, stop the server, point `HAWK_LOG_DATA` in `serve.env` at
`/var/lib/hawk-log-server/logs-restored` and start the server. Keep the original
directory until you verify the rebuilt library.

Try this once after the first backup, into a scratch folder, to know it works.

## Upgrades

Wait for the Publish run on main to finish. The installer preserves existing settings.
Before switching to direct routing, configure Suite sign-in and the Quack settings
above. Stop any previous proxy bound to the tunnel address and remove its log site.
Remove any private-only systemd override that replaces the packaged start command.
Keep the Tailscale proxy pointed at `127.0.0.1:8750` for private access.

To switch an existing outbound tunnel to listening, stop
`wg-quick@hawk-log-server`. In `/etc/wireguard/hawk-log-server.conf` add
`ListenPort = 51820` under `[Interface]` and remove `Endpoint` and
`PersistentKeepalive` under `[Peer]`. Preserve both keys and firewall rules.
Restart the unit and complete steps 4 and 5 of the connection instructions.

If your existing tunnel permits only 8750, stop `wg-quick@hawk-log-server`
before editing `/etc/wireguard/hawk-log-server.conf`. Duplicate both the
`PostUp` and `PostDown` lines for TCP 8750, changing the copies to TCP 9494.
Keep both ACCEPT rules ahead of DROP. Preserve both keys, then enable and start
the tunnel. The helper prints status for an existing file and leaves it intact.

In the container, run one of the following commands.

```sh
sudo hawk-log-server-update                 # the newest build of main
sudo hawk-log-server-update <commit>        # a specific build, such as one to go back to
```

It installs the release, restarts the server and waits until `/health` reports
the new commit. GitHub keeps the newest 20 builds.

Installed releases stay in `/opt/hawk-log-server/releases`, named
`<version>-<commit>`, and installing one again switches straight back to it. To
switch without downloading:

```sh
sudo ln -sfn releases/<version>-<commit> /opt/hawk-log-server/current && sudo systemctl restart hawk-log-server
```

Downgrading across a library schema change isn't possible; restore a backup
instead.

## When something's wrong

- `journalctl -u hawk-log-server -n 100` shows why the server stopped.
- `status=226/NAMESPACE`: systemd's sandboxing needs nesting on the container.
- `logs.<domain>` answers 503: run `sudo hawk-log-server-link`. Without a recent
  handshake, check the home DNS name in `HAWK_LOG_WG_ENDPOINT`, the UDP
  51820 forward and its source restriction, and both keys. On the Linode, `docker logs hawk-suite-hawk-log-server-link-1` shows whether its end
  started. With a handshake, check `systemctl status wg-quick@hawk-log-server hawk-log-server`.
- `hawk-log-server-link` says the link didn't start with "Operation not supported":
  the Proxmox host hasn't loaded WireGuard. Run `modprobe wireguard` on the host,
  add `wireguard` to its `/etc/modules`, and run `hawk-log-server-link` again.
- `/tokens` says you aren't signed in: check the issuer (with its trailing slash),
  the team ID and the public key match the suite gateway.
