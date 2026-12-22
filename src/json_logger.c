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
#include <stdint.h>
#include <stdio.h>
#include <jansson.h>
#include <string.h>
#include <pthread.h>

#include "json_logger.h"
#include "config.h"
#include "utils.h"
#include "http_common.h"
#include <assert.h>
#include <curl/curl.h>

#if HAVE_RUST != 0
#include "sentrypeer_rust.h"
#endif

static pthread_mutex_t oauth2_mutex = PTHREAD_MUTEX_INITIALIZER;

#define BAD_ACTOR_JSON_FMT                                                     \
	"{s:s,s:s,s:s,s:s,s:s,s:s,s:s,s:s,s:s,s:s,s:s,s:s,s:s}"
#define AUTH0_CLIENT_CREDS_JSON_FMT "{s:s,s:s,s:s,s:s}"
#define SENTRYPEER_USERAGENT "SentryPeer/1.0"

typedef struct memory_struct memory_struct;
struct memory_struct {
	char *memory;
	size_t size;
};

static size_t ignore_data(const void *buffer, size_t size, size_t nmemb,
			  void *userp)
{
	(void)buffer;
	(void)userp;
	return size * nmemb;
}

static size_t save_json_results(const void *json, size_t size, size_t nmemb,
				void *userp)
{
	size_t realsize = size * nmemb;
	memory_struct *mem = (memory_struct *)userp;

	char *ptr = realloc(mem->memory, mem->size + realsize + 1);
	assert(ptr); /* out of memory */

	mem->memory = ptr;
	memcpy(&(mem->memory[mem->size]), json, realsize);
	mem->size += realsize;
	mem->memory[mem->size] = 0;

	return realsize;
}

static void http_cleanup_curl(CURL *curl, struct curl_slist *headers)
{
	curl_easy_cleanup(curl);
	curl_slist_free_all(headers);
}

static int request_oauth2_bearer_token(const sentrypeer_config *config,
				       CURL *curl, char **token_out)
{
	CURLcode res;
	memory_struct chunk;

	chunk.memory =
		malloc(1); /* Will be grown as needed by the realloc above */
	assert(chunk.memory);
	chunk.size = 0; /* no data at this point */

	/* Send all data to this function  */
	res = curl_easy_setopt(curl, CURLOPT_WRITEFUNCTION, save_json_results);
	if (res != CURLE_OK) {
		fprintf(stderr, "curl_easy_setopt() failed: %s\n",
			curl_easy_strerror(res));
		free(chunk.memory);
		return EXIT_FAILURE;
	}

	/* We pass our 'chunk' struct to the callback function */
	res = curl_easy_setopt(curl, CURLOPT_WRITEDATA, (void *)&chunk);
	if (res != CURLE_OK) {
		fprintf(stderr, "curl_easy_setopt() failed: %s\n",
			curl_easy_strerror(res));
		free(chunk.memory);
		return EXIT_FAILURE;
	}

	if (config->debug_mode || config->verbose_mode) {
		fprintf(stderr, "Requesting OAuth2 Bearer Token\n");
	}

	res = curl_easy_setopt(curl, CURLOPT_URL, SENTRYPEER_OAUTH2_TOKEN_URL);
	if (res != CURLE_OK) {
		fprintf(stderr, "curl_easy_setopt() failed: %s\n",
			curl_easy_strerror(res));
		free(chunk.memory);
		return EXIT_FAILURE;
	}

	json_error_t error;
	json_t *json_client_creds =
		json_pack(AUTH0_CLIENT_CREDS_JSON_FMT, "client_id",
			  config->oauth2_client_id, "client_secret",
			  config->oauth2_client_secret, "audience",
			  SENTRYPEER_OAUTH2_AUDIENCE, "grant_type",
			  SENTRYPEER_OAUTH2_GRANT_TYPE, &error);
	if (!json_client_creds) {
		fprintf(stderr,
			"Error creating json client credentials object: %s\n",
			error.text);
		free(chunk.memory);

		return EXIT_FAILURE;
	}

	char *json_string = json_dumps(json_client_creds, JSON_COMPACT);
	json_decref(json_client_creds);
	if (json_string == NULL) {
		free(chunk.memory);
		return EXIT_FAILURE;
	}

	if (config->debug_mode || config->verbose_mode) {
		fprintf(stderr, "Client credentials in JSON format: %s\n",
			json_string);
	}

	res = curl_easy_setopt(curl, CURLOPT_POSTFIELDS, json_string);
	if (res != CURLE_OK) {
		fprintf(stderr, "curl_easy_setopt() failed: %s\n",
			curl_easy_strerror(res));
		free(json_string);
		free(chunk.memory);
		return EXIT_FAILURE;
	}

	res = curl_easy_perform(curl);
	if (res != CURLE_OK) {
		fprintf(stderr, "OAuth2 Token Request POSTing failed: %s\n",
			curl_easy_strerror(res));
		free(json_string);
		free(chunk.memory);
		return EXIT_FAILURE;
	}

	long http_response_code = 0;
	curl_easy_getinfo(curl, CURLINFO_RESPONSE_CODE, &http_response_code);
	*token_out = oauth2_token_from_response(http_response_code,
						chunk.memory, chunk.size);
	free(chunk.memory);
	free(json_string);
	if (*token_out == NULL) {
		return EXIT_FAILURE;
	}

	if (config->debug_mode || config->verbose_mode) {
		fprintf(stderr, "Got access_token: %s\n", *token_out);
	}

	return EXIT_SUCCESS;
}

char *oauth2_token_from_response(long http_response_code, const char *body,
				 size_t body_len)
{
	if (http_response_code != 200) {
		fprintf(stderr,
			"OAuth2 Token Request failed: HTTP response code %ld\n",
			http_response_code);
		return NULL;
	}

	json_error_t error;
	json_t *json_obj = json_loadb(body, body_len, 0, &error);
	if (json_obj == NULL) {
		fprintf(stderr, "Failed to parse OAuth2 token response: %s\n",
			error.text);
		return NULL;
	}

	// json_object_get() returns NULL if json_obj is not an object
	const json_t *access_token = json_object_get(json_obj, "access_token");
	const char *value = json_string_value(access_token);
	// json_string_length() is 0 for a NULL access_token
	size_t value_len = json_string_length(access_token);
	// The token goes in an HTTP header
	if (value == NULL || value_len == 0 ||
	    value_len > OAUTH2_ACCESS_TOKEN_MAX_LEN ||
	    memchr(value, '\0', value_len) != NULL ||
	    strpbrk(value, "\r\n") != NULL) {
		fprintf(stderr,
			"OAuth2 token response has no usable access_token\n");
		json_decref(json_obj);
		return NULL;
	}

	char *token = util_duplicate_string(value);
	json_decref(json_obj);
	return token;
}

char *bad_actor_to_json(const sentrypeer_config *config,
			const bad_actor *bad_actor_to_convert)
{
	// These come from the packet, which JSON can only hold as valid UTF-8.
	// A copy that could not be allocated is NULL, which json_pack() rejects.
	char *called_number =
		util_utf8_lossy(bad_actor_to_convert->called_number);
	char *method = util_utf8_lossy(bad_actor_to_convert->method);
	char *user_agent = util_utf8_lossy(bad_actor_to_convert->user_agent);
	char *sip_message = util_utf8_lossy(bad_actor_to_convert->sip_message);

	json_error_t error;
	json_t *json_bad_actor =
		json_pack(BAD_ACTOR_JSON_FMT, "app_name", PACKAGE_NAME,
			  "app_version", PACKAGE_VERSION, "event_timestamp",
			  bad_actor_to_convert->event_timestamp ?
				  bad_actor_to_convert->event_timestamp :
				  "",
			  "event_uuid",
			  bad_actor_to_convert->event_uuid ?
				  bad_actor_to_convert->event_uuid :
				  "",
			  "created_by_node_id",
			  bad_actor_to_convert->created_by_node_id ?
				  bad_actor_to_convert->created_by_node_id :
				  "",
			  "collected_method",
			  bad_actor_to_convert->collected_method ?
				  bad_actor_to_convert->collected_method :
				  "",
			  "transport_type",
			  bad_actor_to_convert->transport_type ?
				  bad_actor_to_convert->transport_type :
				  "",
			  "source_ip",
			  bad_actor_to_convert->source_ip ?
				  bad_actor_to_convert->source_ip :
				  "",
			  "destination_ip",
			  bad_actor_to_convert->destination_ip ?
				  bad_actor_to_convert->destination_ip :
				  "",
			  "called_number", called_number, "sip_method", method,
			  "sip_user_agent", user_agent, "sip_message",
			  sip_message, &error);
	free(called_number);
	free(method);
	free(user_agent);
	free(sip_message);
	if (!json_bad_actor) {
		fprintf(stderr, "Error creating json log object: %s\n",
			error.text);
		return NULL;
	}

	char *json_string = json_dumps(json_bad_actor, JSON_COMPACT);
	json_decref(json_bad_actor);

	if (config->debug_mode || config->verbose_mode) {
		fprintf(stderr, "Bad actor in JSON format: %s\n", json_string);
	}

	return json_string; // Caller must free
}

bad_actor *json_to_bad_actor(const sentrypeer_config *config,
			     const char *json_to_convert)
{
	if (config->debug_mode || config->verbose_mode) {
		fprintf(stderr, "JSON to convert to a bad_actor: %s\n",
			json_to_convert);
	}
	assert(json_to_convert);

	json_error_t error;
	// Try to load the JSON string into a JSON object
	json_t *json_bad_actor =
		json_loadb(json_to_convert, strlen(json_to_convert), 0, &error);
	if (!json_bad_actor) {
		fprintf(stderr, "Error converting string to JSON: %s\n",
			error.text);
		json_decref(json_bad_actor);
		return NULL;
	}

	// Check bad_actor keys are all present
	const char *bad_actor_keys[] = {
		"app_name",	  "app_version",	"event_timestamp",
		"event_uuid",	  "created_by_node_id", "collected_method",
		"transport_type", "source_ip",		"destination_ip",
		"called_number",  "sip_method",		"sip_user_agent",
		"sip_message"
	};
	if (json_unpack_ex(
		    json_bad_actor, &error, JSON_VALIDATE_ONLY,
		    BAD_ACTOR_JSON_FMT, bad_actor_keys[0], bad_actor_keys[1],
		    bad_actor_keys[2], bad_actor_keys[3], bad_actor_keys[4],
		    bad_actor_keys[5], bad_actor_keys[6], bad_actor_keys[7],
		    bad_actor_keys[8], bad_actor_keys[9], bad_actor_keys[10],
		    bad_actor_keys[11], bad_actor_keys[12]) != EXIT_SUCCESS) {
		fprintf(stderr, "Error validating JSON. %s\n", error.text);
		json_decref(json_bad_actor);
		return NULL;
	}

	bad_actor *bad_actor_event =
		bad_actor_new(0, 0, 0, 0, 0, 0, 0, 0, config->node_id);
	assert(bad_actor_event);

	// Let's free up event_timestamp and event_uuid as we don't need them as we're taking them
	// from the JSON off the DHT
	free(bad_actor_event->event_timestamp);
	bad_actor_event->event_timestamp = 0;

	free(bad_actor_event->event_uuid);
	bad_actor_event->event_uuid = 0;

	free(bad_actor_event->created_by_node_id);
	bad_actor_event->created_by_node_id = 0;

	bad_actor_event->event_timestamp =
		util_duplicate_string(json_string_value(
			json_object_get(json_bad_actor, bad_actor_keys[2])));
	bad_actor_event->event_uuid = util_duplicate_string(json_string_value(
		json_object_get(json_bad_actor, bad_actor_keys[3])));
	bad_actor_event->created_by_node_id =
		util_duplicate_string(json_string_value(
			json_object_get(json_bad_actor, bad_actor_keys[4])));
	bad_actor_event->collected_method =
		util_duplicate_string(json_string_value(
			json_object_get(json_bad_actor, bad_actor_keys[5])));
	bad_actor_event->transport_type =
		util_duplicate_string(json_string_value(
			json_object_get(json_bad_actor, bad_actor_keys[6])));
	bad_actor_event->source_ip = util_duplicate_string(json_string_value(
		json_object_get(json_bad_actor, bad_actor_keys[7])));
	bad_actor_event->destination_ip =
		util_duplicate_string(json_string_value(
			json_object_get(json_bad_actor, bad_actor_keys[8])));
	bad_actor_event->called_number =
		util_duplicate_string(json_string_value(
			json_object_get(json_bad_actor, bad_actor_keys[9])));
	bad_actor_event->method = util_duplicate_string(json_string_value(
		json_object_get(json_bad_actor, bad_actor_keys[10])));
	bad_actor_event->user_agent = util_duplicate_string(json_string_value(
		json_object_get(json_bad_actor, bad_actor_keys[11])));
	bad_actor_event->sip_message = util_duplicate_string(json_string_value(
		json_object_get(json_bad_actor, bad_actor_keys[12])));

	if (config->debug_mode || config->verbose_mode) {
		fprintf(stderr,
			"bad_actor from JSON on DHT is:\n"
			"event_timestamp: %s\n"
			"event_uuid: %s\n"
			"created_by_node_id: %s\n"
			"collected_method: %s\n"
			"transport_type: %s\n"
			"source_ip: %s\n"
			"destination_ip: %s\n"
			"called_number: %s\n"
			"sip_method: %s\n"
			"sip_user_agent: %s\n"
			"sip_message: %s\n",
			bad_actor_event->event_timestamp,
			bad_actor_event->event_uuid,
			bad_actor_event->created_by_node_id,
			bad_actor_event->collected_method,
			bad_actor_event->transport_type,
			bad_actor_event->source_ip,
			bad_actor_event->destination_ip,
			bad_actor_event->called_number, bad_actor_event->method,
			bad_actor_event->user_agent,
			bad_actor_event->sip_message);
	}
	json_decref(json_bad_actor);

	return bad_actor_event; // Caller must free
}

int json_log_bad_actor(const sentrypeer_config *config,
		       const bad_actor *bad_actor_to_log)
{
	FILE *logfile = fopen(config->json_log_file, "a");
	if (logfile == NULL) {
		fprintf(stderr, "Could not open JSON log file: %s\n",
			config->json_log_file);
		return EXIT_FAILURE;
	}

	// Caller must free
	char *json_string =

#if HAVE_RUST != 0
		bad_actor_to_json_rs(config,
				     bad_actor_to_log);
#else
		bad_actor_to_json(config,
				  bad_actor_to_log);
#endif

	// We don't assert here, because we want to continue even if it fails
	if (json_string == NULL) {
		fprintf(stderr, "Failed to convert bad actor to json.\n");
		free(json_string);
		fclose(logfile);
		return EXIT_FAILURE;
	}
	fprintf(logfile, "%s\n", json_string);
	free(json_string);

	if (fclose(logfile) != EXIT_SUCCESS) {
		fprintf(stderr, "Could not close JSON log file: %s\n",
			config->json_log_file);
		return EXIT_FAILURE;
	}
	return EXIT_SUCCESS;
}

// Sets what every request to the WebHook and token URLs shares
static CURLcode set_common_curl_options(CURL *curl)
{
	CURLcode res = curl_easy_setopt(curl, CURLOPT_USERAGENT,
					SENTRYPEER_USERAGENT);
	if (res != CURLE_OK) {
		return res;
	}

	// Enables TLSv1.2 / TLSv1.3 version only
	res = curl_easy_setopt(curl, CURLOPT_SSLVERSION,
			       CURL_SSLVERSION_TLSv1_2);
	if (res != CURLE_OK) {
		return res;
	}

	// Complete within 2 seconds
	return curl_easy_setopt(curl, CURLOPT_TIMEOUT, 2L);
}

// Returns a new token that the caller must free, or NULL
static char *fetch_oauth2_access_token(const sentrypeer_config *config,
				       void *ctx)
{
	(void)ctx;
	CURL *curl = curl_easy_init();
	if (!curl) {
		fprintf(stderr, "curl_easy_init() failed\n");
		return NULL;
	}

	struct curl_slist *headers =
		curl_slist_append(NULL, "Content-Type: application/json");
	char *token = NULL;

	CURLcode res = set_common_curl_options(curl);
	if (res == CURLE_OK) {
		res = curl_easy_setopt(curl, CURLOPT_HTTPHEADER, headers);
	}
	if (res != CURLE_OK) {
		fprintf(stderr, "curl_easy_setopt() failed: %s\n",
			curl_easy_strerror(res));
	} else if (request_oauth2_bearer_token(config, curl, &token) !=
		   EXIT_SUCCESS) {
		free(token);
		token = NULL;
	}

	http_cleanup_curl(curl, headers);
	return token;
}

// Makes one POST. Returns EXIT_SUCCESS if the server answered, and its
// status in http_response_code.
static int post_bad_actor_json(const sentrypeer_config *config,
			       const char *json_string, const char *token,
			       long *http_response_code, void *ctx)
{
	(void)ctx;
	CURL *curl = curl_easy_init();
	if (!curl) {
		fprintf(stderr, "curl_easy_init() failed\n");
		return EXIT_FAILURE;
	}

	struct curl_slist *headers = 0;
	CURLcode res = set_common_curl_options(curl);

	if (res == CURLE_OK && config->oauth2_mode) {
		headers = curl_slist_append(headers,
					    "Content-Type: application/json");

		const char prefix[] = "Authorization: Bearer ";
		// The cache only holds checked tokens, but don't trust the length
		size_t token_len =
			strnlen(token, OAUTH2_ACCESS_TOKEN_MAX_LEN + 1);
		if (token_len > OAUTH2_ACCESS_TOKEN_MAX_LEN ||
		    token_len > SIZE_MAX - sizeof(prefix)) {
			fprintf(stderr, "OAuth2 access token is too long\n");
			http_cleanup_curl(curl, headers);
			return EXIT_FAILURE;
		}
		size_t header_len = sizeof(prefix) + token_len;
		char *bearer_header = malloc(header_len);
		if (!bearer_header) {
			http_cleanup_curl(curl, headers);
			return EXIT_FAILURE;
		}
		snprintf(bearer_header, header_len, "%s%s", prefix, token);
		// curl_slist_append() keeps its own copy
		struct curl_slist *with_bearer =
			curl_slist_append(headers, bearer_header);
		free(bearer_header);
		if (!with_bearer) {
			http_cleanup_curl(curl, headers);
			return EXIT_FAILURE;
		}
		headers = with_bearer;

		res = curl_easy_setopt(curl, CURLOPT_HTTPHEADER, headers);
	}
	if (res == CURLE_OK) {
		res = curl_easy_setopt(curl, CURLOPT_POSTFIELDS, json_string);
	}
	if (res == CURLE_OK) {
		res = curl_easy_setopt(curl, CURLOPT_URL, config->webhook_url);
	}
	if (res == CURLE_OK) {
		res = curl_easy_setopt(curl, CURLOPT_WRITEFUNCTION,
				       ignore_data);
	}
	if (res != CURLE_OK) {
		fprintf(stderr, "curl_easy_setopt() failed: %s\n",
			curl_easy_strerror(res));
		http_cleanup_curl(curl, headers);
		return EXIT_FAILURE;
	}

	res = curl_easy_perform(curl);
	if (res != CURLE_OK) {
		fprintf(stderr, "WebHook POSTing failed: %d, %s\n", res,
			curl_easy_strerror(res));
		http_cleanup_curl(curl, headers);
		return EXIT_FAILURE;
	}

	curl_easy_getinfo(curl, CURLINFO_RESPONSE_CODE, http_response_code);
	http_cleanup_curl(curl, headers);
	return EXIT_SUCCESS;
}

int json_http_post_with_transport(sentrypeer_config *config,
				  const char *json_string,
				  const webhook_transport *transport)
{
	int result = EXIT_FAILURE;
	// A rejected token has probably expired (they last a day), so
	// fetch a new one and try once more.
	for (int attempt = 0; attempt < 2; attempt++) {
		char *token = NULL;
		if (config->oauth2_mode) {
			token = oauth2_access_token_copy(config);
			if (token == NULL) {
				token = webhook_transport_fetch_token(transport,
								      config);
				if (token == NULL) {
					fprintf(stderr,
						"Failed to get OAuth2 Bearer token.\n");
					break;
				}
				oauth2_access_token_store(config, token);
			}
			// Clear a cached token too long to send, so the next
			// event fetches a new one instead of failing too
			if (strnlen(token, OAUTH2_ACCESS_TOKEN_MAX_LEN + 1) >
			    OAUTH2_ACCESS_TOKEN_MAX_LEN) {
				fprintf(stderr,
					"OAuth2 access token is too long\n");
				oauth2_access_token_invalidate(config, token);
				free(token);
				break;
			}
		}

		long http_response_code = 0;
		if (webhook_transport_post(transport, config, json_string,
					   token, &http_response_code) !=
		    EXIT_SUCCESS) {
			free(token);
			break;
		}

		if (http_response_code == 200 || http_response_code == 201) {
			if (config->debug_mode || config->verbose_mode) {
				fprintf(stderr,
					"WebHook POSTing succeeded: HTTP response code %ld\n",
					http_response_code);
			}
			free(token);
			result = EXIT_SUCCESS;
			break;
		}

		int rejected = config->oauth2_mode &&
			       (http_response_code == 401 ||
				http_response_code == 403);
		// Don't send the next event with a token that was refused
		if (rejected) {
			oauth2_access_token_invalidate(config, token);
		}
		free(token);
		if (!rejected || attempt > 0) {
			fprintf(stderr,
				"WebHook POSTing failed: HTTP response code %ld\n",
				http_response_code);
			break;
		}
	}

	return result;
}

int json_http_post_bad_actor(sentrypeer_config *config,
			     const bad_actor *bad_actor_to_log)
{
	char *json_string =
		bad_actor_to_json(config,
				  bad_actor_to_log); // Caller must free
	if (json_string == NULL) {
		fprintf(stderr, "Failed to convert bad actor to json.\n");
		return EXIT_FAILURE;
	}

	const webhook_transport transport = {
		.fetch_token = fetch_oauth2_access_token,
		.post = post_bad_actor_json,
		.ctx = NULL,
	};

	curl_global_init(CURL_GLOBAL_ALL);
	int result = json_http_post_with_transport(config, json_string,
						   &transport);
	curl_global_cleanup();

	free(json_string);
	return result;
}

char *oauth2_access_token_copy(const sentrypeer_config *config)
{
	char *token = NULL;

	pthread_mutex_lock(&oauth2_mutex);
	if (config->oauth2_access_token != 0) {
		token = util_duplicate_string(config->oauth2_access_token);
	}
	pthread_mutex_unlock(&oauth2_mutex);

	return token;
}

void oauth2_access_token_store(sentrypeer_config *config, const char *token)
{
	pthread_mutex_lock(&oauth2_mutex);
	// Keep a token another thread fetched first; both are valid
	if (config->oauth2_access_token == 0) {
		config->oauth2_access_token = util_duplicate_string(token);
	}
	pthread_mutex_unlock(&oauth2_mutex);
}

void oauth2_access_token_invalidate(sentrypeer_config *config,
				    const char *rejected)
{
	pthread_mutex_lock(&oauth2_mutex);
	// Another thread may already have replaced it with a new token
	if (config->oauth2_access_token != 0 && rejected != NULL &&
	    strcmp(config->oauth2_access_token, rejected) == 0) {
		free(config->oauth2_access_token);
		config->oauth2_access_token = 0;
	}
	pthread_mutex_unlock(&oauth2_mutex);
}

void free_oauth2_access_token(sentrypeer_config *config)
{
	pthread_mutex_lock(&oauth2_mutex);
	if (config->oauth2_access_token != 0) {
		free(config->oauth2_access_token);
		config->oauth2_access_token = 0;
	}
	pthread_mutex_unlock(&oauth2_mutex);
}
