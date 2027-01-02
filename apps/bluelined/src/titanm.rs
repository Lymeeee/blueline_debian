use std::fs::OpenOptions;
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use crate::protocol::TitanMInfo;

const CITADEL_DEV: &str = "/dev/citadel0";

// _IOW('c', 1, struct citadel_ioc_tpm_datagram) [sizeof = 16]
const CITADEL_IOC_TPM_DATAGRAM: libc::c_ulong =
    (1 << 30) | (16 << 16) | ((b'c' as libc::c_ulong) << 8) | 1;

const MAX_DEVICE_TRANSFER: usize = 2044;
const RETRY_COUNT: usize = 240;
const RETRY_WAIT: Duration = Duration::from_millis(5);
const CRC_RETRY_COUNT: usize = 5;
const POLL_TIMEOUT: Duration = Duration::from_secs(10);

const APP_ID_NUGGET: u8 = 0x00;

const CMD_IS_READ: u32 = 0x8000_0000;
const CMD_TRANSPORT: u32 = 0x4000_0000;
const CMD_IS_DATA: u32 = 0x2000_0000;
const CMD_MORE_TO_COME: u32 = 0x1000_0000;

const TRANSPORT_V0: u16 = 0x0000;
const TRANSPORT_V1: u16 = 0x0001;
const STATUS_MIN_LENGTH: usize = 0x10;
const STATUS_MAX_LENGTH: usize = 0xFF;
const STATUS_FLAG_WORKING: u16 = 0x0001;

const APP_STATUS_IDLE: u32 = 0x0000_0000;
const APP_STATUS_DONE: u32 = 0x8000_0000;
const APP_ERROR_TOO_MUCH: u32 = 3;
const APP_ERROR_CHECKSUM: u32 = 6;

const NUGGET_PARAM_VERSION: u16 = 0x0000;
const NUGGET_PARAM_DEVICE_ID: u16 = 0x0006;
const NUGGET_PARAM_BOARD_ID: u16 = 0x000F;
const NUGGET_PARAM_CYCLES_SINCE_BOOT: u16 = 0x0100;
const NUGGET_PARAM_GET_LOW_POWER_STATS: u16 = 0x0200;

#[repr(C)]
struct CitadelIocTpmDatagram {
    buf: u64,
    len: u32,
    command: u32,
}

const CRC16_TABLE: [u16; 256] = [
    0x0000, 0xC0C1, 0xC181, 0x0140, 0xC301, 0x03C0, 0x0280, 0xC241,
    0xC601, 0x06C0, 0x0780, 0xC741, 0x0500, 0xC5C1, 0xC481, 0x0440,
    0xCC01, 0x0CC0, 0x0D80, 0xCD41, 0x0F00, 0xCFC1, 0xCE81, 0x0E40,
    0x0A00, 0xCAC1, 0xCB81, 0x0B40, 0xC901, 0x09C0, 0x0880, 0xC841,
    0xD801, 0x18C0, 0x1980, 0xD941, 0x1B00, 0xDBC1, 0xDA81, 0x1A40,
    0x1E00, 0xDEC1, 0xDF81, 0x1F40, 0xDD01, 0x1DC0, 0x1C80, 0xDC41,
    0x1400, 0xD4C1, 0xD581, 0x1540, 0xD701, 0x17C0, 0x1680, 0xD641,
    0xD201, 0x12C0, 0x1380, 0xD341, 0x1100, 0xD1C1, 0xD081, 0x1040,
    0xF001, 0x30C0, 0x3180, 0xF141, 0x3300, 0xF3C1, 0xF281, 0x3240,
    0x3600, 0xF6C1, 0xF781, 0x3740, 0xF501, 0x35C0, 0x3480, 0xF441,
    0x3C00, 0xFCC1, 0xFD81, 0x3D40, 0xFF01, 0x3FC0, 0x3E80, 0xFE41,
    0xFA01, 0x3AC0, 0x3B80, 0xFB41, 0x3900, 0xF9C1, 0xF881, 0x3840,
    0x2800, 0xE8C1, 0xE981, 0x2940, 0xEB01, 0x2BC0, 0x2A80, 0xEA41,
    0xEE01, 0x2EC0, 0x2F80, 0xEF41, 0x2D00, 0xEDC1, 0xEC81, 0x2C40,
    0xE401, 0x24C0, 0x2580, 0xE541, 0x2700, 0xE7C1, 0xE681, 0x2640,
    0x2200, 0xE2C1, 0xE381, 0x2340, 0xE101, 0x21C0, 0x2080, 0xE041,
    0xA001, 0x60C0, 0x6180, 0xA141, 0x6300, 0xA3C1, 0xA281, 0x6240,
    0x6600, 0xA6C1, 0xA781, 0x6740, 0xA501, 0x65C0, 0x6480, 0xA441,
    0x6C00, 0xACC1, 0xAD81, 0x6D40, 0xAF01, 0x6FC0, 0x6E80, 0xAE41,
    0xAA01, 0x6AC0, 0x6B80, 0xAB41, 0x6900, 0xA9C1, 0xA881, 0x6840,
    0x7800, 0xB8C1, 0xB981, 0x7940, 0xBB01, 0x7BC0, 0x7A80, 0xBA41,
    0xBE01, 0x7EC0, 0x7F80, 0xBF41, 0x7D00, 0xBDC1, 0xBC81, 0x7C40,
    0xB401, 0x74C0, 0x7580, 0xB541, 0x7700, 0xB7C1, 0xB681, 0x7640,
    0x7200, 0xB2C1, 0xB381, 0x7340, 0xB101, 0x71C0, 0x7080, 0xB041,
    0x5000, 0x90C1, 0x9181, 0x5140, 0x9301, 0x53C0, 0x5280, 0x9241,
    0x9601, 0x56C0, 0x5780, 0x9741, 0x5500, 0x95C1, 0x9481, 0x5440,
    0x9C01, 0x5CC0, 0x5D80, 0x9D41, 0x5F00, 0x9FC1, 0x9E81, 0x5E40,
    0x5A00, 0x9AC1, 0x9B81, 0x5B40, 0x9901, 0x59C0, 0x5880, 0x9841,
    0x8801, 0x48C0, 0x4980, 0x8941, 0x4B00, 0x8BC1, 0x8A81, 0x4A40,
    0x4E00, 0x8EC1, 0x8F81, 0x4F40, 0x8D01, 0x4DC0, 0x4C80, 0x8C41,
    0x4400, 0x84C1, 0x8581, 0x4540, 0x8701, 0x47C0, 0x4680, 0x8641,
    0x8201, 0x42C0, 0x4380, 0x8341, 0x4100, 0x81C1, 0x8081, 0x4040,
];

fn crc16_update(data: &[u8], mut crc: u16) -> u16 {
    for &b in data {
        let idx = ((crc >> 8) as u8 ^ b) as usize;
        crc = CRC16_TABLE[idx] ^ (crc << 8);
    }
    crc
}

struct TransportStatus {
    status: u32,
    reply_len: u16,
    version: u16,
    flags: u16,
    reply_crc: u16,
}

struct CitadelClient {
    file: std::fs::File,
}

impl CitadelClient {
    fn open() -> Result<Self, String> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(CITADEL_DEV)
            .map_err(|e| format!("无法打开 {CITADEL_DEV}: {e}"))?;
        Ok(Self { file })
    }

    fn datagram(&self, command: u32, write_data: &[u8], read_len: usize) -> Result<Vec<u8>, String> {
        let is_read = (command & CMD_IS_READ) != 0;
        let len = if is_read { read_len } else { write_data.len() };
        if len > MAX_DEVICE_TRANSFER {
            return Err(format!("datagram 长度超限: {len}"));
        }

        let mut buf = vec![0u8; len.max(1)];
        if !is_read && len > 0 {
            buf[..len].copy_from_slice(write_data);
        }

        let req = CitadelIocTpmDatagram {
            buf: if len > 0 { buf.as_mut_ptr() as u64 } else { 0 },
            len: len as u32,
            command,
        };

        for _ in 0..RETRY_COUNT {
            let rc = unsafe {
                libc::ioctl(
                    self.file.as_raw_fd(),
                    CITADEL_IOC_TPM_DATAGRAM,
                    &req as *const CitadelIocTpmDatagram,
                )
            };
            if rc == 0 {
                if is_read {
                    buf.truncate(len);
                    return Ok(buf);
                }
                return Ok(Vec::new());
            }
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EAGAIN) {
                thread::sleep(RETRY_WAIT);
                continue;
            }
            return Err(format!("Titan M SPI 通信失败: {err}"));
        }
        Err("唤醒 Titan M 超时".to_owned())
    }

    fn get_status(&self, app_id: u8) -> Result<TransportStatus, String> {
        let cmd = ((app_id as u32) << 16) | CMD_IS_READ | CMD_TRANSPORT;
        for _ in 0..CRC_RETRY_COUNT {
            let mut raw = self.datagram(cmd, &[], STATUS_MAX_LENGTH)?;
            if raw.len() < STATUS_MIN_LENGTH {
                continue;
            }
            let status = u32::from_le_bytes(raw[0..4].try_into().unwrap());
            let reply_len = u16::from_le_bytes(raw[4..6].try_into().unwrap());
            let length = u16::from_le_bytes(raw[6..8].try_into().unwrap()) as usize;
            if !(STATUS_MIN_LENGTH..=STATUS_MAX_LENGTH).contains(&length) {
                return Ok(TransportStatus {
                    status,
                    reply_len,
                    version: TRANSPORT_V0,
                    flags: 0,
                    reply_crc: 0,
                });
            }
            let version = u16::from_le_bytes(raw[8..10].try_into().unwrap());
            let flags = u16::from_le_bytes(raw[10..12].try_into().unwrap());
            let rx_crc = u16::from_le_bytes(raw[12..14].try_into().unwrap());
            let reply_crc = u16::from_le_bytes(raw[14..16].try_into().unwrap());
            raw[12] = 0;
            raw[13] = 0;
            if crc16_update(&raw[..length], 0) == rx_crc {
                return Ok(TransportStatus {
                    status,
                    reply_len,
                    version,
                    flags,
                    reply_crc,
                });
            }
        }
        Err("Titan M 状态 CRC 校验失败".to_owned())
    }

    fn clear_status(&self, app_id: u8) -> Result<(), String> {
        let cmd = ((app_id as u32) << 16) | CMD_TRANSPORT;
        let _ = self.datagram(cmd, &[], 0)?;
        Ok(())
    }

    fn make_ready(&self, app_id: u8) -> Result<(), String> {
        let st = self.get_status(app_id)?;
        if st.status == APP_STATUS_IDLE {
            if st.version != TRANSPORT_V0 && (st.flags & STATUS_FLAG_WORKING) != 0 {
                return Err("Titan M 正在忙".to_owned());
            }
            return Ok(());
        }
        self.clear_status(app_id)?;
        let st2 = self.get_status(app_id)?;
        if st2.status != APP_STATUS_IDLE {
            return Err(format!("Titan M 未回到空闲态 (0x{:08x})", st2.status));
        }
        Ok(())
    }

    fn send_command(&self, app_id: u8, param: u16, args: &[u8], reply_hint: u16) -> Result<(), String> {
        let mut base_cmd = ((app_id as u32) << 16) | CMD_IS_DATA | CMD_TRANSPORT;
        let mut offset = 0usize;
        loop {
            let end = (offset + MAX_DEVICE_TRANSFER).min(args.len());
            let chunk = &args[offset..end];
            let cmd = (base_cmd & 0xFFFF_0000) | (chunk.len() as u32 & 0xFFFF);
            let _ = self.datagram(cmd, chunk, 0)?;
            base_cmd |= CMD_MORE_TO_COME;
            offset = end;
            if offset >= args.len() {
                break;
            }
        }

        let go_cmd = ((app_id as u32) << 16) | (param as u32);
        let mut info = [0u8; 8];
        info[0..2].copy_from_slice(&8u16.to_le_bytes());
        info[2..4].copy_from_slice(&TRANSPORT_V1.to_le_bytes());
        info[4..6].copy_from_slice(&0u16.to_le_bytes());
        info[6..8].copy_from_slice(&reply_hint.to_le_bytes());

        let mut crc = crc16_update(&(args.len() as u16).to_le_bytes(), 0);
        crc = crc16_update(args, crc);
        crc = crc16_update(&go_cmd.to_le_bytes(), crc);
        crc = crc16_update(&info, crc);
        info[4..6].copy_from_slice(&crc.to_le_bytes());

        let _ = self.datagram(go_cmd, &info, 0)?;
        Ok(())
    }

    fn poll_until_done(&self, app_id: u8) -> Result<(u32, TransportStatus), String> {
        let start = Instant::now();
        while start.elapsed() < POLL_TIMEOUT {
            let st = self.get_status(app_id)?;
            if (st.status & APP_STATUS_DONE) != 0 {
                return Ok((st.status & 0x7FFF_FFFF, st));
            }
            if st.version != TRANSPORT_V0 && (st.flags & STATUS_FLAG_WORKING) == 0 {
                return Err("Titan M 处理异常中断".to_owned());
            }
            thread::sleep(Duration::from_millis(2));
        }
        Err("等待 Titan M 响应超时".to_owned())
    }

    fn receive_reply(&self, app_id: u8, st: &TransportStatus, max_len: usize) -> Result<Vec<u8>, String> {
        let want = max_len.min(st.reply_len as usize);
        for _ in 0..CRC_RETRY_COUNT {
            let mut cmd = ((app_id as u32) << 16) | CMD_IS_READ | CMD_TRANSPORT | CMD_IS_DATA;
            let mut out = Vec::with_capacity(want);
            let mut left = want;
            let mut crc = 0u16;
            while left > 0 {
                let gimme = left.min(MAX_DEVICE_TRANSFER);
                let chunk = self.datagram(cmd, &[], gimme)?;
                cmd |= CMD_MORE_TO_COME;
                crc = crc16_update(&chunk, crc);
                out.extend_from_slice(&chunk);
                left -= gimme;
            }
            if st.version == TRANSPORT_V0 || crc == st.reply_crc {
                return Ok(out);
            }
        }
        Err("Titan M 响应 CRC 校验失败".to_owned())
    }

    fn call(&self, app_id: u8, param: u16, args: &[u8], max_reply: usize) -> Result<(u32, Vec<u8>), String> {
        let mut status_code = APP_ERROR_CHECKSUM;
        let mut final_st = TransportStatus {
            status: 0,
            reply_len: 0,
            version: TRANSPORT_V1,
            flags: 0,
            reply_crc: 0,
        };
        for _ in 0..CRC_RETRY_COUNT {
            self.make_ready(app_id)?;
            self.send_command(app_id, param, args, max_reply as u16)?;
            let (rc, st) = self.poll_until_done(app_id)?;
            status_code = rc;
            final_st = st;
            if status_code == APP_ERROR_TOO_MUCH {
                thread::sleep(RETRY_WAIT);
                continue;
            }
            if status_code != APP_ERROR_CHECKSUM {
                break;
            }
        }
        if status_code == APP_ERROR_CHECKSUM {
            return Err("Titan M 请求校验连续失败".to_owned());
        }

        let reply = if max_reply > 0 && final_st.reply_len > 0 {
            self.receive_reply(app_id, &final_st, max_reply)?
        } else {
            Vec::new()
        };
        let _ = self.clear_status(app_id);
        Ok((status_code, reply))
    }
}

fn cstr_trim(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).trim().to_owned()
}

pub fn query_titanm() -> TitanMInfo {
    if !Path::new(CITADEL_DEV).exists() {
        return TitanMInfo {
            present: false,
            error: Some(format!("{CITADEL_DEV} 不存在（未加载 citadel-spi 驱动）")),
            ..Default::default()
        };
    }

    let client = match CitadelClient::open() {
        Ok(c) => c,
        Err(e) => {
            return TitanMInfo {
                present: true,
                error: Some(e),
                ..Default::default()
            };
        }
    };

    let mut info = TitanMInfo {
        present: true,
        ..Default::default()
    };

    match client.call(APP_ID_NUGGET, NUGGET_PARAM_VERSION, &[], 512) {
        Ok((0, raw)) => info.version = Some(cstr_trim(&raw)),
        Ok((rc, _)) => {
            info.error = Some(format!("VERSION 返回错误码 {rc}"));
            return info;
        }
        Err(e) => {
            info.error = Some(e);
            return info;
        }
    }

    if let Ok((0, raw)) = client.call(APP_ID_NUGGET, NUGGET_PARAM_DEVICE_ID, &[], 128) {
        info.device_id = Some(cstr_trim(&raw));
    }

    if let Ok((0, raw)) = client.call(APP_ID_NUGGET, NUGGET_PARAM_BOARD_ID, &[], 12) {
        if raw.len() >= 12 {
            let btype = u32::from_le_bytes(raw[0..4].try_into().unwrap());
            let bflag = u32::from_le_bytes(raw[4..8].try_into().unwrap());
            info.board_type = Some(format!("0x{btype:08x}"));
            info.board_flag = Some(format!("0x{bflag:08x}"));
        }
    }

    if let Ok((0, raw)) = client.call(APP_ID_NUGGET, NUGGET_PARAM_CYCLES_SINCE_BOOT, &[], 4) {
        if raw.len() >= 4 {
            info.cycles_since_boot = Some(u32::from_le_bytes(raw[0..4].try_into().unwrap()));
        }
    }

    if let Ok((0, raw)) = client.call(APP_ID_NUGGET, NUGGET_PARAM_GET_LOW_POWER_STATS, &[], 128) {
        if raw.len() >= 80 {
            let rd = |idx: usize| -> u64 {
                u64::from_le_bytes(raw[idx * 8..idx * 8 + 8].try_into().unwrap())
            };
            info.hard_reset_count = Some(rd(0));
            info.uptime_s = Some((rd(1) as f64 / 1_000_000.0 * 10.0).round() / 10.0);
            info.wake_count = Some(rd(2));
            info.deep_sleep_count = Some(rd(5));
            info.deep_sleep_s = Some((rd(7) as f64 / 1_000_000.0 * 10.0).round() / 10.0);
        }
    }

    info
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc16_matches_nugget_known_status() {
        let mut idle = [0u8; 16];
        idle[6..8].copy_from_slice(&0x10u16.to_le_bytes());
        idle[8..10].copy_from_slice(&1u16.to_le_bytes());
        assert_eq!(crc16_update(&idle, 0), 0x54c1);

        let mut working = idle;
        working[10..12].copy_from_slice(&1u16.to_le_bytes());
        assert_eq!(crc16_update(&working, 0), 0x2101);
    }
}
