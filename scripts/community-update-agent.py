"""Host-side enrollment and single-project release polling. Loaded by the signed CLI."""

import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import subprocess
import sys
import time
import urllib.request
from urllib.error import URLError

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


def start_service(binary, directory):
    unit_dir = Path.home() / ".config/systemd/user"
    unit_dir.mkdir(parents=True, exist_ok=True)
    name = (
        "kaponir-update-"
        + hashlib.sha256(os.fsencode(directory)).hexdigest()[:12]
        + ".service"
    )
    command = " ".join(
        service_arg(x)
        for x in (binary, "update-agent", "run", "--directory", directory)
    )
    unit = (
        "[Unit]\nDescription=Kaponir Community Compose updates\n[Service]\n"
        f"ExecStart={command}\nRestart=on-failure\nRestartSec=10\nUMask=0077\n"
        "[Install]\nWantedBy=default.target\n"
    )
    compose.write_atom(unit_dir / name, unit.encode())
    subprocess.run(["systemctl", "--user", "daemon-reload"], check=True)
    subprocess.run(["systemctl", "--user", "enable", "--now", name], check=True)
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
        and labels.get("com.docker.compose.project.working_dir")
        == enrollment["directory"]
        and compose.registered_descriptor(
            labels.get("com.docker.compose.project.config_files"), enrollment
        ),
        "unexpected running Compose proxy",
    )
    ref = compose.image("kaponir", row["Config"]["Image"])
    version, _, _, image_id = compose.metadata(docker, "kaponir", ref)
    compose.need(image_id == row["Image"], "running proxy image differs from pin")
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


def enroll(binary, args):
    project_file = compose.absolute(os.path.abspath(args.compose_file), "compose file")
    wd = project_file.parent
    env_file = compose.absolute(
        os.path.abspath(args.env_file or wd / ".env"), "env file"
    )
    compose.need(env_file.parent == wd, "env file must be inside the project")
    e = dict(
        schema=1,
        directory=str(wd),
        compose_file=str(project_file),
        env_file=str(env_file),
        compose_sha256=hashlib.sha256(
            compose.private_read(project_file, "compose file")
        ).hexdigest(),
        env_sha256=hashlib.sha256(
            compose.private_read(env_file, "env file", True)
        ).hexdigest(),
        project=args.project_name or "kaponir",
    )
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
    cid, version, _ = local_proxy(d, e)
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
    config = directory / "agent.json"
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
    result = subprocess.run(args, capture_output=True)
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


def run(binary, directory):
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
            if previous:
                receipt.unlink()
            if job:
                validate_job(job, current)
                request = {"id": job["id"], "version": job["version"], "outcome": None}
                save(receipt, request)
                request["outcome"] = apply(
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
    connect = sub.add_parser("enroll")
    connect.add_argument("compose_file")
    connect.add_argument("--docker-bin", required=True)
    connect.add_argument("--project-name")
    connect.add_argument("--env-file")
    connect.add_argument("--foreground", action="store_true")
    sub.add_parser("run").add_argument("directory")
    args = p.parse_args()
    if args.action == "enroll":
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
