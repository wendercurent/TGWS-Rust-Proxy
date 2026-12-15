# TGWS — прокси для Telegram на Android

Если Telegram зависает на «Соединение…» или не загружает видео, **TGWS Rust Proxy** сам подберёт маршрут на Wi-Fi и в мобильной сети. Прокси работает на телефоне. Для чатов и файлов не нужны свой сервер и VPN.

<p align="center">
  <a href="https://github.com/wendercurent/TGWS-Rust-Proxy/releases/latest/download/proxy-universal-release.apk"><img src="docs/download-android.svg" width="308" alt="Скачать TGWS для Android — универсальный APK"></a>
</p>

<p align="center">
  <a href="https://github.com/wendercurent/TGWS-Rust-Proxy/releases/latest">Все APK и SHA-256</a> ·
  <a href="docs/personal-calls.ru.md">Звонки</a> ·
  <a href="https://github.com/wendercurent/TGWS-Rust-Proxy/issues">Помощь</a>
</p>

## Как подключить Telegram

1. [Скачайте универсальный APK](https://github.com/wendercurent/TGWS-Rust-Proxy/releases/latest/download/proxy-universal-release.apk) и установите его на телефоне с Android 5.0 или новее.
2. Запустите **TGWS Rust** и нажмите на круг с самолётиком. Дождитесь надписи **«Прокси ждёт Telegram»**.
3. Нажмите **«Применить в Telegram»** и подтвердите подключение в Telegram. Для проверки откройте фото в чате.

Для переписки этого достаточно. **Звонки Telegram** можно подключить отдельно на Android 8.0 и новее.

<p align="center">
  <a href="docs/screenshots/1.3.0/home.png"><img src="docs/screenshots/1.3.0/home.png" width="300" alt="Прокси запущен. Под кругом с самолётиком доступна кнопка «Применить в Telegram»"></a>
  <a href="docs/screenshots/1.3.0/providers.png"><img src="docs/screenshots/1.3.0/providers.png" width="300" alt="Добавление профиля звонков Telegram через rstream, ExpressTURN или импорт данных TURN"></a>
</p>

<p align="center"><a href="docs/screenshots/1.3.0/home.png">Запуск прокси</a> · <a href="docs/screenshots/1.3.0/providers.png">Выбор сервиса звонков</a> · Нажмите на снимок, чтобы увеличить</p>

## Чем полезен TGWS

- **Чаты и медиа.** Локальный MTProto-прокси TGWS подбирает пути для переписки и загрузки файлов отдельно. Если сервер с видео отвечает медленно, приложение может сменить маршрут для новых загрузок, сохранив подключение к чатам.
- **Смена сети.** При переходе с домашнего Wi-Fi на мобильный интернет приложение заново оценивает доступные маршруты. Вручную подбирать сервер для каждой сети не нужно.
- **Автозапуск.** В настройках включите «Запускать прокси после перезагрузки». Служба стартует после первой разблокировки, если Android разрешает фоновый запуск. Звонки при этом остаются выключенными.
- **Управление с телефона.** Остановить прокси можно тем же кругом или из уведомления. Чтобы вернуться к прямому подключению, отключите прокси и в настройках Telegram.

### Какой режим выбрать

Для повседневного использования подойдёт режим **«Автоматически»**. Сначала приложение пробует маршруты с проверенным TLS. При повторных сбоях или задержках оно может перейти на WebSocket через порт 80 или обычный TCP. У этих вариантов нет внешнего TLS. Шифрование MTProto сохраняется. Когда TLS снова доступен, он получает приоритет для новых соединений.

Выберите **«Только TLS»**, если соединения без внешнего TLS вам не подходят. В некоторых сетях связь в этом режиме может быть недоступна. Для ручной настройки Cloudflare, WebSocket и HTTP/2 есть режим **«Вручную»**. Перед сменой режима остановите прокси.

### Как включить звонки Telegram

Если сообщения доходят, а вызов остаётся на этапе соединения, откройте **«Звонки Telegram» → «Настроить звонки»**. Подключите личный профиль rstream или ExpressTURN, затем нажмите **«Включить звонки»**. Профиль позволяет передавать данные звонка через промежуточный сервер TURN. Можно сохранить несколько профилей и выбирать их перед разговором.

Android запросит разрешение на локальный VPN и может отключить уже работающий VPN. Маршрут ограничен одним официальным клиентом Telegram и выбранными диапазонами адресов. Трафик других приложений через TURN не проходит.

**[Настроить звонки пошагово →](docs/personal-calls.ru.md)**

## Какой APK скачать

Если не знаете архитектуру телефона, выберите **Universal**. Откройте скачанный файл. Android может попросить разрешить установку из этого источника. После установки разрешение можно отозвать.

| Скачать APK | Для какого устройства |
| --- | --- |
| [Universal](https://github.com/wendercurent/TGWS-Rust-Proxy/releases/latest/download/proxy-universal-release.apk) | Телефоны и планшеты с ARM64 или ARM32 |
| [ARM64](https://github.com/wendercurent/TGWS-Rust-Proxy/releases/latest/download/proxy-arm64-v8a-release.apk) | 64-битный Android, `arm64-v8a` |
| [ARM32](https://github.com/wendercurent/TGWS-Rust-Proxy/releases/latest/download/proxy-armeabi-v7a-release.apk) | 32-битный Android, `armeabi-v7a` |

**Обновление.** С версии 1.2.0 или 1.3.0 можно сразу перейти на последнюю версию. Установите APK поверх приложения из этого репозитория. Так сохранятся настройки и профили. Проверить обновления можно в разделе **«Информация»**. [Что нового в последнем выпуске](https://github.com/wendercurent/TGWS-Rust-Proxy/releases/latest) · [SHA-256 файлов](https://github.com/wendercurent/TGWS-Rust-Proxy/releases/latest/download/SHA256SUMS.txt)

## Частые вопросы

<details>
<summary><strong>Почему TGWS ждёт Telegram, хотя я уже включил прокси?</strong></summary>

Это значит, что локальный прокси готов принять подключение. Нажмите «Применить в Telegram» и убедитесь, что в самом Telegram включён именно этот прокси. По умолчанию он работает на этом же телефоне по адресу `127.0.0.1`, порт `1443`. Если кнопка не открывает нужный клиент, используйте вкладку «Ссылка». Ссылка содержит секрет подключения, не публикуйте её.

</details>

<details>
<summary><strong>Сообщения приходят, но не открываются фото и видео. Что делать?</strong></summary>

Разверните «Маршруты» на главном экране и проверьте состояние подключений для медиа. Если включён режим «Только TLS», часть серверов может быть недоступна в вашей сети. Если вам подходят резервные соединения без внешнего TLS, остановите прокси и выберите «Автоматически». Запустите прокси снова и повторите загрузку.

</details>

<details>
<summary><strong>Почему растёт счётчик трафика, когда я не звоню?</strong></summary>

Счётчик под кнопкой подключения показывает всё, что Telegram отправил и получил через основной прокси за сеанс, включая фоновые загрузки. Квоту сервера звонков смотрите у своего провайдера. Пока маршрут звонков активен, возможен расход на служебный обмен и другие подходящие UDP-пакеты Telegram. После разговора можно нажать «Выключить звонки».

</details>

<details>
<summary><strong>Как сообщить о проблеме?</strong></summary>

[Создайте обращение](https://github.com/wendercurent/TGWS-Rust-Proxy/issues/new/choose). Укажите версии TGWS и Android, тип сети, выбранный режим и шаг, на котором возникла проблема. Для диагностики включите режим разработчика и откройте «Логи». Перед отправкой удалите личные данные. Никому не передавайте ссылку прокси, пароли, токены или содержимое профиля.

</details>

## Telegram proxy for Android

TGWS Rust Proxy runs a local Telegram MTProto proxy on Android. It automatically selects routes for Telegram messages, photos and videos over Wi-Fi and mobile data. Chat traffic needs no system VPN or self-hosted server. Optional Telegram calls use a personal TURN profile and a local VPN scoped to one official Telegram client and selected IPv4 networks. [Download the Android APK](https://github.com/wendercurent/TGWS-Rust-Proxy/releases/latest/download/proxy-universal-release.apk) · [Release notes](https://github.com/wendercurent/TGWS-Rust-Proxy/releases/latest)

## О проекте

TGWS Rust Proxy — независимый проект с открытым исходным кодом на Rust и Kotlin. В основе — [Flowseal/tg-ws-proxy](https://github.com/Flowseal/tg-ws-proxy) и [amurcanov/tg-ws-proxy-android](https://github.com/amurcanov/tg-ws-proxy-android). [Лицензия GPL-3.0](LICENSE) · [Уведомление MIT](LICENSE-Flowseal)

[Конфиденциальность](PRIVACY.md) · [Безопасность](SECURITY.md) · [История изменений](CHANGELOG.md) · [Сборка и участие в проекте](CONTRIBUTING.md) · [Кодекс поведения](CODE_OF_CONDUCT.md)
