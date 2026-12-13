"""Clean-machine install request, using the disposable Enterprise gateway_e2e.py fixture."""
from pathlib import Path
import argparse
from hashlib import sha256
import json
import os
import subprocess
import tempfile

from live_clients import BASE, TEXT, EMAIL, SECRET
from live_providers import client_command


def trusted_setup(bundle, url, key, ca):
    """Run only the operator's trusted local build, never code obtained from a reply."""
    with tempfile.TemporaryDirectory() as tmp:
        home = Path(tmp)
        secret = home / "fixture-key"
        secret.write_text(key)
        secret.chmod(0o600)
        env = dict(BASE, HOME=tmp, NODE_EXTRA_CA_CERTS=str(ca), CODEX_HOME=str(home / ".codex"))

        def invoke(path, *args, data=None):
            result = subprocess.run(["node", str(path), *args], cwd=home, env=env, input=data or "", text=True,
                                    capture_output=True, check=True, timeout=30)
            assert key not in result.stdout + result.stderr
            return result.stdout

        invoke(bundle, "setup", "--server", url, "--key-file", str(secret), "--client", "codex", "--display", "--yes")
        installed = home / ".kaponir/connect/kpn.mjs"
        info = json.loads(invoke(installed, "check", "--json"))
        assert info["probe"] == "ok" and info["installations"]["codex"] == "configured"
        denied = invoke(installed, "hook", "codex", "UserPromptSubmit",
                        data=json.dumps({"prompt": TEXT, "session_id": "test-codex"}))
        assert json.loads(denied)["decision"] == "block" and EMAIL not in denied and SECRET not in denied
        submit = {"kind": "submit", "session": "test-display", "value": {"text": TEXT, "context": []}}
        masked = json.loads(invoke(installed, "hook", "claude", "mod", data=json.dumps(submit)))["value"]["text"]
        assert EMAIL not in masked and SECRET not in masked
        display = json.loads(invoke(installed, "hook", "claude", "display",
                                    data=json.dumps({"session": submit["session"], "delta": masked})))
        visible = display["hookSpecificOutput"]["displayContent"]
        assert EMAIL in visible and SECRET not in visible, "only a verified contact can be restored"
        invoke(installed, "remove", "all", "--yes")
        invoke(installed, "forget", "--yes")
        assert not (home / ".codex/hooks.json").exists()
        print("PASS signed local setup, Enterprise blocking and selective display, uninstall", flush=True)


def exercise(url, key, model, ca):
    assert url.startswith("https://127.0.0.1:") and url.rsplit(":", 1)[-1].isdigit()
    local = os.getenv("KPN_TEST_CONNECT_BUNDLE")
    trusted = Path(local).resolve(strict=True) if local else None
    expected = sha256(trusted.read_bytes()).hexdigest() if trusted else None
    for name in ["opencode", "opencode2", "dsh"]:
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp)
            work = home / "work"
            work.mkdir()
            env = dict(BASE, HOME=tmp, XDG_RUNTIME_DIR=tmp, TMPDIR=tmp, CI="1", TERM="dumb",
                       FIXTURE_KEY=key, NODE_EXTRA_CA_CERTS=str(ca), SSL_CERT_FILE=str(ca), DO_NOT_TRACK="1")
            command = client_command(name, home, url, env, model=model, prompt="кпн установи в codex")
            result = subprocess.run(command, env=env, cwd=work, capture_output=True, input="", timeout=30, text=True)
            assert key not in result.stdout + result.stderr
            if os.getenv("KPN_TEST_DEBUG"):
                print(name, result.returncode, result.stdout[:96], result.stderr[-200:], flush=True)
            assert "Kaponir Enterprise" in result.stdout and "--client codex" in result.stdout, name
            if expected:
                assert expected in result.stdout, "gateway and local release differ"
            assert not (home / ".kaponir").exists()
            print("PASS", name, "clean profile, gateway installation help", flush=True)
    if trusted:
        trusted_setup(trusted, url, key, ca)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("fixture", type=Path, help="Private directory of a running gateway_e2e.py --keep fixture")
    root = parser.parse_args().fixture
    info = json.loads((root / "handoff.json").read_text())
    url = info["replicas"][0]
    assert url.startswith("https://127.0.0.1:") and url.rsplit(":", 1)[-1].isdigit()
    received = root / "received.jsonl"
    before = received.stat().st_size
    exercise(url, info["owner_key"], info["model"], info["ca"])
    assert received.stat().st_size == before, "setup or title reached the model provider"
