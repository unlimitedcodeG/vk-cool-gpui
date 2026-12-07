"""Download a portable FFmpeg without changing PATH or installing anything globally."""

from __future__ import annotations

import argparse
import datetime
import hashlib
import json
import os
from pathlib import Path, PurePosixPath, PureWindowsPath
import shutil
import stat
import subprocess
import urllib.parse
import urllib.request
import zipfile

ROOT = Path(__file__).resolve().parent / "ffmpeg"
PINNED_7Z_URL = "https://www.gyan.dev/ffmpeg/builds/packages/ffmpeg-9.1-essentials_build.7z"
PINNED_7Z_SHA256 = "835b9a733445ba7a56a37a26cf7bde84e2f3ce7da2a8ec984276bb2abb1b922c"


def is_lower_sha256(value: str) -> bool:
    return len(value) == 64 and all(ch in "0123456789abcdef" for ch in value)


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        while chunk := handle.read(1024 * 1024):
            digest.update(chunk)
    return digest.hexdigest().lower()


class HttpsOnlyRedirectHandler(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        resolved = urllib.parse.urljoin(req.full_url, newurl)
        parsed = urllib.parse.urlparse(resolved)
        if parsed.scheme.lower() != "https":
            raise RuntimeError(f"Refusing non-HTTPS redirect: {resolved}")
        return super().redirect_request(req, fp, code, msg, headers, resolved)


def ensure_https_url(url: str) -> None:
    parsed = urllib.parse.urlparse(url)
    if parsed.scheme.lower() != "https" or not parsed.netloc:
        raise ValueError(f"Expected an HTTPS URL, got: {url!r}")


def validate_member_relpath(raw_name: str, root_resolved: Path) -> Path | None:
    normalized = raw_name.replace("\\", "/")
    if not normalized or normalized in (".", "./"):
        return None
    if normalized.startswith("/") or PureWindowsPath(raw_name).is_absolute():
        raise RuntimeError(f"Refusing absolute archive entry: {raw_name!r}")
    if ":" in PurePosixPath(normalized).parts[0]:
        raise RuntimeError(f"Refusing drive-qualified archive entry: {raw_name!r}")
    parts = [p for p in PurePosixPath(normalized).parts if p not in ("", ".")]
    if not parts:
        return None
    if any(p == ".." for p in parts):
        raise RuntimeError(f"Refusing path traversal archive entry: {raw_name!r}")
    destination = (root_resolved.joinpath(*parts)).resolve()
    if destination != root_resolved and not destination.is_relative_to(root_resolved):
        raise RuntimeError(f"Archive entry escapes target directory: {raw_name!r}")
    return destination


def validate_7z_members(seven_bin: str, archive: Path, root_resolved: Path) -> None:
    listing = subprocess.check_output(
        [seven_bin, "l", "-slt", str(archive)],
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    in_entries = False
    checked_entries = 0
    entry: dict[str, str] = {}

    def check_entry(item: dict[str, str]) -> None:
        nonlocal checked_entries
        if not item:
            return
        path_val = item.get("Path", "")
        if not path_val:
            return
        checked_entries += 1
        attrs = item.get("Attributes", "")
        mode = item.get("Mode", "")
        symlink = item.get("Symbolic Link", "")
        hardlink = item.get("Hard Link", "")
        alt_stream = item.get("Alternate Stream", "")
        if (
            symlink
            or hardlink
            or alt_stream == "+"
            or mode.startswith("l")
            or "L" in attrs
            or any(tok.startswith("l") for tok in attrs.split())
        ):
            raise RuntimeError(f"Refusing link/stream entry in 7z archive: {path_val!r}")
        validate_member_relpath(path_val, root_resolved)

    for line in listing.splitlines():
        if line.strip() == "----------":
            in_entries = True
            entry = {}
            continue
        if not in_entries:
            continue
        if not line.strip():
            check_entry(entry)
            entry = {}
            continue
        if " = " in line:
            key, val = line.split(" = ", 1)
            entry[key.strip()] = val.strip()
    check_entry(entry)
    if not in_entries or checked_entries == 0:
        raise RuntimeError("Failed to parse any archive entries from `7z l -slt` output")


def safe_extract_zip(archive: Path, upstream: Path) -> None:
    root_resolved = upstream.resolve()
    with zipfile.ZipFile(archive) as zipped:
        for info in zipped.infolist():
            mode = (info.external_attr >> 16) & 0xFFFF
            if stat.S_ISLNK(mode):
                raise RuntimeError(f"Refusing symlink in zip archive: {info.filename!r}")
            destination = validate_member_relpath(info.filename, root_resolved)
            if destination is None or info.is_dir():
                if destination is not None:
                    destination.mkdir(parents=True, exist_ok=True)
                continue
            destination.parent.mkdir(parents=True, exist_ok=True)
            with zipped.open(info, "r") as src, destination.open("wb") as dst:
                shutil.copyfileobj(src, dst, 1024 * 1024)


def download_verified(url: str, expected_sha256: str, archive: Path) -> str:
    ensure_https_url(url)
    expected = expected_sha256.strip().lower()
    if not is_lower_sha256(expected):
        raise ValueError(f"Invalid SHA-256 checksum: {expected_sha256!r}")

    opener = urllib.request.build_opener(HttpsOnlyRedirectHandler)
    tmp_path = archive.with_name(archive.name + ".tmp")
    digest = hashlib.sha256()
    try:
        with opener.open(url, timeout=60) as response, tmp_path.open("wb") as output:
            while chunk := response.read(1024 * 1024):
                digest.update(chunk)
                output.write(chunk)
        actual = digest.hexdigest().lower()
        if actual != expected:
            raise RuntimeError(
                f"FFmpeg download checksum mismatch: expected {expected}, got {actual}"
            )
        os.replace(tmp_path, archive)
        return actual
    except Exception:
        tmp_path.unlink(missing_ok=True)
        raise


def atomic_copy(src: Path, dst: Path) -> None:
    tmp = dst.with_name(dst.name + ".tmp")
    try:
        shutil.copy2(src, tmp)
        os.replace(tmp, dst)
    except Exception:
        tmp.unlink(missing_ok=True)
        raise


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Download and verify a pinned portable FFmpeg archive into tools/ffmpeg/."
    )
    parser.add_argument(
        "--url",
        default=PINNED_7Z_URL,
        help="HTTPS archive URL (.7z or .zip). Defaults to the audited pinned FFmpeg 9.1 7z release.",
    )
    parser.add_argument(
        "--sha256",
        default=PINNED_7Z_SHA256,
        help="Expected 64-char hex SHA-256 of the downloaded archive.",
    )
    return parser.parse_args()


def main() -> int:
    args = parse_args()
    ROOT.mkdir(parents=True, exist_ok=True)
    url: str = args.url
    expected_sha256: str = args.sha256
    extension = ".7z" if url.lower().endswith(".7z") else ".zip"
    seven = shutil.which("7z")
    if extension == ".7z" and not seven:
        raise RuntimeError(
            "7z executable not found in PATH for .7z archive; install 7-Zip or pass a pinned --url (.zip) and --sha256."
        )

    archive = ROOT / f"ffmpeg-release-essentials{extension}"
    actual = download_verified(url, expected_sha256, archive)

    upstream = ROOT / "upstream"
    if upstream.exists():
        shutil.rmtree(upstream)
    upstream.mkdir(parents=True, exist_ok=True)

    if extension == ".7z":
        assert seven is not None
        validate_7z_members(seven, archive, upstream.resolve())
        subprocess.run([seven, "x", str(archive), "-o" + str(upstream), "-y"], check=True)
    else:
        safe_extract_zip(archive, upstream)

    ffmpeg_matches = sorted(upstream.rglob("ffmpeg.exe"))
    if len(ffmpeg_matches) != 1:
        raise RuntimeError(
            f"Expected exactly 1 ffmpeg.exe in extracted archive, found {len(ffmpeg_matches)}: {ffmpeg_matches}"
        )
    atomic_copy(ffmpeg_matches[0], ROOT / "ffmpeg.exe")

    license_matches = sorted(upstream.rglob("LICENSE*"))
    if license_matches:
        atomic_copy(license_matches[0], ROOT / "LICENSE.txt")

    exe_path = ROOT / "ffmpeg.exe"
    exe_sha256 = sha256_file(exe_path)
    version = subprocess.check_output([str(exe_path), "-version"], text=True).splitlines()[0]

    provenance_path = ROOT / "provenance.json"
    provenance_tmp = provenance_path.with_name(provenance_path.name + ".tmp")
    provenance_payload = json.dumps(
        {
            "url": url,
            "sha256": actual,
            "exe_sha256": exe_sha256,
            "version": version,
            "downloaded_at": datetime.datetime.now(datetime.timezone.utc).isoformat(),
            "exe_bytes": exe_path.stat().st_size,
        },
        indent=2,
    )
    try:
        provenance_tmp.write_text(provenance_payload, encoding="utf-8")
        os.replace(provenance_tmp, provenance_path)
    except Exception:
        provenance_tmp.unlink(missing_ok=True)
        raise

    print(version)
    print("Portable tool:", exe_path)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
