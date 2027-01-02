use std::collections::HashMap;
use std::fs;
use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::power::{read_trimmed, write_state_file};
use crate::protocol::{NfcState, NfcTag, SavedNfcCard};
use crate::torch_haptic::play_haptic;

const NFC_STATE_FILE: &str = "/var/lib/blueline/nfc";
const NFC_WALLET_FILE: &str = "/var/lib/blueline/nfc-wallet.json";
const MAX_HISTORY: usize = 20;

const SOL_NETLINK: libc::c_int = 270;
const NETLINK_ADD_MEMBERSHIP: libc::c_int = 1;

const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
const NLM_F_REQUEST: u16 = 0x01;
const NLM_F_ACK: u16 = 0x04;
const NLM_F_DUMP: u16 = 0x300;

const GENL_ID_CTRL: u16 = 0x10;
const CTRL_CMD_GETFAMILY: u8 = 3;
const CTRL_ATTR_FAMILY_ID: u16 = 1;
const CTRL_ATTR_FAMILY_NAME: u16 = 2;
const CTRL_ATTR_MCAST_GROUPS: u16 = 7;
const CTRL_ATTR_MCAST_GRP_NAME: u16 = 1;
const CTRL_ATTR_MCAST_GRP_ID: u16 = 2;

const NFC_GENL_VERSION: u8 = 1;

const NFC_CMD_GET_DEVICE: u8 = 1;
const NFC_CMD_DEV_UP: u8 = 2;
const NFC_CMD_DEV_DOWN: u8 = 3;
const NFC_CMD_START_POLL: u8 = 6;
const NFC_CMD_STOP_POLL: u8 = 7;
const NFC_CMD_GET_TARGET: u8 = 8;
const NFC_EVENT_TARGETS_FOUND: u8 = 9;

const NFC_ATTR_DEVICE_INDEX: u16 = 1;
const NFC_ATTR_DEVICE_NAME: u16 = 2;
const NFC_ATTR_PROTOCOLS: u16 = 3;
const NFC_ATTR_TARGET_SENS_RES: u16 = 5;
const NFC_ATTR_TARGET_SEL_RES: u16 = 6;
const NFC_ATTR_TARGET_NFCID1: u16 = 7;
const NFC_ATTR_TARGET_SENSB_RES: u16 = 8;
const NFC_ATTR_TARGET_SENSF_RES: u16 = 9;
const NFC_ATTR_IM_PROTOCOLS: u16 = 13;
const NFC_ATTR_TARGET_ISO15693_UID: u16 = 27;

const NFC_PROTO_JEWEL_MASK: u32 = 1 << 1;
const NFC_PROTO_MIFARE_MASK: u32 = 1 << 2;
const NFC_PROTO_FELICA_MASK: u32 = 1 << 3;
const NFC_PROTO_ISO14443_MASK: u32 = 1 << 4;
const NFC_PROTO_NFC_DEP_MASK: u32 = 1 << 5;
const NFC_PROTO_ISO14443_B_MASK: u32 = 1 << 6;
const NFC_PROTO_ISO15693_MASK: u32 = 1 << 7;

const POLL_PROTOCOLS: u32 = NFC_PROTO_ISO14443_MASK
    | NFC_PROTO_MIFARE_MASK
    | NFC_PROTO_FELICA_MASK
    | NFC_PROTO_ISO14443_B_MASK
    | NFC_PROTO_ISO15693_MASK
    | NFC_PROTO_JEWEL_MASK;

fn load_wallet() -> Vec<SavedNfcCard> {
    let raw = read_trimmed(NFC_WALLET_FILE);
    if raw.is_empty() {
        return Vec::new();
    }
    serde_json::from_str::<Vec<SavedNfcCard>>(&raw).unwrap_or_default()
}

fn persist_wallet(wallet: &[SavedNfcCard]) -> Result<(), String> {
    let json = serde_json::to_string_pretty(wallet).map_err(|e| e.to_string())?;
    write_state_file(NFC_WALLET_FILE, &json)
}

fn card_emulation_sysfs_path(dev_name: &str) -> String {
    format!("/sys/class/nfc/{dev_name}/card_emulation")
}

fn parse_uid_byte_len(uid: &str) -> Option<usize> {
    let hex_only: String = uid
        .chars()
        .filter(|c| *c != ':' && *c != '-' && !c.is_whitespace())
        .collect();
    if hex_only.is_empty() || hex_only.len() % 2 != 0 || !hex_only.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    Some(hex_only.len() / 2)
}

fn assess_emulability(proto_mask: u32, uid: &str, sak: Option<u8>) -> (bool, String) {
    if (proto_mask & NFC_PROTO_FELICA_MASK) != 0 {
        return (false, "FeliCa 卡片协议不支持模拟".to_owned());
    }
    if (proto_mask & NFC_PROTO_ISO14443_B_MASK) != 0 {
        return (false, "ISO14443-B（二代证/加密门禁）不支持模拟".to_owned());
    }
    if (proto_mask & NFC_PROTO_ISO15693_MASK) != 0 {
        return (false, "ISO15693 远距标签不支持模拟".to_owned());
    }
    if (proto_mask & NFC_PROTO_JEWEL_MASK) != 0 {
        return (false, "Topaz/Jewel 标签不支持模拟".to_owned());
    }
    let is_nfca = (proto_mask & (NFC_PROTO_ISO14443_MASK | NFC_PROTO_MIFARE_MASK)) != 0;
    if !is_nfca {
        return (false, "当前协议不支持卡模拟".to_owned());
    }
    let Some(ulen) = parse_uid_byte_len(uid) else {
        return (false, "UID 格式无效，无法模拟".to_owned());
    };
    if ulen != 4 && ulen != 7 && ulen != 10 {
        return (false, format!("{ulen} 字节 UID 不符合 ISO14443-A 模拟规范"));
    }
    let note = match sak {
        Some(0x08 | 0x09 | 0x18 | 0x88) => {
            "支持未加密 UID 门禁模拟（若读卡器校验加密扇区密钥则无法刷开）".to_owned()
        }
        Some(0x20 | 0x28 | 0x38) => {
            "支持未加密 UID 门禁模拟（银行卡/加密交通卡密钥受保护不可复制）".to_owned()
        }
        _ => "支持 ISO14443-A UID 模拟".to_owned(),
    };
    (true, note)
}

pub struct NfcManager {
    state: Arc<Mutex<NfcState>>,
    stop_flag: Arc<AtomicBool>,
    worker: Mutex<Option<thread::JoinHandle<()>>>,
}

impl NfcManager {
    pub fn new() -> Self {
        let initial_on = matches!(
            read_trimmed(NFC_STATE_FILE).to_ascii_lowercase().as_str(),
            "1" | "on" | "true" | "enabled"
        );
        let wallet = load_wallet();
        let mgr = Self {
            state: Arc::new(Mutex::new(NfcState {
                enabled: initial_on,
                state: if initial_on { "starting" } else { "off" }.to_owned(),
                wallet,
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

    pub fn snapshot(&self) -> NfcState {
        self.state.lock().unwrap().clone()
    }

    pub fn set_enabled(&self, enabled: bool) -> Result<(), String> {
        if self.state.lock().unwrap().emulating {
            self.stop_emulate();
        }
        write_state_file(NFC_STATE_FILE, if enabled { "on" } else { "off" })?;
        if enabled {
            self.start_worker();
        } else {
            self.stop_worker();
        }
        Ok(())
    }

    pub fn save_card(
        &self,
        name: Option<String>,
        uid: String,
        protocol: String,
        card_type: String,
        atqa: Option<String>,
        sak: Option<String>,
    ) -> Result<String, String> {
        let Some(ulen) = parse_uid_byte_len(&uid) else {
            return Err("无效的 UID".to_owned());
        };
        if ulen != 4 && ulen != 7 && ulen != 10 {
            return Err("仅支持保存 4/7/10 字节 ISO14443-A 卡片".to_owned());
        }
        let mut st = self.state.lock().unwrap();
        if st.wallet.iter().any(|c| c.uid.eq_ignore_ascii_case(&uid)) {
            return Ok("该卡片已在卡包中".to_owned());
        }
        let idx = st.wallet.len() + 1;
        let card_name = name
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("门禁卡 {idx}"));
        let id = format!(
            "card-{}-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0),
            idx
        );
        st.wallet.insert(
            0,
            SavedNfcCard {
                id,
                name: card_name.clone(),
                uid,
                protocol,
                card_type,
                atqa,
                sak,
            },
        );
        persist_wallet(&st.wallet)?;
        Ok(format!("已保存到卡包：{card_name}"))
    }

    pub fn delete_card(&self, id: &str) -> Result<(), String> {
        let mut st = self.state.lock().unwrap();
        let before = st.wallet.len();
        st.wallet.retain(|c| c.id != id);
        if st.wallet.len() == before {
            return Err("卡包中未找到该卡片".to_owned());
        }
        persist_wallet(&st.wallet)
    }

    pub fn start_emulate(
        &self,
        uid: String,
        sak: Option<String>,
        atqa: Option<String>,
        label: Option<String>,
    ) -> Result<(), String> {
        let Some(ulen) = parse_uid_byte_len(&uid) else {
            return Err("UID 格式无效".to_owned());
        };
        if ulen != 4 && ulen != 7 && ulen != 10 {
            return Err("仅支持模拟 4/7/10 字节 ISO14443-A UID".to_owned());
        }

        // Stop reader polling if active
        self.stop_worker();
        let _ = write_state_file(NFC_STATE_FILE, "off");

        ensure_modules();
        let mut nl = NfcNetlink::connect()?;
        let devs = nl.get_devices()?;
        let Some((dev_idx, dev_name, _)) = devs.into_iter().next() else {
            return Err("未检测到 NXP PN557 NFC 适配器".to_owned());
        };

        let sysfs = card_emulation_sysfs_path(&dev_name);
        if !Path::new(&sysfs).exists() {
            return Err("当前内核未启用 PN557 卡模拟接口（请先完成本次内核 OTA 重启）".to_owned());
        }

        nl.dev_up(dev_idx)?;

        let sak_s = sak.unwrap_or_else(|| "20".to_owned());
        let default_atqa = match ulen {
            7 => "0044",
            10 => "0084",
            _ => "0004",
        };
        let atqa_s = atqa.unwrap_or_else(|| default_atqa.to_owned());
        let cmd_str = format!("{uid} {sak_s} {atqa_s}\n");

        if let Err(e) = fs::write(&sysfs, cmd_str.as_bytes()) {
            nl.dev_down(dev_idx);
            return Err(format!("启动 PN557 卡模拟失败: {e}"));
        }

        play_haptic("double");
        let mut st = self.state.lock().unwrap();
        st.enabled = false;
        st.emulating = true;
        st.state = "emulating".to_owned();
        st.device = Some(dev_name);
        st.emulated_uid = Some(uid);
        st.emulated_label = label;
        st.error = None;
        Ok(())
    }

    pub fn stop_emulate(&self) {
        let dev_name = self
            .state
            .lock()
            .unwrap()
            .device
            .clone()
            .unwrap_or_else(|| "nfc0".to_owned());
        let sysfs = card_emulation_sysfs_path(&dev_name);
        if Path::new(&sysfs).exists() {
            let _ = fs::write(&sysfs, "off\n");
        }
        if let Ok(mut nl) = NfcNetlink::connect() {
            if let Ok(devs) = nl.get_devices() {
                if let Some((dev_idx, _, _)) = devs.first() {
                    nl.dev_down(*dev_idx);
                }
            }
        }
        let mut st = self.state.lock().unwrap();
        st.emulating = false;
        st.emulated_uid = None;
        st.emulated_label = None;
        if !st.enabled {
            st.state = "off".to_owned();
        }
        st.error = None;
    }

    pub fn clear_history(&self) {
        let mut st = self.state.lock().unwrap();
        st.history.clear();
        st.last_tag = None;
        st.card_count = 0;
        if st.enabled && st.state == "tag" {
            st.state = "polling".to_owned();
        }
    }

    pub fn shutdown(&self) {
        if self.state.lock().unwrap().emulating {
            self.stop_emulate();
        }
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
            st.state = "starting".to_owned();
            st.error = None;
        }
        let state = Arc::clone(&self.state);
        let stop = Arc::clone(&self.stop_flag);
        *guard = thread::Builder::new()
            .name("nfc".to_owned())
            .spawn(move || nfc_loop(state, stop))
            .ok();
    }

    fn stop_worker(&self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(handle) = self.worker.lock().unwrap().take() {
            let _ = handle.join();
        }
        let mut st = self.state.lock().unwrap();
        st.enabled = false;
        st.state = "off".to_owned();
        st.error = None;
    }
}

fn pack_nla(attr_type: u16, payload: &[u8]) -> Vec<u8> {
    let nla_len = 4 + payload.len();
    let pad = (4 - (nla_len % 4)) % 4;
    let mut out = Vec::with_capacity(nla_len + pad);
    out.extend_from_slice(&(nla_len as u16).to_le_bytes());
    out.extend_from_slice(&attr_type.to_le_bytes());
    out.extend_from_slice(payload);
    out.resize(nla_len + pad, 0);
    out
}

fn parse_nlas(buf: &[u8]) -> HashMap<u16, Vec<u8>> {
    let mut map = HashMap::new();
    let mut off = 0usize;
    while off + 4 <= buf.len() {
        let nla_len = u16::from_le_bytes(buf[off..off + 2].try_into().unwrap()) as usize;
        let nla_type = u16::from_le_bytes(buf[off + 2..off + 4].try_into().unwrap()) & 0x3FFF;
        if nla_len < 4 || off + nla_len > buf.len() {
            break;
        }
        map.insert(nla_type, buf[off + 4..off + nla_len].to_vec());
        off += (nla_len + 3) & !3;
    }
    map
}

fn open_genl_socket(timeout_ms: Option<i64>) -> Result<(OwnedFd, u32), String> {
    let fd = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_RAW | libc::SOCK_CLOEXEC,
            libc::NETLINK_GENERIC,
        )
    };
    if fd < 0 {
        return Err(format!("创建 Netlink socket 失败: {}", std::io::Error::last_os_error()));
    }
    let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    addr.nl_family = libc::AF_NETLINK as libc::sa_family_t;
    addr.nl_pid = 0;
    addr.nl_groups = 0;
    let rc = unsafe {
        libc::bind(
            fd,
            (&addr as *const libc::sockaddr_nl).cast::<libc::sockaddr>(),
            std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
        )
    };
    if rc < 0 {
        let err = std::io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(format!("绑定 Netlink socket 失败: {err}"));
    }

    let mut bound: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    let mut slen = std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t;
    unsafe {
        libc::getsockname(
            fd,
            (&mut bound as *mut libc::sockaddr_nl).cast::<libc::sockaddr>(),
            &mut slen,
        );
    }

    if let Some(ms) = timeout_ms {
        let tv = libc::timeval {
            tv_sec: ms / 1000,
            tv_usec: (ms % 1000) * 1000,
        };
        unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_RCVTIMEO,
                (&tv as *const libc::timeval).cast::<libc::c_void>(),
                std::mem::size_of::<libc::timeval>() as libc::socklen_t,
            );
        }
    }

    Ok((unsafe { OwnedFd::from_raw_fd(fd) }, bound.nl_pid))
}

struct NfcNetlink {
    cmd_sock: OwnedFd,
    evt_sock: OwnedFd,
    pid: u32,
    seq: u32,
    family_id: u16,
}

impl NfcNetlink {
    fn connect() -> Result<Self, String> {
        let (cmd_sock, pid) = open_genl_socket(Some(3000))?;
        let (evt_sock, _) = open_genl_socket(None)?;
        let mut nl = Self {
            cmd_sock,
            evt_sock,
            pid,
            seq: 0,
            family_id: 0,
        };
        let (fam_id, evt_grp) = nl.resolve_family()?;
        nl.family_id = fam_id;
        if let Some(gid) = evt_grp {
            let gid_val: u32 = gid;
            let rc = unsafe {
                libc::setsockopt(
                    nl.evt_sock.as_raw_fd(),
                    SOL_NETLINK,
                    NETLINK_ADD_MEMBERSHIP,
                    (&gid_val as *const u32).cast::<libc::c_void>(),
                    std::mem::size_of::<u32>() as libc::socklen_t,
                )
            };
            if rc < 0 {
                return Err(format!(
                    "订阅 NFC Netlink 事件组失败: {}",
                    std::io::Error::last_os_error()
                ));
            }
        }
        Ok(nl)
    }

    fn send_and_recv(
        &mut self,
        msg_type: u16,
        flags: u16,
        genl_cmd: u8,
        version: u8,
        attrs: &[u8],
    ) -> Result<Vec<(u8, HashMap<u16, Vec<u8>>)>, i32> {
        self.seq = self.seq.wrapping_add(1).max(1);
        let seq = self.seq;
        let total_len = (16 + 4 + attrs.len()) as u32;
        let mut pkt = Vec::with_capacity(total_len as usize);
        pkt.extend_from_slice(&total_len.to_le_bytes());
        pkt.extend_from_slice(&msg_type.to_le_bytes());
        pkt.extend_from_slice(&flags.to_le_bytes());
        pkt.extend_from_slice(&seq.to_le_bytes());
        pkt.extend_from_slice(&self.pid.to_le_bytes());
        pkt.push(genl_cmd);
        pkt.push(version);
        pkt.extend_from_slice(&0u16.to_le_bytes());
        pkt.extend_from_slice(attrs);

        let sent = unsafe {
            libc::send(
                self.cmd_sock.as_raw_fd(),
                pkt.as_ptr().cast::<libc::c_void>(),
                pkt.len(),
                0,
            )
        };
        if sent < 0 {
            return Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO));
        }

        let mut replies = Vec::new();
        let is_dump = (flags & NLM_F_DUMP) == NLM_F_DUMP;
        let mut buf = vec![0u8; 16384];
        loop {
            let n = unsafe {
                libc::recv(
                    self.cmd_sock.as_raw_fd(),
                    buf.as_mut_ptr().cast::<libc::c_void>(),
                    buf.len(),
                    0,
                )
            };
            if n <= 0 {
                return Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO));
            }
            let data = &buf[..n as usize];
            let mut off = 0usize;
            while off + 16 <= data.len() {
                let nl_len = u32::from_le_bytes(data[off..off + 4].try_into().unwrap()) as usize;
                let nl_type = u16::from_le_bytes(data[off + 4..off + 6].try_into().unwrap());
                let nl_seq = u32::from_le_bytes(data[off + 8..off + 12].try_into().unwrap());
                if nl_len < 16 || off + nl_len > data.len() {
                    break;
                }
                let msg = &data[off + 16..off + nl_len];
                off += (nl_len + 3) & !3;
                if nl_seq != seq {
                    continue;
                }
                if nl_type == NLMSG_ERROR && msg.len() >= 4 {
                    let err = i32::from_le_bytes(msg[0..4].try_into().unwrap());
                    if err == 0 {
                        return Ok(replies);
                    }
                    return Err(-err);
                }
                if nl_type == NLMSG_DONE {
                    return Ok(replies);
                }
                if msg.len() >= 4 {
                    replies.push((msg[0], parse_nlas(&msg[4..])));
                    if !is_dump && (flags & NLM_F_ACK) == 0 {
                        return Ok(replies);
                    }
                }
            }
        }
    }

    fn resolve_family(&mut self) -> Result<(u16, Option<u32>), String> {
        let attrs = pack_nla(CTRL_ATTR_FAMILY_NAME, b"nfc\0");
        let replies = self
            .send_and_recv(GENL_ID_CTRL, NLM_F_REQUEST, CTRL_CMD_GETFAMILY, 1, &attrs)
            .map_err(|e| format!("未找到 Linux NFC Generic Netlink 族 (errno {e})"))?;
        let Some((_, r)) = replies.first() else {
            return Err("未找到 Linux NFC Generic Netlink 族".to_owned());
        };
        let fam_id = r
            .get(&CTRL_ATTR_FAMILY_ID)
            .filter(|v| v.len() >= 2)
            .map(|v| u16::from_le_bytes(v[0..2].try_into().unwrap()))
            .ok_or_else(|| "NFC Netlink family ID 缺失".to_owned())?;

        let mut evt_gid = None;
        if let Some(mcast) = r.get(&CTRL_ATTR_MCAST_GROUPS) {
            for gblob in parse_nlas(mcast).values() {
                let ga = parse_nlas(gblob);
                let gname = ga
                    .get(&CTRL_ATTR_MCAST_GRP_NAME)
                    .map(|v| {
                        let end = v.iter().position(|&b| b == 0).unwrap_or(v.len());
                        &v[..end]
                    })
                    .unwrap_or(&[]);
                if gname == b"events" {
                    if let Some(idb) = ga.get(&CTRL_ATTR_MCAST_GRP_ID).filter(|v| v.len() >= 4) {
                        evt_gid = Some(u32::from_le_bytes(idb[0..4].try_into().unwrap()));
                    }
                }
            }
        }
        Ok((fam_id, evt_gid))
    }

    fn get_devices(&mut self) -> Result<Vec<(u32, String, u32)>, String> {
        let replies = self
            .send_and_recv(
                self.family_id,
                NLM_F_REQUEST | NLM_F_DUMP,
                NFC_CMD_GET_DEVICE,
                NFC_GENL_VERSION,
                &[],
            )
            .map_err(|e| format!("获取 NFC 设备列表失败 (errno {e})"))?;
        let mut out = Vec::new();
        for (_, a) in replies {
            let Some(idx_b) = a.get(&NFC_ATTR_DEVICE_INDEX).filter(|v| v.len() >= 4) else {
                continue;
            };
            let idx = u32::from_le_bytes(idx_b[0..4].try_into().unwrap());
            let name = a
                .get(&NFC_ATTR_DEVICE_NAME)
                .map(|v| {
                    let end = v.iter().position(|&b| b == 0).unwrap_or(v.len());
                    String::from_utf8_lossy(&v[..end]).to_string()
                })
                .unwrap_or_else(|| format!("nfc{idx}"));
            let protos = a
                .get(&NFC_ATTR_PROTOCOLS)
                .filter(|v| v.len() >= 4)
                .map(|v| u32::from_le_bytes(v[0..4].try_into().unwrap()))
                .unwrap_or(0);
            out.push((idx, name, protos));
        }
        Ok(out)
    }

    fn dev_up(&mut self, dev_idx: u32) -> Result<(), String> {
        let attrs = pack_nla(NFC_ATTR_DEVICE_INDEX, &dev_idx.to_le_bytes());
        match self.send_and_recv(
            self.family_id,
            NLM_F_REQUEST | NLM_F_ACK,
            NFC_CMD_DEV_UP,
            NFC_GENL_VERSION,
            &attrs,
        ) {
            Ok(_) | Err(libc::EALREADY) => Ok(()),
            Err(e) => Err(format!("唤醒 PN557 NFC 失败 (errno {e})")),
        }
    }

    fn dev_down(&mut self, dev_idx: u32) {
        let attrs = pack_nla(NFC_ATTR_DEVICE_INDEX, &dev_idx.to_le_bytes());
        let _ = self.send_and_recv(
            self.family_id,
            NLM_F_REQUEST | NLM_F_ACK,
            NFC_CMD_DEV_DOWN,
            NFC_GENL_VERSION,
            &attrs,
        );
    }

    fn start_poll(&mut self, dev_idx: u32, protocols: u32) -> Result<(), String> {
        let mut attrs = pack_nla(NFC_ATTR_DEVICE_INDEX, &dev_idx.to_le_bytes());
        attrs.extend_from_slice(&pack_nla(NFC_ATTR_IM_PROTOCOLS, &protocols.to_le_bytes()));
        match self.send_and_recv(
            self.family_id,
            NLM_F_REQUEST | NLM_F_ACK,
            NFC_CMD_START_POLL,
            NFC_GENL_VERSION,
            &attrs,
        ) {
            Ok(_) | Err(libc::EBUSY) => Ok(()),
            Err(e) => Err(format!("启动 NFC 轮询失败 (errno {e})")),
        }
    }

    fn stop_poll(&mut self, dev_idx: u32) {
        let attrs = pack_nla(NFC_ATTR_DEVICE_INDEX, &dev_idx.to_le_bytes());
        let _ = self.send_and_recv(
            self.family_id,
            NLM_F_REQUEST | NLM_F_ACK,
            NFC_CMD_STOP_POLL,
            NFC_GENL_VERSION,
            &attrs,
        );
    }

    fn get_targets(&mut self, dev_idx: u32) -> Result<Vec<HashMap<u16, Vec<u8>>>, String> {
        let attrs = pack_nla(NFC_ATTR_DEVICE_INDEX, &dev_idx.to_le_bytes());
        let replies = self
            .send_and_recv(
                self.family_id,
                NLM_F_REQUEST | NLM_F_DUMP,
                NFC_CMD_GET_TARGET,
                NFC_GENL_VERSION,
                &attrs,
            )
            .map_err(|e| format!("读取 NFC 卡片目标失败 (errno {e})"))?;
        Ok(replies.into_iter().map(|(_, a)| a).collect())
    }
}

fn hex_colon(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

fn classify_card(proto_mask: u32, sak: Option<u8>) -> String {
    if (proto_mask & NFC_PROTO_FELICA_MASK) != 0 {
        return "FeliCa 交通卡 / 标签".to_owned();
    }
    if (proto_mask & NFC_PROTO_ISO14443_B_MASK) != 0 {
        return "ISO14443-B 证件 / 门禁卡".to_owned();
    }
    if (proto_mask & NFC_PROTO_ISO15693_MASK) != 0 {
        return "ISO15693 远距标签".to_owned();
    }
    if let Some(s) = sak {
        return match s {
            0x00 => "MIFARE Ultralight / NTAG 标签".to_owned(),
            0x08 | 0x88 => "MIFARE Classic 1K 门禁卡".to_owned(),
            0x09 => "MIFARE Mini".to_owned(),
            0x18 => "MIFARE Classic 4K".to_owned(),
            0x20 | 0x28 | 0x38 => "ISO-DEP 智能卡（交通卡/银行卡/DESFire）".to_owned(),
            0x40 => "NFC-DEP 点对点设备".to_owned(),
            _ => format!("ISO14443-A 卡片 (SAK 0x{s:02X})"),
        };
    }
    if (proto_mask & NFC_PROTO_MIFARE_MASK) != 0 {
        "MIFARE 卡片".to_owned()
    } else if (proto_mask & NFC_PROTO_ISO14443_MASK) != 0 {
        "ISO14443-A 卡片".to_owned()
    } else {
        "NFC 标签".to_owned()
    }
}

fn describe_target(attrs: &HashMap<u16, Vec<u8>>) -> NfcTag {
    let proto_mask = attrs
        .get(&NFC_ATTR_PROTOCOLS)
        .filter(|v| v.len() >= 4)
        .map(|v| u32::from_le_bytes(v[0..4].try_into().unwrap()))
        .unwrap_or(0);

    let mut protos = Vec::new();
    if (proto_mask & NFC_PROTO_ISO14443_MASK) != 0 {
        protos.push("ISO14443-A");
    }
    if (proto_mask & NFC_PROTO_MIFARE_MASK) != 0 {
        protos.push("MIFARE");
    }
    if (proto_mask & NFC_PROTO_FELICA_MASK) != 0 {
        protos.push("FeliCa");
    }
    if (proto_mask & NFC_PROTO_ISO14443_B_MASK) != 0 {
        protos.push("ISO14443-B");
    }
    if (proto_mask & NFC_PROTO_ISO15693_MASK) != 0 {
        protos.push("ISO15693");
    }
    if (proto_mask & NFC_PROTO_JEWEL_MASK) != 0 {
        protos.push("Jewel");
    }
    if (proto_mask & NFC_PROTO_NFC_DEP_MASK) != 0 {
        protos.push("NFC-DEP");
    }

    let uid = if let Some(b) = attrs.get(&NFC_ATTR_TARGET_NFCID1).filter(|v| !v.is_empty()) {
        hex_colon(b)
    } else if let Some(b) = attrs.get(&NFC_ATTR_TARGET_ISO15693_UID).filter(|v| !v.is_empty()) {
        let rev: Vec<u8> = b.iter().copied().rev().collect();
        hex_colon(&rev)
    } else if let Some(b) = attrs.get(&NFC_ATTR_TARGET_SENSF_RES).filter(|v| v.len() >= 10) {
        hex_colon(&b[2..10])
    } else if let Some(b) = attrs.get(&NFC_ATTR_TARGET_SENSB_RES).filter(|v| v.len() >= 5) {
        hex_colon(&b[1..5])
    } else {
        "UNKNOWN".to_owned()
    };

    let atqa = attrs
        .get(&NFC_ATTR_TARGET_SENS_RES)
        .filter(|v| v.len() >= 2)
        .map(|v| format!("{:04X}", u16::from_le_bytes(v[0..2].try_into().unwrap())));

    let sak_byte = attrs
        .get(&NFC_ATTR_TARGET_SEL_RES)
        .and_then(|v| v.first().copied());
    let sak = sak_byte.map(|s| format!("{s:02X}"));

    let seen_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let (emulatable, emulate_note) = assess_emulability(proto_mask, &uid, sak_byte);

    NfcTag {
        uid,
        protocol: if protos.is_empty() {
            format!("0x{proto_mask:x}")
        } else {
            protos.join(" / ")
        },
        card_type: classify_card(proto_mask, sak_byte),
        atqa,
        sak,
        seen_at,
        emulatable,
        emulate_note,
    }
}

fn ensure_modules() {
    for m in ["nfc", "nci", "nxp_nci", "nxp_nci_i2c"] {
        let _ = Command::new("modprobe")
            .args(["-q", m])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

fn nfc_loop(state: Arc<Mutex<NfcState>>, stop: Arc<AtomicBool>) {
    ensure_modules();
    let mut nl = match NfcNetlink::connect() {
        Ok(n) => n,
        Err(e) => {
            let mut st = state.lock().unwrap();
            st.state = "error".to_owned();
            st.error = Some(e);
            return;
        }
    };

    let devs = match nl.get_devices() {
        Ok(d) if !d.is_empty() => d,
        Ok(_) => {
            let mut st = state.lock().unwrap();
            st.state = "error".to_owned();
            st.error = Some("未检测到 NXP PN557 NFC 适配器".to_owned());
            return;
        }
        Err(e) => {
            let mut st = state.lock().unwrap();
            st.state = "error".to_owned();
            st.error = Some(e);
            return;
        }
    };

    let (dev_idx, dev_name, dev_protos) = devs[0].clone();
    let poll_mask = if (dev_protos & POLL_PROTOCOLS) != 0 {
        dev_protos & POLL_PROTOCOLS
    } else {
        POLL_PROTOCOLS
    };

    if let Err(e) = nl.dev_up(dev_idx).and_then(|_| nl.start_poll(dev_idx, poll_mask)) {
        let mut st = state.lock().unwrap();
        st.state = "error".to_owned();
        st.error = Some(e);
        nl.dev_down(dev_idx);
        return;
    }

    {
        let mut st = state.lock().unwrap();
        st.state = "polling".to_owned();
        st.device = Some(dev_name);
        st.error = None;
    }

    let mut buf = vec![0u8; 16384];
    while !stop.load(Ordering::Relaxed) {
        let mut pfd = libc::pollfd {
            fd: nl.evt_sock.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut pfd, 1, 400) };
        if ready <= 0 || (pfd.revents & libc::POLLIN) == 0 {
            continue;
        }
        let n = unsafe {
            libc::recv(
                nl.evt_sock.as_raw_fd(),
                buf.as_mut_ptr().cast::<libc::c_void>(),
                buf.len(),
                0,
            )
        };
        if n <= 0 {
            continue;
        }

        let data = &buf[..n as usize];
        let mut off = 0usize;
        let mut found = false;
        while off + 16 <= data.len() {
            let nl_len = u32::from_le_bytes(data[off..off + 4].try_into().unwrap()) as usize;
            let nl_type = u16::from_le_bytes(data[off + 4..off + 6].try_into().unwrap());
            if nl_len < 16 || off + nl_len > data.len() {
                break;
            }
            let msg = &data[off + 16..off + nl_len];
            off += (nl_len + 3) & !3;
            if nl_type == nl.family_id && !msg.is_empty() && msg[0] == NFC_EVENT_TARGETS_FOUND {
                found = true;
            }
        }
        if !found {
            continue;
        }

        if let Ok(targets) = nl.get_targets(dev_idx) {
            if let Some(first) = targets.first() {
                let tag = describe_target(first);
                play_haptic("double");
                let mut st = state.lock().unwrap();
                st.state = "tag".to_owned();
                st.card_count = st.card_count.saturating_add(1);
                st.last_tag = Some(tag.clone());
                st.history.insert(0, tag);
                st.history.truncate(MAX_HISTORY);
            }
        }

        for _ in 0..12 {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }

        if !stop.load(Ordering::Relaxed) {
            nl.stop_poll(dev_idx);
            let _ = nl.start_poll(dev_idx, poll_mask);
        }
    }

    nl.stop_poll(dev_idx);
    nl.dev_down(dev_idx);
}
