# zypper cases: sh /gen/cases/zypper.sh <case>   (openSUSE Tumbleweed and Leap 16)
CASE=$1
. /gen/cases/lib.sh
PKG=gstreamer-plugins-bad
OTHER=gstreamer-plugins-good
OFF=openh264
refresh() { [ "${SKIP_REFRESH:-0}" = 1 ] || setup timeout 600 zypper -n -q refresh; }

# mkrpm NAME VERSION REQUIRES CONFLICTS : an rpm in $WORK/repo
mkrpm() {
    top=$WORK/rpmbuild
    mkdir -p "$top/SPECS" "$top/BUILD" "$top/BUILDROOT" "$WORK/repo"
    spec=$top/SPECS/$1-$2.spec
    {
        echo "Name: $1"
        echo "Version: $2"
        echo "Release: 1"
        echo "Summary: RAST recording fixture"
        echo "License: MIT"
        echo "BuildArch: noarch"
        [ -n "$3" ] && echo "Requires: $3"
        [ -n "$4" ] && echo "Conflicts: $4"
        echo "%description"
        echo "RAST recording fixture"
        echo "%install"
        echo "mkdir -p %{buildroot}/usr/share/rast-recording"
        echo "echo $2 > %{buildroot}/usr/share/rast-recording/$1"
        echo "%files"
        echo "/usr/share/rast-recording/$1"
    } >"$spec"
    rpmbuild -bb --define "_topdir $top" --define "_rpmdir $WORK/repo" "$spec" >>"$OUT/$CASE.setup.log" 2>&1
}
mkrepo() {
    createrepo_c -q "$WORK/repo"
    setup zypper -n addrepo --no-gpgcheck --refresh "file://$WORK/repo" rast-local
    refresh
}

case $CASE in
    plain)
        refresh
        body plain "opensuse/$PKG.plan.sh" ;;
    install)
        refresh
        body install "opensuse/$PKG.full.sh"
        check install "rpm -q $PKG" ;;
    installed)
        refresh
        setup zypper -n install gstreamer-utils
        body installed "opensuse/gstreamer-utils.plan.sh" ;;
    upgrade)
        setup zypper -n install rpm-build createrepo_c
        mkrpm rast-probe 1.0 "" ""
        mkrpm rast-probe 2.0 "" ""
        mkrpm "$PKG" 99.0 "rast-probe >= 2.0" ""
        mkrepo
        setup rpm -ivh "$WORK/repo/noarch/rast-probe-1.0-1.noarch.rpm"
        body upgrade "opensuse/$PKG.plan.sh" ;;
    removal)
        setup zypper -n install rpm-build createrepo_c
        mkrpm rast-probe 1.0 "" ""
        mkrpm "$PKG" 99.0 "" "rast-probe"
        mkrepo
        setup rpm -ivh "$WORK/repo/noarch/rast-probe-1.0-1.noarch.rpm"
        body removal "opensuse/$PKG.plan.sh" ;;
    norepo-openh264)
        refresh
        check repos-before "zypper -n lr -u 2>&1"
        setup zypper -n modifyrepo --disable repo-openh264
        check norepo-openh264 "zypper --no-refresh install --dry-run --no-recommends libopenh264 2>&1; echo rc=\$?"
        body norepo "opensuse/$PKG.plan.sh" ;;
    repo-on)
        refresh
        setup zypper -n modifyrepo --enable repo-openh264
        refresh
        check repo-on-openh264 "zypper --no-refresh install --dry-run --no-recommends libopenh264 2>&1; echo rc=\$?" ;;
    nvidia-fb)
        refresh
        body nvidia-fb "opensuse/nvidia-video-G07.nv-fb.plan.sh" ;;
    nvidia-nofb)
        refresh
        body nvidia-nofb "opensuse/nvidia-video-G06.nv-nofb.plan.sh" ;;
    intel-va)
        refresh
        body intel-va "opensuse/intel-media-driver.plan.sh" ;;
    amd-va)
        refresh
        body amd-va "opensuse/Mesa-libva.plan.sh"
        check amd-va-info "zypper --no-refresh info Mesa-libva 2>&1 | head -n 20" ;;
    mesa-codecs)
        refresh
        setup zypper -n install Mesa-libva
        check mesa-libva-files "rpm -ql Mesa-libva | grep -E 'drv_video|libva' | head -n 20; for f in \$(rpm -ql Mesa-libva | grep 'drv_video.so'); do echo \"== \$f\"; grep -a -o 'VAProfileH26[0-9A-Za-z]*' \$f | sort -u | head -n 12; done" ;;
    gst-utils)
        refresh
        check gstreamer-utils-info "zypper --no-refresh info gstreamer-utils 2>&1 | head -n 12; zypper --no-refresh search -s gstreamer-utils 2>&1 | head -n 12"
        body gst-utils "opensuse/gstreamer-utils.plan.sh" ;;
    lock) . /gen/cases/lock-zypper.sh ;;
    rpmqf)
        check rpmqf-owned "env -i PATH=/usr/bin:/bin runuser -u nobody -- /usr/bin/rpm -qf /usr/bin/bash; echo rc=\$?"
        check rpmqf-unowned "env -i PATH=/usr/bin:/bin runuser -u nobody -- /usr/bin/rpm -qf /usr/lib64/libnvidia-ml.so.595.112.07; echo rc=\$?" ;;
    *)
        echo "unknown case $CASE" >&2; exit 2 ;;
esac
