# dnf cases: sh /gen/cases/dnf.sh <fedora|el> <case>
FLAVOR=$1
CASE=$2
. /gen/cases/lib.sh
PLAIN=gstreamer1-plugins-bad-free
OTHER=gstreamer1-plugins-good
case $FLAVOR in
    fedora)
        OPENH=gstreamer1-plugin-openh264
        OFF=intel-media-driver
        NV=xorg-x11-drv-nvidia-cuda-libs
        NV_OTHER=nvidia-driver-cuda-libs
        NV_OLD=xorg-x11-drv-nvidia-470xx-cuda-libs ;;
    el)
        OPENH=gstreamer1-plugin-openh264
        OFF=intel-media-driver
        NV=xorg-x11-drv-nvidia-cuda-libs
        NV_OTHER=nvidia-driver-cuda-libs
        NV_OLD=xorg-x11-drv-nvidia-470xx-cuda-libs ;;
esac
makecache() { [ "${SKIP_REFRESH:-0}" = 1 ] || setup dnf -q makecache; }

# mkrpm NAME VERSION REQUIRES CONFLICTS : an arch-noarch rpm in $WORK/repo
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
    printf '[rast-local]\nname=RAST recording fixtures\nbaseurl=file://%s\nenabled=1\ngpgcheck=0\n' "$WORK/repo" >/etc/yum.repos.d/rast-local.repo
    makecache
}
# third-party repositories, switched on for the repo-on cases
enable_third_party() {
    if [ "$FLAVOR" = fedora ]; then
        v=$(rpm -E %fedora)
        setup dnf -y install "https://mirrors.rpmfusion.org/free/fedora/rpmfusion-free-release-$v.noarch.rpm" "https://mirrors.rpmfusion.org/nonfree/fedora/rpmfusion-nonfree-release-$v.noarch.rpm"
    else
        v=$(rpm -E %rhel)
        setup dnf -y install epel-release
        setup sh -c 'sed -i "s/^enabled=0/enabled=1/" /etc/yum.repos.d/epel-cisco-openh264.repo'
        setup dnf -y install "https://mirrors.rpmfusion.org/free/el/rpmfusion-free-release-$v.noarch.rpm" "https://mirrors.rpmfusion.org/nonfree/el/rpmfusion-nonfree-release-$v.noarch.rpm"
    fi
    makecache
}

case $CASE in
    plain)
        makecache
        body plain "$FLAVOR/$PLAIN.plan.sh" ;;
    install)
        makecache
        body install "$FLAVOR/$PLAIN.full.sh"
        check install "rpm -q $PLAIN" ;;
    installed)
        makecache
        setup dnf -y install gstreamer1
        body installed "$FLAVOR/gstreamer1.plan.sh" ;;
    upgrade)
        setup dnf -y install rpm-build createrepo_c
        mkrpm rast-probe 1.0 "" ""
        mkrpm rast-probe 2.0 "" ""
        mkrpm "$PLAIN" 99.0 "rast-probe >= 2.0" ""
        mkrepo
        setup dnf -y install "$WORK/repo/noarch/rast-probe-1.0-1.noarch.rpm"
        body upgrade "$FLAVOR/$PLAIN.plan.sh" ;;
    removal)
        setup dnf -y install rpm-build createrepo_c
        mkrpm rast-probe 1.0 "" ""
        mkrpm "$PLAIN" 99.0 "" "rast-probe"
        mkrepo
        setup dnf -y install "$WORK/repo/noarch/rast-probe-1.0-1.noarch.rpm"
        body removal "$FLAVOR/$PLAIN.plan.sh" ;;
    norepo)
        makecache
        body norepo "$FLAVOR/$OFF.plan.sh" ;;
    norepo-openh264)
        makecache
        body norepo-openh264 "$FLAVOR/$OPENH.plan.sh" ;;
    repo-on)
        enable_third_party
        body repo-on "$FLAVOR/$OFF.plan.sh"
        body repo-on-openh264 "$FLAVOR/$OPENH.plan.sh" ;;
    nvidia-fb)
        makecache
        body nvidia-fb "$FLAVOR/$NV.nv-fb.plan.sh" ;;
    nvidia-other)
        makecache
        body nvidia-other "$FLAVOR/$NV_OTHER.nv-fb.plan.sh" ;;
    nvidia-nofb)
        makecache
        body nvidia-nofb "$FLAVOR/$NV_OLD.nv-nofb.plan.sh" ;;
    lock) . /gen/cases/lock-dnf.sh ;;
    rpmqf)
        check rpmqf-owned "env -i PATH=/usr/bin:/bin runuser -u nobody -- /usr/bin/rpm -qf /usr/bin/bash; echo rc=\$?"
        check rpmqf-unowned "env -i PATH=/usr/bin:/bin runuser -u nobody -- /usr/bin/rpm -qf /usr/lib64/libnvidia-ml.so.595.112.07; echo rc=\$?" ;;
    h264-decoder)
        makecache
        setup dnf -y install gstreamer1 gstreamer1-plugin-openh264 gstreamer1-libav ffmpeg-free
        check h264-openh264 "gst-inspect-1.0 openh264dec 2>&1 | head -n 3; rpm -ql gstreamer1-plugin-openh264 | head -n 5"
        check h264-libav "gst-inspect-1.0 avdec_h264 2>&1 | head -n 3; ffmpeg -hide_banner -decoders 2>/dev/null | grep -i ' h264'; rpm -q ffmpeg-free gstreamer1-libav" ;;
    amd-check)
        makecache
        check amd-va "dnf -q repoquery --available 'mesa-va-drivers*' 2>&1; echo rc=\$?; dnf -q repoquery --available --qf '%{name} %{repoid}' 'mesa-dri-drivers' 2>&1 | head -n 3"
        check va-utils "dnf -q repoquery --available --qf '%{name} %{repoid}' libva-utils 2>&1 | head -n 3" ;;
    *)
        echo "unknown case $CASE" >&2; exit 2 ;;
esac
