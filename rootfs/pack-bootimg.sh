#!/usr/bin/env bash
set -euo pipefail

# Pack an Android boot.img for Google Pixel 3 (google-blueline)
# Offsets and pagesize match postmarketOS device-google-blueline/deviceinfo.

KERNEL_GZ="${1:?Usage: $0 <Image.gz> <sdm845-google-blueline.dtb> <initrd.img> <output-boot.img> [cmdline]}"
DTB_FILE="${2:?Missing dtb path}"
INITRD_FILE="${3:?Missing initrd path}"
OUT_BOOTIMG="${4:?Missing output boot.img path}"
CMDLINE="${5:-root=LABEL=DEBIAN_ROOT rw rootwait console=tty0 console=ttyMSM0,115200n8}"

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "${TMP_DIR}"' EXIT

KERNEL_DTB="${TMP_DIR}/Image.gz-dtb"
cat "${KERNEL_GZ}" "${DTB_FILE}" > "${KERNEL_DTB}"

MKBOOTIMG_BIN=""
if command -v mkbootimg >/dev/null 2>&1; then
  MKBOOTIMG_BIN="mkbootimg"
elif [ -x /usr/bin/mkbootimg ]; then
  MKBOOTIMG_BIN="/usr/bin/mkbootimg"
else
  echo "ERROR: mkbootimg not found in PATH." >&2
  exit 1
fi

"${MKBOOTIMG_BIN}" \
  --kernel "${KERNEL_DTB}" \
  --ramdisk "${INITRD_FILE}" \
  --cmdline "${CMDLINE}" \
  --base 0x00000000 \
  --kernel_offset 0x00008000 \
  --ramdisk_offset 0x01000000 \
  --second_offset 0x00000000 \
  --tags_offset 0x00000100 \
  --pagesize 4096 \
  -o "${OUT_BOOTIMG}"

ls -lh "${OUT_BOOTIMG}"
