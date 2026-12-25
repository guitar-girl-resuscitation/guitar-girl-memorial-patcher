#!/usr/bin/env python3
"""Updater contracts and real subprocess cutover/rollback on a local test port.

The fixture is our own tiny worker, not an APK patching acceptance substitute.
No GitHub writes, signing secrets, game data or installed applications are used.
"""
import hashlib
import io
import importlib.util
import json
import os
from pathlib import Path
import socket
import sys
import tempfile
import unittest
from unittest.mock import patch
import zipfile

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("managed", ROOT / "deploy/run_managed.py")
m = importlib.util.module_from_spec(spec)
spec.loader.exec_module(m)

WORKER = r'''
import json, os
from pathlib import Path
from http.server import BaseHTTPRequestHandler, HTTPServer
c = json.loads(Path(os.environ["GGFM_PATCHER_CONFIG"]).read_text())
if os.environ.get("GGFM_PREPARE_ONLY"):
    if c.get("bad_prebuild"): raise SystemExit(17)
    Path(c["output"]).write_text(str(c["revision"]))
    raise SystemExit(0)
if c.get("bad_health"): raise SystemExit(18)
class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        body = json.dumps({"ok": True, "androidVersion": {"revision": c["revision"]}}).encode()
        self.send_response(200); self.end_headers(); self.wfile.write(body)
    def log_message(self, *args): pass
host, port = c["listen"].split(":")
HTTPServer((host, int(port)), Handler).serve_forever()
'''


class RetentionTests(unittest.TestCase):
    def test_rotation_grace_shared_keys_and_operator_files(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            cache = root / "cache"
            cache.mkdir()
            for name in ("artifacts", "sources", "python", "generations"):
                (root / name).mkdir()
            identity = {"applicationId": "org.example.game", "origin": "https://example.org", "signer": "AB"*32}
            base = {"cacheRoot": str(cache)}
            state = {"counter": 5, "identity": identity}
            def generation(i):
                directory = root / "artifacts" / (str(i)*64)
                directory.mkdir()
                binary = directory / "worker"
                binary.touch()
                (directory / "release.zip").touch()
                config = root / "generations" / f"{i}.json"
                config.write_text("{}")
                return dict(revision=i, binary=str(binary), config=str(config))
            def package(i, name, origin=None):
                path = cache / (name*64 + ".xapk")
                apk = io.BytesIO()
                code = 800000+i
                with zipfile.ZipFile(apk, "w") as inner:
                    inner.writestr("assets/ggfm/update-source.json", json.dumps({
                        "schema": 1, "origin": origin or identity["origin"], "applicationId":identity["applicationId"],
                        "signerSha256":identity["signer"], "versionCode":code}))
                if i in (2, 4):
                    path = path.with_suffix(".apk")
                    path.write_bytes(apk.getvalue())
                    path.with_suffix(".sha256").write_text(name*64)
                    return path
                with zipfile.ZipFile(path, "w") as outer:
                    outer.writestr("manifest.json", json.dumps({"package_name":identity["applicationId"],
                        "version_name":f"8.0.0-memorial.{i}", "version_code":str(code)}))
                    outer.writestr(identity["applicationId"] + ".apk", apk.getvalue())
                path.with_suffix(".sha256").write_text(name*64)
                return path
            generations = [generation(i) for i in range(1,6)]
            shared = root / "sources" / ("a"*40)
            (shared / ".git").mkdir(parents=True)
            Path(generations[3]["config"]).write_text(json.dumps({"patchRoot": str(shared)}))
            if sys.platform == "linux":
                (Path(generations[1]["binary"]).parent / "linked-checkout").symlink_to(shared, target_is_directory=True)
            packages = [package(i,str(i)) for i in range(1,6)]
            foreign = package(1, "A", "https://someone-else.example")
            operator = package(1, "B")
            base["prebuilt"] = {"operatorSourceXapk":str(operator)}
            state.update(active=generations[3], previous=generations[2])
            key = cache / ("1"*64 + ".edge-key")
            key.touch()
            packages[2].with_suffix(".sha256").write_text("1"*64)
            unknown = root / "artifacts" / ("f"*64)
            unknown.mkdir()
            def sweep(t):
                m.prune_managed(root,base,state,[generations[0]["binary"]],t)
            sweep(100)
            self.assertTrue(all(p.exists() for p in packages))
            # New active and rollback after a restart; formerly pending revision 5 is now live.
            state.update(active=generations[4], previous=generations[3])
            sweep(100+m.RETENTION_GRACE)
            self.assertFalse(packages[0].exists())
            self.assertFalse(packages[1].exists())
            self.assertTrue(all(p.exists() for p in packages[2:]))
            self.assertTrue(key.is_file())
            sweep(100+2*m.RETENTION_GRACE)
            self.assertFalse(packages[2].exists())
            self.assertFalse(key.exists())
            self.assertTrue(all(p.exists() for p in packages[3:]))
            self.assertTrue(unknown.is_dir() and foreign.is_file() and operator.is_file())
            self.assertTrue(Path(generations[0]["binary"]).is_file())
            self.assertFalse(Path(generations[1]["binary"]).parent.exists())
            self.assertTrue(Path(generations[3]["binary"]).is_file())
            self.assertTrue(Path(generations[4]["config"]).is_file())
            self.assertTrue((shared / ".git").is_dir())


class ArchiveTests(unittest.TestCase):
    def test_private_presence_overlay_is_optional_and_verified(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            config = root / "patcher.json"
            base = {"applicationId": "preserved"}
            self.assertIs(m.load_discord_overlay(config, base), base)
            bundle = root / "sdk"
            bundle.mkdir()
            names = ["classes.dex", "notices.txt"]
            for abi in ("armeabi-v7a", "arm64-v8a"):
                (bundle / abi).mkdir()
                names.extend([abi + "/libggfm_discord.so", abi + "/libdiscord_partner_sdk.so"])
            for name in names:
                (bundle / name).write_bytes(name.encode())
            item = {"directory": "sdk", "applicationId": "1111111111111111111",
                    "sha256": {name: m.digest(bundle / name) for name in names}}
            (root / "discord.json").write_text(json.dumps({"discord": item}))
            loaded = m.load_discord_overlay(config, base)
            self.assertEqual(loaded["applicationId"], "preserved")
            self.assertEqual(Path(loaded["discord"]["directory"]), bundle.resolve())
            self.assertNotIn("discord", base)
            (bundle / "classes.dex").write_bytes(b"wrong")
            with self.assertRaises(ValueError):
                m.load_discord_overlay(config, base)

    def test_additive_native_overlay_preserves_operator_config_and_rejects_unknown_input(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            config = root / "patcher.json"
            base = {"applicationId": "unchanged", "signing": {"fingerprint": "unchanged"}}
            config.write_text(json.dumps(base))
            self.assertEqual(m.load_native_overlay(config, base), base)
            split = root / "armv7.apk"
            split.write_bytes(b"synthetic test only")
            expected = "49848F553811A72379385A90CCC7CB3BBB0622FD39D13AAA757C1319071C69E6"
            descriptor = root / "native-armv7.json"
            descriptor.write_text(json.dumps({"schema": 1, "splitFile": split.name, "sha256": expected}))
            with self.assertRaises(ValueError):
                m.load_native_overlay(config, base)
            with patch.object(m, "digest", return_value=expected), patch.object(m, "runtime_profile", return_value=("arm64-v8a", "", "")):
                result = m.load_native_overlay(config, base)
                self.assertEqual(result["universalArmv7Source"], str(split.resolve()))
            self.assertNotIn("universalArmv7Source", base)
            self.assertEqual(json.loads(config.read_text()), base)
            descriptor.write_text(json.dumps({"schema": 1, "splitFile": "../not-private.apk", "sha256": expected}))
            with self.assertRaises((ValueError, FileNotFoundError)):
                m.load_native_overlay(config, base)

    def test_universal_capability_does_not_assume_legacy_worker_support(self):
        import subprocess
        for payload, expected in [('{"lanProxy":true}', False), ('{"universalArm":true}', True), ('invalid', False)]:
            with patch.object(m.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, payload, "")):
                self.assertEqual(m.supports_universal_arm(Path("fixture")), expected)

    def test_android_profile_selection_is_explicit_and_fail_closed(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "compatibility.json"
            base = {"compatibilityManifest": str(path)}
            for abi, kind, name in [("arm64-v8a", "patch-android-arm64", "8.0.0.json"),
                                    ("armeabi-v7a", "patch-android-armv7", "8.0.0-armv7.json")]:
                path.write_text(json.dumps({"source": {"abi": abi}}))
                self.assertEqual(m.runtime_profile(base), (abi, kind, name))
            path.write_text('{"source":{"abi":"x86"}}')
            with self.assertRaises(ValueError):
                m.runtime_profile(base)
            path.write_text('{"source":{}}')
            self.assertEqual(m.runtime_profile(base)[0], "arm64-v8a")

    def test_old_worker_capability_rejected_without_starting_service(self):
        import subprocess
        with patch.object(m.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, '{"lanProxy":true}', "")) as run:
            self.assertTrue(m.supports_lan_proxy(Path("worker")))
            self.assertNotIn("GGFM_PATCHER_CONFIG", run.call_args.kwargs["env"])
        with patch.object(m.subprocess, "run", side_effect=subprocess.CalledProcessError(1, [])):
            self.assertFalse(m.supports_lan_proxy(Path("old-worker")))

    def test_network_overlay_preserves_generation_identity(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            path = root / "17.json"
            original = {"listen": "127.0.0.1:19078", "deploymentRevision": 17,
                        "applicationId": "original", "security": {"publicOrigin": "https://example.org"}}
            path.write_text(json.dumps(original))
            base = {"listen": "0.0.0.0:19078", "deploymentRevision": 15,
                    "security": {"allowLanProxy": True, "trustedProxies": ["10.0.0.1/32"]}}
            result = m.inherit_network(base, {"config": str(path), "binary": "worker17", "revision": 17}, root)
            loaded = json.loads(Path(result["config"]).read_text())
            self.assertEqual(json.loads(path.read_text()), original)
            self.assertEqual(loaded["listen"], base["listen"])
            self.assertEqual(loaded["deploymentRevision"], 17)
            self.assertEqual(loaded["applicationId"], "original")
            self.assertEqual(result["binary"], "worker17")
            self.assertTrue(loaded["security"]["allowLanProxy"])
            self.assertEqual(loaded["security"]["publicOrigin"], "https://example.org")

    def test_health_uses_connectable_loopback_for_wildcards(self):
        self.assertEqual(m.health_url("0.0.0.0:19078"), "http://127.0.0.1:19078/healthz")
        self.assertEqual(m.health_url("[::]:19078"), "http://[::1]:19078/healthz")
        self.assertEqual(m.health_url("10.0.100.8:19078"), "http://10.0.100.8:19078/healthz")

    def test_historical_seed_requires_an_explicit_version_floor(self):
        with tempfile.TemporaryDirectory(prefix="ggfm-seed-test-") as tmp:
            config = Path(tmp) / "seed.json"
            generation = {"config": str(config)}
            config.write_text(json.dumps({"versions": {"revision": 1}}))
            self.assertEqual(m.initial_revision({"ok": True}, generation), 1)
            self.assertEqual(m.initial_revision({"androidVersion": {"revision": 9}}, generation), 9)
            for version in (None, 0, -1, True, "1", 2100000000):
                config.write_text(json.dumps({"versions": {"revision": version}}))
                with self.assertRaises(ValueError):
                    m.initial_revision({"ok": True}, generation)

    def test_counter_never_reuses_or_exceeds_android_range(self):
        self.assertEqual(m.next_revision(8, 8), 9)
        self.assertEqual(m.next_revision(8, 15), 15)
        self.assertEqual(m.next_revision(15, 8), 16)
        with self.assertRaises(ValueError):
            m.next_revision(2100000000 - 800000, 8)

    def test_exact_hash_manifest_and_commit_are_required(self):
        with tempfile.TemporaryDirectory(prefix="ggfm-release-test-") as tmp:
            archive = Path(tmp) / "release.zip"
            payload = b"our test fixture, not game code"
            commit = "a" * 40
            manifest = {"schema": 1, "kind": "test", "sourceCommit": commit,
                "files": {"worker": {"size": len(payload), "sha256": hashlib.sha256(payload).hexdigest()}}}
            def write(extra=False, data=payload):
                with zipfile.ZipFile(archive, "w") as z:
                    z.writestr("worker", data)
                    z.writestr("release-manifest.json", json.dumps(manifest))
                    if extra: z.writestr("../unexpected", b"no")
            write()
            m.verify_archive(archive, {"worker"}, "test", commit)
            with self.assertRaises(ValueError):
                m.verify_archive(archive, {"worker"}, "test", "b" * 40)
            write(data=b"tampered")
            with self.assertRaises(ValueError):
                m.verify_archive(archive, {"worker"}, "test", commit)
            write(extra=True)
            with self.assertRaises(ValueError):
                m.verify_archive(archive, {"worker"}, "test", commit)


class ProcessCutoverTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="ggfm-cutover-test-")
        self.root = Path(self.temp.name)
        self.script = self.root / "worker.py"
        self.script.write_text(WORKER, encoding="utf-8")
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            self.port = listener.getsockname()[1]
        self.original_start, self.original_run = m.start, m.run
        self.children = []
        import subprocess
        def start(generation):
            child = subprocess.Popen([sys.executable, str(self.script)], env=m.child_env(generation))
            self.children.append(child)
            return child
        def run(command, **kwargs):
            return self.original_run([sys.executable, self.script], **kwargs)
        self.patches = [patch.object(m, "start", start), patch.object(m, "run", run)]
        for p in self.patches: p.start()
        m.STOP = False
        self.old = self.generation(8)
        self.new = self.generation(9)
        self.state_path = self.root / "state.json"
        self.state = {"active": self.old, "counter": 9, "pair": "old",
                      "identity": {"applicationId": "test", "signer": "unchanged"}}
        m.atomic_json(self.state_path, self.state)
        self.child = m.start(self.old)
        self.assertTrue(m.ready(self.old, self.child))

    def generation(self, revision, **flags):
        config = self.root / f"{revision}.json"
        config.write_text(json.dumps({"listen": f"127.0.0.1:{self.port}", "revision": revision,
            "output": str(self.root / f"output-{revision}"), **flags}), encoding="utf-8")
        return {"config": str(config), "binary": sys.executable, "revision": revision}

    def tearDown(self):
        for child in self.children: m.stop(child)
        for p in reversed(self.patches): p.stop()
        self.temp.cleanup()

    def test_prebuild_then_cutover_and_persistent_restart(self):
        active, child = m.activate(self.new, self.old, self.child, self.state, self.state_path, "new")
        self.assertEqual(active, self.new)
        self.assertEqual((self.root / "output-9").read_text(), "9")
        persisted = json.loads(self.state_path.read_text())
        self.assertEqual(persisted["previous"], self.old)
        self.assertEqual(persisted["pair"], "new")
        self.assertEqual(persisted["identity"]["signer"], "unchanged")
        m.stop(child)
        restarted = m.start(persisted["active"])
        self.assertEqual(m.ready(persisted["active"], restarted)["androidVersion"]["revision"], 9)

    def test_wildcard_health_ignores_environment_proxy(self):
        m.stop(self.child)
        candidate = self.generation(9, listen=f"0.0.0.0:{self.port}")
        child = m.start(candidate)
        with patch.dict(os.environ, {"http_proxy": "http://127.0.0.1:1", "HTTP_PROXY": "http://127.0.0.1:1", "no_proxy": "", "NO_PROXY": ""}):
            self.assertEqual(m.ready(candidate, child)["androidVersion"]["revision"], 9)

    def assert_rollback(self, candidate):
        active, child = m.activate(candidate, self.old, self.child, self.state, self.state_path, "new")
        self.assertEqual(active, self.old)
        self.assertEqual(m.ready(active, child)["androidVersion"]["revision"], 8)
        self.assertEqual(self.state["pair"], "old")
        self.assertEqual(json.loads(self.state_path.read_text())["pair"], "old")
        self.assertEqual(self.state["counter"], 9)

    def test_failed_prebuild_restores_old_worker(self):
        self.assert_rollback(self.generation(9, bad_prebuild=True))
        self.assertFalse((self.root / "output-9").exists())

    def test_failed_health_restores_old_worker(self):
        self.assert_rollback(self.generation(9, bad_health=True))

    def test_failed_state_commit_does_not_publish_candidate(self):
        with patch.object(m, "atomic_json", side_effect=OSError("fixture disk full")):
            self.assert_rollback(self.new)


if __name__ == "__main__":
    unittest.main()
