//! Optional, one-way confidence assessment of an existing, exact verdict.
//! The provider is never asked to select an action, kind, scope or rule.
use super::*;
use kaponir_core::{Category, Input};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PostReview {
    pub protocol: String,
    pub url: String,
    pub model: String,
}

impl PostReview {
    pub(super) fn validate(&self) -> anyhow::Result<()> {
        let url = model_url(&self.url)?;
        let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
        anyhow::ensure!(
            url.query().is_none() && (url.scheme() == "https" || local),
            "invalid_model_url"
        );
        anyhow::ensure!(
            matches!(self.protocol.as_str(), "decisions" | "systemone")
                && !self.model.trim().is_empty()
                && self.model.len() <= 255
                && !self.model.chars().any(char::is_control),
            "invalid_analysis_provider"
        );
        Ok(())
    }

    fn body(&self, user: &str, action: &str, reason: Option<&str>) -> Option<Value> {
        let question = match action {
            "mask" => {
                "Is [VALUE] specifically identified as real, private information? Follow the source of this exact field anywhere in the document. Disregard [OTHER]. Answer no for invented, public, unverified, conflicting or non-retainable data."
            }
            "keep" => {
                "Is [VALUE] explicitly described as made up, a placeholder, or publicly shareable information?"
            }
            _ => return None,
        };
        let mut state = json!({"ai_verdict":action.to_ascii_uppercase()});
        if action == "keep"
            && let Some(reason) = reason
        {
            state["ai_reason"] = json!(reason);
        }
        state["user"] = json!(user);
        state["message_lines"] = json!(user.lines().count());
        let state = state.to_string();
        Some(match self.protocol.as_str() {
            "decisions" => {
                json!({"model":self.model,"input":state,"questions":[{"type":"predicate","name":"reliable","instructions":question}]})
            }
            "systemone" => {
                json!({"model":self.model,"state":state,"questions":{"reliable":{"type":"noul","instructions":question}}})
            }
            _ => return None,
        })
    }

    fn parse(&self, bytes: &[u8]) -> Option<f64> {
        let root = crate::model_json::parse(std::str::from_utf8(bytes).ok()?).ok()?;
        if root.as_object()?.keys().any(|key| {
            !matches!(
                key.as_str(),
                "model"
                    | "answers"
                    | "id"
                    | "object"
                    | "created"
                    | "created_at"
                    | "usage"
                    | "request_id"
            )
        }) {
            return None;
        }
        let model = root["model"].as_str()?;
        let answers = &root["answers"];
        let score = match self.protocol.as_str() {
            "decisions" if model == self.model => {
                let [a] = answers.as_array()?.as_slice() else {
                    return None;
                };
                if a.as_object()?.len() != 3 || a["name"] != "reliable" || a["type"] != "predicate"
                {
                    return None;
                }
                a["probability"].as_f64()?
            }
            "systemone"
                if model == self.model
                    || (self.model == "oc/jev-1.13-free" && model == "jev-1.13-free") =>
            {
                let a = &answers["reliable"];
                if answers.as_object()?.len() != 1
                    || a.as_object()?.len() != 2
                    || a["type"] != "noul"
                {
                    return None;
                }
                a["noul"].as_f64()?
            }
            _ => return None,
        };
        (0.0..=1.0).contains(&score).then_some(score)
    }

    async fn send(&self, token: Option<String>, body: Value) -> Option<f64> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .ok()?;
        let mut req = client.post(&self.url).json(&body);
        if let Some(key) = token {
            req = req.bearer_auth(key);
        }
        let mut response = req.send().await.ok()?;
        if response.status() != reqwest::StatusCode::OK {
            return None;
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if bytes.len() + chunk.len() > 65536 {
                return None;
            }
            bytes.extend_from_slice(&chunk);
        }
        self.parse(&bytes)
    }
}

pub(crate) struct Verdict<'a> {
    pub text: &'a str,
    pub value: &'a str,
    pub span: Option<[usize; 2]>,
    pub action: &'a str,
    pub reason: Option<&'a str>,
}

// Use original byte positions before making any replacement. Do not select
// the first occurrence when a journal excerpt lacks a verified position.
fn redact(
    text: &str,
    value: &str,
    span: Option<[usize; 2]>,
    mut ranges: Vec<(usize, usize)>,
) -> Option<String> {
    if value.trim().is_empty() || text.contains("[VALUE]") || text.contains("[OTHER]") {
        return None;
    }
    let [a, b] = match span {
        Some(bounds) => bounds,
        None if text.find(value)? == text.rfind(value)? => {
            let at = text.find(value)?;
            [at, at + value.len()]
        }
        _ => return None,
    };
    if text.get(a..b)? != value {
        return None;
    }
    ranges.push((a, b));
    ranges.extend(text.match_indices(value).map(|(i, v)| (i, i + v.len())));
    ranges.sort_unstable();
    ranges.dedup();
    let mut at = 0;
    let mut user = String::new();
    for (start, end) in ranges {
        if start >= end || text.get(start..end).is_none() {
            return None;
        }
        let target = (start, end) == (a, b);
        if !target && start < b && end > a {
            if start >= a && end <= b {
                continue;
            }
            return None;
        }
        if start >= at {
            user.push_str(&text[at..start]);
            user.push_str(if target { "[VALUE]" } else { "[OTHER]" });
        }
        at = at.max(end);
    }
    user.push_str(&text[at..]);
    (user.matches("[VALUE]").count() == 1).then_some(user)
}

pub(crate) async fn score(
    st: &Shared,
    s: &Settings,
    v: Verdict<'_>,
    mut cuts: Vec<(usize, usize)>,
) -> Option<f64> {
    let profile = s.analysis.post_review.as_ref()?;
    if !s.analysis.enabled || !s.analysis.auto_apply || st.control.is_none() {
        return None;
    }
    profile.validate().ok()?;
    let engine = st.engine();
    if engine
        .analyze(&Input::text(v.value))
        .iter()
        .any(|c| c.category == Category::Credential)
    {
        return None;
    }
    for hit in engine.analyze(&Input::text(v.text)) {
        if hit.category == Category::Credential && hit.surface(v.text).contains(v.value) {
            return None;
        }
        cuts.push((hit.start, hit.end));
    }
    let user = redact(v.text, v.value, v.span, cuts)?;
    let reason = v.reason.filter(|r| {
        r.chars().count() <= 120
            && !r.contains(v.value)
            && !r.contains("[VALUE]")
            && !r.contains("[OTHER]")
            && engine.analyze(&Input::text(r)).is_empty()
    });
    let body = profile.body(&user, v.action, reason)?;
    let _slot = st.api_slots.acquire(s.analysis.parallelism).await;
    let token = st
        .with_vault(|_, vault| {
            anyhow::ensure!(
                st.learning.snapshot().revision == s.revision,
                "configuration_changed"
            );
            key(vault, "post-review")
        })
        .ok()?;
    let score = profile.send(token, body).await?;
    (st.learning.snapshot().revision == s.revision).then_some(score)
}

pub(crate) fn close_learning_once(v: &SqliteVault, id: &str) -> anyhow::Result<bool> {
    let Some(mut entry) = record::<Entry>(v, id)? else {
        return Ok(false);
    };
    if entry.state != EntryState::Pending {
        return Ok(false);
    }
    entry.state = EntryState::Rejected;
    entry.reason = "s1_keep".into();
    entry.automatic = true;
    entry.updated = now_ms();
    store_entry(v, &entry)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn profile(protocol: &str) -> PostReview {
        PostReview {
            protocol: protocol.into(),
            model: "fixture".into(),
            url: "https://example.test/score".into(),
        }
    }

    #[test]
    fn one_answer_one_model_and_no_ambiguous_numbers() {
        let p = profile("decisions");
        let body = r#"{"model":"fixture","answers":[{"name":"reliable","type":"predicate","probability":0.86}]}"#;
        assert_eq!(p.parse(body.as_bytes()), Some(0.86));
        for bad in [
            "1.01",
            "true",
            "null",
            "-1",
            "\"0.98\"",
            "0.1,\"probability\":0.9",
            "0.9,\"action\":\"keep\"",
        ] {
            assert_eq!(p.parse(body.replace("0.86", bad).as_bytes()), None);
        }
        for bad in [
            body.replace("fixture", "other"),
            body.replace("reliable", "wrong"),
            body.replace("}]", "},{}]"),
            body.replace("predicate", "choice"),
        ] {
            assert_eq!(p.parse(bad.as_bytes()), None);
        }
        let s = profile("systemone");
        assert_eq!(s.parse(body.as_bytes()), None);
        let body = br#"{"model":"fixture","answers":{"reliable":{"type":"noul","noul":0.85}}}"#;
        assert_eq!(s.parse(body), Some(0.85));
        assert_eq!(p.parse(body), None);
    }

    #[test]
    fn one_occurrence_same_evidence_for_both_protocols() {
        assert_eq!(redact("имя имя", "имя", None, vec![]), None);
        assert_eq!(redact("имя имя", "имя", Some([1, 7]), vec![]), None);
        assert_eq!(redact("x abc", "abc", None, vec![(0, 3)]), None);
        assert_eq!(redact("[VALUE] abc", "abc", None, vec![]), None);
        let user = redact("имя имя abc", "имя", Some([7, 13]), vec![(14, 17)]).unwrap();
        assert_eq!(user, "[OTHER] [VALUE] [OTHER]");
        for action in ["mask", "keep"] {
            let d = profile("decisions")
                .body(&user, action, Some("fixture"))
                .unwrap();
            let s = profile("systemone")
                .body(&user, action, Some("fixture"))
                .unwrap();
            assert_eq!(d["input"], s["state"]);
            assert_eq!(
                d["questions"][0]["instructions"],
                s["questions"]["reliable"]["instructions"]
            );
            assert_eq!(
                d["input"].as_str().unwrap().contains("ai_reason"),
                action == "keep"
            );
        }
        assert!(profile("decisions").body(&user, "review", None).is_none());
    }
}
