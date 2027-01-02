use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::power::{read_trimmed, write_state_file};
use crate::protocol::GnssState;

const GNSS_STATE_FILE: &str = "/var/lib/blueline/gnss";
const NMEA_TCP_ADDR: &str = "127.0.0.1:2948";

pub struct GnssManager {
    state: Arc<Mutex<GnssState>>,
    stop_flag: Arc<AtomicBool>,
    worker: Mutex<Option<thread::JoinHandle<()>>>,
}

impl GnssManager {
    pub fn new() -> Self {
        let initial_on = matches!(
            read_trimmed(GNSS_STATE_FILE).to_ascii_lowercase().as_str(),
            "1" | "on" | "true" | "enabled"
        );
        let mgr = Self {
            state: Arc::new(Mutex::new(GnssState {
                enabled: initial_on,
                state: if initial_on { "searching" } else { "off" }.to_owned(),
                ..Default::default()
            })),
            stop_flag: Arc::new(AtomicBool::new(false)),
            worker: Mutex::new(None),
        };
        if initial_on {
            mgr.start_worker();
        }
        mgr
    }

    pub fn snapshot(&self) -> GnssState {
        self.state.lock().unwrap().clone()
    }

    pub fn set_enabled(&self, enabled: bool) -> Result<(), String> {
        write_state_file(GNSS_STATE_FILE, if enabled { "on" } else { "off" })?;
        if enabled {
            self.start_worker();
        } else {
            self.stop_worker();
        }
        Ok(())
    }

    pub fn shutdown(&self) {
        self.stop_worker();
    }

    fn start_worker(&self) {
        let mut guard = self.worker.lock().unwrap();
        if guard.is_some() {
            return;
        }
        self.stop_flag.store(false, Ordering::SeqCst);
        {
            let mut st = self.state.lock().unwrap();
            st.enabled = true;
            st.state = "searching".to_owned();
            st.error = None;
        }
        let state = Arc::clone(&self.state);
        let stop = Arc::clone(&self.stop_flag);
        let handle = thread::Builder::new()
            .name("gnss".to_owned())
            .spawn(move || gnss_loop(state, stop))
            .ok();
        *guard = handle;
    }

    fn stop_worker(&self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        // Kill any lingering qmicli --loc-follow-nmea and issue --loc-stop
        let _ = Command::new("pkill")
            .args(["-f", "qmicli.*--loc-follow-nmea"])
            .status();
        let _ = Command::new("qmicli")
            .args(["-d", "qrtr://0", "--loc-stop"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();

        if let Some(handle) = self.worker.lock().unwrap().take() {
            let _ = handle.join();
        }

        let mut st = self.state.lock().unwrap();
        *st = GnssState {
            enabled: false,
            state: "off".to_owned(),
            ..Default::default()
        };
    }
}

fn nmea_deg(val: &str, hemi: &str) -> Option<f64> {
    if val.is_empty() || hemi.is_empty() {
        return None;
    }
    let dot = val.find('.')?;
    if dot < 3 {
        return None;
    }
    let deg: f64 = val[..dot - 2].parse().ok()?;
    let min: f64 = val[dot - 2..].parse().ok()?;
    let mut res = deg + min / 60.0;
    if hemi == "S" || hemi == "W" {
        res = -res;
    }
    Some((res * 1_000_000.0).round() / 1_000_000.0)
}

fn parse_nmea_line(line: &str, st: &mut GnssState) {
    let body = line.split('*').next().unwrap_or("");
    let fields: Vec<&str> = body.split(',').collect();
    if fields.len() < 4 {
        return;
    }
    let sentence = fields[0];
    if sentence.ends_with("GGA") && fields.len() >= 10 {
        let fix_q: u32 = fields[6].parse().unwrap_or(0);
        let sats: u32 = fields[7].parse().unwrap_or(0);
        st.sats = sats;
        if fix_q > 0 {
            if let (Some(lat), Some(lon)) = (nmea_deg(fields[2], fields[3]), nmea_deg(fields[4], fields[5])) {
                st.lat = Some(lat);
                st.lon = Some(lon);
                st.alt = fields[9].parse::<f64>().ok();
                st.state = "fix".to_owned();
            }
        } else if st.state != "fix" {
            st.state = "searching".to_owned();
        }
    } else if sentence.ends_with("RMC") && fields.len() >= 7 {
        if fields[2] == "A" {
            if let (Some(lat), Some(lon)) = (nmea_deg(fields[3], fields[4]), nmea_deg(fields[5], fields[6])) {
                st.lat = Some(lat);
                st.lon = Some(lon);
                st.state = "fix".to_owned();
            }
        }
    } else if sentence.ends_with("GSV") && fields.len() >= 4 {
        if let Ok(vis) = fields[3].parse::<u32>() {
            if st.state != "fix" {
                st.sats = vis;
            }
        }
    }
}

fn gnss_loop(state: Arc<Mutex<GnssState>>, stop: Arc<AtomicBool>) {
    let clients: Arc<Mutex<Vec<TcpStream>>> = Arc::new(Mutex::new(Vec::new()));
    let listener = TcpListener::bind(NMEA_TCP_ADDR).ok();
    if let Some(ref l) = listener {
        let _ = l.set_nonblocking(true);
    }

    while !stop.load(Ordering::Relaxed) {
        let mut child: Child = match Command::new("qmicli")
            .args([
                "-d",
                "qrtr://0",
                "--loc-start",
                "--loc-follow-nmea",
                "--loc-timeout=0",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(c) => c,
            Err(e) => {
                {
                    let mut st = state.lock().unwrap();
                    st.state = "error".to_owned();
                    st.error = Some(format!("无法启动 qmicli: {e}"));
                }
                for _ in 0..30 {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    thread::sleep(Duration::from_millis(100));
                }
                continue;
            }
        };

        if let Some(stdout) = child.stdout.take() {
            let reader = BufReader::new(stdout);
            for line_res in reader.lines() {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                // Accept any pending NMEA TCP clients non-blockingly
                if let Some(ref l) = listener {
                    while let Ok((stream, _)) = l.accept() {
                        let _ = stream.set_nonblocking(true);
                        clients.lock().unwrap().push(stream);
                    }
                }
                let Ok(raw) = line_res else {
                    break;
                };
                let trimmed = raw.trim();
                let Some(idx) = trimmed.find('$') else {
                    continue;
                };
                let nmea = &trimmed[idx..];
                {
                    let mut st = state.lock().unwrap();
                    parse_nmea_line(nmea, &mut st);
                }
                let payload = format!("{nmea}\r\n");
                let mut list = clients.lock().unwrap();
                list.retain_mut(|s| s.write_all(payload.as_bytes()).is_ok());
            }
        }

        let _ = child.kill();
        let _ = child.wait();
        let _ = Command::new("qmicli")
            .args(["-d", "qrtr://0", "--loc-stop"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();

        if stop.load(Ordering::Relaxed) {
            break;
        }
        {
            let mut st = state.lock().unwrap();
            st.state = "retrying".to_owned();
        }
        for _ in 0..30 {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
}
