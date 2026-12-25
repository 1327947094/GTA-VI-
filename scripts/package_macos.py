"""Validate ``dist/VeyraSub.app``, zip it with macOS ``ditto`` and write checksums.

Run on the Mac after ``scripts/build_macos.sh`` (which calls this script) or by
hand::

    python3 scripts/package_macos.py                 # audit + zip + checksums
    python3 scripts/package_macos.py --check-only    # audit only (works on any OS)
    python3 scripts/package_macos.py --version 0.6.1 --app dist/VeyraSub.app

Outputs (``--dist DIR``, default ``<project>/../dist`` like the Windows release
script, so both platforms' archives sit in the same ``dist/``)::

    dist/VeyraSub-<version>-macos-arm64.zip      top level: VeyraSub.app/
    dist/SHA256SUMS-macos-arm64.txt              shasum -a 256 -c compatible

Before anything is zipped the bundle is audited by ``scripts/macos/audit.py``:
required files, Info.plist version/minimum macOS/bundle id, macOS-only runtime
layout, arm64 Mach-O slices, no generated junk, **no recognition resources**
(no ``Contents/Resources/data``, no ``GameSub``/``.distribution`` data, no
generated ``veyrasub-resources.json``), no Windows ``python.exe`` leftovers,
and a code signature (``Contents/_CodeSignature/CodeResources``; ``--allow-unsigned``
lowers that to a warning for development bundles).  The freshly written zip is
audited again (entries, symlinks, Info.plist, runtime marker, CRC) before it
replaces the final archive name.

Why ``ditto``: ``zipfile`` would dereference symlinks (``bin/python3 -> python3.12``,
``libs -> lib/python3.12/site-packages``) and drop bundle metadata; ``ditto -c -k
--keepParent`` keeps symlinks, permissions and xattrs.  Creating the archive
therefore requires macOS; ``--check-only`` is the cross-platform mode used by
the Windows-side tests.
"""

from __future__ import annotations

import argparse
import os
import shlex
import shutil
import subprocess
import sys
from pathlib import Path

SCRIPTS_DIR = Path(__file__).resolve().parent
if str(SCRIPTS_DIR / "macos") not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR / "macos"))
import audit  # noqa: E402
import common  # noqa: E402

#: Bundle files whose hashes go into SHA256SUMS-macos-arm64.txt next to the archive.
CHECKSUM_MEMBERS = (
    "Contents/MacOS/veyrasub",
    "Contents/MacOS/veyrasub-core",
    "Contents/Resources/runtime/runtime-ready.json",
)


class PackagingError(RuntimeError):
    pass


def _format_problems(problems):
    return "\n".join("  - " + problem for problem in problems)


def checksum_lines(archive: Path, app_dir: Path) -> str:
    rows = [(archive.name, archive)]
    for rel in CHECKSUM_MEMBERS:
        rows.append((common.APP_BUNDLE + "/" + rel, app_dir / rel))
    lines = []
    for name, path in rows:
        if not path.is_file():
            raise PackagingError("cannot checksum missing file: %s" % path)
        lines.append("%s  %s" % (common.sha256_file(path), name))
    return "\n".join(lines) + "\n"


def package(app, version, dist, *, check_only=False, allow_unsigned=False, log=print):
    version = common.resolve_version(version)
    app = Path(app).resolve()
    dist = Path(dist).resolve()
    require_signature = not allow_unsigned

    log("macOS release audit: %s (version %s)" % (app, version))
    problems = audit.audit_app_tree(app, version, require_signature=require_signature)
    if problems:
        raise PackagingError("app bundle failed the release audit (%d problem(s)):\n%s"
                             % (len(problems), _format_problems(problems)))
    if check_only:
        log("OK: %s passed the macOS release audit (check-only; no archive written)" % app)
        return None
    if sys.platform != "darwin":
        raise PackagingError(
            "creating the release zip needs macOS: it uses `ditto -c -k --keepParent` so symlinks and"
            " bundle metadata survive (current platform: %s). Use --check-only elsewhere." % sys.platform
        )
    ditto = shutil.which("ditto")
    if not ditto:
        raise PackagingError("ditto not found in PATH (it ships with macOS)")

    dist.mkdir(parents=True, exist_ok=True)
    archive = dist / common.ARCHIVE_NAME_TEMPLATE.format(version=version)
    # ditto writes PKZip when the destination ends in .zip; keep that suffix on
    # the temporary name so the archive format never depends on ditto's heuristics.
    building = dist / ("." + archive.stem + ".building.zip")
    if building.exists():
        building.unlink()
    command = [ditto, "-c", "-k", "--keepParent", str(app), str(building)]
    log("zip: ditto -c -k --keepParent %s %s" % (app.name, archive.name))
    try:
        result = subprocess.run(command, capture_output=True, text=True, errors="replace", timeout=3600)
        if result.returncode != 0 or not building.is_file():
            raise PackagingError(
                "ditto failed (exit %d):\nstdout: %s\nstderr: %s"
                % (result.returncode, (result.stdout or "").strip()[-1000:], (result.stderr or "").strip()[-1000:])
            )
        problems = audit.audit_zip(building, version, require_signature=require_signature)
        if problems:
            raise PackagingError("the zip produced by ditto failed the archive audit (%d problem(s)):\n%s"
                                 % (len(problems), _format_problems(problems)))
        os.replace(str(building), str(archive))
    finally:
        if building.exists():
            try:
                building.unlink()
            except OSError:
                pass

    sums_text = checksum_lines(archive, app)
    sums = dist / common.SUMS_NAME
    tmp_sums = dist / ("." + sums.name + ".tmp")
    tmp_sums.write_text(sums_text, encoding="utf-8")
    os.replace(str(tmp_sums), str(sums))

    digest = sums_text.splitlines()[0].split()[0]
    log("version : %s" % version)
    log("archive : %s (%d bytes)" % (archive, archive.stat().st_size))
    log("sha256  : %s" % digest)
    log("sums    : %s" % sums)
    log("verify  : cd %s && shasum -a 256 -c %s" % (shlex.quote(str(dist)), common.SUMS_NAME))
    return archive


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description="Audit, zip and checksum the VeyraSub macOS app bundle.")
    parser.add_argument("--app", default=None, help="path to VeyraSub.app (default: <dist>/VeyraSub.app)")
    parser.add_argument("--dist", default=None, help="output directory (default: <project>/../dist)")
    parser.add_argument("--version", default=None, help="release version (default: Cargo.toml)")
    parser.add_argument("--check-only", action="store_true", help="audit the bundle only; do not write a zip")
    parser.add_argument("--allow-unsigned", action="store_true",
                        help="development only: accept a bundle without Contents/_CodeSignature/CodeResources")
    args = parser.parse_args(argv)
    try:
        version = common.resolve_version(args.version)
        dist = Path(args.dist).resolve() if args.dist else common.default_dist_dir()
        app = Path(args.app).resolve() if args.app else dist / common.APP_BUNDLE
        package(app, version, dist, check_only=args.check_only, allow_unsigned=args.allow_unsigned)
    except Exception as exc:
        print("ERROR: %s" % exc, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
