"""Opt-in real WebExtensions alarms and Native Messaging with a local TLS fixture.

python3 test/live_presence.py chromium /path/to/chrome-for-testing
python3 test/live_presence.py firefox /usr/bin/firefox
"""
import argparse
import http.server
import json
import secrets
import ssl
import subprocess
import tempfile
import threading
import uuid
from contextlib import ExitStack
from pathlib import Path

from live_browser import Chromium, Firefox, build, chat, find_options, save, wait
from live_clients import BASE, CLI


def exercise(family, binary):
    with tempfile.TemporaryDirectory() as temp, ExitStack() as cleanup:
        home = Path(temp)
        certificate = home / "local.crt"
        private = home / "local.key"
        subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
                        "-keyout", private, "-out", certificate, "-subj", "/CN=localhost", "-addext",
                        "subjectAltName=IP:127.0.0.1"], check=True, capture_output=True)
        token = f"kc.{uuid.uuid4()}.{uuid.uuid4()}.{secrets.token_hex(32)}"
        key_file = home / "device"
        key_file.touch(mode=0o600)
        key_file.write_text(token)
        pulses = []

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_POST(self):
                if self.headers.get("Authorization") != "Bearer " + token:
                    self.send_error(401)
                    return
                body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                if self.path == "/api/v1/anonymize" and body["text"].startswith("kpn-test-"):
                    source = body["text"]
                    masked = "ANON_EMAIL_1"
                    reply = dict(session=body["session"], text=masked, uncertain=0,
                                 connect_clients=[family], connect_sites=["deepseek"],
                                 replacements=[dict(start=0, end=len(source), token=masked, original=source)])
                elif self.path == "/api/v1/connect/presence":
                    if body["connect_client"] == "probe":
                        assert body.get("connect_adapters") == {} and "connect_runtime" not in body
                    else:
                        pulses.append(body)
                    reply = {"ok": True}
                else:
                    self.send_error(404)
                    return
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(json.dumps(reply).encode())

        tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        tls.load_cert_chain(certificate, private)
        service = cleanup.enter_context(http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler))
        service.socket = tls.wrap_socket(service.socket, server_side=True)
        threading.Thread(target=service.serve_forever, daemon=True).start()
        cleanup.callback(service.shutdown)
        # The existing disposable browser drivers pass BASE to their native hosts.
        BASE["NODE_EXTRA_CA_CERTS"] = str(certificate)
        cleanup.callback(BASE.pop, "NODE_EXTRA_CA_CERTS")
        env = dict(BASE, HOME=temp)
        origin = f"https://127.0.0.1:{service.server_port}"
        subprocess.run(["node", CLI, "setup", "--server", origin, "--key-file", key_file, "--yes"],
                       check=True, env=env, capture_output=True)
        page = cleanup.enter_context(chat("deepseek"))
        extension = build(family, home, {"deepseek": page})
        driver = Chromium if family == "chromium" else Firefox
        browser = driver(binary, home, extension)
        cleanup.callback(browser.close)
        if family == "firefox":
            wait(lambda: find_options(browser), "options")
        wait(lambda: browser.js("return !!document.querySelector('#sites input')"), "sites")
        extension_id = browser.js("return document.getElementById('command').textContent").split()[-1]
        for target in (["chrome", "chromium"] if family == "chromium" else ["firefox"]):
            subprocess.run(["node", CLI, "native-install", target, extension_id, "--yes"],
                           check=True, env=env, capture_output=True)
        if family == "firefox":
            browser.call("WebDriver:Refresh")
        else:
            browser.page.reload()
        wait(lambda: browser.js("return document.querySelector('input[value=native]')?.checked"), "native profile")
        browser.js("document.querySelector('#sites input[value=deepseek]').checked = true")
        assert "Проверка пройдена" in save(browser)
        # Let the actual browser alarm wake the extension, without faking time.
        wait(lambda: bool(pulses), "initial alarm", timeout=85)
        assert len(pulses) == 1 and pulses[0]["connect_runtime"] == "running"
        browser.js("document.getElementById('disconnect').click()")
        wait(lambda: len(pulses) >= 2, "explicit disconnect")
        assert pulses[1]["connect_runtime"] == "disabled"
        for body in pulses:
            assert body["session"] == "connect-presence" and body["connect_client"] == family
            assert set(body) == {"session", "connect_client", "connect_runtime", "connect_version", "connect_device"}
            assert set(body["connect_device"]) == {"source", "os"} and body["connect_device"]["source"] == "cli"
        print("PASS", family, "real alarm, native profile, disconnect, bounded telemetry", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("family", choices=("chromium", "firefox"))
    parser.add_argument("binary")
    args = parser.parse_args()
    exercise(args.family, args.binary)
