#!/bin/sh
# Download a Hawk Scope server release from GitHub and install it. Installed by
# install.sh as /usr/local/sbin/hawk-scope-update.
#
#   sudo hawk-scope-update            the newest build of main
#   sudo hawk-scope-update <commit>   the build of that commit, to roll back or pin
#
# Each push to main publishes the release server-<12-character commit> once its
# tests pass. This checks the archive against the release's SHA256SUMS, installs it
# with the archive's own install.sh, and, when the server is enabled, waits until
# /health reports the new commit.
set -eu

repo=FRC2713/hawk-scope
config=/etc/hawk-scope

die() { echo "$*" >&2; exit 1; }
[ "$(id -u)" = 0 ] || die "Run this as root, for example with sudo."

case $# in
0)
    url=https://github.com/$repo/releases/latest/download
    wanted="the newest release"
    ;;
1)
    echo "$1" | grep -Eqx '[0-9a-f]{12,40}' || die "Give a commit of at least 12 hex characters, such as a8c34ae1f2b3"
    commit=$(echo "$1" | cut -c1-12)
    url=https://github.com/$repo/releases/download/server-$commit
    wanted="a release for $commit"
    ;;
*)
    die "Use: hawk-scope-update [commit]"
    ;;
esac

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
curl -fsSL --retry 3 -o "$work/SHA256SUMS" "$url/SHA256SUMS" ||
    die "Couldn't download $wanted. Check that main's Publish run for it finished: https://github.com/$repo/actions"
[ "$(wc -l < "$work/SHA256SUMS")" -eq 1 ] || die "The release's SHA256SUMS should list one archive"
name=$(awk '{sub(/^\*/, "", $2); print $2}' "$work/SHA256SUMS")
echo "$name" | grep -Eqx 'hawk-scope-server-[0-9A-Za-z.]+-[0-9a-f]{12}-linux-amd64\.tar\.gz' ||
    die "Unexpected archive name in SHA256SUMS: $name"
top=${name%.tar.gz}
revision=${top%-linux-amd64}
revision=${revision##*-}

echo "Downloading $name"
curl -fsSL --retry 3 -o "$work/$name" "$url/$name" || die "Couldn't download $name. Try again."
(cd "$work" && sha256sum --check --quiet SHA256SUMS) || die "$name doesn't match its SHA256SUMS. Try again."
tar -xzf "$work/$name" -C "$work" "$top/deploy/install.sh"
sh "$work/$top/deploy/install.sh" "$work/$name" "$work/SHA256SUMS"

systemctl is-enabled --quiet hawk-scope.service 2>/dev/null || exit 0
listen=$(sed -n 's/^HAWK_SCOPE_LISTEN=//p' "$config/serve.env" | tail -n 1)
port=${listen##*:}
for _ in $(seq 60); do
    if curl -fsS "http://127.0.0.1:${port:-8750}/health" 2>/dev/null | grep -q "\"revision\":\"$revision"; then
        echo "Hawk Scope $revision is running."
        exit 0
    fi
    sleep 1
done
die "Hawk Scope $revision didn't answer within a minute. See: journalctl -u hawk-scope -n 100"
