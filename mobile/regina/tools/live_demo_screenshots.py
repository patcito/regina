#!/usr/bin/env python3
"""Capture and validate live demo-server screenshots without exposing pairing secrets.

Reads `REGINA_DEMO_PAIR_LINK` strictly from the environment (never argv), masks the
raw link and every derived secret (token, fingerprint, endpoints, core id) via
GitHub Actions `::add-mask::`, writes the link only to a 0600 temp file (shredded
and deleted in a finally block), pairs over the local `$REGINA_APP_HOME/regina-app.sock`
Unix socket, and captures ONLY allowlisted session/terminal screens.
"""

from __future__ import annotations

import argparse
import dataclasses
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Iterable, Sequence
from urllib.parse import unquote_plus

import screenshot_matrix as sm

ALLOWED_SCREENS: tuple[tuple[str, str, int, int, str], ...] = (
    # (basename, label, width, height, layout)
    ("sessions-phone", "Live Sessions (Phone)", 390, 844, "phone"),
    ("terminal-phone", "Live Terminal (Phone)", 390, 844, "phone"),
    ("sessions-desktop", "Live Sessions (Desktop)", 1280, 800, "desktop"),
    ("terminal-desktop", "Live Terminal (Desktop)", 1280, 800, "desktop"),
)

ALLOWED_FILENAMES: frozenset[str] = frozenset(
    f"{name}-{theme}.png"
    for name, _, _, _, _ in ALLOWED_SCREENS
    for theme in sm.THEMES
)

FORBIDDEN_SCREEN_FRAGMENTS: tuple[str, ...] = (
    "connect",
    "pair",
    "manual",
    "host",
    "qr",
    "token",
    "secret",
)

HEX64_RE = re.compile(r"^[0-9a-f]{64}$")


@dataclasses.dataclass(frozen=True)
class PairingInfo:
    address: str
    port: int
    cert_sha256: str
    token: str
    name: str
    tcp_address: str
    quic: tuple[str, ...]
    tcp: tuple[str, ...]
    core_id: str

    def to_control_payload(self, replace: bool = True) -> dict:
        return {
            "pair": {
                "info": {
                    "address": self.address,
                    "port": self.port,
                    "cert_sha256": self.cert_sha256,
                    "token": self.token,
                    "name": self.name,
                    "tcp_address": self.tcp_address,
                    "quic": list(self.quic),
                    "tcp": list(self.tcp),
                    "core_id": self.core_id,
                },
                "replace": replace,
            }
        }


def _normalize_pin(raw: str) -> str:
    cleaned = re.sub(r"[:\s-]", "", raw.strip()).lower()
    if cleaned.startswith("sha256"):
        cleaned = cleaned[len("sha256") :]
    if not HEX64_RE.match(cleaned):
        raise ValueError("pairing link has an invalid certificate fingerprint")
    return cleaned


def _split_host_port(addr: str) -> tuple[str, int]:
    addr = addr.strip()
    if addr.startswith("["):
        end = addr.find("]")
        if end < 0 or end + 2 > len(addr) or addr[end + 1] != ":":
            raise ValueError("pairing link has an invalid IPv6 host:port")
        host = addr[1:end]
        port_s = addr[end + 2 :]
    else:
        if ":" not in addr:
            raise ValueError("pairing link endpoint is missing a port")
        host, port_s = addr.rsplit(":", 1)
    if not host or any(c.isspace() for c in host):
        raise ValueError("pairing link endpoint has an empty or invalid host")
    port = int(port_s)
    if not (1 <= port <= 65535):
        raise ValueError("pairing link endpoint port out of range")
    return host, port


def parse_pairing_link(raw_link: str) -> PairingInfo:
    """Parse a `regina://pair?v=1&...` URI into PairingInfo matching pairing.rs."""
    link = raw_link.strip()
    if link.startswith("regina://pair?"):
        query = link[len("regina://pair?") :]
    elif link.startswith("/pair?"):
        query = link[len("/pair?") :]
    else:
        raise ValueError("input is not a regina://pair?... link")

    query = query.split("#", 1)[0]
    version: str | None = None
    name: str | None = None
    core_id: str | None = None
    pin: str | None = None
    token: str | None = None
    quic: list[str] = []
    tcp: list[str] = []

    for part in query.split("&"):
        if not part:
            continue
        if "=" not in part:
            raise ValueError("malformed query parameter in pairing link")
        k, v = part.split("=", 1)
        val = unquote_plus(v)
        if k == "v":
            version = val
        elif k == "n":
            name = val
        elif k == "id":
            core_id = val
        elif k == "q":
            quic.append(val)
        elif k == "t":
            tcp.append(val)
        elif k == "pin":
            pin = val
        elif k == "tok":
            token = val

    if version != "1":
        raise ValueError("unsupported or missing pairing link version")
    if not pin:
        raise ValueError("pairing link is missing pin")
    cert_sha256 = _normalize_pin(pin)
    if not token or len(token) < 16 or any(c.isspace() for c in token):
        raise ValueError("pairing link has an invalid token")
    candidates = quic or tcp
    if not candidates:
        raise ValueError("pairing link has no endpoint address")
    address, port = _split_host_port(candidates[0])
    for ep in [*quic, *tcp]:
        _split_host_port(ep)

    return PairingInfo(
        address=address,
        port=port,
        cert_sha256=cert_sha256,
        token=token,
        name=(name or "").strip() or address,
        tcp_address=tcp[0] if tcp else "",
        quic=tuple(quic),
        tcp=tuple(tcp),
        core_id=(core_id or "").strip(),
    )


def derive_secret_masks(raw_link: str, info: PairingInfo | None) -> list[str]:
    """Collect every sensitive string that must be masked in CI logs."""
    seen: set[str] = set()
    masks: list[str] = []

    def add(value: str) -> None:
        v = value.strip()
        if len(v) >= 4 and v not in seen:
            seen.add(v)
            masks.append(v)

    add(raw_link)
    if info is not None:
        add(info.token)
        add(info.cert_sha256)
        add(info.cert_sha256.upper())
        colon_fp = ":".join(info.cert_sha256[i : i + 2] for i in range(0, len(info.cert_sha256), 2))
        add(colon_fp)
        add(colon_fp.upper())
        add(info.address)
        if info.tcp_address:
            add(info.tcp_address)
        for ep in (*info.quic, *info.tcp):
            add(ep)
            try:
                host, _ = _split_host_port(ep)
                add(host)
            except ValueError:
                pass
        if info.core_id:
            add(info.core_id)
    return masks


def emit_github_masks(masks: Iterable[str], stream=None) -> None:
    out = stream if stream is not None else sys.stdout
    for secret in masks:
        for line in secret.splitlines():
            if line:
                out.write(f"::add-mask::{line}\n")
    out.flush()


def write_secret_temp_file(secret: str) -> tuple[Path, Path]:
    """Write secret into a 0600 file inside a 0700 temp directory."""
    tmp_dir = Path(tempfile.mkdtemp(prefix="regina-live-pair-"))
    os.chmod(tmp_dir, 0o700)
    secret_path = tmp_dir / "pair-link"
    fd = os.open(secret_path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            fh.write(secret)
    except Exception:
        shred_and_remove(secret_path, tmp_dir)
        raise
    return tmp_dir, secret_path


def shred_and_remove(secret_path: Path, tmp_dir: Path | None = None) -> None:
    """Overwrite a secret temp file with zeros and remove it (and its temp dir)."""
    try:
        if secret_path.is_file():
            size = secret_path.stat().st_size
            with secret_path.open("r+b") as fh:
                fh.write(b"\x00" * max(size, 64))
                fh.flush()
                os.fsync(fh.fileno())
            secret_path.unlink(missing_ok=True)
    finally:
        if tmp_dir is not None and tmp_dir.exists():
            shutil.rmtree(tmp_dir, ignore_errors=True)


def send_control_rpc(sock_path: Path, payload: dict, timeout_s: float = 10.0) -> dict:
    """Send a single JSON-line RPC over `$REGINA_APP_HOME/regina-app.sock`."""
    data = (json.dumps(payload, separators=(",", ":")) + "\n").encode("utf-8")
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
        sock.settimeout(timeout_s)
        sock.connect(str(sock_path))
        sock.sendall(data)
        sock.shutdown(socket.SHUT_WR)
        chunks: list[bytes] = []
        while True:
            buf = sock.recv(4096)
            if not buf:
                break
            chunks.append(buf)
    raw = b"".join(chunks).decode("utf-8", errors="replace").strip()
    if not raw:
        raise RuntimeError("empty reply from regina-app control socket")
    return json.loads(raw.splitlines()[0])


def wait_for_socket(sock_path: Path, timeout_s: float = 20.0) -> None:
    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        if sock_path.exists():
            return
        time.sleep(0.15)
    raise TimeoutError(f"control socket did not appear within {timeout_s:.0f}s")


def enforce_allowlist_and_validate(out_dir: Path, allowed: frozenset[str] = ALLOWED_FILENAMES) -> tuple[list[sm.ShotCheck], list[str]]:
    """Verify ONLY allowlisted session/terminal PNGs exist, and every one is valid and non-blank.

    Any non-allowlisted PNG found under `out_dir` (outside `contact-sheets/`) is deleted
    immediately and recorded as a security violation so it can never be uploaded.
    """
    violations: list[str] = []
    for png in sorted(out_dir.rglob("*.png")):
        rel = png.relative_to(out_dir)
        if rel.parts and rel.parts[0] == "contact-sheets":
            continue
        name = rel.as_posix()
        lower = name.lower()
        if name not in allowed or any(bad in lower for bad in FORBIDDEN_SCREEN_FRAGMENTS):
            png.unlink(missing_ok=True)
            violations.append(f"disallowed screenshot removed before upload: {name}")

    checks: list[sm.ShotCheck] = []
    for basename, _, _, _, _ in ALLOWED_SCREENS:
        for theme in sm.THEMES:
            fname = f"{basename}-{theme}.png"
            if fname in allowed:
                checks.append(sm.validate_png(out_dir / fname, basename, theme))
    return checks, violations


def _run_agent(app_dir: Path, session: str, env: dict[str, str], extra_args: Sequence[str]) -> subprocess.CompletedProcess:
    cmd = ["bun", "--no-env-file", "exact.mjs", "agent", "linux", "--session", session, *extra_args]
    return subprocess.run(cmd, cwd=app_dir, env=env, capture_output=True, text=True)


def capture_live_layout(
    app_dir: Path,
    out_dir: Path,
    secret_path: Path,
    layout: str,
    width: int,
    height: int,
    sessions_name: str,
    terminal_name: str,
) -> None:
    session = f"live-demo-{layout}"
    app_home = out_dir / f".app-home-{layout}"
    shutil.rmtree(app_home, ignore_errors=True)
    app_home.mkdir(parents=True, exist_ok=True)

    env = os.environ.copy()
    # Never leak the pairing link into child process environments.
    env.pop("REGINA_DEMO_PAIR_LINK", None)
    env["REGINA_APP_HOME"] = str(app_home)
    env["REGINA_SETTINGS_FILE"] = "off"
    env["REGINA_NO_OLD_IMPORT"] = "1"
    env["REGINA_NO_SOUND"] = "1"
    env["REGINA_NO_NOTIFY"] = "1"
    env["REGINA_NO_UPDATE_CHECK"] = "1"
    env["REGINA_NO_OPEN"] = "1"
    env["EXACT_FEEDBACK"] = "0"

    sock_path = app_home / "regina-app.sock"
    try:
        # 1. Start the headless Linux host in a persistent session (no secret on argv).
        init_ops = [
            "--reset-storage",
            "--size",
            f"{width}x{height}",
            "clock +1000",
        ]
        if layout == "phone":
            init_ops.extend(
                [
                    "tap open-settings",
                    "clock settle",
                    "tap settings-interface",
                    "clock settle",
                    "tap layout-phone",
                    "back",
                    "clock settle",
                ]
            )
        proc = _run_agent(app_dir, session, env, init_ops)
        if proc.returncode != 0:
            raise RuntimeError(f"failed to start {layout} session (exit {proc.returncode})")

        # 2. Pair via the local Unix socket, reading the link from the 0600 temp file.
        wait_for_socket(sock_path)
        info = parse_pairing_link(secret_path.read_text(encoding="utf-8"))
        reply = send_control_rpc(sock_path, info.to_control_payload(replace=True))
        if reply.get("error"):
            raise RuntimeError(f"live pairing failed: {reply.get('error')}")

        # 3. Wait for live connection + topology sync, then shoot allowlisted sessions screen.
        wait_ops = [
            "clock +1000",
            "clock data",
            "clock +1500",
            "clock data",
            "clock +1500",
            "clock data",
            "clock settle",
            "prefer prefers-color-scheme light",
            "clock settle",
            f"screenshot {out_dir / f'{sessions_name}-light.png'}",
            "prefer prefers-color-scheme dark",
            "clock settle",
            f"screenshot {out_dir / f'{sessions_name}-dark.png'}",
        ]
        proc = _run_agent(app_dir, session, env, wait_ops)
        if proc.returncode != 0:
            raise RuntimeError(f"failed to capture {sessions_name} (exit {proc.returncode})")

        # 4. Open the first live terminal (via control socket ls + open) and shoot terminal screen.
        ls_reply = send_control_rpc(sock_path, {"ls": True})
        terminals = ls_reply.get("terminals") or []
        first_key = None
        for t in terminals:
            key = t.get("key") if isinstance(t, dict) else None
            if key:
                first_key = key
                break
        if first_key:
            send_control_rpc(sock_path, {"do": {"command": "terminal.open", "args": {"id": first_key}}})

        term_ops = [
            "clock +1000",
            "clock data",
            "clock +1000",
            "clock data",
            "clock settle",
            "prefer prefers-color-scheme light",
            "clock settle",
            f"screenshot {out_dir / f'{terminal_name}-light.png'}",
            "prefer prefers-color-scheme dark",
            "clock settle",
            f"screenshot {out_dir / f'{terminal_name}-dark.png'}",
        ]
        proc = _run_agent(app_dir, session, env, term_ops)
        if proc.returncode != 0:
            raise RuntimeError(f"failed to capture {terminal_name} (exit {proc.returncode})")
    finally:
        _run_agent(app_dir, session, env, ["close"])
        shutil.rmtree(app_home, ignore_errors=True)


def render_live_summary(
    checks: Sequence[sm.ShotCheck],
    violations: Sequence[str],
    sheets: Sequence[Path],
    artifact_name: str = "regina-live-demo-screenshots",
) -> str:
    passed = sum(1 for c in checks if c.ok)
    total = len(checks)
    ok = passed == total and total > 0 and not violations
    lines = [
        f"## Regina Live Demo Server Screenshots ({'PASS' if ok else 'FAIL'})",
        "",
        f"- **Screenshots:** {passed}/{total} passed (strict allowlist: session/terminal screens only)",
        f"- **Artifact:** `{artifact_name}` (allowlisted PNGs + `contact-sheets/` + `report.json`)",
        "",
        "| Screen | Theme | Dimensions | Status | Notes |",
        "| --- | --- | --- | --- | --- |",
    ]
    for c in checks:
        dims = f"`{c.width}x{c.height}`" if c.width and c.height else "—"
        lines.append(f"| `{c.screen}` | `{c.theme}` | {dims} | {'PASS' if c.ok else 'FAIL'} | {c.reason or 'ok'} |")
    if violations:
        lines.extend(["", "### Security Allowlist Violations", ""])
        for v in violations:
            lines.append(f"- {v}")
    if sheets:
        lines.extend(["", "### Contact Sheets (in artifact)", ""])
        for s in sheets:
            lines.append(f"- `{s.name}`")
    lines.append("")
    return "\n".join(lines)


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Capture allowlisted screenshots against a live Regina demo server.")
    parser.add_argument("--out", type=Path, required=True, help="Output directory for PNGs, contact sheets, and report.json")
    parser.add_argument("--summary", type=Path, default=None, help="Path to write Markdown summary (e.g. $GITHUB_STEP_SUMMARY)")
    parser.add_argument("--artifact-name", default="regina-live-demo-screenshots")
    args = parser.parse_args(argv)

    raw_link = os.environ.get("REGINA_DEMO_PAIR_LINK", "").strip()
    if not raw_link:
        print("REGINA_DEMO_PAIR_LINK is not set; skipping live demo server screenshots.", flush=True)
        if args.summary is not None:
            with args.summary.open("a", encoding="utf-8") as fh:
                fh.write("## Regina Live Demo Server Screenshots (SKIPPED)\n\n`REGINA_DEMO_PAIR_LINK` is not configured in environment `review-demo`.\n\n")
        return 0

    info: PairingInfo | None = None
    try:
        info = parse_pairing_link(raw_link)
    finally:
        # Always mask the raw link even if parsing failed.
        emit_github_masks(derive_secret_masks(raw_link, info))

    out_dir = args.out.resolve()
    out_dir.mkdir(parents=True, exist_ok=True)
    app_dir = Path(__file__).resolve().parent.parent

    tmp_dir, secret_path = write_secret_temp_file(raw_link)
    capture_errors: list[str] = []
    try:
        for layout, w, h, sess_name, term_name in (
            ("phone", 390, 844, "sessions-phone", "terminal-phone"),
            ("desktop", 1280, 800, "sessions-desktop", "terminal-desktop"),
        ):
            try:
                capture_live_layout(app_dir, out_dir, secret_path, layout, w, h, sess_name, term_name)
            except Exception as exc:  # noqa: BLE001
                capture_errors.append(f"{layout}: {exc}")
    finally:
        shred_and_remove(secret_path, tmp_dir)

    checks, violations = enforce_allowlist_and_validate(out_dir)
    all_violations = [*violations, *capture_errors]

    sheets_dir = out_dir / "contact-sheets"
    sheets: list[Path] = []
    if not violations:
        for theme in sm.THEMES:
            tiles = [
                (label, out_dir / f"{basename}-{theme}.png")
                for basename, label, _, _, _ in ALLOWED_SCREENS
            ]
            sheet = sm.build_contact_sheet(
                f"Regina Live Demo Server — {theme.title()}",
                tiles,
                sheets_dir / f"live-demo-{theme}.png",
                cols=2,
                thumb_w=420,
                thumb_h=420,
            )
            if sheet:
                sheets.append(sheet)

    ok = all(c.ok for c in checks) and len(checks) == len(ALLOWED_FILENAMES) and not all_violations
    report = {
        "ok": ok,
        "checks": [dataclasses.asdict(c) for c in checks],
        "violations": all_violations,
    }
    (out_dir / "report.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")

    summary_md = render_live_summary(checks, all_violations, sheets, artifact_name=args.artifact_name)
    (out_dir / "summary.md").write_text(summary_md, encoding="utf-8")
    if args.summary is not None:
        with args.summary.open("a", encoding="utf-8") as fh:
            fh.write(summary_md)

    return 0 if ok else 1


if __name__ == "__main__":
    raise SystemExit(main())
