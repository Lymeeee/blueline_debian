/* SPDX-License-Identifier: GPL-2.0-or-later */
/*
 * tz-qsee-fingerprintd: Google Pixel 3 (blueline / SDM845) FPC1270 Plugin
 *
 * Drives the rear capacitive FPC1270 (fpc,fpc1020) sensor via:
 *   - /dev/gpiochip2 (TLMM): GPIO 7 (RST), GPIO 121 (IRQ, rising-edge)
 *   - /dev/qseecom_mobile:   fpctzappfingerprint TA using SEND_MODIFIED_CMD
 *     (64-byte QSEECom header with 32-bit phys_addr patched at offset 4)
 */

#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <glib.h>
#include <linux/gpio.h>
#include <poll.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/eventfd.h>
#include <sys/ioctl.h>
#include <unistd.h>

#include "tzfp_plugin.h"
#include "uapi/qseecom_mobile.h"

#define BLUELINE_GPIOCHIP_FALLBACK	"/dev/gpiochip2"
#define BLUELINE_GPIO_RST	7
#define BLUELINE_GPIO_IRQ	121

#define FPC_TA_NAME		"fpctzappfingerprint"
#define KM_TA_NAME		"keymaster64"
#define FPC_DB_PATH		"/var/lib/tz-qsee-fingerprintd/templates/user.db"
#define FPC_DEFAULT_GID		1000U
#define FPC_STD_BUF_SIZE	0x58U /* 88 bytes, matches stock fpc HAL */

/* Keymaster4 + Gatekeeper TA command IDs (keymaster64 on SDM845) */
#define KM_CMD_GET_AUTH_TOKEN_KEY	0x205U
#define KM_CMD_GET_HMAC_SHARING_PARAMS	0x20eU
#define KM_CMD_COMPUTE_SHARING_HMAC	0x20fU
#define KM_CMD_GK_ENROLL		0x1001U
#define KM_CMD_GK_VERIFY		0x1002U

/* FPC TA command groups and IDs (from Pixel 3 fingerprint@2.1-service.fpc) */
#define FPC_GRP_DB		2U
#define FPC_CMD_DB_LOAD		11U
#define FPC_CMD_DB_STORE	12U

#define FPC_GRP_KEYMASTER	3U
#define FPC_CMD_GET_ENROL_CHALLENGE	2U
#define FPC_CMD_AUTHORIZE_ENROL		3U
#define FPC_CMD_SET_AUTH_TOKEN_KEY	5U

#define FPC_GRP_SYS		9U
#define FPC_CMD_GET_BUILD_INFO	2U

#define FPC_GRP_SENSOR		10U
#define FPC_CMD_SENSOR_INIT		0U
#define FPC_CMD_CHECK_FINGER_LOST	1U
#define FPC_CMD_WAIT_FINGER_LOST_SETUP	2U
#define FPC_CMD_WAIT_FINGER_DOWN_SETUP	3U
#define FPC_CMD_CAPTURE_IMAGE		4U
#define FPC_CMD_DEEP_SLEEP		5U

#define FPC_GRP_BIO		11U
#define FPC_CMD_BEGIN_ENROL		0U
#define FPC_CMD_ENROL			1U
#define FPC_CMD_END_ENROL		2U
#define FPC_CMD_IDENTIFY		3U
#define FPC_CMD_UPDATE_TEMPLATE		4U
#define FPC_CMD_LOAD_EMPTY_DB		6U
#define FPC_CMD_GET_IDS			7U
#define FPC_CMD_DELETE_TEMPLATE		8U
#define FPC_CMD_SET_GID			9U
#define FPC_CMD_GET_DB_ID		10U

#define FPC_GRP_DEBUG		12U
#define FPC_CMD_GET_TA_LOG	0U

#define FPC_CAPTURE_RETRY	0x107
#define FPC_ENROL_PROGRESS	271	/* 0x10f: sample accepted, more taps needed */
#define FPC_ENROL_LOW_COVERAGE	275	/* 0x113: partial/duplicate area, still progressed */

struct fpc_state {
	uint32_t app_id;
	uint32_t km_app_id;
	uint8_t gk_handle[128];
	uint32_t gk_handle_len;
	bool km_ready;
	int chip_fd;
	int rst_fd;
	int irq_fd;
	int cancel_fd;
	bool armed_for_touch;
	bool wait_finger_lift;
};

static struct fpc_state s_fpc = {
	.app_id = 0,
	.chip_fd = -1,
	.rst_fd = -1,
	.irq_fd = -1,
	.cancel_fd = -1,
};

static int open_tlmm_gpiochip(void)
{
	DIR *dir = opendir("/dev");
	struct dirent *ent;
	char path[64];

	if (dir) {
		while ((ent = readdir(dir)) != NULL) {
			struct gpiochip_info info;
			int fd;

			if (strncmp(ent->d_name, "gpiochip", 8) != 0)
				continue;
			snprintf(path, sizeof(path), "/dev/%s", ent->d_name);
			fd = open(path, O_RDWR | O_CLOEXEC);
			if (fd < 0)
				continue;
			memset(&info, 0, sizeof(info));
			if (ioctl(fd, GPIO_GET_CHIPINFO_IOCTL, &info) == 0 &&
			    (strstr(info.label, "1000000.pinctrl") ||
			     strstr(info.label, "pinctrl") ||
			     info.lines >= 150)) {
				g_message("blueline_fpc: using TLMM GPIO chip %s (label='%s', lines=%u)",
					  path, info.label, info.lines);
				closedir(dir);
				return fd;
			}
			close(fd);
		}
		closedir(dir);
	}

	return open(BLUELINE_GPIOCHIP_FALLBACK, O_RDWR | O_CLOEXEC);
}

static void cancel_drain(void)
{
	uint64_t val;

	if (s_fpc.cancel_fd < 0)
		return;
	while (read(s_fpc.cancel_fd, &val, sizeof(val)) > 0)
		;
}

static void blueline_cancel(void)
{
	uint64_t one = 1;

	if (s_fpc.cancel_fd >= 0) {
		ssize_t unused = write(s_fpc.cancel_fd, &one, sizeof(one));
		(void)unused;
	}
}

static int gpio_open_lines(void)
{
	struct gpio_v2_line_request req;

	if (s_fpc.chip_fd >= 0)
		return 0;

	s_fpc.chip_fd = open_tlmm_gpiochip();
	if (s_fpc.chip_fd < 0) {
		g_warning("blueline_fpc: failed to open TLMM gpiochip: %s",
			  strerror(errno));
		return -errno;
	}

	s_fpc.cancel_fd = eventfd(0, EFD_NONBLOCK | EFD_CLOEXEC);
	if (s_fpc.cancel_fd < 0) {
		g_warning("blueline_fpc: failed to create cancel eventfd: %s",
			  strerror(errno));
		close(s_fpc.chip_fd);
		s_fpc.chip_fd = -1;
		return -errno;
	}

	/* Request GPIO 7 as output (RST) */
	memset(&req, 0, sizeof(req));
	req.offsets[0] = BLUELINE_GPIO_RST;
	req.num_lines = 1;
	req.config.flags = GPIO_V2_LINE_FLAG_OUTPUT;
	snprintf(req.consumer, sizeof(req.consumer), "fpc-rst");
	if (ioctl(s_fpc.chip_fd, GPIO_V2_GET_LINE_IOCTL, &req) < 0) {
		g_warning("blueline_fpc: failed to request RST GPIO %d: %s",
			  BLUELINE_GPIO_RST, strerror(errno));
		close(s_fpc.cancel_fd);
		close(s_fpc.chip_fd);
		s_fpc.cancel_fd = -1;
		s_fpc.chip_fd = -1;
		return -errno;
	}
	s_fpc.rst_fd = req.fd;

	/* Request GPIO 121 as input with rising-edge events (IRQ) */
	memset(&req, 0, sizeof(req));
	req.offsets[0] = BLUELINE_GPIO_IRQ;
	req.num_lines = 1;
	req.config.flags = GPIO_V2_LINE_FLAG_INPUT | GPIO_V2_LINE_FLAG_EDGE_RISING;
	snprintf(req.consumer, sizeof(req.consumer), "fpc-irq");
	if (ioctl(s_fpc.chip_fd, GPIO_V2_GET_LINE_IOCTL, &req) < 0) {
		g_warning("blueline_fpc: failed to request IRQ GPIO %d: %s",
			  BLUELINE_GPIO_IRQ, strerror(errno));
		close(s_fpc.rst_fd);
		close(s_fpc.cancel_fd);
		close(s_fpc.chip_fd);
		s_fpc.rst_fd = -1;
		s_fpc.cancel_fd = -1;
		s_fpc.chip_fd = -1;
		return -errno;
	}
	s_fpc.irq_fd = req.fd;
	return 0;
}

static void gpio_close_lines(void)
{
	if (s_fpc.irq_fd >= 0) {
		close(s_fpc.irq_fd);
		s_fpc.irq_fd = -1;
	}
	if (s_fpc.rst_fd >= 0) {
		close(s_fpc.rst_fd);
		s_fpc.rst_fd = -1;
	}
	if (s_fpc.cancel_fd >= 0) {
		close(s_fpc.cancel_fd);
		s_fpc.cancel_fd = -1;
	}
	if (s_fpc.chip_fd >= 0) {
		close(s_fpc.chip_fd);
		s_fpc.chip_fd = -1;
	}
}

static void gpio_drain_irq(void)
{
	struct pollfd pfd = { .fd = s_fpc.irq_fd, .events = POLLIN };
	struct gpio_v2_line_event ev;

	while (poll(&pfd, 1, 0) > 0 && (pfd.revents & POLLIN)) {
		if (read(s_fpc.irq_fd, &ev, sizeof(ev)) <= 0)
			break;
	}
}

static int gpio_get_irq(void)
{
	struct gpio_v2_line_values vals = { .bits = 0, .mask = 1 };

	if (ioctl(s_fpc.irq_fd, GPIO_V2_LINE_GET_VALUES_IOCTL, &vals) < 0)
		return -errno;
	return (int)(vals.bits & 1);
}

static int gpio_hw_reset(void)
{
	struct gpio_v2_line_values vals = { .mask = 1 };

	vals.bits = 0;
	if (ioctl(s_fpc.rst_fd, GPIO_V2_LINE_SET_VALUES_IOCTL, &vals) < 0)
		return -errno;
	usleep(10000);

	vals.bits = 1;
	if (ioctl(s_fpc.rst_fd, GPIO_V2_LINE_SET_VALUES_IOCTL, &vals) < 0)
		return -errno;
	usleep(10000);

	gpio_drain_irq();
	g_message("blueline_fpc: hardware reset complete (IRQ=%d)", gpio_get_irq());
	return 0;
}

static int fpc_send_buf(int qsee_fd, void *buf, uint32_t len, int32_t *out_ta_status)
{
	uint8_t req[64] = {0};
	uint8_t rsp[64] = {0};
	struct qseecom_mobile_send_modified_cmd cmd = {0};
	int32_t qsee_status = 0;
	int32_t ta_status = 0;

	if (len < 12)
		return -EINVAL;

	/* Clear TA response field at offset 8 before sending */
	memset((uint8_t *)buf + 8, 0, sizeof(int32_t));
	memcpy(req, &len, sizeof(uint32_t));

	cmd.app_id = s_fpc.app_id;
	cmd.req_len = sizeof(req);
	cmd.req_ptr = (uint64_t)(uintptr_t)req;
	cmd.rsp_len = sizeof(rsp);
	cmd.rsp_ptr = (uint64_t)(uintptr_t)rsp;
	cmd.shared_len = len;
	cmd.patch_offset = 4;
	cmd.shared_ptr = (uint64_t)(uintptr_t)buf;

	if (ioctl(qsee_fd, QSEECOM_MOBILE_IOC_SEND_MODIFIED_CMD, &cmd) < 0) {
		g_warning("blueline_fpc: SEND_MODIFIED_CMD ioctl failed: %s", strerror(errno));
		return -errno;
	}

	memcpy(&qsee_status, rsp, sizeof(qsee_status));
	memcpy(&ta_status, (uint8_t *)buf + 8, sizeof(ta_status));
	if (out_ta_status)
		*out_ta_status = ta_status;

	if (qsee_status != 0) {
		g_warning("blueline_fpc: QSEE wrapper returned status=%d", qsee_status);
		return -EIO;
	}
	return 0;
}

static int fpc_cmd88(int qsee_fd, uint32_t grp, uint32_t cmd,
		     uint32_t arg3, uint32_t *out_w3, int32_t *out_ta_status)
{
	uint8_t buf[FPC_STD_BUF_SIZE] = {0};
	int32_t ta_st = 0;
	int ret;

	memcpy(buf + 0, &grp, 4);
	memcpy(buf + 4, &cmd, 4);
	memcpy(buf + 12, &arg3, 4);

	ret = fpc_send_buf(qsee_fd, buf, sizeof(buf), &ta_st);
	if (out_ta_status)
		*out_ta_status = ta_st;
	if (ret < 0)
		return ret;
	if (out_w3)
		memcpy(out_w3, buf + 12, 4);
	return 0;
}

static int fpc_db_cmd(int qsee_fd, uint32_t cmd_id, const char *path)
{
	uint32_t path_len = (uint32_t)strlen(path) + 1;
	uint32_t total = 16 + path_len;
	uint8_t *buf = calloc(1, total);
	uint32_t grp = FPC_GRP_DB;
	int32_t ta_st = 0;
	int ret;

	if (!buf)
		return -ENOMEM;

	memcpy(buf + 0, &grp, 4);
	memcpy(buf + 4, &cmd_id, 4);
	memcpy(buf + 12, &path_len, 4);
	memcpy(buf + 16, path, path_len);

	ret = fpc_send_buf(qsee_fd, buf, total, &ta_st);
	free(buf);
	if (ret < 0)
		return ret;
	return ta_st;
}

static void fpc_store_db(int qsee_fd)
{
	int st = fpc_db_cmd(qsee_fd, FPC_CMD_DB_STORE, FPC_DB_PATH);

	if (st != 0)
		g_warning("blueline_fpc: store_template_db('%s') returned %d", FPC_DB_PATH, st);
	else
		g_message("blueline_fpc: stored template DB to %s", FPC_DB_PATH);
}

static int fpc_wait_for_touch(int qsee_fd, int timeout_ms)
{
	struct pollfd pfds[2] = {
		{ .fd = s_fpc.irq_fd, .events = POLLIN },
		{ .fd = s_fpc.cancel_fd, .events = POLLIN },
	};
	int32_t ta_st = 0;
	int ret;

	/* If previous step just captured a finger, wait briefly for lift (cancellable) */
	if (s_fpc.wait_finger_lift) {
		ret = fpc_cmd88(qsee_fd, FPC_GRP_SENSOR, FPC_CMD_CHECK_FINGER_LOST, 0, NULL, &ta_st);
		if (ret == 0 && ta_st == 0) {
			s_fpc.wait_finger_lift = false;
			s_fpc.armed_for_touch = false;
		} else {
			struct pollfd cpfd = { .fd = s_fpc.cancel_fd, .events = POLLIN };
			if (poll(&cpfd, 1, 50) > 0 && (cpfd.revents & POLLIN)) {
				cancel_drain();
				return -ECANCELED;
			}
			return -EAGAIN;
		}
	}

	if (!s_fpc.armed_for_touch) {
		ret = fpc_cmd88(qsee_fd, FPC_GRP_SENSOR, FPC_CMD_WAIT_FINGER_DOWN_SETUP,
				0, NULL, &ta_st);
		if (ret < 0 || ta_st != 0) {
			g_warning("blueline_fpc: WAIT_FINGER_DOWN_SETUP failed (ret=%d ta=%d)",
				  ret, ta_st);
			return -EIO;
		}
		/* Drain any stale edge generated while arming WAIT_FINGER_DOWN_SETUP */
		usleep(20000);
		gpio_drain_irq();
		s_fpc.armed_for_touch = true;
	}

	/* Check if already cancelled before blocking */
	if (poll(&pfds[1], 1, 0) > 0 && (pfds[1].revents & POLLIN)) {
		cancel_drain();
		return -ECANCELED;
	}

	/* Check if IRQ is already high or block until rising edge / cancel */
	if (gpio_get_irq() <= 0) {
		ret = poll(pfds, 2, timeout_ms);
		if (ret == 0)
			return -EAGAIN;
		if (ret < 0)
			return (errno == EINTR) ? -EAGAIN : -errno;
		if (pfds[1].revents & POLLIN) {
			cancel_drain();
			return -ECANCELED;
		}
		gpio_drain_irq();
	}

	s_fpc.armed_for_touch = false;
	return 0;
}

static bool blueline_probe(int qsee_fd)
{
	struct qseecom_mobile_load_app req = {0};

	snprintf(req.app_name, sizeof(req.app_name), "%s", FPC_TA_NAME);
	if (ioctl(qsee_fd, QSEECOM_MOBILE_IOC_LOAD_APP, &req) < 0) {
		g_warning("blueline_fpc: probe failed to load %s: %s",
			  FPC_TA_NAME, strerror(errno));
		return false;
	}
	s_fpc.app_id = req.app_id;
	g_message("blueline_fpc: probed %s (app_id=%u)", FPC_TA_NAME, s_fpc.app_id);
	return true;
}

/* ---- Keymaster4 + Gatekeeper HAT signing helpers ---- */

static const char *const GK_LOCAL_PW = "blueline_pin";

static int km_send_cmd(int qsee_fd, const void *req, uint32_t req_len,
		       void *rsp, uint32_t rsp_len)
{
	struct qseecom_mobile_send_cmd sc;

	memset(&sc, 0, sizeof(sc));
	sc.app_id = s_fpc.km_app_id;
	sc.req_len = req_len;
	sc.req_ptr = (uint64_t)(uintptr_t)req;
	sc.rsp_len = rsp_len;
	sc.rsp_ptr = (uint64_t)(uintptr_t)rsp;

	if (ioctl(qsee_fd, QSEECOM_MOBILE_IOC_SEND_CMD, &sc) < 0)
		return -errno;
	return 0;
}

static int blueline_km_init(int qsee_fd)
{
	struct qseecom_mobile_load_app load;
	uint8_t req[256];
	uint8_t rsp[4096];
	int32_t st = -1;
	uint32_t cmd;
	uint32_t hoff = 0, hlen = 0;
	uint32_t pw_len = (uint32_t)strlen(GK_LOCAL_PW);
	int ret;

	if (s_fpc.km_ready)
		return 0;

	if (s_fpc.km_app_id == 0) {
		memset(&load, 0, sizeof(load));
		snprintf(load.app_name, sizeof(load.app_name), "%s", KM_TA_NAME);
		if (ioctl(qsee_fd, QSEECOM_MOBILE_IOC_LOAD_APP, &load) < 0) {
			g_warning("blueline_fpc: failed to load %s TA: %s",
				  KM_TA_NAME, strerror(errno));
			return -errno;
		}
		s_fpc.km_app_id = load.app_id;
		g_message("blueline_fpc: loaded %s TA (app_id=%u)",
			  KM_TA_NAME, s_fpc.km_app_id);
	}

	/* 1. GET_HMAC_SHARING_PARAMS (0x20e) -> 64-byte params at rsp + 4 */
	cmd = KM_CMD_GET_HMAC_SHARING_PARAMS;
	memset(rsp, 0, 512);
	ret = km_send_cmd(qsee_fd, &cmd, sizeof(cmd), rsp, 512);
	memcpy(&st, rsp, 4);
	if (ret < 0 || st != 0) {
		g_warning("blueline_fpc: KM GET_HMAC_SHARING_PARAMS failed (ret=%d st=%d)", ret, st);
		return -EIO;
	}

	/* 2. COMPUTE_SHARING_HMAC (0x20f): {cmd, offset=12, count=1} + params64 */
	memset(req, 0, sizeof(req));
	*(uint32_t *)(req + 0) = KM_CMD_COMPUTE_SHARING_HMAC;
	*(uint32_t *)(req + 4) = 12U;
	*(uint32_t *)(req + 8) = 1U;
	memcpy(req + 12, rsp + 4, 64);
	memset(rsp, 0, 512);
	ret = km_send_cmd(qsee_fd, req, 76, rsp, 512);
	memcpy(&st, rsp, 4);
	if (ret < 0 || st != 0) {
		g_warning("blueline_fpc: KM COMPUTE_SHARING_HMAC failed (ret=%d st=%d)", ret, st);
		return -EIO;
	}

	/* 2b. KEYMASTER_GET_AUTH_TOKEN_KEY (0x205, HW_AUTH_FINGERPRINT=2) -> FPC (3, 5) */
	memset(req, 0, 64);
	*(uint32_t *)(req + 0) = KM_CMD_GET_AUTH_TOKEN_KEY;
	*(uint32_t *)(req + 4) = 2U; /* HW_AUTH_FINGERPRINT */
	memset(rsp, 0, 960);
	ret = km_send_cmd(qsee_fd, req, 64, rsp, 960);
	memcpy(&st, rsp + 0, 4);
	{
		uint32_t koff = 0, klen = 0;
		memcpy(&koff, rsp + 4, 4);
		memcpy(&klen, rsp + 8, 4);
		if (ret == 0 && st == 0 && klen > 0 && koff + klen <= 960U) {
			uint8_t *kbuf = calloc(1, 16U + klen);
			if (kbuf) {
				int32_t fta = -1;
				*(uint32_t *)(kbuf + 0) = FPC_GRP_KEYMASTER;
				*(uint32_t *)(kbuf + 4) = FPC_CMD_SET_AUTH_TOKEN_KEY;
				*(uint32_t *)(kbuf + 12) = klen;
				memcpy(kbuf + 16, rsp + koff, klen);
				ret = fpc_send_buf(qsee_fd, kbuf, 16U + klen, &fta);
				g_message("blueline_fpc: SET_AUTH_TOKEN_KEY (len=%u) ret=%d ta=%d",
					  klen, ret, fta);
				free(kbuf);
			}
		} else {
			g_warning("blueline_fpc: KM_GET_AUTH_TOKEN_KEY failed (ret=%d st=%d koff=%u klen=%u)",
				  ret, st, koff, klen);
		}
	}

	/* 3. GK_ENROLL (0x1001) to obtain a valid Gatekeeper password handle */
	memset(req, 0, sizeof(req));
	*(uint32_t *)(req + 0) = KM_CMD_GK_ENROLL;
	*(uint32_t *)(req + 4) = 0U; /* uid */
	*(uint32_t *)(req + 24) = 32U; /* desired_pw_offset */
	*(uint32_t *)(req + 28) = pw_len;
	memcpy(req + 32, GK_LOCAL_PW, pw_len);
	memset(rsp, 0, sizeof(rsp));
	ret = km_send_cmd(qsee_fd, req, 32U + pw_len, rsp, sizeof(rsp));
	memcpy(&st, rsp + 0, 4);
	memcpy(&hoff, rsp + 4, 4);
	memcpy(&hlen, rsp + 8, 4);
	if (ret < 0 || st != 0 || hlen == 0 || hlen > sizeof(s_fpc.gk_handle) ||
	    hoff + hlen > sizeof(rsp)) {
		g_warning("blueline_fpc: GK_ENROLL failed (ret=%d st=%d hoff=%u hlen=%u)",
			  ret, st, hoff, hlen);
		return -EIO;
	}

	memcpy(s_fpc.gk_handle, rsp + hoff, hlen);
	s_fpc.gk_handle_len = hlen;
	s_fpc.km_ready = true;
	g_message("blueline_fpc: Keymaster4 HMAC + Gatekeeper handle ready (len=%u)", hlen);
	return 0;
}

static int blueline_authorize_enrol(int qsee_fd)
{
	uint8_t fbuf[128];
	uint8_t req[256];
	uint8_t rsp[4096];
	int32_t ta_st = -1;
	int32_t st = -1;
	uint64_t challenge = 0;
	uint32_t toff = 0, tlen = 0;
	uint32_t pw_len = (uint32_t)strlen(GK_LOCAL_PW);
	int ret;

	if (!s_fpc.km_ready && blueline_km_init(qsee_fd) != 0)
		return -EIO;

	/* 1. Get enrolment challenge from fpctzappfingerprint (group=3, cmd=2) */
	memset(fbuf, 0, sizeof(fbuf));
	*(uint32_t *)(fbuf + 0) = FPC_GRP_KEYMASTER;
	*(uint32_t *)(fbuf + 4) = FPC_CMD_GET_ENROL_CHALLENGE;
	ret = fpc_send_buf(qsee_fd, fbuf, FPC_STD_BUF_SIZE, &ta_st);
	if (ret < 0 || ta_st != 0) {
		g_warning("blueline_fpc: GET_ENROL_CHALLENGE failed (ret=%d ta=%d)", ret, ta_st);
		return -EIO;
	}
	/* Challenge is 8-byte aligned uint64 at offset 16 (after 12-byte header + 4-byte pad) */
	memcpy(&challenge, fbuf + 16, sizeof(challenge));
	g_message("blueline_fpc: GET_ENROL_CHALLENGE=0x%016" G_GINT64_MODIFIER "x", challenge);

	/* 2. Ask keymaster64 Gatekeeper to sign a 69-byte hw_auth_token_t for this challenge */
	memset(req, 0, sizeof(req));
	*(uint32_t *)(req + 0) = KM_CMD_GK_VERIFY;
	*(uint32_t *)(req + 4) = 0U; /* uid */
	memcpy(req + 8, &challenge, sizeof(challenge));
	*(uint32_t *)(req + 16) = 32U; /* handle_offset */
	*(uint32_t *)(req + 20) = s_fpc.gk_handle_len;
	*(uint32_t *)(req + 24) = 32U + s_fpc.gk_handle_len; /* pw_offset */
	*(uint32_t *)(req + 28) = pw_len;
	memcpy(req + 32, s_fpc.gk_handle, s_fpc.gk_handle_len);
	memcpy(req + 32 + s_fpc.gk_handle_len, GK_LOCAL_PW, pw_len);

	memset(rsp, 0, sizeof(rsp));
	ret = km_send_cmd(qsee_fd, req, 32U + s_fpc.gk_handle_len + pw_len, rsp, sizeof(rsp));
	memcpy(&st, rsp + 0, 4);
	memcpy(&toff, rsp + 4, 4);
	memcpy(&tlen, rsp + 8, 4);
	if (ret < 0 || st != 0 || tlen < 69U || toff + tlen > sizeof(rsp)) {
		g_warning("blueline_fpc: GK_VERIFY failed (ret=%d st=%d toff=%u tlen=%u)",
			  ret, st, toff, tlen);
		return -EIO;
	}

	/* 3. Authorize enrolment in fpctzappfingerprint (group=3, cmd=3, size=69, hat[69]) */
	memset(fbuf, 0, sizeof(fbuf));
	*(uint32_t *)(fbuf + 0) = FPC_GRP_KEYMASTER;
	*(uint32_t *)(fbuf + 4) = FPC_CMD_AUTHORIZE_ENROL;
	*(uint32_t *)(fbuf + 12) = 69U;
	memcpy(fbuf + 16, rsp + toff, 69U);
	ret = fpc_send_buf(qsee_fd, fbuf, sizeof(fbuf), &ta_st);
	if (ret < 0 || ta_st != 0) {
		g_warning("blueline_fpc: AUTHORIZE_ENROL failed (ret=%d ta=%d)", ret, ta_st);
		return -EIO;
	}

	g_message("blueline_fpc: AUTHORIZE_ENROL succeeded with TrustZone-signed 69-byte HAT");
	return 0;
}

static int blueline_init(int qsee_fd)
{
	int32_t ta_st = 0;
	int ret;

	ret = gpio_open_lines();
	if (ret < 0)
		return ret;

	ret = gpio_hw_reset();
	if (ret < 0)
		return ret;

	if (s_fpc.app_id == 0 && !blueline_probe(qsee_fd))
		return -ENODEV;

	/* Initialize sensor over TZ SPI */
	ret = fpc_cmd88(qsee_fd, FPC_GRP_SENSOR, FPC_CMD_SENSOR_INIT, 0, NULL, &ta_st);
	if (ret < 0 || ta_st != 0) {
		g_warning("blueline_fpc: SENSOR_INIT failed (ret=%d ta=%d)", ret, ta_st);
		return -EIO;
	}

	/* Put sensor to sleep until enroll/verify */
	fpc_cmd88(qsee_fd, FPC_GRP_SENSOR, FPC_CMD_DEEP_SLEEP, 0, NULL, NULL);

	/* Load existing template DB (or empty DB on first boot), THEN set active GID */
	ret = fpc_db_cmd(qsee_fd, FPC_CMD_DB_LOAD, FPC_DB_PATH);
	if (ret != 0) {
		g_message("blueline_fpc: no existing template DB (status=%d), loading empty DB", ret);
		fpc_cmd88(qsee_fd, FPC_GRP_BIO, FPC_CMD_LOAD_EMPTY_DB, 0, NULL, &ta_st);
	} else {
		g_message("blueline_fpc: loaded template DB from %s", FPC_DB_PATH);
	}

	fpc_cmd88(qsee_fd, FPC_GRP_BIO, FPC_CMD_SET_GID, FPC_DEFAULT_GID, NULL, &ta_st);

	/* Initialize Keymaster4 + Gatekeeper for enrolment HAT signing */
	blueline_km_init(qsee_fd);

	g_message("blueline_fpc: initialized FPC1270 successfully");
	return 0;
}

static void blueline_deinit(int qsee_fd)
{
	if (s_fpc.km_app_id) {
		ioctl(qsee_fd, QSEECOM_MOBILE_IOC_UNLOAD_APP, &s_fpc.km_app_id);
		s_fpc.km_app_id = 0;
		s_fpc.km_ready = false;
	}
	if (s_fpc.app_id) {
		fpc_cmd88(qsee_fd, FPC_GRP_SENSOR, FPC_CMD_DEEP_SLEEP, 0, NULL, NULL);
		ioctl(qsee_fd, QSEECOM_MOBILE_IOC_UNLOAD_APP, &s_fpc.app_id);
		s_fpc.app_id = 0;
	}
	gpio_close_lines();
}

static int blueline_enroll_start(int qsee_fd, const char *user, const char *finger)
{
	int32_t ta_st = 0;
	int ret;

	(void)user;
	(void)finger;
	s_fpc.armed_for_touch = false;
	s_fpc.wait_finger_lift = false;
	cancel_drain();

	fpc_cmd88(qsee_fd, FPC_GRP_BIO, FPC_CMD_SET_GID, FPC_DEFAULT_GID, NULL, &ta_st);
	if (blueline_authorize_enrol(qsee_fd) != 0)
		g_warning("blueline_fpc: proceeding without HAT authorization");
	ret = fpc_cmd88(qsee_fd, FPC_GRP_BIO, FPC_CMD_BEGIN_ENROL, 0, NULL, &ta_st);
	if (ret < 0 || ta_st != 0) {
		g_warning("blueline_fpc: BEGIN_ENROL failed (ret=%d ta=%d)", ret, ta_st);
		return -EIO;
	}
	return 0;
}

static int blueline_enroll_step(int qsee_fd, int *stages_remaining)
{
	uint32_t info = 0;
	uint32_t remaining = 0;
	uint32_t new_tid = 0;
	int32_t ta_st = 0;
	int ret;

	ret = fpc_wait_for_touch(qsee_fd, -1);
	if (ret != 0)
		return ret;

	ret = fpc_cmd88(qsee_fd, FPC_GRP_SENSOR, FPC_CMD_CAPTURE_IMAGE, 0, &info, &ta_st);
	s_fpc.wait_finger_lift = true;
	if (ret < 0)
		return ret;
	if (ta_st == FPC_CAPTURE_RETRY || ta_st != 0) {
		g_message("blueline_fpc: capture retry (ta_st=%d info=0x%x)", ta_st, info);
		return -EBADMSG;
	}

	ret = fpc_cmd88(qsee_fd, FPC_GRP_BIO, FPC_CMD_ENROL, 0, &remaining, &ta_st);
	if (ret < 0)
		return ret;
	if (ta_st != 0 && ta_st != FPC_ENROL_PROGRESS && ta_st != FPC_ENROL_LOW_COVERAGE) {
		g_message("blueline_fpc: ENROL returned ta_st=%d remaining=%u", ta_st, remaining);
		return -EBADMSG;
	}

	g_message("blueline_fpc: enroll sample accepted (ta_st=%d), remaining=%u", ta_st, remaining);
	if (stages_remaining)
		*stages_remaining = (int)remaining;

	if (remaining == 0 && ta_st == 0) {
		ret = fpc_cmd88(qsee_fd, FPC_GRP_BIO, FPC_CMD_END_ENROL, 0, &new_tid, &ta_st);
		g_message("blueline_fpc: END_ENROL ret=%d ta_st=%d new_tid=0x%08x",
			  ret, ta_st, new_tid);
		if (ta_st != 0) {
			/* Dump TA debug log (group 12, cmd 0) to diagnose END_ENROL failure */
			uint8_t logbuf[0x1010];
			memset(logbuf, 0, sizeof(logbuf));
			*(uint32_t *)(logbuf + 0) = FPC_GRP_DEBUG;
			*(uint32_t *)(logbuf + 4) = FPC_CMD_GET_TA_LOG;
			if (fpc_send_buf(qsee_fd, logbuf, sizeof(logbuf), NULL) == 0) {
				logbuf[sizeof(logbuf) - 1] = '\0';
				g_warning("blueline_fpc: TA log: %.512s", (char *)(logbuf + 16));
			}
		}
		fpc_store_db(qsee_fd);
		fpc_cmd88(qsee_fd, FPC_GRP_SENSOR, FPC_CMD_DEEP_SLEEP, 0, NULL, NULL);
	}

	return 0;
}

static void blueline_enroll_stop(int qsee_fd)
{
	s_fpc.armed_for_touch = false;
	s_fpc.wait_finger_lift = false;
	fpc_cmd88(qsee_fd, FPC_GRP_SENSOR, FPC_CMD_DEEP_SLEEP, 0, NULL, NULL);
}

static int blueline_verify_start(int qsee_fd, const char *user)
{
	(void)qsee_fd;
	(void)user;
	s_fpc.armed_for_touch = false;
	s_fpc.wait_finger_lift = false;
	cancel_drain();
	return 0;
}

static int blueline_verify_step(int qsee_fd, uint32_t *matched_fid, bool *matched)
{
	uint32_t info = 0;
	uint32_t tid = 0;
	uint32_t updated = 0;
	int32_t ta_st = 0;
	int ret;

	*matched = false;
	*matched_fid = 0;

	ret = fpc_wait_for_touch(qsee_fd, -1);
	if (ret != 0)
		return ret;

	ret = fpc_cmd88(qsee_fd, FPC_GRP_SENSOR, FPC_CMD_CAPTURE_IMAGE, 0, &info, &ta_st);
	s_fpc.wait_finger_lift = true;
	if (ret < 0)
		return ret;
	if (ta_st != 0) {
		g_message("blueline_fpc: verify capture retry (ta_st=%d info=0x%x)", ta_st, info);
		return -EAGAIN;
	}

	ret = fpc_cmd88(qsee_fd, FPC_GRP_BIO, FPC_CMD_IDENTIFY, 0, &tid, &ta_st);
	if (ret < 0)
		return ret;

	if (ta_st == 0 && tid != 0) {
		*matched = true;
		*matched_fid = tid;
		g_message("blueline_fpc: IDENTIFY matched tid=0x%08x", tid);
		if (fpc_cmd88(qsee_fd, FPC_GRP_BIO, FPC_CMD_UPDATE_TEMPLATE, 0, &updated, &ta_st) == 0 &&
		    ta_st == 0 && updated != 0) {
			fpc_store_db(qsee_fd);
		}
		fpc_cmd88(qsee_fd, FPC_GRP_SENSOR, FPC_CMD_DEEP_SLEEP, 0, NULL, NULL);
	} else {
		g_message("blueline_fpc: IDENTIFY no-match (ta_st=%d tid=0x%08x)", ta_st, tid);
	}

	return 0;
}

static void blueline_verify_stop(int qsee_fd)
{
	s_fpc.armed_for_touch = false;
	s_fpc.wait_finger_lift = false;
	fpc_cmd88(qsee_fd, FPC_GRP_SENSOR, FPC_CMD_DEEP_SLEEP, 0, NULL, NULL);
}

static int blueline_get_enrolled_fids(int qsee_fd, const char *user,
				      uint32_t *fids, int max_fids, int *count)
{
	uint8_t buf[FPC_STD_BUF_SIZE] = {0};
	uint32_t grp = FPC_GRP_BIO;
	uint32_t cmd = FPC_CMD_GET_IDS;
	uint32_t cap = (max_fids > 16) ? 16U : (uint32_t)max_fids;
	uint32_t out_cnt = 0;
	int32_t ta_st = 0;
	int ret;

	(void)user;
	*count = 0;

	memcpy(buf + 0, &grp, 4);
	memcpy(buf + 4, &cmd, 4);
	memcpy(buf + 12, &cap, 4);

	ret = fpc_send_buf(qsee_fd, buf, sizeof(buf), &ta_st);
	if (ret < 0 || ta_st != 0)
		return -EIO;

	memcpy(&out_cnt, buf + 12, 4);
	if (out_cnt > cap)
		out_cnt = cap;
	if (out_cnt > 0)
		memcpy(fids, buf + 16, out_cnt * sizeof(uint32_t));
	*count = (int)out_cnt;
	return 0;
}

static int blueline_delete_fid(int qsee_fd, const char *user, uint32_t fid)
{
	int32_t ta_st = 0;
	int ret;

	(void)user;
	ret = fpc_cmd88(qsee_fd, FPC_GRP_BIO, FPC_CMD_DELETE_TEMPLATE, fid, NULL, &ta_st);
	if (ret < 0 || ta_st != 0) {
		g_warning("blueline_fpc: DELETE_TEMPLATE(0x%08x) failed (ret=%d ta=%d)",
			  fid, ret, ta_st);
		return -EIO;
	}
	fpc_store_db(qsee_fd);
	return 0;
}

static const struct tzfp_plugin blueline_plugin = {
	.info = {
		.plugin_name       = "blueline_fpc",
		.sensor_name       = "FPC1270 Capacitive Fingerprint Sensor (Pixel 3)",
		.compatible_str    = "google,blueline",
		.num_enroll_stages = 8,
		.scan_type         = "press",
	},
	.probe             = blueline_probe,
	.init              = blueline_init,
	.deinit            = blueline_deinit,
	.enroll_start      = blueline_enroll_start,
	.enroll_step       = blueline_enroll_step,
	.enroll_stop       = blueline_enroll_stop,
	.verify_start      = blueline_verify_start,
	.verify_step       = blueline_verify_step,
	.verify_stop       = blueline_verify_stop,
	.get_enrolled_fids = blueline_get_enrolled_fids,
	.delete_fid        = blueline_delete_fid,
	.cancel            = blueline_cancel,
};

const struct tzfp_plugin *tzfp_plugin_init(void)
{
	return &blueline_plugin;
}
