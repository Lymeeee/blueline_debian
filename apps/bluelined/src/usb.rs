use std::fs;
use std::path::Path;
use std::process::Command;

use crate::power::{read_trimmed, write_state_file};
use crate::protocol::UsbState;

const USB_MODE_FILE: &str = "/var/lib/blueline/usb-mode";
const USB_ISO_FILE: &str = "/var/lib/blueline/usb-iso-selected";
const USB_GADGET_SCRIPT: &str = "/usr/local/sbin/blueline-usb-gadget.sh";

pub fn list_available_isos() -> Vec<String> {
    let mut out = Vec::new();
    let dirs = ["/home/debian/USB-ISO", "/var/lib/blueline"];
    for dir in dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let lower = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if lower.ends_with(".iso") || lower.ends_with(".img") {
                if let Some(s) = path.to_str() {
                    out.push(s.to_owned());
                }
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

pub fn read_usb_state() -> UsbState {
    let raw = read_trimmed(USB_MODE_FILE).to_ascii_lowercase();
    let mode = match raw.as_str() {
        "ncm" | "storage" | "hid" | "uvc" | "off" => raw,
        _ => "ncm".to_owned(),
    };
    let available_isos = list_available_isos();
    let saved_iso = read_trimmed(USB_ISO_FILE);
    let selected_iso = if !saved_iso.is_empty() && Path::new(&saved_iso).is_file() {
        Some(saved_iso)
    } else {
        available_isos.first().cloned()
    };

    UsbState {
        mode,
        selected_iso,
        available_isos,
    }
}

pub fn set_usb_mode(mode: &str, iso: Option<&str>) -> Result<(), String> {
    match mode {
        "ncm" | "storage" | "hid" | "uvc" | "off" => {}
        _ => return Err(format!("不支持的 USB 模式: {mode}")),
    }

    if let Some(iso_path) = iso {
        if !iso_path.is_empty() {
            if !Path::new(iso_path).is_file() {
                return Err(format!("镜像文件不存在: {iso_path}"));
            }
            let _ = write_state_file(USB_ISO_FILE, iso_path);
        }
    }

    let mut cmd = Command::new(USB_GADGET_SCRIPT);
    cmd.arg(mode);
    if mode == "storage" {
        if let Some(iso_path) = iso.filter(|s| !s.is_empty()) {
            cmd.arg(iso_path);
        } else {
            let saved = read_trimmed(USB_ISO_FILE);
            if !saved.is_empty() && Path::new(&saved).is_file() {
                cmd.arg(saved);
            }
        }
    }

    let out = cmd.output().map_err(|e| format!("执行 USB 脚本失败: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        if stderr.is_empty() {
            Err(format!("USB 脚本退出码 {}", out.status))
        } else {
            Err(stderr)
        }
    }
}
