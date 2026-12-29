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
const HDR_OUTPUT: &str = "DSI-1";
const HDR_WHITE_NITS: &str = "180";
const HDR_PRIMARIES: &str = "bt2020";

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
            metrics: PowerMetrics::default(),
            notice: None,
            notice_gen: 0,
        };

        // Initial asynchronous load of sysfs power metrics, persisted limit, and HDR status
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let (tcpm_dir, saved_limit, metrics, hdr_enabled) = cx
                .background_spawn(async {
                    let mut tcpm = find_tcpm_dir();
                    let lim = read_saved_limit();
                    let m = collect_metrics(&mut tcpm, lim);
                    let hdr = read_hdr_enabled();
                    (tcpm, lim, m, hdr)
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                v.tcpm_dir = tcpm_dir;
                v.limit_pct = saved_limit;
                v.metrics = metrics;
                v.hdr_enabled = hdr_enabled;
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
                let Ok((mut tcpm_dir, limit_pct)) =
                    this.update(cx, |v, _| (v.tcpm_dir.clone(), v.limit_pct))
                else {
                    return;
                };
                let (tcpm_dir, metrics) = cx
                    .background_spawn(async move {
                        let m = collect_metrics(&mut tcpm_dir, limit_pct);
                        (tcpm_dir, m)
                    })
                    .await;
                if this
                    .update(cx, |v, cx| {
                        v.tcpm_dir = tcpm_dir;
                        v.metrics = metrics;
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

        let _ = Path::new(CHARGER_DIR);

        let body: Vec<AnyElement> = vec![
            overview_island.into_any_element(),
            section_chip(&self.look, "充电模式").into_any_element(),
            mode_island.into_any_element(),
            section_chip(&self.look, "电量上限").into_any_element(),
            cap_island.into_any_element(),
            section_chip(&self.look, "显示 HDR").into_any_element(),
            hdr_island.into_any_element(),
        ];

        root_shell(
            &self.look,
            self.font.clone(),
            &self.focus_handle,
            "power-scroll",
            &self.scroll_handle,
            top_bar(&self.look, "电源与旁路", None),
            body,
            self.notice.as_ref(),
        )
    }
}
