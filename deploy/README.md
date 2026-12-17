# Running the Hawk Scope server

The team's shared library runs in a Proxmox LXC at home. Caddy on the suite's
Linode serves it at `https://scope.<domain>` through the suite's
`hawk-scope-link` container, the Linode's end of a WireGuard tunnel that this
container dials out to, so nothing at home is opened to the internet. Nightly
backups go to Cloudflare R2.

```
Internet ─▶ Linode: Caddy ─▶ hawk-scope-link 10.88.0.1 ◀─ WireGuard, dialed from home ─ 10.88.0.2 LXC: hawk-scope serve :8750
```

Everything here runs once, by hand, except upgrades and the nightly backup.

## 1. The container

Create an unprivileged LXC from the Debian 13 or Ubuntu 24.04 template. The release
binary needs x86-64 and glibc 2.35 or newer. Leave **nesting** on (the default),
since systemd's sandboxing needs it.

- 2 vCPUs, 8 GB memory, swap 0 to 1 GB.
- Root disk 8 GB. A separate mount point at `/var/lib/hawk-scope` of about 60 GB,
  enough for the library plus a backup's local copy, which is the same size again.

Inside the container:

```sh
apt update && apt install -y curl rclone python3 ca-certificates wireguard-tools iptables openssh-server
```

## 2. Install

Each push to main here builds and tests the server and publishes it as a GitHub
release named `server-<commit>`. The container downloads and installs releases
itself, so GitHub and the Linode never connect to it to deploy.

Install the first release, which also installs `hawk-scope-update` for later
ones:

```sh
curl -fsSL -o /tmp/hawk-scope-update https://raw.githubusercontent.com/FRC2713/hawk-scope/main/deploy/update.sh
sudo sh /tmp/hawk-scope-update && rm /tmp/hawk-scope-update
```

It checks the archive against the release's `SHA256SUMS` and runs the archive's
`install.sh`. The first install creates the `hawk-scope` user, `/var/lib/hawk-scope`,
and `/etc/hawk-scope/serve.env` and `backup.env` from the examples. It doesn't start
the server; finish the next two steps first.

`install.sh` also works by hand with an archive and its `SHA256SUMS`, for a
machine that can't reach GitHub.

## 3. Settings

Edit `/etc/hawk-scope/serve.env`:

- `HAWK_SCOPE_PUBLIC_URL`: `https://scope.<domain>`.
- `HAWK_SCOPE_SUITE_ISSUER`: `https://apps.<domain>/`, with the trailing slash.
- `HAWK_SCOPE_SUITE_TEAM`: the suite's Slack workspace ID (`HAWK_AUTH_SLACK_TEAM_ID`).
- `/etc/hawk-scope/suite-public-key.pem`: the gateway's public key. Decode the
  suite's `HAWK_AUTH_PUBLIC_KEY_BASE64` into it (`base64 -d`), mode 644. It's the
  public half only.

The server listens on every address at port 8750, so it doesn't depend on
WireGuard starting first. Machines on your home network can reach it too. That's
harmless: the server checks the suite's signed session cookie itself on the
token page and the sign-in page, and bearer tokens everywhere else, so a request
that skips Caddy can't claim to be anyone. To close it anyway, block port 8750 on
the container's network device in its Proxmox firewall.

## 4. The library

Start from your existing library: back it up on your computer, copy the backup
folder into the container, and restore it:

```sh
hawk-scope --library <your library> backup --destination hawk-scope-backup   # on your computer
sudo -u hawk-scope /opt/hawk-scope/current/hawk-scope \
  --library /var/lib/hawk-scope/library restore --backup /path/to/hawk-scope-backup
```

Then start it and check it answers:

```sh
systemctl enable --now hawk-scope
curl http://127.0.0.1:8750/health
```

The server starts with an empty library. Your computer's library stays separate
until you link it. To send its logs and edits to the empty server, use **Shared
library** in the desktop app's Library details, or `hawk-scope --library <folder>
sync join --remote https://scope.<domain>`. Everyone after that joins from an empty
folder, or links with `--delete-local`.

## 5. The link to the suite

Caddy reaches the server over WireGuard. The suite runs the Linode's end in its
`hawk-scope-link` container and deploys it like its other services; this
container dials out to it and keeps the link open, so your home router needs no
port forwarding. The link carries only `10.88.0.1` (Linode) and `10.88.0.2`
(here), and accepts only port 8750 from the Linode. Your personal tailnet isn't
involved.

1. Point a `scope` DNS record at the Linode, directly rather than through a
   proxy, since WireGuard uses UDP. `HAWK_SCOPE_PUBLIC_URL` must already name it
   (step 3).
2. Run:
   ```sh
   sudo hawk-scope-link
   ```
   It makes both ends' keys, writes `/etc/wireguard/hawk-scope.conf`, starts
   `wg-quick@hawk-scope` and prints two values.
3. Add them in the suite's GitHub repository under Settings > Secrets and
   variables > Actions: the secret `HAWK_SCOPE_WG_PRIVATE_KEY` and the variable
   `HAWK_SCOPE_WG_PEER`. The secret is printed once and not kept here.
4. If the Linode has a Cloud Firewall, allow UDP 51820 in.
5. Run the suite's Deploy. It adds the link and the `scope.<domain>` site.

Check: `sudo hawk-scope-link` again reports a recent handshake,
`https://scope.<domain>/health` answers, and `https://scope.<domain>/tokens` asks
you to sign in with Slack, then lists your tokens.

`/tokens` and `/oauth/authorize` go through the suite sign-in, so people without
a session are sent to sign in. `/health`, `/v1/*`, `/mcp`, `/oauth/token`,
`/oauth/register` and `/.well-known/*` pass straight through with their
`Authorization` header, since the server checks bearer tokens itself. Everything
else is 404.

To replace the keys, run `sudo hawk-scope-link --new-keys`, update both values
in the suite and run its Deploy.

## 6. Backups

1. Create an R2 bucket, `hawk-scope-backups`, and an R2 API token limited to it
   with Object Read & Write.
2. In the bucket's settings, add an object lifecycle rule: prefix `snapshots/`,
   delete objects 30 days after upload. Leave `originals/` without a rule.
3. Fill in `/etc/hawk-scope/backup.env`: the account ID in the endpoint and the
   token's access key and secret.
4. Run one now and turn on the timer:
   ```sh
   systemctl start hawk-scope-backup && journalctl -u hawk-scope-backup -n 30
   systemctl enable --now hawk-scope-backup.timer
   ```

Each night's snapshot holds the catalog tables; log files are uploaded once and
shared by every snapshot. R2 deletes snapshots after 30 days. That happens even
when backups have stopped, so check `systemctl --failed`, where a failed backup
shows, well within a month. Backups aren't encrypted beyond R2's own encryption
at rest.

While a backup copies, the library's write lock is held, so an upload arriving
then reports busy and the copy retries on its next sync.

### Restoring

Load the settings, download the newest snapshot that has a `COMPLETE` file plus
the originals, and restore into a new folder. The restore checks every file's
SHA-256 and every table's row count, and ignores originals the snapshot doesn't
list.

```sh
set -a; . /etc/hawk-scope/serve.env; . /etc/hawk-scope/backup.env; set +a
rclone lsf r2:hawk-scope-backups/snapshots                   # pick the newest <stamp>
rclone lsf r2:hawk-scope-backups/snapshots/<stamp>/COMPLETE  # must exist
mkdir -p /var/lib/hawk-scope/restore
rclone copy r2:hawk-scope-backups/snapshots/<stamp> /var/lib/hawk-scope/restore/backup --exclude COMPLETE
rclone copy r2:hawk-scope-backups/originals /var/lib/hawk-scope/restore/backup/originals
chown -R hawk-scope:hawk-scope /var/lib/hawk-scope/restore
sudo -u hawk-scope /opt/hawk-scope/current/hawk-scope \
  --library /var/lib/hawk-scope/library-restored restore --backup /var/lib/hawk-scope/restore/backup
```

To use it, stop the server, point `HAWK_SCOPE_LIBRARY` in `serve.env` at
`library-restored`, and start it again. Copies that synced after the snapshot
keep their edits waiting and send them on their next sync.

Try this once after the first backup, into a scratch folder, to know it works.

## Upgrades

Merge to main here and wait for the Publish run to finish. Then, in the container:

```sh
sudo hawk-scope-update                 # the newest build of main
sudo hawk-scope-update <commit>        # a specific build, such as one to go back to
```

It installs the release, restarts the server and waits until `/health` reports
the new commit. GitHub keeps the newest 20 builds.

Installed releases stay in `/opt/hawk-scope/releases`, named
`<version>-<commit>`, and installing one again switches straight back to it. To
switch without downloading:

```sh
sudo ln -sfn releases/<version>-<commit> /opt/hawk-scope/current && sudo systemctl restart hawk-scope
```

Downgrading across a library schema change isn't possible; restore a backup
instead.

## When something's wrong

- `journalctl -u hawk-scope -n 100` shows why the server stopped.
- `status=226/NAMESPACE`: systemd's sandboxing needs nesting on the container.
- `scope.<domain>` answers 503: run `sudo hawk-scope-link`. Without a recent
  handshake, the Linode's UDP 51820 is blocked, `scope.<domain>` doesn't point
  at the Linode, or the suite's two values don't match this server's; on the
  Linode, `docker logs hawk-suite-hawk-scope-link-1` shows whether its end
  started. With a handshake, check the server is running here.
- `hawk-scope-link` says the link didn't start with "Operation not supported":
  the Proxmox host hasn't loaded WireGuard. Run `modprobe wireguard` on the host,
  add `wireguard` to its `/etc/modules`, and run `hawk-scope-link` again.
- `/tokens` says you aren't signed in: check the issuer (with its trailing slash),
  the team ID and the public key match the suite gateway.
