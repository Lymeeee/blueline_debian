mod active_edge;
mod autobrightness;
mod gnss;
mod nfc;
mod power;
mod protocol;
mod spectral;
mod titanm;
mod torch_haptic;
mod usb;
mod wake_key;

use std::ffi::CString;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use protocol::{DaemonState, Request, Response, SOCKET_PATH, SpectralSample, TitanMInfo};

static RUNNING: AtomicBool = AtomicBool::new(true);

extern "C" fn handle_signal(_sig: libc::c_int) {
    RUNNING.store(false, Ordering::SeqCst);
}

struct DaemonCtx {
    autobrightness: autobrightness::AutoBrightnessManager,
    gnss: gnss::GnssManager,
    nfc: nfc::NfcManager,
    last_titanm: Mutex<Option<TitanMInfo>>,
    last_spectral: Mutex<Option<SpectralSample>>,
}

impl DaemonCtx {
    fn snapshot(&self) -> DaemonState {
        DaemonState {
            power: power::collect_power_state(),
            auto_brightness: self.autobrightness.is_enabled(),
            torch_level: torch_haptic::read_torch_level(),
            usb: usb::read_usb_state(),
            gnss: self.gnss.snapshot(),
            nfc: self.nfc.snapshot(),
            titanm: self.last_titanm.lock().unwrap().clone(),
            spectral: self.last_spectral.lock().unwrap().clone(),
            active_edge: active_edge::read_active_edge_state(),
        }
    }

    fn handle_request(&self, req: Request) -> Response {
        match req {
            Request::State => Response::ok_state(self.snapshot(), None),
            Request::SetChargeMode { mode } => match power::set_charge_mode(&mode) {
                Ok(()) => Response::ok_state(self.snapshot(), Some("充电模式已更新".to_owned())),
                Err(e) => Response::err(e),
            },
            Request::SetChargeLimit { limit } => match power::set_charge_limit(limit) {
                Ok(()) => Response::ok_state(self.snapshot(), Some("充电上限已保存".to_owned())),
                Err(e) => Response::err(e),
            },
            Request::SetAutoBrightness { enabled } => match self.autobrightness.set_enabled(enabled) {
                Ok(()) => Response::ok_state(
                    self.snapshot(),
                    Some(if enabled { "已开启 60Hz 平滑自动亮度" } else { "已关闭自动亮度" }.to_owned()),
                ),
                Err(e) => Response::err(e),
            },
            Request::SetTorch { level } => match torch_haptic::set_torch_level(level) {
                Ok(()) => Response::ok_state(self.snapshot(), None),
                Err(e) => Response::err(e),
            },
            Request::Haptic { pattern } => {
                torch_haptic::play_haptic(&pattern);
                Response::ok_state(self.snapshot(), None)
            }
            Request::SetUsbMode { mode, iso } => match usb::set_usb_mode(&mode, iso.as_deref()) {
                Ok(()) => Response::ok_state(self.snapshot(), Some(format!("USB-C 已切换为 {mode}"))),
                Err(e) => Response::err(e),
            },
            Request::SetGnss { enabled } => match self.gnss.set_enabled(enabled) {
                Ok(()) => Response::ok_state(
                    self.snapshot(),
                    Some(if enabled { "已开启 QMI LOC 硬件 GPS" } else { "已关闭硬件 GPS" }.to_owned()),
                ),
                Err(e) => Response::err(e),
            },
            Request::SetNfc { enabled } => match self.nfc.set_enabled(enabled) {
                Ok(()) => Response::ok_state(
                    self.snapshot(),
                    Some(if enabled { "已开启 PN557 NFC 读卡" } else { "已关闭 NFC（硬断电）" }.to_owned()),
                ),
                Err(e) => Response::err(e),
            },
            Request::ClearNfcHistory => {
                self.nfc.clear_history();
                Response::ok_state(self.snapshot(), Some("已清空刷卡记录".to_owned()))
            }
            Request::SaveNfcCard {
                name,
                uid,
                protocol,
                card_type,
                atqa,
                sak,
            } => match self.nfc.save_card(name, uid, protocol, card_type, atqa, sak) {
                Ok(msg) => Response::ok_state(self.snapshot(), Some(msg)),
                Err(e) => Response::err(e),
            },
            Request::DeleteNfcCard { id } => match self.nfc.delete_card(&id) {
                Ok(()) => Response::ok_state(self.snapshot(), Some("已从卡包移除".to_owned())),
                Err(e) => Response::err(e),
            },
            Request::StartNfcEmulate {
                uid,
                sak,
                atqa,
                label,
            } => match self.nfc.start_emulate(uid, sak, atqa, label) {
                Ok(()) => Response::ok_state(
                    self.snapshot(),
                    Some("已开启门禁卡模拟，请将手机背面贴近读卡器".to_owned()),
                ),
                Err(e) => Response::err(e),
            },
            Request::StopNfcEmulate => {
                self.nfc.stop_emulate();
                Response::ok_state(self.snapshot(), Some("已停止模拟卡（PN557 硬断电）".to_owned()))
            }
            Request::ReadMifareSectors => match self.nfc.start_mifare_read() {
                Ok(()) => Response::ok_state(
                    self.snapshot(),
                    Some("请将 MIFARE Classic 卡片贴紧手机背面，正在读取默认密钥扇区...".to_owned()),
                ),
                Err(e) => Response::err(e),
            },
            Request::ClearMifareDump => {
                self.nfc.clear_mifare_dump();
                Response::ok_state(self.snapshot(), Some("已清除扇区数据".to_owned()))
            }
            Request::QueryTitanM => {
                let info = titanm::query_titanm();
                *self.last_titanm.lock().unwrap() = Some(info);
                Response::ok_state(self.snapshot(), Some("已刷新 Titan M 状态".to_owned()))
            }
            Request::SampleSpectral => {
                let sample = spectral::sample_spectral();
                *self.last_spectral.lock().unwrap() = Some(sample);
                Response::ok_state(self.snapshot(), None)
            }
            Request::SetActiveEdge { enabled } => match active_edge::set_active_edge(enabled) {
                Ok(()) => Response::ok_state(
                    self.snapshot(),
                    Some(
                        if enabled {
                            "已启用 Active Edge（注意：SLPI 轮询将阻止深度休眠）"
                        } else {
                            "已禁用 Active Edge（重启后恢复 91%+ 深度休眠）"
                        }
                        .to_owned(),
                    ),
                ),
                Err(e) => Response::err(e),
            },
        }
    }
}

fn set_socket_group_plugdev(path: &str) {
    let Ok(c_grp) = CString::new("plugdev") else {
        return;
    };
    let Ok(c_path) = CString::new(path) else {
        return;
    };
    unsafe {
        let grp = libc::getgrnam(c_grp.as_ptr());
        if !grp.is_null() {
            libc::chown(c_path.as_ptr(), 0, (*grp).gr_gid);
        }
    }
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o660));
}

fn handle_client(mut stream: UnixStream, ctx: Arc<DaemonCtx>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(15)));
    let Ok(reader_stream) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(reader_stream);
    let mut line = String::new();
    while reader.read_line(&mut line).unwrap_or(0) > 0 {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            let resp = match serde_json::from_str::<Request>(trimmed) {
                Ok(req) => ctx.handle_request(req),
                Err(e) => Response::err(format!("无效请求: {e}")),
            };
            if let Ok(mut out) = serde_json::to_string(&resp) {
                out.push('\n');
                if stream.write_all(out.as_bytes()).is_err() {
                    break;
                }
            }
        }
        line.clear();
    }
}

fn run_daemon() -> i32 {
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, 2);
        libc::signal(libc::SIGTERM, handle_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, handle_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }

    let running_arc = Arc::new(AtomicBool::new(true));
    torch_haptic::init_haptics();
    power::spawn_charge_guard(Arc::clone(&running_arc));
    let wake_key = wake_key::WakeKeyBridge::spawn(Arc::clone(&running_arc));

    let ctx = Arc::new(DaemonCtx {
        autobrightness: autobrightness::AutoBrightnessManager::new(
            Arc::clone(&running_arc),
            wake_key.clone(),
        ),
        gnss: gnss::GnssManager::new(),
        nfc: nfc::NfcManager::new(),
        last_titanm: Mutex::new(None),
        last_spectral: Mutex::new(None),
    });

    if Path::new(SOCKET_PATH).exists() {
        let _ = fs::remove_file(SOCKET_PATH);
    }
    let listener = match UnixListener::bind(SOCKET_PATH) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("bluelined: bind {SOCKET_PATH} failed: {e}");
            return 1;
        }
    };
    set_socket_group_plugdev(SOCKET_PATH);
    let _ = listener.set_nonblocking(true);

    while RUNNING.load(Ordering::Relaxed) {
        let mut pfd = libc::pollfd {
            fd: listener.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut pfd, 1, 250) };
        if ready > 0 && (pfd.revents & libc::POLLIN) != 0 {
            if let Ok((stream, _)) = listener.accept() {
                let c = Arc::clone(&ctx);
                let _ = thread::Builder::new()
                    .name("ipc".to_owned())
                    .spawn(move || handle_client(stream, c));
            }
        }
    }

    running_arc.store(false, Ordering::SeqCst);
    if let Some(wk) = &wake_key {
        wk.shutdown();
    }
    ctx.nfc.shutdown();
    ctx.gnss.shutdown();
    let _ = fs::remove_file(SOCKET_PATH);
    0
}

fn send_cli(req: Request) -> i32 {
    let mut stream = match UnixStream::connect(SOCKET_PATH) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("bluelinectl: 无法连接 {SOCKET_PATH} ({e})");
            return 1;
        }
    };
    let mut payload = serde_json::to_string(&req).unwrap();
    payload.push('\n');
    if stream.write_all(payload.as_bytes()).is_err() {
        return 1;
    }
    let mut line = String::new();
    let mut reader = BufReader::new(stream);
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return 1;
    }
    println!("{}", line.trim());
    match serde_json::from_str::<Response>(&line) {
        Ok(r) if r.ok => 0,
        _ => 1,
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let prog = args
        .first()
        .and_then(|s| Path::new(s).file_name())
        .and_then(|s| s.to_str())
        .unwrap_or("bluelined");

    if prog == "bluelined" && (args.len() <= 1 || args[1] == "--daemon") {
        std::process::exit(run_daemon());
    }

    let sub = &args[1..];
    let req = match sub.first().map(String::as_str) {
        None | Some("state") => Request::State,
        Some("nfc") => match sub.get(1).map(String::as_str) {
            Some("on") => Request::SetNfc { enabled: true },
            Some("off") => Request::SetNfc { enabled: false },
            Some("clear") => Request::ClearNfcHistory,
            Some("emulate") => match sub.get(2).map(String::as_str) {
                Some("off") | None => Request::StopNfcEmulate,
                Some(uid) => Request::StartNfcEmulate {
                    uid: uid.to_owned(),
                    sak: sub.get(3).cloned(),
                    atqa: sub.get(4).cloned(),
                    label: None,
                },
            },
            Some("mfc") => Request::ReadMifareSectors,
            _ => Request::State,
        },
        Some("gnss") | Some("gps") => match sub.get(1).map(String::as_str) {
            Some("on") => Request::SetGnss { enabled: true },
            Some("off") => Request::SetGnss { enabled: false },
            _ => Request::State,
        },
        Some("titanm") => Request::QueryTitanM,
        Some("spectral") => Request::SampleSpectral,
        Some("haptic") => Request::Haptic {
            pattern: sub.get(1).cloned().unwrap_or_else(|| "click".to_owned()),
        },
        Some("torch") => Request::SetTorch {
            level: sub.get(1).and_then(|s| s.parse().ok()).unwrap_or(0),
        },
        Some("usb") => Request::SetUsbMode {
            mode: sub.get(1).cloned().unwrap_or_else(|| "ncm".to_owned()),
            iso: sub.get(2).cloned(),
        },
        Some("active-edge") => match sub.get(1).map(String::as_str) {
            Some("on") | Some("enable") => Request::SetActiveEdge { enabled: true },
            Some("off") | Some("disable") => Request::SetActiveEdge { enabled: false },
            _ => Request::State,
        },
        Some("autobrightness") => match sub.get(1).map(String::as_str) {
            Some("on") => Request::SetAutoBrightness { enabled: true },
            Some("off") => Request::SetAutoBrightness { enabled: false },
            _ => Request::State,
        },
        _ => {
            eprintln!(
                "Usage: bluelinectl [state|nfc on/off/clear|gps on/off|titanm|spectral|torch 0..2|haptic tick/click/double/heavy|usb ncm/storage/hid/uvc/off [iso]|active-edge on/off|autobrightness on/off]"
            );
            std::process::exit(2);
        }
    };
    std::process::exit(send_cli(req));
}
