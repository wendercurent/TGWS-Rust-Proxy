# TGWS Rust Proxy v1.2.0

## Русский

Обновление улучшает стабильность медиа, многопоточных загрузок, переключений Wi-Fi ↔ LTE и работы пула соединений на проверенных сценариях.

### Что улучшено
- **Пул соединений и холодный старт**: пассивная проверка живости сокетов в пуле (вместо pre-init `PING`), фоновое пополнение и ротация активных слотов, прозрачный переподбор при сбое записи `relay_init`, корректная обработка `-404` при обновлении медиа-ключей Telegram и увеличенный таймаут записи (`15 с`) для крупных отправок.
- **Параллельные загрузки и CDN DC 203**: прокси использует запрошенный дата-центр (без ошибочной подмены ненастроенного CDN DC 203 на DC 2), поддерживает до 8 параллельных потоков скачивания с ограниченным локальным backpressure и отменяет ожидающий набор маршрута при закрытии клиента.
- **Cloudflare TLS, DoH и смена сети**: отправка базового домена в TLS SNI с сохранением `kws`-заголовка `Host` и строгой проверкой сертификата (`rustls` + `webpki_roots`), ограничение каскада таймаутов TLS/443, независимый DoH-резерв с исключением упавших канонических IP и единым бюджетом времени фазы, изоляция DoH-клиента по сетевой эпохе и немедленная реакция на смену сети Android.
- **Android и совместимость**: видимость standalone-клиента `org.telegram.messenger.web` и `org.telegram.messenger.beta`, подсказка для ручного включения WS/80 на Wi-Fi при отказе всех TLS-маршрутов (WS/80 и `HTTP/2 Media` остаются строго opt-in и выключены по умолчанию), устранены все 36 ошибок Android Lint при сохранении `minSdk = 21`.

### Ограничения
- Предрелизные debug-сборки (Wi-Fi с выключенным и включённым opt-in WS/80, LTE с opt-in WS/80, переключения сети, сообщения, медиа, файлы, короткая пауза) и подписанная production-сборка ARM64 (`dev.wendercurent.tgws`: контрольный прогон Wi-Fi с WS/80 ON/OFF, LTE с opt-in WS/80 и переключениями сети) проверялись на физическом ARM64-смартфоне Android 13. При блокировке Cloudflare TLS/443 провайдером и выключенном WS/80 дата-центры без прямого WebSocket-маршрута (DC 1, DC 5, CDN DC 203) могут не отвечать — проверка TLS не отключается, WS/80 автоматически не включается.
- Встроенное обновление standalone `org.telegram.messenger.web` (DC 203 + передача APK в системный установщик) подтверждено на Android 11 Emulator; на физическом смартфоне пакет не установлен.
- Физические устройства Android 5.0–6.0 (API 21–23), физические ARM32-устройства и ядро 16 KiB (Android 15+) не тестировались (сборки, `minSdk = 21` и выравнивание 16 KiB проверены статически).
- Экспериментальный режим `HTTP/2 Media` (выключен по умолчанию) и многочасовой тест Doze/батареи не проводились. Звонки Telegram не поддерживаются.

---

## English

This release improves media reliability, parallel transfers, Wi-Fi ↔ LTE handover recovery, and WebSocket pool reuse across verified test scenarios.

### What's Improved
- **WebSocket pool & cold start**: passive idle-socket liveness probing (replacing pre-init `PING`), background replenishment and active-slot rotation, transparent redial on pooled `relay_init` write failure, `-404` media temp-key refresh handling without revoking healthy `DirectWss` routes, and `15 s` data write timeout for larger uploads.
- **Parallel transfers & CDN DC 203**: use the requested data center (removing hardcoded misrouting of unconfigured CDN DC 203 to DC 2), support up to 8 concurrent download streams with bounded local client backpressure (`30 s`), and cancel a pending route dial when the local client disconnects.
- **Cloudflare TLS, DoH & network transitions**: base-domain TLS SNI with full `kws` HTTP `Host` and strict `rustls` + `webpki_roots` certificate validation, bounded full-SNI retries and CF TLS/443 timeout backoff, isolated DoH-only fallback with canonical failed-IP exclusion and single-phase timeout budgets, per-epoch DoH clients, and immediate Android default-network transition handling.
- **Android & compatibility**: package visibility for official standalone `org.telegram.messenger.web` and `org.telegram.messenger.beta`, opt-in Wi-Fi WS/80 hint when all TLS routes fail (WS/80 and `HTTP/2 Media` remain strictly opt-in and off by default), and all 36 pre-existing Android Lint errors fixed while keeping `minSdk = 21`.

### Known Limitations
- Pre-release debug builds (Wi-Fi with WS/80 off and opt-in on, LTE with opt-in WS/80, network handovers, messages, media, files, and a short background pause) and the signed production ARM64 build (`dev.wendercurent.tgws`: Wi-Fi WS/80 on/off, LTE with opt-in WS/80, and network handovers) were tested on a physical ARM64 Android 13 device. On networks blocking Cloudflare TLS/443 while WS/80 is off, data centers without a direct WebSocket route (DC 1, DC 5, CDN DC 203) may not respond — TLS verification is never disabled and WS/80 is never auto-enabled.
- Standalone `org.telegram.messenger.web` in-app update download (DC 203 + PackageInstaller handoff) passed on Android 11 Emulator; the package is not installed on the physical test handset.
- Physical Android 5.0–6.0 (API 21–23), physical ARM32-only hardware, and physical 16 KiB kernel page-size (Android 15+) devices were not tested (builds, `minSdk = 21`, and 16 KiB ELF/ZIP alignment were verified statically).
- Experimental `HTTP/2 Media` (off by default) and multi-hour Doze/battery drain soaks were not run. Telegram calls are not supported.

---

### Checksums (SHA-256)
- `proxy-arm64-v8a-release.apk`: `65349f3162d0eaf3ee24a6f3e9722663a46ef7af9f06a6a2e6034c1756770f39`
- `proxy-armeabi-v7a-release.apk`: `dd69b08776a663fec1da76de348eb3d767c8c264af38deeb7a6b5929a7fd6bb5`
- `proxy-universal-release.apk`: `5c29de3cade32551a4bf69274cfb7ae40565cd34c90bc3faed5ff6224b408cc8`

versionCode: 1252
