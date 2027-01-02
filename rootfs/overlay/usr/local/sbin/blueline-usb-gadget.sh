#!/usr/bin/env bash
set -euo pipefail

# Pixel 3 (blueline) USB-C ConfigFS Swiss-Army-Knife Gadget Controller.
# Modes:
#   ncm      - USB NCM Ethernet (172.16.42.1/24, default recovery SSH)
#   storage  - Bootable USB Mass Storage (ISO/IMG from ~/USB-ISO or /var/lib/blueline/usb-iso.img) + NCM
#   hid      - USB HID Keyboard + Mouse (/dev/hidg0, /dev/hidg1) + NCM
#   uvc      - USB UVC Webcam (720p/1080p MJPEG/YUYV) + NCM
#   off      - Unbind UDC (charge-only / minimum idle power)

GADGET_DIR="/sys/kernel/config/usb_gadget/blueline"
STATE_FILE="/var/lib/blueline/usb-mode"
DEFAULT_ISO="/var/lib/blueline/usb-iso.img"

MODE="${1:-}"
ISO_ARG="${2:-}"
if [ -z "${MODE}" ]; then
  if [ -r "${STATE_FILE}" ]; then
    MODE="$(tr -d ' \t\r\n' < "${STATE_FILE}" | tr '[:upper:]' '[:lower:]')"
  else
    MODE="ncm"
  fi
fi

case "${MODE}" in
  ncm|storage|hid|uvc|off) ;;
  *)
    echo "Usage: $0 [ncm|storage|hid|uvc|off]" >&2
    exit 2
    ;;
esac

mkdir -p /var/lib/blueline
printf '%s\n' "${MODE}" > "${STATE_FILE}"
chgrp plugdev "${STATE_FILE}" 2>/dev/null || true
chmod 0664 "${STATE_FILE}" 2>/dev/null || true

modprobe libcomposite || true
mountpoint -q /sys/kernel/config || mount -t configfs none /sys/kernel/config

UDC="$(ls /sys/class/udc 2>/dev/null | head -n1 || true)"
if [ -z "${UDC}" ]; then
  echo "No UDC found, skipping USB gadget setup." >&2
  exit 0
fi

teardown_gadget() {
  [ -d "${GADGET_DIR}" ] || return 0
  printf '\n' > "${GADGET_DIR}/UDC" 2>/dev/null || true
  rm -f "${GADGET_DIR}"/configs/c.1/*.usb* 2>/dev/null || true
  # Clean UVC configfs subtrees if present
  if [ -d "${GADGET_DIR}/functions/uvc.usb0" ]; then
    rm -f "${GADGET_DIR}/functions/uvc.usb0/streaming/header/h/m" 2>/dev/null || true
    rm -f "${GADGET_DIR}/functions/uvc.usb0/streaming/header/h/u" 2>/dev/null || true
    rm -f "${GADGET_DIR}/functions/uvc.usb0/streaming/class/fs/h" 2>/dev/null || true
    rm -f "${GADGET_DIR}/functions/uvc.usb0/streaming/class/hs/h" 2>/dev/null || true
    rm -f "${GADGET_DIR}/functions/uvc.usb0/streaming/class/ss/h" 2>/dev/null || true
    rm -f "${GADGET_DIR}/functions/uvc.usb0/control/class/fs/h" 2>/dev/null || true
    rm -f "${GADGET_DIR}/functions/uvc.usb0/control/class/ss/h" 2>/dev/null || true
    rmdir "${GADGET_DIR}/functions/uvc.usb0/streaming/mjpeg/m/1080p" 2>/dev/null || true
    rmdir "${GADGET_DIR}/functions/uvc.usb0/streaming/mjpeg/m/720p" 2>/dev/null || true
    rmdir "${GADGET_DIR}/functions/uvc.usb0/streaming/mjpeg/m" 2>/dev/null || true
    rmdir "${GADGET_DIR}/functions/uvc.usb0/streaming/header/h" 2>/dev/null || true
    rmdir "${GADGET_DIR}/functions/uvc.usb0/control/header/h" 2>/dev/null || true
    rmdir "${GADGET_DIR}/functions/uvc.usb0" 2>/dev/null || true
  fi
  for f in ncm.usb0 mass_storage.usb0 hid.usb0 hid.usb1; do
    rmdir "${GADGET_DIR}/functions/${f}" 2>/dev/null || true
  done
  rmdir "${GADGET_DIR}/configs/c.1/strings/0x409" 2>/dev/null || true
  rmdir "${GADGET_DIR}/configs/c.1" 2>/dev/null || true
  rmdir "${GADGET_DIR}/strings/0x409" 2>/dev/null || true
  rmdir "${GADGET_DIR}" 2>/dev/null || true
}

allow_usb_autosuspend() {
  for ctrl in \
    /sys/bus/platform/devices/a6f8800.usb/a600000.usb/power/control \
    /sys/bus/platform/devices/a6f8800.usb/power/control
  do
    [ -w "${ctrl}" ] && printf 'auto\n' > "${ctrl}" 2>/dev/null || true
  done
}

teardown_gadget

if [ "${MODE}" = "off" ]; then
  allow_usb_autosuspend
  exit 0
fi

mkdir -p "${GADGET_DIR}"
cd "${GADGET_DIR}"

echo 0x18d1 > idVendor
case "${MODE}" in
  ncm)     echo 0x4ee7 > idProduct; PROD="Pixel 3 Debian USB Network";    CFG="NCM Network" ;;
  storage) echo 0x4ee8 > idProduct; PROD="Pixel 3 Debian Rescue Drive";   CFG="Mass Storage + NCM" ;;
  hid)     echo 0x4ee9 > idProduct; PROD="Pixel 3 Debian USB HID";        CFG="HID Keyboard/Mouse + NCM" ;;
  uvc)     echo 0x4eea > idProduct; PROD="Pixel 3 Debian UVC Camera";     CFG="UVC Webcam + NCM" ;;
esac
echo 0x0100 > bcdDevice
echo 0x0300 > bcdUSB
# Composite IAD descriptor hints (required for multi-function Windows/macOS/Linux enumeration)
echo 0xEF > bDeviceClass
echo 0x02 > bDeviceSubClass
echo 0x01 > bDeviceProtocol

mkdir -p strings/0x409
echo "blueline-debian" > strings/0x409/serialnumber
echo "Google" > strings/0x409/manufacturer
echo "${PROD}" > strings/0x409/product

mkdir -p configs/c.1/strings/0x409
echo "${CFG}" > configs/c.1/strings/0x409/configuration
echo 250 > configs/c.1/MaxPower

# Always keep NCM network attached so SSH recovery at 172.16.42.1 remains available
mkdir -p functions/ncm.usb0
ln -sf functions/ncm.usb0 configs/c.1/

case "${MODE}" in
  storage)
    ISO_PATH=""
    if [ -n "${ISO_ARG}" ] && [ -f "${ISO_ARG}" ]; then
      ISO_PATH="${ISO_ARG}"
    else
      for cand in /home/debian/USB-ISO/*.iso /home/debian/USB-ISO/*.img "${DEFAULT_ISO}"; do
        if [ -f "${cand}" ]; then
          ISO_PATH="${cand}"
          break
        fi
      done
    fi
    mkdir -p functions/mass_storage.usb0
    echo 1 > functions/mass_storage.usb0/stall
    echo 1 > functions/mass_storage.usb0/lun.0/removable
    if [ -n "${ISO_PATH}" ]; then
      case "${ISO_PATH}" in
        *.iso)
          echo 1 > functions/mass_storage.usb0/lun.0/cdrom
          echo 1 > functions/mass_storage.usb0/lun.0/ro
          ;;
        *)
          echo 0 > functions/mass_storage.usb0/lun.0/cdrom
          echo 0 > functions/mass_storage.usb0/lun.0/ro
          ;;
      esac
      echo "${ISO_PATH}" > functions/mass_storage.usb0/lun.0/file
    else
      echo 1 > functions/mass_storage.usb0/lun.0/ro
    fi
    ln -sf functions/mass_storage.usb0 configs/c.1/
    ;;

  hid)
    # Standard USB HID Boot Keyboard (/dev/hidg0)
    mkdir -p functions/hid.usb0
    echo 1 > functions/hid.usb0/protocol
    echo 1 > functions/hid.usb0/subclass
    echo 8 > functions/hid.usb0/report_length
    printf '\x05\x01\x09\x06\xa1\x01\x05\x07\x19\xe0\x29\xe7\x15\x00\x25\x01\x75\x01\x95\x08\x81\x02\x95\x01\x75\x08\x81\x03\x95\x05\x75\x01\x05\x08\x19\x01\x29\x05\x91\x02\x95\x01\x75\x03\x91\x03\x95\x06\x75\x08\x15\x00\x25\x65\x05\x07\x19\x00\x29\x65\x81\x00\xc0' \
      > functions/hid.usb0/report_desc
    ln -sf functions/hid.usb0 configs/c.1/

    # Standard USB HID 3-Button Relative Mouse (/dev/hidg1)
    mkdir -p functions/hid.usb1
    echo 2 > functions/hid.usb1/protocol
    echo 1 > functions/hid.usb1/subclass
    echo 4 > functions/hid.usb1/report_length
    printf '\x05\x01\x09\x02\xa1\x01\x09\x01\xa1\x00\x05\x09\x19\x01\x29\x03\x15\x00\x25\x01\x95\x03\x75\x01\x81\x02\x95\x01\x75\x05\x81\x03\x05\x01\x09\x30\x09\x31\x09\x38\x15\x81\x25\x7f\x75\x08\x95\x03\x81\x06\xc0\xc0' \
      > functions/hid.usb1/report_desc
    ln -sf functions/hid.usb1 configs/c.1/
    ;;

  uvc)
    if mkdir -p functions/uvc.usb0 2>/dev/null; then
      mkdir -p functions/uvc.usb0/control/header/h
      ln -sf functions/uvc.usb0/control/header/h functions/uvc.usb0/control/class/fs/h
      ln -sf functions/uvc.usb0/control/header/h functions/uvc.usb0/control/class/ss/h

      mkdir -p functions/uvc.usb0/streaming/mjpeg/m/720p
      cat <<'EOF' > functions/uvc.usb0/streaming/mjpeg/m/720p/dwFrameInterval
166666
333333
EOF
      echo 1280 > functions/uvc.usb0/streaming/mjpeg/m/720p/wWidth
      echo 720 > functions/uvc.usb0/streaming/mjpeg/m/720p/wHeight
      echo 1843200 > functions/uvc.usb0/streaming/mjpeg/m/720p/dwMaxVideoFrameBufferSize
      echo 55296000 > functions/uvc.usb0/streaming/mjpeg/m/720p/dwMinBitRate
      echo 110592000 > functions/uvc.usb0/streaming/mjpeg/m/720p/dwMaxBitRate

      mkdir -p functions/uvc.usb0/streaming/mjpeg/m/1080p
      cat <<'EOF' > functions/uvc.usb0/streaming/mjpeg/m/1080p/dwFrameInterval
333333
EOF
      echo 1920 > functions/uvc.usb0/streaming/mjpeg/m/1080p/wWidth
      echo 1080 > functions/uvc.usb0/streaming/mjpeg/m/1080p/wHeight
      echo 4147200 > functions/uvc.usb0/streaming/mjpeg/m/1080p/dwMaxVideoFrameBufferSize
      echo 80000000 > functions/uvc.usb0/streaming/mjpeg/m/1080p/dwMinBitRate
      echo 160000000 > functions/uvc.usb0/streaming/mjpeg/m/1080p/dwMaxBitRate

      mkdir -p functions/uvc.usb0/streaming/header/h
      ln -sf functions/uvc.usb0/streaming/mjpeg/m functions/uvc.usb0/streaming/header/h/m
      ln -sf functions/uvc.usb0/streaming/header/h functions/uvc.usb0/streaming/class/fs/h
      ln -sf functions/uvc.usb0/streaming/header/h functions/uvc.usb0/streaming/class/hs/h
      ln -sf functions/uvc.usb0/streaming/header/h functions/uvc.usb0/streaming/class/ss/h

      echo 3072 > functions/uvc.usb0/streaming_maxpacket 2>/dev/null || true
      echo 15 > functions/uvc.usb0/streaming_maxburst 2>/dev/null || true
      ln -sf functions/uvc.usb0 configs/c.1/
    else
      echo "UVC configfs function unavailable in current kernel; falling back to NCM only." >&2
    fi
    ;;
esac

echo "${UDC}" > UDC
allow_usb_autosuspend

sleep 0.5
if ip link show usb0 >/dev/null 2>&1; then
  ip addr replace 172.16.42.1/24 dev usb0
  ip link set usb0 up
fi
if [ "${MODE}" = "hid" ]; then
  for dev in /dev/hidg0 /dev/hidg1; do
    [ -e "${dev}" ] && chgrp plugdev "${dev}" && chmod 0660 "${dev}" || true
  done
fi
