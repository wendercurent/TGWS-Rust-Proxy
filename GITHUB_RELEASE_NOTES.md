**[Скачать TGWS 1.3.2 для Android · Universal APK](https://github.com/wendercurent/TGWS-Rust-Proxy/releases/download/v1.3.2/TGWS-1.3.2-Universal.apk)**

[ARM64 · arm64-v8a](https://github.com/wendercurent/TGWS-Rust-Proxy/releases/download/v1.3.2/TGWS-1.3.2-ARM64.apk) · [ARM32 · armeabi-v7a](https://github.com/wendercurent/TGWS-Rust-Proxy/releases/download/v1.3.2/TGWS-1.3.2-ARM32.apk) · [SHA-256](https://github.com/wendercurent/TGWS-Rust-Proxy/releases/download/v1.3.2/SHA256SUMS.txt)

В этом обновлении я исправил ошибку выбора сервера, из-за которой Telegram мог показать предупреждение о неправильной настройке и отключить прокси, хотя TGWS продолжал работать.

### Что исправлено

- **Резерв для обычных подключений.** При проблемах со связью TGWS мог направить обычное соединение на сервер Telegram для медиа. Я проверил этот сценарий на серверах Telegram. Сервер для медиа принял первый запрос обычного подключения, а на следующем этапе вернул ошибку `-444`. Теперь в четвёртом дата-центре (DC4) TGWS использует этот сервер только для медиа.
- **Повторное подключение.** TGWS игнорирует неподходящие адреса, которые запомнила предыдущая версия. Перед подключением и проверкой восстановления связи приложение сверяет сервер с дата-центром и типом трафика.
- **Ручная настройка.** Если в список Worker случайно внесён адрес веб-сервера Telegram, TGWS пропустит его. Остальные адреса сохранятся.

Спасибо команде [TGLock](https://github.com/by-sonic/tglock/releases/tag/v2.0.0-beta.19) за разбор ошибки `-444`.

### Как обновиться

**Можно сразу перейти с 1.2.0, 1.3.0 или 1.3.1.** Скачайте один APK и установите его поверх TGWS из этого репозитория. Все три варианта подписаны прежним сертификатом. Удалять приложение, очищать данные и менять секрет не нужно.

Теперь в имени каждого APK есть версия и вариант сборки, например `TGWS-1.3.2-Universal.apk`. Если не знаете, какой файл нужен, выберите **Universal**.

Если Telegram уже отключил прокси, после обновления запустите TGWS, нажмите **«Применить в Telegram»** и подтвердите подключение. Если предупреждение повторится, [сообщите о проблеме](https://github.com/wendercurent/TGWS-Rust-Proxy/issues). Укажите версии Android и Telegram, время сбоя и тип сети. Не публикуйте секрет, ссылку на прокси, данные TURN или переписку.

[Настройка прокси](https://github.com/wendercurent/TGWS-Rust-Proxy#readme) · [Звонки Telegram](https://github.com/wendercurent/TGWS-Rust-Proxy/blob/main/docs/personal-calls.ru.md) · [Изменения с 1.3.1](https://github.com/wendercurent/TGWS-Rust-Proxy/compare/v1.3.1...v1.3.2)

versionCode: 1257
