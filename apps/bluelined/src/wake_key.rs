use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crate::power::{read_i64, read_trimmed};

const BL_BRIGHTNESS: &str = "/sys/class/backlight/ae94000.dsi.0/brightness";
const BL_POWER: &str = "/sys/class/backlight/ae94000.dsi.0/bl_power";

const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const SYN_REPORT: u16 = 0;
const KEY_POWER: u16 = 116;
const BUS_VIRTUAL: u16 = 0x06;

// Linux aarch64/generic uinput ioctl numbers (verified against <linux/uinput.h>)
const UI_DEV_CREATE: libc::c_ulong = 0x0000_5501;
const UI_DEV_DESTROY: libc::c_ulong = 0x0000_5502;
const UI_DEV_SETUP: libc::c_ulong = 0x405c_5503; // _IOW('U', 3, struct uinput_setup [92B])
const UI_SET_EVBIT: libc::c_ulong = 0x4004_5564; // _IOW('U', 100, int)
const UI_SET_KEYBIT: libc::c_ulong = 0x4004_5565; // _IOW('U', 101, int)

#[repr(C)]
struct InputId {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
}

#[repr(C)]
struct UinputSetup {
    id: InputId,
    name: [u8; 80],
    ff_effects_max: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct InputEvent {
    tv_sec: libc::time_t,
    tv_usec: libc::suseconds_t,
    type_: u16,
    code: u16,
    value: i32,
}

struct WakeKeyShared {
    in_sleep: AtomicBool,
    resume_pending: AtomicBool,
    pwrkey_woke: AtomicBool,
    pwrkey_seq: AtomicU64,
    wake_efd: OwnedFd,
}

pub struct WakeKeyBridge {
    shared: Arc<WakeKeyShared>,
}

impl WakeKeyBridge {
    pub fn spawn(running: Arc<AtomicBool>) -> Option<Arc<Self>> {
        let efd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        if efd < 0 {
            return None;
        }
        let shared = Arc::new(WakeKeyShared {
            in_sleep: AtomicBool::new(false),
            resume_pending: AtomicBool::new(false),
            pwrkey_woke: AtomicBool::new(false),
            pwrkey_seq: AtomicU64::new(0),
            wake_efd: unsafe { OwnedFd::from_raw_fd(efd) },
        });
        let bridge = Arc::new(Self {
            shared: Arc::clone(&shared),
        });
        let _ = thread::Builder::new()
            .name("wake-key".to_owned())
            .spawn(move || wake_key_loop(shared, running));
        Some(bridge)
    }

    pub fn on_prepare_for_sleep(&self, going_to_sleep: bool) {
        if going_to_sleep {
            self.shared.pwrkey_woke.store(false, Ordering::SeqCst);
            self.shared.resume_pending.store(false, Ordering::SeqCst);
            self.shared.in_sleep.store(true, Ordering::SeqCst);
        } else {
            // Keep in_sleep=true until wake_key_loop drains buffered pm8941_pwrkey events
            // so a KEY_POWER event queued right before PrepareForSleep(false) is never missed.
            self.shared.resume_pending.store(true, Ordering::SeqCst);
            self.notify_worker();
        }
    }

    pub fn shutdown(&self) {
        self.notify_worker();
    }

    fn notify_worker(&self) {
        let val: u64 = 1;
        unsafe {
            libc::write(
                self.shared.wake_efd.as_raw_fd(),
                (&val as *const u64).cast::<libc::c_void>(),
                std::mem::size_of::<u64>(),
            );
        }
    }
}

fn find_pwrkey_event_path() -> Option<String> {
    if let Ok(entries) = fs::read_dir("/sys/class/input") {
        for entry in entries.flatten() {
            let fname = entry.file_name();
            let Some(name_str) = fname.to_str() else {
                continue;
            };
            if !name_str.starts_with("event") {
                continue;
            }
            let dev_name = read_trimmed(&format!("/sys/class/input/{name_str}/device/name"));
            if dev_name == "pm8941_pwrkey" {
                let path = format!("/dev/input/{name_str}");
                if Path::new(&path).exists() {
                    return Some(path);
                }
            }
        }
    }
    if Path::new("/dev/input/event0").exists() {
        Some("/dev/input/event0".to_owned())
    } else {
        None
    }
}

fn open_uinput_power_key() -> Option<File> {
    let file = OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open("/dev/uinput")
        .ok()?;
    let fd = file.as_raw_fd();

    let ok = unsafe {
        libc::ioctl(fd, UI_SET_EVBIT, EV_KEY as libc::c_ulong) == 0
            && libc::ioctl(fd, UI_SET_KEYBIT, KEY_POWER as libc::c_ulong) == 0
    };
    if !ok {
        return None;
    }

    let mut setup = UinputSetup {
        id: InputId {
            bustype: BUS_VIRTUAL,
            vendor: 0x18d1,
            product: 0x4ee0,
            version: 1,
        },
        name: [0u8; 80],
        ff_effects_max: 0,
    };
    let label = b"blueline-wake-key";
    setup.name[..label.len()].copy_from_slice(label);

    let created = unsafe {
        libc::ioctl(fd, UI_DEV_SETUP, &setup as *const UinputSetup) == 0
            && libc::ioctl(fd, UI_DEV_CREATE) == 0
    };
    if !created {
        return None;
    }
    Some(file)
}

fn emit_uinput_event(uinput: &mut File, type_: u16, code: u16, value: i32) {
    let ev = InputEvent {
        tv_sec: 0,
        tv_usec: 0,
        type_,
        code,
        value,
    };
    let bytes = unsafe {
        std::slice::from_raw_parts(
            (&ev as *const InputEvent).cast::<u8>(),
            std::mem::size_of::<InputEvent>(),
        )
    };
    let _ = uinput.write_all(bytes);
}

fn emit_power_key_tap(uinput: &mut File) {
    emit_uinput_event(uinput, EV_KEY, KEY_POWER, 1);
    emit_uinput_event(uinput, EV_SYN, SYN_REPORT, 0);
    thread::sleep(Duration::from_millis(30));
    emit_uinput_event(uinput, EV_KEY, KEY_POWER, 0);
    emit_uinput_event(uinput, EV_SYN, SYN_REPORT, 0);
}

fn is_display_off() -> bool {
    if let Ok(entries) = fs::read_dir("/sys/class/drm") {
        for entry in entries.flatten() {
            let fname = entry.file_name();
            let Some(name_str) = fname.to_str() else {
                continue;
            };
            if name_str.contains("DSI") {
                let dpms = read_trimmed(&format!("/sys/class/drm/{name_str}/dpms"));
                if !dpms.is_empty() {
                    return !dpms.eq_ignore_ascii_case("On");
                }
                let enabled = read_trimmed(&format!("/sys/class/drm/{name_str}/enabled"));
                if !enabled.is_empty() {
                    return !enabled.eq_ignore_ascii_case("enabled");
                }
            }
        }
    }
    read_i64(BL_POWER, 0) != 0 || read_i64(BL_BRIGHTNESS, 0) == 0
}

fn drain_pwrkey_events(fd: i32, shared: &WakeKeyShared) {
    let mut ev = InputEvent {
        tv_sec: 0,
        tv_usec: 0,
        type_: 0,
        code: 0,
        value: 0,
    };
    let ev_sz = std::mem::size_of::<InputEvent>();
    loop {
        let n = unsafe { libc::read(fd, (&mut ev as *mut InputEvent).cast::<libc::c_void>(), ev_sz) };
        if n != ev_sz as isize {
            break;
        }
        if ev.type_ == EV_KEY && ev.code == KEY_POWER {
            shared.pwrkey_seq.fetch_add(1, Ordering::SeqCst);
            if shared.in_sleep.load(Ordering::SeqCst) {
                shared.pwrkey_woke.store(true, Ordering::SeqCst);
            }
        }
    }
}

fn drain_eventfd(fd: i32) {
    let mut v: u64 = 0;
    unsafe {
        libc::read(
            fd,
            (&mut v as *mut u64).cast::<libc::c_void>(),
            std::mem::size_of::<u64>(),
        );
    }
}

fn wake_key_loop(shared: Arc<WakeKeyShared>, running: Arc<AtomicBool>) {
    let Some(pwrkey_path) = find_pwrkey_event_path() else {
        return;
    };
    let Ok(pwrkey_file) = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(&pwrkey_path)
    else {
        return;
    };
    let Some(mut uinput) = open_uinput_power_key() else {
        return;
    };

    let pwrkey_fd = pwrkey_file.as_raw_fd();
    let wake_fd = shared.wake_efd.as_raw_fd();

    while running.load(Ordering::Relaxed) {
        let mut pfds = [
            libc::pollfd {
                fd: pwrkey_fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: wake_fd,
                events: libc::POLLIN,
                revents: 0,
            },
        ];

        let ready = unsafe { libc::poll(pfds.as_mut_ptr(), 2, -1) };
        if ready < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break;
        }

        // Always drain pm8941_pwrkey FIRST before clearing in_sleep on resume_pending
        if (pfds[0].revents & libc::POLLIN) != 0 {
            drain_pwrkey_events(pwrkey_fd, &shared);
        }

        if (pfds[1].revents & libc::POLLIN) != 0 {
            drain_eventfd(wake_fd);
            if !running.load(Ordering::Relaxed) {
                break;
            }
            if shared.resume_pending.swap(false, Ordering::SeqCst) {
                drain_pwrkey_events(pwrkey_fd, &shared);
                shared.in_sleep.store(false, Ordering::SeqCst);

                if shared.pwrkey_woke.swap(false, Ordering::SeqCst) {
                    let seq_at_resume = shared.pwrkey_seq.load(Ordering::SeqCst);
                    thread::sleep(Duration::from_millis(180));
                    if !running.load(Ordering::Relaxed) {
                        break;
                    }
                    drain_pwrkey_events(pwrkey_fd, &shared);
                    if shared.pwrkey_seq.load(Ordering::SeqCst) == seq_at_resume && is_display_off()
                    {
                        emit_power_key_tap(&mut uinput);
                    }
                }
            }
        }
    }

    unsafe {
        libc::ioctl(uinput.as_raw_fd(), UI_DEV_DESTROY);
    }
}
