#!/usr/bin/env python3
"""Live console regression against a local fixture provider (requires Playwright).

python3 scripts/validate_console.py target/debug/kaponir --output artifacts/console
No external models or provider accounts are used.
"""
import argparse
import re
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import urllib.request


def free_port():
    with socket.socket() as s:
        s.bind(('127.0.0.1', 0))
        return s.getsockname()[1]


def wait_for(check, timeout=20):
    deadline = time.monotonic() + timeout
    last = None
    while time.monotonic() < deadline:
        try:
            result = check()
            if result:
                return result
        except Exception as error:
            last = error
        time.sleep(.1)
    raise AssertionError(f'condition timed out: {last}')


def open_review_actions(page):
    toggle = page.locator('#review-actions-toggle')
    if toggle.get_attribute('aria-expanded') == 'false':
        toggle.click()


def choose_preference(page, preference, value):
    menu = page.locator('#menu-toggle')
    if menu.is_visible() and menu.get_attribute('aria-expanded') != 'true':
        menu.click()
    page.locator(f'#{preference}-switch label:has(input[value="{value}"])').click()
    if menu.is_visible() and menu.get_attribute('aria-expanded') == 'true':
        menu.click()


def check_dashboard_filters(browser, base, traffic):
    from playwright.sync_api import expect

    hour_ms = 3_600_000
    latest, older = traffic['events']
    hour = latest['time_ms'] // hour_ms
    current = {**latest, 'time_ms': hour * hour_ms + 2_000}
    error = {**older, 'time_ms': hour * hour_ms, 'outcome': 'error', 'status': 502}
    previous = {**older, 'id': latest['id'] + 1, 'time_ms': hour * hour_ms - 1,
                'streaming': True, 'outcome': 'cancelled'}
    usage = traffic['hours'][-1]['usage']
    buckets = [
        {'hour': hour, 'requests': 2, 'errors': 1, 'usage': usage},
        {'hour': hour - 1, 'requests': 4, 'errors': 0, 'usage': usage},
        {'hour': hour - 48, 'requests': 14, 'errors': 1, 'usage': usage},
    ]

    page = browser.new_page(viewport={'width': 390, 'height': 900}, locale='ru-RU',
                            timezone_id='Asia/Krasnoyarsk', has_touch=True, is_mobile=True)
    page.clock.set_fixed_time(hour * 3600 + 60)

    def metrics_with_history(route):
        response = route.fetch()
        metrics = response.json()
        metrics['traffic'].update(hours=buckets, events=[current, error, previous], active=[])
        route.fulfill(response=response, json=metrics)

    try:
        page.route('**/api/v1/ui/metrics', metrics_with_history)
        page.route(f'**/api/v1/ui/events/{previous["id"]}', lambda route: route.fulfill(json=previous))
        page.goto(base + '/ui/#overview')
        current_bar = page.locator(f'#traffic-bar-hour-{hour}')
        previous_bar = page.locator(f'#traffic-bar-hour-{hour - 1}')
        errors = page.locator('#overview-error-filter')
        reset = page.locator('#overview-filter-reset')
        summary = page.locator('#overview-filter-summary')
        results = page.locator('#recent-events')

        current_bar.press('Enter')
        expect(current_bar).to_have_attribute('aria-pressed', 'true')
        assert page.evaluate('document.documentElement.scrollWidth <= window.innerWidth')
        expect(page.locator('#recent-events-title')).to_be_focused()
        expect(results.locator('[data-request-detail]')).to_have_count(2)
        expect(results.locator(f'[data-request-detail="{previous["id"]}"]')).to_have_count(0)
        results.locator(f'[data-request-detail="{current["id"]}"]').click()
        expect(page.locator('#inspector-dialog')).to_be_visible()
        page.keyboard.press('Escape')
        expect(page.locator('#inspector-dialog')).not_to_be_visible()

        errors.click()
        expect(summary).to_contain_text('Только ошибки')
        expect(results.locator('[data-request-detail]')).to_have_count(1)
        expect(results.locator('.session-children')).to_contain_text('HTTP 502')
        with page.expect_response('**/api/v1/ui/metrics'):
            current_bar.focus()
        expect(current_bar).to_be_focused()
        expect(current_bar).to_have_attribute('aria-pressed', 'true')
        expect(errors).to_have_attribute('aria-pressed', 'true')
        previous_bar.click()
        expect(results).to_contain_text('Ошибок за этот интервал нет')
        errors.click()
        expect(summary).to_contain_text('Детали доступны для 1 из 4')
        expect(results.locator('[data-request-detail]')).to_have_count(1)
        assert results.evaluate('el => el.scrollWidth <= el.clientWidth + 1')
        results.get_by_role('button', name='Подробности').click()
        inspector = page.locator('#inspector-dialog')
        expect(inspector.locator('[data-key=diagnostics]')).to_have_attribute('aria-pressed', 'true')
        expect(inspector).to_contain_text('Завершение не подтверждено')
        expect(inspector).to_contain_text('Kaponir не зафиксировал конец потока SSE')
        expect(inspector).not_to_contain_text('Ошибок не зарегистрировано')
        page.keyboard.press('Escape')

        page.locator('.chart-data summary').click()
        page.locator(f'#traffic-table #traffic-table-hour-{hour}').click()
        expect(current_bar).to_have_attribute('aria-pressed', 'true')
        expect(results.locator('[data-request-detail]')).to_have_count(2)
        page.locator('#period').select_option('168')
        expect(reset).not_to_be_visible()
        page.locator('#traffic-chart').get_by_role('button', name=re.compile('Запросов: 14$')).click()
        expect(summary).to_contain_text('Детали доступны для 0 из 14')
        expect(results).to_contain_text('Детали за этот интервал недоступны')
        choose_preference(page, 'language', 'en')
        expect(summary).to_contain_text('Details are available for 0 of 14')
        reset.click()
        expect(reset).not_to_be_visible()
        expect(results.locator('.session-row')).to_have_count(1)
    finally:
        page.unroute_all(behavior='wait')
        page.close()


def check_session_conversation(page, api, session_id, output):
    from playwright.sync_api import expect
    page.set_viewport_size({'width': 1440, 'height': 960})
    choose_preference(page, 'language', 'ru')
    api('/v1/chat/completions', {'model': 'fixture-model', 'messages': [
        {'role': 'user', 'content': 'Другая смета: 98 500 ₽.'}]}, {'X-Kaponir-Session': 'unrelated'})
    page.locator('#sidebar').get_by_role('link', name='Сессии', exact=True).click()
    expect(page.locator('#page-title')).to_have_text('Сессии')
    button = page.locator('#events-table [data-session-open="' + session_id + '"]')
    button.click()
    dialog = page.locator('#session-dialog')
    expect(dialog.locator('select option')).to_have_count(2)
    requests = dialog.get_by_role('radio')
    expect(requests).to_have_count(2)
    assert dialog.locator('.conversation-requests').evaluate('el => el.scrollWidth <= el.clientWidth + 1')
    assert dialog.locator('.conversation-requests label span').first.bounding_box()['width'] > 100
    expect(requests.last).to_be_checked()
    requests.last.focus()
    page.keyboard.press('ArrowUp')
    expect(requests.first).to_be_checked()
    expect(dialog.locator('.session-messages')).to_contain_text('ConsoleFixture_47')
    expect(dialog.locator('.session-message').first.locator('mark.masked')).to_contain_text('ConsoleFixture_47')
    page.keyboard.press('ArrowDown')
    expect(requests.last).to_be_checked()
    expect(dialog.locator('.session-messages')).to_contain_text('125 000 ₽')
    dialog.get_by_role('button', name='Предыдущее сообщение').click()
    expect(dialog.locator('.session-messages')).to_contain_text('ConsoleFixture_47')
    expect(dialog.locator('.session-messages')).not_to_contain_text('125 000 ₽')
    expect(dialog.get_by_role('button', name='Предыдущее сообщение')).to_be_disabled()
    dialog.get_by_role('button', name='Следующее сообщение').click()
    expect(dialog.locator('.session-message').first).to_contain_text('Проверь смету. Бюджет 125 000 ₽.')
    expect(dialog.locator('.session-message').nth(1)).to_contain_text('Смета принята. Бюджет 125 000 ₽.')
    history = dialog.locator('.session-history')
    expect(history.locator('.message-content')).not_to_be_visible()
    history.locator('summary').click()
    expect(history.locator('.message-content')).to_contain_text('ConsoleFixture_47')
    history.locator('summary').click()
    dialog.screenshot(path=str(output / 'session-conversation.png'))
    # Distinguish two identical literals by their transmitted position and the recorded UTF-8 context.
    marks = page.evaluate("""() => {
        const root=document.createElement('div');
        root.append(...sessionQuestion({inspector:{original_request:'[user]\\nёж Atlas и Atlas',masked_request:'[user]\\nёж ANON_1 и Atlas',last_user_offset:0},
          usage:{masked_items:[{original:'Atlas',token:'ANON_1'}],review_items:[{value:'Atlas',context:'и Atlas',context_span:[3,8]}]}}));
        return [...root.querySelectorAll('mark')].map(m=>[m.textContent,m.classList.contains('masked'),m.classList.contains('uncertain'),m.getAttribute('aria-description')]);
    }""")
    assert marks == [['Atlas',True,False,'Скрыто при передаче'],['Atlas',False,True,'Спорное решение']], marks
    page.set_viewport_size({'width': 390, 'height': 844})
    assert dialog.evaluate('el => el.scrollWidth <= el.clientWidth + 1')
    expect(dialog.get_by_role('button', name='Найти значения в этой сессии')).to_be_visible()
    page.set_viewport_size({'width': 1440, 'height': 960})
    with page.expect_response(lambda r: r.url.endswith('/discover/sessions') and r.request.method == 'POST') as scanned:
        dialog.get_by_role('button', name='Найти значения в этой сессии').click()
    assert scanned.value.request.post_data_json['target'] == {'session': session_id}
    assert scanned.value.request.post_data_json['use_s1'] is False
    assert scanned.value.json()['sessions_analyzed'] == 1
    expect(page.locator('#d-list')).to_contain_text('125 000 ₽')
    expect(page.locator('#d-list')).not_to_contain_text('98 500 ₽')
    expect(page.locator('#discover-input-pane')).not_to_be_visible()
    # Both destinations receive the same snapshot. A consumer cannot mutate
    # the discovery report by editing its copy of the selection.
    keys = scanned.value.json()['report']['finding_keys']
    assert keys and page.evaluate("() => { Discovery.findingKeys.pop(); return Discovery.findingKeys; }") == keys
    with page.expect_response(lambda r: r.url.endswith('/dataset/collect') and r.request.method == 'POST') as collected:
        page.locator('#discover-collect').click()
    assert collected.value.ok and collected.value.request.post_data_json['keys'] == keys
    with page.expect_response(lambda r: r.url.endswith('/review/selection') and r.request.method == 'POST') as selection:
        page.locator('#discover-findings').click()
    assert selection.value.ok and selection.value.request.post_data_json['keys'] == ','.join(keys)
    expect(page.locator('#review-list')).to_contain_text('125 000 ₽')
    expect(page.locator('#review-list')).not_to_contain_text('98 500 ₽')
    unknown = api('/api/v1/ui/discover/sessions', {'target': {'session': 'unrecorded-session'}, 'remember': False, 'use_s1': False})
    assert unknown['sessions_analyzed'] == 0 and not unknown['report']['suggestions']
    page.locator('[data-tab=events]').click()
    with page.expect_response(lambda r: r.url.endswith('/discover/sessions') and r.request.method == 'POST') as all_sessions:
        page.locator('#events-scan-all').click()
    assert all_sessions.value.json()['sessions_analyzed'] == 2
    expect(page.locator('#d-list')).to_contain_text('98 500 ₽')
    page.get_by_role('button', name='К списку сессий').click()
    expect(page.locator('#page-title')).to_have_text('Сессии')

    question = 'Проверь параметры Helm.'
    chain = [{'role':'user', 'content':question}]
    def send_step():
        api('/v1/chat/completions', {'model':'fixture-model', 'messages':chain}, {'X-Kaponir-Session':'agent-steps'})
    send_step()
    for index in range(5):
        call_id = f'read-{index}'
        chain.extend([{'role':'assistant', 'content':None, 'tool_calls':[{'id':call_id, 'type':'function',
                       'function':{'name':'read_file','arguments':'{}'}}]},
                      {'role':'tool','tool_call_id':call_id,'content':"dbPassword: 'test''fixture'"}])
        send_step()
    latest = max(api('/api/v1/ui/events')['events'], key=lambda row:row['id'])
    page.locator('#events-refresh').click()
    page.locator('#events-table [data-session-open="'+latest['session_id']+'"]').click()
    expect(dialog.locator('.conversation-totals')).to_have_text('Сообщений пользователя · 1 · Вызовов в переписке · 6')
    expect(dialog.locator('.session-message').first).to_contain_text(question)
    expect(dialog.locator('.conversation-timeline .reply')).to_have_count(6)
    expect(dialog.locator('.conversation-tool summary code')).to_have_text(['read_file'] * 5)
    steps = dialog.locator('.session-steps:not(.session-service-log)')
    steps.locator(':scope > summary').focus()
    page.keyboard.press('Enter')
    expect(steps.get_by_text('Результат инструмента', exact=True)).to_have_count(5)
    expect(steps.locator('tbody th code')).to_have_text(['read_file'] * 5)
    expect(steps.get_by_role('columnheader')).to_have_text(['Запрос','Начало','Состояние','Замены'])
    steps.locator('tbody').last.get_by_role('button', name=f'Запрос {latest["id"]}', exact=True).click()
    wire = page.locator('#inspector-dialog .inspector-pane').last.locator('.inspector-pane-content')
    # Tool output is never collapsed, even when earlier results are identical.
    expect(wire.locator('details')).to_have_count(0)
    expect(wire.locator('mark').filter(has_text='ANON_SECRET_').first).to_be_visible()
    expect(wire.locator('mark').filter(has_text='ANON_SECRET_').last).to_be_visible()
    expect(wire).not_to_contain_text("test''fixture")
    page.keyboard.press('Escape')
    expect(steps.locator('tbody').first).to_be_visible()
    page.keyboard.press('Escape')


def check_replayed_question(page, api, output):
    from playwright.sync_api import expect
    question = 'Проверь конфигурацию.'
    history = [{'role':'user','content':question}]
    session = {'X-Kaponir-Session':'replayed-question'}
    def send():
        return api('/v1/chat/completions', {'model':'fixture-model','messages':history}, session)
    first = send()['choices'][0]['message']
    second = send()['choices'][0]['message']  # the very same human submission on the wire
    history.extend([second, {'role':'tool','tool_call_id':'read-settings','content':'resources.limits.memory = 512Mi'}])
    send()
    latest = max(api('/api/v1/ui/events')['events'], key=lambda r:r['id'])
    page.locator('#events-refresh').click()
    page.locator('#events-table [data-session-open="'+latest['session_id']+'"]').click()
    dialog = page.locator('#session-dialog')
    expect(dialog.locator('.conversation-totals')).to_have_text('Сообщений пользователя · 1 · Вызовов в переписке · 3')
    expect(dialog.locator('.session-message:not(.reply) .message-content')).to_have_text(question)
    timeline = dialog.locator('.conversation-timeline')
    replies = timeline.locator('.reply .message-content')
    expect(replies).to_have_text([first['content'],second['content'],'Лимит памяти задан.'])
    expect(timeline).not_to_contain_text('private reasoning fixture')
    tool = timeline.locator('.conversation-tool')
    expect(tool).to_have_count(1)
    tool_group = timeline.locator('.conversation-tool-group')
    expect(tool_group.locator(':scope > summary')).to_have_text('Результаты инструментов · 1')
    expect(tool.locator('summary')).not_to_be_visible()
    tool_group.locator(':scope > summary').press('Enter')
    expect(tool.locator('summary')).to_contain_text('read_file')
    tool.locator('summary').focus()
    page.keyboard.press('Enter')
    expect(tool.locator('pre')).to_have_text(['{"path":"values.yaml"}','resources.limits.memory = 512Mi'])
    expect(tool.locator('.tool-source')).to_have_text(['Аргументы', 'Результат'])
    # The call comes from the previous response, the result from the next request.
    ids = sorted(row['id'] for row in api('/api/v1/ui/events')['events'] if row['session_id']==latest['session_id'])
    inspector = page.locator('#inspector-dialog')
    for label, ident, tab in [('Аргументы', ids[1], 'response'), ('Результат', ids[2], 'request')]:
        source = tool.get_by_role('button', name=re.compile('^' + label))
        source.press('Enter')
        expect(inspector.locator('.inspector-header h3')).to_contain_text(f'Запрос {ident} ·')
        expect(inspector.locator(f'[data-key="{tab}"]')).to_have_attribute('aria-pressed', 'true')
        page.keyboard.press('Escape')
        expect(source).to_be_focused()
    tool.locator('summary').focus()
    send()  # replay a tool callback while its details are open
    expect(dialog.locator('.conversation-totals')).to_have_text('Сообщений пользователя · 1 · Вызовов в переписке · 4',timeout=15000)
    expect(replies).to_have_text([first['content'],second['content'],'Лимит памяти задан.','Проверка завершена.'])
    expect(tool).to_have_count(1)
    expect(tool.locator('pre').last).to_be_visible()
    expect(tool.locator('summary')).to_be_focused()
    expect(dialog.locator('.session-message:not(.reply)')).to_have_count(1)
    dialog.screenshot(path=str(output/'conversation-agent-turn.png'))
    history.extend([{'role':'assistant','content':'Проверка завершена.'},{'role':'user','content':question}])
    send()  # a genuine next user turn, even though the words are identical
    expect(dialog.locator('.conversation-totals')).to_have_text('Сообщений пользователя · 2 · Вызовов в переписке · 5',timeout=15000)
    dialog.get_by_role('button',name='Следующее сообщение').click()
    expect(replies).to_have_text(['Проверяю конфигурацию ещё раз.'])
    expect(tool).to_have_count(0)
    expect(dialog.locator('.conversation-requests label strong')).to_have_text([question,question])
    page.keyboard.press('Escape')
    # Service calls, parallel replies and a failed call have distinct timeline semantics.
    activity = page.evaluate('''() => {
        const makeRow=(id,start,end,outcome="ok")=>({id,started_at_ms:start,time_ms:end,outcome});
        const rows=[makeRow(1,10,40),makeRow(2,20,30),makeRow(3,50,60,"error"),{...makeRow(4,10,11),request_kind:"count_tokens"}];
        const details=new Map(rows.slice(0,2).map(r=>[r.id,{reply:{parts:[{kind:"text",text:String(r.id)}]}}]));
        const result={id:"r",name:"read",result:"original"};
        details.get(1).tools=[result];
        details.get(2).tools=[result,{...result,result:"changed"}];
        return conversationActivity(rows,details).map(a=>[a.row.id,a.kind]);
    }''')
    assert activity == [[1,'result'],[2,'result'],[2,'text'],[1,'text'],[3,'status']], activity
    # Retention notices must never split a run of tools or separate a call from its result.
    clipped = page.evaluate('''() => {
        const rows=[1,2,3,4].map(id=>({id,started_at_ms:id*10,time_ms:id*10+1,outcome:"ok"}));
        const call=id=>({kind:"call",id,name:id,text:"args-"+id});
        const result=id=>({id,result:"output-"+id,failed:id==="b"});
        const details=new Map([
          [1,{reply:{parts:[call("a"),call("b")],truncated:true}}],
          [2,{tools:[result("b"),result("a")],reply:{parts:[call("c")],truncated:true}}],
          [3,{tools:[result("c")],reply:{parts:[],truncated:true}}],
          [4,{reply:{parts:[{kind:"text",text:"partial"}],truncated:true}}]
        ]);
        const view=activityTimeline(rows,details);
        return {
          kinds:[...view.children].map(el=>el.dataset.kind),
          errors:view.querySelector(".conversation-tool-group > summary small")?.textContent,
          tools:[...view.querySelectorAll(".conversation-tool")].map(el=>[
            ...[...el.querySelectorAll("pre")].map(pre=>pre.textContent),el.querySelectorAll(".reply-limit").length]),
          partial:view.querySelector(".reply .reply-limit")?.textContent
        };
    }''')
    assert clipped == {'kinds':['tools','text'], 'errors':'Ошибок · 1',
                       'tools':[['args-a','output-a',0],['args-b','output-b',1],['args-c','output-c',1]],
                       'partial':'Ответ сохранён частично'}, clipped
    return latest['session_id']


def check_second_message_masks(page, api):
    from playwright.sync_api import expect
    first_value, second_value = 'FirstTurnFixture', 'SecondTurnFixture'
    for value in (first_value, second_value):
        api('/api/v1/rules', {'scope':'team','rule':{'kind':'PROJ','value':value}})
    session = {'X-Kaponir-Session':'two-masked-turns'}
    messages = [{'role':'system','content':'Ответь кратко.'},
                {'role':'user','content':f'Проверь {first_value}.'}]
    api('/v1/chat/completions', {'model':'fixture-model','messages':messages}, session)
    messages.extend([{'role':'assistant','content':'Первый проект проверен.'},
                     {'role':'user','content':f'Теперь проверь {second_value}.'}])
    api('/v1/chat/completions', {'model':'fixture-model','messages':messages}, session)
    latest = max(api('/api/v1/ui/events')['events'], key=lambda r:r['id'])
    detail = api(f'/api/v1/ui/events/{latest["id"]}')
    token = next(m['token'] for m in detail['usage']['masked_items'] if m['original'] == second_value)
    page.locator('#events-refresh').click()
    page.locator(f'#events-table [data-session-open="{latest["session_id"]}"]').click()
    dialog = page.locator('#session-dialog')
    expect(dialog.locator('input[name="conversation-turn"]')).to_have_count(2)
    dialog.locator('.conversation-requests label').nth(1).click()
    expect(dialog.locator('.conversation-question .session-message mark.masked')).to_have_text(second_value)
    masks = dialog.locator('.session-masks')
    expect(masks.locator('summary')).to_have_text('Что было скрыто · 1')
    masks.locator('summary').press('Enter')
    expect(masks.locator('dd')).to_have_text([second_value, token])
    page.keyboard.press('Escape')


def check_session_inspector(page, api, base):
    from playwright.sync_api import expect
    session = {'X-Kaponir-Session':'inspector-regression'}
    api('/api/v1/rules', {'scope':'team','rule':{'kind':'PROJ','value':'InspectorProject'}})
    source = 'Проверка InspectorProject.\n' + '\n'.join(f'Строка {i} отчёта.' for i in range(70))
    past = {'role':'user','content':'Открой /srv/qzworkitem/log.txt перед публикацией.'}
    api('/v1/chat/completions', {'model':'fixture-model','messages':[past,
        {'role':'assistant','content':'Проверю журнал.'},{'role':'user','content':source}]}, session)
    api('/v1/chat/completions', {'model':'fixture-model','messages':[
        {'role':'user','content':'Верни первое значение сравнения.'}]}, session)
    event = max(api('/api/v1/metrics')['traffic']['events'], key=lambda row:row['id'])
    detail = api('/api/v1/ui/events/'+str(event['id']))
    assert not detail['usage']['masked_items'] and len(detail['usage']['restore_marks']) == 1
    page.context.grant_permissions(['clipboard-read','clipboard-write'], origin=base)
    page.locator('#sidebar [data-tab=events]').click()
    entry = page.locator('#events-table [data-session-open="'+event['session_id']+'"]')
    entry.click()
    dialog = page.locator('#session-dialog')
    dialog.get_by_role('button', name='Подробности запроса').click()
    viewer = page.locator('#inspector-dialog')
    viewer.locator('[data-key=response]').click()
    panes = viewer.locator('.inspector-pane-content')
    expect(panes.last.locator('mark')).to_have_text('InspectorProject')
    expect(panes.first.locator('mark')).to_have_text(detail['usage']['restore_marks'][0]['token'])
    page.keyboard.press('Escape')
    expect(dialog).to_be_visible()
    dialog.locator('.conversation-requests').get_by_role('button', name='Спорное решение детектора').first.click()
    decision = dialog.locator('.question-reading .session-decision')
    expect(decision.locator('summary')).to_be_focused()
    expect(decision.locator('summary code')).to_have_text('qzworkitem')
    expect(decision.locator('blockquote mark')).to_have_text('qzworkitem')
    expect(decision.locator('.decision-meta')).to_contain_text('Оценка детектора')
    expect(viewer).not_to_be_visible()
    decision.get_by_role('button',name='Показать в тексте').click()
    mark = dialog.locator('.session-history button:focus')
    expect(mark).to_have_text('qzworkitem')
    mark.press('Enter')
    expect(decision.locator('summary')).to_be_focused()
    expect(viewer).not_to_be_visible()
    steps = dialog.locator('.session-steps:not(.session-service-log)')
    steps.locator(':scope > summary').click()
    log_decision = steps.locator('.log-decision .session-decision')
    expect(log_decision.locator('summary code')).to_have_text('qzworkitem')
    log_decision.locator('summary').press('Enter')
    expect(log_decision.locator('blockquote mark')).to_have_text('qzworkitem')
    expect(viewer).not_to_be_visible()
    steps.locator('.log-request').click()
    expect(viewer).to_be_visible()
    expect(panes.first.locator('mark').filter(has_text='InspectorProject')).to_have_count(1)
    expect(panes.last.locator('mark').filter(has_text='PROJ')).to_have_count(1)
    panes.first.evaluate('el=>{el.scrollTop=el.scrollHeight}')
    wait_for(lambda:panes.last.evaluate('el=>el.scrollTop>0 && Math.abs(el.scrollHeight-el.clientHeight-el.scrollTop)<2'))
    panes.last.evaluate('el=>{el.scrollTop=0}')
    wait_for(lambda:panes.first.evaluate('el=>el.scrollTop<1'))
    sync = viewer.get_by_role('checkbox', name='Синхронная прокрутка')
    sync.uncheck()
    viewer.locator('[data-key=response]').click()
    expect(sync).not_to_be_checked()
    viewer.locator('[data-key=request]').click()
    sync.check()
    viewer.get_by_role('button', name='JSON').click()
    expect(sync).to_be_disabled()
    viewer.locator('.inspector-pane').last.get_by_role('button', name='Копировать').click()
    assert json.loads(page.evaluate('navigator.clipboard.readText()'))['model'] == 'fixture-model'
    viewer.get_by_role('button', name='Текст', exact=True).click()
    expect(sync).to_be_enabled()
    page.keyboard.press('Escape')
    page.keyboard.press('Escape')


def check_repeated_system_prompt(page, api):
    from playwright.sync_api import expect
    prompts = 'Synthetic system\n\n[user]\nThis is still system text.'
    headers = {'X-Kaponir-Session':'inspector-repeated-system'}

    def send(system, user, session=headers):
        api('/v1/chat/completions', {'model':'fixture-model','messages':[
            {'role':'system','content':system}, {'role':'user','content':user},
        ]}, session)
        return max(api('/api/v1/metrics')['traffic']['events'], key=lambda row:row['id'])

    first = send(prompts, 'First question')
    send(prompts, 'Unrelated chat', {'X-Kaponir-Session':'unrelated-system'})
    repeated = send(prompts, 'Second question')
    changed = send(prompts + ' Changed.', 'Third question')
    page.locator('#sidebar [data-tab=events]').click()
    page.locator('#events-refresh').click()
    page.locator(f'#events-table [data-session-open="{repeated["session_id"]}"]').wait_for()
    viewer = page.locator('#inspector-dialog')
    accordions = viewer.locator('.inspector-system-prompt')

    page.evaluate('(id)=>window.openInspector(id,"request")', repeated['id'])
    expect(accordions).to_have_count(2)
    summary = accordions.first.locator('summary')
    expect(summary).to_have_text('Системный промпт не изменился')
    expect(accordions.first.locator('div')).not_to_be_visible()
    expect(viewer.locator('.inspector-pane-content').first).to_contain_text('Second question')
    summary.press('Enter')
    expect(accordions.first.locator('div')).to_be_visible()
    assert accordions.first.locator('div').text_content().endswith(prompts)
    page.keyboard.press('Escape')

    for event in (first, changed):
        page.evaluate('(id)=>window.openInspector(id,"request")', event['id'])
        expect(viewer).to_be_visible()
        expect(accordions).to_have_count(0)
        expect(viewer.locator('.inspector-pane-content').first).to_contain_text('This is still system text.')
        page.keyboard.press('Escape')

    # Same leading system prompt with a tool result that clips both stored
    # transcripts and the pretty-printed provider payload.
    long_prompt = 'Русский системный промпт 😀. ' + 'Fixed instruction. ' * 1250
    send(long_prompt, 'Inspect an example', {})
    for index, label in enumerate(['First retained tool result', 'Second retained tool result'], 1):
        call_id = f'inspector-long-tool-{index}'
        api('/v1/chat/completions', {'model':'fixture-model','messages':[
            {'role':'system','content':long_prompt},
            {'role':'user','content':'Inspect an example'},
            {'role':'assistant','content':'Checking','tool_calls':[
                {'id':call_id,'type':'function','function':{'name':'lookup','arguments':'{}'}}]},
            {'role':'tool','tool_call_id':call_id,'content':label + ' ' + 'clip ' * 2400},
        ]})
        latest = max(api('/api/v1/metrics')['traffic']['events'], key=lambda row:row['id'])
        assert latest['session_source'] == 'inferred' and latest['turn']['step'] == 'tool'
        saved = api(f"/api/v1/ui/events/{latest['id']}")['inspector']
        for key in ['original_request', 'masked_request', 'masked_payload_json']:
            assert saved[key].endswith('… [truncated]'), key
        page.locator('#events-refresh').click()
        page.locator(f'#events-table [data-session-open="{latest["session_id"]}"]').wait_for()
        page.evaluate('(id)=>window.openInspector(id,"request")', latest['id'])
        expect(viewer.locator('.inspector-pane-content').first.locator('details').first).to_be_visible()
        expect(viewer.locator('.inspector-pane-content').last.locator('details').first).to_be_visible()
        for pane in viewer.locator('.inspector-pane-content').all():
            for fold in pane.locator('details').all():
                expect(fold).not_to_contain_text(label)
            expect(pane).to_contain_text(label)
        page.keyboard.press('Escape')


def check_original_system_fold_and_navigation(page, api, base, output):
    from playwright.sync_api import expect
    shared = ('Синтетическая инструкция 😀. ' * 3 + '\r\n') * 4
    results = []
    for tail in ['old tail', 'new tail']:
        api('/v1/chat/completions', {'model':'fixture-model','messages':[
            {'role':'system','content':shared},
            {'role':'user','content':tail},
        ]}, {'X-Kaponir-Session':'inspector-system-navigation'})
        row = max(api('/api/v1/metrics')['traffic']['events'], key=lambda r:r['id'])
        results.append(api('/api/v1/ui/events/' + str(row['id'])))
    first, latest = results
    saved = latest['inspector']
    assert saved['original_blocks'] and saved['masked_blocks'] and saved['original_request'].endswith('new tail')
    page.context.grant_permissions(['clipboard-read','clipboard-write'], origin=base)
    page.locator('#sidebar [data-tab=events]').click()
    page.locator('#events-refresh').click()
    page.locator(f'#events-table [data-session-open="{latest["session_id"]}"]').click()
    page.locator('#session-dialog').get_by_role('button',name='Подробности запроса').click()
    viewer = page.locator('#inspector-dialog')
    viewer.locator('[data-key=request]').click()
    pane = viewer.locator('.inspector-pane').first
    fold = pane.locator('details')
    expect(fold).to_have_count(1)
    expect(fold.locator('div')).not_to_be_visible()
    summary = fold.locator('summary')
    expect(summary).to_have_text('Системный промпт не изменился')
    assert 'new tail' in pane.inner_text() and shared[:18] not in pane.inner_text()
    summary.press('Space')
    expect(fold.locator('div')).to_be_visible()
    assert fold.locator('div').text_content() == '[system]\n' + shared
    summary.press('Enter')
    expect(fold.locator('div')).not_to_be_visible()
    pane.get_by_role('button',name='Копировать').click()
    # Browser clipboard uses platform line endings; intercept copy as well to
    # verify the application passes the precise saved CRLF string.
    assert page.evaluate('navigator.clipboard.readText()').replace('\r\n','\n') == saved['original_request'].replace('\r\n','\n')
    page.evaluate("""() => { const old = navigator.clipboard.writeText.bind(navigator.clipboard);
        navigator.clipboard.writeText = text => { window.__foldCopied=text; return old(text); }; }""")
    pane.get_by_role('button',name='Копировать').click()
    assert page.evaluate('window.__foldCopied') == saved['original_request']
    page.screenshot(path=str(output/'original-fold-ru.png'))
    page.keyboard.press('Escape')
    page.keyboard.press('Escape')
    choose_preference(page, 'language', 'en')
    page.evaluate('(id)=>window.openInspector(id,"request")',latest['id'])
    expect(pane.locator('summary')).to_have_text('System prompt unchanged')
    page.keyboard.press('Escape')
    # Stale detail must not reopen/replace the newer selected request.
    page.evaluate("""([oldId,newId]) => { const originalFetch=window.fetch;
        let release; const gate=new Promise(r=>release=r);
        let trap=true;
        window.fetch=async (...args)=>{if(trap && String(args[0]).endsWith('/events/'+oldId)){
            trap=false; await gate;} return originalFetch(...args); };
        window.__race=(async()=>{const old=window.openInspector(oldId,"request");
            await window.openInspector(newId,"request"); release(); await old; window.fetch=originalFetch;})();
    }""",[first['id'],latest['id']])
    page.evaluate('window.__race')
    expect(viewer.locator('h3')).to_contain_text(str(latest['id']))
    expect(pane.locator('summary')).to_have_text('System prompt unchanged')
    # Closing and re-opening synchronously must not let the prior queued
    # close event cancel the newer request. Hold the predecessor until the
    # user has focused the original: text must not move, and an action remains.
    page.evaluate("""async ([oldId,newId]) => {
        const f=window.fetch; let release;
        const gate=new Promise(resolve=>release=resolve);
        window.fetch=async (...args)=>{
            if(String(args[0]).endsWith('/events/'+newId)) await new Promise(r=>setTimeout(r,50));
            if(String(args[0]).endsWith('/events/'+oldId)) await gate;
            return f(...args);
        };
        window.__releaseFold=()=>{ release(); window.fetch=f; };
        document.querySelector('#inspector-dialog').close();
        await window.openInspector(newId,"request");
    }""", [first['id'],latest['id']])
    pane.locator('.inspector-pane-content').focus()
    page.evaluate('window.__releaseFold()')
    action=viewer.get_by_role('button',name='Collapse system prompt')
    expect(action).to_be_visible()
    expect(pane.locator('details')).to_have_count(0)
    action.press('Enter')
    expect(pane.locator('details summary')).to_be_focused()
    expect(pane.locator('details div')).not_to_be_visible()
    page.keyboard.press('Escape')


def check_visible_non_system_history(page, api):
    from playwright.sync_api import expect
    choose_preference(page, 'language', 'ru')
    common = {
        role: 'Synthetic repeated '+role+' text. '+('Long single-message prefix 😀.\n' * 8)
        for role in ('developer','user','assistant','tool')
    }
    retained = [
        {'role':role,'content':body,**({'tool_call_id':'fixture-output'} if role=='tool' else {})}
        for role,body in common.items()
    ]
    system_prefix = 'Shared system lead must not fold if the last line changes.\n' * 8
    viewer = page.locator('#inspector-dialog')
    for session, systems in (
        ('inspector-visible-history', [None,None]),
        ('inspector-changed-system-line', [system_prefix+'Previous system line.',system_prefix+'Changed system line.']),
    ):
        for index,system in enumerate(systems):
            messages = ([{'role':'system','content':system}] if system else []) + retained + [
                {'role':'user','content':f'New text for step {index}.'},
            ]
            api('/v1/chat/completions', {'model':'fixture-model','messages':messages}, {'X-Kaponir-Session':session})
        row = max(api('/api/v1/metrics')['traffic']['events'],key=lambda item:item['id'])
        page.locator('#sidebar [data-tab=events]').click()
        page.locator('#events-refresh').click()
        page.locator(f'#events-table [data-session-open="{row["session_id"]}"]').wait_for()
        page.evaluate('(id)=>window.openInspector(id,"request")',row['id'])
        expect(viewer.locator('h3')).to_contain_text(str(row['id']))
        expect(viewer.locator('.inspector-pane-content')).to_have_count(2)
        for pane in viewer.locator('.inspector-pane-content').all():
            expect(pane.locator('details')).to_have_count(0)
            visible = pane.inner_text()
            for role,body in common.items():
                assert f'[{role}]' in visible and body.split('\n',1)[0] in visible
            assert 'New text for step 1.' in visible
            if systems[-1]:
                assert system_prefix.split('\n',1)[0] in visible and 'Changed system line.' in visible
        page.keyboard.press('Escape')


def check_linked_disclosures(page, api, base, output):
    from playwright.sync_api import expect
    secret = 'SyntheticVeryLongMaskTermFixtureOnly'
    api('/api/v1/rules', {'scope':'personal','rule':{'kind':'PROJ','value':secret}})
    instructions = ''.join(f'Synthetic line {i} contains {secret}.\n' for i in range(49))
    history = 'Earlier question stays the same.'
    tail_prefix = ''.join(f'Synthetic tool line {i:04d} unchanged on both requests.\n' for i in range(30))
    for turn in ['Old response.', 'Edited response.']:
        api('/v1/chat/completions', {'model':'fixture-model','messages':[
            {'role':'system','content':instructions},
            {'role':'user','content':history},
            {'role':'assistant','content':turn},
            {'role':'tool','tool_call_id':'synthetic-tool','content':tail_prefix + 'Changed tail: ' + turn +
                ''.join(f'\nTail line {i:04d}: 0123456789abcdefghijklmnopqrstuvwxyz' for i in range(900))},
        ]}, {'X-Kaponir-Session':'inspector-linked-fixture'})
    row = max(api('/api/v1/metrics')['traffic']['events'],key=lambda r:r['id'])
    detail = api(f'/api/v1/ui/events/{row["id"]}')
    saved = detail['inspector']
    a,b = saved['original_request'],saved['masked_request']
    assert len(a.encode()) == len(b.encode()) == 32783 and a.endswith('… [truncated]') and b.endswith('… [truncated]')
    assert b.count('ANON_PROJ_') == 49 and 'ANON_PROJ_' not in a
    assert a.splitlines()[-2] != b.splitlines()[-2] and a.count('Tail line') != b.count('Tail line')
    page.context.grant_permissions(['clipboard-read','clipboard-write'], origin=base)
    page.locator('#sidebar [data-tab=events]').click()
    page.locator('#events-refresh').click()
    page.locator(f'#events-table [data-session-open="{row["session_id"]}"]').wait_for()
    page.evaluate('(id)=>window.openInspector(id,"request")', row['id'])
    dialog = page.locator('#inspector-dialog')
    left,right = dialog.locator('.inspector-pane').first,dialog.locator('.inspector-pane').last
    a_folds,b_folds = left.locator('details'),right.locator('details')
    expect(a_folds).to_have_count(1)
    expect(b_folds).to_have_count(1)
    expect(dialog.locator('.inspector-preview-limit')).to_have_text(['Сохранённый снимок обрезан']*2)
    expect(dialog.get_by_text('У каждого снимка свой предел в 32 КиБ.',exact=False)).to_be_visible()

    a_folds.first.locator('summary').press('Enter')
    expect(b_folds.first.locator('div')).to_be_visible()
    expect(a_folds.first.locator('summary')).to_be_focused()
    expect(a_folds.first.locator('mark').first).to_have_text(secret)
    expect(b_folds.first.locator('mark').first).to_contain_text('ANON_PROJ_')
    b_folds.first.locator('summary').press('Space')
    expect(a_folds.first.locator('div')).not_to_be_visible()
    expect(b_folds.first.locator('summary')).to_be_focused()

    # Delayed native toggle notifications cannot resurrect the first state.
    a_folds.first.evaluate('''el => {
      const summary=el.querySelector('summary');
      el.addEventListener('toggle',()=>{ if (el.open) summary.click(); },{once:true});
      summary.click();
    }''')
    expect(a_folds.first.locator('div')).not_to_be_visible()
    expect(b_folds.first.locator('div')).not_to_be_visible()

    # Three quick native activations share one state, even before the
    # asynchronous DOM toggle notifications run.
    states = dialog.evaluate("""el => {
      const folds=[...el.querySelectorAll('.inspector-pane')].map(p=>p.querySelector('details'));
      return [1,0,0].map(i=>{ folds[i].querySelector('summary').click(); return folds.map(d=>d.open); });
    }""")
    assert states == [[True,True],[False,False],[True,True]]
    expect(b_folds.first.locator('div')).to_be_visible()
    b_folds.first.locator('summary').press('Space')
    expect(a_folds.first.locator('div')).not_to_be_visible()

    # A never-opened peer cannot overwrite a real activation when JSON
    # immediately replaces the peer, before the queued toggle event runs.
    dialog.evaluate('''el => {
      el.querySelector('.inspector-pane:first-child details summary').click();
      el.querySelector('.inspector-pane:last-child [aria-pressed]').click();
    }''')
    expect(right.locator('details')).to_have_count(0)
    expect(a_folds.first.locator('div')).to_be_visible()
    right.get_by_role('button',name='Текст',exact=True).click()
    expect(b_folds.first.locator('div')).to_be_visible()
    a_folds.first.locator('summary').press('Enter')
    expect(b_folds.first.locator('div')).not_to_be_visible()

    # All history must stay visible, even while the system preface is closed.
    for pane in (left,right):
        text = pane.locator('.inspector-pane-content').inner_text()
        assert history in text and 'Edited response.' in text and 'Synthetic tool line 0000' in text

    # Scroll sync is separate. Linked state survives an absent peer.
    dialog.get_by_role('checkbox', name='Синхронная прокрутка').uncheck()
    b_folds.first.locator('summary').press('Enter')
    expect(a_folds.first.locator('div')).to_be_visible()
    right.get_by_role('button',name='JSON').click()
    expect(right.locator('details')).to_have_count(0)
    a_folds.first.locator('summary').press('Space')
    right.get_by_role('button',name='Текст',exact=True).click()
    expect(b_folds.first.locator('div')).not_to_be_visible()
    expect(a_folds.first.locator('div')).not_to_be_visible()
    for pane, text in [(left,a), (right,b)]:
        pane.get_by_role('button',name='Копировать').click()
        assert page.evaluate('navigator.clipboard.readText()') == text
    page.screenshot(path=str(output/'inspector-linked-independent-cuts.png'))
    page.keyboard.press('Escape')
    choose_preference(page, 'language', 'en')
    page.evaluate('(id)=>window.openInspector(id,"request")', row['id'])
    expect(dialog.get_by_text('Each preview has its own 32 KiB limit.',exact=False)).to_be_visible()
    expect(a_folds.last.locator('div')).not_to_be_visible()
    expect(b_folds.first.locator('div')).not_to_be_visible()
    page.keyboard.press('Escape')


def check_inline_decisions(page, api, output):
    from playwright.sync_api import expect
    question = 'Проверь пути в отчёте сборки.'
    history = [{'role': 'user', 'content': question}]
    def send():
        return api('/v1/chat/completions', {'model':'fixture-model','messages':history}, {'X-Kaponir-Session':'inline-decisions'})
    send()
    history.extend([{'role':'assistant','content':None,'tool_calls':[{'id':'read-log','type':'function',
                     'function':{'name':'read_file','arguments':'{"path":"build.log"}'}}]},
                    {'role':'tool','tool_call_id':'read-log','content':'Журнал /srv/qzworkitem/log.txt. Копия /srv/qzbuildcache/build.log.'}])
    send()
    latest = max(api('/api/v1/ui/events')['events'],key=lambda r:r['id'])
    ident = latest['id']
    assert not latest['usage'].get('review_items')
    refs = api('/api/v1/ui/events/'+str(ident))['usage']['review_items']
    assert len(refs)>=2, refs
    batch_url = '/api/v1/ui/events/conversation'
    assert api(batch_url,{'ids':[ident]})[0]['review_items']==refs
    assert 'review_items' not in api(batch_url,{'ids':[ident],'previews_only':True})[0]
    choose_preference(page,'theme','light')
    page.locator('#events-refresh').click()
    page.locator(f'#events-table [data-session-issues="{latest["session_id"]}"]').click()
    page.locator(f'#events-table [data-request-review="{ident}"]').press('Enter')
    expect(page.locator('#inspector-dialog [data-key=review]')).to_have_attribute('aria-pressed', 'true')
    expect(page.locator('#inspector-dialog .review-card').first).to_contain_text('Спорное решение детектора')
    page.keyboard.press('Escape')
    page.locator('#events-table [data-session-open="'+latest['session_id']+'"]').click()
    dialog = page.locator('#session-dialog')
    expect(dialog.locator('.session-message:not(.reply) .message-content')).to_have_text(question)
    decision = dialog.locator('.question-reading .session-decision')
    expect(decision.locator('summary code')).to_have_text(refs[0]['value'])
    picker = decision.get_by_role('combobox')
    picker.select_option('1')
    expect(decision.locator('summary code')).to_have_text(refs[1]['value'])
    label = 'Замаскировано' if refs[1]['applied']=='mask' else 'Оставлено в тексте'
    expect(decision.locator('.decision-action')).to_have_text(label)
    decision.locator('.decision-source').click()
    log = dialog.locator('.session-steps:not(.session-service-log)')
    log_card = log.locator(f'[data-decision="log-{ident}"]')
    expect(log_card.locator('summary')).to_be_focused()
    expect(log_card.locator('blockquote mark')).to_have_text(refs[1]['value'])
    expect(log_card.locator('.decision-action')).to_have_text(label)
    log_card.get_by_role('combobox').select_option('0')
    expect(decision.locator('summary code')).to_have_text(refs[0]['value'])
    picker.select_option('1')
    expect(log_card.get_by_role('combobox')).to_have_value('1')
    expect(page.locator('#inspector-dialog')).not_to_be_visible()
    log_card.locator('summary').click()
    dialog.locator('.inspector-body').evaluate('el=>el.scrollTop=0')
    dialog.screenshot(path=str(output/'session-decisions-light.png'))
    page.evaluate("applyTheme('dark')")
    dialog.screenshot(path=str(output/'session-decisions-dark.png'))
    log_card.locator('summary').press('Enter')
    log_picker = log_card.get_by_role('combobox')
    log_picker.focus()
    send()
    expect(dialog.locator('.conversation-totals')).to_contain_text('Вызовов в переписке · 3',timeout=15000)
    expect(log.locator('tbody')).to_have_count(3)
    expect(log_picker).to_be_focused()
    expect(log_picker).to_have_value('1')
    expect(decision.locator('summary code')).to_have_text(refs[1]['value'])
    expect(log_card.locator('blockquote mark')).to_have_text(refs[1]['value'])
    page.set_viewport_size({'width':390,'height':844})
    assert dialog.evaluate('el=>el.scrollWidth<=el.clientWidth+1')
    page.set_viewport_size({'width':1440,'height':960})
    decision.get_by_role('button',name='Открыть находку').click()
    expect(dialog).not_to_be_visible()
    assert f'detector%3A{refs[1]["id"]}' in page.url and page.url.endswith('#review')
    page.locator('#sidebar [data-tab=events]').click()
    legacy = page.evaluate("""() => {
        const row={id:42,usage:{uncertain:3},review_reasons:[{code:'legacy_uncertain',state:'unlinked',count:3}]};
        return sessionDecision(row,[],new Map(),'message').panel.textContent;
    }""")
    assert 'Значений: 3' in legacy and 'Фрагмент не сохранён' in legacy


def check_opencode_title(page, api, output):
    from playwright.sync_api import expect
    choose_preference(page, 'theme', 'light')
    headers = {'x-kaponir-session': 'console-private-gateway-id'}
    question = {'role': 'user', 'content': 'Если бы я умел летать на какой высоте я бы замерзал'}
    api('/v1/chat/completions', {'model': 'fixture-model', 'messages': [question]}, headers)
    latest = max(api('/api/v1/ui/events')['events'], key=lambda r: r['id'])
    tag = latest['session_id']
    page.evaluate("showTab('events')")
    page.locator('#events-refresh').click()
    row = page.locator(f'#events-table [data-session-key="{tag}"]')
    expect(row).to_have_text('Сессия ' + tag[:8])
    page.locator(f'#events-table [data-session-open="{tag}"]').click()
    dialog = page.locator('#session-dialog')
    expect(dialog.locator('.conversation-totals')).to_have_text('Сообщений пользователя · 1 · Вызовов в переписке · 1')
    marker = {'role': 'user', 'content': 'Here is the first message of the conversation:\n\n'
              + '<message>\n' + question['content'] + '\n</message>\n\nReply with only the title.'}
    api('/v1/chat/completions', {'model': 'fixture-model', 'stream': True, 'messages': [marker]}, headers)
    expect(dialog.get_by_role('heading', name='Высота замерзания при полёте')).to_be_visible(timeout=15000)
    expect(dialog.locator('.conversation-totals')).to_have_text('Сообщений пользователя · 1 · Вызовов в переписке · 1')
    expect(dialog.locator('input[name="conversation-turn"]')).to_have_count(1)
    expect(dialog.locator('.session-messages')).not_to_contain_text('Reply with only the title.')
    expect(dialog.locator('.session-message').first).to_contain_text(question['content'])
    service = dialog.locator('.session-service-log')
    expect(service.locator('li')).not_to_be_visible()
    dialog.screenshot(path=str(output / 'opencode-session-title.png'))
    service.locator('summary').focus()
    page.keyboard.press('Enter')
    expect(service.get_by_role('button', name=re.compile('Название сессии OpenCode'))).to_be_visible()
    dialog.get_by_role('button', name='Скопировать ID сессии').click()
    assert page.evaluate('navigator.clipboard.readText()') == tag
    dialog.get_by_role('button', name='Закрыть', exact=True).click()
    page.locator('#events-search').fill('высота замерзания')
    expect(page.locator('#events-table .session-row')).to_have_count(1)
    expect(row).to_contain_text('Высота замерзания при полёте')
    page.locator('#events-view [data-view=requests]').click()
    expect(page.locator('#events-table [data-request-id]')).to_have_count(1)
    expect(page.locator('#events-table')).not_to_contain_text('Название сессии OpenCode')
    page.locator('#events-view [data-view=sessions]').click()
    page.locator('#events-search').fill('')
    return tag


def main():
    from playwright.sync_api import expect, sync_playwright

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path)
    parser.add_argument('--inspection-only', action='store_true', help='Run original-request inspector regressions only')
    parser.add_argument('--output', type=Path, default=Path('artifacts/console'))
    args = parser.parse_args()
    binary = args.binary.resolve()
    args.output.mkdir(parents=True, exist_ok=True)
    seen = []

    class Provider(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            raw = json.dumps({'data': [{'id': 'fixture-model'}]}).encode()
            self.send_response(200)
            self.send_header('Content-Type', 'application/json')
            self.end_headers()
            self.wfile.write(raw)

        def do_POST(self):
            payload = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
            seen.append(payload)
            assert not self.headers.get('X-Kaponir-Turn')
            text = payload['messages'][-1]['content']
            extra = {}
            if text == 'Inspect an example' or text.startswith('First retained tool result'):
                step = 1 if text == 'Inspect an example' else 2
                extra = {'tool_calls':[{'id':f'inspector-long-tool-{step}', 'type':'function',
                         'function':{'name':'lookup','arguments':'{}'}}]}
                text = 'Checking'
            if text.startswith('Here is the first message of the conversation:') and text.endswith('Reply with only the title.'):
                text = 'Высота замерзания при полёте'
            elif text == 'Если бы я умел летать на какой высоте я бы замерзал':
                text = 'Это зависит от температуры у земли, ветра и продолжительности полёта.'
            if any(m.get('role')=='user' and m.get('content')=='Проверь конфигурацию.' for m in payload['messages']):
                previous = sum(any(m.get('content')=='Проверь конфигурацию.' for m in q['messages']) for q in seen) - 1
                text = ['Посмотрю настройки контейнера.','Прочитаю лимиты из values.yaml.',
                        'Лимит памяти задан.','Проверка завершена.','Проверяю конфигурацию ещё раз.'][previous]
                if previous == 1:
                    extra = {'reasoning_content':'private reasoning fixture','tool_calls':[{'id':'read-settings','type':'function',
                        'function':{'name':'read_file','arguments':'{"path":"values.yaml"}'}}]}
            if text == 'Верни первое значение сравнения.':
                text = re.search(r'ANON_PROJ_\d+',seen[-2]['messages'][-1]['content'])[0]
            if text.startswith('Проверь смету. '):
                text = 'Смета принята. ' + text.removeprefix('Проверь смету. ')
            if any(m.get('role')=='user' and m.get('content')=='Проверь пути в отчёте сборки.' for m in payload['messages']):
                text = 'В отчёте есть пути к журналу и его копии.' if payload['messages'][-1]['role']=='tool' else 'Читаю журнал сборки.'
            self.send_response(200)
            self.send_header('Content-Type', 'text/event-stream' if payload.get('stream') else 'application/json')
            self.end_headers()
            if payload.get('stream'):
                time.sleep(.7)
                for letter in text:
                    chunk = {'choices': [{'index': 0, 'delta': {'content': letter}}]}
                    self.wfile.write(('data: ' + json.dumps(chunk) + '\n\n').encode())
                    self.wfile.flush()
                    time.sleep(.01)
                usage = {'choices': [], 'usage': {'prompt_tokens': 10, 'completion_tokens': 2, 'total_tokens': 12}}
                self.wfile.write(('data: ' + json.dumps(usage) + '\n\ndata: ' + json.dumps(usage) + '\n\ndata: [DONE]\n\n').encode())
            else:
                self.wfile.write(json.dumps({'choices': [{'message': {'role': 'assistant', 'content': text, **extra}}], 'usage': {'prompt_tokens': 10, 'completion_tokens': 2, 'total_tokens': 12}}).encode())

    provider = ThreadingHTTPServer(('127.0.0.1', 0), Provider)
    threading.Thread(target=provider.serve_forever, daemon=True).start()
    upstream = f'http://127.0.0.1:{provider.server_port}'
    with tempfile.TemporaryDirectory(prefix='kaponir-console-') as directory:
        home = Path(directory)
        env = {key:value for key,value in os.environ.items() if not key.startswith('KAPONIR_')}
        env['KAPONIR_WORKER_PYTHON'] = sys.executable
        # This fixture also checks navigation through the opt-in Dataset panel.
        env['KAPONIR_DATASET_ENABLED'] = 'true'
        subprocess.run([binary, '--home', home, 'init'], check=True, capture_output=True, env=env)
        port, worker_port = free_port(), free_port()
        base = f'http://127.0.0.1:{port}'
        env['KAPONIR_WORKER_LISTEN'] = f'127.0.0.1:{worker_port}'
        process = None

        def api(path, body=None, headers=None):
            request = urllib.request.Request(base + path, data=None if body is None else json.dumps(body).encode(), headers={'Content-Type': 'application/json', **(headers or {})})
            with urllib.request.urlopen(request, timeout=30) as response:
                if response.headers.get('Content-Type', '').startswith('text/event-stream'):
                    return response.read().decode()
                return json.load(response)

        log = (args.output / 'server.log').open('w')

        def start(first_run=False):
            nonlocal process
            root, config, options = home, env, ['--openai-upstream', upstream]
            if first_run:
                root, config, options = home / 'first-run', env.copy(), []
                config.pop('KAPONIR_DATASET_ENABLED')
                subprocess.run([binary, '--home', root, 'init'], check=True, capture_output=True, env=config)
            process = subprocess.Popen([binary, '--home', root, 'serve', '--listen', f'127.0.0.1:{port}', *options], stdout=log, stderr=log, env=config)
            wait_for(lambda: api('/api/v1/ui/info'))

        def stop():
            if process and process.poll() is None:
                process.terminate()
                process.wait(timeout=30)

        try:
            with sync_playwright() as p:
                browser = p.chromium.launch(executable_path=shutil.which('chromium') or shutil.which('google-chrome'), headless=True, args=['--no-sandbox'])
                if not args.inspection_only:
                    from validate_navigation import check_first_run
                    start(first_run=True)
                    check_first_run(browser, base, api, args.output)
                    stop()
                start()
                page = browser.new_page(viewport={'width': 1440, 'height': 1000}, locale='ru-RU', color_scheme='dark')
                errors = []
                page.on('pageerror', lambda error: errors.append(str(error)))
                page.goto(base + '/ui/#overview')
                page.locator('#summary-cards .metric-value').first.wait_for()
                assert page.locator('#welcome-banner').is_visible() == (not api('/api/v1/ui/info')['provider_configured'])
                api('/api/v1/connections', {'kind': 'openai', 'name': 'Fixture', 'base_url': upstream, 'api_key': 'fixture-key', 'pool': True, 'models': ['fixture-model'], 'auto_models': False})
                page.locator('#overview-refresh').click()
                page.wait_for_function("() => document.querySelector('#welcome-banner').hidden")
                summary = page.locator('#summary-cards').bounding_box()
                traffic_chart = page.locator('#traffic-chart').bounding_box()
                assert summary['y'] < 300 and summary['y'] + summary['height'] <= traffic_chart['y']
                assert traffic_chart['y'] + traffic_chart['height'] < 900
                assert traffic_chart['y'] < page.locator('.performance-panel').bounding_box()['y']
                assert api('/api/v1/metrics')['traffic']['total']['requests'] == 0

                if args.inspection_only:
                    choose_preference(page, 'language', 'ru')
                    check_repeated_system_prompt(page, api)
                    check_original_system_fold_and_navigation(page, api, base, args.output)
                    choose_preference(page, 'language', 'ru')
                    check_linked_disclosures(page, api, base, args.output)
                    check_visible_non_system_history(page, api)
                    assert not errors, errors
                    print('Inspector Chromium: system-only disclosures, visible repeated history, keyboard, exact copy, RU/EN, stale navigation passed.')
                    return

                first = {'model': 'fixture-model', 'stream': True, 'messages': [{'role': 'user', 'content': 'password: ConsoleFixture_47!Secret'}]}
                responses = []
                thread = threading.Thread(target=lambda: responses.append(api('/v1/chat/completions', first, {'X-Kaponir-Session': 'console-session'})))
                thread.start()
                wait_for(lambda: api('/api/v1/metrics')['traffic']['active'])
                page.locator('#tab-overview [data-go="events"]').first.click()
                page.locator('#events-table .event-status.in_progress').first.wait_for()
                activity = page.locator('#events-table .session-toggle .activity-dot')
                expect(activity).to_have_attribute('data-active', 'true')
                expect(activity).to_have_attribute('aria-label', 'Есть активные запросы')
                thread.join(timeout=20)
                assert not thread.is_alive()
                second = {'model': 'fixture-model', 'messages': [*first['messages'], {'role': 'assistant', 'content': 'Готово 📄'}, {'role': 'user', 'content': 'Проверь смету. Бюджет 125 000 ₽.'}]}
                api('/v1/chat/completions', second, {'X-Kaponir-Session': 'console-session'})
                traffic = api('/api/v1/metrics')['traffic']
                assert traffic['total']['requests'] == 2
                assert traffic['total']['usage']['total_tokens'] == 24
                assert traffic['total']['usage']['cached_replacements'] > 0
                assert len({e['session_id'] for e in traffic['events']}) == 1
                assert 'ConsoleFixture_47!Secret' not in json.dumps(seen)
                assert 'ConsoleFixture_47!Secret' not in json.dumps(traffic)
                page.locator('#events-refresh').click()
                wait_for(lambda: page.locator('#events-table .session-row').count() == 1)
                expect(activity).to_have_attribute('data-active', 'false')
                expect(activity).to_have_attribute('aria-label', 'Нет активных запросов')
                page.locator('#events-table .session-toggle').first.click()
                expect(page.locator('#events-table .request-leaf .activity-dot[data-active=false]')).to_have_count(2)
                latest_id = max(e['id'] for e in traffic['events'])
                page.locator(f'#events-table .session-children [data-request-id="{latest_id}"]').click()
                viewer = page.locator('#inspector-dialog[open]')
                viewer.wait_for()
                viewer.locator('[data-key=request]').click()
                original = viewer.locator('.inspector-pane-content').first
                expect(original.locator('details')).to_have_count(0)
                assert 'Проверь смету.' in original.inner_text() and 'ConsoleFixture_47!Secret' in original.inner_text()
                expect(original.locator('mark').filter(has_text='ConsoleFixture_47!Secret')).to_be_visible()
                page.keyboard.press('Escape')
                assert not page.locator('#inspector-dialog').is_visible()
                assert page.evaluate('Boolean(document.activeElement.dataset.requestId)')
                check_dashboard_filters(browser, base, traffic)

                api('/api/v1/rules', {'scope': 'personal', 'rule': {'kind': 'PROJ', 'value': 'questions', 'note': 'kaponir discover'}})
                original = api('/api/v1/anonymize', {'text': 'questions', 'session': 'audit-chat'})
                page.locator('[data-tab="rules"]').click()
                page.locator('[data-rules-view="audit"]').click()
                page.locator('#audit-list button', has_text='Отключить').first.click()
                page.locator('#audit-list button', has_text='Включить снова').first.wait_for()
                assert api('/api/v1/anonymize', {'text': 'questions', 'session': 'audit-chat'})['text'] == 'questions'
                assert api('/api/v1/deanonymize', {'text': original['text'], 'session': 'audit-chat'})['text'] == 'questions'
                api('/api/v1/rules', {'scope': 'personal', 'rule': {'kind': 'PROJ', 'value': 'character'}})
                legacy = api('/api/v1/anonymize', {'text': 'character', 'session': 'legacy-chat'})
                request = urllib.request.Request(base + '/api/v1/rules/personal/1', method='DELETE')
                urllib.request.urlopen(request).close()
                memory = next(i for i in api('/api/v1/ui/rules/audit')['items'] if i['scope'] == 'memory' and i['rule']['value'] == 'character')
                request = urllib.request.Request(base + '/api/v1/ui/rules/audit/memory', method='PUT', data=json.dumps({'ids':[memory['index']], 'revision':memory['revision'], 'disabled':True}).encode(), headers={'Content-Type':'application/json'})
                urllib.request.urlopen(request).close()
                assert api('/api/v1/anonymize', {'text':'character','session':'legacy-chat'})['text'] == 'character'


                page.locator('[data-tab="settings"]').click()
                page.locator('#analysis-navigation [data-go="analysis"]').click()
                page.locator('#analysis-provider').select_option('api')
                page.locator('#analysis-url').fill('http://127.0.0.1:9999/v1/chat/completions')
                page.locator('#analysis-worker-toggle').click()
                page.wait_for_function("() => document.querySelector('#analysis-worker-state').textContent==='Служба запущена'", timeout=20000)
                assert api('/api/v1/ui/worker')['enabled']
                assert not any(m['downloaded'] for m in api('/api/v1/ui/worker')['models'].values())
                page.locator('#analysis-navigation [data-go="worker"]').click()
                page.locator('#worker-toggle').click()
                page.wait_for_function("() => document.querySelector('#worker-toggle').textContent==='Запустить обработку'")
                assert not api('/api/v1/ui/worker')['enabled']

                page.locator('[data-tab="review"]').click()
                page.locator('#tab-review [data-go="discover"]').click()
                picker = page.locator('.file-picker').filter(has=page.locator('#d-files'))
                assert picker.locator('.file-button').inner_text() == 'Выбрать файлы'
                page.locator('#d-files').set_input_files({'name': 'смета.txt', 'mimeType': 'text/plain', 'buffer': b'Budget'})
                assert picker.locator('.file-name').inner_text() == 'смета.txt'
                page.locator('#d-files').set_input_files([])
                page.locator('#d-text').fill('Проект: Лунная Слива')
                page.locator('#discover-input-pane .analysis-options summary').click()
                page.locator('#d-remember').check()
                page.locator('#d-analyze').click()
                page.locator('#d-list input[type=checkbox]').first.wait_for()
                assert not page.locator('#d-apply').is_visible()
                page.locator('#d-list input[type=checkbox]').first.check()
                assert page.locator('#d-apply').is_visible()
                page.locator('#d-saved').click()
                page.wait_for_function("() => document.querySelector('#discover-input-pane').hidden")
                page.locator('#d-input-view').click()
                assert page.locator('#d-text').input_value() == 'Проект: Лунная Слива'
                choose_preference(page, 'language', 'en')
                page.wait_for_function("() => document.documentElement.lang==='en'")
                assert page.locator('#d-text').input_value() == 'Проект: Лунная Слива'
                expect(page.locator('#page-title')).to_have_text('Lab')
                expect(page.locator('#lab-navigation [aria-current=page]')).to_have_text('Find values')
                assert page.locator('#analysis-url').input_value() == 'http://127.0.0.1:9999/v1/chat/completions'
                page.evaluate("showTab('overview')")
                for theme in ['dark', 'light']:
                    choose_preference(page, 'theme', theme)
                    page.screenshot(path=str(args.output / f'overview-{theme}-en-1440.png'), full_page=True)
                page.evaluate("showTab('discover')")

                choose_preference(page, 'language', 'ru')

                settings = ['settings', 'analysis', 'categorization', 'worker', 'ocr', 'connect', 'proxy', 'metrics', 'admin']
                tabs = page.locator('main .tab[id^=tab-]').evaluate_all("els => els.map(el => el.id.slice(4))")
                expected_tabs = {'overview', 'events', 'review', 'jobs', 'dataset', 'rules', 'setup',
                                 'mask', 'discover', 'restore', 'image-lab', *settings}
                assert expected_tabs.issubset(tabs), expected_tabs.difference(tabs)
                for width in [320, 390, 768, 1024, 1440]:
                    page.set_viewport_size({'width': width, 'height': 1000})
                    for theme in ['dark', 'light']:
                        choose_preference(page, 'theme', theme)
                        for tab in tabs:
                            page.evaluate('(tab)=>showTab(tab)', tab)
                            page.wait_for_timeout(120)
                            assert page.locator('#tab-' + tab).is_visible(), (width, theme, tab)
                            assert page.locator('main .tab:visible').count() == 1, (width, theme, tab)
                            assert page.evaluate('document.documentElement.scrollWidth <= window.innerWidth'), (width, theme, tab)
                            if tab in settings or tab == 'setup':
                                # A clipped header or empty state can overflow inside a card
                                # even when the document and scrollable tables still fit.
                                targets = ':is(.panel, .panel-heading, .empty-state, .wizard-aside, .wizard-actions)'
                                assert page.locator(f'#tab-{tab} {targets}').evaluate_all("""elements =>
                                    elements.every(el => el.scrollWidth <= el.clientWidth + 1)"""), (width, theme, tab)
                            if tab == 'metrics':
                                expect(page.locator('#metrics-content tbody tr')).to_have_count(4)
                                expect(page.locator('#metrics-counters tbody tr')).to_have_count(6)
                                expect(page.locator('#metrics-events')).not_to_be_empty()
                                if width <= 390:
                                    assert page.locator('#metrics-content').evaluate(
                                        'el => el.scrollWidth <= el.clientWidth + 1'), width
                                    expect(page.locator('#metrics-content thead')).to_be_hidden()
                                    expect(page.locator('#metrics-content [data-label="p95, мс"]')).to_have_count(4)
                            if tab == 'image-lab':
                                assert page.locator('#tab-image-lab .file-name').evaluate_all(
                                    'els => els.every(el => el.scrollWidth <= el.clientWidth + 1)'), width
                            # Jobs is opened from the header, outside the sidebar.
                            assert page.locator('.tabs [aria-current=page]').count() == (0 if tab == 'jobs' else 1), tab
                            page.screenshot(path=str(args.output / f'{tab}-{theme}-{width}.png'), full_page=True)
                page.evaluate("showTab('analysis')")
                page.evaluate("showTab('discover')")
                page.go_back()
                page.wait_for_function("() => location.hash==='#analysis' && !document.querySelector('#tab-analysis').hidden")
                check_session_conversation(page, api, traffic['events'][0]['session_id'], args.output)
                replayed_session = check_replayed_question(page, api, args.output)
                check_second_message_masks(page, api)
                check_session_inspector(page, api, base)
                check_repeated_system_prompt(page, api)
                check_inline_decisions(page, api, args.output)
                opencode_session = check_opencode_title(page, api, args.output)
                from validate_navigation import check_navigation
                check_navigation(page, args.output)
                assert not errors, errors
                browser.close()
            api('/api/v1/ui/worker/start', {})
            stop()
            start()
            wait_for(lambda: api('/api/v1/ui/worker').get('enabled'))
            traffic = api('/api/v1/metrics')['traffic']
            assert traffic['total']['requests'] == 30
            assert traffic['session_titles'][opencode_session] == 'Высота замерзания при полёте'
            assert all(not row.get('turn') for row in traffic['events'] if row['request_kind'] == 'session_title')
            restored_rows = sorted((row for row in api('/api/v1/ui/events')['events'] if row['session_id']==replayed_session),key=lambda row:row['id'])
            assert len(restored_rows)==5 and len({r['turn']['id'] for r in restored_rows})==2
            restored = api('/api/v1/ui/events/conversation',{'ids':[r['id'] for r in restored_rows]})
            assert restored[1]['reply']['parts'][1]['name']=='read_file'
            assert restored[2]['tools'][0]['result']=='resources.limits.memory = 512Mi'
            assert api('/api/v1/anonymize', {'text':'character','session':'legacy-chat'})['text'] == 'character'
            assert api('/api/v1/deanonymize', {'text':legacy['text'],'session':'legacy-chat'})['text'] == 'character'
            api('/api/v1/ui/worker/stop', {})
            print('Console checks passed: sessions, SSE, privacy, rule audit, worker, restart, documents, RU/EN, agent turns and English dashboard captures.')
        finally:
            stop()
            log.close()
            provider.shutdown()


if __name__ == '__main__':
    main()
