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
use crate::config::SentryPeerConfig;
use crate::sip::{build_sip_reply, log_sip_packet};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::UdpSocket;

pub async fn handle_udp_connection(
    peer_addr: SocketAddr,
    buf: &mut [u8],
    bytes_read: usize,
    udp_socket: Arc<UdpSocket>,
    sentrypeer_config: SentryPeerConfig,
    addr: SocketAddr,
) -> Result<(), Box<dyn std::error::Error>> {
    let debug_mode = (unsafe { *sentrypeer_config.p }).debug_mode;
    let verbose_mode = (unsafe { *sentrypeer_config.p }).verbose_mode;
    let sip_responsive_mode = (unsafe { *sentrypeer_config.p }).sip_responsive_mode;

    if debug_mode || verbose_mode {
        eprintln!("Received UDP packet from: {peer_addr}");
    }

    let logged = log_sip_packet(
        sentrypeer_config,
        buf.to_vec(),
        bytes_read,
        peer_addr,
        addr,
        "UDP",
    )
    .await;
    if logged != libc::EXIT_SUCCESS {
        eprintln!("Failed to log SIP packet");
    }

    if debug_mode || verbose_mode {
        eprintln!(
            "Received: {:?}",
            String::from_utf8_lossy(&buf[..bytes_read])
        );
    }

    // Like the C path, a packet that was parsed gets a reply, even if saving
    // it failed
    if sip_responsive_mode
        && logged != libc::EXIT_FAILURE
        && let Some(reply) = build_sip_reply(&buf[..bytes_read], peer_addr)
    {
        udp_socket.send_to(&reply, peer_addr).await?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::responsive_test_config;
    use crate::{sentrypeer_config_destroy, sentrypeer_config_new};
    use serial_test::serial;

    const TEST_SIP_REQUEST: &[u8] = b"OPTIONS sip:100@127.0.0.1:5060 SIP/2.0\r
Via: SIP/2.0/UDP 127.0.0.1:5060;branch=z9hG4bK-5678\r
From: <sip:test@127.0.0.1>;tag=5678\r
To: <sip:100@127.0.0.1>\r
Call-ID: test-udp-call-id-5678@127.0.0.1\r
CSeq: 1 OPTIONS\r
Contact: <sip:test@127.0.0.1:5060>\r
User-Agent: test-udp-agent\r
Content-Length: 0\r\n\r\n";

    #[tokio::test]
    #[serial]
    async fn test_handle_udp_connection_responsive() {
        let sentrypeer_c_config = unsafe { sentrypeer_config_new() };
        assert!(!sentrypeer_c_config.is_null());
        unsafe {
            (*sentrypeer_c_config).debug_mode = true;
            (*sentrypeer_c_config).verbose_mode = true;
            (*sentrypeer_c_config).sip_responsive_mode = true;
        }
        let sentrypeer_config = SentryPeerConfig {
            p: sentrypeer_c_config,
        };

        let server_socket = match UdpSocket::bind("127.0.0.1:0").await {
            Ok(sock) => Arc::new(sock),
            Err(err) => panic!("Failed to bind server UDP socket: {err}"),
        };
        let server_addr = match server_socket.local_addr() {
            Ok(addr) => addr,
            Err(err) => panic!("Failed to get local server address: {err}"),
        };

        let client_socket = match UdpSocket::bind("127.0.0.1:0").await {
            Ok(sock) => sock,
            Err(err) => panic!("Failed to bind client UDP socket: {err}"),
        };

        if let Err(err) = client_socket.send_to(TEST_SIP_REQUEST, server_addr).await {
            panic!("Client failed to send UDP packet: {err}");
        }

        let mut buf = [0; 1024];
        let (bytes_read, peer_addr) = match server_socket.recv_from(&mut buf).await {
            Ok(res) => res,
            Err(err) => panic!("Server failed to receive UDP packet: {err}"),
        };

        let res = handle_udp_connection(
            peer_addr,
            &mut buf,
            bytes_read,
            server_socket.clone(),
            sentrypeer_config,
            server_addr,
        )
        .await;
        assert!(res.is_ok());

        let mut reply_buf = [0; 1024];
        let (reply_len, _reply_peer) = match client_socket.recv_from(&mut reply_buf).await {
            Ok(res) => res,
            Err(err) => panic!("Client failed to receive UDP reply: {err}"),
        };
        assert!(reply_len > 0);
        let reply_str = String::from_utf8_lossy(&reply_buf[..reply_len]);
        assert!(reply_str.contains("SIP/2.0 200 OK"));

        unsafe {
            let mut conf_ptr = sentrypeer_c_config;
            sentrypeer_config_destroy(&mut conf_ptr);
        }
    }

    #[tokio::test]
    #[serial]
    async fn test_handle_udp_connection_non_responsive() {
        let sentrypeer_c_config = unsafe { sentrypeer_config_new() };
        assert!(!sentrypeer_c_config.is_null());
        unsafe {
            (*sentrypeer_c_config).debug_mode = true;
            (*sentrypeer_c_config).verbose_mode = false;
            (*sentrypeer_c_config).sip_responsive_mode = false;
        }
        let sentrypeer_config = SentryPeerConfig {
            p: sentrypeer_c_config,
        };

        let server_socket = match UdpSocket::bind("127.0.0.1:0").await {
            Ok(sock) => Arc::new(sock),
            Err(err) => panic!("Failed to bind server UDP socket: {err}"),
        };
        let server_addr = match server_socket.local_addr() {
            Ok(addr) => addr,
            Err(err) => panic!("Failed to get local server address: {err}"),
        };

        let client_socket = match UdpSocket::bind("127.0.0.1:0").await {
            Ok(sock) => sock,
            Err(err) => panic!("Failed to bind client UDP socket: {err}"),
        };

        if let Err(err) = client_socket.send_to(TEST_SIP_REQUEST, server_addr).await {
            panic!("Client failed to send UDP packet: {err}");
        }

        let mut buf = [0; 1024];
        let (bytes_read, peer_addr) = match server_socket.recv_from(&mut buf).await {
            Ok(res) => res,
            Err(err) => panic!("Server failed to receive UDP packet: {err}"),
        };

        let res = handle_udp_connection(
            peer_addr,
            &mut buf,
            bytes_read,
            server_socket.clone(),
            sentrypeer_config,
            server_addr,
        )
        .await;
        assert!(res.is_ok());

        unsafe {
            let mut conf_ptr = sentrypeer_c_config;
            sentrypeer_config_destroy(&mut conf_ptr);
        }
    }

    #[tokio::test]
    #[serial]
    async fn test_handle_udp_connection_invalid_packet() {
        let sentrypeer_c_config = unsafe { sentrypeer_config_new() };
        assert!(!sentrypeer_c_config.is_null());
        unsafe {
            (*sentrypeer_c_config).debug_mode = false;
            (*sentrypeer_c_config).verbose_mode = true;
            (*sentrypeer_c_config).sip_responsive_mode = true;
        }
        let sentrypeer_config = SentryPeerConfig {
            p: sentrypeer_c_config,
        };

        let server_socket = match UdpSocket::bind("127.0.0.1:0").await {
            Ok(sock) => Arc::new(sock),
            Err(err) => panic!("Failed to bind server UDP socket: {err}"),
        };
        let server_addr = match server_socket.local_addr() {
            Ok(addr) => addr,
            Err(err) => panic!("Failed to get local server address: {err}"),
        };

        let client_socket = match UdpSocket::bind("127.0.0.1:0").await {
            Ok(sock) => sock,
            Err(err) => panic!("Failed to bind client UDP socket: {err}"),
        };
        let client_addr = match client_socket.local_addr() {
            Ok(addr) => addr,
            Err(err) => panic!("Failed to get local client address: {err}"),
        };

        let mut invalid_buf = b"INVALID UDP SIP".to_vec();
        let len = invalid_buf.len();
        let res = handle_udp_connection(
            client_addr,
            &mut invalid_buf,
            len,
            server_socket.clone(),
            sentrypeer_config,
            server_addr,
        )
        .await;
        assert!(res.is_ok());

        // The invalid packet gets no reply, so the first one to arrive is
        // for the valid request sent after it
        let mut valid_buf = TEST_SIP_REQUEST.to_vec();
        let len = valid_buf.len();
        let res = handle_udp_connection(
            client_addr,
            &mut valid_buf,
            len,
            server_socket,
            SentryPeerConfig {
                p: sentrypeer_c_config,
            },
            server_addr,
        )
        .await;
        assert!(res.is_ok());

        let mut reply_buf = [0; 1024];
        let reply_len = match client_socket.recv_from(&mut reply_buf).await {
            Ok((len, _)) => len,
            Err(err) => panic!("Client failed to receive UDP reply: {err}"),
        };
        let reply = String::from_utf8_lossy(&reply_buf[..reply_len]);
        assert!(reply.contains("Call-ID: test-udp-call-id-5678@127.0.0.1\r\n"));

        unsafe {
            let mut conf_ptr = sentrypeer_c_config;
            sentrypeer_config_destroy(&mut conf_ptr);
        }
    }

    /// Runs handle_udp_connection() on `request` and returns the reply, if
    /// one came within a second, and the client's address
    async fn exchange(db_file: Option<&str>, request: &[u8]) -> (Option<String>, SocketAddr) {
        let sentrypeer_c_config = responsive_test_config(db_file);
        let sentrypeer_config = SentryPeerConfig {
            p: sentrypeer_c_config,
        };
        let server_socket = Arc::new(
            UdpSocket::bind("127.0.0.1:0")
                .await
                .unwrap_or_else(|err| panic!("Failed to bind server UDP socket: {err}")),
        );
        let server_addr = server_socket
            .local_addr()
            .unwrap_or_else(|err| panic!("Failed to get server address: {err}"));
        let client_socket = UdpSocket::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|err| panic!("Failed to bind client UDP socket: {err}"));
        let client_addr = client_socket
            .local_addr()
            .unwrap_or_else(|err| panic!("Failed to get client address: {err}"));

        if let Err(err) = client_socket.send_to(request, server_addr).await {
            panic!("Client failed to send UDP packet: {err}");
        }
        let mut buf = [0; 1024];
        let (bytes_read, peer_addr) = server_socket
            .recv_from(&mut buf)
            .await
            .unwrap_or_else(|err| panic!("Server failed to receive UDP packet: {err}"));
        let res = handle_udp_connection(
            peer_addr,
            &mut buf,
            bytes_read,
            server_socket.clone(),
            sentrypeer_config,
            server_addr,
        )
        .await;
        assert!(res.is_ok());

        let mut reply = [0; 2048];
        let received = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            client_socket.recv_from(&mut reply),
        )
        .await;
        unsafe {
            let mut conf_ptr = sentrypeer_c_config;
            sentrypeer_config_destroy(&mut conf_ptr);
        }
        let reply = match received {
            Ok(Ok((len, _))) => Some(String::from_utf8_lossy(&reply[..len]).into_owned()),
            _ => None,
        };
        (reply, client_addr)
    }

    #[tokio::test]
    #[serial]
    async fn test_handle_udp_connection_via_source() {
        // The advertised address and port differ from the client's
        let request = String::from_utf8_lossy(TEST_SIP_REQUEST).replace(
            "Via: SIP/2.0/UDP 127.0.0.1:5060;branch",
            "Via: SIP/2.0/UDP 192.0.2.1:5099;rport;branch",
        );
        let (reply, client) = exchange(None, request.as_bytes()).await;
        let via = format!(
            "Via: SIP/2.0/UDP 192.0.2.1:5099;received=127.0.0.1;rport={};branch=z9hG4bK-5678\r\n",
            client.port()
        );
        assert!(reply.is_some_and(|reply| reply.contains(&via)));
    }

    #[tokio::test]
    #[serial]
    async fn test_handle_udp_connection_saving_and_parsing() {
        // A request that parses is answered even if saving it fails
        let db_file = Some("/nonexistent/test-udp-saving-fails.db");
        let (reply, _) = exchange(db_file, TEST_SIP_REQUEST).await;
        assert!(reply.is_some_and(|reply| reply.contains("Call-ID: test-udp-call-id-5678@127.0.0.1\r\n")));

        // One the parser rejects is not, and neither is an ACK it accepts
        // after a bare LF
        let (reply, _) = exchange(None, b"NOT A SIP REQUEST\r\n\r\n").await;
        assert!(reply.is_none());
        let ack = String::from_utf8_lossy(TEST_SIP_REQUEST)
            .replace(
                "OPTIONS sip:100@127.0.0.1:5060",
                "\nACK sip:100@127.0.0.1:5060",
            )
            .replace("CSeq: 1 OPTIONS", "CSeq: 1 ACK");
        let (reply, _) = exchange(None, ack.as_bytes()).await;
        assert!(reply.is_none());
        // Nor are an ACK folded after its method, or a response after a LF
        let folded = ack.replace("\nACK sip:", "ACK\n sip:");
        let (reply, _) = exchange(None, folded.as_bytes()).await;
        assert!(reply.is_none());
        let response = String::from_utf8_lossy(TEST_SIP_REQUEST)
            .replace("OPTIONS sip:100@127.0.0.1:5060 SIP/2.0", "\nSIP/2.0 200 OK");
        let (reply, _) = exchange(None, response.as_bytes()).await;
        assert!(reply.is_none());
    }
}
