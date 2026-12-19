#!/bin/sh
# Install or upgrade Hawk Scope on this machine from a release archive.
# hawk-scope-update (update.sh) downloads a release and runs this; by hand:
#
#   sudo ./install.sh hawk-scope-server-<version>-linux-amd64.tar.gz [SHA256SUMS]
#
# Checks the archive against SHA256SUMS (default: beside the archive), unpacks it to
# /opt/hawk-scope/releases/<version>, points /opt/hawk-scope/current at it and
# restarts the server if it's enabled. Installing a release that's already here
# switches back to it. On the first run it also creates the hawk-scope user, its
# folders and example settings.
#
# Earlier versions stay in /opt/hawk-scope/releases. To go back to one:
#   sudo ln -sfn releases/<version> /opt/hawk-scope/current && sudo systemctl restart hawk-scope
set -eu

prefix=/opt/hawk-scope
state=/var/lib/hawk-scope
config=/etc/hawk-scope

die() { echo "$*" >&2; exit 1; }
[ "$(id -u)" = 0 ] || die "Run this as root, for example with sudo."

archive=${1:?Give the release archive, such as hawk-scope-server-0.2.0-linux-amd64.tar.gz}
sums=${2:-$(dirname "$archive")/SHA256SUMS}
name=$(basename "$archive")
case $name in
    hawk-scope-server-*-linux-amd64.tar.gz) ;;
    *) die "Expected an archive named hawk-scope-server-<version>-linux-amd64.tar.gz" ;;
esac
version=${name#hawk-scope-server-}
version=${version%-linux-amd64.tar.gz}
[ -f "$sums" ] || die "No SHA256SUMS at $sums. Download it from the same release."
expected=$(awk -v n="$name" '$2 == n || $2 == "*" n {print $1}' "$sums")
[ -n "$expected" ] || die "SHA256SUMS has no line for $name"
[ "$expected" = "$(sha256sum "$archive" | cut -d' ' -f1)" ] || die "$name doesn't match SHA256SUMS. Download it again."

if ! id hawk-scope >/dev/null 2>&1; then
    useradd --system --home-dir "$state" --shell /usr/sbin/nologin --user-group hawk-scope
fi
install -d -m 755 "$prefix" "$prefix/releases"
install -d -o hawk-scope -g hawk-scope -m 750 "$state" "$state/backup-staging"
install -d -o root -g hawk-scope -m 750 "$config"

# Installing a release that's already here switches back to it.
if [ ! -d "$prefix/releases/$version" ]; then
    rm -rf "$prefix/releases/hawk-scope-server-$version-linux-amd64"
    # Owned by root and not writable by others, whoever built the archive.
    tar --no-same-owner --no-same-permissions -xzf "$archive" -C "$prefix/releases"
    chown -R root:root "$prefix/releases/hawk-scope-server-$version-linux-amd64"
    chmod -R go-w "$prefix/releases/hawk-scope-server-$version-linux-amd64"
    "$prefix/releases/hawk-scope-server-$version-linux-amd64/hawk-log-server" --version >/dev/null ||
        die "This hawk-log-server doesn't run here. Check the machine is x86-64 Linux with glibc 2.35 or newer."
    mv "$prefix/releases/hawk-scope-server-$version-linux-amd64" "$prefix/releases/$version"
fi

for file in serve.env backup.env; do
    if [ ! -e "$config/$file" ]; then
        install -o root -g hawk-scope -m 640 "$prefix/releases/$version/deploy/$file.example" "$config/$file"
        echo "Created $config/$file from the example; fill it in before starting."
    fi
done

grep -q '^HAWK_SCOPE_DATA=/' "$config/serve.env" ||
    die "Set HAWK_SCOPE_DATA to a new native log directory in $config/serve.env before switching releases."
ln -sfn "releases/$version" "$prefix/current"
install -m 644 "$prefix/current/deploy/systemd/"* /etc/systemd/system/
install -m 755 "$prefix/current/deploy/update.sh" /usr/local/sbin/hawk-scope-update
install -m 755 "$prefix/current/deploy/link.sh" /usr/local/sbin/hawk-scope-link
systemctl daemon-reload

if systemctl is-enabled --quiet hawk-scope.service 2>/dev/null; then
    systemctl restart hawk-scope.service
    systemctl --no-pager status hawk-scope.service
else
    echo "Installed $version. Finish setup in $prefix/current/deploy/README.md, then: systemctl enable --now hawk-scope"
fi
