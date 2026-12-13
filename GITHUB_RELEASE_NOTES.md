**[Скачать TGWS 1.3.0 для Android · Universal APK](https://github.com/wendercurent/TGWS-Rust-Proxy/releases/download/v1.3.0/proxy-universal-release.apk)**

Теперь TGWS автоматически подбирает маршрут для чатов и медиа. Для звонков Telegram можно подключить личный профиль rstream или ExpressTURN.

**Обновляетесь с 1.2.0?** Установите APK поверх приложения, чтобы сохранить настройки. Все три APK подписаны тем же сертификатом, что и 1.2.0.

### Как начать

Нажмите на круг с самолётиком, дождитесь надписи «Прокси ждёт Telegram» и выберите **«Применить в Telegram»**. Подтвердите подключение в Telegram. Для переписки и загрузки файлов профиль звонков не нужен.

### Что нового

- **Автоматический выбор маршрута на Wi-Fi и в мобильной сети.** TGWS предпочитает проверенный TLS. При проблемах доступны WebSocket на порту 80 и обычный TCP без внешнего TLS. Шифрование MTProto сохраняется. В режиме «Только TLS» эти резервные варианты отключены.
- **Фото и видео.** TGWS учитывает задержки и обрывы передачи отдельно для разных серверов. Для совместимых медиа-соединений добавлена проверка ответа Telegram через HTTP/2.
- **Звонки на Android 8.0 и новее.** Можно сохранить несколько TURN-профилей, выбрать следующий и увидеть, какой работает сейчас. Экран звонков открывается в выбранной теме. [Настроить звонки пошагово](https://github.com/wendercurent/TGWS-Rust-Proxy/blob/main/docs/personal-calls.ru.md)
- **После перезагрузки.** По желанию основной прокси запускается после первой разблокировки, если это разрешено системой. Звонки включаются отдельно.
- **Обновления и диагностика.** В разделе «Информация» появилась новая карточка обновления. В режиме разработчика можно следить за подключением в журнале событий.

### Перед первым звонком

Нужны официальный Telegram и личный доступ к серверу TURN. Android запросит разрешение VPN и может заменить уже активное VPN-подключение. Маршрут ограничен одним клиентом Telegram и выбранными диапазонами IPv4. На TURN передаются подходящие UDP-пакеты. Служебный обмен тоже может расходовать квоту провайдера.

### Скачать APK

Для прокси нужен Android 5.0 или новее. Если сомневаетесь, какой файл выбрать, скачайте Universal.

[Universal · ARM64 и ARM32](https://github.com/wendercurent/TGWS-Rust-Proxy/releases/download/v1.3.0/proxy-universal-release.apk) · [ARM64](https://github.com/wendercurent/TGWS-Rust-Proxy/releases/download/v1.3.0/proxy-arm64-v8a-release.apk) · [ARM32](https://github.com/wendercurent/TGWS-Rust-Proxy/releases/download/v1.3.0/proxy-armeabi-v7a-release.apk) · [SHA-256](https://github.com/wendercurent/TGWS-Rust-Proxy/releases/download/v1.3.0/SHA256SUMS.txt)

<details>
<summary>Совместимость и ограничения</summary>

Проверено обновление с 1.2.0 на Android 13 ARM64. При подготовке версии разговор по Wi-Fi прошёл успешно. Для мобильной сети подтверждено подключение к серверу, двусторонний звук требует отдельной проверки. Доступность TLS и HTTP/2 зависит от сети. Внешний HTTP/2 для медиа подтвердить не удалось. На физических устройствах с ARM32 и со страницами памяти 16 КиБ версия отдельно не проверялась.

</details>

<details>
<summary>Подпись и контрольные суммы файлов</summary>

Пакет `dev.wendercurent.tgws` · TGWS Rust 1.3.0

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

</details>

### English

TGWS 1.3.0 adds automatic routing for Telegram messages and media, optional Telegram calls with personal TURN profiles, startup after reboot and live diagnostics. Automatic mode prefers verified TLS and may fall back to WS/80 or regular TCP without outer TLS. MTProto encryption remains enabled. Choose TLS-only mode to exclude those fallbacks. Install over 1.2.0 to keep your settings. [Download the universal APK](https://github.com/wendercurent/TGWS-Rust-Proxy/releases/download/v1.3.0/proxy-universal-release.apk)

[Изменения с 1.2.0](https://github.com/wendercurent/TGWS-Rust-Proxy/compare/v1.2.0...v1.3.0) · [Сообщить о проблеме](https://github.com/wendercurent/TGWS-Rust-Proxy/issues)
