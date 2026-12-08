use crate::{update_binary, update_manifest};
use anyhow::{Context, Result, bail, ensure};
use clap::Args;
use kaponir_core::OFFICIAL_RELEASE_VERSION as RELEASE_VERSION;
use ring::rand::{SecureRandom, SystemRandom};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

pub const CLI_VERSION: &str = kaponir_core::PRODUCT_VERSION;

#[derive(Args, Default)]
#[command(group(clap::ArgGroup::new("update-action").args(["apply", "stage", "rollback"])))]
pub struct UpdateArgs {
    /// Local, independently provisioned Ed25519 public key (64 hex characters).
    #[arg(long, conflicts_with = "rollback")]
    trust_key: Option<PathBuf>,
    /// Use this exact stable version instead of discovering the latest release.
    #[arg(long, conflicts_with = "rollback")]
    target_version: Option<String>,
    /// Print the verified manifest for --target-version.
    #[arg(long, requires = "target_version", conflicts_with_all = ["apply", "stage", "rollback"])]
    show_manifest: bool,
    /// Replace the current standalone Linux executable or recreate an enrolled Compose project.
    #[arg(long)]
    apply: bool,
    /// Pull the approved immutable images for an enrolled Compose project; do not activate them.
    #[arg(long, requires = "compose_enrollment")]
    stage: bool,
    /// Restore the previous executable only; do not restore data or restart a service.
    #[arg(long, conflicts_with = "compose_enrollment")]
    rollback: bool,
    /// Operator-owned host Compose enrollment file.
    #[arg(long)]
    compose_enrollment: Option<PathBuf>,
    /// Installed official release (X.Y.Z); its archived signed manifest authorizes the old images.
    #[arg(long, requires_all = ["compose_enrollment", "apply"])]
    compose_current_version: Option<String>,
    /// Intentional local Docker CLI binary path; default: /usr/bin/docker.
    #[arg(long, requires = "compose_enrollment")]
    compose_docker_bin: Option<PathBuf>,
    /// Include the worker image as well as proxy; must match enrollment.
    #[arg(long, requires = "compose_enrollment")]
    with_worker: bool,
}

pub(crate) fn inside_container() -> bool {
    std::env::var_os("KAPONIR_IN_CONTAINER").is_some()
        || Path::new("/.dockerenv").exists()
        || Path::new("/run/.containerenv").exists()
}

#[cfg(target_os = "linux")]
fn trust_key(path: &Path) -> Result<String> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    // SAFETY: Linux geteuid has no arguments or side effects.
    let uid = unsafe { libc::geteuid() };
    let path = std::path::absolute(path)?;
    ensure!(
        fs::canonicalize(&path).context("resolve the locally trusted public key")? == path,
        "trusted key path must not use symlinks or parent traversals"
    );
    for dir in path.ancestors().skip(1) {
        let m = fs::symlink_metadata(dir)?;
        ensure!(
            m.is_dir() && (m.uid() == uid || m.uid() == 0) && m.mode() & 0o022 == 0,
            "trusted key path has an unowned or shared-writable directory"
        );
    }
    let file = fs::OpenOptions::new()
        .read(true)
        // O_NOFOLLOW | O_NONBLOCK on supported Linux targets; do not follow links
        // or block opening a special file if the final object was replaced.
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
        .context("open the locally trusted public key")?;
    let m = file.metadata()?;
    ensure!(
        m.is_file()
            && (m.uid() == uid || m.uid() == 0)
            && m.nlink() == 1
            && m.mode() & 0o022 == 0
            && m.len() <= 128,
        "trusted key must be a small owned regular file not writable by others"
    );
    let mut key = String::new();
    file.take(129).read_to_string(&mut key)?;
    ensure!(key.len() <= 128, "trusted key exceeds size limit");
    Ok(key.trim().to_owned())
}

#[cfg(not(target_os = "linux"))]
fn trust_key(_: &Path) -> Result<String> {
    bail!("Community CLI update trust policy is supported on Linux only")
}

pub(crate) fn verification_trust(path: Option<&Path>) -> Result<update_manifest::ReleaseTrust> {
    let configured = std::env::var_os("KAPONIR_UPDATE_TRUST_KEY").map(PathBuf::from);
    if let Some(path) = path.or(configured.as_deref()) {
        let key = trust_key(path)?;
        if key != update_manifest::COMMUNITY_PUBLIC_KEY.trim() {
            return Ok(update_manifest::ReleaseTrust::Ed25519(
                update_manifest::parse_trust_key(&key)?,
            ));
        }
    }
    Ok(update_manifest::ReleaseTrust::GitHub)
}

fn standalone_epoch(version: Option<&str>, epoch: Option<&str>) -> Result<u32> {
    let version = version.context(
        "a development or legacy build cannot apply updates; install an official Community release first",
    )?;
    update_manifest::parse_version(version).context("invalid installed release version")?;
    epoch
        .filter(|v| !v.starts_with('0') && v.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|v| v.parse::<u32>().ok())
        .context("installed build has no trusted data-compatibility epoch; update manually")
}

#[cfg(any(target_os = "linux", test))]
fn verified_standalone_base(
    signed_release: Result<update_manifest::Manifest>,
    compiled_epoch: u32,
    next_epoch: u32,
) -> Result<update_manifest::Manifest> {
    let installed = signed_release
        .context("cannot verify the installed standalone release; no file was changed")?;
    ensure!(
        installed.data_compat == compiled_epoch,
        "installed binary's data epoch differs from the signed release; install manually"
    );
    ensure!(
        installed.data_compat == next_epoch,
        "release changes the data-compatibility epoch; back up and migrate manually"
    );
    Ok(installed)
}

#[cfg(target_os = "linux")]
struct Scratch(PathBuf);
#[cfg(target_os = "linux")]
impl Scratch {
    fn new() -> Result<Self> {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};
        let parent = Path::new("/tmp");
        let m = fs::symlink_metadata(parent)?;
        ensure!(
            m.is_dir() && m.uid() == 0 && m.mode() & 0o1000 != 0,
            "private staging requires a root-owned sticky /tmp"
        );
        // Put unverified bytes only in a freshly-created private directory.
        let mut nonce = [0u8; 16];
        SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| anyhow::anyhow!("could not generate a staging name"))?;
        let nonce: String = nonce.iter().map(|b| format!("{b:02x}")).collect();
        let path = parent.join(format!("kaponir-update-{nonce}"));
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        Ok(Self(path))
    }
}
#[cfg(target_os = "linux")]
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(target_os = "linux")]
fn smoke_verified_binary(path: &Path, version: &str) -> Result<()> {
    use std::{
        os::unix::fs::PermissionsExt,
        process::{Command, Stdio},
        time::{Duration, Instant},
    };
    let dir = path.parent().context("missing private staging directory")?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    let mut child = Command::new(path)
        .arg("--version")
        .current_dir(dir)
        .env_clear()
        .env("HOME", dir)
        .env("KAPONIR_HOME", dir.join("no-user-data"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("verified executable cannot start on this host; previous binary unchanged")?;
    let limit = Instant::now() + Duration::from_secs(8);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < limit => std::thread::sleep(Duration::from_millis(15)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                bail!("version smoke test timed out; previous binary unchanged");
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error).context("could not check candidate version");
            }
        }
    };
    let mut out = String::new();
    child
        .stdout
        .take()
        .context("missing version output")?
        .take(129)
        .read_to_string(&mut out)?;
    ensure!(
        status.success() && out.len() <= 128 && out.trim_end() == format!("kaponir {version}"),
        "signed executable did not report the expected release version; previous binary unchanged"
    );
    Ok(())
}

#[cfg(target_os = "linux")]
fn verify_then_smoke(
    path: &Path,
    asset: &update_manifest::BinaryAsset,
    smoke: impl FnOnce() -> Result<()>,
) -> Result<()> {
    update_binary::verify_downloaded(path, asset)?;
    smoke()
}

pub fn run(args: UpdateArgs) -> Result<()> {
    let is_compose = args.compose_enrollment.is_some();
    ensure!(
        !is_compose || args.stage || args.apply,
        "specify --stage or --apply for Compose"
    );
    ensure!(
        !(is_compose && args.apply) || args.compose_current_version.is_some(),
        "Compose apply requires --compose-current-version X.Y.Z to verify the installed release"
    );
    let writes = args.apply || args.stage || args.rollback;
    if writes {
        ensure!(
            !inside_container(),
            "run this update action on the host; a running container is not modified"
        );
    }
    if args.rollback {
        update_binary::rollback(&std::env::current_exe()?)?;
        println!(
            "Previous executable restored. Data unchanged; restart any running Kaponir process yourself."
        );
        return Ok(());
    }

    // Missing build or trust configuration must refuse before network or any
    // write to a local installation. Compose verifies the epoch of both images.
    let installed_epoch = if args.apply && !is_compose {
        Some(standalone_epoch(
            RELEASE_VERSION,
            option_env!("KAPONIR_UPDATE_COMPAT_EPOCH"),
        )?)
    } else {
        None
    };
    let key = verification_trust(args.trust_key.as_deref())?;
    #[cfg(target_os = "linux")]
    let install_target = if installed_epoch.is_some() {
        let target = std::env::current_exe()?;
        update_binary::preflight(&target)?;
        Some(target)
    } else {
        None
    };
    #[cfg(not(target_os = "linux"))]
    ensure!(
        installed_epoch.is_none(),
        "standalone update is only available on Linux x86_64 or aarch64"
    );
    // Compose staging inspects running containers on the host. A newer CLI
    // must not suppress a release for an older enrolled Compose project.
    let installed = if is_compose {
        "0.0.0"
    } else {
        RELEASE_VERSION.unwrap_or("0.0.0")
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let update = if let Some(version) = &args.target_version {
        let target = update_manifest::parse_version(version)?;
        if args.apply {
            let current = args.compose_current_version.as_deref().unwrap_or(installed);
            ensure!(
                target > update_manifest::parse_version(current)?,
                "expected a newer release"
            );
        }
        let manifest = runtime.block_on(update_manifest::installed_release(&key, version))?;
        if args.show_manifest {
            println!("{}", serde_json::to_string(&manifest)?);
            return Ok(());
        }
        update_manifest::AvailableUpdate {
            manifest,
            changelog: None,
        }
    } else if let Some(update) = runtime.block_on(update_manifest::discover(&key, installed))? {
        update
    } else {
        println!("No newer stable Community release.");
        return Ok(());
    };
    let m = &update.manifest;
    if is_compose {
        let enrollment = std::path::absolute(
            args.compose_enrollment
                .context("Compose enrollment required")?,
        )?;
        let mut command = std::process::Command::new("/usr/bin/python3");
        command.env_clear().env("PATH", "/usr/bin:/bin");
        if let Some(home) = std::env::var_os("HOME") {
            command.env("HOME", home);
        }
        command
            .args([
                "-I",
                "-c",
                include_str!("../../../scripts/community-compose-update.py"),
            ])
            .arg("--enrollment")
            .arg(enrollment)
            .args([
                "--version",
                &m.version,
                "--proxy",
                &m.images.proxy,
                "--pull",
            ]);
        if let Some(bin) = &args.compose_docker_bin {
            command.arg("--docker-bin").arg(bin);
        }
        if args.apply {
            let old = runtime
                .block_on(update_manifest::installed_release(
                    &key,
                    args.compose_current_version
                        .as_deref()
                        .expect("checked above"),
                ))
                .context("cannot verify the installed Compose release; no service was stopped")?;
            command.args([
                "--old-version",
                &old.version,
                "--old-data-compat",
                &old.data_compat.to_string(),
                "--old-git-sha",
                &old.git_sha,
                "--old-proxy",
                &old.images.proxy,
            ]);
            if args.with_worker {
                command.args(["--old-worker", &old.images.worker]);
            }
            command.args([
                "--activate",
                "--data-compat",
                &m.data_compat.to_string(),
                "--git-sha",
                &m.git_sha,
            ]);
        }
        if args.with_worker {
            command.args(["--worker", &m.images.worker]);
        }
        let status = command
            .status()
            .context("Compose update helper needs Python 3 on the host")?;
        ensure!(
            status.success(),
            "Compose update did not complete; check reported state before retrying"
        );
        return Ok(());
    }
    println!(
        "Installed: {}",
        RELEASE_VERSION.unwrap_or("development/legacy (unknown release)")
    );
    println!("Available: {} ({})", m.version, m.git_sha);
    if let Some(notes) = update
        .changelog
        .as_deref()
        .filter(|notes| !notes.is_empty())
    {
        println!("Changelog (GitHub text):\n{notes}");
    }
    if !args.apply {
        println!("Check only; nothing was installed.");
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    {
        let target = install_target.context("missing standalone update target")?;
        let compiled_epoch = installed_epoch.context("missing installed build's data epoch")?;
        runtime.block_on(install_binary(
            &key,
            installed,
            compiled_epoch,
            m,
            &target,
            |_, _| Ok(()),
        ))?;
        println!(
            "Executable installed. User data unchanged; restart any running Kaponir process yourself."
        );
        Ok(())
    }
    #[cfg(not(target_os = "linux"))]
    bail!(
        "standalone update is available on Linux only; install with your platform's package manager"
    )
}

#[cfg(target_os = "linux")]
pub(crate) fn host_asset(m: &update_manifest::Manifest) -> Result<&update_manifest::BinaryAsset> {
    let arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        _ => bail!("standalone update is unavailable on this architecture"),
    };
    m.binaries
        .iter()
        .find(|item| item.os == "linux" && item.arch == arch)
        .context("release has no signed standalone binary for this platform")
}

#[cfg(target_os = "linux")]
pub(crate) async fn install_binary(
    key: &update_manifest::ReleaseTrust,
    installed: &str,
    compiled_epoch: u32,
    m: &update_manifest::Manifest,
    target: &Path,
    before_replace: impl FnOnce(
        &update_manifest::BinaryAsset,
        &update_manifest::BinaryAsset,
    ) -> Result<()>,
) -> Result<()> {
    let asset = host_asset(m)?;
    let signed_base = verified_standalone_base(
        update_manifest::installed_release(key, installed).await,
        compiled_epoch,
        m.data_compat,
    )?;
    let installed_asset = host_asset(&signed_base)?;
    update_binary::verify_installed(target, installed_asset)?;
    let scratch = Scratch::new()?;
    let path = scratch.0.join("kaponir");
    update_manifest::download_binary(asset, &path).await?;
    verify_then_smoke(&path, asset, || smoke_verified_binary(&path, &m.version))?;
    before_replace(installed_asset, asset)?;
    update_binary::install(&path, target, installed_asset, asset)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    #[test]
    fn authenticated_bytes_of_wrong_format_or_arch_do_not_reach_smoke() {
        use crate::update_manifest::test_asset;
        use std::{
            cell::Cell,
            os::unix::fs::{DirBuilderExt, PermissionsExt},
        };

        let dir = std::env::temp_dir().join(format!("kaponir-smoke-guard-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let path = dir.join("fixture");
        let mut elf = [0; 64];
        elf[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        elf[16] = 3;
        let (host, foreign) = if cfg!(target_arch = "x86_64") {
            (62, 183)
        } else {
            (183, 62)
        };
        elf[18] = host;
        fs::write(&path, elf).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let called = Cell::new(0);
        let smoke = || {
            called.set(called.get() + 1);
            Ok(())
        };
        // test_asset pins the exact digest and length as an already trusted
        // manifest would. No signing key is needed and the fixture is never run.
        assert!(verify_then_smoke(&path, &test_asset(&elf), smoke).is_ok());
        assert_eq!(called.get(), 1);
        elf[18] = foreign;
        fs::write(&path, elf).unwrap();
        assert!(verify_then_smoke(&path, &test_asset(&elf), smoke).is_err());
        elf[0] = 0;
        elf[18] = host;
        fs::write(&path, elf).unwrap();
        assert!(verify_then_smoke(&path, &test_asset(&elf), smoke).is_err());
        assert_eq!(called.get(), 1);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn standalone_apply_requires_valid_release_and_compatibility_stamps() {
        for (version, epoch) in [
            (None, Some("1")),
            (Some("v1.1.0"), Some("1")),
            (Some("1.1.0"), None),
            (Some("1.1.0"), Some("0")),
            (Some("1.1.0"), Some("01")),
            (Some("1.1.0"), Some("+1")),
            (Some("1.1.0"), Some("4294967296")),
        ] {
            assert!(standalone_epoch(version, epoch).is_err());
        }
        assert_eq!(standalone_epoch(Some("1.1.0"), Some("1")).unwrap(), 1);
    }

    #[test]
    fn no_standalone_admission_if_old_manifest_lookup_or_epochs_fail() {
        use serde_json::json;

        assert!(verified_standalone_base(Err(anyhow::anyhow!("HTTP 404")), 1, 1).is_err());
        assert!(
            verified_standalone_base(
                Err(anyhow::anyhow!("manifest signature verification failed")),
                1,
                1
            )
            .is_err()
        );
        // A metadata-only fixture for the result of the separate signature
        // check: this test neither creates a signing key nor accepts unsigned bytes.
        let receipt = |epoch| {
            Ok(serde_json::from_value(json!({
                "schema": 1, "version": "1.1.0", "git_sha": "a".repeat(40),
                "data_compat": epoch, "binaries": [],
                "images": {"proxy": "fixture", "worker": "fixture"},
            }))
            .unwrap())
        };
        assert!(verified_standalone_base(receipt(2), 1, 1).is_err());
        assert!(verified_standalone_base(receipt(1), 1, 2).is_err());
        assert!(verified_standalone_base(receipt(1), 1, 1).is_ok());
    }
}
