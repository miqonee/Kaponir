"""Exercise the default checkout, public release signatures, and the real sidebar."""

import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import time
import urllib.request
import uuid


ROOT = Path(__file__).resolve().parents[1]
# The last public baseline before 1.0.7. The agent must independently verify it.
BASE = "1.0.5"
PINS = (
    "KAPONIR_PIN_PROXY=ghcr.io/miqonee/kaponir-proxy@sha256:4eb5196d2b22d0277f3e11ec244a70067fe7e388b7076c1c8bae629f4e40c667\n"
    "KAPONIR_PIN_WORKER=ghcr.io/miqonee/kaponir-worker@sha256:efa9066f81e7b8d64c7178ab367f6742441aca3158ae8afd208bdc49a82d615e\n"
)


def discovery_failure(message):
    """Only log a fixed diagnostic or a validated three-digit status."""
    message = (message or "").lower()
    if any(word in message for word in ("signature", "digest", "checksum", "sha-256")):
        return "verification", False
    # The pinned 1.0.5 build reports numeric statuses without reason phrases.
    match = re.fullmatch(r"github update request failed \(http ([0-9]{3})\)", message)
    if match:
        code = int(match[1])
        return f"HTTP {code}", code in (403, 408, 429, 500, 502, 503, 504)
    transient = ("timeout", "timed out", "connection reset", "connection refused",
                 "temporarily unavailable", "dns error", "rate limit",
                 "502 bad gateway", "503 service unavailable", "504 gateway timeout")
    if any(word in message for word in transient):
        return "transport", True
    return "unclassified release error", False


def wait_for_offer(status, check, sleep=time.sleep):
    """Retry discovery only. Installation and signature failures are terminal."""
    attempts = 0
    retry_at = None
    for poll in range(60):
        state = status()
        reason = state.get("reason")
        if state.get("operation") or not state.get("enabled"):
            raise AssertionError("unexpected operation or disabled updates before installation")
        if not state.get("checking"):
            if reason == "check_failed":
                category, retryable = discovery_failure(state.get("error"))
                if not retryable or attempts >= 2:
                    raise AssertionError(f"release discovery failed ({category}, retries={attempts})")
                # Poll through backoff so an offer or an operation always wins.
                if retry_at is None:
                    retry_at = poll + (5 if attempts == 0 else 15)
                if poll >= retry_at:
                    check()
                    attempts += 1
                    retry_at = None
            elif state.get("can_install") and state.get("latest") and state.get("agent_connected"):
                return state["latest"]
            elif reason == "unchecked" and poll >= 5 and not attempts:
                check()
                attempts += 1
            elif reason in ("manual", "source", "migration", "current"):
                raise AssertionError("pinned Compose baseline has no eligible update")
        sleep(2)
    raise AssertionError("no verified offer within the Compose startup deadline")


def run():
    from playwright.sync_api import expect, sync_playwright

    project = "kaponir-ci-" + uuid.uuid4().hex[:10]
    # The managed update renderer must preserve this operator-provided origin.
    public_origin = "https://proxy.example.invalid"
    environment = {**os.environ, "KAPONIR_PUBLIC_URL": public_origin}
    with tempfile.TemporaryDirectory() as tmp:
        checkout = Path(tmp)
        for f in ("compose.yaml", "compose.community.yaml", "scripts/community-compose-update.py",
                  "scripts/community-update-agent.py"):
            (checkout / f).parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(ROOT / f, checkout / f)
        shutil.copytree(ROOT / "deploy/managed", checkout / "deploy/managed",
                        ignore=shutil.ignore_patterns(".env", "__pycache__"))
        public_pins = checkout / "deploy/managed/pins/.env"
        documents = checkout / "documents"
        documents.mkdir()
        (documents / "fixture.txt").write_text("input fixture\n")

        def dc(*args, capture=False):
            return subprocess.check_output(["docker", "compose", "-p", project, *args], cwd=checkout, env=environment,
                                           text=True, stderr=subprocess.PIPE if capture else None).strip()

        def token():
            return dc("exec", "-T", "kaponir", "cat", "/data/compose-api-token", capture=True)

        def mount_identity():
            result = {}
            for role in ("kaponir", "worker", "update-agent"):
                cid = dc("ps", "-q", role)
                mounts = json.loads(subprocess.check_output(
                    ["docker", "inspect", "--format", "{{json .Mounts}}", cid], text=True))
                result[role] = {m["Destination"]: (m["Type"], m["Source"], m.get("Name"), m["RW"])
                                for m in mounts}
            assert result["worker"]["/inputs"] == result["update-agent"]["/inputs"]
            assert result["worker"]["/inputs"] == ("bind", str(documents), None, False)
            assert result["worker"]["/data"] == result["kaponir"]["/data"]
            assert "/var/run/docker.sock" not in result["worker"] and "/var/run/docker.sock" not in result["kaponir"]
            return result

        def status(check=False):
            url = "http://127.0.0.1:8787/api/v1/ui/updates"
            req = urllib.request.Request(
                url + ("/check" if check else ""), data=b"{}" if check else None,
                headers={"Authorization": "Bearer " + credential, "Content-Type": "application/json"})
            with urllib.request.urlopen(req, timeout=5) as response:
                return json.load(response)

        try:
            # A fresh checkout has no .env, credentials or updater state.
            dc("up", "-d", "--wait", "--wait-timeout", "240")
            credential = token()
            assert len(credential) == 64 and status()["agent_connected"]
            for service in ("kaponir", "update-agent"):
                assert dc("exec", "-T", service, "printenv", "KAPONIR_PUBLIC_URL") == public_origin
            print("PASS default Compose paired automatically on first boot", flush=True)
            dc("down", "-v")
            public_pins.write_text(PINS)
            dc("up", "-d", "--wait", "--wait-timeout", "240")
            credential = token()
            assert status()["agent_connected"] and status()["installed"] == BASE
            original_mounts = mount_identity()
            dc("exec", "-T", "kaponir", "python3", "-c",
               "from pathlib import Path; Path('/data/ci-persistence').write_text('data fixture')")
            dc("exec", "-T", "worker", "python3", "-c",
               "from pathlib import Path; Path('/models/ci-persistence').write_text('model fixture')")
            def assert_persistence():
                assert mount_identity() == original_mounts
                assert dc("exec", "-T", "kaponir", "cat", "/data/ci-persistence") == "data fixture"
                assert dc("exec", "-T", "worker", "cat", "/models/ci-persistence") == "model fixture"
                assert dc("exec", "-T", "worker", "cat", "/inputs/fixture.txt") == "input fixture"
                assert token() == credential
            version = wait_for_offer(status, lambda: status(check=True))
            with sync_playwright() as pw:
                browser = pw.chromium.launch(executable_path=os.environ.get("CHROMIUM_PATH"))
                page = browser.new_page(locale="ru")
                page.goto("http://127.0.0.1:8787/ui/#admin")
                page.locator("#auth-token").fill(credential)
                page.locator("#auth-form button[type=submit]").click()
                sidebar = page.locator("#sidebar-update")
                # Never drive a check by clicking the dual-purpose install button.
                expect(sidebar).to_have_text("Обновить до v" + version, timeout=45000)
                expect(sidebar).to_be_enabled()
                sidebar.click()
                expect(page.locator("#update-installed")).to_have_text("v" + version, timeout=300000)
                browser.close()
            for _ in range(60):
                s = status()
                if s.get("agent_connected") and (s.get("operation") or {}).get("phase") == "succeeded":
                    break
                time.sleep(2)
            else:
                raise AssertionError("missing successful transaction and agent heartbeat")
            assert dc("exec", "-T", "kaponir", "printenv", "KAPONIR_PUBLIC_URL") == public_origin
            assert public_pins.read_text() != PINS
            resolved = json.loads(dc("config", "--format", "json"))
            for service in ("kaponir", "worker"):
                ref = resolved["services"][service]["image"]
                assert ref in public_pins.read_text()
                assert dc("exec", "-T", service, "kaponir", "--version") == "kaponir " + version
            assert_persistence()
            dc("down")
            dc("up", "-d", "--wait", "--wait-timeout", "240")
            assert_persistence()
            assert token() == credential and status()["installed"] == version and status()["agent_connected"]
            print(f"PASS signed sidebar update from v{BASE} to v{version}, both services and cold restart", flush=True)
        finally:
            # This disposable project owns all its test-only volumes and containers.
            subprocess.run(["docker", "compose", "-p", project, "logs", "--tail", "30", "update-agent"],
                           cwd=checkout, env=environment, check=False)
            dc("down", "-v", "--remove-orphans")
            backups = subprocess.check_output(["docker", "volume", "ls", "-q", "--filter",
                "label=io.kaponir.project=" + project, "--filter", "label=io.kaponir.update-backup"],
                text=True).splitlines()
            if backups:
                subprocess.run(["docker", "volume", "rm", *backups], check=True)


if __name__ == "__main__":
    run()
