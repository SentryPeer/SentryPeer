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
#include <signal.h>
#include <sys/wait.h>
#include <pthread.h>
#include <poll.h>
#include <stdatomic.h>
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

// The port the last roundtrip_after() sent from
static unsigned short roundtrip_port;

// Sends `unanswered` (if not NULL) and then `request` through
// sip_send_reply() on one loopback socket pair and reads the first reply.
// A reply to `unanswered` would arrive first.
static size_t roundtrip_after(char const *unanswered, size_t unanswered_len,
			      char const *request, size_t request_len,
			      char *reply, size_t reply_len)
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
	roundtrip_port = ntohs(client_addr.sin_port);

	int server_sock = socket(AF_INET, SOCK_DGRAM, 0);
	assert_true(server_sock >= 0);

	if (unanswered != NULL) {
		send_packet(config, server_sock, &client_addr, unanswered,
			    unanswered_len);
	}
	send_packet(config, server_sock, &client_addr, request, request_len);

	memset(reply, 0, reply_len);
	ssize_t received = recv(client_sock, reply, reply_len - 1, 0);
	assert_true(received > 0);

	close(client_sock);
	close(server_sock);
	sentrypeer_config_destroy(&config);
	return (size_t)received;
}

static size_t send_reply_roundtrip(char const *request, size_t request_len,
				   char *reply, size_t reply_len)
{
	return roundtrip_after(NULL, 0, request, request_len, reply, reply_len);
}

// Length of the string in `buf`, asserting it ends within `size` bytes
static size_t terminated_len(char const *buf, size_t size)
{
	size_t len = strnlen(buf, size);
	assert_true(len < size);
	return len;
}

static void assert_reply_contains(char const *request, size_t request_len,
				  char const *expected)
{
	char reply[2048];

	send_reply_roundtrip(request, request_len, reply, sizeof(reply));
	assert_non_null(strstr(reply, expected));
}

// Headers a reply needs, to complete the requests below. Values that are
// not SIP Vias are echoed as they are.
#define VIA_V "Via: v\r\n"
#define FROM_F "From: f\r\n"
#define TO_T "To: t\r\n"
#define CALL_ID_C "Call-ID: c\r\n"
#define CSEQ_1 "CSeq: 1 OPTIONS\r\n"
#define ALL_BUT_VIA FROM_F TO_T CALL_ID_C CSEQ_1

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

	size_t len = send_reply_roundtrip(request, sizeof(request) - 1, reply,
					  sizeof(reply));

	assert_non_null(strstr(reply, "SIP/2.0 200 OK"));
	// The sent-by host is not the source address (RFC 3261 §18.2.1)
	assert_non_null(strstr(reply,
			       "Via: SIP/2.0/UDP 0.0.0.0:55123"
			       ";received=127.0.0.1;branch=z9hG4bK-x\r\n"));
	assert_non_null(
		strstr(reply, "From: <sip:probe@0.0.0.0>;tag=abc"));
	assert_non_null(strstr(reply, "Call-ID: call-id-1"));
	assert_non_null(strstr(reply, "CSeq: 42 OPTIONS"));
	assert_non_null(strstr(reply, "To: <sip:1000@127.0.0.1>;tag="));
	assert_non_null(strstr(reply, "Server: FPBX-17.0.32(22.6.0)"));
	// The reply has no NUL, and a blank line ends its headers (RFC 3261 §7)
	assert_null(memchr(reply, '\0', len));
	assert_true(len >= 4);
	assert_string_equal(reply + len - 4, "\r\n\r\n");
}

// Appends "<name>: ", with `name` of `name_len` bytes, and `len` bytes of
// `fill` to the string in `out`, a buffer of `out_size` bytes, without a line
// ending
static void append_header(char *out, size_t out_size, char const *name,
			  size_t name_len, char fill, size_t len)
{
	size_t used = terminated_len(out, out_size);
	// Room for "<name>: ", the fill and the final NUL
	assert_true(name_len + 2 + len < out_size - used);
	int written = sprintf(out + used, "%.*s: ", (int)name_len, name);
	assert_int_equal(written, name_len + 2);
	used += (size_t)written;
	memset(out + used, fill, len);
	out[used + len] = '\0';
}

// Asserts that `request` gets no reply: the first to arrive is the probe's
static void assert_no_reply(char const *request, size_t request_len)
{
	char const probe[] = "OPTIONS sip:x SIP/2.0\r\n" VIA_V FROM_F TO_T
			     "Call-ID: probe\r\n" CSEQ_1 "\r\n";
	char reply[2048];

	roundtrip_after(request, request_len, probe, sizeof(probe) - 1, reply,
			sizeof(reply));
	assert_non_null(strstr(reply, "Call-ID: probe\r\n"));
}

void test_sip_send_reply_value_limits(void **state)
{
	(void)state; /* unused */

	// A value at the limit is echoed, one byte over means no reply
	struct {
		char const *name;
		size_t name_len;
		size_t limit;
		char const *end;
	} fields[] = {
		{ "From", sizeof("From") - 1, 255, "\r\n" },
		{ "To", sizeof("To") - 1, 255, ";tag=" },
		{ "Call-ID", sizeof("Call-ID") - 1, 255, "\r\n" },
		{ "CSeq", sizeof("CSeq") - 1, 63, "\r\n" },
	};
	// The limits count bytes, so 0xff (invalid UTF-8) is no different
	char const fills[] = { 'a', '\xff' };
	char request[1024];
	char expected[1024];

	for (size_t f = 0; f < sizeof(fills); f++) {
		char fill = fills[f];

		for (size_t i = 0; i < sizeof(fields) / sizeof(fields[0]);
		     i++) {
			// The first value counts, so the rest can follow
			strcpy(request, "OPTIONS sip:x SIP/2.0\r\n");
			append_header(request, sizeof(request), fields[i].name,
				      fields[i].name_len, fill,
				      fields[i].limit);
			strcat(request, "\r\n" VIA_V ALL_BUT_VIA "\r\n");
			strcpy(expected, "\r\n");
			append_header(expected, sizeof(expected),
				      fields[i].name, fields[i].name_len, fill,
				      fields[i].limit);
			strcat(expected, fields[i].end);
			assert_reply_contains(request,
					      terminated_len(request,
							     sizeof(request)),
					      expected);

			strcpy(request, "OPTIONS sip:x SIP/2.0\r\n");
			append_header(request, sizeof(request), fields[i].name,
				      fields[i].name_len, fill,
				      fields[i].limit + 1);
			strcat(request, "\r\n" VIA_V ALL_BUT_VIA "\r\n");
			assert_no_reply(request,
					terminated_len(request,
						       sizeof(request)));
		}

		// Via lines of 255 + 256 bytes fill the limit exactly
		strcpy(request, "OPTIONS sip:x SIP/2.0\r\n");
		append_header(request, sizeof(request), "Via",
			      sizeof("Via") - 1, fill, 248);
		strcat(request, "\r\n");
		strcpy(expected, request + strlen("OPTIONS sip:x SIP/2.0"));
		append_header(request, sizeof(request), "Via",
			      sizeof("Via") - 1, fill, 249);
		strcat(request, "\r\n" ALL_BUT_VIA "\r\n");
		append_header(expected, sizeof(expected), "Via",
			      sizeof("Via") - 1, fill, 249);
		strcat(expected, "\r\nCall-ID: ");
		assert_reply_contains(request,
				      terminated_len(request, sizeof(request)),
				      expected);

		// One byte more, or one over-long Via, means no reply
		strcpy(request, "OPTIONS sip:x SIP/2.0\r\n");
		append_header(request, sizeof(request), "Via",
			      sizeof("Via") - 1, fill, 248);
		strcat(request, "\r\n");
		append_header(request, sizeof(request), "Via",
			      sizeof("Via") - 1, fill, 250);
		strcat(request, "\r\n" ALL_BUT_VIA "\r\n");
		assert_no_reply(request,
				terminated_len(request, sizeof(request)));

		strcpy(request, "OPTIONS sip:x SIP/2.0\r\nVia: b\r\n");
		append_header(request, sizeof(request), "Via",
			      sizeof("Via") - 1, fill, 256);
		strcat(request, "\r\n" ALL_BUT_VIA "\r\n");
		assert_no_reply(request,
				terminated_len(request, sizeof(request)));
	}
}

void test_sip_send_reply_largest_reply_fits(void **state)
{
	(void)state; /* unused */

	// Every echoed field at its limit, and a To tag to add
	char request[2048] = "OPTIONS sip:x SIP/2.0\r\n";
	char reply[2048];

	append_header(request, sizeof(request), "Via", sizeof("Via") - 1, 'a',
		      248);
	strcat(request, "\r\n");
	append_header(request, sizeof(request), "Via", sizeof("Via") - 1, 'a',
		      249);
	strcat(request, "\r\n");
	append_header(request, sizeof(request), "From", sizeof("From") - 1, 'a',
		      255);
	strcat(request, "\r\n");
	append_header(request, sizeof(request), "To", sizeof("To") - 1, 'a',
		      255);
	strcat(request, "\r\n");
	append_header(request, sizeof(request), "Call-ID",
		      sizeof("Call-ID") - 1, 'a', 255);
	strcat(request, "\r\n");
	append_header(request, sizeof(request), "CSeq", sizeof("CSeq") - 1, 'a',
		      63);
	strcat(request, "\r\n\r\n");

	size_t len =
		send_reply_roundtrip(request,
				     terminated_len(request, sizeof(request)),
				     reply, sizeof(reply));
	assert_int_equal(len, 1940);
	assert_null(memchr(reply, '\0', len));
	assert_string_equal(reply + 1940 - 4, "\r\n\r\n");

	// The same with a top Via that gains received and an rport value
	char const top_via[] = "SIP/2.0/UDP h;rport;x=";
	char rport[sizeof(";rport=65535")];
	memcpy(request + sizeof("OPTIONS sip:x SIP/2.0\r\nVia: ") - 1, top_via,
	       sizeof(top_via) - 1);
	len = send_reply_roundtrip(request,
				   terminated_len(request, sizeof(request)),
				   reply, sizeof(reply));
	snprintf(rport, sizeof(rport), ";rport=%u", roundtrip_port);
	assert_int_equal(len, 1940 + sizeof(";received=127.0.0.1") - 1 +
				      terminated_len(rport, sizeof(rport)) -
				      sizeof(";rport") + 1);
	assert_non_null(strstr(reply, ";received=127.0.0.1"));
	assert_non_null(strstr(reply, rport));
	assert_string_equal(reply + len - 4, "\r\n\r\n");
}

void test_sip_send_reply_to_tag_is_stable_per_request(void **state)
{
	(void)state; /* unused */

	char const invite[] = "INVITE sip:x SIP/2.0\r\n" VIA_V FROM_F
			      "To: t\r\nCall-ID: b\r\nCSeq: 1 INVITE\r\n\r\n";
	char const other[] = "INVITE sip:x SIP/2.0\r\n" VIA_V FROM_F
			     "To: t\r\nCall-ID: c\r\nCSeq: 1 INVITE\r\n\r\n";
	char first[2048] = { 0 };
	char again[2048] = { 0 };
	char different[2048] = { 0 };

	send_reply_roundtrip(invite, sizeof(invite) - 1, first, sizeof(first));
	send_reply_roundtrip(invite, sizeof(invite) - 1, again, sizeof(again));
	send_reply_roundtrip(other, sizeof(other) - 1, different,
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
		char request[256];
		char expected[64];

		int request_len =
			snprintf(request, sizeof(request),
				 "OPTIONS sip:x SIP/2.0\r\n" VIA_V FROM_F
				 "To: %s\r\n" CALL_ID_C CSEQ_1 "\r\n",
				 cases[i].to);
		assert_true(request_len > 0 &&
			    (size_t)request_len < sizeof(request));
		snprintf(expected, sizeof(expected), "To: %s%s", cases[i].to,
			 cases[i].end);
		assert_reply_contains(request, (size_t)request_len, expected);
	}
}

// A literal request and its length. The "" rejects anything but a literal.
#define LITERAL_REQUEST(s) "" s "", sizeof("" s "") - 1

void test_sip_send_reply_header_edge_cases(void **state)
{
	(void)state; /* unused */

	char reply[2048];

	// Leading CRLF
	assert_reply_contains(
		LITERAL_REQUEST(
			"\r\nOPTIONS sip:x SIP/2.0\r\nCall-ID: a\r\n" VIA_V
				FROM_F TO_T CSEQ_1 "\r\n"),
		"Call-ID: a\r\n");
	// Whitespace around the colon
	assert_reply_contains(
		LITERAL_REQUEST("OPTIONS sip:x SIP/2.0\r\n"
				"Via : SIP/2.0/UDP 1.2.3.4:9\r\n" ALL_BUT_VIA
				"\r\n"),
		"Via: SIP/2.0/UDP 1.2.3.4:9;received=127.0.0.1\r\n");
	assert_reply_contains(
		LITERAL_REQUEST(
			"OPTIONS sip:x SIP/2.0\r\nCall-ID:\tfoo\r\n" VIA_V
				FROM_F TO_T CSEQ_1 "\r\n"),
		"Call-ID: foo\r\n");
	// No colon in the request line
	assert_reply_contains(
		LITERAL_REQUEST(
			"OPTIONS * SIP/2.0\r\nCall-ID: star\r\n" VIA_V FROM_F
				TO_T CSEQ_1 "\r\n"),
		"Call-ID: star\r\n");

	// Every Via is echoed, in order
	assert_reply_contains(
		LITERAL_REQUEST(
			"OPTIONS sip:x SIP/2.0\r\nVia: a\r\nVia: b\r\n" ALL_BUT_VIA
			"\r\n"),
		"\r\nVia: a\r\nVia: b\r\nCall-ID: ");

	// Compact header names (RFC 3261 §7.3.3)
	assert_reply_contains(
		LITERAL_REQUEST(
			"OPTIONS sip:x SIP/2.0\r\nv: a\r\nVia: b\r\nf: c\r\n"
			"t: d;tag=e\r\ni: g\r\n" CSEQ_1 "\r\n"),
		"\r\nVia: a\r\nVia: b\r\nCall-ID: g\r\nFrom: c\r\n"
		"To: d;tag=e\r\n");

	// A header in the body is not echoed
	char const in_body[] = "OPTIONS sip:x SIP/2.0\r\n" VIA_V ALL_BUT_VIA
			       "\r\nCall-ID: body\r\n";
	send_reply_roundtrip(in_body, sizeof(in_body) - 1, reply,
			     sizeof(reply));
	assert_non_null(strstr(reply, "Call-ID: c\r\n"));
	assert_null(strstr(reply, "Call-ID: body"));

	// An empty value is skipped
	assert_reply_contains(
		LITERAL_REQUEST(
			"OPTIONS sip:x SIP/2.0\r\nCall-ID:\r\n" VIA_V ALL_BUT_VIA
			"\r\n"),
		"Call-ID: c\r\n");

	// A stray LF ends the value
	char const stray_lf[] =
		"OPTIONS sip:x SIP/2.0\r\n"
		"Call-ID: x\nContent-Length: 999\r\n" VIA_V FROM_F TO_T CSEQ_1
		"\r\n";
	send_reply_roundtrip(stray_lf, sizeof(stray_lf) - 1, reply,
			     sizeof(reply));
	assert_non_null(strstr(reply, "Call-ID: x\r\n"));
	assert_null(strstr(reply, "Content-Length: 999"));
}

void test_sip_send_reply_unfolds_headers(void **state)
{
	(void)state; /* unused */

	char const request[] =
		"OPTIONS sip:x SIP/2.0\r\n" VIA_V
		"Subject: x\r\n To: <sip:fake@example.com>\r\n"
		"From: <sip:probe@example.com>  \r\n\t;tag=from-tag\r\n"
		"To: <sip:service@example.com>\r\n ;tag=to-tag\r\n"
		"Call-ID:\r\n abc\r\n"
		"CSeq: 7\r\n \r\n\tOPTIONS\r\n\r\n";
	char reply[2048];

	send_reply_roundtrip(request, sizeof(request) - 1, reply,
			     sizeof(reply));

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
		"Call-ID: c\r\n" VIA_V CSEQ_1 "\r\n";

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
	int folded_len = snprintf(
		folded, sizeof(folded),
		"OPTIONS sip:x SIP/2.0\r\nFrom: \"%.227s\"\r\n%s\r\n" VIA_V TO_T
			CALL_ID_C CSEQ_1 "\r\n",
		name, addr);
	assert_true(folded_len > 0 && (size_t)folded_len < sizeof(folded));
	int len = snprintf(expected, sizeof(expected),
			   "\r\nFrom: \"%.227s\"%s\r\n", name, addr);
	assert_true(len > 0 && (size_t)len < sizeof(expected));
	assert_int_equal(len, sizeof("\r\nFrom: \r\n") - 1 + 255);
	assert_reply_contains(folded, (size_t)folded_len, expected);

	// One byte over means no reply
	folded_len = snprintf(
		folded, sizeof(folded),
		"OPTIONS sip:x SIP/2.0\r\nFrom: \"%.228s\"\r\n%s\r\n" VIA_V TO_T
			CALL_ID_C CSEQ_1 "\r\n",
		name, addr);
	assert_true(folded_len > 0 && (size_t)folded_len < sizeof(folded));
	assert_no_reply(folded, (size_t)folded_len);
}

void test_sip_send_reply_unanswered_packets(void **state)
{
	(void)state; /* unused */

	// Each is a whole request but for what keeps it from being answered
	struct {
		char const *packet;
		size_t len;
	} const unanswered[] = {
		{ LITERAL_REQUEST("") },
		{ LITERAL_REQUEST("\r\n") },
		{ LITERAL_REQUEST("\r\n\r\n") },
		// An ACK or a response (RFC 3261 §17.2.1), after any CRs and LFs
		{ LITERAL_REQUEST("ACK sip:x SIP/2.0\r\n" VIA_V ALL_BUT_VIA
				  "\r\n") },
		{ LITERAL_REQUEST("\r\nACK sip:x SIP/2.0\r\n" VIA_V ALL_BUT_VIA
				  "\r\n") },
		{ LITERAL_REQUEST("\nACK sip:x SIP/2.0\r\n" VIA_V ALL_BUT_VIA
				  "\r\n") },
		{ LITERAL_REQUEST(
			"\r\r\nACK sip:x SIP/2.0\r\n" VIA_V ALL_BUT_VIA
			"\r\n") },
		{ LITERAL_REQUEST("SIP/2.0 200 OK\r\n" VIA_V ALL_BUT_VIA
				  "\r\n") },
		{ LITERAL_REQUEST("sip/2.0 200 OK\r\n" VIA_V ALL_BUT_VIA
				  "\r\n") },
		// Headers a reply cannot be matched without
		{ LITERAL_REQUEST("OPTIONS sip:x SIP/2.0\r\n" ALL_BUT_VIA
				  "\r\n") },
		{ LITERAL_REQUEST(
			"OPTIONS sip:x SIP/2.0\r\n" VIA_V TO_T CALL_ID_C CSEQ_1
			"\r\n") },
		{ LITERAL_REQUEST("OPTIONS sip:x SIP/2.0\r\n" VIA_V FROM_F
					  CALL_ID_C CSEQ_1 "\r\n") },
		{ LITERAL_REQUEST(
			"OPTIONS sip:x SIP/2.0\r\n" VIA_V FROM_F TO_T CSEQ_1
			"\r\n") },
		{ LITERAL_REQUEST(
			"OPTIONS sip:x SIP/2.0\r\n" VIA_V FROM_F TO_T CALL_ID_C
			"\r\n") },
		// Headers not split by CRLF are not found (RFC 3261 §7)
		{ LITERAL_REQUEST(
			"OPTIONS sip:x SIP/2.0\nVia: v\nFrom: f\nTo: t\n"
			"Call-ID: c\nCSeq: 1 OPTIONS\n\n") },
		{ LITERAL_REQUEST(
			"OPTIONS sip:x SIP/2.0\rVia: v\rFrom: f\rTo: t\r"
			"Call-ID: c\rCSeq: 1 OPTIONS\r\r") },
	};

	for (size_t i = 0; i < sizeof(unanswered) / sizeof(unanswered[0]);
	     i++) {
		assert_no_reply(unanswered[i].packet, unanswered[i].len);
	}
}

void test_sip_send_reply_via_source(void **state)
{
	(void)state; /* unused */

	char reply[2048];
	char expected[256];
	struct {
		char const *via;
		char const *expected; // PORT is the sender's port
	} const cases[] = {
		// The sent-by host is the source, so nothing is added
		{ "SIP/2.0/UDP 127.0.0.1:5099;branch=z9hG4bK-a",
		  "SIP/2.0/UDP 127.0.0.1:5099;branch=z9hG4bK-a" },
		// A domain name or another address gets received (RFC 3261
		// §18.2.1), right after sent-by
		{ "SIP/2.0/UDP host.example;branch=z9hG4bK-a",
		  "SIP/2.0/UDP host.example;received=127.0.0.1;branch=z9hG4bK-a" },
		{ "SIP / 2.0 / UDP  192.0.2.1:5099 ;branch=z9hG4bK-a",
		  "SIP / 2.0 / UDP  192.0.2.1:5099;received=127.0.0.1 ;branch=z9hG4bK-a" },
		{ "SIP/2.0/UDP [2001:db8::1]:5099;branch=z9hG4bK-a",
		  "SIP/2.0/UDP [2001:db8::1]:5099;received=127.0.0.1;branch=z9hG4bK-a" },
		// A valueless rport gets the port, and received even for the
		// same address (RFC 3581 §4). Only the first one.
		{ "SIP/2.0/UDP 127.0.0.1:5099;rport;branch=z9hG4bK-a",
		  "SIP/2.0/UDP 127.0.0.1:5099;received=127.0.0.1;rport=PORT;branch=z9hG4bK-a" },
		{ "SIP/2.0/UDP 192.0.2.1;branch=z9hG4bK-a; RPORT ;rport",
		  "SIP/2.0/UDP 192.0.2.1;received=127.0.0.1;branch=z9hG4bK-a;rport=PORT;rport" },
		{ "SIP/2.0/UDP 192.0.2.1;rport=1;branch=z9hG4bK-a",
		  "SIP/2.0/UDP 192.0.2.1;received=127.0.0.1;rport=1;branch=z9hG4bK-a" },
		// The request's own received is replaced
		{ "SIP/2.0/UDP 192.0.2.1;received=192.0.2.9;branch=z9hG4bK-a",
		  "SIP/2.0/UDP 192.0.2.1;received=127.0.0.1;branch=z9hG4bK-a" },
		// Only the first via-parm changes, and quoted ; and , are kept
		{ "SIP/2.0/UDP 192.0.2.1;x=\";,\";rport, SIP/2.0/UDP 192.0.2.2;rport",
		  "SIP/2.0/UDP 192.0.2.1;received=127.0.0.1;x=\";,\";rport=PORT, SIP/2.0/UDP 192.0.2.2;rport" },
		// One that does not parse is echoed as it is
		{ "SIP/2.0/UDP", "SIP/2.0/UDP" },
		{ "SIP/2.0/UDP ;rport", "SIP/2.0/UDP ;rport" },
		{ "SIP/2.0/UDP [2001:db8::1;rport",
		  "SIP/2.0/UDP [2001:db8::1;rport" },
	};

	for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
		char request[512];
		int request_len = snprintf(
			request, sizeof(request),
			"OPTIONS sip:x SIP/2.0\r\nVia: %s\r\n"
			"Via: SIP/2.0/UDP 192.0.2.3;rport\r\n" ALL_BUT_VIA
			"\r\n",
			cases[i].via);
		assert_true(request_len > 0 &&
			    (size_t)request_len < sizeof(request));

		send_reply_roundtrip(request, (size_t)request_len, reply,
				     sizeof(reply));
		char const *port = strstr(cases[i].expected, "PORT");
		int port_at = port != NULL ?
				      (int)(port - cases[i].expected) :
				      (int)terminated_len(cases[i].expected,
							  sizeof(expected));
		int len = snprintf(expected, sizeof(expected), "\r\nVia: %.*s",
				   port_at, cases[i].expected);
		if (port != NULL) {
			len += snprintf(expected + len,
					sizeof(expected) - (size_t)len, "%u%s",
					roundtrip_port,
					port + sizeof("PORT") - 1);
		}
		snprintf(expected + len, sizeof(expected) - (size_t)len,
			 "\r\nVia: SIP/2.0/UDP 192.0.2.3;rport\r\n");
		assert_non_null(strstr(reply, expected));
	}
}

#undef LITERAL_REQUEST

void test_sip_send_reply_ignores_bytes_after_nul(void **state)
{
	(void)state; /* unused */

	// The event's copy ends at this NUL but packet_len is 1100. Run under
	// ASan or valgrind to catch an over-read.
	char request[1100] =
		"OPTIONS sip:x SIP/2.0\r\nCall-ID: has-nul\r\n" VIA_V FROM_F
			TO_T CSEQ_1 "\r\nA";
	// Where the initial text's NUL is, found before the rest is filled
	size_t nul = strnlen(request, sizeof(request));
	assert_true(nul + 1 < sizeof(request));
	char reply[2048];

	memset(request + nul + 1, 'B', sizeof(request) - nul - 1);
	send_reply_roundtrip(request, sizeof(request), reply, sizeof(reply));

	assert_non_null(strstr(reply, "Call-ID: has-nul"));
}

// Sends `request` to the daemon over UDP and reads the reply into `reply`.
// Returns the reply's length, or 0 if none came within 200 ms. The port it
// was sent from goes in `port` if that is not NULL.
static size_t daemon_udp_roundtrip(char const *request, size_t request_len,
				   char *reply, size_t reply_len,
				   unsigned short *port)
{
	int sock = socket(AF_INET, SOCK_DGRAM, 0);
	assert_true(sock >= 0);
	struct timeval timeout = { .tv_usec = 200000 };
	assert_int_equal(setsockopt(sock, SOL_SOCKET, SO_RCVTIMEO, &timeout,
				    sizeof(timeout)),
			 0);
	struct sockaddr_in addr = { 0 };
	addr.sin_family = AF_INET;
	addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
	socklen_t addr_len = sizeof(addr);
	assert_int_equal(bind(sock, (struct sockaddr *)&addr, sizeof(addr)), 0);
	assert_int_equal(getsockname(sock, (struct sockaddr *)&addr, &addr_len),
			 0);
	if (port != NULL) {
		*port = ntohs(addr.sin_port);
	}
	addr.sin_port = htons(atoi(SIP_DAEMON_PORT));

	assert_true(sendto(sock, request, request_len, 0,
			   (struct sockaddr *)&addr,
			   sizeof(addr)) == (ssize_t)request_len);
	memset(reply, 0, reply_len);
	ssize_t received = recv(sock, reply, reply_len - 1, 0);
	close(sock);
	return received > 0 ? (size_t)received : 0;
}

// Sends `request` to the daemon over TCP and waits until it closes the
// connection, which it does once it has read the request and our EOF
static void daemon_tcp_send(char const *request, size_t request_len)
{
	int sock = socket(AF_INET, SOCK_STREAM, 0);
	assert_true(sock >= 0);
	struct sockaddr_in daemon_addr = { 0 };
	daemon_addr.sin_family = AF_INET;
	daemon_addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
	daemon_addr.sin_port = htons(atoi(SIP_DAEMON_PORT));

	assert_int_equal(connect(sock, (struct sockaddr *)&daemon_addr,
				 sizeof(daemon_addr)),
			 0);
	assert_true(send(sock, request, request_len, 0) ==
		    (ssize_t)request_len);
	assert_int_equal(shutdown(sock, SHUT_WR), 0);
	char discard[64];
	while (recv(sock, discard, sizeof(discard), 0) > 0) {
	}
	close(sock);
}

// The daemon parses requests before answering, so these need real values
#define DAEMON_FROM_TO                                                         \
	"From: <sip:a@127.0.0.1>;tag=1\r\nTo: <sip:b@127.0.0.1>\r\n"
#define DAEMON_PROBE                                                           \
	"OPTIONS sip:x SIP/2.0\r\n"                                            \
	"Via: SIP/2.0/UDP 127.0.0.1:5099;branch=z9hG4bK-p\r\n" DAEMON_FROM_TO  \
	"Call-ID: probe\r\n" CSEQ_1 "\r\n"

// Runs the responsive C daemon, saving to `db_file`, in a child process so
// that an ASan report ends only the child. Returns once it answers.
static pid_t start_daemon(char const *db_file)
{
	// One left by a failed test would hold the port
	static pid_t last_daemon = 0;
	if (last_daemon > 0 && kill(last_daemon, SIGKILL) == 0) {
		waitpid(last_daemon, NULL, 0);
	}

	pid_t daemon = fork();
	assert_true(daemon >= 0);
	if (daemon == 0) {
		sentrypeer_config *config = sentrypeer_config_new();
		config->new_mode = false;
		config->sip_responsive_mode = true;
		util_copy_string(config->db_file, db_file, SENTRYPEER_PATH_MAX);
		sip_daemon_init(config); // Only returns on failure
		_exit(EXIT_FAILURE);
	}
	last_daemon = daemon;

	char reply[2048];
	size_t received = 0;
	for (int i = 0; i < 50 && received == 0; i++) {
		received = daemon_udp_roundtrip(DAEMON_PROBE,
						sizeof(DAEMON_PROBE) - 1, reply,
						sizeof(reply), NULL);
	}
	assert_true(received > 0);
	return daemon;
}

// Stops the daemon, asserting that it was still running
static void stop_daemon(pid_t daemon)
{
	int status = 0;
	assert_int_equal(kill(daemon, SIGTERM), 0);
	assert_int_equal(waitpid(daemon, &status, 0), daemon);
	assert_true(WIFSIGNALED(status) && WTERMSIG(status) == SIGTERM);
}

// Asserts that the daemon does not answer `request`: the first reply to
// arrive is the probe's
static void assert_daemon_no_reply(char const *request, size_t request_len)
{
	char reply[2048];

	assert_int_equal(daemon_udp_roundtrip(request, request_len, reply,
					      sizeof(reply), NULL),
			 0);
	assert_true(daemon_udp_roundtrip(DAEMON_PROBE, sizeof(DAEMON_PROBE) - 1,
					 reply, sizeof(reply), NULL) > 0);
	assert_non_null(strstr(reply, "Call-ID: probe\r\n"));
}

void test_sip_daemon_reads_full_buffer(void **state)
{
	(void)state; /* unused */

	// A request that fills the C daemon's 1024 byte receive buffer, so it
	// has no NUL. Run under ASan to catch an over-read.
	char request[1024];
	char const head[] =
		"OPTIONS sip:x SIP/2.0\r\n"
		"Via: SIP/2.0/UDP 127.0.0.1:5099;branch=z9hG4bK-f\r\n"
		"From: <sip:a@127.0.0.1>;tag=1\r\n"
		"To: <sip:b@127.0.0.1>\r\n"
		"Call-ID: full-buffer\r\n"
		"CSeq: 1 OPTIONS\r\n"
		"X-Pad: ";
	char const tail[] = "\r\n\r\n";
	memcpy(request, head, sizeof(head) - 1);
	memset(request + sizeof(head) - 1, 'a',
	       sizeof(request) - (sizeof(head) - 1) - (sizeof(tail) - 1));
	memcpy(request + sizeof(request) - (sizeof(tail) - 1), tail,
	       sizeof(tail) - 1);
	char reply[2048];

	pid_t daemon = start_daemon("test_full_buffer.db");
	daemon_tcp_send(request, sizeof(request));
	assert_true(daemon_udp_roundtrip(request, sizeof(request), reply,
					 sizeof(reply), NULL) > 0);
	assert_non_null(strstr(reply, "Call-ID: full-buffer\r\n"));

	// The parser is given every byte, so a NUL must not end the copy
	request[sizeof(head) - 1] = '\0';
	daemon_tcp_send(request, sizeof(request));
	daemon_udp_roundtrip(request, sizeof(request), reply, sizeof(reply),
			     NULL);
	request[sizeof(head) - 1] = 'a';
	assert_true(daemon_udp_roundtrip(request, sizeof(request), reply,
					 sizeof(reply), NULL) > 0);

	// An over-read under ASan would have ended the daemon already
	stop_daemon(daemon);
	remove("test_full_buffer.db");
}

void test_sip_daemon_via_source(void **state)
{
	(void)state; /* unused */

	// The advertised address and port differ from the sender's
	char const request[] =
		"OPTIONS sip:x SIP/2.0\r\n"
		"Via: SIP/2.0/UDP 192.0.2.1:5099;rport;branch=z9hG4bK-s\r\n"
		"Via: SIP/2.0/UDP 192.0.2.2:5070;branch=z9hG4bK-t\r\n" DAEMON_FROM_TO
		"Call-ID: via-source\r\n" CSEQ_1 "\r\n";
	char reply[2048];
	char expected[256];
	unsigned short port = 0;

	pid_t daemon = start_daemon("test_via_source.db");
	assert_true(daemon_udp_roundtrip(request, sizeof(request) - 1, reply,
					 sizeof(reply), &port) > 0);
	snprintf(expected, sizeof(expected),
		 "\r\nVia: SIP/2.0/UDP 192.0.2.1:5099;received=127.0.0.1"
		 ";rport=%u;branch=z9hG4bK-s\r\n"
		 "Via: SIP/2.0/UDP 192.0.2.2:5070;branch=z9hG4bK-t\r\n",
		 port);
	assert_non_null(strstr(reply, expected));
	stop_daemon(daemon);
	remove("test_via_source.db");
}

void test_sip_daemon_unanswered_packets(void **state)
{
	(void)state; /* unused */

	// The parser accepts these, but an ACK is never answered, and
	// headers not split by CRLF cannot be matched
	char const lf_ack[] =
		"\nACK sip:x SIP/2.0\r\n"
		"Via: SIP/2.0/UDP 127.0.0.1:5099;branch=z9hG4bK-a\r\n"
		"From: <sip:a@127.0.0.1>;tag=1\r\n"
		"To: <sip:b@127.0.0.1>;tag=2\r\n"
		"Call-ID: lf-ack\r\nCSeq: 1 ACK\r\n\r\n";
	char const lf_only[] =
		"OPTIONS sip:x SIP/2.0\n"
		"Via: SIP/2.0/UDP 127.0.0.1:5099;branch=z9hG4bK-l\n"
		"From: <sip:a@127.0.0.1>;tag=1\n"
		"To: <sip:b@127.0.0.1>\n"
		"Call-ID: lf-only\nCSeq: 1 OPTIONS\n\n";
	char const cr_only[] =
		"OPTIONS sip:x SIP/2.0\r"
		"Via: SIP/2.0/UDP 127.0.0.1:5099;branch=z9hG4bK-c\r"
		"From: <sip:a@127.0.0.1>;tag=1\r"
		"To: <sip:b@127.0.0.1>\r"
		"Call-ID: cr-only\rCSeq: 1 OPTIONS\r\r";

	pid_t daemon = start_daemon("test_unanswered.db");
	assert_daemon_no_reply(lf_ack, sizeof(lf_ack) - 1);
	assert_daemon_no_reply(lf_only, sizeof(lf_only) - 1);
	assert_daemon_no_reply(cr_only, sizeof(cr_only) - 1);
	stop_daemon(daemon);
	remove("test_unanswered.db");
}

void test_sip_daemon_replies_when_saving_fails(void **state)
{
	(void)state; /* unused */

	// The database cannot be opened, so no event is saved. A request that
	// parses is still answered (start_daemon() waits for that), and one
	// that does not is not.
	char const not_sip[] = "NOT A SIP REQUEST\r\n\r\n";

	pid_t daemon = start_daemon("/nonexistent/test_saving_fails.db");
	assert_daemon_no_reply(not_sip, sizeof(not_sip) - 1);
	stop_daemon(daemon);
}

#if HAVE_RUST != 0
// A Rust server with an event being saved, which waits on the reply to its
// WebHook POST
struct held_save {
	sentrypeer_config *config;
	int webhook;
	int client;
	int sip;
};

// Connects to the Rust TCP listener once it is up
static int connect_when_listening(void)
{
	struct sockaddr_in addr = { 0 };
	addr.sin_family = AF_INET;
	addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
	addr.sin_port = htons(atoi(SIP_DAEMON_PORT));
	for (int i = 0; i < 100; i++) {
		int sock = socket(AF_INET, SOCK_STREAM, 0);
		if (sock < 0) {
			return -1;
		}
		if (connect(sock, (struct sockaddr *)&addr, sizeof(addr)) ==
		    0) {
			return sock;
		}
		close(sock);
		usleep(50000);
	}
	return -1;
}

// No cmocka asserts, as this also runs in a forked child
static bool hold_save(struct held_save *held)
{
	held->webhook = socket(AF_INET, SOCK_STREAM, 0);
	struct sockaddr_in webhook_addr = { 0 };
	webhook_addr.sin_family = AF_INET;
	webhook_addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
	socklen_t addr_len = sizeof(webhook_addr);
	if (held->webhook < 0 ||
	    bind(held->webhook, (struct sockaddr *)&webhook_addr, addr_len) !=
		    0 ||
	    listen(held->webhook, 1) != 0 ||
	    getsockname(held->webhook, (struct sockaddr *)&webhook_addr,
			&addr_len) != 0) {
		return false;
	}

	held->config = sentrypeer_config_new();
	held->config->new_mode = true;
	// The Rust daemon only POSTs with OAuth2. A token means none is fetched.
	held->config->webhook_mode = true;
	held->config->oauth2_mode = true;
	held->config->oauth2_access_token = util_duplicate_string("test-token");
	snprintf(held->config->webhook_url, DNS_MAX_LENGTH + 1,
		 "http://127.0.0.1:%u/", ntohs(webhook_addr.sin_port));
	util_copy_string(held->config->db_file, "test_shutdown.db",
			 SENTRYPEER_PATH_MAX);
	remove("test_shutdown.db");
	if (run_sip_server(held->config) != EXIT_SUCCESS) {
		return false;
	}

	held->sip = connect_when_listening();
	if (held->sip < 0 ||
	    send(held->sip, DAEMON_PROBE, sizeof(DAEMON_PROBE) - 1, 0) !=
		    (ssize_t)(sizeof(DAEMON_PROBE) - 1)) {
		return false;
	}
	struct pollfd posted = { .fd = held->webhook, .events = POLLIN };
	if (poll(&posted, 1, 10000) != 1) {
		return false;
	}
	held->client = accept(held->webhook, NULL, NULL);
	return held->client >= 0;
}

static atomic_bool webhook_answered;

static void *answer_webhook_later(void *client)
{
	sleep(1);
	atomic_store(&webhook_answered, true);
	char const ok[] = "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";
	send(*(int *)client, ok, sizeof(ok) - 1, 0);
	return NULL;
}
#endif

void test_sip_daemon_shutdown_waits_for_saving(void **state)
{
	(void)state; /* unused */

#if HAVE_RUST != 0
	struct held_save held;
	assert_true(hold_save(&held));

	atomic_store(&webhook_answered, false);
	pthread_t answerer;
	assert_int_equal(pthread_create(&answerer, NULL, answer_webhook_later,
					&held.client),
			 0);
	assert_int_equal(sip_daemon_stop(held.config), EXIT_SUCCESS);

	// So the save had finished before the config could be freed
	assert_true(atomic_load(&webhook_answered));
	// and stopping again doesn't free the server twice
	assert_int_equal(sip_daemon_stop(held.config), EXIT_FAILURE);

	sentrypeer_config_destroy(&held.config);
	assert_int_equal(pthread_join(answerer, NULL), 0);
	close(held.client);
	close(held.sip);
	close(held.webhook);
	remove("test_shutdown.db");
#endif
}

void test_sip_daemon_shutdown_exits_after_grace(void **state)
{
	(void)state; /* unused */

#if HAVE_RUST != 0
	pid_t child = fork();
	assert_true(child >= 0);
	if (child == 0) {
		// Ends the child if shutdown hangs
		alarm(60);
		struct held_save held;
		if (!hold_save(&held)) {
			_exit(2);
		}
		// The WebHook never answers, so this shouldn't return
		sip_daemon_stop(held.config);
		sentrypeer_config_destroy(&held.config);
		_exit(EXIT_SUCCESS);
	}

	int status = 0;
	assert_int_equal(waitpid(child, &status, 0), child);
	assert_true(WIFEXITED(status));
	assert_int_equal(WEXITSTATUS(status), EXIT_FAILURE);
	remove("test_shutdown.db");
#endif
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
