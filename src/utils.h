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

#ifndef SENTRYPEER_UTILS_H
#define SENTRYPEER_UTILS_H 1

#define TIMESTAMP_LEN 40
#define UTILS_UUID_STRING_LEN 37

#include <stddef.h>
#include <sys/socket.h>
#include <jansson.h>
#include <stdbool.h>
#include <uuid/uuid.h>

/**
 * Get the current time suitable for event logging
 *
 * @param timestamp_str The timestamp to fill.
 * @return The current time in format YYYY-MM-DD HH:MM:SS.XXXXXXXXX
 */
char *event_timestamp(char *timestamp_str);

/**
 * Duplicate a string (must be freed by caller)
 *
 * @param string The string to duplicate.
 * @return A new string with the same contents as the original
 */
char *util_duplicate_string(const char *string);

/**
 * Copy a string (must be freed by caller).
 *
 * @param dest The string to copy to.
 * @param src The string to copy from.
 * @param dest_len The maximum length of the string to copy.
 * @return A pointer to the destination string.
 */
char *util_copy_string(char *dest, const char *src, size_t dest_len);

/**
 * Generate a uuid
 *
 * @param uuid_string The string to fill.
 * @return A uuid in string format.
 */
char *util_uuid_generate_string(char *uuid_string);

/**
 * Validate an IP address
 *
 * @param ip_address_to_check The "IP address" to check.
 * @return EXIT_SUCCESS (0) if the IP address is valid, EXIT_FAILURE (0) otherwise.
 */
int valid_ip_address_format(const char *ip_address_to_check);

/**
 * Return an IP address in string format from a sockaddr (must be freed by caller)
 *
 * @param addr The sockaddr structure to print.
 * @return The IP address in string format.
 */
char *util_addr_string(const struct sockaddr *addr);

/**
 * Return true or false depending on whether the key string is in the json object.
 *
 * @param json The json object to check.
 * @param key The key to check for.
 * @return True if the key is in the json object, false otherwise.
 */
bool is_valid_json_key(const json_t *json, const char *key);

/**
 * Return true or false depending on whether the uuid is valid.
 *
 * @param uuid_to_check The uuid to check.
 * @return True if the uuid is valid, false otherwise.
 */
bool is_valid_uuid(const char *uuid_to_check);

/**
 * Return max of two integers.
 *
 * @param x The first integer.
 * @param y The second integer.
 * @return The max of the two integers.
 */
int max_int(int x, int y);

/**
 * Sanitise a string for safe logging by removing/replacing newlines and control characters with '_'.
 *
 * @param dest The destination buffer to write to.
 * @param src The source string to sanitise.
 * @param dest_len The maximum length of the destination buffer.
 * @return A pointer to the destination string, or NULL on error.
 */
char *util_sanitise_for_log(char *dest, const char *src, size_t dest_len);

/**
 * Sanitise a buffer of given length for safe logging by replacing control characters (except \r, \n, \t) with '.'.
 *
 * @param dest The destination buffer to write to.
 * @param src The source buffer to sanitise.
 * @param src_len The number of bytes from the source buffer to process.
 * @param dest_len The maximum length of the destination buffer.
 * @return A pointer to the destination string, or NULL on error.
 */
char *util_sanitise_buf_for_log(char *dest, const char *src, size_t src_len,
				size_t dest_len);

/**
 * Copy a string, replacing each invalid UTF-8 sequence with U+FFFD as Rust's
 * String::from_utf8_lossy() does, so JSON can hold it.
 *
 * @param src A NUL-terminated string, or NULL for an empty string.
 * @return A copy to free, or NULL if it cannot be allocated.
 */
char *util_utf8_lossy(const char *src);

#endif //SENTRYPEER_UTILS_H
