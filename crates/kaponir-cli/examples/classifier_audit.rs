//! Export detector evidence and actual policy decisions for an offline audit.
//! No S1 provider, user vault or external service. By default no rules are
//! loaded. An optional explicit --team-rules file is confined to this process.
use kaponir_cli::{Config, build_engine, load_packs};
use kaponir_core::rules::{RuleFile, ScopedRules};
use kaponir_core::{Escape, Input, MaskOptions, MemoryVault, Principal, Scope, discover};
use serde_json::json;
use std::io::Read;

fn main() -> anyhow::Result<()> {
    let mut rules = Vec::new();
    let mut check_restore = false;
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--check-restore" {
            check_restore = true;
        } else if arg == "--team-rules" && rules.is_empty() {
            let path = args
                .next()
                .ok_or_else(|| anyhow::anyhow!("missing rule file"))?;
            rules.push(ScopedRules {
                scope: Scope::Team,
                file: RuleFile::parse(&std::fs::read_to_string(path)?)
                    .map_err(anyhow::Error::msg)?,
            });
        } else {
            anyhow::bail!("Expected [--check-restore] [--team-rules FILE]");
        }
    }
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;
    let documents: Vec<discover::Document> = serde_json::from_str(&input)?;
    discover::validate_documents(&documents).map_err(anyhow::Error::msg)?;
    anyhow::ensure!(
        documents.iter().all(|d| d.model_candidates.is_empty()),
        "detectors_only"
    );
    let cfg = Config::default();
    let engine = build_engine(&cfg, load_packs(&cfg)?, &rules, [7; 32], None)?;
    let mut output = Vec::new();
    for document in documents {
        let input = Input {
            text: &document.text,
            format: document.format,
        };
        let raw = engine
            .analyze(&input)
            .into_iter()
            .map(|c| {
                json!({"start":c.start,"end":c.end,"value":c.surface(&document.text),
                    "kind":c.kind,"category":c.category,"recognizer":c.recognizer,
                    "origin":c.origin,"polarity":c.polarity,"hard":c.hard,
                    "probability":c.probability(),"evidence":c.evidence})
            })
            .collect::<Vec<_>>();
        let mut vault = MemoryVault::new();
        let masked = engine.mask_without_s1(
            &input,
            &MaskOptions {
                explain: true,
                journal: false,
                ..Default::default()
            },
            &mut vault,
        )?;
        let discovery = discover::analyze(&engine, std::slice::from_ref(&document));
        let applied_masks = masked
            .replacements
            .iter()
            .map(|replacement| {
                let mut value = json!(replacement);
                // `original` can be a stored lemma. The replaced input span can
                // be a shorter stem with the grammatical ending left in place.
                value["surface"] = json!(&document.text[replacement.start..replacement.end]);
                value
            })
            .collect::<Vec<_>>();
        let mut result = json!({"file":document.name,"raw_candidates":raw,
            "policy_decisions":masked.explain,"applied_masks":applied_masks,
            "masked_text":masked.text,"discovery":discovery});
        if check_restore {
            let restored =
                engine.restore(&masked.text, &Principal::local(""), &vault, Escape::None)?;
            result["restored_exact"] = json!(restored.text == document.text);
        }
        output.push(result);
    }
    println!(
        "{}",
        serde_json::to_string(&json!({"version":1,"s1":false,"rules":!rules.is_empty(),
            "policy":engine.policy(),"documents":output}))?
    );
    Ok(())
}
