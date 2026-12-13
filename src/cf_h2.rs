//! Experimental Cloudflare HTTP/2 media transport.
//!
//! Protocol design follows Flowseal's `tg-ws-proxy` (`proxy/cf_h2.py`, MIT) and
//! `valnesfjord/tg-ws-proxy-rs` (`src/cf_h2.rs`, MIT):
//! - Connects over TLS/443 with strict certificate verification (webpki-roots)
//!   and requires negotiated ALPN `h2`.
//! - Strips MTProto client obfuscation (AES-CTR) and transport framing
//!   (Abridged / Intermediate / Padded Intermediate) and posts bare MTProto
//!   envelopes to `https://kws<dc>.<cf-domain>/api`.
//! - Multiplexes multiple media sessions onto a single HTTP/2 lane per
//!   `(network_epoch, host)` with bounded concurrency, bounded byte budgets,
//!   backpressure, timeouts, cancellation, one POST per client envelope, HTTP 429 cooldown,
//!   network-epoch invalidation, and idle lane eviction.

use crate::cfproxy::{default_cfproxy_domains, resolve_doh};
use crate::config::{
    route_mode, RouteMode, CFPROXY_ENABLED, PROTO_ABRIDGED_INT, PROTO_INTERMEDIATE_INT,
    PROTO_PADDED_INTERMEDIATE_INT,
};
use crate::crypto::TrackedStream;
use crate::dial;
use crate::routing::FailureClass;
use crate::trace;
use bytes::Bytes;
use futures_util::stream::FuturesUnordered;
use futures_util::StreamExt;
use h2::client::SendRequest;
use http::{Method, Request, StatusCode};
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use rustls_pki_types::ServerName;
use std::collections::HashMap;
use std::future::poll_fn;
use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use tokio_util::sync::CancellationToken;

pub const MAX_PACKET: usize = 4 * 1024 * 1024;
const MAX_PLAIN_PADDING: usize = 256;
const LANE_MAX_REQUESTS: usize = 32;
const LANE_MAX_BYTES: usize = 16 * 1024 * 1024;
const CHANNEL_MAX_REQUESTS: usize = 8;
const STREAM_RECEIVE_WINDOW: u32 = 256 * 1024;
const CONNECTION_RECEIVE_WINDOW: u32 = 2 * 1024 * 1024;
const UPLOAD_CHUNK_SIZE: usize = 16 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const PREFLIGHT_TIMEOUT: Duration = Duration::from_secs(2);
const TOTAL_OPEN_BUDGET: Duration = Duration::from_secs(4);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(65);
const DOMAIN_FAIL_COOLDOWN: Duration = Duration::from_secs(30);
const DOMAIN_MAX_COOLDOWN: Duration = Duration::from_secs(120);
const IDLE_LANE_TTL: Duration = Duration::from_secs(90);
const MAX_H2_SLOTS: usize = 8;
const AUTO_OPEN_BUDGET: Duration = Duration::from_secs(2);

/// Legacy manual control. Managed modes allow compatible media only.
pub static CF_H2_MEDIA_ENABLED: AtomicBool = AtomicBool::new(false);

pub fn h2_media_enabled() -> bool {
    (route_mode() != RouteMode::Manual || CF_H2_MEDIA_ENABLED.load(Ordering::Relaxed))
        && CFPROXY_ENABLED.load(Ordering::Relaxed)
}

pub fn set_h2_media_enabled(enabled: bool) {
    CF_H2_MEDIA_ENABLED.store(enabled, Ordering::Relaxed);
}

pub fn is_supported_media_proto(proto_int: u32) -> bool {
    matches!(
        proto_int,
        PROTO_ABRIDGED_INT | PROTO_INTERMEDIATE_INT | PROTO_PADDED_INTERMEDIATE_INT
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum H2Error {
    RateLimited { retry_after: Option<Duration> },
    Timeout(String),
    Tls(String),
    AlpnMismatch(String),
    HttpStatus(u16),
    Transport(String),
    InvalidPacket(String),
    BudgetExhausted,
    Closed,
    Cancelled,
    NetworkChanged,
}

impl H2Error {
    pub(crate) fn failure_class(&self) -> FailureClass {
        match self {
            H2Error::Timeout(label) if label == "client_read" || label == "client_write" => {
                FailureClass::None
            }
            H2Error::Timeout(_) => FailureClass::Timeout,
            H2Error::Tls(_) | H2Error::AlpnMismatch(_) => FailureClass::Tls,
            H2Error::RateLimited { .. } | H2Error::HttpStatus(_) => FailureClass::Other,
            H2Error::Transport(_) | H2Error::Closed => FailureClass::Tcp,
            H2Error::InvalidPacket(_) | H2Error::BudgetExhausted => FailureClass::Transport,
            H2Error::Cancelled | H2Error::NetworkChanged => FailureClass::None,
        }
    }
}

impl std::fmt::Display for H2Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            H2Error::RateLimited { retry_after } => {
                write!(f, "http2_429(retry_after={retry_after:?})")
            }
            H2Error::Timeout(s) => write!(f, "http2_timeout({s})"),
            H2Error::Tls(s) => write!(f, "http2_tls({s})"),
            H2Error::AlpnMismatch(s) => write!(f, "http2_alpn({s})"),
            H2Error::HttpStatus(code) => write!(f, "http2_status({code})"),
            H2Error::Transport(s) => write!(f, "http2_transport({s})"),
            H2Error::InvalidPacket(s) => write!(f, "http2_packet({s})"),
            H2Error::BudgetExhausted => write!(f, "http2_budget_exhausted"),
            H2Error::Closed => write!(f, "http2_closed"),
            H2Error::Cancelled => write!(f, "http2_cancelled"),
            H2Error::NetworkChanged => write!(f, "http2_network_changed"),
        }
    }
}

fn public_h2_peer(address: &SocketAddr) -> bool {
    address.port() == 443 && crate::cfproxy::public_fallback_ip(address.ip())
}

#[cfg(test)]
#[test]
fn h2_dns_rejects_local_embedded_and_wrong_port_peers_before_tcp() {
    for peer in [
        "127.0.0.1:443",
        "10.0.0.1:443",
        "[::1]:443",
        "[::ffff:192.168.3.2]:443",
        "1.1.1.1:80",
    ] {
        assert!(!public_h2_peer(&peer.parse().unwrap()), "{peer}");
    }
    for peer in ["1.1.1.1:443", "[2606:4700:4700::1111]:443"] {
        assert!(public_h2_peer(&peer.parse().unwrap()), "{peer}");
    }
}

/// Strictly verifying TLS config for HTTP/2 over TLS/443 with ALPN `h2`.
/// Certificate verification is NEVER disabled.
pub fn verifying_h2_tls_config() -> Arc<rustls::ClientConfig> {
    static CONFIG: Lazy<Arc<rustls::ClientConfig>> = Lazy::new(|| {
        let mut root_store = rustls::RootCertStore::empty();
        root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut cfg = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("valid TLS versions")
            .with_root_certificates(root_store)
            .with_no_client_auth();
        cfg.alpn_protocols = vec![b"h2".to_vec()];
        Arc::new(cfg)
    });
    CONFIG.clone()
}

#[cfg(test)]
static H2_TEST_ENDPOINT: Mutex<Option<(SocketAddr, Arc<rustls::ClientConfig>)>> =
    parking_lot::const_mutex(None);

pub struct H2Lane {
    pub host: String,
    pub base_domain: String,
    pub epoch: u64,
    sender: SendRequest<Bytes>,
    driver: JoinHandle<()>,
    requests: Arc<Semaphore>,
    bytes: Arc<Semaphore>,
    active_sessions: AtomicUsize,
    last_used: Mutex<Instant>,
    failed_until: Mutex<Option<Instant>>,
    quality: Mutex<crate::routing::ResponseQuality>,
}

impl Drop for H2Lane {
    fn drop(&mut self) {
        self.driver.abort();
    }
}

struct ResetOnDrop {
    stream: h2::SendStream<Bytes>,
    armed: bool,
}

impl ResetOnDrop {
    fn new(stream: h2::SendStream<Bytes>) -> Self {
        Self {
            stream,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for ResetOnDrop {
    fn drop(&mut self) {
        if self.armed {
            self.stream.send_reset(h2::Reason::CANCEL);
        }
        // `self.stream` is always dropped normally so h2 releases its wired stream slot.
    }
}

struct ActiveSessionGuard(Arc<H2Lane>);
impl Drop for ActiveSessionGuard {
    fn drop(&mut self) {
        self.0.active_sessions.fetch_sub(1, Ordering::Relaxed);
        *self.0.last_used.lock() = Instant::now();
    }
}

struct Upload {
    bytes: Bytes,
    expected_res_pq_nonce: Option<[u8; 16]>,
    budget: OwnedSemaphorePermit,
}

struct Reply {
    bytes: Vec<u8>,
    expected_res_pq_nonce: Option<[u8; 16]>,
    latency_ms: u32,
    _budget: OwnedSemaphorePermit,
    _slot: OwnedSemaphorePermit,
}

impl H2Lane {
    pub fn is_alive(&self) -> bool {
        !self.driver.is_finished() && self.failed_until.lock().is_none()
    }

    pub fn is_idle_expired(&self, now: Instant) -> bool {
        self.active_sessions.load(Ordering::Relaxed) == 0
            && now.saturating_duration_since(*self.last_used.lock()) >= IDLE_LANE_TTL
    }

    pub fn active_sessions(&self) -> usize {
        self.active_sessions.load(Ordering::Relaxed)
    }

    pub fn touch(&self) {
        *self.last_used.lock() = Instant::now();
    }

    pub fn mark_failed(&self, cooldown: Duration) {
        let mut until = self.failed_until.lock();
        *until = (*until).max(Some(Instant::now() + cooldown));
    }

    async fn connect_domain(
        host: &str,
        base_domain: &str,
        epoch: u64,
        cancel: CancellationToken,
    ) -> Result<Arc<Self>, H2Error> {
        #[cfg(test)]
        if matches!(host, "kws203.test.local" | "kws2.test.local") {
            let local = H2_TEST_ENDPOINT.lock().clone();
            if let Some((addr, config)) = local {
                let lane =
                    connect_loopback_lane_for_test(addr, host, config, epoch, cancel.clone())
                        .await?;
                lane.prove_protocol(cancel).await?;
                return Ok(lane);
            }
        }
        let _dial_permit = dial::acquire(host, 2)
            .await
            .map_err(|_| H2Error::Transport("dial_busy".into()))?;
        trace::event(
            "h2_probe",
            format_args!("kind=CfH2Media phase=dns secure=true port=443"),
        );
        let addrs: Vec<SocketAddr> = match tokio::select! {
            _ = cancel.cancelled() => return Err(H2Error::Cancelled),
            _ = trace::network_changed(epoch) => return Err(H2Error::NetworkChanged),
            res = timeout(CONNECT_TIMEOUT, tokio::net::lookup_host((host, 443))) => {
                match res {
                    Ok(Ok(iter)) => Ok(iter.filter(public_h2_peer).collect::<Vec<_>>()),
                    Ok(Err(e)) => Err(e.to_string()),
                    Err(_) => Err("dns_timeout".into()),
                }
            }
        } {
            Ok(list) if !list.is_empty() => list,
            _ => {
                let ip = resolve_doh(host)
                    .await
                    .ok_or_else(|| H2Error::Transport("dns_failed".into()))?;
                let ip_addr: std::net::IpAddr = ip
                    .parse()
                    .map_err(|_| H2Error::Transport("invalid_doh_ip".into()))?;
                let peer = SocketAddr::new(ip_addr, 443);
                if !public_h2_peer(&peer) {
                    return Err(H2Error::Transport("invalid_doh_ip".into()));
                }
                vec![peer]
            }
        };
        trace::event(
            "h2_probe",
            format_args!("kind=CfH2Media phase=tcp secure=true port=443"),
        );
        let tcp = tokio::select! {
            _ = cancel.cancelled() => return Err(H2Error::Cancelled),
            _ = trace::network_changed(epoch) => return Err(H2Error::NetworkChanged),
            res = timeout(CONNECT_TIMEOUT, dial::connect_addresses(&addrs)) => {
                res.map_err(|_| H2Error::Timeout("tcp_connect".into()))?
                    .map_err(|e| H2Error::Transport(e.to_string()))?
            }
        };
        let _ = tcp.set_nodelay(true);
        let lane = Self::handshake_over_tcp(
            tcp,
            host,
            base_domain,
            epoch,
            verifying_h2_tls_config(),
            cancel.clone(),
        )
        .await?;
        // Never pin a user's stream on the strength of ALPN or HEAD alone.
        // No client bytes have been consumed. A failure is safe to route around.
        lane.prove_protocol(cancel).await?;
        Ok(lane)
    }

    async fn prove_protocol(&self, cancel: CancellationToken) -> Result<(), H2Error> {
        let nonce = rand::random::<[u8; 16]>();
        let mut req = vec![0u8; 8];
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        let id = (now.as_secs() << 32) | (u64::from(now.subsec_micros()) << 12);
        req.extend_from_slice(&id.to_le_bytes());
        req.extend_from_slice(&20u32.to_le_bytes());
        req.extend_from_slice(&0xbe7e8ef1u32.to_le_bytes());
        req.extend_from_slice(&nonce);
        let upload = self.prepare(Bytes::from(req))?;
        trace::event(
            "h2_probe",
            format_args!("kind=CfH2Media phase=h2_post secure=true port=443"),
        );
        let reply = tokio::select! {
            biased;
            _=cancel.cancelled()=>return Err(H2Error::Cancelled),
            _=trace::network_changed(self.epoch)=>return Err(H2Error::NetworkChanged),
            result=timeout(PREFLIGHT_TIMEOUT,self.exchange(upload))=>result.map_err(|_|H2Error::Timeout("h2_proof".into()))??,
        };
        if classify_h2_reply(&reply.bytes, Some(&nonce)) != H2ReplyClass::VerifiedResPq {
            return Err(H2Error::InvalidPacket("h2_unverified_res_pq".into()));
        }
        self.touch();
        trace::event(
            "h2_probe",
            format_args!(
                "kind=CfH2Media secure=true port=443 reason=h2_verified ms={} verified=true",
                reply.latency_ms
            ),
        );
        Ok(())
    }

    async fn handshake_over_tcp(
        tcp: TcpStream,
        host: &str,
        base_domain: &str,
        epoch: u64,
        tls_config: Arc<rustls::ClientConfig>,
        cancel: CancellationToken,
    ) -> Result<Arc<Self>, H2Error> {
        let server_name = ServerName::try_from(host.to_string())
            .map_err(|e| H2Error::Tls(format!("invalid server name: {e}")))?;
        let connector = TlsConnector::from(tls_config);
        trace::event(
            "h2_probe",
            format_args!(
                "kind=CfH2Media phase=tls secure=true port=443 family={}",
                if tcp.peer_addr().is_ok_and(|peer| peer.is_ipv6()) {
                    "ipv6"
                } else {
                    "ipv4"
                }
            ),
        );
        let tls = tokio::select! {
            _ = cancel.cancelled() => return Err(H2Error::Cancelled),
            _ = trace::network_changed(epoch) => return Err(H2Error::NetworkChanged),
            res = timeout(CONNECT_TIMEOUT, connector.connect(server_name, tcp)) => {
                res.map_err(|_| H2Error::Timeout("tls_handshake".into()))?
                    .map_err(|e| H2Error::Tls(e.to_string()))?
            }
        };

        let negotiated = tls.get_ref().1.alpn_protocol();
        if negotiated != Some(b"h2".as_slice()) {
            return Err(H2Error::AlpnMismatch(
                negotiated
                    .map(|p| String::from_utf8_lossy(p).into_owned())
                    .unwrap_or_else(|| "none".into()),
            ));
        }

        trace::event(
            "h2_probe",
            format_args!("kind=CfH2Media phase=h2_preflight secure=true port=443"),
        );
        let (sender, connection) = tokio::select! {
            _ = cancel.cancelled() => return Err(H2Error::Cancelled),
            _ = trace::network_changed(epoch) => return Err(H2Error::NetworkChanged),
            res = timeout(
                CONNECT_TIMEOUT,
                h2::client::Builder::new()
                    .initial_window_size(STREAM_RECEIVE_WINDOW)
                    .initial_connection_window_size(CONNECTION_RECEIVE_WINDOW)
                    .max_concurrent_streams(0)
                    .max_header_list_size(16 * 1024)
                    .enable_push(false)
                    .handshake(tls),
            ) => {
                res.map_err(|_| H2Error::Timeout("h2_handshake".into()))?
                    .map_err(|e| H2Error::Transport(e.to_string()))?
            }
        };

        let lane = Arc::new(Self {
            host: host.to_string(),
            base_domain: base_domain.to_string(),
            epoch,
            sender,
            driver: tokio::spawn(async move {
                let _ = connection.await;
            }),
            requests: Arc::new(Semaphore::new(LANE_MAX_REQUESTS)),
            bytes: Arc::new(Semaphore::new(LANE_MAX_BYTES)),
            active_sessions: AtomicUsize::new(0),
            last_used: Mutex::new(Instant::now()),
            failed_until: Mutex::new(None),
            quality: Mutex::new(crate::routing::ResponseQuality::default()),
        });

        if route_mode() == RouteMode::Manual {
            lane.preflight(cancel).await?;
        }
        Ok(lane)
    }

    fn build_request(&self, method: Method) -> http::request::Builder {
        Request::builder()
            .method(method)
            .uri(format!("https://{}/api", self.host))
    }

    async fn preflight(&self, cancel: CancellationToken) -> Result<(), H2Error> {
        let mut sender = tokio::select! {
            _ = cancel.cancelled() => return Err(H2Error::Cancelled),
            _ = trace::network_changed(self.epoch) => return Err(H2Error::NetworkChanged),
            res = timeout(PREFLIGHT_TIMEOUT, self.sender.clone().ready()) => {
                res.map_err(|_| H2Error::Timeout("h2_preflight_ready".into()))?
                    .map_err(|e| H2Error::Transport(e.to_string()))?
            }
        };
        let request = self
            .build_request(Method::HEAD)
            .body(())
            .map_err(|e| H2Error::Transport(e.to_string()))?;
        let (response, _) = sender
            .send_request(request, true)
            .map_err(|e| H2Error::Transport(e.to_string()))?;
        let resp = tokio::select! {
            _ = cancel.cancelled() => return Err(H2Error::Cancelled),
            _ = trace::network_changed(self.epoch) => return Err(H2Error::NetworkChanged),
            res = timeout(PREFLIGHT_TIMEOUT, response) => {
                res.map_err(|_| H2Error::Timeout("h2_preflight_response".into()))?
                    .map_err(|e| H2Error::Transport(e.to_string()))?
            }
        };
        let status = resp.status();
        if status == StatusCode::TOO_MANY_REQUESTS {
            trace::event(
                "h2_failed",
                format_args!("kind=CfH2Media secure=true port=443 reason=rate_limited http=429"),
            );
            let retry_after = parse_retry_after(resp.headers());
            return Err(H2Error::RateLimited { retry_after });
        }
        // Telegram's /api endpoint may return 405/404/501 to HEAD while accepting POST.
        // Reject redirects, 403, and 5xx (other than 501).
        if status.is_redirection()
            || status == StatusCode::FORBIDDEN
            || (status.is_server_error() && status != StatusCode::NOT_IMPLEMENTED)
        {
            return Err(H2Error::HttpStatus(status.as_u16()));
        }
        self.touch();
        Ok(())
    }

    fn prepare(&self, bytes: Bytes) -> Result<Upload, H2Error> {
        let count = u32::try_from(bytes.len()).map_err(|_| H2Error::BudgetExhausted)?;
        let budget = self
            .bytes
            .clone()
            .try_acquire_many_owned(count)
            .map_err(|_| H2Error::BudgetExhausted)?;
        let expected_res_pq_nonce = extract_req_pq_nonce(&bytes);
        Ok(Upload {
            bytes,
            expected_res_pq_nonce,
            budget,
        })
    }

    async fn post(
        self: Arc<Self>,
        upload: Upload,
        cancel: CancellationToken,
    ) -> Result<Reply, H2Error> {
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(H2Error::Cancelled),
            _ = trace::network_changed(self.epoch) => Err(H2Error::NetworkChanged),
            res = timeout(REQUEST_TIMEOUT, self.exchange(upload)) => {
                match res {
                    Ok(inner) => inner,
                    Err(_) => Err(H2Error::Timeout("h2_post".into())),
                }
            }
        };
        let result = result.and_then(|reply| {
            if route_mode() != RouteMode::Manual {
                let class = classify_h2_reply(&reply.bytes, reply.expected_res_pq_nonce.as_ref());
                if (reply.expected_res_pq_nonce.is_some() && class != H2ReplyClass::VerifiedResPq)
                    || matches!(class, H2ReplyClass::BinaryBody | H2ReplyClass::Empty)
                {
                    // There is no safe way to poll again with an opaque body.
                    // Fail the session and let the client decide what to retry.
                    return Err(H2Error::InvalidPacket("h2_reply_shape".into()));
                }
                if self.quality.lock().observe(
                    None,
                    reply.latency_ms,
                    Instant::now(),
                    Duration::from_secs(20),
                ) {
                    // New sessions will try a different path. Already pinned
                    // sessions keep their own Arc and finish on this connection.
                    self.mark_failed(DOMAIN_FAIL_COOLDOWN);
                    GLOBAL_H2_POOL.record_domain_failure(self.epoch, &self.host, None);
                    trace::event(
                        "quality_degraded",
                        format_args!("kind=CfH2Media reason=slow_replies"),
                    );
                }
            }
            Ok(reply)
        });
        match &result {
            Ok(_) => self.touch(),
            Err(H2Error::RateLimited { retry_after }) => {
                // Isolate HTTP/2 429 strictly to H2: never poison CF WebSocket (WSS/443 or WS/80).
                let cooldown = retry_after.unwrap_or(DOMAIN_FAIL_COOLDOWN);
                self.mark_failed(cooldown);
                GLOBAL_H2_POOL.record_domain_failure(self.epoch, &self.host, Some(cooldown));
            }
            Err(H2Error::Cancelled | H2Error::NetworkChanged | H2Error::BudgetExhausted) => {}
            Err(_) => {
                self.mark_failed(DOMAIN_FAIL_COOLDOWN);
                GLOBAL_H2_POOL.record_domain_failure(self.epoch, &self.host, None);
            }
        }
        result
    }

    async fn exchange(&self, upload: Upload) -> Result<Reply, H2Error> {
        let Upload {
            bytes: mut body,
            expected_res_pq_nonce,
            budget: upload_budget,
        } = upload;
        let slot = timeout(CONNECT_TIMEOUT, self.requests.clone().acquire_owned())
            .await
            .map_err(|_| H2Error::BudgetExhausted)?
            .map_err(|_| H2Error::Closed)?;
        let request = self
            .build_request(Method::POST)
            .header("content-type", "application/octet-stream")
            .header("accept-encoding", "identity")
            .header("content-length", body.len())
            .body(())
            .map_err(|e| H2Error::Transport(e.to_string()))?;
        let mut sender = self
            .sender
            .clone()
            .ready()
            .await
            .map_err(|e| H2Error::Transport(e.to_string()))?;
        let (response, stream) = sender
            .send_request(request, false)
            .map_err(|e| H2Error::Transport(e.to_string()))?;
        let mut stream = ResetOnDrop::new(stream);
        while !body.is_empty() {
            stream
                .stream
                .reserve_capacity(body.len().min(UPLOAD_CHUNK_SIZE));
            let capacity = poll_fn(|cx| stream.stream.poll_capacity(cx))
                .await
                .ok_or(H2Error::Closed)?
                .map_err(|e| H2Error::Transport(e.to_string()))?;
            let take = capacity.min(body.len()).min(UPLOAD_CHUNK_SIZE);
            if take == 0 {
                continue;
            }
            let chunk = body.split_to(take);
            stream
                .stream
                .send_data(chunk, body.is_empty())
                .map_err(|e| H2Error::Transport(e.to_string()))?;
        }
        drop(upload_budget);

        let sent_at = Instant::now();
        let response = response
            .await
            .map_err(|e| H2Error::Transport(e.to_string()))?;
        let status = response.status();
        if status == StatusCode::TOO_MANY_REQUESTS {
            trace::event(
                "h2_failed",
                format_args!("kind=CfH2Media secure=true port=443 reason=rate_limited http=429"),
            );
            return Err(H2Error::RateLimited {
                retry_after: parse_retry_after(response.headers()),
            });
        }
        if status != StatusCode::OK {
            trace::event(
                "h2_failed",
                format_args!(
                    "kind=CfH2Media secure=true port=443 phase=h2_post http={}",
                    status.as_u16()
                ),
            );
            return Err(H2Error::HttpStatus(status.as_u16()));
        }
        if response
            .headers()
            .get("content-encoding")
            .is_some_and(|v| v != "identity")
        {
            return Err(H2Error::InvalidPacket(
                "compressed HTTP/2 response unsupported".into(),
            ));
        }
        if response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| {
                let lower = ct.trim().to_ascii_lowercase();
                lower.starts_with("text/")
                    || lower.starts_with("application/json")
                    || lower.starts_with("application/xml")
            })
        {
            return Err(H2Error::InvalidPacket(
                "non-MTProto HTTP/2 content-type".into(),
            ));
        }
        let declared = response
            .headers()
            .get("content-length")
            .map(|v| {
                v.to_str()
                    .ok()
                    .and_then(|s| s.parse::<usize>().ok())
                    .ok_or_else(|| H2Error::InvalidPacket("invalid content-length".into()))
            })
            .transpose()?;
        if declared.is_some_and(|n| n > MAX_PACKET) {
            return Err(H2Error::InvalidPacket("response exceeds MAX_PACKET".into()));
        }

        let mut recv_body = response.into_body();
        let mut out = Vec::with_capacity(declared.unwrap_or(0).min(64 * 1024));
        let mut reply_budget = self
            .bytes
            .clone()
            .try_acquire_many_owned(0)
            .map_err(|_| H2Error::Closed)?;
        while let Some(chunk) = recv_body.data().await {
            let chunk = chunk.map_err(|e| H2Error::Transport(e.to_string()))?;
            if out.len() + chunk.len() > MAX_PACKET {
                return Err(H2Error::InvalidPacket(
                    "response body exceeds MAX_PACKET".into(),
                ));
            }
            let chunk_permits = self
                .bytes
                .clone()
                .try_acquire_many_owned(chunk.len() as u32)
                .map_err(|_| H2Error::BudgetExhausted)?;
            reply_budget.merge(chunk_permits);
            out.extend_from_slice(&chunk);
            recv_body
                .flow_control()
                .release_capacity(chunk.len())
                .map_err(|e| H2Error::Transport(e.to_string()))?;
        }
        if declared.is_some_and(|n| n != out.len()) || !out.len().is_multiple_of(4) {
            return Err(H2Error::InvalidPacket(format!(
                "invalid HTTP/2 MTProto response length: {}",
                out.len()
            )));
        }
        if out.len() == 4 {
            let code = i32::from_le_bytes([out[0], out[1], out[2], out[3]]);
            return Err(H2Error::Transport(format!(
                "mtproto_transport_error({code})"
            )));
        }
        if looks_like_html_or_text(&out) {
            return Err(H2Error::InvalidPacket(
                "HTML or text payload instead of MTProto".into(),
            ));
        }
        if !out.is_empty() && out.len() < 20 {
            return Err(H2Error::InvalidPacket(format!(
                "truncated HTTP/2 MTProto response length: {}",
                out.len()
            )));
        }
        // Disarm reset now that the full response completed cleanly.
        // `stream` drops normally here, releasing the h2 SendStream without RST_STREAM.
        stream.disarm();
        Ok(Reply {
            bytes: out,
            latency_ms: sent_at.elapsed().as_millis().min(u32::MAX as u128) as u32,
            expected_res_pq_nonce,
            _budget: reply_budget,
            _slot: slot,
        })
    }
}

fn looks_like_html_or_text(body: &[u8]) -> bool {
    if body.is_empty() {
        return false;
    }
    let trimmed = body
        .iter()
        .copied()
        .skip_while(|b| b.is_ascii_whitespace())
        .take(16)
        .collect::<Vec<u8>>();
    if trimmed.is_empty() {
        return false;
    }
    let lower = String::from_utf8_lossy(&trimmed).to_ascii_lowercase();
    lower.starts_with("<!doctype")
        || lower.starts_with("<html")
        || lower.starts_with("<?xml")
        || lower.starts_with("<head")
        || lower.starts_with("<body")
        || lower.starts_with("{\"error")
}

/// Extract the 16-byte nonce from an unencrypted client `req_pq` or `req_pq_multi`
/// MTProto message without modifying the payload.
pub(crate) fn extract_req_pq_nonce(packet: &[u8]) -> Option<[u8; 16]> {
    if packet.len() != 40 || packet[..8] != [0u8; 8] {
        return None;
    }
    let msg_id = u64::from_le_bytes(packet[8..16].try_into().ok()?);
    let msg_len = u32::from_le_bytes(packet[16..20].try_into().ok()?) as usize;
    if msg_id == 0 || msg_len != 20 {
        return None;
    }
    // req_pq_multi (0xbe7e8ef1) or req_pq (0x60469778)
    let ctor = u32::from_le_bytes(packet[20..24].try_into().ok()?);
    if ctor != 0xbe7e_8ef1 && ctor != 0x6046_9778 {
        return None;
    }
    let mut nonce = [0u8; 16];
    nonce.copy_from_slice(&packet[24..40]);
    Some(nonce)
}

/// Honest classification of an HTTP/2 200 response body according to what the
/// proxy can actually observe without possessing the user's MTProto auth key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum H2ReplyClass {
    /// HTTP 200 with empty body.
    Empty,
    /// HTTP 200 with binary body that is neither a verified `resPQ` nor a
    /// valid encrypted MTProto envelope (e.g., arbitrary 20-byte or 44-byte junk).
    BinaryBody,
    /// Structurally valid unencrypted MTProto envelope (`auth_key_id == 0`),
    /// but NOT a verified `resPQ` matching a client `req_pq` nonce.
    PlainEnvelopeUnverified,
    /// Structurally valid encrypted MTProto envelope (`auth_key_id != 0`,
    /// `msg_key` + AES-IGE 16-byte-aligned ciphertext). The proxy does not hold
    /// the user's auth key and therefore CANNOT claim cryptographic verification.
    OpaqueEncryptedEnvelope,
    /// Full unencrypted MTProto `resPQ` response whose 16-byte nonce matches
    /// the corresponding client `req_pq` / `req_pq_multi` request.
    VerifiedResPq,
}

#[cfg(test)]
impl H2ReplyClass {
    pub(crate) fn is_protocol_verified(self) -> bool {
        matches!(self, H2ReplyClass::VerifiedResPq)
    }
}

pub(crate) fn classify_h2_reply(
    body: &[u8],
    expected_res_pq_nonce: Option<&[u8; 16]>,
) -> H2ReplyClass {
    if body.is_empty() {
        return H2ReplyClass::Empty;
    }
    if body.len() < 20 || !body.len().is_multiple_of(4) || looks_like_html_or_text(body) {
        return H2ReplyClass::BinaryBody;
    }
    if body[..8] == [0u8; 8] {
        // Unencrypted MTProto message: validate exact header length first.
        let msg_id = u64::from_le_bytes(body[8..16].try_into().unwrap());
        let msg_len = u32::from_le_bytes(body[16..20].try_into().unwrap()) as usize;
        if msg_id == 0 || msg_len == 0 || !msg_len.is_multiple_of(4) || msg_len != body.len() - 20 {
            return H2ReplyClass::BinaryBody;
        }
        if let Some(nonce) = expected_res_pq_nonce {
            let mut framed = Vec::with_capacity(4 + body.len());
            framed.extend_from_slice(&(body.len() as u32).to_le_bytes());
            framed.extend_from_slice(body);
            if crate::proxy::reply_is_res_pq(&framed, nonce) {
                return H2ReplyClass::VerifiedResPq;
            }
        }
        H2ReplyClass::PlainEnvelopeUnverified
    } else {
        // Encrypted MTProto 2.0 envelope: auth_key_id(8) + msg_key(16) + N*16 bytes ciphertext (N >= 1).
        // Proxy has no auth key, so it can only report an opaque encrypted envelope, never verified.
        if body.len() >= 40 && (body.len() - 24).is_multiple_of(16) {
            H2ReplyClass::OpaqueEncryptedEnvelope
        } else {
            H2ReplyClass::BinaryBody
        }
    }
}

fn parse_retry_after(headers: &http::HeaderMap) -> Option<Duration> {
    let val = headers.get("retry-after")?.to_str().ok()?.trim();
    val.parse::<u64>()
        .ok()
        .map(|s| Duration::from_secs(s.clamp(1, 300)))
}

// ---------------------------------------------------------------------------
// H2 Pool: per-(epoch, host) lane multiplexing with idle cleanup & cooldown
// ---------------------------------------------------------------------------

#[derive(Default)]
struct LaneSlot {
    lane: Option<Arc<H2Lane>>,
    failed_until: Option<Instant>,
}

#[derive(Default)]
struct H2DomainState {
    failed_until: Option<Instant>,
    half_open_probing: bool,
    consecutive_failures: u32,
}

#[derive(Default)]
pub(crate) struct PoolState {
    highest_epoch: u64,
    open_after: HashMap<(u64, i32), Instant>,
    slots: HashMap<(u64, String), Arc<tokio::sync::Mutex<LaneSlot>>>,
    domain_health: HashMap<(u64, String), H2DomainState>,
}

struct H2DomainProbeGuard<'a> {
    pool: &'a H2Pool,
    key: (u64, String),
    active: bool,
}

impl<'a> Drop for H2DomainProbeGuard<'a> {
    fn drop(&mut self) {
        if self.active {
            let mut state = self.pool.state.lock();
            if let Some(entry) = state.domain_health.get_mut(&self.key) {
                entry.half_open_probing = false;
            }
        }
    }
}

pub struct H2Pool {
    state: Mutex<PoolState>,
}

impl Default for H2Pool {
    fn default() -> Self {
        Self::new()
    }
}

impl H2Pool {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(PoolState::default()),
        }
    }

    #[inline]
    fn epoch_gen(epoch: u64) -> u64 {
        epoch >> 3
    }

    /// Monotonic generation-fenced eviction: a stale sweep for epoch N never deletes
    /// slots belonging to a newer epoch N+1.
    pub fn evict_stale_epoch(&self, current_epoch: u64) {
        let mut state = self.state.lock();
        if current_epoch == u64::MAX {
            state.slots.clear();
            state.open_after.clear();
            state.domain_health.clear();
            state.highest_epoch = 0;
            return;
        }
        let cur_gen = Self::epoch_gen(current_epoch);
        let high_gen = Self::epoch_gen(state.highest_epoch);
        if cur_gen < high_gen {
            return;
        }
        if cur_gen > high_gen || state.highest_epoch == 0 {
            state.highest_epoch = current_epoch;
        }
        let keep_epoch = state.highest_epoch;
        let keep_gen = Self::epoch_gen(keep_epoch);
        state.open_after.retain(|(e, _), _| *e == keep_epoch);
        state
            .slots
            .retain(|(epoch, _), _| Self::epoch_gen(*epoch) > keep_gen || *epoch == keep_epoch);
        state
            .domain_health
            .retain(|(epoch, _), _| Self::epoch_gen(*epoch) > keep_gen || *epoch == keep_epoch);
    }

    fn try_admit_domain(
        &self,
        epoch: u64,
        base_domain: &str,
        now: Instant,
    ) -> Result<H2DomainProbeGuard<'_>, H2Error> {
        let key = (epoch, base_domain.to_ascii_lowercase());
        let mut state = self.state.lock();
        if Self::epoch_gen(epoch) < Self::epoch_gen(state.highest_epoch) {
            return Err(H2Error::NetworkChanged);
        }
        let mut acquired_probe = false;
        if let Some(entry) = state.domain_health.get_mut(&key) {
            if let Some(until) = entry.failed_until {
                if now < until {
                    return Err(H2Error::Transport("h2_domain_cooling".into()));
                }
                // Cooldown expired: allow exactly ONE controlled half-open probe.
                if entry.half_open_probing {
                    return Err(H2Error::Transport("h2_domain_probing".into()));
                }
                entry.half_open_probing = true;
                acquired_probe = true;
            }
        }
        Ok(H2DomainProbeGuard {
            pool: self,
            key,
            active: acquired_probe,
        })
    }

    pub(crate) fn record_domain_success(&self, epoch: u64, base_domain: &str) {
        let key = (epoch, base_domain.to_ascii_lowercase());
        let mut state = self.state.lock();
        state.domain_health.remove(&key);
    }

    pub(crate) fn record_domain_failure(
        &self,
        epoch: u64,
        base_domain: &str,
        explicit_cooldown: Option<Duration>,
    ) {
        let key = (epoch, base_domain.to_ascii_lowercase());
        let now = Instant::now();
        let mut state = self.state.lock();
        if Self::epoch_gen(epoch) < Self::epoch_gen(state.highest_epoch) {
            return;
        }
        if state.domain_health.len() >= 128 && !state.domain_health.contains_key(&key) {
            state.domain_health.retain(|(e, _), entry| {
                *e == epoch
                    && (entry.half_open_probing
                        || entry.failed_until.is_some_and(|until| until > now))
            });
            if state.domain_health.len() >= 128 {
                return;
            }
        }
        let entry = state.domain_health.entry(key).or_default();
        entry.half_open_probing = false;
        entry.consecutive_failures = entry.consecutive_failures.saturating_add(1).min(8);
        let backoff = explicit_cooldown.unwrap_or_else(|| {
            let shift = entry.consecutive_failures.saturating_sub(1).min(3);
            DOMAIN_FAIL_COOLDOWN
                .saturating_mul(1u32 << shift)
                .min(DOMAIN_MAX_COOLDOWN)
        });
        // An older concurrent failure must not shorten a server's Retry-After.
        entry.failed_until = entry.failed_until.max(Some(now + backoff));
    }

    #[cfg(test)]
    pub(crate) fn domain_cooldown_remaining(
        &self,
        epoch: u64,
        base_domain: &str,
        now: Instant,
    ) -> Duration {
        let key = (epoch, base_domain.to_ascii_lowercase());
        let state = self.state.lock();
        state
            .domain_health
            .get(&key)
            .and_then(|e| e.failed_until)
            .and_then(|u| u.checked_duration_since(now))
            .unwrap_or(Duration::ZERO)
    }

    pub fn prune_idle(&self, now: Instant) {
        let entries: Vec<_> = self
            .state
            .lock()
            .slots
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let mut dead_keys = Vec::new();
        for (key, slot_mutex) in entries {
            if let Ok(mut slot) = slot_mutex.try_lock() {
                if let Some(lane) = &slot.lane {
                    if !lane.is_alive() || lane.is_idle_expired(now) {
                        slot.lane = None;
                    }
                }
                let cooling = slot.failed_until.is_some_and(|u| u > now);
                if slot.lane.is_none() && !cooling {
                    dead_keys.push((key, slot_mutex.clone()));
                }
            }
        }
        if !dead_keys.is_empty() {
            let mut state = self.state.lock();
            for (key, expected_slot) in dead_keys {
                let should_remove = match state.slots.get(&key) {
                    Some(current_slot) if Arc::ptr_eq(current_slot, &expected_slot) => {
                        match current_slot.try_lock() {
                            Ok(slot) => {
                                let cooling = slot.failed_until.is_some_and(|u| u > now);
                                slot.lane.is_none() && !cooling
                            }
                            Err(_) => false,
                        }
                    }
                    _ => false,
                };
                if should_remove {
                    state.slots.remove(&key);
                }
            }
        }
    }

    pub fn active_connections(&self, epoch: u64) -> usize {
        let entries: Vec<_> = self
            .state
            .lock()
            .slots
            .iter()
            .filter(|((e, _), _)| *e == epoch)
            .map(|(_, v)| v.clone())
            .collect();
        let mut total = 0usize;
        for slot_mutex in entries {
            if let Ok(slot) = slot_mutex.try_lock() {
                if let Some(lane) = &slot.lane {
                    if lane.is_alive() {
                        total += lane.active_sessions();
                    }
                }
            }
        }
        total
    }

    fn has_live_lane(&self, epoch: u64, host: &str) -> bool {
        let slot = self
            .state
            .lock()
            .slots
            .get(&(epoch, host.to_string()))
            .cloned();
        slot.is_some_and(|slot| {
            slot.try_lock()
                .is_ok_and(|s| s.lane.as_ref().is_some_and(|lane| lane.is_alive()))
        })
    }

    pub fn active_lanes(&self, epoch: u64) -> usize {
        let entries: Vec<_> = self
            .state
            .lock()
            .slots
            .iter()
            .filter(|((e, _), _)| *e == epoch)
            .map(|(_, v)| v.clone())
            .collect();
        let mut total = 0usize;
        for slot_mutex in entries {
            if let Ok(slot) = slot_mutex.try_lock() {
                if let Some(lane) = &slot.lane {
                    if lane.is_alive() {
                        total += 1;
                    }
                }
            }
        }
        total
    }

    #[cfg(test)]
    pub(crate) fn lock_state_for_test(&self) -> parking_lot::MutexGuard<'_, PoolState> {
        self.state.lock()
    }

    pub async fn open_for_dc(
        &self,
        dc: i32,
        epoch: u64,
        cancel: CancellationToken,
    ) -> Result<Arc<H2Lane>, H2Error> {
        if cancel.is_cancelled() {
            return Err(H2Error::Cancelled);
        }
        if trace::network() != epoch {
            return Err(H2Error::NetworkChanged);
        }
        self.evict_stale_epoch(epoch);
        self.prune_idle(Instant::now());

        let signed_dc = -dc.abs();
        let mut domains = crate::balancer::BALANCER
            .read()
            .get_domains_for_dc(signed_dc);
        if domains.is_empty() {
            domains = default_cfproxy_domains();
        }
        if domains.is_empty() {
            return Err(H2Error::Transport("no_cf_domains".into()));
        }

        let managed = route_mode() != RouteMode::Manual;
        if managed {
            if !matches!(dc, 1..=5 | 203) {
                return Err(H2Error::InvalidPacket("unsupported_media_dc".into()));
            }
            let mut state = self.state.lock();
            if trace::network() != epoch || state.highest_epoch != epoch {
                return Err(H2Error::NetworkChanged);
            }
            // Avoid a cold probe per parallel media socket. A positive lane
            // may be reused right away, even while the next cold attempt waits.
            for domain in &domains {
                let key = (epoch, format!("kws{dc}.{domain}").to_ascii_lowercase());
                if let Some(slot) = state.slots.get(&key).and_then(|slot| slot.try_lock().ok()) {
                    if let Some(lane) = slot
                        .lane
                        .as_ref()
                        .filter(|lane| lane.is_alive() && !lane.is_idle_expired(Instant::now()))
                    {
                        if lane.requests.available_permits() == 0 {
                            return Err(H2Error::BudgetExhausted);
                        }
                        lane.touch();
                        return Ok(lane.clone());
                    }
                }
            }
            let now = Instant::now();
            let key = (epoch, dc);
            if state.open_after.get(&key).is_some_and(|until| now < *until) {
                return Err(H2Error::Transport("h2_domain_cooling".into()));
            }
            state.open_after.insert(key, now + DOMAIN_FAIL_COOLDOWN);
        }
        let deadline = tokio::time::Instant::now()
            + if managed {
                AUTO_OPEN_BUDGET
            } else {
                TOTAL_OPEN_BUDGET
            };
        let mut last_err = H2Error::Transport("no_h2_domain_available".into());
        // Try at most 2 domains per session within a strict TOTAL_OPEN_BUDGET (4s)
        // so unavailable H2 never adds 16s to media startup.
        for base_domain in domains.into_iter().take(2) {
            let remain = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remain.is_zero() {
                last_err = H2Error::Timeout("h2_preflight_budget".into());
                break;
            }
            let host = format!("kws{}.{base_domain}", dc.abs());
            let _domain_guard = match self.try_admit_domain(epoch, &host, Instant::now()) {
                Ok(g) => g,
                Err(H2Error::NetworkChanged) => return Err(H2Error::NetworkChanged),
                Err(err) => {
                    last_err = err;
                    continue;
                }
            };
            let open_started = Instant::now();
            let open_res = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(H2Error::Cancelled),
                _ = trace::network_changed(epoch) => Err(H2Error::NetworkChanged),
                res = timeout(remain, self.open_host(epoch, &host, &base_domain, cancel.clone())) => {
                    match res {
                        Ok(inner) => inner,
                        Err(_) => {
                            self.record_domain_failure(epoch, &host, None);
                            Err(H2Error::Timeout("h2_preflight_budget".into()))
                        }
                    }
                }
            };
            match open_res {
                Ok((lane, fresh_proof)) => {
                    if trace::network() != epoch {
                        return Err(H2Error::NetworkChanged);
                    }
                    self.record_domain_success(epoch, &host);
                    if fresh_proof {
                        record_h2_success(
                            epoch,
                            dc,
                            &host,
                            open_started.elapsed(),
                            &H2BridgeStats {
                                protocol_response_verified: true,
                                ..Default::default()
                            },
                        );
                    }
                    return Ok(lane);
                }
                Err(H2Error::Cancelled) => return Err(H2Error::Cancelled),
                Err(H2Error::NetworkChanged) => return Err(H2Error::NetworkChanged),
                Err(err) => {
                    last_err = err;
                }
            }
        }
        Err(last_err)
    }

    pub async fn open_host(
        &self,
        epoch: u64,
        host: &str,
        base_domain: &str,
        cancel: CancellationToken,
    ) -> Result<(Arc<H2Lane>, bool), H2Error> {
        let slot = {
            let mut state = self.state.lock();
            if Self::epoch_gen(epoch) < Self::epoch_gen(state.highest_epoch) {
                return Err(H2Error::NetworkChanged);
            }
            if Self::epoch_gen(epoch) > Self::epoch_gen(state.highest_epoch)
                || state.highest_epoch == 0
            {
                state.highest_epoch = epoch;
            }
            if state.slots.len() >= MAX_H2_SLOTS
                && !state
                    .slots
                    .contains_key(&(epoch, host.to_ascii_lowercase()))
            {
                return Err(H2Error::BudgetExhausted);
            }
            state
                .slots
                .entry((epoch, host.to_ascii_lowercase()))
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(LaneSlot::default())))
                .clone()
        };
        let mut guard = tokio::select! {
            _ = cancel.cancelled() => return Err(H2Error::Cancelled),
            _ = trace::network_changed(epoch) => return Err(H2Error::NetworkChanged),
            g = slot.lock() => g,
        };
        let now = Instant::now();
        let cooling = guard
            .failed_until
            .or_else(|| guard.lane.as_ref().and_then(|l| *l.failed_until.lock()));
        if cooling.is_some_and(|until| until > now) {
            return Err(H2Error::Transport("h2_domain_cooling".into()));
        }
        if let Some(lane) = &guard.lane {
            if lane.is_alive() {
                lane.touch();
                return Ok((lane.clone(), false));
            }
        }
        guard.lane = None;
        guard.failed_until = Some(now + CONNECT_TIMEOUT + DOMAIN_FAIL_COOLDOWN);
        match H2Lane::connect_domain(host, base_domain, epoch, cancel).await {
            Ok(lane) => {
                guard.failed_until = None;
                guard.lane = Some(lane.clone());
                Ok((lane, true))
            }
            Err(err) => {
                let cd = match &err {
                    H2Error::RateLimited { retry_after } => {
                        let d = retry_after.unwrap_or(DOMAIN_FAIL_COOLDOWN);
                        self.record_domain_failure(epoch, host, Some(d));
                        d
                    }
                    H2Error::Cancelled | H2Error::NetworkChanged => Duration::ZERO,
                    _ => {
                        self.record_domain_failure(epoch, host, None);
                        DOMAIN_FAIL_COOLDOWN
                    }
                };
                guard.failed_until = if cd.is_zero() {
                    None
                } else {
                    Some(Instant::now() + cd)
                };
                Err(err)
            }
        }
    }
}

pub static GLOBAL_H2_POOL: Lazy<H2Pool> = Lazy::new(H2Pool::new);

// ---------------------------------------------------------------------------
// Per-transport diagnostics for CfH2Media (never stores MTProto secrets)
// ---------------------------------------------------------------------------

#[derive(Default, Clone)]
struct H2DiagState {
    epoch: u64,
    last_dc: i32,
    last_host: String,
    last_failure: FailureClass,
    last_latency_ms: Option<u64>,
    last_protocol_response_at: Option<Instant>,
    verified_responses: u64,
    opaque_encrypted_replies: u64,
    http_binary_replies: u64,
    consecutive_failures: u32,
    cooldown_until: Option<Instant>,
}

static H2_DIAG: Lazy<Mutex<H2DiagState>> = Lazy::new(|| Mutex::new(H2DiagState::default()));

impl H2DiagState {
    fn select_route(&mut self, epoch: u64, dc: i32, host: &str) {
        if self.epoch != epoch || self.last_dc != dc || self.last_host != host {
            *self = Self {
                epoch,
                last_dc: dc,
                last_host: host.to_owned(),
                ..Default::default()
            };
        }
    }
}

pub(crate) fn record_h2_success(
    epoch: u64,
    dc: i32,
    host: &str,
    latency: Duration,
    stats: &H2BridgeStats,
) {
    // A verified synthetic preflight has no client packets. A plain EOF
    // without data or proof cannot clear a previous failure.
    if epoch != trace::network()
        || (stats.packets_received == 0 && !stats.protocol_response_verified)
    {
        return;
    }
    let mut diag = H2_DIAG.lock();
    diag.select_route(epoch, dc, host);
    diag.last_latency_ms = Some(latency.as_millis() as u64);
    diag.last_failure = FailureClass::None;
    diag.consecutive_failures = 0;
    diag.cooldown_until = None;
    diag.http_binary_replies = diag
        .http_binary_replies
        .saturating_add(stats.http_binary_replies);
    diag.opaque_encrypted_replies = diag
        .opaque_encrypted_replies
        .saturating_add(stats.opaque_encrypted_replies);
    if stats.protocol_response_verified {
        diag.last_protocol_response_at = Some(Instant::now());
        diag.verified_responses += 1;
    }
}

pub(crate) fn record_h2_failure(epoch: u64, dc: i32, host: &str, err: &H2Error) {
    let class = err.failure_class();
    if epoch != trace::network()
        || matches!(err, H2Error::BudgetExhausted | H2Error::Closed)
        || class == FailureClass::None
    {
        return;
    }
    let mut diag = H2_DIAG.lock();
    diag.select_route(epoch, dc, host);
    diag.last_failure = class;
    diag.consecutive_failures = diag.consecutive_failures.saturating_add(1);
    let cd = match err {
        H2Error::RateLimited { retry_after } => retry_after.unwrap_or(DOMAIN_FAIL_COOLDOWN),
        _ => DOMAIN_FAIL_COOLDOWN,
    };
    diag.cooldown_until = diag.cooldown_until.max(Some(Instant::now() + cd));
}

pub(crate) fn diagnostics_json(epoch: u64, now: Instant) -> serde_json::Value {
    let diag = H2_DIAG.lock().clone();
    let active = GLOBAL_H2_POOL.active_connections(epoch);
    let active_lanes = GLOBAL_H2_POOL.active_lanes(epoch);
    let same_epoch = diag.epoch == epoch;
    let cooldown_rem = if same_epoch {
        diag.cooldown_until
            .and_then(|u| u.checked_duration_since(now))
            .unwrap_or(Duration::ZERO)
    } else {
        Duration::ZERO
    };
    let cooldown_s = if cooldown_rem.is_zero() {
        0
    } else {
        cooldown_rem.as_secs().max(1)
    };
    let last_ok_age_s = if same_epoch {
        diag.last_protocol_response_at
            .map(|t| now.saturating_duration_since(t).as_secs())
    } else {
        None
    };
    let signed_dc = if same_epoch && diag.last_dc != 0 {
        -diag.last_dc.abs()
    } else {
        0
    };
    serde_json::json!({
        "transport": "CfH2Media",
        "port":443,
        "endpoint": if same_epoch && !diag.last_host.is_empty() { crate::trace::allowlisted_host(&diag.last_host) } else { "" },
        "enabled": h2_media_enabled(),
        "secure": true,
        "available": h2_media_enabled() && same_epoch && last_ok_age_s.is_some() && cooldown_rem.is_zero() && GLOBAL_H2_POOL.has_live_lane(epoch,&diag.last_host),
        "last_protocol_response_age_s": last_ok_age_s,
        "evidence_age_s": last_ok_age_s,
        "verified_responses": if same_epoch { diag.verified_responses } else { 0 },
        "opaque_encrypted_replies": if same_epoch { diag.opaque_encrypted_replies } else { 0 },
        "http_binary_replies": if same_epoch { diag.http_binary_replies } else { 0 },
        "verification_scope": "unencrypted_res_pq_only",
        "failure_class": if same_epoch { diag.last_failure.as_str() } else { "none" },
        "latency_ms": if same_epoch { diag.last_latency_ms } else { None },
        "cooldown_s": cooldown_s,
        "cooldown_ms": cooldown_rem.as_millis() as u64,
        "dc": if same_epoch { diag.last_dc } else { 0 },
        "signed_dc": signed_dc,
        "role": "media",
        "test": false,
        "epoch": epoch,
        "active_connections": active,
        "active_lanes": active_lanes,
    })
}

pub fn reset_h2_state() {
    GLOBAL_H2_POOL.evict_stale_epoch(u64::MAX);
    *H2_DIAG.lock() = H2DiagState::default();
}

// ---------------------------------------------------------------------------
// MTProto packet framing for HTTP transport (Abridged / Intermediate / Padded)
// ---------------------------------------------------------------------------

async fn read_plain<R: AsyncRead + Unpin>(
    reader: &mut R,
    decryptor: &mut TrackedStream,
    buf: &mut [u8],
) -> io::Result<()> {
    reader.read_exact(buf).await?;
    decryptor.xor(buf);
    Ok(())
}

async fn read_mtproto_packet<R: AsyncRead + Unpin>(
    reader: &mut R,
    decryptor: &mut TrackedStream,
    proto_int: u32,
    lane_bytes: &Arc<Semaphore>,
) -> Result<Upload, H2Error> {
    let mut header = [0u8; 4];
    let length = if proto_int == PROTO_ABRIDGED_INT {
        read_plain(reader, decryptor, &mut header[..1])
            .await
            .map_err(map_client_eof)?;
        let words = if (header[0] & 0x7f) == 0x7f {
            let mut ext = [0u8; 3];
            read_plain(reader, decryptor, &mut ext)
                .await
                .map_err(map_client_eof)?;
            (ext[0] as usize) | ((ext[1] as usize) << 8) | ((ext[2] as usize) << 16)
        } else {
            usize::from(header[0] & 0x7f)
        };
        words * 4
    } else {
        read_plain(reader, decryptor, &mut header)
            .await
            .map_err(map_client_eof)?;
        (u32::from_le_bytes(header) & 0x7fff_ffff) as usize
    };

    let max_len = if proto_int == PROTO_PADDED_INTERMEDIATE_INT {
        MAX_PACKET + MAX_PLAIN_PADDING
    } else {
        MAX_PACKET
    };
    if length < 24 || length > max_len {
        return Err(H2Error::InvalidPacket(format!(
            "packet length out of range: {length}"
        )));
    }

    // Reserve before allocating. A peer can advertise a large packet and
    // trickle its body. The permit follows this allocation through the queue.
    let budget = lane_bytes
        .clone()
        .try_acquire_many_owned(length as u32)
        .map_err(|_| H2Error::BudgetExhausted)?;
    let mut body = vec![0u8; length];
    // Only a declared, incomplete body holds lane capacity. A quiet connection
    // between packets should wait indefinitely. Reset the budget on each read.
    let mut offset = 0;
    while offset < length {
        let n = timeout(Duration::from_secs(15), reader.read(&mut body[offset..]))
            .await
            .map_err(|_| H2Error::Timeout("client_read".into()))?
            .map_err(map_client_eof)?;
        if n == 0 {
            return Err(H2Error::Closed);
        }
        offset += n;
    }
    decryptor.xor(&mut body);

    strip_mtproto_padding(&mut body, proto_int)?;
    let expected_res_pq_nonce = extract_req_pq_nonce(&body);
    Ok(Upload {
        bytes: Bytes::from(body),
        expected_res_pq_nonce,
        budget,
    })
}

fn map_client_eof(e: io::Error) -> H2Error {
    if e.kind() == io::ErrorKind::UnexpectedEof || e.kind() == io::ErrorKind::ConnectionReset {
        H2Error::Closed
    } else {
        H2Error::Transport(e.to_string())
    }
}

pub fn strip_mtproto_padding(body: &mut Vec<u8>, proto_int: u32) -> Result<(), H2Error> {
    if proto_int == PROTO_PADDED_INTERMEDIATE_INT {
        if body.len() < 24 {
            return Err(H2Error::InvalidPacket(
                "padded packet shorter than 24".into(),
            ));
        }
        let (packet_len, max_pad) = if body[..8] == [0u8; 8] {
            let msg_len = u32::from_le_bytes(body[16..20].try_into().unwrap()) as usize;
            let total = 20usize
                .checked_add(msg_len)
                .ok_or_else(|| H2Error::InvalidPacket("unencrypted length overflow".into()))?;
            (total, MAX_PLAIN_PADDING)
        } else {
            let aligned = 24 + ((body.len() - 24) / 16) * 16;
            (aligned, 15)
        };
        if packet_len < 24 || packet_len > body.len() || body.len() - packet_len > max_pad {
            return Err(H2Error::InvalidPacket(format!(
                "invalid padded frame={} packet={} max_pad={}",
                body.len(),
                packet_len,
                max_pad
            )));
        }
        body.truncate(packet_len);
    }
    if !body.len().is_multiple_of(4) || body.len() > MAX_PACKET {
        return Err(H2Error::InvalidPacket(format!(
            "invalid MTProto packet alignment/size: {}",
            body.len()
        )));
    }
    Ok(())
}

pub fn encode_mtproto_reply(body: &[u8], proto_int: u32) -> Result<Vec<u8>, H2Error> {
    if body.is_empty() || !body.len().is_multiple_of(4) || body.len() > MAX_PACKET {
        return Err(H2Error::InvalidPacket(format!(
            "invalid reply length: {}",
            body.len()
        )));
    }
    let mut out = Vec::with_capacity(body.len() + 4);
    if proto_int == PROTO_ABRIDGED_INT {
        let words = body.len() / 4;
        if words < 0x7f {
            out.push(words as u8);
        } else {
            out.push(0x7f);
            out.push((words & 0xff) as u8);
            out.push(((words >> 8) & 0xff) as u8);
            out.push(((words >> 16) & 0xff) as u8);
        }
    } else {
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    }
    out.extend_from_slice(body);
    Ok(out)
}

// ---------------------------------------------------------------------------
// Media session bridge over H2Lane
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Clone)]
pub struct H2BridgeStats {
    pub packets_sent: u64,
    pub packets_received: u64,
    pub bytes_up: u64,
    pub bytes_down: u64,
    pub http_binary_replies: u64,
    pub opaque_encrypted_replies: u64,
    pub protocol_response_verified: bool,
    pub first_response_ms: Option<u64>,
}

impl H2BridgeStats {
    fn record_reply(&mut self, reply: &Reply) {
        if self.first_response_ms.is_none()
            && matches!(
                classify_h2_reply(&reply.bytes, reply.expected_res_pq_nonce.as_ref()),
                H2ReplyClass::VerifiedResPq
                    | H2ReplyClass::OpaqueEncryptedEnvelope
                    | H2ReplyClass::PlainEnvelopeUnverified
            )
        {
            self.first_response_ms = Some(u64::from(reply.latency_ms));
            trace::event(
                "h2_response",
                format_args!(
                    "kind=CfH2Media secure=true port=443 delivered_bytes={} ms={} verified={}",
                    reply.bytes.len(),
                    reply.latency_ms,
                    classify_h2_reply(&reply.bytes, reply.expected_res_pq_nonce.as_ref())
                        == H2ReplyClass::VerifiedResPq
                ),
            );
        }
        self.packets_received += 1;
        self.bytes_down += reply.bytes.len() as u64;
        self.http_binary_replies += 1;
        if self.first_response_ms.is_some() {
            trace::mark_relay();
        }
        match classify_h2_reply(&reply.bytes, reply.expected_res_pq_nonce.as_ref()) {
            H2ReplyClass::VerifiedResPq => {
                self.protocol_response_verified = true;
            }
            H2ReplyClass::OpaqueEncryptedEnvelope => {
                self.opaque_encrypted_replies += 1;
            }
            H2ReplyClass::Empty
            | H2ReplyClass::BinaryBody
            | H2ReplyClass::PlainEnvelopeUnverified => {}
        }
    }
}

#[cfg(test)]
pub async fn bridge_h2_media<R, W>(
    client_read: R,
    client_write: W,
    lane: Arc<H2Lane>,
    proto_int: u32,
    clt_decryptor: TrackedStream,
    clt_encryptor: TrackedStream,
    cancel: CancellationToken,
) -> Result<H2BridgeStats, H2Error>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let mut stats = H2BridgeStats::default();
    bridge_h2_media_counted(
        client_read,
        client_write,
        lane,
        proto_int,
        clt_decryptor,
        clt_encryptor,
        cancel,
        &mut stats,
    )
    .await?;
    Ok(stats)
}

pub async fn bridge_h2_media_counted<R, W>(
    mut client_read: R,
    mut client_write: W,
    lane: Arc<H2Lane>,
    proto_int: u32,
    mut clt_decryptor: TrackedStream,
    mut clt_encryptor: TrackedStream,
    cancel: CancellationToken,
    stats: &mut H2BridgeStats,
) -> Result<(), H2Error>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    lane.active_sessions.fetch_add(1, Ordering::Relaxed);
    let _active_guard = ActiveSessionGuard(lane.clone());
    let epoch = lane.epoch;

    let (tx, mut rx) = mpsc::channel::<Upload>(2);
    let upload_lane = lane.clone();
    let upload_cancel = cancel.clone();

    let upload_task = async move {
        loop {
            let prepared = tokio::select! {
                _ = upload_cancel.cancelled() => return Err(H2Error::Cancelled),
                _ = trace::network_changed(epoch) => return Err(H2Error::NetworkChanged),
                res = read_mtproto_packet(&mut client_read, &mut clt_decryptor, proto_int,&upload_lane.bytes) => res?,
            };
            tokio::select! {
                _ = upload_cancel.cancelled() => return Err(H2Error::Cancelled),
                _ = trace::network_changed(epoch) => return Err(H2Error::NetworkChanged),
                res = tx.send(prepared) => {
                    res.map_err(|_| H2Error::Closed)?;
                }
            }
        }
    };

    let download_task = async move {
        let mut pending: FuturesUnordered<_> = FuturesUnordered::new();
        loop {
            tokio::select! {
                _ = cancel.cancelled() => return Err(H2Error::Cancelled),
                _ = trace::network_changed(epoch) => return Err(H2Error::NetworkChanged),
                maybe_pkt = rx.recv(), if pending.len() < CHANNEL_MAX_REQUESTS => {
                    let Some(upload) = maybe_pkt else {
                        // Client closed write half; drain any in-flight responses cleanly.
                        while let Some(reply_res) = pending.next().await {
                            let reply: Reply = reply_res?;
                            if !reply.bytes.is_empty() {
                                write_encoded_reply(
                                    &mut client_write,
                                    &mut clt_encryptor,
                                    &reply.bytes,
                                    proto_int,
                                    epoch,
                                    &cancel,
                                ).await?;
                                stats.record_reply(&reply);
                            }
                        }
                        return Ok(());
                    };
                    stats.packets_sent += 1;
                    stats.bytes_up += upload.bytes.len() as u64;
                    // Opaque MTProto cannot be retried safely here. The client
                    // owns retries after this request has left its connection.
                    pending.push(lane.clone().post(upload, cancel.clone()));
                }
                maybe_reply = pending.next(), if !pending.is_empty() => {
                    let reply = maybe_reply.unwrap()?;
                    if !reply.bytes.is_empty() {
                        write_encoded_reply(
                            &mut client_write,
                            &mut clt_encryptor,
                            &reply.bytes,
                            proto_int,
                            epoch,
                            &cancel,
                        ).await?;
                        stats.record_reply(&reply);
                    }
                }
            }
        }
    };

    tokio::pin!(upload_task);
    tokio::pin!(download_task);
    tokio::select! {
        up = &mut upload_task => {
            match up {
                Ok(()) | Err(H2Error::Closed) => download_task.await,
                Err(e) => Err(e),
            }
        }
        down = &mut download_task => down,
    }
}

async fn write_encoded_reply<W: AsyncWrite + Unpin>(
    writer: &mut W,
    encryptor: &mut TrackedStream,
    body: &[u8],
    proto_int: u32,
    epoch: u64,
    cancel: &CancellationToken,
) -> Result<(), H2Error> {
    let mut encoded = encode_mtproto_reply(body, proto_int)?;
    encryptor.xor(&mut encoded);
    tokio::select! {
        _ = cancel.cancelled() => Err(H2Error::Cancelled),
        _ = trace::network_changed(epoch) => Err(H2Error::NetworkChanged),
        res = timeout(REQUEST_TIMEOUT, crate::proxy::write_client_payload(writer, &encoded)) => {
            res.map_err(|_| H2Error::Timeout("client_write".into()))?
                .map_err(|_| H2Error::Closed)
        }
    }
}

/// Test-only helper to connect an H2Lane to a local loopback TLS server with a custom root cert.
#[cfg(test)]
pub(crate) async fn connect_loopback_lane_for_test(
    addr: SocketAddr,
    host: &str,
    tls_config: Arc<rustls::ClientConfig>,
    epoch: u64,
    cancel: CancellationToken,
) -> Result<Arc<H2Lane>, H2Error> {
    let tcp = TcpStream::connect(addr)
        .await
        .map_err(|e| H2Error::Transport(e.to_string()))?;
    let _ = tcp.set_nodelay(true);
    H2Lane::handshake_over_tcp(tcp, host, host, epoch, tls_config, cancel).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::new_aes_ctr;
    use http::Response;
    use rcgen::generate_simple_self_signed;
    use rustls_pki_types::{CertificateDer, PrivateKeyDer};
    use std::sync::atomic::AtomicU32;
    use tokio::io::{duplex, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio_rustls::TlsAcceptor;

    #[tokio::test]
    async fn encoded_reply_flushes_the_last_short_frame() {
        use futures_util::FutureExt;
        let (socket, mut peer) = duplex(64);
        let mut writer = tokio::io::BufWriter::with_capacity(64, socket);
        let cipher = || new_aes_ctr(&[1; 32], &[2; 16]);
        let body = [0x42; 12];
        write_encoded_reply(
            &mut writer,
            &mut cipher(),
            &body,
            PROTO_INTERMEDIATE_INT,
            trace::network(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let mut expected = encode_mtproto_reply(&body, PROTO_INTERMEDIATE_INT).unwrap();
        cipher().xor(&mut expected);
        let mut delivered = vec![0; expected.len()];
        peer.read_exact(&mut delivered)
            .now_or_never()
            .expect("reply not flushed")
            .unwrap();
        assert_eq!(delivered, expected);
    }

    #[tokio::test]
    async fn encoded_reply_reports_a_failed_flush() {
        let (socket, peer) = duplex(64);
        drop(peer);
        let mut writer = tokio::io::BufWriter::with_capacity(64, socket);
        let result = write_encoded_reply(
            &mut writer,
            &mut new_aes_ctr(&[1; 32], &[2; 16]),
            &[0x42; 12],
            PROTO_INTERMEDIATE_INT,
            trace::network(),
            &CancellationToken::new(),
        )
        .await;
        assert!(matches!(result, Err(H2Error::Closed)));
    }

    fn loopback_tls_pair(alpn_server: Vec<Vec<u8>>) -> (TlsAcceptor, Arc<rustls::ClientConfig>) {
        let cert = generate_simple_self_signed(vec![
            "kws2.test.local".to_string(),
            "kws203.test.local".to_string(),
        ])
        .unwrap();
        let cert_der = CertificateDer::from(cert.cert.der().to_vec());
        let key_der = PrivateKeyDer::try_from(cert.key_pair.serialize_der()).unwrap();

        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut server_cfg = rustls::ServerConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert_der.clone()], key_der)
            .unwrap();
        server_cfg.alpn_protocols = alpn_server;

        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert_der).unwrap();
        let mut client_cfg = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        client_cfg.alpn_protocols = vec![b"h2".to_vec()];

        (
            TlsAcceptor::from(Arc::new(server_cfg)),
            Arc::new(client_cfg),
        )
    }

    async fn spawn_mock_h2_server(
        acceptor: TlsAcceptor,
        delay: Duration,
        force_status: Option<StatusCode>,
        counter: Arc<AtomicU32>,
    ) -> SocketAddr {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                let counter = counter.clone();
                tokio::spawn(async move {
                    let Ok(tls) = acceptor.accept(tcp).await else {
                        return;
                    };
                    let Ok(mut conn) = h2::server::handshake(tls).await else {
                        return;
                    };
                    while let Some(Ok((req, mut respond))) = conn.accept().await {
                        let counter = counter.clone();
                        tokio::spawn(async move {
                            if req.method() == Method::HEAD {
                                let resp = Response::builder()
                                    .status(StatusCode::METHOD_NOT_ALLOWED)
                                    .body(())
                                    .unwrap();
                                let _ = respond.send_response(resp, true);
                                return;
                            }
                            counter.fetch_add(1, Ordering::Relaxed);
                            let mut body = req.into_body();
                            let mut payload = Vec::new();
                            while let Some(Ok(chunk)) = body.data().await {
                                payload.extend_from_slice(&chunk);
                                let _ = body.flow_control().release_capacity(chunk.len());
                            }
                            if !delay.is_zero() {
                                tokio::time::sleep(delay).await;
                            }
                            if let Some(status) = force_status {
                                let resp = Response::builder()
                                    .status(status)
                                    .header("retry-after", "5")
                                    .body(())
                                    .unwrap();
                                let _ = respond.send_response(resp, true);
                                return;
                            }

                            if let Some(nonce) = extract_req_pq_nonce(&payload) {
                                payload =
                                    crate::proxy::route_policy_tests::build_valid_res_pq_frame(
                                        &nonce,
                                    )[4..]
                                        .to_vec();
                            }
                            let resp = Response::builder()
                                .status(StatusCode::OK)
                                .header("content-length", payload.len())
                                .body(())
                                .unwrap();
                            if let Ok(mut send) = respond.send_response(resp, false) {
                                let _ = send.send_data(Bytes::from(payload), true);
                            }
                        });
                    }
                });
            }
        });
        addr
    }

    #[test]
    fn framing_roundtrip_abridged_intermediate_and_padded() {
        // Encrypted MTProto packet size is 24 + 16*k (40 bytes here).
        let payload = vec![0xAAu8; 40];
        for proto in [
            PROTO_ABRIDGED_INT,
            PROTO_INTERMEDIATE_INT,
            PROTO_PADDED_INTERMEDIATE_INT,
        ] {
            let encoded = encode_mtproto_reply(&payload, proto).unwrap();
            let mut dec = new_aes_ctr(&[0x11; 32], &[0x22; 16]);
            let mut enc = new_aes_ctr(&[0x11; 32], &[0x22; 16]);
            let mut wire = encoded.clone();
            enc.xor(&mut wire);
            let mut cursor = std::io::Cursor::new(wire);
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .unwrap();
            let budget = Arc::new(Semaphore::new(LANE_MAX_BYTES));
            let decoded = rt
                .block_on(read_mtproto_packet(&mut cursor, &mut dec, proto, &budget))
                .unwrap();
            assert_eq!(decoded.bytes.as_ref(), payload.as_slice());
            assert!(budget.available_permits() <= LANE_MAX_BYTES - payload.len());
            drop(decoded);
            assert_eq!(budget.available_permits(), LANE_MAX_BYTES);
        }
    }

    #[tokio::test]
    async fn h2_rejects_non_h2_alpn_and_untrusted_cert() {
        // 1. Server offers only http/1.1 -> ALPN rejected (fatal NoApplicationProtocol or AlpnMismatch)
        let (acceptor, client_cfg) = loopback_tls_pair(vec![b"http/1.1".to_vec()]);
        let counter = Arc::new(AtomicU32::new(0));
        let addr = spawn_mock_h2_server(acceptor, Duration::ZERO, None, counter).await;
        let err = connect_loopback_lane_for_test(
            addr,
            "kws2.test.local",
            client_cfg,
            trace::network(),
            CancellationToken::new(),
        )
        .await
        .err()
        .expect("must reject http/1.1 ALPN");
        assert!(
            matches!(err, H2Error::AlpnMismatch(_) | H2Error::Tls(_)),
            "got {err:?}"
        );

        // 2. Production verifying_h2_tls_config rejects self-signed cert
        let (acceptor2, _) = loopback_tls_pair(vec![b"h2".to_vec()]);
        let addr2 =
            spawn_mock_h2_server(acceptor2, Duration::ZERO, None, Arc::new(AtomicU32::new(0)))
                .await;
        let err2 = connect_loopback_lane_for_test(
            addr2,
            "kws2.test.local",
            verifying_h2_tls_config(),
            trace::network(),
            CancellationToken::new(),
        )
        .await
        .err()
        .expect("production TLS config must reject self-signed cert");
        assert!(matches!(err2, H2Error::Tls(_)), "got {err2:?}");
    }

    struct LoopbackGuard;
    impl Drop for LoopbackGuard {
        fn drop(&mut self) {
            *H2_TEST_ENDPOINT.lock() = None;
            reset_h2_state();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn h2_idle_client_keeps_lane_free_and_incomplete_body_returns_permit() {
        let (mut client, mut server) = tokio::io::duplex(128);
        let budget = Arc::new(Semaphore::new(MAX_PACKET));
        let copy = budget.clone();
        let cipher = || new_aes_ctr(&[0x11; 32], &[0x22; 16]);
        let task = tokio::spawn(async move {
            read_mtproto_packet(&mut server, &mut cipher(), PROTO_INTERMEDIATE_INT, &copy).await
        });
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(120)).await;
        assert!(!task.is_finished());
        assert_eq!(budget.available_permits(), MAX_PACKET);
        let mut hdr = (MAX_PACKET as u32).to_le_bytes();
        cipher().xor(&mut hdr);
        client.write_all(&hdr).await.unwrap();
        tokio::task::yield_now().await;
        assert_eq!(budget.available_permits(), 0);
        tokio::time::advance(Duration::from_secs(12)).await;
        client.write_all(&[1, 2]).await.unwrap();
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(5)).await;
        assert!(!task.is_finished());
        tokio::time::advance(Duration::from_secs(16)).await;
        let err = task.await.unwrap().err().unwrap();
        assert_eq!(err.failure_class(), FailureClass::None);
        assert!(matches!(err,H2Error::Timeout(s) if s=="client_read"));
        assert_eq!(budget.available_permits(), MAX_PACKET);
    }

    #[tokio::test]
    async fn adaptive_h2_reserves_upload_budget_before_waiting_for_body() {
        let budget = Arc::new(Semaphore::new(MAX_PACKET - 1));
        let cipher = || new_aes_ctr(&[0x11; 32], &[0x22; 16]);
        let mut header = (MAX_PACKET as u32).to_le_bytes();
        cipher().xor(&mut header);
        let mut cursor = std::io::Cursor::new(header);
        let result =
            read_mtproto_packet(&mut cursor, &mut cipher(), PROTO_INTERMEDIATE_INT, &budget).await;
        assert!(matches!(result, Err(H2Error::BudgetExhausted)));
        assert_eq!(budget.available_permits(), MAX_PACKET - 1);
        budget.add_permits(1);
        cursor.set_position(0);
        let result =
            read_mtproto_packet(&mut cursor, &mut cipher(), PROTO_INTERMEDIATE_INT, &budget).await;
        assert!(matches!(result, Err(H2Error::Closed)));
        assert_eq!(budget.available_permits(), MAX_PACKET);
    }

    #[tokio::test]
    async fn adaptive_h2_empty_post_after_pin_fails_once_and_diagnostics_do_not_mix_routes() {
        let _mode = crate::config::TestRouteMode::new(RouteMode::Automatic);
        let _restore = LoopbackGuard;
        let (acceptor, cfg) = loopback_tls_pair(vec![b"h2".to_vec()]);
        let count = Arc::new(AtomicU32::new(0));
        let addr = spawn_mock_h2_server(
            acceptor,
            Duration::ZERO,
            Some(StatusCode::OK),
            count.clone(),
        )
        .await;
        let cancel = CancellationToken::new();
        let epoch = trace::network();
        let host = "kws2.test.local";
        let lane = connect_loopback_lane_for_test(addr, host, cfg, epoch, cancel.clone())
            .await
            .unwrap();
        let upload = lane.prepare(Bytes::from(vec![0x11; 40])).unwrap();
        assert!(matches!(
            lane.clone().post(upload, cancel).await,
            Err(H2Error::InvalidPacket(_))
        ));
        assert!(!lane.is_alive());
        assert_eq!(count.load(Ordering::Relaxed), 1);
        record_h2_success(
            epoch,
            2,
            host,
            Duration::from_millis(10),
            &H2BridgeStats {
                protocol_response_verified: true,
                ..Default::default()
            },
        );
        record_h2_failure(epoch, 203, "", &H2Error::Timeout("session_budget".into()));
        record_h2_success(
            epoch,
            2,
            host,
            Duration::from_secs(8),
            &H2BridgeStats::default(),
        );
        let diag = diagnostics_json(epoch, Instant::now());
        assert_eq!(diag["dc"], 203);
        assert_eq!(diag["endpoint"], "");
        assert_eq!(diag["verified_responses"], 0);
        assert!(diag["last_protocol_response_age_s"].is_null());
        assert_eq!(diag["failure_class"], FailureClass::Timeout.as_str());
        assert_eq!(diag["available"], false);
    }

    #[tokio::test]
    async fn adaptive_h2_rejects_empty_post_and_continues_to_working_media_ws_without_losing_buffered_bytes(
    ) {
        let _mode = crate::config::TestRouteMode::new(RouteMode::Automatic);
        let _restore = LoopbackGuard;
        let (acceptor, cfg) = loopback_tls_pair(vec![b"h2".to_vec()]);
        let count = Arc::new(AtomicU32::new(0));
        let addr = spawn_mock_h2_server(
            acceptor,
            Duration::ZERO,
            Some(StatusCode::OK),
            count.clone(),
        )
        .await;
        *H2_TEST_ENDPOINT.lock() = Some((addr, cfg));
        crate::proxy::route_policy_tests::cold_fallback(2, true).await;
        assert_eq!(count.load(Ordering::Relaxed), 1);
        assert!(
            GLOBAL_H2_POOL.domain_cooldown_remaining(
                trace::network(),
                "kws203.test.local",
                Instant::now()
            ) > Duration::ZERO
        );
        assert_eq!(
            GLOBAL_H2_POOL.domain_cooldown_remaining(
                trace::network(),
                "kws2.test.local",
                Instant::now()
            ),
            Duration::ZERO
        );
    }

    #[tokio::test]
    async fn adaptive_h2_requires_verified_post_multiplexes_and_cancels_the_old_lane() {
        let _mode = crate::config::TestRouteMode::new(RouteMode::Automatic);
        let _restore = LoopbackGuard;
        let (acceptor, cfg) = loopback_tls_pair(vec![b"h2".to_vec()]);
        let count = Arc::new(AtomicU32::new(0));
        let addr = spawn_mock_h2_server(acceptor, Duration::ZERO, None, count.clone()).await;
        *H2_TEST_ENDPOINT.lock() = Some((addr, cfg));
        let epoch = trace::change_network(2, 9711, true);
        let pool = H2Pool::new();
        let host = "kws2.test.local";
        let cancel = CancellationToken::new();
        let (lane, fresh) = pool
            .open_host(epoch, host, "test.local", cancel.clone())
            .await
            .unwrap();
        let (second, reused_proof) = pool
            .open_host(epoch, host, "test.local", cancel.clone())
            .await
            .unwrap();
        assert!(fresh && !reused_proof);
        assert!(Arc::ptr_eq(&lane, &second));
        assert_eq!(
            count.load(Ordering::Relaxed),
            1,
            "a warm lane reuses its proof"
        );
        let opaque = Bytes::from(vec![0x11; 40]);
        let upload = lane.prepare(opaque.clone()).unwrap();
        let reply = lane.clone().post(upload, cancel.clone()).await.unwrap();
        assert_eq!(reply.bytes, opaque);
        drop(reply);
        let (client, proxy) = duplex(128);
        let (r, w) = tokio::io::split(proxy);
        let cipher = || new_aes_ctr(&[0x11; 32], &[0x22; 16]);
        let bridge = tokio::spawn(bridge_h2_media(
            r,
            w,
            second,
            PROTO_PADDED_INTERMEDIATE_INT,
            cipher(),
            cipher(),
            cancel,
        ));
        tokio::task::yield_now().await;
        let current = trace::change_network(1, 9712, true);
        assert_eq!(
            timeout(Duration::from_secs(1), bridge)
                .await
                .unwrap()
                .unwrap()
                .unwrap_err(),
            H2Error::NetworkChanged
        );
        pool.evict_stale_epoch(current);
        assert_eq!(pool.active_lanes(epoch), 0);
        assert_eq!(lane.active_sessions(), 0);
        assert_eq!(lane.requests.available_permits(), LANE_MAX_REQUESTS);
        assert_eq!(lane.bytes.available_permits(), LANE_MAX_BYTES);
        assert_eq!(count.load(Ordering::Relaxed), 2);
        drop(client);
    }

    #[tokio::test]
    async fn adaptive_idle_never_reposts_an_opaque_packet() {
        let (acceptor, cfg) = loopback_tls_pair(vec![b"h2".to_vec()]);
        let count = Arc::new(AtomicU32::new(0));
        let addr = spawn_mock_h2_server(acceptor, Duration::ZERO, None, count.clone()).await;
        let cancel = CancellationToken::new();
        let lane = connect_loopback_lane_for_test(
            addr,
            "kws2.test.local",
            cfg,
            trace::network(),
            cancel.clone(),
        )
        .await
        .unwrap();
        let (mut client, proxy) = duplex(1024);
        let (r, w) = tokio::io::split(proxy);
        let cipher = || new_aes_ctr(&[1; 32], &[2; 16]);
        let bridge = tokio::spawn(bridge_h2_media(
            r,
            w,
            lane.clone(),
            PROTO_INTERMEDIATE_INT,
            cipher(),
            cipher(),
            cancel.clone(),
        ));
        let mut frame = encode_mtproto_reply(&[0x55; 40], PROTO_INTERMEDIATE_INT).unwrap();
        cipher().xor(&mut frame);
        client.write_all(&frame).await.unwrap();
        client.read_exact(&mut frame).await.unwrap();
        tokio::time::sleep(Duration::from_millis(1500)).await;
        cancel.cancel();
        assert_eq!(bridge.await.unwrap().unwrap_err(), H2Error::Cancelled);
        assert_eq!(count.load(Ordering::Relaxed), 1);
        assert_eq!(lane.requests.available_permits(), LANE_MAX_REQUESTS);
        assert_eq!(lane.bytes.available_permits(), LANE_MAX_BYTES);
    }
    #[tokio::test]
    async fn h2_media_upload_download_and_multiplexing() {
        let (acceptor, client_cfg) = loopback_tls_pair(vec![b"h2".to_vec()]);
        let counter = Arc::new(AtomicU32::new(0));
        let addr = spawn_mock_h2_server(acceptor, Duration::ZERO, None, counter.clone()).await;
        let lane = connect_loopback_lane_for_test(
            addr,
            "kws2.test.local",
            client_cfg,
            trace::network(),
            CancellationToken::new(),
        )
        .await
        .unwrap();

        // Multiplex 3 concurrent media sessions over the exact same H2Lane.
        let mut handles = Vec::new();
        for idx in 0..3u8 {
            let lane = lane.clone();
            handles.push(tokio::spawn(async move {
                let (mut client, proxy) = duplex(128 * 1024);
                let (pr, pw) = tokio::io::split(proxy);
                let key = [idx + 1; 32];
                let iv = [idx + 10; 16];
                let bridge = tokio::spawn(bridge_h2_media(
                    pr,
                    pw,
                    lane,
                    PROTO_INTERMEDIATE_INT,
                    new_aes_ctr(&key, &iv),
                    new_aes_ctr(&key, &iv),
                    CancellationToken::new(),
                ));

                let mut client_enc = new_aes_ctr(&key, &iv);
                let mut client_dec = new_aes_ctr(&key, &iv);
                let payload = vec![idx + 0x30; 64 * 1024];
                let mut frame = encode_mtproto_reply(&payload, PROTO_INTERMEDIATE_INT).unwrap();
                client_enc.xor(&mut frame);
                client.write_all(&frame).await.unwrap();
                client.shutdown().await.unwrap();

                let mut reply = vec![0u8; frame.len()];
                client.read_exact(&mut reply).await.unwrap();
                client_dec.xor(&mut reply);
                assert_eq!(&reply[4..], payload.as_slice());

                let stats = bridge.await.unwrap().unwrap();
                assert_eq!(stats.packets_sent, 1);
                assert_eq!(stats.packets_received, 1);
                assert_eq!(stats.http_binary_replies, 1);
                assert!(!stats.protocol_response_verified);
            }));
        }
        for h in handles {
            h.await.unwrap();
        }
        assert_eq!(counter.load(Ordering::Relaxed), 3);
        assert_eq!(lane.active_sessions(), 0);
    }

    #[tokio::test]
    async fn h2_handles_http_429_and_cancellation() {
        let (acceptor, client_cfg) = loopback_tls_pair(vec![b"h2".to_vec()]);
        let addr = spawn_mock_h2_server(
            acceptor,
            Duration::ZERO,
            Some(StatusCode::TOO_MANY_REQUESTS),
            Arc::new(AtomicU32::new(0)),
        )
        .await;
        let lane = connect_loopback_lane_for_test(
            addr,
            "kws2.test.local",
            client_cfg.clone(),
            trace::network(),
            CancellationToken::new(),
        )
        .await
        .unwrap();

        let (mut client, proxy) = duplex(8192);
        let (pr, pw) = tokio::io::split(proxy);
        let bridge = tokio::spawn(bridge_h2_media(
            pr,
            pw,
            lane.clone(),
            PROTO_INTERMEDIATE_INT,
            new_aes_ctr(&[1; 32], &[2; 16]),
            new_aes_ctr(&[1; 32], &[2; 16]),
            CancellationToken::new(),
        ));
        let mut enc = new_aes_ctr(&[1; 32], &[2; 16]);
        let mut frame = encode_mtproto_reply(&vec![0x55; 32], PROTO_INTERMEDIATE_INT).unwrap();
        enc.xor(&mut frame);
        client.write_all(&frame).await.unwrap();

        let err = bridge.await.unwrap().unwrap_err();
        assert!(
            matches!(err, H2Error::RateLimited { .. }),
            "expected 429, got {err:?}"
        );
        assert!(!lane.is_alive(), "429 must mark lane failed/cooling");

        // Cancellation test with slow server
        let (acceptor2, client_cfg2) = loopback_tls_pair(vec![b"h2".to_vec()]);
        let addr2 = spawn_mock_h2_server(
            acceptor2,
            Duration::from_secs(10),
            None,
            Arc::new(AtomicU32::new(0)),
        )
        .await;
        let lane2 = connect_loopback_lane_for_test(
            addr2,
            "kws2.test.local",
            client_cfg2,
            trace::network(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        let cancel = CancellationToken::new();
        let (mut client2, proxy2) = duplex(8192);
        let (pr2, pw2) = tokio::io::split(proxy2);
        let bridge2 = tokio::spawn(bridge_h2_media(
            pr2,
            pw2,
            lane2,
            PROTO_INTERMEDIATE_INT,
            new_aes_ctr(&[3; 32], &[4; 16]),
            new_aes_ctr(&[3; 32], &[4; 16]),
            cancel.clone(),
        ));
        let mut enc2 = new_aes_ctr(&[3; 32], &[4; 16]);
        let mut frame2 = encode_mtproto_reply(&vec![0x77; 32], PROTO_INTERMEDIATE_INT).unwrap();
        enc2.xor(&mut frame2);
        client2.write_all(&frame2).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        cancel.cancel();
        let err2 = tokio::time::timeout(Duration::from_secs(2), bridge2)
            .await
            .expect("cancellation must finish promptly")
            .unwrap()
            .unwrap_err();
        assert_eq!(err2, H2Error::Cancelled);
    }

    #[tokio::test]
    async fn h2_pool_evicts_stale_epoch_and_prunes_idle_lanes() {
        let (acceptor, client_cfg) = loopback_tls_pair(vec![b"h2".to_vec()]);
        let addr =
            spawn_mock_h2_server(acceptor, Duration::ZERO, None, Arc::new(AtomicU32::new(0))).await;
        let pool = H2Pool::new();
        let epoch1 = trace::network();
        let lane = connect_loopback_lane_for_test(
            addr,
            "kws2.test.local",
            client_cfg,
            epoch1,
            CancellationToken::new(),
        )
        .await
        .unwrap();

        {
            let mut state = pool.state.lock();
            state.slots.insert(
                (epoch1, "kws2.test.local".into()),
                Arc::new(tokio::sync::Mutex::new(LaneSlot {
                    lane: Some(lane.clone()),
                    failed_until: None,
                })),
            );
        }
        assert_eq!(pool.state.lock().slots.len(), 1);

        // Idle pruning before TTL keeps the lane.
        pool.prune_idle(Instant::now() + Duration::from_secs(10));
        assert_eq!(pool.state.lock().slots.len(), 1);

        // Idle pruning after IDLE_LANE_TTL removes the inactive lane.
        pool.prune_idle(Instant::now() + IDLE_LANE_TTL + Duration::from_secs(5));
        assert_eq!(pool.state.lock().slots.len(), 0);

        // Re-insert and verify network epoch handover immediately evicts stale epoch.
        {
            let mut state = pool.state.lock();
            state.slots.insert(
                (epoch1, "kws2.test.local".into()),
                Arc::new(tokio::sync::Mutex::new(LaneSlot {
                    lane: Some(lane),
                    failed_until: None,
                })),
            );
        }
        pool.evict_stale_epoch(epoch1.wrapping_add(8));
        assert_eq!(pool.state.lock().slots.len(), 0);
    }

    #[tokio::test]
    async fn h2_128_sequential_and_parallel_posts_release_send_streams_without_leak_or_spurious_reset(
    ) {
        // Server enforces max_concurrent_streams(16): if SendStream were leaked via
        // mem::forget, the 17th POST would stall/fail waiting for a stream slot.
        let (acceptor, client_cfg) = loopback_tls_pair(vec![b"h2".to_vec()]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let post_count = Arc::new(AtomicU32::new(0));
        let reset_count = Arc::new(AtomicU32::new(0));
        let post_count_srv = post_count.clone();
        let reset_count_srv = reset_count.clone();

        let srv = tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = listener.accept().await else {
                    break;
                };
                let acceptor = acceptor.clone();
                let post_count = post_count_srv.clone();
                let reset_count = reset_count_srv.clone();
                tokio::spawn(async move {
                    let Ok(tls) = acceptor.accept(tcp).await else {
                        return;
                    };
                    let Ok(mut conn) = h2::server::Builder::new()
                        .max_concurrent_streams(16)
                        .handshake(tls)
                        .await
                    else {
                        return;
                    };
                    while let Some(Ok((req, mut respond))) = conn.accept().await {
                        let post_count = post_count.clone();
                        let reset_count = reset_count.clone();
                        tokio::spawn(async move {
                            if req.method() == Method::HEAD {
                                let resp =
                                    Response::builder().status(StatusCode::OK).body(()).unwrap();
                                let _ = respond.send_response(resp, true);
                                return;
                            }
                            let mut body = req.into_body();
                            let mut req_bytes = Vec::new();
                            while let Some(chunk) = body.data().await {
                                match chunk {
                                    Ok(c) => {
                                        req_bytes.extend_from_slice(&c);
                                        let _ = body.flow_control().release_capacity(c.len());
                                    }
                                    Err(_) => {
                                        reset_count.fetch_add(1, Ordering::Relaxed);
                                        return;
                                    }
                                }
                            }
                            post_count.fetch_add(1, Ordering::Relaxed);
                            let resp = Response::builder()
                                .status(StatusCode::OK)
                                .header("content-length", req_bytes.len())
                                .body(())
                                .unwrap();
                            if let Ok(mut send) = respond.send_response(resp, false) {
                                let _ = send.send_data(Bytes::from(req_bytes), true);
                            }
                        });
                    }
                });
            }
        });

        let epoch = trace::network();
        let lane = connect_loopback_lane_for_test(
            addr,
            "kws2.test.local",
            client_cfg,
            epoch,
            CancellationToken::new(),
        )
        .await
        .unwrap();

        // 1. 128 sequential POSTs on a 16-stream-capped H2 connection.
        for i in 0u32..128 {
            let mut payload = vec![0xAAu8; 32];
            payload[..4].copy_from_slice(&i.to_le_bytes());
            let upload = lane.prepare(Bytes::from(payload.clone())).unwrap();
            let reply = tokio::time::timeout(
                Duration::from_secs(5),
                lane.clone().post(upload, CancellationToken::new()),
            )
            .await
            .expect("sequential POST must not hang due to leaked h2 SendStream")
            .unwrap();
            assert_eq!(reply.bytes, payload);
        }
        assert_eq!(post_count.load(Ordering::Relaxed), 128);
        assert_eq!(
            reset_count.load(Ordering::Relaxed),
            0,
            "successful POSTs must not send RST_STREAM"
        );

        // 2. 32 parallel POSTs (exceeds max_concurrent_streams(16), exercises backpressure & release).
        let mut futs = FuturesUnordered::new();
        for i in 0u32..32 {
            let mut payload = vec![0xBBu8; 32];
            payload[..4].copy_from_slice(&i.to_le_bytes());
            let upload = lane.prepare(Bytes::from(payload.clone())).unwrap();
            let lane_c = lane.clone();
            futs.push(async move {
                let reply = lane_c.post(upload, CancellationToken::new()).await.unwrap();
                assert_eq!(reply.bytes, payload);
            });
        }
        while futs.next().await.is_some() {}
        assert_eq!(post_count.load(Ordering::Relaxed), 160);
        assert_eq!(reset_count.load(Ordering::Relaxed), 0);

        // 3. Semaphore permits (requests & bytes) must be 100% returned after all POSTs finish.
        assert_eq!(lane.requests.available_permits(), LANE_MAX_REQUESTS);
        assert_eq!(lane.bytes.available_permits(), LANE_MAX_BYTES);
        assert_eq!(lane.active_sessions(), 0);

        srv.abort();
    }

    #[tokio::test]
    async fn h2_pool_epoch_fencing_and_prune_identity_recheck() {
        let pool = Arc::new(H2Pool::new());
        let epoch_old = trace::change_network(1, 8800, true);
        let epoch_new = trace::change_network(2, 8801, true);

        // Register a newer epoch slot first.
        {
            let mut state = pool.state.lock();
            state.highest_epoch = epoch_new;
            state.slots.insert(
                (epoch_new, "kws2.new.example".into()),
                Arc::new(tokio::sync::Mutex::new(LaneSlot {
                    lane: None,
                    failed_until: Some(Instant::now() + Duration::from_secs(30)),
                })),
            );
        }

        // Stale epoch_old sweep MUST NOT delete epoch_new's slot!
        pool.evict_stale_epoch(epoch_old);
        assert!(
            pool.state
                .lock()
                .slots
                .contains_key(&(epoch_new, "kws2.new.example".into())),
            "stale epoch sweep must never delete newer epoch slot"
        );

        // Stale open_host for epoch_old must immediately return NetworkChanged without inserting.
        let res = pool
            .open_host(
                epoch_old,
                "kws2.old.example",
                "old.example",
                CancellationToken::new(),
            )
            .await;
        assert!(matches!(res, Err(H2Error::NetworkChanged)));
        assert!(!pool
            .state
            .lock()
            .slots
            .contains_key(&(epoch_old, "kws2.old.example".into())));

        // Concurrent cancel while waiting on a contended slot mutex must exit promptly.
        let slot_key = (epoch_new, "kws2.contended.example".into());
        let contended = Arc::new(tokio::sync::Mutex::new(LaneSlot::default()));
        pool.state
            .lock()
            .slots
            .insert(slot_key.clone(), contended.clone());
        let _hold = contended.lock().await;
        let cancel = CancellationToken::new();
        let pool_c = pool.clone();
        let cancel_c = cancel.clone();
        let waiter = tokio::spawn(async move {
            pool_c
                .open_host(
                    epoch_new,
                    "kws2.contended.example",
                    "contended.example",
                    cancel_c,
                )
                .await
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        cancel.cancel();
        let wait_res = tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .expect("slot mutex wait must be cancellable")
            .unwrap();
        assert!(matches!(wait_res, Err(H2Error::Cancelled)));
    }

    #[tokio::test]
    async fn h2_429_is_isolated_from_cf_websocket_cooldown() {
        let (acceptor, client_cfg) = loopback_tls_pair(vec![b"h2".to_vec()]);
        let addr = spawn_mock_h2_server(
            acceptor,
            Duration::ZERO,
            Some(StatusCode::TOO_MANY_REQUESTS),
            Arc::new(AtomicU32::new(0)),
        )
        .await;
        let epoch = trace::change_network(1, 9101, true);
        let lane = connect_loopback_lane_for_test(
            addr,
            "kws2.test.local",
            client_cfg,
            epoch,
            CancellationToken::new(),
        )
        .await
        .unwrap();

        let upload = lane.prepare(Bytes::from(vec![0x42u8; 40])).unwrap();
        let err = lane
            .clone()
            .post(upload, CancellationToken::new())
            .await
            .err()
            .expect("expected 429");
        assert!(matches!(err, H2Error::RateLimited { .. }));

        // A second concurrent request cannot shorten a longer explicit 429.
        let hold = Duration::from_secs(300);
        let now = Instant::now();
        lane.mark_failed(hold);
        lane.mark_failed(Duration::from_secs(30));
        assert!(lane
            .failed_until
            .lock()
            .is_some_and(|until| until >= now + hold));
        GLOBAL_H2_POOL.record_domain_failure(epoch, "kws2.test.local", Some(hold));
        GLOBAL_H2_POOL.record_domain_failure(epoch, "kws2.test.local", None);
        assert!(GLOBAL_H2_POOL.domain_cooldown_remaining(epoch, "kws2.test.local", now) >= hold);
        // H2 domain cooldown MUST be active for H2...
        assert!(
            !GLOBAL_H2_POOL
                .domain_cooldown_remaining(epoch, "kws2.test.local", Instant::now())
                .is_zero(),
            "H2 429 must cool the H2 domain"
        );
        // ...and MUST NOT poison CF WebSocket (WSS/443 or WS/80) on the same domain!
        assert_eq!(
            crate::cfproxy::cfproxy_429_cooldown_remaining(epoch, "kws2.test.local"),
            Duration::ZERO,
            "H2 429 must never block independent CF WebSocket routes"
        );
    }

    #[test]
    fn h2_negative_cache_fast_skips_and_allows_single_half_open_probe() {
        let pool = H2Pool::new();
        let epoch = (92u64 << 3) | 1;
        let now = Instant::now();

        // First admission succeeds cleanly.
        let g = pool.try_admit_domain(epoch, "bad.example", now).unwrap();
        drop(g);

        // Failure puts domain into H2-specific negative cache.
        pool.record_domain_failure(epoch, "bad.example", Some(Duration::from_secs(30)));
        let err = pool
            .try_admit_domain(epoch, "bad.example", now + Duration::from_secs(1))
            .err();
        assert!(
            matches!(err, Some(H2Error::Transport(_))),
            "cooling domain must fast-skip"
        );

        // After cooldown expires, exactly ONE half-open probe is admitted.
        let after = now + Duration::from_secs(35);
        let probe1 = pool.try_admit_domain(epoch, "bad.example", after).unwrap();
        let probe2 = pool.try_admit_domain(epoch, "bad.example", after).err();
        assert!(
            matches!(probe2, Some(H2Error::Transport(_))),
            "concurrent caller during half-open probe must fast-skip"
        );
        // Dropping cancelled probe releases the half-open permit.
        drop(probe1);
        let probe3 = pool.try_admit_domain(epoch, "bad.example", after).unwrap();
        drop(probe3);

        // Success clears the negative cache.
        pool.record_domain_success(epoch, "bad.example");
        assert!(pool
            .domain_cooldown_remaining(epoch, "bad.example", after)
            .is_zero());
    }

    #[tokio::test]
    async fn h2_rejects_head_ok_post_error_html_body_invalid_body_and_transport_error() {
        #[derive(Clone, Copy)]
        enum Mode {
            Post500,
            HtmlBody,
            UnalignedBody,
            TransportError404,
            Arbitrary20ByteBody,
        }

        async fn run_case(mode: Mode) -> Result<H2BridgeStats, H2Error> {
            let (acceptor, client_cfg) = loopback_tls_pair(vec![b"h2".to_vec()]);
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let srv = tokio::spawn(async move {
                let Ok((tcp, _)) = listener.accept().await else {
                    return;
                };
                let Ok(tls) = acceptor.accept(tcp).await else {
                    return;
                };
                let Ok(mut conn) = h2::server::handshake(tls).await else {
                    return;
                };
                while let Some(Ok((req, mut respond))) = conn.accept().await {
                    if req.method() == Method::HEAD {
                        let resp = Response::builder().status(StatusCode::OK).body(()).unwrap();
                        let _ = respond.send_response(resp, true);
                        continue;
                    }
                    let mut body = req.into_body();
                    while let Some(Ok(c)) = body.data().await {
                        let _ = body.flow_control().release_capacity(c.len());
                    }
                    match mode {
                        Mode::Post500 => {
                            let resp = Response::builder()
                                .status(StatusCode::INTERNAL_SERVER_ERROR)
                                .body(())
                                .unwrap();
                            let _ = respond.send_response(resp, true);
                        }
                        Mode::HtmlBody => {
                            let html = b"<html><body>502 Bad Gateway</body></html>   "; // 44 bytes (4-byte aligned!)
                            let resp = Response::builder()
                                .status(StatusCode::OK)
                                .header("content-type", "text/html")
                                .header("content-length", html.len())
                                .body(())
                                .unwrap();
                            if let Ok(mut send) = respond.send_response(resp, false) {
                                let _ = send.send_data(Bytes::from_static(html), true);
                            }
                        }
                        Mode::UnalignedBody => {
                            let bad = b"not-aligned13";
                            let resp = Response::builder()
                                .status(StatusCode::OK)
                                .header("content-length", bad.len())
                                .body(())
                                .unwrap();
                            if let Ok(mut send) = respond.send_response(resp, false) {
                                let _ = send.send_data(Bytes::from_static(bad), true);
                            }
                        }
                        Mode::TransportError404 => {
                            let code = (-404i32).to_le_bytes();
                            let resp = Response::builder()
                                .status(StatusCode::OK)
                                .header("content-length", 4)
                                .body(())
                                .unwrap();
                            if let Ok(mut send) = respond.send_response(resp, false) {
                                let _ = send.send_data(Bytes::copy_from_slice(&code), true);
                            }
                        }
                        Mode::Arbitrary20ByteBody => {
                            // 20-byte non-zero body: passes alignment, but is NOT a valid
                            // encrypted MTProto envelope (>=40) nor valid unencrypted header.
                            let raw = vec![0x33u8; 20];
                            let resp = Response::builder()
                                .status(StatusCode::OK)
                                .header("content-length", raw.len())
                                .body(())
                                .unwrap();
                            if let Ok(mut send) = respond.send_response(resp, false) {
                                let _ = send.send_data(Bytes::from(raw), true);
                            }
                        }
                    }
                }
            });

            let lane = connect_loopback_lane_for_test(
                addr,
                "kws2.test.local",
                client_cfg,
                trace::network(),
                CancellationToken::new(),
            )
            .await
            .unwrap();
            let (mut client, proxy) = duplex(8192);
            let (pr, pw) = tokio::io::split(proxy);
            let bridge = tokio::spawn(bridge_h2_media(
                pr,
                pw,
                lane,
                PROTO_INTERMEDIATE_INT,
                new_aes_ctr(&[9; 32], &[8; 16]),
                new_aes_ctr(&[9; 32], &[8; 16]),
                CancellationToken::new(),
            ));
            let mut enc = new_aes_ctr(&[9; 32], &[8; 16]);
            let mut frame = encode_mtproto_reply(&[0x55; 40], PROTO_INTERMEDIATE_INT).unwrap();
            enc.xor(&mut frame);
            client.write_all(&frame).await.unwrap();
            client.shutdown().await.unwrap();
            let res = bridge.await.unwrap();
            srv.abort();
            res
        }

        assert!(matches!(
            run_case(Mode::Post500).await,
            Err(H2Error::HttpStatus(500))
        ));
        assert!(matches!(
            run_case(Mode::HtmlBody).await,
            Err(H2Error::InvalidPacket(_))
        ));
        assert!(matches!(
            run_case(Mode::UnalignedBody).await,
            Err(H2Error::InvalidPacket(_))
        ));
        assert!(matches!(
            run_case(Mode::TransportError404).await,
            Err(H2Error::Transport(_))
        ));

        // Arbitrary 20-byte body must NEVER set protocol_response_verified = true in diagnostics!
        let stats = run_case(Mode::Arbitrary20ByteBody).await.unwrap();
        assert!(
            !stats.protocol_response_verified,
            "arbitrary 20-byte body must not count as verified MTProto protocol success"
        );
    }

    #[tokio::test]
    async fn h2_single_delivery_and_out_of_order_responses() {
        let (acceptor, client_cfg) = loopback_tls_pair(vec![b"h2".to_vec()]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let Ok((tcp, _)) = listener.accept().await else {
                return;
            };
            let Ok(tls) = acceptor.accept(tcp).await else {
                return;
            };
            let Ok(mut conn) = h2::server::handshake(tls).await else {
                return;
            };
            let req_num = Arc::new(AtomicU32::new(0));
            while let Some(Ok((req, mut respond))) = conn.accept().await {
                if req.method() == Method::HEAD {
                    let resp = Response::builder().status(StatusCode::OK).body(()).unwrap();
                    let _ = respond.send_response(resp, true);
                    continue;
                }
                let seq = req_num.fetch_add(1, Ordering::Relaxed);
                tokio::spawn(async move {
                    let mut body = req.into_body();
                    let mut req_bytes = Vec::new();
                    while let Some(Ok(c)) = body.data().await {
                        req_bytes.extend_from_slice(&c);
                        let _ = body.flow_control().release_capacity(c.len());
                    }
                    // First POST finishes slower than second POST (tests unfinished previous POST
                    // and concurrent response delivery).
                    if seq == 0 {
                        tokio::time::sleep(Duration::from_millis(80)).await;
                    }
                    let resp = Response::builder()
                        .status(StatusCode::OK)
                        .header("content-length", req_bytes.len())
                        .body(())
                        .unwrap();
                    if let Ok(mut send) = respond.send_response(resp, false) {
                        let _ = send.send_data(Bytes::from(req_bytes), true);
                    }
                });
            }
        });

        let lane = connect_loopback_lane_for_test(
            addr,
            "kws2.test.local",
            client_cfg,
            trace::network(),
            CancellationToken::new(),
        )
        .await
        .unwrap();

        let (mut client, proxy) = duplex(16 * 1024);
        let (pr, pw) = tokio::io::split(proxy);
        let bridge = tokio::spawn(bridge_h2_media(
            pr,
            pw,
            lane,
            PROTO_INTERMEDIATE_INT,
            new_aes_ctr(&[5; 32], &[6; 16]),
            new_aes_ctr(&[5; 32], &[6; 16]),
            CancellationToken::new(),
        ));

        let mut enc = new_aes_ctr(&[5; 32], &[6; 16]);
        let mut dec = new_aes_ctr(&[5; 32], &[6; 16]);
        let p1 = vec![0x11u8; 40];
        let p2 = vec![0x22u8; 40];
        let mut f1 = encode_mtproto_reply(&p1, PROTO_INTERMEDIATE_INT).unwrap();
        let mut f2 = encode_mtproto_reply(&p2, PROTO_INTERMEDIATE_INT).unwrap();
        enc.xor(&mut f1);
        enc.xor(&mut f2);
        client.write_all(&f1).await.unwrap();
        client.write_all(&f2).await.unwrap();
        client.shutdown().await.unwrap();

        let mut r1 = vec![0u8; 44];
        let mut r2 = vec![0u8; 44];
        client.read_exact(&mut r1).await.unwrap();
        client.read_exact(&mut r2).await.unwrap();
        dec.xor(&mut r1);
        dec.xor(&mut r2);
        // Both responses delivered cleanly even though POST #2 finished while POST #1 was in-flight.
        assert_eq!(&r1[4..], p2.as_slice());
        assert_eq!(&r2[4..], p1.as_slice());

        let stats = bridge.await.unwrap().unwrap();
        assert_eq!(stats.packets_sent, 2);
        assert_eq!(stats.packets_received, 2);
        // Opaque encrypted MTProto envelopes must be counted honestly without claiming
        // cryptographic verification (proxy has no auth key).
        assert_eq!(stats.opaque_encrypted_replies, 2);
        assert!(!stats.protocol_response_verified);
        srv.abort();
    }

    #[tokio::test]
    async fn h2_reply_classification_distinguishes_verified_res_pq_from_junk_and_opaque_encrypted()
    {
        let nonce: [u8; 16] = [
            0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x1b, 0x1c, 0x1d,
            0x1e, 0x1f,
        ];
        let mut req_bare = Vec::with_capacity(40);
        req_bare.extend_from_slice(&0u64.to_le_bytes()); // auth_key_id = 0
        req_bare.extend_from_slice(&0x0102_0304_0506_0708u64.to_le_bytes()); // msg_id
        req_bare.extend_from_slice(&20u32.to_le_bytes()); // msg_len
        req_bare.extend_from_slice(&0xbe7e_8ef1u32.to_le_bytes()); // req_pq_multi
        req_bare.extend_from_slice(&nonce);
        assert_eq!(extract_req_pq_nonce(&req_bare), Some(nonce));

        let mut valid_res_pq_bare = Vec::new();
        valid_res_pq_bare.extend_from_slice(&0u64.to_le_bytes()); // auth_key_id = 0
        valid_res_pq_bare.extend_from_slice(&0x1234_5678_9abc_def0u64.to_le_bytes()); // msg_id
        let mut payload = Vec::new();
        payload.extend_from_slice(&0x0516_2463u32.to_le_bytes()); // resPQ
        payload.extend_from_slice(&nonce); // matching nonce
        payload.extend_from_slice(&[0x22u8; 16]); // server_nonce
        payload.push(8); // pq string len
        payload.extend_from_slice(&[0x17, 0xED, 0x48, 0x94, 0x1A, 0x08, 0xF9, 0x81]);
        payload.extend_from_slice(&[0u8; 3]); // pad to 4
        payload.extend_from_slice(&0x1cb5_c415u32.to_le_bytes()); // vector
        payload.extend_from_slice(&1u32.to_le_bytes()); // 1 fingerprint
        payload.extend_from_slice(&0x1122_3344_5566_7788u64.to_le_bytes());
        valid_res_pq_bare.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        valid_res_pq_bare.extend_from_slice(&payload);

        // Plain envelope with wrong nonce
        let mut wrong_nonce_res_pq = valid_res_pq_bare.clone();
        wrong_nonce_res_pq[24] ^= 0xff;

        // Pure classifier checks for all required classes
        assert_eq!(classify_h2_reply(&[], Some(&nonce)), H2ReplyClass::Empty);
        assert_eq!(
            classify_h2_reply(&[0x93; 44], Some(&nonce)),
            H2ReplyClass::BinaryBody
        );
        assert_eq!(
            classify_h2_reply(&wrong_nonce_res_pq, Some(&nonce)),
            H2ReplyClass::PlainEnvelopeUnverified
        );
        assert_eq!(
            classify_h2_reply(&valid_res_pq_bare, Some(&nonce)),
            H2ReplyClass::VerifiedResPq
        );
        // Encrypted opaque envelope (auth_key_id != 0, 8 + 16 + 32 = 56 bytes): NOT protocol-verified
        let mut opaque_enc = vec![0x77u8; 56];
        opaque_enc[0] = 0x01;
        assert_eq!(
            classify_h2_reply(&opaque_enc, None),
            H2ReplyClass::OpaqueEncryptedEnvelope
        );
        assert!(!H2ReplyClass::OpaqueEncryptedEnvelope.is_protocol_verified());
        assert!(H2ReplyClass::VerifiedResPq.is_protocol_verified());

        #[derive(Clone, Copy)]
        enum Fixture {
            Junk44,
            EmptyBody,
            Html200,
            WrongNonceResPq,
            ValidResPq,
            Terminal404,
            OpaqueEncrypted,
        }

        async fn run_fixture(
            fixture: Fixture,
            client_bare_req: Vec<u8>,
            valid_res_pq: Vec<u8>,
            wrong_nonce: Vec<u8>,
            opaque_enc: Vec<u8>,
        ) -> Result<H2BridgeStats, H2Error> {
            let (acceptor, client_cfg) = loopback_tls_pair(vec![b"h2".to_vec()]);
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let srv = tokio::spawn(async move {
                let Ok((tcp, _)) = listener.accept().await else {
                    return;
                };
                let Ok(tls) = acceptor.accept(tcp).await else {
                    return;
                };
                let Ok(mut conn) = h2::server::handshake(tls).await else {
                    return;
                };
                while let Some(Ok((req, mut respond))) = conn.accept().await {
                    if req.method() == Method::HEAD {
                        let resp = Response::builder().status(StatusCode::OK).body(()).unwrap();
                        let _ = respond.send_response(resp, true);
                        continue;
                    }
                    let mut body = req.into_body();
                    while let Some(Ok(c)) = body.data().await {
                        let _ = body.flow_control().release_capacity(c.len());
                    }
                    let (status, raw): (StatusCode, Vec<u8>) = match fixture {
                        Fixture::Junk44 => (StatusCode::OK, vec![0x93u8; 44]),
                        Fixture::EmptyBody => (StatusCode::OK, Vec::new()),
                        Fixture::Html200 => (
                            StatusCode::OK,
                            b"<!doctype html><html>denied</html>".to_vec(),
                        ),
                        Fixture::WrongNonceResPq => (StatusCode::OK, wrong_nonce.clone()),
                        Fixture::ValidResPq => (StatusCode::OK, valid_res_pq.clone()),
                        Fixture::Terminal404 => (StatusCode::OK, (-404i32).to_le_bytes().to_vec()),
                        Fixture::OpaqueEncrypted => (StatusCode::OK, opaque_enc.clone()),
                    };
                    let resp = Response::builder()
                        .status(status)
                        .header("content-length", raw.len())
                        .body(())
                        .unwrap();
                    if let Ok(mut send) = respond.send_response(resp, raw.is_empty()) {
                        if !raw.is_empty() {
                            let _ = send.send_data(Bytes::from(raw), true);
                        }
                    }
                }
            });

            let lane = connect_loopback_lane_for_test(
                addr,
                "kws2.test.local",
                client_cfg,
                trace::network(),
                CancellationToken::new(),
            )
            .await
            .unwrap();
            let (mut client, proxy) = duplex(8192);
            let (pr, pw) = tokio::io::split(proxy);
            let bridge = tokio::spawn(bridge_h2_media(
                pr,
                pw,
                lane,
                PROTO_INTERMEDIATE_INT,
                new_aes_ctr(&[3; 32], &[4; 16]),
                new_aes_ctr(&[3; 32], &[4; 16]),
                CancellationToken::new(),
            ));
            let mut enc = new_aes_ctr(&[3; 32], &[4; 16]);
            let mut frame = encode_mtproto_reply(&client_bare_req, PROTO_INTERMEDIATE_INT).unwrap();
            enc.xor(&mut frame);
            client.write_all(&frame).await.unwrap();
            client.shutdown().await.unwrap();
            let res = bridge.await.unwrap();
            srv.abort();
            res
        }

        // 1. HEAD 200 + POST 44-byte junk: NOT verified, NOT opaque encrypted!
        let s_junk = run_fixture(
            Fixture::Junk44,
            req_bare.clone(),
            valid_res_pq_bare.clone(),
            wrong_nonce_res_pq.clone(),
            opaque_enc.clone(),
        )
        .await
        .unwrap();
        assert!(!s_junk.protocol_response_verified);
        assert_eq!(s_junk.opaque_encrypted_replies, 0);
        assert_eq!(s_junk.http_binary_replies, 1);

        // 2. Empty body: NOT verified
        let s_empty = run_fixture(
            Fixture::EmptyBody,
            req_bare.clone(),
            valid_res_pq_bare.clone(),
            wrong_nonce_res_pq.clone(),
            opaque_enc.clone(),
        )
        .await
        .unwrap();
        assert!(!s_empty.protocol_response_verified);
        assert_eq!(s_empty.packets_received, 0);

        // 3. HTTP 200 + HTML: rejected
        assert!(matches!(
            run_fixture(
                Fixture::Html200,
                req_bare.clone(),
                valid_res_pq_bare.clone(),
                wrong_nonce_res_pq.clone(),
                opaque_enc.clone(),
            )
            .await,
            Err(H2Error::InvalidPacket(_))
        ));

        // 4. Plain envelope with wrong nonce: NOT verified
        let s_wrong = run_fixture(
            Fixture::WrongNonceResPq,
            req_bare.clone(),
            valid_res_pq_bare.clone(),
            wrong_nonce_res_pq.clone(),
            opaque_enc.clone(),
        )
        .await
        .unwrap();
        assert!(!s_wrong.protocol_response_verified);

        // 5. Valid full resPQ matching client nonce: VERIFIED
        let s_valid = run_fixture(
            Fixture::ValidResPq,
            req_bare.clone(),
            valid_res_pq_bare.clone(),
            wrong_nonce_res_pq.clone(),
            opaque_enc.clone(),
        )
        .await
        .unwrap();
        assert!(s_valid.protocol_response_verified);

        // 6. Terminal transport error (-404): rejected
        assert!(matches!(
            run_fixture(
                Fixture::Terminal404,
                req_bare.clone(),
                valid_res_pq_bare.clone(),
                wrong_nonce_res_pq.clone(),
                opaque_enc.clone(),
            )
            .await,
            Err(H2Error::Transport(_))
        ));

        // 7. Encrypted opaque envelope without auth key: forwarded honestly, NOT protocol-verified
        let s_opaque = run_fixture(
            Fixture::OpaqueEncrypted,
            opaque_enc.clone(),
            valid_res_pq_bare.clone(),
            wrong_nonce_res_pq.clone(),
            opaque_enc.clone(),
        )
        .await
        .unwrap();
        assert!(!s_opaque.protocol_response_verified);
        assert_eq!(s_opaque.opaque_encrypted_replies, 1);

        // Verify diagnostics JSON reflects exact counts and never promotes junk/opaque to verified.
        reset_h2_state();
        let ep = trace::network();
        record_h2_success(ep, 2, "kws2.test.local", Duration::from_millis(25), &s_junk);
        record_h2_success(
            ep,
            2,
            "kws2.test.local",
            Duration::from_millis(25),
            &s_opaque,
        );
        let diag_before = diagnostics_json(ep, Instant::now());
        assert_eq!(diag_before["verified_responses"], 0);
        assert_eq!(diag_before["opaque_encrypted_replies"], 1);
        assert_eq!(diag_before["http_binary_replies"], 2);
        assert!(diag_before["last_protocol_response_age_s"].is_null());

        record_h2_success(
            ep,
            2,
            "kws2.test.local",
            Duration::from_millis(25),
            &s_valid,
        );
        let diag_after = diagnostics_json(ep, Instant::now());
        assert_eq!(diag_after["verified_responses"], 1);
        assert!(diag_after["last_protocol_response_age_s"].is_u64());
        reset_h2_state();
    }
}
