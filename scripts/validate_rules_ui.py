"""Check scoped rules, domains, search, export and audit against a real server."""
import argparse
import json
import os
import re
from contextlib import contextmanager
from pathlib import Path
import shutil
import subprocess
import tempfile
import tomllib
from urllib.request import Request, urlopen

from playwright.sync_api import expect, sync_playwright
from validate_console import choose_preference, free_port, wait_for


def seed(api):
    rules = [
        ('global', dict(id='office-code', kind='CUSTOM', regex='FIN-[0-9]{4}', note='Номер финансовой заявки', enforced=True)),
        ('team', dict(id='orion', kind='PROJ', value='Orion', note='Внутренний проект', case_sensitive=True)),
        ('team', dict(id='tracker', kind='SVC', value='issue-tracker', note='Сервис команды')),
        ('personal', dict(id='review-questions', kind='PROJ', value='questions', note='kaponir discover')),
        ('personal', dict(id='public-sample', action='keep', value='open-example', note='Публичный пример из документации')),
        ('team', dict(id='old-project', kind='PROJ', value='ArchiveDemo', disabled=True, note='Завершённый проект')),
    ]
    for scope, rule in rules:
        api('/api/v1/rules', {'scope': scope, 'rule': rule})
    api('/api/v1/rules/team/domains', {'domains': ['company.example']}, 'PUT')


def select_scope(page, scope):
    page.locator(f'#rules-scope label:has(input[value="{scope}"])').click()


def check_mail(page, api):
    from urllib.error import HTTPError
    select_scope(page, 'personal')
    page.locator('#scope-mail-tab').click()
    panel = page.locator('#scope-mail')
    field = panel.locator('textarea').first
    sample = panel.locator('textarea').last
    field.fill('@Example.net\nalerts@example.org\n@example.net')
    sample.fill('monitor@EXAMPLE.net ANON_PROJ_242@example.net x@team.example.net https://example.net')
    panel.get_by_role('button', name='Проверить', exact=True).click()
    expect(panel.locator('output')).to_have_text(
        'ANON_EMAIL_1 ANON_PROJ_242@anon-dom-1 x@team.example.net https://example.net')
    rules = lambda: [r for s in api('/api/v1/rules') if s['scope']=='personal'
                     for r in s['file']['rule'] if r.get('match_type')=='email']
    assert not rules()
    try:
        api('/api/v1/rules/personal/emails', {'values':['@test.net','example.net']})
        raise AssertionError('invalid selector was accepted')
    except HTTPError as err:
        assert err.code == 400
    assert not rules()
    panel.get_by_role('button', name='Добавить правила', exact=True).click()
    expect(panel.locator('li')).to_have_count(2)
    assert {r['value'] for r in rules()} == {'@example.net','alerts@example.org'}
    panel.get_by_role('button', name='Отключить', exact=True).first.click()
    expect(panel.get_by_role('button', name='Включить', exact=True)).to_have_count(1)
    assert sum(bool(r.get('disabled')) for r in rules()) == 1
    panel.get_by_role('button', name='Включить', exact=True).click()
    expect(panel.get_by_role('button', name='Отключить', exact=True)).to_have_count(2)
    page.locator('#scope-rules-tab').click()


def check_compact_findings(page, api, base):
    review = '/api/v1/ui/review'
    parent = '/home/zoe/prj/'
    paths = [parent + name + '.txt' for name in ('alpha', 'beta', 'gamma', 'delta')]
    protected = '/home/ANON_ORG_1/ANON_USER_38/IdeaProjects/untitled4'
    def seed(name, text, parts):
        api('/api/v1/ui/discover', {'remember': True, 'documents': [
            {'name': name, 'text': text, 'model_candidates': [
                {'value': value, 'kind': kind, 'quote': text} for value, kind in parts]}]})
    seed('files.md', 'Read: ' + ', '.join(paths) + ' today', [(p, 'PATH') for p in paths])
    seed('tokens.txt', 'Read: ' + protected + ' today', [(protected, 'PATH')])
    seed('mail.txt', 'Read: monitor@office.enterprise, anna@other.enterprise today',
         [('other.enterprise', 'ORG')])
    items = api(review + '?status=pending&compact=true')['items']
    folder = next(i for i in items if i.get('folder_group', {}).get('parent') == parent)
    assert folder['folder_group']['files'] == 4 and len(folder['occurrence_keys']) == 4
    assert not folder.get('account_directory') and not any(i['value'] == protected for i in items)
    snap = api(review + '/selection', {'q': parent, 'status': 'pending', 'compact': True})
    assert snap['inspect'] == [folder['key']]
    assert not api(review + '?status=selection&snapshot=' + snap['snapshot'])['items']
    page.goto(base + '/ui/#review')
    page.locator('#review-query').fill('anna@other.enterprise')
    listing = page.locator('#review-list')
    address = listing.get_by_role('button', name='anna@other.enterprise', exact=True)
    address.click()
    detail = page.locator('#finding-detail')
    detail.get_by_role('button', name='Скрывать все адреса @other.enterprise', exact=True).click()
    expect(address).to_have_count(0)
    assert not any(i['value'] == 'anna@other.enterprise'
                   for i in api(review + '?status=pending&compact=true')['items'])
    page.locator('#review-query').fill(parent)
    listing.get_by_role('button', name=parent, exact=True).click()
    detail.get_by_role('button', name='Разобрать по одному', exact=True).click()
    for path in paths:
        expect(listing.get_by_role('button', name=path, exact=True)).to_have_count(1)


def check_domains(page, api, output):
    rules_tab = page.locator('#scope-rules-tab')
    domains_tab = page.locator('#scope-domains-tab')
    list_entries = page.locator('.scope-domain-list:visible li')
    form = page.locator('.domain-add:visible')
    field = form.get_by_role('textbox', name='Домен', exact=True)
    add = form.get_by_role('button', name='Добавить домен')
    rule_files = lambda: {s['scope']: s['file']['rule'] for s in api('/api/v1/rules')}
    before = rule_files()
    domains_tab.click()
    expect(domains_tab).to_have_attribute('aria-selected', 'true')
    expect(page.locator('#scope-rules')).to_be_hidden()
    expect(list_entries).to_have_count(1)
    expect(list_entries).to_contain_text('company.example')
    page.screenshot(path=output/'after-domains.png', animations='disabled')
    page.keyboard.press('ArrowLeft')
    expect(rules_tab).to_have_attribute('aria-selected', 'true')
    page.keyboard.press('ArrowRight')
    expect(domains_tab).to_be_focused()
    expect(domains_tab).to_have_attribute('aria-selected', 'true')
    field.fill('.COMPANY.example.')
    add.click()
    expect(field).to_have_js_property('validationMessage', 'Этот домен уже есть в выбранной группе')
    field.fill('')

    select_scope(page, 'personal')
    expect(list_entries).to_have_count(0)
    field.fill('company.example')
    select_scope(page, 'team')
    expect(field).to_have_value('')
    select_scope(page, 'personal')
    expect(field).to_have_value('company.example')
    add.click()
    expect(list_entries).to_have_count(1)

    # A different operator changes this list before our form is submitted.
    api('/api/v1/rules/personal/domains', {'domains':['company.example', 'extra.example']}, 'PUT')
    field.fill('private.example.co.uk')
    add.click()
    expect(page.locator('#toast')).to_contain_text('Список доменов обновлён')
    expect(field).to_have_value('private.example.co.uk')
    expect(page.locator('.domain-preview:visible .masked')).to_have_text('anon-sub-1.anon-dom-1')
    expect(list_entries).to_have_count(2)
    add.click()
    expect(list_entries).to_have_count(3)
    list_entries.get_by_role('button', name='Удалить company.example', exact=True).click()
    expect(list_entries).to_have_count(2)
    configured = {s['scope']: s['file']['corp']['domains'] for s in api('/api/v1/rules')}
    assert configured == {'global': [], 'team':['company.example'], 'personal':['extra.example','private.example.co.uk']}
    assert rule_files() == before

    select_scope(page, 'global')
    expect(list_entries).to_have_count(0)
    page.reload()
    expect(domains_tab).to_have_attribute('aria-selected', 'true')
    expect(page.locator('#rule-scope-title')).to_have_text('Корпоративные правила')
    expect(page.locator('#scope-domains')).to_contain_text('В этой группе пока нет доменов')
    page.evaluate('openFindingRule({document_rule:{scope:"personal", id:"public-sample"}})')
    expect(page.locator('#rf-pattern')).to_have_value('open-example')
    page.keyboard.press('Escape')
    expect(page.locator('#rule-personal-public-sample .rule-edit')).to_be_focused()
    expect(rules_tab).to_have_attribute('aria-selected', 'true')
    expect(page.locator('#rule-scope-title')).to_have_text('Личные правила')
    page.reload()
    expect(page.locator('#rule-scope-title')).to_have_text('Личные правила')

    assert page.evaluate("bareReviewDomain('corp')") is None
    assert page.evaluate("bareReviewDomain('https://support.example/path')") is None
    assert page.evaluate("bareReviewDomain('192.0.2.1')") is None
    await_domain = "openDomainFinding(bareReviewDomain('support.example.'), 'team')"
    page.locator('[data-rules-view=packs]').click()
    page.evaluate(await_domain)
    expect(field).to_be_focused()
    expect(field).to_have_value('support.example')
    add.click()
    expect(list_entries).to_have_count(2)
    assert rule_files() == before
    page.evaluate("openDomainFinding(bareReviewDomain('support'), 'team')")
    expect(field).to_have_value('')
    rules_tab.click()
    # Creating a literal DOM from the ordinary editor uses the same scoped domain list.
    page.locator('#rules-new').click()
    page.locator('#rf-pattern').fill('Docs.Company.Example.')
    page.locator('#rf-kind').fill('dom')
    page.locator('#rf-scope').select_option('personal')
    expect(page.locator('#rf-note')).to_be_hidden()
    page.locator('#rule-editor').get_by_role('button', name='Добавить домен').click()
    expect(domains_tab).to_have_attribute('aria-selected', 'true')
    docs = list_entries.get_by_role('button', name='Изменить домен «docs.company.example»')
    docs.click()
    rename = page.locator('.domain-rename:visible input')
    expect(rename).to_be_focused()
    rename.fill('extra.example')
    rename.press('Enter')
    expect(rename).to_have_js_property('validationMessage', 'Этот домен уже есть в выбранной группе')
    rename.press('Escape')
    expect(docs).to_be_focused()
    field.fill('unsaved.example')
    docs.click()
    rename.fill('portal.company.example')
    personal = next(s for s in api('/api/v1/rules') if s['scope'] == 'personal')['file']['corp']['domains']
    api('/api/v1/rules/personal/domains', {'domains': personal + ['concurrent.example']}, 'PUT')
    rename.press('Enter')
    expect(list_entries).to_contain_text(['extra.example', 'private.example.co.uk', 'Сохранить изменения', 'concurrent.example'])
    expect(rename).to_have_value('portal.company.example')
    rename.press('Enter')
    expect(list_entries.get_by_role('button', name='Изменить домен «portal.company.example»')).to_be_focused()
    expect(field).to_have_value('unsaved.example')
    field.fill('')
    saved = {s['scope']: s['file']['corp']['domains'] for s in api('/api/v1/rules')}
    assert saved['personal'] == ['extra.example','private.example.co.uk','portal.company.example','concurrent.example']
    assert 'portal.company.example' not in saved['team']
    assert rule_files() == before

    # The lab handoff also works if the operator last used the audit view.
    page.locator('[data-rules-view=audit]').click()
    page.evaluate("showTab('mask')")
    source = page.locator('#m-input')
    source.fill('lab.example')
    source.evaluate("(el) => {el.select(); el.dispatchEvent(new MouseEvent('mouseup', {bubbles:true}));}")
    page.locator('#pop').get_by_role('button', name='Добавить домен · Правила команды').click()
    expect(field).to_be_focused()
    expect(field).to_have_value('lab.example')
    add.click()
    expect(list_entries.get_by_role('button', name='Изменить домен «lab.example»')).to_be_visible()
    assert rule_files() == before
    preview = api('/api/v1/ui/mask', {'text':'https://git.lab.example/docs', 'commit': False})
    assert {(r['original'], r['kind']) for r in preview['replacements']} >= {('lab.example', 'DOM'), ('git', 'SUB')}
    rules_tab.click()


def check(page, api, output):
    states = page.locator('#rules-state')
    rows = page.locator('#rules-list tbody tr:visible')
    def state(value):
        states.locator(f'label:has(input[value="{value}"])').click()

    expect(page.locator('#rules-scope label')).to_have_count(3)
    expect(page.locator('#rule-scope-title')).to_have_text('Правила команды')
    expect(rows).to_have_count(2)
    expect(states.locator('input[value=mask]')).to_be_checked()
    expect(page.locator('#tab-rules [data-go=mask]')).to_have_count(0)
    expect(page.locator('#rules-match-count')).to_have_text('Показано 2 из 3')
    page.screenshot(path=output/'after-list.png', animations='disabled')

    packs = page.locator('[data-rules-view=packs]')
    assert packs.evaluate("el => el.previousElementSibling.dataset.rulesView") == "audit"
    # Old shared selections are visible and can be switched off from one place.
    for scope in ['team', 'personal']:
        item = next(s for s in api('/api/v1/rules') if s['scope'] == scope)
        api(f'/api/v1/rules/{scope}/public-packs',
            {'revision':item['revision'], 'packs':['effect-dist-paths-v2']}, 'PUT')
    packs.click()
    section = page.locator('#rules-packs')
    toggle = lambda name: section.get_by_role('switch', name=name, exact=True)
    effects = toggle('Файлы Effect')
    expect(effects).to_be_checked()
    catalog = api('/api/v1/ui/rule-packs')
    expect(section.get_by_role('switch')).to_have_count(len(catalog['public']) + len(catalog['data']))
    secrets = toggle('Секреты')
    expect(secrets).not_to_be_checked()
    secrets.click()
    expect(secrets).to_be_checked()
    assert 'secrets' in {p['id'] for p in api('/api/v1/ui/info')['packs']}
    secrets.click()
    expect(secrets).not_to_be_checked()
    expect(page.locator('#rules-workspace')).to_be_hidden()
    first = section.locator('[data-key="public/effect-dist-paths-v2"]')
    first.locator('summary').click()
    expect(first.locator('li')).to_have_count(1)
    expect(first.locator('li')).to_have_text('node_modules/effect/dist/**')
    effects.click()
    expect(effects).not_to_be_checked()
    expect(first.locator('details')).to_have_attribute('open', '')
    assert all('effect-dist-paths-v2' in g['file']['public_packs']
               for g in api('/api/v1/rules') if g['scope'] in ['team', 'personal'])
    effects.click()
    expect(effects).to_be_checked()
    first.locator('summary').click()
    linux = toggle('Стандартные команды Linux')
    linux.click()
    expect(linux).to_be_checked()
    page.reload()
    expect(linux).to_be_checked()
    linux.click()
    expect(linux).not_to_be_checked()
    region = toggle('Российские реквизиты')
    region.click()
    expect(region).not_to_be_checked()
    assert 'region-ru' not in {p['id'] for p in api('/api/v1/ui/info')['packs']}
    page.reload()
    expect(region).not_to_be_checked()
    region.click()
    expect(region).to_be_checked()
    assert 'region-ru' in {p['id'] for p in api('/api/v1/ui/info')['packs']}
    page.screenshot(path=output/'rule-packs.png', animations='disabled')
    public = page.locator('#public-pack-list')
    summaries = public.locator('summary')
    for summary in summaries.all():
        summary.press('Enter')
    expect(public.get_by_role('group', name='Форматы файлов')).to_be_visible()
    formats = public.locator('.pack-extensions label')
    for width in (1852, 1280):
        page.set_viewport_size({'width':width, 'height':960})
        tops = summaries.evaluate_all('items => items.map(el => el.getBoundingClientRect().top)')
        assert tops[0] == tops[1] < tops[2] == tops[3], (width, tops)
        assert formats.evaluate_all('items => items.at(-1).offsetTop === items.at(-2).offsetTop')
    page.screenshot(path=output/'rule-packs-expanded.png', animations='disabled')
    page.set_viewport_size({'width':390,'height':844})
    assert summaries.evaluate_all('items => new Set(items.map(el => el.getBoundingClientRect().left)).size === 1')
    assert formats.locator('code').evaluate_all('items => items.every(el => el.offsetHeight <= parseFloat(getComputedStyle(el).lineHeight) + 1)')
    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    page.screenshot(path=output/'rule-packs-mobile.png', animations='disabled')
    page.set_viewport_size({'width':1440,'height':960})
    page.locator('[data-rules-view=list]').click()
    check_domains(page, api, output)
    select_scope(page, 'global')
    expect(rows).to_have_count(1)
    expect(rows).to_contain_text('FIN-')
    page.locator('#rules-query').fill('questions')
    expect(rows).to_have_count(0)
    page.screenshot(path=output/'group-search.png', animations='disabled')
    page.locator('#rules-other-matches').get_by_role('button', name='Личные правила · 1').click()
    expect(rows).to_have_count(1)
    expect(rows).to_contain_text('questions')
    expect(page.locator('#rules-query')).to_have_value('questions')
    page.locator('#rules-clear').click()
    state('keep')
    expect(rows).to_have_count(1)
    expect(rows).to_contain_text('open-example')
    select_scope(page, 'team')
    expect(rows).to_have_count(0)
    expect(page.locator('#rules-empty')).to_be_visible()
    page.locator('#rules-clear').click()
    expect(rows).to_have_count(2)
    page.locator('#rules-query').fill('Сервис')
    expect(rows).to_have_count(1)
    expect(rows).to_contain_text('issue-tracker')

    # Download all scopes even when search results contain just one row.
    with page.expect_download() as download:
        page.locator('#rules-export').click()
    assert download.value.suggested_filename == 'kaponir-rules.json'
    bundle = json.loads(download.value.path().read_text())
    assert bundle == {'format': 'kaponir-rules', 'version': 1,
                      'rules': {s['scope']: s['file'] for s in api('/api/v1/rules')}}
    page.locator('#rules-clear').click()
    state('all')
    before = rows.locator('.rule-subject strong').all_text_contents()
    page.locator('#rules-sort').click()
    assert rows.locator('.rule-subject strong').all_text_contents() == before[::-1]

    select_scope(page, 'personal')
    page.locator('#rules-new').click()
    form = page.locator('#rule-editor')
    expect(form.locator('[name=pattern]')).to_be_focused()
    expect(form.locator('[name=scope]')).to_have_value('personal')
    form.locator('#rf-test summary').click()
    for method, expected_text in [('value', 'CedarDesk'), ('template', 'birch'), ('regex', 'REQ-2048')]:
        form.locator('[name=ptype]').select_option(method)
        form.locator('#rf-example').click()
        form.locator('#rf-try').click()
        expect(form.locator('#rf-test-result mark')).to_have_text(expected_text)
    form.locator('[name=pattern]').fill('имя=(\\p{L}+)')
    form.locator('#rf-sample').fill('имя=Берёза')
    form.locator('#rf-try').click()
    expect(form.locator('#rf-test-result mark')).to_have_text('Берёза')
    form.locator('[name=pattern]').fill('[')
    form.locator('#rf-try').click()
    expect(form.locator('#rf-test-status')).to_contain_text('unclosed')
    form.locator('[name=ptype]').select_option('value')
    form.locator('#rf-test summary').click()
    form.locator('[name=pattern]').fill('CedarDesk')
    form.locator('[name=kind]').fill('PROJ')
    form.locator('[name=scope]').select_option('team')
    expect(form.locator('[name=enforced]')).to_be_hidden()
    form.locator('[name=note]').fill('Внутренний проект команды')
    form.locator('[name=case_sensitive]').check()
    form.screenshot(path=output/'after-editor.png', animations='disabled')
    form.locator('[name=action]').select_option('keep')
    expect(form.locator('[name=kind]')).to_be_hidden()
    expect(form.locator('[name=strategy]')).to_be_hidden()
    form.locator('[name=scope]').select_option('global')
    expect(form.locator('[name=enforced]')).to_be_visible()
    form.locator('[name=scope]').select_option('team')
    form.locator('[name=action]').select_option('mask')
    form.get_by_role('button', name='Создать правило').click()
    expect(form).to_be_hidden()
    created = rows.filter(has_text='CedarDesk')
    expect(created).to_have_count(1)
    expect(page.locator('#rule-scope-title')).to_have_text('Правила команды')
    expect(created).to_have_attribute('data-scope', 'team')

    # Edit the existing row, retaining its identity and scoped domain list.
    created.get_by_role('button', name='Изменить правило «CedarDesk»').focus()
    page.keyboard.press('Enter')
    expect(form.locator('[name=pattern]')).to_have_value('CedarDesk')
    expect(form.locator('[name=scope]')).to_be_disabled()
    expect(form.locator('[name=case_sensitive]')).to_be_checked()
    form.locator('[name=pattern]').fill('CedarDesk-Updated')
    form.locator('[name=note]').fill('Отредактированный проект')
    form.locator('[name=kind]').fill('SVC')
    form.locator('[name=strategy]').select_option('hmac')
    # A populated but hidden preview must not fire a masking request when saving a rule.
    page.locator('#m-input').evaluate("(input) => { input.value = 'CedarDesk-Updated'; }")
    hidden_masks = []
    def track_mask(request):
        if request.url.endswith('/api/v1/ui/mask'):
            hidden_masks.append(request.url)
    page.on('request', track_mask)
    form.get_by_role('button', name='Сохранить изменения').click()
    expect(form).to_be_hidden()
    edited = next(s for s in api('/api/v1/rules') if s['scope'] == 'team')['file']
    updated = next(rule for rule in edited['rule'] if rule.get('value') == 'CedarDesk-Updated')
    assert updated['kind'] == 'SVC' and updated['strategy'] == 'hmac'
    assert updated['note'] == 'Отредактированный проект' and updated['case_sensitive']
    assert edited['corp']['domains'] == ['company.example', 'support.example', 'lab.example']
    expect(created.get_by_role('button', name='Изменить правило «CedarDesk-Updated»')).to_be_focused()
    assert not hidden_masks
    with page.expect_request(lambda request: request.url.endswith('/api/v1/ui/mask')):
        page.evaluate("showTab('mask')")
    assert len(hidden_masks) == 1
    page.remove_listener('request', track_mask)
    page.evaluate("showTab('rules')")

    # Opening a regex exposes its type and value rather than a blank literal editor.
    select_scope(page, 'global')
    rows.get_by_role('button', name='Изменить правило «FIN-[0-9]{4}»').click()
    expect(form.locator('[name=ptype]')).to_have_value('regex')
    expect(form.locator('[name=pattern]')).to_have_value('FIN-[0-9]{4}')
    page.keyboard.press('Escape')
    expect(rows.get_by_role('button', name='Изменить правило «FIN-[0-9]{4}»')).to_be_focused()
    select_scope(page, 'team')

    # Keep a confirmation open while a different client deletes an earlier row.
    created.get_by_role('button', name='Удалить правило «CedarDesk-Updated»').click()
    dialog = page.locator('#rule-delete')
    expect(dialog.get_by_role('button', name='Отмена')).to_be_focused()
    team = next(s for s in api('/api/v1/rules') if s['scope'] == 'team')
    api('/api/v1/rules/team/0?revision='+team['revision'], method='DELETE')
    dialog.get_by_role('button', name='Удалить правило', exact=True).click()
    expect(page.locator('#toast')).to_contain_text('Список изменился')
    expect(created).to_have_count(1)
    created.get_by_role('button', name='Удалить правило «CedarDesk-Updated»').click()
    page.keyboard.press('Escape')
    expect(created).to_have_count(1)
    created.get_by_role('button', name='Удалить правило «CedarDesk-Updated»').click()
    dialog.get_by_role('button', name='Удалить правило', exact=True).click()
    expect(created).to_have_count(0)
    assert any(r.get('id') == 'tracker' for s in api('/api/v1/rules') for r in s['file']['rule'])

    mask = lambda: api('/api/v1/anonymize', {'text': 'questions', 'session': 'rules-audit'})['text']
    token = mask()
    assert token != 'questions'
    page.locator('[data-rules-view=audit]').click()
    audit = page.locator('#audit-list tbody tr')
    rule = audit.filter(has_text='questions').filter(has_text='kaponir discover')
    expect(rule.locator('.audit-state')).to_have_text('Включено')
    rule.locator('td').nth(3).click()
    expect(form.locator('[name=pattern]')).to_have_value('questions')
    form.locator('[name=note]').fill('kaponir discover · проверено')
    form.get_by_role('button', name='Сохранить изменения').click()
    expect(rule).to_contain_text('kaponir discover · проверено')
    rule.get_by_role('button', name='Отключить').click()
    expect(rule.locator('.audit-state')).to_have_text('Отключено')
    expect(rule.get_by_role('button', name='Включить снова')).to_be_focused()
    expect(rule).to_contain_text('Общее слово или публичное обозначение')
    assert mask() == 'questions'
    assert api('/api/v1/deanonymize', {'text': token, 'session': 'rules-audit'})['text'] == 'questions'
    rule.get_by_role('checkbox').check()
    expect(page.locator('#audit-disable')).to_be_hidden()
    page.locator('#audit-enable').click()
    expect(rule.locator('.audit-state')).to_have_text('Включено')
    assert mask() != 'questions'
    page.screenshot(path=output/'after-audit.png', animations='disabled')
    rule.get_by_role('button', name='Удалить правило').click()
    expect(dialog.get_by_role('button', name='Отмена')).to_be_focused()
    page.keyboard.press('Escape')
    expect(rule.get_by_role('button', name='Удалить правило')).to_be_focused()
    rule.get_by_role('button', name='Удалить правило').click()
    dialog.get_by_role('button', name='Удалить правило').click()
    expect(rule).to_have_count(0)
    memory = audit.filter(has_text='questions').filter(has_text='Память сессии')
    memory.get_by_role('button', name='Удалить из памяти').click()
    expect(dialog.get_by_role('heading')).to_have_text('Удалить значение из памяти?')
    dialog.get_by_role('button', name='Удалить из памяти').click()
    expect(memory).to_have_count(0)
    expect(page.locator('#audit-refresh')).to_be_focused()
    assert api('/api/v1/deanonymize', {'text': token, 'session':'fresh-audit'})['text'] == 'questions'
    assert mask() == 'questions'


    page.locator('[data-rules-view=list]').click()
    state('disabled')
    expect(rows).to_have_count(1)
    expect(rows).to_contain_text('ArchiveDemo')
    choose_preference(page, 'language', 'en')
    expect(page.locator('#rules-export')).to_have_text('Download all rules')
    page.get_by_role('button', name='Rule packs', exact=True).click()
    expect(page.get_by_role('switch', name='Russian identifiers')).to_be_checked()
    page.locator('[data-rules-view=list]').click()
    expect(rows).to_contain_text('Disabled')
    expect(page.locator('#rule-scope-title')).to_have_text('Team rules')
    expect(page.locator('#scope-domains-tab')).to_have_text('Domain rules')
    choose_preference(page, 'theme', 'light')
    page.set_viewport_size({'width': 390, 'height': 844})
    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    page.locator('#scope-domains-tab').click()
    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    page.locator('#scope-rules-tab').click()
    page.locator('#rules-new').click()
    expect(form.get_by_role('button', name='Create rule')).to_be_visible()
    page.keyboard.press('Escape')
    expect(page.locator('#rules-new')).to_be_focused()


def check_legacy_domains(page, api, output):
    def group():
        return next(s for s in api('/api/v1/rules') if s['scope'] == 'global')

    current = group()
    corp = current['file']['corp']
    assert corp['domains'].count('group.q7') == 1 and 'q7.ru' in corp['domains']
    assert not any(r['kind'].upper() == 'DOM' for r in current['file']['rule'])
    rich = {r['id']: r for r in corp['rule']}
    assert rich['legacy-zone']['note'] == 'From the old catalog'
    assert rich['legacy-pattern']['disabled'] and rich['legacy-pattern']['enforced']

    select_scope(page, 'global')
    page.locator('#scope-domains-tab').click()
    rows = page.locator('.scope-domain-list:visible')
    simple = rows.get_by_role('button', name='Изменить домен «group.q7»')
    expect(simple).to_be_visible()
    rows.get_by_role('button', name='Изменить правило «hqcorp.ru»').click()
    expect(page.locator('#rf-note')).to_have_value('From the old catalog')
    page.locator('#rf-pattern').fill('opszone.ru')
    page.locator('#rf').get_by_role('button', name='Сохранить изменения').click()
    expect(rows.get_by_role('button', name='Изменить правило «opszone.ru»')).to_be_visible()
    assert group()['file']['corp']['rule'][0]['id'] == 'legacy-zone'
    field = page.locator('.domain-add:visible input')
    field.fill('OPSZONE.RU')
    page.locator('.domain-add:visible button').click()
    assert field.evaluate('el => !el.validity.valid')
    field.fill('group.q7')
    expect(page.locator('.domain-preview:visible .masked')).to_have_text('anon-sub-1.anon-dom-1')
    field.fill('')
    page.screenshot(path=output/'legacy-domains.png', animations='disabled')
    left = simple.bounding_box()
    right = rows.get_by_role('button', name='Удалить group.q7', exact=True).bounding_box()
    assert 0 <= right['x'] - left['x'] - left['width'] <= 12
    page.set_viewport_size({'width':390,'height':844})
    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    page.screenshot(path=output/'legacy-domains-mobile.png', animations='disabled')
    for host in ['group.q7', 'q7.ru', 'opszone.ru']:
        source = 'https://git.' + host + ':8443/docs'
        result = api('/api/v1/ui/mask', {'text':source, 'commit':False})
        assert {(r['original'], r['kind']) for r in result['replacements']} >= {(host,'DOM'),('git','SUB')}, result
        tokenized = api('/api/v1/anonymize', {'text':source, 'session':'legacy-domains'})['text']
        assert re.fullmatch(r'https://anon-sub-\d+\.anon-dom-\d+:8443/docs', tokenized), tokenized
        assert api('/api/v1/deanonymize', {'text':tokenized, 'session':'legacy-domains'})['text'] == source


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path)
    parser.add_argument('--baseline', type=Path)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    base = f'http://127.0.0.1:{free_port()}'
    def api(path, body=None, method=None):
        req = Request(base+path, data=None if body is None else json.dumps(body).encode(), method=method,
                      headers={'Content-Type': 'application/json'})
        with urlopen(req, timeout=20) as res:
            return json.load(res)
    env = {k: v for k, v in os.environ.items() if not k.startswith('KAPONIR_')}
    with tempfile.TemporaryDirectory() as home, sync_playwright() as pw:
        subprocess.run([args.binary.resolve(), '--home', home, 'init'], env=env, capture_output=True, check=True)
        browser = pw.chromium.launch(executable_path=shutil.which('chromium'), args=['--no-sandbox'])
        @contextmanager
        def server(binary):
            proc = subprocess.Popen([binary.resolve(), '--home', home, 'serve', '--listen', base[7:]],
                                    env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            try:
                wait_for(lambda: api('/api/v1/ui/info'))
                yield
            finally:
                proc.terminate()
                proc.wait(timeout=15)
        for baseline, binary in [(True, args.baseline), (False, args.binary)]:
            if not binary:
                continue
            with server(binary):
                if baseline or not args.baseline:
                    seed(api)
                page = browser.new_page(viewport={'width': 1440, 'height': 960}, locale='ru-RU', color_scheme='dark')
                errors = []
                page.on('pageerror', lambda error: errors.append(str(error)))
                page.goto(base+'/ui/#rules')
                expect(page.locator('#rules-list')).to_contain_text('Orion')
                if baseline:
                    page.screenshot(path=args.output/'before-list.png', animations='disabled')
                    if page.locator('#rules-new').count():
                        page.locator('#rules-new').click()
                    else:
                        page.locator('#rule-editor summary').click()
                    page.locator('#rf [name=pattern]').fill('CedarDesk')
                    page.locator('#rf [name=kind]').fill('PROJ')
                    page.locator('#rf [name=scope]').select_option('team')
                    page.locator('#rf [name=note]').fill('Внутренний проект команды')
                    page.locator('#rf [name=case_sensitive]').check()
                    page.locator('#rule-editor').screenshot(path=args.output/'before-editor.png')
                else:
                    check(page, api, args.output)
                assert not errors, errors
                page.close()
                if not baseline:
                    api('/api/v1/ui/rule-packs', {'key':'region-ru', 'enabled':False}, 'PUT')
                    api('/api/v1/ui/rule-packs', {'key':'public/linux-commands-v1', 'enabled':True}, 'PUT')
        with server(args.binary):
            saved = api('/api/v1/ui/rule-packs')
            assert any(p['id'] == 'linux-commands-v1' and p['enabled'] for p in saved['public'])
            assert any(p['key'] == 'region-ru' and not p['enabled'] for p in saved['data'])
            assert all(p['id'] != 'region-ru' for p in api('/api/v1/ui/info')['packs'])
        # Start from legacy files, including duplicate host spellings and indexed corporate rules.
        path = Path(home) / 'rules' / 'global.toml'
        with path.open('a') as rules:
            rules.write('''
[[rule]]
kind = "DOM"
value = "GROUP.Q7."
[[rule]]
kind = "dom"
value = "group.q7"
[[rule]]
id = "legacy-zone"
kind = "DOM"
value = "hqcorp.ru"
note = "From the old catalog"
[[rule]]
id = "between-domains"
kind = "PROJ"
value = "CedarBetween"
[[rule]]
kind = "DOM"
value = "q7.ru"
[[rule]]
id = "legacy-pattern"
kind = "DOM"
regex = "DNS-[0-9]+"
enforced = true
disabled = true
''')
        with server(args.binary):
            page = browser.new_page(viewport={'width':1440,'height':960}, locale='ru-RU', color_scheme='light')
            page.goto(base+'/ui/#rules')
            check_legacy_domains(page, api, args.output)
            check_mail(page, api)
            check_compact_findings(page, api, base)
            page.close()
        with server(args.binary):
            current = next(s for s in api('/api/v1/rules') if s['scope'] == 'global')
            stored = tomllib.loads(path.read_text())
            assert all(r.get('kind', '').upper() != 'DOM' for r in stored['rule'])
            assert any(r.get('value') == 'opszone.ru' and r.get('note') == 'From the old catalog' for r in stored['corp']['rule'])
            offset = next(i for i, r in enumerate(current['file']['corp']['rule']) if r['id'] == 'legacy-pattern')
            api(f"/api/v1/rules/global/{current['domain_indices'][offset]}?revision={current['revision']}", method='DELETE')
            remaining = tomllib.loads(path.read_text())
            assert any(r.get('id') == 'between-domains' for r in remaining['rule'])
            assert [r['id'] for r in remaining['corp']['rule']] == ['legacy-zone']
            assert set(remaining['corp']['domains']) >= {'group.q7', 'q7.ru'}
        browser.close()
    print('Verified pack switches, inherited selections, rule examples, three rule groups, scoped domains, cross-group search, all-scope export, guarded edits and audit.')


if __name__ == '__main__':
    main()
