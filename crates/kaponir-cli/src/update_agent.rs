use anyhow::{Result, ensure};
use clap::Subcommand;
use kaponir_cli::Home;
use std::{io::Read, path::PathBuf, process::Command};

#[derive(Subcommand)]
pub enum Action {
    /// Register an existing signed Compose deployment and start its host service.
    Enroll {
        #[arg(long, default_value = "compose.yaml")]
        compose_file: PathBuf,
        #[arg(long)]
        project_name: Option<String>,
        #[arg(long)]
        env_file: Option<PathBuf>,
        #[arg(long, default_value = "/usr/bin/docker")]
        docker_bin: PathBuf,
        /// Run the agent in this terminal instead of installing a systemd user service.
        #[arg(long)]
        foreground: bool,
    },
    /// Run a previously enrolled host service.
    Run {
        #[arg(long)]
        directory: PathBuf,
    },
    #[command(hide = true)]
    Pair,
}

pub fn run(home: &Home, action: Action) -> Result<()> {
    if matches!(action, Action::Pair) {
        ensure!(
            crate::update::inside_container(),
            "pairing must run inside the enrolled proxy"
        );
        let mut token = String::new();
        std::io::stdin().take(65).read_to_string(&mut token)?;
        ensure!(
            token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid pairing credential"
        );
        return crate::update_service::save(
            &home.dir.join(crate::update_service::AGENT_KEY),
            &blake3::hash(token.as_bytes()).to_hex().to_string(),
        );
    }
    ensure!(
        cfg!(target_os = "linux") && !crate::update::inside_container(),
        "run the Compose agent on the Linux host"
    );
    let mut cmd = Command::new("/usr/bin/python3");
    cmd.args(["-I","-c",concat!(
        "import types, sys\nhelper=types.ModuleType('community_compose')\nsys.modules[helper.__name__]=helper\nexec(sys.argv.pop(1),helper.__dict__)\n",
        include_str!("../../../scripts/community-update-agent.py"))])
        .arg(include_str!("../../../scripts/community-compose-update.py"))
        .arg(std::env::current_exe()?);
    match action {
        Action::Enroll {
            compose_file,
            project_name,
            env_file,
            docker_bin,
            foreground,
        } => {
            cmd.arg("enroll")
                .arg(compose_file)
                .arg("--docker-bin")
                .arg(docker_bin);
            if let Some(value) = project_name {
                cmd.arg("--project-name").arg(value);
            }
            if let Some(path) = env_file {
                cmd.arg("--env-file").arg(path);
            }
            if foreground {
                cmd.arg("--foreground");
            }
        }
        Action::Run { directory } => {
            cmd.arg("run").arg(directory);
        }
        Action::Pair => unreachable!(),
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(cmd.exec().into())
    }
    #[cfg(not(unix))]
    {
        ensure!(cmd.status()?.success(), "update agent failed");
        Ok(())
    }
}
