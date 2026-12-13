pub mod balancer;
pub mod cf_h2;
pub mod cfproxy;
pub mod config;
pub mod crypto;
mod diagnostics;
mod dial;
pub mod faketls;
pub mod proxy;
mod routing;
#[cfg(test)]
mod tls_hello;
mod trace;
pub mod ws;

use config::*;
use once_cell::sync::OnceCell;
use parking_lot::Mutex;
use proxy::{apply_default_dc_redirects, parse_cidr_pool, run_proxy, ProxyPools};
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tokio::runtime::Runtime;
use tokio_util::sync::CancellationToken;

// Глобальный рантайм — никогда не дропается
static RUNTIME: OnceCell<Runtime> = OnceCell::new();

struct ProxyState {
    pools: Arc<ProxyPools>,
    handle: tokio::task::JoinHandle<()>,
    cancel_tasks: CancellationToken,
}

static STATE: OnceCell<Mutex<Option<ProxyState>>> = OnceCell::new();
static LIFECYCLE_LOCK: OnceCell<Mutex<()>> = OnceCell::new();
static NETWORK_EPOCH_TX: OnceCell<tokio::sync::watch::Sender<u64>> = OnceCell::new();

fn state_cell() -> &'static Mutex<Option<ProxyState>> {
    STATE.get_or_init(|| Mutex::new(None))
}

fn lifecycle_lock() -> &'static Mutex<()> {
    LIFECYCLE_LOCK.get_or_init(|| Mutex::new(()))
}

fn network_epoch_tx() -> &'static tokio::sync::watch::Sender<u64> {
    NETWORK_EPOCH_TX.get_or_init(|| tokio::sync::watch::channel(trace::network()).0)
}

fn runtime() -> &'static Runtime {
    RUNTIME.get_or_init(|| {
        // Многопоточный рантайм, кол-во воркеров адекватно мобиле
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .thread_name("tgwsproxy-rt")
            .enable_all()
            .build()
            .expect("failed to build global tokio runtime")
    })
}

fn cstr_to_string(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(p).to_string_lossy().into_owned() }
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::time::Duration;

    #[test]
    fn start_proxy_rejects_unshareable_ports_before_initialization() {
        let null = std::ptr::null();
        for port in [-1, 0, 65536] {
            assert_eq!(
                unsafe { StartProxy(null, port, null, null, 0) },
                -3,
                "port {port}"
            );
        }
    }

    #[test]
    fn stop_releases_listener_and_pending_init_for_repeated_rebinds() {
        let addr = TcpListener::bind(("127.0.0.1", 0))
            .unwrap()
            .local_addr()
            .unwrap();
        let host = CString::new("127.0.0.1").unwrap();
        let secret = CString::new("42424242424242424242424242424242").unwrap();
        let pool_size = POOL_SIZE.swap(0, Ordering::Relaxed);
        let cf_enabled = CFPROXY_ENABLED.swap(false, Ordering::Relaxed);
        struct Reset {
            pool_size: i32,
            cf_enabled: bool,
        }
        impl Drop for Reset {
            fn drop(&mut self) {
                StopProxy();
                POOL_SIZE.store(self.pool_size, Ordering::Relaxed);
                CFPROXY_ENABLED.store(self.cf_enabled, Ordering::Relaxed);
            }
        }
        let _reset = Reset {
            pool_size,
            cf_enabled,
        };

        for _ in 0..3 {
            let result = unsafe {
                StartProxy(
                    host.as_ptr(),
                    i32::from(addr.port()),
                    std::ptr::null(),
                    secret.as_ptr(),
                    0,
                )
            };
            assert_eq!(result, 0);
            assert_eq!(
                unsafe { StartProxy(host.as_ptr(), 0, std::ptr::null(), secret.as_ptr(), 0) },
                -3
            );
            let mut socket = TcpStream::connect(addr).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(1)))
                .unwrap();
            socket.write_all(&[0x42]).unwrap();
            assert_eq!(StopProxy(), 0);
            let mut byte = [0];
            match socket.read(&mut byte) {
                Ok(0) => {}
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {}
                result => panic!("pending init was not closed after stop: {result:?}"),
            }
        }
    }

    #[test]
    fn start_proxy_rejects_invalid_secret_without_binding_or_overwriting() {
        let addr = TcpListener::bind(("127.0.0.1", 0))
            .unwrap()
            .local_addr()
            .unwrap();
        let host = CString::new("127.0.0.1").unwrap();
        let previous = PROXY_SECRET.read().clone();
        *PROXY_SECRET.write() = "11111111111111111111111111111111".to_string();

        for bad in [
            "",
            "short",
            "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz",
            "4242424242424242424242424242424200",
        ] {
            let secret = CString::new(bad).unwrap();
            let result = unsafe {
                StartProxy(
                    host.as_ptr(),
                    i32::from(addr.port()),
                    std::ptr::null(),
                    secret.as_ptr(),
                    0,
                )
            };
            assert_eq!(
                result,
                -5,
                "expected invalid secret rejection for len={}",
                bad.len()
            );
            assert_eq!(*PROXY_SECRET.read(), "11111111111111111111111111111111");
            assert!(
                TcpStream::connect_timeout(&addr, Duration::from_millis(100)).is_err(),
                "listener must not bind when secret is invalid"
            );
        }

        *PROXY_SECRET.write() = previous;
    }

    #[test]
    fn notify_default_network_does_not_block_while_state_or_lifecycle_lock_is_held() {
        let before = trace::network();
        let _lifecycle_guard = lifecycle_lock().lock();
        let _state_guard = state_cell().lock();

        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let started = std::time::Instant::now();
        let handle = std::thread::spawn(move || {
            NotifyDefaultNetworkState(1, 4242, 1);
            let _ = done_tx.send(started.elapsed());
        });

        let elapsed = done_rx
            .recv_timeout(Duration::from_millis(100))
            .expect("NotifyDefaultNetworkState blocked while STATE/LIFECYCLE lock was held");
        handle.join().unwrap();
        assert!(
            elapsed < Duration::from_millis(50),
            "NotifyDefaultNetworkState took too long under lock: {elapsed:?}"
        );
        assert_ne!(
            trace::network(),
            before,
            "NotifyDefaultNetworkState must still advance network epoch"
        );
    }

    #[test]
    fn network_change_during_start_stop_churn_stays_nonblocking() {
        let addr = TcpListener::bind(("127.0.0.1", 0))
            .unwrap()
            .local_addr()
            .unwrap();
        let host = CString::new("127.0.0.1").unwrap();
        let secret = CString::new("42424242424242424242424242424242").unwrap();
        let pool_size = POOL_SIZE.swap(0, Ordering::Relaxed);
        let cf_enabled = CFPROXY_ENABLED.swap(false, Ordering::Relaxed);
        struct Reset {
            pool_size: i32,
            cf_enabled: bool,
        }
        impl Drop for Reset {
            fn drop(&mut self) {
                StopProxy();
                POOL_SIZE.store(self.pool_size, Ordering::Relaxed);
                CFPROXY_ENABLED.store(self.cf_enabled, Ordering::Relaxed);
            }
        }
        let _reset = Reset {
            pool_size,
            cf_enabled,
        };

        let result = unsafe {
            StartProxy(
                host.as_ptr(),
                i32::from(addr.port()),
                std::ptr::null(),
                secret.as_ptr(),
                0,
            )
        };
        assert_eq!(result, 0);

        let stop_thread = std::thread::spawn(|| StopProxy());
        let mut max_elapsed = Duration::ZERO;
        for step in 0..5i64 {
            let started = std::time::Instant::now();
            NotifyDefaultNetworkState(if step % 2 == 0 { 1 } else { 2 }, 700 + step, 1);
            let elapsed = started.elapsed();
            if elapsed > max_elapsed {
                max_elapsed = elapsed;
            }
        }
        assert_eq!(stop_thread.join().unwrap(), 0);
        assert!(
            max_elapsed < Duration::from_millis(50),
            "NotifyDefaultNetworkState blocked during StopProxy: max_elapsed={max_elapsed:?}"
        );
    }

    #[test]
    fn notify_default_network_state_never_blocks_when_h2_pool_mutex_is_held() {
        let _h2_guard = cf_h2::GLOBAL_H2_POOL.lock_state_for_test();
        let before = trace::network();
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            let started = std::time::Instant::now();
            NotifyDefaultNetworkState(2, 9911, 1);
            let _ = tx.send(started.elapsed());
        });
        let elapsed = rx
            .recv_timeout(Duration::from_millis(200))
            .expect("NotifyDefaultNetworkState blocked while H2Pool mutex was held!");
        handle.join().unwrap();
        assert!(
            elapsed < Duration::from_millis(50),
            "NotifyDefaultNetworkState took too long with H2Pool mutex held: {elapsed:?}"
        );
        assert_ne!(trace::network(), before);
    }
}

// ---------------------------------------------------------------------------
// Exports
// ---------------------------------------------------------------------------

/// # Safety
/// Указатели должны быть валидными C-строками (или null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn StartProxy(
    c_host: *const c_char,
    port: c_int,
    c_dc_ips: *const c_char,
    c_secret: *const c_char,
    verbose: c_int,
) -> c_int {
    let Ok(go_port @ 1..) = u16::try_from(port) else {
        return -3;
    };
    let _lifecycle = lifecycle_lock().lock();

    if state_cell().lock().is_some() {
        return -1;
    }

    let host = cstr_to_string(c_host);
    let dc_ips_str = cstr_to_string(c_dc_ips);
    let secret_str = cstr_to_string(c_secret);
    let is_verbose = verbose != 0;

    let valid_secret = secret_str.len() == 32 && hex::decode(&secret_str).is_ok();
    if !valid_secret {
        return -5;
    }

    init_logging(is_verbose);
    cfproxy::clear_cfproxy_429_cooldowns();

    *PROXY_SECRET.write() = secret_str;

    cfproxy::init_cfproxy_domains();

    let dc_opt_map = apply_default_dc_redirects(parse_cidr_pool(&dc_ips_str));

    let rt = runtime();
    let mut epoch_rx = network_epoch_tx().subscribe();
    let cancel_tasks = CancellationToken::new();
    let pools = Arc::new(ProxyPools::new(cancel_tasks.clone()));

    // Канал готовности: ждём успешного bind перед возвратом
    let (tx, rx) = std::sync::mpsc::channel::<std::io::Result<()>>();

    let pools_task = pools.clone();
    let host_task = host.clone();
    let map_task = dc_opt_map.clone();
    let cancel_root = cancel_tasks.clone();

    let handle = rt.spawn(async move {
        // Предварительный bind для сигнала готовности
        let addr = format!("{}:{}", host_task, go_port);
        match tokio::net::TcpListener::bind((host_task.as_str(), go_port)).await {
            Ok(listener) => {
                if tx.send(Ok(())).is_err() {
                    return;
                }
                if let Err(e) = run_proxy(
                    pools_task,
                    host_task,
                    go_port,
                    map_task,
                    cancel_root,
                    listener,
                )
                .await
                {
                    lerror!("listen on {}: {}", addr, e);
                }
            }
            Err(e) => {
                let _ = tx.send(Err(e));
            }
        }
    });

    match rx.recv_timeout(std::time::Duration::from_secs(5)) {
        Ok(Ok(())) => {}
        Ok(Err(error)) if error.kind() == std::io::ErrorKind::AddrInUse => return -4,
        _ => {
            cancel_tasks.cancel();
            handle.abort();
            return -3;
        }
    }

    let pools_evict = pools.clone();
    let cancel_evict = cancel_tasks.clone();
    rt.spawn(async move {
        loop {
            tokio::select! {
                _ = cancel_evict.cancelled() => break,
                changed = epoch_rx.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    let latest = *epoch_rx.borrow_and_update();
                    pools_evict.ws.evict_stale_epoch(latest).await;
                    cfproxy::prune_cfproxy_429_cooldowns(latest);
                    cf_h2::GLOBAL_H2_POOL.evict_stale_epoch(latest);
                }
            }
        }
    });

    *state_cell().lock() = Some(ProxyState {
        pools,
        handle,
        cancel_tasks,
    });

    0
}

#[unsafe(no_mangle)]
pub extern "C" fn NotifyDefaultNetwork(kind: c_int) {
    NotifyDefaultNetworkWithIdentity(kind, 0);
}

#[unsafe(no_mangle)]
pub extern "C" fn NotifyDefaultNetworkWithIdentity(kind: c_int, identity: i64) {
    NotifyDefaultNetworkState(kind, identity, 0);
}

#[unsafe(no_mangle)]
pub extern "C" fn NotifyDefaultNetworkState(kind: c_int, identity: i64, replaced: c_int) {
    let epoch = trace::change_network(kind.clamp(0, 4) as u8, identity as u64, replaced != 0);
    // All pool / cooldown / H2 evictions happen asynchronously on the background
    // epoch_rx worker so Android main / ConnectivityManager callback threads never block.
    let _ = network_epoch_tx().send(epoch);
}

/// 0 = legacy manual controls, 1 = automatic TLS first, 2 = verified TLS only.
/// Android sets this before starting the listener, along with per-service options.
#[unsafe(no_mangle)]
pub extern "C" fn SetRouteMode(mode: c_int) {
    // All mode-sensitive tasks and pools belong to a single service run.
    // Avoid changing policy under an in-flight handshake or a checked-out socket.
    let _lifecycle = lifecycle_lock().lock();
    if state_cell().lock().is_some() {
        return;
    }
    set_route_mode(mode);
    linfo!(
        "stage=route_mode mode={}",
        match route_mode() {
            RouteMode::Automatic => "automatic",
            RouteMode::Manual => "manual",
            RouteMode::TlsOnly => "tls_only",
        }
    );
}

#[unsafe(no_mangle)]
pub extern "C" fn SetStickyRouting(enabled: c_int) {
    AUTO_STICKY_ROUTING.store(enabled != 0, Ordering::Relaxed);
}

#[unsafe(no_mangle)]
pub extern "C" fn RetryFailedRoutes() -> c_int {
    let guard = state_cell().lock();
    i32::from(guard.as_ref().is_some_and(|state| {
        state
            .pools
            .routes
            .lock()
            .retry_cooled_routes(trace::network(), std::time::Instant::now())
    }))
}

#[unsafe(no_mangle)]
pub extern "C" fn GetRouteDiagnostics() -> *mut c_char {
    let guard = state_cell().lock();
    let Some(state) = guard.as_ref() else {
        return std::ptr::null_mut();
    };
    let data = state
        .pools
        .routes
        .lock()
        .diagnostics(trace::network(), std::time::Instant::now());
    CString::new(data.to_string()).map_or(std::ptr::null_mut(), CString::into_raw)
}

#[unsafe(no_mangle)]
pub extern "C" fn GetProxyStatus() -> c_int {
    if state_cell()
        .lock()
        .as_ref()
        .is_none_or(|state| state.handle.is_finished())
    {
        return 0;
    }
    trace::current_status(STATS.connections_validated_active.load(Ordering::Relaxed) > 0)
}

#[unsafe(no_mangle)]
pub extern "C" fn StopProxy() -> c_int {
    let _lifecycle = lifecycle_lock().lock();

    let state = match state_cell().lock().take() {
        Some(s) => s,
        None => return -1,
    };

    // graceful shutdown — НЕ дропаем рантайм
    linfo!("StopProxy: cancelling all tasks");
    state.cancel_tasks.cancel();

    let rt = runtime();
    let pools = state.pools.clone();
    let mut handle = state.handle;
    rt.block_on(async move {
        linfo!("StopProxy: waiting for proxy tasks to finish (max 2s)");
        if tokio::time::timeout(std::time::Duration::from_secs(2), &mut handle)
            .await
            .is_err()
        {
            handle.abort();
            let _ = handle.await;
        }
        linfo!("StopProxy: closing pool connections");
        pools.close_all().await;
        pools.reset().await;
        linfo!("StopProxy: done");
    });

    STATS.reset();
    trace::reset_status();
    cfproxy::clear_cfproxy_429_cooldowns();
    cf_h2::reset_h2_state();

    linfo!("StopProxy: exit");
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn SetPoolSize(size: c_int) {
    // Оригинал: pool_size = max(0, N); 0 отключает преконнект пула.
    POOL_SIZE.store(size.clamp(0, MAX_POOL_SIZE), Ordering::Relaxed);
}

#[unsafe(no_mangle)]
pub extern "C" fn SetBufferSizeKb(kb: c_int) {
    // proxy --buf-kb: размер SO_RCVBUF/SO_SNDBUF, минимум 4KB.
    let mut n = kb;
    if n < 4 {
        n = 4;
    }
    if n > 4096 {
        n = 4096;
    }
    BUFFER_SIZE.store(n * 1024, Ordering::Relaxed);
    RECV_BUF.store(n * 1024, Ordering::Relaxed);
    SEND_BUF.store(n * 1024, Ordering::Relaxed);
}

/// # Safety
/// `c_cache_dir` — валидная C-строка или null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn SetCfProxyCacheDir(c_cache_dir: *const c_char) {
    let dir = cstr_to_string(c_cache_dir);
    CFPROXY.write().cache_dir = dir.trim().to_string();
}

/// # Safety
/// Path must be a valid C string or null. Android supplies its private files directory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn SetRouteCacheDir(path: *const c_char) {
    let path = cstr_to_string(path);
    if !path.is_empty() {
        routing::set_cache_dir(path.into());
    }
}

/// # Safety
/// `c_user_domain` — валидная C-строка или null (можно списком через , ; пробел).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn SetCfProxyConfig(
    enabled: c_int,
    _priority: c_int,
    c_user_domain: *const c_char,
) {
    CFPROXY_ENABLED.store(enabled != 0, Ordering::Relaxed);
    let user_domain = cstr_to_string(c_user_domain);
    // Несколько доменов, как --cfproxy-domain. Невалидные имена отбрасываются,
    // чтобы одна ошибочная строка не подменяла весь пул.
    let list = cfproxy::configured_user_domains(&user_domain);
    let mut cfg = CFPROXY.write();
    cfg.user_domain = list.join(",");
    if !list.is_empty() {
        cfg.domains = list.clone();
        cfg.active = list[0].clone();
        crate::balancer::BALANCER
            .write()
            .update_domains_list(&cfg.domains);
    }
}

/// Controls whether new sessions may use raw MTProto TCP fallback.
#[unsafe(no_mangle)]
pub extern "C" fn SetTcpFallbackEnabled(enabled: c_int) {
    TCP_FALLBACK_ENABLED.store(enabled != 0, Ordering::Relaxed);
}

/// # Safety
/// `c_domains` — валидная C-строка или null (--cfproxy-worker-domain, repeatable).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn SetCfWorkerDomains(c_domains: *const c_char) {
    let raw = cstr_to_string(c_domains);
    *CF_WORKER_DOMAINS.write() = normalize_domain_pool(&coerce_domain_list_str(&raw));
}

/// # Safety
/// `c_domain` — валидная C-строка или null (--fake-tls-domain, ee-secret).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn SetFakeTlsDomain(c_domain: *const c_char) {
    let d = cstr_to_string(c_domain);
    *FAKE_TLS_DOMAIN.write() = d.trim().to_string();
}

#[unsafe(no_mangle)]
pub extern "C" fn SetDisableSecure(v: c_int) {
    // --no-secure: порт 80 для CF proxy/worker.
    DISABLE_SECURE.store(v != 0, Ordering::Relaxed);
}

/// Experimental Cloudflare HTTP/2 media transport (TLS/443 + ALPN h2 only). Default: OFF.
#[unsafe(no_mangle)]
pub extern "C" fn SetCfH2MediaEnabled(enabled: c_int) {
    cf_h2::set_h2_media_enabled(enabled != 0);
    if enabled != 0 {
        linfo!("CF HTTP/2 media transport enabled (experimental, TLS/443 + ALPN h2)");
    }
}

/// Cloudflare-only plaintext WebSocket on port 80 (cellular). Direct WSS is unchanged.
#[unsafe(no_mangle)]
pub extern "C" fn SetCfPlainWs80(enabled: c_int) {
    CFPROXY_PLAIN_WS80.store(enabled != 0, Ordering::Relaxed);
    if enabled != 0 {
        log_warn("CF WS/80 (cellular) enabled: plaintext, no TLS, no server authentication");
    }
}

/// Experimental opt-in Cloudflare/Worker plaintext WS/80 fallback on Wi-Fi.
/// DirectWss and HTTP/2 always stay on verified TLS/443.
#[unsafe(no_mangle)]
pub extern "C" fn SetCfWs80Wifi(enabled: c_int) {
    CF_WS80_WIFI.store(enabled != 0, Ordering::Relaxed);
    if enabled != 0 {
        log_warn("CF WS/80 (Wi-Fi) enabled by user consent: plaintext fallback, no TLS, no server authentication");
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn SetForceTestDc(v: c_int) {
    // --force-test-dc: весь трафик на тестовые DC.
    FORCE_TEST_DC.store(v != 0, Ordering::Relaxed);
}

#[unsafe(no_mangle)]
pub extern "C" fn SetProxyProtocol(v: c_int) {
    // --proxy-protocol: принимать PROXY protocol v1.
    PROXY_PROTOCOL.store(v != 0, Ordering::Relaxed);
}

/// # Safety
/// `c_secret` — валидная C-строка или null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn SetSecret(c_secret: *const c_char) {
    let s = cstr_to_string(c_secret);
    if s.len() != 32 {
        return;
    }
    if hex::decode(&s).is_err() {
        return;
    }
    *PROXY_SECRET.write() = s;
}

#[unsafe(no_mangle)]
pub extern "C" fn GetStats() -> *mut c_char {
    let s = STATS.summary();
    CString::new(s).unwrap_or_default().into_raw()
}

#[unsafe(no_mangle)]
pub extern "C" fn GetSecretWithPrefix() -> *mut c_char {
    // ee-secret при включённом FakeTLS: ee{secret}{domain_hex} — как в оригинале.
    let sec = PROXY_SECRET.read().clone();
    let ftls = FAKE_TLS_DOMAIN.read().clone();
    let full = if ftls.is_empty() {
        format!("dd{}", sec)
    } else {
        format!(
            "ee{}{}",
            sec,
            ftls.as_bytes()
                .iter()
                .map(|b| format!("{:02x}", b))
                .collect::<String>()
        )
    };
    CString::new(full).unwrap_or_default().into_raw()
}

/// # Safety
/// `p` должен быть указателем, ранее возвращённым из этой библиотеки.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn FreeString(p: *mut c_char) {
    if p.is_null() {
        return;
    }
    unsafe {
        let _ = CString::from_raw(p);
    }
}
