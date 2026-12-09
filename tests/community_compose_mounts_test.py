"""Portable public Compose plus the private updater's mount and pin contract."""
import importlib.util
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]


def load(name, path):
    spec = importlib.util.spec_from_file_location(name, ROOT / path)
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


compose = load("community_compose", "scripts/community-compose-update.py")
load("host_agent", "scripts/community-update-agent.py")
agent = load("managed_agent", "deploy/managed/agent.py")


class MountContract(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        for name in ("compose.yaml", "compose.community.yaml", "compose.source.yaml",
                     "deploy/managed/project.yaml"):
            dst = self.root / name
            dst.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(ROOT / name, dst)
        (self.root / "deploy/managed/pins").mkdir()
        (self.root / "documents").mkdir()
        self.env = {k: v for k, v in os.environ.items()
                    if not k.startswith(("KAPONIR_", "COMPOSE_"))}
        self.env["KAPONIR_API_TOKEN"] = "fixture-token"

    def config(self, *args, raw=False, env=None):
        flags = ["--no-interpolate", "--no-path-resolution", "--no-normalize"] if raw else []
        return json.loads(subprocess.check_output(
            ["docker", "compose", "-p", "portable-fixture", *args, "config", *flags,
             "--format", "json"], cwd=self.root, env=env or self.env))

    def mounts(self, cfg, role):
        return {m["target"]: m for m in cfg["services"][role]["volumes"]}

    def test_flattened_public_sources(self):
        for name in ("compose.yaml", "compose.community.yaml", "compose.source.yaml"):
            with self.subTest(name=name):
                model = self.config("-f", name, raw=True)
                self.assertNotIn("include", model)
                for svc in model["services"].values():
                    for mount in svc.get("volumes", []):
                        if isinstance(mount, str):
                            fields = mount.split(":")[:2]
                        else:
                            fields = [mount.get("source", ""), mount["target"]]
                        for value in fields:
                            for forbidden in ("$", "`", "|", "&", ";", "\n", "\r", "\t", "<", ">"):
                                self.assertNotIn(forbidden, value)

    def test_default_mounts(self):
        model = self.config("-f", "compose.yaml")
        for role in ("worker", "update-agent"):
            m = self.mounts(model, role)["/inputs"]
            self.assertEqual(m["type"], "bind")
            self.assertEqual(m["source"], str(self.root / "documents"))
            self.assertTrue(m["read_only"])
        socket = self.mounts(model, "update-agent")["/var/run/docker.sock"]
        self.assertEqual(socket["source"], "/var/run/docker.sock")
        # Compose omits false-valued fields from its normalized JSON output.
        self.assertIs(socket.get("bind", {}).get("create_host_path", False), False)
        # Also require the explicit setting before normalization so a missing
        # option cannot accidentally pass the check above.
        raw = self.config("-f", "compose.yaml", raw=True)
        raw_socket = next(m for m in raw["services"]["update-agent"]["volumes"]
                          if isinstance(m, dict) and m["target"] == "/var/run/docker.sock")
        self.assertIs(raw_socket["bind"]["create_host_path"], False)
        for role in ("worker", "kaponir"):
            self.assertNotIn("/var/run/docker.sock", self.mounts(model, role))
        self.assertEqual(set(model["volumes"]), {"kaponir-data", "kaponir-models", "updater-state"})

    def test_literal_overrides_and_private_renderer(self):
        custom = self.root / "custom documents"
        custom.mkdir()
        socket = "/run/user/1000/docker.sock"
        input_mount = dict(type="bind", source=str(custom), target="/inputs", read_only=True)
        (self.root / "compose.override.yaml").write_text(json.dumps({"services": {
            "worker": {"volumes": [input_mount]},
            "update-agent": {"volumes": [input_mount, dict(type="bind", source=socket,
                target="/var/run/docker.sock", bind={"create_host_path": False})]}}}))
        model = self.config("-f", "compose.yaml", "-f", "compose.override.yaml")
        for role in ("worker", "update-agent"):
            self.assertEqual(self.mounts(model, role)["/inputs"]["source"], str(custom))
            self.assertTrue(self.mounts(model, role)["/inputs"]["read_only"])
        self.assertEqual(self.mounts(model, "update-agent")["/var/run/docker.sock"]["source"], socket)
        template = (self.root / "compose.community.yaml").read_bytes()
        refs = {role: compose.IMAGE_PREFIX[role] + "a" * 64 for role in agent.ROLES}
        (self.root / "private.yaml").write_bytes(agent.descriptor(template, refs))
        private = self.config("-f", "private.yaml", env={**self.env, "KAPONIR_INPUT_DIR": str(custom)})
        self.assertEqual(self.mounts(private, "worker")["/inputs"]["source"], str(custom))
        self.assertTrue(self.mounts(private, "worker")["/inputs"]["read_only"])
        self.assertEqual(private["services"]["worker"]["image"], refs["worker"])
        with self.assertRaises(compose.Refusal):
            agent.descriptor(template.replace(b"source: ./documents", b"source: /other"), refs)

    def test_prefixed_volume_keys_render_without_renaming_storage(self):
        project = "portable-fixture"
        template = (self.root / "compose.community.yaml").read_bytes()
        refs = {role: compose.IMAGE_PREFIX[role] + "a" * 64 for role in agent.ROLES}
        for data_key in ("kaponir-data", project + "_kaponir-data"):
            for models_key in ("kaponir-models", project + "_kaponir-models"):
                keys = {"kaponir-data": data_key, "kaponir-models": models_key}
                with self.subTest(keys=keys):
                    (self.root / "private.yaml").write_bytes(
                        agent.descriptor(template, refs, keys, project))
                    model = self.config("-f", "private.yaml", env={
                        **self.env, "KAPONIR_INPUT_DIR": str(self.root / "documents")})
                    for role in ("kaponir", "worker"):
                        self.assertEqual(self.mounts(model, role)["/data"]["source"], data_key)
                    self.assertEqual(self.mounts(model, "worker")["/models"]["source"], models_key)
                    self.assertEqual(model["volumes"][data_key]["name"], project + "_kaponir-data")
                    self.assertEqual(model["volumes"][models_key]["name"], project + "_kaponir-models")
        with self.assertRaises(compose.Refusal):
            agent.descriptor(template, refs, {"kaponir-data": "foreign", "kaponir-models": "kaponir-models"}, project)

    def test_volume_key_discovery_rejects_foreign_or_nonlocal_storage(self):
        project = "portable-fixture"
        for prefixed in (False, True):
            rows = {project + "_" + key: {"Name": project + "_" + key,
                "Driver": "local", "Options": None, "Labels": {
                    agent.LABEL + "project": project,
                    agent.LABEL + "volume": project + "_" + key if prefixed else key}}
                    for key in agent.VOLUME_ROLES}
            expected = {key: project + "_" + key if prefixed else key for key in agent.VOLUME_ROLES}
            with patch.object(compose, "inspect_one", side_effect=lambda d, cmd, name: rows[name]):
                self.assertEqual(agent.discover_volume_keys(None, project), expected)
                data = rows[project + "_kaponir-data"]
                for key, bad in (("Name", "foreign"), ("Driver", "nfs"), ("Options", {"device": "/elsewhere"}),
                                 ("Labels", {agent.LABEL + "project": "foreign", agent.LABEL + "volume": "kaponir-data"}),
                                 ("Labels", {agent.LABEL + "project": project, agent.LABEL + "volume": "foreign"})):
                    with self.subTest(key=key, bad=bad), patch.dict(data, {key: bad}):
                        with self.assertRaises(compose.Refusal):
                            agent.discover_volume_keys(None, project)

    def test_runtime_topology_cannot_drop_networks_or_labels(self):
        project = "portable-fixture"
        d = agent.ManagedDocker.__new__(agent.ManagedDocker)
        d.e = {"project": project}
        network = project + "_default"
        d.controller = {"NetworkSettings": {"Networks": {network: {"NetworkID": "fixture-id"}}}}
        image_labels = {"org.opencontainers.image.version": "1.0.5"}
        ref = compose.IMAGE_PREFIX["kaponir"] + "a" * 64
        row = {"Image": "sha256:" + "b" * 64, "Config": {"Image": ref, "Labels": {
            **image_labels, agent.LABEL + "service": "kaponir"}},
            "NetworkSettings": {"Networks": {network: {"NetworkID": "fixture-id"}}}}
        image = {"Id": row["Image"], "Config": {"Labels": image_labels}}
        with patch.object(compose, "inspect_one", return_value=image):
            d.verify_topology("kaponir", row)
            with patch.dict(row["NetworkSettings"]["Networks"], {"extra": {"NetworkID": "other"}}):
                with self.assertRaisesRegex(compose.Refusal, "network topology"):
                    d.verify_topology("kaponir", row)
            with patch.dict(row["NetworkSettings"]["Networks"][network], {"NetworkID": "other"}):
                with self.assertRaisesRegex(compose.Refusal, "network IDs"):
                    d.verify_topology("kaponir", row)
            with patch.dict(row["Config"]["Labels"], {"router.fixture": "external"}):
                with self.assertRaisesRegex(compose.Refusal, "runtime labels"):
                    d.verify_topology("kaponir", row)

    def test_reenrollment_does_not_accept_stale_external_pins(self):
        baseline = {role: compose.IMAGE_PREFIX[role] + "a" * 64 for role in agent.ROLES}
        newer = {role: compose.IMAGE_PREFIX[role] + "b" * 64 for role in agent.ROLES}
        with patch.object(agent, "baseline_refs", return_value=baseline):
            with patch.object(agent, "read_pins", return_value=None):
                agent.verify_checkout_pins(baseline, None)
                agent.verify_checkout_pins(baseline, baseline)
                with self.assertRaises(compose.Refusal):
                    agent.verify_checkout_pins(baseline, newer)
                with self.assertRaises(compose.Refusal):
                    agent.verify_checkout_pins(newer, None)
            with patch.object(agent, "read_pins", return_value=agent.pins_bytes(newer)):
                agent.verify_checkout_pins(newer, newer)
                with self.assertRaises(compose.Refusal):
                    agent.verify_checkout_pins(baseline, newer)


if __name__ == "__main__":
    unittest.main()
