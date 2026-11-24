# Отчёт об устранении релиз-блокеров независимой приёмки GPT-6.2 Sol (`fix/proxy-stability`)

**Репозиторий:** `wendercurent/TGWS-Rust-Proxy`  
**Ветка:** `fix/proxy-stability` (эталон `origin/main` = `a6f66f4`, базовый HEAD до исправлений = `b294600`, финальный кодовый HEAD = `163b6a5`)  
**Статус готовности к релизу:** **NOT READY FOR PUBLIC RELEASE — LAB VERIFIED, PENDING LIVE TECNO VALIDATION** (все 6 подтверждённых релиз-блокеров устранены и покрыты независимыми регрессионными тестами; живое устройство TECNO в данной сессии не подключалось, причина зависания свежих медиа на Wi-Fi не объявлена исправленной до полевого A/B-прогона).

---

## 1. Сводка исправлений по этапам (SHA, причина, сценарий, результат)

### Этап 1. Circuit breaker: изоляция при насыщении (`ce8bc51`)
- **Файл:** `src/routing.rs`
- **Точная причина дефекта:** При заполнении глобальной таблицы `family` (жёсткий предел `MAX_BREAKERS = 256`) 256 активными cooldown или in-flight permits одного проблемного DC, `start_with_gen` возвращал `Err(SkipReason::FamilyBudget)` для любой новой записи, включая независимые здоровые маршруты `CfWss` на DC2 и `WorkerWss` на DC3.
- **Исправление:**
  - Сохранён жёсткий глобальный лимит памяти `MAX_BREAKERS = 256` без временных неограниченных структур.
  - Введена квота на scope (`MAX_BREAKERS_PER_SCOPE = 32`), запрещающая одному DC/роли монополизировать таблицу.
  - При появлении нового независимого scope (`scope_count == 0`) в полностью заполненной таблице (256 активных cooldown из разных scope) вытесняется ровно 1 неактивный (`in_flight == 0`) слот из наиболее населённого scope (`count > 1`). Активные half-open / in-flight permits (`in_flight > 0`) **никогда** не вытесняются; cooldown и generation fencing сохранены.
- **Независимый регрессионный сценарий:**
  1. `single_dc_256_cooldowns_cannot_monopolize_table_or_block_independent_dc2_cf_and_dc3_worker`: 256 провальных endpoint одного DC1 -> таблица не превышает `MAX_BREAKERS_PER_SCOPE = 32` для DC1; независимый здоровый CF DC2 и Worker DC3 получают admission и подтверждают `ProtocolResponse`.
  2. `single_dc_256_in_flight_permits_cannot_monopolize_table_or_block_independent_dcs`: 256 незавершённых half-open / in-flight permits одного DC1 -> DC2 и DC3 не блокируются, активные permits не вытесняются.
  3. `multi_scope_256_cooldown_saturation_admits_new_independent_dc_without_evicting_in_flight`: 256 активных cooldown распределены по нескольким DC + защищённый in-flight permit -> новый независимый DC получает admission, `family.len() <= 256`, защищённый in-flight permit не тронут.
- **Результат:** **PASS** (`routing::tests`: 37 passed, 0 failed).

### Этап 2. Native stop: согласованность состояния Android-сервиса (`3484510`)
- **Файлы:** `app/src/main/java/com/amurcanov/tgwsproxy/NativeStopCoordinator.kt`, `app/src/main/java/com/amurcanov/tgwsproxy/ProxyService.kt`, `app/src/test/java/com/amurcanov/tgwsproxy/NativeStopCoordinatorTest.kt`
- **Точная причина дефекта:** При возврате `FAILED`, `TIMEOUT` или `CANCELLED` от нативного `StopProxy()` сервис выполнял `onStoppedCleanup()` (снимал foreground notification и wakelock) и мог публиковать `ProxyStatus.STOPPED`, пока Rust listener всё ещё продолжал слушать порт. При `ACTION_STOP` / `onDestroy` остановка и подтверждение факта остановки не были разделены, а устаревший restart мог стартовать поверх сменившегося поколения lifecycle.
- **Исправление:**
  - Разделены запрос остановки и подтверждение фактической остановки (`isStoppedConfirmed()` + ограниченная сверка `requestStopAndReconcile(reason)` до 3 попыток с шагом 50 мс при неопределённом результате `TIMEOUT`/`FAILED`).
  - `ProxyServiceStopWiring.executeRestart(...)` принимает `expectedGeneration` и `currentGeneration`: при `!outcome.allowsRestart` очистка (`onStoppedCleanup()`) и публикация `STOPPED` **не выполняются**, новый native instance не запускается; при расхождении generation устаревший restart отменяется.
  - `ProxyServiceStopWiring.executeStop(...)` используется в `ProxyService.stopProxy()`: снятие foreground/wakelock, публикация `STOPPED` и `stopSelf()` выполняются только при `outcome.isCleanStop` (`SUCCESS` / `ALREADY_STOPPED`). При отказе/таймауте foreground-сервис и возможность повторной остановки сохраняются.
  - `ProxyService.onDestroy()` публикует `STOPPED` только при подтверждённой остановке. `NetworkCallback` остаётся полностью неблокирующим.
- **Независимый регрессионный сценарий:** Расширенный `NativeStopCoordinatorTest.kt` (ненулевой код, `-1` при живом listener, `-1` при уже остановленном listener, зависшая остановка `TIMEOUT`, отмена `CANCELLED`, успешная сверка при `requestStopAndReconcile`, отмена устаревшего restart при смене generation, запрет снятия foreground/публикации `STOPPED` при `FAILED`/`TIMEOUT`).
- **Результат:** **PASS** (`.\gradlew.bat :app:testArm64DebugUnitTest --no-daemon --rerun-tasks`: `BUILD SUCCESSFUL`).

### Этап 3. Фоновая MTProto-проба: точные границы фреймов (`a0ca9e4`)
- **Файл:** `src/proxy.rs`
- **Точная причина дефекта:** `run_background_wifi_tls_probe` передавала в `reply_is_res_pq` обрезанный срез `&buf[..total]`, оставляя непроверенными любые лишние/мусорные байты в хвосте уже прочитанного буфера.
- **Исправление:**
  - Введён детерминированный парсер `validate_res_pq_stream(buf, nonce) -> ResPqStreamState` (`Incomplete` / `Valid` / `Invalid`), который проходит по всем последовательным полным Intermediate-фреймам в буфере:
    - требует точного совпадения границ фреймов без остаточных мусорных байтов;
    - отвергает quick-ack (бит `0x8000_0000`), terminal transport errors (`len == 4`, например `-404`), невыровненные или слишком короткие фреймы;
    - допускает несколько корректно обрамлённых последовательных сообщений только если каждое из них валидно обрамлено, среди них есть полный `resPQ` с совпадающим `nonce`, а хвост не содержит мусора или неполного фрейма.
- **Независимый регрессионный сценарий (`background_res_pq_stream_validates_exact_frame_boundaries_and_rejects_trailing_junk`):**
  1. Укороченные 44 байта -> `Incomplete`/`Invalid` (не `Valid`).
  2. Полный корректный `resPQ` -> `Valid`.
  3. Полный `resPQ` + неожиданный мусорный хвост -> `Invalid`.
  4. Несколько корректно обрамлённых сообщений (валидный `resPQ` + валидный последующий фрейм) -> `Valid`.
  5. Частичный фрейм в хвосте -> `Incomplete` (не `Valid`).
  6. Terminal transport error (`-404`) -> `Invalid`.
- **Результат:** **PASS** (`cargo test --locked res_pq -- --test-threads=1`).

### Этап 4. DNS recovery: изоляция, поколения сети, `Busy` и Google DoH (`d890a58`)
- **Файл:** `src/cfproxy.rs`
- **Точные причины дефектов:**
  1. Глобальный DNS outage gate блокировал независимый здоровый непрогретый CF-хост, который ещё не участвовал в сбое.
  2. Поздний `prune(old_epoch)` мог откатывать `outage.epoch` и удалять актуальный DNS-кэш нового поколения сети.
  3. В `cf_connect_domain` ошибка `WsError::Busy` (слот занят, resolver не вызывался) попадала в ветку, где мог регистрироваться DNS success.
  4. Google DoH запрашивался по `https://8.8.8.8/dns-query?name=...` и `https://dns.google/dns-query?name=...`, но у Google JSON API расположен на `/resolve?name=...&type=...`, а `/dns-query` принимает только RFC 8484 wireformat и возвращает HTTP 400.
- **Исправление:**
  - **A. Изоляция DNS:** `NxDomain` не активирует глобальный outage gate; глобальный gate включается только при сбоях `>= 2` различных хостов (`failed_hosts`); даже при активном глобальном gate непрогретый хост без сбоев в текущем epoch получает 1 ограниченную контрольную пробу (`DnsProbeKind::ColdHost`) с освобождением через `DnsProbeGuard`.
  - **B. Network generation:** Монотонная проверка `epoch_gen(epoch) = epoch >> 3` в `prune`, `begin_lookup`, `record_success`, `record_failure` запрещает старому epoch очищать или перезаписывать кэш нового поколения.
  - **C. Busy:** `WsError::Busy | WsError::Canceled | WsError::NetworkChanged` обрабатываются отдельно без вызова `record_success`.
  - **D. Google DoH:** Обновлены `DOH_ENDPOINTS` на официальные JSON-интерфейсы без ослабления TLS-проверки:
    - Cloudflare: `https://1.1.1.1/dns-query`, `https://cloudflare-dns.com/dns-query`
    - Google: `https://8.8.8.8/resolve`, `https://dns.google/resolve`
- **Независимые регрессионные сценарии и показатели DNS-восстановления:**
  - `dns_outage_bounds_reconnect_storm_and_recovers_within_30s_without_restart`: 120+ одновременных клиентов, 12 доменов, отказ и восстановление DNS -> количество DNS-попыток жёстко ограничено (нет reconnect storm), реальное время прогона теста в стенде `0.00s` (контролируемые часы + max backoff `15s`, восстановление без рестарта `<= 30s`).
  - `dns_global_gate_isolates_uncached_healthy_host_and_rejects_stale_epoch_prune`: 12 доменов / 500 обращений, активный глобальный gate -> здоровый непрогретый хост получает `ColdHost` probe и резолвится; поздний `prune(old_epoch)` не стирает актуальный кэш нового поколения.
  - `doh_google_resolve_and_cloudflare_dns_query_endpoints_work_independently`: локальный mock HTTP DoH сервер проверяет независимые `/resolve` (Google) и `/dns-query` (Cloudflare), отказ провайдера, HTTP 400, NXDOMAIN, SERVFAIL, пустые ответы и отбрасывание loopback IP.
- **Результат:** **PASS** (`cfproxy::rate_limit_tests`: 7 passed, 0 failed).

### Этап 5. Свежесть WS/80 и безопасность (`ee78bd8`)
- **Файл:** `src/routing.rs`
- **Точная причина дефекта:** `Health.updated` обновлялся на любое событие маршрута (включая HTTP Upgrade 101 / `Evidence::Reachable`), и именно он использовался для оценки свежести `ProtocolResponse`. В результате WS/80 с `ProtocolResponse` возрастом 901 с получал приоритет после нового HTTP 101 возрастом 2 с.
- **Исправление:**
  - В `Health` добавлено отдельное поле `last_protocol_response_at: Option<Instant>`, обновляемое **только** на `Evidence::ProtocolResponse | Evidence::Sustained`.
  - `Reachable` (HTTP 101), `TransportVerified`, `start_route`, DNS success и ошибки никогда не продлевают `last_protocol_response_at`.
  - `order()`, `scope_tls_failing()`, `has_fresh_scope_ws80_proof()` и `transport_diag()` используют строго `last_protocol_response_at` с привязкой к точному `(endpoint, DC, role, test, transport, epoch)`. Политика TLS для DirectWss и HTTP/2 не менялась; пользовательский opt-in сохранён.
- **Независимый регрессионный сценарий (`ws80_stale_protocol_response_901s_is_not_refreshed_by_http_upgrade`):**
  - `ProtocolResponse` (t=0) -> проверка приоритета на t+10s -> сдвиг на t+901s -> `Reachable` (HTTP Upgrade 101) -> `order()` на t+903s -> устаревший WS/80 **не** получает приоритет, `last_protocol_response_age_s >= 903` -> новый `ProtocolResponse` на t+904s восстанавливает приоритет.
- **Результат:** **PASS**.

### Этап 6. HTTP/2: достоверность диагностики (`b9038ed`)
- **Файлы:** `src/cf_h2.rs`, `src/proxy.rs`, `src/cold_probe.rs`
- **Точная причина дефекта:** `is_verified_mtproto_reply` считал любое тело `>= 40` байт с ненулевыми первыми 8 байтами (например, произвольные `[0x93; 44]`) подтверждённым MTProto-ответом (`protocol_response_verified = true`).
- **Исправление:**
  - Введена честная классификация `H2ReplyClass`:
    - `Empty` (пустое тело),
    - `BinaryBody` (бинарный HTTP 200 ответ, не являющийся валидным MTProto-конвертом, включая 44-байтный мусор),
    - `PlainEnvelopeUnverified` (незашифрованный конверт без совпадения `resPQ` + `nonce`),
    - `OpaqueEncryptedEnvelope` (`auth_key_id != 0`, `len >= 40`, `(len - 24) % 16 == 0` — авторизованный зашифрованный MTProto-конверт; прокси не имеет ключей и **не** заявляет криптографическую верификацию),
    - `VerifiedResPq` (полный незашифрованный `resPQ`, валидированный через `crate::proxy::reply_is_res_pq` по точному 16-байтному `nonce` из `req_pq`/`req_pq_multi` того же POST-запроса без модификации полезной нагрузки).
  - `protocol_response_verified` и `verified_responses` инкрементируются **только** при `VerifiedResPq`. В диагностику добавлены отдельные счётчики `opaque_encrypted_replies`, `http_binary_replies` и `verification_scope = "unencrypted_res_pq_only"`.
  - H2 остаётся выключенным по умолчанию (`CF_H2_MEDIA_ENABLED = false`).
- **Независимый регрессионный сценарий (`h2_reply_classification_distinguishes_verified_res_pq_from_junk_and_opaque_encrypted` + повтор 128 seq / 128 par POST, 429 isolation, stale epoch, TLS fallback):**
  - Проверены все 7 fixtures: HEAD 200 + 44-байтный мусор, пустое тело, HTTP 200 + HTML, plain envelope с неверным nonce, полный валидный `resPQ`, terminal `-404`, зашифрованный opaque envelope без auth key.
- **Результат:** **PASS** (`cf_h2::tests`: 12 passed, 0 failed).

### Этап 7. Безопасная диагностика зависания свежих медиа на Wi-Fi (`6fd53ba`)
- **Файлы:** `src/trace.rs`, `src/proxy.rs`, `src/routing.rs`
- **Что добавлено:**
  - Ограниченный кольцевой буфер (`MAX_MEDIA_DIAG_SESSIONS = 32`) в `src/trace.rs`, публикуемый в `GetRouteDiagnostics()["mediaSessions"]` и в структурированном логе `stage=media_diag`.
  - Для каждой media-сессии фиксируются: анонимный `sessionId`, технические метки `startedUnixMs`/`endedUnixMs`, `signedDc` (`-1`, `-2`, `-4`, `-5`), `transport`, `secure`, `endpoint` (только через `allowlisted_host`), `phase` (`dns_failed`, `tls_ws_waiting`, `cooling`, `open_failed`, `first_response_timeout`, `error_after_mtproto_response`, `mid_transfer_drop`, `stalled_after_pin`, `completed_bytes_client_closed`, `cancelled`, `handover`), `closeReason`, `bytesUp`, `bytesDown`, `firstResponseMs`, `lastDownAgeMs`, `durationMs`, `hasMtprotoResponse`, `sustained`, `transportErrorCode`, `attempts`, `dnsFailures`, `tlsWsFailures`, `coolingSkips`, `reconnectCount` (повторы к тому же `(epoch, signedDc)` за последние 60 с).
  - **Приватность:** не записываются тексты сообщений, имена файлов, auth keys, MTProto secrets, идентификаторы аккаунтов и произвольные хосты.
- **Тест:** `trace::tests::media_session_diagnostics_distinguishes_all_stall_and_failure_phases_safely` — **PASS**.

---

## 2. Итоговые проверки качества и артефакты сборки (HEAD `163b6a5`)

| Проверка | Команда | Exit | Результат |
| --- | --- | --- | --- |
| Full Rust test suite | `cargo test --locked -- --test-threads=1` | `0` | **118 passed; 0 failed; 11 ignored** |
| Kotlin JVM unit tests | `.\gradlew.bat :app:testArm64DebugUnitTest --no-daemon --rerun-tasks` | `0` | **BUILD SUCCESSFUL** (штатный Gradle Test Executor, fallback не потребовался) |
| Clippy (all targets) | `cargo clippy --all-targets` | `0` | **27 warnings** по всему workspace (снижение с 61 до 27; 0 новых в изменённых строках) |
| Diff hygiene | `git diff --check origin/main...HEAD` | `0` | **CLEAN** (после удаления лишней пустой строки EOF в `docs/audits/proxy-fix-report.md`) |
| Fresh ARM64 `.so` | `.\build_so.bat --arm64-only` + копирование из `$CARGO_TARGET_DIR` | `0` (cargo) | Собрано из `163b6a5`, staged в `build\generated\tgwsNative\arm64-v8a\libtgwsproxy.so` |
| ARM64 Debug APK | `.\gradlew.bat :app:assembleArm64Debug --no-daemon` | `0` | **BUILD SUCCESSFUL** |

### Контрольные суммы (SHA-256)
- **Staged ARM64 `.so`** (`build\generated\tgwsNative\arm64-v8a\libtgwsproxy.so`):  
  `ADECC6F05EE53D42A71573F6CF77618AD7832873700B53ECE51669739C67D92A`
- **Embedded `lib/arm64-v8a/libtgwsproxy.so` внутри APK:**  
  `ADECC6F05EE53D42A71573F6CF77618AD7832873700B53ECE51669739C67D92A` (**точное побайтовое совпадение**)
- **ARM64 Debug APK** (`app\build\outputs\apk\arm64\debug\app-arm64-debug.apk`):  
  `ECDBAC7142FC62B5BBD8429912CE3BB0B983B1149FE238C8F4CA395CF928F6BD`

---

## 3. Статус режимов (A / C / H2)

- **Режим A (базовый TLS/443: DirectWss + CfWss443 + WorkerWss443):** **LAB VERIFIED / PENDING TECNO MEDIA A/B** — все 6 блокеров закрыты, регрессий в юнит/интеграционных тестах нет; требуется полевая проверка загрузки свежих медиа на Wi-Fi.
- **Режим C (Wi-Fi WS/80 opt-in / Cellular WS/80 opt-in):** **LAB VERIFIED (STRICT OPT-IN)** — свежесть `ProtocolResponse` отделена от HTTP 101, фоновая TLS-проба валидирует точные границы фреймов; требуется подтверждение на TECNO.
- **Режим H2 (`CfH2Media`):** **EXPERIMENTAL / OFF BY DEFAULT** — честная диагностическая классификация (`VerifiedResPq` vs `OpaqueEncryptedEnvelope` vs `BinaryBody`), без авто-включения.

---

## 4. Подтверждённые и неподтверждённые результаты на TECNO + A/B-методика для свежих медиа

- **Подтверждено в этой сессии:** сборка свежих ARM64 `.so` и APK из HEAD `163b6a5`, побайтовое совпадение JNI SHA-256, 118 Rust тестов + Kotlin JVM тесты.
- **Не подтверждено в этой сессии:** живое устройство TECNO не было подключено (`adb devices` вернул пустой список). Живые мобильные прогоны, переключения Wi-Fi <-> LTE и реальная загрузка свежих фото/видео/кружков в Telegram **не выполнялись**.

### A/B-методика для одного и того же свежего файла на TECNO (без очистки данных Telegram)
> Выберите **новый** (ранее не открывавшийся на устройстве) медиафайл (фото или короткое видео 3–15 МБ) в канале/ленте, чтобы исключить попадание в кэш Telegram. При необходимости для каждого прогона берите отдельный свежий файл из того же канала/DC или используйте отмену загрузки до завершения (`< 20%`). Данные Telegram не очищать.

1. **Прогон 1 — Wi-Fi A (базовый TLS/443, WS/80 Wi-Fi OFF, H2 OFF):**
   - Зафиксируйте точное время нажатия на загрузку (`HH:MM:SS`).
   - Ждите 20–30 с; если загрузка зависла или завершилась, снимите диагностику (`GetRouteDiagnostics()` / `adb logcat -d | Select-String "stage=media_diag|stage=close|routes_exhausted"`).
2. **Прогон 2 — Wi-Fi C (Wi-Fi WS/80 opt-in ON, H2 OFF):**
   - На новом некэшированном файле того же типа/канала повторите шаг 1 и снимите `mediaSessions`.
3. **Прогон 3 — LTE с разрешённым cellular WS/80:**
   - Переключитесь на LTE, убедитесь в смене `generation` в диагностике, загрузите свежий файл и снимите `mediaSessions`.
4. **Прогон 4 — Повторная загрузка после отмены (Wi-Fi A и Wi-Fi C):**
   - Начните загрузку нового файла, отмените на полпути и нажмите «Загрузить» повторно — проверьте `reconnectCount`, `phase` (`stalled_after_pin` vs `mid_transfer_drop` vs `completed_bytes_client_closed` vs `cooling`) и `signedDc`.

---

## 5. Оставшиеся технические риски

1. **Неустановленная корневая причина зависания свежих медиа на Wi-Fi:** новая диагностика `mediaSessions` позволит точно отличить блокировку конкретного media DC, зависание на закреплённом маршруте (`stalled_after_pin`), разрыв после первых байт (`mid_transfer_drop` / `error_after_mtproto_response`) или клиентское закрытие Telegram (`completed_bytes_client_closed`), но сама проблема на Wi-Fi ещё не воспроизведена с новыми логами и **не** объявлена исправленной.
2. **Скрипт `build_so.bat --arm64-only` при заданном `$env:CARGO_TARGET_DIR`:** `cargo build` собирает библиотеку корректно, но шаг `copy` в `.bat` ожидает локальный `target\...`, поэтому копирование в `build\generated\tgwsNative\arm64-v8a\libtgwsproxy.so` выполнялось явно с проверкой SHA-256.
3. **Устаревшее предупреждение Kotlin opt-in в `ProxyService.kt:777`:** `ExperimentalCoroutinesApi` warning при компиляции Kotlin (существовало до этой сессии, на поведение не влияет).

---

## 6. Точные задачи для следующей контрольной проверки GPT-6.2 Sol

1. Проверить изоляцию `src/routing.rs` под насыщением 256 cooldown и 256 in-flight permits: убедиться, что независимые DC2 CF и DC3 Worker получают полный `resPQ`, таблица ограничена `<= 256`, а активные half-open permits не вытесняются.
2. Проверить связку `ProxyService.kt` + `NativeStopCoordinator.kt` при `FAILED`, `TIMEOUT`, `CANCELLED` и смене lifecycle generation: подтвердить отсутствие ложного `STOPPED`, снятия foreground/wakelock при живом listener и двойного запуска native instance.
3. Проверить `validate_res_pq_stream` в `src/proxy.rs` на всех 6 edge cases (44 байта, полный `resPQ`, `resPQ` + мусорный хвост, несколько валидных фреймов, частичный хвост, `-404`).
4. Проверить `src/cfproxy.rs`: изоляцию холодного здорового CF-хоста при глобальном DNS outage gate, отклонение позднего `prune(old_epoch)`, отсутствие ложного DNS success на `WsError::Busy` и корректность Google DoH `/resolve` vs Cloudflare `/dns-query`.
5. Проверить `src/routing.rs` (`last_protocol_response_at`): 901-секундный `ProtocolResponse` + новый HTTP 101 не поднимает приоритет WS/80.
6. Проверить `src/cf_h2.rs`: 44-байтный мусор и opaque encrypted envelope не выставляют `protocol_response_verified = true` и `verified_responses > 0`; повтор 128 seq / 128 par POST и 429 isolation без утечек.
7. Выполнить полевой A/B-прогон свежей APK (`ECDBAC71...`) на TECNO по методике из раздела 4 и проанализировать `mediaSessions` / `stage=media_diag` для установления точной причины зависания свежих медиа на Wi-Fi.
