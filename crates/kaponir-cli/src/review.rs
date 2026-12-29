//! Standalone command parsing and rendering for the shared journal service.
use super::*;
use kaponir_proxy::decisions::journal::{
    Action, Decision, Journal, MissingDomain, automatic::Policy,
};

pub(super) fn review(home: &Home, action: Option<ReviewCmd>, list: ReviewList) -> Result<ExitCode> {
    let vault = open_vault(home)?;
    let control = kaponir_cli::HomeControl {
        home: Home::new(home.dir.clone()),
    };
    let journal = Journal::local(&control, &vault);
    journal.reconcile_coverage()?;
    if list.auto || list.auto_save {
        return review_auto(home, &journal, list.auto_save, 0.85, list.json);
    }
    let Some(action) = action else {
        return review_list(&vault, &list);
    };
    let (sel, action, scope, kind) = match action {
        ReviewCmd::Auto { save, threshold } => {
            return review_auto(home, &journal, save, threshold, list.json);
        }
        ReviewCmd::Template { template, scope } => {
            let report = journal.apply_template(scope, &template, "kaponir review template")?;
            if list.json {
                println!("{}", serde_json::to_string(&report)?);
                return Ok(ExitCode::SUCCESS);
            }
            let closed = report.closed;
            for skip in &report.skipped {
                eprintln!("#{}: skipped ({})", skip.id, skip.reason);
            }
            if report.added {
                eprintln!(
                    "template `{template}` → {}",
                    home.rules_path(scope).display()
                );
            }
            eprintln!(
                "closed {closed} journal entr{}",
                if closed == 1 { "y" } else { "ies" }
            );
            return Ok(ExitCode::SUCCESS);
        }
        ReviewCmd::Mask { sel, kind, scope } => (sel, Action::Mask, scope, kind),
        ReviewCmd::Keep { sel, scope } => (sel, Action::Keep, scope, None),
        ReviewCmd::Dismiss { sel } => (sel, Action::Dismiss, Scope::Personal, None),
    };
    if sel.ids.is_empty() && sel.shape.is_none() {
        bail!("specify journal ids or --shape");
    }
    let mut rows = journal.select(&sel.ids, sel.shape.as_deref(), None)?;
    // CLI arguments are ordered and unknown explicit IDs are errors.
    let mut order = std::collections::HashMap::new();
    for (i, id) in sel.ids.iter().enumerate() {
        order.entry(*id).or_insert(i);
    }
    let found: std::collections::HashSet<_> = rows.iter().map(|r| r.id).collect();
    if let Some(id) = sel.ids.iter().find(|id| !found.contains(*id)) {
        bail!("no journal entry #{id}");
    }
    if rows.is_empty()
        && let Some(shape) = sel.shape
    {
        bail!("no open journal entries with shape `{shape}`");
    }
    rows.sort_by_key(|r| order.get(&r.id).copied().unwrap_or(usize::MAX));
    let outcome = journal
        .decide(
            rows,
            Decision {
                action,
                scope,
                kind: kind.as_deref(),
            },
        )
        .map_err(|error| {
            if let kaponir_proxy::RuleEditError::Edit(err) = &error
                && let Some(MissingDomain(id)) = err.downcast_ref()
            {
                return anyhow!("Укажите полный домен для записи #{id}");
            }
            error.into()
        })?;
    let path = home.rules_path(scope);
    for r in &outcome.changed {
        match action {
            Action::Mask => eprintln!("#{}: always mask `{}` → {}", r.id, r.value, path.display()),
            Action::Keep => eprintln!("#{}: never mask `{}` → {}", r.id, r.value, path.display()),
            Action::Dismiss => eprintln!("#{}: dismissed", r.id),
        }
    }
    if action != Action::Dismiss && !outcome.changed.is_empty() {
        let _ = kaponir_cli::s1::auto_train(home);
    }
    Ok(ExitCode::SUCCESS)
}

fn review_auto(
    home: &Home,
    journal: &Journal<'_>,
    auto_save: bool,
    threshold: f32,
    as_json: bool,
) -> Result<ExitCode> {
    let rows = journal.candidates(&[])?;
    if rows.is_empty() {
        if as_json {
            println!("{{\"items\":[],\"auto_saved\":0,\"total\":0}}");
        } else {
            eprintln!("nothing to review");
        }
        return Ok(ExitCode::SUCCESS);
    }
    let (_, eng) = engine(home)?;
    let threshold = threshold.clamp(0.5, 0.99);
    let before = auto_save
        .then(|| journal.classification_snapshot(&eng))
        .transpose()?;
    let results = Policy::Cli.classify(&eng, &rows)?;
    let report = journal.finish_classification(&rows, &results, Policy::Cli, before, threshold)?;
    let auto_saved = report.auto_saved;
    let items = report.items;
    if !as_json {
        for item in &items {
            println!(
                "#{:<5} {:<6} -> {:<10} scope={:<8} conf={:.0}%{}  {}",
                item.id,
                if item.action == kaponir_core::rules::RuleAction::Mask {
                    "MASK"
                } else {
                    "KEEP"
                },
                item.kind,
                item.scope.as_str(),
                item.confidence * 100.0,
                if item.auto_saved {
                    " [SAVED]".to_owned()
                } else if let Some(reason) = item.save_reason {
                    format!(" [SKIPPED {reason:?}]")
                } else {
                    String::new()
                },
                ellipsize(item.value, 50)
            );
        }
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
