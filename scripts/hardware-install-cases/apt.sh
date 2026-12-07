# apt cases: sh /gen/cases/apt.sh <debian|ubuntu> <case>
FLAVOR=$1
CASE=$2
. /gen/cases/lib.sh
export DEBIAN_FRONTEND=noninteractive
PKG=gstreamer1.0-plugins-bad
TOOLS=gstreamer1.0-tools
case $FLAVOR in
    debian) NV_ENC=libnvidia-encode1; NV_DEC=libnvcuvid1; OFF=intel-media-va-driver-non-free ;;
    ubuntu) NV_ENC=libnvidia-encode-595; NV_DEC=libnvidia-decode-595-server; OFF=intel-media-va-driver-non-free ;;
esac
refresh() { [ "${SKIP_REFRESH:-0}" = 1 ] || setup apt-get update -q; }
# a local repository with the packages the state cases need
local_repo() { # $1 = packages index
    mkindex
    echo "deb [trusted=yes] file:$WORK/repo ./" >/etc/apt/sources.list.d/rast-local.list
    refresh
}

case $CASE in
    plain)
        refresh
        body plain "$FLAVOR/$PKG.plan.sh" ;;
    install)
        refresh
        body install "$FLAVOR/$PKG.full.sh"
        check install "dpkg-query -W -f='\${db:Status-Abbrev}' $PKG 2>/dev/null" ;;
    installed)
        refresh
        setup apt-get install -y -q --no-install-recommends "$TOOLS"
        body installed "$FLAVOR/$TOOLS.plan.sh" ;;
    upgrade)
        refresh
        mkdeb rast-probe 1.0 "" ""
        mkdeb rast-probe 2.0 "" ""
        mkdeb "$TOOLS" 99.0 "rast-probe (>= 2.0)" ""
        local_repo
        setup apt-get install -y -q "$WORK/repo/rast-probe_1.0_all.deb"
        body upgrade "$FLAVOR/$TOOLS.plan.sh" ;;
    removal)
        refresh
        mkdeb rast-probe 1.0 "" ""
        mkdeb "$TOOLS" 99.0 "" "rast-probe"
        local_repo
        setup apt-get install -y -q "$WORK/repo/rast-probe_1.0_all.deb"
        body removal "$FLAVOR/$TOOLS.plan.sh" ;;
    norepo)
        if [ "$FLAVOR" = ubuntu ]; then
            setup sh -c 'sed -i "s/ multiverse//" /etc/apt/sources.list.d/ubuntu.sources'
        fi
        refresh
        body norepo "$FLAVOR/$OFF.plan.sh" ;;
    repo-on)
        if [ "$FLAVOR" = debian ]; then
            setup sh -c 'sed -i "s/^Components: main\$/Components: main non-free/" /etc/apt/sources.list.d/debian.sources'
        fi
        refresh
        body repo-on "$FLAVOR/$OFF.plan.sh" ;;
    nvidia-encode)
        refresh
        body nvidia-encode "$FLAVOR/$NV_ENC.nv-fb.plan.sh" ;;
    nvidia-decode)
        refresh
        body nvidia-decode "$FLAVOR/$NV_DEC.nv-nofb.plan.sh" ;;
    lock) . /gen/cases/lock-apt.sh ;;
    *)
        echo "unknown case $CASE" >&2; exit 2 ;;
esac
