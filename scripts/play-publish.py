#!/usr/bin/env python3
"""Publish a verified signed Android App Bundle (.aab) to Google Play production.

Uses the Google Play Developer API (androidpublisher/v3) with an OAuth2 access
token obtained via GitHub Actions Workload Identity Federation (no JSON key).

Security & safety guarantees:
  - Validates the release tag matches ^v[0-9A-Za-z._-]+$.
  - Requires exactly one .aab file in the target directory (or explicit --aab).
  - Fails closed unless SHA256SUMS or SHA256SUMS.txt is present and contains an
    exact matching SHA-256 entry for the .aab filename.
  - Queries the current production track before committing and refuses (aborting
    the Play edit via DELETE) if the uploaded versionCode <= current production
    versionCode.
  - Reads the bearer token from GOOGLE_OAUTH_ACCESS_TOKEN (never CLI argv).
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import sys
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any, Callable

PACKAGE_NAME_DEFAULT = "com.patcito.regina"
API_BASE = "https://androidpublisher.googleapis.com/androidpublisher/v3"
UPLOAD_BASE = "https://androidpublisher.googleapis.com/upload/androidpublisher/v3"
TAG_RE = re.compile(r"^v[0-9A-Za-z._-]+$")
SHA256_LINE_RE = re.compile(r"^([0-9a-fA-F]{64})\s+\*?(.+?)\s*$")
MAX_RELEASE_NOTES_CHARS = 500


class PublishError(RuntimeError):
    """Raised when validation, verification, or Google Play API calls fail."""


def validate_tag(tag: str) -> str:
    if not tag or not TAG_RE.match(tag):
        raise PublishError(f"invalid release tag {tag!r}: must match {TAG_RE.pattern}")
    return tag


def find_single_aab(assets_dir: Path) -> Path:
    if not assets_dir.is_dir():
        raise PublishError(f"assets directory does not exist: {assets_dir}")
    aabs = sorted(p for p in assets_dir.iterdir() if p.is_file() and p.name.endswith(".aab"))
    if len(aabs) == 0:
        raise PublishError(f"no .aab asset found in {assets_dir}")
    if len(aabs) > 1:
        names = ", ".join(p.name for p in aabs)
        raise PublishError(f"expected exactly one .aab asset in {assets_dir}, found {len(aabs)}: {names}")
    return aabs[0]


def find_sha256sums(assets_dir: Path) -> Path:
    for candidate in ("SHA256SUMS", "SHA256SUMS.txt"):
        p = assets_dir / candidate
        if p.is_file():
            return p
    raise PublishError(f"neither SHA256SUMS nor SHA256SUMS.txt found in {assets_dir}")


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest().lower()


def verify_aab_checksum(aab_path: Path, sums_path: Path) -> str:
    if not aab_path.is_file():
        raise PublishError(f".aab file does not exist: {aab_path}")
    if not sums_path.is_file():
        raise PublishError(f"checksum file does not exist: {sums_path}")

    expected: str | None = None
    target_name = aab_path.name
    for raw_line in sums_path.read_text(encoding="utf-8").splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        m = SHA256_LINE_RE.match(line)
        if not m:
            continue
        digest, fname = m.group(1).lower(), m.group(2)
        if Path(fname).name == target_name:
            if expected is not None and expected != digest:
                raise PublishError(f"conflicting SHA256SUMS entries for {target_name}")
            expected = digest

    if expected is None:
        raise PublishError(f"{sums_path.name} has no SHA-256 entry for {target_name}")

    actual = sha256_file(aab_path)
    if actual != expected:
        raise PublishError(
            f"SHA-256 mismatch for {target_name}: expected {expected} from {sums_path.name}, got {actual}"
        )
    return actual


def highest_production_version_code(track_response: dict[str, Any] | None) -> int:
    if not track_response:
        return 0
    highest = 0
    for rel in track_response.get("releases") or []:
        for vc in rel.get("versionCodes") or []:
            try:
                val = int(vc)
            except (TypeError, ValueError) as exc:
                raise PublishError(f"non-integer versionCode in production track: {vc!r}") from exc
            if val > highest:
                highest = val
    return highest


def default_http_request(
    method: str,
    url: str,
    token: str,
    body: bytes | None = None,
    content_type: str = "application/json",
    timeout: int = 300,
) -> tuple[int, bytes]:
    headers = {"Authorization": f"Bearer {token}"}
    if body is not None:
        headers["Content-Type"] = content_type
    req = urllib.request.Request(url, data=body, headers=headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            return resp.status, resp.read()
    except urllib.error.HTTPError as e:
        return e.code, e.read()


class PlayPublisher:
    def __init__(
        self,
        package_name: str,
        token: str,
        http_fn: Callable[..., tuple[int, bytes]] = default_http_request,
    ) -> None:
        if not token:
            raise PublishError("GOOGLE_OAUTH_ACCESS_TOKEN is empty")
        self.package_name = package_name
        self.token = token
        self.http_fn = http_fn

    def _json_call(
        self,
        method: str,
        url: str,
        payload: dict[str, Any] | None = None,
        allow_404: bool = False,
    ) -> dict[str, Any] | None:
        body = json.dumps(payload).encode("utf-8") if payload is not None else None
        status, raw = self.http_fn(method, url, self.token, body=body, content_type="application/json")
        if allow_404 and status == 404:
            return None
        if status < 200 or status >= 300:
            detail = raw.decode("utf-8", errors="replace")
            raise PublishError(f"Play API {method} {url} failed (HTTP {status}): {detail}")
        if not raw:
            return {}
        return json.loads(raw.decode("utf-8"))

    def delete_edit(self, edit_id: str) -> None:
        url = f"{API_BASE}/applications/{self.package_name}/edits/{edit_id}"
        try:
            self.http_fn("DELETE", url, self.token, body=None, content_type="application/json")
        except Exception:
            pass

    def publish_aab(
        self,
        aab_path: Path,
        tag: str,
        release_notes: str | None = None,
    ) -> dict[str, Any]:
        validate_tag(tag)
        if not aab_path.is_file():
            raise PublishError(f".aab file does not exist: {aab_path}")

        # 1. Create edit
        edit = self._json_call(
            "POST",
            f"{API_BASE}/applications/{self.package_name}/edits",
            payload={},
        )
        edit_id = (edit or {}).get("id")
        if not edit_id:
            raise PublishError(f"Play API returned no edit id: {edit!r}")

        committed = False
        try:
            # 2. Read current production track
            track = self._json_call(
                "GET",
                f"{API_BASE}/applications/{self.package_name}/edits/{edit_id}/tracks/production",
                allow_404=True,
            )
            current_prod_vc = highest_production_version_code(track)

            # 3. Upload .aab bundle
            aab_bytes = aab_path.read_bytes()
            upload_url = (
                f"{UPLOAD_BASE}/applications/{self.package_name}/edits/{edit_id}/bundles?uploadType=media"
            )
            status, raw = self.http_fn(
                "POST",
                upload_url,
                self.token,
                body=aab_bytes,
                content_type="application/octet-stream",
            )
            if status < 200 or status >= 300:
                detail = raw.decode("utf-8", errors="replace")
                raise PublishError(f"Play API bundle upload failed (HTTP {status}): {detail}")
            bundle_resp = json.loads(raw.decode("utf-8"))
            if "versionCode" not in bundle_resp:
                raise PublishError(f"Play API bundle upload returned no versionCode: {bundle_resp!r}")
            uploaded_vc = int(bundle_resp["versionCode"])

            # 4. Enforce strict versionCode monotonicity
            if uploaded_vc <= current_prod_vc:
                raise PublishError(
                    f"refusing to publish: uploaded versionCode {uploaded_vc} <= "
                    f"current production versionCode {current_prod_vc}"
                )

            # 5. Update production track (full rollout, completed)
            release_obj: dict[str, Any] = {
                "name": tag,
                "versionCodes": [str(uploaded_vc)],
                "status": "completed",
            }
            if release_notes:
                trimmed = release_notes.strip()
                if trimmed:
                    if len(trimmed) > MAX_RELEASE_NOTES_CHARS:
                        trimmed = trimmed[: MAX_RELEASE_NOTES_CHARS - 1].rstrip() + "…"
                    release_obj["releaseNotes"] = [{"language": "en-US", "text": trimmed}]

            self._json_call(
                "PUT",
                f"{API_BASE}/applications/{self.package_name}/edits/{edit_id}/tracks/production",
                payload={"track": "production", "releases": [release_obj]},
            )

            # 6. Commit edit
            self._json_call(
                "POST",
                f"{API_BASE}/applications/{self.package_name}/edits/{edit_id}:commit",
            )
            committed = True
            return {
                "editId": edit_id,
                "packageName": self.package_name,
                "tag": tag,
                "previousProductionVersionCode": current_prod_vc,
                "versionCode": uploaded_vc,
                "track": "production",
                "status": "completed",
            }
        finally:
            if not committed:
                self.delete_edit(edit_id)


def parse_args(argv: list[str]) -> argparse.Namespace:
    p = argparse.ArgumentParser(description="Verify and publish a signed .aab to Google Play production.")
    p.add_argument("--tag", required=True, help="Release tag (must match ^v[0-9A-Za-z._-]+$)")
    p.add_argument("--assets-dir", type=Path, help="Directory containing the .aab and SHA256SUMS(.txt)")
    p.add_argument("--aab", type=Path, help="Explicit path to .aab (overrides --assets-dir scan)")
    p.add_argument("--sums", type=Path, help="Explicit path to SHA256SUMS(.txt)")
    p.add_argument("--package", default=PACKAGE_NAME_DEFAULT, help=f"Android package name (default: {PACKAGE_NAME_DEFAULT})")
    p.add_argument("--release-notes-file", type=Path, help="Optional plain-text release notes file")
    p.add_argument("--verify-only", action="store_true", help="Only validate tag and verify .aab SHA-256 without calling Play API")
    return p.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(sys.argv[1:] if argv is None else argv)
    try:
        tag = validate_tag(args.tag)
        if args.aab is not None:
            aab_path = args.aab
            sums_path = args.sums or find_sha256sums(aab_path.parent)
        else:
            if args.assets_dir is None:
                raise PublishError("either --assets-dir or --aab is required")
            aab_path = find_single_aab(args.assets_dir)
            sums_path = args.sums or find_sha256sums(args.assets_dir)

        digest = verify_aab_checksum(aab_path, sums_path)
        print(f"Verified {aab_path.name} SHA-256 ({digest}) against {sums_path.name}")

        if args.verify_only:
            return 0

        token = os.environ.get("GOOGLE_OAUTH_ACCESS_TOKEN", "").strip()
        notes = None
        if args.release_notes_file and args.release_notes_file.is_file():
            notes = args.release_notes_file.read_text(encoding="utf-8")

        publisher = PlayPublisher(package_name=args.package, token=token)
        result = publisher.publish_aab(aab_path=aab_path, tag=tag, release_notes=notes)
        print(json.dumps(result, indent=2))
        return 0
    except PublishError as exc:
        print(f"play-publish: error: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
