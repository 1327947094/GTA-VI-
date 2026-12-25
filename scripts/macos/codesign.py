"""Ad-hoc sign a VeyraSub.app bundle on macOS (inside-out, no hardened runtime).

Why inside-out: ``codesign --force --deep --sign - App.app`` is fragile because
``--deep`` signing is documented as unsuitable for packaging.  On Apple Silicon
every Mach-O image must carry at least an ad-hoc signature to execute, and the
bundled python-build-standalone runtime contains ~75 Mach-O files (``bin/*``,
``lib/libpython3.12.dylib``, ``lib/python3.12/lib-dynload/*.so``, Tcl/Tk
dylibs, and the PortAudio / libsndfile dylibs inside site-packages).  This
helper signs every Mach-O file in the bundle deepest-first, then the bundle
itself, then verifies the result::

    codesign --force --sign - --timestamp=none <each Mach-O file>
    codesign --force --sign - --timestamp=none --identifier com.veyrasub.app VeyraSub.app
    codesign --verify --deep --strict --verbose=2 VeyraSub.app

Deliberate choices:

* **ad-hoc** (``--sign -``), no Developer ID, no notarization;
* **no** ``--options runtime``: ad-hoc + hardened runtime enables library
  validation without a team ID, which breaks loading the bundled Python
  extension modules.  Users open the app via right-click/Open or
  ``xattr -dr com.apple.quarantine`` (documented in docs/BUILD_MACOS.md);
* ``spctl -a -vv`` is expected to reject the app ("no usable signature" /
  "not notarized").  That is normal for an ad-hoc build.

Usage::

    python3 scripts/macos/codesign.py --app dist/VeyraSub.app
"""

from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import sys
from pathlib import Path

try:  # package import
    from . import common
except ImportError:  # sibling import when scripts/macos is on sys.path
    import common

def _run(command, timeout=120):
    result = subprocess.run(command, capture_output=True, text=True, errors="replace", timeout=timeout)
    return result.returncode, (result.stdout or "") + (result.stderr or "")


def collect_macho_files(app_dir: Path):
    """Every regular (non-symlink) Mach-O file in the bundle, deepest first."""
    targets = []
    for dirpath, dirnames, filenames in os.walk(str(app_dir), followlinks=False):
        dirnames[:] = [name for name in dirnames if not (Path(dirpath) / name).is_symlink()]
        for name in filenames:
            path = Path(dirpath) / name
            if path.is_symlink() or not path.is_file():
                continue
            try:
                with path.open("rb") as handle:
                    head = handle.read(4096)
            except OSError:
                continue
            if common.macho_architectures(head) is not None:
                targets.append(path)
    targets.sort(key=lambda p: (-len(p.relative_to(app_dir).parts), str(p)))
    return targets


def sign_bundle(app_dir, *, log=print) -> None:
    app_dir = Path(app_dir)
    if sys.platform != "darwin":
        raise RuntimeError("codesign is only available on macOS (current platform: %s)" % sys.platform)
    codesign = shutil.which("codesign")
    if not codesign:
        raise RuntimeError("codesign not found in PATH (install Xcode Command Line Tools)")
    if not (app_dir / "Contents" / "Info.plist").is_file():
        raise RuntimeError("not an app bundle (missing Contents/Info.plist): %s" % app_dir)

    targets = collect_macho_files(app_dir)
    log("  [sign] %d Mach-O files inside %s" % (len(targets), app_dir.name))
    failures = []
    for path in targets:
        code, output = _run(
            [codesign, "--force", "--sign", "-", "--timestamp=none", str(path)], timeout=120
        )
        if code != 0:
            failures.append("%s\n    %s" % (path.relative_to(app_dir), output.strip()))
    if failures:
        raise RuntimeError(
            "codesign failed for %d file(s):\n  %s" % (len(failures), "\n  ".join(failures[:10]))
        )
    log("  [sign] inner Mach-O files signed (ad-hoc, no hardened runtime)")

    code, output = _run(
        [codesign, "--force", "--sign", "-", "--timestamp=none",
         "--identifier", common.BUNDLE_ID, str(app_dir)]
    )
    if code != 0:
        raise RuntimeError("codesign failed for the bundle:\n%s" % output.strip())
    log("  [sign] bundle sealed: %s (Identifier=%s, Signature=adhoc)" % (app_dir, common.BUNDLE_ID))

    code, output = _run([codesign, "--verify", "--deep", "--strict", "--verbose=2", str(app_dir)], timeout=300)
    if code != 0:
        raise RuntimeError("codesign --verify --deep --strict failed:\n%s" % output.strip())
    log("  [sign] codesign --verify --deep --strict: OK")


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description="Ad-hoc sign VeyraSub.app inside-out on macOS.")
    parser.add_argument("--app", default=None, help="path to VeyraSub.app (default: <project>/../dist/VeyraSub.app)")
    args = parser.parse_args(argv)
    app = Path(args.app) if args.app else common.default_dist_dir() / common.APP_BUNDLE
    try:
        sign_bundle(app)
    except Exception as exc:
        print("ERROR: %s" % exc, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
