"""Synthetic state machine plus real filesystem/SQLite backup tests. No Docker used here."""
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from unittest import mock
from community_compose_update_test import Fixture, update

def sha(b): return hashlib.sha256(b).hexdigest()
class Engine(Fixture):
    def __init__(self, tmp):
        super().__init__(worker=False)
        self.tmp=tmp
        self.config['services']['kaponir'].update(entrypoint=None,command=None)
        self.old=self.config['services']['kaponir']['image']
        self.allow_layout=True;self.proof=None;self.intruder=False
        self.new=self.target['kaponir']
        self.desc=tmp/'compose.yaml'
        self.env_file=tmp/'.env'
        self.enroll=tmp/'install.json'
        self.desc.write_text(f'services:\n  kaponir:\n    image: "{self.old}" # keep\n')
        self.env_file.write_bytes(b'');self.env_file.chmod(0o600)
        self.e.update(directory=str(tmp),compose_file=str(self.desc),schema=1,
                      compose_sha256=sha(self.desc.read_bytes()),env_file=str(self.env_file),env_sha256=sha(b''))
        self.enroll.write_text(json.dumps(self.e));self.enroll.chmod(0o600)
        row=next(iter(self.live.values()))
        row['Image']='sha256:'+sha(self.old.encode())
        row['Config'].update(Entrypoint=['kaponir-entrypoint'],Cmd=['serve','--listen','0.0.0.0:8787'],Env=['KAPONIR_HOME=/data'])
        self.helper=None;self.wait_timeout=False;self.identity_changed=False;self.helper_id='c'*64
        lab=row['Config']['Labels']
        lab['com.docker.compose.project.config_files']=str(self.desc)
        lab['com.docker.compose.project.working_dir']=str(tmp)
        lab[update.CONFIG_HASH]=self.service_hash(self.config['services']['kaponir'])
        self.compose_base=['compose'];self.backups={};self.up_calls=0
        self.fail_new=False;self.fail_all=False;self.fail_old_before_changes=False;self.fail_copy=False;self.epoch=1
        self.same_name_helper=False;self.reg_drift_during_up=False;self.used_plans=[]
    def live_ref(self):
        return next(iter(self.live.values()))['Config']['Image']
    def ref(self):
        return self.new if self.new.encode() in self.desc.read_bytes() else self.old
    def compose(self,*args,**kw):
        self.config['services']['kaponir']['image']=self.ref()
        return super().compose(*args,**kw)
    def frozen(self,payload,*args,**kw):
        if args[0]!='up':return super().frozen(payload,*args,**kw)
        assert args==('up','--detach','--no-build','--pull','never','--no-deps','--force-recreate','kaponir')
        self.up_calls+=1
        services=json.loads(payload)['services'];svc=services['kaponir'];self.used_plans.append(svc)
        assert all(not v['State']['Running'] for v in self.live.values())
        _,row=self.live.popitem()
        ref=svc['image'];row['Config']['Image']=ref;row['Image']='sha256:'+sha(ref.encode());row['State']['Running']=True
        row['Config']['Labels'][update.CONFIG_HASH]=self.service_hash(svc)
        row['Config']['Labels']['com.docker.compose.project.config_files']='-'
        self.live[sha(str(self.up_calls).encode())]=row
        self.volume_users=set(self.live)
        if self.reg_drift_during_up and self.up_calls==1:
            (self.env_file.parent/'operator-preserved').write_text('small synthetic marker')
            self.config['services']['kaponir']['environment']={'KAPONIR_HOME':'/changed'}
    def cli(self,*args,**kw):
        cmd=args[:2]
        if args[0]=='exec' and update.LAYOUT_PROBE in args:
            self.calls.append(args)
            if not self.allow_layout:raise update.Refusal('unsupported configured data')
            return b''
        if cmd==('image','inspect'):
            ref=args[-1]; new=ref==self.new
            labels={'org.opencontainers.image.source':update.SOURCE_URL,'org.opencontainers.image.version':'1.2.3' if new else '1.2.2',
                    'org.opencontainers.image.revision':('e' if new else 'f')*40,'io.kaponir.data-compat':str(self.epoch if new else 1)}
            return json.dumps([dict(RepoDigests=[ref],Id='sha256:'+sha(ref.encode()),Config=dict(Labels=labels))]).encode()
        if cmd==('container','inspect') and args[-1]==self.helper_id and self.helper:
            obj=dict(self.helper,Name='/different') if self.identity_changed else self.helper
            return json.dumps([obj]).encode()
        if cmd==('ps','--all') and any(x.startswith('name=') for x in args):
            return (('d'*64) if self.same_name_helper else self.helper_id).encode() if self.helper else b''
        if cmd==('container','start') and args[-1]==self.helper_id: return b''
        if cmd==('container','wait') and args[-1]==self.helper_id:
            if self.wait_timeout:raise subprocess.TimeoutExpired('docker wait',1800)
            return b'1' if self.fail_copy else b'0'
        if cmd==('ps','--all') and self.helper and 'volume=kp_data' in args:
            return ('\n'.join([*self.volume_users,self.helper_id])).encode()
        if cmd==('container','rm') and args[-1]==self.helper_id:
            self.helper=None;return b''
        if cmd==('container','stop') or cmd==('container','start'):
            self.calls.append(args)
            self.live[args[-1]]['State']['Running']=cmd[1]=='start';return b''
        if cmd==('volume','create'):
            assert len(self.live)==1 and not next(iter(self.live.values()))['State']['Running']
            nonce=args[5].split('=')[1]
            self.backups[args[-1]]=dict(Driver='local',Options=None,Labels={'io.kaponir.update-backup':nonce})
            return args[-1].encode()
        if cmd==('volume','inspect') and args[-1] in self.backups:
            return json.dumps([self.backups[args[-1]]]).encode()
        if cmd==('container','create'):
            assert '--network' in args and 'none' in args and '--read-only' in args and self.old in args
            assert 'type=volume,src=kp_data,dst=/snapshot-source,readonly,volume-nocopy' in args
            token=args[args.index('--label')+1].split('=',1)[1]
            self.helper={'Id':self.helper_id,'Name':'/'+args[args.index('--name')+1],'Config':{'Labels':{'io.kaponir.snapshot':token}}}
            return self.helper_id.encode()
        if args[0]=='exec' and update.HEALTH in args:
            if self.intruder and self.live_ref()==self.new:
                self.volume_users.add('e'*64)
                raise update.Refusal('unrelated new consumer')

            self.calls.append(args)
            if ((self.up_calls and self.fail_all) or (self.fail_new and self.live_ref()==self.new) or
                (not self.up_calls and self.fail_old_before_changes)):raise update.Refusal('test unready')
            return b''
        return super().cli(*args,**kw)
    def apply(self):
        prior=self.proof or (('1.2.3',1,'e'*40,dict(kaponir=self.new)) if self.ref()==self.new
                             else ('1.2.2',1,'f'*40,dict(kaponir=self.old)))
        return update.activate(self, self.e,str(self.enroll),'1.2.3',self.target,1,'e'*40,prior)

class Activation(unittest.TestCase):
    def setUp(self):
        tmp=tempfile.TemporaryDirectory();self.addCleanup(tmp.cleanup)
        self.f=Engine(Path(tmp.name))
        self.clock=mock.patch.object(update.time,'monotonic',side_effect=range(0,10000,61))
        self.clock.start();self.addCleanup(self.clock.stop)
    def marker(self):return self.f.tmp/'.install.json.community-update'/'pending.json'
    def test_switch_reenroll_and_idempotence(self):
        f=self.f
        self.assertEqual(f.apply()['status'],'activated');self.assertEqual(f.ref(),f.new)
        self.assertEqual(f.up_calls,1);self.assertEqual(len(f.backups),1)
        self.assertFalse(self.marker().exists())
        f.e=update.load_enrollment(str(f.enroll))
        self.assertEqual(f.apply()['status'],'already_current');self.assertEqual(f.up_calls,1)
    def test_unsuccessful_readiness_reverts_image_not_data(self):
        f=self.f;f.fail_new=True
        with self.assertRaisesRegex(update.Refusal,'previous release is healthy'):f.apply()
        self.assertEqual(f.up_calls,2);self.assertEqual(f.ref(),f.old)
        self.assertEqual([p['image'] for p in f.used_plans],[f.new,f.old])
        self.assertEqual(update.load_enrollment(str(f.enroll)),f.e);self.assertFalse(self.marker().exists())
        self.assertEqual(len(f.backups),1)
    def test_old_labels_cannot_substitute_for_signed_identity(self):
        f=self.f;f.proof=('1.2.2',1,'f'*40,dict(kaponir=f.new))
        with self.assertRaisesRegex(update.Refusal,'signed installed release'):f.apply()
        self.assertFalse(any(call[0]=='exec' for call in f.calls));self.assertEqual(f.up_calls,0)
    def test_old_validly_signed_digest_with_wrong_labels_blocks_exec(self):
        f=self.f;f.proof=('1.2.2',1,'0'*40,dict(kaponir=f.old))
        with self.assertRaisesRegex(update.Refusal,'labels contradict'):f.apply()
        self.assertFalse(any(call[0]=='exec' for call in f.calls))
    def test_readable_layout_required_before_stop(self):
        f=self.f;f.allow_layout=False
        with self.assertRaisesRegex(update.Refusal,'unsupported configured data'):f.apply()
        self.assertEqual(f.up_calls,0);self.assertFalse(f.backups)
    def test_new_foreign_volume_consumer_blocks_rollback_restart(self):
        f=self.f;f.intruder=True
        with self.assertRaisesRegex(update.Refusal,'STOP: rollback'):f.apply()
        self.assertTrue(self.marker().exists());self.assertEqual(f.up_calls,1)
    def test_explicit_empty_entrypoint_differs_from_inheriting(self):
        f=self.f;f.config['services']['kaponir']['entrypoint']=[]
        with self.assertRaisesRegex(update.Refusal,'nonstandard entrypoint'):f.apply()
        self.assertFalse(f.backups)
    def test_different_registered_env_rejected_even_with_new_enrollment_digest(self):
        f=self.f
        f.desc.write_text(f.desc.read_text()+'    environment: {KAPONIR_HOME: /other}\n')
        f.e['compose_sha256']=sha(f.desc.read_bytes()); f.enroll.write_text(json.dumps(f.e))
        f.config['services']['kaponir']['environment']={'KAPONIR_HOME':'/other'}
        with self.assertRaisesRegex(update.Refusal,'differs from the running'):f.apply()
        self.assertFalse(any(x[:2]==('image','pull') or x[:2]==('container','stop') for x in f.calls))
    def test_inspected_environment_also_checked_independent_of_hash_label(self):
        f=self.f
        f.config['services']['kaponir']['environment']={'SYNTH':'x$$y'}
        row=next(iter(f.live.values()))
        row['Config']['Labels'][update.CONFIG_HASH]=f.service_hash(f.config['services']['kaponir'])
        row['Config']['Env'].append('SYNTH=x$z')
        with self.assertRaisesRegex(update.Refusal,'effective Compose environment differs'):f.apply()
        self.assertFalse(f.backups)
        row['Config']['Env'][-1]='SYNTH=x$y'
        self.assertEqual(f.apply()['status'],'activated')
        self.assertEqual(f.used_plans[0]['environment']['SYNTH'],'x$$y')
    def test_unhealthy_baseline_produces_no_image_pull_stop_or_backup(self):
        f=self.f;f.fail_old_before_changes=True
        with self.assertRaisesRegex(update.Refusal,'not healthy'):f.apply()
        self.assertFalse(any(x[:2]==('image','pull') or x[:2]==('container','stop') for x in f.calls))
        self.assertFalse(f.backups)
    def test_concurrent_operator_drift_does_not_start_from_mutated_yaml(self):
        f=self.f;f.reg_drift_during_up=True
        with self.assertRaisesRegex(update.Refusal,'STOP: rollback'):f.apply()
        self.assertEqual(len(f.used_plans),1)
        self.assertNotIn('environment',f.used_plans[0])
        self.assertTrue(self.marker().exists())
    def test_same_name_and_labels_do_not_authorize_helper_cleanup(self):
        f=self.f;f.same_name_helper=True
        with self.assertRaisesRegex(update.Refusal,'STOP: rollback'):f.apply()
        self.assertTrue(self.marker().exists());self.assertIsNotNone(f.helper)
    def test_unknown_epoch_does_not_stop(self):
        f=self.f;f.epoch=2
        with self.assertRaisesRegex(update.Refusal,'epoch'):f.apply()
        self.assertEqual(f.up_calls,0);self.assertFalse(f.backups)
    def test_external_vault_key_never_stops(self):
        f=self.f;next(iter(f.live.values()))['Config']['Env'].append('KAPONIR_VAULT_KEY_FILE=/run/secrets/test')
        with self.assertRaisesRegex(update.Refusal,'externally managed'):f.apply()
        self.assertFalse(f.backups)
    def test_other_data_home_never_stops(self):
        f=self.f;next(iter(f.live.values()))['Config']['Env']=['KAPONIR_HOME=/outside']
        with self.assertRaisesRegex(update.Refusal,'nonstandard data'):f.apply()
        self.assertEqual(f.up_calls,0);self.assertFalse(f.backups)
    def test_unknown_command_is_not_enrolled(self):
        f=self.f;next(iter(f.live.values()))['Config']['Cmd']=['serve','--home','/different']
        with self.assertRaisesRegex(update.Refusal,'entrypoint/command'):f.apply()
        self.assertFalse(f.backups)
    def test_alien_ro_mount_refused(self):
        f=self.f;next(iter(f.live.values()))['Mounts'].append(dict(Destination='/usr/local/bin',Type='bind',RW=False))
        with self.assertRaisesRegex(update.Refusal,'nonstandard read-only mount'):f.apply()
        self.assertFalse(f.backups)
    def test_snapshot_failure_only_restarts_original(self):
        f=self.f;f.fail_copy=True
        with self.assertRaisesRegex(update.Refusal,'previous release is healthy'):f.apply()
        self.assertIsNone(f.helper);self.assertEqual(f.up_calls,0);self.assertTrue(next(iter(f.live.values()))['State']['Running'])
    def test_helper_timeout_cleanup_by_identity(self):
        f=self.f;f.wait_timeout=True
        with self.assertRaisesRegex(update.Refusal,'previous release is healthy'):f.apply()
        self.assertIsNone(f.helper);self.assertEqual(f.up_calls,0)
        self.assertFalse(self.marker().exists())
    def test_unknown_helper_identity_will_not_be_removed(self):
        f=self.f;f.identity_changed=True
        with self.assertRaisesRegex(update.Refusal,'STOP: rollback'):f.apply()
        self.assertIsNotNone(f.helper);self.assertTrue(self.marker().exists())
        self.assertEqual(f.up_calls,0)
    def test_shared_ancestor_rejected(self):
        f=self.f;base=f.tmp/'shared';private=base/'private';private.mkdir(parents=True)
        base.chmod(0o777)
        try:
            with self.assertRaisesRegex(update.Refusal,'unsafe ancestor'):update.owner_directory(private,'test')
        finally:base.chmod(0o700)
    def test_unhealthy_old_and_new_require_manual_recovery(self):
        f=self.f;f.fail_all=True
        with self.assertRaisesRegex(update.Refusal,'STOP: rollback'):f.apply()
        self.assertTrue(self.marker().exists())
        with self.assertRaisesRegex(update.Refusal,'previous activation interrupted'):f.apply()
        self.assertEqual(f.up_calls,2)
    def test_multiple_image_pins_refused_before_stop(self):
        f=self.f;f.desc.write_bytes(f.desc.read_bytes()*2)
        f.e['compose_sha256']=sha(f.desc.read_bytes());f.enroll.write_text(json.dumps(f.e))
        with self.assertRaisesRegex(update.Refusal,'duplicate literal'):f.apply()
        self.assertEqual(f.up_calls,0);self.assertFalse(f.backups)

class Snapshot(unittest.TestCase):
    def runbackup(self,make,worker=False,wal=False):
        with tempfile.TemporaryDirectory() as tmp:
            a,b,scratch=(Path(tmp)/n for n in ('src','backup','scratch'))
            a.mkdir();b.mkdir();scratch.mkdir()
            con=sqlite3.connect(a/'vault.db');con.execute('create table sample(x)');con.commit();con.close()
            (a/'config.toml').write_text('[worker]\ndata_dir="worker"\n');(a/'vault.key').write_text('synthetic fixture')
            jobs=a/'worker/jobs.sqlite3'; job_con=None
            if worker:
                jobs.parent.mkdir()
                job_con=sqlite3.connect(jobs)
                job_con.execute('CREATE TABLE marker(value TEXT NOT NULL)')
                if wal:
                    job_con.execute('PRAGMA journal_mode=wal')
                    job_con.execute('PRAGMA wal_autocheckpoint=0')
                job_con.execute("INSERT INTO marker VALUES ('committed-in-wal')");job_con.commit()
                if not wal:job_con.close();job_con=None
            try:
                make(a)
                snapshot_script=update.SNAPSHOT
                if wal:
                    self.assertTrue(jobs.with_name(jobs.name+'-wal').exists())
                    # The main SQLite file without its WAL cannot see this committed row.
                    con=sqlite3.connect(jobs.as_uri()+'?immutable=1',uri=True)
                    self.assertEqual(con.execute('SELECT value FROM marker').fetchall(),[])
                    con.close()
                    snapshot_script=snapshot_script.replace('    con.close()',"""        if db.name=='jobs.sqlite3':
            assert con.execute('SELECT value FROM marker').fetchall()==[('committed-in-wal',)]
    con.close()""",1)
                r=subprocess.run([sys.executable,'-I','-c',snapshot_script,'data',str(a),str(b),
                                  'worker' if worker else 'proxy',str(scratch)],capture_output=True)
                if r.returncode==0:
                    def bytes_in(d):return {p.relative_to(d):p.read_bytes() for p in d.rglob('*') if p.is_file()}
                    self.assertEqual(bytes_in(a),bytes_in(b),'SQLite validation must not alter backup')
                    self.assertEqual(list(scratch.iterdir()),[])
                return r.returncode
            finally:
                if job_con is not None:job_con.close()
    def test_real_sqlite_backup(self):self.assertEqual(self.runbackup(lambda a:None),0)
    def test_live_wal_committed_rows_are_preserved(self):self.assertEqual(self.runbackup(lambda a:None,True,True),0)
    def test_corrupt_sqlite(self):self.assertNotEqual(self.runbackup(lambda a:(a/'vault.db').write_bytes(b'broken')),0)
    def test_corrupt_worker_sqlite(self):self.assertNotEqual(self.runbackup(lambda a:(a/'worker/jobs.sqlite3').write_bytes(b'broken'),True),0)
    def test_worker_layout_outside_named_volume(self):
        self.assertNotEqual(self.runbackup(lambda a:(a/'config.toml').write_text('[worker]\ndata_dir="/tmp/x"'),True),0)
    def test_symlink(self):self.assertNotEqual(self.runbackup(lambda a:(a/'link').symlink_to('vault.db')),0)
    def test_hardlink(self):self.assertNotEqual(self.runbackup(lambda a:os.link(a/'vault.db',a/'alias')),0)
    def test_incomplete_backup(self):self.assertNotEqual(self.runbackup(lambda a:(a/'vault.key').unlink()),0)

class Volumes(unittest.TestCase):
    def test_worker_models_are_mandatory_and_exclusive(self):
        f=Fixture()
        current={row['Config']['Labels']['com.docker.compose.service']:(cid,row)
                 for cid,row in f.live.items()}
        with self.assertRaisesRegex(update.Refusal,'requires one enrolled'):update.physical_volumes(f,f.e,current)
        model='kp_models';worker= current['worker']
        worker[1]['Mounts'].append(dict(Destination='/models',Name=model,Type='volume',RW=True))
        original=f.cli;consumers={worker[0]}
        def cli(*args,**kw):
            if args==('volume','inspect',model):
                return json.dumps([dict(Name=model,Driver='local',Labels={
                    'com.docker.compose.project':'kp','com.docker.compose.volume':'models'})]).encode()
            if args[-1]=='volume='+model:return '\n'.join(consumers).encode()
            return original(*args,**kw)
        f.cli=cli
        mounts=update.physical_volumes(f,f.e,current)
        self.assertEqual(mounts,{'kp_data':'data','kp_models':'models'})
        update.confirm_volumes(f,f.e,mounts,current)
        f.volume_labels={'kp_data':'data','kp_models':'models'}
        update.confirm_volumes(f,f.e,mounts,current)
        f.volume['Labels']['com.docker.compose.volume']='unrelated'
        with self.assertRaisesRegex(update.Refusal,'identity or consumers have changed'):
            update.confirm_volumes(f,f.e,mounts,current)
        f.volume['Labels']['com.docker.compose.volume']='data'
        f.volume_labels['kp_models']='kp_models'
        with self.assertRaisesRegex(update.Refusal,'model volume is not exclusively enrolled'):
            update.physical_volumes(f,f.e,current)
        f.volume_labels['kp_models']='models'
        consumers.add('c'*64)
        with self.assertRaisesRegex(update.Refusal,'consumers have changed'):
            update.confirm_volumes(f,f.e,mounts,current)

class AlternateDockerPath(unittest.TestCase):
    def test_owned_executable_only(self):
        with tempfile.TemporaryDirectory() as tmp:
            p=Path(tmp)/'docker';p.write_text('fixture');p.chmod(0o700)
            self.assertEqual(update.docker_cli(p),p)
            p.chmod(0o777)
            with self.assertRaisesRegex(update.Refusal,'trusted'):update.docker_cli(p)
            p.chmod(0o700)
            a=p.with_name('alias');a.symlink_to(p)
            with self.assertRaisesRegex(update.Refusal,'symlinks'):update.docker_cli(a)

if __name__=='__main__':unittest.main()
