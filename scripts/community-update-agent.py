"""Host-side enrollment and single-project release polling. Loaded by the signed CLI."""

import argparse
import fcntl
import hashlib
import json
import os
import re
import secrets
import shlex
import shutil
import socket
import subprocess
import sys
import time
import urllib.request
from pathlib import Path
from urllib.error import URLError
from urllib.parse import urlsplit

import community_compose as compose


def read_json(path):
    return compose.strict_json(compose.private_read(path, path.name, secret=True))


def save(path, obj):
    compose.write_atom(path, json.dumps(obj).encode())


def private_directory(path):
    path.mkdir(mode=0o700, exist_ok=True)
    compose.owner_directory(
        compose.absolute(str(path), "agent directory"), "agent directory"
    )
    compose.need(path.stat().st_mode & 0o077 == 0, "agent directory must be private")


def service_arg(value):
    value = str(value)
    compose.need(not any(ord(c) < 32 for c in value), "invalid systemd argument")
    return (
        '"'
        + value.replace("\\", "\\\\")
        .replace('"', '\\"')
        .replace("%", "%%")
        .replace("$", "$$")
        + '"'
    )


def manager():
    systemctl = shutil.which("systemctl")
    if systemctl:
        scope = (
            []
            if os.geteuid() == 0 and Path("/run/systemd/system").is_dir()
            else ["--user"]
        )
        ctl = [systemctl, *scope]
        try:
            if (
                subprocess.run(
                    [*ctl, "show-environment"],
                    capture_output=True,
                    timeout=10,
                    check=False,
                ).returncode
                == 0
            ):
                return ctl
        except subprocess.TimeoutExpired:
            pass
    compose.need(
        shutil.which("crontab") and shutil.which("flock"),
        "enable systemd on this Docker host (in WSL2, enable systemd in the Linux distribution), or start cron",
    )
    return None


def start_service(binary, directory):
    name = (
        "kaponir-update-"
        + hashlib.sha256(os.fsencode(directory)).hexdigest()[:12]
        + ".service"
    )
    args = [str(binary), "update-agent", "run", "--directory", str(directory)]
    ctl = manager()
    if ctl is None:
        # The same non-blocking lock covers immediate startup and the cron watchdog.
        command = [
            shutil.which("flock"),
            "-n",
            "-E",
            "0",
            str(directory / "watchdog.lock"),
            *args,
        ]
        log = directory / "service.log"
        cron = shutil.which("crontab")
        job = shlex.join(command) + " >>" + shlex.quote(str(log)) + " 2>&1"
        compose.need(not any(ord(c) < 32 for c in job), "invalid service path")
        marker = " # " + name
        line = "* * * * * " + job.replace("%", r"\%") + marker
        lock_dir = Path.home() / ".local/share/kaponir-services"
        lock_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
        private_directory(lock_dir)
        with (lock_dir / "cron.lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            existing = subprocess.run(
                [cron, "-l"],
                env=dict(os.environ, LC_ALL="C"),
                capture_output=True,
                text=True,
                check=False,
            )
            compose.need(
                existing.returncode == 0
                or (
                    existing.returncode == 1
                    and "no crontab for" in existing.stderr.lower()
                ),
                "cannot read the user's crontab",
            )
            entries = existing.stdout.splitlines()
            if [entry for entry in entries if entry.endswith(marker)] != [line]:
                updated = [entry for entry in entries if not entry.endswith(marker)] + [
                    line
                ]
                subprocess.run(
                    [cron, "-"], input="\n".join(updated) + "\n", text=True, check=True
                )
        with log.open("ab") as output:
            subprocess.Popen(
                command,
                stdin=subprocess.DEVNULL,
                stdout=output,
                stderr=output,
                start_new_session=True,
                close_fds=True,
            )
        return
    user = "--user" in ctl
    if user:
        loginctl = shutil.which("loginctl")
        linger = False
        if loginctl:
            try:
                linger = (
                    subprocess.run(
                        [
                            loginctl,
                            "--no-ask-password",
                            "enable-linger",
                            str(os.geteuid()),
                        ],
                        capture_output=True,
                        timeout=15,
                        check=False,
                    ).returncode
                    == 0
                )
            except subprocess.TimeoutExpired:
                pass
        if not linger:
            print(
                "This host starts user services at login. For updates before login, enable systemd linger for this account.",
                file=sys.stderr,
            )
    unit_dir = (
        Path.home() / ".config/systemd/user" if user else Path("/etc/systemd/system")
    )
    unit_dir.mkdir(parents=True, exist_ok=True)
    command = " ".join(service_arg(x) for x in args)
    unit = (
        "[Unit]\nDescription=Kaponir Community Compose updates\n[Service]\n"
        f"ExecStart={command}\nRestart=on-failure\nRestartSec=10\nUMask=0077\n"
        "[Install]\nWantedBy="
        + ("default.target" if user else "multi-user.target")
        + "\n"
    )
    compose.write_atom(unit_dir / name, unit.encode())
    subprocess.run([*ctl, "daemon-reload"], check=True)
    subprocess.run([*ctl, "enable", "--now", name], check=True)
    print("Connected host update service", name)


def local_proxy(docker, enrollment):
    ids = compose.ids(
        docker.compose(
            "ps", "--quiet", "--no-trunc", "kaponir", purpose="Find running proxy"
        )
    )
    compose.need(len(ids) == 1, "expected one running proxy")
    cid = next(iter(ids))
    row = compose.inspect_one(docker, ("container", "inspect"), cid)
    labels = row["Config"]["Labels"]
    compose.need(
        labels.get("com.docker.compose.project") == enrollment["project"]
        and labels.get("com.docker.compose.service") == "kaponir"
        and compose.registered_project(labels, enrollment),
        "unexpected running Compose proxy",
    )
    ref = compose.image("kaponir", row["Config"]["Image"])
    version, _, _, image_id = compose.metadata(docker, "kaponir", ref)
    compose.need(image_id == row["Image"], "running proxy image differs from pin")
    if getattr(docker, "compose_launcher", False):
        return cid, version, docker.poll_url(row)
    bindings = row["NetworkSettings"]["Ports"].get("8787/tcp") or []
    local = next((b for b in bindings if b.get("HostIp") in ("127.0.0.1", "::1")), None)
    compose.need(
        local is not None and 0 < int(local["HostPort"]) <= 65535,
        "publish the proxy port on loopback",
    )
    host = "127.0.0.1" if local["HostIp"] == "127.0.0.1" else "[::1]"
    return (
        cid,
        version,
        f"http://{host}:{int(local['HostPort'])}/api/v1/update-agent/poll",
    )


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


def poll(url, token, version, report):
    request = urllib.request.Request(
        url,
        json.dumps({"installed": version, "report": report}).encode(),
        headers={
            "Authorization": "Bearer " + token,
            "Content-Type": "application/json",
        },
    )
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect())
    with opener.open(request, timeout=5) as response:
        payload = response.read(8193)
        compose.need(
            response.status == 200 and len(payload) <= 8192, "invalid agent response"
        )
        return compose.strict_json(payload)["job"]


def ui_port(requested):
    for port in [requested] if requested is not None else [8787, 18787, 0]:
        compose.need(0 <= port <= 65535, "invalid UI port")
        with socket.socket() as probe:
            try:
                probe.bind(("127.0.0.1", port))
            except OSError:
                continue
            return probe.getsockname()[1]
    raise compose.Refusal("the requested UI port is already in use")


def connected(origin, token):
    url = origin + "/api/v1/ui/updates"
    request = urllib.request.Request(url, headers={"Authorization": "Bearer " + token})
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect())
    deadline = time.monotonic() + 60
    while time.monotonic() < deadline:
        try:
            with opener.open(request, timeout=3) as response:
                if json.loads(response.read(64 * 1024)).get("agent_connected") is True:
                    return
        except (OSError, ValueError):
            pass
        time.sleep(1)
    raise compose.Refusal(
        "the web console is running but its host update agent has not connected; rerun the installer"
    )


def install(binary, args):
    directory = Path(args.directory).absolute()
    private_directory(directory)
    manager()
    docker_bin = args.docker_bin or shutil.which("docker")
    compose.need(docker_bin, "Docker with the Compose v2 plugin is required")
    docker_bin = str(Path(docker_bin).resolve(strict=True))
    if args.existing_compose:
        return connect_existing(binary, args.existing_compose, docker_bin, args.version)
    config = directory / "compose.yaml"
    env = directory / ".env"
    project = (
        "kaponir-community-" + hashlib.sha256(os.fsencode(directory)).hexdigest()[:10]
    )
    e = {
        "directory": str(directory),
        "compose_file": str(config),
        "env_file": str(env),
        "project": project,
    }
    docker = compose.Docker(e, docker_bin)
    docker.cli("compose", "version", purpose="Check Docker Compose v2")
    docker.cli(
        "info",
        "--format",
        "{{.ServerVersion}}",
        purpose="Connect to the local Docker engine",
    )
    receipt = directory / "compose-installation.json"
    agent = directory / ".kaponir-update-agent"
    with (directory / ".compose-install.lock").open("a") as setup_lock:
        fcntl.flock(setup_lock, fcntl.LOCK_EX)
        if receipt.exists():
            state = read_json(receipt)
            compose.need(
                args.port in (None, state["port"]),
                "this installation already has a different UI port",
            )
        else:
            compose.need(
                not any(p.exists() for p in (config, env, agent))
                and not docker.project_inventory().strip()
                and not docker.cli(
                    "volume",
                    "ls",
                    "-q",
                    "--filter",
                    "label=com.docker.compose.project=" + project,
                    purpose="Check for an existing data volume",
                ).strip(),
                "another project or its data already exists here; choose a fresh --directory",
            )
            state = {
                "port": ui_port(args.port),
                "version": args.version,
                "complete": False,
            }
            save(receipt, state)
        port = state["port"]
        if state["complete"]:
            # Use exactly the same transaction lock as a web-triggered Compose activation.
            enrollment = agent / "project.json"
            tx = compose.safe_state_dir(enrollment)
            with (tx / "lock").open("a") as lock:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                compose.need(
                    not (tx / "pending.json").exists(),
                    "resolve the pending update before restarting this project",
                )
                live = compose.load_enrollment(str(enrollment))
                compose.need(
                    all(live[k] == v for k, v in e.items()),
                    "registered project location changed",
                )
                docker._run(
                    docker.compose_base
                    + ["up", "-d", "--wait", "--no-recreate", "kaponir", "worker"],
                    "Start the registered Community services",
                    timeout=600,
                )
            start_service(binary, agent)
        else:
            manifest = compose.strict_json(
                subprocess.check_output(
                    [
                        binary,
                        "update",
                        "--target-version",
                        state["version"],
                        "--show-manifest",
                    ]
                )
            )
            descriptor = args.template.replace("__PROJECT__", project).replace(
                "__PORT__", str(port)
            )
            descriptor = descriptor.replace(
                "__PROXY__", compose.image("kaponir", manifest["images"]["proxy"])
            )
            descriptor = descriptor.replace(
                "__WORKER__", compose.image("worker", manifest["images"]["worker"])
            ).encode()
            if config.exists():
                compose.need(
                    compose.private_read(config, "Compose file") == descriptor,
                    "installation descriptor changed",
                )
            else:
                compose.write_atom(config, descriptor)
            if not env.exists():
                tokens = "".join(
                    f"{key}={secrets.token_hex(32)}\n"
                    for key in ("KAPONIR_API_TOKEN", "KAPONIR_WORKER_TOKEN")
                )
                compose.write_atom(env, tokens.encode())
            (directory / "documents").mkdir(mode=0o700, exist_ok=True)
            print("Starting the signed proxy and worker…", flush=True)
            docker._run(
                docker.compose_base + ["up", "-d", "--wait", "kaponir", "worker"],
                "Start the signed Community images",
                timeout=1800,
            )
            enroll(
                binary,
                argparse.Namespace(
                    compose_file=config,
                    env_file=env,
                    project_name=project,
                    docker_bin=docker_bin,
                    foreground=False,
                ),
            )
            state["complete"] = True
            save(receipt, state)
        fields = dict(
            line.split("=", 1)
            for line in compose.private_read(env, "env file", secret=True)
            .decode()
            .splitlines()
            if line and not line.startswith("#") and "=" in line
        )
        token = fields["KAPONIR_API_TOKEN"]
        connected(f"http://127.0.0.1:{port}", token)
    print(f"Kaponir Community   http://127.0.0.1:{port}/ui/")
    if sys.stdout.isatty():
        print(f"Login token   {token}")
    else:
        print(f"Login token   KAPONIR_API_TOKEN in {env}")


def connect_existing(binary, descriptor, docker_bin, baseline):
    config = compose.absolute(os.path.abspath(descriptor), "Compose descriptor")
    wd = config.parent
    docker = compose.Docker(
        {
            "directory": str(wd),
            "compose_file": str(config),
            "env_file": str(wd / ".env"),
            "project": "kaponir",
        },
        docker_bin,
    )
    found = compose.ids(
        docker.cli(
            "ps",
            "--quiet",
            "--no-trunc",
            "--filter",
            "label=com.docker.compose.service=kaponir",
            "--filter",
            "label=com.docker.compose.project.working_dir=" + str(wd),
            purpose="Identify the existing local proxy",
        )
    )
    compose.need(
        len(found) == 1,
        "expected one running Community proxy in the current project directory",
    )
    row = compose.inspect_one(docker, ("container", "inspect"), next(iter(found)))
    project = row["Config"]["Labels"]["com.docker.compose.project"]
    token = dict(v.split("=", 1) for v in row["Config"]["Env"] if "=" in v).get(
        "KAPONIR_API_TOKEN"
    )
    compose.need(token, "the existing proxy must have an admin API token")
    options = argparse.Namespace(
        compose_file=config,
        env_file=wd / ".env",
        project_name=project,
        docker_bin=docker_bin,
        foreground=False,
    )
    origin = enroll(binary, options, baseline)
    connected(origin, token)
    print(f"Kaponir Community   {origin}/ui/   (use your existing login token)")


def verified_project(binary, args):
    project_file = compose.absolute(os.path.abspath(args.compose_file), "compose file")
    wd = project_file.parent
    env_file = compose.absolute(
        os.path.abspath(args.env_file or wd / ".env"), "env file"
    )
    compose.need(env_file.parent == wd, "env file must be inside the project")
    e = {
        "schema": 1,
        "directory": str(wd),
        "compose_file": str(project_file),
        "env_file": str(env_file),
        "compose_sha256": hashlib.sha256(
            compose.private_read(project_file, "compose file")
        ).hexdigest(),
        "env_sha256": hashlib.sha256(
            compose.private_read(env_file, "env file", True)
        ).hexdigest(),
        "project": args.project_name or "kaponir",
    }
    compose.owner_directory(wd, "project")
    d = compose.Docker(e, args.docker_bin)
    discover = [
        "compose",
        "--project-directory",
        str(wd),
        "--env-file",
        str(env_file),
        "-f",
        str(project_file),
    ]
    if args.project_name:
        discover += ["--project-name", args.project_name]
    model = compose.strict_json(
        d.cli(*discover, "config", "--format", "json", purpose="Discover project")
    )
    e["project"] = model["name"]
    compose.need(
        compose.PROJECT.fullmatch(e["project"]), "invalid discovered project name"
    )
    e["worker_enabled"] = "worker" in model["services"]
    data = compose.mount_for(model["services"]["kaponir"])
    e["data_volume"] = model["volumes"][data]["name"]
    d = compose.Docker(e, args.docker_bin)
    cid, version, poll_url = local_proxy(d, e)
    manifest = compose.strict_json(
        subprocess.check_output(
            [binary, "update", "--target-version", version, "--show-manifest"]
        )
    )
    targets = {"kaponir": manifest["images"]["proxy"]}
    if e["worker_enabled"]:
        targets["worker"] = manifest["images"]["worker"]
    pre = compose.preflight(d, e, targets)
    compose.need(
        pre["current_images"] == targets, "installed images differ from signed manifest"
    )
    for role, ref in targets.items():
        observed = compose.metadata(d, role, ref)
        compose.need(
            observed[:3] == (version, manifest["data_compat"], manifest["git_sha"]),
            "installed image metadata differs from signed release",
        )
    compose.stage(d, e, version, targets)
    directory = wd / ".kaponir-update-agent"
    private_directory(directory)
    path = directory / "project.json"
    if path.exists():
        compose.need(
            not (compose.safe_state_dir(path) / "pending.json").exists(),
            "resolve interrupted update before enrollment",
        )
        compose.need(
            read_json(path) == e, "existing enrollment differs from running project"
        )
    save(path, e)
    return d, path, cid, version, poll_url, e


def enroll(binary, args, baseline=None):
    d, path, cid, version, poll_url, e = verified_project(binary, args)
    directory = path.parent
    config = directory / "agent.json"
    # A pre-updater signed project moves to the baseline once through the usual
    # snapshot/rollback transaction. An already paired project updates from its UI.
    if (
        baseline
        and not config.exists()
        and tuple(map(int, version.split("."))) < tuple(map(int, baseline.split(".")))
    ):
        print(
            f"Updating the existing signed project from v{version} to v{baseline}…",
            flush=True,
        )
        outcome = apply(binary, path, e, args.docker_bin, baseline, version)
        compose.need(
            outcome == "installed", f"could not update the existing project ({outcome})"
        )
        d, path, cid, version, poll_url, e = verified_project(binary, args)
        compose.need(
            version == baseline, "existing project did not reach the requested release"
        )
    settings = (
        read_json(config) if config.exists() else {"token": secrets.token_hex(32)}
    )
    settings["docker_bin"] = str(args.docker_bin)
    save(config, settings)
    d._run(
        ["exec", "-i", cid, "/usr/local/bin/kaponir", "update-agent", "pair"],
        "Pair update agent with enrolled proxy",
        payload=settings["token"].encode(),
    )
    if args.foreground:
        run(binary, directory)
    else:
        start_service(binary, directory)
    return "http://" + urlsplit(poll_url).netloc


def validate_job(job, current):
    compose.need(
        isinstance(job, dict)
        and isinstance(job.get("id"), str)
        and re.fullmatch("[a-f0-9]{32}", job["id"])
        and isinstance(job.get("version"), str)
        and len(job["version"]) <= 40
        and compose.VERSION.fullmatch(job["version"])
        and job.get("previous") == current,
        "invalid update request",
    )


def apply(binary, path, e, docker_bin, version, current):
    args = [
        binary,
        "update",
        "--apply",
        "--target-version",
        version,
        "--compose-enrollment",
        path,
        "--compose-current-version",
        current,
        "--compose-docker-bin",
        docker_bin,
    ]
    if e["worker_enabled"]:
        args.append("--with-worker")
    result = subprocess.run(args, capture_output=True, check=False)
    if result.returncode == 0:
        return "installed"
    if (compose.safe_state_dir(path) / "pending.json").exists():
        return "recovery_required"
    try:
        if json.loads(result.stdout) == {"status": "rolled_back"}:
            return "rolled_back"
    except (UnicodeDecodeError, ValueError):
        pass
    return "failed"


def run(binary, directory, *, open_project=None, apply_update=apply, heartbeat=None):
    directory = compose.absolute(os.path.abspath(directory), "agent directory")
    private_directory(directory)
    path, receipt = directory / "project.json", directory / "request.json"
    lock = os.open(
        directory / "service.lock", os.O_WRONLY | os.O_CREAT | os.O_NOFOLLOW, 0o600
    )
    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    settings = read_json(directory / "agent.json")
    last_error = None
    while True:
        try:
            e = compose.load_enrollment(str(path))
            if open_project:
                e, d = open_project(e)
            else:
                d = compose.Docker(e, settings["docker_bin"])
            _, current, url = local_proxy(d, e)
            previous = read_json(receipt) if receipt.exists() else None
            report = None
            if previous:
                outcome = previous["outcome"]
                if outcome is None:
                    # An interrupted host operation is never repeated implicitly.
                    pending = (compose.safe_state_dir(path) / "pending.json").exists()
                    outcome = (
                        "installed"
                        if current == previous["version"] and not pending
                        else "recovery_required"
                    )
                report = {"id": previous["id"], "outcome": outcome}
            job = poll(url, settings["token"], current, report)
            if heartbeat:
                heartbeat()
            if previous:
                receipt.unlink()
            if job:
                validate_job(job, current)
                request = {"id": job["id"], "version": job["version"], "outcome": None}
                save(receipt, request)
                request["outcome"] = apply_update(
                    binary, path, e, settings["docker_bin"], job["version"], current
                )
                save(receipt, request)
                print(
                    f"Community update {job['version']}: {request['outcome']}",
                    flush=True,
                )
                last_error = None
                continue
            last_error = None
        except (
            OSError,
            URLError,
            ValueError,
            KeyError,
            subprocess.SubprocessError,
            compose.Refusal,
        ) as error:
            message = (
                str(error)
                if isinstance(error, compose.Refusal)
                else type(error).__name__
            )
            if message != last_error:
                print(
                    f"Community update agent will retry: {message}",
                    file=sys.stderr,
                    flush=True,
                )
                last_error = message
        time.sleep(5)


def main():
    binary = sys.argv.pop(1)
    p = argparse.ArgumentParser()
    sub = p.add_subparsers(dest="action", required=True)
    setup = sub.add_parser("install")
    setup.add_argument("directory")
    setup.add_argument("--version", required=True)
    setup.add_argument("--template", required=True)
    setup.add_argument("--existing-compose")
    setup.add_argument("--port", type=int)
    setup.add_argument("--docker-bin")
    connect = sub.add_parser("enroll")
    connect.add_argument("compose_file")
    connect.add_argument("--docker-bin", required=True)
    connect.add_argument("--project-name")
    connect.add_argument("--env-file")
    connect.add_argument("--foreground", action="store_true")
    sub.add_parser("run").add_argument("directory")
    args = p.parse_args()
    if args.action == "install":
        install(binary, args)
    elif args.action == "enroll":
        enroll(binary, args)
    else:
        run(binary, args.directory)


if __name__ == "__main__":
    try:
        main()
    except (
        OSError,
        ValueError,
        KeyError,
        subprocess.SubprocessError,
        compose.Refusal,
    ) as error:
        sys.exit(f"Community update agent: {error}")
