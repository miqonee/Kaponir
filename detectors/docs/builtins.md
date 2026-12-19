# Что уже распознаёт Kaponir

Перед созданием правила проверьте, есть ли похожая логика. Ниже перечислены все 13 встроенных
проходов в порядке, в котором движок объединяет их результаты. Название открывает рабочий исходник.
Тест сверяет каталог с реальным списком [встроенных детекторов](../../crates/kaponir-recognizers/src/builtin.rs).
Рабочая сборка получает встроенные детекторы из исходников ядра.

| Детектор | Что ищет |
|---|---|
| [`secrets`](../../crates/kaponir-recognizers/src/secrets.rs) | Ключи провайдеров, JWT, PEM, пароли и строки с высокой энтропией |
| [`config-keys`](../../crates/kaponir-recognizers/src/kv.rs) | Значения чувствительных полей в конфигурации и параметрах команд |
| [`users`](../../crates/kaponir-recognizers/src/users.rs) | Учётные записи и логины в контексте |
| [`tabular`](../../crates/kaponir-recognizers/src/tabular.rs) | Таблицы CSV и TSV с учётом заголовков столбцов |
| [`network`](../../crates/kaponir-recognizers/src/network.rs) | IP, MAC и международные телефоны |
| [`web`](../../crates/kaponir-recognizers/src/web.rs) | URL, домены, поддомены и электронная почта |
| [`paths`](../../crates/kaponir-recognizers/src/paths.rs) | Пути, рабочие каталоги и имена пользователей в них |
| [`composite`](../../crates/kaponir-recognizers/src/composite.rs) | Составные имена узлов, подов и сервисов |
| [`kubernetes`](../../crates/kaponir-recognizers/src/kubernetes.rs) | Объекты Kubernetes, маршруты, задания, хранилища |
| [`infra`](../../crates/kaponir-recognizers/src/infra.rs) | Облачные ресурсы, развёртывания и инфраструктурные идентификаторы |
| [`business`](../../crates/kaponir-recognizers/src/business.rs) | Условия сделок и другие коммерческие данные в контексте |
| [`validators`](../../crates/kaponir-recognizers/src/validators.rs) | Номера карт и IBAN с проверкой контрольных сумм |
| [`names`](../../crates/kaponir-recognizers/src/names.rs) | Личные имена, инициалы и формы имён в тексте |

Также участвуют [региональный детектор России](../../crates/kaponir-region-ru/src/lib.rs),
[русская морфология](../../crates/kaponir-lang-ru/src/lib.rs) и
[явные пользовательские правила](../../crates/kaponir-recognizers/src/rules.rs).
Пакеты данных хранятся отдельно от программных детекторов.

| Где менять | Вклад |
|---|---|
| [Русский](../../packs/lang-ru/pack.toml) и [английский](../../packs/lang-en/pack.toml) | Имена, слова и языковые признаки |
| [Технический словарь](../../packs/domain-tech/pack.toml) и [веб](../../packs/domain-web/pack.toml) | Термины и известные публичные имена |
| [Секреты](../../packs/secrets/pack.toml) и [контрольные примеры](../../packs/secrets/tests/corpus.jsonl) | Данные для штатного распознавания секретов |
| [Пакет сообщества](../community-build/detector.toml) | Новая ограниченная маска для конкретного формата |

[К примерам на Rust](../README.md) · [Как предложить новый формат](authoring.md)
