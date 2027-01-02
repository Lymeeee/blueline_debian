use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use denial_look::{INSET, Look, SettingsWatch};
use denial_look_gpui::{Icon, island, solid};
use gpui::{
    AnyElement, AsyncApp, ClickEvent, Context, FocusHandle, Focusable, Font, FontWeight,
    ScrollHandle, WeakEntity, Window, div, prelude::*, px,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::ui::{
    ButtonFill, Notice, ROW_GAP, ROW_PAD, action_button, icon_tile, info_row, progress_bar,
    root_shell, section_chip, separator, top_bar, top_icon_button,
};

const DEFAULT_MANIFEST_URL: &str =
    "https://github.com/Lymeeee/blueline_debian/releases/latest/download/manifest.json";
const LOCAL_META_PATH: &str = "/etc/blueline-ota-version";
const OTA_CONF_PATH: &str = "/etc/blueline-ota.conf";
const APPLY_HELPER: &str = "/usr/local/sbin/blueline-ota-apply";
const CHUNK_SIZE: usize = 128 * 1024;
const MULTIPART_MIN_BYTES: u64 = 2 * 1024 * 1024;
const MULTIPART_THREADS: usize = 4;
const MAX_RETRIES: usize = 5;

#[derive(Debug, Clone, Deserialize, Serialize)]
struct AssetMeta {
    filename: String,
    url: String,
    sha256: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    package: Option<String>,
    #[serde(default)]
    pkg_version: Option<String>,
    #[serde(default)]
    apt_depends: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct Manifest {
    version: String,
    #[serde(default)]
    commit: String,
    #[serde(default)]
    kernel_tag: String,
    #[serde(default)]
    profile: String,
    #[serde(default)]
    published_at: String,
    #[serde(default)]
    changelog: String,
    #[serde(default)]
    boot: Option<AssetMeta>,
    #[serde(default)]
    debs: Vec<AssetMeta>,
    #[serde(default)]
    extra_debs: Vec<AssetMeta>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct LocalMeta {
    #[serde(default)]
    version: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct PartMeta {
    url: String,
    total_size: u64,
    sha256: String,
    ranges: Vec<(u64, u64)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OtaPhase {
    Idle,
    Checking,
    UpToDate,
    Available,
    Downloading,
    Applying,
    Success,
    Error,
}

#[derive(Debug, Clone)]
struct OtaSnapshot {
    phase: OtaPhase,
    headline: String,
    detail: String,
    progress: f32,
    speed_text: String,
    manifest: Option<Manifest>,
    manifest_raw: String,
    local_version: String,
    kernel_release: String,
    active_slot: String,
}

impl Default for OtaSnapshot {
    fn default() -> Self {
        Self {
            phase: OtaPhase::Idle,
            headline: "准备就绪".to_owned(),
            detail: "正在检查更新…".to_owned(),
            progress: 0.0,
            speed_text: String::new(),
            manifest: None,
            manifest_raw: String::new(),
            local_version: load_local_version(),
            kernel_release: load_kernel_release(),
            active_slot: load_active_slot(),
        }
    }
}

fn manifest_url() -> String {
    if let Ok(v) = std::env::var("BLUELINE_OTA_MANIFEST_URL")
        && !v.trim().is_empty()
    {
        return v.trim().to_owned();
    }
    if let Ok(text) = fs::read_to_string(OTA_CONF_PATH) {
        for line in text.lines() {
            if let Some(rest) = line.trim().strip_prefix("manifest_url=") {
                let url = rest.trim();
                if !url.is_empty() {
                    return url.to_owned();
                }
            }
        }
    }
    DEFAULT_MANIFEST_URL.to_owned()
}

fn load_local_version() -> String {
    if let Ok(text) = fs::read_to_string(LOCAL_META_PATH)
        && let Ok(meta) = serde_json::from_str::<LocalMeta>(&text)
        && !meta.version.trim().is_empty()
    {
        return meta.version;
    }
    "unknown".to_owned()
}

fn load_kernel_release() -> String {
    fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|s| s.trim().to_owned())
        .unwrap_or_else(|_| "unknown".to_owned())
}

fn load_active_slot() -> String {
    if let Ok(cmdline) = fs::read_to_string("/proc/cmdline") {
        for token in cmdline.split_whitespace() {
            if let Some(slot) = token.strip_prefix("androidboot.slot_suffix=") {
                return slot.to_owned();
            }
        }
    }
    "unknown".to_owned()
}

fn cache_dir_for(version: &str) -> PathBuf {
    let safe: String = version
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if let Ok(base) = std::env::var("XDG_CACHE_HOME")
        && !base.trim().is_empty()
    {
        return PathBuf::from(base).join("blueline-ota").join(format!("ota-{safe}"));
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        return PathBuf::from(home)
            .join(".cache/blueline-ota")
            .join(format!("ota-{safe}"));
    }
    PathBuf::from(format!("/tmp/blueline-ota-{safe}"))
}

fn package_already_installed(pkg: &str, expected_ver: &str) -> bool {
    let Ok(out) = Command::new("dpkg-query")
        .args(["-W", "-f=${Status}\t${Version}", pkg])
        .output()
    else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let Some((status, installed_ver)) = text.trim().split_once('\t') else {
        return false;
    };
    if status != "install ok installed" {
        return false;
    }
    Command::new("dpkg")
        .args(["--compare-versions", installed_ver, "ge", expected_ver])
        .status()
        .is_ok_and(|s| s.success())
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut f = File::open(path).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn make_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .user_agent("blueline-ota/2.0")
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .build()
        .into()
}

fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.0} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn probe_range(agent: &ureq::Agent, url: &str) -> (bool, u64) {
    let Ok(resp) = agent.get(url).header("Range", "bytes=0-0").call() else {
        return (false, 0);
    };
    if resp.status().as_u16() != 206 {
        return (false, 0);
    }
    if let Some(cr) = resp.headers().get("content-range").and_then(|v| v.to_str().ok())
        && let Some((_, total)) = cr.rsplit_once('/')
        && let Ok(sz) = total.trim().parse::<u64>()
    {
        return (true, sz);
    }
    (false, 0)
}

fn download_single_stream(
    agent: &ureq::Agent,
    item: &AssetMeta,
    dest: &Path,
    cancel: &AtomicBool,
    on_progress: &dyn Fn(u64, u64),
) -> Result<(), String> {
    let part = dest.with_extension(format!(
        "{}.part",
        dest.extension().and_then(|s| s.to_str()).unwrap_or("bin")
    ));
    let mut downloaded = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
    let total = item.size;

    for attempt in 0..MAX_RETRIES {
        if cancel.load(Ordering::Relaxed) {
            return Err("已取消下载".to_owned());
        }
        let mut req = agent.get(&item.url);
        if downloaded > 0 {
            req = req.header("Range", &format!("bytes={downloaded}-"));
        }
        let res = req.call();
        let mut resp = match res {
            Ok(r) => r,
            Err(e) => {
                if attempt + 1 >= MAX_RETRIES {
                    return Err(format!("下载失败: {e}"));
                }
                thread::sleep(Duration::from_secs(1 << attempt.min(3)));
                continue;
            }
        };

        let status = resp.status().as_u16();
        if status == 416 {
            break;
        }
        if status == 200 && downloaded > 0 {
            downloaded = 0;
        }

        let mut file = if downloaded > 0 && status == 206 {
            OpenOptions::new()
                .write(true)
                .append(true)
                .open(&part)
                .map_err(|e| e.to_string())?
        } else {
            downloaded = 0;
            File::create(&part).map_err(|e| e.to_string())?
        };

        let mut reader = resp.body_mut().as_reader();
        let mut buf = vec![0u8; CHUNK_SIZE];
        let mut io_err = None;
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err("已取消下载".to_owned());
            }
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if let Err(e) = file.write_all(&buf[..n]) {
                        return Err(e.to_string());
                    }
                    downloaded += n as u64;
                    on_progress(downloaded, total);
                }
                Err(e) => {
                    io_err = Some(e);
                    break;
                }
            }
        }
        if let Some(e) = io_err {
            if attempt + 1 >= MAX_RETRIES {
                return Err(format!("网络中断: {e}"));
            }
            thread::sleep(Duration::from_secs(1 << attempt.min(3)));
            continue;
        }
        break;
    }

    let got = sha256_file(&part)?;
    if got.to_lowercase() != item.sha256.to_lowercase() {
        let _ = fs::remove_file(&part);
        return Err(format!("校验失败: {}", item.filename));
    }
    fs::rename(&part, dest).map_err(|e| e.to_string())?;
    Ok(())
}

fn download_multipart(
    agent: &ureq::Agent,
    item: &AssetMeta,
    total: u64,
    dest: &Path,
    cancel: &AtomicBool,
    on_progress: &dyn Fn(u64, u64),
) -> Result<(), String> {
    let fname = dest
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("asset");
    let parent = dest.parent().unwrap_or_else(|| Path::new("/tmp"));
    let meta_path = parent.join(format!("{fname}.meta.json"));

    let chunk = total / MULTIPART_THREADS as u64;
    let mut ranges = Vec::with_capacity(MULTIPART_THREADS);
    for i in 0..MULTIPART_THREADS {
        let start = i as u64 * chunk;
        let end = if i + 1 == MULTIPART_THREADS {
            total - 1
        } else {
            (i as u64 + 1) * chunk - 1
        };
        ranges.push((start, end));
    }

    let expected_meta = PartMeta {
        url: item.url.clone(),
        total_size: total,
        sha256: item.sha256.to_lowercase(),
        ranges: ranges.clone(),
    };
    let reuse = fs::read_to_string(&meta_path)
        .ok()
        .and_then(|t| serde_json::from_str::<PartMeta>(&t).ok())
        .is_some_and(|m| m.total_size == total && m.sha256 == expected_meta.sha256 && m.ranges == ranges);
    if !reuse {
        for i in 0..MULTIPART_THREADS {
            let _ = fs::remove_file(parent.join(format!("{fname}.part.{i}")));
        }
        if let Ok(json) = serde_json::to_string(&expected_meta) {
            let _ = fs::write(&meta_path, json);
        }
    }

    let counters: Vec<u64> = (0..MULTIPART_THREADS)
        .map(|i| fs::metadata(parent.join(format!("{fname}.part.{i}"))).map(|m| m.len()).unwrap_or(0))
        .collect();
    let progress_arr = Arc::new(Mutex::new(counters));
    let mut handles = Vec::new();

    for (i, &(start, end)) in ranges.iter().enumerate() {
        let part_path = parent.join(format!("{fname}.part.{i}"));
        let url = item.url.clone();
        let agent = agent.clone();
        let p_arr = Arc::clone(&progress_arr);
        let cancel_flag = cancel as *const AtomicBool as usize;

        handles.push(thread::spawn(move || -> Result<(), String> {
            let cancel_ref = unsafe { &*(cancel_flag as *const AtomicBool) };
            let target_len = end - start + 1;
            let mut got = fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
            if got >= target_len {
                return Ok(());
            }

            for attempt in 0..MAX_RETRIES {
                if cancel_ref.load(Ordering::Relaxed) {
                    return Err("已取消下载".to_owned());
                }
                let req_start = start + got;
                let resp = agent
                    .get(&url)
                    .header("Range", &format!("bytes={req_start}-{end}"))
                    .call();
                let mut resp = match resp {
                    Ok(r) => r,
                    Err(e) => {
                        if attempt + 1 >= MAX_RETRIES {
                            return Err(format!("分片 {i} 失败: {e}"));
                        }
                        thread::sleep(Duration::from_secs(1 << attempt.min(3)));
                        continue;
                    }
                };

                let mut file = OpenOptions::new()
                    .create(true)
                    .write(true)
                    .open(&part_path)
                    .map_err(|e| e.to_string())?;
                file.seek(SeekFrom::Start(got)).map_err(|e| e.to_string())?;

                let mut reader = resp.body_mut().as_reader();
                let mut buf = vec![0u8; CHUNK_SIZE];
                let mut failed = None;
                loop {
                    if cancel_ref.load(Ordering::Relaxed) {
                        return Err("已取消下载".to_owned());
                    }
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            if let Err(e) = file.write_all(&buf[..n]) {
                                return Err(e.to_string());
                            }
                            got += n as u64;
                            if let Ok(mut guard) = p_arr.lock() {
                                guard[i] = got;
                            }
                        }
                        Err(e) => {
                            failed = Some(e);
                            break;
                        }
                    }
                }
                if failed.is_some() && got < target_len {
                    if attempt + 1 >= MAX_RETRIES {
                        return Err(format!("分片 {i} 中断"));
                    }
                    thread::sleep(Duration::from_secs(1 << attempt.min(3)));
                    continue;
                }
                if got >= target_len {
                    return Ok(());
                }
            }
            Err(format!("分片 {i} 未完成"))
        }));
    }

    // Monitor progress while worker threads run
    let mut last_tick = Instant::now();
    loop {
        if handles.iter().all(|h| h.is_finished()) {
            break;
        }
        if last_tick.elapsed() >= Duration::from_millis(120) {
            if let Ok(guard) = progress_arr.lock() {
                on_progress(guard.iter().sum(), total);
            }
            last_tick = Instant::now();
        }
        thread::sleep(Duration::from_millis(60));
    }

    for h in handles {
        h.join().map_err(|_| "下载线程异常退出".to_owned())??;
    }

    // Merge parts
    let merged = parent.join(format!("{fname}.merged"));
    {
        let mut out = File::create(&merged).map_err(|e| e.to_string())?;
        let mut buf = vec![0u8; 1024 * 1024];
        for i in 0..MULTIPART_THREADS {
            let p = parent.join(format!("{fname}.part.{i}"));
            let mut inp = File::open(&p).map_err(|e| e.to_string())?;
            loop {
                let n = inp.read(&mut buf).map_err(|e| e.to_string())?;
                if n == 0 {
                    break;
                }
                out.write_all(&buf[..n]).map_err(|e| e.to_string())?;
            }
        }
    }

    let got = sha256_file(&merged)?;
    if got.to_lowercase() != item.sha256.to_lowercase() {
        let _ = fs::remove_file(&merged);
        return Err(format!("校验失败: {}", item.filename));
    }
    fs::rename(&merged, dest).map_err(|e| e.to_string())?;
    let _ = fs::remove_file(&meta_path);
    for i in 0..MULTIPART_THREADS {
        let _ = fs::remove_file(parent.join(format!("{fname}.part.{i}")));
    }
    Ok(())
}

pub struct OtaView {
    look: Look,
    font: Font,
    focus_handle: FocusHandle,
    scroll_handle: ScrollHandle,
    state: Arc<Mutex<OtaSnapshot>>,
    snap: OtaSnapshot,
    cancel: Arc<AtomicBool>,
    confirm_reboot: bool,
    embedded: bool,
    checked_once: bool,
    notice: Option<Notice>,
    notice_gen: u64,
}

impl OtaView {
    #[allow(dead_code)]
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::new_inner(window, cx, false)
    }

    pub fn new_embedded(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::new_inner(window, cx, true)
    }

    fn new_inner(_window: &mut Window, cx: &mut Context<Self>, embedded: bool) -> Self {
        let look = Look::load();
        let font = gpui::font(look.font_family(&cx.text_system().all_font_names()));
        let mut initial = OtaSnapshot::default();
        if embedded {
            initial.detail = "点击下方「检查更新」或切入本页自动获取最新 OTA 清单。".to_owned();
        }
        let state = Arc::new(Mutex::new(initial.clone()));
        let mut view = Self {
            look,
            font,
            focus_handle: cx.focus_handle(),
            scroll_handle: ScrollHandle::new(),
            state,
            snap: initial,
            cancel: Arc::new(AtomicBool::new(false)),
            confirm_reboot: false,
            embedded,
            checked_once: false,
            notice: None,
            notice_gen: 0,
        };

        // Watch Denial theme changes
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let Ok(mut watch) = SettingsWatch::new() else {
                return;
            };
            while watch.changed().await.is_ok() {
                let look = cx.background_spawn(async { Look::load() }).await;
                if this
                    .update(cx, |v, cx| {
                        v.font = gpui::font(look.font_family(&cx.text_system().all_font_names()));
                        v.look = look;
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
            }
        })
        .detach();

        // Sync worker thread snapshots to UI
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(120))
                    .await;
                if this
                    .update(cx, |v, cx| {
                        if let Ok(guard) = v.state.lock()
                            && (guard.phase != v.snap.phase
                                || guard.headline != v.snap.headline
                                || guard.detail != v.snap.detail
                                || (guard.progress - v.snap.progress).abs() > 0.002
                                || guard.speed_text != v.snap.speed_text)
                        {
                            v.snap = guard.clone();
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    return;
                }
            }
        })
        .detach();

        if !embedded {
            view.checked_once = true;
            view.start_check(cx);
        }
        view
    }

    pub fn ensure_checked(&mut self, cx: &mut Context<Self>) {
        if !self.checked_once {
            self.checked_once = true;
            self.start_check(cx);
        }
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

    fn start_check(&mut self, cx: &mut Context<Self>) {
        self.confirm_reboot = false;
        let state = Arc::clone(&self.state);
        if let Ok(mut g) = state.lock() {
            g.phase = OtaPhase::Checking;
            g.headline = "正在检查更新".to_owned();
            g.detail = "正在获取最新清单…".to_owned();
            g.progress = 0.0;
            g.speed_text.clear();
            self.snap = g.clone();
        }
        cx.notify();

        thread::spawn(move || {
            let url = manifest_url();
            let agent = make_agent();
            let raw = match agent
                .get(&url)
                .header("Accept", "application/json")
                .call()
                .and_then(|mut r| r.body_mut().read_to_string())
            {
                Ok(s) => s,
                Err(e) => {
                    if let Ok(mut g) = state.lock() {
                        g.phase = OtaPhase::Error;
                        g.headline = "检查更新失败".to_owned();
                        g.detail = e.to_string();
                    }
                    return;
                }
            };

            let manifest: Manifest = match serde_json::from_str(&raw) {
                Ok(m) => m,
                Err(e) => {
                    if let Ok(mut g) = state.lock() {
                        g.phase = OtaPhase::Error;
                        g.headline = "清单解析失败".to_owned();
                        g.detail = e.to_string();
                    }
                    return;
                }
            };

            let local = load_local_version();
            let is_same = local == manifest.version;
            if let Ok(mut g) = state.lock() {
                g.local_version = local;
                g.manifest_raw = raw;
                g.phase = if is_same {
                    OtaPhase::UpToDate
                } else {
                    OtaPhase::Available
                };
                g.headline = if is_same {
                    "已是最新版本".to_owned()
                } else {
                    format!("发现新版本 {}", manifest.version)
                };
                g.detail = if is_same {
                    "当前系统与最新发布一致，可按需重新刷入。".to_owned()
                } else {
                    format!("内核 {} · 点击下载并安装更新", manifest.kernel_tag)
                };
                g.manifest = Some(manifest);
            }
        });
    }

    fn start_download_and_apply(&mut self, cx: &mut Context<Self>) {
        let Some(manifest) = self.snap.manifest.clone() else {
            return;
        };
        let manifest_raw = self.snap.manifest_raw.clone();
        self.cancel.store(false, Ordering::Relaxed);
        let cancel = Arc::clone(&self.cancel);
        let state = Arc::clone(&self.state);

        if let Ok(mut g) = state.lock() {
            g.phase = OtaPhase::Downloading;
            g.headline = "正在准备下载".to_owned();
            g.detail = "正在校验本地缓存…".to_owned();
            g.progress = 0.0;
            g.speed_text.clear();
            self.snap = g.clone();
        }
        cx.notify();

        thread::spawn(move || {
            let dl_dir = cache_dir_for(&manifest.version);
            if let Err(e) = fs::create_dir_all(&dl_dir) {
                if let Ok(mut g) = state.lock() {
                    g.phase = OtaPhase::Error;
                    g.headline = "创建缓存目录失败".to_owned();
                    g.detail = e.to_string();
                }
                return;
            }
            let manifest_path = dl_dir.join("manifest.json");
            if let Err(e) = fs::write(&manifest_path, &manifest_raw) {
                if let Ok(mut g) = state.lock() {
                    g.phase = OtaPhase::Error;
                    g.headline = "写入清单失败".to_owned();
                    g.detail = e.to_string();
                }
                return;
            }

            let mut queue: Vec<AssetMeta> = Vec::new();
            if let Some(boot) = &manifest.boot {
                queue.push(boot.clone());
            }
            for item in manifest.debs.iter().chain(manifest.extra_debs.iter()) {
                if let (Some(pkg), Some(ver)) = (&item.package, &item.pkg_version)
                    && package_already_installed(pkg, ver)
                {
                    continue;
                }
                queue.push(item.clone());
            }

            let total_all: u64 = queue.iter().map(|i| i.size).sum();
            let mut done_before: u64 = 0;
            let start_time = Instant::now();
            let agent = make_agent();

            for (idx, item) in queue.iter().enumerate() {
                if cancel.load(Ordering::Relaxed) {
                    if let Ok(mut g) = state.lock() {
                        g.phase = OtaPhase::Available;
                        g.headline = format!("已取消 {}", manifest.version);
                        g.detail = "已保留断点，可随时继续下载。".to_owned();
                        g.speed_text.clear();
                    }
                    return;
                }

                let dest = dl_dir.join(&item.filename);
                if dest.is_file()
                    && let Ok(got) = sha256_file(&dest)
                    && got.to_lowercase() == item.sha256.to_lowercase()
                {
                    done_before += item.size;
                    continue;
                }

                if let Ok(mut g) = state.lock() {
                    g.headline = format!("正在下载 ({}/{})", idx + 1, queue.len());
                    g.detail = item.filename.clone();
                }

                let (supports_range, probed_len) = probe_range(&agent, &item.url);
                let total_len = if probed_len > 0 { probed_len } else { item.size };
                let on_progress = |cur: u64, _item_total: u64| {
                    let overall = done_before + cur;
                    let frac = if total_all > 0 {
                        (overall as f32 / total_all as f32).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    let elapsed = start_time.elapsed().as_secs_f64().max(0.1);
                    let speed = overall as f64 / elapsed;
                    if let Ok(mut g) = state.lock() {
                        g.progress = frac;
                        g.speed_text = format!(
                            "{} / {} · {}/s",
                            format_bytes(overall),
                            format_bytes(total_all),
                            format_bytes(speed as u64)
                        );
                    }
                };

                let res = if supports_range && total_len >= MULTIPART_MIN_BYTES {
                    download_multipart(&agent, item, total_len, &dest, &cancel, &on_progress)
                } else {
                    download_single_stream(&agent, item, &dest, &cancel, &on_progress)
                };

                if let Err(err) = res {
                    if let Ok(mut g) = state.lock() {
                        g.phase = if cancel.load(Ordering::Relaxed) {
                            OtaPhase::Available
                        } else {
                            OtaPhase::Error
                        };
                        g.headline = if cancel.load(Ordering::Relaxed) {
                            "已取消下载".to_owned()
                        } else {
                            "下载失败".to_owned()
                        };
                        g.detail = err;
                        g.speed_text.clear();
                    }
                    return;
                }
                done_before += item.size;
            }

            if let Ok(mut g) = state.lock() {
                g.phase = OtaPhase::Applying;
                g.headline = "正在安装更新".to_owned();
                g.detail = "请在弹出的认证框中输入管理员密码…".to_owned();
                g.progress = 1.0;
                g.speed_text.clear();
            }

            let out = Command::new("pkexec")
                .args([
                    APPLY_HELPER,
                    manifest_path.to_str().unwrap_or_default(),
                    dl_dir.to_str().unwrap_or_default(),
                ])
                .output();

            match out {
                Ok(o) if o.status.success() => {
                    let _ = fs::remove_dir_all(&dl_dir);
                    if let Ok(mut g) = state.lock() {
                        g.phase = OtaPhase::Success;
                        g.local_version = manifest.version.clone();
                        g.headline = "更新安装完成".to_owned();
                        g.detail = "重启设备以应用新内核与组件。".to_owned();
                    }
                }
                Ok(o) => {
                    let stderr = String::from_utf8_lossy(&o.stderr);
                    let stdout = String::from_utf8_lossy(&o.stdout);
                    let msg = if !stderr.trim().is_empty() {
                        stderr.trim().to_owned()
                    } else {
                        stdout.trim().to_owned()
                    };
                    if let Ok(mut g) = state.lock() {
                        g.phase = OtaPhase::Error;
                        g.headline = "安装失败".to_owned();
                        g.detail = if msg.is_empty() {
                            format!("退出码 {:?}", o.status.code())
                        } else {
                            msg
                        };
                    }
                }
                Err(e) => {
                    if let Ok(mut g) = state.lock() {
                        g.phase = OtaPhase::Error;
                        g.headline = "无法启动安装程序".to_owned();
                        g.detail = e.to_string();
                    }
                }
            }
        });
    }
}

impl Focusable for OtaView {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for OtaView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let look = &self.look;
        let snap = &self.snap;
        let busy = matches!(snap.phase, OtaPhase::Checking | OtaPhase::Downloading | OtaPhase::Applying);

        let refresh_btn = top_icon_button(
            look,
            "ota-refresh",
            Icon::Retry,
            !busy,
            cx.listener(|this, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                this.start_check(cx);
            }),
        );

        let glyph = match snap.phase {
            OtaPhase::UpToDate | OtaPhase::Success => Icon::Read,
            OtaPhase::Error => Icon::Alert,
            _ => Icon::Update,
        };

        let mut status_island = island(look)
            .flex()
            .flex_col()
            .gap(px(12.))
            .px(px(ROW_PAD))
            .py(px(16.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(ROW_GAP))
                    .child(icon_tile(look, glyph))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(17.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(snap.headline.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .text_color(solid(look.palette.secondary))
                                    .child(snap.detail.clone()),
                            ),
                    ),
            );

        if matches!(snap.phase, OtaPhase::Downloading | OtaPhase::Applying) {
            status_island = status_island.child(progress_bar(look, snap.progress));
            if !snap.speed_text.is_empty() {
                status_island = status_island.child(
                    div()
                        .text_size(px(12.))
                        .text_color(solid(look.palette.secondary))
                        .child(snap.speed_text.clone()),
                );
            }
        }

        let mut actions: Vec<AnyElement> = match snap.phase {
            OtaPhase::Available => vec![action_button(
                look,
                "btn-install",
                "下载并安装",
                ButtonFill::Accent,
                true,
                cx.listener(|this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.start_download_and_apply(cx);
                }),
            )],
            OtaPhase::UpToDate => vec![action_button(
                look,
                "btn-reinstall",
                "重新刷入此版本",
                ButtonFill::Control,
                true,
                cx.listener(|this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.start_download_and_apply(cx);
                }),
            )],
            OtaPhase::Downloading => vec![action_button(
                look,
                "btn-cancel",
                "取消下载",
                ButtonFill::Control,
                true,
                cx.listener(|this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.cancel.store(true, Ordering::Relaxed);
                    this.show_notice("正在取消…".to_owned(), false, cx);
                }),
            )],
            OtaPhase::Error => vec![action_button(
                look,
                "btn-retry",
                "重试",
                ButtonFill::Accent,
                true,
                cx.listener(|this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    if this.snap.manifest.is_some() {
                        this.start_download_and_apply(cx);
                    } else {
                        this.start_check(cx);
                    }
                }),
            )],
            OtaPhase::Success => {
                if self.confirm_reboot {
                    vec![
                        action_button(
                            look,
                            "btn-reboot-cancel",
                            "稍后",
                            ButtonFill::Control,
                            true,
                            cx.listener(|this, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                this.confirm_reboot = false;
                                cx.notify();
                            }),
                        ),
                        action_button(
                            look,
                            "btn-reboot-confirm",
                            "确认重启",
                            ButtonFill::Destructive,
                            true,
                            cx.listener(|_this, _: &ClickEvent, _, _cx| {
                                let _ = Command::new("systemctl").arg("reboot").spawn();
                            }),
                        ),
                    ]
                } else {
                    vec![action_button(
                        look,
                        "btn-reboot",
                        "立即重启",
                        ButtonFill::Accent,
                        true,
                        cx.listener(|this, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            this.confirm_reboot = true;
                            cx.notify();
                        }),
                    )]
                }
            }
            OtaPhase::Idle | OtaPhase::Checking | OtaPhase::Applying => Vec::new(),
        };

        if self.embedded && !busy && snap.phase != OtaPhase::Success {
            actions.push(action_button(
                look,
                "btn-check-embedded",
                "检查更新",
                ButtonFill::Control,
                true,
                cx.listener(|this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.checked_once = true;
                    this.start_check(cx);
                }),
            ));
        }

        if !actions.is_empty() {
            status_island = status_island.child(div().flex().gap(px(10.)).children(actions));
        }

        let remote_ver = snap
            .manifest
            .as_ref()
            .map(|m| m.version.clone())
            .unwrap_or_else(|| "--".to_owned());

        let version_island = island(look)
            .flex()
            .flex_col()
            .child(info_row(look, "当前版本", snap.local_version.clone()))
            .child(separator(look, ROW_PAD))
            .child(info_row(look, "最新版本", remote_ver))
            .child(separator(look, ROW_PAD))
            .child(info_row(look, "运行内核", snap.kernel_release.clone()))
            .child(separator(look, ROW_PAD))
            .child(info_row(look, "活动槽位", snap.active_slot.clone()));

        let mut body: Vec<AnyElement> = vec![
            status_island.into_any_element(),
            section_chip(look, "版本信息").into_any_element(),
            version_island.into_any_element(),
        ];

        if let Some(m) = &snap.manifest
            && !m.changelog.trim().is_empty()
        {
            body.push(section_chip(look, "更新日志").into_any_element());
            body.push(
                island(look)
                    .px(px(ROW_PAD))
                    .py(px(14.))
                    .text_size(px(13.))
                    .text_color(solid(look.palette.secondary))
                    .child(m.changelog.trim().to_owned())
                    .into_any_element(),
            );
        }

        if self.embedded {
            return div()
                .flex()
                .flex_col()
                .gap(px(INSET))
                .children(body);
        }

        root_shell(
            look,
            self.font.clone(),
            &self.focus_handle,
            "ota-scroll",
            &self.scroll_handle,
            top_bar(look, "系统更新", Some(refresh_btn)),
            body,
            self.notice.as_ref(),
        )
    }
}
