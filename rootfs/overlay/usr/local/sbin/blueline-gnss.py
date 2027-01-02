#!/usr/bin/env python3
"""Demand-driven Qualcomm SDM845 QMI LOC GNSS daemon for Pixel 3 (blueline).

Uses `qmicli -d qrtr://0 --loc-start --loc-follow-nmea` (QMI LOC service 16,
independent of dmail's WDS/NAS/DMS sessions) ONLY when `/var/lib/blueline/gnss`
contains `on`. When disabled (default), the modem GNSS engine stays powered off
so s2idle deep sleep and battery life are completely unaffected.

Exposes:
- `/run/blueline-gnss.status`: single-line human/machine status summary for UI
- Local TCP NMEA stream on `127.0.0.1:2948` for gpsd / GeoClue / navigation apps
"""

import json
import os
import select
import signal
import socket
import subprocess
import sys
import time
from pathlib import Path

STATE_FILE = Path("/var/lib/blueline/gnss")
STATUS_FILE = Path("/run/blueline-gnss.status")
NMEA_HOST = "127.0.0.1"
NMEA_PORT = 2948


def gnss_enabled() -> bool:
    try:
        return STATE_FILE.read_text().strip().lower() in ("1", "on", "true", "enabled")
    except OSError:
        return False


def write_status(state: str, lat: float | None = None, lon: float | None = None,
                 alt: float | None = None, sats: int = 0) -> None:
    payload = {
        "state": state,
        "lat": lat,
        "lon": lon,
        "alt": alt,
        "sats": sats,
        "ts": int(time.time()),
    }
    tmp = STATUS_FILE.with_suffix(".tmp")
    try:
        tmp.write_text(json.dumps(payload) + "\n")
        os.chmod(tmp, 0o644)
        tmp.replace(STATUS_FILE)
    except OSError:
        pass


def nmea_coord(val: str, hemi: str) -> float | None:
    if not val or "." not in val:
        return None
    try:
        dot = val.index(".")
        deg = float(val[: dot - 2])
        mins = float(val[dot - 2 :])
        out = deg + mins / 60.0
        if hemi in ("S", "W"):
            out = -out
        return round(out, 6)
    except ValueError:
        return None


def stop_qmi_loc() -> None:
    try:
        subprocess.run(
            ["qmicli", "-d", "qrtr://0", "--loc-stop"],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=3,
            check=False,
        )
    except Exception:
        pass


def main() -> int:
    if not gnss_enabled():
        write_status("off")
        return 0

    running = True

    def on_sig(_signum, _frame) -> None:
        nonlocal running
        running = False

    signal.signal(signal.SIGINT, on_sig)
    signal.signal(signal.SIGTERM, on_sig)

    server = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    server.bind((NMEA_HOST, NMEA_PORT))
    server.listen(4)
    server.setblocking(False)
    clients: list[socket.socket] = []

    proc: subprocess.Popen[bytes] | None = None
    lat: float | None = None
    lon: float | None = None
    alt: float | None = None
    sats = 0
    write_status("off")

    try:
        while running:
            want_on = gnss_enabled()
            if want_on and proc is None:
                write_status("searching")
                try:
                    proc = subprocess.Popen(
                        [
                            "qmicli",
                            "-d",
                            "qrtr://0",
                            "--loc-start",
                            "--loc-follow-nmea",
                        ],
                        stdout=subprocess.PIPE,
                        stderr=subprocess.DEVNULL,
                    )
                except OSError:
                    write_status("error")
                    time.sleep(3)
                    continue
            elif not want_on:
                if proc is not None:
                    proc.terminate()
                    try:
                        proc.wait(timeout=2)
                    except subprocess.TimeoutExpired:
                        proc.kill()
                    proc = None
                    stop_qmi_loc()
                write_status("off")
                break

            rlist = [server]
            if proc is not None and proc.stdout is not None:
                rlist.append(proc.stdout)

            ready, _, _ = select.select(rlist, [], [], 1.0)
            if server in ready:
                try:
                    conn, _ = server.accept()
                    conn.setblocking(False)
                    clients.append(conn)
                except OSError:
                    pass

            if proc is not None and proc.stdout is not None and proc.stdout in ready:
                line_b = proc.stdout.readline()
                if not line_b:
                    proc.wait()
                    proc = None
                    if gnss_enabled():
                        write_status("retrying")
                        time.sleep(2)
                    continue
                line = line_b.decode("ascii", errors="ignore").strip()
                if line.startswith("$"):
                    dead: list[socket.socket] = []
                    payload = (line + "\r\n").encode("ascii")
                    for c in clients:
                        try:
                            c.sendall(payload)
                        except OSError:
                            dead.append(c)
                    for c in dead:
                        try:
                            c.close()
                        except OSError:
                            pass
                        clients.remove(c)

                    parts = line.split("*")[0].split(",")
                    if len(parts) >= 10 and parts[0].endswith("GGA"):
                        fix_q = parts[6]
                        try:
                            sats = int(parts[7]) if parts[7] else 0
                        except ValueError:
                            sats = 0
                        if fix_q and fix_q != "0":
                            lat = nmea_coord(parts[2], parts[3])
                            lon = nmea_coord(parts[4], parts[5])
                            try:
                                alt = round(float(parts[9]), 1) if parts[9] else alt
                            except ValueError:
                                pass
                            write_status("fix", lat, lon, alt, sats)
                        else:
                            write_status("searching", lat, lon, alt, sats)
    finally:
        if proc is not None:
            proc.terminate()
            try:
                proc.wait(timeout=2)
            except subprocess.TimeoutExpired:
                proc.kill()
            stop_qmi_loc()
        for c in clients:
            try:
                c.close()
            except OSError:
                pass
        server.close()
        write_status("off")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
