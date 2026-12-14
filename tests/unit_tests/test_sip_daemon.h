/* SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only  */
/* Copyright (c) 2021 - 2026 Gavin Henry <ghenry@sentrypeer.org> */
/* 
   _____            _              _____
  / ____|          | |            |  __ \
 | (___   ___ _ __ | |_ _ __ _   _| |__) |__  ___ _ __
  \___ \ / _ \ '_ \| __| '__| | | |  ___/ _ \/ _ \ '__|
  ____) |  __/ | | | |_| |  | |_| | |  |  __/  __/ |
 |_____/ \___|_| |_|\__|_|   \__, |_|   \___|\___|_|
                              __/ |
                             |___/
*/

#ifndef SENTRYPEER_TEST_SIP_DAEMON_H
#define SENTRYPEER_TEST_SIP_DAEMON_H 1

void test_sip_daemon_reads_full_buffer(void **state);
void test_sip_daemon_via_source(void **state);
void test_sip_daemon_unanswered_packets(void **state);
void test_sip_daemon_replies_when_saving_fails(void **state);
void test_sip_daemon(void **state);
void test_sip_daemon_shutdown_waits_for_saving(void **state);
void test_sip_daemon_shutdown_exits_after_grace(void **state);
void test_sip_send_reply_correlates_request_headers(void **state);
void test_sip_send_reply_value_limits(void **state);
void test_sip_send_reply_largest_reply_fits(void **state);
void test_sip_send_reply_to_tag_is_stable_per_request(void **state);
void test_sip_send_reply_to_tag_detection(void **state);
void test_sip_send_reply_header_edge_cases(void **state);
void test_sip_send_reply_unfolds_headers(void **state);
void test_sip_send_reply_unanswered_packets(void **state);
void test_sip_send_reply_via_source(void **state);
void test_sip_send_reply_ignores_bytes_after_nul(void **state);

#endif //SENTRYPEER_TEST_SIP_DAEMON_H
