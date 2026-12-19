#!/usr/bin/env python3
"""Unit tests for scripts/play-publish.py and .github/workflows/play-release.yml."""

from __future__ import annotations

import hashlib
import importlib.util
import json
import re
import tempfile
import unittest
from pathlib import Path
from typing import Any

import yaml

REPO_ROOT = Path(__file__).resolve().parent.parent
SCRIPT_PATH = REPO_ROOT / "scripts" / "play-publish.py"
WORKFLOW_PATH = REPO_ROOT / ".github" / "workflows" / "play-release.yml"

spec = importlib.util.spec_from_file_location("play_publish", SCRIPT_PATH)
assert spec and spec.loader
play_publish = importlib.util.module_from_spec(spec)
spec.loader.exec_module(play_publish)


class FakePlayServer:
    def __init__(self, prod_version_codes: list[str] | None, uploaded_version_code: int) -> None:
        self.prod_version_codes = prod_version_codes
        self.uploaded_version_code = uploaded_version_code
        self.calls: list[tuple[str, str, Any]] = []

    def __call__(
        self,
        method: str,
        url: str,
        token: str,
        body: bytes | None = None,
        content_type: str = "application/json",
        timeout: int = 300,
    ) -> tuple[int, bytes]:
        assert token == "test-access-token"
        parsed = None
        if body is not None and content_type == "application/json":
            parsed = json.loads(body.decode("utf-8"))
        elif body is not None:
            parsed = f"<{len(body)} bytes {content_type}>"
        self.calls.append((method, url, parsed))

        if method == "POST" and url.endswith("/edits"):
            return 200, json.dumps({"id": "edit-123"}).encode()
        if method == "GET" and url.endswith("/edits/edit-123/tracks/production"):
            if self.prod_version_codes is None:
                return 404, b'{"error":{"code":404}}'
            return 200, json.dumps({
                "track": "production",
                "releases": [{"versionCodes": self.prod_version_codes, "status": "completed"}],
            }).encode()
        if method == "POST" and "/edits/edit-123/bundles?uploadType=media" in url:
            return 200, json.dumps({"versionCode": self.uploaded_version_code}).encode()
        if method == "PUT" and url.endswith("/edits/edit-123/tracks/production"):
            return 200, body or b"{}"
        if method == "POST" and url.endswith("/edits/edit-123:commit"):
            return 200, json.dumps({"id": "edit-123"}).encode()
        if method == "DELETE" and url.endswith("/edits/edit-123"):
            return 204, b""
        raise AssertionError(f"unexpected call: {method} {url}")


class PlayPublishTests(unittest.TestCase):
    def test_validate_tag(self) -> None:
        self.assertEqual(play_publish.validate_tag("v0.1.56"), "v0.1.56")
        self.assertEqual(play_publish.validate_tag("v1.2.3-rc.1"), "v1.2.3-rc.1")
        for bad in ("", "0.1.56", "v0.1.56; rm -rf /", "v0.1.56 $(id)", "v0.1.56/foo", "v 1"):
            with self.assertRaises(play_publish.PublishError, msg=f"should reject {bad!r}"):
                play_publish.validate_tag(bad)

    def test_find_single_aab_fail_closed(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            d = Path(td)
            with self.assertRaises(play_publish.PublishError):
                play_publish.find_single_aab(d)
            (d / "a.aab").write_bytes(b"a")
            self.assertEqual(play_publish.find_single_aab(d), d / "a.aab")
            (d / "b.aab").write_bytes(b"b")
            with self.assertRaises(play_publish.PublishError):
                play_publish.find_single_aab(d)

    def test_checksum_verification_and_mismatch_refusal(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            d = Path(td)
            aab = d / "regina-0.1.56-android.aab"
            aab.write_bytes(b"fake-aab-payload")
            good_sha = hashlib.sha256(b"fake-aab-payload").hexdigest()

            # Missing SHA256SUMS -> fail closed
            with self.assertRaises(play_publish.PublishError):
                play_publish.find_sha256sums(d)

            # SHA256SUMS.txt without entry for the .aab -> fail closed
            sums = d / "SHA256SUMS.txt"
            sums.write_text(f"{good_sha}  other-file.tar.gz\n", encoding="utf-8")
            with self.assertRaises(play_publish.PublishError):
                play_publish.verify_aab_checksum(aab, sums)

            # Mismatched hash -> fail closed
            bad_sha = "0" * 64
            sums.write_text(f"{bad_sha}  regina-0.1.56-android.aab\n", encoding="utf-8")
            with self.assertRaises(play_publish.PublishError):
                play_publish.verify_aab_checksum(aab, sums)

            # Matching hash -> succeeds
            sums.write_text(f"{good_sha}  regina-0.1.56-android.aab\n", encoding="utf-8")
            self.assertEqual(play_publish.verify_aab_checksum(aab, sums), good_sha)

    def test_refuses_non_increasing_version_code_and_deletes_edit(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            aab = Path(td) / "regina.aab"
            aab.write_bytes(b"aab")
            for uploaded in (495237, 495000):
                fake = FakePlayServer(prod_version_codes=["495237"], uploaded_version_code=uploaded)
                pub = play_publish.PlayPublisher("com.patcito.regina", "test-access-token", http_fn=fake)
                with self.assertRaises(play_publish.PublishError) as ctx:
                    pub.publish_aab(aab, "v0.1.56")
                self.assertIn("refusing to publish", str(ctx.exception))
                methods_paths = [(m, u.split("/applications/com.patcito.regina", 1)[1]) for m, u, _ in fake.calls]
                self.assertEqual(
                    methods_paths,
                    [
                        ("POST", "/edits"),
                        ("GET", "/edits/edit-123/tracks/production"),
                        ("POST", "/edits/edit-123/bundles?uploadType=media"),
                        ("DELETE", "/edits/edit-123"),
                    ],
                )

    def test_happy_path_insert_tracks_upload_update_commit(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            aab = Path(td) / "regina.aab"
            aab.write_bytes(b"aab-data")
            fake = FakePlayServer(prod_version_codes=["495237"], uploaded_version_code=498389)
            pub = play_publish.PlayPublisher("com.patcito.regina", "test-access-token", http_fn=fake)
            res = pub.publish_aab(aab, "v0.1.56", release_notes="Bug fixes and improvements.")
            self.assertEqual(res["versionCode"], 498389)
            self.assertEqual(res["previousProductionVersionCode"], 495237)
            self.assertEqual(res["status"], "completed")

            methods_paths = [(m, u.split("/applications/com.patcito.regina", 1)[1]) for m, u, _ in fake.calls]
            self.assertEqual(
                methods_paths,
                [
                    ("POST", "/edits"),
                    ("GET", "/edits/edit-123/tracks/production"),
                    ("POST", "/edits/edit-123/bundles?uploadType=media"),
                    ("PUT", "/edits/edit-123/tracks/production"),
                    ("POST", "/edits/edit-123:commit"),
                ],
            )
            put_payload = fake.calls[3][2]
            self.assertEqual(put_payload["track"], "production")
            self.assertEqual(put_payload["releases"][0]["name"], "v0.1.56")
            self.assertEqual(put_payload["releases"][0]["versionCodes"], ["498389"])
            self.assertEqual(put_payload["releases"][0]["status"], "completed")
            self.assertEqual(
                put_payload["releases"][0]["releaseNotes"],
                [{"language": "en-US", "text": "Bug fixes and improvements."}],
            )

    def test_happy_path_empty_initial_production_track_404(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            aab = Path(td) / "regina.aab"
            aab.write_bytes(b"aab-data")
            fake = FakePlayServer(prod_version_codes=None, uploaded_version_code=1)
            pub = play_publish.PlayPublisher("com.patcito.regina", "test-access-token", http_fn=fake)
            res = pub.publish_aab(aab, "v0.1.0")
            self.assertEqual(res["previousProductionVersionCode"], 0)
            self.assertEqual(res["versionCode"], 1)

    def test_workflow_security_invariants(self) -> None:
        doc = yaml.safe_load(WORKFLOW_PATH.read_text(encoding="utf-8"))
        self.assertEqual(doc.get("permissions"), {}, "top-level permissions must be empty {}")

        on_cfg = doc.get("on") or doc.get(True)
        self.assertNotIn("release", on_cfg, "play-release.yml must be dispatch-only (no release: published red runs)")
        self.assertIn("tag", on_cfg["workflow_dispatch"]["inputs"])

        job = doc["jobs"]["publish-play"]
        self.assertEqual(job["environment"], "play-release")
        self.assertEqual(job["permissions"], {"contents": "read", "id-token": "write"})

        sha_re = re.compile(r"^[^@]+@[0-9a-f]{40}$")
        for step in job["steps"]:
            if "uses" in step:
                self.assertRegex(step["uses"], sha_re, f"action not pinned to 40-char SHA: {step['uses']}")
            if "run" in step:
                self.assertNotIn("${{", step["run"], f"must not interpolate expressions in run:: {step['run']}")


if __name__ == "__main__":
    unittest.main()
