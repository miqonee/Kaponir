"""Exercise the web queue, installed host agent and real Compose against a disposable registry.

Invoked by community_web_update_test.py --compose. The test Docker CLI maps only
the registry hostname to loopback. Content digests and all production verification,
enrollment, snapshot and restart code run unchanged.
"""

import contextlib
import json
import os
from pathlib import Path
import secrets
import shutil
import socket
import subprocess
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
LABEL org.opencontainers.image.source=https://github.com/miqonee/Kaponir org.opencontainers.image.revision=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa org.opencontainers.image.version=$VERSION io.kaponir.data-compat=1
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
            (dest / "kaponir-update.json.sig").write_bytes(releases.signed[ver][1])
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
        hosts.write_text("127.0.0.1 localhost github.com api.github.com\n")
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

            def compose(*args):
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

            def request(path="", data=None):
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
                            ]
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
