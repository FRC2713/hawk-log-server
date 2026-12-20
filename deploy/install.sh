#!/bin/sh
# Install or upgrade Hawk Log Server on this machine from a release archive.
# hawk-log-server-update (update.sh) downloads a release and runs this; by hand:
#
#   sudo ./install.sh hawk-log-server-<version>-<commit>-linux-amd64.tar.gz [SHA256SUMS]
#
# Checks the archive against SHA256SUMS (default: beside the archive), unpacks it to
# /opt/hawk-log-server/releases/<version>-<commit>, points /opt/hawk-log-server/current at it and
# restarts the server if it's enabled. Installing a release that's already here
# switches back to it. On the first run it also creates the hawk-log-server user, its
# folders and example settings.
#
# Earlier versions stay in /opt/hawk-log-server/releases. To go back to one:
#   sudo ln -sfn releases/<version>-<commit> /opt/hawk-log-server/current && sudo systemctl restart hawk-log-server
set -eu

prefix=/opt/hawk-log-server
state=/var/lib/hawk-log-server
config=/etc/hawk-log-server

die() { echo "$*" >&2; exit 1; }
[ "$(id -u)" = 0 ] || die "Run this as root, for example with sudo."

archive=${1:?Give the release archive, such as hawk-log-server-0.2.0-a8c34ae1f2b3-linux-amd64.tar.gz}
sums=${2:-$(dirname "$archive")/SHA256SUMS}
name=$(basename "$archive")
echo "$name" | grep -Eqx 'hawk-log-server-[0-9A-Za-z.]+-[0-9a-f]{12}-linux-amd64\.tar\.gz' ||
    die "Expected an archive named hawk-log-server-<version>-<commit>-linux-amd64.tar.gz"
version=${name#hawk-log-server-}
version=${version%-linux-amd64.tar.gz}
[ -f "$sums" ] || die "No SHA256SUMS at $sums. Download it from the same release."
expected=$(awk -v n="$name" '$2 == n || $2 == "*" n {print $1}' "$sums")
[ -n "$expected" ] || die "SHA256SUMS has no line for $name"
[ "$expected" = "$(sha256sum "$archive" | cut -d' ' -f1)" ] || die "$name doesn't match SHA256SUMS. Download it again."
command -v nginx >/dev/null || die "Install nginx before installing the server."

if ! id hawk-log-server >/dev/null 2>&1; then
    useradd --system --home-dir "$state" --shell /usr/sbin/nologin --user-group hawk-log-server
fi
install -d -m 755 "$prefix" "$prefix/releases"
install -d -o hawk-log-server -g hawk-log-server -m 750 "$state" "$state/backup-staging"
install -d -o root -g hawk-log-server -m 750 "$config"

# Installing a release that's already here switches back to it.
release=$prefix/releases/$version
if [ ! -d "$release" ]; then
    unpacked=$prefix/releases/${name%.tar.gz}
    rm -rf "$unpacked"
    # Owned by root and not writable by others, whoever built the archive.
    tar --no-same-owner --no-same-permissions -xzf "$archive" -C "$prefix/releases"
    chown -R root:root "$unpacked"
    chmod -R go-w "$unpacked"
    mv "$unpacked" "$release"
fi

"$release/hawk-log-server" --version >/dev/null ||
    die "This hawk-log-server doesn't run here. Check the machine is x86-64 Linux with glibc 2.35 or newer."
for extension in httpfs quack; do
    [ -s "$release/extensions/$extension.duckdb_extension" ] || die "Missing $extension in $release/extensions."
done

for file in serve.env backup.env; do
    if [ ! -e "$config/$file" ]; then
        install -o root -g hawk-log-server -m 640 "$release/deploy/$file.example" "$config/$file"
        echo "Created $config/$file from the example; fill it in before starting."
    fi
done

grep -q '^HAWK_LOG_DATA=/' "$config/serve.env" ||
    die "Set HAWK_LOG_DATA to an absolute directory in $config/serve.env."
grep -qx 'HAWK_LOG_QUACK_PORT=9494' "$config/serve.env" ||
    die "Set HAWK_LOG_QUACK_PORT=9494 in $config/serve.env for the nginx route."
for key in HAWK_LOG_PUBLIC_URL HAWK_LOG_QUACK_EXTENSIONS; do
    grep -q "^$key=." "$config/serve.env" || die "Add $key to $config/serve.env using $release/deploy/serve.env.example."
done
install -D -m 644 "$release/deploy/nginx.conf" /etc/nginx/conf.d/hawk-log-server.conf
nginx -t
install -D -m 644 "$release/deploy/nginx-wireguard.conf" /etc/systemd/system/nginx.service.d/hawk-log-server.conf
ln -sfn "releases/$version" "$prefix/current"
install -m 644 "$prefix/current/deploy/systemd/"* /etc/systemd/system/
install -m 755 "$prefix/current/deploy/update.sh" /usr/local/sbin/hawk-log-server-update
install -m 755 "$prefix/current/deploy/link.sh" /usr/local/sbin/hawk-log-server-link
systemctl daemon-reload

if systemctl is-enabled --quiet hawk-log-server.service 2>/dev/null; then
    systemctl restart hawk-log-server.service
    systemctl --no-pager status hawk-log-server.service
    if systemctl is-active --quiet wg-quick@hawk-log-server.service; then
        systemctl reload-or-restart nginx.service
    fi
else
    echo "Installed $version. Follow $prefix/current/deploy/README.md to enable Hawk Log Server and nginx."
fi
