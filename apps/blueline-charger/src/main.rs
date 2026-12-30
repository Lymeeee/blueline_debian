mod font;

use font::{
    BakedGlyph, DEBIAN_LOGO_H, DEBIAN_LOGO_RGBA_RLE, DEBIAN_LOGO_W, GLYPHS_BIG, GLYPHS_PCT,
    GLYPHS_WATTS, RLE_DATA,
};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

const BAT_DIR: &str = "/sys/class/power_supply/qcom-battery";
const CHG_DIR: &str = "/sys/class/power_supply/pmi8998-charger";
const WIRELESS_DIR: &str = "/sys/class/power_supply/wireless";
const CHARGE_BEHAVIOUR_NODE: &str = "/sys/class/power_supply/pmi8998-charger/charge_behaviour";
const BOOT_ID_NODE: &str = "/proc/sys/kernel/random/boot_id";

const STATE_DIR: &str = "/var/lib/blueline";
const CHARGE_LIMIT_FILE: &str = "/var/lib/blueline/charge-limit";
const CHARGE_MODE_FILE: &str = "/var/lib/blueline/charge-mode";
const CHARGE_BYPASS_LATCH: &str = "/var/lib/blueline/charge-full-bypass.latched";
const CHARGE_LIMIT_LATCH: &str = "/var/lib/blueline/charge-limit-bypass.latched";

const DEFAULT_BL_DIR: &str = "/sys/class/backlight/ae94000.dsi.0";
const FB_NODE: &str = "/dev/fb0";
const FB_SIZE_NODE: &str = "/sys/class/graphics/fb0/virtual_size";
const POWEROFF_SENTINEL: &str = "/run/blueline-charger-poweroff";

const SCREEN_ON_SECS: u64 = 6;
const LONG_PRESS_MS: u64 = 1500;
const UNPLUG_POWEROFF_SECS: u64 = 3;
const POWER_REDRAW_INTERVAL_MS: u64 = 500;
const CHARGER_BRIGHTNESS: i64 = 320;
const HYSTERESIS_PCT: u8 = 5;

const FBIOGET_VSCREENINFO: libc::c_ulong = 0x4600;
const FBIOGET_FSCREENINFO: libc::c_ulong = 0x4602;
const FBIOPAN_DISPLAY: libc::c_ulong = 0x4606;

const EV_KEY: u16 = 0x01;
const KEY_POWER: u16 = 116;

#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
struct FbBitfield {
    offset: u32,
    length: u32,
    msb_right: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
struct FbVarScreeninfo {
    xres: u32,
    yres: u32,
    xres_virtual: u32,
    yres_virtual: u32,
    xoffset: u32,
    yoffset: u32,
    bits_per_pixel: u32,
    grayscale: u32,
    red: FbBitfield,
    green: FbBitfield,
    blue: FbBitfield,
    transp: FbBitfield,
    nonstd: u32,
    activate: u32,
    height: u32,
    width: u32,
    accel_flags: u32,
    pixclock: u32,
    left_margin: u32,
    right_margin: u32,
    upper_margin: u32,
    lower_margin: u32,
    hsync_len: u32,
    vsync_len: u32,
    sync: u32,
    vmode: u32,
    rotate: u32,
    colorspace: u32,
    reserved: [u32; 4],
}

impl Default for FbVarScreeninfo {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
struct FbFixScreeninfo {
    id: [u8; 16],
    smem_start: libc::c_ulong,
    smem_len: u32,
    type_: u32,
    type_aux: u32,
    visual: u32,
    xpanstep: u16,
    ypanstep: u16,
    ywrapstep: u16,
    line_length: u32,
    mmio_start: libc::c_ulong,
    mmio_len: u32,
    accel: u32,
    capabilities: u16,
    reserved: [u16; 2],
}

impl Default for FbFixScreeninfo {
    fn default() -> Self {
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct InputEvent {
    tv_sec: libc::c_long,
    tv_usec: libc::c_long,
    type_: u16,
    code: u16,
    value: i32,
}

fn read_trimmed(path: impl AsRef<Path>) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_owned())
}

fn read_i64(path: impl AsRef<Path>) -> Option<i64> {
    read_trimmed(path)?.parse::<i64>().ok()
}

fn write_line(path: impl AsRef<Path>, val: &str) {
    let _ = fs::write(path, format!("{val}\n"));
}

fn ensure_state_dir() {
    if !Path::new(STATE_DIR).is_dir() {
        let _ = fs::create_dir_all(STATE_DIR);
        let _ = fs::set_permissions(STATE_DIR, fs::Permissions::from_mode(0o2775));
    }
}

fn write_state_file(path: &str, content: &str) {
    ensure_state_dir();
    let tmp = format!("{path}.tmp.{}", std::process::id());
    if fs::write(&tmp, content).is_ok() {
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o664));
        let _ = fs::rename(&tmp, path);
    }
}

/// Parse persisted charge limit from `/var/lib/blueline/charge-limit`.
/// Returns 100 when disabled ("off" / "0" / "100" / missing), or a clamped 50..=99 value.
pub fn parse_charge_limit(raw: &str) -> u8 {
    let s = raw.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("off") || s == "0" || s == "100" {
        return 100;
    }
    match s.parse::<u8>() {
        Ok(v) if (50..100).contains(&v) => v,
        _ => 100,
    }
}

fn read_charge_limit() -> u8 {
    read_trimmed(CHARGE_LIMIT_FILE)
        .map(|s| parse_charge_limit(&s))
        .unwrap_or(100)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ManualMode {
    Auto,
    InhibitCharge,
    ForceDischarge,
}

fn read_manual_mode() -> ManualMode {
    match read_trimmed(CHARGE_MODE_FILE).as_deref() {
        Some("inhibit-charge") => ManualMode::InhibitCharge,
        Some("force-discharge") => ManualMode::ForceDischarge,
        _ => ManualMode::Auto,
    }
}

fn read_live_charge_behaviour() -> String {
    let raw = read_trimmed(CHARGE_BEHAVIOUR_NODE).unwrap_or_default();
    for tok in raw.split_whitespace() {
        if let Some(inner) = tok.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            return inner.to_owned();
        }
    }
    raw
}

fn set_charge_behaviour(want: &str) {
    if read_live_charge_behaviour() != want {
        write_line(CHARGE_BEHAVIOUR_NODE, want);
    }
}

/// Detect whether the kernel cmdline indicates an offline charger boot
/// (Google Pixel 3 ABL passes `androidboot.mode=charger`).
/// Tracks the *last* value of each relevant key independently.
pub fn parse_charger_cmdline(cmdline: &str) -> bool {
    let mut keys: Vec<(&str, &str)> = Vec::new();
    for tok in cmdline.split_whitespace() {
        let Some((key, val)) = tok.split_once('=') else {
            continue;
        };
        let relevant = key == "androidboot.mode" || key == "lpcharge";
        if !relevant {
            continue;
        }
        if let Some(entry) = keys.iter_mut().find(|(k, _)| *k == key) {
            entry.1 = val;
        } else {
            keys.push((key, val));
        }
    }
    keys.iter().any(|(k, v)| {
        if *k == "androidboot.mode" {
            *v == "charger"
        } else {
            *v == "1"
        }
    })
}

fn find_tcpm_dir() -> Option<PathBuf> {
    let entries = fs::read_dir("/sys/class/power_supply").ok()?;
    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_str()
            .is_some_and(|n| n.starts_with("tcpm-source-psy-"))
        {
            return Some(entry.path());
        }
    }
    None
}

fn find_backlight_dir() -> PathBuf {
    let preferred = PathBuf::from(DEFAULT_BL_DIR);
    if preferred.is_dir() {
        return preferred;
    }
    if let Ok(entries) = fs::read_dir("/sys/class/backlight") {
        for entry in entries.flatten() {
            if entry.path().is_dir() {
                return entry.path();
            }
        }
    }
    preferred
}

fn clear_stale_latch(path: &str, boot_id: &str) {
    if let Some(latched) = read_trimmed(path) {
        if !boot_id.is_empty() && latched != boot_id {
            let _ = fs::remove_file(path);
        }
    }
}

struct BatteryState {
    capacity: u8,
    status: String,
    charging: bool,
    reached_limit: bool,
    online: bool,
    limit: u8,
    watts_tenths: Option<u16>,
}

fn read_battery_state(tcpm_dir: &mut Option<PathBuf>) -> BatteryState {
    if tcpm_dir.is_none() {
        *tcpm_dir = find_tcpm_dir();
    }

    let bat = Path::new(BAT_DIR);
    let chg = Path::new(CHG_DIR);
    let wl = Path::new(WIRELESS_DIR);

    let capacity = read_i64(bat.join("capacity")).unwrap_or(0).clamp(0, 100) as u8;
    let status = read_trimmed(bat.join("status")).unwrap_or_default();

    let wired_online = read_i64(chg.join("online")).unwrap_or(0) > 0;
    let wl_online = read_i64(wl.join("online")).unwrap_or(0) > 0;
    let tcpm_online = tcpm_dir
        .as_ref()
        .and_then(|d| read_i64(d.join("online")))
        .unwrap_or(0)
        > 0;

    let status_charging = status.eq_ignore_ascii_case("Charging");
    let status_full = status.eq_ignore_ascii_case("Full");
    let online = wired_online || wl_online || tcpm_online || status_charging || status_full;

    let limit = read_charge_limit();
    let limit_latched = Path::new(CHARGE_LIMIT_LATCH).exists();
    let full_latched = Path::new(CHARGE_BYPASS_LATCH).exists();

    let reached_limit = if limit < 100 {
        capacity >= limit || (online && limit_latched && capacity > limit.saturating_sub(HYSTERESIS_PCT))
    } else {
        capacity >= 100
            || (online && (status_full || (full_latched && capacity > 95)))
    };

    let charging = online
        && !reached_limit
        && (status_charging || !status.eq_ignore_ascii_case("Discharging"));

    // On Pixel 3 pmi8998_fg, current_now is positive when charging, negative when discharging.
    let watts = match (
        read_i64(bat.join("voltage_now")),
        read_i64(bat.join("current_now")),
    ) {
        (Some(v_uv), Some(i_ua)) => Some((v_uv as f64 / 1e6) * (i_ua as f64 / 1e6)),
        _ => None,
    };
    let watts_tenths = quantize_watts_tenths(charging && !reached_limit, watts);

    BatteryState {
        capacity,
        status,
        charging,
        reached_limit,
        online,
        limit,
        watts_tenths,
    }
}

/// Port of Galaxy Tab S9 `charge_guard.rs` + persistent charge-limit control for Pixel 3:
/// - Respects manual `inhibit-charge` / `force-discharge` modes when selected in `blueline-power`.
/// - When limit < 100: latches `inhibit-charge` at `capacity >= limit`, resumes `auto` at `<= limit - 5`.
/// - When limit == 100 ("off"): latches full-charge bypass (`inhibit-charge`) at 100% / Full,
///   releases to `auto` when unplugged or capacity drops to `<= 95%`.
fn evaluate_charge_guard(tcpm_dir: &mut Option<PathBuf>) -> BatteryState {
    let boot_id = read_trimmed(BOOT_ID_NODE).unwrap_or_default();
    clear_stale_latch(CHARGE_BYPASS_LATCH, &boot_id);
    clear_stale_latch(CHARGE_LIMIT_LATCH, &boot_id);

    let st = read_battery_state(tcpm_dir);
    let manual = read_manual_mode();

    match manual {
        ManualMode::InhibitCharge => {
            set_charge_behaviour("inhibit-charge");
            return read_battery_state(tcpm_dir);
        }
        ManualMode::ForceDischarge => {
            set_charge_behaviour("force-discharge");
            return read_battery_state(tcpm_dir);
        }
        ManualMode::Auto => {}
    }

    if st.limit < 100 {
        // Switching to an active charge limit clears any 100%-full bypass latch.
        if Path::new(CHARGE_BYPASS_LATCH).exists() {
            let _ = fs::remove_file(CHARGE_BYPASS_LATCH);
        }
        let resume_thr = st.limit.saturating_sub(HYSTERESIS_PCT);
        if st.capacity >= st.limit {
            set_charge_behaviour("inhibit-charge");
            write_state_file(CHARGE_LIMIT_LATCH, &format!("{boot_id}\n"));
        } else if st.capacity <= resume_thr {
            if Path::new(CHARGE_LIMIT_LATCH).exists() {
                let _ = fs::remove_file(CHARGE_LIMIT_LATCH);
            }
            set_charge_behaviour("auto");
        } else if Path::new(CHARGE_LIMIT_LATCH).exists() {
            set_charge_behaviour("inhibit-charge");
        } else {
            set_charge_behaviour("auto");
        }
    } else {
        // Charge limit disabled ("off"): clear limit latch and run GTS9 full-charge auto-bypass.
        if Path::new(CHARGE_LIMIT_LATCH).exists() {
            let _ = fs::remove_file(CHARGE_LIMIT_LATCH);
            set_charge_behaviour("auto");
        }
        let has_full_latch = Path::new(CHARGE_BYPASS_LATCH).exists();
        if !st.online {
            if has_full_latch && st.capacity <= 95 {
                let _ = fs::remove_file(CHARGE_BYPASS_LATCH);
                set_charge_behaviour("auto");
            }
        } else if st.capacity >= 100 || (st.status.eq_ignore_ascii_case("Full") && st.capacity >= 95)
        {
            set_charge_behaviour("inhibit-charge");
            write_state_file(CHARGE_BYPASS_LATCH, &format!("{boot_id}\n"));
        } else if st.capacity <= 95 && has_full_latch {
            let _ = fs::remove_file(CHARGE_BYPASS_LATCH);
            set_charge_behaviour("auto");
        } else if !has_full_latch {
            set_charge_behaviour("auto");
        }
    }

    read_battery_state(tcpm_dir)
}

/// Port of Galaxy Tab S9 `suspend_guard.rs`:
/// Returns `0` to allow suspend, `1` to abort suspend while plugged in & below target limit
/// so the battery reaches the exact limit and latches hardware bypass before sleeping.
fn run_suspend_charge_guard() -> i32 {
    let mut tcpm_dir = find_tcpm_dir();
    let st = evaluate_charge_guard(&mut tcpm_dir);

    if !st.online {
        return 0;
    }
    if read_manual_mode() != ManualMode::Auto {
        return 0;
    }
    if read_live_charge_behaviour() == "inhibit-charge" {
        return 0;
    }

    if st.limit < 100 {
        if st.capacity < st.limit {
            return 1;
        }
        return 0;
    }

    if st.capacity < 100 && !st.status.eq_ignore_ascii_case("Full") {
        return 1;
    }
    0
}

fn open_uevent_socket() -> Option<OwnedFd> {
    let fd = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_DGRAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
            libc::NETLINK_KOBJECT_UEVENT,
        )
    };
    if fd < 0 {
        return None;
    }
    let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    addr.nl_family = libc::AF_NETLINK as libc::sa_family_t;
    addr.nl_pid = std::process::id();
    addr.nl_groups = 1; // kernel uevents
    let rc = unsafe {
        libc::bind(
            fd,
            (&addr as *const libc::sockaddr_nl).cast::<libc::sockaddr>(),
            std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
        )
    };
    if rc < 0 {
        unsafe { libc::close(fd) };
        return None;
    }
    Some(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn drain_uevent_socket(fd: i32) {
    let mut buf = [0u8; 4096];
    loop {
        let n = unsafe { libc::recv(fd, buf.as_mut_ptr().cast::<libc::c_void>(), buf.len(), 0) };
        if n <= 0 {
            break;
        }
    }
}

/// Event-driven background charge guard daemon (`blueline-charge-guard.service`).
fn run_charge_guard_daemon() -> i32 {
    let mut tcpm_dir = find_tcpm_dir();
    let uevent = open_uevent_socket();

    loop {
        let st = evaluate_charge_guard(&mut tcpm_dir);
        // Poll quickly (3s) when external power is connected so GUI setting changes and
        // threshold crossings react promptly; sleep deeply (60s, uevent-woken) on battery.
        let timeout_ms: libc::c_int = if st.online { 3000 } else { 60_000 };

        if let Some(ref sock) = uevent {
            let mut pfd = libc::pollfd {
                fd: sock.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let ready = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
            if ready > 0 && (pfd.revents & libc::POLLIN) != 0 {
                drain_uevent_socket(sock.as_raw_fd());
            }
        } else {
            thread::sleep(Duration::from_millis(timeout_ms as u64));
        }
    }
}

struct Framebuffer {
    file: File,
    width: usize,
    height: usize,
    stride_px: usize,
    r_shift: u32,
    g_shift: u32,
    b_shift: u32,
    vinfo: FbVarScreeninfo,
    has_vinfo: bool,
    pixels: Vec<u32>,
}

impl Framebuffer {
    fn open() -> Option<Self> {
        let file = OpenOptions::new().read(true).write(true).open(FB_NODE).ok()?;

        let mut vinfo = FbVarScreeninfo::default();
        let has_vinfo = unsafe {
            libc::ioctl(
                file.as_raw_fd(),
                FBIOGET_VSCREENINFO,
                &mut vinfo as *mut FbVarScreeninfo,
            ) == 0
        };

        let mut finfo = FbFixScreeninfo::default();
        let has_finfo = unsafe {
            libc::ioctl(
                file.as_raw_fd(),
                FBIOGET_FSCREENINFO,
                &mut finfo as *mut FbFixScreeninfo,
            ) == 0
        };

        let (width, height) = if has_vinfo && vinfo.xres > 0 && vinfo.yres > 0 {
            (vinfo.xres as usize, vinfo.yres as usize)
        } else if let Some(sz) = read_trimmed(FB_SIZE_NODE) {
            let mut parts = sz.split(',');
            let w = parts.next().and_then(|s| s.parse().ok()).unwrap_or(1080);
            let h = parts.next().and_then(|s| s.parse().ok()).unwrap_or(2160);
            (w, h)
        } else {
            (1080, 2160)
        };

        let stride_px = if has_finfo && finfo.line_length as usize >= width * 4 {
            (finfo.line_length as usize) / 4
        } else {
            width
        };

        let (r_shift, g_shift, b_shift) =
            if has_vinfo && vinfo.bits_per_pixel == 32 && vinfo.red.length == 8 {
                (vinfo.red.offset, vinfo.green.offset, vinfo.blue.offset)
            } else {
                (16, 8, 0)
            };

        let pixels = vec![0u32; stride_px * height];
        Some(Self {
            file,
            width,
            height,
            stride_px,
            r_shift,
            g_shift,
            b_shift,
            vinfo,
            has_vinfo,
            pixels,
        })
    }

    fn clear(&mut self) {
        self.pixels.fill(0);
    }

    #[inline]
    fn blend_pixel(&mut self, x: i32, y: i32, rgb: (u8, u8, u8), alpha: f32) {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
            return;
        }
        let a = alpha.clamp(0.0, 1.0);
        if a <= 0.001 {
            return;
        }
        let idx = (y as usize) * self.stride_px + (x as usize);
        let dst = self.pixels[idx];
        let dr = ((dst >> self.r_shift) & 0xff) as f32;
        let dg = ((dst >> self.g_shift) & 0xff) as f32;
        let db = ((dst >> self.b_shift) & 0xff) as f32;

        let r = (rgb.0 as f32 * a + dr * (1.0 - a)).round().clamp(0.0, 255.0) as u32;
        let g = (rgb.1 as f32 * a + dg * (1.0 - a)).round().clamp(0.0, 255.0) as u32;
        let b = (rgb.2 as f32 * a + db * (1.0 - a)).round().clamp(0.0, 255.0) as u32;
        self.pixels[idx] = (r << self.r_shift) | (g << self.g_shift) | (b << self.b_shift);
    }

    fn flush(&mut self) {
        let bytes = unsafe {
            std::slice::from_raw_parts(
                self.pixels.as_ptr() as *const u8,
                self.pixels.len() * std::mem::size_of::<u32>(),
            )
        };
        if self.file.seek(SeekFrom::Start(0)).is_ok() {
            let _ = self.file.write_all(bytes);
        }
        if self.has_vinfo {
            unsafe {
                libc::ioctl(
                    self.file.as_raw_fd(),
                    FBIOPAN_DISPLAY,
                    &mut self.vinfo as *mut FbVarScreeninfo,
                );
            }
        }
    }
}

/// Smooth anti-aliased circular arc with rounded endcaps (angles in radians, 0 = +X, clockwise).
fn draw_arc(
    fb: &mut Framebuffer,
    cx: f32,
    cy: f32,
    radius: f32,
    start_rad: f32,
    sweep_rad: f32,
    half_w: f32,
    rgb: (u8, u8, u8),
) {
    if sweep_rad <= 0.001 {
        return;
    }
    let full = sweep_rad >= std::f32::consts::TAU - 0.001;
    let pad = half_w + 2.5;
    let min_x = (cx - radius - pad).floor() as i32;
    let max_x = (cx + radius + pad).ceil() as i32;
    let min_y = (cy - radius - pad).floor() as i32;
    let max_y = (cy + radius + pad).ceil() as i32;

    let sx = cx + radius * start_rad.cos();
    let sy = cy + radius * start_rad.sin();
    let end_rad = start_rad + sweep_rad;
    let ex = cx + radius * end_rad.cos();
    let ey = cy + radius * end_rad.sin();

    for y in min_y..=max_y {
        let py = y as f32 + 0.5;
        let dy = py - cy;
        for x in min_x..=max_x {
            let px = x as f32 + 0.5;
            let dx = px - cx;
            let r = (dx * dx + dy * dy).sqrt();

            let dist = if full {
                (r - radius).abs()
            } else {
                let mut rel = dy.atan2(dx) - start_rad;
                while rel < 0.0 {
                    rel += std::f32::consts::TAU;
                }
                while rel >= std::f32::consts::TAU {
                    rel -= std::f32::consts::TAU;
                }
                if rel <= sweep_rad {
                    (r - radius).abs()
                } else {
                    let ds = ((px - sx).powi(2) + (py - sy).powi(2)).sqrt();
                    let de = ((px - ex).powi(2) + (py - ey).powi(2)).sqrt();
                    ds.min(de)
                }
            };

            let sd = dist - half_w;
            if sd < 1.0 {
                let cov = (0.5 - sd).clamp(0.0, 1.0);
                fb.blend_pixel(x, y, rgb, cov);
            }
        }
    }
}

/// Subtle radial Adwaita halo glow behind the active progress ring.
fn draw_subtle_ring_glow(
    fb: &mut Framebuffer,
    cx: f32,
    cy: f32,
    radius: f32,
    glow_w: f32,
    rgb: (u8, u8, u8),
    max_alpha: f32,
) {
    let pad = glow_w + 2.0;
    let min_x = (cx - radius - pad).floor() as i32;
    let max_x = (cx + radius + pad).ceil() as i32;
    let min_y = (cy - radius - pad).floor() as i32;
    let max_y = (cy + radius + pad).ceil() as i32;

    for y in min_y..=max_y {
        let dy = y as f32 + 0.5 - cy;
        for x in min_x..=max_x {
            let dx = x as f32 + 0.5 - cx;
            let d = ((dx * dx + dy * dy).sqrt() - radius).abs();
            if d < glow_w {
                let t = 1.0 - d / glow_w;
                fb.blend_pixel(x, y, rgb, t * t * max_alpha);
            }
        }
    }
}

#[inline]
fn point_in_tri(px: f32, py: f32, a: (f32, f32), b: (f32, f32), c: (f32, f32)) -> bool {
    let d1 = (px - b.0) * (a.1 - b.1) - (a.0 - b.0) * (py - b.1);
    let d2 = (px - c.0) * (b.1 - c.1) - (b.0 - c.0) * (py - c.1);
    let d3 = (px - a.0) * (c.1 - a.1) - (c.0 - a.0) * (py - a.1);
    let has_neg = (d1 < 0.0) || (d2 < 0.0) || (d3 < 0.0);
    let has_pos = (d1 > 0.0) || (d2 > 0.0) || (d3 > 0.0);
    !(has_neg && has_pos)
}

/// Crisp 4x4 supersampled Adwaita lightning bolt centered at (cx, cy).
fn draw_bolt(fb: &mut Framebuffer, cx: f32, cy: f32, h: f32, rgb: (u8, u8, u8)) {
    let s = h / 32.0;
    let t1 = (
        (cx + 2.5 * s, cy - 16.0 * s),
        (cx - 10.5 * s, cy + 1.5 * s),
        (cx + 0.5 * s, cy + 1.5 * s),
    );
    let t2 = (
        (cx - 0.5 * s, cy - 1.5 * s),
        (cx + 10.5 * s, cy - 1.5 * s),
        (cx - 2.5 * s, cy + 16.0 * s),
    );
    let min_x = (cx - 12.0 * s).floor() as i32;
    let max_x = (cx + 12.0 * s).ceil() as i32;
    let min_y = (cy - 17.0 * s).floor() as i32;
    let max_y = (cy + 17.0 * s).ceil() as i32;

    for y in min_y..=max_y {
        for x in min_x..=max_x {
            let mut hits = 0u32;
            for sy in 0..4 {
                let py = y as f32 + (sy as f32 + 0.5) * 0.25;
                for sx in 0..4 {
                    let px = x as f32 + (sx as f32 + 0.5) * 0.25;
                    if point_in_tri(px, py, t1.0, t1.1, t1.2)
                        || point_in_tri(px, py, t2.0, t2.1, t2.2)
                    {
                        hits += 1;
                    }
                }
            }
            if hits > 0 {
                fb.blend_pixel(x, y, rgb, hits as f32 / 16.0);
            }
        }
    }
}

fn find_glyph(table: &[BakedGlyph], ch: char) -> Option<&BakedGlyph> {
    table.iter().find(|g| g.ch == ch)
}

fn draw_baked_glyph(
    fb: &mut Framebuffer,
    g: &BakedGlyph,
    base_x: i32,
    base_y: i32,
    rgb: (u8, u8, u8),
) {
    let w = g.width as usize;
    let h = g.height as usize;
    if w == 0 || h == 0 || g.rle_len == 0 {
        return;
    }
    let x0 = base_x + g.x_off as i32;
    let y0 = base_y + g.y_off as i32;
    let start = g.rle_offset as usize;
    let end = start + g.rle_len as usize;
    let mut idx = 0usize;

    for pair in RLE_DATA[start..end].chunks_exact(2) {
        let count = pair[0] as usize;
        let alpha = pair[1];
        if alpha == 0 {
            idx += count;
        } else {
            let af = alpha as f32 / 255.0;
            for _ in 0..count {
                let gx = (idx % w) as i32;
                let gy = (idx / w) as i32;
                fb.blend_pixel(x0 + gx, y0 + gy, rgb, af);
                idx += 1;
            }
        }
    }
}

fn draw_debian_logo(fb: &mut Framebuffer, center_x: f32, center_y: f32) {
    let x0 = (center_x - DEBIAN_LOGO_W as f32 * 0.5).round() as i32;
    let y0 = (center_y - DEBIAN_LOGO_H as f32 * 0.5).round() as i32;
    let mut idx = 0usize;
    for chunk in DEBIAN_LOGO_RGBA_RLE.chunks_exact(5) {
        let count = chunk[0] as usize;
        let a = chunk[4];
        if a == 0 {
            idx += count;
        } else {
            let rgb = (chunk[1], chunk[2], chunk[3]);
            let af = a as f32 / 255.0;
            for _ in 0..count {
                let lx = (idx % DEBIAN_LOGO_W) as i32;
                let ly = (idx / DEBIAN_LOGO_W) as i32;
                fb.blend_pixel(x0 + lx, y0 + ly, rgb, af);
                idx += 1;
            }
        }
    }
}

fn measure_baked_string(table: &[BakedGlyph], text: &str, tracking: i32) -> (i32, i32, i32, i32) {
    let mut cur = 0i32;
    let mut min_x = i32::MAX;
    let mut max_x = i32::MIN;
    let mut min_y = i32::MAX;
    let mut max_y = i32::MIN;
    let chars: Vec<char> = text.chars().collect();
    for (i, &ch) in chars.iter().enumerate() {
        let Some(g) = find_glyph(table, ch) else {
            continue;
        };
        if g.width > 0 {
            min_x = min_x.min(cur + g.x_off as i32);
            max_x = max_x.max(cur + g.x_off as i32 + g.width as i32);
            min_y = min_y.min(g.y_off as i32);
            max_y = max_y.max(g.y_off as i32 + g.height as i32);
        }
        cur += g.advance as i32;
        if i + 1 < chars.len() {
            cur += tracking;
        }
    }
    if min_x > max_x {
        (0, cur, 0, 0)
    } else {
        (min_x, max_x, min_y, max_y)
    }
}

/// Format charging power cleanly: integer watts at >= 10 W ("16 W"),
/// 0.1 W resolution below 10 W ("7.5 W"), or None when < 0.5 W / not charging.
pub fn quantize_watts_tenths(charging: bool, watts: Option<f64>) -> Option<u16> {
    if !charging {
        return None;
    }
    let w = watts?;
    if !w.is_finite() || w < 0.5 {
        return None;
    }
    if w >= 10.0 {
        Some((w.round() as u16) * 10)
    } else {
        Some((w * 10.0).round() as u16)
    }
}

pub fn format_watts_tenths(tenths: u16) -> String {
    if tenths >= 100 {
        format!("{} W", tenths / 10)
    } else {
        format!("{}.{} W", tenths / 10, tenths % 10)
    }
}

/// Render the minimal Adwaita / Debian offline charging frame for 1080x2160 portrait OLED.
fn render_charging_frame(
    fb: &mut Framebuffer,
    capacity: u8,
    charging: bool,
    reached_limit: bool,
    watts_tenths: Option<u16>,
) {
    fb.clear();

    let w = fb.width as f32;
    let h = fb.height as f32;
    let cx = w * 0.5;
    let cy = h * 0.445;

    let cap = capacity.min(100);
    let ring_r = 280.0_f32;
    let ring_hw = 15.0_f32;

    // Adwaita + Debian Crimson semantic palette.
    let track_rgb = (31u8, 31u8, 31u8);
    let accent_rgb = if reached_limit || cap >= 100 {
        (215u8, 10u8, 83u8) // Debian Crimson Red (#D70A53)
    } else if cap <= 10 {
        (237u8, 51u8, 59u8) // Adwaita Red (#ed333b)
    } else if cap <= 20 {
        (246u8, 211u8, 45u8) // Adwaita Yellow (#f6d32d)
    } else {
        (51u8, 209u8, 122u8) // Adwaita Green (#33d17a)
    };

    // Subtle radial halo + dark track + crisp progress arc from 12 o'clock.
    if cap > 0 {
        draw_subtle_ring_glow(fb, cx, cy, ring_r, 56.0, accent_rgb, 0.09);
    }
    draw_arc(
        fb,
        cx,
        cy,
        ring_r,
        0.0,
        std::f32::consts::TAU,
        ring_hw,
        track_rgb,
    );
    if cap > 0 {
        let sweep = std::f32::consts::TAU * (cap as f32 / 100.0);
        draw_arc(
            fb,
            cx,
            cy,
            ring_r,
            -std::f32::consts::FRAC_PI_2,
            sweep,
            ring_hw,
            accent_rgb,
        );
    }

    let show_bolt = charging && !reached_limit && cap < 100;
    let show_watts = if reached_limit || cap >= 100 {
        None
    } else {
        watts_tenths
    };
    let has_subrow = show_bolt || show_watts.is_some();

    // Baked Adwaita Sans Bold percentage centered optically inside the ring.
    let num_str = format!("{cap}");
    let pct_gap = 10i32;
    let num_adv: i32 = num_str
        .chars()
        .filter_map(|c| find_glyph(GLYPHS_BIG, c))
        .map(|g| g.advance as i32)
        .sum();
    let first_xoff = num_str
        .chars()
        .next()
        .and_then(|c| find_glyph(GLYPHS_BIG, c))
        .map(|g| g.x_off as i32)
        .unwrap_or(0);
    let mut dig_y0 = i32::MAX;
    let mut dig_y1 = i32::MIN;
    for ch in num_str.chars() {
        if let Some(g) = find_glyph(GLYPHS_BIG, ch) {
            dig_y0 = dig_y0.min(g.y_off as i32);
            dig_y1 = dig_y1.max(g.y_off as i32 + g.height as i32);
        }
    }
    if dig_y0 > dig_y1 {
        dig_y0 = -118;
        dig_y1 = 0;
    }

    let pct_glyph = find_glyph(GLYPHS_PCT, '%');
    let max_x = if let Some(pg) = pct_glyph {
        num_adv + pct_gap + pg.x_off as i32 + pg.width as i32
    } else {
        num_adv
    };
    let pct_center_y = if has_subrow { cy - 30.0 } else { cy };
    let start_x = (cx - (first_xoff + max_x) as f32 * 0.5).round() as i32;
    let base_y = (pct_center_y - (dig_y0 + dig_y1) as f32 * 0.5).round() as i32;

    let mut cur_x = start_x;
    for ch in num_str.chars() {
        if let Some(g) = find_glyph(GLYPHS_BIG, ch) {
            draw_baked_glyph(fb, g, cur_x, base_y, (255, 255, 255));
            cur_x += g.advance as i32;
        }
    }
    if let Some(pg) = pct_glyph {
        draw_baked_glyph(fb, pg, cur_x + pct_gap, base_y, (255, 255, 255));
    }

    // Inline status row inside the ring below percentage: "[bolt] 16 W".
    let row_cy = cy + 94.0;
    let bolt_h = 34.0_f32;
    let bolt_w = 21.0_f32 * (bolt_h / 32.0);
    let bolt_gap = 12.0_f32;
    let tracking = 2i32;

    match (show_bolt, show_watts) {
        (true, Some(tenths)) => {
            let watts_str = format_watts_tenths(tenths);
            let (w_min, w_max, w_y0, w_y1) =
                measure_baked_string(GLYPHS_WATTS, &watts_str, tracking);
            let text_w = (w_max - w_min) as f32;
            let row_w = bolt_w + bolt_gap + text_w;
            let row_left = cx - row_w * 0.5;

            draw_bolt(fb, row_left + bolt_w * 0.5, row_cy, bolt_h, accent_rgb);

            let mut wx = (row_left + bolt_w + bolt_gap - w_min as f32).round() as i32;
            let wy = (row_cy - (w_y0 + w_y1) as f32 * 0.5).round() as i32;
            for ch in watts_str.chars() {
                if let Some(g) = find_glyph(GLYPHS_WATTS, ch) {
                    draw_baked_glyph(fb, g, wx, wy, (184, 184, 184));
                    wx += g.advance as i32 + tracking;
                }
            }
        }
        (true, None) => {
            draw_bolt(fb, cx, row_cy, bolt_h, accent_rgb);
        }
        (false, Some(tenths)) => {
            let watts_str = format_watts_tenths(tenths);
            let (w_min, w_max, w_y0, w_y1) =
                measure_baked_string(GLYPHS_WATTS, &watts_str, tracking);
            let mut wx = (cx - (w_min + w_max) as f32 * 0.5).round() as i32;
            let wy = (row_cy - (w_y0 + w_y1) as f32 * 0.5).round() as i32;
            for ch in watts_str.chars() {
                if let Some(g) = find_glyph(GLYPHS_WATTS, ch) {
                    draw_baked_glyph(fb, g, wx, wy, (184, 184, 184));
                    wx += g.advance as i32 + tracking;
                }
            }
        }
        (false, None) => {}
    }

    // Exact Plymouth boot splash Debian lockup position (y = 0.885 * H).
    draw_debian_logo(fb, cx, h * 0.885);

    fb.flush();
}

fn set_screen_on(bl_dir: &Path, on: bool) {
    let bl_power = bl_dir.join("bl_power");
    let brightness = bl_dir.join("brightness");
    if on {
        let max_bl = read_i64(bl_dir.join("max_brightness")).unwrap_or(1023);
        let target = CHARGER_BRIGHTNESS.clamp(1, max_bl.max(1));
        write_line(&bl_power, "0");
        write_line(&brightness, &target.to_string());
    } else {
        write_line(&brightness, "0");
        write_line(&bl_power, "4");
    }
}

fn open_input_devices() -> Vec<File> {
    let mut files = Vec::new();
    let Ok(entries) = fs::read_dir("/dev/input") else {
        return files;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.starts_with("event") {
            continue;
        }
        if let Ok(f) = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(entry.path())
        {
            files.push(f);
        }
    }
    files
}

fn read_events_sync(file: &mut File) -> Vec<InputEvent> {
    let mut out = Vec::new();
    let sz = std::mem::size_of::<InputEvent>();
    let mut buf = vec![0u8; sz * 16];
    loop {
        match file.read(&mut buf) {
            Ok(n) if n >= sz => {
                for chunk in buf[..n].chunks_exact(sz) {
                    let ev =
                        unsafe { std::ptr::read_unaligned(chunk.as_ptr() as *const InputEvent) };
                    out.push(ev);
                }
            }
            _ => break,
        }
    }
    out
}

fn run_charger_ui(args: &[String]) -> i32 {
    let preview = args.iter().any(|a| a == "--preview");
    let mut fb_opt = None;
    for _ in 0..15 {
        if let Some(fb) = Framebuffer::open() {
            fb_opt = Some(fb);
            break;
        }
        thread::sleep(Duration::from_millis(200));
    }
    let Some(mut fb) = fb_opt else {
        eprintln!("blueline-charger: failed to open {FB_NODE}");
        return 1;
    };

    let bl_dir = find_backlight_dir();
    let mut tcpm_dir = find_tcpm_dir();

    if preview {
        let st = read_battery_state(&mut tcpm_dir);
        let watts = st.watts_tenths.or(Some(160));
        render_charging_frame(
            &mut fb,
            st.capacity,
            st.charging || st.capacity < 100,
            st.reached_limit,
            watts,
        );
        thread::sleep(Duration::from_secs(5));
        fb.clear();
        fb.flush();
        return 0;
    }

    let mut files = open_input_devices();
    set_screen_on(&bl_dir, true);

    let mut screen_on = true;
    let mut screen_deadline = Instant::now() + Duration::from_secs(SCREEN_ON_SECS);
    let mut last_drawn: Option<(u8, bool, bool, Option<u16>)> = None;
    let mut last_draw_at: Option<Instant> = None;
    let mut power_down_since: Option<Instant> = None;
    let mut unplugged_since: Option<Instant> = None;
    let mut last_guard_at = Instant::now() - Duration::from_secs(10);

    loop {
        let now = Instant::now();
        // Enforce persisted charge limit & full-charge bypass every 2 seconds while charging offline.
        let st = if now.duration_since(last_guard_at) >= Duration::from_secs(2) {
            last_guard_at = now;
            evaluate_charge_guard(&mut tcpm_dir)
        } else {
            read_battery_state(&mut tcpm_dir)
        };

        // Shut down cleanly if all power sources have been unplugged for 3 seconds.
        if st.online {
            unplugged_since = None;
        } else {
            let since = *unplugged_since.get_or_insert(now);
            if now.duration_since(since) >= Duration::from_secs(UNPLUG_POWEROFF_SECS) {
                fb.clear();
                fb.flush();
                set_screen_on(&bl_dir, false);
                let _ = fs::write(POWEROFF_SENTINEL, b"1\n");
                let _ = Command::new("/usr/bin/systemctl").arg("poweroff").status();
                return 0;
            }
        }

        // Long-press power button (>= 1.5s) boots straight into Debian + Denial.
        if let Some(down_at) = power_down_since {
            if now.duration_since(down_at) >= Duration::from_millis(LONG_PRESS_MS) {
                fb.clear();
                fb.flush();
                set_screen_on(&bl_dir, true);
                let _ = Command::new("/usr/bin/systemctl")
                    .args(["isolate", "--no-block", "graphical.target"])
                    .status();
                return 0;
            }
        }

        // Auto-blank OLED after SCREEN_ON_SECS to prevent burn-in.
        if screen_on && now >= screen_deadline {
            fb.clear();
            fb.flush();
            set_screen_on(&bl_dir, false);
            screen_on = false;
            last_drawn = None;
            last_draw_at = None;
        }

        if screen_on {
            let cur_key = (st.capacity, st.charging, st.reached_limit, st.watts_tenths);
            let must_draw = match last_drawn {
                None => true,
                Some((prev_cap, prev_chg, prev_lim, _))
                    if prev_cap != st.capacity
                        || prev_chg != st.charging
                        || prev_lim != st.reached_limit =>
                {
                    true
                }
                Some(prev) if prev != cur_key => last_draw_at
                    .map(|t| now.duration_since(t) >= Duration::from_millis(POWER_REDRAW_INTERVAL_MS))
                    .unwrap_or(true),
                _ => false,
            };
            if must_draw {
                render_charging_frame(
                    &mut fb,
                    st.capacity,
                    st.charging,
                    st.reached_limit,
                    st.watts_tenths,
                );
                last_drawn = Some(cur_key);
                last_draw_at = Some(now);
            }
        }

        let timeout_ms = if screen_on || power_down_since.is_some() {
            50
        } else {
            400
        };

        if files.is_empty() {
            thread::sleep(Duration::from_millis(timeout_ms as u64));
            files = open_input_devices();
            continue;
        }

        let mut pollfds: Vec<libc::pollfd> = files
            .iter()
            .map(|f| libc::pollfd {
                fd: f.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();

        let ready = unsafe {
            libc::poll(
                pollfds.as_mut_ptr(),
                pollfds.len() as libc::nfds_t,
                timeout_ms,
            )
        };
        if ready <= 0 {
            continue;
        }

        for (idx, pfd) in pollfds.iter().enumerate() {
            if (pfd.revents & libc::POLLIN) == 0 {
                continue;
            }
            for ev in read_events_sync(&mut files[idx]) {
                if ev.type_ == EV_KEY && ev.code == KEY_POWER {
                    if ev.value == 1 {
                        power_down_since = Some(Instant::now());
                        if !screen_on {
                            set_screen_on(&bl_dir, true);
                            screen_on = true;
                            last_drawn = None;
                        }
                        screen_deadline = Instant::now() + Duration::from_secs(SCREEN_ON_SECS);
                    } else if ev.value == 0 {
                        power_down_since = None;
                    }
                }
            }
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let sub = args.first().map(String::as_str).unwrap_or("ui");

    let rc = match sub {
        "guard" => run_charge_guard_daemon(),
        "apply" => {
            let mut tcpm = find_tcpm_dir();
            evaluate_charge_guard(&mut tcpm);
            0
        }
        "suspend-guard" => run_suspend_charge_guard(),
        "--check-cmdline" => {
            let cmdline = fs::read_to_string("/proc/cmdline").unwrap_or_default();
            if parse_charger_cmdline(&cmdline) {
                0
            } else {
                1
            }
        }
        "ui" => run_charger_ui(args.get(1..).unwrap_or(&[])),
        _ => run_charger_ui(&args),
    };
    std::process::exit(rc);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn charger_cmdline_uses_last_value() {
        assert!(!parse_charger_cmdline("root=LABEL=DEBIAN_ROOT quiet splash"));
        assert!(parse_charger_cmdline(
            "root=LABEL=DEBIAN_ROOT androidboot.mode=charger"
        ));
        assert!(!parse_charger_cmdline(
            "androidboot.mode=charger androidboot.mode=normal"
        ));
        assert!(parse_charger_cmdline("quiet lpcharge=1"));
        assert!(!parse_charger_cmdline("quiet lpcharge=1 lpcharge=0"));
    }

    #[test]
    fn charge_limit_parsing_handles_defaults() {
        assert_eq!(parse_charge_limit("off"), 100);
        assert_eq!(parse_charge_limit("0"), 100);
        assert_eq!(parse_charge_limit("100"), 100);
        assert_eq!(parse_charge_limit("80\n"), 80);
        assert_eq!(parse_charge_limit("60"), 60);
        assert_eq!(parse_charge_limit("90"), 90);
        assert_eq!(parse_charge_limit("garbage"), 100);
    }

    #[test]
    fn watts_formatting_is_clean() {
        assert_eq!(quantize_watts_tenths(false, Some(16.2)), None);
        assert_eq!(quantize_watts_tenths(true, Some(0.3)), None);
        assert_eq!(quantize_watts_tenths(true, Some(-5.0)), None);
        assert_eq!(
            quantize_watts_tenths(true, Some(7.46)).map(format_watts_tenths),
            Some("7.5 W".to_string())
        );
        assert_eq!(
            quantize_watts_tenths(true, Some(16.4)).map(format_watts_tenths),
            Some("16 W".to_string())
        );
    }
}
