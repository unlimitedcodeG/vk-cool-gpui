"""Build, package, and verify the portable Windows `dist/` bundle for VK-Cool GPUI."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import time
import uuid

ROOT = Path(__file__).resolve().parent.parent
DIST_DIR = ROOT / "dist"
RELEASE_EXE = ROOT / "target" / "release" / "vk-cool-gpui.exe"
DIST_EXE = DIST_DIR / "vk-cool-gpui.exe"
DIST_FFMPEG = DIST_DIR / "ffmpeg.exe"
MANIFEST_PATH = DIST_DIR / "artifact-manifest.json"
PROVENANCE_PATH = DIST_DIR / "ffmpeg-provenance.json"

SYNCED_DOCS: tuple[tuple[str, str], ...] = (
    ("README.txt", "README.txt"),
    ("LICENSE", "LICENSE.txt"),
    ("THIRD_PARTY.txt", "THIRD_PARTY.txt"),
)
FFMPEG_REQUIRED: tuple[str, ...] = (
    "ffmpeg.exe",
    "FFMPEG-LICENSE.txt",
    "FFMPEG-SOURCE.txt",
    "ffmpeg-provenance.json",
)
MANIFEST_BINARIES: tuple[str, ...] = ("vk-cool-gpui.exe", "ffmpeg.exe")
UTF8_BOM = b"\xef\xbb\xbf"


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        while chunk := handle.read(1024 * 1024):
            digest.update(chunk)
    return digest.hexdigest().lower()


def is_lower_sha256(value: object) -> bool:
    return (
        isinstance(value, str)
        and len(value) == 64
        and all(ch in "0123456789abcdef" for ch in value)
    )


def _query_windows_locking_processes(path: Path) -> list[str]:
    if sys.platform != "win32":
        return []
    try:
        import ctypes
        from ctypes import wintypes

        rstrtmgr = ctypes.WinDLL("rstrtmgr")

        class RM_UNIQUE_PROCESS(ctypes.Structure):
            _fields_ = [
                ("dwProcessId", wintypes.DWORD),
                ("ProcessStartTime", wintypes.FILETIME),
            ]

        class RM_PROCESS_INFO(ctypes.Structure):
            _fields_ = [
                ("Process", RM_UNIQUE_PROCESS),
                ("strAppName", wintypes.WCHAR * 256),
                ("strServiceShortName", wintypes.WCHAR * 64),
                ("ApplicationType", wintypes.DWORD),
                ("AppStatus", wintypes.DWORD),
                ("TSSessionId", wintypes.DWORD),
                ("bRestartable", wintypes.BOOL),
            ]

        session = wintypes.DWORD(0)
        key = str(uuid.uuid4())
        if rstrtmgr.RmStartSession(ctypes.byref(session), 0, key) != 0:
            return []
        try:
            files = (wintypes.LPCWSTR * 1)(str(path))
            if rstrtmgr.RmRegisterResources(session, 1, files, 0, None, 0, None) != 0:
                return []
            needed = wintypes.UINT(0)
            count = wintypes.UINT(0)
            reasons = wintypes.DWORD(0)
            res = rstrtmgr.RmGetList(
                session,
                ctypes.byref(needed),
                ctypes.byref(count),
                None,
                ctypes.byref(reasons),
            )
            if res != 234 or needed.value == 0:  # ERROR_MORE_DATA
                return []
            infos = (RM_PROCESS_INFO * needed.value)()
            count = wintypes.UINT(needed.value)
            res = rstrtmgr.RmGetList(
                session,
                ctypes.byref(needed),
                ctypes.byref(count),
                infos,
                ctypes.byref(reasons),
            )
            if res != 0:
                return []
            return [
                f"PID {infos[i].Process.dwProcessId} ({infos[i].strAppName})"
                for i in range(count.value)
            ]
        finally:
            rstrtmgr.RmEndSession(session)
    except Exception:
        return []


def check_writable(paths: list[Path]) -> list[str]:
    """Ensure existing target binaries are not locked before building or copying."""
    errors: list[str] = []
    for path in paths:
        if not path.exists():
            continue
        try:
            with path.open("r+b"):
                pass
        except OSError as exc:
            holders = _query_windows_locking_processes(path)
            detail = f" locked by {', '.join(holders)}" if holders else ""
            errors.append(f"{path}: cannot open for write ({exc}){detail}")
    return errors


def check_ffmpeg_bundle() -> tuple[list[str], int | None, str | None]:
    errors: list[str] = []
    for name in FFMPEG_REQUIRED:
        target = DIST_DIR / name
        if not target.is_file():
            errors.append(f"Missing required FFmpeg bundle file: {target}")
        elif target.stat().st_size == 0:
            errors.append(f"Empty required FFmpeg bundle file: {target}")

    ffmpeg_bytes: int | None = None
    ffmpeg_sha: str | None = None
    if DIST_FFMPEG.is_file() and DIST_FFMPEG.stat().st_size > 0:
        ffmpeg_bytes = DIST_FFMPEG.stat().st_size
        ffmpeg_sha = sha256_file(DIST_FFMPEG)

    if PROVENANCE_PATH.is_file() and PROVENANCE_PATH.stat().st_size > 0:
        raw = PROVENANCE_PATH.read_bytes()
        if raw.startswith(UTF8_BOM):
            errors.append(f"{PROVENANCE_PATH} must be UTF-8 without BOM")
        try:
            provenance = json.loads(raw.decode("utf-8"))
        except Exception as exc:
            errors.append(f"Invalid JSON in {PROVENANCE_PATH}: {exc}")
        else:
            if not isinstance(provenance, dict):
                errors.append(f"{PROVENANCE_PATH} root must be a JSON object")
            else:
                exe_bytes = provenance.get("exe_bytes")
                if isinstance(exe_bytes, bool) or not isinstance(exe_bytes, int):
                    errors.append(f"{PROVENANCE_PATH} missing integer exe_bytes")
                elif ffmpeg_bytes is not None and exe_bytes != ffmpeg_bytes:
                    errors.append(
                        f"FFmpeg size mismatch: dist/ffmpeg.exe is {ffmpeg_bytes} B "
                        f"but ffmpeg-provenance.json records exe_bytes={exe_bytes}"
                    )
                for key in ("url", "version"):
                    val = provenance.get(key)
                    if not isinstance(val, str) or not val.strip():
                        errors.append(f"{PROVENANCE_PATH} missing non-empty '{key}'")
                archive_sha = provenance.get("sha256")
                if not is_lower_sha256(archive_sha):
                    errors.append(
                        f"{PROVENANCE_PATH} 'sha256' must be 64-char lowercase hex"
                    )
                exe_sha = provenance.get("exe_sha256")
                if not is_lower_sha256(exe_sha):
                    errors.append(
                        f"{PROVENANCE_PATH} missing valid 64-char lowercase hex 'exe_sha256'"
                    )
                elif ffmpeg_sha is not None and exe_sha != ffmpeg_sha:
                    errors.append(
                        f"FFmpeg hash mismatch: dist/ffmpeg.exe is {ffmpeg_sha} "
                        f"but ffmpeg-provenance.json records exe_sha256={exe_sha}"
                    )

    return errors, ffmpeg_bytes, ffmpeg_sha


def atomic_copy(src: Path, dst: Path) -> None:
    tmp_path = dst.with_name(dst.name + ".tmp")
    try:
        shutil.copy2(src, tmp_path)
        os.replace(tmp_path, dst)
    except OSError as exc:
        tmp_path.unlink(missing_ok=True)
        holders = _query_windows_locking_processes(dst)
        detail = f" (locked by {', '.join(holders)})" if holders else ""
        raise OSError(f"Failed to replace {dst}: {exc}{detail}") from exc


def write_manifest(exe_bytes: int, exe_sha: str, ffmpeg_bytes: int, ffmpeg_sha: str) -> None:
    eol = "\r\n" if os.name == "nt" else "\n"
    trailing_nl = False
    if MANIFEST_PATH.is_file():
        old_raw = MANIFEST_PATH.read_bytes()
        old_text = old_raw.decode("utf-8", errors="replace")
        eol = "\r\n" if "\r\n" in old_text else "\n"
        trailing_nl = old_text.endswith("\n")

    payload = {
        "vk-cool-gpui.exe": {
            "bytes": exe_bytes,
            "sha256": exe_sha,
        },
        "ffmpeg.exe": {
            "bytes": ffmpeg_bytes,
            "sha256": ffmpeg_sha,
        },
    }
    text = json.dumps(payload, indent=2).replace("\n", eol)
    if trailing_nl:
        text += eol

    tmp_path = MANIFEST_PATH.with_name(MANIFEST_PATH.name + ".tmp")
    try:
        tmp_path.write_bytes(text.encode("utf-8"))
        os.replace(tmp_path, MANIFEST_PATH)
    except Exception:
        if tmp_path.exists():
            tmp_path.unlink(missing_ok=True)
        raise


def verify_dist() -> int:
    """Strictly read-only verification of `dist/` parity, docs, FFmpeg bundle, and manifest."""
    errors: list[str] = []

    rel_bytes: int | None = None
    rel_sha: str | None = None
    if not RELEASE_EXE.is_file() or RELEASE_EXE.stat().st_size == 0:
        errors.append(f"Missing or empty release binary: {RELEASE_EXE}")
    else:
        rel_bytes = RELEASE_EXE.stat().st_size
        rel_sha = sha256_file(RELEASE_EXE)

    dist_exe_bytes: int | None = None
    dist_exe_sha: str | None = None
    if not DIST_EXE.is_file() or DIST_EXE.stat().st_size == 0:
        errors.append(f"Missing or empty packaged binary: {DIST_EXE}")
    else:
        dist_exe_bytes = DIST_EXE.stat().st_size
        dist_exe_sha = sha256_file(DIST_EXE)

    if (
        rel_bytes is not None
        and dist_exe_bytes is not None
        and (rel_bytes != dist_exe_bytes or rel_sha != dist_exe_sha)
    ):
        errors.append(
            "Binary parity mismatch: "
            f"target/release/vk-cool-gpui.exe ({rel_bytes} B, {rel_sha}) != "
            f"dist/vk-cool-gpui.exe ({dist_exe_bytes} B, {dist_exe_sha})"
        )

    doc_summaries: list[str] = []
    for src_name, dst_name in SYNCED_DOCS:
        src = ROOT / src_name
        dst = DIST_DIR / dst_name
        if not src.is_file():
            errors.append(f"Missing root doc file: {src}")
            continue
        if not dst.is_file():
            errors.append(f"Missing dist doc file: {dst}")
            continue
        src_size, dst_size = src.stat().st_size, dst.stat().st_size
        src_sha, dst_sha = sha256_file(src), sha256_file(dst)
        if src_size != dst_size or src_sha != dst_sha:
            errors.append(
                f"Doc drift: {src_name} ({src_size} B, {src_sha}) != "
                f"dist/{dst_name} ({dst_size} B, {dst_sha})"
            )
        else:
            doc_summaries.append(f"dist/{dst_name} ({dst_size} B, {dst_sha[:12]}...)")

    ffmpeg_errors, ffmpeg_bytes, ffmpeg_sha = check_ffmpeg_bundle()
    errors.extend(ffmpeg_errors)

    if not MANIFEST_PATH.is_file():
        errors.append(f"Missing manifest: {MANIFEST_PATH}")
    else:
        raw = MANIFEST_PATH.read_bytes()
        if raw.startswith(UTF8_BOM):
            errors.append(f"{MANIFEST_PATH} contains a UTF-8 BOM (expected UTF-8 without BOM)")
        try:
            manifest = json.loads(raw.decode("utf-8"))
        except Exception as exc:
            errors.append(f"Invalid JSON in {MANIFEST_PATH}: {exc}")
        else:
            if not isinstance(manifest, dict):
                errors.append(f"{MANIFEST_PATH} root must be a JSON object")
            else:
                expected_keys = set(MANIFEST_BINARIES)
                actual_keys = set(manifest.keys())
                if actual_keys != expected_keys:
                    errors.append(
                        f"{MANIFEST_PATH} keys mismatch: expected {sorted(expected_keys)}, "
                        f"found {sorted(actual_keys)}"
                    )
                actual_map = {
                    "vk-cool-gpui.exe": (dist_exe_bytes, dist_exe_sha),
                    "ffmpeg.exe": (ffmpeg_bytes, ffmpeg_sha),
                }
                for key in MANIFEST_BINARIES:
                    entry = manifest.get(key)
                    if not isinstance(entry, dict):
                        errors.append(f"{MANIFEST_PATH}[{key!r}] must be a JSON object")
                        continue
                    rec_bytes = entry.get("bytes")
                    rec_sha = entry.get("sha256")
                    if isinstance(rec_bytes, bool) or not isinstance(rec_bytes, int):
                        errors.append(f"{MANIFEST_PATH}[{key!r}].bytes must be an integer")
                    if not is_lower_sha256(rec_sha):
                        errors.append(
                            f"{MANIFEST_PATH}[{key!r}].sha256 must be 64-char lowercase hex"
                        )
                    actual_bytes, actual_sha = actual_map[key]
                    if actual_bytes is not None and rec_bytes != actual_bytes:
                        errors.append(
                            f"{MANIFEST_PATH}[{key!r}].bytes={rec_bytes} != actual {actual_bytes}"
                        )
                    if actual_sha is not None and rec_sha != actual_sha:
                        errors.append(
                            f"{MANIFEST_PATH}[{key!r}].sha256={rec_sha} != actual {actual_sha}"
                        )

    if errors:
        print("dist/ verification FAILED:", file=sys.stderr)
        for err in errors:
            print(f"  - {err}", file=sys.stderr)
        return 1

    print("dist/ verification PASSED:")
    print(f"  - vk-cool-gpui.exe: {dist_exe_bytes} bytes, sha256={dist_exe_sha}")
    print(f"  - ffmpeg.exe:       {ffmpeg_bytes} bytes, sha256={ffmpeg_sha}")
    print(f"  - synced docs:      {', '.join(doc_summaries)}")
    print(f"  - manifest:         {MANIFEST_PATH} ({MANIFEST_PATH.stat().st_size} bytes)")
    return 0


def build_and_package(skip_build: bool) -> int:
    lock_targets = [DIST_EXE] if skip_build else [RELEASE_EXE, DIST_EXE]
    lock_errors = check_writable(lock_targets)
    if lock_errors:
        print("Cannot proceed — executable file lock detected:", file=sys.stderr)
        for err in lock_errors:
            print(f"  - {err}", file=sys.stderr)
        return 1

    if not skip_build:
        started = time.perf_counter()
        print("Running: cargo build --release --locked")
        result = subprocess.run(
            ["cargo", "build", "--release", "--locked"],
            cwd=ROOT,
            check=False,
        )
        elapsed = time.perf_counter() - started
        if result.returncode != 0:
            print(
                f"cargo build --release --locked failed with exit code {result.returncode} "
                f"after {elapsed:.2f}s",
                file=sys.stderr,
            )
            return result.returncode
        print(f"Release build completed in {elapsed:.2f}s")

    if not RELEASE_EXE.is_file() or RELEASE_EXE.stat().st_size == 0:
        print(f"Missing or empty release binary: {RELEASE_EXE}", file=sys.stderr)
        return 1

    for src_name, _ in SYNCED_DOCS:
        src = ROOT / src_name
        if not src.is_file():
            print(f"Missing root doc file: {src}", file=sys.stderr)
            return 1

    ffmpeg_errors, ffmpeg_bytes, ffmpeg_sha = check_ffmpeg_bundle()
    if ffmpeg_errors or ffmpeg_bytes is None or ffmpeg_sha is None:
        print("FFmpeg bundle integrity check failed:", file=sys.stderr)
        for err in ffmpeg_errors:
            print(f"  - {err}", file=sys.stderr)
        return 1

    DIST_DIR.mkdir(parents=True, exist_ok=True)
    try:
        atomic_copy(RELEASE_EXE, DIST_EXE)
        for src_name, dst_name in SYNCED_DOCS:
            atomic_copy(ROOT / src_name, DIST_DIR / dst_name)
    except OSError as exc:
        print(f"Packaging failed: {exc}", file=sys.stderr)
        return 1

    exe_bytes = DIST_EXE.stat().st_size
    exe_sha = sha256_file(DIST_EXE)
    write_manifest(exe_bytes, exe_sha, ffmpeg_bytes, ffmpeg_sha)

    return verify_dist()


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Build, package, and verify the portable Windows dist/ directory."
    )
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument(
        "--skip-build",
        action="store_true",
        help="Skip `cargo build --release --locked` and package from existing target/release/vk-cool-gpui.exe.",
    )
    mode.add_argument(
        "--verify",
        action="store_true",
        help="Read-only check verifying dist/ matches target/release, root docs, FFmpeg provenance, and artifact-manifest.json.",
    )
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    if args.verify:
        return verify_dist()
    return build_and_package(skip_build=args.skip_build)


if __name__ == "__main__":
    raise SystemExit(main())
