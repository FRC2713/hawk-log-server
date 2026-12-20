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

: "${HAWK_LOG_DATA:?Set HAWK_LOG_DATA in /etc/hawk-log-server/serve.env}"
: "${HAWK_LOG_BACKUP_REMOTE:?Set HAWK_LOG_BACKUP_REMOTE in /etc/hawk-log-server/backup.env}"
staging=${HAWK_LOG_BACKUP_STAGING:-/var/lib/hawk-log-server/backup-staging}
case $staging in /?*) ;; *) echo "HAWK_LOG_BACKUP_STAGING must be an absolute path" >&2; exit 2 ;; esac
bin=$(dirname "$(readlink -f "$0")")/../hawk-log-server
state=${RUNTIME_DIRECTORY:?Run through hawk-log-server-backup.service}

case ${1:-} in
snapshot)
    mkdir -p "$staging"
    work=$(mktemp -d "$staging/backup-XXXXXXXX")
    printf '%s\n' "$work" > "$state/work"
    "$bin" --data "$HAWK_LOG_DATA" --backup-to "$work/snapshot"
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

remote=${HAWK_LOG_BACKUP_REMOTE%/}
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
