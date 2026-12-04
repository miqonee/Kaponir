"""Disposable functional restore drill: python3 -B <this file> /path/to/kaponir."""
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import sys
import tempfile
from community_compose_update_test import update

binary=Path(sys.argv[1]).resolve(strict=True)
with tempfile.TemporaryDirectory(prefix='kp-restore-') as tmp:
    src,archive,scratch,restored,wrong=(Path(tmp)/name for name in ('old','backup','scratch','restored','wrong'))
    for loc in (src,archive,scratch):loc.mkdir()
    env={k:v for k,v in os.environ.items() if not k.startswith('KAPONIR_')}
    def cli(home,*args,data=b'',check=True):
        return subprocess.run([binary,'--home',home,*args],check=check,input=data,capture_output=True,
                              env=env,timeout=20)
    cli(src,'init','--without-dataset')
    fixture=b'password: Cedar-47!Plum\n'
    masked=cli(src,'mask',data=fixture).stdout
    assert b'Cedar-47!Plum' not in masked and b'ANON' in masked
    worker=src/'worker';worker.mkdir()
    with sqlite3.connect(worker/'jobs.sqlite3') as job:
        job.execute('CREATE TABLE jobs(id TEXT PRIMARY KEY,status TEXT)')
        job.execute('PRAGMA journal_mode=wal')
        job.execute('PRAGMA wal_autocheckpoint=0')
        job.execute("INSERT INTO jobs VALUES('only-test-id','committed')");job.commit()
        assert (worker/'jobs.sqlite3-wal').stat().st_size>0
        subprocess.run([sys.executable,'-I','-c',update.SNAPSHOT,'data',src,archive,'worker',scratch],check=True,
                       capture_output=True,timeout=20)
    job.close()
    def archived_bytes():return {p.relative_to(archive):p.read_bytes() for p in archive.rglob('*') if p.is_file()}
    before=archived_bytes()
    shutil.copytree(archive,restored)
    assert cli(restored,'restore',data=masked).stdout==fixture
    with sqlite3.connect(restored/'worker/jobs.sqlite3') as jobs:
        assert jobs.execute('SELECT id,status FROM jobs').fetchall()==[('only-test-id','committed')]
    jobs.close()
    shutil.copytree(archive,wrong)
    (wrong/'vault.key').write_text(bytes(32).hex()+'\n')
    incorrect=cli(wrong,'restore',data=masked,check=False)
    assert incorrect.returncode or incorrect.stdout!=fixture
    assert before==archived_bytes()
print('PASS isolated new-home CLI restore: correct key recovers value, wrong key does not; worker WAL row intact; archive unchanged')
