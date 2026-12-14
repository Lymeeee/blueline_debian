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
#include <sys/ioctl.h>
#include <unistd.h>

#include "tzfp_plugin.h"
#include "uapi/qseecom_mobile.h"

#define BLUELINE_GPIOCHIP	"/dev/gpiochip2"
#define BLUELINE_GPIO_RST	7
#define BLUELINE_GPIO_IRQ	121

#define FPC_TA_NAME		"fpctzappfingerprint"
#define FPC_DB_PATH		"/var/lib/tz-qsee-fingerprintd/templates/user.db"
#define FPC_DEFAULT_GID		1000U
#define FPC_STD_BUF_SIZE	0x58U /* 88 bytes, matches stock fpc HAL */

/* FPC TA command groups and IDs (from Pixel 3 fingerprint@2.1-service.fpc) */
#define FPC_GRP_DB		2U
#define FPC_CMD_DB_LOAD		11U
#define FPC_CMD_DB_STORE	12U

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
	int chip_fd;
	int rst_fd;
	int irq_fd;
	bool armed_for_touch;
	bool wait_finger_lift;
};

static struct fpc_state s_fpc = {
	.app_id = 0,
	.chip_fd = -1,
	.rst_fd = -1,
	.irq_fd = -1,
};

static int gpio_open_lines(void)
{
	struct gpio_v2_line_request req;

	if (s_fpc.chip_fd >= 0)
		return 0;

	s_fpc.chip_fd = open(BLUELINE_GPIOCHIP, O_RDWR | O_CLOEXEC);
	if (s_fpc.chip_fd < 0) {
		g_warning("blueline_fpc: failed to open %s: %s",
			  BLUELINE_GPIOCHIP, strerror(errno));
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
		close(s_fpc.chip_fd);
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
		close(s_fpc.chip_fd);
		s_fpc.rst_fd = -1;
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
	struct pollfd pfd = { .fd = s_fpc.irq_fd, .events = POLLIN };
	int32_t ta_st = 0;
	int ret;

	/* If previous step just captured a finger, wait briefly for lift */
	if (s_fpc.wait_finger_lift) {
		ret = fpc_cmd88(qsee_fd, FPC_GRP_SENSOR, FPC_CMD_CHECK_FINGER_LOST, 0, NULL, &ta_st);
		if (ret == 0 && ta_st == 0) {
			s_fpc.wait_finger_lift = false;
			s_fpc.armed_for_touch = false;
		} else {
			usleep(50000);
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

	/* Check if IRQ is already high or wait for rising edge */
	if (gpio_get_irq() <= 0) {
		ret = poll(&pfd, 1, timeout_ms);
		if (ret == 0)
			return -EAGAIN;
		if (ret < 0)
			return (errno == EINTR) ? -EAGAIN : -errno;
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

	g_message("blueline_fpc: initialized FPC1270 successfully");
	return 0;
}

static void blueline_deinit(int qsee_fd)
{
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

	fpc_cmd88(qsee_fd, FPC_GRP_BIO, FPC_CMD_SET_GID, FPC_DEFAULT_GID, NULL, &ta_st);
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

	ret = fpc_wait_for_touch(qsee_fd, 200);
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
			struct qseecom_mobile_send_mod_cmd mod = {0};
			uint8_t qreq[64] = {0}, qrsp[64] = {0};
			memset(logbuf, 0, sizeof(logbuf));
			*(uint32_t *)(logbuf + 0) = FPC_GRP_DEBUG;
			*(uint32_t *)(logbuf + 4) = FPC_CMD_GET_TA_LOG;
			*(uint32_t *)(logbuf + 8) = 0;
			*(uint32_t *)(qreq + 0) = sizeof(logbuf);
			mod.app_id = s_fpc.app_id;
			mod.req_ptr = (uint64_t)(uintptr_t)qreq;
			mod.req_len = sizeof(qreq);
			mod.rsp_ptr = (uint64_t)(uintptr_t)qrsp;
			mod.rsp_len = sizeof(qrsp);
			mod.buf_ptr = (uint64_t)(uintptr_t)logbuf;
			mod.buf_len = sizeof(logbuf);
			mod.phys_offset = 4;
			if (ioctl(qsee_fd, QSEECOM_MOBILE_IOC_SEND_MODIFIED_CMD, &mod) == 0) {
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

	ret = fpc_wait_for_touch(qsee_fd, 200);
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
};

const struct tzfp_plugin *tzfp_plugin_init(void)
{
	return &blueline_plugin;
}
