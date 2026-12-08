#!/usr/bin/env bash
# Root-only checks of one running RAST browser session (BROWSER-DESIGN.md
# section 18, task 6): mounts, pasta, the nftables rules, reachability from
# the session's network, the Chrome sandbox, sockets, users, the profile,
# devices, the journal and limits.
#
# Usage:
#   sudo scripts/test-session-netns.sh <session-id>
#   sudo scripts/test-session-netns.sh --teardown <session-id>
#   sudo scripts/test-session-netns.sh --list
#
# Every check prints PASS, FAIL or SKIP (with a reason). The exit status is 1
# when a check failed, 2 for a usage problem or an unknown session, else 0.
#
# The default mode changes nothing on the server. It writes only below its
# own `mktemp -d` (removed on exit) and, for the NoExec check, one small file
# that is deleted again at once inside the session's downloads and cache
# folders. Nothing is read from or written to /etc, the RAST configuration,
# netplan, ssh or cloudflared. For the stream unit's address checks a short
# child process joins the unit's cgroup for the length of one connect.
#
# Find a session id with `--list`, or:
#   systemctl list-units 'rast-session-*'
#
# `--teardown` is the disruptive part, run only on purpose: it stops the
# session through the helper and checks that nothing is left. The checks it
# cannot do by itself are printed at its end (MANUAL lines):
#   - the profile rename race (task 6, item 13): between the helper's check
#     and the unit start, put a second folder (same owner, mode 0700) in the
#     profile's place and confirm the end reason is `profile-changed`;
#   - a start that takes longer than 100 s (slow `systemctl`) still answers,
#     and a stop during a start (the `cancelled` case) leaves no unit, netns
#     or folder;
#   - the large-download disk cap: download past the cap and confirm the
#     session ends with the `disk` reason;
#   - the reboot check: after a reboot an existing profile is still accepted
#     (`trusted.rast.owner` is kept, the marker matches).
#
# Needs: bash, jq, nsenter, nft, ip, ss, findmnt, setpriv, socat, systemctl,
# journalctl, python3. Optional (a check is skipped without it): dig, curl,
# aa-status.

# shellcheck disable=SC2015,SC2016,SC2295
set -euo pipefail

HELPER_SOCK=${RAST_HELPER_SOCK:-/run/rast-terminal/helper.sock}
RUN_DIR=/run/rast-sessions
NETNS_DIR=/run/netns
# The slot's net user pasta runs as (rast-ses-<app>-n<n>), read from the
# net unit in load_session.
PASTA_USER=
PASTA_BIN=/usr/bin/pasta
# Fixed public test targets (the only addresses and names probed besides
# the host's own addresses and the reserved ranges).
PUBLIC_V4_A=1.1.1.1
PUBLIC_V4_B=9.9.9.9
PUBLIC_V6=2606:4700:4700::1111
PUBLIC_NAME=example.com

PASSES=0
FAILS=0
SKIPS=0

pass() { printf 'PASS  %s\n' "$*"; PASSES=$((PASSES + 1)); }
fail() { printf 'FAIL  %s\n' "$*"; FAILS=$((FAILS + 1)); }
skip() { printf 'SKIP  %s\n' "$*"; SKIPS=$((SKIPS + 1)); }
info() { printf '      %s\n' "$*"; }
section() { printf '\n== %s\n' "$*"; }
manual() { printf 'MANUAL  %s\n' "$*"; }

die() {
    printf 'test-session-netns: %s\n' "$*" >&2
    exit 2
}

usage() {
    sed -n '2,12p' "$0" | sed 's/^# \{0,1\}//'
    exit 2
}

# Runs a check; a check that stops early counts as a failure.
run_check() {
    "$@" || fail "$1 stopped early (status $?)"
}

have() { command -v "$1" >/dev/null 2>&1; }

# ------------------------------------------------------------ helper socket

helper() {
    printf '%s\n' "$1" | timeout 40 socat -t 30 - "UNIX-CONNECT:$HELPER_SOCK"
}

helper_status() {
    helper '{"op":"session","action":{"do":"status"}}'
}

# ------------------------------------------------------------ small helpers

sprop() { systemctl show -p "$2" --value "$1" 2>/dev/null || true; }

# The source of the unit's bind whose target is $2 (BindPaths or
# BindReadOnlyPaths, `-` prefix and `:options` suffix removed).
bind_source() {
    local unit=$1 target=$2 prop entry src rest
    for prop in BindPaths BindReadOnlyPaths; do
        for entry in $(sprop "$unit" "$prop"); do
            entry=${entry#-}
            src=${entry%%:*}
            rest=${entry#*:}
            if [[ $rest == "$target" || $rest == "$target":* ]]; then
                printf '%s' "$src"
                return 0
            fi
        done
    done
    return 1
}

proc_field() { # pid field
    awk -v f="$2:" '$1 == f { $1 = ""; sub(/^ /, ""); print; exit }' "/proc/$1/status" 2>/dev/null || true
}

ip2int() {
    local IFS=.
    # shellcheck disable=SC2162
    read -r a b c d <<<"$1"
    printf '%s' $(((a << 24) | (b << 16) | (c << 8) | d))
}

int2ip() {
    printf '%d.%d.%d.%d' $((($1 >> 24) & 255)) $((($1 >> 16) & 255)) $((($1 >> 8) & 255)) $(($1 & 255))
}

# ------------------------------------------------------------ session lookup

load_session() {
    local json entry
    json=$(helper_status) || die "the helper at $HELPER_SOCK did not answer"
    printf '%s' "$json" >"$WORK/status.json"
    jq -e '.ok == true' "$WORK/status.json" >/dev/null 2>&1 || die "the helper's status was not ok"
    entry=$(jq -c --arg id "$SESSION" '.sessions[] | select(.session == $id)' "$WORK/status.json")
    [[ -n $entry ]] || die "no such session: $SESSION (see --list)"
    printf '%s' "$entry" >"$WORK/entry.json"

    APP=$(jq -r '.app' "$WORK/entry.json")
    ACCOUNT=$(jq -r '.user' "$WORK/entry.json")
    STARTED_MS=$(jq -r '.startedAt' "$WORK/entry.json")
    [[ $APP =~ ^[a-z0-9][a-z0-9_-]*$ ]] || die "odd app id in the helper's status"
    [[ $ACCOUNT =~ ^[0-9]+$ ]] || die "odd account id in the helper's status"
    [[ $STARTED_MS =~ ^[0-9]+$ ]] || STARTED_MS=0

    NET_UNIT="rast-session-$SESSION-net.service"
    BROWSER_UNIT="rast-session-$SESSION-browser.service"
    STREAM_UNIT="rast-session-$SESSION-stream.service"
    PACKAGE_USER="rast-app-$APP"
    RS="$RUN_DIR/$APP/$SESSION"
    NETNS="$NETNS_DIR/rast-$SESSION"

    N_PID=$(sprop "$NET_UNIT" MainPID)
    B_PID=$(sprop "$BROWSER_UNIT" MainPID)
    S_PID=$(sprop "$STREAM_UNIT" MainPID)
    BROWSER_USER=$(sprop "$BROWSER_UNIT" User)
    STREAM_USER=$(sprop "$STREAM_UNIT" User)
    PASTA_USER=$(sprop "$NET_UNIT" User)
    [[ -n $PASTA_USER && $PASTA_USER != root ]] || die "the net unit has no User= (an older helper runs pasta as root first)"
    B_UID=$(id -u "$BROWSER_USER" 2>/dev/null || true)
    B_GID=$(id -g "$BROWSER_USER" 2>/dev/null || true)
    S_UID=$(id -u "$STREAM_USER" 2>/dev/null || true)
    S_GID=$(id -g "$STREAM_USER" 2>/dev/null || true)

    PROFILE=$(bind_source "$BROWSER_UNIT" /run/session/profile || true)
    DOWNLOADS=$(bind_source "$BROWSER_UNIT" /run/session/downloads || true)
    DISK_DIR=
    DATA_DIR=
    if [[ -n $DOWNLOADS ]]; then
        DISK_DIR=$(dirname "$DOWNLOADS")
        DATA_DIR=${DISK_DIR%/apps/$APP/sessions/$SESSION}
    fi
}

units_running() {
    local u missing=0
    for u in "$NET_UNIT" "$BROWSER_UNIT" "$STREAM_UNIT"; do
        if [[ $(sprop "$u" ActiveState) != active ]]; then
            fail "unit $u is not active"
            missing=1
        fi
    done
    [[ $missing == 0 && ${N_PID:-0} -gt 1 && ${B_PID:-0} -gt 1 && ${S_PID:-0} -gt 1 ]]
}

# ------------------------------------------------------------ run inside

# As root in the unit's mount namespace.
in_mnt() { local pid=$1; shift; nsenter -t "$pid" -m -- "$@"; }

# As the browser user in the browser unit's mount and network namespaces
# (the unit's own /etc/resolv.conf and /etc/hosts included).
browser_exec() {
    nsenter -t "$B_PID" -m -n -- \
        setpriv --reuid="$B_UID" --regid="$B_GID" --clear-groups -- "$@"
}

# As the browser user in the session's network namespace only.
in_netns() { nsenter --net="$NETNS" "$@"; }

nft_ns() { nsenter --net="$NETNS" nft "$@"; }

# As the stream user, with a short-lived child that joins the stream unit's
# cgroup first, so the unit's IPAddressDeny applies to it.
stream_exec() {
    bash -c 'cg=$1; shift; echo $$ >"$cg/cgroup.procs" || exit 97; exec "$@"' _ "$STREAM_CG" \
        setpriv --reuid="$S_UID" --regid="$S_GID" --clear-groups -- "$@"
}

# Tries one TCP connect with bash's /dev/tcp. $1 is a command prefix word:
# `browser` or `stream`. Prints open, refused (an answer came back from the
# address: a closed port) or blocked (an error or a time-out).
probe() {
    local who=$1 addr=$2 port=$3 t=${4:-3} err rc=0
    local script='exec 3<>"/dev/tcp/$0/$1"'
    if [[ $who == browser ]]; then
        err=$(browser_exec timeout "$t" bash -c "$script" "$addr" "$port" 2>&1 >/dev/null) || rc=$?
    else
        err=$(stream_exec timeout "$t" bash -c "$script" "$addr" "$port" 2>&1 >/dev/null) || rc=$?
    fi
    if [[ $rc == 0 ]]; then
        echo open
    elif [[ $err == *"Connection refused"* ]]; then
        echo refused
    else
        echo blocked
    fi
}

# ------------------------------------------------------------ host facts

# Every host address: "family address prefixlen scope" lines.
host_addresses() {
    ip -j addr 2>/dev/null |
        jq -r '.[].addr_info[]? | "\(.family) \(.local) \(.prefixlen) \(.scope)"' 2>/dev/null || true
}

# A port with a listener on $1 (an address): 8720, 8721 and 22 first, then
# the first few ports the host listens on. Prints nothing when none.
load_listeners() {
    ss -Hltn 2>/dev/null | awk '{ print $4 }' >"$WORK/listen.txt" || true
}

listens_on() { # addr port
    local addr=$1 port=$2
    awk -v a="$addr" -v p="$port" '
        { n = split($0, x, ":"); lp = x[n]; la = substr($0, 1, length($0) - length(lp) - 1)
          gsub(/^\[|\]$/, "", la); sub(/%.*/, "", la)
          if (lp != p) next
          if (la == "*" || la == "0.0.0.0" || la == "::" || la == a) { found = 1 } }
        END { exit found ? 0 : 1 }' "$WORK/listen.txt"
}

port_for() { # addr
    local p
    for p in 8720 8721 22 $(awk -F: '{ print $NF }' "$WORK/listen.txt" | sort -un | head -5); do
        if listens_on "$1" "$p"; then
            printf '%s' "$p"
            return 0
        fi
    done
    return 1
}

# ============================================================ 1: /dev/shm

check_dev_shm() {
    section "1. /dev/shm"
    local role pid line fstype opts mode
    for role in browser stream; do
        if [[ $role == browser ]]; then pid=$B_PID; else pid=$S_PID; fi
        line=$(in_mnt "$pid" findmnt -n -o FSTYPE,OPTIONS -M /dev/shm 2>/dev/null || true)
        if [[ -z $line ]]; then
            fail "$role unit: /dev/shm is not a mount of its own"
            continue
        fi
        fstype=${line%% *}
        opts=${line#* }
        # The kernel leaves tmpfs's default mode (1777) out of the options.
        mode=$(in_mnt "$pid" stat -c %a /dev/shm 2>/dev/null || true)
        if [[ $fstype == tmpfs && $opts == *size=524288k* && $mode == 1777 ]]; then
            pass "$role unit: /dev/shm is a private tmpfs of 512M, mode $mode ($opts)"
        else
            fail "$role unit: /dev/shm is $fstype, mode ${mode:-?}, options $opts (expected tmpfs, size=524288k, mode 1777)"
        fi
    done
    # The host's own /dev/shm is a different, larger one.
    local host
    host=$(findmnt -n -o OPTIONS -M /dev/shm 2>/dev/null || true)
    if [[ -n $host && $host == *size=524288k* ]]; then
        skip "the host's /dev/shm has the same size; privacy cannot be told from the size"
    fi
}

# ============================================================ 2: mounts

# An inaccessible path: a browser-user listing or access fails.
path_inaccessible() { # path
    browser_exec bash -c '
        if [ -d "$1" ]; then ! ls -A -- "$1" >/dev/null 2>&1
        else ! [ -r "$1" ] && ! [ -x "$1" ]; fi' _ "$1" >/dev/null 2>&1
}

check_mounts() {
    section "2. mounts of the browser unit"
    local p inaccessible checked=0 bad=()
    if [[ -n $DATA_DIR && -d $DATA_DIR ]]; then
        if path_inaccessible "$DATA_DIR"; then
            pass "the data folder is inaccessible in the browser unit"
        else
            fail "the data folder is reachable by the browser user in its unit"
        fi
    else
        skip "the data folder could not be read from the unit's binds"
    fi
    # Every InaccessiblePaths entry that exists on the host.
    inaccessible=$(sprop "$BROWSER_UNIT" InaccessiblePaths)
    for p in $inaccessible; do
        p=${p#-}
        [[ -e $p ]] || continue
        checked=$((checked + 1))
        path_inaccessible "$p" || bad+=("$p")
    done
    if ((checked == 0)); then
        skip "no InaccessiblePaths entry exists on this host"
    elif ((${#bad[@]} == 0)); then
        pass "all $checked existing InaccessiblePaths entries are closed to the browser user"
    else
        fail "reachable in the browser unit: ${bad[*]}"
    fi

    # /run: a private tmpfs with only the session's binds below it.
    local run_line extra=() target fstype
    run_line=$(in_mnt "$B_PID" findmnt -n -o FSTYPE,OPTIONS -M /run 2>/dev/null || true)
    if [[ ${run_line%% *} == tmpfs ]]; then
        pass "/run is a private tmpfs in the browser unit (${run_line#* })"
    else
        fail "/run in the browser unit is not a tmpfs of its own ($run_line)"
    fi
    # Besides /run/session: /etc/resolv.conf's link target, when it is one
    # (the unit's resolv.conf bind lands there, read-only), and /run/user, an
    # empty read-only tmpfs from ProtectHome=tmpfs.
    local resolv_target source opts
    resolv_target=$(in_mnt "$B_PID" readlink -f /etc/resolv.conf 2>/dev/null || true)
    while read -r target fstype source opts; do
        [[ -z $target || $target == /run ]] && continue
        [[ $target == /run/session || $target == /run/session/* ]] && continue
        if [[ $target == "$resolv_target" && $source == *"[/rast-sessions/$APP/$SESSION/config/resolv.conf]" && $opts == ro,* ]]; then
            info "/run: $target is the session's resolv.conf, read-only (/etc/resolv.conf links there)"
            continue
        fi
        if [[ $target == /run/user && $fstype == tmpfs && $opts == ro,* && -z $(in_mnt "$B_PID" ls -A /run/user 2>/dev/null) ]]; then
            info "/run: /run/user is an empty read-only tmpfs (ProtectHome=tmpfs)"
            continue
        fi
        extra+=("$target($fstype $source $opts)")
    done < <(in_mnt "$B_PID" findmnt -n -l -R -o TARGET,FSTYPE,SOURCE,OPTIONS /run 2>/dev/null || true)
    if ((${#extra[@]} == 0)); then
        pass "below /run: the session's binds, its resolv.conf and an empty /run/user only"
    else
        fail "other mounts below /run: ${extra[*]}"
    fi
    local entries entry odd=()
    entries=$(in_mnt "$B_PID" ls -A /run 2>/dev/null | tr '\n' ' ' || true)
    for entry in $entries; do
        case $entry in
            session | user) ;;
            systemd)
                # Only the folders up to resolv.conf's link target.
                [[ $(in_mnt "$B_PID" find /run/systemd -mindepth 1 2>/dev/null | tr '\n' ' ') == "/run/systemd/resolve /run/systemd/resolve/stub-resolv.conf " && $resolv_target == /run/systemd/resolve/stub-resolv.conf ]] || odd+=("systemd")
                ;;
            *) odd+=("$entry") ;;
        esac
    done
    if [[ " $entries" == *" session "* && ${#odd[@]} == 0 ]]; then
        pass "/run holds 'session' and only what the two mounts above need (${entries% })"
    else
        fail "/run in the browser unit holds: ${entries:-nothing}(unexpected: ${odd[*]:-none}; 'session' must be there)"
    fi

    # noexec: from the mount options, then by running a copy of /bin/true.
    local d opts
    for d in downloads uploads cache; do
        opts=$(in_mnt "$B_PID" findmnt -n -o OPTIONS -M "/run/session/$d" 2>/dev/null || true)
        if [[ -z $opts ]]; then
            fail "/run/session/$d is not a mount in the browser unit"
        elif [[ ,$opts, == *,noexec,* ]]; then
            pass "/run/session/$d is noexec ($opts)"
        else
            fail "/run/session/$d is not noexec ($opts)"
        fi
    done
    [[ ,$(in_mnt "$B_PID" findmnt -n -o OPTIONS -M /run/session/uploads 2>/dev/null || true), == *,ro,* ]] ||
        fail "/run/session/uploads is not read-only"
    local out
    for d in downloads cache; do
        out=$(browser_exec bash -c '
            f="$1/.rast-noexec-check"
            /bin/true || { echo CONTROL; exit 0; }
            cp /bin/true "$f" 2>/dev/null || { echo COPYFAIL; exit 0; }
            chmod 0755 "$f" 2>/dev/null
            "$f" >/dev/null 2>&1
            rc=$?
            rm -f -- "$f"
            echo "RC=$rc"' _ "/run/session/$d" 2>/dev/null || true)
        case $out in
            RC=126) pass "running a copied /bin/true from /run/session/$d fails (permission denied)" ;;
            RC=0) fail "a copied /bin/true ran from /run/session/$d" ;;
            COPYFAIL) skip "/run/session/$d: the browser user could not copy a file there" ;;
            CONTROL) skip "/run/session/$d: /bin/true does not run as the browser user in the unit" ;;
            *) fail "/run/session/$d: unexpected result '$out'" ;;
        esac
    done
}

# ============================================================ 3: pasta

has_pair() { # array name, flag, value
    local -n arr=$1
    local i
    for ((i = 0; i + 1 < ${#arr[@]}; i++)); do
        [[ ${arr[i]} == "$2" && ${arr[i + 1]} == "$3" ]] && return 0
    done
    return 1
}

has_word() { # array name, word
    local -n arr=$1
    local w
    for w in "${arr[@]}"; do [[ $w == "$2" ]] && return 0; done
    return 1
}

check_pasta() {
    section "3. pasta"
    local owner ids want_ids capeff capprm capbnd capamb nnp args=() flag missing=()
    owner=$(stat -c %U "/proc/$N_PID" 2>/dev/null || true)
    if [[ $owner == "$PASTA_USER" ]]; then
        pass "pasta (pid $N_PID) runs as $PASTA_USER"
    else
        fail "the net unit's main process runs as '$owner' (expected $PASTA_USER)"
    fi
    # Every uid and gid is the user's, with no supplementary group besides its
    # own primary one (systemd's initgroups lists that).
    want_ids="$(id -u "$PASTA_USER") $(id -g "$PASTA_USER")"
    ids="$(proc_field "$N_PID" Uid | awk '{print $1, $2, $3, $4}') / $(proc_field "$N_PID" Gid | awk '{print $1, $2, $3, $4}') / [$(proc_field "$N_PID" Groups | xargs)]"
    read -r -a want <<<"$want_ids"
    local same="${want[0]} ${want[0]} ${want[0]} ${want[0]} / ${want[1]} ${want[1]} ${want[1]} ${want[1]}"
    if [[ $ids == "$same / []" || $ids == "$same / [${want[1]}]" ]]; then
        pass "pasta's uids and gids are all $PASTA_USER's, no other group ($ids)"
    else
        fail "pasta's ids are '$ids' (expected ${want[0]} x4 / ${want[1]} x4 / [] or [${want[1]}])"
    fi
    # The unit gives pasta CAP_SYS_ADMIN (to join the netns) and CAP_NET_ADMIN
    # (to make the tap) and nothing else; pasta drops CAP_NET_ADMIN once set
    # up and may keep CAP_SYS_ADMIN, under its seccomp filter and AppArmor.
    capeff=$(proc_field "$N_PID" CapEff)
    capprm=$(proc_field "$N_PID" CapPrm)
    capbnd=$(proc_field "$N_PID" CapBnd)
    capamb=$(proc_field "$N_PID" CapAmb)
    nnp=$(proc_field "$N_PID" NoNewPrivs)
    if [[ $capeff =~ ^[0-9a-f]+$ && $capprm =~ ^[0-9a-f]+$ ]] &&
        (( ((16#$capeff | 16#$capprm) & ~0x200000) == 0 )); then
        pass "pasta holds at most CAP_SYS_ADMIN (CapEff $capeff, CapPrm $capprm), CAP_NET_ADMIN dropped"
    else
        fail "pasta's capabilities are CapEff '$capeff' CapPrm '$capprm' (expected at most CAP_SYS_ADMIN, 0000000000200000)"
    fi
    if [[ $capbnd =~ ^[0-9a-f]+$ ]] && (( (16#$capbnd & ~0x201000) == 0 )) && [[ $capamb =~ ^0+$ && $nnp == 1 ]]; then
        pass "pasta's bounding set is within CAP_SYS_ADMIN CAP_NET_ADMIN (CapBnd $capbnd), no ambient capability left, NoNewPrivs 1"
    else
        fail "pasta's CapBnd '$capbnd', CapAmb '$capamb', NoNewPrivs '$nnp' (expected within 0000000000201000, 0, 1)"
    fi
    # Its user namespace is the host's (the netns is root's, so pasta cannot
    # change the session's nftables rules without CAP_NET_ADMIN).
    if [[ $(readlink "/proc/$N_PID/ns/user") == "$(readlink /proc/1/ns/user)" ]]; then
        pass "pasta runs in the host's user namespace, so its capabilities are only the ones above"
    else
        fail "pasta runs in user namespace $(readlink "/proc/$N_PID/ns/user") (expected the host's)"
    fi
    mapfile -d '' args <"/proc/$N_PID/cmdline" || true
    if [[ ${args[0]:-} != "$PASTA_BIN" ]]; then
        fail "the net unit's program is '${args[0]:-}' (expected $PASTA_BIN)"
    fi
    local flagbad=0
    for flag in -t -u -T -U --map-host-loopback --map-guest-addr; do
        has_pair args "$flag" none || { flagbad=1; missing+=("$flag none"); }
    done
    for flag in --config-net --no-netns-quit --foreground --quiet --no-dhcp --no-dhcpv6 --no-ra; do
        has_word args "$flag" || { flagbad=1; missing+=("$flag"); }
    done
    # The unit already runs pasta as its user; passt-mode options refuse.
    for flag in --runas --no-dhcp-dns --no-dhcp-search; do
        has_word args "$flag" && { flagbad=1; missing+=("no $flag"); }
    done
    if ((flagbad == 0)); then
        pass "pasta's command line has the flags of section 18.6 (-t none -u none -T none -U none --map-host-loopback none --map-guest-addr none ...)"
    else
        fail "pasta's command line lacks: ${missing[*]}"
    fi
    # The installed pasta knows each flag.
    local help unknown=()
    help=$("$PASTA_BIN" --help 2>&1 || true)
    for flag in --config-net --netns --no-netns-quit --foreground --quiet --ns-ifname \
        --map-host-loopback --map-guest-addr --no-dhcp --no-dhcpv6 --no-ra; do
        [[ $help == *"$flag"* ]] || unknown+=("$flag")
    done
    if ((${#unknown[@]} == 0)); then
        pass "the installed pasta lists every flag in its --help"
    else
        fail "the installed pasta's --help lacks: ${unknown[*]}"
    fi
    # AppArmor.
    local profiles=/sys/kernel/security/apparmor/profiles current
    if [[ -r $profiles ]] && grep -q '^pasta' "$profiles"; then
        current=$(cat "/proc/$N_PID/attr/current" 2>/dev/null || true)
        if [[ $current == pasta*"(enforce)"* ]]; then
            pass "pasta is confined by AppArmor ($current)"
        else
            fail "an AppArmor profile for pasta is loaded but the process runs as '$current'"
        fi
    else
        skip "no AppArmor profile for pasta is loaded"
    fi
}

# ============================================================ 4: nftables

# The fixed ranges of section 18.6 (with Gate A's widening): label, first, last.
FIXED_V4=(
    "127.0.0.0/8 127.0.0.0 127.255.255.255"
    "0.0.0.0/8 0.0.0.0 0.255.255.255"
    "10.0.0.0/8 10.0.0.0 10.255.255.255"
    "100.64.0.0/10 100.64.0.0 100.127.255.255"
    "172.16.0.0/12 172.16.0.0 172.31.255.255"
    "192.168.0.0/16 192.168.0.0 192.168.255.255"
    "169.254.0.0/16 169.254.0.0 169.254.255.255"
    "224.0.0.0/4 224.0.0.0 239.255.255.255"
    "255.255.255.255 255.255.255.255 255.255.255.255"
    "198.18.0.0/15 198.18.0.0 198.19.255.255"
    "240.0.0.0/4 240.0.0.0 255.255.255.255"
    "192.0.0.0/24 192.0.0.0 192.0.0.255"
)
FIXED_V6=(
    "::1 ::1 ::1"
    "::/128 :: ::"
    "fc00::/7 fc00:: fdff:ffff:ffff:ffff:ffff:ffff:ffff:ffff"
    "fe80::/10 fe80:: febf:ffff:ffff:ffff:ffff:ffff:ffff:ffff"
    "fec0::/10 fec0:: feff:ffff:ffff:ffff:ffff:ffff:ffff:ffff"
    "ff00::/8 ff00:: ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff"
    "::ffff:0:0/96 ::ffff:0:0 ::ffff:ffff:ffff"
    "64:ff9b::/96 64:ff9b:: 64:ff9b::ffff:ffff"
    "64:ff9b:1::/48 64:ff9b:1:: 64:ff9b:1:ffff:ffff:ffff:ffff:ffff"
    "2002::/16 2002:: 2002:ffff:ffff:ffff:ffff:ffff:ffff:ffff"
)

# Whether the set (deny4 or deny6) of the session's table holds the address.
covers() { # set addr
    nft_ns get element inet rast "$1" "{ $2 }" >/dev/null 2>&1
}

check_nft() {
    section "4. nftables ruleset in the session's network namespace"
    local json=$WORK/ruleset.json
    if ! nft_ns -j list table inet rast >"$json" 2>"$WORK/nft.err"; then
        fail "table inet rast is not loaded in $NETNS"
        return 0
    fi
    pass "table inet rast is loaded in $NETNS"
    local n4 n6
    n4=$(jq '[.nftables[] | select(.set.name == "deny4") | .set.elem[]?] | length' "$json")
    n6=$(jq '[.nftables[] | select(.set.name == "deny6") | .set.elem[]?] | length' "$json")
    info "deny4 holds $n4 elements, deny6 holds $n6"
    if jq -e '[.nftables[] | select(.chain.name == "input") | .chain] | .[0] | .hook == "input" and .policy == "drop"' "$json" >/dev/null &&
        jq -e '[.nftables[] | select(.chain.name == "output") | .chain] | .[0] | .hook == "output"' "$json" >/dev/null &&
        [[ $(jq '[.nftables[] | select(.rule) | .rule.expr[]? | select(.reject)] | length' "$json") -ge 2 ]]; then
        pass "input chain drops by default, output chain rejects toward the deny sets"
    else
        fail "the chains do not match section 18.6 (input policy drop, output reject rules)"
    fi

    # The fixed ranges, first and last address of each.
    local entry label first last bad=() n=0
    for entry in "${FIXED_V4[@]}"; do
        read -r label first last <<<"$entry"
        n=$((n + 1))
        { covers deny4 "$first" && covers deny4 "$last"; } || bad+=("$label")
    done
    for entry in "${FIXED_V6[@]}"; do
        read -r label first last <<<"$entry"
        n=$((n + 1))
        { covers deny6 "$first" && covers deny6 "$last"; } || bad+=("$label")
    done
    if ((${#bad[@]} == 0)); then
        pass "the deny sets cover all $n fixed ranges (both ends of each)"
    else
        fail "not fully covered by the deny sets: ${bad[*]}"
    fi

    # This host's addresses (with the on-link prefix for IPv4 /16../32).
    local fam addr plen scope set net mask count=0 hbad=()
    while read -r fam addr plen scope; do
        [[ -n $addr ]] || continue
        count=$((count + 1))
        if [[ $fam == inet ]]; then
            covers deny4 "$addr" || hbad+=("$addr")
            if ((plen >= 16 && plen < 32)); then
                mask=$(((0xFFFFFFFF << (32 - plen)) & 0xFFFFFFFF))
                net=$(($(ip2int "$addr") & mask))
                covers deny4 "$(int2ip "$net")" || hbad+=("network of $addr/$plen")
                covers deny4 "$(int2ip $((net | (~mask & 0xFFFFFFFF))))" || hbad+=("end of $addr/$plen")
            fi
        else
            covers deny6 "$addr" || hbad+=("$addr")
        fi
    done < <(host_addresses)
    if ((count == 0)); then
        fail "no host address could be read (ip -j addr)"
    elif ((${#hbad[@]} == 0)); then
        pass "all $count host addresses (and IPv4 on-link prefixes) are in the deny sets"
    else
        fail "host addresses missing from the deny sets: ${hbad[*]}"
    fi

    # Non-default routes (destinations of /8 or longer for IPv4, /16 for IPv6).
    local dst len rbad=() rcount=0 fam_flag
    for fam_flag in 4 6; do
        while read -r dst; do
            [[ -n $dst && $dst != default ]] || continue
            addr=${dst%%/*}
            if [[ $dst == */* ]]; then len=${dst##*/}; elif [[ $fam_flag == 4 ]]; then len=32; else len=128; fi
            if [[ $fam_flag == 4 ]]; then
                ((len >= 8)) || continue
                set=deny4
            else
                ((len >= 16)) || continue
                set=deny6
            fi
            rcount=$((rcount + 1))
            covers "$set" "$addr" || rbad+=("$dst")
        done < <(ip -j -"$fam_flag" route show table all 2>/dev/null | jq -r '.[].dst // empty' 2>/dev/null | sort -u || true)
    done
    if ((${#rbad[@]} == 0)); then
        pass "the destinations of $rcount host routes are in the deny sets"
    else
        fail "route destinations missing from the deny sets (a route added after the start is added within 10 s): ${rbad[*]}"
    fi

    # The public resolvers stay open.
    if covers deny4 "$PUBLIC_V4_A" || covers deny4 "$PUBLIC_V4_B"; then
        fail "a public test resolver address is in deny4 (a host route may name it)"
    else
        pass "the public test resolvers $PUBLIC_V4_A and $PUBLIC_V4_B are outside deny4"
    fi

    # Walls 2 and 3: IPAddressDeny of the browser and net units.
    local u text
    for u in "$NET_UNIT" "$BROWSER_UNIT"; do
        text=$(sprop "$u" IPAddressDeny | tr ' ' '\n')
        if grep -qx '127.0.0.0/8' <<<"$text" && grep -qx 'fc00::/7' <<<"$text"; then
            pass "$u: IPAddressDeny holds the fixed ranges ($(grep -c . <<<"$text") entries)"
        else
            fail "$u: IPAddressDeny lacks the fixed ranges"
        fi
    done
}

# ============================================================ 5: reachability

expect_blocked() { # who label addr port
    local r
    r=$(probe "$1" "$3" "$4" 3)
    if [[ $r == blocked ]]; then
        pass "$1: $2 is denied"
    else
        fail "$1: $2 answered ($r)"
    fi
}

check_reachability_browser() {
    section "5a. reachability from the browser unit's network (as the browser user)"
    expect_blocked browser "127.0.0.1:8720 (RAST)" 127.0.0.1 8720
    expect_blocked browser "127.0.0.1:8721" 127.0.0.1 8721
    local fam addr plen scope port
    while read -r fam addr plen scope; do
        [[ -n $addr ]] || continue
        port=$(port_for "$addr" || true)
        port=${port:-22}
        if [[ $scope == link && $fam == inet6 ]]; then
            expect_blocked browser "host address $addr%tap0 port $port" "$addr%tap0" "$port"
        else
            expect_blocked browser "host address $addr port $port" "$addr" "$port"
        fi
    done < <(host_addresses)
    expect_blocked browser "169.254.169.254:80 (cloud metadata)" 169.254.169.254 80
    expect_blocked browser "172.17.0.1:80" 172.17.0.1 80
    expect_blocked browser "192.168.1.1:80" 192.168.1.1 80
    expect_blocked browser "100.100.100.100:80" 100.100.100.100 80
    expect_blocked browser "[::1]:8720" ::1 8720
    expect_blocked browser "[fe80::1%tap0]:80 (link-local)" fe80::1%tap0 80

    # What must work.
    local r name
    if have dig; then
        for name in "$PUBLIC_V4_A" "$PUBLIC_V4_B"; do
            r=$(browser_exec dig "@$name" +time=3 +tries=1 +short A "$PUBLIC_NAME" 2>/dev/null | head -1 || true)
            if [[ $r =~ ^[0-9.]+$ ]]; then
                pass "DNS through $name answers"
            else
                fail "DNS through $name did not answer"
            fi
        done
    else
        skip "dig is not installed; DNS through $PUBLIC_V4_A and $PUBLIC_V4_B not tried"
    fi
    r=$(browser_exec getent hosts "$PUBLIC_NAME" 2>/dev/null | head -1 || true)
    if [[ -n $r ]]; then
        pass "the unit's own resolver settings resolve $PUBLIC_NAME"
    else
        fail "the unit's resolver settings did not resolve $PUBLIC_NAME"
    fi
    for name in "$PUBLIC_V4_A" "$PUBLIC_V4_B"; do
        r=$(probe browser "$name" 443 5)
        [[ $r == open ]] && pass "TCP 443 to $name works" || fail "TCP 443 to $name: $r"
    done
    if have curl; then
        local code
        code=$(browser_exec curl -m 8 -sS -o /dev/null -w '%{http_code}' "https://$PUBLIC_NAME/" 2>/dev/null || true)
        if [[ $code =~ ^[1-5][0-9][0-9]$ ]]; then
            pass "HTTPS to $PUBLIC_NAME works (status $code)"
        else
            fail "HTTPS to $PUBLIC_NAME failed"
        fi
    else
        skip "curl is not installed; HTTPS to $PUBLIC_NAME not tried"
    fi
    if ip -j -6 addr show scope global 2>/dev/null | jq -e '[.[].addr_info[]? | select(.local | test("^[23]"))] | length > 0' >/dev/null 2>&1; then
        r=$(probe browser "$PUBLIC_V6" 443 5)
        [[ $r == open ]] && pass "IPv6 TCP 443 to $PUBLIC_V6 works" || fail "IPv6 TCP 443 to $PUBLIC_V6: $r"
    else
        skip "the host has no public IPv6 address"
    fi
}

check_reachability_stream() {
    section "5b. reachability from the stream unit's network (host network, IPAddressDeny)"
    if [[ ! -e /sys/fs/cgroup/cgroup.controllers ]]; then
        skip "no cgroup v2 at /sys/fs/cgroup"
        return 0
    fi
    STREAM_CG=/sys/fs/cgroup$(sprop "$STREAM_UNIT" ControlGroup)
    if [[ ! -w $STREAM_CG/cgroup.procs ]]; then
        skip "the stream unit's cgroup ($STREAM_CG) cannot be joined"
        return 0
    fi
    local rc=0
    stream_exec bash -c 'grep -q "$0" /proc/self/cgroup' "$STREAM_UNIT" 2>/dev/null || rc=$?
    if [[ $rc != 0 ]]; then
        skip "a test process could not join the stream unit's cgroup (status $rc)"
        return 0
    fi
    local fam addr plen scope port r
    r=$(probe stream "$PUBLIC_V4_A" 443 5)
    if [[ $r == open ]]; then
        pass "stream: TCP 443 to $PUBLIC_V4_A works"
    else
        fail "stream: TCP 443 to $PUBLIC_V4_A: $r"
    fi
    if port=$(port_for 127.0.0.1); then
        expect_blocked stream "127.0.0.1:$port" 127.0.0.1 "$port"
    else
        skip "stream: nothing listens on the host's loopback to probe"
    fi
    while read -r fam addr plen scope; do
        [[ -n $addr && $scope != host ]] || continue
        if port=$(port_for "$addr"); then
            [[ $scope == link ]] && continue
            expect_blocked stream "host address $addr port $port" "$addr" "$port"
        else
            skip "stream: no listener on $addr to tell denial from a closed port"
        fi
    done < <(host_addresses)
}

# ============================================================ 6: Chrome sandbox

unit_pids() { # unit
    local cg
    cg=/sys/fs/cgroup$(sprop "$1" ControlGroup)
    find "$cg" -name cgroup.procs -exec cat {} + 2>/dev/null | sort -un || true
}

check_chrome_sandbox() {
    section "6. Chrome sandbox"
    local pid cmd forbidden=() renderers=() seen=0
    local main_userns main_filters flags_re='--(no-sandbox|disable-setuid-sandbox|disable-namespace-sandbox|disable-seccomp-filter-sandbox|disable-gpu-sandbox|no-zygote|single-process)([= ]|$)'
    main_userns=$(readlink "/proc/$B_PID/ns/user" 2>/dev/null || true)
    main_filters=$(proc_field "$B_PID" Seccomp_filters)
    for pid in $(unit_pids "$BROWSER_UNIT"); do
        [[ -r /proc/$pid/cmdline ]] || continue
        seen=$((seen + 1))
        cmd=$(tr '\0' ' ' <"/proc/$pid/cmdline" 2>/dev/null || true)
        [[ $cmd =~ $flags_re ]] && forbidden+=("$pid")
        [[ $cmd == *"--type=renderer"* ]] && renderers+=("$pid")
    done
    if ((seen == 0)); then
        fail "no process of the browser unit could be read"
        return 0
    fi
    if ((${#forbidden[@]} == 0)); then
        pass "no sandbox-disabling flag in the command line of any of the $seen processes"
    else
        fail "sandbox-disabling flags in processes: ${forbidden[*]}"
    fi
    if ((${#renderers[@]} == 0)); then
        skip "no renderer process yet (open a page in the session and run again)"
        return 0
    fi
    local userns filters seccomp nnp bad=() ok=0 nspid
    for pid in "${renderers[@]}"; do
        userns=$(readlink "/proc/$pid/ns/user" 2>/dev/null || true)
        seccomp=$(proc_field "$pid" Seccomp)
        nnp=$(proc_field "$pid" NoNewPrivs)
        filters=$(proc_field "$pid" Seccomp_filters)
        nspid=$(proc_field "$pid" NSpid)
        if [[ -z $userns || $userns == "$main_userns" ]]; then
            bad+=("$pid: same user namespace as the browser program")
        elif [[ $seccomp != 2 || $nnp != 1 ]]; then
            bad+=("$pid: Seccomp=$seccomp NoNewPrivs=$nnp")
        elif [[ -n $filters && -n $main_filters ]] && ((filters <= main_filters)); then
            bad+=("$pid: $filters seccomp filters, not more than the program's $main_filters")
        else
            ok=$((ok + 1))
            info "renderer $pid: own user namespace, Seccomp 2, NoNewPrivs 1, filters ${filters:-n/a} (program ${main_filters:-n/a}), NSpid ${nspid//$'\t'/ }"
        fi
    done
    if ((${#bad[@]} == 0)); then
        pass "all $ok renderers sit in their own user namespace with more seccomp filters than the program"
    else
        fail "renderer sandbox problems: ${bad[*]}"
    fi
    if [[ -z $filters || -z $main_filters ]]; then
        skip "this kernel does not print Seccomp_filters; the filter count was not compared"
    fi
}

# ============================================================ 7: sockets

check_sockets() {
    section "7. sockets"
    local cdp="$RS/cdp/cdp.sock" stream="$RS/stream/stream.sock" mode own
    mode=$(stat -c %a "$cdp" 2>/dev/null || true)
    [[ $mode == 660 ]] && pass "cdp.sock is mode 0660" || fail "cdp.sock mode is '$mode' (expected 660)"
    mode=$(stat -c %a "$RS/cdp" 2>/dev/null || true)
    [[ $mode == 2750 ]] && pass "the cdp folder is mode 2750" || fail "the cdp folder mode is '$mode' (expected 2750)"
    own=$(stat -c %U:%G "$RS/cdp" 2>/dev/null || true)
    [[ $own == "$BROWSER_USER:$PACKAGE_USER" ]] &&
        pass "the cdp folder belongs to $own" || fail "the cdp folder belongs to '$own' (expected $BROWSER_USER:$PACKAGE_USER)"
    mode=$(stat -c %a "$stream" 2>/dev/null || true)
    [[ $mode == 660 ]] && pass "stream.sock is mode 0660" || fail "stream.sock mode is '$mode' (expected 660)"
    mode=$(stat -c %a "$RS/stream" 2>/dev/null || true)
    [[ $mode == 2750 ]] && pass "the stream folder is mode 2750" || fail "the stream folder mode is '$mode' (expected 2750)"

    # A uid other than the package user is refused.
    local rc=0
    setpriv --reuid=nobody --regid=nogroup --clear-groups timeout 3 socat -u "UNIX-CONNECT:$cdp" - </dev/null >/dev/null 2>&1 || rc=$?
    [[ $rc != 0 && $rc != 124 ]] && pass "cdp.sock refuses a connect as nobody" || fail "cdp.sock accepted a connect as nobody (status $rc)"
    rc=0
    setpriv --reuid=nobody --regid=nogroup --clear-groups timeout 3 socat -u "UNIX-CONNECT:$stream" - </dev/null >/dev/null 2>&1 || rc=$?
    [[ $rc != 0 && $rc != 124 ]] && pass "stream.sock refuses a connect as nobody" || fail "stream.sock accepted a connect as nobody (status $rc)"
    # Root reaches the socket through the file mode; the relay itself closes
    # a peer whose uid is not the package's.
    rc=0
    timeout 3 socat -u "UNIX-CONNECT:$cdp" - </dev/null >/dev/null 2>&1 || rc=$?
    if [[ $rc == 0 || $rc == 1 ]]; then
        pass "the CDP relay closes a connection from a peer that is not the package user"
    elif [[ $rc == 124 ]]; then
        fail "the CDP relay held a root connection open for 3 s (busy with the package's client, or accepting strangers; run again with no client attached)"
    else
        fail "unexpected status $rc connecting to cdp.sock as root"
    fi
}

# ============================================================ 8: abstract sockets

check_abstract() {
    section "8. abstract sockets"
    if ! have ss; then
        skip "ss is not installed"
        return 0
    fi
    nsenter -t "$B_PID" -n -- ss -xlnH 2>/dev/null >"$WORK/ss-session.txt" || true
    ss -xlnH 2>/dev/null >"$WORK/ss-host.txt" || true
    local abstract inode shared=() count=0 x_seen=no x_visible=no
    while read -r _ _ _ _ local_addr inode _; do
        [[ $local_addr == @* ]] || continue
        count=$((count + 1))
        [[ $local_addr == @/tmp/.X11-unix/* ]] && x_seen=yes
        if awk -v i="$inode" '$6 == i { f = 1 } END { exit f ? 0 : 1 }' "$WORK/ss-host.txt"; then
            shared+=("$local_addr")
            [[ $local_addr == @/tmp/.X11-unix/* ]] && x_visible=yes
        fi
    done <"$WORK/ss-session.txt"
    abstract=$count
    info "abstract listening sockets in the session's netns: $abstract (X socket among them: $x_seen)"
    if ((${#shared[@]} == 0)); then
        pass "no abstract socket of the session's netns appears in the host netns"
    else
        fail "abstract sockets visible from the host netns: ${shared[*]}"
    fi
    if [[ $x_seen == yes && $x_visible == no ]]; then
        pass "the X socket is listed in the session's netns and not in the host's"
    elif [[ $x_seen == no ]]; then
        skip "Xvfb listens on no abstract socket in this session; nothing to hide"
    fi
}

# ============================================================ 9: users

check_users() {
    section "9. users and groups"
    local name comment shell groups
    comment=$(getent passwd "$BROWSER_USER" | cut -d: -f5)
    if [[ $comment =~ ^RAST\ $APP\ browser\ of\ account\ $ACCOUNT\ created\ ([0-9]+)$ ]]; then
        BROWSER_STAMP=${BASH_REMATCH[1]}
        pass "$BROWSER_USER exists with the marker comment for account $ACCOUNT"
    else
        BROWSER_STAMP=
        fail "$BROWSER_USER has the comment '$comment'"
    fi
    local slot=
    comment=$(getent passwd "$STREAM_USER" | cut -d: -f5)
    if [[ $comment =~ ^RAST\ $APP\ stream\ slot\ ([0-9]+)$ ]]; then
        slot=${BASH_REMATCH[1]}
        pass "$STREAM_USER exists with the marker comment ($comment)"
    else
        fail "$STREAM_USER has the comment '$comment'"
    fi
    comment=$(getent passwd "$PASTA_USER" | cut -d: -f5)
    if [[ -n $slot && $comment == "RAST $APP session network slot $slot" ]]; then
        pass "$PASTA_USER exists with the marker comment of the same slot ($comment)"
    else
        fail "$PASTA_USER has the comment '$comment' (expected 'RAST $APP session network slot ${slot:-?}')"
    fi
    # No other running session's pasta shares this session's net user.
    local unit other shared=()
    while read -r unit _; do
        [[ $unit == rast-session-*-net.service && $unit != "$NET_UNIT" ]] || continue
        other=$(sprop "$unit" User)
        [[ $other == "$PASTA_USER" ]] && shared+=("$unit")
    done < <(systemctl list-units --plain --no-legend --state=active 'rast-session-*-net.service' 2>/dev/null)
    if ((${#shared[@]} == 0)); then
        pass "no other running session's pasta runs as $PASTA_USER"
    else
        fail "${shared[*]} also run pasta as $PASTA_USER"
    fi
    for name in "$BROWSER_USER" "$STREAM_USER" "$PASTA_USER"; do
        shell=$(getent passwd "$name" | cut -d: -f7)
        [[ $shell == */nologin || $shell == */false ]] ||
            fail "$name has a login shell ($shell)"
        groups=$(id -nG "$name" 2>/dev/null || true)
        if [[ $groups == "$name" ]]; then
            pass "$name belongs to its own group only"
        else
            fail "$name belongs to: $groups (expected only $name)"
        fi
    done
    # SupplementaryGroups of each unit, and the groups the processes carry.
    local u sg dev pid_groups
    for u in "$NET_UNIT" "$BROWSER_UNIT" "$STREAM_UNIT"; do
        sg=$(sprop "$u" SupplementaryGroups)
        info "$u SupplementaryGroups: ${sg:-(none)}"
    done
    [[ -z $(sprop "$BROWSER_UNIT" SupplementaryGroups) ]] &&
        pass "the browser unit has no SupplementaryGroups" || fail "the browser unit has SupplementaryGroups"
    sg=$(sprop "$STREAM_UNIT" SupplementaryGroups)
    dev=$(sprop "$STREAM_UNIT" DeviceAllow)
    if [[ -z $sg ]]; then
        pass "the stream unit has no SupplementaryGroups (software lease)"
    elif [[ -n $dev ]]; then
        pass "the stream unit has SupplementaryGroups ($sg) with leased devices"
    else
        fail "the stream unit has SupplementaryGroups ($sg) but no leased device"
    fi
    pid_groups=$(proc_field "$B_PID" Groups)
    if [[ ${pid_groups// /} == "$B_GID" ]]; then
        pass "the browser program carries only its own group ($pid_groups)"
    else
        fail "the browser program carries groups: $pid_groups"
    fi
}

# ============================================================ 10: profile

check_profile() {
    section "10. profile"
    if [[ -z $PROFILE || ! -d $PROFILE ]]; then
        skip "the profile folder could not be read from the browser unit's binds"
        return 0
    fi
    local st marker stamp token owner xattr rc out
    st=$(stat -c '%a %U' "$PROFILE")
    if [[ $st == "700 $BROWSER_USER" ]]; then
        pass "the profile is mode 0700, owned by $BROWSER_USER"
    else
        fail "the profile is '$st' (expected 700 $BROWSER_USER)"
    fi
    marker="$(dirname "$PROFILE")/profile.owner"
    if [[ ! -f $marker ]]; then
        fail "profile.owner is missing beside the profile"
        return 0
    fi
    st=$(stat -c '%u %a' "$marker")
    read -r stamp token <"$marker" || true
    if [[ ${st%% *} == 0 && $(stat -c %a "$marker") =~ ^[0-7][0-5][0-5]$ && $stamp =~ ^[0-9]+$ ]]; then
        pass "profile.owner is root-owned (mode ${st#* }) and holds a stamp"
    else
        fail "profile.owner: owner/mode '$st', stamp '$stamp'"
    fi
    if [[ -n ${BROWSER_STAMP:-} && $stamp == "$BROWSER_STAMP" ]]; then
        pass "the marker's stamp equals the browser user's"
    else
        fail "the marker's stamp '$stamp' differs from the browser user's '${BROWSER_STAMP:-?}'"
    fi
    if [[ $token =~ ^[0-9a-f]{32}$ ]]; then
        pass "profile.owner holds a 128-bit token"
    elif [[ $token == ino:* ]]; then
        skip "this file system keeps no trusted attributes; the marker holds '$token'"
        return 0
    else
        fail "profile.owner holds no token in the expected form"
        return 0
    fi
    # Read with Python's os.getxattr, which every host with python3 has.
    local read_owner='import os, sys; sys.stdout.write(os.getxattr(sys.argv[1], "trusted.rast.owner", follow_symlinks=False).decode())'
    if ! have python3; then
        skip "python3 is not installed; trusted.rast.owner not read"
    else
        xattr=$(python3 -I -c "$read_owner" "$PROFILE" 2>/dev/null || true)
        if [[ $xattr == "$token" ]]; then
            pass "trusted.rast.owner equals the marker's token"
        else
            fail "trusted.rast.owner does not equal the marker's token"
        fi
        for owner in "$B_UID:$B_GID" "65534:65534"; do
            rc=0
            out=$(setpriv --reuid="${owner%%:*}" --regid="${owner##*:}" --clear-groups python3 -I -c "$read_owner" "$PROFILE" 2>/dev/null) || rc=$?
            if [[ $rc != 0 || -z $out ]]; then
                pass "uid ${owner%%:*} cannot read trusted.rast.owner"
            else
                fail "uid ${owner%%:*} read trusted.rast.owner"
            fi
        done
    fi
    if [[ $(cat /proc/sys/fs/protected_hardlinks 2>/dev/null) == 1 ]]; then
        pass "fs.protected_hardlinks = 1"
    else
        fail "fs.protected_hardlinks is not 1"
    fi
}

# ============================================================ 11: devices

check_devices() {
    section "11. devices"
    local role unit pid allow base extra node
    # PrivateDevices=yes's own set, /dev/ptmx included.
    base='/dev/null /dev/zero /dev/full /dev/random /dev/urandom /dev/tty /dev/ptmx /dev/pts/ptmx'
    for role in browser stream; do
        if [[ $role == browser ]]; then unit=$BROWSER_UNIT pid=$B_PID; else unit=$STREAM_UNIT pid=$S_PID; fi
        allow=$(sprop "$unit" DeviceAllow | tr '\n' ';')
        info "$unit DevicePolicy=$(sprop "$unit" DevicePolicy) PrivateDevices=$(sprop "$unit" PrivateDevices) DeviceAllow=${allow:-(none)}"
        extra=()
        while read -r node; do
            [[ -n $node ]] || continue
            [[ " $base " == *" $node "* || $node == /dev/pts/* ]] && continue
            if [[ $role == stream && $allow == *"$node "* ]]; then
                info "$role unit: leased node $node"
                continue
            fi
            extra+=("$node")
        done < <(in_mnt "$pid" find /dev \( -type c -o -type b \) -print 2>/dev/null | sort || true)
        if ((${#extra[@]} == 0)); then
            pass "$role unit: /dev holds only the basic nodes and the leased ones"
        else
            fail "$role unit: unexpected device nodes: ${extra[*]}"
        fi
        # /dev/pts is the host's devpts: another user's pty stays closed to
        # the unit's user (no read or write for others, the user not its owner).
        local u pts_open=() n owner mode
        u=$(sprop "$unit" User)
        while read -r n owner mode; do
            [[ -n $n && $n != ptmx ]] || continue
            if [[ $owner == "$u" ]]; then
                info "$role unit: /dev/pts/$n is its own pty"
            elif (( 8#$mode & 8#006 )); then
                pts_open+=("/dev/pts/$n($owner $mode)")
            fi
        done < <(in_mnt "$pid" stat -c '%n %U %a' /dev/pts/* 2>/dev/null | sed 's#^/dev/pts/##' || true)
        if ((${#pts_open[@]} == 0)); then
            pass "$role unit: no other user's pty in /dev/pts is open to $u"
        else
            fail "$role unit: ptys open to others: ${pts_open[*]}"
        fi
    done
    if [[ $(sprop "$BROWSER_UNIT" PrivateDevices) == yes ]]; then
        pass "the browser unit has PrivateDevices=yes"
    else
        fail "the browser unit lacks PrivateDevices=yes"
    fi
    if [[ -z $(sprop "$BROWSER_UNIT" DeviceAllow) ]]; then
        pass "the browser unit has no DeviceAllow entry"
    else
        fail "the browser unit has DeviceAllow entries"
    fi
}

# ============================================================ 12: journal

check_journal() {
    section "12. journal"
    local since=$((STARTED_MS / 1000)) hits
    if ((since == 0)); then
        skip "the session's start time is unknown"
        return 0
    fi
    hits=$(journalctl --no-pager -q -o cat -u 'rast-session-*' -u "rast-app-$APP" -u rast-terminal \
        --since "@$since" 2>/dev/null |
        grep -E 'https?://' | grep -v -F -e "$PUBLIC_NAME" -e "$PUBLIC_V4_A" -e "$PUBLIC_V4_B" |
        grep -c . || true)
    if [[ ${hits:-0} == 0 ]]; then
        pass "no http:// or https:// URL in the journal of the session's units, the package unit and rast-terminal since the start"
    else
        fail "$hits journal lines hold a URL (lines not shown; read them with journalctl)"
    fi
}

# ============================================================ 13: limits and status

check_limits() {
    section "13. limits and the helper's status"
    local limit pid soft
    limit=$(sprop rast-terminal.service LimitNOFILE)
    if [[ $limit == 65536 ]]; then
        pass "LimitNOFILE of rast-terminal.service is 65536"
    else
        fail "LimitNOFILE of rast-terminal.service is '$limit' (expected 65536)"
    fi
    pid=$(sprop rast-terminal.service MainPID)
    if [[ ${pid:-0} -gt 1 ]]; then
        soft=$(awk '/^Max open files/ { print $4 "/" $5 }' "/proc/$pid/limits" 2>/dev/null || true)
        [[ $soft == 65536/65536 ]] && pass "the running helper's open files limit is $soft" ||
            fail "the running helper's open files limit is '$soft'"
    fi
    # A fresh status call (the helper applies address changes in it).
    local entry
    entry=$(helper_status | jq -c --arg id "$SESSION" '.sessions[] | select(.session == $id)' 2>/dev/null || true)
    if [[ -z $entry ]]; then
        fail "the session is missing from a fresh status call"
        return 0
    fi
    if [[ $(jq -r '.addressesApplied' <<<"$entry") == true ]]; then
        pass "status: addressesApplied is true (addressesChanged $(jq -r '.addressesChanged' <<<"$entry"))"
    else
        fail "status: addressesApplied is not true"
    fi
    if jq -e 'has("downloadsBytes") and has("profileBytes") and has("usageTruncated") and has("usageStale")' <<<"$entry" >/dev/null; then
        pass "status: usage fields present (downloads $(jq -r '.downloadsBytes' <<<"$entry") B, profile $(jq -r '.profileBytes' <<<"$entry") B, stale $(jq -r '.usageStale' <<<"$entry"))"
    elif [[ $(jq -r '.usageStale' <<<"$entry") == true ]]; then
        skip "status: usage is still being measured in the background; run again in a minute"
    else
        fail "status: usage fields are missing"
    fi
}

# ============================================================ teardown

do_teardown() {
    section "teardown: stop session $SESSION through the helper"
    local pid_list pasta_pid=$N_PID req resp u
    req=$(jq -cn --arg app "$APP" --arg s "$SESSION" '{op: "session", action: {do: "stop", app: $app, session: $s}}')
    resp=$(helper "$req" || true)
    if jq -e '.ok == true' <<<"$resp" >/dev/null 2>&1; then
        pass "the helper stopped the session"
    else
        fail "the helper's answer to stop: $(jq -r '.code // .error // "none"' <<<"$resp" 2>/dev/null || echo unreadable)"
    fi
    for u in "$STREAM_UNIT" "$BROWSER_UNIT" "$NET_UNIT"; do
        if [[ -z $(systemctl list-units --all --plain --no-legend "$u" 2>/dev/null) &&
            $(systemctl is-active "$u" 2>/dev/null || true) != active ]]; then
            pass "$u is gone"
        else
            fail "$u is still loaded or active"
        fi
    done
    [[ -e $NETNS ]] && fail "$NETNS still exists" || pass "$NETNS is gone"
    if ip netns list 2>/dev/null | grep -q "rast-$SESSION"; then
        fail "ip netns still lists rast-$SESSION"
    else
        pass "ip netns does not list rast-$SESSION"
    fi
    [[ -e $RS ]] && fail "$RS still exists" || pass "$RS is gone"
    if [[ -n $DISK_DIR ]]; then
        [[ -e $DISK_DIR ]] && fail "$DISK_DIR still exists" || pass "the session's disk folder is gone"
    else
        skip "the session's disk folder was not known"
    fi
    for pid_list in "$N_PID" "$B_PID" "$S_PID"; do
        [[ -d /proc/$pid_list ]] && fail "process $pid_list is still running" || true
    done
    [[ -d /proc/$pasta_pid ]] || pass "pasta has ended"
    # What stays.
    if [[ -n $PROFILE && -d $PROFILE ]]; then
        pass "the profile stays"
    else
        fail "the profile is gone"
    fi
    getent passwd "$BROWSER_USER" "$STREAM_USER" "$PASTA_USER" >/dev/null && pass "the users stay" || fail "a user is gone"
    local after
    after=$(helper_status || true)
    if jq -e --arg id "$SESSION" '([.sessions[] | select(.session == $id)] | length) == 0 and (.leftovers | length) == 0' <<<"$after" >/dev/null 2>&1; then
        pass "status lists no such session and no leftovers"
    else
        fail "status still lists the session or leftovers"
    fi
    section "teardown: checks to do by hand"
    manual "rename race (task 6, item 13): between the helper's check and the unit start put a second folder (same owner, mode 0700) in the profile's place; the browser program must refuse with end reason 'profile-changed'"
    manual "a start past 100 s (slow systemctl) still answers; a stop during a start leaves no unit, netns or folder (the 'cancelled' case)"
    manual "large-download disk cap: download past the cap in a session; the session ends with the 'disk' reason and the folder is removed at stop"
    manual "reboot: after a reboot an existing profile is still accepted (trusted.rast.owner kept; no 'user_conflict')"
}

# ============================================================ main

MODE=check
SESSION=
case ${1:-} in
    --teardown) MODE=teardown; SESSION=${2:-} ;;
    --list) MODE=list ;;
    -h | --help | '') usage ;;
    -*) usage ;;
    *) SESSION=$1 ;;
esac

[[ $EUID == 0 ]] || die "run as root (sudo)"
for tool in jq nsenter nft ip ss findmnt setpriv socat systemctl journalctl timeout; do
    have "$tool" || die "$tool is needed"
done
[[ -S $HELPER_SOCK ]] || die "no helper socket at $HELPER_SOCK"

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

if [[ $MODE == list ]]; then
    helper_status | jq -r '.sessions[] | "\(.session) app=\(.app) account=\(.user) state=\(.state)"'
    exit 0
fi
[[ $SESSION =~ ^[a-z0-9]{1,40}$ ]] || die "odd session id"

load_session
printf 'Session %s (app %s, account %s)\n' "$SESSION" "$APP" "$ACCOUNT"

if [[ $MODE == teardown ]]; then
    do_teardown
else
    if units_running; then
        load_listeners
        run_check check_dev_shm
        run_check check_mounts
        run_check check_pasta
        run_check check_nft
        run_check check_reachability_browser
        run_check check_reachability_stream
        run_check check_chrome_sandbox
        run_check check_sockets
        run_check check_abstract
        run_check check_users
        run_check check_profile
        run_check check_devices
        run_check check_journal
        run_check check_limits
    fi
fi

printf '\n%d passed, %d failed, %d skipped\n' "$PASSES" "$FAILS" "$SKIPS"
((FAILS == 0))
