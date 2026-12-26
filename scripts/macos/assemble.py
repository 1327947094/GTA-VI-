"""Assemble ``dist/VeyraSub.app`` from an explicit allowlist of software files.

Called by ``scripts/build_macos.sh`` (after ``cargo build`` and before the
ad-hoc signing step), and runnable on its own for inspection/debugging:

    python3 scripts/macos/assemble.py --version 0.6.1 --runtime-dir runtime-macos

Bundle layout produced (``Contents/Resources`` is what the Rust code calls the
install root -- see ``src/mac/sys.rs::install_root``)::

    VeyraSub.app/Contents/Info.plist
    VeyraSub.app/Contents/MacOS/veyrasub
    VeyraSub.app/Contents/MacOS/veyrasub-core
    VeyraSub.app/Contents/Frameworks/libveyra_dsp.dylib
    VeyraSub.app/Contents/Resources/assets/      (fonts, icons, settings.html)
    VeyraSub.app/Contents/Resources/docs/        (README/USER_GUIDE/快速开始 ...; BUILD_MACOS.md excluded)
    VeyraSub.app/Contents/Resources/licenses/
    VeyraSub.app/Contents/Resources/README.md
    VeyraSub.app/Contents/Resources/LICENSE
    VeyraSub.app/Contents/Resources/runtime/     (macOS runtime only, symlinks preserved)
    VeyraSub.app/Contents/Resources/AppIcon.icns (macOS only, built from assets/icons)

Nothing is copied from the workspace's ``data/`` directory, and the runtime
directory is only accepted when its ``runtime-ready.json`` says
``"platform": "macos-arm64"`` -- pointing ``--runtime-dir`` at the Windows
``runtime/`` of this repository fails with a clear message instead of shipping
Windows binaries.

The new bundle is built in a sibling temporary directory and swapped into
place; an existing ``VeyraSub.app`` is only replaced when it looks like a
previously assembled bundle (``Contents/Info.plist`` present).
"""

from __future__ import annotations

import argparse
import os
import secrets
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

try:  # package import
    from . import audit, common
except ImportError:  # sibling import when scripts/macos is on sys.path
    import audit
    import common

#: Developer/build documents that are not useful inside the user-facing bundle.
EXCLUDED_DOCS = {"BUILD_MACOS.md", "MACOS_WORKER_NOTES.md"}

#: (iconset member, source PNG in assets/icons, upscale size or None)
ICONSET_MEMBERS = (
    ("icon_16x16.png", "app-16.png", None),
    ("icon_16x16@2x.png", "app-32.png", None),
    ("icon_32x32.png", "app-32.png", None),
    ("icon_32x32@2x.png", "app-64.png", None),
    ("icon_128x128.png", "app-128.png", None),
    ("icon_128x128@2x.png", "app-256.png", None),
    ("icon_256x256.png", "app-256.png", None),
    ("icon_256x256@2x.png", "app-512.png", None),
    ("icon_512x512.png", "app-512.png", None),
    # assets/icons has no 1024px source; sips upscales app-512.png here.
    ("icon_512x512@2x.png", "app-512.png", 1024),
)


def _ignore_junk(extra=()):
    extra_set = set(extra)

    def _ignore(directory, names):
        return {
            name
            for name in names
            if audit.is_junk_name(name) or name in extra_set
        }

    return _ignore


def runtime_problems(runtime_dir: Path):
    """Reasons why *runtime_dir* is not a usable macOS runtime ([] when fine)."""
    runtime_dir = Path(runtime_dir)
    problems = []
    if not runtime_dir.is_dir():
        return ["runtime directory not found: %s" % runtime_dir]
    platform = common.marker_platform(runtime_dir)
    if platform != common.RUNTIME_PLATFORM:
        problems.append(
            "%s has runtime-ready.json platform %r, expected %r -- run scripts/setup_runtime_macos.py first"
            " (do not point this at the Windows runtime/)" % (runtime_dir, platform or "missing", common.RUNTIME_PLATFORM)
        )
    for rel in (
        common.RUNTIME_PYTHON,
        common.RUNTIME_PYTHON_REAL,
        common.RUNTIME_APPSUB + "/__init__.py",
        common.RUNTIME_APPSUB + "/veyra_worker.py",
        common.RUNTIME_SITE_PACKAGES + "/" + common.PTH_NAME,
    ):
        if not (runtime_dir / rel).exists():
            problems.append("macOS runtime is incomplete: missing %s under %s" % (rel, runtime_dir))
    libs = runtime_dir / "libs"
    if not (runtime_dir / common.RUNTIME_APPSUB / "rust_dsp.py").is_file():
        problems.append("missing rust_dsp.py; refresh the worker with scripts/setup_runtime_macos.py --force --dest " + str(runtime_dir))
    if libs.exists() or libs.is_symlink():
        if not libs.is_symlink():
            problems.append(
                "runtime/libs exists but is not a symlink (looks like a Windows runtime, or a stray"
                " directory): %s" % libs
            )
    return problems


def make_icns(assets_icons: Path, destination: Path, log=print) -> bool:
    """Build AppIcon.icns from assets/icons PNGs using macOS sips/iconutil."""
    if sys.platform != "darwin":
        log("  icon: skipped (not macOS; sips/iconutil are macOS-only)")
        return False
    sips = shutil.which("sips")
    iconutil = shutil.which("iconutil")
    if not sips or not iconutil:
        log("  icon: skipped (sips/iconutil not found); the app will use the generic icon")
        return False
    try:
        with tempfile.TemporaryDirectory(prefix="veyrasub-icon-") as tmp:
            iconset = Path(tmp) / "AppIcon.iconset"
            iconset.mkdir()
            for member, source_name, upscale in ICONSET_MEMBERS:
                source = assets_icons / source_name
                if not source.is_file():
                    log("  icon: skipped (missing %s)" % source)
                    return False
                target = iconset / member
                if upscale:
                    result = subprocess.run(
                        [sips, "-z", str(upscale), str(upscale), str(source), "--out", str(target)],
                        capture_output=True, text=True,
                    )
                    if result.returncode != 0 or not target.is_file():
                        log("  icon: skipped (sips failed: %s)" % (result.stderr or result.stdout).strip()[:200])
                        return False
                else:
                    shutil.copyfile(source, target)
            result = subprocess.run(
                [iconutil, "-c", "icns", str(iconset), "-o", str(destination)],
                capture_output=True, text=True,
            )
            if result.returncode != 0 or not destination.is_file():
                log("  icon: skipped (iconutil failed: %s)" % (result.stderr or result.stdout).strip()[:200])
                return False
        return True
    except OSError as exc:
        log("  icon: skipped (%s)" % exc)
        return False


def _tree_stats(root: Path):
    files = 0
    total = 0
    for dirpath, dirnames, filenames in os.walk(str(root), followlinks=False):
        for name in filenames:
            path = Path(dirpath) / name
            if path.is_symlink():
                continue
            files += 1
            try:
                total += path.stat().st_size
            except OSError:
                pass
    return files, total


def _make_staging(dist_dir: Path) -> Path:
    """Create a fresh private staging directory next to the final app bundle."""
    for _ in range(16):
        candidate = dist_dir / (".VeyraSub.app.staging-" + secrets.token_hex(6))
        try:
            # 0o700 on POSIX; a non-default mode restricts the DACL on Windows
            os.makedirs(str(candidate), mode=0o700 if os.name == "posix" else 0o777)
            return candidate
        except FileExistsError:
            continue
    raise RuntimeError("cannot create a staging directory under %s" % dist_dir)


def _publish(staging: Path, app: Path, dist_dir: Path) -> None:
    backup = dist_dir / (".VeyraSub.app.previous")
    if app.exists() or app.is_symlink():
        if app.is_symlink() or not app.is_dir():
            raise RuntimeError("refusing to replace %s: it is not an assembled VeyraSub.app directory" % app)
        if any(app.iterdir()) and not (app / "Contents" / "Info.plist").is_file():
            raise RuntimeError(
                "refusing to replace %s: it is a non-empty directory that does not look like an assembled"
                " VeyraSub.app (no Contents/Info.plist). Remove or rename it yourself first." % app
            )
        if backup.exists() or backup.is_symlink():
            shutil.rmtree(backup, ignore_errors=True)
        os.replace(str(app), str(backup))
        try:
            os.replace(str(staging), str(app))
        except OSError:
            os.replace(str(backup), str(app))
            raise
        shutil.rmtree(backup, ignore_errors=True)
    else:
        os.replace(str(staging), str(app))


def assemble_app(version, release_dir, runtime_dir, dist_dir, *, icon=True, log=print) -> Path:
    """Build ``<dist_dir>/VeyraSub.app`` and return its path."""
    version = common.resolve_version(version)
    release_dir = Path(release_dir)
    dist_dir = Path(dist_dir)
    runtime_dir = Path(runtime_dir) if runtime_dir else None

    missing = []
    for name in (common.BUNDLE_EXECUTABLE, common.CORE_EXECUTABLE, common.DSP_LIBRARY):
        if not (release_dir / name).is_file():
            missing.append(str(release_dir / name))
    for rel in ("assets/fonts/NotoSansSC-VF.ttf", "README.md", "LICENSE"):
        if not (common.ROOT / rel).is_file():
            missing.append(str(common.ROOT / rel))
    for rel in ("assets", "docs", "licenses"):
        if not (common.ROOT / rel).is_dir():
            missing.append(str(common.ROOT / rel) + "/")
    if missing:
        raise RuntimeError("missing build input(s):\n  " + "\n  ".join(missing))
    if runtime_dir is not None:
        problems = runtime_problems(runtime_dir)
        if problems:
            raise RuntimeError("unusable runtime directory:\n  " + "\n  ".join(problems))

    dist_dir.mkdir(parents=True, exist_ok=True)
    app = dist_dir / common.APP_BUNDLE
    if app.is_symlink():
        raise RuntimeError("refusing to replace symlink: %s" % app)
    staging = _make_staging(dist_dir)
    try:
        contents = staging / "Contents"
        macos = contents / "MacOS"
        resources = contents / "Resources"
        macos.mkdir(parents=True)
        resources.mkdir(parents=True)
        frameworks = contents / "Frameworks"
        frameworks.mkdir()
        shutil.copy2(release_dir / common.DSP_LIBRARY, frameworks / common.DSP_LIBRARY)

        log("  [assemble] executables -> Contents/MacOS/")
        for name, source_name in ((common.BUNDLE_EXECUTABLE, common.BUNDLE_EXECUTABLE),
                                  (common.CORE_EXECUTABLE, common.CORE_EXECUTABLE)):
            target = macos / name
            shutil.copy2(str(release_dir / source_name), str(target))
            os.chmod(str(target), 0o755)

        log("  [assemble] assets, docs, licenses, README, LICENSE -> Contents/Resources/")
        shutil.copytree(str(common.ROOT / "assets"), str(resources / "assets"), ignore=_ignore_junk())
        shutil.copytree(
            str(common.ROOT / "docs"), str(resources / "docs"), ignore=_ignore_junk(EXCLUDED_DOCS)
        )
        shutil.copytree(str(common.ROOT / "licenses"), str(resources / "licenses"), ignore=_ignore_junk())
        shutil.copy2(str(common.ROOT / "README.md"), str(resources / "README.md"))
        shutil.copy2(str(common.ROOT / "LICENSE"), str(resources / "LICENSE"))

        if runtime_dir is not None:
            log("  [assemble] macOS runtime: %s -> Contents/Resources/runtime/ (symlinks preserved)" % runtime_dir)
            shutil.copytree(
                str(runtime_dir), str(resources / "runtime"), symlinks=True, ignore=_ignore_junk()
            )
        else:
            log("  [assemble] runtime: skipped (--no-runtime / --skip-runtime)")

        plist = contents / "Info.plist"
        plist.write_bytes(common.info_plist_bytes(version))
        log("  [assemble] Info.plist: version %s, minimum macOS %s, bundle id %s"
            % (version, common.MIN_MACOS, common.BUNDLE_ID))

        if icon:
            if make_icns(common.ROOT / "assets" / "icons", resources / "AppIcon.icns", log=log):
                log("  [assemble] AppIcon.icns generated from assets/icons (1024px slot upscaled from app-512.png)")

        files, total = _tree_stats(staging)
        _publish(staging, app, dist_dir)
    except BaseException:
        shutil.rmtree(staging, ignore_errors=True)
        raise
    log("  [assemble] %s (%d files, %.1f MB)" % (app, files, total / 1e6))
    return app


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description="Assemble dist/VeyraSub.app from allowlisted software files.")
    parser.add_argument("--version", default=None, help="release version (default: Cargo.toml)")
    parser.add_argument("--release-dir", default=None,
                        help="directory with the built veyrasub and veyrasub-core (default: target/%s/release)" % common.TARGET_TRIPLE)
    parser.add_argument("--runtime-dir", default=None,
                        help="macOS runtime directory (default: auto-detect runtime/ or runtime-macos/)")
    parser.add_argument("--no-runtime", action="store_true", help="do not bundle a runtime (development only; not releasable)")
    parser.add_argument("--dist-dir", default=None, help="output directory (default: <project>/../dist)")
    parser.add_argument("--no-icon", action="store_true", help="skip AppIcon.icns generation")
    args = parser.parse_args(argv)
    try:
        version = common.resolve_version(args.version)
        release_dir = Path(args.release_dir) if args.release_dir else (
            common.ROOT / "target" / common.TARGET_TRIPLE / "release"
        )
        runtime_dir = None
        if not args.no_runtime:
            runtime_dir = Path(args.runtime_dir) if args.runtime_dir else common.find_mac_runtime()
            if runtime_dir is None:
                raise RuntimeError(
                    "no macOS runtime found under runtime/ or runtime-macos/; run"
                    " `python3 scripts/setup_runtime_macos.py` first or pass --runtime-dir DIR"
                )
        dist_dir = Path(args.dist_dir) if args.dist_dir else common.default_dist_dir()
        assemble_app(version, release_dir, runtime_dir, dist_dir, icon=not args.no_icon)
    except Exception as exc:
        print("ERROR: %s" % exc, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
