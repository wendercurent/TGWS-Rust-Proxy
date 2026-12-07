# Участие в проекте / Contributing

Issues and pull requests in Russian or English are welcome. Описания ошибок и предложения можно писать на русском или английском.

## Сообщить об ошибке / Report a bug

Поищите похожий отчёт в Issues. Укажите версию TGWS Rust Proxy, версию Android, действия для воспроизведения и ожидаемый результат. Для сетевой проблемы укажите тип сети и настройки маршрута, если они влияют на результат. Прикладывайте только обезличенные журналы. [Открыть Issues](https://github.com/wendercurent/TGWS-Rust-Proxy/issues).

Search existing issues first. Include the app version, Android version, steps to reproduce, and expected and actual behavior. For connection issues, include the network type and relevant routing settings. Remove secrets and personal data from logs. Send security vulnerabilities through the private reporting channel. [Политика безопасности / Security policy](SECURITY.md).

## Предложить изменение / Submit a change

Для крупного изменения сначала откройте обсуждение в Issues. Создайте ветку от актуального публичного main. В PR опишите проблему, изменение, затронутые сценарии и фактические результаты проверок.

For substantial changes, open an issue before implementing them. Branch from the current public main. In your pull request, explain the problem, the scope of the change, and what you verified. See the README for the Android build setup. Run `cargo test --locked` for Rust changes and `gradlew.bat :app:testArm64DebugUnitTest` for applicable Android changes. Keep signing keys, device logs with personal data, and locally built APKs out of commits. [Сборка / Build setup](README.md#сборка-из-исходников) · [Кодекс поведения / Code of conduct](CODE_OF_CONDUCT.md).
