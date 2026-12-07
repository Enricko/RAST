#!/bin/sh
# Stand-in for pacman / zypper on the systemd check: records the exact arguments
# the unit received and answers the plan-only calls with a fixed plan.
echo "$0 $*" >>/out/stub-args.log
case "$1" in
    -Qu) exit 0 ;;
    -Q) exit 1 ;;
    -S) printf 'gst-plugin-va 1.0-1\nlibunwind 1.8.3-1\n'; exit 0 ;;
esac
exit 0
