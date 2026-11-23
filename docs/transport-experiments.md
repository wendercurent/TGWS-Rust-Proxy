# Экспериментальные транспорты TGWS Rust Proxy: HTTP/2 Media и Wi-Fi CF WS/80

Документ описывает два независимо управляемых экспериментальных транспорта, интегрированных в ветку `fix/proxy-stability` поверх исправлений стабильности ядра.

---

## 1. Описание транспортов

### 1.1. Cloudflare HTTP/2 Media (`CfH2Media`, модуль `src/cf_h2.rs`)
- **Назначение:** передача Telegram MTProto **медиа-сессий** (`is_media == true`, `!is_test_dc`) поверх HTTP/2 (`h2` по TLS/443) через Cloudflare edge, по схеме `Flowseal/tg-ws-proxy` — это **не** WebSocket поверх HTTP/2, а прямой потоковый HTTP/2 `POST /api` (с `HEAD /api` preflight для проверки/привязки и потоковым чтением/записью MTProto-фреймов).
- **Протокол и фрейминг:**
  - TLS 1.2/1.3 поверх порта **443** с обязательной проверкой сертификатов (`webpki_roots::TLS_SERVER_ROOTS`, отключение верификации невозможно).
  - Обязательный ALPN `h2` (`tls_cfg.alpn_protocols = vec![b"h2".to_vec()]`); если сервер не согласовал `h2`, соединение немедленно отклоняется.
  - Совместимость с существующим MTProto AES-CTR (`TrackedStream`) и форматами `Abridged` (`0xef`), `Intermediate` (`0xeeeeeeee`), `PaddedIntermediate` (`0xdddddddd`).
  - Мультиплексирование нескольких медиа-сессий в `H2Lane` / `H2Pool`, ограничение конкурентных запросов и байтов в полёте (`MAX_IN_FLIGHT_REQUESTS`, `MAX_IN_FLIGHT_BYTES`), backpressure, таймауты, отмена (`CancellationToken`).
  - Ограниченный повтор и bounded replay только для безопасных зашифрованных пакетов (`<= 64 KiB`, не более 3 попыток / 30 с).
  - Обработка HTTP `429` с cooldown, очистка при смене network epoch (`evict_stale_epoch`), удаление неактивных lanes (`prune_idle`) и сброс при `StopProxy`.
- **Изоляция от других маршрутов:**
  - Если `open_for_dc` завершился ошибкой до чтения клиентских пакетов, сессия безопасно откатывается на существующие маршруты (`DirectWss` / `CfWss` / `WorkerWss` / `TcpFallback`), **не отравляя** их circuit breaker.
  - После начала чтения клиентских пакетов сессия закреплена за H2 и **не пересылает** частично обработанный MTProto init на другой upstream.

### 1.2. Cloudflare / Worker WS/80 на Wi-Fi (`CfWs80` / `WorkerWs80` при `CF_WS80_WIFI`)
- **Назначение:** опциональный резервный WebSocket без TLS (порт 80) для маршрутов `CfWss` и `WorkerWss` на Wi-Fi в сетях с блокировкой TLS/443 (подтверждено на TECNO Android 13: CF WSS/443 давал TLS timeout, тогда как CF WS/80 устанавливал соединение за ~214 мс).
- **Порядок попыток при включённом `CF_WS80_WIFI` на Wi-Fi:**
  - Сначала пробуется защищённый `TLS/443` (`CfWss443` / `WorkerWss443`), и только при его отказе разрешается переход на `WS/80` (`CfWs80` / `WorkerWs80`) с отдельным бюджетом попыток (`cf_tls_attempts` vs `cf_ws80_attempts`) и отдельным ключом circuit breaker (`BreakerKey.secure`).
- **Инварианты:**
  - По умолчанию `CF_WS80_WIFI = false`.
  - Не влияет на существующий cellular WS/80 (`CFPROXY_PLAIN_WS80`).
  - **Никогда** не включается для `DirectWss` и **никогда** не превращает `CfH2Media` в незашифрованный `h2c`.
  - Не смешивает состояния Wi-Fi и LTE за счёт привязки к `network_epoch`.

---

## 2. Источники и лицензии

| Источник | Лицензия | Использование в проекте |
| --- | --- | --- |
| Текущий проект `wendercurent/TGWS-Rust-Proxy` | **GPL-3.0** | Базовое ядро и Android-приложение |
| [`Flowseal/tg-ws-proxy`](https://github.com/Flowseal/tg-ws-proxy) (`proxy/cf_h2.py`, `proxy/h2_transport.py`, `proxy/bridge.py`) | **MIT** | Протокольная спецификация `/api` HTTP/2 медиа-транспорта, заголовков и обработки HTTP 429 |
| [`valnesfjord/tg-ws-proxy-rs`](https://github.com/valnesfjord/tg-ws-proxy-rs) | **MIT** | Сравнение Rust-зависимостей и паттернов фрейминга |
| [`Alexingin/tg-ws-proxy-android`](https://github.com/Alexingin/tg-ws-proxy-android/blob/main/src/cf_h2.rs) | **GPL-3.0** | Архитектурный референс совместимости с Android Rust-ядром; модуль `src/cf_h2.rs` написан чисто поверх `h2 = "0.4"`, `http = "1"`, `bytes = "1"`, `futures-util = "0.3"` с интеграцией в нашу `TrackedStream`, `routing.rs` и `NetworkKind` |

Все использованные зависимости и протокольные референсы полностью совместимы с лицензией GPL-3.0 нашего репозитория.

---

## 3. Состояние реализации и матрица режимов A / B / C / D

Оба флага независимы и передаются из Android `SettingsStore` → `ProxyService` → JNI (`SetCfH2MediaEnabled`, `SetCfWs80Wifi`):

| Режим | `HTTP/2 Media` | `Wi-Fi WS/80` | Поведение |
| --- | --- | --- | --- |
| **A (Базовый, по умолчанию)** | OFF | OFF | Полностью идентично стабильной базовой маршрутизации |
| **B** | ON | OFF | Подходящие media DC используют H2/TLS/443 с безопасным fallback; остальной трафик не меняется |
| **C** | OFF | ON | На Wi-Fi для CF/Worker разрешён fallback WS/80 после TLS/443; H2 не используется |
| **D** | ON | ON | Оба транспорта активны по назначению; H2 строго требует TLS/443 + ALPN `h2`, отказ одного транспорта не портит другой |

---

## 4. Результаты тестирования

### Автоматические тесты (выполнены и подтверждены)
- **Rust (`cargo test --locked --offline --lib -- --test-threads=1`)**: **94 passed, 0 failed, 11 ignored**, включая:
  - `worker_circuit_breaker_isolates_distinct_worker_hosts_sharing_same_ip`
  - `breaker_key_separates_tls443_and_ws80_on_same_endpoint`
  - `breaker_storage_prunes_stale_entries_and_caps_size_preserving_active_cooldowns`
  - `stale_evicted_breaker_completion_does_not_mutate_recreated_entry`
  - `controlled_cf_res_pq_probe_matrix_never_false_passes`
  - `h2_framing_roundtrip_abridged_intermediate_padded`
  - `h2_tls_client_config_enforces_h2_alpn_and_webpki_roots`
  - `h2_media_roundtrip_and_multiplexing_over_local_h2_server`
  - `h2_media_timeout_and_cancellation_release_in_flight_permits`
  - `h2_pool_evicts_stale_epoch_and_prunes_idle_lanes`
  - `wifi_ws80_opt_in_and_abcd_transport_matrix`
  - `diagnostics_reports_all_seven_transports_and_auto_eligibility_without_secrets`
- **Android Kotlin JVM (`.\gradlew.bat :app:testArm64DebugUnitTest`)**: **23 passed, 0 failed** (включая `NativeStopCoordinatorTest` — 6 тестов для `SUCCESS`/`FAILED`/`TIMEOUT`/`CANCELLED`).

### Проверка на физическом устройстве TECNO CI8n (Android 13, `<device-serial>`)
- **Подтверждено:** сборка `arm64-v8a` Release `.so` + Debug APK (побайтовое совпадение SHA-256), установка `adb install -r`, запуск `MainActivity` без крашей на Wi-Fi (`<local-wifi>`), загрузка нативной библиотеки (`TOTAL PSS: 55188 KB`, `Native Heap: 18252 KB`).
- **Остаётся гипотезой до ручного полевого прогона:** сравнительные замеры режимов A/B/C/D на 3-х живых аккаунтах Telegram (сообщения, фото, видео, файлы, скорость, частота ошибок, время восстановления при Wi-Fi↔LTE).

---

## 5. Условия применения, совместимость с Android и ABI

- **Целевая платформа:** Android (тестировано на Android 13 / API 33, `arm64-v8a`, поддержка 16 KB page alignment).
- **Условия применения H2 Media:** `CF_H2_MEDIA == true`, `is_media == true`, `!is_test_dc`, поддерживаемый MTProto framing (`Abridged` / `Intermediate` / `PaddedIntermediate`), валидный TLS/443 + ALPN `h2`.
- **Условия применения Wi-Fi WS/80:** `CF_WS80_WIFI == true`, активная сеть — Wi-Fi, маршрут — `CfWss` или `WorkerWss`, предварительный отказ TLS/443.

---

## 6. Ограничения безопасности

1. **TLS verification никогда не отключается** на защищённых маршрутах (`DirectWss`, `CfWss443`, `WorkerWss443`, `CfH2Media`).
2. **Wi-Fi WS/80 не имеет внешнего TLS-шифрования и аутентификации сервера:** хотя MTProto обеспечивает собственное шифрование, внешний транспорт открыт для наблюдения/подмены на пути до Cloudflare. Поэтому:
   - флаг выключен по умолчанию;
   - при первом включении в UI отображается предупреждение и требуется явное согласие пользователя (`AlertDialog`);
   - автоматическое включение запрещено.
3. **Диагностика (`GetRouteDiagnostics`)** не записывает MTProto secrets, ключи, телефонные номера или личные данные.

---

## 7. Механизм отключения

- **UI (Расширенные сетевые настройки):**
  - «Медиа через HTTP/2 (эксперимент)» — выключение немедленно переводит новые медиа-сессии на стандартную маршрутизацию (при следующей перенастройке / перезапуске прокси).
  - «Разрешить CF WS/80 на Wi-Fi» — выключение немедленно возвращает Wi-Fi к строго защищённой политике TLS/443 для всех новых подключений.
- **Программно / FFI:** `SetCfH2MediaEnabled(0)` и `SetCfWs80Wifi(0)`.

---

## 8. Критерии перехода из `experimental` в `AUTO`

В `GetRouteDiagnostics()` подготовлена 7-транспортная модель (`DirectWss`, `CfWss443`, `CfWs80`, `WorkerWss443`, `WorkerWs80`, `CfH2Media`, `TcpFallback`) с полем `auto_eligible`. На текущем этапе экспериментальные транспорты **не включаются автоматически**.

Перевод в будущий режим `AUTO` допускается только при одновременном выполнении всех критериев:
1. **Не менее 2 подтверждённых MTProto-ответов** (`verified_responses >= 2`) в текущем `network_epoch` для конкретной пары `(DC, role, endpoint)` — одиночная успешная проба не считается доказательством стабильности.
2. **Отсутствие активного cooldown** и терминальных транспортных ошибок на выбранном маршруте.
3. **Уважение пользовательского согласия:** для незашифрованных маршрутов (`CfWs80`, `WorkerWs80`) `auto_eligible` **всегда `false`**, пока пользователь явно не разрешил WS/80 для данного типа сети.
4. **Полевые испытания на реальных устройствах (включая TECNO Android 13):** подтверждение отсутствия деградации по скорости, ошибкам, памяти/сокетам и времени восстановления в режимах A/B/C/D.
