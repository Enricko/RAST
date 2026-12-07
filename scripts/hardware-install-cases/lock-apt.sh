# lock case (apt): a local .deb whose postinst holds the dpkg lock for 40 s; a
# second install with the real flags waits for it, and the plan runs during it.
refresh
mkdeb rast-holder 1.0 "" ""
mkdeb rast-second 1.0 "" ""
printf '#!/bin/sh\nsleep 40\nexit 0\n' >"$WORK/build/rast-holder-1.0/DEBIAN/postinst"
chmod 755 "$WORK/build/rast-holder-1.0/DEBIAN/postinst"
dpkg-deb --build "$WORK/build/rast-holder-1.0" "$WORK/repo/rast-holder_1.0_all.deb" >/dev/null
TOOLLOG="$OUT/lock-holder.tools.log"; export TOOLLOG
sh -c "apt-get install -y -q --no-install-recommends --no-remove -o DPkg::Lock::Timeout=600 $WORK/repo/rast-holder_1.0_all.deb" </dev/null >"$OUT/lock-holder.out" 2>&1 &
sleep 5
body lock-plan "$FLAVOR/$PKG.plan.sh"
start=$(date +%s)
TOOLLOG="$OUT/lock-full.tools.log"; export TOOLLOG
sh -c "apt-get install -y -q --no-install-recommends --no-remove -o DPkg::Lock::Timeout=600 $WORK/repo/rast-second_1.0_all.deb" </dev/null >"$OUT/lock-full.out" 2>&1
echo "$?" >"$OUT/lock-full.exit"
echo "$(( $(date +%s) - start ))" >"$OUT/lock-full.seconds"
wait
check lock-holder "tail -n 2 $OUT/lock-holder.out"
