# Shared helpers for the case scripts. POSIX sh, run inside a throwaway container.
# The container sees /gen (read-only generated bodies and these scripts) and
# /out (the output of this run); everything else is the image's own.
OUT=/out
BODIES=/gen/bodies
WORK=/work
mkdir -p "$OUT" "$WORK/bin"
export LC_ALL=C.UTF-8

# The package tools are shadowed by wrappers that run the real tool and log its
# raw stdout, stderr and status to $TOOLLOG. Streams are passed on unchanged, so
# the guards read the same bytes as on a server.
for t in apt-get apt-cache dpkg-query dnf dnf5 zypper pacman rpm; do
    cat >"$WORK/bin/$t" <<'WRAP'
#!/bin/bash
name=$(basename "$0")
real=$(PATH=/usr/sbin:/usr/bin:/sbin:/bin command -v "$name") || exit 127
log=${TOOLLOG:-/out/unscoped.tools.log}
printf '$ %s %s\n' "$name" "$*" >>"$log"
"$real" "$@" 2> >(tee -a "$log" >&2) | tee -a "$log"
rc=${PIPESTATUS[0]}
printf '[exit %s]\n' "$rc" >>"$log"
exit "$rc"
WRAP
    chmod +x "$WORK/bin/$t"
done
export PATH="$WORK/bin:$PATH"

# setup CMD... : run a preparation step, log it; a mirror error is retried
# (three tries, 20 s apart), and the case goes on either way
setup() {
    TOOLLOG="$OUT/$CASE.setup.tools.log"
    export TOOLLOG
    printf '== %s\n' "$*" >>"$OUT/$CASE.setup.log"
    tries=0
    while :; do
        "$@" >>"$OUT/$CASE.setup.log" 2>&1
        rc=$?
        tries=$((tries + 1))
        if [ "$rc" -eq 0 ] || [ "$tries" -ge 3 ]; then
            break
        fi
        printf 'setup retry %s after exit %s\n' "$tries" "$rc" >>"$OUT/$CASE.setup.log"
        sleep 20
    done
    [ "$rc" -eq 0 ] || printf 'setup exit %s\n' "$rc" >>"$OUT/$CASE.setup.log"
    return 0
}

# body NAME FILE : run a generated body the way systemd-run runs it (sh -c),
# keeping stdout and stderr together, the exit status and the seconds taken.
# With RETRY=1 in the environment (set for the reruns of full installs), a
# failed run is kept as NAME.tryN.out and run again, up to three tries.
body() {
    name=$1
    file=$2
    n=0
    while :; do
        n=$((n + 1))
        TOOLLOG="$OUT/$name.tools.log"
        export TOOLLOG
        start=$(date +%s)
        sh -c "$(cat "$BODIES/$file")" </dev/null >"$OUT/$name.out" 2>&1
        rc=$?
        echo "$rc" >"$OUT/$name.exit"
        echo "$(( $(date +%s) - start ))" >"$OUT/$name.seconds"
        if [ "${RETRY:-0}" != 1 ] || [ "$rc" -eq 0 ] || [ "$n" -ge 3 ]; then
            break
        fi
        mv "$OUT/$name.out" "$OUT/$name.try$n.out"
        mv "$OUT/$name.tools.log" "$OUT/$name.try$n.tools.log" 2>/dev/null
        sleep 20
    done
    return 0
}

# check NAME COMMAND : a command run after a case, its output and status
check() {
    TOOLLOG="$OUT/$1.check.tools.log"
    export TOOLLOG
    sh -c "$2" </dev/null >"$OUT/$1.check" 2>&1
    echo "rc=$?" >>"$OUT/$1.check"
    return 0
}

# mkdeb NAME VERSION DEPENDS CONFLICTS : a tiny arch-all .deb in $WORK/repo
mkdeb() {
    d=$WORK/build/$1-$2
    rm -rf "$d"
    mkdir -p "$d/DEBIAN" "$WORK/repo"
    {
        echo "Package: $1"
        echo "Version: $2"
        echo "Architecture: all"
        echo "Maintainer: RAST recording <recording@example.invalid>"
        echo "Description: RAST recording fixture $1"
        [ -n "$3" ] && echo "Depends: $3"
        [ -n "$4" ] && echo "Conflicts: $4"
    } >"$d/DEBIAN/control"
    dpkg-deb --build "$d" "$WORK/repo/$1_$2_all.deb" >/dev/null
}

# mkindex : a flat apt index for $WORK/repo (Packages), written without dpkg-dev
mkindex() {
    cd "$WORK/repo" || return 1
    : >Packages
    for f in *.deb; do
        dpkg-deb -f "$f" >>Packages
        printf 'Filename: ./%s\nSize: %s\nSHA256: %s\n\n' "$f" "$(stat -c %s "$f")" "$(sha256sum "$f" | cut -d' ' -f1)" >>Packages
    done
    cd / || return 1
}
