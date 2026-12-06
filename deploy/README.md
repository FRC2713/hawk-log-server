# Running the Hawk Scope server

The team's shared library runs in a Proxmox LXC at home. Caddy on the suite's
Linode serves it at `https://scope.<domain>` and reaches the container over a
dedicated tailnet. Nightly backups go to Cloudflare R2.

```
Internet ─▶ Linode: Caddy (Docker) ─▶ tailnet "hawk-scope" ─▶ LXC: hawk-scope serve :8750
Your desktop ─▶ your own tailnet (unchanged) ─▶ Proxmox host ─▶ pct enter <id>
```

Everything here runs once, by hand, except upgrades and the nightly backup.

## 1. The container

Create an unprivileged LXC from the Debian 13 or Ubuntu 24.04 template. The release
binary needs x86-64 and glibc 2.35 or newer. Leave **nesting** on (the default),
since systemd's sandboxing needs it.

- 2 vCPUs, 8 GB memory, swap 0 to 1 GB.
- Root disk 8 GB. A separate mount point at `/var/lib/hawk-scope` of about 60 GB,
  enough for the library plus a backup's local copy, which is the same size again.

Give the container the TUN device Tailscale needs. On the Proxmox host, add to
`/etc/pve/lxc/<id>.conf`, then restart the container:

```
lxc.cgroup2.devices.allow: c 10:200 rwm
lxc.mount.entry: /dev/net/tun dev/net/tun none bind,create=file
```

Inside the container:

```sh
apt update && apt install -y curl rclone python3 ca-certificates
curl -fsSL https://tailscale.com/install.sh | sh
```

## 2. The tailnet

Use a tailnet of its own, not your personal one, so the Linode can reach only this
server and nothing else of yours.

1. Create it with a team identity, such as a GitHub organization login.
2. In **Access controls**, replace the policy with:
   ```json
   {
     "tagOwners": {
       "tag:suite-proxy": ["autogroup:admin"],
       "tag:hawk-scope":  ["autogroup:admin"]
     },
     "grants": [
       { "src": ["tag:suite-proxy"], "dst": ["tag:hawk-scope"], "ip": ["tcp:8750"] }
     ]
   }
   ```
   The Linode may open port 8750 on the container; the container may open nothing.
   Tagged machines don't expire, so the link doesn't drop after 180 days.
3. Create two single-use, pre-approved auth keys: one tagged `tag:hawk-scope`, one
   tagged `tag:suite-proxy`.
4. In the container: `tailscale up --auth-key=<hawk-scope key>`. Note the address
   from `tailscale ip -4`.
5. On the Linode host (not in a container):
   `tailscale up --auth-key=<suite-proxy key> --accept-dns=false`. The DNS flag
   leaves the Linode's and Docker's DNS alone.

Check from the Linode: `tailscale ping <container address>` answers.

## 3. Install

Download the release archive and `SHA256SUMS` from the GitHub release, copy both
into the container, then:

```sh
tar -xzf hawk-scope-server-<version>-linux-amd64.tar.gz hawk-scope-server-<version>-linux-amd64/deploy/install.sh
sudo sh hawk-scope-server-<version>-linux-amd64/deploy/install.sh hawk-scope-server-<version>-linux-amd64.tar.gz
```

The first install creates the `hawk-scope` user, `/var/lib/hawk-scope`, and
`/etc/hawk-scope/serve.env` and `backup.env` from the examples.

## 4. Settings

Edit `/etc/hawk-scope/serve.env`:

- `HAWK_SCOPE_PUBLIC_URL`: `https://scope.<domain>`.
- `HAWK_SCOPE_SUITE_ISSUER`: `https://apps.<domain>/`, with the trailing slash.
- `HAWK_SCOPE_SUITE_TEAM`: the suite's Slack workspace ID (`HAWK_AUTH_SLACK_TEAM_ID`).
- `/etc/hawk-scope/suite-public-key.pem`: the gateway's public key. Decode the
  suite's `HAWK_AUTH_PUBLIC_KEY_BASE64` into it (`base64 -d`), mode 644. It's the
  public half only.

The server listens on every address at port 8750, so Caddy reaches it over the
tailnet and it doesn't depend on Tailscale starting first. Machines on your home
network can reach it too. That's harmless: the server checks the suite's signed
session cookie itself on the token page and the sign-in page, and bearer tokens
everywhere else, so a request that skips Caddy can't claim to be anyone. To close
it anyway, allow port 8750 only from the `tailscale0` interface in the
container's Proxmox firewall.

## 5. The library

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

Your computer's library is now separate from the server's. To keep working with
the shared one, join it from an empty folder: `hawk-scope --library <new folder>
sync join --remote https://scope.<domain>`.

## 6. Caddy

Caddy on the Linode needs a `scope.<domain>` site. `/tokens` and
`/oauth/authorize` go through the suite sign-in, so people without a session are
sent to sign in; everything else passes straight through with its
`Authorization` header, since the server checks bearer tokens itself:

```
scope.__DOMAIN__ {
    route {
        import clear-suite-identity
        @signIn path /tokens /oauth/authorize
        route @signIn {
            authorize with suite
            reverse_proxy <tailnet address>:8750
        }
        @api path /v1/* /mcp /oauth/token /oauth/register /.well-known/* /health
        handle @api {
            reverse_proxy <tailnet address>:8750
        }
        respond "Page not found." 404
    }
}
```

This belongs in hawk_suite's `config/authentication/Caddyfile.template`, through
its reviewed release path, with a `scope` A record pointing at the Linode.

Check: `https://scope.<domain>/health` answers, and `https://scope.<domain>/tokens`
asks you to sign in with Slack, then lists your tokens.

## 7. Backups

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

```sh
sudo sh /opt/hawk-scope/current/deploy/install.sh hawk-scope-server-<new>-linux-amd64.tar.gz
```

The script restarts the server and shows its status. Earlier versions stay in
`/opt/hawk-scope/releases`; to go back to one:

```sh
sudo ln -sfn releases/<version> /opt/hawk-scope/current && sudo systemctl restart hawk-scope
```

Downgrading across a library schema change isn't possible; restore a backup
instead.

## When something's wrong

- `journalctl -u hawk-scope -n 100` shows why the server stopped.
- `status=226/NAMESPACE`: systemd's sandboxing needs nesting on the container.
- Caddy can't reach the server: from the Linode, `tailscale ping <container
  address>` and `curl http://<container address>:8750/health`.
- `/tokens` says you aren't signed in: check the issuer (with its trailing slash),
  the team ID and the public key match the suite gateway.
