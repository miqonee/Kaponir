"""Exercise the web queue, installed host agent and real Compose against a disposable registry.

Invoked by community_web_update_test.py --compose. The test Docker CLI maps only
the registry hostname to loopback. Content digests and all production verification,
enrollment, snapshot and restart code run unchanged.
"""

import contextlib
import hashlib
import json
import os
import secrets
import shutil
import signal
import socket
import subprocess
import sys
import urllib.request


def run(releases, library, old, new, root, until):
    docker = shutil.which("docker")
    engine = [docker, "--host=unix:///var/run/docker.sock"]
    work = releases.dir / "compose-test"
    work.mkdir()
    prefix = "kpqa" + secrets.token_hex(5)

    def cli(*args, **kw):
        return (
            subprocess.run([*engine, *args], capture_output=True, check=True, **kw)
            .stdout.decode()
            .strip()
        )

    with contextlib.ExitStack() as cleanup:

        def clean(*args):
            cleanup.callback(subprocess.run, [*engine, *args], capture_output=True)

        registry = cli(
            "run",
            "-d",
            "--rm",
            "-p",
            "127.0.0.1::5000",
            "--name",
            prefix + "registry",
            "registry:2",
        )
        clean("rm", "-f", registry)
        mirror = cli("port", registry, "5000/tcp")
        adapter = work / "docker"
        adapter.write_text(
            """#!/usr/bin/python3
import subprocess, sys
from pathlib import Path
docker, origin, mirror = CONFIG
args=sys.argv[1:]
payload=None
if 'compose' in args:
    flag=next((f for f in ('--file','-f') if f in args),None)
    if flag:
        i=args.index(flag)+1
        payload=sys.stdin.buffer.read() if args[i]=='-' else Path(args[i]).read_bytes()
        args[i]='-'
        payload=payload.replace(origin.encode(),mirror.encode())
args=[a.replace(origin,mirror) for a in args]
r=subprocess.run([docker,*args],input=payload,stdout=subprocess.PIPE)
sys.stdout.buffer.write(r.stdout.replace(mirror.encode(),origin.encode()))
sys.exit(r.returncode)
""".replace("CONFIG", repr((docker, "ghcr.io/miqonee/", mirror + "/miqonee/")))
        )
        adapter.chmod(0o700)
        context = work / "images"
        context.mkdir()
        shutil.copyfile(root / "deploy/entrypoint.sh", context / "entrypoint")
        shutil.copyfile(releases.dir / "ca.pem", context / "ca.pem")
        shutil.copyfile(releases.trust_key, context / "fixture-public.hex")
        (context / "Dockerfile").write_text("""FROM python:3.13-slim-trixie AS base
ARG VERSION
ARG REVISION
LABEL org.opencontainers.image.source=https://github.com/miqonee/Kaponir org.opencontainers.image.revision=$REVISION org.opencontainers.image.version=$VERSION io.kaponir.data-compat=1
COPY kaponir /usr/local/bin/kaponir
COPY ca.pem /ca.pem
COPY fixture-public.hex /fixture-public.hex
ENV SSL_CERT_FILE=/ca.pem KAPONIR_IN_CONTAINER=1 KAPONIR_HOME=/data KAPONIR_UPDATE_TRUST_KEY=/fixture-public.hex
FROM base AS proxy
COPY entrypoint /usr/local/bin/kaponir-entrypoint
ENTRYPOINT ["kaponir-entrypoint"]
CMD ["serve","--listen","0.0.0.0:8787"]
FROM base AS worker
ENV KAPONIR_MODEL_DIR=/models KAPONIR_INPUT_ROOT=/inputs KAPONIR_WORKER_LISTEN=0.0.0.0:8788
ENTRYPOINT ["kaponir","worker"]
CMD ["serve","--idle"]
""")
        (context / "entrypoint").chmod(0o755)
        refs = {}
        for version in (old, new):
            refs[version] = {}
            shutil.copyfile(releases.assets[version], context / "kaponir")
            (context / "kaponir").chmod(0o755)
            for role in ("proxy", "worker"):
                name = f"{mirror}/miqonee/kaponir-{role}"
                tag = f"{name}:{version}"
                cli(
                    "build",
                    "--target",
                    role,
                    "--build-arg",
                    f"VERSION={version}",
                    "--build-arg",
                    f"REVISION={releases.commit}",
                    "-t",
                    tag,
                    context,
                    env=dict(os.environ, DOCKER_BUILDKIT="0"),
                )
                clean("image", "rm", tag)
                cli("push", tag)
                image = json.loads(cli("image", "inspect", tag))[0]
                digest = next(
                    ref.split("@")[1]
                    for ref in image["RepoDigests"]
                    if ref.startswith(name + "@")
                )
                refs[version][role] = f"ghcr.io/miqonee/kaponir-{role}@{digest}"
            releases.add(version, releases.assets[version], images=refs[version])
        releases.latest = new
        # Inside Compose the TLS fixture is reachable through Docker DNS. Neither
        # the proxy nor the worker has any access to the host test registry adapter.
        static = work / "assets"
        for ver in (old, new):
            dest = static / "miqonee/Kaponir/releases/download" / ("v" + ver)
            dest.mkdir(parents=True)
            (dest / "kaponir-update.json").write_bytes(releases.signed[ver][0])
            (dest / releases.proof_name).write_bytes(releases.signed[ver][1])
        api = static / "repos/miqonee/Kaponir/releases"
        api.mkdir(parents=True)
        (api / "latest").write_bytes(
            releases.respond("/repos/miqonee/Kaponir/releases/latest")[1]
        )
        for name in ("tls.pem", "tls.key"):
            shutil.copyfile(releases.dir / name, static / name)
        server = cli(
            "create",
            "--name",
            prefix + "github",
            "python:3.13-slim-trixie",
            "python",
            "-c",
            "import os,ssl,http.server;os.chdir('/fixture');s=http.server.ThreadingHTTPServer(('',443),http.server.SimpleHTTPRequestHandler);"
            "c=ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER);c.load_cert_chain('tls.pem','tls.key');s.socket=c.wrap_socket(s.socket,server_side=True);s.serve_forever()",
        )
        clean("rm", "-f", server)
        cli("cp", static, server + ":/fixture")
        cli("start", server)
        host_cli = releases.assets[new]
        host_cli.chmod(0o700)
        hosts = work / "hosts"
        hosts.write_text(
            "127.0.0.1 localhost github.com api.github.com raw.githubusercontent.com\n"
        )
        env = dict(
            os.environ,
            LD_PRELOAD=library,
            NSS_WRAPPER_HOSTS=str(hosts),
            SSL_CERT_FILE=str(releases.dir / "ca.pem"),
            KAPONIR_UPDATE_TRUST_KEY=str(releases.trust_key),
        )
        for with_worker in (False, True):
            project = prefix + ("worker" if with_worker else "proxy")
            wd = work / project
            wd.mkdir()
            with socket.socket() as sock:
                sock.bind(("127.0.0.1", 0))
                port = sock.getsockname()[1]
            descriptor = wd / "compose.yaml"
            descriptor.write_text(
                f"""name: {project}
services:
  kaponir:
    image: {refs[old]["proxy"]}
    ports: ["127.0.0.1:{port}:8787"]
    environment:
      KAPONIR_API_TOKEN: test-token
      KAPONIR_WORKER_URL: http://worker:8788
    volumes: [data:/data]
"""
                + (
                    f"""  worker:
    image: {refs[old]["worker"]}
    environment:
      KAPONIR_WORKER_TOKEN: test-token
      KAPONIR_WORKER_API_URL: http://kaponir:8787
      KAPONIR_API_TOKEN: test-token
    volumes: [data:/data, models:/models]
"""
                    if with_worker
                    else ""
                )
                + "volumes:\n  data:\n"
                + ("  models:\n" if with_worker else "")
            )
            (wd / ".env").write_bytes(b"")
            (wd / ".env").chmod(0o600)
            scope = [
                adapter,
                *engine[1:],
                "compose",
                "--project-directory",
                wd,
                "-p",
                project,
                "-f",
                descriptor,
            ]

            def compose(*args, scope=scope):
                return (
                    subprocess.check_output([*scope, *args], stderr=subprocess.PIPE)
                    .decode()
                    .strip()
                )

            cleanup.callback(
                subprocess.run, [*scope, "down", "--volumes"], capture_output=True
            )

            def clean_backups(project=project):
                for vol in cli(
                    "volume",
                    "ls",
                    "-q",
                    "--filter",
                    "label=io.kaponir.project=" + project,
                ).splitlines():
                    cli("volume", "rm", vol)

            cleanup.callback(clean_backups)
            compose("create")
            network = project + "_default"
            cli(
                "network",
                "connect",
                "--alias",
                "github.com",
                "--alias",
                "api.github.com",
                network,
                server,
            )
            clean("network", "disconnect", network, server)
            compose("start")

            def request(path="", data=None, port=port):
                req = urllib.request.Request(
                    f"http://127.0.0.1:{port}/api/v1/ui/updates" + path,
                    json.dumps(data).encode() if data is not None else None,
                    headers={
                        "Content-Type": "application/json",
                        "Authorization": "Bearer test-token",
                    },
                )
                with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(
                    req, timeout=3
                ) as res:
                    return json.load(res)

            until(lambda: request()["reason"] == "agent")
            if with_worker:
                until(
                    lambda: (
                        subprocess.run(
                            [
                                *engine,
                                "exec",
                                compose("ps", "-q", "worker"),
                                "test",
                                "-s",
                                "/data/worker/jobs.sqlite3",
                            ],
                            check=False,
                        ).returncode
                        == 0
                    )
                )
            agent_log = cleanup.enter_context((wd / "agent.log").open("w+"))
            agent = subprocess.Popen(
                [
                    host_cli,
                    "update-agent",
                    "enroll",
                    "--compose-file",
                    descriptor,
                    "--docker-bin",
                    adapter,
                    "--foreground",
                ],
                env=env,
                stdout=agent_log,
                stderr=agent_log,
            )
            try:
                until(lambda: request()["can_install"])
                before = compose("ps", "-q", "kaponir")
                masked = subprocess.run(
                    [*engine, "exec", "-i", before, "kaponir", "mask"],
                    input=b"password: Old-Fixture-Pw!\n",
                    capture_output=True,
                    check=True,
                ).stdout
                req = request("/install", {"version": new})
                assert (
                    request("/install", {"version": new})["operation"]["id"]
                    == req["operation"]["id"]
                )

                def successful():
                    status = request()
                    op = status.get("operation") or {}
                    if op.get("phase") in (
                        "failed",
                        "rolled_back",
                        "recovery_required",
                    ):
                        raise AssertionError(f"Compose update finished with {op}")
                    return status["installed"] == new and op.get("phase") == "succeeded"

                until(successful, 180)
                after = compose("ps", "-q", "kaponir")
                assert before != after and refs[new]["proxy"] in descriptor.read_text()
                if with_worker:
                    assert refs[new]["worker"] in descriptor.read_text()
                actual = subprocess.run(
                    [*engine, "exec", "-i", after, "kaponir", "restore"],
                    input=masked,
                    capture_output=True,
                    check=True,
                )
                assert actual.stdout == b"password: Old-Fixture-Pw!\n"
            except BaseException:
                agent_log.flush()
                agent_log.seek(0)
                print(agent_log.read()[-2000:])
                print(compose("logs", "--tail", "10"))
                raise
            finally:
                agent.terminate()
                agent.wait(timeout=10)
            print(
                "PASS signed Compose web upgrade, worker=" + str(with_worker),
                flush=True,
            )

        quick_install(
            releases,
            root,
            work,
            server,
            static,
            env,
            adapter,
            cli,
            cleanup,
            old,
            new,
            until,
        )


def quick_install(
    releases, root, work, server, static, env, adapter, cli, cleanup, old, new, until
):
    from playwright.sync_api import expect, sync_playwright

    home = work / "operator-home"
    home.mkdir(mode=0o700)
    directory = home / ".local/share/kaponir-community"
    project = (
        "kaponir-community-" + hashlib.sha256(os.fsencode(directory)).hexdigest()[:10]
    )
    config = directory / "compose.yaml"
    scope = [
        adapter,
        "--host=unix:///var/run/docker.sock",
        "compose",
        "--project-directory",
        directory,
        "-p",
        project,
        "-f",
        config,
    ]
    cleanup.callback(subprocess.run, [*scope, "down", "--volumes"], capture_output=True)

    # Isolate service registration from the runner's user accounts. The real host
    # agent, its process lock, Docker engine, published UI and both images run normally.
    cron_file = work / "user-crontab"
    (work / "systemctl").write_text("#!/bin/sh\nexit 1\n")
    (work / "crontab").write_text(
        "#!/usr/bin/python3\nfrom pathlib import Path\nimport sys\n"
        f"p=Path({str(cron_file)!r})\n"
        "if sys.argv[1]=='-': p.write_text(sys.stdin.read())\n"
        "elif p.exists(): print(p.read_text(),end='')\n"
        "else: sys.exit('no crontab for test user')\n"
    )
    pids = work / "supervisor-pids"
    real_flock = shutil.which("flock")
    (work / "flock").write_text(
        "#!/usr/bin/python3\nimport os,sys\n"
        f"with open({str(pids)!r},'a') as out: print(os.getpid(),file=out)\n"
        f"os.execv({real_flock!r},[{real_flock!r},*sys.argv[1:]])\n"
    )
    for filename in ("systemctl", "crontab", "flock"):
        (work / filename).chmod(0o700)

    def stop_agent():
        if pids.exists():
            for pid in pids.read_text().splitlines():
                with contextlib.suppress(ProcessLookupError):
                    os.killpg(int(pid), signal.SIGTERM)

    def remove_backups(name):
        for vol in cli(
            "volume", "ls", "-q", "--filter", "label=io.kaponir.project=" + name
        ).splitlines():
            cli("volume", "rm", vol)

    cleanup.callback(remove_backups, project)
    cleanup.callback(stop_agent)
    program = (root / "install.py").read_text()
    if not releases.verifier:
        public = (
            (root / "deploy/community-trust/community-ed25519.hex").read_text().strip()
        )
        program = program.replace(
            public, releases.trust_key.read_text().strip()
        ).replace('return version == "1.0.4"', "return True")
    releases.installer = program.encode()
    bypass = "localhost,127.0.0.1,api.github.com,github.com,raw.githubusercontent.com"
    proc_env = dict(
        env,
        HOME=str(home),
        PATH=str(work) + ":" + env["PATH"],
        NO_PROXY=bypass,
        no_proxy=bypass,
    )
    (home / ".curlrc").write_text(
        'resolve = "raw.githubusercontent.com:443:127.0.0.1"\n'
    )
    proc_env["CURL_CA_BUNDLE"] = str(releases.dir / "ca.pem")
    command = [
        "bash",
        "-o",
        "pipefail",
        "-c",
        "curl -fsSL https://raw.githubusercontent.com/miqonee/Kaponir/main/install.py | python3 -",
    ]

    def install():
        try:
            subprocess.run(
                command,
                text=True,
                env=proc_env,
                cwd=home,
                check=True,
                timeout=180,
            )
        except (subprocess.CalledProcessError, subprocess.TimeoutExpired):
            log = directory / ".kaponir-update-agent/service.log"
            if log.exists():
                print(log.read_text()[-2000:])
            raise

    def publish(version):
        releases.latest = version
        latest = static / "repos/miqonee/Kaponir/releases/latest"
        latest.write_bytes(
            releases.respond("/repos/miqonee/Kaponir/releases/latest")[1]
        )
        cli("cp", latest, server + ":/fixture/repos/miqonee/Kaponir/releases/latest")

    publish(old)
    with socket.socket() as old_demo:
        with contextlib.suppress(OSError):
            old_demo.bind(("127.0.0.1", 8787))
            old_demo.listen()
        install()
    port = json.loads((directory / "compose-installation.json").read_bytes())["port"]
    assert port != 8787
    route = f"http://127.0.0.1:{port}/ui/#admin"
    assert cron_file.read_text().count("update-agent run") == 1
    credentials = (directory / ".env").read_bytes()
    token = dict(line.split("=", 1) for line in credentials.decode().splitlines())[
        "KAPONIR_API_TOKEN"
    ]
    network = project + "_default"
    cli(
        "network",
        "connect",
        "--alias",
        "github.com",
        "--alias",
        "api.github.com",
        network,
        server,
    )
    cleanup.callback(
        subprocess.run,
        [shutil.which("docker"), "network", "disconnect", network, server],
        capture_output=True,
    )
    endpoint = route.split("/ui/")[0] + "/api/v1/ui/updates"
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    def status(path="", data=None):
        req = urllib.request.Request(
            endpoint + path,
            data=data,
            headers={
                "Authorization": "Bearer " + token,
                "Content-Type": "application/json",
            },
        )
        with opener.open(req, timeout=3) as res:
            return json.load(res)

    until(lambda: not status()["checking"])
    status("/check", b"{}")
    until(lambda: status()["reason"] == "current")
    with sync_playwright() as pw:
        browser = pw.chromium.launch(executable_path=os.environ.get("CHROMIUM_PATH"))
        page = browser.new_page(locale="ru")
        page.goto(route)
        page.locator("#auth-token").fill(token)
        page.locator("#auth-form button[type=submit]").click()
        expect(page.locator("#update-installed")).to_have_text("v" + old)
        publish(new)
        sidebar = page.locator("#sidebar-update")
        sidebar.click()
        expect(sidebar).to_have_text("Обновить до v" + new, timeout=20000)
        sidebar.click()
        expect(page.locator("#update-installed")).to_have_text(
            "v" + new, timeout=180000
        )
        browser.close()
    until(lambda: (status().get("operation") or {}).get("phase") == "succeeded", 180)
    install()
    pins = json.loads(releases.signed[new][0])["images"]
    assert all(pin in config.read_text() for pin in pins.values())
    assert credentials == (directory / ".env").read_bytes()
    assert cron_file.read_text().count("update-agent run") == 1
    print(
        "PASS clean install from stdin, persistent host agent, next release updated by button and idempotent reinstall",
        flush=True,
    )

    # Existing official installations keep their Compose name (including a -p override),
    # port, token and encrypted mappings when the very same command onboards them.
    legacy = work / "existing-project"
    legacy.mkdir(mode=0o700)
    previous = project + "-existing"
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        legacy_port = sock.getsockname()[1]
    old_proxy = json.loads(releases.signed[old][0])["images"]["proxy"]
    file = legacy / "docker-compose.yml"
    file.write_text(
        f'services:\n  kaponir:\n    image: {old_proxy}\n    ports: ["127.0.0.1:{legacy_port}:8787"]\n'
        "    environment:\n      KAPONIR_API_TOKEN: ${KAPONIR_API_TOKEN}\n    volumes: [data:/data]\nvolumes:\n  data:\n"
    )
    environment = legacy / ".env"
    environment.write_bytes(credentials)
    environment.chmod(0o600)
    active = [
        adapter,
        "--host=unix:///var/run/docker.sock",
        "compose",
        "--project-directory",
        legacy,
        "-p",
        previous,
        "--env-file",
        environment,
        "-f",
        file,
    ]
    cleanup.callback(
        subprocess.run, [*active, "down", "--volumes"], capture_output=True
    )
    cleanup.callback(remove_backups, previous)
    subprocess.run([*active, "up", "-d"], check=True, capture_output=True)
    before = subprocess.check_output(
        [*active, "ps", "-q", "kaponir"], text=True
    ).strip()
    until(
        lambda: (
            subprocess.run(
                [
                    shutil.which("docker"),
                    "exec",
                    before,
                    "test",
                    "-s",
                    "/data/vault.db",
                ],
                check=False,
            ).returncode
            == 0
        )
    )
    original = b"password: Durable-Old-Cred!\n"
    encoded = subprocess.check_output(
        [shutil.which("docker"), "exec", "-i", before, "kaponir", "mask"],
        input=original,
    )
    for _ in range(2):
        subprocess.run(
            [sys.executable, "-B", "-"],
            input=program,
            text=True,
            cwd=legacy,
            env=proc_env,
            check=True,
            timeout=180,
        )
    after = subprocess.check_output([*active, "ps", "-q", "kaponir"], text=True).strip()
    assert before != after and pins["proxy"] in file.read_text()
    assert (
        subprocess.check_output(
            [shutil.which("docker"), "exec", "-i", after, "kaponir", "restore"],
            input=encoded,
        )
        == original
    )
    assert (
        credentials == environment.read_bytes()
        and cron_file.read_text().count("update-agent run") == 2
    )
    print(
        "PASS one-command adoption and repeat run of an existing signed deployment with its vault and port",
        flush=True,
    )
