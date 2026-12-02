import copy
from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch

from compare_local_models import ROOT
import evaluate_privacy_expansion as expansion
from privacy_abcd_reference import REFERENCE, REFERENCE_KINDS, bind, contract, frozen_kind_source, reference
from run_legacy_new_models import MODELS
from run_reference_abcd import (DEFAULT_ORDER, LEGACY_COMMIT, LEGACY_CONFIG, build_jobs,
    dependency_ready, legacy_manifest, prepare_jobs, snapshot, terminal_result, verify_runner)
from run_privacy_policy_suite import atomic_json, file_sha
from summarize_privacy_policy import digest

HISTORICAL_BUNDLE = ROOT / ('research/privacy-policy-phase2/checkpoints/2026-11-17/'
                            'producers/abcd-reference-v1.tar.gz')


def install_legacy_runner(root):
    hashes = legacy_manifest()
    with tarfile.open(HISTORICAL_BUNDLE, 'r:gz') as bundle:
        members = bundle.getmembers()
        assert len(members) == len(hashes) == 169
        assert {entry.name for entry in members} == hashes.keys()
        for entry in members:
            assert entry.isfile()
            with bundle.extractfile(entry) as handle:
                raw = handle.read()
            assert hashlib.sha256(raw).hexdigest() == hashes[entry.name]
            destination = root / entry.name
            destination.parent.mkdir(parents=True, exist_ok=True)
            destination.write_bytes(raw)
    # The archival producer records git HEAD even in offline preparation.
    subprocess.run(['git', 'init', '-q', str(root)], check=True)
    subprocess.run(['git', '-C', str(root), '-c', 'user.name=fixture',
                    '-c', 'user.email=fixture@example.invalid', '-c', 'commit.gpgsign=false',
                    'commit', '-q', '--allow-empty', '-m', 'test checkout'], check=True)
    return hashes


def call_runner(config_path, option):
    return subprocess.run([sys.executable, str(ROOT / 'scripts/run_reference_abcd.py'),
        '--config', str(config_path), option], cwd=ROOT, check=True, timeout=40,
        capture_output=True, text=True)


def scenario_config(root, work):
    return {'runner_root': str(root), 'output': str(work), 'runtime': str(work / 'unused-runtime'),
            'model_dirs': {model: str(work / 'unused-model') for model in MODELS}}


class ReferenceABCDTests(unittest.TestCase):
    def prepared(self, root, model=MODELS[0]):
        config = {'runner_root': str(ROOT), 'output': str(root), 'runtime': '/unused',
                  'model_dirs': {name: '/unused' for name in MODELS}}
        job = next(row for row in build_jobs(config) if row['model'] == model)
        with patch.object(expansion, 'execute') as inference, redirect_stdout(StringIO()):
            expansion.main(job['command'][3:] + ['--prepare-only', '--frozen-reference-kinds'])
        inference.assert_not_called()
        return json.loads((Path(job['output']) / 'plan.json').read_text())

    def test_all_eight_have_own_ABCD_and_same_old_requests_without_inference(self):
        old = reference()
        with tempfile.TemporaryDirectory() as temporary:
            config = {'runner_root': str(ROOT), 'output': temporary, 'runtime': '/unused',
                      'model_dirs': {model: '/unused' for model in MODELS}}
            jobs = build_jobs(config)
            self.assertEqual(tuple(job['model'] for job in jobs), DEFAULT_ORDER)
            self.assertEqual(jobs[-1]['model'], 'lfm2.5-2.6b')
            self.assertEqual({job['model'] for job in jobs}, set(MODELS))
            for model in MODELS:
                with self.subTest(model=model):
                    plan = self.prepared(Path(temporary), model)
                    self.assertEqual(plan['signature']['settings']['model'], model)
                    self.assertEqual(plan['variant_order'], ['A', 'B', 'C', 'D'])
                    self.assertEqual(len(plan['requests']), 20)
                    self.assertEqual(contract(plan), contract(old))
                    self.assertEqual(plan['signature']['paired_reference'], bind(plan))
                    self.assertEqual(plan['signature']['kind_source_path'], REFERENCE_KINDS)
                    self.assertEqual(plan['signature']['kind_source_sha256'],
                                     old['signature']['kind_source_sha256'])

    def test_order_can_change_without_dropping_or_duplicating_a_model(self):
        config = {'runner_root': str(ROOT), 'output': '/unused', 'runtime': '/unused',
                  'model_dirs': {model: '/unused' for model in MODELS}, 'model_order': list(reversed(MODELS))}
        self.assertEqual([row['model'] for row in build_jobs(config)], list(reversed(MODELS)))
        for order in [list(MODELS[:-1]), [MODELS[0]] * len(MODELS), [*MODELS[:-1], 'old-model']]:
            with self.subTest(order=order), self.assertRaisesRegex(ValueError, 'exactly_once'):
                build_jobs(config | {'model_order': order})

    def test_D_only_prompt_sampling_and_batch_drift_are_not_same_protocol(self):
        with tempfile.TemporaryDirectory() as temporary:
            plan = self.prepared(Path(temporary))
        for change, message in [('D', 'requires_all_ABCD'), ('prompt', 'contract_differs'),
                                ('sampling', 'setting_differs'), ('batch', 'batch_plan_differs'),
                                ('kind-source', 'input_differs:kind_source_sha256')]:
            changed = copy.deepcopy(plan)
            if change == 'D': changed['variant_order'] = ['D']
            if change == 'prompt': changed['requests'][0]['request']['messages'][0]['content'] += ' changed'
            if change == 'sampling': changed['signature']['settings']['temperature'] = 0
            if change == 'batch': changed['batches'][0] = changed['batches'][0][:-1]
            if change == 'kind-source': changed['signature']['kind_source_sha256'] = '0' * 64
            with self.subTest(change=change), self.assertRaisesRegex(ValueError, message):
                bind(changed)

    def test_frozen_source_is_required_and_verified(self):
        original = frozen_kind_source().read_bytes()
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            archived = root / REFERENCE
            archived.parent.mkdir(parents=True)
            archived.write_bytes((ROOT / REFERENCE).read_bytes())
            with self.assertRaisesRegex(ValueError, 'paired_reference_frozen_kind_source_missing'):
                frozen_kind_source(root)
            frozen = root / REFERENCE_KINDS
            frozen.write_bytes(original + b'\n')
            with self.assertRaisesRegex(ValueError, 'paired_reference_frozen_kind_source_changed'):
                frozen_kind_source(root)
            frozen.write_bytes(original)
            self.assertEqual(frozen_kind_source(root), frozen)

    def test_current_pairing_rejects_current_kind_source_drift(self):
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            job = build_jobs(scenario_config(ROOT, work))[0]
            changed = work / 'changed-kinds.rs'
            changed.write_bytes(frozen_kind_source().read_bytes() + b'\n// changed\n')
            with patch('evaluate_privacy_policy.CURRENT_KIND_SOURCE', changed), \
                    patch('experiment_inference.CURRENT_KIND_SOURCE', changed), \
                    patch.object(expansion, 'execute') as inference, redirect_stdout(StringIO()):
                with self.assertRaisesRegex(ValueError, 'paired_reference_input_differs:kind_source_sha256'):
                    expansion.main(job['command'][3:] + ['--prepare-only'])
            inference.assert_not_called()
            self.assertFalse((Path(job['output']) / 'plan.json').exists())

    def test_frozen_input_is_only_for_explicit_paired_preparation(self):
        with tempfile.TemporaryDirectory() as tmp:
            job = build_jobs(scenario_config(ROOT, Path(tmp)))[0]
            arguments = job['command'][3:] + ['--frozen-reference-kinds']
            without_pairing = [arg for arg in arguments if arg != '--paired-reference']
            with patch.object(expansion, 'execute') as inference:
                for invalid in (arguments, without_pairing + ['--prepare-only']):
                    stderr = StringIO()
                    with redirect_stderr(stderr), self.assertRaises(SystemExit):
                        expansion.main(invalid)
                    self.assertIn('frozen reference kinds require --paired-reference and --prepare-only',
                                  stderr.getvalue())
            inference.assert_not_called()

    def test_archived_runner_prepares_and_resumes_without_inference(self):
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp); runner = work / 'runner'
            hashes = install_legacy_runner(runner)
            self.assertFalse((runner / REFERENCE_KINDS).exists())
            config = scenario_config(runner, work / 'run') | {
                'source_commit': LEGACY_COMMIT, 'producer_inputs_sha256': hashes}
            cfg_path = work / 'config.json'
            # Derive recorded order and commands independently from the old code.
            original = subprocess.run([sys.executable, '-c',
                'import json, sys; sys.path.insert(0, "scripts"); '
                'from run_reference_abcd import build_jobs; '
                'print(json.dumps(build_jobs(json.load(sys.stdin))))'],
                input=json.dumps(config), cwd=runner, check=True, timeout=20,
                capture_output=True, text=True)
            historical_jobs = json.loads(original.stdout)
            order = [job['model'] for job in historical_jobs]
            self.assertEqual(order, list(MODELS))
            config.update(scheme_config=str(work / 'schemes-config.json'),
                          wait_schemes=str(work / 'schemes-state.json'),
                          wait_scheme_applications=str(work / 'scheme-applications.json'))
            atomic_json(work / 'schemes-config.json', {'fixture': 'no models'})
            config['scheme_config_sha256'] = file_sha(work / 'schemes-config.json')
            config['scheme_config_digest'] = digest({'fixture': 'no models'})
            atomic_json(work / 'schemes-state.json', {
                'status': 'measurements_finished_with_limitations',
                'config_sha256': config['scheme_config_digest'],
                'controller': {'pid': 2**30, 'identity': {'start_ticks': 0}},
                'jobs': {model: {'status': 'failed'} for model in MODELS}})
            atomic_json(work / 'scheme-applications.json', {
                'status': 'finished', 'terminal_jobs': 48})
            atomic_json(cfg_path, config)
            call_runner(cfg_path, '--prepare-only')
            destination = Path(config['output'])
            summary = json.loads((destination / 'prepared-index.json').read_text())
            self.assertEqual(summary['model_order'], order)
            self.assertEqual(summary['planned_requests'], 160)
            self.assertEqual(summary['new_inference_calls'], 0)
            for row in summary['plans']:
                plan = json.loads(Path(row['path']).read_text())
                self.assertEqual(plan['signature']['paired_reference'], bind(plan))
                self.assertNotIn('kind_source_path', plan['signature'])

            receipts = {job['id']: {**job, 'status': 'unavailable_context'} for job in historical_jobs}
            atomic_json(destination / 'status.json', {
                'status': 'measurements_finished_with_limitations',
                'config_sha256': digest(config), 'model_order': order, 'jobs': receipts})
            call_runner(cfg_path, '--resume')
            resumed = json.loads((destination / 'status.json').read_text())
            self.assertEqual(resumed['status'], 'measurements_finished_with_limitations')
            self.assertEqual(resumed['model_order'], order)
            self.assertEqual(resumed['jobs'], receipts)
            self.assertEqual(resumed['reports']['new_inference_calls_for_report'], 0)
            self.assertFalse((destination / 'runs').exists())

    def test_tampered_unknown_or_partial_legacy_inputs_fail_before_child_launch(self):
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp); runner = work / 'runner'
            hashes = install_legacy_runner(runner)
            config = scenario_config(runner, work / 'run')
            registered = config | {'source_commit': LEGACY_COMMIT, 'producer_inputs_sha256': hashes}
            partial = {k: sha for k, sha in hashes.items() if k != 'scripts/run_reference_abcd.py'}
            with patch('run_reference_abcd.subprocess.run') as launch:
                for unknown, error in [
                    (config, 'runner_manifest_required'),
                    (registered | {'source_commit': 'f' * 40}, 'legacy_manifest_not_registered'),
                    (registered | {'producer_inputs_sha256': partial}, 'legacy_manifest_not_registered'),
                    (registered | {'producer_inputs_sha256': hashes | {'extra': 'f' * 64}},
                     'legacy_manifest_not_registered'),
                ]:
                    with self.subTest(error=error), self.assertRaisesRegex(ValueError, error):
                        prepare_jobs(unknown)
                source = runner / 'scripts/run_reference_abcd.py'
                source.write_bytes(source.read_bytes() + b'\n# altered\n')
                with self.assertRaisesRegex(ValueError, 'frozen_ABCD_source_changed:scripts/run_reference_abcd.py'):
                    prepare_jobs(registered)
                source.unlink()
                with self.assertRaisesRegex(ValueError, 'frozen_ABCD_source_changed:scripts/run_reference_abcd.py'):
                    prepare_jobs(registered)
                launch.assert_not_called()

    def test_tampered_registered_checkpoint_does_not_license_legacy_mode(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            altered = root / LEGACY_CONFIG
            altered.parent.mkdir(parents=True)
            altered.write_bytes((ROOT / LEGACY_CONFIG).read_bytes() + b'!')
            with patch('run_reference_abcd.ROOT', root), \
                    self.assertRaisesRegex(ValueError, 'ABCD_legacy_archive_changed'):
                legacy_manifest()

    def test_modern_manifest_requires_archive_and_keeps_explicit_preparation_flag(self):
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            config = scenario_config(ROOT, work / 'run') | {'producer_inputs_sha256': snapshot(ROOT)}
            cfg_path = work / 'config.json'
            atomic_json(cfg_path, config)
            call_runner(cfg_path, '--prepare-only')
            summary = json.loads((work / 'run' / 'prepared-index.json').read_text())
            self.assertEqual(summary['new_inference_calls'], 0)
            for row in summary['plans']:
                plan = json.loads(Path(row['path']).read_text())
                self.assertEqual(plan['signature']['kind_source_path'], REFERENCE_KINDS)
                self.assertEqual(plan['signature']['paired_reference'], bind(plan))
            with self.assertRaisesRegex(ValueError, 'paired_reference_frozen_kind_source_missing'):
                verify_runner(config | {'runner_root': str(work / 'missing')})
            with self.assertRaisesRegex(ValueError, 'frozen_ABCD_source_changed'):
                verify_runner(config | {'producer_inputs_sha256':
                    config['producer_inputs_sha256'] | {REFERENCE_KINDS: '0' * 64}})

    def test_dependency_waits_for_all_schemes_and_all_application_jobs(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary);source, app = root/'schemes.json', root/'app.json'
            cfg = {'wait_schemes': str(source), 'wait_scheme_applications': str(app),
                   'scheme_config_digest': 'fixture', 'runtime': '/unused'}
            state = {'status': 'running', 'config_sha256': 'fixture'}
            atomic_json(source, state)
            self.assertFalse(dependency_ready(cfg))
            state.update(status='measurements_finished_with_limitations',
                jobs={name: {'status': 'completed'} for name in MODELS},
                controller={'pid': 123, 'identity': {'start_ticks': 1}})
            atomic_json(source, state);atomic_json(app, {'status': 'waiting_sources', 'terminal_jobs': 47})
            with patch('run_reference_abcd.process_identity', return_value=None), \
                    patch('run_reference_abcd.runtime_processes', return_value=[]):
                self.assertFalse(dependency_ready(cfg))
                atomic_json(app, {'status': 'applications_finished_with_source_limitations', 'terminal_jobs': 48})
                self.assertTrue(dependency_ready(cfg))

    def test_zero_call_incompatibility_requires_durable_cleanup(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            atomic_json(root/'native-budget-observations.json',
                {'error': 'paired_reference_batch_plan_differs', 'measurement_request_slots_recorded': 0})
            job = {'output': str(root)}
            with self.assertRaisesRegex(ValueError, 'cleanup_missing'): terminal_result(job)
            atomic_json(root/'session-1.json', {'finished_at_utc': 'fixture',
                                              'phases_seconds': {'runtime_cleanup': .1}})
            self.assertEqual(terminal_result(job)['status'], 'unavailable_context')


if __name__ == '__main__':
    unittest.main()
