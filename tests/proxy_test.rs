//! `proxy::connect_upstream` against fake upstreams: chain detection and
//! every combination of keys at the two ends.

use rtltcp_next::encryption::{self, Key, KEY_LEN};
use rtltcp_next::error::RtlTcpError;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::Duration;

const HEADER: &[u8; 12] = b"RTL0\x00\x00\x00\x05\x00\x00\x00\x1d";

/// How the fake upstream answers the chain probe.
#[derive(Clone, Copy)]
enum Upstream {
    /// A plain rtl_tcp server: never answers the probe.
    NoAck,
    /// An rtltcp-next server without a key.
    Plain,
    /// An rtltcp-next server with this key.
    Encrypted(Key),
}

/// Start a fake upstream; `serve` runs on its socket after the probe is
/// answered (and, when encrypted, the handshake has succeeded).
fn start_upstream<F>(kind: Upstream, serve: F) -> (u16, thread::JoinHandle<()>)
where
    F: FnOnce(TcpStream, Option<encryption::Session>) + Send + 'static,
{
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let h = thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(HEADER).unwrap();
        let mut probe = [0u8; 5];
        s.read_exact(&mut probe).unwrap();
        assert_eq!(probe[0], 0xF0);
        let session = match kind {
            Upstream::NoAck => {
                thread::sleep(Duration::from_millis(400));
                None
            }
            Upstream::Plain => {
                s.write_all(&encryption::chain_ack(false)).unwrap();
                None
            }
            Upstream::Encrypted(key) => {
                s.write_all(&encryption::chain_ack(true)).unwrap();
                match encryption::upstream_handshake(&mut s, &key) {
                    Ok(session) => Some(session),
                    Err(_) => return, // closes the connection
                }
            }
        };
        serve(s, session);
    });
    (port, h)
}

fn connect(
    port: u16,
    key: Option<Key>,
) -> Result<rtltcp_next::proxy::UpstreamConnection, RtlTcpError> {
    rtltcp_next::proxy::connect_upstream("127.0.0.1", port, key, Duration::from_millis(200))
}

fn config_error(r: Result<rtltcp_next::proxy::UpstreamConnection, RtlTcpError>) -> String {
    match r {
        Err(RtlTcpError::Config(msg)) => msg,
        Err(e) => panic!("expected a configuration error, got {e}"),
        Ok(_) => panic!("expected a configuration error, got a connection"),
    }
}

#[test]
fn plain_chain_is_detected() {
    let (port, h) = start_upstream(Upstream::Plain, |_, _| {});
    let conn = connect(port, None).unwrap();
    assert!(conn.is_chain);
    assert!(conn.session.is_none());
    assert_eq!(&conn.magic_packet, HEADER);
    h.join().unwrap();
}

#[test]
fn upstream_without_chain_support_is_plain() {
    let (port, h) = start_upstream(Upstream::NoAck, |_, _| {});
    let conn = connect(port, None).unwrap();
    assert!(!conn.is_chain);
    assert!(conn.session.is_none());
    h.join().unwrap();
}

#[test]
fn encrypted_samples_and_commands_roundtrip() {
    let key = [0x42u8; KEY_LEN];
    let (port, h) = start_upstream(Upstream::Encrypted(key), |s, session| {
        let (mut w, mut r) = session.unwrap().split(s.try_clone().unwrap(), s);
        w.write_all(&[0x11; 1000]).unwrap();
        // The commands the proxy forwards arrive decrypted and intact.
        assert_eq!(r.read_frame().unwrap(), [0x01, 0x11, 0x22, 0x33, 0x44]);
        assert_eq!(r.read_frame().unwrap(), [0x0e, 0, 0, 0, 0]);
    });

    let conn = connect(port, Some(key)).unwrap();
    assert!(conn.is_chain);
    let session = conn.session.expect("encrypted session");
    let (mut w, mut r) = session.split(conn.stream.try_clone().unwrap(), conn.stream);
    assert_eq!(r.read_frame().unwrap(), vec![0x11; 1000]);
    w.write_all(&[0x01, 0x11, 0x22, 0x33, 0x44]).unwrap();
    w.write_all(&[0x0e, 0, 0, 0, 0]).unwrap();
    h.join().unwrap();
}

#[test]
fn different_keys_are_refused() {
    let (port, h) = start_upstream(Upstream::Encrypted([1u8; KEY_LEN]), |_, _| {
        panic!("upstream must not accept a proxy with another key")
    });
    let msg = config_error(connect(port, Some([2u8; KEY_LEN])));
    assert!(msg.contains("key"), "{msg}");
    h.join().unwrap();
}

#[test]
fn key_on_proxy_only_is_refused() {
    let (port, h) = start_upstream(Upstream::Plain, |_, _| {});
    let msg = config_error(connect(port, Some([1u8; KEY_LEN])));
    assert!(msg.contains("upstream has no key"), "{msg}");
    h.join().unwrap();
}

#[test]
fn key_on_upstream_only_is_refused() {
    let (port, h) = start_upstream(Upstream::Encrypted([1u8; KEY_LEN]), |_, _| {
        panic!("no handshake should have happened")
    });
    let msg = config_error(connect(port, None));
    assert!(msg.contains("requires encryption"), "{msg}");
    h.join().unwrap();
}

#[test]
fn key_with_a_non_chain_upstream_is_refused() {
    let (port, h) = start_upstream(Upstream::NoAck, |_, _| {});
    let msg = config_error(connect(port, Some([1u8; KEY_LEN])));
    assert!(msg.contains("did not answer the chain probe"), "{msg}");
    h.join().unwrap();
}
