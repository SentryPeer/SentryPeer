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

char *bad_actor_to_json(const sentrypeer_config *config,
			const bad_actor *bad_actor_to_convert);
bad_actor *json_to_bad_actor(const sentrypeer_config *config,
			     const char *json_to_convert);
int json_log_bad_actor(const sentrypeer_config *config,
		       const bad_actor *bad_actor);
int json_http_post_bad_actor(sentrypeer_config *config,
			     const bad_actor *bad_actor);
void free_oauth2_access_token(sentrypeer_config *config);
// The cached OAuth2 token is shared by every thread that POSTs, so it is
// only read or changed through these.
char *oauth2_access_token_copy(sentrypeer_config *config); // Caller must free
void oauth2_access_token_store(sentrypeer_config *config, const char *token);
void oauth2_access_token_invalidate(sentrypeer_config *config,
				    const char *rejected);

#endif //SENTRYPEER_JSON_LOGGER_H
