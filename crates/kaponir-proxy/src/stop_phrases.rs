//! Instance-local literal policy. Only recognized, role-typed request text is inspected.
use crate::server::{Api, ApiError, authorized, error, internal};
use crate::{Shared, traffic::Span};
use aho_corasick::AhoCorasick;
use anyhow::{Result, ensure};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use kaponir_vault::SqliteVault;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    sync::{Arc, RwLock},
};

const KEY: &str = "proxy:stop-phrases:v1";
const DENIED: &str = "Запрос заблокирован политикой Kaponir и не был отправлен модели";

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Action {
    #[default]
    Deny,
    Log,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Field {
    #[default]
    All,
    Message,
    System,
    Tool,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    id: String,
    name: String,
    phrase: String,
    #[serde(default)]
    action: Action,
    #[serde(default)]
    field: Field,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    revision: u64,
    rules: Vec<Rule>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Hit {
    rule_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) rule_name: Option<String>,
    action: Action,
    field: Field,
    revision: u64,
}

struct Group {
    field: Field,
    action: Action,
    matches: AhoCorasick,
    rules: Vec<usize>,
}

pub(crate) struct Policy {
    config: Config,
    groups: Vec<Group>,
}

pub(crate) type Active = RwLock<Arc<Policy>>;

fn normalize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut space = false;
    for c in text.chars() {
        if c.is_whitespace() {
            space = !out.is_empty();
        } else {
            if space {
                out.push(' ');
                space = false;
            }
            out.extend(c.to_lowercase());
        }
    }
    out
}

impl Policy {
    fn fill_legacy_name(&self, hit: &mut Hit) {
        if hit.rule_name.is_none() && self.config.revision == hit.revision {
            hit.rule_name = self
                .config
                .rules
                .iter()
                .find(|rule| rule.id == hit.rule_id)
                .map(|rule| rule.name.clone());
        }
    }

    fn compile(config: Config) -> Result<Self> {
        ensure!(
            config.rules.len() <= 128,
            "Too many stop-phrase rules (maximum 128)"
        );
        let mut ids = HashSet::new();
        for rule in &config.rules {
            ensure!(
                rule.id.len() == 32
                    && rule
                        .id
                        .bytes()
                        .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
                    && ids.insert(&rule.id),
                "Invalid or duplicate stop-phrase rule ID"
            );
            ensure!(
                !rule.name.trim().is_empty()
                    && rule.name.chars().count() <= 80
                    && !rule.name.chars().any(char::is_control),
                "Invalid stop-phrase rule name"
            );
            ensure!(
                !rule.phrase.trim().is_empty()
                    && rule.phrase.chars().count() <= 256
                    && !rule
                        .phrase
                        .chars()
                        .any(|c| c.is_control() && !c.is_whitespace()),
                "Invalid stop phrase"
            );
        }
        let mut groups = Vec::new();
        for field in [Field::Message, Field::System, Field::Tool] {
            for action in [Action::Deny, Action::Log] {
                let rules = config
                    .rules
                    .iter()
                    .enumerate()
                    .filter(|(_, rule)| {
                        (rule.field == Field::All || rule.field == field) && rule.action == action
                    })
                    .map(|(i, _)| i)
                    .collect::<Vec<_>>();
                if !rules.is_empty() {
                    let matches = AhoCorasick::new(
                        rules.iter().map(|i| normalize(&config.rules[*i].phrase)),
                    )?;
                    groups.push(Group {
                        field,
                        action,
                        matches,
                        rules,
                    });
                }
            }
        }
        Ok(Self { config, groups })
    }

    fn evaluate(&self, body: &Value, api: Api) -> Option<Hit> {
        if self.groups.is_empty() {
            return None;
        }
        let mut hit = None;
        let mut visit = |field: Field, text: &str| {
            if hit.as_ref().is_some_and(|h: &Hit| h.action == Action::Deny) {
                return;
            }
            let mut normalized = None;
            for group in self
                .groups
                .iter()
                .filter(|g| g.field == field && (hit.is_none() || g.action == Action::Deny))
            {
                if let Some(m) = group
                    .matches
                    .find(normalized.get_or_insert_with(|| normalize(text)).as_str())
                {
                    let rule = &self.config.rules[group.rules[m.pattern().as_usize()]];
                    hit = Some(Hit {
                        rule_id: rule.id.clone(),
                        rule_name: Some(rule.name.clone()),
                        action: rule.action,
                        field,
                        revision: self.config.revision,
                    });
                    break;
                }
            }
        };
        let anthropic = api == Api::Anthropic;
        if matches!(api, Api::Anthropic | Api::Responses) {
            text_content(&body["system"], Field::System, &mut visit);
        }
        for msg in body["messages"].as_array().into_iter().flatten() {
            let role = msg["role"].as_str();
            let field = match (anthropic, role) {
                (_, Some("user" | "assistant")) => Field::Message,
                (_, Some("system")) | (false, Some("developer")) => Field::System,
                (false, Some("tool" | "function")) => Field::Tool,
                _ => continue,
            };
            text_content(&msg["content"], field, &mut visit);
            if anthropic {
                for block in msg["content"].as_array().into_iter().flatten() {
                    match (role, block["type"].as_str()) {
                        (Some("assistant"), Some("tool_use" | "server_tool_use")) => {
                            leaves(&block["input"], &mut visit)
                        }
                        (Some("user"), Some("tool_result")) => {
                            text_content(&block["content"], Field::Tool, &mut visit)
                        }
                        _ => {}
                    }
                }
            } else if role == Some("assistant") {
                for call in msg["tool_calls"].as_array().into_iter().flatten() {
                    match call["type"].as_str() {
                        Some("function") => arguments(&call["function"]["arguments"], &mut visit),
                        Some("custom") => {
                            if let Some(s) = call["custom"]["input"].as_str() {
                                visit(Field::Tool, s);
                            }
                        }
                        _ => {}
                    }
                }
                arguments(&msg["function_call"]["arguments"], &mut visit);
            }
        }
        hit
    }
}

fn text_content(value: &Value, field: Field, visit: &mut impl FnMut(Field, &str)) {
    if let Some(text) = value.as_str() {
        visit(field, text);
    } else {
        for item in value.as_array().into_iter().flatten() {
            if item["type"] == "text"
                && let Some(text) = item["text"].as_str()
            {
                visit(field, text)
            }
        }
    }
}

fn arguments(value: &Value, visit: &mut impl FnMut(Field, &str)) {
    if let Some(raw) = value.as_str() {
        match serde_json::from_str::<Value>(raw) {
            Ok(decoded) => leaves(&decoded, visit),
            Err(_) => visit(Field::Tool, raw),
        }
    }
}

fn leaves(value: &Value, visit: &mut impl FnMut(Field, &str)) {
    match value {
        Value::String(s) => visit(Field::Tool, s),
        Value::Array(a) => a.iter().for_each(|item| leaves(item, visit)),
        Value::Object(o) => o.values().for_each(|item| leaves(item, visit)),
        _ => {}
    }
}

fn stored(v: &SqliteVault) -> Result<Config> {
    Ok(v.private_setting(KEY)?
        .map(|bytes| serde_json::from_slice(&bytes))
        .transpose()?
        .unwrap_or_default())
}

pub fn omitted_rule_count(v: &SqliteVault) -> Result<usize> {
    Ok(stored(v)?.rules.len())
}

pub(crate) fn load(v: &SqliteVault) -> Result<Active> {
    Ok(RwLock::new(Arc::new(Policy::compile(stored(v)?)?)))
}

pub(crate) fn revision(st: &Shared) -> u64 {
    st.stop_phrases
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .config
        .revision
}

pub(crate) fn active_rule_count(st: &Shared) -> usize {
    st.stop_phrases
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .config
        .rules
        .len()
}

/// Legacy receipts cannot be attributed to a renamed or reused rule.
pub(crate) fn fill_legacy_name(st: &Shared, hit: &mut Hit) {
    if hit.rule_name.is_some() {
        return;
    }
    st.stop_phrases
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .fill_legacy_name(hit);
}

pub(crate) fn gate(st: &Shared, span: &Span, body: &Value, api: Api) -> Option<Response> {
    let policy = st
        .stop_phrases
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let hit = policy.evaluate(body, api)?;
    let denied = hit.action == Action::Deny;
    *span
        .stop_phrase
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(hit);
    if !denied {
        return None;
    }
    span.set_error("", Some(403), "policy_blocked", DENIED);
    let id = span.id.to_string();
    let anthropic = api == Api::Anthropic;
    let body = if anthropic {
        json!({"type":"error","request_id":id,"error":{"type":"permission_error","code":"policy_blocked","message":DENIED}})
    } else {
        json!({"request_id":id,"error":{"type":"permission_error","code":"policy_blocked","param":null,"message":DENIED}})
    };
    let name = if anthropic {
        "request-id"
    } else {
        "x-request-id"
    };
    Some((StatusCode::FORBIDDEN, [(name, id)], Json(body)).into_response())
}

pub(crate) fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/v1/ui/stop-phrases", get(get_config).put(put_config))
        .layer(DefaultBodyLimit::max(256 * 1024))
}

async fn get_config(State(st): State<Shared>, headers: HeaderMap) -> Result<Response, ApiError> {
    authorized(&st, &headers, true)?;
    let policy = st
        .stop_phrases
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(&policy.config)).into_response())
}

async fn put_config(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(mut config): Json<Config>,
) -> Result<Response, ApiError> {
    authorized(&st, &headers, true)?;
    if st.control.is_none() {
        return Err(error(StatusCode::FORBIDDEN, "Read-only instance"));
    }
    let expected = config.revision;
    config.revision = expected
        .checked_add(1)
        .ok_or_else(|| error(StatusCode::BAD_REQUEST, "Invalid policy revision"))?;
    let next = Arc::new(
        Policy::compile(config).map_err(|e| error(StatusCode::BAD_REQUEST, e.to_string()))?,
    );
    let _writer = st.stop_phrase_edits.lock().await;
    if st
        .stop_phrases
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .config
        .revision
        != expected
    {
        return Err(error(
            StatusCode::CONFLICT,
            "Stop phrases changed; reload before saving",
        ));
    }
    st.with_vault(|_, v| {
        v.set_private_setting(KEY, &serde_json::to_vec(&next.config)?)?;
        Ok(())
    })
    .map_err(internal)?;
    let revision = next.config.revision;
    *st.stop_phrases
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = next;
    Ok(Json(json!({"revision":revision})).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn rule(value: &str, field: Field, action: Action, id: char) -> Rule {
        Rule {
            id: id.to_string().repeat(32),
            name: "Fixture rule".into(),
            phrase: value.into(),
            field,
            action,
        }
    }
    #[test]
    fn legacy_receipts_only_recover_names_from_the_matching_revision() {
        let mut hit: Hit = serde_json::from_value(json!({
            "rule_id":"a".repeat(32), "action":"deny", "field":"message", "revision":7
        }))
        .unwrap();
        let policy = |revision, name: &str| {
            let mut entry = rule("Never serialized", Field::Message, Action::Deny, 'a');
            entry.name = name.into();
            Policy::compile(Config {
                revision,
                rules: vec![entry],
            })
            .unwrap()
        };
        policy(8, "New name").fill_legacy_name(&mut hit);
        assert_eq!(hit.rule_name, None);
        policy(7, "Original name").fill_legacy_name(&mut hit);
        assert_eq!(hit.rule_name.as_deref(), Some("Original name"));
        policy(8, "New name").fill_legacy_name(&mut hit);
        assert_eq!(hit.rule_name.as_deref(), Some("Original name"));
        assert!(
            !serde_json::to_string(&hit)
                .unwrap()
                .contains("Never serialized")
        );
    }
    #[test]
    fn protocol_role_fields_and_deny_precedence() {
        let policy = Policy::compile(Config {
            revision: 7,
            rules: vec![
                rule("garden note", Field::All, Action::Log, 'a'),
                rule("server marker", Field::System, Action::Deny, 'b'),
                rule("tool marker", Field::Tool, Action::Deny, 'c'),
            ],
        })
        .unwrap();
        let history = json!({"messages":[
            {"role":"user","content":"garden note"},
            {"role":"system","content":[{"type":"text","text":"Server\nmarker"}]}
        ]});
        assert_eq!(
            policy.evaluate(&history, Api::Anthropic).unwrap().field,
            Field::System
        );
        assert_eq!(
            policy.evaluate(&history, Api::Anthropic).unwrap().action,
            Action::Deny
        );
        let ai = |role| json!({"messages":[{"role":role,"tool_calls":[{"type":"custom","custom":{"input":"Tool marker"}}]}]});
        assert_eq!(
            policy
                .evaluate(&ai("assistant"), Api::OpenAi)
                .unwrap()
                .field,
            Field::Tool
        );
        assert!(policy.evaluate(&ai("user"), Api::OpenAi).is_none());
        assert!(policy.evaluate(&ai("assistant"), Api::Anthropic).is_none());
        assert!(
            policy
                .evaluate(&json!({"system":"server marker"}), Api::OpenAi)
                .is_none()
        );
        let blocks = |role| json!({"messages":[{"role":role,"content":[{"type":"tool_result","content":"tool marker"}]}]});
        assert_eq!(
            policy
                .evaluate(&blocks("user"), Api::Anthropic)
                .unwrap()
                .field,
            Field::Tool
        );
        assert!(
            policy
                .evaluate(&blocks("assistant"), Api::Anthropic)
                .is_none()
        );
        assert!(policy.evaluate(&json!({"messages":[{"role":"user","content":[{"type":"text","text":"garden"},{"type":"text","text":"note"}]}]}), Api::OpenAi).is_none());
    }
    #[test]
    fn vault_reload_and_validation() {
        let v = SqliteVault::open_in_memory(&[8; 32]).unwrap();
        assert_eq!(omitted_rule_count(&v).unwrap(), 0);
        assert!(load(&v).is_ok());
        let saved = Config {
            revision: 4,
            rules: vec![rule("quiet\ngarden", Field::Message, Action::Deny, 'a')],
        };
        v.set_private_setting(KEY, &serde_json::to_vec(&saved).unwrap())
            .unwrap();
        assert_eq!(omitted_rule_count(&v).unwrap(), 1);
        assert_eq!(
            load(&v)
                .unwrap()
                .read()
                .unwrap()
                .evaluate(
                    &json!({"messages":[{"role":"user","content":"QUIET GARDEN"}]}),
                    Api::OpenAi
                )
                .unwrap()
                .revision,
            4
        );
        assert!(
            Policy::compile(Config {
                revision: 0,
                rules: vec![rule(" ", Field::All, Action::Deny, 'a')]
            })
            .is_err()
        );
    }
}
