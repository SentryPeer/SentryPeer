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

#define _GNU_SOURCE // for strnlen
#include <stdlib.h>
#include <stdio.h>
#include <stdarg.h>
#include <stddef.h>
#include <setjmp.h>
#include <stdint.h>
#include <cmocka.h>

#include <string.h>
#include <jansson.h>

#include "../../src/json_logger.h"
#include "../../src/utils.h"
#include "test_bad_actor.h"

#if HAVE_RUST != 0
#include "../../src/sentrypeer_rust.h"
#endif

// cppcheck-suppress constParameter
void test_json_logger(void **state)
{
	sentrypeer_config *config = *state;
	assert_non_null(config);

	// Set up
	bad_actor *bad_actor_event = test_bad_actor_event_new();
	assert_non_null(bad_actor_event);

	if (config->new_mode == true) {
#if HAVE_RUST != 0

		// Conversion tests
		char *json_string = bad_actor_to_json_rs(config, bad_actor_event);
		assert_non_null(json_string);

		bad_actor *bad_actor_from_json =
			json_to_bad_actor_rs(config, json_string);
		assert_non_null(bad_actor_from_json);

		// Log JSON via Rust
		assert_int_equal(json_log_bad_actor_rs(config, bad_actor_event),
				 EXIT_SUCCESS);

		// Clean up
		bad_actor_destroy(&bad_actor_event);
		assert_null(bad_actor_event);

		bad_actor_destroy(&bad_actor_from_json);
		assert_null(bad_actor_from_json);

		free(json_string);
#endif
	} else {
		// Log JSON to the log file
		assert_int_equal(json_log_bad_actor(config, bad_actor_event),
				 EXIT_SUCCESS);

		// Conversion tests
		char *json_string = bad_actor_to_json(config, bad_actor_event);
		assert_non_null(json_string);

		bad_actor *bad_actor_from_json =
			json_to_bad_actor(config, json_string);
		assert_non_null(bad_actor_from_json);

		// Clean up
		bad_actor_destroy(&bad_actor_event);
		assert_null(bad_actor_event);
		bad_actor_destroy(&bad_actor_from_json);
		assert_null(bad_actor_from_json);
		free(json_string);
	}

	assert_int_equal(remove(config->json_log_file), EXIT_SUCCESS);
}

void test_bad_actor_to_json_invalid_utf8(void **state)
{
	(void)state; /* unused */

	sentrypeer_config *config = sentrypeer_config_new();
	assert_non_null(config);
	bad_actor *bad_actor_event = test_bad_actor_event_new();
	assert_non_null(bad_actor_event);
	free(bad_actor_event->user_agent);
	bad_actor_event->user_agent = util_duplicate_string("agent\xFE");

	// The DHT and the C JSON log both send this
	char *json_string = bad_actor_to_json(config, bad_actor_event);
	assert_non_null(json_string);
	assert_non_null(strstr(json_string,
			       "\"sip_user_agent\":\"agent\xEF\xBF\xBD\""));

	free(json_string);
	bad_actor_destroy(&bad_actor_event);
	sentrypeer_config_destroy(&config);
}

void test_oauth2_access_token_helpers(void **state)
{
	(void)state; /* unused */

	sentrypeer_config *config = sentrypeer_config_new();
	assert_non_null(config);
	assert_null(oauth2_access_token_copy(config));

	oauth2_access_token_store(config, "first");
	// A token another thread stored first is kept
	oauth2_access_token_store(config, "second");
	char *token = oauth2_access_token_copy(config);
	assert_string_equal(token, "first");

	oauth2_access_token_invalidate(config, "second");
	char *kept = oauth2_access_token_copy(config);
	assert_string_equal(kept, "first");
	free(kept);

	// Matched by contents: token is a different copy from the cached one
	oauth2_access_token_invalidate(config, token);
	assert_null(oauth2_access_token_copy(config));

	free(token);
	sentrypeer_config_destroy(&config);
}

void test_oauth2_token_from_response(void **state)
{
	(void)state; /* unused */

	const char good[] = "{\"access_token\":\"abc\"}";
	assert_null(oauth2_token_from_response(500, good, sizeof(good) - 1));

	const char *bad[] = {
		"not json",
		"[]",
		"{}",
		"{\"access_token\":5}",
		"{\"access_token\":\"\"}",
		"{\"access_token\":\"a\\u0000b\"}",
		"{\"access_token\":\"a\\r\\nX-Evil: 1\"}",
	};
	for (size_t i = 0; i < sizeof(bad) / sizeof(bad[0]); i++) {
		// Every bad body is shorter than 64 bytes
		assert_null(oauth2_token_from_response(200, bad[i],
						       strnlen(bad[i], 64)));
	}

	char *token = oauth2_token_from_response(200, good, sizeof(good) - 1);
	assert_string_equal(token, "abc");
	free(token);
}

// A JSON token response whose access_token is token_len 'a's. Sets *body_len.
static char *token_response_of_len(size_t token_len, size_t *body_len)
{
	char *token = malloc(token_len + 1);
	assert_non_null(token);
	memset(token, 'a', token_len);
	token[token_len] = '\0';
	json_t *obj = json_pack("{s:s}", "access_token", token);
	free(token);
	assert_non_null(obj);
	char *body = json_dumps(obj, JSON_COMPACT); // Caller must free
	json_decref(obj);
	assert_non_null(body);
	*body_len = strnlen(body, token_len + 64);
	return body;
}

void test_oauth2_token_max_len(void **state)
{
	(void)state; /* unused */
	size_t body_len = 0;

	char *at_max =
		token_response_of_len(OAUTH2_ACCESS_TOKEN_MAX_LEN, &body_len);
	char *token = oauth2_token_from_response(200, at_max, body_len);
	assert_non_null(token);
	assert_int_equal(strnlen(token, OAUTH2_ACCESS_TOKEN_MAX_LEN + 1),
			 OAUTH2_ACCESS_TOKEN_MAX_LEN);
	free(token);
	free(at_max);

	char *over_max = token_response_of_len(OAUTH2_ACCESS_TOKEN_MAX_LEN + 1,
					       &body_len);
	assert_null(oauth2_token_from_response(200, over_max, body_len));
	free(over_max);
}

// Answers each POST with the next status code, and records the tokens sent
struct fake_webhook {
	long codes[2];
	char *tokens_sent[2];
	int posts;
	int fetches;
	// Cache this token in place of the rejected one, as another thread would
	const char *replace_with;
};

static char *fake_fetch_token(const sentrypeer_config *config, void *ctx)
{
	(void)config;
	struct fake_webhook *fake = ctx;
	fake->fetches++;
	return util_duplicate_string("new");
}

static int fake_post(const sentrypeer_config *config, const char *json_string,
		     const char *token, long *http_response_code, void *ctx)
{
	(void)json_string;
	struct fake_webhook *fake = ctx;
	assert_true(fake->posts < 2);
	if (fake->replace_with != NULL && fake->posts == 0) {
		sentrypeer_config *shared = (sentrypeer_config *)config;
		free_oauth2_access_token(shared);
		oauth2_access_token_store(shared, fake->replace_with);
	}
	fake->tokens_sent[fake->posts] = util_duplicate_string(token);
	*http_response_code = fake->codes[fake->posts];
	fake->posts++;
	return EXIT_SUCCESS;
}

static int post_with_fake(sentrypeer_config *config, struct fake_webhook *fake)
{
	const webhook_transport transport = {
		.fetch_token = fake_fetch_token,
		.post = fake_post,
		.ctx = fake,
	};
	config->oauth2_mode = true;
	oauth2_access_token_store(config, "old");
	return json_http_post_with_transport(config, "{}", &transport);
}

static void fake_webhook_free(struct fake_webhook *fake)
{
	for (int i = 0; i < fake->posts; i++) {
		free(fake->tokens_sent[i]);
	}
}

void test_oauth2_retry_after_rejection(void **state)
{
	(void)state; /* unused */

	sentrypeer_config *config = sentrypeer_config_new();
	assert_non_null(config);
	struct fake_webhook fake = { .codes = { 401, 200 } };

	assert_int_equal(post_with_fake(config, &fake), EXIT_SUCCESS);
	assert_int_equal(fake.posts, 2);
	assert_int_equal(fake.fetches, 1);
	assert_string_equal(fake.tokens_sent[0], "old");
	assert_string_equal(fake.tokens_sent[1], "new");
	char *cached = oauth2_access_token_copy(config);
	assert_string_equal(cached, "new");

	free(cached);
	fake_webhook_free(&fake);
	sentrypeer_config_destroy(&config);
}

void test_oauth2_second_rejection(void **state)
{
	(void)state; /* unused */

	sentrypeer_config *config = sentrypeer_config_new();
	assert_non_null(config);
	struct fake_webhook fake = { .codes = { 403, 401 } };

	assert_int_equal(post_with_fake(config, &fake), EXIT_FAILURE);
	assert_int_equal(fake.posts, 2);
	assert_int_equal(fake.fetches, 1);
	// The second token was refused too, so it is not kept
	assert_null(oauth2_access_token_copy(config));

	fake_webhook_free(&fake);
	sentrypeer_config_destroy(&config);
}

void test_oauth2_oversized_cached_token_cleared(void **state)
{
	(void)state; /* unused */

	sentrypeer_config *config = sentrypeer_config_new();
	assert_non_null(config);
	config->oauth2_mode = true;
	char *oversized = malloc(OAUTH2_ACCESS_TOKEN_MAX_LEN + 2);
	assert_non_null(oversized);
	memset(oversized, 'a', OAUTH2_ACCESS_TOKEN_MAX_LEN + 1);
	oversized[OAUTH2_ACCESS_TOKEN_MAX_LEN + 1] = '\0';
	// Only something writing the cache directly can put one there
	oauth2_access_token_store(config, oversized);
	free(oversized);

	struct fake_webhook fake = { .codes = { 200, 200 } };
	const webhook_transport transport = {
		.fetch_token = fake_fetch_token,
		.post = fake_post,
		.ctx = &fake,
	};
	assert_int_equal(json_http_post_with_transport(config, "{}", &transport),
			 EXIT_FAILURE);
	assert_int_equal(fake.posts, 0);
	assert_int_equal(fake.fetches, 0);
	// Cleared, so the next event fetches a new token
	assert_null(oauth2_access_token_copy(config));

	sentrypeer_config_destroy(&config);
}

void test_oauth2_rejection_keeps_newer_token(void **state)
{
	(void)state; /* unused */

	sentrypeer_config *config = sentrypeer_config_new();
	assert_non_null(config);
	struct fake_webhook fake = { .codes = { 401, 200 },
				     .replace_with = "other" };

	assert_int_equal(post_with_fake(config, &fake), EXIT_SUCCESS);
	// The retry uses the token the other thread cached, without a fetch
	assert_int_equal(fake.fetches, 0);
	assert_string_equal(fake.tokens_sent[0], "old");
	assert_string_equal(fake.tokens_sent[1], "other");
	char *cached = oauth2_access_token_copy(config);
	assert_string_equal(cached, "other");

	free(cached);
	fake_webhook_free(&fake);
	sentrypeer_config_destroy(&config);
}
