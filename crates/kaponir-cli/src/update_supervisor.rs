//! Keep the caller's foreground service alive across a verified executable replacement.
use crate::{
    update_binary,
    update_manifest::BinaryAsset,
    update_service::{self as store, OPERATION, Operation, Phase},
};
use anyhow::{Context, Result, ensure};
use std::{path::Path, process::ExitCode, time::Duration};
use tokio::{
    process::{Child, Command},
    signal::unix::{SignalKind, signal},
    time::{Instant, sleep},
};

pub const RESTART: u8 = 75;
pub const CHILD: &str = "KAPONIR_SERVE_SUPERVISED";
pub const REOPEN: &str = "KAPONIR_SERVE_RESTARTED";

async fn stop(child: &mut Child) -> Result<()> {
    if let Some(id) = child.id() {
        // SAFETY: child is owned by this supervisor and has not been reaped.
        unsafe {
            libc::kill(id as i32, libc::SIGTERM);
        }
        match tokio::time::timeout(Duration::from_secs(30), child.wait()).await {
            Ok(status) => {
                status?;
            }
            Err(_) => child.kill().await?,
        }
    }
    Ok(())
}

async fn running_version(
    client: &reqwest::Client,
    url: &str,
    token: Option<&str>,
    instance: &str,
) -> Option<String> {
    let mut request = client.get(url);
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    let response = request.send().await.ok()?.error_for_status().ok()?;
    let info = response.json::<serde_json::Value>().await.ok()?;
    if info["update_instance"] != instance {
        return None;
    }
    Some(info["version"].as_str()?.to_owned())
}

pub async fn run(home: &Path, exe: &Path, url: String, token: Option<&str>) -> Result<ExitCode> {
    let journal = home.join(OPERATION);
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(2))
        .build()?;
    let mut term = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut pending = store::read::<Operation>(&journal)
        .unwrap_or_else(|e| {
            eprintln!("kaponir: inspect update journal before updating: {e}");
            None
        })
        .filter(|o| matches!(o.phase, Phase::Installing | Phase::Restarting));
    let mut recovering_start = pending.is_some();
    let mut reopened = pending.is_some();
    let mut restoring = false;
    loop {
        let instance = store::nonce()?;
        let mut command = Command::new(exe);
        command.env("KAPONIR_UPDATE_INSTANCE", &instance);
        command
            .args(std::env::args_os().skip(1))
            .env(CHILD, "1")
            .kill_on_drop(true);
        if reopened {
            command.env(REOPEN, "1");
        }
        let mut process = command.spawn();
        if let Ok(child) = process.as_mut() {
            let deadline = Instant::now() + Duration::from_secs(60);
            if let Some(op) = pending.as_ref() {
                loop {
                    tokio::select! {
                        _=term.recv()=>{stop(child).await?;return Ok(ExitCode::SUCCESS);}
                        _=interrupt.recv()=>{stop(child).await?;return Ok(ExitCode::SUCCESS);}
                        _=sleep(Duration::from_millis(250))=>{}
                    }
                    if child.try_wait()?.is_some() || Instant::now() >= deadline {
                        break;
                    }
                    let Some(actual) = running_version(&client, &url, token, &instance).await
                    else {
                        continue;
                    };
                    if child.try_wait()?.is_none() {
                        let mut done = op.clone();
                        if actual == op.version && !restoring {
                            done.phase = Phase::Succeeded;
                        } else if actual == op.previous && (restoring || recovering_start) {
                            done.phase = if op.phase == Phase::Installing {
                                Phase::Failed
                            } else {
                                Phase::RolledBack
                            };
                        } else {
                            break;
                        }
                        recovering_start = false;
                        store::save(&journal, &done)?;
                        pending = None;
                        restoring = false;
                        break;
                    }
                }
            }
            if pending.is_none() {
                let status = tokio::select! {
                    _=term.recv()=>{stop(child).await?;return Ok(ExitCode::SUCCESS);}
                    _=interrupt.recv()=>{stop(child).await?;return Ok(ExitCode::SUCCESS);}
                    result=child.wait()=>result?
                };
                if status.code() != Some(i32::from(RESTART)) {
                    return Ok(ExitCode::from(status.code().unwrap_or(1) as u8));
                }
                let op =
                    store::read::<Operation>(&journal)?.context("missing restart transaction")?;
                ensure!(
                    op.phase == Phase::Restarting,
                    "unexpected restart transaction"
                );
                pending = Some(op);
                reopened = true;
                continue;
            }
            stop(child).await?;
        } else if pending.is_none() {
            return Err(process.expect_err("spawn failed").into());
        }
        let op = pending.as_mut().context("missing update transaction")?;
        let rollback = (|| -> Result<()> {
            ensure!(!restoring, "previous service did not become ready");
            let (id, old, new): (String, BinaryAsset, BinaryAsset) =
                store::read(&home.join("community-update-recovery.json"))?
                    .context("missing verified rollback receipt")?;
            ensure!(op.id == id, "rollback transaction mismatch");
            update_binary::rollback_verified(exe, &new, &old)
        })();
        if let Err(e) = rollback {
            op.phase = Phase::RecoveryRequired;
            op.detail = Some(e.to_string());
            store::save(&journal, op)?;
            return Err(e);
        }
        restoring = true;
    }
}
