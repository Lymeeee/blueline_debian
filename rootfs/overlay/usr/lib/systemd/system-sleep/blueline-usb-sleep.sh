#!/bin/sh
# Unbind the USB NCM recovery gadget before suspend when no host is attached,
# allowing dwc3-qcom-legacy (a6f8800.usb / a600000.usb) to enter runtime suspend
# and avoid "port-1 HS-PHY not in L2" during s2idle.
GADGET_UDC="/sys/kernel/config/usb_gadget/blueline/UDC"
MARKER="/run/blueline-usb-gadget-unbound"

case "$1" in
  pre)
    [ -r "$GADGET_UDC" ] && [ -w "$GADGET_UDC" ] || exit 0
    UDC="$(cat "$GADGET_UDC" 2>/dev/null || true)"
    [ -n "$UDC" ] || exit 0
    STATE="$(cat "/sys/class/udc/$UDC/state" 2>/dev/null || true)"
    [ "$STATE" = "not attached" ] || exit 0

    printf '%s\n' "$UDC" > "$MARKER"
    printf '\n' > "$GADGET_UDC" 2>/dev/null || { rm -f "$MARKER"; exit 0; }
    for ctrl in \
      /sys/bus/platform/devices/a6f8800.usb/a600000.usb/power/control \
      /sys/bus/platform/devices/a6f8800.usb/power/control
    do
      [ -w "$ctrl" ] && printf 'auto\n' > "$ctrl" 2>/dev/null || true
    done
    ;;
  post)
    [ -r "$MARKER" ] || exit 0
    UDC="$(cat "$MARKER" 2>/dev/null || true)"
    rm -f "$MARKER"
    [ -n "$UDC" ] && [ -w "$GADGET_UDC" ] || exit 0
    printf '%s\n' "$UDC" > "$GADGET_UDC" 2>/dev/null || true
    # Bring up usb0 asynchronously so resume / PrepareForSleep(false) is never stalled up to 1s
    if command -v ip >/dev/null 2>&1; then
      (
        i=0
        while [ "$i" -lt 10 ]; do
          if ip link show usb0 >/dev/null 2>&1; then
            ip addr replace 172.16.42.1/24 dev usb0 2>/dev/null || true
            ip link set usb0 up 2>/dev/null || true
            break
          fi
          sleep 0.1
          i=$((i + 1))
        done
      ) </dev/null >/dev/null 2>&1 &
    fi
    ;;
esac
exit 0
