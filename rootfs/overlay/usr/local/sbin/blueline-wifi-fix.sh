#!/bin/sh
# Delay ath10k_snoc load until Qualcomm MPSS (4080000.remoteproc) has stabilized,
# avoiding boot-time XPU violations and wlan-msa unmap crashes (-22 / -110).
set -eu

MODEM_STATE=""
for p in /sys/class/remoteproc/remoteproc*; do
  if [ -r "$p/name" ] && [ "$(cat "$p/name")" = "4080000.remoteproc" ]; then
    MODEM_STATE="$p/state"
    break
  fi
done

if [ -n "$MODEM_STATE" ]; then
  stable=0
  i=0
  while [ "$i" -lt 30 ]; do
    state="$(cat "$MODEM_STATE" 2>/dev/null || true)"
    if [ "$state" = "running" ]; then
      stable=$((stable + 1))
      [ "$stable" -ge 5 ] && break
    else
      stable=0
    fi
    sleep 1
    i=$((i + 1))
  done
else
  sleep 5
fi

for attempt in 1 2 3; do
  if [ -d /sys/class/net/wlan0 ]; then
    exit 0
  fi
  modprobe -r ath10k_snoc 2>/dev/null || true
  sleep 1
  modprobe ath10k_snoc || true
  w=0
  while [ "$w" -lt 10 ]; do
    [ -d /sys/class/net/wlan0 ] && exit 0
    sleep 1
    w=$((w + 1))
  done
done
