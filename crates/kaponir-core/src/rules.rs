//! Правила пользователя и команды: что маскировать всегда, что никогда, составные шаблоны.
//! Здесь только данные; компиляция в распознаватель — в `kaponir-recognizers`.

use serde::{Deserialize, Serialize};

use crate::lexicon::Lexicon;
use crate::score::Strategy;
use crate::types::{Category, Scope, TokenForm};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuleAction {
    #[default]
    Mask,
    Keep,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MatchType {
    #[default]
    Literal,
    Email,
}

impl MatchType {
    fn is_literal(&self) -> bool {
        *self == Self::Literal
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Rule {
    #[serde(default, skip_serializing_if = "MatchType::is_literal")]
    pub match_type: MatchType,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    #[serde(default = "default_kind")]
    pub kind: String,
    #[serde(default)]
    pub action: RuleAction,
    /// Точное значение (по границам слова).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// Составной шаблон: `{env:prod|stage}-{SVC}-{hash}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub regex: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub case_sensitive: bool,
    /// Только для Global: правило нельзя перекрыть правилами других контуров.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub enforced: bool,
    /// Disabled rules are retained for audit/undo but never applied or trained on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<Category>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy: Option<Strategy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub form: Option<TokenForm>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

/// Traversal and joined expressions do not describe a single reviewed directory tree.
pub fn unambiguous_path(path: &str, separator: char) -> bool {
    let doubled = if separator == '/' { "//" } else { r"\\" };
    !path.contains(doubled)
        && !path
            .split(separator)
            .any(|part| matches!(part, "." | "..") || part.ends_with([',', '=']))
}

impl Rule {
    pub fn is_domain_rule(&self) -> bool {
        self.kind.eq_ignore_ascii_case("DOM")
    }

    /// Full hosts with default masking also cover their subdomains. Explicit
    /// exceptions, overrides and patterns retain their original matching semantics.
    pub fn domain_host(&self) -> Option<&str> {
        if !self.is_domain_rule()
            || self.action != RuleAction::Mask
            || self.disabled
            || self.case_sensitive
            || self.enforced
            || self.strategy.is_some()
            || self.form.is_some()
            || self.template.is_some()
            || self.regex.is_some()
            || self.category.is_some_and(|c| c != Category::Infra)
        {
            return None;
        }
        full_host(self.value.as_deref()?.trim().trim_start_matches('.'))
    }

    pub fn plain_domain(&self) -> Option<&str> {
        self.domain_host()
            .filter(|_| self.id.is_empty() && self.note.is_empty() && self.category.is_none())
    }

    /// A component-bounded self. Capture just the directory so restoration retains the separator.
    pub fn for_directory(prefix: &str, scope: Scope) -> Option<Self> {
        if prefix.len() < 2 || !prefix.ends_with(['/', '\\']) {
            return None;
        }
        let (directory, sep) = prefix.split_at(prefix.len() - 1);
        let digest = blake3::hash(format!("{}\0{prefix}", scope.as_str()).as_bytes()).to_hex();
        Some(Self {
            id: format!("path-prefix-{}", &digest[..24]),
            kind: "PATH".into(),
            case_sensitive: true,
            regex: Some(format!(
                r"(?:^|[^\p{{L}}\p{{N}}_./\\-])({}){}",
                regex::escape(directory),
                regex::escape(sep)
            )),
            note: prefix.to_owned(),
            ..Rule::default()
        })
    }

    pub fn directory_prefix(&self, scope: Scope) -> Option<&str> {
        if !self.id.starts_with("path-prefix-")
            || self.kind != "PATH"
            || self.action != RuleAction::Mask
            || !self.case_sensitive
            || !self.note.ends_with(['/', '\\'])
        {
            return None;
        }
        let expected = Self::for_directory(&self.note, scope)?;
        (self.id == expected.id && self.regex == expected.regex).then_some(&self.note)
    }

    /// Offsets of the first folder when the approved prefix includes its account folder.
    pub fn directory_domain(&self, scope: Scope) -> Option<[usize; 2]> {
        let home = "/home/";
        let (domain, tail) = self
            .directory_prefix(scope)?
            .strip_prefix(home)?
            .split_once('/')?;
        let (account, _) = tail.split_once('/')?;
        (!domain.is_empty() && !account.is_empty())
            .then_some([home.len(), home.len() + domain.len()])
    }
}

fn default_kind() -> String {
    "CUSTOM".into()
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CorpSection {
    /// Корпоративный домен маскируется целиком, включая доменную зону.
    #[serde(default)]
    pub domains: Vec<String>,
    /// Domain rules that carry an identity, pattern or explicit matching options.
    #[serde(default, rename = "rule", skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<Rule>,
    /// Identity of an automatically installed domain, used to guard finding rollback.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub domain_rule_ids: std::collections::BTreeMap<String, String>,
}

pub(crate) fn valid_domain_name(domain: &str) -> bool {
    domain.len() <= 253
        && domain.contains('.')
        && domain.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
}

fn full_host(value: &str) -> Option<&str> {
    let host = value.strip_suffix('.').unwrap_or(value);
    (valid_domain_name(host) && !host.rsplit('.').next()?.bytes().all(|b| b.is_ascii_digit()))
        .then_some(host)
}

/// Resolve a DOM finding to a full host in its original excerpt.
pub fn domain_target<'a>(
    value: &'a str,
    context: &'a str,
    span: Option<[usize; 2]>,
) -> Option<&'a str> {
    resolve_domain(value, context, span, false)
}

pub(crate) fn document_domain(text: &str, start: usize, end: usize) -> Option<&str> {
    resolve_domain(text.get(start..end)?, text, Some([start, end]), true)
}

fn resolve_domain<'a>(
    value: &'a str,
    context: &'a str,
    span: Option<[usize; 2]>,
    complete_document: bool,
) -> Option<&'a str> {
    let full = full_host(value);
    let Some([start, end]) = span else {
        return full;
    };
    if !context.get(start..end)?.eq_ignore_ascii_case(value)
        || context[..start].ends_with(|c: char| c.is_alphanumeric() || c == '-' || c == '_')
    {
        return None;
    }
    let tail = &context[end..];
    if tail.starts_with(|c: char| c.is_alphanumeric() || c == '-' || c == '_') {
        return None;
    }
    // Web recognizers can report just the sensitive label of a host. Only extend the
    // recorded occurrence if the end of the suffix is visible (excerpts can be truncated).
    if !tail
        .strip_prefix('.')
        .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_alphanumeric()))
    {
        return full;
    }
    if value.is_empty()
        || !value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'.')
    {
        return None;
    }
    let length = tail
        .find(|c: char| c.is_whitespace() || "/:?#,;)\"'<>]".contains(c))
        .or_else(|| complete_document.then_some(tail.len()))?;
    full_host(&context[start..end + length])
}

/// One opt-in dependency-tree file path pattern. It is not a global literal KEEP rule.
pub const EFFECT_DIST_PATTERN: &str = "node_modules/effect/dist/**";

/// Offset of the public part of a concrete file path in Effect’s dist tree. The project
/// prefix is deliberately excluded. Ambiguous paths are not public evidence.
pub fn effect_dist_offset(path: &str, sep: char) -> Option<usize> {
    let (marker, other) = match sep {
        '/' => ("node_modules/effect/dist/", '\\'),
        '\\' => (r"node_modules\effect\dist\", '/'),
        _ => return None,
    };
    let normalized = path
        .strip_prefix(if sep == '/' { "./" } else { r".\" })
        .unwrap_or(path);
    if normalized.contains(other) || !unambiguous_path(normalized, sep) {
        return None;
    }
    path.match_indices(marker).find_map(|(at, _)| {
        let prefix = &path[..at];
        let rest = &path[at + marker.len()..];
        if (!prefix.is_empty() && !prefix.ends_with(sep))
            || rest.is_empty()
            || rest.ends_with(sep)
            || !rest
                .chars()
                .all(|c| c.is_alphanumeric() || "._-@%+~".contains(c) || c == sep)
        {
            return None;
        }
        Some(at + "node_modules".len() + sep.len_utf8())
    })
}

/// Versioned, context-limited public entries. These never create a KEEP candidate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PublicPack {
    EffectTypesV1,
    DeveloperDocsV1,
    EffectNestedTypesV1,
    EffectDistPathsV2,
    LinuxCommandsV1,
}

impl PublicPack {
    pub const ALL: [Self; 5] = [
        Self::EffectDistPathsV2,
        Self::EffectTypesV1,
        Self::DeveloperDocsV1,
        Self::EffectNestedTypesV1,
        Self::LinuxCommandsV1,
    ];
    /// Legacy lists stay effective for upgrades, but are not offered for new activation.
    pub fn legacy_effect(self) -> bool {
        matches!(self, Self::EffectTypesV1 | Self::EffectNestedTypesV1)
    }

    pub fn enabled<'a>(self, sets: impl IntoIterator<Item = (Scope, &'a RuleFile)>) -> bool {
        let mut selected = false;
        for (scope, file) in sets {
            if scope == Scope::Global && file.disabled_public_packs.contains(&self) {
                return false;
            }
            selected |= file.public_packs.contains(&self);
        }
        selected
    }

    pub fn entries(self) -> &'static [&'static str] {
        match self {
            Self::EffectDistPathsV2 => &[EFFECT_DIST_PATTERN],
            Self::EffectTypesV1 => {
                static FILES: std::sync::LazyLock<Vec<&str>> = std::sync::LazyLock::new(|| {
                    include_str!("../../../packs/public-effect-v1/files.txt")
                        .lines()
                        .collect()
                });
                &FILES
            }
            Self::EffectNestedTypesV1 => {
                static FILES: std::sync::LazyLock<Vec<&str>> = std::sync::LazyLock::new(|| {
                    include_str!("../../../packs/public-effect-nested-v1/files.txt")
                        .lines()
                        .collect()
                });
                &FILES
            }
            Self::LinuxCommandsV1 => &[
                "/usr/bin/aws",
                "/usr/bin/docker",
                "/usr/bin/jq",
                "/usr/bin/patch",
                "/usr/bin/pdftotext",
                "/usr/bin/podman",
                "/usr/bin/skopeo",
                "/usr/bin/yq",
            ],
            Self::DeveloperDocsV1 => &[
                "zod.dev",
                "vite.dev",
                "vitest.dev",
                "eslint.org",
                "prettier.io",
                "playwright.dev",
            ],
        }
    }
}

/// Local installation policy for generic basename heuristics. This never emits KEEP.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FilenameExceptions {
    pub enabled: bool,
    /// Lowercase extensions without the leading dot.
    pub extensions: Vec<String>,
}

impl FilenameExceptions {
    pub const KEY: &str = "filename-extensions-v1";
    pub const EXTENSIONS: &[&str] = &[
        "js", "php", "css", "md", "sh", "ts", "jsx", "tsx", "html", "py", "rs",
    ];

    pub fn from_sets<'a>(sets: impl IntoIterator<Item = (Scope, &'a RuleFile)>) -> Self {
        sets.into_iter()
            .find_map(|(scope, file)| {
                (scope == Scope::Global)
                    .then(|| file.filename_exceptions.clone())
                    .flatten()
            })
            .unwrap_or_default()
    }
}

impl Default for FilenameExceptions {
    fn default() -> Self {
        Self {
            enabled: false,
            extensions: Self::EXTENSIONS.iter().map(|ext| (*ext).into()).collect(),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RuleFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename_exceptions: Option<FilenameExceptions>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub public_packs: Vec<PublicPack>,
    /// An installation-wide switch may turn off a pack inherited from a shared rule file.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disabled_public_packs: Vec<PublicPack>,
    #[serde(default)]
    pub corp: CorpSection,
    #[serde(default, rename = "rule")]
    pub rules: Vec<Rule>,
}

impl RuleFile {
    pub fn parse(s: &str) -> Result<Self, String> {
        let file: Self = toml::from_str(s).map_err(|e: toml::de::Error| e.to_string())?;
        Ok(file.into_runtime())
    }

    pub fn into_storage(mut self) -> Self {
        let mut ordinary = Vec::new();
        let mut domains = Vec::new();
        for rule in self.rules.into_iter().chain(self.corp.rules) {
            if let Some(host) = rule.plain_domain() {
                if !self
                    .corp
                    .domains
                    .iter()
                    .any(|d| d.trim_matches('.').eq_ignore_ascii_case(host))
                {
                    self.corp.domains.push(host.to_ascii_lowercase());
                }
            } else if rule.is_domain_rule() {
                domains.push(rule);
            } else {
                ordinary.push(rule);
            }
        }
        self.rules = ordinary;
        self.corp.rules = domains;
        self
    }

    /// Rule addresses are ordinary rules first, then domain rules with metadata.
    pub fn into_runtime(self) -> Self {
        let mut file = self.into_storage();
        file.rules.append(&mut file.corp.rules);
        file
    }

    /// Вклад файла в общий словарь: однословные «никогда не маскировать» и корпоративные домены.
    pub fn lexicon(&self) -> Lexicon {
        self.lexicon_except(&self.disabled_public_packs)
    }

    fn lexicon_except(&self, disabled: &[PublicPack]) -> Lexicon {
        let mut lex = Lexicon::default();
        for pack in self.public_packs.iter().filter(|p| !disabled.contains(p)) {
            let target = match pack {
                PublicPack::EffectDistPathsV2 => {
                    lex.effect_dist_paths = true;
                    continue;
                }
                PublicPack::EffectTypesV1 | PublicPack::EffectNestedTypesV1 => {
                    &mut lex.public_package_files
                }
                PublicPack::LinuxCommandsV1 => continue, // Background discovery input only.
                PublicPack::DeveloperDocsV1 => &mut lex.public_domains,
            };
            target.extend(pack.entries().iter().map(|s| (*s).to_owned()));
        }
        lex.corp_domains.extend(
            self.rules
                .iter()
                .filter_map(Rule::domain_host)
                .map(str::to_ascii_lowercase),
        );
        for d in &self.corp.domains {
            lex.corp_domains
                .insert(d.trim().trim_start_matches('.').to_lowercase());
        }
        for r in self.rules.iter().filter(|r| !r.disabled) {
            if r.action == RuleAction::Keep
                && let Some(v) = &r.value
                && !v.is_empty()
                && v.chars().all(char::is_alphanumeric)
            {
                lex.words.insert(v.to_lowercase());
            }
        }
        lex
    }
}

/// Правила одного контура.
#[derive(Clone, Debug)]
pub struct ScopedRules {
    pub scope: Scope,
    pub file: RuleFile,
}

impl ScopedRules {
    pub fn lexicon(&self) -> Lexicon {
        self.lexicon_except(&self.file.disabled_public_packs)
    }

    pub fn lexicon_except(&self, disabled: &[PublicPack]) -> Lexicon {
        let mut lexicon = self.file.lexicon_except(disabled);
        if self.scope == Scope::Global
            && let Some(settings) = self.file.filename_exceptions.as_ref().filter(|s| s.enabled)
        {
            lexicon.filename_exception_extensions.extend(
                settings
                    .extensions
                    .iter()
                    .filter(|ext| FilenameExceptions::EXTENSIONS.contains(&ext.as_str()))
                    .cloned(),
            );
        }
        lexicon.reviewed_directories.extend(
            self.file
                .rules
                .iter()
                .filter(|r| !r.disabled)
                .filter_map(|r| r.directory_prefix(self.scope))
                .map(str::to_owned),
        );
        lexicon
    }
}

#[cfg(test)]
mod domain_tests {
    use super::domain_target;

    #[test]
    fn accepts_only_complete_dns_names_without_a_span() {
        assert_eq!(
            domain_target("NorthBridge.Example.", "", None),
            Some("NorthBridge.Example")
        );
        for invalid in ["https://corp.example", "127.0.0.1", "-a.example", "corp"] {
            assert_eq!(domain_target(invalid, "", None), None);
        }
    }

    #[test]
    fn completes_labels_only_at_a_verified_occurrence_with_a_visible_suffix() {
        let context = "Сервис /Corp.Example/log";
        let start = context.find("Corp").unwrap();
        let span = Some([start, start + 4]);
        assert_eq!(domain_target("corp", context, span), Some("Corp.Example"));
        assert_eq!(domain_target("else", context, span), None);
        assert_eq!(domain_target("corp", "ecorp.example/", Some([1, 5])), None);
        assert_eq!(
            domain_target("corp", "corporate.example/", Some([0, 4])),
            None
        );
        assert_eq!(domain_target("corp", "corp.examp", Some([0, 4])), None);
    }
}
