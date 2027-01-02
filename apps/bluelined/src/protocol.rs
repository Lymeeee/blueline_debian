use serde::{Deserialize, Serialize};

pub const SOCKET_PATH: &str = "/run/bluelined.sock";
pub const STATE_DIR: &str = "/var/lib/blueline";

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Request {
    State,
    SetChargeMode { mode: String },
    SetChargeLimit { limit: u8 },
    SetAutoBrightness { enabled: bool },
    SetTorch { level: u8 },
    Haptic { pattern: String },
    SetUsbMode { mode: String, iso: Option<String> },
    SetGnss { enabled: bool },
    SetNfc { enabled: bool },
    ClearNfcHistory,
    SaveNfcCard {
        name: Option<String>,
        uid: String,
        protocol: String,
        card_type: String,
        atqa: Option<String>,
        sak: Option<String>,
    },
    DeleteNfcCard { id: String },
    StartNfcEmulate {
        uid: String,
        sak: Option<String>,
        atqa: Option<String>,
        label: Option<String>,
    },
    StopNfcEmulate,
    ReadMifareSectors,
    ClearMifareDump,
    QueryTitanM,
    SampleSpectral,
    SetActiveEdge { enabled: bool },
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Response {
    pub ok: bool,
    pub message: Option<String>,
    pub state: Option<DaemonState>,
}

impl Response {
    pub fn ok_state(state: DaemonState, message: Option<String>) -> Self {
        Self {
            ok: true,
            message,
            state: Some(state),
        }
    }

    pub fn err(msg: impl Into<String>) -> Self {
        Self {
            ok: false,
            message: Some(msg.into()),
            state: None,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct DaemonState {
    pub power: PowerState,
    pub auto_brightness: bool,
    pub torch_level: u8,
    pub usb: UsbState,
    pub gnss: GnssState,
    pub nfc: NfcState,
    pub titanm: Option<TitanMInfo>,
    pub spectral: Option<SpectralSample>,
    pub active_edge: ActiveEdgeState,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct PowerState {
    pub capacity: i32,
    pub status: String,
    pub voltage_v: f64,
    pub current_ma: f64,
    pub power_w: f64,
    pub temp_c: f64,
    pub charge_mode: String,
    pub charge_limit: u8,
    pub pd_text: String,
    pub wireless_text: String,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct UsbState {
    pub mode: String,
    pub selected_iso: Option<String>,
    pub available_isos: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct GnssState {
    pub enabled: bool,
    pub state: String,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    pub alt: Option<f64>,
    pub sats: u32,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct NfcTag {
    pub uid: String,
    pub protocol: String,
    pub card_type: String,
    pub atqa: Option<String>,
    pub sak: Option<String>,
    pub seen_at: u64,
    pub emulatable: bool,
    pub emulate_note: String,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct SavedNfcCard {
    pub id: String,
    pub name: String,
    pub uid: String,
    pub protocol: String,
    pub card_type: String,
    pub atqa: Option<String>,
    pub sak: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct MfcSector {
    pub sector: u8,
    pub unlocked: bool,
    pub key_type: Option<String>,
    pub key_hex: Option<String>,
    pub blocks: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct MfcDump {
    pub uid: String,
    pub card_type: String,
    pub total_sectors: u8,
    pub unlocked_sectors: u8,
    pub sectors: Vec<MfcSector>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct NfcState {
    pub enabled: bool,
    pub state: String,
    pub device: Option<String>,
    pub card_count: u32,
    pub last_tag: Option<NfcTag>,
    pub history: Vec<NfcTag>,
    pub emulating: bool,
    pub emulated_uid: Option<String>,
    pub emulated_label: Option<String>,
    pub wallet: Vec<SavedNfcCard>,
    pub reading_mfc: bool,
    pub mfc_dump: Option<MfcDump>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct TitanMInfo {
    pub present: bool,
    pub version: Option<String>,
    pub device_id: Option<String>,
    pub board_type: Option<String>,
    pub board_flag: Option<String>,
    pub cycles_since_boot: Option<u32>,
    pub hard_reset_count: Option<u64>,
    pub uptime_s: Option<f64>,
    pub wake_count: Option<u64>,
    pub deep_sleep_count: Option<u64>,
    pub deep_sleep_s: Option<f64>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct SpectralSample {
    pub present: bool,
    pub device: Option<String>,
    pub red: u32,
    pub green: u32,
    pub blue: u32,
    pub uv: u32,
    pub ir: u32,
    pub clear: u32,
    pub gain: f64,
    pub integration_ms: f64,
    pub cct_k: Option<u32>,
    pub ir_ratio: f64,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ActiveEdgeState {
    pub enabled: bool,
    pub available: bool,
    pub files: Vec<String>,
}
