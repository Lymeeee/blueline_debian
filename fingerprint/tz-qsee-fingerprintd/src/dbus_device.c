/* SPDX-License-Identifier: GPL-2.0-or-later */
/*
 * tz-qsee-fingerprintd: D-Bus Device & Manager Interface
 *
 * Implements net.reactivated.Fprint.Manager and net.reactivated.Fprint.Device
 * interfaces compliant with fprintd client expectations (PAM, fprintd-enroll,
 * fprintd-verify).
 *
 * Copyright (C) 2026 Nitescu Ion Laurentiu <contact@nyl.ro>
 */

#include <gio/gio.h>
#include <glib.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "tzfp_core.h"
#include "tzfp_dbus.h"

static const gchar manager_introspection_xml[] =
"<node>"
"  <interface name='net.reactivated.Fprint.Manager'>"
"    <method name='GetDevices'>"
"      <arg type='ao' direction='out' name='devices'/>"
"    </method>"
"    <method name='GetDefaultDevice'>"
"      <arg type='o' direction='out' name='device'/>"
"    </method>"
"  </interface>"
"</node>";

static const gchar device_introspection_xml[] =
"<node>"
"  <interface name='net.reactivated.Fprint.Device'>"
"    <property name='name' type='s' access='read'/>"
"    <property name='num-enroll-stages' type='i' access='read'/>"
"    <property name='scan-type' type='s' access='read'/>"
"    <property name='finger-present' type='b' access='read'/>"
"    <property name='finger-needed' type='b' access='read'/>"
"    <method name='Claim'>"
"      <arg type='s' direction='in' name='username'/>"
"    </method>"
"    <method name='Release'/>"
"    <method name='ListEnrolledFingers'>"
"      <arg type='s' direction='in' name='username'/>"
"      <arg type='as' direction='out' name='fingers'/>"
"    </method>"
"    <method name='DeleteEnrolledFingers'>"
"      <arg type='s' direction='in' name='username'/>"
"    </method>"
"    <method name='DeleteEnrolledFingers2'/>"
"    <method name='DeleteEnrolledFinger'>"
"      <arg type='s' direction='in' name='finger_name'/>"
"    </method>"
"    <method name='EnrollStart'>"
"      <arg type='s' direction='in' name='finger_name'/>"
"    </method>"
"    <method name='EnrollStop'/>"
"    <method name='VerifyStart'>"
"      <arg type='s' direction='in' name='finger_name'/>"
"    </method>"
"    <method name='VerifyStop'/>"
"    <signal name='EnrollStatus'>"
"      <arg type='s' name='result'/>"
"      <arg type='b' name='done'/>"
"    </signal>"
"    <signal name='VerifyStatus'>"
"      <arg type='s' name='result'/>"
"      <arg type='b' name='done'/>"
"    </signal>"
"    <signal name='VerifyFingerSelected'>"
"      <arg type='s' name='finger_name'/>"
"    </signal>"
"  </interface>"
"</node>";

static GDBusNodeInfo *s_mgr_node = NULL;
static GDBusNodeInfo *s_dev_node = NULL;
static guint s_mgr_reg_id = 0;
static guint s_dev_reg_id = 0;

static pthread_t s_worker_thread;
static volatile bool s_worker_active = false;
static bool s_enrolling = false;
static bool s_verifying = false;
static guint s_client_watch_id = 0;

/*
 * Canonical fprintd finger identifiers ordered by standard assignment priority:
 */
static const char * const s_canonical_fingers[] = {
	"right-index-finger",
	"right-middle-finger",
	"right-ring-finger",
	"right-little-finger",
	"right-thumb",
	"left-index-finger",
	"left-middle-finger",
	"left-ring-finger",
	"left-little-finger",
	"left-thumb",
};

/**
 * stop_active_session() - Stop any running enroll/verify worker and hardware session
 * @d: Pointer to daemon context struct tzfp_daemon.
 *
 * Joins the background worker thread first before invoking plugin teardown
 * callbacks so that hardware reset pulses and TrustZone commands never race
 * with an active worker loop.
 */
static void stop_active_session(struct tzfp_daemon *d)
{
	s_worker_active = false;
	if (d->plugin && d->plugin->cancel)
		d->plugin->cancel();
	if (s_worker_thread) {
		pthread_join(s_worker_thread, NULL);
		s_worker_thread = 0;
	}
	if (s_enrolling) {
		if (d->plugin && d->plugin->enroll_stop)
			d->plugin->enroll_stop(d->qsee_fd);
		s_enrolling = false;
	}
	if (s_verifying) {
		if (d->plugin && d->plugin->verify_stop)
			d->plugin->verify_stop(d->qsee_fd);
		s_verifying = false;
	}
}

/**
 * get_state_file_path() - Construct path to persistent user fingerprint list
 * @user: Target username string, or NULL for system default.
 *
 * Return: Heap-allocated path string in /var/lib/tz-qsee-fingerprintd/.
 */
static char *get_state_file_path(const char *user)
{
	const char *target = (user && user[0]) ? user : "default";

	g_mkdir_with_parents(TZFP_STATE_DIR, 0700);
	return g_strdup_printf("%s/%s.fingers", TZFP_STATE_DIR, target);
}

/**
 * load_enrolled_fingers() - Load enrolled finger name strings from storage
 * @user: Username to query.
 *
 * Reads newline-delimited finger identifier strings from the user state file.
 *
 * Return: GList of allocated strings, or NULL if no templates exist.
 */
static GList *load_enrolled_fingers(const char *user)
{
	char *path = get_state_file_path(user);
	char *content = NULL;
	GList *list = NULL;
	int i;

	if (g_file_get_contents(path, &content, NULL, NULL)) {
		char **lines = g_strsplit(content, "\n", -1);
		for (i = 0; lines[i]; i++) {
			g_strstrip(lines[i]);
			if (lines[i][0] != '\0')
				list = g_list_append(list, g_strdup(lines[i]));
		}
		g_strfreev(lines);
		g_free(content);
	}

	g_free(path);
	return list;
}

/**
 * save_enrolled_fingers() - Persist updated enrolled finger list to disk
 * @user: Target username.
 * @list: GList of finger name strings.
 */
static void save_enrolled_fingers(const char *user, GList *list)
{
	char *path = get_state_file_path(user);
	GString *s = g_string_new("");
	GList *l;

	for (l = list; l; l = l->next)
		g_string_append_printf(s, "%s\n", (char *)l->data);

	g_file_set_contents(path, s->str, s->len, NULL);
	g_string_free(s, TRUE);
	g_free(path);
}

/**
 * pick_unused_finger_name() - Find the first canonical finger name not in list
 * @list: GList of currently enrolled finger name strings.
 *
 * Return: Constant canonical finger name string.
 */
static const char *pick_unused_finger_name(GList *list)
{
	size_t i;

	for (i = 0; i < G_N_ELEMENTS(s_canonical_fingers); i++) {
		if (!g_list_find_custom(list, s_canonical_fingers[i],
					(GCompareFunc)g_strcmp0))
			return s_canonical_fingers[i];
	}

	return "right-index-finger";
}

/**
 * sync_enrolled_fingers() - Reconcile user finger list with TrustZone database
 * @d: Pointer to daemon context struct tzfp_daemon.
 * @user: Username to synchronize.
 *
 * Queries the hardware plugin for the active enrolled template FIDs in
 * TrustZone (CMD 0x0E) and ensures the local finger list has the exact same
 * cardinality. If TrustZone contains more templates than recorded in the local
 * state file (for example, when multiple templates were enrolled under the
 * default finger name), unused canonical finger names are assigned and saved.
 *
 * Return: Synchronized GList of allocated finger name strings.
 */
static GList *sync_enrolled_fingers(struct tzfp_daemon *d, const char *user)
{
	const char *target = (user && user[0]) ? user :
			     (d->claimed_user ? d->claimed_user : "debian");
	GList *list = load_enrolled_fingers(target);
	uint32_t fids[10] = {};
	int fid_count = 0;
	bool changed = false;

	if (!s_worker_active && d->plugin && d->plugin->get_enrolled_fids &&
	    d->plugin->get_enrolled_fids(d->qsee_fd, target, fids, 10, &fid_count) == 0) {
		while ((int)g_list_length(list) > fid_count) {
			GList *last = g_list_last(list);
			g_free(last->data);
			list = g_list_delete_link(list, last);
			changed = true;
		}
		while ((int)g_list_length(list) < fid_count) {
			const char *next_name = pick_unused_finger_name(list);
			list = g_list_append(list, g_strdup(next_name));
			changed = true;
		}
		if (changed)
			save_enrolled_fingers(target, list);
	}

	return list;
}

/**
 * lookup_finger_name_for_fid() - Map a TrustZone template FID to its finger name
 * @d: Pointer to daemon context struct tzfp_daemon.
 * @user: Active username.
 * @fid: Matched template FID returned by verify_step.
 *
 * Return: Newly allocated finger name string.
 */
static char *lookup_finger_name_for_fid(struct tzfp_daemon *d,
					const char *user,
					uint32_t fid)
{
	const char *target = (user && user[0]) ? user : "debian";
	GList *list = load_enrolled_fingers(target);
	uint32_t fids[10] = {};
	int fid_count = 0;
	char *matched_name = NULL;
	int i;

	if (fid != 0 && d->plugin && d->plugin->get_enrolled_fids &&
	    d->plugin->get_enrolled_fids(d->qsee_fd, target, fids, 10, &fid_count) == 0) {
		for (i = 0; i < fid_count; i++) {
			if (fids[i] == fid) {
				const char *nth = g_list_nth_data(list, (guint)i);
				if (nth)
					matched_name = g_strdup(nth);
				break;
			}
		}
	}

	if (!matched_name) {
		if (list && list->data)
			matched_name = g_strdup((const char *)list->data);
		else
			matched_name = g_strdup("right-index-finger");
	}

	g_list_free_full(list, g_free);
	return matched_name;
}

/**
 * on_client_vanished() - D-Bus name watcher callback for client disconnects
 * @conn: Active D-Bus connection.
 * @name: Unique bus name of disconnected client (e.g. :1.42).
 * @user_data: Pointer to daemon context struct tzfp_daemon.
 *
 * If a client application (e.g. fprintd-enroll, PAM module) crashes or exits
 * abnormally without issuing Release or EnrollStop, this handler cancels the
 * background worker thread, aborts the hardware scan mode, and releases the
 * device claim so subsequent operations do not lock up.
 */
static void on_client_vanished(GDBusConnection *conn, const gchar *name, gpointer user_data)
{
	struct tzfp_daemon *d = user_data;
	g_message("Client %s disconnected, cleaning up session", name);
	stop_active_session(d);
	g_free(d->claimed_user);
	d->claimed_user = NULL;
	if (s_client_watch_id) {
		g_bus_unwatch_name(s_client_watch_id);
		s_client_watch_id = 0;
	}
}

/**
 * enroll_worker() - Background thread driving the multi-stage enrollment loop
 * @arg: Thread argument (unused, accesses g_daemon global).
 *
 * Continuously polls plugin->enroll_step() until all stages are accepted or the
 * session is terminated. Emits D-Bus signals (EnrollStatus) on each accepted
 * stage or retry event, and updates the local user profile upon completion.
 *
 * Return: NULL on thread termination.
 */
static void *enroll_worker(void *arg)
{
	struct tzfp_daemon *d = &g_daemon;

	g_message("Enrollment worker started for %s, finger %s", d->claimed_user, d->active_finger);

	while (s_worker_active) {
		int rem = -1;
		int ret = d->plugin->enroll_step(d->qsee_fd, &rem);
		if (ret == -ECANCELED)
			break;
		if (ret == 0) {
			bool done = (rem == 0);
			const char *status_str = done ? "enroll-completed" : "enroll-stage-passed";

			g_message("Enrollment step passed (remaining: %d, done: %d)", rem, done);

			g_dbus_connection_emit_signal(d->connection,
						     NULL,
						     TZFP_DEV_PATH,
						     "net.reactivated.Fprint.Device",
						     "EnrollStatus",
						     g_variant_new("(sb)", status_str, done),
						     NULL);
			if (done) {
				GList *list = load_enrolled_fingers(d->claimed_user);
				if (!g_list_find_custom(list, d->active_finger, (GCompareFunc)g_strcmp0)) {
					list = g_list_append(list, g_strdup(d->active_finger));
					save_enrolled_fingers(d->claimed_user, list);
				}
				g_list_free_full(list, g_free);
				s_enrolling = false;
				s_worker_active = false;
				list = sync_enrolled_fingers(d, d->claimed_user);
				g_list_free_full(list, g_free);
				break;
			}
		} else if (ret != -EAGAIN) {
			g_dbus_connection_emit_signal(d->connection,
						     NULL,
						     TZFP_DEV_PATH,
						     "net.reactivated.Fprint.Device",
						     "EnrollStatus",
						     g_variant_new("(sb)", "enroll-retry-scan", FALSE),
						     NULL);
			g_usleep(50000);
		} else if (!d->plugin->cancel) {
			g_usleep(50000); /* Polling backoff only for non-eventfd plugins */
		}
	}

	s_worker_active = false;
	return NULL;
}

/**
 * verify_worker() - Background thread driving the biometric verification loop
 * @arg: Thread argument (unused).
 *
 * Polls plugin->verify_step() for incoming finger contact and matches it against
 * the TrustZone enrolled template database. Emits VerifyFingerSelected and
 * VerifyStatus D-Bus signals reporting verify-match or verify-no-match.
 *
 * Return: NULL on thread termination.
 */
static void *verify_worker(void *arg)
{
	struct tzfp_daemon *d = &g_daemon;

	(void)arg;
	g_message("Verification worker started");

	while (s_worker_active) {
		uint32_t fid = 0;
		bool matched = false;

		int ret = d->plugin->verify_step(d->qsee_fd, &fid, &matched);
		if (ret == -ECANCELED)
			break;
		if (ret == 0 && matched) {
			char *matched_finger = lookup_finger_name_for_fid(d, d->claimed_user, fid);

			g_message("Verification matched fid=0x%08x (%s)", fid, matched_finger);
			g_dbus_connection_emit_signal(d->connection,
						     NULL,
						     TZFP_DEV_PATH,
						     "net.reactivated.Fprint.Device",
						     "VerifyFingerSelected",
						     g_variant_new("(s)", matched_finger),
						     NULL);
			g_dbus_connection_emit_signal(d->connection,
						     NULL,
						     TZFP_DEV_PATH,
						     "net.reactivated.Fprint.Device",
						     "VerifyStatus",
						     g_variant_new("(sb)", "verify-match", TRUE),
						     NULL);
			g_free(matched_finger);
			s_verifying = false;
			break;
		} else if (ret == 0 && !matched) {
			g_dbus_connection_emit_signal(d->connection,
						     NULL,
						     TZFP_DEV_PATH,
						     "net.reactivated.Fprint.Device",
						     "VerifyStatus",
						     g_variant_new("(sb)", "verify-no-match", FALSE),
						     NULL);
			g_usleep(50000);
		} else if (!d->plugin->cancel || ret != -EAGAIN) {
			g_usleep(50000);
		}
	}

	s_worker_active = false;
	return NULL;
}

/**
 * handle_manager_method() - Dispatcher for net.reactivated.Fprint.Manager calls
 * @conn: D-Bus connection.
 * @sender: Calling bus name.
 * @object_path: Object path (/net/reactivated/Fprint/Manager).
 * @interface_name: Interface name.
 * @method_name: Invoked method (GetDevices, GetDefaultDevice).
 * @parameters: Input parameters variant tuple.
 * @invocation: Invocation handle for returning result or error.
 * @user_data: User data pointer.
 */
static void handle_manager_method(GDBusConnection *conn,
				  const gchar *sender,
				  const gchar *object_path,
				  const gchar *interface_name,
				  const gchar *method_name,
				  GVariant *parameters,
				  GDBusMethodInvocation *invocation,
				  gpointer user_data)
{
	struct tzfp_daemon *d = &g_daemon;

	if (g_strcmp0(method_name, "GetDevices") == 0) {
		GVariantBuilder builder;
		g_variant_builder_init(&builder, G_VARIANT_TYPE("ao"));
		if (d->plugin)
			g_variant_builder_add(&builder, "o", TZFP_DEV_PATH);
		g_dbus_method_invocation_return_value(invocation, g_variant_new("(ao)", &builder));
	} else if (g_strcmp0(method_name, "GetDefaultDevice") == 0) {
		if (d->plugin)
			g_dbus_method_invocation_return_value(invocation, g_variant_new("(o)", TZFP_DEV_PATH));
		else
			g_dbus_method_invocation_return_dbus_error(invocation,
								  "net.reactivated.Fprint.Error.NoSuchDevice",
								  "No supported fingerprint device found");
	} else {
		g_dbus_method_invocation_return_error(invocation,
						      G_DBUS_ERROR,
						      G_DBUS_ERROR_UNKNOWN_METHOD,
						      "Unknown method %s", method_name);
	}
}

/**
 * handle_device_method() - Dispatcher for net.reactivated.Fprint.Device calls
 * @conn: D-Bus connection.
 * @sender: Unique name of caller.
 * @object_path: Object path (/net/reactivated/Fprint/Device/0).
 * @interface_name: Interface name.
 * @method_name: Invoked method (Claim, Release, EnrollStart, VerifyStart, etc.).
 * @parameters: Input parameters.
 * @invocation: Invocation handle.
 * @user_data: User data pointer.
 */
static void handle_device_method(GDBusConnection *conn,
				 const gchar *sender,
				 const gchar *object_path,
				 const gchar *interface_name,
				 const gchar *method_name,
				 GVariant *parameters,
				 GDBusMethodInvocation *invocation,
				 gpointer user_data)
{
	struct tzfp_daemon *d = &g_daemon;

	if (!d->plugin) {
		g_dbus_method_invocation_return_dbus_error(invocation,
							  "net.reactivated.Fprint.Error.NoSuchDevice",
							  "Fingerprint hardware is not available");
		return;
	}

	if (g_strcmp0(method_name, "Claim") == 0) {
		const gchar *user;
		g_variant_get(parameters, "(&s)", &user);
		const char *target_user = (user && user[0]) ? user : "default";

		if (d->claimed_user) {
			if (g_strcmp0(d->claimed_user, target_user) == 0) {
				g_message("Device already claimed by %s, resetting active session", target_user);
				stop_active_session(d);
			} else {
				g_dbus_method_invocation_return_dbus_error(invocation,
									  "net.reactivated.Fprint.Error.AlreadyInUse",
									  "Device already claimed");
				return;
			}
		} else {
			d->claimed_user = g_strdup(target_user);
		}

		if (s_client_watch_id) {
			g_bus_unwatch_name(s_client_watch_id);
			s_client_watch_id = 0;
		}
		if (sender && sender[0]) {
			s_client_watch_id = g_bus_watch_name_on_connection(conn,
									    sender,
									    G_BUS_NAME_WATCHER_FLAGS_NONE,
									    NULL,
									    on_client_vanished,
									    d,
									    NULL);
		}

		g_dbus_method_invocation_return_value(invocation, NULL);
	} else if (g_strcmp0(method_name, "Release") == 0) {
		stop_active_session(d);
		if (s_client_watch_id) {
			g_bus_unwatch_name(s_client_watch_id);
			s_client_watch_id = 0;
		}
		g_free(d->claimed_user);
		d->claimed_user = NULL;
		g_dbus_method_invocation_return_value(invocation, NULL);
	} else if (g_strcmp0(method_name, "ListEnrolledFingers") == 0) {
		const gchar *user;
		const char *target_user;
		GList *list;
		GList *l;
		GVariantBuilder builder;

		g_variant_get(parameters, "(&s)", &user);
		target_user = (user && user[0]) ? user :
			      (d->claimed_user ? d->claimed_user : "debian");
		list = sync_enrolled_fingers(d, target_user);
		g_variant_builder_init(&builder, G_VARIANT_TYPE("as"));
		for (l = list; l; l = l->next)
			g_variant_builder_add(&builder, "s", (char *)l->data);
		g_list_free_full(list, g_free);
		g_dbus_method_invocation_return_value(invocation, g_variant_new("(as)", &builder));
	} else if (g_strcmp0(method_name, "DeleteEnrolledFingers") == 0 ||
		   g_strcmp0(method_name, "DeleteEnrolledFingers2") == 0) {
		const char *user = d->claimed_user ? d->claimed_user : "debian";
		uint32_t fids[10] = {};
		int fid_count = 0;
		char *path;
		int i;

		stop_active_session(d);
		path = get_state_file_path(user);
		unlink(path);
		g_free(path);
		if (d->plugin && d->plugin->get_enrolled_fids && d->plugin->delete_fid &&
		    d->plugin->get_enrolled_fids(d->qsee_fd, user, fids, 10, &fid_count) == 0) {
			for (i = 0; i < fid_count; i++)
				d->plugin->delete_fid(d->qsee_fd, user, fids[i]);
		} else if (d->plugin && d->plugin->delete_fid) {
			d->plugin->delete_fid(d->qsee_fd, user, 0);
		}
		g_dbus_method_invocation_return_value(invocation, NULL);
	} else if (g_strcmp0(method_name, "DeleteEnrolledFinger") == 0) {
		const gchar *finger_name;
		const char *user = d->claimed_user ? d->claimed_user : "debian";
		GList *list;
		GList *filtered = NULL;
		GList *l;
		uint32_t fids[10] = {};
		int fid_count = 0;
		int idx = 0;
		int target_idx = -1;

		g_variant_get(parameters, "(&s)", &finger_name);
		stop_active_session(d);
		list = sync_enrolled_fingers(d, user);
		for (l = list; l; l = l->next, idx++) {
			if (g_strcmp0((char *)l->data, finger_name) == 0 && target_idx < 0)
				target_idx = idx;
			else
				filtered = g_list_append(filtered, g_strdup((char *)l->data));
		}
		if (target_idx >= 0 && d->plugin &&
		    d->plugin->get_enrolled_fids && d->plugin->delete_fid &&
		    d->plugin->get_enrolled_fids(d->qsee_fd, user, fids, 10, &fid_count) == 0 &&
		    target_idx < fid_count) {
			d->plugin->delete_fid(d->qsee_fd, user, fids[target_idx]);
		}
		save_enrolled_fingers(user, filtered);
		g_list_free_full(list, g_free);
		g_list_free_full(filtered, g_free);
		g_dbus_method_invocation_return_value(invocation, NULL);
	} else if (g_strcmp0(method_name, "EnrollStart") == 0) {
		const gchar *finger_name;
		const char *target_finger;
		const char *user = d->claimed_user ? d->claimed_user : "debian";
		GList *list;

		g_variant_get(parameters, "(&s)", &finger_name);
		stop_active_session(d);
		list = sync_enrolled_fingers(d, user);
		if (g_list_length(list) >= 5) {
			g_list_free_full(list, g_free);
			g_dbus_method_invocation_return_dbus_error(
				invocation,
				"net.reactivated.Fprint.Error.NoStorage",
				"Maximum of 5 fingerprints already enrolled in TrustZone");
			return;
		}
		if (g_list_find_custom(list, finger_name, (GCompareFunc)g_strcmp0)) {
			target_finger = pick_unused_finger_name(list);
			g_message("Finger %s already enrolled for %s; assigning %s",
				  finger_name, user, target_finger);
		} else {
			target_finger = finger_name;
		}
		g_free(d->active_finger);
		d->active_finger = g_strdup(target_finger);
		g_list_free_full(list, g_free);
		d->plugin->enroll_start(d->qsee_fd, user, d->active_finger);
		s_enrolling = true;
		s_worker_active = true;
		pthread_create(&s_worker_thread, NULL, enroll_worker, NULL);
		g_dbus_method_invocation_return_value(invocation, NULL);
	} else if (g_strcmp0(method_name, "EnrollStop") == 0) {
		stop_active_session(d);
		g_dbus_method_invocation_return_value(invocation, NULL);
	} else if (g_strcmp0(method_name, "VerifyStart") == 0) {
		const gchar *finger_name;
		g_variant_get(parameters, "(&s)", &finger_name);
		stop_active_session(d);
		d->plugin->verify_start(d->qsee_fd, d->claimed_user);
		s_verifying = true;
		s_worker_active = true;
		pthread_create(&s_worker_thread, NULL, verify_worker, NULL);
		g_dbus_method_invocation_return_value(invocation, NULL);
	} else if (g_strcmp0(method_name, "VerifyStop") == 0) {
		stop_active_session(d);
		g_dbus_method_invocation_return_value(invocation, NULL);
	} else {
		g_dbus_method_invocation_return_error(invocation,
						      G_DBUS_ERROR,
						      G_DBUS_ERROR_UNKNOWN_METHOD,
						      "Unknown method %s", method_name);
	}
}

/**
 * handle_device_get_property() - Query D-Bus properties on Device interface
 * @conn: D-Bus connection.
 * @sender: Calling bus name.
 * @object_path: Object path.
 * @interface_name: Interface name.
 * @property_name: Target property (name, num-enroll-stages, scan-type, etc.).
 * @error: GError output pointer.
 * @user_data: User data pointer.
 *
 * Return: GVariant containing property value, or NULL if property unknown.
 */
static GVariant *handle_device_get_property(GDBusConnection *conn,
					    const gchar *sender,
					    const gchar *object_path,
					    const gchar *interface_name,
					    const gchar *property_name,
					    GError **error,
					    gpointer user_data)
{
	struct tzfp_daemon *d = &g_daemon;

	if (g_strcmp0(property_name, "name") == 0) {
		return g_variant_new_string(d->plugin ? d->plugin->info.sensor_name : "Qualcomm Fingerprint Sensor");
	} else if (g_strcmp0(property_name, "num-enroll-stages") == 0) {
		return g_variant_new_int32(d->plugin ? d->plugin->info.num_enroll_stages : 12);
	} else if (g_strcmp0(property_name, "scan-type") == 0) {
		return g_variant_new_string(d->plugin ? d->plugin->info.scan_type : "press");
	} else if (g_strcmp0(property_name, "finger-present") == 0) {
		return g_variant_new_boolean(FALSE);
	} else if (g_strcmp0(property_name, "finger-needed") == 0) {
		return g_variant_new_boolean(TRUE);
	}

	return NULL;
}

static const GDBusInterfaceVTable s_mgr_vtable = {
	.method_call = handle_manager_method,
};

static const GDBusInterfaceVTable s_dev_vtable = {
	.method_call = handle_device_method,
	.get_property = handle_device_get_property,
};

/**
 * tzfp_dbus_register_objects() - Export D-Bus Manager and Device object paths
 * @d: Pointer to daemon context structure.
 *
 * Return: 0 on success, negative integer on D-Bus registration error.
 */
int tzfp_dbus_register_objects(struct tzfp_daemon *d)
{
	GError *err = NULL;

	s_mgr_node = g_dbus_node_info_new_for_xml(manager_introspection_xml, &err);
	if (!s_mgr_node) {
		g_printerr("Failed to parse manager XML: %s\n", err->message);
		return -1;
	}

	s_dev_node = g_dbus_node_info_new_for_xml(device_introspection_xml, &err);
	if (!s_dev_node) {
		g_printerr("Failed to parse device XML: %s\n", err->message);
		return -1;
	}

	s_mgr_reg_id = g_dbus_connection_register_object(d->connection,
							 TZFP_MGR_PATH,
							 s_mgr_node->interfaces[0],
							 &s_mgr_vtable,
							 d, NULL, &err);
	if (!s_mgr_reg_id) {
		g_printerr("Failed to register Manager object: %s\n", err->message);
		return -1;
	}

	s_dev_reg_id = g_dbus_connection_register_object(d->connection,
							 TZFP_DEV_PATH,
							 s_dev_node->interfaces[0],
							 &s_dev_vtable,
							 d, NULL, &err);
	if (!s_dev_reg_id) {
		g_printerr("Failed to register Device object: %s\n", err->message);
		return -1;
	}

	g_message("D-Bus objects registered on %s", TZFP_DBUS_NAME);
	return 0;
}

/**
 * tzfp_dbus_unregister_objects() - Unregister D-Bus objects upon daemon shutdown
 * @d: Pointer to daemon context structure.
 */
void tzfp_dbus_unregister_objects(struct tzfp_daemon *d)
{
	if (s_mgr_reg_id)
		g_dbus_connection_unregister_object(d->connection, s_mgr_reg_id);
	if (s_dev_reg_id)
		g_dbus_connection_unregister_object(d->connection, s_dev_reg_id);
}
