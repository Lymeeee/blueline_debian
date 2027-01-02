use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use denial_look::{Look, PRESSED_FILL, SettingsWatch};
use denial_look_gpui::{Icon, color, control_fill, control_radius, island, solid};
use gpui::{
    AnyElement, AsyncApp, ClickEvent, Context, FocusHandle, Focusable, Font, FontWeight,
    ScrollHandle, WeakEntity, Window, div, prelude::*, px,
};

use crate::ui::{
    Notice, ROW_GAP, ROW_PAD, icon_tile, info_row, radio_dot, root_shell, section_chip,
    segmented_option, separator, top_bar,
};

const CHARGER_DIR: &str = "/sys/class/power_supply/pmi8998-charger";
const BATTERY_DIR: &str = "/sys/class/power_supply/qcom-battery";
const WIRELESS_DIR: &str = "/sys/class/power_supply/wireless";
const CHARGE_BEHAVIOUR_PATH: &str = "/sys/class/power_supply/pmi8998-charger/charge_behaviour";
const STATE_DIR: &str = "/var/lib/blueline";
const CHARGE_LIMIT_FILE: &str = "/var/lib/blueline/charge-limit";
const CHARGE_MODE_FILE: &str = "/var/lib/blueline/charge-mode";
const AUTO_BL_FILE: &str = "/var/lib/blueline/auto-brightness";
const USB_MODE_FILE: &str = "/var/lib/blueline/usb-mode";
const GNSS_STATE_FILE: &str = "/var/lib/blueline/gnss";
const GNSS_STATUS_FILE: &str = "/run/blueline-gnss.status";
const NFC_STATE_FILE: &str = "/var/lib/blueline/nfc";
const NFC_STATUS_FILE: &str = "/run/blueline-nfc.status";
const HAPTIC_DURATION_PATH: &str = "/sys/class/leds/vibrator/duration";
const HAPTIC_ACTIVATE_PATH: &str = "/sys/class/leds/vibrator/activate";
const HDR_OUTPUT: &str = "DSI-1";
const HDR_WHITE_NITS: &str = "180";
const HDR_PRIMARIES: &str = "bt2020";

#[derive(serde::Deserialize)]
struct GnssStatus {
    state: String,
    lat: Option<f64>,
    lon: Option<f64>,
    alt: Option<f64>,
    sats: Option<u32>,
}

#[derive(serde::Deserialize)]
struct NfcStatus {
    state: String,
    uid: Option<String>,
    protocol: Option<String>,
    sak: Option<String>,
    card_count: Option<u32>,
    error: Option<String>,
}

#[derive(serde::Deserialize)]
struct TitanMBoardId {
    #[serde(rename = "type")]
    board_type: String,
}

#[derive(serde::Deserialize)]
struct TitanMSleepStats {
    wake_count: u64,
    deep_sleep_count: u64,
}

#[derive(serde::Deserialize)]
struct TitanMInfo {
    present: bool,
    version: Option<String>,
    board_id: Option<TitanMBoardId>,
    low_power_stats: Option<TitanMSleepStats>,
    error: Option<String>,
}

#[derive(serde::Deserialize)]
struct SpectralSample {
    present: bool,
    red: Option<u32>,
    green: Option<u32>,
    blue: Option<u32>,
    ir: Option<u32>,
    uv: Option<u32>,
    cct_k: Option<u32>,
    error: Option<String>,
}

fn haptic_click() {
    let _ = fs::write(HAPTIC_DURATION_PATH, "13\n");
    let _ = fs::write(HAPTIC_ACTIVATE_PATH, "1\n");
}

fn find_flash_leds() -> Vec<(PathBuf, u32)> {
    let mut leds = Vec::new();
    let Ok(entries) = fs::read_dir("/sys/class/leds") else {
        return leds;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if !name.contains(":flash") && !name.contains(":torch") {
            continue;
        }
        let dir = entry.path();
        let brightness = dir.join("brightness");
        if !brightness.exists() {
            continue;
        }
        let max = read_i64(dir.join("max_brightness"), 255).max(1) as u32;
        leds.push((brightness, max));
    }
    leds.sort_by(|a, b| a.0.cmp(&b.0));
    leds
}

/// 0 = off, 1 = low (~25%), 2 = high (~55% safe continuous torch)
fn read_torch_level() -> u8 {
    let leds = find_flash_leds();
    let Some((path, max)) = leds.first() else {
        return 0;
    };
    let cur = read_i64(path, 0).max(0) as u32;
    if cur == 0 {
        0
    } else if cur * 100 <= (*max) * 35 {
        1
    } else {
        2
    }
}

fn write_torch_level(level: u8) -> Result<(), String> {
    let leds = find_flash_leds();
    if leds.is_empty() {
        return Err("未检测到闪光灯节点".to_owned());
    }
    for (path, max) in leds {
        let val = match level {
            0 => 0,
            1 => ((max as f32 * 0.25).round() as u32).max(1),
            _ => ((max as f32 * 0.55).round() as u32).max(1),
        };
        fs::write(&path, format!("{val}\n")).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(())
}

fn read_auto_brightness() -> bool {
    let raw = read_text(AUTO_BL_FILE).to_ascii_lowercase();
    if raw.is_empty() {
        return true;
    }
    !matches!(raw.as_str(), "0" | "off" | "false" | "disabled")
}

fn write_auto_brightness(enabled: bool) -> Result<(), String> {
    write_state_file(AUTO_BL_FILE, if enabled { "on" } else { "off" })
}

fn read_usb_mode() -> String {
    let raw = read_text(USB_MODE_FILE).to_ascii_lowercase();
    match raw.as_str() {
        "ncm" | "storage" | "hid" | "uvc" | "off" => raw,
        _ => "ncm".to_owned(),
    }
}

fn write_usb_mode(mode: &str) -> Result<(), String> {
    let out = Command::new("pkexec")
        .args(["/usr/local/sbin/blueline-usb-gadget.sh", mode])
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        if stderr.is_empty() {
            Err(format!("exit {}", out.status))
        } else {
            Err(stderr)
        }
    }
}

fn read_gnss_enabled() -> bool {
    matches!(
        read_text(GNSS_STATE_FILE).to_ascii_lowercase().as_str(),
        "1" | "on" | "true" | "enabled"
    )
}

fn write_gnss_enabled(enabled: bool) -> Result<(), String> {
    write_state_file(GNSS_STATE_FILE, if enabled { "on" } else { "off" })
}

fn read_gnss_summary(enabled: bool) -> String {
    if !enabled {
        return "已关闭（不占用基带休眠功耗）".to_owned();
    }
    let raw = read_text(GNSS_STATUS_FILE);
    let Ok(st) = serde_json::from_str::<GnssStatus>(&raw) else {
        return "正在启动 QMI LOC 搜星...".to_owned();
    };
    let sats = st.sats.unwrap_or(0);
    match st.state.as_str() {
        "fix" => {
            let lat = st.lat.unwrap_or(0.0);
            let lon = st.lon.unwrap_or(0.0);
            if let Some(alt) = st.alt {
                format!("已定位 {lat:.4}, {lon:.4} · 海拔 {alt:.0}m · {sats} 颗星")
            } else {
                format!("已定位 {lat:.4}, {lon:.4} · {sats} 颗星")
            }
        }
        "searching" | "retrying" => format!("搜星中（当前可见 {sats} 颗星）· NMEA 127.0.0.1:2948"),
        "error" => "QMI LOC 启动失败（确认基带在线）".to_owned(),
        _ => "待启动...".to_owned(),
    }
}

fn read_nfc_enabled() -> bool {
    matches!(
        read_text(NFC_STATE_FILE).to_ascii_lowercase().as_str(),
        "1" | "on" | "true" | "enabled"
    )
}

fn write_nfc_enabled(enabled: bool) -> Result<(), String> {
    write_state_file(NFC_STATE_FILE, if enabled { "on" } else { "off" })
}

fn read_nfc_summary(enabled: bool) -> String {
    if !enabled {
        return "已关闭（PN557 硬断电，0 休眠功耗）".to_owned();
    }
    let raw = read_text(NFC_STATUS_FILE);
    let Ok(st) = serde_json::from_str::<NfcStatus>(&raw) else {
        return "正在唤醒 PN557 读卡器...".to_owned();
    };
    match st.state.as_str() {
        "tag" => {
            let uid = st.uid.unwrap_or_else(|| "UNKNOWN".to_owned());
            let proto = st.protocol.unwrap_or_else(|| "NFC".to_owned());
            let cnt = st.card_count.unwrap_or(1);
            if let Some(sak) = st.sak {
                format!("已读卡 #{cnt} · {proto} · UID {uid} (SAK {sak})")
            } else {
                format!("已读卡 #{cnt} · {proto} · UID {uid}")
            }
        }
        "polling" => "等待贴近 NFC 卡片 / 标签（ISO14443-A/B · MIFARE · FeliCa · ISO15693）".to_owned(),
        "error" => format!(
            "NFC 错误：{}",
            st.error.unwrap_or_else(|| "初始化失败".to_owned())
        ),
        _ => "正在唤醒 PN557 读卡器...".to_owned(),
    }
}

fn read_titanm_summary() -> String {
    let out = match Command::new("/usr/local/bin/blueline-titanm")
        .args(["info", "--json"])
        .output()
    {
        Ok(o) => o,
        Err(e) => return format!("无法调用 blueline-titanm：{e}"),
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let Ok(info) = serde_json::from_str::<TitanMInfo>(text.trim()) else {
        return "未检测到 Titan M 响应".to_owned();
    };
    if !info.present || info.error.is_some() {
        return info
            .error
            .unwrap_or_else(|| "未检测到 /dev/citadel0".to_owned());
    }
    let ver = info.version.unwrap_or_else(|| "unknown".to_owned());
    let board = info
        .board_id
        .map(|b| format!(" · Board {}", b.board_type))
        .unwrap_or_default();
    let sleep = info
        .low_power_stats
        .map(|s| format!(" · 唤醒 {} / 深睡 {}", s.wake_count, s.deep_sleep_count))
        .unwrap_or_default();
    format!("在线 · {ver}{board}{sleep}")
}

fn read_spectral_summary() -> String {
    let out = match Command::new("/usr/local/bin/blueline-spectral")
        .arg("--json")
        .output()
    {
        Ok(o) => o,
        Err(e) => return format!("无法调用 blueline-spectral：{e}"),
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let Ok(s) = serde_json::from_str::<SpectralSample>(text.trim()) else {
        return "未检测到 VD6281 输出".to_owned();
    };
    if !s.present || s.error.is_some() {
        return s
            .error
            .unwrap_or_else(|| "未检测到 VD6281 光谱传感器".to_owned());
    }
    let cct = s
        .cct_k
        .map(|k| format!("{k} K"))
        .unwrap_or_else(|| "暗场".to_owned());
    format!(
        "色温 {cct} · R {} / G {} / B {} · IR {} / UV {}",
        s.red.unwrap_or(0),
        s.green.unwrap_or(0),
        s.blue.unwrap_or(0),
        s.ir.unwrap_or(0),
        s.uv.unwrap_or(0),
    )
}

#[derive(Default, Clone)]
struct PowerMetrics {
    capacity: i32,
    status: String,
    voltage_v: f64,
    current_ma: f64,
    power_w: f64,
    temp_c: f64,
    mode: String,
    pd_text: String,
    wireless_text: String,
}

fn read_text(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path)
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
}

fn read_i64(path: impl AsRef<Path>, default: i64) -> i64 {
    read_text(path).parse::<i64>().unwrap_or(default)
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

fn parse_charge_behaviour(raw: &str) -> String {
    for token in raw.split_whitespace() {
        if let Some(inner) = token.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            return inner.to_owned();
        }
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "unknown".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn status_label(raw: &str) -> &'static str {
    match raw {
        "Charging" => "充电中",
        "Discharging" => "放电中",
        "Not charging" => "未充电（旁路）",
        "Full" => "已充满",
        _ => "未知",
    }
}

fn write_mode(mode: &str) -> Result<(), String> {
    let _ = write_state_file(CHARGE_MODE_FILE, mode);
    fs::write(CHARGE_BEHAVIOUR_PATH, format!("{mode}\n")).map_err(|e| e.to_string())
}

fn write_state_file(path: &str, value: &str) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::create_dir_all(STATE_DIR);
    let tmp = format!("{path}.tmp.{}", std::process::id());
    fs::write(&tmp, format!("{value}\n")).map_err(|e| e.to_string())?;
    let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o664));
    fs::rename(&tmp, path).map_err(|e| e.to_string())
}

fn read_saved_limit() -> i32 {
    let raw = read_text(CHARGE_LIMIT_FILE);
    if raw.is_empty() || raw.eq_ignore_ascii_case("off") || raw == "0" || raw == "100" {
        return 0;
    }
    match raw.parse::<i32>() {
        Ok(v) if (50..100).contains(&v) => v,
        _ => 0,
    }
}

fn write_saved_limit(limit_pct: i32) -> Result<(), String> {
    let val = if limit_pct <= 0 || limit_pct >= 100 {
        "off".to_owned()
    } else {
        limit_pct.to_string()
    };
    write_state_file(CHARGE_LIMIT_FILE, &val)?;
    // Selecting a limit returns manual mode to auto so blueline-charge-guard enforces it.
    let _ = write_state_file(CHARGE_MODE_FILE, "auto");
    Ok(())
}

fn read_hdr_enabled() -> Option<bool> {
    let out = Command::new("denialctl")
        .args(["color", "hdr"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("HDR:") else {
            continue;
        };
        let rest = rest.trim();
        let Some(after) = rest.strip_prefix(HDR_OUTPUT) else {
            continue;
        };
        let state = after.trim().trim_start_matches(':').trim();
        if state.starts_with("on") {
            return Some(true);
        }
        if state.starts_with("off") {
            return Some(false);
        }
    }
    None
}

fn write_hdr_enabled(enabled: bool) -> Result<(), String> {
    let mut cmd = Command::new("denialctl");
    cmd.args(["color", "hdr", HDR_OUTPUT]);
    if enabled {
        cmd.args(["on", HDR_WHITE_NITS, HDR_PRIMARIES]);
    } else {
        cmd.arg("off");
    }
    let out = cmd.output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        if stderr.is_empty() {
            Err(format!("exit {}", out.status))
        } else {
            Err(stderr)
        }
    }
}

fn collect_metrics(tcpm_dir: &mut Option<PathBuf>, limit_pct: i32) -> PowerMetrics {
    if tcpm_dir.is_none() {
        *tcpm_dir = find_tcpm_dir();
    }

    let batt = Path::new(BATTERY_DIR);
    let capacity = read_i64(batt.join("capacity"), -1) as i32;
    let status = read_text(batt.join("status"));
    let voltage_v = read_i64(batt.join("voltage_now"), 0) as f64 / 1_000_000.0;
    let current_ma = read_i64(batt.join("current_now"), 0) as f64 / 1_000.0;
    let power_w = voltage_v * (current_ma / 1_000.0);
    let temp_c = read_i64(batt.join("temp"), 0) as f64 / 10.0;

    let mode = parse_charge_behaviour(&read_text(CHARGE_BEHAVIOUR_PATH));
    let _ = limit_pct;

    let pd_text = if let Some(tcpm) = tcpm_dir.as_ref() {
        if read_i64(tcpm.join("online"), 0) != 0 {
            let v = read_i64(tcpm.join("voltage_now"), 0) as f64 / 1_000_000.0;
            let a = read_i64(tcpm.join("current_now"), 0) as f64 / 1_000_000.0;
            format!("{v:.1} V / {a:.2} A")
        } else {
            "未接入".to_owned()
        }
    } else {
        "未接入".to_owned()
    };

    let wl = Path::new(WIRELESS_DIR);
    let wireless_text = if wl.is_dir() && read_i64(wl.join("online"), 0) != 0 {
        let v = read_i64(wl.join("voltage_now"), 0) as f64 / 1_000_000.0;
        let a = read_i64(wl.join("current_now"), 0) as f64 / 1_000_000.0;
        if v > 0.0 || a > 0.0 {
            format!("{v:.1} V / {a:.2} A")
        } else {
            "在线".to_owned()
        }
    } else {
        "离线".to_owned()
    };

    PowerMetrics {
        capacity,
        status,
        voltage_v,
        current_ma,
        power_w,
        temp_c,
        mode,
        pd_text,
        wireless_text,
    }
}

pub struct PowerView {
    look: Look,
    font: Font,
    focus_handle: FocusHandle,
    scroll_handle: ScrollHandle,
    tcpm_dir: Option<PathBuf>,
    limit_pct: i32,
    hdr_enabled: Option<bool>,
    torch_level: u8,
    auto_brightness: bool,
    usb_mode: String,
    gnss_enabled: bool,
    gnss_summary: String,
    nfc_enabled: bool,
    nfc_summary: String,
    titanm_summary: String,
    spectral_summary: String,
    metrics: PowerMetrics,
    notice: Option<Notice>,
    notice_gen: u64,
}

impl PowerView {
    pub fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
        let look = Look::load();
        let font = gpui::font(look.font_family(&cx.text_system().all_font_names()));
        let view = Self {
            look,
            font,
            focus_handle: cx.focus_handle(),
            scroll_handle: ScrollHandle::new(),
            tcpm_dir: None,
            limit_pct: 0,
            hdr_enabled: None,
            torch_level: 0,
            auto_brightness: true,
            usb_mode: "ncm".to_owned(),
            gnss_enabled: false,
            gnss_summary: "已关闭（不占用基带休眠功耗）".to_owned(),
            nfc_enabled: false,
            nfc_summary: "已关闭（PN557 硬断电，0 休眠功耗）".to_owned(),
            titanm_summary: "正在检测 Titan M 安全芯片...".to_owned(),
            spectral_summary: "待机中（按需单次采样，500ms 后自动断电）".to_owned(),
            metrics: PowerMetrics::default(),
            notice: None,
            notice_gen: 0,
        };

        // Initial asynchronous load of sysfs power metrics, persisted states, and HDR status
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let (
                tcpm_dir,
                saved_limit,
                metrics,
                hdr_enabled,
                torch_level,
                auto_brightness,
                usb_mode,
                gnss_enabled,
                gnss_summary,
                nfc_enabled,
                nfc_summary,
                titanm_summary,
            ) = cx
                .background_spawn(async {
                    let mut tcpm = find_tcpm_dir();
                    let lim = read_saved_limit();
                    let m = collect_metrics(&mut tcpm, lim);
                    let hdr = read_hdr_enabled();
                    let torch = read_torch_level();
                    let abl = read_auto_brightness();
                    let usb = read_usb_mode();
                    let gnss = read_gnss_enabled();
                    let gnss_text = read_gnss_summary(gnss);
                    let nfc = read_nfc_enabled();
                    let nfc_text = read_nfc_summary(nfc);
                    let titanm_text = read_titanm_summary();
                    (
                        tcpm,
                        lim,
                        m,
                        hdr,
                        torch,
                        abl,
                        usb,
                        gnss,
                        gnss_text,
                        nfc,
                        nfc_text,
                        titanm_text,
                    )
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                v.tcpm_dir = tcpm_dir;
                v.limit_pct = saved_limit;
                v.metrics = metrics;
                v.hdr_enabled = hdr_enabled;
                v.torch_level = torch_level;
                v.auto_brightness = auto_brightness;
                v.usb_mode = usb_mode;
                v.gnss_enabled = gnss_enabled;
                v.gnss_summary = gnss_summary;
                v.nfc_enabled = nfc_enabled;
                v.nfc_summary = nfc_summary;
                v.titanm_summary = titanm_summary;
                cx.notify();
            });
        })
        .detach();

        // Watch Denial theme/settings changes
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let Ok(mut watch) = SettingsWatch::new() else {
                return;
            };
            while watch.changed().await.is_ok() {
                let (look, hdr_enabled) = cx
                    .background_spawn(async { (Look::load(), read_hdr_enabled()) })
                    .await;
                if this
                    .update(cx, |v, cx| {
                        v.font = gpui::font(look.font_family(&cx.text_system().all_font_names()));
                        v.look = look;
                        v.hdr_enabled = hdr_enabled;
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
            }
        })
        .detach();

        // 1-second metrics polling loop (sysfs I/O runs off UI thread)
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(1))
                    .await;
                let Ok((mut tcpm_dir, limit_pct, gnss_enabled, nfc_enabled)) =
                    this.update(cx, |v, _| {
                        (v.tcpm_dir.clone(), v.limit_pct, v.gnss_enabled, v.nfc_enabled)
                    })
                else {
                    return;
                };
                let (tcpm_dir, metrics, torch_level, gnss_summary, nfc_summary) = cx
                    .background_spawn(async move {
                        let m = collect_metrics(&mut tcpm_dir, limit_pct);
                        let torch = read_torch_level();
                        let gnss_text = read_gnss_summary(gnss_enabled);
                        let nfc_text = read_nfc_summary(nfc_enabled);
                        (tcpm_dir, m, torch, gnss_text, nfc_text)
                    })
                    .await;
                if this
                    .update(cx, |v, cx| {
                        v.tcpm_dir = tcpm_dir;
                        v.metrics = metrics;
                        v.torch_level = torch_level;
                        v.gnss_summary = gnss_summary;
                        v.nfc_summary = nfc_summary;
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
            }
        })
        .detach();

        view
    }

    fn show_notice(&mut self, text: String, error: bool, cx: &mut Context<Self>) {
        self.notice_gen = self.notice_gen.wrapping_add(1);
        let my_gen = self.notice_gen;
        self.notice = Some(Notice { text, error });
        cx.notify();

        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            cx.background_executor()
                .timer(Duration::from_millis(2500))
                .await;
            let _ = this.update(cx, |v, cx| {
                if v.notice_gen == my_gen {
                    v.notice = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn set_mode(&mut self, mode: &str, label: &str, cx: &mut Context<Self>) {
        haptic_click();
        match write_mode(mode) {
            Ok(()) => {
                self.metrics.mode = mode.to_owned();
                self.show_notice(format!("已切换至{label}"), false, cx);
            }
            Err(err) => {
                self.show_notice(format!("写入失败: {err}"), true, cx);
            }
        }
    }

    fn set_hdr(&mut self, enabled: bool, cx: &mut Context<Self>) {
        haptic_click();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_spawn(async move { write_hdr_enabled(enabled) })
                .await;
            let _ = this.update(cx, |v, cx| match res {
                Ok(()) => {
                    v.hdr_enabled = Some(enabled);
                    let msg = if enabled {
                        "已开启 HDR"
                    } else {
                        "已关闭 HDR"
                    };
                    v.show_notice(msg.to_owned(), false, cx);
                }
                Err(err) => {
                    v.show_notice(format!("HDR 切换失败: {err}"), true, cx);
                }
            });
        })
        .detach();
    }

    fn set_torch(&mut self, level: u8, cx: &mut Context<Self>) {
        haptic_click();
        match write_torch_level(level) {
            Ok(()) => {
                self.torch_level = level;
                let msg = match level {
                    0 => "已关闭手电筒",
                    1 => "手电筒：低亮模式",
                    _ => "手电筒：高亮模式",
                };
                self.show_notice(msg.to_owned(), false, cx);
            }
            Err(err) => {
                self.show_notice(format!("手电筒控制失败: {err}"), true, cx);
            }
        }
    }

    fn set_auto_brightness(&mut self, enabled: bool, cx: &mut Context<Self>) {
        haptic_click();
        match write_auto_brightness(enabled) {
            Ok(()) => {
                self.auto_brightness = enabled;
                let msg = if enabled {
                    "已开启 60Hz 平滑自动亮度"
                } else {
                    "已关闭自动亮度"
                };
                self.show_notice(msg.to_owned(), false, cx);
            }
            Err(err) => {
                self.show_notice(format!("保存自动亮度失败: {err}"), true, cx);
            }
        }
    }

    fn set_usb_mode(&mut self, mode: &'static str, label: &'static str, cx: &mut Context<Self>) {
        haptic_click();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_spawn(async move { write_usb_mode(mode) })
                .await;
            let _ = this.update(cx, |v, cx| match res {
                Ok(()) => {
                    v.usb_mode = mode.to_owned();
                    v.show_notice(format!("USB-C 已切换为：{label}"), false, cx);
                }
                Err(err) => {
                    v.show_notice(format!("USB 模式切换失败: {err}"), true, cx);
                }
            });
        })
        .detach();
    }

    fn set_gnss(&mut self, enabled: bool, cx: &mut Context<Self>) {
        haptic_click();
        match write_gnss_enabled(enabled) {
            Ok(()) => {
                self.gnss_enabled = enabled;
                self.gnss_summary = read_gnss_summary(enabled);
                let msg = if enabled {
                    "已启用硬件 GPS 定位（QMI LOC）"
                } else {
                    "已关闭硬件 GPS（释放基带功耗）"
                };
                self.show_notice(msg.to_owned(), false, cx);
            }
            Err(err) => {
                self.show_notice(format!("GPS 切换失败: {err}"), true, cx);
            }
        }
    }

    fn set_nfc(&mut self, enabled: bool, cx: &mut Context<Self>) {
        haptic_click();
        match write_nfc_enabled(enabled) {
            Ok(()) => {
                self.nfc_enabled = enabled;
                self.nfc_summary = read_nfc_summary(enabled);
                let msg = if enabled {
                    "已开启 NFC 读卡（PN557）"
                } else {
                    "已关闭 NFC（PN557 硬断电）"
                };
                self.show_notice(msg.to_owned(), false, cx);
            }
            Err(err) => {
                self.show_notice(format!("NFC 切换失败: {err}"), true, cx);
            }
        }
    }

    fn query_titanm(&mut self, cx: &mut Context<Self>) {
        haptic_click();
        self.titanm_summary = "正在唤醒 Titan M（SPI Nugget V1）...".to_owned();
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let summary = cx.background_spawn(async { read_titanm_summary() }).await;
            let _ = this.update(cx, |v, cx| {
                v.titanm_summary = summary;
                v.show_notice("已刷新 Titan M 状态".to_owned(), false, cx);
            });
        })
        .detach();
    }

    fn sample_spectral(&mut self, cx: &mut Context<Self>) {
        haptic_click();
        self.spectral_summary = "正在触发 VD6281 6 通道光谱采样...".to_owned();
        cx.notify();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let summary = cx.background_spawn(async { read_spectral_summary() }).await;
            let _ = this.update(cx, |v, cx| {
                v.spectral_summary = summary;
                v.show_notice("光谱采样完成（500ms 后自动休眠）".to_owned(), false, cx);
            });
        })
        .detach();
    }

    fn refresh_metrics_async(&mut self, cx: &mut Context<Self>) {
        let mut tcpm_dir = self.tcpm_dir.clone();
        let limit_pct = self.limit_pct;
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let (tcpm_dir, metrics) = cx
                .background_spawn(async move {
                    let m = collect_metrics(&mut tcpm_dir, limit_pct);
                    (tcpm_dir, m)
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                v.tcpm_dir = tcpm_dir;
                v.metrics = metrics;
                cx.notify();
            });
        })
        .detach();
    }

    fn mode_row(
        &self,
        id: &'static str,
        mode_key: &'static str,
        title: &'static str,
        detail: &'static str,
        first: bool,
        last: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected = self.metrics.mode == mode_key;
        let radius = px(self.look.group_radius());
        let fg = self.look.palette.foreground;
        let secondary = self.look.palette.secondary;

        div()
            .id(id)
            .flex()
            .items_center()
            .gap(px(ROW_GAP))
            .px(px(ROW_PAD))
            .py(px(12.))
            .when(first, |d| d.rounded_t(radius))
            .when(last, |d| d.rounded_b(radius))
            .cursor_pointer()
            .active(move |s| s.bg(color(fg, PRESSED_FILL)))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                this.set_mode(mode_key, title, cx);
                this.refresh_metrics_async(cx);
                cx.notify();
            }))
            .child(radio_dot(&self.look, selected))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().child(title))
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(solid(secondary))
                            .child(detail),
                    ),
            )
            .into_any_element()
    }
}

impl Focusable for PowerView {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for PowerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let m = &self.metrics;

        let cap_text = if m.capacity >= 0 {
            format!("{}%", m.capacity)
        } else {
            "--%".to_owned()
        };
        let power_text = format!("{:+.2} W", m.power_w);

        let overview_island = island(&self.look)
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(ROW_GAP))
                    .px(px(ROW_PAD))
                    .py(px(14.))
                    .child(icon_tile(&self.look, Icon::Battery))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(26.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(cap_text),
                            )
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .text_color(solid(self.look.palette.secondary))
                                    .child(status_label(&m.status)),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(16.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(solid(self.look.palette.foreground))
                            .child(power_text),
                    ),
            )
            .child(separator(&self.look, ROW_PAD))
            .child(info_row(&self.look, "电池电压", format!("{:.3} V", m.voltage_v)))
            .child(separator(&self.look, ROW_PAD))
            .child(info_row(&self.look, "电池电流", format!("{:+.0} mA", m.current_ma)))
            .child(separator(&self.look, ROW_PAD))
            .child(info_row(&self.look, "电池温度", format!("{:.1} °C", m.temp_c)))
            .child(separator(&self.look, ROW_PAD))
            .child(info_row(&self.look, "USB-PD 输入", m.pd_text.clone()))
            .child(separator(&self.look, ROW_PAD))
            .child(info_row(&self.look, "无线充电", m.wireless_text.clone()));

        let mode_island = island(&self.look)
            .flex()
            .flex_col()
            .child(self.mode_row(
                "mode-auto",
                "auto",
                "正常充电",
                "按硬件默认策略自动为电池充电",
                true,
                false,
                cx,
            ))
            .child(separator(&self.look, ROW_PAD + 22.0 + ROW_GAP))
            .child(self.mode_row(
                "mode-bypass",
                "inhibit-charge",
                "旁路供电",
                "由外部电源直接供电，电池不充不放",
                false,
                false,
                cx,
            ))
            .child(separator(&self.look, ROW_PAD + 22.0 + ROW_GAP))
            .child(self.mode_row(
                "mode-discharge",
                "force-discharge",
                "强制放电",
                "切断外部充电输入，仅使用电池供电",
                false,
                true,
                cx,
            ));

        let cap_options: &[(i32, &'static str)] = &[
            (0, "关闭"),
            (60, "60%"),
            (75, "75%"),
            (80, "80%"),
            (90, "90%"),
        ];
        let seg = div()
            .flex()
            .p(px(3.))
            .gap(px(3.))
            .rounded(control_radius(&self.look))
            .bg(control_fill(&self.look))
            .children(cap_options.iter().map(|&(pct, label)| {
                let selected = self.limit_pct == pct;
                segmented_option(
                    &self.look,
                    format!("cap-{pct}"),
                    label,
                    selected,
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        haptic_click();
                        match write_saved_limit(pct) {
                            Ok(()) => {
                                this.limit_pct = pct;
                                // Apply immediate hardware state if capacity already crosses limit
                                if pct > 0 && this.metrics.capacity >= pct {
                                    let _ = fs::write(CHARGE_BEHAVIOUR_PATH, "inhibit-charge\n");
                                } else {
                                    let _ = fs::write(CHARGE_BEHAVIOUR_PATH, "auto\n");
                                }
                                this.refresh_metrics_async(cx);
                                let msg = if pct == 0 {
                                    "已关闭电量上限（充满 100% 自动旁路）".to_owned()
                                } else {
                                    format!("已持久化启用 {pct}% 充电上限")
                                };
                                this.show_notice(msg, false, cx);
                            }
                            Err(err) => {
                                this.show_notice(format!("保存充电上限失败: {err}"), true, cx);
                            }
                        }
                    }),
                )
            }));

        let cap_island = island(&self.look)
            .flex()
            .flex_col()
            .gap(px(10.))
            .px(px(ROW_PAD))
            .py(px(14.))
            .child(seg)
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(solid(self.look.palette.secondary))
                    .child("由后台守护持久化执行（重启、休眠及关机充电均生效）：达标自动切换硬件旁路，回落 5% 恢复充电；关闭上限时充满 100% 自动旁路。"),
            );

        let hdr_options: &[(bool, &'static str)] = &[(false, "关闭"), (true, "开启")];
        let hdr_seg = div()
            .flex()
            .p(px(3.))
            .gap(px(3.))
            .rounded(control_radius(&self.look))
            .bg(control_fill(&self.look))
            .children(hdr_options.iter().map(|&(enabled, label)| {
                let selected = self.hdr_enabled == Some(enabled);
                segmented_option(
                    &self.look,
                    if enabled { "hdr-on" } else { "hdr-off" },
                    label,
                    selected,
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.set_hdr(enabled, cx);
                    }),
                )
            }));

        let hdr_hint = match self.hdr_enabled {
            Some(true) => "当前开启 BT.2020 PQ（SDR 白点 180 cd/m²）；关闭后恢复 ICC 出厂校准曲线。",
            Some(false) => "当前为 SDR 模式（使用 ICC 出厂校准曲线）；开启后启用 BT.2020 PQ。",
            None => "未检测到可用的 HDR 显示输出（denialctl color hdr）。",
        };

        let hdr_island = island(&self.look)
            .flex()
            .flex_col()
            .gap(px(10.))
            .px(px(ROW_PAD))
            .py(px(14.))
            .child(hdr_seg)
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(solid(self.look.palette.secondary))
                    .child(hdr_hint),
            );

        let abl_options: &[(bool, &'static str)] = &[(false, "关闭"), (true, "开启")];
        let abl_seg = div()
            .flex()
            .p(px(3.))
            .gap(px(3.))
            .rounded(control_radius(&self.look))
            .bg(control_fill(&self.look))
            .children(abl_options.iter().map(|&(enabled, label)| {
                let selected = self.auto_brightness == enabled;
                segmented_option(
                    &self.look,
                    if enabled { "abl-on" } else { "abl-off" },
                    label,
                    selected,
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.set_auto_brightness(enabled, cx);
                    }),
                )
            }));

        let abl_island = island(&self.look)
            .flex()
            .flex_col()
            .gap(px(10.))
            .px(px(ROW_PAD))
            .py(px(14.))
            .child(abl_seg)
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(solid(self.look.palette.secondary))
                    .child("由事件驱动的 SLPI 环境光服务配合 SW43408 60Hz 平滑背光驱动；手动拉滑块会自动记录偏好偏移，熄屏/休眠自动释放传感器保深度睡眠。"),
            );

        let torch_options: &[(u8, &'static str)] = &[(0, "关闭"), (1, "低亮"), (2, "高亮")];
        let torch_seg = div()
            .flex()
            .p(px(3.))
            .gap(px(3.))
            .rounded(control_radius(&self.look))
            .bg(control_fill(&self.look))
            .children(torch_options.iter().map(|&(lvl, label)| {
                let selected = self.torch_level == lvl;
                segmented_option(
                    &self.look,
                    format!("torch-{lvl}"),
                    label,
                    selected,
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.set_torch(lvl, cx);
                    }),
                )
            }));

        let torch_island = island(&self.look)
            .flex()
            .flex_col()
            .gap(px(10.))
            .px(px(ROW_PAD))
            .py(px(14.))
            .child(torch_seg)
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(solid(self.look.palette.secondary))
                    .child("双色温 PMI8998 闪光灯常亮模式（相机补光也会自动调用同一硬件节点）。"),
            );

        let usb_options: &[(&'static str, &'static str)] = &[
            ("ncm", "网卡"),
            ("storage", "U 盘"),
            ("hid", "键鼠"),
            ("uvc", "摄像头"),
            ("off", "关闭"),
        ];
        let usb_seg = div()
            .flex()
            .p(px(3.))
            .gap(px(3.))
            .rounded(control_radius(&self.look))
            .bg(control_fill(&self.look))
            .children(usb_options.iter().map(|&(mode, label)| {
                let selected = self.usb_mode == mode;
                segmented_option(
                    &self.look,
                    format!("usb-{mode}"),
                    label,
                    selected,
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.set_usb_mode(mode, label, cx);
                    }),
                )
            }));

        let usb_hint = match self.usb_mode.as_str() {
            "storage" => "挂载 ~/USB-ISO/*.iso（只读启动盘）或 /var/lib/blueline/usb-iso.img，同时保留 NCM SSH（172.16.42.1）。",
            "hid" => "向主机暴露 USB 键鼠（/dev/hidg0, /dev/hidg1），同时保留 NCM SSH。",
            "uvc" => "向主机暴露 720p/1080p MJPEG 免驱 UVC 摄像头节点，同时保留 NCM SSH。",
            "off" => "已解绑 UDC，纯充电与最低空闲功耗。",
            _ => "USB NCM 网卡模式（手机 172.16.42.1/24，便于 USB SSH 调试与救急）。",
        };

        let usb_island = island(&self.look)
            .flex()
            .flex_col()
            .gap(px(10.))
            .px(px(ROW_PAD))
            .py(px(14.))
            .child(usb_seg)
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(solid(self.look.palette.secondary))
                    .child(usb_hint),
            );

        let gnss_options: &[(bool, &'static str)] = &[(false, "关闭"), (true, "开启")];
        let gnss_seg = div()
            .flex()
            .p(px(3.))
            .gap(px(3.))
            .rounded(control_radius(&self.look))
            .bg(control_fill(&self.look))
            .children(gnss_options.iter().map(|&(enabled, label)| {
                let selected = self.gnss_enabled == enabled;
                segmented_option(
                    &self.look,
                    if enabled { "gnss-on" } else { "gnss-off" },
                    label,
                    selected,
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.set_gnss(enabled, cx);
                    }),
                )
            }));

        let gnss_island = island(&self.look)
            .flex()
            .flex_col()
            .gap(px(10.))
            .px(px(ROW_PAD))
            .py(px(14.))
            .child(gnss_seg)
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(solid(self.look.palette.secondary))
                    .child(self.gnss_summary.clone()),
            );

        let nfc_options: &[(bool, &'static str)] = &[(false, "关闭"), (true, "开启")];
        let nfc_seg = div()
            .flex()
            .p(px(3.))
            .gap(px(3.))
            .rounded(control_radius(&self.look))
            .bg(control_fill(&self.look))
            .children(nfc_options.iter().map(|&(enabled, label)| {
                let selected = self.nfc_enabled == enabled;
                segmented_option(
                    &self.look,
                    if enabled { "nfc-on" } else { "nfc-off" },
                    label,
                    selected,
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.set_nfc(enabled, cx);
                    }),
                )
            }));

        let nfc_island = island(&self.look)
            .flex()
            .flex_col()
            .gap(px(10.))
            .px(px(ROW_PAD))
            .py(px(14.))
            .child(nfc_seg)
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(solid(self.look.palette.secondary))
                    .child(self.nfc_summary.clone()),
            );

        let titanm_btn = div()
            .flex()
            .p(px(3.))
            .rounded(control_radius(&self.look))
            .bg(control_fill(&self.look))
            .child(segmented_option(
                &self.look,
                "titanm-refresh",
                "查询 Titan M 状态",
                true,
                cx.listener(|this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.query_titanm(cx);
                }),
            ));

        let titanm_island = island(&self.look)
            .flex()
            .flex_col()
            .gap(px(10.))
            .px(px(ROW_PAD))
            .py(px(14.))
            .child(titanm_btn)
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(solid(self.look.palette.secondary))
                    .child(self.titanm_summary.clone()),
            );

        let spectral_btn = div()
            .flex()
            .p(px(3.))
            .rounded(control_radius(&self.look))
            .bg(control_fill(&self.look))
            .child(segmented_option(
                &self.look,
                "spectral-sample",
                "单次光谱采样（R/G/B/IR/UV）",
                true,
                cx.listener(|this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.sample_spectral(cx);
                }),
            ));

        let spectral_island = island(&self.look)
            .flex()
            .flex_col()
            .gap(px(10.))
            .px(px(ROW_PAD))
            .py(px(14.))
            .child(spectral_btn)
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(solid(self.look.palette.secondary))
                    .child(self.spectral_summary.clone()),
            );

        let _ = Path::new(CHARGER_DIR);

        let body: Vec<AnyElement> = vec![
            overview_island.into_any_element(),
            section_chip(&self.look, "充电模式").into_any_element(),
            mode_island.into_any_element(),
            section_chip(&self.look, "电量上限").into_any_element(),
            cap_island.into_any_element(),
            section_chip(&self.look, "自动亮度").into_any_element(),
            abl_island.into_any_element(),
            section_chip(&self.look, "显示 HDR").into_any_element(),
            hdr_island.into_any_element(),
            section_chip(&self.look, "手电筒").into_any_element(),
            torch_island.into_any_element(),
            section_chip(&self.look, "USB-C 模式").into_any_element(),
            usb_island.into_any_element(),
            section_chip(&self.look, "硬件 GPS").into_any_element(),
            gnss_island.into_any_element(),
            section_chip(&self.look, "NFC 读卡").into_any_element(),
            nfc_island.into_any_element(),
            section_chip(&self.look, "Titan M 安全芯片").into_any_element(),
            titanm_island.into_any_element(),
            section_chip(&self.look, "后置光谱传感器").into_any_element(),
            spectral_island.into_any_element(),
        ];

        root_shell(
            &self.look,
            self.font.clone(),
            &self.focus_handle,
            "power-scroll",
            &self.scroll_handle,
            top_bar(&self.look, "Pixel 3 控制中心", None),
            body,
            self.notice.as_ref(),
        )
    }
}
