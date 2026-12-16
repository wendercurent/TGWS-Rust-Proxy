use crate::cfproxy::*;
use crate::config::*;
use crate::crypto::*;
use crate::faketls;
use crate::routing::{
    Candidate, CfTlsEpochGate, Evidence, FailureClass, Manager, RouteUse, Scope, SkipReason,
};
use crate::trace::{self, Route};
use crate::ws::*;
use crate::{ldebug, linfo, lwarn};
use byteorder::{ByteOrder, LittleEndian};
use rand::{Rng, RngCore};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

// ---------------------------------------------------------------------------
// Target resolution
// ---------------------------------------------------------------------------

pub(crate) const SHARED_DIRECT_WSS_IP: &str = "149.154.167.220";

/// Aggregate foreground search budget, separate from the watchdog for the
/// first request after a stream has been pinned. No application replay.
const SEARCH_BUDGET: Duration = Duration::from_secs(10);
const RESERVE_BUDGET: Duration = Duration::from_secs(3);
#[derive(Clone, Copy)]
struct RouteSearch {
    end: Option<tokio::time::Instant>,
}
impl RouteSearch {
    fn new() -> Self {
        Self {
            end: (route_mode() != RouteMode::Manual)
                .then(|| tokio::time::Instant::now() + SEARCH_BUDGET),
        }
    }
    fn remaining(&self) -> Option<Duration> {
        self.end
            .map(|d| d.saturating_duration_since(tokio::time::Instant::now()))
    }
    fn expired(&self) -> bool {
        self.remaining().is_some_and(|left| left.is_zero())
    }
    fn allowance(&self, candidate: &Candidate, tail: &[Candidate]) -> Option<Duration> {
        let mut left = self.remaining()?;
        if candidate.secure && tail.iter().any(|c| !c.secure) {
            left = left.saturating_sub(RESERVE_BUDGET);
        } else if !candidate.secure
            && candidate.kind != Route::Tcp
            && tail.iter().any(|c| c.kind == Route::Tcp)
        {
            left = left.saturating_sub(Duration::from_secs(1));
        }
        let cap = match candidate.kind {
            Route::WorkerWss => Duration::from_secs(3),
            Route::DirectWss if !tail.is_empty() => Duration::from_millis(3500),
            _ => SEARCH_BUDGET,
        };
        Some(left.min(cap))
    }
}
async fn limited_dial<F, T>(budget: Option<Duration>, dial: F) -> Result<T, WsError>
where
    F: std::future::Future<Output = Result<T, WsError>>,
{
    match budget {
        None => dial.await,
        Some(left) => tokio::time::timeout(left, dial)
            .await
            .map_err(|_| WsError::Timeout)?,
    }
}
fn compatible_h2(scope: Scope, proto: u32) -> bool {
    scope.dc.is_media != 0
        && scope.dc.is_test == 0
        && matches!(scope.dc.dc, 1..=5 | 203)
        && crate::cf_h2::h2_media_enabled()
        && crate::cf_h2::is_supported_media_proto(proto)
}

const MIN_FAILED_SESSION_TIME: Duration = Duration::from_millis(500);

pub fn resolve_configured_target(key: DcKey) -> Option<String> {
    select_direct_target(&DC_OPT.read(), key).map(str::to_owned)
}

fn configured_target(map: &HashMap<i32, String>, dc: i32, is_media: bool) -> Option<&String> {
    let media_target = is_media.then(|| map.get(&-dc)).flatten();
    media_target
        .filter(|target| !target.is_empty())
        .or_else(|| map.get(&dc).filter(|target| !target.is_empty()))
}

fn select_direct_target(map: &HashMap<i32, String>, key: DcKey) -> Option<&str> {
    configured_target(map, key.dc, key.is_media != 0).map(String::as_str)
}

pub fn resolve_fallback_target(dc: i32, is_media: bool, is_test: bool) -> String {
    if is_test {
        DC_TEST_IPS
            .get(&dc)
            .map(|s| s.to_string())
            .unwrap_or_default()
    } else {
        if is_media {
            if let Some(ip) = DC_OPT.read().get(&-dc) {
                return ip.clone();
            }
        }
        DC_DEFAULT_IPS
            .get(&dc)
            .map(|s| s.to_string())
            .unwrap_or_default()
    }
}

/// A matching resPQ nonce proves reachability, not the backend's DC or role.
/// A main connection on the media-only -1 host can fail later with -444.
/// Keep the signed relay DC independent of the legacy DC203 hostname alias.
pub(crate) fn direct_ws_host(dc: i32, media: bool) -> String {
    let effective_dc = DC_OVERRIDES.get(&dc).copied().unwrap_or(dc);
    let suffix = if media { "-1" } else { "" };
    format!("kws{effective_dc}{suffix}.web.telegram.org")
}

pub fn ws_domains(dc: i32, is_media: bool) -> Vec<String> {
    vec![direct_ws_host(dc, is_media)]
}

pub fn ws_path_for(is_test: bool) -> &'static str {
    if is_test {
        WS_PATH_TEST
    } else {
        WS_PATH
    }
}

pub fn media_tag(is_media: bool) -> &'static str {
    if is_media {
        " media"
    } else {
        ""
    }
}

pub fn is_media_int(b: bool) -> i32 {
    if b {
        1
    } else {
        0
    }
}

// ---------------------------------------------------------------------------
// WsPool — порт proxy/pool.py::_WsPool
// refilling-backoff (1s..3600s), rotation протухших, fronting-first.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct DcSlot {
    pub dc: i32,
    pub is_media: i32,
}

pub struct PoolEntry {
    pub ws: RawWebSocket,
    pub created: f64, // monotonic, как time.monotonic() в оригинале
}

struct SlotState {
    queue: Mutex<VecDeque<PoolEntry>>,
    refilling: AtomicI32,
    last_used: Mutex<Option<(u64, f64)>>,
    last_refill_spec: Mutex<Option<(String, Vec<String>)>>,
}

pub struct WsPool {
    slots: Mutex<HashMap<DcSlot, Arc<SlotState>>>,
    rotating: Mutex<HashSet<DcSlot>>,
    refill_failures: Mutex<HashMap<(u64, DcSlot), (u32, f64)>>,
    cancel_token: CancellationToken,
}

impl WsPool {
    pub fn new(cancel_token: CancellationToken) -> WsPool {
        WsPool {
            slots: Mutex::new(HashMap::new()),
            rotating: Mutex::new(HashSet::new()),
            refill_failures: Mutex::new(HashMap::new()),
            cancel_token,
        }
    }

    async fn get_slot(&self, slot: DcSlot) -> Arc<SlotState> {
        let mut map = self.slots.lock().await;
        map.entry(slot)
            .or_insert_with(|| {
                Arc::new(SlotState {
                    queue: Mutex::new(VecDeque::with_capacity(16)),
                    refilling: AtomicI32::new(0),
                    last_used: Mutex::new(None),
                    last_refill_spec: Mutex::new(None),
                })
            })
            .clone()
    }

    pub async fn get(
        self: &Arc<Self>,
        dc: i32,
        is_media: bool,
        preferred: Option<&str>,
    ) -> Option<RawWebSocket> {
        const MAX_CHECKOUT_PROBES: usize = MAX_POOL_SIZE as usize;
        const CHECKOUT_BUDGET: Duration = Duration::from_millis(1200);

        let slot = DcSlot {
            dc,
            is_media: is_media_int(is_media),
        };
        let state = self.get_slot(slot).await;
        let started = std::time::Instant::now();
        let epoch = trace::network();
        *state.last_used.lock().await = Some((epoch, now_monotonic()));
        let mut stale_skipped = 0usize;

        for _ in 0..MAX_CHECKOUT_PROBES {
            if started.elapsed() >= CHECKOUT_BUDGET || trace::network() != epoch {
                break;
            }
            let now = now_monotonic();
            let candidate = {
                let mut q = state.queue.lock().await;
                let live_epoch = trace::network();
                if live_epoch != epoch {
                    break;
                }
                q.retain(|entry| {
                    now - entry.created < WS_POOL_REUSE_MAX_AGE
                        && !entry.ws.is_closed()
                        && (route_mode() != RouteMode::TlsOnly || entry.ws.secure)
                        && entry.ws.network == live_epoch
                });
                let index = q
                    .iter()
                    .position(|entry| preferred.is_none_or(|host| entry.ws.peer_domain == host));
                index
                    .and_then(|index| q.remove(index))
                    .map(|entry| entry.ws)
            };

            let Some(ws) = candidate else {
                break;
            };
            let Some(remaining) = CHECKOUT_BUDGET.checked_sub(started.elapsed()) else {
                stale_skipped += 1;
                drop(ws);
                break;
            };
            let healthy = matches!(
                tokio::time::timeout(remaining, ws.check_idle()).await,
                Ok(true)
            );
            if healthy && ws.network == trace::network() {
                trace::event(
                    "pool_checkout",
                    format_args!(
                        "result=hit wait_ms={} skipped_stale={stale_skipped}",
                        started.elapsed().as_millis()
                    ),
                );
                STATS.pool_hits.fetch_add(1, Ordering::Relaxed);
                return Some(ws);
            }
            stale_skipped += 1;
            drop(ws);
        }

        if stale_skipped > 0 {
            trace::event(
                "pool_checkout",
                format_args!(
                    "result=stale wait_ms={} skipped_stale={stale_skipped}",
                    started.elapsed().as_millis()
                ),
            );
        } else {
            trace::event("pool_checkout", format_args!("result=miss"));
        }
        STATS.pool_misses.fetch_add(1, Ordering::Relaxed);
        None
    }

    pub async fn evict_stale_epoch(&self, epoch: u64) {
        let target_gen = trace::NetworkKind::generation(epoch);
        let slots: Vec<Arc<SlotState>> = {
            let map = self.slots.lock().await;
            map.values().cloned().collect()
        };
        for state in slots {
            let mut q = state.queue.lock().await;
            let live_epoch = trace::network();
            let live_gen = trace::NetworkKind::generation(live_epoch);
            if target_gen < live_gen {
                q.retain(|entry| {
                    trace::NetworkKind::generation(entry.ws.network) >= target_gen
                        && !entry.ws.is_closed()
                });
            } else {
                q.retain(|entry| entry.ws.network == live_epoch && !entry.ws.is_closed());
            }
        }
        let mut failures = self.refill_failures.lock().await;
        let live_epoch = trace::network();
        let live_gen = trace::NetworkKind::generation(live_epoch);
        if target_gen < live_gen {
            failures.retain(|(seen, _), _| trace::NetworkKind::generation(*seen) >= target_gen);
        } else {
            failures.retain(|(seen, _), _| *seen == live_epoch);
        }
    }

    async fn schedule_refill(
        self: &Arc<Self>,
        slot: DcSlot,
        target_ip: String,
        domains: Vec<String>,
        limit: usize,
    ) {
        // Backoff как в оригинале: не раньше _refill_after.
        {
            let failures = self.refill_failures.lock().await;
            if let Some((_, after)) = failures.get(&(trace::network(), slot)) {
                if now_monotonic() < *after {
                    return;
                }
            }
        }
        let state = self.get_slot(slot).await;
        if state
            .refilling
            .compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        // pool_size <= 0 — преконнект отключён (как pool_size=0 в оригинале).
        if self.cancel_token.is_cancelled()
            || !secure_transport_enabled()
            || POOL_SIZE.load(Ordering::Relaxed) <= 0
        {
            state.refilling.store(0, Ordering::SeqCst);
            return;
        }
        let pool = self.clone();
        spawn_refill_task(pool, slot, state, target_ip, domains, limit);
    }

    async fn refill(
        self: Arc<Self>,
        slot: DcSlot,
        state: Arc<SlotState>,
        target_ip: String,
        domains: Vec<String>,
        limit: usize,
    ) {
        let _guard = RefillGuard {
            state: state.clone(),
        };
        let epoch = trace::network();
        let cur_len = {
            let mut queue = state.queue.lock().await;
            queue.retain(|entry| {
                entry.ws.network == epoch
                    && !entry.ws.is_closed()
                    && now_monotonic() - entry.created < WS_POOL_REUSE_MAX_AGE
            });
            queue.len()
        };
        let pool_size =
            (POOL_SIZE.load(Ordering::Relaxed).clamp(0, MAX_POOL_SIZE) as usize).min(limit);
        if cur_len >= pool_size {
            return;
        }

        // The background dial budget allows one handshake per host. Filling
        // the same slot concurrently only caused sibling attempts to hit Busy.
        let mut connected = 0;
        let mut busy_only = false;
        for _ in cur_len..pool_size {
            let ws_res = tokio::select! {
                _ = self.cancel_token.cancelled() => return,
                _ = trace::network_changed(epoch) => return,
                ws = connect_one_ws_result(&target_ip, &domains, WS_PATH, WS_POOL_CONNECT_TIMEOUT) => ws,
            };
            let ws = match ws_res {
                Ok(ws) => ws,
                Err(WsError::Busy) => {
                    busy_only = true;
                    break;
                }
                Err(WsError::NetworkChanged | WsError::Canceled) => return,
                Err(_) => break,
            };
            {
                let mut queue = state.queue.lock().await;
                if ws.network != epoch || epoch != trace::network() {
                    return;
                }
                queue.push_back(PoolEntry {
                    ws,
                    created: now_monotonic(),
                });
            }
            connected += 1;
        }

        if self.cancel_token.is_cancelled() || epoch != trace::network() {
            return;
        }
        if connected > 0 {
            *state.last_refill_spec.lock().await = Some((target_ip, domains));
            self.clear_refill_failure(epoch, slot).await;
            self.schedule_rotation(slot).await;
        } else if busy_only {
            ldebug!(
                "WS pool refill deferred for DC{}{}: preconnect busy",
                slot.dc,
                if slot.is_media != 0 { "m" } else { "" }
            );
        } else {
            // Экспоненциальный backoff 1s..30s как в оригинале.
            let mut failures = self.refill_failures.lock().await;
            if trace::network() != epoch {
                return;
            }
            failures.retain(|(network, _), _| *network == epoch);
            let key = (epoch, slot);
            let count = failures.get(&key).map(|(c, _)| *c).unwrap_or(0) + 1;
            let shift = (count - 1).min(12);
            let delay = (WS_POOL_REFILL_BACKOFF_INITIAL * (2u64.pow(shift) as f64))
                .min(WS_POOL_REFILL_BACKOFF_MAX);
            failures.insert(key, (count, now_monotonic() + delay));
            drop(failures);
            linfo!(
                "WS pool refill failed for DC{}{}, retry in {:.0}s",
                slot.dc,
                if slot.is_media != 0 { "m" } else { "" },
                delay
            );
        }
        ldebug!(
            "WS pool refilled DC{}{}: {} ready",
            slot.dc,
            if slot.is_media != 0 { "m" } else { "" },
            state.queue.lock().await.len()
        );
    }

    async fn clear_refill_failure(&self, epoch: u64, slot: DcSlot) {
        self.refill_failures.lock().await.remove(&(epoch, slot));
    }

    async fn schedule_rotation(self: &Arc<Self>, slot: DcSlot) {
        {
            let mut rotating = self.rotating.lock().await;
            if rotating.contains(&slot) {
                return;
            }
            rotating.insert(slot);
        }
        let pool = self.clone();
        let cancel = self.cancel_token.clone();
        spawn_rotate_task(pool, slot, cancel);
    }

    async fn should_replenish_after_rotation(
        &self,
        slot: DcSlot,
        now: f64,
        epoch: u64,
    ) -> Option<(String, Vec<String>)> {
        if self.cancel_token.is_cancelled()
            || !secure_transport_enabled()
            || POOL_SIZE.load(Ordering::Relaxed) <= 0
        {
            return None;
        }
        let state = {
            let map = self.slots.lock().await;
            map.get(&slot)?.clone()
        };
        let (used_epoch, used_at) = (*state.last_used.lock().await)?;
        if used_epoch != epoch || now - used_at > WS_POOL_ACTIVE_REFILL_WINDOW {
            return None;
        }
        let spec = state.last_refill_spec.lock().await.clone();
        spec
    }

    async fn rotate(self: Arc<Self>, slot: DcSlot, cancel: CancellationToken) {
        let mut replenish: Option<(String, Vec<String>)> = None;
        loop {
            // Спим до ближайшего протухания, но не реже CHECK_INTERVAL.
            let sleep_dur = {
                let map = self.slots.lock().await;
                match map.get(&slot) {
                    Some(state) => {
                        let q = state.queue.lock().await;
                        if q.is_empty() {
                            None
                        } else {
                            let now = now_monotonic();
                            let min_expires = q
                                .iter()
                                .map(|e| e.created + WS_POOL_REUSE_MAX_AGE)
                                .fold(f64::INFINITY, f64::min);
                            Some((min_expires - now).clamp(0.0, WS_POOL_CHECK_INTERVAL))
                        }
                    }
                    None => None,
                }
            };
            let sleep_dur = match sleep_dur {
                Some(d) => d,
                None => break,
            };
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(Duration::from_secs_f64(sleep_dur)) => {}
            }

            let now = now_monotonic();
            let current_epoch = trace::network();
            let expired_count: usize;
            let ready_count: usize;
            {
                let map = self.slots.lock().await;
                let state = match map.get(&slot) {
                    Some(s) => s.clone(),
                    None => break,
                };
                let mut q = state.queue.lock().await;
                let mut ready = VecDeque::with_capacity(q.len());
                let mut expired = Vec::new();
                while let Some(e) = q.pop_front() {
                    if now - e.created >= WS_POOL_REUSE_MAX_AGE
                        || e.ws.is_closed()
                        || e.ws.network != current_epoch
                    {
                        expired.push(e.ws);
                    } else {
                        ready.push_back(e);
                    }
                }
                expired_count = expired.len();
                *q = ready;
                ready_count = q.len();
                for ws in expired {
                    tokio::spawn(async move {
                        ws.close().await;
                    });
                }
            }
            if expired_count > 0 {
                ldebug!(
                    "WS pool rotated DC{}{}: {} stale, {} ready",
                    slot.dc,
                    if slot.is_media != 0 { "m" } else { "" },
                    expired_count,
                    ready_count
                );
            }
            if ready_count == 0 {
                if expired_count > 0 && !cancel.is_cancelled() {
                    replenish = self
                        .should_replenish_after_rotation(slot, now, current_epoch)
                        .await;
                }
                break;
            }
        }
        self.rotating.lock().await.remove(&slot);
        if let Some((target_ip, domains)) = replenish {
            self.schedule_refill(slot, target_ip, domains, 1).await;
        }
    }

    pub async fn warmup(self: &Arc<Self>, dc_opt_map: &HashMap<i32, String>) {
        let mut keys: Vec<i32> = dc_opt_map.keys().copied().collect();
        keys.sort_unstable();
        let mut warmed = HashSet::new();
        for dc in keys {
            let logical_dc = dc.abs();
            let roles: &[bool] = if dc > 0 { &[false, true] } else { &[true] };
            for &is_media in roles {
                let slot = DcSlot {
                    dc: logical_dc,
                    is_media: is_media_int(is_media),
                };
                if !warmed.insert(slot) {
                    continue;
                }
                let Some(target) =
                    resolve_configured_target(DcKey::new(logical_dc, is_media, false))
                else {
                    continue;
                };
                self.schedule_refill(slot, target, ws_domains(logical_dc, is_media), 1)
                    .await;
            }
        }
        linfo!("WS pool warmup started for {} slot(s)", warmed.len());
    }

    pub async fn idle_count(&self) -> usize {
        let map = self.slots.lock().await;
        let mut count = 0;
        for s in map.values() {
            count += s.queue.lock().await.len();
        }
        count
    }

    pub async fn close_all(&self) {
        let map = self.slots.lock().await;
        for s in map.values() {
            let mut q = s.queue.lock().await;
            for e in q.drain(..) {
                tokio::spawn(async move {
                    e.ws.close().await;
                });
            }
        }
    }

    pub async fn reset(&self) {
        self.close_all().await;
        self.slots.lock().await.clear();
        self.rotating.lock().await.clear();
        self.refill_failures.lock().await.clear();
    }
}

// RefillGuard снимает флаг refilling при выходе (аналог finally: discard).
struct RefillGuard {
    state: Arc<SlotState>,
}
impl Drop for RefillGuard {
    fn drop(&mut self) {
        self.state.refilling.store(0, Ordering::SeqCst);
    }
}

// Синхронные спавн-хелперы: разрывают цикл типов async-future
// (schedule_refill → refill → schedule_rotation → rotate → schedule_refill),
// о который спотыкается rustc (E0391). Sync-fn не вкладывает future одной
// async-функции в другую — внутри только JoinHandle.
fn spawn_refill_task(
    pool: Arc<WsPool>,
    slot: DcSlot,
    state: Arc<SlotState>,
    target_ip: String,
    domains: Vec<String>,
    limit: usize,
) {
    tokio::spawn(async move {
        pool.refill(slot, state, target_ip, domains, limit).await;
    });
}

fn spawn_rotate_task(pool: Arc<WsPool>, slot: DcSlot, cancel: CancellationToken) {
    tokio::spawn(async move {
        pool.rotate(slot, cancel).await;
    });
}

// ---------------------------------------------------------------------------
// CfWorkerPool — порт proxy/pool.py::_CfWorkerPool
// ---------------------------------------------------------------------------

pub struct ProxyPools {
    pub(crate) routes: parking_lot::Mutex<Manager>,
    pub ws: Arc<WsPool>,
}

impl ProxyPools {
    pub fn new(cancel_token: CancellationToken) -> Self {
        Self {
            routes: parking_lot::Mutex::default(),
            ws: Arc::new(WsPool::new(cancel_token)),
        }
    }

    pub async fn close_all(&self) {
        self.ws.close_all().await;
    }

    pub async fn reset(&self) {
        self.ws.reset().await;
    }
}

// ---------------------------------------------------------------------------
// HTTP transport detection
// ---------------------------------------------------------------------------

pub fn is_http_transport(data: &[u8]) -> bool {
    if data.len() < 4 {
        return false;
    }
    &data[..4] == b"POST"
        || &data[..3] == b"GET"
        || &data[..4] == b"HEAD"
        || (data.len() >= 7 && &data[..7] == b"OPTIONS")
}

// ---------------------------------------------------------------------------
// Bridge WS — generic core + TcpStream wrapper.
// Сессионная статистика как в bridge_ws_reencrypt оригинала.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct BridgeSummary {
    close_reason: &'static str,
    bytes_up: u64,
    bytes_down: u64,
    first_response_ms: Option<u64>,
    last_down_age_ms: Option<u64>,
    duration_ms: u64,
    has_response: bool,
    sustained: bool,
    transport_error_code: Option<i32>,
}

#[cfg(test)]
impl BridgeSummary {
    fn succeeded(&self) -> bool {
        self.bytes_up > 0 && self.bytes_down >= 32
    }
}

// Flush buffered FakeTLS records before counting delivery or waiting for the next upstream frame.
pub(crate) async fn write_client_payload<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    data: &[u8],
) -> std::io::Result<()> {
    writer.write_all(data).await?;
    writer.flush().await
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
async fn bridge_ws<R, W>(
    conn_read: R,
    conn_write: W,
    ws: RawWebSocket,
    label: String,
    dc: i32,
    is_media: bool,
    splitter: Option<MsgSplitter>,
    clt_dec: TrackedStream,
    clt_enc: TrackedStream,
    tg_enc: TrackedStream,
    tg_dec: TrackedStream,
    cancel_token: CancellationToken,
    probe_timeout: Option<Duration>,
    observe: impl FnMut(Evidence),
) -> bool
where
    R: AsyncReadExt + Unpin + Send + 'static,
    W: AsyncWriteExt + Unpin + Send + 'static,
{
    bridge_ws_detailed(
        conn_read,
        conn_write,
        ws,
        label,
        dc,
        is_media,
        splitter,
        clt_dec,
        clt_enc,
        tg_enc,
        tg_dec,
        cancel_token,
        probe_timeout,
        observe,
    )
    .await
    .succeeded()
}

// A large upload may span a full response interval before the peer can reply.
// Only completed writes extend the deadline, up to three intervals in total.
async fn wait_for_first_response_timeout(
    mut upload_progress: tokio::sync::watch::Receiver<bool>,
    timeout: Option<Duration>,
) {
    let Some(timeout) = timeout else {
        return std::future::pending().await;
    };
    if upload_progress.wait_for(|sent| *sent).await.is_err() {
        return std::future::pending().await;
    }
    let hard_deadline = tokio::time::Instant::now() + timeout.saturating_mul(3);
    loop {
        let deadline = (tokio::time::Instant::now() + timeout).min(hard_deadline);
        tokio::select! {
            biased;
            _ = tokio::time::sleep_until(deadline) => return,
            change = upload_progress.changed() => {
                if change.is_err() {
                    tokio::time::sleep_until(deadline).await;
                    return;
                }
            }
        }
    }
}

// A client write may block while the upstream is healthy. Snapshot the
// sample at reception and deduct only earlier client waits since the upload.
// A concurrent new upload starts a new sample without inheriting those waits.
#[derive(Default)]
struct FirstReplyClock(parking_lot::Mutex<Option<(Instant, Duration)>>);
impl FirstReplyClock {
    fn sent(&self) {
        if route_mode() != RouteMode::Manual {
            *self.0.lock() = Some((Instant::now(), Duration::ZERO));
        }
    }

    fn received(&self, at: Instant) -> Option<u32> {
        self.0.lock().map(|(sent, local_wait)| {
            at.saturating_duration_since(sent)
                .saturating_sub(local_wait)
                .as_millis()
                .min(u32::MAX as u128) as u32
        })
    }

    fn client_wait(&self, before: Instant) {
        if let Some((sent, local_wait)) = self.0.lock().as_mut() {
            *local_wait += before.max(*sent).elapsed();
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn bridge_ws_detailed<R, W>(
    conn_read: R,
    conn_write: W,
    ws: RawWebSocket,
    label: String,
    dc: i32,
    is_media: bool,
    mut splitter: Option<MsgSplitter>,
    mut clt_dec: TrackedStream,
    mut clt_enc: TrackedStream,
    mut tg_enc: TrackedStream,
    mut tg_dec: TrackedStream,
    cancel_token: CancellationToken,
    probe_timeout: Option<Duration>,
    mut observe: impl FnMut(Evidence),
) -> BridgeSummary
where
    R: AsyncReadExt + Unpin + Send + 'static,
    W: AsyncWriteExt + Unpin + Send + 'static,
{
    let started = std::time::Instant::now();
    let activity = parking_lot::Mutex::new(started);
    let mut conn_read = conn_read;
    let mut conn_write = conn_write;
    let mut up_bytes = 0;
    let sent_payload = AtomicBool::new(false);
    let clock = FirstReplyClock::default();
    let (sent_tx, sent_rx) = tokio::sync::watch::channel(false);
    let mut down_bytes = 0;
    let mut upstream_read = 0;
    let mut replies = trace::ReplyObserver::for_session();
    let mut next_tls_check = None;
    let mut last_relay_update = None;
    let mut first_response_ms = None;
    let mut last_down_at: Option<Instant> = None;
    let mut sustained = false;
    let mut has_response = false;
    let mut framed = false;
    let mut invalid_envelope = false;
    let mut transport_error = false;
    let mut transport_error_code: Option<i32> = None;
    let close_reason = {
        let up = async {
            let mut buf = vec![0; WS_BRIDGE_CHUNK_SIZE];
            loop {
                let n = match conn_read.read(&mut buf).await {
                    Ok(0) => {
                        if let Some(splitter) = splitter.as_mut() {
                            let tail = splitter.flush();
                            if let Err(err) = ws.send_batch(&tail).await {
                                return if matches!(err, WsError::Timeout) {
                                    "upstream_write_timeout"
                                } else {
                                    "upstream_write"
                                };
                            }
                        }
                        return "client_eof";
                    }
                    Ok(n) => n,
                    Err(_) => return "client_read",
                };
                let chunk = &mut buf[..n];
                clt_dec.xor(chunk);
                tg_enc.xor(chunk);
                let sent = if let Some(splitter) = splitter.as_mut() {
                    let parts = splitter.split(chunk);
                    let bytes = parts.iter().map(Vec::len).sum::<usize>();
                    ws.send_batch(&parts).await.map(|_| bytes)
                } else {
                    ws.send_data(chunk).await.map(|_| n)
                };
                let sent = match sent {
                    Ok(sent) => sent,
                    Err(WsError::Timeout) => return "upstream_write_timeout",
                    Err(_) => return "upstream_write",
                };
                if sent == 0 {
                    continue;
                }
                clock.sent();
                if up_bytes == 0 {
                    sent_payload.store(true, Ordering::Release);
                    ldebug!(
                        "[{}] stage=first_upstream_payload elapsed_ms={}",
                        label,
                        started.elapsed().as_millis()
                    );
                }
                up_bytes += sent;
                let _ = sent_tx.send(true);
                STATS.bytes_up.fetch_add(sent as i64, Ordering::Relaxed);
                *activity.lock() = std::time::Instant::now();
            }
        };
        let down = async {
            let first_response_wait = wait_for_first_response_timeout(sent_rx, probe_timeout);
            tokio::pin!(first_response_wait);
            loop {
                // An unfinished MTProto frame is evidence of expected downstream
                // bytes. A silent socket after a complete frame can be idle or
                // carry a one-way ACK. Do not penalize that socket.
                let partial = replies.incomplete() && route_mode() != RouteMode::Manual;
                let incoming = tokio::select! {
                    _=tokio::time::sleep(PARTIAL_REPLY_TIMEOUT), if partial => return "partial_reply_timeout",
                    _ = &mut first_response_wait, if probe_timeout.is_some() && !has_response && !transport_error && !partial => {
                        return "first_response_timeout";
                    }
                    incoming = ws.recv() => incoming,
                };
                let mut data = match incoming {
                    Ok(data) if data.is_empty() => continue,
                    Ok(data) => data,
                    Err(WsError::Timeout) if route_mode() != RouteMode::Manual => {
                        return "partial_reply_timeout"
                    }
                    Err(WsError::Closed(code)) => {
                        trace::event("upstream_end", format_args!("kind=ws_close code={code:?}"));
                        return "upstream_ws_close";
                    }
                    Err(WsError::Io(error)) => {
                        trace::event(
                            "upstream_end",
                            format_args!("kind={} errno={:?}", error.kind(), error.raw_os_error()),
                        );
                        return if error.kind() == std::io::ErrorKind::UnexpectedEof {
                            "upstream_eof"
                        } else {
                            "upstream_read"
                        };
                    }
                    Err(_) => {
                        trace::event("upstream_end", format_args!("kind=ws_protocol_or_write"));
                        return "upstream_websocket";
                    }
                };
                if upstream_read == 0 {
                    trace::event(
                        "first_upstream_frame",
                        format_args!("message_bytes={}", data.len()),
                    );
                }
                upstream_read += data.len();
                STATS
                    .bytes_upstream_received
                    .fetch_add(data.len() as i64, Ordering::Relaxed);
                tg_dec.xor(&mut data);
                let mut complete_reply = false;
                replies.observe(&data, |class| match class {
                    trace::ReplyClass::TransportError(code) if !transport_error => {
                        transport_error = true;
                        transport_error_code = Some(code);
                        trace::transport_error(code, framed);
                        observe(Evidence::TransportError(code));
                    }
                    trace::ReplyClass::FramedPayload => {
                        framed = true;
                        complete_reply = true;
                    }
                    trace::ReplyClass::InvalidEnvelope if !invalid_envelope && !transport_error => {
                        invalid_envelope = true;
                        trace::event(
                            "transport_envelope_invalid",
                            format_args!("direction=downstream"),
                        );
                        observe(Evidence::InvalidEnvelope);
                    }
                    _ => {}
                });
                clt_enc.xor(&mut data);
                let before_write = Instant::now();
                let latency = if !has_response {
                    clock.received(before_write)
                } else {
                    None
                };
                match tokio::time::timeout(
                    CLIENT_WRITE_TIMEOUT,
                    write_client_payload(&mut conn_write, &data),
                )
                .await
                {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => {
                        trace::event(
                            "client_end",
                            format_args!("kind={} errno={:?}", error.kind(), error.raw_os_error()),
                        );
                        return "client_write";
                    }
                    Err(_) => return "client_backpressure",
                }
                if !has_response {
                    clock.client_wait(before_write);
                }
                if down_bytes == 0 {
                    ldebug!(
                        "[{}] stage=first_downstream_payload elapsed_ms={}",
                        label,
                        started.elapsed().as_millis()
                    );
                }
                down_bytes += data.len();
                last_down_at = Some(std::time::Instant::now());
                let verified = down_bytes >= 32
                    && framed
                    && !transport_error
                    && !invalid_envelope
                    && sent_payload.load(Ordering::Relaxed);
                if verified && !has_response {
                    has_response = true;
                    first_response_ms = Some(started.elapsed().as_millis() as u64);
                    trace::event(
                        "transport_response",
                        format_args!("delivered_bytes={down_bytes}"),
                    );
                    if let Some(ms) = latency {
                        observe(Evidence::ReplyLatency(ms));
                    }
                    observe(Evidence::ProtocolResponse);
                    if !ws.secure && offers_ws_reserve(ws.network) && automatic_order() {
                        next_tls_check =
                            Some(tokio::time::Instant::now() + crate::routing::TLS_PROBE_INTERVAL);
                    }
                } else if verified
                    && complete_reply
                    && next_tls_check.is_some_and(|at| tokio::time::Instant::now() >= at)
                {
                    // A long-lived relay can become eligible again without another
                    // connection. No timer or background traffic on an idle stream.
                    next_tls_check =
                        Some(tokio::time::Instant::now() + crate::routing::TLS_PROBE_INTERVAL);
                    observe(Evidence::ProtocolResponse);
                }
                if verified
                    && last_relay_update
                        .is_none_or(|last: Instant| last.elapsed() >= Duration::from_secs(3))
                {
                    trace::mark_relay();
                    last_relay_update = Some(Instant::now());
                }
                if verified && down_bytes >= 32 * 1024 && !sustained {
                    sustained = true;
                    observe(Evidence::Sustained);
                }
                STATS
                    .bytes_down
                    .fetch_add(data.len() as i64, Ordering::Relaxed);
                *activity.lock() = std::time::Instant::now();
                if transport_error {
                    let _ = tokio::time::timeout(WS_WRITE_TIMEOUT, conn_write.shutdown()).await;
                    return "transport_error";
                }
            }
        };
        let watchdog = async {
            let mut interval = tokio::time::interval(BRIDGE_PING_INTERVAL);
            interval.tick().await;
            loop {
                interval.tick().await;
                let idle = activity.lock().elapsed();
                if idle >= BRIDGE_READ_TIMEOUT {
                    return "idle_timeout";
                }
                if idle >= BRIDGE_PING_INTERVAL && ws.send_ping().await.is_err() {
                    return "upstream_ping_write";
                }
            }
        };

        // The first terminal event owns the session. Dropping the other
        // directions also interrupts a blocked write or a partial WS frame.
        tokio::select! {
            _ = cancel_token.cancelled() => "service_stop",
            reason = up => reason,
            reason = down => reason,
            reason = watchdog => reason,
        }
    };
    if replies.incomplete() {
        trace::event(
            "transport_record_incomplete",
            format_args!("direction=downstream"),
        );
    }
    trace::event("relay_end", format_args!("reason={close_reason} read_bytes={upstream_read} up_bytes={up_bytes} down_bytes={down_bytes}"));
    if !transport_error
        && !invalid_envelope
        && up_bytes > 0
        && route_mode() != RouteMode::Manual
        && matches!(
            close_reason,
            "partial_reply_timeout" | "upstream_write_timeout"
        )
    {
        observe(Evidence::ResponseTimeout);
    } else if !has_response && !transport_error && !invalid_envelope && up_bytes > 0 {
        if matches!(
            close_reason,
            "probe_timeout" | "first_response_timeout" | "idle_timeout" | "upstream_write_timeout"
        ) {
            observe(Evidence::ResponseTimeout);
        } else if close_reason.starts_with("upstream_") {
            observe(Evidence::PeerFailure);
        }
    }
    let elapsed = started.elapsed();
    linfo!(
        "[{}] stage=close dc={} media={} transport=ws reason={} up_bytes={} down_bytes={} duration_ms={} down_bps={}",
        label, dc, is_media, close_reason, up_bytes, down_bytes, elapsed.as_millis(),
        (down_bytes as f64 / elapsed.as_secs_f64().max(0.001)) as u64
    );
    // A competing write may have been cancelled after sending part of a
    // frame. Drop the stream rather than appending a Close to partial bytes.
    BridgeSummary {
        close_reason,
        bytes_up: up_bytes as u64,
        bytes_down: down_bytes as u64,
        first_response_ms,
        last_down_age_ms: last_down_at.map(|t| t.elapsed().as_millis() as u64),
        duration_ms: elapsed.as_millis() as u64,
        has_response,
        sustained,
        transport_error_code,
    }
}

pub async fn bridge_tcp<CR, CW>(
    c_read: CR,
    c_write: CW,
    remote: TcpStream,
    clt_dec: TrackedStream,
    clt_enc: TrackedStream,
    tg_enc: TrackedStream,
    tg_dec: TrackedStream,
    cancel_token: CancellationToken,
) where
    CR: AsyncReadExt + Unpin + Send + 'static,
    CW: AsyncWriteExt + Unpin + Send + 'static,
{
    bridge_tcp_observed(
        c_read,
        c_write,
        remote,
        clt_dec,
        clt_enc,
        tg_enc,
        tg_dec,
        cancel_token,
        None,
        |_| {},
    )
    .await;
}

enum TcpClose {
    UpstreamEof,
    UpstreamRead,
    UpstreamWrite,
    UpstreamTimeout,
    ClientRead,
    ClientIdleTimeout,
    ClientWrite,
    ClientBackpressure,
    FirstResponseTimeout,
    PartialResponseTimeout,
    TransportError,
}

impl TcpClose {
    fn as_str(&self) -> &'static str {
        match self {
            Self::UpstreamEof => "upstream_eof",
            Self::UpstreamRead => "upstream_read",
            Self::UpstreamWrite => "upstream_write",
            Self::UpstreamTimeout => "upstream_timeout",
            Self::ClientRead => "client_read",
            Self::ClientIdleTimeout => "client_idle_timeout",
            Self::ClientWrite => "client_write",
            Self::ClientBackpressure => "client_backpressure",
            Self::FirstResponseTimeout => "first_response_timeout",
            Self::PartialResponseTimeout => "partial_reply_timeout",
            Self::TransportError => "transport_error",
        }
    }
}

async fn bridge_tcp_observed<CR, CW>(
    mut c_read: CR,
    mut c_write: CW,
    mut remote: TcpStream,
    mut clt_dec: TrackedStream,
    mut clt_enc: TrackedStream,
    mut tg_enc: TrackedStream,
    mut tg_dec: TrackedStream,
    cancel_token: CancellationToken,
    first_response_timeout: Option<Duration>,
    mut observe: impl FnMut(Evidence),
) -> BridgeSummary
where
    CR: AsyncReadExt + Unpin + Send + 'static,
    CW: AsyncWriteExt + Unpin + Send + 'static,
{
    let started = Instant::now();
    let mut transport_error_code = None;
    let mut first_response_ms = None;
    let mut last_down_at = None;
    let (mut r_read, mut r_write) = remote.split();
    let clock = FirstReplyClock::default();
    let up_bytes = std::sync::atomic::AtomicUsize::new(0);
    let (sent_tx, sent_rx) = tokio::sync::watch::channel(false);
    let up = async {
        let mut buffer = vec![0; WS_BRIDGE_CHUNK_SIZE];
        loop {
            let n = match tokio::time::timeout(BRIDGE_READ_TIMEOUT, c_read.read(&mut buffer)).await
            {
                Ok(Ok(0)) => {
                    match tokio::time::timeout(WS_WRITE_TIMEOUT, r_write.shutdown()).await {
                        Ok(Ok(())) => return Ok::<(), TcpClose>(()),
                        Ok(Err(_)) => return Err(TcpClose::UpstreamWrite),
                        Err(_) => return Err(TcpClose::UpstreamTimeout),
                    }
                }
                Ok(Ok(n)) => n,
                Ok(Err(_)) => return Err(TcpClose::ClientRead),
                Err(_) => return Err(TcpClose::ClientIdleTimeout),
            };
            let chunk = &mut buffer[..n];
            clt_dec.xor(chunk);
            tg_enc.xor(chunk);
            match tokio::time::timeout(WS_DATA_WRITE_TIMEOUT, r_write.write_all(chunk)).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) => return Err(TcpClose::UpstreamWrite),
                Err(_) => return Err(TcpClose::UpstreamTimeout),
            }
            clock.sent();
            up_bytes.fetch_add(n, Ordering::Relaxed);
            let _ = sent_tx.send(true);
            STATS.bytes_up.fetch_add(n as i64, Ordering::Relaxed);
        }
    };

    let mut reply = trace::ReplyObserver::for_session();
    let mut delivered = 0usize;
    let mut framed = false;
    let mut invalid_envelope = false;
    let mut reported_response = false;
    let mut next_tls_check = None;
    let mut reported_sustained = false;
    let mut reported_peer_failure = false;
    let mut transport_error = false;
    let down = async {
        let first_response_wait = wait_for_first_response_timeout(sent_rx, first_response_timeout);
        tokio::pin!(first_response_wait);
        let mut buffer = vec![0; WS_BRIDGE_CHUNK_SIZE];
        loop {
            let partial = reply.incomplete() && route_mode() != RouteMode::Manual;
            let read_res = tokio::select! {
                _=tokio::time::sleep(PARTIAL_REPLY_TIMEOUT), if partial=>return Err(TcpClose::PartialResponseTimeout),
                _ = &mut first_response_wait, if first_response_timeout.is_some() && !reported_response && !transport_error && !partial => {
                    return Err::<(), TcpClose>(TcpClose::FirstResponseTimeout);
                }
                res = tokio::time::timeout(BRIDGE_READ_TIMEOUT, r_read.read(&mut buffer)) => res,
            };
            let n = match read_res {
                Ok(Ok(0)) => {
                    match tokio::time::timeout(WS_WRITE_TIMEOUT, c_write.shutdown()).await {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => {
                            trace::event(
                                "tcp_relay_error",
                                format_args!(
                                    "side=client kind={} errno={:?}",
                                    error.kind(),
                                    error.raw_os_error()
                                ),
                            );
                            return Err(TcpClose::ClientWrite);
                        }
                        Err(_) => return Err(TcpClose::ClientBackpressure),
                    }
                    let sent = up_bytes.load(Ordering::Relaxed) > 0;
                    if !reported_response && !transport_error && !invalid_envelope && sent {
                        if !reported_peer_failure {
                            reported_peer_failure = true;
                            observe(Evidence::PeerFailure);
                        }
                        if delivered == 0 && first_response_timeout.is_some() {
                            return Err(TcpClose::UpstreamEof);
                        }
                    }
                    return Ok(());
                }
                Ok(Ok(n)) => n,
                Ok(Err(error)) => {
                    trace::event(
                        "tcp_relay_error",
                        format_args!(
                            "side=upstream kind={} errno={:?}",
                            error.kind(),
                            error.raw_os_error()
                        ),
                    );
                    return Err(TcpClose::UpstreamRead);
                }
                Err(_) => return Err(TcpClose::UpstreamTimeout),
            };
            let chunk = &mut buffer[..n];
            tg_dec.xor(chunk);
            STATS
                .bytes_upstream_received
                .fetch_add(n as i64, Ordering::Relaxed);
            let mut complete = false;
            reply.observe(chunk, |class| match class {
                trace::ReplyClass::TransportError(code) if !transport_error => {
                    transport_error = true;
                    trace::transport_error(code, framed);
                    transport_error_code = Some(code);
                    observe(Evidence::TransportError(code));
                }
                trace::ReplyClass::FramedPayload => {
                    framed = true;
                    complete = true;
                }
                trace::ReplyClass::InvalidEnvelope if !invalid_envelope && !transport_error => {
                    invalid_envelope = true;
                    trace::event(
                        "transport_envelope_invalid",
                        format_args!("direction=downstream"),
                    );
                    observe(Evidence::InvalidEnvelope);
                }
                _ => {}
            });
            clt_enc.xor(chunk);
            let before_write = Instant::now();
            let latency = if !reported_response {
                clock.received(before_write)
            } else {
                None
            };
            match tokio::time::timeout(
                CLIENT_WRITE_TIMEOUT,
                write_client_payload(&mut c_write, chunk),
            )
            .await
            {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    trace::event(
                        "tcp_relay_error",
                        format_args!(
                            "side=client kind={} errno={:?}",
                            error.kind(),
                            error.raw_os_error()
                        ),
                    );
                    return Err(TcpClose::ClientWrite);
                }
                Err(_) => return Err(TcpClose::ClientBackpressure),
            }
            if !reported_response {
                clock.client_wait(before_write);
            }
            STATS.bytes_down.fetch_add(n as i64, Ordering::Relaxed);
            delivered += n;
            last_down_at = Some(Instant::now());
            if transport_error {
                let _ = tokio::time::timeout(WS_WRITE_TIMEOUT, c_write.shutdown()).await;
                return Err(TcpClose::TransportError);
            }
            let sent = up_bytes.load(Ordering::Relaxed) > 0;
            if sent
                && framed
                && !transport_error
                && !invalid_envelope
                && !reported_response
                && delivered >= 32
            {
                reported_response = true;
                first_response_ms = Some(started.elapsed().as_millis() as u64);
                if let Some(ms) = latency {
                    observe(Evidence::ReplyLatency(ms));
                }
                trace::event(
                    "transport_response",
                    format_args!("delivered_bytes={delivered}"),
                );
                if route_mode() == RouteMode::Automatic {
                    next_tls_check =
                        Some(tokio::time::Instant::now() + crate::routing::TLS_PROBE_INTERVAL);
                }
                observe(Evidence::ProtocolResponse);
                trace::mark_relay();
            }
            if reported_response
                && complete
                && !invalid_envelope
                && next_tls_check.is_some_and(|at| tokio::time::Instant::now() >= at)
            {
                next_tls_check =
                    Some(tokio::time::Instant::now() + crate::routing::TLS_PROBE_INTERVAL);
                observe(Evidence::ProtocolResponse);
            }
            if sent
                && framed
                && !transport_error
                && !invalid_envelope
                && !reported_sustained
                && delivered >= 32 * 1024
            {
                reported_sustained = true;
                observe(Evidence::Sustained);
                trace::mark_relay();
            }
        }
    };

    let ended = tokio::select! {
        _ = cancel_token.cancelled() => "service_stop",
        result = async { tokio::try_join!(up, down) } => match result {
            Ok(_) => "eof",
            Err(close) => close.as_str(),
        },
    };
    if ended == "partial_reply_timeout" && !invalid_envelope {
        observe(Evidence::ResponseTimeout);
    } else if !reported_response
        && !transport_error
        && !invalid_envelope
        && !reported_peer_failure
        && up_bytes.load(Ordering::Relaxed) > 0
    {
        match ended {
            "first_response_timeout" | "upstream_timeout" => observe(Evidence::ResponseTimeout),
            "upstream_eof" | "upstream_read" | "upstream_write" => observe(Evidence::PeerFailure),
            _ => {}
        }
    }
    if reply.incomplete() {
        trace::event(
            "transport_record_incomplete",
            format_args!("direction=downstream"),
        );
    }
    trace::event(
        "relay_end",
        format_args!(
            "transport=tcp reason={ended} up_bytes={} down_bytes={delivered}",
            up_bytes.load(Ordering::Relaxed)
        ),
    );
    BridgeSummary {
        close_reason: ended,
        bytes_up: up_bytes.load(Ordering::Relaxed) as u64,
        bytes_down: delivered as u64,
        first_response_ms,
        last_down_age_ms: last_down_at.map(|t| t.elapsed().as_millis() as u64),
        duration_ms: started.elapsed().as_millis() as u64,
        has_response: reported_response,
        sustained: reported_sustained,
        transport_error_code,
    }
}

pub async fn bridge_tcp_stream(
    client: TcpStream,
    remote: TcpStream,
    clt_dec: TrackedStream,
    clt_enc: TrackedStream,
    tg_enc: TrackedStream,
    tg_dec: TrackedStream,
    cancel_token: CancellationToken,
) {
    let (c_read, c_write) = tokio::io::split(client);
    bridge_tcp(
        c_read,
        c_write,
        remote,
        clt_dec,
        clt_enc,
        tg_enc,
        tg_dec,
        cancel_token,
    )
    .await;
}

// ---------------------------------------------------------------------------
// TCP fallback — порт bridge._tcp_fallback
// ---------------------------------------------------------------------------

async fn connect_tcp_candidate(dst: &str) -> Result<TcpStream, WsError> {
    if route_mode() == RouteMode::TlsOnly {
        return Err(WsError::Canceled);
    }
    let port = direct_dc_tcp_port();
    let endpoint = format!("tcp:{dst}:{port}");
    let _probe = crate::dial::try_cf_domain(&endpoint).ok_or(WsError::Busy)?;
    let _permit = crate::dial::acquire(dst, 2)
        .await
        .map_err(|_| WsError::Busy)?;
    trace::attempt();
    let result =
        tokio::time::timeout(Duration::from_secs(4), TcpStream::connect((dst, port))).await;
    let remote = match result {
        Ok(Ok(remote)) => remote,
        Ok(Err(error)) => {
            trace::event(
                "tcp_connect",
                format_args!(
                    "outcome=error port={port} kind={} errno={:?}",
                    error.kind(),
                    error.raw_os_error()
                ),
            );
            return Err(WsError::Tcp(error));
        }
        Err(_) => {
            trace::event("tcp_connect", format_args!("outcome=timeout port={port}"));
            return Err(WsError::Timeout);
        }
    };
    trace::event("tcp_connect", format_args!("outcome=connected port={port}"));
    let _ = remote.set_nodelay(true);
    crate::ws::apply_tcp_keepalive(&remote);
    Ok(remote)
}

// ---------------------------------------------------------------------------
// Cfproxy fallback — мобильная версия (параллель + 429 cooldown + DoH),
// путь и secure как в оригинале.
// ---------------------------------------------------------------------------

async fn try_cfproxy_base_domain(
    scope: Scope,
    candidate: &Candidate,
    ws_path: &str,
) -> Result<RawWebSocket, WsError> {
    let started = tokio::time::Instant::now();
    let base_domain = &candidate.target;
    if !cfproxy_429_cooldown_remaining(scope.epoch, base_domain).is_zero() {
        return Err(WsError::Busy);
    }
    let media = scope.dc.is_media != 0;
    let admission = async {
        let media_slot = if media {
            Some(crate::dial::acquire_cf_media_slot().await)
        } else {
            None
        };
        let domain_slot = crate::dial::acquire_cf_domain(base_domain, media)
            .await
            .map_err(|_| WsError::Busy)?;
        let global_slot = acquire_cfproxy_attempt_slot_bounded()
            .await
            .ok_or(WsError::Busy)?;
        Ok::<_, WsError>((media_slot, domain_slot, global_slot))
    };
    let _permits = tokio::time::timeout(Duration::from_millis(750), admission)
        .await
        .map_err(|_| WsError::Busy)??;
    let remaining = CFPROXY_DIAL_PHASE_TIMEOUT.saturating_sub(started.elapsed());
    if remaining.is_zero() {
        return Err(WsError::Busy);
    }
    let result = cf_connect_with_budget(
        &candidate.host,
        ws_path,
        candidate.secure,
        scope.epoch,
        remaining,
    )
    .await;
    match &result {
        Ok(_) => clear_cfproxy_429_cooldown(scope.epoch, base_domain),
        Err(error) if is_http_status_error(error, 429) => {
            mark_cfproxy_429_cooldown(scope.epoch, base_domain, error);
        }
        _ => {}
    }
    result
}

enum Upstream {
    WebSocket { ws: RawWebSocket, from_pool: bool },
    Tcp(TcpStream),
}

async fn acquire_candidate(
    pools: &ProxyPools,
    scope: Scope,
    candidate: &Candidate,
    ws_path: &str,
) -> Result<Upstream, WsError> {
    let dc = scope.dc.dc;
    let media = scope.dc.is_media != 0;
    match candidate.kind {
        Route::DirectWss => {
            // Both a foreground dial and a recovery probe must match before pool checkout.
            if candidate.host != direct_ws_host(dc, media) {
                return Err(WsError::Other("direct_dc_role_mismatch".into()));
            }
            if scope.dc.is_test == 0 && candidate.secure {
                if let Some(ws) = pools.ws.get(dc, media, Some(&candidate.host)).await {
                    if scope.epoch == trace::network() {
                        let pool = pools.ws.clone();
                        let target = candidate.target.clone();
                        let host = candidate.host.clone();
                        let slot = DcSlot {
                            dc,
                            is_media: is_media_int(media),
                        };
                        tokio::spawn(async move {
                            if scope.epoch == trace::network() {
                                pool.schedule_refill(
                                    slot,
                                    target,
                                    vec![host],
                                    MAX_POOL_SIZE as usize,
                                )
                                .await;
                            }
                        });
                    }
                    return Ok(Upstream::WebSocket {
                        ws,
                        from_pool: true,
                    });
                }
            }
            ws_connect_full_opts(
                &candidate.target,
                &candidate.host,
                ws_path,
                WS_DIRECT_TIMEOUT,
                None,
                Some(candidate.secure),
            )
            .await
            .map(|ws| Upstream::WebSocket {
                ws,
                from_pool: false,
            })
        }
        Route::CfWss => try_cfproxy_base_domain(scope, candidate, ws_path)
            .await
            .map(|ws| Upstream::WebSocket {
                ws,
                from_pool: false,
            }),
        Route::WorkerWss => {
            let path = format!("/apiws?dst={}&dc={dc}", candidate.target);
            ws_connect_full_opts(
                &candidate.host,
                &candidate.host,
                &path,
                10.0,
                None,
                Some(candidate.secure),
            )
            .await
            .map(|ws| Upstream::WebSocket {
                ws,
                from_pool: false,
            })
        }
        Route::Tcp => connect_tcp_candidate(&candidate.target)
            .await
            .map(Upstream::Tcp),
    }
}

/// Validates a complete unencrypted MTProto Intermediate (`0xEEEEEEEE`) or
/// Padded Intermediate (`0xDDDDDDDD`, 0..=15 trailing random padding bytes inside
/// the length envelope) `resPQ#05162463` frame and extracts its RSA public key
/// fingerprints. Never accepts truncated prefixes, wrong constructors/nonces,
/// invalid TL lengths, transport errors (`raw_len == 4`), or trailing bytes
/// outside the frame.
pub(crate) fn parse_res_pq_fingerprints(
    reply: &[u8],
    nonce: &[u8; 16],
    padded: bool,
) -> Option<Vec<u64>> {
    if reply.len() < 80 {
        return None;
    }
    let raw_len = LittleEndian::read_u32(&reply[0..4]);
    if (raw_len & 0x8000_0000) != 0 || raw_len == 4 {
        return None;
    }
    let frame_len = raw_len as usize;
    if frame_len < 76 || (!padded && !frame_len.is_multiple_of(4)) || reply.len() != 4 + frame_len {
        return None;
    }
    // Unencrypted MTProto header: auth_key_id == 0, non-zero message_id, exact message_data_length.
    if reply[4..12] != [0; 8] {
        return None;
    }
    if LittleEndian::read_u64(&reply[12..20]) == 0 {
        return None;
    }
    let msg_len = LittleEndian::read_u32(&reply[20..24]) as usize;
    if msg_len < 56 || !msg_len.is_multiple_of(4) {
        return None;
    }
    let body_total = 20usize.checked_add(msg_len)?;
    if padded {
        if frame_len < body_total || frame_len - body_total > 15 {
            return None;
        }
    } else if frame_len != body_total {
        return None;
    }
    let msg_end = 24usize.checked_add(msg_len)?;
    if msg_end > reply.len() {
        return None;
    }
    let msg_slice = &reply[..msg_end];
    // resPQ#05162463 nonce:int128 server_nonce:int128 pq:string server_public_key_fingerprints:Vector<long>
    if LittleEndian::read_u32(&msg_slice[24..28]) != 0x05162463 {
        return None;
    }
    if &msg_slice[28..44] != nonce {
        return None;
    }
    // server_nonce occupies [44..60]. Parse TL string `pq` starting at offset 60.
    let mut pos = 60usize;
    let &first = msg_slice.get(pos)?;
    let (header_len, pq_len) = if first < 254 {
        (1usize, first as usize)
    } else if first == 254 {
        if pos + 4 > msg_slice.len() {
            return None;
        }
        let len = u32::from_le_bytes([
            msg_slice[pos + 1],
            msg_slice[pos + 2],
            msg_slice[pos + 3],
            0,
        ]) as usize;
        if len < 254 {
            return None;
        }
        (4usize, len)
    } else {
        return None;
    };
    if pq_len == 0 || pq_len > 64 {
        return None;
    }
    let data_end = pos.checked_add(header_len)?.checked_add(pq_len)?;
    let pad = (4 - ((header_len + pq_len) % 4)) % 4;
    let next_pos = data_end.checked_add(pad)?;
    if next_pos > msg_slice.len() || msg_slice[data_end..next_pos].iter().any(|&b| b != 0) {
        return None;
    }
    pos = next_pos;

    // Parse TL Vector<long> server_public_key_fingerprints.
    if pos + 8 > msg_slice.len() {
        return None;
    }
    if LittleEndian::read_u32(&msg_slice[pos..pos + 4]) != 0x1cb5c415 {
        return None;
    }
    let count = LittleEndian::read_u32(&msg_slice[pos + 4..pos + 8]) as usize;
    if count == 0 || count > 64 {
        return None;
    }
    let end = (pos + 8).checked_add(count.saturating_mul(8))?;
    if end != msg_slice.len() {
        return None;
    }
    let mut fingerprints = Vec::with_capacity(count);
    for idx in 0..count {
        let fp_off = pos + 8 + idx * 8;
        fingerprints.push(LittleEndian::read_u64(&msg_slice[fp_off..fp_off + 8]));
    }
    Some(fingerprints)
}

/// Validates a complete unencrypted MTProto Intermediate `resPQ#05162463` frame.
/// Never accepts truncated prefixes, wrong constructors/nonces, invalid TL lengths,
/// transport errors (`raw_len == 4`), or trailing bytes.
pub(crate) fn reply_is_res_pq(reply: &[u8], nonce: &[u8; 16]) -> bool {
    parse_res_pq_fingerprints(reply, nonce, false).is_some()
}

#[cfg(test)]
pub(crate) fn reply_is_res_pq_padded(reply: &[u8], nonce: &[u8; 16]) -> bool {
    parse_res_pq_fingerprints(reply, nonce, true).is_some()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ResPqStreamState {
    Incomplete,
    Valid,
    Invalid,
}

/// Validates a complete buffer of one or more sequential MTProto Intermediate frames
/// received by an unauthenticated probe.
/// - Never slices away trailing bytes: every byte in `buf` must belong to a valid
///   complete Intermediate frame.
/// - Rejects quick-ack frames, terminal transport errors (`raw_len == 4`), unaligned
///   or oversized frames, corrupt trailing bytes, and partial frames.
pub(crate) fn validate_res_pq_stream(buf: &[u8], nonce: &[u8; 16]) -> ResPqStreamState {
    if buf.is_empty() {
        return ResPqStreamState::Incomplete;
    }
    let mut offset = 0usize;
    let mut found_res_pq = false;
    while offset < buf.len() {
        if buf.len() - offset < 4 {
            return ResPqStreamState::Incomplete;
        }
        let raw_len = LittleEndian::read_u32(&buf[offset..offset + 4]);
        if (raw_len & 0x8000_0000) != 0
            || raw_len == 0
            || raw_len == 4
            || raw_len > 4096
            || !raw_len.is_multiple_of(4)
        {
            return ResPqStreamState::Invalid;
        }
        let frame_len = raw_len as usize;
        let total = 4 + frame_len;
        if offset + total > buf.len() {
            return ResPqStreamState::Incomplete;
        }
        let frame = &buf[offset..offset + total];
        if reply_is_res_pq(frame, nonce) {
            found_res_pq = true;
        } else {
            // Any companion frame in the same WS message must itself be a structurally
            // valid unencrypted MTProto Intermediate frame (auth_key_id == 0, non-zero
            // message_id, exact message_data_length). Arbitrary trailing bytes are rejected.
            if frame_len < 24 || frame[4..12] != [0; 8] {
                return ResPqStreamState::Invalid;
            }
            if LittleEndian::read_u64(&frame[12..20]) == 0 {
                return ResPqStreamState::Invalid;
            }
            let msg_len = LittleEndian::read_u32(&frame[20..24]) as usize;
            if msg_len == 0 || !msg_len.is_multiple_of(4) || msg_len != frame_len - 20 {
                return ResPqStreamState::Invalid;
            }
        }
        offset += total;
    }
    if found_res_pq {
        ResPqStreamState::Valid
    } else if buf.len() >= 8192 {
        ResPqStreamState::Invalid
    } else {
        ResPqStreamState::Incomplete
    }
}

struct CfTlsEpochProbeGuard<'a> {
    routes: &'a parking_lot::Mutex<Manager>,
    epoch: u64,
    active: bool,
}

impl Drop for CfTlsEpochProbeGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            self.routes.lock().release_cf_tls_epoch_probe(self.epoch);
        }
    }
}

/// Triggered by useful reserve traffic. A short-lived client may close
/// immediately, so the probe belongs to the service, not that client.
/// Only a nonce-validated MTProto resPQ can promote TLS.
fn schedule_tls_check(
    pools: &Arc<ProxyPools>,
    scope: Scope,
    path: &'static str,
    candidates: &[Candidate],
) {
    let cancel = &pools.ws.cancel_token;
    if cancel.is_cancelled()
        || !automatic_order()
        || scope.epoch != trace::network()
        || !offers_ws_reserve(scope.epoch)
    {
        return;
    }
    let selected = pools
        .routes
        .lock()
        .take_tls_probe_candidate(scope, candidates, Instant::now());
    if let Some(candidate) = selected {
        tokio::spawn(run_background_tls_probe(
            pools.clone(),
            scope,
            candidate,
            path,
            cancel.clone(),
        ));
    }
}

async fn run_background_tls_probe(
    pools: Arc<ProxyPools>,
    scope: Scope,
    candidate: Candidate,
    ws_path: &'static str,
    cancel_token: CancellationToken,
) {
    if !candidate.secure
        || candidate.kind == Route::Tcp
        || scope.epoch != trace::network()
        || !offers_ws_reserve(scope.epoch)
        || !automatic_order()
    {
        return;
    }
    // Cover writes and close as well as dial/read. Dropping the probe releases
    // the socket and any half-open breaker permit without penalizing a new epoch.
    tokio::select! {
        biased;
        _ = cancel_token.cancelled() => {},
        _ = trace::network_changed(scope.epoch) => {},
        _ = probe_tls(&pools, scope, candidate, ws_path) => {},
    }
}

async fn probe_tls(pools: &ProxyPools, scope: Scope, candidate: Candidate, ws_path: &str) {
    let mut cf_guard = if candidate.kind == Route::CfWss {
        match pools.routes.lock().scoped_cf_gate(scope, Instant::now()) {
            CfTlsEpochGate::Cooling => return,
            CfTlsEpochGate::Allow => None,
            CfTlsEpochGate::HalfOpenProbe => Some(CfTlsEpochProbeGuard {
                routes: &pools.routes,
                epoch: scope.epoch,
                active: true,
            }),
        }
    } else {
        None
    };
    let mut route_use = match RouteUse::start(&pools.routes, scope, &candidate) {
        Ok(ru) => ru,
        Err(_) => return,
    };
    let acquired = tokio::time::timeout(
        Duration::from_secs(6),
        acquire_candidate(pools, scope, &candidate, ws_path),
    )
    .await;
    let ws = match acquired {
        Ok(Ok(Upstream::WebSocket { ws, .. })) if ws.secure && ws.network == scope.epoch => ws,
        Ok(Ok(_) | Err(WsError::Busy | WsError::Canceled | WsError::NetworkChanged)) => return,
        Err(_) => {
            route_use.observe_connect_failure(FailureClass::Timeout, false);
            return;
        }
        Ok(Err(err)) => {
            if candidate.kind == Route::CfWss && cf_443_path_timeout(&err) {
                if let Some(guard) = cf_guard.as_mut() {
                    guard.active = false;
                }
                pools
                    .routes
                    .lock()
                    .record_cf_path_timeout(scope, &candidate, Instant::now());
            }
            crate::ldebug!("stage=tls_recovery epoch={} network={} dc={} media={} kind={:?} secure=true port=443 verified=false class={} reason=dial_failed",scope.epoch>>3,scope.epoch&7,scope.dc.dc,scope.dc.is_media!=0,candidate.kind,connect_failure_class(&err).as_str());
            route_use.observe_connect_failure(
                connect_failure_class(&err),
                is_network_dial_failure(&err),
            );
            return;
        }
    };
    let peer = ws.peer;
    route_use.observe(Evidence::TransportVerified, peer);

    // Build an unauthenticated MTProto Intermediate obfuscated2 init + req_pq_multi.
    let mut init = [0u8; 64];
    loop {
        rand::thread_rng().fill_bytes(&mut init);
        let first4 = &init[..4];
        if init[0] == 0xef
            || first4 == b"HEAD"
            || first4 == b"POST"
            || first4 == b"GET "
            || first4 == b"OPTI"
            || first4 == [0xee, 0xee, 0xee, 0xee]
            || first4 == [0xdd, 0xdd, 0xdd, 0xdd]
            || first4 == [0x16, 0x03, 0x01, 0x02]
            || init[4..8] == [0, 0, 0, 0]
        {
            continue;
        }
        break;
    }
    init[56..60].copy_from_slice(&[0xee, 0xee, 0xee, 0xee]);
    let raw_dc = if scope.dc.is_media != 0 {
        -scope.dc.dc
    } else {
        scope.dc.dc
    };
    init[60..62].copy_from_slice(&(raw_dc as i16).to_le_bytes());

    let mut enc = new_aes_ctr(&init[8..40], &init[40..56]);
    let mut rev = [0u8; 48];
    for i in 0..48 {
        rev[i] = init[8 + 47 - i];
    }
    let mut dec = new_aes_ctr(&rev[..32], &rev[32..]);

    let mut wire_init = init;
    enc.xor(&mut wire_init);
    wire_init[..56].copy_from_slice(&init[..56]);

    let mut nonce = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut nonce);
    let mut req = Vec::with_capacity(44);
    req.extend_from_slice(&40u32.to_le_bytes()); // frame len
    req.extend_from_slice(&[0u8; 8]); // auth_key_id = 0
    let msg_id = (crate::routing::unix_time_for_probe().max(1) << 32) & !3u64;
    req.extend_from_slice(&msg_id.to_le_bytes());
    req.extend_from_slice(&20u32.to_le_bytes()); // message_data_length
    req.extend_from_slice(&0xbe7e8ef1u32.to_le_bytes()); // req_pq_multi
    req.extend_from_slice(&nonce);
    enc.xor(&mut req);

    let mut payload = Vec::with_capacity(64 + req.len());
    payload.extend_from_slice(&wire_init);
    payload.extend_from_slice(&req);

    let request_started = Instant::now();
    if ws.send(&payload).await.is_err() {
        route_use.observe(Evidence::PeerFailure, peer);
        return;
    }

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut buf = Vec::new();
    let ok = loop {
        let remain = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remain.is_zero() {
            break false;
        }
        let chunk = match tokio::time::timeout(remain, ws.recv()).await {
            Ok(Ok(data)) => data,
            _ => break false,
        };
        let mut plain = chunk;
        dec.xor(&mut plain);
        buf.extend_from_slice(&plain);
        match validate_res_pq_stream(&buf, &nonce) {
            ResPqStreamState::Valid => break true,
            ResPqStreamState::Invalid => break false,
            ResPqStreamState::Incomplete => {
                if buf.len() > 8192 {
                    break false;
                }
            }
        }
    };
    if ok {
        if route_mode() == RouteMode::Automatic {
            route_use.observe(
                Evidence::ReplyLatency(request_started.elapsed().as_millis() as u32),
                peer,
            );
        }
        route_use.observe(Evidence::ProtocolResponse, peer);
    } else {
        route_use.observe(Evidence::ResponseTimeout, peer);
    }
    crate::linfo!("stage=tls_recovery epoch={} network={} dc={} media={} kind={:?} secure=true port=443 verified={ok} reason={} ms={}",scope.epoch>>3,scope.epoch&7,scope.dc.dc,scope.dc.is_media!=0,candidate.kind,if ok {"tls_recovered"} else {"response_timeout"},request_started.elapsed().as_millis());
    let _ = ws.close().await;
}

fn route_candidates(scope: Scope) -> Vec<Candidate> {
    let dc_key = scope.dc;
    let dc = dc_key.dc;
    let media = dc_key.is_media != 0;
    let test = dc_key.is_test != 0;
    let secure = direct_websocket_secure();
    let net_kind = trace::NetworkKind::from_epoch(scope.epoch);
    let cf_secure = match net_kind {
        trace::NetworkKind::Cellular => cloudflare_websocket_secure(),
        _ => true,
    };
    let ws80_fallback = offers_ws_reserve(scope.epoch) && secure;
    let mut candidates = Vec::new();
    if let Some(target) = resolve_configured_target(dc_key) {
        candidates.push(Candidate::new(
            Route::DirectWss,
            direct_ws_host(dc, media),
            target,
            secure,
        ));
    }
    let fallback = resolve_fallback_target(dc, media, test);
    if !test {
        let mut workers = CF_WORKER_DOMAINS.read().clone();
        if !fallback.is_empty() && !workers.is_empty() {
            use rand::seq::SliceRandom;
            workers.shuffle(&mut rand::thread_rng());
            // In automatic fallback mode, apply the same foreground limit
            // after ordering so the shuffle cannot discard a recovered Worker.
            if !ws80_fallback || !automatic_order() {
                workers.truncate(CF_ATTEMPTS_PER_SESSION);
            }
            for host in &workers {
                candidates.push(Candidate::new(
                    Route::WorkerWss,
                    host.clone(),
                    fallback.clone(),
                    secure,
                ));
            }
            if ws80_fallback {
                for host in &workers {
                    candidates.push(Candidate::new(
                        Route::WorkerWss,
                        host.clone(),
                        fallback.clone(),
                        false,
                    ));
                }
            }
        }
        if CFPROXY_ENABLED.load(Ordering::Relaxed) {
            let signed_dc = if media { -dc } else { dc };
            let domains: Vec<String> = crate::balancer::BALANCER
                .read()
                .get_domains_for_dc(signed_dc)
                .into_iter()
                .filter(|domain| cfproxy_429_cooldown_remaining(scope.epoch, domain).is_zero())
                .collect();
            for domain in &domains {
                candidates.push(Candidate::new(
                    Route::CfWss,
                    format!("kws{dc}.{domain}"),
                    domain.clone(),
                    cf_secure,
                ));
            }
            if ws80_fallback {
                for domain in &domains {
                    candidates.push(Candidate::new(
                        Route::CfWss,
                        format!("kws{dc}.{domain}"),
                        domain.clone(),
                        false,
                    ));
                }
            }
        }
    }
    if tcp_fallback_allowed(allows_tcp_fallback(), &fallback) {
        candidates.push(Candidate::new(Route::Tcp, String::new(), fallback, false));
    }
    if route_mode() != RouteMode::Manual {
        candidates.sort_by_key(|c| (!c.secure, c.kind == Route::Tcp));
    }
    candidates
}

/// Keep both ports of the first two distinct Worker hosts. Only retain an
/// expanded plan for the rate-limited background probe if a host was omitted.
fn limit_workers(candidates: &mut Vec<Candidate>) -> Option<Vec<Candidate>> {
    let workers = candidates
        .iter()
        .filter(|c| c.kind == Route::WorkerWss && c.secure);
    if workers.count() <= CF_ATTEMPTS_PER_SESSION {
        return None;
    }
    let all = candidates.clone();
    let mut selected = Vec::new();
    candidates.retain(|c| {
        if c.kind != Route::WorkerWss || selected.contains(&c.host) {
            return true;
        }
        if selected.len() >= CF_ATTEMPTS_PER_SESSION {
            return false;
        }
        selected.push(c.host.clone());
        true
    });
    Some(all)
}

// ---------------------------------------------------------------------------
// Client serving — порт tg_ws_proxy._handle_client (dd + ee/FakeTLS).
// ---------------------------------------------------------------------------

async fn read_proxy_protocol_line(conn: &mut TcpStream) -> Option<String> {
    let mut line = Vec::with_capacity(108);
    let mut byte = [0u8; 1];
    let res = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let n = conn.read(&mut byte).await.map_err(|_| ())?;
            if n == 0 {
                return Err(());
            }
            line.push(byte[0]);
            if byte[0] == b'\n' {
                break;
            }
            if line.len() > 108 {
                break;
            }
        }
        Ok::<(), ()>(())
    })
    .await;
    match res {
        Ok(Ok(())) => Some(String::from_utf8_lossy(&line).to_string()),
        _ => None,
    }
}

pub async fn handle_client(
    pools: Arc<ProxyPools>,
    mut conn: TcpStream,
    cancel_token: CancellationToken,
) {
    STATS.connections_total.fetch_add(1, Ordering::Relaxed);
    STATS.connections_active.fetch_add(1, Ordering::Relaxed);
    struct ActiveGuard;
    impl Drop for ActiveGuard {
        fn drop(&mut self) {
            if STATS.connections_active.load(Ordering::Relaxed) > 0 {
                STATS.connections_active.fetch_sub(1, Ordering::Relaxed);
            }
        }
    }
    let _guard = ActiveGuard;

    let label = trace::label().unwrap_or_else(|| "standalone".into());
    if trace::sample_unverified() {
        ldebug!("[{}] stage=accepted", label);
    }

    let _ = conn.set_nodelay(true);

    let current_secret = PROXY_SECRET.read().clone();
    let secret_bytes = hex::decode(&current_secret).unwrap_or_default();

    // PROXY protocol (proxy_config.proxy_protocol в оригинале).
    if PROXY_PROTOCOL.load(Ordering::Relaxed) {
        match read_proxy_protocol_line(&mut conn).await {
            Some(line) => {
                if !line.starts_with("PROXY ") {
                    ldebug!("[{}] stage=invalid_proxy_header", label);
                    return;
                }
            }
            None => {
                ldebug!("[{}] disconnected during PROXY header", label);
                return;
            }
        }
    }

    // FakeTLS (ee-secret): первый байт решает всё — как _read_client_init.
    let masking = FAKE_TLS_DOMAIN.read().clone();
    if !masking.is_empty() {
        let mut first = [0u8; 1];
        match tokio::time::timeout(Duration::from_secs(10), conn.read_exact(&mut first)).await {
            Ok(Ok(_)) => {}
            _ => {
                ldebug!("[{}] client disconnected before handshake", label);
                return;
            }
        }
        if first[0] == faketls::TLS_RECORD_HANDSHAKE {
            match faketls::server_handshake(conn, first[0], &secret_bytes, &masking, &label).await {
                Some(plain) => {
                    serve_core(
                        &pools,
                        plain.read,
                        plain.write,
                        label,
                        secret_bytes,
                        cancel_token,
                    )
                    .await;
                }
                None => {}
            }
            return;
        } else {
            ldebug!(
                "[{}] non-TLS byte 0x{:02X} -> HTTP redirect",
                label,
                first[0]
            );
            let redirect = format!(
                "HTTP/1.1 301 Moved Permanently\r\nLocation: https://{}/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                masking
            );
            let _ = conn.write_all(redirect.as_bytes()).await;
            return;
        }
    }

    let (conn_read, conn_write) = tokio::io::split(conn);
    serve_core(
        &pools,
        conn_read,
        conn_write,
        label,
        secret_bytes,
        cancel_token,
    )
    .await;
}

fn decode_client_init(
    init: &[u8; HANDSHAKE_LEN],
    secret: &[u8],
    force_test: bool,
) -> Option<(u32, TrackedStream, DcKey)> {
    if secret.len() != 16 {
        return None;
    }
    let mut hash = Sha256::new();
    hash.update(&init[SKIP_LEN..SKIP_LEN + PREKEY_LEN]);
    hash.update(secret);
    let mut stream = new_aes_ctr(&hash.finalize(), &init[40..56]);
    let mut plaintext = *init;
    stream.xor(&mut plaintext);

    let proto = LittleEndian::read_u32(&plaintext[PROTO_TAG_POS..]);
    let signed = i16::from_le_bytes([plaintext[DC_IDX_POS], plaintext[DC_IDX_POS + 1]]);
    let absolute = i32::from(signed).abs();
    let test = absolute >= 10000;
    let dc = if test { absolute - 10000 } else { absolute };
    if !valid_proto(proto) || dc == 0 {
        return None;
    }
    Some((
        proto,
        stream,
        DcKey::new(dc, signed < 0, force_test || test),
    ))
}

fn relay_init(proto_tag: [u8; 4], dc_idx: i16) -> ([u8; 64], TrackedStream, TrackedStream) {
    let mut relay_init = [0u8; 64];
    loop {
        rand::thread_rng().fill_bytes(&mut relay_init);
        if relay_init[0] == RESERVED_FIRST_BYTE {
            continue;
        }
        if is_reserved_start(&relay_init[..4]) {
            continue;
        }
        if relay_init[4] == 0 && relay_init[5] == 0 && relay_init[6] == 0 && relay_init[7] == 0 {
            continue;
        }
        break;
    }

    let mut tg_dec_prekey_and_iv = [0u8; 48];
    for i in 0..48 {
        tg_dec_prekey_and_iv[i] = relay_init[8 + 47 - i];
    }

    let mut tg_encryptor = new_aes_ctr(&relay_init[8..40], &relay_init[40..56]);
    let tg_decryptor = new_aes_ctr(&tg_dec_prekey_and_iv[..32], &tg_dec_prekey_and_iv[32..]);

    let mut dc_bytes = [0u8; 2];
    dc_bytes.copy_from_slice(&dc_idx.to_le_bytes());

    let mut tail_plain = [0u8; 8];
    tail_plain[0..4].copy_from_slice(&proto_tag);
    tail_plain[4..6].copy_from_slice(&dc_bytes);
    rand::thread_rng().fill_bytes(&mut tail_plain[6..8]);

    let mut encrypted_full = relay_init;
    tg_encryptor.xor(&mut encrypted_full);

    let mut keystream_tail = [0u8; 8];
    for i in 0..8 {
        keystream_tail[i] = encrypted_full[56 + i] ^ relay_init[56 + i];
        relay_init[56 + i] = tail_plain[i] ^ keystream_tail[i];
    }

    (relay_init, tg_encryptor, tg_decryptor)
}

const MAX_PREPIN_CLIENT_BUFFER: usize = 64 * 1024;

struct PrependReader<R> {
    prefix: Vec<u8>,
    offset: usize,
    inner: R,
}

impl<R> PrependReader<R> {
    fn new(prefix: Vec<u8>, inner: R) -> Self {
        Self {
            prefix,
            offset: 0,
            inner,
        }
    }
}

impl<R: tokio::io::AsyncRead + Unpin> tokio::io::AsyncRead for PrependReader<R> {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let this = &mut *self;
        if this.offset < this.prefix.len() {
            let avail = this.prefix.len() - this.offset;
            let take = avail.min(buf.remaining());
            buf.put_slice(&this.prefix[this.offset..this.offset + take]);
            this.offset += take;
            if this.offset >= this.prefix.len() {
                this.prefix = Vec::new();
                this.offset = 0;
            }
            return std::task::Poll::Ready(Ok(()));
        }
        std::pin::Pin::new(&mut this.inner).poll_read(cx, buf)
    }
}

/// Cancel-safely drains bounded pre-pin client bytes while waiting for EOF/reset
/// so dead Telegram connections immediately cancel hung upstream dials and release
/// admission slots without sending any bytes to an unpinned upstream.
async fn watch_client_closed<R: AsyncReadExt + Unpin>(
    conn_read: &mut R,
    pending: &mut Vec<u8>,
) -> &'static str {
    let mut scratch = [0u8; 4096];
    loop {
        if pending.len() >= MAX_PREPIN_CLIENT_BUFFER {
            std::future::pending::<()>().await;
        }
        let room = (MAX_PREPIN_CLIENT_BUFFER - pending.len()).min(scratch.len());
        match conn_read.read(&mut scratch[..room]).await {
            Ok(0) => return "client_eof_during_dial",
            Ok(n) => pending.extend_from_slice(&scratch[..n]),
            Err(_) => return "client_read_during_dial",
        }
    }
}

/// Ядро обслуживания соединения: 64-байтный handshake → маршрут → bridge.
/// Generic над транспортом (TcpStream-halves или FakeTLS-duplex-halves).
async fn serve_core<R, W>(
    pools: &Arc<ProxyPools>,
    mut conn_read: R,
    mut conn_write: W,
    label: String,
    secret_bytes: Vec<u8>,
    cancel_token: CancellationToken,
) where
    R: AsyncReadExt + Unpin + Send + 'static,
    W: AsyncWriteExt + Unpin + Send + 'static,
{
    // Account for partial headers and keep the original handshake deadline.
    let mut handshake = [0u8; 64];
    let mut read = 0;
    let result = tokio::time::timeout(Duration::from_secs(10), async {
        while read < handshake.len() {
            let count = conn_read.read(&mut handshake[read..]).await?;
            if count == 0 {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
            read += count;
        }
        Ok::<(), std::io::Error>(())
    })
    .await;
    STATS
        .bytes_client_init
        .fetch_add(read as i64, Ordering::Relaxed);
    if !matches!(result, Ok(Ok(()))) {
        if trace::sample_unverified() {
            trace::event(
                "client_init_incomplete",
                format_args!("bytes={read} timeout={}", result.is_err()),
            );
        }
        return;
    }

    if is_http_transport(&handshake) {
        STATS
            .connections_http_reject
            .fetch_add(1, Ordering::Relaxed);
        let _ = conn_write
            .write_all(b"HTTP/1.1 404 Not Found\r\nConnection: close\r\n\r\n")
            .await;
        let _ = conn_write.shutdown().await;
        return;
    }

    let Some((proto, clt_decryptor, dc_key)) = decode_client_init(
        &handshake,
        &secret_bytes,
        FORCE_TEST_DC.load(Ordering::Relaxed),
    ) else {
        STATS.connections_bad.fetch_add(1, Ordering::Relaxed);
        if trace::sample_unverified() {
            lwarn!("[{}] stage=invalid_init bytes={read}", label);
        }
        return;
    };
    STATS.connections_validated.fetch_add(1, Ordering::Relaxed);
    STATS
        .connections_validated_active
        .fetch_add(1, Ordering::Relaxed);
    struct ValidatedGuard;
    impl Drop for ValidatedGuard {
        fn drop(&mut self) {
            STATS
                .connections_validated_active
                .fetch_sub(1, Ordering::Relaxed);
        }
    }
    let _validated = ValidatedGuard;
    let dc = dc_key.dc;
    let is_media = dc_key.is_media != 0;
    let is_test_dc = dc_key.is_test != 0;
    let proto_tag = proto.to_le_bytes();
    trace::set_protocol(proto);
    trace::event("client_init_received", format_args!("bytes={read}"));
    trace::event(
        "mtproto_init",
        format_args!(
            "signed_dc={} dc={} media={} test={}",
            if is_media {
                -(dc + 10000 * i32::from(is_test_dc))
            } else {
                dc + 10000 * i32::from(is_test_dc)
            },
            dc,
            is_media,
            is_test_dc
        ),
    );

    let proto_int = proto; // u32 tag; MsgSplitter маппит через proto_tag_to_type
    let dc_idx = if is_media { -dc } else { dc };

    ldebug!(
        "[{}] stage=init_verified dc={} role={} proto=0x{:08X}{}",
        label,
        dc,
        if is_media { "media" } else { "main" },
        proto_int,
        if is_test_dc { " test" } else { "" }
    );

    let (mut relay_init_bytes, mut tg_encryptor, mut tg_decryptor) =
        relay_init(proto_tag, dc_idx as i16);

    // clt_encryptor: prekey/iv = reverse(client_dec_prekey_iv), key=SHA256+secret.
    let mut clt_enc_prekey_and_iv = [0u8; 48];
    for i in 0..48 {
        clt_enc_prekey_and_iv[i] = handshake[8 + 47 - i];
    }
    let mut hash_enc = Sha256::new();
    hash_enc.update(&clt_enc_prekey_and_iv[..32]);
    hash_enc.update(&secret_bytes);
    let clt_encryptor = new_aes_ctr(&hash_enc.finalize(), &clt_enc_prekey_and_iv[32..]);

    let scope = Scope {
        epoch: trace::session_network(),
        dc: dc_key,
    };

    // Evaluate H2 as a separate media-only transport. Before any client
    // request leaves this process, the pool requires a nonce-matched resPQ.
    let search = RouteSearch::new();
    let media_sid = if is_media {
        Some((
            trace::next_media_session_id(),
            trace::now_unix_ms(),
            Instant::now(),
        ))
    } else {
        None
    };
    let signed_dc = if is_media { -dc.abs() } else { dc.abs() };

    let failed_session_deadline = tokio::time::Instant::now() + MIN_FAILED_SESSION_TIME;
    let ws_path = ws_path_for(is_test_dc);
    let mut candidates = route_candidates(scope);
    let direct_target = resolve_configured_target(dc_key);
    if scope.epoch != trace::network() {
        return;
    }
    let automatic = automatic_order();
    {
        let mut routes = pools.routes.lock();
        if scope.epoch != trace::network() {
            return;
        }
        routes.order(scope, &mut candidates, Instant::now(), automatic);
    }
    let probe_candidates = limit_workers(&mut candidates);
    trace::event(
        "candidate_plan",
        format_args!(
            "automatic={automatic} first={:?} count={}",
            candidates.first().map(|candidate| candidate.kind),
            candidates.len()
        ),
    );

    let mut cf_tls_attempts = 0;
    let mut cf_tls_timeout_spent = Duration::ZERO;
    let mut cf_ws80_attempts = 0;
    let mut dial_attempts = 0u32;
    let mut route_cooling = 0u32;
    let mut route_probing = 0u32;
    let mut family_cooling = 0u32;
    let mut family_budget = 0u32;
    let mut busy_count = 0u32;
    let mut dial_failed = 0u32;
    let mut dns_failures = 0u32;
    let mut tls_ws_failures = 0u32;
    let mut busy_indices: Vec<usize> = Vec::new();
    let mut pending_client: Vec<u8> = Vec::new();
    let mut pass = 0u8;
    let h2_position = compatible_h2(scope, proto_int).then(|| {
        pools
            .routes
            .lock()
            .h2_position(scope, &candidates, Instant::now())
    });

    'search: loop {
        let indices: Vec<Option<usize>> = if pass == 0 {
            let mut plan: Vec<_> = (0..candidates.len()).map(Some).collect();
            if let Some(position) = h2_position {
                plan.insert(position, None);
            }
            plan
        } else {
            std::mem::take(&mut busy_indices)
                .into_iter()
                .map(Some)
                .collect()
        };
        for step in indices {
            if search.expired() {
                trace::event(
                    "route_budget",
                    format_args!("reason=deadline dc={dc} media={is_media}"),
                );
                break 'search;
            }
            let Some(idx) = step else {
                let h2_started = Instant::now();
                let reserve = if candidates.iter().any(|c| !c.secure) {
                    RESERVE_BUDGET
                } else {
                    Duration::ZERO
                };
                let h2_budget = search
                    .remaining()
                    .map_or(Duration::from_secs(4), |d| d.saturating_sub(reserve));
                if h2_budget < Duration::from_millis(250) {
                    continue;
                }
                let opened = tokio::select! {
                    biased;
                    _=cancel_token.cancelled()=>return,
                    _=trace::network_changed(scope.epoch)=>return,
                    reason=watch_client_closed(&mut conn_read,&mut pending_client)=>{
                        trace::event("route_aborted",format_args!("reason={reason}"));return;
                    }
                    result=tokio::time::timeout(h2_budget,crate::cf_h2::GLOBAL_H2_POOL.open_for_dc(dc,scope.epoch,cancel_token.clone()))=>
                        result.unwrap_or_else(|_|Err(crate::cf_h2::H2Error::Timeout("session_budget".into()))),
                };
                match opened {
                    Ok(lane) => {
                        if lane.epoch != scope.epoch
                            || scope.epoch != trace::network()
                            || cancel_token.is_cancelled()
                        {
                            return;
                        }
                        let host = lane.host.clone();
                        trace::mark_verified();
                        trace::event(
                    "route_pinned",
                    format_args!("kind=CfH2Media secure=true port=443 dc={dc} media=true test=false reason=h2_verified"),
                );
                        STATS.connections_cfproxy.fetch_add(1, Ordering::Relaxed);
                        let mut stats = crate::cf_h2::H2BridgeStats::default();
                        let result = crate::cf_h2::bridge_h2_media_counted(
                            PrependReader::new(pending_client, conn_read),
                            conn_write,
                            lane,
                            proto_int,
                            clt_decryptor,
                            clt_encryptor,
                            cancel_token.clone(),
                            &mut stats,
                        )
                        .await;
                        STATS
                            .bytes_up
                            .fetch_add(stats.bytes_up as i64, Ordering::Relaxed);
                        STATS
                            .bytes_down
                            .fetch_add(stats.bytes_down as i64, Ordering::Relaxed);
                        let reason = match result {
                            Ok(()) => {
                                crate::cf_h2::record_h2_success(
                                    scope.epoch,
                                    dc,
                                    &host,
                                    stats
                                        .first_response_ms
                                        .map(Duration::from_millis)
                                        .unwrap_or_else(|| h2_started.elapsed()),
                                    &stats,
                                );
                                "client_eof"
                            }
                            Err(err) => {
                                trace::event("h2_failed",format_args!("kind=CfH2Media secure=true port=443 reason=h2_post class={}",err.failure_class().as_str()));
                                crate::cf_h2::record_h2_failure(scope.epoch, dc, &host, &err);
                                lwarn!("[{}] CfH2Media bridge ended: {}", label, err);
                                match err {
                                    crate::cf_h2::H2Error::Cancelled => "service_stop",
                                    crate::cf_h2::H2Error::NetworkChanged => "network_changed",
                                    crate::cf_h2::H2Error::Timeout(ref label)
                                        if label == "client_write" || label == "client_read" =>
                                    {
                                        "client_backpressure"
                                    }
                                    crate::cf_h2::H2Error::Timeout(_) => "partial_reply_timeout",
                                    _ => "h2_error",
                                }
                            }
                        };
                        if let Some((sid, started_ms, started_inst)) = media_sid {
                            // `resp` means a verified unencrypted resPQ, not merely an HTTP body.
                            // Opaque encrypted replies still show up in bytes_down.
                            let has_resp = stats.protocol_response_verified;
                            let sustained = stats.bytes_down >= 32 * 1024;
                            trace::record_media_session(trace::MediaSessionRecord {
                                session_id: sid,
                                started_unix_ms: started_ms,
                                ended_unix_ms: trace::now_unix_ms(),
                                epoch: scope.epoch,
                                dc,
                                signed_dc,
                                is_test_dc,
                                transport: "CfH2Media",
                                secure: true,
                                endpoint: host.clone(),
                                phase: trace::classify_media_phase(
                                    true,
                                    reason,
                                    has_resp,
                                    sustained,
                                    stats.bytes_down,
                                    0,
                                    0,
                                    0,
                                    stats.opaque_encrypted_replies,
                                ),
                                close_reason: reason,
                                bytes_up: stats.bytes_up,
                                bytes_down: stats.bytes_down,
                                first_response_ms: stats.first_response_ms,
                                last_down_age_ms: None,
                                duration_ms: started_inst.elapsed().as_millis() as u64,
                                has_mtproto_response: has_resp,
                                sustained,
                                transport_error_code: None,
                                attempts: 1,
                                dns_failures: 0,
                                tls_ws_failures: 0,
                                cooling_skips: 0,
                                reconnect_count: 0,
                            });
                        }
                        return;
                    }
                    Err(
                        crate::cf_h2::H2Error::Cancelled | crate::cf_h2::H2Error::NetworkChanged,
                    ) => {
                        return;
                    }
                    Err(err) => {
                        let cooling = matches!(&err,crate::cf_h2::H2Error::Transport(msg) if msg=="h2_domain_cooling"||msg=="h2_domain_probing");
                        let reason = if cooling {
                            "h2_cooling"
                        } else {
                            "h2_preflight"
                        };
                        trace::event("h2_failed",format_args!("kind=CfH2Media secure=true port=443 dc={dc} media=true reason={reason} class={} ms={}",err.failure_class().as_str(),h2_started.elapsed().as_millis()));
                        if cooling || matches!(err, crate::cf_h2::H2Error::BudgetExhausted) {
                            continue;
                        }
                        crate::cf_h2::record_h2_failure(scope.epoch, dc, "", &err);
                        lwarn!(
                            "[{}] CfH2Media unavailable ({}), falling back to WS/CF/TCP",
                            label,
                            err
                        );
                    }
                }

                continue;
            };
            let candidate = &candidates[idx];
            let dial_budget = search.allowance(candidate, &candidates[idx + 1..]);
            if dial_budget.is_some_and(|d| d < Duration::from_millis(200)) {
                trace::event(
                    "route_budget",
                    format_args!(
                        "kind={:?} secure={} reason=deadline",
                        candidate.kind, candidate.secure
                    ),
                );
                continue;
            }
            let has_non_cf_tls_fallback = candidates[idx + 1..]
                .iter()
                .any(|c| !(c.kind == Route::CfWss && c.secure));
            if candidate.kind == Route::CfWss {
                let attempts = if candidate.secure {
                    cf_tls_attempts
                } else {
                    cf_ws80_attempts
                };
                if attempts >= CF_ATTEMPTS_PER_SESSION {
                    continue;
                }
                // Once a session already spent >= 2.5s on a CF TLS/443 timeout and another
                // user-allowed fallback candidate (WorkerWss, opted-in CfWs80, or Tcp) remains,
                // advance immediately instead of burning a second 3-5s TLS timeout past
                // Telegram's connect timeout.
                if automatic
                    && candidate.secure
                    && has_non_cf_tls_fallback
                    && cf_tls_timeout_spent >= Duration::from_millis(2500)
                {
                    continue;
                }
            }
            let mut cf_tls_probe_guard = None;
            if automatic
                && candidate.kind == Route::CfWss
                && candidate.secure
                && has_non_cf_tls_fallback
            {
                match pools.routes.lock().scoped_cf_gate(scope, Instant::now()) {
                    CfTlsEpochGate::Allow => {}
                    CfTlsEpochGate::Cooling => {
                        family_cooling += 1;
                        continue;
                    }
                    CfTlsEpochGate::HalfOpenProbe => {
                        cf_tls_probe_guard = Some(CfTlsEpochProbeGuard {
                            routes: &pools.routes,
                            epoch: scope.epoch,
                            active: true,
                        });
                    }
                }
            }
            let mut route_use = match RouteUse::start(&pools.routes, scope, candidate) {
                Ok(route_use) => route_use,
                Err(SkipReason::NetworkChanged) => return,
                Err(SkipReason::RouteCooling) => {
                    route_cooling += 1;
                    continue;
                }
                Err(SkipReason::RouteProbing) => {
                    route_probing += 1;
                    if pass < 2 {
                        busy_indices.push(idx);
                    }
                    continue;
                }
                Err(SkipReason::FamilyCooling) => {
                    family_cooling += 1;
                    continue;
                }
                Err(SkipReason::FamilyBudget) => {
                    family_budget += 1;
                    if pass < 2 {
                        busy_indices.push(idx);
                    }
                    continue;
                }
            };
            trace::set_route(candidate.kind);
            let dial_started = Instant::now();
            let acquired = tokio::select! {
                biased;
                _ = cancel_token.cancelled() => return,
                _ = trace::network_changed(scope.epoch) => {
                    trace::event("route_aborted", format_args!("reason=network_changed"));
                    return;
                }
                reason = watch_client_closed(&mut conn_read, &mut pending_client) => {
                    trace::event("route_aborted", format_args!("reason={reason} buffered={}", pending_client.len()));
                    if let Some((sid, started_ms, started_inst)) = media_sid {
                        trace::record_media_session(trace::MediaSessionRecord {
                            session_id: sid,
                            started_unix_ms: started_ms,
                            ended_unix_ms: trace::now_unix_ms(),
                            epoch: scope.epoch,
                            dc,
                            signed_dc,
                            is_test_dc,
                            transport: "none",
                            secure: false,
                            endpoint: String::new(),
                            phase: "closed_before_pin",
                            close_reason: reason,
                            bytes_up: 0,
                            bytes_down: 0,
                            first_response_ms: None,
                            last_down_age_ms: None,
                            duration_ms: started_inst.elapsed().as_millis() as u64,
                            has_mtproto_response: false,
                            sustained: false,
                            transport_error_code: None,
                            attempts: dial_attempts,
                            dns_failures,
                            tls_ws_failures,
                            cooling_skips: route_cooling + family_cooling,
                            reconnect_count: 0,
                        });
                    }
                    return;
                }
                result = limited_dial(dial_budget,acquire_candidate(pools, scope, candidate, ws_path)) => result,
            };
            if scope.epoch != trace::network() {
                trace::event("route_aborted", format_args!("reason=network_changed"));
                return;
            }
            let upstream = match acquired {
                Ok(upstream) => upstream,
                Err(WsError::NetworkChanged) => return,
                Err(WsError::Busy) => {
                    busy_count += 1;
                    if pass < 2 {
                        busy_indices.push(idx);
                    }
                    continue;
                }
                Err(WsError::Canceled) => continue,
                Err(error) => {
                    dial_attempts += 1;
                    dial_failed += 1;
                    let failure_class = connect_failure_class(&error);
                    if failure_class == FailureClass::Dns {
                        dns_failures += 1;
                    } else if matches!(
                        failure_class,
                        FailureClass::Tls
                            | FailureClass::Tcp
                            | FailureClass::Timeout
                            | FailureClass::Other
                    ) {
                        tls_ws_failures += 1;
                    }
                    if candidate.kind == Route::CfWss {
                        if candidate.secure {
                            cf_tls_attempts += 1;
                            if automatic && cf_443_path_timeout(&error) {
                                cf_tls_timeout_spent += dial_started.elapsed();
                                if let Some(guard) = cf_tls_probe_guard.as_mut() {
                                    guard.active = false;
                                }
                                pools.routes.lock().record_cf_path_timeout(
                                    scope,
                                    candidate,
                                    Instant::now(),
                                );
                            }
                        } else {
                            cf_ws80_attempts += 1;
                        }
                    }
                    STATS
                        .ws_errors
                        .fetch_add(i64::from(candidate.kind != Route::Tcp), Ordering::Relaxed);
                    trace::event(
                        "candidate_failed",
                        format_args!(
                            "kind={:?} secure={} port={} host={} error={} class={}",
                            candidate.kind,
                            candidate.secure,
                            if candidate.secure || candidate.kind == Route::Tcp {
                                443
                            } else {
                                80
                            },
                            trace::allowlisted_host(&candidate.host),
                            error.compact(),
                            failure_class.as_str()
                        ),
                    );
                    route_use
                        .observe_connect_failure(failure_class, is_network_dial_failure(&error));
                    continue;
                }
            };

            // After the first write succeeds on an upstream socket the session is pinned.
            // If a pooled idle socket fails on `relay_init` before any client payload leaves,
            // transparently redial one fresh DirectWss connection (with a fresh relay_init)
            // without dropping the Telegram client or falsely penalizing DirectWss.
            let (summary, transport, secure) = match upstream {
                Upstream::WebSocket {
                    mut ws,
                    mut from_pool,
                } => {
                    if (!ws.secure && route_mode() == RouteMode::TlsOnly)
                        || ws.network != scope.epoch
                        || scope.epoch != trace::network()
                    {
                        return;
                    }
                    if limited_dial(search.remaining(), ws.send(&relay_init_bytes))
                        .await
                        .is_err()
                    {
                        if from_pool {
                            trace::event(
                                "relay_init_failed",
                                format_args!("reason=pooled_write_retry"),
                            );
                            drop(ws);
                            let (fresh_init, fresh_enc, fresh_dec) =
                                relay_init(proto_tag, dc_idx as i16);
                            let redial = tokio::select! {
                                biased;
                                _ = cancel_token.cancelled() => return,
                                _ = trace::network_changed(scope.epoch) => {
                                    trace::event("route_aborted", format_args!("reason=network_changed"));
                                    return;
                                }
                                reason = watch_client_closed(&mut conn_read, &mut pending_client) => {
                                    trace::event("route_aborted", format_args!("reason={reason} buffered={}", pending_client.len()));
                                    return;
                                }
                                result = limited_dial(search.allowance(candidate,&candidates[idx+1..]),ws_connect_full_opts(&candidate.target, &candidate.host, ws_path,
                                    WS_DIRECT_TIMEOUT, None, Some(candidate.secure))) => result,
                            };
                            if scope.epoch != trace::network() {
                                trace::event(
                                    "route_aborted",
                                    format_args!("reason=network_changed"),
                                );
                                return;
                            }
                            match redial {
                                Ok(fresh) => {
                                    if fresh.network != scope.epoch {
                                        return;
                                    }
                                    let fresh_peer = fresh.peer;
                                    if limited_dial(search.remaining(), fresh.send(&fresh_init))
                                        .await
                                        .is_err()
                                    {
                                        route_use.observe(
                                            if fresh.secure {
                                                Evidence::TransportVerified
                                            } else {
                                                Evidence::Reachable
                                            },
                                            fresh_peer,
                                        );
                                        route_use.observe(Evidence::PeerFailure, fresh_peer);
                                        trace::event(
                                            "relay_init_failed",
                                            format_args!("reason=write"),
                                        );
                                        return;
                                    }
                                    ws = fresh;
                                    from_pool = false;
                                    relay_init_bytes = fresh_init;
                                    tg_encryptor = fresh_enc;
                                    tg_decryptor = fresh_dec;
                                }
                                Err(WsError::NetworkChanged) => return,
                                Err(WsError::Busy) => {
                                    busy_count += 1;
                                    if pass < 2 {
                                        busy_indices.push(idx);
                                    }
                                    continue;
                                }
                                Err(WsError::Canceled) => continue,
                                Err(error) => {
                                    dial_attempts += 1;
                                    dial_failed += 1;
                                    let failure_class = connect_failure_class(&error);
                                    if failure_class == FailureClass::Dns {
                                        dns_failures += 1;
                                    } else if matches!(
                                        failure_class,
                                        FailureClass::Tls
                                            | FailureClass::Tcp
                                            | FailureClass::Timeout
                                            | FailureClass::Other
                                    ) {
                                        tls_ws_failures += 1;
                                    }
                                    STATS.ws_errors.fetch_add(1, Ordering::Relaxed);
                                    trace::event(
                                        "candidate_failed",
                                        format_args!(
                                            "kind={:?} host={} error={} class={}",
                                            candidate.kind,
                                            trace::allowlisted_host(&candidate.host),
                                            error.compact(),
                                            failure_class.as_str()
                                        ),
                                    );
                                    route_use.observe_connect_failure(
                                        failure_class,
                                        is_network_dial_failure(&error),
                                    );
                                    continue;
                                }
                            }
                        } else {
                            let peer = ws.peer;
                            route_use.observe(
                                if ws.secure {
                                    Evidence::TransportVerified
                                } else {
                                    Evidence::Reachable
                                },
                                peer,
                            );
                            route_use.observe(Evidence::PeerFailure, peer);
                            trace::event("relay_init_failed", format_args!("reason=write"));
                            return;
                        }
                    }
                    let peer = ws.peer;
                    route_use.observe(
                        if ws.secure {
                            Evidence::TransportVerified
                        } else {
                            Evidence::Reachable
                        },
                        peer,
                    );
                    trace::mark_verified();
                    let ws_secure = ws.secure;
                    trace::set_channel(dc, is_media, ws_secure, from_pool);
                    trace::event(
                        "relay_init_sent",
                        format_args!(
                            "route={:?} secure={ws_secure} dc={dc} media={is_media}",
                            candidate.kind
                        ),
                    );
                    trace::event("route_pinned", format_args!("kind={:?} secure={ws_secure} pooled={from_pool} port={} host={} dc={dc} media={is_media} test={is_test_dc} attempts={} tls_fail={} cooling={} busy={} family_budget={}",
                        candidate.kind, upstream_ws_port(ws_secure), trace::allowlisted_host(&candidate.host), dial_attempts + 1, tls_ws_failures, route_cooling + family_cooling, busy_count, family_budget));
                    let splitter = if candidate.kind == Route::WorkerWss {
                        None
                    } else {
                        MsgSplitter::new(&relay_init_bytes, proto_int)
                    };
                    if candidate.kind == Route::DirectWss {
                        STATS.connections_ws.fetch_add(1, Ordering::Relaxed);
                    } else {
                        STATS.connections_cfproxy.fetch_add(1, Ordering::Relaxed);
                    }
                    let probe_timeout = Some(FIRST_RESPONSE_TIMEOUT);
                    let client_reader = PrependReader::new(pending_client, conn_read);
                    let summary = bridge_ws_detailed(
                        client_reader,
                        conn_write,
                        ws,
                        label,
                        dc,
                        is_media,
                        splitter,
                        clt_decryptor,
                        clt_encryptor,
                        tg_encryptor,
                        tg_decryptor,
                        cancel_token,
                        probe_timeout,
                        |evidence| {
                            route_use.observe(evidence, peer);
                            if evidence == Evidence::ProtocolResponse
                                && candidate.kind == Route::DirectWss
                                && candidate.secure
                                && scope.epoch == trace::network()
                                && !is_test_dc
                            {
                                if let Some(target) = direct_target.clone() {
                                    let pool = pools.ws.clone();
                                    let host = candidate.host.clone();
                                    tokio::spawn(async move {
                                        if scope.epoch == trace::network() {
                                            let slot = DcSlot {
                                                dc,
                                                is_media: is_media_int(is_media),
                                            };
                                            pool.clear_refill_failure(scope.epoch, slot).await;
                                            pool.schedule_refill(
                                                slot,
                                                target,
                                                vec![host],
                                                MAX_POOL_SIZE as usize,
                                            )
                                            .await;
                                        }
                                    });
                                }
                            }
                            if evidence == Evidence::ProtocolResponse
                                && automatic
                                && !candidate.secure
                            {
                                schedule_tls_check(
                                    pools,
                                    scope,
                                    ws_path,
                                    probe_candidates.as_deref().unwrap_or(&candidates),
                                );
                            }
                        },
                    )
                    .await;
                    let transport = match (candidate.kind, ws_secure) {
                        (Route::DirectWss, _) => "DirectWss",
                        (Route::CfWss, true) => "CfWss443",
                        (Route::CfWss, false) => "CfWs80",
                        (Route::WorkerWss, true) => "WorkerWss443",
                        (Route::WorkerWss, false) => "WorkerWs80",
                        (Route::Tcp, _) => "TcpFallback",
                    };
                    (summary, transport, ws_secure)
                }
                Upstream::Tcp(mut remote) => {
                    if scope.epoch != trace::network() {
                        return;
                    }
                    let peer = remote.peer_addr().ok();
                    route_use.observe(Evidence::Reachable, peer);
                    if !matches!(
                        tokio::time::timeout(
                            search
                                .remaining()
                                .map_or(WS_WRITE_TIMEOUT, |left| left.min(WS_WRITE_TIMEOUT)),
                            remote.write_all(&relay_init_bytes)
                        )
                        .await,
                        Ok(Ok(()))
                    ) {
                        route_use.observe(Evidence::PeerFailure, peer);
                        trace::event("relay_init_failed", format_args!("reason=write"));
                        return;
                    }
                    STATS
                        .connections_tcp_fallback
                        .fetch_add(1, Ordering::Relaxed);
                    trace::event(
                        "relay_init_sent",
                        format_args!("route=Tcp secure=false dc={dc} media={is_media}"),
                    );
                    trace::set_channel(dc, is_media, false, false);
                    trace::event("route_pinned", format_args!("kind=Tcp secure=false pooled=false port=443 dc={dc} media={is_media} test={is_test_dc} attempts={} tls_fail={} cooling={}",
                        dial_attempts + 1, tls_ws_failures, route_cooling + family_cooling));
                    let client_reader = PrependReader::new(pending_client, conn_read);
                    let summary = bridge_tcp_observed(
                        client_reader,
                        conn_write,
                        remote,
                        clt_decryptor,
                        clt_encryptor,
                        tg_encryptor,
                        tg_decryptor,
                        cancel_token,
                        Some(FIRST_RESPONSE_TIMEOUT),
                        |evidence| {
                            route_use.observe(evidence, peer);
                            if evidence == Evidence::ProtocolResponse
                                && route_mode() == RouteMode::Automatic
                            {
                                schedule_tls_check(
                                    pools,
                                    scope,
                                    ws_path,
                                    probe_candidates.as_deref().unwrap_or(&candidates),
                                );
                            }
                        },
                    )
                    .await;
                    (summary, "TcpFallback", false)
                }
            };
            if let Some((sid, started_ms, _)) = media_sid {
                trace::record_media_session(trace::MediaSessionRecord {
                    session_id: sid,
                    started_unix_ms: started_ms,
                    ended_unix_ms: trace::now_unix_ms(),
                    epoch: scope.epoch,
                    dc,
                    signed_dc,
                    is_test_dc,
                    transport,
                    secure,
                    endpoint: candidate.host.clone(),
                    phase: trace::classify_media_phase(
                        true,
                        summary.close_reason,
                        summary.has_response,
                        summary.sustained,
                        summary.bytes_down,
                        dns_failures,
                        tls_ws_failures,
                        route_cooling + family_cooling,
                        0,
                    ),
                    close_reason: summary.close_reason,
                    bytes_up: summary.bytes_up,
                    bytes_down: summary.bytes_down,
                    first_response_ms: summary.first_response_ms,
                    last_down_age_ms: summary.last_down_age_ms,
                    duration_ms: summary.duration_ms,
                    has_mtproto_response: summary.has_response,
                    sustained: summary.sustained,
                    transport_error_code: summary.transport_error_code,
                    attempts: dial_attempts + 1,
                    dns_failures,
                    tls_ws_failures,
                    cooling_skips: route_cooling + family_cooling,
                    reconnect_count: 0,
                });
            }
            return;
        }
        if pass < 2 && !busy_indices.is_empty() {
            let backoff_ms = if pass == 0 { 200 } else { 350 };
            if search
                .remaining()
                .is_some_and(|d| d <= Duration::from_millis(backoff_ms))
            {
                break;
            }
            pass += 1;
            tokio::select! {
                biased;
                _ = cancel_token.cancelled() => return,
                _ = trace::network_changed(scope.epoch) => return,
                reason = watch_client_closed(&mut conn_read, &mut pending_client) => {
                    trace::event("route_aborted", format_args!("reason={reason} buffered={}", pending_client.len()));
                    return;
                }
                _ = tokio::time::sleep(Duration::from_millis(backoff_ms)) => {}
            }
            continue;
        }
        break;
    }

    let primary_reason = if candidates.is_empty() {
        "no_candidates"
    } else if dial_failed > 0 {
        "dial_failed"
    } else if family_cooling > 0 {
        "family_cooling"
    } else if route_cooling > 0 {
        "route_cooling"
    } else if busy_count > 0 {
        "busy"
    } else if family_budget > 0 {
        "family_budget"
    } else if route_probing > 0 {
        "route_probing"
    } else {
        "skipped"
    };
    pools.routes.lock().record_exhausted(
        scope,
        primary_reason,
        candidates.len(),
        dial_attempts,
        Instant::now(),
    );
    if let Some((sid, started_ms, started_inst)) = media_sid {
        let cooling_skips = route_cooling + family_cooling;
        trace::record_media_session(trace::MediaSessionRecord {
            session_id: sid,
            started_unix_ms: started_ms,
            ended_unix_ms: trace::now_unix_ms(),
            epoch: scope.epoch,
            dc,
            signed_dc,
            is_test_dc,
            transport: "none",
            secure: false,
            endpoint: String::new(),
            phase: trace::classify_media_phase(
                false,
                primary_reason,
                false,
                false,
                0,
                dns_failures,
                tls_ws_failures,
                cooling_skips,
                0,
            ),
            close_reason: primary_reason,
            bytes_up: 0,
            bytes_down: 0,
            first_response_ms: None,
            last_down_age_ms: None,
            duration_ms: started_inst.elapsed().as_millis() as u64,
            has_mtproto_response: false,
            sustained: false,
            transport_error_code: None,
            attempts: dial_attempts,
            dns_failures,
            tls_ws_failures,
            cooling_skips,
            reconnect_count: 0,
        });
    }
    // An immediate EOF while all routes are on cooldown makes Telegram reconnect in a tight loop.
    tokio::select! {
        _ = cancel_token.cancelled() => return,
        _ = trace::network_changed(scope.epoch) => return,
        _ = tokio::time::sleep_until(failed_session_deadline) => {}
    }
    trace::mark_exhausted();
    lwarn!(
        "[{}] stage=routes_exhausted dc={} media={} test={} reason={} candidates={} attempts={} route_cooling={} route_probing={} family_cooling={} family_budget={} busy={} dial_failed={}",
        label, dc, is_media, is_test_dc, primary_reason, candidates.len(), dial_attempts,
        route_cooling, route_probing, family_cooling, family_budget, busy_count, dial_failed
    );
}

// ---------------------------------------------------------------------------
// Server
// ---------------------------------------------------------------------------

pub async fn run_proxy(
    pools: Arc<ProxyPools>,
    host: String,
    port: u16,
    dc_opt_map: HashMap<i32, String>,
    cancel_root: CancellationToken,
    listener: TcpListener,
) -> std::io::Result<()> {
    {
        let mut m = DC_OPT.write();
        *m = dc_opt_map.clone();
    }

    if CFPROXY_ENABLED.load(Ordering::Relaxed) {
        start_cfproxy_refresh(cancel_root.clone());
    }

    {
        let p = pools.clone();
        let map = dc_opt_map.clone();
        tokio::spawn(async move {
            p.ws.warmup(&map).await;
        });
    }

    linfo!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
    linfo!("  TG WS Proxy запущен");
    linfo!("  Адрес: {}:{}", host, port);
    linfo!("  Target DC IPs:");
    let mut dcs: Vec<i32> = dc_opt_map.keys().copied().collect();
    dcs.sort();
    for dc in dcs {
        if let Some(ip) = dc_opt_map.get(&dc) {
            linfo!("    DC{}: {}", dc, ip);
        }
    }
    if CFPROXY_ENABLED.load(Ordering::Relaxed) {
        linfo!("  CF proxy:      enabled");
    }
    if !CF_WORKER_DOMAINS.read().is_empty() {
        linfo!(
            "  CF worker:     enabled ({})",
            CF_WORKER_DOMAINS.read().join(", ")
        );
    }
    if !secure_transport_enabled() {
        linfo!("  No secure:     enabled (port 80 for CF proxy/worker)");
    }
    if CFPROXY_PLAIN_WS80.load(Ordering::Relaxed) {
        lwarn!("  CF WS/80:      plaintext experiment, no TLS and no server authentication");
    }
    if !FAKE_TLS_DOMAIN.read().is_empty() {
        linfo!("  Fake TLS:      {}", FAKE_TLS_DOMAIN.read().clone());
    }

    let cancel_stats = cancel_root.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        interval.tick().await;
        loop {
            tokio::select! {
                _ = cancel_stats.cancelled() => return,
                _ = interval.tick() => {
                    linfo!(" {}", STATS.summary_ru());
                    ldebug!("stage=session_totals {}", STATS.summary());
                }
            }
        }
    });

    let sessions = Arc::new(tokio::sync::Semaphore::new(64));
    let run_id = rand::thread_rng().gen::<u64>();
    let mut ordinal = 0;
    let mut tasks = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            _ = cancel_root.cancelled() => {
                break;
            }
            _ = tasks.join_next(), if !tasks.is_empty() => {}
            accept = listener.accept() => {
                match accept {
                    Ok((conn, _)) => {
                        ordinal += 1;
                        let handover = trace::network_handover();
                        let trace = trace::Session::new(run_id, ordinal);
                        let Ok(permit) = sessions.clone().try_acquire_owned() else {
                            trace::SESSION.scope(trace, async { trace::end("admission_busy"); }).await;
                            continue;
                        };
                        let p = pools.clone();
                        let admitted = 64 - sessions.available_permits();
                        let cancel = cancel_root.child_token();
                        tasks.spawn(trace::SESSION.scope(trace, async move {
                            let _permit = permit;
                            if trace::sample_unverified() {
                                trace::event("session_admitted", format_args!("active={admitted}"));
                            }
                            let reason = tokio::select! {
                                biased;
                                _ = cancel.cancelled() => "service_stop",
                                _ = handover => "network_handover",
                                _ = handle_client(p, conn, cancel.clone()) => "finished",
                            };
                            cancel.cancel();
                            trace::end(reason);
                        }));
                    }
                    Err(_) => {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                }
            }
        }
    }

    drop(listener);
    cancel_root.cancel();
    while tasks.join_next().await.is_some() {}
    Ok(())
}

/// Flowseal `dc_redirects` defaults. Auto mode sends no explicit map;
/// DC2 and DC4 still have a direct WebSocket target. Other DCs stay
/// unconfigured and use CF/TCP fallback. An explicit IP is not replaced.
pub fn apply_default_dc_redirects(mut map: HashMap<i32, String>) -> HashMap<i32, String> {
    map.entry(2)
        .or_insert_with(|| SHARED_DIRECT_WSS_IP.to_owned());
    map.entry(4)
        .or_insert_with(|| SHARED_DIRECT_WSS_IP.to_owned());
    map
}

// Only a stalled TCP or TLS handshake contributes to the cross-domain
// breaker. DNS, certificate and Upgrade failures remain endpoint-local here.
fn cf_443_path_timeout(error: &WsError) -> bool {
    matches!(error, WsError::Tcp(e) | WsError::Tls(e) if e.kind() == std::io::ErrorKind::TimedOut)
}

#[test]
fn cf_443_gate_preserves_tcp_loss_without_counting_certificate_dns_or_upgrade_errors() {
    use std::io::ErrorKind::{InvalidData, TimedOut};
    assert!(cf_443_path_timeout(&WsError::Tcp(TimedOut.into())));
    assert!(cf_443_path_timeout(&WsError::Tls(TimedOut.into())));
    assert!(!cf_443_path_timeout(&WsError::Tls(InvalidData.into())));
    assert!(!cf_443_path_timeout(&WsError::Dns(TimedOut.into())));
    assert!(!cf_443_path_timeout(&WsError::Upgrade(Box::new(
        WsError::Timeout
    ))));
}

fn is_network_dial_failure(error: &WsError) -> bool {
    matches!(error, WsError::Dns(_) | WsError::Tcp(_))
        || matches!(error, WsError::Tls(e) if e.kind() == std::io::ErrorKind::TimedOut)
}

fn connect_failure_class(error: &WsError) -> FailureClass {
    use std::io::ErrorKind::TimedOut;
    match error {
        WsError::Timeout => FailureClass::Timeout,
        WsError::Dns(err) | WsError::Tcp(err) | WsError::Tls(err) | WsError::Io(err)
            if err.kind() == TimedOut =>
        {
            FailureClass::Timeout
        }
        WsError::Upgrade(err) if matches!(err.as_ref(), WsError::Timeout) => FailureClass::Timeout,
        WsError::Dns(_) => FailureClass::Dns,
        WsError::Tcp(_) => FailureClass::Tcp,
        WsError::Tls(_) => FailureClass::Tls,
        WsError::Handshake(_) | WsError::Upgrade(_) | WsError::Closed(_) => FailureClass::Websocket,
        _ => FailureClass::Other,
    }
}

fn tcp_fallback_allowed(enabled: bool, destination: &str) -> bool {
    enabled && !destination.is_empty()
}

pub const CF_ATTEMPTS_PER_SESSION: usize = 2;

pub fn limit_cf_domains(domains: Vec<String>) -> Vec<String> {
    domains.into_iter().take(CF_ATTEMPTS_PER_SESSION).collect()
}

#[cfg(test)]
#[path = "cold_probe.rs"]
mod cold_probe;

#[cfg(test)]
pub(crate) mod route_policy_tests {
    use super::*;

    #[test]
    fn direct_candidates_never_cross_main_and_media_roles() {
        struct Restore(HashMap<i32, String>);
        impl Drop for Restore {
            fn drop(&mut self) {
                *DC_OPT.write() = std::mem::take(&mut self.0);
            }
        }
        let _restore = Restore(DC_OPT.read().clone());
        for target in [SHARED_DIRECT_WSS_IP, "192.0.2.4"] {
            *DC_OPT.write() = apply_default_dc_redirects(HashMap::from([(4, target.to_owned())]));
            for mode in [RouteMode::Automatic, RouteMode::TlsOnly, RouteMode::Manual] {
                let _mode = TestRouteMode::new(mode);
                for epoch in [9, 18] {
                    for test in [false, true] {
                        for (dc, media, expected) in [
                            (4, false, "kws4.web.telegram.org"),
                            (4, true, "kws4-1.web.telegram.org"),
                            (2, false, "kws2.web.telegram.org"),
                            (2, true, "kws2-1.web.telegram.org"),
                        ] {
                            let scope = Scope {
                                dc: DcKey::new(dc, media, test),
                                epoch,
                            };
                            let plan = route_candidates(scope);
                            let hosts: Vec<_> = plan
                                .iter()
                                .filter(|c| c.kind == Route::DirectWss)
                                .map(|c| c.host.as_str())
                                .collect();
                            assert_eq!(hosts, [expected], "{scope:?} {mode:?} target={target}");
                        }
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn mismatched_direct_routes_are_rejected_before_pool_or_network_use() {
        let pools = ProxyPools::new(CancellationToken::new());
        for (dc, media, invalid_host) in [
            (4, false, "kws4-1.web.telegram.org"),
            (4, true, "kws4.web.telegram.org"),
            (2, false, "kws4.web.telegram.org"),
        ] {
            let scope = Scope {
                dc: DcKey::new(dc, media, false),
                epoch: trace::network(),
            };
            let candidate = Candidate::new(
                Route::DirectWss,
                invalid_host.into(),
                "127.0.0.1".into(),
                true,
            );
            assert!(matches!(
                acquire_candidate(&pools, scope, &candidate, WS_PATH).await,
                Err(WsError::Other(reason)) if reason == "direct_dc_role_mismatch"
            ));
        }
        assert!(pools.ws.slots.lock().await.is_empty());
    }

    pub(super) fn client_init(secret: &[u8; 16], signed_dc: i16) -> [u8; 64] {
        let mut init = [0x49; 64];
        init[56..60].fill(0xdd);
        init[60..62].copy_from_slice(&signed_dc.to_le_bytes());
        let key = Sha256::digest([&init[8..40], secret.as_slice()].concat());
        let mut cipher =
            ctr::Ctr128BE::<aes::Aes256>::new_from_slices(&key, &init[40..56]).unwrap();
        let mut encrypted = init;
        cipher.apply_keystream(&mut encrypted);
        init[56..].copy_from_slice(&encrypted[56..]);
        init
    }

    use aes::cipher::{KeyIvInit, StreamCipher};

    #[test]
    fn client_init_validates_secret_and_keeps_media_and_test_independent() {
        let secret = [0x42; 16];
        for (signed, dc, media, test) in [
            (2, 2, false, false),
            (-2, 2, true, false),
            (203, 203, false, false),
            (-10004, 4, true, true),
            (10005, 5, false, true),
        ] {
            let init = client_init(&secret, signed);
            let (proto, _, key) = decode_client_init(&init, &secret, false).unwrap();
            assert_eq!(proto, PROTO_PADDED_INTERMEDIATE_INT);
            assert_eq!(key, DcKey::new(dc, media, test));
            assert!(decode_client_init(&init, &[0x43; 16], false).is_none());
        }
        assert!(decode_client_init(&client_init(&secret, 0), &secret, false).is_none());
    }

    #[test]
    fn media_override_and_host_alias_leave_logical_dc_unchanged() {
        let map = parse_cidr_pool("2:192.0.2.2,-2:192.0.2.3");
        assert_eq!(configured_target(&map, 2, true).unwrap(), "192.0.2.3");
        assert_eq!(configured_target(&map, 2, false).unwrap(), "192.0.2.2");
        assert_eq!(ws_domains(203, false), ["kws2.web.telegram.org"]);
        assert_eq!(ws_domains(203, true)[0], "kws2-1.web.telegram.org");

        let (init, _, _) = relay_init([0xdd; 4], -203);
        let mut cipher =
            ctr::Ctr128BE::<aes::Aes256>::new_from_slices(&init[8..40], &init[40..56]).unwrap();
        let mut plaintext = init;
        cipher.apply_keystream(&mut plaintext);
        assert_eq!(
            i16::from_le_bytes(plaintext[60..62].try_into().unwrap()),
            -203
        );
    }

    #[test]
    fn unconfigured_dc203_routes_via_cdn_fallbacks_without_hijacking_to_dc2() {
        let mut map = apply_default_dc_redirects(HashMap::new());
        let main = DcKey::new(203, false, false);
        let media = DcKey::new(203, true, false);
        let test = DcKey::new(203, false, true);
        assert_eq!(select_direct_target(&map, main), None);
        assert_eq!(select_direct_target(&map, media), None);
        assert_eq!(select_direct_target(&map, test), None);

        static DC203_LOCK: parking_lot::Mutex<()> = parking_lot::const_mutex(());
        let _guard = DC203_LOCK.lock();
        let prev_dc_opt = DC_OPT.read().clone();
        let prev_cf = CFPROXY_ENABLED.swap(true, Ordering::Relaxed);
        let prev_tcp = TCP_FALLBACK_ENABLED.swap(true, Ordering::Relaxed);
        let prev_workers = CF_WORKER_DOMAINS.read().clone();
        let prev_domains = crate::balancer::BALANCER.read().get_domains_for_dc(203);

        *DC_OPT.write() = map.clone();
        crate::balancer::BALANCER
            .write()
            .update_domains_list(&["cdn-test.co.uk".into()]);
        *CF_WORKER_DOMAINS.write() = vec!["worker-cdn.example".into()];
        let wifi_epoch = trace::change_network(1, 8801, true);

        for dc_key in [main, media] {
            let candidates = route_candidates(Scope {
                epoch: wifi_epoch,
                dc: dc_key,
            });
            assert!(
                candidates.iter().all(|c| c.kind != Route::DirectWss),
                "unconfigured CDN DC 203 must never hijack to DC 2 DirectWss: {candidates:?}"
            );
            assert!(candidates.iter().any(|c| {
                c.kind == Route::WorkerWss
                    && c.host == "worker-cdn.example"
                    && c.target == "91.105.192.100"
            }));
            assert!(candidates.iter().any(|c| {
                c.kind == Route::CfWss
                    && c.host == "kws203.cdn-test.co.uk"
                    && c.target == "cdn-test.co.uk"
            }));
            assert!(candidates
                .iter()
                .any(|c| { c.kind == Route::Tcp && c.target == "91.105.192.100" }));
        }

        *DC_OPT.write() = prev_dc_opt;
        CFPROXY_ENABLED.store(prev_cf, Ordering::Relaxed);
        TCP_FALLBACK_ENABLED.store(prev_tcp, Ordering::Relaxed);
        *CF_WORKER_DOMAINS.write() = prev_workers;
        crate::balancer::BALANCER
            .write()
            .update_domains_list(&prev_domains);

        map.insert(203, "192.0.2.3".into());
        map.insert(-203, "192.0.2.4".into());
        assert_eq!(select_direct_target(&map, main), Some("192.0.2.3"));
        assert_eq!(select_direct_target(&map, media), Some("192.0.2.4"));
    }

    #[test]
    fn parse_res_pq_fingerprints_handles_padded_and_unpadded_frames() {
        let (_, nonce) = request_pq();
        let expected_fp = 0xC3B4_2B02_6CE8_6B21u64;
        let base = build_valid_res_pq_frame(&nonce);
        assert_eq!(
            parse_res_pq_fingerprints(&base, &nonce, false),
            Some(vec![expected_fp])
        );
        assert_eq!(
            parse_res_pq_fingerprints(&base, &nonce, true),
            Some(vec![expected_fp])
        );

        // Padded Intermediate allows 0..=15 random padding bytes inside raw_len.
        for pad_len in 1usize..=15 {
            let mut padded = base.clone();
            let orig_len = LittleEndian::read_u32(&padded[0..4]);
            LittleEndian::write_u32(&mut padded[0..4], orig_len + pad_len as u32);
            padded.extend(std::iter::repeat_n(0xA7u8, pad_len));
            assert!(
                !reply_is_res_pq(&padded, &nonce),
                "unpadded validator must reject {pad_len}-byte padding"
            );
            assert_eq!(
                parse_res_pq_fingerprints(&padded, &nonce, true),
                Some(vec![expected_fp]),
                "padded validator must accept {pad_len}-byte random padding"
            );
        }

        // 16 padding bytes exceeds MTProto Padded Intermediate spec (0..=15).
        let mut over_padded = base.clone();
        let orig_len = LittleEndian::read_u32(&over_padded[0..4]);
        LittleEndian::write_u32(&mut over_padded[0..4], orig_len + 16);
        over_padded.extend(std::iter::repeat_n(0xA7u8, 16));
        assert_eq!(parse_res_pq_fingerprints(&over_padded, &nonce, true), None);
    }

    #[test]
    fn explicit_policy_can_forbid_tcp_even_with_a_destination() {
        assert!(!tcp_fallback_allowed(false, "192.0.2.1"));
        assert!(!tcp_fallback_allowed(true, ""));
        assert!(tcp_fallback_allowed(true, "192.0.2.1"));
    }

    pub(super) fn request_pq() -> ([u8; 44], [u8; 16]) {
        let mut request = [0u8; 44];
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap();
        let id = (now.as_secs() << 32) | (u64::from(now.subsec_nanos()) << 2);
        let mut nonce = [0u8; 16];
        rand::thread_rng().fill_bytes(&mut nonce);
        request[..4].copy_from_slice(&40u32.to_le_bytes());
        request[12..20].copy_from_slice(&id.to_le_bytes());
        request[20..24].copy_from_slice(&20u32.to_le_bytes());
        request[24..28].copy_from_slice(&0xbe7e8ef1u32.to_le_bytes());
        request[28..].copy_from_slice(&nonce);
        (request, nonce)
    }

    pub(crate) fn build_valid_res_pq_frame(nonce: &[u8; 16]) -> Vec<u8> {
        build_valid_res_pq_frame_parts(
            nonce,
            &[0x17, 0xED, 0x48, 0x94, 0x1A, 0x08, 0xF9, 0x81],
            &[0xC3B4_2B02_6CE8_6B21],
        )
    }

    pub(super) fn build_valid_res_pq_frame_parts(
        nonce: &[u8; 16],
        pq: &[u8],
        fingerprints: &[u64],
    ) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&0x05162463u32.to_le_bytes());
        body.extend_from_slice(nonce);
        body.extend_from_slice(&[0xA5u8; 16]); // server_nonce
        if pq.len() < 254 {
            body.push(pq.len() as u8);
            body.extend_from_slice(pq);
            let pad = (4 - ((1 + pq.len()) % 4)) % 4;
            body.resize(body.len() + pad, 0);
        } else {
            body.push(254);
            let len_bytes = (pq.len() as u32).to_le_bytes();
            body.extend_from_slice(&len_bytes[..3]);
            body.extend_from_slice(pq);
            let pad = (4 - ((4 + pq.len()) % 4)) % 4;
            body.resize(body.len() + pad, 0);
        }
        body.extend_from_slice(&0x1cb5c415u32.to_le_bytes());
        body.extend_from_slice(&(fingerprints.len() as u32).to_le_bytes());
        for fp in fingerprints {
            body.extend_from_slice(&fp.to_le_bytes());
        }

        let frame_len = (20 + body.len()) as u32;
        let mut frame = Vec::with_capacity(4 + frame_len as usize);
        frame.extend_from_slice(&frame_len.to_le_bytes());
        frame.extend_from_slice(&[0u8; 8]); // auth_key_id = 0
        frame.extend_from_slice(&0x6000_0000_0000_0001u64.to_le_bytes()); // non-zero message_id
        frame.extend_from_slice(&(body.len() as u32).to_le_bytes());
        frame.extend_from_slice(&body);
        frame
    }

    pub(super) use super::reply_is_res_pq;

    async fn read_full_intermediate_frame_tcp(
        socket: &mut TcpStream,
        down: &mut TrackedStream,
    ) -> std::io::Result<Vec<u8>> {
        let mut hdr = [0u8; 4];
        socket.read_exact(&mut hdr).await?;
        down.xor(&mut hdr);
        let raw_len = LittleEndian::read_u32(&hdr);
        if (raw_len & 0x8000_0000) != 0 || raw_len == 4 || raw_len > 4096 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("invalid intermediate frame len={raw_len}"),
            ));
        }
        let mut frame = vec![0u8; 4 + raw_len as usize];
        frame[..4].copy_from_slice(&hdr);
        socket.read_exact(&mut frame[4..]).await?;
        down.xor(&mut frame[4..]);
        Ok(frame)
    }

    async fn read_full_intermediate_frame_ws(
        ws: &RawWebSocket,
        down: &mut TrackedStream,
        deadline: tokio::time::Instant,
    ) -> Result<Vec<u8>, String> {
        let mut reply = Vec::new();
        let mut expected_total: Option<usize> = None;
        loop {
            let mut chunk = tokio::time::timeout_at(deadline, ws.recv())
                .await
                .map_err(|_| "reply_timeout".to_string())?
                .map_err(|e| format!("reply {} bytes={}", e.compact(), reply.len()))?;
            down.xor(&mut chunk);
            reply.extend_from_slice(&chunk);
            if expected_total.is_none() && reply.len() >= 4 {
                let raw_len = LittleEndian::read_u32(&reply[..4]);
                if raw_len == 4 && reply.len() >= 8 {
                    let code = LittleEndian::read_i32(&reply[4..8]);
                    return Err(format!("transport_error={code}"));
                }
                if (raw_len & 0x8000_0000) != 0 || raw_len > 4096 {
                    return Err(format!("invalid_frame_len={raw_len}"));
                }
                expected_total = Some(4 + raw_len as usize);
            }
            if let Some(total) = expected_total {
                if reply.len() >= total {
                    reply.truncate(total);
                    return Ok(reply);
                }
            }
        }
    }

    #[test]
    #[ignore = "requires network access to Telegram public WebSocket endpoints"]
    fn isolated_proxy_req_pq() {
        use std::ffi::CString;

        let address = std::net::TcpListener::bind(("127.0.0.1", 0))
            .unwrap()
            .local_addr()
            .unwrap();
        let host = CString::new("127.0.0.1").unwrap();
        let secret = [0x42; 16];
        let secret_argument = CString::new(hex::encode(secret)).unwrap();
        let selected = std::env::var("TGWS_PROBE_DC")
            .ok()
            .and_then(|value| value.parse::<i16>().ok());
        let candidates: Vec<_> = [2i16, 4, -2, -4]
            .into_iter()
            .filter(|dc| selected.is_none_or(|selected| selected == *dc))
            .collect();
        assert!(
            !candidates.is_empty(),
            "select one of the supported signed DCs"
        );
        let expected = candidates.len();
        crate::SetTcpFallbackEnabled(0);
        CFPROXY_ENABLED.store(false, Ordering::Relaxed);
        let result = unsafe {
            crate::StartProxy(
                host.as_ptr(),
                i32::from(address.port()),
                std::ptr::null(),
                secret_argument.as_ptr(),
                1,
            )
        };
        assert_eq!(result, 0);
        struct StopGuard;
        impl Drop for StopGuard {
            fn drop(&mut self) {
                crate::StopProxy();
                crate::SetTcpFallbackEnabled(1);
                CFPROXY_ENABLED.store(true, Ordering::Relaxed);
            }
        }
        let _guard = StopGuard;

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let passed = runtime.block_on(async {
            let mut wrong = TcpStream::connect(address).await.unwrap();
            wrong.write_all(&client_init(&[0x43; 16], 2)).await.unwrap();
            let rejected = tokio::time::timeout(Duration::from_secs(2), wrong.read(&mut [0])).await;
            assert!(
                matches!(rejected, Ok(Ok(0))),
                "wrong secret was not rejected"
            );

            let mut probes = tokio::task::JoinSet::new();
            for dc in candidates {
                probes.spawn(async move {
                    let started = std::time::Instant::now();
                    let result = tokio::time::timeout(Duration::from_secs(14), async {
                        let mut socket = TcpStream::connect(address).await?;
                        let init = client_init(&secret, dc);
                        let (_, mut up, _) = decode_client_init(&init, &secret, false).unwrap();
                        let reversed: Vec<_> = init[8..56].iter().rev().copied().collect();
                        let key = Sha256::digest([&reversed[..32], secret.as_slice()].concat());
                        let mut down = new_aes_ctr(&key, &reversed[32..]);
                        let (mut request, nonce) = request_pq();
                        up.xor(&mut request);
                        socket.write_all(&init).await?;
                        socket.write_all(&request).await?;
                        let reply =
                            read_full_intermediate_frame_tcp(&mut socket, &mut down).await?;
                        Ok::<_, std::io::Error>(reply_is_res_pq_padded(&reply, &nonce))
                    })
                    .await;
                    println!(
                        "local_proxy dc={dc} elapsed_ms={} result={result:?}",
                        started.elapsed().as_millis()
                    );
                    matches!(result, Ok(Ok(true)))
                });
            }
            let mut successes = 0;
            while let Some(result) = probes.join_next().await {
                successes += usize::from(result.unwrap());
            }
            successes
        });
        assert_eq!(
            passed, expected,
            "a DC did not return a validated resPQ through the isolated proxy"
        );
    }

    async fn public_wss_response(
        dc: i16,
        ip: &str,
        domain: &str,
    ) -> Result<Result<usize, String>, tokio::time::error::Elapsed> {
        tokio::time::timeout(Duration::from_secs(12), async {
            let ws = ws_connect_full_opts(ip, domain, WS_PATH, 4.0, None, Some(true))
                .await
                .map_err(|e| format!("dial {}", e.compact()))?;
            wss_req_pq(ws, dc).await
        })
        .await
    }

    async fn wss_req_pq(ws: RawWebSocket, dc: i16) -> Result<usize, String> {
        let (init, mut up, mut down) = relay_init([0xdd; 4], dc);
        ws.send(&init)
            .await
            .map_err(|e| format!("init {}", e.compact()))?;
        let (mut request, nonce) = request_pq();
        up.xor(&mut request);
        ws.send(&request)
            .await
            .map_err(|e| format!("send {}", e.compact()))?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let reply = read_full_intermediate_frame_ws(&ws, &mut down, deadline).await?;
        if !reply_is_res_pq_padded(&reply, &nonce) {
            return Err(format!("invalid_resPQ bytes={}", reply.len()));
        }
        Ok::<_, String>(reply.len())
    }

    #[tokio::test]
    #[ignore = "requires public Cloudflare fallback connectivity"]
    async fn cloudflare_wss_probe() {
        init_logging(true);
        let domains = std::env::var("TGWS_CF_PROBE_DOMAIN")
            .ok()
            .map(|domain| configured_user_domains(&domain))
            .unwrap_or_else(default_cfproxy_domains);
        let mut successes = 0;
        for (index, base_domain) in domains.iter().take(2).enumerate() {
            let host = format!("kws2.{base_domain}");
            let result = trace::SESSION
                .scope(trace::Session::new(1, index as u64 + 1), async {
                    trace::set_route(Route::CfWss);
                    tokio::time::timeout(Duration::from_secs(20), async {
                        let ws = cf_connect_domain(&host, WS_PATH, true)
                            .await
                            .map_err(|error| error.compact())?;
                        wss_req_pq(ws, 2).await
                    })
                    .await
                })
                .await;
            println!("cloudflare_wss candidate={index} result={result:?}");
            successes += usize::from(matches!(result, Ok(Ok(_))));
        }
        assert_ne!(
            successes, 0,
            "no Cloudflare fallback returned a nonce-matched resPQ"
        );
    }

    #[tokio::test]
    #[ignore = "requires public Cloudflare fallback connectivity for DC 2 and CDN DC 203"]
    async fn cloudflare_dc2_and_dc203_sni_split_probe() {
        init_logging(true);
        let domains = std::env::var("TGWS_CF_PROBE_DOMAIN")
            .ok()
            .map(|domain| configured_user_domains(&domain))
            .unwrap_or_else(default_cfproxy_domains);
        let mut dc2_fps: Option<Vec<u64>> = None;
        let mut dc203_fps: Option<Vec<u64>> = None;
        for (index, base_domain) in domains.iter().take(2).enumerate() {
            for dc in [2i16, 203i16] {
                let host = format!("kws{dc}.{base_domain}");
                let result = trace::SESSION
                    .scope(
                        trace::Session::new(203, (index * 2 + usize::from(dc == 203) + 1) as u64),
                        async {
                            trace::set_route(Route::CfWss);
                            tokio::time::timeout(Duration::from_secs(16), async {
                                let ws = cf_connect_domain(&host, WS_PATH, true)
                                    .await
                                    .map_err(|error| error.compact())?;
                                let (init, mut up, mut down) = relay_init([0xdd; 4], dc);
                                ws.send(&init)
                                    .await
                                    .map_err(|e| format!("init {}", e.compact()))?;
                                let (mut request, nonce) = request_pq();
                                up.xor(&mut request);
                                ws.send(&request)
                                    .await
                                    .map_err(|e| format!("send {}", e.compact()))?;
                                let deadline =
                                    tokio::time::Instant::now() + Duration::from_secs(10);
                                let reply =
                                    read_full_intermediate_frame_ws(&ws, &mut down, deadline)
                                        .await?;
                                parse_res_pq_fingerprints(&reply, &nonce, true)
                                    .ok_or_else(|| format!("invalid_resPQ bytes={}", reply.len()))
                            })
                            .await
                        },
                    )
                    .await;
                println!("cf_sni_split candidate={index} dc={dc} result={result:?}");
                if let Ok(Ok(fps)) = result {
                    if dc == 2 && dc2_fps.is_none() {
                        dc2_fps = Some(fps);
                    } else if dc == 203 && dc203_fps.is_none() {
                        dc203_fps = Some(fps);
                    }
                }
            }
        }
        let dc2 = dc2_fps.expect("DC 2 via CF base-domain SNI did not return validated resPQ");
        let dc203 =
            dc203_fps.expect("CDN DC 203 via CF base-domain SNI did not return validated resPQ");
        assert_ne!(
            dc2, dc203,
            "CDN DC 203 must return CDN RSA fingerprints distinct from DC 2 master fingerprints"
        );
    }

    #[tokio::test]
    #[ignore = "compares public Cloudflare TLS and MTProto on the device under test"]
    async fn cloudflare_client_hello_comparison() {
        init_logging(true);
        let domains = std::env::var("TGWS_CF_PROBE_DOMAIN")
            .ok()
            .map(|domain| configured_user_domains(&domain))
            .unwrap_or_else(default_cfproxy_domains);
        let mut cases = tokio::task::JoinSet::new();
        for (index, domain) in domains.into_iter().take(2).enumerate() {
            for dc in [2i16, -4] {
                let host = format!("kws{}.{domain}", dc.abs());
                cases.spawn(async move {
                    let lookup = tokio::time::timeout(
                        Duration::from_secs(5),
                        tokio::net::lookup_host((&*host, 443)),
                    )
                    .await;
                    let Ok(Ok(mut addresses)) = lookup else {
                        println!("AB domain={index} dc={dc} step=dns failed");
                        return false;
                    };
                    let Some(address) = addresses.find(|address| public_fallback_ip(address.ip()))
                    else {
                        println!("AB domain={index} dc={dc} step=dns no_public_address");
                        return false;
                    };
                    let ip = address.ip().to_string();
                    let mut replied = false;
                    use crate::ws::WsDialProfile::{SplitClientHello, Standard, Tls12};
                    for (profile_index, profile) in
                        [Standard, SplitClientHello, Tls12].into_iter().enumerate()
                    {
                        let trial = index * 6 + usize::from(dc < 0) * 3 + profile_index + 1;
                        let result = trace::SESSION
                            .scope(trace::Session::new(2, trial as u64), async {
                                trace::set_route(Route::CfWss);
                                tokio::time::timeout(Duration::from_secs(16), async {
                                    let ws = crate::ws::ws_connect_profile(
                                        &ip,
                                        &host,
                                        WS_PATH,
                                        CFPROXY_DIAL_PHASE_TIMEOUT,
                                        profile,
                                    )
                                    .await
                                    .map_err(|error| error.compact())?;
                                    wss_req_pq(ws, dc).await
                                })
                                .await
                            })
                            .await;
                        replied |= matches!(result, Ok(Ok(_)));
                        println!("AB domain={index} dc={dc} profile={profile:?} result={result:?}");
                    }
                    replied
                });
            }
        }
        let mut successes = 0;
        while let Some(result) = cases.join_next().await {
            successes += usize::from(result.unwrap());
        }
        assert_ne!(successes, 0, "no case returned a nonce-matched resPQ");
    }

    #[tokio::test]
    #[ignore = "requires the documented named Telegram WSS endpoints"]
    async fn telegram_named_wss_probe() {
        init_logging(true);
        let candidates = [
            (1, "pluto.web.telegram.org"),
            (-1, "pluto-1.web.telegram.org"),
            (5, "flora.web.telegram.org"),
            (-5, "flora-1.web.telegram.org"),
            (2, "venus.web.telegram.org"),
            (-2, "venus-1.web.telegram.org"),
        ];
        let mut successes = 0;
        for (i, (dc, host)) in candidates.into_iter().enumerate() {
            let started = std::time::Instant::now();
            let result = trace::SESSION
                .scope(trace::Session::new(1, (i + 1) as u64), async {
                    trace::set_route(Route::DirectWss);
                    public_wss_response(dc, "", host).await
                })
                .await;
            println!(
                "named_wss signed_dc={dc} host={host} elapsed_ms={} result={result:?}",
                started.elapsed().as_millis()
            );
            successes += usize::from(matches!(result, Ok(Ok(_))));
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
        assert!(
            successes != 0,
            "no named endpoint returned a validated resPQ"
        );
    }

    // Run explicitly on each network under test. Uses an unauthenticated
    // Telegram request and a fresh nonce, with no dependency on app settings.
    #[tokio::test]
    #[ignore = "requires network access to Telegram public WebSocket endpoints"]
    async fn telegram_wss_probe() {
        init_logging(true);
        let cases = [
            (1, "", false),
            (2, "149.154.167.220", false),
            (2, "149.154.167.220", true),
            (-2, "149.154.167.220", true),
            (-2, "149.154.167.220", false),
            (4, "149.154.167.220", false),
            (4, "149.154.167.220", true),
            (-4, "149.154.167.220", true),
            (-4, "149.154.167.220", false),
            (5, "", false),
            (201, "", false),
            (203, "", false),
            (1, "149.154.167.220", false),
            (5, "149.154.167.220", false),
            (203, "149.154.167.220", false),
            (203, "91.105.192.100", false),
        ];
        let selected_dc = std::env::var("TGWS_PROBE_DC")
            .ok()
            .and_then(|dc| dc.parse::<i16>().ok());
        let mut probes = tokio::task::JoinSet::new();
        for (index, (dc, ip, media_host)) in cases.into_iter().enumerate() {
            if selected_dc.is_some_and(|id| id != dc) {
                continue;
            }
            probes.spawn(async move {
                let started = std::time::Instant::now();
                let domain = ws_domains(i32::from(dc).abs(), media_host).remove(0);
                let result = trace::SESSION.scope(trace::Session::new(1, (index + 1) as u64), async {
                    trace::set_route(Route::DirectWss);
                    public_wss_response(dc, ip, &domain).await
                }).await;
                let endpoint = match ip {
                    "" => "public_dns",
                    "91.105.192.100" => "dc203_legacy_ip",
                    _ => "shared_direct_override",
                };
                println!("dc={dc} media_host={media_host} endpoint={endpoint} elapsed_ms={} result={result:?}",
                    started.elapsed().as_millis());
                matches!(result, Ok(Ok(_)))
            });
        }
        let mut passed = 0;
        while let Some(result) = probes.join_next().await {
            passed += usize::from(result.unwrap());
        }
        assert!(passed != 0, "no endpoint returned a validated resPQ");
    }

    fn evaluate_cf_res_pq_probe_results(
        wss443: Result<(), String>,
        ws80: Result<(), String>,
    ) -> Result<(), String> {
        match (wss443, ws80) {
            (Ok(()), Ok(())) => Ok(()),
            (wss, ws) => Err(format!(
                "required Cloudflare routes did not both return validated MTProto resPQ: wss443={wss:?} ws80={ws:?}"
            )),
        }
    }

    #[tokio::test]
    async fn controlled_cf_res_pq_probe_matrix_never_false_passes() {
        assert!(evaluate_cf_res_pq_probe_results(Ok(()), Ok(())).is_ok());
        assert!(evaluate_cf_res_pq_probe_results(Ok(()), Err("reply_timeout".into())).is_err());
        assert!(evaluate_cf_res_pq_probe_results(Err("tls_timeout".into()), Ok(())).is_err());
        assert!(evaluate_cf_res_pq_probe_results(
            Err("tls_timeout".into()),
            Err("tcp_error".into())
        )
        .is_err());

        // Verify full MTProto resPQ validation accepts variable valid sizes (1 and 3 fingerprints).
        let (_, nonce) = request_pq();
        let valid_1fp = build_valid_res_pq_frame(&nonce);
        assert!(reply_is_res_pq(&valid_1fp, &nonce));
        let valid_3fp = build_valid_res_pq_frame_parts(
            &nonce,
            &[0x17, 0xED, 0x48, 0x94, 0x1A, 0x08, 0xF9, 0x81],
            &[0x1111, 0x2222, 0x3333],
        );
        assert_ne!(valid_1fp.len(), valid_3fp.len());
        assert!(reply_is_res_pq(&valid_3fp, &nonce));

        // Truncated 44-byte prefix with matching nonce MUST be rejected!
        let mut truncated_44 = vec![0u8; 44];
        LittleEndian::write_u32(&mut truncated_44[0..4], 40);
        LittleEndian::write_u64(&mut truncated_44[12..20], 1);
        LittleEndian::write_u32(&mut truncated_44[20..24], 20);
        LittleEndian::write_u32(&mut truncated_44[24..28], 0x05162463);
        truncated_44[28..44].copy_from_slice(&nonce);
        assert!(!reply_is_res_pq(&truncated_44, &nonce));

        // Truncated full frame (missing last byte).
        assert!(!reply_is_res_pq(&valid_1fp[..valid_1fp.len() - 1], &nonce));

        // Wrong nonce.
        let mut wrong_nonce = valid_1fp.clone();
        wrong_nonce[28] ^= 0xff;
        assert!(!reply_is_res_pq(&wrong_nonce, &nonce));

        // Wrong constructor.
        let mut wrong_ctor = valid_1fp.clone();
        LittleEndian::write_u32(&mut wrong_ctor[24..28], 0xdeadbeef);
        assert!(!reply_is_res_pq(&wrong_ctor, &nonce));

        // Non-zero auth_key_id.
        let mut bad_auth_key = valid_1fp.clone();
        bad_auth_key[4] = 1;
        assert!(!reply_is_res_pq(&bad_auth_key, &nonce));

        // Invalid TL string length (0 or 255) and bad vector constructor / trailing garbage bytes.
        let mut bad_pq_len = valid_1fp.clone();
        bad_pq_len[60] = 255;
        assert!(!reply_is_res_pq(&bad_pq_len, &nonce));

        let mut bad_vec_ctor = valid_1fp.clone();
        LittleEndian::write_u32(&mut bad_vec_ctor[72..76], 0x11223344);
        assert!(!reply_is_res_pq(&bad_vec_ctor, &nonce));

        let mut trailing_bytes = valid_1fp.clone();
        trailing_bytes.extend_from_slice(&[0, 0, 0, 0]);
        assert!(!reply_is_res_pq(&trailing_bytes, &nonce));

        // 4-byte terminal MTProto transport error (-404).
        let mut transport_err = Vec::new();
        transport_err.extend_from_slice(&4u32.to_le_bytes());
        transport_err.extend_from_slice(&(-404i32).to_le_bytes());
        assert!(!reply_is_res_pq(&transport_err, &nonce));
    }

    #[tokio::test]
    #[ignore = "external network probe: requires live Cloudflare WSS/443 and plaintext WS/80 returning MTProto resPQ"]
    async fn cf_wss443_and_plain_ws80_return_res_pq() {
        init_logging(true);
        let domain = crate::cfproxy::default_cfproxy_domains()
            .into_iter()
            .next()
            .expect("cf domain");
        let host = format!("kws2.{domain}");
        let mut wss443_result: Result<(), String> = Err("not_run".into());
        let mut ws80_result: Result<(), String> = Err("not_run".into());
        for (label, secure) in [("wss443", true), ("ws80", false)] {
            let started = std::time::Instant::now();
            let result = async {
                let ws = crate::cfproxy::cf_connect_domain(&host, "/apiws", secure)
                    .await
                    .map_err(|e| e.compact())?;
                let (init, mut up, mut down) = relay_init([0xdd; 4], 2);
                let (mut request, nonce) = request_pq();
                up.xor(&mut request);
                ws.send(&init).await.map_err(|e| e.compact())?;
                ws.send(&request).await.map_err(|e| e.compact())?;
                let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
                let reply = read_full_intermediate_frame_ws(&ws, &mut down, deadline).await?;
                if reply_is_res_pq_padded(&reply, &nonce) {
                    Ok(())
                } else {
                    Err(format!("invalid_resPQ bytes={}", reply.len()))
                }
            }
            .await;
            println!(
                "transport={label} port={} elapsed_ms={} result={result:?}",
                if secure { 443 } else { 80 },
                started.elapsed().as_millis()
            );
            if secure {
                wss443_result = result;
            } else {
                ws80_result = result;
            }
        }
        evaluate_cf_res_pq_probe_results(wss443_result, ws80_result).unwrap();
    }

    #[tokio::test]
    #[ignore = "requires network access to Telegram public TCP endpoints"]
    async fn telegram_tcp_probe() {
        let mut probes = tokio::task::JoinSet::new();
        for dc in [1i16, 2, -2, 3, 4, -4, 5, 203] {
            let ip = DC_DEFAULT_IPS[&i32::from(dc).abs()];
            probes.spawn(async move {
                let started = std::time::Instant::now();
                let result = async {
                    let mut socket =
                        tokio::time::timeout(Duration::from_secs(4), TcpStream::connect((ip, 443)))
                            .await
                            .map_err(|_| "tcp_timeout")?
                            .map_err(|_| "tcp_error")?;
                    tokio::time::timeout(Duration::from_secs(4), async {
                        let (init, mut up, mut down) = relay_init([0xdd; 4], dc);
                        let (mut request, nonce) = request_pq();
                        up.xor(&mut request);
                        socket
                            .write_all(&init)
                            .await
                            .map_err(|_| "init_write_error")?;
                        socket
                            .write_all(&request)
                            .await
                            .map_err(|_| "request_write_error")?;
                        let reply = read_full_intermediate_frame_tcp(&mut socket, &mut down)
                            .await
                            .map_err(|_| "reply_read_error")?;
                        reply_is_res_pq_padded(&reply, &nonce)
                            .then_some(())
                            .ok_or("invalid_resPQ")
                    })
                    .await
                    .map_err(|_| "reply_timeout")?
                }
                .await;
                println!(
                    "raw_tcp dc={dc} elapsed_ms={} result={result:?}",
                    started.elapsed().as_millis()
                );
                result.is_ok()
            });
        }
        let mut passed = 0;
        while let Some(result) = probes.join_next().await {
            passed += usize::from(result.unwrap());
        }
        assert!(
            passed != 0,
            "no raw TCP destination returned a validated resPQ"
        );
    }

    #[tokio::test]
    async fn tcp_half_close_preserves_a_delayed_response() {
        use tokio::io::duplex;

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (remote, upstream) = tokio::join!(TcpStream::connect(addr), listener.accept());
        let (mut upstream, _) = upstream.unwrap();
        let (mut client, proxy) = duplex(32);
        let (read, write) = tokio::io::split(proxy);
        let cipher = || new_aes_ctr(&[0; 32], &[0; 16]);
        let relay = bridge_tcp(
            read,
            write,
            remote.unwrap(),
            cipher(),
            cipher(),
            cipher(),
            cipher(),
            CancellationToken::new(),
        );
        let exchange = async {
            client.write_all(b"request").await.unwrap();
            client.shutdown().await.unwrap();
            let mut request = Vec::new();
            upstream.read_to_end(&mut request).await.unwrap();
            assert_eq!(request, b"request");
            let response = vec![0x42; 1024 * 1024];
            let (sent, received) = tokio::join!(
                async {
                    upstream.write_all(&response).await?;
                    upstream.shutdown().await
                },
                async {
                    let mut body = Vec::new();
                    client.read_to_end(&mut body).await?;
                    Ok::<_, std::io::Error>(body)
                }
            );
            sent.unwrap();
            let received = received.unwrap();
            assert_eq!(received.len(), response.len());
            assert!(received == response);
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(relay, exchange);
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn tcp_half_close_after_upstream_fin_delivers_21_client_bytes() {
        use tokio::io::duplex;

        for with_first_response_timeout in [false, true] {
            let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let addr = listener.local_addr().unwrap();
            let (remote, upstream) = tokio::join!(TcpStream::connect(addr), listener.accept());
            let (mut upstream, _) = upstream.unwrap();
            let (mut client, proxy) = duplex(64);
            let (read, write) = tokio::io::split(proxy);
            let cipher = || new_aes_ctr(&[0; 32], &[0; 16]);
            let timeout = with_first_response_timeout.then_some(Duration::from_secs(5));
            let mut events = Vec::new();
            let relay = bridge_tcp_observed(
                read,
                write,
                remote.unwrap(),
                cipher(),
                cipher(),
                cipher(),
                cipher(),
                CancellationToken::new(),
                timeout,
                |evidence| events.push(evidence),
            );
            let payload = b"012345678901234567890";
            assert_eq!(payload.len(), 21);
            let exchange = async {
                upstream.write_all(b"prefix").await.unwrap();
                upstream.shutdown().await.unwrap();

                let mut from_upstream = Vec::new();
                client.read_to_end(&mut from_upstream).await.unwrap();
                assert_eq!(from_upstream, b"prefix");

                client.write_all(payload).await.unwrap();
                client.shutdown().await.unwrap();

                let mut from_client = Vec::new();
                upstream.read_to_end(&mut from_client).await.unwrap();
                assert_eq!(from_client, payload);
            };
            tokio::time::timeout(Duration::from_secs(5), async {
                tokio::join!(relay, exchange);
            })
            .await
            .unwrap();
            assert!(
                events.is_empty(),
                "clean half-close without prior client request must not emit failure: {events:?}"
            );
        }
    }

    #[tokio::test]
    async fn tcp_half_close_parallel_close_and_normal_eof() {
        use tokio::io::duplex;

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (remote, upstream) = tokio::join!(TcpStream::connect(addr), listener.accept());
        let (mut upstream, _) = upstream.unwrap();
        let (client, proxy) = duplex(64);
        let (read, write) = tokio::io::split(proxy);
        let cipher = || new_aes_ctr(&[0; 32], &[0; 16]);
        let relay = bridge_tcp(
            read,
            write,
            remote.unwrap(),
            cipher(),
            cipher(),
            cipher(),
            cipher(),
            CancellationToken::new(),
        );
        let exchange = async {
            let (mut c_read, mut c_write) = tokio::io::split(client);
            let (mut u_read, mut u_write) = upstream.split();
            let (c_send, u_send, c_recv, u_recv) = tokio::join!(
                async {
                    c_write.write_all(b"from-client-123456789").await?;
                    c_write.shutdown().await
                },
                async {
                    u_write.write_all(b"from-upstream-987654321").await?;
                    u_write.shutdown().await
                },
                async {
                    let mut buf = Vec::new();
                    c_read.read_to_end(&mut buf).await?;
                    Ok::<_, std::io::Error>(buf)
                },
                async {
                    let mut buf = Vec::new();
                    u_read.read_to_end(&mut buf).await?;
                    Ok::<_, std::io::Error>(buf)
                }
            );
            c_send.unwrap();
            u_send.unwrap();
            assert_eq!(c_recv.unwrap(), b"from-upstream-987654321");
            assert_eq!(u_recv.unwrap(), b"from-client-123456789");
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(relay, exchange);
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn tcp_relay_cancellation_closes_both_sides() {
        use tokio::io::duplex;

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (remote, upstream) = tokio::join!(TcpStream::connect(addr), listener.accept());
        let (mut upstream, _) = upstream.unwrap();
        let (mut client, proxy) = duplex(64);
        let (read, write) = tokio::io::split(proxy);
        let cipher = || new_aes_ctr(&[0; 32], &[0; 16]);
        let cancel = CancellationToken::new();
        let relay = bridge_tcp(
            read,
            write,
            remote.unwrap(),
            cipher(),
            cipher(),
            cipher(),
            cipher(),
            cancel.clone(),
        );
        let cancel_soon = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            cancel_soon.cancel();
        });
        tokio::time::timeout(Duration::from_secs(2), relay)
            .await
            .unwrap();
        let mut c_buf = Vec::new();
        let mut u_buf = Vec::new();
        tokio::time::timeout(Duration::from_secs(1), client.read_to_end(&mut c_buf))
            .await
            .unwrap()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(1), upstream.read_to_end(&mut u_buf))
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn websocket_cancellation_releases_a_backpressured_client() {
        let (ws, mut upstream) = crate::ws::tests::loopback_ws().await;
        let (mut client, proxy) = tokio::io::duplex(16);
        let (read, write) = tokio::io::split(proxy);
        let cipher = || new_aes_ctr(&[0; 32], &[0; 16]);
        let cancel = CancellationToken::new();
        let relay = bridge_ws(
            read,
            write,
            ws,
            "test".into(),
            2,
            true,
            None,
            cipher(),
            cipher(),
            cipher(),
            cipher(),
            cancel.clone(),
            None,
            |_| {},
        );
        let exchange = async {
            upstream
                .write_all(&build_frame(OP_BINARY, &[0x51; 4096], false))
                .await
                .unwrap();
            let mut byte = [0];
            client.read_exact(&mut byte).await.unwrap();
            assert_eq!(byte, [0x51]);
            cancel.cancel();
        };
        tokio::time::timeout(Duration::from_secs(1), async {
            tokio::join!(relay, exchange);
        })
        .await
        .unwrap();
        let mut discarded = Vec::new();
        client.read_to_end(&mut discarded).await.unwrap();
        assert!(discarded.len() <= 16);
    }

    #[test]
    fn signed_ipv6_override_survives_configuration_parsing() {
        let map = parse_cidr_pool("2:192.0.2.2,-2:2001:db8::2");
        assert_eq!(map.get(&2).map(String::as_str), Some("192.0.2.2"));
        assert_eq!(map.get(&-2).map(String::as_str), Some("2001:db8::2"));
    }

    #[test]
    fn empty_auto_map_uses_flowseal_dc2_and_dc4_direct_targets() {
        let map = apply_default_dc_redirects(parse_cidr_pool(""));
        assert_eq!(map.get(&2).map(String::as_str), Some("149.154.167.220"));
        assert_eq!(map.get(&4).map(String::as_str), Some("149.154.167.220"));
        assert!(map.get(&1).is_none());
        assert!(map.get(&3).is_none());
    }

    #[test]
    fn explicit_dc2_is_not_replaced_by_the_default() {
        let map = apply_default_dc_redirects(parse_cidr_pool("2:1.2.3.4"));
        assert_eq!(map.get(&2).map(String::as_str), Some("1.2.3.4"));
        assert_eq!(map.get(&4).map(String::as_str), Some("149.154.167.220"));
    }

    #[test]
    fn connect_errors_keep_timeout_tls_and_websocket_distinct() {
        assert_eq!(
            super::connect_failure_class(&WsError::Timeout).as_str(),
            "timeout"
        );
        assert_eq!(
            super::connect_failure_class(&WsError::Tls(std::io::ErrorKind::InvalidData.into()))
                .as_str(),
            "tls"
        );
        assert_eq!(
            super::connect_failure_class(&WsError::Upgrade(Box::new(WsError::Other(
                "invalid headers".into()
            ))))
            .as_str(),
            "websocket"
        );
    }

    #[test]
    fn cf_fallback_tries_only_two_domains_per_session() {
        let many: Vec<String> = (0..20).map(|i| format!("d{i}.example")).collect();
        let limited = limit_cf_domains(many);
        assert_eq!(limited.len(), 2);
        assert_eq!(limited[0], "d0.example");
        assert_eq!(limited[1], "d1.example");
    }

    #[tokio::test]
    async fn half_open_relay_times_out_when_the_peer_accepts_but_never_replies() {
        let (ws, _peer) = crate::ws::tests::loopback_ws().await;
        let (mut client, proxy) = tokio::io::duplex(32);
        client.write_all(b"request").await.unwrap();
        let (read, write) = tokio::io::split(proxy);
        let cipher = || new_aes_ctr(&[0; 32], &[0; 16]);
        let mut events = Vec::new();
        let result = bridge_ws(
            read,
            write,
            ws,
            "probe".into(),
            2,
            false,
            None,
            cipher(),
            cipher(),
            cipher(),
            cipher(),
            CancellationToken::new(),
            Some(Duration::from_millis(100)),
            |evidence| events.push(evidence),
        )
        .await;
        assert!(!result);
        assert_eq!(events, [Evidence::ResponseTimeout]);
    }

    #[tokio::test]
    async fn ws_idle_without_client_request_does_not_trigger_first_response_timeout() {
        let (ws, _peer) = crate::ws::tests::loopback_ws().await;
        let (_client, proxy) = tokio::io::duplex(32);
        let (read, write) = tokio::io::split(proxy);
        let cipher = || new_aes_ctr(&[0; 32], &[0; 16]);
        let cancel = CancellationToken::new();
        let cancel_soon = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(180)).await;
            cancel_soon.cancel();
        });
        let mut events = Vec::new();
        let result = bridge_ws(
            read,
            write,
            ws,
            "idle".into(),
            2,
            false,
            None,
            cipher(),
            cipher(),
            cipher(),
            cipher(),
            cancel,
            Some(Duration::from_millis(60)),
            |evidence| events.push(evidence),
        )
        .await;
        assert!(!result);
        assert!(
            events.is_empty(),
            "idle socket without client request must not record timeout: {events:?}"
        );
    }

    #[tokio::test]
    async fn ws_active_large_upload_extends_first_response_deadline_while_stalled_request_times_out_promptly(
    ) {
        // 1. Active upload streaming chunks over 1.8x probe_timeout must not be
        //    killed by first_response_timeout before Telegram can reply.
        let (ws, mut peer) = crate::ws::tests::loopback_ws().await;
        let (mut client, proxy) = tokio::io::duplex(4096);
        let (read, write) = tokio::io::split(proxy);
        let write = tokio::io::BufWriter::new(write);
        let cipher = || new_aes_ctr(&[0; 32], &[0; 16]);
        let mut events = Vec::new();
        let session = trace::Session::new(2, 1);

        let peer_task = tokio::spawn(async move {
            let mut total = 0usize;
            while total < 4 * 256 {
                let mut hdr = [0u8; 2];
                peer.read_exact(&mut hdr).await.unwrap();
                let mut len = (hdr[1] & 0x7F) as usize;
                if len == 126 {
                    let mut ext = [0u8; 2];
                    peer.read_exact(&mut ext).await.unwrap();
                    len = u16::from_be_bytes(ext) as usize;
                }
                let mut mask = [0u8; 4];
                peer.read_exact(&mut mask).await.unwrap();
                let mut payload = vec![0u8; len];
                peer.read_exact(&mut payload).await.unwrap();
                total += len;
            }
            // Reply with a valid intermediate-framed 36-byte MTProto payload.
            let mut reply = Vec::with_capacity(40);
            reply.extend_from_slice(&36u32.to_le_bytes());
            reply.extend_from_slice(&[0x42u8; 36]);
            let mut peer_enc = cipher();
            peer_enc.xor(&mut reply);
            peer.write_all(&build_frame(OP_BINARY, &reply, false))
                .await
                .unwrap();
            peer.flush().await.unwrap();
        });

        let client_task = tokio::spawn(async move {
            let chunk = [0x11u8; 256];
            for i in 0..4 {
                if i > 0 {
                    tokio::time::sleep(Duration::from_millis(45)).await;
                }
                client.write_all(&chunk).await.unwrap();
                client.flush().await.unwrap();
            }
            let mut ack = [0u8; 40];
            client.read_exact(&mut ack).await.unwrap();
            drop(client);
        });

        let summary = trace::SESSION
            .scope(session, async {
                trace::set_protocol(PROTO_INTERMEDIATE_INT);
                bridge_ws_detailed(
                    read,
                    write,
                    ws,
                    "upload-grace".into(),
                    2,
                    false,
                    None,
                    cipher(),
                    cipher(),
                    cipher(),
                    cipher(),
                    CancellationToken::new(),
                    Some(Duration::from_millis(80)),
                    |evidence| events.push(evidence),
                )
                .await
            })
            .await;
        peer_task.await.unwrap();
        client_task.await.unwrap();
        assert!(
            summary.has_response,
            "active upload spanning >1x probe_timeout must receive response (reason={})",
            summary.close_reason
        );
        assert!(
            events.contains(&Evidence::ProtocolResponse),
            "completed upload reply must record ProtocolResponse: {events:?}"
        );

        // 2. A single small request to a silent peer must still time out at ~1x probe_timeout.
        let (silent_ws, _silent_peer) = crate::ws::tests::loopback_ws().await;
        let (mut client2, proxy2) = tokio::io::duplex(256);
        let (read2, write2) = tokio::io::split(proxy2);
        client2.write_all(b"small-req").await.unwrap();
        let mut events2 = Vec::new();
        let started = Instant::now();
        let summary2 = bridge_ws_detailed(
            read2,
            write2,
            silent_ws,
            "stalled-req".into(),
            2,
            false,
            None,
            cipher(),
            cipher(),
            cipher(),
            cipher(),
            CancellationToken::new(),
            Some(Duration::from_millis(80)),
            |evidence| events2.push(evidence),
        )
        .await;
        let elapsed = started.elapsed();
        assert_eq!(summary2.close_reason, "first_response_timeout");
        assert!(
            elapsed < Duration::from_millis(200),
            "single stalled request must not get 3x upload grace: {elapsed:?}"
        );
        assert_eq!(events2, vec![Evidence::ResponseTimeout]);
        assert!(
            WS_DATA_WRITE_TIMEOUT >= Duration::from_secs(15)
                && WS_WRITE_TIMEOUT < WS_DATA_WRITE_TIMEOUT,
            "data upload write budget must exceed tight relay_init write timeout"
        );
    }

    #[tokio::test]
    async fn ws_terminal_transport_error_delivers_code_and_closes_promptly() {
        let (ws, mut peer) = crate::ws::tests::loopback_ws().await;
        let (mut client, proxy) = tokio::io::duplex(64);
        client.write_all(b"client-request").await.unwrap();
        let (read, write) = tokio::io::split(proxy);
        let cipher = || new_aes_ctr(&[0; 32], &[0; 16]);
        let mut events = Vec::new();
        let session = trace::Session::new(2, 1);

        // Peer sends intermediate-framed MTProto -404 error (encrypted with tg_dec keystream) and keeps socket open.
        let mut frame = Vec::with_capacity(8);
        frame.extend_from_slice(&4u32.to_le_bytes());
        frame.extend_from_slice(&(-404i32).to_le_bytes());
        let mut peer_enc = cipher();
        peer_enc.xor(&mut frame);
        let peer_task = tokio::spawn(async move {
            peer.write_all(&build_frame(OP_BINARY, &frame, false))
                .await
                .unwrap();
            // Deliberately keep peer open past the test deadline.
            tokio::time::sleep(Duration::from_secs(2)).await;
        });

        let started = std::time::Instant::now();
        trace::SESSION
            .scope(session, async {
                trace::set_protocol(PROTO_INTERMEDIATE_INT);
                tokio::time::timeout(
                    Duration::from_millis(250),
                    bridge_ws(
                        read,
                        write,
                        ws,
                        "err-404".into(),
                        2,
                        false,
                        None,
                        cipher(),
                        cipher(),
                        cipher(),
                        cipher(),
                        CancellationToken::new(),
                        Some(Duration::from_millis(65)),
                        |evidence| events.push(evidence),
                    ),
                )
                .await
                .expect("WS relay stayed open after terminal -404 transport error");
            })
            .await;

        assert!(started.elapsed() < Duration::from_millis(250));
        assert_eq!(events, [Evidence::TransportError(-404)]);
        let mut received = Vec::new();
        client.read_to_end(&mut received).await.unwrap();
        let mut client_dec = cipher();
        client_dec.xor(&mut received);
        assert_eq!(received.len(), 8);
        assert_eq!(i32::from_le_bytes(received[4..8].try_into().unwrap()), -404);
        peer_task.abort();
    }

    #[tokio::test]
    async fn ws_transport_error_with_trailing_bytes_never_emits_invalid_envelope() {
        let (ws, mut peer) = crate::ws::tests::loopback_ws().await;
        let (mut client, proxy) = tokio::io::duplex(4096);
        client.write_all(b"media-get-file-req").await.unwrap();
        let (read, write) = tokio::io::split(proxy);
        let cipher = || new_aes_ctr(&[0; 32], &[0; 16]);
        let mut events = Vec::new();
        let session = trace::Session::new(22, 1);

        let mut frame = Vec::with_capacity(12);
        frame.extend_from_slice(&4u32.to_le_bytes());
        frame.extend_from_slice(&(-404i32).to_le_bytes());
        frame.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF]);
        let mut peer_enc = cipher();
        peer_enc.xor(&mut frame);
        let peer_task = tokio::spawn(async move {
            peer.write_all(&build_frame(OP_BINARY, &frame, false))
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_secs(2)).await;
        });

        let summary = trace::SESSION
            .scope(session, async {
                trace::set_protocol(PROTO_PADDED_INTERMEDIATE_INT);
                tokio::time::timeout(
                    Duration::from_millis(250),
                    bridge_ws_detailed(
                        read,
                        write,
                        ws,
                        "err-404-trailing".into(),
                        2,
                        true,
                        None,
                        cipher(),
                        cipher(),
                        cipher(),
                        cipher(),
                        CancellationToken::new(),
                        Some(Duration::from_millis(120)),
                        |evidence| events.push(evidence),
                    ),
                )
                .await
                .expect("WS relay must close immediately after -404")
            })
            .await;

        assert_eq!(summary.close_reason, "transport_error");
        assert_eq!(summary.transport_error_code, Some(-404));
        assert_eq!(events, [Evidence::TransportError(-404)]);
        peer_task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn repeated_upload_writes_cannot_extend_the_hard_response_deadline() {
        let (sent, received) = tokio::sync::watch::channel(false);
        let timeout = Duration::from_secs(10);
        let wait = super::wait_for_first_response_timeout(received, Some(timeout));
        tokio::pin!(wait);
        sent.send(true).unwrap();
        for _ in 0..5 {
            assert!(futures_util::poll!(&mut wait).is_pending());
            tokio::time::advance(Duration::from_secs(6)).await;
            sent.send(true).unwrap();
        }
        // The sender is still live and there is a progress notification pending.
        assert!(futures_util::poll!(&mut wait).is_ready());
    }

    #[tokio::test]
    async fn tcp_upload_in_progress_receives_reply_after_first_response_interval() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (remote, accepted) = tokio::join!(TcpStream::connect(addr), listener.accept());
        let (mut upstream, _) = accepted.unwrap();
        let (mut client, proxy) = tokio::io::duplex(128);
        let (read, write) = tokio::io::split(proxy);
        let write = tokio::io::BufWriter::new(write);
        let cipher = || new_aes_ctr(&[0; 32], &[0; 16]);
        let mut events = Vec::new();
        let relay = trace::SESSION.scope(trace::Session::new(2, 1), async {
            trace::set_protocol(PROTO_INTERMEDIATE_INT);
            bridge_tcp_observed(
                read,
                write,
                remote.unwrap(),
                cipher(),
                cipher(),
                cipher(),
                cipher(),
                CancellationToken::new(),
                Some(Duration::from_secs(10)),
                |evidence| events.push(evidence),
            )
            .await
        });

        let exchange = async {
            for _ in 0..2 {
                client.write_all(b"upload").await?;
                let mut part = [0; 6];
                upstream.read_exact(&mut part).await?;
                assert_eq!(&part, b"upload");
                // Advance only after upstream received each write. Leave the clock
                // running for real loopback I/O so Tokio cannot auto-skip a deadline.
                tokio::time::pause();
                tokio::time::advance(Duration::from_secs(6)).await;
                tokio::time::resume();
            }
            let mut reply = [0x42; 40];
            reply[..4].copy_from_slice(&36u32.to_le_bytes());
            cipher().xor(&mut reply);
            upstream.write_all(&reply).await?;
            upstream.shutdown().await?;
            let mut received = [0; 40];
            client.read_exact(&mut received).await?;
            assert_eq!(received, reply);
            client.shutdown().await
        };
        let (summary, transfer) = tokio::join!(relay, exchange);
        assert_eq!(summary.bytes_down, 40);
        assert!(summary.has_response);
        assert!(
            transfer.is_ok(),
            "upload reply lost: {transfer:?}, evidence={events:?}"
        );
        assert_eq!(events, [Evidence::ProtocolResponse]);
    }

    #[tokio::test]
    async fn tcp_silent_upstream_after_request_records_response_timeout() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 32];
            let _ = socket.read(&mut buf).await;
            tokio::time::sleep(Duration::from_secs(5)).await;
        });
        let remote = TcpStream::connect(addr).await.unwrap();
        let (mut client, proxy) = tokio::io::duplex(64);
        client.write_all(b"client-request").await.unwrap();
        let (read, write) = tokio::io::split(proxy);
        let cipher = || new_aes_ctr(&[0; 32], &[0; 16]);
        let mut events = Vec::new();
        tokio::time::timeout(
            Duration::from_secs(2),
            bridge_tcp_observed(
                read,
                write,
                remote,
                cipher(),
                cipher(),
                cipher(),
                cipher(),
                CancellationToken::new(),
                Some(Duration::from_millis(100)),
                |evidence| events.push(evidence),
            ),
        )
        .await
        .unwrap();
        assert_eq!(events, [Evidence::ResponseTimeout]);
    }

    #[tokio::test]
    async fn tcp_early_upstream_eof_after_request_records_peer_failure() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 32];
            let _ = socket.read(&mut buf).await;
            drop(socket);
        });
        let remote = TcpStream::connect(addr).await.unwrap();
        let (mut client, proxy) = tokio::io::duplex(64);
        client.write_all(b"client-request").await.unwrap();
        let (read, write) = tokio::io::split(proxy);
        let cipher = || new_aes_ctr(&[0; 32], &[0; 16]);
        let mut events = Vec::new();
        tokio::time::timeout(
            Duration::from_secs(2),
            bridge_tcp_observed(
                read,
                write,
                remote,
                cipher(),
                cipher(),
                cipher(),
                cipher(),
                CancellationToken::new(),
                Some(Duration::from_secs(5)),
                |evidence| events.push(evidence),
            ),
        )
        .await
        .unwrap();
        assert_eq!(events, [Evidence::PeerFailure]);
    }

    #[tokio::test]
    async fn tcp_client_write_failure_does_not_record_protocol_response_or_upstream_failure() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 32];
            let _ = socket.read(&mut buf).await;
            // Send a valid intermediate-framed 36-byte payload (len=32 + 32 bytes)
            let mut frame = Vec::with_capacity(36);
            frame.extend_from_slice(&32u32.to_le_bytes());
            frame.extend_from_slice(&[0xAB; 32]);
            let _ = socket.write_all(&frame).await;
            tokio::time::sleep(Duration::from_millis(200)).await;
        });
        let remote = TcpStream::connect(addr).await.unwrap();
        let (mut client, proxy) = tokio::io::duplex(64);
        client.write_all(b"client-request").await.unwrap();
        drop(client); // Client disconnects before receiving response
        let (read, write) = tokio::io::split(proxy);
        let cipher = || new_aes_ctr(&[0; 32], &[0; 16]);
        let mut events = Vec::new();
        let session = trace::Session::new(1, 1);
        trace::SESSION
            .scope(session, async {
                trace::set_protocol(PROTO_INTERMEDIATE_INT);
                tokio::time::timeout(
                    Duration::from_secs(2),
                    bridge_tcp_observed(
                        read,
                        write,
                        remote,
                        cipher(),
                        cipher(),
                        cipher(),
                        cipher(),
                        CancellationToken::new(),
                        Some(Duration::from_secs(2)),
                        |evidence| events.push(evidence),
                    ),
                )
                .await
                .unwrap();
            })
            .await;
        assert!(
            !events.contains(&Evidence::ProtocolResponse)
                && !events.contains(&Evidence::PeerFailure),
            "client write failure must not emit ProtocolResponse or PeerFailure: {events:?}"
        );
    }

    #[tokio::test]
    async fn ws_pool_get_skips_stale_socket_and_returns_healthy_second_socket() {
        let pool = Arc::new(WsPool::new(CancellationToken::new()));
        let (stale_ws, stale_peer) = crate::ws::tests::loopback_ws().await;
        drop(stale_peer); // peer closed -> check_idle fails immediately

        let (closing_ws, mut closing_peer) = crate::ws::tests::loopback_ws().await;
        closing_peer
            .write_all(&build_frame(OP_CLOSE, &1000u16.to_be_bytes(), false))
            .await
            .unwrap();
        closing_peer.flush().await.unwrap();

        let (healthy_ws, mut healthy_peer) = crate::ws::tests::loopback_ws().await;
        let server_task = tokio::spawn(async move {
            // Simulate Telegram kws2: never expect OP_PING; first frame must be OP_BINARY relay_init.
            let mut hdr = [0u8; 2];
            healthy_peer.read_exact(&mut hdr).await.unwrap();
            assert_eq!(
                hdr[0] & 0x0F,
                OP_BINARY,
                "pooled socket must not receive pre-init OP_PING"
            );
            let len = (hdr[1] & 0x7F) as usize;
            let mut mask = [0u8; 4];
            healthy_peer.read_exact(&mut mask).await.unwrap();
            let mut payload = vec![0u8; len];
            healthy_peer.read_exact(&mut payload).await.unwrap();
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= mask[i % 4];
            }
            payload
        });

        let slot = DcSlot { dc: 2, is_media: 1 };
        let state = pool.get_slot(slot).await;
        {
            let mut q = state.queue.lock().await;
            q.push_back(PoolEntry {
                ws: stale_ws,
                created: now_monotonic(),
            });
            q.push_back(PoolEntry {
                ws: closing_ws,
                created: now_monotonic(),
            });
            q.push_back(PoolEntry {
                ws: healthy_ws,
                created: now_monotonic(),
            });
        }

        let got = pool
            .get(2, true, Some("loopback"))
            .await
            .expect("pool checkout must skip stale sockets and return live entry");
        got.send(b"mtproto-init").await.unwrap();
        assert_eq!(server_task.await.unwrap(), b"mtproto-init");
    }

    #[tokio::test]
    async fn adaptive_strict_never_checks_out_plain_socket_from_warm_pool() {
        let pool = Arc::new(WsPool::new(CancellationToken::new()));
        let _mode = crate::config::TestRouteMode::new(RouteMode::Automatic);
        let (ws, _peer) = crate::ws::tests::loopback_ws().await;
        assert!(!ws.secure);
        let state = pool.get_slot(DcSlot { dc: 2, is_media: 1 }).await;
        state.queue.lock().await.push_back(PoolEntry {
            ws,
            created: now_monotonic(),
        });
        let _strict = crate::config::TestRouteMode::new(RouteMode::TlsOnly);
        assert!(pool.get(2, true, Some("loopback")).await.is_none());
        assert!(state.queue.lock().await.is_empty());
    }

    #[tokio::test]
    async fn ws_pool_evict_stale_epoch_removes_old_network_entries_and_keeps_current() {
        let pool = Arc::new(WsPool::new(CancellationToken::new()));
        let (mut old_ws, _old_peer) = crate::ws::tests::loopback_ws().await;
        let current_epoch = trace::network();
        old_ws.network = current_epoch.wrapping_add(8);
        let (cur_ws, _cur_peer) = crate::ws::tests::loopback_ws().await;

        let slot = DcSlot { dc: 4, is_media: 1 };
        let state = pool.get_slot(slot).await;
        {
            let mut q = state.queue.lock().await;
            q.push_back(PoolEntry {
                ws: old_ws,
                created: now_monotonic(),
            });
            q.push_back(PoolEntry {
                ws: cur_ws,
                created: now_monotonic(),
            });
        }

        pool.evict_stale_epoch(current_epoch).await;
        let q = state.queue.lock().await;
        assert_eq!(q.len(), 1);
        assert_eq!(q[0].ws.network, current_epoch);
    }

    #[tokio::test]
    async fn ws_pool_stale_epoch_eviction_does_not_remove_newer_epoch_entries_or_backoff() {
        let pool = Arc::new(WsPool::new(CancellationToken::new()));
        let older_epoch = trace::change_network(1, 5001, true);
        let old_epoch = trace::change_network(1, 5002, true);
        let current_epoch = trace::change_network(2, 5003, true);

        let (mut older_ws, _older_peer) = crate::ws::tests::loopback_ws().await;
        older_ws.network = older_epoch;
        let (mut cur_ws, _cur_peer) = crate::ws::tests::loopback_ws().await;
        cur_ws.network = current_epoch;

        let slot = DcSlot { dc: 2, is_media: 0 };
        let state = pool.get_slot(slot).await;
        {
            let mut q = state.queue.lock().await;
            q.push_back(PoolEntry {
                ws: older_ws,
                created: now_monotonic(),
            });
            q.push_back(PoolEntry {
                ws: cur_ws,
                created: now_monotonic(),
            });
        }
        {
            let mut failures = pool.refill_failures.lock().await;
            failures.insert((older_epoch, slot), (1, now_monotonic() + 10.0));
            failures.insert((current_epoch, slot), (2, now_monotonic() + 20.0));
        }

        // A delayed sweep from `old_epoch` must not delete `current_epoch` sockets or backoff.
        pool.evict_stale_epoch(old_epoch).await;

        let q = state.queue.lock().await;
        assert_eq!(q.len(), 1, "stale epoch sweep must keep newer epoch socket");
        assert_eq!(q[0].ws.network, current_epoch);
        drop(q);

        let failures = pool.refill_failures.lock().await;
        assert!(
            failures.contains_key(&(current_epoch, slot)),
            "stale epoch sweep must keep newer epoch backoff"
        );
        assert!(
            !failures.contains_key(&(older_epoch, slot)),
            "stale epoch sweep may still clean strictly older epoch entries"
        );
    }

    #[tokio::test]
    async fn ws_pool_concurrent_evict_under_handover_preserves_new_epoch() {
        let pool = Arc::new(WsPool::new(CancellationToken::new()));
        let epoch_n = trace::change_network(1, 6001, true);
        let slot = DcSlot { dc: 4, is_media: 0 };
        let state = pool.get_slot(slot).await;

        // Hold queue lock while spawning an eviction task for epoch_n.
        let lock_guard = state.queue.lock().await;
        let pool_for_evict = pool.clone();
        let evict_task = tokio::spawn(async move {
            pool_for_evict.evict_stale_epoch(epoch_n).await;
        });
        // Yield so evict_task reaches the queue lock wait.
        tokio::task::yield_now().await;

        // Network advances to epoch N+1 and a fresh socket is queued before releasing lock.
        let epoch_n_plus_1 = trace::change_network(2, 6002, true);
        let (mut new_ws, _new_peer) = crate::ws::tests::loopback_ws().await;
        new_ws.network = epoch_n_plus_1;
        let mut q = lock_guard;
        q.push_back(PoolEntry {
            ws: new_ws,
            created: now_monotonic(),
        });
        drop(q);

        evict_task.await.unwrap();
        let q = state.queue.lock().await;
        assert_eq!(
            q.len(),
            1,
            "epoch N sweep waiting on lock must not delete epoch N+1 socket"
        );
        assert_eq!(q[0].ws.network, epoch_n_plus_1);
    }

    #[tokio::test]
    async fn ws_pool_get_evicts_closed_peers_promptly_and_returns_live_silent_peer() {
        let pool = Arc::new(WsPool::new(CancellationToken::new()));
        let current_epoch = trace::network();
        let (mut ws1, peer1) = crate::ws::tests::loopback_ws().await;
        let (mut ws2, peer2) = crate::ws::tests::loopback_ws().await;
        let (mut ws3, mut peer3) = crate::ws::tests::loopback_ws().await;
        ws1.network = current_epoch;
        ws2.network = current_epoch;
        ws3.network = current_epoch;
        drop(peer1);
        drop(peer2);
        peer3
            .write_all(&build_frame(OP_CLOSE, &1000u16.to_be_bytes(), false))
            .await
            .unwrap();
        peer3.flush().await.unwrap();

        let slot = DcSlot { dc: 2, is_media: 1 };
        let state = pool.get_slot(slot).await;
        {
            let mut q = state.queue.lock().await;
            q.push_back(PoolEntry {
                ws: ws1,
                created: now_monotonic(),
            });
            q.push_back(PoolEntry {
                ws: ws2,
                created: now_monotonic(),
            });
            q.push_back(PoolEntry {
                ws: ws3,
                created: now_monotonic(),
            });
        }

        let started = std::time::Instant::now();
        let got = pool.get(2, true, Some("loopback")).await;
        let elapsed = started.elapsed();
        assert!(got.is_none(), "closed and OP_CLOSE peers must return miss");
        assert!(
            elapsed <= Duration::from_millis(250),
            "WsPool::get must evict dead entries promptly without PING RTT stalls: {elapsed:?}"
        );

        let (mut live_ws, _live_peer) = crate::ws::tests::loopback_ws().await;
        live_ws.network = current_epoch;
        {
            let mut q = state.queue.lock().await;
            q.push_back(PoolEntry {
                ws: live_ws,
                created: now_monotonic(),
            });
        }
        let started = std::time::Instant::now();
        let hit = pool.get(2, true, Some("loopback")).await;
        assert!(
            hit.is_some(),
            "healthy silent peer waiting for relay_init must hit pool"
        );
        assert!(
            started.elapsed() <= Duration::from_millis(250),
            "healthy pool hit must complete promptly: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn ten_consecutive_network_transitions_keep_ws80_strictly_cellular_and_generations_distinct() {
        static NETWORK_TEST_LOCK: parking_lot::Mutex<()> = parking_lot::const_mutex(());
        let _guard = NETWORK_TEST_LOCK.lock();
        let prev_plain = crate::config::CFPROXY_PLAIN_WS80.swap(true, Ordering::Relaxed);
        let prev_cf = crate::config::CFPROXY_ENABLED.swap(true, Ordering::Relaxed);
        let prev_domains = crate::balancer::BALANCER.read().get_domains_for_dc(2);
        crate::balancer::BALANCER
            .write()
            .update_domains_list(&["cf.example".into()]);

        let transitions: &[(u8, trace::NetworkKind, bool)] = &[
            (1, trace::NetworkKind::Wifi, true),      // 1: Wi-Fi -> TLS/443
            (1, trace::NetworkKind::Wifi, true),      // 2: repeated Wi-Fi -> TLS/443
            (2, trace::NetworkKind::Cellular, false), // 3: Cellular -> WS/80 (opted in)
            (2, trace::NetworkKind::Cellular, false), // 4: repeated Cellular -> WS/80
            (0, trace::NetworkKind::Unknown, true),   // 5: Unknown -> TLS/443
            (1, trace::NetworkKind::Wifi, true),      // 6: Wi-Fi -> TLS/443
            (2, trace::NetworkKind::Cellular, false), // 7: Cellular -> WS/80
            (1, trace::NetworkKind::Wifi, true),      // 8: Wi-Fi -> TLS/443
            (3, trace::NetworkKind::Ethernet, true),  // 9: Ethernet -> TLS/443
            (2, trace::NetworkKind::Cellular, false), // 10: Cellular -> WS/80
        ];

        let mut prev_gen = trace::NetworkKind::generation(trace::network());
        for (idx, &(raw_kind, expected_kind, expected_cf_secure)) in transitions.iter().enumerate()
        {
            let epoch = trace::change_network(raw_kind, (idx as u64) + 100, true);
            let gen = trace::NetworkKind::generation(epoch);
            assert!(
                gen > prev_gen,
                "generation must strictly increase on transition {idx}"
            );
            prev_gen = gen;
            assert_eq!(trace::NetworkKind::from_epoch(epoch), expected_kind);

            let scope = Scope {
                epoch,
                dc: DcKey::new(2, false, false),
            };
            let candidates = route_candidates(scope);
            let direct = candidates
                .iter()
                .filter(|c| c.kind == Route::DirectWss)
                .collect::<Vec<_>>();
            assert!(
                direct.iter().all(|c| c.secure),
                "DirectWss must always stay TLS/443"
            );
            let cf = candidates
                .iter()
                .filter(|c| c.kind == Route::CfWss)
                .collect::<Vec<_>>();
            assert!(!cf.is_empty(), "expected CF candidates");
            assert!(
                cf.iter().all(|c| c.secure == expected_cf_secure),
                "transition {idx} ({expected_kind:?}) expected cf_secure={expected_cf_secure}"
            );
        }

        // With WS/80 consent disabled, cellular must also stay TLS/443.
        crate::config::CFPROXY_PLAIN_WS80.store(false, Ordering::Relaxed);
        let cell_epoch = trace::change_network(2, 999, true);
        let cell_candidates = route_candidates(Scope {
            epoch: cell_epoch,
            dc: DcKey::new(2, false, false),
        });
        assert!(cell_candidates
            .iter()
            .filter(|c| c.kind == Route::CfWss)
            .all(|c| c.secure));

        crate::balancer::BALANCER
            .write()
            .update_domains_list(&prev_domains);
        crate::config::CFPROXY_PLAIN_WS80.store(prev_plain, Ordering::Relaxed);
        crate::config::CFPROXY_ENABLED.store(prev_cf, Ordering::Relaxed);
    }

    #[test]
    fn wifi_ws80_opt_in_and_abcd_transport_matrix() {
        static MATRIX_LOCK: parking_lot::Mutex<()> = parking_lot::const_mutex(());
        let _guard = MATRIX_LOCK.lock();

        let prev_cell = crate::config::CFPROXY_PLAIN_WS80.swap(false, Ordering::Relaxed);
        let prev_wifi = crate::config::CF_WS80_WIFI.swap(false, Ordering::Relaxed);
        let prev_h2 = crate::cf_h2::CF_H2_MEDIA_ENABLED.swap(false, Ordering::Relaxed);
        let prev_cf = crate::config::CFPROXY_ENABLED.swap(true, Ordering::Relaxed);
        let prev_domains = crate::balancer::BALANCER.read().get_domains_for_dc(2);
        let prev_workers = crate::config::CF_WORKER_DOMAINS.read().clone();
        crate::balancer::BALANCER
            .write()
            .update_domains_list(&["cf.example".into()]);
        *crate::config::CF_WORKER_DOMAINS.write() = vec!["worker-a.example".into()];

        let wifi_epoch = trace::change_network(1, 5001, true);
        let lte_epoch = trace::change_network(2, 5002, true);
        let wifi_epoch_2 = trace::change_network(1, 5003, true);
        assert_ne!(wifi_epoch, lte_epoch);
        assert_ne!(wifi_epoch, wifi_epoch_2);

        // Mode A: H2 OFF, Wi-Fi WS/80 OFF -> baseline TLS/443 everywhere on Wi-Fi
        assert!(!crate::cf_h2::h2_media_enabled());
        for (dc, media) in [(1, false), (2, false), (2, true)] {
            let cands = route_candidates(Scope {
                epoch: wifi_epoch,
                dc: DcKey::new(dc, media, false),
            });
            assert!(cands
                .iter()
                .filter(|c| c.kind == Route::DirectWss)
                .all(|c| c.secure));
            assert!(cands
                .iter()
                .filter(|c| c.kind == Route::CfWss)
                .all(|c| c.secure));
            assert!(cands
                .iter()
                .filter(|c| c.kind == Route::WorkerWss)
                .all(|c| c.secure));
        }

        // Mode B: H2 ON, Wi-Fi WS/80 OFF -> H2 enabled for media, WS/80 still OFF on Wi-Fi
        crate::cf_h2::set_h2_media_enabled(true);
        assert!(crate::cf_h2::h2_media_enabled());
        let cands_b = route_candidates(Scope {
            epoch: wifi_epoch,
            dc: DcKey::new(2, true, false),
        });
        assert!(cands_b
            .iter()
            .filter(|c| c.kind == Route::CfWss)
            .all(|c| c.secure));
        assert!(cands_b
            .iter()
            .filter(|c| c.kind == Route::WorkerWss)
            .all(|c| c.secure));

        // Mode C: H2 OFF, Wi-Fi WS/80 ON -> CF & Worker get TLS/443 + WS/80 fallback on Wi-Fi,
        // DirectWss stays strictly TLS/443, LTE stays strictly TLS/443 when cellular WS/80 is OFF.
        crate::cf_h2::set_h2_media_enabled(false);
        crate::config::CF_WS80_WIFI.store(true, Ordering::Relaxed);
        assert!(!crate::cf_h2::h2_media_enabled());
        for (dc, media) in [(1, false), (2, false), (2, true)] {
            let cands = route_candidates(Scope {
                epoch: wifi_epoch,
                dc: DcKey::new(dc, media, false),
            });
            assert!(
                cands
                    .iter()
                    .filter(|c| c.kind == Route::DirectWss)
                    .all(|c| c.secure),
                "DirectWss must stay TLS/443"
            );
            let cf: Vec<_> = cands.iter().filter(|c| c.kind == Route::CfWss).collect();
            assert!(
                cf.iter().any(|c| c.secure) && cf.iter().any(|c| !c.secure),
                "Wi-Fi CF must offer TLS/443 + WS/80 fallback"
            );
            let workers: Vec<_> = cands
                .iter()
                .filter(|c| c.kind == Route::WorkerWss)
                .collect();
            assert!(
                workers.iter().any(|c| c.secure) && workers.iter().any(|c| !c.secure),
                "Wi-Fi Worker must offer TLS/443 + WS/80 fallback"
            );
        }
        // LTE with cellular WS/80 OFF must NOT inherit Wi-Fi WS/80
        let cands_lte_off = route_candidates(Scope {
            epoch: lte_epoch,
            dc: DcKey::new(2, false, false),
        });
        assert!(cands_lte_off
            .iter()
            .filter(|c| c.kind == Route::CfWss)
            .all(|c| c.secure));

        // Mode D: H2 ON, Wi-Fi WS/80 ON -> both enabled independently, H2 still requires TLS/443 + ALPN h2
        crate::cf_h2::set_h2_media_enabled(true);
        assert!(crate::cf_h2::h2_media_enabled());
        assert_eq!(
            crate::cf_h2::verifying_h2_tls_config().alpn_protocols,
            vec![b"h2".to_vec()]
        );
        let cands_d = route_candidates(Scope {
            epoch: wifi_epoch_2,
            dc: DcKey::new(2, true, false),
        });
        assert!(cands_d
            .iter()
            .filter(|c| c.kind == Route::DirectWss)
            .all(|c| c.secure));
        assert!(cands_d
            .iter()
            .filter(|c| c.kind == Route::CfWss)
            .any(|c| !c.secure));

        // Disabling Wi-Fi WS/80 returns new sessions immediately to strict TLS/443.
        crate::config::CF_WS80_WIFI.store(false, Ordering::Relaxed);
        let cands_after_off = route_candidates(Scope {
            epoch: wifi_epoch_2,
            dc: DcKey::new(2, false, false),
        });
        assert!(cands_after_off
            .iter()
            .filter(|c| c.kind == Route::CfWss)
            .all(|c| c.secure));
        assert!(cands_after_off
            .iter()
            .filter(|c| c.kind == Route::WorkerWss)
            .all(|c| c.secure));

        // Restore global state
        crate::balancer::BALANCER
            .write()
            .update_domains_list(&prev_domains);
        *crate::config::CF_WORKER_DOMAINS.write() = prev_workers;
        crate::config::CFPROXY_PLAIN_WS80.store(prev_cell, Ordering::Relaxed);
        crate::config::CF_WS80_WIFI.store(prev_wifi, Ordering::Relaxed);
        crate::cf_h2::CF_H2_MEDIA_ENABLED.store(prev_h2, Ordering::Relaxed);
        crate::config::CFPROXY_ENABLED.store(prev_cf, Ordering::Relaxed);
    }

    #[test]
    fn wifi_worker_limit_keeps_recovered_host_and_allows_background_rotation() {
        let mut plan = vec![];
        for secure in [true, false] {
            for name in ["a.example", "b.example", "c.example"] {
                plan.push(Candidate::new(
                    Route::WorkerWss,
                    name.into(),
                    "192.0.2.1".into(),
                    secure,
                ));
            }
        }
        // A confirmed third Worker was promoted by routing before the limit.
        plan[..3].rotate_right(1);
        let background = limit_workers(&mut plan).unwrap();
        assert_eq!(background.len(), 6);
        assert_eq!(plan.len(), 2 * CF_ATTEMPTS_PER_SESSION);
        assert_eq!(plan[0].host, "c.example");
        assert_eq!(plan.iter().filter(|c| c.host == "c.example").count(), 2);
        assert!(!plan.iter().any(|c| c.host == "b.example"));
    }

    #[tokio::test(start_paused = true)]
    async fn adaptive_search_reserves_plain_and_tcp_time_and_stops_at_total_deadline() {
        let _mode = TestRouteMode::new(RouteMode::Automatic);
        let search = RouteSearch::new();
        let tls = Candidate::new(Route::CfWss, "kws2.test".into(), "test".into(), true);
        let plain = Candidate {
            secure: false,
            ..tls.clone()
        };
        let tcp = Candidate {
            kind: Route::Tcp,
            ..plain.clone()
        };
        let wait = |budget| limited_dial::<_, ()>(budget, std::future::pending());
        let start = tokio::time::Instant::now();
        assert!(matches!(
            wait(search.allowance(&tls, std::slice::from_ref(&plain))).await,
            Err(WsError::Timeout)
        ));
        assert_eq!(
            search.allowance(&tls, std::slice::from_ref(&plain)),
            Some(Duration::ZERO)
        );
        assert!(matches!(
            wait(search.allowance(&plain, std::slice::from_ref(&tcp))).await,
            Err(WsError::Timeout)
        ));
        assert!(matches!(
            wait(search.allowance(&tcp, &[])).await,
            Err(WsError::Timeout)
        ));
        assert!(search.expired());
        assert!(start.elapsed() <= SEARCH_BUDGET + Duration::from_millis(5));
    }

    #[tokio::test]
    async fn adaptive_strict_blocks_every_plain_route_even_with_conflicting_legacy_settings() {
        let _mode = TestRouteMode::new(RouteMode::TlsOnly);
        struct Restore(bool, bool, bool, bool, bool, Vec<String>);
        impl Drop for Restore {
            fn drop(&mut self) {
                DISABLE_SECURE.store(self.0, Ordering::Relaxed);
                CFPROXY_PLAIN_WS80.store(self.1, Ordering::Relaxed);
                CF_WS80_WIFI.store(self.2, Ordering::Relaxed);
                TCP_FALLBACK_ENABLED.store(self.3, Ordering::Relaxed);
                CFPROXY_ENABLED.store(self.4, Ordering::Relaxed);
                *CF_WORKER_DOMAINS.write() = std::mem::take(&mut self.5);
            }
        }
        let _restore = Restore(
            DISABLE_SECURE.swap(true, Ordering::Relaxed),
            CFPROXY_PLAIN_WS80.swap(true, Ordering::Relaxed),
            CF_WS80_WIFI.swap(true, Ordering::Relaxed),
            TCP_FALLBACK_ENABLED.swap(true, Ordering::Relaxed),
            CFPROXY_ENABLED.swap(true, Ordering::Relaxed),
            std::mem::replace(
                &mut *CF_WORKER_DOMAINS.write(),
                vec!["worker.example".into()],
            ),
        );
        for epoch in [9, 18, 24, 35] {
            for (dc, media, test) in [
                (1, false, false),
                (2, true, false),
                (203, true, false),
                (6, true, false),
                (2, true, true),
            ] {
                let scope = Scope {
                    epoch,
                    dc: DcKey::new(dc, media, test),
                };
                let plan = route_candidates(scope);
                assert!(plan.iter().all(|c| c.secure && c.kind != Route::Tcp));
                assert!(!offers_ws_reserve(epoch));
                assert_eq!(
                    compatible_h2(scope, PROTO_PADDED_INTERMEDIATE_INT),
                    media && !test && dc != 6
                );
                assert!(!compatible_h2(scope, 0));
            }
        }
        assert!(matches!(
            connect_tcp_candidate("127.0.0.1").await,
            Err(WsError::Canceled)
        ));
        assert!(matches!(
            ws_connect_full_opts("127.0.0.1", "test.invalid", WS_PATH, 1., None, Some(false)).await,
            Err(WsError::Canceled)
        ));
        crate::SetRouteMode(1);
        for epoch in [9, 18] {
            let plan = route_candidates(Scope {
                epoch,
                dc: DcKey::new(2, false, false),
            });
            assert!(plan.iter().any(|c| c.kind == Route::WorkerWss && !c.secure));
            assert!(plan.iter().any(|c| c.kind == Route::WorkerWss && c.secure));
            assert!(plan
                .iter()
                .filter(|c| c.kind == Route::DirectWss)
                .all(|c| c.secure));
            let first_plain = plan.iter().position(|c| !c.secure).unwrap();
            assert!(plan[first_plain..].iter().all(|c| !c.secure));
        }
        crate::SetRouteMode(99);
        assert_eq!(route_mode(), RouteMode::TlsOnly);
    }

    #[tokio::test]
    async fn adaptive_stall_only_times_out_an_incomplete_reply_not_an_idle_connection() {
        let _mode = TestRouteMode::new(RouteMode::Automatic);
        let (ws, mut peer) = crate::ws::tests::loopback_ws().await;
        let (mut client, proxy) = tokio::io::duplex(8192);
        let (r, w) = tokio::io::split(proxy);
        client.write_all(&[1; 16]).await.unwrap();
        let cipher = || new_aes_ctr(&[0; 32], &[0; 16]);
        let relay = tokio::spawn(
            trace::SESSION.scope(trace::Session::new(77, 1), async move {
                trace::set_protocol(PROTO_INTERMEDIATE_INT);
                let mut events = vec![];
                let end = bridge_ws_detailed(
                    r,
                    w,
                    ws,
                    "adaptive".into(),
                    2,
                    true,
                    None,
                    cipher(),
                    cipher(),
                    cipher(),
                    cipher(),
                    CancellationToken::new(),
                    Some(Duration::from_secs(1)),
                    |event| events.push(event),
                )
                .await;
                (end, events)
            }),
        );
        let mut upstream = [0; 22];
        peer.read_exact(&mut upstream).await.unwrap();
        let mut enc = cipher();
        let mut part = vec![0x44; 36];
        part[..4].copy_from_slice(&32u32.to_le_bytes());
        for len in [36, 20] {
            let mut data = part[..len].to_vec();
            enc.xor(&mut data);
            peer.write_all(&build_frame(OP_BINARY, &data, false))
                .await
                .unwrap();
            client.read_exact(&mut data).await.unwrap();
            tokio::time::pause();
            tokio::time::advance(PARTIAL_REPLY_TIMEOUT + Duration::from_secs(1)).await;
            tokio::time::resume();
            tokio::task::yield_now().await;
            if len == 36 {
                assert!(!relay.is_finished());
            }
        }
        let (summary, events) = tokio::time::timeout(Duration::from_secs(1), relay)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(summary.close_reason, "partial_reply_timeout");
        assert!(events.contains(&Evidence::ProtocolResponse));
        assert_eq!(events.last(), Some(&Evidence::ResponseTimeout));
    }

    #[tokio::test]
    async fn wifi_ws80_long_relay_rechecks_on_complete_frames_only() {
        struct Restore(bool);
        impl Drop for Restore {
            fn drop(&mut self) {
                CF_WS80_WIFI.store(self.0, Ordering::Relaxed);
            }
        }
        let _restore = Restore(CF_WS80_WIFI.swap(true, Ordering::Relaxed));
        trace::change_network(1, 7704, true);
        let (ws, mut peer) = crate::ws::tests::loopback_ws().await;
        let (mut client, proxy) = tokio::io::duplex(2048);
        client.write_all(b"client-req-bytes").await.unwrap();
        let (read, write) = tokio::io::split(proxy);
        let cipher = || new_aes_ctr(&[0; 32], &[0; 16]);
        let peer_task = tokio::spawn(async move {
            let mut request = [0; 22];
            peer.read_exact(&mut request).await.unwrap();
            let mut cipher = cipher();
            let mut frame = [0x55; 32];
            frame[..4].copy_from_slice(&28u32.to_le_bytes());
            // The first complete response arms recovery, the next is early.
            // After 121s only the final byte completes the third envelope.
            for (seconds, bytes) in [
                (0, &frame[..]),
                (60, &frame[..]),
                (61, &frame[..31]),
                (0, &frame[31..]),
            ] {
                tokio::time::pause();
                tokio::time::advance(Duration::from_secs(seconds)).await;
                tokio::time::resume();
                let mut payload = bytes.to_vec();
                cipher.xor(&mut payload);
                peer.write_all(&build_frame(OP_BINARY, &payload, false))
                    .await
                    .unwrap();
                client.read_exact(&mut payload).await.unwrap();
            }
            peer.write_all(&build_frame(OP_CLOSE, &[], false))
                .await
                .unwrap();
        });
        let mut events = Vec::new();
        trace::SESSION
            .scope(trace::Session::new(301, 3), async {
                trace::set_protocol(PROTO_INTERMEDIATE_INT);
                bridge_ws_detailed(
                    read,
                    write,
                    ws,
                    "wifi-relay".into(),
                    2,
                    false,
                    None,
                    cipher(),
                    cipher(),
                    cipher(),
                    cipher(),
                    CancellationToken::new(),
                    Some(Duration::from_secs(2)),
                    |ev| events.push(ev),
                )
                .await
            })
            .await;
        peer_task.await.unwrap();
        assert_eq!(
            events,
            vec![Evidence::ProtocolResponse, Evidence::ProtocolResponse]
        );
    }

    #[tokio::test]
    async fn wifi_tls_recovery_uses_cf_res_pq_and_cancels_stalled_work_on_handover() {
        verify_tls_recovery(1).await;
    }

    #[tokio::test]
    async fn adaptive_wifi_and_lte_recover_tls_and_cancel_stalled_probes() {
        let _mode = TestRouteMode::new(RouteMode::Automatic);
        for net in [1, 2] {
            verify_tls_recovery(net).await;
        }
    }

    async fn verify_tls_recovery(net: u8) {
        let _lock = LOOPBACK_TEST_LOCK.lock().await;
        let epoch = trace::change_network(net, 7702, true);
        let scope = Scope {
            epoch,
            dc: DcKey::new(2, false, false),
        };
        let direct = Candidate::new(
            Route::DirectWss,
            "kws2.web.telegram.org".into(),
            "127.0.0.1".into(),
            true,
        );
        let cf = Candidate::new(
            Route::CfWss,
            "kws2.edge.example".into(),
            "edge.example".into(),
            true,
        );
        let plain = Candidate {
            secure: false,
            ..cf.clone()
        };
        let plan = [direct.clone(), cf.clone(), plain.clone()];
        let cert =
            rcgen::generate_simple_self_signed(vec![cf.target.clone(), cf.host.clone()]).unwrap();
        let key = rustls_pki_types::PrivateKeyDer::try_from(cert.key_pair.serialize_der()).unwrap();
        let server = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(vec![cert.cert.der().clone()], key)
            .unwrap();
        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert.cert.der().clone()).unwrap();
        let client = rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        struct Restore(bool, Option<(u16, Arc<rustls::ClientConfig>)>);
        impl Drop for Restore {
            fn drop(&mut self) {
                CF_WS80_WIFI.store(self.0, Ordering::Relaxed);
                *LOOPBACK_FIXTURE.lock() = self.1.take();
            }
        }
        let _restore = Restore(
            CF_WS80_WIFI.swap(true, Ordering::Relaxed),
            LOOPBACK_FIXTURE.lock().replace((port, Arc::new(client))),
        );
        crate::cfproxy::seed_dns_cache_for_test(epoch, &cf.host, "127.0.0.1");

        let server_task = tokio::spawn(async move {
            // The first TLS target, Direct, still closes on ClientHello.
            let (mut failed, _) = listener.accept().await.unwrap();
            assert_eq!(failed.read_u8().await.unwrap(), 0x16);
            drop(failed);

            // Only the second TLS target accepts Upgrade and returns a matching resPQ.
            let (tcp, _) = listener.accept().await.unwrap();
            let mut tls = tokio_rustls::TlsAcceptor::from(Arc::new(server))
                .accept(tcp)
                .await
                .unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                assert!(request.len() < 4096);
                request.push(tls.read_u8().await.unwrap());
            }
            let request = String::from_utf8(request).unwrap();
            let key = request
                .lines()
                .find_map(|s| s.strip_prefix("Sec-WebSocket-Key: "))
                .unwrap();
            let accept = expected_ws_accept(key);
            tls.write_all(format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\nSec-WebSocket-Protocol: binary\r\n\r\n"
            ).as_bytes()).await.unwrap();
            tls.flush().await.unwrap();
            let mut frame = [0; 6 + 64 + 44];
            tls.read_exact(&mut frame).await.unwrap();
            assert_eq!(&frame[..2], &[0x82, 0x80 | 108]);
            let (head, data) = frame.split_at_mut(6);
            xor_mask_in_place(data, &head[2..]);
            let mut reversed = data[8..56].to_vec();
            reversed.reverse();
            new_aes_ctr(&data[8..40], &data[40..56]).xor(data);
            let mut reply = build_valid_res_pq_frame(data[92..108].try_into().unwrap());
            new_aes_ctr(&reversed[..32], &reversed[32..]).xor(&mut reply);
            tls.write_all(&build_frame(OP_BINARY, &reply, false))
                .await
                .unwrap();
            tls.flush().await.unwrap();
            listener
        });

        let cancel = CancellationToken::new();
        let pools = Arc::new(ProxyPools::new(cancel.clone()));
        let mut active = RouteUse::start(&pools.routes, scope, &plain).unwrap();
        active.observe(Evidence::ProtocolResponse, None);
        RouteUse::start(&pools.routes, scope, &direct)
            .unwrap()
            .observe_connect_failure(FailureClass::Timeout, true);
        let start = Instant::now();
        for (tick, expected) in [(0, &direct), (120, &cf)] {
            let at = start + Duration::from_secs(tick);
            let candidate = pools
                .routes
                .lock()
                .take_tls_probe_candidate(scope, &plan, at)
                .unwrap();
            assert_eq!(&candidate, expected);
            run_background_tls_probe(pools.clone(), scope, candidate, WS_PATH, cancel.clone())
                .await;
        }
        let listener = tokio::time::timeout(Duration::from_secs(2), server_task)
            .await
            .unwrap()
            .unwrap();
        active.observe(Evidence::Sustained, None);
        let mut next = plan;
        pools
            .routes
            .lock()
            .order(scope, &mut next, Instant::now(), true);
        assert_eq!(next[0], cf);

        let pending = tokio::spawn(run_background_tls_probe(
            pools.clone(),
            scope,
            cf,
            WS_PATH,
            cancel,
        ));
        tokio::time::timeout(Duration::from_secs(2), async {
            let (mut tcp, _) = listener.accept().await.unwrap();
            assert_eq!(tcp.read_u8().await.unwrap(), 0x16);
            let new_epoch = trace::change_network(3 - net, 7703, true);
            pending.await.unwrap();
            let mut tail = Vec::new();
            if let Err(e) = tcp.read_to_end(&mut tail).await {
                assert_eq!(e.kind(), std::io::ErrorKind::ConnectionReset);
            }
            let routes = pools.routes.lock();
            assert_eq!(
                routes.diagnostics(epoch, Instant::now())["cloudflare"]["inFlight"],
                0
            );
            assert_eq!(
                routes.diagnostics(new_epoch, Instant::now())["workingRoutes"],
                0
            );
        })
        .await
        .expect("handover must drop a stalled TLS socket and its permit");
    }

    #[tokio::test]
    async fn wifi_ws80_cold_tls_timeout_then_warm_priority_returns_full_res_pq() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let prev_wifi = crate::config::CF_WS80_WIFI.swap(true, Ordering::Relaxed);
        let wifi_epoch = trace::change_network(1, 7701, true);
        let scope = Scope {
            epoch: wifi_epoch,
            dc: DcKey::new(2, false, false),
        };

        // Stub 1: stalling TLS/443 listener (simulates TLS timeout on Wi-Fi).
        let tls_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tls_addr = tls_listener.local_addr().unwrap();
        let tls_attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let tls_attempts_srv = tls_attempts.clone();
        let tls_task = tokio::spawn(async move {
            loop {
                let Ok((_sock, _)) = tls_listener.accept().await else {
                    break;
                };
                tls_attempts_srv.fetch_add(1, Ordering::Relaxed);
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        });

        // Stub 2: plain WS/80 listener that upgrades HTTP 101 and answers MTProto req_pq_multi
        // with a full valid Intermediate resPQ frame.
        let ws80_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ws80_addr = ws80_listener.local_addr().unwrap();
        let ws80_task = tokio::spawn(async move {
            for _ in 0..2 {
                let Ok((mut stream, _)) = ws80_listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut req_buf = vec![0u8; 2048];
                    let n = stream.read(&mut req_buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    let req_str = String::from_utf8_lossy(&req_buf[..n]);
                    let key = req_str
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("Sec-WebSocket-Key")
                                .then(|| v.trim().to_string())
                        })
                        .unwrap_or_default();
                    let accept = crate::ws::expected_ws_accept(&key);
                    let resp = format!(
                        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
                    );
                    if stream.write_all(resp.as_bytes()).await.is_err() {
                        return;
                    }
                    // Read masked client binary WS frame containing 64-byte obfuscated2 init + 44-byte req_pq_multi.
                    let mut hdr = [0u8; 2];
                    if stream.read_exact(&mut hdr).await.is_err() {
                        return;
                    }
                    let masked = (hdr[1] & 0x80) != 0;
                    let len7 = (hdr[1] & 0x7f) as usize;
                    let payload_len = if len7 == 126 {
                        let mut b = [0u8; 2];
                        if stream.read_exact(&mut b).await.is_err() {
                            return;
                        }
                        u16::from_be_bytes(b) as usize
                    } else {
                        len7
                    };
                    let mut mask = [0u8; 4];
                    if masked && stream.read_exact(&mut mask).await.is_err() {
                        return;
                    }
                    let mut payload = vec![0u8; payload_len];
                    if stream.read_exact(&mut payload).await.is_err() {
                        return;
                    }
                    if masked {
                        for (i, b) in payload.iter_mut().enumerate() {
                            *b ^= mask[i % 4];
                        }
                    }
                    if payload.len() < 64 + 44 {
                        return;
                    }
                    let init = &payload[..64];
                    let mut dec = new_aes_ctr(&init[8..40], &init[40..56]);
                    let mut skip = [0u8; 64];
                    dec.xor(&mut skip);
                    let mut req_plain = payload[64..].to_vec();
                    dec.xor(&mut req_plain);
                    let mut nonce = [0u8; 16];
                    nonce.copy_from_slice(&req_plain[28..44]);

                    let mut rev = [0u8; 48];
                    for i in 0..48 {
                        rev[i] = init[8 + 47 - i];
                    }
                    let mut enc = new_aes_ctr(&rev[..32], &rev[32..]);
                    let mut reply = build_valid_res_pq_frame(&nonce);
                    enc.xor(&mut reply);

                    // Write unmasked server binary WS frame.
                    let mut frame = Vec::with_capacity(4 + reply.len());
                    frame.push(0x82);
                    if reply.len() < 126 {
                        frame.push(reply.len() as u8);
                    } else {
                        frame.push(126);
                        frame.extend_from_slice(&(reply.len() as u16).to_be_bytes());
                    }
                    frame.extend_from_slice(&reply);
                    let _ = stream.write_all(&frame).await;
                });
            }
        });

        let routes = parking_lot::Mutex::new(crate::routing::Manager::default());
        let tls_cand = Candidate::new(
            Route::CfWss,
            "kws2.test.example".into(),
            "test.example".into(),
            true,
        );
        let ws80_cand = Candidate::new(
            Route::CfWss,
            "kws2.test.example".into(),
            "test.example".into(),
            false,
        );

        async fn run_one_session(
            routes: &parking_lot::Mutex<crate::routing::Manager>,
            scope: Scope,
            base_candidates: &[Candidate],
            tls_addr: std::net::SocketAddr,
            ws80_addr: std::net::SocketAddr,
        ) -> (bool, Duration) {
            let started = Instant::now();
            let mut candidates = base_candidates.to_vec();
            routes
                .lock()
                .order(scope, &mut candidates, Instant::now(), true);

            for cand in &candidates {
                let mut ru = match RouteUse::start(routes, scope, cand) {
                    Ok(ru) => ru,
                    Err(_) => continue,
                };
                if cand.secure {
                    // Simulate TLS handshake timeout (250ms in deterministic unit test).
                    let _ = tokio::time::timeout(Duration::from_millis(250), async {
                        if let Ok(mut s) = TcpStream::connect(tls_addr).await {
                            let mut b = [0u8; 1];
                            let _ = s.read(&mut b).await;
                        }
                    })
                    .await;
                    ru.observe_connect_failure(crate::routing::FailureClass::Timeout, true);
                    continue;
                } else {
                    let ws =
                        crate::ws::tests::connect_plain_loopback(ws80_addr, &cand.host, "/apiws")
                            .await
                            .unwrap();
                    ru.observe(Evidence::Reachable, ws.peer);

                    let mut init = [0u8; 64];
                    init[0] = 0x11;
                    init[4] = 0x22;
                    init[56..60].copy_from_slice(&[0xee, 0xee, 0xee, 0xee]);
                    init[60..62].copy_from_slice(&2i16.to_le_bytes());
                    let mut enc = new_aes_ctr(&init[8..40], &init[40..56]);
                    let mut rev = [0u8; 48];
                    for i in 0..48 {
                        rev[i] = init[8 + 47 - i];
                    }
                    let mut dec = new_aes_ctr(&rev[..32], &rev[32..]);
                    let mut wire_init = init;
                    enc.xor(&mut wire_init);
                    wire_init[..56].copy_from_slice(&init[..56]);

                    let nonce = [0x5Au8; 16];
                    let mut req = Vec::with_capacity(44);
                    req.extend_from_slice(&40u32.to_le_bytes());
                    req.extend_from_slice(&[0u8; 8]);
                    req.extend_from_slice(&0x6000_0000_0000_0004u64.to_le_bytes());
                    req.extend_from_slice(&20u32.to_le_bytes());
                    req.extend_from_slice(&0xbe7e8ef1u32.to_le_bytes());
                    req.extend_from_slice(&nonce);
                    enc.xor(&mut req);

                    let mut payload = Vec::with_capacity(64 + req.len());
                    payload.extend_from_slice(&wire_init);
                    payload.extend_from_slice(&req);
                    ws.send(&payload).await.unwrap();

                    let mut plain = ws.recv().await.unwrap();
                    dec.xor(&mut plain);
                    let valid = reply_is_res_pq(&plain, &nonce);
                    assert!(
                        valid,
                        "WS/80 must return a complete validated MTProto resPQ"
                    );
                    ru.observe(Evidence::ProtocolResponse, ws.peer);
                    return (cand.secure, started.elapsed());
                }
            }
            panic!("expected WS/80 candidate to succeed");
        }

        let base = vec![tls_cand, ws80_cand];
        // Cold connection: tries TLS/443 (times out ~250ms) -> falls back to WS/80 -> valid resPQ.
        let (cold_secure, cold_elapsed) =
            run_one_session(&routes, scope, &base, tls_addr, ws80_addr).await;
        assert!(!cold_secure);
        assert_eq!(
            tls_attempts.load(Ordering::Relaxed),
            1,
            "cold start should attempt TLS once before WS/80"
        );
        assert!(
            cold_elapsed >= Duration::from_millis(220),
            "cold elapsed={cold_elapsed:?}"
        );

        // Warm connection: prioritizes confirmed WS/80 immediately without repeating TLS timeout.
        let (warm_secure, warm_elapsed) =
            run_one_session(&routes, scope, &base, tls_addr, ws80_addr).await;
        assert!(!warm_secure);
        assert_eq!(
            tls_attempts.load(Ordering::Relaxed),
            1,
            "warm start must skip failing TLS/443 and go straight to WS/80"
        );
        assert!(
            warm_elapsed < Duration::from_millis(150),
            "warm WS/80 should be fast without TLS timeout: warm={warm_elapsed:?}, cold={cold_elapsed:?}"
        );

        tls_task.abort();
        ws80_task.abort();
        crate::config::CF_WS80_WIFI.store(prev_wifi, Ordering::Relaxed);
    }

    #[test]
    fn background_res_pq_stream_validates_exact_frame_boundaries_and_rejects_trailing_junk() {
        let nonce = [0x42u8; 16];
        let valid_res_pq = build_valid_res_pq_frame(&nonce);

        // 1. Truncated 44-byte prefix -> Incomplete (never Valid).
        assert_eq!(
            validate_res_pq_stream(&valid_res_pq[..44], &nonce),
            ResPqStreamState::Incomplete
        );

        // 2. Full valid resPQ -> Valid.
        assert_eq!(
            validate_res_pq_stream(&valid_res_pq, &nonce),
            ResPqStreamState::Valid
        );

        // 3. Full resPQ + unexpected trailing junk (both 4-byte and arbitrary) -> Invalid!
        let mut with_4byte_junk = valid_res_pq.clone();
        with_4byte_junk.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
        assert_eq!(
            validate_res_pq_stream(&with_4byte_junk, &nonce),
            ResPqStreamState::Invalid
        );

        let mut with_fake_frame_junk = valid_res_pq.clone();
        with_fake_frame_junk.extend_from_slice(&8u32.to_le_bytes());
        with_fake_frame_junk.extend_from_slice(&[0x11; 8]);
        assert_eq!(
            validate_res_pq_stream(&with_fake_frame_junk, &nonce),
            ResPqStreamState::Invalid
        );

        // 4. Multiple validly framed sequential MTProto messages -> Valid.
        let mut companion = Vec::new();
        companion.extend_from_slice(&24u32.to_le_bytes());
        companion.extend_from_slice(&[0u8; 8]); // auth_key_id = 0
        companion.extend_from_slice(&0x6000_0000_0000_0005u64.to_le_bytes()); // non-zero msg_id
        companion.extend_from_slice(&4u32.to_le_bytes()); // msg_len = 4
        companion.extend_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD]);
        let mut two_valid = valid_res_pq.clone();
        two_valid.extend_from_slice(&companion);
        assert_eq!(
            validate_res_pq_stream(&two_valid, &nonce),
            ResPqStreamState::Valid
        );

        // 5. Partial trailing frame after resPQ -> Incomplete (not Valid until completed).
        let mut partial_tail = valid_res_pq.clone();
        partial_tail.extend_from_slice(&companion[..12]);
        assert_eq!(
            validate_res_pq_stream(&partial_tail, &nonce),
            ResPqStreamState::Incomplete
        );

        // 6. Terminal transport error (-404), alone or following resPQ -> Invalid!
        let mut err404 = Vec::new();
        err404.extend_from_slice(&4u32.to_le_bytes());
        err404.extend_from_slice(&(-404i32).to_le_bytes());
        assert_eq!(
            validate_res_pq_stream(&err404, &nonce),
            ResPqStreamState::Invalid
        );
        let mut res_pq_then_404 = valid_res_pq.clone();
        res_pq_then_404.extend_from_slice(&err404);
        assert_eq!(
            validate_res_pq_stream(&res_pq_then_404, &nonce),
            ResPqStreamState::Invalid
        );
    }

    #[tokio::test]
    async fn client_backpressure_over_6s_completes_chunked_download_without_abort() {
        let (ws, mut upstream) = crate::ws::tests::loopback_ws().await;
        let (mut client, proxy) = tokio::io::duplex(4096);
        let (read, write) = tokio::io::split(proxy);
        let cipher = || new_aes_ctr(&[0; 32], &[0; 16]);

        let expected: Vec<u8> = (0..(8 * 32 * 1024)).map(|i| (i % 251) as u8).collect();
        let expected_len = expected.len();
        let expected_srv = expected.clone();
        let upstream_task = tokio::spawn(async move {
            for chunk in expected_srv.chunks(32 * 1024) {
                upstream
                    .write_all(&build_frame(OP_BINARY, chunk, false))
                    .await
                    .unwrap();
            }
            upstream
                .write_all(&build_frame(OP_CLOSE, &[], false))
                .await
                .unwrap();
        });

        let client_task = tokio::spawn(async move {
            let mut received = Vec::with_capacity(expected_len);
            let mut first = [0u8; 1024];
            client.read_exact(&mut first).await.unwrap();
            received.extend_from_slice(&first);
            // Simulate Telegram FileLoadOperation pausing reads on a sibling download
            // socket for >5s while reordering chunks from slower connections.
            tokio::time::sleep(Duration::from_millis(6200)).await;
            client.read_to_end(&mut received).await.unwrap();
            received
        });

        let summary = tokio::time::timeout(
            Duration::from_secs(15),
            bridge_ws_detailed(
                read,
                write,
                ws,
                "bp-test".into(),
                203,
                false,
                None,
                cipher(),
                cipher(),
                cipher(),
                cipher(),
                CancellationToken::new(),
                None,
                |_| {},
            ),
        )
        .await
        .expect("backpressured download must complete well within timeout");

        upstream_task.await.unwrap();
        let received = client_task.await.unwrap();
        assert_ne!(summary.close_reason, "client_backpressure");
        assert_eq!(summary.bytes_down, expected.len() as u64);
        assert_eq!(received, expected);
    }

    #[tokio::test]
    async fn eight_parallel_cdn_dc203_download_streams_succeed_on_single_cf_domain() {
        use rustls_pki_types::{CertificateDer, PrivateKeyDer};

        let _lock = crate::ws::LOOPBACK_TEST_LOCK.lock().await;

        let base_domain = "cf-cdn-burst.co.uk";
        let cf_host = format!("kws203.{base_domain}");
        let cert = rcgen::generate_simple_self_signed(vec![base_domain.to_string()]).unwrap();
        let cert_der = CertificateDer::from(cert.cert.der().to_vec());
        let key_der = PrivateKeyDer::try_from(cert.key_pair.serialize_der()).unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let server_cfg = Arc::new(
            rustls::ServerConfig::builder_with_provider(provider.clone())
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(vec![cert_der.clone()], key_der)
                .unwrap(),
        );
        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert_der).unwrap();
        let client_cfg = Arc::new(
            rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_root_certificates(roots)
                .with_no_client_auth(),
        );

        let chunk_payload: Vec<u8> = (0..(4 * 64 * 1024))
            .map(|i| ((i * 31) % 251) as u8)
            .collect();
        let ws_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let ws_addr = ws_listener.local_addr().unwrap();
        let srv_payload = Arc::new(chunk_payload.clone());
        let srv_cfg = server_cfg.clone();
        let ws_server = tokio::spawn(async move {
            for _ in 0..8 {
                let Ok((tcp, _)) = ws_listener.accept().await else {
                    break;
                };
                let cfg = srv_cfg.clone();
                let body = srv_payload.clone();
                tokio::spawn(async move {
                    // Simulate realistic TLS + WS handshake RTT (~120ms).
                    tokio::time::sleep(Duration::from_millis(120)).await;
                    let start = tokio_rustls::LazyConfigAcceptor::new(
                        rustls::server::Acceptor::default(),
                        tcp,
                    )
                    .await
                    .unwrap();
                    assert_eq!(start.client_hello().server_name(), Some(base_domain));
                    let mut tls = start.into_stream(cfg).await.unwrap();
                    let mut req_buf = [0u8; 2048];
                    let n = tls.read(&mut req_buf).await.unwrap();
                    let req = String::from_utf8_lossy(&req_buf[..n]);
                    assert!(req.contains(&format!("Host: kws203.{base_domain}\r\n")));
                    let key = req
                        .lines()
                        .find_map(|l| {
                            l.strip_prefix("Sec-WebSocket-Key: ")
                                .map(|v| v.trim().to_string())
                        })
                        .unwrap();
                    let accept = crate::ws::expected_ws_accept(&key);
                    let resp = format!(
                        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\nSec-WebSocket-Protocol: binary\r\n\r\n"
                    );
                    tls.write_all(resp.as_bytes()).await.unwrap();
                    tls.flush().await.unwrap();

                    // Read first masked binary WS frame containing 64-byte obfuscated2 relay_init.
                    let mut hdr = [0u8; 2];
                    tls.read_exact(&mut hdr).await.unwrap();
                    let len7 = (hdr[1] & 0x7f) as usize;
                    let frame_len = if len7 == 126 {
                        let mut b = [0u8; 2];
                        tls.read_exact(&mut b).await.unwrap();
                        u16::from_be_bytes(b) as usize
                    } else {
                        len7
                    };
                    let mut mask = [0u8; 4];
                    tls.read_exact(&mut mask).await.unwrap();
                    let mut init = vec![0u8; frame_len];
                    tls.read_exact(&mut init).await.unwrap();
                    for (i, b) in init.iter_mut().enumerate() {
                        *b ^= mask[i % 4];
                    }
                    assert!(init.len() >= 64);

                    let mut rev = [0u8; 48];
                    for i in 0..48 {
                        rev[i] = init[8 + 47 - i];
                    }
                    let mut enc = new_aes_ctr(&rev[..32], &rev[32..]);

                    // Stream 256 KiB of intermediate-framed chunks (4 x 64 KiB).
                    for part in body.chunks(64 * 1024) {
                        let mut frame = Vec::with_capacity(4 + part.len());
                        frame.extend_from_slice(&(part.len() as u32).to_le_bytes());
                        frame.extend_from_slice(part);
                        enc.xor(&mut frame);
                        tls.write_all(&build_frame(OP_BINARY, &frame, false))
                            .await
                            .unwrap();
                    }
                    tls.write_all(&build_frame(OP_CLOSE, &[], false))
                        .await
                        .unwrap();
                    tls.flush().await.unwrap();
                });
            }
        });

        let prev_dc_opt = DC_OPT.read().clone();
        let prev_cf = CFPROXY_ENABLED.swap(true, Ordering::Relaxed);
        let prev_tcp = TCP_FALLBACK_ENABLED.swap(false, Ordering::Relaxed);
        let prev_workers = CF_WORKER_DOMAINS.read().clone();
        let prev_domains = crate::balancer::BALANCER.read().get_domains_for_dc(203);
        let epoch = trace::change_network(1, 99203, true);
        *DC_OPT.write() = apply_default_dc_redirects(HashMap::new());
        *CF_WORKER_DOMAINS.write() = Vec::new();
        crate::balancer::BALANCER
            .write()
            .update_domains_list(&[base_domain.to_string()]);
        crate::cfproxy::seed_dns_cache_for_test(epoch, &cf_host, "127.0.0.1");
        *crate::ws::LOOPBACK_FIXTURE.lock() = Some((ws_addr.port(), client_cfg));

        struct Restore {
            dc_opt: HashMap<i32, String>,
            cf: bool,
            tcp: bool,
            workers: Vec<String>,
            domains: Vec<String>,
        }
        impl Drop for Restore {
            fn drop(&mut self) {
                *crate::ws::LOOPBACK_FIXTURE.lock() = None;
                *DC_OPT.write() = std::mem::take(&mut self.dc_opt);
                CFPROXY_ENABLED.store(self.cf, Ordering::Relaxed);
                TCP_FALLBACK_ENABLED.store(self.tcp, Ordering::Relaxed);
                *CF_WORKER_DOMAINS.write() = std::mem::take(&mut self.workers);
                crate::balancer::BALANCER
                    .write()
                    .update_domains_list(&self.domains);
            }
        }
        let _restore = Restore {
            dc_opt: prev_dc_opt,
            cf: prev_cf,
            tcp: prev_tcp,
            workers: prev_workers,
            domains: prev_domains,
        };

        let secret = [0x55u8; 16];
        let cancel = CancellationToken::new();
        let pools = Arc::new(ProxyPools::new(cancel.clone()));
        let mut tasks = tokio::task::JoinSet::new();
        for ordinal in 0u64..8 {
            let pools = Arc::clone(&pools);
            let cancel = cancel.clone();
            let expected_len = chunk_payload.len();
            let expected_bytes = chunk_payload.clone();
            tasks.spawn(async move {
                let (mut client, proxy) = tokio::io::duplex(64 * 1024);
                let (p_read, p_write) = tokio::io::split(proxy);
                let serve = tokio::spawn(trace::SESSION.scope(
                    trace::Session::new(2030, ordinal + 1),
                    async move {
                        serve_core(
                            &pools,
                            p_read,
                            p_write,
                            format!("cdn203-{ordinal}"),
                            secret.to_vec(),
                            cancel,
                        )
                        .await;
                    },
                ));

                let init = client_init(&secret, 203);
                let reversed: Vec<u8> = init[8..56].iter().rev().copied().collect();
                let down_key = Sha256::digest([&reversed[..32], secret.as_slice()].concat());
                let mut down_dec = new_aes_ctr(&down_key, &reversed[32..]);
                client.write_all(&init).await.unwrap();
                let mut req = [0x11u8; 32];
                let (_, mut up_enc, _) = decode_client_init(&init, &secret, false).unwrap();
                up_enc.xor(&mut req);
                client.write_all(&req).await.unwrap();

                let mut raw = Vec::with_capacity(expected_len + 16);
                tokio::time::timeout(Duration::from_secs(10), client.read_to_end(&mut raw))
                    .await
                    .expect("parallel CDN stream timed out")
                    .unwrap();
                down_dec.xor(&mut raw);
                serve.await.unwrap();

                let mut assembled = Vec::with_capacity(expected_len);
                let mut pos = 0usize;
                while pos + 4 <= raw.len() {
                    let len = LittleEndian::read_u32(&raw[pos..pos + 4]) as usize;
                    pos += 4;
                    assert!(
                        pos + len <= raw.len(),
                        "truncated frame on stream {ordinal}"
                    );
                    assembled.extend_from_slice(&raw[pos..pos + len]);
                    pos += len;
                }
                assert_eq!(
                    assembled.len(),
                    expected_len,
                    "stream {ordinal} byte count mismatch"
                );
                assert_eq!(
                    assembled, expected_bytes,
                    "stream {ordinal} payload mismatch"
                );
            });
        }

        let mut completed = 0usize;
        while let Some(res) = tasks.join_next().await {
            res.unwrap();
            completed += 1;
        }
        assert_eq!(
            completed, 8,
            "all 8 parallel CDN DC 203 streams must succeed"
        );
        ws_server.await.unwrap();
    }

    #[test]
    fn unknown_and_additional_dcs_never_hijack_to_dc2() {
        let default_map = apply_default_dc_redirects(HashMap::new());
        for (dc, is_media, is_test) in [
            (1, false, false),
            (3, false, false),
            (5, false, false),
            (6, false, false),
            (201, false, false),
            (203, false, false),
            (203, true, false),
            (204, false, false),
            (204, true, false),
            (6, false, true),
        ] {
            let key = DcKey::new(dc, is_media, is_test);
            assert_eq!(
                select_direct_target(&default_map, key),
                None,
                "unconfigured DC key {key:?} must never hijack to DC 2"
            );
            if dc != 203 {
                let domains = ws_domains(dc, is_media);
                let expected = if is_media {
                    format!("kws{dc}-1.web.telegram.org")
                } else {
                    format!("kws{dc}.web.telegram.org")
                };
                assert_eq!(domains, vec![expected]);
            }
        }
    }

    #[tokio::test]
    async fn transport_error_quick_ack_partial_and_invalid_envelope_never_emit_protocol_response() {
        let mut framed_then_invalid = Vec::new();
        framed_then_invalid.extend_from_slice(&28u32.to_le_bytes());
        framed_then_invalid.extend_from_slice(&[0x55; 28]);
        // Trailing invalid Intermediate length (not a multiple of 4: 7 bytes).
        framed_then_invalid.extend_from_slice(&7u32.to_le_bytes());
        framed_then_invalid.extend_from_slice(&[0xEE; 7]);

        let mut quick_ack_only = Vec::new();
        quick_ack_only.extend_from_slice(&0x8000_0001u32.to_le_bytes());

        let mut partial_incomplete = Vec::new();
        partial_incomplete.extend_from_slice(&64u32.to_le_bytes());
        partial_incomplete.extend_from_slice(&[0x33; 40]); // truncated: 40 < 64

        let mut error_404 = Vec::new();
        error_404.extend_from_slice(&4u32.to_le_bytes());
        error_404.extend_from_slice(&(-404i32).to_le_bytes());

        for (case_name, mut payload) in [
            ("framed_then_invalid", framed_then_invalid),
            ("quick_ack_only", quick_ack_only),
            ("partial_incomplete", partial_incomplete),
            ("error_404", error_404),
        ] {
            let (ws, mut peer) = crate::ws::tests::loopback_ws().await;
            let (mut client, proxy) = tokio::io::duplex(2048);
            client.write_all(b"client-req-bytes").await.unwrap();
            let (read, write) = tokio::io::split(proxy);
            let cipher = || new_aes_ctr(&[0; 32], &[0; 16]);
            let mut peer_enc = cipher();
            peer_enc.xor(&mut payload);

            let peer_task = tokio::spawn(async move {
                peer.write_all(&build_frame(OP_BINARY, &payload, false))
                    .await
                    .unwrap();
                peer.write_all(&build_frame(OP_CLOSE, &[], false))
                    .await
                    .unwrap();
            });

            let mut events = Vec::new();
            let session = trace::Session::new(301, 1);
            trace::SESSION
                .scope(session, async {
                    trace::set_protocol(PROTO_INTERMEDIATE_INT);
                    let _ = bridge_ws_detailed(
                        read,
                        write,
                        ws,
                        case_name.into(),
                        203,
                        false,
                        None,
                        cipher(),
                        cipher(),
                        cipher(),
                        cipher(),
                        CancellationToken::new(),
                        Some(Duration::from_secs(2)),
                        |ev| events.push(ev),
                    )
                    .await;
                })
                .await;
            peer_task.await.unwrap();
            assert!(
                !events.contains(&Evidence::ProtocolResponse)
                    && !events.contains(&Evidence::Sustained),
                "case {case_name} must NEVER emit ProtocolResponse/Sustained (would falsely pin BALANCER): {events:?}"
            );
        }
    }

    #[tokio::test]
    async fn hotfix_transport_errors_reach_client_and_health_once() {
        for ws_mode in [false, true] {
            for late in [false, true] {
                for code in [-444i32, -403, -429, -404] {
                    let (mut client, proxy) = tokio::io::duplex(512);
                    let (read, write) = tokio::io::split(proxy);
                    let cipher = || new_aes_ctr(&[0; 32], &[0; 16]);
                    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
                    let (remote, accepted) = tokio::join!(
                        TcpStream::connect(listener.local_addr().unwrap()),
                        listener.accept()
                    );
                    let (ws, ws_peer) = crate::ws::tests::loopback_ws().await;
                    let mut peer = if ws_mode {
                        ws_peer
                    } else {
                        accepted.unwrap().0
                    };
                    let mut events = Vec::new();
                    let relay = trace::SESSION.scope(trace::Session::new(8, 41), async {
                        trace::set_protocol(PROTO_PADDED_INTERMEDIATE_INT);
                        let mut record = |ev| events.push(ev);
                        if ws_mode {
                            let summary = bridge_ws_detailed(
                                read,
                                write,
                                ws,
                                "test".into(),
                                2,
                                false,
                                None,
                                cipher(),
                                cipher(),
                                cipher(),
                                cipher(),
                                CancellationToken::new(),
                                None,
                                &mut record,
                            )
                            .await;
                            assert_eq!(summary.transport_error_code, Some(code));
                        } else {
                            let summary = bridge_tcp_observed(
                                read,
                                write,
                                remote.unwrap(),
                                cipher(),
                                cipher(),
                                cipher(),
                                cipher(),
                                CancellationToken::new(),
                                None,
                                &mut record,
                            )
                            .await;
                            assert_eq!(summary.transport_error_code, Some(code));
                            assert_eq!(summary.has_response, late);
                        }
                    });
                    let exercise = async {
                        client.write_all(&[0x11; 16]).await.unwrap();
                        let mut req = vec![0; if ws_mode { 22 } else { 16 }];
                        peer.read_exact(&mut req).await.unwrap();
                        let mut enc = cipher();
                        let mut frames = Vec::new();
                        if late {
                            let mut valid = vec![0x55; 100];
                            valid[..4].copy_from_slice(&96u32.to_le_bytes());
                            frames.push(valid);
                        }
                        let mut err = vec![0x22; 16];
                        err[..4].copy_from_slice(&12u32.to_le_bytes());
                        err[4..8].copy_from_slice(&code.to_le_bytes());
                        frames.push(err);
                        for mut data in frames {
                            enc.xor(&mut data);
                            let wire = if ws_mode {
                                build_frame(OP_BINARY, &data, false)
                            } else {
                                data.clone()
                            };
                            peer.write_all(&wire).await.unwrap();
                            let mut echo = vec![0; data.len()];
                            client.read_exact(&mut echo).await.unwrap();
                            assert_eq!(echo, data);
                        }
                        assert_eq!(client.read(&mut [0; 1]).await.unwrap(), 0);
                    };
                    tokio::time::timeout(Duration::from_secs(3), async {
                        tokio::join!(relay, exercise)
                    })
                    .await
                    .unwrap();
                    events.retain(|e| !matches!(e, Evidence::ReplyLatency(_)));
                    let mut expected = Vec::new();
                    if late {
                        expected.push(Evidence::ProtocolResponse);
                    }
                    expected.push(Evidence::TransportError(code));
                    assert_eq!(events, expected, "ws={ws_mode} late={late}");
                }
            }
        }
    }

    #[tokio::test]
    async fn late_invalid_envelope_revokes_early_ws_evidence() {
        let (ws, mut peer) = crate::ws::tests::loopback_ws().await;
        let (mut client, proxy) = tokio::io::duplex(2048);
        client.write_all(b"client-req-bytes").await.unwrap();
        let (read, write) = tokio::io::split(proxy);
        let cipher = || new_aes_ctr(&[0; 32], &[0; 16]);
        let (early_tx, early_rx) = tokio::sync::oneshot::channel();
        let peer_task = tokio::spawn(async move {
            let mut request = [0; 22];
            peer.read_exact(&mut request).await.unwrap();
            let mut cipher = cipher();
            let mut valid = [0x55; 32];
            valid[..4].copy_from_slice(&28u32.to_le_bytes());
            cipher.xor(&mut valid);
            peer.write_all(&build_frame(OP_BINARY, &valid, false))
                .await
                .unwrap();
            tokio::time::timeout(Duration::from_secs(2), early_rx)
                .await
                .unwrap()
                .unwrap();
            let mut invalid = 7u32.to_le_bytes();
            cipher.xor(&mut invalid);
            peer.write_all(&build_frame(OP_BINARY, &invalid, false))
                .await
                .unwrap();
            peer.write_all(&build_frame(OP_CLOSE, &[], false))
                .await
                .unwrap();
        });

        let mut events = Vec::new();
        let mut early_tx = Some(early_tx);
        trace::SESSION
            .scope(trace::Session::new(301, 2), async {
                trace::set_protocol(PROTO_INTERMEDIATE_INT);
                bridge_ws_detailed(
                    read,
                    write,
                    ws,
                    "late-invalid".into(),
                    203,
                    false,
                    None,
                    cipher(),
                    cipher(),
                    cipher(),
                    cipher(),
                    CancellationToken::new(),
                    Some(Duration::from_secs(2)),
                    |evidence| {
                        events.push(evidence);
                        if evidence == Evidence::ProtocolResponse {
                            early_tx.take().unwrap().send(()).unwrap();
                        }
                    },
                )
                .await
            })
            .await;
        peer_task.await.unwrap();
        assert_eq!(
            events,
            vec![Evidence::ProtocolResponse, Evidence::InvalidEnvelope]
        );
    }

    #[tokio::test]
    async fn parallel_load_measures_first_byte_complete_record_and_throughput() {
        use rustls_pki_types::{CertificateDer, PrivateKeyDer};

        let _lock = crate::ws::LOOPBACK_TEST_LOCK.lock().await;
        let base_domain = "cf-load-bench.co.uk";
        let cert = rcgen::generate_simple_self_signed(vec![base_domain.to_string()]).unwrap();
        let cert_der = CertificateDer::from(cert.cert.der().to_vec());
        let key_der = PrivateKeyDer::try_from(cert.key_pair.serialize_der()).unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let server_cfg = Arc::new(
            rustls::ServerConfig::builder_with_provider(provider.clone())
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(vec![cert_der.clone()], key_der)
                .unwrap(),
        );
        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert_der).unwrap();
        let client_cfg = Arc::new(
            rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_root_certificates(roots)
                .with_no_client_auth(),
        );

        let payload: Vec<u8> = (0..(128 * 1024)).map(|i| ((i * 17) % 251) as u8).collect();
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv_payload = Arc::new(payload.clone());
        let srv_cfg = server_cfg.clone();
        let server_cancel = CancellationToken::new();
        let srv_cancel = server_cancel.clone();
        let accepted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let srv_accepted = accepted.clone();
        let ws_server = tokio::spawn(async move {
            let mut peers = tokio::task::JoinSet::new();
            let mut joined = 0;
            loop {
                let tcp = tokio::select! {
                    _ = srv_cancel.cancelled() => break,
                    result = peers.join_next(), if !peers.is_empty() => {
                        result.unwrap().unwrap();
                        joined += 1;
                        continue;
                    }
                    acc = listener.accept() => match acc {
                        Ok((s, _)) => s,
                        Err(error) => panic!("load fixture listener failed: {error}"),
                    }
                };
                srv_accepted.fetch_add(1, Ordering::Relaxed);
                let cfg = srv_cfg.clone();
                let body = srv_payload.clone();
                peers.spawn(async move {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                    let Ok(start) = tokio_rustls::LazyConfigAcceptor::new(
                        rustls::server::Acceptor::default(),
                        tcp,
                    )
                    .await
                    else {
                        return;
                    };
                    if start.client_hello().server_name() != Some(base_domain) {
                        return;
                    }
                    let Ok(mut tls) = start.into_stream(cfg).await else { return };
                    let mut req_buf = [0u8; 2048];
                    let Ok(n) = tls.read(&mut req_buf).await else { return };
                    let req = String::from_utf8_lossy(&req_buf[..n]);
                    let Some(key) = req
                        .lines()
                        .find_map(|l| l.strip_prefix("Sec-WebSocket-Key: ").map(|v| v.trim().to_string()))
                    else {
                        return;
                    };
                    let accept = crate::ws::expected_ws_accept(&key);
                    let resp = format!(
                        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\nSec-WebSocket-Protocol: binary\r\n\r\n"
                    );
                    if tls.write_all(resp.as_bytes()).await.is_err() || tls.flush().await.is_err() {
                        return;
                    }
                    let mut hdr = [0u8; 2];
                    if tls.read_exact(&mut hdr).await.is_err() { return; }
                    let len7 = (hdr[1] & 0x7f) as usize;
                    let frame_len = if len7 == 126 {
                        let mut b = [0u8; 2];
                        if tls.read_exact(&mut b).await.is_err() { return; }
                        u16::from_be_bytes(b) as usize
                    } else {
                        len7
                    };
                    let mut mask = [0u8; 4];
                    if tls.read_exact(&mut mask).await.is_err() { return; }
                    let mut init = vec![0u8; frame_len];
                    if tls.read_exact(&mut init).await.is_err() { return; }
                    for (i, b) in init.iter_mut().enumerate() {
                        *b ^= mask[i % 4];
                    }
                    if init.len() < 64 { return; }
                    let mut rev = [0u8; 48];
                    for i in 0..48 {
                        rev[i] = init[8 + 47 - i];
                    }
                    let mut enc = new_aes_ctr(&rev[..32], &rev[32..]);
                    for part in body.chunks(32 * 1024) {
                        let mut frame = Vec::with_capacity(4 + part.len());
                        frame.extend_from_slice(&(part.len() as u32).to_le_bytes());
                        frame.extend_from_slice(part);
                        enc.xor(&mut frame);
                        if tls.write_all(&build_frame(OP_BINARY, &frame, false)).await.is_err() {
                            return;
                        }
                    }
                    let _ = tls.write_all(&build_frame(OP_CLOSE, &[], false)).await;
                    let _ = tls.flush().await;
                });
            }
            drop(listener);
            while let Some(result) = peers.join_next().await {
                result.unwrap();
                joined += 1;
            }
            joined
        });

        let prev_dc_opt = DC_OPT.read().clone();
        let prev_cf = CFPROXY_ENABLED.swap(true, Ordering::Relaxed);
        let prev_tcp = TCP_FALLBACK_ENABLED.swap(false, Ordering::Relaxed);
        let prev_workers = CF_WORKER_DOMAINS.read().clone();
        let prev_domains = crate::balancer::BALANCER.read().get_domains_for_dc(2);
        let epoch = trace::change_network(2, 99810, true); // Simulated LTE epoch
        *DC_OPT.write() = HashMap::new();
        *CF_WORKER_DOMAINS.write() = Vec::new();
        crate::balancer::BALANCER
            .write()
            .update_domains_list(&[base_domain.to_string()]);
        for dc in [1, 2, 4, 5, 203] {
            crate::cfproxy::seed_dns_cache_for_test(
                epoch,
                &format!("kws{dc}.{base_domain}"),
                "127.0.0.1",
            );
        }
        *crate::ws::LOOPBACK_FIXTURE.lock() = Some((addr.port(), client_cfg));

        struct Restore {
            dc_opt: HashMap<i32, String>,
            cf: bool,
            tcp: bool,
            workers: Vec<String>,
            domains: Vec<String>,
            srv_cancel: CancellationToken,
        }
        impl Drop for Restore {
            fn drop(&mut self) {
                self.srv_cancel.cancel();
                *crate::ws::LOOPBACK_FIXTURE.lock() = None;
                *DC_OPT.write() = std::mem::take(&mut self.dc_opt);
                CFPROXY_ENABLED.store(self.cf, Ordering::Relaxed);
                TCP_FALLBACK_ENABLED.store(self.tcp, Ordering::Relaxed);
                *CF_WORKER_DOMAINS.write() = std::mem::take(&mut self.workers);
                crate::balancer::BALANCER
                    .write()
                    .update_domains_list(&self.domains);
            }
        }
        let _restore = Restore {
            dc_opt: prev_dc_opt,
            cf: prev_cf,
            tcp: prev_tcp,
            workers: prev_workers,
            domains: prev_domains,
            srv_cancel: server_cancel,
        };

        let secret = [0x66u8; 16];
        let cancel = CancellationToken::new();
        let pools = Arc::new(ProxyPools::new(cancel.clone()));
        let dcs: [i16; 6] = [1, 2, -2, 4, -4, 203];

        for concurrency in [1usize, 2, 4, 8, 16] {
            let wave_start = Instant::now();
            let accepted_before = accepted.load(Ordering::Relaxed);
            let mut tasks = tokio::task::JoinSet::new();
            for i in 0..concurrency {
                let pools = Arc::clone(&pools);
                let cancel = cancel.clone();
                let dc = dcs[i % dcs.len()];
                let expected = payload.clone();
                tasks.spawn(async move {
                    let started = Instant::now();
                    let (mut client, proxy) = tokio::io::duplex(64 * 1024);
                    let (p_read, p_write) = tokio::io::split(proxy);
                    let serve = tokio::spawn(trace::SESSION.scope(
                        trace::Session::new(8800 + concurrency as u64, i as u64 + 1),
                        async move {
                            serve_core(
                                &pools,
                                p_read,
                                p_write,
                                format!("load-{concurrency}-{i}"),
                                secret.to_vec(),
                                cancel,
                            )
                            .await;
                        },
                    ));

                    let init = client_init(&secret, dc);
                    let reversed: Vec<u8> = init[8..56].iter().rev().copied().collect();
                    let down_key = Sha256::digest([&reversed[..32], secret.as_slice()].concat());
                    let mut down_dec = new_aes_ctr(&down_key, &reversed[32..]);
                    client.write_all(&init).await.unwrap();
                    let mut req = [0x22u8; 32];
                    let (_, mut up_enc, _) = decode_client_init(&init, &secret, false).unwrap();
                    up_enc.xor(&mut req);
                    client.write_all(&req).await.unwrap();

                    let mut header = [0u8; 4];
                    tokio::time::timeout(
                        Duration::from_secs(10),
                        client.read_exact(&mut header[..1]),
                    )
                    .await
                    .expect("first byte timeout")
                    .unwrap();
                    let ttfb_ms = started.elapsed().as_millis() as u64;
                    let first_record = tokio::time::timeout(Duration::from_secs(10), async {
                        client.read_exact(&mut header[1..]).await.unwrap();
                        down_dec.xor(&mut header);
                        let record_len = u32::from_le_bytes(header) as usize;
                        assert_eq!(record_len, 32 * 1024);
                        let mut record = vec![0u8; record_len];
                        client.read_exact(&mut record).await.unwrap();
                        down_dec.xor(&mut record);
                        assert_eq!(record, expected[..record_len]);
                        record
                    })
                    .await
                    .expect("first complete record timeout");
                    let first_record_ms = started.elapsed().as_millis() as u64;
                    let mut raw = Vec::with_capacity(expected.len() - first_record.len() + 12);
                    tokio::time::timeout(Duration::from_secs(10), client.read_to_end(&mut raw))
                        .await
                        .expect("stream completion timeout")
                        .unwrap();
                    down_dec.xor(&mut raw);
                    serve.await.unwrap();

                    let mut assembled = Vec::with_capacity(expected.len());
                    assembled.extend_from_slice(&first_record);
                    let mut pos = 0usize;
                    while pos < raw.len() {
                        assert!(raw.len() - pos >= 4, "trailing partial record header");
                        let len = LittleEndian::read_u32(&raw[pos..pos + 4]) as usize;
                        pos += 4;
                        assert_eq!(len, 32 * 1024);
                        assert!(pos + len <= raw.len());
                        assembled.extend_from_slice(&raw[pos..pos + len]);
                        pos += len;
                    }
                    assert_eq!(assembled, expected);
                    (ttfb_ms, first_record_ms)
                });
            }
            let mut ttfbs = Vec::with_capacity(concurrency);
            let mut record_times = Vec::with_capacity(concurrency);
            while let Some(res) = tasks.join_next().await {
                let (ttfb, first_record) = res.unwrap();
                ttfbs.push(ttfb);
                record_times.push(first_record);
            }
            ttfbs.sort_unstable();
            record_times.sort_unstable();
            let elapsed_s = wave_start.elapsed().as_secs_f64().max(0.001);
            let total_mib = (concurrency * payload.len()) as f64 / (1024.0 * 1024.0);
            let sockets = accepted.load(Ordering::Relaxed) - accepted_before;
            println!(
                "load_wave concurrency={concurrency} completed={} upstream_sockets={sockets} ttfb_p50_ms={} ttfb_max_ms={} first_record_p50_ms={} first_record_max_ms={} throughput_mibs={:.2}",
                ttfbs.len(),
                ttfbs[ttfbs.len() / 2],
                ttfbs[ttfbs.len() - 1],
                record_times[record_times.len() / 2],
                record_times[record_times.len() - 1],
                total_mib / elapsed_s,
            );
            assert_eq!(ttfbs.len(), concurrency);
        }
        drop(_restore);
        let joined = tokio::time::timeout(Duration::from_secs(3), ws_server)
            .await
            .expect("load fixture peer tasks did not finish")
            .unwrap();
        let sockets = accepted.load(Ordering::Relaxed);
        assert_eq!(joined, sockets);
        println!("load_fixture upstream_sockets={sockets} upstream_tasks_joined={joined}");
    }

    #[tokio::test]
    async fn wifi_to_lte_to_wifi_handover_drops_old_sockets_and_recovers_cleanly() {
        let cancel = CancellationToken::new();
        let pools = Arc::new(ProxyPools::new(cancel.clone()));

        // 1. Seed Wi-Fi epoch 1 with an idle pooled WS socket and an active slow-server relay.
        let wifi1 = trace::change_network(1, 77001, true);
        let (mut pooled_ws, _pooled_peer) = crate::ws::tests::loopback_ws().await;
        pooled_ws.network = wifi1;
        let slot = DcSlot { dc: 2, is_media: 0 };
        {
            let st = pools.ws.get_slot(slot).await;
            st.queue.lock().await.push_back(PoolEntry {
                ws: pooled_ws,
                created: now_monotonic(),
            });
        }
        assert_eq!(pools.ws.idle_count().await, 1);

        let (active_ws, _stalled_upstream) = crate::ws::tests::loopback_ws().await;
        let (_client, proxy) = tokio::io::duplex(1024);
        let (read, write) = tokio::io::split(proxy);
        let cipher = || new_aes_ctr(&[0; 32], &[0; 16]);
        let handover_fut = trace::network_handover();
        let session_cancel = cancel.child_token();
        let relay_cancel = session_cancel.clone();
        let active_relay = tokio::spawn(async move {
            let started = Instant::now();
            let reason = tokio::select! {
                biased;
                _ = handover_fut => "network_handover",
                _ = bridge_ws_detailed(
                    read, write, active_ws, "wifi-active".into(), 2, false, None,
                    cipher(), cipher(), cipher(), cipher(), relay_cancel, None, |_| {},
                ) => "bridge_finished",
            };
            (reason, started.elapsed())
        });
        tokio::task::yield_now().await;

        // 2. Handover Wi-Fi -> LTE (replaced = true) + evict stale pool sockets.
        let handover_started = Instant::now();
        let lte_epoch = trace::change_network(2, 77002, true);
        pools.ws.evict_stale_epoch(lte_epoch).await;
        let (end_reason, _) = tokio::time::timeout(Duration::from_millis(500), active_relay)
            .await
            .expect("stalled Wi-Fi relay must abort promptly on LTE handover")
            .unwrap();
        let teardown_ms = handover_started.elapsed().as_millis();
        assert_eq!(end_reason, "network_handover");
        assert_eq!(
            pools.ws.idle_count().await,
            0,
            "old Wi-Fi pooled socket must be evicted and never reused on LTE"
        );
        assert!(
            pools.ws.get(2, false, Some("loopback")).await.is_none(),
            "pool checkout on LTE must miss after Wi-Fi eviction"
        );

        // 3. Handover LTE -> Wi-Fi 2 and confirm fresh epoch relays cleanly without residue.
        let wifi2 = trace::change_network(1, 77003, true);
        pools.ws.evict_stale_epoch(wifi2).await;
        let (mut fresh_ws, mut fresh_upstream) = crate::ws::tests::loopback_ws().await;
        fresh_ws.network = wifi2;
        let (mut c2, p2) = tokio::io::duplex(4096);
        let (r2, w2) = tokio::io::split(p2);
        let recover_started = Instant::now();
        let up_task = tokio::spawn(async move {
            // Drain the masked client frame (2B header + 4B mask + 18B payload) so Windows loopback
            // TCP never sends RST on close with unread bytes in the kernel recv buffer.
            let mut req_frame = [0u8; 2 + 4 + 18];
            fresh_upstream.read_exact(&mut req_frame).await.unwrap();
            let mut reply = Vec::new();
            reply.extend_from_slice(&32u32.to_le_bytes());
            reply.extend_from_slice(&[0x7Au8; 32]);
            let mut enc = new_aes_ctr(&[0; 32], &[0; 16]);
            enc.xor(&mut reply);
            fresh_upstream
                .write_all(&build_frame(OP_BINARY, &reply, false))
                .await
                .unwrap();
            fresh_upstream
                .write_all(&build_frame(OP_CLOSE, &[], false))
                .await
                .unwrap();
            fresh_upstream.flush().await.unwrap();
            let _ = fresh_upstream.shutdown().await;
        });
        c2.write_all(b"after-handover-req").await.unwrap();
        let mut received = Vec::new();
        let session = trace::Session::new(77003, 1);
        let mut got_proto = false;
        let (_, read_res) = tokio::join!(
            trace::SESSION.scope(session, async {
                trace::set_protocol(PROTO_INTERMEDIATE_INT);
                let _ = bridge_ws_detailed(
                    r2,
                    w2,
                    fresh_ws,
                    "wifi2-recover".into(),
                    2,
                    false,
                    None,
                    cipher(),
                    cipher(),
                    cipher(),
                    cipher(),
                    CancellationToken::new(),
                    Some(Duration::from_secs(2)),
                    |ev| {
                        if ev == Evidence::ProtocolResponse {
                            got_proto = true;
                        }
                    },
                )
                .await;
            }),
            c2.read_to_end(&mut received),
        );
        up_task.await.unwrap();
        read_res.unwrap();
        let recover_ms = recover_started.elapsed().as_millis();
        println!(
            "handover_bench teardown_ms={teardown_ms} recover_ms={recover_ms} bytes={}",
            received.len()
        );
        assert!(
            got_proto,
            "fresh post-handover epoch must verify ProtocolResponse"
        );
        assert_eq!(received.len(), 36);

        // 4. Fault-injection check: abrupt upstream drop must terminate promptly with zero
        //    ProtocolResponse evidence and leave pool state clean.
        let (drop_ws, drop_upstream) = crate::ws::tests::loopback_ws().await;
        drop(drop_upstream);
        let (mut c3, p3) = tokio::io::duplex(1024);
        let (r3, w3) = tokio::io::split(p3);
        let mut drop_proto = false;
        let mut drop_buf = Vec::new();
        let (drop_end, _) = tokio::join!(
            bridge_ws_detailed(
                r3,
                w3,
                drop_ws,
                "wifi2-drop".into(),
                2,
                false,
                None,
                cipher(),
                cipher(),
                cipher(),
                cipher(),
                CancellationToken::new(),
                Some(Duration::from_secs(2)),
                |ev| {
                    if ev == Evidence::ProtocolResponse {
                        drop_proto = true;
                    }
                },
            ),
            c3.read_to_end(&mut drop_buf),
        );
        assert!(
            !drop_proto,
            "abrupt upstream drop must never count as ProtocolResponse"
        );
        assert!(
            matches!(drop_end.close_reason, "upstream_eof" | "upstream_read"),
            "unexpected abrupt drop end reason: {}",
            drop_end.close_reason
        );
        assert_eq!(pools.ws.idle_count().await, 0);
    }

    #[tokio::test]
    async fn client_eof_during_slow_dial_aborts_immediately_without_zombie_upstream() {
        let _lock = crate::ws::LOOPBACK_TEST_LOCK.lock().await;
        let epoch = trace::change_network(1, 78001, true);
        let stall_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let stall_port = stall_listener.local_addr().unwrap().port();
        let accepts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let accepts_server = Arc::clone(&accepts);
        let server_task = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((socket, _)) = stall_listener.accept().await {
                accepts_server.fetch_add(1, Ordering::Relaxed);
                // Hold the socket open without answering TLS ClientHello to simulate a hung dial.
                held.push(socket);
            }
        });

        let prev_dc_opt = DC_OPT.read().clone();
        let prev_cf = CFPROXY_ENABLED.load(Ordering::Relaxed);
        let prev_tcp = TCP_FALLBACK_ENABLED.load(Ordering::Relaxed);
        let prev_workers = CF_WORKER_DOMAINS.read().clone();
        let prev_ws80_wifi = CF_WS80_WIFI.load(Ordering::Relaxed);
        let prev_fixture = crate::ws::LOOPBACK_FIXTURE.lock().clone();

        {
            let mut map = DC_OPT.write();
            map.clear();
            map.insert(2, "127.0.0.1".into());
        }
        CFPROXY_ENABLED.store(false, Ordering::Relaxed);
        TCP_FALLBACK_ENABLED.store(false, Ordering::Relaxed);
        CF_WORKER_DOMAINS.write().clear();
        CF_WS80_WIFI.store(false, Ordering::Relaxed);
        *crate::ws::LOOPBACK_FIXTURE.lock() = Some((
            stall_port,
            Arc::new(
                rustls::ClientConfig::builder()
                    .with_root_certificates(rustls::RootCertStore::empty())
                    .with_no_client_auth(),
            ),
        ));

        struct Restore {
            dc_opt: HashMap<i32, String>,
            cf: bool,
            tcp: bool,
            workers: Vec<String>,
            ws80_wifi: bool,
            fixture: Option<(u16, Arc<rustls::ClientConfig>)>,
        }
        impl Drop for Restore {
            fn drop(&mut self) {
                *crate::ws::LOOPBACK_FIXTURE.lock() = self.fixture.take();
                *DC_OPT.write() = std::mem::take(&mut self.dc_opt);
                CFPROXY_ENABLED.store(self.cf, Ordering::Relaxed);
                TCP_FALLBACK_ENABLED.store(self.tcp, Ordering::Relaxed);
                *CF_WORKER_DOMAINS.write() = std::mem::take(&mut self.workers);
                CF_WS80_WIFI.store(self.ws80_wifi, Ordering::Relaxed);
            }
        }
        let _restore = Restore {
            dc_opt: prev_dc_opt,
            cf: prev_cf,
            tcp: prev_tcp,
            workers: prev_workers,
            ws80_wifi: prev_ws80_wifi,
            fixture: prev_fixture,
        };

        let secret = [0x42u8; 16];
        let cancel = CancellationToken::new();
        let pools = Arc::new(ProxyPools::new(cancel.clone()));
        let (mut client, proxy) = tokio::io::duplex(16 * 1024);
        let (p_read, p_write) = tokio::io::split(proxy);
        let serve = tokio::spawn(
            trace::SESSION.scope(trace::Session::new(78001, 1), async move {
                serve_core(
                    &pools,
                    p_read,
                    p_write,
                    "dead-client-dial".into(),
                    secret.to_vec(),
                    cancel,
                )
                .await;
            }),
        );

        let init = client_init(&secret, -2);
        client.write_all(&init).await.unwrap();
        // Telegram typically buffers initial MTProto request bytes right after init before timing out.
        client.write_all(&[0xABu8; 2048]).await.unwrap();
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(
            accepts.load(Ordering::Relaxed),
            1,
            "dial should be in flight on stalled TLS"
        );

        // Simulate Telegram timing out and closing the local TCP socket while dial is still hung.
        let closed_at = Instant::now();
        drop(client);

        tokio::time::timeout(Duration::from_millis(500), serve)
            .await
            .expect("serve_core must abort hung upstream dial promptly on client EOF")
            .unwrap();
        assert!(
            closed_at.elapsed() < Duration::from_millis(500),
            "abort took too long: {:?}",
            closed_at.elapsed()
        );
        assert_eq!(
            accepts.load(Ordering::Relaxed),
            1,
            "must not open any follow-up zombie upstream"
        );
        let _ = epoch;
        server_task.abort();
    }

    #[tokio::test]
    async fn cold_cf_tls_timeout_with_wifi_ws80_opt_in_falls_back_after_single_domain_timeout() {
        cold_fallback(1, false).await;
    }

    #[tokio::test]
    async fn adaptive_cold_wifi_and_mobile_fail_over_to_plain_within_shared_budget() {
        let _mode = TestRouteMode::new(RouteMode::Automatic);
        for net in [1, 2] {
            cold_fallback(net, false).await;
        }
    }

    pub(crate) async fn cold_fallback(net: u8, media: bool) {
        let _lock = crate::ws::LOOPBACK_TEST_LOCK.lock().await;
        let epoch = trace::change_network(net, 79002, true);
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let tls_accepts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let ws80_accepts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let tls_counter = Arc::clone(&tls_accepts);
        let ws80_counter = Arc::clone(&ws80_accepts);
        let server_task = tokio::spawn(async move {
            let mut held_tls = Vec::new();
            while let Ok((mut sock, _)) = listener.accept().await {
                let mut first = [0u8; 1];
                if sock.peek(&mut first).await.is_err() {
                    continue;
                }
                if first[0] == 0x16 {
                    // Simulate DPI-blackholed Cloudflare TLS/443: accept TCP, never reply to ClientHello.
                    tls_counter.fetch_add(1, Ordering::Relaxed);
                    held_tls.push(sock);
                    continue;
                }
                ws80_counter.fetch_add(1, Ordering::Relaxed);
                tokio::spawn(async move {
                    let mut req = Vec::new();
                    let mut byte = [0u8; 1];
                    while !req.ends_with(b"\r\n\r\n") {
                        if sock.read_exact(&mut byte).await.is_err() {
                            return;
                        }
                        req.push(byte[0]);
                    }
                    let text = String::from_utf8_lossy(&req);
                    let key = text
                        .lines()
                        .find_map(|l| l.strip_prefix("Sec-WebSocket-Key: "))
                        .unwrap()
                        .trim();
                    let accept = crate::ws::expected_ws_accept(key);
                    let resp = format!(
                        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\nSec-WebSocket-Protocol: binary\r\n\r\n"
                    );
                    sock.write_all(resp.as_bytes()).await.unwrap();

                    async fn read_masked_ws_frame(sock: &mut TcpStream) -> (u8, Vec<u8>) {
                        let mut hdr = [0u8; 2];
                        sock.read_exact(&mut hdr).await.unwrap();
                        let op = hdr[0] & 0x0F;
                        let len = (hdr[1] & 0x7F) as usize;
                        assert!(len < 126);
                        let mut mask = [0u8; 4];
                        sock.read_exact(&mut mask).await.unwrap();
                        let mut payload = vec![0u8; len];
                        sock.read_exact(&mut payload).await.unwrap();
                        xor_mask_in_place(&mut payload, &mask);
                        (op, payload)
                    }

                    // Read obfuscated relay_init WS frame + one client request WS frame.
                    let (op1, init_payload) = read_masked_ws_frame(&mut sock).await;
                    assert_eq!(op1, OP_BINARY);
                    assert_eq!(init_payload.len(), 64);
                    let mut rev = [0u8; 48];
                    for i in 0..48 {
                        rev[i] = init_payload[8 + 47 - i];
                    }
                    let mut tg_enc = new_aes_ctr(&rev[..32], &rev[32..]);
                    let _ = read_masked_ws_frame(&mut sock).await;

                    let mut reply = Vec::new();
                    reply.extend_from_slice(&32u32.to_le_bytes());
                    reply.extend_from_slice(&[0x5Au8; 32]);
                    tg_enc.xor(&mut reply);
                    sock.write_all(&build_frame(OP_BINARY, &reply, false))
                        .await
                        .unwrap();
                    sock.write_all(&build_frame(OP_CLOSE, &[], false))
                        .await
                        .unwrap();
                    let _ = sock.flush().await;
                    let _ = sock.shutdown().await;
                });
            }
        });

        let prev_dc_opt = DC_OPT.read().clone();
        let prev_cf = CFPROXY_ENABLED.load(Ordering::Relaxed);
        let prev_tcp = TCP_FALLBACK_ENABLED.load(Ordering::Relaxed);
        let prev_workers = CF_WORKER_DOMAINS.read().clone();
        let prev_ws80_wifi = CF_WS80_WIFI.load(Ordering::Relaxed);
        let prev_domains = crate::balancer::BALANCER.read().get_domains_for_dc(203);
        let prev_fixture = crate::ws::LOOPBACK_FIXTURE.lock().clone();

        DC_OPT.write().clear();
        CFPROXY_ENABLED.store(true, Ordering::Relaxed);
        TCP_FALLBACK_ENABLED.store(false, Ordering::Relaxed);
        CF_WORKER_DOMAINS.write().clear();
        CF_WS80_WIFI.store(route_mode() == RouteMode::Manual, Ordering::Relaxed);
        let test_domains = if media {
            vec!["test.local".into()]
        } else {
            vec![
                "cf-a.co.uk".to_string(),
                "cf-b.co.uk".to_string(),
                "cf-c.co.uk".to_string(),
            ]
        };
        crate::balancer::BALANCER
            .write()
            .update_domains_list(&test_domains);
        for d in &test_domains {
            let host = format!("kws203.{d}");
            crate::cfproxy::seed_dns_cache_for_test(epoch, &host, "127.0.0.1");
            let host1 = format!("kws1.{d}");
            crate::cfproxy::seed_dns_cache_for_test(epoch, &host1, "127.0.0.1");
        }
        *crate::ws::LOOPBACK_FIXTURE.lock() = Some((
            port,
            Arc::new(
                rustls::ClientConfig::builder()
                    .with_root_certificates(rustls::RootCertStore::empty())
                    .with_no_client_auth(),
            ),
        ));

        struct Restore {
            dc_opt: HashMap<i32, String>,
            cf: bool,
            tcp: bool,
            workers: Vec<String>,
            ws80_wifi: bool,
            domains: Vec<String>,
            fixture: Option<(u16, Arc<rustls::ClientConfig>)>,
        }
        impl Drop for Restore {
            fn drop(&mut self) {
                *crate::ws::LOOPBACK_FIXTURE.lock() = self.fixture.take();
                *DC_OPT.write() = std::mem::take(&mut self.dc_opt);
                CFPROXY_ENABLED.store(self.cf, Ordering::Relaxed);
                TCP_FALLBACK_ENABLED.store(self.tcp, Ordering::Relaxed);
                *CF_WORKER_DOMAINS.write() = std::mem::take(&mut self.workers);
                CF_WS80_WIFI.store(self.ws80_wifi, Ordering::Relaxed);
                crate::balancer::BALANCER
                    .write()
                    .update_domains_list(&self.domains);
            }
        }
        let _restore = Restore {
            dc_opt: prev_dc_opt,
            cf: prev_cf,
            tcp: prev_tcp,
            workers: prev_workers,
            ws80_wifi: prev_ws80_wifi,
            domains: prev_domains,
            fixture: prev_fixture,
        };

        let secret = [0x33u8; 16];
        let cancel = CancellationToken::new();
        let pools = Arc::new(ProxyPools::new(cancel.clone()));
        let started = Instant::now();
        let (mut client, proxy) = tokio::io::duplex(16 * 1024);
        let (p_read, p_write) = tokio::io::split(proxy);
        let serve = tokio::spawn(
            trace::SESSION.scope(trace::Session::new(79002, 1), async move {
                serve_core(
                    &pools,
                    p_read,
                    p_write,
                    "cold-dc203-ws80".into(),
                    secret.to_vec(),
                    cancel,
                )
                .await;
            }),
        );

        let init = client_init(&secret, if media { -203 } else { 203 });
        let (_, mut up_enc, _) = decode_client_init(&init, &secret, false).unwrap();
        client.write_all(&init).await.unwrap();
        let mut req = Vec::with_capacity(36);
        req.extend_from_slice(&32u32.to_le_bytes());
        req.extend_from_slice(&[0x22u8; 32]);
        up_enc.xor(&mut req);
        client.write_all(&req).await.unwrap();

        let mut received = Vec::new();
        tokio::time::timeout(Duration::from_secs(7), client.read_to_end(&mut received))
            .await
            .expect("cold DC 203 with Wi-Fi WS/80 opt-in must fall back well under 7s instead of burning 10s+ across 2 CF TLS domains")
            .unwrap();
        serve.await.unwrap();
        let elapsed = started.elapsed();

        assert_eq!(received.len(), 36);
        eprintln!(
            "cold fallback network={net} media={media} elapsed_ms={}",
            elapsed.as_millis()
        );
        assert_eq!(ws80_accepts.load(Ordering::Relaxed), 1);
        // Only ONE CF TLS domain (base + 1 full-SNI retry = 2 TLS accepts) should be tried
        // before advancing to the opted-in CfWs80 fallback, NOT 2 CF TLS domains (4 TLS accepts).
        assert!(
            tls_accepts.load(Ordering::Relaxed) <= 2,
            "cold session must not burn a second CF TLS domain timeout when fallback remains; got {} TLS accepts in {:?}",
            tls_accepts.load(Ordering::Relaxed),
            elapsed
        );
        assert!(
            elapsed < Duration::from_secs(7),
            "cold DC 203 fallback took too long: {:?}",
            elapsed
        );
        server_task.abort();
    }

    #[tokio::test]
    async fn ws_pool_busy_preconnect_does_not_trigger_refill_backoff() {
        let _lock = crate::ws::LOOPBACK_TEST_LOCK.lock().await;
        let epoch = trace::change_network(1, 79101, true);
        let cancel = CancellationToken::new();
        let pool = Arc::new(WsPool::new(cancel));
        let slot = DcSlot { dc: 2, is_media: 0 };
        let state = pool.get_slot(slot).await;

        // Hold the per-host preconnect permit so `refill` hits `WsError::Busy` immediately.
        let host = "kws2.web.telegram.org";
        let _busy_permit = crate::dial::try_preconnect(host).expect("hold preconnect slot");

        pool.clone()
            .refill(
                slot,
                state,
                "127.0.0.1".to_string(),
                vec![host.to_string()],
                1,
            )
            .await;

        let failures = pool.refill_failures.lock().await;
        assert!(
            !failures.contains_key(&(epoch, slot)),
            "transient WsError::Busy during preconnect must not enter refill_failures backoff"
        );
    }

    #[test]
    fn ws_pool_reuse_max_age_covers_40s_chat_pause_under_telegram_60s_close() {
        const _: () = assert!(WS_POOL_REUSE_MAX_AGE >= 45.0 && WS_POOL_REUSE_MAX_AGE <= 55.0);
        let pause_40s = std::hint::black_box(40.0_f64);
        let telegram_idle_close_60s = std::hint::black_box(60.0_f64);
        assert!(
            pause_40s < WS_POOL_REUSE_MAX_AGE && WS_POOL_REUSE_MAX_AGE < telegram_idle_close_60s,
            "WS_POOL_REUSE_MAX_AGE ({WS_POOL_REUSE_MAX_AGE}) must cover 40s chat pauses and stay safely below Telegram's 60s idle server close"
        );
    }

    #[tokio::test]
    async fn ws_pool_stale_pooled_relay_init_write_failure_retries_fresh_direct_wss_without_dropping_client(
    ) {
        use rustls_pki_types::{CertificateDer, PrivateKeyDer};

        let _lock = crate::ws::LOOPBACK_TEST_LOCK.lock().await;

        let host = "kws2.web.telegram.org";
        let cert = rcgen::generate_simple_self_signed(vec![host.to_string()]).unwrap();
        let cert_der = CertificateDer::from(cert.cert.der().to_vec());
        let key_der = PrivateKeyDer::try_from(cert.key_pair.serialize_der()).unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let server_cfg = Arc::new(
            rustls::ServerConfig::builder_with_provider(provider.clone())
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(vec![cert_der.clone()], key_der)
                .unwrap(),
        );
        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert_der).unwrap();
        let client_cfg = Arc::new(
            rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_root_certificates(roots)
                .with_no_client_auth(),
        );

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let fresh_accepts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let fresh_accepts_srv = Arc::clone(&fresh_accepts);
        let server_task = tokio::spawn(async move {
            let Ok((tcp, _)) = listener.accept().await else {
                return;
            };
            fresh_accepts_srv.fetch_add(1, Ordering::Relaxed);
            let start =
                tokio_rustls::LazyConfigAcceptor::new(rustls::server::Acceptor::default(), tcp)
                    .await
                    .unwrap();
            let mut tls = start.into_stream(server_cfg).await.unwrap();
            let mut req_buf = [0u8; 2048];
            let n = tls.read(&mut req_buf).await.unwrap();
            let req = String::from_utf8_lossy(&req_buf[..n]);
            let key = req
                .lines()
                .find_map(|l| {
                    l.strip_prefix("Sec-WebSocket-Key: ")
                        .map(|v| v.trim().to_string())
                })
                .unwrap();
            let accept = crate::ws::expected_ws_accept(&key);
            let resp = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\nSec-WebSocket-Protocol: binary\r\n\r\n"
            );
            tls.write_all(resp.as_bytes()).await.unwrap();
            tls.flush().await.unwrap();

            // Read fresh 64-byte relay_init frame.
            let mut hdr = [0u8; 2];
            tls.read_exact(&mut hdr).await.unwrap();
            let len = (hdr[1] & 0x7f) as usize;
            let mut mask = [0u8; 4];
            tls.read_exact(&mut mask).await.unwrap();
            let mut init = vec![0u8; len];
            tls.read_exact(&mut init).await.unwrap();
            for (i, b) in init.iter_mut().enumerate() {
                *b ^= mask[i % 4];
            }
            assert_eq!(init.len(), 64);

            let mut rev = [0u8; 48];
            for i in 0..48 {
                rev[i] = init[8 + 47 - i];
            }
            let mut enc = new_aes_ctr(&rev[..32], &rev[32..]);
            let mut reply = Vec::with_capacity(40);
            reply.extend_from_slice(&36u32.to_le_bytes());
            reply.extend_from_slice(&[0x5Au8; 36]);
            enc.xor(&mut reply);
            tls.write_all(&build_frame(OP_BINARY, &reply, false))
                .await
                .unwrap();
            tls.write_all(&build_frame(OP_CLOSE, &[], false))
                .await
                .unwrap();
            tls.flush().await.unwrap();
        });

        let prev_dc_opt = DC_OPT.read().clone();
        let prev_cf = CFPROXY_ENABLED.swap(false, Ordering::Relaxed);
        let prev_tcp = TCP_FALLBACK_ENABLED.swap(false, Ordering::Relaxed);
        let prev_workers = CF_WORKER_DOMAINS.read().clone();
        let epoch = trace::change_network(1, 79102, true);
        let mut map = HashMap::new();
        map.insert(2, "127.0.0.1".to_string());
        *DC_OPT.write() = map;
        *CF_WORKER_DOMAINS.write() = Vec::new();
        *crate::ws::LOOPBACK_FIXTURE.lock() = Some((addr.port(), client_cfg));

        struct Restore {
            dc_opt: HashMap<i32, String>,
            cf: bool,
            tcp: bool,
            workers: Vec<String>,
        }
        impl Drop for Restore {
            fn drop(&mut self) {
                *crate::ws::LOOPBACK_FIXTURE.lock() = None;
                *DC_OPT.write() = std::mem::take(&mut self.dc_opt);
                CFPROXY_ENABLED.store(self.cf, Ordering::Relaxed);
                TCP_FALLBACK_ENABLED.store(self.tcp, Ordering::Relaxed);
                *CF_WORKER_DOMAINS.write() = std::mem::take(&mut self.workers);
            }
        }
        let _restore = Restore {
            dc_opt: prev_dc_opt,
            cf: prev_cf,
            tcp: prev_tcp,
            workers: prev_workers,
        };

        let cancel = CancellationToken::new();
        let pools = Arc::new(ProxyPools::new(cancel.clone()));
        let (mut stale_pooled, _stale_peer) = crate::ws::tests::loopback_ws().await;
        stale_pooled.peer_domain = host.to_string();
        stale_pooled.secure = true;
        stale_pooled.network = epoch;
        stale_pooled.fail_next_send.store(true, Ordering::SeqCst);

        let slot = DcSlot { dc: 2, is_media: 0 };
        let state = pools.ws.get_slot(slot).await;
        state.queue.lock().await.push_back(PoolEntry {
            ws: stale_pooled,
            created: now_monotonic(),
        });

        let secret = [0x66u8; 16];
        let (mut client, proxy) = tokio::io::duplex(16 * 1024);
        let (p_read, p_write) = tokio::io::split(proxy);
        let serve = tokio::spawn(
            trace::SESSION.scope(trace::Session::new(79102, 1), async move {
                serve_core(
                    &pools,
                    p_read,
                    p_write,
                    "pooled-init-retry".into(),
                    secret.to_vec(),
                    cancel,
                )
                .await;
            }),
        );

        let init = client_init(&secret, 2);
        let (_, mut up_enc, _) = decode_client_init(&init, &secret, false).unwrap();
        client.write_all(&init).await.unwrap();
        let mut req = Vec::with_capacity(36);
        req.extend_from_slice(&32u32.to_le_bytes());
        req.extend_from_slice(&[0x33u8; 32]);
        up_enc.xor(&mut req);
        client.write_all(&req).await.unwrap();

        let mut received = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), client.read_to_end(&mut received))
            .await
            .expect("client must receive response after pooled relay_init redial")
            .unwrap();
        serve.await.unwrap();
        server_task.abort();

        assert_eq!(
            fresh_accepts.load(Ordering::Relaxed),
            1,
            "failed relay_init on a pooled socket must transparently redial fresh DirectWss"
        );
        assert_eq!(
            received.len(),
            40,
            "Telegram client must receive full response without being dropped"
        );
    }

    #[tokio::test]
    async fn ws_pool_active_slot_replenishes_on_rotation_while_unused_slot_stays_quiet() {
        let _lock = crate::ws::LOOPBACK_TEST_LOCK.lock().await;
        let epoch = trace::change_network(1, 79103, true);
        let cancel = CancellationToken::new();
        let pool = Arc::new(WsPool::new(cancel));
        let slot = DcSlot { dc: 2, is_media: 0 };
        let state = pool.get_slot(slot).await;
        *state.last_refill_spec.lock().await = Some((
            SHARED_DIRECT_WSS_IP.to_string(),
            vec!["kws2.web.telegram.org".to_string()],
        ));

        let now = now_monotonic();
        // 1. Unused slot (warmed at startup, never checked out via `get()`) stays quiet.
        assert_eq!(
            pool.should_replenish_after_rotation(slot, now, epoch).await,
            None,
            "unused slot must not churn background refills after expiry"
        );

        // 2. Actively used slot within WS_POOL_ACTIVE_REFILL_WINDOW replenishes.
        *state.last_used.lock().await = Some((epoch, now - 45.0));
        let spec = pool.should_replenish_after_rotation(slot, now, epoch).await;
        assert_eq!(
            spec,
            Some((
                SHARED_DIRECT_WSS_IP.to_string(),
                vec!["kws2.web.telegram.org".to_string()],
            )),
            "recently active slot must replenish after TTL rotation"
        );

        // 3. Past WS_POOL_ACTIVE_REFILL_WINDOW (e.g. phone idle > 5 min) stops rotating.
        assert_eq!(
            pool.should_replenish_after_rotation(
                slot,
                now + WS_POOL_ACTIVE_REFILL_WINDOW + 1.0,
                epoch,
            )
            .await,
            None,
            "idle slot past active window must stop replenishing to save battery"
        );

        // 4. Stale network epoch stops replenishing immediately.
        assert_eq!(
            pool.should_replenish_after_rotation(slot, now, epoch + 8)
                .await,
            None,
            "slot from prior network epoch must not replenish in new epoch"
        );
    }

    #[tokio::test]
    async fn sibling_session_waits_for_probing_route_and_succeeds_after_probe_promotes() {
        use rustls_pki_types::{CertificateDer, PrivateKeyDer};

        let _lock = crate::ws::LOOPBACK_TEST_LOCK.lock().await;

        let host = "kws2.web.telegram.org";
        let cert = rcgen::generate_simple_self_signed(vec![host.to_string()]).unwrap();
        let cert_der = CertificateDer::from(cert.cert.der().to_vec());
        let key_der = PrivateKeyDer::try_from(cert.key_pair.serialize_der()).unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let server_cfg = Arc::new(
            rustls::ServerConfig::builder_with_provider(provider.clone())
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(vec![cert_der.clone()], key_der)
                .unwrap(),
        );
        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert_der).unwrap();
        let client_cfg = Arc::new(
            rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_root_certificates(roots)
                .with_no_client_auth(),
        );

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let Ok((tcp, _)) = listener.accept().await else {
                return;
            };
            let start =
                tokio_rustls::LazyConfigAcceptor::new(rustls::server::Acceptor::default(), tcp)
                    .await
                    .unwrap();
            let mut tls = start.into_stream(server_cfg).await.unwrap();
            let mut req_buf = [0u8; 2048];
            let n = tls.read(&mut req_buf).await.unwrap();
            let req = String::from_utf8_lossy(&req_buf[..n]);
            let key = req
                .lines()
                .find_map(|l| {
                    l.strip_prefix("Sec-WebSocket-Key: ")
                        .map(|v| v.trim().to_string())
                })
                .unwrap();
            let accept = crate::ws::expected_ws_accept(&key);
            let resp = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\nSec-WebSocket-Protocol: binary\r\n\r\n"
            );
            tls.write_all(resp.as_bytes()).await.unwrap();
            tls.flush().await.unwrap();

            let mut hdr = [0u8; 2];
            tls.read_exact(&mut hdr).await.unwrap();
            let len = (hdr[1] & 0x7f) as usize;
            let mut mask = [0u8; 4];
            tls.read_exact(&mut mask).await.unwrap();
            let mut init = vec![0u8; len];
            tls.read_exact(&mut init).await.unwrap();
            for (i, b) in init.iter_mut().enumerate() {
                *b ^= mask[i % 4];
            }

            let mut rev = [0u8; 48];
            for i in 0..48 {
                rev[i] = init[8 + 47 - i];
            }
            let mut enc = new_aes_ctr(&rev[..32], &rev[32..]);
            let mut reply = Vec::with_capacity(40);
            reply.extend_from_slice(&36u32.to_le_bytes());
            reply.extend_from_slice(&[0x77u8; 36]);
            enc.xor(&mut reply);
            tls.write_all(&build_frame(OP_BINARY, &reply, false))
                .await
                .unwrap();
            tls.write_all(&build_frame(OP_CLOSE, &[], false))
                .await
                .unwrap();
            tls.flush().await.unwrap();
        });

        let prev_dc_opt = DC_OPT.read().clone();
        let prev_cf = CFPROXY_ENABLED.swap(false, Ordering::Relaxed);
        let prev_tcp = TCP_FALLBACK_ENABLED.swap(false, Ordering::Relaxed);
        let prev_workers = CF_WORKER_DOMAINS.read().clone();
        let epoch = trace::change_network(1, 79201, true);
        let mut map = HashMap::new();
        map.insert(2, "127.0.0.1".to_string());
        *DC_OPT.write() = map;
        *CF_WORKER_DOMAINS.write() = Vec::new();
        *crate::ws::LOOPBACK_FIXTURE.lock() = Some((addr.port(), client_cfg));

        struct Restore {
            dc_opt: HashMap<i32, String>,
            cf: bool,
            tcp: bool,
            workers: Vec<String>,
        }
        impl Drop for Restore {
            fn drop(&mut self) {
                *crate::ws::LOOPBACK_FIXTURE.lock() = None;
                *DC_OPT.write() = std::mem::take(&mut self.dc_opt);
                CFPROXY_ENABLED.store(self.cf, Ordering::Relaxed);
                TCP_FALLBACK_ENABLED.store(self.tcp, Ordering::Relaxed);
                *CF_WORKER_DOMAINS.write() = std::mem::take(&mut self.workers);
            }
        }
        let _restore = Restore {
            dc_opt: prev_dc_opt,
            cf: prev_cf,
            tcp: prev_tcp,
            workers: prev_workers,
        };

        let cancel = CancellationToken::new();
        let pools = Arc::new(ProxyPools::new(cancel.clone()));
        let scope = Scope {
            epoch,
            dc: DcKey::new(2, false, false),
        };
        let direct_cand = Candidate::new(
            Route::DirectWss,
            host.to_string(),
            "127.0.0.1".to_string(),
            true,
        );

        // Put DirectWss into active Probing via a genuine RouteUse probe slot.
        pools
            .routes
            .lock()
            .mark_probation_for_test(scope, &direct_cand);
        let pools_for_probe = Arc::clone(&pools);
        let probe_cand = direct_cand.clone();
        let (probe_started_tx, probe_started_rx) = tokio::sync::oneshot::channel();
        let probe_task = tokio::spawn(async move {
            let mut probe_use = RouteUse::start(&pools_for_probe.routes, scope, &probe_cand)
                .expect("probe must acquire half-open probe slot");
            let _ = probe_started_tx.send(());
            // Promote after 80ms — before the sibling's 200ms busy retry wakes up.
            tokio::time::sleep(Duration::from_millis(80)).await;
            probe_use.observe(Evidence::ProtocolResponse, None);
        });
        probe_started_rx.await.unwrap();

        let secret = [0x88u8; 16];
        let (mut client, proxy) = tokio::io::duplex(16 * 1024);
        let (p_read, p_write) = tokio::io::split(proxy);
        let serve = tokio::spawn(
            trace::SESSION.scope(trace::Session::new(79201, 2), async move {
                serve_core(
                    &pools,
                    p_read,
                    p_write,
                    "probing-sibling".into(),
                    secret.to_vec(),
                    cancel,
                )
                .await;
            }),
        );

        let init = client_init(&secret, 2);
        let (_, mut up_enc, _) = decode_client_init(&init, &secret, false).unwrap();
        client.write_all(&init).await.unwrap();
        let mut req = Vec::with_capacity(36);
        req.extend_from_slice(&32u32.to_le_bytes());
        req.extend_from_slice(&[0x44u8; 32]);
        up_enc.xor(&mut req);
        client.write_all(&req).await.unwrap();

        let mut received = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), client.read_to_end(&mut received))
            .await
            .expect("sibling session must finish promptly")
            .unwrap();
        serve.await.unwrap();
        probe_task.await.unwrap();
        server_task.abort();

        assert_eq!(
            received.len(),
            40,
            "sibling session hitting SkipReason::RouteProbing must wait in busy_indices and succeed after probe promotes"
        );
    }
}

pub fn parse_cidr_pool(cidrs_str: &str) -> HashMap<i32, String> {
    let mut result = HashMap::new();
    if cidrs_str.trim().is_empty() {
        return result;
    }
    for pair in cidrs_str.split(',') {
        let Some((dc, ip)) = pair.split_once(':') else {
            continue;
        };
        let ip = ip.trim();
        let ip = ip
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(ip);
        if let (Ok(dc), Ok(ip)) = (dc.trim().parse::<i32>(), ip.parse::<std::net::IpAddr>()) {
            result.insert(dc, ip.to_string());
        }
    }
    result
}
