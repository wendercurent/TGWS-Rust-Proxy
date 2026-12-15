use crate::config::{PROTO_ABRIDGED_INT, PROTO_INTERMEDIATE_INT, PROTO_PADDED_INTERMEDIATE_INT};
use std::cell::Cell;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

// Low three bits hold the transport kind. The upper bits count default-network changes.
static NETWORK: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub(crate) enum NetworkKind {
    Unknown = 0,
    Wifi = 1,
    Cellular = 2,
    Ethernet = 3,
    Other = 4,
}

impl NetworkKind {
    pub(crate) fn from_epoch(epoch: u64) -> Self {
        match epoch & 7 {
            1 => Self::Wifi,
            2 => Self::Cellular,
            3 => Self::Ethernet,
            4 => Self::Other,
            _ => Self::Unknown,
        }
    }

    pub(crate) fn generation(epoch: u64) -> u64 {
        epoch >> 3
    }
}

#[derive(Default)]
struct NetworkChange {
    epoch: u64,
    handover: u64,
}

static NETWORK_CHANGES: once_cell::sync::Lazy<tokio::sync::watch::Sender<NetworkChange>> =
    once_cell::sync::Lazy::new(|| tokio::sync::watch::channel(NetworkChange::default()).0);

pub(crate) async fn network_changed(epoch: u64) {
    let mut changes = NETWORK_CHANGES.subscribe();
    let _ = changes.wait_for(|current| current.epoch != epoch).await;
}

pub(crate) fn network() -> u64 {
    NETWORK.load(Ordering::Acquire)
}

pub(crate) fn network_handover() -> impl std::future::Future<Output = ()> + Send + 'static {
    let mut changes = NETWORK_CHANGES.subscribe();
    let handover = changes.borrow().handover;
    async move {
        let _ = changes
            .wait_for(|current| current.handover != handover)
            .await;
    }
}

pub(crate) fn change_network(kind: u8, identity: u64, replaced: bool) -> u64 {
    let kind = kind.min(4);
    let mut epoch = 0;
    NETWORK_CHANGES.send_modify(|current| {
        epoch = ((current.epoch & !7) + 8) | u64::from(kind);
        current.epoch = epoch;
        if replaced {
            current.handover = current.handover.wrapping_add(1);
        }
        crate::routing::set_network_identity(epoch, identity);
        NETWORK.store(epoch, Ordering::Release);
    });
    crate::linfo!(
        "stage=network_changed epoch={} network={kind} handover={replaced}",
        epoch >> 3
    );
    epoch
}

#[derive(Default)]
struct Status {
    network: u64,
    verified: Option<Instant>,
    relay: Option<Instant>,
    exhausted: Option<Instant>,
}

static STATUS: parking_lot::Mutex<Status> = parking_lot::const_mutex(Status {
    network: 0,
    verified: None,
    relay: None,
    exhausted: None,
});

fn update_status(update: impl FnOnce(&mut Status, Instant)) {
    let network = session_network();
    let mut status = STATUS.lock();
    if network != self::network() {
        return;
    }
    if status.network != network {
        *status = Status {
            network,
            ..Status::default()
        };
    }
    update(&mut status, Instant::now());
}

pub(crate) fn mark_verified() {
    update_status(|status, now| status.verified = Some(now));
}

pub(crate) fn mark_relay() {
    update_status(|status, now| status.relay = Some(now));
}

pub(crate) fn mark_exhausted() {
    update_status(|status, now| status.exhausted = Some(now));
}

pub(crate) fn reset_status() {
    *STATUS.lock() = Status::default();
}

pub(crate) fn current_status(active: bool) -> i32 {
    let status = STATUS.lock();
    let latest = |event: Option<Instant>, within: u64| {
        status.network == network()
            && event.is_some_and(|t| t.elapsed() < Duration::from_secs(within))
    };
    let verified = latest(status.verified, 15);
    let relay = latest(status.relay, 8);
    let exhausted = latest(status.exhausted, 10);
    match (verified || relay, relay, exhausted, active) {
        (true, _, true, _) => 5, // degraded
        (_, _, true, _) => 6,    // no available route in recent sessions
        (_, true, _, _) => 4,    // recently relayed downstream bytes
        (true, _, _, _) => 3,    // established upstream transport
        (_, _, _, true) => 2,    // connecting
        _ => 1,                  // listening
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, serde::Serialize, serde::Deserialize)]
pub(crate) enum Route {
    DirectWss,
    WorkerWss,
    CfWss,
    Tcp,
}

pub(crate) struct Session {
    run: u64,
    ordinal: u64,
    opened: Instant,
    network: u64,
    route: Cell<Option<Route>>,
    channel: Cell<Option<(i32, bool, bool, bool)>>,
    attempt: Cell<u32>,
    proto: Cell<u32>,
}

tokio::task_local! {
    pub(crate) static SESSION: Session;
}

impl Session {
    pub(crate) fn new(run: u64, ordinal: u64) -> Self {
        Self {
            run,
            ordinal,
            opened: Instant::now(),
            network: network(),
            route: Cell::new(None),
            channel: Cell::new(None),
            attempt: Cell::new(0),
            proto: Cell::new(0),
        }
    }

    fn log(&self, level: bool, stage: &str, detail: fmt::Arguments<'_>) {
        if !level && !crate::config::debug_enabled() {
            return;
        }
        let message = format!(
            "[run={:016x} ordinal={} epoch={} network={}] stage={} route={:?} attempt={} elapsed_ms={} {}",
            self.run, self.ordinal, self.network >> 3, self.network & 7, stage, self.route.get(),
            self.attempt.get(), self.opened.elapsed().as_millis(), detail
        );
        if level {
            crate::config::log_info(&message);
        } else {
            crate::config::log_debug(&message);
        }
    }
}

pub(crate) fn event(stage: &str, detail: fmt::Arguments<'_>) {
    let _ = SESSION.try_with(|session| session.log(false, stage, detail));
}

pub(crate) fn end(reason: &str) {
    let _ = SESSION.try_with(|session| {
        if session.proto.get() != 0 || log_unverified(session.ordinal) {
            session.log(true, "session_end", format_args!("reason={reason}"));
        }
    });
}

fn log_unverified(ordinal: u64) -> bool {
    ordinal <= 8 || ordinal.is_multiple_of(128)
}

pub(crate) fn sample_unverified() -> bool {
    SESSION
        .try_with(|session| log_unverified(session.ordinal))
        .unwrap_or(true)
}

pub(crate) fn label() -> Option<String> {
    SESSION
        .try_with(|s| {
            format!(
                "run={:016x} ordinal={} epoch={}",
                s.run,
                s.ordinal,
                s.network >> 3
            )
        })
        .ok()
}

pub(crate) fn set_route(route: Route) {
    let _ = SESSION.try_with(|s| s.route.set(Some(route)));
}

pub(crate) fn set_channel(dc: i32, media: bool, secure: bool, pooled: bool) {
    let _ = SESSION.try_with(|s| s.channel.set(Some((dc, media, secure, pooled))));
}

pub(crate) fn transport_error(code: i32, after_payload: bool) {
    let _ = SESSION.try_with(|s| {
        if let Some((dc, media, secure, pooled)) = s.channel.get() {
            s.log(
                false,
                "transport_error",
                format_args!(
                    "code={code} after_payload={after_payload} dc={dc} media={media} \
                     secure={secure} pooled={pooled}"
                ),
            );
        } else {
            s.log(
                false,
                "transport_error",
                format_args!("code={code} after_payload={after_payload}"),
            );
        }
    });
}

pub(crate) fn set_protocol(proto: u32) {
    let _ = SESSION.try_with(|s| s.proto.set(proto));
}

pub(crate) fn attempt() {
    let _ = SESSION.try_with(|s| s.attempt.set(s.attempt.get() + 1));
}

pub(crate) fn session_network() -> u64 {
    SESSION
        .try_with(|s| s.network)
        .unwrap_or_else(|_| network())
}

pub(crate) fn allowlisted_host(host: &str) -> &str {
    if host.ends_with(".web.telegram.org") {
        host
    } else {
        "configured_or_cf"
    }
}

pub(crate) fn allowlisted_peer(peer: Option<std::net::SocketAddr>) -> String {
    let Some(peer) = peer else {
        return "unknown".into();
    };
    let ip = peer.ip().to_string();
    if ip == crate::proxy::SHARED_DIRECT_WSS_IP
        || crate::config::DC_DEFAULT_IPS
            .values()
            .any(|known| *known == ip)
        || crate::config::DC_TEST_IPS
            .values()
            .any(|known| *known == ip)
    {
        peer.to_string()
    } else if peer.is_ipv6() {
        "masked_ipv6".into()
    } else {
        "masked_ipv4".into()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReplyClass {
    TransportError(i32),
    QuickAck,
    ShortUnknown,
    FramedPayload,
    InvalidEnvelope,
    Unclassified,
}

// The observer never allocates or buffers an MTProto message. Beyond this
// conservative bound it stops classifying and leaves relay bytes untouched.
const MAX_OBSERVED_PAYLOAD: usize = 16 * 1024 * 1024;
// Android ConnectionsManager::onConnectionDataReceived reads a control
// word for records up to 24 + 32 bytes. Never inspect a larger body.
const SHORT_RECORD_MAX: usize = 56;
const PADDED_CONTROL_MAX: usize = 19;

struct RecordBody {
    len: usize,
    remaining: usize,
    control_prefix: [u8; 4],
}

/// Walks transport envelopes after obfuscation is removed. Frame boundaries
/// here are independent of WebSocket message and TCP read boundaries.
pub(crate) struct ReplyObserver {
    proto: u32,
    header: [u8; 4],
    header_used: usize,
    body: Option<RecordBody>,
    first: bool,
    disabled: bool,
}

impl ReplyObserver {
    pub(crate) fn for_session() -> Self {
        Self::new(SESSION.try_with(|s| s.proto.get()).unwrap_or_default())
    }

    fn new(proto: u32) -> Self {
        Self {
            proto,
            header: [0; 4],
            header_used: 0,
            body: None,
            first: true,
            disabled: false,
        }
    }

    pub(crate) fn observe(&mut self, mut input: &[u8], mut visit: impl FnMut(ReplyClass)) {
        if self.disabled || input.is_empty() {
            return;
        }
        if !matches!(
            self.proto,
            PROTO_ABRIDGED_INT | PROTO_INTERMEDIATE_INT | PROTO_PADDED_INTERMEDIATE_INT
        ) {
            self.disabled = true;
            self.report(ReplyClass::Unclassified, &mut visit);
            return;
        }
        while !input.is_empty() {
            if let Some(body) = &mut self.body {
                let consumed = body.remaining.min(input.len());
                let offset = body.len - body.remaining;
                if body.len <= SHORT_RECORD_MAX && offset < body.control_prefix.len() {
                    let copy = consumed.min(body.control_prefix.len() - offset);
                    body.control_prefix[offset..offset + copy].copy_from_slice(&input[..copy]);
                }
                body.remaining -= consumed;
                input = &input[consumed..];
                if body.remaining == 0 {
                    let body = self.body.take().expect("record in progress");
                    let class = self.classify_body(body);
                    let terminal = matches!(class, ReplyClass::TransportError(_));
                    if terminal {
                        self.disabled = true;
                    }
                    self.report(class, &mut visit);
                    if terminal {
                        return;
                    }
                }
                continue;
            }

            let abridged = self.proto == PROTO_ABRIDGED_INT;
            let header_len = if abridged {
                if self.header_used == 0 {
                    self.header[0] = input[0];
                    self.header_used = 1;
                    input = &input[1..];
                }
                if self.header[0] < 0x7f {
                    1
                } else {
                    4
                }
            } else {
                4
            };
            let consumed = (header_len - self.header_used).min(input.len());
            self.header[self.header_used..self.header_used + consumed]
                .copy_from_slice(&input[..consumed]);
            self.header_used += consumed;
            input = &input[consumed..];
            if self.header_used != header_len {
                continue;
            }
            self.header_used = 0;
            let word = u32::from_le_bytes(self.header);
            if (abridged && self.header[0] >= 0x80) || (!abridged && word & 0x8000_0000 != 0) {
                self.report(ReplyClass::QuickAck, &mut visit);
                continue;
            }
            let len = if abridged {
                if header_len == 1 {
                    usize::from(self.header[0]) * 4
                } else {
                    (word >> 8) as usize * 4
                }
            } else {
                word as usize
            };
            if !(4..=MAX_OBSERVED_PAYLOAD).contains(&len)
                || (self.proto == PROTO_INTERMEDIATE_INT && len % 4 != 0)
            {
                self.disabled = true;
                self.report(ReplyClass::InvalidEnvelope, &mut visit);
                return;
            }
            self.body = Some(RecordBody {
                len,
                remaining: len,
                control_prefix: [0; 4],
            });
        }
    }

    fn classify_body(&self, body: RecordBody) -> ReplyClass {
        // Match Telegram Android even when the error has nonstandard padding.
        if body.len <= SHORT_RECORD_MAX {
            if let code @ (-404 | -403 | -429 | -444) = i32::from_le_bytes(body.control_prefix) {
                return ReplyClass::TransportError(code);
            }
        }
        let control_max = if self.proto == PROTO_PADDED_INTERMEDIATE_INT {
            PADDED_CONTROL_MAX
        } else {
            4
        };
        if body.len > control_max {
            return if body.len >= 20 {
                ReplyClass::FramedPayload
            } else {
                ReplyClass::ShortUnknown
            };
        }
        match i32::from_le_bytes(body.control_prefix) {
            -1 if self.proto == PROTO_PADDED_INTERMEDIATE_INT && (8..=16).contains(&body.len) => {
                ReplyClass::QuickAck
            }
            _ => ReplyClass::ShortUnknown,
        }
    }

    fn report(&mut self, class: ReplyClass, visit: &mut impl FnMut(ReplyClass)) {
        if self.first {
            event("first_transport_record", format_args!("class={class:?}"));
            self.first = false;
        }
        visit(class);
    }

    pub(crate) fn incomplete(&self) -> bool {
        self.header_used != 0 || self.body.is_some()
    }
}

// ---------------------------------------------------------------------------
// Privacy-safe bounded media session diagnostics (Stage 7: Wi-Fi media stalls)
// Never stores filenames, message contents, auth keys, secrets, or account IDs.
// ---------------------------------------------------------------------------

const MAX_MEDIA_DIAG_SESSIONS: usize = 32;
static NEXT_MEDIA_SESSION_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug)]
pub(crate) struct MediaSessionRecord {
    pub(crate) session_id: u64,
    pub(crate) started_unix_ms: u64,
    pub(crate) ended_unix_ms: u64,
    pub(crate) epoch: u64,
    pub(crate) dc: i32,
    pub(crate) signed_dc: i32,
    pub(crate) is_test_dc: bool,
    pub(crate) transport: &'static str,
    pub(crate) secure: bool,
    pub(crate) endpoint: String,
    pub(crate) phase: &'static str,
    pub(crate) close_reason: &'static str,
    pub(crate) bytes_up: u64,
    pub(crate) bytes_down: u64,
    pub(crate) first_response_ms: Option<u64>,
    pub(crate) last_down_age_ms: Option<u64>,
    pub(crate) duration_ms: u64,
    pub(crate) has_mtproto_response: bool,
    pub(crate) sustained: bool,
    pub(crate) transport_error_code: Option<i32>,
    pub(crate) attempts: u32,
    pub(crate) dns_failures: u32,
    pub(crate) tls_ws_failures: u32,
    pub(crate) cooling_skips: u32,
    pub(crate) reconnect_count: u32,
}

static MEDIA_SESSIONS: once_cell::sync::Lazy<
    parking_lot::Mutex<std::collections::VecDeque<MediaSessionRecord>>,
> = once_cell::sync::Lazy::new(|| {
    parking_lot::Mutex::new(std::collections::VecDeque::with_capacity(
        MAX_MEDIA_DIAG_SESSIONS,
    ))
});

pub(crate) fn next_media_session_id() -> u64 {
    NEXT_MEDIA_SESSION_ID.fetch_add(1, Ordering::Relaxed)
}

pub(crate) fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn classify_media_phase(
    pinned: bool,
    close_reason: &str,
    has_mtproto_response: bool,
    sustained: bool,
    bytes_down: u64,
    dns_failures: u32,
    tls_ws_failures: u32,
    cooling_skips: u32,
    opaque_envelopes: u64,
) -> &'static str {
    if !pinned {
        if dns_failures > 0 && tls_ws_failures == 0 {
            return "dns_failed";
        }
        if tls_ws_failures > 0 {
            return "tls_ws_waiting";
        }
        if cooling_skips > 0 {
            return "cooling";
        }
        return "open_failed";
    }
    match close_reason {
        "service_stop" => "cancelled",
        "network_changed" => "handover",
        "first_response_timeout" | "probe_timeout" => "first_response_timeout",
        "partial_reply_timeout" | "upstream_write_timeout" => "stalled_after_pin",
        "idle_timeout" => "idle",
        "client_backpressure" => "client_backpressure",
        "client_eof" | "client_read" => {
            if has_mtproto_response && bytes_down > 0 {
                "completed_bytes_client_closed"
            } else if bytes_down > 0 && opaque_envelopes > 0 {
                // Bytes arrived in a structurally opaque envelope. The proxy cannot
                // verify it and does not claim that Telegram finished the file.
                "opaque_bytes_client_closed"
            } else if bytes_down > 0 {
                "bytes_received_unverified"
            } else {
                "closed_before_response"
            }
        }
        _ => {
            if sustained {
                "mid_transfer_drop"
            } else if has_mtproto_response {
                "error_after_mtproto_response"
            } else {
                "error_before_response"
            }
        }
    }
}

pub(crate) fn record_media_session(mut record: MediaSessionRecord) {
    // Enforce allowlisted endpoint only; never leak arbitrary hosts or identifiers.
    record.endpoint = allowlisted_host(&record.endpoint).to_string();
    let mut ring = MEDIA_SESSIONS.lock();
    let window_start = record.ended_unix_ms.saturating_sub(60_000);
    record.reconnect_count = ring
        .iter()
        .filter(|prev| {
            prev.epoch == record.epoch
                && prev.signed_dc == record.signed_dc
                && prev.ended_unix_ms >= window_start
        })
        .count() as u32;
    crate::ldebug!(
        "stage=media_diag sid={} ts_start_ms={} ts_end_ms={} signed_dc={} test={} net={} gen={} transport={} secure={} host={} phase={} reason={} up={} down={} first_resp_ms={:?} last_down_age_ms={:?} dur_ms={} resp={} sustained={} err_code={:?} attempts={} dns_fail={} tls_ws_fail={} cooling={} reconnects={}",
        record.session_id,
        record.started_unix_ms,
        record.ended_unix_ms,
        record.signed_dc,
        record.is_test_dc,
        NetworkKind::from_epoch(record.epoch) as u8,
        NetworkKind::generation(record.epoch),
        record.transport,
        record.secure,
        record.endpoint,
        record.phase,
        record.close_reason,
        record.bytes_up,
        record.bytes_down,
        record.first_response_ms,
        record.last_down_age_ms,
        record.duration_ms,
        record.has_mtproto_response,
        record.sustained,
        record.transport_error_code,
        record.attempts,
        record.dns_failures,
        record.tls_ws_failures,
        record.cooling_skips,
        record.reconnect_count,
    );
    if ring.len() >= MAX_MEDIA_DIAG_SESSIONS {
        ring.pop_front();
    }
    ring.push_back(record);
}

pub(crate) fn recent_media_sessions_json(epoch: u64) -> Vec<serde_json::Value> {
    let ring = MEDIA_SESSIONS.lock();
    ring.iter()
        .rev()
        .filter(|r| epoch == 0 || r.epoch == epoch)
        .take(16)
        .map(|r| {
            serde_json::json!({
                "sessionId": r.session_id,
                "startedUnixMs": r.started_unix_ms,
                "endedUnixMs": r.ended_unix_ms,
                "dc": r.dc,
                "signedDc": r.signed_dc,
                "test": r.is_test_dc,
                "network": NetworkKind::from_epoch(r.epoch) as u8,
                "generation": NetworkKind::generation(r.epoch),
                "transport": r.transport,
                "secure": r.secure,
                "endpoint": r.endpoint,
                "phase": r.phase,
                "closeReason": r.close_reason,
                "bytesUp": r.bytes_up,
                "bytesDown": r.bytes_down,
                "firstResponseMs": r.first_response_ms,
                "lastDownAgeMs": r.last_down_age_ms,
                "durationMs": r.duration_ms,
                "hasMtprotoResponse": r.has_mtproto_response,
                "sustained": r.sustained,
                "transportErrorCode": r.transport_error_code,
                "attempts": r.attempts,
                "dnsFailures": r.dns_failures,
                "tlsWsFailures": r.tls_ws_failures,
                "coolingSkips": r.cooling_skips,
                "reconnectCount": r.reconnect_count,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACK: [u8; 12] = [8, 0, 0, 0, 255, 255, 255, 255, 1, 2, 3, 4];
    const ERROR: [u8; 12] = [8, 0, 0, 0, 108, 254, 255, 255, 0, 0, 0, 0];

    fn observe(reply: &mut ReplyObserver, data: &[u8]) -> Vec<ReplyClass> {
        let mut events = Vec::new();
        reply.observe(data, |event| events.push(event));
        events
    }

    #[test]
    fn recognizes_a_transport_error_after_a_quick_ack() {
        let mut reply = ReplyObserver::new(PROTO_PADDED_INTERMEDIATE_INT);
        assert_eq!(observe(&mut reply, &ACK), [ReplyClass::QuickAck]);
        assert!(observe(&mut reply, &ERROR[..7]).is_empty());
        assert_eq!(
            observe(&mut reply, &ERROR[7..]),
            [ReplyClass::TransportError(-404)]
        );
    }

    #[test]
    fn detects_complete_padded_error_under_all_split_positions() {
        let mut record = 12u32.to_le_bytes().to_vec();
        record.extend_from_slice(&(-404i32).to_le_bytes());
        record.extend_from_slice(&[0xaa; 8]);
        for at in 1..record.len() {
            let mut observer = ReplyObserver::new(PROTO_PADDED_INTERMEDIATE_INT);
            assert!(observe(&mut observer, &record[..at]).is_empty());
            assert!(observer.incomplete());
            assert_eq!(
                observe(&mut observer, &record[at..]),
                [ReplyClass::TransportError(-404)]
            );
            assert!(!observer.incomplete());
        }
    }

    #[test]
    fn only_complete_frames_count_and_following_errors_are_visible() {
        let mut reply = ReplyObserver::new(PROTO_PADDED_INTERMEDIATE_INT);
        assert!(observe(&mut reply, &4096u32.to_le_bytes()).is_empty());
        assert!(observe(&mut reply, &[0x41; 4095]).is_empty());
        assert!(reply.incomplete());
        let mut tail = vec![0x41];
        tail.extend_from_slice(&ACK);
        tail.extend_from_slice(&ERROR);
        assert_eq!(
            observe(&mut reply, &tail),
            [
                ReplyClass::FramedPayload,
                ReplyClass::QuickAck,
                ReplyClass::TransportError(-404)
            ]
        );
        assert!(!reply.incomplete());
    }

    #[test]
    fn keeps_ack_and_error_boundaries_for_unpadded_transports() {
        let mut intermediate = ReplyObserver::new(PROTO_INTERMEDIATE_INT);
        assert_eq!(
            observe(
                &mut intermediate,
                &[0, 0, 0, 128, 4, 0, 0, 0, 68, 254, 255, 255]
            ),
            [ReplyClass::QuickAck, ReplyClass::TransportError(-444)]
        );
        let mut abridged = ReplyObserver::new(PROTO_ABRIDGED_INT);
        assert_eq!(
            observe(&mut abridged, &[128, 0, 0, 0, 1, 83, 254, 255, 255]),
            [ReplyClass::QuickAck, ReplyClass::TransportError(-429)]
        );
    }

    #[test]
    fn hotfix_dd_ack_and_short_control_match_android_boundaries() {
        for len in [4usize, 12, 19, 20, 32, 56] {
            let mut input = 0x80000009u32.to_le_bytes().to_vec();
            input.extend((len as u32).to_le_bytes());
            input.extend((-444i32).to_le_bytes());
            input.resize(8 + len, 0x55);
            let mut reply = ReplyObserver::new(PROTO_PADDED_INTERMEDIATE_INT);
            let got: Vec<_> = input
                .chunks(3)
                .flat_map(|part| observe(&mut reply, part))
                .collect();
            assert_eq!(
                got,
                [ReplyClass::QuickAck, ReplyClass::TransportError(-444)]
            );
        }
        let mut input = 57u32.to_le_bytes().to_vec();
        input.extend((-444i32).to_le_bytes());
        input.resize(61, 1);
        assert_eq!(
            observe(
                &mut ReplyObserver::new(PROTO_PADDED_INTERMEDIATE_INT),
                &input
            ),
            [ReplyClass::FramedPayload]
        );
    }

    #[test]
    fn oversized_or_invalid_envelope_cannot_verify_the_route() {
        let mut reply = ReplyObserver::new(PROTO_PADDED_INTERMEDIATE_INT);
        assert_eq!(
            observe(
                &mut reply,
                &((MAX_OBSERVED_PAYLOAD + 1) as u32).to_le_bytes()
            ),
            [ReplyClass::InvalidEnvelope]
        );
        assert!(observe(&mut reply, &ERROR).is_empty());
        assert!(!reply.incomplete());
    }

    #[test]
    fn terminal_transport_error_disables_observer_and_never_emits_trailing_invalid_envelope() {
        // Real device traces (media-live-98c342a.jsonl) showed 12B and 16B Padded Intermediate
        // -404 responses emitting InvalidEnvelope on trailing bytes after the terminal error.
        let mut frame12 = Vec::with_capacity(12);
        frame12.extend_from_slice(&4u32.to_le_bytes());
        frame12.extend_from_slice(&(-404i32).to_le_bytes());
        frame12.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF]);

        let mut observer12 = ReplyObserver::new(PROTO_PADDED_INTERMEDIATE_INT);
        assert_eq!(
            observe(&mut observer12, &frame12),
            [ReplyClass::TransportError(-404)]
        );
        assert!(!observer12.incomplete());

        let mut frame16 = Vec::with_capacity(16);
        frame16.extend_from_slice(&4u32.to_le_bytes());
        frame16.extend_from_slice(&(-404i32).to_le_bytes());
        frame16.extend_from_slice(&[0x01, 0x00, 0x00, 0x00, 0xAA, 0xBB, 0xCC, 0xDD]);

        let mut observer16 = ReplyObserver::new(PROTO_PADDED_INTERMEDIATE_INT);
        assert_eq!(
            observe(&mut observer16, &frame16),
            [ReplyClass::TransportError(-404)]
        );
        assert!(!observer16.incomplete());
    }

    #[test]
    fn media_session_diagnostics_distinguishes_all_stall_and_failure_phases_safely() {
        // 1. Unpinned failures: DNS, TLS/WS, cooling, generic open failure.
        assert_eq!(
            classify_media_phase(false, "dial_failed", false, false, 0, 2, 0, 0, 0),
            "dns_failed"
        );
        assert_eq!(
            classify_media_phase(false, "dial_failed", false, false, 0, 0, 2, 0, 0),
            "tls_ws_waiting"
        );
        assert_eq!(
            classify_media_phase(false, "route_cooling", false, false, 0, 0, 0, 3, 0),
            "cooling"
        );
        assert_eq!(
            classify_media_phase(false, "busy", false, false, 0, 0, 0, 0, 0),
            "open_failed"
        );

        // 2. Pinned outcomes: first response timeout, error after MTProto response,
        //    mid-transfer drop, stalled after pin, and completed bytes client-closed.
        assert_eq!(
            classify_media_phase(true, "first_response_timeout", false, false, 0, 0, 0, 0, 0),
            "first_response_timeout"
        );
        assert_eq!(
            classify_media_phase(true, "upstream_ws_close", true, false, 128, 0, 0, 0, 0),
            "error_after_mtproto_response"
        );
        assert_eq!(
            classify_media_phase(true, "upstream_eof", true, true, 65536, 0, 0, 0, 0),
            "mid_transfer_drop"
        );
        assert_eq!(
            classify_media_phase(true, "idle_timeout", true, true, 40960, 0, 0, 0, 0),
            "idle"
        );
        assert_eq!(
            classify_media_phase(true, "client_backpressure", true, true, 40960, 0, 0, 0, 0),
            "client_backpressure"
        );
        assert_eq!(
            classify_media_phase(true, "partial_reply_timeout", true, true, 40960, 0, 0, 0, 0),
            "stalled_after_pin"
        );
        assert_eq!(
            classify_media_phase(true, "client_eof", true, true, 102400, 0, 0, 0, 0),
            "completed_bytes_client_closed"
        );
        // Two opaque H2 envelopes, 80 bytes, client EOF, no verified resPQ.
        assert_eq!(
            classify_media_phase(true, "client_eof", false, false, 80, 0, 0, 0, 2),
            "opaque_bytes_client_closed"
        );
        assert_eq!(
            classify_media_phase(true, "client_eof", false, false, 0, 0, 0, 0, 0),
            "closed_before_response"
        );

        // 3. Ring buffer enforces hard bound (32), tracks reconnect_count per (epoch, signed_dc),
        //    and redacts non-allowlisted endpoints.
        let test_epoch = (999u64 << 3) | 1;
        let now_ms = now_unix_ms();
        for i in 0..40u64 {
            record_media_session(MediaSessionRecord {
                session_id: next_media_session_id(),
                started_unix_ms: now_ms,
                ended_unix_ms: now_ms + i,
                epoch: test_epoch,
                dc: 4,
                signed_dc: -4,
                is_test_dc: false,
                transport: "CfWss443",
                secure: true,
                endpoint: "secret-user-host.invalid".into(),
                phase: "stalled_after_pin",
                close_reason: "partial_reply_timeout",
                bytes_up: 512,
                bytes_down: 4096,
                first_response_ms: Some(120),
                last_down_age_ms: Some(15_000),
                duration_ms: 15_200,
                has_mtproto_response: true,
                sustained: false,
                transport_error_code: None,
                attempts: 1,
                dns_failures: 0,
                tls_ws_failures: 0,
                cooling_skips: 0,
                reconnect_count: 0,
            });
        }
        assert!(MEDIA_SESSIONS.lock().len() <= MAX_MEDIA_DIAG_SESSIONS);
        let recent = recent_media_sessions_json(test_epoch);
        assert!(!recent.is_empty());
        assert_eq!(recent[0]["signedDc"], -4);
        assert_eq!(recent[0]["phase"], "stalled_after_pin");
        // Non-allowlisted host MUST be redacted (never leaked).
        assert_ne!(
            recent[0]["endpoint"].as_str().unwrap(),
            "secret-user-host.invalid"
        );
        assert!(recent[0]["reconnectCount"].as_u64().unwrap() >= 1);
    }
}
