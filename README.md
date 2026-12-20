# rtltcp-next

[![CI](https://github.com/gofaster/rtltcp-next/workflows/CI/badge.svg)](https://github.com/gofaster/rtltcp-next/actions)
[![Rust Version](https://img.shields.io/badge/rust-1.75%2B-blue)](https://www.rust-lang.org)

Fork of [dlasher/rtltcp2026](https://github.com/dlasher/rtltcp2026), which is a fork of [niclashoyer/rtltcp](https://github.com/niclashoyer/rtltcp) with stability, security, and performance improvements for production use.

## Key Enhancements over Original

### Multi-Client Proxy Architecture (v0.9.0+)
- **Serve mode** with a driver (primary) connection and, with `--replica-port`, up to 10 read-only consumer (replica) connections. One USB device, many clients.
- **Proxy mode** chains multiple rtltcp servers together, relaying IQ data across the network. Upstream chain detection uses a 0xF0 protocol probe.
- **Optional authenticated encryption** (XChaCha20-Poly1305) between a proxy and its upstream protects IQ data and commands in transit.
- **tokio::sync::broadcast** fan-out delivers identical IQ data to every connected client from a single USB read loop.

### Security Hardening
- Server enforces 30s read/write timeouts and space device commands at least 10ms apart (commands are delayed, never dropped) to prevent connection exhaustion and flooding attacks.
- Protocol commands are bounds-checked before reaching hardware.
- Default bind address is `127.0.0.1`, not all interfaces.
- systemd service files ship with namespace isolation, capability dropping, and syscall filtering.

### Stability & Performance
- TCP buffer management flushes each USB transfer batch immediately. Clients like rtl_433 no longer stall waiting for data.
- `RtlTcpError` replaces boxed errors. Client disconnects don't panic the server.
- Signal handling cleans up device resources and threads on shutdown.

### Tooling & Quality
- 250+ test cases cover edge cases, protocol parsing, broadcast fan-out, chain detection, encryption round-trips, and graceful shutdown.
- Dependencies use semver-compatible ranges with `Cargo.lock` for reproducible builds.

## Features
- **Multi-client serve**: One USB device, one primary client drives commands, up to 10 replica clients receive IQ data.
- **Proxy chaining**: Chain rtltcp servers together. Supports optional authenticated encryption (XChaCha20-Poly1305) between links.
- **Chain detection**: Downstream proxies automatically detect upstream proxy support via 0xF0 protocol probe with 500ms timeout.
- Custom error type prevents crashes on client disconnect or device errors.
- Signal handler shuts down device resources and threads cleanly.
- Client IP logging, DoS protection, input validation.
- systemd socket activation leaves the USB dongle idle until the first client connects.
- Runs reliably on Linux (x86_64, ARM via local build).
- Rate limiting prevents command flooding attacks.
- Input validation rejects out-of-range values before they reach hardware.

## Security Considerations

### Network Security
- Listens on `127.0.0.1` by default. No accidental network exposure.
- 30s timeouts and a 10ms minimum command interval prevent Slowloris and command flooding.
- All command payloads validated against hardware-safe ranges.
- Client IP logged on connection for security auditing.
- Server warns when binding to `0.0.0.0` or `::`.
- **Multi-client**: Primary connection drives hardware commands; replica connections are read-only (no hardware access).
- **Proxy**: The upstream link can be encrypted and authenticated with a pre-shared 32-byte key. With a key, the upstream's primary port only accepts an encrypted proxy holding the same key; other primaries are disconnected before any command is applied.

### System Security
- systemd service files restrict process capabilities, namespaces, and syscalls.
- Process runs with minimal required permissions.
- No root privileges required for normal operation.
- Rust's ownership model prevents buffer overflows and use-after-free bugs.

## Installation

### Download the latest binary release

Grab the [latest release](https://github.com/gofaster/rtltcp-next/releases):

> **Note:** v0.11.0 was released before the project was renamed. Its archives and binary are still named `rtltcp2026`, and it only accepts the old flag names (`--master-port`, `--slave-port`, `--max-slaves`). The examples below use the new names, which need a build from source until the next release.

```bash
# x86_64 Linux
wget https://github.com/gofaster/rtltcp-next/releases/download/v0.11.0/rtltcp2026-v0.11.0-linux-x86_64.tar.gz
tar xzf rtltcp2026-v0.11.0-linux-x86_64.tar.gz
sudo mv rtltcp2026 /usr/local/bin/rtltcp-next
chmod +x /usr/local/bin/rtltcp-next

# aarch64 Linux (Odroid, Raspberry Pi 4/5, etc.)
wget https://github.com/gofaster/rtltcp-next/releases/download/v0.11.0/rtltcp2026-v0.11.0-linux-aarch64.tar.gz
tar xzf rtltcp2026-v0.11.0-linux-aarch64.tar.gz
sudo mv rtltcp2026 /usr/local/bin/rtltcp-next
chmod +x /usr/local/bin/rtltcp-next
```

### Build from source

Requirements:
- Rust 1.75 or later
- librtlsdr-dev 0.6.0 or later (found via pkg-config)
- libsystemd-dev

```bash
git clone https://github.com/gofaster/rtltcp-next.git
cd rtltcp-next
cargo build --release
sudo cp target/release/rtltcp-next /usr/local/bin/
```

### Building for ARM (aarch64)

Pre-built binaries cover x86_64 and aarch64 Linux. To build on the ARM device itself (Odroid, Raspberry Pi):

```bash
sudo apt install -y librtlsdr-dev libsystemd-dev build-essential pkg-config
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
source ~/.cargo/env
git clone https://github.com/gofaster/rtltcp-next.git
cd rtltcp-next
cargo build --release
sudo cp target/release/rtltcp-next /usr/local/bin/
```

Builds natively on the target device. No cross-compilation toolchain needed.

## Usage

### Command Line Options

```
An I/Q spectrum server for RTL2832 based DVB-T receivers

Usage: rtltcp-next [OPTIONS]

Options:
      --mode <MODE>                    operating mode: "serve" (default) or "proxy"
                                       [default: serve] [possible values: serve, proxy]
  -a, --address <ADDRESS>              listen address [default: 127.0.0.1]
  -p, --primary-port <PRIMARY_PORT>    primary port — accepts the driver connection
                                       (alias for --port) [default: 1234]
      --replica-port <REPLICA_PORT>    replica port — accepts read-only consumer connections
      --max-replicas <MAX_REPLICAS>    maximum number of connected replicas [default: 10]
      --upstream <UPSTREAM>            upstream rtltcp server (host:port) for proxy mode
      --key <KEY>                      hex-encoded 32-byte encryption key
      --key-file <KEY_FILE>            path to 32-byte raw encryption key file
  -d, --device <DEVICE>                device index, or serial number (exact, or a
                                       unique prefix or suffix) [default: 0]
                                       [aliases: device-index]
  -b, --buffers <BUFFERS>              number of decoding buffers [default: 15]
  -s, --tcp-buffers <TCP_BUFFERS>      tcp sending buffer size (bytes)
                                       [default: 512000, range: 1-10485760]
      --read-timeout <READ_TIMEOUT>    socket read timeout in seconds [default: 30]
      --write-timeout <WRITE_TIMEOUT>  socket write timeout in seconds [default: 30]
      --whitelist <WHITELIST>          IP whitelist (CIDR notation)
  -f, --frequency <FREQUENCY>          frequency to tune to at startup, in Hz; k/M/G
                                       suffixes accepted (e.g. 162.4M) [default: 100M]
      --samplerate <SAMPLERATE>        sample rate in Hz; k/M/G suffixes accepted
                                       [default: 2048000]
  -g, --gain <GAIN>                    tuner gain in dB, or 0 for automatic gain
                                       [default: 0]
  -P, --ppm <PPM>                      frequency correction in ppm [default: 0]
  -T, --bias-tee                       enable bias-T on GPIO pin 0 (powers an active
                                       antenna or LNA)
  -h, --help                           Print help
  -V, --version                        Print version
```

### Modes

**serve** (default) — Attach to a local RTL-SDR device. Without `--replica-port`, serve one client at a time, like upstream `rtl_tcp`. With `--replica-port`, accept one primary client that drives commands and up to `--max-replicas` (default 10) replica clients that receive IQ data read-only.

**proxy** — Connect to an upstream rtltcp server and relay IQ data to local clients. Optionally encrypt the upstream link (XChaCha20-Poly1305, pre-shared key).

### Usage Examples

#### Basic usage (single client, backward compatible)

```bash
rtltcp-next                          # localhost:1234, device 0
rtltcp-next -p 8000                  # custom port
rtltcp-next --address 0.0.0.0        # all interfaces
```

#### Initial device settings

Like upstream `rtl_tcp`, the device is set up at startup; a client can change any of it afterwards with protocol commands:

```bash
rtltcp-next -f 162.4M --samplerate 2.4M -g 29.7 -P 1   # AIS, manual gain, ppm correction
rtltcp-next -f 1090M --samplerate 2M -T                # ADS-B with a powered LNA
```

| Flag | rtl_tcp | Default | Notes |
|------|---------|---------|-------|
| `-f, --frequency` | `-f` | 100 MHz | Hz, with optional k/M/G suffix |
| `--samplerate` (alias `--sample-rate`) | `-s` | 2048000 | Hz, with optional k/M/G suffix; 225001-300000 or 900001-3200000. `-s` is `--tcp-buffers` here |
| `-g, --gain` | `-g` | 0 (automatic) | dB; the nearest gain the tuner supports is used |
| `-P, --ppm` | `-P` | 0 | ppm, -200 to 200 |
| `-T, --bias-tee` | `-T` | off | Puts DC on the antenna input. Only use it with an antenna or LNA that expects bias-T power |

These flags apply to serve mode only; proxy mode rejects them, since the upstream server owns the device.

The device is opened at startup, so a wrong `--device` is reported immediately. One client is served at a time; when it disconnects, the server keeps running and waits for the next one, as upstream `rtl_tcp` does. Settings the previous client made (frequency, gain, and so on) stay on the device until the next client changes them.

#### Multi-client serve: one USB, many consumers

Start the server with a replica port:

```bash
rtltcp-next \
  --mode serve \
  --primary-port 1234 \
  --replica-port 1235
```

At startup the server logs the ports it listens on:

```
INFO rtltcp_next: listening on 127.0.0.1: primary port 1234, replica port 1235
```

Connect the primary (drives hardware — frequency, gain, etc.):

```bash
# gqrx, rtl_433, or custom client on port 1234
```

Connect one or more read-only replicas:

```bash
# Additional clients on port 1235 — all receive identical IQ data
# rtl_433 --direct ... or another rtltcp-compatible client
```

Primary commands set frequency and gain; replicas just consume IQ data. Replicas cannot send commands to the hardware.

#### Proxy chain

Connect two rtltcp servers, where the downstream serves multiple clients from upstream IQ:

```bash
# Upstream: local SDR on port 9991
rtltcp-next --mode serve --primary-port 9991

# Downstream proxy: relays upstream IQ to local clients
rtltcp-next \
  --mode proxy \
  --primary-port 1234 \
  --replica-port 1235 \
  --upstream 127.0.0.1:9991
```

Connect the downstream primary to proxy (relays commands upstream):

```bash
# This client's frequency/gain/etc commands are forwarded to the upstream SDR
rtl_433 -d rtl_tcp:127.0.0.1:1234   # or any rtl-tcp compatible client
```

Connect read-only replicas to the proxy:

```bash
# These clients receive IQ data relayed from upstream via the proxy
# Multiple replicas on port 1235 get identical IQ data
```

#### Encrypted proxy chain

Encrypt and authenticate the link between a proxy and its upstream with a pre-shared key. **Both ends need the same key**, and the upstream must run multi-client serve mode (`--replica-port`):

```bash
# Generate a 32-byte key and copy it to both machines
head -c 32 /dev/urandom > /etc/rtltcp/proxy.key
chmod 600 /etc/rtltcp/proxy.key

# Upstream SDR server, with the key
rtltcp-next \
  --mode serve \
  --primary-port 9991 \
  --replica-port 9992 \
  --key-file /etc/rtltcp/proxy.key

# Downstream proxy, with the same key
rtltcp-next \
  --mode proxy \
  --primary-port 1234 \
  --replica-port 1235 \
  --upstream upstream-host:9991 \
  --key-file /etc/rtltcp/proxy.key
```

Or provide the key as a hex string: `--key <64-hex-chars>`.

- A key on only one end, or different keys, is an error: the proxy refuses to start with a message saying which, and the upstream applies no command it cannot authenticate.
- With a key, the upstream's **primary port only accepts an encrypted proxy**. A plain rtl_tcp client connecting there gets the header and is disconnected at its first command. The **replica port stays unencrypted** and read-only, so firewall it if the samples are sensitive.
- The proxy's own primary and replica ports are not encrypted; encryption covers the proxy ↔ upstream link.
- Single-client serve mode has no encryption; `--key` is rejected there.

#### Maximum replicas

```bash
rtltcp-next \
  --mode serve \
  --primary-port 1234 \
  --replica-port 1235 \
  --max-replicas 5
```

Limits concurrent replica connections. Default is 10.

#### Custom timeout settings

```bash
rtltcp-next --read-timeout 60 --write-timeout 60
rtltcp-next --read-timeout 10 --write-timeout 10
```

#### Production-ready multi-client

```bash
rtltcp-next \
  --address 127.0.0.1 \
  --primary-port 1234 \
  --replica-port 1235 \
  --max-replicas 10 \
  --device 0 \
  --buffers 20 \
  --tcp-buffers 1024000 \
  --read-timeout 60 \
  --write-timeout 60
```

#### Multiple device setup (legacy single-client)

```bash
rtltcp-next --device 0 --port 1234 &
rtltcp-next --device 1 --port 1235 &
```

Indexes can change when dongles are re-plugged or the host reboots. To pin each server to a specific dongle, select it by serial number instead:

```bash
rtltcp-next --device ADSB-1090 --port 1234 &
rtltcp-next --device AIS-162 --port 1235 &
```

`--device` is matched the way upstream `rtl_tcp -d` matches it: first as an index (if it is a number and in range), then as an exact serial, then as a serial prefix, then as a serial suffix. A prefix or suffix matching several dongles is rejected rather than picking one. Because a number is tried as an index first, a numeric serial such as `00000001` selects index 1 whenever that index exists. Many dongles ship with that serial, so give each one a unique, non-numeric serial with `rtl_eeprom -d <index> -s <serial>`. The devices found, and the one selected, are logged at startup. `--device-index` still works as an alias.

### Connect with an SDR Client

```bash
# Using gqrx, SDR#, rtl_433, or any rtl-tcp compatible client
# Connect to your server's IP on port 1234 (primary) or port 1235 (replica)
```

### Using Systemd Socket Activation

systemd socket activation starts `rtltcp-next` when the first client connects, so the RTL-SDR dongle stays idle until then. After that the server keeps running, with the device open, to serve later clients; stop the service to release the dongle.

Only the **primary port** supports socket activation. Replica ports are auto-opened by the process.

Create `/etc/systemd/system/rtltcp.service`:

```ini
[Unit]
Description=RTL TCP Service
After=network.target
Requires=rtltcp.socket
ConditionPathExists=/dev/bus/usb/

[Service]
Type=notify
ExecStart=/usr/local/bin/rtltcp-next --mode serve --replica-port 1235
TimeoutStopSec=5

# Security hardening directives
NoNewPrivileges=true
ProtectSystem=strict
ProtectHome=true
PrivateTmp=true
PrivateUsers=true
ProtectControlGroups=true
ProtectKernelModules=true
ProtectKernelTunables=true
RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX
RestrictNamespaces=true
RestrictRealtime=true
RestrictSUIDSGID=true
LockPersonality=true
MemoryDenyWriteExecute=true
RemoveIPC=true

[Install]
WantedBy=multi-user.target
```

Create `/etc/systemd/system/rtltcp.socket`:

```ini
[Unit]
Description=RTL TCP Socket
PartOf=rtltcp.service

[Socket]
ListenStream=127.0.0.1:1234

[Install]
WantedBy=sockets.target
```

Enable and start:

```bash
sudo systemctl enable rtltcp.socket
sudo systemctl start rtltcp.socket
```

### Hardened Systemd Service File

For production environments:

```ini
[Unit]
Description=RTL TCP Service (Hardened)
After=network.target
Requires=rtltcp.socket
ConditionPathExists=/dev/bus/usb/
ConditionPathExistsGlob=/dev/bus/usb/*/*

[Service]
Type=notify
ExecStart=/usr/local/bin/rtltcp-next --mode serve --replica-port 1235
TimeoutStopSec=5

# User/Group isolation
User=rtlsdr
Group=rtlsdr

# Privilege restrictions
NoNewPrivileges=true
CapabilityBoundingSet=
UMask=0077

# Filesystem protection
ProtectSystem=strict
ProtectHome=true
PrivateTmp=true
ReadWritePaths=/dev/bus/usb

# Device access
PrivateDevices=false

# Kernel protection
ProtectKernelModules=true
ProtectKernelTunables=true
ProtectControlGroups=true

# Namespace isolation
PrivateUsers=true
RestrictNamespaces=true
RestrictRealtime=true
RestrictSUIDSGID=true
LockPersonality=true

# Network restrictions
RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX

# Memory protection
MemoryDenyWriteExecute=true

# Cleanup
RemoveIPC=true

# System call filtering
SystemCallFilter=~@privileged @reboot @cpu-emulation @debug @obsolete

[Install]
WantedBy=multi-user.target
```

| Directive | Purpose |
|-----------|---------|
| `NoNewPrivileges=true` | Prevents the process from gaining new privileges |
| `ProtectSystem=strict` | Makes file system hierarchy read-only |
| `ProtectHome=true` | Blocks access to /home, /root, /run/user |
| `PrivateTmp=true` | Isolates /tmp namespace |
| `PrivateUsers=true` | Runs with private user namespace |
| `ProtectKernelModules=true` | Prevents loading kernel modules |
| `ProtectKernelTunables=true` | Makes /sys and /proc read-only |
| `RestrictAddressFamilies` | Limits socket address families |
| `SystemCallFilter` | Blocks dangerous system call categories |
| `MemoryDenyWriteExecute=true` | Prevents writable+executable memory |
| `CapabilityBoundingSet=` | Drops all Linux capabilities |
| `UMask=0077` | Restricts file permissions created by the service |

## Capture and Replay Tools

The build also produces two companion tools, for offline debugging and repeatable tests without a live SDR:

- **`rtltcp-capture`** connects to any rtl_tcp server and records the connect header and I/Q data, with timing, to a file.
- **`rtltcp-replay`** serves a recording as an rtl_tcp server, so a client sees what it would have seen live.

```bash
# Record 30 seconds from a server's replica port
rtltcp-capture --host 127.0.0.1 --port 1235 --duration 30 capture.bin

# Serve it on port 1234 at recorded speed, looping
rtltcp-replay --port 1234 --loop capture.bin

# Twice as fast; --speed 0 sends as fast as the client reads
rtltcp-replay --port 1234 --speed 2 capture.bin
```

`rtltcp-capture` options: `--host` (default 127.0.0.1), `--port` (1234), `--duration` in seconds (10), `--timeout` read timeout in seconds (1), `--buffer-mem` in bytes (64 MiB). `rtltcp-replay` options: `--bind` (127.0.0.1), `--port` (1234; 0 picks a free port and prints it as `listening on <addr>`), `--speed` (1), `--loop`.

## Protocol Commands

The rtl-tcp protocol uses a 5-byte command format: `[command_byte][4-byte big-endian payload]`. Commands 0x01-0x0e match upstream `rtl_tcp`, each calling the same librtlsdr function. Whether a setting takes effect depends on the tuner (for example, offset tuning and IF gain only apply to some tuners); failures are logged.

| Command | Code | Description | Payload | Valid Range |
|---------|------|-------------|---------|-------------|
| Set Frequency | 0x01 | Set center frequency | u32 (Hz) | 0 - 2,200,000,000 |
| Set Sample Rate | 0x02 | Set sample rate | u32 (Hz) | 0 - 3,200,000 |
| Set Gain Mode | 0x03 | Tuner gain mode | u32 | 0 = auto, nonzero = manual |
| Set Tuner Gain | 0x04 | Set manual tuner gain | i32 (tenths of a dB) | -100 - 500 |
| Set PPM | 0x05 | Set frequency correction | i32 (ppm) | -200 - 200 |
| Set IF Gain | 0x06 | Set a tuner IF stage gain (E4000) | stage in high 16 bits, i16 gain (tenths of a dB) in low 16 | |
| Set Test Mode | 0x07 | RTL2832 test mode (counter instead of samples) | u32 | 0 = off, nonzero = on |
| Set AGC | 0x08 | RTL2832 digital AGC (independent of 0x03) | u32 | 0 = off, nonzero = on |
| Set Direct Sampling | 0x09 | Direct sampling, for HF | i32 | 0 = off, 1 = I, 2 = Q |
| Set Offset Tuning | 0x0a | Offset tuning (zero-IF tuners) | u32 | 0 = off, nonzero = on |
| Set RTL Xtal | 0x0b | RTL2832 crystal frequency | u32 (Hz) | checked by librtlsdr |
| Set Tuner Xtal | 0x0c | Tuner crystal frequency | u32 (Hz) | checked by librtlsdr |
| Set Gain by Index | 0x0d | Set gain to the Nth supported value | u32 index | 0 - (gain count - 1); others ignored |
| Set Bias Tee | 0x0e | Bias tee power on the antenna input | u32 | 0 = off, nonzero = on |
| Chain Detect | 0xF0 | Probe for proxy chain support | magic "PROX" | (reserved) |

The **Chain Detect** command (0xF0) is a reserved opcode not defined in the original rtl-tcp spec. It is used internally by proxy-mode servers to detect chain support: a downstream proxy sends `[0xF0, 0x50, 0x52, 0x4F, 0x58]` and expects `[0xF0, 0x00, 0x00, 0x00, <flags>]` back within 500ms (see "Encryption Handshake" for the flags byte). If no ACK arrives, the connection proceeds in plain TCP mode.

### Connection Protocol

On connect, the server sends a 12-byte magic packet:
- Bytes 0-3: `"RTL0"` (magic identifier)
- Bytes 4-7: Tuner type of the open device (big-endian u32; librtlsdr numbering: 1 = E4000, 2 = FC0012, 3 = FC0013, 4 = FC2580, 5 = R820T, 6 = R828D, 0 = unknown)
- Bytes 8-11: Number of gain steps the tuner supports (big-endian u32, e.g. 29 for R820T). Clients use it for gain-by-index (0x0d).

In multi-client serve and proxy modes, the magic packet is cached and sent to every connected client (primary and replicas alike).

### Encryption Handshake

After the connect header, the proxy sends the 0xF0 chain probe. The upstream acks with `F0 00 00 00 <flags>`; bit 0 of `flags` is set when the upstream has a key and requires encryption. A key on only one side is detected here.

With a key on both sides, the handshake follows:

1. proxy → upstream: a random 16-byte session prefix
2. upstream → proxy: a random 16-byte session prefix
3. proxy → upstream, then upstream → proxy: a confirmation frame, which only verifies with the same key and binds both prefixes. A wrong key fails here.

All later traffic is framed: a big-endian `u32` ciphertext length, then XChaCha20-Poly1305 ciphertext (plaintext plus a 16-byte tag). Each side's nonce is its session prefix followed by a 64-bit frame counter. Upstream → proxy frames carry I/Q samples; proxy → upstream frames carry whole 5-byte commands. A frame that fails authentication closes the connection.

The format is implemented in `src/encryption.rs`. It replaces the unauthenticated ChaCha20 stream of earlier versions, which did not work and is not compatible.

## Migration Guide

### From v0.11.x to the next release

1. **The binary is renamed from `rtltcp2026` to `rtltcp-next`**, and the library crate from `rtltcp2026` to `rtltcp_next`. Update service files, scripts and `use` paths.
2. **Master/slave is now primary/replica**: `--master-port` is `--primary-port`, `--slave-port` is `--replica-port`, and `--max-slaves` is `--max-replicas`. The old names still work as hidden aliases, so existing invocations keep running; `-p` and `--port` are unchanged.
3. **Update both ends of an encrypted chain together.** The handshake changed, so an `rtltcp-next` proxy cannot use a `--key` with an `rtltcp2026` upstream, or the reverse; the proxy stops with "unexpected handshake confirmation". Unencrypted chains are unaffected.

### From v0.10.x to v0.11.0

1. **librtlsdr 0.6.0 or newer is required**, found via `pkg-config` at build time (`librtlsdr-dev` on Debian/Ubuntu). The `rtlsdr_mt` and `rtlsdr_sys` crates are no longer used.
2. **All rtl_tcp commands (0x01-0x0e) are supported.** Clients that previously logged "unsupported command" (for example for gain by index, 0x0d) now work.
3. **0x03 (tuner gain mode) and 0x08 (RTL AGC) are independent**, as in upstream `rtl_tcp`. Previously each changed both.
4. **The connect header reports the real tuner type and gain-step count** instead of always claiming an R820T with 29 gains.
5. **`--device-index` is now `--device`** (`-d` unchanged) and also accepts a serial number. `--device-index` still works as an alias.
6. **Single-client mode keeps running after the client disconnects** and waits for the next client. If you relied on it exiting (for example, restarting it per connection from a script or with systemd `Restart=`), it now stays up instead.
7. **A wrong `--device` fails at startup** in single-client mode, rather than when the first client connects.
8. **Commands are no longer dropped by the rate limiter**; they are spaced at least 10ms apart instead.
9. **Fatal errors go to stderr** as `rtltcp2026: <message>`.
10. **The device is configured at startup** like upstream `rtl_tcp`: 100 MHz, 2.048 Msps, automatic gain, bias-T off, unless `-f`, `--samplerate`, `-g`, `-P` or `-T` say otherwise. Previously the device kept librtlsdr's defaults until a client sent commands.
11. **`--version` shows the git tag** the binary was built from (e.g. `rtltcp2026 v0.11.0`, or `v0.11.0-2-gabc1234` for later commits); without git it shows the `Cargo.toml` version.
12. **Proxy encryption was redesigned and now works.** Earlier versions never decrypted samples at the proxy and could execute garbage commands on a key mismatch. The new format (XChaCha20-Poly1305, see "Encryption Handshake") is not compatible with the old one; update both ends. Give the upstream the same `--key`/`--key-file` as the proxy and run it with `--slave-port`; with a key, its master port only accepts encrypted proxies.

### From v0.8.x to v0.9.0

1. The binary name changed from `rtltcp` to `rtltcp2026` in v0.8.0. Update your service files and scripts.
2. `--port` is now aliased to `--master-port`. The short flag `-p` still works. Help output shows `--master-port`.
3. **New flags**: `--mode`, `--slave-port`, `--max-slaves`, `--upstream`, `--key`, `--key-file`.
4. v0.8.x invocations work unchanged: `rtltcp2026` still runs single-client serve mode on port 1234.
5. systemd socket activation only activates the master port. Add `--slave-port` to `ExecStart` for multi-client setups.
6. ChaCha20 (`chacha20` crate), `tokio` (sync feature), `rand`, and `hex` are new dependencies.
7. 170+ tests (up from 150+).

### From v0.3.x to v0.4.0 (and later)

1. `RtlTcpError` replaces `Box<dyn std::error::Error>`. Transparent for CLI users but affects library consumers.
2. Signal handling shuts down the stream on SIGINT/SIGTERM.
3. Unknown commands log with a running counter.

Command-line invocations from v0.3.x work without changes.

### From v0.2.x to v0.3.0

1. Default bind address changed from `[::]` to `127.0.0.1`. Add `--address 0.0.0.0` or `--address [::]` for network access.
2. Protocol commands are validated. Out-of-range values are rejected silently.
3. Rate limiting allows 1 command per 50ms minimum. Rapid sequences may be silently dropped. (Since v0.11.0, commands are delayed instead of dropped.)
4. Read/write timeouts default to 30 seconds. Increase with `--read-timeout` and `--write-timeout` if needed.

### From v0.1.x to v0.2.x

1. Multiple panic-causing bugs fixed. Existing configurations work identically.
2. Improved SIGINT/SIGTERM handling for clean shutdown.
3. Command 0x03 now correctly disables AGC when setting manual gain mode (previously backwards).

## Building

```bash
cargo build
cargo build --release
cargo test --all-features
RUST_LOG=debug cargo run --bin rtltcp-next -- --port 1234
RUST_LOG=info cargo run --bin rtltcp-next -- --port 1234
```

## System Requirements

- RTL2832-based DVB-T receiver (RTL-SDR)
- Linux with libusb 1.0+
- Rust 1.75+ (for building from source)

## License

Licensed under either of

 * Apache License, Version 2.0
   ([LICENSE-APACHE](LICENSE-APACHE) or http://www.apache.org/licenses/LICENSE-2.0)
 * MIT license
   ([LICENSE-MIT](LICENSE-MIT) or http://opensource.org/licenses/MIT)

at your option.

## Contributing

Contributions welcome. See [CONTRIBUTING.md](CONTRIBUTING.md) for guidelines.
