//! Server-owned document routes. The client can never submit proof of support or a URL.
use super::{Failure, Job, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    env,
    sync::{Mutex, OnceLock},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

const BAD: Failure = Failure(422, "invalid_document_settings");
const STALE: Failure = Failure(409, "document_settings_changed");
pub const FORMATS: [&str; 6] = ["docx", "xlsx", "csv", "tsv", "txt", "md"];

#[derive(Serialize)]
pub struct Target {
    pub id: String,
    pub name: String,
    pub endpoint: String,
    pub models: Vec<String>,
    pub all_models: bool,
    pub no_tools: Vec<String>,
}
impl Target {
    fn permits(&self, model: &str, mode: &str) -> bool {
        (self.all_models || self.models.iter().any(|m| m == model))
            && (mode != "tools" || !self.no_tools.iter().any(|m| m == model))
    }

    fn accepts(&self, rule: &Rule) -> bool {
        self.id == rule.connection
            && if rule.all_models {
                self.all_models || !self.models.is_empty()
            } else {
                rule.allow.iter().all(|m| self.permits(&rule.model, m))
            }
    }
}

fn valid_model(model: &str) -> bool {
    !model.is_empty()
        && model != "*"
        && model.len() <= 240
        && model.trim() == model
        && !model.chars().any(char::is_control)
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub connection: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub all_models: bool,
    #[serde(default)]
    pub model: String,
    pub formats: Vec<String>,
    pub allow: Vec<String>,
    pub prefer: String,
    pub native_max_bytes: usize,
}
impl Rule {
    fn matches(&self, model: &str) -> bool {
        if self.all_models {
            valid_model(model)
        } else {
            self.model == model
        }
    }

    fn probe_model<'a>(&'a self, q: &'a CheckRequest) -> Result<&'a str> {
        let id = q.model.as_deref().unwrap_or(&self.model);
        if !valid_model(id) || !self.matches(id) {
            return Err(BAD);
        }
        Ok(id)
    }
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    pub enabled: bool,
    pub file_mib: usize,
    pub chunk_kib: usize,
    pub chunk_fields: usize,
    pub max_parts: usize,
}

pub const COMMUNITY_MIB: usize = 25;
pub const ENTERPRISE_MIB: usize = 100;

impl Limits {
    pub(crate) fn validate(&self, ceiling: usize) -> Result<()> {
        if !(1..=ceiling.min(ENTERPRISE_MIB)).contains(&self.file_mib)
            || !(1..=30).contains(&self.chunk_kib)
            || !(1..=2048).contains(&self.chunk_fields)
            || !(1..=4096).contains(&self.max_parts)
        {
            return Err(BAD);
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Draft {
    pub revision: u64,
    pub mode: String,
    jobs: usize,
    rules: Vec<Rule>,
    limits: Option<Limits>,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Binding {
    pub rule: Rule,
    pub endpoint: String,
    pub checks: Vec<Check>,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Check {
    // Old single-model bindings stored the model only on the rule.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    pub format: String,
    pub mode: String,
    pub ok: bool,
    pub error: Option<String>,
    pub latency_ms: u64,
    pub at: u64,
}
impl Binding {
    fn checked_model<'a>(&'a self, check: &'a Check) -> &'a str {
        if check.model.is_empty() && !self.rule.all_models {
            &self.rule.model
        } else {
            &check.model
        }
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Settings {
    pub revision: u64,
    pub mode: String,
    pub jobs: usize,
    pub routes: Vec<Binding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<Limits>,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            revision: 0,
            mode: "disabled".into(),
            jobs: 4.min(limit().max(1)),
            routes: vec![],
            limits: None,
        }
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckRequest {
    pub revision: u64,
    pub index: usize,
    #[serde(default)]
    pub model: Option<String>,
    pub mode: String,
    pub format: String,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Probe {
    pub scope: String,
    pub connection: String,
    pub model: String,
    pub endpoint: String,
    pub mode: String,
    pub format: String,
    pub jobs: usize,
    pub native_max_bytes: usize,
}
pub fn limit() -> usize {
    match env::var("KAPONIR_DOCUMENT_JOBS") {
        Ok(n) => n.parse().ok().filter(|n| (1..=64).contains(n)).unwrap_or(0),
        Err(_) => 64,
    }
}
pub fn external() -> bool {
    env::var_os("KAPONIR_DOCUMENT_POLICY").is_some()
}

impl Settings {
    pub fn view(&self, connections: &[Target]) -> Value {
        self.view_with_limit(connections, COMMUNITY_MIB)
    }
    pub fn view_with_limit(&self, connections: &[Target], ceiling: usize) -> Value {
        json!({"settings":self,"connections":connections,"max_jobs":limit(),"max_file_mib":ceiling,
          "external":external(),"formats":FORMATS})
    }
    pub fn update(&self, draft: Draft, targets: &[Target]) -> Result<Self> {
        self.update_with_limit(draft, targets, COMMUNITY_MIB)
    }
    pub fn update_with_limit(
        &self,
        draft: Draft,
        targets: &[Target],
        ceiling: usize,
    ) -> Result<Self> {
        if draft.revision != self.revision {
            return Err(STALE);
        }
        if !matches!(
            draft.mode.as_str(),
            "auto" | "tools" | "native" | "disabled"
        ) || !(1..=limit()).contains(&draft.jobs)
            || draft.rules.len() > 64
            || (draft.mode != "disabled" && draft.rules.is_empty())
        {
            return Err(BAD);
        }
        // Old clients omit limits and must not silently erase a saved team policy.
        let limits = draft.limits.or_else(|| self.limits.clone());
        if let Some(ref limits) = limits {
            limits.validate(ceiling)?;
        }
        let mut routes: Vec<Binding> = vec![];
        for rule in draft.rules {
            let target = targets.iter().find(|t| t.accepts(&rule)).ok_or(BAD)?;
            if (rule.all_models && !rule.model.is_empty())
                || (!rule.all_models && !valid_model(&rule.model))
                || rule.formats.is_empty()
                || rule.allow.is_empty()
                || rule.allow.len() > 2
                || rule.allow.windows(2).any(|s| s[0] == s[1])
                || !rule
                    .allow
                    .iter()
                    .all(|v| matches!(v.as_str(), "tools" | "native"))
                || !rule.allow.contains(&rule.prefer)
                || rule.native_max_bytes > 2 * 1024 * 1024
                || rule.formats.len() > FORMATS.len()
                || !rule.formats.iter().all(|f| FORMATS.contains(&f.as_str()))
                || rule.formats.iter().collect::<HashSet<_>>().len() != rule.formats.len()
                || routes.iter().any(|b| {
                    b.rule.connection == rule.connection
                        && (rule.all_models || b.rule.all_models || b.rule.model == rule.model)
                        && b.rule.formats.iter().any(|f| rule.formats.contains(f))
                })
            {
                return Err(BAD);
            }
            let checks = self
                .routes
                .iter()
                .filter(|b| b.rule.connection == rule.connection && b.endpoint == target.endpoint)
                .flat_map(|b| b.checks.iter().map(move |c| (b.checked_model(c), c)))
                .filter(|(model, c)| {
                    rule.matches(model)
                        && target.permits(model, &c.mode)
                        && rule.formats.contains(&c.format)
                        && rule.allow.contains(&c.mode)
                })
                .map(|(model, c)| Check {
                    model: model.to_owned(),
                    ..c.clone()
                })
                .collect();
            routes.push(Binding {
                rule,
                endpoint: target.endpoint.clone(),
                checks,
            });
        }
        Ok(Self {
            revision: self.revision + 1,
            mode: draft.mode,
            jobs: draft.jobs,
            limits,
            routes,
        })
    }
    pub fn probe(&self, q: &CheckRequest, targets: &[Target], scope: String) -> Result<Probe> {
        if self.revision != q.revision {
            return Err(STALE);
        }
        let binding = self.routes.get(q.index).ok_or(BAD)?;
        let r = &binding.rule;
        let model = r.probe_model(q)?;
        if !r.allow.contains(&q.mode)
            || !r.formats.contains(&q.format)
            || !targets.iter().any(|t| {
                t.id == r.connection && t.endpoint == binding.endpoint && t.permits(model, &q.mode)
            })
        {
            return Err(BAD);
        }
        Ok(Probe {
            scope,
            connection: r.connection.clone(),
            model: model.to_owned(),
            endpoint: binding.endpoint.clone(),
            format: q.format.clone(),
            mode: q.mode.clone(),
            jobs: self.jobs,
            native_max_bytes: r.native_max_bytes,
        })
    }
    pub fn record(&mut self, q: &CheckRequest, check: Check) -> Result<()> {
        if self.revision != q.revision {
            return Err(STALE);
        }
        let b = self.routes.get_mut(q.index).ok_or(BAD)?;
        if check.model != b.rule.probe_model(q)?
            || check.format != q.format
            || check.mode != q.mode
            || !b.rule.formats.contains(&q.format)
            || !b.rule.allow.contains(&q.mode)
        {
            return Err(BAD);
        }
        b.checks.retain(|c| {
            c.mode != q.mode
                || c.format != q.format
                || (b.rule.all_models && c.model != check.model)
        });
        b.checks.push(check);
        self.revision += 1;
        Ok(())
    }
    pub(super) fn policy(
        &self,
        connection: &str,
        endpoint: &str,
        model: &str,
        fmt: &str,
    ) -> Result<Value> {
        let b = self
            .routes
            .iter()
            .find(|b| {
                b.rule.connection == connection
                    && b.endpoint == endpoint
                    && b.rule.matches(model)
                    && b.rule.formats.iter().any(|f| f == fmt)
            })
            .ok_or(Failure(403, "document_route_denied"))?;
        let verified: Vec<_> = b
            .checks
            .iter()
            .filter(|c| c.ok && c.format == fmt && b.checked_model(c) == model)
            .map(|c| &c.mode)
            .collect();
        Ok(
            json!({"allow":b.rule.allow,"verified":verified,"prefer":b.rule.prefer,"native_max_bytes":b.rule.native_max_bytes}),
        )
    }
}

// A team's lower limit cannot starve another team. The operator cap covers the entire process.
static ACTIVE: OnceLock<Mutex<HashMap<String, usize>>> = OnceLock::new();
pub(super) struct Slot(String);
impl Slot {
    pub(super) fn acquire(scope: &str, jobs: Option<usize>) -> Result<Self> {
        let mut slots = ACTIVE
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let maximum = limit();
        let legacy = if env::var_os("KAPONIR_DOCUMENT_JOBS").is_some() {
            maximum
        } else {
            4
        };
        if slots.values().sum::<usize>() >= maximum
            || slots.get(scope).copied().unwrap_or(0) >= jobs.unwrap_or(legacy)
        {
            return Err(Failure(503, "document_capacity"));
        }
        *slots.entry(scope.to_owned()).or_default() += 1;
        Ok(Self(scope.to_owned()))
    }
}
impl Drop for Slot {
    fn drop(&mut self) {
        let mut slots = ACTIVE
            .get()
            .unwrap()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(n) = slots.get_mut(&self.0) {
            *n -= 1;
            if *n == 0 {
                slots.remove(&self.0);
            }
        }
    }
}

impl Probe {
    /// Same isolated worker, prompt, schema and reply validation as real traffic.
    pub async fn run<F, Fut>(&self, mut send: F) -> Check
    where
        F: FnMut(Value) -> Fut,
        Fut: Future<Output = std::result::Result<Value, Failure>>,
    {
        let start = Instant::now();
        let result = async {
            for unchanged in [false, true] {
                if unchanged && self.mode == "native" {
                    break;
                }
                let instruction = if unchanged {
                    "Keep the document exactly as it is. Do not change any fields."
                } else {
                    "Replace the value draft with approved (lowercase). Leave everything else unchanged."
                };
                let mut body = json!({
                    "model": self.model,
                    "stream": false,
                    "messages": [{"role":"user","content":[{"type":"text","text":instruction}]}]
                });
                let mut job = Job::start(
                    &mut body, self.mode.clone(), None, None, Some((self, unchanged))
                ).await?;
                job.prepare(
                    &mut body, &self.scope, &self.connection, &self.endpoint, true, "auto"
                ).await?;
                let mut reply = send(body).await?;
                job.finish(&mut reply, &mut http::HeaderMap::new()).await?;
                if reply["choices"][0]["kaponir_document"]["changed"] == unchanged {
                    return Err(super::BAD_REPLY);
                }
            }
            Ok(())
        }.await;
        Check {
            model: self.model.clone(),
            mode: self.mode.clone(),
            format: self.format.clone(),
            ok: result.is_ok(),
            error: result.err().map(|e| e.1.to_string()),
            latency_ms: start.elapsed().as_millis() as u64,
            at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog() -> [Target; 1] {
        [Target {
            id: "local".into(),
            name: "Local".into(),
            endpoint: "https://example.invalid/v1/chat/completions".into(),
            all_models: false,
            models: vec!["alpha".into(), "beta".into()],
            no_tools: vec!["beta".into()],
        }]
    }
    fn draft(revision: u64, selection: Value) -> Draft {
        let mut rule = json!({"connection":"local","formats":["txt"],"allow":["tools","native"],
                              "prefer":"tools","native_max_bytes":1000});
        rule.as_object_mut()
            .unwrap()
            .extend(selection.as_object().unwrap().clone());
        serde_json::from_value(json!({"rules":[rule],"revision":revision,"jobs":1,"mode":"auto"}))
            .unwrap()
    }
    #[test]
    fn wildcard_does_not_override_the_catalog_or_share_checks() {
        let targets = catalog();
        let mut settings = Settings::default()
            .update(draft(0, json!({"all_models":true})), &targets)
            .unwrap();
        let query = |id: &str, mode: &str| CheckRequest {
            model: Some(id.into()),
            format: "txt".into(),
            mode: mode.into(),
            revision: 1,
            index: 0,
        };
        for (id, mode) in [("unknown", "native"), ("beta", "tools"), ("*", "native")] {
            assert!(
                settings
                    .probe(&query(id, mode), &targets, "team".into())
                    .is_err()
            );
        }
        let q = query("beta", "native");
        let probe = settings.probe(&q, &targets, "team".into()).unwrap();
        assert_eq!(probe.model, "beta");
        let check = Check {
            model: probe.model,
            format: q.format.clone(),
            mode: q.mode.clone(),
            ok: true,
            error: None,
            latency_ms: 10,
            at: 1,
        };
        assert!(
            settings
                .record(&query("alpha", "native"), check.clone())
                .is_err()
        );
        settings.record(&q, check).unwrap();
        let policy = |model| {
            settings
                .policy("local", &targets[0].endpoint, model, "txt")
                .unwrap()
        };
        assert_eq!(policy("beta")["verified"], json!(["native"]));
        assert_eq!(policy("alpha")["verified"], json!([]));
        assert!(
            settings
                .policy("local", "https://changed.invalid", "beta", "txt")
                .is_err()
        );
        let mut restricted = catalog();
        restricted[0].models.retain(|id| id != "beta");
        let updated = settings
            .update(draft(2, json!({"all_models":true})), &restricted)
            .unwrap();
        assert!(updated.routes[0].checks.is_empty());
    }

    #[test]
    fn legacy_proof_keeps_its_exact_model_when_scope_changes() {
        let targets = catalog();
        let rule = &draft(0, json!({"model":"alpha"})).rules[0];
        let old: Settings = serde_json::from_value(json!({
            "revision":2,"mode":"auto","jobs":1,"routes":[{
                "rule":rule,"endpoint":targets[0].endpoint,
                "checks":[{"format":"txt","mode":"native","ok":true,"at":1,"latency_ms":3}]}]
        }))
        .unwrap();
        let settings = old
            .update(draft(2, json!({"all_models":true})), &targets)
            .unwrap();
        assert_eq!(settings.routes[0].checks[0].model, "alpha");
        assert_eq!(
            settings
                .policy("local", &targets[0].endpoint, "beta", "txt")
                .unwrap()["verified"],
            json!([])
        );
        let single = settings
            .update(draft(3, json!({"model":"alpha"})), &targets)
            .unwrap();
        assert_eq!(single.routes[0].checks.len(), 1);
        let mut moved = catalog();
        moved[0].endpoint.push_str("/other");
        assert!(
            settings
                .update(draft(3, json!({"all_models":true})), &moved)
                .unwrap()
                .routes[0]
                .checks
                .is_empty()
        );
    }
}
