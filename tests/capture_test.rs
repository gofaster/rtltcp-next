use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use rtltcp_next::capture::{self, CaptureChunk, CaptureHeader};

/// A port with nothing listening on it, for the capture connection-failure
/// test. Replay tests don't use this: they bind port 0 in the replay process
/// itself, which can't race with other tests.
fn find_free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

/// Upper bound on any single wait in these tests, so a bug fails the test
/// instead of hanging it.
const TEST_TIMEOUT: Duration = Duration::from_secs(10);

/// A running `rtltcp-replay`, killed on drop so a failing test can't leave it
/// behind.
struct Replay {
    child: Child,
    addr: SocketAddr,
}

impl Replay {
    /// Start replay on an OS-assigned port and wait until it is listening.
    fn start(input: &str, speed: &str, stderr: Stdio) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_rtltcp-replay"))
            .args([input, "--port", "0", "--speed", speed])
            .stdout(Stdio::piped())
            .stderr(stderr)
            .spawn()
            .expect("failed to start replay");
        let stdout = child.stdout.take().unwrap();
        // Read the "listening on <addr>" line on a thread, so a replay that
        // never prints it fails the test after TEST_TIMEOUT.
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut line = String::new();
            let _ = BufReader::new(stdout).read_line(&mut line);
            let _ = tx.send(line);
        });
        let mut replay = Replay {
            child,
            addr: "0.0.0.0:0".parse().unwrap(),
        };
        let line = rx
            .recv_timeout(TEST_TIMEOUT)
            .expect("replay did not report its listening address");
        replay.addr = line
            .trim()
            .strip_prefix("listening on ")
            .and_then(|a| a.parse().ok())
            .unwrap_or_else(|| panic!("unexpected replay output: {line:?}"));
        replay
    }

    /// Connect a client with read and write timeouts.
    fn connect(&self) -> TcpStream {
        let s = TcpStream::connect_timeout(&self.addr, TEST_TIMEOUT).expect("connect to replay");
        s.set_read_timeout(Some(TEST_TIMEOUT)).unwrap();
        s.set_write_timeout(Some(TEST_TIMEOUT)).unwrap();
        s
    }

    /// Wait for replay to exit on its own.
    fn wait(mut self) -> ExitStatus {
        wait_timeout(&mut self.child)
    }
}

impl Drop for Replay {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Wait for `child` to exit, panicking after TEST_TIMEOUT. The caller's drop
/// guard (or the OS, for unguarded children) cleans up after a panic.
fn wait_timeout(child: &mut Child) -> ExitStatus {
    let deadline = Instant::now() + TEST_TIMEOUT;
    loop {
        if let Some(status) = child.try_wait().expect("wait on child") {
            return status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("child process did not exit within {TEST_TIMEOUT:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Run replay expecting it to exit with an error before serving anyone.
fn replay_fails(input: &str) -> bool {
    let mut child = Command::new(env!("CARGO_BIN_EXE_rtltcp-replay"))
        .args([input, "--port", "0", "--speed", "0"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn failed");
    !wait_timeout(&mut child).success()
}

fn create_capture_file(path: &str, chunks: &[CaptureChunk]) {
    let header = CaptureHeader {
        magic_payload: b"RTL0\x00\x00\x00\x05\x00\x00\x00\x1d".to_vec(),
    };
    let mut file = std::fs::File::create(path).unwrap();
    capture::write_header(&mut file, &header).unwrap();
    for chunk in chunks {
        capture::write_chunk(&mut file, chunk).unwrap();
    }
    file.flush().unwrap();
}

fn make_cap_path(prefix: &str, name: &str) -> String {
    let dir = std::env::temp_dir()
        .join(format!("capture_test_{}", std::process::id()))
        .join(prefix);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name).to_str().unwrap().to_string()
}

#[test]
fn test_replay_magic_and_data() {
    let cap_str = make_cap_path("magic_data", "test.bin");
    let expected_data: Vec<u8> = (0..4096).map(|i| (i % 256) as u8).collect();
    let chunks = vec![CaptureChunk {
        timestamp_ns: 1000,
        data: expected_data.clone(),
    }];
    create_capture_file(&cap_str, &chunks);

    let replay = Replay::start(&cap_str, "0", Stdio::null());
    let mut client = replay.connect();

    let mut magic = [0u8; 12];
    client.read_exact(&mut magic).unwrap();
    assert_eq!(&magic, b"RTL0\x00\x00\x00\x05\x00\x00\x00\x1d");

    let mut data = vec![0u8; expected_data.len()];
    client.read_exact(&mut data).unwrap();
    assert_eq!(data, expected_data, "replayed data does not match");

    drop(client);
    assert!(replay.wait().success(), "replay exited with error");
}

#[test]
fn test_replay_exits_cleanly_on_disconnect() {
    let cap_str = make_cap_path("disconnect", "test.bin");
    let chunks = vec![CaptureChunk {
        timestamp_ns: 0,
        data: vec![0xDD; 64],
    }];
    create_capture_file(&cap_str, &chunks);

    let replay = Replay::start(&cap_str, "0", Stdio::null());
    let mut client = replay.connect();

    let mut magic = [0u8; 12];
    client.read_exact(&mut magic).unwrap();
    assert_eq!(&magic, b"RTL0\x00\x00\x00\x05\x00\x00\x00\x1d");

    drop(client);
    assert!(replay.wait().success(), "replay exited with error");
}

#[test]
fn test_replay_logs_client_commands() {
    let cap_str = make_cap_path("cmd_log", "test.bin");
    // 50 chunks, 20ms apart, 1KB each = ~1s of streaming at speed 1.0
    let chunks: Vec<_> = (0..50)
        .map(|i| CaptureChunk {
            timestamp_ns: (i as u64) * 20_000_000,
            data: vec![0xCC; 1024],
        })
        .collect();
    create_capture_file(&cap_str, &chunks);

    let log_path = std::env::temp_dir().join(format!("replay_cmd_log_{}", std::process::id()));
    let log_file = std::fs::File::create(&log_path).unwrap();
    let replay = Replay::start(&cap_str, "1.0", Stdio::from(log_file));
    let mut client = replay.connect();
    let mut magic = [0u8; 12];
    client.read_exact(&mut magic).unwrap();

    // Drain in background so main thread can write without blocking
    let mut drain_stream = client.try_clone().unwrap();
    std::thread::spawn(move || {
        let mut buf = vec![0u8; 65536];
        while drain_stream.read(&mut buf).unwrap_or(0) > 0 {}
    });

    // Send commands while main thread sleeps between chunks
    client.write_all(&[0x01, 0x05, 0xFD, 0x82, 0x20]).unwrap();
    client.write_all(&[0x02, 0x00, 0x1F, 0x40, 0x00]).unwrap();
    client.write_all(&[0xF0, 0x00, 0x00, 0x00, 0x00]).unwrap();

    // Wait for stream to finish and logs to flush
    std::thread::sleep(Duration::from_secs(2));

    drop(client);
    assert!(replay.wait().success(), "replay exited with error");

    let log_content = std::fs::read_to_string(&log_path).unwrap_or_default();
    let _ = std::fs::remove_file(&log_path);
    assert!(
        log_content.contains("SET_FREQUENCY"),
        "missing SET_FREQUENCY\n{log_content}"
    );
    assert!(
        log_content.contains("SET_SAMPLE_RATE"),
        "missing SET_SAMPLE_RATE\n{log_content}"
    );
    assert!(
        log_content.contains("CHAIN_DETECT"),
        "missing CHAIN_DETECT\n{log_content}"
    );
}

#[test]
fn test_replay_missing_file_errors() {
    assert!(replay_fails("/nonexistent/path.bin"));
}

#[test]
fn test_replay_corrupted_file_errors() {
    let cap_str = make_cap_path("corrupt", "bad.bin");
    std::fs::write(&cap_str, b"NOTANRTLXFILE").unwrap();
    assert!(replay_fails(&cap_str));
}

#[test]
fn test_replay_empty_file_errors() {
    let cap_str = make_cap_path("empty", "empty.bin");
    std::fs::write(&cap_str, b"").unwrap();
    assert!(replay_fails(&cap_str));
}

#[test]
fn test_capture_connection_failure_errors() {
    let port = find_free_port();
    let mut child = Command::new(env!("CARGO_BIN_EXE_rtltcp-capture"))
        .arg("/tmp/capture_fail.bin")
        .arg("--port")
        .arg(port.to_string())
        .arg("--duration")
        .arg("1")
        .arg("--timeout")
        .arg("1")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn failed");
    assert!(!wait_timeout(&mut child).success());
}

#[test]
fn test_replay_invalid_args_rejected() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_rtltcp-replay"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn failed");
    assert!(!wait_timeout(&mut child).success());
}
