#!/usr/bin/env python3
"""Community Connect smoke test on Linux/macOS.

python3 scripts/validate_community_connect.py target/debug/kaponir --screenshots artifacts/connect

Requires Python Playwright, Chromium, Node >=22.13 and npm. Uses only packages
served by the supplied binary. The disposable profile and Codex hooks are
deleted when the test ends. No provider, browser extension or real Codex needed.
"""
import argparse
from contextlib import closing, contextmanager
import hashlib
import io
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import secrets
from shlex import quote
import shutil
import socket
import subprocess
import tempfile
import time
import zipfile

from playwright.sync_api import expect, sync_playwright


LOCAL = '/api/v1/ui/connect/local'
DOWNLOAD = '/ui/connect/download/'
DESKTOP = dict(width=1400, height=900)
MOBILE = dict(width=390, height=844)


@contextmanager
def proxy(binary, home, env):
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        addr = sock.getsockname()
    host = f'{addr[0]}:{addr[1]}'
    process = subprocess.Popen([binary, 'serve', '--listen', host], env=env, cwd=home,
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        for _ in range(200):
            if process.poll() is not None:
                raise RuntimeError(f'Community exited with code {process.returncode}')
            with socket.socket() as sock:
                if sock.connect_ex(addr) == 0:
                    break
            time.sleep(.1)
        else:
            raise TimeoutError('Community did not start')
        yield 'http://' + host
    finally:
        process.terminate()
        try:
            process.wait(timeout=12)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()


def packages(api, tgz):
    def get(path):
        response = api.get(path, max_redirects=0)
        assert response.status == 200, (path, response.status)
        return response.body()

    manifest = json.loads(get('/ui/connect/packages.json'))
    sums = get(DOWNLOAD + 'checksums').decode('ascii').splitlines()
    assert len(sums) == 3
    for kind in ('cli', 'chromium', 'firefox'):
        info = manifest[kind]
        data = get(DOWNLOAD + kind)
        digest = hashlib.sha256(data).hexdigest()
        assert digest == info['sha256'] and f"{digest}  {info['filename']}" in sums, kind
        if kind == 'cli':
            tgz.write_bytes(data)
    return manifest


def check_chat(binary, home, env, version, run):
    """Direct Chat Completions requests must never configure an application."""
    # Separate the chat fixture from the panel's profile and CLI rate limit.
    user = home / 'chat-user'
    user.mkdir()
    options = dict(env, HOME=str(user), KAPONIR_HOME=str(home / 'chat-server'),
                   KAPONIR_CONNECT_HOME=str(user / 'profile'))
    cli = options.pop('KAPONIR_LOCAL_CONNECT_CLI')
    token = options['KAPONIR_API_TOKEN']
    run(binary, 'init', '--without-dataset', environment=options)

    # Record invocations, not arguments or output. A redacted reply alone
    # cannot prove that a forbidden request never launched the real kpn.
    calls = home / 'chat-calls'
    observer = home / 'chat-kpn'
    observer.write_text('#!/bin/sh\n'
                        'case "$*" in "status --json") echo status;; *) echo other;; esac'
                        f' >> {quote(str(calls))}\nexec {quote(cli)} "$@"\n')
    observer.chmod(0o700)

    def files():
        return {p.relative_to(user): p.stat().st_mtime_ns for p in user.rglob('*')}

    command = {'role': 'user', 'content': 'кпн установи Коннект'}

    def ask(origin, *, extra=None, authenticated=True, history=None):
        headers = {'Content-Type': 'application/json', **(extra or {})}
        if authenticated:
            headers['Authorization'] = 'Bearer ' + token
        body = json.dumps({'model': 'test', 'messages': history or [command]})
        before = files()
        # Do not inherit system proxies or browser headers.
        with closing(HTTPConnection(origin.removeprefix('http://'), timeout=15)) as conn:
            conn.request('POST', '/v1/chat/completions', body=body, headers=headers)
            response = conn.getresponse()
            raw = response.read().decode()
        assert token not in raw and str(home) not in raw
        assert files() == before and not (user / '.codex/hooks.json').exists()
        if not authenticated:
            assert response.status == 401
            return
        assert response.status == 200, response.status
        message = json.loads(raw)['choices'][0]['message']
        assert message['role'] == 'assistant'
        text = message['content']
        assert token not in text and str(home) not in text
        if not history:
            assert 'Куда установить' in text
        return text

    cli_opt = {'KAPONIR_LOCAL_CONNECT_CLI': str(observer)}
    chat_opt = {'KAPONIR_LOCAL_CONNECT_CHAT': '1'}
    for opt in ({}, cli_opt, chat_opt):
        with proxy(binary, user, {**options, **opt}) as origin:
            assert 'Проверил kpn' not in ask(origin)
            assert not calls.exists()

    with proxy(binary, user, {**options, **cli_opt, **chat_opt}) as origin:
        ask(origin, authenticated=False)
        for headers in ({'Origin': origin}, {'X-Forwarded-For': '127.0.0.1'}):
            assert 'Проверил kpn' not in ask(origin, extra=headers)
        assert not calls.exists()
        prompt = ask(origin)
        assert 'Проверил kpn' in prompt and version in prompt and 'Codex · найдено' in prompt
        assert origin + '/ui/#kaponir-connect/setup' in prompt
        assert calls.read_text().splitlines() == ['status']

        # Only the user performs setup. The next turn sends the actual reply.
        run(cli, 'setup', '--server', origin, '--env', '--yes', environment=options)
        history = [command, {'role': 'assistant', 'content': prompt}, {'role': 'user', 'content': 'Codex'}]
        reply = ask(origin, history=history)
        assert origin + '/ui/#kaponir-connect/codex' in reply
        assert 'kpn install codex --dry-run' in reply and 'kpn setup' not in reply
        assert len(calls.read_text().splitlines()) == 2
        assert set(calls.read_text().splitlines()) == {'status'}
        assert json.loads(run(cli, 'status', '--json', environment=options))['installations'] == {}


def layout(page, token, screenshots, name=None):
    text = page.locator('body').inner_text()
    assert token not in text
    assert not any(word in text for word in ('undefined', 'null', 'false', '[object Object]'))
    overflow = page.evaluate("""() => [...document.querySelectorAll(
        'html, #tab-kaponir-connect, #connect-agent, .connect-command, .connect-layout, #connect-guide, #connect-dialog[open]'
    )].filter(el => el.scrollWidth > el.clientWidth + 1).map(el => el.id || el.tagName)""")
    assert not overflow, (page.url, page.viewport_size, overflow)
    if screenshots and name:
        page.screenshot(path=screenshots / f'{name}.png', animations='disabled',
                        full_page=not page.locator('#connect-dialog').is_visible())


def action(page, selector, name):
    with page.expect_response(lambda r: r.url.endswith(LOCAL) and r.request.method == 'POST'
                              and r.request.post_data_json.get('action') == name) as reply:
        page.locator(selector).click()
    response = reply.value
    result = response.json()
    assert response.ok and result.get('probe') == 'ok', (name, response.status)
    assert result['installations']['codex'] == 'configured'


def check_agent(page, origin, lang, client=None):
    names = {'codex':'Codex', 'opencode':'OpenCode', 'chromium':'Chrome', 'firefox':'Firefox'}
    command = 'кпн установи Коннект' if lang == 'ru' else 'kpn install connect'
    if client:
        command += (' в ' if lang == 'ru' else ' in ') + names[client]
    agent = page.locator('#connect-agent')
    prompt = agent.locator('code')
    expect(prompt).to_have_text(command)
    expect(prompt).to_be_in_viewport(ratio=1)
    assert agent.bounding_box()['y'] < page.locator('.connect-layout').bounding_box()['y']
    button = agent.get_by_role('button', name='Скопировать команду' if lang == 'ru' else 'Copy command')
    expect(button).to_be_in_viewport(ratio=1)
    page.context.grant_permissions(['clipboard-read', 'clipboard-write'], origin=origin)
    button.click()
    expect(page.locator('#toast')).to_contain_text('Скопировано' if lang == 'ru' else 'Copied')
    assert page.evaluate('navigator.clipboard.readText()') == command


def exercise(browser, origin, token, manifest, home, screenshots, configure):
    actions = []
    errors = []

    def record(req):
        if req.url == origin + LOCAL and req.method == 'POST':
            actions.append(req.post_data_json)

    for lang in ('en', 'ru'):
        for theme in ('light', 'dark'):
            label = f'{lang}-{theme}'
            fresh = label == 'en-light'
            page = browser.new_page(locale=lang, viewport=DESKTOP, service_workers='block')
            page.set_default_timeout(15000)
            page.on('request', record)
            page.on('pageerror', lambda error: errors.append(str(error)))
            page.route('**/*', lambda route: route.continue_()
                       if route.request.url.startswith(origin + '/') else route.abort())
            page.add_init_script(f"localStorage.setItem('kaponir-theme', '{theme}')")
            base = origin + '/ui/#kaponir-connect/'
            page.goto(base + 'codex')
            page.locator('#auth-token').fill(token)
            page.locator('#auth-form button[type=submit]').click()
            install = page.locator('#connect-install')
            expect(page.locator('#connect-count')).to_have_text('0', timeout=15000)
            if fresh:
                expect(page.locator('#connect-npm')).to_have_count(0)
                expect(page.locator('#connect-guide')).to_contain_text('kpn ' + manifest['version'] + ' is already installed')
                expect(page.locator('#connect-refresh')).to_be_enabled()
                expect(install).to_have_count(0)
            else:
                expect(install).to_be_enabled()
            expect(page.locator('html')).to_have_attribute('lang', lang)
            expect(page.locator('html')).to_have_attribute('data-theme', theme)

            for size, viewport in [('desktop', DESKTOP), ('mobile', MOBILE)]:
                page.set_viewport_size(viewport)
                page.goto(base + 'setup')
                menu = page.locator('#connect-guide .connect-targets')
                expect(menu.locator('button')).to_have_count(8)
                expect(page.locator('#connect-example')).to_be_hidden()
                expect(page.locator('#connect-apps')).to_be_hidden()
                expect(menu.locator('button').first).to_contain_text('Codex')
                layout(page, token, screenshots, f'{label}-{size}-setup')
                check_agent(page, origin, lang)
                menu.locator('[data-client=codex]').click()
                expect(page).to_have_url(base + 'codex')
                expect(page.locator('#connect-title')).to_be_focused()
                for client in ('codex', 'opencode', 'codex', 'chromium', 'firefox', 'chromium'):
                    if size == 'mobile':
                        page.locator('#connect-example').select_option(client)
                    elif page.url != base + client:
                        page.goto(base + client)
                    expect(page).to_have_url(base + client)
                    check_agent(page, origin, lang, client)
                    if client in ('codex', 'opencode'):
                        command = f'kpn setup --client {client} --server {origin}' if fresh else f'kpn install {client}'
                        expect(page.locator('#connect-setup')).to_have_text(command)
                        kind = 'cli'
                    else:
                        kind = client
                        url = 'chrome://extensions' if client == 'chromium' else 'about:debugging#/runtime/this-firefox'
                        expect(page.locator('#connect-browser-url')).to_have_text(url)
                    if kind != 'cli':
                        link = page.locator('#connect-download')
                        expect(link).to_have_js_property('href', origin + DOWNLOAD + kind)
                        if size == 'desktop' and fresh:
                            with page.expect_download() as download:
                                link.click()
                            file = download.value
                            assert file.suggested_filename == manifest[kind]['filename']
                            assert hashlib.sha256(file.path().read_bytes()).hexdigest() == manifest[kind]['sha256']
                    layout(page, token, screenshots, f'{label}-{size}-{client}' if client in ('opencode', 'firefox', 'chromium') else None)

            page.set_viewport_size(DESKTOP)
            page.locator('#connect-apps [data-client=codex]').click()
            expect(page).to_have_url(base + 'codex')
            if not fresh:
                expect(install).to_be_visible()
            layout(page, token, screenshots, label + '-desktop-codex')
            hooks = home / '.codex/hooks.json'
            assert not hooks.exists() and not any(a['action'] == 'install' for a in actions)
            if label == 'ru-dark':
                page.locator('#connect-connections').click()
                expect(page.locator('#connect-dialog .connect-list .secondary')).to_be_enabled()
                layout(page, token, screenshots, label + '-desktop-before-install')
                page.keyboard.press('Escape')
                action(page, '#connect-install', 'install')
                assert set(json.loads(hooks.read_bytes())['hooks']) >= {'UserPromptSubmit', 'PostToolUse'}
                expect(page.locator('#connect-count')).to_have_text('1')
                page.locator('#connect-connections').click()
                expect(page.locator('#connect-dialog')).to_be_visible()
                expect(page.locator('#connect-check')).to_be_enabled()
                action(page, '#connect-check', 'check')
                expect(page.locator('#connect-dialog')).to_contain_text('Codex')
                expect(page.locator('#connect-dialog .connect-result')).to_be_visible()
                for size, viewport in [('desktop', DESKTOP), ('mobile', MOBILE)]:
                    page.set_viewport_size(viewport)
                    layout(page, token, screenshots, label + '-' + size + '-connections')
            if fresh:
                configure()
                page.locator('#connect-refresh').click()
                expect(install).to_be_enabled()
                expect(page.locator('#connect-setup')).to_have_text('kpn install codex')
            page.close()
            assert not errors, errors
    assert [a for a in actions if a['action'] == 'install'] == [{'action': 'install', 'client': 'codex'}]


def check_chrome(page, origin, token, manifest, screenshots):
    """Only substitute the native picker. Chromium does the rest in an isolated file system."""
    app = origin + '/ui/#kaponir-connect/chromium'
    archive = origin + DOWNLOAD + 'chromium'
    command = 'кпн установи Коннект в Chrome'
    with closing(HTTPConnection(origin.removeprefix('http://'), timeout=10)) as conn:
        conn.request('POST', '/v1/chat/completions',
                     body=json.dumps({'model':'test', 'messages':[{'role':'user','content':command}]}),
                     headers={'Authorization':'Bearer ' + token, 'Content-Type':'application/json'})
        text = json.loads(conn.getresponse().read())['choices'][0]['message']['content']
    assert f']({app})' in text and 'Подготовить для Chrome' in text and token not in text
    page.evaluate("""() => {
        window.picks = 0;
        window.showDirectoryPicker = async options => {
          if (options.mode !== 'readwrite') throw Error('mode');
          if (!window.picks++) throw new DOMException('Cancel', 'AbortError');
          return navigator.storage.getDirectory();
        };
    }""")
    page.goto(app)
    root = page.locator('#connect-chrome')
    prepare = root.get_by_role('button', name='Подготовить для Chrome')
    expect(prepare).to_be_enabled()
    assert page.evaluate('window.picks') == 0
    prepare.click()
    expect(root).to_have_attribute('data-state', 'cancelled')
    page.route(archive, lambda route: route.fulfill(content_type='application/zip', body=b'not the release'))
    prepare.click()
    expect(root).to_have_attribute('data-state', 'failed')
    assert page.evaluate('async () => (await (await navigator.storage.getDirectory()).keys().next()).done')
    page.unroute(archive)
    with page.expect_response(archive) as reply:
        prepare.click()
    expect(root).to_have_attribute('data-state', 'ready')
    expect(root).to_contain_text('chrome://extensions')
    expect(page.locator('#connect-download')).to_be_visible()
    layout(page, token, screenshots, 'ru-chrome-ready')
    actual = page.evaluate("""async version => {
      const base = await navigator.storage.getDirectory();
      const dir = await base.getDirectoryHandle('Kaponir-Connect-' + version);
      const result = {};
      async function visit(root, prefix) {
        for await (const [name, handle] of root.entries()) {
          if (handle.kind === 'directory') await visit(handle, prefix + name + '/');
          else {
            const bytes = await (await handle.getFile()).arrayBuffer();
            const hash = new Uint8Array(await crypto.subtle.digest('SHA-256', bytes));
            result[prefix + name] = Array.from(hash, b => b.toString(16).padStart(2,'0')).join('');
          }
        }
      }
      await visit(dir, '');
      window.testFile = await dir.getFileHandle('content.js');
      return result;
    }""", manifest['version'])
    with zipfile.ZipFile(io.BytesIO(reply.value.body())) as bundle:
        assert actual == {name: hashlib.sha256(bundle.read(name)).hexdigest() for name in bundle.namelist()}
    for state in ['ready', 'conflict']:
        page.goto(origin + '/ui/#kaponir-connect/firefox')
        expect(root).to_have_count(0)
        if state == 'conflict':
            page.evaluate("""async () => {
              const file = await window.testFile.createWritable();
              await file.write('manual edit');
              await file.close();
            }""")
        page.goto(app)
        prepare.click()
        expect(root).to_have_attribute('data-state', state)
    assert page.evaluate('async () => (await window.testFile.getFile()).text()') == 'manual edit'
    page.goto(origin + '/ui/#kaponir-connect/setup')
    expect(root).to_have_count(0)
    page.evaluate('window.showDirectoryPicker = undefined')
    page.goto(app)
    expect(root).to_have_attribute('data-state', 'unsupported')
    expect(page.locator('#connect-download')).to_be_visible()


def check_manual_mode(browser, origin, token, manifest, screenshots):
    """No local permission. Simulated snapshots are display-only and stay in the tab."""
    page = browser.new_page(locale='ru', viewport=DESKTOP, service_workers='block')
    page.set_default_timeout(12000)
    actions, leaked = [], []
    marker = 'private-snapshot-marker'

    def record(req):
        if marker in req.url or marker in (req.post_data or ''):
            leaked.append(req.method)
        if req.url == origin + LOCAL:
            actions.append(req.post_data_json)

    page.on('request', record)
    page.route('**/*', lambda route: route.continue_()
               if route.request.url.startswith(origin + '/') else route.abort())
    page.goto(origin + '/ui/#proxy')
    page.locator('#auth-token').fill(token)
    page.locator('#auth-form button[type=submit]').click()
    with page.expect_response(lambda r: r.url.endswith(LOCAL)) as reply:
        page.locator('.tabs [data-tab=kaponir-connect]').click()
    assert reply.value.json() == {'available': False}
    expect(page.locator('#connect-count')).to_be_hidden()
    targets = page.locator('#connect-guide .connect-targets button')
    expect(targets).to_have_count(8)
    expect(page.locator('#connect-download')).to_have_count(0)
    layout(page, token, screenshots, 'ru-first-visit')
    check_agent(page, origin, 'ru')
    page.locator('.connect-targets [data-client=codex]').click()
    expect(page.locator('#connect-setup')).to_have_text(f'kpn setup --client codex --server {origin}')
    for client in ('opencode', 'dsh', 'claude', 'copilot', 'antigravity', 'codex'):
        page.locator(f'#connect-apps [data-client={client}]').click()
        expect(page.locator('#connect-setup')).to_have_text(f'kpn setup --client {client} --server {origin}')
    expect(page.locator('#connect-npm')).to_have_text('npm install -g ./' + manifest['cli']['filename'])
    with page.expect_download() as download:
        page.locator('#connect-download').click()
    file = download.value
    assert file.suggested_filename == manifest['cli']['filename']
    assert hashlib.sha256(file.path().read_bytes()).hexdigest() == manifest['cli']['sha256']
    layout(page, token, screenshots, 'ru-manual-codex')
    with page.expect_response(lambda r: r.url.endswith('/api/v1/ui/mask')) as resp:
        page.locator('#connect-test').click()
    assert resp.value.request.post_data_json == dict(text='qa@example.org', commit=False)
    assert resp.value.ok and not resp.value.json()['committed']
    expect(page.locator('.connect-test [role=status]')).to_contain_text('заменила')
    page.locator('#connect-connections').click()
    dialog = page.locator('#connect-dialog')
    expect(dialog.locator('textarea')).to_be_visible()
    layout(page, token, screenshots, 'ru-manual-connections')
    dialog.locator('textarea').fill('bad input')
    dialog.locator('#connect-import').click()
    expect(dialog.locator('[role=alert]')).to_be_visible()
    data = dict(available=True, configured=True, matched=True, server=origin + '/other',
                detected=['codex', marker], installations={'firefox':'configured', marker:'error'})
    dialog.locator('textarea').fill(json.dumps(data))
    dialog.locator('#connect-import').click()
    expect(dialog.locator('.connect-warning')).to_be_visible()
    expect(page.locator('#connect-setup')).to_have_count(0)
    expect(page.locator('#connect-install')).to_have_count(0)
    data.update(server=origin, installations={'firefox':'configured', 'opencode':'modified', marker:'error'})
    dialog.get_by_text('Обновить снимок', exact=True).click()
    dialog.locator('textarea').fill(json.dumps(data))
    dialog.locator('#connect-import').click()
    expect(dialog).to_contain_text('Файлы подготовлены')
    expect(dialog).to_contain_text('Настройки изменены')
    expect(dialog).not_to_contain_text(marker)
    expect(dialog.locator('.connect-list .secondary')).to_have_count(0)
    expect(page.locator('#connect-install')).to_have_count(0)
    expect(page.locator('#connect-setup')).to_have_text('kpn install codex')
    layout(page, token, screenshots, 'ru-manual-snapshot')
    page.keyboard.press('Escape')
    page.reload()
    expect(page.locator('#connect-count')).to_be_hidden()
    expect(page.locator('#connect-setup')).to_have_text(f'kpn setup --client codex --server {origin}')
    check_chrome(page, origin, token, manifest, screenshots)
    assert not leaked and all(a == {'action':'status'} for a in actions)
    page.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path)
    parser.add_argument('--screenshots', type=Path)
    parser.add_argument('--chromium', help='Chromium executable (default: Playwright browser)')
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    node = shutil.which('node')
    if not node or not shutil.which('npm'):
        parser.error('Node and npm must be on PATH')
    with tempfile.TemporaryDirectory(prefix='community-connect-') as tmp:
        home = Path(tmp).resolve()
        bins = home / 'bin'
        bins.mkdir()
        (bins / 'node').symlink_to(Path(node).resolve())
        fake = bins / 'codex'
        fake.write_text('#!/bin/sh\nexit 1\n')
        fake.chmod(0o700)
        cli = home / 'npm/bin/kpn'
        token = secrets.token_hex(32)
        base = dict(HOME=str(home), PATH=os.environ['PATH'], LANG='C.UTF-8', NO_PROXY='127.0.0.1,localhost')
        env = dict(base, PATH=str(bins), KAPONIR_HOME=str(home / 'server'), KAPONIR_API_TOKEN=token,
                   KAPONIR_CONNECT_HOME=str(home / 'profile'), KAPONIR_CONNECT_KEY=token,
                   KAPONIR_LOCAL_CONNECT_CLI=str(cli))

        def run(*cmd, environment=env):
            result = subprocess.run(cmd, env=environment, cwd=home, capture_output=True,
                                    stdin=subprocess.DEVNULL, timeout=30, text=True)
            if result.returncode:
                raise RuntimeError(f'{Path(cmd[0]).name} {cmd[1]} failed. ' + result.stderr.replace(token, '***')[-500:])
            return result.stdout

        run(binary, 'init', '--without-dataset')
        with proxy(binary, home, env) as origin, sync_playwright() as pw:
            api = pw.request.new_context(base_url=origin)
            tgz = home / 'connect.tgz'
            manifest = packages(api, tgz)
            api.dispose()
            run('npm', 'install', '-g', '--prefix', home / 'npm', '--offline', '--ignore-scripts',
                '--no-audit', '--no-fund', tgz, environment=base)
            before = json.loads(run(cli, 'status', '--json'))
            assert before['version'] == manifest['version'] and before['detected'] == ['codex']
            assert not before['configured'] and before['installations'] == {}
            check_chat(binary, home, env, manifest['version'], run)

            def configure():
                run(cli, 'setup', '--server', origin, '--env', '--yes')

            browser = pw.chromium.launch(executable_path=args.chromium, env=base,
                                         args=['--disable-background-networking'])
            try:
                exercise(browser, origin, token, manifest, home, args.screenshots, configure)
                manual_env = dict(env, KAPONIR_HOME=str(home / 'manual'))
                del manual_env['KAPONIR_LOCAL_CONNECT_CLI']
                run(binary, 'init', '--without-dataset', environment=manual_env)
                with proxy(binary, home, manual_env) as second_origin:
                    check_manual_mode(browser, second_origin, token, manifest, args.screenshots)
            finally:
                browser.close()
            after = json.loads(run(cli, 'status', '--json'))
            assert after['installations'] == {'codex': 'configured'}
            print(f"Community Connect {manifest['version']} OK (RU/EN, desktop/mobile, light/dark, Codex)")


if __name__ == '__main__':
    main()
