import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
HELPER = ROOT / "scripts/provider_release.py"
TARGETS = (
    "x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu",
    "aarch64-apple-darwin", "x86_64-apple-darwin",
    "x86_64-pc-windows-msvc", "aarch64-pc-windows-msvc",
)


class ProviderReleaseTest(unittest.TestCase):
    def test_signed_release(self):
        with tempfile.TemporaryDirectory(dir=ROOT) as directory:
            assets = Path(directory)
            import tomllib
            version = tomllib.loads((ROOT / "peck-plugins/openai-compat/Cargo.toml").read_text())["package"]["version"]
            tag = f"provider-openai-compat-{version}"
            env = dict(os.environ, PROVIDER_TAG=tag, MIN_PECKBOARD="0.1.189",
                       GITHUB_REPOSITORY="example/repo", ASSET_DIR=directory)
            env.pop("PECKBOARD_PROVIDER_SIGNING_PRIVATE_KEY", None)
            def run(action, **updates):
                return subprocess.run([sys.executable, str(HELPER), action], cwd=ROOT,
                                      env=env | updates, capture_output=True)
            names = {}
            for target in TARGETS:
                suffix = ".exe" if "windows" in target else ""
                names[target] = f"peckboard-provider-openai-compat-{target}{suffix}"
                (assets / names[target]).write_bytes(target.encode())
            dry = run("dry-run")
            self.assertEqual(dry.returncode, 0, dry.stderr)
            self.assertNotEqual(run("sign").returncode, 0)
            self.assertNotEqual(run("identify", PROVIDER_TAG="provider-unknown-0.1.0").returncode, 0)
            self.assertNotEqual(run("identify", PROVIDER_TAG="provider-openai-compat-999.0.0").returncode, 0)
            key = subprocess.check_output(["openssl", "genpkey", "-algorithm", "ED25519"])
            raw_public = subprocess.check_output(
                ["openssl", "pkey", "-pubout", "-outform", "DER"], input=key)[-32:]
            for filename in ("provider-release.json", "provider-release.json.sig", "provider-registry-entry.json"):
                (assets / filename).unlink()
            credentials = {"PECKBOARD_PROVIDER_SIGNING_PRIVATE_KEY": key.decode()}
            for configured, error in [("00" * 32, "does not match"), ("", "Missing")]:
                with self.subTest(configured=configured):
                    rejected = run("sign", **credentials, PECKBOARD_PROVIDER_SIGNING_PUBLIC_KEY=configured)
                    self.assertNotEqual(rejected.returncode, 0)
                    self.assertIn(error, rejected.stderr.decode())
                    self.assertFalse((assets / "provider-release.json").exists())
            signed = run("sign", **credentials, PECKBOARD_PROVIDER_SIGNING_PUBLIC_KEY=raw_public.hex())
            self.assertEqual(signed.returncode, 0, signed.stderr)
            manifest = assets / "provider-release.json"
            expected = {t: {"url": f"https://github.com/example/repo/releases/download/{tag}/{name}",
                            "sha256": hashlib.sha256(t.encode()).hexdigest()} for t, name in names.items()}
            self.assertEqual(json.loads(manifest.read_bytes()), dict(provider_id="openai-compat",
                             version=version, protocol=1, min_peckboard="0.1.189", artifacts=expected))
            base = f"https://github.com/example/repo/releases/download/{tag}"
            entry = assets / "provider-registry-entry.json"
            self.assertTrue(entry.is_file(), "missing registry discovery asset")
            self.assertEqual(json.loads(entry.read_bytes()), dict(
                id="openai-compat", version=version, min_peckboard="0.1.189",
                manifest_url=f"{base}/provider-release.json",
                signature_url=f"{base}/provider-release.json.sig"))
            public = assets / "public.pem"
            subprocess.run(["openssl", "pkey", "-pubout", "-out", str(public)], input=key, check=True)
            signature = assets / "signature"
            signature.write_bytes(bytes.fromhex((assets / "provider-release.json.sig").read_text()))
            subprocess.run(["openssl", "pkeyutl", "-verify", "-pubin", "-inkey", str(public),
                            "-rawin", "-in", str(manifest), "-sigfile", str(signature)], check=True)

    def test_catalog_retry_preserves_concurrent_provider(self):
        import base64
        from unittest.mock import Mock
        from urllib.error import HTTPError
        import provider_release as release

        def entry(provider, version):
            return dict(id=provider, version=version, min_peckboard="0.1.189",
                        manifest_url="https://example.com/manifest", signature_url="https://example.com/sig")

        def missing():
            return HTTPError("url", 404, "missing", {}, None)

        def conflict():
            return HTTPError("url", 422, "already exists", {}, None)

        def remote(entries):
            content = json.dumps({"provider_releases": entries}).encode()
            return dict(sha="concurrent", content=base64.b64encode(content).decode())

        self.assertTrue(hasattr(release, "update_catalog"), "catalog publisher missing")
        old = entry("mock", "1.2.0-rc.2")
        new = entry("mock", "1.2.0-rc.10")
        other = entry("claude", "1.10.0")
        api = Mock(side_effect=[missing(), conflict(), {}, missing(), conflict(), remote([old, other]), {}])
        release.update_catalog(api, new, "base", pause=lambda _: None)
        payload = api.call_args.args[2]
        self.assertEqual(payload["sha"], "concurrent")
        self.assertEqual(json.loads(base64.b64decode(payload["content"])), {"provider_releases": [other, new]})
        for incoming in [new, old, entry("mock", "1.2.0-rc.10+build")]:
            api = Mock(side_effect=[{}, remote([other, new])])
            release.update_catalog(api, incoming, "base")
            self.assertEqual(api.call_count, 2)
        self.assertGreater(release.semver("1.2.0"), release.semver(new["version"]))
        self.assertGreater(release.semver("1.10.0"), release.semver("1.9.0"))
