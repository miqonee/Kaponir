"""Stop-phrase acceptance on loopback: browser, real vault restart, API, and v1."""
import argparse
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import threading
from urllib.error import HTTPError
from urllib.request import Request, urlopen

from playwright.sync_api import expect, sync_playwright
from validate_console import free_port, wait_for


def api(base, path, body=None, method=None, headers=None):
    data = None if body is None else json.dumps(body).encode()
    request_headers = {"Content-Type": "application/json"} if data else {}
    request_headers.update(headers or {})
    req = Request(base + path, data=data, method=method, headers=request_headers)
    try:
        r = urlopen(req, timeout=10)
    except HTTPError as error:
        r = error
    with r:
        content = r.read().decode() if "text/event-stream" in r.headers.get("content-type", "") else json.load(r)
        return r.code, r.headers, content


@contextmanager
def proxy(binary, home, upstream, env):
    port = free_port()
    base = f"http://127.0.0.1:{port}"
    with (home / "server.log").open("ab") as log:
        process = subprocess.Popen([binary, "--home", home, "serve", "--listen",
                                    f"127.0.0.1:{port}", "--openai-upstream", upstream,
                                    "--anthropic-upstream", upstream], env=env, stdout=log, stderr=log)
        try:
            wait_for(lambda: api(base, "/api/v1/ui/stop-phrases")[0] == 200)
            yield base
        finally:
            process.terminate()
            process.wait(timeout=10)


def check_title_receipts(base):
    """JSON and SSE retain ordinary titles, never replace them from log-only events."""
    for stream in (False, True):
        mode = "SSE" if stream else "JSON"
        headers = {"x-opencode-session-id": f"fixture-title-{mode.lower()}"}
        previous_tag = None
        for logged in (False, True):
            title = f"{mode} garden title " + ("logged" if logged else "normal")
            question = "тихий сад" if logged else "Open the weekly garden schedule."
            body = {"model":title, "stream":stream, "messages":[{
                "role":"user",
                "content":f"Here is the first message of the conversation:\n\n<message>\n{question}\n</message>\n\nReply with only the title.",
            }]}
            status, _, response = api(base, "/v1/chat/completions", body, headers=headers)
            assert status == 200
            if stream:
                assert title in response and "data: [DONE]" in response
            else:
                assert response["choices"][0]["message"]["content"] == title
            def finalized():
                traffic = api(base, "/api/v1/metrics")[2]["traffic"]
                if traffic["in_flight"] == 0 and traffic["events"][0]["request_kind"] == "session_title":
                    return traffic
            traffic = wait_for(finalized)
            event = traffic["events"][0]
            assert event["outcome"] == "ok" and event["sent"]
            assert event.get("stop_phrase", {}).get("action") == ("log" if logged else None)
            titles = traffic["session_titles"]
            if logged:
                assert event["session_id"] == previous_tag
                assert titles[previous_tag] == f"{mode} garden title normal"
                assert title not in titles.values()
                assert not event.get("inspector")
            else:
                previous_tag = event["session_id"]
                assert titles[previous_tag] == title
    return {"JSON garden title normal", "SSE garden title normal"}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--old-binary", type=Path)
    args = parser.parse_args()
    binary = args.binary.resolve()
    env = {key: value for key, value in os.environ.items() if not key.startswith("KAPONIR_")}
    requests = []

    class Provider(BaseHTTPRequestHandler):
        def do_POST(self):
            data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            requests.append(data)
            title = data["model"] if data["model"].startswith(("JSON garden title ", "SSE garden title ")) else "Fixture reply"
            self.send_response(200)
            if data.get("stream"):
                self.send_header("Content-Type", "text/event-stream")
                self.end_headers()
                chunk = {"choices":[{"index":0,"finish_reason":"stop","delta":{"content":title}}]}
                self.wfile.write(f"data: {json.dumps(chunk)}\n\ndata: [DONE]\n\n".encode())
            else:
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                payload = {"choices":[{"finish_reason":"stop","message":{"content":title,"function_call":None}}]}
                self.wfile.write(json.dumps(payload).encode())

        def log_message(self, *_):
            pass

    upstream = ThreadingHTTPServer(("127.0.0.1", 0), Provider)
    threading.Thread(target=upstream.serve_forever, daemon=True).start()
    url = f"http://127.0.0.1:{upstream.server_port}"
    try:
        with tempfile.TemporaryDirectory(prefix="kaponir-stop-check-") as tmp, sync_playwright() as pw:
            home = Path(tmp) / "source"
            subprocess.run([binary, "--home", home, "init"], env=env, check=True, capture_output=True)
            browser = pw.chromium.launch(executable_path=shutil.which("chromium"), args=["--no-sandbox"])
            with proxy(binary, home, url, env) as base:
                page = browser.new_page(locale="ru")
                page.goto(base + "/ui/#proxy")
                page.locator("#stop-phrases-add").click()
                page.get_by_label("Название правила").fill("Локальная проверка")
                page.get_by_label("Текст фразы").fill("тихий\nсад")
                page.get_by_label("Область проверки").select_option("system")
                expect(page.get_by_role("combobox", name="Действие", exact=True)).to_have_value("deny")
                page.locator("#stop-phrases-save").click()
                expect(page.locator("#stop-phrases-status")).to_have_text("Настройки сохранены")
                settings = api(base, "/api/v1/ui/stop-phrases")[2]
                assert settings["rules"][0]["phrase"] == "тихий\nсад"
                assert api(base, "/api/v1/ui/stop-phrases", {"revision":0,"rules":[]}, "PUT")[0] == 409
                for path, header, kind in [
                    ("/v1/chat/completions", "x-request-id", "completion"),
                    ("/v1/messages", "request-id", "completion"),
                    ("/v1/messages/count_tokens", "request-id", "count_tokens"),
                ]:
                    body = {"model":"fixture", "max_tokens":16, "stream":True,
                            "messages":[{"role":"system","content":"тихий сад"},{"role":"user","content":"Сводка"}]}
                    status, headers, error = api(base, path, body)
                    assert status == 403 and error["error"]["code"] == "policy_blocked"
                    assert "application/json" in headers["content-type"]
                    assert headers[header] == error["request_id"]
                    detail = api(base, "/api/v1/ui/events/" + headers[header])[2]
                    assert detail["request_kind"] == kind and not detail["sent"]
                    assert detail["stop_phrase"]["field"] == "system"
                    assert not detail.get("inspector") and "тихий сад" not in json.dumps(detail, ensure_ascii=False)
                assert requests == []
                with page.expect_response("**/api/v1/ui/config/export") as result:
                    page.locator("#config-export").click()
                assert result.value.headers.get("x-kaponir-stop-phrases-omitted") == "1"
                expect(page.locator("#config-status")).to_contain_text("Стоп-фразы не перенесены: 1")
                wire = page.locator("#config-json").input_value()
                assert json.loads(wire)["version"] == 1 and "stop_phrase_rules_omitted" not in wire
                assert "тихий" not in wire and "Локальная проверка" not in wire
                page.locator("#config-import").click()
                expect(page.locator("#config-status")).to_contain_text("Импорт не изменяет локальные стоп-фразы.")
                assert api(base, "/api/v1/ui/stop-phrases")[2] == settings
                if args.old_binary and args.old_binary.exists():
                    old = args.old_binary.resolve()
                    target = Path(tmp) / "target"
                    exported = Path(tmp) / "v1.json"
                    exported.write_text(wire, encoding="utf-8")
                    subprocess.run([old, "--home", target, "init"], check=True, capture_output=True, env=env)
                    subprocess.run([old, "--home", target, "config", "import", exported],
                                   check=True, capture_output=True, env=env)
                    print("Old CLI imported the unchanged v1 bundle from a source with an active stop phrase.")
                page.close()
            with proxy(binary, home, url, env) as base:
                page = browser.new_page(locale="en", viewport={"width":390,"height":844})
                page.goto(base + "/ui/#proxy")
                expect(page.get_by_label("Phrase text")).to_have_value("тихий\nсад")
                page.get_by_role("combobox", name="Action", exact=True).select_option("log")
                page.get_by_role("combobox", name="Scope", exact=True).select_option("all")
                page.locator("#stop-phrases-save").click()
                expect(page.locator("#stop-phrases-status")).to_have_text("Settings saved")
                updated = api(base, "/api/v1/ui/stop-phrases")[2]
                assert updated["rules"][0]["phrase"] == "тихий\nсад"
                status, _, success = api(base, "/v1/chat/completions", {"model":"fixture","messages":[
                    {"role":"user","content":"тихий сад\npassword: LocalFixture_4827!"}
                ]})
                assert status == 200 and success["choices"][0]["message"]["content"] == "Fixture reply"
                assert len(requests) == 1
                assert "LocalFixture_4827!" not in json.dumps(requests[0])
                entry = wait_for(lambda: next((r for r in api(base, "/api/v1/ui/events")[2]["events"]
                                               if r.get("stop_phrase", {}).get("action") == "log"), None))
                detail = api(base, f"/api/v1/ui/events/{entry['id']}")[2]
                assert detail["sent"] and detail["outcome"] == "ok" and not detail.get("inspector")
                assert "тихий сад" not in json.dumps(detail, ensure_ascii=False)
                titles = check_title_receipts(base)
                page.locator("#stop-phrases-list button").click()
                page.locator("#stop-phrases-save").click()
                wait_for(lambda: not api(base, "/api/v1/ui/stop-phrases")[2]["rules"])
            with proxy(binary, home, url, env) as base:
                persisted = api(base, "/api/v1/metrics")[2]["traffic"]["session_titles"]
                assert set(persisted.values()) == titles
            browser.close()
    finally:
        upstream.shutdown()
    print("Stop phrases: RU/EN, multiline restart, stale revision, deny/log, JSON/SSE title receipts, v1 export/import passed.")


if __name__ == "__main__":
    main()
