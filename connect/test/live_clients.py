"""Opt-in native client acceptance with private homes, localhost and synthetic values only."""
import argparse
from contextlib import contextmanager
import http.server
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import tempfile
import threading
import time

CLI = str(Path(__file__).resolve().parents[1] / "bin/kpn.mjs")
EMAIL = "ira@example.org"
SECRET = "Synthetic-Private-42!"
CLEAN = "Read the local test.log file."
TEXT = f"Write to {EMAIL}.\npassword: {SECRET}"
BASE = {k: os.environ[k] for k in ("PATH", "LANG", "SYSTEMROOT") if k in os.environ}


@contextmanager
def community(binary, upstream=None):
    with tempfile.TemporaryDirectory() as tmp:
        key = os.urandom(24).hex()
        env = dict(BASE, HOME=tmp, KAPONIR_HOME=tmp + "/service", KAPONIR_API_TOKEN=key)
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        subprocess.run([binary, "init"], env=env, check=True, capture_output=True)
        url = upstream or "http://127.0.0.1:1"
        p = subprocess.Popen([binary, "serve", "--listen", f"127.0.0.1:{port}",
                              "--anthropic-upstream", url, "--openai-upstream", url],
                             env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            for _ in range(200):
                if p.poll() is not None:
                    raise RuntimeError("Community failed to start")
                try:
                    with socket.create_connection(("127.0.0.1", port), .2):
                        break
                except OSError:
                    time.sleep(.1)
            else:
                raise RuntimeError("Community start timeout")
            yield f"http://127.0.0.1:{port}", key
        finally:
            p.terminate()
            p.wait(10)


@contextmanager
def provider(tool=None):
    captured = []

    class Recorder(http.server.BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def reply(self, data, kind="application/json"):
            raw = (data if isinstance(data, str) else json.dumps(data)).encode()
            self.send_response(200)
            self.send_header("Content-Type", kind)
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)

        def do_GET(self):
            self.reply({"data": [], "models": []})

        def do_POST(self):
            path = self.path.split("?")[0]
            raw = self.rfile.read(int(self.headers.get("Content-Length", "0"))).decode()
            request = json.loads(raw)
            target = (tool[0] if tool else None) if isinstance(tool, list) else tool
            first = target and not any(p == path and json.loads(data).get("tools") for p, data in captured)
            if path.endswith("/chat/completions") and not request.get("tools"):
                first = False
            captured.append((path, raw))
            answer = "Reply to ANON_EMAIL_1."
            if path.endswith("/count_tokens"):
                return self.reply({"input_tokens": 30})
            if path.endswith((":streamGenerateContent", ":generateContent")):
                parts = [{"functionCall": {"name": "read_file", "args": {"Path": str(target)}}}] if first else [{"text": answer}]
                result = {"candidates": [{"content": {"role": "model", "parts": parts}, "index": 0, "finishReason": "STOP"}],
                          "usageMetadata": {"promptTokenCount": 1, "candidatesTokenCount": 1, "totalTokenCount": 2},
                          "modelVersion": "gemini-3.1-pro-preview"}
                if path.endswith(":streamGenerateContent"):
                    return self.reply("data: " + json.dumps(result) + "\n\n", "text/event-stream")
                return self.reply(result)
            if path.endswith("/messages"):
                msg = dict(id="msg_888", type="message", role="assistant", model="claude-sonnet-4-6", content=[],
                           stop_reason=None, stop_sequence=None, usage={"input_tokens": 5, "output_tokens": 0})
                if not json.loads(raw).get("stream"):
                    msg.update(content=[{"type": "text", "text": answer}], stop_reason="end_turn")
                    return self.reply(msg)
                block = dict(type="tool_use", id="toolu_03", name="Read", input={}) if first else dict(type="text", text="")
                delta = (dict(type="input_json_delta", partial_json=json.dumps({"file_path": str(target)}))
                         if first else dict(type="text_delta", text=answer))
                events = [dict(type="message_start", message=msg),
                          dict(type="content_block_start", index=0, content_block=block),
                          dict(type="content_block_delta", index=0, delta=delta),
                          dict(type="content_block_stop", index=0),
                          dict(type="message_delta", delta=dict(stop_reason="tool_use" if first else "end_turn",
                                                                stop_sequence=None), usage=dict(output_tokens=1)),
                          dict(type="message_stop")]
            elif path.endswith("/responses"):
                item = dict(type="message", id="msg_001", role="assistant", status="completed",
                            content=[{"type": "output_text", "text": answer, "annotations": []}])
                if first:
                    names = [t.get("name") for t in request.get("tools", [])]
                    if os.environ.get("KPN_TEST_DEBUG"):
                        print("fixture tool choices", names[:24], flush=True)
                    name, args = ("view", {"path": str(target)}) if "view" in names else (
                        "exec_command", {"cmd": "cat test.log"})
                    item = dict(type="function_call", id="fc_1", call_id="call_1", name=name,
                                arguments=json.dumps(args))
                events = [dict(type="response.created", response=dict(id="resp_1", status="in_progress", output=[])),
                          dict(type="response.output_item.added", output_index=0,
                               item=dict(item, arguments="") if first else dict(item, content=[]))]
                if not first:
                    events.append(dict(type="response.output_text.delta", item_id="msg_001",
                                       output_index=0, content_index=0, delta=answer))
                events.extend([dict(type="response.output_item.done", output_index=0, item=item),
                               dict(type="response.completed", response=dict(id="resp_1", status="completed",
                                    output=[item], usage=dict(input_tokens=1, output_tokens=1, total_tokens=2)))])
            elif path.endswith("/chat/completions"):
                msg = dict(role="assistant", content=answer)
                obj = dict(id="chatcmpl-1", model="test", created=100, object="chat.completion")
                if not json.loads(raw).get("stream"):
                    return self.reply(dict(obj, choices=[dict(index=0, message=msg, finish_reason="stop")]))
                obj["object"] = "chat.completion.chunk"
                if first:
                    read = next(t["function"] for t in request["tools"] if t.get("function", {}).get("name") == "read")
                    arg = read["parameters"]["required"][0]
                    call = dict(name="read", arguments=json.dumps({arg: str(target)}))
                    msg = dict(role="assistant", tool_calls=[dict(index=0, id="call_1", type="function", function=call)])
                chunks = [dict(obj, choices=[dict(index=0, delta=msg, finish_reason=None)]),
                          dict(obj, choices=[dict(index=0, delta={}, finish_reason="tool_calls" if first else "stop")])]
                return self.reply("".join("data: " + json.dumps(c) + "\n\n" for c in chunks)
                                  + "data: [DONE]\n\n", "text/event-stream")
            else:
                return self.send_error(404)
            self.reply("".join("event: " + e["type"] + "\ndata: " + json.dumps(e) + "\n\n" for e in events),
                       "text/event-stream")

    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Recorder) as server:
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}", captured
        finally:
            server.shutdown()
            worker.join()


def client_env(client, url, home, tool):
    env = dict(BASE, HOME=str(home), TMPDIR=str(home), XDG_RUNTIME_DIR=str(home), CI="1", TERM="dumb", NO_BROWSER="1", DO_NOT_TRACK="1")
    if client == "claude":
        env.update(ANTHROPIC_BASE_URL=url, ANTHROPIC_API_KEY="synthetic", CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1",
                   CLAUDE_CONFIG_DIR=str(home / ".claude"), DISABLE_AUTOUPDATER="1", DISABLE_TELEMETRY="1",
                   CLAUDE_CODE_DISABLE_TERMINAL_TITLE="1", CLAUDE_CODE_DISABLE_FEEDBACK_SURVEY="1")
    elif client == "copilot":
        env.update(COPILOT_PROVIDER_TYPE="openai", COPILOT_PROVIDER_BASE_URL=url + "/v1",
                   COPILOT_PROVIDER_WIRE_API="responses", COPILOT_PROVIDER_API_KEY="synthetic",
                   COPILOT_TELEMETRY_DISABLED="true", COPILOT_OFFLINE="true", COPILOT_HOME=str(home / ".copilot"))
    elif client == "antigravity":
        cfg = home / ".gemini" / "antigravity-cli"
        cfg.mkdir(parents=True)
        settings = dict(modelProvider="gemini", agentMode="", toolPermission="request-review",
                        permissions=dict(allow=[f"read_file({tool})"]), historySize=0)
        (cfg / "settings.json").write_text(json.dumps(settings))
        env.update(GEMINI_TELEMETRY_ENABLED="false", GEMINI_API_KEY="synthetic", GOOGLE_GEMINI_BASE_URL=url)
    elif client == "codex":
        cfg = home / ".codex"
        cfg.mkdir()
        env.update(CODEX_HOME=str(cfg), SYNTH_MODEL="synthetic", RUST_LOG="error", OPENAI_BASE_URL=url + "/v1")
        (cfg / "config.toml").write_text(f"""
model_provider = "synthetic"
model = "gpt-5.4"
sandbox_mode = "read-only"
check_for_update_on_startup = false
[analytics]
enabled = false
[features]
hooks = true
[model_providers.synthetic]
name = "Synthetic"
base_url = "{url}/v1"
env_key = "SYNTH_MODEL"
wire_api = "responses"
request_max_retries = 0
stream_max_retries = 0
supports_websockets = false
""")
    return env


def invoke(client, home, env, work, prompt, tool):
    binary = os.environ.get("KPN_TEST_" + client.upper(), client if client != "antigravity" else "agy")
    flags = {
        "claude": ["-p", "--tools", "Read" if tool else "", "--model", "claude-sonnet-4-6"],
        "copilot": [*(["--allow-tool=view"] if tool else []), "--model", "gpt-5.4", "--disable-client-telemetry", "--no-color", "--no-auto-update", "-p", prompt],
        "antigravity": ["--print-timeout", "12s", "-p", prompt],
        # Only the new, isolated fixture home contains hooks. No persistent trust is granted.
        "codex": ["exec", "--sandbox", "read-only", "--skip-git-repo-check", "--ephemeral", "--dangerously-bypass-hook-trust", "-"]
    }
    return subprocess.run([binary, *flags[client]], cwd=work, env=env, text=True, capture_output=True,
                          input=prompt if client in ["claude", "codex"] else "", timeout=45)


def setup(home, service, env, *clients):
    server, token = service
    key = home / "fixture-key"
    key.write_text(token)
    key.chmod(0o600)
    subprocess.run(["node", CLI, "setup", "--server", server, "--key-file", str(key), "--display", "--yes"],
                   check=True, env=env, capture_output=True)
    if clients:
        subprocess.run(["node", CLI, "install", *clients, "--yes"], check=True, env=env, capture_output=True)


def accept(service, client, mode):
    with tempfile.TemporaryDirectory() as tmp:
        home = Path(tmp)
        work = home / "work"
        work.mkdir()
        tool = work / "test.log"
        tool.write_text(TEXT)
        with provider(tool if mode == "tool" else None) as (url, log):
            env = client_env(client, url, home, tool)
            setup(home, service, env, client)
            if mode == "revoked":
                (home / "fixture-key").write_text("revoked")
            prompt = TEXT if mode in ("prompt", "revoked") else CLEAN
            r = invoke(client, home, env, work, prompt, mode == "tool")
            payload = "".join(raw for _, raw in log)
            print(client, mode, "exit", r.returncode, "calls", len(log), "masked", "ANON_" in payload,
                  "display", EMAIL in r.stdout, flush=True)
            if os.environ.get("KPN_TEST_DEBUG"):
                print(r.stderr[-400:], r.stdout[:240], [p for p, _ in log])
            assert EMAIL not in payload and SECRET not in payload and service[1] not in payload, "unmasked data"
            if mode == "revoked" or (mode == "prompt" and client in ("antigravity", "codex")):
                assert not payload or ("Kaponir" in payload and client == "copilot"), "expected a block"
            elif mode == "clean":
                assert log and r.returncode == 0, "clean prompt missing"
            else:
                assert "ANON_EMAIL_" in payload and "ANON_SECRET_" in payload, "expected substitutions"
                if client == "claude" and mode == "prompt":
                    assert EMAIL in r.stdout, "missing display restoration"
                    for f in (home / ".claude").rglob("*.jsonl"):
                        assert EMAIL not in f.read_text(), "raw text in Claude transcript"


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--community", default=shutil.which("kaponir"))
    parser.add_argument("--modes", default="prompt,clean,revoked")
    parser.add_argument("clients", nargs="+")
    args = parser.parse_args()
    failures = []
    with community(args.community) as api:
        for name in args.clients:
            for mode in args.modes.split(","):
                try:
                    accept(api, name, mode)
                except Exception as exc:
                    failures.append((name, mode, str(exc)))
    if failures:
        raise SystemExit(str(failures))
