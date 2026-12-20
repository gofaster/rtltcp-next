use crate::control;
use crate::encryption::{self, Key, Session, HANDSHAKE_TIMEOUT};
use crate::error::RtlTcpError;
use std::io::{ErrorKind, Read, Write};
use std::net::TcpStream;
use std::time::Duration;
use tracing::{debug, info};

pub struct UpstreamConnection {
    pub stream: TcpStream,
    /// The upstream answered the 0xF0 chain probe (it is an rtltcp-next server).
    pub is_chain: bool,
    /// Set when the link is encrypted; split it over the stream to read
    /// samples and send commands.
    pub session: Option<Session>,
    pub magic_packet: [u8; 12],
}

/// Connect to the upstream, detect an rtltcp-next chain, and, when a key is
/// given, establish the encrypted session.
///
/// Encryption must be configured the same way at both ends. A key on only
/// one side, or different keys, is an error: nothing is sent unencrypted
/// that was meant to be encrypted, and the upstream never acts on commands
/// it cannot authenticate.
pub fn connect_upstream(
    host: &str,
    port: u16,
    key: Option<Key>,
    timeout: Duration,
) -> Result<UpstreamConnection, RtlTcpError> {
    let addr = format!("{host}:{port}");
    info!("connecting to upstream {addr}");
    let mut stream = TcpStream::connect(&addr)
        .map_err(|e| RtlTcpError::Network(format!("failed to connect upstream: {e}")))?;
    stream.set_read_timeout(Some(timeout))?;

    let mut magic = [0u8; 12];
    stream
        .read_exact(&mut magic)
        .map_err(|e| RtlTcpError::Network(format!("failed to read upstream magic: {e}")))?;

    stream.write_all(&encryption::chain_probe())?;

    let mut ack = [0u8; 5];
    // None: not an rtltcp-next upstream; Some(true): it requires encryption.
    let upstream_encrypted = match stream.read_exact(&mut ack) {
        Ok(()) if ack[0] == control::CMD_CHAIN_DETECT => {
            info!("chain detection: upstream supports proxy protocol");
            Some(encryption::ack_requires_encryption(&ack))
        }
        _ => {
            debug!("no chain detect ack, using plain TCP");
            None
        }
    };

    let session = match (key, upstream_encrypted) {
        (Some(_), None) => {
            return Err(RtlTcpError::Config(
                "--key is set, but the upstream did not answer the chain probe, so it is not an \
                 rtltcp-next server that can encrypt"
                    .into(),
            ))
        }
        (Some(_), Some(false)) => {
            return Err(RtlTcpError::Config(
                "--key is set, but the upstream has no key; start it with the same --key or \
                 --key-file (and --replica-port)"
                    .into(),
            ))
        }
        (None, Some(true)) => return Err(RtlTcpError::Config(
            "the upstream requires encryption; start the proxy with the same --key or --key-file"
                .into(),
        )),
        (Some(key), Some(true)) => {
            info!("performing encrypted handshake");
            stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
            let session =
                encryption::proxy_handshake(&mut stream, &key).map_err(handshake_error)?;
            info!("encrypted chain established");
            Some(session)
        }
        (None, _) => None,
    };

    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    Ok(UpstreamConnection {
        stream,
        is_chain: upstream_encrypted.is_some(),
        session,
        magic_packet: magic,
    })
}

/// Explain a failed handshake. The upstream closes the connection when our
/// key differs from its own, so an early end means a key mismatch too.
fn handshake_error(e: std::io::Error) -> RtlTcpError {
    RtlTcpError::Config(match e.kind() {
        ErrorKind::UnexpectedEof | ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted => {
            format!(
                "the upstream closed the connection during the encrypted handshake; its key \
                 probably differs from ours ({e})"
            )
        }
        _ => format!("encrypted handshake failed: {e}"),
    })
}
