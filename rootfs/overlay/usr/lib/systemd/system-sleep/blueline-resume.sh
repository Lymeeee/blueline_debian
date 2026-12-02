#!/bin/sh
# Reload stmfts touchscreen after s2idle suspend/resume on Google Pixel 3 (blueline)
case "$1" in
  post)
    modprobe -r stmfts 2>/dev/null || true
    sleep 0.3
    modprobe stmfts 2>/dev/null || true
    ;;
esac
exit 0
