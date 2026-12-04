import copy
import hashlib
import importlib.util
import json
from pathlib import Path
import tempfile
import unittest

spec = importlib.util.spec_from_file_location(
    "host_compose", Path(__file__).resolve().parents[1] / "scripts/community-compose-update.py"
)
update = importlib.util.module_from_spec(spec)
spec.loader.exec_module(update)


class Fixture:
    def __init__(self, worker=True):
        self.e = dict(project="kp", directory="/test", compose_file="/test/compose.yaml",
                      data_volume="kp_data", worker_enabled=worker)
        roles = ["kaponir", "worker"] if worker else ["kaponir"]
        self.target = {r: update.IMAGE_PREFIX[r] + "a" * 64 for r in roles}
        self.config = dict(name="kp", services={}, volumes={"data": {"name": "kp_data"}})
        self.volume = dict(Name="kp_data", Driver="local", Options=None,
                           Labels={"com.docker.compose.project":"kp","com.docker.compose.volume":"data"})
        self.live = {}
        for role, cid in zip(roles, ["1" * 64, "2" * 64]):
            old = update.IMAGE_PREFIX[role] + "b" * 64
            self.config["services"][role] = dict(image=old, volumes=[dict(
                type="volume", source="data", target="/data")])
            self.live[cid] = dict(Config=dict(Image=old, Labels={
                "com.docker.compose.project": "kp",
                "com.docker.compose.project.config_files": "/test/compose.yaml",
                "com.docker.compose.project.working_dir": "/test",
                "com.docker.compose.service": role,
                update.CONFIG_HASH: self.service_hash(self.config["services"][role]),
            }), Mounts=[dict(Destination="/data", Type="volume", Name="kp_data", RW=True)],
                State=dict(Running=True))
        self.volume_users = set(self.live)
        self.calls = []
        self.bad_digest = self.bad_vault = self.replace_container = False

    @staticmethod
    def service_hash(service):
        # Fake peer oracle only; acceptance against real Compose uses its
        # config --hash and daemon-created labels, never this implementation.
        return hashlib.sha256(json.dumps(service,sort_keys=True).encode()).hexdigest()

    def frozen(self,payload,*args,**kwargs):
        cfg=json.loads(payload)
        if args==("config","--format","json"):return json.dumps(cfg).encode()
        if args==("config","--hash=*"):
            return "".join(f"{k} {self.service_hash(v)}\n" for k,v in sorted(cfg["services"].items())).encode()
        raise AssertionError(args)

    def project_inventory(self):
        return "\n".join(self.live).encode()

    def compose(self, *args, **kwargs):
        self.calls.append(("compose", *args))
        if args == ("config","--format","json"):
            return json.dumps(self.config).encode()
        if args == ("ps","--all","--quiet","--no-trunc"):
            return "\n".join(self.live).encode()
        raise AssertionError(args)

    def cli(self, *args, **kwargs):
        self.calls.append(args)
        match args:
            case ("volume", "inspect", "kp_data"):
                return json.dumps([self.volume]).encode()
            case ("ps", "--all", "--quiet", "--no-trunc", "--filter", "volume=kp_data"):
                return "\n".join(self.volume_users).encode()
            case ("container", "inspect", cid):
                return json.dumps([self.live[cid]]).encode()
            case ("exec", _, "/bin/sh", "-c", check) if check == update.MOUNT_CHECK:
                if self.bad_vault:
                    raise update.Refusal("vault unavailable")
            case ("image", "pull", "--quiet", ref) if ref in self.target.values():
                if self.replace_container and "1" * 64 in self.live:
                    self.live["3" * 64] = self.live.pop("1" * 64)
                    self.volume_users = set(self.live)
            case ("image", "inspect", ref):
                return json.dumps([{"RepoDigests": [] if self.bad_digest else [ref]}]).encode()
            case _:
                raise AssertionError(args)
        return b""

    def run(self, pull=False):
        return update.stage(self, self.e, "1.2.3", self.target, pull)


class ComposeTests(unittest.TestCase):
    def assert_no_pull(self, f):
        self.assertFalse(any(c[:2] == ("image", "pull") for c in f.calls))

    def test_plan_is_read_only(self):
        f = Fixture()
        self.assertEqual(f.run()["status"], "plan_only")
        self.assert_no_pull(f)

    def test_stage_only_fixed_immutable_images(self):
        f = Fixture()
        before = copy.deepcopy((f.config, f.live, f.volume))
        plan = f.run(True)
        self.assertEqual(plan["status"], "staged_not_applied")
        self.assertEqual(plan["image_refs"], f.target)
        self.assertNotIn("_container_ids", plan)
        self.assertEqual(before, (f.config, f.live, f.volume))
        self.assertEqual([c[-1] for c in f.calls if c[:2] == ("image", "pull")], list(f.target.values()))

    def test_proxy_only(self):
        self.assertEqual(Fixture(False).run()["services"], ["kaponir"])

    def test_extra_volume_consumer(self):
        f = Fixture()
        f.volume_users.add("3" * 64)
        with self.assertRaisesRegex(update.Refusal, "unexpected containers"):
            f.run(True)
        self.assert_no_pull(f)

    def test_source_build_is_refused(self):
        f = Fixture()
        f.config["services"]["kaponir"]["build"] = "."
        with self.assertRaisesRegex(update.Refusal, "image-only"):
            f.run(True)
        self.assert_no_pull(f)

    def test_manifest_worker_mismatch(self):
        f = Fixture()
        del f.target["worker"]
        with self.assertRaisesRegex(update.Refusal, "worker mode"):
            f.run(True)
        self.assert_no_pull(f)

    def test_wrong_live_volume(self):
        f = Fixture()
        next(iter(f.live.values()))["Mounts"][0]["Name"] = "elsewhere"
        with self.assertRaisesRegex(update.Refusal, "attachment"):
            f.run(True)
        self.assert_no_pull(f)

    def test_wrong_registry_and_mutable_tag(self):
        for ref in ("other.example/miqonee/kaponir-proxy@sha256:" + "a"*64,
                    "ghcr.io/miqonee/kaponir-proxy:latest"):
            with self.assertRaises(update.Refusal):
                update.image("kaponir", ref)

    def test_changed_registered_model_mount_is_not_equivalent(self):
        f=Fixture()
        f.config['volumes']['models']={'name':'kp_models'}
        worker=f.config['services']['worker']
        mount=dict(type='volume',source='models',target='/models')
        worker['volumes'].append(mount)
        for row in f.live.values():
            lab=row['Config']['Labels']
            if lab.get('com.docker.compose.service')=='worker':
                lab[update.CONFIG_HASH]=f.service_hash(worker)
                row['Mounts'].append(dict(Type='volume',Destination='/models',Name='kp_models',RW=True))
        worker['volumes'].remove(mount)
        with self.assertRaisesRegex(update.Refusal,'differs from the running'):f.run(True)
        self.assert_no_pull(f)

    def test_compose_2403_implicit_default_bridge_roundtrips(self):
        f=Fixture()
        # This is the default network shape captured from stock Compose
        # 2.40.3 by the independent reviewer; only the fixture name changes.
        f.config['networks']={'default':{'name':'kp_default','ipam':{}}}
        payload,hashes=update.freeze(f,f.e,f.config,f.target)
        self.assertEqual(json.loads(payload)['networks'],f.config['networks'])
        self.assertEqual(set(hashes),set(f.target))
        self.assertEqual(f.run(True)['status'],'staged_not_applied')

    def test_explicit_ipam_and_external_network_are_still_refused(self):
        bad_networks=[
            {'name':'kp_default','ipam':{'config':[{'subnet':'192.0.2.0/24'}]}},
            {'name':'kp_default','ipam':{'driver':'other'}},
            {'name':'kp_default','ipam':{'config':[]}},
            {'name':'kp_default','ipam':[]},
            {'name':'kp_default','ipam':None},
            {'name':'kp_default','ipam':{},'external':True},
            {'name':'kp_default','ipam':{},'driver':'overlay'},
            {'name':'not-kp_default','ipam':{}},
        ]
        for network in bad_networks:
            with self.subTest(network=network):
                f=Fixture()
                f.config['networks']={'default':network}
                with self.assertRaisesRegex(update.Refusal,'unsupported hand-managed network'):f.run(True)
                self.assert_no_pull(f)

    def test_digest_absent_after_pull(self):
        f = Fixture()
        f.bad_digest = True
        with self.assertRaisesRegex(update.Refusal, "no requested digest"):
            f.run(True)

    def test_stage_does_not_execute_old_image(self):
        f=Fixture()
        f.bad_vault=True
        self.assertEqual(f.run(True)['status'],'staged_not_applied')
        self.assertFalse(any(c[0]=='exec' for c in f.calls))

    def test_recreated_during_stage(self):
        f = Fixture()
        f.replace_container = True
        with self.assertRaisesRegex(update.Refusal, "project changed"):
            f.run(True)

    def test_enrollment_matches_digest_and_refuses_symlink_or_public_secret(self):
        with tempfile.TemporaryDirectory() as d:
            base = Path(d).resolve()
            compose = base / "compose.yaml"
            env = base / ".env"
            src = base / "enrollment.json"
            compose.write_text("test data")
            env.write_text("KAPONIR_API_TOKEN=fixture")
            env.chmod(0o600)
            def dig(path):
                return hashlib.sha256(path.read_bytes()).hexdigest()
            e = dict(schema=1, project="kp", directory=str(base), compose_file=str(compose),
                     compose_sha256=dig(compose), env_file=str(env), env_sha256=dig(env),
                     data_volume="kp_data", worker_enabled=True)
            src.write_text(json.dumps(e))
            src.chmod(0o600)
            self.assertEqual(update.load_enrollment(str(src)), e)
            env.chmod(0o644)
            with self.assertRaisesRegex(update.Refusal, "permissions"):
                update.load_enrollment(str(src))
            env.chmod(0o600)
            alias = base / "alias"
            alias.symlink_to(src)
            with self.assertRaisesRegex(update.Refusal, "symlinks"):
                update.load_enrollment(str(alias))
            compose.write_text("edited")
            with self.assertRaisesRegex(update.Refusal, "digest mismatch"):
                update.load_enrollment(str(src))


if __name__ == "__main__":
    unittest.main()
