# Детекторы Kaponir

**[Предложить детектор без кода](https://github.com/miqonee/Kaponir/issues/new?template=detector.yml)** · [Написать на Rust](docs/authoring.md) · [Что уже умеет Kaponir](docs/builtins.md) · [English](#english)

Какая часть строки должна остаться приватной? В примере ниже номер заявки совпал с публичным номером версии. [Детектор полей](examples/context/detector.rs) смотрит, где именно встретился код.

```diff
- ticket=REQ-4821 version=REQ-4821
+ ticket=[СКРЫТО] version=REQ-4821
```

Здесь `[СКРЫТО]` обозначает ожидаемое место замены. При маскировании Kaponir подставляет обратимый токен.

## Три примера на Rust

| Когда подходит | Как работает пример | Разобрать |
|---|---|---|
| [По формату](examples/simple/README.md) | Находит номер партии `LOT-13579` целиком. У более длинного `LOT-135790` другой формат. | [Код](examples/simple/detector.rs) · [Тесты](examples/simple/tests.rs) |
| [По контексту](examples/context/README.md) | В паре `ticket=REQ-4821` выбирает значение. Поле `version` сохраняет. | [Код](examples/context/detector.rs) · [Тесты](examples/context/tests.rs) |
| [По структуре](examples/structured/README.md) | Находит столбец `client_ref` по заголовку TSV, даже если столбцы поменяли местами. | [Код](examples/structured/detector.rs) · [Тесты](examples/structured/tests.rs) |

Проверьте все примеры и [готовый шаблон](template/README.md) из корня репозитория.

```sh
cargo test --locked -p kaponir-recognizers --test community
```

Каждый пример запускается отдельно с настоящим движком Kaponir и хранилищем в памяти. Тест проверяет границы замены, сохранение открытого текста и побайтное восстановление. Ключ провайдера и модель не нужны.

## Как поучаствовать

- **Есть пример.** В [форме GitHub](https://github.com/miqonee/Kaponir/issues/new?template=detector.yml) покажите исходный текст, желаемый результат и похожее значение, которое должно остаться видимым.
- **Есть решение на Rust.** Возьмите [шаблон](template/detector.rs), добавьте [тесты](template/tests.rs) и опишите границы применения. [Инструкция по отправке PR](docs/authoring.md) показывает все шаги.
- **Достаточно одного шаблона поиска.** Есть и [вариант с TOML](docs/toml.md), который подключается через `pack_dirs`.

> [!IMPORTANT]
> Заявки и код открыты. Придумайте данные с нуля. Исключите настоящие ключи, персональные данные, рабочие логи и внутренние адреса.

Примеры на Rust и предложения из `community/` собираются только в интеграционных тестах. Подключение детектора к прокси проходит отдельное ревью. [Встроенные детекторы](docs/builtins.md) остаются в ядре.

## English

[Suggest a detector](https://github.com/miqonee/Kaponir/issues/new?template=detector.yml) with synthetic input, expected output and a public counterexample. No code is required. To contribute Rust, start with the [template](template/README.md), follow the [Rust guide](docs/authoring.md#english) and run the Cargo command above. The examples use the same `Recognizer` trait as Kaponir and run only in tests.
