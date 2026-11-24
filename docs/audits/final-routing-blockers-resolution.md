# Устранение трёх оставшихся релиз-блокеров

**Ветка:** `fix/proxy-stability`  
**Исходный HEAD:** `ebac554b2fe616ccfc57060b6db22e00eeb49767`  
**Кодовый HEAD, из которого собрана JNI:** `4a54daa929047aff99159ffffc94fb47b2ac8fb5`  
**Эталон `origin/main`:** `a6f66f46e4a59a10a0a2eea162c4289af612bd80`  
**Статус публичного релиза:** не готов. Стендовые блокеры закрыты. Живая проверка медиа пользователем не выполнялась.

`main` и `feat/calls` не изменялись. HTTP/2 остаётся выключенным по умолчанию.

## Коммиты

| SHA | Сообщение | Файлы |
| --- | --- | --- |
| `496baad` | `fix(routing): preserve cooldown across fair breaker eviction` | `src/routing.rs` |
| `58b336c` | `fix(dns): aggregate mixed resolver failures deterministically` | `src/cfproxy.rs` |
| `15b5c4e` | `fix(routing): isolate WS80 priority between main and media` | `src/routing.rs` |
| `1ea1f5c` | `fix(diag): report H2 media response only for verified resPQ` | `src/proxy.rs` |
| `4a54daa` | `chore(clippy): keep evicted breaker generation observable and simplify DNS order check` | `src/routing.rs`, `src/cfproxy.rs` |

Документация добавлена отдельным коммитом после сборки JNI.

## 1. Circuit breaker — LAB VERIFIED

**Воспроизведение до исправления.** Независимый стенд на `ebac554` заполнил 256 активных cooldown в восьми scope по 32 и допустил девятый scope, Worker DC5. Вытесненная запись имела `in_flight=0` и ещё действующий backoff. После удаления её `Health` повтор через 50 мс вернул `Dial` при остатке 3950 мс:

```text
scope_max=32 global=256 retry_at_ms=50 original_wait_remaining_ms=3950 victim_dial=Dial old_gen=4 new_gen=258 new_in_flight=1
```

**Причина.** `start_with_gen` удалял запись семейства, чтобы освободить слот новому scope. `open_until` жил только в этой записи. Отдельная таблица `Health` тоже ограничена 256 записями и не хранит семейный backoff. После обоих удалений ключ создавался заново как обычный `Dial`.

**Решение.** Активный cooldown вытесненной записи переносится в `cooldown_tombstones`. Новый независимый scope по-прежнему получает один слот. Пока `now < open_until`, повтор того же ключа возвращает `FamilyCooling` и не создаёт dial. После исходного дедлайна ключ возвращается как half-open `Probe` с новым generation. Поздний `finish` старого generation не меняет новый permit и не сокращает сохранённый дедлайн. Если таблица tombstone заполнена живыми сроками, новый admission получает `FamilyBudget`, а не право стереть чужой backoff.

**Лимиты.**

| Структура | Предел |
| --- | --- |
| `family` | 256 |
| Записи одного scope | 32 |
| `cooldown_tombstones` | 64 |
| `health` | 256 |

In-flight и half-open permit не вытесняются. Смена network epoch удаляет tombstone прошлого поколения.

**После исправления.** `audit_cooling_victim_can_dial_with_active_original_backoff`: Worker DC5 допущен, таблица остаётся 256, единственный tombstone хранит исходные 4000 мс, повтор на 50 мс даёт `FamilyCooling` при остатке 3950 мс, повторное обращение не сдвигает дедлайн, после дедлайна попытка — `Probe`, старый generation не снимает новый `in_flight`. Дополнительно проверены заполнение 64 tombstone с отказом сверх лимита и конкурентный admission 16 потоков. **PASS.**

## 2. DNS aggregation — LAB VERIFIED

**Воспроизведение до исправления.** На `ebac554` три DoH endpoint отвечали NXDOMAIN, четвёртый позже отвечал SERVFAIL. Агрегатор сохранял последнюю ошибку. Для нескольких отсутствующих имён это открывало глобальный gate:

```text
AUDIT DNS mixed NXDOMAIN outage_open=true
```

**Причина.** `resolve_doh_classified` записывал каждую ошибку поверх предыдущей. Итог зависел от порядка завершения, а не от состава ответов. `ServFail` попадал в счётчик общего отказа, хотя остальные resolver уже сообщили отсутствие имени.

**Политика.** `DnsErrorKind::aggregate` смотрит на множество завершённых ошибок:

- любой пригодный адрес завершает гонку, остальные задачи отменяются;
- только NXDOMAIN остаётся NXDOMAIN;
- только SERVFAIL, timeout, ошибка resolver или HTTP/TLS остаётся инфраструктурной ошибкой и может открыть общий gate;
- NXDOMAIN вместе с SERVFAIL, timeout или иной инфраструктурной ошибкой даёт `Conflicting`;
- NXDOMAIN вместе с отсутствием публичного адреса тоже даёт `Conflicting`;
- `Conflicting`, NXDOMAIN и `NoPublicIp` отрицательно кэшируются для конкретного hostname и не открывают глобальный gate;
- настоящий общий отказ по-прежнему требует инфраструктурные ошибки минимум на двух разных host и порог `DNS_OUTAGE_THRESHOLD`;
- ColdHost probe, epoch fencing, Busy до вызова resolver и четыре рабочих DoH URL сохранены. Проверка TLS не ослаблялась.

**Порядок ответов.** Все перестановки одинакового набора дают один класс. В том числе четыре NXDOMAIN, четыре SERVFAIL, NXDOMAIN+SERVFAIL в обоих порядках и Timeout+NXDOMAIN. **PASS.**

**Измеренное восстановление.** `dns_outage_recovers_on_the_real_clock_without_restart` использует `Instant::now` и `thread::sleep`, не виртуальные часы. После подтверждённого отказа двух host gate и отрицательный кэш держали имя, затем тот же процесс без рестарта получил half-open probe и закэшировал `149.154.167.220`. Измеренное время от начала отказа до повторного допуска: **4030 мс**. Это больше начального gate 3 с, потому что backoff конкретного hostname после двух отказов составляет 4 с. 128 записей `Conflicting` по 12 именам не открыли gate, а холодный некэшированный host остался доступен.

## 3. WS/80 main и media — LAB VERIFIED

**Воспроизведение до исправления.** Свежесть `last_protocol_response_at` уже не обновлялась от HTTP 101. Отдельная сортировка CF сравнивала base domain и числовой DC без роли main/media. Свежий main DC2 WS/80 поднимал plaintext выше TLS внутри группы media DC2:

```text
main_fresh_first_secure=false
media_scope_proof=false
media_cf_first_secure=false
```

**Причина.** В цикле сортировки совпадение считалось по epoch, числовому DC, test-флагу и base domain. `is_media` и точный host не входили в ключ. Поэтому доказательство main применялось к media-кандидату того же домена.

**Решение.** Сортировка CF сравнивает полный контекст: epoch, `DcKey` (включая main/media/test), точный host и `secure`. Plaintext без собственного свежего `ProtocolResponse` не ставится выше TLS только потому, что TLS уже помечен degraded. Точный свежий WS/80 при включённом Wi-Fi opt-in по-прежнему поднимается в своём scope. HTTP 101 не обновляет доказательство. Cellular promotion при деградировавшем DirectWss оставлен в прежней ветке и не переносится на Wi-Fi. DirectWss и HTTP/2 не переводятся на plaintext.

**Итоговый порядок.** При свежем main DC2 и неподтверждённом media DC2 полный порядок media начинается с DirectWss, а первая CF-запись media — secure TLS. Обратное доказательство media не меняет независимый main endpoint. Другой media DC, другой host, другой epoch и test DC не наследуют приоритет. При выключенном Wi-Fi opt-in DirectWss остаётся первым. **PASS.**

## 4. Диагностика H2

В per-media записи H2 поле `has_mtproto_response` / `resp` больше не вычисляется как `packets_received > 0`. Оно истинно только для проверенного незашифрованного resPQ. Полученное opaque-тело остаётся видимым через `bytes_down`. Data plane HTTP/2 не менялся. H2 по-прежнему выключен по умолчанию.

## 5. Прежние регрессии — PASS

Полный `cargo test --locked -- --test-threads=1`: **124 passed, 0 failed, 11 ignored**, exit 0, 24.91 с. В этом прогоне прошли TCP half-close 21/21, изоляция Worker, оба предела breaker, native stop через Kotlin-набор, неблокирующий NetworkCallback, stale epoch WS pool, checkout budget, terminal `-404`, полный resPQ, строгая фоновая TLS-проба, DNS stale epoch, 128 последовательных и 128 параллельных H2 POST, изоляция H2 429, классификация H2-ответов и проверка TLS-сертификата.

Kotlin `:app:testArm64DebugUnitTest --rerun-tasks`: **BUILD SUCCESSFUL**. Gradle Test Executor запустился, прямой JUnit fallback не потребовался. XML-результат: **28 passed, 0 failed** (11 из них — `NativeStopCoordinatorTest`).

Clippy `--message-format=json`: **41 warning**. Два предупреждения, появившиеся в новом коде, сняты. Массовый `rustfmt` не применялся: `cargo fmt --all --check` по-прежнему показывает **442** группы diff, включая прежнее расхождение. `git diff --check` для новых коммитов не показал trailing whitespace.

## 6. Сборка

`build_so.bat --arm64-only` собрал библиотеку из `4a54daa` за 53.69 с. Штатный copy внутри bat не нашёл файл, потому что `CARGO_TARGET_DIR` указывает на sandbox cache, а не на локальный `target`. Актуальный файл скопирован явно из этого каталога до упаковки APK.

| Артефакт | SHA-256 | Размер |
| --- | --- | --- |
| Свежая и staged `libtgwsproxy.so` | `C8B2123CC7150BB39C9B5DB12B3826584B6D86B2A0713DEA4F9EA5D7607E90B7` | 2 562 520 |
| `lib/arm64-v8a/libtgwsproxy.so` внутри APK | `C8B2123CC7150BB39C9B5DB12B3826584B6D86B2A0713DEA4F9EA5D7607E90B7` | 2 562 520 |
| `app-arm64-debug.apk` | `261E4E15F200DE08F561EA2993DF788890A87720AEA9D43FC408B1BCA8424628` | 20 877 051 |

## 7. TECNO

| Проверка | Статус |
| --- | --- |
| ADB видит `<device-serial>` | PASS |
| Установка только `com.amurcanov.tgwsproxy.rustdev` | PASS |
| Production `dev.wendercurent.tgws` остался отдельным пакетом | PASS |
| Загрузка свежих медиа пользователем на этой сборке | NOT TESTED |
| Причина зависания конкретного файла | NOT TESTED |

Живые действия в Telegram, смена сети и очистка кэша не выполнялись.

## 8. Оставшиеся ограничения

- Публичный релиз не объявляется: три стендовых блокера закрыты, но новая сборка не проходила пользовательскую загрузку медиа.
- `build_so.bat` по-прежнему ищет `.so` в локальном `target`, если Cargo пишет в другой каталог.
- `cargo fmt --all --check` остаётся красным из-за прежнего форматирования. Новые файлы целиком не переформатировались.
- Общий DNS gate измерен на локальном состоянии с реальными часами. Повтор полного UDP/HTTP/WS стенда Sol на 128 клиентах этой сессией не дублировался.
- Медиа data plane и набор транспортов не менялись.

## 9. Задание для GPT-6.2 Sol

Проверить на коде `4a54daa` и APK `261E4E15...`:

1. Повторить `audit_cooling_victim_can_dial_with_active_original_backoff`: Worker DC5 допускается, жертва не получает `Dial` при остатке около 3950 мс, после исходного дедлайна это `Probe`, таблицы не превышают 256, 32 и 64.
2. Повторить смешанный NXDOMAIN плюс поздний SERVFAIL для нескольких отсутствующих имён. Глобальный `outage_open` должен остаться false. Тот же набор в обратном порядке должен дать тот же класс.
3. Повторить main DC2 со свежим WS/80 и media DC2 без собственного доказательства. Первая CF-запись media должна остаться secure. DirectWss остаётся выше этой группы. HTTP 101 по-прежнему не освежает 901-секундное доказательство.
4. Не считать поле `resp` у H2-сессии доказательством MTProto, если не было verified resPQ.
5. Полевую загрузку одного и того же свежего файла на Wi-Fi A, Wi-Fi C и LTE выполнять только с участием пользователя, без очистки данных Telegram и без замены production-пакета.
