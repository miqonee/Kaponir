//! Schedule learning jobs, reconcile interrupted writes and record completion.
use super::*;
use std::collections::HashMap;
use tokio::task::{Id, JoinError, JoinSet};

/// Retain only the identity of a claim, never a second copy of its input.
struct Claim {
    id: String,
    revision: u64,
    attempts: u32,
    started: Option<u64>,
}

impl Claim {
    fn new(job: &Job) -> Self {
        Self {
            id: job.id.clone(),
            revision: job.revision,
            attempts: job.attempts,
            started: job.started,
        }
    }

    fn current(&self, v: &SqliteVault) -> anyhow::Result<Option<Job>> {
        Ok(record::<Job>(v, &self.id)?.filter(|job| {
            job.state == JobState::Running
                && job.revision == self.revision
                && job.attempts == self.attempts
                && job.started == self.started
        }))
    }

    fn recover(&self, v: &SqliteVault, paused: bool) -> anyhow::Result<()> {
        v.transaction(|| {
            if let Some(mut job) = self.current(v)? {
                if paused {
                    job.requeue();
                } else {
                    // A remote request may already have completed. Only an
                    // explicit retry should submit this input a second time.
                    job.state = JobState::Failed;
                    job.error = "learning_interrupted".into();
                    job.progress = None;
                    job.updated = now_ms();
                    job.extracted = job_entry_count(v, &job.id).unwrap_or(job.extracted);
                    // A broken statistics record can itself be the reason
                    // completion failed. Preserve the retryable job anyway.
                    if counter(v, |c| c.failed += 1).is_err() {
                        eprintln!("kaponir: interrupted job statistics unavailable");
                    }
                }
                store_job(v, &job)?;
            }
            Ok(())
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Exit {
    Stored,
    Superseded,
    WriteFailed,
}

#[derive(Default)]
struct Supervisor {
    live: HashMap<Id, Claim>,
    pending: Vec<(Claim, bool)>,
}

impl Supervisor {
    fn finished(&mut self, task: Result<(Id, Exit), JoinError>) {
        let (id, exit) = match task {
            Ok((id, exit)) => (id, exit),
            Err(err) if err.is_cancelled() => (err.id(), Exit::Superseded),
            Err(err) => (err.id(), Exit::WriteFailed),
        };
        if let Some(claim) = self.live.remove(&id)
            && exit != Exit::Stored
        {
            if exit == Exit::WriteFailed {
                eprintln!("kaponir: learning job interrupted before durable completion");
            }
            self.pending.push((claim, exit == Exit::Superseded));
        }
    }

    fn recover(&mut self, st: &State) {
        // Keep failed writes until the vault becomes available again.
        self.pending
            .retain(|(claim, paused)| st.with_vault(|_, v| claim.recover(v, *paused)).is_err());
    }
}

/// The loop owns only a weak State between iterations; closing the server stops it.
pub(crate) fn start(st: &Shared) {
    let weak = Arc::downgrade(st);
    tokio::spawn(async move {
        let mut ticks = 0u64;
        let mut tasks = JoinSet::new();
        let mut supervisor = Supervisor::default();
        loop {
            tokio::time::sleep(Duration::from_millis(250)).await;
            while let Some(task) = tasks.try_join_next_with_id() {
                supervisor.finished(task);
            }
            let Some(st) = weak.upgrade() else {
                break;
            };
            supervisor.recover(&st);
            if ticks.is_multiple_of(240) {
                if st.with_vault(|_, v| cleanup(v, now_ms())).is_err() {
                    eprintln!("kaponir: learning history cleanup failed");
                }
                let _guard = st.rule_changes.lock().await;
                st.recover_pending_decisions();
            }
            if ticks.is_multiple_of(4) {
                let active = st.traffic.active_turn_ids();
                if st
                    .with_vault(|_, v| question::release_due(v, now_ms(), &active))
                    .is_err()
                {
                    eprintln!("kaponir: question deadlines could not be checked");
                }
            }
            ticks += 1;
            let settings = st.learning.snapshot();
            if !settings.analysis.enabled || settings.analysis.provider == "none" {
                st.learning.set_queue_wait(Some(QueueWait::AnalysisPaused));
                if !tasks.is_empty() {
                    tasks.abort_all();
                    while let Some(task) = tasks.join_next_with_id().await {
                        supervisor.finished(task);
                    }
                    supervisor.recover(&st);
                    let _ = crate::worker::forward(&st, "/disable", Some(json!({}))).await;
                }
                continue;
            }
            if tasks.len() >= settings.analysis.parallelism {
                st.learning.set_queue_wait(Some(QueueWait::Capacity {
                    limit: settings.analysis.parallelism,
                }));
                continue;
            }
            let worker = crate::worker::forward(&st, "/status", None).await.ok();
            let categorization_needs_worker =
                !settings.analysis.auto_review && settings.categorization.provider == "local";
            let wait = match worker {
                Some(ref w) if w["online"] == true => {
                    if w["enabled"] != true {
                        Some(QueueWait::WorkerPaused)
                    } else if settings.analysis.provider == "local"
                        && (w["runtime_ready"] != true
                            || w["models"][&settings.analysis.model]["downloaded"] != true)
                    {
                        Some(QueueWait::DetectionModel)
                    } else if categorization_needs_worker
                        && (w["runtime_ready"] != true
                            || w["models"][&settings.categorization.model]["downloaded"] != true)
                    {
                        Some(QueueWait::CategorizationModel)
                    } else {
                        None
                    }
                }
                _ if settings.analysis.provider == "api" && !categorization_needs_worker => None,
                _ => Some(QueueWait::WorkerOffline),
            };
            st.learning.set_queue_wait(wait);
            if wait.is_some() {
                continue;
            }
            while tasks.len() < settings.analysis.parallelism {
                let next = st.with_vault(|_, v| {
                    let job = list::<Job>(v, "learning-job-queued", 1)?.into_iter().next();
                    if let Some(mut j) = job {
                        if st.learning.snapshot().revision != settings.revision {
                            return Ok(None);
                        }
                        question::claim(&mut j);
                        j.state = JobState::Running;
                        j.updated = now_ms();
                        j.started = Some(j.updated);
                        j.progress = Some(LearningProgress::Preparing);
                        j.attempts += 1;
                        store_job(v, &j)?;
                        Ok(Some(j))
                    } else {
                        Ok(None)
                    }
                });
                let job = match next {
                    Ok(Some(job)) => job,
                    Ok(None) => break,
                    Err(_) => {
                        eprintln!("kaponir: learning job could not be claimed");
                        break;
                    }
                };
                let claim = Claim::new(&job);
                let task = tasks.spawn(run_job(st.clone(), job, settings.clone()));
                supervisor.live.insert(task.id(), claim);
            }
        }
    });
}
pub(super) async fn run_job(st: Shared, mut job: Job, settings: Settings) -> Exit {
    let started = std::time::Instant::now();
    job.inference.clear();
    let mut revision = st.learning.revision_signal.subscribe();
    if *revision.borrow_and_update() != settings.revision {
        return Exit::Superseded;
    }
    let job_id = job.id.clone();
    let result = if job.revision != settings.revision {
        Err(anyhow::anyhow!("configuration_changed"))
    } else {
        tokio::select! {
            biased;
            _ = revision.changed() => return Exit::Superseded,
            (outcome, last) = st.learning.activity.track(&job_id, process(&st, &mut job, &settings)) => {
                job.last_call = last;
                outcome
            }
        }
    };
    match result {
        Ok(count) => {
            job.state = JobState::Succeeded;
            job.extracted = count;
            job.source.clear();
            job.context.clear();
            job.error.clear();
        }
        Err(error) => {
            job.state = JobState::Failed;
            job.error = safe_error(&error);
            job.extracted = st
                .with_vault(|_, v| job_entry_count(v, &job.id))
                .unwrap_or(0);
        }
    }
    let processing_time = started.elapsed();
    job.updated = now_ms();
    persist(&st, &job, processing_time).await
}

async fn persist(st: &State, result: &Job, elapsed: Duration) -> Exit {
    let claim = Claim::new(result);
    for delay in [0, 50, 200] {
        if delay != 0 {
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
        if st
            .with_vault(|_, v| complete(v, &claim, result, elapsed))
            .is_ok()
        {
            return Exit::Stored;
        }
    }
    Exit::WriteFailed
}

fn complete(v: &SqliteVault, claim: &Claim, result: &Job, elapsed: Duration) -> anyhow::Result<()> {
    v.transaction(|| {
        let Some(previous) = claim.current(v)? else {
            return Ok(());
        };
        // Recreate the projection for every transaction. finish may consume
        // arrivals or requeue a continuation before a later write rolls back.
        let mut job = result.clone();
        let succeeded = job.state == JobState::Succeeded;
        let (completion_time, newly_extracted) =
            question::finish(&mut job, previous.question, succeeded, elapsed);
        store_job(v, &job)?;
        if let Some(elapsed) = completion_time {
            record_completion(v, job.updated, elapsed)?;
        }
        counter(v, |c| {
            if succeeded {
                c.processed += u64::from(completion_time.is_some());
                c.extracted += newly_extracted as u64;
                if job.kind == "turn" {
                    c.turns += u64::from(completion_time.is_some());
                } else {
                    c.documents += 1;
                }
            } else {
                c.failed += 1;
            }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::learning::tests::job;

    fn running() -> anyhow::Result<(State, Job)> {
        let v = SqliteVault::open_in_memory(&[17; 32])?;
        let st = State::new(
            kaponir_core::Engine::builder([3; 32]).build()?,
            v,
            "test",
            Default::default(),
        )?;
        let mut j = job(27, "turn");
        j.state = JobState::Running;
        j.attempts = 1;
        j.started = Some(j.created);
        st.with_vault(|_, v| store_job(v, &j))?;
        Ok((st, j))
    }

    #[tokio::test]
    async fn panic_and_pause_recover_only_the_claimed_attempt() -> anyhow::Result<()> {
        for paused in [true, false] {
            let (st, j) = running()?;
            let mut supervisor = Supervisor::default();
            let mut tasks = JoinSet::<Exit>::new();
            let task = tasks.spawn(async move {
                if paused {
                    std::future::pending::<()>().await;
                }
                panic!("fixture panic");
            });
            supervisor.live.insert(task.id(), Claim::new(&j));
            if paused {
                task.abort();
            }
            supervisor.finished(tasks.join_next_with_id().await.unwrap());
            assert!(supervisor.live.is_empty());
            assert_eq!(supervisor.pending.len(), 1);
            supervisor.recover(&st);
            assert!(supervisor.pending.is_empty());
            st.with_vault(|_, v| {
                let recovered = record::<Job>(v, &j.id)?.unwrap();
                assert_eq!(recovered.source, j.source);
                if paused {
                    assert_eq!(recovered.state, JobState::Queued);
                } else {
                    assert_eq!(recovered.state, JobState::Failed);
                    let meta = record::<Value>(v, &format!("meta:{}", j.id))?.unwrap();
                    assert_eq!(meta["retryable"], true);
                    assert_eq!(meta["error"], "learning_interrupted");
                    assert!(!meta.to_string().contains(&j.source));
                }
                let mut newer = j.clone();
                newer.attempts += 1;
                store_job(v, &newer)?;
                Claim::new(&j).recover(v, paused)?;
                assert!(Claim::new(&newer).current(v)?.is_some());
                let counts = private::<Counters>(v, "learning:counters")?;
                assert_eq!(counts.failed, u64::from(!paused));
                Ok(())
            })?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn retry_only_persists_the_result_and_counts_it_once() -> anyhow::Result<()> {
        let (st, mut result) = running()?;
        let claim = Claim::new(&result);
        result.state = JobState::Succeeded;
        result.extracted = 4;
        result.clear_input();
        st.with_vault(|_, v| Ok(v.set_private_setting("learning:counters", b"malformed")?))?;
        let (exit, repaired) = tokio::join!(
            biased;
            persist(&st, &result, Duration::from_secs(2)),
            async {
                st.with_vault(|_, v| {
                    assert!(claim.current(v)?.is_some());
                    v.delete_private_setting("learning:counters")?;
                    Ok(())
                })
            }
        );
        repaired?;
        assert_eq!(exit, Exit::Stored);
        st.with_vault(|_, v| {
            complete(v, &claim, &result, Duration::from_secs(2))?;
            let saved = record::<Job>(v, &result.id)?.unwrap();
            assert_eq!(saved.state, JobState::Succeeded);
            let counts = private::<Counters>(v, "learning:counters")?;
            assert_eq!(
                (counts.processed, counts.extracted, counts.turns),
                (1, 4, 1)
            );
            Ok(())
        })
    }

    #[tokio::test]
    async fn persistent_completion_failure_does_not_strand_a_running_job() -> anyhow::Result<()> {
        let (st, mut result) = running()?;
        let claim = Claim::new(&result);
        result.state = JobState::Failed;
        st.with_vault(|_, v| Ok(v.set_private_setting("learning:counters", b"malformed")?))?;
        let exit = persist(&st, &result, Duration::ZERO).await;
        assert_eq!(exit, Exit::WriteFailed);
        let mut tasks = JoinSet::new();
        let task = tasks.spawn(async move { exit });
        let mut supervisor = Supervisor::default();
        supervisor.live.insert(task.id(), claim);
        supervisor.finished(tasks.join_next_with_id().await.unwrap());
        supervisor.recover(&st);
        st.with_vault(|_, v| {
            let j = record::<Job>(v, &result.id)?.unwrap();
            assert_eq!(j.state, JobState::Failed);
            assert!(j.has_claimed_input());
            Ok(())
        })
    }
}
