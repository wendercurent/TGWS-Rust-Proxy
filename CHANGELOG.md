# Changelog

## 1.3.2 (1257)

- Исправлен резервный маршрут DC4. Обычные подключения больше не отправляются на сервер для медиа, который мог ответить `-444` и вызвать отключение прокси в Telegram.
- При запуске TGWS отбрасывает сохранённые подсказки, если адрес не подходит для дата-центра или типа соединения. Перед подключением и проверкой восстановления действует та же проверка, в том числе для сокетов из пула.
- При обработке ручного списка Worker TGWS теперь пропускает веб-адреса Telegram на домене `web.telegram.org`. Настройки других доменов сохраняются.
- В именах APK указаны версия и вариант сборки. Ссылки для скачивания в README ведут на последний стабильный выпуск.

## 1.3.1 (1256)

- Исправлен учёт ошибок MTProto после первого ответа для WebSocket и TCP. После `-444` отозвано предпочтение маршрута для соответствующего DC и типа трафика.
- Ссылка для Telegram использует параметры работающего прокси или согласованный набор сохранённых настроек. Добавлена проверка адреса и подтверждение сетевого доступа.
- Исправлены отмена запуска службы звонков, закрытие TUN и освобождение ресурсов при ошибке загрузки нативной библиотеки.
- Исправлено применение HTTP 429 на пользовательских доменах. Обновлены rustls, rustls-webpki, webpki-roots и serde_json.
- В диагностике разработчика теперь видны поздние ошибки, использование пула и изменение состояния маршрута. Технические записи медиасеансов больше не отправляются в обычный журнал.

## 1.3.0 (1254)

- Prefer verified TLS on Wi-Fi and mobile. Automatic mode allows WS/80 and ordinary TCP as fallback. TLS-only mode excludes both. Preserve custom manual policies.
- Use protocol responses, repeated delays and interrupted transfers to select new routes. Require a nonce-matched resPQ before accepting a new HTTP/2 media connection.
- Keep the circular proxy control and separate local proxy status from Telegram calls. Add rounded fields, explicit secret visibility controls and compact profile selection. Personal call profiles require Android 8 or later.
- Open the calls screen with the active TGWS palette. Round profile menu actions and show a compact release card in Information.
- Persist boot and developer settings independently of screen lifetime. Report boot results after native listener startup. Show bounded live diagnostics in release builds when enabled.
- Exclude private storage from backup and device transfer. Update the same application ID in place to retain local settings and keys.

## 1.2.0

- Improve Telegram media loading, multi-stream downloads, and cold-start recovery: stop misrouting unconfigured CDN DC 203 to DC 2, support up to 8 concurrent download streams with bounded local backpressure (`30 s` write cap), and cancel dead-client dials immediately on local EOF.
- Keep `DirectWss` and `WsPool` healthier: replace pre-init active WebSocket `PING` probes with passive liveness checks, replenish active pool slots without blocking interactive traffic, redial transparently if a pooled `relay_init` write fails, handle Telegram `-404` media temp-key refreshes without revoking working routes, and raise data write timeout to `15 s` for large uploads.
- Improve Cloudflare TLS/DNS and mobile network handover recovery: send base-domain TLS SNI with full `kws` HTTP `Host` and strict certificate verification, bound full-SNI retries and CF TLS/443 timeout spirals, isolate DoH fallback from system DNS with canonical failed-IP exclusion and single-phase timeout budgets, fence DoH clients per network epoch, and dispatch Android default-network transitions immediately.
- Add opt-in Wi-Fi WS/80 availability suggestion when all TLS routes fail on Wi-Fi (WS/80 remains strictly opt-in and off by default), add Android package visibility for official standalone `org.telegram.messenger.web` and `org.telegram.messenger.beta`, and fix all 36 pre-existing Android Lint errors while preserving `minSdk = 21`.
- Limitations: tested on physical Android 13 ARM64 (Wi-Fi/LTE) and Android 11 Emulator (including standalone `org.telegram.messenger.web` DC 203 update download + PackageInstaller handoff); physical API 21–23, physical ARM32 hardware, 16 KiB kernel runtime, standalone update on physical handset, experimental `HTTP/2 Media`, multi-hour Doze/battery soak, and Telegram calls remain untested/unsupported.

## 1.1.0

- Keep Telegram sessions stable across temporary DNS and route failures, including several accounts on one device.
- Improve loading of fresh photos, videos and files on the routes that already worked in field checks. This is not a guarantee for every network.
- Restore a cooled route as a single half-open probe instead of repeating a full dial burst.
- Keep experimental Wi-Fi WS/80 and HTTP/2 Media off until the user turns them on.
- Check for a newer stable GitHub release from the Information screen, at most once every 12 hours, and open the release page in the browser. The app does not download or install an APK by itself.

## 1.0.0 · ARM64 release candidate

- Put appearance controls and the three palettes in the floating theme button.
- Add launcher icon previews with accessible selection for Fold, Relay T and Network 101.
- Show an Android chronometer and update the session totals whenever the displayed traffic or connection status changes. Confirm a sustained outage before showing it.
- Keep the log viewer and experimental routing controls in Dev. The release keeps connection settings, route diagnostics and the sanitized support report.

- Separate the listener, recent Telegram traffic and route health on the connection screen and notification.
- Refresh the Compose controls, settings groups, log viewer and the independent fork identity. Mask log exports and hide the key by default.
- Preserve the tested native transport in the review APK. The default build number is 124. Production requires the maintainer's package identity and private signing key.

- Prefer a responding route per Android network and signed Telegram data center. Use bounded retry and revalidation for alternatives.
- Keep the upstream connection bound to each session after the first relay init write. Reject a transport established across a network epoch change before sending init.
- Add Russian and English route diagnostics, controlled retry, and an option to use the configured route order.
- Refresh the default Material 3 palette and clarify original project credits. Disable inherited release discovery and reduce the details included in a copied support report.
- Build ARM64 review artifacts from pinned source dependencies. Keep final package ownership and release signing gated by owner configuration.
- Real Telegram media remains intermittent. See the route stability and device verification reports.
