//! Encrypted proxy chain: authenticated encryption of the link between a
//! proxy and its upstream rtltcp-next server, using XChaCha20-Poly1305 with a
//! pre-shared 32-byte key (`--key` / `--key-file`).
//!
//! # Protocol
//!
//! After the upstream's 12-byte connect header, the proxy sends the 0xF0
//! chain probe. The upstream answers with [`chain_ack`]; bit 0 of its last
//! byte is set when the upstream has a key and requires encryption. If both
//! sides have a key, they then run the handshake:
//!
//! 1. proxy → upstream: a random 16-byte session prefix `Pp`
//! 2. upstream → proxy: a random 16-byte session prefix `Pu`
//! 3. proxy → upstream: confirmation frame
//! 4. upstream → proxy: confirmation frame
//!
//! A confirmation frame encrypts a fixed string with associated data
//! `role || Pp || Pu`, so it only verifies with the same key and for this
//! session. A wrong key is detected before any command or sample is
//! accepted.
//!
//! Everything after the handshake is framed: a big-endian `u32` ciphertext
//! length, then the ciphertext (plaintext plus a 16-byte tag). Each side
//! seals its frames with nonce `own prefix || u64 frame counter`, starting
//! at 0 with the confirmation frame. A frame that fails authentication is
//! an error; the connection is then closed rather than resynchronised.
//!
//! Upstream → proxy frames carry I/Q samples; proxy → upstream frames carry
//! whole 5-byte rtl_tcp commands.

use std::io::{self, ErrorKind, Read, Write};
use std::time::Duration;

use chacha20poly1305::aead::{AeadInPlace, KeyInit};
use chacha20poly1305::{Tag, XChaCha20Poly1305, XNonce};

/// Length of the pre-shared key, in bytes.
pub const KEY_LEN: usize = 32;
/// A pre-shared key.
pub type Key = [u8; KEY_LEN];

/// Largest ciphertext a frame may carry (and that a reader will allocate).
pub const MAX_FRAME_LEN: usize = 4 * 1024 * 1024;

/// How long either side waits for the other during the handshake.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// Bit in the chain-probe ack's last byte: the upstream requires encryption.
const CHAIN_ACK_ENCRYPTED: u8 = 0x01;

const PREFIX_LEN: usize = 16;
const TAG_LEN: usize = 16;
const CONFIRMATION: &[u8] = b"rtltcp-next encrypted chain v1";

/// The 0xF0 chain probe a proxy sends to its upstream.
pub fn chain_probe() -> [u8; 5] {
    [crate::control::CMD_CHAIN_DETECT, b'P', b'R', b'O', b'X']
}

/// The upstream's answer to the 0xF0 chain probe.
pub fn chain_ack(encrypted: bool) -> [u8; 5] {
    let flags = if encrypted { CHAIN_ACK_ENCRYPTED } else { 0 };
    [crate::control::CMD_CHAIN_DETECT, 0, 0, 0, flags]
}

/// Whether a chain-probe ack says the upstream requires encryption.
pub fn ack_requires_encryption(ack: &[u8; 5]) -> bool {
    ack[4] & CHAIN_ACK_ENCRYPTED != 0
}

fn invalid(msg: &str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, msg.to_string())
}

fn random_prefix() -> [u8; PREFIX_LEN] {
    use rand::Rng;
    let mut p = [0u8; PREFIX_LEN];
    rand::thread_rng().fill(&mut p);
    p
}

/// Seals or opens the frames of one direction, with its own counter.
struct Direction {
    cipher: XChaCha20Poly1305,
    prefix: [u8; PREFIX_LEN],
    counter: u64,
}

impl Direction {
    fn new(key: &Key, prefix: [u8; PREFIX_LEN]) -> Self {
        Self {
            cipher: XChaCha20Poly1305::new(key.into()),
            prefix,
            counter: 0,
        }
    }

    fn next_nonce(&mut self) -> io::Result<XNonce> {
        let mut nonce = [0u8; 24];
        nonce[..PREFIX_LEN].copy_from_slice(&self.prefix);
        nonce[PREFIX_LEN..].copy_from_slice(&self.counter.to_be_bytes());
        self.counter = self
            .counter
            .checked_add(1)
            .ok_or_else(|| invalid("frame counter exhausted"))?;
        Ok(nonce.into())
    }

    /// Encrypt `buf` in place; returns the tag.
    fn seal(&mut self, buf: &mut [u8], aad: &[u8]) -> io::Result<Tag> {
        let nonce = self.next_nonce()?;
        self.cipher
            .encrypt_in_place_detached(&nonce, aad, buf)
            .map_err(|_| invalid("encryption failed"))
    }

    /// Decrypt a frame body (ciphertext then tag) in place, leaving the
    /// plaintext.
    fn open(&mut self, mut body: Vec<u8>, aad: &[u8]) -> io::Result<Vec<u8>> {
        let nonce = self.next_nonce()?;
        let tag_at = body.len() - TAG_LEN;
        let tag = Tag::clone_from_slice(&body[tag_at..]);
        body.truncate(tag_at);
        self.cipher
            .decrypt_in_place_detached(&nonce, aad, &mut body, &tag)
            .map_err(|_| invalid("frame failed authentication (wrong key or corrupted data)"))?;
        Ok(body)
    }
}

/// Writes encrypted frames. Each `write` call sends its buffer as whole
/// frames, so a short socket write can never desynchronise the stream.
pub struct FrameWriter<W> {
    inner: W,
    seal: Direction,
    frame: Vec<u8>,
}

impl<W: Write> FrameWriter<W> {
    fn new(inner: W, seal: Direction) -> Self {
        Self {
            inner,
            seal,
            frame: Vec::new(),
        }
    }

    /// Seal `plaintext` and write it as one frame with a single `write_all`,
    /// reusing one buffer for every frame.
    fn write_frame(&mut self, plaintext: &[u8], aad: &[u8]) -> io::Result<()> {
        self.frame.clear();
        self.frame.extend_from_slice(&[0; 4]);
        self.frame.extend_from_slice(plaintext);
        let tag = self.seal.seal(&mut self.frame[4..], aad)?;
        self.frame.extend_from_slice(&tag);
        let len = (self.frame.len() - 4) as u32;
        self.frame[..4].copy_from_slice(&len.to_be_bytes());
        self.inner.write_all(&self.frame)
    }
}

impl<W: Write> Write for FrameWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let n = buf.len().min(MAX_FRAME_LEN - TAG_LEN);
        self.write_frame(&buf[..n], &[])?;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Reads and authenticates encrypted frames.
///
/// A read timeout (`WouldBlock`/`TimedOut`) part-way through a frame is
/// returned to the caller, and the next call resumes the same frame.
pub struct FrameReader<R> {
    inner: R,
    open: Direction,
    header: [u8; 4],
    /// The frame body once its header has been read; empty before that.
    body: Vec<u8>,
    /// Bytes read so far of the header, or of the body once it exists.
    filled: usize,
}

impl<R: Read> FrameReader<R> {
    fn new(inner: R, open: Direction) -> Self {
        Self {
            inner,
            open,
            header: [0; 4],
            body: Vec::new(),
            filled: 0,
        }
    }

    fn fill(inner: &mut R, buf: &mut [u8], filled: &mut usize) -> io::Result<()> {
        while *filled < buf.len() {
            match inner.read(&mut buf[*filled..]) {
                Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
                Ok(n) => *filled += n,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn read_frame_with(&mut self, aad: &[u8]) -> io::Result<Vec<u8>> {
        if self.body.is_empty() {
            Self::fill(&mut self.inner, &mut self.header, &mut self.filled)?;
            let len = u32::from_be_bytes(self.header) as usize;
            if !(TAG_LEN..=MAX_FRAME_LEN).contains(&len) {
                return Err(invalid(&format!("invalid frame length {len}")));
            }
            self.body = vec![0; len];
            self.filled = 0;
        }
        Self::fill(&mut self.inner, &mut self.body, &mut self.filled)?;
        self.filled = 0;
        self.open.open(std::mem::take(&mut self.body), aad)
    }

    /// Read the next frame's plaintext.
    pub fn read_frame(&mut self) -> io::Result<Vec<u8>> {
        self.read_frame_with(&[])
    }
}

/// An established encrypted session.
pub struct Session {
    send: Direction,
    recv: Direction,
}

impl Session {
    /// Wrap the two directions of the connection (usually clones of the
    /// same socket, so they can be used from different threads).
    pub fn split<W: Write, R: Read>(
        self,
        writer: W,
        reader: R,
    ) -> (FrameWriter<W>, FrameReader<R>) {
        (
            FrameWriter::new(writer, self.send),
            FrameReader::new(reader, self.recv),
        )
    }
}

fn send_confirmation(stream: &mut impl Write, d: Direction, aad: &[u8]) -> io::Result<Direction> {
    let mut w = FrameWriter::new(stream, d);
    w.write_frame(CONFIRMATION, aad)?;
    Ok(w.seal)
}

fn receive_confirmation(stream: &mut impl Read, d: Direction, aad: &[u8]) -> io::Result<Direction> {
    let mut r = FrameReader::new(stream, d);
    let confirmation = r.read_frame_with(aad).map_err(|e| match e.kind() {
        ErrorKind::InvalidData => invalid("the peer's key differs from ours"),
        _ => e,
    })?;
    if confirmation != CONFIRMATION {
        return Err(invalid("unexpected handshake confirmation"));
    }
    Ok(r.open)
}

/// Run the handshake. The proxy (`initiator`) sends its prefix and its
/// confirmation first; the upstream answers each.
fn handshake(stream: &mut (impl Read + Write), key: &Key, initiator: bool) -> io::Result<Session> {
    let mine = random_prefix();
    let mut theirs = [0u8; PREFIX_LEN];
    if initiator {
        stream.write_all(&mine)?;
        stream.read_exact(&mut theirs)?;
    } else {
        stream.read_exact(&mut theirs)?;
        stream.write_all(&mine)?;
    }

    // Each confirmation binds the sender's role and both prefixes, in
    // proxy-then-upstream order.
    let (proxy, upstream) = if initiator {
        (mine, theirs)
    } else {
        (theirs, mine)
    };
    let aad = |role: u8| [&[role][..], &proxy, &upstream].concat();
    let (my_role, their_role) = if initiator {
        (b'P', b'U')
    } else {
        (b'U', b'P')
    };

    let send = Direction::new(key, mine);
    let recv = Direction::new(key, theirs);
    let (send, recv) = if initiator {
        let send = send_confirmation(stream, send, &aad(my_role))?;
        (send, receive_confirmation(stream, recv, &aad(their_role))?)
    } else {
        let recv = receive_confirmation(stream, recv, &aad(their_role))?;
        (send_confirmation(stream, send, &aad(my_role))?, recv)
    };
    Ok(Session { send, recv })
}

/// Run the handshake from the proxy's side, after the chain-probe ack.
pub fn proxy_handshake(stream: &mut (impl Read + Write), key: &Key) -> io::Result<Session> {
    handshake(stream, key, true)
}

/// Run the handshake from the upstream's side, after sending the ack.
pub fn upstream_handshake(stream: &mut (impl Read + Write), key: &Key) -> io::Result<Session> {
    handshake(stream, key, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;
    use std::thread;
    use std::time::Duration;

    fn handshake_pair(
        proxy_key: Key,
        upstream_key: Key,
    ) -> (io::Result<Session>, io::Result<Session>) {
        let (mut a, mut b) = UnixStream::pair().unwrap();
        for s in [&a, &b] {
            s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        }
        let up = thread::spawn(move || {
            let r = upstream_handshake(&mut b, &upstream_key);
            drop(b); // a failed upstream closes the connection
            r
        });
        let proxy = proxy_handshake(&mut a, &proxy_key);
        (proxy, up.join().unwrap())
    }

    /// The frames `session` produces for `data`, as bytes on the wire.
    fn sealed(session: Session, data: &[u8]) -> Vec<u8> {
        let (mut w, _) = session.split(Vec::new(), io::empty());
        w.write_all(data).unwrap();
        w.inner
    }

    #[test]
    fn handshake_and_frames_roundtrip_both_ways() {
        let key = [7u8; KEY_LEN];
        let (mut a, mut b) = UnixStream::pair().unwrap();
        let up = thread::spawn(move || {
            let s = upstream_handshake(&mut b, &key).unwrap();
            let (mut w, mut r) = s.split(b.try_clone().unwrap(), b);
            w.write_all(b"samples-1").unwrap();
            w.write_all(b"samples-2").unwrap();
            r.read_frame().unwrap()
        });
        let s = proxy_handshake(&mut a, &key).unwrap();
        let (mut w, mut r) = s.split(a.try_clone().unwrap(), a);
        assert_eq!(r.read_frame().unwrap(), b"samples-1");
        assert_eq!(r.read_frame().unwrap(), b"samples-2");
        w.write_all(&[0x01, 0, 0, 0, 1]).unwrap();
        assert_eq!(up.join().unwrap(), [0x01, 0, 0, 0, 1]);
    }

    #[test]
    fn handshake_fails_on_both_sides_with_different_keys() {
        let (proxy, up) = handshake_pair([1u8; KEY_LEN], [2u8; KEY_LEN]);
        let up_err = up.err().expect("upstream must reject the proxy's key");
        assert_eq!(up_err.kind(), ErrorKind::InvalidData);
        assert!(proxy.is_err(), "proxy must not get a session");
    }

    #[test]
    fn tampered_frame_is_rejected() {
        let key = [3u8; KEY_LEN];
        let (proxy, up) = handshake_pair(key, key);
        let mut frame = sealed(up.unwrap(), b"hello");
        let last = frame.len() - 1;
        frame[last] ^= 1;
        let (_, mut r) = proxy.unwrap().split(io::sink(), &frame[..]);
        let err = r.read_frame().unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidData);
    }

    #[test]
    fn replayed_frame_is_rejected() {
        let key = [4u8; KEY_LEN];
        let (proxy, up) = handshake_pair(key, key);
        let frame = sealed(up.unwrap(), b"once");
        let mut twice = frame.clone();
        twice.extend_from_slice(&frame);
        let (_, mut r) = proxy.unwrap().split(io::sink(), &twice[..]);
        assert_eq!(r.read_frame().unwrap(), b"once");
        assert_eq!(r.read_frame().unwrap_err().kind(), ErrorKind::InvalidData);
    }

    #[test]
    fn oversized_frame_length_is_rejected_without_allocating() {
        let key = [5u8; KEY_LEN];
        let (proxy, _) = handshake_pair(key, key);
        let bogus = (u32::MAX).to_be_bytes();
        let (_, mut r) = proxy.unwrap().split(io::sink(), &bogus[..]);
        let err = r.read_frame().unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidData);
    }

    #[test]
    fn reader_resumes_a_frame_after_a_timeout() {
        let key = [6u8; KEY_LEN];
        let (proxy, up) = handshake_pair(key, key);
        let frame = sealed(up.unwrap(), b"split across a timeout");

        let (mut tx, rx_sock) = UnixStream::pair().unwrap();
        rx_sock
            .set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        let (_, mut r) = proxy.unwrap().split(io::sink(), rx_sock);
        tx.write_all(&frame[..7]).unwrap();
        let e = r.read_frame().unwrap_err();
        assert!(matches!(
            e.kind(),
            ErrorKind::WouldBlock | ErrorKind::TimedOut
        ));
        tx.write_all(&frame[7..]).unwrap();
        assert_eq!(r.read_frame().unwrap(), b"split across a timeout");
    }

    #[test]
    fn large_writes_are_split_into_valid_frames() {
        let key = [8u8; KEY_LEN];
        let (proxy, up) = handshake_pair(key, key);
        let data = vec![0x5a; MAX_FRAME_LEN + 1000];
        let wire = sealed(up.unwrap(), &data);
        let (_, mut r) = proxy.unwrap().split(io::sink(), &wire[..]);
        let mut got = r.read_frame().unwrap();
        got.extend(r.read_frame().unwrap());
        assert_eq!(got, data);
    }

    #[test]
    fn chain_ack_flag() {
        assert!(ack_requires_encryption(&chain_ack(true)));
        assert!(!ack_requires_encryption(&chain_ack(false)));
        assert_eq!(chain_ack(false), [0xF0, 0, 0, 0, 0]);
    }
}
