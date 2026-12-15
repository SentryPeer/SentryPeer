/* SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only  */
/* Copyright (c) 2021 - 2026 Gavin Henry <ghenry@sentrypeer.org> */

#define _GNU_SOURCE

#include <stdarg.h>
#include <stddef.h>
#include <setjmp.h>
#include <stdint.h>
#include <cmocka.h>

#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>
#include <arpa/inet.h>
#include <netinet/in.h>
#include <sys/socket.h>
#include <sys/wait.h>

#include "config.h"
#include "test_shutdown.h"
#include "../../src/conf.h"
#include "../../src/http_daemon.h"
#include "../../src/shutdown.h"
#include "../../src/sip_daemon.h"
#include "../../src/utils.h"

#if HAVE_RUST != 0
#include "../../src/sentrypeer_rust.h"
#endif

#if HAVE_OPENDHT_C != 0
#include <opendht/opendht_c.h>
#include "../../src/bad_actor.h"
#include "../../src/peer_to_peer_dht.h"
#endif

#define SIP_PROBE                                                              \
	"OPTIONS sip:x SIP/2.0\r\n"                                            \
	"Via: SIP/2.0/UDP 127.0.0.1:5099;branch=z9hG4bK-p\r\n"                 \
	"From: <sip:a@127.0.0.1>;tag=1\r\nTo: <sip:b@127.0.0.1>\r\n"           \
	"Call-ID: probe\r\nCSeq: 1 OPTIONS\r\n\r\n"

// Shutdown in the tests that expect it to be ended by the deadline
#define TEST_DEADLINE 1

// Written to by a child as it starts shutting down
static int stopping_fd = -1;

// Signals the parent, then shuts down
static void child_shutdown(sentrypeer_config **config, unsigned int deadline)
{
	char c = 1;
	if (write(stopping_fd, &c, 1) != 1) {
		_exit(2);
	}
	sentrypeer_shutdown(config, deadline);
}

// Runs `child` in a forked process, so a forced exit ends only that. Returns
// its wait status, and in `seconds` how long it took to exit once it began
// shutting down. A child returns, or exits 0, only if shutdown returned.
static int run_in_child(void (*child)(void), double *seconds)
{
	int stopping[2];
	assert_int_equal(pipe(stopping), 0);
	pid_t pid = fork();
	assert_true(pid >= 0);
	if (pid == 0) {
		// Ends the child if nothing else does
		alarm(30);
		close(stopping[0]);
		stopping_fd = stopping[1];
		child();
		_exit(EXIT_SUCCESS);
	}

	close(stopping[1]);
	struct pollfd began = { .fd = stopping[0], .events = POLLIN };
	int ready;
	do {
		ready = poll(&began, 1, -1);
	} while (ready < 0 && errno == EINTR);
	struct timespec start, end;
	clock_gettime(CLOCK_MONOTONIC, &start);
	int status = 0;
	assert_int_equal(waitpid(pid, &status, 0), pid);
	clock_gettime(CLOCK_MONOTONIC, &end);
	close(stopping[0]);
	assert_int_equal(ready, 1);
	assert_true(began.revents & POLLIN);

	*seconds = (double)(end.tv_sec - start.tv_sec) +
		   (double)(end.tv_nsec - start.tv_nsec) / 1e9;
	return status;
}

// Asserts that `child` was ended by the shutdown deadline: not by finishing
// shutdown, which exits 0, nor by its alarm
static void assert_ended_by_deadline(void (*child)(void))
{
	double seconds = 0;
	int status = run_in_child(child, &seconds);
	assert_true(WIFEXITED(status));
	assert_int_equal(WEXITSTATUS(status), EXIT_FAILURE);
	assert_true(seconds >= TEST_DEADLINE - 0.1);
	assert_true(seconds < TEST_DEADLINE + 3);
}

// Points stderr at a full pipe that nobody reads, so writing to it blocks
static void block_stderr(void)
{
	int fds[2];
	if (pipe(fds) != 0 ||
	    fcntl(fds[1], F_SETFL, fcntl(fds[1], F_GETFL) | O_NONBLOCK) != 0) {
		_exit(2);
	}
	char fill = 0;
	while (write(fds[1], &fill, 1) == 1) {
	}
	if (errno != EAGAIN ||
	    fcntl(fds[1], F_SETFL, fcntl(fds[1], F_GETFL) & ~O_NONBLOCK) != 0 ||
	    dup2(fds[1], STDERR_FILENO) < 0) {
		_exit(2);
	}
}

static void stop_with_stderr_blocked(void)
{
	sentrypeer_config *config = sentrypeer_config_new();
	config->sip_mode = false;
	// So shutdown writes to stderr
	config->debug_mode = true;
	block_stderr();
	child_shutdown(&config, TEST_DEADLINE);
}

void test_shutdown_deadline_stderr(void **state)
{
	(void)state; /* unused */
	assert_ended_by_deadline(stop_with_stderr_blocked);
}

static void stop_with_http_blocked(void)
{
	sentrypeer_config *config = sentrypeer_config_new();
	config->sip_mode = false;
	config->api_mode = true;
	if (http_daemon_init(config) != EXIT_SUCCESS) {
		_exit(2);
	}
	block_stderr();

	// Every request is logged to stderr, so its handler blocks, and
	// stopping the HTTP daemon waits for that
	int sock = socket(AF_INET, SOCK_STREAM, 0);
	struct sockaddr_in addr = { 0 };
	addr.sin_family = AF_INET;
	addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
	addr.sin_port = htons(HTTP_DAEMON_PORT);
	char const request[] = "GET /health-check HTTP/1.1\r\nHost: x\r\n\r\n";
	if (sock < 0 ||
	    connect(sock, (struct sockaddr *)&addr, sizeof(addr)) != 0 ||
	    send(sock, request, sizeof(request) - 1, 0) !=
		    (ssize_t)(sizeof(request) - 1)) {
		_exit(2);
	}
	// Nothing tells when the handler is blocked, so give it time to start
	struct timespec delay = { .tv_nsec = 300000000 };
	nanosleep(&delay, NULL);
	child_shutdown(&config, TEST_DEADLINE);
}

void test_shutdown_deadline_http(void **state)
{
	(void)state; /* unused */
	assert_ended_by_deadline(stop_with_http_blocked);
}

#if HAVE_RUST != 0
// A Rust server with an event being saved, which waits on the reply to its
// WebHook POST
struct held_save {
	sentrypeer_config *config;
	int webhook;
	int client;
	int sip;
};

// Connects to the Rust TCP listener once it is up
static int connect_when_listening(void)
{
	struct sockaddr_in addr = { 0 };
	addr.sin_family = AF_INET;
	addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
	addr.sin_port = htons(atoi(SIP_DAEMON_PORT));
	for (int i = 0; i < 100; i++) {
		int sock = socket(AF_INET, SOCK_STREAM, 0);
		if (sock < 0) {
			return -1;
		}
		if (connect(sock, (struct sockaddr *)&addr, sizeof(addr)) ==
		    0) {
			return sock;
		}
		close(sock);
		struct timespec delay = { .tv_nsec = 50000000 };
		nanosleep(&delay, NULL);
	}
	return -1;
}

static bool hold_save(struct held_save *held)
{
	held->webhook = socket(AF_INET, SOCK_STREAM, 0);
	struct sockaddr_in webhook_addr = { 0 };
	webhook_addr.sin_family = AF_INET;
	webhook_addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
	socklen_t addr_len = sizeof(webhook_addr);
	if (held->webhook < 0 ||
	    bind(held->webhook, (struct sockaddr *)&webhook_addr, addr_len) !=
		    0 ||
	    listen(held->webhook, 1) != 0 ||
	    getsockname(held->webhook, (struct sockaddr *)&webhook_addr,
			&addr_len) != 0) {
		return false;
	}

	held->config = sentrypeer_config_new();
	held->config->new_mode = true;
	// The Rust daemon only POSTs with OAuth2. A token means none is fetched.
	held->config->webhook_mode = true;
	held->config->oauth2_mode = true;
	held->config->oauth2_access_token = util_duplicate_string("test-token");
	snprintf(held->config->webhook_url, DNS_MAX_LENGTH + 1,
		 "http://127.0.0.1:%u/", ntohs(webhook_addr.sin_port));
	util_copy_string(held->config->db_file, "test_shutdown.db",
			 SENTRYPEER_PATH_MAX);
	remove("test_shutdown.db");
	if (run_sip_server(held->config) != EXIT_SUCCESS) {
		return false;
	}

	held->sip = connect_when_listening();
	if (held->sip < 0 || send(held->sip, SIP_PROBE, sizeof(SIP_PROBE) - 1,
				  0) != (ssize_t)(sizeof(SIP_PROBE) - 1)) {
		return false;
	}
	struct pollfd posted = { .fd = held->webhook, .events = POLLIN };
	if (poll(&posted, 1, 10000) != 1) {
		return false;
	}
	held->client = accept(held->webhook, NULL, NULL);
	return held->client >= 0;
}

static atomic_bool webhook_answered;

static void *answer_webhook_later(void *client)
{
	sleep(1);
	atomic_store(&webhook_answered, true);
	char const ok[] = "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";
	send(*(int *)client, ok, sizeof(ok) - 1, 0);
	return NULL;
}

static void stop_after_save_finishes(void)
{
	struct held_save held;
	if (!hold_save(&held)) {
		_exit(2);
	}
	held.config->api_mode = true;
	if (http_daemon_init(held.config) != EXIT_SUCCESS) {
		_exit(2);
	}
	pthread_t answerer;
	if (pthread_create(&answerer, NULL, answer_webhook_later,
			   &held.client) != 0) {
		_exit(2);
	}
	child_shutdown(&held.config, SHUTDOWN_DEADLINE);
	// So the save had finished before the config was freed
	if (!atomic_load(&webhook_answered)) {
		_exit(3);
	}
}

static void stop_with_save_held(void)
{
	struct held_save held;
	if (!hold_save(&held)) {
		_exit(2);
	}
	// The WebHook never answers
	child_shutdown(&held.config, TEST_DEADLINE);
}
#endif // HAVE_RUST

void test_sip_daemon_stop_twice(void **state)
{
	(void)state; /* unused */

#if HAVE_RUST != 0
	sentrypeer_config *config = sentrypeer_config_new();
	assert_non_null(config);
	config->new_mode = true;
	assert_int_equal(run_sip_server(config), EXIT_SUCCESS);
	assert_int_equal(sip_daemon_stop(config), EXIT_SUCCESS);
	// Fails instead of freeing the server twice
	assert_int_equal(sip_daemon_stop(config), EXIT_FAILURE);
	sentrypeer_config_destroy(&config);
#endif
}

#if HAVE_RUST != 0
static void stop_with_sip_stop_failing(void)
{
	sentrypeer_config *config = sentrypeer_config_new();
	// No server was started, so stopping it fails
	config->new_mode = true;
	child_shutdown(&config, SHUTDOWN_DEADLINE);
}
#endif // HAVE_RUST

void test_shutdown_exits_when_a_stop_fails(void **state)
{
	(void)state; /* unused */

#if HAVE_RUST != 0
	// Exits at once, not at the deadline nor after freeing the config
	double seconds = 0;
	int status = run_in_child(stop_with_sip_stop_failing, &seconds);
	assert_true(WIFEXITED(status));
	assert_int_equal(WEXITSTATUS(status), EXIT_FAILURE);
	assert_true(seconds < SHUTDOWN_DEADLINE - 5);
#endif
}

void test_shutdown_completes(void **state)
{
	(void)state; /* unused */

#if HAVE_RUST != 0
	double seconds = 0;
	int status = run_in_child(stop_after_save_finishes, &seconds);
	assert_true(WIFEXITED(status));
	assert_int_equal(WEXITSTATUS(status), EXIT_SUCCESS);
	assert_true(seconds < SHUTDOWN_DEADLINE);
	remove("test_shutdown.db");
#endif
}

void test_shutdown_deadline_sip(void **state)
{
	(void)state; /* unused */

#if HAVE_RUST != 0
	assert_ended_by_deadline(stop_with_save_held);
	remove("test_shutdown.db");
#endif
}

#if HAVE_OPENDHT_C != 0
static void start_dht(sentrypeer_config *config)
{
	config->sip_mode = false;
	config->p2p_dht_mode = true;
	// Bootstrap from ourselves, not a public node
	util_copy_string(config->p2p_bootstrap_node, "127.0.0.1",
			 DNS_MAX_LENGTH);
	if (peer_to_peer_dht_run(config) != EXIT_SUCCESS) {
		_exit(2);
	}
}

static void stop_dht_with_put_pending(void)
{
	sentrypeer_config *config = sentrypeer_config_new();
	start_dht(config);
	bad_actor *event = bad_actor_new(
		util_duplicate_string(SIP_PROBE),
		util_duplicate_string("127.0.0.1"),
		util_duplicate_string("127.0.0.1"), util_duplicate_string("b"),
		util_duplicate_string("OPTIONS"), util_duplicate_string("TCP"),
		util_duplicate_string("test"),
		util_duplicate_string("responsive"),
		util_duplicate_string(config->node_id));
	// Its done callback uses `config`
	if (peer_to_peer_dht_save(config, event) != EXIT_SUCCESS) {
		_exit(2);
	}
	bad_actor_destroy(&event);
	child_shutdown(&config, SHUTDOWN_DEADLINE);
}

static int dht_blocked[2];

// Run by OpenDHT on its thread, which this holds
static void block_dht_thread(void *unused)
{
	(void)unused;
	char c = 1;
	if (write(dht_blocked[1], &c, 1) == 1) {
		pause();
	}
}

static void stop_with_dht_blocked(void)
{
	sentrypeer_config *config = sentrypeer_config_new();
	start_dht(config);
	if (pipe(dht_blocked) != 0) {
		_exit(2);
	}
	// Its callback runs on the DHT thread, which dht_runner_delete() joins
	dht_runner_shutdown(config->dht_node, block_dht_thread, NULL);
	struct pollfd blocked = { .fd = dht_blocked[0], .events = POLLIN };
	if (poll(&blocked, 1, 10000) != 1) {
		_exit(2);
	}
	child_shutdown(&config, TEST_DEADLINE);
}
#endif // HAVE_OPENDHT_C

void test_shutdown_dht_completes(void **state)
{
	(void)state; /* unused */

#if HAVE_OPENDHT_C != 0
	double seconds = 0;
	int status = run_in_child(stop_dht_with_put_pending, &seconds);
	assert_true(WIFEXITED(status));
	assert_int_equal(WEXITSTATUS(status), EXIT_SUCCESS);
#endif
}

void test_shutdown_deadline_dht(void **state)
{
	(void)state; /* unused */

#if HAVE_OPENDHT_C != 0
	assert_ended_by_deadline(stop_with_dht_blocked);
#endif
}
