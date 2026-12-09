#!/usr/bin/env python3
"""Plan, stage or activate a verified Community release for an explicitly enrolled host Compose project.

Input image references must already have been authorized by the release verifier.
The Rust entry point authorizes releases. Activation runs on the host only.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import sys

DOCKER = Path("/usr/bin/docker")
PROJECT = re.compile(r"[a-z0-9][a-z0-9_-]{0,62}\Z")
VERSION = re.compile(r"(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\Z")
DIGEST = re.compile(r"[a-f0-9]{64}\Z")
ID = re.compile(r"[a-f0-9]{64}\Z")
VOLUME = re.compile(r"[a-zA-Z0-9][a-zA-Z0-9_.-]{1,127}\Z")
IMAGE_PREFIX = {"kaponir": "ghcr.io/miqonee/kaponir-proxy@sha256:",
                "worker": "ghcr.io/miqonee/kaponir-worker@sha256:"}
FIELDS = {"schema","project","directory","compose_file","compose_sha256",
          "env_file","env_sha256","data_volume","worker_enabled"}
MAX_TEXT = 2 * 1024 * 1024
MOUNT_CHECK = ('test -s /data/vault.db && test -f /data/vault.db && '
               'test ! -L /data/vault.db && test -s /data/config.toml && '
               'test -f /data/config.toml && test ! -L /data/config.toml')

class Refusal(Exception):
    pass

class RolledBack(Refusal):
    pass

def need(ok, message):
    if not ok:
        raise Refusal(message)

def image(role, ref):
    p = IMAGE_PREFIX[role]
    need(isinstance(ref,str) and ref.startswith(p) and DIGEST.fullmatch(ref[len(p):]),
         f"{role}: expected fixed Community registry and immutable SHA-256 digest")
    return ref

def absolute(s, kind):
    need(isinstance(s,str) and os.path.isabs(s), f"{kind}: absolute path required")
    p = Path(s)
    need(p.resolve(strict=True) == p, f"{kind}: symlinks are not supported")
    return p

def private_read(path, kind, secret=False):
    mode = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK
    with os.fdopen(os.open(path, mode), "rb") as file:
        meta = os.fstat(file.fileno())
        mask = 0o077 if secret else 0o022
        need(stat.S_ISREG(meta.st_mode) and meta.st_uid == os.geteuid()
             and meta.st_nlink == 1 and not (meta.st_mode & mask), f"{kind}: wrong owner, permissions or file type")
        need(meta.st_size <= MAX_TEXT, f"{kind}: file too large")
        content = file.read(MAX_TEXT + 1)
        need(len(content) <= MAX_TEXT, f"{kind}: file too large")
        return content

def trusted_ancestors(path, kind):
    for parent in path.parents:
        pm=parent.lstat()
        sticky=parent==Path('/tmp') and pm.st_uid==0 and bool(pm.st_mode & stat.S_ISVTX)
        need(stat.S_ISDIR(pm.st_mode) and pm.st_uid in (0,os.geteuid())
             and (not (pm.st_mode & 0o022) or sticky), f"{kind}: unsafe ancestor directory")

def owner_directory(path, kind):
    m = path.stat()
    need(stat.S_ISDIR(m.st_mode) and m.st_uid == os.geteuid() and not (m.st_mode & 0o022),
         f"{kind}: must be owned by operator and not writable by others")

    trusted_ancestors(path,kind)

def docker_cli(path):
    p=absolute(str(path),'Docker CLI')
    trusted_ancestors(p,'Docker CLI')
    m=p.lstat()
    need(stat.S_ISREG(m.st_mode) and m.st_uid in (0,os.geteuid()) and not (m.st_mode & 0o022)
         and bool(m.st_mode & 0o111) and not (m.st_mode & (stat.S_ISUID|stat.S_ISGID)),
         'Docker CLI must be trusted, executable and not setuid/setgid')
    return p

def strict_json(data):
    def pairs(xs):
        result = {}
        for k, v in xs:
            need(k not in result, "duplicate JSON key")
            result[k] = v
        return result
    return json.loads(data, object_pairs_hook=pairs)

def load_enrollment(path):
    path = absolute(path, "enrollment")
    owner_directory(path.parent, "enrollment directory")
    e = strict_json(private_read(path, "enrollment", secret=True))
    need(type(e) is dict and set(e) == FIELDS and type(e["schema"]) is int and e["schema"] == 1,
         "unsupported enrollment shape")
    need(isinstance(e["project"],str) and PROJECT.fullmatch(e["project"]), "invalid project name")
    need(isinstance(e["data_volume"],str) and VOLUME.fullmatch(e["data_volume"]), "invalid named volume")
    need(type(e["worker_enabled"]) is bool, "worker_enabled must be explicit true/false")
    wd = absolute(e["directory"], "project directory")
    owner_directory(wd, "project directory")
    for key, hash_key, secret in (("compose_file","compose_sha256",False),("env_file","env_sha256",True)):
        p = absolute(e[key], key)
        need(p.parent == wd, f"{key}: must directly belong to the registered project directory")
        expected = e[hash_key]
        need(isinstance(expected,str) and DIGEST.fullmatch(expected) and
             hashlib.sha256(private_read(p,key,secret=secret)).hexdigest() == expected,
             f"{key}: enrollment digest mismatch")
    return e

def _safe_output(value):
    need(len(value) <= MAX_TEXT, "unexpectedly large Docker response")
    return value

class Docker:
    def __init__(self, enrollment, executable=DOCKER):
        self.e = enrollment
        # Ignore ambient DOCKER_HOST/CONTEXT, Compose overrides, and
        # interpolation variables. Only the enrolled env file is accepted.
        sock = Path("/var/run/docker.sock")
        rootless=Path("/run/user")/str(os.geteuid())/"docker.sock"
        if not sock.exists() and rootless.exists():
            owner_directory(rootless.parent,"rootless runtime directory")
            need(rootless.lstat().st_uid==os.geteuid() and stat.S_ISSOCK(rootless.lstat().st_mode),"invalid rootless socket")
            sock=rootless
        need(sock.exists() and stat.S_ISSOCK(sock.stat().st_mode),"local Docker Unix engine socket required")
        self.base = [str(docker_cli(executable)),"--host","unix://"+str(sock)]
        self.env = {"PATH":"/usr/bin:/bin", "HOME":str(Path.home()), "LC_ALL":"C",
                    "COMPOSE_DISABLE_ENV_FILE":"1"}
        self.compose_scope = ["compose","--project-directory",enrollment["directory"],
                              "--project-name",enrollment["project"]]
        self.compose_base = self.compose_scope+["--env-file",enrollment["env_file"],
                                                 "--file",enrollment["compose_file"]]

    def _run(self, argv, purpose, timeout=30, payload=None):
        stdin = {"stdin": subprocess.DEVNULL} if payload is None else {"input": payload}
        r=subprocess.run(self.base+argv, cwd=self.e["directory"], env=self.env,
                         **stdin, capture_output=True, timeout=timeout)
        # Docker/Compose diagnostics may embed explicitly configured credentials.
        need(r.returncode == 0, f"{purpose} failed; details omitted for privacy")
        return _safe_output(r.stdout)

    def cli(self, *args, purpose, timeout=30):
        return self._run(list(args),purpose,timeout)

    def compose(self, *args, purpose):
        return self._run(self.compose_base+list(args),purpose)

    def frozen(self, payload, *args, purpose, timeout=30):
        # The selected Compose project name, scope and working dir are unchanged.
        # Let Compose hash and execute the very same resolved bytes, from stdin.
        return self._run(self.compose_scope+["--env-file","/dev/null","--file","-"]+list(args),
                         purpose,timeout,payload=payload)

    def project_inventory(self):
        return self.cli("ps","--all","--quiet","--no-trunc","--filter",
                        "label=com.docker.compose.project="+self.e["project"],
                        purpose="Read enrolled containers")

def mount_for(service):
    mounts = service.get("volumes", [])
    data = [v for v in mounts if isinstance(v,dict) and v.get("target")=="/data"]
    need(len(data)==1 and data[0].get("type")=="volume" and not data[0].get("read_only",False),
         "each enrolled service needs the registered read/write named /data volume")
    return data[0]["source"]

def inspect_one(docker, cmd, ref):
    result = strict_json(docker.cli(*cmd,ref,purpose="Docker inspect"))
    need(type(result) is list and len(result)==1 and type(result[0]) is dict,
         "unexpected Docker inspect result")
    return result[0]

def ids(raw):
    out=raw.decode("ascii").split()
    need(all(ID.fullmatch(v) for v in out) and len(out)==len(set(out)), "malformed container inventory")
    return set(out)

def registered_descriptor(label, enrollment):
    # Compose 2.40.3 records '-' when reading a config from stdin. Some builds
    # normalize the sentinel into an absolute path. Nothing reads that path.
    return label in {enrollment["compose_file"], "-", str(Path(enrollment["directory"])/"-")}

def registered_project(labels, enrollment):
    directory = labels.get("com.docker.compose.project.working_dir")
    descriptor = labels.get("com.docker.compose.project.config_files")
    if directory == enrollment["directory"] and registered_descriptor(descriptor, enrollment):
        return True
    # Only the embedded Compose agent supplies the outer project's identity.
    return (directory, descriptor) == getattr(enrollment, "outer_origin", ())

def local_volume_matches(volume, project, name, key=None):
    labels = volume.get("Labels") or {}
    actual_key = labels.get("com.docker.compose.volume")
    return (volume.get("Name") == name and volume.get("Driver") == "local"
            and not volume.get("Options")
            and labels.get("com.docker.compose.project") == project
            and bool(actual_key) and (key is None or actual_key == key))


def preflight(docker, e, targets):
    cfg = render(docker)
    need(type(cfg) is dict and cfg.get("name")==e["project"], "rendered project name mismatch")
    services=cfg.get("services", {})
    need(type(services) is dict and "kaponir" in services and set(services)<={"kaponir","worker"},
         "unsupported managed service layout")
    need(("worker" in targets) == e["worker_enabled"], "worker mode differs from enrollment")
    need(not e["worker_enabled"] or "worker" in services, "worker missing from rendered config")
    from_image={}
    data_key=None
    for role, service in services.items():
        need(type(service) is dict and "build" not in service and not service.get("container_name") and
             service.get("scale",1)==1 and service.get("deploy",{}).get("replicas",1)==1,
             "only single-replica image-only managed services are supported")
        need(not service.get("privileged",False) and not service.get("devices") and
             service.get("network_mode") not in {"host"} and not service.get("pid"),
             "privileged or host-namespace services are not supported")
        need(not any(isinstance(v,dict) and
                     ("docker.sock" in str(v.get("source","")) or "docker.sock" in str(v.get("target","")))
                     for v in service.get("volumes",[])), "Docker socket may not be mounted")
        key=mount_for(service)
        if data_key is None: data_key=key
        need(key==data_key, "proxy and worker must share the enrolled data volume")
        if role in targets: from_image[role]=image(role,service.get("image"))
    named = cfg.get("volumes",{}).get(data_key,{})
    need(named.get("name")==e["data_volume"] and not named.get("external") and
         named.get("driver","local")=="local" and not named.get("driver_opts"),
         "rendered data volume does not match local managed enrollment")
    volume=inspect_one(docker,("volume","inspect"),e["data_volume"])
    need(local_volume_matches(volume,e["project"],e["data_volume"],data_key),
         "live data volume has the wrong driver, mapping or owner")
    existing=ids(docker.project_inventory())
    users=ids(docker.cli("ps","--all","--quiet","--no-trunc","--filter","volume="+e["data_volume"],
                        purpose="Read data volume consumers"))
    need(existing==users and len(existing)==len(targets),
         "project or data volume is used by unexpected containers; no changes made")
    observed={}
    for cid in existing:
        row=inspect_one(docker,("container","inspect"),cid)
        labels=row.get("Config",{}).get("Labels") or {}
        role=labels.get("com.docker.compose.service")
        need(labels.get("com.docker.compose.project")==e["project"] and
             registered_project(labels,e) and
             role in targets and role not in observed and
             labels.get("com.docker.compose.oneoff","false").lower()=="false" and
             row.get("Config",{}).get("Image")==from_image[role] and row.get("State",{}).get("Running") is True,
             "running container does not match the enrolled release definition")
        actual=[m for m in row.get("Mounts",[]) if m.get("Destination")=="/data"]
        need(len(actual)==1 and actual[0].get("Type")=="volume" and
             actual[0].get("Name")==e["data_volume"] and actual[0].get("RW") is True,
             "running container data attachment does not match enrollment")
        observed[role]=cid
    need(set(observed)==set(targets), "running managed services do not match enrollment")
    return {"current_images":from_image,"services":sorted(observed),"volume":e["data_volume"],
            "_container_ids":observed,"_cfg":cfg}

def pull_images(docker, targets):
    for role,ref in sorted(targets.items()):
        docker.cli("image","pull","--quiet",ref,purpose=f"Stage verified {role} image",timeout=600)
        result=inspect_one(docker,("image","inspect"),ref)
        need(ref in (result.get("RepoDigests") or []), f"{role}: local image has no requested digest")

def stage(docker,e,version,targets,pull=False):
    before=preflight(docker,e,targets)
    cfg=before['_cfg']
    plan=freeze(docker,e,cfg,targets)
    match_running(e,cfg,plan[1],project_snapshot(docker,e,targets,before['current_images'],targets))
    if pull:
        pull_images(docker,targets)
        need(preflight(docker,e,targets)==before, "project changed during staging")
        match_running(e,cfg,plan[1],project_snapshot(docker,e,targets,before['current_images'],targets))
    return {"status":"staged_not_applied" if pull else "plan_only", "schema":1,"version":version,
            "project":e["project"],"image_refs":targets,**{k:v for k,v in before.items() if not k.startswith("_")},
            "next_gate":["quiesce requests and worker","consistent verified backup",
                         "compatibility review","controlled recreation and functional health checks"]}


# Activation always runs on the host against an explicitly enrolled, single-writer project.
# NO docker service is mounted inside a Community application container.
import copy
import fcntl
import secrets
import tempfile
import time

SOURCE_URL = "https://github.com/miqonee/Kaponir"
SHA1 = re.compile(r"[0-9a-f]{40}\Z")
ACTIVE_IMAGE = re.compile(rb"(?m)^(\s*image:[ \t]*)([\"']?)(ghcr\.io/miqonee/kaponir-(?:proxy|worker)@sha256:[0-9a-f]{64})\2([ \t]*(?:#[^\r\n]*)?\r?)$")
# The old, enrolled official image already contains python. The destination is a
# private, equally protected local Docker volume; never export secret bytes or
# keys to a helper API, stdout or the operator's project directory.
# Used both in the already verified running image before stopping anything
# and against the copied configuration in read-only validation below.
DATA_LAYOUT = r"""
import os, stat, tomllib
from pathlib import Path
def regular(p):
    meta=p.lstat()
    return stat.S_ISREG(meta.st_mode) and meta.st_nlink==1
def validate_layout(home,worker):
    for name in ('vault.db','config.toml','vault.key'):
        p=home/name
        if not regular(p) or not p.stat().st_size: raise RuntimeError('missing owned runtime data')
    cfg=home/'config.toml'
    if cfg.stat().st_size>2*1024*1024: raise RuntimeError('unexpected configuration size')
    with cfg.open('rb') as f:raw=tomllib.load(f)
    w=raw.get('worker',{})
    if worker:
        if not isinstance(w,dict) or w.get('data_dir','worker') not in ('worker','/data/worker'):
            raise RuntimeError('unsupported worker data directory')
        directory=home/'worker'
        if not stat.S_ISDIR(directory.lstat().st_mode) or not regular(directory/'jobs.sqlite3'):
            raise RuntimeError('worker database must be stored in the enrolled data volume')
"""
LAYOUT_PROBE = DATA_LAYOUT + r"""
import sys
validate_layout(Path('/data'),sys.argv[1]=='worker')
"""
SNAPSHOT = DATA_LAYOUT + r"""
import hashlib, shutil, sqlite3, sys, tempfile
a,b=map(Path,sys.argv[2:4])
if any(b.iterdir()): raise RuntimeError('nonempty backup')
def digest(p):
    h=hashlib.sha256()
    with p.open('rb') as f:
        for buf in iter(lambda:f.read(1024*1024), b''):h.update(buf)
    return h.digest()
def bad_walk(error):raise error
def entries(base):
    manifest={}
    for root,dirs,files in os.walk(base,followlinks=False,onerror=bad_walk):
        root=Path(root)
        for name in dirs+files:
            p=root/name; r=p.relative_to(base); meta=p.lstat()
            manifest[r]=(meta.st_mode,meta.st_uid,meta.st_gid,None) if stat.S_ISDIR(meta.st_mode) else (
                meta.st_mode,meta.st_uid,meta.st_gid,digest(p))
    return manifest
manifest={}
for base,dirs,files in os.walk(a,followlinks=False,onerror=bad_walk):
    base=Path(base)
    for name in dirs+files:
        src=base/name; dst=b/src.relative_to(a); meta=src.lstat()
        if src.is_symlink() or not (stat.S_ISREG(meta.st_mode) or stat.S_ISDIR(meta.st_mode)):
            raise RuntimeError('unsupported volume entry')
        sha=None
        if src.is_dir():
            dst.mkdir(mode=0o700)
        else:
            if meta.st_nlink!=1: raise RuntimeError('hard-linked files not supported')
            shutil.copyfile(src,dst)
            sha=digest(src)
            if sha!=digest(dst): raise RuntimeError('backup verification failed')
            os.chown(dst,meta.st_uid,meta.st_gid);shutil.copystat(src,dst)
            with dst.open('rb') as f:os.fsync(f.fileno())
        manifest[src.relative_to(a)]=(meta.st_mode,meta.st_uid,meta.st_gid,sha)
for base,dirs,files in os.walk(a,topdown=False,onerror=bad_walk):
    src=Path(base); dst=b/src.relative_to(a); meta=src.stat()
    os.chown(dst,meta.st_uid,meta.st_gid);shutil.copystat(src,dst)
    fd=os.open(dst,os.O_RDONLY|os.O_DIRECTORY);os.fsync(fd);os.close(fd)
def validate_database(db, scratch):
    # SQLite may create WAL/SHM files even for mode=ro. Only disposable
    # copies may be opened. Preserve WAL and hot journal with the exact
    # database they belong to. A stale SHM cache is rebuilt, never trusted.
    scratch.mkdir(mode=0o700)
    target=scratch/db.name
    shutil.copyfile(db,target)
    for suffix in ('-wal','-journal'):
        side=db.with_name(db.name+suffix)
        if side.exists():shutil.copyfile(side,target.with_name(target.name+suffix))
    with sqlite3.connect(target.as_uri()+'?mode=rw',uri=True) as con:
        if con.execute('PRAGMA quick_check').fetchall()!=[('ok',)]:
            raise RuntimeError('invalid sqlite backup')
    con.close()
if sys.argv[1]=='data':
    worker=sys.argv[4]=='worker'
    validate_layout(b,worker)
    jobs=b/'worker/jobs.sqlite3'
    known=[b/'vault.db']
    if worker or jobs.exists():known.append(jobs)
    with tempfile.TemporaryDirectory(prefix='sqlite-check-',dir=sys.argv[5]) as tmp:
        for n,db in enumerate(known):validate_database(db,Path(tmp)/str(n))
if manifest!=entries(b):
    raise RuntimeError('backup changed during independent verification')
"""
HEALTH = r"""
import json,os,sys,urllib.request
role=sys.argv[1]; proxy=role=='kaponir'
url='http://127.0.0.1:'+('8787/healthz' if proxy else '8788/health')
token = os.environ.get('KAPONIR_WORKER_TOKEN') or os.environ.get('KAPONIR_API_TOKEN')
if not proxy and not token:
    with open('/data/compose-worker-token') as f:
        token = f.read().strip()
headers={} if proxy else {'Authorization':'Bearer '+token}
class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self,*args,**kwargs):return None
opener=urllib.request.build_opener(urllib.request.ProxyHandler({}),NoRedirect())
with opener.open(urllib.request.Request(url,headers=headers),timeout=2) as r:
    b=r.read(257)
    if r.status!=200 or len(b)>256 or not (b.strip()==b'ok' if proxy else json.loads(b).get('ok') is True):
        raise RuntimeError('unready')
"""
def safe_state_dir(enrollment):
    p=absolute(str(enrollment),'enrollment')
    directory=p.parent/('.'+p.name+'.community-update')
    directory.mkdir(mode=0o700,exist_ok=True)
    need(directory.resolve()==directory,'transaction directory alias')
    m=directory.stat()
    need(m.st_uid==os.geteuid() and stat.S_ISDIR(m.st_mode) and m.st_mode & 0o077 == 0,
         'transaction directory is not private')
    return directory

def write_atom(path, data, mode=0o600):
    fd,tmp=tempfile.mkstemp(dir=path.parent,prefix='.kaponir-writing-')
    try:
        with os.fdopen(fd,'wb') as f:
            f.write(data);f.flush();os.fchmod(f.fileno(),mode);os.fsync(f.fileno())
        os.replace(tmp,path)
        sync_dir(path.parent)
    finally:
        if os.path.lexists(tmp):os.unlink(tmp)

def sync_dir(p):
    fd=os.open(p,os.O_RDONLY|os.O_DIRECTORY|os.O_NOFOLLOW)
    try:os.fsync(fd)
    finally:os.close(fd)

def emit_state(path,rec):
    write_atom(path,json.dumps(rec,sort_keys=True).encode()+b'\n')

def project_snapshot(d,e,roles,old,new,allow_missing=False):
    # No Compose 'down' and no --remove-orphans; never act on foreign containers.
    existing=ids(d.project_inventory())
    users=ids(d.cli('ps','--all','--quiet','--no-trunc','--filter','volume='+e['data_volume'],purpose='Read volume users'))
    need(existing==users,'volume or project ownership changed; manual recovery required')
    result={}
    for cid in existing:
        row=inspect_one(d,('container','inspect'),cid)
        lab=row['Config'].get('Labels') or {}
        role=lab.get('com.docker.compose.service')
        need(role in roles and role not in result and lab.get('com.docker.compose.project')==e['project']
             and registered_project(lab,e)
             and lab.get('com.docker.compose.oneoff','false').lower()=='false'
             and row['Config'].get('Image') in (old[role],new[role]),
             'unexpected managed container identity; no further changes')
        mounts=[m for m in row.get('Mounts',[]) if m.get('Destination')=='/data']
        need(len(mounts)==1 and mounts[0].get('Name')==e['data_volume'] and mounts[0].get('Type')=='volume'
             and mounts[0].get('RW') is True,'unexpected data attachment')
        result[role]=(cid,row)
    need(allow_missing or set(result)==set(roles),'managed container missing')
    return result

def metadata(d,role,ref):
    row=inspect_one(d,('image','inspect'),image(role,ref))
    labels=row.get('Config',{}).get('Labels') or {}
    v=labels.get('org.opencontainers.image.version','')
    epoch=labels.get('io.kaponir.data-compat','')
    git=labels.get('org.opencontainers.image.revision','')
    need(ref in (row.get('RepoDigests') or []) and labels.get('org.opencontainers.image.source')==SOURCE_URL
         and VERSION.fullmatch(v) and len(v)<=40 and epoch.isascii() and epoch.isdigit()
         and 0<int(epoch)<2**32 and str(int(epoch))==epoch and SHA1.fullmatch(git),
         'legacy or unverified image metadata; migrate manually')
    return v,int(epoch),git,row.get('Id')

def standard_runtime(d,cfg,current):
    commands={'kaponir':(['serve','--listen','0.0.0.0:8787'],),'worker':(['serve'],['serve','--idle'])}
    entries={'kaponir':['kaponir-entrypoint'],'worker':['kaponir','worker']}
    for role,(_,row) in current.items():
        rendered=cfg['services'][role]
        if getattr(d, 'compose_launcher', False):
            # The agent renders its embedded application template with verified image pins.
            need(rendered.get('entrypoint') == row['Config'].get('Entrypoint') and
                 rendered.get('command') == row['Config'].get('Cmd'),
                 'running application launcher differs from the managed Compose definition')
        else:
            need(rendered.get('entrypoint') is None and (rendered.get('command') is None or rendered['command'] in commands[role]),
                 'nonstandard entrypoint or command; manual update required')
            need(row['Config'].get('Entrypoint')==entries[role] and row['Config'].get('Cmd') in commands[role],
                 'running service did not use a supported entrypoint/command')
        env={}
        for value in row['Config'].get('Env',[]):
            name,_,raw=value.partition('=')
            need(name not in env,'ambiguous container environment')
            env[name]=raw
        need(env.get('KAPONIR_HOME')=='/data' and (role!='worker' or (env.get('KAPONIR_MODEL_DIR')=='/models'
             and not env.get('KAPONIR_WORKER_DATA_DIR'))),
             'nonstandard data or model directory; refusing incomplete backup')
        need(not rendered.get('volumes_from') and not rendered.get('tmpfs') and not rendered.get('post_start')
             and not rendered.get('pre_stop') and not rendered.get('use_api_socket') and not rendered.get('provider'),
             'unsupported implicit mount, lifecycle hook or provider')
        for m in row.get('Mounts',[]):
            if not m.get('RW'):
                need(role=='worker' and m.get('Type')=='bind' and m.get('Destination')=='/inputs',
                     'nonstandard read-only mount may mask application or data')

def physical_volumes(d,e,current):
    out={e['data_volume']:'data'}
    users={k:v[0] for k,v in current.items()}
    for role,(_,row) in current.items():
        need(not any(v.partition('=')[0] in ('KAPONIR_VAULT_KEY','KAPONIR_VAULT_KEY_FILE')
                     and v.partition('=')[2] for v in row['Config'].get('Env',[])),
             'externally managed vault keys need a separate restoration plan')
        for mount in row.get('Mounts',[]):
            if not mount.get('RW'):continue
            name=mount.get('Name')
            if mount.get('Destination')=='/data':continue
            need(role=='worker' and mount.get('Destination')=='/models' and mount.get('Type')=='volume'
                 and isinstance(name,str) and VOLUME.fullmatch(name) and name not in out,
                 'unsupported writable mount; automatic backup unavailable')
            v=inspect_one(d,('volume','inspect'),name)
            keys=getattr(d,'volume_labels',None)
            need((keys is None or name in keys) and
                 local_volume_matches(v,e['project'],name,None if keys is None else keys[name])
                 and ids(d.cli('ps','--all','--quiet','--no-trunc','--filter',
                 'volume='+name,purpose='Read models consumers'))=={users['worker']},'model volume is not exclusively enrolled')
            out[name]='models'
    need('worker' not in current or list(out.values()).count('models')==1,
         'managed worker requires one enrolled writable /models volume')
    return out

def confirm_volumes(d,e,volumes,rows):
    for name,kind in volumes.items():
        v=inspect_one(d,('volume','inspect'),name)
        keys=getattr(d,'volume_labels',None)
        wanted={cid for cid,row in rows.values() if any(m.get('Type')=='volume' and
               m.get('Name')==name and m.get('Destination')==('/data' if kind=='data' else '/models')
               and m.get('RW') is True for m in row.get('Mounts',[]))}
        expected={cid for role,(cid,_) in rows.items() if kind=='data' or role=='worker'}
        consumers=ids(d.cli('ps','--all','--quiet','--no-trunc','--filter','volume='+name,
                      purpose='Verify writer inventory'))
        need(wanted==expected==consumers and (keys is None or name in keys)
             and local_volume_matches(v,e['project'],name,None if keys is None else keys[name]),
             'managed volume identity or consumers have changed')

def rewritten(data,old,new):
    # Deliberately narrow. Do not rewrite comments, commands, arbitrary env or
    # interpolated values. Confirm rendered Compose delta independently.
    replacements={v.encode():new[k].encode() for k,v in old.items()}
    seen=set()
    def sub(m):
        r=m.group(3)
        if r not in replacements:return m.group(0)
        need(r not in seen,'duplicate literal image pin');seen.add(r)
        return m.group(1)+m.group(2)+replacements[r]+m.group(2)+m.group(4)
    value=ACTIVE_IMAGE.sub(sub,data)
    need(seen==set(replacements),'only one literal immutable YAML image line per active role is supported')
    return value

def render(d):
    cfg = strict_json(d.compose('config','--format','json',purpose='Render project'))
    if getattr(d, 'compose_launcher', False):
        # Compose preserves our YAML anchors as unused top-level extension fields.
        for key in ('x-env', 'x-launch'):
            cfg.pop(key, None)
    return cfg

# Keep the runtime contract deliberately small. The ordinary upstream profile
# resolves to these keys. Fields that could make Compose reread mutable files
# (e.g. secrets, label_file, develop, seccomp overrides) aren't supported.
ROOT_KEYS={'name','services','volumes','networks'}
SERVICE_KEYS={
    'image','environment','entrypoint','command','ports','volumes','networks',
    'depends_on','restart','mem_limit','mem_reservation','cpus','cpu_shares','logging',
    'stop_grace_period','init','healthcheck','labels','read_only','platform','scale',
    'deploy','pull_policy','privileged','network_mode','pid',
}
CONFIG_HASH='com.docker.compose.config-hash'

def freeze(d,e,cfg,roles):
    need(set(cfg)<=ROOT_KEYS and cfg.get('name')==e['project'] and set(cfg.get('services',{}))==set(roles),
         'unsupported active project shape; only one proxy and an optional worker may be enrolled')
    for role,service in cfg['services'].items():
        need(set(service)<=SERVICE_KEYS and not service.get('privileged') and not service.get('pid')
             and not service.get('network_mode') and service.get('scale',1)==1
             and set(service.get('deploy',{}))<={'replicas'} and service.get('deploy',{}).get('replicas',1)==1,
             'unsupported frozen service fields; reconcile or update manually')
        need(not any(k.startswith('com.docker.compose.') for k in (service.get('labels') or {})),
             'Compose runtime labels cannot be provided by the project')
        dep=service.get('depends_on') or {}
        expected={'condition':'service_started','required':True}
        need(not dep or (role=='worker' and set(dep)=={'kaponir'} and dep['kaponir'] in (expected,dict(expected,restart=False))),
             'unsupported active service dependency')
    for net,n in (cfg.get('networks') or {}).items():
        # Compose v2.40.3 emits an empty ipam object even for its implicit
        # default bridge. It is a no-op; explicit address management is not.
        need(type(n) is dict and net=='default' and set(n)<={'name','driver','ipam'}
             and n.get('ipam',{})=={} and n.get('driver','bridge')=='bridge'
             and n.get('name')==e['project']+'_default','unsupported hand-managed network')
    for v in (cfg.get('volumes') or {}).values():
        need(set(v)<={'name','driver'} and v.get('driver','local')=='local','unsupported volume definition')
    # Compose config's own JSON printer escapes dollars again. Preserve that
    # escaped JSON exactly across serialization and require an exact roundtrip.
    payload=json.dumps(cfg,separators=(',',':'),ensure_ascii=False).encode()
    _safe_output(payload)
    actual=strict_json(d.frozen(payload,'config','--format','json',purpose='Validate immutable Compose plan'))
    need(actual==cfg,'effective Compose does not survive a closed round-trip; refusing mutation')
    out=d.frozen(payload,'config','--hash=*',purpose='Read frozen Compose service hashes')
    hashes={}
    for line in out.decode('ascii').splitlines():
        role, sep, digest=line.partition(' ')
        need(sep and role in roles and role not in hashes and DIGEST.fullmatch(digest),
             'unexpected Compose hash output; use a compatible plugin')
        hashes[role]=digest
    need(set(hashes)==set(roles),'Compose service hashes incomplete')
    return payload,hashes

def match_running(e,cfg,hashes,rows):
    need(set(rows)==set(hashes),'running service set is different from the frozen plan')
    for role,(cid,row) in rows.items():
        service=cfg['services'][role]
        verify_topology=getattr(e,'verify_topology',None)
        if verify_topology is not None:
            verify_topology(role,row)
        actual=row['Config'].get('Labels') or {}
        if actual.get(CONFIG_HASH) != hashes[role]:
            verify_outer = getattr(e, 'verify_outer', None)
            need(verify_outer and (actual.get('com.docker.compose.project.working_dir'),
                 actual.get('com.docker.compose.project.config_files')) == e.outer_origin,
                 'effective Compose configuration differs from the running service')
            verify_outer(role, service, row)
        # Engine represents explicitly unset environment variables as bare names.
        env = {key: value if sep else None for key, sep, value in
               (s.partition('=') for s in row['Config'].get('Env', []))}
        for key,value in (service.get('environment') or {}).items():
            # Official config renderer doubles literal dollars for roundtrip.
            resolved=value.replace('$$','$') if isinstance(value,str) else value
            need(env.get(key)==resolved,'effective Compose environment differs from the running service')
        observed={m.get('Destination'):m for m in row.get('Mounts',[])}
        declared=service.get('volumes',[])
        need(len(observed)==len(row.get('Mounts',[]))==len(declared),'effective mounts differ from the running service')
        for m in declared:
            live=observed.get(m.get('target'),{})
            mode=not m.get('read_only',False)
            typ=m.get('type')
            src=m.get('source')
            need(live.get('Type')==typ and live.get('RW') is mode,'effective mount type/mode differs')
            if typ=='volume':
                need(live.get('Name')==cfg['volumes'][src].get('name'),'effective named volume differs')
            else:
                need(typ=='bind' and role=='worker' and m['target']=='/inputs' and not mode and
                     live.get('Source')==src and (src == getattr(e,'input_source',None) or absolute(src,'read-only worker input').is_dir()),
                     'only the matching read-only worker input bind mount is supported')

def with_images(cfg, new):
    candidate=copy.deepcopy(cfg)
    for name,ref in new.items():
        candidate['services'][name]['image']=ref
    return candidate

def snapshots(d,e,volumes,old_proxy,nonce,confirm):
    out={}
    for name,kind in volumes.items():
        confirm()
        backup=e['project']+'-backup-'+nonce+'-'+kind
        created=d.cli('volume','create','--driver','local','--label','io.kaponir.update-backup='+nonce,
                      '--label','io.kaponir.project='+e['project'],backup,purpose='Create rollback snapshot only')
        need(created.decode().strip()==backup,'unexpected backup volume')
        record=inspect_one(d,('volume','inspect'),backup)
        need(record.get('Driver')=='local' and not record.get('Options') and (record.get('Labels') or {}).get('io.kaponir.update-backup')==nonce,
             'backup identity not confirmed')
        # Explicit identity lets us stop/remove ONLY our helper after a Docker
        # CLI timeout. Killing the client of 'docker run --rm' does not reliably
        # stop its container; an unverified helper must keep rollback fail-closed.
        token=nonce+'-'+kind
        helper='kaponir-snapshot-'+token
        expected_label='io.kaponir.snapshot='+token
        cid=None
        def verify_helper(helper_id):
            r=inspect_one(d,('container','inspect'),helper_id)
            need(r.get('Id')==cid and r.get('Name')=='/'+helper and
                 (r.get('Config',{}).get('Labels') or {}).get('io.kaponir.snapshot')==token,
                 'helper identity changed; manual recovery required')
        try:
            cid=d.cli('container','create','--name',helper,'--label',expected_label,
                      '--pull','never','--network','none','--read-only','--security-opt','no-new-privileges',
                      '--tmpfs','/scratch:rw,noexec,nosuid,nodev,size=1g,mode=0700',
                      '--entrypoint','/usr/local/bin/python3',
                      '--mount','type=volume,src='+name+',dst=/snapshot-source,readonly,volume-nocopy',
                      '--mount','type=volume,src='+backup+',dst=/snapshot-backup,volume-nocopy',
                      old_proxy,'-I','-c',SNAPSHOT,kind,'/snapshot-source','/snapshot-backup',
                      'worker' if e['worker_enabled'] else 'proxy','/scratch',
                      purpose='Create isolated volume copy helper').decode().strip()
            need(ID.fullmatch(cid),'unexpected helper identity')
            verify_helper(cid)
            d.cli('container','start',cid,purpose='Start volume copy helper')
            result=d.cli('container','wait',cid,purpose='Wait for verified snapshot',timeout=1800)
            need(result.strip()==b'0','snapshot copy or verification failed')
        finally:
            found=ids(d.cli('ps','--all','--quiet','--no-trunc','--filter','name=^/'+helper+'$',
                            '--filter','label='+expected_label,purpose='Locate our snapshot helper'))
            need(not found or (cid is not None and found=={cid}),
                 'snapshot helper differs from the exact created container; manual recovery required')
            for helper_id in found:
                verify_helper(helper_id)
                d.cli('container','rm','--force',helper_id,purpose='Remove only our ephemeral snapshot helper',timeout=45)
        out[name]=backup
    return out

def quiesce(d,e,before,targets,old,new):
    current=project_snapshot(d,e,targets,old,new)
    need({r:v[0] for r,v in current.items()}==before,'containers changed before stop')
    # Stop exactly those containers. Do not stop unrelated services by project name.
    for role in ('worker','kaponir'):
        if role in current:d.cli('container','stop','--time','40',before[role],purpose='Stop enrolled service',timeout=60)
    after=project_snapshot(d,e,targets,old,new)
    need(all(v[0]==before[k] and v[1]['State'].get('Running') is False for k,v in after.items()),'writers not quiescent')

def health(d,e,old,new,want,want_meta,volumes,cfg,plan):
    deadline=time.monotonic()+60
    while True:
        try:
            current=project_snapshot(d,e,want,old,new)
            if all(v[1]['Config']['Image']==want[k] and v[1]['Image']==want_meta[k][3]
                   and v[1]['State'].get('Running') is True for k,v in current.items()):
                confirm_volumes(d,e,volumes,current)
                match_running(e,cfg,plan[1],current)
                standard_runtime(d,cfg,current)
                for role,(cid,_) in current.items():
                    d.cli('exec',cid,'/usr/local/bin/python3','-I','-c',HEALTH,role,purpose='Local functional health',timeout=6)
                d.cli('exec',current['kaponir'][0],'/bin/sh','-c',MOUNT_CHECK,purpose='Verify vault still mounted')
                return
        except (Refusal,subprocess.TimeoutExpired):
            pass
        if time.monotonic()>=deadline:raise Refusal('managed services not healthy before deadline')
        time.sleep(1)

def recreate(d,roles,plan):
    d.frozen(plan[0],'up','--detach','--no-build','--pull','never','--no-deps','--force-recreate',
             *sorted(roles),purpose='Recreate enrolled app containers from frozen plan',timeout=180)

def rollback_quiesce(d,e,volumes,old,new,old_meta,new_meta):
    def inventory():
        rows=project_snapshot(d,e,new,old,new,allow_missing=True)
        confirm_volumes(d,e,volumes,rows)
        for role,(_,row) in rows.items():
            expected=old_meta[role] if row['Config']['Image']==old[role] else new_meta[role]
            need(row.get('Image')==expected[3], 'rollback service image identity changed')
        return rows
    rows=inventory()
    for role in ('worker','kaponir'):
        if role in rows and rows[role][1]['State'].get('Running') is True:
            fresh=inventory()
            need({k:x[0] for k,x in fresh.items()}=={k:x[0] for k,x in rows.items()},
                 'rollback service inventory changed while stopping')
            d.cli('container','stop','--time','40',rows[role][0],purpose='Stop writers before rollback',timeout=60)
    final=inventory()
    need({k:x[0] for k,x in final.items()}=={k:x[0] for k,x in rows.items()} and
         all(x[1]['State'].get('Running') is False for x in final.values()),'rollback writers not quiescent')

def activate(d,e,enroll,version,targets,epoch,git,old_proof):
    path=Path(enroll)
    state=safe_state_dir(enroll)
    fd=os.open(state/'lock',os.O_RDWR|os.O_CREAT|os.O_NOFOLLOW,0o600)
    try:
        try:fcntl.flock(fd,fcntl.LOCK_EX|fcntl.LOCK_NB)
        except BlockingIOError:raise Refusal('another update is in progress')
        marker=state/'pending.json'
        need(not marker.exists(),'previous activation interrupted; consult recovery receipt and repair before retry')
        need(load_enrollment(str(path))==e,'enrollment changed before update')
        pre=preflight(d,e,targets)
        old=pre['current_images']
        proof_version,proof_epoch,proof_git,proof_images=old_proof
        need(old==proof_images,'currently pinned image does not match the signed installed release')
        current=project_snapshot(d,e,targets,old,targets)
        cfg=pre['_cfg'];standard_runtime(d,cfg,current)
        baseline=freeze(d,e,cfg,targets)
        match_running(e,cfg,baseline[1],current)
        old_meta={k:metadata(d,k,v) for k,v in old.items()}
        need(all(current[k][1].get('Image')==v[3] and v[3] for k,v in old_meta.items()),'running image ID is inconsistent')
        need(all(v[:3]==(proof_version,proof_epoch,proof_git) for v in old_meta.values()),
             'installed image labels contradict the signed release')
        need(all(v[1]==epoch for v in old_meta.values()),'unknown/incompatible schema epoch or release identity')
        vols=physical_volumes(d,e,current)
        confirm_volumes(d,e,vols,current)
        probe='worker' if e['worker_enabled'] else 'proxy'
        d.cli('exec',current['kaponir'][0],'/usr/local/bin/python3','-I','-c',LAYOUT_PROBE,probe,
              purpose='Check backed-up vault and worker storage layout',timeout=12)
        if old==targets:
            need((version,epoch,git)==(proof_version,proof_epoch,proof_git),'release identity changed for installed pins')
            health(d,e,old,targets,targets,old_meta,vols,cfg,baseline)
            return {'status':'already_current','version':version,'project':e['project']}
        previous=next(iter(old_meta.values()))[0]
        need(tuple(map(int,previous.split('.')))<tuple(map(int,version.split('.'))),'equal or older release with different pins refused')
        data=Path(e['compose_file']);old_file=private_read(data,'compose file')
        old_enroll=private_read(path,'enrollment',True)
        desired=rewritten(old_file,old,targets)
        old_hash=hashlib.sha256(old_file).hexdigest()
        new_hash=hashlib.sha256(desired).hexdigest()
        need(e['compose_sha256']==old_hash,'descriptor has drifted')
        new_e=dict(e,compose_sha256=new_hash)
        candidate_cfg=with_images(cfg,targets)
        candidate=freeze(d,e,candidate_cfg,targets)
        # Old and new plans are fully made before this first mutating Docker call.
        # The old service cannot be treated as a good rollback target without
        # successful authenticated loopback HTTP health checks for both roles.
        health(d,e,old,targets,old,old_meta,vols,cfg,baseline)
        pull_images(d,targets)
        new_meta={k:metadata(d,k,v) for k,v in targets.items()}
        need(all(v[:3]==(version,epoch,git) for v in new_meta.values()),'unknown/incompatible schema epoch or release identity')
        need(load_enrollment(str(path))==e and preflight(d,e,targets)==pre,'registered Compose inputs or runtime changed')
        health(d,e,old,targets,old,old_meta,vols,cfg,baseline)
        token=secrets.token_hex(8)
        txn=state/token;txn.mkdir(mode=0o700)
        write_atom(txn/'compose.before',old_file)
        write_atom(txn/'enrollment.before',old_enroll)
        receipt={'project':e['project'],'transaction':token,'old_fingerprint':old_hash,
                 'new_fingerprint':new_hash,'from':previous,'to':version,'phase':'stopping',
                 'old_images':old,'new_images':targets,
                 'backup_names':{k:e['project']+'-backup-'+token+'-'+kind for k,kind in vols.items()}}
        emit_state(marker,receipt)
        mode=stat.S_IMODE(data.stat().st_mode)
        started_new=False
        def phase(p):
            receipt['phase']=p;emit_state(marker,receipt)
        def still_stopped():
            again=project_snapshot(d,e,targets,old,targets)
            need(all(not x[1]['State']['Running'] and x[0]==current[k][0] for k,x in again.items()),
                 'writers changed during backup')
            confirm_volumes(d,e,vols,again)
        try:
            confirm_volumes(d,e,vols,project_snapshot(d,e,targets,old,targets))
            quiesce(d,e,{r:v[0] for r,v in current.items()},targets,old,targets)
            phase('stopped')
            snaps=snapshots(d,e,vols,old['kaponir'],token,still_stopped)
            # Revalidate before replacing the descriptor and before starting new writers.
            still_stopped()
            need(load_enrollment(str(path))==e,'operator changed enrollment during backup')
            phase('backup_verified')
            still_stopped()
            phase('recreating');started_new=True
            recreate(d,targets,candidate)
            health(d,e,old,targets,targets,new_meta,vols,candidate_cfg,candidate)
            need(load_enrollment(str(path))==e and private_read(path,'enrollment',True)==old_enroll
                 and render(d)==cfg,'operator modified active configuration')
            write_atom(data,desired,mode)
            need(render(d)==candidate_cfg,'enrolled Compose file does not match verified frozen deployment')
            emit_state(path,new_e)
            need(load_enrollment(str(path))==new_e,'new enrollment failed verification')
            if getattr(d, 'compose_launcher', False):
                d.publish_pins(targets)
            phase('activated');emit_state(txn/'result.json',receipt)
        except BaseException as failure:
            # Roll back executable pins only, never overwrite post-upgrade data from a snapshot.
            # Fail closed if the operator or another process has changed project ownership/config.
            try:
                rows=project_snapshot(d,e,targets,old,targets,allow_missing=True)
                need(private_read(data,'compose file') in (old_file,desired) and
                     strict_json(private_read(path,'enrollment',True)) in (e,new_e),'manual change; unsafe to roll back')
                need(render(d) in (cfg,dict(cfg,services={k:(dict(v,image=targets[k]) if k in targets else v)
                                                          for k,v in cfg['services'].items()})),'rendered config drift')
                write_atom(data,old_file,mode);write_atom(path,old_enroll)
                if started_new:
                    rollback_quiesce(d,e,vols,old,targets,old_meta,new_meta)
                    recreate(d,targets,baseline)
                else:
                    need(set(rows)==set(current) and all(rows[k][0]==v[0] for k,v in current.items()),'original services replaced')
                    for role in ('kaponir','worker'):
                        if role in rows and not rows[role][1]['State']['Running']:
                            confirm_volumes(d,e,vols,project_snapshot(d,e,targets,old,targets))
                            d.cli('container','start',rows[role][0],purpose='Restart original enrolled container',timeout=45)
                health(d,e,old,targets,old,old_meta,vols,cfg,baseline)
                if getattr(d, 'compose_launcher', False):
                    d.restore_pins()
                phase('rolled_back');emit_state(txn/'result.json',receipt);marker.unlink();sync_dir(state)
            except BaseException:
                raise Refusal('STOP: rollback not verified; retained pending.json and private snapshots for manual recovery') from None
            raise RolledBack('update failed; previous release is healthy again; data was not overwritten') from failure
        marker.unlink();sync_dir(state)
        return {'status':'activated','project':e['project'],'version':version,'previous':previous,'backups':snaps}
    finally:os.close(fd)



def main(argv=None):
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--enrollment",required=True)
    p.add_argument("--version",required=True)
    p.add_argument("--proxy",required=True)
    p.add_argument("--worker")
    p.add_argument("--pull",action="store_true",help="stage images; never activate them")
    p.add_argument("--activate",action="store_true",help="activate verified newer release after quiesced backups")
    p.add_argument("--data-compat",type=int)
    p.add_argument("--git-sha")
    p.add_argument("--docker-bin",default=str(DOCKER))
    p.add_argument("--old-version")
    p.add_argument("--old-data-compat",type=int)
    p.add_argument("--old-git-sha")
    p.add_argument("--old-proxy")
    p.add_argument("--old-worker")
    a=p.parse_args(argv)
    try:
        need(not (Path("/.dockerenv").exists() or Path("/run/.containerenv").exists()),
             "run on the operator host, never in the Community container")
        need(len(a.version)<=40 and VERSION.fullmatch(a.version), "stable semantic release required")
        if a.activate:
            need(sys.argv[0]=='-c','use kaponir update for signed release verification')
            owner_directory(absolute(a.enrollment,'enrollment').parent,'enrollment parent')
            need(not (safe_state_dir(a.enrollment)/'pending.json').exists(),'unfinished transaction; consult pending.json before retry')
        e=load_enrollment(a.enrollment)
        targets={"kaponir":image("kaponir",a.proxy)}
        if a.worker: targets["worker"]=image("worker",a.worker)
        if a.activate:
            need(a.pull and type(a.data_compat) is int and a.data_compat>0 and SHA1.fullmatch(a.git_sha or ''),'verified release metadata missing')
            need(a.old_version and VERSION.fullmatch(a.old_version) and a.old_data_compat and
                 SHA1.fullmatch(a.old_git_sha or ''),'signed installed release metadata missing')
            old={"kaponir":image("kaponir",a.old_proxy)}
            if a.old_worker:old["worker"]=image("worker",a.old_worker)
            result=activate(Docker(e,a.docker_bin),e,a.enrollment,a.version,targets,a.data_compat,a.git_sha,
                            (a.old_version,a.old_data_compat,a.old_git_sha,old))
        else:
            result=stage(Docker(e,a.docker_bin),e,a.version,targets,a.pull)
        print(json.dumps(result,sort_keys=True))
    except Refusal as exc:
        if isinstance(exc, RolledBack):
            print(json.dumps({'status': 'rolled_back'}))
        print(f"Community Compose update refused: {exc}",file=sys.stderr)
        return 2
    except (OSError,ValueError,TypeError,KeyError,AttributeError,subprocess.SubprocessError):
        print("Community Compose update refused: invalid local state or unavailable engine",file=sys.stderr)
        return 2
    return 0

if __name__=="__main__":
    sys.exit(main())
