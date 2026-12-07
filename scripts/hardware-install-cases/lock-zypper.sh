# lock case (zypper): a local rpm whose %post holds zypp's lock for 40 s; a second
# install with ZYPP_LOCK_TIMEOUT waits for it, and the plan runs during it.
setup zypper -n install rpm-build createrepo_c
top=$WORK/rpmbuild
mkdir -p "$top/SPECS" "$top/BUILD" "$top/BUILDROOT" "$WORK/repo"
for n in rast-holder rast-second; do
    post=""
    [ "$n" = rast-holder ] && post="sleep 40"
    {
        echo "Name: $n"
        echo "Version: 1.0"
        echo "Release: 1"
        echo "Summary: RAST recording fixture"
        echo "License: MIT"
        echo "BuildArch: noarch"
        echo "%description"
        echo "RAST recording fixture"
        echo "%install"
        echo "mkdir -p %{buildroot}/usr/share/rast-recording"
        echo "echo 1.0 > %{buildroot}/usr/share/rast-recording/$n"
        [ -n "$post" ] && { echo "%post"; echo "$post"; }
        echo "%files"
        echo "/usr/share/rast-recording/$n"
    } >"$top/SPECS/$n.spec"
    rpmbuild -bb --define "_topdir $top" --define "_rpmdir $WORK/repo" "$top/SPECS/$n.spec" >>"$OUT/$CASE.setup.log" 2>&1
done
createrepo_c -q "$WORK/repo"
setup zypper -n addrepo --no-gpgcheck --refresh "file://$WORK/repo" rast-local
refresh
TOOLLOG="$OUT/lock-holder.tools.log"; export TOOLLOG
sh -c "zypper -n --no-refresh --no-gpg-checks install --no-recommends rast-holder" </dev/null >"$OUT/lock-holder.out" 2>&1 &
sleep 5
body lock-plan "opensuse/$PKG.plan.sh"
start=$(date +%s)
TOOLLOG="$OUT/lock-full.tools.log"; export TOOLLOG
sh -c "ZYPP_LOCK_TIMEOUT=600; export ZYPP_LOCK_TIMEOUT; zypper -n --no-refresh --no-gpg-checks install --no-recommends rast-second" </dev/null >"$OUT/lock-full.out" 2>&1
echo "$?" >"$OUT/lock-full.exit"
echo "$(( $(date +%s) - start ))" >"$OUT/lock-full.seconds"
wait
check lock-holder "tail -n 2 $OUT/lock-holder.out"
