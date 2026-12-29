# Справочник команд CLI

[Главная](../README.ru.md) · [Карта документации](README.md) ·
[Discover](DISCOVERY.md) · [Worker](WORKER.md) · [S1](S1.md)

Все команды выполняет один бинарник `kaponir`. Полный синтаксис установленной версии доступен через
`kaponir --help` и `kaponir <команда> --help`.

## Адрес в стартовых подсказках

За reverse proxy (например, в Coolify) укажите внешнюю базу, например
`KAPONIR_PUBLIC_URL=https://kaponir.example.com`. При запуске `kaponir serve`
подставит её в подсказки для Claude Code, OpenAI SDK (`/v1`) и Web UI (`/ui/`).
Допускается HTTP или HTTPS, имя хоста или IP и необязательный порт; путь, параметры,
фрагмент и учётные данные не допускаются. Без переменной подсказки используют адрес
прослушивания; для `0.0.0.0` и `[::]` отображается соответствующий loopback.

Некорректное значение игнорируется с предупреждением, запуск не прерывается.
Это только отображаемый адрес: слушатель по-прежнему настраивается через `--listen`,
а TLS, домен и доступ снаружи настраиваются отдельно. Адреса провайдеров и внутренних
проверок доступности не меняются.

## Общие параметры и пространство

```bash
kaponir --home /path/to/space <команда>
KAPONIR_HOME=/path/to/space kaponir <команда>
```

Без `--home` и `KAPONIR_HOME` используется `$XDG_CONFIG_HOME/kaponir` или `~/.config/kaponir`.
Глобальный `--home` ставится до подкоманды.

```bash
kaponir init
kaponir init --corp-domain mycompany.ru --corp-domain example.internal
kaponir init --wizard --language ru
kaponir init --without-dataset
kaponir init --learn contract.txt
kaponir stats
```

`init` создаёт конфиг, ключи и правила; повторный запуск не должен менять существующие ключи.
Мастер необязателен. `--learn` запускает локальный предпросмотр discover; с `--select ID` сохраняются
только выбранные предложения.

На новой установке модуль «Датасет» выключен. В админке переключатель находится в разделе «Администрирование». Те же настройки доступны через CLI.

```bash
kaponir dataset status
kaponir dataset enable
kaponir dataset capture on
kaponir dataset capture off
kaponir dataset disable
```

Изменения сразу видны CLI, прокси и воркеру. Команда `init --without-dataset` также выключает модуль. Выключение сохраняет примеры и сбрасывает согласие на автосбор. После включения согласие можно дать снова.

Если изменить `[serve].dataset_enabled` в файле конфигурации, значение применяется при следующем запуске прокси. При обычном перезапуске сохраняется выбор из админки или CLI. Явно заданная переменная `KAPONIR_DATASET_ENABLED=true|false` фиксирует значение при запуске и имеет приоритет над файлом. Для Compose переменную задают в `.env`. Импорт настроек сохраняет выбор принимающей установки.

## Маскирование и восстановление

```bash
kaponir mask [FILE] [OPTIONS]
kaponir restore [FILE] [OPTIONS]
```

Без `FILE` команды читают stdin. `-o, --output FILE` записывает результат в файл.

### `mask`

| Параметр | Назначение |
|---|---|
| `--format auto\|text\|yaml\|json\|toml\|env\|ini` | Явный формат; без него он определяется по расширению, для stdin используется авто. |
| `--scope personal\|team\|global` | Контур новых записей; по умолчанию `personal`. |
| `--strategy variable\|hmac\|surrogate` | Стратегия для кандидатов вместо стратегии политики. |
| `--irreversible` | HMAC без записи в vault; восстановление невозможно. |
| `--no-journal` | Не сохранять спорные решения в журнал. |
| `--dry-run` | Предпросмотр без сохранения новых соответствий в vault. |
| `--explain` | Таблица кандидатов, вероятностей и причин в stderr. |
| `--json` | Один JSON с текстом, заменами и объяснениями. |
| `-r, --report` | Краткая сводка в stderr. |

Примеры:

```bash
cat deployment.yaml | kaponir mask --format yaml -r > safe.yaml
kaponir mask deployment.yaml --dry-run --explain
kaponir mask document.txt --json > mask-report.json
kaponir mask events.log --strategy hmac --irreversible > pseudonymous.log
```

Не используйте результат `--dry-run` или `--irreversible` для последующего обычного восстановления.

### `restore`

| Параметр | Назначение |
|---|---|
| `--json-escape` | Экранировать восстановленные значения для вставки внутрь JSON-строки. |
| `--strict` | Код выхода 2 при неизвестных токенах или токенах без прав. |
| `-r, --report` | Краткая сводка в stderr. |

```bash
kaponir restore safe.yaml --output restored.yaml
cat answer.json | kaponir restore --json-escape --strict
```

Восстановление понимает обычные и DNS-формы, варианты регистра и Markdown-экранирование токенов.
Оно не восстанавливает значения, для которых нет записи или прав доступа.

## Разбор спорных решений

```bash
kaponir review [--status open|masked|kept|dismissed|all] [--limit 50] [--group] [--json]
kaponir review mask IDS... [--kind KIND] [--scope SCOPE]
kaponir review keep IDS... [--scope SCOPE]
kaponir review mask --shape SHAPE [--kind KIND] [--scope SCOPE]
kaponir review keep --shape SHAPE [--scope SCOPE]
kaponir review template '{env:prod|stage}-{SVC}-{hash}' [--scope SCOPE]
kaponir review dismiss IDS...
kaponir review dismiss --shape SHAPE
```

`--group` объединяет записи по типу и форме значения. `mask` и `keep` создают правила.
`dismiss` закрывает запись без нового правила. Шаблон закрывает подходящие записи и задаёт Composite DSL.

CLI, API журнала и Web UI проверяют уже действующие правила. Например, если после появления
записи оператор добавил ручную маску, попытка выбрать `keep` вернёт `rule_action_conflict`.
Запись останется открытой, а ручная маска сохранится. Для полного адреса с типом `EMAIL`
все три способа используют сопоставление email без учёта регистра.

Новые правила, созданные командами `review mask`, `review keep` и через API журнала,
можно отменить в Web UI. Откат отключает правило, если оно совпадает с сохранённой копией.
Для домена откат проверяет, что запись добавила этот домен. Чужой домен останется на месте.
Для старых записей без сохранённого подтверждения принадлежности автоматический откат недоступен.

Повтор `mask` или `keep` по ID закрытой записи не добавляет дубликат, если в указанном
контуре осталось подходящее активное правило с тем же типом. При несовпадении действия,
типа или контура CLI сообщает о конфликте, а `POST /api/v1/journal/decide` возвращает
HTTP 409. Проверьте текущее правило перед изменением решения. После отката в интерфейсе
открытую запись можно снова обработать через CLI или API журнала.

```bash
kaponir journal purge             # по journal_ttl_days из конфига
kaponir journal purge --days 7    # также очищает старые сессии
```

Журнал содержит исходные значения. Очистка необратима и не заменяет защищённый backup.

## Правила и пакеты

```bash
kaponir rule add [--scope personal|team|global] [--kind KIND] \
  (--value VALUE | --template TEMPLATE | --regex REGEX) \
  [--keep] [--case-sensitive] [--enforced] \
  [--strategy variable|hmac|surrogate] [--category CATEGORY] [--note TEXT]

kaponir rule add --email --value ADDRESS_OR_DOMAIN [--scope SCOPE] [--enforced]
kaponir rule domain DOMAIN... [--scope SCOPE]
kaponir rule list [--scope SCOPE]
kaponir rule check
```

`--enforced` доступен только для Global. Точное значение, template и regex взаимоисключающи.
Категории: `credential`, `network`, `infra`, `identity`, `financial`, `contact`, `custom`.
Тип `KIND` определяет форму токена и отличается от категории политики.

```bash
kaponir rule add --value 'Северный Вектор' --kind PROJ --category custom
kaponir rule add --keep --value ingress-nginx --kind SVC
kaponir rule add --scope global --enforced --value 'Internal Project' --kind PROJ
kaponir rule domain example.internal --scope team
```

Для почты используйте `kaponir rule add --email --value '@example.net'` или
`kaponir rule add --email --value 'alerts@example.org'`. В файле правил этому
соответствуют `kind = "EMAIL"`, `match_type = "email"` и `value`. Домен сравнивается
без учёта регистра, имя ящика — с учётом. Для каждого поддомена нужно отдельное
правило. Ранее записанные правила без `match_type` сохраняют прежнее поведение.

В команде `rule domain` указанный домен маскируется целиком, включая зону. Например, для правила `example.internal`
адрес `git.example.internal` принимает вид `anon-sub-1.anon-dom-1`.
Сохранённые правила типа `DOM` доступны во вкладке «Правила доменов» своей группы.

Файлы `rules/{personal,team,global}.toml` могут содержать конфиденциальные значения открытым текстом.
После ручного редактирования выполните `rule check`; работающий сервер перезагружает правила при
изменениях через UI, а не обещает отслеживать любые внешние правки файлов.

```bash
kaponir pack list
kaponir pack test ./packs/lang-en
kaponir pack test ./packs/lang-en --corpus /path/to/corpus.jsonl
```

По умолчанию `pack test` читает `tests/corpus.jsonl` внутри каталога пакета.

## Discover

```bash
kaponir discover FILES... [--s1] [--remember] [--json]
kaponir discover --documents-json documents.json [--s1] [--remember] [--json]
kaponir discover --saved [--json]
kaponir discover FILES... --select ID [--select ID...] [--scope SCOPE]
kaponir discover --saved --select ID [--scope SCOPE]
kaponir discover --saved --reject ID [--reject ID...]
```

- Без флагов — локальный предпросмотр без записи и S1.
- `--s1` — явная оценка подходящих примеров по текущему уровню раскрытия.
- `--remember` — объединение предложений с зашифрованной подборкой.
- `--saved` — чтение подборки без исходных документов.
- `--select` — точные MASK-правила только для указанных стабильных ID.
- `--reject` — отрицательные метки для обучения, без KEEP-правил.
- `--scope` — контур принимаемых правил, по умолчанию Personal.

`--saved`, `--documents-json` и список файлов — разные источники и не комбинируются. Повторный ID,
неизвестный ID или смешанное решение по одному предложению отклоняются. Полные лимиты и API —
в [DISCOVERY.md](DISCOVERY.md).

## S1

```bash
kaponir s1 train
kaponir s1 status
kaponir s1 rollback
```

`train` создаёт локальную `ngram` из подтверждённых меток; требуется минимум три разных положительных
и три отрицательных значения. Он не обучает HTTP/SystemOne и не включает провайдер автоматически.
`rollback` меняет местами текущую и предыдущую локальные модели. Настройка раскрытия и shadow/active —
в [S1.md](S1.md).

## Сервер и Web UI

```bash
kaponir serve [--listen ADDRESS] \
  [--anthropic-upstream URL] [--openai-upstream URL] [--no-system-hint]

kaponir ui [те же параметры serve] [--no-open]
```

По умолчанию адрес — `127.0.0.1:8787`, UI — `http://127.0.0.1:8787/ui/`. Настройки `[serve]`
из конфига применяются, если флаги их не переопределяют. `--no-system-hint` отключает добавление
подсказки о плейсхолдерах в system prompt.

Основные маршруты:

| Маршрут | Назначение |
|---|---|
| `POST /v1/messages`, `POST /v1/messages/count_tokens` | Anthropic Messages. |
| `POST /v1/chat/completions` | OpenAI Chat Completions. |
| `POST /v1/responses`, `POST /p/{id}/v1/responses` | [Нативный stateless Responses](RESPONSES_API.md): текст, клиентские функции, JSON/SSE. |
| `GET /v1/models` | Объединённый каталог моделей. |
| `POST /api/v1/anonymize` | Sidecar-маскирование. |
| `POST /api/v1/deanonymize` | Восстановление текста. |
| `POST /api/v1/deanonymize/stream` | Потоковое восстановление по `session` и `stream`. |
| `GET /api/v1/metrics` | Технические метрики и обезличенный трафик. |
| `GET /metrics` | Prometheus. |
| `GET /ui/` | Встроенная панель. |

При `api_token` REST и метрики используют `Authorization: Bearer`, прокси — `x-kaponir-token`.
Явный `X-Kaponir-Session` связывает историю и распределение подключений; без него сессия выводится
из первого сообщения разговора. Для Responses используется первое пользовательское сообщение,
и нужно передавать всю историю, а не ID предыдущего ответа.

### Команды маскирования в чате

Напишите команду первой строкой своего сообщения, а сам вопрос — со второй строки. Kaponir
обрабатывает её в шлюзе OpenAI Chat Completions, Anthropic Messages и для поддерживаемых
текстовых сообщений Responses. В переписке исходный
запрос содержит команду, а в представлении «Отправлено поставщику» виден фактический текст.

```text
кпн скрой -с Северка; Белый медведь
Сравни названия «Северка» и «Белый медведь».
```

Оба названия будут замаскированы во всей текущей сессии. Чтобы модель могла поработать
со звучанием одного названия, откройте его на один вопрос.

```text
кпн открой Северка
Придумай название бренда, созвучное со словом Северка.
```

Модель увидит «Северка». «Белый медведь» останется скрытым. На следующем вопросе
«Северка» снова попадёт под сессионную маску.

| Запись | Действие |
| --- | --- |
| `кпн скрой Северка; Белый медведь` | Скрыть оба значения в этом вопросе, включая связанные вызовы инструментов. |
| `кпн открой Северка` | Разрешить передачу точного названия выбранному подключению на один вопрос. |
| `кпн открой -с Северка` | Применять разрешение до конца сессии. Следующая команда `кпн скрой -с Северка` вернёт маску для следующих вопросов. |
| `kpn mask -s North Wind` и `kpn unmask North Wind` | Английские формы тех же команд. |

**Как перечислять значения.** Разделитель — точка с запятой. Пробелы внутри фразы сохраняются.
Указывайте значение как в тексте, с тем же регистром и окончанием. «Северка» совпадёт в кавычках
или рядом с точкой, а «СеверкаПро» — отдельное слово. Кавычки нужны для названия со своим
разделителем, например `кпн скрой "Код; Альфа"; Северка`. Кавычку внутри такого названия удвойте.
`кпн` и `kpn` равноправны. `раскрой` — синоним `открой`. Флаг сессии принимает
`-с` (кириллица), `-c` и `-s` (латиница) и относится ко всему списку.

**Как шлюз определяет срок.** Сообщения инструментов, документы и текст ниже первой строки
обрабатываются как данные. Чтобы обсудить команду с моделью, приведите её после вопроса или в блоке
кода. Первое слово `кпн` или `kpn` в первой строке зарезервировано. При опечатке в действии или флаге
шлюз вернёт ошибку до отправки. Первое значение с начальным дефисом заключите в кавычки.
Старая команда из повторно присланной истории удаляется перед отправкой.
Для клиентов с полным диалогом шлюз связывает вызовы по истории сообщений. Клиентам, которые
присылают только новые сообщения, следует сохранять `X-Kaponir-Session` для чата и
`X-Kaponir-Turn` для вызовов одного вопроса. Локальный vault хранит решения зашифрованными
и восстанавливает их после перезапуска.

**Границы разрешения.** Обязательные корпоративные правила, учётные данные и жёсткие локальные
детекторы сохраняют приоритет. Если открываемое название встречается в поле пароля того же запроса,
шлюз скроет и его копию в обычном тексте. Изображения обрабатываются собственной политикой OCR. Разрешение
привязано к чату, входным учётным данным и подключению поставщика. Если запрос с открытым значением
получил HTTP 429, шлюз возвращает этот статус клиенту. Для другого подключения выдайте разрешение
новым вопросом. Фоновый анализ вопроса получает явно перечисленные значения в скрытом виде.
Ранее переданный поставщику текст остаётся у него в соответствии с его условиями хранения.

## OCR

```bash
kaponir ocr setup
kaponir --home /srv/kaponir ocr setup --python python3.13
```

`ocr setup` устанавливает и проверяет RapidOCR и зависимости worker в отдельном окружении. Прокси и управляемый локальный worker выбирают его при следующем OCR-запросе с тем же каталогом данных. Та же установка доступна из Web UI. Образы Compose включают зависимости автоматически. [Настройка защиты изображений](IMAGE_PROTECTION.md)

## Worker

Разовый обход без запущенного прокси:

```bash
kaponir worker --input-root /absolute/path/to/documents run .
kaponir worker --input-root /absolute/path/to/documents run contracts/file.pdf
```

Для постоянной очереди запустите обработку из панели или выполните `kaponir worker serve`
в отдельном терминале. Управляйте очередью со второй вкладки терминала.

```bash
kaponir models list
kaponir models status
kaponir models download qwen3.5-2b
kaponir worker submit contracts
kaponir worker submit sessions/export.json
kaponir worker submit scans --s1
kaponir worker submit contracts --mode qwen --model qwen3.5-2b --s1
kaponir worker status
kaponir worker pause JOB_ID
kaponir worker resume JOB_ID
kaponir worker cancel JOB_ID
```

`--mode local` (по умолчанию) использует локальный поиск и OCR для сканов.
`--mode qwen` включает поиск кандидатов выбранной локальной моделью Qwen или Gemma.
Идентификаторы для `--model` перечислены в [каталоге](WORKER.md#встроенные-модели).
S1 оценивает предложения, правила подтверждает пользователь.

CLI управления обращается к настроенному worker; `run` выполняет обработку сам и требует свободной
очереди. Путь для `run`/`submit` относителен к `input_root`. Модель и Python-зависимости, токены,
лимиты и удалённый запуск подробно описаны в [WORKER.md](WORKER.md).

## Перенос настроек

```bash
kaponir config export --output settings.json
kaponir config export --include-secrets --output settings-with-keys.json
kaponir config import settings.json
```

CLI создаёт новый файл экспорта с правами `0600` и не перезаписывает существующий.
`--include-secrets` включает секреты в **незашифрованный** JSON. После импорта перезапустите сервер.
Это не резервная копия vault; см. [SETTINGS_TRANSFER.md](SETTINGS_TRANSFER.md) и
[SECURITY.md](SECURITY.md#экспорт-настроек--не-backup).
