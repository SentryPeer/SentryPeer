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

#include <stdarg.h>
#include <stddef.h>
#include <setjmp.h>
#include <stdint.h>
#include <cmocka.h>

#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <netinet/in.h>
#include <arpa/inet.h>
#include <unistd.h>
#include "../../src/sip_daemon.h"
#include "../../src/sip_message_event.h"
#include "../../src/conf.h"
#include "../../src/utils.h"

#if HAVE_RUST != 0
#include "../../src/sentrypeer_rust.h"
#endif

// Passes `packet` to sip_send_reply() as the daemon would: the event gets a
// strndup'd copy (it ends at the first NUL) and the full length as packet_len.
static void send_packet(sentrypeer_config const *config, int server_sock,
			struct sockaddr_in *client_addr, char const *packet,
			size_t packet_len)
{
	sip_message_event *event = sip_message_event_new(
		util_duplicate_string(packet), packet_len, server_sock,
		util_duplicate_string("UDP"), (struct sockaddr *)client_addr,
		util_duplicate_string("127.0.0.1"), sizeof(*client_addr),
		util_duplicate_string("127.0.0.1"));
	assert_non_null(event);

	assert_int_equal(sip_send_reply(config, event), EXIT_SUCCESS);
	sip_message_event_destroy(&event);
}

// Sends `unanswered` (if not NULL) and then `request` through
// sip_send_reply() on one loopback socket pair and reads the first reply.
// A reply to `unanswered` would arrive first.
static void roundtrip_after(char const *unanswered, char const *request,
			    size_t request_len, char *reply, size_t reply_len)
{
	sentrypeer_config *config = sentrypeer_config_new();
	assert_non_null(config);

	int client_sock = socket(AF_INET, SOCK_DGRAM, 0);
	assert_true(client_sock >= 0);
	struct timeval timeout = { .tv_sec = 2 };
	assert_int_equal(setsockopt(client_sock, SOL_SOCKET, SO_RCVTIMEO,
				    &timeout, sizeof(timeout)),
			 0);
	struct sockaddr_in client_addr = { 0 };
	client_addr.sin_family = AF_INET;
	client_addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
	socklen_t addr_len = sizeof(client_addr);
	assert_int_equal(bind(client_sock, (struct sockaddr *)&client_addr,
			      sizeof(client_addr)),
			 0);
	assert_int_equal(getsockname(client_sock,
				     (struct sockaddr *)&client_addr,
				     &addr_len),
			 0);

	int server_sock = socket(AF_INET, SOCK_DGRAM, 0);
	assert_true(server_sock >= 0);

	if (unanswered != NULL) {
		send_packet(config, server_sock, &client_addr, unanswered,
			    strlen(unanswered));
	}
	send_packet(config, server_sock, &client_addr, request, request_len);

	memset(reply, 0, reply_len);
	assert_true(recv(client_sock, reply, reply_len - 1, 0) > 0);

	close(client_sock);
	close(server_sock);
	sentrypeer_config_destroy(&config);
}

static void send_reply_roundtrip(char const *request, size_t request_len,
				 char *reply, size_t reply_len)
{
	roundtrip_after(NULL, request, request_len, reply, reply_len);
}

static void assert_reply_contains(char const *request, char const *expected)
{
	char reply[2048];

	send_reply_roundtrip(request, strlen(request), reply, sizeof(reply));
	assert_non_null(strstr(reply, expected));
}

void test_sip_send_reply_correlates_request_headers(void **state)
{
	(void)state; /* unused */

	char const request[] =
		"OPTIONS sip:1000@127.0.0.1 SIP/2.0\r\n"
		"Via: SIP/2.0/UDP 0.0.0.0:55123;branch=z9hG4bK-x\r\n"
		"From: <sip:probe@0.0.0.0>;tag=abc\r\n"
		"To: <sip:1000@127.0.0.1>\r\n"
		"Call-ID: call-id-1\r\n"
		"CSeq: 42 OPTIONS\r\n"
		"Content-Length: 0\r\n\r\n";
	char reply[2048];

	send_reply_roundtrip(request, strlen(request), reply, sizeof(reply));

	assert_non_null(strstr(reply, "SIP/2.0 200 OK"));
	assert_non_null(strstr(
		reply,
		"Via: SIP/2.0/UDP 0.0.0.0:55123;branch=z9hG4bK-x"));
	assert_non_null(
		strstr(reply, "From: <sip:probe@0.0.0.0>;tag=abc"));
	assert_non_null(strstr(reply, "Call-ID: call-id-1"));
	assert_non_null(strstr(reply, "CSeq: 42 OPTIONS"));
	assert_non_null(strstr(reply, "To: <sip:1000@127.0.0.1>;tag="));
	assert_non_null(strstr(reply, "Server: FPBX-17.0.32(22.6.0)"));
	// A blank line ends the headers (RFC 3261 §7)
	size_t len = strlen(reply);
	assert_true(len >= 4);
	assert_string_equal(reply + len - 4, "\r\n\r\n");
}

// Appends "<name>: " and `len` bytes of `fill` to `out`, without a line ending
static void append_header(char *out, char const *name, char fill, size_t len)
{
	size_t used = strlen(out);
	used += (size_t)sprintf(out + used, "%s: ", name);
	memset(out + used, fill, len);
	out[used + len] = '\0';
}

// Asserts that `request` gets no reply: the first to arrive is the probe's
static void assert_no_reply(char const *request)
{
	char const probe[] = "OPTIONS sip:x SIP/2.0\r\nCall-ID: probe\r\n\r\n";
	char reply[2048];

	roundtrip_after(request, probe, strlen(probe), reply, sizeof(reply));
	assert_non_null(strstr(reply, "Call-ID: probe\r\n"));
}

void test_sip_send_reply_value_limits(void **state)
{
	(void)state; /* unused */

	// A value at the limit is echoed, one byte over means no reply
	struct {
		char const *name;
		size_t limit;
		char const *end;
	} fields[] = {
		{ "From", 255, "\r\n" },
		{ "To", 255, ";tag=" },
		{ "Call-ID", 255, "\r\n" },
		{ "CSeq", 63, "\r\n" },
	};
	// The limits count bytes, so 0xff (invalid UTF-8) is no different
	char const fills[] = { 'a', '\xff' };
	char request[1024];
	char expected[1024];

	for (size_t f = 0; f < sizeof(fills); f++) {
		char fill = fills[f];

		for (size_t i = 0; i < sizeof(fields) / sizeof(fields[0]);
		     i++) {
			strcpy(request, "OPTIONS sip:x SIP/2.0\r\n");
			append_header(request, fields[i].name, fill,
				      fields[i].limit);
			strcat(request, "\r\n\r\n");
			strcpy(expected, "\r\n");
			append_header(expected, fields[i].name, fill,
				      fields[i].limit);
			strcat(expected, fields[i].end);
			assert_reply_contains(request, expected);

			strcpy(request, "OPTIONS sip:x SIP/2.0\r\n");
			append_header(request, fields[i].name, fill,
				      fields[i].limit + 1);
			strcat(request, "\r\n\r\n");
			assert_no_reply(request);
		}

		// Via lines of 255 + 256 bytes fill the limit exactly
		strcpy(request, "OPTIONS sip:x SIP/2.0\r\n");
		append_header(request, "Via", fill, 248);
		strcat(request, "\r\n");
		strcpy(expected, request + strlen("OPTIONS sip:x SIP/2.0"));
		append_header(request, "Via", fill, 249);
		strcat(request, "\r\n\r\n");
		append_header(expected, "Via", fill, 249);
		strcat(expected, "\r\nCall-ID: ");
		assert_reply_contains(request, expected);

		// One byte more, or one over-long Via, means no reply
		strcpy(request, "OPTIONS sip:x SIP/2.0\r\n");
		append_header(request, "Via", fill, 248);
		strcat(request, "\r\n");
		append_header(request, "Via", fill, 250);
		strcat(request, "\r\n\r\n");
		assert_no_reply(request);

		strcpy(request, "OPTIONS sip:x SIP/2.0\r\nVia: b\r\n");
		append_header(request, "Via", fill, 256);
		strcat(request, "\r\n\r\n");
		assert_no_reply(request);
	}
}

void test_sip_send_reply_largest_reply_fits(void **state)
{
	(void)state; /* unused */

	// Every echoed field at its limit, and a To tag to add
	char request[2048] = "OPTIONS sip:x SIP/2.0\r\n";
	char reply[2048];

	append_header(request, "Via", 'a', 248);
	strcat(request, "\r\n");
	append_header(request, "Via", 'a', 249);
	strcat(request, "\r\n");
	append_header(request, "From", 'a', 255);
	strcat(request, "\r\n");
	append_header(request, "To", 'a', 255);
	strcat(request, "\r\n");
	append_header(request, "Call-ID", 'a', 255);
	strcat(request, "\r\n");
	append_header(request, "CSeq", 'a', 63);
	strcat(request, "\r\n\r\n");

	send_reply_roundtrip(request, strlen(request), reply, sizeof(reply));
	assert_int_equal(strlen(reply), 1940);
	assert_string_equal(reply + 1940 - 4, "\r\n\r\n");
}

void test_sip_send_reply_to_tag_is_stable_per_request(void **state)
{
	(void)state; /* unused */

	char const invite[] = "INVITE sip:x SIP/2.0\r\nTo: t\r\nCall-ID: b\r\n"
			      "CSeq: 1 INVITE\r\n\r\n";
	char const other[] = "INVITE sip:x SIP/2.0\r\nTo: t\r\nCall-ID: c\r\n"
			     "CSeq: 1 INVITE\r\n\r\n";
	char first[2048] = { 0 };
	char again[2048] = { 0 };
	char different[2048] = { 0 };

	send_reply_roundtrip(invite, strlen(invite), first, sizeof(first));
	send_reply_roundtrip(invite, strlen(invite), again, sizeof(again));
	send_reply_roundtrip(other, strlen(other), different,
			     sizeof(different));

	// A retransmission gets the same tag, another request a new one
	char const *first_tag = strstr(first, "To: t;tag=");
	char const *different_tag = strstr(different, "To: t;tag=");
	assert_non_null(first_tag);
	assert_non_null(different_tag);
	assert_string_equal(first, again);
	assert_memory_not_equal(first_tag, different_tag,
				strlen("To: t;tag=") + 8);
}

void test_sip_send_reply_to_tag_detection(void **state)
{
	(void)state; /* unused */

	// A tag header parameter is kept. One in the URI or a quoted display
	// name is not a To tag, so one is added.
	struct {
		char const *to;
		char const *end;
	} cases[] = {
		{ "<sip:1000@127.0.0.1>;tag=abc", "\r\n" },
		{ "<sip:1000@127.0.0.1>; tag=abc", "\r\n" },
		{ "sip:1000@127.0.0.1;tag=abc", "\r\n" },
		{ "\"a;tag=x\" <sip:1000@127.0.0.1;tag=y>;tag=abc", "\r\n" },
		{ "<sip:1000@127.0.0.1;tag=x>", ";tag=" },
		{ "\"a;tag=x\" <sip:1000@127.0.0.1>", ";tag=" },
		{ "\"a\\\";tag=x\" <sip:1000@127.0.0.1>", ";tag=" },
	};

	for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
		char request[128];
		char expected[64];

		snprintf(request, sizeof(request),
			 "OPTIONS sip:x SIP/2.0\r\nTo: %s\r\n\r\n",
			 cases[i].to);
		snprintf(expected, sizeof(expected), "To: %s%s", cases[i].to,
			 cases[i].end);
		assert_reply_contains(request, expected);
	}
}

void test_sip_send_reply_header_edge_cases(void **state)
{
	(void)state; /* unused */

	char reply[2048];

	// Leading CRLF
	assert_reply_contains("\r\nOPTIONS sip:x SIP/2.0\r\nCall-ID: a\r\n\r\n",
			      "Call-ID: a\r\n");
	// Whitespace around the colon
	assert_reply_contains(
		"OPTIONS sip:x SIP/2.0\r\nVia : SIP/2.0/UDP 1.2.3.4:9\r\n\r\n",
		"Via: SIP/2.0/UDP 1.2.3.4:9\r\n");
	assert_reply_contains("OPTIONS sip:x SIP/2.0\r\nCall-ID:\tfoo\r\n\r\n",
			      "Call-ID: foo\r\n");
	// No colon in the request line
	assert_reply_contains("OPTIONS * SIP/2.0\r\nCall-ID: star\r\n\r\n",
			      "Call-ID: star\r\n");

	// Every Via is echoed, in order
	assert_reply_contains(
		"OPTIONS sip:x SIP/2.0\r\nVia: a\r\nVia: b\r\n\r\n",
		"\r\nVia: a\r\nVia: b\r\nCall-ID: ");

	// Compact header names (RFC 3261 §7.3.3)
	assert_reply_contains(
		"OPTIONS sip:x SIP/2.0\r\nv: a\r\nVia: b\r\nf: c\r\n"
		"t: d;tag=e\r\ni: g\r\n\r\n",
		"\r\nVia: a\r\nVia: b\r\nCall-ID: g\r\nFrom: c\r\n"
		"To: d;tag=e\r\n");

	// A header in the body is not echoed
	char const in_body[] = "OPTIONS sip:x SIP/2.0\r\nVia: v\r\n\r\n"
			       "Call-ID: body\r\n";
	send_reply_roundtrip(in_body, strlen(in_body), reply, sizeof(reply));
	assert_null(strstr(reply, "Call-ID: body"));

	// An empty value falls back to the default
	assert_reply_contains("OPTIONS sip:x SIP/2.0\r\nCall-ID:\r\n\r\n",
			      "Call-ID: 1179563087@127.0.0.1\r\n");

	// A stray LF ends the value
	char const stray_lf[] = "OPTIONS sip:x SIP/2.0\r\n"
				"Call-ID: x\nContent-Length: 999\r\n\r\n";
	send_reply_roundtrip(stray_lf, strlen(stray_lf), reply, sizeof(reply));
	assert_non_null(strstr(reply, "Call-ID: x\r\n"));
	assert_null(strstr(reply, "Content-Length: 999"));
}

void test_sip_send_reply_unfolds_headers(void **state)
{
	(void)state; /* unused */

	char const request[] =
		"OPTIONS sip:x SIP/2.0\r\n"
		"Subject: x\r\n To: <sip:fake@example.com>\r\n"
		"From: <sip:probe@example.com>  \r\n\t;tag=from-tag\r\n"
		"To: <sip:service@example.com>\r\n ;tag=to-tag\r\n"
		"Call-ID:\r\n abc\r\n"
		"CSeq: 7\r\n \r\n\tOPTIONS\r\n\r\n";
	char reply[2048];

	send_reply_roundtrip(request, strlen(request), reply, sizeof(reply));

	assert_non_null(strstr(
		reply, "From: <sip:probe@example.com> ;tag=from-tag\r\n"));
	assert_non_null(
		strstr(reply, "To: <sip:service@example.com> ;tag=to-tag\r\n"));
	assert_non_null(strstr(reply, "Call-ID: abc\r\n"));
	assert_non_null(strstr(reply, "CSeq: 7 OPTIONS\r\n"));
	assert_null(strstr(reply, "fake"));

	// A stray CR or LF ends the value, continuations included
	char const stray[] =
		"OPTIONS sip:x SIP/2.0\r\n"
		"From: <sip:a@example.com>\nx\r\n ;tag=bad\r\n"
		"To: <sip:b@example.com>\r\n ;x=1\ry\r\n ;tag=bad\r\n"
		"Call-ID: c\r\n\r\n";

	send_reply_roundtrip(stray, sizeof(stray) - 1, reply, sizeof(reply));

	assert_non_null(strstr(reply, "From: <sip:a@example.com>\r\n"));
	assert_non_null(strstr(reply, "To: <sip:b@example.com> ;x=1;tag="));
	assert_null(strstr(reply, ";tag=bad\r\n"));

	// The limit counts the whole unfolded From value, here 227 + 28 bytes
	char const addr[] = " <sip:x@example.com>;tag=t";
	char name[228];
	char folded[512];
	char expected[512];

	memset(name, 'a', sizeof(name));
	snprintf(folded, sizeof(folded),
		 "OPTIONS sip:x SIP/2.0\r\nFrom: \"%.227s\"\r\n%s\r\n\r\n",
		 name, addr);
	int len = snprintf(expected, sizeof(expected),
			   "\r\nFrom: \"%.227s\"%s\r\n", name, addr);
	assert_true(len > 0 && (size_t)len < sizeof(expected));
	assert_int_equal(len, sizeof("\r\nFrom: \r\n") - 1 + 255);
	assert_reply_contains(folded, expected);

	// One byte over means no reply
	snprintf(folded, sizeof(folded),
		 "OPTIONS sip:x SIP/2.0\r\nFrom: \"%.228s\"\r\n%s\r\n\r\n",
		 name, addr);
	assert_no_reply(folded);
}

void test_sip_send_reply_unanswered_packets(void **state)
{
	(void)state; /* unused */

	char const *unanswered[] = { "",
				     "ACK sip:x SIP/2.0\r\nCall-ID: a\r\n\r\n",
				     "SIP/2.0 200 OK\r\nCall-ID: a\r\n\r\n",
				     "sip/2.0 200 OK\r\nCall-ID: a\r\n\r\n" };

	for (size_t i = 0; i < sizeof(unanswered) / sizeof(unanswered[0]);
	     i++) {
		assert_no_reply(unanswered[i]);
	}
}

void test_sip_send_reply_ignores_bytes_after_nul(void **state)
{
	(void)state; /* unused */

	// The event's copy ends at this NUL but packet_len is 1100. Run under
	// ASan or valgrind to catch an over-read.
	char request[1100] =
		"OPTIONS sip:x SIP/2.0\r\nCall-ID: has-nul\r\n\r\nA";
	size_t nul = strlen(request);
	char reply[2048];

	memset(request + nul + 1, 'B', sizeof(request) - nul - 1);
	send_reply_roundtrip(request, sizeof(request), reply, sizeof(reply));

	assert_non_null(strstr(reply, "Call-ID: has-nul"));
}

void test_sip_daemon(void **state)
{
	(void)state; /* unused */

	sentrypeer_config *config = sentrypeer_config_new();
	assert_non_null(config);

	if (config->new_mode == true) {
#if HAVE_RUST != 0
		assert_int_equal(run_sip_server(config), EXIT_SUCCESS);
#endif
	} else {
		assert_int_equal(sip_daemon_run(config), EXIT_SUCCESS);
	}
	assert_int_equal(sip_daemon_stop(config), EXIT_SUCCESS);

	sentrypeer_config_destroy(&config);
	assert_null(config);
}
