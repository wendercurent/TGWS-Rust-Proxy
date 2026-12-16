# Участие в проекте / Contributing

Issues and pull requests in Russian or English are welcome. Описания ошибок и предложения можно писать на русском или английском.

## Сообщить об ошибке / Report a bug

Поищите похожий отчёт в Issues. Укажите версию TGWS Rust Proxy, версию Android, действия для воспроизведения и ожидаемый результат. Для сетевой проблемы укажите тип сети и настройки маршрута, если они влияют на результат. Прикладывайте только обезличенные журналы. [Открыть Issues](https://github.com/wendercurent/TGWS-Rust-Proxy/issues).

Search existing issues first. Include the app version, Android version, steps to reproduce, and expected and actual behavior. For connection issues, include the network type and relevant routing settings. Remove secrets and personal data from logs. Send security vulnerabilities through the private reporting channel. [Политика безопасности / Security policy](SECURITY.md).

## Предложить изменение / Submit a change

Для крупного изменения сначала откройте обсуждение в Issues. Создайте ветку от актуального публичного main. В PR опишите проблему, изменение, затронутые сценарии и фактические результаты проверок.

For substantial changes, open an issue before implementing them. Branch from the current public main. In your pull request, explain the problem, the scope of the change, and what you verified. Keep signing keys, device logs with personal data, and locally built APKs out of commits. [Кодекс поведения / Code of conduct](CODE_OF_CONDUCT.md).

## Сборка из исходников / Android build

Для сборки на Windows нужны JDK 17, Android SDK 35, NDK `27.2.12479018`, Rust и цели `aarch64-linux-android` и `armv7-linux-androideabi`. Укажите путь к SDK через `ANDROID_HOME` или `local.properties`.

```bat
build_so.bat
gradlew.bat :app:assembleArm64Debug
gradlew.bat :app:testArm64DebugUnitTest :app:lintArm64Debug
cargo test --locked -- --test-threads=1
```

Для локальной отладки экрана звонков добавьте к обеим командам Gradle флаг `-PtgwsCoreTest=true`. Эта конфигурация устанавливается отдельно и использует собственное хранилище. Для обычной установки скачайте [подписанный APK](https://github.com/wendercurent/TGWS-Rust-Proxy/releases/latest).

The commands above build the native libraries, assemble an ARM64 debug APK and run Android and Rust checks. Add the calls flag to both Gradle commands when working on the calls UI. Keep local credentials and signing files outside version control.

## Публикация APK

Для подписанной сборки с уже настроенным ключом запустите `build_apk.bat`. После сборки нативных библиотек можно отдельно выполнить `gradlew.bat -PtgwsProduction=true --no-configuration-cache :app:stageGithubRelease`. Gradle берёт версию из настроек релиза и складывает три файла в `app/release/<версия>/`.

Прикрепляйте к выпуску файлы `TGWS-<версия>-Universal.apk`, `TGWS-<версия>-ARM64.apk`, `TGWS-<версия>-ARM32.apk` и их контрольные суммы в `SHA256SUMS.txt`. Сверьте версию, код и сертификат каждого APK. В тексте выпуска укажите код отдельной строкой `versionCode: <число>`. В README оставляйте ссылку на `releases/latest`, а прямые ссылки на файлы конкретной версии размещайте в самом выпуске.
