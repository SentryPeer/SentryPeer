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

// https://git.cryptomilk.org/projects/cmocka.git/tree/example/simple_test.c

#include <stdarg.h>
#include <stddef.h>
#include <setjmp.h>
#include <stdint.h>
#include <cmocka.h>

#include <config.h>

#include "test_conf.h"
#include "test_json_logger.h"
#include "test_utils.h"
#include "test_bad_actor.h"
#include "test_database.h"
#include "test_http_api.h"
#include "test_http_route_check.h"
#include "test_ip_address_regex.h"
#include "test_sip_message_event.h"
#include "test_shutdown.h"
#include "test_sip_daemon.h"

#if HAVE_RUST != 0
#include "test_sentrypeer_rust.h"
#endif

#if HAVE_OPENDHT_C != 0
#include "test_peer_to_peer_dht.h"
#endif

/* A test case that does nothing and succeeds. */
static void null_test_success(void **state)
{
	(void)state; /* unused */
}

int main(void)
{
	// Use XML output here as it shows the time taken for each test. No
	// other output types show this information.
	cmocka_set_message_output(CM_OUTPUT_XML);

	const struct CMUnitTest tests[] = {
		cmocka_unit_test(null_test_success),
		cmocka_unit_test(test_conf),
		cmocka_unit_test(test_utils),
		cmocka_unit_test(test_bad_actor),
		cmocka_unit_test(test_bad_actors),
		cmocka_unit_test(test_sip_message_parser_concurrently),
		cmocka_unit_test_setup_teardown(
			test_open_select_close_sqlite_db, test_setup_sqlite_db,
			test_teardown_sqlite_db),
		cmocka_unit_test_setup_teardown(test_db_insert_bad_actor,
						test_setup_sqlite_db,
						test_teardown_sqlite_db),
		cmocka_unit_test_setup_teardown(
			test_db_insert_bad_actor_concurrently,
			test_setup_sqlite_db, test_teardown_sqlite_db),
		cmocka_unit_test_setup_teardown(test_db_select_bad_actor,
						test_setup_sqlite_db,
						test_teardown_sqlite_db),
		cmocka_unit_test_setup_teardown(test_db_select_bad_actors,
						test_setup_sqlite_db,
						test_teardown_sqlite_db),
		cmocka_unit_test_setup_teardown(test_http_api_get,
						test_setup_sqlite_db,
						test_teardown_sqlite_db),
		cmocka_unit_test_setup_teardown(
			test_http_api_numbers_invalid_utf8,
			test_setup_sqlite_db, test_teardown_sqlite_db),
		cmocka_unit_test(test_http_route_check),
		cmocka_unit_test(test_ip_address_regex),
		cmocka_unit_test(test_route_regex_check),
		cmocka_unit_test(test_sip_message_event),
		cmocka_unit_test(test_sip_daemon_reads_full_buffer),
		cmocka_unit_test(test_sip_daemon_via_source),
		cmocka_unit_test(test_sip_daemon_unanswered_packets),
		cmocka_unit_test(test_sip_daemon_replies_when_saving_fails),
		cmocka_unit_test(test_sip_daemon),
		cmocka_unit_test(test_sip_daemon_stop_twice),
		cmocka_unit_test(test_shutdown_exits_when_a_stop_fails),
		cmocka_unit_test(test_shutdown_completes),
		cmocka_unit_test(test_shutdown_deadline_stderr),
		cmocka_unit_test(test_shutdown_deadline_http),
		cmocka_unit_test(test_shutdown_deadline_sip),
		cmocka_unit_test(test_shutdown_dht_completes),
		cmocka_unit_test(test_shutdown_deadline_dht),
		cmocka_unit_test(
			test_sip_send_reply_correlates_request_headers),
		cmocka_unit_test(test_sip_send_reply_value_limits),
		cmocka_unit_test(test_sip_send_reply_largest_reply_fits),
		cmocka_unit_test(
			test_sip_send_reply_to_tag_is_stable_per_request),
		cmocka_unit_test(test_sip_send_reply_to_tag_detection),
		cmocka_unit_test(test_sip_send_reply_header_edge_cases),
		cmocka_unit_test(test_sip_send_reply_unfolds_headers),
		cmocka_unit_test(test_sip_send_reply_unanswered_packets),
		cmocka_unit_test(test_sip_send_reply_via_source),
		cmocka_unit_test(test_sip_send_reply_ignores_bytes_after_nul),
		cmocka_unit_test_setup_teardown(test_json_logger,
						test_setup_sqlite_db,
						test_teardown_sqlite_db),
		cmocka_unit_test(test_bad_actor_to_json_invalid_utf8),
		cmocka_unit_test(test_oauth2_access_token_helpers),
		cmocka_unit_test(test_oauth2_token_from_response),
		cmocka_unit_test(test_oauth2_token_max_len),
		cmocka_unit_test(test_oauth2_retry_after_rejection),
		cmocka_unit_test(test_oauth2_second_rejection),
		cmocka_unit_test(test_oauth2_rejection_keeps_newer_token),
		cmocka_unit_test(test_oauth2_oversized_cached_token_cleared),
#if HAVE_RUST != 0
		cmocka_unit_test(test_sentrypeer_rust),
#endif

#if HAVE_OPENDHT_C != 0
		cmocka_unit_test(test_peer_to_peer_dht),
#endif
	};

	return cmocka_run_group_tests(tests, NULL, NULL);
}
