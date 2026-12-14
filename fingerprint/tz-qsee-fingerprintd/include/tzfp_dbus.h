/* SPDX-License-Identifier: GPL-2.0-or-later */
/*
 * tz-qsee-fingerprintd: D-Bus Object Registration Interface
 *
 * Declares registration and teardown routines for the net.reactivated.Fprint
 * Manager and Device D-Bus interfaces.
 *
 * Copyright (C) 2026 Nitescu Ion Laurentiu <contact@nyl.ro>
 */

#ifndef TZFP_DBUS_H
#define TZFP_DBUS_H

#include "tzfp_core.h"

int tzfp_dbus_register_objects(struct tzfp_daemon *d);
void tzfp_dbus_unregister_objects(struct tzfp_daemon *d);

#endif /* TZFP_DBUS_H */
