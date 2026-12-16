use crate::config::DcKey;
use crate::config::{automatic_order, offers_ws_reserve, route_mode, RouteMode};
use crate::trace::Route;
use parking_lot::Mutex;
use rand::Rng;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const CACHE_TTL: u64 = 12 * 60 * 60;
const MAX_HINTS: usize = 64;
const MAX_ROUTES: usize = 256;
pub(crate) const TLS_PROBE_INTERVAL: Duration = Duration::from_secs(120);
const MAX_BREAKERS: usize = 256;
/// Maximum breaker entries a single `(epoch, dc, is_media, is_test)` scope may occupy,
/// preventing any single failing DC/role from monopolizing the global `MAX_BREAKERS` table.
const MAX_BREAKERS_PER_SCOPE: usize = 32;
/// Compact records that keep an evicted breaker's cooldown deadline alive.
/// Fair admission may reuse a breaker slot, but it must not shorten the original backoff.
const MAX_COOLDOWN_TOMBSTONES: usize = 64;
static CACHE_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
static CACHE_IO: Mutex<()> = Mutex::new(());
static NETWORK_ID: Mutex<(u64, u64)> = Mutex::new((0, 0));

pub(crate) fn set_cache_dir(path: PathBuf) {
    *CACHE_DIR.lock() = Some(path);
}

pub(crate) fn set_network_identity(epoch: u64, identity: u64) {
    *NETWORK_ID.lock() = (epoch, identity);
}

fn network_identity(epoch: u64) -> u64 {
    let (observed, identity) = *NETWORK_ID.lock();
    if observed == epoch {
        identity
    } else {
        0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(crate) struct Scope {
    pub epoch: u64,
    pub dc: DcKey,
}

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub(crate) struct Candidate {
    pub kind: Route,
    pub host: String,
    pub target: String,
    pub secure: bool,
}

impl Candidate {
    pub(crate) fn new(kind: Route, host: String, target: String, secure: bool) -> Self {
        Self {
            kind,
            host,
            target,
            secure,
        }
    }

    fn cacheable(&self) -> bool {
        self.kind == Route::DirectWss
            && self.secure
            && self.host.ends_with(".web.telegram.org")
            && self.target == crate::proxy::SHARED_DIRECT_WSS_IP
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Evidence {
    Reachable,
    TransportVerified,
    ProtocolResponse,
    ReplyLatency(u32),
    // Delivered-byte threshold. This does not certify session duration.
    Sustained,
    InvalidEnvelope,
    DialFailure,
    NetworkDialFailure,
    PeerFailure,
    ResponseTimeout,
    TransportError(i32),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum State {
    Unknown,
    Probing,
    Healthy,
    Degraded,
    Cooldown,
    Unavailable,
}

/// Only comparable responses count. A single slow request or a different
/// address cannot demote a healthy route. A hold changes ordering only.
const SLOW_REPLY_MS: u32 = 3000;
const SLOW_WINDOW: Duration = Duration::from_secs(90);
const SLOW_COUNT: u8 = 3;
#[derive(Default)]
pub(crate) struct ResponseQuality {
    peer: Option<SocketAddr>,
    last: Option<Instant>,
    slow: u8,
    hold: Option<Instant>,
    latency_ms: Option<u32>,
}
impl ResponseQuality {
    fn degraded(&self, now: Instant) -> bool {
        self.hold.is_some_and(|until| now < until) || self.slow >= SLOW_COUNT
    }
    pub(crate) fn observe(
        &mut self,
        peer: Option<SocketAddr>,
        ms: u32,
        now: Instant,
        tenure: Duration,
    ) -> bool {
        let before = self.degraded(now);
        if self.peer != peer
            || self
                .last
                .is_none_or(|t| now.saturating_duration_since(t) > SLOW_WINDOW)
        {
            self.slow = 0;
            self.hold = None;
        }
        self.peer = peer;
        self.last = Some(now);
        self.latency_ms = Some(ms);
        self.slow = if ms >= SLOW_REPLY_MS {
            self.slow.saturating_add(1)
        } else {
            0
        };
        if self.slow == SLOW_COUNT {
            self.hold = Some(now + tenure);
        }
        !before && self.degraded(now)
    }
}

struct Health {
    quality: ResponseQuality,
    cf_timeout: Option<Instant>,

    failures: u8,
    last_failure: Option<Instant>,
    direct_dial_failures: Option<(Instant, u8)>,
    cooldown: Option<Instant>,
    probation: bool,
    probing: bool,
    response: bool,
    last_protocol_response_at: Option<Instant>,
    sustained: u8,
    verified: bool,
    latency_ms: Option<u32>,
    endpoints: HashMap<SocketAddr, Evidence>,
    updated: Instant,
}

impl Health {
    fn new(now: Instant) -> Self {
        Self {
            failures: 0,
            quality: ResponseQuality::default(),
            cf_timeout: None,
            last_failure: None,
            direct_dial_failures: None,
            cooldown: None,
            probation: false,
            probing: false,
            response: false,
            last_protocol_response_at: None,
            sustained: 0,
            verified: false,
            latency_ms: None,
            endpoints: HashMap::new(),
            updated: now,
        }
    }

    fn has_fresh_protocol_response(&self, now: Instant, ttl: Duration) -> bool {
        self.response
            && !self.probation
            && !self.quality.degraded(now)
            && self
                .last_protocol_response_at
                .is_some_and(|at| now.saturating_duration_since(at) <= ttl)
    }

    fn state(&self, now: Instant) -> State {
        match self.cooldown {
            Some(until) if until > now && self.failures >= 5 => State::Unavailable,
            Some(until) if until > now => State::Cooldown,
            _ if self.probing => State::Probing,
            _ if self.failures > 0 || self.probation || self.quality.degraded(now) => {
                State::Degraded
            }
            _ if self.response => State::Healthy,
            _ => State::Unknown,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Policy {
    pub failures_before_cooldown: u8,
    pub failure_window: Duration,
    pub initial_backoff: Duration,
    pub max_backoff: Duration,
    pub min_tenure: Duration,
    pub preference_ttl: Duration,
    pub score_margin: u8,
    pub jitter_ms: u64,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            failures_before_cooldown: 2,
            failure_window: Duration::from_secs(30),
            initial_backoff: Duration::from_secs(3),
            max_backoff: Duration::from_secs(45),
            min_tenure: Duration::from_secs(20),
            preference_ttl: Duration::from_secs(15 * 60),
            score_margin: 2,
            jitter_ms: 400,
        }
    }
}

#[derive(Clone)]
struct Preferred {
    candidate: Candidate,
    since: Instant,
    evidence: Instant,
}

#[derive(Clone, Serialize, Deserialize)]
struct Hint {
    network: u64,
    dc: i32,
    media: bool,
    host: String,
    valid_until: u64,
}

#[derive(Serialize, Deserialize)]
struct StoredHints {
    version: u32,
    hints: Vec<Hint>,
}

fn unix_time() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub(crate) fn unix_time_for_probe() -> u64 {
    unix_time()
}

fn read_hints(path: &std::path::Path, now: u64) -> Vec<Hint> {
    use std::io::Read;
    let mut bytes = Vec::new();
    let Ok(file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    if file.take(32 * 1024).read_to_end(&mut bytes).is_err() {
        return Vec::new();
    }
    serde_json::from_slice::<StoredHints>(&bytes)
        .ok()
        .filter(|cache| cache.version == 1)
        .map(|cache| {
            cache
                .hints
                .into_iter()
                .filter(|hint| {
                    hint.valid_until > now
                        && hint.valid_until <= now + CACHE_TTL
                        && hint.host == crate::proxy::direct_ws_host(hint.dc, hint.media)
                })
                .take(MAX_HINTS)
                .collect()
        })
        .unwrap_or_default()
}

fn flush_hint_snapshot(path: PathBuf, pending: &Mutex<Option<Vec<Hint>>>) {
    let _guard = CACHE_IO.lock();
    let Some(hints) = pending.lock().take() else {
        return;
    };
    let tmp = path.with_extension("tmp");
    if let Ok(data) = serde_json::to_vec(&StoredHints { version: 1, hints }) {
        if std::fs::write(&tmp, data).is_ok() {
            let _ = std::fs::rename(tmp, path);
        }
    }
}

const FAMILY_THRESHOLD: u8 = 4;
const FAMILY_HEALTHY_MAX_IN_FLIGHT: u8 = 8;
const FAMILY_BACKOFF: Duration = Duration::from_secs(4);
const CF_TLS_EPOCH_COOLDOWN_INITIAL: Duration = Duration::from_secs(30);
const CF_TLS_EPOCH_COOLDOWN_MAX: Duration = Duration::from_secs(120);
const MAX_CF_TLS_TIMEOUT_DOMAINS: usize = 32;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CfTlsEpochGate {
    Allow,
    HalfOpenProbe,
    Cooling,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum FailureClass {
    #[default]
    None,
    Timeout,
    Dns,
    Tcp,
    Tls,
    Websocket,
    Transport,
    Other,
}

impl FailureClass {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Timeout => "timeout",
            Self::Dns => "dns",
            Self::Tcp => "tcp",
            Self::Tls => "tls",
            Self::Websocket => "websocket",
            Self::Transport => "transport",
            Self::Other => "other",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
struct BreakerKey {
    scope: Scope,
    kind: Route,
    endpoint: String,
    secure: bool,
}

#[derive(Clone, Copy, Debug)]
struct Family {
    consecutive: u8,
    open_until: Option<Instant>,
    in_flight: u8,
    last_failure: FailureClass,
    updated: Instant,
    generation: u64,
}

impl Family {
    fn new(now: Instant, generation: u64) -> Self {
        Self {
            consecutive: 0,
            open_until: None,
            in_flight: 0,
            last_failure: FailureClass::None,
            updated: now,
            generation,
        }
    }

    fn is_active(&self, now: Instant) -> bool {
        self.in_flight > 0 || self.open_until.is_some_and(|until| until > now)
    }
}

/// Preserves the cooldown of a breaker whose slot was reused for a different key.
/// The stored generation is the evicted attempt. A later admission receives a new
/// generation, so a late finish of this one cannot mutate the restored breaker.
#[derive(Clone, Copy, Debug)]
struct CooldownTombstone {
    open_until: Instant,
    consecutive: u8,
    last_failure: FailureClass,
    generation: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FamilyAttempt {
    Dial,
    Probe,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SkipReason {
    NetworkChanged,
    RouteCooling,
    RouteProbing,
    FamilyCooling,
    FamilyBudget,
}

#[derive(Clone)]
struct ExhaustedEntry {
    at: Instant,
    reason: &'static str,
    candidates: usize,
    attempts: u32,
}

pub(crate) struct Manager {
    policy: Policy,
    health: HashMap<(Scope, Candidate), Health>,
    preferred: HashMap<Scope, Preferred>,
    hints: Vec<Hint>,
    path: Option<PathBuf>,
    pending_hint_write: Arc<Mutex<Option<Vec<Hint>>>>,
    next_retry: Option<(u64, Instant)>,
    last_payload: Option<(u64, Instant)>,
    changes: VecDeque<(u64, serde_json::Value)>,
    family: HashMap<BreakerKey, Family>,
    cooldown_tombstones: HashMap<BreakerKey, CooldownTombstone>,
    next_breaker_generation: u64,
    exhausted: HashMap<Scope, ExhaustedEntry>,
    tls_probe_at: HashMap<Scope, (Instant, Candidate)>,
    cf_tls_timeout_epoch: u64,
    cf_tls_timeout_domains: HashMap<String, Instant>,
    cf_tls_cooldown_until: Option<Instant>,
    cf_tls_probing: bool,
    cf_tls_cooldown_steps: u8,
}

impl Default for Manager {
    fn default() -> Self {
        let path = CACHE_DIR
            .lock()
            .as_ref()
            .map(|dir| dir.join("route-preferences-v1.json"));
        let hints = path
            .as_ref()
            .map(|path| read_hints(path, unix_time()))
            .unwrap_or_default();
        Self {
            hints,
            path,
            family: HashMap::new(),
            cooldown_tombstones: HashMap::new(),
            next_breaker_generation: 1,
            exhausted: HashMap::new(),
            tls_probe_at: HashMap::new(),
            cf_tls_timeout_epoch: 0,
            cf_tls_timeout_domains: HashMap::new(),
            cf_tls_cooldown_until: None,
            cf_tls_probing: false,
            cf_tls_cooldown_steps: 0,
            ..Self::with_policy(Policy::default())
        }
    }
}

impl Manager {
    fn with_policy(policy: Policy) -> Self {
        Self {
            policy,
            health: HashMap::new(),
            preferred: HashMap::new(),
            hints: Vec::new(),
            path: None,
            pending_hint_write: Arc::default(),
            next_retry: None,
            last_payload: None,
            changes: VecDeque::new(),
            family: HashMap::new(),
            cooldown_tombstones: HashMap::new(),
            next_breaker_generation: 1,
            exhausted: HashMap::new(),
            tls_probe_at: HashMap::new(),
            cf_tls_timeout_epoch: 0,
            cf_tls_timeout_domains: HashMap::new(),
            cf_tls_cooldown_until: None,
            cf_tls_probing: false,
            cf_tls_cooldown_steps: 0,
        }
    }

    pub(crate) fn order(
        &mut self,
        scope: Scope,
        candidates: &mut [Candidate],
        now: Instant,
        automatic: bool,
    ) {
        // A reconnected network starts with fresh counters, even if it has a saved hint.
        self.health.retain(|(key, _), state| {
            key.epoch == scope.epoch
                && (state.probing
                    || now.saturating_duration_since(state.updated) <= self.policy.preference_ttl)
        });
        self.preferred.retain(|key, pref| {
            key.epoch == scope.epoch
                && now.saturating_duration_since(pref.evidence) <= self.policy.preference_ttl
        });
        self.changes.retain(|(epoch, _)| *epoch == scope.epoch);
        self.prune_breakers(scope.epoch, now);
        self.exhausted.retain(|key, entry| {
            key.epoch == scope.epoch
                && now.saturating_duration_since(entry.at) <= Duration::from_secs(60)
        });
        if !automatic {
            return;
        }

        if route_mode() != RouteMode::Manual {
            let tls_unavailable = self.scope_tls_failing(scope, candidates, now);
            let preferred = self.preferred.get(&scope).map(|p| &p.candidate);
            // Stable sorting preserves configured order within each tier. Never
            // compare handshake times across transports. An available verified
            // TLS route outranks WS/80 even when that route had a faster dial.
            candidates.sort_by_cached_key(|c| {
                let h = self.health.get(&(scope, c.clone()));
                let proven = h.is_some_and(|h| {
                    h.has_fresh_protocol_response(now, self.policy.preference_ttl)
                });
                let slow = h.is_some_and(|h| h.quality.degraded(now));
                let failed = h.is_some_and(|h| h.failures > 0 || h.probation);
                let rank = match (c.secure, proven) {
                    (true, true) => 0,
                    (false, true) if tls_unavailable => 1,
                    (true, _) if slow => 5,
                    (true, _) if failed => 3,
                    (true, _) => 2,
                    (false, _) if c.kind == Route::Tcp => 6,
                    _ => 4,
                };
                (
                    rank,
                    c.kind == Route::Tcp,
                    preferred != Some(c),
                    failed,
                    slow,
                )
            });
            return;
        }
        let net_kind = crate::trace::NetworkKind::from_epoch(scope.epoch);
        let wifi_ws80_opt_in = net_kind == crate::trace::NetworkKind::Wifi
            && crate::config::CF_WS80_WIFI.load(std::sync::atomic::Ordering::Relaxed);
        if let Some(first) = candidates
            .iter()
            .position(|candidate| candidate.kind == Route::CfWss)
        {
            let count = candidates[first..]
                .iter()
                .take_while(|candidate| candidate.kind == Route::CfWss)
                .count();
            candidates[first..first + count].sort_by_cached_key(|candidate| {
                let mut usable = false;
                let mut degraded = false;
                let mut best_latency_ms = u32::MAX;
                let mut last_attempt: Option<Instant> = None;
                for ((key, seen), state) in &self.health {
                    // Rank only the exact route context. A main proof must not
                    // raise the same host for media, another endpoint, or another epoch.
                    // Cellular WS/80 promotion of a degraded DirectWss stays in the
                    // later direct-degraded policy and is not decided here.
                    if key.epoch == scope.epoch
                        && key.dc == scope.dc
                        && seen.kind == Route::CfWss
                        && seen.host.eq_ignore_ascii_case(&candidate.host)
                        && seen.target == candidate.target
                        && seen.secure == candidate.secure
                    {
                        // For plaintext WS/80, only fresh confirmed MTProto protocol responses
                        // (tracked separately from HTTP 101 / Reachable) establish usability.
                        let confirmed = if candidate.secure {
                            (state.verified
                                && !state.probation
                                && now.saturating_duration_since(state.updated)
                                    <= self.policy.preference_ttl)
                                || state
                                    .has_fresh_protocol_response(now, self.policy.preference_ttl)
                        } else {
                            state.has_fresh_protocol_response(now, self.policy.preference_ttl)
                        };
                        if confirmed {
                            usable = true;
                            if let Some(ms) = state.latency_ms {
                                best_latency_ms = best_latency_ms.min(ms);
                            }
                        } else if state.failures > 0 || state.probation {
                            degraded = true;
                        }
                        last_attempt = Some(
                            last_attempt.map_or(state.updated, |prev| prev.max(state.updated)),
                        );
                    }
                }
                (
                    !usable,
                    !candidate.secure && !usable,
                    !usable && degraded,
                    best_latency_ms,
                    last_attempt,
                )
            });
        }

        // Wi-Fi opt-in WS/80 priority:
        // When the user explicitly opted into Wi-Fi WS/80, and TLS/443 is known-failing
        // for THIS EXACT (epoch, signed DC, role, test), prioritize a freshly confirmed
        // WS/80 candidate for THIS EXACT scope ahead of failing TLS/443 so warm
        // connections avoid repeating ~5-6s TLS timeouts.
        // Never sums across different DCs, never carries across network epochs, and
        // never disables TLS for DirectWss or HTTP/2.
        if let Some(ws80_idx) = candidates
            .iter()
            .position(|c| wifi_ws80_opt_in && self.has_fresh_fallback_proof(scope, c, now))
        {
            // A verified recovery outranks both the old plaintext preference
            // and an earlier, still broken Direct route on the next connection.
            if let Some(tls_idx) = candidates.iter().position(|candidate| {
                candidate.secure
                    && candidate.kind != Route::Tcp
                    && self
                        .health
                        .get(&(scope, candidate.clone()))
                        .is_some_and(|state| {
                            state.has_fresh_protocol_response(now, self.policy.preference_ttl)
                        })
            }) {
                candidates[..=tls_idx].rotate_right(1);
                return;
            }
            if self.scope_tls_failing(scope, candidates, now) {
                candidates[..=ws80_idx].rotate_right(1);
                return;
            }
        }

        let identity = network_identity(scope.epoch);
        let hint_host = self
            .hints
            .iter()
            .find(|hint| {
                hint.network == identity
                    && identity != 0
                    && hint.dc == scope.dc.dc
                    && hint.media == (scope.dc.is_media != 0)
                    && scope.dc.is_test == 0
                    && hint.valid_until > unix_time()
            })
            .map(|hint| hint.host.as_str());
        let preferred = self.preferred.get(&scope).map(|pref| &pref.candidate);
        let mut direct = candidates
            .iter()
            .filter(|candidate| candidate.kind == Route::DirectWss);
        let direct_cooling = direct
            .next()
            .is_some_and(|candidate| self.direct_dial_cooling(scope, candidate, now))
            && direct.all(|candidate| self.direct_dial_cooling(scope, candidate, now));
        if direct_cooling {
            let eligible = |candidate: &Candidate| {
                matches!(candidate.kind, Route::CfWss | Route::WorkerWss)
                    && self
                        .health
                        .get(&(scope, candidate.clone()))
                        .is_some_and(|state| {
                            state.has_fresh_protocol_response(now, self.policy.preference_ttl)
                        })
            };
            let index = candidates
                .iter()
                .position(|candidate| preferred == Some(candidate) && eligible(candidate))
                .or_else(|| candidates.iter().position(eligible));
            if let Some(index) = index {
                candidates[..=index].rotate_right(1);
                return;
            }
        }

        let index = candidates
            .iter()
            .position(|candidate| preferred == Some(candidate))
            .or_else(|| {
                candidates.iter().position(|candidate| {
                    candidate.cacheable() && hint_host == Some(candidate.host.as_str())
                })
            });
        if let Some(index) = index {
            let kind = candidates[index].kind;
            let first = candidates[..index]
                .iter()
                .rposition(|candidate| candidate.kind != kind)
                .map_or(0, |previous| previous + 1);
            candidates[first..=index].rotate_right(1);
        }
    }

    /// Direct and known-good WSS go first for media. Try a protocol-verified
    /// HTTP/2 lane before unknown CF edges and plaintext fallback. Failed or
    /// persistently slow Direct paths cannot keep displacing a working lane.
    pub(crate) fn h2_position(
        &self,
        scope: Scope,
        candidates: &[Candidate],
        now: Instant,
    ) -> usize {
        if route_mode() == RouteMode::Manual {
            return 0;
        }
        candidates
            .iter()
            .take_while(|c| {
                if !c.secure {
                    return false;
                }
                let h = self.health.get(&(scope, (*c).clone()));
                h.is_some_and(|h| h.has_fresh_protocol_response(now, self.policy.preference_ttl))
                    || (c.kind == Route::DirectWss
                        && h.is_none_or(|h| h.failures == 0 && !h.quality.degraded(now)))
            })
            .count()
    }

    /// True when TLS/443 routes (`DirectWss` or secure `CfWss`/`WorkerWss`) for this
    /// exact `(epoch, signed DC, role, test)` have failed and no TLS/443 route for this
    /// scope is currently confirmed healthy.
    fn scope_tls_failing(&self, scope: Scope, candidates: &[Candidate], now: Instant) -> bool {
        let mut any_tls_failed = false;
        for ((key, candidate), state) in &self.health {
            if *key != scope || !candidate.secure || !candidates.contains(candidate) {
                continue;
            }
            if state.has_fresh_protocol_response(now, self.policy.preference_ttl) {
                return false;
            }
            if state.failures > 0
                || state.quality.degraded(now)
                || state.probation
                || state.cooldown.is_some_and(|until| until > now)
            {
                any_tls_failed = true;
            }
        }
        any_tls_failed
    }

    /// True when this exact `(scope, candidate)` is an unencrypted WS/80 route with a
    /// fresh confirmed MTProto `ProtocolResponse` (never TCP connect or HTTP 101 alone).
    fn has_fresh_fallback_proof(&self, scope: Scope, candidate: &Candidate, now: Instant) -> bool {
        if candidate.secure
            || (candidate.kind == Route::Tcp && route_mode() != RouteMode::Automatic)
        {
            return false;
        }
        self.health
            .get(&(scope, candidate.clone()))
            .is_some_and(|state| state.has_fresh_protocol_response(now, self.policy.preference_ttl))
    }

    /// An actual response on an allowed reserve path can schedule one verified
    /// TLS recovery probe for this exact scope after the quiet period.
    pub(crate) fn take_tls_probe_candidate(
        &mut self,
        scope: Scope,
        candidates: &[Candidate],
        now: Instant,
    ) -> Option<Candidate> {
        if !offers_ws_reserve(scope.epoch) {
            return None;
        }
        self.tls_probe_at.retain(|k, (at, _)| {
            k.epoch >= scope.epoch
                && now.saturating_duration_since(*at) <= self.policy.preference_ttl
        });
        let last = self.tls_probe_at.get(&scope);
        if last.is_some_and(|(at, _)| now.saturating_duration_since(*at) < TLS_PROBE_INTERVAL)
            || !self.scope_tls_failing(scope, candidates, now)
            || !candidates
                .iter()
                .any(|c| self.has_fresh_fallback_proof(scope, c, now))
        {
            return None;
        }
        // CF and Worker lists are shuffled per session. Advance by exact identity
        // instead of an index, wrapping to the first eligible identity as needed.
        fn key(c: &Candidate) -> (u8, &str, &str) {
            (c.kind as u8, &c.host, &c.target)
        }
        let tls_candidate = candidates
            .iter()
            .filter(|c| {
                if !c.secure
                    || c.kind == Route::Tcp
                    || self.health.get(&(scope, (*c).clone())).is_some_and(|h| {
                        h.probing
                            || h.quality.hold.is_some_and(|until| now < until)
                            || h.cooldown.is_some_and(|until| now < until)
                    })
                {
                    return false;
                }
                if c.kind == Route::CfWss
                    && self.cf_gate_applies(scope, now)
                    && self.cf_tls_timeout_epoch == scope.epoch
                    && (self.cf_tls_probing
                        || self.cf_tls_cooldown_until.is_some_and(|until| now < until))
                {
                    return false;
                }
                let family = Self::breaker_key(scope, c);
                self.family.get(&family).is_none_or(|f| {
                    f.in_flight == 0 && f.open_until.is_none_or(|until| now >= until)
                }) && self
                    .cooldown_tombstones
                    .get(&family)
                    .is_none_or(|t| now >= t.open_until)
            })
            .min_by_key(|c| (last.is_some_and(|(_, prev)| key(c) <= key(prev)), key(c)))?
            .clone();
        self.tls_probe_at
            .insert(scope, (now, tls_candidate.clone()));
        Some(tls_candidate)
    }

    fn cf_domain_key(candidate: &Candidate) -> &str {
        candidate
            .host
            .split_once('.')
            .map(|(_, rest)| rest)
            .filter(|rest| !rest.is_empty())
            .unwrap_or(candidate.target.as_str())
    }

    fn has_healthy_route(&self, epoch: u64, kind: Route) -> bool {
        self.health.iter().any(|((scope, candidate), state)| {
            scope.epoch == epoch && candidate.kind == kind && state.response && !state.probation
        })
    }

    fn has_healthy_cf_tls(&self, epoch: u64, now: Instant) -> bool {
        self.health.iter().any(|((scope, candidate), state)| {
            scope.epoch == epoch
                && candidate.kind == Route::CfWss
                && candidate.secure
                && state.has_fresh_protocol_response(now, self.policy.preference_ttl)
        })
    }

    /// Monotonically advances the CF-TLS timeout gate to `epoch`. Returns `false` if
    /// `epoch` belongs to an older network generation so a stale task can never wipe
    /// or mutate the current epoch's state.
    fn prune_cf_tls_state(&mut self, epoch: u64, now: Instant) -> bool {
        let cur_gen = crate::trace::NetworkKind::generation(self.cf_tls_timeout_epoch);
        let new_gen = crate::trace::NetworkKind::generation(epoch);
        if self.cf_tls_timeout_epoch != epoch {
            if new_gen < cur_gen {
                return false;
            }
            self.cf_tls_timeout_epoch = epoch;
            self.cf_tls_timeout_domains.clear();
            self.cf_tls_cooldown_until = None;
            self.cf_tls_probing = false;
            self.cf_tls_cooldown_steps = 0;
            return true;
        }
        let window = self.policy.failure_window;
        self.cf_tls_timeout_domains
            .retain(|_, at| now.saturating_duration_since(*at) <= window);
        true
    }

    fn clear_cf_tls_cooldown(&mut self, epoch: u64) {
        let cur_gen = crate::trace::NetworkKind::generation(self.cf_tls_timeout_epoch);
        let new_gen = crate::trace::NetworkKind::generation(epoch);
        if self.cf_tls_timeout_epoch != epoch && new_gen < cur_gen {
            return;
        }
        self.cf_tls_timeout_epoch = epoch;
        self.cf_tls_timeout_domains.clear();
        self.cf_tls_cooldown_until = None;
        self.cf_tls_probing = false;
        self.cf_tls_cooldown_steps = 0;
    }

    /// The two-domain timeout breaker is still useful against dropped SYNs.
    /// In managed modes require actual TCP/TLS timeout evidence for this
    /// signed DC as well. A media outage cannot pre-empt an untried main DC.
    fn cf_gate_applies(&self, scope: Scope, now: Instant) -> bool {
        route_mode() == RouteMode::Manual
            || self.health.iter().any(|((key, c), h)| {
                *key == scope
                    && c.kind == Route::CfWss
                    && c.secure
                    && h.cf_timeout.is_some_and(|t| {
                        now.saturating_duration_since(t) <= CF_TLS_EPOCH_COOLDOWN_MAX
                    })
            })
    }

    pub(crate) fn scoped_cf_gate(&mut self, scope: Scope, now: Instant) -> CfTlsEpochGate {
        if !self.cf_gate_applies(scope, now) {
            return CfTlsEpochGate::Allow;
        }
        self.check_cf_tls_epoch_gate(scope.epoch, now)
    }

    pub(crate) fn record_cf_path_timeout(&mut self, scope: Scope, c: &Candidate, now: Instant) {
        if let Some(health) = self.health.get_mut(&(scope, c.clone())) {
            health.cf_timeout = Some(now);
        }
        self.record_cf_tls_connect_failure(scope.epoch, c, FailureClass::Timeout, now);
    }

    pub(crate) fn record_cf_tls_connect_failure(
        &mut self,
        epoch: u64,
        candidate: &Candidate,
        class: FailureClass,
        now: Instant,
    ) {
        if candidate.kind != Route::CfWss
            || !candidate.secure
            || !matches!(class, FailureClass::Tls | FailureClass::Timeout)
        {
            return;
        }
        if !self.prune_cf_tls_state(epoch, now) {
            return;
        }
        if self.has_healthy_cf_tls(epoch, now) {
            self.clear_cf_tls_cooldown(epoch);
            return;
        }
        let domain = Self::cf_domain_key(candidate).to_ascii_lowercase();
        if self.cf_tls_timeout_domains.len() >= MAX_CF_TLS_TIMEOUT_DOMAINS
            && !self.cf_tls_timeout_domains.contains_key(&domain)
        {
            if let Some(oldest) = self
                .cf_tls_timeout_domains
                .iter()
                .min_by_key(|(_, at)| *at)
                .map(|(k, _)| k.clone())
            {
                self.cf_tls_timeout_domains.remove(&oldest);
            }
        }
        self.cf_tls_timeout_domains.insert(domain, now);
        if self.cf_tls_probing {
            self.cf_tls_probing = false;
            self.cf_tls_cooldown_steps = self.cf_tls_cooldown_steps.saturating_add(1).min(2);
            let delay = CF_TLS_EPOCH_COOLDOWN_INITIAL
                .saturating_mul(1u32 << self.cf_tls_cooldown_steps)
                .min(CF_TLS_EPOCH_COOLDOWN_MAX);
            self.cf_tls_cooldown_until = Some(now + delay);
        } else if self.cf_tls_timeout_domains.len() >= 2
            && self.cf_tls_cooldown_until.is_none_or(|until| now >= until)
        {
            self.cf_tls_cooldown_until = Some(now + CF_TLS_EPOCH_COOLDOWN_INITIAL);
            crate::trace::event(
                "cf_tls_epoch_cooldown",
                format_args!(
                    "domains={} cooldown_s={}",
                    self.cf_tls_timeout_domains.len(),
                    CF_TLS_EPOCH_COOLDOWN_INITIAL.as_secs()
                ),
            );
        }
    }

    pub(crate) fn check_cf_tls_epoch_gate(&mut self, epoch: u64, now: Instant) -> CfTlsEpochGate {
        if !self.prune_cf_tls_state(epoch, now) {
            return CfTlsEpochGate::Allow;
        }
        if self.has_healthy_cf_tls(epoch, now) {
            self.clear_cf_tls_cooldown(epoch);
            return CfTlsEpochGate::Allow;
        }
        let Some(until) = self.cf_tls_cooldown_until else {
            return CfTlsEpochGate::Allow;
        };
        if self.cf_tls_probing || now < until {
            return CfTlsEpochGate::Cooling;
        }
        self.cf_tls_probing = true;
        CfTlsEpochGate::HalfOpenProbe
    }

    pub(crate) fn release_cf_tls_epoch_probe(&mut self, epoch: u64) {
        if self.cf_tls_timeout_epoch == epoch {
            self.cf_tls_probing = false;
        }
    }

    #[cfg(test)]
    pub(crate) fn cf_tls_epoch_cooling(&mut self, epoch: u64, now: Instant) -> bool {
        if !self.prune_cf_tls_state(epoch, now) {
            return false;
        }
        if self.has_healthy_cf_tls(epoch, now) {
            self.clear_cf_tls_cooldown(epoch);
            return false;
        }
        self.cf_tls_probing || self.cf_tls_cooldown_until.is_some_and(|until| now < until)
    }

    #[cfg(test)]
    pub(crate) fn try_start_cf_tls_epoch_probe(&mut self, epoch: u64, now: Instant) -> bool {
        self.check_cf_tls_epoch_gate(epoch, now) == CfTlsEpochGate::HalfOpenProbe
    }

    fn direct_dial_cooling(&self, scope: Scope, candidate: &Candidate, now: Instant) -> bool {
        crate::trace::NetworkKind::from_epoch(scope.epoch) == crate::trace::NetworkKind::Cellular
            && candidate.kind == Route::DirectWss
            && self
                .health
                .get(&(scope, candidate.clone()))
                .is_some_and(|state| {
                    state.cooldown.is_some_and(|until| now < until)
                        && state.direct_dial_failures.is_some_and(|(at, failures)| {
                            failures >= self.policy.failures_before_cooldown
                                && now.saturating_duration_since(at) <= self.policy.failure_window
                        })
                })
    }

    fn breaker_key(scope: Scope, candidate: &Candidate) -> BreakerKey {
        let endpoint = match candidate.kind {
            Route::CfWss => Self::cf_domain_key(candidate).to_ascii_lowercase(),
            Route::WorkerWss if !candidate.host.is_empty() => candidate.host.to_ascii_lowercase(),
            _ if !candidate.target.is_empty() => candidate.target.to_ascii_lowercase(),
            _ => candidate.host.to_ascii_lowercase(),
        };
        BreakerKey {
            scope,
            kind: candidate.kind,
            endpoint,
            secure: candidate.secure,
        }
    }

    fn prune_breakers(&mut self, epoch: u64, now: Instant) {
        let ttl = self.policy.preference_ttl;
        self.family.retain(|key, state| {
            key.scope.epoch == epoch
                && (state.is_active(now) || now.saturating_duration_since(state.updated) <= ttl)
        });
        self.prune_cooldown_tombstones(epoch, now);
        while self.family.len() > MAX_BREAKERS {
            let Some(oldest) = self
                .family
                .iter()
                .filter(|(_, state)| !state.is_active(now))
                .min_by_key(|(_, state)| (state.updated, state.generation))
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            self.family.remove(&oldest);
        }
    }

    fn prune_cooldown_tombstones(&mut self, epoch: u64, now: Instant) {
        // An expired tombstone is the half-open ticket. `order()` runs before admission
        // and must not drop it before `start_with_gen` restores consecutive failures.
        // Entries stay bounded by `MAX_COOLDOWN_TOMBSTONES` and the route preference TTL.
        let retain_for = self.policy.preference_ttl;
        self.cooldown_tombstones.retain(|key, tomb| {
            key.scope.epoch == epoch && now.saturating_duration_since(tomb.open_until) <= retain_for
        });
    }

    /// Remember an active cooldown before its breaker slot is reused.
    /// Returns false when the bounded table cannot store another unexpired record.
    fn preserve_cooldown(&mut self, key: &BreakerKey, family: &Family, now: Instant) -> bool {
        let Some(until) = family.open_until.filter(|until| *until > now) else {
            return true;
        };
        if family.in_flight > 0 {
            return false;
        }
        if let Some(existing) = self.cooldown_tombstones.get_mut(key) {
            if until >= existing.open_until {
                *existing = CooldownTombstone {
                    open_until: until,
                    consecutive: family.consecutive.max(existing.consecutive),
                    last_failure: family.last_failure,
                    generation: family.generation,
                };
            }
            return true;
        }
        self.prune_cooldown_tombstones(key.scope.epoch, now);
        if self.cooldown_tombstones.len() >= MAX_COOLDOWN_TOMBSTONES {
            return false;
        }
        self.cooldown_tombstones.insert(
            key.clone(),
            CooldownTombstone {
                open_until: until,
                consecutive: family.consecutive,
                last_failure: family.last_failure,
                generation: family.generation,
            },
        );
        true
    }

    fn evict_breaker(&mut self, key: &BreakerKey, now: Instant) -> bool {
        let Some(family) = self.family.get(key).copied() else {
            return false;
        };
        if family.in_flight > 0 || !self.preserve_cooldown(key, &family, now) {
            return false;
        }
        self.family.remove(key);
        true
    }

    /// Prefer an already-expired slot. An active cooldown may be displaced only when its
    /// original deadline fits in the bounded tombstone table. In-flight permits are never chosen.
    fn select_breaker_eviction(
        &self,
        now: Instant,
        pred: impl Fn(&BreakerKey, &Family) -> bool,
    ) -> Option<BreakerKey> {
        let mut best_expired: Option<BreakerKey> = None;
        let mut best_expired_rank: Option<(Instant, u64)> = None;
        let mut best_cooling: Option<BreakerKey> = None;
        let mut best_cooling_rank: Option<(Instant, u64)> = None;
        for (key, state) in &self.family {
            if state.in_flight > 0 || !pred(key, state) {
                continue;
            }
            let rank = (state.updated, state.generation);
            if !state.is_active(now) {
                if best_expired_rank.is_none_or(|best| rank < best) {
                    best_expired_rank = Some(rank);
                    best_expired = Some(key.clone());
                }
            } else if best_cooling_rank.is_none_or(|best| rank < best) {
                best_cooling_rank = Some(rank);
                best_cooling = Some(key.clone());
            }
        }
        if best_expired.is_some() {
            return best_expired;
        }
        let key = best_cooling?;
        let room = self.cooldown_tombstones.contains_key(&key)
            || self.cooldown_tombstones.len() < MAX_COOLDOWN_TOMBSTONES
            || self
                .cooldown_tombstones
                .values()
                .any(|tomb| tomb.open_until <= now);
        room.then_some(key)
    }

    fn start_with_gen(
        &mut self,
        scope: Scope,
        candidate: &Candidate,
        now: Instant,
    ) -> Result<(bool, Option<(FamilyAttempt, u64)>), SkipReason> {
        let family_key = Self::breaker_key(scope, candidate);
        let attempt = if matches!(candidate.kind, Route::CfWss | Route::WorkerWss) {
            let expired_restore = self
                .cooldown_tombstones
                .get(&family_key)
                .copied()
                .filter(|tomb| now >= tomb.open_until && !self.family.contains_key(&family_key));
            self.prune_cooldown_tombstones(scope.epoch, now);
            if !self.family.contains_key(&family_key)
                && self
                    .cooldown_tombstones
                    .get(&family_key)
                    .is_some_and(|tomb| now < tomb.open_until)
            {
                return Err(SkipReason::FamilyCooling);
            }
            if !self.family.contains_key(&family_key) {
                self.prune_breakers(scope.epoch, now);
                let scope_count = self.family.keys().filter(|k| k.scope == scope).count();
                if scope_count >= MAX_BREAKERS_PER_SCOPE {
                    // Single scope reached its fair quota: only evict an inactive entry
                    // from this same scope; never spill into other DCs' capacity.
                    let Some(oldest_in_scope) = self.select_breaker_eviction(now, |key, state| {
                        key.scope == scope && !state.is_active(now)
                    }) else {
                        return Err(SkipReason::FamilyBudget);
                    };
                    if !self.evict_breaker(&oldest_in_scope, now) {
                        return Err(SkipReason::FamilyBudget);
                    }
                }
                if self.family.len() >= MAX_BREAKERS {
                    // 1. Prefer evicting any globally inactive entry.
                    // 2. A brand-new independent scope may reclaim one non-in-flight entry from
                    //    the most-populated scope. Active cooldowns move into the bounded
                    //    tombstone table instead of being forgotten. In-flight permits stay.
                    let evict_key = self
                        .select_breaker_eviction(now, |_, state| !state.is_active(now))
                        .or_else(|| {
                            if scope_count != 0 {
                                return None;
                            }
                            let mut counts: HashMap<Scope, usize> = HashMap::new();
                            for key in self.family.keys() {
                                *counts.entry(key.scope).or_insert(0) += 1;
                            }
                            let donor_scope = counts
                                .into_iter()
                                .filter(|(donor, count)| {
                                    *count > 1
                                        && self.family.iter().any(|(key, state)| {
                                            key.scope == *donor && state.in_flight == 0
                                        })
                                })
                                .max_by_key(|(_, count)| *count)
                                .map(|(donor, _)| donor)?;
                            self.select_breaker_eviction(now, |key, _| key.scope == donor_scope)
                        });
                    let Some(oldest) = evict_key else {
                        return Err(SkipReason::FamilyBudget);
                    };
                    if !self.evict_breaker(&oldest, now) {
                        return Err(SkipReason::FamilyBudget);
                    }
                }
            }
            let next_gen = self.next_breaker_generation;
            let inserted = !self.family.contains_key(&family_key);
            self.family
                .entry(family_key.clone())
                .or_insert_with(|| Family::new(now, next_gen));
            if inserted {
                self.next_breaker_generation = self.next_breaker_generation.wrapping_add(1).max(1);
                if let Some(tomb) = expired_restore {
                    self.cooldown_tombstones.remove(&family_key);
                    if let Some(family) = self.family.get_mut(&family_key) {
                        family.consecutive = tomb.consecutive;
                        family.open_until = Some(tomb.open_until);
                        family.last_failure = tomb.last_failure;
                    }
                }
            }
            let Some(family) = self.family.get(&family_key).copied() else {
                return Err(SkipReason::FamilyBudget);
            };
            let route_proven_healthy = self
                .health
                .get(&(scope, candidate.clone()))
                .is_some_and(|h| h.response && !h.probation);
            let in_flight_cap = if route_proven_healthy && family.consecutive == 0 {
                FAMILY_HEALTHY_MAX_IN_FLIGHT
            } else {
                FAMILY_THRESHOLD.saturating_sub(family.consecutive)
            };
            if let Some(until) = family.open_until {
                if now < until || family.in_flight != 0 {
                    return Err(SkipReason::FamilyCooling);
                }
                Some((FamilyAttempt::Probe, family.generation))
            } else if family.in_flight >= in_flight_cap {
                return Err(SkipReason::FamilyBudget);
            } else {
                Some((FamilyAttempt::Dial, family.generation))
            }
        } else {
            None
        };
        let route_probe = self.start_route(scope, candidate, now)?;
        if attempt.is_some() {
            if let Some(family) = self.family.get_mut(&family_key) {
                family.in_flight = family.in_flight.saturating_add(1);
                family.updated = now;
            }
        }
        Ok((route_probe, attempt))
    }

    #[cfg(test)]
    fn start(
        &mut self,
        scope: Scope,
        candidate: &Candidate,
        now: Instant,
    ) -> Result<(bool, Option<FamilyAttempt>), SkipReason> {
        self.start_with_gen(scope, candidate, now)
            .map(|(probe, attempt)| (probe, attempt.map(|(kind, _)| kind)))
    }

    // A normal dial is settled at Upgrade. Only a half-open probe owns the
    // breaker slot through the first MTProto response. None releases a cancelled
    // or locally skipped attempt without changing its failure history.
    #[cfg(test)]
    fn finish_family(
        &mut self,
        scope: Scope,
        candidate: &Candidate,
        outcome: Option<FailureClass>,
        now: Instant,
    ) {
        self.finish_family_gen(scope, candidate, None, outcome, now);
    }

    fn finish_family_gen(
        &mut self,
        scope: Scope,
        candidate: &Candidate,
        expected_gen: Option<u64>,
        outcome: Option<FailureClass>,
        now: Instant,
    ) {
        let family_key = Self::breaker_key(scope, candidate);
        let Some(family) = self.family.get_mut(&family_key) else {
            // The evicted generation lives only in the tombstone. A late finish must not
            // recreate the breaker or shorten the preserved deadline.
            if let Some(expected) = expected_gen {
                if self
                    .cooldown_tombstones
                    .get(&family_key)
                    .is_some_and(|tomb| tomb.generation == expected)
                {
                    return;
                }
            }
            return;
        };
        if let Some(gen) = expected_gen {
            if family.generation != gen {
                return;
            }
        }
        family.in_flight = family.in_flight.saturating_sub(1);
        family.updated = now;
        let Some(class) = outcome else { return };
        if class == FailureClass::None {
            family.consecutive = 0;
            family.open_until = None;
            family.last_failure = FailureClass::None;
            return;
        }
        family.last_failure = class;
        family.consecutive = family.consecutive.saturating_add(1).min(12);
        if family.consecutive < FAMILY_THRESHOLD {
            return;
        }
        let steps = u32::from(family.consecutive - FAMILY_THRESHOLD).min(4);
        let delay = FAMILY_BACKOFF.saturating_mul(1u32 << steps);
        let jitter = Duration::from_millis(rand::thread_rng().gen_range(0..=self.policy.jitter_ms));
        // Cap DNS-induced breaker cooldown at 15s so recovery after a transient DNS outage
        // completes well within the 30s target without requiring manual restart.
        let max_backoff = if class == FailureClass::Dns {
            Duration::from_secs(15)
        } else {
            Duration::from_secs(64)
        };
        family.open_until = Some(now + (delay + jitter).min(max_backoff));
        let failures = family.consecutive;
        let backoff_s = delay.as_secs();
        crate::config::log_warn(&format!(
            "fallback paused kind={:?} dc={} media={} failures={failures} class={} backoff_s={backoff_s}",
            candidate.kind,
            scope.dc.dc,
            scope.dc.is_media != 0,
            class.as_str()
        ));
    }

    fn family_diag(&self, epoch: u64, kind: Route, now: Instant) -> serde_json::Value {
        let mut any = false;
        let mut any_open = false;
        let mut any_half_open = false;
        let mut max_consecutive = 0u8;
        let mut total_in_flight = 0u8;
        let mut last_failure = FailureClass::None;

        for (key, family) in &self.family {
            if key.scope.epoch != epoch || key.kind != kind {
                continue;
            }
            any = true;
            total_in_flight = total_in_flight.saturating_add(family.in_flight);
            if family.consecutive >= max_consecutive && family.last_failure != FailureClass::None {
                last_failure = family.last_failure;
            }
            max_consecutive = max_consecutive.max(family.consecutive);
            if family.open_until.is_some_and(|until| until > now) {
                any_open = true;
            } else if family.open_until.is_some() {
                any_half_open = true;
            }
        }
        if !any {
            return serde_json::json!({"state": "closed", "consecutiveFailures": 0, "lastFailure": "none"});
        }
        let state = if self.has_healthy_route(epoch, kind) {
            "closed"
        } else if any_open {
            "open"
        } else if any_half_open {
            "half_open"
        } else {
            "closed"
        };
        serde_json::json!({
            "state": state,
            "consecutiveFailures": max_consecutive,
            "lastFailure": last_failure.as_str(),
            "inFlight": total_in_flight,
        })
    }

    fn start_route(
        &mut self,
        scope: Scope,
        candidate: &Candidate,
        now: Instant,
    ) -> Result<bool, SkipReason> {
        if !self.health.contains_key(&(scope, candidate.clone())) && self.health.len() >= MAX_ROUTES
        {
            let oldest = self
                .health
                .iter()
                .filter(|(_, health)| !health.probing)
                .min_by_key(|(_, health)| health.updated)
                .map(|(key, _)| key.clone())
                .ok_or(SkipReason::RouteProbing)?;
            self.health.remove(&oldest);
        }
        let state = self
            .health
            .entry((scope, candidate.clone()))
            .or_insert_with(|| Health::new(now));
        if state.probing {
            return Err(SkipReason::RouteProbing);
        }
        if state.cooldown.is_some_and(|until| until > now) {
            return Err(SkipReason::RouteCooling);
        }
        state.probing = state.probation;
        state.updated = now;
        Ok(state.probing)
    }

    #[cfg(test)]
    pub(crate) fn mark_probation_for_test(&mut self, scope: Scope, candidate: &Candidate) {
        let now = Instant::now();
        let state = self
            .health
            .entry((scope, candidate.clone()))
            .or_insert_with(|| Health::new(now));
        state.probation = true;
        state.probing = false;
        state.cooldown = None;
        state.updated = now;
    }

    fn record(
        &mut self,
        scope: Scope,
        candidate: &Candidate,
        evidence: Evidence,
        peer: Option<SocketAddr>,
        now: Instant,
    ) -> Option<PathBuf> {
        let state = self.health.get_mut(&(scope, candidate.clone()))?;
        state.updated = now;
        if let Some(peer) = peer {
            if state.endpoints.len() >= 8 && !state.endpoints.contains_key(&peer) {
                state.endpoints.clear();
            }
            state.endpoints.insert(peer, evidence);
        }
        if let Evidence::ReplyLatency(ms) = evidence {
            let changed = state.quality.observe(peer, ms, now, self.policy.min_tenure);
            crate::trace::event(
                "quality_sample",
                format_args!(
                    "kind={:?} secure={} dc={} media={} ms={ms} slow={}",
                    candidate.kind,
                    candidate.secure,
                    scope.dc.dc,
                    scope.dc.is_media,
                    state.quality.slow
                ),
            );
            if changed {
                crate::trace::event(
                    "quality_degraded",
                    format_args!(
                        "kind={:?} secure={} dc={} media={} reason=slow_replies",
                        candidate.kind, candidate.secure, scope.dc.dc, scope.dc.is_media
                    ),
                );
            }
            return None;
        }
        let previous_state = state.state(now);
        let mut removed_hint = false;
        // A Telegram proxy rejection invalidates the positive selection evidence,
        // even following a framed reply. Keep the ordinary failure threshold for
        // -444 and keep the independent -404 key refresh policy below.
        if matches!(
            evidence,
            Evidence::InvalidEnvelope | Evidence::TransportError(-444)
        ) {
            state.response = false;
            state.last_protocol_response_at = None;
            state.sustained = 0;
            if evidence == Evidence::InvalidEnvelope {
                state.probation = true;
            }
            if self
                .preferred
                .get(&scope)
                .is_some_and(|entry| entry.candidate == *candidate)
            {
                self.preferred.remove(&scope);
            }
            if scope.dc.is_test == 0 && candidate.cacheable() {
                let identity = network_identity(scope.epoch);
                let previous_len = self.hints.len();
                self.hints.retain(|hint| {
                    hint.network != identity
                        || hint.dc != scope.dc.dc
                        || hint.media != (scope.dc.is_media != 0)
                        || hint.host != candidate.host
                });
                removed_hint = self.hints.len() < previous_len;
            }
        }
        if candidate.kind == Route::DirectWss {
            state.direct_dial_failures = if evidence == Evidence::NetworkDialFailure {
                let (window_start, count) = state
                    .direct_dial_failures
                    .filter(|(at, _)| {
                        now.saturating_duration_since(*at) <= self.policy.failure_window
                    })
                    .unwrap_or((now, 0));
                Some((window_start, count.saturating_add(1)))
            } else {
                None
            };
        }
        match evidence {
            Evidence::Reachable | Evidence::ReplyLatency(_) => {}
            Evidence::TransportVerified => {
                state.verified = true;
                state.cf_timeout = None;
            }
            Evidence::ProtocolResponse | Evidence::Sustained => {
                state.cf_timeout = None;
                state.failures = 0;
                state.cooldown = None;
                state.probation = false;
                state.response = true;
                state.last_protocol_response_at = Some(now);
                self.last_payload = Some((scope.epoch, now));
                self.exhausted.remove(&scope);
                if evidence == Evidence::Sustained {
                    state.sustained = state.sustained.saturating_add(1).min(8);
                }
            }
            Evidence::DialFailure
            | Evidence::NetworkDialFailure
            | Evidence::PeerFailure
            | Evidence::ResponseTimeout
            | Evidence::TransportError(_)
            | Evidence::InvalidEnvelope => {
                if state.last_failure.is_none_or(|previous| {
                    now.saturating_duration_since(previous) > self.policy.failure_window
                }) && !state.probation
                {
                    state.failures = 0;
                }
                state.last_failure = Some(now);
                state.failures = state.failures.saturating_add(1).min(8);
                // MTProto -404 (AUTH_KEY_NOT_FOUND) reaches a live Telegram endpoint and often
                // occurs in a 2-3 socket parallel burst during media temp-key refresh. Keep the
                // route open for immediate re-auth, while still cooling down persistently wrong
                // endpoints after 4 consecutive -404 responses.
                let cooldown_threshold = if evidence == Evidence::TransportError(-404) {
                    self.policy
                        .failures_before_cooldown
                        .saturating_mul(2)
                        .max(4)
                } else {
                    self.policy.failures_before_cooldown
                };
                if state.failures >= cooldown_threshold || state.probation {
                    let steps = state.failures.saturating_sub(cooldown_threshold).min(6);
                    let delay = self.policy.initial_backoff.saturating_mul(1 << steps);
                    let jitter = Duration::from_millis(
                        rand::thread_rng().gen_range(0..=self.policy.jitter_ms),
                    );
                    state.cooldown = Some(now + (delay + jitter).min(self.policy.max_backoff));
                    state.probation = true;
                }
            }
        }
        let new_state = state.state(now);
        let score = state.sustained;
        let state_quality_is_degraded = state.quality.degraded(now);
        if candidate.kind == Route::CfWss
            && candidate.secure
            && matches!(
                evidence,
                Evidence::TransportVerified | Evidence::ProtocolResponse | Evidence::Sustained
            )
        {
            self.clear_cf_tls_cooldown(scope.epoch);
        }
        if new_state != previous_state {
            crate::trace::event(
                "route_health",
                format_args!(
                    "kind={:?} host={} previous={previous_state:?} state={new_state:?} evidence={evidence:?}",
                    candidate.kind,
                    crate::trace::allowlisted_host(&candidate.host)
                ),
            );
        }

        if !matches!(evidence, Evidence::ProtocolResponse | Evidence::Sustained) {
            return removed_hint.then(|| self.queue_hint_snapshot()).flatten();
        }
        if state_quality_is_degraded {
            return None;
        }
        // Manual mode keeps TCP in its original fallback position.
        if candidate.kind == Route::Tcp && route_mode() != RouteMode::Automatic {
            return None;
        }
        let current = self.preferred.get_mut(&scope);
        if let Some(preferred) = current {
            if preferred.candidate == *candidate {
                preferred.evidence = now;
            } else {
                let preferred_health = self.health.get(&(scope, preferred.candidate.clone()));
                let was_healthy = preferred_health.is_some_and(|health| {
                    health.has_fresh_protocol_response(now, self.policy.preference_ttl)
                });
                let was_slow = preferred_health.is_some_and(|health| health.quality.degraded(now));
                let exceeds_margin = evidence == Evidence::Sustained
                    && now.saturating_duration_since(preferred.since) >= self.policy.min_tenure
                    && score
                        >= preferred_health
                            .map_or(0, |health| health.sustained)
                            .saturating_add(self.policy.score_margin);
                let tls_recovery = candidate.secure != preferred.candidate.secure
                    && offers_ws_reserve(scope.epoch)
                    && automatic_order();
                if tls_recovery
                    && !candidate.secure
                    && preferred_health.is_some_and(|h| {
                        h.has_fresh_protocol_response(now, self.policy.preference_ttl)
                    })
                {
                    return None;
                }
                let recovered_tls = tls_recovery && candidate.secure;
                if was_healthy && !exceeds_margin && !recovered_tls {
                    return None;
                }
                *preferred = Preferred {
                    candidate: candidate.clone(),
                    since: now,
                    evidence: now,
                };
                self.record_preference(
                    scope,
                    candidate,
                    if recovered_tls {
                        "tls_recovered"
                    } else if was_slow {
                        "slow_replies"
                    } else if !candidate.secure {
                        "tls_unavailable"
                    } else if was_healthy {
                        "sustained"
                    } else {
                        "previous_unhealthy"
                    },
                );
            }
        } else {
            self.preferred.insert(
                scope,
                Preferred {
                    candidate: candidate.clone(),
                    since: now,
                    evidence: now,
                },
            );
            self.record_preference(
                scope,
                candidate,
                if !candidate.secure && route_mode() == RouteMode::Automatic {
                    "tls_unavailable"
                } else {
                    "first_response"
                },
            );
        }

        let identity = network_identity(scope.epoch);
        if evidence != Evidence::Sustained
            || identity == 0
            || scope.dc.is_test != 0
            || !candidate.cacheable()
        {
            return None;
        }
        let now = unix_time();
        if self.hints.iter().any(|hint| {
            hint.network == identity
                && hint.dc == scope.dc.dc
                && hint.media == (scope.dc.is_media != 0)
                && hint.host == candidate.host
                && hint.valid_until.saturating_sub(now) > CACHE_TTL / 2
        }) {
            return None;
        }
        let hint = Hint {
            network: identity,
            dc: scope.dc.dc,
            media: scope.dc.is_media != 0,
            host: candidate.host.clone(),
            valid_until: now + CACHE_TTL,
        };
        self.path.as_ref()?;
        self.hints
            .retain(|old| (old.network, old.dc, old.media) != (hint.network, hint.dc, hint.media));
        self.hints.insert(0, hint);
        self.hints.truncate(MAX_HINTS);
        self.queue_hint_snapshot()
    }

    fn queue_hint_snapshot(&self) -> Option<PathBuf> {
        let path = self.path.clone()?;
        // A queued writer always uses the latest snapshot, including any revocations.
        *self.pending_hint_write.lock() = Some(self.hints.clone());
        Some(path)
    }

    pub(crate) fn retry_cooled_routes(&mut self, epoch: u64, now: Instant) -> bool {
        if self
            .next_retry
            .is_some_and(|(seen, next)| seen == epoch && next > now)
        {
            return false;
        }
        self.next_retry = Some((epoch, now + Duration::from_secs(15)));
        for ((scope, _), health) in &mut self.health {
            if scope.epoch == epoch && health.probation && !health.probing {
                health.cooldown = Some(now);
            }
        }
        for (key, family) in &mut self.family {
            if key.scope.epoch == epoch && family.open_until.is_some() && family.in_flight == 0 {
                family.open_until = Some(now);
            }
        }
        if self.cf_tls_timeout_epoch == epoch && !self.cf_tls_probing {
            self.clear_cf_tls_cooldown(epoch);
        }
        true
    }

    fn record_preference(&mut self, scope: Scope, candidate: &Candidate, reason: &str) {
        if self.changes.len() == 12 {
            self.changes.pop_back();
        }
        let dc = if scope.dc.is_media == 0 {
            scope.dc.dc
        } else {
            -scope.dc.dc
        };
        self.changes.push_front((
            scope.epoch,
            serde_json::json!({
                "dc": dc, "test": scope.dc.is_test != 0, "kind": candidate.kind,
                "secure": candidate.secure, "reason": reason,
            }),
        ));
        crate::trace::event(
            "route_preferred",
            format_args!(
                "dc={} media={} test={} kind={:?} host={} reason={reason} secure={} port={}",
                scope.dc.dc,
                scope.dc.is_media != 0,
                scope.dc.is_test != 0,
                candidate.kind,
                crate::trace::allowlisted_host(&candidate.host),
                candidate.secure,
                if candidate.secure || candidate.kind == Route::Tcp {
                    443
                } else {
                    80
                }
            ),
        );
    }

    pub(crate) fn record_exhausted(
        &mut self,
        scope: Scope,
        reason: &'static str,
        candidates: usize,
        attempts: u32,
        now: Instant,
    ) {
        self.exhausted.retain(|key, entry| {
            key.epoch == scope.epoch
                && now.saturating_duration_since(entry.at) <= Duration::from_secs(60)
        });
        if self.exhausted.len() >= 16 && !self.exhausted.contains_key(&scope) {
            if let Some(oldest) = self
                .exhausted
                .iter()
                .min_by_key(|(_, entry)| entry.at)
                .map(|(key, _)| *key)
            {
                self.exhausted.remove(&oldest);
            }
        }
        self.exhausted.insert(
            scope,
            ExhaustedEntry {
                at: now,
                reason,
                candidates,
                attempts,
            },
        );
    }

    fn transport_diag(
        &self,
        epoch: u64,
        now: Instant,
        name: &'static str,
        kind: Route,
        secure: bool,
        user_allowed: bool,
    ) -> serde_json::Value {
        let mut verified_responses: u64 = 0;
        let mut max_single_context_responses: u64 = 0;
        let mut last_ok_at: Option<Instant> = None;
        let mut latency_ms: Option<u32> = None;
        let mut max_cooldown: Duration = Duration::ZERO;
        let mut last_dc: i32 = 0;
        let mut last_signed_dc: i32 = 0;
        let mut last_role: &'static str = "any";
        let mut last_test: bool = false;
        let mut last_endpoint: String = String::new();
        let mut active_routes: usize = 0;

        for ((scope, cand), health) in &self.health {
            if scope.epoch != epoch || cand.kind != kind || cand.secure != secure {
                continue;
            }
            if let Some(proto_at) = health.last_protocol_response_at.filter(|_| health.response) {
                let ctx_count = u64::from(health.sustained.max(1));
                verified_responses = verified_responses.saturating_add(ctx_count);
                if health.has_fresh_protocol_response(now, self.policy.preference_ttl) {
                    max_single_context_responses = max_single_context_responses.max(ctx_count);
                }
                if last_ok_at.is_none_or(|prev| proto_at > prev) {
                    last_ok_at = Some(proto_at);
                    last_dc = scope.dc.dc;
                    last_signed_dc = if scope.dc.is_media != 0 {
                        -scope.dc.dc
                    } else {
                        scope.dc.dc
                    };
                    last_role = if scope.dc.is_test != 0 {
                        "test"
                    } else if scope.dc.is_media != 0 {
                        "media"
                    } else {
                        "main"
                    };
                    last_test = scope.dc.is_test != 0;
                    last_endpoint = crate::trace::allowlisted_host(&cand.host).to_string();
                }
                if !health.probation {
                    active_routes += 1;
                }
            }
            if let Some(lat) = health.quality.latency_ms.or(health.latency_ms) {
                latency_ms = Some(latency_ms.map_or(lat, |cur| cur.min(lat)));
            }
            if let Some(until) = health.cooldown.filter(|u| *u > now) {
                max_cooldown = max_cooldown.max(until.saturating_duration_since(now));
            }
        }

        let mut last_failure = FailureClass::None;
        let mut active_in_flight: usize = 0;
        let mut breaker_count: usize = 0;
        for (key, fam) in &self.family {
            if key.scope.epoch != epoch || key.kind != kind || key.secure != secure {
                continue;
            }
            breaker_count += 1;
            active_in_flight = active_in_flight.saturating_add(usize::from(fam.in_flight));
            if fam.last_failure != FailureClass::None {
                last_failure = fam.last_failure;
            }
            if let Some(until) = fam.open_until.filter(|u| *u > now) {
                max_cooldown = max_cooldown.max(until.saturating_duration_since(now));
            }
        }

        let max_cooldown_s = if max_cooldown.is_zero() {
            0
        } else {
            max_cooldown.as_secs().max(1)
        };
        let available = user_allowed && max_cooldown.is_zero();
        // Future AUTO-mode readiness: require >= 2 confirmed protocol responses for the
        // SAME (endpoint, signed DC, role, test, transport, epoch) — never summed across
        // different DCs — and respect explicit user consent for plaintext WS/80 routes.
        let auto_eligible = available && max_single_context_responses >= 2;
        let evidence_age_s = last_ok_at.map(|t| now.saturating_duration_since(t).as_secs());

        serde_json::json!({
            "transport": name,
            "port": if secure || kind==Route::Tcp {443} else {80},
            "endpoint": last_endpoint,
            "secure": secure,
            "enabled": user_allowed,
            "available": available,
            "last_protocol_response_age_s": evidence_age_s,
            "evidence_age_s": evidence_age_s,
            "verified_responses": verified_responses,
            "failure_class": last_failure.as_str(),
            "latency_ms": latency_ms,
            "cooldown_s": max_cooldown_s,
            "cooldown_ms": max_cooldown.as_millis() as u64,
            "dc": last_dc,
            "signed_dc": last_signed_dc,
            "role": last_role,
            "test": last_test,
            "epoch": epoch,
            "active_connections": active_in_flight.max(active_routes),
            "breaker_count": breaker_count,
            "auto_eligible": auto_eligible,
        })
    }

    pub(crate) fn diagnostics(&self, epoch: u64, now: Instant) -> serde_json::Value {
        let mut routes: Vec<_> = self.preferred.iter()
            .filter(|(scope, pref)| scope.epoch == epoch && now.saturating_duration_since(pref.evidence) <= self.policy.preference_ttl)
            .filter_map(|(scope, preferred)| {
                let health = self.health.get(&(*scope, preferred.candidate.clone()))?;
                Some((scope.dc.dc, scope.dc.is_media != 0, serde_json::json!({
                    "dc": scope.dc.dc, "media": scope.dc.is_media != 0, "test": scope.dc.is_test != 0,
                    "kind": preferred.candidate.kind, "secure": preferred.candidate.secure,
                    "state": format!("{:?}", health.state(now)),
                    "replyMs": health.quality.latency_ms,
                    "port": if preferred.candidate.secure || preferred.candidate.kind==Route::Tcp {443} else {80},
                    "host": crate::trace::allowlisted_host(&preferred.candidate.host),
                    "tlsVerified": health.verified, "endpointCount": health.endpoints.len(),
                })))
            }).collect();
        routes.sort_by_key(|(dc, media, _)| (*dc, *media));
        let mut exhausted: Vec<_> = self
            .exhausted
            .iter()
            .filter(|(scope, entry)| {
                scope.epoch == epoch
                    && now.saturating_duration_since(entry.at) <= Duration::from_secs(60)
            })
            .map(|(scope, entry)| {
                (
                    scope.dc.dc,
                    scope.dc.is_media != 0,
                    serde_json::json!({
                        "dc": scope.dc.dc,
                        "media": scope.dc.is_media != 0,
                        "test": scope.dc.is_test != 0,
                        "reason": entry.reason,
                        "candidates": entry.candidates,
                        "attempts": entry.attempts,
                        "ageSeconds": now.saturating_duration_since(entry.at).as_secs(),
                    }),
                )
            })
            .collect();
        exhausted.sort_by_key(|(dc, media, _)| (*dc, *media));
        let secure_failures: u32 = self
            .health
            .iter()
            .filter(|((scope, candidate), _)| scope.epoch == epoch && candidate.secure)
            .map(|(_, state)| u32::from(state.failures))
            .sum();
        let working_routes = self
            .health
            .iter()
            .filter(|((scope, _), state)| {
                scope.epoch == epoch && state.response && !state.probation
            })
            .count();
        let net_kind = crate::trace::NetworkKind::from_epoch(epoch);
        let cf_enabled = crate::config::CFPROXY_ENABLED.load(std::sync::atomic::Ordering::Relaxed);
        let ws80_cell = route_mode() == RouteMode::Automatic
            || (route_mode() == RouteMode::Manual
                && crate::config::CFPROXY_PLAIN_WS80.load(std::sync::atomic::Ordering::Relaxed));
        let ws80_wifi = crate::config::cloudflare_wifi_ws80_enabled();
        let ws80_allowed = match net_kind {
            crate::trace::NetworkKind::Cellular => cf_enabled && ws80_cell,
            crate::trace::NetworkKind::Wifi => cf_enabled && ws80_wifi,
            _ => false,
        };
        let worker_ws80_allowed = offers_ws_reserve(epoch);
        let tcp_allowed = crate::config::allows_tcp_fallback();
        let transports = vec![
            self.transport_diag(epoch, now, "DirectWss", Route::DirectWss, true, true),
            self.transport_diag(epoch, now, "CfWss443", Route::CfWss, true, cf_enabled),
            self.transport_diag(epoch, now, "CfWs80", Route::CfWss, false, ws80_allowed),
            self.transport_diag(epoch, now, "WorkerWss443", Route::WorkerWss, true, true),
            self.transport_diag(
                epoch,
                now,
                "WorkerWs80",
                Route::WorkerWss,
                false,
                worker_ws80_allowed,
            ),
            crate::cf_h2::diagnostics_json(epoch, now),
            self.transport_diag(epoch, now, "TcpFallback", Route::Tcp, false, tcp_allowed),
        ];
        serde_json::json!({
            "network": net_kind as u8,
            "mode": route_mode() as i32,
            "generation": crate::trace::NetworkKind::generation(epoch),
            "active": crate::config::STATS.connections_active.load(std::sync::atomic::Ordering::Relaxed),
            "lastPayloadSeconds": self.last_payload.filter(|(seen, _)| *seen == epoch)
                .map(|(_, time)| now.saturating_duration_since(time).as_secs()),
            "lastChange": self.changes.iter().find(|(seen_epoch, _)| *seen_epoch == epoch)
                .map(|(_, entry)| entry),
            "routes": routes.into_iter().take(12).map(|(_, _, entry)| entry).collect::<Vec<_>>(),
            "exhausted": exhausted.into_iter().take(12).map(|(_, _, entry)| entry).collect::<Vec<_>>(),
            "cloudflare": self.family_diag(epoch, Route::CfWss, now),
            "worker": self.family_diag(epoch, Route::WorkerWss, now),
            "directDegraded": self.health.keys().any(|(scope, candidate)|
                scope.epoch == epoch && self.direct_dial_cooling(*scope, candidate, now)),
            "secureFailures": secure_failures,
            "workingRoutes": working_routes,
            "cfPlainWs80": ws80_cell,
            "cfWs80Wifi": ws80_wifi,
            "cfH2Media": crate::cf_h2::h2_media_enabled(),
            "cfEnabled": cf_enabled,
            "activeH2Lanes": crate::cf_h2::GLOBAL_H2_POOL.active_lanes(epoch),
            "breakerCount": self.family.len(),
            "transports": transports,
            "mediaSessions": crate::trace::recent_media_sessions_json(epoch),
        })
    }
}

pub(crate) struct RouteUse<'a> {
    manager: &'a Mutex<Manager>,
    scope: Scope,
    candidate: &'a Candidate,
    route_probe: bool,
    family: Option<(FamilyAttempt, u64)>,
    started: Instant,
}

impl<'a> RouteUse<'a> {
    pub(crate) fn start(
        manager: &'a Mutex<Manager>,
        scope: Scope,
        candidate: &'a Candidate,
    ) -> Result<Self, SkipReason> {
        let now = Instant::now();
        let mut routes = manager.lock();
        if scope.epoch != crate::trace::network() {
            return Err(SkipReason::NetworkChanged);
        }
        let (route_probe, family) = routes.start_with_gen(scope, candidate, now)?;
        if route_probe || matches!(family, Some((FamilyAttempt::Probe, _))) {
            crate::trace::event(
                "route_probe",
                format_args!(
                    "kind={:?} host={}",
                    candidate.kind,
                    crate::trace::allowlisted_host(&candidate.host)
                ),
            );
        }
        Ok(Self {
            manager,
            scope,
            candidate,
            route_probe,
            family,
            started: now,
        })
    }

    pub(crate) fn observe_connect_failure(&mut self, class: FailureClass, at_network_dial: bool) {
        let evidence = if at_network_dial {
            Evidence::NetworkDialFailure
        } else {
            Evidence::DialFailure
        };
        self.observe_at(evidence, None, class, Instant::now());
    }

    pub(crate) fn observe(&mut self, evidence: Evidence, peer: Option<SocketAddr>) {
        let class = if evidence == Evidence::ResponseTimeout {
            FailureClass::Timeout
        } else {
            FailureClass::Transport
        };
        self.observe_at(evidence, peer, class, Instant::now());
    }

    fn observe_at(
        &mut self,
        evidence: Evidence,
        peer: Option<SocketAddr>,
        class: FailureClass,
        now: Instant,
    ) {
        let mut manager = self.manager.lock();
        if self.scope.epoch != crate::trace::network() {
            return;
        }
        // Per-DC/per-role MTProto TransportError (e.g. -404) proves the underlying
        // transport reached Telegram; it must only degrade this (Scope, Candidate)
        // and must NOT open the cross-DC family circuit breaker.
        if matches!(
            evidence,
            Evidence::TransportError(_) | Evidence::InvalidEnvelope
        ) {
            if let Some((_, gen)) = self.family.take() {
                manager.finish_family_gen(self.scope, self.candidate, Some(gen), None, now);
            }
        } else {
            let outcome = match (self.family.map(|(k, _)| k), evidence) {
                (
                    _,
                    Evidence::DialFailure
                    | Evidence::NetworkDialFailure
                    | Evidence::PeerFailure
                    | Evidence::ResponseTimeout,
                ) => Some(class),
                (Some(FamilyAttempt::Dial), Evidence::TransportVerified | Evidence::Reachable)
                | (_, Evidence::ProtocolResponse | Evidence::Sustained) => Some(FailureClass::None),
                _ => None,
            };
            if outcome.is_some() {
                if let Some((_, gen)) = self.family.take() {
                    manager.finish_family_gen(self.scope, self.candidate, Some(gen), outcome, now);
                }
            }
        }
        if matches!(evidence, Evidence::Reachable | Evidence::TransportVerified) {
            if let Some(health) = manager
                .health
                .get_mut(&(self.scope, self.candidate.clone()))
            {
                let ms = now
                    .saturating_duration_since(self.started)
                    .as_millis()
                    .min(u128::from(u32::MAX)) as u32;
                health.latency_ms = Some(ms);
            }
        }
        if let Some(path) = manager.record(self.scope, self.candidate, evidence, peer, now) {
            let pending = manager.pending_hint_write.clone();
            tokio::task::spawn_blocking(move || flush_hint_snapshot(path, &pending));
        }
        if matches!(evidence, Evidence::ProtocolResponse | Evidence::Sustained)
            && std::mem::take(&mut self.route_probe)
        {
            if let Some(health) = manager
                .health
                .get_mut(&(self.scope, self.candidate.clone()))
            {
                health.probing = false;
            }
        }
    }
}

impl Drop for RouteUse<'_> {
    fn drop(&mut self) {
        if self.family.is_none() && !self.route_probe {
            return;
        }
        let mut manager = self.manager.lock();
        if let Some((_, gen)) = self.family.take() {
            manager.finish_family_gen(self.scope, self.candidate, Some(gen), None, Instant::now());
        }
        if self.route_probe {
            if let Some(health) = manager
                .health
                .get_mut(&(self.scope, self.candidate.clone()))
            {
                health.probing = false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(epoch: u64, media: bool, test: bool) -> Scope {
        Scope {
            epoch,
            dc: DcKey::new(2, media, test),
        }
    }

    fn route(kind: Route, host: &str) -> Candidate {
        Candidate::new(
            kind,
            host.to_owned(),
            crate::proxy::SHARED_DIRECT_WSS_IP.to_owned(),
            true,
        )
    }

    fn manager() -> Manager {
        Manager::with_policy(Policy {
            jitter_ms: 0,
            ..Policy::default()
        })
    }

    #[test]
    fn cloudflare_search_tries_fresh_domains_and_reuses_verified_transport_for_its_dc() {
        let mut routes = manager();
        let now = Instant::now();
        let main = key(9, false, false);
        let media = key(9, true, false);
        let direct = route(Route::DirectWss, "kws2-1.web.telegram.org");
        let failed = route(Route::CfWss, "kws2.failed.example");
        let fresh = route(Route::CfWss, "kws2.fresh.example");
        let verified = route(Route::CfWss, "kws2.verified.example");
        let tcp = route(Route::Tcp, "");
        let original = [
            direct.clone(),
            failed.clone(),
            fresh.clone(),
            verified.clone(),
            tcp.clone(),
        ];

        let _ = routes.start_route(media, &failed, now);
        routes.record(media, &failed, Evidence::DialFailure, None, now);
        let _ = routes.start_route(main, &verified, now);
        routes.record(main, &verified, Evidence::TransportVerified, None, now);

        let mut ordered = original.clone();
        routes.order(media, &mut ordered, now, true);
        // Main's verified endpoint must not reorder media's own CF candidates.
        assert_eq!(
            ordered,
            [
                direct.clone(),
                fresh.clone(),
                verified.clone(),
                failed.clone(),
                tcp.clone()
            ]
        );
        assert!(!routes.health.contains_key(&(media, ordered[1].clone())));

        let mut ordered = original.clone();
        routes.order(key(17, true, false), &mut ordered, now, true);
        assert_eq!(ordered, original);
    }

    #[test]
    fn preference_is_scoped_and_a_single_timeout_keeps_it() {
        let mut routes = manager();
        let now = Instant::now();
        let media = key(9, true, false);
        let a = route(Route::DirectWss, "kws2-1.web.telegram.org");
        let b = route(Route::DirectWss, "kws2.web.telegram.org");
        assert_eq!(routes.start(media, &a, now), Ok((false, None)));
        routes.record(media, &a, Evidence::Sustained, None, now);
        routes.record(media, &a, Evidence::DialFailure, None, now);
        let _ = routes.start_route(media, &b, now);
        routes.record(media, &b, Evidence::Sustained, None, now);
        let mut ordered = [b.clone(), a.clone()];
        routes.order(media, &mut ordered, now, true);
        assert_eq!(ordered, [a.clone(), b.clone()]);
        for scope in [
            key(9, false, false),
            key(9, true, true),
            key(17, true, false),
        ] {
            let mut ordered = [b.clone(), a.clone()];
            routes.order(scope, &mut ordered, now, true);
            assert_eq!(ordered, [b.clone(), a.clone()]);
        }
    }

    #[test]
    fn after_repeated_failure_alternate_stays_preferred_and_half_open_is_exclusive() {
        let mut routes = manager();
        let now = Instant::now();
        let media = key(9, true, false);
        let a = route(Route::DirectWss, "kws2-1.web.telegram.org");
        let b = route(Route::DirectWss, "kws2.web.telegram.org");
        assert_eq!(routes.start(media, &a, now), Ok((false, None)));
        routes.record(media, &a, Evidence::ProtocolResponse, None, now);
        for _ in 0..2 {
            routes.record(media, &a, Evidence::DialFailure, None, now);
        }
        assert_eq!(routes.start(media, &a, now), Err(SkipReason::RouteCooling));
        let _ = routes.start_route(media, &b, now);
        routes.record(media, &b, Evidence::ProtocolResponse, None, now);
        let mut candidates = [a.clone(), b.clone()];
        routes.order(media, &mut candidates, now, true);
        assert_eq!(candidates, [b, a.clone()]);
        let after = now + Duration::from_secs(3);
        assert_eq!(routes.start(media, &a, after), Ok((true, None)));
        assert_eq!(
            routes.start(media, &a, after),
            Err(SkipReason::RouteProbing)
        );
    }

    #[test]
    fn proven_cloudflare_endpoint_ranks_within_fallback_and_keeps_direct_first() {
        let mut routes = manager();
        let now = Instant::now();
        let scope = key(9, false, false);
        let direct = route(Route::DirectWss, "kws2.web.telegram.org");
        let first_cf = route(Route::CfWss, "first.example");
        let preferred_cf = route(Route::CfWss, "preferred.example");
        let worker = route(Route::WorkerWss, "worker.example");
        let tcp = route(Route::Tcp, "");

        let _ = routes.start_route(scope, &preferred_cf, now);
        routes.record(scope, &preferred_cf, Evidence::ProtocolResponse, None, now);
        let mut candidates = [
            direct.clone(),
            worker.clone(),
            first_cf.clone(),
            preferred_cf.clone(),
            tcp.clone(),
        ];
        routes.order(scope, &mut candidates, now, true);
        assert_eq!(candidates, [direct, worker, preferred_cf, first_cf, tcp]);
    }

    #[test]
    fn verified_upgrade_and_transport_error_never_promote_an_endpoint() {
        let mut routes = manager();
        let now = Instant::now();
        let media = key(9, true, false);
        let a = route(Route::DirectWss, "kws2-1.web.telegram.org");
        let peer = "127.0.0.1:443".parse().unwrap();
        let _ = routes.start(media, &a, now);
        routes.record(media, &a, Evidence::TransportVerified, Some(peer), now);
        routes.record(media, &a, Evidence::TransportError(-404), Some(peer), now);
        assert!(routes.preferred.get(&media).is_none());
        assert_eq!(
            routes.health[&(media, a.clone())].endpoints[&peer],
            Evidence::TransportError(-404)
        );
        assert_eq!(routes.start(media, &a, now), Ok((false, None)));
        assert!(routes.retry_cooled_routes(media.epoch, now));
        assert!(!routes.retry_cooled_routes(media.epoch, now));
    }

    #[test]
    fn configured_order_and_removed_candidates_remain_authoritative() {
        let mut routes = manager();
        let now = Instant::now();
        let media = key(9, false, false);
        let a = route(Route::DirectWss, "kws2.web.telegram.org");
        let b = route(Route::CfWss, "kws2.example");
        let _ = routes.start_route(media, &b, now);
        routes.record(media, &b, Evidence::ProtocolResponse, None, now);
        let mut candidates = [a.clone(), b.clone()];
        routes.order(media, &mut candidates, now, false);
        assert_eq!(candidates, [a.clone(), b]);
        let mut permitted = [a.clone()];
        routes.order(media, &mut permitted, now, true);
        assert_eq!(permitted, [a]);
    }

    #[test]
    fn a_responding_tcp_fallback_keeps_its_configured_position() {
        let mut routes = manager();
        let now = Instant::now();
        let scope = key(9, false, false);
        let wss = route(Route::DirectWss, "kws2.web.telegram.org");
        let tcp = route(Route::Tcp, "");
        let _ = routes.start(scope, &tcp, now);
        routes.record(scope, &tcp, Evidence::Sustained, None, now);
        let mut candidates = [wss.clone(), tcp.clone()];
        routes.order(scope, &mut candidates, now, true);
        assert_eq!(candidates, [wss, tcp]);
        assert!(!routes.preferred.contains_key(&scope));
    }

    #[test]
    fn hint_file_rejects_wrong_role_expiry_and_unknown_schema() {
        let dir = std::env::temp_dir().join(format!("tgws-hints-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("hints.json");
        let now = unix_time();
        let hint = Hint {
            network: 91,
            dc: 2,
            media: true,
            host: "kws2-1.web.telegram.org".into(),
            valid_until: now + CACHE_TTL,
        };
        // An older build could save a media-only hostname for a main DC4 stream.
        let stale = Hint {
            dc: 4,
            media: false,
            host: "kws4-1.web.telegram.org".into(),
            ..hint.clone()
        };
        flush_hint_snapshot(path.clone(), &Mutex::new(Some(vec![stale, hint])));
        assert_eq!(read_hints(&path, now)[0].host, "kws2-1.web.telegram.org");
        assert_eq!(read_hints(&path, now).len(), 1);
        assert!(read_hints(&path, now + CACHE_TTL).is_empty());
        std::fs::write(&path, br#"{"version":99,"hints":[]}"#).unwrap();
        assert!(read_hints(&path, now).is_empty());
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    fn open_family(routes: &mut Manager, scope: Scope, now: Instant) -> Candidate {
        let candidate = route(Route::CfWss, "fallback.example");
        for _ in 0..FAMILY_THRESHOLD {
            assert_eq!(
                routes.start(scope, &candidate, now),
                Ok((false, Some(FamilyAttempt::Dial)))
            );
        }
        assert_eq!(
            routes.start(scope, &candidate, now),
            Err(SkipReason::FamilyBudget)
        );
        for _ in 0..FAMILY_THRESHOLD {
            routes.finish_family(scope, &candidate, Some(FailureClass::Timeout), now);
        }
        candidate
    }

    #[test]
    fn parallel_dials_share_the_failure_budget_and_keep_other_routes_available() {
        let mut routes = manager();
        let now = Instant::now();
        let dc2 = key(9, false, false);
        let dc5 = Scope {
            dc: DcKey::new(5, false, false),
            ..dc2
        };
        let cf = open_family(&mut routes, dc2, now);
        // Same (DC, role, endpoint) enters cooldown, while independent DC5 is not blocked.
        assert_eq!(routes.start(dc2, &cf, now), Err(SkipReason::FamilyCooling));
        assert_eq!(
            routes.start(dc5, &cf, now),
            Ok((false, Some(FamilyAttempt::Dial)))
        );
        routes.finish_family(dc5, &cf, None, now);
        let direct = route(Route::DirectWss, "kws5.web.telegram.org");
        assert_eq!(routes.start(dc5, &direct, now), Ok((false, None)));
        let worker = route(Route::WorkerWss, "worker.example");
        assert_eq!(
            routes.start(dc5, &worker, now),
            Ok((false, Some(FamilyAttempt::Dial)))
        );
        let new_epoch = Scope { epoch: 17, ..dc2 };
        routes.order(new_epoch, &mut [], now, true);
        // Completion from the previous network no longer has an entry.
        routes.finish_family(dc2, &cf, Some(FailureClass::Tls), now);
        assert_eq!(
            routes.start(new_epoch, &cf, now),
            Ok((false, Some(FamilyAttempt::Dial)))
        );
        assert_eq!(routes.diagnostics(17, now)["cloudflare"]["state"], "closed");
    }

    #[test]
    fn repeated_half_open_failures_back_off_with_an_exclusive_probe() {
        let mut routes = manager();
        let mut now = Instant::now();
        let dc2 = key(9, false, false);
        let dc5 = Scope {
            dc: DcKey::new(5, false, false),
            ..dc2
        };
        let cf = open_family(&mut routes, dc2, now);
        for delay in [4, 8, 16, 32, 64, 64] {
            assert_eq!(
                routes.start(dc2, &cf, now + Duration::from_secs(delay - 1)),
                Err(SkipReason::FamilyCooling)
            );
            now += Duration::from_secs(delay);
            assert_eq!(
                routes.start(dc2, &cf, now),
                Ok((false, Some(FamilyAttempt::Probe)))
            );
            // Second concurrent probe on the same (dc2, cf) is blocked; independent dc5 is not.
            assert_eq!(routes.start(dc2, &cf, now), Err(SkipReason::FamilyCooling));
            assert_eq!(
                routes.start(dc5, &cf, now),
                Ok((false, Some(FamilyAttempt::Dial)))
            );
            routes.finish_family(dc5, &cf, None, now);
            routes.finish_family(dc2, &cf, Some(FailureClass::Timeout), now);
        }
    }

    #[test]
    fn manual_retry_keeps_probe_ownership_and_cancelled_probe_releases_it() {
        let now = Instant::now();
        let scope = key(9, false, false);
        let mut routes = manager();
        let cf = open_family(&mut routes, scope, now);
        let after = now + Duration::from_secs(4);
        let (route_probe, family) = routes.start_with_gen(scope, &cf, after).unwrap();
        assert_eq!(
            family.map(|(attempt, _)| attempt),
            Some(FamilyAttempt::Probe)
        );
        let routes = Mutex::new(routes);
        let probe = RouteUse {
            manager: &routes,
            scope,
            candidate: &cf,
            route_probe,
            family,
            started: after,
        };
        assert!(routes.lock().retry_cooled_routes(scope.epoch, after));
        assert_eq!(
            routes.lock().start(scope, &cf, after),
            Err(SkipReason::FamilyCooling)
        );
        drop(probe);
        assert_eq!(
            routes.lock().start(scope, &cf, after),
            Ok((false, Some(FamilyAttempt::Probe)))
        );
    }

    #[test]
    fn simultaneous_half_open_requests_admit_one_probe_per_scope_endpoint() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Barrier,
        };

        let now = Instant::now();
        let scope = key(9, false, false);
        let mut routes = manager();
        let cf = open_family(&mut routes, scope, now);
        let routes = Mutex::new(routes);
        let barrier = Barrier::new(8);
        let admitted = AtomicUsize::new(0);
        std::thread::scope(|threads| {
            for _ in 0..8 {
                let (routes, cf, barrier, admitted) = (&routes, &cf, &barrier, &admitted);
                threads.spawn(move || {
                    barrier.wait();
                    let attempt =
                        routes
                            .lock()
                            .start_with_gen(scope, cf, now + Duration::from_secs(4));
                    let permit = attempt.ok().map(|(route_probe, family)| {
                        admitted.fetch_add(1, Ordering::Relaxed);
                        RouteUse {
                            manager: routes,
                            scope,
                            candidate: cf,
                            route_probe,
                            family,
                            started: now,
                        }
                    });
                    barrier.wait();
                    drop(permit);
                });
            }
        });
        assert_eq!(admitted.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn live_probe_keeps_ownership_until_protocol_response_or_timeout() {
        let now = Instant::now();
        let scope = key(crate::trace::network(), false, false);
        let mut routes = manager();
        let cf = open_family(&mut routes, scope, now);
        let routes = Mutex::new(routes);
        let attempt = |now| {
            let (route_probe, family) = routes.lock().start_with_gen(scope, &cf, now).unwrap();
            RouteUse {
                manager: &routes,
                scope,
                candidate: &cf,
                route_probe,
                family,
                started: now,
            }
        };
        let after = now + Duration::from_secs(4);
        let mut probe = attempt(after);
        probe.observe_at(Evidence::TransportVerified, None, FailureClass::None, after);
        assert_eq!(
            routes.lock().start(scope, &cf, after),
            Err(SkipReason::FamilyCooling)
        );
        assert!(routes.lock().preferred.get(&scope).is_none());
        probe.observe_at(
            Evidence::ResponseTimeout,
            None,
            FailureClass::Timeout,
            after,
        );
        assert_eq!(
            routes.lock().diagnostics(scope.epoch, after)["cloudflare"]["state"],
            "open"
        );
        drop(probe);

        let retried = after + Duration::from_secs(8);
        let mut probe = attempt(retried);
        probe.observe_at(
            Evidence::ProtocolResponse,
            None,
            FailureClass::None,
            retried,
        );
        assert_eq!(
            routes.lock().diagnostics(scope.epoch, retried)["cloudflare"]["state"],
            "closed"
        );
        assert_eq!(routes.lock().preferred.get(&scope).unwrap().candidate, cf);
    }

    #[test]
    fn plain_ws80_cf_domain_with_protocol_response_is_prioritized_on_sibling_role() {
        let now = Instant::now();
        let main = key(crate::trace::network(), false, false);
        let media = key(crate::trace::network(), true, false);
        let mut routes = manager();
        let working = Candidate::new(
            Route::CfWss,
            "kws2.working.example".into(),
            "working.example".into(),
            false,
        );
        let untested = Candidate::new(
            Route::CfWss,
            "kws2.untested.example".into(),
            "untested.example".into(),
            false,
        );

        let _ = routes.start(main, &working, now).unwrap();
        routes.record(main, &working, Evidence::Reachable, None, now);
        routes.record(main, &working, Evidence::ProtocolResponse, None, now);

        let mut main_candidates = vec![untested.clone(), working.clone()];
        routes.order(
            main,
            &mut main_candidates,
            now + Duration::from_secs(1),
            true,
        );
        assert_eq!(main_candidates[0], working);
        let mut media_candidates = vec![untested.clone(), working.clone()];
        routes.order(
            media,
            &mut media_candidates,
            now + Duration::from_secs(1),
            true,
        );
        assert_eq!(
            media_candidates,
            vec![untested, working],
            "a main WS/80 proof must not raise the same plaintext route for media"
        );
        assert_eq!(
            routes.diagnostics(main.epoch, now)["routes"][0]["tlsVerified"],
            false
        );
    }

    #[test]
    fn cellular_direct_cooldown_prefers_only_the_exact_verified_fallback() {
        let now = Instant::now();
        let cell_epoch = (1u64 << 3) | 2; // cellular
        let wifi_epoch = (2u64 << 3) | 1; // wifi
        let cell_main = key(cell_epoch, false, false);
        let cell_dc4_media = Scope {
            epoch: cell_epoch,
            dc: DcKey::new(4, true, false),
        };
        let wifi_main = key(wifi_epoch, false, false);
        let mut routes = manager();

        let direct = route(Route::DirectWss, "kws2.web.telegram.org");
        let ws80 = Candidate::new(
            Route::CfWss,
            "kws2.good.example".into(),
            "good.example".into(),
            false,
        );
        let ws80_dc4 = Candidate::new(
            Route::CfWss,
            "kws4.good.example".into(),
            "good.example".into(),
            false,
        );
        let ws80_other = Candidate::new(
            Route::CfWss,
            "kws4.other.example".into(),
            "other.example".into(),
            false,
        );

        // On cellular: DirectWss fails repeatedly and enters cooldown.
        let _ = routes.start(cell_main, &direct, now).unwrap();
        for _ in 0..2 {
            routes.record(cell_main, &direct, Evidence::NetworkDialFailure, None, now);
        }

        // Plaintext WS/80 succeeds on cellular main DC2.
        let _ = routes.start(cell_main, &ws80, now).unwrap();
        routes.record(cell_main, &ws80, Evidence::Reachable, None, now);
        routes.record(cell_main, &ws80, Evidence::ProtocolResponse, None, now);

        // Main DC2 promotes WS/80 ahead of failing DirectWss in automatic mode.
        let mut main_candidates = vec![direct.clone(), ws80.clone()];
        routes.order(cell_main, &mut main_candidates, now, true);
        assert_eq!(main_candidates[0], ws80);

        let mut override_candidates = vec![
            Candidate::new(
                Route::DirectWss,
                direct.host.clone(),
                "192.0.2.1".into(),
                true,
            ),
            ws80.clone(),
        ];
        routes.order(cell_main, &mut override_candidates, now, true);
        assert_eq!(override_candidates[0].kind, Route::DirectWss);

        let after_cooldown = now + routes.policy.max_backoff + Duration::from_secs(1);
        let mut recovering = vec![direct.clone(), ws80.clone()];
        routes.order(cell_main, &mut recovering, after_cooldown, true);
        assert_eq!(recovering[0], direct);

        // Main DC2 evidence must not promote a route for unrelated media.
        let mut media_candidates = vec![direct.clone(), ws80_other.clone(), ws80_dc4.clone()];
        routes.order(cell_dc4_media, &mut media_candidates, now, true);
        assert_eq!(media_candidates[0], direct);

        // Manual mode keeps configured order intact.
        let mut manual = vec![direct.clone(), ws80.clone()];
        routes.order(cell_main, &mut manual, now, false);
        assert_eq!(manual[0], direct);

        // Switching to Wi-Fi (new epoch) starts clean and keeps DirectWss first.
        let mut wifi_candidates = vec![direct.clone(), ws80.clone()];
        routes.order(
            wifi_main,
            &mut wifi_candidates,
            now + Duration::from_secs(1),
            true,
        );
        assert_eq!(wifi_candidates[0], direct);
    }

    #[test]
    fn failing_secondary_cf_domain_does_not_pause_family_while_healthy_ws80_exists() {
        let now = Instant::now();
        let scope = key((1u64 << 3) | 2, false, false);
        let media = key((1u64 << 3) | 2, true, false);
        let mut routes = manager();
        let good = Candidate::new(
            Route::CfWss,
            "kws2.good.example".into(),
            "good.example".into(),
            false,
        );
        let bad = Candidate::new(
            Route::CfWss,
            "kws2.bad.example".into(),
            "bad.example".into(),
            false,
        );

        // Establish a healthy WS/80 route.
        let (_, _) = routes.start(scope, &good, now).unwrap();
        routes.finish_family(scope, &good, Some(FailureClass::None), now);
        routes.record(scope, &good, Evidence::ProtocolResponse, None, now);

        // Repeated failures on another CF domain must not pause the CfWss family
        // or block concurrent dials for other DCs/media roles.
        for _ in 0..6 {
            let _ = routes.start(media, &bad, now);
            routes.finish_family(media, &bad, Some(FailureClass::Timeout), now);
        }
        assert_eq!(
            routes.diagnostics(scope.epoch, now)["cloudflare"]["state"],
            "closed"
        );
        let dc4_media = Scope {
            epoch: scope.epoch,
            dc: DcKey::new(4, true, false),
        };
        let good_dc4 = Candidate::new(
            Route::CfWss,
            "kws4.good.example".into(),
            "good.example".into(),
            false,
        );
        // Two concurrent in-flight dials must both be admitted while healthy CF exists.
        assert!(routes.start(media, &good, now).is_ok());
        assert!(routes.start(dc4_media, &good_dc4, now).is_ok());
    }

    #[test]
    fn mtproto_transport_error_on_one_dc_never_opens_family_breaker_for_other_dcs() {
        let now = Instant::now();
        let epoch = crate::trace::network();
        let dc1 = Scope {
            epoch,
            dc: DcKey::new(1, false, false),
        };
        let dc2 = Scope {
            epoch,
            dc: DcKey::new(2, false, false),
        };
        let cf_dc1 = Candidate::new(
            Route::CfWss,
            "kws1.cf.example".into(),
            "cf.example".into(),
            true,
        );
        let cf_dc2 = Candidate::new(
            Route::CfWss,
            "kws2.cf.example".into(),
            "cf.example".into(),
            true,
        );
        let routes = Mutex::new(manager());

        for _ in 0..6 {
            if let Ok(mut ru) = RouteUse::start(&routes, dc1, &cf_dc1) {
                ru.observe_at(
                    Evidence::TransportError(-404),
                    None,
                    FailureClass::Transport,
                    now,
                );
            }
        }
        assert_eq!(
            routes.lock().diagnostics(epoch, now)["cloudflare"]["state"],
            "closed"
        );
        assert!(RouteUse::start(&routes, dc2, &cf_dc2).is_ok());
    }

    #[test]
    fn diagnostics_reports_healthy_dc2_alongside_exhausted_dc1() {
        let now = Instant::now();
        let epoch = (3u64 << 3) | 1;
        let dc1 = Scope {
            epoch,
            dc: DcKey::new(1, false, false),
        };
        let dc2 = Scope {
            epoch,
            dc: DcKey::new(2, false, false),
        };
        let direct_dc2 = route(Route::DirectWss, "kws2.web.telegram.org");
        let mut routes = manager();

        let _ = routes.start(dc2, &direct_dc2, now).unwrap();
        routes.record(dc2, &direct_dc2, Evidence::ProtocolResponse, None, now);
        routes.record_exhausted(dc1, "family_cooling", 2, 0, now);

        let diag = routes.diagnostics(epoch, now);
        assert_eq!(diag["workingRoutes"], 1);
        assert_eq!(diag["routes"][0]["dc"], 2);
        assert_eq!(diag["exhausted"][0]["dc"], 1);
        assert_eq!(diag["exhausted"][0]["reason"], "family_cooling");
        assert_eq!(diag["exhausted"][0]["attempts"], 0);
    }

    #[test]
    fn hotfix_444_revokes_only_matching_preference_and_allows_recovery() {
        let now = Instant::now();
        let main = key(9, false, false);
        let media = key(9, true, false);
        let a = route(Route::CfWss, "kws2.example.org");
        let mut routes = manager();
        for scope in [main, media] {
            routes.start(scope, &a, now).unwrap();
            routes.record(scope, &a, Evidence::ProtocolResponse, None, now);
            routes.record(scope, &a, Evidence::Sustained, None, now);
        }
        routes.record(main, &a, Evidence::TransportError(-444), None, now);
        assert!(!routes.preferred.contains_key(&main));
        assert!(routes.preferred.contains_key(&media));
        assert!(!routes.health[&(main, a.clone())].response);
        assert!(routes.health[&(main, a.clone())].cooldown.is_none());
        routes.record(main, &a, Evidence::ProtocolResponse, None, now);
        assert!(routes.preferred.contains_key(&main));
    }

    #[test]
    fn invalid_envelope_revokes_only_the_implicated_candidate() {
        let now = Instant::now();
        let main = key((133 << 3) | 2, false, false);
        let media = key(main.epoch, true, false);
        let cf = route(Route::CfWss, "kws2.edge.co.uk");
        let mut routes = manager();
        for scope in [main, media] {
            routes.start(scope, &cf, now).unwrap();
            routes.record(scope, &cf, Evidence::ProtocolResponse, None, now);
            routes.record(scope, &cf, Evidence::Sustained, None, now);
        }
        routes.record(main, &cf, Evidence::InvalidEnvelope, None, now);
        assert!(!routes.preferred.contains_key(&main));
        assert!(routes.preferred.contains_key(&media));
        assert_eq!(routes.diagnostics(main.epoch, now)["workingRoutes"], 1);
    }

    #[test]
    fn a_queued_hint_write_cannot_restore_revoked_evidence() {
        let now = Instant::now();
        let scope = key((134 << 3) | 2, false, false);
        let direct = route(Route::DirectWss, "kws2.web.telegram.org");
        assert!(direct.cacheable());
        let identity_before = *NETWORK_ID.lock();
        set_network_identity(scope.epoch, 134);
        let path =
            std::env::temp_dir().join(format!("tgws-revoked-hint-{}.json", std::process::id()));
        let mut routes = manager();
        routes.path = Some(path.clone());
        routes.start(scope, &direct, now).unwrap();
        let initial_write = routes.record(scope, &direct, Evidence::Sustained, None, now);
        let revocation_write = routes.record(scope, &direct, Evidence::InvalidEnvelope, None, now);
        *NETWORK_ID.lock() = identity_before;
        assert_eq!(initial_write.as_ref(), Some(&path));
        assert_eq!(revocation_write.as_ref(), Some(&path));
        for job in [revocation_write, initial_write] {
            flush_hint_snapshot(job.unwrap(), &routes.pending_hint_write);
        }
        assert!(path.exists());
        assert!(read_hints(&path, unix_time()).is_empty());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn diagnostics_exposes_secure_failures_and_working_routes_for_cellular_suggestion() {
        let now = Instant::now();
        let epoch = (1u64 << 3) | 2;
        let scope = key(epoch, false, false);
        let mut routes = manager();
        let direct = route(Route::DirectWss, "kws2.web.telegram.org");
        let cf_wss = route(Route::CfWss, "kws2.cf.example");

        let _ = routes.start(scope, &direct, now).unwrap();
        routes.record(scope, &direct, Evidence::NetworkDialFailure, None, now);
        routes.record(scope, &direct, Evidence::NetworkDialFailure, None, now);
        let _ = routes.start(scope, &cf_wss, now).unwrap();
        routes.record(scope, &cf_wss, Evidence::DialFailure, None, now);

        let diag = routes.diagnostics(epoch, now);
        assert_eq!(diag["network"], 2);
        assert_eq!(diag["secureFailures"], 3);
        assert_eq!(diag["workingRoutes"], 0);
        assert_eq!(diag["directDegraded"], true);
    }

    #[test]
    fn dc1_cf_failure_does_not_block_independent_dc2() {
        let now = Instant::now();
        let epoch = (4u64 << 3) | 1; // cold epoch with no prior healthy routes
        let dc1 = Scope {
            epoch,
            dc: DcKey::new(1, false, false),
        };
        let dc2 = Scope {
            epoch,
            dc: DcKey::new(2, false, false),
        };
        let cf_dc1 = Candidate::new(
            Route::CfWss,
            "kws1.cf.example".into(),
            "cf.example".into(),
            true,
        );
        let cf_dc2 = Candidate::new(
            Route::CfWss,
            "kws2.cf.example".into(),
            "cf.example".into(),
            true,
        );
        let mut routes = manager();

        for _ in 0..FAMILY_THRESHOLD {
            assert_eq!(
                routes.start(dc1, &cf_dc1, now),
                Ok((false, Some(FamilyAttempt::Dial)))
            );
        }
        for _ in 0..FAMILY_THRESHOLD {
            routes.finish_family(dc1, &cf_dc1, Some(FailureClass::Timeout), now);
        }
        // DC1 is cooled down, DC2 must remain admitted even on a cold epoch.
        assert_eq!(
            routes.start(dc1, &cf_dc1, now),
            Err(SkipReason::FamilyCooling)
        );
        assert_eq!(
            routes.start(dc2, &cf_dc2, now),
            Ok((false, Some(FamilyAttempt::Dial)))
        );
        routes.finish_family(dc2, &cf_dc2, Some(FailureClass::None), now);
        routes.record(dc2, &cf_dc2, Evidence::ProtocolResponse, None, now);
        assert_eq!(routes.diagnostics(epoch, now)["workingRoutes"], 1);
    }

    #[test]
    fn dc1_media_cf_failure_does_not_block_dc1_main() {
        let now = Instant::now();
        let epoch = (5u64 << 3) | 1;
        let dc1_media = Scope {
            epoch,
            dc: DcKey::new(1, true, false),
        };
        let dc1_main = Scope {
            epoch,
            dc: DcKey::new(1, false, false),
        };
        let cf_media = Candidate::new(
            Route::CfWss,
            "kws1.cf.example".into(),
            "cf.example".into(),
            true,
        );
        let cf_main = Candidate::new(
            Route::CfWss,
            "kws1.cf.example".into(),
            "cf.example".into(),
            true,
        );
        let mut routes = manager();

        for _ in 0..FAMILY_THRESHOLD {
            assert_eq!(
                routes.start(dc1_media, &cf_media, now),
                Ok((false, Some(FamilyAttempt::Dial)))
            );
        }
        for _ in 0..FAMILY_THRESHOLD {
            routes.finish_family(dc1_media, &cf_media, Some(FailureClass::Timeout), now);
        }
        assert_eq!(
            routes.start(dc1_media, &cf_media, now),
            Err(SkipReason::FamilyCooling)
        );
        assert_eq!(
            routes.start(dc1_main, &cf_main, now),
            Ok((false, Some(FamilyAttempt::Dial)))
        );
    }

    #[test]
    fn failing_cf_endpoint_does_not_block_alternative_cf_endpoint_on_same_dc() {
        let now = Instant::now();
        let epoch = (6u64 << 3) | 1;
        let dc1 = Scope {
            epoch,
            dc: DcKey::new(1, false, false),
        };
        let cf_bad = Candidate::new(
            Route::CfWss,
            "kws1.bad.example".into(),
            "bad.example".into(),
            true,
        );
        let cf_good = Candidate::new(
            Route::CfWss,
            "kws1.good.example".into(),
            "good.example".into(),
            true,
        );
        let mut routes = manager();

        for _ in 0..FAMILY_THRESHOLD {
            assert_eq!(
                routes.start(dc1, &cf_bad, now),
                Ok((false, Some(FamilyAttempt::Dial)))
            );
        }
        for _ in 0..FAMILY_THRESHOLD {
            routes.finish_family(dc1, &cf_bad, Some(FailureClass::Timeout), now);
        }
        assert_eq!(
            routes.start(dc1, &cf_bad, now),
            Err(SkipReason::FamilyCooling)
        );
        assert_eq!(
            routes.start(dc1, &cf_good, now),
            Ok((false, Some(FamilyAttempt::Dial)))
        );
    }

    #[test]
    fn multi_account_concurrent_dcs_isolate_failing_dc1_from_healthy_dc2_and_dc5() {
        let now = Instant::now();
        let epoch = (7u64 << 3) | 1;
        let dc1 = Scope {
            epoch,
            dc: DcKey::new(1, false, false),
        };
        let dc2 = Scope {
            epoch,
            dc: DcKey::new(2, false, false),
        };
        let dc5 = Scope {
            epoch,
            dc: DcKey::new(5, false, false),
        };
        let cf_dc1 = Candidate::new(
            Route::CfWss,
            "kws1.cf.example".into(),
            "cf.example".into(),
            true,
        );
        let cf_dc2 = Candidate::new(
            Route::CfWss,
            "kws2.cf.example".into(),
            "cf.example".into(),
            true,
        );
        let cf_dc5 = Candidate::new(
            Route::CfWss,
            "kws5.cf.example".into(),
            "cf.example".into(),
            true,
        );
        let mut routes = manager();

        // Account A (DC1) hits repeated timeouts and enters bounded backoff.
        for _ in 0..FAMILY_THRESHOLD {
            assert_eq!(
                routes.start(dc1, &cf_dc1, now),
                Ok((false, Some(FamilyAttempt::Dial)))
            );
        }
        for _ in 0..FAMILY_THRESHOLD {
            routes.finish_family(dc1, &cf_dc1, Some(FailureClass::Timeout), now);
        }
        assert_eq!(
            routes.start(dc1, &cf_dc1, now),
            Err(SkipReason::FamilyCooling)
        );

        // Account B (DC2) and Account C (DC5) connect concurrently without interference.
        assert_eq!(
            routes.start(dc2, &cf_dc2, now),
            Ok((false, Some(FamilyAttempt::Dial)))
        );
        assert_eq!(
            routes.start(dc5, &cf_dc5, now),
            Ok((false, Some(FamilyAttempt::Dial)))
        );
        routes.finish_family(dc2, &cf_dc2, Some(FailureClass::None), now);
        routes.record(dc2, &cf_dc2, Evidence::ProtocolResponse, None, now);
        routes.finish_family(dc5, &cf_dc5, Some(FailureClass::None), now);
        routes.record(dc5, &cf_dc5, Evidence::ProtocolResponse, None, now);

        // DC1 remains cooled down (protected against reconnect storms) while DC2 and DC5 stay healthy.
        assert_eq!(
            routes.start(dc1, &cf_dc1, now + Duration::from_secs(2)),
            Err(SkipReason::FamilyCooling)
        );
        assert_eq!(routes.diagnostics(epoch, now)["workingRoutes"], 2);
    }

    #[test]
    fn worker_failure_does_not_cool_other_worker_with_same_destination() {
        let now = Instant::now();
        let epoch = (11u64 << 3) | 1;
        let dc1_main = Scope {
            epoch,
            dc: DcKey::new(1, false, false),
        };
        let dc1_media = Scope {
            epoch,
            dc: DcKey::new(1, true, false),
        };
        let dc2_main = Scope {
            epoch,
            dc: DcKey::new(2, false, false),
        };
        let worker_a = Candidate::new(
            Route::WorkerWss,
            "worker-a.example".into(),
            "192.0.2.44".into(),
            true,
        );
        let worker_b = Candidate::new(
            Route::WorkerWss,
            "worker-b.example".into(),
            "192.0.2.44".into(),
            true,
        );
        let mut routes = manager();

        // Four dial timeouts on Worker A cool only Worker A for DC1 main.
        for _ in 0..FAMILY_THRESHOLD {
            assert_eq!(
                routes.start(dc1_main, &worker_a, now),
                Ok((false, Some(FamilyAttempt::Dial)))
            );
        }
        for _ in 0..FAMILY_THRESHOLD {
            routes.finish_family(dc1_main, &worker_a, Some(FailureClass::Timeout), now);
        }
        assert_eq!(
            routes.start(dc1_main, &worker_a, now),
            Err(SkipReason::FamilyCooling)
        );

        // Independent Worker B with the same Telegram destination IP is NOT blocked.
        assert_eq!(
            routes.start(dc1_main, &worker_b, now),
            Ok((false, Some(FamilyAttempt::Dial)))
        );
        routes.finish_family(dc1_main, &worker_b, Some(FailureClass::None), now);
        routes.record(dc1_main, &worker_b, Evidence::ProtocolResponse, None, now);

        // Same Worker A on media role and on DC2 is also isolated.
        assert_eq!(
            routes.start(dc1_media, &worker_a, now),
            Ok((false, Some(FamilyAttempt::Dial)))
        );
        assert_eq!(
            routes.start(dc2_main, &worker_a, now),
            Ok((false, Some(FamilyAttempt::Dial)))
        );

        // After cooldown expires, Worker A admits exactly one half-open probe.
        let after = now + Duration::from_secs(5);
        assert_eq!(
            routes.start(dc1_main, &worker_a, after),
            Ok((false, Some(FamilyAttempt::Probe)))
        );
        assert_eq!(
            routes.start(dc1_main, &worker_a, after),
            Err(SkipReason::FamilyCooling)
        );
        // Cancelling the probe releases the slot cleanly.
        routes.finish_family(dc1_main, &worker_a, None, after);
        assert_eq!(
            routes.start(dc1_main, &worker_a, after),
            Ok((false, Some(FamilyAttempt::Probe)))
        );
    }

    #[test]
    fn breaker_storage_prunes_stale_entries_and_caps_size_in_same_epoch() {
        let now = Instant::now();
        let epoch = (12u64 << 3) | 1;
        let mut routes = manager();

        // Populate 6 DCs x 2 roles x 32 CF endpoints = 384 distinct breakers in the same epoch.
        for dc in 1i32..=6 {
            for media in [false, true] {
                let scope = Scope {
                    epoch,
                    dc: DcKey::new(dc, media, false),
                };
                for idx in 0..32 {
                    let cand = Candidate::new(
                        Route::CfWss,
                        format!("kws{dc}.cf-{idx}.example"),
                        format!("cf-{idx}.example"),
                        true,
                    );
                    assert_eq!(
                        routes.start(scope, &cand, now),
                        Ok((false, Some(FamilyAttempt::Dial)))
                    );
                    routes.finish_family(scope, &cand, Some(FailureClass::None), now);
                }
            }
        }
        assert!(
            routes.family.len() <= MAX_BREAKERS,
            "family len {} exceeded cap {}",
            routes.family.len(),
            MAX_BREAKERS
        );
        assert!(routes.health.len() <= MAX_ROUTES);

        // Add one active cooldown breaker and one active in-flight permit.
        let scope_keep = Scope {
            epoch,
            dc: DcKey::new(1, false, false),
        };
        let cooling_cand = Candidate::new(
            Route::CfWss,
            "kws1.cooling.example".into(),
            "cooling.example".into(),
            true,
        );
        for _ in 0..FAMILY_THRESHOLD {
            assert_eq!(
                routes.start(scope_keep, &cooling_cand, now),
                Ok((false, Some(FamilyAttempt::Dial)))
            );
        }
        for _ in 0..FAMILY_THRESHOLD {
            routes.finish_family(scope_keep, &cooling_cand, Some(FailureClass::Timeout), now);
        }
        let inflight_cand = Candidate::new(
            Route::CfWss,
            "kws1.inflight.example".into(),
            "inflight.example".into(),
            true,
        );
        assert_eq!(
            routes.start(scope_keep, &inflight_cand, now),
            Ok((false, Some(FamilyAttempt::Dial)))
        );

        // Advance time by 2 hours in the SAME epoch and trigger order().
        let later = now + Duration::from_secs(2 * 3600);
        let mut dummy = vec![cooling_cand.clone()];
        routes.order(scope_keep, &mut dummy, later, true);

        // Stale entries are gone; active in-flight permit is preserved.
        assert_eq!(routes.family.len(), 1);
        assert!(routes
            .family
            .contains_key(&Manager::breaker_key(scope_keep, &inflight_cand)));
    }

    #[test]
    fn stale_evicted_breaker_attempt_cannot_mutate_recreated_breaker() {
        let now = Instant::now();
        let epoch = (13u64 << 3) | 1;
        let scope = Scope {
            epoch,
            dc: DcKey::new(2, false, false),
        };
        let cand = Candidate::new(
            Route::CfWss,
            "kws2.reborn.example".into(),
            "reborn.example".into(),
            true,
        );
        let mut routes = manager();

        let (_, first_attempt) = routes.start_with_gen(scope, &cand, now).unwrap();
        let (_, old_gen) = first_attempt.unwrap();
        routes.finish_family_gen(scope, &cand, Some(old_gen), Some(FailureClass::None), now);

        // Evict by TTL in same epoch.
        let later = now + Duration::from_secs(2 * 3600);
        routes.prune_breakers(epoch, later);
        assert!(!routes
            .family
            .contains_key(&Manager::breaker_key(scope, &cand)));

        // Recreate fresh breaker with a newer generation.
        let (_, second_attempt) = routes.start_with_gen(scope, &cand, later).unwrap();
        let (_, new_gen) = second_attempt.unwrap();
        assert_ne!(old_gen, new_gen);

        // Late failure from old_gen must NOT alter the new breaker's in_flight or failure count.
        routes.finish_family_gen(
            scope,
            &cand,
            Some(old_gen),
            Some(FailureClass::Timeout),
            later,
        );
        let fresh = routes
            .family
            .get(&Manager::breaker_key(scope, &cand))
            .unwrap();
        assert_eq!(fresh.in_flight, 1);
        assert_eq!(fresh.consecutive, 0);
    }

    #[test]
    fn ws80_failure_does_not_cool_wss443_on_same_cf_domain() {
        let now = Instant::now();
        let epoch = (14u64 << 3) | 1;
        let scope = Scope {
            epoch,
            dc: DcKey::new(1, false, false),
        };
        let ws80 = Candidate::new(
            Route::CfWss,
            "kws1.cf.example".into(),
            "cf.example".into(),
            false,
        );
        let wss443 = Candidate::new(
            Route::CfWss,
            "kws1.cf.example".into(),
            "cf.example".into(),
            true,
        );
        let mut routes = manager();

        for _ in 0..FAMILY_THRESHOLD {
            assert_eq!(
                routes.start(scope, &ws80, now),
                Ok((false, Some(FamilyAttempt::Dial)))
            );
        }
        for _ in 0..FAMILY_THRESHOLD {
            routes.finish_family(scope, &ws80, Some(FailureClass::Timeout), now);
        }
        assert_eq!(
            routes.start(scope, &ws80, now),
            Err(SkipReason::FamilyCooling)
        );
        assert_eq!(
            routes.start(scope, &wss443, now),
            Ok((false, Some(FamilyAttempt::Dial)))
        );
    }

    #[test]
    fn diagnostics_reports_all_seven_transports_and_auto_eligibility_without_secrets() {
        let now = Instant::now();
        let wifi_epoch = crate::trace::change_network(1, 7771, true);
        let prev_wifi =
            crate::config::CF_WS80_WIFI.swap(false, std::sync::atomic::Ordering::Relaxed);
        let prev_h2 =
            crate::cf_h2::CF_H2_MEDIA_ENABLED.swap(false, std::sync::atomic::Ordering::Relaxed);
        let prev_cf =
            crate::config::CFPROXY_ENABLED.swap(true, std::sync::atomic::Ordering::Relaxed);

        let mut routes = manager();
        let dc2_main = Scope {
            epoch: wifi_epoch,
            dc: DcKey::new(2, false, false),
        };
        let direct = Candidate::new(
            Route::DirectWss,
            "kws2.web.telegram.org".into(),
            "149.154.167.220".into(),
            true,
        );

        // Single protocol response is NOT enough for AUTO eligibility.
        assert!(routes.start(dc2_main, &direct, now).is_ok());
        routes.record(dc2_main, &direct, Evidence::ProtocolResponse, None, now);
        let diag1 = routes.diagnostics(wifi_epoch, now);
        let transports1 = diag1["transports"].as_array().expect("transports array");
        let names: Vec<&str> = transports1
            .iter()
            .filter_map(|t| t["transport"].as_str())
            .collect();
        assert_eq!(
            names,
            vec![
                "DirectWss",
                "CfWss443",
                "CfWs80",
                "WorkerWss443",
                "WorkerWs80",
                "CfH2Media",
                "TcpFallback"
            ]
        );
        let direct1 = transports1
            .iter()
            .find(|t| t["transport"] == "DirectWss")
            .unwrap();
        assert_eq!(
            direct1["auto_eligible"], false,
            "single probe must not prove stability"
        );
        assert_eq!(direct1["verified_responses"], 1);
        let cf_ws80_off = transports1
            .iter()
            .find(|t| t["transport"] == "CfWs80")
            .unwrap();
        assert_eq!(cf_ws80_off["enabled"], false);
        assert_eq!(cf_ws80_off["auto_eligible"], false);

        // Sustained protocol responses (>= 2) make DirectWss AUTO-eligible.
        routes.record(
            dc2_main,
            &direct,
            Evidence::Sustained,
            None,
            now + Duration::from_secs(1),
        );
        routes.record(
            dc2_main,
            &direct,
            Evidence::Sustained,
            None,
            now + Duration::from_secs(2),
        );
        let diag2 = routes.diagnostics(wifi_epoch, now + Duration::from_secs(2));
        let direct2 = diag2["transports"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["transport"] == "DirectWss")
            .unwrap();
        assert_eq!(direct2["auto_eligible"], true);
        assert_eq!(direct2["dc"], 2);
        assert_eq!(direct2["role"], "main");

        // Ensure diagnostics JSON contains no proxy secret.
        let secret = crate::config::PROXY_SECRET.read().clone();
        if !secret.is_empty() {
            assert!(!diag2.to_string().contains(&secret));
        }

        crate::config::CF_WS80_WIFI.store(prev_wifi, std::sync::atomic::Ordering::Relaxed);
        crate::cf_h2::CF_H2_MEDIA_ENABLED.store(prev_h2, std::sync::atomic::Ordering::Relaxed);
        crate::config::CFPROXY_ENABLED.store(prev_cf, std::sync::atomic::Ordering::Relaxed);
    }

    #[test]
    fn breaker_hard_cap_refuses_new_key_when_256_active_cooldowns_fill_table() {
        let now = Instant::now();
        let epoch = (15u64 << 3) | 1;
        let mut routes = manager();

        // Fill all MAX_BREAKERS (256) slots across 10 scopes with active cooldowns (in_flight == 0).
        for i in 0..MAX_BREAKERS {
            let dc = (i % 5 + 1) as i32;
            let media = (i / 5) % 2 == 1;
            let scope = Scope {
                epoch,
                dc: DcKey::new(dc, media, false),
            };
            let cand = Candidate::new(
                Route::CfWss,
                format!("kws{dc}.cool{i}.example"),
                format!("cool{i}.example"),
                true,
            );
            for _ in 0..FAMILY_THRESHOLD {
                assert_eq!(
                    routes.start(scope, &cand, now),
                    Ok((false, Some(FamilyAttempt::Dial)))
                );
            }
            for _ in 0..FAMILY_THRESHOLD {
                routes.finish_family(scope, &cand, Some(FailureClass::Timeout), now);
            }
        }
        assert_eq!(routes.family.len(), MAX_BREAKERS);

        // 257th distinct CF key MUST be refused without growing past MAX_BREAKERS.
        let overflow_scope = Scope {
            epoch,
            dc: DcKey::new(2, false, false),
        };
        let overflow_cand = Candidate::new(
            Route::CfWss,
            "kws2.overflow.example".into(),
            "overflow.example".into(),
            true,
        );
        assert_eq!(
            routes.start(overflow_scope, &overflow_cand, now),
            Err(SkipReason::FamilyBudget)
        );
        assert_eq!(routes.family.len(), MAX_BREAKERS);

        // Existing active cooldowns remain intact and DirectWss is unaffected.
        let first_scope = Scope {
            epoch,
            dc: DcKey::new(1, false, false),
        };
        let first_cand = Candidate::new(
            Route::CfWss,
            "kws1.cool0.example".into(),
            "cool0.example".into(),
            true,
        );
        assert_eq!(
            routes.start(first_scope, &first_cand, now),
            Err(SkipReason::FamilyCooling)
        );
        let direct = route(Route::DirectWss, "kws2.web.telegram.org");
        assert_eq!(
            routes.start(overflow_scope, &direct, now),
            Ok((false, None))
        );

        // After cooldowns expire, inactive entries can be evicted for the new key while staying <= 256.
        let later = now + Duration::from_secs(120);
        assert!(routes.start(overflow_scope, &overflow_cand, later).is_ok());
        assert!(routes.family.len() <= MAX_BREAKERS);
    }

    #[test]
    fn breaker_hard_cap_refuses_new_key_when_256_in_flight_permits_fill_table() {
        let now = Instant::now();
        let epoch = (16u64 << 3) | 1;
        let mut routes = manager();

        let mut first_pair = None;
        for i in 0..MAX_BREAKERS {
            let dc = (i % 5 + 1) as i32;
            let media = (i / 5) % 2 == 1;
            let scope = Scope {
                epoch,
                dc: DcKey::new(dc, media, false),
            };
            let cand = Candidate::new(
                Route::CfWss,
                format!("kws{dc}.inflight{i}.example"),
                format!("inflight{i}.example"),
                true,
            );
            assert_eq!(
                routes.start(scope, &cand, now),
                Ok((false, Some(FamilyAttempt::Dial)))
            );
            if i == 0 {
                first_pair = Some((scope, cand));
            }
        }
        assert_eq!(routes.family.len(), MAX_BREAKERS);

        // 257th key MUST be refused with FamilyBudget while all 256 hold in-flight permits.
        let overflow_scope = Scope {
            epoch,
            dc: DcKey::new(4, false, false),
        };
        let overflow_cand = Candidate::new(
            Route::CfWss,
            "kws4.overflow.example".into(),
            "overflow.example".into(),
            true,
        );
        assert_eq!(
            routes.start(overflow_scope, &overflow_cand, now),
            Err(SkipReason::FamilyBudget)
        );
        assert_eq!(routes.family.len(), MAX_BREAKERS);

        // Releasing one in-flight permit (without failure -> inactive) allows admitting the new key.
        let (first_scope, first_cand) = first_pair.unwrap();
        routes.finish_family(first_scope, &first_cand, None, now);
        assert_eq!(
            routes.start(overflow_scope, &overflow_cand, now),
            Ok((false, Some(FamilyAttempt::Dial)))
        );
        assert_eq!(routes.family.len(), MAX_BREAKERS);
    }

    #[test]
    fn breaker_half_open_cancel_ttl_and_concurrent_admission_respect_hard_cap() {
        use std::sync::Barrier;

        let now = Instant::now();
        let epoch = (17u64 << 3) | 1;
        let routes = Mutex::new(manager());

        // Half-open probe cancellation releases permit and keeps table bounded.
        let scope0 = Scope {
            epoch,
            dc: DcKey::new(1, false, false),
        };
        let cand0 = Candidate::new(
            Route::CfWss,
            "kws1.ho.example".into(),
            "ho.example".into(),
            true,
        );
        {
            let mut m = routes.lock();
            for _ in 0..FAMILY_THRESHOLD {
                assert!(m.start(scope0, &cand0, now).is_ok());
            }
            for _ in 0..FAMILY_THRESHOLD {
                m.finish_family(scope0, &cand0, Some(FailureClass::Timeout), now);
            }
        }
        let after = now + Duration::from_secs(10);
        let (rp, fam) = routes.lock().start_with_gen(scope0, &cand0, after).unwrap();
        assert_eq!(fam.map(|(k, _)| k), Some(FamilyAttempt::Probe));
        let probe = RouteUse {
            manager: &routes,
            scope: scope0,
            candidate: &cand0,
            route_probe: rp,
            family: fam,
            started: after,
        };
        assert_eq!(
            routes.lock().start(scope0, &cand0, after),
            Err(SkipReason::FamilyCooling)
        );
        drop(probe); // Cancelled probe releases in_flight
        assert_eq!(
            routes.lock().start(scope0, &cand0, after),
            Ok((false, Some(FamilyAttempt::Probe)))
        );
        routes
            .lock()
            .finish_family(scope0, &cand0, Some(FailureClass::None), after);

        // Concurrent admission of 320 distinct keys must never exceed MAX_BREAKERS.
        let barrier = Barrier::new(8);
        std::thread::scope(|threads| {
            for t in 0..8usize {
                let (routes, barrier) = (&routes, &barrier);
                threads.spawn(move || {
                    barrier.wait();
                    for j in 0..40usize {
                        let id = t * 40 + j;
                        let dc = (id % 5 + 1) as i32;
                        let s = Scope {
                            epoch,
                            dc: DcKey::new(dc, false, false),
                        };
                        let c = Candidate::new(
                            Route::CfWss,
                            format!("kws{dc}.conc{id}.example"),
                            format!("conc{id}.example"),
                            true,
                        );
                        let mut m = routes.lock();
                        let _ = m.start(s, &c, after);
                        assert!(m.family.len() <= MAX_BREAKERS);
                    }
                });
            }
        });
        assert!(routes.lock().family.len() <= MAX_BREAKERS);

        // After TTL expires (with in_flight released), prune clears stale entries.
        let mut m = routes.lock();
        for state in m.family.values_mut() {
            state.in_flight = 0;
        }
        m.prune_breakers(epoch, after + Duration::from_secs(3600));
        assert_eq!(m.family.len(), 0);
    }

    #[test]
    fn adaptive_new_peer_does_not_inherit_the_previous_hold() {
        let mut quality = ResponseQuality::default();
        let now = Instant::now();
        for _ in 0..3 {
            quality.observe(
                Some("192.0.2.1:443".parse().unwrap()),
                4000,
                now,
                Duration::from_secs(20),
            );
        }
        assert!(quality.degraded(now));
        quality.observe(
            Some("192.0.2.2:443".parse().unwrap()),
            100,
            now,
            Duration::from_secs(20),
        );
        assert!(!quality.degraded(now));
    }

    #[test]
    fn adaptive_quality_requires_three_comparable_slow_replies_and_respects_scope_and_hold() {
        let _mode = crate::config::TestRouteMode::new(RouteMode::Automatic);
        for epoch in [9, 18] {
            let scope = key(epoch, true, false);
            let start = Instant::now();
            let tls = route(Route::DirectWss, "kws2-1.web.telegram.org");
            let plain = Candidate {
                secure: false,
                ..route(Route::CfWss, "kws2.test.example")
            };
            let peer = Some("192.0.2.1:443".parse().unwrap());
            let second = Some("192.0.2.2:443".parse().unwrap());
            let mut m = manager();
            m.start_route(scope, &tls, start).unwrap();
            m.start_route(scope, &plain, start).unwrap();
            m.record(scope, &tls, Evidence::ProtocolResponse, peer, start);
            let plan = [tls.clone(), plain.clone()];
            // A faster plain path, two delays on one address and one on a
            // different address, then a short delay, cannot displace TLS.
            for (p, ms) in [
                (peer, 3500),
                (peer, 3100),
                (second, 3300),
                (peer, 200),
                (peer, 3000),
                (peer, 3200),
            ] {
                m.record(scope, &tls, Evidence::ReplyLatency(ms), p, start);
                m.record(scope, &tls, Evidence::ProtocolResponse, p, start);
                m.record(scope, &plain, Evidence::ProtocolResponse, None, start);
                let mut candidates = plan.clone();
                m.order(scope, &mut candidates, start, true);
                assert_eq!(candidates[0], tls);
                assert_eq!(m.h2_position(scope, &candidates, start), 1);
                assert_eq!(m.take_tls_probe_candidate(scope, &plan, start), None);
            }
            m.record(scope, &tls, Evidence::ReplyLatency(3150), peer, start);
            m.record(scope, &tls, Evidence::ProtocolResponse, peer, start);
            m.record(scope, &plain, Evidence::ProtocolResponse, None, start);
            assert_eq!(
                m.diagnostics(epoch, start)["lastChange"]["reason"],
                "slow_replies"
            );
            m.record(scope, &tls, Evidence::ReplyLatency(100), peer, start);
            let mut candidates = plan.clone();
            m.order(
                scope,
                &mut candidates,
                start + Duration::from_secs(15),
                true,
            );
            assert_eq!(
                candidates[0], plain,
                "hold down survives a single early reply"
            );
            assert_eq!(m.h2_position(scope, &candidates, start), 0);
            let main = key(epoch, false, false);
            let mut independent = plan.clone();
            m.order(main, &mut independent, start, true);
            assert_eq!(independent[0], tls);
            let recovered = start + Duration::from_secs(21);
            m.record(scope, &tls, Evidence::ProtocolResponse, peer, recovered);
            m.order(scope, &mut candidates, recovered, true);
            assert_eq!(candidates[0], tls);
            assert_eq!(
                m.diagnostics(epoch, recovered)["lastChange"]["reason"],
                "tls_recovered"
            );
        }
    }

    #[test]
    fn adaptive_tls_outweighs_plain_or_tcp_until_repeated_failures() {
        let _mode = crate::config::TestRouteMode::new(RouteMode::Automatic);
        for epoch in [9, 18] {
            let scope = key(epoch, false, false);
            let now = Instant::now();
            let tls = route(Route::WorkerWss, "worker.example");
            for kind in [Route::CfWss, Route::Tcp] {
                let plain = Candidate {
                    secure: false,
                    ..route(kind, "fallback.example")
                };
                let mut plan = [plain.clone(), tls.clone()];
                let mut m = manager();
                m.start_route(scope, &tls, now).unwrap();
                m.start_route(scope, &plain, now).unwrap();
                m.record(scope, &tls, Evidence::ProtocolResponse, None, now);
                m.record(scope, &tls, Evidence::ResponseTimeout, None, now);
                m.record(scope, &plain, Evidence::ProtocolResponse, None, now);
                m.order(scope, &mut plan, now, true);
                assert_eq!(plan[0], tls);
                m.record(scope, &tls, Evidence::ResponseTimeout, None, now);
                m.record(scope, &plain, Evidence::ProtocolResponse, None, now);
                m.order(scope, &mut plan, now, true);
                assert_eq!(plan[0], plain);
                let later = now + Duration::from_secs(120);
                assert_eq!(
                    m.take_tls_probe_candidate(scope, &plan, later),
                    Some(tls.clone())
                );
                m.record(scope, &tls, Evidence::TransportVerified, None, later);
                m.order(scope, &mut plan, later, true);
                assert_eq!(plan[0], plain);
                m.record(scope, &tls, Evidence::ProtocolResponse, None, later);
                m.order(scope, &mut plan, later, true);
                assert_eq!(plan[0], tls);
            }
        }
    }

    #[test]
    fn adaptive_cf_timeouts_do_not_disable_unrelated_main_or_media_dcs() {
        let _mode = crate::config::TestRouteMode::new(RouteMode::Automatic);
        let scope = key(9, true, false);
        let mut m = manager();
        let now = Instant::now();
        for host in ["kws2.a.example", "kws2.b.example"] {
            let c = route(Route::CfWss, host);
            m.start_route(scope, &c, now).unwrap();
            m.record_cf_path_timeout(scope, &c, now);
        }
        assert_eq!(m.scoped_cf_gate(scope, now), CfTlsEpochGate::Cooling);
        assert_eq!(
            m.scoped_cf_gate(key(9, false, false), now),
            CfTlsEpochGate::Allow
        );
        assert_eq!(
            m.scoped_cf_gate(
                Scope {
                    dc: DcKey::new(4, true, false),
                    ..scope
                },
                now
            ),
            CfTlsEpochGate::Allow
        );
    }

    #[test]
    fn adaptive_mobile_recovery_has_a_tls_candidate_after_plain_success() {
        let scope = key(10, false, false);
        let _mode = crate::config::TestRouteMode::new(RouteMode::Automatic);
        let now = Instant::now();
        let tls = route(Route::CfWss, "kws2.edge.example");
        let plain = Candidate {
            secure: false,
            ..tls.clone()
        };
        let mut routes = manager();
        routes.start_route(scope, &tls, now).unwrap();
        routes.start_route(scope, &plain, now).unwrap();
        routes.record(scope, &tls, Evidence::NetworkDialFailure, None, now);
        routes.record(scope, &plain, Evidence::ProtocolResponse, None, now);
        assert_eq!(
            routes.take_tls_probe_candidate(scope, &[tls.clone(), plain], now),
            Some(tls)
        );
    }
    #[test]
    fn wifi_tls_recovery_tries_an_alternative_and_promotes_only_protocol_proof() {
        use crate::config::CF_WS80_WIFI;
        use std::sync::atomic::Ordering::Relaxed;
        struct Restore(bool);
        impl Drop for Restore {
            fn drop(&mut self) {
                CF_WS80_WIFI.store(self.0, Relaxed);
            }
        }
        let _restore = Restore(CF_WS80_WIFI.swap(true, Relaxed));
        let now = Instant::now();
        let due = now + Duration::from_secs(120);
        let scope = key(9, false, false);
        let direct = route(Route::DirectWss, "kws2.web.telegram.org");
        let cf = route(Route::CfWss, "kws2.edge.example");
        let worker = route(Route::WorkerWss, "worker.example");
        let plain = Candidate {
            secure: false,
            ..cf.clone()
        };
        for alternate in [cf, worker] {
            let mut routes = manager();
            let plan = [direct.clone(), alternate.clone(), plain.clone()];
            for candidate in &plan {
                routes.start_route(scope, candidate, now).unwrap();
                let evidence = if candidate.secure {
                    Evidence::NetworkDialFailure
                } else {
                    Evidence::ProtocolResponse
                };
                routes.record(scope, candidate, evidence, None, now);
            }
            let mut warm = plan.clone();
            routes.order(scope, &mut warm, now, true);
            assert_eq!(warm[0], plain);
            assert_eq!(
                routes.diagnostics(scope.epoch, now)["routes"][0]["secure"],
                false
            );
            assert_eq!(
                routes.take_tls_probe_candidate(scope, &warm, now),
                Some(direct.clone())
            );
            routes.record(scope, &direct, Evidence::NetworkDialFailure, None, now);
            assert_eq!(
                routes.take_tls_probe_candidate(scope, &warm, due - Duration::from_millis(1)),
                None
            );
            assert_eq!(
                routes.take_tls_probe_candidate(scope, &warm, due),
                Some(alternate.clone())
            );
            routes.record(scope, &alternate, Evidence::TransportVerified, None, due);
            let mut after_upgrade = plan.clone();
            routes.order(scope, &mut after_upgrade, due, true);
            assert_eq!(after_upgrade[0], plain);
            routes.record(scope, &alternate, Evidence::ProtocolResponse, None, due);
            routes.record(scope, &plain, Evidence::Sustained, None, due);
            let mut next = plan.clone();
            routes.order(scope, &mut next, due, true);
            assert_eq!(next[0], alternate);
            let diag = routes.diagnostics(scope.epoch, due);
            assert_eq!(diag["routes"][0]["secure"], true);
            assert_eq!(diag["lastChange"]["secure"], true);
            assert_eq!(
                routes.take_tls_probe_candidate(scope, &next, due + Duration::from_secs(120)),
                None
            );
            let mut manual = plan.clone();
            routes.order(scope, &mut manual, due, false);
            assert_eq!(manual, plan);
            routes.record(scope, &alternate, Evidence::InvalidEnvelope, None, due);
            routes.order(scope, &mut next, due, true);
            assert_eq!(next[0], plain);
        }

        // Shuffled plans must not reset progress. An in-flight Worker cannot
        // consume the only probe slot, and rejoins the next pass after release.
        let mut routes = manager();
        let a = route(Route::CfWss, "kws2.a.example");
        let b = route(Route::CfWss, "kws2.b.example");
        let worker = route(Route::WorkerWss, "busy.example");
        let mut plan = [
            b.clone(),
            worker.clone(),
            direct.clone(),
            a.clone(),
            plain.clone(),
        ];
        routes.start_route(scope, &direct, now).unwrap();
        routes.record(scope, &direct, Evidence::NetworkDialFailure, None, now);
        routes.start_route(scope, &plain, now).unwrap();
        routes.record(scope, &plain, Evidence::ProtocolResponse, None, now);
        assert_eq!(
            routes.take_tls_probe_candidate(scope, &plan, now),
            Some(direct.clone())
        );
        routes.start(scope, &worker, due).unwrap();
        plan.reverse();
        assert_eq!(routes.take_tls_probe_candidate(scope, &plan, due), Some(a));
        routes.finish_family(scope, &worker, None, due);
        for (tick, expected) in [(2, b), (3, direct), (4, worker)] {
            plan.rotate_left(1);
            assert_eq!(
                routes.take_tls_probe_candidate(scope, &plan, now + TLS_PROBE_INTERVAL * tick),
                Some(expected)
            );
        }
    }

    #[test]
    fn wifi_ws80_opt_in_prioritizes_exact_scope_verified_route_without_cross_dc_or_epoch_leak() {
        let now = Instant::now();
        let wifi_epoch1 = (31u64 << 3) | 1; // Wi-Fi epoch 1
        let wifi_epoch2 = (32u64 << 3) | 1; // Wi-Fi epoch 2 (new network)
        let dc2_main = Scope {
            epoch: wifi_epoch1,
            dc: DcKey::new(2, false, false),
        };
        let dc4_main = Scope {
            epoch: wifi_epoch1,
            dc: DcKey::new(4, false, false),
        };
        let dc2_epoch2 = Scope {
            epoch: wifi_epoch2,
            dc: DcKey::new(2, false, false),
        };

        let direct2 = route(Route::DirectWss, "kws2.web.telegram.org");
        let cf_tls2 = Candidate::new(
            Route::CfWss,
            "kws2.fast.example".into(),
            "fast.example".into(),
            true,
        );
        let cf_ws80_2 = Candidate::new(
            Route::CfWss,
            "kws2.fast.example".into(),
            "fast.example".into(),
            false,
        );
        let direct4 = route(Route::DirectWss, "kws4.web.telegram.org");
        let cf_ws80_4 = Candidate::new(
            Route::CfWss,
            "kws4.fast.example".into(),
            "fast.example".into(),
            false,
        );

        let mut routes = manager();
        let prev = crate::config::CF_WS80_WIFI.swap(false, std::sync::atomic::Ordering::Relaxed);

        // TLS/443 fails on DC2; WS/80 gets only Reachable (HTTP 101 / TCP) — NOT ProtocolResponse.
        let _ = routes.start(dc2_main, &direct2, now).unwrap();
        routes.record(dc2_main, &direct2, Evidence::ResponseTimeout, None, now);
        let _ = routes.start(dc2_main, &cf_tls2, now).unwrap();
        routes.finish_family(dc2_main, &cf_tls2, Some(FailureClass::Timeout), now);
        routes.record(dc2_main, &cf_tls2, Evidence::ResponseTimeout, None, now);
        let _ = routes.start(dc2_main, &cf_ws80_2, now).unwrap();
        routes.record(dc2_main, &cf_ws80_2, Evidence::Reachable, None, now);

        // With opt-in OFF: DirectWss stays first.
        let mut cands = vec![direct2.clone(), cf_tls2.clone(), cf_ws80_2.clone()];
        routes.order(dc2_main, &mut cands, now, true);
        assert_eq!(cands[0], direct2);

        // With opt-in ON, Reachable alone (no MTProto ProtocolResponse) MUST NOT promote WS/80.
        crate::config::CF_WS80_WIFI.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut cands = vec![direct2.clone(), cf_tls2.clone(), cf_ws80_2.clone()];
        routes.order(dc2_main, &mut cands, now, true);
        assert_eq!(cands[0], direct2);

        // Now record a real MTProto ProtocolResponse on DC2 WS/80.
        routes.record(dc2_main, &cf_ws80_2, Evidence::ProtocolResponse, None, now);

        // Warm DC2 connection immediately prioritizes verified WS/80 ahead of failing TLS/443.
        let mut cands = vec![direct2.clone(), cf_tls2.clone(), cf_ws80_2.clone()];
        routes.order(dc2_main, &mut cands, now + Duration::from_secs(1), true);
        assert_eq!(cands[0], cf_ws80_2);

        // DC4 (different DC, untested) MUST NOT inherit DC2's WS/80 priority on Wi-Fi!
        let mut cands_dc4 = vec![direct4.clone(), cf_ws80_4.clone()];
        routes.order(dc4_main, &mut cands_dc4, now + Duration::from_secs(1), true);
        assert_eq!(cands_dc4[0], direct4);

        // First probe goes to DirectWss, then the next eligible one goes to CF.
        let probe1 =
            routes.take_tls_probe_candidate(dc2_main, &cands, now + Duration::from_secs(1));
        assert_eq!(probe1, Some(direct2.clone()));
        let probe2 =
            routes.take_tls_probe_candidate(dc2_main, &cands, now + Duration::from_secs(30));
        assert_eq!(probe2, None);
        let probe3 =
            routes.take_tls_probe_candidate(dc2_main, &cands, now + Duration::from_secs(125));
        assert_eq!(probe3, Some(cf_tls2.clone()));

        // New Wi-Fi epoch MUST NOT carry WS/80 preference across network change.
        let mut cands_e2 = vec![direct2.clone(), cf_tls2.clone(), cf_ws80_2.clone()];
        routes.order(
            dc2_epoch2,
            &mut cands_e2,
            now + Duration::from_secs(2),
            true,
        );
        assert_eq!(cands_e2[0], direct2);

        crate::config::CF_WS80_WIFI.store(prev, std::sync::atomic::Ordering::Relaxed);
    }

    #[test]
    fn auto_eligible_requires_same_context_responses_not_summed_across_dcs() {
        let now = Instant::now();
        let epoch = (51u64 << 3) | 1;
        let dc1 = Scope {
            epoch,
            dc: DcKey::new(1, false, false),
        };
        let dc2 = Scope {
            epoch,
            dc: DcKey::new(2, false, false),
        };
        let direct1 = route(Route::DirectWss, "kws1.web.telegram.org");
        let direct2 = route(Route::DirectWss, "kws2.web.telegram.org");

        let mut routes = manager();
        // 1 response on DC1 + 1 response on DC2 (total verified_responses == 2 across different DCs).
        let _ = routes.start(dc1, &direct1, now).unwrap();
        routes.record(dc1, &direct1, Evidence::ProtocolResponse, None, now);
        let _ = routes.start(dc2, &direct2, now).unwrap();
        routes.record(dc2, &direct2, Evidence::ProtocolResponse, None, now);

        let diag1 = routes.diagnostics(epoch, now);
        let t1 = diag1["transports"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["transport"] == "DirectWss")
            .unwrap();
        assert_eq!(t1["verified_responses"], 2);
        assert_eq!(
            t1["auto_eligible"], false,
            "auto_eligible must NEVER become true from two single responses across different DCs"
        );
        assert!(diag1.get("activeH2Lanes").is_some());
        assert!(diag1.get("breakerCount").is_some());
        assert!(t1.get("signed_dc").is_some());
        assert!(t1.get("evidence_age_s").is_some());
        assert!(t1.get("cooldown_ms").is_some());

        // Second sustained confirmation on the SAME context (DC2) makes auto_eligible true.
        routes.record(
            dc2,
            &direct2,
            Evidence::Sustained,
            None,
            now + Duration::from_secs(1),
        );
        routes.record(
            dc2,
            &direct2,
            Evidence::Sustained,
            None,
            now + Duration::from_secs(2),
        );
        let diag2 = routes.diagnostics(epoch, now + Duration::from_secs(2));
        let t2 = diag2["transports"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["transport"] == "DirectWss")
            .unwrap();
        assert_eq!(t2["auto_eligible"], true);
    }

    #[test]
    fn single_dc_256_cooldowns_cannot_monopolize_table_or_block_independent_dc2_cf_and_dc3_worker()
    {
        let now = Instant::now();
        let epoch = (60u64 << 3) | 1;
        let dc1_scope = Scope {
            epoch,
            dc: DcKey::new(1, false, false),
        };
        let dc2_scope = Scope {
            epoch,
            dc: DcKey::new(2, false, false),
        };
        let dc3_scope = Scope {
            epoch,
            dc: DcKey::new(3, false, false),
        };
        let mut routes = manager();

        // Attempt to saturate DC1 with 256 failing CF endpoints (cooldowns).
        let mut admitted_dc1 = 0usize;
        for i in 0..MAX_BREAKERS {
            let cand = Candidate::new(
                Route::CfWss,
                format!("kws1.flood{i}.example"),
                format!("flood{i}.example"),
                true,
            );
            if routes.start(dc1_scope, &cand, now).is_ok() {
                admitted_dc1 += 1;
                for _ in 1..FAMILY_THRESHOLD {
                    let _ = routes.start(dc1_scope, &cand, now);
                }
                for _ in 0..FAMILY_THRESHOLD {
                    routes.finish_family(dc1_scope, &cand, Some(FailureClass::Timeout), now);
                }
            }
        }
        assert_eq!(admitted_dc1, MAX_BREAKERS_PER_SCOPE);
        assert_eq!(routes.family.len(), MAX_BREAKERS_PER_SCOPE);

        // Even with DirectWss unavailable on DC2/DC3, independent healthy CF DC2 and Worker DC3
        // MUST be admitted immediately without FamilyBudget.
        let dc2_cf = Candidate::new(
            Route::CfWss,
            "kws2.healthy.example".into(),
            "healthy.example".into(),
            true,
        );
        let dc3_worker = Candidate::new(
            Route::WorkerWss,
            "worker3.example".into(),
            "149.154.175.100".into(),
            true,
        );

        assert_eq!(
            routes.start(dc2_scope, &dc2_cf, now),
            Ok((false, Some(FamilyAttempt::Dial)))
        );
        routes.finish_family(dc2_scope, &dc2_cf, Some(FailureClass::None), now);
        routes.record(dc2_scope, &dc2_cf, Evidence::ProtocolResponse, None, now);

        assert_eq!(
            routes.start(dc3_scope, &dc3_worker, now),
            Ok((false, Some(FamilyAttempt::Dial)))
        );
        routes.finish_family(dc3_scope, &dc3_worker, Some(FailureClass::None), now);
        routes.record(
            dc3_scope,
            &dc3_worker,
            Evidence::ProtocolResponse,
            None,
            now,
        );

        assert!(routes.family.len() <= MAX_BREAKERS);
    }

    #[test]
    fn single_dc_256_in_flight_permits_cannot_monopolize_table_or_block_independent_dcs() {
        let now = Instant::now();
        let epoch = (61u64 << 3) | 1;
        let dc1_scope = Scope {
            epoch,
            dc: DcKey::new(1, false, false),
        };
        let dc2_scope = Scope {
            epoch,
            dc: DcKey::new(2, false, false),
        };
        let dc3_scope = Scope {
            epoch,
            dc: DcKey::new(3, false, false),
        };
        let mut routes = manager();

        // Attempt to hold 256 concurrent in-flight permits on DC1.
        let mut admitted_dc1 = 0usize;
        for i in 0..MAX_BREAKERS {
            let cand = Candidate::new(
                Route::CfWss,
                format!("kws1.inflight{i}.example"),
                format!("inflight{i}.example"),
                true,
            );
            if routes.start(dc1_scope, &cand, now).is_ok() {
                admitted_dc1 += 1;
            }
        }
        assert_eq!(admitted_dc1, MAX_BREAKERS_PER_SCOPE);
        assert_eq!(routes.family.len(), MAX_BREAKERS_PER_SCOPE);

        // All admitted DC1 permits remain intact; independent DC2 CF & DC3 Worker get admitted.
        let dc2_cf = Candidate::new(
            Route::CfWss,
            "kws2.clean.example".into(),
            "clean.example".into(),
            true,
        );
        let dc3_worker = Candidate::new(
            Route::WorkerWss,
            "w3.clean.example".into(),
            "149.154.175.100".into(),
            true,
        );
        assert_eq!(
            routes.start(dc2_scope, &dc2_cf, now),
            Ok((false, Some(FamilyAttempt::Dial)))
        );
        assert_eq!(
            routes.start(dc3_scope, &dc3_worker, now),
            Ok((false, Some(FamilyAttempt::Dial)))
        );
        assert!(routes.family.len() <= MAX_BREAKERS);

        // Verify none of DC1's active in-flight permits were evicted.
        let dc1_in_flight = routes
            .family
            .iter()
            .filter(|(k, st)| k.scope == dc1_scope && st.in_flight > 0)
            .count();
        assert_eq!(dc1_in_flight, MAX_BREAKERS_PER_SCOPE);
    }

    #[test]
    fn multi_scope_256_cooldown_saturation_admits_new_independent_dc_without_evicting_in_flight() {
        let now = Instant::now();
        let epoch = (62u64 << 3) | 1;
        let mut routes = manager();

        // Fill all 256 slots across 8 scopes (32 each): slot 0 of scope 0 holds an active in-flight
        // permit, all other 255 hold active cooldowns (in_flight == 0).
        let mut protected_key = None;
        for i in 0..MAX_BREAKERS {
            let dc = (i % 4 + 1) as i32;
            let media = (i / 4) % 2 == 1;
            let scope = Scope {
                epoch,
                dc: DcKey::new(dc, media, false),
            };
            let cand = Candidate::new(
                Route::CfWss,
                format!("kws{dc}.sat{i}.example"),
                format!("sat{i}.example"),
                true,
            );
            if i == 0 {
                assert_eq!(
                    routes.start(scope, &cand, now),
                    Ok((false, Some(FamilyAttempt::Dial)))
                );
                protected_key = Some(Manager::breaker_key(scope, &cand));
            } else {
                for _ in 0..FAMILY_THRESHOLD {
                    assert_eq!(
                        routes.start(scope, &cand, now),
                        Ok((false, Some(FamilyAttempt::Dial)))
                    );
                }
                for _ in 0..FAMILY_THRESHOLD {
                    routes.finish_family(scope, &cand, Some(FailureClass::Timeout), now);
                }
            }
        }
        assert_eq!(routes.family.len(), MAX_BREAKERS);

        // Brand-new 9th independent scope (DC5 main) MUST still be admitted while cap stays 256.
        let dc5_scope = Scope {
            epoch,
            dc: DcKey::new(5, false, false),
        };
        let dc5_cf = Candidate::new(
            Route::CfWss,
            "kws5.fresh.example".into(),
            "fresh.example".into(),
            true,
        );
        assert_eq!(
            routes.start(dc5_scope, &dc5_cf, now),
            Ok((false, Some(FamilyAttempt::Dial)))
        );
        assert_eq!(routes.family.len(), MAX_BREAKERS);

        // Protected active in-flight permit MUST still be present and untouched.
        assert!(routes.family.contains_key(protected_key.as_ref().unwrap()));
        assert_eq!(routes.family[protected_key.as_ref().unwrap()].in_flight, 1);
    }

    #[test]
    fn audit_cooling_victim_can_dial_with_active_original_backoff() {
        let now = Instant::now();
        let epoch = (70u64 << 3) | 1;
        let mut routes = manager();
        let mut original = Vec::new();
        for scope_idx in 0..8 {
            let scope = Scope {
                epoch,
                dc: DcKey::new(scope_idx + 1, false, false),
            };
            for slot in 0..MAX_BREAKERS_PER_SCOPE {
                let candidate = Candidate::new(
                    Route::CfWss,
                    format!("kws{}.cool{scope_idx}-{slot}.example", scope_idx + 1),
                    format!("cool{scope_idx}-{slot}.example"),
                    true,
                );
                for _ in 0..FAMILY_THRESHOLD {
                    assert_eq!(
                        routes.start(scope, &candidate, now),
                        Ok((false, Some(FamilyAttempt::Dial)))
                    );
                }
                for _ in 0..FAMILY_THRESHOLD {
                    routes.finish_family(scope, &candidate, Some(FailureClass::Timeout), now);
                }
                original.push((scope, candidate));
            }
        }
        assert_eq!(routes.family.len(), MAX_BREAKERS);
        assert!(
            routes
                .family
                .values()
                .all(|family| family.in_flight == 0
                    && family.open_until == Some(now + FAMILY_BACKOFF))
        );

        let worker_dc5 = Scope {
            epoch,
            dc: DcKey::new(5, false, true),
        };
        let worker = Candidate::new(
            Route::WorkerWss,
            "worker5.example".into(),
            "149.154.175.50".into(),
            true,
        );
        let admitted = routes.start_with_gen(worker_dc5, &worker, now).unwrap();
        assert_eq!(admitted.1.map(|(kind, _)| kind), Some(FamilyAttempt::Dial));
        assert_eq!(routes.family.len(), MAX_BREAKERS);
        assert_eq!(routes.cooldown_tombstones.len(), 1);
        assert!(routes.family.values().all(|family| family.in_flight <= 1));
        let protected_in_flight = routes
            .family
            .values()
            .filter(|family| family.in_flight > 0)
            .count();
        assert_eq!(protected_in_flight, 1);

        let (victim_scope, victim) = routes
            .cooldown_tombstones
            .keys()
            .next()
            .map(|key| {
                original
                    .iter()
                    .find(|(scope, candidate)| Manager::breaker_key(*scope, candidate) == *key)
                    .unwrap()
                    .clone()
            })
            .unwrap();
        let old_gen = routes
            .cooldown_tombstones
            .values()
            .next()
            .unwrap()
            .generation;
        let deadline = routes
            .cooldown_tombstones
            .values()
            .next()
            .unwrap()
            .open_until;

        // Evict the victim from the separate Health table, as the independent audit did.
        for i in 0..MAX_ROUTES {
            let filler = Candidate::new(
                Route::DirectWss,
                format!("kws2.filler{i}.example"),
                "149.154.167.220".into(),
                true,
            );
            let filler_scope = Scope {
                epoch,
                dc: DcKey::new(20 + (i % 4) as i32, i % 2 == 0, false),
            };
            let _ = routes.start_route(filler_scope, &filler, now + Duration::from_millis(1));
        }
        assert!(!routes.health.contains_key(&(victim_scope, victim.clone())));

        let retry_at = now + Duration::from_millis(50);
        let remaining = deadline.saturating_duration_since(retry_at);
        assert_eq!(remaining, Duration::from_millis(3950));
        assert_eq!(
            routes.start(victim_scope, &victim, retry_at),
            Err(SkipReason::FamilyCooling),
            "evicted endpoint must not dial before the original cooldown deadline"
        );

        // A second displacement of the same endpoint keeps the original deadline.
        assert_eq!(
            routes.start(victim_scope, &victim, retry_at + Duration::from_millis(10)),
            Err(SkipReason::FamilyCooling)
        );
        assert_eq!(
            routes.cooldown_tombstones[&Manager::breaker_key(victim_scope, &victim)].open_until,
            deadline
        );

        // Late completion of the evicted generation cannot create or mutate a breaker.
        routes.finish_family_gen(
            victim_scope,
            &victim,
            Some(old_gen),
            Some(FailureClass::Timeout),
            retry_at,
        );
        assert_eq!(
            routes.start(victim_scope, &victim, retry_at + Duration::from_millis(20)),
            Err(SkipReason::FamilyCooling)
        );

        // After the original deadline the endpoint is a half-open probe, not a fresh dial.
        let restored = routes
            .start_with_gen(victim_scope, &victim, deadline)
            .unwrap();
        assert_eq!(restored.1.map(|(kind, _)| kind), Some(FamilyAttempt::Probe));
        let new_gen = restored.1.unwrap().1;
        assert_ne!(new_gen, old_gen);
        routes.finish_family_gen(
            victim_scope,
            &victim,
            Some(old_gen),
            Some(FailureClass::Timeout),
            deadline,
        );
        assert_eq!(
            routes.family[&Manager::breaker_key(victim_scope, &victim)].in_flight,
            1,
            "stale generation must not release the new probe"
        );

        // A new network epoch drops the previous tombstones and still caps the table.
        let next_epoch = Scope {
            epoch: epoch + 8,
            dc: DcKey::new(5, false, false),
        };
        routes.order(next_epoch, &mut [], deadline, true);
        assert!(routes.cooldown_tombstones.is_empty());
        assert!(routes.family.len() <= MAX_BREAKERS);
    }

    #[test]
    fn cooldown_tombstone_table_refuses_admission_when_full_without_dropping_deadlines() {
        let now = Instant::now();
        let epoch = (71u64 << 3) | 1;
        let mut routes = manager();
        for scope_idx in 0..8 {
            let scope = Scope {
                epoch,
                dc: DcKey::new(scope_idx + 1, true, false),
            };
            for slot in 0..MAX_BREAKERS_PER_SCOPE {
                let candidate = Candidate::new(
                    Route::CfWss,
                    format!("kws{}.full{scope_idx}-{slot}.example", scope_idx + 1),
                    format!("full{scope_idx}-{slot}.example"),
                    true,
                );
                for _ in 0..FAMILY_THRESHOLD {
                    routes.start(scope, &candidate, now).unwrap();
                }
                for _ in 0..FAMILY_THRESHOLD {
                    routes.finish_family(scope, &candidate, Some(FailureClass::Timeout), now);
                }
            }
        }
        let mut admitted = 0usize;
        for i in 0..(MAX_COOLDOWN_TOMBSTONES + 4) {
            let scope = Scope {
                epoch,
                dc: DcKey::new(100 + i as i32, false, false),
            };
            let candidate = Candidate::new(
                Route::WorkerWss,
                format!("worker-extra-{i}.example"),
                "149.154.175.100".into(),
                true,
            );
            if routes.start(scope, &candidate, now).is_ok() {
                admitted += 1;
            }
        }
        assert_eq!(admitted, MAX_COOLDOWN_TOMBSTONES);
        assert_eq!(routes.cooldown_tombstones.len(), MAX_COOLDOWN_TOMBSTONES);
        assert_eq!(routes.family.len(), MAX_BREAKERS);
        let sample = routes
            .cooldown_tombstones
            .values()
            .next()
            .unwrap()
            .open_until;
        let sample_key = routes.cooldown_tombstones.keys().next().unwrap().clone();
        let (sample_scope, sample_candidate) = (0..8)
            .flat_map(|scope_idx| {
                let scope = Scope {
                    epoch,
                    dc: DcKey::new(scope_idx + 1, true, false),
                };
                (0..MAX_BREAKERS_PER_SCOPE).map(move |slot| {
                    (
                        scope,
                        Candidate::new(
                            Route::CfWss,
                            format!("kws{}.full{scope_idx}-{slot}.example", scope_idx + 1),
                            format!("full{scope_idx}-{slot}.example"),
                            true,
                        ),
                    )
                })
            })
            .find(|(scope, candidate)| Manager::breaker_key(*scope, candidate) == sample_key)
            .unwrap();
        assert_eq!(
            routes.start(
                sample_scope,
                &sample_candidate,
                now + Duration::from_millis(50)
            ),
            Err(SkipReason::FamilyCooling)
        );
        assert_eq!(routes.cooldown_tombstones[&sample_key].open_until, sample);
    }

    #[test]
    fn concurrent_fair_admission_preserves_cooling_deadlines() {
        use std::sync::{Arc, Mutex};
        let now = Instant::now();
        let epoch = (72u64 << 3) | 1;
        let routes = Arc::new(Mutex::new(manager()));
        {
            let mut guard = routes.lock().unwrap();
            for scope_idx in 0..8 {
                let scope = Scope {
                    epoch,
                    dc: DcKey::new(scope_idx + 1, false, false),
                };
                for slot in 0..MAX_BREAKERS_PER_SCOPE {
                    let candidate = Candidate::new(
                        Route::CfWss,
                        format!("kws{}.race{scope_idx}-{slot}.example", scope_idx + 1),
                        format!("race{scope_idx}-{slot}.example"),
                        true,
                    );
                    for _ in 0..FAMILY_THRESHOLD {
                        guard.start(scope, &candidate, now).unwrap();
                    }
                    for _ in 0..FAMILY_THRESHOLD {
                        guard.finish_family(scope, &candidate, Some(FailureClass::Timeout), now);
                    }
                }
            }
        }
        let mut handles = Vec::new();
        for i in 0..16 {
            let routes = Arc::clone(&routes);
            handles.push(std::thread::spawn(move || {
                let scope = Scope {
                    epoch,
                    dc: DcKey::new(200 + i, false, false),
                };
                let candidate = Candidate::new(
                    Route::WorkerWss,
                    format!("worker-race-{i}.example"),
                    "149.154.175.200".into(),
                    true,
                );
                let mut guard = routes.lock().unwrap();
                let _ = guard.start(scope, &candidate, now);
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
        let guard = routes.lock().unwrap();
        assert!(guard.family.len() <= MAX_BREAKERS);
        assert!(guard.cooldown_tombstones.len() <= MAX_COOLDOWN_TOMBSTONES);
        assert!(guard
            .cooldown_tombstones
            .values()
            .all(|tomb| tomb.open_until == now + FAMILY_BACKOFF));
        assert!(guard.family.values().all(|family| family.in_flight <= 1));
    }

    #[test]
    fn ws80_stale_protocol_response_901s_is_not_refreshed_by_http_upgrade() {
        let now = Instant::now();
        let wifi_epoch = (65u64 << 3) | 1;
        let scope = Scope {
            epoch: wifi_epoch,
            dc: DcKey::new(2, false, false),
        };
        let direct = route(Route::DirectWss, "kws2.web.telegram.org");
        let cf_tls = Candidate::new(
            Route::CfWss,
            "kws2.edge.example".into(),
            "edge.example".into(),
            true,
        );
        let cf_ws80 = Candidate::new(
            Route::CfWss,
            "kws2.edge.example".into(),
            "edge.example".into(),
            false,
        );

        let mut routes = manager();
        let prev = crate::config::CF_WS80_WIFI.swap(true, std::sync::atomic::Ordering::Relaxed);

        // Initial TLS failure + confirmed WS/80 ProtocolResponse at t=0.
        let _ = routes.start(scope, &direct, now).unwrap();
        routes.record(scope, &direct, Evidence::ResponseTimeout, None, now);
        let _ = routes.start(scope, &cf_tls, now).unwrap();
        routes.record(scope, &cf_tls, Evidence::ResponseTimeout, None, now);
        let _ = routes.start(scope, &cf_ws80, now).unwrap();
        routes.record(scope, &cf_ws80, Evidence::ProtocolResponse, None, now);

        // Fresh proof at t+10s -> WS/80 IS prioritized ahead of failing TLS/443.
        let mut cands_fresh = vec![direct.clone(), cf_tls.clone(), cf_ws80.clone()];
        routes.order(scope, &mut cands_fresh, now + Duration::from_secs(10), true);
        assert_eq!(cands_fresh[0], cf_ws80);

        // Advance past preference_ttl (900s) -> t+901s: new HTTP Upgrade (Reachable) happens on WS/80,
        // and DirectWss has a fresh failure, but NO new MTProto ProtocolResponse arrives.
        let t_upgrade = now + Duration::from_secs(901);
        let _ = routes.start(scope, &direct, t_upgrade).unwrap();
        routes.record(scope, &direct, Evidence::ResponseTimeout, None, t_upgrade);
        let _ = routes.start(scope, &cf_ws80, t_upgrade).unwrap();
        routes.record(scope, &cf_ws80, Evidence::Reachable, None, t_upgrade);

        // At t+903s (2s after HTTP Upgrade, 903s after last ProtocolResponse):
        // stale WS/80 MUST NOT be prioritized over TLS/443!
        let t_order = t_upgrade + Duration::from_secs(2);
        let mut cands_stale = vec![direct.clone(), cf_tls.clone(), cf_ws80.clone()];
        routes.order(scope, &mut cands_stale, t_order, true);
        assert_eq!(
            cands_stale[0], direct,
            "HTTP Upgrade (Reachable) must never refresh a 901s-old ProtocolResponse proof"
        );
        // Diagnostics must still report the true protocol response age (>= 903s), NOT 2s!
        let diag = routes.diagnostics(wifi_epoch, t_order);
        let ws80_diag = diag["transports"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["transport"] == "CfWs80")
            .unwrap();
        assert!(ws80_diag["last_protocol_response_age_s"].as_u64().unwrap() >= 903);

        // A genuinely fresh ProtocolResponse at t+904s restores priority immediately.
        let t_new_ok = t_order + Duration::from_secs(1);
        routes.record(scope, &cf_ws80, Evidence::ProtocolResponse, None, t_new_ok);
        let mut cands_refreshed = vec![direct.clone(), cf_tls.clone(), cf_ws80.clone()];
        routes.order(
            scope,
            &mut cands_refreshed,
            t_new_ok + Duration::from_secs(1),
            true,
        );
        assert_eq!(cands_refreshed[0], cf_ws80);

        crate::config::CF_WS80_WIFI.store(prev, std::sync::atomic::Ordering::Relaxed);
    }

    #[test]
    fn ws80_priority_stays_inside_the_exact_main_or_media_route() {
        let now = Instant::now();
        let wifi = (90u64 << 3) | 1;
        let other_wifi = (91u64 << 3) | 1;
        let cellular = (92u64 << 3) | 2;
        let main = Scope {
            epoch: wifi,
            dc: DcKey::new(2, false, false),
        };
        let media = Scope {
            epoch: wifi,
            dc: DcKey::new(2, true, false),
        };
        let media_dc4 = Scope {
            epoch: wifi,
            dc: DcKey::new(4, true, false),
        };
        let test_dc = Scope {
            epoch: wifi,
            dc: DcKey::new(2, false, true),
        };
        let main_epoch2 = Scope {
            epoch: other_wifi,
            dc: DcKey::new(2, false, false),
        };
        let direct = route(Route::DirectWss, "kws2.web.telegram.org");
        let tls = Candidate::new(
            Route::CfWss,
            "kws2.edge.example".into(),
            "edge.example".into(),
            true,
        );
        let ws80 = Candidate::new(
            Route::CfWss,
            "kws2.edge.example".into(),
            "edge.example".into(),
            false,
        );
        let other_ws80 = Candidate::new(
            Route::CfWss,
            "kws2.other.example".into(),
            "other.example".into(),
            false,
        );
        let dc4_ws80 = Candidate::new(
            Route::CfWss,
            "kws4.edge.example".into(),
            "edge.example".into(),
            false,
        );
        let mut routes = manager();
        let prev_wifi =
            crate::config::CF_WS80_WIFI.swap(true, std::sync::atomic::Ordering::Relaxed);
        let prev_cell =
            crate::config::CFPROXY_PLAIN_WS80.swap(true, std::sync::atomic::Ordering::Relaxed);

        let _ = routes.start(main, &direct, now).unwrap();
        routes.record(main, &direct, Evidence::ResponseTimeout, None, now);
        let _ = routes.start(main, &tls, now).unwrap();
        routes.record(main, &tls, Evidence::ResponseTimeout, None, now);
        let _ = routes.start(main, &ws80, now).unwrap();
        routes.record(main, &ws80, Evidence::ProtocolResponse, None, now);
        let _ = routes.start(media, &direct, now).unwrap();
        routes.record(media, &direct, Evidence::ResponseTimeout, None, now);
        let _ = routes.start(media, &tls, now).unwrap();
        routes.record(media, &tls, Evidence::ResponseTimeout, None, now);

        let mut main_order = vec![
            direct.clone(),
            tls.clone(),
            ws80.clone(),
            other_ws80.clone(),
        ];
        routes.order(main, &mut main_order, now + Duration::from_secs(1), true);
        assert_eq!(
            main_order[0], ws80,
            "the proven main route keeps its own priority"
        );
        assert_eq!(main_order[1], direct);

        let mut media_order = vec![
            direct.clone(),
            tls.clone(),
            ws80.clone(),
            other_ws80.clone(),
        ];
        routes.order(media, &mut media_order, now + Duration::from_secs(1), true);
        assert_eq!(
            media_order[0], direct,
            "main proof must not move media ahead of DirectWss"
        );
        let media_cf: Vec<_> = media_order
            .iter()
            .filter(|c| c.kind == Route::CfWss)
            .cloned()
            .collect();
        assert_eq!(
            media_cf,
            vec![tls.clone(), ws80.clone(), other_ws80.clone()]
        );
        assert!(
            media_cf[0].secure,
            "media CF group stays on TLS without its own WS/80 proof"
        );
        assert!(!routes.has_fresh_fallback_proof(media, &ws80, now + Duration::from_secs(1)));

        // The opposite direction: media proof does not raise main.
        routes.record(
            media,
            &ws80,
            Evidence::ProtocolResponse,
            None,
            now + Duration::from_secs(2),
        );
        let mut main_after_media = vec![direct.clone(), tls.clone(), other_ws80.clone()];
        routes.order(
            main,
            &mut main_after_media,
            now + Duration::from_secs(2),
            true,
        );
        assert_ne!(main_after_media[0].host, other_ws80.host);

        let mut dc4 = vec![direct.clone(), dc4_ws80.clone()];
        routes.order(media_dc4, &mut dc4, now + Duration::from_secs(2), true);
        assert_eq!(dc4[0], direct);

        let mut other_epoch = vec![direct.clone(), ws80.clone()];
        routes.order(
            main_epoch2,
            &mut other_epoch,
            now + Duration::from_secs(2),
            true,
        );
        assert_eq!(other_epoch[0], direct);

        let mut test_order = vec![direct.clone(), ws80.clone()];
        routes.order(test_dc, &mut test_order, now + Duration::from_secs(2), true);
        assert_eq!(test_order[0], direct);

        // Stale proof plus a fresh HTTP 101 does not revive priority.
        let stale = now + Duration::from_secs(901);
        routes.record(main, &ws80, Evidence::Reachable, None, stale);
        let mut stale_order = vec![direct.clone(), tls.clone(), ws80.clone()];
        routes.order(main, &mut stale_order, stale + Duration::from_secs(2), true);
        assert_ne!(stale_order[0], ws80);

        // Opt-in off keeps DirectWss first even with a fresh exact proof.
        routes.record(
            main,
            &ws80,
            Evidence::ProtocolResponse,
            None,
            stale + Duration::from_secs(3),
        );
        crate::config::CF_WS80_WIFI.store(false, std::sync::atomic::Ordering::Relaxed);
        let mut opted_out = vec![direct.clone(), tls.clone(), ws80.clone()];
        routes.order(main, &mut opted_out, stale + Duration::from_secs(3), true);
        assert_eq!(opted_out[0], direct);

        // Cellular policy still promotes a proven cellular WS/80 and does not affect this Wi-Fi scope.
        crate::config::CF_WS80_WIFI.store(true, std::sync::atomic::Ordering::Relaxed);
        let cell = Scope {
            epoch: cellular,
            dc: DcKey::new(2, false, false),
        };
        let _ = routes.start(cell, &direct, now).unwrap();
        routes.record(cell, &direct, Evidence::NetworkDialFailure, None, now);
        routes.record(cell, &direct, Evidence::NetworkDialFailure, None, now);
        let _ = routes.start(cell, &ws80, now).unwrap();
        routes.record(cell, &ws80, Evidence::ProtocolResponse, None, now);
        let mut cell_order = vec![direct.clone(), ws80.clone()];
        routes.order(cell, &mut cell_order, now + Duration::from_secs(1), true);
        assert_eq!(cell_order[0], ws80);
        let mut wifi_untouched = vec![direct.clone(), tls.clone()];
        routes.order(
            media_dc4,
            &mut wifi_untouched,
            now + Duration::from_secs(3),
            true,
        );
        assert_eq!(wifi_untouched[0], direct);

        crate::config::CF_WS80_WIFI.store(prev_wifi, std::sync::atomic::Ordering::Relaxed);
        crate::config::CFPROXY_PLAIN_WS80.store(prev_cell, std::sync::atomic::Ordering::Relaxed);
    }

    fn tombstone_restore_fixture() -> (Manager, Scope, Candidate, BreakerKey, Instant, Instant, u64)
    {
        let now = Instant::now();
        let epoch = (120u64 << 3) | 1;
        let mut routes = manager();
        let mut originals = Vec::new();
        for n in 0..MAX_BREAKERS {
            let scope = Scope {
                epoch,
                dc: DcKey::new((n % 4) as i32 + 1, n % 8 >= 4, false),
            };
            let name = format!("base-{n}.example");
            let candidate = Candidate::new(
                Route::CfWss,
                format!("kws{}.{name}", scope.dc.dc),
                name,
                true,
            );
            let permits: Vec<_> = (0..FAMILY_THRESHOLD)
                .map(|_| {
                    routes
                        .start_with_gen(scope, &candidate, now)
                        .unwrap()
                        .1
                        .unwrap()
                        .1
                })
                .collect();
            for generation in permits {
                routes.finish_family_gen(
                    scope,
                    &candidate,
                    Some(generation),
                    Some(FailureClass::Timeout),
                    now,
                );
            }
            let key = Manager::breaker_key(scope, &candidate);
            let original = routes.family[&key];
            originals.push((
                scope,
                candidate,
                key,
                original.open_until.unwrap(),
                original.generation,
                original.consecutive,
            ));
        }
        let worker_scope = Scope {
            epoch,
            dc: DcKey::new(5, false, false),
        };
        let worker = Candidate::new(
            Route::WorkerWss,
            "healthy.example".into(),
            "192.0.2.1".into(),
            true,
        );
        let soon = now + Duration::from_millis(50);
        let admission = routes
            .start_with_gen(worker_scope, &worker, soon)
            .unwrap()
            .1
            .unwrap();
        assert_eq!(admission.0, FamilyAttempt::Dial);
        routes.finish_family_gen(
            worker_scope,
            &worker,
            Some(admission.1),
            Some(FailureClass::None),
            soon,
        );
        let (scope, candidate, key, deadline, generation, consecutive) = originals
            .into_iter()
            .find(|row| routes.cooldown_tombstones.contains_key(&row.2))
            .unwrap();
        assert_eq!(consecutive, FAMILY_THRESHOLD);
        for n in 0..MAX_ROUTES + 1 {
            let filler = Candidate::new(
                Route::DirectWss,
                format!("new-{n}.example"),
                "192.0.2.2".into(),
                true,
            );
            routes.start_route(worker_scope, &filler, soon).unwrap();
        }
        assert!(!routes.health.contains_key(&(scope, candidate.clone())));
        assert_eq!(
            routes.start_with_gen(scope, &candidate, soon),
            Err(SkipReason::FamilyCooling)
        );
        assert_eq!(routes.cooldown_tombstones[&key].open_until, deadline);
        assert_eq!(routes.family.len(), MAX_BREAKERS);
        assert!(routes.cooldown_tombstones.len() <= MAX_COOLDOWN_TOMBSTONES);
        assert!(routes.health.len() <= MAX_ROUTES);
        (routes, scope, candidate, key, now, deadline, generation)
    }

    #[test]
    fn audit_tombstone_restore_across_routing_order_and_late_completion() {
        let (mut routes, scope, candidate, key, _now, deadline, prior_gen) =
            tombstone_restore_fixture();
        let after = deadline + Duration::from_millis(1);
        let other = Scope {
            epoch: scope.epoch,
            dc: DcKey::new(9, true, false),
        };
        routes.order(other, &mut [], after, true);
        assert!(
            routes.cooldown_tombstones.contains_key(&key),
            "ordering another scope must keep the expired half-open ticket"
        );
        let mut candidates = vec![candidate.clone()];
        routes.order(scope, &mut candidates, after, true);
        assert!(
            routes.cooldown_tombstones.contains_key(&key),
            "route ordering must not drop the half-open ticket before admission"
        );

        let (kind, generation) = routes
            .start_with_gen(scope, &candidate, after)
            .unwrap()
            .1
            .unwrap();
        assert_eq!(kind, FamilyAttempt::Probe);
        assert_ne!(generation, prior_gen);
        assert_eq!(routes.family[&key].consecutive, FAMILY_THRESHOLD);
        assert_eq!(routes.family[&key].in_flight, 1);
        routes.finish_family_gen(
            scope,
            &candidate,
            Some(prior_gen),
            Some(FailureClass::Timeout),
            after,
        );
        assert_eq!(
            routes.start_with_gen(scope, &candidate, after),
            Err(SkipReason::FamilyCooling)
        );
        assert_eq!(routes.family[&key].in_flight, 1);
        assert_eq!(routes.family[&key].consecutive, FAMILY_THRESHOLD);

        routes.finish_family_gen(
            scope,
            &candidate,
            Some(generation),
            Some(FailureClass::Timeout),
            after,
        );
        let extended = routes.family[&key].open_until.unwrap();
        assert_eq!(extended.duration_since(after), Duration::from_secs(8));
        assert_eq!(routes.family[&key].consecutive, FAMILY_THRESHOLD + 1);
        assert_eq!(
            routes.start_with_gen(scope, &candidate, after + Duration::from_secs(7)),
            Err(SkipReason::FamilyCooling)
        );

        assert!(routes.evict_breaker(&key, after + Duration::from_millis(5)));
        routes.finish_family_gen(
            scope,
            &candidate,
            Some(prior_gen),
            Some(FailureClass::None),
            after + Duration::from_millis(5),
        );
        routes.finish_family_gen(
            scope,
            &candidate,
            Some(generation),
            Some(FailureClass::None),
            after + Duration::from_millis(5),
        );
        assert_eq!(routes.cooldown_tombstones[&key].open_until, extended);
        routes.order(scope, &mut [], after + Duration::from_millis(20), true);
        assert_eq!(
            routes.start_with_gen(scope, &candidate, after + Duration::from_secs(7)),
            Err(SkipReason::FamilyCooling)
        );

        let freed = Scope {
            epoch: scope.epoch,
            dc: DcKey::new(5, false, true),
        };
        let independent = Candidate::new(
            Route::WorkerWss,
            "after-expiry.example".into(),
            "192.0.2.5".into(),
            true,
        );
        assert_eq!(
            routes
                .start_with_gen(freed, &independent, extended + Duration::from_millis(1))
                .unwrap()
                .1
                .map(|(kind, _)| kind),
            Some(FamilyAttempt::Dial)
        );
        assert!(routes.family.len() <= MAX_BREAKERS);
        assert!(routes.cooldown_tombstones.len() <= MAX_COOLDOWN_TOMBSTONES);
    }

    #[test]
    fn lte_direct_failures_do_not_reorder_unrelated_media() {
        let now = Instant::now();
        let lte_epoch = (130u64 << 3) | 2;
        let wifi_epoch = (131u64 << 3) | 1;
        let dc2_main = Scope {
            epoch: lte_epoch,
            dc: DcKey::new(2, false, false),
        };
        let dc4_main = Scope {
            epoch: lte_epoch,
            dc: DcKey::new(4, false, false),
        };
        let dc4_media = Scope {
            epoch: lte_epoch,
            dc: DcKey::new(4, true, false),
        };
        let wifi_dc4_media = Scope {
            epoch: wifi_epoch,
            dc: DcKey::new(4, true, false),
        };

        let direct2 = route(Route::DirectWss, "kws2.web.telegram.org");
        let direct4 = route(Route::DirectWss, "kws4.web.telegram.org");
        let direct4m = route(Route::DirectWss, "kws4-1.web.telegram.org");
        let cf2 = Candidate::new(
            Route::CfWss,
            "kws2.edge.co.uk".into(),
            "edge.co.uk".into(),
            true,
        );
        let cf4m = Candidate::new(
            Route::CfWss,
            "kws4.edge.co.uk".into(),
            "edge.co.uk".into(),
            true,
        );
        let worker2 = Candidate::new(
            Route::WorkerWss,
            "w.example.dev".into(),
            "149.154.167.51".into(),
            true,
        );
        let worker4m = Candidate::new(
            Route::WorkerWss,
            "w.example.dev".into(),
            "149.154.167.91".into(),
            true,
        );

        let mut routes = manager();
        // Even shared DirectWss IPs do not transfer exact protocol evidence to media.
        for (scope, candidate) in [(dc2_main, &direct2), (dc4_main, &direct4)] {
            let _ = routes.start(scope, candidate, now).unwrap();
            routes.record(scope, candidate, Evidence::NetworkDialFailure, None, now);
        }

        // A CF proof on DC 2 does not reorder untouched DC -4 media on LTE.
        let _ = routes.start(dc2_main, &cf2, now).unwrap();
        routes.record(dc2_main, &cf2, Evidence::ProtocolResponse, None, now);
        let mut cands_cf = vec![direct4m.clone(), cf4m.clone()];
        routes.order(dc4_media, &mut cands_cf, now, true);
        assert_eq!(cands_cf[0], direct4m);

        // A Worker proof from another DC is likewise insufficient.
        let _ = routes.start(dc2_main, &worker2, now).unwrap();
        routes.record(dc2_main, &worker2, Evidence::ProtocolResponse, None, now);
        let mut cands_worker = vec![direct4m.clone(), worker4m.clone(), cf4m.clone()];
        routes.order(dc4_media, &mut cands_worker, now, true);
        assert_eq!(cands_worker[0], direct4m);

        // Manual mode keeps configured order intact.
        let mut manual = vec![direct4m.clone(), worker4m.clone(), cf4m.clone()];
        routes.order(dc4_media, &mut manual, now, false);
        assert_eq!(manual[0], direct4m);

        // New Wi-Fi epoch starts clean with DirectWss first.
        let mut wifi_cands = vec![direct4m.clone(), worker4m, cf4m];
        routes.order(
            wifi_dc4_media,
            &mut wifi_cands,
            now + Duration::from_secs(1),
            true,
        );
        assert_eq!(wifi_cands[0], direct4m);
    }

    #[test]
    fn auth_key_404_burst_keeps_direct_media_available_while_persistent_404_still_cools() {
        let now = Instant::now();
        let wifi_epoch = (140u64 << 3) | 1;
        let dc2_media = Scope {
            epoch: wifi_epoch,
            dc: DcKey::new(2, true, false),
        };
        let direct2m = route(Route::DirectWss, "kws2-1.web.telegram.org");
        let mut routes = manager();

        // A parallel burst of 2-3 AUTH_KEY_NOT_FOUND (-404) replies during media temp-key
        // refresh must not immediately cool down working DirectWss media.
        for _ in 0..3 {
            assert_eq!(routes.start(dc2_media, &direct2m, now), Ok((false, None)));
            routes.record(dc2_media, &direct2m, Evidence::TransportVerified, None, now);
            routes.record(
                dc2_media,
                &direct2m,
                Evidence::TransportError(-404),
                None,
                now,
            );
        }
        assert_eq!(
            routes.start(dc2_media, &direct2m, now),
            Ok((false, None)),
            "3 concurrent -404 replies must allow Telegram's immediate re-auth on DirectWss"
        );

        // A fourth consecutive -404 with no ProtocolResponse indicates a persistently wrong
        // endpoint and must cool down so fallback routes can take over.
        routes.record(
            dc2_media,
            &direct2m,
            Evidence::TransportError(-404),
            None,
            now,
        );
        assert_eq!(
            routes.start(dc2_media, &direct2m, now),
            Err(SkipReason::RouteCooling),
            "4 consecutive -404 replies without recovery must still cool down"
        );
    }

    #[test]
    fn cf_tls_epoch_timeout_breaker_opens_after_two_distinct_domains_and_heals_on_recovery() {
        let now = Instant::now();
        let wifi_e1 = (141u64 << 3) | 1;
        let wifi_e2 = (142u64 << 3) | 1;
        let dc203 = Scope {
            epoch: wifi_e1,
            dc: DcKey::new(203, false, false),
        };
        let dc1 = Scope {
            epoch: wifi_e1,
            dc: DcKey::new(1, false, false),
        };
        let cf1 = Candidate::new(
            Route::CfWss,
            "kws203.dom1.co.uk".into(),
            "dom1.co.uk".into(),
            true,
        );
        let cf2 = Candidate::new(
            Route::CfWss,
            "kws1.dom2.co.uk".into(),
            "dom2.co.uk".into(),
            true,
        );
        let cf3 = Candidate::new(
            Route::CfWss,
            "kws5.dom3.co.uk".into(),
            "dom3.co.uk".into(),
            true,
        );
        let mut routes = manager();

        // Single CF TLS timeout must not open epoch-wide CF-TLS cooldown.
        routes.record_cf_tls_connect_failure(wifi_e1, &cf1, FailureClass::Tls, now);
        assert!(!routes.cf_tls_epoch_cooling(wifi_e1, now));

        // A DNS failure on a second domain must not open the TLS-timeout cooldown.
        routes.record_cf_tls_connect_failure(wifi_e1, &cf2, FailureClass::Dns, now);
        assert!(!routes.cf_tls_epoch_cooling(wifi_e1, now));

        // Second distinct domain failing with TLS/Timeout opens the bounded 30s cooldown.
        routes.record_cf_tls_connect_failure(wifi_e1, &cf2, FailureClass::Timeout, now);
        assert!(routes.cf_tls_epoch_cooling(wifi_e1, now));
        assert!(routes.cf_tls_epoch_cooling(wifi_e1, now + Duration::from_secs(10)));

        // Stale older epoch must never clear or mutate the active epoch's cooldown.
        let stale_e0 = (140u64 << 3) | 1;
        assert!(!routes.cf_tls_epoch_cooling(stale_e0, now));
        assert!(routes.cf_tls_epoch_cooling(wifi_e1, now + Duration::from_secs(10)));

        // After 30s cooldown expires, exactly ONE half-open probe is admitted; sibling sees cooling.
        let after_30s = now + Duration::from_secs(31);
        assert!(routes.try_start_cf_tls_epoch_probe(wifi_e1, after_30s));
        assert!(routes.cf_tls_epoch_cooling(wifi_e1, after_30s));

        // If a CF-TLS route recovers with ProtocolResponse, cooldown clears immediately.
        let _ = routes.start(dc203, &cf3, after_30s);
        routes.record(dc203, &cf3, Evidence::ProtocolResponse, None, after_30s);
        assert!(!routes.cf_tls_epoch_cooling(wifi_e1, after_30s));

        // While a healthy CF-TLS route exists in the same epoch, failures on other domains never open it.
        routes.record_cf_tls_connect_failure(wifi_e1, &cf1, FailureClass::Tls, after_30s);
        routes.record_cf_tls_connect_failure(wifi_e1, &cf2, FailureClass::Tls, after_30s);
        assert!(!routes.cf_tls_epoch_cooling(wifi_e1, after_30s));

        // New network epoch starts completely clean even after an active cooldown.
        routes.record_cf_tls_connect_failure(wifi_e2, &cf1, FailureClass::Tls, after_30s);
        routes.record_cf_tls_connect_failure(wifi_e2, &cf2, FailureClass::Tls, after_30s);
        assert!(routes.cf_tls_epoch_cooling(wifi_e2, after_30s));
        let wifi_e3 = (143u64 << 3) | 1;
        assert!(!routes.cf_tls_epoch_cooling(wifi_e3, after_30s));
        let _ = dc1;
    }
}
