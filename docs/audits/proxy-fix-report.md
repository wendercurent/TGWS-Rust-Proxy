# Отчёт об исправлении стабильности TGWS Rust Proxy

- **Ветка:** `fix/proxy-stability` (создана от `origin/main` `a6f66f46e4a59a10a0a2eea162c4289af612bd80`)
- **Дата:** 23 ноября 2026
- **Незатронутые области:** `feat/calls` (отдельная рабочая копия `tgws-calls`), `main`, release-подпись, `applicationId`, UI/навигация/анимации, политика TLS (plaintext WS/80 остаётся строго opt-in и запрещён на Wi-Fi), `docs/audits/proxy-stability-reaudit.md` (сохранён без изменений).

---

## 1. Сводная таблица исправлений по повторному аудиту (R1–R6)

| Ошибка | Причина | Исправление | Тест | Результат |
| --- | --- | --- | --- | --- |
| **R2 (Этап A) — TCP half-close теряет 21 байт и возвращает `BrokenPipe`** | В `bridge_tcp_observed` downstream-ветка при `r_read == 0` возвращала `Err(TcpClose::UpstreamEof)`, из-за чего `tokio::try_join!` немедленно отменял uplink-ветку и обрывал сокет до передачи оставшихся клиентских байтов. Также `bridge_tcp` передавал `Some(FIRST_RESPONSE_TIMEOUT)`. | Downstream при `Ok(Ok(0))` пробрасывает `c_write.shutdown()` (с проверкой ошибок записи/таймаута) и возвращает `Ok(())`, сохраняя uplink открытым. Ранний upstream EOF до первого ответа при `delivered == 0 && up_bytes > 0 && first_response_timeout.is_some()` однократно записывает `Evidence::PeerFailure` и завершает мёртвую MTProto-сессию без 120-секундного зависания. `bridge_tcp` использует `first_response_timeout = None`. Исправлено предупреждение Clippy `TcpClose::as_str(&self)`. | `tcp_half_close_after_upstream_fin_delivers_21_client_bytes`, `tcp_half_close_parallel_close_and_normal_eof`, `tcp_relay_cancellation_closes_both_sides`, `tcp_half_close_preserves_a_delayed_response`, `tcp_early_upstream_eof_after_request_records_peer_failure` | **PASS** (21/21 байт доставлены после upstream FIN в обоих режимах, 0 ошибок, все TCP-тесты 10/10) |
| **R3 (Этап B) — JNI `NotifyDefaultNetworkState` блокирует Android main thread > 270 мс во время `StartProxy`/`StopProxy`** | `StartProxy` и `StopProxy` удерживали `state_cell().lock()` на время bind (до 5 с) и shutdown/teardown (до 2 с), а `NotifyDefaultNetworkState` синхронно захватывал тот же `state_cell().lock()`. В `ProxyService.kt` `restartProxy()` игнорировал результат `requestNativeStop`, а `onDestroy()` мог поставить дублирующий `StopProxy`. | В `src/lib.rs` разделены `LIFECYCLE_LOCK` (сериализация `StartProxy`/`StopProxy`) и короткий `STATE` lock (никогда не удерживается на I/O/bind/teardown). `NotifyDefaultNetworkState` вообще не захватывает `STATE`/`LIFECYCLE_LOCK`: публикует `epoch` через `tokio::sync::watch::Sender<u64>` в один per-instance eviction worker, привязанный к `cancel_tasks`. В `ProxyService.kt` проверяется результат `requestNativeStop("restart")` и дедуплицируется `activeNativeStop`. | `notify_default_network_does_not_block_while_state_or_lifecycle_lock_is_held`, `network_change_during_start_stop_churn_stays_nonblocking` | **PASS** (callback завершается за < 1 мс при захваченных `STATE` и `LIFECYCLE_LOCK`, на уровне эталонной `main` `a6f66f4` ~1 мс против > 270 мс на `6080a46`) |
| **R4 (Этап C) — Запоздавшая очистка старого `epoch` удаляет сокеты и backoff нового `epoch`** | `WsPool::evict_stale_epoch(epoch)` фильтровал очередь и `refill_failures` по строгому равенству `== epoch` без проверки актуального `trace::network()` под lock. В `WsPool::get` и `WsPool::refill` `trace::network()` не перепроверялся внутри queue/refill lock. | В `evict_stale_epoch` под каждым lock перечитывается `live_epoch = trace::network()` и сравнивается поколение `NetworkKind::generation`: устаревший sweep (`target_gen < live_gen`) никогда не удаляет записи `>= target_gen` (включая `live_epoch`). В `WsPool::get` и `WsPool::refill` добавлена повторная проверка `trace::network() == epoch` внутри соответствующих lock. | `ws_pool_stale_epoch_eviction_does_not_remove_newer_epoch_entries_or_backoff`, `ws_pool_concurrent_evict_under_handover_preserves_new_epoch`, `ws_pool_evict_stale_epoch_removes_old_network_entries_and_keeps_current` | **PASS** (поздний sweep поколения N сохраняет 100% сокетов и backoff поколения N+1) |
| **R5a (Этап C) — Превышение общего бюджета checkout 1200 мс на молчащих idle-сокетах** | `WsPool::get` проверял `started.elapsed() >= CHECKOUT_BUDGET` только до вызова `ws.check_idle()`, поэтому два-три молчащих peer удерживали checkout до ~1310 мс. | Каждый вызов `ws.check_idle()` обёрнут в `tokio::time::timeout(remaining, ws.check_idle())` по оставшемуся бюджету `CHECKOUT_BUDGET`; при истечении сокет немедленно сбрасывается (`drop(ws)`). | `ws_pool_get_enforces_total_checkout_budget_across_silent_peers`, `ws_pool_get_skips_stale_socket_and_returns_healthy_second_socket` | **PASS** (3 молчащих peer возвращают miss в пределах <= 1280 мс) |
| **R5b — WS/TCP relay с терминальной ошибкой MTProto `-404` оставался открытым после дедлайна** | При `transport_error = true` отключался `first_response_wait`, и цикл продолжал ждать `ws.recv()` до 120 с даже после доставки терминальной ошибки клиенту. | После успешной записи буфера с терминальной ошибкой клиенту (`write_all`) `bridge_ws` и `bridge_tcp_observed` выполняют `shutdown()` клиентской записи и немедленно завершают relay (`reason=transport_error`), освобождая сокет. | `ws_terminal_transport_error_delivers_code_and_closes_promptly`, `sticky_listener_pins_one_init_and_rejects_cross_epoch_upgrade` | **PASS** (код `-404` доставлен клиенту, `Evidence::TransportError(-404)` записан, relay закрыт за < 20 мс) |
| **R1 (Этап D) — Общий CF/Worker cooldown `(epoch, kind)` блокировал независимые DC и альтернативные endpoint** | `Manager::family` ключёвался `(epoch, Route)`, из-за чего 4 таймаута DC1 main на холодной сети переводили весь `CfWss` в `FamilyCooling` и блокировали независимые DC2/DC5, другие роли (`main`/`media`) и другие CF-домены. | Ключ circuit breaker переведён на `BreakerKey { scope, kind, endpoint }` (`(epoch, DcKey{dc, is_media, is_test}, Route, endpoint)`). Каждый `(DC, role, endpoint)` имеет собственный bounded backoff (`4s..64s`) и эксклюзивный half-open probe без меж-DC блокировки. `SkipReason::FamilyBudget` также участвует в одном ограниченном 150-мс повторе. | `dc1_cf_failure_does_not_block_independent_dc2`, `dc1_media_cf_failure_does_not_block_dc1_main`, `failing_cf_endpoint_does_not_block_alternative_cf_endpoint_on_same_dc`, `multi_account_concurrent_dcs_isolate_failing_dc1_from_healthy_dc2_and_dc5` + 19 штатных routing-тестов | **PASS** (23/23 routing-тестов; отказы DC1 не блокируют DC2/DC5/другие роли/альтернативные endpoint, DC1 защищён от reconnect storm) |
| **R6 — Расхождение валидации secret между Kotlin (`Char.isDigit()`) и Rust (`hex::decode`)** | `ProxyController.isValidSecret` принимал 32 Unicode-цифры (например `\u0660`), тогда как Rust `StartProxy` отклонял их с кодом `-5`. | `ProxyController.isValidSecret` проверяет строго 32 ASCII hex-символа (`'0'..'9'`, `'a'..'f'`, `'A'..'F'`); несовместимое сохранённое значение автоматически мигрируется в `ensureSecretKey` без изменения валидных ASCII ключей. | `ProxyControllerSecretTest` (включая `\u0660` и `\u0966`), `start_proxy_rejects_invalid_secret_without_binding_or_overwriting` | **PASS** |

---

## 2. Сравнительный замер Stage B (Lifecycle Lock)

| Сборка / коммит | Условие измерения | Время возврата `NotifyDefaultNetworkState` |
| --- | --- | --- |
| Эталон `main` (`a6f66f4`) | `STATE` lock удерживается (по данным re-audit) | ~1 мс |
| Кандидат до исправления (`6080a46`) | `STATE` lock удерживается 270 мс (по данным re-audit) | > 270 мс (284 мс, `callback_finished=false`) |
| Текущая ветка (`f0b62af` / `HEAD`) | Одновременно удерживаются `STATE` и `LIFECYCLE_LOCK` + параллельный `StopProxy` churn | **< 1 мс** (`notify_default_network_does_not_block_while_state_or_lifecycle_lock_is_held` + `network_change_during_start_stop_churn_stays_nonblocking`, оба < 50 мс порог, фактически < 1 мс) |

---

## 3. Изменённые файлы и список коммитов

Коммиты на ветке `fix/proxy-stability` (поверх `origin/main` `a6f66f4`):
1. `fa5ffc7` — `fix(proxy): enforce first-response timeout and protocol evidence on WS and TCP`
2. `4447339` — `fix(routing): isolate DC failures, retry Busy slots, and record exhaustion reasons`
3. `1591562` — `fix(secret): reject invalid FFI secret before bind and serialize Controller init`
4. `e1b09b8` — `fix(pool): scan past stale sockets within checkout budget and evict old network epochs`
5. `d5a5626` — `fix(android): recover on NET_CAPABILITY_VALIDATED and harden service stop lifecycle`
6. `6080a46` — `docs(audits): add proxy stability fix report`
7. `d2fd9cc` — `fix(proxy): preserve TCP half-close after upstream FIN` *(Этап A — R2)*
8. `f0b62af` — `fix(lifecycle): decouple network callbacks from proxy start/stop lock` *(Этап B — R3)*
9. `f8cee1d` — `fix(pool): guard stale epoch eviction monotonically and cap checkout budget` *(Этап C — R4 + R5a)*
10. `bea8400` — `fix(routing): scope CF/Worker circuit breaker per DC, role, and endpoint` *(Этап D — R1)*
11. `46ab255` — `fix(relay,secret): close relay on terminal MTProto error and enforce ASCII hex secret` *(R5b + R6)*
12. *(текущий коммит)* — `docs(audits): update proxy fix report after re-audit fixes`

Изменённые файлы в этом цикле (поверх `6080a46`):
- `src/proxy.rs`
- `src/lib.rs`
- `src/routing.rs`
- `app/src/main/java/com/amurcanov/tgwsproxy/ProxyService.kt`
- `app/src/main/java/com/amurcanov/tgwsproxy/ProxyController.kt`
- `app/src/test/java/com/amurcanov/tgwsproxy/ProxyControllerSecretTest.kt`
- `docs/audits/proxy-fix-report.md`

---

## 4. Результаты проверок и сборок (Этап E)

| Проверка | Команда | Результат |
| --- | --- | --- |
| Rust full unit & integration suite | `cargo test --locked -- --test-threads=1` | **PASS** (exit 0: **82 passed, 0 failed, 11 ignored**, 19.65 s) |
| 5 независимых регрессионных проверок re-audit | `cargo test --locked -- --test-threads=1 --nocapture tcp_half_close_after_upstream_fin_delivers_21_client_bytes notify_default_network_does_not_block_while_state_or_lifecycle_lock_is_held ws_pool_stale_epoch_eviction_does_not_remove_newer_epoch_entries_or_backoff ws_pool_get_enforces_total_checkout_budget_across_silent_peers ws_terminal_transport_error_delivers_code_and_closes_promptly` | **PASS** (exit 0: **5 passed, 0 failed**, 1.23 s) |
| Isolated sticky-listener TLS loopback test | `cargo test --locked -- --ignored sticky_listener_pins_one_init_and_rejects_cross_epoch_upgrade --nocapture` | **PASS** (exit 0: **1 passed, 0 failed**, 0.83 s) |
| Rust Clippy | `cargo clippy --all-targets` | **PASS** (exit 0: **25 унаследованных warnings**, 0 новых warnings; предупреждение `TcpClose::as_str` устранено) |
| Rust Format check | `cargo fmt --check` | **FAIL (унаследовано)** (exit 1 на унаследованной кодовой базе, включая нетронутые файлы вроде `src/ws.rs`; массовое переформатирование не выполнялось) |
| Diff hygiene | `git diff --check a6f66f4..HEAD` | **PASS** (exit 0) |
| Android Gradle JVM unit tests | `.\gradlew.bat :app:testArm64DebugUnitTest --no-daemon` | **PASS** (exit 0, `BUILD SUCCESSFUL`) |
| Native ARM64 Rust build | `cmd /c build_so.bat --arm64-only` (`cargo build --release --locked --target aarch64-linux-android`, с копированием из `$CARGO_TARGET_DIR`) | **PASS компиляция** (58.23 s; `.so` обновлён в `build\generated\tgwsNative\arm64-v8a\libtgwsproxy.so`) |
| Android ARM64 Debug APK | `.\gradlew.bat :app:assembleArm64Debug --no-daemon` | **PASS** (exit 0, `BUILD SUCCESSFUL in 1m 3s`) |

### Контрольные суммы артефактов сборки
- Fresh ARM64 `.so` (`build\generated\tgwsNative\arm64-v8a\libtgwsproxy.so`): `2,284,032` bytes, SHA-256 `9639E2AE0F2996BBB10E0E0C651BA9719AF02E267965A4BBF4037F2D38D3FA65`
- Embedded `lib/arm64-v8a/libtgwsproxy.so` внутри APK: SHA-256 `9639E2AE0F2996BBB10E0E0C651BA9719AF02E267965A4BBF4037F2D38D3FA65` (**совпадение побайтово: `True`**)
- Debug APK (`app\build\outputs\apk\arm64\debug\app-arm64-debug.apk`): `20,539,632` bytes, SHA-256 `FB821C5DE9F34E28FA9DF34A25B510FFE1B5A1C172A5880DCEC0E7542C0A9196`

---

## 5. Ограничения и замечания для повторного аудита

1. **Внешняя сетевая недоступность DC1 на TECNO:** Исправление этапа D (изоляция CF/Worker cooldown по `(DC, role, endpoint)`) устраняет подавление независимых DC/ролей/endpoint, но **не гарантирует** соединение к DC1 на телефоне TECNO в сети, где отдельными пробами уже подтверждена внешняя сетевая/TLS недоступность прямых и CF-маршрутов для DC1.
2. **Физическое устройство и живой прогон:** Установка APK на телефон и живые тесты на устройстве (20 переключений A/B, медиа, 10 циклов Wi‑Fi↔LTE, 30-минутный soak) в этом цикле не выполнялись (телефон не затрагивался).
3. **Ветки и слияние:** Ветка `fix/proxy-stability` не объединялась с `main`; `main` и `feat/calls` не изменялись; релизы и push не выполнялись. Изменения готовы к повторному аудиту GPT-6.2 Sol.

---

## 6. Закрытие 4 финальных блокеров аудита Sol и интеграция экспериментальных транспортов (поверх `3c11c98`)

### 6.1. Исправление 4 оставшихся замечаний аудита

| Блокер | Причина | Исправление | Тест | Результат |
| --- | --- | --- | --- | --- |
| **1. Worker Circuit Breaker** | `Route::WorkerWss` использовал общий Telegram target IP вместо фактического Worker host, из-за чего независимые Worker-инстансы делили cooldown и half-open probe. | В `src/routing.rs` `BreakerKey` расширен полем `secure: bool`, а для `Route::WorkerWss` endpoint формируется по фактическому `candidate.host.to_ascii_lowercase()`. Независимые Worker-хосты, DC, роли (`main`/`media`/`test`) и TLS/WS80 изолированы; глобальные dial limits сохранены. | `worker_circuit_breaker_isolates_distinct_worker_hosts_sharing_same_ip`, `breaker_key_separates_tls443_and_ws80_on_same_endpoint` | **PASS** |
| **2. Breaker Storage (TTL + cap)** | `Manager::family` не очищал устаревшие записи в пределах одного network epoch, что допускало неограниченный рост карты. | В `src/routing.rs` добавлены `MAX_BREAKERS = 256`, `Family.updated`, `Family.generation`, `prune_breakers()`, `start_with_gen()` и `finish_family_gen()`. Просроченные неактивные записи удаляются в рамках одного epoch; активные cooldown и `half_open_owner` сохраняются; запоздавшие завершения вытеснённых записей не мутируют новые. | `breaker_storage_prunes_stale_entries_and_caps_size_preserving_active_cooldowns`, `stale_evicted_breaker_completion_does_not_mutate_recreated_entry` | **PASS** |
| **3. Native Stop (`ProxyService.kt`)** | `queueNativeStop`/`requestNativeStop` не различали причины неудачи, а restart мог выполняться при недоказанном останове старого Rust-инстанса. | Добавлен `NativeStopCoordinator.kt` с `NativeStopOutcome { SUCCESS, FAILED, TIMEOUT, CANCELLED }` (`allowsRestart = (this == SUCCESS)`). `ProxyService.kt` запускает restart строго при `SUCCESS`, сохраняя неблокирующий `NetworkCallback`. | `NativeStopCoordinatorTest` (6 JVM-тестов) | **PASS** |
| **4. Network Test False Pass** | `cf_wss443_and_plain_ws80_return_res_pq` мог завершиться успешно без подтверждённого MTProto `resPQ` на обоих обязательных маршрутах. | В `src/proxy.rs` тест усилен до строгой проверки валидного nonce-matched MTProto `resPQ` на `wss443` и `ws80` (сетевая проба остаётся `#[ignore]`). Отдельно добавлен управляемый детерминированный unit-тест `controlled_cf_res_pq_probe_matrix_never_false_passes`. | `controlled_cf_res_pq_probe_matrix_never_false_passes` | **PASS** |

### 6.2. Экспериментальные транспорты и 7-транспортная диагностика

Подробная спецификация, лицензии, матрица A/B/C/D и критерии перехода в AUTO вынесены в [`docs/transport-experiments.md`](../transport-experiments.md).

- **Cloudflare HTTP/2 Media (`src/cf_h2.rs`, `src/proxy.rs`, `src/lib.rs`)**: TLS/443 + строгая проверка сертификатов (`webpki_roots`) + обязательный ALPN `h2`, Flowseal-совместимый `/api` POST/HEAD framing, мультиплексирование `H2Lane`/`H2Pool`, bounded concurrency/backpressure/retry/replay, HTTP 429 cooldown, network-epoch eviction и idle pruning. По умолчанию **ВЫКЛ** (`SetCfH2MediaEnabled`, переключатель «Медиа через HTTP/2 (эксперимент)»).
- **Cloudflare / Worker WS/80 на Wi-Fi (`src/config.rs`, `src/proxy.rs`, `src/lib.rs`, Android UI/SettingsStore)**: отдельный флаг `CF_WS80_WIFI` (по умолчанию **ВЫКЛ**), независимый от cellular WS/80, никогда не применяется к `DirectWss` и `CfH2Media`, требует явного подтверждения через диалог предупреждения при первом включении.
- **7-транспортная диагностика (`GetRouteDiagnostics()`)**: `DirectWss`, `CfWss443`, `CfWs80`, `WorkerWss443`, `WorkerWs80`, `CfH2Media`, `TcpFallback` — с полями `available`, `last_protocol_response_age_s`, `verified_responses`, `failure_class`, `latency_ms`, `cooldown_s`, `dc`, `role`, `epoch`, `active_connections`, `auto_eligible` (без утечки MTProto secrets/PII).

### 6.3. Новые коммиты поверх `3c11c98`

13. `efc6518` — `fix(routing): isolate Worker circuit breakers by host and prune stale breaker entries`
14. `6835ec6` — `fix(lifecycle,tests): distinguish native stop outcomes and prevent false-pass CF resPQ probe`
15. `c1a3c2b` — `feat(h2): add experimental Cloudflare HTTP/2 media transport core`
16. `12c0cb9` — `feat(h2): integrate experimental HTTP/2 media transport into proxy bridge and FFI`
17. `dc5d60b` — `feat(routing): add opt-in CF/Worker WS/80 Wi-Fi fallback and A/B/C/D matrix tests`
18. `1f44c6c` — `feat(ui,diag): add H2 media & Wi-Fi WS/80 opt-in settings with consent and 7-transport diagnostics`
19. `a152d9e` — `test(regression): add H2 pool eviction/idle pruning and 7-transport diagnostics tests`
20. *(текущий коммит)* — `docs(audits,transports): update proxy fix report and add transport experiments doc`

### 6.4. Актуальные результаты тестов и контрольные суммы артефактов

- **Rust unit & integration suite** (`cargo test --locked --offline --lib -- --test-threads=1`): **PASS — 94 passed, 0 failed, 11 ignored**.
- **Android Kotlin JVM unit tests** (`.\gradlew.bat :app:testArm64DebugUnitTest --no-configuration-cache`): **PASS — 23 passed, 0 failed (`BUILD SUCCESSFUL`)**.
- **Fresh ARM64 `.so`** (`build\generated\tgwsNative\arm64-v8a\libtgwsproxy.so`): `2,515,000` bytes, SHA-256 `205A8374E639C39A8B2DB87EDD49DE4773AC9DAEC6EF75E2195CD2592F7731A7`.
- **Embedded `lib/arm64-v8a/libtgwsproxy.so` внутри APK**: SHA-256 `205A8374E639C39A8B2DB87EDD49DE4773AC9DAEC6EF75E2195CD2592F7731A7` (**точное побайтовое совпадение: `True`**).
- **ARM64 Debug APK** (`app\build\outputs\apk\arm64\debug\app-arm64-debug.apk`): `20,619,118` bytes, SHA-256 `438362E01B5E2C91E0AD1C6EA460D3BCACF1313B6B9916AC955C0237DB6CD460`.
- **TECNO CI8n (Android 13, `<device-serial>`, Wi-Fi `<local-wifi>`)**: подтверждены установка APK (`adb install -r`), запуск `MainActivity` без крашей (`AndroidRuntime:E` пуст), загрузка `arm64-v8a` `.so` (`TOTAL PSS: 55188 KB`, `Native Heap: 18252 KB`). Интерактивные полевые испытания 3-х аккаунтов Telegram и A/B/C/D сравнение фото/видео/файлов на живых аккаунтах **не проводились** и остаются гипотезой до ручного прогона.
