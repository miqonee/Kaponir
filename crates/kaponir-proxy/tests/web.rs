//! Web UI API: предпросмотр без записи, «только в этом тексте», правила с пересборкой движка,
//! решения по журналу, защита от DNS rebinding.

use kaponir_core::rules::{Rule, RuleFile, ScopedRules};
use kaponir_core::{Engine, Lexicon, Scope};
use kaponir_proxy::{ProxyConfig, RuleSet, S1Settings, State};
use kaponir_vault::SqliteVault;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

/// Правила в памяти вместо файлов `KAPONIR_HOME/rules`.
#[derive(Default)]
struct MemControl {
    sets: Mutex<Vec<(Scope, RuleFile)>>,
    s1: Mutex<(kaponir_s1::Settings, Option<String>)>,
}

impl MemControl {
    fn scoped(&self) -> Vec<ScopedRules> {
        self.sets
            .lock()
            .unwrap()
            .iter()
            .map(|(scope, file)| ScopedRules {
                scope: *scope,
                file: file.clone(),
            })
            .collect()
    }

    fn file<T>(&self, scope: Scope, f: impl FnOnce(&mut RuleFile) -> T) -> T {
        let mut sets = self.sets.lock().unwrap();
        if !sets.iter().any(|(s, _)| *s == scope) {
            sets.push((scope, RuleFile::default()));
        }
        f(&mut sets.iter_mut().find(|(s, _)| *s == scope).unwrap().1)
    }
}

impl kaponir_proxy::RuleReader for MemControl {
    fn rules(&self) -> anyhow::Result<Vec<RuleSet>> {
        Ok(self
            .scoped()
            .into_iter()
            .map(|s| RuleSet {
                scope: s.scope,
                location: "mem".into(),
                file: s.file,
            })
            .collect())
    }
}

impl kaponir_proxy::DecisionStore for MemControl {
    fn prepare_decision<'a>(
        &'a self,
        scope: kaponir_core::Scope,
        revision: Option<&'a str>,
        change: kaponir_proxy::RuleChange<'a>,
    ) -> Result<kaponir_proxy::decisions::Prepared<'a>, kaponir_proxy::RuleEditError> {
        Ok(kaponir_proxy::decisions::Prepared::in_memory(
            self, scope, revision, change,
        ))
    }
}

impl kaponir_proxy::RuleEditor for MemControl {
    fn add_rule(&self, scope: Scope, rule: Rule) -> anyhow::Result<()> {
        kaponir_recognizers::RulesRecognizer::new(&[ScopedRules {
            scope,
            file: RuleFile {
                rules: vec![rule.clone()],
                ..RuleFile::default()
            },
        }])?;
        self.file(scope, |f| f.rules.push(rule));
        Ok(())
    }
    fn remove_rule(&self, scope: Scope, index: usize) -> anyhow::Result<Rule> {
        self.file(scope, |f| {
            (index < f.rules.len()).then(|| f.rules.remove(index))
        })
        .ok_or_else(|| anyhow::anyhow!("no rule #{index}"))
    }
    fn set_rule_disabled(
        &self,
        scope: Scope,
        index: usize,
        revision: &str,
        disabled: bool,
    ) -> anyhow::Result<()> {
        self.file(scope, |file| {
            anyhow::ensure!(
                blake3::hash(&serde_json::to_vec(file)?).to_hex().as_str() == revision,
                "rules changed"
            );
            file.rules
                .get_mut(index)
                .ok_or_else(|| anyhow::anyhow!("rule missing"))?
                .disabled = disabled;
            Ok(())
        })
    }
    fn set_corp_domains(&self, scope: Scope, domains: &[String]) -> anyhow::Result<()> {
        self.file(scope, |f| {
            f.corp
                .domain_rule_ids
                .retain(|name, _| domains.contains(name));
            f.corp.domains = domains.to_vec();
        });
        Ok(())
    }
    fn set_managed_domains(
        &self,
        scope: Scope,
        corp: &kaponir_core::rules::CorpSection,
        _: &str,
    ) -> anyhow::Result<Engine> {
        self.file(scope, |f| f.corp = corp.clone());
        self.build_engine()
    }
    fn build_engine(&self) -> anyhow::Result<Engine> {
        let rules = self.scoped();
        let settings = self.s1_settings()?;
        let s1 = kaponir_s1::build(&settings, std::path::Path::new(""), &rules)?;
        Ok(engine(&rules, s1))
    }
}

impl kaponir_proxy::PackManager for MemControl {}

impl kaponir_proxy::SettingsTransfer for MemControl {}

impl kaponir_proxy::S1Settings for MemControl {
    fn s1_settings(&self) -> anyhow::Result<kaponir_s1::Settings> {
        Ok(self.s1.lock().unwrap().0.clone())
    }
    fn s1_local_model_available(&self) -> anyhow::Result<bool> {
        Ok(false)
    }
    fn set_s1(&self, settings: &kaponir_s1::Settings, key: Option<&str>) -> anyhow::Result<()> {
        let mut settings = settings.clone();
        settings.http.token = key.map(str::to_owned);
        kaponir_s1::build(&settings, std::path::Path::new(""), &self.scoped())?;
        *self.s1.lock().unwrap() = (settings, key.map(str::to_owned));
        Ok(())
    }
}

fn engine(rules: &[ScopedRules], s1: Option<kaponir_core::s1::S1Config>) -> Engine {
    let mut b = Engine::builder([9; 32]);
    for id in ["lang-en", "domain-tech", "domain-web"] {
        b = b.pack(kaponir_packs::builtin(id).unwrap());
    }
    for r in kaponir_recognizers::builtin() {
        b = b.recognizer(r);
    }
    b = b.lexicon(&Lexicon::default());
    if let Some(s1) = s1 {
        b = b.s1(s1);
    }
    for set in rules {
        b = b.lexicon(&set.file.lexicon());
    }
    if !rules.is_empty() {
        b = b.recognizer(Box::new(
            kaponir_recognizers::RulesRecognizer::new(rules).unwrap(),
        ));
    }
    b.build().unwrap()
}

async fn spawn(token: Option<&str>) -> String {
    spawn_with_worker(token, None).await
}

async fn spawn_with_worker(token: Option<&str>, worker_url: Option<String>) -> String {
    let cfg = ProxyConfig {
        api_token: token.map(Into::into),
        worker_url,
        ..ProxyConfig::default()
    };
    let st = State::new(
        engine(&[], None),
        SqliteVault::open_in_memory(&[1; 32]).unwrap(),
        "me",
        cfg,
    )
    .unwrap()
    .with_control(Box::<MemControl>::default());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(l, kaponir_proxy::router(Arc::new(st)))
            .await
            .unwrap()
    });
    format!("http://{addr}")
}

async fn call(method: &str, url: String, body: Option<Value>) -> (u16, Value) {
    let c = reqwest::Client::new();
    let mut req = match method {
        "GET" => c.get(url),
        "POST" => c.post(url),
        "PUT" => c.put(url),
        "DELETE" => c.delete(url),
        _ => unreachable!(),
    };
    if let Some(b) = body {
        req = req
            .header("content-type", "application/json")
            .body(b.to_string());
    }
    let r = req.send().await.unwrap();
    let status = r.status().as_u16();
    let text = r.text().await.unwrap();
    (
        status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

async fn mask(base: &str, text: &str, extra: Value) -> Value {
    let mut body = json!({"text": text});
    body.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    let (s, v) = call("POST", format!("{base}/api/v1/ui/mask"), Some(body)).await;
    assert_eq!(s, 200, "{v}");
    v
}

async fn entries(base: &str) -> i64 {
    call("GET", format!("{base}/api/v1/ui/info"), None).await.1["stats"]["entries"]
        .as_i64()
        .unwrap()
}

const PATH_TEXT: &str = "deploy to /srv/zorgbilling/releases";

#[tokio::test]
async fn git_changelog_is_not_added_to_findings_by_background_model() {
    const CHANGELOG: &str = "- `94f0e50` — смешанные находки остаются открытыми; добавлено распознавание проверенных вложенных файлов Effect.\n- `54cce76` — фоновый анализ учитывает действующие правила и распознаёт списки по контексту.\n- `ecd3d38` — единый экран управления наборами правил и предпросмотр совпадений для пользовательских правил.";
    const SHORT_PRIVATE: &str = "f0e122d";
    const FULL: &str = "5aebaf14d377787c8bace00dcb7d582d56e49076";
    const EXPLICIT: &str = "a4abaf1fd87787c8bace01dcb7d582d567490708";
    const SECRET: &str = "FixtureOnly_987654321";
    let seen = Arc::new(Mutex::new(Vec::new()));
    let recorded = seen.clone();
    let fixture = axum::Router::new().route("/v1/chat/completions", axum::routing::post(
        move |axum::Json(body): axum::Json<Value>| {
            let recorded = recorded.clone();
            async move {
                let input: Value = serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
                let reply = if let Some(source) = input["source"].as_str() {
                    recorded.lock().unwrap().push(source.to_string());
                    let candidates = ["94f0e50", "54cce76", "ecd3d38", SHORT_PRIVATE, FULL, EXPLICIT]
                        .into_iter().filter(|v| source.contains(v))
                        .map(|v| json!({"value":v,"kind":"CUSTOM","confidence":0.95}))
                        .collect::<Vec<_>>();
                    json!({"candidates":candidates})
                } else {
                    let decisions = input["candidates"].as_array().unwrap().iter()
                        .map(|candidate| json!({
                            "kind":"CUSTOM", "scope":"team", "confidence":0.95,
                            "action":"keep", "value":candidate["value"]
                        })).collect::<Vec<_>>();
                    json!({"decisions":decisions})
                };
                axum::Json(json!({"choices":[{"message":{"role":"assistant","content":reply.to_string()},"finish_reason":"stop"}]}))
            }
        }
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, fixture).await.unwrap() });
    let base = spawn(None).await;
    let review_url = format!("{base}/api/v1/ui/review");
    mask(&base, CHANGELOG, json!({"commit":true})).await;
    assert_eq!(
        call("GET", review_url.clone(), None).await.1["items"],
        json!([])
    );

    let (status, response) = call(
        "PUT",
        format!("{base}/api/v1/ui/analysis"),
        Some(json!({"settings":{
            "provider":"api", "url":format!("{upstream}/v1/chat/completions"), "model":"fixture",
            "enabled":true, "background":true, "auto_review":false, "auto_apply":true
        }})),
    )
    .await;
    assert_eq!(status, 200, "{response}");
    let masked = mask(
        &base,
        &format!("{CHANGELOG}\npassword: {SECRET}"),
        json!({}),
    )
    .await;
    assert!(!masked["text"].as_str().unwrap().contains(SECRET));
    let rules_url = format!("{base}/api/v1/rules");
    let before_rules = call("GET", rules_url.clone(), None).await;
    let original = format!("{CHANGELOG}\ncommit {EXPLICIT}\n");
    let mixed = format!("{CHANGELOG}\nproject 94f0e50\nvalue={SHORT_PRIVATE}\nchecksum={FULL}");
    let analyze = format!("{base}/api/v1/ui/analysis/documents");
    let (status, response) = call(
        "POST",
        analyze.clone(),
        Some(json!({"documents":[{"name":"git-release","text":original}]})),
    )
    .await;
    assert_eq!(status, 200, "{response}");
    wait_for_review_jobs(&base, 1).await;
    assert_eq!(
        call("GET", review_url.clone(), None).await.1["items"],
        json!([])
    );

    let (status, response) = call(
        "POST",
        analyze,
        Some(json!({"documents":[{"name":"git-mixed","text":mixed}]})),
    )
    .await;
    assert_eq!(status, 200, "{response}");
    wait_for_review_jobs(&base, 2).await;
    let result = call("GET", review_url, None).await.1;
    let mut values = result["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["value"].as_str().unwrap())
        .collect::<Vec<_>>();
    values.sort_unstable();
    assert_eq!(values, [FULL, "94f0e50", SHORT_PRIVATE], "{result}");
    assert_eq!(call("GET", rules_url, None).await, before_rules);
    assert_eq!(seen.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn deferred_review_batches_detector_findings_from_one_question() {
    assert_eq!(run_review_timing("after_answer").await, [2]);
}

#[tokio::test]
async fn immediate_review_processes_the_same_findings_in_two_calls() {
    assert_eq!(run_review_timing("as_found").await, [1, 1]);
}

async fn run_review_timing(timing: &str) -> Vec<usize> {
    let packets = Arc::new(Mutex::new(Vec::new()));
    let model_packets = packets.clone();
    let chat_payloads = Arc::new(Mutex::new(Vec::new()));
    let upstream_payloads = chat_payloads.clone();
    let service = axum::Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
            let model_packets = model_packets.clone();
            let upstream_payloads = upstream_payloads.clone();
            async move {
                if body["model"] == "chat" {
                    upstream_payloads.lock().unwrap().push(body.clone());
                }
                let (message, finish) = if body["model"] == "fixture-review" {
                    let input: Value = serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
                    let items = input["items"].as_array().unwrap();
                    model_packets.lock().unwrap().push(items.len());
                    let decisions = items.iter().map(|item| json!({"id":item["id"], "action":"review",
                        "kind":"PROJ", "scope":"team", "confidence":0.7, "reason":"Insufficient context."})).collect::<Vec<_>>();
                    (json!({"role":"assistant","content":json!({"decisions":decisions}).to_string()}), "stop")
                } else if body["messages"].as_array().unwrap().len() == 1 {
                    (json!({"role":"assistant","content":null,"tool_calls":[{"id":"call_1","type":"function","function":{"name":"lookup","arguments":"{}"}}]}), "tool_calls")
                } else {
                    (json!({"role":"assistant","content":"Done."}), "stop")
                };
                axum::Json(json!({"choices":[{"index":0,"message":message,"finish_reason":finish}]}))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });

    let st = State::new(
        engine(&[], None),
        SqliteVault::open_in_memory(&[1; 32]).unwrap(),
        "me",
        ProxyConfig {
            openai_upstream: upstream.clone(),
            system_hint: false,
            ..ProxyConfig::default()
        },
    )
    .unwrap()
    .with_control(Box::<MemControl>::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, kaponir_proxy::router(Arc::new(st)))
            .await
            .unwrap()
    });

    let (status, saved) = call("PUT", format!("{base}/api/v1/ui/analysis"), Some(json!({"settings":{
        "provider":"api", "url":format!("{upstream}/v1/chat/completions"), "model":"fixture-review",
        "enabled":true, "background":false, "auto_review":true, "review_timing":timing, "auto_apply":false
    }}))).await;
    assert_eq!(status, 200, "{saved}");
    const CREDENTIAL: &str = "FixtureOnly_987654321";
    let user = json!({"role":"user","content":format!("{PATH_TEXT}\npassword: {CREDENTIAL}")});
    let chat = format!("{base}/v1/chat/completions");
    let (status, first) = call(
        "POST",
        chat.clone(),
        Some(json!({"model":"chat","messages":[user]})),
    )
    .await;
    assert_eq!(status, 200, "{first}");
    assert_eq!(first["choices"][0]["finish_reason"], "tool_calls");
    assert!(
        !chat_payloads.lock().unwrap()[0]
            .to_string()
            .contains(CREDENTIAL)
    );
    let deferred = timing == "after_answer";
    let waiting = if deferred {
        let (_, waiting) = call("GET", format!("{base}/api/v1/ui/jobs"), None).await;
        assert_eq!(waiting["jobs"][0]["state"], "collecting", "{waiting}");
        assert!(packets.lock().unwrap().is_empty());
        waiting
    } else {
        wait_for_review_jobs(&base, 1).await
    };

    let (status, reply) = call("POST", chat, Some(json!({"model":"chat","messages":[
        user, first["choices"][0]["message"], {"role":"tool","tool_call_id":"call_1","content":"deploy to /srv/UncertainReview/releases"}
    ]}))).await;
    assert_eq!(status, 200, "{reply}");
    let jobs = wait_for_review_jobs(&base, if deferred { 1 } else { 2 }).await;
    if deferred {
        let job = &jobs["jobs"][0];
        assert_eq!(job["id"], waiting["jobs"][0]["id"]);
        assert_eq!(job["question"]["requests"], 2);
        assert_eq!(job["question"]["detector_findings"], 2);
        let (_, findings) = call(
            "GET",
            format!(
                "{base}/api/v1/ui/review?learning_job={}",
                job["id"].as_str().unwrap()
            ),
            None,
        )
        .await;
        let items = findings["items"].as_array().unwrap();
        assert_eq!(items.len(), 2, "{findings}");
        assert!(
            items
                .iter()
                .all(|item| item["recommendation"]["job_id"] == job["id"])
        );
    }
    packets.lock().unwrap().clone()
}

async fn wait_for_review_jobs(base: &str, count: usize) -> Value {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let (_, result) = call("GET", format!("{base}/api/v1/ui/jobs"), None).await;
            let jobs = result["jobs"].as_array().unwrap();
            assert!(jobs.len() <= count, "{result}");
            assert!(jobs.iter().all(|job| job["state"] != "failed"), "{result}");
            if jobs.len() == count && jobs.iter().all(|job| job["state"] == "succeeded") {
                break result;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("review jobs did not finish")
}

#[tokio::test]
async fn grouped_close_updates_only_explicit_compatible_occurrences() {
    let vault = SqliteVault::open_in_memory(&[1; 32]).unwrap();
    // Keep the relative order without racing the server's expired-entry cleanup.
    let start = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
        - 4;
    for (name, source, scope, offset) in [
        ("a", "doc-a", "team", 4),
        ("b", "doc-b", "team", 3),
        ("unselected", "doc-c", "team", 2),
        ("personal", "doc-d", "personal", 1),
    ] {
        let updated = start + offset;
        let id = format!("learning:entry:{name}");
        let record = json!({
            "id": id, "job_id": format!("document/{source}"), "source": source,
            "created": updated, "updated": updated, "value": "SyntheticFixtureProject",
            "quote": format!("{source}: SyntheticFixtureProject"), "kind": "PROJ",
            "scope": scope, "model": "", "classifier": "", "state": "pending",
            "reason": "", "rule_id": "", "automatic": false,
        });
        vault
            .put_app_record(
                &id,
                "learning-entry-pending",
                &serde_json::to_vec(&record).unwrap(),
            )
            .unwrap();
    }
    let st = State::new(engine(&[], None), vault, "me", ProxyConfig::default())
        .unwrap()
        .with_control(Box::<MemControl>::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, kaponir_proxy::router(Arc::new(st)))
            .await
            .unwrap();
    });

    let review = format!("{base}/api/v1/ui/review");
    let (status, before) = call("GET", review.clone(), None).await;
    assert_eq!(status, 200, "{before}");
    let cards = before["items"].as_array().unwrap();
    assert_eq!(cards.len(), 2, "{before}");
    let group = cards.iter().find(|row| row["scope"] == "team").unwrap();
    assert_eq!(group["id"], "learning:entry:a", "{before}");
    assert_eq!(group["occurrence_keys"].as_array().unwrap().len(), 3);

    let (status, result) = call(
        "POST",
        format!("{review}/learning/learning:entry:a/reject"),
        Some(json!({
            "seen_excerpt": group["excerpt_id"],
            "occurrences": [
                "learning:learning:entry:a", "learning:learning:entry:b",
                "learning:learning:entry:b", "learning:learning:entry:personal", "missing",
            ],
        })),
    )
    .await;
    assert_eq!(status, 200, "{result}");
    assert_eq!(result["updated"], 2, "{result}");
    let (_, after) = call("GET", format!("{review}?status=all"), None).await;
    let remaining = after["items"].as_array().unwrap();
    for (id, state) in [
        ("learning:entry:a", "rejected"),
        ("learning:entry:b", "rejected"),
        ("learning:entry:unselected", "pending"),
        ("learning:entry:personal", "pending"),
    ] {
        assert!(
            remaining
                .iter()
                .any(|row| row["id"] == id && row["state"] == state),
            "{id} should be {state}: {after}",
        );
    }
    let (_, rules) = call("GET", format!("{base}/api/v1/rules"), None).await;
    assert!(!rules.to_string().contains("SyntheticFixtureProject"));
}

#[tokio::test]
async fn unified_review_distinguishes_closing_exceptions_and_rollback() {
    let base = spawn(None).await;
    mask(&base, PATH_TEXT, json!({"commit":true})).await;
    let (_, list) = call("GET", format!("{base}/api/v1/ui/review"), None).await;
    let item = &list["items"][0];
    let id = item["id"].as_str().unwrap();
    assert_eq!(item["origin"], "detector");
    assert_eq!(item["kind"], "PATH");
    let path = format!("{base}/api/v1/ui/review/detector/{id}");
    assert_eq!(
        call("POST", format!("{path}/dismiss"), Some(json!({})))
            .await
            .0,
        200
    );
    assert!(
        call("GET", format!("{base}/api/v1/rules"), None)
            .await
            .1
            .to_string()
            .find("review-")
            .is_none()
    );
    assert_eq!(
        call("GET", format!("{base}/api/v1/ui/review"), None)
            .await
            .1["pending"],
        0
    );
    assert_eq!(
        call("POST", format!("{path}/reopen"), Some(json!({})))
            .await
            .0,
        200
    );
    assert_eq!(
        call(
            "POST",
            format!("{path}/keep"),
            Some(json!({"scope":"team"}))
        )
        .await
        .0,
        200
    );
    let masked = mask(&base, PATH_TEXT, json!({})).await;
    assert_eq!(masked["text"], PATH_TEXT);
    assert_eq!(
        call("POST", format!("{path}/rollback"), Some(json!({})))
            .await
            .0,
        200
    );
    assert!(
        mask(&base, PATH_TEXT, json!({})).await["text"]
            .as_str()
            .unwrap()
            .contains("ANON_PATH")
    );
    assert_eq!(
        call(
            "POST",
            format!("{path}/mask"),
            Some(json!({"kind":"USER","scope":"personal"}))
        )
        .await
        .0,
        200
    );
    let rules = call("GET", format!("{base}/api/v1/rules"), None).await.1;
    assert!(rules.to_string().contains("identity"), "{rules}");
}

#[tokio::test]
async fn model_review_is_async_durable_and_stale_results_cannot_be_applied() {
    async fn model(axum::Json(body): axum::Json<Value>) -> axum::Json<Value> {
        let input: Value =
            serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
        for item in input["items"].as_array().unwrap() {
            let id = item["id"].as_str().unwrap();
            assert_eq!(id.len(), 24);
            assert!(id.bytes().all(|b| b.is_ascii_hexdigit()));
            assert!(
                item["marked_record"]
                    .as_str()
                    .unwrap()
                    .contains(&format!("[[TARGET:{id}]]"))
            );
            assert!(item.get("kind").is_none());
            assert!(item.get("probability").is_none());
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let decisions: Vec<_> = input["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| !item["context"].as_str().unwrap().contains("InvalidPacket"))
            .map(|item| {
                let (verdict, reason) = if item["context"]
                    .as_str()
                    .unwrap()
                    .contains("UncertainReview")
                {
                    ("review", "Context does not establish confidentiality.")
                } else {
                    ("mask", "A private project in the quoted path.")
                };
                json!({"id":item["id"],"verdict":verdict,"reason":reason})
            })
            .collect();
        axum::Json(
            json!({"choices":[{"finish_reason":"stop","message":{"content":json!({"decisions":decisions}).to_string()}}]}),
        )
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            axum::Router::new().route("/v1/chat/completions", axum::routing::post(model)),
        )
        .await
        .unwrap()
    });
    let base = spawn(None).await;
    let mut settings = call("GET", format!("{base}/api/v1/ui/analysis"), None)
        .await
        .1["settings"]
        .clone();
    settings["provider"] = json!("api");
    settings["url"] = json!(format!("http://{addr}/v1/chat/completions"));
    settings["model"] = json!("fixture-review");
    assert_eq!(
        call(
            "PUT",
            format!("{base}/api/v1/ui/analysis"),
            Some(json!({"settings":settings}))
        )
        .await
        .0,
        200
    );
    mask(&base, PATH_TEXT, json!({"commit":true})).await;
    let (_, list) = call("GET", format!("{base}/api/v1/ui/review"), None).await;
    let source = list["sources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["role"] == "analysis")
        .unwrap();
    assert_eq!(source["supports_scenarios"], false);
    assert_eq!(source["scenario"], "D");
    let item = list["items"][0].clone();
    let key = item["key"].clone();
    let (_, job) = call(
        "POST",
        format!("{base}/api/v1/ui/review/jobs"),
        Some(json!({"keys":[key],"model_source":"analysis","scenario":"A"})),
    )
    .await;
    assert_eq!(job["state"], "queued");
    assert_eq!(job["source"]["scenario"], "D");
    // No long rule lock is held while awaiting the model.
    assert_eq!(
        call(
            "POST",
            format!("{base}/api/v1/rules"),
            Some(json!({"scope":"personal","rule":{"kind":"PROJ","value":"UnrelatedProject"}}))
        )
        .await
        .0,
        200
    );
    let mut state = Value::Null;
    for _ in 0..100 {
        state = call(
            "GET",
            format!(
                "{base}/api/v1/ui/review/jobs/{}",
                job["id"].as_str().unwrap()
            ),
            None,
        )
        .await
        .1;
        if state["state"] == "succeeded" || state["state"] == "failed" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(state["state"], "succeeded", "{state}");
    let (_, list) = call("GET", format!("{base}/api/v1/ui/review"), None).await;
    assert_eq!(list["items"][0]["probability"], item["probability"]);
    assert_eq!(list["items"][0]["recommendation"]["kind"], item["kind"]);
    assert_eq!(list["items"][0]["recommendation"]["verdict_only"], true);
    let review_url = format!("{base}/api/v1/ui/review");
    let finding_key = key.as_str().unwrap();
    for (filter, total) in [("pending", 1), ("proposals", 1), ("without_proposals", 0)] {
        let (status, page) = call(
            "GET",
            format!("{review_url}?keys={finding_key}&status={filter}&limit=1"),
            None,
        )
        .await;
        assert_eq!(status, 200, "{page}");
        assert_eq!(page["total"], total, "{filter}: {page}");
    }
    let (status, result) = call(
        "POST",
        format!(
            "{review_url}/detector/{}/decline-proposal",
            item["id"].as_str().unwrap()
        ),
        Some(json!({"proposal_id":list["items"][0]["proposal"]["id"]})),
    )
    .await;
    assert_eq!(status, 200, "{result}");
    let (status, selection) = call(
        "POST",
        format!("{review_url}/selection"),
        Some(json!({"keys":finding_key,"status":"without_proposals"})),
    )
    .await;
    assert_eq!(status, 200, "{selection}");
    assert_eq!(selection["total"], 1);
    let rules = call("GET", format!("{base}/api/v1/rules"), None).await.1;
    assert!(!rules.to_string().contains("review-"));
    mask(
        &base,
        &format!("New context: {PATH_TEXT}"),
        json!({"commit":true}),
    )
    .await;
    let (_, list) = call("GET", format!("{base}/api/v1/ui/review"), None).await;
    assert_eq!(list["items"][0]["recommendation"]["state"], "stale");
    let (status, _) = call(
        "POST",
        format!(
            "{base}/api/v1/ui/review/detector/{}/apply",
            item["id"].as_str().unwrap()
        ),
        Some(json!({"use_recommendation":true})),
    )
    .await;
    assert_eq!(status, 400);
    // Omitting a decision invalidates the packet.
    mask(
        &base,
        &format!("InvalidPacket: {PATH_TEXT}"),
        json!({"commit":true}),
    )
    .await;
    let (_, invalid) = call(
        "POST",
        format!("{base}/api/v1/ui/review/jobs"),
        Some(json!({"keys":[key],"model_source":"analysis"})),
    )
    .await;
    for _ in 0..100 {
        state = call(
            "GET",
            format!(
                "{base}/api/v1/ui/review/jobs/{}",
                invalid["id"].as_str().unwrap()
            ),
            None,
        )
        .await
        .1;
        if state["state"] == "failed" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(state["state"], "failed");
    assert_eq!(state["error"], "invalid_classification_response");
    let (_, list) = call("GET", format!("{base}/api/v1/ui/review"), None).await;
    assert_eq!(list["items"][0]["probability"], item["probability"]);
    assert_eq!(list["items"][0]["recommendation"]["state"], "failed");
    // A completed model request may still have no actionable recommendation.
    mask(
        &base,
        "deploy to /srv/UncertainReview/releases",
        json!({"commit":true}),
    )
    .await;
    let (_, pending) = call("GET", format!("{base}/api/v1/ui/review"), None).await;
    let uncertain = pending["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["value"] == "UncertainReview")
        .unwrap();
    let (_, review) = call(
        "POST",
        format!("{base}/api/v1/ui/review/jobs"),
        Some(json!({"keys":[uncertain["key"]],"model_source":"analysis"})),
    )
    .await;
    for _ in 0..100 {
        state = call(
            "GET",
            format!(
                "{base}/api/v1/ui/review/jobs/{}",
                review["id"].as_str().unwrap()
            ),
            None,
        )
        .await
        .1;
        if matches!(state["state"].as_str(), Some("succeeded" | "failed")) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(state["state"], "succeeded");
    let (_, pending) = call("GET", format!("{base}/api/v1/ui/review"), None).await;
    let uncertain = pending["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["value"] == "UncertainReview")
        .unwrap();
    assert_eq!(uncertain["state"], "open");
    assert_eq!(uncertain["recommendation"]["state"], "needs_review");
    let (status, rejected) = call(
        "POST",
        format!(
            "{base}/api/v1/ui/review/detector/{}/apply",
            uncertain["id"].as_str().unwrap()
        ),
        Some(json!({"use_recommendation":true})),
    )
    .await;
    assert_eq!(status, 400);
    assert!(rejected.to_string().contains("review_inconclusive"));
    assert_eq!(
        call("GET", format!("{base}/api/v1/rules"), None).await.1,
        rules
    );
}

#[tokio::test]
async fn model_review_isolates_bad_rows_but_rejects_ambiguous_packet_identity() {
    async fn model(axum::Json(body): axum::Json<Value>) -> axum::Json<Value> {
        let items = body["input"]["items"].as_array().unwrap();
        let duplicate = items
            .iter()
            .any(|item| item["value"] == "zorgduplicatefirst");
        let decisions: Vec<_> = items
            .iter()
            .map(|item| {
                json!({"id":if duplicate {&items[0]["id"]} else {&item["id"]},
                "action":"mask","kind":if item["value"] == "zorginvalidrow" {"NOT_A_KIND"} else {"PROJ"},
                "scope":"team","confidence":0.97,"reason":"A private project in this deployment path."})
            })
            .collect();
        axum::Json(json!({"decisions":decisions}))
    }
    async fn finished(base: &str, id: &Value) -> Value {
        for _ in 0..100 {
            let state = call(
                "GET",
                format!("{base}/api/v1/ui/review/jobs/{}", id.as_str().unwrap()),
                None,
            )
            .await
            .1;
            if matches!(state["state"].as_str(), Some("succeeded" | "failed")) {
                return state;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("review job did not finish")
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            axum::Router::new().route("/evaluate", axum::routing::post(model)),
        )
        .await
        .unwrap()
    });
    let base = spawn_with_worker(None, Some(format!("http://{addr}"))).await;
    let mut settings = call("GET", format!("{base}/api/v1/ui/analysis"), None)
        .await
        .1["settings"]
        .clone();
    settings["provider"] = json!("local");
    settings["inference"]["batch_size"] = json!(2);
    assert_eq!(
        call(
            "PUT",
            format!("{base}/api/v1/ui/analysis"),
            Some(json!({"settings":settings})),
        )
        .await
        .0,
        200
    );
    let rules = call("GET", format!("{base}/api/v1/rules"), None).await.1;
    mask(
        &base,
        "deploy /srv/zorgvalidfirst/releases and /srv/zorginvalidrow/releases and /srv/zorgvalidlater/releases",
        json!({"commit":true}),
    )
    .await;
    let (_, list) = call("GET", format!("{base}/api/v1/ui/review"), None).await;
    let names = ["zorgvalidfirst", "zorginvalidrow", "zorgvalidlater"];
    let selected: Vec<_> = names
        .iter()
        .map(|name| {
            list["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item["value"] == *name)
                .unwrap_or_else(|| panic!("missing review item {name}: {list}"))
                .clone()
        })
        .collect();
    let (_, job) = call(
        "POST",
        format!("{base}/api/v1/ui/review/jobs"),
        Some(json!({"keys":selected.iter().map(|i|&i["key"]).collect::<Vec<_>>(),"model_source":"analysis"})),
    )
    .await;
    let state = finished(&base, &job["id"]).await;
    assert_eq!(state["state"], "failed", "{state}");
    assert_eq!(state["completed"], 3);
    assert_eq!(state["failed"], 1);
    assert_eq!(state["error"], "review_partial_failure");
    let (_, list) = call("GET", format!("{base}/api/v1/ui/review"), None).await;
    for item in &selected {
        let rec = &list["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["key"] == item["key"])
            .unwrap()["recommendation"];
        if item["value"] == "zorginvalidrow" {
            assert_eq!(rec["state"], "failed");
            assert_eq!(rec["error"], "invalid_classification_response");
            assert_eq!(rec["detail"], "review_unknown_kind");
            assert!(rec.get("action").is_none());
            assert!(rec.get("kind").is_none());
            assert_eq!(
                call(
                    "POST",
                    format!(
                        "{base}/api/v1/ui/review/detector/{}/apply",
                        item["id"].as_str().unwrap()
                    ),
                    Some(json!({"use_recommendation":true})),
                )
                .await
                .0,
                400
            );
        } else {
            assert_eq!(rec["state"], "succeeded");
            assert_eq!(rec["kind"], "PROJ");
        }
    }
    assert_eq!(
        call("GET", format!("{base}/api/v1/rules"), None).await.1,
        rules
    );

    mask(
        &base,
        "deploy /srv/zorgduplicatefirst/releases and /srv/zorgduplicatesecond/releases",
        json!({"commit":true}),
    )
    .await;
    let (_, list) = call("GET", format!("{base}/api/v1/ui/review"), None).await;
    let selected: Vec<_> = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| {
            matches!(
                item["value"].as_str(),
                Some("zorgduplicatefirst" | "zorgduplicatesecond")
            )
        })
        .collect();
    assert_eq!(selected.len(), 2);
    let (_, job) = call(
        "POST", format!("{base}/api/v1/ui/review/jobs"),
        Some(json!({"keys":selected.iter().map(|i|&i["key"]).collect::<Vec<_>>(),"model_source":"analysis"})),
    ).await;
    let state = finished(&base, &job["id"]).await;
    assert_eq!(state["state"], "failed");
    assert_eq!(state["completed"], 0);
    assert_eq!(state["error"], "invalid_classification_response");
    let (_, list) = call("GET", format!("{base}/api/v1/ui/review"), None).await;
    for item in selected {
        let rec = &list["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["key"] == item["key"])
            .unwrap()["recommendation"];
        assert_eq!(rec["state"], "failed");
        assert_eq!(rec["detail"], "review_response_ids");
    }
    // Retry ambiguous replies individually without reusing any previous decision.
    let (status, retry) = call(
        "POST",
        format!(
            "{base}/api/v1/ui/review/jobs/{}/retry",
            job["id"].as_str().unwrap()
        ),
        Some(json!({"request_id":"single-row-retry"})),
    )
    .await;
    assert_eq!(status, 200, "{retry}");
    let recovered = finished(&base, &retry["id"]).await;
    assert_eq!(recovered["state"], "succeeded", "{recovered}");
    assert_eq!(recovered["completed"], 2);
    assert_eq!(
        call("GET", format!("{base}/api/v1/rules"), None).await.1,
        rules
    );
}

#[tokio::test]
async fn preview_does_not_persist_commit_does() {
    let base = spawn(None).await;
    let v = mask(&base, PATH_TEXT, json!({})).await;
    assert_eq!(v["text"], "deploy to /srv/ANON_PATH_1/releases");
    assert!(!v["explain"].as_array().unwrap().is_empty());
    assert_eq!(
        entries(&base).await,
        0,
        "preview must not write to the vault"
    );
    let (_, j) = call("GET", format!("{base}/api/v1/journal"), None).await;
    assert_eq!(
        j.as_array().unwrap().len(),
        0,
        "preview must not write to the journal"
    );

    let v = mask(&base, PATH_TEXT, json!({"commit": true})).await;
    assert_eq!(v["text"], "deploy to /srv/ANON_PATH_1/releases");
    assert_eq!(entries(&base).await, 1);
    let (_, r) = call(
        "POST",
        format!("{base}/api/v1/ui/restore"),
        Some(json!({"text": "see /srv/anon_path_1/x"})),
    )
    .await;
    assert_eq!(r["text"], "see /srv/zorgbilling/x");
    assert_eq!(r["restored"], 1);
}

#[tokio::test]
async fn adhoc_values_apply_to_one_request() {
    let base = spawn(None).await;
    let text = "billing is slow; billing-api-7f9 restarted";
    let v = mask(
        &base,
        text,
        json!({"adhoc": [{"value": "billing", "kind": "svc"}]}),
    )
    .await;
    assert_eq!(
        v["text"],
        "ANON_SVC_1 is slow; anon-svc-1-api-7f9 restarted"
    );
    assert_eq!(v["replacements"][0]["recognizer"], "session");
    let v = mask(&base, text, json!({})).await;
    assert_eq!(v["text"], text);
}

#[tokio::test]
async fn explicit_short_selections_apply_only_to_whole_values_in_this_text() {
    let base = spawn(None).await;
    let text = "q7 q73 q7_1 q7";
    let masked = mask(
        &base,
        text,
        json!({"adhoc":[{"value":"q7","kind":"CUSTOM"}],"commit":true}),
    )
    .await;
    assert_eq!(masked["replacements"].as_array().unwrap().len(), 2);
    assert!(masked["text"].as_str().unwrap().contains("q73"));
    assert!(masked["text"].as_str().unwrap().contains("q7_1"));
    let (_, restored) = call(
        "POST",
        format!("{base}/api/v1/ui/restore"),
        Some(json!({"text":masked["text"]})),
    )
    .await;
    assert_eq!(restored["text"], text);
    assert_eq!(mask(&base, text, json!({})).await["text"], text);
}

#[tokio::test]
async fn rules_reload_engine() {
    let base = spawn(None).await;
    let text = "billing talks to api.acme-corp.io";
    let (s, v) = call(
        "POST",
        format!("{base}/api/v1/rules"),
        Some(json!({"scope": "team", "rule": {"kind": "svc", "value": "billing"}})),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(
        mask(&base, text, json!({})).await["replacements"][0]["scope"],
        "team"
    );

    let (s, _) = call(
        "PUT",
        format!("{base}/api/v1/rules/personal/domains"),
        Some(json!({"domains": ["acme-corp.io"]})),
    )
    .await;
    assert_eq!(s, 200);
    let v = mask(&base, text, json!({})).await;
    assert!(!v["text"].as_str().unwrap().contains("acme"), "{v}");

    let (_, sets) = call("GET", format!("{base}/api/v1/rules"), None).await;
    let team = sets
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["scope"] == "team")
        .unwrap();
    assert_eq!(team["file"]["rule"][0]["kind"], "SVC");

    let (s, _) = call("DELETE", format!("{base}/api/v1/rules/team/0"), None).await;
    assert_eq!(s, 200);
    assert!(
        mask(&base, text, json!({})).await["text"]
            .as_str()
            .unwrap()
            .starts_with("billing talks")
    );

    // Невалидные правила отклоняются, не попадая в контур.
    for bad in [
        json!({"scope": "personal", "rule": {"kind": "X", "regex": "("}}),
        json!({"scope": "personal", "rule": {"kind": "X", "value": "a", "regex": "b"}}),
        json!({"scope": "team", "rule": {"kind": "X", "value": "abc", "enforced": true}}),
        json!({"scope": "personal", "rule": {"kind": "a b", "value": "abc"}}),
    ] {
        assert_eq!(
            call("POST", format!("{base}/api/v1/rules"), Some(bad.clone()))
                .await
                .0,
            400,
            "{bad}"
        );
    }
    assert_eq!(
        call("DELETE", format!("{base}/api/v1/rules/team/5"), None)
            .await
            .0,
        400
    );
}

#[tokio::test]
async fn journal_decisions_become_rules() {
    let base = spawn(None).await;
    mask(&base, PATH_TEXT, json!({"commit": true})).await;
    mask(&base, "cd /srv/quuxledger/bin", json!({"commit": true})).await;
    let (_, rows) = call("GET", format!("{base}/api/v1/journal"), None).await;
    let rows = rows.as_array().unwrap();
    assert_eq!(rows.len(), 2, "{rows:?}");
    let id = |v: &str| {
        rows.iter().find(|r| r["value"] == v).unwrap()["id"]
            .as_i64()
            .unwrap()
    };

    let (status, error) = call(
        "POST",
        format!("{base}/api/v1/journal/decide"),
        Some(
            json!({"action": "mask", "ids": [id("zorgbilling"), id("quuxledger")], "kind": "dom"}),
        ),
    )
    .await;
    assert_eq!(status, 400);
    assert_eq!(error["error"]["message"], "use_domain_rules");

    // «Никогда не маскировать» → keep-правило, значение остаётся как есть.
    let (s, v) = call(
        "POST",
        format!("{base}/api/v1/journal/decide"),
        Some(json!({"action": "keep", "ids": [id("quuxledger")]})),
    )
    .await;
    assert_eq!((s, v["closed"].as_i64()), (200, Some(1)), "{v}");
    let v = mask(&base, "cd /srv/quuxledger/bin", json!({"commit": true})).await;
    assert_eq!(v["text"], "cd /srv/quuxledger/bin");
    assert_eq!(
        v["uncertain"], 0,
        "a value kept by a rule is decided, not uncertain"
    );

    // «Маскировать» с другим типом → значение маскируется и вне пути.
    let (s, _) = call(
        "POST",
        format!("{base}/api/v1/journal/decide"),
        Some(json!({"action": "mask", "ids": [id("zorgbilling")], "kind": "svc"})),
    )
    .await;
    assert_eq!(s, 200);
    assert_eq!(
        mask(&base, "zorgbilling is down", json!({})).await["text"],
        "ANON_SVC_1 is down"
    );

    let (_, open) = call("GET", format!("{base}/api/v1/journal?status=open"), None).await;
    assert_eq!(open.as_array().unwrap().len(), 0);
    let (_, all) = call("GET", format!("{base}/api/v1/journal?status=all"), None).await;
    let statuses: Vec<&str> = all
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["status"].as_str().unwrap())
        .collect();
    assert!(
        statuses.contains(&"kept") && statuses.contains(&"masked"),
        "{statuses:?}"
    );

    // Шаблон закрывает подходящие записи.
    mask(&base, "ls /srv/zzqledger", json!({"commit": true})).await;
    let (s, v) = call(
        "POST",
        format!("{base}/api/v1/journal/template"),
        Some(json!({"template": "{PROJ}", "scope": "personal"})),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["closed"], 1);
    assert_eq!(
        call(
            "POST",
            format!("{base}/api/v1/journal/template"),
            Some(json!({"template": "{oops"}))
        )
        .await
        .0,
        400
    );
}

#[tokio::test]
async fn mixed_discovery_approval_installs_domains_in_the_selected_scope() {
    let base = spawn(None).await;
    for saved in [false, true] {
        let name = if saved {
            "savedzone.example"
        } else {
            "manualzone.example"
        };
        let quote = format!("Internal DNS zone {name}");
        let documents = json!([{"name":"hosts","text":format!("{quote}. Budget: 250 USD"),"model_candidates":[
            {"value":name,"kind":"DOM","quote":quote}
        ]}]);
        let (status, preview) = call(
            "POST",
            format!("{base}/api/v1/ui/discover"),
            Some(json!({"documents":documents,"remember":saved})),
        )
        .await;
        assert_eq!(status, 200, "{preview}");
        let suggestions = preview["suggestions"].as_array().unwrap();
        let mut ids = vec![
            suggestions
                .iter()
                .find(|s| s["kind"] == "DOM" && s["value"] == name)
                .unwrap()["id"]
                .clone(),
        ];
        if !saved {
            ids.push(suggestions.iter().find(|s| s["kind"] == "AMOUNT").unwrap()["id"].clone());
        }
        let (status, result) = call("POST", format!("{base}/api/v1/ui/discover/apply"),
            Some(json!({"saved":saved,"documents":if saved { json!([]) } else { documents },"ids":ids,"scope":"personal"}))).await;
        assert_eq!(status, 200, "{result}");
        assert_eq!(result["applied"], ids.len());
        let (_, sets) = call("GET", format!("{base}/api/v1/rules"), None).await;
        let personal = &sets
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["scope"] == "personal")
            .unwrap()["file"];
        assert!(
            personal["corp"]["domains"]
                .as_array()
                .unwrap()
                .contains(&json!(name))
        );
        let rules = personal["rule"].as_array().unwrap();
        assert_eq!(rules.len(), 1, "{personal}");
        assert_eq!(rules[0]["kind"], "AMOUNT");
    }
}

#[tokio::test]
async fn discover_preview_and_apply_use_only_fresh_server_suggestions() {
    let base = spawn(None).await;
    let documents =
        json!([{"name":"budget.txt","text":"Бюджет проекта: 1 250 000 ₽","format":"text"}]);
    let (status, preview) = call(
        "POST",
        format!("{base}/api/v1/ui/discover"),
        Some(json!({"documents": documents})),
    )
    .await;
    assert_eq!(status, 200, "{preview}");
    let suggestions = preview["suggestions"].as_array().unwrap();
    let amount = suggestions.iter().find(|s| s["kind"] == "AMOUNT").unwrap();
    let id = amount["id"].as_str().unwrap();
    assert_eq!(amount["value"], "1 250 000 ₽");
    assert_eq!(
        entries(&base).await,
        0,
        "discover preview must not write to the vault"
    );
    let (_, sets) = call("GET", format!("{base}/api/v1/rules"), None).await;
    assert!(
        sets.as_array()
            .unwrap()
            .iter()
            .all(|s| s["file"]["rule"].as_array().unwrap().is_empty())
    );

    // Пустой выбор — успешный no-op.
    let (status, empty) = call(
        "POST",
        format!("{base}/api/v1/ui/discover/apply"),
        Some(json!({"documents": documents, "ids": [], "scope": "personal"})),
    )
    .await;
    assert_eq!((status, empty["applied"].as_i64()), (200, Some(0)));

    for ids in [json!(["forged"]), json!([id, id])] {
        let (status, _) = call(
            "POST",
            format!("{base}/api/v1/ui/discover/apply"),
            Some(json!({"documents": documents, "ids": ids, "scope": "personal"})),
        )
        .await;
        assert_eq!(status, 400);
    }

    // Произвольные клиентские значения/отчёт не участвуют в решении сервера.
    let (status, applied) = call(
        "POST",
        format!("{base}/api/v1/ui/discover/apply"),
        Some(json!({
            "documents": documents,
            "ids": [id],
            "scope": "team",
            "report": {"suggestions": [{"id": id, "kind": "ORG", "value": "forged"}]},
            "value": "also forged"
        })),
    )
    .await;
    assert_eq!(
        (status, applied["applied"].as_i64()),
        (200, Some(1)),
        "{applied}"
    );
    assert!(
        applied["report"]["suggestions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["id"] != id),
        "apply response must contain the report rebuilt with the new rules: {applied}"
    );
    let (_, sets) = call("GET", format!("{base}/api/v1/rules"), None).await;
    let team = sets
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["scope"] == "team")
        .unwrap();
    let rules = team["file"]["rule"].as_array().unwrap();
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0]["value"], "1 250 000 ₽");
    assert_eq!(rules[0]["action"], "mask");
    assert!(
        mask(&base, "Бюджет: 1 250 000 ₽", json!({})).await["text"]
            .as_str()
            .unwrap()
            .contains("ANON_AMOUNT_1")
    );

    // После применения повторный предпросмотр не предлагает уже закрытое значение.
    let (_, next) = call(
        "POST",
        format!("{base}/api/v1/ui/discover"),
        Some(json!({"documents": documents})),
    )
    .await;
    assert!(
        next["suggestions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["id"] != id)
    );
}

#[tokio::test]
async fn connect_packages_are_public_pinned_attachments() {
    use sha2::{Digest, Sha256};
    use std::fmt::Write;

    let base = format!("{}/ui/connect", spawn(Some("private-token")).await);
    let response = reqwest::get(format!("{base}/packages.json")).await.unwrap();
    assert_eq!(response.status(), 200);
    let manifest: Value = response.json().await.unwrap();
    let version = env!("KAPONIR_CONNECT_VERSION");
    assert_eq!(manifest["version"], version);
    assert_eq!(manifest.as_object().unwrap().len(), 4);
    let mut verified = String::new();
    for (id, mime, filename) in [
        (
            "chromium",
            "application/zip",
            format!("kaponir-connect-chromium-{version}.zip"),
        ),
        (
            "firefox",
            "application/zip",
            format!("kaponir-connect-firefox-{version}.zip"),
        ),
        (
            "cli",
            "application/gzip",
            format!("kaponir-connect-{version}.tgz"),
        ),
        (
            "checksums",
            "text/plain; charset=utf-8",
            "SHA256SUMS".to_string(),
        ),
    ] {
        let response = reqwest::get(format!("{base}/download/{id}")).await.unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()["content-type"], mime);
        assert_eq!(response.headers()["x-content-type-options"], "nosniff");
        assert_eq!(
            response.headers()["content-disposition"],
            format!("attachment; filename=\"{filename}\"")
        );
        let bytes = response.bytes().await.unwrap();
        if id == "checksums" {
            assert_eq!(bytes.as_ref(), verified.as_bytes());
        } else {
            let mut digest = String::new();
            for byte in Sha256::digest(&bytes) {
                write!(digest, "{byte:02x}").unwrap();
            }
            assert_eq!(manifest[id], json!({"filename":filename, "sha256":digest}));
            writeln!(verified, "{digest}  {filename}").unwrap();
        }
    }
    for path in ["pin", "connect-release/cli.tgz", "chromium.zip", "unknown"] {
        let response = reqwest::get(format!("{base}/download/{path}"))
            .await
            .unwrap();
        assert_eq!(response.status(), 404);
    }
}

#[tokio::test]
async fn assets_and_host_guard() {
    let base = spawn(None).await;
    let r = reqwest::get(format!("{base}/ui/")).await.unwrap();
    assert_eq!(r.status(), 200);
    assert!(
        r.headers()["content-security-policy"]
            .to_str()
            .unwrap()
            .contains("script-src 'self'")
    );
    assert!(r.text().await.unwrap().contains("i18n.js"));
    for (name, expected) in [
        ("favicon.svg", include_str!("../assets/favicon.svg")),
        (
            "favicon-dark.svg",
            include_str!("../assets/favicon-dark.svg"),
        ),
    ] {
        let icon = reqwest::get(format!("{base}/ui/{name}")).await.unwrap();
        assert_eq!(icon.status(), 200);
        assert_eq!(icon.headers()["content-type"], "image/svg+xml");
        assert_eq!(icon.text().await.unwrap(), expected);
    }
    let js = reqwest::get(format!("{base}/ui/app.js")).await.unwrap();
    assert!(
        js.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/javascript")
    );

    // Every screen must be included exactly once and before its consumers.
    let app = js.text().await.unwrap();
    let panel = reqwest::get(format!("{base}/ui/panel.js"))
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    let screens: std::collections::BTreeMap<String, Vec<String>> =
        serde_json::from_str(include_str!("../assets/screens.json")).unwrap();
    for (name, served) in [("app", &app), ("panel", &panel)] {
        let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
        let expected: String = screens[name]
            .iter()
            .map(|file| std::fs::read_to_string(assets.join(file)).unwrap())
            .collect();
        assert!(
            served == &expected,
            "static and embedded {name} screens diverged"
        );
    }
    for (script, markers) in [
        (
            app,
            vec![
                "const Discovery =",
                "const RuleCatalog =",
                "async function startApp(",
            ],
        ),
        (
            panel,
            vec![
                "window.openInspector =",
                "function renderDashboard(",
                "const RuleAudit =",
                "const SetupWizard =",
                "const systemPromptPath =",
            ],
        ),
    ] {
        let mut start = 0;
        for marker in markers {
            assert_eq!(script.matches(marker).count(), 1, "{marker}");
            let offset = script.find(marker).unwrap();
            assert!(offset >= start, "{marker}");
            start = offset + marker.len();
        }
    }

    // Чужое имя хоста (DNS rebinding) без токена — отказ, даже для статики и прокси.
    let c = reqwest::Client::new();
    for path in ["/ui/", "/api/v1/ui/info", "/v1/chat/completions"] {
        let r = c
            .get(format!("{base}{path}"))
            .header("host", "evil.example:8787")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 403, "{path}");
    }
    let r = c
        .get(format!("{base}/api/v1/ui/info"))
        .header("host", "localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);

    // С токеном имя хоста не проверяется, но API требует Bearer.
    let base = spawn(Some("s3cret")).await;
    let r = c
        .get(format!("{base}/api/v1/ui/info"))
        .header("host", "kaponir.internal")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);
    let r = c
        .get(format!("{base}/api/v1/ui/info"))
        .bearer_auth("s3cret")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    // Статика без секретов — без токена, иначе UI не смог бы спросить токен.
    assert_eq!(
        c.get(format!("{base}/ui/")).send().await.unwrap().status(),
        200
    );
}

#[tokio::test]
async fn optional_token_is_for_the_direct_local_panel_only() {
    let st = || {
        Arc::new(
            State::new(
                engine(&[], None),
                SqliteVault::open_in_memory(&[1; 32]).unwrap(),
                "me",
                ProxyConfig {
                    api_token: Some("synthetic-panel-api-token".into()),
                    ui_token_required: false,
                    ..ProxyConfig::default()
                },
            )
            .unwrap()
            .with_control(Box::<MemControl>::default()),
        )
    };
    let nonlocal = tokio::net::TcpListener::bind("0.0.0.0:0").await.unwrap();
    let error = kaponir_proxy::serve_on(st(), nonlocal).await.unwrap_err();
    assert!(error.to_string().contains("requires a loopback listener"));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(kaponir_proxy::serve_on(st(), listener));
    let client = reqwest::Client::new();
    let panel_fetch = |path: &str| {
        client
            .get(format!("{base}{path}"))
            .header("sec-fetch-site", "same-origin")
            .header("sec-fetch-dest", "empty")
    };
    for path in [
        "/api/v1/ui/info",
        "/api/v1/ui/rules",
        "/api/v1/ui/connections",
        "/api/v1/ui/metrics",
    ] {
        let result = panel_fetch(path).send().await.unwrap();
        assert_eq!(result.status(), 200, "{path}");
        let body = result.text().await.unwrap();
        assert!(!body.contains("synthetic-panel-api-token"));
        if path.ends_with("/info") {
            let body: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(body["api_token_required"], true);
            assert_eq!(body["ui_token_required"], false);
        }
    }
    for path in [
        "/api/v1/rules",
        "/api/v1/connections",
        "/api/v1/metrics",
        "/v1/models",
    ] {
        assert_eq!(
            panel_fetch(path).send().await.unwrap().status(),
            401,
            "{path}"
        );
    }
    let client_api = client
        .post(format!("{base}/api/v1/anonymize"))
        .header("sec-fetch-site", "same-origin")
        .header("sec-fetch-dest", "empty")
        .json(&json!({"text":"A synthetic payload for an auth check"}))
        .send()
        .await
        .unwrap();
    assert_eq!(client_api.status(), 401);
    for (path, body) in [
        ("/api/v1/ui/config/export", json!({"include_secrets":true})),
        ("/api/v1/ui/config/import", json!({})),
    ] {
        for credential in [None, Some("stale-panel-token")] {
            let mut req = client
                .post(format!("{base}{path}"))
                .header("sec-fetch-site", "same-origin")
                .header("sec-fetch-dest", "empty")
                .header("origin", &base)
                .json(&body);
            if let Some(credential) = credential {
                req = req.bearer_auth(credential);
            }
            assert_eq!(req.send().await.unwrap().status(), 401, "{path}");
        }
    }
    let s1 = client
        .put(format!("{base}/api/v1/ui/s1"))
        .header("sec-fetch-site", "same-origin")
        .header("sec-fetch-dest", "empty")
        .json(&json!({"settings":kaponir_s1::Settings::default()}))
        .send()
        .await
        .unwrap();
    assert_eq!(s1.status(), 401);
    for (method, path) in [
        (reqwest::Method::PUT, "/api/v1/ui/categorization"),
        (reqwest::Method::POST, "/api/v1/ui/categorization/test"),
    ] {
        let result = client
            .request(method, format!("{base}{path}"))
            .header("sec-fetch-site", "same-origin")
            .header("sec-fetch-dest", "empty")
            .json(&json!({"settings":{}}))
            .send()
            .await
            .unwrap();
        assert_eq!(result.status(), 401, "{path}");
    }
    let path = "/api/v1/ui/info";
    let wrong_contexts = [
        client.get(format!("{base}{path}")),
        client
            .get(format!("{base}{path}"))
            .header("sec-fetch-site", "cross-site")
            .header("sec-fetch-dest", "empty"),
        panel_fetch(path).header("origin", "http://localhost:9999"),
        panel_fetch(path).header("host", "localhost:9999"),
        panel_fetch(path).header("forwarded", "proto=http"),
    ];
    for r in wrong_contexts {
        assert_eq!(r.send().await.unwrap().status(), 401);
    }
    assert_eq!(
        client
            .get(format!("{base}/api/v1/metrics"))
            .bearer_auth("synthetic-panel-api-token")
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    server.abort();
}

#[tokio::test]
async fn metrics_are_authenticated_and_do_not_expose_text() {
    let base = spawn(Some("metrics-secret")).await;
    let client = reqwest::Client::new();
    for path in ["/metrics", "/api/v1/metrics"] {
        let r = client.get(format!("{base}{path}")).send().await.unwrap();
        assert_eq!(r.status(), 401);
        let r = client
            .get(format!("{base}{path}"))
            .bearer_auth("metrics-secret")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(r.headers()["cache-control"], "no-store");
        assert!(!r.text().await.unwrap().contains("metrics-secret"));
    }
}

#[tokio::test]
async fn metrics_count_stream_restore_and_survive_rule_reload() {
    let base = spawn(None).await;
    let masked = mask(&base, PATH_TEXT, json!({"commit":true})).await;
    let tokenized = masked["text"].as_str().unwrap();
    let (status, _) = call("POST", format!("{base}/api/v1/deanonymize/stream"),
        Some(json!({"session":"metrics", "stream":"s", "chunk":format!("{tokenized} ANON_UNKNOWN_999"), "done":true}))).await;
    assert_eq!(status, 200);
    let (_, before) = call("GET", format!("{base}/api/v1/metrics"), None).await;
    assert_eq!(before["engine"]["mask"]["calls"], 1);
    assert_eq!(before["engine"]["replacements"], 1);
    assert_eq!(before["engine"]["restored"], 1);
    assert_eq!(before["engine"]["unknown_tokens"], 1);
    let (status, _) = call(
        "POST",
        format!("{base}/api/v1/rules"),
        Some(json!({"scope":"team", "rule":{"kind":"PROJ", "value":"new-private-project"}})),
    )
    .await;
    assert_eq!(status, 200);
    let (_, after) = call("GET", format!("{base}/api/v1/metrics"), None).await;
    assert_eq!(before["engine"], after["engine"]);
    assert_eq!(
        after["http"]["calls"].as_u64().unwrap(),
        before["http"]["calls"].as_u64().unwrap() + 1
    );
    let (_, body) = call("GET", format!("{base}/metrics"), None).await;
    let body = body.as_str().unwrap();
    assert!(body.contains("kaponir_replacements_total 1"));
    assert!(body.contains("kaponir_unknown_tokens_total 1"));
    assert!(body.contains("kaponir_restore_duration_seconds_bucket{le=\"+Inf\"}"));
    assert!(!body.contains("zorgbilling") && !body.contains("ANON_"));
}

#[tokio::test]
async fn setup_example_roundtrips_without_persisting_tokens() {
    let base = spawn(None).await;
    let (status, example) = call("GET", format!("{base}/api/v1/ui/setup/example"), None).await;
    assert_eq!(status, 200);
    assert_eq!(example["source"], "password: Cedar-47!Plum");
    assert_eq!(example["masked"], "password: ANON_SECRET_1");
    assert_eq!(example["restored"], example["source"]);
    assert_eq!(entries(&base).await, 0);
    let protected = spawn(Some("guard")).await;
    let (status, _) = call("GET", format!("{protected}/api/v1/ui/setup/example"), None).await;
    assert_eq!(status, 401);
}

#[tokio::test]
async fn setup_previews_and_applies_additively_without_duplicate_rules() {
    let base = spawn(None).await;
    let answers = json!({"domains":["corp.example"],"projects":["Vega Ledger"]});
    let (status, result) = call(
        "POST",
        format!("{base}/api/v1/ui/setup"),
        Some(answers.clone()),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(result["applied"], false);
    assert_eq!(entries(&base).await, 0);
    let mut apply = answers;
    apply["apply"] = json!(true);
    for _ in 0..2 {
        let (status, _) = call(
            "POST",
            format!("{base}/api/v1/ui/setup"),
            Some(apply.clone()),
        )
        .await;
        assert_eq!(status, 200);
    }
    let (_, rules) = call("GET", format!("{base}/api/v1/rules"), None).await;
    let rules = rules.as_array().unwrap();
    let personal = rules.iter().find(|x| x["scope"] == "personal").unwrap();
    assert_eq!(personal["file"]["rule"].as_array().unwrap().len(), 1);
    let result = mask(&base, "Vega Ledger", json!({})).await;
    assert!(!result["text"].as_str().unwrap().contains("Vega Ledger"));
    let (status, _) = call(
        "POST",
        format!("{base}/api/v1/ui/setup"),
        Some(json!({"domains":["https://bad.example"],"projects":["Another Secret"],"apply":true})),
    )
    .await;
    assert_eq!(status, 400);
    let protected = spawn(Some("guard")).await;
    assert_eq!(
        call(
            "POST",
            format!("{protected}/api/v1/ui/setup"),
            Some(json!({}))
        )
        .await
        .0,
        401
    );
}

#[tokio::test]
async fn s1_settings_apply_without_exposing_or_losing_the_vault_key() {
    let base = spawn(None).await;
    let (status, initial) = call("GET", format!("{base}/api/v1/ui/s1"), None).await;
    assert_eq!(status, 200);
    assert_eq!(initial["mode"], "off");
    assert_eq!(initial["key_saved"], false);
    assert_eq!(initial["local_model_available"], false);
    assert!(initial["settings"]["http"].get("token").is_none());

    let mut settings = initial["settings"].clone();
    settings["provider"] = json!("http");
    settings["shadow"] = json!(true);
    settings["http"]["url"] = json!("http://127.0.0.1:9/score");
    let (status, saved) = call(
        "PUT",
        format!("{base}/api/v1/ui/s1"),
        Some(json!({"settings":settings,"key":"vault-secret-never-return"})),
    )
    .await;
    assert_eq!(status, 200, "{saved}");
    assert_eq!(saved["mode"], "shadow");
    assert_eq!(saved["key_saved"], true);
    assert!(!saved.to_string().contains("vault-secret-never-return"));
    assert!(saved["settings"]["http"].get("token").is_none());
    let (_, info) = call("GET", format!("{base}/api/v1/ui/info"), None).await;
    assert_eq!(info["s1_mode"], "shadow");

    settings["http"]["timeout_ms"] = json!(500);
    let (status, updated) = call(
        "PUT",
        format!("{base}/api/v1/ui/s1"),
        Some(json!({"settings":settings.clone()})),
    )
    .await;
    assert_eq!(status, 200, "{updated}");
    assert_eq!(updated["key_saved"], true);
    assert_eq!(updated["settings"]["http"]["timeout_ms"], 500);

    let (status, cleared) = call(
        "PUT",
        format!("{base}/api/v1/ui/s1"),
        Some(json!({"settings":settings,"clear_key":true})),
    )
    .await;
    assert_eq!(status, 200, "{cleared}");
    assert_eq!(cleared["key_saved"], false);
}

#[tokio::test]
async fn s1_rejects_invalid_settings_and_local_model_without_a_file() {
    let base = spawn(None).await;
    let (_, initial) = call("GET", format!("{base}/api/v1/ui/s1"), None).await;
    let mut settings = initial["settings"].clone();
    settings["provider"] = json!("ngram");
    let (status, _) = call(
        "PUT",
        format!("{base}/api/v1/ui/s1"),
        Some(json!({"settings":settings})),
    )
    .await;
    assert_eq!(status, 400);
    let mut settings = initial["settings"].clone();
    settings["provider"] = json!("http");
    settings["http"]["url"] = json!("file:///tmp/s1");
    let (status, _) = call(
        "PUT",
        format!("{base}/api/v1/ui/s1"),
        Some(json!({"settings":settings})),
    )
    .await;
    assert_eq!(status, 400);
    let (_, current) = call("GET", format!("{base}/api/v1/ui/s1"), None).await;
    assert_eq!(current["mode"], "off");
}

#[tokio::test]
async fn settings_transfer_requires_authorization() {
    let base = spawn(Some("private-token")).await;
    for path in ["export", "import"] {
        let (status, _) = call(
            "POST",
            format!("{base}/api/v1/ui/config/{path}"),
            Some(json!({})),
        )
        .await;
        assert_eq!(status, 401);
    }
}

#[tokio::test]
async fn discovery_collection_persists_and_rejection_is_a_label_not_a_rule() {
    let base = spawn(None).await;
    let documents = json!([{"name":"a","text":"Цена: 250 USD"}]);
    let (status, preview) = call(
        "POST",
        format!("{base}/api/v1/ui/discover"),
        Some(json!({"documents":documents,"remember":true,"use_s1":true})),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(preview["s1_status"], "off");
    let id = preview["suggestions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["kind"] == "AMOUNT")
        .unwrap()["id"]
        .clone();
    call(
        "POST",
        format!("{base}/api/v1/ui/discover"),
        Some(json!({"documents":documents,"remember":true})),
    )
    .await;
    let (_, stored) = call("GET", format!("{base}/api/v1/ui/discover/profile"), None).await;
    let suggestion = stored["report"]["suggestions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id)
        .unwrap();
    assert_eq!(suggestion["count"], 1);
    assert_eq!(stored["labels"], 0);
    let (status, _) = call(
        "POST",
        format!("{base}/api/v1/ui/discover/apply"),
        Some(json!({"saved":true,"action":"not_sensitive","ids":[id,"forged"]})),
    )
    .await;
    assert_eq!(status, 400);
    let (_, stored) = call("GET", format!("{base}/api/v1/ui/discover/profile"), None).await;
    assert_eq!(stored["labels"], 0);
    let (status, done) = call(
        "POST",
        format!("{base}/api/v1/ui/discover/apply"),
        Some(json!({"saved":true,"action":"not_sensitive","ids":[id]})),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(done["applied"], 1);
    let (_, rules) = call("GET", format!("{base}/api/v1/rules"), None).await;
    assert!(
        rules
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["file"]["rule"].as_array().unwrap().is_empty())
    );
    let (_, stored) = call("GET", format!("{base}/api/v1/ui/discover/profile"), None).await;
    assert_eq!(stored["labels"], 1);
}

#[tokio::test]
async fn worker_management_is_authenticated_and_optional() {
    let protected = spawn(Some("private-token")).await;
    let (status, _) = call("GET", format!("{protected}/api/v1/ui/worker"), None).await;
    assert_eq!(status, 401);
    for endpoint in ["resolve", "register"] {
        let (status, _) = call(
            "POST",
            format!("{protected}/api/v1/ui/worker/models/{endpoint}"),
            Some(json!({"url":"https://huggingface.co/acme/model"})),
        )
        .await;
        assert_eq!(status, 401);
    }
    let (status, _) = call(
        "POST",
        format!("{protected}/api/v1/ui/worker/models/verify"),
        Some(json!({"model":"qwen3-0.6b"})),
    )
    .await;
    assert_eq!(status, 401);
    let base = spawn(None).await;
    let (status, value) = call("GET", format!("{base}/api/v1/ui/worker"), None).await;
    assert_eq!(status, 200);
    assert_eq!(value["configured"], false);
    let (status, _) = call(
        "POST",
        format!("{base}/api/v1/ui/worker/jobs"),
        Some(json!({"source":"."})),
    )
    .await;
    assert_eq!(status, 503);
    let (status, _) = call(
        "POST",
        format!("{base}/api/v1/ui/worker/models/verify"),
        Some(json!({"model":"qwen3-0.6b"})),
    )
    .await;
    assert_eq!(status, 503);
}

#[tokio::test]
async fn model_candidates_require_source_evidence_and_manual_confirmation() {
    let base = spawn(None).await;
    let document = json!({"name":"model.txt", "text":"Наш движок называется Лунная Слива.",
        "model_candidates":[{"value":"Лунная Слива","kind":"CUSTOM","quote":"Наш движок называется Лунная Слива."}]});
    let (status, report) = call(
        "POST",
        format!("{base}/api/v1/ui/discover"),
        Some(json!({"documents":[document.clone()],"remember":true})),
    )
    .await;
    assert_eq!(status, 200, "{report}");
    let candidate = report["suggestions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["value"] == "Лунная Слива")
        .unwrap();
    assert!(
        candidate["reason"].as_str().unwrap().contains("модел")
            || candidate["reason"].as_str().unwrap().contains("Xiaomi")
    );
    let id = candidate["id"].clone();
    let (_, profile) = call("GET", format!("{base}/api/v1/ui/discover/profile"), None).await;
    assert_eq!(profile["labels"], 0);
    let mut forged = document.clone();
    forged["model_candidates"][0]["value"] = json!("выдумка");
    let (status, _) = call(
        "POST",
        format!("{base}/api/v1/ui/discover"),
        Some(json!({"documents":[forged],"remember":true})),
    )
    .await;
    assert_eq!(status, 400);
    let (_, after) = call("GET", format!("{base}/api/v1/ui/discover/profile"), None).await;
    assert_eq!(after, profile);
    let (status, result) = call(
        "POST",
        format!("{base}/api/v1/ui/discover/apply"),
        Some(json!({"saved":true,"ids":[id],"action":"mask"})),
    )
    .await;
    assert_eq!(status, 200, "{result}");
    let (_, profile) = call("GET", format!("{base}/api/v1/ui/discover/profile"), None).await;
    assert_eq!(profile["labels"], 1);
}

#[tokio::test]
async fn audit_disables_only_selected_rule_preserving_restore_and_rejects_stale_revision() {
    let base = spawn(None).await;
    let added = call("POST", format!("{base}/api/v1/rules"), Some(json!({"scope":"personal","rule":{"kind":"PROJ","value":"questions","note":"kaponir discover"}}))).await;
    assert_eq!(added.0, 200);
    let before = mask(&base, "questions", json!({"commit":true})).await;
    assert_ne!(before["text"], "questions");
    let (_, memory) = call(
        "POST",
        format!("{base}/api/v1/anonymize"),
        Some(json!({"text":"questions","session":"audit-chat"})),
    )
    .await;
    assert_ne!(memory["text"], "questions");
    let audit = call("GET", format!("{base}/api/v1/ui/rules/audit"), None)
        .await
        .1;
    let item = &audit["items"][0];
    let change = json!({"scope":item["scope"],"index":item["index"],"revision":item["revision"],"disabled":true});
    assert_eq!(
        call(
            "PUT",
            format!("{base}/api/v1/ui/rules/audit"),
            Some(change.clone())
        )
        .await
        .0,
        200
    );
    assert_eq!(
        mask(&base, "questions", json!({"commit":true})).await["text"],
        "questions"
    );
    assert_eq!(
        call(
            "POST",
            format!("{base}/api/v1/anonymize"),
            Some(json!({"text":"questions","session":"audit-chat"}))
        )
        .await
        .1["text"],
        "questions"
    );
    assert_eq!(
        call(
            "POST",
            format!("{base}/api/v1/deanonymize"),
            Some(json!({"text":memory["text"],"session":"audit-chat"}))
        )
        .await
        .1["text"],
        "questions"
    );
    assert_eq!(
        call(
            "POST",
            format!("{base}/api/v1/anonymize"),
            Some(json!({"text":"questions","session":"audit-chat"}))
        )
        .await
        .1["text"],
        "questions"
    );
    assert_eq!(
        call("PUT", format!("{base}/api/v1/ui/rules/audit"), Some(change))
            .await
            .0,
        409
    );
    let (status, restored) = call(
        "POST",
        format!("{base}/api/v1/ui/restore"),
        Some(json!({"text":before["text"]})),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(restored["text"], "questions");
    let audit = call("GET", format!("{base}/api/v1/ui/rules/audit"), None)
        .await
        .1;
    let item = &audit["items"][0];
    assert_eq!(call("PUT",format!("{base}/api/v1/ui/rules/audit"),Some(json!({"scope":item["scope"],"index":item["index"],"revision":item["revision"],"disabled":false}))).await.0,200);
    assert_ne!(
        mask(&base, "questions", json!({})).await["text"],
        "questions"
    );
}

#[tokio::test]
async fn low_evidence_words_stay_readable_but_exact_rules_still_apply() {
    let base = spawn(None).await;
    let prose = "password: ...\nType::Call namespace::f e:: ::C ::f\nproject character\nproject questions\nпроект или\nmodel gemini-3.8-flash\nSee s1.md\n/tmp/randomunknownword/file.txt";
    assert_eq!(mask(&base, prose, json!({})).await["text"], prose);
    let secret = "password: Cedar-47!Plum";
    assert!(
        !mask(&base, secret, json!({})).await["text"]
            .as_str()
            .unwrap()
            .contains("Cedar-47!Plum")
    );
}

#[tokio::test]
async fn legacy_session_memory_can_be_excluded_without_rules_or_deleting_tokens() {
    let base = spawn(None).await;
    assert_eq!(
        call(
            "POST",
            format!("{base}/api/v1/rules"),
            Some(json!({"scope":"personal","rule":{"kind":"PROJ","value":"questions"}}))
        )
        .await
        .0,
        200
    );
    let original = call(
        "POST",
        format!("{base}/api/v1/anonymize"),
        Some(json!({"text":"questions","session":"legacy-memory"})),
    )
    .await
    .1;
    assert_eq!(
        call("DELETE", format!("{base}/api/v1/rules/personal/0"), None)
            .await
            .0,
        200
    );
    assert_ne!(
        call(
            "POST",
            format!("{base}/api/v1/anonymize"),
            Some(json!({"text":"questions","session":"legacy-memory"}))
        )
        .await
        .1["text"],
        "questions"
    );
    let audit = call("GET", format!("{base}/api/v1/ui/rules/audit"), None)
        .await
        .1;
    let memory = audit["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["scope"] == "memory")
        .unwrap();
    assert_eq!(memory["reason"], "session_memory");
    assert_eq!(memory["detail_reason"], "weak_value");
    assert_eq!(
        call(
            "PUT",
            format!("{base}/api/v1/ui/rules/audit/memory"),
            Some(json!({"ids":[memory["index"]],"revision":memory["revision"],"disabled":true}))
        )
        .await
        .0,
        200
    );
    assert_eq!(
        call(
            "POST",
            format!("{base}/api/v1/anonymize"),
            Some(json!({"text":"questions","session":"legacy-memory"}))
        )
        .await
        .1["text"],
        "questions"
    );
    assert_eq!(
        call(
            "POST",
            format!("{base}/api/v1/deanonymize"),
            Some(json!({"text":original["text"],"session":"legacy-memory"}))
        )
        .await
        .1["text"],
        "questions"
    );
    assert_eq!(
        call(
            "POST",
            format!("{base}/api/v1/anonymize"),
            Some(json!({"text":"questions","session":"legacy-memory"}))
        )
        .await
        .1["text"],
        "questions"
    );
    let audit_url = format!("{base}/api/v1/ui/rules/audit");
    let forget_url = format!("{audit_url}/memory");
    let stale = json!({"ids":[memory["index"]],"revision":memory["revision"]});
    assert_eq!(call("DELETE", forget_url.clone(), Some(stale)).await.0, 409);
    let disabled = call("GET", audit_url.clone(), None).await.1;
    let row = &disabled["items"][0];
    assert_eq!(row["rule"]["disabled"], true);
    let selection = json!({"ids":[row["index"]],"revision":row["revision"]});
    assert_eq!(call("DELETE", forget_url, Some(selection)).await.0, 200);
    assert_eq!(
        call("GET", audit_url.clone(), None).await.1["items"],
        json!([])
    );
    let restored = call(
        "POST",
        format!("{base}/api/v1/deanonymize"),
        Some(json!({"text":original["text"],"session":"a-new-session"})),
    )
    .await
    .1;
    assert_eq!(restored["text"], "questions");
    assert_eq!(call("GET", audit_url, None).await.1["items"], json!([]));
}

#[path = "web/review_recovery.rs"]
mod review_recovery;
