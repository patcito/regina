#!/usr/bin/env python3
"""Unit tests for screenshot_matrix.py (validator, contact sheets, and summary)."""

from __future__ import annotations

import subprocess
import tempfile
import unittest
from pathlib import Path

from PIL import Image, ImageDraw

import screenshot_matrix as sm


def _make_rich_png(path: Path, size: tuple[int, int] = (200, 300), bg=(20, 18, 34)) -> None:
    im = Image.new("RGB", size, bg)
    draw = ImageDraw.Draw(im)
    draw.rectangle([10, 10, size[0] - 10, 50], fill=(120, 90, 220))
    draw.rectangle([10, 70, size[0] - 10, 130], fill=(45, 40, 70))
    draw.rectangle([10, 150, size[0] - 10, 220], fill=(230, 220, 250))
    im.save(path, format="PNG")


def _make_blank_png(path: Path, size: tuple[int, int] = (200, 300), color=(0, 0, 0)) -> None:
    Image.new("RGB", size, color).save(path, format="PNG")


class ScreenshotMatrixTests(unittest.TestCase):
    def test_matrix_covers_all_required_sizes_and_dual_ipad_layouts(self) -> None:
        entries = {(p.width, p.height, p.layout) for p in sm.MATRIX}
        required = {
            (360, 640, "phone"),
            (375, 667, "phone"),
            (390, 844, "phone"),
            (430, 932, "phone"),
            (673, 841, "phone"),
            (768, 1024, "phone"),
            (1024, 1366, "phone"),
            (1024, 1366, "desktop"),
            (1280, 800, "desktop"),
            (1920, 1080, "desktop"),
        }
        self.assertTrue(required.issubset(entries))

        macos_entries = {(p.width, p.height, p.layout, p.scale) for p in sm.MACOS_MATRIX}
        self.assertIn((1280, 800, "desktop", 1), macos_entries)
        self.assertIn((1280, 800, "desktop", 2), macos_entries)
        self.assertIn((1920, 1080, "desktop", 1), macos_entries)

        win_entries = {(p.width, p.height, p.layout, p.scale) for p in sm.WINDOWS_MATRIX}
        self.assertIn((1280, 800, "desktop", 1), win_entries)
        self.assertIn((1920, 1080, "desktop", 1), win_entries)

    def test_validate_png_rejects_missing_corrupt_and_blank_images(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)

            missing = sm.validate_png(root / "nope.png", "home", "light")
            self.assertFalse(missing.ok)
            self.assertIn("missing", missing.reason)

            empty = root / "empty.png"
            empty.write_bytes(b"")
            res_empty = sm.validate_png(empty, "home", "light")
            self.assertFalse(res_empty.ok)
            self.assertIn("empty", res_empty.reason)

            corrupt = root / "corrupt.png"
            corrupt.write_bytes(b"not-a-png")
            res_corrupt = sm.validate_png(corrupt, "home", "light")
            self.assertFalse(res_corrupt.ok)
            self.assertIn("corrupt", res_corrupt.reason)

            blank = root / "blank.png"
            _make_blank_png(blank, color=(20, 20, 20))
            res_blank = sm.validate_png(blank, "home", "dark")
            self.assertFalse(res_blank.ok)
            self.assertIn("blank/single-colour", res_blank.reason)

            good = root / "good.png"
            _make_rich_png(good)
            res_good = sm.validate_png(good, "home", "dark")
            self.assertTrue(res_good.ok)
            self.assertEqual((res_good.width, res_good.height), (200, 300))

    def test_contact_sheet_and_summary_generation(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            p = sm.MATRIX[0]
            pdir = root / p.id
            pdir.mkdir()
            for screen in ("home", "terminal"):
                for theme in sm.THEMES:
                    _make_rich_png(pdir / f"{screen}-{theme}.png")

            res = sm.validate_profile_dir(p, pdir, ["home", "terminal"], elapsed_s=3.4)
            self.assertTrue(res.ok)
            self.assertEqual(res.passed, 4)

            sheet = sm.build_contact_sheet(
                "Test Sheet",
                [("home", pdir / "home-dark.png"), ("terminal", pdir / "terminal-dark.png")],
                root / "sheet.png",
                cols=2,
                thumb_w=160,
                thumb_h=160,
            )
            self.assertIsNotNone(sheet)
            assert sheet is not None
            self.assertTrue(sheet.is_file())
            with Image.open(sheet) as im:
                self.assertGreater(im.width, 300)
                self.assertGreater(im.height, 200)

            md = sm.render_summary_markdown([res], "core", [sheet])
            self.assertIn("PASS", md)
            self.assertIn("360x640", md)
            self.assertIn("sheet.png", md)

    def test_profile_crash_marks_result_failed(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            p = sm.MATRIX[0]
            res = sm.validate_profile_dir(p, root, ["home"], exit_code=1, error="segfault")
            self.assertFalse(res.ok)
            md = sm.render_summary_markdown([res], "core", [])
            self.assertIn("FAIL", md)
            self.assertIn("CRASH (exit 1)", md)
            self.assertIn("segfault", md)

    def test_screenshots_sh_list_screens_and_syntax(self) -> None:
        script = Path(__file__).resolve().parent / "screenshots.sh"
        subprocess.run(["bash", "-n", str(script)], check=True)
        phone_core = sm.list_screens(script, "phone", "core")
        desktop_core = sm.list_screens(script, "desktop", "core")
        self.assertIn("home", phone_core)
        self.assertIn("spaces", desktop_core)
        self.assertGreaterEqual(len(phone_core), 6)
        self.assertGreaterEqual(len(desktop_core), 6)


if __name__ == "__main__":
    unittest.main()
