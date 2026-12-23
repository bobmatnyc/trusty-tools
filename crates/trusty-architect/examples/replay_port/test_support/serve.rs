//! The recorded dashboard's loopback server for the `replay_port` self-test mirror (#12087).
//!
//! Why: the replay tests need a port that plays recorded replies; it binds an
//! ephemeral loopback port, so it sits in a `test_support/` directory, the
//! test context ADR-0032's `check_no_tcp_listeners.sh` exempts.
//! What: [`serve`] binds `127.0.0.1:0` and answers each request path with its
//! raw recorded reply.
//! Test: `runtime_selftest_recordings_replay_clean_against_the_port`.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};

/// The driver's `serve`: each request path gets its raw reply; with no
/// replies, the address of a port just closed.
pub fn serve(replies: Option<BTreeMap<String, String>>) -> std::io::Result<SocketAddr> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let addr = listener.local_addr()?;
    if let Some(replies) = replies {
        std::thread::spawn(move || {
            for mut conn in listener.incoming().flatten() {
                let (mut head, mut buf) = (Vec::new(), [0_u8; 4096]);
                while !head.ends_with(b"\r\n\r\n") {
                    match conn.read(&mut buf) {
                        Ok(n) if n > 0 => head.extend_from_slice(&buf[..n]),
                        _ => break,
                    }
                }
                let head = String::from_utf8_lossy(&head);
                let path = head.split_whitespace().nth(1).unwrap_or_default();
                if let Some(reply) = replies.get(path) {
                    let _ = conn.write_all(reply.as_bytes());
                }
            }
        });
    }
    Ok(addr)
}
