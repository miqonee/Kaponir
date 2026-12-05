use anyhow::Result;
use std::path::Path;

#[cfg(target_os = "linux")]
use crate::update_manifest::BinaryAsset;

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub use linux::{
    install, preflight, rollback, rollback_verified, verify_downloaded, verify_installed,
};
#[cfg(all(
    target_os = "linux",
    not(any(target_arch = "x86_64", target_arch = "aarch64"))
))]
pub fn install(_: &Path, _: &Path, _: &BinaryAsset, _: &BinaryAsset) -> Result<()> {
    anyhow::bail!("Standalone updates require Linux x86_64 or aarch64")
}
#[cfg(all(
    target_os = "linux",
    not(any(target_arch = "x86_64", target_arch = "aarch64"))
))]
pub fn preflight(_: &Path) -> Result<()> {
    anyhow::bail!("Standalone updates require Linux x86_64 or aarch64")
}
#[cfg(all(
    target_os = "linux",
    not(any(target_arch = "x86_64", target_arch = "aarch64"))
))]
pub fn verify_installed(_: &Path, _: &BinaryAsset) -> Result<()> {
    anyhow::bail!("Standalone updates require Linux x86_64 or aarch64")
}
#[cfg(all(
    target_os = "linux",
    not(any(target_arch = "x86_64", target_arch = "aarch64"))
))]
pub fn verify_downloaded(_: &Path, _: &BinaryAsset) -> Result<()> {
    anyhow::bail!("Standalone updates require Linux x86_64 or aarch64")
}
#[cfg(not(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
pub fn rollback(_: &Path) -> Result<()> {
    anyhow::bail!("Standalone rollback requires Linux x86_64 or aarch64")
}

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod linux {
    use super::{BinaryAsset, Path, Result};
    use crate::update_manifest::{MAX_BINARY_BYTES, verify_binary_file};
    use anyhow::{Context, bail, ensure};
    use std::{
        env,
        fs::{self, File, Metadata, OpenOptions},
        io::{self, Read, Seek, SeekFrom},
        os::{
            fd::AsRawFd,
            unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        },
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };
    const TARGET: &str = "kaponir";
    const PREVIOUS: &str = ".kaponir.previous";
    const OPEN_SAFELY: i32 = libc::O_NOFOLLOW | libc::O_NONBLOCK;
    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn open_read(path: &Path) -> io::Result<File> {
        OpenOptions::new()
            .read(true)
            .custom_flags(OPEN_SAFELY)
            .open(path)
    }

    fn safe_file(file: &File, uid: u32) -> Result<Metadata> {
        let m = file.metadata()?;
        ensure!(
            m.is_file() && m.uid() == uid && m.nlink() == 1 && m.mode() & 0o7022 == 0,
            "Expected an owned, single-link regular file without elevated or shared write permissions"
        );
        Ok(m)
    }

    fn identity(m: &Metadata) -> (u64, u64) {
        (m.dev(), m.ino())
    }

    struct Installation {
        dir: File,
        path: PathBuf,
        old: File,
        meta: Metadata,
        uid: u32,
    }

    impl Installation {
        fn open(target: &Path) -> Result<Self> {
            Self::open_checked(target, None)
        }

        fn open_checked(target: &Path, installed: Option<&BinaryAsset>) -> Result<Self> {
            // SAFETY: Linux exposes these zero-argument, side-effect-free UID queries.
            let (uid, real) = unsafe { (libc::geteuid(), libc::getuid()) };
            ensure!(
                uid != 0 && uid == real,
                "Standalone updates require a non-root per-user installation"
            );
            ensure!(
                target.is_absolute() && target.file_name().is_some_and(|s| s == TARGET),
                "Install Kaponir as an executable named 'kaponir' in your own directory"
            );
            let parent = target.parent().context("Missing installation directory")?;
            ensure!(
                fs::canonicalize(parent)? == parent && fs::canonicalize(target)? == target,
                "Symlinked/non-canonical executable paths are not supported"
            );
            let home = fs::canonicalize(env::var_os("HOME").context("HOME is unset")?)?;
            let system = [
                "/usr", "/bin", "/sbin", "/etc", "/opt", "/boot", "/var", "/tmp", "/run", "/proc",
                "/sys", "/dev", "/lib", "/lib64", "/srv", "/nix", "/snap", "/root",
            ];
            ensure!(
                home != Path::new("/")
                    && parent.starts_with(&home)
                    && !system.iter().any(|tree| parent.starts_with(tree)),
                "Standalone updates require an installation inside the current user's HOME"
            );
            for ancestor in parent.ancestors() {
                let m = fs::symlink_metadata(ancestor)?;
                ensure!(
                    m.is_dir() && (m.uid() == 0 || m.uid() == uid) && m.mode() & 0o022 == 0,
                    "Unsafe installation directory: {}",
                    ancestor.display()
                );
            }
            let dir = open_read(parent)?;
            let dir_meta = dir.metadata()?;
            ensure!(
                dir_meta.is_dir() && dir_meta.uid() == uid && dir_meta.mode() & 0o7022 == 0,
                "Installation directory must be owned and writable only by the current user"
            );
            let path = PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()));
            let (old, meta) = if let Some(asset) = installed {
                let mut file = open_read(&path.join(TARGET))?;
                let meta = safe_file(&file, uid)?;
                verify_signed_executable(&mut file, asset)?;
                (file, meta)
            } else {
                Self::open_running(&path, uid)?
            };
            Ok(Self {
                dir,
                path,
                old,
                meta,
                uid,
            })
        }

        fn lock(&self) -> Result<File> {
            let lock = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .custom_flags(OPEN_SAFELY)
                .open(self.path.join(".kaponir.update.lock"))?;
            ensure!(
                safe_file(&lock, self.uid)?.mode() & 0o077 == 0,
                "Update lock permissions must be private"
            );
            lock.try_lock()
                .context("Another updater is running or filesystem locking is unsupported")?;
            Ok(lock)
        }

        fn open_running(path: &Path, uid: u32) -> Result<(File, Metadata)> {
            let old = open_read(&path.join(TARGET))?;
            let meta = safe_file(&old, uid)?;
            ensure!(
                meta.mode() & 0o100 != 0
                    && identity(&meta) == identity(&fs::metadata("/proc/self/exe")?),
                "The installed executable no longer matches this process; retry with the installed version"
            );
            Ok((old, meta))
        }

        fn reopen_running(&mut self) -> Result<()> {
            (self.old, self.meta) = Self::open_running(&self.path, self.uid)?;
            Ok(())
        }

        fn previous(&self) -> Result<Option<File>> {
            match open_read(&self.path.join(PREVIOUS)) {
                Ok(f) => {
                    ensure!(
                        safe_file(&f, self.uid)?.mode() & 0o100 != 0,
                        "Previous binary is not executable"
                    );
                    Ok(Some(f))
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e).context("Cannot open the previous binary safely"),
            }
        }

        fn commit(&self, staged: Stage, name: &str) -> Result<()> {
            fs::rename(&staged.path, self.path.join(name))
                .with_context(|| format!("Cannot replace {name}"))?;
            self.dir.sync_all().with_context(|| {
                format!(
                    "{name} has been replaced, but directory sync failed; inspect before retrying"
                )
            })
        }
    }

    struct Stage {
        path: PathBuf,
        file: File,
    }

    impl Stage {
        fn copy(dir: &Path, source: &mut File, size: u64, mode: u32) -> Result<Self> {
            for _ in 0..128 {
                let seq = SEQ.fetch_add(1, Ordering::Relaxed);
                let path = dir.join(format!(".kaponir.update.part-{}-{seq}", std::process::id()));
                let file = match OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&path)
                {
                    Ok(file) => file,
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(e) => return Err(e).context("Cannot open private staging file"),
                };
                let mut stage = Self { path, file };
                source.seek(SeekFrom::Start(0))?;
                let written = io::copy(&mut (&mut *source).take(size), &mut stage.file)?;
                let mut end = [0; 1];
                ensure!(
                    written == size && source.read(&mut end)? == 0,
                    "Source changed size during update"
                );
                stage
                    .file
                    .set_permissions(fs::Permissions::from_mode(mode & 0o777))?;
                stage.file.sync_all().context("Cannot sync staged binary")?;
                return Ok(stage);
            }
            bail!("No free private staging file")
        }
    }

    impl Drop for Stage {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.path);
        }
    }

    fn validate_executable(file: &mut File) -> Result<()> {
        file.seek(SeekFrom::Start(0))?;
        let mut h = [0; 20];
        file.read_exact(&mut h)
            .context("Release is not a supported ELF executable")?;
        let machine = if cfg!(target_arch = "x86_64") {
            62
        } else {
            183
        };
        ensure!(
            &h[..7] == b"\x7fELF\x02\x01\x01"
                && matches!(u16::from_le_bytes([h[16], h[17]]), 2 | 3)
                && u16::from_le_bytes([h[18], h[19]]) == machine,
            "Release is not a supported ELF executable for this architecture"
        );
        Ok(())
    }

    fn verify_signed_executable(file: &mut File, asset: &BinaryAsset) -> Result<()> {
        validate_executable(file)?;
        verify_binary_file(asset, file)
    }

    /// Validate local configuration without creating a lock or any other file.
    pub fn preflight(target: &Path) -> Result<()> {
        let mut i = Installation::open(target)?;
        ensure!(
            (64..=MAX_BINARY_BYTES).contains(&i.meta.len()),
            "Installed executable has no supported release binary size"
        );
        validate_executable(&mut i.old)
    }

    /// Authenticate the executable backing the running process, read-only.
    pub fn verify_installed(target: &Path, old_asset: &BinaryAsset) -> Result<()> {
        let mut i = Installation::open(target)?;
        verify_signed_executable(&mut i.old, old_asset)
            .context("installed executable differs from its signed release; install manually")
    }

    fn read_verified_download(
        downloaded: &Path,
        uid: u32,
        asset: &BinaryAsset,
    ) -> Result<(File, Metadata)> {
        let mut source = open_read(downloaded).context("Cannot open verified artifact")?;
        let meta = safe_file(&source, uid)?;
        ensure!(
            meta.mode() & 0o077 == 0,
            "Update artifact permissions must be private"
        );
        verify_signed_executable(&mut source, asset)?;
        Ok((source, meta))
    }

    /// Validate the signed executable format and architecture before any smoke execution.
    pub fn verify_downloaded(downloaded: &Path, asset: &BinaryAsset) -> Result<()> {
        // SAFETY: Linux geteuid has no arguments or side effects.
        let uid = unsafe { libc::geteuid() };
        read_verified_download(downloaded, uid, asset)?;
        Ok(())
    }

    /// The caller supplies both artifacts from independently verified manifests.
    /// No data, configuration, or running processes are changed.
    pub fn install(
        downloaded: &Path,
        target: &Path,
        old_asset: &BinaryAsset,
        new_asset: &BinaryAsset,
    ) -> Result<()> {
        let mut i = Installation::open(target)?;
        verify_signed_executable(&mut i.old, old_asset)
            .context("installed executable changed after verification")?;
        let (mut source, m) = read_verified_download(downloaded, i.uid, new_asset)?;
        let _lock = i.lock()?;
        i.reopen_running()?;
        verify_signed_executable(&mut i.old, old_asset)
            .context("installed executable changed before the replacement lock")?;
        i.previous()?; // Do not overwrite an unexpected object at the backup path.
        let mut staged = Stage::copy(&i.path, &mut source, m.len(), i.meta.mode())?;
        let mut previous = Stage::copy(&i.path, &mut i.old, i.meta.len(), i.meta.mode())?;
        verify_signed_executable(&mut staged.file, new_asset)?;
        verify_signed_executable(&mut previous.file, old_asset)?;
        i.commit(previous, PREVIOUS)?;
        i.commit(staged, TARGET)
    }

    /// The supervisor can restore a candidate that cannot start. Bind both files
    /// to the signed assets recorded before the swap and recheck under the same CLI lock.
    pub fn rollback_verified(
        target: &Path,
        candidate: &BinaryAsset,
        previous: &BinaryAsset,
    ) -> Result<()> {
        let i = Installation::open_checked(target, Some(candidate))?;
        let _lock = i.lock()?;
        let mut active = open_read(&i.path.join(TARGET))?;
        safe_file(&active, i.uid)?;
        verify_signed_executable(&mut active, candidate)?;
        let mut source = i.previous()?.context("missing previous executable")?;
        verify_signed_executable(&mut source, previous)?;
        let meta = source.metadata()?;
        let mut staged = Stage::copy(&i.path, &mut source, meta.len(), meta.mode())?;
        verify_signed_executable(&mut staged.file, previous)?;
        i.commit(staged, TARGET)
    }

    /// Restores only the previous executable, not data or database schemas.
    pub fn rollback(target: &Path) -> Result<()> {
        let mut i = Installation::open(target)?;
        let _lock = i.lock()?;
        i.reopen_running()?;
        let mut source = i
            .previous()?
            .context("No previous Kaponir binary was saved")?;
        let m = source.metadata()?;
        validate_executable(&mut source)?;
        let staged = Stage::copy(&i.path, &mut source, m.len(), m.mode())?;
        i.commit(staged, TARGET)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn forged_build_stamp_is_not_proof_of_installed_bytes() {
            use crate::update_manifest::test_asset;
            use std::os::unix::fs::DirBuilderExt;

            let dir =
                env::temp_dir().join(format!("kaponir-attestation-test-{}", std::process::id()));
            fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
            let path = dir.join(TARGET);
            let mut elf = [0; 64];
            elf[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
            elf[16] = 3;
            elf[18] = if cfg!(target_arch = "x86_64") {
                62
            } else {
                183
            };
            elf[40..45].copy_from_slice(b"1.1.0");
            let signed = test_asset(&elf);
            fs::write(&path, elf).unwrap();
            assert!(verify_signed_executable(&mut open_read(&path).unwrap(), &signed).is_ok());

            // Same apparent version, same length, different contents.
            elf[63] = 1;
            fs::write(&path, elf).unwrap();
            assert!(verify_signed_executable(&mut open_read(&path).unwrap(), &signed).is_err());
            fs::write(&path, &elf[..63]).unwrap();
            assert!(verify_signed_executable(&mut open_read(&path).unwrap(), &signed).is_err());

            // Even the expected digest must not make a non-ELF executable valid.
            elf[0] = 0;
            fs::write(&path, elf).unwrap();
            assert!(
                verify_signed_executable(&mut open_read(&path).unwrap(), &test_asset(&elf))
                    .is_err()
            );
            assert!(!dir.join(PREVIOUS).exists());
            assert!(!dir.join(".kaponir.update.lock").exists());
            assert_eq!(fs::read(&path).unwrap(), elf);
            fs::remove_dir_all(&dir).unwrap();
        }
        #[test]
        fn protected_open_refuses_symlink() {
            use std::os::unix::fs::{DirBuilderExt, symlink};
            let dir = env::temp_dir().join(format!("kaponir-link-test-{}", std::process::id()));
            fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
            let target = dir.join("actual");
            let link = dir.join("link");
            fs::write(&target, b"fixture").unwrap();
            symlink(&target, &link).unwrap();
            let result = open_read(&link);
            fs::remove_dir_all(&dir).unwrap();
            assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::ELOOP));
        }

        #[test]
        fn private_stage_preserves_permissions_and_cleans_up() {
            let dir = env::temp_dir();
            let exe = env::current_exe().unwrap();
            let mut source = open_read(&exe).unwrap();
            let size = source.metadata().unwrap().len();
            validate_executable(&mut source).unwrap();
            let stage = Stage::copy(&dir, &mut source, size, 0o750).unwrap();
            let path = stage.path.clone();
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o750
            );
            assert_eq!(fs::read(&exe).unwrap(), fs::read(&path).unwrap());
            drop(stage);
            assert!(!path.exists());
            let mut wrong = open_read(&exe).unwrap();
            assert!(Stage::copy(&dir, &mut wrong, 1, 0o700).is_err());
        }
    }
}
