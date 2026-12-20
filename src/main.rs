use std::io::prelude::*;
use std::io::BufWriter;
use std::io::ErrorKind;
use std::net::{Shutdown, TcpListener, TcpStream};
use std::result::Result as StdResult;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use clap::Parser;
#[cfg(feature = "systemd")]
use listenfd::ListenFd;
use tracing::{error, info, warn};

type SharedController = Arc<Mutex<device::Controller>>;
use tokio::sync::broadcast;

mod control;
mod device;
mod encryption;
mod error;
mod proxy;
pub mod stream;
use crate::control::*;
use crate::error::RtlTcpError;
use crate::stream::{is_disconnect_err, log_connection_end, OpenClients};

#[derive(Parser, Debug)]
#[clap(
    author,
    version = env!("RTLTCP_VERSION"),
    about = "an I/Q spectrum server for RTL2832 based DVB-T receivers",
    long_about = None
)]
struct Args {
    /// operating mode: "serve" (default) or "proxy"
    #[clap(long, default_value = "serve",
           value_parser = clap::builder::PossibleValuesParser::new(&["serve", "proxy"]))]
    mode: String,

    /// listen address
    #[clap(short, long, default_value = "127.0.0.1")]
    address: String,

    /// primary port — accepts the driver connection (alias for --port)
    #[clap(
        short = 'p',
        long = "primary-port",
        aliases = &["port", "master-port"],
        default_value_t = 1234
    )]
    primary_port: u16,

    /// replica port — accepts read-only consumer connections
    #[clap(long, alias = "slave-port")]
    replica_port: Option<u16>,

    /// maximum number of connected replicas
    #[clap(long, alias = "max-slaves", default_value_t = 10)]
    max_replicas: usize,

    /// upstream rtltcp server (host:port) for proxy mode
    #[clap(long)]
    upstream: Option<String>,

    /// hex-encoded 32-byte encryption key
    #[clap(long, conflicts_with = "key_file")]
    key: Option<String>,

    /// path to 32-byte raw encryption key file
    #[clap(long, conflicts_with = "key")]
    key_file: Option<String>,

    /// device index, or serial number (exact, or a unique prefix or suffix)
    #[clap(
        short = 'd',
        long = "device",
        visible_alias = "device-index",
        default_value = "0"
    )]
    device: String,

    /// number of decoding buffers
    #[clap(short, long, default_value_t = 15)]
    buffers: u32,

    /// tcp sending buffer size (bytes) [default: 512000, range: 1-10485760]
    #[clap(short = 's', long, default_value_t = 512000)]
    tcp_buffers: usize,

    /// socket read timeout in seconds
    #[clap(long, default_value_t = 30)]
    read_timeout: u64,

    /// socket write timeout in seconds
    #[clap(long, default_value_t = 30)]
    write_timeout: u64,

    /// IP whitelist (CIDR notation)
    #[clap(long)]
    whitelist: Vec<String>,

    /// frequency to tune to at startup, in Hz; k/M/G suffixes accepted
    /// (e.g. 162.4M) [default: 100M]
    #[clap(short = 'f', long, value_parser = parse_hz)]
    frequency: Option<u32>,

    /// sample rate in Hz; k/M/G suffixes accepted [default: 2048000]
    #[clap(long, alias = "sample-rate", value_parser = parse_hz)]
    samplerate: Option<u32>,

    /// tuner gain in dB, or 0 for automatic gain [default: 0]
    #[clap(short = 'g', long, value_parser = parse_gain_db, allow_hyphen_values = true)]
    gain: Option<i32>,

    /// frequency correction in ppm [default: 0]
    #[clap(short = 'P', long, allow_hyphen_values = true)]
    ppm: Option<i32>,

    /// enable bias-T on GPIO pin 0 (powers an active antenna or LNA)
    #[clap(short = 'T', long)]
    bias_tee: bool,
}

impl Args {
    /// Startup device settings, with upstream rtl_tcp's defaults.
    fn startup_settings(&self) -> StartupSettings {
        StartupSettings {
            frequency: self.frequency.unwrap_or(StartupSettings::DEFAULT_FREQUENCY),
            sample_rate: self
                .samplerate
                .unwrap_or(StartupSettings::DEFAULT_SAMPLE_RATE),
            gain: self.gain.unwrap_or(0),
            ppm: self.ppm.unwrap_or(0),
            bias_tee: self.bias_tee,
        }
    }
}

fn main() {
    tracing_subscriber::fmt::init();
    let args = Args::parse();
    if let Err(e) = run(args) {
        // stderr, like any CLI error (the log goes to stdout).
        eprintln!("rtltcp-next: {e}");
        std::process::exit(1);
    }
}

fn run(args: Args) -> StdResult<(), RtlTcpError> {
    validate_args(&args)?;

    match args.mode.as_str() {
        "proxy" => run_proxy_multi(args),
        "serve" => {
            if args.replica_port.is_some() {
                run_serve_multi(args)
            } else {
                run_serve_single(args)
            }
        }
        _ => Err(RtlTcpError::Config(format!("unknown mode: {}", args.mode))),
    }
}

/// Validate CLI argument ranges
fn validate_args(args: &Args) -> StdResult<(), RtlTcpError> {
    if args.buffers == 0 || args.buffers > 32 {
        return Err(RtlTcpError::Config(
            "buffers must be between 1 and 32".to_string(),
        ));
    }
    if args.tcp_buffers == 0 || args.tcp_buffers > 10_485_760 {
        return Err(RtlTcpError::Config(
            "tcp_buffers must be between 1 and 10485760 (10MB)".to_string(),
        ));
    }
    if args.read_timeout == 0 {
        return Err(RtlTcpError::Config(
            "read_timeout must be greater than 0".to_string(),
        ));
    }
    if args.write_timeout == 0 {
        return Err(RtlTcpError::Config(
            "write_timeout must be greater than 0".to_string(),
        ));
    }
    if args.mode == "proxy" {
        let device_flags = [
            ("--frequency", args.frequency.is_some()),
            ("--samplerate", args.samplerate.is_some()),
            ("--gain", args.gain.is_some()),
            ("--ppm", args.ppm.is_some()),
            ("--bias-tee", args.bias_tee),
        ];
        if let Some((flag, _)) = device_flags.iter().find(|(_, set)| *set) {
            return Err(RtlTcpError::Config(format!(
                "{flag} applies to serve mode only; in proxy mode the upstream server owns the device"
            )));
        }
    } else {
        let st = args.startup_settings();
        validate_frequency(st.frequency).map_err(RtlTcpError::Config)?;
        validate_device_sample_rate(st.sample_rate).map_err(RtlTcpError::Config)?;
        validate_ppm(st.ppm).map_err(RtlTcpError::Config)?;
    }
    if (args.key.is_some() || args.key_file.is_some())
        && args.mode != "proxy"
        && args.replica_port.is_none()
    {
        return Err(RtlTcpError::Config(
            "--key/--key-file need multi-client serve mode (--replica-port) or proxy mode; \
             single-client mode has no encryption"
                .to_string(),
        ));
    }
    if let Some(replica_port) = args.replica_port {
        if replica_port == args.primary_port {
            return Err(RtlTcpError::Config(
                "replica-port must differ from primary-port".to_string(),
            ));
        }
    }
    Ok(())
}

/// Bind primary port with systemd socket activation support
fn bind_primary_port(args: &Args) -> StdResult<TcpListener, RtlTcpError> {
    let addr = format!("{}:{}", args.address, args.primary_port);
    #[cfg(feature = "systemd")]
    {
        let mut listenfd = ListenFd::from_env();
        if let Some(listener) = listenfd
            .take_tcp_listener(0)
            .map_err(|e| RtlTcpError::Config(format!("could not get fd from env: {e}")))?
        {
            systemd::daemon::notify(false, [(systemd::daemon::STATE_READY, "1")].iter())?;
            return Ok(listener);
        }
    }
    TcpListener::bind(addr).map_err(Into::into)
}

/// Bind the primary port and, with --replica-port, the replica port, then log
/// the ports clients connect to.
fn bind_listeners(args: &Args) -> StdResult<(TcpListener, Option<TcpListener>), RtlTcpError> {
    let primary = bind_primary_port(args)?;
    let replica = args
        .replica_port
        .map(|port| TcpListener::bind(format!("{}:{}", args.address, port)))
        .transpose()?;
    log_listening(&primary, replica.as_ref());
    Ok((primary, replica))
}

/// Log the ports the primary and any replicas connect to. They come from the
/// bound sockets, so they are right for systemd socket activation and port 0.
fn log_listening(primary: &TcpListener, replica: Option<&TcpListener>) {
    let primary = match primary.local_addr() {
        Ok(addr) => addr,
        Err(e) => return warn!("could not read the primary listening address: {e}"),
    };
    let replica = match replica.map(TcpListener::local_addr) {
        None => "no replica port".to_string(),
        Some(Ok(addr)) => format!("replica port {}", addr.port()),
        Some(Err(e)) => format!("replica port unknown ({e})"),
    };
    info!(
        "listening on {}: primary port {}, {replica}",
        primary.ip(),
        primary.port()
    );
}

/// Single-client serve mode (original behavior)
fn run_serve_single(args: Args) -> StdResult<(), RtlTcpError> {
    // Warn when binding to all interfaces
    let is_all_interfaces = args.address == "0.0.0.0"
        || args.address == "::"
        || args.address == "[::]"
        || args.address.is_empty();
    if is_all_interfaces {
        warn!(
            "binding to all interfaces ({}) — this exposes the server to all network interfaces",
            args.address
        );
    }

    // Open the device before listening, so a wrong --device fails at startup.
    // It stays open across clients, as in upstream rtl_tcp.
    let (ctl, mut reader, dongle_info) = open_device(&args)?;
    let (listener, _) = bind_listeners(&args)?;
    // Non-blocking accept, so a signal between clients is noticed.
    listener.set_nonblocking(true)?;

    let should_exit = Arc::new(AtomicBool::new(false));
    // The connected client's stream, so the signal handler can interrupt it.
    let current_client: Arc<Mutex<Option<TcpStream>>> = Arc::new(Mutex::new(None));

    ctrlc::set_handler({
        let should_exit = should_exit.clone();
        let current_client = current_client.clone();
        // Weak: the handler lives until the process exits, and a strong
        // reference would keep the device from being closed (and the kernel
        // driver from being reattached) when the server returns.
        let ctl = Arc::downgrade(&ctl);
        move || {
            info!("received signal, shutting down");
            should_exit.store(true, Ordering::SeqCst);
            // Stop the sample stream and unblock the control thread's read.
            if let Some(ctl) = ctl.upgrade() {
                with_control(&ctl, |c| c.cancel_async_read());
            }
            if let Ok(client) = current_client.lock() {
                if let Some(ref stream) = *client {
                    let _ = stream.shutdown(Shutdown::Both);
                }
            }
        }
    })
    .map_err(|e| RtlTcpError::Config(format!("could not set signal handler: {e}")))?;

    let unknown_command_count = Arc::new(Mutex::new(0u64));

    while !should_exit.load(Ordering::SeqCst) {
        info!("waiting for connection…");
        let Some((stream, addr)) = accept_until_exit(&listener, &should_exit) else {
            break;
        };

        let client_ip = addr.ip().to_canonical().to_string();
        if check_whitelist(&client_ip, &args.whitelist).is_err() {
            warn!(target: "rtltcp", "Connection from {client_ip} refused — not in whitelist");
            continue;
        }
        info!("connection from {addr}");

        match serve_single_client(
            stream,
            &args,
            &ctl,
            &mut reader,
            &dongle_info,
            &should_exit,
            &current_client,
            &unknown_command_count,
        ) {
            // The device failed (e.g. unplugged): exit, so a supervisor can
            // restart us, rather than serve later clients a dead stream.
            Err(e @ RtlTcpError::Device(_)) => return Err(e),
            Err(e) => log_client_error("client", addr, &e),
            Ok(()) => {}
        }
        info!("client {addr} done");
    }

    info!("rtltcp shut down successfully");
    Ok(())
}

/// Log why a client's handling ended early: info for a client that simply
/// went away (e.g. reset before the header was sent), warn otherwise.
fn log_client_error(role: &str, addr: std::net::SocketAddr, e: &RtlTcpError) {
    match e {
        RtlTcpError::Io(io) => log_connection_end(role, addr, "connection ended", io),
        e => warn!("{role} {addr}: {e}"),
    }
}

/// Accept the next connection on a non-blocking listener; `None` once
/// `should_exit` is set.
fn accept_until_exit(
    listener: &TcpListener,
    should_exit: &AtomicBool,
) -> Option<(TcpStream, std::net::SocketAddr)> {
    while !should_exit.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok(conn) => return Some(conn),
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(100))
            }
            Err(e) => {
                // e.g. a connection aborted before accept, or out of file
                // descriptors: keep serving rather than exiting.
                warn!("accept error: {e}");
                thread::sleep(Duration::from_millis(100));
            }
        }
    }
    None
}

/// Stream samples to one client and apply its commands, until it disconnects
/// or the server is asked to exit. The device stays open for the next client.
#[allow(clippy::too_many_arguments)]
fn serve_single_client(
    mut stream: TcpStream,
    args: &Args,
    ctl: &SharedController,
    reader: &mut device::Reader,
    dongle_info: &[u8; 12],
    should_exit: &Arc<AtomicBool>,
    current_client: &Arc<Mutex<Option<TcpStream>>>,
    unknown_command_count: &Arc<Mutex<u64>>,
) -> StdResult<(), RtlTcpError> {
    // Accepted sockets may inherit the listener's non-blocking mode.
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(args.read_timeout)))?;
    stream.set_write_timeout(Some(Duration::from_secs(args.write_timeout)))?;
    stream.write_all(dongle_info)?;
    let first = await_first_command(&mut stream, Duration::from_secs(args.read_timeout))?;
    *current_client.lock().unwrap_or_else(|e| e.into_inner()) = Some(stream.try_clone()?);

    // Set when the client is gone. The sample callback checks it, because a
    // cancel sent before read_async is running is ignored by librtlsdr.
    let client_gone = Arc::new(AtomicBool::new(false));

    let thread_ctl = std::thread::spawn({
        let ctl = ctl.clone();
        let client_gone = client_gone.clone();
        let should_exit = should_exit.clone();
        let unknown_command_count = unknown_command_count.clone();
        let stream = stream.try_clone()?;
        move || {
            let mut apply = device_commands(ctl.clone(), unknown_command_count);
            if let Some(cmd) = first {
                apply(cmd);
            }
            let ended = CommandSource::Plain(stream).run(&should_exit, apply);
            // The client is gone: stop streaming to it.
            client_gone.store(true, Ordering::SeqCst);
            with_control(&ctl, |c| c.cancel_async_read());
            info!("control thread exiting");
            ended
        }
    });

    let stop = StopFlags {
        client_gone: &client_gone,
        should_exit,
    };
    let streamed = stream_to_client(&stream, args, ctl, reader, stop);

    // Unblock the control thread if the stream ended first, then wait for it.
    let _ = stream.shutdown(Shutdown::Both);
    *current_client.lock().unwrap_or_else(|e| e.into_inner()) = None;
    let read = thread_ctl.join().unwrap_or_else(|e| {
        warn!("control thread panicked: {e:?}");
        Ok(())
    });
    // Both sides see a disconnect; the caller logs it once. A failed write
    // comes first: the read error after it is from our own shutdown.
    streamed?;
    read.map_err(Into::into)
}

/// Send samples until the read is cancelled.
fn stream_to_client(
    stream: &TcpStream,
    args: &Args,
    ctl: &SharedController,
    reader: &mut device::Reader,
    stop: StopFlags,
) -> StdResult<(), RtlTcpError> {
    let mut out = BufWriter::with_capacity(args.tcp_buffers, stream.try_clone()?);

    // Drop samples buffered while no client was connected, as upstream does.
    if let Err(e) = reader.reset_buffer() {
        warn!("{e}");
    }

    if stop.requested() {
        return Ok(());
    }

    let mut sent: u64 = 0;
    let mut cancelled = false;
    let mut write_error = None;
    let read_result = reader.read_async(args.buffers, 0, |bytes| {
        if cancelled {
            return; // cancel requested; librtlsdr may deliver a few more buffers
        }
        if stop.requested() {
            // Cancelling from inside the callback can't be lost: read_async
            // is running, which an earlier cancel may have missed.
            cancelled = true;
            with_control(ctl, |c| c.cancel_async_read());
            return;
        }
        if let Err(e) = out.write_all(bytes).and_then(|()| out.flush()) {
            write_error = Some(e);
            cancelled = true;
            with_control(ctl, |c| c.cancel_async_read());
            return;
        }
        sent += bytes.len() as u64;
    });
    info!("sent {sent} bytes to client");
    read_outcome(read_result, cancelled || stop.requested())?;
    write_error.map_or(Ok(()), |e| Err(e.into()))
}

/// Why a single-client stream should stop: the client left, or the server is
/// shutting down.
#[derive(Clone, Copy)]
struct StopFlags<'a> {
    client_gone: &'a AtomicBool,
    should_exit: &'a AtomicBool,
}

impl StopFlags<'_> {
    fn requested(&self) -> bool {
        self.client_gone.load(Ordering::SeqCst) || self.should_exit.load(Ordering::SeqCst)
    }
}

/// librtlsdr's read_async only returns once cancelled or when the device
/// fails, so ending with an error, or without a cancel, means the device is
/// gone.
fn read_outcome(
    read_result: device::Result<()>,
    cancel_requested: bool,
) -> StdResult<(), RtlTcpError> {
    match read_result {
        Err(e) => Err(RtlTcpError::Device(format!("sample stream failed: {e}"))),
        Ok(()) if !cancel_requested => Err(RtlTcpError::Device(
            "sample stream ended unexpectedly (device unplugged?)".to_string(),
        )),
        Ok(()) => Ok(()),
    }
}

/// Open the RTL-SDR named by `--device`, apply the startup settings
/// (`--frequency`, `--samplerate`, `--gain`, `--ppm`, `--bias-tee`), and build
/// the rtl_tcp connect header from its tuner.
fn open_device(
    args: &Args,
) -> StdResult<(SharedController, device::Reader, [u8; 12]), RtlTcpError> {
    let spec = args.device.as_str();
    let devices = device::list_devices();
    for d in &devices {
        info!(
            "found device {}: {} {}, serial \"{}\"",
            d.index, d.manufacturer, d.product, d.serial
        );
    }
    let index =
        device::select_device(spec, &devices).map_err(|e| RtlTcpError::Device(e.to_string()))?;
    if let Some(d) = devices.iter().find(|d| d.index == index) {
        info!("using device {index} (serial \"{}\")", d.serial);
    }
    let (mut ctl, reader) = device::open(index)
        .map_err(|e| RtlTcpError::Device(format!("could not open RTL-SDR device {index}: {e}")))?;
    let tuner = ctl.tuner_type();
    let gains = ctl.tuner_gains();
    info!("tuner {tuner:?}, {} gain steps", gains.len());
    if tuner == device::TunerType::Unknown {
        warn!("tuner type unknown; clients may not offer gain control");
    }
    args.startup_settings().apply(&mut ctl);
    Ok((
        Arc::new(Mutex::new(ctl)),
        reader,
        dongle_info(tuner, gains.len()),
    ))
}

/// Multi-client serve mode with primary+replica ports and broadcast fan-out to replicas
fn run_serve_multi(args: Args) -> StdResult<(), RtlTcpError> {
    let read_timeout = Duration::from_secs(args.read_timeout);

    // Warn when binding to all interfaces
    let is_all = args.address == "0.0.0.0"
        || args.address == "::"
        || args.address == "[::]"
        || args.address.is_empty();
    if is_all {
        warn!(
            "binding to all interfaces ({}) — exposes server to all networks",
            args.address
        );
    }

    let (ctl, mut reader, dongle_info) = open_device(&args)?;
    let magic_packet = &dongle_info[..];

    let (tx, _rx) = stream::new_broadcast(stream::DEFAULT_BROADCAST_CAPACITY);
    let should_exit = Arc::new(AtomicBool::new(false));
    let (sender, receiver) = sync_channel(1);
    let primaries = OpenClients::default();
    let replicas = OpenClients::default();
    let encryption_key = parse_encryption_key(&args)?;

    // Signal handler: sets the exit flag and closes client sockets, which
    // unblocks the primary's command read.
    ctrlc::set_handler({
        let s = sender.clone();
        let exit = should_exit.clone();
        let primaries = primaries.clone();
        let replicas = replicas.clone();
        move || {
            info!("received signal, shutting down");
            // Set before cancelling, so the read thread sees a requested stop.
            exit.store(true, Ordering::SeqCst);
            let _ = s.try_send(());
            primaries.shutdown_all();
            replicas.shutdown_all();
        }
    })
    .map_err(|e| RtlTcpError::Config(format!("could not set signal handler: {e}")))?;

    let (primary_listener, replica_listener) = bind_listeners(&args)?;
    let replica_listener = replica_listener.expect("multi-client mode has --replica-port");

    // Start replica acceptor thread (runs for the life of the process)
    spawn_replica_acceptor(
        replica_listener,
        tx.clone(),
        magic_packet.to_vec(),
        args.whitelist.clone(),
        args.max_replicas,
        args.tcp_buffers,
        should_exit.clone(),
        replicas.clone(),
    );

    // Cancel thread (listens for shutdown signal)
    let thread_cancel = spawn_cancel_thread(ctl.clone(), receiver, should_exit.clone());

    // USB read callback → broadcast (on its own thread so primary accept can loop)
    let btx = tx.clone();
    let s = sender.clone();
    let read_thread = thread::spawn({
        let should_exit = should_exit.clone();
        let primaries = primaries.clone();
        let replicas = replicas.clone();
        move || {
            let result = reader.read_async(args.buffers, 0, move |bytes| {
                if btx.send(bytes.to_vec()).is_err() {
                    let _ = s.try_send(());
                }
            });
            // Reads are only cancelled on shutdown; ending otherwise means
            // the device failed. Stop the server so a supervisor can restart it.
            let outcome = read_outcome(result, should_exit.load(Ordering::SeqCst));
            if let Err(ref e) = outcome {
                error!("{e}; shutting down");
                should_exit.store(true, Ordering::SeqCst);
                primaries.shutdown_all();
                replicas.shutdown_all();
            }
            outcome
        }
    });

    // Primary reconnection loop (non-blocking accept so Ctrl-C can interrupt)
    primary_listener.set_nonblocking(true)?;
    while let Some((mut primary_stream, addr)) = accept_until_exit(&primary_listener, &should_exit)
    {
        let client_ip = addr.ip().to_canonical().to_string();
        if check_whitelist(&client_ip, &args.whitelist).is_err() {
            warn!(target: "rtltcp", "Connection from {client_ip} refused — not in whitelist");
            continue;
        }
        info!("primary connected from {addr}");
        // A failure here concerns this client only: log it and keep serving.
        let served = (|| -> StdResult<(), RtlTcpError> {
            primary_stream.set_nonblocking(false)?;
            primary_stream.set_read_timeout(Some(read_timeout))?;
            primary_stream.set_write_timeout(Some(Duration::from_secs(args.write_timeout)))?;

            let _registration = primaries.add(&primary_stream)?;

            // The header goes first, before any samples.
            let mut bufw = BufWriter::with_capacity(args.tcp_buffers, primary_stream.try_clone()?);
            bufw.write_all(magic_packet)?;
            bufw.flush()?;

            // With a key, the primary must complete the encrypted handshake
            // before it gets samples or can send a command.
            let (writer, commands, first): (Box<dyn Write + Send>, CommandSource, _) =
                match encryption_key {
                    Some(key) => {
                        let (w, c) = encrypted_primary(&mut primary_stream, &key, read_timeout)?;
                        (w, c, None)
                    }
                    None => {
                        let first = await_first_command(&mut primary_stream, read_timeout)?;
                        (
                            Box::new(primary_stream.try_clone()?),
                            CommandSource::Plain(primary_stream.try_clone()?),
                            first,
                        )
                    }
                };
            spawn_primary_writer(writer, addr, tx.subscribe(), should_exit.clone());

            // Apply the primary's commands until it leaves; then close the
            // connection, which also stops its sample writer.
            let mut apply = device_commands(ctl.clone(), Arc::new(Mutex::new(0u64)));
            if let Some(cmd) = first {
                apply(cmd);
            }
            let ended = commands.run(&should_exit, apply);
            let _ = primary_stream.shutdown(Shutdown::Both);
            Ok(ended?)
        })();
        if let Err(e) = served {
            log_client_error("primary", addr, &e);
        }
        info!("waiting for the next primary");

        if should_exit.load(Ordering::SeqCst) {
            break;
        }
    }

    // Full shutdown
    let _ = sender.try_send(());
    let _ = thread_cancel.join();
    let read_result = read_thread
        .join()
        .unwrap_or_else(|_| Err(RtlTcpError::Device("sample read thread panicked".into())));

    primaries.shutdown_all();
    replicas.shutdown_all();

    info!("multi-client serve shut down");
    read_result
}

/// Apply a primary's commands to the device, spaced out so none is dropped.
fn device_commands(
    ctl: SharedController,
    unknown_command_count: Arc<Mutex<u64>>,
) -> impl FnMut([u8; COMMAND_HEADER_SIZE]) -> bool {
    let mut rate_limiter = RateLimiter::new(COMMAND_RATE_LIMIT_INTERVAL);
    move |buf| {
        rate_limiter.wait();
        let payload = [buf[1], buf[2], buf[3], buf[4]];
        if handle_command(&ctl, buf[0], payload) == CommandResult::Unsupported {
            let mut count = unknown_command_count.lock().unwrap();
            *count += 1;
            warn!("recv unsupported command {buf:?} (total unknown commands: {count})");
        }
        true
    }
}

/// Send samples to a primary on their own thread. A disconnect is not logged
/// here: the primary's command reader sees it too and its caller logs it.
fn spawn_primary_writer(
    writer: impl Write + Send + 'static,
    addr: std::net::SocketAddr,
    rx: broadcast::Receiver<Vec<u8>>,
    should_exit: Arc<AtomicBool>,
) {
    thread::spawn(move || {
        if let Err(e) = stream::write_client_loop(writer, rx, &should_exit) {
            if !is_disconnect_err(&e) {
                warn!("primary {addr}: write failed: {e}");
            }
        }
    });
}

/// Where a primary's 5-byte commands come from: the socket as is, or the
/// authenticated frames of an encrypted link.
enum CommandSource {
    Plain(TcpStream),
    Encrypted(encryption::FrameReader<TcpStream>),
}

impl CommandSource {
    /// Pass each command to `apply` until the primary leaves, a read fails,
    /// the server is stopping, or `apply` returns false. A chain probe on a
    /// plain link is answered (this side does not encrypt); one inside an
    /// encrypted frame is ignored.
    ///
    /// Returns the read error that ended it, for the caller to log once.
    fn run(
        mut self,
        should_exit: &AtomicBool,
        mut apply: impl FnMut([u8; COMMAND_HEADER_SIZE]) -> bool,
    ) -> std::io::Result<()> {
        loop {
            let commands = match self.next_commands() {
                Ok(commands) => commands,
                Err(e) if e.kind() == ErrorKind::InvalidData => {
                    warn!("encrypted command rejected, closing: {e}");
                    return Ok(());
                }
                // A read timeout: keep waiting while the server is running.
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                    if should_exit.load(Ordering::SeqCst) {
                        return Ok(());
                    }
                    continue;
                }
                Err(e) => return Err(e),
            };
            if should_exit.load(Ordering::SeqCst) {
                info!("exit flag set, stopping control thread");
                return Ok(());
            }
            for cmd in commands {
                if cmd[0] == CMD_CHAIN_DETECT {
                    self.answer_chain_probe();
                } else if !apply(cmd) {
                    return Ok(());
                }
            }
        }
    }

    fn next_commands(&mut self) -> std::io::Result<Vec<[u8; COMMAND_HEADER_SIZE]>> {
        match self {
            CommandSource::Plain(stream) => {
                let mut buf = [0u8; COMMAND_HEADER_SIZE];
                stream.read_exact(&mut buf)?;
                Ok(vec![buf])
            }
            CommandSource::Encrypted(reader) => {
                let plain = reader.read_frame()?;
                if plain.len() % COMMAND_HEADER_SIZE != 0 {
                    return Err(std::io::Error::new(
                        ErrorKind::InvalidData,
                        format!("frame of {} bytes is not whole commands", plain.len()),
                    ));
                }
                Ok(plain
                    .chunks_exact(COMMAND_HEADER_SIZE)
                    .map(|c| c.try_into().expect("exact chunk"))
                    .collect())
            }
        }
    }

    fn answer_chain_probe(&mut self) {
        if let CommandSource::Plain(stream) = self {
            answer_plain_chain_probe(stream);
        }
    }
}

/// Tell a downstream proxy that this server is an rtltcp-next chain without
/// encryption.
fn answer_plain_chain_probe(stream: &mut TcpStream) {
    info!("chain detection probe from downstream proxy");
    if let Err(e) = stream.write_all(&encryption::chain_ack(false)) {
        warn!("failed to send chain detect ack: {e}");
    }
}

/// How long a new plain primary may take to send its first command before
/// samples start.
const FIRST_COMMAND_GRACE: Duration = Duration::from_millis(500);

/// Before samples start, give a new plain primary a moment to send its first
/// command. A proxy sends its chain probe straight after the header, and the
/// ack must reach it before any sample, or the proxy would read samples as
/// the ack and the ack would end up in the sample stream. Answers a probe;
/// returns any other first command for the caller to apply.
fn await_first_command(
    stream: &mut TcpStream,
    read_timeout: Duration,
) -> std::io::Result<Option<[u8; COMMAND_HEADER_SIZE]>> {
    stream.set_read_timeout(Some(FIRST_COMMAND_GRACE))?;
    let waiting = stream.peek(&mut [0u8; 1]);
    stream.set_read_timeout(Some(read_timeout))?;
    match waiting {
        Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
        Ok(_) => {}
        Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
            return Ok(None)
        }
        Err(e) => return Err(e),
    }
    let mut cmd = [0u8; COMMAND_HEADER_SIZE];
    stream.read_exact(&mut cmd)?;
    if cmd[0] == CMD_CHAIN_DETECT {
        answer_plain_chain_probe(stream);
        return Ok(None);
    }
    Ok(Some(cmd))
}

/// With `--key`, a new primary must be an encrypted proxy: its first command
/// has to be the chain probe, followed by the handshake. Returns the
/// session's sample writer and command source.
fn encrypted_primary(
    stream: &mut TcpStream,
    key: &encryption::Key,
    read_timeout: Duration,
) -> StdResult<(Box<dyn Write + Send>, CommandSource), RtlTcpError> {
    // A primary that stays silent must not hold the only primary slot.
    stream.set_read_timeout(Some(encryption::HANDSHAKE_TIMEOUT))?;
    let mut probe = [0u8; COMMAND_HEADER_SIZE];
    stream.read_exact(&mut probe).map_err(|e| match e.kind() {
        ErrorKind::WouldBlock | ErrorKind::TimedOut => RtlTcpError::Network(format!(
            "no encrypted handshake within {}s; closing (--key is set, so the primary port \
             only accepts an encrypted rtltcp-next proxy)",
            encryption::HANDSHAKE_TIMEOUT.as_secs()
        )),
        _ => e.into(),
    })?;
    if probe[0] != CMD_CHAIN_DETECT {
        return Err(RtlTcpError::Network(format!(
            "sent command {probe:?} without the encrypted handshake; closing (--key is set, \
             so the primary port only accepts an encrypted rtltcp-next proxy)"
        )));
    }
    info!("chain detection probe from downstream proxy");
    stream.write_all(&encryption::chain_ack(true))?;
    info!("performing encrypted handshake");
    let session = encryption::upstream_handshake(stream, key).map_err(|e| {
        RtlTcpError::Network(format!(
            "encrypted handshake failed; the primary needs the same --key as this server ({e})"
        ))
    })?;
    stream.set_read_timeout(Some(read_timeout))?;
    let (writer, reader) = session.split(stream.try_clone()?, stream.try_clone()?);
    info!("encrypted chain established");
    Ok((Box::new(writer), CommandSource::Encrypted(reader)))
}

/// Spawn the replica acceptor thread with non-blocking accept loop
#[allow(clippy::too_many_arguments)]
fn spawn_replica_acceptor(
    listener: TcpListener,
    tx: broadcast::Sender<Vec<u8>>,
    magic: Vec<u8>,
    whitelist: Vec<String>,
    max_replicas: usize,
    tcp_buffers: usize,
    should_exit: Arc<AtomicBool>,
    replicas: OpenClients,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        listener.set_nonblocking(true).ok();
        loop {
            if should_exit.load(Ordering::SeqCst) {
                break;
            }
            match listener.accept() {
                Ok((stream, addr)) => {
                    let ip = addr.ip().to_canonical().to_string();
                    if let Err(e) = check_whitelist(&ip, &whitelist) {
                        warn!("replica {ip} refused: {e}");
                        continue;
                    }
                    // Count connected replicas, not connections since startup.
                    // Over the limit, close the connection (dropping `stream`)
                    // so the client sees a refusal rather than a silent hang.
                    if replicas.len() >= max_replicas {
                        warn!("replica {addr} refused: {max_replicas} replicas already connected (--max-replicas)");
                        continue;
                    }
                    info!("replica connected from {addr}");
                    stream.set_write_timeout(Some(Duration::from_secs(30))).ok();
                    let registration = match replicas.add(&stream) {
                        Ok(r) => r,
                        Err(e) => {
                            warn!("replica {addr}: {e}");
                            continue;
                        }
                    };
                    let mut bw = BufWriter::with_capacity(tcp_buffers, stream.try_clone().unwrap());
                    let _ = bw.write_all(&magic);
                    let _ = bw.flush();
                    let rx = tx.subscribe();
                    let exit = should_exit.clone();
                    thread::spawn(move || {
                        if let Err(e) = stream::write_client_loop(stream, rx, &exit) {
                            log_connection_end("replica", addr, "write failed", &e);
                        }
                        drop(registration);
                    });
                }
                Err(ref e) if e.kind() == ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(e) => {
                    warn!("replica accept error: {e}");
                    thread::sleep(Duration::from_millis(100));
                }
            }
        }
    })
}

/// Spawn the cancel thread that listens for shutdown signal and cancels async reads
fn spawn_cancel_thread(
    ctl: Arc<Mutex<device::Controller>>,
    receiver: std::sync::mpsc::Receiver<()>,
    should_exit: Arc<AtomicBool>,
) -> thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let _ = receiver.recv();
        info!("stopping read from device");
        // Set before cancelling, so the read thread sees a requested stop.
        should_exit.store(true, Ordering::SeqCst);
        if let Ok(mut guard) = ctl.lock() {
            guard.cancel_async_read();
        }
    })
}

/// Proxy mode: connect upstream, accept local primary+replicas, fan-out
fn run_proxy_multi(args: Args) -> StdResult<(), RtlTcpError> {
    let upstream = args
        .upstream
        .as_ref()
        .ok_or_else(|| RtlTcpError::Config("--upstream required in proxy mode".to_string()))?;
    let read_timeout = Duration::from_secs(args.read_timeout);

    let should_exit = Arc::new(AtomicBool::new(false));
    let (sender, _receiver) = sync_channel(1);
    let primaries = OpenClients::default();
    let replicas = OpenClients::default();

    ctrlc::set_handler({
        let s = sender.clone();
        let e = should_exit.clone();
        let primaries = primaries.clone();
        let replicas = replicas.clone();
        move || {
            info!("received signal");
            let _ = s.try_send(());
            e.store(true, Ordering::SeqCst);
            primaries.shutdown_all();
            replicas.shutdown_all();
        }
    })
    .map_err(|e| RtlTcpError::Config(format!("could not set signal handler: {e}")))?;

    let (primary_listener, replica_listener) = bind_listeners(&args)?;

    let (upstream_host, upstream_port_str) = upstream
        .rsplit_once(':')
        .ok_or_else(|| RtlTcpError::Config(format!("invalid upstream: {upstream}")))?;
    let upstream_port: u16 = upstream_port_str
        .parse()
        .map_err(|_| RtlTcpError::Config(format!("invalid upstream port: {upstream_port_str}")))?;

    let encryption_key = parse_encryption_key(&args)?;

    // Connect upstream once — survives primary reconnections
    let upstream_conn = proxy::connect_upstream(
        upstream_host,
        upstream_port,
        encryption_key,
        Duration::from_millis(500),
    )?;
    let is_chain = upstream_conn.is_chain;
    let magic_packet = upstream_conn.magic_packet;
    let upstream_socket = upstream_conn.stream;
    info!(
        "connected to upstream, chain mode: {is_chain}, encrypted: {}",
        upstream_conn.session.is_some()
    );

    // Samples from the upstream, and commands to it: decrypted and
    // encrypted through the session when the link is encrypted.
    let (mut upstream_reader, mut upstream_writer): (UpstreamReader, Box<dyn Write + Send>) =
        match upstream_conn.session {
            Some(session) => {
                let (w, r) =
                    session.split(upstream_socket.try_clone()?, upstream_socket.try_clone()?);
                (UpstreamReader::Encrypted(r), Box::new(w))
            }
            None => (
                UpstreamReader::Plain(upstream_socket.try_clone()?, vec![0u8; 512 * 1024]),
                Box::new(upstream_socket.try_clone()?),
            ),
        };

    let (tx, _rx) = stream::new_broadcast(stream::DEFAULT_BROADCAST_CAPACITY);

    // Upstream reader thread → broadcast. Losing the upstream, or data that
    // fails authentication, stops the proxy with an error.
    let thread_upstream = thread::spawn({
        let utx = tx.clone();
        let uexit = should_exit.clone();
        let primaries = primaries.clone();
        let replicas = replicas.clone();
        move || -> StdResult<(), RtlTcpError> {
            loop {
                match upstream_reader.next_chunk() {
                    Ok(chunk) => {
                        let _ = utx.send(chunk);
                    }
                    Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                        if uexit.load(Ordering::SeqCst) {
                            return Ok(());
                        }
                    }
                    Err(e) => {
                        if uexit.load(Ordering::SeqCst) {
                            return Ok(()); // shutting down: we closed the socket
                        }
                        let err = if e.kind() == ErrorKind::InvalidData {
                            RtlTcpError::Network(format!("upstream data rejected: {e}"))
                        } else {
                            RtlTcpError::Network(format!("upstream connection lost: {e}"))
                        };
                        error!("{err}; shutting down");
                        uexit.store(true, Ordering::SeqCst);
                        primaries.shutdown_all();
                        replicas.shutdown_all();
                        return Err(err);
                    }
                }
            }
        }
    });

    // Replica acceptor (runs for the life of the process)
    if let Some(listener) = replica_listener {
        spawn_replica_acceptor(
            listener,
            tx.clone(),
            magic_packet.to_vec(),
            args.whitelist.clone(),
            args.max_replicas,
            args.tcp_buffers,
            should_exit.clone(),
            replicas.clone(),
        );
    }

    primary_listener.set_nonblocking(true)?;

    // Primary reconnection loop
    while let Some((mut primary_stream, addr)) = accept_until_exit(&primary_listener, &should_exit)
    {
        let client_ip = addr.ip().to_canonical().to_string();
        if check_whitelist(&client_ip, &args.whitelist).is_err() {
            warn!(target: "rtltcp", "Connection from {client_ip} refused — not in whitelist");
            continue;
        }
        info!("primary connected from {addr}");
        // A failure here concerns this client only: log it and keep serving.
        let served = (|| -> StdResult<(), RtlTcpError> {
            primary_stream.set_nonblocking(false)?;
            primary_stream.set_read_timeout(Some(read_timeout))?;
            primary_stream.set_write_timeout(Some(Duration::from_secs(args.write_timeout)))?;
            let _registration = primaries.add(&primary_stream)?;

            // Send cached magic packet to local primary
            let mut bufw = BufWriter::with_capacity(args.tcp_buffers, primary_stream.try_clone()?);
            bufw.write_all(&magic_packet)?;
            bufw.flush()?;

            let first = await_first_command(&mut primary_stream, read_timeout)?;

            // Subscribe primary to broadcast for IQ data
            let writer = primary_stream.try_clone()?;
            spawn_primary_writer(writer, addr, tx.subscribe(), should_exit.clone());

            // Forward the primary's commands upstream until it leaves, then
            // close the connection. A chain probe from a downstream proxy is
            // answered here, not forwarded.
            let mut rate_limiter = RateLimiter::new(COMMAND_RATE_LIMIT_INTERVAL);
            let mut forward = |buf: [u8; COMMAND_HEADER_SIZE]| {
                rate_limiter.wait();
                match upstream_writer.write_all(&buf) {
                    Ok(()) => true,
                    Err(e) => {
                        warn!("failed to forward command: {e}");
                        false
                    }
                }
            };
            let keep_going = match first {
                Some(cmd) => forward(cmd),
                None => true,
            };
            let ended = if keep_going {
                CommandSource::Plain(primary_stream.try_clone()?).run(&should_exit, forward)
            } else {
                Ok(())
            };
            let _ = primary_stream.shutdown(Shutdown::Both);
            Ok(ended?)
        })();
        if let Err(e) = served {
            log_client_error("primary", addr, &e);
        }
        info!("waiting for the next primary");

        if should_exit.load(Ordering::SeqCst) {
            break;
        }
    }

    // Full shutdown
    should_exit.store(true, Ordering::SeqCst);
    primaries.shutdown_all();
    replicas.shutdown_all();
    let _ = sender.try_send(());
    let _ = upstream_socket.shutdown(Shutdown::Both);
    let upstream_result = thread_upstream
        .join()
        .unwrap_or_else(|_| Err(RtlTcpError::Network("upstream reader panicked".into())));
    info!("proxy mode shut down");
    upstream_result
}

/// Where the proxy's samples come from: the upstream socket as is, or the
/// decrypted frames of an encrypted link.
enum UpstreamReader {
    Plain(TcpStream, Vec<u8>),
    Encrypted(encryption::FrameReader<TcpStream>),
}

impl UpstreamReader {
    /// The next chunk of samples. The end of the stream is an error.
    fn next_chunk(&mut self) -> std::io::Result<Vec<u8>> {
        match self {
            UpstreamReader::Plain(stream, buf) => match stream.read(buf)? {
                0 => Err(ErrorKind::UnexpectedEof.into()),
                n => Ok(buf[..n].to_vec()),
            },
            UpstreamReader::Encrypted(reader) => reader.read_frame(),
        }
    }
}

fn parse_encryption_key(args: &Args) -> Result<Option<[u8; 32]>, RtlTcpError> {
    if let Some(ref hex_key) = args.key {
        let bytes = hex::decode(hex_key)
            .map_err(|e| RtlTcpError::Config(format!("invalid hex key: {e}")))?;
        if bytes.len() != 32 {
            return Err(RtlTcpError::Config("key must be 32 bytes".into()));
        }
        let mut k = [0u8; 32];
        k.copy_from_slice(&bytes);
        Ok(Some(k))
    } else if let Some(ref path) = args.key_file {
        let bytes = std::fs::read(path)
            .map_err(|e| RtlTcpError::Config(format!("failed to read key file {path}: {e}")))?;
        if bytes.len() != 32 {
            return Err(RtlTcpError::Config("key must be 32 bytes".into()));
        }
        let mut k = [0u8; 32];
        k.copy_from_slice(&bytes);
        Ok(Some(k))
    } else {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_outcome_cancelled_is_ok() {
        assert!(read_outcome(Ok(()), true).is_ok());
    }

    #[test]
    fn read_outcome_without_cancel_is_device_error() {
        // read_async returned on its own: the device went away.
        let r = read_outcome(Ok(()), false);
        assert!(matches!(r, Err(RtlTcpError::Device(_))), "{r:?}");
    }

    #[test]
    fn read_outcome_error_is_device_error_even_if_cancelled() {
        let err = || device::DeviceError {
            op: "rtlsdr_read_async",
            code: -1,
        };
        for cancelled in [false, true] {
            let r = read_outcome(Err(err()), cancelled);
            assert!(matches!(r, Err(RtlTcpError::Device(_))), "{r:?}");
        }
    }

    #[test]
    fn stop_flags_either_flag_requests_stop() {
        let gone = AtomicBool::new(false);
        let exit = AtomicBool::new(false);
        let stop = StopFlags {
            client_gone: &gone,
            should_exit: &exit,
        };
        assert!(!stop.requested());
        gone.store(true, Ordering::SeqCst);
        assert!(stop.requested());
        gone.store(false, Ordering::SeqCst);
        exit.store(true, Ordering::SeqCst);
        assert!(stop.requested());
    }

    fn device_arg(argv: &[&str]) -> String {
        Args::try_parse_from(argv).unwrap().device
    }

    #[test]
    fn device_flag_forms() {
        assert_eq!(device_arg(&["rtltcp-next"]), "0");
        assert_eq!(device_arg(&["rtltcp-next", "-d", "1"]), "1");
        assert_eq!(
            device_arg(&["rtltcp-next", "--device", "ADSB-1090"]),
            "ADSB-1090"
        );
        // Old flag name still accepted
        assert_eq!(device_arg(&["rtltcp-next", "--device-index", "2"]), "2");
    }

    fn parse(argv: &[&str]) -> Args {
        let mut full = vec!["rtltcp-next"];
        full.extend_from_slice(argv);
        Args::try_parse_from(full).unwrap()
    }

    #[test]
    fn key_needs_multi_client_serve_or_proxy_mode() {
        let key = "0000000000000000000000000000000000000000000000000000000000000000";
        let err = validate_args(&parse(&["--key", key]))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("single-client mode has no encryption"),
            "{err}"
        );
        assert!(validate_args(&parse(&["--key", key, "--replica-port", "1235"])).is_ok());
        assert!(validate_args(&parse(&[
            "--mode",
            "proxy",
            "--upstream",
            "127.0.0.1:1234",
            "--key",
            key
        ]))
        .is_ok());
    }

    #[test]
    fn startup_flag_defaults_match_upstream() {
        let st = parse(&[]).startup_settings();
        assert_eq!(st.frequency, 100_000_000);
        assert_eq!(st.sample_rate, 2_048_000);
        assert_eq!(st.gain, 0);
        assert_eq!(st.ppm, 0);
        assert!(!st.bias_tee);
    }

    #[test]
    fn startup_flags_long_and_short() {
        let long = parse(&[
            "--frequency",
            "162.4M",
            "--samplerate",
            "2.4M",
            "--gain",
            "29.7",
            "--ppm",
            "-3",
            "--bias-tee",
        ]);
        let short = parse(&[
            "-f",
            "162.4M",
            "--sample-rate",
            "2400000",
            "-g",
            "29.7",
            "-P",
            "-3",
            "-T",
        ]);
        for a in [long, short] {
            let st = a.startup_settings();
            assert_eq!(st.frequency, 162_400_000);
            assert_eq!(st.sample_rate, 2_400_000);
            assert_eq!(st.gain, 297);
            assert_eq!(st.ppm, -3);
            assert!(st.bias_tee);
            assert!(validate_args(&a).is_ok());
        }
    }

    #[test]
    fn startup_flag_errors() {
        let bad = |argv: &[&str]| {
            let mut full = vec!["rtltcp-next"];
            full.extend_from_slice(argv);
            match Args::try_parse_from(full) {
                Err(_) => true,
                Ok(a) => validate_args(&a).is_err(),
            }
        };
        assert!(bad(&["-f", "abc"]));
        assert!(bad(&["-f", "3G"])); // above the tuner range
        assert!(bad(&["--samplerate", "500k"])); // librtlsdr rejects 300k-900k
        assert!(bad(&["--samplerate", "4M"]));
        assert!(bad(&["-g", "60"]));
        assert!(bad(&["-P", "1000"]));
        assert!(bad(&["--mode", "proxy", "--upstream", "h:1", "-f", "100M"]));
        assert!(bad(&["--mode", "proxy", "--upstream", "h:1", "-T"]));
        assert!(!bad(&["--mode", "proxy", "--upstream", "h:1"]));
    }
}
