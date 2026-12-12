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
use std::net::{SocketAddr, ToSocketAddrs};
use std::os::raw::c_char;
use std::sync::{Arc, LazyLock};
use tokio::io::{AsyncWriteExt, WriteHalf};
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

/// Builds a 200 OK that echoes the request's Via/From/To/Call-ID/CSeq
/// (RFC 3261 §8.2.6). Headers missing from the request get static defaults.
/// An ACK or a SIP response gets `None`, as neither is ever answered
/// (RFC 3261 §17.2.1). So does an empty packet, and a request with a header
/// over its echo limit.
pub fn build_sip_reply(request: &[u8]) -> Option<Vec<u8>> {
    // Like the C path, ignore everything after the first NUL
    let request = request.split(|&b| b == 0).next().unwrap_or_default();
    let mut start_line = request;
    while let Some(rest) = start_line.strip_prefix(b"\r\n") {
        start_line = rest;
    }
    // The SIP version is case-insensitive (RFC 3261 §7.1)
    let is_response = start_line
        .get(..4)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"SIP/"));
    if request.is_empty() || start_line.starts_with(b"ACK ") || is_response {
        return None;
    }
    // A reply that cannot carry the request's own values cannot be matched
    // to it, so a value or a Via chain over its limit means no reply. A
    // missing header gets the default.
    let header = |name: &'static str, max_len: usize, default: &'static str| match header_values(
        request, name,
    )
    .into_iter()
    .next()
    {
        Some(value) if value.len() > max_len => None,
        Some(value) => Some(value),
        None => Some(default.as_bytes().to_vec()),
    };

    // Echo the Vias in order (RFC 3261 §8.2.6.2)
    let mut via = Vec::new();
    for value in header_values(request, "Via") {
        let line = [b"Via: ", value.as_slice(), b"\r\n"].concat();
        if value.len() > MAX_VALUE_LEN || via.len() + line.len() > MAX_VIA_LINES_LEN {
            return None;
        }
        via.extend(line);
    }
    if via.is_empty() {
        via.extend(b"Via: SIP/2.0/UDP 127.0.0.1:56940\r\n");
    }
    let from = header("From", MAX_VALUE_LEN, "<sip:sipsak@127.0.0.1>;tag=464eb44f")?;
    let to = header("To", MAX_VALUE_LEN, "<sip:asterisk@127.0.0.1>")?;
    let call_id = header("Call-ID", MAX_VALUE_LEN, "1179563087@127.0.0.1")?;
    let cseq = header("CSeq", MAX_CSEQ_LEN, "1 OPTIONS")?;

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

// Allow any type that implements AsyncWriteExt so we can use tokio::net::TcpStream for TCP
// and tokio_rustls::TlsStream<tokio::net::TcpStream> for TLS, e.g. WriteHalf<TlsStream<TcpStream>
pub async fn gen_sip_reply<T>(mut writer: WriteHalf<T>, request: &[u8])
where
    T: AsyncWriteExt,
{
    let Some(reply) = build_sip_reply(request) else {
        return;
    };
    if let Err(err) = writer.write_all(&reply).await {
        eprintln!("Failed to write SIP reply: {err}");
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
    let handle = rt.handle().clone();

    // Create a oneshot channel to send a message to tokio runtime to shutdown
    let (tx, rx) = oneshot::channel::<String>();

    let sentrypeer_config = SentryPeerConfig {
        p: sentrypeer_c_config,
    };

    // Launch our Tokio runtime from a new thread so we can exit this function
    let thread_builder = std::thread::Builder::new().name("sentrypeer_std_thread".to_string());

    let debug_mode = (unsafe { *sentrypeer_config.p }).debug_mode;
    let verbose_mode = (unsafe { *sentrypeer_config.p }).verbose_mode;

    let _std_thread_handle = match thread_builder.spawn(move || {
        handle.block_on(async move {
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
                    // https://docs.rs/tokio/latest/tokio/runtime/struct.Runtime.html#method.shutdown_background
                    rt.shutdown_background();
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

    // Set the pointer to the oneshot channel
    unsafe {
        (*sentrypeer_c_config).sip_channel = Box::into_raw(Box::new(tx)) as *mut libc::c_void;
    }

    libc::EXIT_SUCCESS
}

/// # Safety
///
/// Shutdown the tokio runtime.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn shutdown_sip(sentrypeer_c_config: *const sentrypeer_config) -> i32 {
    if sentrypeer_c_config.is_null() {
        eprintln!("sentrypeer_c_config is null.");
        return libc::EXIT_FAILURE;
    }

    unsafe {
        if (*sentrypeer_c_config).sip_channel.is_null() {
            eprintln!("sentrypeer_c_config.sip_channel is null.");
            return libc::EXIT_FAILURE;
        }

        let tx = Box::from_raw((*sentrypeer_c_config).sip_channel as *mut oneshot::Sender<String>);

        // Send the message to the tokio runtime to shutdown
        if tx.send(String::from("Please shutdown :-)")).is_err() {
            eprintln!("Failed to send message to tokio runtime to shutdown");
            return libc::EXIT_FAILURE;
        }

        libc::EXIT_SUCCESS
    }
}

/// A `CString` can't hold an interior NUL, so swap NULs for `.` instead of
/// dropping the packet. Every other byte is kept as it is, so the parser gets
/// the packet at its original length.
fn packet_to_cstring(buf: &[u8]) -> Option<CString> {
    let bytes: Vec<u8> = buf.iter().map(|&b| if b == 0 { b'.' } else { b }).collect();
    CString::new(bytes).ok()
}

pub fn log_sip_packet(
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

        if sip_log_event(sentrypeer_c_config, sip_message) != libc::EXIT_SUCCESS {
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

            return libc::EXIT_FAILURE;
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

    const DEFAULT_CALL_ID: &str = "Call-ID: 1179563087@127.0.0.1\r\n";

    fn reply_for(request: &[u8]) -> String {
        String::from_utf8_lossy(&build_sip_reply(request).unwrap_or_default()).into_owned()
    }

    /// Reply to an OPTIONS request that has `headers` after the request line
    fn reply_with(headers: &str) -> String {
        reply_for(format!("OPTIONS sip:x SIP/2.0\r\n{headers}\r\n").as_bytes())
    }

    #[test]
    fn test_reply_correlates_headers() {
        let reply = reply_with(
            "Via: SIP/2.0/UDP 0.0.0.0:55123;branch=z9hG4bK-x\r\n\
             From: <sip:probe@0.0.0.0>;tag=abc\r\n\
             To: <sip:1000@127.0.0.1>\r\n\
             Call-ID: call-id-1\r\n\
             CSeq: 42 OPTIONS\r\n",
        );

        assert!(reply.starts_with("SIP/2.0 200 OK\r\n"));
        for line in [
            "Via: SIP/2.0/UDP 0.0.0.0:55123;branch=z9hG4bK-x",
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
        // An empty datagram or a zero-byte read
        assert!(build_sip_reply(b"").is_none());
        assert!(build_sip_reply(b"ACK sip:x SIP/2.0\r\nCall-ID: a\r\n\r\n").is_none());
        assert!(build_sip_reply(b"\r\nACK sip:x SIP/2.0\r\n\r\n").is_none());
        assert!(build_sip_reply(b"SIP/2.0 200 OK\r\nCall-ID: a\r\n\r\n").is_none());
        assert!(build_sip_reply(b"sip/2.0 200 OK\r\nCall-ID: a\r\n\r\n").is_none());
    }

    #[test]
    fn test_reply_value_limits() {
        fn contains(reply: &[u8], part: &[u8]) -> bool {
            reply.windows(part.len()).any(|w| w == part)
        }
        fn reply_with(headers: &[u8]) -> Vec<u8> {
            let request = [b"OPTIONS sip:x SIP/2.0\r\n", headers, b"\r\n"].concat();
            build_sip_reply(&request).unwrap_or_default()
        }

        // The limits count bytes, so 0xff (invalid UTF-8) is no different
        for fill in [b'a', 0xff] {
            let a = |len: usize| vec![fill; len];
            let line = |name: &str, len: usize, end: &str| {
                [name.as_bytes(), b": ", &a(len), end.as_bytes()].concat()
            };

            // A value at the limit is echoed, one byte over means no reply
            let fields = [
                ("From", MAX_VALUE_LEN, "\r\n"),
                ("To", MAX_VALUE_LEN, ";tag="),
                ("Call-ID", MAX_VALUE_LEN, "\r\n"),
                ("CSeq", MAX_CSEQ_LEN, "\r\n"),
            ];
            for (name, limit, end) in fields {
                let reply = reply_with(&line(name, limit, "\r\n"));
                assert!(contains(&reply, &line(name, limit, end)), "{name} {fill}");
                let reply = reply_with(&line(name, limit + 1, "\r\n"));
                assert!(reply.is_empty(), "{name} {fill}");
            }

            // Via lines of 255 + 256 bytes fill the limit exactly
            let (first, second) = (line("Via", 248, "\r\n"), line("Via", 249, "\r\n"));
            let reply = reply_with(&[first.as_slice(), &second].concat());
            assert!(contains(
                &reply,
                &[b"\r\n", first.as_slice(), &second, b"Call-ID: "].concat()
            ));
            // One byte more, or one over-long Via, means no reply
            let reply = reply_with(&[first.as_slice(), &line("Via", 250, "\r\n")].concat());
            assert!(reply.is_empty());
            let reply = reply_with(&[b"Via: b\r\n", line("Via", 256, "\r\n").as_slice()].concat());
            assert!(reply.is_empty());
        }
    }

    #[test]
    fn test_to_tag_is_stable_per_request() {
        let invite = b"INVITE sip:x SIP/2.0\r\nVia: a\r\nCall-ID: b\r\nCSeq: 1 INVITE\r\n\r\n";
        let other = b"INVITE sip:x SIP/2.0\r\nVia: a\r\nCall-ID: c\r\nCSeq: 1 INVITE\r\n\r\n";

        // A retransmission gets the same tag, another request a new one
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
    fn test_reply_defaults_on_malformed_request() {
        let reply = reply_for(b"not a real SIP request at all");

        assert!(reply.starts_with("SIP/2.0 200 OK\r\n"));
        assert!(reply.contains(DEFAULT_CALL_ID));
    }

    #[test]
    fn test_reply_header_parsing() {
        // Whitespace around the colon, and a stray LF or NUL ending a value
        let echoed = [
            ("Via : v1\r\n", "Via: v1\r\n"),
            ("Call-ID:\tb\r\n", "Call-ID: b\r\n"),
            ("Call-ID: d\nX: 1\r\n", "Call-ID: d\r\n"),
            ("Call-ID: e\0f\r\n", "Call-ID: e\r\n"),
        ];
        for (headers, line) in echoed {
            assert!(reply_with(headers).contains(line), "{headers:?}");
        }
        let reply = reply_with("Call-ID: a\0b\r\nCSeq: 7 OPTIONS\r\n");
        assert!(reply.contains("Call-ID: a\r\n"));
        assert!(reply.contains("CSeq: 1 OPTIONS\r\n"));

        // Every Via is echoed, in order
        let reply = reply_with("Via: a\r\nVia: b\r\n");
        assert!(reply.contains("\r\nVia: a\r\nVia: b\r\nCall-ID: "));

        // Compact header names (RFC 3261 §7.3.3)
        let reply = reply_with("v: a\r\nVia: b\r\nf: c\r\nt: d;tag=e\r\ni: g\r\n");
        assert!(reply.contains("\r\nVia: a\r\nVia: b\r\nCall-ID: g\r\nFrom: c\r\nTo: d;tag=e\r\n"));

        // A header in the body, and empty or blank values, fall back
        for headers in [
            "Via: v\r\n\r\nCall-ID: x\r\n",
            "Call-ID:\r\n",
            "Call-ID: \t \r\n",
        ] {
            assert!(reply_with(headers).contains(DEFAULT_CALL_ID), "{headers:?}");
        }

        // Leading CRLF, and a request line without a colon
        let reply = reply_for(b"\r\nOPTIONS sip:x SIP/2.0\r\nCall-ID: a\r\n\r\n");
        assert!(reply.contains("Call-ID: a\r\n"));
        let reply = reply_for(b"OPTIONS * SIP/2.0\r\nCall-ID: c\r\n\r\n");
        assert!(reply.contains("Call-ID: c\r\n"));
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
        let request = format!("OPTIONS sip:x SIP/2.0\r\n{}\r\n", from(228).0);
        assert!(build_sip_reply(request.as_bytes()).is_none());
    }

    #[test]
    fn test_reply_invalid_utf8_in_to() {
        let head = &b"OPTIONS sip:x SIP/2.0\r\nCall-ID: c\r\nTo: <sip:x>;"[..];
        // Multi-byte characters that straddle byte 3 and byte 4 of the parameter
        for tail in [
            &b"\xff\xff\r\n\r\n"[..],
            &b"\xc3\xa9\xe2\x82\xac\r\n\r\n"[..],
            &b"\xc3\xa9a\xe2\x82\xac\r\n\r\n"[..],
        ] {
            assert!(reply_for(&[head, tail].concat()).contains("Call-ID: c\r\n"));
        }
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
