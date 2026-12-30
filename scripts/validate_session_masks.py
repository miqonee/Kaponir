"""Run with the Community CLI path. Uses an isolated vault and loopback HTTP only."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.request import Request, urlopen

from session_provider_fixture import session_reply
from validate_console import free_port, wait_for


class Fixture(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def send_json(self, body):
        data = json.dumps(body).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        self.send_json({"data": [{"id": "fixture"}]})

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if self.path == "/analysis":
            _, reply = session_reply(body, masks=self.server.masks)
            content = json.dumps(reply)
        else:
            self.server.sent.append(body["messages"][-1]["content"])
            content = "Done."
        self.send_json({"choices": [{"index": 0, "finish_reason": "stop",
                                     "message": {"role": "assistant", "content": content}}]})


def check(binary, text, kind, expected, masks, *, manual=False, full=False, count=1,
          tail=None, rule=False, reject=False, rollback=False):
    with tempfile.TemporaryDirectory() as home, ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server:
        server.sent = []
        server.masks = {value: kind for value in masks}
        threading.Thread(target=server.serve_forever, daemon=True).start()
        upstream = f"http://127.0.0.1:{server.server_port}"
        addr = f"127.0.0.1:{free_port()}"
        cli = [binary, "--home", home]
        env = {k: v for k, v in os.environ.items() if not k.startswith("KAPONIR_")}

        def api(path, body=None, method=None):
            data = None if body is None else json.dumps(body).encode()
            request = Request("http://" + addr + path, data=data, method=method, headers={
                "Content-Type": "application/json", "X-Kaponir-Session": "occurrence-fixture"})
            with urlopen(request, timeout=15) as result:
                return json.load(result)

        def chat(message):
            api("/v1/chat/completions", dict(model="fixture", messages=[dict(role="user", content=message)]))
            return server.sent[-1]

        subprocess.run(cli + ["init"], check=True, env=env, capture_output=True)
        proc = subprocess.Popen(cli + ["serve", "--listen", addr, "--openai-upstream", upstream],
                                env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            wait_for(lambda: api("/api/v1/ui/info"))
            api("/api/v1/connections", dict(kind="openai", name="Fixture", base_url=upstream,
                api_key="fixture", pool=True, models=["fixture"], auto_models=False))
            if rule:
                api("/api/v1/rules", dict(scope="global", rule=dict(
                    id="existing", kind=kind, action="mask", value="bellanor")))
            settings = api("/api/v1/ui/analysis")["settings"]
            settings.update(provider="api", enabled=True, model="fixture", url=upstream+"/analysis",
                            auto_review=not manual, background=not manual, auto_apply=True,
                            session_context="full" if full else "protected")
            api("/api/v1/ui/analysis", dict(settings=settings, key="fixture"), "PUT")
            wire = chat(text)
            if manual:
                api("/api/v1/ui/discover/sessions", dict(use_s1=False, remember=True))
                initial, = api("/api/v1/ui/review?status=pending")["items"]
                snapshot = api("/api/v1/ui/review/selection", dict(status="pending"))["snapshot"]
                api("/api/v1/ui/analysis/sessions", dict(revision=api("/api/v1/ui/analysis")["revision"]))
            job = wait_for(lambda: next((job for job in api("/api/v1/ui/jobs?family=learning")["jobs"]
                                         if job["state"] in ("failed", "succeeded")), None))
            assert job["state"] == "succeeded" and job["extracted"] == count, job
            queue = "/api/v1/ui/review?status=pending&compact=true"
            rows = api(queue)
            assert (rows["pending"], rows["total"], rows["record_count"]) == (1, 1, count), rows
            item, = rows["items"]
            assert item["value"] == expected and item["detector_match"]["extension"] == bool(tail), item
            assert len(item.get("occurrence_keys", [item["key"]])) == count
            linked = item["detector_match"].get("key")
            if manual or kind == "PATH":
                assert linked, item
            if linked:
                # Direct links and selections made before analysis must retain their
                # original scope. They must not count twice in the general queue.
                a, b = (item["detector_match"][k] for k in ("start", "end"))
                original = initial["value"] if manual else text.encode()[a:b].decode()
                for query in ["pending&keys=" + linked, "all&keys=" + linked] + (
                        ["selection&snapshot=" + snapshot, "pending&snapshot=" + snapshot] if manual else []):
                    direct = api("/api/v1/ui/review?status=" + query)
                    assert direct["pending"] == 1 and direct["total"] == 1, direct
                    saved, = direct["items"]
                    assert (saved["key"], saved["value"]) == (linked, original), saved
                assert api(queue + "&source=detector")["record_count"] == count
            if tail:
                assert tail in wire and api("/api/v1/ui/mask", {"text": text})["text"] == wire
                action = "reject" if reject else "accept-proposal"
                api(f"/api/v1/ui/review/learning/{item['id']}/{action}",
                    dict(expected_excerpt=item["excerpt_id"], proposal_id=item["proposal"]["id"]))
                if reject and linked:
                    reopened, = api(queue)["items"]
                    assert (reopened["key"], reopened["value"]) == (linked, original)
                    assert api("/api/v1/ui/mask", {"text": text})["text"] == wire
                    print("PASS", kind, "reject and reopen original")
                    return
                assert api(queue)["record_count"] == 0
                history = api("/api/v1/ui/review?status=history")
                assert history["pending"] == 0
                if linked:
                    assert any(r["key"] == linked and r["state"] == "covered" for r in history["items"])
                if rollback:
                    assert linked and tail not in api("/api/v1/ui/mask", {"text": text})["text"]
                    assert api(f"/api/v1/ui/learning/{item['id']}/rollback", {})["state"] == "rolled_back"
                    # The rollback belongs to one occurrence. Other occurrences
                    # which lost rule coverage must keep their own proposals.
                    reopened = api(queue)
                    assert reopened["record_count"] == count, reopened
                    assert any(r["key"] == linked and r["value"] == original for r in reopened["items"])
                    assert api("/api/v1/ui/review?status=proposals")["record_count"] == count - 1
                    assert api("/api/v1/ui/review?status=history")["pending"] == reopened["pending"]
                    assert api("/api/v1/ui/mask", {"text": text})["text"] == wire
                    print("PASS", kind, "rollback and reopen original")
                    return
                after = chat("Again. " + text)
                if reject:
                    assert after == "Again. " + wire
                else:
                    assert tail not in after and after.count("ANON_"+kind+"_") == count, after
            print("PASS", kind, "manual" if manual else "background", count,
                  "reject" if reject else "extend" if tail else "exact")
        finally:
            proc.terminate()
            proc.wait(timeout=10)
            server.shutdown()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    binary = parser.parse_args().binary.resolve()
    path = "/srv/zorgbilling/releases"
    secret = "FrostedSecret9028"
    whole = secret + ";Zebra4092"
    check(binary, "Deploy " + path, "PATH", "zorgbilling", ["[K1]"])
    check(binary, "Deploy " + path + "\nCopy " + path, "PATH", "zorgbilling", ["zorgbilling"], full=True, count=2)
    check(binary, "Deploy " + path, "PATH", path, [path, "zorgbilling"], full=True, tail="/releases")
    check(binary, "Deploy " + path + "\nCopy " + path, "PATH", path,
          ["/srv/[K1]/releases", "[K1]"], count=2, tail="/releases")
    check(binary, "Deploy " + path, "PATH", path, [path], full=True, tail="/releases", reject=True)
    check(binary, "Deploy " + path, "PATH", path, [path], full=True, tail="/releases", rollback=True)
    check(binary, "Повтор " + path + "\nCopy " + path, "PATH", path,
          ["/srv/[K1]/releases"], count=2, tail="/releases", rollback=True)
    check(binary, "Test password: " + whole, "SECRET", whole, ["[K1];Zebra4092"], tail="Zebra4092")
    check(binary, "Test password: " + whole, "SECRET", whole, [whole, secret], full=True, tail="Zebra4092", reject=True)
    check(binary, "Use bellanor violet", "CUSTOM", "bellanor violet", ["[K1] violet"], rule=True, tail="violet")
    check(binary, "Project: Cedar Velvet", "PROJ", "Cedar Velvet", ["Cedar Velvet"], manual=True)
    check(binary, "Project: Cedar Velvet / Aurora", "PROJ", "Cedar Velvet / Aurora",
          ["Cedar Velvet", "Cedar Velvet / Aurora"], manual=True, tail="Aurora")
