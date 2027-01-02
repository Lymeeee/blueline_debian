use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use crate::power::read_i64;

const HAPTIC_BRIGHTNESS: &str = "/sys/class/leds/vibrator/brightness";
const HAPTIC_STATE: &str = "/sys/class/leds/vibrator/state";
const HAPTIC_DURATION: &str = "/sys/class/leds/vibrator/duration";
const HAPTIC_ACTIVATE: &str = "/sys/class/leds/vibrator/activate";

static HAPTIC_LOCK: Mutex<()> = Mutex::new(());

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

pub fn read_torch_level() -> u8 {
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

pub fn set_torch_level(level: u8) -> Result<(), String> {
    let leds = find_flash_leds();
    if leds.is_empty() {
        return Err("未检测到 PMI8998 闪光灯节点".to_owned());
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

/// Ensure ledtrig-transient defaults to active-high (state=1 -> restore LED_OFF on expiry)
/// and silence any stuck motor output at daemon startup.
pub fn init_haptics() {
    let _guard = HAPTIC_LOCK.lock().unwrap();
    if Path::new(HAPTIC_STATE).exists() {
        let _ = fs::write(HAPTIC_STATE, "1\n");
    }
    if Path::new(HAPTIC_ACTIVATE).exists() {
        let _ = fs::write(HAPTIC_ACTIVATE, "0\n");
    }
    if Path::new(HAPTIC_BRIGHTNESS).exists() {
        let _ = fs::write(HAPTIC_BRIGHTNESS, "0\n");
    }
}

fn pulse_once_locked(ms: u32) {
    let dur = ms.clamp(5, 120);
    // Linux ledtrig-transient starts with state=0 (inverted: turns OFF for duration, then
    // restores to LED_FULL forever!). We MUST write state=1 so it drives LED_FULL for
    // `duration` ms and automatically restores LED_OFF (0) when the kernel timer expires.
    if Path::new(HAPTIC_STATE).exists() && Path::new(HAPTIC_ACTIVATE).exists() {
        let _ = fs::write(HAPTIC_STATE, "1\n");
        let _ = fs::write(HAPTIC_DURATION, format!("{dur}\n"));
        let _ = fs::write(HAPTIC_ACTIVATE, "1\n");
        thread::sleep(Duration::from_millis((dur + 8) as u64));
    } else if Path::new(HAPTIC_BRIGHTNESS).exists() {
        let _ = fs::write(HAPTIC_BRIGHTNESS, "255\n");
        thread::sleep(Duration::from_millis(dur as u64));
        let _ = fs::write(HAPTIC_BRIGHTNESS, "0\n");
    }
}

pub fn play_haptic(pattern: &str) {
    let pat = pattern.to_owned();
    let _ = thread::Builder::new().name("haptic".to_owned()).spawn(move || {
        let Ok(_guard) = HAPTIC_LOCK.try_lock() else {
            return;
        };
        match pat.as_str() {
            "tick" => pulse_once_locked(10),
            "click" => pulse_once_locked(14),
            "double" => {
                pulse_once_locked(12);
                thread::sleep(Duration::from_millis(45));
                pulse_once_locked(14);
            }
            "heavy" => pulse_once_locked(26),
            other => {
                if let Ok(ms) = other.parse::<u32>() {
                    pulse_once_locked(ms);
                } else {
                    pulse_once_locked(14);
                }
            }
        }
    });
}
