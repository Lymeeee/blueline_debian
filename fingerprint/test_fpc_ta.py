#!/usr/bin/env python3
"""
Smoke test for Pixel 3 (blueline) fpctzappfingerprint TA via /dev/qseecom_mobile.
Tests:
  1. Loading fpctzappfingerprint.mdt/.b00..b07 into QSEE TrustZone
  2. Sending Group 9 Cmd 2 (get_build_info) via SEND_MODIFIED_CMD
  3. Hardware reset (GPIO 7) + Group 10 Cmd 0 (SENSOR_INIT) + Cmd 5 (DEEP_SLEEP)
"""
import ctypes
import fcntl
import os
import struct
import sys
import time

def _IOC(d, t, nr, sz):
    return (d << 30) | (sz << 16) | (ord(t) << 8) | nr

def _IOWR(t, nr, sz): return _IOC(3, t, nr, sz)
def _IOW(t, nr, sz):  return _IOC(1, t, nr, sz)

IOC_LOAD_APP          = _IOWR('Q', 1, 68)
IOC_UNLOAD_APP        = _IOW('Q', 2, 4)
IOC_SEND_MODIFIED_CMD = _IOWR('Q', 8, 48)

def reset_fpc_gpio():
    GPIO_V2_GET_LINE_IOCTL = 0xc250b407
    GPIO_V2_LINE_GET_VALUES_IOCTL = 0xc010b40e
    GPIO_V2_LINE_SET_VALUES_IOCTL = 0xc010b40f
    FLAG_INPUT = 1 << 2
    FLAG_OUTPUT = 1 << 3

    def req_line(chip_fd, offset, flags):
        buf = bytearray(592)
        struct.pack_into("<I", buf, 0, offset)
        buf[256:264] = b"fpc-test"
        struct.pack_into("<Q", buf, 288, flags)
        struct.pack_into("<I", buf, 560, 1)
        fcntl.ioctl(chip_fd, GPIO_V2_GET_LINE_IOCTL, buf)
        return struct.unpack("<i", buf[588:592])[0]

    def set_val(fd, v):
        buf = bytearray(16)
        struct.pack_into("<QQ", buf, 0, v & 1, 1)
        fcntl.ioctl(fd, GPIO_V2_LINE_SET_VALUES_IOCTL, buf)

    def get_val(fd):
        buf = bytearray(16)
        struct.pack_into("<QQ", buf, 0, 0, 1)
        fcntl.ioctl(fd, GPIO_V2_LINE_GET_VALUES_IOCTL, buf)
        return struct.unpack("<Q", buf[:8])[0] & 1

    chip = os.open("/dev/gpiochip2", os.O_RDWR)
    irq_fd = req_line(chip, 121, FLAG_INPUT)
    rst_fd = req_line(chip, 7, FLAG_OUTPUT)
    set_val(rst_fd, 0)
    time.sleep(0.01)
    set_val(rst_fd, 1)
    time.sleep(0.01)
    irq = get_val(irq_fd)
    print(f"[GPIO] Reset pulse done, IRQ(121)={irq}")
    return chip, rst_fd, irq_fd

def send_fpc_cmd(fd, app_id, payload: bytearray):
    req = (ctypes.c_ubyte * 64)()
    rsp = (ctypes.c_ubyte * 64)()
    shared = (ctypes.c_ubyte * len(payload)).from_buffer(payload)
    # req[0..3] = payload size; req[4..7] will be patched with 32-bit phys addr
    struct.pack_into("<I", req, 0, len(payload))
    arg = bytearray(struct.pack(
        "<IIQI4xQIIQ",
        app_id,
        64, ctypes.addressof(req),
        64, ctypes.addressof(rsp),
        len(payload), 4, ctypes.addressof(shared)
    ))
    fcntl.ioctl(fd, IOC_SEND_MODIFIED_CMD, arg)
    qsee_status = struct.unpack("<i", bytes(rsp[:4]))[0]
    ta_status = struct.unpack("<i", payload[8:12])[0]
    return qsee_status, ta_status

def main():
    chip, rst_fd, irq_fd = reset_fpc_gpio()

    fd = os.open("/dev/qseecom_mobile", os.O_RDWR)
    load_arg = bytearray(68)
    name = b"fpctzappfingerprint"
    load_arg[:len(name)] = name
    print("[QSEE] Loading fpctzappfingerprint...")
    fcntl.ioctl(fd, IOC_LOAD_APP, load_arg)
    app_id = struct.unpack("<I", load_arg[64:68])[0]
    print(f"[QSEE] Loaded fpctzappfingerprint! app_id={app_id}")

    # 1. Group 9, Cmd 2: get_build_info (size=0x410, len=0x400)
    buf = bytearray(0x410)
    struct.pack_into("<IIII", buf, 0, 9, 2, 0, 0x400)
    qst, tst = send_fpc_cmd(fd, app_id, buf)
    info = buf[16:].split(b"\x00", 1)[0].decode("utf-8", errors="replace")
    print(f"[TA] get_build_info: qsee_status={qst} ta_status={tst} info={info!r}")

    # 2. Group 10, Cmd 0: SENSOR_INIT (size=0x20)
    sbuf = bytearray(0x40)
    struct.pack_into("<III", sbuf, 0, 10, 0, 0)
    qst, tst = send_fpc_cmd(fd, app_id, sbuf)
    print(f"[TA] SENSOR_INIT (10, 0): qsee_status={qst} ta_status={tst} raw={sbuf[:24].hex()}")

    # 3. Group 10, Cmd 5: DEEP_SLEEP (size=0x20)
    sbuf = bytearray(0x40)
    struct.pack_into("<III", sbuf, 0, 10, 5, 0)
    qst, tst = send_fpc_cmd(fd, app_id, sbuf)
    print(f"[TA] DEEP_SLEEP (10, 5): qsee_status={qst} ta_status={tst}")

    os.close(fd)
    os.close(rst_fd)
    os.close(irq_fd)
    os.close(chip)

if __name__ == "__main__":
    main()
