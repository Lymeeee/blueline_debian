/* SPDX-License-Identifier: GPL-2.0-or-later */
/*
 * tz-qsee-fingerprintd: Main Daemon Entry Point
 *
 * Universal bridge between Desktop/Mobile Linux (Phosh, GNOME, KDE, PAM)
 * and Qualcomm TrustZone QSEE biometric Trusted Applications.
 *
 * Copyright (C) 2026 Nitescu Ion Laurentiu <contact@nyl.ro>
 */

#include <errno.h>
#include <fcntl.h>
#include <gio/gio.h>
#include <glib-unix.h>
#include <glib.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#include "tzfp_core.h"
#include "tzfp_dbus.h"
#include "tzfp_listener.h"

struct tzfp_daemon g_daemon = {
	.qsee_fd = -1,
};

/**
 * on_sigterm() - GLib UNIX signal handler for SIGINT and SIGTERM
 * @user_data: Pointer to global struct tzfp_daemon instance.
 *
 * Quits the GLib main loop so the daemon can cleanly deinitialize the
 * hardware plugin, unload TrustZone TAs, and deregister listeners.
 *
 * Return: G_SOURCE_REMOVE to detach the signal source.
 */
static gboolean on_sigterm(gpointer user_data)
{
	struct tzfp_daemon *d = user_data;

	g_message("Termination signal caught, stopping daemon...");
	if (d->loop)
		g_main_loop_quit(d->loop);
	return G_SOURCE_REMOVE;
}

/**
 * on_bus_acquired() - Callback invoked when system D-Bus connection is established
 * @conn:      Active GDBusConnection to the system bus.
 * @name:      Requested D-Bus service name ("net.reactivated.Fprint").
 * @user_data: Pointer to global struct tzfp_daemon instance.
 */
static void on_bus_acquired(GDBusConnection *conn, const gchar *name, gpointer user_data)
{
	struct tzfp_daemon *d = user_data;

	d->connection = g_object_ref(conn);
	g_message("Acquired system bus for %s", name);
	tzfp_dbus_register_objects(d);
}

/**
 * on_name_acquired() - Callback invoked when net.reactivated.Fprint ownership succeeds
 * @conn:      Active GDBusConnection.
 * @name:      Acquired bus name.
 * @user_data: Pointer to global struct tzfp_daemon instance.
 */
static void on_name_acquired(GDBusConnection *conn, const gchar *name, gpointer user_data)
{
	(void)conn;
	(void)user_data;
	g_message("Successfully acquired bus name %s", name);
}

/**
 * on_name_lost() - Callback invoked if D-Bus name ownership is lost or denied
 * @conn:      Active GDBusConnection, or NULL if bus connection failed.
 * @name:      Target bus name.
 * @user_data: Pointer to global struct tzfp_daemon instance.
 */
static void on_name_lost(GDBusConnection *conn, const gchar *name, gpointer user_data)
{
	struct tzfp_daemon *d = user_data;

	(void)conn;
	g_warning("Lost or could not acquire bus name %s (is fprintd running?)", name);
	if (d->loop)
		g_main_loop_quit(d->loop);
}

/**
 * main() - Initialize QSEE listeners, hardware plugin, and D-Bus service loop
 * @argc: Argument count.
 * @argv: Argument vector.
 *
 * Startup sequence:
 * 1. Open /dev/qseecom_mobile.
 * 2. Register and start normal-world QSEE storage listener threads (ID 10 &
 *    ID 28672) BEFORE loading or initializing the biometric TA, because
 *    CMD_INIT and CMD_LOAD_DB immediately trigger re-entrant storage upcalls.
 * 3. Detect the platform via /proc/device-tree/compatible, load the matching
 *    hardware plugin, and run plugin->init() (power rail, Keymaster auth key
 *    provisioning, sensor calibration, and database load).
 * 4. Export net.reactivated.Fprint.Manager and Device/0 on the system D-Bus.
 *
 * Return: 0 on clean exit.
 */
int main(int argc, char **argv)
{
	const char *dev_node = TZFP_DEFAULT_DEV_NODE;
	const char *plugin_name = NULL;

	(void)argc;
	(void)argv;
	g_message("Starting tz-qsee-fingerprintd (Universal TrustZone Fingerprint Daemon)");

	/* 1. Open the mobile QSEE character device */
	g_daemon.qsee_fd = open(dev_node, O_RDWR);
	if (g_daemon.qsee_fd < 0) {
		g_warning("Could not open %s: %s (running in dry-run mode until driver is loaded)",
			  dev_node, strerror(errno));
	} else {
		g_message("Opened %s successfully", dev_node);

		/* 2. Start listener services for template and secure storage */
		tzfp_listener_start(g_daemon.qsee_fd, TZFP_STORAGE_DIR);
	}

	/* 3. Detect and load matching hardware plugin */
	g_daemon.plugin = tzfp_load_plugin(plugin_name, g_daemon.qsee_fd);
	if (!g_daemon.plugin) {
		g_warning("No matching hardware plugin could be loaded");
	} else if (g_daemon.qsee_fd >= 0) {
		int init_ret = g_daemon.plugin->init(g_daemon.qsee_fd);
		if (init_ret < 0) {
			g_warning("Hardware plugin '%s' init failed (%d); disabling device",
				  g_daemon.plugin->info.plugin_name, init_ret);
			g_daemon.plugin->deinit(g_daemon.qsee_fd);
			g_daemon.plugin = NULL;
		}
	}

	/* 4. Set up GLib event loop and UNIX signal handlers */
	g_daemon.loop = g_main_loop_new(NULL, FALSE);
	g_unix_signal_add(SIGINT, on_sigterm, &g_daemon);
	g_unix_signal_add(SIGTERM, on_sigterm, &g_daemon);

	/* 5. Request D-Bus ownership */
	g_daemon.owner_id = g_bus_own_name(G_BUS_TYPE_SYSTEM,
					   TZFP_DBUS_NAME,
					   G_BUS_NAME_OWNER_FLAGS_REPLACE,
					   on_bus_acquired,
					   on_name_acquired,
					   on_name_lost,
					   &g_daemon,
					   NULL);

	/* 6. Run main event loop */
	g_main_loop_run(g_daemon.loop);

	/* Cleanup */
	g_message("Shutting down daemon...");
	if (g_daemon.owner_id)
		g_bus_unown_name(g_daemon.owner_id);

	if (g_daemon.connection) {
		tzfp_dbus_unregister_objects(&g_daemon);
		g_object_unref(g_daemon.connection);
	}

	if (g_daemon.plugin && g_daemon.qsee_fd >= 0)
		g_daemon.plugin->deinit(g_daemon.qsee_fd);

	if (g_daemon.qsee_fd >= 0) {
		tzfp_listener_stop(g_daemon.qsee_fd);
		close(g_daemon.qsee_fd);
	}

	g_main_loop_unref(g_daemon.loop);
	return 0;
}
