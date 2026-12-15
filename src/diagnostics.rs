//! In-process diagnostics for the developer screen. Capture is disabled by default.
//! Keep structured transport metadata only, never raw log text or host names.
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::ffi::{c_char, c_int, CString};
use std::sync::atomic::{AtomicUsize, Ordering};

const CAPACITY: usize = 96;
static BUFFER: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
// Odd generations capture events. A reader that spans off/on cannot repopulate the new buffer.
static GENERATION: AtomicUsize = AtomicUsize::new(0);

#[unsafe(no_mangle)]
pub extern "C" fn SetEventCapture(enabled: c_int) {
    let mut buffer = BUFFER.lock();
    if (GENERATION.load(Ordering::Relaxed) % 2 == 1) != (enabled != 0) {
        GENERATION.fetch_add(1, Ordering::Release);
        buffer.clear();
    }
}

/// Ownership passes to the caller, which uses FreeString even for an empty batch.
#[unsafe(no_mangle)]
pub extern "C" fn DrainEvents() -> *mut c_char {
    let batch = std::mem::take(&mut *BUFFER.lock());
    let lines = batch.into_iter().collect::<Vec<_>>().join("\n");
    CString::new(lines).map_or(std::ptr::null_mut(), CString::into_raw)
}

pub(crate) fn enabled() -> bool {
    GENERATION.load(Ordering::Relaxed) & 1 != 0
}

pub(crate) fn record(message: &str) {
    let generation = GENERATION.load(Ordering::Acquire);
    if generation & 1 == 0 {
        return;
    }
    let Some(event) = summarize(message) else {
        return;
    };
    let mut queue = BUFFER.lock();
    if GENERATION.load(Ordering::Relaxed) != generation {
        return;
    }
    if queue.len() == CAPACITY {
        queue.pop_front();
    }
    queue.push_back(event);
}

fn summarize(message: &str) -> Option<String> {
    let (_, after) = message.split_once("stage=")?;
    let stage = after.split_ascii_whitespace().next()?;
    match stage {
        "network_changed"
        | "mtproto_init"
        | "route_mode"
        | "route_health"
        | "route_preferred"
        | "candidate_plan"
        | "candidate_failed"
        | "dns"
        | "dns_failed"
        | "tcp_connect"
        | "tls"
        | "tls_address_retry"
        | "cf_sni_retry"
        | "ws_upgrade"
        | "route_pinned"
        | "route_aborted"
        | "routes_exhausted"
        | "route_budget"
        | "quality_sample"
        | "quality_degraded"
        | "tls_recovery"
        | "h2_probe"
        | "h2_failed"
        | "h2_response"
        | "transport_error"
        | "transport_response"
        | "transport_envelope_invalid"
        | "relay_end"
        | "cf_http_rate_limit"
        | "media_diag" => {}
        _ => return None,
    }
    let mut line = format!("stage={stage}");
    for part in message.split_ascii_whitespace() {
        let Some((key, raw)) = part.split_once('=') else {
            continue;
        };
        let raw = raw.trim_end_matches(']');
        let value = raw
            .strip_prefix("Some(")
            .and_then(|s| s.strip_suffix(')'))
            .unwrap_or(raw);
        let allowed = match key {
            "ordinal" | "epoch" | "network" | "dc" | "signed_dc" | "elapsed_ms" | "http"
            | "attempt" | "attempts" | "first_resp_ms" | "delivered_bytes" | "code" | "port"
            | "gen" | "net" | "ms" | "status" | "count" | "slow" | "err_code" | "tls_fail"
            | "dns_fail" | "tls_ws_fail" | "cooling" | "family_budget" => {
                value.len() <= 10 && value.parse::<i64>().is_ok()
            }
            "previous" | "state" => matches!(
                value,
                "Unknown" | "Probing" | "Healthy" | "Degraded" | "Cooldown" | "Unavailable"
            ),
            "pooled" | "after_payload" => matches!(value, "true" | "false"),
            "media" => matches!(value, "true" | "false" | "0" | "1"),
            "secure" | "verified" | "test" | "automatic" | "handover" | "resp" | "sustained" => {
                matches!(value, "true" | "false")
            }
            "route" | "first" | "kind" | "transport" | "family" | "mode" => matches!(
                value,
                "DirectWss"
                    | "WorkerWss"
                    | "CfWss"
                    | "CfH2Media"
                    | "Tcp"
                    | "h2"
                    | "ws"
                    | "CfWss443"
                    | "CfWs80"
                    | "WorkerWss443"
                    | "WorkerWs80"
                    | "TcpFallback"
                    | "wss"
                    | "tcp"
                    | "ipv4"
                    | "ipv6"
                    | "auto"
                    | "automatic"
                    | "manual"
                    | "tls"
                    | "strict"
                    | "tls_only"
                    | "cf_h2"
                    | "cf_h2_media"
                    | "cf_ws"
                    | "direct_ws"
                    | "worker_ws"
            ),
            "outcome" | "class" | "error" | "reason" | "phase" => matches!(
                value,
                "finished"
                    | "connected"
                    | "resolved"
                    | "verified"
                    | "certificate_rejected"
                    | "base_name_mismatch"
                    | "tls_protocol_error"
                    | "io_error"
                    | "timeout"
                    | "error"
                    | "tls_timeout"
                    | "tcp_timeout"
                    | "transport_error"
                    | "response_timeout"
                    | "failed"
                    | "refused"
                    | "tls"
                    | "tcp"
                    | "dns"
                    | "upgrade"
                    | "websocket"
                    | "network_changed"
                    | "dial_failed"
                    | "client_closed"
                    | "client_backpressure"
                    | "busy"
                    | "family_budget"
                    | "cooling"
                    | "rate_limited"
                    | "cancelled"
                    | "sustained"
                    | "transport"
                    | "none"
                    | "other"
                    | "h2_error"
                    | "service_stop"
                    | "upstream_eof"
                    | "upstream_read"
                    | "upstream_write"
                    | "upstream_timeout"
                    | "upstream_ws_close"
                    | "upstream_websocket"
                    | "client_read"
                    | "client_eof"
                    | "client_write"
                    | "client_idle_timeout"
                    | "first_response_timeout"
                    | "idle_timeout"
                    | "dns_failed"
                    | "tls_ws_waiting"
                    | "open_failed"
                    | "idle"
                    | "handover"
                    | "stalled_after_pin"
                    | "completed_bytes_client_closed"
                    | "opaque_bytes_client_closed"
                    | "bytes_received_unverified"
                    | "closed_before_response"
                    | "mid_transfer_drop"
                    | "error_after_mtproto_response"
                    | "error_before_response"
                    | "slow_replies"
                    | "partial_reply_timeout"
                    | "upstream_write_timeout"
                    | "tls_recovered"
                    | "previous_unhealthy"
                    | "first_response"
                    | "tls_unavailable"
                    | "deadline"
                    | "h2_verified"
                    | "h2_cooling"
                    | "h2_preflight"
                    | "h2_post"
            ),
            _ => false,
        };
        if allowed && line.len() + key.len() + value.len() + 2 <= 240 {
            line.push(' ');
            line.push_str(key);
            line.push('=');
            line.push_str(value);
        }
    }
    Some(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotfix_error_context_is_bounded_and_redacted() {
        let line = summarize(
            "[run=test ordinal=21 epoch=7 network=2] stage=transport_error route=Some(CfWss) \
             code=-444 after_payload=true dc=2 media=false secure=true pooled=false host=private token=private",
        )
        .unwrap();
        for field in [
            "ordinal=21",
            "epoch=7",
            "network=2",
            "route=CfWss",
            "code=-444",
            "after_payload=true",
            "dc=2",
            "media=false",
            "secure=true",
            "pooled=false",
        ] {
            assert!(line.contains(field), "{field}");
        }
        assert!(!line.contains("private"));
        assert!(line.len() <= 240);
        let change =
            summarize("stage=route_health previous=Healthy state=Cooldown host=private").unwrap();
        assert_eq!(change, "stage=route_health previous=Healthy state=Cooldown");
    }

    #[test]
    fn bounded_opt_in_feed_preserves_route_and_timing_without_identity_or_secrets() {
        fn drain() -> String {
            let ptr = DrainEvents();
            assert!(!ptr.is_null());
            unsafe { CString::from_raw(ptr).into_string().unwrap() }
        }
        let raw = "[run=abc ordinal=10 epoch=3 network=2] stage=route_pinned route=Some(CfWss) \
                   elapsed_ms=123 dc=2 media=false secure=false host=private.example \
                   key=my-key password=pw token=private status=private reason=credential";
        assert!(!crate::config::LOG_VERBOSE.load(Ordering::Relaxed));
        let formatted = std::cell::Cell::new(false);
        crate::ldebug!("stage=route_pinned kind=CfWss secure={}", {
            formatted.set(true);
            false
        });
        assert!(!formatted.get());
        record(raw);
        assert!(drain().is_empty());
        SetEventCapture(1);
        crate::ldebug!("stage=media_diag sid=private transport=CfWs80 secure=false phase=stalled_after_pin reason=partial_reply_timeout first_resp_ms=Some(351)");
        assert_eq!(drain(), "stage=media_diag transport=CfWs80 secure=false phase=stalled_after_pin reason=partial_reply_timeout first_resp_ms=351");
        crate::ldebug!("stage=route_preferred reason=sustained class=transport host=private");
        assert_eq!(
            drain(),
            "stage=route_preferred reason=sustained class=transport"
        );
        for _ in 0..CAPACITY + 2 {
            record(raw);
        }
        SetEventCapture(1);
        let batch = drain();
        assert_eq!(batch.lines().count(), CAPACITY);
        assert_eq!(batch.lines().next(), Some("stage=route_pinned ordinal=10 epoch=3 network=2 route=CfWss elapsed_ms=123 dc=2 media=false secure=false"));
        assert!(drain().is_empty());
        record(raw);
        SetEventCapture(0);
        SetEventCapture(1);
        assert!(drain().is_empty());
        SetEventCapture(0);
    }
}
