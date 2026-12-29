#!/usr/bin/env bash
set -euo pipefail

# Bring up a USB NCM Ethernet gadget on Pixel 3 for SSH/recovery over USB.
# Host side will get a USB network interface; device IP is 172.16.42.1/24.

GADGET_DIR="/sys/kernel/config/usb_gadget/blueline"
if [ -d "${GADGET_DIR}" ]; then
  exit 0
fi

modprobe libcomposite || true
mountpoint -q /sys/kernel/config || mount -t configfs none /sys/kernel/config

UDC="$(ls /sys/class/udc 2>/dev/null | head -n1 || true)"
if [ -z "${UDC}" ]; then
  echo "No UDC found, skipping USB gadget setup." >&2
  exit 0
fi

mkdir -p "${GADGET_DIR}"
cd "${GADGET_DIR}"

echo 0x18d1 > idVendor
echo 0x4ee7 > idProduct
echo 0x0100 > bcdDevice
echo 0x0300 > bcdUSB

mkdir -p strings/0x409
echo "blueline-debian" > strings/0x409/serialnumber
echo "Google" > strings/0x409/manufacturer
echo "Pixel 3 Debian USB Network" > strings/0x409/product

mkdir -p configs/c.1/strings/0x409
echo "NCM Network" > configs/c.1/strings/0x409/configuration
echo 250 > configs/c.1/MaxPower

mkdir -p functions/ncm.usb0
ln -sf functions/ncm.usb0 configs/c.1/

echo "${UDC}" > UDC

# Allow dwc3-qcom controllers to enter runtime suspend when no host is attached
for ctrl in \
  /sys/bus/platform/devices/a6f8800.usb/a600000.usb/power/control \
  /sys/bus/platform/devices/a6f8800.usb/power/control
do
  [ -w "${ctrl}" ] && printf 'auto\n' > "${ctrl}" 2>/dev/null || true
done

sleep 1
if ip link show usb0 >/dev/null 2>&1; then
  ip addr replace 172.16.42.1/24 dev usb0
  ip link set usb0 up
fi
