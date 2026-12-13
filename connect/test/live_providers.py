"""Native OpenCode 1, OpenCode 2 and DeepSeek Harness smoke tests with local synthetic providers."""
from live_clients import BASE, CLEAN, CLI, EMAIL, SECRET, TEXT, provider, community, setup
from pathlib import Path
import argparse
import json
import os
import shutil
import subprocess
import tempfile


def client_command(client, home, url, env, profile='headless', model='test', prompt=TEXT):
    binary = os.environ.get("KPN_TEST_" + client.upper(), client)
    if client == "dsh":
        subprocess.run([binary, profile, "--dump-config"], cwd=home, env=env, capture_output=True, check=True)
        patch = home / ".dsh/profiles" / profile / "cordis.patch.yml"
        patch.write_text(f"""
- id: llm-pi-ai
  config:
    providers:
      fixture:
        displayName: Synthetic
        apiKeyEnv: FIXTURE_KEY
        api: openai-completions
        baseURL: {url}/v1
        models:
          - id: {model}
            name: Test
            contextWindow: 131072
- id: agent-default-model
  config:
    provider: fixture
    model: {model}
""".strip() + "\n")
        return [binary, profile, prompt]
    cfg = home / ".config/opencode"
    cfg.mkdir(parents=True)
    provider = {"name": "Test", "env": ["FIXTURE_KEY"], "models": {model: {"name": "Test"}}}
    config = {"model": "fixture/" + model}
    env.update(OPENCODE_DISABLE_AUTOUPDATE="1", OPENCODE_DISABLE_MODELS_FETCH="1",
               OPENCODE_DISABLE_DEFAULT_PLUGINS="1", OPENCODE_DISABLE_SHARE="1")
    if client == "opencode":
        # Offline 1.x fixtures can supply the runtime that OpenCode normally installs.
        fixture = os.environ.get("KPN_TEST_OPENCODE_FIXTURE")
        if fixture:
            for name in ("package.json", "package-lock.json"):
                shutil.copyfile(Path(fixture) / name, cfg / name)
            shutil.copytree(Path(fixture) / "node_modules", cfg / "node_modules", symlinks=True)
        provider.update(npm="@ai-sdk/openai-compatible", options={"baseURL": url + "/v1"})
        config.update(provider={"fixture": provider}, enabled_providers=["fixture"], small_model="fixture/" + model)
    else:
        provider.update(package="@opencode/ai/providers/openai-compatible", settings={"baseURL": url + "/v1"})
        config["providers"] = {"fixture": provider}
    (cfg / "opencode.json").write_text(json.dumps(config))
    return [binary, "run", *(["--standalone"] if client == "opencode2" else []), "--model", "fixture/" + model, prompt]


def mixed_title(api, main_log, option, revoked=False):
    """Gateway primary, but a separate 1.x provider generates the background title."""
    with tempfile.TemporaryDirectory() as tmp, provider() as (url, titles):
        home = Path(tmp)
        work = home / "work"
        work.mkdir()
        env = dict(BASE, HOME=tmp, XDG_RUNTIME_DIR=tmp, CI="1", TERM="dumb",
                   FIXTURE_KEY=api[1], TITLE_KEY="synthetic", DO_NOT_TRACK="1")
        command = client_command("opencode", home, api[0], env)
        path = home / ".config/opencode/opencode.json"
        config = json.loads(path.read_text())
        config["provider"]["extra"] = {
            **config["provider"]["fixture"], "env": ["TITLE_KEY"], "options": {"baseURL": url + "/v1"}
        }
        config["enabled_providers"].append("extra")
        if option == "small_model":
            config["small_model"] = "extra/test"
        else:
            config["agent"] = {"title": {"model": "extra/test"}}
        path.write_text(json.dumps(config))
        setup(home, api, env, "opencode")
        if revoked:
            (home / "fixture-key").write_text("revoked")
        main_log.clear()
        result = subprocess.run(command, cwd=work, env=env, input="", capture_output=True, text=True, timeout=40)
        if revoked:
            assert not titles and not main_log, "unverified call after revocation"
        else:
            assert result.returncode == 0 and titles and main_log, "missing auxiliary route"
            for channel in [titles, main_log]:
                text = "".join(raw for _, raw in channel)
                assert all(x not in text for x in [EMAIL, SECRET, api[1]]), "unmasked auxiliary prompt"
                assert "ANON_EMAIL_" in text and "ANON_SECRET_" in text
        print("PASS opencode external title", option, "revoked" if revoked else "masked", flush=True)


def switch(client, home, work, api, external, env, command, first, log):
    """Resume the same thread after the selected provider's URL changes."""
    is_dsh = client == "dsh"
    config = home / (".dsh/profiles/headless/cordis.patch.yml" if is_dsh else ".config/opencode/opencode.json")
    previous = config.read_text()
    assert api[0] in previous
    config.write_text(previous.replace(api[0], external))
    env["FIXTURE_KEY"] = "synthetic"
    if is_dsh:
        session = next(e["sessionId"] for e in map(json.loads, first.stdout.splitlines()) if e.get("type") == "session")
        resume = [*command[:2], "--session-id", session]
    else:
        resume = [*command[:-1], "--continue"]
    log.clear()
    prompt = "Repeat the first request carefully."
    result = subprocess.run([*resume, prompt], cwd=work, env=env, text=True, input="", capture_output=True, timeout=40)
    payload = "".join(raw for _, raw in log)
    assert all(text not in payload for text in [EMAIL, SECRET, api[1]]), "original from gateway history"
    if is_dsh:
        # The final request is immutable. A new session is required if the saved
        # log contains originals that would be exposed to a different provider.
        assert not log and result.returncode != 0 and "unsafe_history" in result.stderr, "unverified resume"
        print("PASS dsh stopped immutable history before dispatch", flush=True)
    else:
        assert result.returncode == 0 and prompt in payload
        assert "ANON_EMAIL_" in payload and "ANON_SECRET_" in payload, "missing previous turn"
        print("PASS", client, "sanitized existing history before external resume", flush=True)


def run(client, api, url, mode, log, tool):
    with tempfile.TemporaryDirectory() as tmp:
        home = Path(tmp)
        work = home / "work"
        work.mkdir()
        target = api[0] if mode in ("gateway", "switch") else url
        env = dict(BASE, HOME=tmp, XDG_RUNTIME_DIR=tmp, CI="1", TERM="dumb",
                   FIXTURE_KEY=api[1] if mode in ("gateway", "switch") else "synthetic", DO_NOT_TRACK="1")
        tool.clear()
        if mode == "tool":
            tool.append(work / "test.log")
            tool[0].write_text(TEXT)
        command = client_command(client, home, target, env, prompt=CLEAN if tool else TEXT)
        if mode == "switch" and client == "dsh":
            command.insert(-1, "--json")
        setup(home, api, env)
        if mode != "baseline":
            subprocess.run(["node", CLI, "install", "opencode" if client == "opencode2" else client, "--yes", "--profile", "headless"],
                           env=env, cwd=work, check=True, capture_output=True)
        if mode in ("gateway", "revoked"):
            # Gateway calls must still work with an unavailable Connect credential.
            (home / "fixture-key").write_text("revoked")
        log.clear()
        try:
            result = subprocess.run(command, cwd=work, env=env, text=True, input="", capture_output=True, timeout=30)
        except subprocess.TimeoutExpired:
            if os.environ.get("KPN_TEST_DEBUG"):
                for path in home.glob(".local/share/opencode/log/*.log"):
                    lines = path.read_text().splitlines()
                    print("\n".join(line[:250].replace(api[1], "hidden") for line in lines[-15:]))
                print("captured calls", len(log), flush=True)
            raise RuntimeError("client timeout")
        payload = "".join(raw for _, raw in log)
        print(client, mode, "exit", result.returncode, "calls", len(log), "raw", EMAIL in payload,
              "masked", "ANON_EMAIL_" in payload, flush=True)
        if os.environ.get("KPN_TEST_DEBUG"):
            print("output", result.stdout[-200:], result.stderr[-490:], [p for p, _ in log], flush=True)
            for label, marker in [("test address",EMAIL),("test password",SECRET),("test key",api[1])]:
                if marker in payload:
                    pos = payload.index(marker)
                    print("found",label, payload[max(0,pos-92):pos+88].replace(api[1], "hidden"))
        if mode == "baseline":
            assert EMAIL in payload and SECRET in payload, "baseline not observed"
        elif mode == "revoked":
            assert not log, "traffic after revocation"
        else:
            assert EMAIL not in payload and SECRET not in payload and api[1] not in payload, "unmasked data"
            assert "ANON_EMAIL_" in payload and "ANON_SECRET_" in payload, "missing masks"
            assert result.returncode == 0, "client error"
            if mode == "switch":
                switch(client, home, work, api, url, env, command, result, log)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--community", required=True)
    parser.add_argument("--modes", default="baseline,external,gateway,revoked,switch,title")
    parser.add_argument("clients", nargs="+")
    args = parser.parse_args()
    failures = []
    tool = []
    with provider(tool) as (provider_url, records), community(args.community, provider_url) as service:
        for name in args.clients:
            for case in args.modes.split(","):
                try:
                    if case == "title":
                        if name == "opencode":
                            tool.clear()
                            mixed_title(service, records, "small_model")
                            mixed_title(service, records, "agent.title")
                            mixed_title(service, records, "agent.title", revoked=True)
                    else:
                        run(name, service, provider_url, case, records, tool)
                except Exception as exc:
                    failures.append((name, case, str(exc)))
    if failures:
        raise SystemExit(str(failures))
