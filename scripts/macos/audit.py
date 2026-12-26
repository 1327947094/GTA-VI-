"""Release audit for the VeyraSub macOS app bundle and its zip archive.

The same rules are applied to

* a bundle directory on disk (``audit_app_tree``) -- used by
  ``package_macos.py`` before anything is zipped, and by
  ``verify_macos_release.py --app``;
* the entries of a finished ``VeyraSub-<version>-macos-arm64.zip``
  (``audit_zip``) -- works on any OS, so a Windows/Linux CI or a developer
  without a Mac can double-check the archive's names, Info.plist, runtime
  layout and Mach-O architectures.

What is enforced
----------------
* required software files exist (two executables, Info.plist, assets, docs,
  licences, Python runtime, worker package, ``.pth`` symlink wiring);
* Info.plist matches the release version and the bundle identity/minimum OS;
* no recognition resources: ``Contents/Resources/data`` (GameSub / manifest /
  resource data) must never be present, no ``.distribution`` folder, no
  ``gamesub``-named entry outside the worker code package
  ``Contents/Resources/runtime/app/gamesub`` (and no ``data`` folder inside it)
  and no generated ``veyrasub-resources.json`` manifest;
* the bundled runtime is the macOS layout only: python-build-standalone
  (``bin``/``lib``/``include``/``share``) + ``app/gamesub`` + the ``libs``
  compatibility symlink + ``runtime-ready.json``.  Windows runtime leftovers
  (``python.exe``, ``DLLs/``, ``Lib/``, ``tcl/``, ``manifests/`` ...) are
  rejected;
* generated/junk files (``__pycache__``, ``*.pyc``, ``*.log``, ``*.tmp``,
  ``.DS_Store`` ...) are rejected;
* every Mach-O binary that ends up in the bundle must contain an arm64 slice
  (no x86_64-only build, no Windows runtime sneaking in);
* symlinks must be the expected ones (``runtime/bin/python3 -> python3.12``,
  ``runtime/libs -> lib/python3.12/site-packages``) and must stay inside the
  bundle;
* the bundle carries a code signature (``Contents/_CodeSignature/CodeResources``
  exists -- the signature itself is only checked with ``codesign`` on macOS).

``audit_app_tree`` / ``audit_zip`` return a list of problem strings; an empty
list means the artifact passed.
"""

from __future__ import annotations

import json
import os
import re
import stat
import struct
import zipfile
from pathlib import Path

try:  # package import (python -m macos.audit)
    from . import common
except ImportError:  # sibling import when scripts/macos is on sys.path
    import common

BUNDLE_PREFIX = common.APP_BUNDLE + "/"
WORKER_CODE_DIR = "Contents/Resources/runtime/app/gamesub"
WORKER_CODE_PREFIX = WORKER_CODE_DIR + "/"
RUNTIME_PREFIX = "Contents/Resources/runtime/"
SITE_PACKAGES_PREFIX = RUNTIME_PREFIX + common.RUNTIME_SITE_PACKAGES + "/"
RESOURCES_PREFIX = "Contents/Resources/"

#: Directories python-build-standalone's ``install_only`` archive ships under
#: ``python/`` (verified against the pinned 3.12.16+20261215 archive) plus our
#: own additions (``app`` and the ``libs`` symlink).
RUNTIME_ALLOWED_TOP = {"bin", "lib", "include", "share", "app", "libs", "runtime-ready.json"}

JUNK_DIR_NAMES = {
    "__pycache__", ".pytest_cache", ".mypy_cache", ".ruff_cache", ".cache",
    ".Spotlight-V100", ".Trashes", ".fseventsd", ".AppleDouble", "__MACOSX",
}
JUNK_FILE_NAMES = {".DS_Store", "Thumbs.db", "desktop.ini"}
JUNK_SUFFIXES = (".pyc", ".pyo", ".log", ".tmp", ".part")

#: Files that must exist in every release bundle, relative to the bundle root.
REQUIRED_ALWAYS = (
    common.DSP_PATH,
    "Contents/MacOS/veyrasub",
    "Contents/MacOS/veyrasub-core",
    "Contents/Info.plist",
    "Contents/Resources/assets/fonts/NotoSansSC-VF.ttf",
    "Contents/Resources/README.md",
    "Contents/Resources/LICENSE",
    "Contents/Resources/docs/快速开始.txt",
    "Contents/Resources/docs/USER_GUIDE.md",
    "Contents/Resources/licenses/THIRD_PARTY_NOTICES.md",
)
REQUIRED_RUNTIME = (
    "Contents/Resources/runtime/bin/python3",
    "Contents/Resources/runtime/bin/python3.12",
    "Contents/Resources/runtime/runtime-ready.json",
    "Contents/Resources/runtime/app/gamesub/__init__.py",
    "Contents/Resources/runtime/app/gamesub/__main__.py",
    "Contents/Resources/runtime/app/gamesub/veyra_worker.py",
    "Contents/Resources/runtime/app/gamesub/rust_dsp.py",
    "Contents/Resources/runtime/lib/python3.12/site-packages/" + common.PTH_NAME,
    # bundled native libraries the worker's audio imports need
    "Contents/Resources/runtime/lib/python3.12/site-packages/_sounddevice_data/portaudio-binaries/libportaudio.dylib",
    "Contents/Resources/runtime/lib/python3.12/site-packages/_soundfile_data/libsndfile_arm64.dylib",
)
SIGNATURE_FILE = "Contents/_CodeSignature/CodeResources"


def is_junk_name(name: str) -> bool:
    """True for generated files/folders that must not be packaged."""
    if name in JUNK_DIR_NAMES or name in JUNK_FILE_NAMES:
        return True
    return name.lower().endswith(JUNK_SUFFIXES)


def is_junk_relpath(rel: str) -> bool:
    return any(is_junk_name(part) for part in rel.split("/") if part)


def required_entries(*, require_runtime: bool = True, require_signature: bool = True):
    entries = list(REQUIRED_ALWAYS)
    if require_runtime:
        entries.extend(REQUIRED_RUNTIME)
    if require_signature:
        entries.append(SIGNATURE_FILE)
    return entries


def _is_worker_code(rel: str) -> bool:
    return rel == WORKER_CODE_DIR or rel.startswith(WORKER_CODE_PREFIX)


#: Files outside the worker package whose name legitimately contains "gamesub":
#: the site-packages ``.pth`` that puts ``runtime/app`` on ``sys.path``.
GAMESUB_NAMED_ALLOWED = {SITE_PACKAGES_PREFIX + common.PTH_NAME}


def path_problems(rel: str):
    """Rules for one bundle-relative POSIX path (``Contents/...``)."""
    problems = []
    parts = rel.split("/")
    low_parts = [part.lower() for part in parts]
    low = rel.lower()

    # --- recognition resources / GameSub data: never shipped ----------------
    if rel == "Contents/Resources/data" or rel.startswith("Contents/Resources/data/"):
        problems.append("recognition resource root must not be packaged: " + rel)
    if ".distribution" in low_parts:
        problems.append("GameSub resource manifest folder must not be packaged: " + rel)
    if low_parts and low_parts[-1] == "veyrasub-resources.json":
        problems.append("generated resource manifest must not be packaged: " + rel)
    if any(is_junk_name(part) for part in parts):
        problems.append("generated/junk file must not be packaged: " + rel)

    for part in ([] if rel in GAMESUB_NAMED_ALLOWED else parts):
        if "gamesub" in part.lower():
            if not _is_worker_code(rel):
                problems.append("GameSub-named entry outside the worker code package: " + rel)
                break
            if part.lower() != "gamesub":
                # e.g. runtime/app/gamesub/GameSubResources/...: a payload dropped into the code package
                problems.append("GameSub-named entry inside the worker code package: " + rel)
                break
    if "data" in low_parts and "gamesub" in low_parts:
        problems.append("recognition data next to the gamesub name must not be packaged: " + rel)

    # --- bundled runtime must be the macOS layout only ----------------------
    if rel.startswith(RUNTIME_PREFIX):
        rest = rel[len(RUNTIME_PREFIX):]
        rparts = rest.split("/")
        top = rparts[0]
        if top not in RUNTIME_ALLOWED_TOP:
            problems.append(
                "unexpected entry in bundled runtime (not part of the macOS python-build-standalone"
                " layout / runtime-ready.json / app / libs): " + rel
            )
        elif top == "libs" and len(rparts) > 1:
            problems.append("runtime/libs must be the compatibility symlink, not a directory tree: " + rel)
        elif top == "app" and len(rparts) > 1 and rparts[1] != "gamesub":
            problems.append("unexpected entry under runtime/app: " + rel)
        elif top == "runtime-ready.json" and len(rparts) > 1:
            problems.append("runtime-ready.json must be a file: " + rel)
        if rel.startswith(SITE_PACKAGES_PREFIX):
            # site-packages keeps the universal2 sounddevice wheel's Windows PortAudio DLLs,
            # but Windows-only native modules / launchers are never legitimate here.
            if low.endswith((".exe", ".pyd", ".msi", "._pth", ".bat", ".ps1")):
                problems.append("Windows runtime artifact must not be packaged: " + rel)
        elif low.endswith((".exe", ".dll", ".pyd", ".msi", ".cat", "._pth", ".bat", ".ps1")):
            problems.append("Windows runtime artifact must not be packaged: " + rel)

    # --- no stray top-level ``GameSub`` payload folders ----------------------
    if rel.startswith(RESOURCES_PREFIX + "resources/") or rel.startswith(RESOURCES_PREFIX + "manifests/"):
        problems.append("unexpected resource/manifest directory in Resources: " + rel)

    return problems


# ---------------------------------------------------------------------------
# Mach-O helpers
# ---------------------------------------------------------------------------

_MACHO_SUFFIXES = (".so", ".dylib", ".bundle", ".o")
_MACHO_PATH_PREFIXES = ("Contents/MacOS/", RUNTIME_PREFIX + "bin/")


def _macho_candidate(rel: str) -> bool:
    """Cheap pre-filter for zip entries (tree walks inspect every file)."""
    if rel.startswith(_MACHO_PATH_PREFIXES):
        return True
    return rel.lower().endswith(_MACHO_SUFFIXES)


def _check_arch(rel: str, head: bytes, problems, *, required: bool = False):
    archs = common.macho_architectures(head)
    if archs is None:
        if required:
            problems.append("not a Mach-O binary (or truncated header): " + rel)
        return False
    if "arm64" not in archs:
        problems.append("Mach-O binary has no arm64 slice (%s): %s" % (", ".join(sorted(archs)) or "none", rel))
    return True


# ---------------------------------------------------------------------------
# Info.plist / marker checks
# ---------------------------------------------------------------------------

def _check_plist_bytes(data: bytes, version: str, problems):
    problems.extend(common.check_info_plist(data, version))


def _check_marker(data: bytes, problems, label: str = "runtime-ready.json"):
    try:
        marker = json.loads(data.decode("utf-8"))
    except Exception as exc:
        problems.append("%s: not valid JSON: %s" % (label, exc))
        return
    if not isinstance(marker, dict):
        problems.append("%s: top-level JSON is not an object" % label)
        return
    if marker.get("platform") != common.RUNTIME_PLATFORM:
        problems.append(
            "%s: platform is %r, expected %r (not a macOS arm64 runtime)"
            % (label, marker.get("platform"), common.RUNTIME_PLATFORM)
        )
    python = marker.get("python") or {}
    if isinstance(python, dict):
        if python.get("version") != common.PYTHON_VERSION:
            problems.append(
                "%s: python.version is %r, expected %r"
                % (label, python.get("version"), common.PYTHON_VERSION)
            )
        if python.get("sha256") != common.PYTHON_SHA256:
            problems.append("%s: python.sha256 does not match the pinned archive" % label)
    if marker.get("wheels") != common.dependency_versions():
        problems.append("%s: dependency pin list differs from the scripts" % label)


def _check_entry_kinds(entries: dict, problems, required_names):
    """*entries* maps rel -> (kind, target_or_None); kind in file/symlink/dir."""
    for rel in required_names:
        kind = entries.get(rel, (None, None))[0]
        if kind is None:
            problems.append("missing required file: " + rel)
        elif kind == "dir":
            problems.append("required file is a directory: " + rel)


def _check_symlinks(entries: dict, problems):
    for rel, (kind, target) in sorted(entries.items()):
        if kind != "symlink":
            continue
        if target is None:
            problems.append("symlink entry has no target: " + rel)
            continue
        if target.startswith("/") or ".." in target.split("/"):
            problems.append("symlink must stay inside the bundle: %s -> %s" % (rel, target))
    bin_py = entries.get(RUNTIME_PREFIX + common.RUNTIME_PYTHON)
    if bin_py and bin_py[0] == "symlink":
        # the link lives in runtime/bin/, so its target is relative to that directory
        expected_target = common.RUNTIME_PYTHON_REAL.rsplit("/", 1)[-1]
        if bin_py[1] != expected_target:
            problems.append(
                "runtime/bin/python3 is a symlink to %r, expected %r" % (bin_py[1], expected_target)
            )
    libs = entries.get(RUNTIME_PREFIX + "libs")
    if libs is not None:
        if libs[0] != "symlink":
            problems.append(
                "runtime/libs must be a symlink to %s (found a real %s); a real runtime/libs"
                " tree looks like the Windows runtime or a stray directory"
                % (common.LIBS_LINK_TARGET, libs[0])
            )
        elif libs[1] != common.LIBS_LINK_TARGET:
            problems.append(
                "runtime/libs points to %r, expected %r" % (libs[1], common.LIBS_LINK_TARGET)
            )


# ---------------------------------------------------------------------------
# Tree audit
# ---------------------------------------------------------------------------

def audit_app_tree(app_dir, version: str, *, require_runtime: bool = True, require_signature: bool = True):
    """Audit an extracted ``VeyraSub.app`` directory; returns a list of problems."""
    app_dir = Path(app_dir)
    problems = []
    if not app_dir.exists():
        return ["app bundle not found: %s" % app_dir]
    if not app_dir.is_dir():
        return ["app path is not a directory: %s" % app_dir]
    if app_dir.is_symlink():
        return ["app path must not be a symlink: %s" % app_dir]

    entries = {}
    for dirpath, dirnames, filenames in os.walk(str(app_dir), followlinks=False):
        base = Path(dirpath)
        kept = []
        for name in sorted(dirnames):
            path = base / name
            rel = path.relative_to(app_dir).as_posix()
            if path.is_symlink():
                entries[rel] = ("symlink", _readlink(path))
            else:
                entries[rel] = ("dir", None)
                kept.append(name)
        dirnames[:] = kept
        for name in sorted(filenames):
            path = base / name
            rel = path.relative_to(app_dir).as_posix()
            if path.is_symlink():
                entries[rel] = ("symlink", _readlink(path))
            else:
                entries[rel] = ("file", None)

    required = required_entries(require_runtime=require_runtime, require_signature=require_signature)
    _check_entry_kinds(entries, problems, required)

    for rel, (kind, _target) in sorted(entries.items()):
        if rel == "Contents":
            continue  # the bundle's own Contents/ directory entry
        if not rel.startswith("Contents/"):
            # only Contents/ is meaningful for a .app bundle
            problems.append("unexpected entry outside Contents/: " + rel)
            continue
        for problem in path_problems(rel):
            if problem not in problems:
                problems.append(problem)

    _check_symlinks(entries, problems)

    plist_path = app_dir / "Contents" / "Info.plist"
    if plist_path.is_file():
        _check_plist_bytes(plist_path.read_bytes(), version, problems)

    marker_path = app_dir / "Contents" / "Resources" / "runtime" / common.RUNTIME_MARKER
    if require_runtime and marker_path.is_file():
        _check_marker(marker_path.read_bytes(), problems)

    # Mach-O architecture: every Mach-O file in the tree must carry arm64,
    # and the three main binaries must be Mach-O arm64.
    for rel, (kind, _target) in sorted(entries.items()):
        if kind != "file":
            continue
        path = app_dir / rel
        try:
            with path.open("rb") as handle:
                head = handle.read(4096)
        except OSError as exc:
            problems.append("cannot read %s: %s" % (rel, exc))
            continue
        mandatory = rel in common.REQUIRED_ARM64_MACHO
        archs = common.macho_architectures(head)
        if archs is None:
            if mandatory:
                problems.append("not a Mach-O binary (or truncated header): " + rel)
            continue
        _check_arch(rel, head, problems, required=mandatory)
    return problems


def _readlink(path: Path) -> str:
    try:
        return os.readlink(str(path))
    except OSError:
        return ""


# ---------------------------------------------------------------------------
# Zip audit
# ---------------------------------------------------------------------------

def _zip_kind(info: zipfile.ZipInfo):
    mode = (info.external_attr >> 16) & 0xFFFF
    file_type = stat.S_IFMT(mode)
    if file_type == stat.S_IFLNK:
        return "symlink"
    if info.filename.endswith("/") or file_type == stat.S_IFDIR:
        return "dir"
    return "file"


def _safe_zip_name(name: str) -> bool:
    if not name or name.startswith("/") or "\\" in name:
        return False
    return ".." not in name.split("/") and not re.match(r"^[A-Za-z]:", name)


def audit_zip(zip_path, version: str, *, require_runtime: bool = True, require_signature: bool = True,
              check_crc: bool = True):
    """Audit a finished ``VeyraSub-<version>-macos-arm64.zip``; returns problems."""
    zip_path = Path(zip_path)
    problems = []
    if not zip_path.is_file():
        return ["archive not found: %s" % zip_path]
    try:
        archive = zipfile.ZipFile(zip_path)
    except (OSError, zipfile.BadZipFile) as exc:
        return ["not a readable zip archive: %s (%s)" % (zip_path, exc)]

    with archive:
        infos = archive.infolist()
        names = [info.filename for info in infos]
        if len(names) != len(set(names)):
            duplicates = sorted({name for name in names if names.count(name) > 1})
            problems.append("duplicate archive members: %s" % ", ".join(duplicates[:5]))

        entries = {}
        for info in infos:
            name = info.filename
            if not _safe_zip_name(name):
                problems.append("unsafe archive path: %r" % name)
                continue
            if not name.startswith(BUNDLE_PREFIX):
                problems.append("archive top level must be %s only; found %r" % (common.APP_BUNDLE, name))
                continue
            rel = name[len(BUNDLE_PREFIX):].rstrip("/")
            if not rel:
                continue  # the VeyraSub.app/ directory entry itself
            kind = _zip_kind(info)
            target = None
            if kind == "symlink":
                try:
                    target = archive.read(info).decode("utf-8", "surrogateescape")
                except Exception as exc:
                    problems.append("cannot read symlink entry %s: %s" % (rel, exc))
            entries.setdefault(rel, (kind, target))
            if rel == "Contents":
                continue  # the bundle's own Contents/ directory entry
            if not rel.startswith("Contents/"):
                problems.append("unexpected entry outside Contents/: " + rel)
                continue
            for problem in path_problems(rel):
                if problem not in problems:
                    problems.append(problem)

        required = required_entries(require_runtime=require_runtime, require_signature=require_signature)
        _check_entry_kinds(entries, problems, required)
        _check_symlinks(entries, problems)

        plist_rel = "Contents/Info.plist"
        if entries.get(plist_rel, (None,))[0] == "file":
            _check_plist_bytes(archive.read(BUNDLE_PREFIX + plist_rel), version, problems)

        marker_rel = RUNTIME_PREFIX + common.RUNTIME_MARKER
        if require_runtime and entries.get(marker_rel, (None,))[0] == "file":
            _check_marker(archive.read(BUNDLE_PREFIX + marker_rel), problems)

        # Mach-O architecture (pre-filtered by suffix/path to stay fast).
        for rel, (kind, _target) in sorted(entries.items()):
            if kind != "file":
                continue
            mandatory = rel in common.REQUIRED_ARM64_MACHO
            if not mandatory and not _macho_candidate(rel):
                continue
            try:
                with archive.open(BUNDLE_PREFIX + rel) as handle:
                    head = handle.read(4096)
            except Exception as exc:
                problems.append("cannot read %s from archive: %s" % (rel, exc))
                continue
            if not mandatory and common.macho_architectures(head[:8]) is None and not rel.lower().endswith(
                (".so", ".dylib", ".bundle")
            ):
                continue  # e.g. a shell/python launcher in bin/ -- not Mach-O, fine
            if not mandatory and common.macho_architectures(head[:8]) is None:
                problems.append("file with a Mach-O extension is not a Mach-O binary: " + rel)
                continue
            _check_arch(rel, head, problems, required=mandatory)

        if check_crc:
            try:
                bad = archive.testzip()
            except Exception as exc:
                bad = None
                problems.append("archive CRC test failed: %s" % exc)
            if bad:
                problems.append("corrupt archive member (CRC mismatch): " + bad)
    return problems


def describe_zip(zip_path):
    """Small summary of an archive for verify/report output."""
    with zipfile.ZipFile(str(zip_path)) as archive:
        infos = archive.infolist()
        files = [info for info in infos if not info.is_dir()]
        summary = {
            "entries": len(infos),
            "files": len(files),
            "uncompressed_bytes": sum(info.file_size for info in files),
        }
        marker_rel = BUNDLE_PREFIX + RUNTIME_PREFIX + common.RUNTIME_MARKER
        try:
            marker = json.loads(archive.read(marker_rel).decode("utf-8"))
            summary["platform"] = marker.get("platform")
            summary["python_version"] = (marker.get("python") or {}).get("version")
            summary["dependencies"] = marker.get("wheels")
            summary["built_utc"] = marker.get("built_utc")
            summary["runtime_files"] = marker.get("files")
            summary["runtime_bytes"] = marker.get("bytes")
        except Exception:
            pass
    return summary
