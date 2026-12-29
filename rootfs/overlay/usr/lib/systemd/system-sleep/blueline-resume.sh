#!/bin/sh
# Post-s2idle touchscreen recovery and IRQ affinity restoration on Google Pixel 3 (blueline).
# Kernel patch 0017 handles normal stmfts5 resume in-driver; only reload as a fallback
# if stmfts is missing/unbound, avoiding 300ms+ reload overhead on every wake.
case "$1" in
  post)
    if ! ls /sys/bus/i2c/drivers/stmfts/*-0049 >/dev/null 2>&1; then
      modprobe -r stmfts 2>/dev/null || true
      sleep 0.2
      modprobe stmfts 2>/dev/null || true
    fi
    # Ensure touchscreen IRQ remains pinned to Gold CPU 5
    irq="$(awk '$NF == "stmfts_irq" {gsub(":", "", $1); print $1; exit}' /proc/interrupts)"
    [ -n "$irq" ] && echo 5 > "/proc/irq/$irq/smp_affinity_list" 2>/dev/null || true
    # Re-sync persistent charge limit / bypass state after resume
    if [ -x /usr/libexec/blueline-charger ]; then
      /usr/libexec/blueline-charger apply 2>/dev/null || true
    fi
    ;;
esac
exit 0
