use crate::config::*;
use crate::ws::{ws_connect_cf, ws_connect_cf_with_failed_ips, RawWebSocket, WsError};
use crate::{ldebug, linfo, lwarn};
use serde::Deserialize;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;

use once_cell::sync::Lazy;
static CFPROXY_SEM: Lazy<Semaphore> = Lazy::new(|| Semaphore::new(CFPROXY_GLOBAL_PARALLEL));

// ---------------------------------------------------------------------------
// Domain decoding
// ---------------------------------------------------------------------------

pub fn decode_cf_domain(s: &str) -> String {
    if !s.ends_with(".com") {
        return s.to_string();
    }
    let suffix = ".co.uk";
    let p = &s[..s.len() - 4];
    let mut n = 0i32;
    for c in p.chars() {
        if (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') {
            n += 1;
        }
    }
    let mut result: Vec<u8> = Vec::new();
    for &c in p.as_bytes() {
        if c >= b'a' && c <= b'z' {
            let v = (((c - b'a') as i32 - n % 26 + 26) % 26) as u8 + b'a';
            result.push(v);
        } else if c >= b'A' && c <= b'Z' {
            let v = (((c - b'A') as i32 - n % 26 + 26) % 26) as u8 + b'A';
            result.push(v);
        } else {
            result.push(c);
        }
    }
    let mut out = String::from_utf8_lossy(&result).to_string();
    out.push_str(suffix);
    out
}

pub fn normalize_cf_domain(s: &str) -> String {
    let mut decoded = decode_cf_domain(s.trim()).trim().to_lowercase();
    while decoded.ends_with('.') {
        decoded.pop();
    }
    if decoded.is_empty() || !decoded.ends_with(".co.uk") {
        return String::new();
    }
    decoded
}

pub fn default_cfproxy_domains() -> Vec<String> {
    let mut domains = Vec::with_capacity(CFPROXY_ENC.len());
    for enc in CFPROXY_ENC {
        let d = normalize_cf_domain(enc);
        if !d.is_empty() {
            domains.push(d);
        }
    }
    domains
}

pub fn merge_cfproxy_domains(lists: &[Vec<String>]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut merged = Vec::new();
    for list in lists {
        for raw in list {
            let d = normalize_cf_domain(raw);
            if d.is_empty() || seen.contains(&d) {
                continue;
            }
            // Дополнительно валидируем как в _normalize_domain_pool оригинала.
            if !crate::config::is_valid_domain(&d) {
                continue;
            }
            seen.insert(d.clone());
            merged.push(d);
        }
    }
    merged
}

// ---------------------------------------------------------------------------
// 429 cooldown logic
// ---------------------------------------------------------------------------

pub fn clear_cfproxy_429_cooldowns() {
    CFPROXY_429.write().clear();
    clear_dns_state();
}

pub fn prune_cfproxy_429_cooldowns(epoch: u64) {
    CFPROXY_429
        .write()
        .retain(|(network, _), _| *network >= epoch);
    prune_dns_state(epoch);
}

// Runtime domains already contain the actual DNS name. Only the built-in
// and downloaded lists use the legacy encoded .com representation.
fn rate_limit_key(domain: &str) -> String {
    let name = domain.trim().trim_end_matches('.').to_ascii_lowercase();
    if crate::config::is_valid_domain(&name) {
        name
    } else {
        String::new()
    }
}

pub fn clear_cfproxy_429_cooldown(epoch: u64, domain: &str) {
    let d = rate_limit_key(domain);
    if d.is_empty() {
        return;
    }
    CFPROXY_429.write().remove(&(epoch, d));
}

pub fn retry_after_delay(err: &WsError) -> Duration {
    let h = match err.handshake() {
        Some(h) => h,
        None => return Duration::ZERO,
    };
    let retry_after = h.headers.get("retry-after").map(|s| s.trim()).unwrap_or("");
    if retry_after.is_empty() {
        return Duration::ZERO;
    }
    if let Ok(seconds) = retry_after.parse::<i64>() {
        if seconds > 0 {
            return Duration::from_secs(seconds as u64);
        }
    }
    // http date parse (best-effort): пропускаем, как маловероятный кейс
    Duration::ZERO
}

pub fn next_cfproxy_429_cooldown_delay(prev: &Cfproxy429State, retry_after: Duration) -> Duration {
    if retry_after > Duration::ZERO {
        if retry_after > CFPROXY_429_MAX_COOLDOWN {
            return CFPROXY_429_MAX_COOLDOWN;
        }
        return retry_after;
    }
    let mut strikes = prev.strikes;
    let expired = match prev.until {
        None => true,
        Some(u) => u.elapsed() > CFPROXY_429_MAX_COOLDOWN,
    };
    if expired {
        strikes = 0;
    }
    let mut delay = CFPROXY_429_COOLDOWN;
    for _ in 0..strikes {
        delay *= 2;
        if delay >= CFPROXY_429_MAX_COOLDOWN {
            return CFPROXY_429_MAX_COOLDOWN;
        }
    }
    if delay > CFPROXY_429_MAX_COOLDOWN {
        return CFPROXY_429_MAX_COOLDOWN;
    }
    delay
}

pub fn mark_cfproxy_429_cooldown(epoch: u64, domain: &str, err: &WsError) {
    let d = rate_limit_key(domain);
    if d.is_empty() {
        return;
    }
    let retry_after = retry_after_delay(err);
    let mut map = CFPROXY_429.write();
    if epoch < crate::trace::network() {
        return;
    }
    let key = (epoch, d);
    let prev = map.get(&key).cloned().unwrap_or_default();
    let delay = next_cfproxy_429_cooldown_delay(&prev, retry_after);
    let mut strikes = prev.strikes + 1;
    let expired = match prev.until {
        None => true,
        Some(u) => u.elapsed() > CFPROXY_429_MAX_COOLDOWN,
    };
    if expired {
        strikes = 1;
    }
    map.insert(
        key,
        Cfproxy429State {
            until: Some(Instant::now() + delay),
            strikes,
        },
    );
    drop(map);
    linfo!(
        "stage=cf_http_rate_limit epoch={} retry_ms={}",
        epoch >> 3,
        delay.as_millis()
    );
}

pub fn cfproxy_429_cooldown_remaining(epoch: u64, domain: &str) -> Duration {
    let d = rate_limit_key(domain);
    if d.is_empty() {
        return Duration::ZERO;
    }
    let key = (epoch, d);
    let mut map = CFPROXY_429.write();
    let Some(until) = map.get(&key).and_then(|state| state.until) else {
        return Duration::ZERO;
    };
    let now = Instant::now();
    if until <= now {
        map.remove(&key);
        return Duration::ZERO;
    }
    until - now
}

pub fn acquire_cfproxy_attempt_slot() -> Option<tokio::sync::SemaphorePermit<'static>> {
    CFPROXY_SEM.try_acquire().ok()
}

pub async fn acquire_cfproxy_attempt_slot_bounded() -> Option<tokio::sync::SemaphorePermit<'static>>
{
    tokio::time::timeout(Duration::from_millis(750), CFPROXY_SEM.acquire())
        .await
        .ok()?
        .ok()
}

// ---------------------------------------------------------------------------
// Cache files
// ---------------------------------------------------------------------------

fn cfproxy_cache_path() -> Option<PathBuf> {
    let dir = CFPROXY.read().cache_dir.trim().to_string();
    if dir.is_empty() {
        return None;
    }
    Some(PathBuf::from(dir).join(CFPROXY_CACHE_FILE_NAME))
}

// Активный домен больше не сохраняется в отдельный файл. Балансер работает в памяти.

fn load_cfproxy_domains_from_cache() -> Vec<String> {
    let path = match cfproxy_cache_path() {
        Some(p) => p,
        None => return Vec::new(),
    };
    let data = match std::fs::read_to_string(&path) {
        Ok(d) => d,
        Err(_) => return Vec::new(),
    };
    let list: Vec<String> = data.split('\n').map(|s| s.to_string()).collect();
    merge_cfproxy_domains(&[list])
}

fn save_cfproxy_domains_to_cache(domains: &[String]) {
    let path = match cfproxy_cache_path() {
        Some(p) => p,
        None => return,
    };
    if domains.is_empty() {
        return;
    }
    if let Some(parent) = path.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            ldebug!(" CF: кеш создать не удалось: {}", e);
            return;
        }
    }
    let data = domains.join("\n");
    if let Err(e) = std::fs::write(&path, data) {
        ldebug!(" CF: кеш сохранить не удалось: {}", e);
    }
}

fn should_refresh_cfproxy_domains() -> bool {
    let path = match cfproxy_cache_path() {
        Some(p) => p,
        None => return true,
    };
    let meta = match std::fs::metadata(&path) {
        Ok(m) => m,
        Err(_) => return true,
    };
    let modified = match meta.modified() {
        Ok(t) => t,
        Err(_) => return true,
    };
    match modified.elapsed() {
        Ok(elapsed) => elapsed >= CFPROXY_REFRESH_INTERVAL,
        Err(_) => true,
    }
}

pub fn configured_user_domains(raw: &str) -> Vec<String> {
    let mut domains = normalize_domain_pool(&coerce_domain_list_str(raw));
    // Leave space for the longest per-DC label, kws203.
    domains.retain(|domain| domain.len() <= 246);
    domains
}

pub fn init_cfproxy_domains() {
    let defaults = default_cfproxy_domains();
    let cached = load_cfproxy_domains_from_cache();

    let mut cfg = CFPROXY.write();
    let user = configured_user_domains(&cfg.user_domain);
    if !user.is_empty() {
        cfg.user_domain = user.join(",");
        cfg.domains = user.clone();
        crate::balancer::BALANCER
            .write()
            .update_domains_list(&cfg.domains);
        return;
    }
    if !cfg.user_domain.trim().is_empty() {
        lwarn!(" CF: пользовательские домены не прошли проверку, используется общий список");
        cfg.user_domain.clear();
    }

    if !cached.is_empty() {
        let n = cached.len();
        cfg.domains = merge_cfproxy_domains(&[cached, defaults]);
        crate::balancer::BALANCER
            .write()
            .update_domains_list(&cfg.domains);
        drop(cfg);
        linfo!(" CF: кеш доменов загружен ({} шт.)", n);
    } else {
        cfg.domains = defaults;
        crate::balancer::BALANCER
            .write()
            .update_domains_list(&cfg.domains);
    }
}

pub fn start_cfproxy_refresh(cancel: tokio_util::sync::CancellationToken) {
    // Порт proxy/config.py::start_cfproxy_domain_refresh: сначала пробуем
    // обновить сразу (до 3 попыток), затем раз в час фоновым таском.
    // На мобиле уважаем свежесть дискового кеша для первой попытки.
    if !should_refresh_cfproxy_domains() {
        ldebug!(" CF: кеш свежий, откладываю обновление списка на час");
    }
    tokio::spawn(async move {
        tokio::select! {
            _ = cancel.cancelled() => {}
            _ = async {
        if should_refresh_cfproxy_domains() {
            for _ in 0..3 {
                if try_refresh_cfproxy_domains().await {
                    break;
                }
                tokio::time::sleep(Duration::from_secs(10)).await;
            }
            if CFPROXY.read().domains.is_empty() {
                ldebug!(" CF: обновить список доменов не удалось, остаюсь на кеше/встроенном списке");
            }
        }
        loop {
            tokio::time::sleep(CFPROXY_REFRESH_INTERVAL).await;
            try_refresh_cfproxy_domains().await;
        }
            } => {}
        }
    });
}

pub async fn try_refresh_cfproxy_domains() -> bool {
    let has_user = !CFPROXY.read().user_domain.is_empty();
    if has_user {
        return true;
    }

    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
    {
        Ok(c) => c,
        Err(_) => return false,
    };

    // Cache-buster как в оригинале ("?" + 7 случайных букв), UA tg-ws-proxy.
    let nonce: String = {
        use rand::Rng;
        let mut rng = rand::thread_rng();
        (0..7).map(|_| rng.gen_range(b'a'..=b'z') as char).collect()
    };
    let url = format!("{}?{}", CFPROXY_DOMAINS_URL, nonce);
    let resp = match client
        .get(&url)
        .header("User-Agent", "tg-ws-proxy")
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            ldebug!(" CF: GitHub недоступен: {}", e);
            return false;
        }
    };
    if resp.status().as_u16() != 200 {
        ldebug!(" CF: GitHub вернул {}", resp.status().as_u16());
        return false;
    }
    let body = match resp.text().await {
        Ok(b) => b,
        Err(e) => {
            ldebug!(" CF: список доменов прочитать не удалось: {}", e);
            return false;
        }
    };

    let mut fetched_raw = Vec::new();
    for line in body.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        fetched_raw.push(line.to_string());
    }

    // Валидация пула как в оригинале: минимум CFPROXY_MIN_VALID_DOMAINS
    // валидных доменов, иначе игнорируем payload и остаёмся на текущем пуле.
    let decoded: Vec<String> = fetched_raw.iter().map(|d| normalize_cf_domain(d)).collect();
    let pool = normalize_domain_pool(&decoded);
    if pool.len() >= CFPROXY_MIN_VALID_DOMAINS {
        let merged = merge_cfproxy_domains(&[pool.clone(), default_cfproxy_domains()]);
        {
            let mut cfg = CFPROXY.write();
            if !cfg.user_domain.is_empty() {
                return true;
            }
            cfg.domains = merged.clone();
        }
        crate::balancer::BALANCER
            .write()
            .update_domains_list(&merged);
        save_cfproxy_domains_to_cache(&merged);
        linfo!(" CF: список доменов обновлен ({} шт.)", pool.len());
        return true;
    }

    if !fetched_raw.is_empty() {
        lwarn!(
            " CF: игнорирую список доменов (total={}, valid={}, need>={}); остаюсь на текущем пуле",
            fetched_raw.len(),
            pool.len(),
            CFPROXY_MIN_VALID_DOMAINS
        );
    } else {
        ldebug!(" CF: обновить список доменов не удалось (пустой ответ), остаюсь на кеше/встроенном списке");
    }
    false
}

// ---------------------------------------------------------------------------
// DNS over HTTPS (DoH) resolve
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct DohAnswer {
    #[serde(rename = "data")]
    data: String,
    #[serde(rename = "type")]
    type_: i32,
}
#[derive(Deserialize)]
struct DohResponse {
    #[serde(rename = "Status", default)]
    status: i32,
    #[serde(rename = "Answer", default)]
    answer: Vec<DohAnswer>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DnsErrorKind {
    SystemResolver,
    DohFallback,
    NxDomain,
    ServFail,
    Timeout,
    NoPublicIp,
    NegativeCached,
    /// Resolvers disagreed (for example NXDOMAIN plus a later SERVFAIL).
    /// The hostname is negative-cached, but this is not evidence of a global outage.
    Conflicting,
}

impl DnsErrorKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::SystemResolver => "system_resolver",
            Self::DohFallback => "doh_fallback",
            Self::NxDomain => "nxdomain",
            Self::ServFail => "servfail",
            Self::Timeout => "dns_timeout",
            Self::NoPublicIp => "no_public_ip",
            Self::NegativeCached => "dns_negative_cached",
            Self::Conflicting => "dns_conflicting",
        }
    }

    fn is_host_specific(self) -> bool {
        matches!(self, Self::NxDomain | Self::NoPublicIp | Self::Conflicting)
    }

    /// Order-independent classification of one completed resolver set.
    /// A hostname-specific answer mixed with an infrastructure failure stays
    /// `Conflicting` and must not be reported as a pure SERVFAIL/timeout.
    pub(crate) fn aggregate(errors: &[Self], timed_out: bool) -> Self {
        let mut nxdomain = false;
        let mut no_public_ip = false;
        let mut servfail = false;
        let mut doh_fallback = false;
        let mut system_resolver = false;
        let mut timeout = timed_out;
        for kind in errors {
            match kind {
                Self::NxDomain => nxdomain = true,
                Self::NoPublicIp => no_public_ip = true,
                Self::ServFail => servfail = true,
                Self::DohFallback => doh_fallback = true,
                Self::SystemResolver => system_resolver = true,
                Self::Timeout => timeout = true,
                Self::NegativeCached | Self::Conflicting => {}
            }
        }
        let host_specific = nxdomain || no_public_ip;
        let infrastructure = servfail || doh_fallback || system_resolver || timeout;
        if (host_specific && infrastructure) || (nxdomain && no_public_ip) {
            return Self::Conflicting;
        }
        if nxdomain {
            return Self::NxDomain;
        }
        if no_public_ip {
            return Self::NoPublicIp;
        }
        if servfail {
            return Self::ServFail;
        }
        if doh_fallback {
            return Self::DohFallback;
        }
        if system_resolver {
            return Self::SystemResolver;
        }
        Self::Timeout
    }

    pub(crate) fn classify_error_message(msg: &str) -> Self {
        let lower = msg.to_ascii_lowercase();
        if lower.contains("timed out") || lower.contains("timeout") {
            Self::Timeout
        } else if lower.contains("nxdomain")
            || lower.contains("no such host")
            || lower.contains("name or service not known")
            || lower.contains("nodename nor servname")
            || lower.contains("no address associated")
        {
            Self::NxDomain
        } else if lower.contains("servfail")
            || lower.contains("temporary failure")
            || lower.contains("try again")
        {
            Self::ServFail
        } else {
            Self::SystemResolver
        }
    }
}

const DNS_CACHE_MAX_ENTRIES: usize = 128;
const DNS_POSITIVE_TTL: Duration = Duration::from_secs(300);
const DNS_DOMAIN_BACKOFF_INITIAL: Duration = Duration::from_secs(2);
const DNS_OUTAGE_THRESHOLD: u8 = 4;
const DNS_OUTAGE_BACKOFF_INITIAL: Duration = Duration::from_secs(3);
// Capped at 15s so DNS/CF recovery completes well within the 30s target without service restart.
const DNS_MAX_BACKOFF: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, Debug)]
struct DnsNegativeEntry {
    failures: u8,
    retry_after: Instant,
    kind: DnsErrorKind,
}

#[derive(Clone, Debug)]
struct DnsOutageState {
    epoch: u64,
    consecutive_failures: u8,
    open_until: Option<Instant>,
    probing: bool,
    cold_host_probing: bool,
    failed_hosts: std::collections::HashSet<String>,
    last_kind: DnsErrorKind,
}

impl Default for DnsOutageState {
    fn default() -> Self {
        Self {
            epoch: 0,
            consecutive_failures: 0,
            open_until: None,
            probing: false,
            cold_host_probing: false,
            failed_hosts: std::collections::HashSet::new(),
            last_kind: DnsErrorKind::SystemResolver,
        }
    }
}

#[derive(Default)]
pub(crate) struct DnsRecoveryState {
    positive: std::collections::HashMap<(u64, String), (String, Instant)>,
    negative: std::collections::HashMap<(u64, String), DnsNegativeEntry>,
    outage: DnsOutageState,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DnsProbeKind {
    None,
    HalfOpen,
    ColdHost,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DnsLookupDecision {
    CachedIp,
    Proceed { probe: DnsProbeKind },
    Cooldown(DnsErrorKind),
}

impl DnsRecoveryState {
    #[inline]
    fn epoch_gen(epoch: u64) -> u64 {
        epoch >> 3
    }

    pub(crate) fn prune(&mut self, epoch: u64, now: Instant) {
        // Monotonic generation fencing: a delayed cleanup for an older epoch
        // MUST NEVER roll back `outage.epoch` or delete a newer epoch's cache.
        if self.outage.epoch != 0 && Self::epoch_gen(epoch) < Self::epoch_gen(self.outage.epoch) {
            return;
        }
        let target_gen = Self::epoch_gen(epoch);
        self.positive
            .retain(|(seen, _), (_, exp)| Self::epoch_gen(*seen) >= target_gen && *exp > now);
        self.negative.retain(|(seen, _), entry| {
            Self::epoch_gen(*seen) >= target_gen && entry.retry_after > now
        });
        if self.outage.epoch != epoch {
            self.outage = DnsOutageState {
                epoch,
                ..DnsOutageState::default()
            };
        }
    }

    pub(crate) fn clear(&mut self) {
        self.positive.clear();
        self.negative.clear();
        self.outage = DnsOutageState::default();
    }

    pub(crate) fn cached_ip(&self, epoch: u64, domain: &str, now: Instant) -> Option<String> {
        self.positive
            .get(&(epoch, domain.to_ascii_lowercase()))
            .filter(|(_, exp)| now < *exp)
            .map(|(ip, _)| ip.clone())
    }

    /// Drops a cached IP for `(epoch, domain)` immediately when dialing that IP
    /// fails with a TCP/TLS/timeout error, preventing 300s stickiness to a dead
    /// or carrier-blackholed edge IP on mobile networks.
    pub(crate) fn invalidate_cached_ip(&mut self, epoch: u64, domain: &str, failed_ip: &str) {
        let key = (epoch, domain.to_ascii_lowercase());
        if let std::collections::hash_map::Entry::Occupied(entry) = self.positive.entry(key) {
            if entry.get().0 == failed_ip {
                entry.remove();
            }
        }
    }

    pub(crate) fn begin_lookup(
        &mut self,
        epoch: u64,
        domain: &str,
        now: Instant,
    ) -> (DnsLookupDecision, Option<String>) {
        if self.outage.epoch != 0 && Self::epoch_gen(epoch) < Self::epoch_gen(self.outage.epoch) {
            return (DnsLookupDecision::Cooldown(DnsErrorKind::Timeout), None);
        }
        if self.outage.epoch != epoch {
            self.prune(epoch, now);
        }
        let host_lower = domain.to_ascii_lowercase();
        let key = (epoch, host_lower);
        if let Some((ip, exp)) = self.positive.get(&key) {
            if now < *exp {
                return (DnsLookupDecision::CachedIp, Some(ip.clone()));
            }
        }
        let host_is_negative = self
            .negative
            .get(&key)
            .is_some_and(|entry| now < entry.retry_after);
        let host_known_failed =
            self.negative.contains_key(&key) || self.outage.failed_hosts.contains(&key.1);
        if let Some(until) = self.outage.open_until {
            // Even during a global DNS outage gate, an independent uncached host that
            // has never failed in this epoch gets 1 bounded cold-host probe so a healthy
            // CF host is never blindly suppressed by failures on other domains.
            if !host_is_negative && !host_known_failed {
                if !self.outage.cold_host_probing {
                    self.outage.cold_host_probing = true;
                    return (
                        DnsLookupDecision::Proceed {
                            probe: DnsProbeKind::ColdHost,
                        },
                        None,
                    );
                }
                return (
                    DnsLookupDecision::Cooldown(DnsErrorKind::NegativeCached),
                    None,
                );
            }
            if now < until || self.outage.probing {
                return (
                    DnsLookupDecision::Cooldown(DnsErrorKind::NegativeCached),
                    None,
                );
            }
            self.outage.probing = true;
            return (
                DnsLookupDecision::Proceed {
                    probe: DnsProbeKind::HalfOpen,
                },
                None,
            );
        }
        if let Some(entry) = self.negative.get(&key) {
            if now < entry.retry_after {
                return (DnsLookupDecision::Cooldown(entry.kind), None);
            }
        }
        (
            DnsLookupDecision::Proceed {
                probe: DnsProbeKind::None,
            },
            None,
        )
    }

    pub(crate) fn release_probe(&mut self, epoch: u64, probe: DnsProbeKind) {
        if self.outage.epoch != epoch {
            return;
        }
        match probe {
            DnsProbeKind::HalfOpen => self.outage.probing = false,
            DnsProbeKind::ColdHost => self.outage.cold_host_probing = false,
            DnsProbeKind::None => {}
        }
    }

    pub(crate) fn record_success(
        &mut self,
        epoch: u64,
        domain: &str,
        ip: Option<&str>,
        now: Instant,
    ) {
        if self.outage.epoch != 0 && Self::epoch_gen(epoch) < Self::epoch_gen(self.outage.epoch) {
            return;
        }
        if self.outage.epoch != epoch {
            self.prune(epoch, now);
        }
        let key = (epoch, domain.to_ascii_lowercase());
        self.negative.remove(&key);
        self.outage.consecutive_failures = 0;
        self.outage.open_until = None;
        self.outage.probing = false;
        self.outage.cold_host_probing = false;
        self.outage.failed_hosts.clear();
        if let Some(ip) = ip {
            self.positive
                .retain(|(seen, _), (_, exp)| *seen == epoch && *exp > now);
            if self.positive.len() >= DNS_CACHE_MAX_ENTRIES && !self.positive.contains_key(&key) {
                if let Some(oldest) = self
                    .positive
                    .iter()
                    .min_by_key(|(_, (_, exp))| *exp)
                    .map(|(k, _)| k.clone())
                {
                    self.positive.remove(&oldest);
                }
            }
            self.positive
                .insert(key, (ip.to_owned(), now + DNS_POSITIVE_TTL));
        }
    }

    pub(crate) fn record_failure(
        &mut self,
        epoch: u64,
        domain: &str,
        kind: DnsErrorKind,
        now: Instant,
    ) {
        if self.outage.epoch != 0 && Self::epoch_gen(epoch) < Self::epoch_gen(self.outage.epoch) {
            return;
        }
        if self.outage.epoch != epoch {
            self.prune(epoch, now);
        }
        let host_lower = domain.to_ascii_lowercase();
        let key = (epoch, host_lower.clone());
        self.negative.retain(|(seen, _), _| *seen == epoch);
        if self.negative.len() >= DNS_CACHE_MAX_ENTRIES && !self.negative.contains_key(&key) {
            if let Some(oldest) = self
                .negative
                .iter()
                .min_by_key(|(_, entry)| entry.retry_after)
                .map(|(k, _)| k.clone())
            {
                self.negative.remove(&oldest);
            }
        }
        let failures = self
            .negative
            .get(&key)
            .map(|e| e.failures.saturating_add(1).min(8))
            .unwrap_or(1);
        let dom_delay = DNS_DOMAIN_BACKOFF_INITIAL
            .saturating_mul(1u32 << u32::from(failures.saturating_sub(1).min(3)))
            .min(DNS_MAX_BACKOFF);
        self.negative.insert(
            key,
            DnsNegativeEntry {
                failures,
                retry_after: now + dom_delay,
                kind,
            },
        );

        self.outage.probing = false;
        self.outage.cold_host_probing = false;
        // Host-specific and conflicting answers must NEVER trip the global DNS outage gate.
        // A late SERVFAIL mixed with NXDOMAIN is `Conflicting`, not proof of a network-wide failure.
        if kind.is_host_specific() {
            return;
        }
        if self.outage.failed_hosts.len() < 16 {
            self.outage.failed_hosts.insert(host_lower);
        }
        self.outage.last_kind = kind;
        self.outage.consecutive_failures =
            self.outage.consecutive_failures.saturating_add(1).min(12);
        // Require failures across >= 2 distinct hosts before tripping the global outage gate.
        if self.outage.consecutive_failures >= DNS_OUTAGE_THRESHOLD
            && self.outage.failed_hosts.len() >= 2
        {
            let steps = u32::from(self.outage.consecutive_failures - DNS_OUTAGE_THRESHOLD).min(3);
            let delay = DNS_OUTAGE_BACKOFF_INITIAL
                .saturating_mul(1u32 << steps)
                .min(DNS_MAX_BACKOFF);
            self.outage.open_until = Some(now + delay);
        }
    }
}

static DNS_STATE: Lazy<parking_lot::Mutex<DnsRecoveryState>> =
    Lazy::new(|| parking_lot::Mutex::new(DnsRecoveryState::default()));

/// Epoch-fenced DoH HTTP client. Recreated whenever `network_epoch` advances so
/// idle keep-alive sockets from a previous interface (e.g. Wi-Fi -> LTE) are
/// dropped immediately instead of hanging DoH fallbacks.
#[derive(Default)]
struct DohPool {
    epoch: Option<u64>,
    client: Option<reqwest::Client>,
}

impl DohPool {
    fn advance(&mut self, epoch: u64) {
        if self.epoch.is_none_or(|current| current < epoch) {
            self.epoch = Some(epoch);
            self.client = None;
        }
    }

    fn client_for_epoch(&mut self, epoch: u64) -> Option<reqwest::Client> {
        self.advance(epoch);
        if self.epoch != Some(epoch) {
            return None;
        }
        if self.client.is_none() {
            self.client = build_doh_client();
        }
        self.client.clone()
    }
}

static DOH_CLIENT_BY_EPOCH: Lazy<parking_lot::Mutex<DohPool>> =
    Lazy::new(|| parking_lot::Mutex::new(DohPool::default()));

fn build_doh_client() -> Option<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(Duration::from_millis(1500))
        .pool_max_idle_per_host(2)
        .build()
        .ok()
}

fn doh_client_for_epoch(epoch: u64) -> Option<reqwest::Client> {
    let mut pool = DOH_CLIENT_BY_EPOCH.lock();
    if crate::trace::network() != epoch {
        return None;
    }
    pool.client_for_epoch(epoch)
}

fn reset_doh_client_if_stale(epoch: Option<u64>) {
    let mut pool = DOH_CLIENT_BY_EPOCH.lock();
    pool.advance(epoch.unwrap_or_else(crate::trace::network));
    if epoch.is_none() {
        pool.client = None;
    }
}

struct DnsProbeGuard {
    epoch: u64,
    probe: DnsProbeKind,
}

impl DnsProbeGuard {
    fn new(epoch: u64, probe: DnsProbeKind) -> Self {
        Self { epoch, probe }
    }
    fn disarm(&mut self) {
        self.probe = DnsProbeKind::None;
    }
}

impl Drop for DnsProbeGuard {
    fn drop(&mut self) {
        if self.probe != DnsProbeKind::None {
            DNS_STATE.lock().release_probe(self.epoch, self.probe);
        }
    }
}

pub fn clear_dns_state() {
    DNS_STATE.lock().clear();
    reset_doh_client_if_stale(None);
}

pub fn prune_dns_state(epoch: u64) {
    DNS_STATE.lock().prune(epoch, Instant::now());
    reset_doh_client_if_stale(Some(epoch));
}

#[cfg(test)]
pub(crate) fn seed_dns_cache_for_test(epoch: u64, domain: &str, ip: &str) {
    DNS_STATE
        .lock()
        .record_success(epoch, domain, Some(ip), Instant::now());
}

pub(crate) fn public_fallback_ip(ip: std::net::IpAddr) -> bool {
    use std::net::{IpAddr, Ipv4Addr};
    match ip {
        IpAddr::V4(ip) => {
            let [first, second, ..] = ip.octets();
            first != 0
                && first < 224
                && !(first == 100 && (64..128).contains(&second))
                && !(first == 198 && matches!(second, 18 | 19))
                && !ip.is_private()
                && !ip.is_loopback()
                && !ip.is_link_local()
                && !ip.is_documentation()
        }
        IpAddr::V6(ip) => {
            let [a, b, c, d, e, f, g, h] = ip.segments();
            if let Some(mapped) = ip.to_ipv4_mapped() {
                return public_fallback_ip(mapped.into());
            }
            if [a, b, c, d, e, f] == [0x64, 0xff9b, 0, 0, 0, 0] {
                return public_fallback_ip(
                    Ipv4Addr::from((u32::from(g) << 16) | u32::from(h)).into(),
                );
            }
            a & 0xe000 == 0x2000 && [a, b] != [0x2001, 0xdb8]
        }
    }
}

fn ip_is_excluded(ip: std::net::IpAddr, excluded: &[std::net::IpAddr]) -> bool {
    let canonical = ip.to_canonical();
    excluded.iter().any(|ex| ex.to_canonical() == canonical)
}

pub async fn resolve_doh(domain: &str) -> Option<String> {
    resolve_doh_only_classified(
        domain,
        crate::trace::network(),
        &[],
        Duration::from_millis(1500),
    )
    .await
    .ok()
}

/// Official DoH JSON API endpoints:
/// - Cloudflare uses `/dns-query?name=...&type=A` with `Accept: application/dns-json`.
/// - Google Public DNS JSON API uses `/resolve?name=...&type=A` (NOT `/dns-query`, which
///   is RFC 8484 wireformat-only and returns HTTP 400 for `?name=`).
///
/// IP-literal endpoints are listed first so DoH works even when the OS DNS resolver is down,
/// while preserving strict TLS certificate + IP SAN verification.
pub(crate) const DOH_ENDPOINTS: [&str; 4] = [
    "https://1.1.1.1/dns-query",
    "https://8.8.8.8/resolve",
    "https://cloudflare-dns.com/dns-query",
    "https://dns.google/resolve",
];

async fn query_doh_record(
    client: &reqwest::Client,
    endpoint: &str,
    domain: &str,
    rr_type: &str,
    expected_code: i32,
    excluded: &[std::net::IpAddr],
) -> Result<String, DnsErrorKind> {
    let full = format!("{endpoint}?name={domain}&type={rr_type}");
    match client
        .get(&full)
        .header("Accept", "application/dns-json")
        .send()
        .await
    {
        Ok(resp) if resp.status().as_u16() == 200 => {
            let r = resp
                .json::<DohResponse>()
                .await
                .map_err(|_| DnsErrorKind::DohFallback)?;
            if r.status == 3 {
                return Err(DnsErrorKind::NxDomain);
            }
            if r.status == 2 {
                return Err(DnsErrorKind::ServFail);
            }
            if r.status != 0 {
                return Err(DnsErrorKind::DohFallback);
            }
            for ans in r.answer {
                if ans.type_ == expected_code {
                    if let Ok(ip) = ans.data.trim().parse::<std::net::IpAddr>() {
                        if !ip_is_excluded(ip, excluded) && public_fallback_ip(ip) {
                            return Ok(ip.to_canonical().to_string());
                        }
                    }
                }
            }
            Err(DnsErrorKind::NoPublicIp)
        }
        Ok(_) => Err(DnsErrorKind::ServFail),
        Err(e) if e.is_timeout() => Err(DnsErrorKind::Timeout),
        Err(_) => Err(DnsErrorKind::DohFallback),
    }
}

pub(crate) async fn query_doh_endpoint(
    client: &reqwest::Client,
    endpoint: &str,
    domain: &str,
    excluded: &[std::net::IpAddr],
) -> Result<String, DnsErrorKind> {
    match query_doh_record(client, endpoint, domain, "A", 1, excluded).await {
        Ok(ip) => Ok(ip),
        Err(DnsErrorKind::NoPublicIp) => {
            query_doh_record(client, endpoint, domain, "AAAA", 28, excluded).await
        }
        Err(err) => Err(err),
    }
}

async fn resolve_doh_only_classified(
    domain: &str,
    epoch: u64,
    excluded: &[std::net::IpAddr],
    budget: Duration,
) -> Result<String, DnsErrorKind> {
    resolve_doh_with_endpoints(&DOH_ENDPOINTS, domain, epoch, excluded, budget).await
}

async fn resolve_doh_with_endpoints(
    endpoints: &[&str],
    domain: &str,
    epoch: u64,
    excluded: &[std::net::IpAddr],
    budget: Duration,
) -> Result<String, DnsErrorKind> {
    if epoch != crate::trace::network() || budget.is_zero() {
        return Err(DnsErrorKind::Timeout);
    }
    let now = Instant::now();
    if let Some(ip) = DNS_STATE.lock().cached_ip(epoch, domain, now) {
        if let Ok(parsed) = ip.parse::<std::net::IpAddr>() {
            if !ip_is_excluded(parsed, excluded) && public_fallback_ip(parsed) {
                return Ok(parsed.to_canonical().to_string());
            }
        }
    }

    let Some(client) = doh_client_for_epoch(epoch) else {
        return Err(DnsErrorKind::DohFallback);
    };

    if endpoints.is_empty() {
        return Err(DnsErrorKind::DohFallback);
    }
    let race_budget = Duration::from_millis(1500).min(budget);
    let excluded_owned: Vec<std::net::IpAddr> =
        excluded.iter().map(|ip| ip.to_canonical()).collect();
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Result<String, DnsErrorKind>>(endpoints.len());
    let mut tasks = tokio::task::JoinSet::new();

    for &u in endpoints {
        let client = client.clone();
        let endpoint = u.to_string();
        let domain = domain.to_string();
        let excluded_clone = excluded_owned.clone();
        let tx = tx.clone();
        tasks.spawn(async move {
            let res = query_doh_endpoint(&client, &endpoint, &domain, &excluded_clone).await;
            let _ = tx.send(res).await;
        });
    }

    drop(tx);

    let deadline = tokio::time::sleep(race_budget);
    tokio::pin!(deadline);

    let mut final_ip = None;
    let mut errors = Vec::with_capacity(endpoints.len());
    let mut timed_out = false;
    loop {
        tokio::select! {
            _ = crate::trace::network_changed(epoch) => {
                timed_out = true;
                break;
            }
            _ = &mut deadline => {
                timed_out = true;
                break;
            }
            msg = rx.recv() => {
                match msg {
                    Some(Ok(ip)) => {
                        if let Ok(parsed) = ip.parse::<std::net::IpAddr>() {
                            if !ip_is_excluded(parsed, &excluded_owned) && public_fallback_ip(parsed) {
                                final_ip = Some(parsed.to_canonical().to_string());
                                break;
                            }
                        }
                        errors.push(DnsErrorKind::NoPublicIp);
                    }
                    Some(Err(kind)) => errors.push(kind),
                    None => break,
                }
            }
        }
    }

    // The first usable address ends the race. Abort the remaining resolvers
    // so their sockets and tasks do not stay occupied after success or handover.
    tasks.abort_all();
    while tasks.join_next().await.is_some() {}

    if epoch != crate::trace::network() {
        return Err(DnsErrorKind::Timeout);
    }
    if let Some(ip) = final_ip {
        if excluded_owned.is_empty() {
            DNS_STATE
                .lock()
                .record_success(epoch, domain, Some(&ip), Instant::now());
        }
        Ok(ip)
    } else {
        Err(DnsErrorKind::aggregate(&errors, timed_out))
    }
}

// ---------------------------------------------------------------------------
// cfConnectDomain
// ---------------------------------------------------------------------------

/// Extracts the base zone domain to use as TLS SNI for Cloudflare proxy
/// hosts of the form `kws<dc>.<base-domain>` (e.g. `kws2.example.co.uk` or
/// `kws203.example.co.uk` -> `Some("example.co.uk")`).
/// DNS resolution and the HTTP WebSocket `Host` header keep the full
/// `kws<dc>.<base-domain>` name, while rustls strictly verifies the server
/// certificate and hostname against `<base-domain>`.
pub(crate) fn cf_sni_for_host(domain: &str) -> Option<&str> {
    let (label, base) = domain.split_once('.')?;
    if label.len() <= 3 || !label[..3].eq_ignore_ascii_case("kws") {
        return None;
    }
    let suffix = &label[3..];
    let dc_part = suffix.strip_suffix("-1").unwrap_or(suffix);
    if dc_part.is_empty() || !dc_part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if !crate::config::is_valid_domain(base) {
        return None;
    }
    Some(base)
}

fn retryable_peer_failure(error: &WsError, failed: &[std::net::IpAddr]) -> bool {
    // A chain or identity failure must never trigger DoH. Two TLS peers
    // have already used the address retry, even if the second TCP dial fails.
    matches!(error, WsError::Tcp(_))
        || matches!(error, WsError::Tls(e) if e.kind() == std::io::ErrorKind::TimedOut && failed.len() == 1)
}

async fn connect_resolved_cf(
    ip: &str,
    domain: &str,
    path: &str,
    secure: bool,
    epoch: u64,
    timeout: Duration,
) -> Result<RawWebSocket, WsError> {
    let sni = cf_sni_for_host(domain);
    let started = tokio::time::Instant::now();
    let (primary, mut failed_ips) =
        ws_connect_cf_with_failed_ips(ip, domain, path, timeout, sni, secure, epoch).await;
    // Invalidate a cached IP when TCP/IO/overall dial fails. When TCP connected cleanly
    // and TLS timed out, the IP itself is reachable so preserving it avoids an extra
    // DNS/DoH round-trip on immediate WS/80 fallback.
    if matches!(
        primary,
        Err(WsError::Tcp(_) | WsError::Timeout | WsError::Io(_))
    ) {
        DNS_STATE.lock().invalidate_cached_ip(epoch, domain, ip);
    }
    if !matches!(&primary, Err(e) if retryable_peer_failure(e, &failed_ips)) {
        return primary;
    }
    if let Ok(failed_ip) = ip.parse::<std::net::IpAddr>() {
        let canonical = failed_ip.to_canonical();
        if !failed_ips.contains(&canonical) {
            failed_ips.push(canonical);
        }
    }
    if failed_ips.is_empty() || crate::trace::network() != epoch {
        return primary;
    }
    let remaining = timeout.saturating_sub(started.elapsed());
    if remaining < Duration::from_millis(100) {
        return primary;
    }

    // The total primary + alternate DoH + dial work fits within one dial-phase budget.
    // Preserve a TCP-reachable cache entry on a TLS stall unless the alternate succeeds.
    let alternate = async {
        let alt_ip = resolve_doh_only_classified(domain, epoch, &failed_ips, remaining)
            .await
            .ok()?;
        let parsed = alt_ip.parse::<std::net::IpAddr>().ok()?;
        if !public_fallback_ip(parsed) || ip_is_excluded(parsed, &failed_ips) {
            return None;
        }
        let dial_rem = timeout.saturating_sub(started.elapsed());
        if dial_rem.is_zero() || crate::trace::network() != epoch {
            return None;
        }
        let canonical = parsed.to_canonical().to_string();
        let result = ws_connect_cf(&canonical, domain, path, dial_rem, sni, secure, epoch).await;
        if result.is_ok() && crate::trace::network() == epoch {
            DNS_STATE
                .lock()
                .record_success(epoch, domain, Some(&canonical), Instant::now());
        }
        Some(result)
    };
    tokio::select! {
        biased;
        _ = crate::trace::network_changed(epoch) => Err(WsError::NetworkChanged),
        res = tokio::time::timeout(remaining, alternate) => res.ok().flatten().unwrap_or(primary),
    }
}

#[cfg(test)]
pub async fn cf_connect_domain(
    domain: &str,
    path: &str,
    secure: bool,
) -> Result<RawWebSocket, WsError> {
    cf_connect_with_budget(
        domain,
        path,
        secure,
        crate::trace::network(),
        CFPROXY_DIAL_PHASE_TIMEOUT,
    )
    .await
}

pub(crate) async fn cf_connect_with_budget(
    domain: &str,
    path: &str,
    secure: bool,
    epoch: u64,
    budget: Duration,
) -> Result<RawWebSocket, WsError> {
    tokio::select! {
        biased;
        _ = crate::trace::network_changed(epoch) => Err(WsError::NetworkChanged),
        result = cf_connect_in_epoch(domain, path, secure, epoch, budget) => result,
    }
}

async fn cf_connect_proceed_with<T, DialFn, DialFut, DohFn, DohFut>(
    domain: &str,
    secure: bool,
    epoch: u64,
    probe: DnsProbeKind,
    timeout: Duration,
    mut dial: DialFn,
    mut doh: DohFn,
) -> Result<T, WsError>
where
    DialFn: FnMut(String, bool, Duration) -> DialFut,
    DialFut: std::future::Future<Output = (Result<T, WsError>, Vec<std::net::IpAddr>)>,
    DohFn: FnMut(Vec<std::net::IpAddr>, Duration) -> DohFut,
    DohFut: std::future::Future<Output = Result<String, DnsErrorKind>>,
{
    let mut guard = DnsProbeGuard::new(epoch, probe);
    let started = tokio::time::Instant::now();
    let deadline = started + timeout;
    let left = || timeout.saturating_sub(started.elapsed());
    let (primary_res, failed_ips) = dial(domain.to_owned(), false, left()).await;
    match primary_res {
        Err(error @ WsError::Dns(_)) => {
            let sys_kind = DnsErrorKind::classify_error_message(&error.compact());
            if crate::trace::network() != epoch {
                return Err(WsError::NetworkChanged);
            }
            if left().is_zero() {
                return Err(error);
            }
            match tokio::time::timeout_at(deadline, doh(Vec::new(), left())).await {
                Err(_) => Err(error),
                Ok(Ok(ip)) => {
                    if crate::trace::network() != epoch {
                        return Err(WsError::NetworkChanged);
                    }
                    if left().is_zero() {
                        return Err(error);
                    }
                    guard.disarm();
                    tokio::time::timeout_at(deadline, dial(ip, true, left()))
                        .await
                        .map_err(|_| WsError::Timeout)?
                        .0
                }
                Ok(Err(doh_kind)) => {
                    guard.disarm();
                    DNS_STATE
                        .lock()
                        .record_failure(epoch, domain, doh_kind, Instant::now());
                    crate::trace::event(
                        "dns_failed",
                        format_args!(
                            "sys={} doh={} secure={secure}",
                            sys_kind.as_str(),
                            doh_kind.as_str()
                        ),
                    );
                    Err(WsError::Dns(std::io::Error::other(format!(
                        "sys={} doh={}",
                        sys_kind.as_str(),
                        doh_kind.as_str()
                    ))))
                }
            }
        }
        Err(primary) if retryable_peer_failure(&primary, &failed_ips) => {
            guard.disarm();
            // System DNS resolved an address but the connection failed.
            // Release DNS probe state and attempt at most one
            // independent DoH-only alternate IP dial (excluding all failed canonical IPs)
            // strictly within the remaining single dial-phase budget.
            DNS_STATE
                .lock()
                .record_success(epoch, domain, None, Instant::now());
            if crate::trace::network() != epoch {
                return Err(WsError::NetworkChanged);
            }
            let remaining = timeout.saturating_sub(started.elapsed());
            if remaining < Duration::from_millis(100) {
                return Err(primary);
            }
            let excluded: Vec<std::net::IpAddr> =
                failed_ips.into_iter().map(|ip| ip.to_canonical()).collect();
            let alternate = async {
                let ip = doh(excluded.clone(), remaining).await.ok()?;
                let parsed = ip.parse::<std::net::IpAddr>().ok()?;
                if !public_fallback_ip(parsed) || ip_is_excluded(parsed, &excluded) {
                    return None;
                }
                let dial_rem = timeout.saturating_sub(started.elapsed());
                if dial_rem.is_zero() || crate::trace::network() != epoch {
                    return None;
                }
                let canonical = parsed.to_canonical().to_string();
                let (result, _) = dial(canonical.clone(), false, dial_rem).await;
                if result.is_ok() && crate::trace::network() == epoch {
                    DNS_STATE.lock().record_success(
                        epoch,
                        domain,
                        Some(&canonical),
                        Instant::now(),
                    );
                }
                Some(result)
            };
            tokio::select! {
                biased;
                _ = crate::trace::network_changed(epoch) => Err(WsError::NetworkChanged),
                res = tokio::time::timeout(remaining, alternate) => {
                    res.ok().flatten().unwrap_or(Err(primary))
                }
            }
        }
        Err(err @ (WsError::Busy | WsError::Canceled | WsError::NetworkChanged)) => {
            // Dial quota / cancellation occurred before DNS ran: release probe slot
            // via guard drop without falsely recording DNS success.
            Err(err)
        }
        result => {
            guard.disarm();
            // System DNS resolved (whether TLS/WS succeeded or failed later).
            DNS_STATE
                .lock()
                .record_success(epoch, domain, None, Instant::now());
            result
        }
    }
}

async fn cf_connect_in_epoch(
    domain: &str,
    path: &str,
    secure: bool,
    epoch: u64,
    timeout: Duration,
) -> Result<RawWebSocket, WsError> {
    let sni = cf_sni_for_host(domain);
    let now = Instant::now();
    let (decision, cached_ip) = DNS_STATE.lock().begin_lookup(epoch, domain, now);

    match decision {
        DnsLookupDecision::Cooldown(kind) => {
            crate::trace::event(
                "dns_cooldown_skip",
                format_args!("kind={} secure={secure}", kind.as_str()),
            );
            return Err(WsError::Dns(std::io::Error::other(kind.as_str())));
        }
        DnsLookupDecision::CachedIp => {
            if let Some(ip) = cached_ip {
                return connect_resolved_cf(&ip, domain, path, secure, epoch, timeout).await;
            }
        }
        DnsLookupDecision::Proceed { probe } => {
            return cf_connect_proceed_with(
                domain,
                secure,
                epoch,
                probe,
                timeout,
                |dial_addr, from_dns_fallback, budget| async move {
                    if from_dns_fallback {
                        (
                            connect_resolved_cf(&dial_addr, domain, path, secure, epoch, budget)
                                .await,
                            Vec::new(),
                        )
                    } else {
                        let (result, failed) = ws_connect_cf_with_failed_ips(
                            &dial_addr, domain, path, budget, sni, secure, epoch,
                        )
                        .await;
                        // Reuse a verified alternative without replacing a newer
                        // cache entry from a concurrent dial.
                        if secure && !failed.is_empty() && crate::trace::network() == epoch {
                            if let Some(peer) = result.as_ref().ok().and_then(|ws| ws.peer) {
                                let ip = peer.ip().to_canonical();
                                if public_fallback_ip(ip) && !ip_is_excluded(ip, &failed) {
                                    let mut dns = DNS_STATE.lock();
                                    let now = Instant::now();
                                    if dns.cached_ip(epoch, domain, now).is_none() {
                                        dns.record_success(
                                            epoch,
                                            domain,
                                            Some(&ip.to_string()),
                                            now,
                                        );
                                    }
                                }
                            }
                        }
                        (result, failed)
                    }
                },
                |excluded, budget| async move {
                    resolve_doh_only_classified(domain, epoch, &excluded, budget).await
                },
            )
            .await;
        }
    }
    ws_connect_cf(domain, domain, path, timeout, sni, secure, epoch).await
}

// активный домен set/save
pub fn set_active_domain_and_save(_chosen: &str) {
    // Больше не используется для файлов. Балансер обновляется внутри proxy.rs
}
#[cfg(test)]
mod rate_limit_tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn fallback_dns_rejects_local_addresses_including_embedded_ipv4() {
        for address in [
            "127.0.0.1",
            "10.0.0.1",
            "100.64.0.1",
            "169.254.169.254",
            "::1",
            "fd00::1",
            "::ffff:127.0.0.1",
            "64:ff9b::a00:1",
        ] {
            assert!(!public_fallback_ip(address.parse().unwrap()), "{address}");
        }
        for address in ["1.1.1.1", "2606:4700::1111", "64:ff9b::101:101"] {
            assert!(public_fallback_ip(address.parse().unwrap()), "{address}");
        }
    }

    #[test]
    fn user_domains_keep_each_valid_name_and_drop_the_rest() {
        assert_eq!(
            configured_user_domains("A.Example.com, bad, A.Example.com; second.example"),
            vec!["a.example.com".to_string(), "second.example".to_string()]
        );
        assert!(configured_user_domains("not a domain").is_empty());
        assert!(configured_user_domains("a.example.com, b.example.com").len() == 2);
    }

    #[test]
    fn hotfix_custom_domain_rate_limit_is_scoped() {
        let epoch = crate::trace::network();
        let limited = WsError::Handshake(crate::ws::WsHandshakeError {
            status_code: 429,
            status_line: String::new(),
            headers: HashMap::from([("retry-after".to_owned(), "15".to_owned())]),
            location: String::new(),
        });
        for host in ["edge.example.org", "edge.example.com", "edge.example.co.uk"] {
            mark_cfproxy_429_cooldown(epoch, &format!("{}.", host.to_uppercase()), &limited);
            assert!(cfproxy_429_cooldown_remaining(epoch, host) > Duration::from_secs(10));
            assert!(cfproxy_429_cooldown_remaining(epoch + 8, host).is_zero());
            assert!(cfproxy_429_cooldown_remaining(epoch, "other.example.org").is_zero());
            clear_cfproxy_429_cooldown(epoch, host);
            assert!(cfproxy_429_cooldown_remaining(epoch, host).is_zero());
        }
    }

    #[test]
    fn late_cloudflare_status_cannot_poison_a_new_network() {
        let old = 0x111;
        let current = 0x119;
        let domain = "rate-limit-test.example.co.uk";
        let limited = WsError::Handshake(crate::ws::WsHandshakeError {
            status_code: 429,
            status_line: "HTTP/1.1 429 Too Many Requests".to_owned(),
            headers: HashMap::from([("retry-after".to_owned(), "15".to_owned())]),
            location: String::new(),
        });
        mark_cfproxy_429_cooldown(old, domain, &limited);
        assert!(cfproxy_429_cooldown_remaining(old, domain) > Duration::ZERO);
        assert_eq!(
            cfproxy_429_cooldown_remaining(current, domain),
            Duration::ZERO
        );
        mark_cfproxy_429_cooldown(current, domain, &limited);
        clear_cfproxy_429_cooldown(old, domain);
        assert!(cfproxy_429_cooldown_remaining(current, domain) > Duration::ZERO);
        clear_cfproxy_429_cooldown(current, domain);
    }

    #[test]
    fn dns_outage_bounds_reconnect_storm_and_recovers_within_30s_without_restart() {
        let mut dns = DnsRecoveryState::default();
        let wifi_epoch = (10u64 << 3) | 1;
        let start = Instant::now();

        // Phase 1: Healthy initial resolution on validated Wi-Fi.
        assert_eq!(
            dns.begin_lookup(wifi_epoch, "kws1.cf1.example", start).0,
            DnsLookupDecision::Proceed {
                probe: DnsProbeKind::None
            }
        );
        dns.record_success(wifi_epoch, "kws1.cf1.example", Some("198.51.100.10"), start);
        assert_eq!(
            dns.begin_lookup(
                wifi_epoch,
                "kws1.cf1.example",
                start + Duration::from_secs(1)
            ),
            (
                DnsLookupDecision::CachedIp,
                Some("198.51.100.10".to_string())
            )
        );

        // Phase 2: Cache expires -> DNS outage hits across 12 CF domains with 500 rapid inits.
        let outage_start = start + DNS_POSITIVE_TTL + Duration::from_secs(1);
        let domains: Vec<String> = (0..12)
            .map(|i| format!("kws{}.cf{i}.example", (i % 5) + 1))
            .collect();
        let mut actual_lookups = 0usize;
        let mut cooled_skips = 0usize;
        for i in 0..500usize {
            let domain = &domains[i % domains.len()];
            let now = outage_start + Duration::from_millis(i as u64 * 2);
            match dns.begin_lookup(wifi_epoch, domain, now).0 {
                DnsLookupDecision::Proceed { .. } => {
                    actual_lookups += 1;
                    let kind = if i % 2 == 0 {
                        DnsErrorKind::ServFail
                    } else {
                        DnsErrorKind::Timeout
                    };
                    dns.record_failure(wifi_epoch, domain, kind, now);
                }
                DnsLookupDecision::Cooldown(_) => {
                    cooled_skips += 1;
                }
                DnsLookupDecision::CachedIp => panic!("stale positive cache should have expired"),
            }
        }
        // Each of the 12 distinct hosts gets at most 1 cold probe; remaining 488 are short-circuited!
        assert!(
            actual_lookups <= domains.len(),
            "actual_lookups={actual_lookups}"
        );
        assert_eq!(cooled_skips, 500 - actual_lookups);
        assert!(dns.negative.len() <= DNS_CACHE_MAX_ENTRIES);

        // Prolonged 120s outage with 1440 bursts keeps half-open probes strictly bounded.
        let mut prolonged_probes = 0usize;
        for sec in 1..=120u64 {
            let now = outage_start + Duration::from_secs(sec);
            for d in &domains {
                if let DnsLookupDecision::Proceed { probe } = dns.begin_lookup(wifi_epoch, d, now).0
                {
                    assert_eq!(probe, DnsProbeKind::HalfOpen);
                    prolonged_probes += 1;
                    assert_eq!(
                        dns.begin_lookup(wifi_epoch, d, now).0,
                        DnsLookupDecision::Cooldown(DnsErrorKind::NegativeCached)
                    );
                    dns.record_failure(wifi_epoch, d, DnsErrorKind::Timeout, now);
                }
            }
        }
        assert!(
            prolonged_probes <= 15,
            "prolonged 120s outage must bound half-open probes, got {prolonged_probes}"
        );

        // Phase 3: DNS recovers at t = outage_start + 125s (same Wi-Fi epoch, NO restart).
        let recovery_time = outage_start + Duration::from_secs(125);
        let mut recovered_at = None;
        for offset in 0..=30u64 {
            let now = recovery_time + Duration::from_secs(offset);
            if let DnsLookupDecision::Proceed { .. } =
                dns.begin_lookup(wifi_epoch, &domains[0], now).0
            {
                dns.record_success(wifi_epoch, &domains[0], Some("198.51.100.20"), now);
                recovered_at = Some(offset);
                break;
            }
        }
        let elapsed_recovery = recovered_at.expect("DNS must recover automatically within 30s");
        assert!(
            elapsed_recovery <= 15,
            "expected recovery within 15s max backoff, got {elapsed_recovery}s"
        );
        assert_eq!(
            dns.begin_lookup(
                wifi_epoch,
                &domains[1],
                recovery_time + Duration::from_secs(elapsed_recovery)
            )
            .0,
            DnsLookupDecision::Proceed {
                probe: DnsProbeKind::None
            }
        );

        // Phase 4: Cross-epoch isolation & cancellation releasing probe permit.
        let next_epoch = (11u64 << 3) | 2;
        dns.prune(next_epoch, recovery_time + Duration::from_secs(31));
        assert!(dns.positive.is_empty());
        assert!(dns.negative.is_empty());
        let t2 = recovery_time + Duration::from_secs(32);
        for i in 0..DNS_OUTAGE_THRESHOLD {
            dns.record_failure(
                next_epoch,
                &format!("d{i}.example"),
                DnsErrorKind::SystemResolver,
                t2,
            );
        }
        let probe_t = t2 + Duration::from_secs(20);
        assert_eq!(
            dns.begin_lookup(next_epoch, "d0.example", probe_t).0,
            DnsLookupDecision::Proceed {
                probe: DnsProbeKind::HalfOpen
            }
        );
        dns.release_probe(next_epoch, DnsProbeKind::HalfOpen);
        assert_eq!(
            dns.begin_lookup(next_epoch, "d0.example", probe_t).0,
            DnsLookupDecision::Proceed {
                probe: DnsProbeKind::HalfOpen
            }
        );
    }

    #[test]
    fn dns_global_gate_isolates_uncached_healthy_host_and_rejects_stale_epoch_prune() {
        let mut dns = DnsRecoveryState::default();
        let epoch9 = (9u64 << 3) | 1;
        let epoch18 = (18u64 << 3) | 1;
        let now = Instant::now();

        // 1. NXDOMAIN on one bad host must NEVER trip the global outage gate.
        for _ in 0..5 {
            dns.record_failure(epoch9, "missing.example", DnsErrorKind::NxDomain, now);
        }
        assert!(dns.outage.open_until.is_none());

        // 2. Multi-host DNS failures trip the global outage gate.
        for host in [
            "bad1.example",
            "bad2.example",
            "bad3.example",
            "bad4.example",
        ] {
            dns.record_failure(epoch9, host, DnsErrorKind::Timeout, now);
        }
        assert!(dns.outage.open_until.is_some());

        // Already-failed host is gated...
        assert_eq!(
            dns.begin_lookup(epoch9, "bad1.example", now).0,
            DnsLookupDecision::Cooldown(DnsErrorKind::NegativeCached)
        );
        // ...but an independent uncached healthy CF host STILL gets 1 bounded ColdHost probe!
        assert_eq!(
            dns.begin_lookup(epoch9, "healthy-uncached.example", now).0,
            DnsLookupDecision::Proceed {
                probe: DnsProbeKind::ColdHost
            }
        );
        // Second concurrent cold-host probe is bounded while the first is in flight.
        assert_eq!(
            dns.begin_lookup(epoch9, "healthy-uncached-2.example", now)
                .0,
            DnsLookupDecision::Cooldown(DnsErrorKind::NegativeCached)
        );
        // Releasing a Busy/cancelled cold probe frees the slot without clearing outage state.
        dns.release_probe(epoch9, DnsProbeKind::ColdHost);
        assert!(dns.outage.open_until.is_some());
        assert_eq!(
            dns.begin_lookup(epoch9, "healthy-uncached.example", now).0,
            DnsLookupDecision::Proceed {
                probe: DnsProbeKind::ColdHost
            }
        );
        // Once the healthy host succeeds, its IP is cached and outage clears.
        dns.record_success(
            epoch9,
            "healthy-uncached.example",
            Some("198.51.100.42"),
            now,
        );
        assert_eq!(
            dns.cached_ip(epoch9, "healthy-uncached.example", now),
            Some("198.51.100.42".to_string())
        );

        // 3. Monotonic epoch fencing: delayed prune(epoch9) MUST NOT wipe epoch18's cache!
        dns.record_success(epoch18, "fresh.example", Some("198.51.100.99"), now);
        assert_eq!(dns.outage.epoch, epoch18);
        dns.prune(epoch9, now + Duration::from_secs(1));
        assert_eq!(
            dns.outage.epoch, epoch18,
            "stale prune must never roll back epoch"
        );
        assert_eq!(
            dns.cached_ip(epoch18, "fresh.example", now + Duration::from_secs(1)),
            Some("198.51.100.99".to_string()),
            "stale prune must never delete newer epoch DNS cache"
        );
    }

    #[tokio::test]
    async fn doh_google_resolve_and_cloudflare_dns_query_endpoints_work_independently() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // Verify production endpoint constants use Google /resolve and Cloudflare /dns-query.
        assert!(DOH_ENDPOINTS.contains(&"https://1.1.1.1/dns-query"));
        assert!(DOH_ENDPOINTS.contains(&"https://8.8.8.8/resolve"));
        assert!(DOH_ENDPOINTS.contains(&"https://cloudflare-dns.com/dns-query"));
        assert!(DOH_ENDPOINTS.contains(&"https://dns.google/resolve"));

        // Local mock DoH server verifying request paths, HTTP errors, DNS Status codes, and IP filtering.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 2048];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let (status, body) = if first_line
                        .contains("GET /resolve?name=ok.example&type=A")
                        || first_line.contains("GET /dns-query?name=ok.example&type=A")
                    {
                        (
                            "200 OK",
                            r#"{"Status":0,"Answer":[{"type":1,"data":"149.154.167.220"}]}"#,
                        )
                    } else if first_line.contains("name=nx.example") {
                        ("200 OK", r#"{"Status":3,"Answer":[]}"#)
                    } else if first_line.contains("name=sf.example") {
                        ("200 OK", r#"{"Status":2,"Answer":[]}"#)
                    } else if first_line.contains("name=local.example") {
                        (
                            "200 OK",
                            r#"{"Status":0,"Answer":[{"type":1,"data":"127.0.0.1"}]}"#,
                        )
                    } else {
                        ("400 Bad Request", "bad request")
                    };
                    let resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/dns-json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();
        let google_ep = format!("http://{addr}/resolve");
        let cf_ep = format!("http://{addr}/dns-query");
        let bad_ep = format!("http://{addr}/wrong");

        assert_eq!(
            query_doh_endpoint(&client, &google_ep, "ok.example", &[]).await,
            Ok("149.154.167.220".into())
        );
        assert_eq!(
            query_doh_endpoint(&client, &cf_ep, "ok.example", &[]).await,
            Ok("149.154.167.220".into())
        );
        assert_eq!(
            query_doh_endpoint(&client, &google_ep, "nx.example", &[]).await,
            Err(DnsErrorKind::NxDomain)
        );
        assert_eq!(
            query_doh_endpoint(&client, &cf_ep, "sf.example", &[]).await,
            Err(DnsErrorKind::ServFail)
        );
        assert_eq!(
            query_doh_endpoint(&client, &google_ep, "local.example", &[]).await,
            Err(DnsErrorKind::NoPublicIp)
        );
        assert_eq!(
            query_doh_endpoint(&client, &bad_ep, "ok.example", &[]).await,
            Err(DnsErrorKind::ServFail)
        );

        srv.abort();
    }

    #[test]
    fn dns_error_classification_distinguishes_nxdomain_servfail_timeout_and_system() {
        assert_eq!(
            DnsErrorKind::classify_error_message("failed to lookup: NXDOMAIN"),
            DnsErrorKind::NxDomain
        );
        assert_eq!(
            DnsErrorKind::classify_error_message("No such host is known"),
            DnsErrorKind::NxDomain
        );
        assert_eq!(
            DnsErrorKind::classify_error_message("SERVFAIL temporary failure"),
            DnsErrorKind::ServFail
        );
        assert_eq!(
            DnsErrorKind::classify_error_message("dns lookup timed out"),
            DnsErrorKind::Timeout
        );
        assert_eq!(
            DnsErrorKind::classify_error_message("unknown os resolver error"),
            DnsErrorKind::SystemResolver
        );
    }

    fn permutations(items: &[DnsErrorKind]) -> Vec<Vec<DnsErrorKind>> {
        fn walk(
            rest: &mut Vec<DnsErrorKind>,
            acc: &mut Vec<DnsErrorKind>,
            out: &mut Vec<Vec<DnsErrorKind>>,
        ) {
            if rest.is_empty() {
                out.push(acc.clone());
                return;
            }
            for index in 0..rest.len() {
                let item = rest.remove(index);
                acc.push(item);
                walk(rest, acc, out);
                acc.pop();
                rest.insert(index, item);
            }
        }
        let mut rest = items.to_vec();
        let mut out = Vec::new();
        walk(&mut rest, &mut Vec::new(), &mut out);
        out
    }

    #[test]
    fn dns_aggregate_is_independent_of_resolver_completion_order() {
        let cases = [
            (
                vec![
                    DnsErrorKind::NxDomain,
                    DnsErrorKind::NxDomain,
                    DnsErrorKind::NxDomain,
                    DnsErrorKind::NxDomain,
                ],
                DnsErrorKind::NxDomain,
            ),
            (
                vec![
                    DnsErrorKind::ServFail,
                    DnsErrorKind::ServFail,
                    DnsErrorKind::ServFail,
                    DnsErrorKind::ServFail,
                ],
                DnsErrorKind::ServFail,
            ),
            (
                vec![
                    DnsErrorKind::NxDomain,
                    DnsErrorKind::NxDomain,
                    DnsErrorKind::NxDomain,
                    DnsErrorKind::ServFail,
                ],
                DnsErrorKind::Conflicting,
            ),
            (
                vec![DnsErrorKind::ServFail, DnsErrorKind::NxDomain],
                DnsErrorKind::Conflicting,
            ),
            (
                vec![DnsErrorKind::Timeout, DnsErrorKind::NxDomain],
                DnsErrorKind::Conflicting,
            ),
            (vec![DnsErrorKind::NoPublicIp], DnsErrorKind::NoPublicIp),
            (
                vec![DnsErrorKind::DohFallback, DnsErrorKind::Timeout],
                DnsErrorKind::DohFallback,
            ),
            (
                vec![DnsErrorKind::SystemResolver],
                DnsErrorKind::SystemResolver,
            ),
        ];
        for (errors, expected) in cases {
            let orders = permutations(&errors);
            assert!(!orders.is_empty());
            for order in orders {
                assert_eq!(
                    DnsErrorKind::aggregate(&order, false),
                    expected,
                    "order {order:?} must classify as {expected:?}"
                );
            }
        }
        assert_eq!(DnsErrorKind::aggregate(&[], true), DnsErrorKind::Timeout);

        let mut dns = DnsRecoveryState::default();
        let epoch = (81u64 << 3) | 1;
        let now = Instant::now();
        for host in [
            "missing-a.example",
            "missing-b.example",
            "missing-c.example",
            "missing-d.example",
        ] {
            dns.record_failure(epoch, host, DnsErrorKind::Conflicting, now);
        }
        assert!(
            dns.outage.open_until.is_none(),
            "mixed NXDOMAIN/SERVFAIL answers must not open the global outage gate"
        );
        let (cold, _) = dns.begin_lookup(epoch, "healthy.example", now);
        assert_eq!(
            cold,
            DnsLookupDecision::Proceed {
                probe: DnsProbeKind::None
            },
            "an uncached healthy host stays reachable while conflicting names are negative-cached"
        );

        // 128 clients across 12 names stay inside the negative cache and do not open the gate.
        for client in 0..128 {
            let host = format!("missing-{}.example", client % 12);
            dns.record_failure(epoch, &host, DnsErrorKind::Conflicting, now);
        }
        assert!(dns.negative.len() <= 128);
        assert!(dns.outage.open_until.is_none());

        // A real multi-host infrastructure failure still opens the gate.
        for host in ["down-a.example", "down-b.example"] {
            dns.record_failure(epoch, host, DnsErrorKind::ServFail, now);
            dns.record_failure(epoch, host, DnsErrorKind::Timeout, now);
        }
        assert!(dns.outage.open_until.is_some());

        // Stale epoch cleanup cannot erase the current cache.
        let newer = (82u64 << 3) | 1;
        dns.record_success(newer, "fresh.example", Some("198.51.100.20"), now);
        dns.prune(epoch, now + Duration::from_secs(1));
        assert_eq!(
            dns.cached_ip(newer, "fresh.example", now + Duration::from_secs(1)),
            Some("198.51.100.20".into())
        );
    }

    #[test]
    fn dns_outage_recovers_on_the_real_clock_without_restart() {
        let mut dns = DnsRecoveryState::default();
        let epoch = (83u64 << 3) | 1;
        let started = Instant::now();
        for host in ["out-a.example", "out-b.example"] {
            dns.record_failure(epoch, host, DnsErrorKind::ServFail, started);
            dns.record_failure(epoch, host, DnsErrorKind::Timeout, started);
        }
        let gate_until = dns.outage.open_until.expect("confirmed multi-host outage");
        let negative_until = dns
            .negative
            .values()
            .map(|entry| entry.retry_after)
            .max()
            .unwrap();
        assert_eq!(
            dns.begin_lookup(epoch, "out-a.example", Instant::now()).0,
            DnsLookupDecision::Cooldown(DnsErrorKind::NegativeCached)
        );
        let ready = gate_until.max(negative_until);
        std::thread::sleep(
            ready.saturating_duration_since(Instant::now()) + Duration::from_millis(30),
        );
        let elapsed_ms = started.elapsed().as_millis();
        let (decision, _) = dns.begin_lookup(epoch, "out-a.example", Instant::now());
        assert_eq!(
            decision,
            DnsLookupDecision::Proceed {
                probe: DnsProbeKind::HalfOpen
            },
            "after the real backoff the same process must probe again without a restart"
        );
        dns.record_success(
            epoch,
            "out-a.example",
            Some("149.154.167.220"),
            Instant::now(),
        );
        assert_eq!(
            dns.cached_ip(epoch, "out-a.example", Instant::now()),
            Some("149.154.167.220".into())
        );
        assert!(dns.outage.open_until.is_none());
        assert!(
            (3_000..8_000).contains(&elapsed_ms),
            "measured recovery elapsed_ms={elapsed_ms}"
        );
    }

    #[test]
    fn cf_sni_for_host_splits_kws_subdomains_and_leaves_other_hosts_none() {
        assert_eq!(cf_sni_for_host("kws1.example.co.uk"), Some("example.co.uk"));
        assert_eq!(cf_sni_for_host("kws2.example.co.uk"), Some("example.co.uk"));
        assert_eq!(
            cf_sni_for_host("kws203.example.co.uk"),
            Some("example.co.uk")
        );
        assert_eq!(
            cf_sni_for_host("kws4-1.sub.example.com"),
            Some("sub.example.com")
        );
        assert_eq!(cf_sni_for_host("KWS5.example.co.uk"), Some("example.co.uk"));

        assert_eq!(cf_sni_for_host("example.co.uk"), None);
        assert_eq!(cf_sni_for_host("worker.example.dev"), None);
        assert_eq!(cf_sni_for_host("kws.example.com"), None);
        assert_eq!(cf_sni_for_host("kwsabc.example.com"), None);
        assert_eq!(cf_sni_for_host("kws2.localhost"), None);
    }

    #[test]
    fn stale_doh_cleanup_cannot_discard_the_current_client() {
        let older = (41 << 3) | 1;
        let current = (42 << 3) | 2;
        let mut pool = DohPool::default();
        assert!(pool.client_for_epoch(current).is_some());
        pool.advance(older);
        let current_pool_preserved = pool.epoch == Some(current) && pool.client.is_some();
        let older_pool_rejected = pool.client_for_epoch(older).is_none();
        assert!(
            current_pool_preserved,
            "a late cleanup discarded the current DoH client"
        );
        assert!(
            older_pool_rejected,
            "a stale lookup installed a new client for the old epoch"
        );
    }

    #[test]
    fn failed_old_address_does_not_remove_replacement() {
        let mut dns = DnsRecoveryState::default();
        let now = Instant::now();
        let epoch = (13 << 3) | 1;
        let host = "kws2.edge.co.uk";
        dns.record_success(epoch, host, Some("192.0.2.1"), now);
        let old = dns.cached_ip(epoch, host, now).unwrap();
        dns.record_success(epoch, host, Some("192.0.2.2"), now);
        dns.invalidate_cached_ip(epoch, host, &old);
        assert_ne!(old, "192.0.2.2");
        assert_eq!(
            dns.cached_ip(epoch, host, now).as_deref(),
            Some("192.0.2.2")
        );
    }

    #[test]
    fn cached_ip_is_invalidated_immediately_and_doh_client_rotates_on_epoch_change() {
        let mut dns = DnsRecoveryState::default();
        let wifi = (90u64 << 3) | 1;
        let lte = (91u64 << 3) | 2;
        let now = Instant::now();

        dns.record_success(wifi, "kws2.edge.co.uk", Some("104.16.1.1"), now);
        assert_eq!(
            dns.begin_lookup(wifi, "kws2.edge.co.uk", now),
            (DnsLookupDecision::CachedIp, Some("104.16.1.1".into()))
        );
        // After a TCP/TLS dial failure against the cached IP, invalidation clears it immediately.
        dns.invalidate_cached_ip(wifi, "kws2.edge.co.uk", "104.16.1.1");
        assert_eq!(
            dns.begin_lookup(wifi, "kws2.edge.co.uk", now),
            (
                DnsLookupDecision::Proceed {
                    probe: DnsProbeKind::None
                },
                None
            )
        );

        // Epoch rotation clears cached IP and rotates DOH_CLIENT_BY_EPOCH.
        dns.record_success(wifi, "kws2.edge.co.uk", Some("104.16.1.2"), now);
        let mut pool = DohPool::default();
        let _c1 = pool.client_for_epoch(wifi).expect("wifi DoH client");
        assert_eq!(pool.epoch, Some(wifi));
        pool.advance(lte);
        assert_eq!(pool.epoch, Some(lte));
        assert!(pool.client.is_none());
        let _c2 = pool.client_for_epoch(lte).expect("lte DoH client");
        assert_eq!(pool.epoch, Some(lte));
        dns.prune(lte, now);
        assert_eq!(dns.cached_ip(wifi, "kws2.edge.co.uk", now), None);
    }

    #[tokio::test]
    async fn doh_falls_back_to_aaaa_ipv6_when_a_record_is_absent() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..9 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let body = if req.contains("type=AAAA") {
                    r#"{"Status":0,"Answer":[{"type":28,"data":"::ffff:104.16.1.1"},{"type":28,"data":"2606:4700::1111"}]}"#
                } else if req.contains("name=kws2.reachable-a.example") {
                    r#"{"Status":0,"Answer":[{"type":1,"data":"104.16.1.1"}]}"#
                } else {
                    r#"{"Status":0,"Answer":[]}"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/dns-json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let client = build_doh_client().unwrap();
        let endpoint = format!("http://{addr}/dns-query");
        let resolved = query_doh_endpoint(&client, &endpoint, "kws2.ipv6-only.example", &[])
            .await
            .expect("AAAA fallback must resolve public IPv4-mapped or IPv6");
        assert_eq!(resolved, "104.16.1.1");
        let host = "kws2.reachable-a.example";
        assert_eq!(
            query_doh_endpoint(&client, &endpoint, host, &[]).await,
            Ok("104.16.1.1".into())
        );
        // Excluding IPv4 excludes both IPv4 A and IPv4-mapped IPv6 ::ffff:104.16.1.1, picking IPv6.
        let excluded_v4: std::net::IpAddr = "104.16.1.1".parse().unwrap();
        assert_eq!(
            query_doh_endpoint(&client, &endpoint, host, &[excluded_v4]).await,
            Ok("2606:4700::1111".into())
        );
        // Excluding IPv4-mapped IPv6 ::ffff:104.16.1.1 also excludes IPv4 104.16.1.1 canonically.
        let excluded_mapped: std::net::IpAddr = "::ffff:104.16.1.1".parse().unwrap();
        assert_eq!(
            query_doh_endpoint(&client, &endpoint, host, &[excluded_mapped]).await,
            Ok("2606:4700::1111".into())
        );
        // Excluding both IPv4 and IPv6 leaves no distinct public address.
        let excluded_v6: std::net::IpAddr = "2606:4700::1111".parse().unwrap();
        assert_eq!(
            query_doh_endpoint(&client, &endpoint, host, &[excluded_v4, excluded_v6]).await,
            Err(DnsErrorKind::NoPublicIp)
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn doh_only_resolution_never_falls_back_to_system_dns_and_cancels_on_epoch_change() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let epoch = crate::trace::change_network(1, 79300, true);
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            // Request 1 & 2 (A + AAAA): return only the excluded IP so DoH has no alternate.
            for _ in 0..2 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let body = if req.contains("type=AAAA") {
                    r#"{"Status":0,"Answer":[{"type":28,"data":"::ffff:104.16.1.10"}]}"#
                } else {
                    r#"{"Status":0,"Answer":[{"type":1,"data":"104.16.1.10"}]}"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/dns-json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
            // Request 3: stall until network change aborts the DoH task.
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 512];
                let _ = sock.read(&mut buf).await;
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        });

        let endpoint = format!("http://{addr}/dns-query");
        let failed: std::net::IpAddr = "104.16.1.10".parse().unwrap();
        // Even for a domain resolvable by system DNS ("localhost"), include_system_dns=false
        // must never return an OS-resolved address or the excluded IP.
        let res = resolve_doh_with_endpoints(
            &[endpoint.as_str()],
            "localhost",
            epoch,
            &[failed],
            Duration::from_secs(1),
        )
        .await;
        assert_eq!(res, Err(DnsErrorKind::NoPublicIp));

        // Network change must cancel an in-flight DoH lookup promptly.
        let started = Instant::now();
        let epoch_switch = tokio::spawn(async {
            tokio::time::sleep(Duration::from_millis(80)).await;
            crate::trace::change_network(2, 793001, true);
        });
        let cancelled = resolve_doh_with_endpoints(
            &[endpoint.as_str()],
            "kws2.stalled-doh.example",
            epoch,
            &[failed],
            Duration::from_secs(2),
        )
        .await;
        epoch_switch.await.unwrap();
        assert_eq!(cancelled, Err(DnsErrorKind::Timeout));
        assert!(
            started.elapsed() < Duration::from_millis(600),
            "network change must cancel in-flight DoH promptly, got {:?}",
            started.elapsed()
        );
        server.abort();
        let _ = server.await;
    }

    #[tokio::test(start_paused = true)]
    async fn dial_budget_allows_one_doh_peer_after_tls_stall_only() {
        let epoch = crate::trace::change_network(1, 79401, true);
        let domain = "kws2.tls-stall.example";
        let a: std::net::IpAddr = "104.16.1.1".parse().unwrap();
        let b: std::net::IpAddr = "104.16.1.2".parse().unwrap();
        use std::io::ErrorKind::{InvalidData, TimedOut};
        for (error, peers, expect_retry) in [
            (InvalidData, vec![a], false),
            (TimedOut, vec![a, b], false),
            (TimedOut, vec![a], true),
        ] {
            let result = cf_connect_proceed_with(
                domain,
                true,
                epoch,
                DnsProbeKind::None,
                Duration::from_secs(4),
                |addr, _, remainder| {
                    let peers = peers.clone();
                    async move {
                        if addr == domain {
                            tokio::time::sleep(Duration::from_secs(3)).await;
                            (Err(WsError::Tls(error.into())), peers)
                        } else {
                            assert_eq!(addr, b.to_string());
                            assert!(remainder <= Duration::from_millis(800));
                            (Ok(()), vec![])
                        }
                    }
                },
                |excluded, remainder| async move {
                    assert!(expect_retry);
                    assert_eq!(excluded, vec![a]);
                    assert!(remainder <= Duration::from_secs(1));
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    Ok(b.to_string())
                },
            )
            .await;
            assert_eq!(result.is_ok(), expect_retry);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn dial_budget_includes_system_dns_doh_and_final_dial() {
        let start = tokio::time::Instant::now();
        let budget = Duration::from_secs(4);
        let epoch = crate::trace::change_network(1, 79400, true);
        let result = cf_connect_proceed_with(
            "kws2.deadline.example",
            true,
            epoch,
            DnsProbeKind::None,
            budget,
            |_, fallback, remaining| async move {
                eprintln!("dial fallback={fallback} budget={remaining:?}");
                if fallback {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    (Ok(()), vec![])
                } else {
                    tokio::time::sleep(Duration::from_millis(1800)).await;
                    (
                        Err(WsError::Dns(std::io::ErrorKind::NotFound.into())),
                        vec![],
                    )
                }
            },
            |_, remaining| async move {
                eprintln!("DoH budget={remaining:?}");
                tokio::time::sleep(Duration::from_millis(1200)).await;
                Ok("104.16.1.33".to_string())
            },
        )
        .await;
        eprintln!("DNS + DoH + dial = {:?}", start.elapsed());
        assert!(result.is_err());
        assert!(start.elapsed() <= budget + Duration::from_millis(2));
    }

    #[tokio::test]
    async fn cf_connect_proceed_tcp_failure_falls_back_to_doh_and_caches_working_ip() {
        let epoch = crate::trace::change_network(1, 79301, true);
        let domain = "kws2.sinkhole-fallback.example";
        let doh_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let doh_calls_inner = std::sync::Arc::clone(&doh_calls);
        let failed_v4: std::net::IpAddr = "104.16.1.10".parse().unwrap();
        let failed_v6: std::net::IpAddr = "2606:4700::dead".parse().unwrap();

        let result = cf_connect_proceed_with(
            domain,
            true,
            epoch,
            DnsProbeKind::None,
            Duration::from_secs(2),
            move |addr, _, _| async move {
                if addr == domain {
                    (
                        Err(WsError::Tcp(std::io::Error::new(
                            std::io::ErrorKind::ConnectionRefused,
                            "isp sinkhole refused",
                        ))),
                        vec![failed_v4, failed_v6],
                    )
                } else {
                    assert_eq!(addr, "104.16.1.99");
                    (Ok("connected-via-doh"), Vec::new())
                }
            },
            move |excluded, budget| {
                let counter = std::sync::Arc::clone(&doh_calls_inner);
                async move {
                    counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    assert_eq!(excluded, vec![failed_v4, failed_v6]);
                    assert!(budget <= Duration::from_secs(2) && !budget.is_zero());
                    Ok("104.16.1.99".to_string())
                }
            },
        )
        .await;

        assert_eq!(result.unwrap(), "connected-via-doh");
        assert_eq!(
            doh_calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "WsError::Tcp on system DNS proceed path must invoke bounded DoH fallback"
        );
        assert_eq!(
            DNS_STATE
                .lock()
                .cached_ip(epoch, domain, Instant::now())
                .as_deref(),
            Some("104.16.1.99"),
            "working DoH alternate IP must be cached in DNS_STATE"
        );
    }

    #[tokio::test]
    async fn cf_connect_proceed_tcp_failure_refuses_duplicate_failed_or_nonpublic_ips() {
        let epoch = crate::trace::change_network(1, 79304, true);
        let domain = "kws2.no-dup-redial.example";
        let failed_v4: std::net::IpAddr = "104.16.1.55".parse().unwrap();
        let failed_v6: std::net::IpAddr = "2606:4700::55".parse().unwrap();

        for bad_candidate in [
            "104.16.1.55",
            "::ffff:104.16.1.55",
            "2606:4700::55",
            "127.0.0.1",
            "10.0.0.1",
            "::ffff:10.0.0.1",
            "64:ff9b::a00:1",
        ] {
            let dial_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let dial_calls_inner = std::sync::Arc::clone(&dial_calls);
            let bad_owned = bad_candidate.to_string();

            let result: Result<&str, WsError> = cf_connect_proceed_with(
                domain,
                true,
                epoch,
                DnsProbeKind::None,
                Duration::from_secs(2),
                move |_, _, _| {
                    let counter = std::sync::Arc::clone(&dial_calls_inner);
                    async move {
                        counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        (
                            Err(WsError::Tcp(std::io::Error::new(
                                std::io::ErrorKind::ConnectionRefused,
                                "sinkhole",
                            ))),
                            vec![failed_v4, failed_v6],
                        )
                    }
                },
                move |_, _| {
                    let ret = bad_owned.clone();
                    async move { Ok(ret) }
                },
            )
            .await;

            assert!(
                matches!(result, Err(WsError::Tcp(_))),
                "candidate {bad_candidate} must preserve primary Tcp error"
            );
            assert_eq!(
                dial_calls.load(std::sync::atomic::Ordering::SeqCst),
                1,
                "candidate {bad_candidate} must never trigger a redundant second dial"
            );
        }
    }

    #[tokio::test]
    async fn cf_connect_proceed_tcp_failure_preserves_tcp_error_when_doh_fails() {
        let epoch = crate::trace::change_network(1, 79302, true);
        let domain = "kws2.tcp-and-doh-fail.example";
        let result: Result<(), WsError> = cf_connect_proceed_with(
            domain,
            true,
            epoch,
            DnsProbeKind::None,
            Duration::from_secs(2),
            |_, _, _| async {
                (
                    Err(WsError::Tcp(std::io::Error::new(
                        std::io::ErrorKind::ConnectionRefused,
                        "refused",
                    ))),
                    vec!["104.16.1.20".parse().unwrap()],
                )
            },
            |_, _| async { Err(DnsErrorKind::Timeout) },
        )
        .await;

        assert!(
            matches!(result, Err(WsError::Tcp(_))),
            "original WsError::Tcp must be preserved when DoH fallback also fails"
        );
        assert_eq!(
            DNS_STATE
                .lock()
                .begin_lookup(epoch, domain, Instant::now())
                .0,
            DnsLookupDecision::Proceed {
                probe: DnsProbeKind::None
            },
            "TCP failure with unsuccessful DoH alternate must not trip DNS outage cooldown"
        );
    }

    #[tokio::test]
    async fn cf_connect_proceed_tcp_failure_enforces_single_phase_budget_and_blocks_duplicate_ip() {
        let epoch = crate::trace::change_network(1, 79303, true);
        let domain = "kws2.budget-and-dup-check.example";
        let dial_attempts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let dial_attempts_inner = std::sync::Arc::clone(&dial_attempts);
        let started = Instant::now();
        let phase_budget = Duration::from_millis(600);

        let result: Result<&str, WsError> = cf_connect_proceed_with(
            domain,
            true,
            epoch,
            DnsProbeKind::None,
            phase_budget,
            move |addr, _, _| {
                let counter = std::sync::Arc::clone(&dial_attempts_inner);
                async move {
                    let n = counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    if n == 0 {
                        assert_eq!(addr, domain);
                        tokio::time::sleep(Duration::from_millis(450)).await;
                        (
                            Err(WsError::Tcp(std::io::Error::new(
                                std::io::ErrorKind::ConnectionRefused,
                                "slow sinkhole refused",
                            ))),
                            vec!["104.16.1.33".parse().unwrap()],
                        )
                    } else {
                        tokio::time::sleep(Duration::from_millis(450)).await;
                        (Ok("should-not-exceed-budget"), Vec::new())
                    }
                }
            },
            |_, _| async { Ok("104.16.1.77".to_string()) },
        )
        .await;

        let elapsed = started.elapsed();
        assert!(
            matches!(result, Err(WsError::Tcp(_))),
            "alternate dial exceeding remaining phase budget must time out and preserve primary Tcp error"
        );
        assert!(
            elapsed < Duration::from_millis(800),
            "total primary + DoH + alternate work must fit inside one phase budget ({phase_budget:?}), got {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn cf_connect_proceed_tcp_failure_cancels_promptly_on_network_change() {
        let epoch = crate::trace::change_network(1, 79305, true);
        let domain = "kws2.handover-cancel.example";
        let started = Instant::now();

        let switch = tokio::spawn(async {
            tokio::time::sleep(Duration::from_millis(80)).await;
            crate::trace::change_network(2, 793051, true);
        });

        let result: Result<&str, WsError> = cf_connect_proceed_with(
            domain,
            true,
            epoch,
            DnsProbeKind::None,
            Duration::from_secs(2),
            |addr, _, _| async move {
                if addr == domain {
                    (
                        Err(WsError::Tcp(std::io::Error::new(
                            std::io::ErrorKind::ConnectionRefused,
                            "refused",
                        ))),
                        vec!["104.16.1.44".parse().unwrap()],
                    )
                } else {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    (Ok("stale-epoch-connect"), Vec::new())
                }
            },
            |_, _| async {
                tokio::time::sleep(Duration::from_secs(2)).await;
                Ok("104.16.1.88".to_string())
            },
        )
        .await;
        switch.await.unwrap();

        assert!(matches!(result, Err(WsError::NetworkChanged)));
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "handover during DoH fallback must cancel promptly, got {:?}",
            started.elapsed()
        );
    }
}
