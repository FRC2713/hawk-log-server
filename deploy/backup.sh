#!/bin/sh
# Back up the shared library to an rclone remote (an R2 bucket in production).
#
# Remote layout:
#   originals/...            content-addressed log files, uploaded once, never changed
#   snapshots/<UTC stamp>/   manifest.json from one backup;
#                            COMPLETE is written last, so a snapshot without it is partial
#
# Old snapshots are removed by the bucket's lifecycle rule, not here.
# The systemd unit pauses the writer only for the local snapshot.
set -eu

: "${HAWK_SCOPE_DATA:?Set HAWK_SCOPE_DATA in /etc/hawk-scope/serve.env}"
: "${HAWK_SCOPE_BACKUP_REMOTE:?Set HAWK_SCOPE_BACKUP_REMOTE in /etc/hawk-scope/backup.env}"
staging=${HAWK_SCOPE_BACKUP_STAGING:-/var/lib/hawk-scope/backup-staging}
case $staging in /?*) ;; *) echo "HAWK_SCOPE_BACKUP_STAGING must be an absolute path" >&2; exit 2 ;; esac
bin=$(dirname "$(readlink -f "$0")")/../hawk-log-server
state=${RUNTIME_DIRECTORY:?Run through hawk-scope-backup.service}

case ${1:-} in
snapshot)
    mkdir -p "$staging"
    work=$(mktemp -d "$staging/backup-XXXXXXXX")
    printf '%s\n' "$work" > "$state/work"
    "$bin" --data "$HAWK_SCOPE_DATA" --backup-to "$work/snapshot"
    exit 0
    ;;
upload)
    if [ -f "$state/resume" ]; then unlink "$state/resume"; fi
    work=$(cat "$state/work")
    local_copy=$work/snapshot
    test -f "$local_copy/manifest.json"
    ;;
cleanup)
    if [ -f "$state/work" ]; then
        work=$(cat "$state/work")
        case $work in "$staging"/backup-????????) rm -rf -- "$work" ;; esac
    fi
    exit 0
    ;;
*) echo "Expected snapshot, upload or cleanup" >&2; exit 2 ;;
esac

remote=${HAWK_SCOPE_BACKUP_REMOTE%/}
case $remote in *:) ;; *) remote=$remote/ ;; esac
stamp=$(date -u +%Y%m%dT%H%M%SZ)
echo "Uploading new originals"
if [ -d "$local_copy/originals" ]; then
    rclone copy "$local_copy/originals" "${remote}originals" --ignore-existing --stats-one-line --stats 5m
fi
echo "Uploading snapshot $stamp"
rclone copy "$local_copy" "${remote}snapshots/$stamp" --exclude '/originals/**' --stats-one-line --stats 5m
echo "$stamp" | rclone rcat "${remote}snapshots/$stamp/COMPLETE"
echo "Backup $stamp finished"
