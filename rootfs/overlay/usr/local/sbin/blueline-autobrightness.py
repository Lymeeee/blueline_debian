#!/usr/bin/env python3
"""Event-driven smooth auto-brightness daemon for Google Pixel 3 (blueline).

Reads ambient light (lux) from net.hadess.SensorProxy (SSC iio-sensor-proxy)
over System D-Bus and drives the SW43408 10-bit backlight (which provides
60 Hz smooth ease-out ramping in kernel patch 0023).

Sleep safety:
- Claims ALS only while enabled and awake; immediately releases ALS on
  logind PrepareForSleep(True) or screen blanking so SLPI enters 100% sleep.
- Respects manual brightness slider drags by learning a bias offset instead
  of fighting the user, and preserves HDR HBM levels (>= 980).
"""

import math
import os
import signal
import sys
import time
from pathlib import Path

from gi.repository import Gio, GLib

BL_DIR = Path("/sys/class/backlight/ae94000.dsi.0")
BL_BRIGHTNESS = BL_DIR / "brightness"
BL_MAX = BL_DIR / "max_brightness"
BL_POWER = BL_DIR / "bl_power"
STATE_FILE = Path("/var/lib/blueline/auto-brightness")

# Perceptual (lux, 10-bit DBV) mapping for LG SW43408 OLED (0..900 SDR range,
# leaving 901..1023 headroom for HDR HBM).
LUX_CURVE = [
    (0.0, 16),
    (2.0, 28),
    (10.0, 62),
    (35.0, 125),
    (100.0, 215),
    (300.0, 360),
    (1000.0, 560),
    (4000.0, 770),
    (15000.0, 900),
]

MIN_DBV = 12
MAX_SDR_DBV = 900
HDR_HBM_THRESHOLD = 980


def read_int(path: Path, default: int) -> int:
    try:
        return int(path.read_text().strip())
    except OSError:
        return default
    except ValueError:
        return default


def write_int(path: Path, value: int) -> bool:
    try:
        path.write_text(f"{value}\n")
        return True
    except OSError:
        return False


def read_enabled() -> bool:
    try:
        raw = STATE_FILE.read_text().strip().lower()
    except OSError:
        # Default enabled on first boot so smooth auto-brightness works OOTB
        return True
    return raw not in ("0", "off", "false", "disabled")


def lux_to_dbv(lux: float) -> int:
    if not math.isfinite(lux) or lux <= 0.0:
        return LUX_CURVE[0][1]
    if lux >= LUX_CURVE[-1][0]:
        return LUX_CURVE[-1][1]
    for (x0, y0), (x1, y1) in zip(LUX_CURVE, LUX_CURVE[1:]):
        if lux <= x1:
            # Interpolate in log(1 + lux) space for natural Weber-Fechner response
            l0 = math.log1p(x0)
            l1 = math.log1p(x1)
            t = (math.log1p(lux) - l0) / max(l1 - l0, 1e-6)
            return int(round(y0 + (y1 - y0) * t))
    return MAX_SDR_DBV


class AutoBrightnessDaemon:
    def __init__(self) -> None:
        self.loop = GLib.MainLoop()
        self.bus = Gio.bus_get_sync(Gio.BusType.SYSTEM, None)
        self.sensor_proxy = None
        self.claimed = False
        self.sleeping = False
        self.enabled = read_enabled()

        self.max_dbv = min(read_int(BL_MAX, 1023), MAX_SDR_DBV)
        self.ema_lux: float | None = None
        self.last_written: int | None = None
        self.manual_offset: int = 0
        self.manual_ref_lux: float | None = None
        self.pending_dim_since: float | None = None
        self.pending_timer_id: int = 0

        self._setup_state_monitor()
        self._setup_login1()
        self._setup_sensor_proxy()
        self._sync_claim()

    def _setup_state_monitor(self) -> None:
        try:
            STATE_FILE.parent.mkdir(parents=True, exist_ok=True)
            gfile = Gio.File.new_for_path(str(STATE_FILE))
            self.state_monitor = gfile.monitor_file(Gio.FileMonitorFlags.NONE, None)
            self.state_monitor.connect("changed", self._on_state_changed)
        except Exception as exc:
            print(f"blueline-autobrightness: state monitor unavailable: {exc}", file=sys.stderr)
            self.state_monitor = None

    def _on_state_changed(self, _monitor, _file, _other, event_type) -> None:
        if event_type in (
            Gio.FileMonitorEvent.CHANGED,
            Gio.FileMonitorEvent.CREATED,
            Gio.FileMonitorEvent.CHANGES_DONE_HINT,
            Gio.FileMonitorEvent.MOVED_IN,
            Gio.FileMonitorEvent.DELETED,
        ):
            new_enabled = read_enabled()
            if new_enabled != self.enabled:
                self.enabled = new_enabled
                self.manual_offset = 0
                self.manual_ref_lux = None
                self.ema_lux = None
                self._sync_claim()

    def _setup_login1(self) -> None:
        try:
            self.bus.signal_subscribe(
                "org.freedesktop.login1",
                "org.freedesktop.login1.Manager",
                "PrepareForSleep",
                "/org/freedesktop/login1",
                None,
                Gio.DBusSignalFlags.NONE,
                self._on_prepare_for_sleep,
            )
        except Exception as exc:
            print(f"blueline-autobrightness: login1 subscribe failed: {exc}", file=sys.stderr)

    def _on_prepare_for_sleep(self, _conn, _sender, _path, _iface, _sig, params) -> None:
        going_to_sleep = bool(params.unpack()[0])
        self.sleeping = going_to_sleep
        if going_to_sleep:
            self._cancel_pending()
            self._release_light()
        else:
            # Fresh reading after wake, keep user offset if subtle or reset gently
            self.ema_lux = None
            self.pending_dim_since = None
            self._sync_claim()

    def _setup_sensor_proxy(self) -> None:
        try:
            self.sensor_proxy = Gio.DBusProxy.new_sync(
                self.bus,
                Gio.DBusProxyFlags.NONE,
                None,
                "net.hadess.SensorProxy",
                "/net/hadess/SensorProxy",
                "net.hadess.SensorProxy",
                None,
            )
            self.sensor_proxy.connect("g-properties-changed", self._on_sensor_changed)
            self.sensor_proxy.connect("notify::g-name-owner", self._on_owner_changed)
        except Exception as exc:
            print(f"blueline-autobrightness: SensorProxy init failed: {exc}", file=sys.stderr)
            self.sensor_proxy = None

    def _on_owner_changed(self, _proxy, _pspec) -> None:
        self.claimed = False
        self._sync_claim()

    def _claim_light(self) -> None:
        if self.claimed or self.sensor_proxy is None:
            return
        if not self.sensor_proxy.get_name_owner():
            return
        try:
            self.sensor_proxy.call_sync("ClaimLight", None, Gio.DBusCallFlags.NONE, 2000, None)
            self.claimed = True
            lux_v = self.sensor_proxy.get_cached_property("LightLevel")
            if lux_v is not None:
                self._handle_lux(float(lux_v.unpack()), immediate=True)
        except Exception as exc:
            print(f"blueline-autobrightness: ClaimLight failed: {exc}", file=sys.stderr)

    def _release_light(self) -> None:
        if not self.claimed or self.sensor_proxy is None:
            self.claimed = False
            return
        try:
            if self.sensor_proxy.get_name_owner():
                self.sensor_proxy.call_sync("ReleaseLight", None, Gio.DBusCallFlags.NONE, 1000, None)
        except Exception:
            pass
        self.claimed = False

    def _sync_claim(self) -> None:
        if self.enabled and not self.sleeping:
            self._claim_light()
        else:
            self._cancel_pending()
            self._release_light()

    def _cancel_pending(self) -> None:
        if self.pending_timer_id:
            GLib.source_remove(self.pending_timer_id)
            self.pending_timer_id = 0

    def _on_sensor_changed(self, _proxy, changed, _invalidated) -> None:
        if not self.enabled or self.sleeping:
            return
        props = changed.unpack()
        if "LightLevel" in props:
            self._handle_lux(float(props["LightLevel"]), immediate=False)

    def _screen_is_off(self) -> bool:
        if read_int(BL_POWER, 0) != 0:
            return True
        return read_int(BL_BRIGHTNESS, 0) == 0

    def _handle_lux(self, raw_lux: float, immediate: bool) -> None:
        if not math.isfinite(raw_lux) or raw_lux < 0.0:
            return
        if self._screen_is_off():
            return

        cur_dbv = read_int(BL_BRIGHTNESS, 0)
        # Never override active HDR HBM peak luminance
        if cur_dbv >= HDR_HBM_THRESHOLD:
            return

        # Detect manual brightness slider changes and preserve user preference as offset
        if self.last_written is not None and abs(cur_dbv - self.last_written) >= 12:
            ref_lux = self.ema_lux if self.ema_lux is not None else raw_lux
            base = lux_to_dbv(ref_lux)
            self.manual_offset = max(-350, min(350, cur_dbv - base))
            self.manual_ref_lux = max(ref_lux, 1.0)
            self.last_written = cur_dbv

        # Slowly decay manual bias when ambient light shifts dramatically (>4x)
        if self.manual_ref_lux is not None and self.manual_offset != 0:
            ratio = max(raw_lux, 1.0) / self.manual_ref_lux
            if ratio > 4.0 or ratio < 0.25:
                self.manual_offset = int(self.manual_offset * 0.5)
                self.manual_ref_lux = max(raw_lux, 1.0)

        if self.ema_lux is None or immediate:
            self.ema_lux = raw_lux
        else:
            # Faster response when brightening, gentler damping when darkening
            alpha = 0.35 if raw_lux > self.ema_lux else 0.18
            self.ema_lux = self.ema_lux + alpha * (raw_lux - self.ema_lux)

        target = max(MIN_DBV, min(self.max_dbv, lux_to_dbv(self.ema_lux) + self.manual_offset))

        # Perceptual deadband (~12% or >= 10 DBV) prevents micro-hunting
        threshold = max(10, int(cur_dbv * 0.12))
        if abs(target - cur_dbv) < threshold:
            self.pending_dim_since = None
            return

        now = time.monotonic()
        if target < cur_dbv and not immediate:
            # Wait 0.9s before dimming so briefly shadowing the top bezel with a
            # hand or finger does not dip screen brightness.
            if self.pending_dim_since is None:
                self.pending_dim_since = now
                self._cancel_pending()
                self.pending_timer_id = GLib.timeout_add(950, self._apply_delayed_dim)
                return
            if now - self.pending_dim_since < 0.9:
                return
        else:
            self.pending_dim_since = None
            self._cancel_pending()

        if write_int(BL_BRIGHTNESS, target):
            self.last_written = target

    def _apply_delayed_dim(self) -> bool:
        self.pending_timer_id = 0
        if self.enabled and not self.sleeping and self.ema_lux is not None:
            self._handle_lux(self.ema_lux, immediate=True)
        return False

    def stop(self) -> None:
        self._cancel_pending()
        self._release_light()
        self.loop.quit()

    def run(self) -> None:
        for sig in (signal.SIGINT, signal.SIGTERM):
            GLib.unix_signal_add(GLib.PRIORITY_DEFAULT, sig, self._on_signal)
        self.loop.run()

    def _on_signal(self) -> bool:
        self.stop()
        return False


def main() -> int:
    if not BL_BRIGHTNESS.exists():
        print("blueline-autobrightness: SW43408 backlight node not found", file=sys.stderr)
        return 0
    daemon = AutoBrightnessDaemon()
    daemon.run()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
