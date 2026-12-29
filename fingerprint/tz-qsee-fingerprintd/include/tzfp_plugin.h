/* SPDX-License-Identifier: GPL-2.0-or-later */
/*
 * tz-qsee-fingerprintd: Hardware Plugin Abstraction Layer
 *
 * Defines the vtable interface implemented by device-specific TrustZone
 * fingerprint plugins (such as Fairphone 4 Chipone ICNF7312). Each plugin
 * encapsulates platform GPIO sequencing, TrustZone TA loading, Keymaster
 * authentication token provisioning, and sensor command state machines.
 *
 * Copyright (C) 2026 Nitescu Ion Laurentiu <contact@nyl.ro>
 */

#ifndef TZFP_PLUGIN_H
#define TZFP_PLUGIN_H

#include <stdbool.h>
#include <stdint.h>

/**
 * struct tzfp_device_info - Static metadata describing a biometric sensor plugin
 * @plugin_name:       Short identifier for the plugin (e.g. "fairphone4").
 * @sensor_name:       Human-readable sensor model exported over D-Bus.
 * @compatible_str:    Device Tree root compatible string used for auto-detection.
 * @num_enroll_stages: Total number of samples required to complete enrollment.
 * @scan_type:         Sensor interaction model ("press" or "swipe").
 */
struct tzfp_device_info {
	const char *plugin_name;
	const char *sensor_name;
	const char *compatible_str;
	int         num_enroll_stages;
	const char *scan_type;
};

/**
 * struct tzfp_plugin - Hardware plugin operations table
 * @info:              Static device metadata exported to D-Bus clients.
 * @probe:             Verify that the target TrustZone TA is present and loadable.
 * @init:              Power on hardware, provision Keymaster key, and init TA.
 * @deinit:            Close TA session, unload trustlets, and power off sensor.
 * @enroll_start:      Initialize a new fingerprint enrollment session in TrustZone.
 * @enroll_step:       Wait for touch, capture frame, and advance enrollment stage.
 * @enroll_stop:       Cancel or conclude an active enrollment session.
 * @verify_start:      Initialize a fingerprint verification session in TrustZone.
 * @verify_step:       Wait for touch, capture frame, and match against enrolled DB.
 * @verify_stop:       Conclude an active verification session and reset sensor.
 * @get_enrolled_fids: Query TrustZone for all enrolled template IDs in active group.
 * @delete_fid:        Delete a specific template ID from TrustZone and flush DB.
 */
struct tzfp_plugin {
	struct tzfp_device_info info;

	/* Probe whether this plugin matches the current hardware */
	bool (*probe)(int qsee_fd);

	/* Lifecycle */
	int (*init)(int qsee_fd);
	void (*deinit)(int qsee_fd);

	/* Enrollment */
	int (*enroll_start)(int qsee_fd, const char *user, const char *finger);
	int (*enroll_step)(int qsee_fd, int *stages_remaining);
	void (*enroll_stop)(int qsee_fd);

	/* Verification / Authentication */
	int (*verify_start)(int qsee_fd, const char *user);
	int (*verify_step)(int qsee_fd, uint32_t *matched_fid, bool *matched);
	void (*verify_stop)(int qsee_fd);

	/* Management */
	int (*get_enrolled_fids)(int qsee_fd, const char *user, uint32_t *fids, int max_fids, int *count);
	int (*delete_fid)(int qsee_fd, const char *user, uint32_t fid);

	/* Optional: wake blocking wait in enroll_step/verify_step immediately on stop */
	void (*cancel)(void);
};

typedef const struct tzfp_plugin *(*tzfp_plugin_init_fn)(void);

#endif /* TZFP_PLUGIN_H */
