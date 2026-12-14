# Fairphone 4 Fingerprint Plugin (`libplugin_fp4.so`)

**Sensor:** Chipone `ICNF7312` (160x32 capacitive matrix, side-mounted power button)  
**TrustZone TA:** `fngap64` (`TCL_T2MFP4_qsee5.10_SM7225_android12_ca64bit_icnf7312`, loaded as `"fingerprint"`)  
**Algorithm:** Pangu `R60C` (20 enrollment stages, up to 5 templates per user group)  
**Author:** Nitescu Ion Laurentiu `<contact@nyl.ro>`

---

## 1. Hardware & GPIO Topology (Qualcomm SM7225 TLMM)

The Chipone `ICNF7312` sensor is connected to a TrustZone-owned QUP SPI controller and three normal-world TLMM GPIOs on `/dev/gpiochip4` (`f100000.pinctrl`):

| Function | TLMM GPIO | Direction / Trigger | Timing & Behavior |
|---|---|---|---|
| **Power Rail (`VDD`)** | `GPIO 84` | Output (Active HIGH) | Enables 3.3V/1.8V LDO rail; requires `2 ms` settling time before reset. |
| **Hardware Reset (`RST_N`)** | `GPIO 18` | Output (Active LOW) | Pulsed LOW for `5 ms`, then driven HIGH for `15 ms` before every `SET_CAC_MODE` or `WAKEUP` command. |
| **Touch Interrupt (`IRQ`)** | `GPIO 17` | Input (`EDGE_RISING`) | Asserts HIGH when the autonomous capacitive sequencer detects a touch event in `WAIT_DOWN` mode. |

---

## 2. TrustZone Shared Buffer Layout (`64 KiB`)

Every command sent to `fngap64` via `QSEECOM_MOBILE_IOC_SEND_CMD` uses a 16-byte transport header (`struct fp4_transport_hdr`) followed by the command payload:

```text
Request Buffer:
  +0x0000: uint32_t cmd_len      (payload size excluding this 16-byte header)
  +0x0004: uint32_t seq_num      (monotonically increasing sequence counter)
  +0x0008: uint8_t  reserved[8]
  +0x0010: uint32_t cmd_id       (TCI command ID 0x00 .. 0x23)
  +0x0014: ...                   (command-specific parameters)

Response Buffer (65536 bytes):
  +0x0000: uint32_t status       (0x0 or 0x80000000 | cmd_id on success)
  +0x0004: uint32_t data_len     (length of command response payload)
  +0x0040: uint32_t log_lines    (number of TA debug log lines emitted)
  +0x0048: uint32_t log_bytes    (byte length of TA ASCII log at +0x0050)
  +0x0050: char     ta_log[...]  (embedded fpCoreTA diagnostic log text)
  +0x4080: uint8_t  payload[...] (command-specific response structure)
```

---

## 3. Command Reference (`enum fp4_cmd_id`)

| Command ID | Name | Description & Response Payload (`+0x4080`) |
|---|---|---|
| `0x00` | `FP4_CMD_INIT` | Calibrates 160x32 sensor (`34560` bytes) and unwraps Keymaster HMAC key via `qsee_decapsulate()`. |
| `0x01` | `FP4_CMD_CLOSE` | Disables SPI clocks and closes TA sensor session. |
| `0x02` | `FP4_CMD_SET_ACTIVE_GROUP` | Sets active user group (`gid = 0`) and storage path (`/data/vendor/fpdump`). |
| `0x04` | `FP4_CMD_DELETE_FID` | Deletes template `fid` from in-memory TA database. |
| `0x05` | `FP4_CMD_STORE_DB` | Encrypts and flushes `fpdata0.db` to persistent storage via GPFS Listener `28672`. |
| `0x06` | `FP4_CMD_SET_CAC_MODE` | Configures Capture-and-Check sequencer (`0` = `WAIT_UP`, `1` = `WAIT_DOWN`, `3` = `CAPTURE`). |
| `0x07` | `FP4_CMD_WAIT_FINGER` | Queries capacitive delta score (`int16_t` at `+0x4084`; `> 6` = touch down, `<= 0` = lifted). |
| `0x08` | `FP4_CMD_CAPTURE_IMAGE` | Reads raw 160x32 capacitive frame from sensor over SPI. |
| `0x09` | `FP4_CMD_START_ENROLL` | Initializes Pangu `R60C` enrollment context (`fp_ta_state = 1`). |
| `0x0A` | `FP4_CMD_ENROLL_IMAGE` | Extracts features from captured frame (`+0x4088`: `progress`, `+0x4090`: `result`, `+0x4094`: `cur_cnt`, `+0x4098`: `total_cnt = 20`, `+0x40A0`: `quality`). |
| `0x0B` | `FP4_CMD_BEGIN_AUTH` | Initializes authentication context (`fp_ta_state = 2`). |
| `0x0C` | `FP4_CMD_AUTHENTICATE` | Matches captured frame against enrolled DB (`+0x4084`: `auth_result == 1` on match, `+0x408C`: `match_fid`). |
| `0x0D` | `FP4_CMD_END_AUTH` | Calls `fp_identifyFinish()` and resets `fp_ta_state = 0`. |
| `0x0E` | `FP4_CMD_GET_ENROLLED_FIDS` | Returns `uint32_t fids[5]` at `+0x4084..+0x4097` and `uint32_t count` at `+0x4098`. |
| `0x12` | `FP4_CMD_SET_PROPERTY` | Sets TA runtime property (`prop_id = 13, prop_val = 1` enables `engineer_enrol_mode` to bypass Android Gatekeeper token verification). |
| `0x1A` | `FP4_CMD_WAKEUP` | Wakes controller from sleep prior to `WAIT_FINGER` release check. |
| `0x1D` | `FP4_CMD_READ_REG` | Reads Chipone internal register (`reg 0x18` = IRQ status flag at `+0x4084`). |
| `0x20` | `FP4_CMD_END_ENROLL` | Finalizes enrollment, packs template into DB, and returns new `fid` at `+0x4084`. |
| `0x22` | `FP4_CMD_LOAD_DB` | Loads and decrypts `fpdata0.db` from GPFS Listener `28672` (`fp_get_all_templates_and_unpack`). |
| `0x23` | `FP4_CMD_SET_AUTH_TOKEN_KEY` | Provisions the 152-byte encapsulated HMAC key obtained from `keymaster64` (`CMD 0x205`). |

---

## 4. Sensor State Machine Details

### 4.1. Touch-Down Detection (`fp4_wait_for_finger`)
Matches `fpSensorCapacity::CaptureWaitFingerDown` in `fingerprint.lito.so`:
1. Pulse GPIO 18 reset (`5 ms` LOW, `15 ms` HIGH) and send `FP4_CMD_SET_CAC_MODE(1)` (`WAIT_DOWN`).
2. Wait on GPIO 17 rising edge via `poll()` (`100 ms` slice). **Zero SPI commands are sent while GPIO 17 is LOW.**
3. When GPIO 17 asserts HIGH, read Chipone register `0x18` via `FP4_CMD_READ_REG(0x18)`.
4. If `(reg18 & ~2) == 1` or `reg18 == 0x81`, query `FP4_CMD_WAIT_FINGER` (`0x07`) and confirm touch when `score > 6`.

### 4.2. Finger-Lift Detection (`fp4_wait_for_finger_release`)
Matches `fpSensorCapacity::CaptureWaitFingerUp` for `hw_ver == 0` (`chip_id = 0x7153`):
1. Loop every `30 ms`: pulse GPIO 18 reset, send `FP4_CMD_WAKEUP` (`0x1A`), and query `FP4_CMD_WAIT_FINGER` (`0x07`).
2. Confirm finger lift as soon as `score <= 0`.

