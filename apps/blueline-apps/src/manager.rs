use std::path::Path;
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use denial_look::{Look, PRESSED_FILL, SettingsWatch};
use denial_look_gpui::{Icon, color, control_fill, control_radius, island, solid};
use gpui::{
    AnyElement, AsyncApp, ClickEvent, ClipboardItem, Context, Entity, FocusHandle, Focusable, Font,
    FontWeight, ScrollHandle, WeakEntity, Window, div, prelude::*, px,
};

use crate::client::{DaemonState, Request, call_daemon};
use crate::ota::OtaView;
use crate::ui::{
    ButtonFill, Notice, ROW_GAP, ROW_PAD, action_button, icon_tile, info_row, progress_bar,
    radio_dot, root_shell, section_chip, segmented_option, separator, top_bar,
};

const HDR_OUTPUT: &str = "DSI-1";
const HDR_WHITE_NITS: &str = "180";
const HDR_PRIMARIES: &str = "bt2020";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Power,
    Nfc,
    Peripherals,
    Chips,
    Ota,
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

fn format_age(seen_at: u64) -> String {
    if seen_at == 0 {
        return "刚刚".to_owned();
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(seen_at);
    let diff = now.saturating_sub(seen_at);
    if diff < 5 {
        "刚刚".to_owned()
    } else if diff < 60 {
        format!("{diff} 秒前")
    } else if diff < 3600 {
        format!("{} 分钟前", diff / 60)
    } else {
        format!("{} 小时前", diff / 3600)
    }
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

pub struct PixelManagerView {
    look: Look,
    font: Font,
    focus_handle: FocusHandle,
    scroll_handle: ScrollHandle,
    tab: Tab,
    state: DaemonState,
    daemon_error: Option<String>,
    hdr_enabled: Option<bool>,
    spectral_live: bool,
    titanm_queried: bool,
    ota_view: Entity<OtaView>,
    notice: Option<Notice>,
    notice_gen: u64,
}

impl PixelManagerView {
    pub fn new(initial_tab: Tab, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let look = Look::load();
        let font = gpui::font(look.font_family(&cx.text_system().all_font_names()));
        let ota_view = cx.new(|cx| OtaView::new_embedded(window, cx));
        if initial_tab == Tab::Ota {
            ota_view.update(cx, |v, cx| v.ensure_checked(cx));
        }

        let view = Self {
            look,
            font,
            focus_handle: cx.focus_handle(),
            scroll_handle: ScrollHandle::new(),
            tab: initial_tab,
            state: DaemonState::default(),
            daemon_error: None,
            hdr_enabled: None,
            spectral_live: false,
            titanm_queried: false,
            ota_view,
            notice: None,
            notice_gen: 0,
        };

        // Initial async load from bluelined + HDR state
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let (resp, hdr) = cx
                .background_spawn(async { (call_daemon(&Request::State), read_hdr_enabled()) })
                .await;
            let _ = this.update(cx, |v, cx| {
                v.hdr_enabled = hdr;
                match resp {
                    Ok(r) if r.ok => {
                        if let Some(st) = r.state {
                            v.state = st;
                        }
                        v.daemon_error = None;
                    }
                    Ok(r) => {
                        v.daemon_error = r.message;
                    }
                    Err(e) => {
                        v.daemon_error = Some(e);
                    }
                }
                cx.notify();
            });
        })
        .detach();

        // Watch Denial theme changes
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let Ok(mut watch) = SettingsWatch::new() else {
                return;
            };
            while watch.changed().await.is_ok() {
                let (look, hdr) = cx
                    .background_spawn(async { (Look::load(), read_hdr_enabled()) })
                    .await;
                if this
                    .update(cx, |v, cx| {
                        v.font = gpui::font(look.font_family(&cx.text_system().all_font_names()));
                        v.look = look;
                        v.hdr_enabled = hdr;
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
            }
        })
        .detach();

        // Periodic lightweight state refresh over /run/bluelined.sock (700ms)
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(700))
                    .await;
                let Ok((tab, spectral_live)) =
                    this.update(cx, |v, _| (v.tab, v.spectral_live))
                else {
                    return;
                };
                if tab == Tab::Ota {
                    continue;
                }
                let req = if tab == Tab::Chips && spectral_live {
                    Request::SampleSpectral
                } else {
                    Request::State
                };
                let resp = cx.background_spawn(async move { call_daemon(&req) }).await;
                if this
                    .update(cx, |v, cx| {
                        match resp {
                            Ok(r) if r.ok => {
                                if let Some(st) = r.state {
                                    v.state = st;
                                }
                                v.daemon_error = None;
                            }
                            Ok(r) => v.daemon_error = r.message,
                            Err(e) => v.daemon_error = Some(e),
                        }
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

    fn haptic_tick(&self, cx: &mut Context<Self>) {
        cx.background_spawn(async {
            let _ = call_daemon(&Request::Haptic {
                pattern: "click".to_owned(),
            });
        })
        .detach();
    }

    fn send_cmd(
        &mut self,
        req: Request,
        fallback_ok: Option<&'static str>,
        play_click: bool,
        cx: &mut Context<Self>,
    ) {
        if play_click {
            self.haptic_tick(cx);
        }
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx.background_spawn(async move { call_daemon(&req) }).await;
            let _ = this.update(cx, |v, cx| match res {
                Ok(r) if r.ok => {
                    if let Some(st) = r.state {
                        v.state = st;
                    }
                    v.daemon_error = None;
                    if let Some(msg) = r.message.or_else(|| fallback_ok.map(ToOwned::to_owned)) {
                        v.show_notice(msg, false, cx);
                    } else {
                        cx.notify();
                    }
                }
                Ok(r) => {
                    let msg = r.message.unwrap_or_else(|| "操作失败".to_owned());
                    v.show_notice(msg, true, cx);
                }
                Err(e) => {
                    v.daemon_error = Some(e.clone());
                    v.show_notice(e, true, cx);
                }
            });
        })
        .detach();
    }

    fn switch_tab(&mut self, next: Tab, cx: &mut Context<Self>) {
        if self.tab == next {
            return;
        }
        self.haptic_tick(cx);
        self.tab = next;
        // Stop continuous spectral polling when leaving Chips so VD6281 autosuspends
        if next != Tab::Chips {
            self.spectral_live = false;
        }
        if next == Tab::Chips && !self.titanm_queried && self.state.titanm.is_none() {
            self.titanm_queried = true;
            self.send_cmd(Request::QueryTitanM, None, false, cx);
        }
        if next == Tab::Ota {
            self.ota_view.update(cx, |v, cx| v.ensure_checked(cx));
        }
        cx.notify();
    }

    fn copy_text(&mut self, text: String, label: &str, cx: &mut Context<Self>) {
        self.haptic_tick(cx);
        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
        self.show_notice(format!("已复制 {label}: {text}"), false, cx);
    }

    fn set_hdr(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.haptic_tick(cx);
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let res = cx
                .background_spawn(async move { write_hdr_enabled(enabled) })
                .await;
            let _ = this.update(cx, |v, cx| match res {
                Ok(()) => {
                    v.hdr_enabled = Some(enabled);
                    let msg = if enabled { "已开启 HDR" } else { "已关闭 HDR" };
                    v.show_notice(msg.to_owned(), false, cx);
                }
                Err(err) => v.show_notice(format!("HDR 切换失败: {err}"), true, cx),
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
        let selected = self.state.power.charge_mode == mode_key;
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
                this.send_cmd(
                    Request::SetChargeMode {
                        mode: mode_key.to_owned(),
                    },
                    Some(title),
                    true,
                    cx,
                );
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

    fn render_power_tab(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let m = &self.state.power;
        let cap_text = if m.capacity >= 0 {
            format!("{}%", m.capacity)
        } else {
            "--%".to_owned()
        };
        let power_text = format!("{:+.2} W", m.power_w);

        let overview = island(&self.look)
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

        let cap_options: &[(u8, &'static str)] = &[
            (0, "关闭"),
            (60, "60%"),
            (75, "75%"),
            (80, "80%"),
            (90, "90%"),
        ];
        let cap_seg = div()
            .flex()
            .p(px(3.))
            .gap(px(3.))
            .rounded(control_radius(&self.look))
            .bg(control_fill(&self.look))
            .children(cap_options.iter().map(|&(pct, label)| {
                let selected = self.state.power.charge_limit == pct;
                segmented_option(
                    &self.look,
                    format!("cap-{pct}"),
                    label,
                    selected,
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.send_cmd(Request::SetChargeLimit { limit: pct }, None, true, cx);
                    }),
                )
            }));

        let cap_island = island(&self.look)
            .flex()
            .flex_col()
            .gap(px(10.))
            .px(px(ROW_PAD))
            .py(px(14.))
            .child(cap_seg)
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(solid(self.look.palette.secondary))
                    .child("由 bluelined 守护持久化执行：达标自动切换硬件旁路，回落 5% 恢复充电；关闭上限时充满 100% 自动旁路。"),
            );

        let abl_options: &[(bool, &'static str)] = &[(false, "关闭"), (true, "开启")];
        let abl_seg = div()
            .flex()
            .p(px(3.))
            .gap(px(3.))
            .rounded(control_radius(&self.look))
            .bg(control_fill(&self.look))
            .children(abl_options.iter().map(|&(enabled, label)| {
                let selected = self.state.auto_brightness == enabled;
                segmented_option(
                    &self.look,
                    if enabled { "abl-on" } else { "abl-off" },
                    label,
                    selected,
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.send_cmd(Request::SetAutoBrightness { enabled }, None, true, cx);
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
                    .child("Rust 事件驱动环境光曲线 + SW43408 60Hz 平滑背光；手动拉滑块自动记录偏移，休眠自动释放 SLPI 传感器。"),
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
            Some(true) => "当前开启 BT.2020 PQ（SDR 白点 180 cd/m²）；关闭后恢复 ICC 出厂校准。",
            Some(false) => "当前为 SDR 模式（ICC 出厂校准曲线）；开启后启用 BT.2020 PQ。",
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

        vec![
            overview.into_any_element(),
            section_chip(&self.look, "充电模式").into_any_element(),
            mode_island.into_any_element(),
            section_chip(&self.look, "电量上限").into_any_element(),
            cap_island.into_any_element(),
            section_chip(&self.look, "自动亮度").into_any_element(),
            abl_island.into_any_element(),
            section_chip(&self.look, "显示 HDR").into_any_element(),
            hdr_island.into_any_element(),
        ]
    }

    fn render_nfc_tab(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let nfc = &self.state.nfc;
        let toggle_options: &[(bool, &'static str)] = &[(false, "关闭（0 功耗）"), (true, "开启读卡")];
        let toggle_seg = div()
            .flex()
            .p(px(3.))
            .gap(px(3.))
            .rounded(control_radius(&self.look))
            .bg(control_fill(&self.look))
            .children(toggle_options.iter().map(|&(enabled, label)| {
                let selected = !nfc.emulating && nfc.enabled == enabled;
                segmented_option(
                    &self.look,
                    if enabled { "nfc-on" } else { "nfc-off" },
                    label,
                    selected,
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.send_cmd(Request::SetNfc { enabled }, None, true, cx);
                    }),
                )
            }));

        let status_text = if nfc.reading_mfc {
            "正在扫描 MIFARE Classic（M1）扇区，请保持卡片紧贴手机背面中上部...".to_owned()
        } else if nfc.emulating {
            format!(
                "正在模拟门禁卡 · {}（贴近读卡器即可刷卡，不用时请点下方停止以恢复 0 功耗）",
                nfc.emulated_uid.as_deref().unwrap_or("--")
            )
        } else if !nfc.enabled {
            "NXP PN557 已硬断电（不消耗待机电流，不影响 91%+ s2idle 深睡）".to_owned()
        } else if let Some(err) = &nfc.error {
            format!("读卡器错误：{err}")
        } else {
            let dev = nfc.device.as_deref().unwrap_or("nfc0");
            match nfc.state.as_str() {
                "tag" => format!(
                    "读卡器 {dev} 运行中 · 累计已读取 {} 张卡片（可继续刷下一张）",
                    nfc.card_count
                ),
                "polling" => {
                    format!("读卡器 {dev} 已就绪 · 请将 NFC 卡片或标签贴近 Pixel 3 背面中上部")
                }
                _ => "正在唤醒 NXP PN557 读卡器...".to_owned(),
            }
        };

        let ctrl_island = island(&self.look)
            .flex()
            .flex_col()
            .gap(px(10.))
            .px(px(ROW_PAD))
            .py(px(14.))
            .child(toggle_seg)
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(solid(self.look.palette.secondary))
                    .child(status_text),
            );

        let mut body = vec![
            section_chip(&self.look, "NXP PN557 NFC 读卡与模拟").into_any_element(),
            ctrl_island.into_any_element(),
        ];

        // Active card emulation banner
        if nfc.emulating {
            let emu_uid = nfc.emulated_uid.clone().unwrap_or_else(|| "--".to_owned());
            let emu_label = nfc
                .emulated_label
                .clone()
                .unwrap_or_else(|| "ISO14443-A UID 门禁卡".to_owned());
            let emu_banner = island(&self.look)
                .flex()
                .flex_col()
                .gap(px(10.))
                .px(px(ROW_PAD))
                .py(px(14.))
                .child(
                    div()
                        .text_size(px(13.))
                        .text_color(solid(self.look.accent))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(format!("模拟运行中 · {emu_label}")),
                )
                .child(
                    div()
                        .text_size(px(20.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(emu_uid),
                )
                .child(
                    div()
                        .text_size(px(13.))
                        .text_color(solid(self.look.palette.secondary))
                        .child("请将手机背面中上部贴近门禁读卡器。"),
                )
                .child(div().flex().child(action_button(
                    &self.look,
                    "nfc-stop-emu",
                    "停止模拟（关闭 NFC）",
                    ButtonFill::Destructive,
                    true,
                    cx.listener(|this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.send_cmd(Request::StopNfcEmulate, None, true, cx);
                    }),
                )));
            body.push(section_chip(&self.look, "当前正在模拟").into_any_element());
            body.push(emu_banner.into_any_element());
        }

        // Saved card wallet
        if !nfc.wallet.is_empty() {
            let secondary = self.look.palette.secondary;
            let mut wallet_island = island(&self.look).flex().flex_col();
            for (idx, card) in nfc.wallet.iter().enumerate() {
                if idx > 0 {
                    wallet_island = wallet_island.child(separator(&self.look, ROW_PAD));
                }
                let is_active =
                    nfc.emulating && nfc.emulated_uid.as_deref() == Some(card.uid.as_str());
                let uid_em = card.uid.clone();
                let sak_em = card.sak.clone();
                let atqa_em = card.atqa.clone();
                let name_em = card.name.clone();
                let id_del = card.id.clone();

                let emu_btn = if is_active {
                    action_button(
                        &self.look,
                        format!("wallet-stop-{idx}"),
                        "停止",
                        ButtonFill::Destructive,
                        true,
                        cx.listener(|this, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            this.send_cmd(Request::StopNfcEmulate, None, true, cx);
                        }),
                    )
                } else {
                    action_button(
                        &self.look,
                        format!("wallet-emu-{idx}"),
                        "模拟",
                        ButtonFill::Accent,
                        true,
                        cx.listener(move |this, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            this.send_cmd(
                                Request::StartNfcEmulate {
                                    uid: uid_em.clone(),
                                    sak: sak_em.clone(),
                                    atqa: atqa_em.clone(),
                                    label: Some(name_em.clone()),
                                },
                                None,
                                true,
                                cx,
                            );
                        }),
                    )
                };

                let del_btn = action_button(
                    &self.look,
                    format!("wallet-del-{idx}"),
                    "删除",
                    ButtonFill::Control,
                    true,
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.send_cmd(
                            Request::DeleteNfcCard {
                                id: id_del.clone(),
                            },
                            None,
                            true,
                            cx,
                        );
                    }),
                );

                wallet_island = wallet_island.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .px(px(ROW_PAD))
                        .py(px(12.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(card.name.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(solid(secondary))
                                        .child(card.uid.clone()),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(solid(secondary))
                                .child(format!("{} · {}", card.card_type, card.protocol)),
                        )
                        .child(div().flex().gap(px(8.)).child(emu_btn).child(del_btn)),
                );
            }
            body.push(section_chip(&self.look, "我的卡包").into_any_element());
            body.push(wallet_island.into_any_element());
        }

        if let Some(tag) = &nfc.last_tag {
            let uid_copy = tag.uid.clone();
            let mut card = island(&self.look)
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .px(px(ROW_PAD))
                        .py(px(14.))
                        .child(
                            div()
                                .text_size(px(13.))
                                .text_color(solid(self.look.palette.secondary))
                                .child(format!("最近识别 · {}", format_age(tag.seen_at))),
                        )
                        .child(
                            div()
                                .text_size(px(20.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(tag.uid.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(14.))
                                .text_color(solid(self.look.accent))
                                .child(tag.card_type.clone()),
                        ),
                )
                .child(separator(&self.look, ROW_PAD))
                .child(info_row(&self.look, "通信协议", tag.protocol.clone()));

            if let Some(atqa) = &tag.atqa {
                card = card
                    .child(separator(&self.look, ROW_PAD))
                    .child(info_row(&self.look, "ATQA (SENS_RES)", format!("0x{atqa}")));
            }
            if let Some(sak) = &tag.sak {
                card = card
                    .child(separator(&self.look, ROW_PAD))
                    .child(info_row(&self.look, "SAK (SEL_RES)", format!("0x{sak}")));
            }

            if !tag.emulate_note.is_empty() {
                card = card
                    .child(separator(&self.look, ROW_PAD))
                    .child(
                        div()
                            .px(px(ROW_PAD))
                            .py(px(10.))
                            .text_size(px(12.))
                            .text_color(solid(self.look.palette.secondary))
                            .child(tag.emulate_note.clone()),
                    );
            }

            let mut btns: Vec<AnyElement> = vec![action_button(
                &self.look,
                "nfc-copy-uid",
                "复制 UID",
                if tag.emulatable {
                    ButtonFill::Control
                } else {
                    ButtonFill::Accent
                },
                true,
                cx.listener(move |this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.copy_text(uid_copy.clone(), "UID", cx);
                }),
            )];

            // Only show Save & Emulate buttons when this card is actually emulatable
            if tag.emulatable {
                let save_uid = tag.uid.clone();
                let save_proto = tag.protocol.clone();
                let save_type = tag.card_type.clone();
                let save_atqa = tag.atqa.clone();
                let save_sak = tag.sak.clone();
                btns.push(action_button(
                    &self.look,
                    "nfc-save-card",
                    "存卡包",
                    ButtonFill::Control,
                    true,
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.send_cmd(
                            Request::SaveNfcCard {
                                name: None,
                                uid: save_uid.clone(),
                                protocol: save_proto.clone(),
                                card_type: save_type.clone(),
                                atqa: save_atqa.clone(),
                                sak: save_sak.clone(),
                            },
                            None,
                            true,
                            cx,
                        );
                    }),
                ));

                let emu_uid = tag.uid.clone();
                let emu_sak = tag.sak.clone();
                let emu_atqa = tag.atqa.clone();
                let emu_type = tag.card_type.clone();
                btns.push(action_button(
                    &self.look,
                    "nfc-emu-now",
                    "模拟此卡",
                    ButtonFill::Accent,
                    true,
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.send_cmd(
                            Request::StartNfcEmulate {
                                uid: emu_uid.clone(),
                                sak: emu_sak.clone(),
                                atqa: emu_atqa.clone(),
                                label: Some(emu_type.clone()),
                            },
                            None,
                            true,
                            cx,
                        );
                    }),
                ));
            }

            card = card.child(
                div()
                    .px(px(ROW_PAD))
                    .py(px(12.))
                    .flex()
                    .gap(px(8.))
                    .children(btns),
            );

            body.push(section_chip(&self.look, "当前卡片详情").into_any_element());
            body.push(card.into_any_element());
        } else if !nfc.emulating {
            let empty_card = island(&self.look)
                .px(px(ROW_PAD))
                .py(px(16.))
                .text_size(px(13.))
                .text_color(solid(self.look.palette.secondary))
                .child("尚未读取到卡片。支持读取门禁卡、交通卡/银行卡、ISO14443-B 与 ISO15693；读到可模拟的 ISO14443-A UID 门禁卡后可一键保存到卡包并模拟。");
            body.push(section_chip(&self.look, "当前卡片详情").into_any_element());
            body.push(empty_card.into_any_element());
        }

        // MIFARE Classic (M1) standard-key sector reader
        {
            let secondary = self.look.palette.secondary;
            let accent = self.look.accent;
            let mut mfc_btns: Vec<AnyElement> = vec![action_button(
                &self.look,
                "nfc-read-mfc",
                if nfc.reading_mfc {
                    "正在扫描扇区…"
                } else {
                    "读取 M1 扇区"
                },
                ButtonFill::Accent,
                !nfc.reading_mfc,
                cx.listener(|this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.send_cmd(Request::ReadMifareSectors, None, true, cx);
                }),
            )];

            if let Some(dump) = &nfc.mfc_dump {
                if !dump.sectors.is_empty() {
                    let mut export = format!(
                        "UID: {}\nType: {}\nUnlocked: {}/{}\n",
                        dump.uid, dump.card_type, dump.unlocked_sectors, dump.total_sectors
                    );
                    for s in &dump.sectors {
                        if s.unlocked {
                            export.push_str(&format!(
                                "\n[Sector {:02} · {} {}]\n",
                                s.sector,
                                s.key_type.as_deref().unwrap_or("Key"),
                                s.key_hex.as_deref().unwrap_or("")
                            ));
                            for blk in &s.blocks {
                                export.push_str(blk);
                                export.push('\n');
                            }
                        } else {
                            export.push_str(&format!("\n[Sector {:02} · Protected]\n", s.sector));
                        }
                    }
                    mfc_btns.push(action_button(
                        &self.look,
                        "nfc-copy-mfc",
                        "复制数据",
                        ButtonFill::Control,
                        true,
                        cx.listener(move |this, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            this.haptic_tick(cx);
                            cx.write_to_clipboard(ClipboardItem::new_string(export.clone()));
                            this.show_notice("已复制 M1 扇区数据".to_owned(), false, cx);
                        }),
                    ));
                }
                mfc_btns.push(action_button(
                    &self.look,
                    "nfc-clear-mfc",
                    "清除",
                    ButtonFill::Control,
                    true,
                    cx.listener(|this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.send_cmd(Request::ClearMifareDump, None, true, cx);
                    }),
                ));
            }

            let mut mfc_island = island(&self.look)
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .px(px(ROW_PAD))
                        .py(px(12.))
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(solid(secondary))
                                .child(if nfc.reading_mfc {
                                    "请将 MIFARE Classic（M1）卡片紧贴 Pixel 3 背面中上部不要移动，读取完成后自动恢复原 NFC 状态。"
                                } else {
                                    "通过 PN557 TagCmd 接口使用公开标准密钥（FF..FF / MAD / NDEF / 00..00）读取 M1 扇区；自有卡片自定义密钥可按行写入 /var/lib/blueline/mfc-keys.txt。"
                                }),
                        )
                        .child(div().flex().gap(px(8.)).children(mfc_btns)),
                );

            if let Some(dump) = &nfc.mfc_dump {
                if !dump.uid.is_empty() || dump.error.is_some() {
                    mfc_island = mfc_island.child(separator(&self.look, ROW_PAD));
                    let mut summary_box = div()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .px(px(ROW_PAD))
                        .py(px(10.));
                    if !dump.uid.is_empty() {
                        summary_box = summary_box.child(
                            div()
                                .text_size(px(13.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(format!(
                                    "{} · {} · 已解锁 {}/{} 扇区",
                                    dump.uid,
                                    dump.card_type,
                                    dump.unlocked_sectors,
                                    dump.total_sectors
                                )),
                        );
                    }
                    if let Some(err) = &dump.error {
                        summary_box = summary_box.child(
                            div()
                                .text_size(px(12.))
                                .text_color(solid(secondary))
                                .child(err.clone()),
                        );
                    }
                    mfc_island = mfc_island.child(summary_box);
                }

                for sec in &dump.sectors {
                    mfc_island = mfc_island.child(separator(&self.look, ROW_PAD));
                    if sec.unlocked {
                        let mut sec_col = div()
                            .flex()
                            .flex_col()
                            .gap(px(3.))
                            .px(px(ROW_PAD))
                            .py(px(8.))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(solid(accent))
                                    .child(format!(
                                        "扇区 {:02} · {} {}",
                                        sec.sector,
                                        sec.key_type.as_deref().unwrap_or("Key"),
                                        sec.key_hex.as_deref().unwrap_or("")
                                    )),
                            );
                        for blk in &sec.blocks {
                            sec_col = sec_col.child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(solid(secondary))
                                    .child(blk.clone()),
                            );
                        }
                        mfc_island = mfc_island.child(sec_col);
                    } else {
                        mfc_island = mfc_island.child(
                            div()
                                .px(px(ROW_PAD))
                                .py(px(8.))
                                .text_size(px(12.))
                                .text_color(solid(secondary))
                                .child(format!("扇区 {:02} · 已加密保护", sec.sector)),
                        );
                    }
                }
            }

            body.push(
                section_chip(&self.look, "MIFARE Classic 扇区读取（标准密钥）").into_any_element(),
            );
            body.push(mfc_island.into_any_element());
        }

        if !nfc.history.is_empty() {
            let fg = self.look.palette.foreground;
            let secondary = self.look.palette.secondary;
            let mut hist_island = island(&self.look).flex().flex_col();
            for (idx, item) in nfc.history.iter().enumerate() {
                if idx > 0 {
                    hist_island = hist_island.child(separator(&self.look, ROW_PAD));
                }
                let uid_for_click = item.uid.clone();
                let tag_badge = if item.emulatable {
                    "可模拟"
                } else {
                    "仅读"
                };
                hist_island = hist_island.child(
                    div()
                        .id(format!("nfc-hist-{idx}"))
                        .flex()
                        .items_center()
                        .gap(px(ROW_GAP))
                        .px(px(ROW_PAD))
                        .py(px(11.))
                        .cursor_pointer()
                        .active(move |s| s.bg(color(fg, PRESSED_FILL)))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            this.copy_text(uid_for_click.clone(), "UID", cx);
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(item.uid.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(solid(secondary))
                                        .child(format!(
                                            "{} · {} · {tag_badge}",
                                            item.card_type, item.protocol
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(12.))
                                .text_color(solid(secondary))
                                .child(format_age(item.seen_at)),
                        ),
                );
            }
            hist_island = hist_island
                .child(separator(&self.look, ROW_PAD))
                .child(
                    div()
                        .px(px(ROW_PAD))
                        .py(px(10.))
                        .flex()
                        .child(action_button(
                            &self.look,
                            "nfc-clear-hist",
                            "清空刷卡记录",
                            ButtonFill::Control,
                            true,
                            cx.listener(|this, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                this.send_cmd(Request::ClearNfcHistory, None, true, cx);
                            }),
                        )),
                );
            body.push(
                section_chip(&self.look, "刷卡历史（轻点行复制 UID）").into_any_element(),
            );
            body.push(hist_island.into_any_element());
        }

        body
    }

    fn render_peripherals_tab(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let torch_options: &[(u8, &'static str)] = &[(0, "关闭"), (1, "低亮"), (2, "高亮")];
        let torch_seg = div()
            .flex()
            .p(px(3.))
            .gap(px(3.))
            .rounded(control_radius(&self.look))
            .bg(control_fill(&self.look))
            .children(torch_options.iter().map(|&(lvl, label)| {
                let selected = self.state.torch_level == lvl;
                segmented_option(
                    &self.look,
                    format!("torch-{lvl}"),
                    label,
                    selected,
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        let msg = match lvl {
                            0 => "手电筒已关闭",
                            1 => "手电筒：低亮模式",
                            _ => "手电筒：高亮模式",
                        };
                        this.send_cmd(Request::SetTorch { level: lvl }, Some(msg), true, cx);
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
                    .child("PMI8998 双色温闪光灯常亮模式（与相机闪光灯共用硬件节点）。"),
            );

        let haptic_buttons: &[(&'static str, &'static str)] = &[
            ("tick", "轻触"),
            ("click", "清脆点击"),
            ("double", "双振"),
            ("heavy", "重击"),
        ];
        let haptic_island = island(&self.look)
            .flex()
            .flex_col()
            .gap(px(10.))
            .px(px(ROW_PAD))
            .py(px(14.))
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .children(haptic_buttons.iter().map(|&(pat, label)| {
                        action_button(
                            &self.look,
                            format!("haptic-{pat}"),
                            label,
                            ButtonFill::Control,
                            true,
                            cx.listener(move |this, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                this.send_cmd(
                                    Request::Haptic {
                                        pattern: pat.to_owned(),
                                    },
                                    None,
                                    false,
                                    cx,
                                );
                            }),
                        )
                    })),
            )
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(solid(self.look.palette.secondary))
                    .child("CS40L20 X 轴线性马达瞬态波形测试。"),
            );

        let usb = &self.state.usb;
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
                let selected = usb.mode == mode;
                segmented_option(
                    &self.look,
                    format!("usb-{mode}"),
                    label,
                    selected,
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        let iso = this.state.usb.selected_iso.clone();
                        this.send_cmd(
                            Request::SetUsbMode {
                                mode: mode.to_owned(),
                                iso,
                            },
                            None,
                            true,
                            cx,
                        );
                    }),
                )
            }));

        let usb_hint = match usb.mode.as_str() {
            "storage" => "从 ~/USB-ISO/*.iso 挂载免驱启动盘/U 盘，同时保留 NCM SSH（172.16.42.1）。",
            "hid" => "向主机暴露 USB 键鼠（/dev/hidg0, /dev/hidg1），同时保留 NCM SSH。",
            "uvc" => "向主机暴露 720p/1080p MJPEG 免驱 UVC 摄像头节点，同时保留 NCM SSH。",
            "off" => "已解绑 UDC，纯充电与最低空闲功耗。",
            _ => "USB NCM 网卡模式（172.16.42.1/24），方便免驱 USB SSH 调试。",
        };

        let mut usb_island = island(&self.look)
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

        if !usb.available_isos.is_empty() {
            let fg = self.look.palette.foreground;
            usb_island = usb_island.child(separator(&self.look, 0.0));
            for (idx, iso_path) in usb.available_isos.iter().enumerate() {
                let selected = usb.selected_iso.as_deref() == Some(iso_path.as_str());
                let display_name = Path::new(iso_path)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or(iso_path)
                    .to_owned();
                let path_clone = iso_path.clone();
                usb_island = usb_island.child(
                    div()
                        .id(format!("usb-iso-{idx}"))
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .py(px(6.))
                        .px(px(4.))
                        .rounded(control_radius(&self.look))
                        .cursor_pointer()
                        .active(move |s| s.bg(color(fg, PRESSED_FILL)))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            this.send_cmd(
                                Request::SetUsbMode {
                                    mode: "storage".to_owned(),
                                    iso: Some(path_clone.clone()),
                                },
                                None,
                                true,
                                cx,
                            );
                        }))
                        .child(radio_dot(&self.look, selected))
                        .child(div().flex_1().min_w_0().truncate().text_size(px(13.)).child(display_name)),
                );
            }
        }

        let gnss = &self.state.gnss;
        let gnss_options: &[(bool, &'static str)] = &[(false, "关闭（0 功耗）"), (true, "开启 GPS")];
        let gnss_seg = div()
            .flex()
            .p(px(3.))
            .gap(px(3.))
            .rounded(control_radius(&self.look))
            .bg(control_fill(&self.look))
            .children(gnss_options.iter().map(|&(enabled, label)| {
                let selected = gnss.enabled == enabled;
                segmented_option(
                    &self.look,
                    if enabled { "gnss-on" } else { "gnss-off" },
                    label,
                    selected,
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.send_cmd(Request::SetGnss { enabled }, None, true, cx);
                    }),
                )
            }));

        let gnss_state_str = if !gnss.enabled {
            "已关闭（不占用基带休眠功耗）".to_owned()
        } else {
            match gnss.state.as_str() {
                "fix" => format!("已定位 · {} 颗星", gnss.sats),
                "searching" | "retrying" => format!("搜星中 · 当前可见 {} 颗星", gnss.sats),
                "error" => gnss
                    .error
                    .clone()
                    .unwrap_or_else(|| "QMI LOC 启动失败".to_owned()),
                _ => "正在启动 QMI LOC...".to_owned(),
            }
        };

        let mut gnss_island = island(&self.look)
            .flex()
            .flex_col()
            .child(div().px(px(ROW_PAD)).py(px(12.)).child(gnss_seg))
            .child(separator(&self.look, ROW_PAD))
            .child(info_row(&self.look, "定位状态", gnss_state_str));

        if gnss.enabled {
            let coord_text = match (gnss.lat, gnss.lon) {
                (Some(lat), Some(lon)) => format!("{lat:.5}, {lon:.5}"),
                _ => "--".to_owned(),
            };
            let alt_text = gnss
                .alt
                .map(|a| format!("{a:.1} m"))
                .unwrap_or_else(|| "--".to_owned());
            gnss_island = gnss_island
                .child(separator(&self.look, ROW_PAD))
                .child(info_row(&self.look, "经纬度", coord_text.clone()))
                .child(separator(&self.look, ROW_PAD))
                .child(info_row(&self.look, "海拔", alt_text))
                .child(separator(&self.look, ROW_PAD))
                .child(info_row(&self.look, "NMEA 服务", "127.0.0.1:2948"));

            if let (Some(lat), Some(lon)) = (gnss.lat, gnss.lon) {
                let copy_str = format!("{lat:.6}, {lon:.6}");
                gnss_island = gnss_island.child(
                    div()
                        .px(px(ROW_PAD))
                        .py(px(10.))
                        .flex()
                        .child(action_button(
                            &self.look,
                            "gnss-copy",
                            "复制当前经纬度",
                            ButtonFill::Accent,
                            true,
                            cx.listener(move |this, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                this.copy_text(copy_str.clone(), "经纬度", cx);
                            }),
                        )),
                );
            }
        }

        vec![
            section_chip(&self.look, "后置手电筒").into_any_element(),
            torch_island.into_any_element(),
            section_chip(&self.look, "线性马达触感测试").into_any_element(),
            haptic_island.into_any_element(),
            section_chip(&self.look, "USB-C 多功能模式").into_any_element(),
            usb_island.into_any_element(),
            section_chip(&self.look, "硬件 GPS (QMI LOC)").into_any_element(),
            gnss_island.into_any_element(),
        ]
    }

    fn render_chips_tab(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        // 1. Titan M
        let mut titan_island = island(&self.look).flex().flex_col();
        match &self.state.titanm {
            Some(tm) if tm.present && tm.error.is_none() => {
                titan_island = titan_island
                    .child(info_row(&self.look, "芯片状态", "在线（SPI Nugget V1）"))
                    .child(separator(&self.look, ROW_PAD))
                    .child(info_row(
                        &self.look,
                        "固件版本",
                        tm.version.clone().unwrap_or_else(|| "--".to_owned()),
                    ))
                    .child(separator(&self.look, ROW_PAD))
                    .child(info_row(
                        &self.look,
                        "Chip ID",
                        tm.device_id.clone().unwrap_or_else(|| "--".to_owned()),
                    ))
                    .child(separator(&self.look, ROW_PAD))
                    .child(info_row(
                        &self.look,
                        "Board ID",
                        tm.board_type.clone().unwrap_or_else(|| "--".to_owned()),
                    ))
                    .child(separator(&self.look, ROW_PAD))
                    .child(info_row(
                        &self.look,
                        "唤醒 / 深睡",
                        format!(
                            "{} 次 / {} 次 ({:.1}s)",
                            tm.wake_count.unwrap_or(0),
                            tm.deep_sleep_count.unwrap_or(0),
                            tm.deep_sleep_s.unwrap_or(0.0)
                        ),
                    ));
            }
            Some(tm) => {
                titan_island = titan_island.child(info_row(
                    &self.look,
                    "芯片状态",
                    tm.error
                        .clone()
                        .unwrap_or_else(|| "未检测到 /dev/citadel0".to_owned()),
                ));
            }
            None => {
                titan_island = titan_island.child(info_row(&self.look, "芯片状态", "待查询（按需唤醒）"));
            }
        }
        titan_island = titan_island
            .child(separator(&self.look, ROW_PAD))
            .child(
                div()
                    .px(px(ROW_PAD))
                    .py(px(10.))
                    .flex()
                    .child(action_button(
                        &self.look,
                        "titanm-query",
                        "刷新 Titan M 状态",
                        ButtonFill::Control,
                        true,
                        cx.listener(|this, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            this.titanm_queried = true;
                            this.send_cmd(Request::QueryTitanM, None, true, cx);
                        }),
                    )),
            );

        // 2. ST VD6281 Spectral Sensor
        let mut spec_island = island(&self.look)
            .flex()
            .flex_col()
            .gap(px(10.))
            .px(px(ROW_PAD))
            .py(px(14.));

        match &self.state.spectral {
            Some(sp) if sp.present && sp.error.is_none() => {
                let cct_str = sp
                    .cct_k
                    .map(|k| format!("{k} K"))
                    .unwrap_or_else(|| "暗场 / 不足".to_owned());
                let max_ch = [sp.red, sp.green, sp.blue, sp.clear, sp.ir, sp.uv]
                    .into_iter()
                    .max()
                    .unwrap_or(1)
                    .max(1) as f32;

                spec_island = spec_island
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(22.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(format!("色温 ≈ {cct_str}")),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(solid(self.look.palette.secondary))
                                    .child(format!(
                                        "{:.1}x · {:.0}ms · IR {:.0}%",
                                        sp.gain,
                                        sp.integration_ms,
                                        sp.ir_ratio * 100.0
                                    )),
                            ),
                    );

                let rows: &[(&str, u32)] = &[
                    ("红光 Red", sp.red),
                    ("绿光 Green", sp.green),
                    ("蓝光 Blue", sp.blue),
                    ("全谱 Clear", sp.clear),
                    ("红外 IR", sp.ir),
                    ("紫外 UV", sp.uv),
                ];
                for &(name, val) in rows {
                    spec_island = spec_island.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(
                                div()
                                    .flex()
                                    .justify_between()
                                    .text_size(px(12.))
                                    .child(name)
                                    .child(
                                        div()
                                            .text_color(solid(self.look.palette.secondary))
                                            .child(format!("{val}")),
                                    ),
                            )
                            .child(progress_bar(&self.look, val as f32 / max_ch)),
                    );
                }
            }
            Some(sp) => {
                spec_island = spec_island.child(
                    div()
                        .text_size(px(13.))
                        .text_color(solid(self.look.palette.secondary))
                        .child(
                            sp.error
                                .clone()
                                .unwrap_or_else(|| "未检测到 ST VD6281 传感器".to_owned()),
                        ),
                );
            }
            None => {
                spec_island = spec_island.child(
                    div()
                        .text_size(px(13.))
                        .text_color(solid(self.look.palette.secondary))
                        .child("待机中（按需单次采样，500ms 后内核 pm_runtime 自动断电 0 mA）。"),
                );
            }
        }

        let live_label = if self.spectral_live {
            "停止连测"
        } else {
            "连续采样"
        };
        let live_fill = if self.spectral_live {
            ButtonFill::Accent
        } else {
            ButtonFill::Control
        };

        spec_island = spec_island.child(
            div()
                .flex()
                .gap(px(10.))
                .child(action_button(
                    &self.look,
                    "spectral-once",
                    "单次采样",
                    ButtonFill::Accent,
                    true,
                    cx.listener(|this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.send_cmd(
                            Request::SampleSpectral,
                            Some("光谱采样完成（500ms 后自动休眠）"),
                            true,
                            cx,
                        );
                    }),
                ))
                .child(action_button(
                    &self.look,
                    "spectral-live",
                    live_label,
                    live_fill,
                    true,
                    cx.listener(|this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.haptic_tick(cx);
                        this.spectral_live = !this.spectral_live;
                        if this.spectral_live {
                            this.send_cmd(Request::SampleSpectral, None, false, cx);
                        } else {
                            this.show_notice("已停止连续采样（500ms 后自动断电）".to_owned(), false, cx);
                        }
                    }),
                )),
        );

        // 3. Active Edge (SLPI max11261)
        let ae = &self.state.active_edge;
        let ae_options: &[(bool, &'static str)] = &[(false, "禁用（推荐）"), (true, "启用（耗电）")];
        let ae_seg = div()
            .flex()
            .p(px(3.))
            .gap(px(3.))
            .rounded(control_radius(&self.look))
            .bg(control_fill(&self.look))
            .children(ae_options.iter().map(|&(enabled, label)| {
                let selected = ae.enabled == enabled;
                segmented_option(
                    &self.look,
                    if enabled { "ae-on" } else { "ae-off" },
                    label,
                    selected,
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.send_cmd(Request::SetActiveEdge { enabled }, None, true, cx);
                    }),
                )
            }));

        let ae_hint = if !ae.available {
            "未检测到 SLPI max11261 握持挤压传感器配置文件。"
        } else if ae.enabled {
            "警告：SLPI max11261 会以 ~445 Hz 唤醒，导致 s2idle 无法进入 91%+ CXSD/AOSD 深度休眠；如仅测试体验，玩完请切回禁用并重启。"
        } else {
            "当前已禁用（默认配置），完整保留 91%+ CXSD/AOSD 深度休眠续航。"
        };

        let ae_island = island(&self.look)
            .flex()
            .flex_col()
            .gap(px(10.))
            .px(px(ROW_PAD))
            .py(px(14.))
            .child(ae_seg)
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(solid(self.look.palette.secondary))
                    .child(ae_hint),
            );

        vec![
            section_chip(&self.look, "Google Titan M 安全芯片").into_any_element(),
            titan_island.into_any_element(),
            section_chip(&self.look, "后置 ST VD6281 6 通道光谱仪").into_any_element(),
            spec_island.into_any_element(),
            section_chip(&self.look, "Active Edge 握持挤压（SLPI）").into_any_element(),
            ae_island.into_any_element(),
        ]
    }
}

impl Focusable for PixelManagerView {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for PixelManagerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tabs: &[(Tab, &'static str, &'static str)] = &[
            (Tab::Power, "tab-power", "电源"),
            (Tab::Nfc, "tab-nfc", "NFC"),
            (Tab::Peripherals, "tab-periph", "外设"),
            (Tab::Chips, "tab-chips", "芯片"),
            (Tab::Ota, "tab-ota", "更新"),
        ];

        let tab_bar = div()
            .flex()
            .p(px(3.))
            .gap(px(3.))
            .rounded(control_radius(&self.look))
            .bg(control_fill(&self.look))
            .children(tabs.iter().map(|&(tab, id, label)| {
                segmented_option(
                    &self.look,
                    id,
                    label,
                    self.tab == tab,
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.switch_tab(tab, cx);
                    }),
                )
            }));

        let mut body: Vec<AnyElement> = vec![tab_bar.into_any_element()];

        if let Some(err) = &self.daemon_error
            && self.tab != Tab::Ota
        {
            body.push(
                island(&self.look)
                    .px(px(ROW_PAD))
                    .py(px(12.))
                    .text_size(px(13.))
                    .text_color(solid(self.look.palette.error))
                    .child(format!("守护通信提示：{err}") )
                    .into_any_element(),
            );
        }

        match self.tab {
            Tab::Power => body.extend(self.render_power_tab(cx)),
            Tab::Nfc => body.extend(self.render_nfc_tab(cx)),
            Tab::Peripherals => body.extend(self.render_peripherals_tab(cx)),
            Tab::Chips => body.extend(self.render_chips_tab(cx)),
            Tab::Ota => body.push(self.ota_view.clone().into_any_element()),
        }

        root_shell(
            &self.look,
            self.font.clone(),
            &self.focus_handle,
            "pixel-manager-scroll",
            &self.scroll_handle,
            top_bar(&self.look, "Pixel Manager", None),
            body,
            self.notice.as_ref(),
        )
    }
}
