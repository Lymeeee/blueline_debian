/* SPDX-License-Identifier: GPL-2.0-or-later */
/*
 * tz-qsee-fingerprintd: TrustZone Listener Service Declarations
 *
 * Defines numeric listener service IDs and shared bounce buffer sizes for
 * Qualcomm QSEE normal-world storage upcalls:
 * - Listener 28672 (0x7000): Qualcomm File Table Service / GPFS (384 KiB).
 * - Listener 10 (0x000A):    Standard QSEE File System Service (20 KiB).
 *
 * Copyright (C) 2026 Nitescu Ion Laurentiu <contact@nyl.ro>
 */

#ifndef TZFP_LISTENER_H
#define TZFP_LISTENER_H

#include <stdbool.h>
#include <stdint.h>

#define TZFP_LISTENER_GPFS_ID	28672
#define TZFP_LISTENER_FS_ID	10
#define TZFP_LISTENER_RPMB_ID	0x2000

#define TZFP_GPFS_SB_SIZE	(384 * 1024)	/* 384 KiB */
#define TZFP_FS_SB_SIZE		(20 * 1024)	/* 20 KiB */
#define TZFP_RPMB_SB_SIZE	(32 * 1024)	/* 32 KiB */

int tzfp_listener_start(int qsee_fd, const char *storage_root);
void tzfp_listener_stop(int qsee_fd);

#endif /* TZFP_LISTENER_H */
