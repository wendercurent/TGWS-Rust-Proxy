use crate::config::*;
use crate::crypto::xor_mask_in_place;
use base64::Engine;
use byteorder::{BigEndian, ByteOrder};
use rand::RngCore;
use rustls::{ClientConfig, RootCertStore};
use rustls_pki_types::ServerName;
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;

// ---------------------------------------------------------------------------
// WS opcodes — proxy/raw_websocket.py
// ---------------------------------------------------------------------------

pub const OP_CONT: u8 = 0x0;
pub const OP_TEXT: u8 = 0x1;
pub const OP_BINARY: u8 = 0x2;
pub const OP_CLOSE: u8 = 0x8;
pub const OP_PING: u8 = 0x9;
pub const OP_PONG: u8 = 0xA;

pub const MAX_MESSAGE_LEN: u64 = 16 * 1024 * 1024;
const MAX_FRAME_PAYLOAD: u64 = 16 * 1024 * 1024;

// ---------------------------------------------------------------------------
// TLS: Mozilla CA roots plus hostname verification against the SNI.
// Fronting uses the same verifier; its SNI is the front name, so that
// certificate must match. Plaintext WS/80 is never an implicit fallback.
// ---------------------------------------------------------------------------

use once_cell::sync::Lazy;

fn verified_tls_config() -> ClientConfig {
    let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let mut cfg = ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    cfg.resumption = rustls::client::Resumption::in_memory_sessions(100);
    cfg
}

static TLS_CONFIG: Lazy<Arc<ClientConfig>> = Lazy::new(|| Arc::new(verified_tls_config()));

#[cfg(test)]
static TLS_CONFIG_12: Lazy<Arc<ClientConfig>> = Lazy::new(|| {
    let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    Arc::new(
        ClientConfig::builder_with_protocol_versions(&[&rustls::version::TLS12])
            .with_root_certificates(roots)
            .with_no_client_auth(),
    )
});

#[derive(Clone, Copy, Debug)]
pub(crate) enum WsDialProfile {
    Standard,
    Preconnect,
    CfTlsFallback,
    #[cfg(test)]
    SplitClientHello,
    #[cfg(test)]
    Tls12,
}

// Same verifier and session cache as direct WSS. Fronting still checks the
// certificate against its own SNI.
static TLS_CONFIG_FRONTING: Lazy<Arc<ClientConfig>> = Lazy::new(|| TLS_CONFIG.clone());

const CF_FULL_SNI_TIMEOUT_COOLDOWN: Duration = Duration::from_secs(60);
const MAX_CF_FULL_SNI_TIMEOUTS: usize = 64;

struct CfFullSniTimeout {
    network: u64,
    zone: String,
    peer: SocketAddr,
    until: Instant,
}

static CF_FULL_SNI_TIMEOUTS: parking_lot::Mutex<VecDeque<CfFullSniTimeout>> =
    parking_lot::const_mutex(VecDeque::new());

static CF_FULL_SNI_IN_FLIGHT: Lazy<parking_lot::Mutex<HashSet<(u64, String, SocketAddr)>>> =
    Lazy::new(Default::default);

struct CfFullSniFlightGuard {
    key: (u64, String, SocketAddr),
}

impl Drop for CfFullSniFlightGuard {
    fn drop(&mut self) {
        CF_FULL_SNI_IN_FLIGHT.lock().remove(&self.key);
    }
}

/// Atomically checks recent timeout cooldown and in-flight retry deduplication
/// for `(network, base_zone, peer)`. Returns `Some(guard)` iff this task should
/// execute the bounded full-SNI retry after a base-SNI timeout.
fn try_begin_cf_full_sni_timeout_retry(
    network: u64,
    zone: &str,
    peer: SocketAddr,
) -> Option<CfFullSniFlightGuard> {
    let now = Instant::now();
    {
        let timeouts = CF_FULL_SNI_TIMEOUTS.lock();
        if timeouts.iter().any(|entry| {
            entry.network == network
                && entry.peer == peer
                && entry.until > now
                && entry.zone.eq_ignore_ascii_case(zone)
        }) {
            return None;
        }
    }
    let key = (network, zone.to_ascii_lowercase(), peer);
    let mut in_flight = CF_FULL_SNI_IN_FLIGHT.lock();
    in_flight.retain(|(net, _, _)| *net == network);
    if !in_flight.insert(key.clone()) {
        return None;
    }
    Some(CfFullSniFlightGuard { key })
}

fn record_cf_full_sni_timeout(network: u64, zone: &str, peer: SocketAddr) {
    let mut timeouts = CF_FULL_SNI_TIMEOUTS.lock();
    if crate::trace::network() != network {
        return;
    }
    let now = Instant::now();
    timeouts.retain(|entry| {
        entry.network == network
            && entry.until > now
            && !(entry.peer == peer && entry.zone.eq_ignore_ascii_case(zone))
    });
    if timeouts.len() >= MAX_CF_FULL_SNI_TIMEOUTS {
        timeouts.pop_front();
    }
    timeouts.push_back(CfFullSniTimeout {
        network,
        zone: zone.to_ascii_lowercase(),
        peer,
        until: now + CF_FULL_SNI_TIMEOUT_COOLDOWN,
    });
}

#[cfg(test)]
pub(crate) static LOOPBACK_FIXTURE: parking_lot::Mutex<Option<(u16, Arc<ClientConfig>)>> =
    parking_lot::const_mutex(None);

#[cfg(test)]
pub(crate) static LOOPBACK_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

// ---------------------------------------------------------------------------
// WsHandshakeError
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct WsHandshakeError {
    pub status_code: i32,
    pub status_line: String,
    pub headers: HashMap<String, String>,
    pub location: String,
}

impl WsHandshakeError {
    pub fn is_redirect(&self) -> bool {
        matches!(self.status_code, 301 | 302 | 303 | 307 | 308)
    }
}

#[derive(Debug)]
pub enum WsError {
    Io(std::io::Error),
    Handshake(WsHandshakeError),
    Timeout,
    Dns(std::io::Error),
    Tcp(std::io::Error),
    Tls(std::io::Error),
    Upgrade(Box<WsError>),
    Busy,
    Canceled,
    NetworkChanged,
    Closed(Option<u16>),
    Other(String),
}

impl WsError {
    pub fn compact(&self) -> String {
        match self {
            WsError::Busy => "dial_busy".to_string(),
            WsError::Closed(code) => format!("ws_close {code:?}"),
            WsError::Canceled => "canceled".to_string(),
            WsError::NetworkChanged => "network_changed".to_string(),
            WsError::Timeout => "timeout".to_string(),
            WsError::Dns(error) => format!("dns {}", error.kind()),
            WsError::Handshake(h) => format!("http {}", h.status_code),
            WsError::Tcp(error) => format!("tcp {}", error.kind()),
            WsError::Tls(error) => format!("tls {error}"),
            WsError::Upgrade(error) => format!("ws_upgrade {}", error.compact()),
            WsError::Io(e) => {
                if e.kind() == std::io::ErrorKind::TimedOut
                    || e.kind() == std::io::ErrorKind::WouldBlock
                {
                    "timeout".to_string()
                } else {
                    e.to_string()
                }
            }
            WsError::Other(s) => s.clone(),
        }
    }
    pub fn handshake_status(&self) -> Option<i32> {
        if let WsError::Handshake(h) = self {
            Some(h.status_code)
        } else {
            None
        }
    }
    pub fn handshake(&self) -> Option<&WsHandshakeError> {
        if let WsError::Handshake(h) = self {
            Some(h)
        } else {
            None
        }
    }
}

pub fn is_http_status_error(err: &WsError, code: i32) -> bool {
    err.handshake_status() == Some(code)
}

impl From<std::io::Error> for WsError {
    fn from(e: std::io::Error) -> Self {
        WsError::Io(e)
    }
}

// ---------------------------------------------------------------------------
// RawWebSocket — порт proxy/raw_websocket.py
// Поддерживает TLS (443) и plain (80, disable_secure), SNI-fronting,
// фрагментацию (CONT/TEXT/BINARY reassembly), close reasons.
// ---------------------------------------------------------------------------

enum WsReader {
    Tls(BufReader<tokio::io::ReadHalf<TlsStream<TcpStream>>>),
    Plain(BufReader<tokio::io::ReadHalf<TcpStream>>),
}

enum WsWriter {
    Tls(tokio::io::WriteHalf<TlsStream<TcpStream>>),
    Plain(tokio::io::WriteHalf<TcpStream>),
}

pub struct RawWebSocket {
    reader: tokio::sync::Mutex<WsReader>,
    writer: tokio::sync::Mutex<WsWriter>,
    frag: tokio::sync::Mutex<Option<Vec<u8>>>,
    pub closed: AtomicBool,
    pub secure: bool,
    pub peer_domain: String,
    pub(crate) network: u64,
    pub(crate) peer: Option<std::net::SocketAddr>,
    #[cfg(test)]
    pub(crate) fail_next_send: AtomicBool,
}

impl RawWebSocket {
    fn new(reader: WsReader, writer: WsWriter, host: &str, secure: bool) -> Self {
        Self {
            reader: tokio::sync::Mutex::new(reader),
            writer: tokio::sync::Mutex::new(writer),
            frag: tokio::sync::Mutex::new(None),
            closed: AtomicBool::new(false),
            secure,
            peer_domain: host.to_owned(),
            network: crate::trace::network(),
            peer: None,
            #[cfg(test)]
            fail_next_send: AtomicBool::new(false),
        }
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }

    /// Совместимость: закрыт ли транспорт (аналог writer.transport.is_closing()).
    pub fn transport_closing(&self) -> bool {
        self.is_closed()
    }

    pub async fn send(&self, data: &[u8]) -> Result<(), WsError> {
        #[cfg(test)]
        if self.fail_next_send.swap(false, Ordering::SeqCst) {
            self.closed.store(true, Ordering::Relaxed);
            return Err(WsError::Io(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "injected pooled relay_init write failure",
            )));
        }
        if self.is_closed() {
            return Err(WsError::Other("WebSocket closed".to_string()));
        }
        let frame = build_frame(OP_BINARY, data, true);
        self.write_frame(&frame, WS_WRITE_TIMEOUT).await
    }

    pub async fn send_data(&self, data: &[u8]) -> Result<(), WsError> {
        if self.is_closed() {
            return Err(WsError::Other("WebSocket closed".to_string()));
        }
        let frame = build_frame(OP_BINARY, data, true);
        self.write_frame(&frame, WS_DATA_WRITE_TIMEOUT).await
    }

    pub async fn send_batch(&self, parts: &[Vec<u8>]) -> Result<(), WsError> {
        if self.is_closed() {
            return Err(WsError::Other("WebSocket closed".to_string()));
        }
        if parts.is_empty() {
            return Ok(());
        }
        self.write_with_timeout(WS_DATA_WRITE_TIMEOUT, async |writer| {
            for part in parts {
                let frame = build_frame(OP_BINARY, part, true);
                write_all_match(writer, &frame).await?;
            }
            flush_match(writer).await
        })
        .await
    }

    pub async fn send_ping(&self) -> Result<(), WsError> {
        if self.is_closed() {
            return Err(WsError::Other("WebSocket closed".to_string()));
        }
        let frame = build_frame(OP_PING, &[], true);
        self.write_frame(&frame, WS_CONTROL_TIMEOUT).await
    }

    pub async fn check_idle(&self) -> bool {
        if self.is_closed() {
            return false;
        }
        // Telegram kws*.web.telegram.org gateways close idle preconnected
        // sockets if the client sends OP_PING before the 64-byte MTProto
        // relay_init. Probe liveness passively without writing bytes on the
        // wire: EOF, RST, TLS alerts, or unsolicited pre-init frames (e.g.
        // OP_CLOSE) resolve fill_buf() immediately and evict the socket, while
        // a healthy idle socket (including after TLS 1.3 NewSessionTicket)
        // stays pending and passes checkout.
        let mut reader = self.reader.lock().await;
        let probe = tokio::time::timeout(Duration::from_millis(5), async {
            match &mut *reader {
                WsReader::Tls(r) => r.fill_buf().await.map(|_| ()),
                WsReader::Plain(r) => r.fill_buf().await.map(|_| ()),
            }
        })
        .await;
        match probe {
            Err(_) => true,
            Ok(_) => {
                self.closed.store(true, Ordering::Relaxed);
                false
            }
        }
    }

    async fn write_frame(&self, frame: &[u8], timeout: Duration) -> Result<(), WsError> {
        self.write_with_timeout(timeout, async |writer| {
            write_all_match(writer, frame).await?;
            flush_match(writer).await
        })
        .await
    }

    async fn write_with_timeout(
        &self,
        timeout: Duration,
        write: impl AsyncFnOnce(&mut WsWriter) -> std::io::Result<()>,
    ) -> Result<(), WsError> {
        let result = tokio::time::timeout(timeout, async {
            let mut writer = self.writer.lock().await;
            write(&mut writer).await
        })
        .await;
        match result {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => {
                self.closed.store(true, Ordering::Relaxed);
                Err(WsError::Io(error))
            }
            Err(_) => {
                self.closed.store(true, Ordering::Relaxed);
                Err(WsError::Timeout)
            }
        }
    }

    // Recv с реассемблированием фрагментов (как Go/Python Recv).
    pub async fn recv(&self) -> Result<Vec<u8>, WsError> {
        loop {
            if self.is_closed() {
                return Err(WsError::Io(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "EOF",
                )));
            }
            let (opcode, payload, fin) = match self.read_frame().await {
                Ok(v) => v,
                Err(e) => {
                    self.closed.store(true, Ordering::Relaxed);
                    return Err(e);
                }
            };
            match opcode {
                OP_CLOSE => {
                    self.closed.store(true, Ordering::Relaxed);
                    let (code, _) = parse_close(&payload);
                    crate::trace::event("ws_close", format_args!("opcode=8 code={code:?}"));
                    let mut close_payload = payload;
                    if close_payload.len() > 2 {
                        close_payload.truncate(2);
                    }
                    let reply = build_frame(OP_CLOSE, &close_payload, true);
                    let _ = self.write_frame(&reply, WS_CONTROL_TIMEOUT).await;
                    return Err(WsError::Closed(code));
                }
                OP_PING => {
                    let pong = build_frame(OP_PONG, &payload, true);
                    self.write_frame(&pong, WS_CONTROL_TIMEOUT).await?;
                    continue;
                }
                OP_PONG => continue,
                OP_CONT => {
                    let mut fragment = self.frag.lock().await;
                    let Some(message) = fragment.as_mut() else {
                        return Err(WsError::Other("unexpected WS continuation".into()));
                    };
                    if message.len() + payload.len() > MAX_MESSAGE_LEN as usize {
                        return Err(WsError::Other("WS message too large".into()));
                    }
                    message.extend_from_slice(&payload);
                    if fin {
                        return Ok(fragment.take().expect("fragment in progress"));
                    }
                }
                OP_BINARY => {
                    let mut fragment = self.frag.lock().await;
                    if fragment.is_some() {
                        return Err(WsError::Other(
                            "new WS message before final continuation".into(),
                        ));
                    }
                    if fin {
                        return Ok(payload);
                    }
                    *fragment = Some(payload);
                }
                _ => return Err(WsError::Other("unexpected WS opcode".into())),
            }
        }
    }

    pub async fn close(&self) {
        if self.closed.swap(true, Ordering::Relaxed) {
            return;
        }
        // Best-effort close frame + shutdown транспорта.
        let frame = build_frame(OP_CLOSE, &[], true);
        let _ = self.write_frame(&frame, WS_CONTROL_TIMEOUT).await;
        let _ = self
            .write_with_timeout(WS_CONTROL_TIMEOUT, async |writer| {
                shutdown_match(writer).await
            })
            .await;
    }

    async fn read_frame(&self) -> Result<(u8, Vec<u8>, bool), WsError> {
        let mut reader = self.reader.lock().await;
        let continuation = route_mode() != RouteMode::Manual && self.frag.lock().await.is_some();
        read_frame_match(&mut reader, continuation).await
    }
}

async fn write_all_match(writer: &mut WsWriter, frame: &[u8]) -> std::io::Result<()> {
    match writer {
        WsWriter::Tls(w) => w.write_all(frame).await,
        WsWriter::Plain(w) => w.write_all(frame).await,
    }
}

async fn flush_match(writer: &mut WsWriter) -> std::io::Result<()> {
    match writer {
        WsWriter::Tls(w) => w.flush().await,
        WsWriter::Plain(w) => w.flush().await,
    }
}

async fn shutdown_match(writer: &mut WsWriter) -> std::io::Result<()> {
    match writer {
        WsWriter::Tls(w) => w.shutdown().await,
        WsWriter::Plain(w) => w.shutdown().await,
    }
}

async fn read_frame_match(
    reader: &mut WsReader,
    continuation: bool,
) -> Result<(u8, Vec<u8>, bool), WsError> {
    match reader {
        WsReader::Tls(r) => read_frame_generic(r, continuation).await,
        WsReader::Plain(r) => read_frame_generic(r, continuation).await,
    }
}

/// Called only after a frame starts or a continuation becomes mandatory.
/// Time waiting for the client to consume a previous frame is excluded.
async fn read_progress<R: AsyncReadExt + Unpin>(
    reader: &mut R,
    mut dst: &mut [u8],
) -> Result<(), WsError> {
    if route_mode() == RouteMode::Manual {
        reader.read_exact(dst).await?;
        return Ok(());
    }
    while !dst.is_empty() {
        let n = tokio::time::timeout(PARTIAL_REPLY_TIMEOUT, reader.read(dst))
            .await
            .map_err(|_| WsError::Timeout)??;
        if n == 0 {
            return Err(WsError::Io(std::io::ErrorKind::UnexpectedEof.into()));
        }
        dst = &mut dst[n..];
    }
    Ok(())
}

// Чтение одного фрейма (generic над TLS/plain reader).
async fn read_frame_generic<R>(
    reader: &mut BufReader<R>,
    continuation: bool,
) -> Result<(u8, Vec<u8>, bool), WsError>
where
    R: AsyncReadExt + Unpin,
{
    let mut hdr = [0u8; 2];
    if continuation {
        read_progress(reader, &mut hdr).await?;
    } else {
        reader.read_exact(&mut hdr[..1]).await?;
        read_progress(reader, &mut hdr[1..]).await?;
    }

    let fin = (hdr[0] & 0x80) != 0;
    let opcode = hdr[0] & 0x0F;
    let mut length = (hdr[1] & 0x7F) as u64;
    if hdr[0] & 0x70 != 0 || hdr[1] & 0x80 != 0 || (opcode >= 8 && (!fin || length > 125)) {
        return Err(WsError::Other("invalid upstream WS frame header".into()));
    }

    if length == 126 {
        let mut buf = [0u8; 2];
        read_progress(reader, &mut buf).await?;
        length = BigEndian::read_u16(&buf) as u64;
    } else if length == 127 {
        let mut buf = [0u8; 8];
        read_progress(reader, &mut buf).await?;
        length = BigEndian::read_u64(&buf);
    }

    if length > MAX_FRAME_PAYLOAD {
        return Err(WsError::Other(format!("frame too large: {} bytes", length)));
    }
    let mut payload = vec![0u8; length as usize];
    if length > 0 {
        read_progress(reader, &mut payload).await?;
    }
    Ok((opcode, payload, fin))
}

fn parse_close(payload: &[u8]) -> (Option<u16>, String) {
    if payload.len() < 2 {
        return (None, String::new());
    }
    let code = BigEndian::read_u16(&payload[..2]);
    let text = String::from_utf8_lossy(&payload[2..]).to_string();
    let name = match code {
        1000 => "normal",
        1001 => "going_away",
        1002 => "protocol_error",
        1003 => "unsupported_data",
        1006 => "abnormal",
        1007 => "bad_data",
        1008 => "policy_violation",
        1009 => "too_big",
        1010 => "missing_extension",
        1011 => "internal_error",
        _ => "",
    };
    if name.is_empty() {
        (Some(code), text)
    } else if text.is_empty() {
        (Some(code), name.to_string())
    } else {
        (Some(code), format!("{} ({})", text, name))
    }
}

// ---------------------------------------------------------------------------
// Frame builder (mask=true всегда для клиента)
// ---------------------------------------------------------------------------

pub fn build_frame(opcode: u8, data: &[u8], mask: bool) -> Vec<u8> {
    let length = data.len();
    let fb = 0x80 | opcode;

    let mut header_size = 2;
    if mask {
        header_size += 4;
    }
    if length >= 126 && length < 65536 {
        header_size += 2;
    } else if length >= 65536 {
        header_size += 8;
    }

    let total_size = header_size + length;
    let mut result = vec![0u8; total_size];

    let mut pos = 0;
    result[pos] = fb;
    pos += 1;

    let mut mask_key = [0u8; 4];
    if mask {
        rand::thread_rng().fill_bytes(&mut mask_key);
    }

    if length < 126 {
        let mut lb = length as u8;
        if mask {
            lb |= 0x80;
        }
        result[pos] = lb;
        pos += 1;
    } else if length < 65536 {
        let mut lb = 126u8;
        if mask {
            lb |= 0x80;
        }
        result[pos] = lb;
        pos += 1;
        BigEndian::write_u16(&mut result[pos..], length as u16);
        pos += 2;
    } else {
        let mut lb = 127u8;
        if mask {
            lb |= 0x80;
        }
        result[pos] = lb;
        pos += 1;
        BigEndian::write_u64(&mut result[pos..], length as u64);
        pos += 8;
    }

    if mask {
        result[pos..pos + 4].copy_from_slice(&mask_key);
        pos += 4;
        result[pos..pos + length].copy_from_slice(data);
        xor_mask_in_place(&mut result[pos..pos + length], &mask_key);
    } else {
        result[pos..pos + length].copy_from_slice(data);
    }
    result
}

// ---------------------------------------------------------------------------
// Connection helpers — порт RawWebSocket.connect(host, domain, timeout,
// path, sni, secure) из proxy/raw_websocket.py
// ---------------------------------------------------------------------------

pub(crate) fn apply_tcp_keepalive(stream: &TcpStream) {
    // Detect silently dropped LTE/mobile peers in ~65s (20s idle + 9x5s probes on Android/Linux)
    // instead of ~11m45s (30s idle + OS default 9x75s probes).
    let sock = socket2::SockRef::from(stream);
    let ka = socket2::TcpKeepalive::new()
        .with_time(Duration::from_secs(20))
        .with_interval(Duration::from_secs(5));
    let _ = sock.set_tcp_keepalive(&ka);
}

fn set_sock_opts(stream: &TcpStream) {
    if TCP_NODELAY {
        let _ = stream.set_nodelay(true);
    }
    apply_tcp_keepalive(stream);
    // proxy/raw_websocket.py::set_sock_opts — buffer_size из конфига.
    let sock = socket2::SockRef::from(stream);
    let buf = BUFFER_SIZE.load(std::sync::atomic::Ordering::Relaxed);
    if buf > 0 {
        let b = buf as usize;
        let _ = sock.set_recv_buffer_size(b);
        let _ = sock.set_send_buffer_size(b);
    }
}

pub fn ws_connect_timeout(timeout: f64) -> Duration {
    if timeout <= 0.0 {
        Duration::from_secs(5)
    } else {
        Duration::from_secs_f64(timeout)
    }
}

pub fn ws_handshake_timeout(total: Duration) -> Duration {
    if total <= Duration::ZERO {
        Duration::from_secs(3)
    } else if total > Duration::from_secs(3) {
        Duration::from_secs(3)
    } else {
        total
    }
}

// Типизированный handshake: возвращает готовый RawWebSocket без type-erasure.
pub(crate) fn expected_ws_accept(key: &str) -> String {
    // RFC 6455 uses SHA-1 here as an upgrade challenge, not as TLS authentication.
    let mut digest = ring::digest::Context::new(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY);
    digest.update(key.as_bytes());
    digest.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    base64::engine::general_purpose::STANDARD.encode(digest.finish())
}

async fn upgrade<R, W>(
    read: R,
    write: &mut W,
    host: &str,
    path: &str,
    timeout: Duration,
) -> Result<BufReader<R>, WsError>
where
    R: AsyncReadExt + Unpin,
    W: AsyncWriteExt + Unpin,
{
    let mut random = [0; 16];
    rand::thread_rng().fill_bytes(&mut random);
    let key = base64::engine::general_purpose::STANDARD.encode(random);
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Protocol: binary\r\n\r\n"
    );
    let deadline = tokio::time::Instant::now() + timeout;
    tokio::time::timeout_at(deadline, async {
        write.write_all(request.as_bytes()).await?;
        write.flush().await
    })
    .await
    .map_err(|_| WsError::Timeout)??;

    let mut reader = BufReader::with_capacity(4096, read);
    let (status, status_line, raw_headers) = read_http_response(
        &mut reader,
        deadline.saturating_duration_since(tokio::time::Instant::now()),
    )
    .await?;
    if status != 101 {
        crate::trace::event("ws_upgrade", format_args!("http={status} verified=false"));
        let location = raw_headers
            .get("location")
            .and_then(|values| values.first())
            .cloned()
            .unwrap_or_default();
        let headers = raw_headers
            .into_iter()
            .map(|(k, v)| (k, v.join(", ")))
            .collect();
        return Err(WsError::Handshake(WsHandshakeError {
            status_code: status,
            status_line,
            headers,
            location,
        }));
    }

    let matches_token = |header: &str, token: &str| {
        raw_headers.get(header).is_some_and(|values| {
            values
                .iter()
                .flat_map(|value| value.split(','))
                .any(|word| word.trim().eq_ignore_ascii_case(token))
        })
    };
    let accept_ok = raw_headers
        .get("sec-websocket-accept")
        .is_some_and(|values| values.len() == 1 && values[0] == expected_ws_accept(&key));
    let protocol_values = raw_headers.get("sec-websocket-protocol");
    let protocol_ok = match protocol_values {
        None => true,
        Some(values) => values.len() == 1 && values[0] == "binary",
    };
    let extensions_present = raw_headers
        .get("sec-websocket-extensions")
        .is_some_and(|values| values.iter().any(|value| !value.trim().is_empty()));
    if !status_line.starts_with("HTTP/1.1 ")
        || !matches_token("connection", "upgrade")
        || !matches_token("upgrade", "websocket")
        || !accept_ok
        || !protocol_ok
        || extensions_present
    {
        crate::trace::event("ws_upgrade", format_args!("http=101 verified=false"));
        return Err(WsError::Other("invalid WebSocket upgrade response".into()));
    }
    let protocol = protocol_values
        .and_then(|values| values.first())
        .map(String::as_str)
        .unwrap_or("none");
    crate::trace::event(
        "ws_upgrade",
        format_args!("http=101 verified=true protocol={protocol}"),
    );
    Ok(reader)
}

fn upgrade_error(error: WsError) -> WsError {
    if matches!(error, WsError::Handshake(_)) {
        error
    } else {
        WsError::Upgrade(Box::new(error))
    }
}

async fn handshake_tls(
    read: tokio::io::ReadHalf<TlsStream<TcpStream>>,
    mut write: tokio::io::WriteHalf<TlsStream<TcpStream>>,
    host: &str,
    path: &str,
    timeout: Duration,
) -> Result<RawWebSocket, WsError> {
    let reader = upgrade(read, &mut write, host, path, timeout)
        .await
        .map_err(upgrade_error)?;
    Ok(RawWebSocket::new(
        WsReader::Tls(reader),
        WsWriter::Tls(write),
        host,
        true,
    ))
}

async fn handshake_plain(
    read: tokio::io::ReadHalf<TcpStream>,
    mut write: tokio::io::WriteHalf<TcpStream>,
    host: &str,
    path: &str,
    timeout: Duration,
) -> Result<RawWebSocket, WsError> {
    let reader = upgrade(read, &mut write, host, path, timeout)
        .await
        .map_err(upgrade_error)?;
    Ok(RawWebSocket::new(
        WsReader::Plain(reader),
        WsWriter::Plain(write),
        host,
        false,
    ))
}

async fn read_http_response<R: AsyncReadExt + Unpin>(
    bufreader: &mut BufReader<R>,
    timeout: Duration,
) -> Result<(i32, String, HashMap<String, Vec<String>>), WsError> {
    let mut response_lines: Vec<String> = Vec::new();
    let read_result = tokio::time::timeout(timeout, async {
        loop {
            let line = read_line(bufreader).await?;
            let line = line.trim_end_matches(['\r', '\n']).to_string();
            if line.is_empty() {
                break;
            }
            response_lines.push(line);
            if response_lines.len() > 100 {
                return Err(WsError::Other("too many HTTP headers".to_string()));
            }
        }
        Ok::<(), WsError>(())
    })
    .await;
    match read_result {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return Err(e),
        Err(_) => return Err(WsError::Timeout),
    }
    if response_lines.is_empty() {
        return Err(WsError::Handshake(WsHandshakeError {
            status_code: 0,
            status_line: "empty response".to_string(),
            headers: HashMap::new(),
            location: String::new(),
        }));
    }
    let first_line = response_lines[0].clone();
    let parts: Vec<&str> = first_line.splitn(3, ' ').collect();
    let mut status_code = 0;
    if parts.len() >= 2 {
        status_code = parts[1].parse::<i32>().unwrap_or(0);
    }
    let mut headers: HashMap<String, Vec<String>> = HashMap::new();
    for hl in &response_lines[1..] {
        if let Some(idx) = hl.find(':') {
            let name = hl[..idx].trim().to_lowercase();
            let value = hl[idx + 1..].trim().to_string();
            headers.entry(name).or_default().push(value);
        }
    }
    Ok((status_code, first_line, headers))
}

async fn read_line<R: AsyncReadExt + Unpin>(reader: &mut R) -> Result<String, WsError> {
    let mut buf = Vec::with_capacity(128);
    let mut byte = [0u8; 1];
    loop {
        let n = reader.read(&mut byte).await?;
        if n == 0 {
            return Err(WsError::Io(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "EOF",
            )));
        }
        buf.push(byte[0]);
        if byte[0] == b'\n' {
            break;
        }
        if buf.len() > 16384 {
            return Err(WsError::Other("header line too long".to_string()));
        }
    }
    Ok(String::from_utf8_lossy(&buf).to_string())
}

struct DialRequest<'a> {
    dial_addr: &'a str,
    domain: &'a str,
    path: &'a str,
    timeout: Duration,
    sni: Option<&'a str>,
    secure: bool,
    profile: WsDialProfile,
}

fn record_failed_ip(out: &mut Option<&mut Vec<std::net::IpAddr>>, ip: std::net::IpAddr) {
    if let Some(list) = out.as_deref_mut() {
        let canonical = ip.to_canonical();
        if !list.contains(&canonical) {
            list.push(canonical);
        }
    }
}

// wsConnectOnce — заголовки 1-в-1 как в Python raw_websocket.py (без User-Agent).
pub async fn ws_connect_once(
    dial_addr: &str,
    domain: &str,
    path: &str,
    timeout: Duration,
    secure: bool,
) -> Result<RawWebSocket, WsError> {
    ws_connect_once_full(
        DialRequest {
            dial_addr,
            domain,
            path,
            timeout,
            sni: None,
            secure,
            profile: WsDialProfile::Standard,
        },
        None,
    )
    .await
}

pub async fn ws_connect_once_with_sni(
    dial_addr: &str,
    domain: &str,
    path: &str,
    timeout: Duration,
    sni: Option<&str>,
    secure: bool,
) -> Result<RawWebSocket, WsError> {
    ws_connect_once_full(
        DialRequest {
            dial_addr,
            domain,
            path,
            timeout,
            sni,
            secure,
            profile: WsDialProfile::Standard,
        },
        None,
    )
    .await
}

/// Return canonical failed addresses for bounded DoH fallback. Certificate
/// errors never trigger an address retry.
pub(crate) async fn ws_connect_cf_with_failed_ips(
    dial_addr: &str,
    domain: &str,
    path: &str,
    timeout: Duration,
    sni: Option<&str>,
    secure: bool,
    epoch: u64,
) -> (Result<RawWebSocket, WsError>, Vec<std::net::IpAddr>) {
    let mut failed_ips = Vec::new();
    let profile = if secure && sni.is_some() {
        WsDialProfile::CfTlsFallback
    } else {
        WsDialProfile::Standard
    };
    let dial = ws_connect_once_full(
        DialRequest {
            dial_addr,
            domain,
            path,
            timeout,
            sni,
            secure,
            profile,
        },
        Some(&mut failed_ips),
    );
    let result = tokio::select! {
        biased;
        _ = crate::trace::network_changed(epoch) => Err(WsError::NetworkChanged),
        result = dial => result,
    };
    (result, failed_ips)
}

/// Dial CF with bounded, strictly verified retries inside the supplied budget.
pub(crate) async fn ws_connect_cf(
    dial_addr: &str,
    domain: &str,
    path: &str,
    timeout: Duration,
    sni: Option<&str>,
    secure: bool,
    epoch: u64,
) -> Result<RawWebSocket, WsError> {
    ws_connect_cf_with_failed_ips(dial_addr, domain, path, timeout, sni, secure, epoch)
        .await
        .0
}

#[cfg(test)]
pub(crate) async fn ws_connect_profile(
    dial_addr: &str,
    domain: &str,
    path: &str,
    timeout: Duration,
    profile: WsDialProfile,
) -> Result<RawWebSocket, WsError> {
    ws_connect_once_full(
        DialRequest {
            dial_addr,
            domain,
            path,
            timeout,
            sni: None,
            secure: true,
            profile,
        },
        None,
    )
    .await
}

async fn retry_verified_tls(
    connector: &TlsConnector,
    peer: SocketAddr,
    identity: &str,
    deadline: tokio::time::Instant,
) -> Result<TlsStream<TcpStream>, WsError> {
    let name = ServerName::try_from(identity.to_owned())
        .map_err(|_| WsError::Other("invalid TLS server name".into()))?;
    crate::trace::attempt();
    let socket = tokio::time::timeout_at(deadline, TcpStream::connect(peer))
        .await
        .map_err(|_| WsError::Tcp(std::io::ErrorKind::TimedOut.into()))?
        .map_err(WsError::Tcp)?;
    set_sock_opts(&socket);
    tokio::time::timeout_at(deadline, connector.connect(name, socket))
        .await
        .map_err(|_| WsError::Tls(std::io::ErrorKind::TimedOut.into()))?
        .map_err(WsError::Tls)
}

async fn ws_connect_once_full(
    req: DialRequest<'_>,
    mut failed_ips: Option<&mut Vec<std::net::IpAddr>>,
) -> Result<RawWebSocket, WsError> {
    let DialRequest {
        dial_addr,
        domain,
        path,
        timeout,
        sni,
        secure,
        profile,
    } = req;
    if !secure && route_mode() == RouteMode::TlsOnly {
        return Err(WsError::Canceled);
    }
    if dial_addr.is_empty() {
        return Err(WsError::Other("empty dial address".to_string()));
    }
    let path = if path.is_empty() { WS_PATH } else { path };
    let deadline = tokio::time::Instant::now() + timeout;
    let remaining = || deadline.saturating_duration_since(tokio::time::Instant::now());
    let network = crate::trace::network();
    crate::trace::attempt();
    let literal_ip = dial_addr.parse::<std::net::IpAddr>().is_ok();
    let target_kind = if literal_ip { "literal_ip" } else { "hostname" };
    crate::trace::event(
        "ws_dial",
        format_args!(
            "target={target_kind} host={} sni={} secure={secure} port={}",
            crate::trace::allowlisted_host(domain),
            crate::trace::allowlisted_host(sni.unwrap_or(domain)),
            upstream_ws_port(secure)
        ),
    );
    let _permit = if matches!(profile, WsDialProfile::Preconnect) {
        crate::dial::try_preconnect(domain).ok_or(WsError::Busy)?
    } else {
        tokio::time::timeout_at(deadline, crate::dial::acquire(domain, 8))
            .await
            .map_err(|_| WsError::Busy)?
            .map_err(|_| WsError::Busy)?
    };
    #[cfg(test)]
    let fixture = if dial_addr == "127.0.0.1" {
        LOOPBACK_FIXTURE.lock().clone()
    } else {
        None
    };
    #[cfg(not(test))]
    let port = upstream_ws_port(secure);
    #[cfg(test)]
    let port = fixture
        .as_ref()
        .map_or(upstream_ws_port(secure), |(port, _)| *port);
    let target_addr = (dial_addr, port);

    let addresses =
        match tokio::time::timeout_at(deadline, tokio::net::lookup_host(target_addr)).await {
            Ok(Ok(addresses)) => addresses
                .filter(|address| literal_ip || crate::cfproxy::public_fallback_ip(address.ip()))
                .collect::<Vec<_>>(),
            Ok(Err(error)) => {
                crate::trace::event(
                    "dns",
                    format_args!(
                        "outcome=error kind={} errno={:?}",
                        error.kind(),
                        error.raw_os_error()
                    ),
                );
                return Err(WsError::Dns(error));
            }
            Err(_) => {
                crate::trace::event("dns", format_args!("outcome=timeout"));
                return Err(WsError::Dns(std::io::ErrorKind::TimedOut.into()));
            }
        };
    #[cfg(test)]
    let addresses = tests::RESOLVED_ADDRESSES
        .try_with(Clone::clone)
        .unwrap_or(addresses);
    if addresses.is_empty() {
        crate::trace::event("dns", format_args!("outcome=no_usable_address"));
        return Err(WsError::Dns(std::io::ErrorKind::NotFound.into()));
    }
    let ipv4 = addresses.iter().filter(|address| address.is_ipv4()).count();
    crate::trace::event(
        "dns",
        format_args!(
            "outcome=resolved candidates={} ipv4={ipv4} ipv6={}",
            addresses.len(),
            addresses.len() - ipv4
        ),
    );
    let raw_conn =
        match tokio::time::timeout_at(deadline, crate::dial::connect_addresses(&addresses)).await {
            Ok(Ok(c)) => c,
            Ok(Err(e)) => {
                for address in &addresses {
                    record_failed_ip(&mut failed_ips, address.ip());
                }
                crate::trace::event(
                    "tcp_connect",
                    format_args!(
                        "outcome=error kind={} errno={:?}",
                        e.kind(),
                        e.raw_os_error()
                    ),
                );
                return Err(WsError::Tcp(e));
            }
            Err(_) => {
                for address in &addresses {
                    record_failed_ip(&mut failed_ips, address.ip());
                }
                crate::trace::event("tcp_connect", format_args!("outcome=timeout"));
                return Err(WsError::Tcp(std::io::ErrorKind::TimedOut.into()));
            }
        };
    let mut peer = raw_conn.peer_addr().ok();
    let family = match peer {
        Some(std::net::SocketAddr::V4(_)) => "ipv4",
        Some(std::net::SocketAddr::V6(_)) => "ipv6",
        None => "unknown",
    };
    crate::trace::event(
        "tcp_connect",
        format_args!("outcome=connected family={family}"),
    );
    set_sock_opts(&raw_conn);

    if !secure {
        let (read_half, write_half) = tokio::io::split(raw_conn);
        let mut ws = match handshake_plain(read_half, write_half, domain, path, remaining()).await {
            Ok(ws) => ws,
            Err(e) => {
                if matches!(e, WsError::Upgrade(_)) {
                    crate::trace::event("ws_upgrade", format_args!("outcome=io_or_timeout"));
                }
                return Err(e);
            }
        };
        let established = crate::trace::network();
        crate::trace::event(
            "ws_established",
            format_args!(
                "dial_epoch={} established_epoch={} peer={}",
                network >> 3,
                established >> 3,
                crate::trace::allowlisted_peer(peer)
            ),
        );
        if network != established {
            return Err(WsError::NetworkChanged);
        }
        ws.network = network;
        ws.peer = peer;
        return Ok(ws);
    }

    let sni_name = sni.unwrap_or(domain);
    let use_fronting = sni.is_some();
    let cfg = if use_fronting {
        TLS_CONFIG_FRONTING.clone()
    } else {
        TLS_CONFIG.clone()
    };
    #[cfg(test)]
    let cfg = if matches!(profile, WsDialProfile::Tls12) {
        TLS_CONFIG_12.clone()
    } else {
        cfg
    };
    #[cfg(test)]
    let cfg = fixture.map_or(cfg, |(_, config)| config);
    let connector = TlsConnector::from(cfg);
    let sni_server = ServerName::try_from(sni_name.to_owned())
        .map_err(|_| WsError::Other("invalid TLS server name".into()))?;

    let alternate = peer.and_then(|selected| {
        addresses
            .iter()
            .filter(|addr| addr.ip().to_canonical() != selected.ip().to_canonical())
            .min_by_key(|addr| addr.is_ipv4() == selected.is_ipv4())
            .copied()
    });
    let can_retry_name = matches!(profile, WsDialProfile::CfTlsFallback) && sni_name != domain;
    // Keep the 3s cap. Reserve one third only when there is a concrete retry.
    let left = remaining();
    let handshake_timeout = if can_retry_name || alternate.is_some() {
        ws_handshake_timeout(timeout).min(left - left / 3)
    } else {
        ws_handshake_timeout(timeout).min(left)
    };
    let negotiate = async {
        #[cfg(test)]
        if matches!(profile, WsDialProfile::SplitClientHello) {
            crate::trace::event("tls_profile", format_args!("client_hello=split"));
            return crate::tls_hello::connect_fragmented(
                &connector, sni_server, sni_name, raw_conn,
            )
            .await;
        }
        connector.connect(sni_server, raw_conn).await
    };
    let mut tls = tokio::time::timeout_at(
        deadline.min(tokio::time::Instant::now() + handshake_timeout),
        negotiate,
    )
    .await
    .map_err(|_| WsError::Tls(std::io::ErrorKind::TimedOut.into()))
    .and_then(|result| result.map_err(WsError::Tls));

    let timed_out = |result: &Result<_, WsError>| matches!(result, Err(WsError::Tls(e)) if e.kind() == std::io::ErrorKind::TimedOut);
    if let (Some(first), Some(addr)) = (peer, alternate.filter(|_| timed_out(&tls))) {
        // TCP accepted A, but the ClientHello stalled. Drop A before trying B
        // with the same identity. Keep time for full SNI on a CF endpoint.
        record_failed_ip(&mut failed_ips, first.ip());
        let next_deadline = if can_retry_name {
            deadline - remaining() / 2
        } else {
            deadline
        };
        if next_deadline > tokio::time::Instant::now() {
            crate::trace::event(
                "tls_address_retry",
                format_args!(
                    "family={} same_sni=true",
                    if addr.is_ipv4() { "ipv4" } else { "ipv6" }
                ),
            );
            let second = retry_verified_tls(&connector, addr, sni_name, next_deadline).await;
            if matches!(second, Err(WsError::Tcp(_))) || timed_out(&second) {
                // Both addresses have been tried. Keep the primary TLS error
                // for the breaker and any verified full-name retry on A.
                record_failed_ip(&mut failed_ips, addr.ip());
            } else {
                peer = Some(addr);
                tls = second;
            }
        }
    }

    if let Some(selected) = peer {
        let stalled = timed_out(&tls);
        if stalled {
            record_failed_ip(&mut failed_ips, selected.ip());
        }
        let name_mismatch = matches!(&tls, Err(WsError::Tls(e)) if matches!(
            e.get_ref().and_then(|err| err.downcast_ref::<rustls::Error>()),
            Some(rustls::Error::InvalidCertificate(
                rustls::CertificateError::NotValidForName
                | rustls::CertificateError::NotValidForNameContext { .. }
            ))
        ));
        if can_retry_name && (stalled || name_mismatch) && !remaining().is_zero() {
            let flight =
                stalled.then(|| try_begin_cf_full_sni_timeout_retry(network, sni_name, selected));
            if matches!(flight, Some(None)) {
                crate::trace::event(
                    "cf_sni_retry_skipped",
                    format_args!("reason=recent_full_tls_timeout"),
                );
            } else {
                let reason = if stalled {
                    "tls_timeout"
                } else {
                    "base_name_mismatch"
                };
                crate::trace::event(
                    "cf_sni_retry",
                    format_args!("reason={reason} same_peer=true"),
                );
                let until = deadline.min(tokio::time::Instant::now() + Duration::from_secs(2));
                let full = retry_verified_tls(&connector, selected, domain, until).await;
                if stalled && timed_out(&full) {
                    record_cf_full_sni_timeout(network, sni_name, selected);
                }
                if matches!(full, Err(WsError::Tcp(_))) {
                    record_failed_ip(&mut failed_ips, selected.ip());
                }
                // Do not turn a failed third handshake into a fresh IP search.
                if !stalled || !matches!(full, Err(WsError::Tcp(_))) {
                    tls = full;
                }
            }
        }
    }
    let tls_conn = tls.inspect_err(|error| {
        if let WsError::Tls(e) = error {
            let outcome = match e
                .get_ref()
                .and_then(|err| err.downcast_ref::<rustls::Error>())
            {
                Some(rustls::Error::InvalidCertificate(_)) => "certificate_rejected",
                Some(_) => "tls_protocol_error",
                None if e.kind() == std::io::ErrorKind::TimedOut => "timeout",
                None => "io_error",
            };
            crate::trace::event(
                "tls",
                format_args!(
                    "outcome={outcome} kind={} errno={:?}",
                    e.kind(),
                    e.raw_os_error()
                ),
            );
        }
    })?;

    let tls_state = tls_conn.get_ref().1;
    crate::trace::event(
        "tls",
        format_args!(
            "outcome=verified version={:?} alpn={}",
            tls_state.protocol_version(),
            if tls_state.alpn_protocol().is_some() {
                "negotiated"
            } else {
                "none"
            }
        ),
    );
    let (read_half, write_half) = tokio::io::split(tls_conn);
    let mut ws = match handshake_tls(read_half, write_half, domain, path, remaining()).await {
        Ok(ws) => ws,
        Err(e) => {
            if matches!(e, WsError::Upgrade(_)) {
                crate::trace::event("ws_upgrade", format_args!("outcome=io_or_timeout"));
            }
            return Err(e);
        }
    };
    let established = crate::trace::network();
    crate::trace::event(
        "ws_established",
        format_args!(
            "dial_epoch={} established_epoch={} peer={}",
            network >> 3,
            established >> 3,
            crate::trace::allowlisted_peer(peer)
        ),
    );
    if network != established {
        return Err(WsError::NetworkChanged);
    }
    ws.network = network;
    ws.peer = peer;
    Ok(ws)
}

// wsConnect: пытается ip, при необходимости резолвит DoH
pub async fn ws_connect(
    ip: &str,
    domain: &str,
    path: &str,
    timeout: f64,
) -> Result<RawWebSocket, WsError> {
    ws_connect_full_opts(ip, domain, path, timeout, None, None).await
}

pub async fn ws_connect_full_opts(
    ip: &str,
    domain: &str,
    path: &str,
    timeout: f64,
    sni: Option<&str>,
    secure_opt: Option<bool>,
) -> Result<RawWebSocket, WsError> {
    let path = if path.is_empty() { WS_PATH } else { path };
    let attempt_timeout = ws_connect_timeout(timeout);
    let deadline = tokio::time::Instant::now() + attempt_timeout;
    let network = crate::trace::network();
    let secure = secure_opt.unwrap_or_else(secure_transport_enabled);

    let primary_addr = if ip.trim().is_empty() {
        domain.to_string()
    } else {
        ip.trim().to_string()
    };

    let result = ws_connect_once_full(
        DialRequest {
            dial_addr: &primary_addr,
            domain,
            path,
            timeout: attempt_timeout,
            sni,
            secure,
            profile: WsDialProfile::Standard,
        },
        None,
    )
    .await;
    if matches!(result, Err(WsError::Dns(_))) && primary_addr == domain {
        if let Ok(Some(resolved)) =
            tokio::time::timeout_at(deadline, crate::cfproxy::resolve_doh(domain)).await
        {
            if network != crate::trace::network() {
                return Err(WsError::NetworkChanged);
            }
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            if left.is_zero() {
                return result;
            }
            return ws_connect_once_full(
                DialRequest {
                    dial_addr: &resolved,
                    domain,
                    path,
                    timeout: left,
                    sni,
                    secure,
                    profile: WsDialProfile::Standard,
                },
                None,
            )
            .await;
        }
    }
    result
}

// connectOneWS: перебор доменов (pool refill path, fronting-first как в оригинале)
pub async fn connect_one_ws(ip: &str, domains: &[String]) -> Option<RawWebSocket> {
    connect_one_ws_full(ip, domains, WS_PATH, WS_POOL_CONNECT_TIMEOUT).await
}

pub(crate) async fn connect_one_ws_result(
    ip: &str,
    domains: &[String],
    path: &str,
    timeout: f64,
) -> Result<RawWebSocket, WsError> {
    let mut last_err = WsError::Other("no domains".to_string());
    for domain in domains {
        match ws_connect_once_full(
            DialRequest {
                dial_addr: ip,
                domain,
                path,
                timeout: ws_connect_timeout(timeout),
                sni: None,
                secure: true,
                profile: WsDialProfile::Preconnect,
            },
            None,
        )
        .await
        {
            Ok(ws) => return Ok(ws),
            Err(err) => last_err = err,
        }
    }
    Err(last_err)
}

pub async fn connect_one_ws_full(
    ip: &str,
    domains: &[String],
    path: &str,
    timeout: f64,
) -> Option<RawWebSocket> {
    connect_one_ws_result(ip, domains, path, timeout).await.ok()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use rustls::ServerConfig;
    use rustls_pki_types::{CertificateDer, PrivateKeyDer};
    use std::sync::Arc;
    use tokio::net::TcpListener;
    use tokio_rustls::TlsAcceptor;

    #[tokio::test]
    #[ignore = "requires DNS/TCP access to the existing public CF fallback hosts"]
    async fn cf_media_h2_alpn_preflight() {
        let domains = crate::cfproxy::default_cfproxy_domains();
        let mut tls_config = verified_tls_config();
        tls_config.alpn_protocols = vec![b"h2".to_vec()];
        let connector = TlsConnector::from(Arc::new(tls_config));
        let mut negotiated = 0;
        for (dc, domain_index) in [(1, 0), (2, 0), (2, 1), (5, 0)] {
            let host = format!("kws{dc}.{}", domains[domain_index]);
            let started = std::time::Instant::now();
            let result = async {
                let addresses = tokio::time::timeout(
                    Duration::from_secs(3),
                    tokio::net::lookup_host((host.as_str(), 443)),
                )
                .await
                .map_err(|_| "dns_timeout")?
                .map_err(|_| "dns_error")?
                .collect::<Vec<_>>();
                let socket = tokio::time::timeout(
                    Duration::from_secs(4),
                    TcpStream::connect(addresses.as_slice()),
                )
                .await
                .map_err(|_| "tcp_timeout")?
                .map_err(|_| "tcp_error")?;
                let sni = ServerName::try_from(host).map_err(|_| "invalid_sni")?;
                let tls =
                    tokio::time::timeout(Duration::from_secs(4), connector.connect(sni, socket))
                        .await
                        .map_err(|_| "tls_timeout")?
                        .map_err(|error| {
                            match error
                                .get_ref()
                                .and_then(|inner| inner.downcast_ref::<rustls::Error>())
                            {
                                Some(rustls::Error::InvalidCertificate(_)) => {
                                    "certificate_rejected"
                                }
                                _ => "tls_error",
                            }
                        })?;
                if tls.get_ref().1.alpn_protocol() == Some(b"h2") {
                    Ok(())
                } else {
                    Err("h2_not_negotiated")
                }
            }
            .await;
            println!("cf_h2_preflight logical_dc={dc} domain_slot={domain_index} elapsed_ms={} outcome={result:?}", started.elapsed().as_millis());
            negotiated += usize::from(result.is_ok());
        }
        assert!(
            negotiated > 0,
            "no allowed candidate completed verified TLS with h2 ALPN"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn adaptive_started_frame_requires_progress_but_slow_chunks_reset_the_deadline() {
        let _mode = TestRouteMode::new(RouteMode::Automatic);
        let (mut client, socket) = tokio::io::duplex(128);
        let mut reader = BufReader::new(socket);
        let writer = tokio::spawn(async move {
            tokio::time::sleep(PARTIAL_REPLY_TIMEOUT * 2).await;
            client.write_all(&[0x82, 3, 7]).await.unwrap();
            for byte in [8, 9] {
                tokio::time::sleep(PARTIAL_REPLY_TIMEOUT - Duration::from_secs(1)).await;
                client.write_all(&[byte]).await.unwrap();
            }
            client.write_all(&[0x82, 3, 9]).await.unwrap();
            tokio::time::sleep(PARTIAL_REPLY_TIMEOUT * 2).await;
        });
        assert_eq!(
            read_frame_generic(&mut reader, false).await.unwrap().1,
            [7, 8, 9]
        );
        assert!(matches!(
            read_frame_generic(&mut reader, false).await,
            Err(WsError::Timeout)
        ));
        writer.abort();
    }

    #[tokio::test]
    async fn rejects_fragmented_control_frame() {
        let wire = [OP_PING, 1, 0];
        let mut reader = BufReader::new(wire.as_slice());
        assert!(matches!(
            read_frame_generic(&mut reader, false).await,
            Err(WsError::Other(_))
        ));
    }

    #[tokio::test]
    async fn upgrade_rejects_a_101_with_an_invalid_accept() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let (client, server) = tokio::join!(
            TcpStream::connect(listener.local_addr().unwrap()),
            listener.accept()
        );
        let (read, write) = tokio::io::split(client.unwrap());
        let mut server = BufReader::new(server.unwrap().0);
        let fake_upgrade = async {
            while read_line(&mut server).await.unwrap() != "\r\n" {}
            server.get_mut().write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: wrong\r\n\r\n").await.unwrap();
        };
        let (result, ()) = tokio::join!(
            handshake_plain(read, write, "localhost", "/apiws", Duration::from_secs(1)),
            fake_upgrade
        );
        assert!(
            result.is_err(),
            "a status code alone must not establish a WebSocket"
        );
    }

    pub(crate) async fn connect_plain_loopback(
        addr: std::net::SocketAddr,
        host: &str,
        path: &str,
    ) -> Result<RawWebSocket, WsError> {
        let stream = TcpStream::connect(addr).await.map_err(WsError::Io)?;
        let (r, mut w) = tokio::io::split(stream);
        let br = upgrade(r, &mut w, host, path, Duration::from_secs(2)).await?;
        Ok(RawWebSocket {
            reader: tokio::sync::Mutex::new(WsReader::Plain(br)),
            writer: tokio::sync::Mutex::new(WsWriter::Plain(w)),
            frag: tokio::sync::Mutex::new(None),
            closed: AtomicBool::new(false),
            secure: false,
            peer_domain: host.to_string(),
            network: crate::trace::network(),
            peer: Some(addr),
            fail_next_send: AtomicBool::new(false),
        })
    }

    pub(crate) async fn loopback_ws() -> (RawWebSocket, TcpStream) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let (client, server) = tokio::join!(
            TcpStream::connect(listener.local_addr().unwrap()),
            listener.accept()
        );
        let (reader, writer) = tokio::io::split(client.unwrap());
        let ws = RawWebSocket {
            reader: tokio::sync::Mutex::new(WsReader::Plain(BufReader::new(reader))),
            writer: tokio::sync::Mutex::new(WsWriter::Plain(writer)),
            frag: tokio::sync::Mutex::new(None),
            closed: AtomicBool::new(false),
            secure: false,
            peer_domain: "loopback".into(),
            network: crate::trace::network(),
            peer: None,
            fail_next_send: AtomicBool::new(false),
        };
        (ws, server.unwrap().0)
    }

    #[tokio::test]
    async fn websocket_reassembles_large_fragmented_binary_and_replies_to_ping() {
        let (ws, mut server) = loopback_ws().await;
        let payload: Vec<_> = (0..2 * 1024 * 1024).map(|i| (i % 251) as u8).collect();
        let server_exchange = async {
            let mut first = build_frame(OP_BINARY, &payload[..700_000], false);
            first[0] &= 0x7f;
            for chunk in first.chunks(8191) {
                server.write_all(chunk).await.unwrap();
            }
            server
                .write_all(&build_frame(OP_PING, b"probe", false))
                .await
                .unwrap();
            let mut reply = [0; 11];
            server.read_exact(&mut reply).await.unwrap();
            assert_eq!(&reply[..2], &[0x8a, 0x85]);
            for (i, expected) in b"probe".iter().enumerate() {
                assert_eq!(reply[i + 6] ^ reply[2 + i % 4], *expected);
            }
            server
                .write_all(&build_frame(OP_CONT, &payload[700_000..], false))
                .await
                .unwrap();
        };
        let (received, ()) = tokio::time::timeout(Duration::from_secs(8), async {
            tokio::join!(ws.recv(), server_exchange)
        })
        .await
        .unwrap();
        let received = received.unwrap();
        assert_eq!(received.len(), payload.len());
        assert!(received == payload);
    }

    #[tokio::test]
    async fn closed_idle_socket_is_not_valid_for_checkout() {
        let (ws, server) = loopback_ws().await;
        drop(server);
        assert!(!ws.check_idle().await);
    }

    #[tokio::test]
    async fn idle_socket_waiting_for_relay_init_passes_check_idle_without_sending_ping() {
        let (ws, mut server) = loopback_ws().await;
        let server_task = tokio::spawn(async move {
            // Simulate Telegram kws2.web.telegram.org: reject any pre-init OP_PING
            // by closing immediately, and accept only the initial OP_BINARY relay_init.
            let mut hdr = [0u8; 2];
            server.read_exact(&mut hdr).await.unwrap();
            let opcode = hdr[0] & 0x0F;
            let len = (hdr[1] & 0x7F) as usize;
            if opcode != OP_BINARY {
                drop(server);
                return Err(opcode);
            }
            let mut mask = [0u8; 4];
            server.read_exact(&mut mask).await.unwrap();
            let mut payload = vec![0u8; len];
            server.read_exact(&mut payload).await.unwrap();
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= mask[i % 4];
            }
            Ok(payload)
        });

        let started = Instant::now();
        assert!(
            ws.check_idle().await,
            "silent idle socket waiting for relay_init must pass check_idle without OP_PING"
        );
        assert!(
            started.elapsed() < Duration::from_millis(250),
            "check_idle must return promptly without waiting for a network RTT"
        );
        ws.send(b"relay-init-64b").await.unwrap();
        let first_payload = server_task
            .await
            .unwrap()
            .expect("server must receive OP_BINARY first, never OP_PING");
        assert_eq!(first_payload, b"relay-init-64b");
    }

    #[tokio::test]
    async fn idle_socket_that_received_close_frame_is_rejected_by_check_idle() {
        let (ws, mut server) = loopback_ws().await;
        server
            .write_all(&build_frame(OP_CLOSE, &1000u16.to_be_bytes(), false))
            .await
            .unwrap();
        server.flush().await.unwrap();
        assert!(
            !ws.check_idle().await,
            "peer OP_CLOSE frame must invalidate idle socket"
        );
        assert!(ws.is_closed(), "rejected idle socket must be marked closed");
    }

    #[tokio::test]
    async fn idle_tls_socket_passes_check_idle_without_sending_ping() {
        let cert =
            rcgen::generate_simple_self_signed(vec!["kws2.example.test".to_string()]).unwrap();
        let cert_der = CertificateDer::from(cert.cert.der().to_vec());
        let key_der = PrivateKeyDer::try_from(cert.key_pair.serialize_der()).unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let server_cfg = Arc::new(
            ServerConfig::builder_with_provider(provider.clone())
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(vec![cert_der.clone()], key_der)
                .unwrap(),
        );
        let mut roots = RootCertStore::empty();
        roots.add(cert_der).unwrap();
        let client_cfg = Arc::new(
            ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_root_certificates(roots)
                .with_no_client_auth(),
        );

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let acceptor = TlsAcceptor::from(server_cfg);
        let server_task = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut tls = acceptor.accept(tcp).await.unwrap();
            // Flush TLS 1.3 post-handshake tickets, then wait for binary relay_init.
            tls.flush().await.unwrap();
            let mut hdr = [0u8; 2];
            tls.read_exact(&mut hdr).await.unwrap();
            assert_eq!(
                hdr[0] & 0x0F,
                OP_BINARY,
                "TLS idle check must not send OP_PING"
            );
            let len = (hdr[1] & 0x7F) as usize;
            let mut mask = [0u8; 4];
            tls.read_exact(&mut mask).await.unwrap();
            let mut payload = vec![0u8; len];
            tls.read_exact(&mut payload).await.unwrap();
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= mask[i % 4];
            }
            tls.write_all(&build_frame(OP_BINARY, &payload, false))
                .await
                .unwrap();
            tls.flush().await.unwrap();
        });

        let tcp = TcpStream::connect(addr).await.unwrap();
        let sni = ServerName::try_from("kws2.example.test").unwrap();
        let tls = TlsConnector::from(client_cfg)
            .connect(sni, tcp)
            .await
            .unwrap();
        let (r, w) = tokio::io::split(tls);
        let ws = RawWebSocket::new(
            WsReader::Tls(BufReader::new(r)),
            WsWriter::Tls(w),
            "kws2.example.test",
            true,
        );

        // Give server a moment to deliver TLS 1.3 NewSessionTicket records into TCP recv buffer.
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(
            ws.check_idle().await,
            "idle TLS 1.3 socket with NewSessionTicket must stay valid"
        );
        ws.send(b"tls-relay-init").await.unwrap();
        assert_eq!(ws.recv().await.unwrap(), b"tls-relay-init");
        server_task.await.unwrap();
    }

    #[tokio::test]
    async fn wss_rejects_untrusted_self_signed_certificate() {
        let key = rcgen::KeyPair::generate().expect("key");
        let params = rcgen::CertificateParams::new(vec!["kws1.web.telegram.org".to_string()])
            .expect("params");
        let cert = params.self_signed(&key).expect("cert");
        let cert_der = CertificateDer::from(cert.der().to_vec());
        let key_der = PrivateKeyDer::Pkcs8(key.serialize_der().into());
        let server_cfg = ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(vec![cert_der], key_der)
            .expect("server config");
        let acceptor = TlsAcceptor::from(Arc::new(server_cfg));
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.expect("accept");
            let _ = acceptor.accept(tcp).await;
        });

        let tcp = tokio::net::TcpStream::connect(addr).await.expect("connect");
        let name = ServerName::try_from("kws1.web.telegram.org").expect("sni");
        let connector = TlsConnector::from(TLS_CONFIG.clone());
        let handshake = connector.connect(name, tcp).await;
        let _ = server.await;
        assert!(
            handshake.is_err(),
            "WSS must reject a certificate that is not signed by a trusted CA"
        );
    }

    async fn run_upgrade_with_response(
        build_resp: impl FnOnce(&str) -> String + Send + 'static,
    ) -> Result<(), WsError> {
        let (client, mut server) = tokio::io::duplex(4096);
        let (client_r, mut client_w) = tokio::io::split(client);
        let server_task = tokio::spawn(async move {
            let mut buf = [0u8; 2048];
            let n = server.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]);
            let key = req
                .lines()
                .find_map(|line| line.strip_prefix("Sec-WebSocket-Key: "))
                .unwrap()
                .trim()
                .to_string();
            let accept = expected_ws_accept(&key);
            let resp = build_resp(&accept);
            server.write_all(resp.as_bytes()).await.unwrap();
            server.flush().await.unwrap();
        });
        let result = upgrade(
            client_r,
            &mut client_w,
            "kws2.example.org",
            "/apiws",
            Duration::from_secs(2),
        )
        .await
        .map(|_| ());
        server_task.await.unwrap();
        result
    }

    #[tokio::test]
    async fn ws_upgrade_accepts_duplicate_connection_headers_with_exact_binary_protocol() {
        let result = run_upgrade_with_response(|accept| {
            format!(
                "HTTP/1.1 101 Switching Protocols\r\n\
                 Connection: Upgrade\r\n\
                 Connection: keep-alive\r\n\
                 Upgrade: websocket\r\n\
                 Sec-WebSocket-Accept: {accept}\r\n\
                 Sec-WebSocket-Protocol: binary\r\n\r\n"
            )
        })
        .await;
        assert!(
            result.is_ok(),
            "duplicate Connection list headers should be accepted per RFC 9110"
        );
    }

    #[tokio::test]
    async fn ws_upgrade_rejects_repeated_accept_header() {
        let result = run_upgrade_with_response(|accept| {
            format!(
                "HTTP/1.1 101 Switching Protocols\r\n\
                 Connection: Upgrade\r\n\
                 Upgrade: websocket\r\n\
                 Sec-WebSocket-Accept: {accept}\r\n\
                 Sec-WebSocket-Accept: {accept}\r\n\
                 Sec-WebSocket-Protocol: binary\r\n\r\n"
            )
        })
        .await;
        assert!(
            result.is_err(),
            "repeated Sec-WebSocket-Accept must be rejected per RFC 6455"
        );
    }

    #[tokio::test]
    async fn ws_upgrade_rejects_repeated_or_non_exact_protocol_header() {
        let repeated = run_upgrade_with_response(|accept| {
            format!(
                "HTTP/1.1 101 Switching Protocols\r\n\
                 Connection: Upgrade\r\n\
                 Upgrade: websocket\r\n\
                 Sec-WebSocket-Accept: {accept}\r\n\
                 Sec-WebSocket-Protocol: binary\r\n\
                 Sec-WebSocket-Protocol: binary\r\n\r\n"
            )
        })
        .await;
        assert!(
            repeated.is_err(),
            "repeated Sec-WebSocket-Protocol must be rejected per RFC 6455"
        );

        let wrong_case = run_upgrade_with_response(|accept| {
            format!(
                "HTTP/1.1 101 Switching Protocols\r\n\
                 Connection: Upgrade\r\n\
                 Upgrade: websocket\r\n\
                 Sec-WebSocket-Accept: {accept}\r\n\
                 Sec-WebSocket-Protocol: Binary\r\n\r\n"
            )
        })
        .await;
        assert!(
            wrong_case.is_err(),
            "Sec-WebSocket-Protocol must match exact case 'binary'"
        );
    }

    #[tokio::test]
    async fn ws_upgrade_rejects_unexpected_protocol_or_extensions() {
        let result = run_upgrade_with_response(|accept| {
            format!(
                "HTTP/1.1 101 Switching Protocols\r\n\
                 Connection: Upgrade\r\n\
                 Upgrade: websocket\r\n\
                 Sec-WebSocket-Accept: {accept}\r\n\
                 Sec-WebSocket-Protocol: binary\r\n\
                 Sec-WebSocket-Extensions: permessage-deflate\r\n\r\n"
            )
        })
        .await;
        assert!(
            result.is_err(),
            "non-empty Sec-WebSocket-Extensions must be rejected"
        );
    }

    tokio::task_local! {
        pub(super) static RESOLVED_ADDRESSES: Vec<SocketAddr>;
    }

    struct LocalTls;
    impl Drop for LocalTls {
        fn drop(&mut self) {
            *LOOPBACK_FIXTURE.lock() = None;
        }
    }

    #[tokio::test]
    async fn dial_budget_covers_base_and_full_sni_stalls() {
        let _lock = LOOPBACK_TEST_LOCK.lock().await;
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let _fixture = LocalTls;
        *LOOPBACK_FIXTURE.lock() =
            Some((listener.local_addr().unwrap().port(), TLS_CONFIG.clone()));
        let start = Instant::now();
        let budget = Duration::from_millis(600);
        let result = ws_connect_cf(
            "127.0.0.1",
            "kws2.dual.example",
            WS_PATH,
            budget,
            Some("dual.example"),
            true,
            crate::trace::network(),
        )
        .await;
        let elapsed = start.elapsed();
        eprintln!("two silent handshakes: {elapsed:?}");
        assert!(matches!(result, Err(WsError::Tls(e)) if e.kind() == std::io::ErrorKind::TimedOut));
        assert!(elapsed <= budget + Duration::from_millis(100));
        for _ in 0..2 {
            let (mut socket, _) = tokio::time::timeout(Duration::from_secs(1), listener.accept())
                .await
                .unwrap()
                .unwrap();
            let mut hello = Vec::new();
            tokio::time::timeout(Duration::from_secs(1), socket.read_to_end(&mut hello))
                .await
                .unwrap()
                .unwrap();
            assert!(!hello.is_empty());
        }
    }

    #[tokio::test]
    async fn dial_budget_reaches_second_address_after_silent_client_hello() {
        let _lock = LOOPBACK_TEST_LOCK.lock().await;
        let _fixture = LocalTls;
        let a = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let b = TcpListener::bind(("127.0.0.2", 0)).await.unwrap();
        let peers = vec![a.local_addr().unwrap(), b.local_addr().unwrap()];
        let host = "kws2.alternate.example";
        let zone = "alternate.example";
        let cert = rcgen::generate_simple_self_signed(vec![zone.to_owned()]).unwrap();
        let mut roots = RootCertStore::empty();
        roots.add(cert.cert.der().clone()).unwrap();
        let client = ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let server = ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.cert.der().clone()],
                PrivateKeyDer::try_from(cert.key_pair.serialize_der()).unwrap(),
            )
            .unwrap();
        *LOOPBACK_FIXTURE.lock() = Some((peers[0].port(), Arc::new(client)));
        let good_peer = peers[1];
        let responder = tokio::spawn(async move {
            let (socket, _) = b.accept().await.unwrap();
            let mut tls = TlsAcceptor::from(Arc::new(server))
                .accept(socket)
                .await
                .unwrap();
            assert_eq!(tls.get_ref().1.server_name(), Some(zone));
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(tls.read_u8().await.unwrap());
                assert!(request.len() < 2048);
            }
            let request = String::from_utf8(request).unwrap();
            assert!(request.contains("Host: kws2.alternate.example\r\n"));
            let key = request
                .lines()
                .find_map(|s| s.strip_prefix("Sec-WebSocket-Key: "))
                .unwrap();
            let accept = expected_ws_accept(key);
            tls.write_all(format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
            ).as_bytes()).await.unwrap();
            tls.flush().await.unwrap();
        });
        let start = Instant::now();
        let result = RESOLVED_ADDRESSES
            .scope(
                peers,
                ws_connect_cf(
                    "127.0.0.1",
                    host,
                    WS_PATH,
                    Duration::from_secs(1),
                    Some(zone),
                    true,
                    crate::trace::network(),
                ),
            )
            .await;
        eprintln!(
            "silent A + verified B: {:?}, error={:?}",
            start.elapsed(),
            result.as_ref().err()
        );
        assert_eq!(result.unwrap().peer, Some(good_peer));
        assert!(start.elapsed() < Duration::from_secs(1));
        responder.await.unwrap();
        let (mut socket, _) = a.accept().await.unwrap();
        let mut hello = Vec::new();
        tokio::time::timeout(Duration::from_secs(1), socket.read_to_end(&mut hello))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(hello.first(), Some(&22));
        assert!(tokio::time::timeout(Duration::from_millis(50), a.accept())
            .await
            .is_err());
    }

    #[tokio::test]
    async fn repeated_cf_timeouts_do_not_retry_the_same_full_sni_immediately() {
        let _loopback_lock = LOOPBACK_TEST_LOCK.lock().await;
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        struct FixtureGuard;
        impl Drop for FixtureGuard {
            fn drop(&mut self) {
                *LOOPBACK_FIXTURE.lock() = None;
            }
        }
        let _guard = FixtureGuard;
        *LOOPBACK_FIXTURE.lock() = Some((port, TLS_CONFIG.clone()));
        let epoch = crate::trace::network();
        for base in [
            "timeout-zone.example",
            "timeout-zone.example",
            "other-timeout-zone.example",
        ] {
            let host = format!("kws203.{base}");
            let result = ws_connect_cf(
                "127.0.0.1",
                &host,
                "/apiws",
                Duration::from_millis(60),
                Some(base),
                true,
                epoch,
            )
            .await;
            assert!(
                matches!(result, Err(WsError::Tls(error)) if error.kind() == std::io::ErrorKind::TimedOut)
            );
        }
        for _ in 0..5 {
            tokio::time::timeout(Duration::from_secs(1), listener.accept())
                .await
                .unwrap()
                .unwrap();
        }
        assert!(tokio::time::timeout(Duration::from_millis(80), listener.accept()).await.is_err(),
            "the same peer returned no TLS handshake in either mode and must skip the second full-name retry");
    }

    #[tokio::test]
    async fn cross_dc_same_base_domain_and_concurrent_cf_timeouts_deduplicate_full_sni_retry() {
        let _loopback_lock = LOOPBACK_TEST_LOCK.lock().await;
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        struct FixtureGuard;
        impl Drop for FixtureGuard {
            fn drop(&mut self) {
                *LOOPBACK_FIXTURE.lock() = None;
            }
        }
        let _guard = FixtureGuard;
        *LOOPBACK_FIXTURE.lock() = Some((port, TLS_CONFIG.clone()));
        let epoch = crate::trace::change_network(1, 79001, true);

        // 1. Different kws<dc> subdomains of the SAME base zone on the same peer must share
        //    the full-SNI timeout cooldown: kws203 does base+full (2), kws1 does base only (1) => 3.
        for host in ["kws203.shared-zone.example", "kws1.shared-zone.example"] {
            let result = ws_connect_cf(
                "127.0.0.1",
                host,
                "/apiws",
                Duration::from_millis(60),
                Some("shared-zone.example"),
                true,
                epoch,
            )
            .await;
            assert!(
                matches!(result, Err(WsError::Tls(error)) if error.kind() == std::io::ErrorKind::TimedOut)
            );
        }
        for _ in 0..3 {
            tokio::time::timeout(Duration::from_secs(1), listener.accept())
                .await
                .unwrap()
                .unwrap();
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(80), listener.accept()).await.is_err(),
            "kws1 on the same base zone and peer must reuse the full-SNI timeout suppression from kws203"
        );

        // 2. Three concurrent base-SNI timeouts on the same base zone + peer must run at most
        //    ONE in-flight full-SNI retry (3 base + 1 full = 4 accepts, not 6).
        let (r1, r2, r3) = tokio::join!(
            ws_connect_cf(
                "127.0.0.1",
                "kws2.burst-zone.example",
                "/apiws",
                Duration::from_millis(80),
                Some("burst-zone.example"),
                true,
                epoch
            ),
            ws_connect_cf(
                "127.0.0.1",
                "kws2.burst-zone.example",
                "/apiws",
                Duration::from_millis(80),
                Some("burst-zone.example"),
                true,
                epoch
            ),
            ws_connect_cf(
                "127.0.0.1",
                "kws2.burst-zone.example",
                "/apiws",
                Duration::from_millis(80),
                Some("burst-zone.example"),
                true,
                epoch
            ),
        );
        assert!(matches!(r1, Err(WsError::Tls(_))));
        assert!(matches!(r2, Err(WsError::Tls(_))));
        assert!(matches!(r3, Err(WsError::Tls(_))));
        let mut accepted = 0usize;
        while let Ok(Ok(_)) =
            tokio::time::timeout(Duration::from_millis(80), listener.accept()).await
        {
            accepted += 1;
        }
        assert_eq!(
            accepted, 4,
            "concurrent base-SNI timeouts must deduplicate the full-SNI retry (expected 4 accepts, got {accepted})"
        );
    }

    #[tokio::test]
    async fn cf_sni_split_sends_base_domain_sni_verifies_cert_and_preserves_kws_http_host() {
        let _loopback_lock = LOOPBACK_TEST_LOCK.lock().await;
        let cert = rcgen::generate_simple_self_signed(vec![
            "cf-zone.example".to_string(),
            "kws203.cf-zone.example".to_string(),
        ])
        .unwrap();
        let full_only_cert =
            rcgen::generate_simple_self_signed(vec!["kws203.cf-zone.example".to_string()]).unwrap();
        let full_only_der = CertificateDer::from(full_only_cert.cert.der().to_vec());
        let cert_der = CertificateDer::from(cert.cert.der().to_vec());
        let key_der = PrivateKeyDer::try_from(cert.key_pair.serialize_der()).unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let server_cfg = Arc::new(
            ServerConfig::builder_with_provider(provider.clone())
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(vec![cert_der.clone()], key_der)
                .unwrap(),
        );
        let mut trusted_roots = RootCertStore::empty();
        trusted_roots.add(cert_der).unwrap();
        trusted_roots.add(full_only_der.clone()).unwrap();
        let trusted_client_cfg = Arc::new(
            ClientConfig::builder_with_provider(provider.clone())
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_root_certificates(trusted_roots)
                .with_no_client_auth(),
        );

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel::<(Option<String>, String)>();
        let srv_cfg = server_cfg.clone();
        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let start =
                tokio_rustls::LazyConfigAcceptor::new(rustls::server::Acceptor::default(), tcp)
                    .await
                    .unwrap();
            let observed_sni = start.client_hello().server_name().map(str::to_owned);
            let mut tls = start.into_stream(srv_cfg).await.unwrap();
            let mut buf = [0u8; 2048];
            let n = tls.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]);
            let host_hdr = req
                .lines()
                .find_map(|l| l.strip_prefix("Host: ").map(|v| v.trim().to_string()))
                .unwrap_or_default();
            let key = req
                .lines()
                .find_map(|l| {
                    l.strip_prefix("Sec-WebSocket-Key: ")
                        .map(|v| v.trim().to_string())
                })
                .unwrap();
            let accept = expected_ws_accept(&key);
            let resp = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\nSec-WebSocket-Protocol: binary\r\n\r\n"
            );
            tls.write_all(resp.as_bytes()).await.unwrap();
            tls.flush().await.unwrap();
            let _ = tx.send((observed_sni, host_hdr));

            // Echo one unmasked binary frame back to confirm live tunnel.
            let mut hdr = [0u8; 2];
            tls.read_exact(&mut hdr).await.unwrap();
            let len = (hdr[1] & 0x7f) as usize;
            let mut mask = [0u8; 4];
            tls.read_exact(&mut mask).await.unwrap();
            let mut payload = vec![0u8; len];
            tls.read_exact(&mut payload).await.unwrap();
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= mask[i % 4];
            }
            tls.write_all(&build_frame(OP_BINARY, &payload, false))
                .await
                .unwrap();
            tls.flush().await.unwrap();
        });

        struct FixtureGuard;
        impl Drop for FixtureGuard {
            fn drop(&mut self) {
                *LOOPBACK_FIXTURE.lock() = None;
            }
        }
        *LOOPBACK_FIXTURE.lock() = Some((addr.port(), trusted_client_cfg.clone()));
        let _guard = FixtureGuard;

        let ws = ws_connect_once_with_sni(
            "127.0.0.1",
            "kws203.cf-zone.example",
            "/apiws",
            Duration::from_secs(3),
            Some("cf-zone.example"),
            true,
        )
        .await
        .expect("verified base-domain SNI + kws203 HTTP Host upgrade must succeed");

        ws.send(b"cdn203-ok").await.unwrap();
        let echoed = ws.recv().await.unwrap();
        assert_eq!(echoed, b"cdn203-ok");
        let (observed_sni, host_hdr) = rx.await.unwrap();
        server.await.unwrap();
        assert_eq!(
            observed_sni.as_deref(),
            Some("cf-zone.example"),
            "TLS ClientHello SNI must be the base domain without kws203"
        );
        assert_eq!(
            host_hdr, "kws203.cf-zone.example",
            "HTTP Host header inside TLS must preserve kws203.<base-domain>"
        );

        let fallback_cfg = Arc::new(
            ServerConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(
                    vec![full_only_der],
                    PrivateKeyDer::try_from(full_only_cert.key_pair.serialize_der()).unwrap(),
                )
                .unwrap(),
        );
        for (reject_base_name, silent_alternate) in [(false, false), (true, false), (false, true)] {
            let fallback_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let fallback_port = fallback_listener.local_addr().unwrap().port();
            let fallback_cfg = fallback_cfg.clone();
            let fallback_server = tokio::spawn(async move {
                let (initial, _) = fallback_listener.accept().await.unwrap();
                let initial = tokio_rustls::LazyConfigAcceptor::new(
                    rustls::server::Acceptor::default(),
                    initial,
                )
                .await
                .unwrap();
                assert_eq!(
                    initial.client_hello().server_name(),
                    Some("cf-zone.example")
                );
                let _pending = if reject_base_name {
                    assert!(initial.into_stream(fallback_cfg.clone()).await.is_err());
                    None
                } else {
                    // Hold the first handshake open while waiting for the retry.
                    Some(initial)
                };
                let (retry, _) = fallback_listener.accept().await.unwrap();
                let retry = tokio_rustls::LazyConfigAcceptor::new(
                    rustls::server::Acceptor::default(),
                    retry,
                )
                .await
                .unwrap();
                assert_eq!(
                    retry.client_hello().server_name(),
                    Some("kws203.cf-zone.example")
                );
                let mut tls = retry.into_stream(fallback_cfg).await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    request.push(tls.read_u8().await.unwrap());
                    assert!(request.len() < 2048);
                }
                let request = String::from_utf8(request).unwrap();
                assert!(request.starts_with("GET /apiws HTTP/1.1\r\n"));
                assert!(request.contains("Host: kws203.cf-zone.example\r\n"));
                let key = request
                    .lines()
                    .find_map(|line| line.strip_prefix("Sec-WebSocket-Key: "))
                    .unwrap();
                let accept = expected_ws_accept(key);
                tls.write_all(format!(
                    "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\nSec-WebSocket-Protocol: binary\r\n\r\n"
                ).as_bytes()).await.unwrap();
            });
            *LOOPBACK_FIXTURE.lock() = Some((fallback_port, trusted_client_cfg.clone()));
            let fallback = ws_connect_cf(
                "127.0.0.1",
                "kws203.cf-zone.example",
                "/apiws",
                Duration::from_millis(if silent_alternate { 900 } else { 250 }),
                Some("cf-zone.example"),
                true,
                crate::trace::network(),
            );
            let fallback = if silent_alternate {
                // Both IPs stall on the base SNI. A still works with its full name.
                let second = TcpListener::bind(("127.0.0.2", 0)).await.unwrap();
                let peers = vec![
                    SocketAddr::from(([127, 0, 0, 1], fallback_port)),
                    second.local_addr().unwrap(),
                ];
                let result = RESOLVED_ADDRESSES.scope(peers, fallback).await;
                let (mut socket, _) = tokio::time::timeout(Duration::from_secs(1), second.accept())
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(socket.read_u8().await.unwrap(), 22);
                result
            } else {
                fallback.await
            };
            assert!(
                fallback.is_ok(),
                "an otherwise reachable CF peer must retry the full TLS name: {:?}",
                fallback.err()
            );
            fallback_server.await.unwrap();
        }

        // An untrusted certificate must be rejected without reopening the connection.
        let listener2 = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let srv_cfg2 = server_cfg.clone();
        let server2 = tokio::spawn(async move {
            let (tcp, _) = listener2.accept().await.unwrap();
            let _ = TlsAcceptor::from(srv_cfg2).accept(tcp).await;
            assert!(
                tokio::time::timeout(Duration::from_millis(300), listener2.accept())
                    .await
                    .is_err()
            );
        });
        *LOOPBACK_FIXTURE.lock() = Some((addr2.port(), TLS_CONFIG.clone()));
        let err = ws_connect_cf(
            "127.0.0.1",
            "kws203.cf-zone.example",
            "/apiws",
            Duration::from_secs(3),
            Some("cf-zone.example"),
            true,
            crate::trace::network(),
        )
        .await
        .err()
        .expect("untrusted SNI certificate must be rejected");
        let _ = server2.await;
        assert!(
            matches!(err, WsError::Tls(_)),
            "expected WsError::Tls for untrusted cert, got {err:?}"
        );
    }
}
