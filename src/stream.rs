use std::collections::HashMap;
use std::io::{ErrorKind, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use tokio::sync::broadcast;
use tracing::{debug, info, warn};

pub const DEFAULT_BROADCAST_CAPACITY: usize = 64;

/// True for errors that just mean the peer closed or dropped the connection.
pub fn is_disconnect_err(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        ErrorKind::UnexpectedEof
            | ErrorKind::ConnectionReset
            | ErrorKind::BrokenPipe
            | ErrorKind::ConnectionAborted
            | ErrorKind::NotConnected
    )
}

/// Log why a client's connection ended: `<role> <peer> disconnected` at info,
/// with the OS error at debug, when the peer just went away; the error at warn
/// otherwise. `what` says what failed, e.g. "write failed".
pub fn log_connection_end(role: &str, peer: SocketAddr, what: &str, e: &std::io::Error) {
    if is_disconnect_err(e) {
        info!("{role} {peer} disconnected");
        debug!("{role} {peer}: {what}: {e}");
    } else {
        warn!("{role} {peer}: {what}: {e}");
    }
}

/// The connected clients' sockets, so a limit can count the live ones and
/// shutdown can close them all (which also unblocks threads reading them).
#[derive(Clone, Default)]
pub struct OpenClients(Arc<Mutex<ClientTable>>);

#[derive(Default)]
struct ClientTable {
    next_id: u64,
    streams: HashMap<u64, TcpStream>,
}

/// A tracked client; dropping it stops tracking (and closes our copy of the
/// socket), however the client's handling ends.
pub struct Registration {
    clients: OpenClients,
    id: u64,
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.clients.lock().streams.remove(&self.id);
    }
}

impl OpenClients {
    /// Track a client until the returned registration is dropped.
    pub fn add(&self, stream: &TcpStream) -> std::io::Result<Registration> {
        let stream = stream.try_clone()?;
        let mut table = self.lock();
        let id = table.next_id;
        table.next_id += 1;
        table.streams.insert(id, stream);
        Ok(Registration {
            clients: self.clone(),
            id,
        })
    }

    pub fn len(&self) -> usize {
        self.lock().streams.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Shut down every tracked socket, both directions.
    pub fn shutdown_all(&self) {
        for stream in self.lock().streams.values() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ClientTable> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub fn new_broadcast(
    capacity: usize,
) -> (broadcast::Sender<Vec<u8>>, broadcast::Receiver<Vec<u8>>) {
    broadcast::channel(capacity)
}

/// Writer loop for a single client: reads from broadcast, writes to TCP.
/// Exits when `should_exit` is set or the channel is closed, or returns the
/// write error that ended it, for the caller to log once.
pub fn write_client_loop(
    mut stream: impl Write,
    mut rx: broadcast::Receiver<Vec<u8>>,
    should_exit: &AtomicBool,
) -> std::io::Result<()> {
    loop {
        if should_exit.load(Ordering::SeqCst) {
            debug!("writer thread: exit flag set, stopping");
            return Ok(());
        }

        match rx.try_recv() {
            Ok(buf) => {
                stream.write_all(&buf)?;
            }
            Err(broadcast::error::TryRecvError::Empty) => {
                thread::sleep(Duration::from_micros(100));
            }
            Err(broadcast::error::TryRecvError::Closed) => {
                debug!("writer thread: broadcast closed, stopping");
                return Ok(());
            }
            Err(broadcast::error::TryRecvError::Lagged(n)) => {
                warn!("writer thread: lagged by {n} buffers, continuing");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::sync::Arc;

    #[test]
    fn test_new_broadcast_send_recv() {
        let (tx, mut rx) = new_broadcast(16);
        let data = vec![1u8, 2u8, 3u8];
        tx.send(data.clone()).unwrap();
        assert_eq!(rx.try_recv().unwrap(), data);
    }

    #[test]
    fn test_broadcast_multiple_receivers() {
        let (tx, _rx) = new_broadcast(16);
        let mut rx1 = tx.subscribe();
        let mut rx2 = tx.subscribe();
        let data = vec![0xABu8; 256];
        tx.send(data.clone()).unwrap();
        assert_eq!(rx1.try_recv().unwrap(), data);
        assert_eq!(rx2.try_recv().unwrap(), data);
    }

    #[test]
    fn test_writer_exits_on_flag() {
        let (tx, _rx) = new_broadcast(16);
        let rx = tx.subscribe();
        let flag = Arc::new(AtomicBool::new(false));
        let flag_clone = flag.clone();
        let (mut r, w) = std::os::unix::net::UnixStream::pair().unwrap();
        let h = thread::spawn(move || write_client_loop(w, rx, &flag_clone));
        tx.send(vec![0x42; 32]).unwrap();
        thread::sleep(Duration::from_millis(10));
        let mut buf = vec![0u8; 32];
        r.read_exact(&mut buf).unwrap();
        assert_eq!(buf, vec![0x42; 32]);
        flag.store(true, Ordering::SeqCst);
        h.join().unwrap().unwrap();
    }

    #[test]
    fn test_is_disconnect_err() {
        use std::io::Error;
        for kind in [
            ErrorKind::UnexpectedEof,
            ErrorKind::ConnectionReset,
            ErrorKind::BrokenPipe,
            ErrorKind::ConnectionAborted,
            ErrorKind::NotConnected,
        ] {
            assert!(is_disconnect_err(&Error::from(kind)), "{kind:?}");
        }
        for kind in [ErrorKind::TimedOut, ErrorKind::PermissionDenied] {
            assert!(!is_disconnect_err(&Error::from(kind)), "{kind:?}");
        }
    }

    #[test]
    fn test_writer_exits_when_client_closes() {
        let (tx, rx) = new_broadcast(16);
        let (r, w) = std::os::unix::net::UnixStream::pair().unwrap();
        drop(r);
        tx.send(vec![0x42; 32]).unwrap();
        // `tx` stays alive, so only the failed write can end the loop.
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        thread::spawn(move || {
            assert!(write_client_loop(w, rx, &AtomicBool::new(false)).is_err());
            let _ = done_tx.send(());
        });
        done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("writer did not stop after the client closed");
        drop(tx);
    }

    #[test]
    fn test_open_clients_tracks_and_shuts_down() {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let mut a = TcpStream::connect(addr).unwrap();
        let (a_srv, _) = listener.accept().unwrap();
        let b = TcpStream::connect(addr).unwrap();
        let (b_srv, _) = listener.accept().unwrap();

        let clients = OpenClients::default();
        assert!(clients.is_empty());
        let _reg_a = clients.add(&a_srv).unwrap();
        let reg_b = clients.add(&b_srv).unwrap();
        assert_eq!(clients.len(), 2);

        drop(reg_b);
        assert_eq!(clients.len(), 1);
        drop((b, b_srv));

        // Shutting down the tracked socket ends the peer's stream.
        clients.shutdown_all();
        a.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut buf = [0u8; 1];
        assert_eq!(a.read(&mut buf).unwrap(), 0);
    }
}
