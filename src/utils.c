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

#define _GNU_SOURCE
#include "utils.h"
#include <sys/time.h>
#include <time.h>
#include <stdio.h>
#include <string.h>
#include <assert.h>
#include <uuid/uuid.h>
#include <arpa/inet.h>
#include <stdlib.h>
#include <jansson.h>
#include <stdbool.h>
#include <ctype.h>
#include <stdint.h>

char *event_timestamp(char *timestamp_str)
{
	struct timespec timestamp_ts;
	char timestamp_buf[TIMESTAMP_LEN];
	if (clock_gettime(CLOCK_REALTIME, &timestamp_ts) == -1) {
		perror("clock_gettime() failed.");
	}

	assert(timestamp_ts.tv_nsec < 1000000000);

	struct tm time_info;
	localtime_r(&timestamp_ts.tv_sec, &time_info);
	strftime(timestamp_buf, TIMESTAMP_LEN, "%Y-%m-%d %H:%M:%S", &time_info);

	if (snprintf(timestamp_str, TIMESTAMP_LEN, "%s.%06ld", timestamp_buf,
		     timestamp_ts.tv_nsec) < 0) {
		perror("snprintf() failed.");
	}
	assert(timestamp_str);

	return timestamp_str;
}

char *util_duplicate_string(const char *string)
{
	char *duplicate = NULL;
	assert(string);

	duplicate = strndup(string, strlen(string));

	assert(duplicate);
	// Must be freed by caller.
	return duplicate;
}

char *util_copy_string(char *dest, const char *src, size_t dest_len)
{
	assert(src);
	assert(dest);
	assert(dest_len > 0);

	if (strlen(src) > dest_len) {
		return NULL;
	}

	strncpy(dest, src, dest_len);
	assert(dest);
	assert(dest[strlen(dest)] == 0);

	return dest;
}

char *util_uuid_generate_string(char *uuid_string)
{
	assert(uuid_string);

	uuid_t binary_uuid;
	uuid_generate(binary_uuid);
	assert(binary_uuid != NULL);

	uuid_unparse_lower(binary_uuid, uuid_string);

	assert(uuid_string);
	return uuid_string;
}

int valid_ip_address_format(const char *ip_address_to_check)
{
	assert(ip_address_to_check);
	unsigned char buf_not_used[sizeof(struct in6_addr)];

	if (inet_pton(AF_INET, ip_address_to_check, buf_not_used) == 1) {
		return EXIT_SUCCESS;
	} else if (inet_pton(AF_INET6, ip_address_to_check, buf_not_used) ==
		   1) {
		return EXIT_SUCCESS;
	} else {
		return EXIT_FAILURE;
	}
}

char *util_addr_string(const struct sockaddr *addr)
{
	char *s = NULL;
	switch (addr->sa_family) {
	case AF_INET: {
		const struct sockaddr_in *addr_in =
			(const struct sockaddr_in *)addr;
		s = malloc(INET_ADDRSTRLEN);
		inet_ntop(AF_INET, &(addr_in->sin_addr), s, INET_ADDRSTRLEN);
		break;
	}
	case AF_INET6: {
		const struct sockaddr_in6 *addr_in6 =
			(const struct sockaddr_in6 *)addr;
		s = malloc(INET6_ADDRSTRLEN);
		inet_ntop(AF_INET6, &(addr_in6->sin6_addr), s,
			  INET6_ADDRSTRLEN);
		break;
	}
	default:
		break;
	}
	return s;
}

bool is_valid_json_key(const json_t *json, const char *key)
{
	const json_t *value = json_object_get(json, key);
	if (value == NULL) {
		return false;
	}
	if (!json_is_string(value)) {
		return false;
	}
	return true;
}

bool is_valid_uuid(const char *uuid_to_check)
{
	uuid_t uuid;
	if (uuid_parse(uuid_to_check, uuid) != 0) {
		return false;
	}
	return true;
}

int max_int(const int x, const int y)
{
	if (x > y) {
		return x;
	} else {
		return y;
	}
}

char *util_sanitise_for_log(char *dest, const char *src, size_t dest_len)
{
	assert(src);
	assert(dest);
	assert(dest_len > 0);

	if (src == NULL || dest == NULL || dest_len == 0) {
		return NULL;
	}

	size_t i = 0;
	while (i < dest_len - 1 && src[i] != '\0') {
		unsigned char c = (unsigned char)src[i];
		if (c == '\r' || c == '\n' || iscntrl(c) || !isprint(c)) {
			dest[i] = '_';
		} else {
			dest[i] = (char)c;
		}
		i++;
	}
	dest[i] = '\0';

	return dest;
}

char *util_sanitise_buf_for_log(char *dest, const char *src, size_t src_len,
				size_t dest_len)
{
	assert(src);
	assert(dest);
	assert(dest_len > 0);

	if (src == NULL || dest == NULL || dest_len == 0) {
		return NULL;
	}

	size_t limit = src_len < dest_len - 1 ? src_len : dest_len - 1;
	size_t i = 0;
	for (i = 0; i < limit; i++) {
		unsigned char c = (unsigned char)src[i];
		if (c != '\r' && c != '\n' && c != '\t' &&
		    (iscntrl(c) || !isprint(c))) {
			dest[i] = '.';
		} else {
			dest[i] = (char)c;
		}
	}
	dest[i] = '\0';

	return dest;
}

char *util_utf8_lossy(const char *src)
{
	const unsigned char *p = (const unsigned char *)(src ? src : "");
	// The API requires a NUL-terminated string (or substitutes "" for NULL).
	size_t len = strlen((const char *)p); /* Flawfinder: ignore */
	// Each replacement is 3 bytes, for at least one byte replaced
	if (len > (SIZE_MAX - 1) / 3) {
		return NULL;
	}
	char *out = malloc(len * 3 + 1);
	if (out == NULL) {
		return NULL;
	}

	size_t used = 0;
	for (size_t i = 0; i < len;) {
		// Sequence length from the lead byte, and the range of the
		// second byte that excludes overlong forms, surrogates and
		// code points over U+10FFFF (RFC 3629)
		unsigned char c = p[i];
		size_t want = 0;
		unsigned char lo = 0x80;
		unsigned char hi = 0xBF;
		if (c < 0x80) {
			want = 1;
		} else if (c >= 0xC2 && c <= 0xDF) {
			want = 2;
		} else if (c >= 0xE0 && c <= 0xEF) {
			want = 3;
			lo = c == 0xE0 ? 0xA0 : lo;
			hi = c == 0xED ? 0x9F : hi;
		} else if (c >= 0xF0 && c <= 0xF4) {
			want = 4;
			lo = c == 0xF0 ? 0x90 : lo;
			hi = c == 0xF4 ? 0x8F : hi;
		}

		// The valid prefix is replaced as one
		size_t n = want > 0 ? 1 : 0;
		while (n < want && p[i + n] >= (n == 1 ? lo : 0x80) &&
		       p[i + n] <= (n == 1 ? hi : 0xBF)) {
			n++;
		}
		if (n > 0 && n == want) {
			memcpy(out + used, p + i, n);
			used += n;
			i += n;
		} else {
			memcpy(out + used, "\xEF\xBF\xBD", 3);
			used += 3;
			i += n > 0 ? n : 1;
		}
	}
	out[used] = '\0';

	return out;
}
