# Kaponir Community

**English · [Русский](README.ru.md)** · Rust · [Apache-2.0](LICENSE)

Kaponir is a local privacy proxy for AI agents and chat apps. It replaces detected passwords,
personal data and internal names with tokens before a request leaves your machine. When the
model returns a known token, Kaponir restores the original value from an encrypted local vault.

**Try it without a provider key or a model download.** The web console and CLI use the same
rules as the proxy. Check the replacements on representative samples before sending real data.

[Quick start](#quick-start) · [First run](#first-run) · [Local models](#local-models) ·
[Features](#what-kaponir-does) · [Web UI](#web-ui) · [Limitations](#limitations) · [Docs](#documentation)

![A password is masked before a request and restored locally when the model returns its token](docs/images/kaponir-flow-en.svg)

## Quick start

### Install Community with Docker

On Linux or WSL2 with Docker Compose 2.20+, run these commands from a clone of this repository.

```sh
docker compose up -d
docker compose exec kaponir cat /data/compose-api-token
```

Open [the console](http://127.0.0.1:8787/ui/) and enter the token printed by the second command.
If you set `KAPONIR_API_TOKEN`, use that token and skip the second command.

Compose starts the published proxy and OCR worker, plus an update agent with access to the
Docker socket. To try changes on `main` before they ship, [build the CLI](#try-the-cli-from-source)
or [build the source checkout with Compose](#6-build-the-source-checkout-with-docker-compose).

### First run

1. Choose **Overview → Start setup**. The example shows `password: Cedar-47!Plum` becoming
   `password: ANON_SECRET_1` with the default rules. Select **Show restored text** to see the original.
   This check runs in memory without contacting a model or saving the example to the vault.
2. Choose **Manually in the lab** to test text, or **Through the API proxy** to connect an app. Both choices
   keep **Findings** and **LLM settings** in the sidebar. **Dataset** starts disabled.
3. Optionally enter internal domains or project names. Review the proposed personal rules before
   saving. Leave both fields blank to continue without changing any rules.

<details>
<summary>See the setup wizard</summary>

![Kaponir showing the original, masked and restored example and the two setup choices](docs/images/first-run-en.png)

Reopen it from **Rules → Rule setup wizard**. [Console guide](docs/CONTROL_PANEL.md#необязательная-адаптация)

</details>

### Install without a checkout

On Linux, or in a WSL2 Linux terminal on Windows, start Docker with Compose v2 and run this once. The host needs Python 3.8+ and systemd or a running cron service.

```bash
curl -fsSL https://raw.githubusercontent.com/miqonee/Kaponir/main/install.py | python3 -
```

Open the printed address and sign in with the provided token. The signed release includes the proxy and OCR worker.

Already running official digest-pinned images? Run the same command from the directory containing the active Compose file. It connects that project and preserves its data, port and credentials. A locally built demo gets a separate clean installation.

### Updates and deployments

Click the installed version in the sidebar to check for a release. When a compatible release
is available, click **Update to vX.Y.Z**. Schedule or disable checks in
**Administration → Community updates**. [Update guide](docs/UPDATE.md)

Behind a reverse proxy, set `KAPONIR_PUBLIC_URL=https://kaponir.example.com` to show that origin in CLI startup links and client examples. This does not change the listener, authentication, TLS, or worker connections. Use a host with an optional port, without a path or credentials.

### Try the CLI from source

You need a stable Rust toolchain with Cargo. No external model or provider account is needed
for the first mask → restore check. Linux x64 is the primary verified platform.

### 1. Build and initialize

```bash
cargo build --locked --release -p kaponir-cli
export PATH="$PWD/target/release:$PATH"
kaponir init --corp-domain mycompany.ru
```

This creates the local configuration, keys, encrypted vault, and rule files in
`~/.config/kaponir`. Back up `vault.key`: without it, saved mappings cannot be restored.

New installations start with the Dataset module off. Enable it in **Administration → Dataset module**.
Automatic collection requires a separate opt-in each time you re-enable the module. [Dataset guide](docs/DISCOVERY.md#датасет)

### 2. Mask and restore the actual result

```bash
masked=$(printf '%s\n' 'password: Cedar-47!Plum' | kaponir mask)
printf 'Masked:   %s\n' "$masked"
printf 'Restored: %s\n' "$masked" | kaponir restore
```

Expected result: the first line contains an `ANON_...` token instead of the password; the
second restores `password: Cedar-47!Plum`. Use the actual output rather than a hardcoded token:
numbers depend on the current vault.

### 3. Open the Web UI

```bash
kaponir ui --no-open
# Open http://127.0.0.1:8787/ui/
```

The same UI is available after `kaponir serve`. `kaponir ui` without `--no-open` also tries to
open a browser. Add a connection under **Proxy settings → API providers** and verify the route
with synthetic data.

For file processing, `--dry-run`, and proxy client setup, see the [CLI reference](docs/COMMANDS.md).

### Kaponir Connect for agents and browser chats

Send **`kpn install connect`** in a chat through Community. Reply with an app name
or number. The [setup wizard](docs/CONNECT.md#мастер-подключения-в-чате) walks you
through setup and can check local app settings when explicitly enabled.

Open **Kaponir Connect** in the Community sidebar (`/ui/#kaponir-connect`).
Use **Copy command** at the top. If your chat is not connected to Kaponir yet,
choose an app manually below the command.

For Chrome, send **`kpn install connect in Chrome`**. In the wizard click
**Prepare for Chrome** and select where to keep the extension. Connect downloads,
verifies and extracts the package. At `chrome://extensions`, enable Developer
mode, click **Load unpacked** and select the prepared folder. The panel also
offers ZIP files for manual installation in Chrome and Firefox.
On older builds, get the same files from [Connect 0.5.0](https://github.com/miqonee/Kaponir/releases/tag/connect-v0.5.0).
You confirm installation and site permissions in the browser. Direct
connections need no CLI. Your chosen Kaponir server receives the original text
for masking. Provider login stays in the client.

Select **Codex** to download the CLI archive. With Node.js 22.13+
and Community running locally, run these commands from your downloads folder.
Enter the Kaponir token at the hidden prompt.

```sh
npm install -g ./kaponir-connect-0.5.0.tgz
kpn setup --server http://127.0.0.1:8787 --client codex
kpn check
```

In **My connections**, paste the output of `kpn status --json` to review your
configuration for this page session. [Optional local controls](docs/CONNECT.md#мои-подключения)
let you check the connection and add integrations for detected CLI apps.

The pilot includes Claude Code, Codex CLI, Copilot CLI, Antigravity CLI, OpenCode,
DeepSeek Harness, MCP, ACP and desktop extensions for Chromium and Firefox.
Native Codex and Antigravity hooks block sensitive input. Use ACP for automatic
prompt replacement. OpenCode and dsh need no plugin for traffic already going
through Kaponir. [Installation, scope and limits](docs/CONNECT.md) ·
[Tests](connect/test/README.md)

### Proxy for an existing client

```bash
kaponir serve

# Example for an Anthropic client:
ANTHROPIC_BASE_URL=http://127.0.0.1:8787 claude

# Example for an OpenAI-compatible client:
OPENAI_BASE_URL=http://127.0.0.1:8787/v1 my-script
```

When a connection is saved, Kaponir injects the provider key. Without a matching profile, it uses
direct upstream mode with the client's credentials. Do not send real requests until you have
verified the address, route, and rules with synthetic data.

## Local models

Built-in detectors handle the first masking pass. For background discovery and review,
open **LLM settings**. New installations default to **Qwen3.5-2B**.
Start the [worker](docs/WORKER.md#1-минимальный-cli), then select **Download to server**
or run `kaponir models download qwen3.5-2b` on the worker host to fetch the weights.

| Model | Quantization | Private occurrences masked | Public occurrences affected | Model call time |
|---|---|---:|---:|---:|
| Qwen3.5-2B | Q4_K_M | 173/193 | 3/87 | 7.08 min |
| Qwen3.5-4B | Q4_K_M | 173/193 | 6/87 | 9.77 min |
| Gemma 4 E2B-it | Q4_K_M | 132/193 | 2/87 | 11.55 min |
| Gemma 4 E4B-it | Q4_K_M | 137/193 | 0/87 | 17.44 min |

These [discovery results on three synthetic documents](docs/experiments/model-search-final.csv)
include the total time spent calling each model across the run.
[Set up background analysis](docs/LEARNING.md#фоновый-поиск-кандидатов-во-время-работы)
and check your own samples in **Findings**.

Run `kaponir models list` to see the [built-in catalog](docs/WORKER.md#встроенные-модели).
Updates preserve existing assignments and model files.
You can also [import a custom GGUF](docs/WORKER.md#своя-модель-по-ссылке-hugging-face).

## What Kaponir does

| Workflow | What you can use today |
|---|---|
| **Mask text and files** | Secrets, infrastructure identifiers, personal data, and custom values; text, JSON, YAML, TOML, ENV, and INI; CLI pipelines, preview, and explanations. |
| **Restore original values** | Stable tokens, DNS-compatible forms, HMAC pseudonyms, and IP surrogates; encrypted mappings; text, escaped JSON, and streaming restoration. An irreversible mode is also available. |
| **Set your own policy** | Exact values, regex, Composite DSL templates, MASK/KEEP, per-kind strategies, and Personal/Team/Global scopes with enforced global rules. Language/domain packs and custom dictionaries extend detection. |
| **Connect an AI agent** | OpenAI Chat Completions, Anthropic Messages, and [stateless Responses](docs/RESPONSES_API.md) for text and client function tools; JSON and SSE. |
| **Protect attachments** | Mask sensitive areas of inline PNG, JPEG, WebP, and PDF files before forwarding them. Download or inspect the processed copy. |
| **Manage provider connections** | Up to 64 connections with encrypted keys, custom compatible endpoints, model pools, session affinity, and opt-in HTTP 429 retry. |
| **Build rules from documents** | Search text, images, PDFs, and saved sessions with fast detectors or optional model-based discovery. Review findings and turn confirmed decisions into rules. |
| **Operate and integrate** | English/Russian Web UI, sidecar REST, Docker Compose, settings transfer, sanitized events, JSON metrics, and Prometheus. |

Optional **S1** scores already detected uncertain candidates using a local model or HTTP service.
It complements rules; it does not find entities missed by detectors. [How S1 works](docs/S1.md).

<a id="screenshots"></a>

## Web UI

**Overview** shows request volume, errors, and masking latency. Select an hour or day on the chart
to see sessions in that interval. Select the **Errors** card to filter for failed requests.
Choose English or Russian and a light or dark theme from the sidebar.

- In **Sessions**, model replies and tool calls appear under the user message that started them.
  Expand a tool call to see its arguments and result. The **Request log** shows what was sent on each
  call, along with the masking decisions. OpenCode subagents link to their parent session when
  Kaponir can verify the relationship.
- In **Findings**, search by value or context and filter by **AI advice → No / All / Yes**.
  Open a finding to see its occurrences, make a manual decision, or accept or decline a proposal.
  Use **Batch actions** to review selected rows or the entire filtered list with a model.
- **Lab** brings together **Test text** for previewing replacements and **Find values** for
  searching text, files, or saved proxy sessions.
- The **Jobs** menu shows live stages, progress, and queued work. In **LLM settings**, choose models for
  discovery and categorization, check local files and runtime readiness, and manage the analysis
  service. Choosing a model applies its measured preset when one is available.
  [Background analysis](docs/LEARNING.md)
- **Dataset** is an optional module for collecting examples from findings, reviewing labels,
  and exporting checked examples as JSONL. Findings, rules, and decision history remain available
  in installations with the module disabled. [Dataset workflow](docs/DISCOVERY.md#датасет)

The dashboard screenshots show one day of synthetic traffic.

![Dashboard in dark mode](docs/images/console-dashboard-dark-en.png)

<details>
<summary>Findings and light mode</summary>

![Findings with the AI advice filter and an open decision card](docs/images/console-findings-dark-en.png)

![Dashboard in light mode](docs/images/console-dashboard-light-en.png)

</details>

[Control panel guide](docs/CONTROL_PANEL.md) · [Worker guide](docs/WORKER.md)

## Protect images and PDFs

With protection enabled, the proxy checks base64 PNG, JPEG, WebP, and PDF attachments in
OpenAI Chat Completions and Anthropic Messages requests. RapidOCR reads images and scans, and
PDFium also reads the visible text layer and its character coordinates. Kaponir masks matched
regions and rebuilds PDFs from the processed page images. A request can contain up to 15 PDF
pages in total.

Under **LLM settings → OCR and images**, install RapidOCR and enable attachment protection.
You can also install RapidOCR on the proxy host with `kaponir ocr setup`. The Docker images
include the OCR dependencies and both recognition profiles. Select **Russian + English** for
Cyrillic and mixed-language content, then use **Test an image or PDF** to preview and download
the processed file.

The **URL mask** setting controls whether to cover the entire URL or only the matched portion
when its boundaries are reliable. For a proxied request, **Request log → Images** shows what
the provider received. If processing fails, the proxy stops the request before forwarding it.
[Attachment setup, supported inputs, and limits](docs/IMAGE_PROTECTION.md)

<a id="kaponir-and-microsoft-presidio"></a>

## Kaponir and Presidio

Both projects have extensible detection and anonymization components. Kaponir combines a
**modular Rust engine with built-in integration across the AI-agent request/response cycle**:
custom detection and policy, encrypted mappings, session handling, and streaming restoration.
Presidio provides Python detection and anonymization components, configurable NLP engines,
additional data-processing modules, and gateway integrations.

| Capability | Kaponir | Presidio |
|---|---|---|
| **Core components** | Separate Rust crates for the engine/policy, recognizers, packs, vault, S1, and proxy; shared engine behavior across CLI, Web UI, and REST. | Separate analyzer/anonymizer packages, recognizer and operator extension interfaces, and additional image/structured-data modules. |
| **Custom detection** | Recognizers, exact values, regex, Composite DSL templates, language/domain packs, and dictionaries. | Predefined/custom recognizers, regex, context, checksums, NLP/NER engines, and external models. |
| **Policy and exceptions** | MASK/KEEP, Personal/Team/Global priority, enforced global rules, and per-kind strategies. | Entity selection, score thresholds, allow-lists, recognizer configuration, and per-entity operators; application-level policy is assembled by the integrator. |
| **Replacement strategies** | Numbered tokens, HMAC pseudonyms, DNS forms, IP surrogates, and irreversible HMAC mode. | Replace, redact, mask, hash, encrypt, and custom operators. The operator sets are not identical. |
| **Reversible processing** | Encrypted local vault, stable mappings, session memory, and restoration built into CLI/API/proxy. | Encrypt/decrypt operators and mapping-based pseudonymization examples; persistence and session lifecycle depend on the integration. |
| **LLM requests and responses** | Built-in Chat Completions, Anthropic Messages and stateless Responses proxy; SSE restoration for supported fields. | Documented gateway integrations, including LiteLLM; protocol handling, streaming, and restoration depend on the chosen integration. |
| **Gateway integration and routing** | Sidecar REST with per-session streaming restoration, up to 64 provider connections, model pools, session affinity, and opt-in HTTP 429 retry. | Analyzer/anonymizer HTTP services; provider routing, keys, and session handling are supplied by the gateway or application integration. |
| **Files and structured data** | CLI pipelines, configuration formats, and REST; discovery over text and extracted document content. | Python/REST, batch processing, and a dedicated structured/semi-structured data package. |
| **Images and PDF** | The proxy masks pixels in supported inline images and rebuilds PDFs from masked pages. The document worker extracts text for finding and reviewing sensitive values. | Image-redactor uses OCR and detection to redact image pixels. |
| **Review and adaptation** | Web laboratory, decision review, saved suggestions → confirmed rules; optional S1 scoring and local training on confirmed decisions. | Analyzer decision explanations and configurable recognizers/models; a review and rule-approval workflow can be built around the APIs. |
| **Running the workflow** | CLI + bilingual Web UI + proxy in one Rust binary; optional Python worker and Compose; provider pools and metrics. | Python packages, HTTP services, Docker/Kubernetes deployment examples, and ecosystem integrations. |

**Kaponir's strength for AI-agent workflows is the combination of extensible components and
built-in protocol, session, and restoration support.** You can customize detection and policy,
connect an existing agent, or integrate through REST and CLI while using the same engine and vault.
Provider routing and document-to-rule discovery are part of that system as well.

Presidio is a strong fit for Python/NLP pipelines, its anonymization operator model,
dedicated structured-data processing, and image-pixel redaction. The table distinguishes
built-in capabilities from integration-dependent ones; it does not rank detection quality.
Neither project guarantees complete detection on arbitrary data.

Sources: Presidio [analyzer](https://presidio.dataprivacystack.org/analyzer/),
[anonymizer](https://presidio.dataprivacystack.org/anonymizer/),
[structured data](https://presidio.dataprivacystack.org/structured/),
[image redactor](https://presidio.dataprivacystack.org/image-redactor/), and
[integration examples](https://presidio.dataprivacystack.org/samples/).
This compares documented capabilities, not measured accuracy or speed.
Presidio, originally developed at Microsoft, is now a
[community-owned project](https://presidio.dataprivacystack.org/project_transition/) under Data Privacy Stack.

## Use cases

### 1. Share a configuration with a chat safely

Use the CLI or the **Laboratory** in the Web UI. The laboratory shows candidates, decisions, and
reasons; its preview does not save vault or journal entries. The save button records mappings
for later restoration.

### 2. Connect an AI agent without manually processing every message

Start `kaponir serve`, configure a provider, and point the SDK or agent to the Kaponir address.
The proxy processes supported text fields, while session memory masks values again when they
reappear in conversation history. Tool schemas and signed `thinking` blocks are not modified.

Use `kpn unmask North Wind` on the first line to share a name for one question. Use
`kpn mask -s North Wind; Blue Finch` to hide both names for the session. Write the question on
the next line. [Chat masking commands](docs/COMMANDS.md#команды-маскирования-в-чате)

Add an instruction to the agent's system prompt under
**Proxy settings → Access and configuration → Agent system prompt**.
For Helm configurations, send `values.yaml` or `helm template` output to let the proxy check the
contents before forwarding. [Proxy settings guide](docs/CONTROL_PANEL.md#системный-промпт-агента)

### 3. Create rules from corporate documents

```bash
kaponir discover contract.txt invoice.yaml --json
kaponir discover contract.txt --remember
kaponir discover --saved --json
kaponir discover --saved --select SUGGESTION_ID --scope team
kaponir discover --saved --reject OTHER_SUGGESTION_ID
```

A normal preview is local: it does not call S1, save the collection, or change rules. `--select`
creates only the selected exact MASK rules. `--reject` saves a negative training label but does
not create a KEEP rule or change current masking.

### 4. Analyze a directory, scans, or PDF files

```bash
kaponir worker --input-root /absolute/path/to/documents run .
kaponir discover --saved --json
```

The native worker requires Python 3.12+. Run `kaponir worker serve` alongside `kaponir serve`
for a persistent queue. The worker extracts text and saves findings for review.

In **Lab → Find values**, select **Text and files** or **Proxy sessions**. Use fast detectors for
a local search or configure a model in **LLM settings → Discovery**. The search also accepts
TXT, Markdown, JSON, and JSONL session exports. Use `@sessions` to select retained sessions
from the worker. [Worker setup and discovery modes](docs/WORKER.md)

### 5. Integrate processing into a custom gateway

```bash
curl -s http://127.0.0.1:8787/api/v1/anonymize \
  -H 'content-type: application/json' \
  -d '{"text":"password: Cedar-47!Plum","session":"example-session"}'

curl -s http://127.0.0.1:8787/api/v1/deanonymize \
  -H 'content-type: application/json' \
  -d '{"text":"password: ANON_SECRET_1","session":"example-session"}'
```

For streaming, use `/api/v1/deanonymize/stream` with `session` and `stream` identifiers, a `chunk`
fragment, the `done` flag, and optional `json_escape`. See the [architecture](docs/DESIGN.md#9-прокси-для-агентов-этап-2-kaponir-proxy-kaponir-serve)
for the contract and boundaries.

### 6. Build the source checkout with Docker Compose

```bash
cp deploy/compose.env.example .env
# Set two different long tokens and the source directory in .env.
mkdir -p documents

docker compose -f compose.source.yaml up -d --build kaponir                 # proxy only
docker compose -f compose.source.yaml up -d --build                         # proxy + worker management service
```

Open **LLM settings → OCR and images** to test the bundled RapidOCR on the two-key example.
Compose stores the vault, keys, queue, and models in volumes; the document directory is mounted
read-only. Do not use `docker compose down -v` for a routine update: it deletes data and keys.
See [worker and Compose](docs/WORKER.md#3-docker-compose) for details.

## Rules, packs, and discover

### Three rule scopes

- **Personal** — the workspace owner's private values.
- **Team** — rules shared by a team.
- **Global** — global policy; `enforced = true` cannot be overridden by a lower-priority scope.

Scopes organize rule priority and distribution. Exact values, regex, Composite DSL templates,
MASK/KEEP, types, categories, and strategies are supported. In **Rules**, open the Team, Personal,
or Global group to manage rules and domains. Audit and export cover all groups. Saving rule
changes rebuilds the engine and clears affected masking caches without a restart.
When a CLI command changes the rules while `serve` is running, the proxy refreshes
them before the next masking or review request. If the refresh fails, the proxy
returns HTTP 503 `rule_refresh_failed`. Correct the file and retry the request.

```bash
kaponir rule add --value 'Example Client' --kind CLIENT
kaponir rule add --keep --value ingress-nginx
kaponir rule add --scope global --enforced --value 'Internal Project' --kind PROJ
kaponir rule list
kaponir rule check
```

Uncertain decisions can be converted into rules:

```bash
kaponir review --group
kaponir review mask 3 4 --kind SVC --scope team
kaponir review keep --shape 'x-x'
kaponir review template '{env:prod|stage}-{SVC}-{hash}'
```

### Filename exceptions

In **Rules → Rule packs → Exceptions → File extensions**, the master switch is off
by default. Select formats under the pack details; the selection survives switching
the pack off. The fast detector applies the exception to the last component of a filesystem
path. Background discovery also recognizes standalone filenames such as `widget.js`. If that filename
is the only evidence for `widget`, discovery skips the finding. A separate occurrence in file contents
or a directory name is still checked. Explicit rules remain in effect and existing findings are retained.

### Community detectors

[Suggest a detector on GitHub](https://github.com/miqonee/Kaponir/issues/new?template=detector.yml) with a synthetic example and expected output. No code is required.

[Explore three Rust examples](detectors/README.md) or [write a recognizer](detectors/docs/authoring.md#english) and test it with `cargo test --locked -p kaponir-recognizers --test community`.
Contributions run in tests until reviewed for integration. Simple [TOML rule packs](detectors/docs/toml.md) are opt-in through `pack_dirs`.

### Language and domain packs

The built-in packs are `lang-en`, `lang-ru`, `domain-tech`, `domain-web`, and `region-ru`. They add
dictionaries, validators, and language rules; the core contains no Russian or regional logic.
A custom data pack is a directory containing `pack.toml` and `words.txt`, loaded via `pack_dirs`.

```bash
kaponir pack list
kaponir pack test ./packs/lang-en
```

`pack test` checks a pack's detectors against its labeled corpus without S1. It is not a quality
measurement on an independent production corpus.

## S1: optional candidate scoring

S1 scores **already detected uncertain candidates**. Choose deterministic processing (`none`,
the default), a local `ngram` model, or an HTTP service. Confirmed labels can train the local
model; explicit rules and hard masks are not reevaluated. Start in shadow mode.

L0 sends features without the source string; L1 includes the value; L2 adds limited context.
L1/L2 disclose data to the selected service even in shadow mode. Credentials are restricted
to L0; new SECRET candidates from discover are not sent to S1. [Configuration and limits](docs/S1.md).

## Data and security

- Local data lives in `KAPONIR_HOME`, then `$XDG_CONFIG_HOME/kaponir`, otherwise `~/.config/kaponir`.
- Vault values and provider keys use ChaCha20-Poly1305 encryption and blind indexes.
  Exact values in `rules/*.toml` are plain text.
- Back up the vault **and `vault.key`**: restoration requires both. Settings export is not a vault backup.
- `--irreversible` does not save mappings. A shared `token.key` can make HMAC pseudonyms consistent across a team.
- The server binds to loopback by default. Non-local binding requires an API token; external access also needs TLS and network controls.

[Trust model and backups](docs/SECURITY.md) · [Settings transfer](docs/SETTINGS_TRANSFER.md)

## Limitations

Understand these boundaries before using Kaponir with real data:

- **Detection completeness is not guaranteed.** A secret unknown to the detectors can remain exposed; S1 does not search for it.
- **Uncertain does not always mean secret.** Extra masks are possible; review them through rules and review.
- **Reversibility requires the vault and keys.** Regular `--strategy hmac` restores through the vault;
  `--irreversible` does not save new mappings. Losing the vault or its key prevents restoration.
- **Responses is a limited, stateless subset.** Send full text and client-function history. No provider-side continuation, stored/background responses, reasoning-item replay, built-in tools or attachments. This is not full Codex compatibility. See [the Responses contract](docs/RESPONSES_API.md).
- **Not every model will preserve meaning.** Substitutions change the text visible to the model; exact restoration is possible only for tokens returned without distortion.
- **Traffic inspection is bounded.** The latest 200 inspectors and persistent counters are separate from the learning history.
- **Helm checks before forwarding.** Pasted YAML, tool output and inline `.yaml` or `.yml` attachments go through local masking. For a packaged chart (`.tgz`, `.tar.gz`) or a YAML reference without accessible contents, the gateway returns HTTP 422. Send `values.yaml` or the output of `helm template`.
- **Grouping requests into turns.** Replaying the same history stays in the same turn. Clients sending identical questions without history can send a fresh `X-Kaponir-Turn` per user message and reuse it with `X-Kaponir-Session` on all related calls.
- **Model confidence is not measured accuracy.** Background learning can auto-apply verified findings above the configured threshold; review its journal and use rollback.
- **Team/Global are not RBAC.** Separate user roles and a shared multi-server vault are not implemented.
- **The server trusts the workspace owner.** Kaponir does not protect data from a host administrator who controls the process, memory, keys, and vault.
- **Synthetic regressions are not a production evaluation.** Saved corpora verify known scenarios, not universal completeness and accuracy.

## Architecture

```text
CLI ───────────────┐
Web UI ────────────┤
OpenAI/Anthropic ──┼──→ Engine ─→ Recognizers + Packs + Rules ─→ masked text
Sidecar REST ──────┤       │                    │
Worker → Discover ─┘       ├─→ optional S1      │
                           └─→ Vault ←──────────┘
                                  │
                                  └─→ response restoration
```

[Crates, contracts, and design decisions](docs/DESIGN.md).

## Verification and development

```bash
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
python3 -m unittest discover -s scripts -p 'test_*.py'
node --check crates/kaponir-proxy/assets/app.js
node --check crates/kaponir-proxy/assets/panel.js
node --check crates/kaponir-proxy/assets/charts.js
node --check crates/kaponir-proxy/assets/i18n.js
python3 scripts/check_docs.py
```

The regression test uses 64 synthetic documents, 1,344 labeled values, and 8,808 occurrences;
it checks public terms and byte-for-byte restoration. It preserves known behavior but is not an
independent quality evaluation on arbitrary data. See [OPERATIONS.md](docs/OPERATIONS.md) for the
methodology, benchmark, CI, and release verification, and [CONTRIBUTING.md](CONTRIBUTING.md) for
development guidelines.

## Documentation

The [documentation index](docs/README.md) groups Community guides by task.

- [CLI reference](docs/COMMANDS.md) — commands, flags, formats, and examples.
- [Control panel](docs/CONTROL_PANEL.md) — UI, providers, pools, and events.
- [Image and PDF protection](docs/IMAGE_PROTECTION.md) — RapidOCR setup, PDF handling, and inspection of processed attachments.
- [Document editing](document-engine/README.md) — configure and test Auto, Tools and Native in **LLM settings → Document processing**. Guide in Russian.
- [Discover](docs/DISCOVERY.md) — suggestions, collection, confirmations, and API.
- [Worker](docs/WORKER.md) — queue, OCR, PDF, and Docker Compose.
- [S1](docs/S1.md) — L0/L1/L2 disclosure, shadow/active modes, HTTP, and training.
- [Security](docs/SECURITY.md) — trust model, keys, networking, and backups.
- [Operations](docs/OPERATIONS.md) — quality, metrics, benchmark, CI, and release.
- [Settings transfer](docs/SETTINGS_TRANSFER.md) — shared JSON for CLI and Web.
- [Architecture](docs/DESIGN.md) — internal contracts and decisions.
- [Community updates](docs/UPDATE.md) — release checks, upgrades and publishing a stable tag.

[Research and historical reports](docs/README.md#исследования-и-история) include methods, original data, and earlier comparisons.
The detailed guides are in Russian. See also the [Russian project overview](README.ru.md).

## License

[Apache-2.0](LICENSE). The project is named **Kaponir**; the `ANON` token prefix and historical
cryptographic labels are retained for compatibility.
