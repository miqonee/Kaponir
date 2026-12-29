//! JSON belongs to the panel. Policy evaluates the same typed occurrence
//! whether the caller is a background worker, a journal command or a screen.
use crate::rule_policy::coverage::{ActiveRules, Coverage, Occurrence, SourceKind, Structure};
use serde_json::{Value, json};

fn occurrence(item: &Value) -> Occurrence<'_> {
    Occurrence {
        value: item["value"].as_str().unwrap_or_default(),
        kind: item["kind"].as_str().unwrap_or_default(),
        text: item["context"]
            .as_str()
            .or(item["quote"].as_str())
            .unwrap_or_default(),
        span: serde_json::from_value(item["context_span"].clone()).ok(),
        protected: item["protected"] == true,
        source: if item["origin"] == "detector" {
            SourceKind::Detector(item["count"].as_i64())
        } else {
            SourceKind::Learning
        },
    }
}

impl ActiveRules {
    pub(crate) fn directory_conflict(
        &self,
        item: &Value,
        directory_id: &str,
        prefix: &str,
    ) -> Option<Value> {
        let (rule, matched) = self.directory_blocker(
            item["value"].as_str()?,
            item["context"].as_str().unwrap_or_default(),
            serde_json::from_value(item["context_span"].clone()).ok(),
            directory_id,
            prefix,
        )?;
        Some(json!({"rule":rule,"matched":matched}))
    }

    pub(crate) fn project(&self, item: &mut Value) {
        if item["structure"] == "tokenized" {
            return;
        }
        let previous_conflict = item["state"] == "conflict" && item["reason"] == "existing_rule";
        let pending = super::needs_decision(item);
        let mut coverage = self.assess(
            occurrence(item),
            pending,
            !item["review_evidence"].is_null(),
        );
        match coverage {
            Coverage::Structural(Structure::Tokenized) => {
                item["state"] = json!("covered");
                item["structure"] = json!("tokenized");
                return;
            }
            Coverage::Structural(Structure::Component(range)) => {
                let address = occurrence(item).text[range.clone()].to_owned();
                item["original_component"] = json!({"value":item["value"],"kind":item["kind"],"context_span":item["context_span"]});
                item["structure"] = json!("email_component");
                item["value"] = json!(address);
                item["kind"] = json!("EMAIL");
                item["scope"] = json!(kaponir_core::s1::default_scope_for_kind("EMAIL"));
                item["context_span"] = json!([range.start, range.end]);
                coverage = self.assess(occurrence(item), pending, true);
            }
            _ => {}
        }
        match coverage {
            Coverage::Matched(rule) => {
                item["document_rule"] = json!(rule);
                let substitute = item["state"] == "active"
                    && (rule.action != kaponir_core::rules::RuleAction::Mask
                        || item["scope"] != json!(rule.scope)
                        || item["rule_id"] != json!(rule.id));
                if previous_conflict || pending || substitute {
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
