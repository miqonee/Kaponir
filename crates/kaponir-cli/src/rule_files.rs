//! File publication shared by rules and pack settings. Only a complete, synced
//! candidate may appear at the destination, including on the very first write.
use anyhow::{Context, Result, bail, ensure};
use kaponir_proxy::RuleEditError;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

pub(super) fn read(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| path.display().to_string()),
    }
}

fn lock_existing(target: &Path) -> Result<File> {
    // A rename alone would bypass the file's write permissions and detach aliases.
    let file = OpenOptions::new()
        .write(true)
        .open(target)
        .with_context(|| target.display().to_string())?;
    // Unix advisory locks serialize cooperating writers during compare-and-rename.
    // On Windows an exclusive lock would also block the second read below.
    #[cfg(unix)]
    match file.try_lock() {
        Ok(()) => (),
        Err(fs::TryLockError::WouldBlock) => bail!(RuleEditError::revision_conflict()),
        Err(fs::TryLockError::Error(err)) => return Err(err.into()),
    }
    #[cfg(unix)]
    match std::os::unix::fs::MetadataExt::nlink(&file.metadata()?) {
        1 => (),
        0 => bail!(RuleEditError::revision_conflict()),
        _ => bail!(
            "{} has multiple hard links; atomic replacement would detach its aliases",
            target.display()
        ),
    }
    Ok(file)
}

pub(super) fn publish(path: &Path, original: Option<&str>, updated: &str) -> Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    if original.unwrap_or_default() == updated {
        ensure!(
            read(path)?.as_deref() == original,
            RuleEditError::revision_conflict()
        );
        return Ok(());
    }
    let target = if original.is_some() {
        path.canonicalize()?
    } else {
        fs::create_dir_all(path.parent().context("missing settings directory")?)?;
        path.to_owned()
    };
    let guard = original.map(|_| lock_existing(&target)).transpose()?;
    let tmp = target.with_added_extension(format!(
        "{}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut output = options.open(&tmp)?;
    let result = (|| -> Result<()> {
        output.write_all(updated.as_bytes())?;
        if let Some(file) = &guard {
            output.set_permissions(file.metadata()?.permissions())?;
        }
        output.sync_all()?;
        drop(output);
        if let Some(before) = original {
            ensure!(
                path.canonicalize()? == target && fs::read_to_string(&target)? == before,
                RuleEditError::revision_conflict()
            );
            fs::rename(&tmp, &target)?;
        } else {
            // A concurrent first writer must win, never be overwritten by rename.
            match fs::hard_link(&tmp, &target) {
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                    bail!(RuleEditError::revision_conflict())
                }
                other => other?,
            }
        }
        Ok(())
    })();
    if result.is_err() || original.is_none() {
        let _ = fs::remove_file(tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_creation_and_stale_snapshots_never_overwrite_another_writer() {
        let dir = std::env::temp_dir().join(format!(
            "kaponir-write-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("team.toml");
        let mut current = None;
        for versions in [["# first", "# second"], ["# third", "# fourth"]] {
            // Existing-file advisory locks are Unix-specific.
            if cfg!(not(unix)) && current.is_some() {
                break;
            }
            let start = std::sync::Barrier::new(2);
            let write = |value| {
                start.wait();
                publish(&path, current, value)
            };
            let results = std::thread::scope(|s| {
                let one = s.spawn(|| write(versions[0]));
                let two = s.spawn(|| write(versions[1]));
                [one.join().unwrap(), two.join().unwrap()]
            });
            assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
            let winner = usize::from(results[0].is_err());
            assert_eq!(
                results[1 - winner].as_ref().unwrap_err().to_string(),
                "rule_list_changed"
            );
            current = Some(versions[winner]);
            assert_eq!(read(&path).unwrap().as_deref(), current);
            assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        }
        for original in [None, Some("# older")] {
            assert_eq!(
                publish(&path, original, "# stale").unwrap_err().to_string(),
                "rule_list_changed"
            );
            assert_eq!(read(&path).unwrap().as_deref(), current);
            assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
