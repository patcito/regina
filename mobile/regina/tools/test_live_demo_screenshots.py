#!/usr/bin/env python3
"""Unit tests for live_demo_screenshots.py (parser, masking, temp-file shred, allowlist guard)."""

from __future__ import annotations

import io
import os
import stat
import tempfile
import unittest
from pathlib import Path

from PIL import Image, ImageDraw

import live_demo_screenshots as lds


def _make_rich_png(path: Path, size: tuple[int, int] = (200, 300)) -> None:
    im = Image.new("RGB", size, (20, 18, 34))
    draw = ImageDraw.Draw(im)
    draw.rectangle([10, 10, 190, 60], fill=(120, 90, 220))
    draw.rectangle([10, 80, 190, 240], fill=(230, 220, 250))
    im.save(path, format="PNG")


SAMPLE_PIN = "a1b2c3d4" * 8
SAMPLE_TOKEN = "demo-secret-token-0123456789abcdef"
SAMPLE_LINK = (
    f"regina://pair?v=1&n=Demo+Server&id=core-demo-1"
    f"&q=100.64.0.9%3A4433&t=100.64.0.9%3A4434"
    f"&pin={SAMPLE_PIN}&tok={SAMPLE_TOKEN}"
)


class LiveDemoScreenshotTests(unittest.TestCase):
    def test_parse_pairing_link_and_control_payload(self) -> None:
        info = lds.parse_pairing_link(SAMPLE_LINK)
        self.assertEqual(info.name, "Demo Server")
        self.assertEqual(info.address, "100.64.0.9")
        self.assertEqual(info.port, 4433)
        self.assertEqual(info.tcp_address, "100.64.0.9:4434")
        self.assertEqual(info.cert_sha256, SAMPLE_PIN)
        self.assertEqual(info.token, SAMPLE_TOKEN)
        self.assertEqual(info.core_id, "core-demo-1")

        payload = info.to_control_payload(replace=True)
        self.assertTrue(payload["pair"]["replace"])
        self.assertEqual(payload["pair"]["info"]["cert_sha256"], SAMPLE_PIN)
        self.assertEqual(payload["pair"]["info"]["token"], SAMPLE_TOKEN)

    def test_parse_rejects_invalid_links(self) -> None:
        for bad in (
            "https://example.com",
            f"regina://pair?v=2&q=1.2.3.4:4433&pin={SAMPLE_PIN}&tok={SAMPLE_TOKEN}",
            f"regina://pair?v=1&q=1.2.3.4:4433&pin=deadbeef&tok={SAMPLE_TOKEN}",
            f"regina://pair?v=1&q=1.2.3.4:4433&pin={SAMPLE_PIN}&tok=short",
            f"regina://pair?v=1&pin={SAMPLE_PIN}&tok={SAMPLE_TOKEN}",
        ):
            with self.assertRaises(ValueError):
                lds.parse_pairing_link(bad)

    def test_secret_masking_covers_link_token_pin_and_endpoints(self) -> None:
        info = lds.parse_pairing_link(SAMPLE_LINK)
        masks = lds.derive_secret_masks(SAMPLE_LINK, info)
        self.assertIn(SAMPLE_LINK, masks)
        self.assertIn(SAMPLE_TOKEN, masks)
        self.assertIn(SAMPLE_PIN, masks)
        self.assertIn(SAMPLE_PIN.upper(), masks)
        self.assertIn("100.64.0.9", masks)
        self.assertIn("100.64.0.9:4433", masks)
        self.assertIn("100.64.0.9:4434", masks)
        self.assertIn("core-demo-1", masks)

        buf = io.StringIO()
        lds.emit_github_masks(masks, stream=buf)
        emitted = buf.getvalue()
        self.assertIn(f"::add-mask::{SAMPLE_TOKEN}\n", emitted)
        self.assertIn(f"::add-mask::{SAMPLE_PIN}\n", emitted)

    def test_secret_temp_file_is_0600_and_shredded(self) -> None:
        tmp_dir, path = lds.write_secret_temp_file(SAMPLE_LINK)
        try:
            dir_mode = stat.S_IMODE(tmp_dir.stat().st_mode)
            file_mode = stat.S_IMODE(path.stat().st_mode)
            self.assertEqual(dir_mode, 0o700)
            self.assertEqual(file_mode, 0o600)
            self.assertEqual(path.read_text(encoding="utf-8"), SAMPLE_LINK)
        finally:
            lds.shred_and_remove(path, tmp_dir)
        self.assertFalse(path.exists())
        self.assertFalse(tmp_dir.exists())

    def test_allowlist_guard_blocks_and_deletes_sensitive_screens(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            out = Path(td)
            for fname in lds.ALLOWED_FILENAMES:
                _make_rich_png(out / fname)
            # Plant a forbidden screen that could leak pairing/host details.
            leaked = out / "hosts-dark.png"
            _make_rich_png(leaked)
            leaked_pair = out / "pair-light.png"
            _make_rich_png(leaked_pair)

            checks, violations = lds.enforce_allowlist_and_validate(out)
            self.assertEqual(len(checks), len(lds.ALLOWED_FILENAMES))
            self.assertTrue(all(c.ok for c in checks))
            self.assertEqual(len(violations), 2)
            self.assertFalse(leaked.exists(), "disallowed PNG must be removed before upload")
            self.assertFalse(leaked_pair.exists(), "disallowed PNG must be removed before upload")

    def test_allowlist_guard_passes_when_only_session_and_terminal_pngs_exist(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            out = Path(td)
            for fname in lds.ALLOWED_FILENAMES:
                _make_rich_png(out / fname)
            checks, violations = lds.enforce_allowlist_and_validate(out)
            self.assertEqual(violations, [])
            self.assertTrue(all(c.ok for c in checks))

            md = lds.render_live_summary(checks, violations, [])
            self.assertIn("PASS", md)
            self.assertNotIn(SAMPLE_TOKEN, md)
            self.assertNotIn(SAMPLE_PIN, md)

    def test_sanitize_secrets_scrubs_all_sensitive_values_before_stderr(self) -> None:
        info = lds.parse_pairing_link(SAMPLE_LINK)
        masks = lds.derive_secret_masks(SAMPLE_LINK, info)
        noisy = (
            f"failed link={SAMPLE_LINK} tok={SAMPLE_TOKEN} "
            f"pin={SAMPLE_PIN} host=100.64.0.9:4433 id=core-demo-1"
        )
        sanitized = lds.sanitize_secrets(noisy, masks)
        for secret in (SAMPLE_LINK, SAMPLE_TOKEN, SAMPLE_PIN, "100.64.0.9", "core-demo-1"):
            self.assertNotIn(secret, sanitized)
        self.assertIn("[REDACTED]", sanitized)

    def test_read_only_space_select_payload_never_creates_terminals(self) -> None:
        payload = lds.select_first_space_payload()
        self.assertEqual(payload, {"do": "space.select", "args": {"index": 1}})

    def test_app_home_socket_path_stays_under_sun_len(self) -> None:
        app_home = lds.make_app_home()
        try:
            self.assertEqual(stat.S_IMODE(app_home.stat().st_mode), 0o700)
            sock_bytes = str(app_home / "regina-app.sock").encode("utf-8")
            self.assertLess(len(sock_bytes), 100, f"socket path too long for AF_UNIX SUN_LEN: {sock_bytes!r}")
        finally:
            lds.shred_and_remove(app_home / "nonexistent", app_home)
        self.assertFalse(app_home.exists())


if __name__ == "__main__":
    unittest.main()
