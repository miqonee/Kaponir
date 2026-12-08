"""End-to-end Community updates on a disposable non-root Linux host.

Requires Cargo, OpenSSL, a C compiler, libnss-wrapper, and local port 443.
Only the child under test resolves GitHub to our HTTPS fixture. The release
suite verifies GitHub-hosted Sigstore attestations from the isolated CI workflow.
The ordinary test suite also exercises explicitly provisioned Ed25519 clients.
"""

import argparse
import contextlib
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import platform
import shutil
import socket
import ssl
import subprocess
import tarfile
import tempfile
import threading
import time
import urllib.request
from urllib.error import HTTPError

ROOT = Path(__file__).resolve().parents[1]
BASE = "https://github.com/miqonee/Kaponir/releases/download"
API = "/repos/miqonee/Kaponir/releases/latest"
TAGS_API = "/repos/miqonee/Kaponir/releases/tags/v"
ARCH = {"x86_64": "amd64", "aarch64": "arm64"}[platform.machine()]
KEYLESS = os.environ.get("KAPONIR_QA_KEYLESS") == "1"
OLD, NEW, BROKEN = (
    ("1.0.5", "1.0.6", "1.0.7") if KEYLESS else ("12.0.1", "12.0.2", "12.0.3")
)


def cmd(*args, **kw):
    return subprocess.run(args, check=True, capture_output=True, **kw).stdout


def until(check, seconds=60):
    deadline = time.monotonic() + seconds
    last = None
    while time.monotonic() < deadline:
        try:
            last = check()
            if last:
                return last
        except (OSError, ValueError) as e:
            last = e
        time.sleep(0.15)
    raise AssertionError(f"update timed out: {last}")


class Releases:
    def __init__(self, directory):
        self.dir = directory
        self.latest = NEW
        self.offline = False
        self.rate_limited = False
        self.bad_signature = False
        self.checks = 0
        self.tag_checks = []
        self.notes = {OLD: f"## Installed notes\n- Fixture content for {OLD}",
                      NEW: f"## Available notes\n- Fixture content for {NEW}"}
        self.assets = {}
        self.signed = {}
        self.epochs = {}
        self.commit = os.environ["GITHUB_SHA"] if KEYLESS else "a" * 40
        self.proof_name = (
            "kaponir-update.json.sigstore.json"
            if KEYLESS
            else "kaponir-update.json.sig"
        )
        self.installer = b""
        self.verifier = None
        if KEYLESS:
            # The fixture's TLS origin also serves the pinned public gh archive.
            import runpy

            installer = runpy.run_path(str(ROOT / "install.py"))
            stem = f"gh_{installer['GH_VERSION']}_linux_{ARCH}"
            self.verifier_path = (
                f"/cli/cli/releases/download/v{installer['GH_VERSION']}/{stem}.tar.gz"
            )
            self.verifier = directory / "gh.tar.gz"
            assert (
                installer["fetch"](
                    "https://github.com" + self.verifier_path,
                    self.verifier,
                    installer["GH_ARCHIVES"][ARCH][0],
                )
                == installer["GH_ARCHIVES"][ARCH]
            )
            self.trust_key = ROOT / "deploy/community-trust/community-ed25519.hex"
            return
        self.key = directory / "test-signing.pem"
        cmd("openssl", "genpkey", "-algorithm", "Ed25519", "-out", self.key)
        public = cmd("openssl", "pkey", "-in", self.key, "-pubout", "-outform", "DER")[
            -32:
        ].hex()
        self.trust_key = directory / "fixture-public.hex"
        self.trust_key.write_text(public, encoding="ascii")
        self.trust_key.chmod(0o600)

    def add(self, version, binary, epoch=1, images=None):
        self.assets[version] = binary
        asset = "kaponir-linux-" + ARCH
        doc = {
            "schema": 1,
            "version": version,
            "git_sha": self.commit,
            "data_compat": epoch,
            "images": images
            or {
                k: "ghcr.io/miqonee/kaponir-" + k + "@sha256:" + ("a" * 64)
                for k in ("proxy", "worker")
            },
            "binaries": [
                {
                    "os": "linux",
                    "arch": ARCH,
                    "url": f"{BASE}/v{version}/{asset}",
                    "sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
                    "size": binary.stat().st_size,
                }
            ],
        }
        path = self.dir / (version + ".json")
        path.write_text(json.dumps(doc))
        if KEYLESS:
            statement = self.dir / "statement.json"
            statement.write_text(
                json.dumps(
                    {
                        "_type": "https://in-toto.io/Statement/v1",
                        "subject": [
                            {
                                "name": "kaponir-update.json",
                                "digest": {
                                    "sha256": hashlib.sha256(
                                        path.read_bytes()
                                    ).hexdigest()
                                },
                            }
                        ],
                        "predicateType": "https://slsa.dev/provenance/v1",
                        "predicate": {
                            "buildDefinition": {
                                "buildType": "https://actions.github.io/buildtypes/workflow/v1"
                            },
                            "runDetails": {
                                "builder": {
                                    "id": "https://github.com/actions/runner/github-hosted"
                                }
                            },
                        },
                    }
                )
            )
            output = self.dir / (version + ".sigstore.json")
            subprocess.run(
                [
                    "cosign",
                    "attest-blob",
                    "--yes",
                    "--statement",
                    statement,
                    "--bundle",
                    output,
                ],
                check=True,
                timeout=120,
            )
            signature = output.read_bytes()
        else:
            signature = cmd(
                "openssl", "pkeyutl", "-sign", "-rawin", "-inkey", self.key, "-in", path
            )
        self.signed[version] = (path.read_bytes(), signature)

    def respond(self, path):
        if path == "/miqonee/Kaponir/main/install.py":
            return 200, self.installer
        if self.verifier and path == self.verifier_path:
            return 200, self.verifier.read_bytes()
        if path == API or path.startswith(TAGS_API):
            if path == API:
                self.checks += 1
                version = self.latest
            else:
                version = path[len(TAGS_API):]
                self.tag_checks.append(version)
                if version not in self.notes:
                    return 404, b"no release for tag"
            if self.offline:
                return 503, b"offline"
            if self.rate_limited:
                return 429, b"rate limit exceeded"
            tag = "v" + version
            return 200, json.dumps(
                {
                    "tag_name": tag,
                    "draft": False,
                    "prerelease": False,
                    "body": self.notes.get(version),
                    "assets": [
                        {"name": name, "browser_download_url": f"{BASE}/{tag}/{name}"}
                        for name in ("kaponir-update.json", self.proof_name)
                    ],
                }
            ).encode()
        prefix = "/miqonee/Kaponir/releases/download/v"
        if path.startswith(prefix):
            ver, name = path[len(prefix) :].split("/")
            if ver in self.signed:
                if name == "kaponir-update.json":
                    return 200, self.signed[ver][0]
                if name == self.proof_name:
                    return 200, bytes(
                        64
                    ) if self.bad_signature and ver == self.latest else self.signed[
                        ver
                    ][1]
                if name == "kaponir-linux-" + ARCH:
                    return 200, self.assets[ver].read_bytes()
        return 404, b"missing"

    @contextlib.contextmanager
    def serve(self):
        cert, key = self.dir / "tls.pem", self.dir / "tls.key"
        cmd(
            "openssl",
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-keyout",
            self.dir / "ca.key",
            "-out",
            self.dir / "ca.pem",
            "-days",
            "2",
            "-subj",
            "/CN=Community fixture CA",
        )
        cmd(
            "openssl",
            "req",
            "-new",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-keyout",
            key,
            "-out",
            self.dir / "tls.csr",
            "-subj",
            "/CN=github.com",
        )
        ext = self.dir / "tls.ext"
        ext.write_text(
            "basicConstraints=CA:FALSE\nsubjectAltName=DNS:github.com,DNS:api.github.com,DNS:raw.githubusercontent.com\nextendedKeyUsage=serverAuth\n"
        )
        cmd(
            "openssl",
            "x509",
            "-req",
            "-in",
            self.dir / "tls.csr",
            "-CA",
            self.dir / "ca.pem",
            "-CAkey",
            self.dir / "ca.key",
            "-CAcreateserial",
            "-out",
            cert,
            "-days",
            "2",
            "-extfile",
            ext,
        )
        fixture = self

        class Handler(BaseHTTPRequestHandler):
            def do_HEAD(self):
                if self.path == "/miqonee/Kaponir/releases/latest":
                    self.send_response(302)
                    self.send_header(
                        "Location",
                        f"https://github.com/miqonee/Kaponir/releases/tag/v{fixture.latest}",
                    )
                elif self.path == f"/miqonee/Kaponir/releases/tag/v{fixture.latest}":
                    self.send_response(200)
                else:
                    self.send_response(404)
                self.end_headers()

            def do_GET(self):
                if self.path == f"/miqonee/Kaponir/releases/tag/v{fixture.latest}":
                    self.do_HEAD()
                    return
                status, body = fixture.respond(self.path)
                self.send_response(status)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *args):
                pass

        server = ThreadingHTTPServer(("127.0.0.1", 443), Handler)
        tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        tls.load_cert_chain(cert, key)
        server.socket = tls.wrap_socket(server.socket, server_side=True)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield
        finally:
            server.shutdown()
            server.server_close()
            thread.join()


def qa_sources(releases):
    # Each synthetic version needs its own manifest on a single CI ref. Only these
    # disposable test executables trust the CI workflow. Release binaries always
    # require community-release.yml on their exact protected version tag.
    target = releases.dir / "source"
    target.mkdir()
    with subprocess.Popen(
        ["git", "archive", "HEAD"], cwd=ROOT, stdout=subprocess.PIPE
    ) as git:
        with tarfile.open(fileobj=git.stdout, mode="r|") as archive:
            archive.extractall(target, filter="data")
        assert git.wait() == 0
    ref = os.environ["GITHUB_REF"]
    native = target / "crates/kaponir-cli/src/update_attestation.rs"
    value = native.read_text().replace(
        'format!("refs/tags/v{version}")', f"String::from({json.dumps(ref)})"
    )
    native.write_text(
        value.replace("workflows/community-release.yml@", "workflows/ci.yml@")
    )
    installer = target / "install.py"
    value = installer.read_text().replace('f"refs/tags/v{version}"', json.dumps(ref))
    installer.write_text(
        value.replace("workflows/community-release.yml@", "workflows/ci.yml@")
    )
    return target


def build(releases, include_source, source):
    for version in (OLD, NEW, "") if include_source else (OLD, NEW):
        env = dict(
            os.environ,
            KAPONIR_RELEASE_VERSION=version,
            KAPONIR_UPDATE_COMPAT_EPOCH="1" if version else "",
            CARGO_PROFILE_DEV_DEBUG="0",
        )
        metadata = json.loads(
            cmd(
                "cargo",
                "metadata",
                "--locked",
                "--no-deps",
                "--format-version",
                "1",
                cwd=source,
                env=env,
            )
        )
        subprocess.run(
            ["cargo", "build", "--locked", "-p", "kaponir-cli"],
            cwd=source,
            env=env,
            check=True,
        )
        binary = releases.dir / ("kaponir-" + (version or "source"))
        shutil.copy(Path(metadata["target_directory"]) / "debug/kaponir", binary)
        if version:
            releases.add(version, binary)
    # A correctly signed, runnable ELF that passes --version but fails to start the service.
    source = releases.dir / "failure.c"
    source.write_text(
        '#include <stdio.h>\n#include <string.h>\nint main(int n,char **a){if(n==2&&!strcmp(a[1],"--version")){puts("kaponir '
        + BROKEN
        + '");return 0;}return 1;}\n'
    )
    cmd("cc", source, "-o", releases.dir / "bad")
    releases.add(BROKEN, releases.dir / "bad")


def open_console(chromium, root, tab):
    page = chromium.new_page(viewport={"width": 1280, "height": 850}, locale="ru")
    page.goto(root + "/ui/#" + tab)
    page.locator("#auth-token").fill("fixture-ui-token")
    page.locator("#auth-form button[type=submit]").click()
    return page


def scenario(releases, library, browser):
    directory = releases.dir
    home = directory / "data"
    binary = directory / "kaponir"
    shutil.copyfile(releases.assets[OLD], binary)
    binary.chmod(0o700)
    hosts = directory / "hosts"
    hosts.write_text(
        "127.0.0.1 localhost github.com api.github.com raw.githubusercontent.com\n"
    )
    env = {k: v for k, v in os.environ.items() if not k.startswith("KAPONIR_")}
    env.update(
        LD_PRELOAD=library,
        NSS_WRAPPER_HOSTS=str(hosts),
        SSL_CERT_FILE=str(directory / "ca.pem"),
        KAPONIR_API_TOKEN="fixture-ui-token",
        KAPONIR_UPDATE_TRUST_KEY=str(releases.trust_key),
        KAPONIR_HOME=str(home),
    )
    cmd(binary, "init", "--without-dataset", env=env)
    original = b"password: Cedar-47!Plum\n"
    masked = cmd(binary, "mask", env=env, input=original)
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    root = f"http://127.0.0.1:{port}"
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    def request(method="GET", path="", body=None, token="fixture-ui-token"):
        data = json.dumps(body).encode() if body is not None else None
        req = urllib.request.Request(
            root + "/api/v1/ui/updates" + path,
            data=data,
            method=method,
            headers={
                "Authorization": "Bearer " + token,
                "Content-Type": "application/json",
            },
        )
        with opener.open(req, timeout=3) as r:
            return json.load(r)

    def check():
        request("POST", "/check", {})
        return until(lambda: s if not (s := request())["checking"] else False)

    def ready():
        s = request()
        assert not s["error"], s
        return s if s["can_install"] else None

    def finished(phase):
        s = request()
        return s if (s.get("operation") or {}).get("phase") == phase else None

    with (directory / "server.log").open("w+") as log:

        def start_service():
            return subprocess.Popen(
                [binary, "ui", "--no-open", "--listen", f"127.0.0.1:{port}"],
                env=env,
                stdout=log,
                stderr=log,
            )

        proc = start_service()
        try:
            available = until(ready)
            assert available["changelog"] == {
                "version": NEW, "body": releases.notes[NEW], "cached": False,
            }
            assert releases.checks == 1
            assert releases.tag_checks == []
            try:
                request("POST", "/install", {"version": NEW}, token="incorrect")
            except HTTPError as e:
                assert e.code == 401
            else:
                raise AssertionError("unauthenticated install accepted")
            releases.bad_signature = True
            assert not check()["can_install"]
            releases.bad_signature = False
            releases.add(NEW, releases.assets[NEW], epoch=2)
            assert check()["reason"] == "migration"
            releases.add(NEW, releases.assets[NEW])
            releases.offline = True
            offline = check()
            assert (
                offline["error"]
                and offline["last_success"]
                and not offline["can_install"]
            )
            assert offline["changelog"] == {**available["changelog"], "cached": True}
            releases.offline = False
            releases.rate_limited = True
            fallback = check()
            assert fallback["can_install"] and fallback["changelog"] == offline["changelog"]
            releases.bad_signature = True
            assert not check()["can_install"]
            releases.bad_signature = False
            releases.rate_limited = False
            disabled = request("PUT", "", {"enabled": False})
            assert disabled["mode"] == "hourly" and not disabled["can_install"]
            before = releases.checks
            proc.terminate()
            proc.wait(timeout=40)
            proc = start_service()
            persisted = until(request)
            assert not persisted["enabled"] and persisted["mode"] == "hourly"
            assert not persisted["checking"] and persisted["reason"] == "disabled"
            for path, body in (("/check", {}), ("/install", {"version": NEW})):
                try:
                    request("POST", path, body)
                except HTTPError as e:
                    assert e.code == 409
                else:
                    raise AssertionError(f"disabled update accepted {path}")
            assert releases.checks == before
            request("PUT", "", {"mode": "manual", "enabled": True})
            assert check()["can_install"]
            if browser:
                from playwright.sync_api import expect, sync_playwright

                releases.latest = OLD
                current = check()
                assert not current["can_install"]
                assert current["changelog"] == {
                    "version": OLD, "body": releases.notes[OLD], "cached": False,
                }
                assert releases.tag_checks == []
                with sync_playwright() as pw:
                    chromium = pw.chromium.launch(
                        executable_path=os.environ.get("CHROMIUM_PATH")
                    )
                    page = open_console(chromium, root, "admin")
                    expect(page.locator("#update-installed")).to_have_text("v" + OLD)
                    expect(page.locator("#update-notes-version")).to_have_text("Установленный релиз · v" + OLD)
                    expect(page.locator("#update-notes-body")).to_contain_text(f"Fixture content for {OLD}")
                    sidebar = page.locator("#sidebar-update")
                    expect(sidebar).to_have_accessible_name(
                        "v" + OLD + " — проверить обновления"
                    )
                    expect(sidebar).to_have_text("v" + OLD)
                    expect(page.locator("#update-mode")).to_have_value("manual")
                    page.locator("#update-enabled").uncheck()
                    expect(sidebar).to_be_disabled()
                    expect(sidebar).to_have_text("v" + OLD)
                    expect(page.locator("#update-check")).to_be_disabled()
                    expect(page.locator("#update-mode")).to_be_disabled()
                    page.reload()
                    expect(page.locator("#update-enabled")).not_to_be_checked()
                    expect(sidebar).to_be_disabled()
                    page.locator("#update-enabled").check()
                    expect(sidebar).to_be_enabled()
                    before = releases.checks
                    sidebar.click()
                    expect(page.locator("#toast")).to_have_text(
                        "Установлена актуальная версия."
                    )
                    assert releases.checks == before + 1
                    assert sidebar.bounding_box()["y"] + sidebar.bounding_box()[
                        "height"
                    ] <= min(
                        page.locator(s).bounding_box()["y"]
                        for s in ("#language-switch", "#theme-switch")
                    )
                    page.set_viewport_size({"width": 390, "height": 844})
                    page.locator("#menu-toggle").click()
                    expect(sidebar).to_be_in_viewport()
                    releases.latest = NEW
                    sidebar.click()
                    expect(sidebar).to_have_text("Обновить до v" + NEW, timeout=15000)
                    expect(page.locator("#update-notes-version")).to_have_text("Доступный релиз · v" + NEW)
                    expect(page.locator("#update-notes-body")).to_contain_text(f"Fixture content for {NEW}")
                    expect(page.locator("#sidebar-update-guide")).to_be_hidden()
                    assert page.evaluate(
                        "document.documentElement.scrollWidth <= innerWidth"
                    )
                    page.locator('#language-switch label[lang="en"]').click()
                    expect(sidebar).to_have_text("Update to v" + NEW)
                    sidebar.click()
                    expect(page.locator("#update-installed")).to_have_text(
                        "v" + NEW, timeout=65000
                    )
                    chromium.close()
            else:
                accepted = request("POST", "/install", {"version": NEW})["operation"]
                assert (
                    request("POST", "/install", {"version": NEW})["operation"]["id"]
                    == accepted["id"]
                )
            assert until(lambda: finished("succeeded"))["installed"] == NEW
            # If GitHub's Latest selection points backward, fetch the exact
            # installed tag rather than presenting an older release's notes.
            releases.latest = OLD
            installed = check()
            assert not installed["can_install"] and installed["reason"] == "current"
            assert installed["changelog"] == {
                "version": NEW, "body": releases.notes[NEW], "cached": False,
            }
            assert releases.tag_checks == [NEW]
            assert request()["mode"] == "manual"
            assert cmd(binary, "restore", env=env, input=masked) == original
            releases.latest = BROKEN
            assert check()["can_install"]
            request("POST", "/install", {"version": BROKEN})
            assert until(lambda: finished("rolled_back"))["installed"] == NEW
            assert cmd(binary, "restore", env=env, input=masked) == original

            if browser:
                proc.terminate()
                proc.wait(timeout=40)
                binary = directory / "kaponir-source"
                source_home = directory / "source-data"
                env["KAPONIR_HOME"] = str(source_home)
                cmd(binary, "init", "--without-dataset", env=env)
                (source_home / "community-update-settings.json").write_text(
                    '{"mode":"manual"}'
                )
                releases.latest = NEW
                proc = start_service()
                assert not until(request)["official"]
                with sync_playwright() as pw:
                    chromium = pw.chromium.launch(
                        executable_path=os.environ.get("CHROMIUM_PATH")
                    )
                    page = open_console(chromium, root, "overview")
                    sidebar = page.locator("#sidebar-update")
                    guide = page.locator("#sidebar-update-guide")
                    expect(sidebar).to_have_text("Сборка из исходников")
                    expect(guide).to_be_hidden()
                    sidebar.click()
                    expect(guide).to_have_accessible_name(
                        "Как обновить · v" + NEW, timeout=15000
                    )
                    expect(page.locator("#toast")).to_contain_text("Обновите исходники")
                    guide.press("Enter")
                    expect(page).to_have_url(root + "/ui/#admin")
                    expect(page.locator("#update-installed")).to_have_text(
                        "Сборка из исходников"
                    )
                    expect(page.locator("#update-latest")).to_have_attribute(
                        "href",
                        f"https://github.com/miqonee/Kaponir/releases/tag/v{NEW}",
                    )
                    assert (
                        page.locator("#update-guide").evaluate(
                            "a => decodeURIComponent(a.hash)"
                        )
                        == "#сборка-из-исходников"
                    )
                    expect(page.locator("#update-install")).to_be_hidden()
                    page.locator('#language-switch label[lang="en"]').click()
                    expect(sidebar).to_have_text("Source build")
                    expect(guide).to_have_text("How to update · v" + NEW)
                    expect(page.locator("#update-message")).to_contain_text(
                        "rebuild Kaponir"
                    )
                    chromium.close()
                before = releases.checks
                proc.terminate()
                proc.wait(timeout=40)
                proc = start_service()
                cached = until(request)
                assert cached["reason"] == "source" and cached["latest"] == NEW
                assert not cached["can_install"] and releases.checks == before
                try:
                    request("POST", "/install", {"version": NEW})
                except HTTPError as e:
                    assert e.code == 409
                else:
                    raise AssertionError("source build accepted an automatic install")
        except BaseException:
            log.flush()
            log.seek(0)
            print(log.read()[-3000:], file=sys.stderr)
            raise
        finally:
            proc.terminate()
            proc.wait(timeout=40)


if __name__ == "__main__":
    import sys

    p = argparse.ArgumentParser()
    p.add_argument("--browser", action="store_true")
    p.add_argument(
        "--compose",
        action="store_true",
        help="also run both real Compose layouts using a disposable local registry",
    )
    p.add_argument("--nss-wrapper", default="libnss_wrapper.so")
    args = p.parse_args()
    with tempfile.TemporaryDirectory(
        dir=Path.home(), prefix=".kaponir-update-test-"
    ) as work:
        releases = Releases(Path(work))
        source = qa_sources(releases) if KEYLESS else ROOT
        build(releases, include_source=args.browser, source=source)
        with releases.serve():
            scenario(releases, args.nss_wrapper, args.browser)
            if args.compose:
                from community_compose_web_test import run

                run(releases, args.nss_wrapper, OLD, NEW, source, until)
    print(
        "PASS signed Web UI upgrade, persistent settings, data recovery and automatic rollback"
    )
