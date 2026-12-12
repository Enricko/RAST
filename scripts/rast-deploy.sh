#!/usr/bin/env bash
# Install a RAST binary that the Deploy workflow staged on this server.
#
# This is the only privileged step of the automatic deployment
# (docs/DEPLOY.md). It is installed once, by root, as
# /usr/local/sbin/rast-deploy and the runner account may run it through one
# sudoers rule that allows no arguments:
#
#   rast-deploy ALL=(root) NOPASSWD: /usr/local/sbin/rast-deploy ""
#
# Because sudo clears the environment, settings come from the root-owned file
# /etc/rast/deploy.env (KEY=value lines, see the defaults below), never from
# the caller. Changes to this script in the repository reach the server only
# when root installs the new copy, so the runner cannot change what runs as
# root.
#
# What it does, in order:
#   1. Reads <incoming>/rast and <incoming>/commit as the runner account, so
#      it can only ever install a file that account could read itself.
#   2. Checks the binary runs, and that it was built from that commit.
#   3. Backs up the database and configuration with the installed binary
#      (`rast backup --scope db,config`), keeping the newest KEEP_BACKUPS.
#   4. Keeps the installed binary as <bin>.deploy-previous, swaps the new one
#      in atomically, restarts rast.service and (if running) rast-worker.
#   5. Waits for the health URL. When it does not answer, it puts the previous
#      binary back and restarts again. Migrations are forward-only: when the
#      new binary already upgraded the database, the previous binary will not
#      start and the script prints the restore commands instead.
#   6. Optionally checks a public URL through the reverse proxy.
#
# Exit status: 0 deployed (or already deployed), 1 failed (details on stderr).
#
# Usage: rast-deploy [--help]

set -euo pipefail
umask 027
export PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin

CONFIG_FILE=/etc/rast/deploy.env

# ---- defaults (override in /etc/rast/deploy.env) ---------------------------
DEPLOY_USER=rast-deploy                       # account the runner runs as
INCOMING_DIR=/var/lib/rast-deploy/incoming    # where the workflow stages files
RAST_BIN=/usr/local/bin/rast                  # installed binary (docs/INSTALL.md)
RAST_CONFIG=/etc/rast/rast.toml               # passed to `rast backup`
SERVICE=rast.service
WORKER_SERVICE=rast-worker.service
SERVICE_USER=rast                             # owner of the data directory
BACKUP_DIR=/var/lib/rast/backups/deploy       # pre-deploy archives only
KEEP_BACKUPS=5
HEALTH_URL=http://127.0.0.1:8720/healthz      # default bind of the installer
HEALTH_TIMEOUT=60                             # seconds
PUBLIC_HEALTH_URL=                            # e.g. https://example.com/healthz

log() { printf 'rast-deploy: %s\n' "$*"; }
die() {
    printf 'rast-deploy: ERROR: %s\n' "$*" >&2
    exit 1
}

case "${1:-}" in
    -h | --help)
        sed -n '2,36p' "$0" | sed 's/^# \{0,1\}//'
        exit 0
        ;;
    "") ;;
    *) die "this command takes no arguments (try --help)" ;;
esac

[[ $(id -u) -eq 0 ]] || die "must run as root (sudo /usr/local/sbin/rast-deploy)"

# ---- settings ---------------------------------------------------------------
# Parsed, never sourced: only known keys, plain values, from a file that only
# root can change.
load_config() {
    [[ -e "$CONFIG_FILE" ]] || return 0
    [[ -f "$CONFIG_FILE" && ! -L "$CONFIG_FILE" ]] || die "$CONFIG_FILE is not a regular file"
    local owner mode
    owner=$(stat -c %u "$CONFIG_FILE")
    mode=$(stat -c %a "$CONFIG_FILE")
    [[ "$owner" == 0 ]] || die "$CONFIG_FILE must be owned by root"
    (((8#$mode & 8#022) == 0)) || die "$CONFIG_FILE must not be writable by group or others (chmod 0644)"
    local line key value
    while IFS= read -r line || [[ -n "$line" ]]; do
        line=${line%$'\r'}
        [[ "$line" =~ ^[[:space:]]*(#|$) ]] && continue
        [[ "$line" =~ ^([A-Z_]+)=(.*)$ ]] || die "$CONFIG_FILE: cannot read line: $line"
        key=${BASH_REMATCH[1]}
        value=${BASH_REMATCH[2]}
        value=${value#\"}
        value=${value%\"}
        case "$key" in
            DEPLOY_USER | INCOMING_DIR | RAST_BIN | RAST_CONFIG | SERVICE | WORKER_SERVICE | \
                SERVICE_USER | BACKUP_DIR | KEEP_BACKUPS | HEALTH_URL | HEALTH_TIMEOUT | PUBLIC_HEALTH_URL)
                printf -v "$key" '%s' "$value"
                ;;
            *) die "$CONFIG_FILE: unknown setting $key" ;;
        esac
    done <"$CONFIG_FILE"
}
load_config

[[ "$KEEP_BACKUPS" =~ ^[1-9][0-9]*$ ]] || die "KEEP_BACKUPS must be a whole number of at least 1"
[[ "$HEALTH_TIMEOUT" =~ ^[1-9][0-9]*$ ]] || die "HEALTH_TIMEOUT must be a whole number of seconds"
for path in "$INCOMING_DIR" "$RAST_BIN" "$RAST_CONFIG" "$BACKUP_DIR"; do
    [[ "$path" == /* ]] || die "paths in $CONFIG_FILE must be absolute: $path"
done
id -u "$DEPLOY_USER" >/dev/null 2>&1 || die "account $DEPLOY_USER does not exist"
id -u "$SERVICE_USER" >/dev/null 2>&1 || die "account $SERVICE_USER does not exist"
[[ -x "$RAST_BIN" ]] || die "$RAST_BIN is missing; install RAST with installer/install.sh first"
systemctl cat "$SERVICE" >/dev/null 2>&1 || die "systemd unit $SERVICE is not installed"

# One deployment at a time.
exec 9>/run/rast-deploy.lock
flock -n 9 || die "another deployment is running"

WORK=$(mktemp -d /run/rast-deploy.XXXXXX)
cleanup() { rm -rf -- "$WORK"; }
trap cleanup EXIT

http_ok() {
    # True when the URL answers 2xx. /healthz answers 503 when degraded.
    if command -v curl >/dev/null 2>&1; then
        curl -fsS --max-time 5 -o /dev/null "$1" 2>/dev/null
    else
        wget -q -T 5 -O /dev/null "$1" 2>/dev/null
    fi
}

wait_healthy() {
    local deadline=$((SECONDS + HEALTH_TIMEOUT))
    while ((SECONDS < deadline)); do
        http_ok "$HEALTH_URL" && return 0
        sleep 2
    done
    return 1
}

restart_services() {
    systemctl restart "$SERVICE" || return 1
    # The Docker helper runs the same binary; restart it only if it runs.
    systemctl try-restart "$WORKER_SERVICE" 2>/dev/null || true
}

# ---- 1. take the staged files ----------------------------------------------
# Read as the runner account: a symlink it planted can only point at files it
# could read anyway.
runuser -u "$DEPLOY_USER" -- cat -- "$INCOMING_DIR/commit" >"$WORK/commit" ||
    die "cannot read $INCOMING_DIR/commit"
runuser -u "$DEPLOY_USER" -- cat -- "$INCOMING_DIR/rast" >"$WORK/rast" ||
    die "cannot read $INCOMING_DIR/rast"
COMMIT=$(head -c 64 "$WORK/commit" | tr -d '[:space:]')
[[ "$COMMIT" =~ ^[0-9a-f]{40}$ ]] || die "$INCOMING_DIR/commit does not hold a full commit SHA"
chmod 0755 "$WORK" "$WORK/rast"

# ---- 2. check the new binary ------------------------------------------------
[[ $(head -c 4 "$WORK/rast" | od -An -c | tr -d ' ') == '177ELF' ]] ||
    die "the staged file is not a Linux executable"
NEW_BANNER=$(runuser -u "$DEPLOY_USER" -- "$WORK/rast" version 2>&1 | head -n 1) ||
    die "the new binary does not run on this server: $NEW_BANNER"
[[ "$NEW_BANNER" =~ ^RAST\ ([^[:space:]]+)\ \(([0-9a-f]+)\)$ ]] ||
    die "unexpected version output from the new binary: $NEW_BANNER"
NEW_SHA=${BASH_REMATCH[2]}
[[ "$COMMIT" == "$NEW_SHA"* ]] || die "the binary was built from $NEW_SHA, not $COMMIT"
OLD_BANNER=$("$RAST_BIN" version 2>/dev/null | head -n 1 || true)
log "installed: ${OLD_BANNER:-unknown}"
log "new:       $NEW_BANNER"

if cmp -s "$WORK/rast" "$RAST_BIN"; then
    log "this build is already installed"
    systemctl is-active --quiet "$SERVICE" || restart_services || die "$SERVICE failed to start"
    wait_healthy || die "$SERVICE is not healthy at $HEALTH_URL"
    log "healthy at $HEALTH_URL; nothing to do"
    exit 0
fi

# ---- 3. database backup -----------------------------------------------------
install -d -o "$SERVICE_USER" -g "$SERVICE_USER" -m 0750 "$BACKUP_DIR"
log "backing up the database and configuration to $BACKUP_DIR"
runuser -u "$SERVICE_USER" -- env RAST_CONFIG="$RAST_CONFIG" "$RAST_BIN" backup \
    --scope db,config --out "$BACKUP_DIR" --note "pre-deploy ${COMMIT:0:12}" >"$WORK/backup.log" 2>&1 || {
    cat "$WORK/backup.log" >&2
    die "backup failed; nothing was changed"
}
BACKUP_FILE=$(find "$BACKUP_DIR" -maxdepth 1 -type f -name 'rast-*.tar.gz' -printf '%T@ %p\n' |
    sort -rn | head -n 1 | cut -d' ' -f2-)
[[ -n "$BACKUP_FILE" ]] || die "backup finished but no archive is in $BACKUP_DIR; nothing was changed"
log "backup: $BACKUP_FILE"

# Keep the newest KEEP_BACKUPS archives of this directory. Backup Center may
# still list pruned ones; deleting such a row there is harmless.
find "$BACKUP_DIR" -maxdepth 1 -type f -name 'rast-*.tar.gz' -printf '%T@ %p\n' |
    sort -rn | tail -n +"$((KEEP_BACKUPS + 1))" | cut -d' ' -f2- |
    while IFS= read -r old; do
        rm -f -- "$old" && log "removed old backup $old"
    done

# ---- 4. swap and restart ----------------------------------------------------
PREVIOUS="$RAST_BIN.deploy-previous"
install -m 0755 -o root -g root "$RAST_BIN" "$PREVIOUS.tmp"
mv -f -- "$PREVIOUS.tmp" "$PREVIOUS"
install -m 0755 -o root -g root "$WORK/rast" "$RAST_BIN.new-$$"
mv -f -- "$RAST_BIN.new-$$" "$RAST_BIN"
log "binary replaced; restarting $SERVICE"

rollback() {
    log "putting the previous binary back"
    install -m 0755 -o root -g root "$PREVIOUS" "$RAST_BIN.new-$$"
    mv -f -- "$RAST_BIN.new-$$" "$RAST_BIN"
    if restart_services && wait_healthy; then
        die "$1; the previous version is running again ($OLD_BANNER)"
    fi
    printf 'rast-deploy: ERROR: %s, and the previous version does not start either.\n' "$1" >&2
    printf 'rast-deploy: The new version probably upgraded the database already. To go back:\n' >&2
    printf '  sudo systemctl stop %s\n' "$SERVICE" >&2
    printf '  sudo -u %s %s restore --from %s --yes\n' "$SERVICE_USER" "$RAST_BIN" "$BACKUP_FILE" >&2
    printf '  sudo systemctl start %s\n' "$SERVICE" >&2
    printf 'rast-deploy: See journalctl -u %s for why the new version failed.\n' "$SERVICE" >&2
    exit 1
}

restart_services || rollback "$SERVICE failed to restart with the new binary"
wait_healthy || rollback "the new binary did not answer $HEALTH_URL within ${HEALTH_TIMEOUT}s"
log "healthy at $HEALTH_URL"

# App Center on the login-shell PATH, as `rast update` does (best effort).
"$RAST_BIN" packages path sync >/dev/null 2>&1 || log "note: rast packages path sync did not complete"

# The root terminal helper keeps the old binary until it restarts, which ends
# open root shells, so it is left to the administrator (Control Panel offers it).
if systemctl is-active --quiet rast-terminal.service 2>/dev/null; then
    log "note: rast-terminal.service still runs the previous version until it is restarted"
fi

# ---- 6. public check --------------------------------------------------------
if [[ -n "$PUBLIC_HEALTH_URL" ]]; then
    public_ok=0
    for _ in 1 2 3 4 5 6 7 8 9 10; do
        if http_ok "$PUBLIC_HEALTH_URL"; then
            public_ok=1
            break
        fi
        sleep 3
    done
    ((public_ok)) ||
        die "deployed and healthy locally, but $PUBLIC_HEALTH_URL does not answer; check the reverse proxy"
    log "public URL answers: $PUBLIC_HEALTH_URL"
fi

log "deployed ${COMMIT:0:12}: $NEW_BANNER"
