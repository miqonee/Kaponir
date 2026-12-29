//! Resolve a saved finding against the same literal, template and regex matcher as the proxy.
use crate::RuleSet;
use kaponir_core::{
    AnalyzeCtx, Candidate, Engine, Input, Lexicon, Origin, Polarity, Recognizer, rules::ScopedRules,
};
use kaponir_core::{
    Scope,
    rules::{MatchType, PublicPack, RuleAction},
};
use kaponir_recognizers::RulesRecognizer;
use kaponir_vault::JournalRow;
use serde::Serialize;
use serde_json::{Value, json};

/// An effective rule and its address. Serialize the existing descriptor only at
/// the presentation boundary. Decisions depend on the typed action and scope.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct RuleMatch {
    pub id: Option<String>,
    pub scope: Scope,
    pub action: RuleAction,
    pub kind: String,
    value: Option<String>,
    #[serde(flatten)]
    source: Source,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
enum Source {
    Domain {
        domain: String,
    },
    Pattern {
        index: usize,
        match_type: MatchType,
        literal: bool,
        path_prefix: Option<String>,
    },
}

impl RuleMatch {
    fn path_prefix(&self) -> Option<&str> {
        match &self.source {
            Source::Pattern { path_prefix, .. } => path_prefix.as_deref(),
            _ => None,
        }
    }
}

pub(crate) enum Coverage<'a> {
    None,
    Matched(&'a RuleMatch),
    Unmatched(&'a RuleMatch),
    Published(PublicPack),
    Structural,
}

enum Structure {
    Tokenized,
    Component(std::ops::Range<usize>),
}

pub(crate) struct ActiveRules {
    codec: kaponir_core::TokenCodec,
    effect_dist_paths: bool,
    public_files: std::collections::HashMap<&'static str, PublicPack>,
    domains: std::collections::HashMap<String, RuleMatch>,
    matcher: RulesRecognizer,
    rules: Vec<RuleMatch>,
}

fn matching_text<'a>(
    value: &'a str,
    context: &'a str,
    span: Option<[usize; 2]>,
) -> (&'a str, Option<[usize; 2]>, bool) {
    let recorded = span.filter(|[start, end]| {
        context.get(*start..*end).is_some_and(|surface| {
            surface == value
                || surface.to_lowercase() == value.to_lowercase()
                || surface == value.replace(['\r', '\n'], " ")
        })
    });
    let has_excerpt = recorded.is_some() || context.contains(value);
    (
        if has_excerpt { context } else { value },
        recorded,
        has_excerpt,
    )
}

/// A journal row aggregates by kind and value and keeps only its latest excerpt.
pub(crate) fn detector_context(
    count: Option<i64>,
    text: &str,
    span: Option<[usize; 2]>,
) -> (&str, Option<[usize; 2]>) {
    if count == Some(1) {
        (text, span)
    } else {
        ("", None)
    }
}

impl ActiveRules {
    pub(crate) fn new(sets: Vec<RuleSet>) -> anyhow::Result<Self> {
        Self::with_codec(sets, &kaponir_core::TokenCodec::default())
    }
    pub(crate) fn with_codec(
        sets: Vec<RuleSet>,
        codec: &kaponir_core::TokenCodec,
    ) -> anyhow::Result<Self> {
        let mut rules = Vec::new();
        let mut scoped = Vec::with_capacity(sets.len());
        let effect_dist_paths =
            PublicPack::EffectDistPathsV2.enabled(sets.iter().map(|set| (set.scope, &set.file)));
        let mut public_files = std::collections::HashMap::new();
        for pack in [PublicPack::EffectTypesV1, PublicPack::EffectNestedTypesV1] {
            if pack.enabled(sets.iter().map(|set| (set.scope, &set.file))) {
                public_files.extend(pack.entries().iter().map(|&file| (file, pack)));
            }
        }
        let mut domains = std::collections::HashMap::new();
        for set in sets {
            for name in &set.file.corp.domains {
                let domain = name.trim_matches('.').to_ascii_lowercase();
                domains.entry(domain.clone()).or_insert_with(|| RuleMatch {
                    id: set.file.corp.domain_rule_ids.get(&domain).cloned(),
                    value: Some(name.clone()),
                    kind: "DOM".into(),
                    action: RuleAction::Mask,
                    scope: set.scope,
                    source: Source::Domain {
                        domain: name.clone(),
                    },
                });
            }
            for (index, rule) in set
                .file
                .rules
                .iter()
                .enumerate()
                .filter(|(_, r)| !r.disabled)
            {
                let descriptor = RuleMatch {
                    id: Some(rule.id.clone()),
                    scope: set.scope,
                    action: rule.action,
                    kind: rule.kind.clone(),
                    value: rule.value.clone(),
                    source: Source::Pattern {
                        index,
                        match_type: rule.match_type,
                        literal: rule.value.is_some() && rule.match_type == MatchType::Literal,
                        path_prefix: rule.directory_prefix(set.scope).map(str::to_owned),
                    },
                };
                if let Some(host) = rule.domain_host() {
                    domains
                        .entry(host.to_ascii_lowercase())
                        .or_insert_with(|| descriptor.clone());
                }
                rules.push(descriptor);
            }
            scoped.push(ScopedRules {
                scope: set.scope,
                file: set.file,
            });
        }
        Ok(Self {
            codec: codec.clone(),
            effect_dist_paths,
            public_files,
            domains,
            matcher: RulesRecognizer::with_rule_indices(&scoped)?,
            rules,
        })
    }

    pub(crate) fn covering(
        &self,
        value: &str,
        context: &str,
        span: Option<[usize; 2]>,
        protected: bool,
    ) -> Option<&RuleMatch> {
        self.covering_finding(value, context, span, protected, "")
    }

    fn rule_for(&self, candidate: &Candidate) -> Option<&RuleMatch> {
        match &candidate.origin {
            Origin::Rule { id, .. } => self.rules.get(id.parse::<usize>().ok()?),
            _ => None,
        }
    }

    fn candidates(
        &self,
        text: &str,
        has_excerpt: bool,
        protected: bool,
        kind: &str,
    ) -> Vec<Candidate> {
        let mut candidates = Vec::new();
        self.matcher.analyze(
            &Input::text(text),
            &AnalyzeCtx {
                codec: &self.codec,
                ..AnalyzeCtx::new(&Lexicon::default())
            },
            &mut candidates,
        );
        candidates.retain(|c| {
            (has_excerpt
                || self.rule_for(c).is_some_and(|r| {
                    matches!(r.source, Source::Pattern { literal: true, .. })
                        || (kind == "PATH" && r.path_prefix().is_some())
                }))
                && (c.polarity != Polarity::Keep || !protected || c.origin.is_enforced())
        });
        candidates
    }

    pub(crate) fn covering_finding(
        &self,
        value: &str,
        context: &str,
        span: Option<[usize; 2]>,
        protected: bool,
        kind: &str,
    ) -> Option<&RuleMatch> {
        self.covering_pattern(value, context, span, protected, kind)
            .or_else(|| {
                if kind != "DOM" || protected || self.domains.is_empty() {
                    return None;
                }
                let host =
                    kaponir_core::rules::domain_target(value, context, span)?.to_ascii_lowercase();
                let mut suffix = host.as_str();
                loop {
                    if let Some(rule) = self.domains.get(suffix) {
                        return Some(rule);
                    }
                    suffix = suffix.split_once('.')?.1;
                }
            })
    }

    fn covering_pattern(
        &self,
        value: &str,
        context: &str,
        span: Option<[usize; 2]>,
        protected: bool,
        kind: &str,
    ) -> Option<&RuleMatch> {
        if self.rules.is_empty() || value.is_empty() {
            return None;
        }
        let (text, recorded, has_excerpt) = matching_text(value, context, span);
        let effective =
            Engine::resolve_rule_matches(self.candidates(text, has_excerpt, protected, kind));
        let at = |start: usize, end: usize| {
            let mut masks = effective
                .iter()
                .filter(|c| c.polarity == Polarity::Mask && c.start < end && start < c.end)
                .peekable();
            if masks.peek().is_some() {
                return masks.find_map(|mask| {
                    let rule = self.rule_for(mask)?;
                    let directory = kind == "PATH"
                        && mask.start == start
                        && rule.path_prefix().is_some_and(|p| {
                            super::path_prefixes::directories(value).contains(&p)
                                && mask.end == start + p.len() - 1
                                && mask.end < end
                        });
                    (mask.start <= start && end <= mask.end || directory).then_some(rule)
                });
            }
            let keep = effective
                .iter()
                .filter(|c| c.polarity == Polarity::Keep && c.start <= start && end <= c.end)
                .max_by_key(|c| (c.origin.rank(), c.len()))?;
            self.rule_for(keep)
        };
        if let Some([start, end]) = recorded {
            return at(start, end);
        }
        // Older vaults have excerpts without offsets. Do not assume which duplicate was meant.
        let mut hits = text.match_indices(value);
        let (first, _) = hits.next()?;
        let rule = at(first, first + value.len())?;
        hits.all(|(pos, _)| at(pos, pos + value.len()) == Some(rule))
            .then_some(rule)
    }

    // An existing rule is a conflict only if the proposed directory matched before precedence.
    pub(crate) fn directory_conflict(
        &self,
        item: &Value,
        directory_id: &str,
        prefix: &str,
    ) -> Option<Value> {
        let value = item["value"].as_str()?;
        let (text, recorded, has_excerpt) = matching_text(
            value,
            item["context"].as_str().unwrap_or_default(),
            serde_json::from_value(item["context_span"].clone()).ok(),
        );
        let candidates = self.candidates(text, has_excerpt, false, "PATH");
        let effective = Engine::resolve_rule_matches(candidates.clone());
        let starts = recorded
            .map(|[start, _]| vec![start])
            .unwrap_or_else(|| text.match_indices(value).map(|(start, _)| start).collect());
        for start in starts {
            let end = start + prefix.len() - 1;
            let proposed = candidates.iter().find(|c| {
                c.start == start
                    && c.end == end
                    && self.rule_for(c).is_some_and(|r| {
                        r.id.as_deref() == Some(directory_id) && r.path_prefix() == Some(prefix)
                    })
            })?;
            if effective
                .iter()
                .any(|c| c.origin == proposed.origin && c.start == start && c.end == end)
            {
                continue;
            }
            let blocker = effective
                .iter()
                .filter(|c| match c.polarity {
                    Polarity::Keep => {
                        c.start <= start
                            && end <= c.end
                            && c.origin.rank() >= proposed.origin.rank()
                    }
                    Polarity::Mask => {
                        c.start < end && start < c.end && !proposed.covers_directory_domain(c)
                    }
                })
                .max_by_key(|c| (c.polarity == Polarity::Keep, c.origin.rank(), c.len()))?;
            return Some(json!({
                "rule":self.rule_for(blocker)?, "matched":text.get(blocker.start..blocker.end)?
            }));
        }
        None
    }

    // The draft excerpt can be truncated. Require the complete filename, a
    // following delimiter, and a verified UTF-8 range pointing to its stem.
    pub(crate) fn published_detector_type(
        &self,
        kind: &str,
        value: &str,
        text: &str,
        span: Option<[usize; 2]>,
        protected: bool,
    ) -> Option<PublicPack> {
        if protected || !matches!(kind, "PROJ" | "PATH") {
            return None;
        }
        let [a, b] = span?;
        if value.is_empty() || value.contains(['/', '\\']) || text.get(a..b)? != value {
            return None;
        }
        if self.effect_dist_paths {
            // Do not infer an exception from a truncated path or from
            // the same spelling at a different occurrence in the excerpt.
            let delimiter = |c: char| c.is_whitespace() || "\"'`([{)]}<>".contains(c);
            let left = text[..a]
                .char_indices()
                .rev()
                .find(|&(_, c)| delimiter(c))
                .map(|(i, c)| i + c.len_utf8())
                .unwrap_or(0);
            if let Some(right) = text[b..].find(delimiter) {
                let right = b + right;
                let path = &text[left..right];
                for sep in ['/', '\\'] {
                    let component_start = a == left || text[..a].ends_with(sep);
                    let component_end = b == right
                        || text[b..right].starts_with(sep)
                        || text[b..right].starts_with('.') && !text[b..right].contains(sep);
                    if component_start
                        && component_end
                        && kaponir_core::rules::effect_dist_offset(path, sep)
                            .is_some_and(|start| left + start <= a)
                    {
                        return Some(PublicPack::EffectDistPathsV2);
                    }
                }
            }
        }
        if self.public_files.is_empty() {
            return None;
        }
        let after = text[b..].strip_prefix(".d.ts")?.chars().next()?;
        if !(after.is_whitespace() || matches!(after, '"' | '\'' | '`')) {
            return None;
        }
        for (marker, sep) in [("node_modules/", '/'), (r"node_modules\", '\\')] {
            let Some((before, parent)) = text[..a].rsplit_once(marker) else {
                continue;
            };
            if !(before.is_empty()
                || before.ends_with(sep)
                || before.ends_with(char::is_whitespace))
                || !parent.ends_with(sep)
                || parent.contains(if sep == '/' { '\\' } else { '/' })
            {
                continue;
            }
            let file = format!("{}{value}.d.ts", parent.replace(sep, "/"));
            if let Some(pack) = self.public_files.get(file.as_str()) {
                return Some(*pack);
            }
        }
        None
    }

    pub(crate) fn prefix(&self) -> &str {
        self.codec.prefix()
    }

    fn structure(
        &self,
        value: &str,
        text: &str,
        span: Option<[usize; 2]>,
        kind: &str,
        window: usize,
    ) -> Option<Structure> {
        use kaponir_core::mail::{Field, Target};
        let [a, b] = span?;
        if text.get(a..b) != Some(value) {
            return None;
        }
        match Field::new(text, &self.codec).target(a, b, kind) {
            Target::Tokenized => Some(Structure::Tokenized),
            Target::Email(range) if range.start != a || range.end != b || kind != "EMAIL" => {
                // A clipped preview must not broaden a disposition to a different address.
                if (range.start == 0 && a >= window)
                    || (range.end == text.len() && text.len() - b >= window.saturating_sub(3))
                {
                    return None;
                }
                Some(Structure::Component(range))
            }
            _ => None,
        }
    }

    fn assess(
        &self,
        value: &str,
        text: &str,
        span: Option<[usize; 2]>,
        protected: bool,
        kind: &str,
        detector: bool,
    ) -> Coverage<'_> {
        if let Some(rule) = self.covering_finding(value, text, span, protected, kind) {
            Coverage::Matched(rule)
        } else if detector
            && let Some(pack) = self.published_detector_type(kind, value, text, span, protected)
        {
            Coverage::Published(pack)
        } else if let Some(rule) = self.covering(value, "", None, protected) {
            Coverage::Unmatched(rule)
        } else {
            Coverage::None
        }
    }

    pub(crate) fn detector(&self, row: &JournalRow) -> Coverage<'_> {
        let (text, span) = detector_context(Some(row.count), &row.context, row.context_span);
        let protected = row.category == "credential";
        if !protected
            && self
                .structure(&row.value, text, span, &row.kind, 60)
                .is_some()
        {
            return Coverage::Structural;
        }
        self.assess(
            &row.value,
            text,
            span,
            protected || row.kind == "SECRET",
            &row.kind,
            true,
        )
    }

    fn structural_target(&self, item: &mut Value) {
        let detector = item["origin"] == "detector";
        if !matches!(item["state"].as_str(), Some("open" | "pending"))
            || item["protected"] == true
            || !item["review_evidence"].is_null()
            || detector && item["count"] != 1
        {
            return;
        }
        let text = item["context"]
            .as_str()
            .or(item["quote"].as_str())
            .unwrap_or_default();
        let kind = item["kind"].as_str().unwrap_or_default();
        let value = item["value"].as_str().unwrap_or_default();
        let span = serde_json::from_value(item["context_span"].clone()).ok();
        match self.structure(value, text, span, kind, if detector { 60 } else { 96 }) {
            Some(Structure::Tokenized) => {
                item["state"] = json!("covered");
                item["structure"] = json!("tokenized");
            }
            Some(Structure::Component(range)) => {
                let address = text[range.clone()].to_owned();
                item["original_component"] = json!({"value":item["value"],"kind":item["kind"],"context_span":item["context_span"]});
                item["structure"] = json!("email_component");
                item["value"] = json!(address);
                item["kind"] = json!("EMAIL");
                item["scope"] = json!(kaponir_core::s1::default_scope_for_kind("EMAIL"));
                item["context_span"] = json!([range.start, range.end]);
            }
            None => {}
        }
    }

    pub(crate) fn project(&self, item: &mut Value) {
        self.structural_target(item);
        if item["structure"] == "tokenized" {
            return;
        }
        let previous_conflict = item["state"] == "conflict" && item["reason"] == "existing_rule";
        let protected = item["protected"] == true || item["kind"] == "SECRET";
        let value = item["value"].as_str().unwrap_or_default();
        let kind = item["kind"].as_str().unwrap_or_default();
        let mut text = item["context"]
            .as_str()
            .or(item["quote"].as_str())
            .unwrap_or_default();
        let mut span = serde_json::from_value(item["context_span"].clone()).ok();
        if item["origin"] == "detector" {
            (text, span) = detector_context(item["count"].as_i64(), text, span);
        }
        let pending = matches!(item["state"].as_str(), Some("open" | "pending"));
        match self.assess(
            value,
            text,
            span,
            protected,
            kind,
            pending && item["origin"] == "detector",
        ) {
            Coverage::Matched(rule) => {
                item["document_rule"] = json!(rule);
                if previous_conflict || pending {
                    item["state"] = json!("covered");
                }
            }
            Coverage::Published(pack) => {
                item["public_pack"] = json!(pack);
                item["state"] = json!("covered");
            }
            other => {
                if previous_conflict {
                    item["state"] = json!("pending");
                    item["reason"] = json!("");
                }
                if (previous_conflict || pending)
                    && let Coverage::Unmatched(literal) = other
                {
                    item["unmatched_rule"] = json!(literal);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kaponir_core::{
        Scope,
        rules::{Rule, RuleAction, RuleFile},
    };

    fn set(scope: Scope, rules: Vec<Rule>) -> RuleSet {
        RuleSet {
            scope,
            file: RuleFile {
                rules,
                ..Default::default()
            },
            location: String::new(),
        }
    }

    #[test]
    fn component_coverage_is_bound_to_the_actual_address() {
        let active = ActiveRules::new(vec![set(
            Scope::Personal,
            vec![Rule {
                kind: "EMAIL".into(),
                value: Some("@example.net".into()),
                match_type: kaponir_core::rules::MatchType::Email,
                ..Default::default()
            }],
        )])
        .unwrap();
        let text = "monitor@example.net monitor ANON_PROJ_242@example.net";
        let row = |a, b, k| json!({"kind":k,"state":"pending","origin":"learning","context":text,"context_span":[a,b],"value":&text[a..b]});
        let mut user = row(0_usize, 7_usize, "USER");
        let mut host = row(8, 19, "HOST");
        let before = crate::dataset::finding_id(&host);
        let mut separate = row(20, 27, "USER");
        let mut mixed = row(28, text.len(), "EMAIL");
        for item in [&mut user, &mut host, &mut separate, &mut mixed] {
            active.project(item);
        }
        assert_eq!(crate::dataset::finding_id(&host), before);
        for i in [user, host] {
            assert_eq!(i["value"], "monitor@example.net");
            assert_eq!(i["state"], "covered");
            assert_eq!(i["document_rule"]["match_type"], "email");
        }
        assert_eq!(separate["state"], "pending");
        assert_eq!(mixed["structure"], "tokenized");
        let mut ambiguous = row(0, 7, "USER");
        ambiguous["context_span"] = Value::Null;
        active.project(&mut ambiguous);
        assert!(ambiguous["structure"].is_null());
        let mut kept = row(8, 19, "HOST");
        kept["state"] = json!("kept");
        active.project(&mut kept);
        assert_eq!(kept["value"], "example.net");
    }

    #[test]
    fn published_type_covers_only_the_anchored_detector_finding() {
        let mut scope = set(Scope::Team, Vec::new());
        scope.file.public_packs.push(PublicPack::EffectDistPathsV2);
        let active = ActiveRules::new(vec![scope]).unwrap();
        let text = "путь /node_modules/effect/dist/Deferred.d.ts and Deferred";
        let row = |start: usize| json!({"value":"Deferred","context":text,"context_span":[start,start+8],"kind":"PROJ","origin":"detector","state":"open","count":1});
        let mut published = row(text.find("Deferred").unwrap());
        let mut private = row(text.rfind("Deferred").unwrap());
        let mut protected = published.clone();
        protected["protected"] = json!(true);
        active.project(&mut published);
        active.project(&mut private);
        active.project(&mut protected);
        assert_eq!(published["public_pack"], "effect-dist-paths-v2");
        assert_eq!(private["state"], "open");
        assert_eq!(protected["state"], "open");
    }

    #[test]
    fn a_public_last_example_cannot_clear_a_journal_aggregate() {
        let mut scope = set(Scope::Team, Vec::new());
        scope.file.public_packs.push(PublicPack::EffectDistPathsV2);
        let active = ActiveRules::new(vec![scope]).unwrap();
        let text = "путь /node_modules/effect/dist/internal/core.d.ts next";
        let a = text.find("core.d.ts").unwrap();
        for (count, expected) in [(Some(1), "covered"), (Some(2), "open"), (None, "open")] {
            let mut item = json!({"value":"core", "context":text, "context_span":[a,a+4],
                "origin":"detector","kind":"PROJ","state":"open","count":count});
            active.project(&mut item);
            assert_eq!(item["state"], expected);
        }
    }

    #[test]
    fn private_and_public_deferred_keep_the_real_journal_row_open() {
        use kaponir_core::{Category, Vault, Verdict, journal::JournalEntry};
        let mut scope = set(Scope::Team, Vec::new());
        scope.file.public_packs.push(PublicPack::EffectDistPathsV2);
        let rules = ActiveRules::new(vec![scope]).unwrap();
        let private = "/home/team/Deferred/config";
        let public = "/repo/node_modules/effect/dist/Deferred.d.ts next";
        for contexts in [[private, public], [public, private]] {
            let mut vault = kaponir_vault::SqliteVault::open_in_memory(&[17; 32]).unwrap();
            for text in contexts {
                let start = text.find("Deferred").unwrap();
                vault
                    .record(&JournalEntry {
                        kind: "PROJ".into(),
                        category: Category::Infra,
                        recognizer: "paths".into(),
                        value: "Deferred".into(),
                        shape: "x".into(),
                        context: text.into(),
                        context_span: Some([start, start + 8]),
                        probability: 0.6,
                        applied: Verdict::Keep,
                        evidence: vec![],
                    })
                    .unwrap();
            }
            let rows = vault.journal(Some("open"), 10).unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].count, 2);
            let mut item = crate::review::detector_item(&rows[0]).unwrap();
            rules.project(&mut item);
            assert_eq!(item["state"], "open");
            assert!(item["public_pack"].is_null());
        }
    }

    fn literal(value: &str) -> Rule {
        Rule {
            value: Some(value.into()),
            kind: "USER".into(),
            ..Default::default()
        }
    }

    #[test]
    fn detector_coverage_and_ui_agree_on_exact_missed_and_structural_occurrences() {
        use kaponir_core::{Category, Vault, journal::JournalEntry, score::Verdict};
        let rules = ActiveRules::new(vec![set(Scope::Team, vec![literal("monitor")])]).unwrap();
        for (text, label) in [
            ("inspect monitor", "matched"),
            ("premonitoring", "unmatched"),
            ("monitor@example.net", "structural"),
        ] {
            let at = text.find("monitor").unwrap();
            let mut vault = kaponir_vault::SqliteVault::open_in_memory(&[42; 32]).unwrap();
            vault
                .record(&JournalEntry {
                    kind: "USER".into(),
                    category: Category::Identity,
                    shape: "x".into(),
                    value: "monitor".into(),
                    recognizer: "fixture".into(),
                    context: text.into(),
                    context_span: Some([at, at + 7]),
                    evidence: vec![],
                    probability: 0.5,
                    applied: Verdict::Uncertain,
                })
                .unwrap();
            let row = vault.journal(Some("open"), 1).unwrap().pop().unwrap();
            let mut item = crate::review::detector_item(&row).unwrap();
            rules.project(&mut item);
            match (label, rules.detector(&row)) {
                ("matched", Coverage::Matched(rule)) => {
                    assert_eq!(item["document_rule"], json!(rule))
                }
                ("unmatched", Coverage::Unmatched(rule)) => {
                    assert_eq!(item["unmatched_rule"], json!(rule))
                }
                ("structural", Coverage::Structural) => {
                    assert_eq!(item["structure"], "email_component")
                }
                _ => panic!("expected {label} for {text}"),
            }
        }
    }

    #[test]
    fn full_value_and_effective_scope_determine_coverage_across_origins() {
        let mask = literal("M.Fixture");
        let keep = Rule {
            action: RuleAction::Keep,
            ..mask.clone()
        };
        let rules = ActiveRules::new(vec![
            set(Scope::Personal, vec![mask]),
            set(Scope::Team, vec![keep]),
        ])
        .unwrap();
        for (origin, state) in [
            ("detector", "open"),
            ("learning", "pending"),
            ("learning", "conflict"),
        ] {
            let mut row = json!({"origin":origin,"state":state,"reason":"existing_rule","kind":"PERSON","value":"m.fixture","context":"user m.fixture."});
            rules.project(&mut row);
            assert_eq!(row["state"], "covered");
            assert_eq!(row["document_rule"]["action"], "keep");
            assert_eq!(row["document_rule"]["scope"], "team");
        }
        assert!(
            rules
                .covering("m.fixture.io", "user m.fixture.io", None, false)
                .is_none()
        );
        assert_eq!(
            rules
                .covering("m.fixture", "user m.fixture.", None, true)
                .unwrap()
                .action,
            RuleAction::Mask
        );
        let rules = ActiveRules::new(vec![set(
            Scope::Team,
            vec![Rule {
                disabled: true,
                ..literal("m.fixture")
            }],
        )])
        .unwrap();
        let mut old = json!({"state":"conflict","reason":"existing_rule","value":"m.fixture"});
        rules.project(&mut old);
        assert_eq!(old["state"], "pending");
        old["state"] = json!("conflict");
        old["reason"] = json!("rule_was_edited");
        rules.project(&mut old);
        assert_eq!(old["state"], "conflict");
    }

    #[test]
    fn directory_conflict_requires_a_match_before_precedence() {
        let prefix = "/work/demo/";
        let value = "/work/demo/notes/report.txt";
        let directory = Rule::for_directory(prefix, Scope::Team).unwrap();
        let directory_id = directory.id.clone();
        for (action, pattern) in [(RuleAction::Mask, "demo"), (RuleAction::Keep, "/work/demo")] {
            let existing = Rule {
                id: "existing".into(),
                action,
                ..literal(pattern)
            };
            let rules = ActiveRules::new(vec![
                set(Scope::Global, vec![existing]),
                set(Scope::Team, vec![directory.clone()]),
            ])
            .unwrap();
            let row = json!({"value":value, "context":format!("Read {value}, then verify.")});
            let conflict = rules
                .directory_conflict(&row, &directory_id, prefix)
                .unwrap();
            assert_eq!(conflict["rule"]["id"], "existing");
            assert_eq!(conflict["rule"]["scope"], "global");
            assert_eq!(conflict["rule"]["action"], json!(action));
            assert_eq!(conflict["matched"], pattern);

            let nested = json!({"value":value, "context":format!("Read /var/lib{value}.")});
            assert!(
                rules
                    .directory_conflict(&nested, &directory_id, prefix)
                    .is_none()
            );
        }
    }

    #[test]
    fn enforced_domain_rule_still_blocks_a_home_directory() {
        let prefix = "/home/group.demo/alice/";
        let value = "/home/group.demo/alice/notes/report.txt";
        let directory = Rule::for_directory(prefix, Scope::Team).unwrap();
        let directory_id = directory.id.clone();
        let domain = Rule {
            id: "required-domain".into(),
            kind: "DOM".into(),
            enforced: true,
            ..literal("group.demo")
        };
        let rules = ActiveRules::new(vec![
            set(Scope::Global, vec![domain]),
            set(Scope::Team, vec![directory]),
        ])
        .unwrap();
        let context = format!("Read {value}, then verify.");
        assert!(
            rules
                .covering_finding(value, &context, None, false, "PATH")
                .is_none()
        );
        let row = json!({"value":value, "context":context});
        let conflict = rules
            .directory_conflict(&row, &directory_id, prefix)
            .unwrap();
        assert_eq!(conflict["rule"]["id"], "required-domain");
        assert_eq!(conflict["matched"], "group.demo");
    }

    #[test]
    fn separate_filename_mask_does_not_hide_directory_coverage() {
        let prefix = "/work/demo/";
        let value = "/work/demo/notes/private-name.txt";
        let directory = Rule::for_directory(prefix, Scope::Team).unwrap();
        let rules = ActiveRules::new(vec![set(
            Scope::Team,
            vec![literal("private-name"), directory],
        )])
        .unwrap();
        let text = format!("Read {value}, then verify.");
        let start = text.find(value).unwrap();
        let rule = rules
            .covering_finding(
                value,
                &text,
                Some([start, start + value.len()]),
                false,
                "PATH",
            )
            .unwrap();
        assert_eq!(rule.path_prefix(), Some(prefix));
    }

    #[test]
    fn captures_case_and_byte_offsets_resolve_the_actual_occurrence() {
        let capture = Rule {
            regex: Some("user=(X42)".into()),
            case_sensitive: true,
            ..Default::default()
        };
        let template = Rule {
            template: Some("{env}-{SVC}-{num}".into()),
            ..Default::default()
        };
        let rules = ActiveRules::new(vec![set(Scope::Team, vec![capture, template])]).unwrap();
        let text = "я user=X42, public=X42";
        let first = text.find("X42").unwrap();
        let second = text.rfind("X42").unwrap();
        assert!(rules.covering("X42", text, None, false).is_none());
        assert!(
            rules
                .covering("X42", text, Some([first, first + 3]), false)
                .is_some()
        );
        assert!(
            rules
                .covering("X42", text, Some([second, second + 3]), false)
                .is_none()
        );
        assert!(rules.covering("x42", "user=x42", None, false).is_none());
        assert!(rules.covering("X42", "", None, false).is_none());
        assert!(
            rules
                .covering("orchid", "pod prod-orchid-123", None, false)
                .is_some()
        );
        assert!(
            rules
                .covering("orchid", "plain orchid", None, false)
                .is_none()
        );
    }
}
