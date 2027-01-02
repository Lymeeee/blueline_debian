use std::fs;
use std::path::{Path, PathBuf};

use crate::protocol::SpectralSample;

fn find_vd6281() -> Option<PathBuf> {
    let entries = fs::read_dir("/sys/bus/iio/devices").ok()?;
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for dev in paths {
        let Ok(name) = fs::read_to_string(dev.join("name")) else {
            continue;
        };
        if name.trim() == "vd6281" {
            return Some(dev);
        }
    }
    None
}

fn read_f64(path: impl AsRef<Path>, default: f64) -> f64 {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| s.trim().parse::<f64>().ok())
        .unwrap_or(default)
}

fn read_u32(path: impl AsRef<Path>) -> Result<u32, String> {
    let s = fs::read_to_string(path.as_ref())
        .map_err(|e| format!("{}: {e}", path.as_ref().display()))?;
    s.trim()
        .parse::<u32>()
        .map_err(|e| format!("{}: {e}", path.as_ref().display()))
}

pub fn estimate_cct_kelvin(r: u32, g: u32, b: u32) -> Option<u32> {
    let total = (r as f64) + (g as f64) + (b as f64);
    if total < 300.0 {
        return None;
    }
    let rn = r as f64 / total;
    let gn = g as f64 / total;
    let bn = b as f64 / total;
    let x = 0.4124 * rn + 0.3576 * gn + 0.1805 * bn;
    let y = 0.2126 * rn + 0.7152 * gn + 0.0722 * bn;
    let z = 0.0193 * rn + 0.1192 * gn + 0.9505 * bn;
    let denom = x + y + z;
    if denom <= 1e-6 {
        return None;
    }
    let cx = x / denom;
    let cy = y / denom;
    if (0.1858 - cy).abs() < 1e-4 {
        return None;
    }
    let n = (cx - 0.3320) / (0.1858 - cy);
    let cct = 449.0 * n.powi(3) + 3525.0 * n.powi(2) + 6823.3 * n + 5520.33;
    if !(1500.0..=15000.0).contains(&cct) {
        return None;
    }
    Some(cct.round() as u32)
}

pub fn sample_spectral() -> SpectralSample {
    let Some(dev) = find_vd6281() else {
        return SpectralSample {
            present: false,
            error: Some("未检测到 ST VD6281 光谱传感器（iio:device）".to_owned()),
            ..Default::default()
        };
    };

    let red = match read_u32(dev.join("in_intensity_red_raw")) {
        Ok(v) => v,
        Err(e) => {
            return SpectralSample {
                present: true,
                error: Some(e),
                ..Default::default()
            };
        }
    };
    let green = read_u32(dev.join("in_intensity_green_raw")).unwrap_or(0);
    let blue = read_u32(dev.join("in_intensity_blue_raw")).unwrap_or(0);
    let uv = read_u32(dev.join("in_intensity_uv_raw")).unwrap_or(0);
    let ir = read_u32(dev.join("in_intensity_ir_raw")).unwrap_or(0);
    let clear = read_u32(dev.join("in_intensity_clear_raw")).unwrap_or(0);
    let gain = read_f64(dev.join("in_intensity_hardwaregain"), 10.0);
    let int_s = read_f64(dev.join("in_intensity_integration_time"), 0.08);
    let cct_k = estimate_cct_kelvin(red, green, blue);
    let ir_ratio = if clear > 0 {
        ((ir as f64 / clear as f64) * 1000.0).round() / 1000.0
    } else {
        0.0
    };

    SpectralSample {
        present: true,
        device: dev
            .file_name()
            .and_then(|s| s.to_str())
            .map(ToOwned::to_owned),
        red,
        green,
        blue,
        uv,
        ir,
        clear,
        gain: (gain * 100.0).round() / 100.0,
        integration_ms: (int_s * 10000.0).round() / 10.0,
        cct_k,
        ir_ratio,
        error: None,
    }
}
