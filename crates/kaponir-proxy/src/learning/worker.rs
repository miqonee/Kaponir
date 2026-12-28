//! Schedule learning jobs, reconcile interrupted writes and record completion.
use super::*;

/// The loop owns only a weak State between iterations; closing the server stops it.
pub(crate) fn start(st: &Shared) {
    let weak = Arc::downgrade(st);
    tokio::spawn(async move {
        let mut ticks = 0u64;
        let mut tasks = tokio::task::JoinSet::new();
        loop {
            tokio::time::sleep(Duration::from_millis(250)).await;
            while tasks.try_join_next().is_some() {}
            let Some(st) = weak.upgrade() else {
                break;
            };
            if ticks.is_multiple_of(240) {
                let _ = st.with_vault(|_, v| cleanup(v, now_ms()));
                let _guard = st.rule_changes.lock().await;
                if let Ok(entries) = st.with_vault(|_, v| {
                    let mut entries = list::<Entry>(v, "learning-entry-rolling_back", MAX_JOBS)?;
                    entries.extend(list::<Entry>(v, "learning-entry-applying", MAX_JOBS)?);
                    Ok(entries)
                }) {
                    for mut e in entries {
                        let _ = reconcile_entry(&st, &mut e);
                    }
                }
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
                    while tasks.join_next().await.is_some() {}
                    let _ = crate::worker::forward(&st, "/disable", Some(json!({}))).await;
                    let _ = st.with_vault(|_, v| {
                        for mut job in list::<Job>(v, "learning-job-running", MAX_JOBS)? {
                            job.requeue();
                            store_job(v, &job)?;
                        }
                        Ok(())
                    });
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
                        j.state = "running".into();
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
                let Ok(Some(job)) = next else {
                    break;
                };
                let state = st.clone();
                let config = settings.clone();
                tasks.spawn(async move {
                    run_job(state, job, config).await;
                });
            }
        }
    });
}
async fn run_job(st: Shared, mut job: Job, settings: Settings) {
    let started = std::time::Instant::now();
    job.inference.clear();
    let mut revision = st.learning.revision_signal.subscribe();
    if *revision.borrow_and_update() != settings.revision {
        return;
    }
    let job_id = job.id.clone();
    let result = if job.revision != settings.revision {
        Err(anyhow::anyhow!("configuration_changed"))
    } else {
        tokio::select! { biased; _ = revision.changed()=> return, (outcome,last) = st.learning.activity.track(&job_id, process(&st, &mut job, &settings))=>{job.last_call=last;outcome} }
    };
    let succeeded = result.is_ok();
    match result {
        Ok(count) => {
            job.state = "succeeded".into();
            job.extracted = count;
            job.source.clear();
            job.context.clear();
            job.error.clear();
        }
        Err(error) => {
            job.state = "failed".into();
            job.error = safe_error(&error);
            job.extracted = st
                .with_vault(|_, v| job_entry_count(v, &job.id))
                .unwrap_or(0);
        }
    }
    let processing_time = started.elapsed();
    job.updated = now_ms();
    if st
        .with_vault(|_, v| {
            transaction(v, || {
                let previous = record::<Job>(v, &job.id)?;
                if !previous.as_ref().is_some_and(|j| {
                    j.state == "running" && j.revision == job.revision && j.attempts == job.attempts
                }) {
                    return Ok(());
                }
                let previous = previous.expect("checked running job");
                let (completion_time, newly_extracted) =
                    question::finish(&mut job, previous.question, succeeded, processing_time);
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
        })
        .is_err()
    {
        eprintln!("kaponir: learning completion could not be persisted");
    }
}
