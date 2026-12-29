//! Сборка движка из конфига: каталог `KAPONIR_HOME`, ключи, пакеты, правила контуров.

use anyhow::{Context, Result, anyhow, bail};
use kaponir_core::rules::{Rule, RuleFile, ScopedRules};
use kaponir_core::{
    Category, Engine, Format, Pack, Policy, Scope, Strategy, Thresholds, UncertainAction,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const DEFAULT_PACKS: &[&str] = &[
    "lang-en",
    "lang-ru",
    "domain-tech",
    "domain-web",
    "region-ru",
];

mod domain_rules;
pub mod ocr;
mod rule_edits;
mod rule_files;
mod rule_packs;
pub mod s1;
pub mod settings;
pub mod worker;

const S1_TOKEN_SETTING: &str = "s1:http-token";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Владелец записей Personal.
    pub owner: String,
    pub token_prefix: String,
    /// Встроенные пакеты по id.
    pub packs: Vec<String>,
    /// Каталоги пакетов-данных.
    pub pack_dirs: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disabled_pack_dirs: Vec<PathBuf>,
    /// TTL журнала спорных решений (он содержит секреты).
    pub journal_ttl_days: u32,
    pub policy: PolicyConfig,
    pub s1: kaponir_s1::Settings,
    /// `kaponir serve`: прокси и sidecar REST.
    pub serve: kaponir_proxy::ProxyConfig,
    pub worker: worker::Settings,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            owner: std::env::var("USER").unwrap_or_else(|_| "local".into()),
            token_prefix: "ANON".into(),
            packs: DEFAULT_PACKS.iter().map(|s| (*s).to_string()).collect(),
            pack_dirs: Vec::new(),
            disabled_pack_dirs: Vec::new(),
            journal_ttl_days: 30,
            policy: PolicyConfig::default(),
            s1: kaponir_s1::Settings::default(),
            serve: kaponir_proxy::ProxyConfig::default(),
            worker: worker::Settings::default(),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PolicyConfig {
    pub uncertain: Option<UncertainAction>,
    pub default_strategy: Option<Strategy>,
    /// KIND → стратегия.
    pub strategies: HashMap<String, Strategy>,
    /// Категория (`credential`, `infra`…) → пороги.
    pub thresholds: HashMap<String, Thresholds>,
}

impl PolicyConfig {
    pub fn to_policy(&self) -> Result<Policy> {
        let mut p = Policy::default();
        if let Some(u) = self.uncertain {
            p.uncertain = u;
        }
        if let Some(s) = self.default_strategy {
            p.default_strategy = s;
        }
        for (k, s) in &self.strategies {
            p.strategies.insert(k.to_ascii_uppercase(), *s);
        }
        for (c, t) in &self.thresholds {
            let cat: Category = serde_json::from_value(serde_json::Value::String(c.to_lowercase()))
                .map_err(|_| anyhow!("unknown category `{c}` in [policy.thresholds]"))?;
            if !(0.0..=1.0).contains(&t.keep) || !(0.0..=1.0).contains(&t.mask) || t.keep > t.mask {
                bail!("thresholds for `{c}`: need 0 ≤ keep ≤ mask ≤ 1");
            }
            p.thresholds.insert(cat, *t);
        }
        Ok(p)
    }
}

/// Каталог данных: `KAPONIR_HOME`, иначе `$XDG_CONFIG_HOME/kaponir`, иначе `~/.config/kaponir`.
pub fn home_dir() -> Result<PathBuf> {
    if let Some(h) = std::env::var_os("KAPONIR_HOME") {
        return Ok(PathBuf::from(h));
    }
    if let Some(x) = std::env::var_os("XDG_CONFIG_HOME") {
        return Ok(PathBuf::from(x).join("kaponir"));
    }
    let home =
        std::env::var_os("HOME").ok_or_else(|| anyhow!("neither KAPONIR_HOME nor HOME is set"))?;
    Ok(PathBuf::from(home).join(".config").join("kaponir"))
}

pub struct Home {
    pub dir: PathBuf,
}

/// Читает один явно настроенный источник. Ошибка внешнего секрета должна остановить запуск.
pub fn external_vault_key() -> Result<Option<[u8; 32]>> {
    match (
        std::env::var_os("KAPONIR_VAULT_KEY"),
        std::env::var_os("KAPONIR_VAULT_KEY_FILE"),
    ) {
        (Some(_), Some(_)) => bail!("set only one of KAPONIR_VAULT_KEY and KAPONIR_VAULT_KEY_FILE"),
        (Some(value), None) => {
            let hex = value.to_str().context("KAPONIR_VAULT_KEY must be hex")?;
            Ok(Some(
                kaponir_vault::key_from_hex(hex).context("KAPONIR_VAULT_KEY")?,
            ))
        }
        (None, Some(path)) => {
            let hex =
                std::fs::read_to_string(path).context("cannot read KAPONIR_VAULT_KEY_FILE")?;
            Ok(Some(
                kaponir_vault::key_from_hex(&hex).context("KAPONIR_VAULT_KEY_FILE")?,
            ))
        }
        (None, None) => Ok(None),
    }
}

impl Home {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub fn config_path(&self) -> PathBuf {
        self.dir.join("config.toml")
    }

    pub fn initialize_dataset(
        &self,
        vault: &kaponir_vault::SqliteVault,
        startup: bool,
    ) -> Result<()> {
        let deployment = std::env::var("KAPONIR_DATASET_ENABLED")
            .ok()
            .filter(|s| !s.is_empty())
            .map(|s| s.parse::<bool>())
            .transpose()
            .context("KAPONIR_DATASET_ENABLED must be true or false")?;
        kaponir_proxy::dataset::initialize(vault, self.configured_dataset()?, deployment, startup)
    }

    fn configured_dataset(&self) -> Result<bool> {
        // Older configurations without the key inherited the old default of true.
        let config = match std::fs::read_to_string(self.config_path()) {
            Ok(text) => text
                .parse::<toml_edit::DocumentMut>()
                .map_err(|_| anyhow!("invalid config.toml"))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(false);
            }
            Err(e) => return Err(e.into()),
        };
        Ok(config
            .get("serve")
            .and_then(|s| s.get("dataset_enabled"))
            .map(|v| v.as_bool().context("serve.dataset_enabled must be boolean"))
            .transpose()?
            .unwrap_or(true))
    }

    pub fn set_dataset_enabled(&self, enabled: bool) -> Result<()> {
        let vault = kaponir_vault::SqliteVault::open(&self.vault_path(), &self.master_key()?)?;
        self.initialize_dataset(&vault, false)?;
        kaponir_proxy::dataset::set_enabled(&vault, enabled)?;
        Ok(())
    }

    pub fn key_path(&self) -> PathBuf {
        self.dir.join("vault.key")
    }

    pub fn token_key_path(&self) -> PathBuf {
        self.dir.join("token.key")
    }

    pub fn vault_path(&self) -> PathBuf {
        self.dir.join("vault.db")
    }

    pub fn s1_dir(&self) -> PathBuf {
        self.dir.join("s1")
    }

    /// Единая сборка для CLI, прокси и перезагрузки правил из UI.
    pub fn build_engine(&self, cfg: &Config) -> Result<Engine> {
        self.build_engine_with_rules(cfg, &self.load_rules()?)
    }

    fn build_engine_with_rules(&self, cfg: &Config, rules: &[ScopedRules]) -> Result<Engine> {
        let master = self.master_key()?;
        let mut s1 = cfg.s1.clone();
        if let Ok(vault) = kaponir_vault::SqliteVault::open(&self.vault_path(), &master)
            && let Some(bytes) = vault.private_setting(S1_TOKEN_SETTING)?
        {
            s1.http.token = Some(String::from_utf8(bytes).context("S1 token is not UTF-8")?);
        }
        let revision =
            kaponir_proxy::RuleSet::combined_revision(rules.iter().map(|s| (s.scope, &s.file)))?;
        let engine = build_engine(
            cfg,
            load_packs(cfg)?,
            rules,
            self.token_key(&master)?,
            kaponir_s1::build(&s1, &self.s1_dir(), rules)?,
        )?;
        Ok(engine.with_rule_revision(revision))
    }

    pub fn rules_path(&self, scope: Scope) -> PathBuf {
        self.dir.join("rules").join(format!("{scope}.toml"))
    }

    pub fn load_config(&self) -> Result<Config> {
        let p = self.config_path();
        match std::fs::read_to_string(&p) {
            Ok(s) => toml::from_str(&s).with_context(|| format!("{}", p.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(e).with_context(|| format!("{}", p.display())),
        }
    }

    /// Внешний ключ или локальный ключ, созданный при инициализации.
    pub fn master_key(&self) -> Result<[u8; 32]> {
        if let Some(key) = external_vault_key()? {
            return Ok(key);
        }
        let p = self.key_path();
        let s = std::fs::read_to_string(&p).with_context(|| {
            format!("cannot read {} — supply the original vault key for an existing vault, or run `kaponir init` for a new one", p.display())
        })?;
        kaponir_vault::key_from_hex(&s).with_context(|| format!("{}", p.display()))
    }

    /// Ключ HMAC-токенов и суррогатов: `KAPONIR_TOKEN_KEY`, файл `token.key` (общий для команды)
    /// или производный от мастер-ключа.
    pub fn token_key(&self, master: &[u8; 32]) -> Result<[u8; 32]> {
        if let Ok(k) = std::env::var("KAPONIR_TOKEN_KEY") {
            return kaponir_vault::key_from_hex(&k).context("KAPONIR_TOKEN_KEY");
        }
        match std::fs::read_to_string(self.token_key_path()) {
            Ok(s) => kaponir_vault::key_from_hex(&s).context("token.key"),
            Err(_) => Ok(blake3::derive_key("anon token key v1", master)),
        }
    }

    pub fn load_rules(&self) -> Result<Vec<ScopedRules>> {
        self.load_rules_with(None)
    }

    /// Keep the same scope order on initial load and when creating a missing file.
    fn load_rules_with(&self, mut candidate: Option<ScopedRules>) -> Result<Vec<ScopedRules>> {
        let mut sets = Vec::new();
        for scope in [Scope::Global, Scope::Team, Scope::Personal] {
            if let Some(set) = candidate.take_if(|set| set.scope == scope) {
                sets.push(set);
                continue;
            }
            let p = self.rules_path(scope);
            if let Some(s) = rule_files::read(&p)? {
                let file = RuleFile::parse(&s).map_err(|e| anyhow!("{}: {e}", p.display()))?;
                sets.push(ScopedRules { scope, file });
            }
        }
        Ok(sets)
    }
}

/// Формат по имени файла; неизвестное — `Auto` (распознаватели всё равно ищут ключи во всех форматах).
pub fn format_from_path(path: &Path) -> Format {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if name == ".env" || name.starts_with(".env.") || name.ends_with(".env") {
        return Format::Env;
    }
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("yaml" | "yml") => Format::Yaml,
        Some("json") => Format::Json,
        Some("toml") => Format::Toml,
        Some("ini" | "conf" | "cfg") => Format::Ini,
        Some("csv") => Format::Csv,
        Some("tsv") => Format::Tsv,
        Some("txt" | "log" | "md") => Format::Text,
        _ => Format::Auto,
    }
}

pub const CONFIG_TEMPLATE: &str = r#"# Конфигурация kaponir. Все поля необязательны.

# Владелец записей Personal (по умолчанию $USER).
# owner = "me"

# Префикс токенов: ANON_SVC_1 / anon-svc-1.
token_prefix = "ANON"

# Встроенные пакеты: lang-en, lang-ru, domain-tech, domain-web, region-ru.
packs = ["lang-en", "lang-ru", "domain-tech", "domain-web", "region-ru"]

# Дополнительные пакеты-данные (каталоги с pack.toml или detector.toml).
pack_dirs = []

# Журнал спорных решений содержит исходные значения — храним ограниченное время.
journal_ttl_days = 30

[policy]
# Что делать со спорными (uncertain) кандидатами: mask | keep.
uncertain = "mask"
# Стратегия подстановки по умолчанию: variable | hmac | surrogate.
# default_strategy = "variable"

# Стратегии по типам.
[policy.strategies]
# SVC = "hmac"
# IP = "surrogate"

# Пороги по категориям: credential, network, infra, identity, financial, contact, custom.
[policy.thresholds]
# infra = { mask = 0.8, keep = 0.3 }

[s1]
# none | ngram | http. Обучение само по себе не включает модель.
provider = "none"
weight = 1.0
keep_below = 0.1
# Байты UTF-8 контекста до и после кандидата на L2 (0–4096).
context_bytes = 60
# Сначала проверьте оценки без изменения решений.
shadow = true

[s1.http]
# url = "http://127.0.0.1:9001/score"
# protocol = "probabilities"  # probabilities | systemone
# model = "oc/jev-1.13-free"  # обязательно для systemone
timeout_ms = 200
disclosure = "l0"
# token_env = "KAPONIR_S1_HTTP_TOKEN"

# `kaponir serve`: прокси для агентов и sidecar REST.
[serve]
listen = "127.0.0.1:8787"
# Модуль обучающих примеров. KAPONIR_DATASET_ENABLED задаёт значение при развёртывании.
dataset_enabled = false
# Провайдер или следующий прокси в цепочке (например, 9router).
anthropic_upstream = "https://api.anthropic.com"
openai_upstream = "https://api.openai.com"
# Необязательная инструкция о плейсхолдерах. Включение изменяет system prompt.
system_hint = false
# Обязателен, если listen не loopback. Можно задать через KAPONIR_API_TOKEN.
# api_token = "..."

[serve.ocr]
enabled = true
mode = "local"
languages = "rus+eng"
"#;

pub fn rules_template(scope: Scope) -> String {
    let who = match scope {
        Scope::Personal => "Личные правила: видны и восстанавливаются только владельцем.",
        Scope::Team => {
            "Правила команды: общие для участников. Решения из `kaponir review --scope team` попадают сюда."
        }
        Scope::Global => {
            "Корпоративные правила. `enforced = true` нельзя перекрыть правилами других контуров."
        }
    };
    format!(
        r#"# {who}
#
# [corp]
# domains = ["mycompany.ru", "corp.local"]   # регистрируемый домен компании маскируется всегда
#
# [[rule]]
# kind = "CLIENT"
# value = "Рога и Копыта"                    # точное значение по границам слова
#
# [[rule]]
# template = "{{env:prod|stage|dev}}-{{SVC}}-{{hash}}"   # {{KIND}} — чувствительный слот
#
# [[rule]]
# kind = "TICKET"
# regex = 'SEC-\d{{4,}}'
#
# [[rule]]
# action = "keep"                            # никогда не маскировать
# value = "ingress-nginx"
"#
    )
}

/// Добавляет корпоративные домены в `[corp]` файла правил.
pub fn add_corp_domains(existing: &str, domains: &[String]) -> Result<String> {
    let file = RuleFile::parse(existing).map_err(|e| anyhow!("{e}"))?;
    let mut all = file.corp.domains;
    all.extend(domains.iter().cloned());
    set_corp_domains(existing, &all)
}

/// Заменяет список корпоративных доменов в `[corp]`. Если секции нет — дописывает её в конец;
/// если есть — обновляет домены и сохраняет идентификаторы оставшихся записей.
pub fn set_corp_domains(existing: &str, domains: &[String]) -> Result<String> {
    let mut corp = RuleFile::parse(existing).map_err(|e| anyhow!("{e}"))?.corp;
    let mut list: Vec<String> = Vec::new();
    for d in domains {
        let d = d
            .trim()
            .trim_start_matches('.')
            .trim_end_matches('.')
            .to_lowercase();
        if d.is_empty()
            || !d.contains('.')
            || d.chars().any(|c| c.is_whitespace() || "/:@\"'".contains(c))
        {
            bail!("`{d}` is not a domain (expected e.g. mycompany.ru)");
        }
        if !list.contains(&d) {
            list.push(d);
        }
    }
    corp.domain_rule_ids
        .retain(|domain, _| list.contains(domain));
    corp.domains = list;
    write_corp_section(existing, &corp)
}

fn write_corp_section(existing: &str, corp: &kaponir_core::rules::CorpSection) -> Result<String> {
    use toml_edit::{Array, DocumentMut, InlineTable, Item, Table, Value};
    let mut doc = domain_rules::stored(existing)?.parse::<DocumentMut>()?;
    let table = doc
        .entry("corp")
        .or_insert_with(|| Item::Table(Table::new()))
        .as_table_like_mut()
        .ok_or_else(|| anyhow!("invalid corp section"))?;
    table.insert(
        "domains",
        toml_edit::value(corp.domains.iter().collect::<Array>()),
    );
    if corp.domain_rule_ids.is_empty() {
        table.remove("domain_rule_ids");
    } else {
        let mut ids = InlineTable::new();
        for (domain, id) in &corp.domain_rule_ids {
            ids.insert(domain, Value::from(id.as_str()));
        }
        table.insert("domain_rule_ids", toml_edit::value(ids));
    }
    Ok(doc.to_string())
}

/// Вырезает `index`-й блок `[[rule]]` из текста файла правил. Комментарии и остальные правила
/// не трогаются; результат проверяется разбором.
pub fn remove_rule_block(existing: &str, index: usize) -> Result<(String, Rule)> {
    let before = RuleFile::parse(existing).map_err(|e| anyhow!("{e}"))?;
    let removed = before
        .rules
        .get(index)
        .cloned()
        .ok_or_else(|| anyhow!("no rule #{index}"))?;
    let indexed = domain_rules::indexed(existing)?;
    let lines: Vec<&str> = indexed.split_inclusive('\n').collect();
    let headers: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| {
            l.split('#')
                .next()
                .is_some_and(|header| header.trim() == "[[rule]]")
        })
        .map(|(i, _)| i)
        .collect();
    if headers.len() != before.rules.len() {
        bail!("rules are not all written as `[[rule]]` blocks — edit the file manually");
    }
    let start = headers[index];
    // Блок — до следующего заголовка таблицы; хвостовые комментарии и пустые строки остаются.
    let mut end = lines[start + 1..]
        .iter()
        .position(|l| l.trim_start().starts_with('['))
        .map_or(lines.len(), |p| start + 1 + p);
    while end > start + 1 && matches!(lines[end - 1].trim().chars().next(), None | Some('#')) {
        end -= 1;
    }
    let out: String = lines[..start]
        .iter()
        .chain(&lines[end..])
        .copied()
        .collect();
    let after =
        RuleFile::parse(&out).map_err(|e| anyhow!("internal: produced invalid rules file: {e}"))?;
    let mut expected = before.rules;
    expected.remove(index);
    let same = |a: &Rule, b: &Rule| toml::to_string(a).ok() == toml::to_string(b).ok();
    if after.rules.len() != expected.len()
        || !after.rules.iter().zip(&expected).all(|(a, b)| same(a, b))
    {
        bail!("could not remove the rule cleanly — edit the file manually");
    }
    Ok((domain_rules::stored(&out)?, removed))
}

/// Обновляет только поля S1, сохраняя комментарии и остальные секции конфигурации.
fn save_s1_settings(existing: &str, settings: &kaponir_s1::Settings) -> Result<String> {
    let mut doc = existing
        .parse::<toml_edit::DocumentMut>()
        .context("config.toml is not valid TOML")?;
    if !doc.contains_key("s1") {
        doc["s1"] = toml_edit::table();
    }
    let provider = match settings.provider {
        kaponir_s1::ProviderKind::None => "none",
        kaponir_s1::ProviderKind::Ngram => "ngram",
        kaponir_s1::ProviderKind::Http => "http",
    };
    doc["s1"]["provider"] = toml_edit::value(provider);
    doc["s1"]["weight"] = toml_edit::value(f64::from(settings.weight));
    doc["s1"]["keep_below"] = toml_edit::value(f64::from(settings.keep_below));
    doc["s1"]["shadow"] = toml_edit::value(settings.shadow);
    doc["s1"]["context_bytes"] = toml_edit::value(settings.context_bytes as i64);
    if let Some(calibration) = settings.calibration {
        doc["s1"]["calibration"]["a"] = toml_edit::value(f64::from(calibration.a));
        doc["s1"]["calibration"]["b"] = toml_edit::value(f64::from(calibration.b));
    } else if let Some(table) = doc["s1"].as_table_like_mut() {
        table.remove("calibration");
    }
    if !doc["s1"]
        .as_table_like()
        .is_some_and(|t| t.contains_key("http"))
    {
        doc["s1"]["http"] = toml_edit::table();
    }
    doc["s1"]["http"]["url"] = toml_edit::value(settings.http.url.as_str());
    doc["s1"]["http"]["protocol"] = toml_edit::value(match settings.http.protocol {
        kaponir_s1::http::HttpProtocol::Probabilities => "probabilities",
        kaponir_s1::http::HttpProtocol::Systemone => "systemone",
        kaponir_s1::http::HttpProtocol::Openai => "openai",
    });
    doc["s1"]["http"]["timeout_ms"] = toml_edit::value(settings.http.timeout_ms as i64);
    doc["s1"]["http"]["disclosure"] = toml_edit::value(match settings.http.disclosure {
        kaponir_s1::Level::L0 => "l0",
        kaponir_s1::Level::L1 => "l1",
        kaponir_s1::Level::L2 => "l2",
    });
    for (name, value) in [
        ("model", settings.http.model.as_deref()),
        ("token_env", settings.http.token_env.as_deref()),
    ] {
        if let Some(value) = value.filter(|v| !v.trim().is_empty()) {
            doc["s1"]["http"][name] = toml_edit::value(value);
        } else if let Some(table) = doc["s1"]["http"].as_table_like_mut() {
            table.remove(name);
        }
    }
    // Токен Web UI намеренно не записывается: он живёт только в encrypted vault.
    Ok(doc.to_string())
}

/// Правила в файлах `KAPONIR_HOME/rules` для Web UI; движок пересобирается из конфига и пакетов.
pub struct HomeControl {
    pub home: Home,
}

impl kaponir_proxy::RuleReader for HomeControl {
    fn rules(&self) -> Result<Vec<kaponir_proxy::RuleSet>> {
        let mut out = Vec::new();
        for scope in [Scope::Global, Scope::Team, Scope::Personal] {
            let p = self.home.rules_path(scope);
            let file = match std::fs::read_to_string(&p) {
                Ok(s) => RuleFile::parse(&s).map_err(|e| anyhow!("{}: {e}", p.display()))?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => RuleFile::default(),
                Err(e) => return Err(e).with_context(|| format!("{}", p.display())),
            };
            out.push(kaponir_proxy::RuleSet {
                scope,
                location: p.display().to_string(),
                file,
            });
        }
        Ok(out)
    }
}

impl kaponir_proxy::DecisionStore for HomeControl {
    fn prepare_decision<'a>(
        &'a self,
        scope: Scope,
        revision: Option<&'a str>,
        change: kaponir_proxy::RuleChange<'a>,
    ) -> Result<kaponir_proxy::decisions::Prepared<'a>, kaponir_proxy::RuleEditError> {
        self.home.stage_decision(scope, revision, change)
    }
}

impl kaponir_proxy::RuleEditor for HomeControl {
    fn rule_files_stamp(&self) -> Result<Option<u64>> {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut stamp = DefaultHasher::new();
        for scope in [Scope::Global, Scope::Team, Scope::Personal] {
            let m = match std::fs::metadata(self.home.rules_path(scope)) {
                Ok(m) => m,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    false.hash(&mut stamp);
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            true.hash(&mut stamp);
            m.len().hash(&mut stamp);
            m.modified()?.hash(&mut stamp);
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                (m.dev(), m.ino(), m.ctime(), m.ctime_nsec()).hash(&mut stamp);
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                m.creation_time().hash(&mut stamp);
            }
        }
        Ok(Some(stamp.finish()))
    }

    fn add_rule(&self, scope: Scope, rule: Rule) -> Result<()> {
        self.edit_rules(scope, None, kaponir_proxy::RuleChange::add(rule))?;
        Ok(())
    }
    fn append_email_rules(&self, scope: Scope, rules: Vec<Rule>) -> Result<()> {
        self.edit_rules(scope, None, kaponir_proxy::RuleChange::Emails(rules))?;
        Ok(())
    }
    fn edit_rules(
        &self,
        scope: Scope,
        revision: Option<&str>,
        change: kaponir_proxy::RuleChange<'_>,
    ) -> Result<Engine, kaponir_proxy::RuleEditError> {
        let prepared = self.home.stage_rules(scope, revision, change, false)?;
        (prepared.publish)()
    }
    fn remove_rule(&self, scope: Scope, index: usize) -> Result<Rule> {
        Ok(self.remove_rule_and_build(scope, index, None)?.0)
    }
    fn remove_rule_and_build(
        &self,
        scope: Scope,
        index: usize,
        revision: Option<&str>,
    ) -> Result<(Rule, Engine), kaponir_proxy::RuleEditError> {
        self.home.commit_rules(scope, revision, |original| {
            remove_rule_block(original, index)
        })
    }
    fn update_rule_pattern(
        &self,
        scope: Scope,
        index: usize,
        revision: &str,
        pattern: kaponir_proxy::RulePattern,
        fields: Option<kaponir_proxy::RuleEditFields>,
    ) -> Result<Engine> {
        let (_, engine) = self.home.commit_rules(scope, Some(revision), |original| {
            Ok((rule_edits::pattern(original, index, pattern, fields)?, ()))
        })?;
        Ok(engine)
    }
    fn set_rule_disabled(
        &self,
        scope: Scope,
        index: usize,
        revision: &str,
        disabled: bool,
    ) -> Result<()> {
        self.set_rules_disabled(scope, &[index], revision, disabled)
    }
    fn set_rules_disabled(
        &self,
        scope: Scope,
        indices: &[usize],
        revision: &str,
        disabled: bool,
    ) -> Result<()> {
        self.edit_rules(
            scope,
            Some(revision),
            kaponir_proxy::RuleChange::Disabled { indices, disabled },
        )?;
        Ok(())
    }
    fn set_corp_domains(&self, scope: Scope, domains: &[String]) -> Result<()> {
        self.edit_rules(scope, None, kaponir_proxy::RuleChange::Domains(domains))?;
        Ok(())
    }
    fn set_managed_domains(
        &self,
        scope: Scope,
        corp: &kaponir_core::rules::CorpSection,
        revision: &str,
    ) -> Result<Engine> {
        let (_, engine) = self.home.commit_rules(scope, Some(revision), |original| {
            Ok((write_corp_section(original, corp)?, ()))
        })?;
        Ok(engine)
    }
    fn set_public_packs(
        &self,
        scope: Scope,
        packs: &[kaponir_core::rules::PublicPack],
    ) -> Result<()> {
        self.edit_rules(scope, None, kaponir_proxy::RuleChange::Packs(packs))?;
        Ok(())
    }
    fn build_engine(&self) -> Result<Engine> {
        let cfg = self.home.load_config()?;
        self.home.build_engine(&cfg)
    }
}

impl kaponir_proxy::PackManager for HomeControl {
    fn data_packs(&self) -> Result<Option<Vec<kaponir_proxy::DataPackSetting>>> {
        self.home.data_pack_settings().map(Some)
    }
    fn toggle_pack(&self, key: &str, enabled: bool) -> Result<Engine> {
        self.home.toggle_pack(key, enabled)
    }
}

impl kaponir_proxy::SettingsTransfer for HomeControl {
    fn export_settings(&self, include_secrets: bool) -> Result<serde_json::Value> {
        self.home.export_settings(include_secrets)
    }
    fn import_settings(&self, bundle: serde_json::Value) -> Result<()> {
        self.home.import_settings(bundle)
    }
}

impl kaponir_proxy::S1Settings for HomeControl {
    fn s1_settings(&self) -> Result<kaponir_s1::Settings> {
        Ok(self.home.load_config()?.s1)
    }
    fn s1_local_model_available(&self) -> Result<bool> {
        Ok(self
            .home
            .s1_dir()
            .join(kaponir_s1::ngram::MODEL_FILE)
            .is_file())
    }
    fn set_s1(&self, settings: &kaponir_s1::Settings, key: Option<&str>) -> Result<()> {
        let mut checked = settings.clone();
        checked.http.token = key.map(str::to_owned);
        kaponir_s1::build(&checked, &self.home.s1_dir(), &self.home.load_rules()?)?;
        let path = self.home.config_path();
        let existing = std::fs::read_to_string(&path).unwrap_or_default();
        let updated = save_s1_settings(&existing, settings)?;
        let _: Config =
            toml::from_str(&updated).context("invalid configuration after S1 update")?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension(format!("toml.{}.tmp", std::process::id()));
        {
            let mut file =
                std::fs::File::create(&tmp).with_context(|| format!("{}", tmp.display()))?;
            file.write_all(updated.as_bytes())?;
            file.sync_all()?;
        }
        std::fs::rename(&tmp, &path).with_context(|| format!("{}", path.display()))?;
        Ok(())
    }
    fn auto_train_s1(&self) -> Result<bool> {
        crate::s1::auto_train(&self.home)
    }
}

/// Записывает секрет с правами 0600.
pub fn write_secret(path: &Path, content: &str) -> Result<()> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts
        .open(path)
        .with_context(|| format!("{}", path.display()))?;
    f.write_all(content.as_bytes())?;
    Ok(())
}

/// Встроенный пакет по id. Пакеты-код (`lang-ru` с морфологией, `region-ru`) имеют приоритет
/// над одноимёнными пакетами-данными.
pub fn builtin_pack(id: &str) -> Result<Arc<dyn Pack>> {
    match id {
        "region-ru" => Ok(kaponir_region_ru::RegionRu::arc()),
        "lang-ru" => Ok(kaponir_lang_ru::LangRu::arc()),
        _ => kaponir_packs::builtin(id).ok_or_else(|| {
            anyhow!(
                "unknown builtin pack `{id}` (available: {}, region-ru)",
                kaponir_packs::builtin_ids().join(", ")
            )
        }),
    }
}

/// Пакет-данные из каталога; для `lang-ru` поверх данных подключается морфология.
pub fn pack_from_dir(dir: &Path) -> Result<Arc<dyn Pack>> {
    if dir.join("detector.toml").try_exists()? {
        return Ok(Arc::new(kaponir_packs::DetectorPack::from_dir(dir)?));
    }
    let data = kaponir_packs::DataPack::from_dir(dir)?;
    Ok(match data.info().id.as_str() {
        "lang-ru" => Arc::new(kaponir_lang_ru::LangRu::from_data(data)),
        _ => Arc::new(data),
    })
}

pub fn load_packs(cfg: &Config) -> Result<Vec<Arc<dyn Pack>>> {
    let mut packs: Vec<Arc<dyn Pack>> = Vec::new();
    for id in &cfg.packs {
        packs.push(builtin_pack(id)?);
    }
    for dir in cfg
        .pack_dirs
        .iter()
        .filter(|dir| !cfg.disabled_pack_dirs.contains(dir))
    {
        let pack = pack_from_dir(dir)?;
        if pack.info().id.starts_with("community-")
            && packs.iter().any(|p| p.info().id == pack.info().id)
        {
            bail!("duplicate community detector ID: {}", pack.info().id);
        }
        packs.push(pack);
    }
    Ok(packs)
}

/// Движок из конфига, набора пакетов и правил. Без доступа к файловой системе.
pub fn build_engine(
    cfg: &Config,
    packs: Vec<Arc<dyn Pack>>,
    rules: &[ScopedRules],
    token_key: [u8; 32],
    s1: Option<kaponir_core::s1::S1Config>,
) -> Result<Engine> {
    let mut b = Engine::builder(token_key)
        .token_prefix(cfg.token_prefix.clone())
        .policy(cfg.policy.to_policy()?);
    if let Some(s1) = s1 {
        b = b.s1(s1);
    }
    for p in packs {
        b = b.pack(p);
    }
    b = b.recognizer(Box::new(kaponir_recognizers::BuiltinDetectors::default()));
    if !rules.is_empty() {
        let disabled = rules
            .iter()
            .find(|s| s.scope == Scope::Global)
            .map_or(&[][..], |s| s.file.disabled_public_packs.as_slice());
        for set in rules {
            b = b.lexicon(&set.lexicon_except(disabled));
        }
        b = b.recognizer(Box::new(kaponir_recognizers::RulesRecognizer::new(rules)?));
    }
    Ok(b.build()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "# head\n[corp]\ndomains = [\"a.ru\"]\n\n[[rule]]\nkind = \"A\"\nvalue = \"one\"\n\n# about two\n[[rule]]\nkind = \"B\"\nvalue = \"two\"\n# tail\n";

    #[test]
    fn first_domain_keeps_root_pack_selection() {
        let text = set_corp_domains(
            "public_packs = [\"developer-docs-v1\"]\n",
            &["team.example".into()],
        )
        .unwrap();
        let file = RuleFile::parse(&text).unwrap();
        assert_eq!(
            file.public_packs,
            [kaponir_core::rules::PublicPack::DeveloperDocsV1]
        );
        assert_eq!(file.corp.domains, ["team.example"]);
    }

    #[test]
    fn removes_rule_blocks_keeping_comments() {
        let (out, r) = remove_rule_block(FILE, 0).unwrap();
        assert_eq!(r.value.as_deref(), Some("one"));
        assert!(out.contains("# head") && out.contains("# about two") && out.contains("# tail"));
        assert_eq!(RuleFile::parse(&out).unwrap().rules.len(), 1);
        let (out, r) = remove_rule_block(FILE, 1).unwrap();
        assert_eq!(r.value.as_deref(), Some("two"));
        assert!(
            out.ends_with("value = \"one\"\n\n# about two\n# tail\n"),
            "{out}"
        );
        assert!(remove_rule_block(FILE, 2).is_err());
        assert!(remove_rule_block("rule = [{ kind = \"A\", value = \"x\" }]\n", 0).is_err());
    }

    #[test]
    fn saves_s1_without_exposing_vault_token_or_other_config() {
        let mut settings = kaponir_s1::Settings {
            provider: kaponir_s1::ProviderKind::Http,
            ..Default::default()
        };
        settings.http.url = "https://s1.example/score".into();
        settings.http.model = Some("model-a".into());
        settings.http.token = Some("never-write-this-secret".into());
        let source = "# keep me\nowner = \"alice\"\n\n[s1]\n# mode comment\nprovider = \"none\"\n";
        let output = save_s1_settings(source, &settings).unwrap();
        assert!(output.contains("# keep me") && output.contains("# mode comment"));
        assert!(output.contains("owner = \"alice\""));
        assert!(!output.contains("never-write-this-secret"));
        let config: Config = toml::from_str(&output).unwrap();
        assert_eq!(config.owner, "alice");
        assert_eq!(config.s1.provider, kaponir_s1::ProviderKind::Http);
        assert_eq!(config.s1.http.url, "https://s1.example/score");
        assert!(config.s1.http.token.is_none());
    }

    #[test]
    fn sets_corp_domains() {
        let out = set_corp_domains(FILE, &["b.ru".into(), ".B.ru".into()]).unwrap();
        assert_eq!(RuleFile::parse(&out).unwrap().corp.domains, ["b.ru"]);
        assert!(out.contains("# head"));
        assert_eq!(
            RuleFile::parse(&set_corp_domains(FILE, &[]).unwrap())
                .unwrap()
                .corp
                .domains
                .len(),
            0
        );
        assert!(set_corp_domains(FILE, &["http://x.ru".into()]).is_err());
        let added = add_corp_domains(FILE, &["c.ru".into()]).unwrap();
        assert_eq!(
            RuleFile::parse(&added).unwrap().corp.domains,
            ["a.ru", "c.ru"]
        );
    }
}
