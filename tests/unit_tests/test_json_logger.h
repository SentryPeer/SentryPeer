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

#ifndef SENTRYPEER_TEST_JSON_LOGGER_H
#define SENTRYPEER_TEST_JSON_LOGGER 1

void test_json_logger(void **state);
void test_bad_actor_to_json_invalid_utf8(void **state);
void test_oauth2_access_token_helpers(void **state);
void test_oauth2_token_from_response(void **state);
void test_oauth2_token_max_len(void **state);
void test_oauth2_retry_after_rejection(void **state);
void test_oauth2_second_rejection(void **state);
void test_oauth2_rejection_keeps_newer_token(void **state);
void test_oauth2_oversized_cached_token_cleared(void **state);

#endif //SENTRYPEER_TEST_JSON_LOGGER_H
