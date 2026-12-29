/* SPDX-License-Identifier: GPL-2.0-or-later */
/*
 * tz-qsee-fingerprintd: Normal-World QSEE Storage Listener Workers
 *
 * Implements the userspace half of Qualcomm TrustZone's re-entrant listener
 * upcall architecture:
 * - Listener 10 (0x000A):    Standard QSEE File System Service (open, creat,
 *                            close, lseek/stat file-size queries, unlink).
 * - Listener 28672 (0x7000): Qualcomm QSEE File Table Service (GPFS) used by
 *                            cmnlib64 (qsee_fts_read_file, qsee_fts_write_file,
 *                            qsee_fts_remove_file) to persist encrypted SFS and
 *                            fingerprint template databases (fpdata0.db).
 *
 * All incoming paths from TrustZone (such as /data/vendor/fpdump/fpdata0.db or
 * /persist/data/sfs/...) are sanitized and jailed inside the local Linux
 * directory /var/lib/tz-qsee-fingerprintd/templates/.
 *
 * Copyright (C) 2026 Nitescu Ion Laurentiu <contact@nyl.ro>
 */

#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <libgen.h>
#include <linux/bsg.h>
#include <pthread.h>
#include <scsi/sg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <unistd.h>

#include "tzfp_core.h"
#include "tzfp_listener.h"
#include "uapi/qseecom_mobile.h"

static pthread_t s_gpfs_thread;
static pthread_t s_fs_thread;
static pthread_t s_rpmb_thread;
static bool s_rpmb_active = false;
static int s_rpmb_bsg_fd = -1;
static volatile bool s_running = false;
static char s_storage_root[512];

/**
 * sanitize_path() - Jail an incoming TrustZone file path under s_storage_root
 * @in_path:  Raw path string received from TrustZone shared buffer.
 * @out_path: Output buffer receiving the sanitized host filesystem path.
 * @out_len:  Capacity of @out_path in bytes.
 *
 * Strips all directory traversal components and maps the basename directly
 * into s_storage_root (/var/lib/tz-qsee-fingerprintd/templates/<basename>).
 */
static void sanitize_path(const char *in_path, size_t max_in_len,
			  char *out_path, size_t out_len)
{
	char tmp[257];
	const char *base;
	const char *p;
	size_t n;

	n = strnlen(in_path, max_in_len < sizeof(tmp) - 1 ? max_in_len : sizeof(tmp) - 1);
	memcpy(tmp, in_path, n);
	tmp[n] = '\0';

	/* Strip leading directory components */
	base = tmp;
	p = strrchr(tmp, '/');
	if (p)
		base = p + 1;

	if (!base[0] || strcmp(base, ".") == 0 || strcmp(base, "..") == 0)
		base = "default_blob";

	snprintf(out_path, out_len, "%s/%s", s_storage_root, base);
}

static ssize_t write_all(int fd, const uint8_t *data, size_t len)
{
	size_t done = 0;

	while (done < len) {
		ssize_t n = write(fd, data + done, len - done);
		if (n < 0) {
			if (errno == EINTR)
				continue;
			return -1;
		}
		if (n == 0)
			break;
		done += (size_t)n;
	}
	return (ssize_t)done;
}

/**
 * struct fs_request - Wire format for QSEE Listener 10 (File System) requests
 * @op:    File operation opcode (0x202=open, 0x206=creat, 0x209=close,
 *         0x20a=lseek, 0x20c=unlink, 0x213=remove, 0x21c=errno).
 * @path:  Null-terminated file path string when applicable.
 * @flags: Open flags.
 * @mode:  File creation mode bits.
 */
struct fs_request {
	uint32_t op;
	char     path[256];
	uint32_t flags;
	uint32_t mode;
} __attribute__((packed));

/**
 * struct fs_response - Wire format for QSEE Listener 10 (File System) responses
 * @op:       Echoed operation opcode.
 * @result:   Operation return value (e.g. virtual fd, byte offset/size, or 0/-1).
 * @err_code: POSIX errno value on failure, or 0 on success.
 */
struct fs_response {
	uint32_t op;
	int32_t  result;
	int32_t  err_code;
} __attribute__((packed));

/**
 * listener_fs_thread() - Worker thread servicing QSEE Listener 10 (FS) upcalls
 * @arg: Open file descriptor to /dev/qseecom_mobile cast to void *.
 *
 * In fngap64, fp_tee_fs_get_filesize() opens the database file via Listener 10
 * (op 0x202) and queries its byte length via op 0x20a (lseek SEEK_END) before
 * reading the actual payload through Listener 28672 (GPFS).
 *
 * Return: NULL on thread termination.
 */
static void *listener_fs_thread(void *arg)
{
	int fd = (int)(intptr_t)arg;
	uint8_t *buf = malloc(TZFP_FS_SB_SIZE);
	struct qseecom_mobile_listener_req req;
	struct qseecom_mobile_listener_resp resp;
	char safe_path[512] = {};
	struct stat st;
	int ret;

	if (!buf)
		return NULL;

	while (s_running) {
		struct fs_request *freq;
		struct fs_response *fresp;
		uint32_t op;

		memset(buf, 0, TZFP_FS_SB_SIZE);
		req.listener_id = TZFP_LISTENER_FS_ID;
		req.buf_ptr = (uint64_t)(uintptr_t)buf;
		req.buf_len = TZFP_FS_SB_SIZE;

		ret = ioctl(fd, QSEECOM_MOBILE_IOC_WAIT_LISTENER, &req);
		if (ret < 0) {
			if (errno == EINTR)
				continue;
			break;
		}

		freq = (struct fs_request *)buf;
		fresp = (struct fs_response *)buf;
		op = freq->op;

		resp.listener_id = TZFP_LISTENER_FS_ID;
		resp.buf_ptr = (uint64_t)(uintptr_t)buf;
		resp.buf_len = sizeof(*fresp);
		resp.status = 0;

		switch (op) {
		case 0x202: /* open */
			sanitize_path(freq->path, sizeof(freq->path), safe_path, sizeof(safe_path));
			if (stat(safe_path, &st) == 0) {
				fresp->result = 1;
				fresp->err_code = 0;
			} else {
				fresp->result = -1;
				fresp->err_code = ENOENT;
			}
			break;
		case 0x206: /* creat */
			sanitize_path(freq->path, sizeof(freq->path), safe_path, sizeof(safe_path));
			fresp->result = 1;
			fresp->err_code = 0;
			break;
		case 0x209: /* close */
			fresp->result = 0;
			fresp->err_code = 0;
			break;
		case 0x20a: /* lseek (used by fp_tee_fs_get_filesize with SEEK_END) */
			if (safe_path[0] != '\0' && stat(safe_path, &st) == 0) {
				fresp->result = (int32_t)st.st_size;
				fresp->err_code = 0;
			} else {
				fresp->result = -1;
				fresp->err_code = ENOENT;
			}
			break;
		case 0x20c: /* unlink */
		case 0x213: /* remove */
			sanitize_path(freq->path, sizeof(freq->path), safe_path, sizeof(safe_path));
			unlink(safe_path);
			fresp->result = 0;
			fresp->err_code = 0;
			break;
		case 0x21c: /* get last errno */
			fresp->result = 0;
			fresp->err_code = 0;
			break;
		default:
			fresp->result = 0;
			fresp->err_code = 0;
			break;
		}

		ioctl(fd, QSEECOM_MOBILE_IOC_RESPOND_LISTENER, &resp);
	}

	free(buf);
	return NULL;
}

/**
 * listener_gpfs_thread() - Worker thread servicing QSEE Listener 28672 (GPFS)
 * @arg: Open file descriptor to /dev/qseecom_mobile cast to void *.
 *
 * Implements the binary wire protocol of Qualcomm's File Table Service
 * (cmnlib64 qsee_fts_read_file / qsee_fts_write_file / qsee_fts_remove_file):
 * - (cmd & 3) == 0: READ
 *     Request (268 bytes): [cmd:u32, path:char[256], offset:u32@260, size:u32@264]
 *     Response (12 + n):   [cmd:u32@0, err:s32@4, bytes_read:u32@8, data:u8[n]@12]
 * - (cmd & 3) == 1: WRITE
 *     Request (272 + n):   [cmd:u32, path:char[256], offset:u32@260, size:u32@264,
 *                           flags:u32@268, data:u8[n]@272]
 *     Response (12 bytes): [cmd:u32@0, err:s32@4, bytes_written:u32@8]
 * - (cmd & 3) == 2: REMOVE
 *     Request (260 bytes): [cmd:u32, path:char[256]]
 *     Response (8 bytes):  [cmd:u32@0, err:s32@4]
 *
 * Return: NULL on thread termination.
 */
static void *listener_gpfs_thread(void *arg)
{
	int fd = (int)(intptr_t)arg;
	uint8_t *buf = malloc(TZFP_GPFS_SB_SIZE);
	struct qseecom_mobile_listener_req req;
	struct qseecom_mobile_listener_resp resp;
	char safe_path[512];
	int ret;

	if (!buf)
		return NULL;

	while (s_running) {
		uint32_t cmd;
		uint32_t offset;
		uint32_t size;
		uint32_t op_type;
		int file_fd;

		memset(buf, 0, TZFP_GPFS_SB_SIZE);
		req.listener_id = TZFP_LISTENER_GPFS_ID;
		req.buf_ptr = (uint64_t)(uintptr_t)buf;
		req.buf_len = TZFP_GPFS_SB_SIZE;

		ret = ioctl(fd, QSEECOM_MOBILE_IOC_WAIT_LISTENER, &req);
		if (ret < 0) {
			if (errno == EINTR)
				continue;
			break;
		}

		cmd = *(uint32_t *)(buf + 0);
		op_type = cmd & 3U;
		sanitize_path((const char *)(buf + 4), 256, safe_path, sizeof(safe_path));

		resp.listener_id = TZFP_LISTENER_GPFS_ID;
		resp.buf_ptr = (uint64_t)(uintptr_t)buf;
		resp.status = 0;

		if (op_type == 0U) {
			/* READ: offset at 260, size at 264, response data at 12 */
			offset = *(uint32_t *)(buf + 260);
			size = *(uint32_t *)(buf + 264);
			if (size > TZFP_GPFS_SB_SIZE - 12U)
				size = TZFP_GPFS_SB_SIZE - 12U;

			file_fd = open(safe_path, O_RDONLY);
			if (file_fd >= 0) {
				ssize_t n;

				lseek(file_fd, offset, SEEK_SET);
				n = read(file_fd, buf + 12, size);
				close(file_fd);
				if (n < 0) {
					*(uint32_t *)(buf + 0) = cmd;
					*(int32_t *)(buf + 4) = -EIO;
					*(uint32_t *)(buf + 8) = 0;
					resp.buf_len = 12;
				} else {
					*(uint32_t *)(buf + 0) = cmd;
					*(int32_t *)(buf + 4) = 0;
					*(uint32_t *)(buf + 8) = (uint32_t)n;
					resp.buf_len = 12U + (uint32_t)n;
				}
			} else {
				*(uint32_t *)(buf + 0) = cmd;
				*(int32_t *)(buf + 4) = -ENOENT;
				*(uint32_t *)(buf + 8) = 0;
				resp.buf_len = 12;
			}
		} else if (op_type == 1U) {
			/* WRITE: offset at 260, size at 264, flags at 268, data at 272 */
			int open_flags = O_WRONLY | O_CREAT;

			offset = *(uint32_t *)(buf + 260);
			size = *(uint32_t *)(buf + 264);
			if (size > TZFP_GPFS_SB_SIZE - 272U)
				size = TZFP_GPFS_SB_SIZE - 272U;
			if (offset == 0U)
				open_flags |= O_TRUNC;

			file_fd = open(safe_path, open_flags, 0600);
			if (file_fd >= 0) {
				ssize_t n;

				lseek(file_fd, offset, SEEK_SET);
				n = write_all(file_fd, buf + 272, size);
				fsync(file_fd);
				close(file_fd);
				if (n < 0) {
					*(uint32_t *)(buf + 0) = cmd;
					*(int32_t *)(buf + 4) = -EIO;
					*(uint32_t *)(buf + 8) = 0;
				} else {
					*(uint32_t *)(buf + 0) = cmd;
					*(int32_t *)(buf + 4) = 0;
					*(uint32_t *)(buf + 8) = (uint32_t)n;
				}
			} else {
				*(uint32_t *)(buf + 0) = cmd;
				*(int32_t *)(buf + 4) = -EIO;
				*(uint32_t *)(buf + 8) = 0;
			}
			resp.buf_len = 12;
		} else if (op_type == 2U) {
			/* REMOVE */
			unlink(safe_path);
			*(uint32_t *)(buf + 0) = cmd;
			*(int32_t *)(buf + 4) = 0;
			resp.buf_len = 8;
		} else {
			*(uint32_t *)(buf + 0) = cmd;
			*(int32_t *)(buf + 4) = -EINVAL;
			resp.buf_len = 8;
		}

		ioctl(fd, QSEECOM_MOBILE_IOC_RESPOND_LISTENER, &resp);
	}

	free(buf);
	return NULL;
}

/* ---- UFS RPMB Listener (0x2000) via SCSI BSG SG_IO v4 ---- */

#define RPMB_FRAME_SIZE		512U
#define RPMB_MAX_READ_FRAMES	32U

static int rpmb_open_bsg(void)
{
	int fd;
	DIR *dir;
	struct dirent *ent;
	char path[128];

	fd = open("/dev/bsg/0:0:0:49476", O_RDWR);
	if (fd >= 0)
		return fd;

	dir = opendir("/dev/bsg");
	if (!dir)
		return -1;
	while ((ent = readdir(dir)) != NULL) {
		if (strstr(ent->d_name, ":49476")) {
			snprintf(path, sizeof(path), "/dev/bsg/%s", ent->d_name);
			fd = open(path, O_RDWR);
			if (fd >= 0)
				break;
		}
	}
	closedir(dir);
	return fd;
}

static int rpmb_bsg_sec_out(int bsg_fd, const uint8_t *data, uint32_t len)
{
	uint8_t cdb[12] = {
		0xB5, 0xEC, 0x00, 0x01, 0x00, 0x00,
		(uint8_t)((len >> 24) & 0xFF),
		(uint8_t)((len >> 16) & 0xFF),
		(uint8_t)((len >> 8) & 0xFF),
		(uint8_t)(len & 0xFF),
		0x00, 0x00
	};
	uint8_t sense[96] = {0};
	struct sg_io_v4 hdr;

	memset(&hdr, 0, sizeof(hdr));
	hdr.guard = 'Q';
	hdr.request_len = sizeof(cdb);
	hdr.request = (uintptr_t)cdb;
	hdr.max_response_len = sizeof(sense);
	hdr.response = (uintptr_t)sense;
	hdr.dout_xfer_len = len;
	hdr.dout_xferp = (uintptr_t)data;
	hdr.timeout = 10000;

	if (ioctl(bsg_fd, SG_IO, &hdr) < 0)
		return -1;
	return (hdr.device_status | hdr.driver_status | hdr.transport_status) ? -1 : 0;
}

static int rpmb_bsg_sec_in(int bsg_fd, uint8_t *data, uint32_t len)
{
	uint8_t cdb[12] = {
		0xA2, 0xEC, 0x00, 0x01, 0x00, 0x00,
		(uint8_t)((len >> 24) & 0xFF),
		(uint8_t)((len >> 16) & 0xFF),
		(uint8_t)((len >> 8) & 0xFF),
		(uint8_t)(len & 0xFF),
		0x00, 0x00
	};
	uint8_t sense[96] = {0};
	struct sg_io_v4 hdr;

	memset(&hdr, 0, sizeof(hdr));
	hdr.guard = 'Q';
	hdr.request_len = sizeof(cdb);
	hdr.request = (uintptr_t)cdb;
	hdr.max_response_len = sizeof(sense);
	hdr.response = (uintptr_t)sense;
	hdr.din_xfer_len = len;
	hdr.din_xferp = (uintptr_t)data;
	hdr.timeout = 10000;

	if (ioctl(bsg_fd, SG_IO, &hdr) < 0)
		return -1;
	return (hdr.device_status | hdr.driver_status | hdr.transport_status) ? -1 : 0;
}

static void *listener_rpmb_thread(void *arg)
{
	int fd = (int)(intptr_t)arg;
	uint8_t *buf = malloc(TZFP_RPMB_SB_SIZE);
	uint8_t *req_copy = malloc(TZFP_RPMB_SB_SIZE);
	struct qseecom_mobile_listener_req req;
	struct qseecom_mobile_listener_resp resp;
	int ret;

	if (!buf || !req_copy) {
		free(buf);
		free(req_copy);
		return NULL;
	}

	while (s_running) {
		uint32_t cmd, w1, w2, off, w5;

		memset(buf, 0, TZFP_RPMB_SB_SIZE);
		req.listener_id = TZFP_LISTENER_RPMB_ID;
		req.buf_ptr = (uint64_t)(uintptr_t)buf;
		req.buf_len = TZFP_RPMB_SB_SIZE;

		ret = ioctl(fd, QSEECOM_MOBILE_IOC_WAIT_LISTENER, &req);
		if (ret < 0) {
			if (errno == EINTR)
				continue;
			break;
		}

		cmd = *(uint32_t *)(buf + 0);
		w1  = *(uint32_t *)(buf + 4);
		w2  = *(uint32_t *)(buf + 8);
		off = *(uint32_t *)(buf + 12);
		w5  = *(uint32_t *)(buf + 20);

		resp.listener_id = TZFP_LISTENER_RPMB_ID;
		resp.buf_ptr = (uint64_t)(uintptr_t)buf;
		resp.status = 0;

		if (cmd == 0x101U) {
			/* RPMB_INIT: UFS (1), 16MiB (128 * 128KiB), max 32 frames */
			*(uint32_t *)(buf + 0) = cmd;
			*(uint32_t *)(buf + 4) = 0;
			*(uint32_t *)(buf + 8) = 1;
			*(uint32_t *)(buf + 12) = 128;
			*(uint32_t *)(buf + 16) = RPMB_MAX_READ_FRAMES;
			*(uint32_t *)(buf + 20) = 0;
			resp.buf_len = 24;
		} else if (cmd == 0x102U) {
			/* RPMB_READ: multi-chunk UFS read; copy req frames out first (overlap!) */
			uint32_t total_frames = w1;
			uint32_t req_bytes = w2;
			uint32_t out_bytes = total_frames * RPMB_FRAME_SIZE;
			uint32_t rem = total_frames;
			uint32_t idx = 0;
			uint32_t out_pos = 0;
			int32_t status = 0;

			if (off + req_bytes > TZFP_RPMB_SB_SIZE || 20U + out_bytes > TZFP_RPMB_SB_SIZE) {
				status = -1;
				out_bytes = 0;
			} else {
				memcpy(req_copy, buf + off, req_bytes);
				while (rem > 0) {
					uint32_t chunk = (rem > RPMB_MAX_READ_FRAMES) ? RPMB_MAX_READ_FRAMES : rem;
					if ((idx + 1U) * RPMB_FRAME_SIZE > req_bytes ||
					    rpmb_bsg_sec_out(s_rpmb_bsg_fd, req_copy + idx * RPMB_FRAME_SIZE, RPMB_FRAME_SIZE) != 0 ||
					    rpmb_bsg_sec_in(s_rpmb_bsg_fd, buf + 20U + out_pos, chunk * RPMB_FRAME_SIZE) != 0) {
						status = -1;
						break;
					}
					out_pos += chunk * RPMB_FRAME_SIZE;
					rem -= chunk;
					idx++;
				}
				if (status != 0)
					out_bytes = 0;
			}

			*(uint32_t *)(buf + 0) = cmd;
			*(int32_t *)(buf + 4)  = status;
			*(uint32_t *)(buf + 8) = out_bytes;
			*(uint32_t *)(buf + 12) = 20U;
			*(uint32_t *)(buf + 16) = 0;
			resp.buf_len = 20U + out_bytes;
		} else if (cmd == 0x103U) {
			/* RPMB_WRITE: multi-chunk UFS reliable write + result read */
			uint32_t total_frames = w1;
			uint32_t rel_cnt = (w5 > 0) ? w5 : 1U;
			uint32_t req_bytes = total_frames * RPMB_FRAME_SIZE;
			uint8_t res_req[RPMB_FRAME_SIZE];
			uint8_t last_rsp[RPMB_FRAME_SIZE];
			uint32_t pos = 0;
			int32_t status = 0;

			memset(res_req, 0, sizeof(res_req));
			res_req[510] = 0x00;
			res_req[511] = 0x05;
			memset(last_rsp, 0, sizeof(last_rsp));

			if (off + req_bytes > TZFP_RPMB_SB_SIZE) {
				status = -1;
			} else {
				memcpy(req_copy, buf + off, req_bytes);
				while (pos < total_frames) {
					uint32_t chunk = (total_frames - pos > rel_cnt) ? rel_cnt : (total_frames - pos);
					if (rpmb_bsg_sec_out(s_rpmb_bsg_fd, req_copy + pos * RPMB_FRAME_SIZE, chunk * RPMB_FRAME_SIZE) != 0 ||
					    rpmb_bsg_sec_out(s_rpmb_bsg_fd, res_req, RPMB_FRAME_SIZE) != 0 ||
					    rpmb_bsg_sec_in(s_rpmb_bsg_fd, last_rsp, RPMB_FRAME_SIZE) != 0) {
						status = -1;
						break;
					}
					pos += chunk;
				}
			}

			*(uint32_t *)(buf + 0) = cmd;
			*(int32_t *)(buf + 4)  = status;
			*(uint32_t *)(buf + 8) = (status == 0) ? RPMB_FRAME_SIZE : 0U;
			*(uint32_t *)(buf + 12) = 20U;
			*(uint32_t *)(buf + 16) = 0;
			if (status == 0) {
				memcpy(buf + 20U, last_rsp, RPMB_FRAME_SIZE);
				resp.buf_len = 20U + RPMB_FRAME_SIZE;
			} else {
				resp.buf_len = 20U;
			}
		} else {
			*(uint32_t *)(buf + 0) = cmd;
			*(int32_t *)(buf + 4)  = 0;
			*(uint32_t *)(buf + 8) = 0;
			*(uint32_t *)(buf + 12) = 20U;
			*(uint32_t *)(buf + 16) = 0;
			resp.buf_len = 20U;
		}

		ioctl(fd, QSEECOM_MOBILE_IOC_RESPOND_LISTENER, &resp);
	}

	free(req_copy);
	free(buf);
	return NULL;
}

/**
 * tzfp_listener_start() - Register QSEE listeners and spawn worker threads
 * @qsee_fd:      Open file descriptor to /dev/qseecom_mobile.
 * @storage_root: Host directory path for persistent TrustZone files.
 *
 * Return: 0 on success.
 */
int tzfp_listener_start(int qsee_fd, const char *storage_root)
{
	struct qseecom_mobile_reg_listener reg;

	strncpy(s_storage_root, storage_root, sizeof(s_storage_root) - 1);
	mkdir(s_storage_root, 0700);

	/* 1. Register Listener 10 (FS) */
	reg.listener_id = TZFP_LISTENER_FS_ID;
	reg.sb_size = TZFP_FS_SB_SIZE;
	if (ioctl(qsee_fd, QSEECOM_MOBILE_IOC_REGISTER_LISTENER, &reg) < 0)
		perror("register listener 10");

	/* 2. Register Listener 28672 (GPFS) */
	reg.listener_id = TZFP_LISTENER_GPFS_ID;
	reg.sb_size = TZFP_GPFS_SB_SIZE;
	if (ioctl(qsee_fd, QSEECOM_MOBILE_IOC_REGISTER_LISTENER, &reg) < 0)
		perror("register listener 28672");

	/* 3. Register Listener 0x2000 (UFS RPMB) if BSG WLUN is present */
	s_rpmb_bsg_fd = rpmb_open_bsg();
	if (s_rpmb_bsg_fd >= 0) {
		reg.listener_id = TZFP_LISTENER_RPMB_ID;
		reg.sb_size = TZFP_RPMB_SB_SIZE;
		if (ioctl(qsee_fd, QSEECOM_MOBILE_IOC_REGISTER_LISTENER, &reg) == 0) {
			s_rpmb_active = true;
		} else {
			perror("register listener 0x2000");
			close(s_rpmb_bsg_fd);
			s_rpmb_bsg_fd = -1;
		}
	}

	s_running = true;
	pthread_create(&s_fs_thread, NULL, listener_fs_thread, (void *)(intptr_t)qsee_fd);
	pthread_create(&s_gpfs_thread, NULL, listener_gpfs_thread, (void *)(intptr_t)qsee_fd);
	if (s_rpmb_active)
		pthread_create(&s_rpmb_thread, NULL, listener_rpmb_thread, (void *)(intptr_t)qsee_fd);

	return 0;
}

/**
 * tzfp_listener_stop() - Deregister QSEE listeners and join worker threads
 * @qsee_fd: Open file descriptor to /dev/qseecom_mobile.
 */
void tzfp_listener_stop(int qsee_fd)
{
	uint32_t id;

	s_running = false;

	id = TZFP_LISTENER_FS_ID;
	ioctl(qsee_fd, QSEECOM_MOBILE_IOC_UNREGISTER_LISTENER, &id);

	id = TZFP_LISTENER_GPFS_ID;
	ioctl(qsee_fd, QSEECOM_MOBILE_IOC_UNREGISTER_LISTENER, &id);

	if (s_rpmb_active) {
		id = TZFP_LISTENER_RPMB_ID;
		ioctl(qsee_fd, QSEECOM_MOBILE_IOC_UNREGISTER_LISTENER, &id);
	}

	pthread_join(s_fs_thread, NULL);
	pthread_join(s_gpfs_thread, NULL);
	if (s_rpmb_active) {
		pthread_join(s_rpmb_thread, NULL);
		s_rpmb_active = false;
	}
	if (s_rpmb_bsg_fd >= 0) {
		close(s_rpmb_bsg_fd);
		s_rpmb_bsg_fd = -1;
	}
}
