#!/bin/sh
# Reload stmfts touchscreen after s2idle suspend/resume on Google Pixel 3 (blueline)
case "$1" in
  post)
    modprobe -r stmfts 2>/dev/null || true
    sleep 0.3
    modprobe stmfts 2>/dev/null || true
    # Re-pin touchscreen IRQ to Gold CPU 5 after module reload
    irq="$(awk '$NF == "stmfts_irq" {gsub(":", "", $1); print $1; exit}' /proc/interrupts)"
    [ -n "$irq" ] && echo 5 > "/proc/irq/$irq/smp_affinity_list" 2>/dev/null || true
    ;;
esac
exit 0
