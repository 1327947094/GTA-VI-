"""Shared constants and helpers for the VeyraSub macOS runtime/packaging scripts.

Every macOS script imports this module (``setup_runtime_macos.py``,
``package_macos.py``, ``verify_macos_release.py`` and the helpers under
``scripts/macos/``) so that pins, bundle layout and Info.plist expectations
live in exactly one place.

Nothing in here touches the network or the filesystem on import.
"""

from __future__ import annotations

import hashlib
import json
import plistlib
import re
import struct
from pathlib import Path

# ``scripts/macos/common.py`` -> project root
ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = ROOT / "scripts"
TEMPLATE_PATH = SCRIPTS / "Info.plist.template"

# ---------------------------------------------------------------------------
# Bundle identity / layout
# ---------------------------------------------------------------------------

APP_NAME = "VeyraSub"
APP_BUNDLE = "VeyraSub.app"
BUNDLE_ID = "com.veyrasub.app"
BUNDLE_EXECUTABLE = "veyrasub"
CORE_EXECUTABLE = "veyrasub-core"
DSP_LIBRARY = "libveyra_dsp.dylib"
DSP_PATH = "Contents/Frameworks/" + DSP_LIBRARY
MIN_MACOS = "14.4"
TARGET_TRIPLE = "aarch64-apple-darwin"
ARCHIVE_NAME_TEMPLATE = "VeyraSub-{version}-macos-arm64.zip"
SUMS_NAME = "SHA256SUMS-macos-arm64.txt"

#: Relative to ``Contents/Resources/runtime``.
RUNTIME_PYTHON = "bin/python3"
RUNTIME_PYTHON_REAL = "bin/python3.12"
RUNTIME_SITE_PACKAGES = "lib/python3.12/site-packages"
RUNTIME_APPSUB = "app/gamesub"
RUNTIME_MARKER = "runtime-ready.json"
RUNTIME_PLATFORM = "macos-arm64"
#: ``site-packages`` reacts to this ``.pth`` file, so the unmodified Rust
#: launcher (``<python> -m gamesub ...`` without PYTHONPATH) finds the worker.
PTH_NAME = "_veyrasub_gamesub.pth"
PTH_TARGET = "../../../app"
#: Relative symlink created for worker compatibility -- see
#: ``police_discovery_process._dependency_roots`` which looks for ``runtime/libs``.
LIBS_LINK_TARGET = "lib/python3.12/site-packages"

# ---------------------------------------------------------------------------
# Runtime pins (verified 2026-12-25 against
# https://api.github.com/repos/astral-sh/python-build-standalone/releases/latest
# and https://pypi.org/pypi/<name>/<version>/json)
# ---------------------------------------------------------------------------

PBS_TAG = "20261215"
PYTHON_VERSION = "3.12.16"
PYTHON_FULL_VERSION = "3.12.16+20261215"
PYTHON_ARCHIVE_NAME = "cpython-3.12.16+20261215-aarch64-apple-darwin-install_only.tar.gz"
PYTHON_URL = (
    "https://github.com/astral-sh/python-build-standalone/releases/download/"
    + PBS_TAG + "/" + PYTHON_ARCHIVE_NAME.replace("+", "%2B")
)
PYTHON_SHA256 = "8f49cf65aeaf5f9e412ba809c8fd298bdd062e51995dcbe68fc566d70495ead4"
PYTHON_ARCHIVE_SIZE = 22885300
PYTHON_TOP_DIR = "python"

#: The worker's macOS dependency set: the Windows set minus ``pyaudiowpatch``
#: (WASAPI loopback is Windows-only).  Same versions as the Windows runtime
#: (scripts/setup_runtime.py WHEELS) so behaviour does not drift between OSes.
DEPENDENCIES = (
    ("numpy", "2.5.5"),
    ("scipy", "1.18.1"),
    ("sounddevice", "0.5.6"),
    ("soundfile", "0.14.0"),
    ("srt", "3.5.3"),
    ("webvtt-py", "0.8.0"),
    ("psutil", "7.2.2"),
    ("cffi", "2.1.1"),
    ("pycparser", "3.12"),
    ("typing-extensions", "4.16.0"),
    ("numba", "0.68.1"),
    ("llvmlite", "0.50.0"),
)

#: Exact macOS-wheel pins: distribution -> (version, filename, size, sha256).
#: numpy/scipy use the ``macosx_14_0_arm64`` wheels (target is macOS 14.4+);
#: sounddevice is the universal2 wheel that bundles libportaudio.dylib;
#: soundfile is the arm64 wheel that bundles libsndfile_arm64.dylib.  The
#: universal2 sounddevice wheel also carries PortAudio DLLs for Windows; the
#: packaging audit therefore does not blanket-forbid ``*.dll`` inside
#: site-packages (only ``*.pyd``/``*.exe``/Windows runtime root files).
WHEEL_PINS = {
    "numpy": ("2.5.5", "numpy-2.5.5-cp312-cp312-macosx_14_0_arm64.whl", 5513680,
              "a3856a97e48ed8371c680fb04120b99fbcc29f2076ebe6dc3deb34f77947c5ca"),
    "scipy": ("1.18.1", "scipy-1.18.1-cp312-cp312-macosx_14_0_arm64.whl", 20475078,
              "7bbf207c4453ce1ad2e00b17313852b33310b83090c2311bdaf97f93c0380d12"),
    "sounddevice": ("0.5.6", "sounddevice-0.5.6-py3-none-macosx_10_6_x86_64.macosx_10_6_universal2.whl", 1009647,
                    "e3aef00ad8b1d1740eb66d9a7671eab88a4d2b8fa4ab33498d742e63b65c309c"),
    "soundfile": ("0.14.0", "soundfile-0.14.0-py2.py3-none-macosx_11_0_arm64.whl", 1103726,
                  "d828d35a059626da52f1415b5faee610aeab393319cb3fc4a9aef47b619fc14c"),
    "webvtt-py": ("0.8.0", "webvtt_py-0.8.0-py3-none-any.whl", 61443,
                  "1780a77dd04cbcf69b323e58fd3148a2409c224376d3bafda01ef9cdfdd78524"),
    "psutil": ("7.2.2", "psutil-7.2.2-cp36-abi3-macosx_11_0_arm64.whl", 129859,
               "1a7b04c10f32cc88ab39cbf606e117fd74721c831c98a27dc04578deb0c16979"),
    "cffi": ("2.1.1", "cffi-2.1.1-cp312-cp312-macosx_11_0_arm64.whl", 184719,
             "f81b3b8f3d4e343550fa4baa0e479bba9f2d29ce9c2e9b51d1ce1718d7442fcf"),
    "pycparser": ("3.12", "pycparser-3.12-py3-none-any.whl", 62600,
                  "a076f3f489b39b43ed13563a1dafe42447445bec2e294154ec5c57fcdda4c85e"),
    "typing-extensions": ("4.16.0", "typing_extensions-4.16.0-py3-none-any.whl", 45571,
                          "481caa481374e813c1b176ada14e97f1f67a4539ce9cfeb3f350d78d6370c2e8"),
    "numba": ("0.68.1", "numba-0.68.1-cp312-cp312-macosx_12_0_arm64.whl", 2762483,
              "7de5e5d00e6c8967fc861be2a015eb8ad701ab3cf65d7f4a2c4d950990cf65d3"),
    "llvmlite": ("0.50.0", "llvmlite-0.50.0-cp312-cp312-macosx_12_0_arm64.whl", 40534277,
                 "55f50a6b7c0b8de88b05d6bc407d70a60486ce024013997dc97e202bd187c75b"),
}

#: ``srt`` 3.5.3 is published as an sdist only (no wheel for any platform).
#: Like the Windows script, the pure-Python ``srt.py`` plus its metadata and
#: licence are installed by hand; the sdist itself is SHA256-pinned.
SRT_SDIST = ("srt", "3.5.3", "srt-3.5.3.tar.gz", 28296,
             "4884315043a4f0740fd1f878ed6caa376ac06d70e135f306a6dc44632eed0cc0")

#: distribution name -> import name used by the runtime probe.
IMPORT_NAMES = {
    "numpy": "numpy",
    "scipy": "scipy",
    "sounddevice": "sounddevice",
    "soundfile": "soundfile",
    "srt": "srt",
    "webvtt-py": "webvtt",
    "psutil": "psutil",
    "cffi": "cffi",
    "pycparser": "pycparser",
    "typing-extensions": "typing_extensions",
    "numba": "numba",
    "llvmlite": "llvmlite",
}

VENDOR_GAMESUB = ROOT / "vendor" / "Veyra-LocalizationPlus" / "scripts" / "gamesub" / "python" / "gamesub"
AUTHORITATIVE_GAMESUB = ROOT / "runtime" / "app" / "gamesub"
UPSTREAM_COMMIT_FILE = ROOT / "vendor" / "Veyra-LocalizationPlus" / "UPSTREAM_COMMIT.txt"


def dependency_versions() -> dict:
    """All 12 pinned distributions as ``{name: version}`` (ordered)."""
    return {name: version for name, version in DEPENDENCIES}


# ---------------------------------------------------------------------------
# Small filesystem / hashing helpers
# ---------------------------------------------------------------------------

def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with Path(path).open("rb") as handle:
        for block in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def read_json(path: Path):
    try:
        return json.loads(Path(path).read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None


def marker_platform(runtime_dir: Path) -> str:
    marker = read_json(Path(runtime_dir) / RUNTIME_MARKER)
    if isinstance(marker, dict):
        return str(marker.get("platform") or "")
    return ""


def find_mac_runtime(root: Path = ROOT):
    """Return the prepared macOS runtime dir (``runtime`` or ``runtime-macos``)."""
    for name in ("runtime", "runtime-macos"):
        candidate = Path(root) / name
        if marker_platform(candidate) == RUNTIME_PLATFORM:
            return candidate
    return None


# ---------------------------------------------------------------------------
# Versions / paths
# ---------------------------------------------------------------------------

def valid_version(version: str) -> bool:
    return bool(re.fullmatch(r"\d+(?:\.\d+)*", version or ""))


def version_from_cargo(root: Path = ROOT) -> str:
    text = (Path(root) / "Cargo.toml").read_text(encoding="utf-8")
    match = re.search(r'(?m)^version\s*=\s*"([^"]+)"', text)
    if not match:
        raise RuntimeError("Cargo.toml has no package version")
    return match.group(1)


def resolve_version(explicit=None, root: Path = ROOT) -> str:
    version = explicit or version_from_cargo(root)
    if not valid_version(version):
        raise RuntimeError("invalid version string: %r (want digits and dots, e.g. 0.6.1)" % (version,))
    return version


def default_dist_dir(root: Path = ROOT) -> Path:
    """Same ``dist/`` as the Windows release script (ROOT.parent / "dist")."""
    return Path(root).resolve().parent / "dist"


# ---------------------------------------------------------------------------
# Info.plist
# ---------------------------------------------------------------------------

def render_info_plist(version: str, template_path: Path = TEMPLATE_PATH) -> str:
    """Fill ``scripts/Info.plist.template`` with *version*."""
    if not valid_version(version):
        raise ValueError("invalid version string: %r" % (version,))
    template = Path(template_path).read_text(encoding="utf-8")
    if "{{VERSION}}" not in template:
        raise RuntimeError("Info.plist template has no {{VERSION}} placeholder: %s" % template_path)
    rendered = template.replace("{{VERSION}}", version)
    if "{{" in rendered or "}}" in rendered:
        raise RuntimeError("unresolved placeholder left in Info.plist template")
    return rendered


def info_plist_bytes(version: str) -> bytes:
    return render_info_plist(version).encode("utf-8")


def check_info_plist(data: bytes, version: str, label: str = "Info.plist"):
    """Return a list of problems with the rendered Info.plist ([] when valid)."""
    try:
        info = plistlib.loads(data)
    except Exception as exc:  # plistlib raises several exception types
        return ["%s: not a valid XML property list: %s" % (label, exc)]
    if not isinstance(info, dict):
        return ["%s: top-level object is not a dictionary" % label]
    problems = []
    expected = {
        "CFBundleExecutable": BUNDLE_EXECUTABLE,
        "CFBundleIdentifier": BUNDLE_ID,
        "CFBundleName": APP_NAME,
        "CFBundleDisplayName": APP_NAME,
        "CFBundlePackageType": "APPL",
        "CFBundleShortVersionString": version,
        "CFBundleVersion": version,
        "LSMinimumSystemVersion": MIN_MACOS,
        "NSHighResolutionCapable": True,
        "NSPrincipalClass": "NSApplication",
        "LSApplicationCategoryType": "public.app-category.utilities",
    }
    for key, want in expected.items():
        got = info.get(key)
        if got != want:
            problems.append("%s: %s is %r, expected %r" % (label, key, got, want))
    for key in ("NSMicrophoneUsageDescription", "NSAudioCaptureUsageDescription"):
        got = info.get(key)
        if not isinstance(got, str) or not got.strip():
            problems.append("%s: %s must be a non-empty usage description" % (label, key))
    return problems


# ---------------------------------------------------------------------------
# Mach-O headers (so architecture can be audited off-macOS too)
# ---------------------------------------------------------------------------

_FAT_MAGIC = b"\xca\xfe\xba\xbe"
_FAT_MAGIC_64 = b"\xca\xfe\xba\xbf"
_THIN_LE = (b"\xcf\xfa\xed\xfe", b"\xce\xfa\xed\xfe")
_THIN_BE = (b"\xfe\xed\xfa\xcf", b"\xfe\xed\xfa\xce")


def _cpu_name(cputype: int) -> str:
    base = cputype & 0x00FFFFFF
    if base == 12:  # CPU_TYPE_ARM
        if cputype & 0x02000000:  # CPU_ARCH_ABI64_32
            return "arm64_32"
        if cputype & 0x01000000:  # CPU_ARCH_ABI64
            return "arm64"
        return "arm"
    if base == 7:  # CPU_TYPE_X86
        return "x86_64" if cputype & 0x01000000 else "i386"
    return "cpu_%#x" % cputype


def macho_architectures(head: bytes):
    """Return the set of CPU architectures in *head* or None if not Mach-O.

    *head* only needs to contain the header (a few KiB is plenty).
    """
    if len(head) < 8:
        return None
    magic = head[:4]
    if magic in (_FAT_MAGIC, _FAT_MAGIC_64):
        nfat = struct.unpack(">I", head[4:8])[0]
        if nfat <= 0 or nfat > 64:
            return set()
        entry_size = 20 if magic == _FAT_MAGIC else 32
        archs = set()
        for index in range(nfat):
            start = 8 + index * entry_size
            if start + 4 > len(head):
                break
            archs.add(_cpu_name(struct.unpack(">I", head[start:start + 4])[0]))
        return archs
    if magic in _THIN_LE:
        endian = "<"
    elif magic in _THIN_BE:
        endian = ">"
    else:
        return None
    return {_cpu_name(struct.unpack(endian + "I", head[4:8])[0])}


#: Binaries inside the bundle that must be arm64 Mach-O.
REQUIRED_ARM64_MACHO = (
    DSP_PATH,
    "Contents/MacOS/veyrasub",
    "Contents/MacOS/veyrasub-core",
    "Contents/Resources/runtime/bin/python3.12",
)
