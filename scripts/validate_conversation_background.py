#!/usr/bin/env python3
"""Exercise background-output display through the real local Community console."""

import argparse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
from threading import Thread
from urllib.request import Request, urlopen

from playwright.sync_api import expect, sync_playwright

from validate_console import choose_preference, free_port, wait_for


class Provider(BaseHTTPRequestHandler):
    def log_message(self, *_args):
        pass

    def do_POST(self):
        self.rfile.read(int(self.headers.get("Content-Length", 0)))
        body = json.dumps({
            "id": "chatcmpl-background-fixture", "object": "chat.completion", "model": "fixture-model",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "Synthetic reply."},
                         "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15},
        }).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def shell(code):
    return (
        '<background-result kind="shell" id="sh_synthetic" state="completed" command="set -e\n'
        'printf "Пример"">\n'
        '<script>document.body.dataset.bad = "executed"</script>\n'
        'FixtureMarkSecret\n\n'
        f'Exit code: {code}\n</background-result>'
    )


def check(page, base, api):
    api('/api/v1/rules', {'scope': 'personal', 'rule': {'kind': 'PROJ', 'value': 'FixtureMarkSecret'}})
    api('/api/v1/rules', {'scope': 'personal', 'rule': {'kind': 'PROJ', 'value': '73951'}})
    standalone = shell(124) + '\n' + shell(0)
    protected = shell(73951)
    mixed = 'Живой вопрос 😀' + '\n\n' + shell(3) + '\n\nВторая часть вопроса.'
    quoted = 'Пример XML:\n```xml\n' + shell(5) + '\n```'
    malformed = shell(2).replace('Exit code: ', 'Code: ')
    messages = []
    records = []
    for text in ['Первый вопрос', standalone, mixed, quoted, malformed, protected]:
        messages.append({'role': 'user', 'content': text})
        api('/v1/chat/completions', {'model': 'fixture-model', 'messages': messages},
            {'X-Kaponir-Session': 'background-output-display'})
        row = max(api('/api/v1/ui/events')['events'], key=lambda event: event['id'])
        records.append(row)
        messages.append({'role': 'assistant', 'content': 'Synthetic reply.'})
    session = records[0]['session_id']
    events = [api(f'/api/v1/ui/events/{row["id"]}') for row in records]
    assert events[1]['question_background']['standalone'] is True
    assert len(events[1]['question_background']['blocks']) == 2
    assert events[2]['question_background']['standalone'] is False
    assert all('question_background' not in events[index] for index in (0, 3, 4))
    assert events[5]['question_background']['blocks'][0]['exit_code'] is None
    preview = api('/api/v1/ui/events/conversation', {'ids': [records[5]['id']], 'previews_only': True})[0]
    assert preview['background'] and preview['background_exit'] is None and preview['preview'] is None
    assert '73951' not in json.dumps(preview)
    assert all(row['turn']['step'] == 'user' for row in records)

    def send_isolated(body, session, turn):
        api('/v1/chat/completions', {'model': 'fixture-model', 'messages': [{'role': 'user', 'content': body}]},
            {'X-Kaponir-Session': session, 'X-Kaponir-Turn': turn})
        return max(api('/api/v1/ui/events')['events'], key=lambda event: event['id'])

    old = send_isolated(shell(7), 'singleton-preview', 'old-single')
    grouped_bg = send_isolated(shell(5), 'explicit-group', 'same-turn')
    grouped_human = send_isolated('Человеческий текст в общем ходе', 'explicit-group', 'same-turn')
    assert grouped_bg['turn']['id'] == grouped_human['turn']['id']

    page.goto(base + '/ui/#events')
    choose_preference(page, 'language', 'ru')
    dialog = page.locator('#session-dialog')
    held = []

    def defer_old_preview(route):
        payload = route.request.post_data_json
        if payload.get('previews_only') and payload['ids'] == [old['id']]:
            held.append(route)
        else:
            route.continue_()

    page.route('**/api/v1/ui/events/conversation', defer_old_preview)
    with page.expect_request(lambda request: request.url.endswith('/events/conversation')
                             and request.post_data_json.get('previews_only')):
        page.locator(f'#events-table [data-session-open="{old["session_id"]}"]').click()
    page.keyboard.press('Escape')
    page.locator(f'#events-table [data-session-open="{session}"]').click()
    with page.expect_response(lambda response: response.url.endswith('/events/conversation')
                              and response.request.post_data_json.get('ids') == [old['id']]):
        held[0].continue_()
    page.unroute('**/api/v1/ui/events/conversation', defer_old_preview)
    expect(dialog.locator('.conversation-requests')).to_be_visible()
    radios = dialog.get_by_role('radio')
    expect(radios).to_have_count(6)
    expect(dialog.locator('.conversation-totals')).to_have_text('Сообщений пользователя · 4 · Вызовов в переписке · 6')
    expect(dialog.locator('.conversation-requests legend')).to_have_text('Ход переписки')
    expect(dialog.locator('.conversation-requests label strong').nth(1)).to_have_text('Фоновый вывод · shell · код 124')
    expect(dialog.locator('.conversation-requests label strong').last).to_have_text('Фоновый вывод · shell')
    expect(dialog.locator('.conversation-requests label small').nth(2)).to_contain_text('Сообщение 2')
    radios.first.focus()
    page.keyboard.press('ArrowDown')
    expect(radios.nth(1)).to_be_checked()
    question = dialog.locator('.conversation-question .session-message').first
    blocks = question.locator('details.session-background')
    expect(blocks).to_have_count(2)
    expect(question.locator('h3')).to_have_count(0)
    expect(blocks.first.locator('.message-content')).not_to_be_visible()
    blocks.first.locator('summary').press('Enter')
    expect(blocks.first.locator('.message-content')).to_be_visible()
    assert blocks.first.locator('.message-content').text_content() == shell(124)
    expect(blocks.first.locator('.message-content mark.masked').first).to_contain_text('FixtureMarkSecret')
    expect(blocks.first.locator('script')).to_have_count(0)
    assert page.evaluate('document.body.dataset.bad') is None

    dialog.get_by_role('button', name='Подробности запроса').click()
    inspector = page.locator('#inspector-dialog')
    expect(inspector).to_be_visible()
    inspector.locator('.inspector-pane').first.get_by_role('button', name='Копировать').click()
    expect(inspector.locator('.inspector-pane').first).to_contain_text('FixtureMarkSecret')
    assert page.evaluate('navigator.clipboard.readText()') == events[1]['inspector']['original_request']
    page.keyboard.press('Escape')

    dialog.get_by_role('button', name='Следующее сообщение').click()
    expect(question.locator('h3')).to_have_text('Сообщение клиента')
    expect(question).to_contain_text('Живой вопрос 😀')
    expect(question).to_contain_text('Вторая часть вопроса.')
    expect(blocks).to_have_count(1)
    expect(blocks.locator('summary')).to_have_text('Фоновый вывод · shell · код 3')
    expect(blocks.locator('.message-content')).not_to_be_visible()
    dialog.get_by_role('button', name='Следующее сообщение').click()
    expect(question).to_contain_text('Пример XML')
    expect(blocks).to_have_count(0)

    page.keyboard.press('Escape')
    page.locator(f'#events-table [data-session-open="{grouped_human["session_id"]}"]').click()
    expect(dialog.locator('.conversation-totals')).to_have_text('Сообщений пользователя · 1 · Вызовов в переписке · 2')
    expect(question).to_contain_text('Человеческий текст в общем ходе')
    expect(question.locator('h3')).to_have_text('Сообщение клиента')
    expect(blocks).to_have_count(0)

    page.keyboard.press('Escape')
    choose_preference(page, 'language', 'en')
    page.set_viewport_size({'width': 390, 'height': 844})
    page.locator(f'#events-table [data-session-open="{session}"]').click()
    expect(dialog.locator('.conversation-totals')).to_contain_text('User messages · 4')
    select = dialog.locator('select')
    select.select_option(index=1)
    expect(blocks.first.locator('summary')).to_have_text('Background output · shell · exit code 124')
    assert dialog.evaluate('el => el.scrollWidth <= el.clientWidth + 1')


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('binary', type=Path)
    parser.add_argument('--chromium', default=shutil.which('chromium'))
    args = parser.parse_args()
    binary = args.binary.resolve()
    provider = ThreadingHTTPServer(('127.0.0.1', 0), Provider)
    thread = Thread(target=provider.serve_forever, daemon=True)
    thread.start()
    try:
        with TemporaryDirectory(prefix='kaponir-background-console-') as home:
            port = free_port()
            base = f'http://127.0.0.1:{port}'
            env = {key: value for key, value in os.environ.items() if not key.startswith('KAPONIR_')}

            def api(path, body=None, headers=None):
                request = Request(base + path, data=None if body is None else json.dumps(body).encode(),
                                  headers={'Content-Type': 'application/json', **(headers or {})})
                with urlopen(request, timeout=10) as response:
                    return json.load(response)

            subprocess.run([binary, '--home', home, 'init'], check=True, capture_output=True, env=env)
            process = subprocess.Popen([
                binary, '--home', home, 'serve', '--listen', f'127.0.0.1:{port}',
                '--openai-upstream', f'http://127.0.0.1:{provider.server_port}',
            ], stdout=subprocess.DEVNULL, env=env)
            try:
                wait_for(lambda: api('/api/v1/ui/info'))
                with sync_playwright() as playwright:
                    browser = playwright.chromium.launch(executable_path=args.chromium,
                                                         args=['--no-sandbox'])
                    page = browser.new_page(viewport={'width': 1440, 'height': 960}, locale='ru-RU',
                                            permissions=['clipboard-read', 'clipboard-write'])
                    errors = []
                    page.on('pageerror', lambda error: errors.append(str(error)))
                    check(page, base, api)
                    assert not errors, errors
                    browser.close()
            finally:
                process.terminate()
                process.wait(timeout=15)
    finally:
        provider.shutdown()
        provider.server_close()
        thread.join(timeout=5)
    print('Background output: real console passed RU/EN, desktop/mobile, keyboard, copy and privacy checks.')


if __name__ == '__main__':
    main()
