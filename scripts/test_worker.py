"""Queue lifecycle, file boundary, download integrity and HTTP auth without models."""
import hashlib
import io
import errno
import json
from pathlib import Path
import tempfile
import threading
import socket
import ssl
import time
import unittest
from unittest.mock import patch
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from kaponir_worker import Worker, configuration, handler, Interrupted, grounded_candidates, text_pages, text_chunks, installation_error


class WorkerTests(unittest.TestCase):
    def setUp(self):
        self.temp=tempfile.TemporaryDirectory();self.home=Path(self.temp.name)
        self.root=self.home/'inbox';self.root.mkdir()
        self.worker=Worker(self.home,configuration(self.home),'unused-binary')
    def tearDown(self):
        self.worker.stop.set();self.worker.stop_runtime()
        if self.worker.verification_thread:
            self.worker.verification_thread.join(timeout=5)
        self.temp.cleanup()

    def settled_model(self, worker=None, model_id='qwen3-0.6b'):
        worker = worker or self.worker
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            model = worker.status()['models'][model_id]
            if model['state'] != 'checking': return model
            time.sleep(.01)
        self.fail('model verification did not finish')

    def test_calibration_respects_effective_cpu_and_memory(self):
        worker = self.worker
        worker.enabled = True
        worker.model_checks['q4'] = {'state': 'ready'}
        worker.hardware = {'host_logical_cpus': 24, 'effective_cgroup_cpu_quota_cores': 2}
        samples = []
        def evaluate(request, calibration=False):
            self.assertTrue(calibration)
            samples.append(request['parallelism'])
            time.sleep(.01)
            return {'ok': True}
        def wait_for_result():
            deadline = time.monotonic() + 5
            while worker.calibrating and time.monotonic() < deadline:
                time.sleep(.01)
            self.assertFalse(worker.calibrating)
            return worker.calibration
        with patch.object(worker, 'evaluate', side_effect=evaluate), patch.object(worker, 'resources') as resources:
            resources.return_value = {'available_bytes': 8 * 1024**3, 'model_rss_bytes': 0}
            worker.start_calibration({'model':'q4'})
            result = wait_for_result()
            self.assertEqual([t['slots'] for t in result['trials']], [1,2])
            self.assertIn(result['recommended_slots'], (1,2))
            self.assertEqual(set(samples), {1,2})
            samples.clear()
            resources.return_value = {'available_bytes': 32 * 1024**2, 'model_rss_bytes': 0}
            worker.start_calibration({'model':'q4'})
            self.assertEqual(wait_for_result()['state'], 'insufficient_resources')
            self.assertEqual(samples, [])
            resources.return_value = {'available_bytes': None, 'model_rss_bytes': None}
            worker.hardware = {}
            worker.start_calibration({'model':'q4'})
            self.assertEqual(wait_for_result()['recommended_slots'], 1)

    def test_measurements_belong_to_the_call_occupying_the_slot(self):
        worker = self.worker
        worker.ocr_base = 'http://localhost'
        worker.evaluation_slots = {'a': {'slot': 1, 'tag': 'first', 'sent': True},
                                   'b': {'slot': 0, 'tag': 'second', 'sent': True},
                                   'c': {'slot': 2, 'tag': 'third', 'sent': False}}
        samples = [{'id': 0, 'is_processing': True, 'next_token': {'n_decoded': 19}, 'timings': {'predicted_per_second': 8.5}},
                   {'id': 1, 'is_processing': True, 'next_token': {'n_decoded': 3}, 'prompt': 'private text'}]
        with patch('kaponir_worker.http_json', return_value=samples), patch('kaponir_worker.time.monotonic', side_effect=[100.,102.]):
            initial = worker.model_measurements()
            self.assertEqual(initial['first'], {'phase':'generating', 'completion_tokens':3})
            self.assertEqual(initial['second']['tokens_per_second'], 8.5)
            self.assertEqual(initial['third'], {'phase':'preparing'})
            samples[1]['next_token']['n_decoded'] = 13
            self.assertEqual(worker.model_measurements()['first']['tokens_per_second'], 5)
        with patch('kaponir_worker.http_json', side_effect=OSError):
            self.assertEqual(worker.model_measurements()['first'], {'phase':'waiting'})

    def test_workspace_history_ignores_inference_jobs_before_paginating(self):
        with self.worker.connection() as db:
            for i in range(205):
                row={'id':str(i),'kind':'scan' if i==0 else 'evaluate','state':'succeeded','source':'contract.txt','files':['private excerpt']}
                db.execute('INSERT INTO jobs (id,created,updated,body) VALUES (?,?,?,?)',(str(i),i,i,json.dumps(row)))
        jobs=self.worker.workspace_jobs()
        self.assertEqual([j['id'] for j in jobs],['0'])
        self.assertNotIn('files',jobs[0])
        self.worker.update('0',state='running',current='folder/report.pdf #2')
        self.assertEqual(self.worker.workspace_jobs()[0]['current_file'],'folder/report.pdf #2')
        self.worker.update('0',kind='download',state='failed',errors=[{'code':'disk_full','message':'private details'}])
        failed=self.worker.workspace_jobs()[0]
        self.assertEqual(failed['error_code'],'disk_full')
        self.assertNotIn('current_file',failed)
        self.assertNotIn('private',json.dumps(failed))

    def test_offline_verification_while_disabled_detects_same_size_corruption_and_restart(self):
        data = b'fixture-model'
        digest = hashlib.sha256(data).hexdigest()
        item = ('fixture.gguf', len(data), digest, 'https://example.test/model')
        self.worker.activate(False)
        with patch.dict('kaponir_worker.FILES', {'q4': item}), patch('kaponir_worker.urllib.request.urlopen', side_effect=AssertionError('offline')):
            self.assertEqual(self.settled_model()['state'], 'missing')
            path = self.worker.models / item[0]
            path.write_bytes(data)
            self.assertTrue(self.settled_model()['downloaded'])
            self.assertFalse(self.worker.enabled)
            with patch('kaponir_worker.hashlib.file_digest', side_effect=AssertionError('cached')):
                self.assertTrue(self.worker.status()['models']['q4']['downloaded'])
            path.write_bytes(b'x' * len(data))
            invalid = self.settled_model()
            self.assertEqual(invalid['state'], 'invalid')
            self.assertEqual(invalid['error'], 'checksum_mismatch')
            self.assertFalse(invalid['downloaded'])
            path.write_bytes(data[:-1])
            self.assertEqual(self.settled_model()['error'], 'size_mismatch')
            path.write_bytes(data)
            self.worker.verify_models('qwen3-0.6b')
            self.assertTrue(self.settled_model()['downloaded'])
            recovered = Worker(self.home, configuration(self.home), 'unused')
            self.assertTrue(self.settled_model(recovered)['downloaded'])
            self.assertFalse(recovered.enabled)
            status = self.worker.status()
            self.assertEqual(status['models']['q4'], status['models']['qwen3-0.6b'])
            self.assertEqual(status['models']['q4']['path'], str(path))
            self.assertEqual(status['models']['q4']['sha256'], digest)
            self.assertEqual(status['runtime']['path'], str(self.worker.runtime))
            self.assertTrue(status['model_verification'])

    def test_download_deduplicates_canonical_model_including_paused_jobs(self):
        first = self.worker.submit('download', model='q4')
        duplicate = self.worker.submit('download', model='qwen3-0.6b')
        self.assertEqual(first['id'], duplicate['id'])
        self.worker.action(first['id'], 'pause')
        self.assertEqual(self.worker.submit('download', model='q4')['id'], first['id'])
        self.worker.action(first['id'], 'cancel')
        self.assertNotEqual(self.worker.submit('download', model='q4')['id'], first['id'])

    def test_independent_requests_do_not_accumulate_server_prompt_states(self):
        self.worker.runtime.parent.mkdir(parents=True,exist_ok=True)
        self.worker.runtime.write_text('fixture');self.worker.runtime.chmod(0o755)
        job=self.worker.submit('evaluate',model='q4')
        with patch.object(self.worker,'status',return_value={'models':{'q4':{'downloaded':True}}}), \
             patch('kaponir_worker.subprocess.Popen') as launch, \
             patch('kaponir_worker.http_json',return_value={}), \
             patch.object(self.worker,'detect_json_schema'):
            launch.return_value.poll.return_value=None
            self.worker.start_runtime(job['id'],'q4')
            command=launch.call_args.args[0]
            self.assertEqual(command[command.index('--cache-ram')+1],'0')
            self.assertIn('--no-cache-idle-slots',command)
            self.worker.stop_runtime()

    def test_runtime_reasoning_mode_is_explicit_and_part_of_reuse_identity(self):
        self.worker.runtime.parent.mkdir(parents=True,exist_ok=True)
        self.worker.runtime.write_text('fixture');self.worker.runtime.chmod(0o755)
        job=self.worker.submit('evaluate',model='q4')
        with patch.object(self.worker,'status',return_value={'models':{'q4':{'downloaded':True}}}), \
             patch('kaponir_worker.subprocess.Popen') as launch, \
             patch('kaponir_worker.http_json',return_value={}), \
             patch.object(self.worker,'detect_json_schema'):
            launch.return_value.poll.return_value=None
            self.worker.start_runtime(job['id'],'q4')
            self.worker.start_runtime(job['id'],'q4')
            self.assertEqual(launch.call_count,1)
            self.worker.start_runtime(job['id'],'q4',reasoning='auto',reasoning_format='deepseek')
            self.assertEqual(launch.call_count,2)
            command=launch.call_args.args[0]
            self.assertEqual(command[command.index('--reasoning')+1],'auto')
            self.assertEqual(command[command.index('--reasoning-format')+1],'deepseek')
            self.worker.start_runtime(job['id'],'q4',reasoning='auto',reasoning_format='deepseek',reasoning_budget=128)
            self.assertEqual(launch.call_count,3)
            command=launch.call_args.args[0]
            self.assertEqual(command[command.index('--reasoning-budget')+1],'128')
            self.worker.stop_runtime()

    def test_token_planning_uses_the_requested_thinking_template(self):
        self.worker.ocr_base='http://fixture'
        with patch('kaponir_worker.http_json',return_value={'prompt':'formatted'} ) as request, \
             patch.object(self.worker,'count_text_tokens',return_value=17):
            self.assertEqual(self.worker.prompt_token_count('instruction',{'source':'text'}, {'enable_thinking':True}),17)
            self.assertEqual(request.call_args.args[1]['chat_template_kwargs'],{'enable_thinking':True})

    def test_unreadable_files_do_not_break_status_and_removed_files_become_missing(self):
        path = self.worker.models / 'fixture.gguf'
        path.write_bytes(b'fixture')
        item = ('fixture.gguf', 7, hashlib.sha256(b'fixture').hexdigest(), 'https://example.test/model')
        with patch.dict('kaponir_worker.FILES', {'q4': item}):
            with patch.object(self.worker, 'file_signature', side_effect=PermissionError(errno.EACCES, 'private path')):
                model = self.worker.status()['models']['q4']
                self.assertEqual(model['state'], 'unreadable')
                self.assertFalse(model['downloaded'])
            path.unlink()
            self.assertEqual(self.worker.status()['models']['q4']['state'], 'missing')
        with patch.object(Path, 'is_file', side_effect=PermissionError(errno.EACCES, 'private path')):
            status = self.worker.status()
            self.assertEqual(status['runtime']['state'], 'unreadable')
            self.assertFalse(status['runtime_ready'])

    def test_runtime_failure_retains_verified_weights_without_network(self):
        data = b'fixture-model'
        item = ('fixture.gguf', len(data), hashlib.sha256(data).hexdigest(), 'https://example.test/model')
        (self.worker.models / item[0]).write_bytes(data)
        self.worker.cfg['runtime'] = '/missing/llama-server'
        model_id = self.worker.cfg['model']
        with patch.dict('kaponir_worker.FILES', {model_id: item}), patch('kaponir_worker.urllib.request.urlopen', side_effect=AssertionError('offline')):
            job = self.worker.submit('download')
            self.worker.process_one(job['id'])
            result = self.worker.get(job['id'])
            self.assertEqual(result['state'], 'failed')
            self.assertEqual(result['errors'][0]['code'], 'runtime_missing')
            self.assertEqual(result['errors'][0]['stage'], 'runtime_install')
            self.assertTrue(self.settled_model(model_id=model_id)['downloaded'])
            self.assertFalse(self.worker.status()['runtime_ready'])
            self.worker.runtime.parent.mkdir(parents=True, exist_ok=True)
            self.worker.runtime.write_text('fixture')
            self.assertFalse(self.worker.status()['runtime_ready'])
            self.worker.runtime.chmod(0o755)
            retry = self.worker.submit('download')
            self.worker.process_one(retry['id'])
            self.assertEqual(self.worker.get(retry['id'])['state'], 'succeeded')

    def test_installation_errors_are_actionable_without_arbitrary_exception_text(self):
        cases = [
            (urllib.error.URLError(socket.gaierror(-2, 'RAW_SECRET')), 'dns_error'),
            (urllib.error.URLError(ssl.SSLError('RAW_SECRET')), 'tls_error'),
            (urllib.error.URLError(TimeoutError('RAW_SECRET')), 'download_timeout'),
            (urllib.error.URLError('proxy RAW_SECRET'), 'proxy_error'),
            (urllib.error.URLError('RAW_SECRET'), 'connection_failed'),
            (urllib.error.HTTPError('https://RAW_SECRET', 404, 'RAW_SECRET', {}, None), 'http_error'),
            (urllib.error.HTTPError('https://RAW_SECRET', 407, 'RAW_SECRET', {}, None), 'proxy_error'),
            (OSError(errno.ENOSPC, 'RAW_SECRET'), 'disk_full'),
            (PermissionError(errno.EACCES, 'RAW_SECRET'), 'permission_denied'),
            (RuntimeError('RAW_SECRET'), 'installation_failed'),
        ]
        for exception, code in cases:
            with self.subTest(code=code):
                result = installation_error(exception, 'model_download', 'huggingface.co')
                self.assertEqual(result['code'], code)
                self.assertNotIn('RAW_SECRET', json.dumps(result))
        job = self.worker.submit('download')
        with patch('kaponir_worker.urllib.request.urlopen', side_effect=urllib.error.URLError('RAW_SECRET')):
            self.worker.process_one(job['id'])
        error = self.worker.get(job['id'])['errors'][0]
        self.assertEqual(error['code'], 'connection_failed')
        self.assertEqual(error['stage'], 'model_download')
        self.assertEqual(error['host'], 'huggingface.co')
        self.assertNotIn('RAW_SECRET', json.dumps(error))
    def test_activation_persists_without_downloading_or_losing_jobs(self):
        (self.root/'a.txt').write_text('project: Amber Pine')
        job = self.worker.submit('scan')
        self.worker.activate(False)
        self.assertFalse(self.worker.status()['enabled'])
        with self.assertRaises(Interrupted): self.worker.check(job['id'])
        recovered = Worker(self.home, configuration(self.home), 'unused-binary')
        self.assertFalse(recovered.enabled)
        self.assertEqual(recovered.get(job['id'])['state'], 'queued')
        self.assertFalse(any(m['downloaded'] for m in recovered.status()['models'].values()))
        recovered.activate(True)
        self.assertTrue(Worker(self.home, configuration(self.home), 'unused-binary').enabled)

    def test_disable_checkpoints_active_job_and_resumes_only_activation_pause(self):
        job = self.worker.submit('scan')
        manual = self.worker.submit('scan')
        self.worker.action(manual['id'], 'pause')
        self.worker.active = job['id']
        self.worker.update(job['id'], state='running')
        self.worker.activate(False)
        self.assertEqual(self.worker.get(job['id'])['control'], 'paused')
        self.worker.update(job['id'], state='paused')
        self.worker.active = None
        self.worker.activate(True)
        self.assertEqual(self.worker.get(job['id'])['state'], 'queued')
        self.assertEqual(self.worker.get(manual['id'])['state'], 'paused')

    def test_session_scan_uses_model_pipeline_and_requires_proxy(self):
        job = self.worker.submit('scan', '@sessions', mode='qwen')
        with self.assertRaises(ValueError): self.worker.process_sessions(job)
        self.worker.cfg['api_url'] = 'http://127.0.0.1:1'
        with patch('kaponir_worker.http_json', return_value={'documents':[{'name':'session-a','text':'project: Amber Pine'}]}) as request:
            with patch.object(self.worker, 'import_text') as process:
                self.worker.process_sessions(job)
                process.assert_called_once_with(job['id'], 'session-a', 'project: Amber Pine', False)
            self.assertTrue(request.call_args.args[0].endswith('/api/v1/ui/sessions/export'))
        self.assertEqual(self.worker.get(job['id'])['state'], 'succeeded')

    def test_probe_uses_loaded_tokenizer_and_propagates_failure(self):
        self.worker.ocr_base = 'http://fixture'
        body = {'operation':'probe','model':'q4','prompt':'ready','schema':{},'input':{},'timeout_seconds':60}
        with patch.object(self.worker, 'start_runtime') as runtime, patch('kaponir_worker.http_json') as request:
            request.return_value = {'tokens':[1,2]}
            self.assertEqual(self.worker.evaluate(body), {'ready':True})
            self.assertIn('deadline', runtime.call_args.kwargs)
            self.assertEqual(request.call_args.args[0], 'http://fixture/tokenize')
            request.return_value = {'tokens':[]}
            with self.assertRaisesRegex(ValueError, 'local_probe_failed'):
                self.worker.evaluate(body)
            self.assertFalse(self.worker.evaluations)

    def test_configured_job_preserves_revision_without_forwarding_legacy_scenario(self):
        self.worker.cfg['api_url'] = 'http://fixture'
        job = self.worker.submit('scan', source='.', mode='configured', scenario='C', revision=12)
        with patch('kaponir_worker.http_json') as request:
            self.worker.import_text(job['id'], 'sample.txt', 'Document', False)
            self.assertNotIn('scenario', job)
            self.assertNotIn('scenario', request.call_args.args[1])
            self.assertEqual(request.call_args.args[1]['revision'], 12)
        with self.assertRaisesRegex(ValueError, 'invalid_analysis_scenario'):
            self.worker.submit('scan', source='@sessions', mode='local', scenario='D')

    def test_session_batch_transmits_only_revision_and_never_falls_back_to_export(self):
        self.worker.cfg['api_url'] = 'http://fixture'
        job = self.worker.submit('scan', '@sessions', mode='configured', scenario='C', revision=12)
        with patch('kaponir_worker.http_json', return_value={'sessions':2,'partial':True}) as request:
            self.worker.process_sessions(job)
            self.assertEqual(request.call_count, 1)
            self.assertEqual(request.call_args.args[:2], ('http://fixture/api/v1/ui/analysis/sessions', {'revision':12}))
            saved = self.worker.get(job['id'])
            self.assertEqual((saved['completed'], saved['total'], saved['partial']), (2, 2, True))
        job = self.worker.submit('scan', '@sessions', mode='configured', revision=13)
        with patch('kaponir_worker.http_json', side_effect=ValueError('configuration_changed')) as request:
            with self.assertRaisesRegex(ValueError, 'configuration_changed'):
                self.worker.process_sessions(job)
            self.assertEqual(request.call_count, 1)

    def test_parallel_evaluations_are_bounded_and_support_ten_slots(self):
        import time
        active = 0
        peak = 0
        lock = threading.Lock()
        def response(*args, **kwargs):
            nonlocal active, peak
            with lock:
                active += 1
                peak = max(peak, active)
            time.sleep(.05)
            with lock: active -= 1
            return {'choices':[{'finish_reason':'stop','message':{'content':'{"candidates":[],"credentials":[]}'}}]}
        self.worker.ocr_base='http://fixture'
        results=[]
        body={'model':'qwen3-0.6b','parallelism':3,'prompt':'fixture','schema':{},'input':{}}
        with patch.object(self.worker,'start_runtime') as runtime, patch.object(self.worker,'prompt_token_count',return_value=10), patch('kaponir_worker.http_json',side_effect=response):
            threads=[threading.Thread(target=lambda:results.append(self.worker.evaluate(body))) for _ in range(7)]
            for thread in threads:thread.start()
            for thread in threads:thread.join(timeout=5)
            self.assertEqual(len(results),7)
            self.assertGreater(peak,1)
            self.assertLessEqual(peak,3)
            self.worker.evaluate({**body,'parallelism':10})
            self.assertEqual(runtime.call_args.args[2],10)
        self.assertFalse(self.worker.evaluations)
        for invalid in [0,11,True]:
            with self.assertRaises(ValueError): self.worker.evaluate({**body,'parallelism':invalid})

    def test_configured_document_analysis_uses_background_queue(self):
        self.worker.cfg['api_url']='http://fixture'
        job=self.worker.submit('scan',mode='configured')
        with patch('kaponir_worker.http_json',return_value={'queued':1}) as request:
            self.worker.import_text(job['id'],'fixture.txt','private text',False)
            self.assertTrue(request.call_args.args[0].endswith('/api/v1/ui/analysis/documents'))
        memory=self.worker.resources()
        if memory['worker_rss_bytes'] is not None: self.assertGreater(memory['worker_rss_bytes'],0)

    def test_evaluation_errors_are_safe_and_release_runtime_slots(self):
        self.worker.ocr_base = 'http://fixture'
        body = {'model':'qwen3-0.6b','prompt':'fixture','schema':{},'input':{}}
        cases = [
            (urllib.error.HTTPError('http://RAW_SECRET',400,'RAW_SECRET',{},None), 'model_context_or_schema_error'),
            (urllib.error.HTTPError('http://RAW_SECRET',503,'RAW_SECRET',{},None), 'model_runtime_http_error'),
            (TimeoutError('RAW_SECRET'), 'model_timeout'),
        ]
        with patch.object(self.worker, 'start_runtime'), patch.object(self.worker,'prompt_token_count',return_value=10):
            for failure, code in cases:
                with self.subTest(code=code), patch('kaponir_worker.http_json', side_effect=failure):
                    with self.assertRaisesRegex(ValueError, '^'+code+'$'):
                        self.worker.evaluate(body)
                    self.assertFalse(self.worker.evaluations)
                    self.assertEqual(self.worker.jobs()[0]['state'], 'failed')

    def test_schema_capability_probe_detects_sampler_failure_without_document_data(self):
        self.worker.ocr_base='http://fixture'
        error=urllib.error.HTTPError('http://fixture',400,'Bad request',{},io.BytesIO(json.dumps({'error':{'message':'Failed to initialize samplers: std::exception'}}).encode()))
        with patch('kaponir_worker.http_json',side_effect=error) as request:
            self.worker.detect_json_schema()
        self.assertFalse(self.worker.process_supports_json_schema)
        probe=request.call_args.args[1]
        self.assertEqual(probe['max_tokens'],1)
        self.assertNotIn('input',probe)
        self.worker.stop_runtime()
        self.assertIsNone(self.worker.process_supports_json_schema)

    def test_schema_probe_does_not_hide_unrelated_http_errors(self):
        self.worker.ocr_base='http://fixture'
        for code,message in [(400,'Other invalid argument'),(401,'Unauthorized'),(500,'Internal failure')]:
            error=urllib.error.HTTPError('http://fixture',code,'fixture',{},io.BytesIO(json.dumps({'error':{'message':message}}).encode()))
            with patch('kaponir_worker.http_json',side_effect=error):
                with self.assertRaises(urllib.error.HTTPError):self.worker.detect_json_schema()

    def test_session_preserves_lines_and_counts_the_exact_messages(self):
        self.worker.ocr_base='http://fixture'
        text='1@1:user|Контакт\n2@2:tool_result#t1|value'
        body={'operation':'session','prompt':'Session prompt','input':{'source':text},'schema':{'type':'object'}}
        reply={'choices':[{'finish_reason':'stop','message':{'content':'{}'}}]}
        with patch.object(self.worker,'start_runtime'),patch.object(self.worker,'message_token_count',return_value=10) as count,patch('kaponir_worker.http_json',return_value=reply) as request:
            self.assertEqual(self.worker.evaluate(body),{})
            messages=request.call_args.args[1]['messages']
            self.assertEqual(messages,[{'role':'system','content':'Session prompt'},{'role':'user','content':text}])
            self.assertEqual(count.call_args.args[0],messages)

    def test_prompt_schema_mode_includes_contract_in_token_budget_and_omits_grammar(self):
        self.worker.ocr_base='http://fixture'
        self.worker.process_supports_json_schema=False
        body={'prompt':'Check source.','schema':{'type':'object'},'input':{'source':'fixture'},'telemetry':True}
        reply={'choices':[{'finish_reason':'stop','message':{'content':'{}'}}]}
        with patch.object(self.worker,'start_runtime'),patch.object(self.worker,'prompt_token_count',return_value=10) as count,patch('kaponir_worker.http_json',return_value=reply) as request:
            result=self.worker.evaluate(body)
            self.assertEqual(result['telemetry']['structured_output'],'json_prompt')
            self.assertIn('JSON Schema:',count.call_args.args[0])
            payload=request.call_args.args[1]
            self.assertEqual(payload['messages'][0]['content'],count.call_args.args[0])
            self.assertNotIn('response_format',payload)
        with patch.object(self.worker,'start_runtime'),patch.object(self.worker,'prompt_token_count',return_value=3201),patch('kaponir_worker.http_json') as request:
            with self.assertRaisesRegex(ValueError,'^model_context_budget_exceeded$'):self.worker.evaluate(body)
            request.assert_not_called()

    def test_explicit_json_format_is_validated_and_overrides_runtime_capability(self):
        self.worker.ocr_base='http://fixture'
        reply={'choices':[{'finish_reason':'stop','message':{'content':'{}'}}]}
        for capability,mode,has_grammar in [(True,'prompt',False),(False,'grammar',True)]:
            self.worker.process_supports_json_schema=capability
            with patch.object(self.worker,'start_runtime'),patch.object(self.worker,'prompt_token_count',return_value=10),patch('kaponir_worker.http_json',return_value=reply) as request:
                self.worker.evaluate({'prompt':'fixture','schema':{},'input':{},'inference':{'response_format':mode}})
                self.assertEqual('response_format' in request.call_args.args[1],has_grammar)
        for mode in ['unknown',None,True]:
            with self.assertRaisesRegex(ValueError,'^invalid_inference_settings$'):
                self.worker.evaluate({'inference':{'response_format':mode}})

    def test_context_preflight_reserves_output_before_generation(self):
        self.worker.ocr_base='http://fixture'
        body={'model':'qwen3-0.6b','prompt':'fixture','schema':{},'input':{},'telemetry':True}
        with patch.object(self.worker,'start_runtime'), patch.object(self.worker,'prompt_token_count',return_value=3201), patch('kaponir_worker.http_json') as request:
            with self.assertRaisesRegex(ValueError,'^model_context_budget_exceeded$') as failure:
                self.worker.evaluate(body)
            request.assert_not_called()
            self.assertEqual(failure.exception.telemetry['prompt_tokens'],3201)
            self.assertEqual(failure.exception.telemetry['max_output_tokens'],1600)
            self.assertFalse(self.worker.evaluations)

    def test_ambiguous_model_json_is_rejected_and_releases_the_slot(self):
        self.worker.ocr_base = 'http://fixture'
        for content in ['{"decisions":[{"action":"mask","action":"keep"}]}', '{"confidence":NaN}', '{"confidence":1e9999}']:
            reply = {'choices': [{'finish_reason': 'stop', 'message': {'content': content}}]}
            with patch.object(self.worker, 'start_runtime'), patch.object(self.worker, 'prompt_token_count', return_value=1), patch('kaponir_worker.http_json', return_value=reply):
                with self.assertRaisesRegex(ValueError, '^invalid_model_json$'):
                    self.worker.evaluate({'prompt': 'fixture', 'schema': {}, 'input': {}})
            self.assertFalse(self.worker.evaluations)

    def test_input_size_uses_utf8_bytes_instead_of_ascii_escape_expansion(self):
        self.worker.ocr_base='http://fixture'
        body={'prompt':'fixture','schema':{},'input':{'source':'я'*400000}}
        with patch.object(self.worker,'start_runtime'),patch.object(self.worker,'prompt_token_count',return_value=1),patch('kaponir_worker.http_json',return_value={'choices':[{'finish_reason':'stop','message':{'content':'{}'}}]}):
            self.assertEqual(self.worker.evaluate(body),{})
        with self.assertRaisesRegex(ValueError,'^evaluation_input_too_large$'):
            self.worker.evaluate({**body,'input':{'source':'я'*1100000}})

    def test_truncation_retains_numeric_usage_and_finish_reason(self):
        self.worker.ocr_base='http://fixture'
        reply={'choices':[{'finish_reason':'length','message':{'content':'RAW_PRIVATE_TEXT'}}],'usage':{'prompt_tokens':1200,'completion_tokens':1600,'total_tokens':2800}}
        with patch.object(self.worker,'start_runtime'),patch.object(self.worker,'prompt_token_count',return_value=1200),patch('kaponir_worker.http_json',return_value=reply):
            with self.assertRaisesRegex(ValueError,'^model_response_truncated$') as failure:
                self.worker.evaluate({'prompt':'fixture','schema':{},'input':{}})
            self.assertEqual(failure.exception.telemetry['finish_reason'],'length')
            self.assertEqual(failure.exception.telemetry['completion_tokens'],1600)
            self.assertNotIn('RAW_PRIVATE_TEXT',json.dumps(failure.exception.telemetry))

    def test_study_profile_reaches_runtime_template_sampling_and_bounded_retry(self):
        self.worker.ocr_base = 'http://fixture'
        generation = dict(temperature=1, top_p=.95, top_k=64, min_p=0, seed=42,
                          parse_reasoning=True, reasoning_budget=2048, retry_output_tokens=8192)
        settings = dict(context_tokens=16384, max_output_tokens=4096, reserve_tokens=64,
                        response_format='prompt', local_generation=generation)
        requests = []
        def reply(url, body, timeout):
            requests.append(dict(body))
            self.assertGreater(timeout, 300)
            reason = 'length' if len(requests) == 1 else 'stop'
            return {'choices':[{'finish_reason':reason, 'message':{'content':'{}'}}]}
        with patch.object(self.worker,'start_runtime') as start, patch.object(self.worker,'prompt_token_count',return_value=10000) as count, patch('kaponir_worker.http_json',side_effect=reply):
            result = self.worker.evaluate({'prompt':'fixture','schema':{},'input':{},'inference':settings,'timeout_seconds':1200})
        self.assertEqual(result,{})
        self.assertEqual(start.call_args.kwargs,dict(context_tokens=16384, reasoning='auto', reasoning_format='deepseek', reasoning_budget=2048))
        self.assertEqual(count.call_args.args[-1],{'enable_thinking':True})
        self.assertEqual([request['max_tokens'] for request in requests],[4096,6320])
        for request in requests:
            self.assertEqual({key:request[key] for key in ('temperature','top_p','top_k','min_p','seed')},
                             dict(temperature=1,top_p=.95,top_k=64,min_p=0,seed=42))
            self.assertNotIn('response_format',request)

    def test_queued_semantic_scan_uses_its_saved_profile(self):
        generation = dict(temperature=0,top_p=.95,top_k=40,min_p=0)
        job = self.worker.submit('scan',model='qwen3.5-2b',mode='qwen',timeout_seconds=300,
                                 inference={'response_format':'prompt','local_generation':generation})
        self.assertEqual(self.worker.get(job['id'])['inference']['local_generation'],generation)
        self.worker.ocr_base = 'http://fixture'
        reply = {'choices':[{'finish_reason':'stop','message':{'content':'{"candidates":[],"credentials":[]}'}}]}
        with patch.object(self.worker,'start_runtime'), patch.object(self.worker,'message_token_count',return_value=42), patch('kaponir_worker.http_json',return_value=reply) as call:
            self.worker.extract_text_candidates(job['id'],job['model'],'fixture')
        payload = call.call_args.args[1]
        self.assertEqual(payload['max_tokens'],1600)
        self.assertEqual(payload['top_k'],40)
        self.assertNotIn('response_format',payload)

    def test_gemma_document_cutoff_is_measured_before_splitting(self):
        self.worker.ocr_base = 'http://fixture'
        generation = dict(temperature=0,top_k=64,top_p=.95,min_p=0,
                          reasoning_budget=384,thinking_source_cutoff=1024)
        body = {'prompt':'fixture','schema':{},'inference':{'local_generation':generation},
                'input':{'source':'whole document','context':'other context'}}
        for tokens,expected in [(1024,True),(1025,False)]:
            with patch.object(self.worker,'start_runtime'), patch.object(self.worker,'count_text_tokens',return_value=tokens) as tokenizer, patch.object(self.worker,'prompt_token_count',return_value=60):
                plan = self.worker.evaluate({**body,'operation':'plan'})
                tokenizer.assert_called_once_with('whole document')
                self.assertEqual(plan['enable_thinking'],expected)
            resolved = {**generation,'enable_thinking':expected}
            reply = {'choices':[{'finish_reason':'stop','message':{'content':'{}'}}]}
            with patch.object(self.worker,'start_runtime'), patch.object(self.worker,'count_text_tokens',side_effect=AssertionError('must use document decision')), patch.object(self.worker,'prompt_token_count',return_value=60), patch('kaponir_worker.http_json',return_value=reply) as http:
                self.worker.evaluate({**body,'input':{'source':'short fragment'},'inference':{'local_generation':resolved}})
                self.assertEqual(http.call_args.args[1]['chat_template_kwargs']['enable_thinking'],expected)

    def test_completion_schema_uses_log_sampling_and_distinct_thread_counts(self):
        self.worker.ocr_base = 'http://fixture'
        generation = dict(temperature=0,top_p=.95,top_k=20,min_p=0,seed=42,
                          completion_schema=True,log_temperature=.2,prompt_threads=4,generation_threads=2)
        for log in [False,True]:
            with patch.object(self.worker,'start_runtime') as runtime, patch.object(self.worker,'prompt_token_count',return_value=60), patch('kaponir_worker.http_json',side_effect=[{'prompt':'rendered'},{'stop_type':'eos','content':'{}'}]) as http:
                self.worker.evaluate({'prompt':'fixture','schema':{'type':'object'},'input':{'source':'test'},
                                      'inference':{'local_generation':{**generation,'is_log':log}}})
                self.assertEqual(runtime.call_args.kwargs['prompt_threads'],4)
                self.assertEqual(runtime.call_args.kwargs['generation_threads'],2)
                url,payload = http.call_args.args
                self.assertTrue(url.endswith('/completion'))
                self.assertEqual(payload['temperature'],.2 if log else 0)
                self.assertEqual(payload['json_schema'],{'type':'object'})
                self.assertEqual(payload['prompt'],'rendered')
                self.assertEqual(payload['n_predict'],1600)

    def test_context_changes_wait_for_inflight_requests(self):
        self.worker.ocr_base='http://fixture'
        entered=threading.Event();release=threading.Event();contexts=[]
        def response(*_,**__):
            entered.set();release.wait(3)
            return {'choices':[{'finish_reason':'stop','message':{'content':'{}'}}]}
        def start(*_,**kwargs):contexts.append(kwargs['context_tokens'])
        body={'prompt':'fixture','schema':{},'input':{}}
        with patch.object(self.worker,'start_runtime',side_effect=start),patch.object(self.worker,'prompt_token_count',return_value=1),patch('kaponir_worker.http_json',side_effect=response):
            first=threading.Thread(target=self.worker.evaluate,args=(body,));first.start();self.assertTrue(entered.wait(2))
            second=threading.Thread(target=self.worker.evaluate,args=({**body,'inference':{'context_tokens':8192}},));second.start()
            time.sleep(.05);self.assertEqual(contexts,[4096])
            release.set();first.join(4);second.join(4)
            self.assertFalse(first.is_alive());self.assertFalse(second.is_alive())
            self.assertEqual(contexts,[4096,8192])

    def test_source_boundary_and_symlinks(self):
        (self.root/'a.txt').write_text('hello')
        outside=self.home/'outside.txt';outside.write_text('outside')
        has_symlink = True
        try:
            (self.root/'link.txt').symlink_to(outside)
        except OSError:
            has_symlink = False
        with self.assertRaises(ValueError):self.worker.submit('scan','../outside.txt')
        if has_symlink:
            with self.assertRaises(ValueError):self.worker.submit('scan','link.txt')
        with self.assertRaises(ValueError):self.worker.submit('scan',str(outside))
        job=self.worker.submit('scan')
        files,skipped=self.worker.scan(job['id'],'.')
        self.assertEqual([f['path'] for f in files],['a.txt'])
        if has_symlink:
            self.assertEqual(skipped,1)
    def test_pause_resume_and_restart_preserve_checkpoint(self):
        for name in ['a','b']:(self.root/(name+'.txt')).write_text(name)
        job=self.worker.submit('scan');seen=[]
        def receive(ident,name,text,use_s1):
            if text=='b' and len(seen)==1:
                self.worker.action(ident,'pause');raise Interrupted()
            seen.append(text)
        self.worker.import_text=receive;self.worker.process_one(job['id'])
        paused=self.worker.get(job['id']);self.assertEqual(paused['state'],'paused');self.assertEqual(paused['completed'],1)
        other=Worker(self.home,configuration(self.home),'unused');other.import_text=lambda *args:seen.append(args[2])
        other.action(job['id'],'resume');other.update(job['id'],state='running');other.recover()
        self.assertEqual(other.get(job['id'])['state'],'queued')
        other.process_one(job['id']);self.assertEqual(seen,['a','b']);self.assertEqual(other.get(job['id'])['state'],'succeeded')
    def test_cancel_prevents_processing(self):
        (self.root/'a.txt').write_text('a');job=self.worker.submit('scan')
        self.worker.action(job['id'],'cancel');self.worker.process_one(job['id'])
        self.assertEqual(self.worker.get(job['id'])['state'],'cancelled')
    def test_changed_file_is_reported(self):
        p=self.root/'a.txt';p.write_text('a');job=self.worker.submit('scan');files,skip=self.worker.scan(job['id'],'.')
        self.worker.update(job['id'],files=files,total=1);p.write_text('different')
        self.worker.process_one(job['id']);job=self.worker.get(job['id'])
        self.assertEqual(job['state'],'failed');self.assertIn('source changed',job['errors'][0]['message'])
    def test_download_verifies_and_replaces_corruption(self):
        data=b'fixture-model';digest=hashlib.sha256(data).hexdigest()
        class H(BaseHTTPRequestHandler):
            def log_message(self,*args):pass
            def do_GET(self):self.send_response(200);self.end_headers();self.wfile.write(data)
        server=ThreadingHTTPServer(('127.0.0.1',0),H);threading.Thread(target=server.serve_forever,daemon=True).start()
        try:
            job=self.worker.submit('download');url=f'http://127.0.0.1:{server.server_port}/model'
            path=self.worker.download_file(job['id'],'fixture.gguf',url,digest,len(data));self.assertEqual(path.read_bytes(),data)
            path.write_bytes(b'X'*len(data));self.worker.download_file(job['id'],'fixture.gguf',url,digest,len(data));self.assertEqual(path.read_bytes(),data)
            with self.assertRaises(ValueError):self.worker.download_file(job['id'],'bad.gguf',url,'0'*64,len(data))
            self.assertFalse((self.worker.models/'bad.gguf').exists());self.assertFalse((self.worker.models/'bad.gguf.part').exists())
        finally:server.shutdown();server.server_close()
    def test_http_auth_and_origin(self):
        server=ThreadingHTTPServer(('127.0.0.1',0),handler(self.worker,'fixture-token'));threading.Thread(target=server.serve_forever,daemon=True).start()
        url=f'http://127.0.0.1:{server.server_port}'
        try:
            with self.assertRaises(urllib.error.HTTPError) as err:urllib.request.urlopen(url+'/status')
            self.assertEqual(err.exception.code,401)
            req=urllib.request.Request(url+'/jobs',data=b'{"source":"."}',headers={'Content-Type':'application/json','Authorization':'Bearer fixture-token'})
            with urllib.request.urlopen(req) as r:self.assertEqual(json.load(r)['state'],'queued')
            self.worker.activate(False)
            verify = urllib.request.Request(url+'/models/verify', data=b'{"model":"qwen3-0.6b"}', headers={'Content-Type':'application/json','Authorization':'Bearer fixture-token'})
            with urllib.request.urlopen(verify) as response:
                self.assertEqual(json.load(response)['state'], 'missing')
            self.assertFalse(self.worker.enabled)
            (self.home / 'config.toml').write_text('[serve]\ndataset_enabled = false\n')
            self.worker.cfg = configuration(self.home)
            suggest = urllib.request.Request(url+'/privacy-suggest', data=b'{}', headers=req.headers)
            with self.assertRaises(urllib.error.HTTPError) as err:
                urllib.request.urlopen(suggest)
            self.assertEqual(err.exception.code, 404)
            self.worker.cfg['api_url'] = 'http://proxy.example'
            with patch('kaponir_worker.http_json', return_value={'enabled': True}) as remote:
                self.assertTrue(self.worker.dataset_enabled())
                with patch.dict('os.environ', {'KAPONIR_DATASET_ENABLED':'false'}):
                    self.assertFalse(self.worker.dataset_enabled())
                self.assertEqual(remote.call_count, 1)
            req.add_header('Origin','https://other.example')
            with self.assertRaises(urllib.error.HTTPError) as err:urllib.request.urlopen(req)
            self.assertEqual(err.exception.code,400)
        finally:server.shutdown();server.server_close()
    def test_history_pruning_keeps_unfinished_jobs_and_requires_boolean_consent(self):
        with self.assertRaises(ValueError):self.worker.submit('scan',use_s1='false')
        pending=self.worker.submit('scan')
        with self.worker.connection() as db:
            for n in range(999):
                ident='finished-'+str(n);job={**pending,'id':ident,'state':'succeeded','created':n}
                db.execute('INSERT INTO jobs VALUES (?,?,?,?)',(ident,n,n,json.dumps(job)))
        self.worker.submit('scan')
        self.assertEqual(self.worker.get(pending['id'])['state'],'queued')
        with self.worker.connection() as db:self.assertEqual(db.execute('SELECT count(*) FROM jobs').fetchone()[0],1000)

    def test_model_and_input_limits(self):
        with self.assertRaises(ValueError):self.worker.submit('download',model='arbitrary-url')
        self.worker.cfg['max_files']=1
        for name in ['a','b']:(self.root/(name+'.txt')).write_text('a')
        job=self.worker.submit('scan')
        self.worker.process_one(job['id']);self.assertEqual(self.worker.get(job['id'])['state'],'failed')


    def test_grounding_rejects_hallucinations_labels_and_preserves_credentials(self):
        text = 'Наш движок называется Лунная Слива. Фраза доступа: туман-482-ирис.'
        proposals, rejected = grounded_candidates({
            'candidates': ['Лунная Слива', 'Лунная Слива', 'Туман-482-ирис', 'Выдумка', 'Фраза доступа'],
            'credentials': ['туман-482-ирис'],
        }, text)
        self.assertEqual(rejected, 3)
        self.assertEqual({p['value'] for p in proposals}, {'Лунная Слива', 'туман-482-ирис'})
        self.assertEqual(proposals[0]['kind'], 'SECRET')
        self.assertTrue(all(p['quote'] in text and p['value'] in p['quote'] for p in proposals))
        for bad in [{}, {'candidates': [None], 'credentials': []}, {'candidates': [], 'credentials': 'key'}]:
            with self.assertRaises(ValueError): grounded_candidates(bad, text)

    def test_model_mode_roundtrip_and_old_jobs_default_local(self):
        for mode in ['local', 'xiaomi']:
            job = self.worker.submit('scan', mode=mode)
            self.assertEqual(self.worker.get(job['id'])['mode'], mode)
        for mode in ['other', None, [], 1]:
            with self.assertRaises(ValueError): self.worker.submit('scan', mode=mode)
        job = self.worker.submit('scan')
        with patch('kaponir_worker.subprocess.run') as run:
            run.return_value.returncode = 0
            run.return_value.stdout = b'{}'
            with patch.object(self.worker, 'model_candidates', side_effect=AssertionError('model not requested')):
                self.worker.import_text(job['id'], 'test', 'Aster Birch', False)

    def test_model_failure_preserves_local_import_and_reports_failure_without_raw_text(self):
        (self.root/'a.txt').write_text('project: Amber Pine')
        job = self.worker.submit('scan', mode='xiaomi')
        with patch.object(self.worker, 'model_candidates', side_effect=RuntimeError('RAW_SECRET')):
            with patch('kaponir_worker.subprocess.run') as run:
                run.return_value.returncode = 0; run.return_value.stdout = b'{}'
                self.worker.process_one(job['id'])
                self.assertEqual(run.call_count, 1)
        result = self.worker.get(job['id'])
        self.assertEqual(result['state'], 'failed')
        self.assertIn('local candidates saved', result['errors'][0]['message'])
        self.assertNotIn('RAW_SECRET', json.dumps(result))

    def test_model_import_passes_evidence_to_remote_discover_and_s1(self):
        job = self.worker.submit('scan', mode='xiaomi', use_s1=True)
        self.worker.cfg['api_url'] = 'http://localhost:1234'
        proposals = [{'value': 'Amber Pine', 'kind': 'CUSTOM', 'quote': 'Internal Amber Pine'}]
        with patch.object(self.worker, 'model_candidates', return_value=proposals):
            with patch('kaponir_worker.http_json', return_value={'s1_status':'scored'}) as request:
                self.worker.import_text(job['id'], 'doc', 'Internal Amber Pine', True)
        body = request.call_args.args[1]
        self.assertTrue(body['remember']); self.assertTrue(body['use_s1'])
        self.assertEqual(body['documents'][0]['model_candidates'], proposals)
        self.assertNotIn('Amber Pine', json.dumps(self.worker.get(job['id'])))

    def test_pause_during_model_analysis_does_not_import_incomplete_result(self):
        job = self.worker.submit('scan', mode='xiaomi')
        with patch.object(self.worker, 'model_candidates', side_effect=Interrupted()):
            with patch('kaponir_worker.subprocess.run') as run:
                with self.assertRaises(Interrupted): self.worker.import_text(job['id'], 'doc', 'Amber Pine', False)
                run.assert_not_called()

    def test_rendering_keeps_original_slices_and_enforces_page_limit(self):
        try:
            import PIL
        except ImportError:
            self.skipTest('Pillow required for document rendering')
        text = '\n'.join(f'Строка {n}: внутреннее название Лунная Слива {n}.' for n in range(120))
        pages = list(text_pages(text, 20))
        self.assertGreater(len(pages), 1)
        self.assertTrue(all(source in text and image.size == (1024,1024) for source,image in pages))
        self.assertTrue(text.startswith(pages[0][0])); self.assertTrue(text.endswith(pages[-1][0]))
        covered = [False] * len(text)
        cursor = 0
        for source, _ in pages:
            start = text.find(source, cursor)
            self.assertGreaterEqual(start, 0)
            covered[start:start+len(source)] = [True]*len(source)
            cursor = start+1
        self.assertTrue(all(covered))
        with self.assertRaises(ValueError): list(text_pages(text, 1))
        with self.assertRaises(ValueError): list(text_pages('hello', 1, edge=256))

    def test_text_chunks_and_qwen_aliases_and_sessions(self):
        text = '\n'.join(f'Строка {n}: внутренний проект Омега-Квант {n}.' for n in range(120))
        chunks = list(text_chunks(text, 20, chunk_chars=600))
        self.assertGreater(len(chunks), 1)
        self.assertTrue(all(c in text for c in chunks))
        j_qwen = self.worker.submit('scan', mode='qwen', model='qwen3-0.6b')
        self.assertEqual(j_qwen['mode'], 'qwen')
        self.assertEqual(j_qwen['model'], 'q4')
        j_sess = self.worker.submit('scan', source='@sessions', mode='local', use_s1=True)
        self.worker.cfg['api_url'] = 'http://localhost:1234'
        with patch('kaponir_worker.http_json', return_value={'documents_analyzed': 2}) as req:
            self.worker.process_one(j_sess['id'])
            self.assertEqual(req.call_count, 1)
            self.assertIn('/api/v1/ui/sessions/export', req.call_args.args[0])
        self.assertEqual(self.worker.get(j_sess['id'])['state'], 'succeeded')

if __name__=='__main__':unittest.main()
