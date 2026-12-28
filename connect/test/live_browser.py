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
                 'aria-label="Send" role="button"', 'class="ds-markdown"'),
    "qwen": ("https://chat.qwen.ai", '<textarea class="message-input-textarea"></textarea>',
             'class="send-button"', 'class="chat-response-message"'),
    "gemini": ("https://gemini.google.com",
               '<rich-textarea><div class="ql-editor" role="textbox" contenteditable="true"><p><br></p></div></rich-textarea>',
               'aria-label="Send message"', '')
}


def fixture(name):
    _, editor, button, message = SITES[name]
    send = f'<button type="button" {button} disabled>Send</button>'
    compose = editor + '<input type="file">' + send
    answer = '<p id="answer">Ready</p>'
    user = '<p data-message-author-role="user"></p>'
    if name == "qwen":
        compose = (f'<div class="message-input-container">{editor}<input type="file">'
                   f'<div class="chat-prompt-send-button">{send}</div>'
                   '<div role="button" class="mode-select-open" id="upload">+</div>'
                   '<div role="button" class="omb__btn" id="voice">Voice</div></div>'
                   '<div class="age-confirmation-modal" hidden>Age confirmation</div>')
        answer = '<div class="phase-answer"><div class="qwen-markdown-paragraph" id="answer">Ready</div></div>'
        user = '<div class="chat-user-message"><p class="user-message-content"></p></div>'
    elif name == "gemini":
        compose = (f'<input-area-v2>{editor}<div class="simplified-input-menu-container"><input type="file">'
                   '<button type="button" id="upload">+</button></div>'
                   f'<div data-test-id="send-button-container"><div class="send-button submit">{send}</div></div>'
                   '<div class="gem-mic-button-wrapper"><button id="voice" type="button">Voice</button></div></input-area-v2>')
        answer = f'<model-response><message-content><div class="markdown">{answer}</div></message-content></model-response>'
        user = '<user-query><div class="query-text"><h5>You said</h5><p class="query-text-line"></p></div></user-query>'
    return ("""<!doctype html><html lang="ru"><head><meta charset="UTF-8">
<style>
body{font:16px/1.5 system-ui;max-width:720px;margin:48px auto;padding:24px;color:#182b2b}
form{margin-top:42px;border:1px solid #d9dedc;border-radius:24px;padding:8px}
article{padding:8px} button{position:absolute} p{white-space:pre-wrap}
[contenteditable],textarea{min-height:38px;width:90%;display:block}
</style></head><body>
<article @@message@@>@@answer@@</article>
<template id="turn">@@user@@</template>
@@compose@@
<script>
const el = document.querySelector('[contenteditable],textarea')
const button = document.querySelector('button[disabled]')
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
  const gate = document.querySelector('.age-confirmation-modal')
  if (gate) {
    gate.hidden = false
    return
  }
  sent.push(text)
  if ('value' in el) el.value = ''
  else el.replaceChildren()
  button.disabled = true
  await fetch('/send', {method:'POST', body:text})
  if (location.pathname === '/' || location.pathname === '/app') {
    const gemini = location.pathname === '/app'
    const qwen = !!document.querySelector('.message-input-container')
    if (qwen) {
      history.pushState({}, '', '/c/new-chat')
      await new Promise(resolve => setTimeout(resolve, 150))
    }
    if (!gemini) history.pushState({}, '', qwen ? '/c/guest' : '/c/first')
    setTimeout(() => {
      const bubble = document.querySelector('#turn').content.cloneNode(true)
      bubble.querySelector('p').textContent = text
      document.querySelector('article').after(bubble)
    }, 170)
    if (gemini) setTimeout(() => history.pushState({}, '', '/app/first'), 360)
  }
  const out = text.match(/([A-Z0-9_]+_EMAIL_[a-zA-Z0-9]+)/)?.[0] || text
  answer.textContent = 'Reply to ' + out.slice(0, 5)
  setTimeout(() => answer.textContent += out.slice(5), 70)
  setTimeout(() => answer.textContent += '. Done.', 500)
}
</script></body></html>""".replace("@@compose@@", compose if name in ("qwen", "gemini") else f"<form>{compose}</form>")
            .replace("@@answer@@", answer).replace("@@user@@", user).replace("@@message@@", message)).encode()


def guest_fixture():
    # Guest ChatGPT uses a textarea, a form submitter and a different thread URL.
    # An overlapping label and a translated wrapper reproduce pointer hit-testing.
    return b"""<!doctype html><meta charset="utf-8">
<style>
  form {position:relative;width:570px;transform:translateY(75px);margin:30px}
  label {position:absolute;inset:0;z-index:1}
  textarea {width:100%}
</style>
<ol></ol>
<form><label for="mobile-composer-prompt"></label>
  <textarea id="mobile-composer-prompt" data-octane-input></textarea>
  <button type="submit" disabled>Send</button><button type="button" aria-label="Start dictation">Voice</button>
  <a href="#voice" data-start-voice>Start Voice</a>
</form>
<script>
const field = document.querySelector('textarea')
const form = document.querySelector('form')
const submit = document.querySelector('button')
const list = document.querySelector('ol')
window.calls = 0
window.events = []
field.oninput = () => { events.push(field.value); submit.disabled = !field.value }
function turn(role, text) {
  const li = document.createElement('li')
  li.dataset.messageRole = role
  const p = document.createElement('p')
  p.textContent = text
  li.append(p)
  list.append(li)
}
form.onsubmit = event => {
  event.preventDefault()
  calls++
  const text = field.value
  field.value = ''
  submit.disabled = true
  if (window.ignore) return
  fetch('/send', {method:'POST', body:text})
  history.pushState({}, '', '/uc/example-1')
  setTimeout(() => turn('user', text), 150)
  setTimeout(() => turn('assistant', 'Reply to ' + text), 250)
}
</script>"""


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
            self.wfile.write(guest_fixture() if name == "chatgpt" and self.path == "/?guest" else fixture(name))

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
        try:
            browser.call("WebDriver:SwitchToWindow", handle=handle)
            if browser.call("WebDriver:GetCurrentURL").endswith("/options.html"):
                return True
        except RuntimeError as exc:
            # Firefox can discard the initial blank tab while opening the extension.
            if "Browsing context has been discarded" not in str(exc):
                raise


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
    wait(lambda: browser.js("return document.querySelectorAll('#sites input').length === arguments[0]",
                            len(SITES)), "site list")
    if native:
        env = dict(BASE, HOME=str(home))
        setup(home, service, env)
        args = browser.js("return document.getElementById('command').textContent").split()
        assert args[:2] == ["kpn", "native-install"]
        standalone = browser.js("return document.getElementById('standalone-command').textContent")
        assert standalone == 'node "$HOME/.kaponir/connect/kpn.mjs" ' + " ".join(args[1:])
        subprocess.run(["node", CLI, *args[1:], "--yes"], check=True, env=env, capture_output=True)
        if isinstance(browser, Firefox):
            browser.call("WebDriver:Refresh")
        else:
            browser.page.reload()
        wait(lambda: browser.js("return document.querySelector('input[value=native]')?.checked"), "automatic profile")
        assert service[0] in browser.js("return document.getElementById('suggestion').textContent")
    else:
        assert browser.js("return document.querySelector('input[value=server]').checked")
        browser.js("""
        document.getElementById('server').value=arguments[0]
        document.getElementById('key').value=arguments[1]
        """, *service)
    browser.js("document.querySelectorAll('#sites input:not(:disabled)').forEach(el => el.checked = true)")
    result = save(browser)
    assert 'Проверка пройдена' in result, result
    if not native:
        browser.js("document.getElementById('key').value = 'deliberately-rejected'")
        assert 'отклонил ключ' in save(browser)
        print("PASS rejected key, old profile retained", flush=True)


def enter(browser, kind, expected=None, *, inner=False):
    browser.frame()
    if isinstance(browser, Chromium):
        browser.page.wait_for_timeout(50)
    count = len(browser.page.main_frame.child_frames) if isinstance(browser, Chromium) else browser.js(
        "return document.querySelectorAll('[data-kaponir-host]').length")
    for index in range(count):
        try:
            browser.frame(index)
            # A streamed reply can replace the frame immediately after it
            # becomes visible. Check both the frame and its text in one poll.
            ready = browser.js("""
                const el = document.getElementById(arguments[0]);
                return el?.hidden === false && (arguments[1] === null ||
                    (arguments[2] ? el.innerText : el.textContent) === arguments[1]);
            """, kind, expected, inner)
            if ready:
                return True
        except Exception as exc:
            if os.environ.get("KPN_TEST_DEBUG") and not getattr(browser, "reported", False):
                print("waiting for frame", str(exc)[:150])
                browser.reported = True
        browser.frame()
    return False


def click_send(browser):
    # Marionette's ElementClick can count a translated iframe's offset twice.
    # Hit the actual button via viewport coordinates, including the host offset.
    if isinstance(browser, Chromium):
        browser.active.locator('#send').click(timeout=3000)
        return
    x, y = browser.js("""const r = document.querySelector('#send').getBoundingClientRect()
        return [r.x + r.width / 2, r.y + r.height / 2]""")
    browser.frame()
    left, top = browser.js("""const r = document.querySelector('[data-kaponir-host=compose]').getBoundingClientRect()
        return [r.x, r.y]""")
    browser.call("WebDriver:PerformActions", actions=[{
        "type": "pointer", "id": "mouse", "parameters": {"pointerType": "mouse"},
        "actions": [
            {"type": "pointerMove", "origin": "viewport", "duration": 80,
             "x": round(left + x), "y": round(top + y)},
            {"type": "pointerDown", "button": 0}, {"type": "pointerUp", "button": 0},
        ]
    }])


def exercise_guest(b, page):
    url, sent = page
    start = len(sent)
    b.go(url + "/?guest")
    wait(lambda: b.js("return document.readyState === 'complete'"), "guest page load")
    assert b.js("""const field = document.querySelector('textarea')
        return !document.querySelector('[data-kaponir-host]') &&
            !field.dispatchEvent(new InputEvent('beforeinput', {bubbles:true, cancelable:true, data:'test'}))""")
    b.js("document.documentElement.setAttribute('data-octane-home-behavior-ready', '1')")
    wait(lambda: enter(b, "compose"), "guest editor")
    b.frame()
    assert b.js("""return document.querySelector('#mobile-composer-prompt').inert &&
        getComputedStyle(document.querySelector('[aria-label="Start dictation"]')).visibility === 'hidden' &&
        getComputedStyle(document.querySelector('[data-start-voice]')).visibility === 'hidden'""")
    assert b.js("""const voice = document.querySelector('[data-start-voice]')
        return !voice.dispatchEvent(new MouseEvent('click', {bubbles:true, cancelable:true}))""")

    def draft(value):
        assert enter(b, "compose")
        b.js("""const draft = document.getElementById('draft')
            draft.value = arguments[0]
            draft.dispatchEvent(new Event('input'))""", value)

    # Masking succeeds, but the second submit button makes delivery unsafe.
    # A later successful send must not authorize this abandoned replacement.
    b.js("""const other = document.createElement('button')
        other.type = 'submit'
        other.id = 'ambiguous'
        document.querySelector('form').append(other)""")
    draft("unsent@example.org")
    b.js("document.getElementById('send').click()")
    wait(lambda: b.js("return document.getElementById('status').className === 'error'"), "ambiguous submit")
    b.frame()
    assert b.js("return calls === 0 && events[0].includes('ANON_EMAIL_') && !events[0].includes('@')")
    refused = b.js("return events[0]")
    b.js("document.getElementById('ambiguous').remove()")
    draft(EMAIL)
    click_send(b)
    b.frame()
    wait(lambda: len(sent) > start, "guest POST")
    wait(lambda: b.js("return document.querySelectorAll('[data-kaponir-host=view]:not([hidden])').length === 2"),
         "guest restoration")
    assert len(sent) == start + 1 and "ANON_EMAIL_" in sent[-1]
    assert b.js("return location.pathname === '/uc/example-1' && calls === 1")
    assert EMAIL not in sent[-1] + b.js("return JSON.stringify(events)+document.documentElement.outerHTML")
    b.js("document.querySelector('li p').textContent += ' ' + arguments[0]", refused)
    wait(lambda: enter(b, "text", EMAIL + " " + refused, inner=True), "only confirmed values restored")
    b.frame()
    b.js("document.querySelector('li p').textContent = arguments[0]", sent[-1])
    # A previous identical bubble and a cleared input cannot confirm a new send.
    b.js("window.ignore = true")
    draft(EMAIL)
    b.js("document.getElementById('send').click()")
    wait(lambda: b.js("return document.getElementById('status').className === 'error'"), "unconfirmed send")
    assert "не подтверждена" in b.js("return document.getElementById('status').innerText")
    assert b.js("return document.getElementById('draft').value") == EMAIL
    b.frame()
    assert len(sent) == start + 1 and b.js("return calls === 2")
    b.js("history.pushState({}, '', '/uc/unrelated')")
    wait(lambda: b.js("return !document.querySelector('[data-kaponir-host=view]')"), "scope release")
    assert not enter(b, "text")
    b.frame()
    print("PASS guest click, /uc/ handoff, abandoned mask, missing confirmation and scope release", flush=True)


def assert_native_blocked(b):
    # The warning must also prevent a native submission, even before the
    # observer runs on a newly inserted composer. Keep login / search usable.
    assert b.js("""const editor = document.getElementById('changed-editor')
        editor.focus()
        return editor.inert && document.activeElement !== editor""")
    assert b.js("""const btn = document.querySelector('form button')
        btn.disabled = false
        btn.click()
        return sent.length === 0""")
    assert b.js("""const form = document.createElement('form')
        const box = document.createElement('div')
        box.contentEditable = 'true'
        const button = document.createElement('button')
        button.type = 'submit'
        let runs = 0
        form.onsubmit = e => { runs++; e.preventDefault() }
        button.onclick = () => { runs++ }
        form.append(box, button)
        document.body.append(form)
        const denied = ['beforeinput', 'paste', 'drop', 'compositionstart'].every(name =>
          !box.dispatchEvent(new Event(name, {bubbles:true, cancelable:true})))
        const enter = !box.dispatchEvent(new KeyboardEvent('keydown', {key:'Enter', bubbles:true, cancelable:true}))
        button.click()
        form.requestSubmit(button)
        const search = document.createElement('input')
        search.type = 'search'
        search.setAttribute('role', 'textbox')
        document.body.append(search)
        const allowed = search.dispatchEvent(new Event('beforeinput', {bubbles:true, cancelable:true}))
        return denied && enter && runs === 0 && allowed""")
    wait(lambda: b.js("return document.querySelector('[contenteditable=true]').inert"), "unknown editor lock")
    assert b.js("return !document.querySelector('input[type=search]').inert")


def exercise(b, service, name, page, output):
    url, sent = page
    b.go(url + {"chatgpt": "/", "qwen": "/", "gemini": "/app"}.get(name, "/chat/test"))
    if name == "qwen":
        # A server-rendered Qwen textarea is replaced if modified before React mounts.
        wait(lambda: b.js("return document.readyState === 'complete'"), "Qwen page load")
        assert b.js("""const input = document.querySelector('textarea')
            return !document.querySelector('[data-kaponir-host]') &&
                !input.dispatchEvent(new InputEvent('beforeinput', {bubbles:true, cancelable:true, data:'test'}))""")
        b.js("document.querySelector('textarea').style.height='40px'")
    try:
        wait(lambda: enter(b, "compose"), "composer " + name, 6)
    except Exception:
        b.frame()
        print("available frames", b.js("return [window.length, document.querySelector('form')?.innerHTML]"))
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
    if name in ("qwen", "gemini"):
        assert b.js("""return ['voice','upload'].every(id => {
            const el = document.getElementById(id)
            return getComputedStyle(el).visibility === 'hidden' &&
                !el.dispatchEvent(new MouseEvent('click', {bubbles:true, cancelable:true}))
        })""")
    if name == "qwen":
        wait(lambda: enter(b, "compose") and b.js(
            "return document.getElementById('status').textContent.includes('возраст')"), "age check")
        assert b.js("return document.getElementById('draft').value") == TEXT
        b.frame()
        assert not sent and b.js("""return document.querySelector('.age-confirmation-modal').offsetWidth > 0 &&
            !document.querySelector('textarea').value""")
        b.js("document.querySelector('.age-confirmation-modal').remove()")
        time.sleep(.25)
        assert not sent and enter(b, "compose")
        click_send(b)
        b.frame()
    try:
        wait(lambda: sent, "sent")
        assert len(sent) == 1 and "ANON_EMAIL_" in sent[0] and "ANON_SECRET_" in sent[0], "no masks"
        wait(lambda: enter(b, "text", "Reply to " + EMAIL + ". Done."), "partial response")
    except Exception:
        if enter(b, 'compose'):
            print("composer status", b.js("return document.getElementById('status').textContent"))
        raise
    b.frame()
    if name in ("qwen", "gemini"):
        expected = "/c/guest" if name == "qwen" else "/app/first"
        assert b.js("return location.pathname") == expected
        # The frame renders the reply before its size message unhides the host.
        wait(lambda: b.js("return document.querySelectorAll('[data-kaponir-host=view]:not([hidden])').length") == 2,
             "both restored messages visible on " + name)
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
            wait(lambda: enter(b, "text", "Reply to " + EMAIL + ". Done. Updated."), "background recovery")
            b.frame()
    evidence = json.dumps(sent) + b.js("return JSON.stringify(events)+document.documentElement.outerHTML")
    assert all(secret not in evidence for secret in [EMAIL, SECRET, service[1]]), "clear text in website"
    if isinstance(b, Chromium) and output:
        b.page.screenshot(path=str(output / (name + '.png')), full_page=True)
    b.js("history.pushState({},'',arguments[0])", {"gemini": "/app/other", "qwen": "/c/other"}.get(name, "/chat/other"))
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
    b.frame()
    assert_native_blocked(b)
    assert len(sent) == 1
    print("PASS media paste, file attachment, ambiguous send and blocked unknown editors", flush=True)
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
        exercise_guest(browser, pages["chatgpt"])
        browser.go(pages["deepseek"][0] + "/chat/test")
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
