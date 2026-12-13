# TGWS Rust Proxy 1.3.0

В этой версии появились звонки Telegram через личные TURN-профили и автоматический выбор маршрутов для основного прокси. Привычный круг запуска остался на месте.

**Обновление с 1.2.0.** Скачайте APK и установите поверх приложения. Если не знаете архитектуру телефона, выберите **[Universal](https://github.com/wendercurent/TGWS-Rust-Proxy/releases/download/v1.3.0/proxy-universal-release.apk)**. Все три файла подписаны тем же сертификатом, что и 1.2.0. При обновлении штатной версии удалять приложение или очищать данные не нужно. У Core Test отдельное хранилище, его профили не переносятся между пакетами автоматически.

### Что изменилось

- **Звонки Telegram.** На Android 8+ можно добавить rstream, ExpressTURN или импортировать совместимые данные TURN. Действующий профиль и выбор на следующее подключение показаны отдельно. [Инструкция по настройке](https://github.com/wendercurent/TGWS-Rust-Proxy/blob/v1.3.0/docs/personal-calls.ru.md).
- **Маршруты.** «Автоматически» предпочитает проверенный TLS. Если связь ухудшается, возможен резерв без внешнего TLS, включая WS/80 и обычный TCP. Шифрование MTProto сохраняется. В «Только TLS» эти маршруты исключены. Ручные параметры доступны отдельно.
- **Медиа.** Учитываются ответы протокола, повторные задержки и зависшие передачи. Для совместимых медиа-соединений добавлена проверка HTTP/2 перед передачей данных. Доступность зависит от сети.
- **Интерфейс.** Экран звонков открывается с выбранной темой. Меню профиля и поля ввода получили скругления. В разделе «Информация» обновлена карточка следующего релиза.
- **Автозапуск и журнал.** Основной прокси может запускаться после перезагрузки и первой разблокировки. Звонки включаются отдельно. В режиме разработчика доступны живые события подключения.

### Перед первым звонком

Нужны официальный Telegram и личный TURN-профиль. Android попросит разрешение VPN. Если уже работает другой VPN, он может быть заменён. Маршрут ограничен одним клиентом Telegram и выбранными диапазонами IPv4. Через TURN проходят подходящие UDP-пакеты, возможен служебный расход. Счётчик основного прокси и квота провайдера учитываются отдельно.

### Что проверено

Подтверждены установка ARM64 поверх подписанной 1.2.0 на Android 13 и работа звонков по Wi-Fi на тестовой сборке с тем же ядром. В мобильной сети подтверждено подключение к серверу. Двусторонний звук на мобильной сети в этом прогоне не проверялся. На контрольном Wi-Fi для DC203 сработал WS/80. Для внешнего H2 до ответа протокола дойти не удалось. ARM32 и запуск на физическом устройстве с размером страницы 16 КиБ отдельно не проверялись.

### English

TGWS 1.3.0 adds optional Telegram calls with personal TURN profiles, TLS-first automatic routing, a TLS-only mode, a refreshed calls screen, a live event log and improved startup after reboot. Automatic mode may fall back to WS/80 or regular TCP without outer TLS. MTProto encryption remains enabled. The proxy requires Android 5.0 or later. Calls require Android 8.0 or later. Install over 1.2.0 to retain your settings. Choose Universal if unsure.

### APK

| Файл | Архитектура |
| --- | --- |
| `proxy-universal-release.apk` | ARM64 и ARM32 |
| `proxy-arm64-v8a-release.apk` | arm64-v8a |
| `proxy-armeabi-v7a-release.apk` | armeabi-v7a |

Пакет `dev.wendercurent.tgws` · Android 5.0+ · Сборка 1254

versionCode: 1254

SHA-256 сертификата подписи

```
45696cd175178d3c16856b36621ddad9fd0e3a6c6b2b59435e2d4ea022811259
```

Контрольные суммы APK также доступны в файле `SHA256SUMS.txt`.

```
a97179472f04fe1d3c4531d6add57c3accfefe38ea0bb2a39b306ae76a6fc54a  proxy-arm64-v8a-release.apk
d4e9ff7cac3eee329b363f776a4830c71fc298466091badb9bdbed898a0c74e6  proxy-armeabi-v7a-release.apk
c695610c06de6ace82b82faecdfee80a09d23928fd427d6c2f1020603cb9aff4  proxy-universal-release.apk
```

[Изменения с 1.2.0](https://github.com/wendercurent/TGWS-Rust-Proxy/compare/v1.2.0...v1.3.0) · [Сообщить о проблеме](https://github.com/wendercurent/TGWS-Rust-Proxy/issues)
