"""Run real ACP v1 clients offline. See live_clients.py for the local server fixtures."""
from live_clients import CLI, EMAIL, SECRET, client_env, community, provider, setup
import argparse
import json
import os
from pathlib import Path
import queue
import subprocess
import tempfile
import threading


def exercise(name, api):
    with tempfile.TemporaryDirectory() as tmp, provider() as (url, log):
        home = Path(tmp)
        work = home / "workspace"
        work.mkdir()
        env = client_env(name, url, home, work / "empty")
        setup(home, api, env)
        if name == "claude":
            env["CLAUDE_CODE_EXECUTABLE"] = os.environ.get("KPN_TEST_CLAUDE", "claude")
            program = ["claude-agent-acp"]
        elif name == "copilot":
            program = [os.environ.get("KPN_TEST_COPILOT", "copilot"), "--acp", "--no-auto-update", "--model", "gpt-5.4"]
        elif name == "antigravity":
            program = [os.environ.get("KPN_TEST_ANTIGRAVITY", "agy"), "acp", "--disable-telemetry"]
        elif name == "codex":
            env["CODEX_PATH"] = os.environ.get("KPN_TEST_CODEX", "codex")
            program = ["codex-acp"]
        elif name in ("dsh", "opencode", "opencode2"):
            from live_providers import client_command
            env["FIXTURE_KEY"] = "synthetic"
            program = [client_command(name, home, url, env, "acp")[0], "acp"]
        else:
            raise ValueError("unconfigured test client")
        p = subprocess.Popen(["node", CLI, "acp", "--", *program], cwd=work, env=env,
                             stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, bufsize=1)
        replies = queue.Queue()
        parts = []

        def reader():
            for line in p.stdout:
                replies.put(json.loads(line))
            replies.put(None)

        def send(fields):
            p.stdin.write(json.dumps(dict(jsonrpc="2.0", **fields)) + "\n")
            p.stdin.flush()

        def call(n, method, params):
            send(dict(id=n, method=method, params=params))
            while True:
                obj = replies.get(timeout=25)
                assert obj, "closed RPC before " + method
                if "method" in obj:
                    if "id" in obj:
                        send(dict(id=obj["id"], error={"code": -32601, "message": "Unsupported"}))
                    else:
                        update = obj.get("params", {}).get("update", {})
                        if update.get("sessionUpdate") == "agent_message_chunk":
                            parts.append(update["content"].get("text", ""))
                    continue
                if "error" in obj and os.environ.get("KPN_TEST_DEBUG"):
                    print(name, n, str(obj["error"]).replace(api[1], "hidden")[:360], "model calls",len(log))
                assert obj.get("id") == n and "error" not in obj, (method, obj.get("error", {}).get("code"))
                return obj["result"]

        worker = threading.Thread(target=reader, daemon=True)
        worker.start()
        try:
            call(1, "initialize", dict(protocolVersion=1, clientCapabilities={}))
            session = call(2, "session/new", dict(cwd=str(work), mcpServers=[]))
            if name == "dsh":
                call(10, "session/set_config_option", dict(sessionId=session["sessionId"], configId="model",
                                                         value='["fixture","test"]'))
            prompt = [dict(type="text", text="Write to " + EMAIL), dict(type="resource", resource={
                "text": "password: " + SECRET, "uri": "file:///should-not-be-opened.log", "mimeType": "text/plain"})]
            call(3, "session/prompt", dict(sessionId=session["sessionId"], prompt=prompt))
            wire = "".join(body for _, body in log)
            assert EMAIL not in wire and SECRET not in wire and "should-not-be-opened" not in wire
            assert "ANON_EMAIL_" in wire and "ANON_SECRET_" in wire and api[1] not in wire
            assert EMAIL in "".join(parts), "display was not restored"
            parts.clear()
            call(4, "session/prompt", dict(sessionId=session["sessionId"], prompt=[dict(type="text", text="Continue.")]))
            wire = "".join(body for _, body in log)
            assert EMAIL not in wire and SECRET not in wire and api[1] not in wire, "raw replay"
            assert EMAIL not in "".join(parts), "value from earlier turn unexpectedly restored"
            print("PASS ACP", name, "model calls", len(log), flush=True)
        finally:
            p.stdin.close()
            try:
                p.wait(4)
            except subprocess.TimeoutExpired:
                p.terminate()
                p.wait(5)
            worker.join(1)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--community", required=True)
    parser.add_argument("clients", nargs="+")
    args = parser.parse_args()
    failures = []
    with community(args.community) as service:
        for client in args.clients:
            try:
                exercise(client, service)
            except Exception as exc:
                failures.append((client, type(exc).__name__, str(exc)))
    if failures:
        raise SystemExit(str(failures))
