# pacman cases: sh /gen/cases/pacman.sh <case>   (Arch)
CASE=$1
. /gen/cases/lib.sh
PKG=gst-plugin-va
TOOLS=gstreamer
sync_all() { setup pacman -Syu --noconfirm; }

# mkpkg NAME VERSION CONFLICTS : a pacman package in $WORK/repo (no build tools)
mkpkg() {
    d=$WORK/build/$1-$2
    rm -rf "$d"
    mkdir -p "$d" "$WORK/repo"
    {
        echo "pkgname = $1"
        echo "pkgbase = $1"
        echo "pkgver = $2-1"
        echo "pkgdesc = RAST recording fixture"
        echo "url = https://example.invalid/"
        echo "builddate = 1700000000"
        echo "packager = RAST recording"
        echo "size = 1"
        echo "arch = any"
        echo "license = MIT"
        [ -n "$3" ] && echo "conflict = $3"
    } >"$d/.PKGINFO"
    echo "$2" >"$d/rast-recording-$1"
    (cd "$d" && tar --zstd -cf "$WORK/repo/$1-$2-1-any.pkg.tar.zst" .PKGINFO "rast-recording-$1")
}
mkrepo_db() {
    (cd "$WORK/repo" && repo-add -q rastlocal.db.tar.gz ./*.pkg.tar.zst) >>"$OUT/$CASE.setup.log" 2>&1
    # the local repository goes first, so pacman takes its package
    sed -i "/^\[core\]/i [rastlocal]\nSigLevel = Optional TrustAll\nServer = file://$WORK/repo\n" /etc/pacman.conf
    setup pacman -Sy --noconfirm
}

case $CASE in
    plain)
        sync_all
        body plain "arch/$PKG.plan.sh" ;;
    install)
        sync_all
        body install "arch/$PKG.full.sh"
        check install "pacman -Q $PKG" ;;
    updates)
        setup pacman -Sy --noconfirm
        check updates-waiting "pacman -Qu 2>&1; echo rc=\$?"
        body updates "arch/$PKG.plan.sh" ;;
    installed)
        sync_all
        setup pacman -S --needed --noconfirm "$PKG"
        body installed "arch/$PKG.plan.sh" ;;
    removal)
        sync_all
        mkpkg rast-probe 1.0 ""
        mkpkg "$PKG" 99 "rast-probe"
        mkrepo_db
        setup pacman -S --needed --noconfirm rast-probe
        body removal "arch/$PKG.plan.sh"
        body removal-full "arch/$PKG.full.sh"
        check removal-state "pacman -Q rast-probe 2>&1; pacman -Q $PKG 2>&1; echo rc=\$?" ;;
    norepo)
        sync_all
        sed -i '/^\[extra\]/,/^$/d' /etc/pacman.conf
        setup pacman -Sy --noconfirm
        body norepo "arch/$PKG.plan.sh" ;;
    lock)
        sync_all
        setup touch /var/lib/pacman/db.lck
        body lock-plan "arch/$PKG.plan.sh"
        setup rm -f /var/lib/pacman/db.lck ;;
    *)
        echo "unknown case $CASE" >&2; exit 2 ;;
esac
