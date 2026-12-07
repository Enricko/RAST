#!/usr/bin/env bash
# Rebuilds the recordings behind tests/fixtures/install/ (docs/BROWSER-DESIGN.md
# section 17.18.11): the root scripts of Hardware -> Install, run as plan-only
# and full scripts against the real package managers inside throwaway
# containers, with the tools' raw output logged.
#
# A maintainer script. It is not run in CI and not part of `cargo test`.
#
# Usage:
#   scripts/test-hardware-install.sh [--out DIR] [--generated DIR] [--list] FAMILY...
#   scripts/test-hardware-install.sh --out ~/hw-install debian arch
#   scripts/test-hardware-install.sh all                 # every family below, one after the other
#
# FAMILY is one or more of:
#   debian ubuntu fedora alma10 rocky9 tumbleweed leap16 arch arch-lock
#       the plan and install cases of the matching case driver
#       (scripts/hardware-install-cases/<manager>.sh), one container per case;
#   rpmqf-fedora rpmqf-rocky9
#       `rpm -qf` as uid 65534 on a read-only root, one container per answer;
#   systemd-debian systemd-rocky
#       systemd 252 (Debian 12, Rocky 9) as PID 1 in one container: the
#       plan-only `systemd-run` lines of every script. These need --privileged
#       and are not part of `all`; name them to run them.
#   `all` is every family above except the systemd ones.
#
# --out DIR        where the outputs go: DIR/<family>/<case>.{out,exit,tools.log,...}
#                  (default: ${TMPDIR:-/tmp}/rast-hw-install-<date>)
# --generated DIR  use scripts that were generated earlier (default: generate
#                  them into <out>/generated with the ignored test
#                  hardware::install::scripts::tests::write_scripts_for_containers,
#                  which runs `cargo test` as you; it needs a Rust toolchain)
# --host-cgroup    systemd families only: bind the host's /sys/fs/cgroup
#                  (read-write) and use the host cgroup namespace, as the first
#                  recording did. The default is a private cgroup namespace
#                  with --privileged and no host mounts.
# --list           print the families and their cases and stop
#
# Gentle by design, because the host may also serve production:
#   * one container at a time, always `--rm`, never `-d` except the one
#     systemd container (which is stopped at the end);
#   * `nice -n 19 ionice -c 3` around every docker call, `nice -n 19` around
#     every command inside the container (the nice of the docker client alone
#     does not reach the container's processes), `--cpu-shares 128`,
#     `--cpus 2` and `--memory 2g` per container;
#   * the only host mounts are the generated scripts (read-only, /gen) and the
#     output folder (/out); nothing of the host's package manager, packages or
#     package state is read or changed, and nothing is installed on the host;
#   * images are pulled when missing and stay (docker image rm removes them).
#
# Environment: DOCKER (default: docker; set to "sudo docker" if needed).
# Needs network access to the distributions' mirrors; a mirror error shows up
# as a failed case (its .setup.log says so), not as a result: run it again.
#
# After a run, compare DIR/<family>/*.out with tests/fixtures/install/ and
# trim what changed the way the existing fixtures are trimmed (only the lines
# the guards read). `summarize` prints one line per plan case at the end of
# each family.

set -u

ROOT=$(cd -- "$(dirname -- "$0")/.." && pwd)
CASES_SRC=$ROOT/scripts/hardware-install-cases

out=""
generated=""
host_cgroup=0
list=0
families=()

ALL="debian ubuntu fedora alma10 rocky9 tumbleweed leap16 arch arch-lock rpmqf-fedora rpmqf-rocky9"

die() {
    echo "test-hardware-install.sh: $*" >&2
    exit 2
}

while [ $# -gt 0 ]; do
    case $1 in
        --out) [ $# -ge 2 ] || die "--out needs a folder"; out=$2; shift 2 ;;
        --generated) [ $# -ge 2 ] || die "--generated needs a folder"; generated=$2; shift 2 ;;
        --host-cgroup) host_cgroup=1; shift ;;
        --list) list=1; shift ;;
        -h|--help) sed -n '2,/^set -u/p' "$0" | sed '$d' | sed 's/^# \{0,1\}//'; exit 0 ;;
        -*) die "unknown option $1" ;;
        all) read -r -a every <<<"$ALL"; families+=("${every[@]}"); shift ;;
        *) families+=("$1"); shift ;;
    esac
done

# family_info FAMILY : sets image, driver, prefix and cases for the case-driver families
family_info() {
    prefix=""
    case $1 in
        debian) image=debian:12; driver=apt.sh; prefix=debian
            cases="plain install installed upgrade removal norepo repo-on nvidia-encode nvidia-decode lock" ;;
        ubuntu) image=ubuntu:26.04; driver=apt.sh; prefix=ubuntu
            cases="plain install installed upgrade removal norepo repo-on nvidia-encode nvidia-decode lock" ;;
        fedora) image=fedora:44; driver=dnf.sh; prefix=fedora
            cases="plain install installed upgrade removal norepo norepo-openh264 repo-on nvidia-fb nvidia-other nvidia-nofb lock rpmqf h264-decoder amd-check" ;;
        alma10) image=almalinux:10; driver=dnf.sh; prefix=el
            cases="plain install installed upgrade removal norepo norepo-openh264 repo-on nvidia-fb nvidia-other nvidia-nofb lock rpmqf amd-check" ;;
        rocky9) image=rockylinux/rockylinux:9; driver=dnf.sh; prefix=el
            cases="plain install installed upgrade removal norepo norepo-openh264 repo-on nvidia-fb nvidia-other nvidia-nofb lock rpmqf amd-check" ;;
        tumbleweed) image=opensuse/tumbleweed; driver=zypper.sh
            cases="plain install installed upgrade removal norepo-openh264 repo-on nvidia-fb nvidia-nofb intel-va amd-va mesa-codecs gst-utils lock rpmqf" ;;
        leap16) image=opensuse/leap:16.0; driver=zypper.sh
            cases="plain norepo-openh264 nvidia-fb intel-va amd-va gst-utils" ;;
        arch) image=archlinux:latest; driver=pacman.sh
            cases="plain install updates installed removal norepo" ;;
        arch-lock) image=archlinux:latest; driver=pacman.sh
            cases="lock" ;;
        *) return 1 ;;
    esac
}

if [ "$list" -eq 1 ]; then
    for f in $ALL; do
        if family_info "$f"; then
            echo "$f: $image, $driver ${prefix:+$prefix }<case>: $cases"
        else
            echo "$f: read-only rpm -qf checks"
        fi
    done
    echo "systemd-debian: debian:12 with systemd as PID 1 (not part of all)"
    echo "systemd-rocky: rockylinux/rockylinux:9 with systemd as PID 1 (not part of all)"
    exit 0
fi

[ ${#families[@]} -gt 0 ] || die "name at least one family (see --list), or all"
for f in "${families[@]}"; do
    case $f in
        systemd-debian|systemd-rocky|rpmqf-fedora|rpmqf-rocky9) ;;
        *) family_info "$f" || die "unknown family $f (see --list)" ;;
    esac
done

[ -n "$out" ] || out=${TMPDIR:-/tmp}/rast-hw-install-$(date +%Y%m%d)
mkdir -p "$out" || die "cannot create $out"
out=$(cd -- "$out" && pwd)

read -r -a docker <<<"${DOCKER:-docker}"
command -v "${docker[0]}" >/dev/null 2>&1 || die "${docker[0]} is not installed"

# The scripts the containers run: bodies/ and starts/ from the test, cases/
# and systemd/ from this repository, one read-only folder.
if [ -z "$generated" ]; then
    generated=$out/generated
    rm -rf "$generated"
    mkdir -p "$generated/cases" "$generated/systemd"
    echo "generating the install scripts into $generated"
    (
        cd "$ROOT" &&
        RAST_INSTALL_SCRIPTS_DIR=$generated nice -n 19 ionice -c 3 \
            cargo test --locked --lib -- --ignored --exact \
            hardware::install::scripts::tests::write_scripts_for_containers
    ) || die "could not generate the scripts"
    for f in "$CASES_SRC"/*.sh; do
        case $(basename "$f") in
            systemd-probe.body.sh) cp "$f" "$generated/systemd/probe.body.sh" ;;
            systemd-stub-pm.sh) cp "$f" "$generated/systemd/stub-pm.sh" ;;
            *) cp "$f" "$generated/cases/" ;;
        esac
    done
fi
[ -d "$generated/bodies" ] || die "$generated has no bodies/ folder"
generated=$(cd -- "$generated" && pwd)

# gentle COMMAND... : lowest CPU and I/O priority for the docker client
gentle() {
    nice -n 19 ionice -c 3 "$@"
}

# limits : resource flags of every container
LIMITS=(--cpus 2 --memory 2g --cpu-shares 128)

# run_case FAMILY IMAGE ARGS... : one container, removed when it ends; ARGS is
# the case driver and its arguments, run with sh under nice
run_case() {
    local fam=$1 image=$2
    shift 2
    local dir=$out/$fam rc
    mkdir -p "$dir"
    gentle "${docker[@]}" run --rm "${LIMITS[@]}" \
        -v "$generated:/gen:ro" -v "$dir:/out" \
        "$image" nice -n 19 sh "$@" </dev/null >"$dir/_docker-$$-$RANDOM.log" 2>&1
    rc=$?
    echo "$* rc=$rc" >>"$dir/_status.txt"
}

# summarize FAMILY : one line per plan case: exit, the guard's decision and its decisive line
summarize() {
    local dir=$out/$1 e b rc line dec
    for e in "$dir"/*.exit; do
        [ -e "$e" ] || continue
        b=$(basename "$e" .exit)
        case $b in *setup*|*try*) continue ;; esac
        rc=$(cat "$e")
        line=$(grep -E '^RAST: |^E: |^Error|^error' "$dir/$b.out" 2>/dev/null | tail -n 1 | cut -c1-120)
        case $line in
            "RAST: plan ok") dec=go-on ;;
            "RAST: nvidia-download"*) dec=fallback ;;
            "RAST: "*installed*) dec=already-installed ;;
            E:*) dec=refuse ;;
            *) dec=other ;;
        esac
        printf '%s\t%s\texit=%s\t%s\t%s\n' "$1" "$b" "$rc" "$dec" "$line"
    done
}

# rpmqf FAMILY IMAGE : rpm -qf as root and as uid 65534 on a read-only root
rpmqf() {
    local fam=$1 image=$2 dir
    dir=$out/$1
    mkdir -p "$dir"
    local script='
echo "root, read-only root:"; rpm -q bash; echo rc=$?
touch /tmp/rast-unowned
echo "uid 65534, read-only root, owned:"; rpm -qf --qf "%{NAME}\n" /usr/bin/bash; echo rc=$?
echo "uid 65534, read-only root, not owned:"; rpm -qf /tmp/rast-unowned; echo rc=$?
echo "uid 65534, owned path that is missing:"; rpm -qf /usr/lib64/libnvidia-ml.so.595.112.07; echo rc=$?'
    : >"$dir/rpmqf-ro.txt"
    # root first (the file is created by root in the tmpfs), then the same checks as 65534
    gentle "${docker[@]}" run --rm "${LIMITS[@]}" --read-only --tmpfs /tmp \
        -v "$dir:/out" "$image" nice -n 19 sh -c "$script" </dev/null >"$dir/rpmqf-ro.txt" 2>&1
    gentle "${docker[@]}" run --rm "${LIMITS[@]}" --read-only --tmpfs /tmp:mode=1777 --user 65534:65534 \
        -v "$dir:/out" "$image" nice -n 19 sh -c "$script" </dev/null >"$dir/rpmqf-unpriv.txt" 2>&1
    echo "$fam rpm -qf done" >>"$dir/_status.txt"
}

# systemd WHICH : systemd as PID 1, every plan-only start script through systemd-run
systemd_family() {
    local which=$1 image flavor boot name dir state deadline
    case $which in
        debian) image=debian:12; flavor=debian
            boot='apt-get update -q >/out/boot.log 2>&1 && apt-get install -y -q systemd systemd-sysv dbus >>/out/boot.log 2>&1 && exec /sbin/init' ;;
        rocky) image=rockylinux/rockylinux:9; flavor=el
            boot='dnf -y -q install systemd dbus-daemon >/out/boot.log 2>&1 && exec /usr/sbin/init' ;;
    esac
    dir=$out/systemd-$which
    name=rast-hw-install-sd-$which-$$
    rm -rf "$dir"
    mkdir -p "$dir"
    local cg=(--cgroupns=private)
    [ "$host_cgroup" -eq 1 ] && cg=(--cgroupns=host -v /sys/fs/cgroup:/sys/fs/cgroup:rw)
    gentle "${docker[@]}" run -d --rm --name "$name" "${LIMITS[@]}" --privileged "${cg[@]}" \
        -v "$generated:/gen:ro" -v "$dir:/out" \
        --tmpfs /run --tmpfs /run/lock --stop-signal=SIGRTMIN+3 \
        "$image" sh -c "$boot" >/dev/null || { echo "could not start $name" >&2; return 1; }
    # always stop the container, whatever happens below
    trap '"${docker[@]}" stop "$name" >/dev/null 2>&1' RETURN
    deadline=$((SECONDS + 420))
    state=""
    while [ "$SECONDS" -lt "$deadline" ]; do
        state=$("${docker[@]}" exec "$name" systemctl is-system-running 2>/dev/null)
        case $state in running|degraded) break ;; esac
        sleep 3
    done
    echo "systemd state: ${state:-unknown}" >"$dir/boot.status"
    "${docker[@]}" exec "$name" sh -c 'systemctl --version | head -n 1' >>"$dir/boot.status" 2>&1
    if [ "$flavor" = debian ]; then
        "${docker[@]}" exec "$name" sh -c 'apt-get update -q >/out/setup.log 2>&1; mkdir -p /var/lib/pacman/sync; touch /var/lib/pacman/sync/core.db'
    else
        "${docker[@]}" exec "$name" sh -c 'dnf -q makecache >/out/setup.log 2>&1; mkdir -p /var/lib/pacman/sync; touch /var/lib/pacman/sync/core.db'
    fi
    # pacman and zypper are stand-ins that record their arguments
    local t
    for t in pacman zypper; do
        "${docker[@]}" cp "$generated/systemd/stub-pm.sh" "$name:/usr/local/bin/$t" >/dev/null 2>&1
        "${docker[@]}" exec "$name" chmod 755 "/usr/local/bin/$t"
    done
    # "%n %v", $? and $((n+1)) through systemd-run, as the pacman script has them
    # shellcheck disable=SC2016 # $(cat ...) runs inside the container
    "${docker[@]}" exec "$name" sh -c 'systemd-run --wait --pipe --quiet -- /bin/sh -c "$(cat /gen/systemd/probe.body.sh)"' \
        </dev/null >"$dir/probe.out" 2>&1
    echo "exit=$?" >>"$dir/probe.out"
    local sub prefix f base wrapped
    for sub in "$flavor:" arch:arch- opensuse:opensuse-; do
        prefix=${sub#*:}
        sub=${sub%%:*}
        for f in "$generated/starts/$sub"/*.start.sh; do
            [ -e "$f" ] || continue
            base=$(basename "$f" .start.sh)
            wrapped=$dir/$prefix$base.start.sh
            sed 's/systemd-run --quiet/systemd-run --wait --pipe --quiet/' "$f" >"$wrapped"
            "${docker[@]}" exec "$name" sh -c "$(cat "$wrapped")" </dev/null >"$dir/$prefix$base.out" 2>&1
            echo "$?" >"$dir/$prefix$base.exit"
        done
    done
    # the lock wait: db.lck goes away after a few seconds, so the loop runs its n=$((n+1)) steps
    "${docker[@]}" exec "$name" touch /var/lib/pacman/db.lck
    ( sleep 5; "${docker[@]}" exec "$name" rm -f /var/lib/pacman/db.lck ) &
    "${docker[@]}" exec "$name" sh -c "$(sed 's/systemd-run --quiet/systemd-run --wait --pipe --quiet/' "$generated/starts/arch/gst-plugin-va.start.sh")" \
        </dev/null >"$dir/arch-lockwait-gst-plugin-va.out" 2>&1
    echo "$?" >"$dir/arch-lockwait-gst-plugin-va.exit"
    wait
    "${docker[@]}" exec "$name" sh -c 'cat /out/stub-args.log 2>/dev/null' >"$dir/stub-args.seen" 2>&1
    "${docker[@]}" exec "$name" sh -c 'journalctl --no-pager -n 40 2>/dev/null | tail -n 40' >"$dir/journal.tail" 2>&1
}

status=0
for fam in "${families[@]}"; do
    echo "== $fam"
    case $fam in
        rpmqf-fedora) rpmqf rpmqf-ro-fedora fedora:44 ;;
        rpmqf-rocky9) rpmqf rpmqf-ro-rocky9 rockylinux/rockylinux:9 ;;
        systemd-debian) systemd_family debian || status=1 ;;
        systemd-rocky) systemd_family rocky || status=1 ;;
        *)
            family_info "$fam"
            mkdir -p "$out/$fam"
            : >"$out/$fam/_status.txt"
            for c in $cases; do
                echo "   $c"
                # shellcheck disable=SC2086 # prefix is empty or one word
                run_case "$fam" "$image" "/gen/cases/$driver" $prefix "$c"
            done
            summarize "$fam"
            ;;
    esac
done
echo "outputs in $out"
exit "$status"
