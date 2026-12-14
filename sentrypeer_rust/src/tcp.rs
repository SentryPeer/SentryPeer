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
use crate::sip::{
    MAX_STREAM_MESSAGE_LEN, STREAM_TIMEOUT, gen_sip_reply, log_sip_packet, read_sip_message,
};
use std::net::SocketAddr;
use tokio::io::split;
use tokio::net::TcpStream;
use tokio::time::timeout;

pub async fn handle_tcp_connection(
    stream: TcpStream,
    sentrypeer_config: SentryPeerConfig,
    peer_addr: SocketAddr,
    addr: SocketAddr,
) -> Result<(), Box<dyn std::error::Error>> {
    let (mut reader, writer) = split(stream);
    let mut buf = Vec::new();
    let read = read_sip_message(&mut reader, &mut buf, MAX_STREAM_MESSAGE_LEN);
    let complete = timeout(STREAM_TIMEOUT, read).await.unwrap_or(false);

    let debug_mode = (unsafe { *sentrypeer_config.p }).debug_mode;
    let verbose_mode = (unsafe { *sentrypeer_config.p }).verbose_mode;
    let sip_responsive_mode = (unsafe { *sentrypeer_config.p }).sip_responsive_mode;

    let bytes_read = buf.len();
    let logged = log_sip_packet(
        sentrypeer_config,
        buf.clone(),
        bytes_read,
        peer_addr,
        addr,
        "TCP",
    )
    .await;
    if logged != libc::EXIT_SUCCESS {
        eprintln!("Failed to log SIP packet");
    }

    if debug_mode || verbose_mode {
        eprintln!("Received: {:?}", String::from_utf8_lossy(&buf));
    }

    // Only a whole request that was parsed gets a reply, even if saving it
    // failed
    if sip_responsive_mode && complete && logged != libc::EXIT_FAILURE {
        gen_sip_reply(writer, &buf, peer_addr).await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::responsive_test_config;
    use crate::{sentrypeer_config_destroy, sentrypeer_config_new};
    use serial_test::serial;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    const TEST_SIP_REQUEST: &[u8] = b"OPTIONS sip:100@127.0.0.1:5060 SIP/2.0\r
Via: SIP/2.0/TCP 127.0.0.1:5060;branch=z9hG4bK-1234\r
From: <sip:test@127.0.0.1>;tag=1234\r
To: <sip:100@127.0.0.1>\r
Call-ID: test-tcp-call-id-1234@127.0.0.1\r
CSeq: 1 OPTIONS\r
Contact: <sip:test@127.0.0.1:5060>\r
User-Agent: test-tcp-agent\r
Content-Length: 0\r\n\r\n";

    #[tokio::test]
    #[serial]
    async fn test_handle_tcp_connection_responsive() {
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

        let listener = match TcpListener::bind("127.0.0.1:0").await {
            Ok(listener) => listener,
            Err(err) => panic!("Failed to bind TCP listener: {err}"),
        };
        let listen_addr = match listener.local_addr() {
            Ok(addr) => addr,
            Err(err) => panic!("Failed to get local address: {err}"),
        };

        let client_task = tokio::spawn(async move {
            let mut stream = match TcpStream::connect(listen_addr).await {
                Ok(stream) => stream,
                Err(err) => panic!("Client failed to connect: {err}"),
            };

            if let Err(err) = stream.write_all(TEST_SIP_REQUEST).await {
                panic!("Client failed to write SIP request: {err}");
            }

            let mut response_buf = [0; 1024];
            let n = match stream.read(&mut response_buf).await {
                Ok(n) => n,
                Err(err) => panic!("Client failed to read response: {err}"),
            };
            assert!(n > 0);
            let response = String::from_utf8_lossy(&response_buf[..n]);
            assert!(response.contains("SIP/2.0 200 OK"));
        });

        let (server_stream, peer_addr) = match listener.accept().await {
            Ok(res) => res,
            Err(err) => panic!("Failed to accept TCP stream: {err}"),
        };

        let res =
            handle_tcp_connection(server_stream, sentrypeer_config, peer_addr, listen_addr).await;
        assert!(res.is_ok());

        if let Err(err) = client_task.await {
            panic!("Client task failed: {err}");
        }

        unsafe {
            let mut conf_ptr = sentrypeer_c_config;
            sentrypeer_config_destroy(&mut conf_ptr);
        }
    }

    #[tokio::test]
    #[serial]
    async fn test_handle_tcp_connection_non_responsive() {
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

        let listener = match TcpListener::bind("127.0.0.1:0").await {
            Ok(listener) => listener,
            Err(err) => panic!("Failed to bind TCP listener: {err}"),
        };
        let listen_addr = match listener.local_addr() {
            Ok(addr) => addr,
            Err(err) => panic!("Failed to get local address: {err}"),
        };

        let client_task = tokio::spawn(async move {
            let mut stream = match TcpStream::connect(listen_addr).await {
                Ok(stream) => stream,
                Err(err) => panic!("Client failed to connect: {err}"),
            };

            if let Err(err) = stream.write_all(TEST_SIP_REQUEST).await {
                panic!("Client failed to write SIP request: {err}");
            }
        });

        let (server_stream, peer_addr) = match listener.accept().await {
            Ok(res) => res,
            Err(err) => panic!("Failed to accept TCP stream: {err}"),
        };

        let res =
            handle_tcp_connection(server_stream, sentrypeer_config, peer_addr, listen_addr).await;
        assert!(res.is_ok());

        if let Err(err) = client_task.await {
            panic!("Client task failed: {err}");
        }

        unsafe {
            let mut conf_ptr = sentrypeer_c_config;
            sentrypeer_config_destroy(&mut conf_ptr);
        }
    }

    #[tokio::test]
    #[serial]
    async fn test_handle_tcp_connection_invalid_packet() {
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

        let listener = match TcpListener::bind("127.0.0.1:0").await {
            Ok(listener) => listener,
            Err(err) => panic!("Failed to bind TCP listener: {err}"),
        };
        let listen_addr = match listener.local_addr() {
            Ok(addr) => addr,
            Err(err) => panic!("Failed to get local address: {err}"),
        };

        let client_task = tokio::spawn(async move {
            let mut stream = match TcpStream::connect(listen_addr).await {
                Ok(stream) => stream,
                Err(err) => panic!("Client failed to connect: {err}"),
            };

            if let Err(err) = stream.write_all(b"NOT A VALID SIP PACKET\r\n\r\n").await {
                panic!("Client failed to write data: {err}");
            }

            // The connection closes without a reply
            let mut reply = Vec::new();
            if let Err(err) = stream.read_to_end(&mut reply).await {
                panic!("Client failed to read: {err}");
            }
            assert!(reply.is_empty());
        });

        let (server_stream, peer_addr) = match listener.accept().await {
            Ok(res) => res,
            Err(err) => panic!("Failed to accept TCP stream: {err}"),
        };

        let res =
            handle_tcp_connection(server_stream, sentrypeer_config, peer_addr, listen_addr).await;
        assert!(res.is_ok());

        if let Err(err) = client_task.await {
            panic!("Client task failed: {err}");
        }

        unsafe {
            let mut conf_ptr = sentrypeer_c_config;
            sentrypeer_config_destroy(&mut conf_ptr);
        }
    }

    /// Runs handle_tcp_connection() for a client that writes `parts` 50 ms
    /// apart, then half-closes if `close`. Returns what the client read
    /// until the server closed, and the client's address.
    async fn exchange(
        db_file: Option<&str>,
        parts: Vec<Vec<u8>>,
        close: bool,
    ) -> (Vec<u8>, SocketAddr) {
        let sentrypeer_c_config = responsive_test_config(db_file);
        let sentrypeer_config = SentryPeerConfig {
            p: sentrypeer_c_config,
        };
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|err| panic!("Failed to bind TCP listener: {err}"));
        let listen_addr = listener
            .local_addr()
            .unwrap_or_else(|err| panic!("Failed to get local address: {err}"));

        let client_task = tokio::spawn(async move {
            let mut stream = TcpStream::connect(listen_addr)
                .await
                .unwrap_or_else(|err| panic!("Client failed to connect: {err}"));
            let client_addr = stream
                .local_addr()
                .unwrap_or_else(|err| panic!("Failed to get client address: {err}"));
            for part in parts {
                let _ = stream.write_all(&part).await;
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            if close {
                let _ = stream.shutdown().await;
            }
            let mut reply = Vec::new();
            let _ = stream.read_to_end(&mut reply).await;
            (reply, client_addr)
        });

        let (server_stream, peer_addr) = listener
            .accept()
            .await
            .unwrap_or_else(|err| panic!("Failed to accept TCP stream: {err}"));
        let res =
            handle_tcp_connection(server_stream, sentrypeer_config, peer_addr, listen_addr).await;
        assert!(res.is_ok());
        let result = client_task
            .await
            .unwrap_or_else(|err| panic!("Client task failed: {err}"));

        unsafe {
            let mut conf_ptr = sentrypeer_c_config;
            sentrypeer_config_destroy(&mut conf_ptr);
        }
        result
    }

    /// An INVITE with a `body_len` byte body
    fn invite(call_id: &str, body_len: usize) -> Vec<u8> {
        format!(
            "INVITE sip:100@127.0.0.1 SIP/2.0\r\n\
             Via: SIP/2.0/TCP 127.0.0.1:5060;branch=z9hG4bK-{call_id}\r\n\
             From: <sip:test@127.0.0.1>;tag=1\r\n\
             To: <sip:100@127.0.0.1>\r\n\
             Call-ID: {call_id}\r\n\
             CSeq: 1 INVITE\r\n\
             Content-Type: application/sdp\r\n\
             Content-Length: {body_len}\r\n\r\n{}",
            "v".repeat(body_len)
        )
        .into_bytes()
    }

    fn contains(reply: &[u8], part: &str) -> bool {
        String::from_utf8_lossy(reply).contains(part)
    }

    #[tokio::test]
    #[serial]
    async fn test_handle_tcp_connection_split_and_large_requests() {
        // A request split inside its headers
        let (first, rest) = TEST_SIP_REQUEST.split_at(60);
        let (reply, _) = exchange(None, vec![first.to_vec(), rest.to_vec()], false).await;
        assert!(contains(
            &reply,
            "Call-ID: test-tcp-call-id-1234@127.0.0.1\r\n"
        ));

        // One over several reads and longer than one 1024 byte read, split
        // inside its body
        let request = invite("large-tcp", 3000);
        let parts = request.chunks(1000).map(<[u8]>::to_vec).collect();
        let (reply, _) = exchange(None, parts, false).await;
        assert!(contains(&reply, "Call-ID: large-tcp\r\n"));
    }

    #[tokio::test]
    #[serial]
    async fn test_handle_tcp_connection_incomplete_requests() {
        // A body longer than the limit is not waited for
        let request = invite("too-long", 0);
        let too_long = String::from_utf8_lossy(&request).replace(
            "Content-Length: 0",
            &format!("Content-Length: {MAX_STREAM_MESSAGE_LEN}"),
        );
        let (reply, _) = exchange(None, vec![too_long.into_bytes()], false).await;
        assert!(reply.is_empty());

        // The client stops before the end of the body
        let mut request = invite("cut-short", 100);
        request.truncate(request.len() - 10);
        let (reply, _) = exchange(None, vec![request], true).await;
        assert!(reply.is_empty());
    }

    // The paused clock moves on whenever every task is waiting
    #[tokio::test(start_paused = true)]
    #[serial]
    async fn test_handle_tcp_connection_times_out() {
        // The client sends half a request and waits
        let request = invite("slow", 0);
        let exchange = exchange(None, vec![request[..40].to_vec()], false);
        let (reply, _) = tokio::time::timeout(STREAM_TIMEOUT * 2, exchange)
            .await
            .unwrap_or_else(|_| panic!("The server did not time out"));
        assert!(reply.is_empty());
    }

    #[tokio::test]
    #[serial]
    async fn test_handle_tcp_connection_replies_when_saving_fails() {
        let db_file = Some("/nonexistent/test-tcp-saving-fails.db");
        let (reply, _) = exchange(db_file, vec![TEST_SIP_REQUEST.to_vec()], false).await;
        assert!(contains(
            &reply,
            "Call-ID: test-tcp-call-id-1234@127.0.0.1\r\n"
        ));
    }

    #[tokio::test]
    #[serial]
    async fn test_handle_tcp_connection_via_source() {
        // The advertised address and port differ from the client's
        let request = String::from_utf8_lossy(TEST_SIP_REQUEST).replace(
            "Via: SIP/2.0/TCP 127.0.0.1:5060;branch",
            "Via: SIP/2.0/TCP 192.0.2.1:5099;rport;branch",
        );
        let (reply, client) = exchange(None, vec![request.into_bytes()], false).await;
        let via = format!(
            "Via: SIP/2.0/TCP 192.0.2.1:5099;received=127.0.0.1;rport={};branch=z9hG4bK-1234\r\n",
            client.port()
        );
        assert!(contains(&reply, &via));
    }
}
