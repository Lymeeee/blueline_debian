use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use crate::protocol::{PowerState, STATE_DIR};

const BAT_DIR: &str = "/sys/class/power_supply/qcom-battery";
const CHG_DIR: &str = "/sys/class/power_supply/pmi8998-charger";
const WIRELESS_DIR: &str = "/sys/class/power_supply/wireless";
const CHARGE_BEHAVIOUR_NODE: &str = "/sys/class/power_supply/pmi8998-charger/charge_behaviour";
const BOOT_ID_NODE: &str = "/proc/sys/kernel/random/boot_id";

const CHARGE_LIMIT_FILE: &str = "/var/lib/blueline/charge-limit";
const CHARGE_MODE_FILE: &str = "/var/lib/blueline/charge-mode";
const CHARGE_BYPASS_LATCH: &str = "/var/lib/blueline/charge-full-bypass.latched";
const CHARGE_LIMIT_LATCH: &str = "/var/lib/blueline/charge-limit-bypass.latched";

const HYSTERESIS_PCT: u8 = 5;

pub fn read_trimmed(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path)
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
}

pub fn read_i64(path: impl AsRef<Path>, default: i64) -> i64 {
    read_trimmed(path).parse::<i64>().unwrap_or(default)
}

pub fn write_state_file(path: &str, value: &str) -> Result<(), String> {
    let _ = fs::create_dir_all(STATE_DIR);
    let _ = fs::set_permissions(STATE_DIR, fs::Permissions::from_mode(0o2775));
    let tmp = format!("{path}.tmp.{}", std::process::id());
    fs::write(&tmp, format!("{value}\n")).map_err(|e| e.to_string())?;
    let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o664));
    fs::rename(&tmp, path).map_err(|e| e.to_string())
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
    for tok in raw.split_whitespace() {
        if let Some(inner) = tok.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            return inner.to_owned();
        }
    }
    let t = raw.trim();
    if t.is_empty() {
        "unknown".to_owned()
    } else {
        t.to_owned()
    }
}

fn set_charge_behaviour(want: &str) {
    let live = parse_charge_behaviour(&read_trimmed(CHARGE_BEHAVIOUR_NODE));
    if live != want {
        let _ = fs::write(CHARGE_BEHAVIOUR_NODE, format!("{want}\n"));
    }
}

pub fn read_saved_limit() -> u8 {
    let raw = read_trimmed(CHARGE_LIMIT_FILE);
    if raw.is_empty() || raw.eq_ignore_ascii_case("off") || raw == "0" || raw == "100" {
        return 0;
    }
    match raw.parse::<u8>() {
        Ok(v) if (50..100).contains(&v) => v,
        _ => 0,
    }
}

pub fn set_charge_mode(mode: &str) -> Result<(), String> {
    match mode {
        "auto" | "inhibit-charge" | "force-discharge" => {}
        _ => return Err(format!("不支持的充电模式: {mode}")),
    }
    write_state_file(CHARGE_MODE_FILE, mode)?;
    fs::write(CHARGE_BEHAVIOUR_NODE, format!("{mode}\n")).map_err(|e| e.to_string())?;
    Ok(())
}

pub fn set_charge_limit(limit: u8) -> Result<(), String> {
    let val = if limit == 0 || limit >= 100 {
        "off".to_owned()
    } else if limit < 50 {
        return Err("充电上限不能低于 50%".to_owned());
    } else {
        limit.to_string()
    };
    write_state_file(CHARGE_LIMIT_FILE, &val)?;
    let _ = write_state_file(CHARGE_MODE_FILE, "auto");
    evaluate_charge_guard();
    Ok(())
}

fn clear_stale_latch(path: &str, boot_id: &str) {
    let latched = read_trimmed(path);
    if !latched.is_empty() && !boot_id.is_empty() && latched != boot_id {
        let _ = fs::remove_file(path);
    }
}

fn is_external_power_online(tcpm_dir: &Option<PathBuf>, status: &str) -> bool {
    let wired = read_i64(Path::new(CHG_DIR).join("online"), 0) > 0;
    let wl = read_i64(Path::new(WIRELESS_DIR).join("online"), 0) > 0;
    let tcpm = tcpm_dir
        .as_ref()
        .map(|d| read_i64(d.join("online"), 0) > 0)
        .unwrap_or(false);
    wired || wl || tcpm || status.eq_ignore_ascii_case("Charging") || status.eq_ignore_ascii_case("Full")
}

pub fn evaluate_charge_guard() -> bool {
    let boot_id = read_trimmed(BOOT_ID_NODE);
    clear_stale_latch(CHARGE_BYPASS_LATCH, &boot_id);
    clear_stale_latch(CHARGE_LIMIT_LATCH, &boot_id);

    let tcpm_dir = find_tcpm_dir();
    let cap = read_i64(Path::new(BAT_DIR).join("capacity"), 0).clamp(0, 100) as u8;
    let status = read_trimmed(Path::new(BAT_DIR).join("status"));
    let online = is_external_power_online(&tcpm_dir, &status);

    let manual = read_trimmed(CHARGE_MODE_FILE);
    match manual.as_str() {
        "inhibit-charge" => {
            set_charge_behaviour("inhibit-charge");
            return online;
        }
        "force-discharge" => {
            set_charge_behaviour("force-discharge");
            return online;
        }
        _ => {}
    }

    let limit = read_saved_limit();
    if limit > 0 && limit < 100 {
        if Path::new(CHARGE_BYPASS_LATCH).exists() {
            let _ = fs::remove_file(CHARGE_BYPASS_LATCH);
        }
        let resume_thr = limit.saturating_sub(HYSTERESIS_PCT);
        if cap >= limit {
            set_charge_behaviour("inhibit-charge");
            let _ = write_state_file(CHARGE_LIMIT_LATCH, &boot_id);
        } else if cap <= resume_thr {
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
        if Path::new(CHARGE_LIMIT_LATCH).exists() {
            let _ = fs::remove_file(CHARGE_LIMIT_LATCH);
            set_charge_behaviour("auto");
        }
        let has_full = Path::new(CHARGE_BYPASS_LATCH).exists();
        if !online {
            if has_full && cap <= 95 {
                let _ = fs::remove_file(CHARGE_BYPASS_LATCH);
                set_charge_behaviour("auto");
            }
        } else if cap >= 100 || (status.eq_ignore_ascii_case("Full") && cap >= 95) {
            set_charge_behaviour("inhibit-charge");
            let _ = write_state_file(CHARGE_BYPASS_LATCH, &boot_id);
        } else if cap <= 95 && has_full {
            let _ = fs::remove_file(CHARGE_BYPASS_LATCH);
            set_charge_behaviour("auto");
        } else if !has_full {
            set_charge_behaviour("auto");
        }
    }

    online
}

pub fn collect_power_state() -> PowerState {
    let batt = Path::new(BAT_DIR);
    let capacity = read_i64(batt.join("capacity"), -1) as i32;
    let status = read_trimmed(batt.join("status"));
    let voltage_v = read_i64(batt.join("voltage_now"), 0) as f64 / 1_000_000.0;
    let current_ma = read_i64(batt.join("current_now"), 0) as f64 / 1_000.0;
    let power_w = voltage_v * (current_ma / 1_000.0);
    let temp_c = read_i64(batt.join("temp"), 0) as f64 / 10.0;
    let charge_mode = parse_charge_behaviour(&read_trimmed(CHARGE_BEHAVIOUR_NODE));
    let charge_limit = read_saved_limit();

    let pd_text = if let Some(tcpm) = find_tcpm_dir() {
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

    PowerState {
        capacity,
        status,
        voltage_v,
        current_ma,
        power_w,
        temp_c,
        charge_mode,
        charge_limit,
        pd_text,
        wireless_text,
    }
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
    addr.nl_pid = 0;
    addr.nl_groups = 1;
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

pub fn spawn_charge_guard(running: Arc<AtomicBool>) {
    let _ = thread::Builder::new()
        .name("charge-guard".to_owned())
        .spawn(move || {
            let uevent = open_uevent_socket();
            let mut buf = [0u8; 4096];
            while running.load(Ordering::Relaxed) {
                let online = evaluate_charge_guard();
                let timeout_ms: libc::c_int = if online { 3000 } else { 60_000 };
                if let Some(ref sock) = uevent {
                    let mut pfd = libc::pollfd {
                        fd: sock.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    let ready = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
                    if ready > 0 && (pfd.revents & libc::POLLIN) != 0 {
                        loop {
                            let n = unsafe {
                                libc::recv(
                                    sock.as_raw_fd(),
                                    buf.as_mut_ptr().cast::<libc::c_void>(),
                                    buf.len(),
                                    0,
                                )
                            };
                            if n <= 0 {
                                break;
                            }
                        }
                    }
                } else {
                    thread::sleep(Duration::from_millis(timeout_ms as u64));
                }
            }
        });
}
