//! Small synchronous, bounded WebSocket client (RFC 6455).
//!
//! Only what Home Assistant's API needs: a text request/answer over one socket, with ping/pong and close
//! handled. `ws://` uses a `TcpStream` with socket timeouts; `wss://` tunnels through the external
//! `openssl s_client` binary (stdin/stdout pipes, no shell), killed cleanly on drop. Every operation has a
//! global deadline and every message is capped at [`MAX_MESSAGE_BYTES`], so no read is ever unbounded.
use std::io::{self, ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Largest text message (in bytes, after reassembly) accepted or sent.
pub const MAX_MESSAGE_BYTES: usize = 256 * 1024;
/// Largest HTTP handshake answer accepted.
const MAX_HANDSHAKE_HEADER: usize = 16 * 1024;
/// RFC 6455 fixed GUID, concatenated with the client key to compute `Sec-WebSocket-Accept`.
const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

/// A byte stream the WebSocket layer talks through. `Read + Write`, plus the ability to bound every wait.
trait Transport: Read + Write {
    /// Bound the next read/write to `timeout` (never zero).
    fn set_timeout(&mut self, timeout: Duration);
}

/// `ws://`: the socket itself carries the timeouts.
struct TcpTransport(TcpStream);

impl Read for TcpTransport {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

impl Write for TcpTransport {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl Transport for TcpTransport {
    fn set_timeout(&mut self, timeout: Duration) {
        let _ = self.0.set_read_timeout(Some(timeout));
        let _ = self.0.set_write_timeout(Some(timeout));
    }
}

/// `wss://`: `openssl s_client` owns the TLS socket. Its stdout is pumped by a thread into a small
/// bounded channel so reads can time out; the child is killed and reaped on drop.
struct PipeTransport {
    child: Child,
    stdin: ChildStdin,
    rx: Option<Receiver<Vec<u8>>>,
    pending: Vec<u8>,
    pending_pos: usize,
    join: Option<JoinHandle<()>>,
    timeout: Duration,
}

impl PipeTransport {
    fn new(child: Child, stdin: ChildStdin, mut stdout: ChildStdout) -> Self {
        // Small bounded channel: the pump blocks when full, so a flooding server cannot grow memory.
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(8);
        let join = thread::spawn(move || {
            let mut chunk = [0u8; 8192];
            loop {
                match stdout.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        if tx.send(chunk[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        });
        Self { child, stdin, rx: Some(rx), pending: Vec::new(), pending_pos: 0, join: Some(join), timeout: Duration::from_secs(1) }
    }
}

impl Read for PipeTransport {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        while self.pending_pos >= self.pending.len() {
            let Some(rx) = &self.rx else {
                return Ok(0);
            };
            match rx.recv_timeout(self.timeout) {
                Ok(chunk) => {
                    self.pending = chunk;
                    self.pending_pos = 0;
                }
                Err(RecvTimeoutError::Timeout) => {
                    return Err(io::Error::new(ErrorKind::TimedOut, "openssl read timeout"));
                }
                Err(RecvTimeoutError::Disconnected) => return Ok(0),
            }
        }
        let n = (self.pending.len() - self.pending_pos).min(out.len());
        out[..n].copy_from_slice(&self.pending[self.pending_pos..self.pending_pos + n]);
        self.pending_pos += n;
        Ok(n)
    }
}

impl Write for PipeTransport {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.stdin.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stdin.flush()
    }
}

impl Transport for PipeTransport {
    fn set_timeout(&mut self, timeout: Duration) {
        self.timeout = timeout;
    }
}

impl Drop for PipeTransport {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        // Drop the receiver first so a pump blocked on `send` wakes up, then join the reader thread.
        self.rx = None;
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

/// A connected WebSocket client. One message in flight at a time, synchronous.
pub struct WsClient {
    transport: Box<dyn Transport>,
    buf: Vec<u8>,
    pos: usize,
    timeout: Duration,
    closed: bool,
}

impl std::fmt::Debug for WsClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WsClient").field("timeout", &self.timeout).field("closed", &self.closed).finish_non_exhaustive()
    }
}

/// Parsed `ws://` / `wss://` target.
struct Target {
    secure: bool,
    host: String,
    port: u16,
    path: String,
    host_header: String,
}

impl Target {
    fn connect_addr(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

fn remaining(deadline: Instant) -> Result<Duration, String> {
    match deadline.checked_duration_since(Instant::now()) {
        Some(d) if !d.is_zero() => Ok(d),
        _ => Err("timeout".to_string()),
    }
}

fn deadline_after(timeout: Duration) -> Result<Instant, String> {
    if timeout.is_zero() {
        return Err("timeout".to_string());
    }
    Instant::now().checked_add(timeout).ok_or_else(|| "timeout".to_string())
}

/// Parse a `ws://` or `wss://` URL into host, port and path. Rejects control characters (header injection).
fn parse_url(url: &str) -> Result<Target, String> {
    let url = url.trim();
    let (rest, secure) = if let Some(r) = url.strip_prefix("ws://") {
        (r, false)
    } else if let Some(r) = url.strip_prefix("wss://") {
        (r, true)
    } else {
        return Err("url must start with ws:// or wss://".to_string());
    };
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if path.bytes().any(|b| b < 0x20 || b == 0x7f || b == b' ') {
        return Err("invalid character in url path".to_string());
    }
    if authority.is_empty() {
        return Err("missing host".to_string());
    }
    let (host, port) = if let Some(stripped) = authority.strip_prefix('[') {
        let end = stripped.find(']').ok_or_else(|| "bad IPv6 host".to_string())?;
        let host = &stripped[..end];
        let tail = &stripped[end + 1..];
        let port = match tail.strip_prefix(':') {
            Some(p) => p.parse::<u16>().map_err(|_| "bad port".to_string())?,
            None if tail.is_empty() => default_port(secure),
            None => return Err("bad authority".to_string()),
        };
        (host.to_string(), port)
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), p.parse::<u16>().map_err(|_| "bad port".to_string())?),
            None => (authority.to_string(), default_port(secure)),
        }
    };
    if host.is_empty() || host.bytes().any(|b| b <= 0x20 || b == 0x7f || b == b'/' || b == b'@') {
        return Err("bad host".to_string());
    }
    let default_port = default_port(secure);
    let host_header = if port == default_port {
        if host.contains(':') {
            format!("[{host}]")
        } else {
            host.clone()
        }
    } else if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    Ok(Target { secure, host, port, path: path.to_string(), host_header })
}

fn default_port(secure: bool) -> u16 {
    if secure {
        443
    } else {
        80
    }
}

/// Open the byte stream: a timed TCP connection for `ws://`, an `openssl s_client` child for `wss://`.
fn open_transport(target: &Target, insecure: bool, deadline: Instant) -> Result<Box<dyn Transport>, String> {
    if !target.secure {
        let addrs = (target.host.as_str(), target.port).to_socket_addrs().map_err(|e| format!("resolve {}: {e}", target.host))?;
        let mut last = format!("resolve {}: no address", target.host);
        for addr in addrs {
            let rem = remaining(deadline)?;
            match TcpStream::connect_timeout(&addr, rem) {
                Ok(stream) => {
                    let _ = stream.set_nodelay(true);
                    return Ok(Box::new(TcpTransport(stream)));
                }
                Err(e) => last = format!("connect {}: {e}", target.host),
            }
        }
        Err(last)
    } else {
        let mut cmd = Command::new("openssl");
        cmd.arg("s_client").arg("-quiet").args(["-connect", &target.connect_addr()]).args(["-servername", &target.host]);
        if !insecure {
            cmd.arg("-verify_return_error");
        }
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        let mut child = cmd.spawn().map_err(|e| format!("openssl: {e}"))?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.kill();
            let _ = child.wait();
            return Err("openssl: pipes unavailable".to_string());
        };
        Ok(Box::new(PipeTransport::new(child, stdin, stdout)))
    }
}

fn random_bytes(out: &mut [u8]) -> Result<(), String> {
    let mut file = std::fs::File::open("/dev/urandom").map_err(|e| format!("/dev/urandom: {e}"))?;
    file.read_exact(out).map_err(|e| format!("/dev/urandom: {e}"))
}

/// Base64 (RFC 4648 alphabet, with padding) of a byte slice. Kept here: no dependency for 24 characters.
pub(crate) fn base64_encode(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 { u32::from(chunk[1]) } else { 0 };
        let b2 = if chunk.len() > 2 { u32::from(chunk[2]) } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[((n >> 18) & 63) as usize] as char);
        out.push(ALPHABET[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// SHA-1 (FIPS 180-4) of a byte slice.
pub(crate) fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for block in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for (i, word) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

/// `Sec-WebSocket-Accept` for a client key: base64(SHA-1(key + GUID)).
pub(crate) fn ws_accept(key: &str) -> String {
    let mut input = Vec::with_capacity(key.len() + WS_GUID.len());
    input.extend_from_slice(key.as_bytes());
    input.extend_from_slice(WS_GUID.as_bytes());
    base64_encode(&sha1(&input))
}

fn encode_frame(fin: bool, opcode: u8, payload: &[u8], mask: Option<[u8; 4]>) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 14);
    out.push((if fin { 0x80 } else { 0 }) | (opcode & 0x0F));
    let mask_bit = if mask.is_some() { 0x80 } else { 0 };
    let len = payload.len();
    if len < 126 {
        out.push(mask_bit | len as u8);
    } else if len <= 0xFFFF {
        out.push(mask_bit | 126);
        out.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        out.push(mask_bit | 127);
        out.extend_from_slice(&(len as u64).to_be_bytes());
    }
    match mask {
        Some(key) => {
            out.extend_from_slice(&key);
            out.extend(payload.iter().enumerate().map(|(i, b)| b ^ key[i % 4]));
        }
        None => out.extend_from_slice(payload),
    }
    out
}

struct Frame {
    fin: bool,
    opcode: u8,
    payload: Vec<u8>,
}

impl WsClient {
    /// Connect and perform the HTTP Upgrade handshake. `timeout` bounds the whole operation (name
    /// resolution, connect, handshake) and each later `send_text` / `recv_text` call.
    pub fn connect(url: &str, insecure: bool, timeout: Duration) -> Result<WsClient, String> {
        let deadline = deadline_after(timeout)?;
        let target = parse_url(url)?;
        let mut key_bytes = [0u8; 16];
        random_bytes(&mut key_bytes)?;
        let key = base64_encode(&key_bytes);
        let transport = open_transport(&target, insecure, deadline)?;
        let mut client = WsClient { transport, buf: Vec::new(), pos: 0, timeout, closed: false };
        client.handshake(&target, &key, deadline)?;
        Ok(client)
    }

    /// Change the per-operation timeout used by later calls.
    pub fn set_timeout(&mut self, timeout: Duration) {
        self.timeout = timeout;
    }

    /// Send one masked text frame.
    pub fn send_text(&mut self, text: &str) -> Result<(), String> {
        if self.closed {
            return Err("connection closed".to_string());
        }
        if text.len() > MAX_MESSAGE_BYTES {
            return Err("message too large".to_string());
        }
        let deadline = deadline_after(self.timeout)?;
        let result = self.send_frame(true, 0x1, text.as_bytes(), deadline);
        if result.is_err() {
            self.closed = true;
        }
        result
    }

    /// Read the next text message, reassembling fragments and answering pings with pongs on the way.
    pub fn recv_text(&mut self) -> Result<String, String> {
        if self.closed {
            return Err("connection closed".to_string());
        }
        let deadline = deadline_after(self.timeout)?;
        let mut fragments: Option<Vec<u8>> = None;
        loop {
            let frame = match self.read_frame(deadline) {
                Ok(f) => f,
                Err(e) => {
                    self.closed = true;
                    return Err(e);
                }
            };
            match frame.opcode {
                0x9 => {
                    // Ping: answer with a pong carrying the same payload.
                    if let Err(e) = self.send_frame(true, 0xA, &frame.payload, deadline) {
                        self.closed = true;
                        return Err(e);
                    }
                }
                0xA => {}
                0x8 => {
                    // Close: echo the status code when present, then refuse further reads.
                    let reply: &[u8] = if frame.payload.len() >= 2 { &frame.payload[..2] } else { &[] };
                    let _ = self.send_frame(true, 0x8, reply, deadline);
                    self.closed = true;
                    return Err("connection closed by server".to_string());
                }
                0x1 => {
                    if fragments.is_some() {
                        self.closed = true;
                        return Err("protocol error: new text frame inside a fragmented message".to_string());
                    }
                    if frame.fin {
                        match String::from_utf8(frame.payload) {
                            Ok(text) => return Ok(text),
                            Err(_) => {
                                self.closed = true;
                                return Err("invalid UTF-8 in text message".to_string());
                            }
                        }
                    }
                    fragments = Some(frame.payload);
                }
                0x0 => {
                    let Some(data) = fragments.as_mut() else {
                        self.closed = true;
                        return Err("protocol error: unexpected continuation frame".to_string());
                    };
                    if data.len() > MAX_MESSAGE_BYTES - frame.payload.len() {
                        self.closed = true;
                        return Err("message too large".to_string());
                    }
                    data.extend_from_slice(&frame.payload);
                    if frame.fin {
                        let full = fragments.take().unwrap_or_default();
                        match String::from_utf8(full) {
                            Ok(text) => return Ok(text),
                            Err(_) => {
                                self.closed = true;
                                return Err("invalid UTF-8 in text message".to_string());
                            }
                        }
                    }
                }
                0x2 => {
                    self.closed = true;
                    return Err("protocol error: binary frames are not supported".to_string());
                }
                _ => {
                    self.closed = true;
                    return Err("protocol error: unknown opcode".to_string());
                }
            }
        }
    }

    /// Send a close frame (status 1000) when still open and release the transport (killing `openssl`).
    pub fn close(mut self) {
        if !self.closed {
            self.closed = true;
            if let Ok(deadline) = deadline_after(self.timeout) {
                let _ = self.send_frame(true, 0x8, &[0x03, 0xE8], deadline);
            }
        }
    }

    fn handshake(&mut self, target: &Target, key: &str, deadline: Instant) -> Result<(), String> {
        let request = format!(
            "GET {} HTTP/1.1\r\nHost: {}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {}\r\nSec-WebSocket-Version: 13\r\n\r\n",
            target.path, target.host_header, key
        );
        self.write_raw(request.as_bytes(), deadline).map_err(|e| format!("handshake: {e}"))?;
        let mut head = Vec::with_capacity(256);
        loop {
            let byte = self.take_bytes(1, deadline).map_err(|e| format!("handshake: {e}"))?;
            head.push(byte[0]);
            if head.ends_with(b"\r\n\r\n") {
                break;
            }
            if head.len() > MAX_HANDSHAKE_HEADER {
                return Err("handshake: header too large".to_string());
            }
        }
        let text = String::from_utf8_lossy(&head);
        let mut lines = text.split("\r\n");
        let status = lines.next().unwrap_or("");
        let mut parts = status.split_whitespace();
        let version = parts.next().unwrap_or("");
        let code = parts.next().unwrap_or("");
        if !version.starts_with("HTTP/") || code != "101" {
            let shown = if code.is_empty() { "?" } else { code };
            return Err(format!("handshake: unexpected status {shown}"));
        }
        let mut accept: Option<String> = None;
        let mut upgrade_bad = false;
        for line in lines {
            if line.is_empty() {
                break;
            }
            let Some((name, value)) = line.split_once(':') else { continue };
            let name = name.trim();
            let value = value.trim();
            if name.eq_ignore_ascii_case("sec-websocket-accept") {
                accept = Some(value.to_string());
            } else if name.eq_ignore_ascii_case("upgrade") && !value.eq_ignore_ascii_case("websocket") {
                upgrade_bad = true;
            }
        }
        if upgrade_bad {
            return Err("handshake: server did not upgrade to websocket".to_string());
        }
        match accept {
            Some(value) if value == ws_accept(key) => Ok(()),
            _ => Err("handshake: bad Sec-WebSocket-Accept".to_string()),
        }
    }

    fn send_frame(&mut self, fin: bool, opcode: u8, payload: &[u8], deadline: Instant) -> Result<(), String> {
        let mut mask = [0u8; 4];
        random_bytes(&mut mask)?;
        let frame = encode_frame(fin, opcode, payload, Some(mask));
        self.write_raw(&frame, deadline)
    }

    fn write_raw(&mut self, bytes: &[u8], deadline: Instant) -> Result<(), String> {
        let mut off = 0;
        while off < bytes.len() {
            let rem = remaining(deadline)?;
            self.transport.set_timeout(rem);
            match self.transport.write(&bytes[off..]) {
                Ok(0) => return Err("write: no progress".to_string()),
                Ok(n) => off += n,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => return Err("timeout".to_string()),
                Err(e) => return Err(format!("write: {e}")),
            }
        }
        self.transport.set_timeout(remaining(deadline)?);
        self.transport.flush().map_err(|e| format!("write: {e}"))
    }

    fn fill(&mut self, deadline: Instant) -> Result<(), String> {
        if self.pos == self.buf.len() {
            self.buf.clear();
            self.pos = 0;
        } else if self.pos > 4096 {
            self.buf.drain(..self.pos);
            self.pos = 0;
        }
        let mut chunk = [0u8; 4096];
        loop {
            let rem = remaining(deadline)?;
            self.transport.set_timeout(rem);
            match self.transport.read(&mut chunk) {
                Ok(0) => return Err("connection closed".to_string()),
                Ok(n) => {
                    self.buf.extend_from_slice(&chunk[..n]);
                    return Ok(());
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => return Err("timeout".to_string()),
                Err(e) => return Err(format!("read: {e}")),
            }
        }
    }

    /// Take exactly `n` bytes from the buffer, filling from the transport as needed. `n` is always
    /// bounded by the caller (frame payloads are capped at [`MAX_MESSAGE_BYTES`]).
    fn take_bytes(&mut self, n: usize, deadline: Instant) -> Result<Vec<u8>, String> {
        let mut out = Vec::with_capacity(n);
        while out.len() < n {
            if self.pos >= self.buf.len() {
                self.fill(deadline)?;
            }
            let avail = self.buf.len() - self.pos;
            let take = avail.min(n - out.len());
            out.extend_from_slice(&self.buf[self.pos..self.pos + take]);
            self.pos += take;
        }
        if self.pos == self.buf.len() {
            self.buf.clear();
            self.pos = 0;
        }
        Ok(out)
    }

    fn read_frame(&mut self, deadline: Instant) -> Result<Frame, String> {
        let head = self.take_bytes(2, deadline)?;
        let b0 = head[0];
        let b1 = head[1];
        if b0 & 0x70 != 0 {
            return Err("protocol error: reserved bits set".to_string());
        }
        let fin = b0 & 0x80 != 0;
        let opcode = b0 & 0x0F;
        if b1 & 0x80 != 0 {
            return Err("protocol error: masked frame from server".to_string());
        }
        let len: usize = match b1 & 0x7F {
            126 => {
                let ext = self.take_bytes(2, deadline)?;
                usize::from(u16::from_be_bytes([ext[0], ext[1]]))
            }
            127 => {
                let ext = self.take_bytes(8, deadline)?;
                let value = u64::from_be_bytes([ext[0], ext[1], ext[2], ext[3], ext[4], ext[5], ext[6], ext[7]]);
                if value > MAX_MESSAGE_BYTES as u64 {
                    return Err("message too large".to_string());
                }
                value as usize
            }
            short => usize::from(short),
        };
        if opcode & 0x8 != 0 && (!fin || len > 125) {
            return Err("protocol error: bad control frame".to_string());
        }
        if len > MAX_MESSAGE_BYTES {
            return Err("message too large".to_string());
        }
        let payload = if len == 0 { Vec::new() } else { self.take_bytes(len, deadline)? };
        Ok(Frame { fin, opcode, payload })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{SocketAddr, TcpListener};

    fn spawn<F: FnOnce(TcpStream) + Send + 'static>(handler: F) -> (SocketAddr, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("local addr");
        let handle = thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            handler(stream);
        });
        (addr, handle)
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn read_request_head(stream: &mut TcpStream) -> String {
        let mut buf = Vec::new();
        let mut byte = [0u8; 1];
        while !buf.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).expect("read handshake");
            buf.push(byte[0]);
            assert!(buf.len() <= MAX_HANDSHAKE_HEADER, "client handshake too large");
        }
        String::from_utf8(buf).expect("utf8 handshake")
    }

    fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
        head.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            if key.trim().eq_ignore_ascii_case(name) {
                Some(value.trim())
            } else {
                None
            }
        })
    }

    /// Reads the client's HTTP Upgrade and answers 101 with the RFC-computed accept.
    fn accept_upgrade(stream: &mut TcpStream) -> String {
        let head = read_request_head(stream);
        let key = header(&head, "sec-websocket-key").expect("Sec-WebSocket-Key").to_string();
        let accept = ws_accept(&key);
        let response = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
        );
        stream.write_all(response.as_bytes()).expect("write handshake");
        head
    }

    /// Reads one client frame: (fin, masked, opcode, unmasked payload).
    fn read_client_frame(stream: &mut TcpStream) -> (bool, bool, u8, Vec<u8>) {
        let mut first = [0u8; 2];
        stream.read_exact(&mut first).expect("frame head");
        let fin = first[0] & 0x80 != 0;
        let opcode = first[0] & 0x0F;
        let masked = first[1] & 0x80 != 0;
        let len = match first[1] & 0x7F {
            126 => {
                let mut b = [0u8; 2];
                stream.read_exact(&mut b).expect("extended length");
                usize::from(u16::from_be_bytes(b))
            }
            127 => {
                let mut b = [0u8; 8];
                stream.read_exact(&mut b).expect("extended length");
                u64::from_be_bytes(b) as usize
            }
            short => usize::from(short),
        };
        let mut mask = [0u8; 4];
        if masked {
            stream.read_exact(&mut mask).expect("mask key");
        }
        let mut payload = vec![0u8; len];
        stream.read_exact(&mut payload).expect("frame payload");
        if masked {
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= mask[i % 4];
            }
        }
        (fin, masked, opcode, payload)
    }

    /// An unmasked (server-side) frame.
    fn server_frame(fin: bool, opcode: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.push((if fin { 0x80 } else { 0 }) | opcode);
        if payload.len() < 126 {
            out.push(payload.len() as u8);
        } else if payload.len() <= 0xFFFF {
            out.push(126);
            out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        } else {
            out.push(127);
            out.extend_from_slice(&(payload.len() as u64).to_be_bytes());
        }
        out.extend_from_slice(payload);
        out
    }

    fn ws_url(addr: SocketAddr, path: &str) -> String {
        format!("ws://{addr}{path}")
    }

    #[test]
    fn rfc6455_accept_and_primitive_vectors() {
        // RFC 6455 section 1.3.
        assert_eq!(ws_accept("dGhlIHNhbXBsZSBub25jZQ=="), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
        // FIPS 180-4 / RFC 3174 SHA-1 vectors, including a two-block message.
        assert_eq!(hex(&sha1(b"")), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(hex(&sha1(b"abc")), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(hex(&sha1(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq")), "84983e441c3bd26ebaae4aa1f95129e5e54670f1");
        // RFC 4648 base64 vectors.
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foob"), "Zm9vYg==");
        assert_eq!(base64_encode(b"fooba"), "Zm9vYmE=");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn handshake_send_masked_and_receive_unmasked() {
        let (addr, server) = spawn(|mut stream| {
            let head = accept_upgrade(&mut stream);
            assert!(head.starts_with("GET /api/websocket HTTP/1.1\r\n"), "{head}");
            let local = stream.local_addr().expect("local addr");
            assert_eq!(header(&head, "Host"), Some(format!("127.0.0.1:{}", local.port()).as_str()));
            assert_eq!(header(&head, "Upgrade"), Some("websocket"));
            assert_eq!(header(&head, "Sec-WebSocket-Version"), Some("13"));
            assert!(header(&head, "Connection").unwrap_or("").to_ascii_lowercase().contains("upgrade"));
            let key = header(&head, "Sec-WebSocket-Key").expect("key");
            assert_eq!(key.len(), 24, "16 random bytes in base64");
            assert!(key.ends_with("=="));

            let (fin, masked, opcode, payload) = read_client_frame(&mut stream);
            assert!(fin);
            assert!(masked, "client frames must be masked");
            assert_eq!(opcode, 0x1);
            assert_eq!(payload, b"hello server");
            stream.write_all(&server_frame(true, 0x1, b"hello client")).expect("send text");

            // A second message is still masked, with a fresh mask key.
            let (_, masked, opcode, payload) = read_client_frame(&mut stream);
            assert!(masked);
            assert_eq!(opcode, 0x1);
            assert_eq!(payload, b"second");

            let (_, masked, opcode, _) = read_client_frame(&mut stream);
            assert!(masked);
            assert_eq!(opcode, 0x8, "close frame on close()");
        });
        let mut ws = WsClient::connect(&ws_url(addr, "/api/websocket"), false, Duration::from_secs(2)).expect("connect");
        ws.send_text("hello server").expect("send");
        assert_eq!(ws.recv_text().expect("recv"), "hello client");
        ws.send_text("second").expect("send 2");
        ws.close();
        server.join().expect("server thread");
    }

    #[test]
    fn fragmented_text_with_ping_and_multibyte_split() {
        let (addr, server) = spawn(|mut stream| {
            accept_upgrade(&mut stream);
            // "héllo" split in the middle of the two-byte 'é' (0xC3 0xA9), with a ping and an unsolicited pong interleaved.
            stream.write_all(&server_frame(false, 0x1, b"h\xc3")).expect("fragment 1");
            stream.write_all(&server_frame(true, 0x9, b"beat")).expect("ping");
            stream.write_all(&server_frame(false, 0x0, b"\xa9l")).expect("fragment 2");
            stream.write_all(&server_frame(true, 0xA, b"pong")).expect("unsolicited pong");
            stream.write_all(&server_frame(true, 0x0, b"lo")).expect("fragment 3");

            let (fin, masked, opcode, payload) = read_client_frame(&mut stream);
            assert!(fin && masked, "pong must be a masked final control frame");
            assert_eq!(opcode, 0xA);
            assert_eq!(payload, b"beat", "pong echoes the ping payload");

            // Next message: an empty text frame is still a valid message.
            stream.write_all(&server_frame(true, 0x1, b"")).expect("empty text");
            let (_, masked, opcode, _) = read_client_frame(&mut stream);
            assert!(masked && opcode == 0x8);
        });
        let mut ws = WsClient::connect(&ws_url(addr, "/"), false, Duration::from_secs(2)).expect("connect");
        assert_eq!(ws.recv_text().expect("recv fragmented"), "héllo");
        assert_eq!(ws.recv_text().expect("recv empty"), "");
        ws.close();
        server.join().expect("server thread");
    }

    #[test]
    fn close_from_server_is_echoed_and_reported() {
        let (addr, server) = spawn(|mut stream| {
            accept_upgrade(&mut stream);
            stream.write_all(&server_frame(true, 0x8, &[0x03, 0xF1, b'b', b'y', b'e'])).expect("close");
            let (fin, masked, opcode, payload) = read_client_frame(&mut stream);
            assert!(fin && masked);
            assert_eq!(opcode, 0x8);
            assert_eq!(payload, &[0x03, 0xF1], "server's close code is echoed");
        });
        let mut ws = WsClient::connect(&ws_url(addr, "/api/websocket"), false, Duration::from_secs(2)).expect("connect");
        let err = ws.recv_text().expect_err("close is an error");
        assert!(err.contains("closed"), "{err}");
        // Once closed by the server, further calls fail at once without touching the socket.
        assert!(ws.recv_text().is_err());
        assert!(ws.send_text("x").is_err());
        ws.close();
        server.join().expect("server thread");
    }

    #[test]
    fn oversized_messages_are_refused_both_ways() {
        let (addr, server) = spawn(|mut stream| {
            accept_upgrade(&mut stream);
            // Only the 8-byte length is sent: the client must refuse from the header alone.
            let mut head = vec![0x81, 127];
            head.extend_from_slice(&((MAX_MESSAGE_BYTES as u64) + 1).to_be_bytes());
            stream.write_all(&head).expect("oversize header");
            // The connection stays open until the client drops it.
            let mut sink = [0u8; 64];
            while matches!(stream.read(&mut sink), Ok(n) if n > 0) {}
        });
        let mut ws = WsClient::connect(&ws_url(addr, "/api/websocket"), false, Duration::from_secs(2)).expect("connect");
        let big = "a".repeat(MAX_MESSAGE_BYTES + 1);
        assert_eq!(ws.send_text(&big).expect_err("too big"), "message too large");
        assert_eq!(ws.recv_text().expect_err("too big"), "message too large");
        ws.close();
        server.join().expect("server thread");
    }

    #[test]
    fn fragmented_message_cannot_exceed_the_cap() {
        let (addr, server) = spawn(|mut stream| {
            accept_upgrade(&mut stream);
            let piece = vec![b'x'; 64 * 1024];
            stream.write_all(&server_frame(false, 0x1, &piece)).expect("fragment 1");
            stream.write_all(&server_frame(false, 0x0, &piece)).expect("fragment 2");
            stream.write_all(&server_frame(false, 0x0, &piece)).expect("fragment 3");
            stream.write_all(&server_frame(false, 0x0, &piece)).expect("fragment 4");
            stream.write_all(&server_frame(true, 0x0, &piece)).expect("fragment 5");
            let mut sink = [0u8; 64];
            while matches!(stream.read(&mut sink), Ok(n) if n > 0) {}
        });
        let mut ws = WsClient::connect(&ws_url(addr, "/api/websocket"), false, Duration::from_secs(2)).expect("connect");
        // 4 x 64 KiB = 256 KiB exactly is fine, the 5th fragment overflows.
        assert_eq!(ws.recv_text().expect_err("too big"), "message too large");
        ws.close();
        server.join().expect("server thread");
    }

    #[test]
    fn exact_maximum_message_is_accepted() {
        let payload = "é".repeat(MAX_MESSAGE_BYTES / 2); // 2 bytes each
        assert_eq!(payload.len(), MAX_MESSAGE_BYTES);
        let echo = payload.clone();
        let (addr, server) = spawn(move |mut stream| {
            accept_upgrade(&mut stream);
            stream.write_all(&server_frame(true, 0x1, echo.as_bytes())).expect("max text");
            // Client's own max-size send: read it back and check length.
            let (fin, masked, opcode, got) = read_client_frame(&mut stream);
            assert!(fin && masked && opcode == 0x1);
            assert_eq!(got.len(), MAX_MESSAGE_BYTES);
            let (_, _, opcode, _) = read_client_frame(&mut stream);
            assert_eq!(opcode, 0x8);
        });
        let mut ws = WsClient::connect(&ws_url(addr, "/api/websocket"), false, Duration::from_secs(5)).expect("connect");
        assert_eq!(ws.recv_text().expect("recv max"), payload);
        ws.send_text(&payload).expect("send max");
        ws.close();
        server.join().expect("server thread");
    }

    #[test]
    fn silent_server_times_out() {
        let (addr, server) = spawn(|mut stream| {
            accept_upgrade(&mut stream);
            // Send a partial frame header, then stay silent longer than the client's timeout.
            stream.write_all(&[0x81, 0x05, b'a']).expect("partial frame");
            thread::sleep(Duration::from_millis(700));
        });
        let started = Instant::now();
        let mut ws = WsClient::connect(&ws_url(addr, "/api/websocket"), false, Duration::from_millis(150)).expect("connect");
        assert_eq!(ws.recv_text().expect_err("stalled"), "timeout");
        let elapsed = started.elapsed();
        assert!(elapsed >= Duration::from_millis(120), "waited for the deadline: {elapsed:?}");
        assert!(elapsed < Duration::from_millis(650), "did not wait for the server: {elapsed:?}");
        ws.close();
        server.join().expect("server thread");
    }

    #[test]
    fn handshake_timeout_is_bounded() {
        let (addr, server) = spawn(|mut stream| {
            // Read the request but never answer the upgrade.
            let _ = read_request_head(&mut stream);
            thread::sleep(Duration::from_millis(600));
        });
        let started = Instant::now();
        let err = WsClient::connect(&ws_url(addr, "/api/websocket"), false, Duration::from_millis(120)).expect_err("handshake stalls");
        assert!(err.contains("timeout"), "{err}");
        assert!(started.elapsed() < Duration::from_millis(550));
        server.join().expect("server thread");
    }

    #[test]
    fn protocol_violations_are_reported() {
        // Masked frame from the server is forbidden by RFC 6455 section 5.1.
        let (addr, server) = spawn(|mut stream| {
            accept_upgrade(&mut stream);
            let masked = encode_frame(true, 0x1, b"spoof", Some([1, 2, 3, 4]));
            stream.write_all(&masked).expect("masked frame");
            let mut sink = [0u8; 64];
            while matches!(stream.read(&mut sink), Ok(n) if n > 0) {}
        });
        let mut ws = WsClient::connect(&ws_url(addr, "/"), false, Duration::from_secs(2)).expect("connect");
        let err = ws.recv_text().expect_err("masked server frame");
        assert!(err.contains("masked"), "{err}");
        ws.close();
        server.join().expect("server thread");

        // Wrong Sec-WebSocket-Accept: the handshake must fail.
        let (addr, server) = spawn(|mut stream| {
            let _ = read_request_head(&mut stream);
            let response = "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: AAAAAAAAAAAAAAAAAAAAAAAAAAA=\r\n\r\n";
            stream.write_all(response.as_bytes()).expect("bad accept");
        });
        let err = WsClient::connect(&ws_url(addr, "/"), false, Duration::from_secs(2)).expect_err("bad accept");
        assert!(err.contains("Sec-WebSocket-Accept"), "{err}");
        server.join().expect("server thread");

        // Non-101 answer.
        let (addr, server) = spawn(|mut stream| {
            let _ = read_request_head(&mut stream);
            stream.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n").expect("403");
        });
        let err = WsClient::connect(&ws_url(addr, "/"), false, Duration::from_secs(2)).expect_err("403");
        assert!(err.contains("403"), "{err}");
        server.join().expect("server thread");
    }

    #[test]
    fn bad_urls_and_zero_timeout_fail_cleanly() {
        for url in ["http://127.0.0.1:1/", "ws://", "ws://host:notaport/", "ws://host:99999/", "ws://ho st/", "ws://h/\r\nX: y"] {
            assert!(parse_url(url).is_err(), "{url:?} should be refused");
        }
        let target = parse_url("wss://example.test/x?y=1").expect("wss url");
        assert!(target.secure);
        assert_eq!((target.host.as_str(), target.port), ("example.test", 443));
        assert_eq!(target.path, "/x?y=1");
        assert_eq!(target.host_header, "example.test");
        assert!(WsClient::connect("ws://127.0.0.1:1/", false, Duration::ZERO).is_err());
    }
}
