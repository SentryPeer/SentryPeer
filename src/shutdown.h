/* SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only  */
/* Copyright (c) 2021 - 2026 Gavin Henry <ghenry@sentrypeer.org> */

#ifndef SENTRYPEER_SHUTDOWN_H
#define SENTRYPEER_SHUTDOWN_H 1

#include "conf.h"

// Seconds SentryPeer has to stop before it exits at once with status 1
#define SHUTDOWN_DEADLINE 10

void sentrypeer_shutdown(sentrypeer_config **config, unsigned int deadline);

#endif // SENTRYPEER_SHUTDOWN_H
