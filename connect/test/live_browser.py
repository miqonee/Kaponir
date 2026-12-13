"""Test both extension builds against localhost-only test pages and a disposable Community instance.

Requires Python Playwright for Chrome for Testing. Standalone Firefox uses Marionette.
Never grants permissions to any public chat or reuses a personal browser profile.
"""
from contextlib import contextmanager, ExitStack
from pathlib import Path
import argparse
import http.server
import json
import os
import subprocess
import tempfile
import threading
import time

from live_clients import BASE, EMAIL, SECRET, TEXT, CLI, setup, community
from firefox_driver import Firefox


ROOT = Path(__file__).resolve().parents[1]
SITES = {
    "chatgpt": ("https://chatgpt.com", '<div contenteditable="true" id="prompt-textarea"></div>',
                'data-testid="send-button"', 'data-message-author-role="assistant"'),
    "claude": ("https://claude.ai", '<div class="ProseMirror" contenteditable="true"></div>',
               'aria-label="Send message"', 'class="font-claude-response"'),
    "deepseek": ("https://chat.deepseek.com", '<textarea id="chat-input"></textarea>',
                 'aria-label="Send" role="button"', 'class="ds-markdown"')
}


def fixture(name):
    _, editor, button, message = SITES[name]
    return ("""<!doctype html><html lang="ru"><head><meta charset="UTF-8">
<style>
body{font:16px/1.5 system-ui;max-width:720px;margin:48px auto;padding:24px;color:#182b2b}
form{margin-top:42px;border:1px solid #d9dedc;border-radius:24px;padding:8px}
article{padding:8px} button{position:absolute} p{white-space:pre-wrap}
[contenteditable],textarea{min-height:38px;width:90%;display:block}
</style></head><body>
<article @@message@@><p id="answer">Ready</p></article>
<form>@@editor@@<input type="file"><button type="button" @@button@@ disabled>Send</button></form>
<script>
const el = document.querySelector('[contenteditable],textarea')
const button = document.querySelector('button')
const answer = document.querySelector('#answer')
const read = () => 'value' in el ? el.value : Array.from(el.childNodes, n => n.textContent).join('\\n')
window.sent = []
window.events = []
for (const name of ['input','keydown','paste','beforeinput','change','message']) {
  window.addEventListener(name, e => events.push(String(e.data || '') + read()), true)
}
el.oninput = () => {button.disabled = !read()}
button.onclick = async () => {
  const text = read()
  sent.push(text)
  if ('value' in el) el.value = ''
  else el.replaceChildren()
  button.disabled = true
  await fetch('/send', {method:'POST', body:text})
  if (location.pathname === '/') {
    history.pushState({}, '', '/c/first')
    setTimeout(() => {
      const bubble = document.createElement('p')
      bubble.setAttribute('data-message-author-role','user')
      bubble.textContent = text
      document.querySelector('article').after(bubble)
    }, 170)
  }
  const out = text.match(/([A-Z0-9_]+_EMAIL_[a-zA-Z0-9]+)/)?.[0] || text
  answer.textContent = 'Reply to ' + out.slice(0, 5)
  setTimeout(() => answer.textContent += out.slice(5), 70)
  setTimeout(() => answer.textContent += '. Done.', 500)
}
</script></body></html>""".replace("@@editor@@", editor).replace("@@button@@", button)
            .replace("@@message@@", message)).encode()


@contextmanager
def chat(name):
    sent = []

    class Handler(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            if name == "claude":
                self.send_header("Content-Security-Policy", "frame-src 'self'; object-src 'none'; base-uri 'none'")
            self.end_headers()
            self.wfile.write(fixture(name))

        def do_POST(self):
            sent.append(self.rfile.read(int(self.headers.get("Content-Length"))).decode())
            self.send_response(200)
            self.end_headers()

        def log_message(self, *args):
            pass

    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            yield f"http://127.0.0.1:{server.server_port}", sent
        finally:
            server.shutdown()


def build(family, directory, pages):
    subprocess.run(["node", ROOT / "browser/build.mjs", directory], check=True, capture_output=True)
    ext = directory / family
    path = ext / "manifest.json"
    manifest = json.loads(path.read_text())
    # Test profile grants only loopback at startup, avoiding native permission dialogs.
    manifest["host_permissions"] = ["http://127.0.0.1/*"]
    manifest.pop("optional_host_permissions")
    manifest["web_accessible_resources"][0]["matches"] = manifest["host_permissions"]
    path.write_text(json.dumps(manifest))
    sites = ext / "sites.mjs"
    body = sites.read_text()
    for name, (url, _) in pages.items():
        body = body.replace(SITES[name][0], url)
    sites.write_text(body)
    return ext


def wait(fn, label, timeout=12):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if fn():
            return
        time.sleep(.08)
    raise RuntimeError(label + " timeout")


class Chromium:
    def __init__(self, binary, home, extension):
        from playwright.sync_api import sync_playwright
        self.runner = sync_playwright().start()
        self.ctx = self.runner.chromium.launch_persistent_context(
            home / ".config/google-chrome", executable_path=binary, headless=True, env=dict(BASE, HOME=str(home)),
            ignore_default_args=["--disable-extensions"], args=[
                "--disable-extensions-except=" + str(extension), "--load-extension=" + str(extension)]
        )
        self.page = self.ctx.pages[0]
        if os.environ.get("KPN_TEST_DEBUG"):
            self.ctx.on("console", lambda m: print("Console", m.text[:120]) if m.type == "error" else None)
            self.ctx.on("weberror", lambda err: print("extension error", str(err.error)[:180]))
        wait(self.find_options, "options page")
        self.active = self.page

    def find_options(self):
        self.page.wait_for_timeout(50)
        for page in self.ctx.pages:
            if page.url.startswith("chrome-extension://") and page.url.endswith("options.html"):
                self.page = page
                return True

    def close(self):
        self.ctx.close()
        self.runner.stop()

    def js(self, script, *args):
        return self.active.evaluate("args => (function() {" + script + "}).apply(null,args)", list(args))

    def go(self, url):
        self.page = self.ctx.new_page()
        self.active = self.page
        self.page.goto(url)

    def frame(self, index=None):
        self.active = self.page if index is None else self.page.main_frame.child_frames[index]


def find_options(browser):
    for handle in browser.call("WebDriver:GetWindowHandles"):
        browser.call("WebDriver:SwitchToWindow", handle=handle)
        if browser.call("WebDriver:GetCurrentURL").endswith("/options.html"):
            return True


def save(browser):
    if isinstance(browser, Firefox):
        elem = browser.call("WebDriver:FindElement", using="css selector", value="#save")
        browser.call("WebDriver:ElementClick", id=next(iter(elem.values())))
    else:
        browser.page.locator("#save").click()
    wait(lambda: browser.js("return !document.getElementById('save').disabled"), "setup")
    assert not browser.js("return document.getElementById('key').value")
    return browser.js("return document.getElementById('result').textContent")


def configure(browser, service, home, native):
    wait(lambda: browser.js("return document.querySelectorAll('#sites input:checked').length === 3"), "site list")
    if native:
        env = dict(BASE, HOME=str(home))
        setup(home, service, env)
        args = browser.js("return document.getElementById('command').textContent").split()
        assert args[:2] == ["kpn", "native-install"]
        subprocess.run(["node", CLI, *args[1:], "--yes"], check=True, env=env, capture_output=True)
        browser.js('document.querySelector("input[value=native]").click()')
    else:
        browser.js("""
        document.getElementById('server').value=arguments[0]
        document.getElementById('key').value=arguments[1]
        """, *service)
    result = save(browser)
    assert 'Проверка пройдена' in result, result
    if not native:
        browser.js("document.getElementById('key').value = 'deliberately-rejected'")
        assert 'отклонил ключ' in save(browser)
        print("PASS rejected key, old profile retained", flush=True)


def enter(browser, kind):
    browser.frame()
    if isinstance(browser, Chromium):
        browser.page.wait_for_timeout(50)
    count = len(browser.page.main_frame.child_frames) if isinstance(browser, Chromium) else browser.js(
        "return document.querySelectorAll('[data-kaponir-host]').length")
    for index in range(count):
        try:
            browser.frame(index)
            ready = browser.js("return document.getElementById(arguments[0])?.hidden === false", kind)
            if ready:
                return True
        except Exception as exc:
            if os.environ.get("KPN_TEST_DEBUG") and not getattr(browser, "reported", False):
                print("waiting for frame", str(exc)[:150])
                browser.reported = True
        browser.frame()
    return False


def exercise(b, service, name, page, output):
    url, sent = page
    b.go(url + ("/" if name == "chatgpt" else "/chat/test"))
    try:
        wait(lambda: enter(b, "compose"), "composer " + name, 6)
    except Exception:
        b.frame()
        print("available frames", b.js("return [window.length, document.querySelector('form').innerHTML]"))
        if isinstance(b, Chromium):
            for frame in b.page.main_frame.child_frames:
                print(frame.url[:65], frame.is_detached())
        raise
    assert not b.js("return document.querySelector('#draft').disabled"), b.js("return document.body.innerText")
    if isinstance(b, Chromium):
        draft = b.active.locator("textarea")
        # Multiline insertion uses the browser's text input path inside the extension frame.
        draft.focus()
        first_line, second_line = TEXT.split("\n")
        b.page.keyboard.insert_text(first_line)
        draft.press("Shift+Enter")
        b.page.keyboard.insert_text(second_line)
        assert draft.input_value() == TEXT
        assert not sent
        observed = b.page.evaluate("JSON.stringify(events)+document.documentElement.outerHTML")
        assert EMAIL not in observed and SECRET not in observed
        draft.press("Enter")
    else:
        b.js("""const input=document.getElementById('draft')
        input.value=arguments[0]
        input.dispatchEvent(new Event('input'))
        document.getElementById('send').click()""", TEXT)
    b.frame()
    try:
        wait(lambda: sent, "sent")
        assert len(sent) == 1 and "ANON_EMAIL_" in sent[0] and "ANON_SECRET_" in sent[0], "no masks"
        wait(lambda: enter(b, "text") and b.js("return document.getElementById('text').textContent") ==
             "Reply to " + EMAIL + ". Done.", "partial response")
    except Exception:
        if enter(b, 'compose'):
            print("composer status", b.js("return document.getElementById('status').textContent"))
        raise
    b.frame()
    if name == "chatgpt":
        assert b.js("return location.pathname") == "/c/first"
        if isinstance(b, Chromium):
            # Restart the service worker without reloading the tab. Only the temporary test profile exists here.
            cdp = b.ctx.new_cdp_session(b.page)
            cdp.send("ServiceWorker.enable")
            cdp.send("ServiceWorker.stopAllWorkers")
            b.page.wait_for_timeout(400)
            cdp.detach()
            b.js("document.getElementById('answer').textContent += ' Updated.'")
            wait(lambda: enter(b, "text") and b.js("return document.getElementById('text').textContent") ==
                 "Reply to " + EMAIL + ". Done. Updated.", "background recovery")
            b.frame()
    evidence = json.dumps(sent) + b.js("return JSON.stringify(events)+document.documentElement.outerHTML")
    assert all(secret not in evidence for secret in [EMAIL, SECRET, service[1]]), "clear text in website"
    if isinstance(b, Chromium) and output:
        b.page.screenshot(path=str(output / (name + '.png')), full_page=True)
    b.js("history.pushState({},'', '/chat/other')")
    time.sleep(.65)
    assert not enter(b, 'text'), "restored in different conversation"
    b.frame()
    print("PASS", name, "text, DOM, events, network, streaming and navigation", flush=True)


def assert_withheld(b, sent, expected):
    wait(lambda: enter(b, "compose"), "composer for rejection")
    b.js("""const input=document.getElementById('draft')
    input.value=arguments[0]
    input.dispatchEvent(new Event('input'))
    document.getElementById('send').click()
    document.getElementById('send').click()""", TEXT)
    wait(lambda: b.js("return document.getElementById('status').className === 'error'"), "refusal")
    assert expected in b.js("return document.getElementById('status').textContent")
    assert b.js("return document.getElementById('draft').value") == TEXT
    b.frame()
    assert len(sent) == 1
    assert not b.js("return document.getElementById('chat-input').value")
    assert EMAIL not in b.js("return JSON.stringify(events)+document.documentElement.outerHTML")


def guardrails(b, service, page, settings, native):
    url, sent = page
    wait(lambda: enter(b, "compose"), "composer after navigation")
    assert b.js("""const event = new Event('paste',{bubbles:true, cancelable:true})
        Object.defineProperty(event,'clipboardData',{value:{files:[{}],types:['text/plain']}})
        return !document.getElementById('draft').dispatchEvent(event)""")
    b.frame()
    b.js("""const upload = new DataTransfer()
        upload.items.add(new File(['demo'], 'fixture.txt'))
        document.querySelector('input[type=file]').files = upload.files""")
    assert_withheld(b, sent, "вложения")
    b.js("""document.querySelector('input[type=file]').value=''
        document.querySelector('button').setAttribute('aria-label','Unrecognized')""")
    assert_withheld(b, sent, "Редактор изменился")
    b.js("document.getElementById('chat-input').id='changed-editor'")
    wait(lambda: enter(b, "compose") and
         "Редактор не распознан" in b.js("return document.getElementById('status').textContent"), "warning")
    assert b.js("return document.getElementById('draft').disabled")
    print("PASS media paste, file attachment, ambiguous send and unsupported editor", flush=True)
    b.frame()
    b.go(url + "/chat/test")
    wait(lambda: enter(b, "compose"), "connected composer")
    b.frame()
    if isinstance(b, Chromium):
        old = b.page
        b.active = b.page = settings
    else:
        old = b.call("WebDriver:GetWindowHandle")
        b.call("WebDriver:SwitchToWindow", handle=settings)
    if not native:
        b.js("document.getElementById('key').value=arguments[0]", service[1])
    assert "Проверка пройдена" in save(b)
    if isinstance(b, Chromium):
        b.active = b.page = old
    else:
        b.call("WebDriver:SwitchToWindow", handle=old)
    wait(lambda: enter(b, "compose") and
         "Защита приостановлена" in b.js("return document.getElementById('status').textContent"), "profile change")
    assert b.js("return document.getElementById('draft').disabled")
    b.frame()
    b.go(url + "/chat/test")
    wait(lambda: enter(b, "compose") and not b.js("return document.getElementById('draft').disabled"), "reconnect")
    b.frame()
    print("PASS profile change requires a fresh tab context", flush=True)


def run(args):
    with ExitStack() as stack:
        tmp = Path(stack.enter_context(tempfile.TemporaryDirectory()))
        pages = {name: stack.enter_context(chat(name)) for name in SITES}
        gateway = ExitStack()
        stack.callback(gateway.close)
        service = gateway.enter_context(community(args.community))
        ext = build(args.family, tmp, pages)
        if args.family == "chromium":
            browser = Chromium(args.binary, tmp, ext)
        else:
            browser = Firefox(args.binary, tmp, ext)
        stack.callback(browser.close)
        if args.family == "firefox":
            wait(lambda: find_options(browser), "options")
        configure(browser, service, tmp, args.native)
        if isinstance(browser, Chromium):
            settings = browser.page
        else:
            settings = browser.call("WebDriver:GetWindowHandle")
            handle = browser.call("WebDriver:NewWindow", type="tab")["handle"]
            browser.call("WebDriver:SwitchToWindow", handle=handle)
        for name, page in pages.items():
            exercise(browser, service, name, page, args.screenshots)
        guardrails(browser, service, pages["deepseek"], settings, args.native)
        gateway.close()
        assert_withheld(browser, pages["deepseek"][1], "Нет связи")
        if isinstance(browser, Chromium) and args.screenshots:
            browser.page.screenshot(path=str(args.screenshots / 'offline.png'), full_page=True)
        print("PASS offline, draft retained without request", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--community", required=True)
    parser.add_argument("--family", choices=["chromium", "firefox"], required=True)
    parser.add_argument("--binary", required=True)
    parser.add_argument("--screenshots", type=Path)
    parser.add_argument("--native", action="store_true")
    run(parser.parse_args())
