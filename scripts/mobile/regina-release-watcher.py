#!/usr/bin/env python3
"""Regina automated Android + iOS release watcher for vm-ft.

Polls patcito/regina for published GitHub Releases matching vX.Y.Z:

1. Android (>= REGINA_MIN_VERSION, default 0.1.68) without a signed .aab asset:
   - Builds & signs BOTH Play Store AAB (regina-<X.Y.Z>-android.aab) and sideload
     universal APK (regina-<X.Y.Z>-android.apk + .sha256) using the local signing
     keystore on vm-ft (~/.local/share/regina/android-local.keystore).
   - Verifies signatures & manifests, copies the sideload APK + .sha256 into
     ~/apk-outbox/, updates SHA256SUMS.txt preserving existing desktop checksums,
     uploads Android assets to the GitHub Release, and dispatches play-release.yml.

2. iOS (>= REGINA_IOS_MIN_VERSION, default 0.1.72, independent state bucket):
   - Queries App Store Connect for the highest existing CFBundleVersion on
     com.patcito.regina and picks a strictly higher monotonic build number.
   - Builds the unsigned iOS device .ipa from the exact release tag with
     CFBundleShortVersionString=<X.Y.Z> and CFBundleVersion=<build_number>.
   - Signs locally on vm-ft via rcodesign using ~/.config/regina-ios-signing/
     (all Apple signing keys & ASC API key stay strictly on vm-ft, never in GitHub).
   - Verifies Info.plist, embedded App Store provisioning profile, and CMS
     signatures on the main app bundle and all nested frameworks.
   - Uploads directly to App Store Connect via REST API v1 buildUploads and polls
     until processingState == VALID (upload-only; NEVER auto-submits for review
     or touches existing App Store submissions).
   - Posts version, build number, ASC Build ID, and SHA-256 to FT Latptop Infra
     via ~/.bin/tg-send-agy --infra tagging @ftLaptopInfraBot.

Concurrency & fault isolation:
  - Non-blocking per-watcher flock (~/.local/state/regina-release-watcher/watcher.lock)
    prevents overlapping timer invocations.
  - Shared heavy-build flock (~/.local/state/vm-ft-heavy-build.lock, shared with
    louisblox-release-watcher.py) ensures at most one heavy build runs at a time.
  - Android (`processed`/`failures`) and iOS (`iosProcessed`/`iosFailures`) state
    are tracked independently in state.json so a failure in one never blocks the other.
"""

from __future__ import annotations

import argparse
import base64
import fcntl
import hashlib
import json
import os
import plistlib
import re
import shutil
import subprocess
import tempfile
import time
import urllib.error
import urllib.request
import zipfile
from datetime import datetime, timedelta, timezone
from pathlib import Path
from typing import Any, Callable

REPO = os.environ.get("REGINA_REPO", "patcito/regina")
PACKAGE_NAME = "com.patcito.regina"
EXPECTED_CERT_SHA1 = "A9:85:6E:45:E2:0C:36:4A:A5:08:A3:EF:02:26:5F:86:4C:30:D6:F4"
PLAY_WORKFLOW = "play-release.yml"
TAG_RE = re.compile(r"^v(\d+)\.(\d+)\.(\d+)$")

# Minutes since 2026-01-01T00:00:00Z (same epoch as scripts/mobile/lib.sh).
BUILD_EPOCH = 1767225600
# Current Google Play production versionCode (v0.1.56 = 498389).
PLAY_PROD_VERSION_CODE_FLOOR = 498389
# Latest manually uploaded App Store Connect build (v0.1.71 = 510830).
IOS_BUILD_NUMBER_FLOOR = 510830

DEFAULT_MIN_VERSION = os.environ.get("REGINA_MIN_VERSION", "0.1.68")
DEFAULT_IOS_MIN_VERSION = os.environ.get("REGINA_IOS_MIN_VERSION", "0.1.72")
IOS_ENABLED_DEFAULT = os.environ.get("REGINA_IOS_ENABLED", "1").strip().lower() not in ("0", "false", "no", "off")
MAX_FAILURES_PER_TAG = int(os.environ.get("REGINA_MAX_FAILURES_PER_TAG", "3"))
BACKOFF_MINUTES = (15, 60, 240)

ASC_API_BASE = "https://api.appstoreconnect.apple.com"
DEFAULT_ASC_APP_ID = os.environ.get("REGINA_ASC_APP_ID", "6846537072")

HOME = Path.home()
STATE_DIR = Path(os.environ.get("REGINA_WATCHER_STATE_DIR", HOME / ".local/state/regina-release-watcher"))
CACHE_DIR = Path(os.environ.get("REGINA_WATCHER_CACHE_DIR", HOME / ".cache/regina-release-watcher"))
APK_OUTBOX = Path(os.environ.get("REGINA_APK_OUTBOX", HOME / "apk-outbox"))
LOCK_FILE = STATE_DIR / "watcher.lock"
HEAVY_BUILD_LOCK = Path(os.environ.get("VM_FT_HEAVY_BUILD_LOCK", HOME / ".local/state/vm-ft-heavy-build.lock"))
STATE_FILE = STATE_DIR / "state.json"

ANDROID_KEYSTORE = Path(os.environ.get("REGINA_ANDROID_LOCAL_KEY", HOME / ".local/share/regina/android-local.keystore"))
ANDROID_KEYSTORE_PASS = Path(os.environ.get("REGINA_ANDROID_LOCAL_KEY_PASS", f"{ANDROID_KEYSTORE}.pass"))
ANDROID_KEY_ALIAS = os.environ.get("REGINA_ANDROID_KEY_ALIAS", "regina-local")
BUNDLETOOL_JAR = Path(os.environ.get("REGINA_BUNDLETOOL_JAR", HOME / ".local/share/bundletool-all.jar"))
ANDROID_SDK = Path(os.environ.get("ANDROID_HOME", "/usr/local/lib/android-sdk"))

IOS_SIGNING_DIR = Path(os.environ.get("REGINA_IOS_SIGNING_DIR", HOME / ".config/regina-ios-signing"))
IOS_P12 = Path(os.environ.get("REGINA_IOS_P12", IOS_SIGNING_DIR / "regina-dist.p12"))
IOS_P12_PASS = Path(os.environ.get("REGINA_IOS_P12_PASSWORD_FILE", IOS_SIGNING_DIR / "p12.pass"))
IOS_PROFILE = Path(os.environ.get("REGINA_IOS_PROFILE", IOS_SIGNING_DIR / "regina-appstore.mobileprovision"))
APPLE_SDK = Path(os.environ.get("EXACT_APPLE_SDK", HOME / ".swiftpm/swift-sdks/darwin.artifactbundle"))
ASC_ENV_FILE = Path(os.environ.get("REGINA_ASC_ENV_FILE", HOME / ".config/louisblox-ios-signing/asc.env"))
TG_NOTIFY_BIN = Path(os.environ.get("REGINA_TG_NOTIFY_BIN", HOME / ".bin/tg-send-agy"))


class WatcherError(RuntimeError):
    """Raised when validation, build, signing, verification, or upload fails."""


def log(msg: str) -> None:
    ts = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    print(f"[{ts}] {msg}", flush=True)


def run_cmd(
    cmd: list[str],
    *,
    cwd: Path | None = None,
    env: dict[str, str] | None = None,
    capture: bool = True,
    check: bool = True,
    timeout: int | None = None,
) -> subprocess.CompletedProcess[str]:
    merged_env = os.environ.copy()
    if env:
        merged_env.update(env)
    proc = subprocess.run(
        cmd,
        cwd=str(cwd) if cwd else None,
        env=merged_env,
        capture_output=capture,
        text=True,
        timeout=timeout,
    )
    if check and proc.returncode != 0:
        parts = []
        if (proc.stdout or "").strip():
            parts.append("stdout:\n" + proc.stdout.strip()[-2000:])
        if (proc.stderr or "").strip():
            parts.append("stderr:\n" + proc.stderr.strip()[-2000:])
        detail = "\n".join(parts) or f"exit code {proc.returncode}"
        raise WatcherError(f"command failed ({' '.join(cmd)}): {detail}")
    return proc


def parse_semver(version: str) -> tuple[int, int, int] | None:
    v = version.strip()
    if v.startswith("v"):
        v = v[1:]
    m = re.fullmatch(r"(\d+)\.(\d+)\.(\d+)", v)
    if not m:
        return None
    return (int(m.group(1)), int(m.group(2)), int(m.group(3)))


def parse_semver_tag(tag: str) -> str | None:
    m = TAG_RE.fullmatch(tag.strip())
    if not m:
        return None
    return f"{m.group(1)}.{m.group(2)}.{m.group(3)}"


def flatten_slurped_pages(pages: list[Any]) -> list[dict[str, Any]]:
    out: list[dict[str, Any]] = []
    for item in pages:
        if isinstance(item, list):
            out.extend(item)
        elif isinstance(item, dict):
            out.append(item)
    return out


def load_state(path: Path = STATE_FILE) -> dict[str, Any]:
    default_state: dict[str, Any] = {
        "processed": {},
        "failures": {},
        "iosProcessed": {},
        "iosFailures": {},
    }
    if not path.is_file():
        return default_state
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
        if isinstance(data, dict) and isinstance(data.get("processed"), dict):
            for key in ("failures", "iosProcessed", "iosFailures"):
                if not isinstance(data.get(key), dict):
                    data[key] = {}
            return data
    except Exception:
        pass
    return default_state


def should_skip_failed_tag(
    tag: str,
    state: dict[str, Any],
    *,
    bucket: str = "failures",
    now: datetime | None = None,
    max_failures: int = MAX_FAILURES_PER_TAG,
) -> tuple[bool, str]:
    failures = state.get(bucket) or {}
    entry = failures.get(tag)
    if not isinstance(entry, dict):
        return False, ""
    count = int(entry.get("count") or 0)
    if count >= max_failures:
        return True, f"reached max failures ({count}/{max_failures}); pass --force to retry"
    next_retry_raw = entry.get("nextRetryAt")
    if next_retry_raw:
        try:
            next_retry = datetime.fromisoformat(str(next_retry_raw).replace("Z", "+00:00"))
            cur = now or datetime.now(timezone.utc)
            if cur < next_retry:
                return True, f"in retry backoff until {next_retry.isoformat()} (attempt {count}/{max_failures})"
        except ValueError:
            pass
    return False, ""


def record_tag_failure(
    tag: str,
    error_msg: str,
    state: dict[str, Any],
    *,
    bucket: str = "failures",
    now: datetime | None = None,
    max_failures: int = MAX_FAILURES_PER_TAG,
) -> dict[str, Any]:
    failures = state.setdefault(bucket, {})
    prev = failures.get(tag) if isinstance(failures.get(tag), dict) else {}
    count = int(prev.get("count") or 0) + 1
    cur = now or datetime.now(timezone.utc)
    idx = min(count - 1, len(BACKOFF_MINUTES) - 1)
    next_retry = cur + timedelta(minutes=BACKOFF_MINUTES[idx])
    entry: dict[str, Any] = {
        "count": count,
        "lastFailedAt": cur.isoformat(),
        "nextRetryAt": None if count >= max_failures else next_retry.isoformat(),
        "lastError": error_msg[:500],
    }
    failures[tag] = entry
    return entry


def save_state(state: dict[str, Any], path: Path = STATE_FILE) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(".tmp")
    tmp.write_text(json.dumps(state, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    os.chmod(tmp, 0o600)
    tmp.replace(path)


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest().lower()


def md5_file(path: Path) -> str:
    h = hashlib.md5()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest().lower()


def compute_version_code(state: dict[str, Any], now_ts: int | None = None) -> int:
    ts = int(time.time()) if now_ts is None else int(now_ts)
    minutes_since_epoch = (ts - BUILD_EPOCH) // 60
    processed = state.get("processed") or {}
    last_vc = 0
    for entry in processed.values():
        if isinstance(entry, dict):
            try:
                last_vc = max(last_vc, int(entry.get("versionCode") or 0))
            except (TypeError, ValueError):
                pass
    return max(minutes_since_epoch, last_vc + 1, PLAY_PROD_VERSION_CODE_FLOOR + 1)


def compute_ios_build_number(
    state: dict[str, Any],
    *,
    asc_max_build: int = 0,
    now_ts: int | None = None,
) -> int:
    ts = int(time.time()) if now_ts is None else int(now_ts)
    minutes_since_epoch = (ts - BUILD_EPOCH) // 60
    processed = state.get("iosProcessed") or {}
    last_bn = 0
    for entry in processed.values():
        if isinstance(entry, dict):
            try:
                last_bn = max(last_bn, int(entry.get("buildNumber") or 0))
            except (TypeError, ValueError):
                pass
    return max(minutes_since_epoch, last_bn + 1, int(asc_max_build) + 1, IOS_BUILD_NUMBER_FLOOR + 1)


def find_eligible_releases(
    repo: str = REPO,
    min_version: str = DEFAULT_MIN_VERSION,
) -> list[dict[str, Any]]:
    min_tuple = parse_semver(min_version)
    if min_tuple is None:
        raise WatcherError(f"invalid min_version: {min_version!r}")

    proc = run_cmd(["gh", "api", "--paginate", "--slurp", f"repos/{repo}/releases"])
    pages = json.loads(proc.stdout or "[]")
    raw = flatten_slurped_pages(pages)
    eligible: list[dict[str, Any]] = []
    for rel in raw:
        if rel.get("draft") or rel.get("prerelease"):
            continue
        tag = rel.get("tag_name") or ""
        ver = parse_semver_tag(tag)
        if ver is None:
            continue
        ver_tuple = parse_semver(ver)
        assert ver_tuple is not None
        if ver_tuple < min_tuple:
            continue
        eligible.append(rel)
    eligible.sort(key=lambda r: parse_semver(r["tag_name"]) or (0, 0, 0))
    return eligible


def release_has_aab(rel: dict[str, Any]) -> bool:
    for asset in rel.get("assets") or []:
        name = (asset or {}).get("name") or ""
        if name.endswith(".aab"):
            return True
    return False


def merge_sha256sums_txt(existing_text: str, updates: dict[str, str]) -> str:
    """Preserve existing SHA256SUMS.txt lines while replacing/appending target filenames."""
    target_names = set(updates.keys())
    kept: list[str] = []
    line_re = re.compile(r"^[0-9a-fA-F]{64}\s+\*?(.+?)\s*$")
    for raw in existing_text.splitlines():
        line = raw.rstrip("\r\n")
        if not line.strip():
            continue
        m = line_re.match(line.strip())
        if m and Path(m.group(1)).name in target_names:
            continue
        kept.append(line)
    for fname, digest in updates.items():
        kept.append(f"{digest.lower()}  {fname}")
    return "\n".join(kept) + "\n"


def find_build_tool(name: str, sdk_root: Path = ANDROID_SDK) -> Path | None:
    build_tools = sdk_root / "build-tools"
    if not build_tools.is_dir():
        return None
    candidates = sorted(build_tools.glob(f"*/{name}"), reverse=True)
    return candidates[0] if candidates else None


def find_aapt2(sdk_root: Path = ANDROID_SDK) -> Path | None:
    return find_build_tool("aapt2", sdk_root)


def find_rcodesign() -> Path | None:
    env_rc = os.environ.get("RCODESIGN")
    if env_rc and Path(env_rc).is_file():
        return Path(env_rc)
    which = shutil.which("rcodesign")
    if which:
        return Path(which)
    candidate = HOME / ".local/bin/rcodesign"
    if candidate.is_file():
        return candidate
    return None


def find_zig() -> str:
    env_zig = os.environ.get("ZIG")
    if env_zig and Path(env_zig).is_file():
        return env_zig
    if shutil.which("mise"):
        proc = run_cmd(["mise", "where", "zig@0.16.0"], check=False)
        if proc.returncode == 0:
            candidate = Path(proc.stdout.strip()) / "zig"
            if candidate.is_file():
                return str(candidate)
    which = shutil.which("zig")
    if which:
        return which
    raise WatcherError("Zig 0.16 not found (set ZIG or install via mise zig@0.16.0)")


def verify_aab(
    aab_path: Path,
    expected_version: str,
    expected_version_code: int,
    expected_sha1: str = EXPECTED_CERT_SHA1,
    bundletool_jar: Path = BUNDLETOOL_JAR,
) -> None:
    run_cmd(["jarsigner", "-verify", str(aab_path)])
    cert_proc = run_cmd(["keytool", "-printcert", "-jarfile", str(aab_path)])
    if expected_sha1.upper() not in cert_proc.stdout.upper():
        raise WatcherError(f"refusing hard: {aab_path.name} cert SHA-1 != {expected_sha1}")

    if not bundletool_jar.is_file():
        raise WatcherError(f"bundletool-all.jar missing at {bundletool_jar}")

    def dump(xpath: str) -> str:
        return run_cmd(
            [
                "java",
                "-jar",
                str(bundletool_jar),
                "dump",
                "manifest",
                f"--bundle={aab_path}",
                f"--xpath={xpath}",
            ]
        ).stdout.strip()

    actual_pkg = dump("/manifest/@package")
    actual_ver = dump("/manifest/@android:versionName")
    actual_vc = dump("/manifest/@android:versionCode")
    if actual_pkg != PACKAGE_NAME:
        raise WatcherError(f"refusing hard: AAB package {actual_pkg!r} != {PACKAGE_NAME!r}")
    if actual_ver != expected_version:
        raise WatcherError(f"refusing hard: AAB versionName {actual_ver!r} != {expected_version!r}")
    if actual_vc != str(expected_version_code):
        raise WatcherError(f"refusing hard: AAB versionCode {actual_vc!r} != {expected_version_code!r}")
    log(f"Verified {aab_path.name}: pkg={actual_pkg} versionName={actual_ver} versionCode={actual_vc} sha1={expected_sha1}")


def verify_apk(
    apk_path: Path,
    expected_version: str,
    expected_version_code: int,
    expected_sha1: str = EXPECTED_CERT_SHA1,
) -> None:
    apksigner = find_build_tool("apksigner")
    if apksigner is None:
        raise WatcherError(f"apksigner not found under {ANDROID_SDK}/build-tools")
    sig_proc = run_cmd([str(apksigner), "verify", "--print-certs", str(apk_path)])
    want_hex = expected_sha1.replace(":", "").lower()
    if want_hex not in sig_proc.stdout.replace(":", "").lower():
        raise WatcherError(f"refusing hard: {apk_path.name} cert SHA-1 != {expected_sha1}")

    aapt2 = find_aapt2()
    if aapt2 is None:
        raise WatcherError(f"aapt2 not found under {ANDROID_SDK}/build-tools")
    badging = run_cmd([str(aapt2), "dump", "badging", str(apk_path)]).stdout
    m = re.search(r"package: name='([^']+)' versionCode='(\d+)' versionName='([^']+)'", badging)
    if not m:
        raise WatcherError(f"unable to parse aapt2 dump badging for {apk_path.name}")
    actual_pkg, actual_vc, actual_ver = m.group(1), m.group(2), m.group(3)
    if actual_pkg != PACKAGE_NAME:
        raise WatcherError(f"refusing hard: APK package {actual_pkg!r} != {PACKAGE_NAME!r}")
    if actual_ver != expected_version:
        raise WatcherError(f"refusing hard: APK versionName {actual_ver!r} != {expected_version!r}")
    if actual_vc != str(expected_version_code):
        raise WatcherError(f"refusing hard: APK versionCode {actual_vc!r} != {expected_version_code!r}")
    log(f"Verified {apk_path.name}: pkg={actual_pkg} versionName={actual_ver} versionCode={actual_vc} sha1={expected_sha1}")


def verify_ipa(
    ipa_path: Path,
    expected_version: str,
    expected_build_number: int,
    *,
    expected_bundle_id: str = PACKAGE_NAME,
    expected_profile: Path | None = None,
    rcodesign: Path | None = None,
) -> dict[str, Any]:
    """Verify Info.plist, embedded provisioning profile, and CMS signatures on app + nested frameworks."""
    rc = rcodesign or find_rcodesign()
    if rc is None:
        raise WatcherError("rcodesign not found; cannot verify iOS IPA signatures")

    with tempfile.TemporaryDirectory(prefix="regina-verify-ipa-") as tmp:
        root = Path(tmp)
        with zipfile.ZipFile(ipa_path, "r") as zf:
            zf.extractall(root)

        payload = root / "Payload"
        apps = sorted(p for p in payload.glob("*.app") if p.is_dir()) if payload.is_dir() else []
        if not apps:
            raise WatcherError(f"refusing hard: no Payload/*.app in {ipa_path.name}")
        app_dir = apps[0]

        plist_path = app_dir / "Info.plist"
        if not plist_path.is_file():
            raise WatcherError(f"refusing hard: missing Info.plist in {app_dir.name}")
        with plist_path.open("rb") as fh:
            info = plistlib.load(fh)

        actual_id = str(info.get("CFBundleIdentifier") or "")
        actual_ver = str(info.get("CFBundleShortVersionString") or "")
        actual_bn = str(info.get("CFBundleVersion") or "")
        if actual_id != expected_bundle_id:
            raise WatcherError(f"refusing hard: IPA CFBundleIdentifier {actual_id!r} != {expected_bundle_id!r}")
        if actual_ver != expected_version:
            raise WatcherError(f"refusing hard: IPA CFBundleShortVersionString {actual_ver!r} != {expected_version!r}")
        if actual_bn != str(expected_build_number):
            raise WatcherError(f"refusing hard: IPA CFBundleVersion {actual_bn!r} != {expected_build_number!r}")
        if not info.get("DTXcode") or not info.get("DTXcodeBuild"):
            raise WatcherError(f"refusing hard: IPA Info.plist missing DTXcode/DTXcodeBuild metadata")

        embedded_prof = app_dir / "embedded.mobileprovision"
        if not embedded_prof.is_file():
            raise WatcherError(f"refusing hard: missing embedded.mobileprovision in {app_dir.name}")
        if expected_profile is not None:
            if not expected_profile.is_file():
                raise WatcherError(f"expected provisioning profile missing: {expected_profile}")
            if embedded_prof.read_bytes() != expected_profile.read_bytes():
                raise WatcherError(f"refusing hard: embedded.mobileprovision does not match {expected_profile}")

        targets = [app_dir]
        fw_dir = app_dir / "Frameworks"
        if fw_dir.is_dir():
            targets.extend(sorted(p for p in fw_dir.glob("*.framework") if p.is_dir()))

        for idx, target in enumerate(targets):
            sig = run_cmd([str(rc), "print-signature-info", str(target)]).stdout
            if "cms:" not in sig or "Apple Distribution" not in sig:
                raise WatcherError(f"refusing hard: {target.name} missing Apple Distribution CMS signature")
            if idx == 0 and ("application-identifier" not in sig or expected_bundle_id not in sig):
                raise WatcherError(f"refusing hard: {target.name} signature missing application-identifier entitlement")

        log(
            f"Verified {ipa_path.name}: bundleId={actual_id} version={actual_ver} "
            f"build={actual_bn} frameworks={len(targets) - 1} DTXcode={info.get('DTXcode')}"
        )
        return {
            "bundleId": actual_id,
            "version": actual_ver,
            "buildNumber": actual_bn,
            "frameworksVerified": len(targets) - 1,
        }


# ---------------------------------------------------------------------------
# App Store Connect REST API v1 (upload-only, never auto-submit)


def load_asc_config(env_file: Path = ASC_ENV_FILE) -> dict[str, str]:
    parsed: dict[str, str] = {}
    if env_file.is_file():
        for raw in env_file.read_text(encoding="utf-8").splitlines():
            line = raw.strip()
            if not line or line.startswith("#") or "=" not in line:
                continue
            k, v = line.split("=", 1)
            parsed[k.strip()] = v.strip().strip('"').strip("'")

    def pick(*keys: str) -> str:
        for k in keys:
            if os.environ.get(k):
                return os.environ[k].strip()
            if parsed.get(k):
                return parsed[k].strip()
        return ""

    key_id = pick("REGINA_ASC_KEY_ID", "ASC_KEY_ID", "LOUISBLOX_ASC_KEY_ID")
    issuer_id = pick("REGINA_ASC_ISSUER_ID", "ASC_ISSUER_ID", "LOUISBLOX_ASC_ISSUER_ID")
    key_path = pick("REGINA_ASC_KEY_PATH", "ASC_KEY_PATH", "LOUISBLOX_ASC_KEY_PATH")
    app_id = pick("REGINA_ASC_APP_ID") or DEFAULT_ASC_APP_ID
    missing = [name for name, val in (("key_id", key_id), ("issuer_id", issuer_id), ("key_path", key_path), ("app_id", app_id)) if not val]
    if missing:
        raise WatcherError(f"ASC config missing {', '.join(missing)} (checked env and {env_file})")
    resolved_key = str(Path(os.path.expanduser(key_path)))
    if not Path(resolved_key).is_file():
        raise WatcherError(f"ASC private key file missing: {resolved_key}")
    return {
        "key_id": key_id,
        "issuer_id": issuer_id,
        "key_path": resolved_key,
        "app_id": app_id,
    }


def _b64u(raw: bytes) -> str:
    return base64.urlsafe_b64encode(raw).rstrip(b"=").decode("ascii")


def make_asc_jwt(*, key_id: str, issuer_id: str, key_path: str) -> str:
    now = int(time.time())
    hdr = _b64u(json.dumps({"alg": "ES256", "kid": key_id, "typ": "JWT"}, separators=(",", ":")).encode("utf-8"))
    pay = _b64u(
        json.dumps(
            {"iss": issuer_id, "iat": now, "exp": now + 1200, "aud": "appstoreconnect-v1"},
            separators=(",", ":"),
        ).encode("utf-8")
    )
    msg = f"{hdr}.{pay}".encode("ascii")
    proc = subprocess.run(
        ["openssl", "dgst", "-sha256", "-sign", key_path],
        input=msg,
        capture_output=True,
        check=False,
    )
    if proc.returncode != 0 or not proc.stdout:
        raise WatcherError("failed to sign ASC JWT with openssl")
    der = proc.stdout
    if len(der) < 8 or der[0] != 0x30:
        raise WatcherError("unexpected DER signature from openssl")
    idx = 2 if der[1] < 0x80 else 2 + (der[1] & 0x7F)
    if der[idx] != 0x02:
        raise WatcherError("unexpected DER R integer marker")
    r_len = der[idx + 1]
    r = der[idx + 2 : idx + 2 + r_len]
    idx = idx + 2 + r_len
    if der[idx] != 0x02:
        raise WatcherError("unexpected DER S integer marker")
    s_len = der[idx + 1]
    s = der[idx + 2 : idx + 2 + s_len]
    sig = r.lstrip(b"\x00").rjust(32, b"\x00") + s.lstrip(b"\x00").rjust(32, b"\x00")
    return f"{hdr}.{pay}.{_b64u(sig)}"


def default_http_request(
    method: str,
    url: str,
    headers: dict[str, str],
    body: bytes | None,
    timeout: int,
) -> tuple[int, bytes]:
    req = urllib.request.Request(url, data=body, headers=headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            return resp.status, resp.read()
    except urllib.error.HTTPError as exc:
        return exc.code, exc.read()


def make_asc_caller(
    asc_cfg: dict[str, str],
    *,
    http_fn: Callable[[str, str, dict[str, str], bytes | None, int], tuple[int, bytes]] = default_http_request,
) -> Callable[[str, str, dict[str, Any] | None], dict[str, Any]]:
    def asc_call(method: str, path: str, payload: dict[str, Any] | None = None) -> dict[str, Any]:
        token = make_asc_jwt(
            key_id=asc_cfg["key_id"],
            issuer_id=asc_cfg["issuer_id"],
            key_path=asc_cfg["key_path"],
        )
        headers = {"Authorization": f"Bearer {token}", "Content-Type": "application/json"}
        body = json.dumps(payload).encode("utf-8") if payload is not None else None
        status, raw = http_fn(method, f"{ASC_API_BASE}{path}", headers, body, 60)
        if status < 200 or status >= 300:
            detail = raw.decode("utf-8", errors="replace")[:1000]
            raise WatcherError(f"ASC API {method} {path} failed (HTTP {status}): {detail}")
        return json.loads(raw.decode("utf-8")) if raw else {}

    return asc_call


def fetch_asc_max_build_number(
    asc_cfg: dict[str, str],
    *,
    asc_call: Callable[[str, str, dict[str, Any] | None], dict[str, Any]] | None = None,
) -> int:
    caller = asc_call or make_asc_caller(asc_cfg)
    app_id = asc_cfg["app_id"]
    resp = caller("GET", f"/v1/builds?filter[app]={app_id}&sort=-uploadedDate&limit=50", None)
    max_num = 0
    for item in resp.get("data") or []:
        ver_str = str((item.get("attributes") or {}).get("version") or "").strip()
        if ver_str.isdigit():
            max_num = max(max_num, int(ver_str))
    return max_num


def upload_ipa_to_asc(
    ipa_path: Path,
    *,
    version: str,
    build_number: int,
    asc_cfg: dict[str, str],
    http_fn: Callable[[str, str, dict[str, str], bytes | None, int], tuple[int, bytes]] = default_http_request,
    sleep_fn: Callable[[float], None] = time.sleep,
) -> dict[str, Any]:
    """Upload a signed .ipa directly to App Store Connect via v1 buildUploads and poll until VALID.

    Upload-only: NEVER creates or modifies App Store version submissions.
    """
    asc_call = make_asc_caller(asc_cfg, http_fn=http_fn)
    app_id = asc_cfg["app_id"]
    build_str = str(build_number)

    log(f"Uploading {ipa_path.name} ({version} / build {build_str}) to App Store Connect (appId={app_id})...")
    upload_resp = asc_call(
        "POST",
        "/v1/buildUploads",
        {
            "data": {
                "type": "buildUploads",
                "attributes": {
                    "cfBundleShortVersionString": version,
                    "cfBundleVersion": build_str,
                    "platform": "IOS",
                },
                "relationships": {"app": {"data": {"type": "apps", "id": app_id}}},
            }
        },
    )
    upload_id = upload_resp["data"]["id"]

    file_size = ipa_path.stat().st_size
    file_resp = asc_call(
        "POST",
        "/v1/buildUploadFiles",
        {
            "data": {
                "type": "buildUploadFiles",
                "attributes": {
                    "assetType": "ASSET",
                    "fileName": ipa_path.name,
                    "fileSize": file_size,
                    "uti": "com.apple.ipa",
                },
                "relationships": {"buildUpload": {"data": {"type": "buildUploads", "id": upload_id}}},
            }
        },
    )
    file_data = file_resp["data"]
    file_id = file_data["id"]
    ops = file_data["attributes"]["uploadOperations"]

    with ipa_path.open("rb") as fh:
        for op in ops:
            fh.seek(int(op["offset"]))
            chunk = fh.read(int(op["length"]))
            op_headers = {h["name"]: h["value"] for h in (op.get("requestHeaders") or [])}
            status, raw = http_fn(op["method"], op["url"], op_headers, chunk, 600)
            if status < 200 or status >= 300:
                detail = raw.decode("utf-8", errors="replace")[:1000]
                raise WatcherError(f"ASC chunk upload failed (HTTP {status}): {detail}")

    log(f"Uploaded {file_size} bytes in {len(ops)} part(s); committing buildUploadFile {file_id}...")
    asc_call(
        "PATCH",
        f"/v1/buildUploadFiles/{file_id}",
        {
            "data": {
                "type": "buildUploadFiles",
                "id": file_id,
                "attributes": {
                    "uploaded": True,
                    "sourceFileChecksums": {"file": {"hash": md5_file(ipa_path), "algorithm": "MD5"}},
                },
            }
        },
    )

    upload_state: dict[str, Any] = {}
    for _ in range(120):
        upload_state = asc_call("GET", f"/v1/buildUploads/{upload_id}", None)["data"]["attributes"]["state"]
        if upload_state.get("state") in ("COMPLETE", "FAILED"):
            break
        sleep_fn(15)

    final_upload_state = upload_state.get("state")
    log(f"ASC buildUpload {upload_id}: {final_upload_state}")
    for kind in ("errors", "warnings", "infos"):
        for item in upload_state.get(kind) or []:
            log(f"  ASC {kind[:-1]} {item.get('code')}: {item.get('description')}")
    if final_upload_state != "COMPLETE":
        raise WatcherError(f"ASC buildUpload {upload_id} did not complete (state={final_upload_state!r})")

    # Poll /v1/builds until Apple marks the build VALID.
    build_id = ""
    processing_state = ""
    for _ in range(90):
        builds = asc_call("GET", f"/v1/builds?filter[app]={app_id}&filter[version]={build_str}", None)
        data = builds.get("data") or []
        if data:
            build_id = str(data[0]["id"])
            processing_state = str((data[0].get("attributes") or {}).get("processingState") or "")
            if processing_state == "VALID":
                log(f"ASC build {build_id} ({version} / {build_str}) reached processingState=VALID")
                return {
                    "uploadId": upload_id,
                    "buildId": build_id,
                    "processingState": processing_state,
                }
            if processing_state in ("FAILED", "INVALID"):
                raise WatcherError(f"ASC build {build_id} failed processing (processingState={processing_state!r})")
        sleep_fn(15)

    raise WatcherError(
        f"ASC build {build_id or upload_id} timed out waiting for processingState=VALID (last={processing_state!r})"
    )


def notify_ios_upload(
    *,
    version: str,
    build_number: int,
    build_id: str,
    sha256: str,
    notify_bin: Path = TG_NOTIFY_BIN,
) -> bool:
    if not notify_bin.is_file():
        log(f"Notification skipped: {notify_bin} not found")
        return False
    msg = (
        f"@ftLaptopInfraBot Regina iOS v{version} (build {build_number}) uploaded to App Store Connect "
        f"(processingState=VALID, buildId={build_id}, sha256={sha256}). "
        "Upload-only — ready to attach to an App Store version."
    )
    proc = run_cmd([str(notify_bin), "--infra", msg], check=False, timeout=30)
    if proc.returncode != 0:
        log(f"WARNING: Telegram notification failed (exit {proc.returncode}): {(proc.stderr or proc.stdout).strip()[:300]}")
        return False
    log(f"Posted iOS upload notification for v{version} ({build_number}) via {notify_bin.name} --infra")
    return True


# ---------------------------------------------------------------------------
# Checkout & builds


def checkout_tag_isolated(repo: str, tag: str, work_dir: Path) -> str:
    if work_dir.exists():
        shutil.rmtree(work_dir)
    work_dir.parent.mkdir(parents=True, exist_ok=True)
    repo_url = f"https://github.com/{repo}.git"
    run_cmd(["git", "clone", "--depth", "1", "--branch", tag, repo_url, str(work_dir)])
    run_cmd(["git", "submodule", "update", "--init", "--depth", "1", "shared/vendor/ghostty"], cwd=work_dir)
    sha = run_cmd(["git", "rev-parse", "HEAD"], cwd=work_dir).stdout.strip()
    log(f"Checked out {repo}@{tag} ({sha[:12]}) + ghostty submodule in {work_dir}")
    return sha


def prepare_exact_sdk(repo_dir: Path, version: str, env: dict[str, str]) -> None:
    stamp = repo_dir / "mobile/regina/.vendor/exact/.git/regina-patches.stamp"
    node_modules = repo_dir / "mobile/regina/node_modules"
    if not stamp.is_file():
        log(f"Fetching Exact SDK for {version}...")
        run_cmd(["bash", "scripts/mobile/fetch-exact"], cwd=repo_dir, env=env, capture=True, timeout=600)
    if not node_modules.is_dir():
        log("Installing mobile/regina JS dependencies (bun install --frozen-lockfile)...")
        run_cmd(["bun", "install", "--frozen-lockfile"], cwd=repo_dir / "mobile/regina", env=env, capture=True, timeout=300)


def find_ndk_home(sdk_root: Path = ANDROID_SDK) -> str:
    if os.environ.get("ANDROID_NDK_HOME"):
        return os.environ["ANDROID_NDK_HOME"]
    ndk_dir = sdk_root / "ndk"
    if ndk_dir.is_dir():
        versions = sorted(p for p in ndk_dir.iterdir() if p.is_dir())
        if versions:
            return str(versions[-1])
    return ""


def build_android_artifacts(
    repo_dir: Path,
    version: str,
    version_code: int,
    out_dir: Path,
) -> tuple[Path, Path]:
    if not ANDROID_KEYSTORE.is_file():
        raise WatcherError(f"Regina Android keystore missing: {ANDROID_KEYSTORE}")
    if not ANDROID_KEYSTORE_PASS.is_file():
        raise WatcherError(f"Regina Android keystore password missing: {ANDROID_KEYSTORE_PASS}")
    store_pass = ANDROID_KEYSTORE_PASS.read_text(encoding="utf-8").strip()
    if not store_pass:
        raise WatcherError(f"Regina Android keystore password file is empty: {ANDROID_KEYSTORE_PASS}")

    staged_dir = repo_dir / "mobile/.build"
    staged_dir.mkdir(parents=True, exist_ok=True)
    staged_ks = staged_dir / "regina-release-upload.keystore"
    shutil.copy2(ANDROID_KEYSTORE, staged_ks)
    os.chmod(staged_ks, 0o600)

    env = {
        "ANDROID_HOME": str(ANDROID_SDK),
        "ANDROID_SDK_ROOT": str(ANDROID_SDK),
        "JAVA_HOME": os.environ.get("JAVA_HOME", "/usr/lib/jvm/java-21-openjdk"),
        "REGINA_NO_SAFEWRAP": "1",
        "EXACT_VERSION": version,
        "EXACT_BUILD_NUMBER": str(version_code),
        "EXACT_KEYSTORE": str(staged_ks),
        "EXACT_KEYSTORE_PASSWORD": store_pass,
        "EXACT_KEY_ALIAS": ANDROID_KEY_ALIAS,
        "EXACT_KEY_PASSWORD": store_pass,
    }
    ndk_home = find_ndk_home()
    if ndk_home:
        env["ANDROID_NDK_HOME"] = ndk_home
    try:
        prepare_exact_sdk(repo_dir, version, env)

        log(f"Building signed Regina Android AAB for v{version} (versionCode {version_code})...")
        aab_proc = run_cmd(
            ["bash", "scripts/mobile/build-native", "android", "--bundle"],
            cwd=repo_dir,
            env=env,
            capture=True,
            timeout=3600,
        )
        built_aab = Path(aab_proc.stdout.strip().splitlines()[-1].strip())
        if not built_aab.is_file():
            raise WatcherError(f"built AAB missing: {built_aab}")

        log(f"Building signed Regina Android universal APK for v{version} (versionCode {version_code})...")
        apk_proc = run_cmd(
            ["bash", "scripts/mobile/build-native", "android"],
            cwd=repo_dir,
            env=env,
            capture=True,
            timeout=3600,
        )
        built_apk = Path(apk_proc.stdout.strip().splitlines()[-1].strip())
        if not built_apk.is_file():
            raise WatcherError(f"built APK missing: {built_apk}")
    finally:
        if staged_ks.exists():
            staged_ks.unlink()

    out_dir.mkdir(parents=True, exist_ok=True)
    final_aab = out_dir / f"regina-{version}-android.aab"
    final_apk = out_dir / f"regina-{version}-android.apk"
    shutil.copy2(built_aab, final_aab)
    shutil.copy2(built_apk, final_apk)

    verify_aab(final_aab, expected_version=version, expected_version_code=version_code)
    verify_apk(final_apk, expected_version=version, expected_version_code=version_code)
    return final_aab, final_apk


def build_and_sign_ios_ipa(
    repo_dir: Path,
    version: str,
    build_number: int,
    out_dir: Path,
) -> Path:
    for label, path in (
        ("iOS distribution .p12", IOS_P12),
        ("iOS .p12 password file", IOS_P12_PASS),
        ("iOS App Store provisioning profile", IOS_PROFILE),
    ):
        if not path.is_file():
            raise WatcherError(f"{label} missing: {path}")
    if not APPLE_SDK.is_dir():
        raise WatcherError(f"EXACT_APPLE_SDK missing: {APPLE_SDK}")
    rcodesign = find_rcodesign()
    if rcodesign is None:
        raise WatcherError("rcodesign not found (expected ~/.local/bin/rcodesign or PATH)")

    zig_bin = find_zig()
    env = {
        "REGINA_NO_SAFEWRAP": "1",
        "EXACT_VERSION": version,
        "EXACT_BUILD_NUMBER": str(build_number),
        "EXACT_APPLE_SDK": str(APPLE_SDK),
        "RCODESIGN": str(rcodesign),
        "ZIG": zig_bin,
    }
    prepare_exact_sdk(repo_dir, version, env)

    log(f"Building unsigned Regina iOS device IPA for v{version} (build {build_number})...")
    ipa_proc = run_cmd(
        ["bash", "scripts/mobile/build-native", "ios"],
        cwd=repo_dir,
        env=env,
        capture=True,
        timeout=3600,
    )
    unsigned_ipa = Path(ipa_proc.stdout.strip().splitlines()[-1].strip())
    if not unsigned_ipa.is_file():
        raise WatcherError(f"built unsigned IPA missing: {unsigned_ipa}")

    out_dir.mkdir(parents=True, exist_ok=True)
    signed_ipa = out_dir / f"regina-{version}-{build_number}-ios-signed.ipa"
    sign_env = {
        "REGINA_IOS_P12": str(IOS_P12),
        "REGINA_IOS_P12_PASSWORD_FILE": str(IOS_P12_PASS),
        "REGINA_IOS_PROFILE": str(IOS_PROFILE),
        "RCODESIGN": str(rcodesign),
    }
    log(f"Signing {unsigned_ipa.name} -> {signed_ipa.name} with rcodesign...")
    run_cmd(
        ["bash", "scripts/mobile/sign-ios", str(unsigned_ipa), "--out", str(signed_ipa)],
        cwd=repo_dir,
        env=sign_env,
        capture=True,
        timeout=600,
    )
    if not signed_ipa.is_file():
        raise WatcherError(f"signed IPA missing after sign-ios: {signed_ipa}")

    verify_ipa(
        signed_ipa,
        expected_version=version,
        expected_build_number=build_number,
        expected_profile=IOS_PROFILE,
        rcodesign=rcodesign,
    )
    return signed_ipa


def process_android_release(
    rel: dict[str, Any],
    *,
    repo: str,
    state: dict[str, Any],
    work_dir: Path,
    commit_sha: str,
    dry_run: bool,
    skip_dispatch: bool,
) -> dict[str, Any]:
    tag = rel["tag_name"]
    version = parse_semver_tag(tag)
    if version is None:
        raise WatcherError(f"invalid semver tag: {tag!r}")

    version_code = compute_version_code(state)
    log(
        f"Processing Android release {tag} (repo={repo}, version={version}, "
        f"versionCode={version_code}, dry_run={dry_run}, skip_dispatch={skip_dispatch})"
    )
    if dry_run:
        log(
            f"DRY-RUN [android]: would build+sign regina-{version}-android.aab & "
            f"regina-{version}-android.apk (versionCode={version_code}), copy to "
            f"{APK_OUTBOX}/regina-{tag}-universal.apk (+ .sha256), update SHA256SUMS.txt, "
            f"upload assets to {tag}, and dispatch {PLAY_WORKFLOW}."
        )
        return {"tag": tag, "version": version, "versionCode": version_code, "dry_run": True}

    out_dir = CACHE_DIR / "artifacts" / tag / "android"
    if out_dir.exists():
        shutil.rmtree(out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)

    try:
        aab_path, apk_path = build_android_artifacts(work_dir, version=version, version_code=version_code, out_dir=out_dir)
        aab_sha256 = sha256_file(aab_path)
        apk_sha256 = sha256_file(apk_path)

        APK_OUTBOX.mkdir(parents=True, exist_ok=True)
        outbox_apk = APK_OUTBOX / f"regina-{tag}-universal.apk"
        outbox_sha = APK_OUTBOX / f"regina-{tag}-universal.apk.sha256"
        shutil.copy2(apk_path, outbox_apk)
        outbox_sha.write_text(f"{apk_sha256}  {outbox_apk.name}\n", encoding="utf-8")
        log(f"Copied sideload APK to {outbox_apk} (sha256={apk_sha256})")

        gh_apk_sha = out_dir / f"{apk_path.name}.sha256"
        gh_apk_sha.write_text(f"{apk_sha256}  {apk_path.name}\n", encoding="utf-8")

        existing_sums = ""
        dl = run_cmd(
            ["gh", "release", "download", tag, "--repo", repo, "--pattern", "SHA256SUMS.txt", "--output", "-"],
            check=False,
        )
        if dl.returncode == 0:
            existing_sums = dl.stdout
        merged_sums = merge_sha256sums_txt(
            existing_sums,
            {aab_path.name: aab_sha256, apk_path.name: apk_sha256},
        )
        sums_path = out_dir / "SHA256SUMS.txt"
        sums_path.write_text(merged_sums, encoding="utf-8")

        upload_files = [str(aab_path), str(apk_path), str(gh_apk_sha), str(sums_path)]
        log(f"Uploading {len(upload_files)} Android asset(s) to {repo} release {tag}...")
        run_cmd(["gh", "release", "upload", tag, *upload_files, "--repo", repo, "--clobber"])

        dispatched = False
        if not skip_dispatch:
            log(f"Dispatching {PLAY_WORKFLOW} for tag={tag}...")
            run_cmd(["gh", "workflow", "run", PLAY_WORKFLOW, "--repo", repo, "-f", f"tag={tag}"])
            dispatched = True
        else:
            log(f"Skipped {PLAY_WORKFLOW} dispatch (--skip-dispatch)")

        return {
            "tag": tag,
            "version": version,
            "versionCode": version_code,
            "commit": commit_sha,
            "aab": {"name": aab_path.name, "sha256": aab_sha256},
            "apk": {
                "name": apk_path.name,
                "sha256": apk_sha256,
                "outboxPath": str(outbox_apk),
                "outboxShaPath": str(outbox_sha),
                "releaseUrl": f"https://github.com/{repo}/releases/download/{tag}/{apk_path.name}",
            },
            "playWorkflowDispatched": dispatched,
            "processedAt": datetime.now(timezone.utc).isoformat(),
        }
    except Exception:
        save_failure_logs(work_dir / "mobile/dist/android", tag, "android")
        raise


def process_ios_release(
    rel: dict[str, Any],
    *,
    repo: str,
    state: dict[str, Any],
    work_dir: Path,
    commit_sha: str,
    dry_run: bool,
    no_notify: bool,
) -> dict[str, Any]:
    tag = rel["tag_name"]
    version = parse_semver_tag(tag)
    if version is None:
        raise WatcherError(f"invalid semver tag: {tag!r}")

    asc_max = 0
    asc_cfg: dict[str, str] | None = None
    if not dry_run:
        asc_cfg = load_asc_config()
        asc_max = fetch_asc_max_build_number(asc_cfg)
    build_number = compute_ios_build_number(state, asc_max_build=asc_max)

    log(
        f"Processing iOS release {tag} (repo={repo}, version={version}, "
        f"buildNumber={build_number}, ascMax={asc_max}, dry_run={dry_run})"
    )
    if dry_run:
        log(
            f"DRY-RUN [ios]: would build+sign regina-{version}-{build_number}-ios-signed.ipa, "
            f"verify Info.plist + profile + CMS signatures, upload to App Store Connect "
            f"(appId={DEFAULT_ASC_APP_ID}, upload-only), poll until VALID, and notify FT Latptop Infra."
        )
        return {"tag": tag, "version": version, "buildNumber": build_number, "dry_run": True}

    assert asc_cfg is not None
    out_dir = CACHE_DIR / "artifacts" / tag / "ios"
    if out_dir.exists():
        shutil.rmtree(out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)

    try:
        signed_ipa = build_and_sign_ios_ipa(work_dir, version=version, build_number=build_number, out_dir=out_dir)
        ipa_sha256 = sha256_file(signed_ipa)
        ipa_size = signed_ipa.stat().st_size

        asc_result = upload_ipa_to_asc(
            signed_ipa,
            version=version,
            build_number=build_number,
            asc_cfg=asc_cfg,
        )

        notified = False
        if not no_notify:
            notified = notify_ios_upload(
                version=version,
                build_number=build_number,
                build_id=asc_result["buildId"],
                sha256=ipa_sha256,
            )

        return {
            "tag": tag,
            "version": version,
            "buildNumber": build_number,
            "commit": commit_sha,
            "ipa": {
                "name": signed_ipa.name,
                "path": str(signed_ipa),
                "size": ipa_size,
                "sha256": ipa_sha256,
            },
            "asc": {
                "appId": asc_cfg["app_id"],
                "uploadId": asc_result["uploadId"],
                "buildId": asc_result["buildId"],
                "processingState": asc_result["processingState"],
            },
            "notified": notified,
            "processedAt": datetime.now(timezone.utc).isoformat(),
        }
    except Exception:
        save_failure_logs(work_dir / "mobile/dist/ios", tag, "ios")
        raise


def save_failure_logs(dist_dir: Path, tag: str, platform: str) -> None:
    if not dist_dir.is_dir():
        return
    log_dir = STATE_DIR / "logs"
    log_dir.mkdir(parents=True, exist_ok=True)
    for lf in dist_dir.glob("*.log"):
        try:
            dest = log_dir / f"{tag}-{platform}-{lf.name}"
            shutil.copy2(lf, dest)
            log(f"Saved failure log to {dest}")
        except Exception:
            pass


def select_pending_releases(
    releases: list[dict[str, Any]],
    state: dict[str, Any],
    *,
    android_enabled: bool,
    ios_enabled: bool,
    android_min_version: str,
    ios_min_version: str,
    force: bool,
    now: datetime | None = None,
) -> list[tuple[dict[str, Any], bool, bool]]:
    """Return [(release, need_android, need_ios)] for releases requiring at least one platform."""
    android_min = parse_semver(android_min_version)
    ios_min = parse_semver(ios_min_version)
    if android_min is None:
        raise WatcherError(f"invalid android_min_version: {android_min_version!r}")
    if ios_min is None:
        raise WatcherError(f"invalid ios_min_version: {ios_min_version!r}")

    processed_android = state.get("processed") or {}
    processed_ios = state.get("iosProcessed") or {}
    pending: list[tuple[dict[str, Any], bool, bool]] = []

    for rel in releases:
        tag = rel["tag_name"]
        ver = parse_semver_tag(tag)
        if ver is None:
            continue
        ver_tuple = parse_semver(ver)
        assert ver_tuple is not None

        need_android = False
        if android_enabled and ver_tuple >= android_min:
            if force:
                need_android = True
            elif tag not in processed_android and not release_has_aab(rel):
                skip_fail, reason = should_skip_failed_tag(tag, state, bucket="failures", now=now)
                if skip_fail:
                    log(f"Skipping Android {tag}: {reason}")
                else:
                    need_android = True

        need_ios = False
        if ios_enabled and ver_tuple >= ios_min:
            if force:
                need_ios = True
            elif tag not in processed_ios:
                skip_fail, reason = should_skip_failed_tag(tag, state, bucket="iosFailures", now=now)
                if skip_fail:
                    log(f"Skipping iOS {tag}: {reason}")
                else:
                    need_ios = True

        if need_android or need_ios:
            pending.append((rel, need_android, need_ios))
    return pending


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    p = argparse.ArgumentParser(description="Poll and build/sign/publish Regina Android & iOS releases on vm-ft.")
    p.add_argument("--repo", default=REPO, help=f"GitHub repository (default: {REPO})")
    p.add_argument("--min-version", default=DEFAULT_MIN_VERSION, help=f"Minimum X.Y.Z release for Android (default: {DEFAULT_MIN_VERSION})")
    p.add_argument("--ios-min-version", default=DEFAULT_IOS_MIN_VERSION, help=f"Minimum X.Y.Z release for iOS (default: {DEFAULT_IOS_MIN_VERSION})")
    p.add_argument("--tag", help="Process only a specific release tag (e.g. v0.1.72)")
    p.add_argument("--dry-run", action="store_true", help="List eligible releases without building or uploading")
    p.add_argument("--skip-android", action="store_true", help="Skip Android builds/uploads")
    p.add_argument("--skip-ios", action="store_true", help="Skip iOS builds/uploads")
    p.add_argument("--skip-dispatch", action="store_true", help="Build and upload Android assets without dispatching play-release.yml")
    p.add_argument("--no-notify", action="store_true", help="Skip Telegram notification after iOS ASC upload")
    p.add_argument("--force", action="store_true", help="Re-process even if already in state.json or .aab exists on release")
    return p.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    STATE_DIR.mkdir(parents=True, exist_ok=True)
    HEAVY_BUILD_LOCK.parent.mkdir(parents=True, exist_ok=True)

    android_enabled = not args.skip_android
    ios_enabled = IOS_ENABLED_DEFAULT and not args.skip_ios

    with LOCK_FILE.open("w", encoding="utf-8") as watcher_lock_fh:
        try:
            fcntl.flock(watcher_lock_fh.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            log("Another regina-release-watcher instance is running; exiting cleanly.")
            return 0

        state = load_state()
        processed = state.setdefault("processed", {})
        failures = state.setdefault("failures", {})
        ios_processed = state.setdefault("iosProcessed", {})
        ios_failures = state.setdefault("iosFailures", {})

        min_a = parse_semver(args.min_version)
        min_i = parse_semver(args.ios_min_version)
        if min_a is None or min_i is None:
            raise WatcherError("invalid --min-version or --ios-min-version")
        floor_ver = args.min_version if min_a <= min_i else args.ios_min_version

        releases = find_eligible_releases(repo=args.repo, min_version=floor_ver)
        if args.tag:
            releases = [r for r in releases if r.get("tag_name") == args.tag]

        pending = select_pending_releases(
            releases,
            state,
            android_enabled=android_enabled,
            ios_enabled=ios_enabled,
            android_min_version=args.min_version,
            ios_min_version=args.ios_min_version,
            force=args.force,
        )

        if not pending:
            log(
                f"No pending vX.Y.Z releases on {args.repo} "
                f"(android>={args.min_version} enabled={android_enabled}, ios>={args.ios_min_version} enabled={ios_enabled})."
            )
            return 0

        # Acquire the shared vm-ft heavy-build lock before starting any build
        # (shared with louisblox-release-watcher.py: 1 heavy job at a time on vm-ft).
        with HEAVY_BUILD_LOCK.open("w", encoding="utf-8") as heavy_lock_fh:
            if not args.dry_run:
                try:
                    fcntl.flock(heavy_lock_fh.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
                except BlockingIOError:
                    log(f"Shared heavy-build lock {HEAVY_BUILD_LOCK} is busy; will retry on next timer tick.")
                    return 0

            rc = 0
            for rel, need_android, need_ios in pending:
                tag = rel["tag_name"]
                work_dir = CACHE_DIR / "work" / tag
                commit_sha = ""
                try:
                    if not args.dry_run:
                        commit_sha = checkout_tag_isolated(args.repo, tag, work_dir)

                    if need_android:
                        try:
                            result = process_android_release(
                                rel,
                                repo=args.repo,
                                state=state,
                                work_dir=work_dir,
                                commit_sha=commit_sha,
                                dry_run=args.dry_run,
                                skip_dispatch=args.skip_dispatch,
                            )
                            if not args.dry_run:
                                processed[tag] = result
                                failures.pop(tag, None)
                                save_state(state)
                        except Exception as exc:
                            log(f"ERROR processing Android {tag}: {exc}")
                            if not args.dry_run:
                                entry = record_tag_failure(tag, str(exc), state, bucket="failures")
                                save_state(state)
                                log(f"Recorded Android failure {entry['count']}/{MAX_FAILURES_PER_TAG} for {tag} (nextRetryAt={entry['nextRetryAt']})")
                            rc = 1

                    if need_ios:
                        try:
                            ios_result = process_ios_release(
                                rel,
                                repo=args.repo,
                                state=state,
                                work_dir=work_dir,
                                commit_sha=commit_sha,
                                dry_run=args.dry_run,
                                no_notify=args.no_notify,
                            )
                            if not args.dry_run:
                                ios_processed[tag] = ios_result
                                ios_failures.pop(tag, None)
                                save_state(state)
                        except Exception as exc:
                            log(f"ERROR processing iOS {tag}: {exc}")
                            if not args.dry_run:
                                entry = record_tag_failure(tag, str(exc), state, bucket="iosFailures")
                                save_state(state)
                                log(f"Recorded iOS failure {entry['count']}/{MAX_FAILURES_PER_TAG} for {tag} (nextRetryAt={entry['nextRetryAt']})")
                            rc = 1
                except Exception as exc:
                    log(f"ERROR preparing {tag}: {exc}")
                    if not args.dry_run:
                        if need_android:
                            record_tag_failure(tag, str(exc), state, bucket="failures")
                        if need_ios:
                            record_tag_failure(tag, str(exc), state, bucket="iosFailures")
                        save_state(state)
                    rc = 1
                finally:
                    if not args.dry_run and work_dir.exists():
                        shutil.rmtree(work_dir, ignore_errors=True)
            return rc


if __name__ == "__main__":
    raise SystemExit(main())
