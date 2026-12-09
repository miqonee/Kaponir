"""Pair and update the two official services in our own Docker Compose project."""

import contextlib
import fcntl
import hashlib
import ipaddress
import os
from pathlib import Path
import re
import secrets
import socket
import stat
import subprocess
import sys
import time

import community_compose as compose
import host_agent as host

ROOT = Path("/state/project")
DIRECTORY = ROOT / ".kaponir-update-agent"
ENROLLMENT = DIRECTORY / "project.json"
PINS = Path("/pins/.env")
TEMPLATE = Path("/opt/kaponir/application.yaml")
BINARY = "/usr/local/bin/kaponir"
ROLES = {"kaponir": "PROXY", "worker": "WORKER"}
PIN_EXPR = re.compile(rb"\$\{KAPONIR_PIN_(PROXY|WORKER):-([^}]+)\}")
LABEL = "com.docker.compose."
VOLUME_ROLES = {"kaponir-data": "/data", "kaponir-models": "/models"}
need = compose.need


def pins_bytes(refs):
    return "".join(
        f"KAPONIR_PIN_{name}={compose.image(role, refs[role])}\n"
        for role, name in ROLES.items()
    ).encode("ascii")


def read_pins():
    try:
        fd = os.open(PINS, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    except FileNotFoundError:
        return None
    with os.fdopen(fd, "rb") as stream:
        need(stat.S_ISREG(os.fstat(fd).st_mode), "invalid Compose pins file")
        data = stream.read(513)
    need(len(data) <= 512, "unexpected Compose pins file")
    return data


def baseline_refs():
    defaults = {name.decode(): ref.decode() for name, ref in PIN_EXPR.findall(TEMPLATE.read_bytes())}
    return {role: compose.image(role, defaults[key]) for role, key in ROLES.items()}


def discover_volume_keys(d, project):
    """Recognize only the canonical logical key or its exact project prefix."""
    need(compose.PROJECT.fullmatch(project), "invalid project name")
    keys = {}
    for logical in VOLUME_ROLES:
        name = project + "_" + logical
        row = compose.inspect_one(d, ("volume", "inspect"), name)
        labels = row.get("Labels") or {}
        key = labels.get(LABEL + "volume")
        need(row.get("Name") == name, f"{logical}: physical volume name differs")
        need(row.get("Driver") == "local" and not row.get("Options"),
             f"{logical}: automatic backup requires a local volume without driver options")
        need(labels.get(LABEL + "project") == project,
             f"{logical}: volume belongs to a different Compose project")
        need(key in (logical, name), f"{logical}: unsupported Compose volume key")
        keys[logical] = key
    return keys


def descriptor(template, refs, volume_keys=None, project=None):
    if volume_keys is not None:
        need(isinstance(project, str) and compose.PROJECT.fullmatch(project)
             and set(volume_keys) == set(VOLUME_ROLES), "invalid volume mapping")
        for logical, target in VOLUME_ROLES.items():
            name = project + "_" + logical
            key = volume_keys[logical]
            need(key in (logical, name), "unexpected volume key")
            if key == logical:
                continue
            # Reuse the precise Compose key already on the existing volume.
            # An explicit name prevents Compose from adding the prefix twice.
            mount = (logical + ":" + target).encode("ascii")
            declaration = ("\n  " + logical + ":").encode("ascii")
            need(template.count(mount) == (2 if target == "/data" else 1)
                 and template.count(declaration) == 1, "invalid embedded volume declaration")
            template = template.replace(mount, (key + ":" + target).encode("ascii"))
            template = template.replace(declaration,
                ("\n  " + key + ":\n    name: " + name).encode("ascii"), 1)
    for role, key in ROLES.items():
        expr = [m for m in PIN_EXPR.finditer(template) if m[1].decode() == key]
        need(len(expr) == 1, "invalid embedded service definition")
        template = template.replace(expr[0][0], compose.image(role, refs[role]).encode())
    # The public model is portable; the private renderer uses the host-side
    # source observed by open_project(), not a path inside the controller.
    mount = b"        source: ./documents\n        target: /inputs\n"
    need(template.count(mount) == 1, "invalid embedded input mount definition")
    return template.replace(mount,
        b"        source: ${KAPONIR_INPUT_DIR:?Missing verified input source}\n"
        b"        target: /inputs\n", 1)


def verify_checkout_pins(refs, registered):
    # An external redeploy can ignore the pins file or replace the checkout.
    # Never silently re-enroll a different release after losing that state.
    current = read_pins()
    if current is None:
        need(refs == baseline_refs() and (registered is None or refs == registered),
             "checkout pins missing or deployment changed; reconcile versions before pairing")
    else:
        need(current == pins_bytes(refs),
             "running images differ from checkout pins; reconcile versions before pairing")


def release(version):
    need(len(version) <= 40 and compose.VERSION.fullmatch(version), "invalid release version")
    result = subprocess.run([BINARY, "update", "--target-version", version, "--show-manifest"],
                            capture_output=True, timeout=120, check=False)
    need(result.returncode == 0, f"could not verify GitHub release v{version}")
    manifest = compose.strict_json(result.stdout)
    need(manifest["version"] == version, "signed release version mismatch")
    refs = {role: compose.image(role, manifest["images"][name.lower()])
            for role, name in ROLES.items()}
    return version, manifest["data_compat"], manifest["git_sha"], refs


class Enrollment(dict):
    """Local Docker observations, kept outside the persistent enrollment format."""


class ManagedDocker(compose.Docker):
    compose_launcher = True

    def __init__(self, enrollment, controller):
        super().__init__(enrollment)
        self.controller = controller
        self.published = None
        self.env.update({k: os.environ[k] for k in (
            "KAPONIR_API_TOKEN", "KAPONIR_WORKER_TOKEN", "KAPONIR_PORT", "KAPONIR_PUBLIC_URL", "KAPONIR_DATASET_ENABLED",
            "KAPONIR_WORKER_CPUS", "KAPONIR_WORKER_MEMORY") if k in os.environ})
        for name in ("no_proxy", "NO_PROXY"):
            self.env[name] = os.environ.get("KAPONIR_PARENT_" + name, "")
        self.env["KAPONIR_INPUT_DIR"] = enrollment.input_source

    def project_inventory(self):
        inventory = compose.ids(super().project_inventory())
        need(self.controller["Id"] in inventory, "update agent no longer belongs to this project")
        inventory.remove(self.controller["Id"])
        return "\n".join(sorted(inventory)).encode()

    def verify_topology(self, role, row):
        # A frozen Compose plan must not silently drop externally attached
        # networks or reverse-proxy/router labels. Never adopt arbitrary labels.
        name = self.e["project"] + "_default"
        networks = row.get("NetworkSettings", {}).get("Networks") or {}
        own_networks = self.controller.get("NetworkSettings", {}).get("Networks") or {}
        need(set(networks) == {name} and set(own_networks) == {name},
             f"{role}: deployment uses a different network topology; use external lifecycle management")
        own_id = own_networks[name].get("NetworkID")
        need(own_id and networks[name].get("NetworkID") == own_id,
             f"{role}: application and controller network IDs differ")
        ref = compose.image(role, row["Config"]["Image"])
        image_row = compose.inspect_one(self, ("image", "inspect"), ref)
        need(image_row.get("Id") == row.get("Image"), f"{role}: running image identity differs")
        def app_labels(labels):
            return {k: v for k, v in (labels or {}).items() if not k.startswith(LABEL)}
        need(app_labels(row["Config"].get("Labels")) ==
             app_labels(image_row.get("Config", {}).get("Labels")),
             f"{role}: externally supplied runtime labels; use external lifecycle management")

    def verify_outer(self, role, service, row):
        # Compose releases hash different serializations of the same service.
        # Check the Engine settings directly when the outer client's hash differs.
        cfg = row["Config"]
        engine = row["HostConfig"]
        ports = {f"{p['target']}/{p['protocol']}": [
            {"HostIp": p["host_ip"], "HostPort": p["published"]}] for p in service.get("ports", [])}
        network = self.e["project"] + "_default"
        need(cfg.get("Entrypoint") == service["entrypoint"] and cfg.get("Cmd") == service["command"]
             and cfg["Image"] == service["image"] and not cfg.get("User")
             and not cfg.get("Healthcheck") and not cfg.get("WorkingDir")
             and not cfg.get("Tty") and not cfg.get("OpenStdin")
             and set(row["NetworkSettings"]["Networks"]) == {network}
             and engine["NetworkMode"] == network and (engine.get("PortBindings") or {}) == ports
             and engine["RestartPolicy"]["Name"] == service["restart"]
             and engine["Memory"] == int(service["mem_limit"])
             and engine["NanoCpus"] == round(float(service.get("cpus", 0)) * 1e9)
             and engine.get("IpcMode") in ("", "private")
             and not any(engine.get(k) for k in ("Privileged", "CapAdd", "CapDrop", "Devices",
                 "DeviceRequests", "SecurityOpt", "VolumesFrom", "PidMode", "UTSMode",
                 "ExtraHosts", "Tmpfs", "ReadonlyRootfs", "Sysctls", "PublishAllPorts")),
             f"{role}: runtime differs from the shipped Compose service")

    def poll_url(self, row):
        name = self.e["project"] + "_default"
        network = row["NetworkSettings"]["Networks"][name]
        own = self.controller["NetworkSettings"]["Networks"][name]["NetworkID"]
        need(own and network["NetworkID"] == own, "proxy uses a different Docker network")
        ip = ipaddress.ip_address(network["IPAddress"] or network["GlobalIPv6Address"])
        addr = f"[{ip}]" if ip.version == 6 else str(ip)
        return f"http://{addr}:8787/api/v1/update-agent/poll"

    @contextlib.contextmanager
    def pin_transaction(self, old, new):
        fd = os.open(PINS.parent, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX)
            self.before = read_pins()
            initial = pins_bytes(baseline_refs())
            current = initial if self.before is None else self.before
            need(current in (pins_bytes(old), pins_bytes(new)), "checkout pins changed independently")
            yield
        finally:
            os.close(fd)

    def publish_pins(self, refs):
        need(read_pins() == self.before, "checkout pins changed during update")
        self.published = pins_bytes(refs)
        compose.write_atom(PINS, self.published, 0o644)

    def restore_pins(self):
        if self.published is None or read_pins() == self.before:
            return
        need(read_pins() == self.published, "checkout pins changed during rollback")
        if self.before is None:
            PINS.unlink()
            compose.sync_dir(PINS.parent)
        else:
            compose.write_atom(PINS, self.before, 0o644)


def identity():
    hostname = socket.gethostname()
    need(re.fullmatch("[0-9a-f]{12,64}", hostname), "expected Docker-assigned hostname")
    bootstrap = {"project": "bootstrap", "directory": str(ROOT),
                 "env_file": str(ROOT / ".env"), "compose_file": str(ROOT / "compose.yaml")}
    row = compose.inspect_one(compose.Docker(bootstrap), ("container", "inspect"), hostname)
    labels = row["Config"]["Labels"]
    need(compose.ID.fullmatch(row["Id"]) and row["Id"].startswith(hostname)
         and labels.get(LABEL + "service") == "update-agent"
         and compose.PROJECT.fullmatch(labels.get(LABEL + "project", "")),
         "cannot identify own Compose project")
    return row


def open_project(stored, own):
    e = Enrollment(stored)
    labels = own["Config"]["Labels"]
    need(e["project"] == labels[LABEL + "project"], "state volume belongs to another project")
    e.outer_origin = (labels[LABEL + "project.working_dir"], labels[LABEL + "project.config_files"])
    need(all(e.outer_origin), "missing Compose project origin")
    mounts = [m for m in own["Mounts"] if m["Destination"] == "/inputs"]
    need(len(mounts) == 1 and mounts[0]["Type"] == "bind" and not mounts[0]["RW"],
         "expected the shared read-only input directory")
    e.input_source = mounts[0]["Source"]
    need(os.path.isabs(e.input_source) and all(ord(c) >= 32 for c in e.input_source),
         "invalid input directory")
    docker = ManagedDocker(e, own)
    e.volume_keys = discover_volume_keys(docker, e["project"])
    docker.volume_labels = {e["project"] + "_" + logical: key
                            for logical, key in e.volume_keys.items()}
    e.verify_outer = docker.verify_outer
    e.verify_topology = docker.verify_topology
    return e, docker


def enroll(own):
    labels = own["Config"]["Labels"]
    project = labels[LABEL + "project"]
    spec, env = ROOT / "compose.yaml", ROOT / ".env"
    base = dict(schema=1, project=project, directory=str(ROOT), compose_file=str(spec),
                env_file=str(env), worker_enabled=True, data_volume=project + "_kaponir-data")
    e, d = open_project(base, own)
    refs = baseline_refs()
    registered_refs = None
    if ENROLLMENT.exists():
        stored = host.read_json(ENROLLMENT)
        need(all(stored[k] == v for k, v in base.items()), "managed project identity changed")
        if (compose.safe_state_dir(ENROLLMENT) / "pending.json").exists():
            # Existing request/transaction receipts report interrupted operations.
            return
        # Only this controller writes the private enrollment, after authenticating
        # the images. A restart can reuse those pins while GitHub is unreachable.
        compose.load_enrollment(str(ENROLLMENT))
        registered = compose.render(d)["services"]
        refs = {role: compose.image(role, registered[role]["image"]) for role in ROLES}
        registered_refs = refs.copy()

    cid, version, epoch, git, proxy_ref = discover_proxy(d)
    # The distributor pinned the initial images in the read-only controller image.
    # Any image outside the shipped or previously enrolled pins needs a fresh proof.
    if proxy_ref != refs["kaponir"]:
        _, epoch, git, refs = release(version)
    verify_checkout_pins(refs, registered_refs)
    # Reject incompatible external topology before replacing a registered
    # descriptor. All original signature, mount and consumer checks still run.
    observed = compose.project_snapshot(d, e, refs, refs, refs)
    for role, (_, row) in observed.items():
        d.verify_topology(role, row)
    content = descriptor(TEMPLATE.read_bytes(), refs, e.volume_keys, project)
    if not spec.exists() or compose.private_read(spec, "application") != content:
        compose.write_atom(spec, content)
    if not env.exists():
        compose.write_atom(env, b"")
    e.update(compose_sha256=hashlib.sha256(content).hexdigest(),
             env_sha256=hashlib.sha256(compose.private_read(env, "environment", True)).hexdigest())
    before = compose.preflight(d, e, refs)
    rows = compose.project_snapshot(d, e, refs, refs, refs)
    cfg = before["_cfg"]
    compose.standard_runtime(d, cfg, rows)
    compose.match_running(e, cfg, compose.freeze(d, e, cfg, refs)[1], rows)
    for role, (_, row) in rows.items():
        need(compose.metadata(d, role, refs[role]) == (version, epoch, git, row["Image"]),
             "running application differs from its signed release")
    compose.physical_volumes(d, e, rows)
    need(rows["kaponir"][0] == cid, "proxy changed during enrollment")
    host.save(ENROLLMENT, e)
    settings_file = DIRECTORY / "agent.json"
    if not settings_file.exists():
        host.save(settings_file, {"docker_bin": str(compose.DOCKER), "token": secrets.token_hex(32)})
    token = host.read_json(settings_file)["token"]
    d._run(["exec", "-i", cid, BINARY, "update-agent", "pair"],
           "Pair update service", payload=token.encode())


def discover_proxy(d):
    candidates = compose.ids(d.cli("ps", "--quiet", "--no-trunc", "--filter",
        "label=" + LABEL + "project=" + d.e["project"], "--filter",
        "label=" + LABEL + "service=kaponir", purpose="Find this project's running proxy"))
    need(len(candidates) == 1, "waiting for the project proxy")
    cid, = candidates
    row = compose.inspect_one(d, ("container", "inspect"), cid)
    need(compose.registered_project(row["Config"]["Labels"], d.e), "unknown proxy origin")
    ref = row["Config"]["Image"]
    version, epoch, git, image_id = compose.metadata(d, "kaponir", ref)
    need(image_id == row["Image"], "proxy image identity mismatch")
    return cid, version, epoch, git, ref


def update(own, path, current, requested):
    try:
        e, d = open_project(compose.load_enrollment(str(path)), own)
        old = release(current)
        _, epoch, git, refs = release(requested)
        with d.pin_transaction(old[3], refs):
            compose.activate(d, e, path, requested, refs, epoch, git, old)
        return "installed"
    except compose.RolledBack:
        return "rolled_back"
    except (OSError, ValueError, KeyError, subprocess.SubprocessError, compose.Refusal) as error:
        print("Update stopped:", str(error) if isinstance(error, compose.Refusal) else type(error).__name__,
              file=sys.stderr, flush=True)
        return "recovery_required" if (compose.safe_state_dir(path) / "pending.json").exists() else "failed"


def main():
    host.private_directory(ROOT)
    host.private_directory(DIRECTORY)
    last_error = None
    while True:
        try:
            own = identity()
            enroll(own)
            break
        except (OSError, KeyError, ValueError, compose.Refusal, subprocess.SubprocessError) as error:
            msg = str(error) if isinstance(error, compose.Refusal) else type(error).__name__
            if msg != last_error:
                print("Waiting to connect:", msg, flush=True)
                last_error = msg
            time.sleep(5)
    host.run(BINARY, DIRECTORY, open_project=lambda e: open_project(e, own),
             apply_update=lambda binary, path, e, docker_bin, new, old: update(own, path, old, new),
             heartbeat=lambda: Path("/tmp/connected").touch())


if __name__ == "__main__":
    main()
