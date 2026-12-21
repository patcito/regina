#!/usr/bin/env python3
"""Unit tests for scripts/mobile/regina-release-watcher.py."""

from __future__ import annotations

import importlib.util
import json
import plistlib
import tempfile
import unittest
import zipfile
from datetime import datetime, timedelta, timezone
from pathlib import Path
from unittest import mock

SCRIPT_PATH = Path(__file__).resolve().parent / "regina-release-watcher.py"
spec = importlib.util.spec_from_file_location("regina_release_watcher", SCRIPT_PATH)
assert spec and spec.loader
watcher = importlib.util.module_from_spec(spec)
spec.loader.exec_module(watcher)


def _make_fake_ipa(
    path: Path,
    *,
    bundle_id: str = "com.patcito.regina",
    short_ver: str = "0.1.72",
    build_ver: str = "510900",
    dt_xcode: str = "2720",
    dt_xcode_build: str = "27B52",
    profile_bytes: bytes | None = b"FAKE-PROFILE-BYTES",
    frameworks: tuple[str, ...] = ("ExactGpu.framework", "ExactModules.framework"),
) -> None:
    info: dict[str, object] = {
        "CFBundleIdentifier": bundle_id,
        "CFBundleShortVersionString": short_ver,
        "CFBundleVersion": build_ver,
        "CFBundleExecutable": "Regina",
    }
    if dt_xcode:
        info["DTXcode"] = dt_xcode
    if dt_xcode_build:
        info["DTXcodeBuild"] = dt_xcode_build

    with zipfile.ZipFile(path, "w") as zf:
        zf.writestr("Payload/Regina.app/Info.plist", plistlib.dumps(info))
        zf.writestr("Payload/Regina.app/Regina", b"\xcf\xfa\xed\xfe")
        if profile_bytes is not None:
            zf.writestr("Payload/Regina.app/embedded.mobileprovision", profile_bytes)
        for fw in frameworks:
            zf.writestr(f"Payload/Regina.app/Frameworks/{fw}/Info.plist", plistlib.dumps({"CFBundleIdentifier": fw}))


class ReginaWatcherTests(unittest.TestCase):
    def test_parse_semver_and_tag(self) -> None:
        self.assertEqual(watcher.parse_semver("0.1.68"), (0, 1, 68))
        self.assertEqual(watcher.parse_semver("v0.1.100"), (0, 1, 100))
        self.assertEqual(watcher.parse_semver_tag("v0.1.68"), "0.1.68")
        for bad in ("0.1.68", "v0.1", "v0.1.68-rc.1", "v0.1.68;rm"):
            self.assertIsNone(watcher.parse_semver_tag(bad))

    def test_compute_version_code_monotonic_above_play_prod(self) -> None:
        self.assertEqual(
            watcher.compute_version_code({"processed": {}}, now_ts=1767225600),
            watcher.PLAY_PROD_VERSION_CODE_FLOOR + 1,
        )
        ts = 1797722400
        vc = watcher.compute_version_code({"processed": {}}, now_ts=ts)
        self.assertGreater(vc, watcher.PLAY_PROD_VERSION_CODE_FLOOR)
        vc2 = watcher.compute_version_code({"processed": {"v0.1.68": {"versionCode": vc}}}, now_ts=ts)
        self.assertEqual(vc2, vc + 1)

    def test_compute_ios_build_number_monotonic_above_asc_and_floor(self) -> None:
        # Always strictly > IOS_BUILD_NUMBER_FLOOR (510830, v0.1.71) even with old clock
        self.assertEqual(
            watcher.compute_ios_build_number({"iosProcessed": {}}, asc_max_build=0, now_ts=1767225600),
            watcher.IOS_BUILD_NUMBER_FLOOR + 1,
        )
        # Strictly above highest ASC build number when ASC is ahead of wall clock
        self.assertEqual(
            watcher.compute_ios_build_number({"iosProcessed": {}}, asc_max_build=600000, now_ts=1797722400),
            600001,
        )
        # Strictly above local state iosProcessed even on same-minute second release
        ts = 1798000000
        bn1 = watcher.compute_ios_build_number({"iosProcessed": {}}, asc_max_build=510830, now_ts=ts)
        bn2 = watcher.compute_ios_build_number(
            {"iosProcessed": {"v0.1.72": {"buildNumber": bn1}}},
            asc_max_build=510830,
            now_ts=ts,
        )
        self.assertEqual(bn2, bn1 + 1)

    def test_find_eligible_releases_filters_draft_prerelease_and_min_version(self) -> None:
        slurped = [
            [
                {"tag_name": "v0.1.69", "draft": False, "prerelease": False, "assets": []},
                {"tag_name": "v0.1.68", "draft": False, "prerelease": False, "assets": [{"name": "SHA256SUMS.txt"}]},
            ],
            [
                {"tag_name": "v0.1.67", "draft": False, "prerelease": False, "assets": []},
                {"tag_name": "v0.1.70", "draft": True, "prerelease": False, "assets": []},
                {"tag_name": "v0.1.71", "draft": False, "prerelease": True, "assets": []},
            ],
        ]
        fake_proc = mock.Mock(stdout=json.dumps(slurped), returncode=0)
        with mock.patch.object(watcher, "run_cmd", return_value=fake_proc) as m_run:
            rels = watcher.find_eligible_releases("patcito/regina", min_version="0.1.68")
        m_run.assert_called_once_with(["gh", "api", "--paginate", "--slurp", "repos/patcito/regina/releases"])
        self.assertEqual([r["tag_name"] for r in rels], ["v0.1.68", "v0.1.69"])

    def test_independent_android_and_ios_state_tracking(self) -> None:
        t0 = datetime(2026, 12, 21, 18, 0, 0, tzinfo=timezone.utc)
        releases = [
            {"tag_name": "v0.1.71", "draft": False, "prerelease": False, "assets": [{"name": "regina-0.1.71-android.aab"}]},
            {"tag_name": "v0.1.72", "draft": False, "prerelease": False, "assets": [{"name": "regina-0.1.72-android.aab"}]},
            {"tag_name": "v0.1.73", "draft": False, "prerelease": False, "assets": []},
        ]
        state: dict[str, object] = {
            "processed": {"v0.1.71": {"versionCode": 509656}, "v0.1.72": {"versionCode": 510900}},
            "failures": {},
            "iosProcessed": {},
            "iosFailures": {},
        }

        # v0.1.71 skipped for iOS (below default ios_min_version 0.1.72) and Android (already processed).
        # v0.1.72 needs iOS only (Android already processed).
        # v0.1.73 needs both Android and iOS.
        pending = watcher.select_pending_releases(
            releases,
            state,
            android_enabled=True,
            ios_enabled=True,
            android_min_version="0.1.68",
            ios_min_version="0.1.72",
            force=False,
            now=t0,
        )
        self.assertEqual(
            [(r["tag_name"], a, i) for r, a, i in pending],
            [("v0.1.72", False, True), ("v0.1.73", True, True)],
        )

        # Recording an iOS failure on v0.1.73 puts iOS in backoff WITHOUT blocking Android on v0.1.73.
        watcher.record_tag_failure("v0.1.73", "asc timeout", state, bucket="iosFailures", now=t0)
        pending2 = watcher.select_pending_releases(
            releases,
            state,
            android_enabled=True,
            ios_enabled=True,
            android_min_version="0.1.68",
            ios_min_version="0.1.72",
            force=False,
            now=t0 + timedelta(minutes=5),
        )
        self.assertEqual(
            [(r["tag_name"], a, i) for r, a, i in pending2],
            [("v0.1.72", False, True), ("v0.1.73", True, False)],
        )

    def test_merge_sha256sums_preserves_desktop_and_replaces_android(self) -> None:
        existing = (
            "1" * 64 + "  regina-core-linux-x86_64.tar.gz\n"
            + "2" * 64 + "  regina-0.1.68-android.aab\n"
        )
        merged = watcher.merge_sha256sums_txt(
            existing,
            {
                "regina-0.1.68-android.aab": "a" * 64,
                "regina-0.1.68-android.apk": "b" * 64,
            },
        )
        self.assertEqual(
            merged.splitlines(),
            [
                "1" * 64 + "  regina-core-linux-x86_64.tar.gz",
                "a" * 64 + "  regina-0.1.68-android.aab",
                "b" * 64 + "  regina-0.1.68-android.apk",
            ],
        )

    def test_failure_backoff_and_retry_cap(self) -> None:
        state: dict[str, object] = {"processed": {}, "failures": {}, "iosProcessed": {}, "iosFailures": {}}
        t0 = datetime(2026, 12, 19, 23, 0, 0, tzinfo=timezone.utc)

        skip, _ = watcher.should_skip_failed_tag("v0.1.68", state, now=t0)
        self.assertFalse(skip)

        e1 = watcher.record_tag_failure("v0.1.68", "gradle lock mismatch", state, now=t0)
        self.assertEqual(e1["count"], 1)
        skip_during, _ = watcher.should_skip_failed_tag("v0.1.68", state, now=t0 + timedelta(minutes=5))
        self.assertTrue(skip_during)
        skip_after, _ = watcher.should_skip_failed_tag("v0.1.68", state, now=t0 + timedelta(minutes=16))
        self.assertFalse(skip_after)

        watcher.record_tag_failure("v0.1.68", "err2", state, now=t0 + timedelta(minutes=20))
        e3 = watcher.record_tag_failure("v0.1.68", "err3", state, now=t0 + timedelta(minutes=90))
        self.assertEqual(e3["count"], 3)
        self.assertIsNone(e3["nextRetryAt"])
        skip_cap, reason = watcher.should_skip_failed_tag("v0.1.68", state, now=t0 + timedelta(days=7))
        self.assertTrue(skip_cap)
        self.assertIn("max failures", reason)

    def test_verify_ipa_checks_plist_profile_and_nested_signatures(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            ipa = root / "regina.ipa"
            prof = root / "regina-appstore.mobileprovision"
            prof.write_bytes(b"APPSTORE-PROFILE-DATA")
            _make_fake_ipa(ipa, profile_bytes=b"APPSTORE-PROFILE-DATA")

            good_sig = mock.Mock(
                stdout="cms: present\ncert: Apple Distribution: Ducktility (4HK72NQ3FJ)\napplication-identifier: 4HK72NQ3FJ.com.patcito.regina\n",
                returncode=0,
            )
            with mock.patch.object(watcher, "run_cmd", return_value=good_sig) as m_run:
                res = watcher.verify_ipa(
                    ipa,
                    expected_version="0.1.72",
                    expected_build_number=510900,
                    expected_profile=prof,
                    rcodesign=Path("/usr/bin/true"),
                )
            self.assertEqual(res["frameworksVerified"], 2)
            # Called for Regina.app + 2 nested frameworks = 3 calls
            self.assertEqual(m_run.call_count, 3)

            # Wrong build number rejected
            with mock.patch.object(watcher, "run_cmd", return_value=good_sig):
                with self.assertRaises(watcher.WatcherError):
                    watcher.verify_ipa(ipa, expected_version="0.1.72", expected_build_number=510901, expected_profile=prof, rcodesign=Path("/usr/bin/true"))

            # Mismatched profile rejected
            other_prof = root / "other.mobileprovision"
            other_prof.write_bytes(b"DIFFERENT-PROFILE")
            with mock.patch.object(watcher, "run_cmd", return_value=good_sig):
                with self.assertRaises(watcher.WatcherError):
                    watcher.verify_ipa(ipa, expected_version="0.1.72", expected_build_number=510900, expected_profile=other_prof, rcodesign=Path("/usr/bin/true"))

            # Missing CMS signature on nested framework rejected
            bad_fw_sig = mock.Mock(stdout="ad-hoc signature only\n", returncode=0)
            with mock.patch.object(watcher, "run_cmd", side_effect=[good_sig, bad_fw_sig]):
                with self.assertRaises(watcher.WatcherError):
                    watcher.verify_ipa(ipa, expected_version="0.1.72", expected_build_number=510900, expected_profile=prof, rcodesign=Path("/usr/bin/true"))

    def test_upload_ipa_to_asc_is_upload_only_and_polls_until_valid(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            ipa = Path(tmp) / "regina-0.1.72-510900-ios-signed.ipa"
            ipa.write_bytes(b"IPA-BINARY-PAYLOAD")

            calls: list[tuple[str, str]] = []
            upload_polls = [
                {"data": {"attributes": {"state": {"state": "PROCESSING"}}}},
                {"data": {"attributes": {"state": {"state": "COMPLETE"}}}},
            ]
            build_polls = [
                {"data": [{"id": "build-uuid-1", "attributes": {"processingState": "PROCESSING"}}]},
                {"data": [{"id": "build-uuid-1", "attributes": {"processingState": "VALID"}}]},
            ]

            def fake_http(method: str, url: str, headers: dict[str, str], body: bytes | None, timeout: int) -> tuple[int, bytes]:
                calls.append((method, url))
                if method == "POST" and url.endswith("/v1/buildUploads"):
                    return 201, json.dumps({"data": {"id": "upload-1"}}).encode()
                if method == "POST" and url.endswith("/v1/buildUploadFiles"):
                    return 201, json.dumps({
                        "data": {
                            "id": "file-1",
                            "attributes": {
                                "uploadOperations": [{
                                    "method": "PUT",
                                    "url": "https://upload.example.invalid/part1",
                                    "offset": 0,
                                    "length": ipa.stat().st_size,
                                    "requestHeaders": [{"name": "Content-Type", "value": "application/octet-stream"}],
                                }]
                            },
                        }
                    }).encode()
                if method == "PUT" and "upload.example.invalid" in url:
                    self.assertEqual(body, b"IPA-BINARY-PAYLOAD")
                    return 200, b""
                if method == "PATCH" and url.endswith("/v1/buildUploadFiles/file-1"):
                    return 200, json.dumps({"data": {"id": "file-1"}}).encode()
                if method == "GET" and url.endswith("/v1/buildUploads/upload-1"):
                    return 200, json.dumps(upload_polls.pop(0)).encode()
                if method == "GET" and "/v1/builds?" in url:
                    return 200, json.dumps(build_polls.pop(0)).encode()
                raise AssertionError(f"unexpected HTTP call: {method} {url}")

            asc_cfg = {"key_id": "KID", "issuer_id": "ISS", "key_path": "/dev/null", "app_id": "6846537072"}
            with mock.patch.object(watcher, "make_asc_jwt", return_value="fake.jwt.token"):
                res = watcher.upload_ipa_to_asc(
                    ipa,
                    version="0.1.72",
                    build_number=510900,
                    asc_cfg=asc_cfg,
                    http_fn=fake_http,
                    sleep_fn=lambda _: None,
                )

            self.assertEqual(res, {"uploadId": "upload-1", "buildId": "build-uuid-1", "processingState": "VALID"})
            # Must NEVER touch App Store version/review submission endpoints.
            for _, url in calls:
                self.assertNotIn("appStoreVersions", url)
                self.assertNotIn("reviewSubmissions", url)
                self.assertNotIn("appStoreVersionSubmissions", url)

    def test_notify_ios_upload_formats_infra_message(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            fake_bin = Path(tmp) / "tg-send-agy"
            fake_bin.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            with mock.patch.object(watcher, "run_cmd", return_value=mock.Mock(returncode=0, stdout="", stderr="")) as m_run:
                ok = watcher.notify_ios_upload(
                    version="0.1.72",
                    build_number=510900,
                    build_id="build-uuid-1",
                    sha256="deadbeef",
                    notify_bin=fake_bin,
                )
            self.assertTrue(ok)
            cmd = m_run.call_args[0][0]
            self.assertEqual(cmd[0], str(fake_bin))
            self.assertEqual(cmd[1], "--infra")
            self.assertIn("@ftLaptopInfraBot", cmd[2])
            self.assertIn("v0.1.72", cmd[2])
            self.assertIn("510900", cmd[2])
            self.assertIn("build-uuid-1", cmd[2])
            self.assertIn("deadbeef", cmd[2])

    def test_shared_heavy_build_lock_matches_vm_ft_lock(self) -> None:
        self.assertEqual(watcher.HEAVY_BUILD_LOCK.name, "vm-ft-heavy-build.lock")


if __name__ == "__main__":
    unittest.main()
