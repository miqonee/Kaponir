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
    fn accepts(&self, rule: &Rule) -> bool {
        self.id == rule.connection
            && (self.all_models || self.models.contains(&rule.model))
            && !(rule.allow.iter().any(|s| s == "tools") && self.no_tools.contains(&rule.model))
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub connection: String,
    pub model: String,
    pub formats: Vec<String>,
    pub allow: Vec<String>,
    pub prefer: String,
    pub native_max_bytes: usize,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Draft {
    pub revision: u64,
    pub mode: String,
    jobs: usize,
    rules: Vec<Rule>,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Binding {
    pub rule: Rule,
    pub endpoint: String,
    pub checks: Vec<Check>,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Check {
    pub format: String,
    pub mode: String,
    pub ok: bool,
    pub error: Option<String>,
    pub latency_ms: u64,
    pub at: u64,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Settings {
    pub revision: u64,
    pub mode: String,
    pub jobs: usize,
    pub routes: Vec<Binding>,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            revision: 0,
            mode: "disabled".into(),
            jobs: 4.min(limit().max(1)),
            routes: vec![],
        }
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckRequest {
    pub revision: u64,
    pub index: usize,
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
        json!({"settings":self,"connections":connections,"max_jobs":limit(),
          "external":external(),"formats":FORMATS})
    }
    pub fn update(&self, draft: Draft, targets: &[Target]) -> Result<Self> {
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
        let mut routes = vec![];
        let mut seen = HashSet::new();
        for rule in draft.rules {
            let target = targets.iter().find(|t| t.accepts(&rule)).ok_or(BAD)?;
            if rule.model.is_empty()
                || rule.model.len() > 240
                || rule.model.trim() != rule.model
                || rule.model.chars().any(char::is_control)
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
                || !rule.formats.iter().all(|f| {
                    FORMATS.contains(&f.as_str())
                        && seen.insert((rule.connection.clone(), rule.model.clone(), f.clone()))
                })
            {
                return Err(BAD);
            }
            let checks = self
                .routes
                .iter()
                .filter(|b| {
                    b.rule.connection == rule.connection
                        && b.rule.model == rule.model
                        && b.endpoint == target.endpoint
                })
                .flat_map(|b| b.checks.iter())
                .filter(|c| rule.formats.contains(&c.format) && rule.allow.contains(&c.mode))
                .cloned()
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
            routes,
        })
    }
    pub fn probe(&self, q: &CheckRequest, targets: &[Target], scope: String) -> Result<Probe> {
        if self.revision != q.revision {
            return Err(STALE);
        }
        let binding = self.routes.get(q.index).ok_or(BAD)?;
        let r = &binding.rule;
        if !r.allow.contains(&q.mode)
            || !r.formats.contains(&q.format)
            || !targets
                .iter()
                .any(|t| t.accepts(r) && t.endpoint == binding.endpoint)
        {
            return Err(BAD);
        }
        Ok(Probe {
            scope,
            connection: r.connection.clone(),
            model: r.model.clone(),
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
        if check.format != q.format
            || check.mode != q.mode
            || !b.rule.formats.contains(&q.format)
            || !b.rule.allow.contains(&q.mode)
        {
            return Err(BAD);
        }
        b.checks
            .retain(|c| c.mode != q.mode || c.format != q.format);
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
                    && b.rule.model == model
                    && b.rule.formats.iter().any(|f| f == fmt)
            })
            .ok_or(Failure(403, "document_route_denied"))?;
        let verified: Vec<_> = b
            .checks
            .iter()
            .filter(|c| c.ok && c.format == fmt)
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
