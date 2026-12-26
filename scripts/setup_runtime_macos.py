"""Stage the isolated macOS arm64 CPython 3.12 runtime used by the GameSub worker.

Run this on an Apple Silicon Mac (macOS 14.4+, native arm64 ``python3``; the
Xcode Command Line Tools' ``/usr/bin/python3`` is enough -- the system Python
is only the *installer*, the worker never uses it)::

    python3 scripts/setup_runtime_macos.py --list     # show the pins, no changes
    python3 scripts/setup_runtime_macos.py            # build the runtime
    python3 scripts/setup_runtime_macos.py --force    # rebuild from cache/re-download

What it builds (``--dest DIR`` defaults to ``VeyraSub/runtime-macos`` when the
repository's ``runtime/`` already holds the Windows runtime, otherwise
``VeyraSub/runtime``)::

    runtime/bin/python3                    CPython 3.12.16 (python-build-standalone
                                           install_only, aarch64-apple-darwin, SHA256 pinned)
    runtime/bin/python3 -> python3.12      symlink from the archive
    runtime/lib/python3.12/site-packages/  macOS arm64 wheels (pinned version + SHA256 each)
    runtime/lib/python3.12/site-packages/_veyrasub_gamesub.pth  -> ../../../app
    runtime/libs -> lib/python3.12/site-packages   compatibility symlink (see below)
    runtime/app/gamesub/                   authoritative VeyraSub worker package (NOT the older
                                           vendor/ copy; override with --gamesub-src)
    runtime/runtime-ready.json             marker: platform, pins, gamesub digest, file count/bytes

Why these details matter
------------------------
* The Rust launcher runs ``<runtime>/bin/python3 -m gamesub ... veyra-worker``
  with the user data dir as cwd and no PYTHONPATH, so the package under
  ``runtime/app`` is made importable through a ``.pth`` file in site-packages.
* ``gamesub.police_discovery_process`` starts an isolated child with
  ``sys.executable -I -S`` and only adds ``runtime/libs`` / ``site-packages``
  directories to its path.  The relative symlink ``runtime/libs ->
  lib/python3.12/site-packages`` keeps that child working without patching the
  worker.
* macOS dependencies are the Windows set **minus pyaudiowpatch** (WASAPI
  loopback is Windows-only): numpy, scipy, sounddevice, soundfile, srt,
  webvtt-py, psutil, cffi, pycparser, typing-extensions, numba, llvmlite.
  Versions match ``scripts/setup_runtime.py`` WHEELS.  ``srt`` 3.5.3 has no
  wheel on PyPI; as on Windows its pure-Python ``srt.py`` is copied out of the
  pinned sdist together with PKG-INFO/LICENSE as ``srt-3.5.3.dist-info``.
* Downloads are cached under ``.cache/macos-runtime`` (``--cache-dir``),
  verified against the pinned SHA256/size, and resumed with HTTP Range
  requests when a connection drops (GitHub/PyPI transfers do drop).
* The runtime is assembled in a sibling staging directory and only swapped
  into place after extraction, wheel install and the import probe all pass, so
  a failed run leaves an existing runtime untouched.  The script refuses to
  overwrite a non-empty directory that is not a macOS runtime produced by this
  script (e.g. the Windows ``runtime/`` of this repository).
* No recognition resources, no ``data/`` directory, no Python code from this
  repository's ``runtime/`` other than ``runtime/app/gamesub`` is ever read.

``--skip-verify`` skips only the import/version probe.
"""

from __future__ import annotations

import argparse
import datetime as _datetime
import hashlib
import http.client
import json
import os
import platform
import shutil
import subprocess
import sys
import tarfile
import time
import urllib.error
import urllib.request
from pathlib import Path

SCRIPTS_DIR = Path(__file__).resolve().parent
if str(SCRIPTS_DIR / "macos") not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR / "macos"))
import common  # noqa: E402

ROOT = common.ROOT
DEFAULT_CACHE = ROOT / ".cache" / "macos-runtime"

USER_AGENT = "VeyraSub-macos-runtime-setup/1.1"
READ_BYTES = 256 * 1024
DOWNLOAD_TIMEOUT = 45.0
DOWNLOAD_ATTEMPTS = 12
METADATA_TIMEOUT = 25.0
METADATA_ATTEMPTS = 6

WHEEL_PACKAGES = tuple(name for name in common.WHEEL_PINS)
# Mirrors the audit rule for site-packages (scripts/macos/audit.py): these are
# Windows-only binaries/launchers and must not ship inside the macOS runtime.
NON_MACOS_LAUNCHER_SUFFIXES = (".exe", ".pyd", ".msi", "._pth", ".bat", ".ps1")


def log(message: str) -> None:
    print(message, flush=True)


# ---------------------------------------------------------------------------
# Network: resumable, SHA256-checked downloads
# ---------------------------------------------------------------------------

def _retry_delay(attempt: int) -> float:
    return float(min(2 ** min(attempt, 3), 10))


def download(url: str, dest: Path, expected: str, expected_size: int | None = None,
             *, attempts: int = DOWNLOAD_ATTEMPTS, timeout: float = DOWNLOAD_TIMEOUT) -> Path:
    """Fetch *url* into *dest*; never accept bytes that fail SHA256/size.

    A dropped connection leaves ``<name>.part``; the next attempt resumes it
    with an HTTP Range request and only appends when the server answers 206
    with a matching Content-Range.  A short body (urllib returning EOF without
    an exception) is treated as a failed attempt, not as a complete download.
    """
    dest = Path(dest)
    if dest.is_file():
        actual = common.sha256_file(dest)
        size_ok = expected_size is None or dest.stat().st_size == expected_size
        if actual == expected and size_ok:
            log("  cached %s" % dest.name)
            return dest
        log("  cached %s failed verification; downloading it again" % dest.name)
        dest.unlink()
    dest.parent.mkdir(parents=True, exist_ok=True)
    part = dest.with_name(dest.name + ".part")
    if part.is_file() and expected_size is not None and part.stat().st_size > expected_size:
        part.unlink()
    last = None
    for attempt in range(attempts):
        try:
            if part.is_file() and expected_size is not None and part.stat().st_size == expected_size:
                if common.sha256_file(part) == expected:
                    part.replace(dest)
                    log("  saved %s (%.1f MB, sha256 %s...)" % (dest.name, expected_size / 1e6, expected[:16]))
                    return dest
                part.unlink()
            offset = part.stat().st_size if part.is_file() else 0
            headers = {"User-Agent": USER_AGENT, "Accept-Encoding": "identity"}
            if offset:
                headers["Range"] = "bytes=%d-" % offset
            request = urllib.request.Request(url, headers=headers)
            with urllib.request.urlopen(request, timeout=timeout) as response:
                status = getattr(response, "status", None)
                if offset and status == 206:
                    content_range = response.headers.get("Content-Range", "")
                    if not content_range.startswith("bytes %d-" % offset):
                        raise ValueError("unexpected Content-Range %r for %s" % (content_range, dest.name))
                    mode = "ab"
                    log("  resuming %s at %.1f MB" % (dest.name, offset / 1e6))
                else:
                    if offset:
                        log("  server ignored Range for %s; restarting from zero" % dest.name)
                    mode = "wb"
                    offset = 0
                declared = response.headers.get("Content-Length")
                received = 0
                with part.open(mode) as out:
                    while True:
                        block = response.read(READ_BYTES)
                        if not block:
                            break
                        received += len(block)
                        out.write(block)
                        out.flush()
                if declared is not None and declared.isdigit() and received != int(declared):
                    raise OSError(
                        "connection closed after %d of %s bytes for %s" % (received, declared, dest.name)
                    )
            total = part.stat().st_size
            actual = common.sha256_file(part)
            if expected_size is not None and total != expected_size:
                part.unlink(missing_ok=True)
                raise ValueError("size mismatch for %s: got %d, want %d" % (dest.name, total, expected_size))
            if actual != expected:
                part.unlink(missing_ok=True)
                raise ValueError("SHA256 mismatch for %s: got %s, want %s" % (dest.name, actual, expected))
            part.replace(dest)
            log("  saved %s (%.1f MB, sha256 %s...)" % (dest.name, total / 1e6, actual[:16]))
            return dest
        except urllib.error.HTTPError as exc:
            last = exc
            if exc.code == 416:  # the .part no longer matches the remote object
                part.unlink(missing_ok=True)
            kept = part.stat().st_size if part.is_file() else 0
            log("  HTTP %d while downloading %s (%d bytes kept)" % (exc.code, dest.name, kept))
        except (OSError, ValueError, http.client.HTTPException) as exc:
            last = exc
            kept = part.stat().st_size if part.is_file() else 0
            log("  %s while downloading %s: %s (%d bytes kept)" % (type(exc).__name__, dest.name, exc, kept))
        if attempt + 1 < attempts:
            delay = _retry_delay(attempt)
            log("  retry %d/%d in %.0fs" % (attempt + 2, attempts, delay))
            time.sleep(delay)
    raise RuntimeError("could not download %s after %d attempts; last error: %s" % (url, attempts, last))


def fetch_pypi_json(package: str, version: str, cache: Path) -> dict:
    """Read PyPI's JSON document for an exact version, cached on disk."""
    cache_file = cache / "metadata" / ("%s-%s.json" % (package, version))
    if cache_file.is_file():
        try:
            document = json.loads(cache_file.read_text(encoding="utf-8"))
            if (
                isinstance(document, dict)
                and "urls" in document
                and (document.get("info") or {}).get("version") == version
            ):
                return document
        except (OSError, ValueError):
            pass
    url = "https://pypi.org/pypi/%s/%s/json" % (package, version)
    last = None
    for attempt in range(METADATA_ATTEMPTS):
        try:
            request = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
            with urllib.request.urlopen(request, timeout=METADATA_TIMEOUT) as response:
                document = json.loads(response.read().decode("utf-8"))
            if not isinstance(document, dict) or "urls" not in document:
                raise ValueError("unexpected PyPI metadata document")
            cache_file.parent.mkdir(parents=True, exist_ok=True)
            tmp = cache_file.with_name(cache_file.name + ".tmp")
            tmp.write_text(json.dumps(document), encoding="utf-8")
            tmp.replace(cache_file)
            return document
        except (OSError, ValueError, http.client.HTTPException) as exc:
            last = exc
            log("  %s while reading metadata for %s==%s: %s" % (type(exc).__name__, package, version, exc))
            if attempt + 1 < METADATA_ATTEMPTS:
                delay = _retry_delay(attempt)
                log("  retry metadata in %.0fs" % delay)
                time.sleep(delay)
    raise RuntimeError("could not read PyPI metadata %s after %d attempts: %s" % (url, METADATA_ATTEMPTS, last))


def resolve_pypi_file(package: str, version: str, filename: str, expected_sha256: str, expected_size: int,
                      cache: Path) -> str:
    """Return the download URL of the exact pinned file, cross-checked with PyPI."""
    meta = fetch_pypi_json(package, version, cache)
    match = next((item for item in meta.get("urls", []) if item.get("filename") == filename), None)
    if match is None:
        candidates = [
            item.get("filename")
            for item in meta.get("urls", [])
            if "macosx" in item.get("filename", "") or "none-any" in item.get("filename", "")
        ]
        raise RuntimeError(
            "PyPI %s==%s does not list the pinned file %s (available candidates: %s). "
            "Refresh the pins in scripts/macos/common.py." % (package, version, filename, ", ".join(candidates[:8]))
        )
    digest = (match.get("digests") or {}).get("sha256")
    if digest != expected_sha256:
        raise RuntimeError(
            "PyPI digest for %s differs from the pin (%s != %s); refusing to download"
            % (filename, digest, expected_sha256)
        )
    if match.get("size") is not None and int(match["size"]) != expected_size:
        raise RuntimeError(
            "PyPI size for %s differs from the pin (%s != %s)" % (filename, match["size"], expected_size)
        )
    return match["url"]


# ---------------------------------------------------------------------------
# Helpers
# ---------------------------------------------------------------------------

def remove_bytecode(root: Path) -> None:
    """Drop ``__pycache__`` trees and loose .pyc/.pyo files without following symlinks."""
    for dirpath, dirnames, filenames in os.walk(str(root), topdown=True, followlinks=False):
        for name in list(dirnames):
            full = os.path.join(dirpath, name)
            if os.path.islink(full):
                dirnames.remove(name)
            elif name == "__pycache__":
                shutil.rmtree(full, ignore_errors=True)
                dirnames.remove(name)
        for name in filenames:
            if name.endswith((".pyc", ".pyo")):
                full = os.path.join(dirpath, name)
                if not os.path.islink(full):
                    try:
                        os.unlink(full)
                    except OSError:
                        pass


def _tree_stats(root: Path):
    """(regular files, bytes) under *root*, symlinks/directories not counted."""
    files = 0
    total = 0
    for dirpath, dirnames, filenames in os.walk(str(root), followlinks=False):
        for name in filenames:
            full = Path(dirpath) / name
            if full.is_symlink():
                continue
            files += 1
            try:
                total += full.stat().st_size
            except OSError:
                pass
    return files, total


def tree_digest(root: Path):
    """(sha256 over sorted 'relpath\\0digest' lines, entry count) for *root*."""
    root = Path(root)
    rows = []
    for dirpath, dirnames, filenames in os.walk(str(root), followlinks=False):
        for name in list(dirnames):
            full = os.path.join(dirpath, name)
            if os.path.islink(full):
                rel = os.path.relpath(full, str(root)).replace(os.sep, "/")
                rows.append((rel, "link:" + os.readlink(full)))
        for name in filenames:
            full = os.path.join(dirpath, name)
            rel = os.path.relpath(full, str(root)).replace(os.sep, "/")
            if os.path.islink(full):
                rows.append((rel, "link:" + os.readlink(full)))
            else:
                rows.append((rel, common.sha256_file(Path(full))))
    rows.sort()
    digest = hashlib.sha256()
    for rel, row_digest in rows:
        digest.update((rel + "\0" + row_digest + "\n").encode("utf-8"))
    return digest.hexdigest(), len(rows)


def _env_without_python_paths() -> dict:
    env = {key: value for key, value in os.environ.items() if not key.startswith("PYTHON")}
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    env["PYTHONUTF8"] = "1"
    env["PYTHONIOENCODING"] = "utf-8"
    env["PIP_DISABLE_PIP_VERSION_CHECK"] = "1"
    env["PIP_NO_INPUT"] = "1"
    return env


def _tail(text: str, limit: int = 4000) -> str:
    text = (text or "").strip()
    return text if len(text) <= limit else "..." + text[-limit:]


# ---------------------------------------------------------------------------
# Destination / source resolution
# ---------------------------------------------------------------------------

def resolve_dest(explicit=None) -> Path:
    """Where the macOS runtime is published.

    ``--dest`` wins.  Without it: ``VeyraSub/runtime`` when that directory is
    absent/empty or already a macOS runtime; otherwise ``VeyraSub/runtime-macos``
    so the checked-in Windows ``runtime/`` is never touched.
    """
    if explicit:
        return Path(os.path.abspath(os.path.expanduser(str(explicit))))
    runtime = ROOT / "runtime"
    if common.marker_platform(runtime) == common.RUNTIME_PLATFORM:
        return runtime
    if not runtime.exists():
        return runtime
    if runtime.is_dir() and not runtime.is_symlink() and not any(runtime.iterdir()):
        return runtime
    return ROOT / "runtime-macos"


def check_dest(dest: Path, force: bool) -> bool:
    """Validate *dest*; return True when a build should run, False when already staged."""
    if dest.is_symlink():
        raise RuntimeError("refusing to write a runtime into a symlink: %s" % dest)
    if dest.exists() and not dest.is_dir():
        raise RuntimeError("destination exists and is not a directory: %s" % dest)
    protected = {Path(os.path.abspath(os.sep)), Path.home().resolve(), ROOT.resolve(), ROOT.resolve().parent}
    if dest.resolve() in protected:
        raise RuntimeError("refusing to use %s as the runtime directory" % dest)
    if ROOT.resolve().is_relative_to(dest.resolve()):
        raise RuntimeError("refusing to use %s as the runtime directory: it contains the project" % dest)
    if dest.exists():
        entries = list(dest.iterdir())
        if entries:
            if common.marker_platform(dest) != common.RUNTIME_PLATFORM:
                raise RuntimeError(
                    "refusing to replace %s: it is not a macOS runtime built by this script (its"
                    " runtime-ready.json is missing or not platform=macos-arm64). It may be the Windows"
                    " runtime/ or other user data -- pick another --dest (for example --dest runtime-macos)"
                    " or move it away yourself." % dest
                )
            if not force:
                return False
    return True


def resolve_gamesub_src(explicit=None) -> Path:
    """The worker package to copy.

    Default: the authoritative published copy ``VeyraSub/runtime/app/gamesub``
    (it contains VeyraSub-local patches such as ``continuity.py``/radio music
    that the older ``vendor/`` copy lacks).  ``--gamesub-src`` overrides it, e.g.
    on a source-only checkout without the runtime directory.
    """
    if explicit:
        src = Path(os.path.abspath(os.path.expanduser(str(explicit))))
    elif (common.AUTHORITATIVE_GAMESUB / "__init__.py").is_file():
        src = common.AUTHORITATIVE_GAMESUB
    else:
        raise RuntimeError(
            "authoritative worker package not found: %s/__init__.py is missing. The vendored copy is"
            " older than the published runtime (missing VeyraSub-local patches); pass --gamesub-src"
            " explicitly only if you intentionally accept that."
            % common.AUTHORITATIVE_GAMESUB
        )
    if not src.is_dir():
        raise RuntimeError("gamesub source is not a directory: %s" % src)
    for name in ("__init__.py", "__main__.py", "veyra_worker.py", "rust_dsp.py"):
        if not (src / name).is_file():
            raise RuntimeError("gamesub source %s is missing %s" % (src, name))
    return src


def _safe_remove_tree(path: Path) -> None:
    if path.is_symlink() or path.is_file():
        raise RuntimeError("refusing to remove non-directory path: %s" % path)
    if path.is_dir():
        shutil.rmtree(str(path))


# ---------------------------------------------------------------------------
# Steps
# ---------------------------------------------------------------------------

def obtain_python_archive(cache: Path, local_archive=None) -> Path:
    if local_archive:
        path = Path(os.path.abspath(os.path.expanduser(str(local_archive))))
        if not path.is_file():
            raise RuntimeError("--python-archive file not found: %s" % path)
        actual = common.sha256_file(path)
        if actual != common.PYTHON_SHA256:
            raise RuntimeError(
                "--python-archive %s has sha256 %s, expected %s (python-build-standalone %s)"
                % (path, actual, common.PYTHON_SHA256, common.PYTHON_FULL_VERSION)
            )
        log("  using local archive %s (sha256 matches the pin)" % path)
        return path
    dest = cache / "python-archive" / common.PYTHON_ARCHIVE_NAME
    return download(common.PYTHON_URL, dest, common.PYTHON_SHA256, common.PYTHON_ARCHIVE_SIZE)


def extract_python(archive: Path, staging: Path) -> None:
    """Extract the install_only archive, stripping its single ``python/`` top dir."""
    with tarfile.open(str(archive), "r:gz") as bundle:
        members = bundle.getmembers()
        prefix = common.PYTHON_TOP_DIR + "/"
        for member in members:
            name = member.name
            if not (name == common.PYTHON_TOP_DIR or name.startswith(prefix)):
                raise RuntimeError("unexpected top-level entry in python archive: %r" % name)
            parts = name.split("/")
            if name.startswith("/") or "\\" in name or ".." in parts:
                raise RuntimeError("unsafe path in python archive: %r" % name)
            if member.issym() or member.islnk():
                target = member.linkname
                if target.startswith("/") or "\\" in target or ".." in target.split("/"):
                    raise RuntimeError("unsafe link in python archive: %r -> %r" % (name, target))
        kwargs = {}
        if hasattr(tarfile, "tar_filter"):  # Python 3.12+: silence the extraction-filter warning
            kwargs["filter"] = "tar"
        bundle.extractall(str(staging), members=members, **kwargs)
    extracted = staging / common.PYTHON_TOP_DIR
    if not extracted.is_dir():
        raise RuntimeError("python archive did not contain a %s/ directory" % common.PYTHON_TOP_DIR)
    for child in extracted.iterdir():
        os.replace(str(child), str(staging / child.name))
    extracted.rmdir()


def ensure_pip(python: Path) -> None:
    env = _env_without_python_paths()
    probe = subprocess.run([str(python), "-I", "-m", "pip", "--version"], capture_output=True, text=True,
                           errors="replace", env=env, timeout=180)
    if probe.returncode == 0:
        log("  pip: %s" % (probe.stdout.strip().splitlines() or ["ok"])[0])
        return
    log("  bundled pip not usable (%s); trying ensurepip" % _tail(probe.stderr or probe.stdout, 200))
    boot = subprocess.run([str(python), "-I", "-m", "ensurepip", "--upgrade", "--default-pip"],
                          capture_output=True, text=True, errors="replace", env=env, timeout=600)
    if boot.returncode != 0:
        raise RuntimeError("bundled Python has no working pip and ensurepip failed:\n%s"
                           % _tail(boot.stderr or boot.stdout))
    probe = subprocess.run([str(python), "-I", "-m", "pip", "--version"], capture_output=True, text=True,
                           errors="replace", env=env, timeout=180)
    if probe.returncode != 0:
        raise RuntimeError("pip still not usable after ensurepip:\n%s" % _tail(probe.stderr or probe.stdout))
    log("  pip after ensurepip: %s" % (probe.stdout.strip().splitlines() or ["ok"])[0])


def install_wheels(python: Path, wheelhouse: Path, site_packages: Path) -> None:
    """Install the 11 pinned wheels from the local, hash-verified wheelhouse."""
    requirements = ["%s==%s" % (name, common.WHEEL_PINS[name][0]) for name in WHEEL_PACKAGES]
    command = [
        str(python), "-I", "-m", "pip", "install",
        "--no-index", "--find-links", str(wheelhouse),
        "--only-binary=:all:", "--no-deps", "--no-cache-dir", "--no-compile",
        "--no-warn-script-location", "--disable-pip-version-check",
        "--target", str(site_packages),
    ] + requirements
    log("  pip install --no-index --only-binary=:all: --no-deps --target site-packages (%d pinned wheels)"
        % len(requirements))
    result = subprocess.run(command, capture_output=True, text=True, errors="replace",
                            env=_env_without_python_paths(), timeout=1800)
    if result.returncode != 0:
        raise RuntimeError(
            "pip install failed (exit %d)\nstdout:\n%s\nstderr:\n%s"
            % (result.returncode, _tail(result.stdout), _tail(result.stderr))
        )
    # ``pip install --target`` drops console-script wrappers into <target>/bin with a
    # shebang pointing at the staging path.  The worker never uses them; drop them.
    scripts_dir = site_packages / "bin"
    if scripts_dir.is_dir() and not scripts_dir.is_symlink():
        shutil.rmtree(str(scripts_dir), ignore_errors=True)


def install_srt(sdist_path: Path, site_packages: Path) -> None:
    """Install srt 3.5.3 (sdist-only on PyPI): srt.py + srt-3.5.3.dist-info."""
    name, version, filename, _size, _sha = common.SRT_SDIST
    with tarfile.open(str(sdist_path), "r:gz") as bundle:
        wanted = {}
        for member in bundle.getmembers():
            if not member.isfile() or member.name.count("/") != 1:
                continue
            base = member.name.rsplit("/", 1)[-1]
            if base in ("srt.py", "PKG-INFO", "LICENSE", "LICENCE", "COPYING"):
                wanted[base] = member
        for required in ("srt.py", "PKG-INFO"):
            if required not in wanted:
                raise RuntimeError("%s sdist is missing %s" % (filename, required))
        srt_py = bundle.extractfile(wanted["srt.py"]).read()
        metadata = bundle.extractfile(wanted["PKG-INFO"]).read()
        licence_name = next((n for n in ("LICENSE", "LICENCE", "COPYING") if n in wanted), None)
        licence = bundle.extractfile(wanted[licence_name]).read() if licence_name else None
    (site_packages / "srt.py").write_bytes(srt_py)
    info_dir = site_packages / ("srt-%s.dist-info" % version)
    info_dir.mkdir(parents=True, exist_ok=True)
    (info_dir / "METADATA").write_bytes(metadata)
    if licence is not None:
        (info_dir / "LICENSE").write_bytes(licence)
    else:
        log("  warning: %s has no LICENSE file" % filename)


def prune_windows_launchers(site_packages: Path) -> list:
    """Remove Windows-only launchers/modules vendored by other platforms' wheels.

    ``pip`` (installed by ensurepip / shipped in python-build-standalone) vendors
    distlib's ``t64.exe``/``w64.exe``/... console-script launchers.  They are
    useless on macOS and the release audit rejects them inside site-packages
    (see ``scripts/macos/audit.py``).  The mac wheels themselves ship only
    ``.so``/``.dylib``; sounddevice's bundled Windows PortAudio ``.dll`` files
    are tolerated by the audit and are deliberately left alone here.

    Returns the sorted site-packages-relative paths that were removed.
    """
    removed = []
    for dirpath, _dirnames, filenames in os.walk(str(site_packages), followlinks=False):
        for name in filenames:
            if name.lower().endswith(NON_MACOS_LAUNCHER_SUFFIXES):
                full = os.path.join(dirpath, name)
                os.unlink(full)
                removed.append(os.path.relpath(full, str(site_packages)).replace(os.sep, "/"))
    return sorted(removed)


# ---------------------------------------------------------------------------
# Verification probe (runs inside the bundled interpreter)
# ---------------------------------------------------------------------------

PROBE_CODE = r'''
import importlib.metadata as md
import platform
import sys

try:
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
except Exception:
    pass

import cffi, numpy, scipy, numba, llvmlite, sounddevice, soundfile, srt, webvtt, psutil, pycparser, typing_extensions
import gamesub
import gamesub.veyra_worker

expected = __EXPECTED__
bad = []
for dist, version in expected.items():
    try:
        got = md.version(dist)
    except md.PackageNotFoundError:
        bad.append("%s: metadata missing" % dist)
        continue
    if got != version:
        bad.append("%s: %s != %s" % (dist, got, version))
if bad:
    raise SystemExit("version mismatch: " + "; ".join(bad))
if sys.version.split()[0] != __PYTHON_VERSION__:
    raise SystemExit("wrong Python: " + sys.version.split()[0])
if platform.machine() != "arm64":
    raise SystemExit("wrong architecture: " + platform.machine())
print("Python", sys.version.split()[0], platform.machine())
print("gamesub:", gamesub.__file__)
print("numpy", numpy.__version__, "scipy", scipy.__version__, "numba", numba.__version__, "llvmlite", llvmlite.__version__)
print("sounddevice", sounddevice.__version__, "soundfile", soundfile.__version__, "libsndfile", soundfile.__libsndfile_version__)
print("psutil", psutil.__version__, "cffi", cffi.__version__, "srt", md.version("srt"))
'''


def verify(base: Path, *, quiet: bool = False) -> str:
    """Import every runtime component inside the bundled interpreter and check pins.

    Runs with ``-I -B`` from an empty temporary directory, i.e. without
    PYTHONPATH, user site-packages or the cwd leaking onto ``sys.path`` -- the
    same discovery conditions the Rust launcher's ``<python> -m gamesub`` has.
    """
    base = Path(base)
    python = base / common.RUNTIME_PYTHON
    if not python.exists():
        raise RuntimeError("missing runtime interpreter: %s" % python)
    code = (
        PROBE_CODE
        .replace("__EXPECTED__", repr(common.dependency_versions()))
        .replace("__PYTHON_VERSION__", repr(common.PYTHON_VERSION))
    )
    env = _env_without_python_paths()
    scratch = Path(os.path.abspath(os.environ.get("TMPDIR") or "/tmp")) if os.name != "nt" else None
    import tempfile
    lines_out = []
    with tempfile.TemporaryDirectory(prefix="veyrasub-verify-") as cwd:
        result = subprocess.run(
            [str(python), "-I", "-B", "-c", code], cwd=cwd, capture_output=True, text=True,
            encoding="utf-8", errors="replace", timeout=420, env=env,
        )
        if result.returncode != 0:
            raise RuntimeError(
                "runtime import probe failed (exit %d):\nstdout:\n%s\nstderr:\n%s"
                % (result.returncode, _tail(result.stdout), _tail(result.stderr))
            )
        lines_out = result.stdout.strip().splitlines()
        # The real worker entry point: python -m gamesub --help (no PYTHONPATH, foreign cwd).
        help_run = subprocess.run(
            [str(python), "-I", "-B", "-m", "gamesub", "--help"], cwd=cwd, capture_output=True, text=True,
            encoding="utf-8", errors="replace", timeout=180, env=env,
        )
        help_text = (help_run.stdout or "") + (help_run.stderr or "")
        if help_run.returncode != 0 or "veyra-worker" not in help_text:
            raise RuntimeError(
                "`python3 -m gamesub --help` failed in the bundled runtime (exit %d):\n%s"
                % (help_run.returncode, _tail(help_text))
            )
    output = "\n".join(lines_out)
    gamesub_line = next((line for line in lines_out if line.startswith("gamesub: ")), "")
    try:
        Path(gamesub_line[len("gamesub: "):].strip()).resolve().relative_to((base / "app").resolve())
    except (OSError, ValueError):
        raise RuntimeError("gamesub was not imported from the bundled <runtime>/app (%r)" % gamesub_line)
    if not quiet:
        log("  runtime probe OK: " + (lines_out[0] if lines_out else "Python"))
        for line in lines_out[1:]:
            log("    " + line)
        log("    `-m gamesub --help`: OK (veyra-worker subcommand listed)")
        log("    bundled interpreter only: no system Python packages or PATH changes are used")
    return output


# ---------------------------------------------------------------------------
# Stage & publish
# ---------------------------------------------------------------------------

def stage(*, dest=None, force: bool = False, cache_dir=None, python_archive=None, gamesub_src=None,
          verify_after: bool = True) -> bool:
    """Build the runtime in a sibling staging dir and publish it atomically."""
    cache = Path(os.path.abspath(os.path.expanduser(str(cache_dir)))) if cache_dir else DEFAULT_CACHE
    dest_path = resolve_dest(dest)
    if not check_dest(dest_path, force):
        log("Runtime already staged at %s (use --force to rebuild)." % dest_path)
        return False
    src_gamesub = resolve_gamesub_src(gamesub_src)

    dest_path.parent.mkdir(parents=True, exist_ok=True)
    staging = dest_path.parent / ("." + dest_path.name + ".staging")
    if staging.exists() or staging.is_symlink():
        _safe_remove_tree(staging)
    staging.mkdir(parents=True)

    try:
        log("[1/7] CPython %s (python-build-standalone %s, aarch64-apple-darwin)"
            % (common.PYTHON_FULL_VERSION, common.PBS_TAG))
        archive = obtain_python_archive(cache, python_archive)
        log("  extracting %s" % archive.name)
        extract_python(archive, staging)
        for required in (common.RUNTIME_PYTHON, common.RUNTIME_PYTHON_REAL, common.RUNTIME_SITE_PACKAGES):
            if not (staging / required).exists():
                raise RuntimeError("python archive did not provide %s; unexpected install_only layout" % required)
        python = staging / common.RUNTIME_PYTHON
        ensure_pip(python)
        remove_bytecode(staging)

        log("[2/7] Pinned macOS arm64 wheels (%d)" % len(WHEEL_PACKAGES))
        wheelhouse = cache / "wheels"
        for name in WHEEL_PACKAGES:
            version, filename, size, sha = common.WHEEL_PINS[name]
            url = resolve_pypi_file(name, version, filename, sha, size, cache)
            downloaded = download(url, wheelhouse / filename, sha, size)
            log("  %s==%s <- %s" % (name, version, downloaded.name))

        log("[3/7] srt %s from its pinned sdist (PyPI publishes no srt wheel)" % common.SRT_SDIST[1])
        sdist_name, sdist_version, sdist_filename, sdist_size, sdist_sha = common.SRT_SDIST
        sdist_url = resolve_pypi_file(sdist_name, sdist_version, sdist_filename, sdist_sha, sdist_size, cache)
        sdist_path = download(sdist_url, cache / "sdist" / sdist_filename, sdist_sha, sdist_size)

        log("[4/7] Installing wheels into %s" % common.RUNTIME_SITE_PACKAGES)
        site_packages = staging / common.RUNTIME_SITE_PACKAGES
        site_packages.mkdir(parents=True, exist_ok=True)
        install_wheels(python, wheelhouse, site_packages)
        install_srt(sdist_path, site_packages)
        pruned = prune_windows_launchers(site_packages)
        if pruned:
            log("  removed %d Windows-only file(s) vendored by pip's bundled distlib (unused on macOS): %s"
                % (len(pruned), ", ".join(pruned[:6]) + ("..." if len(pruned) > 6 else "")))
        (site_packages / common.PTH_NAME).write_text(common.PTH_TARGET + "\n", encoding="ascii")
        libs_link = staging / "libs"
        if not libs_link.exists() and not libs_link.is_symlink():
            os.symlink(common.LIBS_LINK_TARGET, str(libs_link), target_is_directory=True)
        remove_bytecode(staging)

        log("[5/7] Worker package: %s -> runtime/app/gamesub" % src_gamesub)
        target_app = staging / "app" / "gamesub"
        target_app.parent.mkdir(parents=True, exist_ok=True)
        shutil.copytree(
            str(src_gamesub), str(target_app), symlinks=True,
            ignore=shutil.ignore_patterns("__pycache__", "*.pyc", "*.pyo", ".DS_Store"),
        )
        remove_bytecode(staging)

        log("[6/7] Verifying the staged runtime")
        if verify_after:
            verify(staging)

        files, size = _tree_stats(staging)
        gamesub_digest, gamesub_entries = tree_digest(target_app)
        try:
            upstream_commit = common.UPSTREAM_COMMIT_FILE.read_text(encoding="ascii").strip()
        except OSError:
            upstream_commit = None
        try:
            gamesub_source = src_gamesub.resolve().relative_to(ROOT.resolve()).as_posix()
        except (ValueError, OSError):
            gamesub_source = str(src_gamesub)
        manifest = {
            "schema": 1,
            "platform": common.RUNTIME_PLATFORM,
            "minimum_macos": common.MIN_MACOS,
            "python": {
                "version": common.PYTHON_VERSION,
                "full_version": common.PYTHON_FULL_VERSION,
                "release_tag": common.PBS_TAG,
                "archive": common.PYTHON_ARCHIVE_NAME,
                "url": common.PYTHON_URL,
                "sha256": common.PYTHON_SHA256,
                "size": common.PYTHON_ARCHIVE_SIZE,
                "source": "python-build-standalone install_only (aarch64-apple-darwin)",
            },
            # all 12 distributions, in DEPENDENCIES order (incl. srt from sdist)
            "wheels": common.dependency_versions(),
            "wheel_files": {
                name: {"version": pin[0], "filename": pin[1], "size": pin[2], "sha256": pin[3]}
                for name, pin in common.WHEEL_PINS.items()
            },
            "sdist": {
                sdist_name: {"version": sdist_version, "filename": sdist_filename,
                             "size": sdist_size, "sha256": sdist_sha},
            },
            "site_packages": common.RUNTIME_SITE_PACKAGES,
            "pth": {"file": common.PTH_NAME, "target": common.PTH_TARGET},
            "compat_symlink": {"libs": common.LIBS_LINK_TARGET},
            "gamesub": {"source": gamesub_source, "entries": gamesub_entries, "tree_sha256": gamesub_digest},
            "upstream_commit": upstream_commit,
            "built_utc": _datetime.datetime.now(_datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
            "files": files,
            "bytes": size,
        }
        (staging / common.RUNTIME_MARKER).write_text(json.dumps(manifest, indent=2, ensure_ascii=False) + "\n",
                                                     encoding="utf-8")
        remove_bytecode(staging)

        log("[7/7] Publishing runtime")
        backup = dest_path.parent / ("." + dest_path.name + ".previous")
        if backup.exists() or backup.is_symlink():
            _safe_remove_tree(backup)
        had_old = dest_path.exists()
        if had_old:
            os.replace(str(dest_path), str(backup))
        try:
            os.replace(str(staging), str(dest_path))
        except OSError:
            if had_old and not dest_path.exists() and backup.exists():
                os.replace(str(backup), str(dest_path))
            raise
        if backup.exists():
            shutil.rmtree(str(backup), ignore_errors=True)
    except BaseException:
        shutil.rmtree(str(staging), ignore_errors=True)
        raise

    log("Runtime staged at %s (%d files, %.1f MB before the marker)" % (dest_path, files, size / 1e6))
    log("  python %s | %d dependencies | gamesub: %s" % (common.PYTHON_VERSION, len(common.DEPENDENCIES), gamesub_source))
    return True


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------

def print_pins() -> None:
    log("VeyraSub macOS arm64 runtime pins (python-build-standalone release %s)" % common.PBS_TAG)
    log("  interpreter : CPython %s  (install_only, aarch64-apple-darwin)" % common.PYTHON_FULL_VERSION)
    log("  archive     : %s" % common.PYTHON_ARCHIVE_NAME)
    log("  url         : %s" % common.PYTHON_URL)
    log("  sha256      : %s" % common.PYTHON_SHA256)
    log("  size        : %d bytes" % common.PYTHON_ARCHIVE_SIZE)
    log("  target      : Apple Silicon (arm64), macOS %s+" % common.MIN_MACOS)
    log("  layout      : runtime/bin/python3, runtime/lib/python3.12/site-packages, runtime/app/gamesub,")
    log("                runtime/libs -> %s, runtime/runtime-ready.json" % common.LIBS_LINK_TARGET)
    log("  worker src  : %s (authoritative; override with --gamesub-src)" % common.AUTHORITATIVE_GAMESUB)
    log("Dependencies: %d (Windows-only pyaudiowpatch is NOT installed on macOS)" % len(common.DEPENDENCIES))
    for name, version in common.DEPENDENCIES:
        if name in common.WHEEL_PINS:
            pin = common.WHEEL_PINS[name]
            log("  %-20s %-8s %s" % (name, version, pin[1]))
            log("  %-20s %-8s sha256 %s" % ("", "", pin[3]))
        else:
            pin = common.SRT_SDIST
            log("  %-20s %-8s %s (sdist -> srt.py + srt-%s.dist-info)" % (name, version, pin[2], version))
            log("  %-20s %-8s sha256 %s" % ("", "", pin[4]))


def check_host() -> None:
    if sys.platform != "darwin":
        raise RuntimeError(
            "setup_runtime_macos.py must run on macOS (current platform: %s). Downloads of the macOS"
            " runtime happen on the Mac / in macOS CI; on Windows only `--list` is meaningful." % sys.platform
        )
    machine = platform.machine()
    if machine != "arm64":
        raise RuntimeError(
            "this must run under a native arm64 Python (platform.machine()=%r). On Apple Silicon with an"
            " x86_64 Python (Rosetta) use e.g. `arch -arm64 /usr/bin/python3 scripts/setup_runtime_macos.py`,"
            " or install a native arm64 python3." % machine
        )
    version = platform.mac_ver()[0] or "0"
    try:
        numbers = tuple(int(part) for part in version.split(".")[:2])
    except ValueError:
        numbers = (0, 0)
    if numbers < (14, 4):
        log("WARNING: host macOS %s is older than the supported minimum %s; the app is not expected to run here."
            % (version, common.MIN_MACOS))


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(
        description="Stage the isolated macOS arm64 CPython 3.12 runtime for the VeyraSub worker.",
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    parser.add_argument("--list", action="store_true", help="print the pinned interpreter/wheel list and exit")
    parser.add_argument("--dest", default=None,
                        help="runtime output directory (default: runtime/ if free, else runtime-macos/)")
    parser.add_argument("--force", action="store_true", help="rebuild an existing macOS runtime from the cache")
    parser.add_argument("--cache-dir", default=None, help="download cache (default: .cache/macos-runtime)")
    parser.add_argument("--python-archive", default=None,
                        help="use this local python-build-standalone archive (must match the pinned sha256)")
    parser.add_argument("--gamesub-src", default=None,
                        help="worker package to copy (default: runtime/app/gamesub, the authoritative copy)")
    parser.add_argument("--skip-verify", action="store_true", help="skip the import/version probe")
    args = parser.parse_args(argv)

    if args.list:
        print_pins()
        return 0
    try:
        check_host()
        stage(dest=args.dest, force=args.force, cache_dir=args.cache_dir,
              python_archive=args.python_archive, gamesub_src=args.gamesub_src,
              verify_after=not args.skip_verify)
    except Exception as exc:
        print("ERROR: %s" % exc, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
