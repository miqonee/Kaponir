# Как написать детектор на Rust

[К примерам](../README.md) · [Встроенные детекторы](builtins.md) · [Предложить идею](https://github.com/miqonee/Kaponir/issues/new?template=detector.yml) · [English](#english)

Достаточно Rust stable с Cargo. Все команды выполняются из корня репозитория. В качестве учебного названия возьмём `community-warehouse`.

## 1. Скопируйте шаблон

Создайте каталог `detectors/community/community-warehouse/`. Скопируйте три файла из шаблона и замените в них `community-example` на своё имя.

| Файл | Что изменить |
|---|---|
| [detector.rs](../template/detector.rs) | Разбор текста, категорию и условия совпадения |
| [tests.rs](../template/tests.rs) | Примеры приватных значений, открытые контрпримеры и пограничные случаи |
| [README.md](../template/README.md) | Назначение, ожидаемый результат и известные ограничения |

Для сборки в тестах добавьте две строки в [community/mod.rs](../community/mod.rs). В имени модуля замените дефисы на подчёркивания. Расположите объявления по имени модуля. При ручной регистрации порядок можно исправить командой `cargo fmt --all`.

```rust
#[path = "community-warehouse/detector.rs"]
mod community_warehouse;
```

Эти шаги можно выполнить и одной командой, если установлен Python 3. [Скрипт](../../scripts/new_detector.py) копирует шаблон и регистрирует тестовый модуль. Реализацию и данные для тестов подготовьте сами.

```sh
python3 scripts/new_detector.py community-warehouse
```

Выберите уникальное имя. После `community-` допускается от 1 до 48 символов. Первый символ — строчная латинская буква, дальше допустимы также цифры и дефисы.

## 2. Реализуйте Recognizer

[Интерфейс](../../crates/kaponir-core/src/recognizer.rs) общий для всех примеров. Метод `id()` возвращает постоянное имя детектора. В `analyze()` просмотрите `input.text` и добавьте в `out` по одному [Candidate](../../crates/kaponir-core/src/types.rs) на каждое приватное вхождение.

```rust
out.push(Candidate::new(
    value.start(),
    value.end(),
    KIND,
    kinds::category(KIND),
    self.id(),
    0.95,
));
```

- Диапазон `start..end` задаётся в байтах исходной строки UTF-8. Правая граница исключается. Обе границы должны совпадать с границами символов. При анализе подстроки прибавляйте её смещение.
- Выбирайте [стандартный тип](../../crates/kaponir-core/src/kinds.rs). Например, для кода клиента подходит `CLIENT`. Значение `0.95` в шаблоне задаёт начальную оценку кандидата. Точность распознавания измеряется отдельно.
- Добавляйте только свои совпадения. Сохраняйте уже собранные кандидаты. Пропуск публичного примера в этом детекторе сохраняет действие остальных правил. Разрешение конфликтов и подстановку токенов выполняет движок.
- Ограничивайте повторения в регулярных выражениях и компилируйте их один раз. При разборе таблиц проверяйте формат, заголовок и границы полей. Оставьте обработку локальной, без внешних запросов, записи исходного текста и журналирования значений.

## 3. Проверьте совпадения и восстановление

В [тестовой функции check](../support.rs) отмечайте приватные фрагменты как `[[значение]]`. Она уберёт метки перед запуском. Строка без меток должна пройти без замен.

```rust
check(Detector, Format::Auto, "CUSTOM", "Ящик [[DEMO-AB12]]");
check(Detector, Format::Auto, "CUSTOM", "prefix_DEMO-AB12");
```

Добавьте повтор, соседний открытый текст, кириллицу перед совпадением, пустой ввод и похожее значение другого формата. Для контекстного детектора используйте один и тот же код в двух разных полях. Для всех тестов используйте только вымышленные данные.

Сначала проверяются точные диапазоны, тип и авторство кандидатов. Если в строке есть открытый символ, `check` повторяет вызов с уже добавленным кандидатом на этом символе и проверяет его сохранность. Затем движок с одним этим детектором проверяет маскирование и восстановление каждого байта. Для нового модуля запустите весь набор, чтобы одновременно проверить шаблон и примеры.

```sh
cargo test --locked -p kaponir-recognizers --test community
cargo fmt --all -- --check
cargo clippy --locked -p kaponir-recognizers --test community -- -D warnings
```

## 4. Отправьте pull request

Включите в PR каталог со своим детектором и изменение `detectors/community/mod.rs`. Приложите результат проверок и опишите случаи, которые ещё требуют обсуждения. [Шаблон PR](../../.github/PULL_REQUEST_TEMPLATE/detector.md) поможет с описанием.

[Тестовая сборка](../../crates/kaponir-recognizers/tests/community.rs) запускает код вкладчиков как обычный Rust. Перед запуском чужого PR просмотрите исходники. В рабочую сборку этот модуль автоматически не попадает. Подключение к прокси и проверка совместимости со встроенными детекторами требуют отдельного ревью.

## English

Copy the [Rust template](../template/detector.rs), [tests](../template/tests.rs) and [README](../template/README.md) into `detectors/community/community-warehouse/`. Replace `community-example` with your ID and add the module declaration shown above to [community/mod.rs](../community/mod.rs). Alternatively, run `python3 scripts/new_detector.py community-warehouse` once to do this for you.

Implement `Recognizer` using UTF-8 byte offsets. Use `[[...]]` in the test cases to mark exactly what must be hidden. Include public controls, repeats and non-ASCII input. Run the Cargo checks above and submit the directory and test registration together. Use synthetic data only. Production integration is reviewed separately.
