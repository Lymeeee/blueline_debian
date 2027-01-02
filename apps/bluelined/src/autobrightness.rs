use std::fs;
use std::io::{Read, Write};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use crate::power::{read_i64, read_trimmed, write_state_file};
use crate::wake_key::WakeKeyBridge;

const DBUS_SOCKET: &str = "/run/dbus/system_bus_socket";
const BL_BRIGHTNESS: &str = "/sys/class/backlight/ae94000.dsi.0/brightness";
const BL_MAX: &str = "/sys/class/backlight/ae94000.dsi.0/max_brightness";
const BL_POWER: &str = "/sys/class/backlight/ae94000.dsi.0/bl_power";
const AUTO_BL_FILE: &str = "/var/lib/blueline/auto-brightness";

const LUX_CURVE: &[(f64, f64)] = &[
    (0.0, 16.0),
    (2.0, 28.0),
    (10.0, 62.0),
    (35.0, 125.0),
    (100.0, 215.0),
    (300.0, 360.0),
    (1000.0, 560.0),
    (4000.0, 770.0),
    (15000.0, 900.0),
];

const MIN_DBV: i64 = 12;
const MAX_SDR_DBV: i64 = 900;
const HDR_HBM_THRESHOLD: i64 = 980;

pub struct AutoBrightnessManager {
    enabled: Arc<AtomicBool>,
    dirty: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
}

impl AutoBrightnessManager {
    pub fn new(running: Arc<AtomicBool>, wake_key: Option<Arc<WakeKeyBridge>>) -> Self {
        let initial = read_saved_enabled();
        let mgr = Self {
            enabled: Arc::new(AtomicBool::new(initial)),
            dirty: Arc::new(AtomicBool::new(true)),
            running,
        };
        if Path::new(BL_BRIGHTNESS).exists() {
            let enabled = Arc::clone(&mgr.enabled);
            let dirty = Arc::clone(&mgr.dirty);
            let run = Arc::clone(&mgr.running);
            let _ = thread::Builder::new()
                .name("autobrightness".to_owned())
                .spawn(move || autobrightness_loop(enabled, dirty, run, wake_key));
        }
        mgr
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    pub fn set_enabled(&self, on: bool) -> Result<(), String> {
        write_state_file(AUTO_BL_FILE, if on { "on" } else { "off" })?;
        self.enabled.store(on, Ordering::SeqCst);
        self.dirty.store(true, Ordering::SeqCst);
        Ok(())
    }
}

fn read_saved_enabled() -> bool {
    let raw = read_trimmed(AUTO_BL_FILE).to_ascii_lowercase();
    if raw.is_empty() {
        return true;
    }
    !matches!(raw.as_str(), "0" | "off" | "false" | "disabled")
}

fn lux_to_dbv(lux: f64) -> i64 {
    if !lux.is_finite() || lux <= 0.0 {
        return LUX_CURVE[0].1 as i64;
    }
    if lux >= LUX_CURVE[LUX_CURVE.len() - 1].0 {
        return LUX_CURVE[LUX_CURVE.len() - 1].1 as i64;
    }
    for win in LUX_CURVE.windows(2) {
        let (x0, y0) = win[0];
        let (x1, y1) = win[1];
        if lux <= x1 {
            let l0 = x0.ln_1p();
            let l1 = x1.ln_1p();
            let t = (lux.ln_1p() - l0) / (l1 - l0).max(1e-6);
            return (y0 + (y1 - y0) * t).round() as i64;
        }
    }
    MAX_SDR_DBV
}

struct BrightnessController {
    max_dbv: i64,
    ema_lux: Option<f64>,
    last_written: Option<i64>,
    manual_offset: i64,
    manual_ref_lux: Option<f64>,
    pending_dim_since: Option<Instant>,
}

impl BrightnessController {
    fn new() -> Self {
        Self {
            max_dbv: read_i64(BL_MAX, 1023).min(MAX_SDR_DBV),
            ema_lux: None,
            last_written: None,
            manual_offset: 0,
            manual_ref_lux: None,
            pending_dim_since: None,
        }
    }

    fn reset(&mut self) {
        self.ema_lux = None;
        self.manual_offset = 0;
        self.manual_ref_lux = None;
        self.pending_dim_since = None;
    }

    fn screen_is_off(&self) -> bool {
        read_i64(BL_POWER, 0) != 0 || read_i64(BL_BRIGHTNESS, 0) == 0
    }

    fn handle_lux(&mut self, raw_lux: f64, immediate: bool) {
        if !raw_lux.is_finite() || raw_lux < 0.0 || self.screen_is_off() {
            return;
        }
        let cur_dbv = read_i64(BL_BRIGHTNESS, 0);
        if cur_dbv >= HDR_HBM_THRESHOLD {
            return;
        }

        if let Some(lw) = self.last_written {
            if (cur_dbv - lw).abs() >= 12 {
                let ref_lux = self.ema_lux.unwrap_or(raw_lux);
                let base = lux_to_dbv(ref_lux);
                self.manual_offset = (cur_dbv - base).clamp(-350, 350);
                self.manual_ref_lux = Some(ref_lux.max(1.0));
                self.last_written = Some(cur_dbv);
            }
        }

        if let Some(ref_lux) = self.manual_ref_lux {
            if self.manual_offset != 0 {
                let ratio = raw_lux.max(1.0) / ref_lux;
                if ratio > 4.0 || ratio < 0.25 {
                    self.manual_offset /= 2;
                    self.manual_ref_lux = Some(raw_lux.max(1.0));
                }
            }
        }

        let ema = match self.ema_lux {
            Some(prev) if !immediate => {
                let alpha = if raw_lux > prev { 0.35 } else { 0.18 };
                prev + alpha * (raw_lux - prev)
            }
            _ => raw_lux,
        };
        self.ema_lux = Some(ema);

        let target = (lux_to_dbv(ema) + self.manual_offset).clamp(MIN_DBV, self.max_dbv);
        let threshold = ((cur_dbv as f64 * 0.12) as i64).max(10);
        if (target - cur_dbv).abs() < threshold {
            self.pending_dim_since = None;
            return;
        }

        if target < cur_dbv && !immediate {
            let now = Instant::now();
            match self.pending_dim_since {
                None => {
                    self.pending_dim_since = Some(now);
                    return;
                }
                Some(since) if now.duration_since(since) < Duration::from_millis(900) => {
                    return;
                }
                _ => {}
            }
        } else {
            self.pending_dim_since = None;
        }

        if fs::write(BL_BRIGHTNESS, format!("{target}\n")).is_ok() {
            self.last_written = Some(target);
            self.pending_dim_since = None;
        }
    }

    fn tick_pending_dim(&mut self) {
        if let (Some(since), Some(ema)) = (self.pending_dim_since, self.ema_lux) {
            if since.elapsed() >= Duration::from_millis(900) {
                self.pending_dim_since = None;
                self.handle_lux(ema, true);
            }
        }
    }
}

// --- Minimal Pure-Rust System D-Bus Wire Client (Little-Endian) ---

fn pad_to(buf: &mut Vec<u8>, align: usize) {
    let rem = buf.len() % align;
    if rem != 0 {
        buf.resize(buf.len() + (align - rem), 0);
    }
}

fn push_dbus_string(buf: &mut Vec<u8>, s: &str) {
    pad_to(buf, 4);
    buf.extend_from_slice(&(s.len() as u32).to_le_bytes());
    buf.extend_from_slice(s.as_bytes());
    buf.push(0);
}

fn push_header_field(fields: &mut Vec<u8>, code: u8, sig: u8, val: &str) {
    pad_to(fields, 8);
    fields.push(code);
    fields.push(1);
    fields.push(sig);
    fields.push(0);
    if sig == b'g' {
        fields.push(val.len() as u8);
        fields.extend_from_slice(val.as_bytes());
        fields.push(0);
    } else {
        push_dbus_string(fields, val);
    }
}

struct MiniDbus {
    stream: UnixStream,
    serial: u32,
}

struct DbusMessage {
    msg_type: u8,
    reply_serial: u32,
    path: String,
    interface: String,
    member: String,
    body: Vec<u8>,
}

impl MiniDbus {
    fn connect() -> Result<Self, String> {
        let mut stream = UnixStream::connect(DBUS_SOCKET)
            .map_err(|e| format!("无法连接系统 D-Bus: {e}"))?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));

        let uid_str = unsafe { libc::geteuid() }.to_string();
        let uid_hex: String = uid_str.bytes().map(|b| format!("{b:02x}")).collect();
        let auth = format!("\0AUTH EXTERNAL {uid_hex}\r\n");
        stream.write_all(auth.as_bytes()).map_err(|e| e.to_string())?;

        let mut line = Vec::new();
        let mut b = [0u8; 1];
        while !line.ends_with(b"\r\n") && line.len() < 256 {
            stream.read_exact(&mut b).map_err(|e| e.to_string())?;
            line.push(b[0]);
        }
        if !line.starts_with(b"OK ") {
            return Err("D-Bus EXTERNAL 认证失败".to_owned());
        }
        stream.write_all(b"BEGIN\r\n").map_err(|e| e.to_string())?;

        let mut bus = Self { stream, serial: 0 };
        let _ = bus.call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "Hello",
            "",
            &[],
        )?;
        Ok(bus)
    }

    fn send_method(
        &mut self,
        dest: &str,
        path: &str,
        iface: &str,
        member: &str,
        sig: &str,
        body: &[u8],
    ) -> Result<u32, String> {
        self.serial = self.serial.wrapping_add(1).max(1);
        let serial = self.serial;

        let mut fields = Vec::with_capacity(128);
        push_header_field(&mut fields, 1, b'o', path);
        push_header_field(&mut fields, 2, b's', iface);
        push_header_field(&mut fields, 3, b's', member);
        push_header_field(&mut fields, 6, b's', dest);
        if !sig.is_empty() {
            push_header_field(&mut fields, 8, b'g', sig);
        }

        let mut msg = Vec::with_capacity(16 + fields.len() + 8 + body.len());
        msg.push(b'l');
        msg.push(1); // METHOD_CALL
        msg.push(0);
        msg.push(1);
        msg.extend_from_slice(&(body.len() as u32).to_le_bytes());
        msg.extend_from_slice(&serial.to_le_bytes());
        msg.extend_from_slice(&(fields.len() as u32).to_le_bytes());
        msg.extend_from_slice(&fields);
        pad_to(&mut msg, 8);
        msg.extend_from_slice(body);

        self.stream.write_all(&msg).map_err(|e| e.to_string())?;
        Ok(serial)
    }

    fn call(
        &mut self,
        dest: &str,
        path: &str,
        iface: &str,
        member: &str,
        sig: &str,
        body: &[u8],
    ) -> Result<u32, String> {
        self.send_method(dest, path, iface, member, sig, body)
    }

    fn add_match(&mut self, rule: &str) -> Result<(), String> {
        let mut body = Vec::new();
        push_dbus_string(&mut body, rule);
        let _ = self.call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "AddMatch",
            "s",
            &body,
        )?;
        Ok(())
    }

    fn read_message(&mut self) -> Result<DbusMessage, String> {
        let mut fixed = [0u8; 16];
        self.stream.read_exact(&mut fixed).map_err(|e| e.to_string())?;
        if fixed[0] != b'l' {
            return Err("不支持非小端 D-Bus 消息".to_owned());
        }
        let msg_type = fixed[1];
        let body_len = u32::from_le_bytes(fixed[4..8].try_into().unwrap()) as usize;
        let fields_len = u32::from_le_bytes(fixed[12..16].try_into().unwrap()) as usize;
        let padded_fields = (fields_len + 7) & !7;
        let mut fields_buf = vec![0u8; padded_fields];
        self.stream
            .read_exact(&mut fields_buf)
            .map_err(|e| e.to_string())?;
        let mut body = vec![0u8; body_len];
        if body_len > 0 {
            self.stream.read_exact(&mut body).map_err(|e| e.to_string())?;
        }

        let mut path = String::new();
        let mut interface = String::new();
        let mut member = String::new();
        let mut reply_serial = 0u32;

        let mut pos = 0usize;
        while pos + 4 <= fields_len {
            pos = (pos + 7) & !7;
            if pos + 2 > fields_len {
                break;
            }
            let code = fields_buf[pos];
            pos += 1;
            let sig_len = fields_buf[pos] as usize;
            pos += 1;
            if pos + sig_len + 1 > fields_len {
                break;
            }
            let sig = fields_buf[pos];
            pos += sig_len + 1;
            match sig {
                b'o' | b's' => {
                    pos = (pos + 3) & !3;
                    if pos + 4 > fields_len {
                        break;
                    }
                    let slen = u32::from_le_bytes(fields_buf[pos..pos + 4].try_into().unwrap()) as usize;
                    pos += 4;
                    if pos + slen + 1 > fields_len {
                        break;
                    }
                    let s = String::from_utf8_lossy(&fields_buf[pos..pos + slen]).into_owned();
                    pos += slen + 1;
                    match code {
                        1 => path = s,
                        2 => interface = s,
                        3 => member = s,
                        _ => {}
                    }
                }
                b'u' => {
                    pos = (pos + 3) & !3;
                    if pos + 4 > fields_len {
                        break;
                    }
                    let v = u32::from_le_bytes(fields_buf[pos..pos + 4].try_into().unwrap());
                    pos += 4;
                    if code == 5 {
                        reply_serial = v;
                    }
                }
                b'g' => {
                    if pos >= fields_len {
                        break;
                    }
                    let glen = fields_buf[pos] as usize;
                    pos += 1 + glen + 1;
                }
                _ => break,
            }
        }

        Ok(DbusMessage {
            msg_type,
            reply_serial,
            path,
            interface,
            member,
            body,
        })
    }
}

fn parse_light_level_from_props_changed(body: &[u8]) -> Option<f64> {
    if body.len() < 8 {
        return None;
    }
    let iface_len = u32::from_le_bytes(body[0..4].try_into().unwrap()) as usize;
    let mut pos = 4 + iface_len + 1;
    pos = (pos + 3) & !3;
    if pos + 4 > body.len() {
        return None;
    }
    let dict_len = u32::from_le_bytes(body[pos..pos + 4].try_into().unwrap()) as usize;
    pos += 4;
    let dict_end = (pos + dict_len).min(body.len());

    while pos < dict_end {
        pos = (pos + 7) & !7;
        if pos + 4 > dict_end {
            break;
        }
        let klen = u32::from_le_bytes(body[pos..pos + 4].try_into().unwrap()) as usize;
        pos += 4;
        if pos + klen + 1 > dict_end {
            break;
        }
        let key = std::str::from_utf8(&body[pos..pos + klen]).ok()?;
        pos += klen + 1;
        if pos >= dict_end {
            break;
        }
        let slen = body[pos] as usize;
        pos += 1;
        if pos + slen + 1 > dict_end {
            break;
        }
        let sig = &body[pos..pos + slen];
        pos += slen + 1;
        match sig {
            b"d" => {
                pos = (pos + 7) & !7;
                if pos + 8 > dict_end {
                    break;
                }
                let v = f64::from_le_bytes(body[pos..pos + 8].try_into().unwrap());
                pos += 8;
                if key == "LightLevel" {
                    return Some(v);
                }
            }
            b"b" | b"u" | b"i" => {
                pos = (pos + 3) & !3;
                pos += 4;
            }
            b"s" | b"o" => {
                pos = (pos + 3) & !3;
                if pos + 4 > dict_end {
                    break;
                }
                let vlen = u32::from_le_bytes(body[pos..pos + 4].try_into().unwrap()) as usize;
                pos += 4 + vlen + 1;
            }
            b"y" => pos += 1,
            b"n" | b"q" => {
                pos = (pos + 1) & !1;
                pos += 2;
            }
            b"x" | b"t" => {
                pos = (pos + 7) & !7;
                pos += 8;
            }
            _ => break,
        }
    }
    None
}

fn parse_variant_f64(body: &[u8]) -> Option<f64> {
    if body.len() < 3 {
        return None;
    }
    let slen = body[0] as usize;
    if slen != 1 || body[1] != b'd' {
        return None;
    }
    let pos = (1 + slen + 1 + 7) & !7;
    if pos + 8 > body.len() {
        return None;
    }
    Some(f64::from_le_bytes(body[pos..pos + 8].try_into().unwrap()))
}

fn autobrightness_loop(
    enabled: Arc<AtomicBool>,
    dirty: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
    wake_key: Option<Arc<WakeKeyBridge>>,
) {
    let mut ctrl = BrightnessController::new();

    while running.load(Ordering::Relaxed) {
        let Ok(mut bus) = MiniDbus::connect() else {
            thread::sleep(Duration::from_secs(2));
            continue;
        };

        let _ = bus.add_match(
            "type='signal',interface='org.freedesktop.DBus.Properties',path='/net/hadess/SensorProxy'",
        );
        let _ = bus.add_match(
            "type='signal',interface='org.freedesktop.login1.Manager',member='PrepareForSleep'",
        );
        let _ = bus.add_match(
            "type='signal',interface='org.freedesktop.DBus',member='NameOwnerChanged',arg0='net.hadess.SensorProxy'",
        );

        let mut claimed = false;
        let mut sleeping = false;
        let mut pending_get_serial: u32 = 0;
        dirty.store(true, Ordering::SeqCst);

        while running.load(Ordering::Relaxed) {
            if dirty.swap(false, Ordering::SeqCst) {
                let want = enabled.load(Ordering::Relaxed) && !sleeping;
                if want && !claimed {
                    if bus
                        .call(
                            "net.hadess.SensorProxy",
                            "/net/hadess/SensorProxy",
                            "net.hadess.SensorProxy",
                            "ClaimLight",
                            "",
                            &[],
                        )
                        .is_ok()
                    {
                        claimed = true;
                        let mut gbody = Vec::new();
                        push_dbus_string(&mut gbody, "net.hadess.SensorProxy");
                        push_dbus_string(&mut gbody, "LightLevel");
                        if let Ok(ser) = bus.call(
                            "net.hadess.SensorProxy",
                            "/net/hadess/SensorProxy",
                            "org.freedesktop.DBus.Properties",
                            "Get",
                            "ss",
                            &gbody,
                        ) {
                            pending_get_serial = ser;
                        }
                    }
                } else if !want && claimed {
                    let _ = bus.call(
                        "net.hadess.SensorProxy",
                        "/net/hadess/SensorProxy",
                        "net.hadess.SensorProxy",
                        "ReleaseLight",
                        "",
                        &[],
                    );
                    claimed = false;
                    ctrl.reset();
                }
            }

            ctrl.tick_pending_dim();

            let mut pfd = libc::pollfd {
                fd: bus.stream.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let ready = unsafe { libc::poll(&mut pfd, 1, 250) };
            if ready < 0 {
                break;
            }
            if ready == 0 {
                continue;
            }
            if (pfd.revents & (libc::POLLHUP | libc::POLLERR)) != 0 {
                break;
            }
            if (pfd.revents & libc::POLLIN) == 0 {
                continue;
            }

            let Ok(msg) = bus.read_message() else {
                break;
            };

            if msg.msg_type == 2 && msg.reply_serial == pending_get_serial && pending_get_serial != 0 {
                pending_get_serial = 0;
                if enabled.load(Ordering::Relaxed) && !sleeping {
                    if let Some(lux) = parse_variant_f64(&msg.body) {
                        ctrl.handle_lux(lux, true);
                    }
                }
                continue;
            }

            if msg.msg_type != 4 {
                continue;
            }

            if msg.interface == "org.freedesktop.login1.Manager" && msg.member == "PrepareForSleep" {
                let going = msg.body.len() >= 4
                    && u32::from_le_bytes(msg.body[0..4].try_into().unwrap()) != 0;
                if let Some(wk) = &wake_key {
                    wk.on_prepare_for_sleep(going);
                }
                sleeping = going;
                if going {
                    ctrl.pending_dim_since = None;
                } else {
                    ctrl.ema_lux = None;
                }
                dirty.store(true, Ordering::SeqCst);
            } else if msg.interface == "org.freedesktop.DBus.Properties"
                && msg.member == "PropertiesChanged"
                && msg.path == "/net/hadess/SensorProxy"
            {
                if enabled.load(Ordering::Relaxed) && !sleeping {
                    if let Some(lux) = parse_light_level_from_props_changed(&msg.body) {
                        ctrl.handle_lux(lux, false);
                    }
                }
            } else if msg.interface == "org.freedesktop.DBus" && msg.member == "NameOwnerChanged" {
                claimed = false;
                dirty.store(true, Ordering::SeqCst);
            }
        }

        if claimed {
            let _ = bus.call(
                "net.hadess.SensorProxy",
                "/net/hadess/SensorProxy",
                "net.hadess.SensorProxy",
                "ReleaseLight",
                "",
                &[],
            );
        }
        if running.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_secs(1));
        }
    }
}
