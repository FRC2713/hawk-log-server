#!/bin/sh
# Back up the shared library to an rclone remote (an R2 bucket in production).
#
# Remote layout:
#   originals/...            content-addressed log files, uploaded once, never changed
#   snapshots/<UTC stamp>/   manifest.json, tables/ and history-recovery/ from one backup;
#                            COMPLETE is written last, so a snapshot without it is partial
#
# Old snapshots are removed by the bucket's lifecycle rule, not here.
# Runs as the hawk-scope user from hawk-scope-backup.service. The backup holds the
# library's write lock while it copies, so uploads to the server wait or report busy.
set -eu

: "${HAWK_SCOPE_LIBRARY:?Set HAWK_SCOPE_LIBRARY in /etc/hawk-scope/serve.env}"
: "${HAWK_SCOPE_BACKUP_REMOTE:?Set HAWK_SCOPE_BACKUP_REMOTE in /etc/hawk-scope/backup.env}"
staging=${HAWK_SCOPE_BACKUP_STAGING:-/var/lib/hawk-scope/backup-staging}
remote=${HAWK_SCOPE_BACKUP_REMOTE%/}
case $remote in *:) ;; *) remote=$remote/ ;; esac
bin=$(dirname "$(readlink -f "$0")")/../hawk-scope
case $staging in /?*) ;; *) echo "HAWK_SCOPE_BACKUP_STAGING must be an absolute path" >&2; exit 2 ;; esac

stamp=$(date -u +%Y%m%dT%H%M%SZ)
mkdir -p "$staging"
# A previous run that failed may have left its copy behind.
find "$staging" -mindepth 1 -maxdepth 1 -name 'backup-*' -exec rm -rf {} +
local_copy=$staging/backup-$stamp

echo "Backing up $HAWK_SCOPE_LIBRARY"
# Errors come back on standard output as JSON; show them when the backup fails.
if ! result=$("$bin" --library "$HAWK_SCOPE_LIBRARY" --json backup --destination "$local_copy"); then
    echo "Backup failed: $result" >&2
    exit 1
fi

echo "Uploading new originals"
if [ -d "$local_copy/originals" ]; then
    rclone copy "$local_copy/originals" "${remote}originals" --ignore-existing --stats-one-line --stats 5m
fi
echo "Uploading snapshot $stamp"
rclone copy "$local_copy" "${remote}snapshots/$stamp" --exclude '/originals/**' --stats-one-line --stats 5m
echo "$stamp" | rclone rcat "${remote}snapshots/$stamp/COMPLETE"
rm -rf "$local_copy"
echo "Backup $stamp finished"
