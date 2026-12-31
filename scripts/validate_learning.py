#!/usr/bin/env python3
"""Background learning against deterministic API, S1 and worker fixtures."""
import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import threading
import time
import urllib.parse
import urllib.request
import urllib.error
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from session_provider_fixture import session_reply
from validate_console import choose_preference, free_port, wait_for


def check_browser(base, api, output, partial_job):
    from playwright.sync_api import sync_playwright, expect
    import shutil
    with sync_playwright() as playwright:
        browser=playwright.chromium.launch(executable_path=shutil.which('chromium') or shutil.which('google-chrome'),headless=True,args=['--no-sandbox'])
        page=browser.new_page(viewport={'width':1440,'height':1000},locale='ru-RU',color_scheme='dark')
        errors=[];page.on('pageerror',lambda error:errors.append(str(error)))
        page.goto(base+'/ui/#jobs/learning/'+partial_job['id'])
        detail=page.locator('#jobs-content')
        expect(detail.locator('.job-state')).to_have_text('Ошибка')
        expect(detail).to_contain_text('Сохранено находок · 1')
        expect(detail.get_by_role('button',name='Открыть находки этого запуска')).to_be_visible()
        page.goto(base+'/ui/#worker')
        page.locator('#queue-completed').filter(has_text=re.compile(r'^[1-9]')).wait_for()
        assert page.locator('#queue-chart .queue-bar').count()==24
        assert page.locator('#queue-average').inner_text()!='—'
        page.locator('#queue-open-pending').click()
        page.wait_for_function("() => location.hash==='#review' && document.querySelector('#review-source').value==='learning'")
        page.goto(base+'/ui/#analysis')
        page.wait_for_function("() => document.querySelector('#analysis-provider')?.value==='api'")
        note = page.locator('#analysis-session-rules')
        expect(note).to_be_visible()
        expect(note).to_contain_text('отдельную оценку S1')
        post = page.locator('#analysis-post-review')
        expect(post).not_to_be_checked()
        post.check()
        expect(page.locator('#analysis-post-disclosure')).to_be_visible()
        expect(page.locator('#analysis-post-key')).to_have_attribute('type', 'password')
        page.locator('#analysis-post-protocol').select_option('systemone')
        post.uncheck()
        expect(page.locator('#analysis-post-url')).to_be_disabled()
        page.locator('#analysis-parallelism').fill('10')
        page.locator('#analysis-form details.advanced-settings').evaluate('(node)=>node.open=true')
        page.locator('#analysis-context-tokens').fill('8192')
        page.locator('#analysis-output-tokens').fill('2048')
        page.locator('#analysis-target-input').fill('2048')
        page.locator('#analysis-save').click()
        page.wait_for_function("() => document.querySelector('#analysis-result').textContent.includes('Настройки сохранены')")
        page.locator('#analysis-test').click()
        page.wait_for_function("() => document.querySelector('#analysis-result').textContent==='Подключение проверено'")
        assert api('/api/v1/ui/analysis')['settings']['parallelism']==10
        assert api('/api/v1/ui/analysis')['settings']['inference']['max_output_tokens']==2048
        assert api('/api/v1/ui/analysis')['settings']['chunking']['target_input_tokens']==2048
        page.reload();page.wait_for_function("() => document.querySelector('#analysis-parallelism').value==='10'")
        assert page.locator('#analysis-context-tokens').input_value()=='8192'
        page.locator('#analysis-form details.advanced-settings').evaluate('(node)=>node.open=true')
        page.locator('#analysis-context-tokens').locator('xpath=../..').get_by_role('button',name='Пояснение настройки').click()
        assert page.locator('#setting-help-popup').is_visible()
        page.keyboard.press('Escape')
        page.locator('#analysis-navigation [data-go=categorization]').click()
        page.locator('#categorization-test').click()
        page.wait_for_function("() => document.querySelector('#categorization-result').textContent==='Подключение проверено'")
        page.locator('#analysis-navigation [data-go=worker]').click()
        page.locator('#learning-open-history').click()
        page.wait_for_function("() => location.hash==='#review' && document.querySelector('[data-review-view=history]').getAttribute('aria-pressed')==='true'")
        page.locator('[data-review-view=pending]').click()
        pending=next(e for e in api('/api/v1/ui/learning')['entries'] if e['value']=='CedarCat85')
        selector='[data-learning-id="'+pending['id']+'"]'
        page.locator('#review-list').get_by_role('button',name=pending['value'],exact=True).click()
        proposal = next(i for i in api('/api/v1/ui/review?status=proposals')['items'] if i['id']==pending['id'])['proposal']
        assert proposal['source']=='categorization' and proposal['action']=='mask'
        page.locator('#finding-detail '+selector).locator('[data-accept-proposal]').click()
        wait_for(lambda:any(e['id']==pending['id'] and e['state']=='active' for e in api('/api/v1/ui/learning')['entries']))
        page.locator('[data-review-view=history]').click()
        page.locator('#review-list').get_by_role('button',name=pending['value'],exact=True).click()
        page.locator('#finding-detail '+selector).get_by_role('button',name='Отменить правило',exact=True).click()
        page.locator('#review-confirm-apply').click()
        wait_for(lambda:any(e['id']==pending['id'] and e['state']=='rolled_back' for e in api('/api/v1/ui/learning')['entries']))
        page.locator('#tab-review [data-go=discover]').click()
        if page.locator('#d-settings').get_attribute('open') is None:
            page.locator('#d-settings > summary').click()
        page.locator('#d-mode').select_option('background')
        page.locator('#d-text').fill('Internal label CedarBrowser86')
        page.locator('#d-analyze').click()
        wait_for(lambda:any(e['value']=='CedarBrowser86' and e['state']=='active' for e in api('/api/v1/ui/learning')['entries']))
        page.locator('[data-tab=settings]').click()
        page.locator('#analysis-navigation [data-go=worker]').click()
        page.locator('#learning-toggle').click()
        wait_for(lambda:not api('/api/v1/ui/analysis')['settings']['enabled'])
        page.wait_for_function("() => document.querySelector('#learning-state').textContent==='Анализ приостановлен'")
        page.locator('#learning-toggle').click()
        wait_for(lambda:api('/api/v1/ui/analysis')['settings']['enabled'])
        for width in [390,1440]:
            page.set_viewport_size({'width':width,'height':1000})
            for theme in ['dark','light']:
                choose_preference(page, 'theme', theme)
                for tab in ['analysis','categorization','jobs/learning/'+pending['job_id']]:
                    page.evaluate('(tab)=>showTab(tab)',tab);page.wait_for_timeout(200)
                    if tab.startswith('jobs/'):
                        page.locator('.inference-details').first.evaluate('(node)=>node.open=true')
                    assert page.evaluate('document.documentElement.scrollWidth<=innerWidth'),(width,theme,tab)
                    page.screenshot(path=str(output/f'learning-{tab.split(chr(47))[0]}-{theme}-{width}.png'),full_page=True)
        page.set_viewport_size({'width':1440,'height':1000})
        choose_preference(page, 'language', 'en')
        page.evaluate("showTab('analysis')")
        page.wait_for_function("() => document.documentElement.lang==='en'")
        page.screenshot(path=str(output/'learning-analysis-en-1440.png'),full_page=True)
        assert not errors,errors
        browser.close()


def check_removed_learning(api, completed, restart):
    """High confidence in a later document cannot undo an operator's edit."""
    for route, approve, other in [('learning', 'approve', 'review/learning'),
                                  ('review/learning', 'mask', 'learning')]:
        value = 'CedarEdited' + ('A' if route == 'learning' else 'B')
        def submit(label):
            body = {'documents': [{'name': label + '.txt', 'text': label + ' project ' + value}]}
            assert api('/api/v1/ui/analysis/documents', body)['queued'] == 1
            return [e for e in wait_for(completed)['entries'] if e['value'] == value]

        entry, = submit('Original')
        assert entry['state'] == 'active' and entry['automatic'], entry
        team = next(s for s in api('/api/v1/rules') if s['scope'] == 'team')
        index = next(i for i, r in enumerate(team['file']['rule']) if r['id'] == entry['rule_id'])
        manual = value + 'Manual'
        api('/api/v1/rules/team/' + str(index), {
            'revision': team['revision'], 'pattern': {'type': 'value', 'text': manual}}, 'PATCH')
        restart()
        first = '/api/v1/ui/' + route + '/' + entry['id'] + '/'
        try:
            api(first + 'rollback', {})
        except urllib.error.HTTPError as error:
            assert error.code == 400 and json.load(error)['error']['message'] == 'rule_was_edited'
        else:
            raise AssertionError('rollback claimed a manually edited rule')
        entries = submit('Repeated')
        assert len(entries) == 2 and all(e['state'] == 'pending' for e in entries), entries
        assert api('/api/v1/ui/mask', {'text': value})['text'] == value
        assert api('/api/v1/ui/mask', {'text': manual})['text'] != manual
        assert api(first + approve, {'kind': 'PROJ', 'scope': 'team'})['state'] == 'active'
        assert api('/api/v1/ui/mask', {'text': value})['text'] != value
        assert api('/api/v1/ui/' + other + '/' + entry['id'] + '/rollback', {})['state'] == 'rolled_back'
        third = submit('After rollback')
        assert len(third) == 3 and any(e['state'] == 'rejected' and
            e['reason'] == 'previously_rejected' for e in third), third
        assert api('/api/v1/ui/mask', {'text': manual})['text'] != manual


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary',type=Path)
    parser.add_argument('--output',type=Path,default=Path('artifacts/learning'))
    args=parser.parse_args();binary=args.binary.resolve();args.output.mkdir(parents=True,exist_ok=True)
    enabled=True; allow=threading.Event();started=threading.Event();lock=threading.Lock()
    model_calls=[];review_calls=[];upstream=[];active=0;peak=0
    review_started=threading.Event()
    classify_allowed=threading.Event()
    session_calls=[]
    score_calls=[]
    class Fixture(BaseHTTPRequestHandler):
        def log_message(self,*_):pass
        def reply(self,body,status=200):
            data=json.dumps(body).encode();self.send_response(status);self.send_header('Content-Type','application/json');self.send_header('Content-Length',str(len(data)));self.end_headers();self.wfile.write(data)
        def do_GET(self):
            if self.path=='/status':self.reply({'online':True,'configured':True,'can_manage':True,'enabled':enabled,'state':'ready' if enabled else 'disabled','models':{'qwen3.5-2b':{'downloaded':True,'state':'ready'}},'model_verification':True,'runtime_ready':True})
            else:self.reply({'data':[{'id':'fixture-model'}]})
        def do_POST(self):
            nonlocal enabled,active,peak
            body=json.loads(self.rfile.read(int(self.headers.get('Content-Length','0'))))
            if self.path in ['/enable','/disable']:
                enabled=self.path=='/enable';self.reply({'enabled':enabled});return
            if self.path in ('/score/decisions', '/score/systemone'):
                assert self.headers.get('Authorization') == 'Bearer score-fixture'
                assert body['model'] == 'fixture-score'
                decisions = self.path.endswith('/decisions')
                state = json.loads(body['input' if decisions else 'state'])
                score_calls.append(state)
                assert state['user'].count('[VALUE]') == 1
                if 'unavailable' in state['user']:
                    self.reply({}, 503)
                    return
                score = .85 if 'edgecase' in state['user'] else .86
                if decisions:
                    answers = [{'name':'reliable', 'type':'predicate', 'probability':score}]
                else:
                    answers = {'reliable':{'type':'noul', 'noul':score}}
                self.reply({'model':'fixture-score', 'answers':answers})
                return
            if self.path=='/analysis':
                assert self.headers.get('Authorization') == 'Bearer detection-fixture'
                reply=session_reply(body, ('CedarFirst86', 'CedarQuestionSample'))
                if reply:
                    stage, decisions=reply
                    source=body['messages'][-1]['content']
                    with lock:
                        session_calls.append((stage, source))
                    if 'RejectedFixturePayload' in source:
                        self.reply({'error': {'message': 'SensitiveProviderDetails'}}, status=400)
                        return
                    if stage=='scan':
                        started.set()
                        allow.wait(timeout=15)
                    else:
                        review_started.set()
                        classify_allowed.wait(timeout=15)
                    self.reply({'choices':[{'finish_reason':'stop','message':{'content':json.dumps(decisions)}}]})
                    return
                payload=json.loads(body['messages'][1]['content'])
                if 'items' in payload:
                    if all('marked_record' in item for item in payload['items']):
                        decisions=[{'id':item['id'], 'verdict':'keep' if item['value'].startswith('zorgpublic') else 'mask',
                                    'reason':'Public sample' if item['value'].startswith('zorgpublic') else 'Internal project'}
                                   for item in payload['items']]
                        self.reply({'choices':[{'finish_reason':'stop','message':{'content':json.dumps({'decisions':decisions})}}]})
                        return
                    decisions=[]
                    for item in payload['items']:
                        value=item['value']
                        review_calls.append(value)
                        decisions.append({
                            'id':item['id'],'kind':('DOM' if value.endswith('.example') else 'AMOUNT' if value=='250 USD' else 'PROJ'),
                            'scope':'personal' if value=='batchmanual.example' else 'team',
                            'action':'keep' if value=='CedarAutoPublic' else 'mask',
                            'confidence':.85 if value=='CedarAutoReviewEdge' else .99,
                            'reason':'Fixture decision based on the excerpt',
                        })
                    self.reply({'choices':[{'finish_reason':'stop','message':{'content':json.dumps({'decisions':decisions})}}]})
                    return
                source=payload['source']
                with lock: model_calls.append(source);active+=1;peak=max(peak,active)
                started.set();allow.wait(timeout=15);time.sleep(.15)
                if ('CedarBudgetA' in source and 'CedarBudgetB' in source) or ('CedarPartialGood' in source and 'MODEL_FAIL_MARKER' in source):
                    with lock:active-=1
                    self.reply({'choices':[{'finish_reason':'length','message':{'content':'{"candidates":['}}],
                        'usage':{'prompt_tokens':1000,'completion_tokens':1600,'total_tokens':2600}});return
                if 'MODEL_FAIL_MARKER' in source:
                    with lock:active-=1
                    self.reply({'error':{'code':'service_unavailable'}},503);return
                candidates=[]
                for value in dict.fromkeys(re.findall(r'Cedar[A-Za-z0-9]+',source)):
                    confidence=.84 if 'Low84' in value else .85 if 'Edge85' in value else .99 if 'Cat85' in value else .96
                    candidates.append({'value':value,'kind':'PROJ','confidence':confidence})
                for value in ['northbridge.example', 'advicezone.example', 'reviewzone.example']:
                    if value in source:
                        candidates.append({'value':value, 'kind':'DOM', 'confidence':.98})
                for value in ['questions','gemini-3.8-flash','...']:
                    if value in source:candidates.append({'value':value,'kind':'PROJ','confidence':.99})
                candidates.append({'value':'InventedWithoutEvidence','kind':'PROJ','confidence':1.0})
                if 'CedarSaturate' in source:
                    candidates=candidates[:body['response_format']['json_schema']['schema']['properties']['candidates']['maxItems']]
                if 'CedarRepeatOne' in source:
                    candidates=[{'value':'CedarRepeatOne','kind':'PROJ','confidence':.96}]*24
                with lock:active-=1
                self.reply({'choices':[{'finish_reason':'stop','message':{'content':json.dumps({'candidates':candidates})}}]});return
            if self.path=='/choice':
                assert self.headers.get('Authorization') == 'Bearer s1-fixture'
                classify_allowed.wait(timeout=15)
                candidates = json.loads(body['state'])['candidates']
                answers = {
                    f'candidate_{i}': {'type': 'choice', 'choice': 'mask:team:DOM' if candidate['surface'].endswith('.example') else 'mask:team:PROJ',
                                       'confidence': .85 if 'Cat85' in candidate['surface'] else .99}
                    for i, candidate in enumerate(candidates)
                }
                self.reply({'answers': answers});return
            upstream.append(body)
            if any(tool.get('function', {}).get('name') == 'read_sample' for tool in body.get('tools', [])):
                tool_count = sum(m['role'] == 'tool' for m in body['messages'])
                if tool_count < 2:
                    self.reply({'choices':[{'finish_reason':'tool_calls','message':{
                        'role':'assistant','content':'Intermediate commentary','tool_calls':[{
                            'id':f'call_{tool_count}', 'type':'function','function':{'name':'read_sample','arguments':'{}'}
                        }]}}]})
                else:
                    self.reply({'choices':[{'finish_reason':'stop','message':{'role':'assistant',
                        'reasoning_content':'Private reasoning marker','content':'Both samples reviewed.'}}]})
                return
            text=body['messages'][-1]['content']
            if body.get('stream'):
                self.send_response(200);self.send_header('Content-Type','text/event-stream');self.end_headers()
                for part in [text[:len(text)//2],text[len(text)//2:]]:
                    self.wfile.write(('data: '+json.dumps({'choices':[{'index':0,'delta':{'content':part}}]})+'\n\n').encode());self.wfile.flush();time.sleep(.03)
                self.wfile.write(b'data: [DONE]\n\n')
            else:self.reply({'choices':[{'message':{'role':'assistant','content':text}}]})
    fixture=ThreadingHTTPServer(('127.0.0.1',0),Fixture);fixture.daemon_threads=True
    threading.Thread(target=fixture.serve_forever,daemon=True).start();model_base=f'http://127.0.0.1:{fixture.server_port}'
    env={k:v for k,v in os.environ.items() if not k.startswith('KAPONIR_')};env['KAPONIR_WORKER_URL']=model_base
    with tempfile.TemporaryDirectory(prefix='kaponir-learning-') as directory:
        home=Path(directory);subprocess.run([binary,'--home',home,'init'],env=env,capture_output=True,check=True)
        base=f'http://127.0.0.1:{free_port()}';log=(args.output/'server.log').open('w');process=None
        def api(path,body=None,method=None,headers=None):
            req=urllib.request.Request(base+path,data=None if body is None else json.dumps(body).encode(),headers={'Content-Type':'application/json', **(headers or {})},method=method)
            with urllib.request.urlopen(req,timeout=30) as response:
                return response.read().decode() if 'text/event-stream' in response.headers.get('Content-Type','') else json.load(response)
        def start():
            nonlocal process
            process=subprocess.Popen([binary,'--home',home,'serve','--listen',base.removeprefix('http://'),'--openai-upstream',model_base],env=env,stdout=log,stderr=log)
            wait_for(lambda:api('/api/v1/ui/info'))
        def stop():
            if process and process.poll() is None:process.terminate();process.wait(timeout=20)
        def configure(role,**changes):
            old=api('/api/v1/ui/'+role)['settings'];old.update(changes)
            return api('/api/v1/ui/'+role,{'settings':old},'PUT')['settings']
        def completed():
            value=api('/api/v1/ui/learning')
            return value if not value['summary']['queued'] and not value['summary']['running'] else None
        try:
            start()
            assert not api('/api/v1/ui/analysis')['settings']['enabled']
            api('/api/v1/connections',{'kind':'openai','name':'Fixture','base_url':model_base,'api_key':'fixture','pool':True,'models':['fixture-model'],'auto_models':False})
            category = api('/api/v1/ui/categorization')['settings']
            category['provider'] = 's1'
            category['http'].update(url=model_base+'/choice', protocol='systemone', model='fixture-s1')
            api('/api/v1/ui/categorization', {'settings': category, 'key': 's1-fixture'}, 'PUT')
            detection = api('/api/v1/ui/analysis')['settings']
            detection.update(provider='api', enabled=True, url=model_base+'/analysis', model='fixture', parallelism=1)
            api('/api/v1/ui/analysis', {'settings': detection, 'key': 'detection-fixture'}, 'PUT')
            first={'model':'fixture-model','stream':True,'messages':[{'role':'user','content':'Internal label CedarFirst86'}]}
            before=time.monotonic();response=api('/v1/chat/completions',first);elapsed=time.monotonic()-before
            assert 'CedarFirst86' in response and elapsed<2,(elapsed,response)
            assert started.wait(timeout=5),'background analysis did not start'
            assert not allow.is_set()
            assert api('/api/v1/ui/learning')['summary']['running']==1
            # A second client request completes while background inference is blocked.
            second={'model':'fixture-model','messages':first['messages']+[{'role':'assistant','content':'OK'},{'role':'user','content':'continue'}]}
            before=time.monotonic();api('/v1/chat/completions',second);assert time.monotonic()-before<2
            live = api('/api/v1/ui/jobs')
            running, queued = live['preview'][:2]
            assert (live['active'],live['queued']) == (2,1)
            assert running['kind']=='turn' and running['state']=='running' and running['event_id'] is not None
            assert queued['state']=='queued' and queued['event_id']!=running['event_id']
            assert running['progress']=={'stage':'detecting','completed':0,'total':1,'found':0}
            assert queued['progress'] is None and 'CedarFirst86' not in json.dumps(live)
            wait_for(lambda:api('/api/v1/ui/jobs?family=learning&id='+queued['id'])['jobs'][0]['queue_wait']=={'reason':'capacity','limit':1})
            route='/api/v1/ui/jobs?family=learning&id='+running['id']
            assert api(route)['jobs'][0]['session_id']==running['session_id']
            allow.set()
            wait_for(lambda:api(route)['jobs'][0]['progress']['stage']=='reviewing')
            # The worker publishes progress before the HTTP fixture receives the request.
            assert review_started.wait(timeout=5), 'review did not reach the fixture'
            assert [stage for stage, _ in session_calls] == ['scan','review'], session_calls
            classify_allowed.set()
            result=wait_for(completed)
            # Each turn checks its own retained snapshot. A session verdict does not
            # supply a numerical confidence or authorize a permanent rule.
            assert [stage for stage, _ in session_calls] == ['scan','review','scan','review'], session_calls
            assert session_calls[0][1].count('Internal label CedarFirst86') == 2
            assert session_calls[2][1].count('Internal label CedarFirst86') == 1
            follow_up = api('/api/v1/ui/jobs?family=learning&id='+queued['id'])['jobs'][0]
            assert follow_up['extracted']==0 and follow_up['diagnostics']['context_events']==2
            first_entry=next(e for e in result['entries'] if e['value']=='CedarFirst86')
            assert first_entry['state']=='pending' and first_entry['scenario_result']['verdict']=='mask',first_entry
            assert first_entry.get('confidence') is None
            assert api('/api/v1/anonymize',{'text':'CedarFirst86','session':'learned'})['text']=='CedarFirst86'
            api('/api/v1/ui/learning/'+first_entry['id']+'/approve',{'scope':'team','kind':'PROJ'})
            # Subsequent requests use the newly learned rule; previous token mappings remain reversible.
            masked=api('/api/v1/anonymize',{'text':'CedarFirst86','session':'learned'})
            assert 'CedarFirst86' not in masked['text']
            doc='CedarHigh86 CedarLow84 CedarEdge85 CedarCat85 questions gemini-3.8-flash ...'
            queued=api('/api/v1/ui/analysis/documents',{'documents':[{'name':'thresholds.txt','text':doc}]});assert queued['queued']==1
            result=wait_for(completed);entries={e['value']:e for e in result['entries']}
            assert entries['CedarHigh86']['state']=='active'
            for value in ['CedarLow84','CedarEdge85','CedarCat85']:assert entries[value]['state']=='pending',entries[value]
            assert not {'questions','gemini-3.8-flash','...','InventedWithoutEvidence'}&entries.keys()
            low=entries['CedarLow84'];api('/api/v1/ui/learning/'+low['id']+'/approve',{'scope':'team','kind':'PROJ'})
            api('/api/v1/ui/learning/'+entries['CedarEdge85']['id']+'/reject',{})
            api('/api/v1/ui/learning/'+first_entry['id']+'/rollback',{})
            assert api('/api/v1/anonymize',{'text':'CedarFirst86','session':'learned'})['text']=='CedarFirst86'
            assert api('/api/v1/deanonymize',{'text':masked['text'],'session':'learned'})['text']=='CedarFirst86'
            # A confident background classification installs the scoped domain mask immediately.
            def scoped_file(scope):
                return next(row['file'] for row in api('/api/v1/rules') if row['scope']==scope)
            def inspect_domain(value, scope='team'):
                file=scoped_file(scope)
                assert file['corp']['domains'].count(value)==1, file['corp']
                assert not any(r.get('value','').lower()==value for r in file['rule'])
                masked=api('/api/v1/ui/mask', {'text':'https://git.'+value+'/page', 'commit':False})
                assert {(r['original'], r['kind']) for r in masked['replacements']} >= {(value,'DOM'),('git','SUB')}
            domain='northbridge.example'
            api('/api/v1/ui/analysis/documents',{'documents':[{'name':'infra.txt','text':'Internal DNS zone '+domain}]})
            result=wait_for(completed)
            entry=next(e for e in result['entries'] if e['value']==domain)
            assert entry['state']=='active' and entry['automatic'] and entry['scope']=='team',entry
            inspect_domain(domain)
            stop();start()
            inspect_domain(domain)
            api('/api/v1/ui/analysis/documents',{'documents':[{'name':'infra-again.txt','text':'Internal DNS zone '+domain+' in another report'}]})
            wait_for(completed)
            inspect_domain(domain)
            assert scoped_file('team')['corp']['domain_rule_ids'][domain] == entry['rule_id']
            # The user may add another domain while the automatic rule is active.
            domains=scoped_file('team')['corp']['domains']
            api('/api/v1/rules/team/domains',{'domains':domains+['manual.example']},'PUT')
            api('/api/v1/ui/learning/'+entry['id']+'/rollback',{})
            remaining=scoped_file('team')['corp']['domains']
            assert domain not in remaining and 'manual.example' in remaining
            # Three independent jobs actually call the model in parallel.
            configure('analysis',parallelism=3)
            for i in range(3):api('/api/v1/ui/analysis/documents',{'documents':[{'name':f'parallel-{i}','text':f'New internal label CedarParallel{i}'}]})
            result=wait_for(completed);assert 1<peak<=3,peak
            assert result['summary']['queue_bytes']==0
            # Identical documents are not queued twice, even under a different filename.
            assert api('/api/v1/ui/analysis/documents',{'documents':[{'name':'duplicate.txt','text':doc}]})['queued']==0
            # Rollback blocks automatic relearning from another source.
            api('/api/v1/ui/analysis/documents',{'documents':[{'name':'other','text':'Other source repeats CedarFirst86'}]})
            result=wait_for(completed);assert any(e['value']=='CedarFirst86' and e['state']=='rejected' for e in result['entries'])
            before_calls=len(model_calls)
            api('/api/v1/ui/analysis/documents',{'documents':[{'name':'known-only','text':'project: CedarLow84'}]})
            result=wait_for(completed);assert len(model_calls)==before_calls and result['summary']['totals']['skipped_known']>0
            def restart():
                stop()
                start()
            check_removed_learning(api, completed, restart)
            result = wait_for(completed)
            # Pause stops collection; existing rules continue to mask.
            configure('analysis',enabled=False)
            api('/v1/chat/completions',{'model':'fixture-model','messages':[{'role':'user','content':'CedarPaused'}]})
            assert api('/api/v1/ui/learning')['summary']['queued']==0
            assert 'CedarLow84' not in api('/api/v1/anonymize',{'text':'CedarLow84'})['text']
            stats=result['summary']['activity']
            assert stats['completed_24h']==sum(stats['hourly'])==result['summary']['totals']['processed']
            assert stats['average_processing_ms']>0 and len(stats['hourly'])==24
            tracked_since=result['summary']['activity_since_ms']
            # Durable queue survives restart and is independent of event inspectors.
            configure('analysis',enabled=True);enabled=False
            api('/api/v1/ui/analysis/documents',{'documents':[{'name':'restart','text':'CedarRestart86 QueuePrivateFixture_482'}]})
            configure('analysis',enabled=False);assert api('/api/v1/ui/learning')['summary']['queued']==1
            wait_for(lambda:any(job.get('queue_wait')=={'reason':'analysis_paused'} for job in api('/api/v1/ui/jobs')['preview']))
            for path in home.glob('**/*'):
                if path.is_file() and ('.sqlite' in path.name or path.suffix=='.db'):
                    assert b'QueuePrivateFixture_482' not in path.read_bytes(),path
            stop();start();resumed=api('/api/v1/ui/learning')['summary']
            assert resumed['queued']==1 and resumed['activity_since_ms']==tracked_since
            assert resumed['activity']['completed_24h']==stats['completed_24h']
            configure('analysis',enabled=True);api('/api/v1/ui/worker/start',{})
            result=wait_for(completed);assert any(e['value']=='CedarRestart86' and e['state']=='active' for e in result['entries'])
            # Truncated output is retried by structural boundary, preserving all child results.
            api('/api/v1/ui/analysis/documents',{'documents':[{'name':'retry-split','text':'CedarBudgetA\n\nCedarBudgetB\n\nCedarBudgetC'}]})
            result=wait_for(completed)
            assert {'CedarBudgetA','CedarBudgetB','CedarBudgetC'} <= {e['value'] for e in result['entries']}
            retry_job=next(j for j in result['jobs'] if j['name']=='retry-split')
            assert retry_job['state']=='succeeded' and any(t.get('finish_reason')=='length' and t.get('completion_tokens')==1600 for t in retry_job['inference']),retry_job
            # A full list of distinct quoted values triggers subdivision; duplicates do not.
            chunking=api('/api/v1/ui/analysis')['settings']['chunking'];configure('analysis',chunking={**chunking,'max_candidates':2})
            api('/api/v1/ui/analysis/documents',{'documents':[{'name':'saturated','text':'CedarSaturateA\n\nCedarSaturateB\n\nCedarSaturateC\n\nCedarSaturateD'}]})
            result=wait_for(completed)
            assert {'CedarSaturateA','CedarSaturateB','CedarSaturateC','CedarSaturateD'} <= {e['value'] for e in result['entries']}
            configure('analysis',chunking=chunking)
            before_calls=len(model_calls)
            api('/api/v1/ui/analysis/documents',{'documents':[{'name':'duplicate-array','text':'Internal project CedarRepeatOne'}]})
            result=wait_for(completed);assert len(model_calls)==before_calls+1
            # Re-uploading with a different inference profile must not reuse a completed search.
            neutral='NEUTRAL_PROFILE_DOCUMENT alpha beta gamma'
            api('/api/v1/ui/analysis/documents',{'documents':[{'name':'profile-cache','text':neutral}]});wait_for(completed)
            assert api('/api/v1/ui/analysis/documents',{'documents':[{'name':'profile-cache','text':neutral}]})['queued']==0
            inference=api('/api/v1/ui/analysis')['settings']['inference']
            configure('analysis',inference={**inference,'max_output_tokens':inference['max_output_tokens']+1})
            before_calls=len(model_calls)
            assert api('/api/v1/ui/analysis/documents',{'documents':[{'name':'profile-cache','text':neutral}]})['queued']==1
            wait_for(completed);assert len(model_calls)==before_calls+1
            configure('analysis',inference=inference)
            # One failed fragment must not erase completed fragments or autoactivate partial findings.
            api('/api/v1/ui/analysis/documents',{'documents':[{'name':'partial','text':'CedarPartialGood\n\nMODEL_FAIL_MARKER'}]})
            result=wait_for(completed)
            partial=next(e for e in result['entries'] if e['value']=='CedarPartialGood')
            assert partial['state']=='pending' and partial['reason']=='analysis_partial',partial
            partial_job=next(j for j in result['jobs'] if j['name']=='partial')
            assert partial_job['state']=='failed' and partial_job['extracted']==1 and partial_job['retryable'],partial_job
            check_browser(base,api,args.output,partial_job)
            enabled=False
            configure('analysis',model='retry-detector')
            api('/api/v1/ui/learning/'+partial_job['id']+'/retry',{})
            retry_route='/api/v1/ui/jobs?family=learning&id='+partial_job['id']
            wait_for(lambda:api(retry_route)['jobs'][0].get('queue_wait')=={'reason':'worker_paused'})
            attempt=api(retry_route)['jobs'][0]
            assert attempt['model']=='retry-detector' and attempt['progress'] is None and attempt['started'] is None
            assert not attempt['inference']
            enabled=True
            wait_for(completed)
            configure('analysis',auto_apply=False)
            api('/api/v1/ui/analysis/documents',{'documents':[{'name':'evening-review','text':'Private label CedarEveningDraft'}]})
            result=wait_for(completed)
            evening=next(e for e in result['entries'] if e['value']=='CedarEveningDraft')
            assert evening['categorization_state']=='succeeded' and evening['state']=='pending',evening
            assert api('/api/v1/anonymize',{'text':'CedarEveningDraft'})['text']=='CedarEveningDraft'
            # Inherited API categorization uses D even when the job requests another scenario.
            category = api('/api/v1/ui/categorization', {'settings': {'provider': 'analysis'}}, 'PUT')
            assert category['uses_analysis_api'] and category['settings']['scenario'] == 'D'
            configure('analysis',auto_apply=True)
            queued=api('/api/v1/ui/analysis/documents',{'scenario':'A','documents':[
                {'name':'api-review','text':'Private project CedarApiReview'}]})
            result=wait_for(completed)
            assert next(j for j in result['jobs'] if j['id']==queued['ids'][0])['scenario']=='D'
            api_finding=next(e for e in result['entries'] if e['value']=='CedarApiReview')
            assert api_finding['scenario_result']['verdict']=='mask' and api_finding['state']=='pending',api_finding

            # The automatic review setting adds new detector and document findings, including
            # detections from a different pipeline than the selected, score-producing API model.
            def finding(value, status='all'):
                query=urllib.parse.urlencode({'status':status,'q':value})
                rows=api('/api/v1/ui/review?'+query)['items']
                return next((row for row in rows if row['value']==value), {})

            assert not api('/api/v1/ui/analysis')['settings']['auto_review']
            api('/api/v1/ui/mask',{'text':'deploy to /srv/zorgbilling/releases','commit':True})
            assert finding('zorgbilling')['state']=='open'
            # A direct mask operation has no conversation or final agent answer.
            assert configure('analysis',auto_review=True,background=False,review_timing='as_found')['auto_review']
            stop();start()
            assert api('/api/v1/ui/analysis')['settings']['auto_review']
            api('/api/v1/ui/mask',{'text':'cd /srv/quuxledger/bin','commit':True})
            api('/api/v1/ui/mask',{'text':'deploy to /srv/fastzone.example/log','commit':True})
            fast_scan=api('/api/v1/ui/discover',{'documents':[
                {'name':'detectors.txt','text':'Цена: 250 USD'}],'remember':True})
            assert fast_scan['finding_keys'],fast_scan
            api('/api/v1/ui/analysis/documents',{'documents':[{'name':'automatic-review.txt','text':
                'Internal project CedarAutoHigh. Internal project CedarAutoReviewEdge. '
                'Internal project CedarAutoLow84. Public project CedarAutoPublic. Internal DNS zone reviewzone.example.'}]})
            for value in ['quuxledger','250 USD','CedarAutoHigh','CedarAutoReviewEdge','CedarAutoLow84','CedarAutoPublic']:
                try:
                    wait_for(lambda: finding(value).get('recommendation'))
                except AssertionError as error:
                    raise AssertionError(f'Missing automatic review for {value}: {finding(value)}') from error
                assert review_calls.count(value)==1,review_calls
            for value in ['quuxledger','250 USD','CedarAutoHigh']:
                assert finding(value,'history')['state'] in ('active','masked')
                assert not finding(value,'pending')
                assert value not in api('/api/v1/anonymize',{'text':value,'session':'automatic'})['text']
            # The rule and its history row may be visible before the recommendation is stored.
            def reviewed_domain_with_recommendation():
                row = finding('reviewzone.example', 'history')
                return row if 'recommendation' in row else None

            reviewed_domain = wait_for(reviewed_domain_with_recommendation)
            assert reviewed_domain['recommendation']['action']=='mask', reviewed_domain
            inspect_domain('reviewzone.example')
            assert not finding('reviewzone.example','pending')
            detector_domain=wait_for(lambda: finding('fastzone.example','history'))
            assert detector_domain['origin']=='detector' and detector_domain['decision']['domain']=='fastzone.example'
            inspect_domain('fastzone.example')
            for value in ['CedarAutoReviewEdge','CedarAutoLow84','CedarAutoPublic']:
                assert finding(value,'pending')['state']=='pending'
            assert finding('CedarApiReview','pending') and finding('zorgbilling','pending')
            assert 'CedarApiReview' not in review_calls and 'zorgbilling' not in review_calls
            def completed_automatic_jobs():
                jobs=[job for job in api('/api/v1/ui/jobs')['jobs'] if job.get('automatic')]
                return jobs if jobs and all(job['state'] not in ('queued','running') for job in jobs) else None

            automatic_jobs=wait_for(completed_automatic_jobs)
            assert all(job['state']=='succeeded' for job in automatic_jobs),automatic_jobs
            assert sum(job['applied'] for job in automatic_jobs)==5,automatic_jobs
            check_automatic_review_browser(base,next(job for job in automatic_jobs if job['applied']))

            api('/api/v1/ui/review/detector/'+detector_domain['id']+'/rollback',{})
            assert 'fastzone.example' not in scoped_file('team')['corp']['domains']

            # Removing and re-adding this name in the editor transfers it to the user.
            corp=scoped_file('team')['corp']
            api('/api/v1/rules/team/domains',{'domains':[d for d in corp['domains'] if d!='reviewzone.example']},'PUT')
            api('/api/v1/rules/team/domains',{'domains':corp['domains']},'PUT')
            try:
                api('/api/v1/ui/learning/'+reviewed_domain['id']+'/rollback',{})
            except urllib.error.HTTPError as error:
                assert json.load(error)['error']['message']=='rule_was_edited'
            else:
                raise AssertionError('rollback claimed a manually re-added domain')
            inspect_domain('reviewzone.example')

            configure('analysis',auto_apply=False)
            api('/api/v1/ui/analysis/documents',{'documents':[
                {'name':'advice-only.txt','text':'Internal project CedarAutoAdviceOnly. Internal DNS zone advicezone.example.'}]})
            advice=wait_for(lambda: finding('CedarAutoAdviceOnly','pending').get('recommendation'))
            assert advice['action']=='mask' and advice['confidence']>.85
            wait_for(lambda: finding('advicezone.example','pending').get('recommendation'))
            assert 'advicezone.example' not in scoped_file('team')['corp']['domains']
            api('/api/v1/ui/mask',{'text':'deploy to /srv/batchmanual.example/log','commit':True})
            batch_domain=wait_for(lambda: finding('batchmanual.example','proposals'))
            project=finding('CedarAutoAdviceOnly','proposals')
            check_manual_domain_proposals(base, finding('advicezone.example','proposals'), batch_domain, project)
            inspect_domain('advicezone.example')
            inspect_domain('batchmanual.example','personal')
            assert 'batchmanual.example' not in scoped_file('team')['corp']['domains']
            assert any(rule.get('value')=='CedarAutoAdviceOnly' for rule in scoped_file('team')['rule'])
            assert finding('batchmanual.example','history')['decision']['domain']=='batchmanual.example'
            assert finding('advicezone.example','history')['automatic'] is False
            configure('analysis',auto_review=False,background=True,auto_apply=True,threshold=.75)
            check_question_jobs(base, api, session_calls, completed, args.output)
            check_post_review(api, model_base, finding, score_calls)
            report={'passed':True,'nonblocking_request_seconds':round(elapsed,3),'model_peak_concurrency':peak,'summary':result['summary'],'checks':['SSE completion','no LLM wait','history deduplication','strict 85%','grounding','manual approval','rollback','revocation','high confidence after manual edit through both APIs','parallelism','pause','encrypted queue','restart','source deletion','automatic finding review','agent tool chain in one question job','open the original question from Jobs','optional S1 scoring after review']}
            (args.output/'result.json').write_text(json.dumps(report,ensure_ascii=False,indent=2)+'\n');print(json.dumps(report,ensure_ascii=False))
        finally:
            allow.set();classify_allowed.set();stop();log.close();fixture.shutdown();fixture.server_close()


def check_post_review(api, model_base, finding, calls):
    assert not calls
    endpoint = '/api/v1/ui/analysis'
    settings = api(endpoint)['settings']
    settings.update(background=False, auto_review=False, auto_apply=True, threshold=.85)
    for protocol in ('decisions', 'systemone'):
        settings['post_review'] = dict(url=model_base+'/score/'+protocol, model='fixture-score', protocol=protocol)
        saved = api(endpoint, {'settings':settings, 'post_review_key':'score-fixture'}, 'PUT')
        assert saved['post_review_key_saved'] and 'score-fixture' not in json.dumps(api(endpoint))
        for name, context, applied in [('zorgpublic', 'sample', True), ('zorgprivate', 'private', True),
                                       ('zorgboundary', 'edgecase', False), ('zorgerror', 'unavailable', False)]:
            value = name + protocol
            before = len(calls)
            source = {'text':context+' install /srv/'+value+'/bin', 'commit':True}
            api('/api/v1/ui/mask', source)
            row = finding(value, 'pending')
            assert row and row['origin']=='detector' and len(calls)==before, (value, row)
            submitted = api('/api/v1/ui/review/jobs', {'keys':[row['key']], 'model_source':'analysis'})
            def finished():
                job = api('/api/v1/ui/review/jobs/'+submitted['id'])
                return job if job['state'] not in ('running', 'queued') else None
            job = wait_for(finished)
            assert job['state']=='succeeded' and job['applied']==int(applied), (value,job)
            assert len(calls)==before+1 and value not in json.dumps(calls[-1]), (value, calls)
            assert calls[-1]['ai_verdict']==('KEEP' if name=='zorgpublic' else 'MASK')
            assert ('ai_reason' in calls[-1])==(name=='zorgpublic')
            assert bool(finding(value,'pending'))!=applied
            if name=='zorgpublic':
                # A contextual KEEP cannot permanently whitelist the literal.
                api('/api/v1/ui/mask', source)
                assert finding(value, 'pending')['state']=='open'
                assert len(calls)==before+1
        settings.pop('post_review')
        assert not api(endpoint, {'settings':settings}, 'PUT')['post_review_key_saved']


def check_question_jobs(base, api, session_calls, completed, output):
    import shutil
    from playwright.sync_api import expect, sync_playwright

    headers = {'X-Kaponir-Session': 'fixture-question-chain'}
    messages = [{'role': 'user', 'content': 'Review both samples.'}]
    tools = [{'type': 'function', 'function': {'name': 'read_sample', 'parameters': {'type': 'object'}}}]

    def chat():
        return api('/v1/chat/completions', {'model': 'fixture-model', 'messages': messages, 'tools': tools},
                   headers=headers)['choices'][0]['message']

    before = len(session_calls)
    messages.append(chat())
    queue = wait_for(lambda: (q if (q := api('/api/v1/ui/jobs'))['collecting'] else None))
    job = next(j for j in queue['jobs'] if j['state'] == 'collecting')
    route = '/api/v1/ui/jobs?family=learning&id=' + job['id']
    assert job['question']['requests'] == 1 and job['progress'] is None
    messages.append({'role': 'tool', 'tool_call_id': 'call_0', 'content': 'first sample material CedarQuestionSample'})
    messages.append(chat())
    first_tool_request = max(e['id'] for e in api('/api/v1/metrics')['traffic']['events'])
    assert api(route)['jobs'][0]['question']['requests'] == 2 and len(session_calls) == before

    with sync_playwright() as playwright:
        browser = playwright.chromium.launch(executable_path=shutil.which('chromium') or shutil.which('google-chrome'),
                                             headless=True, args=['--no-sandbox'])
        page = browser.new_page(locale='ru-RU', viewport={'width': 1440, 'height': 900})
        page.goto(base + '/ui/#jobs/learning/' + job['id'])
        detail = page.locator('#jobs-content')
        expect(detail.locator('.job-state')).to_have_text('Ждём ответа агента')
        expect(detail).to_contain_text('Запросов агента к API · 2')
        expect(detail.locator('progress')).to_have_count(0)
        page.screenshot(path=str(output/'question-awaiting-agent.png'))
        messages.append({'role': 'tool', 'tool_call_id': 'call_1', 'content': 'second sample material'})
        messages.append(chat())
        wait_for(completed)
        submitted = session_calls[before:]
        assert [stage for stage, _ in submitted] == ['scan','review'], submitted
        for _, packet in submitted:
            # The review table can cite a line of evidence. Check the actual
            # transcript independently of those references.
            events = re.findall(r'(?m)^\d+@\d+:(.+)$', packet)
            assert events == [
                'user|Review both samples.', 'assistant|Intermediate commentary',
                'tool_call#t1|{}', 'tool_result#t1|first sample material CedarQuestionSample',
                'assistant|Intermediate commentary', 'tool_call#t2|{}',
                'tool_result#t2|second sample material', 'assistant|Both samples reviewed.',
            ], packet
            assert all(value not in packet for value in ('Private reasoning marker', 'call_0', 'call_1'))
        finished = api(route)['jobs'][0]
        assert finished['state'] == 'succeeded' and finished['question']['requests'] == 3
        assert finished['question']['passes'] == 1 and finished['question']['release'] == 'answer'
        finding = next(e for e in api('/api/v1/ui/learning')['entries'] if e['value'] == 'CedarQuestionSample')
        assert finding['job_id'] == job['id'] and finding['event_id'] == first_tool_request != finished['event_id']
        assert finished['extracted'] == 1
        assert finding['state'] == 'pending' and finding.get('confidence') is None
        stats = finished['diagnostics']
        assert stats['attempt_count'] == 2 and stats['provider_http_status'] == 200
        assert stats['input_events'] == 8 and stats['context_events'] == 0
        assert 'CedarQuestionSample' not in json.dumps(stats)
        messages.append({'role': 'user', 'content': 'Another question in the same session.'})
        api('/v1/chat/completions', {'model':'fixture-model', 'messages':messages}, headers=headers)
        wait_for(completed)
        assert 'Review both samples.' in session_calls[before+2][1]
        assert 'Both samples reviewed.' in session_calls[before+2][1]
        assert 'CedarQuestionSample' not in session_calls[before+2][1]
        session_jobs = [j for j in api('/api/v1/ui/jobs')['jobs'] if j.get('session_id') == job['session_id']]
        assert {j['question']['number'] for j in session_jobs} == {1, 2} and len(session_jobs) == 2
        expect(detail.locator('.job-state')).to_have_text('Завершено')
        expect(detail.locator('.session-diagnostics')).to_contain_text('Обращений к модели анализа')
        expect(detail).to_contain_text('нужна оценка S1 строго выше порога')
        page.screenshot(path=str(output/'question-analyzed.png'))
        detail.get_by_role('button', name='Открыть вопрос в переписке').click()
        dialog = page.locator('#session-dialog')
        expect(dialog).to_be_visible()
        expect(dialog.locator('.conversation-requests input:checked')).to_have_value('turn-' + job['question']['turn_id'])
        expect(dialog.locator('.session-messages')).to_contain_text('Review both samples.')
        page.keyboard.press('Escape')
        api('/v1/chat/completions', {'model':'fixture-model',
            'messages':[{'role':'user','content':'RejectedFixturePayload'}]},
            headers={'X-Kaponir-Session':'rejected-fixture'})
        wait_for(completed)
        rejected = next(j for j in api('/api/v1/ui/jobs')['jobs']
                        if j['kind']=='turn' and j['state']=='failed')
        failure = api('/api/v1/ui/jobs?family=learning&id='+rejected['id'])['jobs'][0]
        assert all(text not in json.dumps(failure) for text in
                   ('RejectedFixturePayload','SensitiveProviderDetails','detection-fixture'))
        d = failure['diagnostics']
        assert d['error_stage']=='model_request' and d['error_kind']=='model_http_error'
        assert d['attempt_count']==1 and d['provider_http_status']==400
        page.goto(base + '/ui/#jobs/learning/' + rejected['id'])
        expect(detail.locator('.job-state')).to_have_text('Ошибка')
        expect(detail.locator('.session-diagnostics')).to_contain_text('Обращение к модели')
        expect(detail.locator('.session-diagnostics')).to_contain_text('400')
        page.screenshot(path=str(output/'question-failed.png'))
        page.set_viewport_size({'width':390,'height':844})
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        page.goto(base + '/ui/#analysis')
        expect(page.locator('#analysis-threshold')).to_have_value('75')
        expect(page.locator('#analysis-auto')).to_be_checked()
        note = page.locator('#analysis-session-rules')
        expect(note).to_be_visible()
        note.scroll_into_view_if_needed()
        page.screenshot(path=str(output/'question-rule-threshold.png'))
        # Persist an independent S1 key via the narrow panel. It is never
        # echoed, including after reload, and changing the recipient revokes it.
        post = page.locator('#analysis-post-review')
        post.check()
        page.locator('#analysis-post-url').fill('http://127.0.0.1:1/score')
        page.locator('#analysis-post-model').fill('fixture-score')
        page.locator('#analysis-post-key').fill('score-panel-fixture')
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        def save_post():
            page.locator('#analysis-save').click()
            page.wait_for_function("() => document.querySelector('#analysis-result').textContent.includes('Настройки сохранены')")
            return api('/api/v1/ui/analysis')
        saved = save_post()
        assert saved['post_review_key_saved'] and 'score-panel-fixture' not in json.dumps(saved)
        page.reload()
        expect(post).to_be_checked()
        expect(page.locator('#analysis-post-key')).to_have_value('')
        expect(page.locator('#analysis-post-clear')).to_be_visible()
        page.locator('#analysis-post-url').fill('http://127.0.0.1:1/changed')
        assert not save_post()['post_review_key_saved']
        post.uncheck()
        assert not save_post()['settings'].get('post_review')
        browser.close()


def check_manual_domain_proposals(base, single, batch_domain, project):
    import shutil
    from playwright.sync_api import expect, sync_playwright

    with sync_playwright() as playwright:
        browser = playwright.chromium.launch(executable_path=shutil.which('chromium') or shutil.which('google-chrome'),
                                             headless=True, args=['--no-sandbox'])
        page = browser.new_page(locale='ru-RU')
        def open_proposals(rows):
            query = urllib.parse.urlencode({'review_keys': ','.join(row['key'] for row in rows)})
            page.goto(base + '/ui/?' + query + '#review')
            return page.locator('#review-list')

        rows = open_proposals([single])
        rows.get_by_role('button', name=single['value'], exact=True).click()
        page.locator('#finding-detail').get_by_role('button', name='Добавить домен', exact=True).click()
        expect(page.locator('#review-result')).to_contain_text('Предложение принято')
        rows = open_proposals([batch_domain, project])
        for item in [batch_domain, project]:
            rows.get_by_role('row').filter(has=page.get_by_role('button', name=item['value'], exact=True)).get_by_role('checkbox').check()
        page.get_by_role('button', name='Принять предложения', exact=True).click()
        expect(page.locator('#review-confirm')).to_contain_text(batch_domain['value'])
        page.locator('#review-confirm-apply').click()
        expect(page.locator('#review-result')).to_contain_text('Применено: 2')
        browser.close()


def check_automatic_review_browser(base, job):
    import shutil
    from playwright.sync_api import expect, sync_playwright

    with sync_playwright() as playwright:
        browser = playwright.chromium.launch(
            executable_path=shutil.which('chromium') or shutil.which('google-chrome'),
            headless=True, args=['--no-sandbox'],
        )
        page = browser.new_page(locale='ru-RU')
        page.goto(base + '/ui/#jobs/review/' + job['id'])
        expect(page.locator('#jobs-content')).to_contain_text(f"Создано правил · {job['applied']}")
        page.goto(base + '/ui/#analysis')
        expect(page.locator('#analysis-auto-review')).to_be_checked()
        page.goto(base+'/ui/#review')
        page.locator('[data-review-view=history]').click()
        page.locator('#review-query').fill('reviewzone.example')
        page.locator('#review-list').get_by_role('button',name='reviewzone.example',exact=True).click()
        page.locator('#finding-detail').get_by_role('button',name='Открыть правило').click()
        expect(page.locator('#scope-domains-tab')).to_have_attribute('aria-selected','true')
        expect(page.locator('.domain-rename:visible input')).to_have_value('reviewzone.example')
        browser.close()


if __name__=='__main__':main()
