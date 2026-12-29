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
  wlfw_stable=0
  i=0
  has_qrtr=0
  command -v qrtr-lookup >/dev/null 2>&1 && has_qrtr=1
  while [ "$i" -lt 45 ]; do
    state="$(cat "$MODEM_STATE" 2>/dev/null || true)"
    if [ "$state" = "running" ]; then
      stable=$((stable + 1))
      if [ "$has_qrtr" -eq 1 ]; then
        if qrtr-lookup 2>/dev/null | grep -q '^[[:space:]]*69[[:space:]]'; then
          wlfw_stable=$((wlfw_stable + 1))
          [ "$wlfw_stable" -ge 3 ] && break
        else
          wlfw_stable=0
        fi
      elif [ "$stable" -ge 10 ]; then
        break
      fi
    else
      stable=0
      wlfw_stable=0
    fi
    sleep 1
    i=$((i + 1))
  done
else
  sleep 5
fi

if [ -d /sys/class/net/wlan0 ]; then
  exit 0
fi

# Never modprobe -r ath10k_snoc mid-handshake: MPSS wlfw rejects a second HOST_CAP with QMI error 90.
modprobe ath10k_snoc || true
w=0
while [ "$w" -lt 15 ]; do
  [ -d /sys/class/net/wlan0 ] && exit 0
  sleep 1
  w=$((w + 1))
done
