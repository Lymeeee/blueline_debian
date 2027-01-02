use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::protocol::ActiveEdgeState;

const ENABLED_DIR: &str = "/usr/share/qcom/sensors";
const DISABLED_DIR: &str = "/usr/share/qcom/sensors.disabled";

fn matches_active_edge(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("max11261") || lower.contains("elmyra") || lower.contains("squeeze")
}

fn find_in(dir: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.file_name()
            .and_then(|s| s.to_str())
            .is_some_and(matches_active_edge)
        {
            out.push(p);
        }
    }
    out.sort();
    out
}

pub fn read_active_edge_state() -> ActiveEdgeState {
    let en = find_in(ENABLED_DIR);
    let dis = find_in(DISABLED_DIR);
    let enabled = !en.is_empty();
    let available = enabled || !dis.is_empty();
    let files = if enabled { en } else { dis }
        .into_iter()
        .filter_map(|p| p.file_name().and_then(|s| s.to_str()).map(ToOwned::to_owned))
        .collect();
    ActiveEdgeState {
        enabled,
        available,
        files,
    }
}

pub fn set_active_edge(enable: bool) -> Result<(), String> {
    let (src_dir, dst_dir) = if enable {
        (DISABLED_DIR, ENABLED_DIR)
    } else {
        (ENABLED_DIR, DISABLED_DIR)
    };
    let files = find_in(src_dir);
    if files.is_empty() {
        let cur = read_active_edge_state();
        if !cur.available {
            return Err("未在 /usr/share/qcom/sensors* 找到 max11261/elmyra 配置".to_owned());
        }
        return Ok(());
    }
    fs::create_dir_all(dst_dir).map_err(|e| format!("创建目录失败: {e}"))?;
    for src in files {
        if let Some(name) = src.file_name() {
            let dst = Path::new(dst_dir).join(name);
            fs::rename(&src, &dst).map_err(|e| format!("移动配置失败: {e}"))?;
        }
    }
    let _ = Command::new("systemctl")
        .args(["try-restart", "iio-sensor-proxy.service"])
        .status();
    Ok(())
}
