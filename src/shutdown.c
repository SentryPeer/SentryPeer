/* SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only  */
/* Copyright (c) 2021 - 2026 Gavin Henry <ghenry@sentrypeer.org> */

#define _GNU_SOURCE

#include <errno.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <syslog.h>
#include <time.h>
#include <unistd.h>

#include "config.h"
#include "shutdown.h"
#include "http_daemon.h"
#include "sip_daemon.h"

#if HAVE_OPENDHT_C != 0
#include "peer_to_peer_dht.h"
#endif // HAVE_OPENDHT_C

// Ends the process once `deadline` seconds have passed. This writes nothing,
// so a blocked stderr can't stop it, and _exit() never returns to code that
// frees what other threads still use.
// pthread_create requires a void * callback argument.
// cppcheck-suppress constParameterCallback
static void *shutdown_watchdog(void *deadline)
{
	struct timespec left = { .tv_sec = (time_t)(uintptr_t)deadline };
	while (nanosleep(&left, &left) != 0 && errno == EINTR) {
	}
	_exit(EXIT_FAILURE);
}

// A stop that fails hasn't shown that what it started is done with the
// config, so end the process rather than free it
static void stopped_or_exit(int stopped, char const *what)
{
	if (stopped != EXIT_SUCCESS) {
		fprintf(stderr, "Issue cleanly stopping %s, exiting now.\n",
			what);
		_exit(EXIT_FAILURE);
	}
}

// Stops what main() started, then frees `config`. If that, or anything
// after it before the process ends, takes longer than `deadline` seconds,
// the process exits at once with status 1 and events still being saved are
// lost.
void sentrypeer_shutdown(sentrypeer_config **config_ptr, unsigned int deadline)
{
	pthread_t watchdog;
	if (pthread_create(&watchdog, NULL, shutdown_watchdog,
			   (void *)(uintptr_t)deadline) != 0) {
		// Nothing would bound the shutdown, so don't start it
		_exit(EXIT_FAILURE);
	}
	pthread_detach(watchdog);

	sentrypeer_config *config = *config_ptr;
	if (config->debug_mode || config->verbose_mode) {
		fprintf(stderr, "Stopping %s...\n", PACKAGE_NAME);
		if (config->syslog_mode) {
			syslog(LOG_ERR, "Stopping %s...\n", PACKAGE_NAME);
		}
	}

	// Each stop returns once nothing it started can use `config`
	if (config->api_mode) {
		stopped_or_exit(http_daemon_stop(config), "http_daemon");
	}

	if (config->sip_mode) {
		stopped_or_exit(sip_daemon_stop(config), "sip_daemon");
	}

#if HAVE_OPENDHT_C != 0
	// dht_runner_delete() joins the thread that runs the DHT callbacks
	if (config->p2p_dht_mode) {
		stopped_or_exit(peer_to_peer_dht_stop(config),
				"peer_to_peer_dht");
	}
#endif // HAVE_OPENDHT_C

	if (config->debug_mode || config->verbose_mode) {
		fprintf(stderr, "Stopped %s\n", PACKAGE_NAME);
		if (config->syslog_mode) {
			syslog(LOG_ERR, "Stopped %s\n", PACKAGE_NAME);
		}
	}
	sentrypeer_config_destroy(config_ptr);
}
