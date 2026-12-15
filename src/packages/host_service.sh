#!/bin/bash
# RAST: install or update the server's own MySQL or MariaDB with apt.
#
# App Center (src/packages/host_update.rs) writes this file into
# /run/rast-mysql-setup, and the root terminal helper runs it in a systemd unit
# of its own (rast-service-mysql), so a slow download is not cut short and a
# restart of RAST does not stop it.
#
# Arguments (validated by RAST: one plain package name):
#   update PACKAGE    PACKAGE has the server program (mysql-server-core)
#   install PACKAGE   PACKAGE brings the whole server (mysql-server)
#
# An update writes every database into one file under /var/backups/rast-mysql
# first, and changes nothing when that fails. Settings files stay as they are,
# no package is removed and no other service is restarted.
#
# The last thing it does is write what came of it to the file "result" next to
# itself: "ok" or "error", what to tell the person, the version that runs and
# the backup, one on each line.

set -u -o pipefail
PATH=/usr/sbin:/usr/bin:/sbin:/bin
HOME=/root
LC_ALL=C.UTF-8
export PATH HOME LC_ALL
export DEBIAN_FRONTEND=noninteractive APT_LISTCHANGES_FRONTEND=none
# Other services keep running: needrestart leaves them alone this once.
export NEEDRESTART_SUSPEND=1
umask 022

HERE=$(cd "$(dirname "$0")" && pwd) || exit 1
BACKUPS=/var/backups/rast-mysql
# Room an update leaves free beside the backup.
SPARE_KB=1048576

VERSION=""
BACKUP=""

say() { printf 'RAST: %s\n' "$*"; }

finish() {
    printf '%s\n%s\n%s\n%s\n' "$1" "$2" "$VERSION" "$BACKUP" >"$HERE/result.part" &&
        mv -f "$HERE/result.part" "$HERE/result"
}

die() {
    printf 'E: %s\n' "$*"
    finish error "$*"
    exit 1
}

ok() {
    say "$*"
    finish ok "$*"
    exit 0
}

[ "$#" -eq 2 ] || die "the setup needs 2 arguments"
ACTION=$1
PACKAGE=$2
case $PACKAGE in
    "" | *[!a-z0-9.+-]*) die "not a package name" ;;
esac
command -v apt-get >/dev/null 2>&1 || die "this server has no apt"

apt_install() {
    apt-get install -y -q --no-remove --no-install-recommends \
        -o DPkg::Lock::Timeout=600 \
        -o Dpkg::Options::=--force-confdef -o Dpkg::Options::=--force-confold "$@"
}

# The last "E: " line of a log, else its last line.
last_error() {
    local line
    line=$(grep '^E: ' "$1" | tail -n 1)
    [ -n "$line" ] || line=$(grep -v '^[[:space:]]*$' "$1" | tail -n 1)
    printf '%s' "${line#E: }"
}

installed_version() { dpkg-query -W -f='${Version}' "$1" 2>/dev/null; }

# "8.4.13.1" of "1:8.4.13.1-0ubuntu0.26.04.1".
plain_version() {
    local v=${1#*:}
    printf '%s' "${v%%[-+~]*}"
}

candidate() {
    local c
    c=$(apt-cache policy "$1" 2>/dev/null | awk '/^ *Candidate:/ { print $2; exit }')
    [ "$c" = "(none)" ] || printf '%s' "$c"
}

# ------------------------------------------------------------ the database

NAME=MySQL
CLIENT=mysql
DUMP=mysqldump
DUMP_OPTIONS=(--all-databases --single-transaction --quick --routines --triggers --events --hex-blob)
SIGN_IN=()
# This server's own, whatever /root/.my.cnf says about another one.
LOCAL=(--host=localhost --protocol=socket)

find_programs() {
    if command -v mariadbd >/dev/null 2>&1; then
        NAME=MariaDB
        command -v mariadb >/dev/null 2>&1 && CLIENT=mariadb
        command -v mariadb-dump >/dev/null 2>&1 && DUMP=mariadb-dump
    else
        DUMP_OPTIONS+=(--set-gtid-purged=OFF)
    fi
}

ask() { "$CLIENT" ${SIGN_IN[@]+"${SIGN_IN[@]}"} "${LOCAL[@]}" --connect-timeout=10 --local-infile=0 -N -B -e "$1" 2>/dev/null; }

# How root signs in: by itself (or with /root/.my.cnf), else with the account
# the distribution keeps for its own scripts.
sign_in() {
    SIGN_IN=()
    [ "$(ask 'SELECT 1')" = 1 ] && return 0
    if [ -r /etc/mysql/debian.cnf ]; then
        SIGN_IN=(--defaults-file=/etc/mysql/debian.cnf)
        [ "$(ask 'SELECT 1')" = 1 ] && return 0
    fi
    SIGN_IN=()
    return 1
}

databases() { ask 'SELECT schema_name FROM information_schema.schemata ORDER BY 1'; }

# The service under either of its names.
service_active() { systemctl is-active --quiet mysql.service || systemctl is-active --quiet mariadb.service; }

wait_until_it_answers() {
    local i
    for ((i = 0; i < 90; i++)); do
        sign_in && return 0
        sleep 2
    done
    return 1
}

# Every database in one file, read back once before it counts.
back_up() {
    local data size free file log said
    command -v "$DUMP" >/dev/null 2>&1 || die "the program $DUMP is missing, so RAST cannot write a backup first; nothing was changed"
    install -d -m 0700 -o root -g root "$BACKUPS" || die "cannot make the folder $BACKUPS; nothing was changed"
    data=$(ask 'SELECT @@datadir')
    # The database server answers that, and it runs as mysql, not as root:
    # find would carry out an answer like "-delete", and "--" does not help.
    case $data in
        /*) ;;
        *) data=/var/lib/mysql ;;
    esac
    size=$(find "$data" -type f \( -name '*.ibd' -o -name '*.MYD' -o -name 'ibdata*' \) -printf '%k\n' 2>/dev/null |
        awk '{ s += $1 } END { printf "%d", s }')
    free=$(df --output=avail -k "$BACKUPS" 2>/dev/null | tail -n 1 | tr -d ' ')
    if [ "${free:-0}" -lt $((${size:-0} + SPARE_KB)) ]; then
        die "RAST saves every database in $BACKUPS first, which may take $(human "$((${size:-0} + SPARE_KB))"), and $(human "${free:-0}") is free; nothing was changed"
    fi
    file=$BACKUPS/$(date -u +%Y%m%d-%H%M%S)-$(plain_version "$1").sql.gz
    log=$HERE/backup.log
    say "Saving every database in $file"
    (
        while sleep 5; do
            say "Saving every database: $(du -h "$file.part" 2>/dev/null | cut -f 1) written"
        done
    ) &
    local progress=$!
    if ! (umask 077 && "$DUMP" ${SIGN_IN[@]+"${SIGN_IN[@]}"} "${LOCAL[@]}" "${DUMP_OPTIONS[@]}" 2>"$log" | gzip -1 >"$file.part"); then
        kill "$progress" 2>/dev/null
        rm -f "$file.part"
        said=$(last_error "$log")
        die "the backup of the databases failed, so nothing was changed: ${said:-$DUMP stopped}"
    fi
    kill "$progress" 2>/dev/null
    say "Checking the backup"
    if ! gzip -dc "$file.part" 2>/dev/null | tail -n 1 | grep -q '^-- Dump completed'; then
        rm -f "$file.part"
        die "the backup of the databases is not complete, so nothing was changed"
    fi
    mv -f "$file.part" "$file" || die "cannot keep the backup $file; nothing was changed"
    BACKUP=$file
}

# The first mistake a mysqld finds in this server's settings, if any. It reads
# them as mysql, like the service does, and not as root: one of the files is
# mysql's own (mysqld-auto.cnf in the data folder).
settings_error() {
    local said status
    said=$(setpriv --reuid=mysql --regid=mysql --init-groups \
        env -i PATH="$PATH" HOME=/nonexistent "$1" --validate-config 2>&1)
    status=$?
    [ "$status" -eq 1 ] || return 0
    printf '%s\n' "$said" | grep '\[ERROR\]' | grep -v 'Aborting$' | head -n 1 |
        sed 's/^.*\[ERROR\] \(\[[^]]*\] \)*//'
}

settings_changed_since_start() {
    local started
    started=$(systemctl show -p ActiveEnterTimestamp --timestamp=unix --value mysql.service 2>/dev/null)
    [ -n "$started" ] && [ -n "$(find /etc/mysql -newermt "$started" -name '*.cnf' -print -quit 2>/dev/null)" ]
}

# An update starts MySQL anew: a setting it does not take would keep it from
# starting. The new version reads the settings before it is installed.
check_settings() {
    local deb said
    [ "$NAME" = MySQL ] && command -v mysqld >/dev/null 2>&1 || return 0
    said=$(settings_error mysqld)
    if [ -n "$said" ]; then
        # It started with them, so it takes them (the option of a plugin
        # reads as unknown here), unless they were changed since.
        settings_changed_since_start || return 0
        die "the settings in /etc/mysql changed after $NAME started, and it would not start with them again, so nothing was changed: $said"
    fi
    deb=/var/cache/apt/archives/${PACKAGE}_${1//:/%3a}_$(dpkg --print-architecture).deb
    [ -f "$deb" ] || return 0
    TRY=$(mktemp -d /var/tmp/rast-mysql.XXXXXXXX) || return 0
    trap 'rm -rf -- "$TRY"' EXIT
    chmod 0755 "$TRY"
    dpkg-deb -x "$deb" "$TRY" 2>/dev/null && [ -x "$TRY/usr/sbin/mysqld" ] || return 0
    say "Checking this server's settings with the new version"
    said=$(settings_error "$TRY/usr/sbin/mysqld")
    [ -z "$said" ] || die "$NAME $(plain_version "$1") does not take a setting in /etc/mysql, so nothing was changed: $said"
}

human() { numfmt --to=iec --from-unit=1024 "$1" 2>/dev/null || printf '%s KB' "$1"; }

# ------------------------------------------------------------------ update

# The installed packages made from the same source as the server's, so the
# server, its client and their library stay one version.
same_source() {
    local source
    source=$(dpkg-query -W -f='${source:Package}' "$PACKAGE" 2>/dev/null)
    [ -n "$source" ] || return 1
    dpkg-query -W -f='${db:Status-Abbrev}\t${source:Package}\t${binary:Package}\n' |
        awk -F '\t' -v s="$source" '$1 ~ /^.i/ && $2 == s { print $3 }'
}

update() {
    local before newer held packages list_before list_after log said lost
    before=$(installed_version "$PACKAGE")
    [ -n "$before" ] || die "$PACKAGE is not installed"
    VERSION=$(plain_version "$before")
    find_programs

    say "Looking for a newer $NAME"
    apt-get update -q -o DPkg::Lock::Timeout=600 || say "apt could not read every package source; going on with the lists there are"
    newer=$(candidate "$PACKAGE")
    if [ -z "$newer" ] || ! dpkg --compare-versions "$newer" gt "$before"; then
        ok "$NAME $VERSION is the newest version this server's package sources have."
    fi
    mapfile -t packages < <(same_source)
    [ "${#packages[@]}" -gt 0 ] || die "dpkg does not say which packages belong to $NAME"
    held=$(apt-mark showhold 2>/dev/null | grep -Fxf <(printf '%s\n' "${packages[@]}") | tr '\n' ' ')
    [ -z "$held" ] || die "this server holds ${held% } at its version (apt-mark hold); let it go with: sudo apt-mark unhold ${held% }"

    service_active || die "$NAME is stopped, so RAST cannot save the databases first; start it (sudo systemctl start ${NAME,,}) and update again"
    sign_in || die "root cannot sign in to $NAME without a password, so RAST cannot save the databases first; put it in /root/.my.cnf ([client], user and password, readable by root only) and update again"

    # Everything that can go wrong before the databases are touched goes
    # wrong here: what apt would do, and the download.
    log=$HERE/apt.log
    say "Downloading $NAME $(plain_version "$newer")"
    if ! apt_install --only-upgrade --download-only "${packages[@]}" 2>&1 | tee "$log"; then
        said=$(last_error "$log")
        die "apt could not prepare the update, so nothing was changed: $said"
    fi

    check_settings "$newer"

    list_before=$(databases)
    [ -n "$list_before" ] || die "$NAME does not list its databases; nothing was changed"
    back_up "$before"

    say "Updating $NAME $VERSION to $(plain_version "$newer")"
    if ! apt_install --only-upgrade "${packages[@]}" 2>&1 | tee "$log"; then
        said=$(last_error "$log")
        VERSION=$(plain_version "$(installed_version "$PACKAGE")")
        if sign_in; then
            die "apt could not finish the update ($said). $NAME still runs, and every database is also saved in $BACKUP"
        fi
        die "apt could not finish the update ($said), and $NAME is stopped. Every database is saved in $BACKUP; see journalctl -u ${NAME,,}"
    fi
    VERSION=$(plain_version "$(installed_version "$PACKAGE")")
    say "Waiting for $NAME $VERSION"
    wait_until_it_answers ||
        die "$NAME $VERSION is installed and does not answer. Every database is saved in $BACKUP; see journalctl -u ${NAME,,}"
    list_after=$(databases)
    lost=$(comm -23 <(printf '%s\n' "$list_before" | sort) <(printf '%s\n' "$list_after" | sort) | tr '\n' ' ')
    [ -z "$lost" ] || die "$NAME $VERSION runs, but these databases are missing: ${lost% }. They are in $BACKUP"
    ok "$NAME $VERSION runs, with all its databases. A copy from before the update is in $BACKUP."
}

# ----------------------------------------------------------------- install

install_server() {
    local log said user
    say "Looking for $PACKAGE"
    apt-get update -q -o DPkg::Lock::Timeout=600 || say "apt could not read every package source; going on with the lists there are"
    [ -n "$(candidate "$PACKAGE")" ] || die "this server's package sources have no $PACKAGE"
    [ -z "$(installed_version "$PACKAGE")" ] || [ ! -x /usr/sbin/mysqld ] || die "$PACKAGE is installed already"
    # Its first start fails while something else has its port.
    if command -v ss >/dev/null 2>&1; then
        user=$(ss -Hltnp 'sport = :3306' 2>/dev/null | head -n 1)
        if [ -n "$user" ]; then
            user=$(printf '%s' "$user" | sed -n 's/.*users:(("\([^"]*\)".*/\1/p')
            die "port 3306 is in use${user:+ by $user}, and MySQL needs it; stop that program or give it another port, then install again"
        fi
    fi
    log=$HERE/apt.log
    say "Installing $PACKAGE"
    if ! apt_install "$PACKAGE" 2>&1 | tee "$log"; then
        said=$(last_error "$log")
        die "apt could not install $PACKAGE: $said"
    fi
    find_programs
    VERSION=$(plain_version "$(installed_version "$PACKAGE")")
    say "Waiting for $NAME $VERSION"
    wait_until_it_answers || die "$NAME $VERSION is installed and does not answer; see journalctl -u ${NAME,,}"
    ok "$NAME $VERSION runs for the whole server."
}

case $ACTION in
    update) update ;;
    install) install_server ;;
    *) die "unknown action" ;;
esac
