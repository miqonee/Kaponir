#!/usr/bin/env python3
"""Exercise the actual learning/review APIs against a deliberately wrong local model."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile
import threading
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from validate_console import free_port, wait_for


def run(binary):
    sha = 'ab90' * 16
    name = 'demo-bench-0-7b7cbb5b95-f5gph'
    secret = 'sk-proj-' + 'syntheticfixture12' * 2
    rate = '7,73 / 4,55 / 1 273,56 МиБ/с'
    public = {
        sha: 'SECRET', name: 'HOST', '7b7cbb5b95': 'PROJ', 'f5gph': 'CUSTOM',
        '4242': 'USER', '7,73': 'AMOUNT', '4,55': 'AMOUNT', '1 273,56': 'AMOUNT',
    }
    submitted = []
    reviewed = []
    payloads = []

    class Fixture(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
            if self.path == '/analysis':
                payload = json.loads(body['messages'][1]['content'])
                if 'items' in payload:
                    reviewed.extend(x['value'] for x in payload['items'])
                    result = {'decisions': [dict(id=x['id'], action='review', kind='CUSTOM',
                                                 scope='team', confidence=0.8, reason='ambiguous')
                                            for x in payload['items']]}
                else:
                    source = payload['source']
                    submitted.append(source)
                    payloads.append((source, payload['context']))
                    candidates = {**public, secret: 'SECRET', '1 273,56 USD': 'AMOUNT', '5151': 'USER'}
                    # For the warm-cache scenarios the mock reports the exact
                    # PID only from the identical target chunk, not any other chunk.
                    candidates.update({p: 'USER' for p in ('6161', '6262', '6363', '6464')
                                       if 'PID=' + p in source})
                    values = [{'value': v, 'kind': k, 'confidence': .98}
                              for v, k in candidates.items() if v in source]
                    if '1 273,56 USD' in source:
                        values = [x for x in values if x['value'] != '1 273,56']
                    result = {'candidates': values}
                content = json.dumps(result, ensure_ascii=False)
            else:
                assert self.path.endswith('/chat/completions'), self.path
                content = 'Done.'
            data = json.dumps({'choices': [{'finish_reason': 'stop', 'message': {
                'role': 'assistant', 'content': content}}]}).encode()
            self.send_response(200)
            self.send_header('Content-Type', 'application/json')
            self.send_header('Content-Length', str(len(data)))
            self.end_headers()
            self.wfile.write(data)

    server = ThreadingHTTPServer(('127.0.0.1', 0), Fixture)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    model = f'http://127.0.0.1:{server.server_port}'
    base = f'http://127.0.0.1:{free_port()}'
    session = {'X-Kaponir-Session': 'diagnostics-fixture'}

    def api(path, body=None, method=None, headers=None):
        req = urllib.request.Request(base + path, method=method,
                                     headers={'Content-Type': 'application/json', **(headers or {})},
                                     data=None if body is None else json.dumps(body).encode())
        with urllib.request.urlopen(req, timeout=20) as response:
            return json.load(response)

    try:
        with tempfile.TemporaryDirectory(prefix='kaponir-diagnostic-fixture-') as tmp:
            env = {k: v for k, v in os.environ.items() if not k.startswith('KAPONIR_')}
            subprocess.run([binary, '--home', tmp, 'init'], env=env, capture_output=True, check=True)
            process = subprocess.Popen([binary, '--home', tmp, 'serve', '--listen', base.split('//')[1],
                                        '--openai-upstream', model], env=env,
                                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            try:
                wait_for(lambda: api('/api/v1/ui/info'))
                api('/api/v1/connections', dict(kind='openai', name='Fixture', base_url=model,
                    api_key='fixture', pool=True, models=['fixture'], auto_models=False))
                settings = api('/api/v1/ui/analysis')['settings']
                settings.update(provider='api', url=model + '/analysis', model='fixture', enabled=True,
                                auto_apply=False, auto_review=True, background=True)
                api('/api/v1/ui/analysis', {'settings': settings, 'key': 'fixture'}, 'PUT')
                rules = api('/api/v1/rules')
                lines = f'SHA-256 checksum: {sha}; password={secret}\npod/{name} condition met\nPID=4242\nRESULT <bench> {rate}'
                messages = []

                def turn(source, number):
                    messages.append({'role': 'user', 'content': source})
                    reply = api('/v1/chat/completions', {'model': 'fixture', 'messages': messages}, headers=session)
                    messages.append(reply['choices'][0]['message'])
                    def done():
                        jobs = api('/api/v1/ui/jobs')['jobs']
                        return next((j for j in jobs if (j.get('question') or {}).get('number') == number
                                     and j['state'] == 'succeeded'), None)
                    wait_for(done, timeout=35)
                    return api('/api/v1/ui/learning')['entries']

                entries = turn(lines, 1)
                assert any(rate in text for text in submitted)
                assert {x['value'] for x in entries} == {secret}, [x['value'] for x in entries]
                assert not reviewed, reviewed
                assert api('/api/v1/rules') == rules
                masked = api('/api/v1/anonymize', {'text': 'password=' + secret, 'session': 'mask-fixture'})
                assert secret not in masked['text'] and 'ANON_' in masked['text'], masked
                for status in ['pending', 'proposals']:
                    items = api('/api/v1/ui/review?status=' + status)['items']
                    assert not ({x.get('value') for x in items} & public.keys()), items
                # Same session, different role: the same digest must remain a candidate now.
                entries = turn(f'password={sha}\ninvoice: 1 273,56 USD\nPID=4242', 2)
                assert {x['value'] for x in entries} == {secret, sha, '1 273,56 USD'}, [x['value'] for x in entries]
                assert not (set(reviewed) & (public.keys() - {sha})), reviewed
                assert api('/api/v1/rules') == rules

                def without_turn(truncated):
                    payload = [{'role': 'tool', 'tool_call_id': 'fixture-call', 'content': 'PID=4242'}]
                    if truncated:
                        # The production capture caps this whitespace-only part and discards it.
                        # The two jobs retain identical text and context but different provenance.
                        payload.append({'role': 'tool', 'tool_call_id': 'fixture-padding',
                                        'content': ' ' * (2 * 1024 * 1024)})
                    headers = {'X-Kaponir-Session': f'diagnostics-no-turn-{truncated}'}
                    before = {j['id'] for j in api('/api/v1/ui/jobs')['jobs']}
                    api('/v1/chat/completions', {'model': 'fixture', 'messages': payload}, headers=headers)
                    def complete():
                        jobs = api('/api/v1/ui/jobs')['jobs']
                        return next((r for r in jobs if r['id'] not in before
                                     and r['family'] == 'learning' and r['kind'] == 'turn'
                                     and not r.get('question') and r['state'] == 'succeeded'), None)
                    return wait_for(complete, timeout=35)

                requests_before = len(submitted)
                full = without_turn(False)
                assert full['extracted'] == 0, full
                partial = without_turn(True)
                assert partial['extracted'] == 1, partial
                assert submitted[requests_before:] == ['PID=4242', 'PID=4242']
                pending = api('/api/v1/ui/learning')['entries']
                item = next(x for x in pending if x['value'] == '4242')
                assert item['job_id'] == partial['id'] and item['state'] == 'pending', item
                assert item['reason'] == 'analysis_partial', item
                assert api('/api/v1/rules') == rules

                # A PID-looking line in a multiline credential is not a field.
                assert '5151' not in {x['value'] for x in turn('PID=5151', 3)}
                entries = turn('password="fixture-start\nPID=5151\nfixture-end"', 4)
                quoted = next(x for x in entries if x['value'] == '5151')
                assert quoted['state'] == 'pending', quoted
                assert api('/api/v1/rules') == rules
                settings = api('/api/v1/ui/analysis')['settings']
                settings['chunking'].update(strategy='paragraph', context_hint_tokens=0)
                api('/api/v1/ui/analysis', {'settings': settings}, 'PUT')

                def document(text, label):
                    queued = api('/api/v1/ui/analysis/documents',
                                 {'documents': [{'name': label, 'text': text}]})
                    assert queued['queued'] == 1, queued
                    return wait_for(lambda: next((j for j in api('/api/v1/ui/jobs')['jobs']
                                                  if j['id'] in queued['ids']
                                                  and j['state'] == 'succeeded'), None), timeout=35)

                # Keep position, byte length and model-local target context identical.
                # The distant change is invisible to the target fragment's model, but
                # not to its all-source validation. The saved fragment must not carry
                # its previous diagnostic verdict across the whole-source boundary.
                far = 'filler line without a candidate\n' * 35
                for pid, first, last, private_first, private_last in [
                    ('6161', 'caption=first!\n' + far, 'plain end..',
                     'password="open\n' + far, 'closed end"'),
                    ('6262', 'caption=first\n' + far, 'caption code=0000',
                     'caption=first\n' + far, 'account code=6262'),
                    ('6363', 'caption code=0000\n' + far, 'plain end.',
                     'account code=6363\n' + far, 'plain end.'),
                ]:
                    assert len(first) == len(private_first) and len(last) == len(private_last)
                    target = f'PID={pid}\n\n'
                    before = len(payloads)
                    clean = document(f'{first}\n{target}{last}', f'clean-{pid}.log')
                    assert clean['extracted'] == 0, clean
                    batch = payloads[before:]
                    assert (target, '') in batch and len(batch) == 3, batch
                    before = len(payloads)
                    mixed = document(f'{private_first}\n{target}{private_last}', f'mixed-{pid}.log')
                    assert mixed['extracted'] == 1, mixed
                    batch = payloads[before:]
                    assert (target, '') in batch, batch
                    finding = next(x for x in api('/api/v1/ui/learning')['entries']
                                   if x['value'] == pid)
                    assert finding['job_id'] == mixed['id'] and finding['state'] == 'pending', finding

                # Verify actual discovery-cache reuse, not API-level duplicate job IDs.
                # Distinct sessions create distinct jobs with identical full capture.
                cache_jobs = []
                calls_before = len(payloads)
                for repeat in range(2):
                    before = {j['id'] for j in api('/api/v1/ui/jobs')['jobs']}
                    api('/v1/chat/completions', {
                        'model': 'fixture', 'messages': [{'role': 'user', 'content': 'PID=6464'}],
                    }, headers={'X-Kaponir-Session': f'diagnostic-reuse-{repeat}'})
                    cache_jobs.append(wait_for(lambda: next((
                        j for j in api('/api/v1/ui/jobs')['jobs'] if j['id'] not in before
                        and j.get('question') and j['state'] == 'succeeded'), None), timeout=35))
                    assert len(payloads) == calls_before + 1
                assert len({j['id'] for j in cache_jobs}) == 2
                assert all(j['extracted'] == 0 for j in cache_jobs)
                assert api('/api/v1/rules') == rules
            finally:
                process.terminate()
                process.wait(timeout=15)
    finally:
        server.shutdown()
        server.server_close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path)
    run(parser.parse_args().binary.resolve())
    print('PASS: exact learning entries, review queue, repeated session, no-turn completeness/cache, multiline quoted credential, warmed fragment isolation/full-source reuse, hard mask and unchanged rules')
