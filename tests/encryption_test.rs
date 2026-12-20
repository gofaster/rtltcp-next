//! The encrypted chain's public API over real TCP sockets.

use rtltcp_next::encryption::{proxy_handshake, upstream_handshake, KEY_LEN};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::Duration;

fn tcp_pair() -> (TcpStream, TcpStream) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let a = TcpStream::connect(l.local_addr().unwrap()).unwrap();
    let (b, _) = l.accept().unwrap();
    for s in [&a, &b] {
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    }
    (a, b)
}

#[test]
fn samples_and_commands_roundtrip_over_tcp() {
    let key = [0x42u8; KEY_LEN];
    let (mut proxy, mut upstream) = tcp_pair();

    let up = thread::spawn(move || {
        let session = upstream_handshake(&mut upstream, &key).unwrap();
        let (mut w, mut r) = session.split(upstream.try_clone().unwrap(), upstream);
        for i in 0..10u8 {
            w.write_all(&vec![i; 256 * 1024]).unwrap();
        }
        r.read_frame().unwrap()
    });

    let session = proxy_handshake(&mut proxy, &key).unwrap();
    let (mut w, mut r) = session.split(proxy.try_clone().unwrap(), proxy);
    for i in 0..10u8 {
        assert_eq!(r.read_frame().unwrap(), vec![i; 256 * 1024]);
    }
    w.write_all(&[0x07, 0, 0, 0, 1]).unwrap();
    assert_eq!(up.join().unwrap(), [0x07, 0, 0, 0, 1]);
}

#[test]
fn data_on_the_wire_is_not_plaintext() {
    let key = [0x11u8; KEY_LEN];
    let (mut proxy, mut upstream) = tcp_pair();
    let up = thread::spawn(move || {
        let session = upstream_handshake(&mut upstream, &key).unwrap();
        let (mut w, _) = session.split(upstream.try_clone().unwrap(), upstream);
        w.write_all(&[0xAA; 4096]).unwrap();
    });
    proxy_handshake(&mut proxy, &key).unwrap();
    up.join().unwrap();
    let mut wire = vec![0u8; 4 + 4096 + 16];
    proxy.read_exact(&mut wire).unwrap();
    let aa = wire.iter().filter(|&&b| b == 0xAA).count();
    assert!(aa < 100, "{aa} plaintext-looking bytes on the wire");
}

#[test]
fn different_keys_fail_the_handshake() {
    let (mut proxy, mut upstream) = tcp_pair();
    let up = thread::spawn(move || upstream_handshake(&mut upstream, &[2u8; KEY_LEN]).is_ok());
    let proxy_ok = proxy_handshake(&mut proxy, &[1u8; KEY_LEN]).is_ok();
    assert!(!up.join().unwrap(), "upstream accepted a wrong key");
    assert!(!proxy_ok, "proxy got a session with a wrong key");
}
