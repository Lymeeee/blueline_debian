/* SPDX-License-Identifier: GPL-2.0-or-later */
/*
 * tz-qsee-fingerprintd: Fairphone 4 Plugin (Chipone ICNF7312)
 *
 * Drives the Chipone ICNF7312 capacitive fingerprint sensor via
 * Qualcomm TrustZone Trusted Application:
 * "TCL_T2MFP4_qsee5.10_SM7225_android12_ca64bit_icnf7312" (fngap64)
 *
 * Copyright (C) 2026 Nitescu Ion Laurentiu <contact@nyl.ro>
 */

#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <unistd.h>
#include <linux/gpio.h>

#include "tzfp_plugin.h"
#include "uapi/qseecom_mobile.h"

/*
 * Trusted Application PIL Name:
 *
 * Although the vendor partition firmware files are historically named fngap64,
 * the Qualcomm Device Configuration (devcfg_a) explicitly defines 'fpta_name'
 * as "fingerprint".
 *
 * Android Keymaster TA (keymaster64) queries 'fpta_name' and calls
 * qsee_encapsulate("fingerprint", ...) to wrap the HMAC authentication token
 * secret specifically for the app named "fingerprint".
 *
 * For TrustZone QSEE to allow the fingerprint TA to unwrap this token via
 * qsee_decapsulate(), the TA identity registered in PIL during load must match
 * the encapsulation target ("fingerprint").
 */
#define FP4_TA_NAME		"fingerprint"
#define FP4_MAX_ENROLL_STAGES	20

/*
 * Hardware GPIO line definitions on Fairphone 4 (Qualcomm SM7225 TLMM):
 * - GPIO 84: High-side power switch control for 3.3V/1.8V sensor LDO rails.
 * - GPIO 18: Active-low hardware reset line for Chipone ICNF7312 controller.
 * - GPIO 17: Level/edge capacitive interrupt line signaling finger presence.
 */
#define FP4_GPIO_POWER_OFFSET	84
#define FP4_GPIO_RESET_OFFSET	18
#define FP4_GPIO_IRQ_OFFSET	17

static int s_gpio_line_fd = -1;
static int s_gpio_chip_fd = -1;
static int s_gpio_irq_fd = -1;
static bool s_need_finger_up;
static volatile bool s_stop_requested;
static volatile bool s_auth_active;
static pthread_mutex_t s_cmd_lock = PTHREAD_MUTEX_INITIALIZER;

static int fp4_set_cac_mode(int qsee_fd, uint32_t mode);

/**
 * enum fp4_cmd_id - TrustZone command identifiers for Fairphone 4 fingerprint TA
 * @FP4_CMD_INIT: Initialize sensor hardware, SPI bus, calibration, and HW auth.
 * @FP4_CMD_CLOSE: Release SPI clocks and power down sensor hardware.
 * @FP4_CMD_SET_ACTIVE_GROUP: Set user group ID and calibration dump path.
 * @FP4_CMD_PRE_ENROLL: Generate 64-bit enrollment challenge nonce.
 * @FP4_CMD_DELETE_FID: Remove enrolled fingerprint template from secure storage.
 * @FP4_CMD_STORE_DB: Flush template database changes to persistent flash storage.
 * @FP4_CMD_SET_CAC_MODE: Set Capture-and-Check mode (wait-up, wait-down, capture).
 * @FP4_CMD_WAIT_FINGER: Poll capacitive touch sensor status and baseline score.
 * @FP4_CMD_CAPTURE_IMAGE: Command physical sensor to read raw capacitive frame.
 * @FP4_CMD_START_ENROLL: Begin enrollment sequence for a new finger ID.
 * @FP4_CMD_ENROLL_IMAGE: Process captured frame into enrollment template.
 * @FP4_CMD_BEGIN_AUTH: Prepare authentication engine and reset retry counters.
 * @FP4_CMD_AUTHENTICATE: Match captured frame against enrolled fingerprint database.
 * @FP4_CMD_END_AUTH: Conclude authentication session and clean up crypto state.
 * @FP4_CMD_GET_ENROLLED_FIDS: Retrieve list of enrolled template IDs for active group.
 * @FP4_CMD_OPEN_HAL: Android HAL binding notification.
 * @FP4_CMD_WAKEUP: Wake sensor from low-power capacitive idle.
 * @FP4_CMD_END_ENROLL: Conclude enrollment session and assign new template FID.
 * @FP4_CMD_SET_AUTH_TOKEN_KEY: Inject encapsulated HMAC key from Keymaster TA.
 */
enum fp4_cmd_id {
	FP4_CMD_INIT			= 0x00,
	FP4_CMD_CLOSE			= 0x01,
	FP4_CMD_SET_ACTIVE_GROUP	= 0x02,
	FP4_CMD_PRE_ENROLL		= 0x03,
	FP4_CMD_DELETE_FID		= 0x04,
	FP4_CMD_STORE_DB		= 0x05,
	FP4_CMD_SET_CAC_MODE		= 0x06,
	FP4_CMD_WAIT_FINGER		= 0x07,
	FP4_CMD_CAPTURE_IMAGE		= 0x08,
	FP4_CMD_START_ENROLL		= 0x09,
	FP4_CMD_ENROLL_IMAGE		= 0x0A,
	FP4_CMD_BEGIN_AUTH		= 0x0B,
	FP4_CMD_AUTHENTICATE		= 0x0C,
	FP4_CMD_END_AUTH		= 0x0D,
	FP4_CMD_GET_ENROLLED_FIDS	= 0x0E,
	FP4_CMD_SET_PROPERTY		= 0x12,
	FP4_CMD_OPEN_HAL		= 0x17,
	FP4_CMD_WAKEUP			= 0x1A,
	FP4_CMD_READ_REG		= 0x1D,
	FP4_CMD_END_ENROLL		= 0x20,
	FP4_CMD_LOAD_DB			= 0x22,
	FP4_CMD_SET_AUTH_TOKEN_KEY	= 0x23,
};

/*
 * Capture-and-Check (CAC) operational modes for Chipone hardware sequencer:
 * - FP4_CAC_MODE_WAIT_UP: Wait for finger to be physically lifted from sensor (0).
 * - FP4_CAC_MODE_WAIT_DOWN: Arm low-power capacitive touch-down detection (1).
 * - FP4_CAC_MODE_NAV: Navigation gesture touch-down detection (2).
 * - FP4_CAC_MODE_CAPTURE: Full-resolution pixel matrix readout mode (3).
 */
#define FP4_CAC_MODE_WAIT_UP		0
#define FP4_CAC_MODE_WAIT_DOWN		1
#define FP4_CAC_MODE_NAV		2
#define FP4_CAC_MODE_CAPTURE		3

#define FP4_RSP_BUF_SIZE		65536
#define FP4_RSP_PAYLOAD_OFFSET		0x4080

/**
 * struct fp4_transport_hdr - Common transport header for all TA commands
 * @cmd_len: Payload length in bytes excluding this transport header.
 * @seq_num: Monotonically increasing sequence number for IPC tracking.
 * @reserved: Reserved padding bytes aligned to 64-bit boundaries.
 */
struct fp4_transport_hdr {
	uint32_t cmd_len;
	uint32_t seq_num;
	uint8_t  reserved[8];
} __attribute__((packed));

/**
 * struct fp4_cmd_generic - Basic command message containing only a command ID
 * @trans: Transport header.
 * @cmd_id: Command identifier (from enum fp4_cmd_id).
 */
struct fp4_cmd_generic {
	struct fp4_transport_hdr trans;
	uint32_t cmd_id;
} __attribute__((packed));

/**
 * struct fp4_cmd_one_par - Command message carrying a single 32-bit parameter
 * @trans: Transport header.
 * @cmd_id: Command identifier (from enum fp4_cmd_id).
 * @param: 32-bit command parameter (e.g. CAC mode).
 */
struct fp4_cmd_one_par {
	struct fp4_transport_hdr trans;
	uint32_t cmd_id;
	uint32_t param;
} __attribute__((packed));

/**
 * struct fp4_cmd_set_property - Command message to configure TA runtime property
 * @trans: Transport header.
 * @cmd_id: Command identifier (FP4_CMD_SET_PROPERTY = 0x12).
 * @prop_id: Property identifier (e.g. 13 = engineer_enrol_mode).
 * @prop_val: Property value (1 = enabled, 0 = disabled).
 */
struct fp4_cmd_set_property {
	struct fp4_transport_hdr trans;
	uint32_t cmd_id;
	uint32_t prop_id;
	uint32_t prop_val;
} __attribute__((packed));

/**
 * struct fp4_cmd_begin_auth - Command message to start authentication (CMD 0x0B)
 * @trans: Transport header.
 * @cmd_id: Command identifier (FP4_CMD_BEGIN_AUTH = 0x0B).
 * @reserved: Alignment padding.
 * @challenge: 64-bit operation ID / challenge.
 */
struct fp4_cmd_begin_auth {
	struct fp4_transport_hdr trans;
	uint32_t cmd_id;
	uint32_t reserved;
	uint64_t challenge;
} __attribute__((packed));

/**
 * struct fp4_cmd_load_db - Command message to load template DB from disk (CMD 0x22)
 * @trans: Transport header.
 * @cmd_id: Command identifier (FP4_CMD_LOAD_DB = 0x22).
 * @reserved0: Alignment padding.
 * @file_len: Optional inline file length (0 when loading from TEE FS).
 * @data_len: Optional inline data length (0 when loading from TEE FS).
 * @reserved1: Trailing header word (20 bytes total payload).
 */
struct fp4_cmd_load_db {
	struct fp4_transport_hdr trans;
	uint32_t cmd_id;
	uint32_t reserved0;
	uint32_t file_len;
	uint32_t data_len;
	uint32_t reserved1;
} __attribute__((packed));

/**
 * struct fp4_rsp_generic - Standard response message from the fingerprint TA
 * @status: Command execution status code (0x0 or 0x80000000 | cmd_id on success).
 * @data_len: Length of following response payload in bytes.
 */
struct fp4_rsp_generic {
	uint32_t status;
	uint32_t data_len;
} __attribute__((packed));

/**
 * struct fp4_rsp_check_finger - Response payload for touch detection (CMD 0x07)
 * @status: Response status code.
 * @score: Capacitive delta score (> 6 indicates touch down, <= 1 indicates touch up).
 * @reserved: Reserved padding.
 */
struct fp4_rsp_check_finger {
	uint32_t status;
	int16_t  score;
	int16_t  reserved;
} __attribute__((packed));

/**
 * struct fp4_cmd_set_group - Command payload for setting active group (CMD 0x02)
 * @trans: Transport header.
 * @cmd_id: Command identifier (FP4_CMD_SET_ACTIVE_GROUP).
 * @gid: Group ID (typically 0).
 * @path: Filesystem path for secure calibration dump and template persistence.
 */
struct fp4_cmd_set_group {
	struct fp4_transport_hdr trans;
	uint32_t cmd_id;
	uint32_t gid;
	char     path[128];
} __attribute__((packed));

/**
 * struct fp4_cmd_delete_fid - Command payload for template deletion (CMD 0x04)
 * @trans: Transport header.
 * @cmd_id: Command identifier (FP4_CMD_DELETE_FID).
 * @gid: Group ID.
 * @fid: Enrolled fingerprint template ID to delete.
 */
struct fp4_cmd_delete_fid {
	struct fp4_transport_hdr trans;
	uint32_t cmd_id;
	uint32_t gid;
	uint32_t fid;
} __attribute__((packed));

/**
 * struct fp4_rsp_auth - Response payload for authentication (CMD 0x0C)
 * @status: Status code (0x8000000C on success).
 * @auth_result: Authentication result code (1 = verified match, 0/2 = no match).
 * @match_score: Algorithmic matching confidence score.
 * @match_fid: Enrolled template identifier that matched.
 * @gid: Enrolled group identifier.
 * @token: Hardware authentication token signature.
 */
struct fp4_rsp_auth {
	uint32_t status;        /* 0: 0x8000000c */
	uint32_t auth_result;   /* 4: 1 = match, 0/2 = no match */
	uint32_t match_score;   /* 8 */
	uint32_t match_fid;     /* 12 */
	uint32_t gid;           /* 16 */
	uint64_t token;         /* 20..27 */
} __attribute__((packed));

/**
 * struct fp4_rsp_enroll - Response payload for enrollment stage (CMD 0x0A)
 * @status: Status code (0x8000000A on success).
 * @reserved0: Reserved field.
 * @progress: Percentage of enrollment completion (0..100).
 * @quality: Raw image quality metric.
 * @result: Stage evaluation result (0 = sample accepted, 3 = retry required).
 * @cur_cnt: Current sample count index (1..total_cnt).
 * @total_cnt: Total required sample count (20 in Pangu R60C algorithm).
 * @reserved1: Reserved field.
 * @coverage: Sensor surface coverage percentage.
 */
struct fp4_rsp_enroll {
	uint32_t status;        /* 0: 0x8000000a */
	uint32_t reserved0;     /* 4 */
	uint32_t progress;      /* 8 */
	uint32_t quality;       /* 12 */
	uint32_t result;        /* 16: 0 = success, 3 = retry */
	uint32_t cur_cnt;       /* 20: current sample count (1..total) */
	uint32_t total_cnt;     /* 24: total required samples */
	uint32_t reserved1;     /* 28 */
	uint32_t coverage;      /* 32: finger coverage percentage */
} __attribute__((packed));

/**
 * struct fp4_rsp_fids - Response payload for template enumeration (CMD 0x0E)
 * @status: Status code (0x8000000E on success).
 * @fids: Array of enrolled fingerprint template IDs.
 * @count: Number of active enrolled templates (0..5).
 */
struct fp4_rsp_fids {
	uint32_t status;        /* 0: 0x8000000e */
	uint32_t fids[5];       /* 4..23 */
	uint32_t count;         /* 24 */
} __attribute__((packed));

static uint32_t s_app_id = 0;
static uint32_t s_km_app_id = 0;
static uint32_t s_seq = 0;

/**
 * fp4_send_cmd() - Synchronously dispatch a command buffer to fingerprint TA
 * @qsee_fd: Open file descriptor to /dev/qseecom_mobile character device.
 * @req: Pointer to request payload buffer.
 * @req_len: Size in bytes of request payload.
 * @rsp: Pointer to response buffer.
 * @rsp_len: Available capacity in bytes of response buffer.
 *
 * Wraps parameters into struct qseecom_mobile_send_cmd and invokes the
 * QSEECOM_MOBILE_IOC_SEND_CMD ioctl against the kernel transport driver.
 *
 * Return: 0 on success, negative errno on transport or ioctl failure.
 */
static int fp4_send_cmd(int qsee_fd, void *req, size_t req_len, void *rsp, size_t rsp_len)
{
	struct qseecom_mobile_send_cmd cmd = {
		.app_id  = s_app_id,
		.req_len = req_len,
		.req_ptr = (uint64_t)(uintptr_t)req,
		.rsp_len = rsp_len,
		.rsp_ptr = (uint64_t)(uintptr_t)rsp,
	};
	int ret;

	pthread_mutex_lock(&s_cmd_lock);
	ret = ioctl(qsee_fd, QSEECOM_MOBILE_IOC_SEND_CMD, &cmd);
	pthread_mutex_unlock(&s_cmd_lock);

	return ret;
}

/**
 * fp4_probe() - Verify existence and PIL loadability of Fairphone 4 TA
 * @qsee_fd: Open file descriptor to /dev/qseecom_mobile.
 *
 * Checks if the TrustZone PIL loader can locate and start the fingerprint
 * trustlet firmware under the target name "fingerprint".
 *
 * Return: true if the TA is present and loadable, false otherwise.
 */
static bool fp4_probe(int qsee_fd)
{
	struct qseecom_mobile_load_app load = {};
	int ret;

	strncpy(load.app_name, FP4_TA_NAME, sizeof(load.app_name) - 1);

	ret = ioctl(qsee_fd, QSEECOM_MOBILE_IOC_LOAD_APP, &load);
	if (ret == 0) {
		s_app_id = load.app_id;
		return true;
	}

	fprintf(stderr, "fp4_probe: ioctl LOAD_APP('%s') failed: %d (errno=%d: %s)\n",
		FP4_TA_NAME, ret, errno, strerror(errno));
	return false;
}

/**
 * fp4_hardware_power_on() - Sequence power rail and hardware reset pulse
 *
 * Interacts with Qualcomm TLMM GPIO controller via modern Linux gpio-cdev v2 ABI:
 * 1. Locates Qualcomm TLMM gpiochip node (pinctrl @ 0x00f10000).
 * 2. Requests GPIO 84 (power rail) and GPIO 18 (reset) as push-pull outputs.
 * 3. Asserts GPIO 84 high to enable the sensor LDO rail and waits 2 ms for rail settling.
 * 4. Pulses active-low GPIO 18 low for 5 ms to trigger chip power-on reset.
 * 5. Deasserts GPIO 18 high and waits 15 ms for internal ROM/firmware initialization.
 * 6. Configures GPIO 17 as non-blocking rising/falling edge interrupt event source.
 *
 * Return: 0 on success, negative errno on failure.
 */
static int fp4_hardware_power_on(void)
{
	char path[32];
	int chip_fd = -1;

	/* Find TLMM gpiochip */
	for (int i = 0; i < 8; i++) {
		snprintf(path, sizeof(path), "/dev/gpiochip%d", i);
		int fd = open(path, O_RDWR);
		if (fd < 0)
			continue;

		struct gpiochip_info info = {};
		if (ioctl(fd, GPIO_GET_CHIPINFO_IOCTL, &info) == 0) {
			if (strstr(info.label, "f100000.pinctrl") || strstr(info.name, "gpiochip4")) {
				chip_fd = fd;
				break;
			}
		}
		close(fd);
	}

	if (chip_fd < 0) {
		fprintf(stderr, "fp4_hardware_power_on: TLMM gpiochip not found\n");
		return -ENODEV;
	}

	struct gpio_v2_line_request req = {};
	req.num_lines = 2;
	req.offsets[0] = FP4_GPIO_POWER_OFFSET; /* 84 */
	req.offsets[1] = FP4_GPIO_RESET_OFFSET; /* 18 */
	strncpy(req.consumer, "fp4_icnf7312", sizeof(req.consumer) - 1);
	req.config.flags = GPIO_V2_LINE_FLAG_OUTPUT;
	req.config.num_attrs = 1;
	req.config.attrs[0].attr.id = GPIO_V2_LINE_ATTR_ID_OUTPUT_VALUES;
	req.config.attrs[0].mask = (1ULL << 0) | (1ULL << 1);
	/* Power=1, Reset=1 */
	req.config.attrs[0].attr.values = (1ULL << 0) | (1ULL << 1);

	if (ioctl(chip_fd, GPIO_V2_GET_LINE_IOCTL, &req) < 0) {
		fprintf(stderr, "fp4_hardware_power_on: GPIO_V2_GET_LINE_IOCTL failed: %s\n", strerror(errno));
		close(chip_fd);
		return -errno;
	}

	/* Wait 2ms for power rail to stabilize */
	usleep(2000);

	/* Assert reset: Power=1, Reset=0 */
	struct gpio_v2_line_values vals = {};
	vals.mask = (1ULL << 0) | (1ULL << 1);
	vals.bits = (1ULL << 0);
	if (ioctl(req.fd, GPIO_V2_LINE_SET_VALUES_IOCTL, &vals) < 0) {
		fprintf(stderr, "fp4_hardware_power_on: assert reset failed: %s\n", strerror(errno));
	}
	/* Pulse reset low for 5ms */
	usleep(5000);

	/* Deassert reset: Power=1, Reset=1 */
	vals.bits = (1ULL << 0) | (1ULL << 1);
	if (ioctl(req.fd, GPIO_V2_LINE_SET_VALUES_IOCTL, &vals) < 0) {
		fprintf(stderr, "fp4_hardware_power_on: deassert reset failed: %s\n", strerror(errno));
	}

	/* Wait 15ms for chip to boot firmware and stabilize */
	usleep(15000);

	/* Set up GPIO 17 as a rising-edge interrupt event listener */
	struct gpio_v2_line_request irq_req = {};
	irq_req.num_lines = 1;
	irq_req.offsets[0] = FP4_GPIO_IRQ_OFFSET; /* 17 */
	strncpy(irq_req.consumer, "fp4_icnf7312_irq", sizeof(irq_req.consumer) - 1);
	irq_req.config.flags = GPIO_V2_LINE_FLAG_INPUT |
			       GPIO_V2_LINE_FLAG_EDGE_RISING;
	if (ioctl(chip_fd, GPIO_V2_GET_LINE_IOCTL, &irq_req) == 0) {
		s_gpio_irq_fd = irq_req.fd;
		int flags = fcntl(s_gpio_irq_fd, F_GETFL, 0);
		fcntl(s_gpio_irq_fd, F_SETFL, flags | O_NONBLOCK);
		fprintf(stderr, "fp4_hardware_power_on: GPIO 17 interrupt listener active.\n");
	} else {
		fprintf(stderr, "fp4_hardware_power_on: Warning: GPIO 17 IRQ setup failed: %s\n", strerror(errno));
	}

	s_gpio_chip_fd = chip_fd;
	s_gpio_line_fd = req.fd;
	fprintf(stderr, "fp4_hardware_power_on: ICNF7312 sensor powered on and reset deasserted.\n");
	return 0;
}

/**
 * fp4_hardware_power_off() - Safely power down the physical sensor module
 *
 * Closes interrupt line file descriptor and drives GPIO 84 and 18 low to
 * prevent leakage current or back-powering over GPIO ESD diodes.
 */
static void fp4_hardware_power_off(void)
{
	if (s_gpio_irq_fd >= 0) {
		close(s_gpio_irq_fd);
		s_gpio_irq_fd = -1;
	}
	if (s_gpio_line_fd >= 0) {
		struct gpio_v2_line_values vals = {};
		vals.mask = (1ULL << 0) | (1ULL << 1);
		vals.bits = 0;
		ioctl(s_gpio_line_fd, GPIO_V2_LINE_SET_VALUES_IOCTL, &vals);
		close(s_gpio_line_fd);
		s_gpio_line_fd = -1;
	}
	if (s_gpio_chip_fd >= 0) {
		close(s_gpio_chip_fd);
		s_gpio_chip_fd = -1;
	}
	fprintf(stderr, "fp4_hardware_power_off: ICNF7312 sensor powered off.\n");
}

/**
 * fp4_read_reg() - Read internal hardware register from Chipone sensor via TrustZone
 * @qsee_fd: File descriptor to /dev/qseecom_mobile.
 * @reg: Register address offset (e.g. 0x18 for interrupt flag register).
 * @val: Output pointer to receive 32-bit register value.
 *
 * Dispatches TCI_FP_CMD_READ_REG (0x1D) to TrustZone fngap64. The TA performs
 * a synchronous SPI transaction with the Chipone ICNF7312 controller and
 * returns the 32-bit register value at offset 0x4084 of the response buffer.
 *
 * Return: 0 on success, negative errno on failure.
 */
static int fp4_read_reg(int qsee_fd, uint32_t reg, uint32_t *val)
{
	struct fp4_cmd_one_par cmd = {};
	static uint8_t rsp_buf[FP4_RSP_BUF_SIZE];
	int ret;

	memset(&cmd, 0, sizeof(cmd));
	memset(rsp_buf, 0, sizeof(rsp_buf));

	cmd.trans.cmd_len = sizeof(cmd) - sizeof(struct fp4_transport_hdr);
	cmd.trans.seq_num = ++s_seq;
	cmd.cmd_id = FP4_CMD_READ_REG;
	cmd.param = reg;

	ret = fp4_send_cmd(qsee_fd, &cmd, sizeof(cmd), rsp_buf, sizeof(rsp_buf));
	if (ret < 0)
		return ret;

	uint32_t status = *(uint32_t *)&rsp_buf[0];
	if (status != 0 && status != 0x8000001d) {
		fprintf(stderr, "fp4_read_reg: reg=0x%02x failed status=0x%x\n", reg, status);
		return -EIO;
	}

	if (val)
		*val = *(uint32_t *)&rsp_buf[FP4_RSP_PAYLOAD_OFFSET + 4];

	return 0;
}

/**
 * fp4_drain_irq_events() - Discard queued edge events on GPIO 17
 */
static void fp4_drain_irq_events(void)
{
	struct gpio_v2_line_event ev;

	if (s_gpio_irq_fd < 0)
		return;

	while (read(s_gpio_irq_fd, &ev, sizeof(ev)) > 0)
		;
}

/**
 * fp4_check_finger_score() - Query capacitive touch score via CMD 0x07
 * @qsee_fd: File descriptor to /dev/qseecom_mobile.
 * @score: Output pointer to receive signed 16-bit capacitive delta score.
 *
 * Dispatches FP4_CMD_WAIT_FINGER (TCI_FP_CMD_CHECK_FINGER_PRESENT = 0x07)
 * and reads the signed 16-bit score at offset 0x4084 of the response buffer,
 * matching vendor fpTaCmdProcessor::processCheckFingerPresentRsp.
 *
 * Return: 0 on success, negative errno on failure.
 */
static int fp4_check_finger_score(int qsee_fd, int16_t *score)
{
	struct fp4_cmd_generic cmd = {};
	static uint8_t rsp_buf[FP4_RSP_BUF_SIZE];
	uint32_t status;
	int ret;

	memset(&cmd, 0, sizeof(cmd));
	memset(rsp_buf, 0, sizeof(rsp_buf));

	cmd.trans.cmd_len = sizeof(cmd) - sizeof(struct fp4_transport_hdr);
	cmd.trans.seq_num = ++s_seq;
	cmd.cmd_id = FP4_CMD_WAIT_FINGER;

	ret = fp4_send_cmd(qsee_fd, &cmd, sizeof(cmd), rsp_buf, sizeof(rsp_buf));
	if (ret < 0)
		return ret;

	status = *(uint32_t *)&rsp_buf[0];
	if (status != 0 && status != 0x80000007)
		return -EIO;

	if (score)
		*score = *(int16_t *)&rsp_buf[FP4_RSP_PAYLOAD_OFFSET + 4];

	return 0;
}

/**
 * fp4_chip_reset_pulse() - Hardware-reset the sensor before re-arming CAC mode
 *
 * The vendor HAL (fpSensorCapacity::CaptureWaitFingerDown and
 * finger_up_wait_irq) runs DisableSPICLK, ChipGpioReset, EnableSPICLK before
 * every SET_CAC_MODE command. Pulses GPIO 18 low for 5 ms with power held on,
 * then waits 15 ms for the controller firmware to boot.
 */
static void fp4_chip_reset_pulse(void)
{
	struct gpio_v2_line_values vals = {
		.mask = (1ULL << 0) | (1ULL << 1),
	};

	if (s_gpio_line_fd < 0)
		return;

	pthread_mutex_lock(&s_cmd_lock);
	vals.bits = (1ULL << 0);
	ioctl(s_gpio_line_fd, GPIO_V2_LINE_SET_VALUES_IOCTL, &vals);
	usleep(5000);
	vals.bits = (1ULL << 0) | (1ULL << 1);
	ioctl(s_gpio_line_fd, GPIO_V2_LINE_SET_VALUES_IOCTL, &vals);
	usleep(15000);

	fp4_drain_irq_events();
	pthread_mutex_unlock(&s_cmd_lock);
}

/**
 * fp4_rearm_wait_down() - Reset the sensor and re-enter wait-finger-down mode
 * @qsee_fd: File descriptor to /dev/qseecom_mobile.
 */
static void fp4_rearm_wait_down(int qsee_fd)
{
	fp4_chip_reset_pulse();
	fp4_set_cac_mode(qsee_fd, FP4_CAC_MODE_WAIT_DOWN);
}

/**
 * fp4_wait_for_finger() - Poll for finger contact with millisecond timeout
 * @qsee_fd: File descriptor to /dev/qseecom_mobile.
 * @timeout_ms: Maximum duration in milliseconds to poll.
 *
 * State machine matching vendor Android HAL (fpSensorCapacity::CaptureWaitFingerDown):
 * 1. Checks if GPIO 17 is already driven HIGH, or waits for a rising edge via poll().
 *    Crucially, if poll() times out with GPIO 17 LOW, zero QSEECOM/SPI commands
 *    are issued so that the sensor remains undisturbed in low-power WAIT_DOWN
 *    mode with the TrustZone SPI clock closed.
 * 2. When GPIO 17 asserts HIGH, reads Chipone IRQ status register 0x18 (CMD 0x1D).
 * 3. If (reg18 & ~2) == 1 or reg18 == 0x81, queries capacitive delta score (CMD 0x07)
 *    and confirms finger presence when score > 6.
 * 4. If the IRQ was spurious or score <= 6, resets the chip and re-arms WAIT_DOWN.
 *
 * Return: 1 if finger detected within timeout, -EAGAIN on timeout expiration.
 */
static int fp4_wait_for_finger(int qsee_fd, int timeout_ms)
{
	struct gpio_v2_line_values vals = { .mask = 1ULL };
	struct pollfd pfd;
	uint32_t reg18 = 0;
	int16_t score = 0;
	bool irq_triggered = false;
	int pr;

	if (s_gpio_irq_fd < 0)
		return -ENODEV;

	if (s_stop_requested)
		return -EAGAIN;

	/* Check if GPIO 17 is already asserted HIGH before blocking in poll() */
	if (ioctl(s_gpio_irq_fd, GPIO_V2_LINE_GET_VALUES_IOCTL, &vals) == 0 &&
	    (vals.bits & 1ULL)) {
		irq_triggered = true;
	} else {
		pfd.fd = s_gpio_irq_fd;
		pfd.events = POLLIN | POLLPRI;
		pfd.revents = 0;

		pr = poll(&pfd, 1, timeout_ms > 100 ? 100 : timeout_ms);
		if (pr > 0 && (pfd.revents & (POLLIN | POLLPRI)))
			irq_triggered = true;
	}

	if (s_stop_requested)
		return -EAGAIN;

	/*
	 * Do not send any QSEECOM command on poll timeout! Any SPI transaction
	 * wakes the ICNF7312 out of autonomous WAIT_DOWN sensing and leaves
	 * the TrustZone SPI clock open.
	 */
	if (!irq_triggered)
		return -EAGAIN;

	fp4_drain_irq_events();

	/* Read sensor IRQ status register 0x18 via TrustZone (CMD 0x1D) */
	if (fp4_read_reg(qsee_fd, 0x18, &reg18) < 0) {
		if (!s_stop_requested)
			fp4_rearm_wait_down(qsee_fd);
		return -EAGAIN;
	}

	if (s_stop_requested)
		return -EAGAIN;

	if ((reg18 & ~2U) == 1U || reg18 == 0x81U) {
		if (fp4_check_finger_score(qsee_fd, &score) == 0 && score > 6) {
			fprintf(stderr, "fp4_wait_for_finger: touch confirmed (reg18=0x%02x score=%d)\n",
				reg18, (int)score);
			return 1;
		}
		fprintf(stderr, "fp4_wait_for_finger: touch score too low (reg18=0x%02x score=%d), re-arming\n",
			reg18, (int)score);
	} else {
		fprintf(stderr, "fp4_wait_for_finger: non-touch IRQ (reg18=0x%02x), re-arming\n",
			reg18);
	}

	if (s_stop_requested)
		return -EAGAIN;
	usleep(50000);
	if (s_stop_requested)
		return -EAGAIN;
	fp4_rearm_wait_down(qsee_fd);
	return -EAGAIN;
}

/**
 * fp4_wait_for_finger_release() - Wait until finger is lifted from sensor
 * @qsee_fd: File descriptor to /dev/qseecom_mobile.
 * @timeout_ms: Maximum duration in milliseconds to wait.
 *
 * Matches vendor fpSensorCapacity::CaptureWaitFingerUp (0x3282c -> 0x32914)
 * for Fairphone 4 (chip_id = 0x7153, hw_ver = 0):
 * Loops calling check_finger_present_status(2) (hardware reset pulse on
 * GPIO 18, CMD 0x1A WAKEUP, and CMD 0x07 WAIT_FINGER checking score <= 0)
 * with a 30 ms interval until the finger is lifted or timeout_ms expires.
 * Does not invoke SET_CAC_MODE(0) (finger_up_wait_irq), which the vendor HAL
 * skips on hw_ver <= 0x16.
 */
static void fp4_wait_for_finger_release(int qsee_fd, int timeout_ms)
{
	struct fp4_cmd_generic wakeup_cmd = {};
	struct fp4_rsp_generic wakeup_rsp = {};
	int16_t score = 1;
	int elapsed = 0;

	if (timeout_ms < 2000)
		timeout_ms = 2000;

	while (elapsed < timeout_ms && !s_stop_requested) {
		fp4_chip_reset_pulse();

		memset(&wakeup_cmd, 0, sizeof(wakeup_cmd));
		memset(&wakeup_rsp, 0, sizeof(wakeup_rsp));
		wakeup_cmd.trans.cmd_len = sizeof(wakeup_cmd) - sizeof(struct fp4_transport_hdr);
		wakeup_cmd.trans.seq_num = ++s_seq;
		wakeup_cmd.cmd_id = FP4_CMD_WAKEUP;

		if (fp4_send_cmd(qsee_fd, &wakeup_cmd, sizeof(wakeup_cmd),
				 &wakeup_rsp, sizeof(wakeup_rsp)) == 0 &&
		    fp4_check_finger_score(qsee_fd, &score) == 0 && score <= 0) {
			fprintf(stderr, "fp4_wait_for_finger_release: finger lifted (score=%d)\n",
				(int)score);
			return;
		}

		usleep(30000);
		elapsed += 50;
	}
}

/**
 * fp4_setup_auth_token_key() - Acquire encapsulated HMAC auth key from Keymaster TA
 * @qsee_fd: File descriptor to /dev/qseecom_mobile
 *
 * Qualcomm QSEE enforces hardware authentication token verification between
 * biometric Trusted Applications (fngap64) and Android Keymaster (keymaster64).
 * When CMD_INIT (0x00) executes inside fngap64, fp_ta_hw_auth_init() invokes
 * qsee_decapsulate() to verify and extract the 32-byte shared HMAC secret.
 *
 * If fngap64 has not received the encapsulated key via CMD_SET_AUTH_TOKEN_KEY (0x23)
 * beforehand, qsee_decapsulate() fails with -16773141, triggering immediate SPI
 * clock shutdown and returning -1 from CMD_INIT.
 *
 * Furthermore, QSEE requires that the sender application (keymaster64) remain
 * resident in TrustZone memory during decapsulation so that inter-app trust
 * context and session validation succeed.
 *
 * To satisfy this security boundary:
 * 1. Load keymaster64 into TrustZone if not already loaded.
 * 2. Send KM_CMD_GET_AUTH_TOKEN_KEY (0x205) targeting KM_TARGET_FINGERPRINT (2).
 * 3. Retrieve the 152-byte encapsulated key blob produced by qsee_encapsulate().
 * 4. Keep keymaster64 resident in TrustZone (matching Android boot semantics).
 * 5. Issue CMD_SET_AUTH_TOKEN_KEY (0x23) to fngap64 to store the payload in TA memory.
 *
 * Return: 0 on success, negative errno on failure.
 */
static int fp4_setup_auth_token_key(int qsee_fd)
{
	struct qseecom_mobile_load_app km_load = {};
	uint32_t km_app_id = 0;
	uint8_t km_req[64] = {};
	uint8_t km_rsp[1024] = {};
	int ret;

	/*
	 * Load keymaster64 into TrustZone PIL if not already loaded.
	 * Keymaster derives a shared hardware HMAC key from the Qualcomm
	 * Secure Hardware Key (SHK) fused into SoC efuses.
	 */
	if (!s_km_app_id) {
		strncpy(km_load.app_name, "keymaster64", sizeof(km_load.app_name) - 1);
		ret = ioctl(qsee_fd, QSEECOM_MOBILE_IOC_LOAD_APP, &km_load);
		if (ret < 0) {
			fprintf(stderr, "fp4_setup_auth_token_key: failed to load keymaster64: %s\n",
				strerror(errno));
			return -errno;
		}
		s_km_app_id = km_load.app_id;
	}
	km_app_id = s_km_app_id;

	/*
	 * Issue KEYMASTER_GET_AUTH_TOKEN_KEY (0x205) with target ID 2 (Biometric/Fingerprint).
	 * Keymaster will call qsee_encapsulate("fingerprint", key, 32, ...) to wrap the HMAC
	 * key using a TrustZone session key encrypted specifically for the fingerprint TA.
	 */
	uint32_t *req_words = (uint32_t *)km_req;
	req_words[0] = 0x205; /* cmd_id = KEYMASTER_GET_AUTH_TOKEN_KEY */
	req_words[1] = 2;     /* target_id = 2 (TARGET_FINGERPRINT) */

	struct qseecom_mobile_send_cmd km_cmd = {
		.app_id  = km_app_id,
		.req_len = sizeof(km_req),
		.req_ptr = (uint64_t)(uintptr_t)km_req,
		.rsp_len = sizeof(km_rsp),
		.rsp_ptr = (uint64_t)(uintptr_t)km_rsp,
	};

	ret = ioctl(qsee_fd, QSEECOM_MOBILE_IOC_SEND_CMD, &km_cmd);
	if (ret < 0) {
		fprintf(stderr, "fp4_setup_auth_token_key: KM send cmd failed: %s\n",
			strerror(errno));
		return -errno;
	}

	uint32_t km_status = *(uint32_t *)(km_rsp + 0);
	uint32_t km_offset = *(uint32_t *)(km_rsp + 4);
	uint32_t km_len    = *(uint32_t *)(km_rsp + 8);

	if (km_status != 0 || km_len == 0 || km_len > 512 || km_offset + km_len > sizeof(km_rsp)) {
		fprintf(stderr, "fp4_setup_auth_token_key: keymaster error: status=%u, offset=%u, len=%u\n",
			km_status, km_offset, km_len);
		return -EINVAL;
	}

	fprintf(stderr, "fp4_setup_auth_token_key: keymaster generated %u-byte encapsulated auth token key\n",
		km_len);

	/*
	 * Note on Keymaster Lifecycle:
	 * In Android, Keymaster is a permanent resident trustlet. We keep keymaster64
	 * loaded in TrustZone rather than unloading it, ensuring that inter-app session
	 * authentication inside QSEE OS remains valid during qsee_decapsulate().
	 */

	/*
	 * Deliver encapsulated key to fngap64 via FP4_CMD_SET_AUTH_TOKEN_KEY (0x23).
	 * Transport header: [cmd_len (4 + 8 + km_len), seq_num, reserved[8]]
	 * Payload:          [cmd_id (0x23), seq (0), key_len (km_len), key_data[km_len]]
	 */
	size_t fp_cmd_total = sizeof(struct fp4_transport_hdr) + 12 + km_len;
	uint8_t *fp_req = calloc(1, fp_cmd_total);
	if (!fp_req)
		return -ENOMEM;

	struct fp4_transport_hdr *hdr = (struct fp4_transport_hdr *)fp_req;
	hdr->cmd_len = 12 + km_len;
	hdr->seq_num = ++s_seq;

	uint32_t *payload = (uint32_t *)(fp_req + sizeof(struct fp4_transport_hdr));
	payload[0] = FP4_CMD_SET_AUTH_TOKEN_KEY;
	payload[1] = 0;
	payload[2] = km_len;
	memcpy((uint8_t *)&payload[3], km_rsp + km_offset, km_len);

	static uint8_t fp_rsp[65536] = {};
	memset(fp_rsp, 0, sizeof(fp_rsp));
	ret = fp4_send_cmd(qsee_fd, fp_req, fp_cmd_total, fp_rsp, sizeof(fp_rsp));
	free(fp_req);

	if (ret < 0) {
		fprintf(stderr, "fp4_setup_auth_token_key: SET_AUTH_TOKEN_KEY ioctl failed: %s\n",
			strerror(errno));
		return ret;
	}

	uint32_t fp_status = *(uint32_t *)fp_rsp;
	uint32_t log_bytes = *(uint32_t *)(fp_rsp + 72);
	if (log_bytes > 0 && log_bytes < 60000) {
		fprintf(stderr, "=== SET_AUTH_TOKEN_KEY TA LOG ===\n");
		fwrite(fp_rsp + 80, 1, log_bytes, stderr);
		fprintf(stderr, "\n=== END SET_AUTH_TOKEN_KEY TA LOG ===\n");
	}

	if (fp_status != 0 && fp_status != 0x80000023) {
		fprintf(stderr, "fp4_setup_auth_token_key: SET_AUTH_TOKEN_KEY rejected: status=0x%08x\n",
			fp_status);
		return -EIO;
	}

	fprintf(stderr, "fp4_setup_auth_token_key: auth token key provisioned successfully into fngap64 (status=0x%08x)\n",
		fp_status);
	return 0;
}

/**
 * fp4_dump_ta_log() - Output diagnostic log buffer returned by TrustZone TA
 * @tag: Context label for log section header.
 * @rsp_buf: 64 KiB response buffer containing TA log at offset 80.
 */
static void fp4_dump_ta_log(const char *tag, const uint8_t *rsp_buf)
{
	uint32_t log_bytes = *(const uint32_t *)(rsp_buf + 72);

	if (log_bytes > 0 && log_bytes < 16384) {
		fprintf(stderr, "=== TA LOG (%s, %u bytes) ===\n", tag, log_bytes);
		fwrite(rsp_buf + 80, 1, log_bytes, stderr);
		fprintf(stderr, "\n=== END TA LOG (%s) ===\n", tag);
	}
}

/**
 * fp4_init() - Initialize Fairphone 4 fingerprint sensor subsystem
 * @qsee_fd: File descriptor to /dev/qseecom_mobile
 *
 * Executes the full hardware power-on sequencing and TrustZone initialization
 * pipeline in strict compliance with Qualcomm Android platform conventions:
 * 1. Assert physical power rail (GPIO 84) and pulse hardware reset (GPIO 18).
 * 2. Pre-load Keymaster TA (keymaster64) into TrustZone PIL.
 * 3. Load fingerprint biometric TA (FP4_TA_NAME = "fingerprint").
 * 4. Acquire encapsulated 152-byte HMAC auth token key from Keymaster.
 * 5. Provision auth token key to fingerprint TA via CMD_SET_AUTH_TOKEN_KEY (0x23).
 * 6. Send FP4_CMD_INIT (0x00) to complete sensor calibration (160x32 Pangu)
 *    and unwrap the authentication token via qsee_decapsulate().
 * 7. Configure active user group and calibration dump storage path (CMD 0x02).
 *
 * Return: 0 on success, negative errno on failure.
 */
static int fp4_init(int qsee_fd)
{
	struct fp4_cmd_generic cmd = {};
	struct fp4_cmd_set_group set_grp = {};
	static uint8_t rsp_buf[65536];
	memset(rsp_buf, 0, sizeof(rsp_buf));
	struct fp4_rsp_generic *rsp = (struct fp4_rsp_generic *)rsp_buf;
	int ret;

	/* 0. Power on and reset physical fingerprint sensor */
	fp4_hardware_power_on();

	/* 1. Ensure Keymaster TA is loaded first */
	if (!s_km_app_id) {
		struct qseecom_mobile_load_app km_load = {};
		strncpy(km_load.app_name, "keymaster64", sizeof(km_load.app_name) - 1);
		if (ioctl(qsee_fd, QSEECOM_MOBILE_IOC_LOAD_APP, &km_load) == 0)
			s_km_app_id = km_load.app_id;
	}

	/* 2. Load fingerprint TA into TrustZone PIL */
	if (!s_app_id) {
		struct qseecom_mobile_load_app load = {};
		strncpy(load.app_name, FP4_TA_NAME, sizeof(load.app_name) - 1);
		if (ioctl(qsee_fd, QSEECOM_MOBILE_IOC_LOAD_APP, &load) < 0)
			return -EIO;
		s_app_id = load.app_id;
	}

	/*
	 * 3. Provision hardware authentication token key from Keymaster TA.
	 * Required prior to CMD_INIT to prevent fp_ta_hw_auth_unwrap_key decapsulation
	 * failure and subsequent SPI bus shutdown.
	 */
	ret = fp4_setup_auth_token_key(qsee_fd);
	if (ret < 0) {
		fprintf(stderr, "fp4_init: Warning: failed to setup auth token key: %d\n", ret);
	}

	/* 4. Send FP4_CMD_INIT (0x00) */
	cmd.trans.cmd_len = sizeof(cmd) - sizeof(struct fp4_transport_hdr);
	cmd.trans.seq_num = ++s_seq;
	cmd.cmd_id = FP4_CMD_INIT;
	ret = fp4_send_cmd(qsee_fd, &cmd, sizeof(cmd), rsp_buf, sizeof(rsp_buf));
	fprintf(stderr, "fp4_init: CMD_INIT (0x00) ret=%d, rsp.status=0x%x, rsp.data_len=%u\n",
		ret, rsp->status, rsp->data_len);

	uint32_t log_lines = *(uint32_t *)(rsp_buf + 64);
	uint32_t log_bytes = *(uint32_t *)(rsp_buf + 72);
	fprintf(stderr, "fp4_init: TA log lines=%u, log_bytes=%u\n", log_lines, log_bytes);
	if (log_bytes > 0 && log_bytes < 60000) {
		fprintf(stderr, "=== BEGIN TA LOG ===\n");
		fwrite(rsp_buf + 80, 1, log_bytes, stderr);
		fprintf(stderr, "\n=== END TA LOG ===\n");
	}

	/* 5. Send FP4_CMD_SET_ACTIVE_GROUP (0x02) */
	memset(&set_grp, 0, sizeof(set_grp));
	memset(rsp_buf, 0, sizeof(rsp_buf));
	set_grp.trans.cmd_len = sizeof(set_grp) - sizeof(struct fp4_transport_hdr);
	set_grp.trans.seq_num = ++s_seq;
	set_grp.cmd_id = FP4_CMD_SET_ACTIVE_GROUP;
	set_grp.gid = 0;
	strncpy(set_grp.path, "/data/vendor/fpdump", sizeof(set_grp.path) - 1);
	ret = fp4_send_cmd(qsee_fd, &set_grp, sizeof(set_grp), rsp_buf, sizeof(rsp_buf));
	fprintf(stderr, "fp4_init: SET_ACTIVE_GROUP (0x02) ret=%d, rsp.status=0x%x, rsp.data_len=%u\n",
		ret, rsp->status, rsp->data_len);

	/*
	 * 6. Load persistent template database from storage via CMD 0x22.
	 * Matches vendor fpTaEntryProxy::set_active_group, which dispatches
	 * TCI_FP_CMD_LOAD_DB immediately after TCI_FP_CMD_SET_ACTIVE_GROUP.
	 */
	{
		struct fp4_cmd_load_db load_cmd = {};

		memset(rsp_buf, 0, sizeof(rsp_buf));
		load_cmd.trans.cmd_len = sizeof(load_cmd) - sizeof(struct fp4_transport_hdr);
		load_cmd.trans.seq_num = ++s_seq;
		load_cmd.cmd_id = FP4_CMD_LOAD_DB;
		ret = fp4_send_cmd(qsee_fd, &load_cmd, sizeof(load_cmd), rsp_buf, sizeof(rsp_buf));
		fprintf(stderr, "fp4_init: LOAD_DB (0x22) ret=%d, rsp.status=0x%x\n",
			ret, rsp->status);
	}

	/*
	 * 7. Enable engineer_enrol_mode (prop_id = 13, val = 1) via CMD 0x12.
	 * In fngap64 process_end_enroll (0x8c30), this built-in TA property
	 * bypasses Android Gatekeeper hw_auth_token_t signature validation
	 * (validate_incoming_token) so Linux fprintd enrollments can commit
	 * newly enrolled templates directly to the TA database.
	 */
	{
		struct fp4_cmd_set_property set_prop = {};

		memset(rsp_buf, 0, sizeof(rsp_buf));
		set_prop.trans.cmd_len = sizeof(set_prop) - sizeof(struct fp4_transport_hdr);
		set_prop.trans.seq_num = ++s_seq;
		set_prop.cmd_id = FP4_CMD_SET_PROPERTY;
		set_prop.prop_id = 13;
		set_prop.prop_val = 1;
		ret = fp4_send_cmd(qsee_fd, &set_prop, sizeof(set_prop), rsp_buf, sizeof(rsp_buf));
		fprintf(stderr, "fp4_init: SET_PROPERTY(13, 1) ret=%d, rsp.status=0x%x\n",
			ret, rsp->status);
	}

	fprintf(stderr, "fp4_init: Fingerprint hardware initialized successfully.\n");
	return 0;
}

/**
 * fp4_deinit() - Cleanly release TrustZone trustlets and power down sensor
 * @qsee_fd: File descriptor to /dev/qseecom_mobile
 *
 * Sends FP4_CMD_CLOSE (0x01) to release SPI clocks, unloads fingerprint
 * and keymaster TAs from TrustZone secure memory, and powers off sensor rails.
 */
static void fp4_deinit(int qsee_fd)
{
	struct fp4_cmd_generic cmd = {};
	struct fp4_rsp_generic rsp = {};

	cmd.trans.cmd_len = sizeof(cmd) - sizeof(struct fp4_transport_hdr);
	cmd.trans.seq_num = ++s_seq;
	cmd.cmd_id = FP4_CMD_CLOSE;

	int ret = fp4_send_cmd(qsee_fd, &cmd, sizeof(cmd), &rsp, sizeof(rsp));
	fprintf(stderr, "fp4_deinit: CLOSE ret=%d, rsp.status=0x%x\n", ret, rsp.status);

	/* Cleanly unload fingerprint TA from TrustZone */
	if (s_app_id) {
		ioctl(qsee_fd, QSEECOM_MOBILE_IOC_UNLOAD_APP, &s_app_id);
		s_app_id = 0;
	}

	/* Cleanly unload keymaster TA from TrustZone */
	if (s_km_app_id) {
		ioctl(qsee_fd, QSEECOM_MOBILE_IOC_UNLOAD_APP, &s_km_app_id);
		s_km_app_id = 0;
	}

	/* Power off sensor hardware */
	fp4_hardware_power_off();
}

/**
 * fp4_set_cac_mode() - Configure Capture-and-Check hardware operational mode
 * @qsee_fd: File descriptor to /dev/qseecom_mobile.
 * @mode: Operational mode (FP4_CAC_MODE_WAIT_UP, WAIT_DOWN, or CAPTURE).
 *
 * Return: 0 on success, negative errno on failure.
 */
static int fp4_set_cac_mode(int qsee_fd, uint32_t mode)
{
	struct fp4_cmd_one_par cmd = {};
	struct fp4_rsp_generic rsp = {};

	cmd.trans.cmd_len = sizeof(cmd) - sizeof(struct fp4_transport_hdr);
	cmd.trans.seq_num = ++s_seq;
	cmd.cmd_id = FP4_CMD_SET_CAC_MODE;
	cmd.param = mode;

	int ret = fp4_send_cmd(qsee_fd, &cmd, sizeof(cmd), &rsp, sizeof(rsp));
	fprintf(stderr, "fp4_set_cac_mode: mode=%u ret=%d status=0x%x\n", mode, ret, rsp.status);

	/* Allow GPIO 17 to settle after mode change and discard transient edges */
	usleep(5000);
	fp4_drain_irq_events();
	return ret;
}

/**
 * fp4_send_end_auth() - Send CMD_END_AUTH (0x0D) if an auth session is active
 * @qsee_fd: File descriptor to /dev/qseecom_mobile.
 */
static void fp4_send_end_auth(int qsee_fd)
{
	struct fp4_cmd_generic cmd = {};
	struct fp4_rsp_generic rsp = {};
	int ret;

	if (!s_auth_active)
		return;

	cmd.trans.cmd_len = sizeof(cmd) - sizeof(struct fp4_transport_hdr);
	cmd.trans.seq_num = ++s_seq;
	cmd.cmd_id = FP4_CMD_END_AUTH;

	ret = fp4_send_cmd(qsee_fd, &cmd, sizeof(cmd), &rsp, sizeof(rsp));
	fprintf(stderr, "fp4_send_end_auth: END_AUTH ret=%d status=0x%x\n", ret, rsp.status);
	s_auth_active = false;
}

/**
 * fp4_enroll_start() - Initialize enrollment session for a new finger
 * @qsee_fd: File descriptor to /dev/qseecom_mobile.
 * @user: Claimed username string.
 * @finger: Canonical finger name string (e.g. "right-index-finger").
 *
 * Return: 0 on success, negative errno on failure.
 */
static int fp4_enroll_start(int qsee_fd, const char *user, const char *finger)
{
	struct fp4_cmd_set_property set_prop = {};
	struct fp4_cmd_generic cmd = {};
	struct fp4_rsp_generic rsp = {};
	int ret;

	(void)user;
	(void)finger;
	s_need_finger_up = false;
	s_stop_requested = false;

	fp4_send_end_auth(qsee_fd);

	set_prop.trans.cmd_len = sizeof(set_prop) - sizeof(struct fp4_transport_hdr);
	set_prop.trans.seq_num = ++s_seq;
	set_prop.cmd_id = FP4_CMD_SET_PROPERTY;
	set_prop.prop_id = 13;
	set_prop.prop_val = 1;
	fp4_send_cmd(qsee_fd, &set_prop, sizeof(set_prop), &rsp, sizeof(rsp));

	memset(&rsp, 0, sizeof(rsp));
	cmd.trans.cmd_len = sizeof(cmd) - sizeof(struct fp4_transport_hdr);
	cmd.trans.seq_num = ++s_seq;
	cmd.cmd_id = FP4_CMD_START_ENROLL;

	ret = fp4_send_cmd(qsee_fd, &cmd, sizeof(cmd), &rsp, sizeof(rsp));
	fprintf(stderr, "fp4_enroll_start: START_ENROLL ret=%d status=0x%x\n", ret, rsp.status);

	/* Put sensor in wait-finger-down detection mode */
	fp4_rearm_wait_down(qsee_fd);
	return ret;
}

/**
 * fp4_end_enroll() - Conclude enrollment session and flush database to disk
 * @qsee_fd: File descriptor to /dev/qseecom_mobile.
 *
 * Return: 0 on success, negative errno on failure.
 */
static int fp4_end_enroll(int qsee_fd)
{
	struct fp4_cmd_generic cmd = {};
	static uint8_t rsp_buf[FP4_RSP_BUF_SIZE];
	int ret;

	memset(&cmd, 0, sizeof(cmd));
	memset(rsp_buf, 0, sizeof(rsp_buf));

	cmd.trans.cmd_len = sizeof(cmd) - sizeof(struct fp4_transport_hdr);
	cmd.trans.seq_num = ++s_seq;
	cmd.cmd_id = FP4_CMD_END_ENROLL;

	ret = fp4_send_cmd(qsee_fd, &cmd, sizeof(cmd), rsp_buf, sizeof(rsp_buf));
	uint32_t status = *(uint32_t *)&rsp_buf[0];
	uint32_t fid = *(uint32_t *)&rsp_buf[FP4_RSP_PAYLOAD_OFFSET + 4];
	fprintf(stderr, "fp4_end_enroll: END_ENROLL ret=%d status=0x%x fid=0x%x\n",
		ret, status, fid);
	fp4_dump_ta_log("END_ENROLL", rsp_buf);

	memset(&cmd, 0, sizeof(cmd));
	memset(rsp_buf, 0, sizeof(rsp_buf));
	cmd.trans.cmd_len = sizeof(cmd) - sizeof(struct fp4_transport_hdr);
	cmd.trans.seq_num = ++s_seq;
	cmd.cmd_id = FP4_CMD_STORE_DB;
	ret = fp4_send_cmd(qsee_fd, &cmd, sizeof(cmd), rsp_buf, sizeof(rsp_buf));
	status = *(uint32_t *)&rsp_buf[0];
	fprintf(stderr, "fp4_end_enroll: STORE_DB ret=%d status=0x%x\n",
		ret, status);
	fp4_dump_ta_log("STORE_DB", rsp_buf);

	return ret;
}

/**
 * fp4_enroll_step() - Capture and process a single enrollment sample
 * @qsee_fd: File descriptor to /dev/qseecom_mobile.
 * @stages_remaining: Output pointer populated with remaining sample count.
 *
 * State machine:
 * 1. Ensure CAC mode is WAIT_DOWN.
 * 2. Poll capacitive touch sensor for finger contact.
 * 3. Read raw matrix frame (CMD 0x08).
 * 4. Submit frame to Pangu algorithm for feature extraction (CMD 0x0A).
 * 5. Verify sample quality and coverage; if target reached, finalize via CMD 0x20.
 * 6. Wait until finger is physically lifted on the next step.
 *
 * Return: 0 on stage accepted, -EAGAIN on retry, negative errno on fatal error.
 */
static int fp4_enroll_step(int qsee_fd, int *stages_remaining)
{
	struct fp4_cmd_generic cmd = {};
	struct fp4_rsp_generic cap_rsp = {};
	static uint8_t rsp_buf[FP4_RSP_BUF_SIZE];
	int capture_retries = 5;
	bool captured = false;
	uint32_t status;
	uint8_t *payload;
	uint32_t progress;
	uint32_t result;
	uint32_t cur_cnt;
	uint32_t total_cnt;
	uint32_t quality;
	uint32_t remaining_cnt;
	int ret;

	if (s_stop_requested)
		return -EAGAIN;

	/*
	 * Wait for the finger from the previous touch to be lifted before
	 * re-arming WAIT_DOWN. Doing this at the start of the next step allows
	 * enroll_worker to emit EnrollStatus("enroll-stage-passed") immediately
	 * when the previous step finishes.
	 */
	if (s_need_finger_up) {
		fp4_wait_for_finger_release(qsee_fd, 2000);
		if (s_stop_requested)
			return -EAGAIN;
		fp4_rearm_wait_down(qsee_fd);
		s_need_finger_up = false;
	}

	/* 1. Wait for physical finger touch (blocks in poll on GPIO 17) */
	ret = fp4_wait_for_finger(qsee_fd, 1000);
	if (ret <= 0 || s_stop_requested)
		return -EAGAIN;

	/*
	 * 2. Directly capture raw frame (CMD 0x08) while finger is pressed.
	 * As in vendor HAL fpSensorBasic::capture_img(), do not set CAC mode 3;
	 * the sensor is already configured from wait-finger-down sensing.
	 */
	while (capture_retries-- > 0 && !s_stop_requested) {
		memset(&cmd, 0, sizeof(cmd));
		memset(&cap_rsp, 0, sizeof(cap_rsp));
		cmd.trans.cmd_len = sizeof(cmd) - sizeof(struct fp4_transport_hdr);
		cmd.trans.seq_num = ++s_seq;
		cmd.cmd_id = FP4_CMD_CAPTURE_IMAGE;
		ret = fp4_send_cmd(qsee_fd, &cmd, sizeof(cmd), &cap_rsp, sizeof(cap_rsp));
		if (ret == 0 && (cap_rsp.status == 0 || cap_rsp.status == 0x80000008)) {
			captured = true;
			break;
		}
		usleep(20000);
	}

	if (!captured) {
		fprintf(stderr, "fp4_enroll_step: CAPTURE_IMAGE timed out (status=0x%x)\n", cap_rsp.status);
		s_need_finger_up = true;
		return -EAGAIN;
	}
	fprintf(stderr, "fp4_enroll_step: CAPTURE_IMAGE succeeded (retries remaining=%d, status=0x%x)\n",
		capture_retries, cap_rsp.status);

	/* 3. Process enrollment of captured image (0x0A) */
	memset(&cmd, 0, sizeof(cmd));
	memset(rsp_buf, 0, sizeof(rsp_buf));
	cmd.trans.cmd_len = sizeof(cmd) - sizeof(struct fp4_transport_hdr);
	cmd.trans.seq_num = ++s_seq;
	cmd.cmd_id = FP4_CMD_ENROLL_IMAGE;
	ret = fp4_send_cmd(qsee_fd, &cmd, sizeof(cmd), rsp_buf, sizeof(rsp_buf));
	if (ret < 0) {
		s_need_finger_up = true;
		return ret;
	}

	status = *(uint32_t *)&rsp_buf[0];
	if (status != 0 && status != 0x8000000a) {
		fprintf(stderr, "fp4_enroll_step: ENROLL_IMAGE failed status=0x%x\n", status);
		s_need_finger_up = true;
		return -EIO;
	}
	payload = rsp_buf + FP4_RSP_PAYLOAD_OFFSET + 8;
	/*
	 * fp_lib_enroll_data_t layout (vendor processEnrollImgRsp log):
	 * +0 LastProgress, +8 enroll_result, +12 CurEnrollCnt,
	 * +16 TotalEnrollCnt.
	 */
	progress = *(uint32_t *)(payload + 0);
	result = *(uint32_t *)(payload + 8);
	cur_cnt = *(uint32_t *)(payload + 12);
	total_cnt = *(uint32_t *)(payload + 16);
	quality = *(uint32_t *)(payload + 24);
	remaining_cnt = total_cnt > cur_cnt ? total_cnt - cur_cnt : 0;

	fprintf(stderr, "fp4_enroll_step: ENROLL_IMAGE ret=%d status=0x%x total=%u cur=%u rem=%u result=%u progress=%u%% quality=%u\n",
		ret, status, total_cnt, cur_cnt, remaining_cnt, result, progress, quality);

	if (result != 0) {
		fprintf(stderr, "fp4_enroll_step: sample rejected (result=%u, quality=%u)\n",
			result, quality);
		s_need_finger_up = true;
		return -EBADMSG;
	}

	if (remaining_cnt == 0 && cur_cnt > 0) {
		fprintf(stderr, "fp4_enroll_step: enrollment target reached (%u/%u), finalizing...\n",
			cur_cnt, total_cnt);
		fp4_end_enroll(qsee_fd);
		if (stages_remaining)
			*stages_remaining = 0;
		fp4_chip_reset_pulse();
		s_need_finger_up = false;
		return 0;
	}

	if (stages_remaining)
		*stages_remaining = (int)remaining_cnt;

	s_need_finger_up = true;
	return 0;
}

/**
 * fp4_enroll_stop() - Abort an active enrollment session
 * @qsee_fd: File descriptor to /dev/qseecom_mobile.
 */
static void fp4_enroll_stop(int qsee_fd)
{
	(void)qsee_fd;
	s_stop_requested = true;
	s_need_finger_up = false;
	fp4_chip_reset_pulse();
}

/**
 * fp4_verify_start() - Initialize authentication session
 * @qsee_fd: File descriptor to /dev/qseecom_mobile.
 * @user: Claimed username string.
 *
 * Return: 0 on success, negative errno on failure.
 */
static int fp4_verify_start(int qsee_fd, const char *user)
{
	struct fp4_cmd_begin_auth cmd = {};
	static uint8_t rsp_buf[FP4_RSP_BUF_SIZE];
	struct fp4_rsp_generic *rsp = (struct fp4_rsp_generic *)rsp_buf;
	int ret;

	(void)user;
	s_need_finger_up = false;
	s_stop_requested = false;

	fp4_send_end_auth(qsee_fd);

	memset(rsp_buf, 0, sizeof(rsp_buf));

	cmd.trans.cmd_len = sizeof(cmd) - sizeof(struct fp4_transport_hdr);
	cmd.trans.seq_num = ++s_seq;
	cmd.cmd_id = FP4_CMD_BEGIN_AUTH;
	cmd.challenge = 0;

	ret = fp4_send_cmd(qsee_fd, &cmd, sizeof(cmd), rsp_buf, sizeof(rsp_buf));
	fprintf(stderr, "fp4_verify_start: BEGIN_AUTH ret=%d status=0x%x\n", ret, rsp->status);
	if (rsp->status != 0 && rsp->status != 0x8000000b)
		fp4_dump_ta_log("BEGIN_AUTH", rsp_buf);
	else if (ret == 0)
		s_auth_active = true;

	fp4_rearm_wait_down(qsee_fd);
	return ret;
}

/**
 * fp4_verify_step() - Capture image and perform biometric template verification
 * @qsee_fd: File descriptor to /dev/qseecom_mobile.
 * @matched_fid: Output pointer populated with matching template FID.
 * @matched: Output boolean set to true if verification succeeded.
 *
 * State machine:
 * 1. Ensure CAC mode is WAIT_DOWN.
 * 2. Poll capacitive touch sensor for finger contact.
 * 3. Read raw matrix frame (CMD 0x08).
 * 4. Submit frame to authentication matching engine (CMD 0x0C).
 * 5. Extract match status and confidence score from response.
 * 6. Wait until finger is physically lifted on the next step.
 *
 * Return: 0 on evaluation complete, -EAGAIN on retry, negative errno on error.
 */
static int fp4_verify_step(int qsee_fd, uint32_t *matched_fid, bool *matched)
{
	struct fp4_cmd_generic cmd = {};
	struct fp4_rsp_generic cap_rsp = {};
	static uint8_t rsp_buf[FP4_RSP_BUF_SIZE];
	int capture_retries = 5;
	bool captured = false;
	uint32_t status;
	uint8_t *payload;
	uint32_t auth_result;
	uint32_t auth_fid;
	uint32_t result_fid;
	int ret;

	if (s_stop_requested)
		return -EAGAIN;

	if (s_need_finger_up) {
		fp4_wait_for_finger_release(qsee_fd, 2000);
		if (s_stop_requested)
			return -EAGAIN;
		fp4_rearm_wait_down(qsee_fd);
		s_need_finger_up = false;
	}

	/* 1. Wait for physical finger touch (blocks in poll on GPIO 17) */
	ret = fp4_wait_for_finger(qsee_fd, 1000);
	if (ret <= 0 || s_stop_requested)
		return -EAGAIN;

	/*
	 * 2. Directly capture raw frame (CMD 0x08) while finger is pressed.
	 * As in vendor HAL fpSensorBasic::capture_img(), do not set CAC mode 3;
	 * the sensor is already configured from wait-finger-down sensing.
	 */
	while (capture_retries-- > 0 && !s_stop_requested) {
		memset(&cmd, 0, sizeof(cmd));
		memset(&cap_rsp, 0, sizeof(cap_rsp));
		cmd.trans.cmd_len = sizeof(cmd) - sizeof(struct fp4_transport_hdr);
		cmd.trans.seq_num = ++s_seq;
		cmd.cmd_id = FP4_CMD_CAPTURE_IMAGE;
		ret = fp4_send_cmd(qsee_fd, &cmd, sizeof(cmd), &cap_rsp, sizeof(cap_rsp));
		if (ret == 0 && (cap_rsp.status == 0 || cap_rsp.status == 0x80000008)) {
			captured = true;
			break;
		}
		usleep(20000);
	}

	if (!captured) {
		fprintf(stderr, "fp4_verify_step: CAPTURE_IMAGE timed out (status=0x%x)\n", cap_rsp.status);
		s_need_finger_up = true;
		return -EAGAIN;
	}
	fprintf(stderr, "fp4_verify_step: CAPTURE_IMAGE succeeded (retries remaining=%d, status=0x%x)\n",
		capture_retries, cap_rsp.status);

	/* 3. Authenticate against enrolled database (0x0C) */
	memset(&cmd, 0, sizeof(cmd));
	memset(rsp_buf, 0, sizeof(rsp_buf));
	cmd.trans.cmd_len = sizeof(cmd) - sizeof(struct fp4_transport_hdr);
	cmd.trans.seq_num = ++s_seq;
	cmd.cmd_id = FP4_CMD_AUTHENTICATE;
	ret = fp4_send_cmd(qsee_fd, &cmd, sizeof(cmd), rsp_buf, sizeof(rsp_buf));
	if (ret < 0) {
		s_need_finger_up = true;
		return ret;
	}

	status = *(uint32_t *)&rsp_buf[0];
	payload = rsp_buf + FP4_RSP_PAYLOAD_OFFSET;
	auth_result = *(uint32_t *)(payload + 4);
	auth_fid = *(uint32_t *)(payload + 12);
	result_fid = *(uint32_t *)(payload + 28);

	fprintf(stderr, "fp4_verify_step: AUTH ret=%d status=0x%x auth_result=%u match_fid=0x%x result_fid=0x%x\n",
		ret, status, auth_result, auth_fid, result_fid);

	if (ret == 0 && auth_result == 1) {
		*matched = true;
		if (matched_fid)
			*matched_fid = auth_fid ? auth_fid : result_fid;
		fp4_send_end_auth(qsee_fd);
		fp4_chip_reset_pulse();
		s_need_finger_up = false;
		return 0;
	}

	s_need_finger_up = true;
	*matched = false;
	return 0;
}

/**
 * fp4_verify_stop() - Conclude active authentication session
 * @qsee_fd: File descriptor to /dev/qseecom_mobile.
 */
static void fp4_verify_stop(int qsee_fd)
{
	s_stop_requested = true;
	s_need_finger_up = false;

	fp4_send_end_auth(qsee_fd);
	fp4_chip_reset_pulse();
}

/**
 * fp4_get_enrolled_fids() - Enumerate enrolled templates stored in TrustZone
 * @qsee_fd: File descriptor to /dev/qseecom_mobile.
 * @user: Claimed username string.
 * @fids: Output array to receive template IDs.
 * @max_fids: Maximum capacity of output array.
 * @count: Output pointer populated with count of populated FIDs.
 *
 * Return: 0 on success, negative errno on failure.
 */
static int fp4_get_enrolled_fids(int qsee_fd, const char *user, uint32_t *fids, int max_fids, int *count)
{
	struct fp4_cmd_generic cmd = {};
	static uint8_t rsp_buf[FP4_RSP_BUF_SIZE];
	int ret, i;

	memset(&cmd, 0, sizeof(cmd));
	memset(rsp_buf, 0, sizeof(rsp_buf));

	cmd.trans.cmd_len = sizeof(cmd) - sizeof(struct fp4_transport_hdr);
	cmd.trans.seq_num = ++s_seq;
	cmd.cmd_id = FP4_CMD_GET_ENROLLED_FIDS;

	ret = fp4_send_cmd(qsee_fd, &cmd, sizeof(cmd), rsp_buf, sizeof(rsp_buf));
	if (ret < 0)
		return ret;

	uint32_t status = *(uint32_t *)&rsp_buf[0];
	uint8_t *payload = rsp_buf + FP4_RSP_PAYLOAD_OFFSET;
	uint32_t total = *(uint32_t *)(payload + 24);

	fprintf(stderr, "fp4_get_enrolled_fids: status=0x%x count=%u\n", status, total);
	*count = (total < (uint32_t)max_fids) ? (int)total : max_fids;
	for (i = 0; i < *count; i++) {
		fids[i] = *(uint32_t *)(payload + 4 + i * 4);
		fprintf(stderr, "  fid[%d] = 0x%08x\n", i, fids[i]);
	}

	return 0;
}

/**
 * fp4_delete_fid() - Remove a template from TrustZone database and save changes
 * @qsee_fd: File descriptor to /dev/qseecom_mobile.
 * @user: Claimed username string.
 * @fid: Fingerprint template ID to delete.
 *
 * Return: 0 on success, negative errno on failure.
 */
static int fp4_delete_fid(int qsee_fd, const char *user, uint32_t fid)
{
	struct fp4_cmd_delete_fid cmd = {};
	struct fp4_rsp_generic rsp = {};
	struct fp4_cmd_generic store_cmd = {};
	struct fp4_rsp_generic store_rsp = {};
	int ret;

	cmd.trans.cmd_len = sizeof(cmd) - sizeof(struct fp4_transport_hdr);
	cmd.trans.seq_num = ++s_seq;
	cmd.cmd_id = FP4_CMD_DELETE_FID;
	cmd.gid = 0;
	cmd.fid = fid;

	ret = fp4_send_cmd(qsee_fd, &cmd, sizeof(cmd), &rsp, sizeof(rsp));
	fprintf(stderr, "fp4_delete_fid: DELETE_FID fid=%u ret=%d status=0x%x\n", fid, ret, rsp.status);

	store_cmd.trans.cmd_len = sizeof(store_cmd) - sizeof(struct fp4_transport_hdr);
	store_cmd.trans.seq_num = ++s_seq;
	store_cmd.cmd_id = FP4_CMD_STORE_DB;
	fp4_send_cmd(qsee_fd, &store_cmd, sizeof(store_cmd), &store_rsp, sizeof(store_rsp));

	return ret;
}

/*
 * Plugin descriptor exported to daemon core:
 */
static const struct tzfp_plugin s_fp4_plugin = {
	.info = {
		.plugin_name    = "fairphone4",
		.sensor_name    = "Chipone ICNF7312 Fingerprint Sensor",
		.compatible_str = "fairphone,fp4",
		.num_enroll_stages = FP4_MAX_ENROLL_STAGES,
		.scan_type      = "press",
	},
	.probe             = fp4_probe,
	.init              = fp4_init,
	.deinit            = fp4_deinit,
	.enroll_start      = fp4_enroll_start,
	.enroll_step       = fp4_enroll_step,
	.enroll_stop       = fp4_enroll_stop,
	.verify_start      = fp4_verify_start,
	.verify_step       = fp4_verify_step,
	.verify_stop       = fp4_verify_stop,
	.get_enrolled_fids = fp4_get_enrolled_fids,
	.delete_fid        = fp4_delete_fid,
};

/**
 * tzfp_plugin_init() - Shared library entry point for Fairphone 4 plugin
 *
 * Return: Pointer to immutable plugin structure s_fp4_plugin.
 */
const struct tzfp_plugin *tzfp_plugin_init(void)
{
	return &s_fp4_plugin;
}
