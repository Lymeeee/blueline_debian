/* SPDX-License-Identifier: GPL-2.0-or-later */
/*
 * tz-qsee-fingerprintd: Core Daemon Context and Configuration Constants
 *
 * Defines the global daemon state structure, D-Bus bus/object paths, and
 * filesystem storage paths used across the daemon core, listener threads,
 * and hardware plugins.
 *
 * Copyright (C) 2026 Nitescu Ion Laurentiu <contact@nyl.ro>
 */

#ifndef TZFP_CORE_H
#define TZFP_CORE_H

#include <gio/gio.h>
#include <glib.h>
#include <stdbool.h>
#include <stdint.h>

#include "tzfp_listener.h"
#include "tzfp_plugin.h"

/* Standard fprintd D-Bus service name and object paths */
#define TZFP_DBUS_NAME		"net.reactivated.Fprint"
#define TZFP_MGR_PATH		"/net/reactivated/Fprint/Manager"
#define TZFP_DEV_PATH		"/net/reactivated/Fprint/Device/0"

/* Default device node, persistent template storage, and plugin directories */
#define TZFP_DEFAULT_DEV_NODE	"/dev/qseecom_mobile"
#define TZFP_STORAGE_DIR	"/var/lib/tz-qsee-fingerprintd/templates"
#define TZFP_STATE_DIR		"/var/lib/tz-qsee-fingerprintd"
#define TZFP_PLUGIN_DIR		"/usr/lib/tz-qsee-fingerprintd/plugins"
#define TZFP_CONFIG_PATH	"/etc/tz-qsee-fingerprintd/tz-qsee-fingerprintd.conf"

/**
 * struct tzfp_daemon - Global runtime state for tz-qsee-fingerprintd
 * @loop:          Main GLib event loop driving D-Bus and signal callbacks.
 * @connection:    Active system D-Bus connection handle.
 * @owner_id:      D-Bus bus-name ownership token returned by g_bus_own_name().
 * @qsee_fd:       Open file descriptor to /dev/qseecom_mobile.
 * @plugin:        Pointer to the loaded hardware plugin dispatch table.
 * @plugin_handle: Shared library handle returned by dlopen().
 * @claimed_user:  Username currently holding a Claim() lock on Device/0.
 * @busy:          True when an enrollment or verification worker is active.
 * @action_cancel: Cancellation flag for active operations.
 * @active_finger: Canonical finger name targeted by the current session.
 * @enroll_stage:  Current stage counter during multi-step enrollment.
 */
struct tzfp_daemon {
	GMainLoop                *loop;
	GDBusConnection          *connection;
	guint                     owner_id;
	int                       qsee_fd;
	const struct tzfp_plugin *plugin;
	void                     *plugin_handle;

	/* Current claim state */
	char                     *claimed_user;
	bool                      busy;
	bool                      action_cancel;

	/* Active session */
	char                     *active_finger;
	int                       enroll_stage;
};

extern struct tzfp_daemon g_daemon;

const struct tzfp_plugin *tzfp_load_plugin(const char *plugin_path_or_name, int qsee_fd);

#endif /* TZFP_CORE_H */
