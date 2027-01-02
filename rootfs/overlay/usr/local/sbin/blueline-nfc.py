#!/usr/bin/env python3
"""Demand-driven NXP PN557 NFC tag scanner for Google Pixel 3 (blueline).

Controlled by /var/lib/blueline/nfc ("on" / "off", default "off").
- When OFF: powers down PN557 via NFC_CMD_DEV_DOWN (0 mA, zero wakeups) and exits.
- When ON: speaks Linux Generic Netlink ("nfc") directly to bring up nfc0,
  poll ISO14443-A/B, MIFARE, FeliCa, and ISO15693 tags, trigger a crisp
  CS40L20 double-tap haptic on tag detect, and publish JSON status to
  /run/blueline-nfc.status.
"""

import errno
import json
import os
import select
import signal
import socket
import struct
import subprocess
import sys
import time

STATE_FILE = "/var/lib/blueline/nfc"
STATUS_FILE = "/run/blueline-nfc.status"
HAPTIC_BIN = "/usr/local/bin/blueline-haptic"

AF_NETLINK = 16
NETLINK_GENERIC = 16
SOL_NETLINK = 270
NETLINK_ADD_MEMBERSHIP = 1

NLMSG_ERROR = 2
NLMSG_DONE = 3
NLM_F_REQUEST = 0x01
NLM_F_ACK = 0x04
NLM_F_DUMP = 0x300

GENL_ID_CTRL = 0x10
CTRL_CMD_GETFAMILY = 3
CTRL_ATTR_FAMILY_ID = 1
CTRL_ATTR_FAMILY_NAME = 2
CTRL_ATTR_MCAST_GROUPS = 7
CTRL_ATTR_MCAST_GRP_NAME = 1
CTRL_ATTR_MCAST_GRP_ID = 2

NFC_GENL_NAME = b"nfc"
NFC_GENL_VERSION = 1
NFC_GENL_MCAST_EVENT_NAME = b"events"

NFC_CMD_GET_DEVICE = 1
NFC_CMD_DEV_UP = 2
NFC_CMD_DEV_DOWN = 3
NFC_CMD_START_POLL = 6
NFC_CMD_STOP_POLL = 7
NFC_CMD_GET_TARGET = 8
NFC_EVENT_TARGETS_FOUND = 9
NFC_EVENT_TARGET_LOST = 12

NFC_ATTR_DEVICE_INDEX = 1
NFC_ATTR_DEVICE_NAME = 2
NFC_ATTR_PROTOCOLS = 3
NFC_ATTR_TARGET_INDEX = 4
NFC_ATTR_TARGET_SENS_RES = 5
NFC_ATTR_TARGET_SEL_RES = 6
NFC_ATTR_TARGET_NFCID1 = 7
NFC_ATTR_TARGET_SENSB_RES = 8
NFC_ATTR_TARGET_SENSF_RES = 9
NFC_ATTR_DEVICE_POWERED = 12
NFC_ATTR_IM_PROTOCOLS = 13
NFC_ATTR_TARGET_ISO15693_DSFID = 26
NFC_ATTR_TARGET_ISO15693_UID = 27
NFC_ATTR_TARGET_ATS = 32

NFC_PROTO_JEWEL_MASK = 1 << 1
NFC_PROTO_MIFARE_MASK = 1 << 2
NFC_PROTO_FELICA_MASK = 1 << 3
NFC_PROTO_ISO14443_MASK = 1 << 4
NFC_PROTO_NFC_DEP_MASK = 1 << 5
NFC_PROTO_ISO14443_B_MASK = 1 << 6
NFC_PROTO_ISO15693_MASK = 1 << 7

POLL_PROTOCOLS = (
    NFC_PROTO_ISO14443_MASK
    | NFC_PROTO_MIFARE_MASK
    | NFC_PROTO_FELICA_MASK
    | NFC_PROTO_ISO14443_B_MASK
    | NFC_PROTO_ISO15693_MASK
    | NFC_PROTO_JEWEL_MASK
)

RUNNING = True


def on_signal(_signum, _frame):
    global RUNNING
    RUNNING = False


def is_enabled() -> bool:
    try:
        with open(STATE_FILE, "r", encoding="utf-8") as f:
            return f.read().strip().lower() in ("1", "on", "true", "enabled")
    except OSError:
        return False


def write_status(payload: dict) -> None:
    tmp = f"{STATUS_FILE}.tmp.{os.getpid()}"
    try:
        with open(tmp, "w", encoding="utf-8") as f:
            json.dump(payload, f, ensure_ascii=False)
        os.chmod(tmp, 0o644)
        os.replace(tmp, STATUS_FILE)
    except OSError:
        pass


def play_haptic() -> None:
    if os.path.exists(HAPTIC_BIN):
        try:
            subprocess.Popen(
                [HAPTIC_BIN, "double"],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
        except OSError:
            pass


def pack_nla(attr_type: int, payload: bytes) -> bytes:
    nla_len = 4 + len(payload)
    pad = (4 - (nla_len % 4)) % 4
    return struct.pack("<HH", nla_len, attr_type) + payload + (b"\x00" * pad)


def parse_nlas(buf: bytes) -> dict[int, bytes]:
    attrs: dict[int, bytes] = {}
    off = 0
    total = len(buf)
    while off + 4 <= total:
        nla_len, nla_type = struct.unpack_from("<HH", buf, off)
        if nla_len < 4 or off + nla_len > total:
            break
        attrs[nla_type & 0x3FFF] = buf[off + 4 : off + nla_len]
        off += (nla_len + 3) & ~3
    return attrs


class NfcNetlink:
    def __init__(self):
        self.seq = 0
        self.cmd_sock = socket.socket(AF_NETLINK, socket.SOCK_RAW, NETLINK_GENERIC)
        self.cmd_sock.bind((0, 0))
        self.cmd_sock.settimeout(3.0)
        self.pid = self.cmd_sock.getsockname()[0]
        self.family_id, self.event_group = self._resolve_family()
        self.evt_sock = socket.socket(AF_NETLINK, socket.SOCK_RAW, NETLINK_GENERIC)
        self.evt_sock.bind((0, 0))
        if self.event_group is not None:
            self.evt_sock.setsockopt(
                SOL_NETLINK, NETLINK_ADD_MEMBERSHIP, struct.pack("<I", self.event_group)
            )

    def close(self) -> None:
        for sock in (self.evt_sock, self.cmd_sock):
            try:
                sock.close()
            except OSError:
                pass

    def _send_and_recv(
        self, msg_type: int, flags: int, genl_cmd: int, version: int, attrs: bytes
    ) -> list[tuple[int, dict[int, bytes]]]:
        self.seq += 1
        seq = self.seq
        body = struct.pack("<BBH", genl_cmd, version, 0) + attrs
        hdr = struct.pack("<IHHII", 16 + len(body), msg_type, flags, seq, self.pid)
        self.cmd_sock.send(hdr + body)

        replies: list[tuple[int, dict[int, bytes]]] = []
        is_dump = (flags & NLM_F_DUMP) == NLM_F_DUMP
        while True:
            data = self.cmd_sock.recv(16384)
            off = 0
            while off + 16 <= len(data):
                nl_len, nl_type, _nl_flags, nl_seq, _nl_pid = struct.unpack_from(
                    "<IHHII", data, off
                )
                if nl_len < 16 or off + nl_len > len(data):
                    break
                msg = data[off + 16 : off + nl_len]
                off += (nl_len + 3) & ~3
                if nl_seq != seq:
                    continue
                if nl_type == NLMSG_ERROR:
                    err = struct.unpack_from("<i", msg, 0)[0]
                    if err == 0:
                        return replies
                    raise OSError(-err, os.strerror(-err))
                if nl_type == NLMSG_DONE:
                    return replies
                if len(msg) >= 4:
                    rcmd = msg[0]
                    replies.append((rcmd, parse_nlas(msg[4:])))
                    if not is_dump and not (flags & NLM_F_ACK):
                        return replies

    def _resolve_family(self) -> tuple[int, int | None]:
        attrs = pack_nla(CTRL_ATTR_FAMILY_NAME, NFC_GENL_NAME + b"\x00")
        replies = self._send_and_recv(
            GENL_ID_CTRL, NLM_F_REQUEST, CTRL_CMD_GETFAMILY, 1, attrs
        )
        if not replies:
            raise RuntimeError("Linux NFC Generic Netlink family not found")
        _, r = replies[0]
        fam_id = struct.unpack("<H", r[CTRL_ATTR_FAMILY_ID][:2])[0]
        event_gid = None
        if CTRL_ATTR_MCAST_GROUPS in r:
            groups = parse_nlas(r[CTRL_ATTR_MCAST_GROUPS])
            for gblob in groups.values():
                ga = parse_nlas(gblob)
                gname = ga.get(CTRL_ATTR_MCAST_GRP_NAME, b"").rstrip(b"\x00")
                if gname == NFC_GENL_MCAST_EVENT_NAME and CTRL_ATTR_MCAST_GRP_ID in ga:
                    event_gid = struct.unpack("<I", ga[CTRL_ATTR_MCAST_GRP_ID][:4])[0]
        return fam_id, event_gid

    def get_devices(self) -> list[dict]:
        replies = self._send_and_recv(
            self.family_id,
            NLM_F_REQUEST | NLM_F_DUMP,
            NFC_CMD_GET_DEVICE,
            NFC_GENL_VERSION,
            b"",
        )
        devs = []
        for _, a in replies:
            if NFC_ATTR_DEVICE_INDEX not in a:
                continue
            devs.append(
                {
                    "index": struct.unpack("<I", a[NFC_ATTR_DEVICE_INDEX][:4])[0],
                    "name": a.get(NFC_ATTR_DEVICE_NAME, b"nfc0")
                    .rstrip(b"\x00")
                    .decode("ascii", errors="replace"),
                    "protocols": struct.unpack("<I", a.get(NFC_ATTR_PROTOCOLS, b"\x00\x00\x00\x00")[:4])[0],
                    "powered": bool(a.get(NFC_ATTR_DEVICE_POWERED, b"\x00")[0]),
                }
            )
        return devs

    def dev_up(self, dev_idx: int) -> None:
        attrs = pack_nla(NFC_ATTR_DEVICE_INDEX, struct.pack("<I", dev_idx))
        try:
            self._send_and_recv(
                self.family_id,
                NLM_F_REQUEST | NLM_F_ACK,
                NFC_CMD_DEV_UP,
                NFC_GENL_VERSION,
                attrs,
            )
        except OSError as exc:
            if exc.errno != errno.EALREADY:
                raise

    def dev_down(self, dev_idx: int) -> None:
        attrs = pack_nla(NFC_ATTR_DEVICE_INDEX, struct.pack("<I", dev_idx))
        try:
            self._send_and_recv(
                self.family_id,
                NLM_F_REQUEST | NLM_F_ACK,
                NFC_CMD_DEV_DOWN,
                NFC_GENL_VERSION,
                attrs,
            )
        except OSError:
            pass

    def start_poll(self, dev_idx: int, protocols: int) -> None:
        attrs = pack_nla(NFC_ATTR_DEVICE_INDEX, struct.pack("<I", dev_idx)) + pack_nla(
            NFC_ATTR_IM_PROTOCOLS, struct.pack("<I", protocols)
        )
        try:
            self._send_and_recv(
                self.family_id,
                NLM_F_REQUEST | NLM_F_ACK,
                NFC_CMD_START_POLL,
                NFC_GENL_VERSION,
                attrs,
            )
        except OSError as exc:
            if exc.errno != errno.EBUSY:
                raise

    def stop_poll(self, dev_idx: int) -> None:
        attrs = pack_nla(NFC_ATTR_DEVICE_INDEX, struct.pack("<I", dev_idx))
        try:
            self._send_and_recv(
                self.family_id,
                NLM_F_REQUEST | NLM_F_ACK,
                NFC_CMD_STOP_POLL,
                NFC_GENL_VERSION,
                attrs,
            )
        except OSError:
            pass

    def get_targets(self, dev_idx: int) -> list[dict[int, bytes]]:
        attrs = pack_nla(NFC_ATTR_DEVICE_INDEX, struct.pack("<I", dev_idx))
        replies = self._send_and_recv(
            self.family_id,
            NLM_F_REQUEST | NLM_F_DUMP,
            NFC_CMD_GET_TARGET,
            NFC_GENL_VERSION,
            attrs,
        )
        return [a for _, a in replies]


def format_hex(blob: bytes) -> str:
    return ":".join(f"{b:02X}" for b in blob)


def describe_target(attrs: dict[int, bytes]) -> dict:
    proto_mask = (
        struct.unpack("<I", attrs[NFC_ATTR_PROTOCOLS][:4])[0]
        if NFC_ATTR_PROTOCOLS in attrs and len(attrs[NFC_ATTR_PROTOCOLS]) >= 4
        else 0
    )
    protos = []
    if proto_mask & NFC_PROTO_ISO14443_MASK:
        protos.append("ISO14443-A")
    if proto_mask & NFC_PROTO_MIFARE_MASK:
        protos.append("MIFARE")
    if proto_mask & NFC_PROTO_FELICA_MASK:
        protos.append("FeliCa")
    if proto_mask & NFC_PROTO_ISO14443_B_MASK:
        protos.append("ISO14443-B")
    if proto_mask & NFC_PROTO_ISO15693_MASK:
        protos.append("ISO15693")
    if proto_mask & NFC_PROTO_JEWEL_MASK:
        protos.append("Jewel")
    if proto_mask & NFC_PROTO_NFC_DEP_MASK:
        protos.append("NFC-DEP")

    uid = ""
    if NFC_ATTR_TARGET_NFCID1 in attrs and attrs[NFC_ATTR_TARGET_NFCID1]:
        uid = format_hex(attrs[NFC_ATTR_TARGET_NFCID1])
    elif NFC_ATTR_TARGET_ISO15693_UID in attrs and attrs[NFC_ATTR_TARGET_ISO15693_UID]:
        uid = format_hex(attrs[NFC_ATTR_TARGET_ISO15693_UID][::-1])
    elif NFC_ATTR_TARGET_SENSF_RES in attrs and len(attrs[NFC_ATTR_TARGET_SENSF_RES]) >= 10:
        uid = format_hex(attrs[NFC_ATTR_TARGET_SENSF_RES][2:10])
    elif NFC_ATTR_TARGET_SENSB_RES in attrs and len(attrs[NFC_ATTR_TARGET_SENSB_RES]) >= 5:
        uid = format_hex(attrs[NFC_ATTR_TARGET_SENSB_RES][1:5])

    atqa = None
    if NFC_ATTR_TARGET_SENS_RES in attrs and len(attrs[NFC_ATTR_TARGET_SENS_RES]) >= 2:
        atqa = f"{struct.unpack('<H', attrs[NFC_ATTR_TARGET_SENS_RES][:2])[0]:04X}"

    sak = None
    if NFC_ATTR_TARGET_SEL_RES in attrs and len(attrs[NFC_ATTR_TARGET_SEL_RES]) >= 1:
        sak = f"{attrs[NFC_ATTR_TARGET_SEL_RES][0]:02X}"

    return {
        "uid": uid or "UNKNOWN",
        "protocol": " / ".join(protos) if protos else f"0x{proto_mask:x}",
        "atqa": atqa,
        "sak": sak,
    }


def ensure_modules() -> None:
    for mod in ("nfc", "nci", "nxp_nci", "nxp_nci_i2c"):
        subprocess.run(
            ["modprobe", "-q", mod],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            check=False,
        )


def run() -> int:
    signal.signal(signal.SIGTERM, on_signal)
    signal.signal(signal.SIGINT, on_signal)

    if not is_enabled():
        write_status({"state": "off"})
        return 0

    ensure_modules()
    nl = None
    dev_idx = None
    try:
        nl = NfcNetlink()
        devs = nl.get_devices()
        if not devs:
            write_status({"state": "error", "error": "未检测到 NXP PN557 NFC 适配器"})
            return 1

        dev = devs[0]
        dev_idx = dev["index"]
        dev_name = dev["name"]
        poll_mask = (dev["protocols"] & POLL_PROTOCOLS) or POLL_PROTOCOLS

        nl.dev_up(dev_idx)
        nl.start_poll(dev_idx, poll_mask)
        card_count = 0
        last_tag: dict | None = None
        write_status(
            {
                "state": "polling",
                "device": dev_name,
                "card_count": 0,
            }
        )

        while RUNNING and is_enabled():
            rlist, _, _ = select.select([nl.evt_sock], [], [], 0.5)
            if not rlist:
                continue
            data = nl.evt_sock.recv(16384)
            off = 0
            found = False
            while off + 16 <= len(data):
                nl_len, nl_type, _, _, _ = struct.unpack_from("<IHHII", data, off)
                if nl_len < 16 or off + nl_len > len(data):
                    break
                msg = data[off + 16 : off + nl_len]
                off += (nl_len + 3) & ~3
                if nl_type != nl.family_id or len(msg) < 4:
                    continue
                cmd = msg[0]
                if cmd == NFC_EVENT_TARGETS_FOUND:
                    found = True

            if not found:
                continue

            targets = nl.get_targets(dev_idx)
            if targets:
                tag = describe_target(targets[0])
                card_count += 1
                last_tag = tag
                play_haptic()
                write_status(
                    {
                        "state": "tag",
                        "device": dev_name,
                        "uid": tag["uid"],
                        "protocol": tag["protocol"],
                        "atqa": tag["atqa"],
                        "sak": tag["sak"],
                        "seen_at": int(time.time()),
                        "card_count": card_count,
                    }
                )

            # Brief cooldown so the same card does not re-trigger rapidly, then resume polling
            for _ in range(12):
                if not RUNNING or not is_enabled():
                    break
                time.sleep(0.1)

            if RUNNING and is_enabled():
                nl.stop_poll(dev_idx)
                nl.start_poll(dev_idx, poll_mask)
                if last_tag is None:
                    write_status(
                        {
                            "state": "polling",
                            "device": dev_name,
                            "card_count": card_count,
                        }
                    )
        return 0
    except Exception as exc:
        write_status({"state": "error", "error": str(exc)})
        return 1
    finally:
        if nl is not None and dev_idx is not None:
            nl.stop_poll(dev_idx)
            nl.dev_down(dev_idx)
        if nl is not None:
            nl.close()
        if not is_enabled():
            write_status({"state": "off"})


if __name__ == "__main__":
    sys.exit(run())
