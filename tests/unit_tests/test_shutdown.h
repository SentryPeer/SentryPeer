/* SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only  */
/* Copyright (c) 2021 - 2026 Gavin Henry <ghenry@sentrypeer.org> */

#ifndef SENTRYPEER_TEST_SHUTDOWN_H
#define SENTRYPEER_TEST_SHUTDOWN_H 1

void test_sip_daemon_stop_twice(void **state);
void test_shutdown_exits_when_a_stop_fails(void **state);
void test_shutdown_completes(void **state);
void test_shutdown_deadline_stderr(void **state);
void test_shutdown_deadline_http(void **state);
void test_shutdown_deadline_sip(void **state);
void test_shutdown_dht_completes(void **state);
void test_shutdown_deadline_dht(void **state);

#endif //SENTRYPEER_TEST_SHUTDOWN_H
