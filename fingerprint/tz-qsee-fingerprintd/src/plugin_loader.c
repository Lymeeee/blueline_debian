/* SPDX-License-Identifier: GPL-2.0-or-later */
/*
 * tz-qsee-fingerprintd: Dynamic Hardware Plugin Loader
 *
 * Automatically inspects /proc/device-tree/compatible to identify the host
 * mobile platform and dynamically loads the corresponding biometric sensor
 * plugin shared object via dlopen().
 *
 * Copyright (C) 2026 Nitescu Ion Laurentiu <contact@nyl.ro>
 */

#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#include "tzfp_core.h"
#include "tzfp_plugin.h"

/**
 * check_dt_compatible() - Match a substring against /proc/device-tree/compatible
 * @target_compat: Compatible string to search for (e.g. "fairphone,fp4").
 *
 * The kernel exposes the root Device Tree compatible property as a sequence of
 * NUL-terminated strings in /proc/device-tree/compatible. This helper iterates
 * across all NUL-separated entries to check for a platform match.
 *
 * Return: true if @target_compat is present, false otherwise.
 */
static bool check_dt_compatible(const char *target_compat)
{
	FILE *f = fopen("/proc/device-tree/compatible", "rb");
	char buf[1024];
	size_t len;
	size_t pos = 0;

	if (!f)
		return false;

	len = fread(buf, 1, sizeof(buf) - 1, f);
	fclose(f);

	if (len == 0)
		return false;

	buf[len] = '\0';

	/* The compatible string list in DT is NUL-separated */
	while (pos < len) {
		if (strstr(&buf[pos], target_compat))
			return true;
		pos += strlen(&buf[pos]) + 1;
	}

	return false;
}

/**
 * tzfp_load_plugin() - Resolve, dlopen, and probe the platform fingerprint plugin
 * @plugin_path_or_name: Optional explicit plugin path/name override, or NULL.
 * @qsee_fd:             Open file descriptor to /dev/qseecom_mobile passed to probe().
 *
 * Return: Pointer to initialized struct tzfp_plugin vtable, or NULL on failure.
 */
const struct tzfp_plugin *tzfp_load_plugin(const char *plugin_path_or_name, int qsee_fd)
{
	char path[512];
	void *handle = NULL;
	tzfp_plugin_init_fn init_fn;
	const struct tzfp_plugin *p;

	if (plugin_path_or_name && plugin_path_or_name[0] != '\0') {
		if (strchr(plugin_path_or_name, '/'))
			snprintf(path, sizeof(path), "%s", plugin_path_or_name);
		else
			snprintf(path, sizeof(path), "%s/libplugin_%s.so",
				 TZFP_PLUGIN_DIR, plugin_path_or_name);
		handle = dlopen(path, RTLD_NOW | RTLD_LOCAL);
	} else {
		/* Auto-detect platform via Device Tree compatible property */
		if (check_dt_compatible("google,blueline")) {
			g_message("Detected Google Pixel 3 (blueline) platform");
			snprintf(path, sizeof(path), "%s/libplugin_blueline_fpc.so", TZFP_PLUGIN_DIR);
			handle = dlopen(path, RTLD_NOW | RTLD_LOCAL);
			if (!handle) {
				handle = dlopen("/usr/lib/aarch64-linux-gnu/tz-qsee-fingerprintd/plugins/libplugin_blueline_fpc.so",
						RTLD_NOW | RTLD_LOCAL);
			}
			if (!handle) {
				handle = dlopen("./plugins/blueline_fpc1270/libplugin_blueline_fpc.so",
						RTLD_NOW | RTLD_LOCAL);
			}
		} else if (check_dt_compatible("fairphone,fp4")) {
			g_message("Detected Fairphone 4 platform");
			snprintf(path, sizeof(path), "%s/libplugin_fp4.so", TZFP_PLUGIN_DIR);
			handle = dlopen(path, RTLD_NOW | RTLD_LOCAL);
			if (!handle) {
				snprintf(path, sizeof(path), "%s/plugin_fp4.so", TZFP_PLUGIN_DIR);
				handle = dlopen(path, RTLD_NOW | RTLD_LOCAL);
			}
			if (!handle) {
				/* Also try local development build directory */
				handle = dlopen("./plugins/fp4_icnf7312/libplugin_fp4.so",
						RTLD_NOW | RTLD_LOCAL);
			}
		}
	}

	if (!handle) {
		g_warning("Failed to dlopen plugin: %s", dlerror());
		return NULL;
	}

	init_fn = (tzfp_plugin_init_fn)dlsym(handle, "tzfp_plugin_init");
	if (!init_fn) {
		g_warning("Missing tzfp_plugin_init in %s", path);
		dlclose(handle);
		return NULL;
	}

	p = init_fn();
	if (!p) {
		dlclose(handle);
		return NULL;
	}

	if (p->probe && !p->probe(qsee_fd)) {
		g_warning("Plugin %s probe failed", p->info.plugin_name);
		dlclose(handle);
		return NULL;
	}

	g_daemon.plugin_handle = handle;
	g_message("Loaded plugin: %s (%s)", p->info.plugin_name, p->info.sensor_name);
	return p;
}
