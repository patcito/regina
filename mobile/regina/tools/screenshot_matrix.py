#!/usr/bin/env python3
"""Run, validate, and stitch Regina headless screenshots across a screen-size matrix.

Calls `tools/screenshots.sh` for each profile (width x height x layout x light/dark),
validates every expected PNG is present, readable, and non-blank (pixel variance and
distinct-colour checks), generates per-profile and master overview contact sheets,
and writes a Markdown summary suitable for `$GITHUB_STEP_SUMMARY`.
"""

from __future__ import annotations

import argparse
import dataclasses
import json
import os
import subprocess
import sys
import time
from pathlib import Path
from typing import Iterable, Sequence

from PIL import Image, ImageDraw, ImageFont, ImageStat

THEMES: tuple[str, ...] = ("light", "dark")
MIN_CHANNEL_STDDEV = 2.0
MIN_UNIQUE_COLORS = 3


@dataclasses.dataclass(frozen=True)
class Profile:
    id: str
    label: str
    width: int
    height: int
    layout: str  # "phone" | "desktop"
    scale: int = 1

    @property
    def size(self) -> str:
        return f"{self.width}x{self.height}"

    @property
    def primary_screen(self) -> str:
        return "home" if self.layout == "phone" else "spaces"


MATRIX: tuple[Profile, ...] = (
    Profile("small-android-360x640-phone", "Small Android", 360, 640, "phone"),
    Profile("iphone-se-375x667-phone", "iPhone SE", 375, 667, "phone"),
    Profile("iphone-390x844-phone", "iPhone", 390, 844, "phone"),
    Profile("pro-max-430x932-phone", "Pro Max", 430, 932, "phone"),
    Profile("foldable-673x841-phone", "Foldable", 673, 841, "phone"),
    Profile("tablet-768x1024-phone", "Tablet", 768, 1024, "phone"),
    Profile("ipad-1024x1366-phone", "iPad (Phone)", 1024, 1366, "phone"),
    Profile("ipad-1024x1366-desktop", "iPad (Desktop)", 1024, 1366, "desktop"),
    Profile("desktop-1280x800-desktop", "Desktop 1280x800", 1280, 800, "desktop"),
    Profile("desktop-1920x1080-desktop", "Desktop 1920x1080", 1920, 1080, "desktop"),
)

MACOS_MATRIX: tuple[Profile, ...] = (
    Profile("macos-1280x800-1x", "macOS 1280x800", 1280, 800, "desktop", scale=1),
    Profile("macos-1280x800-2x", "macOS 1280x800 (Retina 2x)", 1280, 800, "desktop", scale=2),
    Profile("macos-1920x1080-1x", "macOS 1920x1080", 1920, 1080, "desktop", scale=1),
)

WINDOWS_MATRIX: tuple[Profile, ...] = (
    Profile("windows-1280x800", "Windows 1280x800", 1280, 800, "desktop", scale=1),
    Profile("windows-1920x1080", "Windows 1920x1080", 1920, 1080, "desktop", scale=1),
)

HOST_MATRICES: dict[str, tuple[Profile, ...]] = {
    "linux": MATRIX,
    "macos": MACOS_MATRIX,
    "windows": WINDOWS_MATRIX,
}


@dataclasses.dataclass
class ShotCheck:
    screen: str
    theme: str
    path: str
    ok: bool
    reason: str = ""
    width: int = 0
    height: int = 0
    max_stddev: float = 0.0
    unique_colors: int = 0


@dataclasses.dataclass
class ProfileResult:
    profile: Profile
    exit_code: int
    elapsed_s: float
    checks: list[ShotCheck]
    error: str = ""

    @property
    def passed(self) -> int:
        return sum(1 for c in self.checks if c.ok)

    @property
    def failed(self) -> int:
        return sum(1 for c in self.checks if not c.ok)

    @property
    def ok(self) -> bool:
        return self.exit_code == 0 and self.failed == 0 and len(self.checks) > 0


def validate_png(path: Path, screen: str, theme: str) -> ShotCheck:
    """Validate that a screenshot PNG exists, decodes cleanly, and is not blank/single-colour."""
    if not path.is_file():
        return ShotCheck(screen=screen, theme=theme, path=str(path), ok=False, reason="missing PNG")
    if path.stat().st_size == 0:
        return ShotCheck(screen=screen, theme=theme, path=str(path), ok=False, reason="empty PNG (0 bytes)")

    try:
        with Image.open(path) as raw:
            raw.load()
            w, h = raw.size
            if w <= 0 or h <= 0:
                return ShotCheck(
                    screen=screen, theme=theme, path=str(path), ok=False, reason=f"invalid dimensions {w}x{h}"
                )
            rgb = raw.convert("RGB")
            stat = ImageStat.Stat(rgb)
            max_std = max(stat.stddev) if stat.stddev else 0.0
            # Fast distinct-colour check on a 128x128 thumbnail so large 1080p PNGs stay snappy.
            sample = rgb.resize((min(w, 128), min(h, 128)), Image.Resampling.NEAREST)
            colors = sample.getcolors(maxcolors=256)
            unique = len(colors) if colors is not None else 256
    except Exception as exc:  # noqa: BLE001
        return ShotCheck(screen=screen, theme=theme, path=str(path), ok=False, reason=f"corrupt PNG: {exc}")

    if unique < MIN_UNIQUE_COLORS or max_std < MIN_CHANNEL_STDDEV:
        return ShotCheck(
            screen=screen,
            theme=theme,
            path=str(path),
            ok=False,
            reason=f"blank/single-colour image (stddev={max_std:.2f}, colors={unique})",
            width=w,
            height=h,
            max_stddev=round(max_std, 2),
            unique_colors=unique,
        )

    return ShotCheck(
        screen=screen,
        theme=theme,
        path=str(path),
        ok=True,
        width=w,
        height=h,
        max_stddev=round(max_std, 2),
        unique_colors=unique,
    )


def validate_profile_dir(
    profile: Profile,
    profile_dir: Path,
    screens: Sequence[str],
    themes: Sequence[str] = THEMES,
    exit_code: int = 0,
    elapsed_s: float = 0.0,
    error: str = "",
) -> ProfileResult:
    checks = [
        validate_png(profile_dir / f"{screen}-{theme}.png", screen, theme)
        for screen in screens
        for theme in themes
    ]
    return ProfileResult(
        profile=profile,
        exit_code=exit_code,
        elapsed_s=elapsed_s,
        checks=checks,
        error=error,
    )


def _load_font(size: int) -> ImageFont.ImageFont:
    candidates = (
        "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/TTF/DejaVuSans-Bold.ttf",
    )
    for fp in candidates:
        if os.path.isfile(fp):
            try:
                return ImageFont.truetype(fp, size)
            except OSError:
                pass
    return ImageFont.load_default()


def build_contact_sheet(
    title: str,
    tiles: Sequence[tuple[str, Path]],
    out_path: Path,
    *,
    cols: int = 3,
    thumb_w: int = 360,
    thumb_h: int = 360,
) -> Path | None:
    """Stitch labelled PNG thumbnails into a single dark-canvas contact sheet."""
    existing = [(label, p) for label, p in tiles if p.is_file() and p.stat().st_size > 0]
    if not existing:
        return None

    pad = 20
    header_h = 56
    label_h = 28
    cell_w = thumb_w + pad
    cell_h = thumb_h + label_h + pad
    cols = max(1, min(cols, len(existing)))
    rows = (len(existing) + cols - 1) // cols

    canvas_w = pad + cols * cell_w
    canvas_h = header_h + pad + rows * cell_h
    bg = (20, 18, 34)       # #141222
    card_bg = (29, 25, 45)  # #1d192d
    border = (69, 59, 89)   # #453b59
    fg = (250, 244, 255)    # #faf4ff
    muted = (195, 185, 209) # #c3b9d1

    sheet = Image.new("RGB", (canvas_w, canvas_h), bg)
    draw = ImageDraw.Draw(sheet)
    title_font = _load_font(22)
    label_font = _load_font(13)
    draw.text((pad, 16), title, fill=fg, font=title_font)

    for idx, (label, path) in enumerate(existing):
        col = idx % cols
        row = idx // cols
        x0 = pad + col * cell_w
        y0 = header_h + pad + row * cell_h
        draw.rectangle([x0, y0, x0 + thumb_w, y0 + thumb_h + label_h], fill=card_bg, outline=border, width=1)
        try:
            with Image.open(path) as im:
                im = im.convert("RGB")
                im.thumbnail((thumb_w - 8, thumb_h - 8), Image.Resampling.LANCZOS)
                ox = x0 + (thumb_w - im.width) // 2
                oy = y0 + (thumb_h - im.height) // 2
                sheet.paste(im, (ox, oy))
        except Exception as exc:  # noqa: BLE001
            draw.text((x0 + 10, y0 + 10), f"ERR: {exc}", fill=(255, 120, 120), font=label_font)
        draw.text((x0 + 8, y0 + thumb_h + 6), label, fill=muted, font=label_font)

    out_path.parent.mkdir(parents=True, exist_ok=True)
    sheet.save(out_path, format="PNG", optimize=True)
    return out_path


def render_summary_markdown(
    results: Sequence[ProfileResult],
    suite: str,
    contact_sheets: Sequence[Path],
    artifact_name: str = "regina-screenshots",
) -> str:
    total_checks = sum(len(r.checks) for r in results)
    total_passed = sum(r.passed for r in results)
    total_failed = sum(r.failed for r in results)
    crashed = [r for r in results if r.exit_code != 0]
    overall_ok = total_failed == 0 and not crashed and total_checks > 0

    lines: list[str] = [
        f"## Regina Screenshot Matrix ({'PASS' if overall_ok else 'FAIL'})",
        "",
        f"- **Suite:** `{suite}` | **Profiles:** {len(results)} | **Screenshots:** {total_passed}/{total_checks} passed",
        f"- **Artifact:** `{artifact_name}` (raw PNGs + `contact-sheets/` + `report.json`)",
        "",
        "| Profile | Size | Layout | Themes | Screens | Duration | Status |",
        "| --- | --- | --- | --- | ---: | ---: | --- |",
    ]

    for r in results:
        status = "PASS" if r.ok else (f"CRASH (exit {r.exit_code})" if r.exit_code != 0 else f"FAIL ({r.failed})")
        lines.append(
            f"| {r.profile.label} | `{r.profile.size}` | `{r.profile.layout}` | light, dark "
            f"| {r.passed}/{len(r.checks)} | {r.elapsed_s:.1f}s | {status} |"
        )

    failures: list[str] = []
    for r in results:
        if r.exit_code != 0:
            failures.append(f"- **{r.profile.label} (`{r.profile.size}`, `{r.profile.layout}`):** exited {r.exit_code}: `{r.error.strip()[:240]}`")
        for c in r.checks:
            if not c.ok:
                failures.append(
                    f"- **{r.profile.label} (`{r.profile.size}`, `{r.profile.layout}`) · `{c.screen}-{c.theme}.png`:** {c.reason}"
                )

    if failures:
        lines.extend(["", "### Failures", ""])
        lines.extend(failures)

    if contact_sheets:
        lines.extend(["", "### Contact Sheets (in artifact)", ""])
        for sheet in contact_sheets:
            lines.append(f"- `{sheet.name}`")

    lines.append("")
    return "\n".join(lines)


def _bash_exe() -> str:
    if os.name == "nt":
        for candidate in (
            os.environ.get("BASH_EXE", ""),
            r"C:\Program Files\Git\bin\bash.exe",
            r"C:\Program Files\Git\usr\bin\bash.exe",
        ):
            if candidate and os.path.isfile(candidate):
                return candidate
    return "bash"


def list_screens(script: Path, layout: str, suite: str) -> list[str]:
    proc = subprocess.run(
        [_bash_exe(), script.as_posix(), "--list-screens", "--layout", layout, "--suite", suite],
        check=True,
        capture_output=True,
        text=True,
    )
    return [line.strip() for line in proc.stdout.splitlines() if line.strip()]


def run_profile(script: Path, profile: Profile, suite: str, out_dir: Path, host: str = "linux") -> ProfileResult:
    screens = list_screens(script, profile.layout, suite)
    profile_dir = out_dir / profile.id
    profile_dir.mkdir(parents=True, exist_ok=True)
    env = os.environ.copy()
    env.setdefault("REGINA_NO_OLD_IMPORT", "1")
    env.setdefault("REGINA_NO_SOUND", "1")
    env.setdefault("REGINA_NO_NOTIFY", "1")
    env.setdefault("REGINA_NO_UPDATE_CHECK", "1")
    env.setdefault("REGINA_NO_OPEN", "1")
    env.setdefault("EXACT_FEEDBACK", "0")
    env["REGINA_APP_HOME"] = str(profile_dir / ".app-home")

    cmd = [
        _bash_exe(),
        script.as_posix(),
        "--host",
        host,
        "--width",
        str(profile.width),
        "--height",
        str(profile.height),
        "--layout",
        profile.layout,
        "--theme",
        "both",
        "--suite",
        suite,
        "--out",
        profile_dir.as_posix(),
    ]
    if profile.scale > 1:
        cmd.extend(["--scale", str(profile.scale)])

    start = time.monotonic()
    proc = subprocess.run(
        cmd,
        env=env,
        capture_output=True,
        text=True,
    )
    elapsed = time.monotonic() - start
    # Remove scratch app-home so artifacts stay clean PNGs.
    app_home = profile_dir / ".app-home"
    if app_home.exists():
        import shutil
        shutil.rmtree(app_home, ignore_errors=True)

    err = (proc.stderr or proc.stdout or "").strip() if proc.returncode != 0 else ""
    return validate_profile_dir(
        profile=profile,
        profile_dir=profile_dir,
        screens=screens,
        themes=THEMES,
        exit_code=proc.returncode,
        elapsed_s=elapsed,
        error=err,
    )


def select_profiles(ids: Iterable[str] | None, host: str = "linux") -> list[Profile]:
    base = HOST_MATRICES[host]
    if not ids:
        return list(base)
    wanted = set(ids)
    selected = [p for p in base if p.id in wanted]
    missing = wanted - {p.id for p in selected}
    if missing:
        raise ValueError(f"Unknown profile id(s) for host {host}: {', '.join(sorted(missing))}")
    return selected


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Run and validate the Regina screenshot matrix.")
    parser.add_argument("--host", choices=("linux", "macos", "windows"), default="linux")
    parser.add_argument("--suite", choices=("core", "full"), default="core")
    parser.add_argument("--out", type=Path, required=True, help="Output directory for PNGs, contact sheets, and report.json")
    parser.add_argument("--summary", type=Path, default=None, help="Path to write Markdown summary (e.g. $GITHUB_STEP_SUMMARY)")
    parser.add_argument("--profiles", nargs="*", default=None, help="Optional subset of profile IDs to run")
    parser.add_argument("--artifact-name", default="regina-screenshots")
    args = parser.parse_args(argv)

    script = Path(__file__).resolve().parent / "screenshots.sh"
    out_dir = args.out.resolve()
    out_dir.mkdir(parents=True, exist_ok=True)
    profiles = select_profiles(args.profiles, host=args.host)

    results: list[ProfileResult] = []
    for profile in profiles:
        scale_note = f", {profile.scale}x" if profile.scale > 1 else ""
        print(f"=== [{args.host}] {profile.label} ({profile.size}, {profile.layout}{scale_note}) ===", flush=True)
        res = run_profile(script, profile, args.suite, out_dir, host=args.host)
        results.append(res)
        status = "PASS" if res.ok else "FAIL"
        print(f"    -> {status} ({res.passed}/{len(res.checks)} PNGs, {res.elapsed_s:.1f}s)", flush=True)
        if not res.ok:
            if res.error:
                print(f"    stderr: {res.error[:400]}", file=sys.stderr, flush=True)
            for c in res.checks:
                if not c.ok:
                    print(f"    FAIL {c.screen}-{c.theme}.png: {c.reason}", file=sys.stderr, flush=True)

    # Generate per-profile and master overview contact sheets.
    sheets_dir = out_dir / "contact-sheets"
    generated_sheets: list[Path] = []
    for theme in THEMES:
        overview_tiles = [
            (
                f"{r.profile.label} ({r.profile.size} {r.profile.layout})",
                out_dir / r.profile.id / f"{r.profile.primary_screen}-{theme}.png",
            )
            for r in results
        ]
        sheet = build_contact_sheet(
            f"Regina Screenshot Matrix Overview — {theme.title()}",
            overview_tiles,
            sheets_dir / f"overview-{theme}.png",
            cols=5,
            thumb_w=320,
            thumb_h=340,
        )
        if sheet:
            generated_sheets.append(sheet)

    for r in results:
        for theme in THEMES:
            tiles = [
                (c.screen, Path(c.path))
                for c in r.checks
                if c.theme == theme
            ]
            sheet = build_contact_sheet(
                f"{r.profile.label} · {r.profile.size} ({r.profile.layout}) — {theme.title()}",
                tiles,
                sheets_dir / f"{r.profile.id}-{theme}.png",
                cols=3,
                thumb_w=360,
                thumb_h=360,
            )
            if sheet:
                generated_sheets.append(sheet)

    # Write machine-readable JSON report.
    report = {
        "suite": args.suite,
        "ok": all(r.ok for r in results),
        "profiles": [
            {
                "id": r.profile.id,
                "label": r.profile.label,
                "width": r.profile.width,
                "height": r.profile.height,
                "layout": r.profile.layout,
                "exit_code": r.exit_code,
                "elapsed_s": round(r.elapsed_s, 2),
                "ok": r.ok,
                "error": r.error,
                "checks": [dataclasses.asdict(c) for c in r.checks],
            }
            for r in results
        ],
    }
    (out_dir / "report.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")

    summary_md = render_summary_markdown(results, args.suite, generated_sheets, artifact_name=args.artifact_name)
    (out_dir / "summary.md").write_text(summary_md, encoding="utf-8")
    if args.summary is not None:
        with args.summary.open("a", encoding="utf-8") as fh:
            fh.write(summary_md)

    return 0 if all(r.ok for r in results) else 1


if __name__ == "__main__":
    raise SystemExit(main())
