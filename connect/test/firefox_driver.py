"""Small Marionette client for an unsigned, temporary test extension in a throw-away profile."""
import json
import os
from pathlib import Path
import socket
import subprocess
import time
import zipfile

from live_clients import BASE


class Firefox:
    def __init__(self, binary, home, extension):
        profile = home / "profile"
        profile.mkdir()
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            port = s.getsockname()[1]
        prefs = {
            "marionette.port": port, "browser.shell.checkDefaultBrowser": False,
            "browser.startup.homepage": "about:blank", "browser.startup.page": 0,
            "browser.aboutwelcome.enabled": False, "browser.startup.firstrunSkipsHomepage": True,
            "datareporting.policy.dataSubmissionEnabled": False,
            "extensions.update.enabled": False, "app.update.auto": False,
            "network.captive-portal-service.enabled": False, "network.connectivity-service.enabled": False,
        }
        (profile / "user.js").write_text("".join(
            f'user_pref("{name}", {json.dumps(value)});\n' for name, value in prefs.items()
        ))
        package = home / "fixture.xpi"
        with zipfile.ZipFile(package, "w", compression=zipfile.ZIP_DEFLATED) as archive:
            for path in extension.rglob("*"):
                if path.is_file():
                    archive.write(path, path.relative_to(extension))
        # Firefox 162 requires Marionette to opt in to driving moz-extension
        # pages, including the options page in this temporary test profile.
        env = dict(BASE, HOME=str(home), MOZ_HEADLESS="1", MOZ_REMOTE_ALLOW_SYSTEM_ACCESS="1")
        self.process = subprocess.Popen([binary, "-headless", "-profile", str(profile), "-no-remote", "-marionette"],
                                        env=env, cwd=home,
                                        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            self.sequence = 0
            for _ in range(200):
                if self.process.poll() is not None:
                    raise RuntimeError("Firefox exited")
                try:
                    self.sock = socket.create_connection(("127.0.0.1", port), .25)
                    break
                except OSError:
                    time.sleep(.1)
            else:
                raise RuntimeError("Firefox startup timeout")
            self.sock.settimeout(30)
            self.stream = self.sock.makefile("rb")
            assert self.read()["marionetteProtocol"] == 3
            self.call("WebDriver:NewSession", capabilities={"alwaysMatch": {}})
            self.call("Addon:Install", path=str(package), temporary=True)
        except Exception:
            self.close()
            raise

    def close(self):
        if hasattr(self, "sock"):
            self.sock.close()
        self.process.terminate()
        try:
            self.process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait()

    def read(self):
        length = b""
        while len(length) < 12:
            ch = self.stream.read(1)
            if not ch:
                raise RuntimeError("Marionette closed")
            if ch == b":":
                return json.loads(self.stream.read(int(length)))
            length += ch
        raise RuntimeError("Bad Marionette frame")

    def call(self, name, **params):
        self.sequence += 1
        msg = json.dumps([0, self.sequence, name, params]).encode()
        self.sock.sendall(str(len(msg)).encode() + b":" + msg)
        kind, seq, err, result = self.read()
        assert kind == 1 and seq == self.sequence
        if err:
            raise RuntimeError(name + " " + err["message"][:550])
        return result.get("value", result) if isinstance(result, dict) else result

    def js(self, script, *args):
        return self.call("WebDriver:ExecuteScript", script=script, args=list(args), newSandbox=True,
                         sandbox=None, line=1, filename="fixture.js")

    def go(self, url):
        self.call("WebDriver:Navigate", url=url)

    def frame(self, index=None):
        if index is None:
            self.call("WebDriver:SwitchToFrame", id=None)
            return
        hosts = self.call("WebDriver:FindElements", using="css selector", value="[data-kaponir-host]")
        host = next(iter(hosts[index].values()))
        root = self.call("WebDriver:GetShadowRoot", id=host)
        iframe = self.call("WebDriver:FindElementFromShadowRoot", shadowRoot=next(iter(root.values())),
                           using="css selector", value="iframe")
        self.call("WebDriver:SwitchToFrame", element=next(iter(iframe.values())))
