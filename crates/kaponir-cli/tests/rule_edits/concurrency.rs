//! Coordinate an actual HTTP decision with a suspended classifier, without sleeps.
use super::*;
use kaponir_core::s1::{CandidateView, Disclosure, S1Config, S1Error, S1Provider};
use std::sync::{Mutex, mpsc};
use std::time::Duration;
use tokio::{sync::Notify, time::timeout};

struct Suspended {
    started: Arc<Notify>,
    resume: Mutex<mpsc::Receiver<()>>,
}

impl S1Provider for Suspended {
    fn id(&self) -> &str {
        "fixture"
    }
    fn max_disclosure(&self) -> Disclosure {
        Disclosure::L0
    }
    fn score(&self, batch: &[CandidateView]) -> Result<Vec<f32>, S1Error> {
        self.started.notify_one();
        self.resume
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(15))
            .unwrap();
        Ok(vec![0.99; batch.len()])
    }
}

enum During {
    Preview,
    DismissTarget,
    EditFile,
    Save,
}

async fn while_classifying(change: During) {
    let fixture = Fixture::new();
    let home = &fixture.0.home;
    let id = journal_fixture(home, "BirchFixture");
    let other = journal_fixture(home, "MapleFixture");
    let (st, base, server) = fixture.serve().await;
    let started = Arc::new(Notify::new());
    let (release, resume) = mpsc::channel();
    st.replace_engine(
        Engine::builder([14; 32])
            .s1(S1Config {
                provider: Box::new(Suspended {
                    started: started.clone(),
                    resume: Mutex::new(resume),
                }),
                calibration: Default::default(),
                weight: 1.0,
                keep_below: 0.1,
                shadow: false,
                context_bytes: 0,
                profile: Default::default(),
            })
            .build()
            .unwrap(),
    );
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let request = client
        .post(format!("{base}/journal/auto-review"))
        .json(&json!({"ids":[id],"auto_save":!matches!(change,During::Preview)}));
    let pending = tokio::spawn(request.send());
    timeout(Duration::from_secs(5), started.notified())
        .await
        .unwrap();
    match change {
        During::Preview | During::DismissTarget => {
            let close = if matches!(change, During::Preview) {
                other
            } else {
                id
            };
            let response = timeout(
                Duration::from_secs(3),
                client
                    .post(format!("{base}/journal/decide"))
                    .json(&json!({"action":"dismiss","ids":[close]}))
                    .send(),
            )
            .await;
            release.send(()).unwrap();
            assert_eq!(
                response
                    .expect("a waiting provider must not block a decision")
                    .unwrap()
                    .status(),
                200
            );
        }
        During::EditFile => {
            home.add_rule(Scope::Personal, project("ManualFixture"))
                .unwrap();
            release.send(()).unwrap();
        }
        During::Save => release.send(()).unwrap(),
    }
    let response = pending.await.unwrap().unwrap();
    if matches!(change, During::EditFile) {
        assert_eq!(response.status(), 409);
        assert_eq!(
            home.scope_file(Scope::Personal).unwrap().rules[0].id,
            "ManualFixture"
        );
    } else {
        assert_eq!(response.status(), 200);
        let body: serde_json::Value = response.json().await.unwrap();
        if matches!(change, During::DismissTarget) {
            assert_eq!(body["items"][0]["save_reason"], "review_stale");
        } else {
            assert!(body["items"][0].get("save_reason").is_none());
        }
        assert_eq!(
            body["auto_saved"],
            usize::from(matches!(change, During::Save))
        );
        assert_eq!(
            body["items"][0]["auto_saved"],
            matches!(change, During::Save)
        );
    }
    let vault = SqliteVault::open(&home.vault_path(), &home.master_key().unwrap()).unwrap();
    let status = |i| vault.journal_row(i).unwrap().unwrap().status;
    assert_eq!(
        status(id),
        match change {
            During::DismissTarget => "dismissed",
            During::Save => "masked",
            _ => "open",
        }
    );
    assert_eq!(
        status(other),
        if matches!(change, During::Preview) {
            "dismissed"
        } else {
            "open"
        }
    );
    assert_eq!(
        home.scope_file(Scope::Team).unwrap().rules.len(),
        usize::from(matches!(change, During::Save))
    );
    server.abort();
}

#[tokio::test]
async fn preview_releases_the_writer() {
    while_classifying(During::Preview).await;
}
#[tokio::test]
async fn concurrent_dismissal_wins_over_auto_save() {
    while_classifying(During::DismissTarget).await;
}
#[tokio::test]
async fn manual_file_change_invalidates_auto_save_even_in_another_scope() {
    while_classifying(During::EditFile).await;
}
#[tokio::test]
async fn unchanged_auto_save_is_applied_once() {
    while_classifying(During::Save).await;
}
