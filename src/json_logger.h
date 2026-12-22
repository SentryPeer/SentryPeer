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

#ifndef SENTRYPEER_JSON_LOGGER_H
#define SENTRYPEER_JSON_LOGGER_H 1

#define DEFAULT_JSON_LOG_FILE_NAME "sentrypeer_json.log"

#include "conf.h"
#include "bad_actor.h"
#include <stddef.h>

char *bad_actor_to_json(const sentrypeer_config *config,
			const bad_actor *bad_actor_to_convert);
bad_actor *json_to_bad_actor(const sentrypeer_config *config,
			     const char *json_to_convert);
int json_log_bad_actor(const sentrypeer_config *config,
		       const bad_actor *bad_actor);
int json_http_post_bad_actor(sentrypeer_config *config,
			     const bad_actor *bad_actor);
void free_oauth2_access_token(sentrypeer_config *config);
// Longest OAuth2 access token accepted, from the token server or the cache.
// It is sent in an Authorization header, so it is bounded like other input.
#define OAUTH2_ACCESS_TOKEN_MAX_LEN 4096

// The cached OAuth2 token is shared by every thread that POSTs, so it is
// only read or changed through these.
char *oauth2_access_token_copy(const sentrypeer_config *config); // Caller must free
void oauth2_access_token_store(sentrypeer_config *config, const char *token);
void oauth2_access_token_invalidate(sentrypeer_config *config,
				    const char *rejected);

// Returns the access_token from a token response, or NULL. Caller must free.
char *oauth2_token_from_response(long http_response_code, const char *body,
				 size_t body_len);

// How json_http_post_bad_actor() fetches a token and makes one POST, so
// tests can replace them
typedef struct webhook_transport webhook_transport;
struct webhook_transport {
	// Returns a new token that the caller must free, or NULL
	char *(*fetch_token)(const sentrypeer_config *config, void *ctx);
	// EXIT_SUCCESS if the server answered, with its status code
	int (*post)(const sentrypeer_config *config, const char *json_string,
		    const char *token, long *http_response_code, void *ctx);
	void *ctx;
};
// Call the transport's functions with its ctx
static inline char *webhook_transport_fetch_token(const webhook_transport *t,
						 const sentrypeer_config *config)
{
	return t->fetch_token(config, t->ctx);
}
static inline int webhook_transport_post(const webhook_transport *t,
					 const sentrypeer_config *config,
					 const char *json_string,
					 const char *token,
					 long *http_response_code)
{
	return t->post(config, json_string, token, http_response_code, t->ctx);
}
int json_http_post_with_transport(sentrypeer_config *config,
				  const char *json_string,
				  const webhook_transport *transport);

#endif //SENTRYPEER_JSON_LOGGER_H
