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
use crate::sockaddr;
use libc::c_int;
use os_socketaddr::OsSocketAddr;
use socket2::{Domain, Socket, Type};
use std::ffi::CString;
use std::hash::{BuildHasher, RandomState};
use std::io;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::os::raw::c_char;
use std::sync::{Arc, LazyLock, mpsc};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt, WriteHalf};
use tokio::net::TcpListener;
use tokio::net::UdpSocket;
use tokio::sync::oneshot;
use tokio_rustls::{TlsAcceptor, rustls};

use crate::config::{SentryPeerConfig, create_certs, load_all_configs, load_certs, load_key};
use crate::tcp::handle_tcp_connection;
use crate::tls::handle_tls_connection;
use crate::udp::handle_udp_connection;

// Our C FFI functions
use crate::{sentrypeer_config, sip_log_event, sip_message_event_destroy, sip_message_event_new};

// Echo limits in bytes. The C path has the same ones.
const MAX_VALUE_LEN: usize = 255;
const MAX_CSEQ_LEN: usize = 63;
const MAX_VIA_LINES_LEN: usize = 511;

// The reply is built from the request's raw bytes, like the C path, so the
// limits and the echoed values do not depend on the bytes being valid UTF-8.

/// Trims spaces and tabs from the start of `bytes`.
fn trim_wsp_start(mut bytes: &[u8]) -> &[u8] {
    while let [b' ' | b'\t', rest @ ..] = bytes {
        bytes = rest;
    }
    bytes
}

/// Trims spaces and tabs from the end of `bytes`.
fn trim_wsp_end(mut bytes: &[u8]) -> &[u8] {
    while let [rest @ .., b' ' | b'\t'] = bytes {
        bytes = rest;
    }
    bytes
}

/// The lines of `bytes`, split at each CRLF.
fn crlf_lines(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut rest = Some(bytes);
    std::iter::from_fn(move || {
        let bytes = rest?;
        let Some(at) = bytes.windows(2).position(|w| w == b"\r\n") else {
            rest = None;
            return Some(bytes);
        };
        let (line, tail) = bytes.split_at(at);
        rest = tail.get(2..);
        Some(line)
    })
}

/// Compact form of a header name (RFC 3261 §7.3.3), or `None` if it has none.
fn compact_form(header_name: &str) -> Option<&'static str> {
    match header_name {
        "Via" => Some("v"),
        "From" => Some("f"),
        "To" => Some("t"),
        "Call-ID" => Some("i"),
        "Content-Length" => Some("l"),
        _ => None,
    }
}

/// Non-empty values of every `header_name` header, in order. Folded lines are
/// joined with one space. The compact form of the name also matches. The
/// headers end at the first blank line, so the body is never searched.
fn header_values(request: &[u8], header_name: &str) -> Vec<Vec<u8>> {
    let compact = compact_form(header_name);
    // Leading CRLFs are allowed (RFC 3261 §7.5)
    let lines: Vec<_> = crlf_lines(request)
        .skip_while(|l| l.is_empty())
        .take_while(|l| !l.is_empty())
        .collect();
    let mut values = Vec::new();
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i];
        i += 1;
        let Some(colon) = line.iter().position(|&b| b == b':') else {
            continue;
        };
        let (name, value) = line.split_at(colon);
        let name = trim_wsp_end(name);
        if !name.eq_ignore_ascii_case(header_name.as_bytes())
            && !compact.is_some_and(|c| name.eq_ignore_ascii_case(c.as_bytes()))
        {
            continue;
        }
        let mut unfolded = Vec::new();
        let mut ended = false;
        let mut piece = value.get(1..).unwrap_or_default();
        loop {
            // A stray CR or LF ends the whole value
            if !ended {
                let end = piece.iter().position(|b| matches!(b, b'\r' | b'\n'));
                ended = end.is_some();
                let piece = trim_wsp_end(trim_wsp_start(&piece[..end.unwrap_or(piece.len())]));
                if !unfolded.is_empty() && !piece.is_empty() {
                    unfolded.push(b' ');
                }
                unfolded.extend_from_slice(piece);
            }
            match lines.get(i) {
                Some(next) if matches!(next.first(), Some(b' ' | b'\t')) => {
                    piece = next;
                    i += 1;
                }
                _ => break,
            }
        }
        if !unfolded.is_empty() {
            values.push(unfolded);
        }
    }
    values
}

/// Keyed per process, so tags differ between runs.
static TAG_HASHER: LazyLock<RandomState> = LazyLock::new(RandomState::new);

/// A To tag that is the same for identical retransmissions of a request
/// within this process (RFC 3261 §8.2.6.2). The 32 bit tag is not a
/// cryptographic guarantee that it cannot be predicted.
fn to_tag(via: &[u8], call_id: &[u8], from: &[u8], cseq: &[u8]) -> String {
    let hash = TAG_HASHER.hash_one((via, call_id, from, cseq));
    format!("{:08x}", hash >> 32)
}

/// True if `to` has a `tag` header parameter. One inside the URI's angle
/// brackets or a quoted string is not. Whitespace is allowed around `;` and `=`.
fn to_has_tag(to: &[u8]) -> bool {
    let (mut in_quotes, mut in_uri, mut escaped) = (false, false, false);
    for (i, &c) in to.iter().enumerate() {
        if in_quotes {
            match c {
                _ if escaped => escaped = false,
                b'\\' => escaped = true,
                b'"' => in_quotes = false,
                _ => {}
            }
        } else if in_uri {
            in_uri = c != b'>';
        } else if c == b'"' {
            in_quotes = true;
        } else if c == b'<' {
            in_uri = true;
        } else if c == b';' {
            let param = trim_wsp_start(to.get(i + 1..).unwrap_or_default());
            if let Some((name, rest)) = param.split_at_checked(3)
                && name.eq_ignore_ascii_case(b"tag")
                && trim_wsp_start(rest).first() == Some(&b'=')
            {
                return true;
            }
        }
    }
    false
}

/// Splits `bytes` at the first `delim` outside a quoted string.
fn split_unquoted(bytes: &[u8], delim: u8) -> (&[u8], Option<&[u8]>) {
    let (mut in_quotes, mut escaped) = (false, false);
    for (i, &c) in bytes.iter().enumerate() {
        match c {
            _ if escaped => escaped = false,
            b'\\' if in_quotes => escaped = true,
            b'"' => in_quotes = !in_quotes,
            _ if c == delim && !in_quotes => return (&bytes[..i], Some(&bytes[i + 1..])),
            _ => {}
        }
    }
    (bytes, None)
}

/// Where the sent-by of a Via value ends, and its host without IPv6
/// brackets, or `None` if the value does not parse as sent-protocol LWS
/// sent-by (RFC 3261 §20.42).
fn via_sent_by(via: &[u8]) -> Option<(usize, &[u8])> {
    // sent-protocol is three tokens split by "/", with optional whitespace
    let mut rest = via;
    for _ in 0..2 {
        let token_len = rest
            .iter()
            .position(|b| matches!(b, b'/' | b' ' | b'\t'))
            .unwrap_or(rest.len());
        let after = trim_wsp_start(&rest[token_len..]);
        if token_len == 0 || after.first() != Some(&b'/') {
            return None;
        }
        rest = trim_wsp_start(&after[1..]);
    }
    let transport_len = rest.iter().position(|b| matches!(b, b' ' | b'\t'))?;
    let sent_by = trim_wsp_start(&rest[transport_len..]);
    let host_len = if sent_by.starts_with(b"[") {
        sent_by.iter().position(|&b| b == b']')? + 1
    } else {
        sent_by
            .iter()
            .position(|b| matches!(b, b':' | b';' | b',' | b' ' | b'\t'))
            .unwrap_or(sent_by.len())
    };
    if transport_len == 0 || host_len == 0 {
        return None;
    }
    let mut sent_by_len = host_len;
    if sent_by.get(host_len) == Some(&b':') {
        sent_by_len += 1 + sent_by[host_len + 1..]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
    }
    let host = &sent_by[..host_len];
    let host = host
        .strip_prefix(b"[")
        .and_then(|h| h.strip_suffix(b"]"))
        .unwrap_or(host);
    Some((via.len() - sent_by.len() + sent_by_len, host))
}

/// The top Via value with the request's source added: a `received`
/// parameter if the sent-by host is not the source address (RFC 3261
/// §18.2.1), and the source port in the first valueless `rport`, which also
/// needs `received` (RFC 3581 §4). A Via that does not parse is left as it
/// is. The C path does the same.
fn via_with_source(via: &[u8], source: SocketAddr) -> Vec<u8> {
    let Some((sent_by_end, host)) = via_sent_by(via) else {
        return via.to_vec();
    };
    let same_host = std::str::from_utf8(host)
        .ok()
        .and_then(|h| h.parse::<IpAddr>().ok())
        == Some(source.ip());

    // This via-parm's parameters end at an unquoted comma
    let (params, others) = split_unquoted(&via[sent_by_end..], b',');
    let (before, mut rest) = split_unquoted(params, b';');
    let mut kept = before.to_vec();
    let mut rport = false;
    while let Some(tail) = rest {
        let (param, next) = split_unquoted(tail, b';');
        rest = next;
        let (name, value) = split_unquoted(param, b'=');
        let name = trim_wsp_end(trim_wsp_start(name));
        if name.eq_ignore_ascii_case(b"received") {
            continue;
        }
        kept.push(b';');
        if !rport && name.eq_ignore_ascii_case(b"rport") && value.is_none() {
            rport = true;
            kept.extend(format!("rport={}", source.port()).as_bytes());
        } else {
            kept.extend(param);
        }
    }
    if same_host && !rport {
        return via.to_vec();
    }
    let others = others.map_or_else(Vec::new, |o| [b",", o].concat());
    [
        &via[..sent_by_end],
        format!(";received={}", source.ip()).as_bytes(),
        &kept,
        &others,
    ]
    .concat()
}

/// Builds a 200 OK that echoes the request's Via/From/To/Call-ID/CSeq
/// (RFC 3261 §8.2.6), with the request's source added to the top Via.
/// Returns `None`, so nothing is sent, for an ACK or a SIP response, as
/// neither is ever answered (RFC 3261 §17.2.1), and for a request that a
/// reply could not be matched to: one missing any of those headers or with
/// one over its echo limit.
pub fn build_sip_reply(request: &[u8], source: SocketAddr) -> Option<Vec<u8>> {
    // Like the C path, ignore everything after the first NUL
    let request = request.split(|&b| b == 0).next().unwrap_or_default();
    // Like the parser, skip any CRs and LFs before the start line
    let start = request
        .iter()
        .position(|b| !matches!(b, b'\r' | b'\n'))
        .unwrap_or(request.len());
    let start_line = &request[start..];
    // The SIP version is case-insensitive (RFC 3261 §7.1)
    let is_response = start_line
        .get(..4)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"SIP/"));
    if start_line.starts_with(b"ACK ") || is_response {
        return None;
    }
    let header = |name: &str, max_len: usize| {
        header_values(request, name)
            .into_iter()
            .next()
            .filter(|value| value.len() <= max_len)
    };

    // Echo the Vias in order (RFC 3261 §8.2.6.2). The limit counts the
    // request's own Via lines.
    let mut via = Vec::new();
    let mut request_via_len = 0;
    for (n, value) in header_values(request, "Via").into_iter().enumerate() {
        request_via_len += b"Via: \r\n".len() + value.len();
        if value.len() > MAX_VALUE_LEN || request_via_len > MAX_VIA_LINES_LEN {
            return None;
        }
        let value = if n == 0 {
            via_with_source(&value, source)
        } else {
            value
        };
        via.extend([b"Via: ", value.as_slice(), b"\r\n"].concat());
    }
    if via.is_empty() {
        return None;
    }
    let from = header("From", MAX_VALUE_LEN)?;
    let to = header("To", MAX_VALUE_LEN)?;
    let call_id = header("Call-ID", MAX_VALUE_LEN)?;
    let cseq = header("CSeq", MAX_CSEQ_LEN)?;

    // A final response needs a To tag (RFC 3261 §8.2.6.2)
    let tag = if to_has_tag(&to) {
        String::new()
    } else {
        format!(";tag={}", to_tag(&via, &call_id, &from, &cseq))
    };

    Some(
        [
            b"SIP/2.0 200 OK\r\n",
            via.as_slice(),
            b"Call-ID: ",
            &call_id,
            b"\r\nFrom: ",
            &from,
            b"\r\nTo: ",
            &to,
            tag.as_bytes(),
            b"\r\nCSeq: ",
            &cseq,
            b"\r\n",
            REPLY_TAIL.as_bytes(),
        ]
        .concat(),
    )
}

/// The headers and blank line that end every reply.
const REPLY_TAIL: &str = "Accept: application/sdp, application/dialog-info+xml, application/simple-message-summary, application/xpidf+xml, application/cpim-pidf+xml, application/pidf+xml, application/pidf+xml, application/dialog-info+xml, application/simple-message-summary, message/sipfrag;version=2.0\r\n\
     Allow: OPTIONS, SUBSCRIBE, NOTIFY, PUBLISH, INVITE, ACK, BYE, CANCEL, UPDATE, PRACK, REGISTER, REFER, MESSAGE\r\n\
     Supported: 100rel, timer, replaces, norefersub\r\n\
     Accept-Encoding: text/plain\r\n\
     Accept-Language: en\r\n\
     Server: FPBX-17.0.32(22.6.0)\r\n\
     Content-Length:  0\r\n\r\n";

/// The longest request read from a TCP or TLS stream. A longer one is
/// logged as far as it was read, but not answered.
pub const MAX_STREAM_MESSAGE_LEN: usize = 64 * 1024;

/// How long a TCP or TLS client has for the TLS handshake, and then to send
/// a whole request
pub const STREAM_TIMEOUT: Duration = Duration::from_secs(10);

/// The body length of a request whose headers are complete: its
/// Content-Length, or 0 if it has none. `None` if it is not a number, or
/// its Content-Length headers disagree.
fn content_length(headers: &[u8]) -> Option<usize> {
    let mut length = None;
    for value in header_values(headers, "Content-Length") {
        if !value.iter().all(u8::is_ascii_digit) {
            return None;
        }
        let value = std::str::from_utf8(&value).ok()?.parse::<usize>().ok()?;
        if length.is_some_and(|length| length != value) {
            return None;
        }
        length = Some(value);
    }
    Some(length.unwrap_or(0))
}

/// Reads one request from a stream into `buf`: its headers up to the blank
/// line, then Content-Length bytes of body (RFC 3261 §18.3). Returns true if
/// `buf` then holds exactly one whole request, and false if the stream
/// ended or failed first, the request would be longer than `max_len`, or
/// its Content-Length is not valid. `buf` keeps whatever was read.
pub async fn read_sip_message<R>(reader: &mut R, buf: &mut Vec<u8>, max_len: usize) -> bool
where
    R: AsyncRead + Unpin,
{
    let mut chunk = [0; 4096];
    // Where the start line begins, and where to look for the blank line
    // next, so each byte is scanned once
    let mut start = 0;
    let mut searched = 0;
    let mut len = None;
    loop {
        if len.is_none() {
            // CRLFs before the start line are ignored (RFC 3261 §7.5)
            start += buf[start..]
                .iter()
                .position(|b| !matches!(b, b'\r' | b'\n'))
                .unwrap_or(buf.len() - start);
            let from = searched.max(start);
            if let Some(at) = buf[from..].windows(4).position(|w| w == b"\r\n\r\n") {
                let headers_end = from + at + 4;
                len = content_length(&buf[..headers_end])
                    .and_then(|body_len| headers_end.checked_add(body_len))
                    .filter(|&len| len <= max_len);
                if len.is_none() {
                    return false;
                }
            } else if buf.len() >= max_len {
                return false;
            } else {
                searched = buf.len().saturating_sub(3);
            }
        }
        if let Some(len) = len
            && buf.len() >= len
        {
            buf.truncate(len);
            return true;
        }
        let want = chunk.len().min(max_len - buf.len());
        match reader.read(&mut chunk[..want]).await {
            Ok(0) | Err(_) => return false,
            Ok(read) => buf.extend_from_slice(&chunk[..read]),
        }
    }
}

// Allow any type that implements AsyncWriteExt so we can use tokio::net::TcpStream for TCP
// and tokio_rustls::TlsStream<tokio::net::TcpStream> for TLS, e.g. WriteHalf<TlsStream<TcpStream>
pub async fn gen_sip_reply<T>(mut writer: WriteHalf<T>, request: &[u8], source: SocketAddr)
where
    T: AsyncWriteExt,
{
    let Some(reply) = build_sip_reply(request, source) else {
        return;
    };
    // Shutting down flushes the reply, and ends a TLS session cleanly
    if let Err(err) = writer.write_all(&reply).await {
        eprintln!("Failed to write SIP reply: {err}");
    } else if let Err(err) = writer.shutdown().await {
        eprintln!("Failed to shut down after the SIP reply: {err}");
    }
}

async fn setup_tcp_listener(addr_str: &str) -> io::Result<TcpListener> {
    TcpListener::bind(addr_str).await
}

fn setup_udp_socket(addr_str: &str) -> io::Result<UdpSocket> {
    let addr = addr_str
        .parse::<SocketAddr>()
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;

    let socket = Socket::new(Domain::IPV4, Type::DGRAM, None)?;
    socket.set_reuse_address(true)?;
    socket.set_nonblocking(true)?;
    socket.bind(&addr.into())?;
    UdpSocket::from_std(socket.into())
}

fn resolve_socket_addr(addr_str: &str) -> io::Result<SocketAddr> {
    addr_str
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| io::Error::from(io::ErrorKind::AddrNotAvailable))
}

fn setup_tls_acceptor(
    config: &crate::config::Config,
    debug_mode: bool,
    verbose_mode: bool,
) -> io::Result<TlsAcceptor> {
    // if certs don't exist, create our default ones
    if !config.cert.exists() || !config.key.exists() {
        if debug_mode || verbose_mode {
            eprintln!("Can't find any TLS certs, so creating default cert.pem and key.pem...");
        }

        if let Err(err) = create_certs() {
            return Err(io::Error::other(format!(
                "Failed to create TLS cert and key: {err}"
            )));
        }
    }

    let certs = load_certs(&config.cert).map_err(|err| {
        io::Error::other(format!(
            "Failed to load TLS cert at {:?}: {err}. Please set SENTRYPEER_CERT or use -c",
            config.cert
        ))
    })?;

    let key = load_key(&config.key).map_err(|err| {
        io::Error::other(format!(
            "Failed to load TLS key at {:?}: {err}. Please set SENTRYPEER_KEY or use -k",
            config.key
        ))
    })?;

    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let server_config = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err))?;

    Ok(TlsAcceptor::from(Arc::new(server_config)))
}

/// What shutdown_sip() needs to stop the server started by run_sip_server()
struct SipServer {
    shutdown: oneshot::Sender<String>,
    /// Disconnected once nothing on the server's runtime can run
    stopped: mpsc::Receiver<()>,
    thread: std::thread::JoinHandle<()>,
}

/// How long shutdown waits for SIP work in progress, such as saving an event
/// or POSTing it to a WebHook, before ending the process
const SHUTDOWN_GRACE: Duration = Duration::from_secs(10);

/// Runs `serve` on `rt`, then stops `rt`: that ends the listeners and waits
/// for saves already started. A queued save either runs first or never does.
fn run_until_stopped(
    rt: tokio::runtime::Runtime,
    stopped: mpsc::Sender<()>,
    serve: impl Future<Output = ()>,
) {
    // Declared first so it is dropped after `rt`, even on a panic
    let _stopped = stopped;
    let rt = rt;
    rt.block_on(serve);
    drop(rt);
}

impl SipServer {
    /// Stops the server, waiting up to `grace` for SIP work in progress. If
    /// any is still running then, the process exits instead of returning, as
    /// the caller goes on to free the C config and DHT that work uses.
    fn stop(self, grace: Duration) -> i32 {
        // The runtime has already stopped if sending fails
        if self
            .shutdown
            .send(String::from("Please shutdown :-)"))
            .is_err()
        {
            eprintln!("Failed to send message to tokio runtime to shutdown");
        }
        if matches!(
            self.stopped.recv_timeout(grace),
            Err(mpsc::RecvTimeoutError::Timeout)
        ) {
            exit_now();
        }
        if self.thread.join().is_err() {
            eprintln!("The SIP server thread panicked");
            return libc::EXIT_FAILURE;
        }
        libc::EXIT_SUCCESS
    }
}

/// Ends the process without running exit handlers or returning to code that
/// frees what SIP work still uses. Events still being saved are lost.
fn exit_now() -> ! {
    let msg = b"SIP work still running after the shutdown grace period, exiting now\n";
    let mut stderr = libc::pollfd {
        fd: libc::STDERR_FILENO,
        events: libc::POLLOUT,
        revents: 0,
    };
    unsafe {
        // Skip the message rather than wait on a full stderr pipe
        if libc::poll(&mut stderr, 1, 0) == 1 {
            libc::write(libc::STDERR_FILENO, msg.as_ptr().cast(), msg.len());
        }
        libc::_exit(libc::EXIT_FAILURE)
    }
}

/// # Safety
///
/// Nothing is done with the `sentrypeer_config` pointer, it's treated read-only.
///
/// A default multi-threaded tokio runtime that listens for incoming TLS connections.
#[unsafe(no_mangle)]
pub(crate) extern "C" fn run_sip_server(sentrypeer_c_config: *mut sentrypeer_config) -> i32 {
    if sentrypeer_c_config.is_null() {
        eprintln!("sentrypeer_c_config is null.");
        return libc::EXIT_FAILURE;
    }

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .thread_name("tls_tokio_runtime")
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("Failed to build Tokio runtime: {err}");
            return libc::EXIT_FAILURE;
        }
    };
    // Create a oneshot channel to send a message to tokio runtime to shutdown
    let (tx, rx) = oneshot::channel::<String>();
    let (stopped_tx, stopped) = mpsc::channel();

    let sentrypeer_config = SentryPeerConfig {
        p: sentrypeer_c_config,
    };

    // Launch our Tokio runtime from a new thread so we can exit this function
    let thread_builder = std::thread::Builder::new().name("sentrypeer_std_thread".to_string());

    let debug_mode = (unsafe { *sentrypeer_config.p }).debug_mode;
    let verbose_mode = (unsafe { *sentrypeer_config.p }).verbose_mode;

    let thread = match thread_builder.spawn(move || {
        run_until_stopped(rt, stopped_tx, async move {
            let config = load_all_configs(sentrypeer_config);

            // TCP
            let tcp_listener = match setup_tcp_listener("0.0.0.0:5060").await {
                Ok(l) => l,
                Err(err) => {
                    eprintln!("TCP: Failed to bind to address: {err}");
                    return;
                }
            };
            let addr = match tcp_listener.local_addr() {
                Ok(a) => a,
                Err(err) => {
                    eprintln!("TCP: Failed to get local address: {err}");
                    return;
                }
            };

            if debug_mode || verbose_mode {
                eprintln!("Listening for incoming TCP connections...");
            }

            tokio::spawn(async move {
                loop {
                    let (stream, peer_addr) = match tcp_listener.accept().await {
                        Ok(conn) => conn,
                        Err(err) => {
                            eprintln!("TCP: Failed to accept connection: {err}");
                            continue;
                        }
                    };

                    if debug_mode || verbose_mode {
                        eprintln!("Accepted TCP connection from: {peer_addr}");
                    }

                    tokio::spawn(async move {
                        match handle_tcp_connection(stream, sentrypeer_config, peer_addr, addr)
                            .await
                        {
                            Ok(()) => libc::EXIT_SUCCESS,
                            Err(err) => {
                                eprintln!("Failed to handle TCP connection: {err}");
                                libc::EXIT_FAILURE
                            }
                        }
                    });
                }
            });

            // UDP
            let udp_socket = match setup_udp_socket("0.0.0.0:5060") {
                Ok(s) => s,
                Err(err) => {
                    eprintln!("UDP: Failed to setup socket: {err}");
                    return;
                }
            };
            let addr = match udp_socket.local_addr() {
                Ok(a) => a,
                Err(err) => {
                    eprintln!("UDP: Failed to get local address: {err}");
                    return;
                }
            };

            if debug_mode || verbose_mode {
                eprintln!("Listening for incoming UDP connections...");
            }
            let arc_socket = Arc::new(udp_socket);

            tokio::spawn(async move {
                loop {
                    let mut buf = [0; 1024];
                    let (bytes_read, peer_addr) = match arc_socket.recv_from(&mut buf).await {
                        Ok(res) => res,
                        Err(err) => {
                            eprintln!("UDP: Failed to receive packet: {err}");
                            continue;
                        }
                    };
                    let socket = arc_socket.clone();

                    // https://github.com/tokio-rs/tokio/discussions/3755#discussioncomment-702928
                    // UdpSocket docs: This type does not provide a split method, because
                    // this functionality can be achieved by instead wrapping the socket
                    // in an [Arc]
                    tokio::spawn(async move {
                        match handle_udp_connection(
                            peer_addr,
                            &mut buf,
                            bytes_read,
                            socket,
                            sentrypeer_config,
                            addr,
                        )
                        .await
                        {
                            Ok(()) => libc::EXIT_SUCCESS,
                            Err(err) => {
                                eprintln!("Failed to handle UDP connection: {err}");
                                libc::EXIT_FAILURE
                            }
                        }
                    });
                }
            });

            // TLS
            let addr = match resolve_socket_addr(&config.tls_listen_address) {
                Ok(a) => a,
                Err(err) => {
                    eprintln!(
                        "TLS: Failed to resolve address {}: {err}",
                        config.tls_listen_address
                    );
                    return;
                }
            };

            let tls_acceptor = match setup_tls_acceptor(&config, debug_mode, verbose_mode) {
                Ok(a) => a,
                Err(err) => {
                    eprintln!("TLS: Failed to setup TLS acceptor: {err}");
                    return;
                }
            };

            let tls_listener = match TcpListener::bind(addr).await {
                Ok(l) => l,
                Err(err) => {
                    eprintln!("TLS: Failed to bind to address: {err}");
                    return;
                }
            };

            if debug_mode || verbose_mode {
                eprintln!("Listening for incoming TLS connections...");
            }

            tokio::spawn(async move {
                loop {
                    let (stream, peer_addr) = match tls_listener.accept().await {
                        Ok(conn) => conn,
                        Err(err) => {
                            eprintln!("TLS: Failed to accept connection: {err}");
                            continue;
                        }
                    };
                    let acceptor = tls_acceptor.clone();

                    if debug_mode || verbose_mode {
                        eprintln!("Accepted TLS connection from: {peer_addr}");
                    }

                    tokio::spawn(async move {
                        match handle_tls_connection(
                            stream,
                            acceptor,
                            sentrypeer_config,
                            peer_addr,
                            addr,
                        )
                        .await
                        {
                            Ok(()) => libc::EXIT_SUCCESS,
                            Err(err) => {
                                eprintln!("Failed to handle TLS connection: {err}");
                                libc::EXIT_FAILURE
                            }
                        }
                    });
                }
            });

            match rx.await {
                Ok(msg) => {
                    if debug_mode || verbose_mode {
                        eprintln!("Tokio received a oneshot message to shutdown: {msg:?}");
                    }
                }
                Err(_) => {
                    eprintln!("Failed to receive message to shutdown.");
                }
            }
        });
    }) {
        Ok(handle) => handle,
        Err(err) => {
            eprintln!("Failed to spawn server thread: {err}");
            return libc::EXIT_FAILURE;
        }
    };

    unsafe {
        (*sentrypeer_c_config).sip_channel = Box::into_raw(Box::new(SipServer {
            shutdown: tx,
            stopped,
            thread,
        })) as *mut libc::c_void;
    }

    libc::EXIT_SUCCESS
}

/// # Safety
///
/// Shutdown the tokio runtime. `sentrypeer_c_config` must be the config given
/// to run_sip_server(), and not be stopped from two threads at once.
///
/// Waits up to `SHUTDOWN_GRACE` for SIP work in progress, then ends the
/// process if any is left, so the caller can free the config and DHT once
/// this returns.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn shutdown_sip(sentrypeer_c_config: *const sentrypeer_config) -> i32 {
    if sentrypeer_c_config.is_null() {
        eprintln!("sentrypeer_c_config is null.");
        return libc::EXIT_FAILURE;
    }

    unsafe {
        // Taken, so stopping again fails instead of freeing it twice
        let sip_channel = std::mem::replace(
            &mut (*sentrypeer_c_config.cast_mut()).sip_channel,
            std::ptr::null_mut(),
        );
        if sip_channel.is_null() {
            eprintln!("sentrypeer_c_config.sip_channel is null.");
            return libc::EXIT_FAILURE;
        }

        Box::from_raw(sip_channel.cast::<SipServer>()).stop(SHUTDOWN_GRACE)
    }
}

/// A `CString` can't hold an interior NUL, so swap NULs for `.` instead of
/// dropping the packet. Every other byte is kept as it is, so the parser gets
/// the packet at its original length.
fn packet_to_cstring(buf: &[u8]) -> Option<CString> {
    let bytes: Vec<u8> = buf.iter().map(|&b| if b == 0 { b'.' } else { b }).collect();
    CString::new(bytes).ok()
}

/// Logs a packet. Returns `EXIT_SUCCESS`, `EXIT_FAILURE` if it could not be
/// parsed, or `SIP_LOG_EVENT_NOT_SAVED` if it was parsed but not saved.
/// Saving can wait on the database lock or a webhook, so it runs on a
/// blocking thread.
pub async fn log_sip_packet(
    sentrypeer_c_config: SentryPeerConfig,
    buf: Vec<u8>,
    bytes_read: usize,
    peer_addr: SocketAddr,
    listen_addr: SocketAddr,
    transport_type: &'static str,
) -> i32 {
    tokio::task::spawn_blocking(move || {
        log_sip_packet_blocking(
            sentrypeer_c_config,
            buf,
            bytes_read,
            peer_addr,
            listen_addr,
            transport_type,
        )
    })
    .await
    .unwrap_or(libc::EXIT_FAILURE)
}

fn log_sip_packet_blocking(
    sentrypeer_c_config: SentryPeerConfig,
    buf: Vec<u8>,
    bytes_read: usize,
    peer_addr: SocketAddr,
    listen_addr: SocketAddr,
    transport_type: &str,
) -> i32 {
    let mut peer_addr_c: OsSocketAddr = peer_addr.into();
    let sentrypeer_c_config = sentrypeer_c_config.p;

    // To free on our side
    // https://doc.rust-lang.org/std/ffi/struct.CString.html#method.into_raw
    let Some(packet_c_str) = packet_to_cstring(&buf[..bytes_read]) else {
        return libc::EXIT_FAILURE;
    };
    let packet_ptr = packet_c_str.into_raw();

    let Ok(transport_type_c_str) = CString::new(transport_type) else {
        unsafe {
            clean_up_sip_message(
                packet_ptr,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
        };
        return libc::EXIT_FAILURE;
    };
    let transport_type_ptr = transport_type_c_str.into_raw();

    let Ok(client_ip_addr_c_str) = CString::new(peer_addr.to_string()) else {
        unsafe {
            clean_up_sip_message(
                packet_ptr,
                transport_type_ptr,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
        };
        return libc::EXIT_FAILURE;
    };
    let client_ip_addr_ptr = client_ip_addr_c_str.into_raw();

    let Ok(dest_ip_addr_c_str) = CString::new(listen_addr.to_string()) else {
        unsafe {
            clean_up_sip_message(
                packet_ptr,
                transport_type_ptr,
                client_ip_addr_ptr,
                std::ptr::null_mut(),
            );
        };
        return libc::EXIT_FAILURE;
    };
    let dest_ip_addr_ptr = dest_ip_addr_c_str.into_raw();

    let client_ip_addr_len = match peer_addr_c.len().try_into() {
        Ok(len) => len,
        Err(_) => {
            unsafe {
                clean_up_sip_message(
                    packet_ptr,
                    transport_type_ptr,
                    client_ip_addr_ptr,
                    dest_ip_addr_ptr,
                );
            }
            return libc::EXIT_FAILURE;
        }
    };

    unsafe {
        // https://doc.rust-lang.org/std/primitive.pointer.html
        let mut sip_message = sip_message_event_new(
            // packet from stream
            packet_ptr,
            // packet length
            bytes_read,
            // socket (can be anything)
            c_int::from(0),
            // transport_type
            transport_type_ptr,
            // client_ip_addr
            peer_addr_c.as_mut_ptr() as *mut sockaddr,
            // client_ip_addr_str
            client_ip_addr_ptr,
            // client_ip_addr_len
            client_ip_addr_len,
            // dest_ip_addr_str
            dest_ip_addr_ptr,
        );

        let logged = sip_log_event(sentrypeer_c_config, sip_message);
        if logged != libc::EXIT_SUCCESS {
            eprintln!("Failed to log SIP message event");

            // Clean up
            clean_up_sip_message(
                packet_ptr,
                transport_type_ptr,
                client_ip_addr_ptr,
                dest_ip_addr_ptr,
            );

            // Since we're managing the memory on the Rust side for the parts we'd
            // normally free on the C side, we need to set these pointers to null.
            // We only `free` in `sip_message_event_destroy` if they are not null.
            // Alternatively, we could just use `util_duplicate_string` and create
            // CStr on the Rust side.
            (*sip_message).packet = std::ptr::null_mut();
            (*sip_message).transport_type = std::ptr::null_mut();
            (*sip_message).client_ip_addr_str = std::ptr::null_mut();
            (*sip_message).dest_ip_addr_str = std::ptr::null_mut();
            sip_message_event_destroy(&mut sip_message);

            return logged;
        }

        // Clean up
        clean_up_sip_message(
            packet_ptr,
            transport_type_ptr,
            client_ip_addr_ptr,
            dest_ip_addr_ptr,
        );
        // Since we're managing the memory on the Rust side for the parts we'd
        // normally free on the C side, we need to set these pointers to null.
        // We only `free` in `sip_message_event_destroy` if they are not null.
        // Alternatively, we could just use `util_duplicate_string` and create
        // CStr on the Rust side.
        (*sip_message).packet = std::ptr::null_mut();
        (*sip_message).transport_type = std::ptr::null_mut();
        (*sip_message).client_ip_addr_str = std::ptr::null_mut();
        (*sip_message).dest_ip_addr_str = std::ptr::null_mut();
        sip_message_event_destroy(&mut sip_message);

        libc::EXIT_SUCCESS
    }
}

unsafe fn clean_up_sip_message(
    packet_ptr: *mut c_char,
    transport_type_ptr: *mut c_char,
    client_ip_addr_ptr: *mut c_char,
    dest_ip_addr_ptr: *mut c_char,
) {
    unsafe {
        if !packet_ptr.is_null() {
            let _ = CString::from_raw(packet_ptr);
        }
        if !transport_type_ptr.is_null() {
            let _ = CString::from_raw(transport_type_ptr);
        }
        if !client_ip_addr_ptr.is_null() {
            let _ = CString::from_raw(client_ip_addr_ptr);
        }
        if !dest_ip_addr_ptr.is_null() {
            let _ = CString::from_raw(dest_ip_addr_ptr);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{sentrypeer_config_destroy, sentrypeer_config_new};

    use std::collections::VecDeque;
    use std::net::Ipv4Addr;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::task::{Context, Poll};
    use tokio::io::ReadBuf;

    /// Where the test requests come from
    const SOURCE: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 40000);

    // Headers a reply needs, to complete the requests below. Values that are
    // not SIP Vias are echoed as they are.
    const VIA_V: &str = "Via: v\r\n";
    const ALL_BUT_VIA: &str = "From: f\r\nTo: t\r\nCall-ID: c\r\nCSeq: 1 OPTIONS\r\n";

    fn reply_for(request: &[u8]) -> String {
        String::from_utf8_lossy(&build_sip_reply(request, SOURCE).unwrap_or_default()).into_owned()
    }

    /// Reply to an OPTIONS request with `headers`, then a Via, From, To,
    /// Call-ID and CSeq. The first value of each counts, so `headers` can
    /// set any but the Via.
    fn reply_with(headers: &str) -> String {
        reply_for(format!("OPTIONS sip:x SIP/2.0\r\n{headers}{VIA_V}{ALL_BUT_VIA}\r\n").as_bytes())
    }

    /// The same, with the Vias in `headers` only
    fn reply_with_vias(headers: &str) -> String {
        reply_for(format!("OPTIONS sip:x SIP/2.0\r\n{headers}{ALL_BUT_VIA}\r\n").as_bytes())
    }

    #[test]
    fn test_reply_correlates_headers() {
        let reply = reply_for(
            b"OPTIONS sip:1000@127.0.0.1 SIP/2.0\r\n\
              Via: SIP/2.0/UDP 0.0.0.0:55123;branch=z9hG4bK-x\r\n\
              From: <sip:probe@0.0.0.0>;tag=abc\r\n\
              To: <sip:1000@127.0.0.1>\r\n\
              Call-ID: call-id-1\r\n\
              CSeq: 42 OPTIONS\r\n\r\n",
        );

        assert!(reply.starts_with("SIP/2.0 200 OK\r\n"));
        for line in [
            // The sent-by host is not the source address (RFC 3261 §18.2.1)
            "Via: SIP/2.0/UDP 0.0.0.0:55123;received=127.0.0.1;branch=z9hG4bK-x",
            "From: <sip:probe@0.0.0.0>;tag=abc",
            "Call-ID: call-id-1",
            "CSeq: 42 OPTIONS",
            "Server: FPBX-17.0.32(22.6.0)",
        ] {
            assert!(reply.contains(&format!("{line}\r\n")), "{line}");
        }
        assert!(reply.contains("To: <sip:1000@127.0.0.1>;tag="));
        // A blank line ends the headers (RFC 3261 §7)
        assert!(reply.ends_with("Content-Length:  0\r\n\r\n"));
    }

    #[test]
    fn test_unanswered_packets() {
        // Each is a whole request but for what keeps it from being answered
        let all = format!("{VIA_V}{ALL_BUT_VIA}\r\n");
        let unanswered = [
            String::new(),
            "\r\n".to_string(),
            "\r\n\r\n".to_string(),
            "not a SIP request at all".to_string(),
            // An ACK or a response (RFC 3261 §17.2.1), after any CRs and LFs
            format!("ACK sip:x SIP/2.0\r\n{all}"),
            format!("\r\nACK sip:x SIP/2.0\r\n{all}"),
            format!("\nACK sip:x SIP/2.0\r\n{all}"),
            format!("\r\r\nACK sip:x SIP/2.0\r\n{all}"),
            format!("SIP/2.0 200 OK\r\n{all}"),
            format!("sip/2.0 200 OK\r\n{all}"),
            // Headers a reply cannot be matched without
            format!("OPTIONS sip:x SIP/2.0\r\n{ALL_BUT_VIA}\r\n"),
            "OPTIONS sip:x SIP/2.0\r\nVia: v\r\nTo: t\r\nCall-ID: c\r\nCSeq: 1 OPTIONS\r\n\r\n"
                .to_string(),
            "OPTIONS sip:x SIP/2.0\r\nVia: v\r\nFrom: f\r\nCall-ID: c\r\nCSeq: 1 OPTIONS\r\n\r\n"
                .to_string(),
            "OPTIONS sip:x SIP/2.0\r\nVia: v\r\nFrom: f\r\nTo: t\r\nCSeq: 1 OPTIONS\r\n\r\n"
                .to_string(),
            "OPTIONS sip:x SIP/2.0\r\nVia: v\r\nFrom: f\r\nTo: t\r\nCall-ID: c\r\n\r\n".to_string(),
            // Headers not split by CRLF are not found (RFC 3261 §7)
            "OPTIONS sip:x SIP/2.0\nVia: v\nFrom: f\nTo: t\nCall-ID: c\nCSeq: 1 OPTIONS\n\n"
                .to_string(),
            "OPTIONS sip:x SIP/2.0\rVia: v\rFrom: f\rTo: t\rCall-ID: c\rCSeq: 1 OPTIONS\r\r"
                .to_string(),
        ];
        for packet in unanswered {
            assert!(
                build_sip_reply(packet.as_bytes(), SOURCE).is_none(),
                "{packet:?}"
            );
        }
    }

    #[test]
    fn test_reply_via_source() {
        let cases = [
            // The sent-by host is the source, so nothing is added
            (
                "SIP/2.0/UDP 127.0.0.1:5099;branch=z9hG4bK-a",
                "SIP/2.0/UDP 127.0.0.1:5099;branch=z9hG4bK-a",
            ),
            // A domain name or another address gets received (RFC 3261
            // §18.2.1), right after sent-by
            (
                "SIP/2.0/UDP host.example;branch=z9hG4bK-a",
                "SIP/2.0/UDP host.example;received=127.0.0.1;branch=z9hG4bK-a",
            ),
            (
                "SIP / 2.0 / UDP  192.0.2.1:5099 ;branch=z9hG4bK-a",
                "SIP / 2.0 / UDP  192.0.2.1:5099;received=127.0.0.1 ;branch=z9hG4bK-a",
            ),
            (
                "SIP/2.0/UDP [2001:db8::1]:5099;branch=z9hG4bK-a",
                "SIP/2.0/UDP [2001:db8::1]:5099;received=127.0.0.1;branch=z9hG4bK-a",
            ),
            // A valueless rport gets the port, and received even for the
            // same address (RFC 3581 §4). Only the first one.
            (
                "SIP/2.0/UDP 127.0.0.1:5099;rport;branch=z9hG4bK-a",
                "SIP/2.0/UDP 127.0.0.1:5099;received=127.0.0.1;rport=40000;branch=z9hG4bK-a",
            ),
            (
                "SIP/2.0/UDP 192.0.2.1;branch=z9hG4bK-a; RPORT ;rport",
                "SIP/2.0/UDP 192.0.2.1;received=127.0.0.1;branch=z9hG4bK-a;rport=40000;rport",
            ),
            (
                "SIP/2.0/UDP 192.0.2.1;rport=1;branch=z9hG4bK-a",
                "SIP/2.0/UDP 192.0.2.1;received=127.0.0.1;rport=1;branch=z9hG4bK-a",
            ),
            // The request's own received is replaced
            (
                "SIP/2.0/UDP 192.0.2.1;received=192.0.2.9;branch=z9hG4bK-a",
                "SIP/2.0/UDP 192.0.2.1;received=127.0.0.1;branch=z9hG4bK-a",
            ),
            // Only the first via-parm changes, and quoted ; and , are kept
            (
                "SIP/2.0/UDP 192.0.2.1;x=\";,\";rport, SIP/2.0/UDP 192.0.2.2;rport",
                "SIP/2.0/UDP 192.0.2.1;received=127.0.0.1;x=\";,\";rport=40000, SIP/2.0/UDP 192.0.2.2;rport",
            ),
            // One that does not parse is echoed as it is
            ("SIP/2.0/UDP", "SIP/2.0/UDP"),
            ("SIP/2.0/UDP ;rport", "SIP/2.0/UDP ;rport"),
            (
                "SIP/2.0/UDP [2001:db8::1;rport",
                "SIP/2.0/UDP [2001:db8::1;rport",
            ),
        ];
        // Only the top Via changes
        for (via, expected) in cases {
            let reply = reply_with_vias(&format!(
                "Via: {via}\r\nVia: SIP/2.0/UDP 192.0.2.3;rport\r\n"
            ));
            let lines = format!("\r\nVia: {expected}\r\nVia: SIP/2.0/UDP 192.0.2.3;rport\r\n");
            assert!(reply.contains(&lines), "{via}");
        }
    }

    #[test]
    fn test_reply_value_limits() {
        fn contains(reply: &[u8], part: &[u8]) -> bool {
            reply.windows(part.len()).any(|w| w == part)
        }
        fn reply_with(headers: &[u8], vias: &[u8]) -> Vec<u8> {
            let request = [
                b"OPTIONS sip:x SIP/2.0\r\n",
                headers,
                vias,
                ALL_BUT_VIA.as_bytes(),
                b"\r\n",
            ]
            .concat();
            build_sip_reply(&request, SOURCE).unwrap_or_default()
        }

        // The limits count bytes, so 0xff (invalid UTF-8) is no different
        for fill in [b'a', 0xff] {
            let a = |len: usize| vec![fill; len];
            let line = |name: &str, len: usize, end: &str| {
                [name.as_bytes(), b": ", &a(len), end.as_bytes()].concat()
            };
            let via = VIA_V.as_bytes();

            // A value at the limit is echoed, one byte over means no reply
            let fields = [
                ("From", MAX_VALUE_LEN, "\r\n"),
                ("To", MAX_VALUE_LEN, ";tag="),
                ("Call-ID", MAX_VALUE_LEN, "\r\n"),
                ("CSeq", MAX_CSEQ_LEN, "\r\n"),
            ];
            for (name, limit, end) in fields {
                let reply = reply_with(&line(name, limit, "\r\n"), via);
                assert!(contains(&reply, &line(name, limit, end)), "{name} {fill}");
                let reply = reply_with(&line(name, limit + 1, "\r\n"), via);
                assert!(reply.is_empty(), "{name} {fill}");
            }

            // Via lines of 255 + 256 bytes fill the limit exactly
            let (first, second) = (line("Via", 248, "\r\n"), line("Via", 249, "\r\n"));
            let reply = reply_with(b"", &[first.as_slice(), &second].concat());
            assert!(contains(
                &reply,
                &[b"\r\n", first.as_slice(), &second, b"Call-ID: "].concat()
            ));
            // One byte more, or one over-long Via, means no reply
            let reply = reply_with(b"", &[first.as_slice(), &line("Via", 250, "\r\n")].concat());
            assert!(reply.is_empty());
            let reply = reply_with(
                b"",
                &[b"Via: b\r\n", line("Via", 256, "\r\n").as_slice()].concat(),
            );
            assert!(reply.is_empty());
        }
    }

    #[test]
    fn test_to_tag_is_stable_per_request() {
        let invite =
            b"INVITE sip:x SIP/2.0\r\nVia: a\r\nFrom: f\r\nTo: t\r\nCall-ID: b\r\nCSeq: 1 INVITE\r\n\r\n";
        let other =
            b"INVITE sip:x SIP/2.0\r\nVia: a\r\nFrom: f\r\nTo: t\r\nCall-ID: c\r\nCSeq: 1 INVITE\r\n\r\n";

        // A retransmission gets the same tag, another request a new one
        assert!(reply_for(invite).contains("To: t;tag="));
        assert_eq!(reply_for(invite), reply_for(invite));
        assert_ne!(
            reply_for(invite),
            reply_for(other).replace("Call-ID: c", "Call-ID: b")
        );
    }

    #[test]
    fn test_reply_to_tag_detection() {
        // A tag header parameter is kept
        for to in [
            "<sip:1000@127.0.0.1>;tag=abc",
            "<sip:1000@127.0.0.1>; tag=abc",
            "sip:1000@127.0.0.1;tag=abc",
            "\"a;tag=x\" <sip:1000@127.0.0.1;tag=y>;tag=abc",
        ] {
            let reply = reply_with(&format!("To: {to}\r\n"));

            assert!(reply.contains(&format!("To: {to}\r\n")), "{to}");
        }

        // One in the URI or a quoted display name is not a To tag
        for to in [
            "<sip:1000@127.0.0.1;tag=x>",
            "\"a;tag=x\" <sip:1000@127.0.0.1>",
            "\"a\\\";tag=x\" <sip:1000@127.0.0.1>",
        ] {
            let reply = reply_with(&format!("To: {to}\r\n"));

            assert!(reply.contains(&format!("To: {to};tag=")), "{to}");
        }
    }

    #[test]
    fn test_reply_header_parsing() {
        // Whitespace around the colon, and a stray LF ending a value
        let echoed = [
            ("Call-ID:\tb\r\n", "Call-ID: b\r\n"),
            ("Call-ID: d\nX: 1\r\n", "Call-ID: d\r\n"),
        ];
        for (headers, line) in echoed {
            assert!(reply_with(headers).contains(line), "{headers:?}");
        }
        let reply = reply_with_vias("Via : SIP/2.0/UDP 1.2.3.4:9\r\n");
        assert!(reply.contains("Via: SIP/2.0/UDP 1.2.3.4:9;received=127.0.0.1\r\n"));

        // Everything after a NUL is ignored, so a header there is missing
        let head = format!("OPTIONS sip:x SIP/2.0\r\n{VIA_V}From: f\r\nTo: t\r\n");
        let reply = reply_for(format!("{head}CSeq: 7 OPTIONS\r\nCall-ID: e\0f\r\n\r\n").as_bytes());
        assert!(reply.contains("Call-ID: e\r\n"));
        let request = format!("{head}Call-ID: a\0b\r\nCSeq: 7 OPTIONS\r\n\r\n");
        assert!(build_sip_reply(request.as_bytes(), SOURCE).is_none());

        // Every Via is echoed, in order
        let reply = reply_with_vias("Via: a\r\nVia: b\r\n");
        assert!(reply.contains("\r\nVia: a\r\nVia: b\r\nCall-ID: "));

        // Compact header names (RFC 3261 §7.3.3)
        let reply = reply_with_vias("v: a\r\nVia: b\r\nf: c\r\nt: d;tag=e\r\ni: g\r\n");
        assert!(reply.contains("\r\nVia: a\r\nVia: b\r\nCall-ID: g\r\nFrom: c\r\nTo: d;tag=e\r\n"));

        // A header in the body is not echoed, and empty or blank values are
        // skipped
        let reply = reply_for(
            format!("OPTIONS sip:x SIP/2.0\r\n{VIA_V}{ALL_BUT_VIA}\r\nCall-ID: x\r\n").as_bytes(),
        );
        assert!(reply.contains("Call-ID: c\r\n"));
        for headers in ["Call-ID:\r\n", "Call-ID: \t \r\n"] {
            assert!(
                reply_with(headers).contains("Call-ID: c\r\n"),
                "{headers:?}"
            );
        }

        // Leading CRLF, and a request line without a colon
        let reply = reply_for(
            format!("\r\nOPTIONS sip:x SIP/2.0\r\nCall-ID: a\r\n{VIA_V}{ALL_BUT_VIA}\r\n")
                .as_bytes(),
        );
        assert!(reply.contains("Call-ID: a\r\n"));
        let reply = reply_for(
            format!("OPTIONS * SIP/2.0\r\nCall-ID: s\r\n{VIA_V}{ALL_BUT_VIA}\r\n").as_bytes(),
        );
        assert!(reply.contains("Call-ID: s\r\n"));
    }

    #[test]
    fn test_reply_unfolds_headers() {
        let reply = reply_with(
            "Subject: x\r\n To: <sip:fake@example.com>\r\n\
             From: <sip:probe@example.com>  \r\n\t;tag=from-tag\r\n\
             To: <sip:service@example.com>\r\n ;tag=to-tag\r\n\
             Call-ID:\r\n abc\r\n\
             CSeq: 7\r\n \r\n\tOPTIONS\r\n",
        );

        assert!(reply.contains("From: <sip:probe@example.com> ;tag=from-tag\r\n"));
        assert!(reply.contains("To: <sip:service@example.com> ;tag=to-tag\r\n"));
        assert!(reply.contains("Call-ID: abc\r\n"));
        assert!(reply.contains("CSeq: 7 OPTIONS\r\n"));
        assert!(!reply.contains("fake"));

        // A stray CR or LF ends the value, continuations included
        let reply = reply_with(
            "From: <sip:a@example.com>\nx\r\n ;tag=bad\r\n\
             To: <sip:b@example.com>\r\n ;x=1\ry\r\n ;tag=bad\r\n\
             Call-ID: c\r\n",
        );

        assert!(reply.contains("From: <sip:a@example.com>\r\n"));
        assert!(reply.contains("To: <sip:b@example.com> ;x=1;tag="));
        assert!(!reply.contains(";tag=bad\r\n"));

        // The limit counts the whole unfolded From value, here 227 + 28 bytes
        let from = |len: usize| {
            let name = "a".repeat(len);
            let addr = " <sip:x@example.com>;tag=t";
            (
                format!("From: \"{name}\"\r\n{addr}\r\n"),
                format!("\"{name}\"{addr}"),
            )
        };
        let (header, value) = from(227);
        assert_eq!(value.len(), MAX_VALUE_LEN);
        assert!(reply_with(&header).contains(&format!("\r\nFrom: {value}\r\n")));

        // One byte over means no reply
        assert!(reply_with(&from(228).0).is_empty());
    }

    #[test]
    fn test_reply_invalid_utf8_in_to() {
        let head = format!(
            "OPTIONS sip:x SIP/2.0\r\n{VIA_V}From: f\r\nCSeq: 1 OPTIONS\r\nCall-ID: c\r\nTo: <sip:x>;"
        );
        // Multi-byte characters that straddle byte 3 and byte 4 of the parameter
        for tail in [
            &b"\xff\xff\r\n\r\n"[..],
            &b"\xc3\xa9\xe2\x82\xac\r\n\r\n"[..],
            &b"\xc3\xa9a\xe2\x82\xac\r\n\r\n"[..],
        ] {
            assert!(reply_for(&[head.as_bytes(), tail].concat()).contains("Call-ID: c\r\n"));
        }
    }

    /// Hands out `chunks` one read at a time, then EOF, or an error if `fail`
    struct Chunks(VecDeque<Vec<u8>>, bool);

    impl AsyncRead for Chunks {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            if let Some(mut chunk) = self.0.pop_front() {
                let n = chunk.len().min(buf.remaining());
                buf.put_slice(&chunk[..n]);
                if n < chunk.len() {
                    self.0.push_front(chunk.split_off(n));
                }
            } else if self.1 {
                return Poll::Ready(Err(io::ErrorKind::ConnectionReset.into()));
            }
            Poll::Ready(Ok(()))
        }
    }

    /// Reads `chunks` with read_sip_message(). Returns whether it was a whole
    /// request, and what was kept.
    async fn read_chunks(chunks: &[&[u8]], max_len: usize) -> (bool, Vec<u8>) {
        read_chunks_then(chunks, max_len, false).await
    }

    async fn read_chunks_then(chunks: &[&[u8]], max_len: usize, fail: bool) -> (bool, Vec<u8>) {
        let mut reader = Chunks(chunks.iter().map(|c| c.to_vec()).collect(), fail);
        let mut buf = Vec::new();
        let complete = read_sip_message(&mut reader, &mut buf, max_len).await;
        (complete, buf)
    }

    #[tokio::test]
    async fn test_read_sip_message() {
        let head = format!("INVITE sip:x SIP/2.0\r\n{VIA_V}{ALL_BUT_VIA}");
        let with_body =
            |len: &str, body: &str| format!("{head}Content-Length: {len}\r\n\r\n{body}");
        let body = "b".repeat(3000);
        let large = with_body("3000", &body);
        let max = MAX_STREAM_MESSAGE_LEN;

        // Whole requests, however the reads split them
        let whole = format!("{head}\r\n");
        for chunks in [
            vec![whole.as_bytes()],
            vec![
                &whole.as_bytes()[..10],
                &whole.as_bytes()[10..40],
                &whole.as_bytes()[40..],
            ],
            vec![
                &large.as_bytes()[..100],
                &large.as_bytes()[100..2000],
                &large.as_bytes()[2000..],
            ],
        ] {
            let request = chunks.concat();
            assert_eq!(read_chunks(&chunks, max).await, (true, request));
        }
        // CRLFs before the start line, the compact form, and equal duplicates
        let keepalive = format!("\r\n\r\n{whole}");
        assert_eq!(
            read_chunks(&[b"\r\n\r\n", whole.as_bytes()], max).await,
            (true, keepalive.into_bytes())
        );
        let compact = format!("{head}l: 2\r\n\r\nab");
        assert_eq!(
            read_chunks(&[compact.as_bytes()], max).await,
            (true, compact.clone().into_bytes())
        );
        let duplicate = format!("{head}Content-Length: 2\r\nl: 2\r\n\r\nab");
        assert!(read_chunks(&[duplicate.as_bytes()], max).await.0);
        // Bytes after the request are not part of it
        let first = with_body("2", "ab");
        let pipelined = format!("{first}OPTIONS sip:y SIP/2.0\r\n");
        assert_eq!(
            read_chunks(&[pipelined.as_bytes()], max).await,
            (true, first.into_bytes())
        );

        // The stream ends first: what arrived is kept
        let partial = with_body("10", "abc");
        assert_eq!(
            read_chunks(&[partial.as_bytes()], max).await,
            (false, partial.clone().into_bytes())
        );
        assert_eq!(
            read_chunks(&[head.as_bytes()], max).await,
            (false, head.clone().into_bytes())
        );
        // A Content-Length that is not a number, or that disagrees
        for len in [
            "+2",
            "-1",
            "abc",
            "1 2",
            "99999999999999999999999",
            "2\r\nl: 3",
        ] {
            let request = with_body(len, "ab");
            assert!(!read_chunks(&[request.as_bytes()], max).await.0, "{len:?}");
        }
        // Over the limit, the body is not waited for, and no more is read
        // than the limit
        let request = with_body(&max.to_string(), "");
        assert!(!read_chunks(&[request.as_bytes()], max).await.0);
        assert_eq!(
            read_chunks(&[large.as_bytes()], 1024).await,
            (false, large.as_bytes()[..1024].to_vec())
        );
        let endless = vec![b'a'; 3 * 1024];
        assert_eq!(
            read_chunks(&[&endless], 1024).await,
            (false, vec![b'a'; 1024])
        );

        // A failed read ends the stream, and what arrived is kept
        assert_eq!(
            read_chunks_then(&[partial.as_bytes()], max, true).await,
            (false, partial.into_bytes())
        );

        // Each byte is scanned once, however small the reads
        let bytes = vec![b'a'; max];
        let reads: Vec<&[u8]> = bytes.chunks(1).collect();
        let started = std::time::Instant::now();
        assert_eq!(read_chunks(&reads, max).await, (false, bytes.clone()));
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }

    /// One blocking thread, so a second save queues behind the first. A
    /// multi-threaded runtime's workers can take more.
    fn one_blocking_thread_runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .build()
            .unwrap_or_else(|err| panic!("Failed to build runtime: {err}"))
    }

    /// Starts a server like run_sip_server() does, with `serve` in place of
    /// the listeners
    fn start_test_server<F: Future<Output = ()>>(
        rt: tokio::runtime::Runtime,
        serve: impl FnOnce(oneshot::Receiver<String>) -> F + Send + 'static,
    ) -> SipServer {
        let (shutdown, rx) = oneshot::channel();
        let (stopped_tx, stopped) = mpsc::channel();
        let thread = std::thread::spawn(move || run_until_stopped(rt, stopped_tx, serve(rx)));
        SipServer {
            shutdown,
            stopped,
            thread,
        }
    }

    /// Sends when dropped
    struct DropSignal(mpsc::Sender<()>);

    impl Drop for DropSignal {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }

    #[test]
    fn test_stop_waits_for_saves() {
        let rt = one_blocking_thread_runtime();
        let handle = rt.handle().clone();
        // Stands in for the C config, freed once shutdown returns
        let freed = Arc::new(AtomicBool::new(false));
        let saw_freed = Arc::new(AtomicBool::new(true));
        let queued_saw_freed = Arc::new(AtomicBool::new(true));
        let queued_ran = Arc::new(AtomicBool::new(false));
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();

        handle.spawn_blocking({
            let (freed, saw_freed) = (freed.clone(), saw_freed.clone());
            move || {
                let _ = started_tx.send(());
                let _ = release_rx.recv();
                saw_freed.store(freed.load(Ordering::SeqCst), Ordering::SeqCst);
            }
        });
        let _ = started_rx.recv();
        handle.spawn_blocking({
            let (freed, queued_saw_freed, queued_ran) =
                (freed.clone(), queued_saw_freed.clone(), queued_ran.clone());
            move || {
                queued_saw_freed.store(freed.load(Ordering::SeqCst), Ordering::SeqCst);
                queued_ran.store(true, Ordering::SeqCst);
            }
        });

        let (packets, mut packets_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
        let (listener_gone_tx, listener_gone) = mpsc::channel();
        let server = start_test_server(rt, move |rx| async move {
            tokio::spawn(async move {
                let _gone = DropSignal(listener_gone_tx);
                while packets_rx.recv().await.is_some() {}
            });
            let _ = rx.await;
        });

        let (status_tx, status) = mpsc::channel();
        let stopper = std::thread::spawn({
            let freed = freed.clone();
            move || {
                let stopped = server.stop(Duration::from_secs(60));
                freed.store(true, Ordering::SeqCst);
                let _ = status_tx.send(stopped);
            }
        });

        // Shutdown ends the listener, so no new work is taken
        let _ = listener_gone.recv();
        assert!(packets.send(()).is_err());
        // but returns only once the running save finishes
        assert!(matches!(
            status.recv_timeout(Duration::from_millis(500)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        assert!(!queued_ran.load(Ordering::SeqCst));
        let _ = release_tx.send(());
        assert_eq!(status.recv(), Ok(libc::EXIT_SUCCESS));
        let _ = stopper.join();

        // The queued save ran too, and neither after the config was freed
        assert!(queued_ran.load(Ordering::SeqCst));
        assert!(!saw_freed.load(Ordering::SeqCst));
        assert!(!queued_saw_freed.load(Ordering::SeqCst));
    }

    const STOP_PAST_GRACE_CHILD: &str = "SENTRYPEER_TEST_STOP_PAST_GRACE_CHILD";

    /// Run in a child process by test_stop_exits_after_grace()
    fn stop_with_save_held() {
        let rt = one_blocking_thread_runtime();
        let handle = rt.handle().clone();
        let (started_tx, started_rx) = mpsc::channel();
        let (_release, release_rx) = mpsc::channel::<()>();
        handle.spawn_blocking(move || {
            let _ = started_tx.send(());
            let _ = release_rx.recv();
            println!("RUNNING SAVE DONE");
        });
        let _ = started_rx.recv();
        handle.spawn_blocking(|| println!("QUEUED SAVE RAN"));

        let server = start_test_server(rt, |rx| async move {
            let _ = rx.await;
        });
        server.stop(Duration::from_millis(200));
        println!("CLEANUP");
    }

    #[test]
    fn test_stop_exits_after_grace() {
        if std::env::var_os(STOP_PAST_GRACE_CHILD).is_some() {
            stop_with_save_held();
            return;
        }

        let exe = std::env::current_exe().unwrap_or_else(|err| panic!("No test binary: {err}"));
        let child = std::process::Command::new(exe)
            .args([
                "sip::tests::test_stop_exits_after_grace",
                "--exact",
                "--nocapture",
            ])
            .env(STOP_PAST_GRACE_CHILD, "1")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap_or_else(|err| panic!("Failed to start child: {err}"));
        let pid = child.id();
        let (output_tx, output) = mpsc::channel();
        std::thread::spawn(move || output_tx.send(child.wait_with_output()));
        let output = match output.recv_timeout(Duration::from_secs(30)) {
            Ok(Ok(output)) => output,
            Ok(Err(err)) => panic!("Failed to wait for child: {err}"),
            Err(_) => {
                if let Ok(pid) = libc::pid_t::try_from(pid) {
                    unsafe { libc::kill(pid, libc::SIGKILL) };
                }
                panic!("The child did not exit after the grace period");
            }
        };

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.code(),
            Some(libc::EXIT_FAILURE),
            "{stdout}{stderr}"
        );
        assert!(stderr.contains("after the shutdown grace period"));
        // It exited without returning to clean up, and the held and queued
        // saves never finished
        assert!(!stdout.contains("CLEANUP"));
        assert!(!stdout.contains("SAVE"));
    }

    #[test]
    fn test_stop_after_server_ended() {
        // As when a listener fails to bind
        let server = start_test_server(one_blocking_thread_runtime(), |_rx| async {});
        assert_eq!(server.stop(Duration::from_secs(60)), libc::EXIT_SUCCESS);
    }

    #[test]
    fn test_stop_after_server_panicked() {
        let server = start_test_server(one_blocking_thread_runtime(), |_rx| async {
            panic!("Test panic in the SIP server");
        });
        assert_eq!(server.stop(Duration::from_secs(60)), libc::EXIT_FAILURE);
    }

    #[test]
    fn test_listen() {
        unsafe {
            let mut sentrypeer_c_config = sentrypeer_config_new();
            assert!(!sentrypeer_c_config.is_null());
            (*sentrypeer_c_config).debug_mode = true;
            (*sentrypeer_c_config).verbose_mode = true;
            (*sentrypeer_c_config).sip_responsive_mode = true;

            assert!((*sentrypeer_c_config).debug_mode);
            assert!((*sentrypeer_c_config).verbose_mode);
            assert!((*sentrypeer_c_config).sip_responsive_mode);

            if run_sip_server(sentrypeer_c_config) != libc::EXIT_SUCCESS {
                eprintln!("Failed to listen for TLS connections");
            }

            std::thread::sleep(std::time::Duration::from_millis(50));
            assert_eq!(shutdown_sip(sentrypeer_c_config), libc::EXIT_SUCCESS);
            std::thread::sleep(std::time::Duration::from_millis(50));

            sentrypeer_config_destroy(&mut sentrypeer_c_config);
        }
    }

    #[test]
    fn test_packet_to_cstring_replaces_embedded_nul() {
        let packet = b"INVITE sip:test\x00SIP/2.0\r\n\x00";
        assert_eq!(
            packet_to_cstring(packet).as_deref(),
            Some(c"INVITE sip:test.SIP/2.0\r\n.")
        );
    }

    #[test]
    fn test_packet_to_cstring_keeps_invalid_utf8() {
        let packet = b"Call-ID: \xff\xfe\r\n";
        assert_eq!(
            packet_to_cstring(packet).map(CString::into_bytes),
            Some(packet.to_vec())
        );
    }

    #[test]
    fn test_packet_to_cstring_keeps_normal_packet() {
        let packet = b"OPTIONS sip:1.2.3.4 SIP/2.0\r\n";
        assert_eq!(
            packet_to_cstring(packet).as_deref(),
            Some(c"OPTIONS sip:1.2.3.4 SIP/2.0\r\n")
        );
    }
}
