#!/usr/bin/env bash
set -euo pipefail

# Pack a standard Android Boot Image (header v0) for Google Pixel 3 (google-blueline).
# Offsets and pagesize match postmarketOS device-google-blueline/deviceinfo.
# Uses zero-dependency Python 3 to avoid broken distro mkbootimg packages (e.g. missing gki module).

KERNEL_GZ="${1:?Usage: $0 <Image.gz> <sdm845-google-blueline.dtb> <initrd.img> <output-boot.img> [cmdline]}"
DTB_FILE="${2:?Missing dtb path}"
INITRD_FILE="${3:?Missing initrd path}"
OUT_BOOTIMG="${4:?Missing output boot.img path}"
CMDLINE="${5:-root=LABEL=DEBIAN_ROOT rw rootwait console=tty0 quiet loglevel=0 systemd.show_status=false rd.systemd.show_status=false rd.udev.log_level=3 splash plymouth.force-scale=1 vt.global_cursor_default=0 fw_devlink.sync_state=timeout}"

python3 - "${KERNEL_GZ}" "${DTB_FILE}" "${INITRD_FILE}" "${OUT_BOOTIMG}" "${CMDLINE}" <<'PYEOF'
import hashlib
import struct
import sys

kernel_gz_path, dtb_path, initrd_path, out_path, cmdline = sys.argv[1:6]

PAGE_SIZE = 4096
BASE = 0x00000000
KERNEL_ADDR = BASE + 0x00008000
RAMDISK_ADDR = BASE + 0x01000000
SECOND_ADDR = BASE + 0x00000000
TAGS_ADDR = BASE + 0x00000100

with open(kernel_gz_path, "rb") as f:
    kernel_data = f.read()
with open(dtb_path, "rb") as f:
    kernel_data += f.read()
with open(initrd_path, "rb") as f:
    ramdisk_data = f.read()

def pad_page(data: bytes) -> bytes:
    rem = len(data) % PAGE_SIZE
    return data if rem == 0 else data + b"\x00" * (PAGE_SIZE - rem)

cmdline_bytes = cmdline.encode("ascii")
if len(cmdline_bytes) > 512 + 1024 - 1:
    raise ValueError("cmdline too long for Android boot image v0")
cmdline_main = cmdline_bytes[:512].ljust(512, b"\x00")
cmdline_extra = cmdline_bytes[512:].ljust(1024, b"\x00")

sha = hashlib.sha1()
sha.update(kernel_data)
sha.update(struct.pack("<I", len(kernel_data)))
sha.update(ramdisk_data)
sha.update(struct.pack("<I", len(ramdisk_data)))
sha.update(b"")
sha.update(struct.pack("<I", 0))
boot_id = sha.digest().ljust(32, b"\x00")

header = struct.pack(
    "<8s10I16s512s32s1024s",
    b"ANDROID!",
    len(kernel_data),
    KERNEL_ADDR,
    len(ramdisk_data),
    RAMDISK_ADDR,
    0,
    SECOND_ADDR,
    TAGS_ADDR,
    PAGE_SIZE,
    0,  # header_version = 0
    0,  # os_version = 0
    b"\x00" * 16,
    cmdline_main,
    boot_id,
    cmdline_extra,
)

with open(out_path, "wb") as f:
    f.write(pad_page(header))
    f.write(pad_page(kernel_data))
    f.write(pad_page(ramdisk_data))
PYEOF

ls -lh "${OUT_BOOTIMG}"
