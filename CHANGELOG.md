# Changelog
## [0.12.0] - 2026-12-20

### Added
- **Startup log line listing the listening ports**, in every mode: `listening on <addr>: primary port <p>, replica port <r>`, or `… primary port <p>, no replica port`. The ports are read from the bound sockets, so they are correct under systemd socket activation. Replaces the multi-client `replica port listening on <r>` line.
- **README documents `rtltcp-capture` and `rtltcp-replay`**, the companion tools for recording and replaying I/Q streams.

### Changed
- **Project renamed from `rtltcp2026` to `rtltcp-next`.** The binary is now `rtltcp-next`, the library crate is `rtltcp_next`, and release archives are named `rtltcp-next-<tag>-linux-<arch>.tar.gz`.
- **Master/slave renamed to primary/replica throughout**: `--master-port` is now `--primary-port`, `--slave-port` is `--replica-port`, and `--max-slaves` is `--max-replicas`. The old names still work as hidden aliases; `-p` and `--port` are unchanged. Help text, log and error messages use the new terms.
- **Each client disconnect is logged once**, at info, as `<role> <addr> disconnected` (`client` in single-client mode, `primary` or `replica` otherwise), instead of up to three lines carrying the raw OS error (e.g. `client disconnected: Broken pipe (os error 32)`). The error is logged at debug. After a primary leaves, multi-client and proxy modes log `waiting for the next primary`. `stream::write_client_loop` now returns the write error that ended it instead of logging it.
- **Encrypted chains are not compatible with `rtltcp2026`.** The handshake's confirmation string changed to `rtltcp-next encrypted chain v1`, so an `rtltcp-next` proxy and an `rtltcp2026` upstream (or the reverse) fail the handshake with "unexpected handshake confirmation". Unencrypted chains are unaffected.
- **`systemd/rtltcp.socket` listens on `127.0.0.1:1234`** instead of `[::]:1234`, matching the server's default bind address. If you installed this file and need clients on other machines to connect, set `ListenStream=0.0.0.0:1234` (or `[::]:1234`) in your copy.

### Fixed
- **The bundled systemd services start the right binary**: `systemd/rtltcp.service` and `systemd/hardened_rtltcp.service` ran `/usr/local/bin/rtltcp`, the binary name from before v0.8.0. They now run `/usr/local/bin/rtltcp-next`.
- **`--help` no longer shows the `--tcp-buffers` default twice.**
- **README corrections**: the proxy example uses a real client, the `cargo run` lines name the binary, the command interval is 10ms everywhere, pre-built binaries are listed for x86_64 and aarch64, and the socket activation and chain-probe descriptions match the code.

## [0.11.0] - 2026-12-11

### Added
- **All rtl_tcp commands (0x01-0x0e) implemented**, each mapped to the same librtlsdr call as upstream `rtl_tcp`. New: 0x06 IF gain, 0x07 test mode, 0x09 direct sampling (HF), 0x0a offset tuning, 0x0b RTL crystal frequency, 0x0c tuner crystal frequency, 0x0d gain by index, 0x0e bias tee. Clients such as SDR++, SDR# and GQRX send 0x0d from their gain sliders; it was previously logged as an unsupported command.
- **Connect header reports the real tuner**: tuner type and gain-step count now come from the open device instead of being hardcoded to an R820T with 29 gains. Logged at startup.
- `rtltcp-replay` decodes and logs the new commands.
- **rtl_tcp-style startup flags**: `-f/--frequency` (default 100 MHz), `--samplerate` (default 2048000), `-g/--gain` in dB (default 0 = automatic), `-P/--ppm` (default 0) and `-T/--bias-tee`. Frequency and sample rate accept k/M/G suffixes (`162.4M`). Values are validated at startup; the sample rate against the ranges librtlsdr accepts. Rejected in proxy mode.
- **`--version` reports the git tag** the binary was built from (`v0.11.0`, or `v0.11.0-N-g<hash>` after it), taken from the CI tag on release builds; falls back to the `Cargo.toml` version without git. A build warning flags a tag that doesn't match `Cargo.toml`.
- `rtltcp-replay --port 0` binds a free port; the bound address is printed to stdout as `listening on <addr>`.
- **Select the device by serial number**: `-d/--device` accepts a serial number (exact, unique prefix, or unique suffix) as well as an index, matched in the same order as upstream `rtl_tcp -d`. Found devices and the selected one are logged at startup. The flag was renamed from `--device-index`, which remains as an alias.

### Fixed
- **Single-client mode keeps listening after a disconnect**: previously the server exited when its client disconnected. It now waits for the next client, as upstream `rtl_tcp` does. The device stays open between clients, and buffered samples are discarded before each new client's stream. If the device fails (for example, is unplugged), the server exits with a device error, so a supervisor such as systemd can restart it, rather than serving later clients a dead stream.
- **Wrong `--device` reported at startup in single-client mode**: the device was only opened when the first client connected, so a bad `--device` went unnoticed until then. It is now opened before the port is bound.
- **A rejected (non-whitelisted) connection no longer stops the server**, in single-client, multi-client and proxy modes; it is dropped and the server keeps listening. Previously any host could stop a multi-client or proxy server by connecting to the master port. Transient accept errors, and errors setting up a master connection (for example, a client that resets immediately), are logged instead of stopping the server.
- **Fatal errors printed readably on stderr** (`rtltcp2026: Device error: …`) instead of as a debug dump.
- **Commands no longer dropped by the rate limiter**: Commands arriving less than the minimum interval apart were silently discarded, so part of a client's connect-time setup burst (frequency, sample rate, gain…) could be lost. They are now delayed instead, and the interval is lowered from 50ms to 10ms. Applies to serve and proxy modes.
- **0x03 (tuner gain mode) and 0x08 (RTL AGC) are now independent**: Previously each changed both the tuner gain mode and the RTL2832 digital AGC, so turning RTL AGC on overrode a manual gain. Each now changes only its own setting, as upstream.
- **Flaky replay tests**: the replay tests picked a "free" port, released it, then started replay on it, so parallel tests could connect to each other's replay. This showed up as intermittent "connection reset" failures and occasional indefinite hangs. Replay now binds port 0 itself and reports the address; test clients have read/write timeouts, waits are bounded, and the replay process is killed when a test fails instead of being left running.
- **Proxy encryption works, and is authenticated** (`--key` / `--key-file`). Previously the proxy never decrypted the upstream's samples, so clients received ciphertext; keys were never verified, so a wrong or one-sided key made the upstream execute garbage commands (which could include bias tee on); a key on the upstream only stalled the stream silently; and a short socket write could desynchronise the cipher. The link now uses XChaCha20-Poly1305 in length-prefixed frames, with a handshake that confirms both ends hold the same key. A key on only one end, or different keys, stops the proxy at startup with a message saying which. With a key, the upstream's master port only accepts an encrypted proxy and applies no unauthenticated command. The wire format is new and not compatible with the old one, which never worked. `--key` is now rejected in single-client serve mode, which has no encryption, instead of being silently ignored.
- **The proxy exits when it loses its upstream** (or receives data that fails authentication), with a network error, instead of running on with no samples.
- **The proxy no longer forwards a downstream proxy's 0xF0 chain probe** to its upstream, whose ack would have been mixed into every client's sample stream.
- **A proxy's chain probe is answered before any samples flow**, in all serve modes and in proxy mode. Samples used to start right after the header, so a probe arriving a moment later was answered in the middle of the sample stream: the proxy misread samples as the ack, and the ack's 5 bytes ended up in every client's samples, swapping I and Q. A new plain master now gets up to 0.5 s to send its first command before samples start (in multi-client mode the header is also sent before the sample writer starts). With `--key`, a master must start the encrypted handshake within 5 s or is disconnected, so a silent connection cannot hold the master slot; and a master whose commands are rejected is disconnected rather than left streaming.
- **Multi-client mode exits when the device fails**: when the sample read ended with an error or on its own (for example, the dongle was unplugged), the read thread just stopped and the server kept accepting clients that got a header and no samples. It now closes all clients and exits with a device error, as single-client mode does, so a supervisor such as systemd can restart it.
- **`--max-slaves` counts connected slaves** (multi-client and proxy modes): the limit counted every slave connection since startup and never went down, so once that many slaves had ever connected, new slaves were left hanging with no header even when none were connected. Closed slave sockets are now also released instead of being kept until shutdown. A slave connecting while the limit is reached is now refused: its connection is closed at once and a warning is logged, instead of it waiting with no header.
- **Ctrl-C exits while a master is connected** (multi-client and proxy modes): the server waited for the master's command read, which only noticed shutdown after a command arrived, so an idle client that stayed connected kept the server running indefinitely. Shutdown now closes all client sockets, and the command read also checks for shutdown when it times out.
- **No "Broken pipe" warning when a client disconnects** (multi-client and proxy modes): a client that hung up made the sample writer log `writer thread: write error, stopping: Broken pipe` as a warning. Disconnects are now logged at info level; other write errors are still warnings. Likewise, a client that resets right after connecting (before the header is sent) is logged at info as `<client|master> <addr> disconnected: …` in all modes, instead of as a warning.
- **Negative tuner gains accepted**: 0x04 range widened from 0..500 to -100..500 tenths of a dB; the E4000's lowest gain is -1.0 dB.

### Security
- **Dependencies with known advisories updated**: `tracing-subscriber` 0.3.18 to 0.3.23 (RUSTSEC-2025-0055: logged input could inject ANSI escape sequences into the terminal) and `tokio` 1.52.3 to 1.53.3 (RUSTSEC-2026-0386: unsound `AsyncFd` constructors). The yanked `pin-project-lite` 0.2.17 is replaced by 0.2.19.

### Changed
- **`chacha20` replaced by `chacha20poly1305`** (RustCrypto, same family) for the encrypted proxy chain. `rtltcp2026::encryption` has a new API (`proxy_handshake`, `upstream_handshake`, `Session`, `FrameWriter`, `FrameReader`); `EncryptedWriter`, `EncryptedReader` and the nonce-exchange functions were removed.
- **librtlsdr accessed directly** through a new `device` module (`src/device.rs`) instead of the `rtlsdr_mt` and `rtlsdr_sys` crates, which lack most of the calls above. Requires librtlsdr 0.6.0 or newer (for bias tee), found via pkg-config in a new `build.rs`. The tuner type is read as an integer rather than a Rust enum, so an unexpected value from the library is no longer undefined behaviour, and a panic in the sample callback aborts instead of unwinding into C.
- Device command handling moved into a single `control::handle_command`, shared by single- and multi-client serve modes, with unit tests against a mock tuner covering every command.
- `control::MAGIC_PACKET` replaced by `control::dongle_info(tuner, gain_count)`.

## [0.10.1] - 2026-05-24

### Fixed
- **CI workflows**: Replaced `--all-features` with `--features daemon_systemd` across all CI jobs to exclude hardware-dependent tests. The `hardware-tests` feature requires physical RTL-SDR devices and was causing spurious failures in CI (coverage, test, clippy, docs).
- **MSRV clippy**: Fixed `needless_borrows_for_generic_args` at `src/main.rs:158` (`TcpListener::bind(&addr)` → `TcpListener::bind(addr)`).
- **Code formatting**: Ran `cargo fmt` to satisfy the Rustfmt CI check.

## [0.10.0] - 2026-05-24

### Added
- **`rtltcp-capture` binary**: Connects to an RTL_TCP server and saves IQ data with timestamps to a self-describing file format (`RTLX` magic). Supports configurable duration, timeout, and in-memory buffer threshold (`--buffer-mem`). Captures Ctrl-C gracefully with final flush and stats.
- **`rtltcp-replay` binary**: Replays captured IQ data as a minimal RTL_TCP server. Supports speed control (`--speed 0` = async, `1.0` = realtime), loop mode (`--loop`), and logs all client commands (frequency, sample rate, gain, AGC, etc.) with decoded values.
- **Capture file format**: Chunked binary format with `RTLX` magic (4 bytes), version (u32 LE), magic payload length + payload, followed by timestamped chunks (timestamp u64 LE, length u32 LE, data).
- **Command logging test** (`TASK-016`): Integration test verifying all three command types (SET_FREQUENCY, SET_SAMPLE_RATE, CHAIN_DETECT) appear in replay stderr output.
- **Error-path tests** (`TASK-018`): 6 automated tests covering missing file, corrupted magic, empty file, connection failure, invalid arguments, and clean disconnect.

### Fixed
- **Replay command reader thread**: Changed from polling `cmd_quit` before each `read_exact` to using `set_read_timeout(200ms)` with `checked`-quit-on-timeout. Previously, buffered commands could be discarded if the main thread finished and set the quit flag while commands were pending in the TCP receive buffer.
- **`--loop-mode` renamed to `--loop`**: CLI flag now matches the design spec (REQ-012/TASK-010). The `--loop-mode` flag still works as long-form fallback.
- **Replay tracing output**: Explicitly configured to go to stderr (previously defaulted to stdout), consistent with tracing-subscriber conventions.

## [0.9.4] - 2026-05-22

### Fixed
- **Cipher lock poison recovery**: Proxy control thread now logs a warning and recovers from a poisoned `write_cipher` Mutex instead of silently forwarding commands in plaintext.

### Changed
- **Strengthened encrypted command test**: Expanded to verify keystream continuation across multiple consecutive commands, replacing the previous single-command assertion. Replaced fragile `sleep(50ms)` with channel-based synchronization.

## [0.9.3] - 2026-05-22

### Fixed
- **Proxy command encryption**: Proxy control thread now encrypts forwarded commands with ChaCha20 when upstream connection is encrypted. Previously commands were sent in plaintext while server expected encrypted data, producing "unsupported command" warnings on the upstream server.
- **Build warnings eliminated**: removed unused `warn` import, suppressed dead-code warnings on test-only `EncryptedReader`/`EncryptedReader::new`, prefixed unused `_write_cipher`/`_receiver`/`_receiver`.

### Changed
- `UpstreamConnection.encryption_key` replaced with `read_cipher`/`write_cipher` (ChaCha20 ciphers). `connect_upstream` creates ciphers from exchanged nonces. Downstream consumers use `write_cipher` directly instead of reconstructing ciphers from raw nonces.

## [0.9.2] - 2026-05-22

### Fixed
- **Ctrl-C now cleanly shuts down the server**: Master listener set to non-blocking mode with a poll loop. Previously `accept()` blocked indefinitely, preventing the shutdown signal from being checked.
- **Non-blocking shutdown in proxy mode**: Same fix applied to `run_proxy_multi`.

## [0.9.1] - 2026-05-22

### Fixed
- **Master now receives IQ data**: Subscribed master to broadcast channel in multi-client serve mode. Previously master got magic packet but no IQ data — only slaves were wired.
- **Control thread no longer dies on idle timeout**: `WouldBlock` and `TimedOut` now `continue` instead of `break`. Linux `SO_RCVTIMEO` fires as `EAGAIN`/`WouldBlock` after `read-timeout` seconds; previously killed the control thread, making the server unrecoverable.
- **Master reconnection**: Both serve and proxy modes now loop back to `accept()` after master disconnect. `read_async` runs on its own thread so it doesn't block re-accept. Previously a single accept+control thread meant master reconnect was impossible without restart.
- **Proxy upstream stream thread safety**: Wrapped upstream control stream in `Arc<Mutex<>>` to survive master reconnection loop.
- **Master-port/slave-port conflict**: `validate_args` rejects identical ports with a clear error instead of cryptic `AddrInUse`.

### Added
- Integration test: `test_master_slave_same_port_rejected` — verifies port conflict validation.

## [0.9.0] - 2026-05-22

### Added
- **Multi-client serve mode**: One USB device drives a master connection, up to 10 slave connections receive identical IQ data read-only via `tokio::sync::broadcast` fan-out
- **Proxy mode**: Chain rtltcp servers together with `--mode proxy --upstream host:port` to relay IQ across the network
- **Chain detection**: Downstream proxies probe upstream with reserved opcode `0xF0` (500ms timeout) to detect proxy protocol support
- **ChaCha20 encryption**: Optional encryption between chained proxies via `--key <hex>` or `--key-file <path>` with automatic nonce exchange
- **New CLI flags**: `--mode`, `--slave-port`, `--max-slaves`, `--upstream`, `--key`, `--key-file`
- **New dependencies**: `tokio` (sync), `chacha20`, `rand`, `hex`
- `hardware-tests` Cargo feature for real-device integration tests
- 170+ test cases covering broadcast fan-out, chain detection, encryption round-trips, protocol commands, and graceful shutdown

### Changed
- `--port` aliased to `--master-port`. The `-p` short flag still works. Existing invocations unchanged
- Control module extracted to `src/control.rs` (constants, validation, rate limiter, whitelist, AGC state)
- Stream module created in `src/stream.rs` (broadcast channel + per-client writer loop)
- Proxy module created in `src/proxy.rs` (upstream connection, chain detection)
- Encryption module created in `src/encryption.rs` (EncryptedReader/Writer, nonce exchange)
- Single-client mode preserved as `run_serve_single` with identical behavior
- README fully updated with new CLI, usage examples, protocol docs, and migration guide

## [0.7.4] - 2026-05-14

### Fixed
- Restored BufWriter with per-buffer flush to fix rtl_433 stalls (while keeping the tcp_buffers CLI flag)
- Added bytes-sent diagnostic for read_async troubleshooting


All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.7.3] - 2026-05-13

### Fixed
- **Spurious gain mode logging**: Only log gain mode changes when the state actually changes, eliminating repeated log spam from clients that repeatedly send the same gain mode command

## [0.7.2] - 2026-05-13

### Fixed
- **IP whitelist IPv4-mapped IPv6 addresses**: Normalize IPv4-mapped IPv6 addresses (::ffff:a.b.c.d) to IPv4 before CIDR matching, fixing whitelist rejection when binding to 0.0.0.0

### Changed
- Simplified CI/CD to x86_64 native builds only, removed ARM cross-compilation attempts
- Removed cargo.io publishing from CD workflow

### CI/CD
- Fixed rustfmt issues across all source files
- Fixed MSRV job missing clippy component
- Fixed publish dry-run failing on Cargo.lock dirty state

## [0.7.1] - 2026-05-11

### Changed
- Removed "Publishing to Cargo" job from CD workflow

## [0.7.1] - 2026-05-11

### Changed
- Simplified CI/CD to x86_64 native builds only, removed ARM cross-compilation attempts
- Removed cargo.io publishing from CD workflow

## [0.7.0] - 2026-05-11

### Changed
- Simplified CD workflow to x86_64 native builds only
- Added permissions: contents: write to CD release job
- Fixed release step to upload files directly with create command

### CI/CD
- Fixed rustfmt issues across all source files (48+ diffs)
- Added clippy component to MSRV test job
- Added --allow-dirty to publish dry-run
- Regenerated Cargo.lock for MSRV compatibility (v3 format)

## [0.6.1] - 2026-05-11

### Fixed
- **Clippy lint fixes**: Renamed error variants from `*Error` to without suffix to fix `clippy::enum_variant_names`
- **Clippy lint fixes**: Replaced manual range checks with `RangeInclusive::contains()` method and defined range constants
- **Clippy lint fixes**: Replaced `unwrap_or_else` with `unwrap_or` in RateLimiter for performance improvement
- **Clippy lint fixes**: Removed unnecessary `i32 as i32` casts and renamed unused variables in tests

### Security
- **Dependency pinning**: All dependencies pinned to exact versions (`=X.Y.Z`) for reproducible builds
- **Security gate**: Added `fail_on_advisories: true` to audit.yml workflow to fail on security vulnerabilities

## [0.6.0] - 2026-05-10

### Added
- Comprehensive test coverage with 150+ test cases across all modules
- Enhanced documentation with security considerations and migration guide
- Mock device abstraction for testing
- Performance testing framework
- Edge case testing for all protocol commands
- Systemd service hardening example

### Changed
- Replaced `Box<dyn std::error::Error>` with custom `RtlTcpError` type throughout the application
- Improved unknown command logging with warning level and counter
- Enhanced test coverage and documentation

## [0.4.0] - 2026-05-10

### Added
- Custom error type (`RtlTcpError`) with proper error handling throughout the application
- Enhanced shutdown handling for responsive signal processing

### Changed
- Replaced `Box<dyn std::error::Error>` with custom `RtlTcpError` type throughout the application
- Improved unknown command logging with warning level and counter

## [0.3.0] - 2026-05-10

## [0.3.0] - 2026-05-10

### Added
- Configurable read/write timeout values via `--read-timeout` and `--write-timeout` CLI flags
- Rate limiting for commands to prevent command flooding (50ms minimum interval)
- Input validation for protocol payloads (frequency, sample rate, gain ranges, PPM values)
- Warning when binding to all interfaces for security awareness

### Changed
- **BREAKING**: Default bind address changed from `[::]` to `127.0.0.1` for security
- Enhanced command processing with input validation and bounds checking

### Security
- Default localhost binding prevents accidental network exposure
- Rate limiting prevents command flooding attacks
- Input validation prevents out-of-range values from reaching device

## [0.2.1] - 2026-05-10

### Added
- Client IP address logging on connection for security auditing
- Read/write timeout protection against Slowloris DoS attacks
- Input validation with bounds checking for CLI arguments
- Comprehensive unit tests for all protocol command parsing
- Protocol parsing tests for unknown commands

### Changed
- Replaced duplicated mutex handling with `with_control` helper function
- Enhanced error logging to include actual error messages instead of discarding them
- Improved error context on device and system calls with proper error chaining
- Simplified CD workflow to x86_64 native builds only
- Added MSRV verification job to CI pipeline
- Enhanced streaming failure logging with error details

### Fixed
- Critical crash issues that caused panics on client disconnects
- Command 0x03 logic error where manual gain incorrectly enabled AGC
- Mutex poisoning and channel deadlock problems
- Error values silently discarded in device operations

### Security
- Added client IP address logging for audit trail
- Added 30-second read/write timeouts to prevent DoS attacks
- Enhanced input validation with reasonable bounds for all CLI arguments

## [0.2.0] - 2026-05-10

### Added
- Comprehensive error handling throughout the application to prevent crashes
- Unit tests for protocol parsing and magic packet validation
- Integration tests for binary functionality
- Named constants for RTL-TCP protocol command codes
- Release profile optimizations (LTO, codegen-units, strip)

### Changed
- Fixed critical stability issues that caused panics on client disconnects
- Replaced all unsafe `.unwrap()` calls with proper error handling
- Fixed command 0x03 logic bug (manual gain was incorrectly enabling AGC)
- Improved shutdown handling to ensure clean resource cleanup
- Fixed compile error in non-systemd code path
- Fixed channel deadlock that caused immediate process exits
- Fixed normal-completion hang when read_async completes normally
- Fixed mutex poisoning cascade that caused multi-panic crashes
- Updated CI/CD workflows with modern GitHub Actions
- Updated dependencies and MSRV to Rust 1.74

### Security
- Removed abandoned GitHub Actions dependencies

## [0.1.1] - 2024-01-15

### Added
- Initial release with basic rtl-tcp functionality
- Support for systemd socket activation
- Better buffering compared to original rtl-tcp implementation