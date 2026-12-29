//! Inspect journal rows and apply manual or automatic review decisions.
use super::*;
use kaponir_proxy::{
    RuleChange, RuleSet,
    decisions::{self, Effect},
};

pub(super) fn review(home: &Home, action: Option<ReviewCmd>, list: ReviewList) -> Result<ExitCode> {
    let vault = open_vault(home)?;
    if list.auto || list.auto_save {
        return review_auto(home, &vault, list.auto_save, 0.85, list.json);
    }
    let Some(action) = action else {
        return review_list(&vault, &list);
    };
    match action {
        ReviewCmd::Auto { save, threshold } => {
            return review_auto(home, &vault, save, threshold, list.json);
        }
        ReviewCmd::Mask { sel, kind, scope } => {
            let mut rows = select(&vault, &sel)?;
            decisions::pending_rules(&mut rows, RuleAction::Mask, kind.as_deref(), || {
                home.scope_file(scope)
            })?;
            if rows.is_empty() {
                return Ok(ExitCode::SUCCESS);
            }
            let mut masks = Vec::new();
            let mut domains = Vec::new();
            for row in &rows {
                let rule = row.mask_rule(kind.as_deref());
                let domain =
                    if rule.kind == "DOM" {
                        Some(row.domain_target().ok_or_else(|| {
                            anyhow!("Укажите полный домен для записи #{}", row.id)
                        })?)
                    } else {
                        None
                    };
                if let Some(host) = domain {
                    domains.push(host.to_ascii_lowercase());
                } else {
                    masks.push(rule);
                }
            }
            let p = home.decide(
                &vault,
                scope,
                None,
                RuleChange::Extend {
                    rules: masks,
                    domains: &domains,
                },
                Effect::journal(&rows, "masked")?,
            )?;
            for r in &rows {
                eprintln!("#{}: always mask `{}` → {}", r.id, r.value, p.display());
            }
            let _ = kaponir_cli::s1::auto_train(home);
        }
        ReviewCmd::Keep { sel, scope } => {
            let mut rows = select(&vault, &sel)?;
            decisions::pending_rules(&mut rows, RuleAction::Keep, None, || home.scope_file(scope))?;
            if rows.is_empty() {
                return Ok(ExitCode::SUCCESS);
            }
            let p = home.decide(
                &vault,
                scope,
                None,
                RuleChange::Extend {
                    rules: rows.iter().map(|r| r.keep_rule()).collect(),
                    domains: &[],
                },
                Effect::journal(&rows, "kept")?,
            )?;
            for r in &rows {
                eprintln!("#{}: never mask `{}` → {}", r.id, r.value, p.display());
            }
            let _ = kaponir_cli::s1::auto_train(home);
        }
        ReviewCmd::Template { template, scope } => {
            let (re, _) = kaponir_recognizers::rules::compile_template(&template)
                .map_err(|e| anyhow!("template: {e}"))?;
            let re = regex::RegexBuilder::new(&format!("^(?:{re})$"))
                .case_insensitive(true)
                .build()?;
            let rule = Rule {
                template: Some(template.clone()),
                note: "kaponir review template".into(),
                ..Rule::default()
            };
            let mut rows = vault.journal(Some("open"), usize::MAX >> 1)?;
            rows.retain(|r| r.covered_by(|w| re.is_match(w)));
            let closed = rows.len();
            let effect = Effect::journal(&rows, "masked")?;
            let file = home.scope_file(scope)?;
            if decisions::has_template(&file, &rule) {
                effect.save(&vault)?;
            } else {
                let revision = RuleSet::file_revision(&file)?;
                let p = home.decide(
                    &vault,
                    scope,
                    Some(&revision),
                    RuleChange::add(rule),
                    effect,
                )?;
                eprintln!("template `{template}` → {}", p.display());
            }
            eprintln!(
                "closed {closed} journal entr{}",
                if closed == 1 { "y" } else { "ies" }
            );
        }
        ReviewCmd::Dismiss { sel } => {
            let mut rows = select(&vault, &sel)?;
            decisions::only_open(&mut rows, "dismissed")?;
            if rows.is_empty() {
                return Ok(ExitCode::SUCCESS);
            }
            Effect::journal(&rows, "dismissed")?.save(&vault)?;
            for r in rows {
                eprintln!("#{}: dismissed", r.id);
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn review_auto(
    home: &Home,
    vault: &SqliteVault,
    auto_save: bool,
    threshold: f32,
    as_json: bool,
) -> Result<ExitCode> {
    use kaponir_core::s1::{CandidateView, Disclosure, classify_from_score, features};
    let rows = vault.journal(Some("open"), 500)?;
    if rows.is_empty() {
        if as_json {
            println!("{{\"items\":[],\"auto_saved\":0,\"total\":0}}");
        } else {
            eprintln!("nothing to review");
        }
        return Ok(ExitCode::SUCCESS);
    }
    let (_, eng) = engine(home)?;
    let lex = eng.lexicon();
    let views: Vec<CandidateView> = rows
        .iter()
        .map(|r| {
            let cat =
                serde_json::from_value(serde_json::json!(r.category)).unwrap_or(Category::Custom);
            let disc = eng
                .s1_config()
                .map_or(Disclosure::L0, |s| s.provider.max_disclosure());
            let disc = if cat == Category::Credential {
                Disclosure::L0
            } else {
                disc
            };
            CandidateView {
                features: features(&r.value, lex.is_word(&r.value)),
                kind: r.kind.clone(),
                category: cat,
                recognizer: r.recognizer.clone(),
                surface: (disc >= Disclosure::L1).then(|| r.value.clone()),
                context: (disc >= Disclosure::L2).then(|| r.context.clone()),
            }
        })
        .collect();
    let fallback = || {
        rows.iter()
            .zip(&views)
            .map(|(r, v)| classify_from_score(v, r.probability as f32, "heuristic"))
            .collect::<Vec<_>>()
    };
    let classifications = eng
        .s1_config()
        .and_then(|s| {
            s.provider
                .classify(&views, &kaponir_core::s1::disclosure_profile(&s.profile))
                .ok()
        })
        .filter(|c| c.len() == rows.len())
        .unwrap_or_else(fallback);

    let mut auto_saved = 0usize;
    let mut items = Vec::with_capacity(rows.len());
    let mut seen = std::collections::HashSet::new();
    let threshold = threshold.clamp(0.5, 0.99);
    for (r, cls) in rows.iter().zip(classifications) {
        let mut saved_this = false;
        if auto_save
            && cls.source != "heuristic"
            && cls.confidence.is_finite()
            && cls.confidence >= threshold
        {
            let mask = cls.action == kaponir_core::rules::RuleAction::Mask;
            let status = if mask { "masked" } else { "kept" };
            let effect = Effect::journal(std::slice::from_ref(r), status)?;
            let key = (cls.scope, r.value.clone());
            if mask && cls.kind.eq_ignore_ascii_case("DOM") {
                saved_this = r.domain_target().is_some_and(|host| {
                    home.decide(
                        vault,
                        cls.scope,
                        None,
                        RuleChange::Extend {
                            rules: Vec::new(),
                            domains: &[host.to_ascii_lowercase()],
                        },
                        effect,
                    )
                    .is_ok()
                });
            } else if seen.contains(&key) {
                effect.save(vault)?;
                saved_this = true;
            } else {
                let rule = if mask {
                    r.mask_rule(Some(&cls.kind))
                } else {
                    r.keep_rule()
                };
                if home
                    .decide(vault, cls.scope, None, RuleChange::add(rule), effect)
                    .is_ok()
                {
                    seen.insert(key);
                    saved_this = true;
                }
            }
            if saved_this {
                auto_saved += 1;
            }
        }
        if !as_json {
            println!(
                "#{:<5} {:<6} -> {:<10} scope={:<8} conf={:.0}%{}  {}",
                r.id,
                if cls.action == kaponir_core::rules::RuleAction::Mask {
                    "MASK"
                } else {
                    "KEEP"
                },
                cls.kind,
                cls.scope.as_str(),
                cls.confidence * 100.0,
                if saved_this { " [SAVED]" } else { "" },
                ellipsize(&r.value, 50)
            );
        }
        items.push(serde_json::json!({
            "id": r.id,
            "value": r.value,
            "action": if cls.action == kaponir_core::rules::RuleAction::Mask { "mask" } else { "keep" },
            "kind": cls.kind,
            "scope": cls.scope,
            "confidence": cls.confidence,
            "auto_saved": saved_this,
        }));
    }
    if auto_saved > 0 {
        let _ = kaponir_cli::s1::auto_train(home);
    }
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "items": items,
                "auto_saved": auto_saved,
                "total": rows.len(),
            }))?
        );
    } else {
        eprintln!(
            "\nКлассифицировано записей: {}, автоматически сохранено правил (>={:.0}%): {}",
            rows.len(),
            threshold * 100.0,
            auto_saved
        );
    }
    Ok(ExitCode::SUCCESS)
}

fn select(vault: &SqliteVault, sel: &Selection) -> Result<Vec<JournalRow>> {
    if sel.ids.is_empty() && sel.shape.is_none() {
        bail!("specify journal ids or --shape");
    }
    let all = vault.journal(None, usize::MAX >> 1)?;
    let mut out = Vec::new();
    for id in &sel.ids {
        let r = all
            .iter()
            .find(|r| r.id == *id)
            .ok_or_else(|| anyhow!("no journal entry #{id}"))?;
        out.push(r.clone());
    }
    if let Some(shape) = &sel.shape {
        let before = out.len();
        out.extend(
            all.iter()
                .filter(|r| r.status == "open" && &r.shape == shape && !sel.ids.contains(&r.id))
                .cloned(),
        );
        if out.len() == before && sel.ids.is_empty() {
            bail!("no open journal entries with shape `{shape}`");
        }
    }
    Ok(out)
}

fn review_list(vault: &SqliteVault, list: &ReviewList) -> Result<ExitCode> {
    let status = (list.status != "all").then_some(list.status.as_str());
    let rows = vault.journal(status, list.limit)?;
    if list.json {
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(ExitCode::SUCCESS);
    }
    if rows.is_empty() {
        eprintln!("nothing to review");
        return Ok(ExitCode::SUCCESS);
    }
    if list.group {
        let mut groups: BTreeMap<(String, String), Vec<&JournalRow>> = BTreeMap::new();
        for r in &rows {
            groups
                .entry((r.kind.clone(), r.shape.clone()))
                .or_default()
                .push(r);
        }
        let mut groups: Vec<_> = groups.into_iter().collect();
        groups.sort_by_key(|(_, v)| std::cmp::Reverse(v.iter().map(|r| r.count).sum::<i64>()));
        for ((kind, shape), v) in groups {
            let total: i64 = v.iter().map(|r| r.count).sum();
            let sample: Vec<&str> = v.iter().take(6).map(|r| r.value.as_str()).collect();
            println!(
                "{kind:<10} shape {shape:<16} {} value(s), seen {total}×: {}",
                v.len(),
                sample.join(", ")
            );
            println!(
                "           kaponir review mask --shape '{shape}' [--kind {kind}]   |   kaponir review keep --shape '{shape}'"
            );
        }
        return Ok(ExitCode::SUCCESS);
    }
    for r in &rows {
        let verdict_note = if r.verdict == "uncertain" {
            format!(
                "Спорно (p={:.2}, политика uncertain={})",
                r.probability, r.applied
            )
        } else {
            format!("{} (p={:.2})", r.applied, r.probability)
        };
        println!(
            "#{:<5} ×{:<4} {:<10} {:<40} [scope: {}] {:<14} {}",
            r.id,
            r.count,
            r.kind,
            verdict_note,
            r.recommended_scope.as_str(),
            r.recognizer,
            ellipsize(&r.value, 60)
        );
        println!("        {}", ellipsize(&r.context, 110));
    }
    println!(
        "\nkaponir review mask <id>… [--kind K] [--scope team] | keep <id>… | auto [--save] | template '<tpl>' | dismiss <id>…  (--group to cluster)"
    );
    Ok(ExitCode::SUCCESS)
}
