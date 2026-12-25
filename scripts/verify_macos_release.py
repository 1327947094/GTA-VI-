"""Verify a finished VeyraSub macOS release archive or app bundle.

Works on any OS for the archive/bundle rules (names, layout, Info.plist,
runtime marker, arm64 Mach-O slices, checksum file).  On macOS it additionally
runs ``codesign --verify --deep --strict`` against an ``--app`` bundle.

    python3 scripts/verify_macos_release.py --zip dist/VeyraSub-0.6.1-macos-arm64.zip \
        --sums dist/SHA256SUMS-macos-arm64.txt
    python3 scripts/verify_macos_release.py --app dist/VeyraSub.app

Exit code 0 = every check passed, 1 = at least one problem (each is printed as
``  - ...``).
"""

from __future__ import annotations

import argparse
import hashlib
import re
import shutil
import subprocess
import sys
import zipfile
from pathlib import Path

SCRIPTS_DIR = Path(__file__).resolve().parent
if str(SCRIPTS_DIR / "macos") not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR / "macos"))
import audit  # noqa: E402
import common  # noqa: E402

_SUM_LINE = re.compile(r"^([0-9a-fA-F]{64}) [ *](.+)$")


def read_sums_from_text(text: str, label: str = "<checksums>"):
    rows = []
    for number, line in enumerate(text.splitlines(), 1):
        if not line.strip():
            continue
        match = _SUM_LINE.match(line)
        if not match:
            raise ValueError("unrecognised checksum line %d in %s: %r" % (number, label, line))
        rows.append((match.group(1).lower(), match.group(2)))
    return rows


def read_sums(path: Path):
    return read_sums_from_text(Path(path).read_text(encoding="utf-8"), str(path))


def check_sums_against_zip(problems, zip_path: Path, sums_path: Path):
    try:
        rows = read_sums(sums_path)
    except (OSError, ValueError) as exc:
        problems.append("cannot read checksum file %s: %s" % (sums_path, exc))
        return
    if not rows:
        problems.append("checksum file has no entries: %s" % sums_path)
        return
    archive_listed = False
    with zipfile.ZipFile(str(zip_path)) as archive:
        members = set(archive.namelist())
        for digest, name in rows:
            if name == zip_path.name:
                archive_listed = True
                actual = common.sha256_file(zip_path)
                if actual != digest:
                    problems.append("checksum mismatch for %s: file %s != listed %s" % (name, actual, digest))
            elif name.startswith(common.APP_BUNDLE + "/"):
                if name not in members:
                    problems.append("checksum file lists a member that is not in the archive: " + name)
                    continue
                actual = hashlib.sha256(archive.read(name)).hexdigest()
                if actual != digest:
                    problems.append("checksum mismatch for %s: member %s != listed %s" % (name, actual, digest))
            else:
                problems.append("unexpected entry in checksum file (only the archive and VeyraSub.app/ files"
                                " are expected): " + name)
    if not archive_listed:
        problems.append("checksum file does not list the archive %s (was the zip renamed?)" % zip_path.name)


def check_codesign_on_macos(problems, app: Path):
    codesign = shutil.which("codesign")
    if not codesign:
        problems.append("codesign not found; cannot verify the bundle signature on macOS")
        return None
    result = subprocess.run([codesign, "--verify", "--deep", "--strict", "--verbose=2", str(app)],
                            capture_output=True, text=True, errors="replace", timeout=300)
    if result.returncode != 0:
        problems.append("codesign --verify --deep --strict failed: %s"
                        % ((result.stderr or result.stdout or "").strip()[-600:]))
    details = subprocess.run([codesign, "-dv", "--verbose=2", str(app)], capture_output=True, text=True,
                             errors="replace", timeout=120)
    return ((details.stderr or "") + (details.stdout or "")).strip()


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description="Verify a VeyraSub macOS release zip or app bundle.")
    target = parser.add_mutually_exclusive_group(required=True)
    target.add_argument("--zip", dest="zip_path", default=None, help="path to VeyraSub-<version>-macos-arm64.zip")
    target.add_argument("--app", dest="app_path", default=None, help="path to VeyraSub.app")
    parser.add_argument("--version", default=None, help="expected release version (default: Cargo.toml)")
    parser.add_argument("--sums", default=None, help="SHA256SUMS-macos-arm64.txt to check against --zip")
    parser.add_argument("--allow-unsigned", action="store_true", help="development: accept a bundle without signature")
    args = parser.parse_args(argv)

    try:
        version = common.resolve_version(args.version)
    except Exception as exc:
        print("ERROR: %s" % exc, file=sys.stderr)
        return 1

    problems = []
    detail = ""
    if args.zip_path:
        if args.sums is None and "--sums" not in (argv or []):
            pass
        zip_path = Path(args.zip_path).resolve()
        problems.extend(audit.audit_zip(zip_path, version, require_signature=not args.allow_unsigned))
        if args.sums:
            check_sums_against_zip(problems, zip_path, Path(args.sums).resolve())
        if zip_path.is_file():
            try:
                summary = audit.describe_zip(zip_path)
                detail = (
                    "archive: %s (%d bytes)\n"
                    "entries: %d (%d files, %.1f MB uncompressed)\n"
                    "platform: %s | CPython %s | %d dependencies | built %s\n"
                    "sha256: %s"
                    % (zip_path.name, zip_path.stat().st_size, summary.get("entries", 0), summary.get("files", 0),
                       summary.get("uncompressed_bytes", 0) / 1e6, summary.get("platform"),
                       summary.get("python_version"), len(summary.get("dependencies") or {}),
                       summary.get("built_utc"), common.sha256_file(zip_path))
                )
            except Exception as exc:
                problems.append("cannot summarise archive: %s" % exc)
        print(detail)
        if args.sums is None:
            print("note: no --sums file given; archive checksum not cross-checked against SHA256SUMS-macos-arm64.txt")
    else:
        app = Path(args.app_path).resolve()
        problems.extend(audit.audit_app_tree(app, version, require_signature=not args.allow_unsigned))
        detail = "app: %s" % app
        if sys.platform == "darwin":
            info = check_codesign_on_macos(problems, app)
            if info:
                keys = [line.strip() for line in info.splitlines()
                        if line.strip().startswith(("Identifier=", "Signature=", "TeamIdentifier=", "Format="))]
                detail += "\n" + "\n".join(keys)
        else:
            detail += "\nnote: codesign verification is skipped (not macOS); only the presence of" \
                      " Contents/_CodeSignature/CodeResources was checked"
        print(detail)

    if problems:
        print("FAILED: %d problem(s):" % len(problems), file=sys.stderr)
        for problem in problems:
            print("  - " + problem, file=sys.stderr)
        return 1
    print("OK: %s (macOS arm64 release checks passed)" % ("archive" if args.zip_path else "app bundle"))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
