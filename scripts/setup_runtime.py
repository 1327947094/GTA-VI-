"""Stage the isolated CPython 3.12 runtime used by the GameSub sidecar.

The runtime is deliberately self-contained under ``runtime/``: CPython's
embeddable distribution, the official Python 3.12.10 Tcl/Tk component
(tkinter, for the launcher GUI), pinned Windows wheels from PyPI, and an
unmodified copy of the vendored ``gamesub`` package.  End users do not need
Python installed on their system: VeyraSub ships and runs the bundled runtime
(``runtime/python.exe``) itself.  No system Python packages or PATH entries
are read or changed.

Layout after a successful run::

    runtime/python.exe             CPython 3.12.10 embeddable (SHA256 pinned)
    runtime/python312._pth         adds libs/, app/, Lib/ and DLLs/ to sys.path
    runtime/libs/                  wheels, srt.py (from the sdist) and dist-info
    runtime/Lib/tkinter/           tkinter package (from the official tcltk.msi)
    runtime/DLLs/                  _tkinter.pyd, tcl86t.dll, tk86t.dll, zlib1.dll
    runtime/tcl/tcl8.6/ tk8.6/     Tcl/Tk 8.6.15 script libraries
    runtime/app/gamesub/           verbatim copy of vendor/.../gamesub
    runtime/runtime-ready.json     marker: pins, build time, file count, bytes

How to rebuild
--------------
    python scripts\\setup_runtime.py --force

The Python embeddable zip has no Tk.  ``tcltk.msi`` from the same official
3.12.10 release directory supplies Tcl/Tk 8.6.15 and tkinter.  It is unpacked
without ``msiexec`` (which can be unavailable in restricted sessions): the
CAB is read from the MSI's ``_Streams`` table through ``msi.dll`` and
expanded with Windows' built-in ``expand.exe``.  The MSI's SHA256 is pinned.

Downloads are cached under ``.cache/runtime`` (Python zip, tcltk.msi, wheels,
sdist and PyPI metadata documents) and are never deleted by ``--force``.  Transfers use
256 KiB reads with a 45 s socket timeout and several retries with backoff.  A
failed transfer leaves ``<name>.part`` behind; the next attempt resumes it
with an HTTP Range request and only appends when the server answers 206 with
a matching Content-Range.  Every download is checked against its pinned
SHA256 before it is accepted (a bad ``.part`` is discarded and fetched again).

The runtime is built in ``.cache/runtime/staging`` and only becomes the active
``runtime/`` after extraction, bytecode cleanup and the import probe in
``verify()`` have all succeeded.  A failed rebuild therefore leaves the
previous runtime in place.  ``--skip-verify`` skips only the import probe.
"""

from __future__ import annotations

import argparse
import ctypes
from ctypes import wintypes
import datetime as _datetime
import hashlib
import http.client
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import time
import urllib.error
import urllib.request
import zipfile

ROOT = Path(__file__).resolve().parent.parent
RUNTIME = ROOT / "runtime"
CACHE = ROOT / ".cache" / "runtime"
STAGING = CACHE / "staging"
BACKUP = CACHE / "runtime.previous"
VENDOR_GAMESUB = ROOT / "vendor" / "Veyra-LocalizationPlus" / "scripts" / "gamesub" / "python" / "gamesub"
UPSTREAM_COMMIT_FILE = ROOT / "vendor" / "Veyra-LocalizationPlus" / "UPSTREAM_COMMIT.txt"

# Exact pins from upstream scripts/gamesub/stage_runtime.py (commit e30a697d).
PYTHON_URL = "https://www.python.org/ftp/python/3.12.10/python-3.12.10-embed-amd64.zip"
PYTHON_SHA256 = "4acbed6dd1c744b0376e3b1cf57ce906f9dc9e95e68824584c8099a63025a3c3"
WHEELS = {
    "cffi": "2.1.1",
    "numpy": "2.5.5",
    "psutil": "7.2.2",
    "pycparser": "3.12",
    "scipy": "1.18.1",
    "sounddevice": "0.5.6",
    "soundfile": "0.14.0",
    "srt": "3.5.3",
    "typing-extensions": "4.16.0",
    "webvtt-py": "0.8.0",
    "pyaudiowpatch": "0.2.12.9",
    "numba": "0.68.1",
    "llvmlite": "0.50.0",
}
USER_AGENT = "VeyraSub-runtime-setup/1.0"

# Network behaviour.  A stalled read keeps the bytes already on disk so the
# following attempt can continue instead of starting over.
READ_BYTES = 256 * 1024
DOWNLOAD_TIMEOUT = 45.0
DOWNLOAD_ATTEMPTS = 10
METADATA_TIMEOUT = 30.0
METADATA_ATTEMPTS = 6

# VeyraSub keeps libs/ and app/ INSIDE runtime/, so the ._pth must say
# "libs" and "app" (relative to the ._pth file).  Upstream's GameSub layout
# uses siblings of runtime/ and therefore writes "../libs"; do not copy that
# here.  All entries are relative to runtime/python312._pth itself.  "Lib" and
# "DLLs" expose the tkinter package and the _tkinter extension module (with
# its tcl86t/tk86t DLLs) that come from the official tcltk.msi.
PTH_LINES = ("python312.zip", ".", "libs", "app", "Lib", "DLLs", "import site")
PTH_CONTENT = "\n".join(PTH_LINES) + "\n"

# python.org's embeddable zip has no Tk.  The official Windows Python 3.12.10
# installer splits Tcl/Tk + tkinter into this separate MSI.  It is pinned by
# SHA256 and size; the tcltk.msi downloaded here is the one signed by the
# Python Software Foundation.  Only runtime files are copied (no demos,
# tests, tix, 7-Zip-like dev files or idlelib/turtledemo).
TK_MSI_URL = "https://www.python.org/ftp/python/3.12.10/amd64/tcltk.msi"
TK_MSI_NAME = "tcltk-3.12.10-amd64.msi"
TK_MSI_SHA256 = "55c96ffad69b1c834aa52e11b9ce41637a178ba6ad6607e83956044834276e2a"
TK_MSI_SIZE = 3584000
TK_VERSION = "8.6.15"
TK_DLLS = ("_tkinter.pyd", "tcl86t.dll", "tk86t.dll", "zlib1.dll")


def log(message: str) -> None:
    print(message, flush=True)


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def _retry_delay(attempt: int) -> float:
    """Back off quickly at first, then settle at 15 s between attempts."""
    return float(min(2 ** min(attempt, 4), 15))


def download(
    url: str,
    dest: Path,
    expected: str | None = None,
    *,
    expected_size: int | None = None,
    attempts: int = DOWNLOAD_ATTEMPTS,
    timeout: float = DOWNLOAD_TIMEOUT,
) -> Path:
    """Fetch *url* into *dest*, checking its SHA256 before it becomes visible.

    *expected* is the pinned SHA256; *expected_size*, when known from PyPI, is
    also enforced.  The function resumes from ``dest + '.part'`` using HTTP
    Range requests; if a server ignores Range the file is restarted from zero.
    Invalid bytes are never renamed to *dest*.
    """
    if dest.is_file():
        if expected is None or sha256_file(dest) == expected:
            return dest
        log(f"  cached {dest.name} failed SHA256; downloading it again")
        dest.unlink()
    dest.parent.mkdir(parents=True, exist_ok=True)
    part = dest.with_name(dest.name + ".part")
    if part.is_file() and expected_size is not None and part.stat().st_size > expected_size:
        part.unlink()
    last: Exception | None = None
    for attempt in range(attempts):
        try:
            if part.is_file() and expected_size is not None and part.stat().st_size == expected_size:
                if expected is None or sha256_file(part) == expected:
                    part.replace(dest)
                    return dest
                part.unlink()
            offset = part.stat().st_size if part.is_file() else 0
            headers = {"User-Agent": USER_AGENT, "Accept-Encoding": "identity"}
            if offset:
                headers["Range"] = f"bytes={offset}-"
            request = urllib.request.Request(url, headers=headers)
            with urllib.request.urlopen(request, timeout=timeout) as response:
                mode = "wb"
                if offset and getattr(response, "status", None) == 206:
                    content_range = response.headers.get("Content-Range", "")
                    if not content_range.startswith(f"bytes {offset}-"):
                        raise ValueError(f"unexpected Content-Range {content_range!r} for {dest.name}")
                    mode = "ab"
                    log(f"  resuming {dest.name} at {offset / 1e6:.1f} MB")
                elif offset:
                    log(f"  server ignored Range for {dest.name}; restarting from zero")
                with part.open(mode) as out:
                    received = 0
                    while True:
                        block = response.read(READ_BYTES)
                        if not block:
                            break
                        received += len(block)
                        out.write(block)
                        out.flush()
                declared = response.headers.get("Content-Length")
                # urllib can report EOF without an exception when a server
                # drops the connection early.  A short body is a failed
                # attempt, not a complete download: keep the .part and let
                # the next attempt resume it with Range.
                if declared is not None and declared.isdigit() and received != int(declared):
                    raise OSError(
                        f"connection closed after {received} of {declared} bytes for {dest.name}"
                    )
            total = part.stat().st_size
            actual = sha256_file(part)
            if expected is not None and actual != expected:
                part.unlink(missing_ok=True)
                raise ValueError(f"SHA256 mismatch for {dest.name}: got {actual}, want {expected}")
            if expected_size is not None and total != expected_size:
                part.unlink(missing_ok=True)
                raise ValueError(f"size mismatch for {dest.name}: got {total}, want {expected_size}")
            part.replace(dest)
            log(f"  saved {dest.name} ({total / 1e6:.1f} MB, sha256 {actual[:16]}...)")
            return dest
        except urllib.error.HTTPError as exc:
            last = exc
            if exc.code == 416:  # the .part no longer matches the remote object
                part.unlink(missing_ok=True)
            kept = part.stat().st_size if part.is_file() else 0
            log(f"  HTTP {exc.code} while downloading {dest.name} ({kept} bytes kept)")
        except (OSError, ValueError, http.client.HTTPException) as exc:
            last = exc
            kept = part.stat().st_size if part.is_file() else 0
            log(f"  {type(exc).__name__} while downloading {dest.name}: {exc} ({kept} bytes kept)")
        if attempt + 1 < attempts:
            delay = _retry_delay(attempt)
            log(f"  retry {attempt + 2}/{attempts} in {delay:.0f}s")
            time.sleep(delay)
    raise RuntimeError(f"Could not download {url} after {attempts} attempts; last error: {last}")


def fetch_json(url: str, cache_name: str, *, attempts: int = METADATA_ATTEMPTS, timeout: float = METADATA_TIMEOUT) -> dict:
    """Read a PyPI JSON document, with retries and a local cache copy.

    PyPI metadata requests timed out during earlier installs too, so they get
    the same retry treatment as file downloads.  The cache makes an already
    solved install reproducible without the metadata endpoint.
    """
    cache = CACHE / "metadata" / cache_name
    if cache.is_file():
        try:
            document = json.loads(cache.read_text(encoding="utf-8"))
            if isinstance(document, dict) and "urls" in document:
                return document
        except (OSError, ValueError):
            pass
    last: Exception | None = None
    for attempt in range(attempts):
        try:
            request = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
            with urllib.request.urlopen(request, timeout=timeout) as response:
                document = json.loads(response.read().decode("utf-8"))
            if not isinstance(document, dict) or "urls" not in document:
                raise ValueError("unexpected PyPI metadata document")
            cache.parent.mkdir(parents=True, exist_ok=True)
            tmp = cache.with_name(cache.name + ".tmp")
            tmp.write_text(json.dumps(document), encoding="utf-8")
            tmp.replace(cache)
            return document
        except (OSError, ValueError, http.client.HTTPException) as exc:
            last = exc
            log(f"  {type(exc).__name__} while reading metadata for {cache_name}: {exc}")
            if attempt + 1 < attempts:
                delay = _retry_delay(attempt)
                log(f"  retry metadata in {delay:.0f}s")
                time.sleep(delay)
    raise RuntimeError(f"Could not read PyPI metadata {url} after {attempts} attempts: {last}")


def wheel_rank(filename: str) -> tuple[int, int, str] | None:
    """Rank a compatible wheel; None means "not for this runtime".

    A bundled Windows wheel always wins over a pure-Python ``-any`` wheel.
    This matters for sounddevice and soundfile: both publish a ``-any`` wheel
    without their PortAudio/libsndfile DLLs, and a ``win_amd64`` wheel that
    contains them.  Prefer the cp312 build, then abi3, then py3-none-win_amd64,
    and use ``-any`` only when no Windows wheel exists.
    """
    name = filename.lower()
    if not name.endswith(".whl"):
        return None
    if "win_amd64" in name:
        if "cp312-cp312-win_amd64" in name:
            return (0, 0, name)
        if "abi3-win_amd64" in name:  # e.g. psutil's CPython 3.7+ stable ABI wheel
            return (0, 1, name)
        if "py3-none-win_amd64" in name or "py2.py3-none-win_amd64" in name:
            return (0, 2, name)
        return None
    if "py3-none-any" in name or "py2.py3-none-any" in name:
        return (1, 9, name)
    return None


def fetch_wheel(package: str, version: str) -> Path:
    meta = fetch_json(f"https://pypi.org/pypi/{package}/{version}/json", f"{package}-{version}.json")
    candidates = []
    for item in meta["urls"]:
        rank = wheel_rank(item["filename"])
        if rank is not None:
            candidates.append((rank, item))
    if not candidates:
        raise RuntimeError(f"No Windows cp312 wheel published for {package}=={version}")
    candidates.sort(key=lambda pair: pair[0])
    item = candidates[0][1]
    return download(
        item["url"],
        CACHE / "wheels" / item["filename"],
        item["digests"]["sha256"],
        expected_size=item.get("size"),
    )


def _read_sdist_member(bundle: tarfile.TarFile, name: str) -> bytes:
    info = bundle.getmember(name)
    if not info.isfile():
        raise RuntimeError(f"sdist member {name} is not a regular file")
    extracted = bundle.extractfile(info)
    if extracted is None:
        raise RuntimeError(f"Could not read {name} from the sdist")
    return extracted.read()


def fetch_sdist_file(package: str, version: str, members: tuple[str, ...], destination: Path) -> None:
    """Install a pure-Python package that PyPI only publishes as an sdist.

    Upstream pins srt==3.5.3, whose release has no wheel.  Its top-level
    srt.py is pure Python; copying it into libs/ is equivalent to a wheel
    install for the worker's runtime needs (srt_tools and the test suite are
    not needed).  The sdist also carries LICENSE and PKG-INFO, which are
    installed as a real-style ``srt-3.5.3.dist-info`` so the licence survives
    and ``importlib.metadata`` can report the pinned version.
    """
    meta = fetch_json(f"https://pypi.org/pypi/{package}/{version}/json", f"{package}-{version}.json")
    candidates = [item for item in meta["urls"] if item["filename"].endswith(".tar.gz")]
    if not candidates:
        raise RuntimeError(f"No sdist published for {package}=={version}")
    item = candidates[0]
    archive = download(item["url"], CACHE / "sdists" / item["filename"], item["digests"]["sha256"], expected_size=item.get("size"))
    with tarfile.open(archive, "r:gz") as bundle:
        names = bundle.getnames()
        for member in members:
            match = next((name for name in names if name == member or name.endswith("/" + member)), None)
            if match is None:
                raise RuntimeError(f"{package} sdist is missing {member}")
            target = destination / member
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(_read_sdist_member(bundle, match))

        def top_level(name: str) -> str:
            return name.rsplit("/", 1)[-1]

        info_dir = destination / f"{package.replace('-', '_')}-{version}.dist-info"
        info_dir.mkdir(parents=True, exist_ok=True)
        metadata_name = next((n for n in names if n.count("/") == 1 and top_level(n) == "PKG-INFO"), None)
        licence_name = next(
            (n for n in names if n.count("/") <= 2 and top_level(n).upper() in {"LICENSE", "LICENCE", "COPYING"}),
            None,
        )
        if metadata_name is not None:
            (info_dir / "METADATA").write_bytes(_read_sdist_member(bundle, metadata_name))
        if licence_name is not None:
            (info_dir / "LICENSE").write_bytes(_read_sdist_member(bundle, licence_name))
        else:
            log(f"  warning: {package} sdist has no LICENSE file")


# ---------------------------------------------------------------------------
# Tcl/Tk + tkinter from the official Python 3.12.10 tcltk.msi
# ---------------------------------------------------------------------------

_MSI_ERROR_MORE_DATA = 234
_MSI_ERROR_NO_MORE_ITEMS = 259


class _MsiDatabase:
    """Minimal read-only msi.dll wrapper: query tables and copy binary streams.

    ``msiexec /a`` needs the Windows Installer service, which can be blocked
    in restricted sessions (it returned error 1601 there).  msi.dll's own
    database functions still work and do not change the system: they only
    read the MSI file and stream its embedded cabinet.
    """

    def __init__(self, path: Path) -> None:
        dll = ctypes.WinDLL("msi")
        self._dll = dll
        handle = wintypes.UINT
        dll.MsiOpenDatabaseW.argtypes = [wintypes.LPCWSTR, wintypes.LPCWSTR, ctypes.POINTER(handle)]
        dll.MsiOpenDatabaseW.restype = wintypes.UINT
        dll.MsiDatabaseOpenViewW.argtypes = [handle, wintypes.LPCWSTR, ctypes.POINTER(handle)]
        dll.MsiDatabaseOpenViewW.restype = wintypes.UINT
        dll.MsiViewExecute.argtypes = [handle, handle]
        dll.MsiViewExecute.restype = wintypes.UINT
        dll.MsiViewFetch.argtypes = [handle, ctypes.POINTER(handle)]
        dll.MsiViewFetch.restype = wintypes.UINT
        dll.MsiRecordGetFieldCount.argtypes = [handle]
        dll.MsiRecordGetFieldCount.restype = wintypes.UINT
        dll.MsiRecordGetStringW.argtypes = [handle, wintypes.UINT, wintypes.LPWSTR, ctypes.POINTER(wintypes.DWORD)]
        dll.MsiRecordGetStringW.restype = wintypes.UINT
        dll.MsiRecordReadStream.argtypes = [handle, wintypes.UINT, ctypes.c_void_p, ctypes.POINTER(wintypes.DWORD)]
        dll.MsiRecordReadStream.restype = wintypes.UINT
        dll.MsiCloseHandle.argtypes = [handle]
        dll.MsiCloseHandle.restype = wintypes.UINT
        self._db = handle()
        rc = dll.MsiOpenDatabaseW(str(path), None, ctypes.byref(self._db))
        if rc:
            raise RuntimeError(f"MsiOpenDatabaseW failed for {path.name}: error {rc}")

    def __enter__(self) -> "_MsiDatabase":
        return self

    def __exit__(self, *_exc_info) -> None:
        self.close()

    def close(self) -> None:
        if self._db.value:
            self._dll.MsiCloseHandle(self._db)
            self._db = wintypes.UINT()

    def _record_string(self, record, field: int) -> str:
        size = wintypes.DWORD(256)
        while True:
            buf = ctypes.create_unicode_buffer(size.value)
            rc = self._dll.MsiRecordGetStringW(record, field, buf, ctypes.byref(size))
            if rc == _MSI_ERROR_MORE_DATA:
                continue  # *size now holds the required length (including NUL)
            if rc:
                raise RuntimeError(f"MsiRecordGetStringW failed: error {rc}")
            return buf.value

    def query(self, sql: str) -> list[list[str]]:
        """Run a SELECT and return every row as a list of strings."""
        dll = self._dll
        view = wintypes.UINT()
        rc = dll.MsiDatabaseOpenViewW(self._db, sql, ctypes.byref(view))
        if rc:
            raise RuntimeError(f"MsiDatabaseOpenViewW failed: error {rc}")
        try:
            rc = dll.MsiViewExecute(view, 0)
            if rc:
                raise RuntimeError(f"MsiViewExecute failed: error {rc}")
            rows: list[list[str]] = []
            while True:
                record = wintypes.UINT()
                rc = dll.MsiViewFetch(view, ctypes.byref(record))
                if rc == _MSI_ERROR_NO_MORE_ITEMS:
                    break
                if rc:
                    raise RuntimeError(f"MsiViewFetch failed: error {rc}")
                try:
                    count = dll.MsiRecordGetFieldCount(record)
                    rows.append([self._record_string(record, i) for i in range(1, count + 1)])
                finally:
                    dll.MsiCloseHandle(record)
            return rows
        finally:
            dll.MsiCloseHandle(view)

    def stream(self, name: str, destination: Path) -> int:
        """Copy the binary ``_Streams`` row called *name* to *destination*."""
        dll = self._dll
        view = wintypes.UINT()
        sql = "SELECT Data FROM _Streams WHERE Name = '" + name.replace("'", "''") + "'"
        rc = dll.MsiDatabaseOpenViewW(self._db, sql, ctypes.byref(view))
        if rc:
            raise RuntimeError(f"MsiDatabaseOpenViewW failed for stream {name}: error {rc}")
        try:
            rc = dll.MsiViewExecute(view, 0)
            if rc:
                raise RuntimeError(f"MsiViewExecute failed for stream {name}: error {rc}")
            record = wintypes.UINT()
            rc = dll.MsiViewFetch(view, ctypes.byref(record))
            if rc:
                raise RuntimeError(f"MSI stream {name} not found (error {rc})")
            try:
                buf = ctypes.create_string_buffer(1024 * 1024)
                total = 0
                with destination.open("wb") as out:
                    while True:
                        size = wintypes.DWORD(len(buf))
                        rc = dll.MsiRecordReadStream(record, 1, buf, ctypes.byref(size))
                        if rc:
                            raise RuntimeError(f"MsiRecordReadStream failed for {name}: error {rc}")
                        if size.value == 0:
                            break
                        out.write(buf.raw[: size.value])
                        total += size.value
                return total
            finally:
                dll.MsiCloseHandle(record)
        finally:
            dll.MsiCloseHandle(view)


def _tk_wanted(relative: str) -> bool:
    """Pick the runtime pieces of Tcl/Tk; leave out demos, dev files and pycs."""
    if relative.startswith("DLLs/"):
        return relative.rsplit("/", 1)[1] in TK_DLLS
    if relative.startswith("Lib/tkinter/"):
        return "/__pycache__/" not in relative and not relative.endswith(".pyc")
    if relative.startswith("tcl/tcl8.6/") or relative.startswith("tcl/tcl8/"):
        return True
    if relative.startswith("tcl/tk8.6/"):
        return not relative.startswith("tcl/tk8.6/demos/")
    if relative.startswith("tcl/dde1.4/") or relative.startswith("tcl/reg1.3/"):
        return True
    return False


def _tk_install_rows(msi_path: Path) -> list[tuple[str, str, int]]:
    """Return (File-table key, runtime-relative path, size) for the Tk payload.

    The MSI File/Component/Directory tables give the real install path.  The
    File key is the name of that file inside the embedded CAB (for example
    ``tcl_tcl8.6_init.tcl``), while FileName's long part is ``init.tcl``.
    """
    with _MsiDatabase(msi_path) as db:
        directories = {
            row[0]: (row[1], row[2])
            for row in db.query("SELECT Directory, Directory_Parent, DefaultDir FROM Directory")
        }
        components = {row[0]: row[1] for row in db.query("SELECT Component, Directory_ FROM Component")}
        files = db.query("SELECT File, FileName, Component_, FileSize FROM File")

    resolved: dict[str, str] = {}

    def resolve(key: str) -> str:
        if key in resolved:
            return resolved[key]
        if key == "TARGETDIR":
            resolved[key] = ""
            return ""
        parent, default_dir = directories[key]
        name = default_dir.split(":", 1)[0].split("|")[-1]
        base = resolve(parent)
        path = base if name in (".", "") else (base + "/" + name if base else name)
        resolved[key] = path
        return path

    rows: list[tuple[str, str, int]] = []
    for key, filename, component, size in files:
        long_name = filename.split("|")[-1]
        relative = resolve(components[component]) + "/" + long_name
        if _tk_wanted(relative):
            rows.append((key, relative, int(size)))
    return rows


def install_tk(msi_path: Path, destination: Path) -> tuple[int, int]:
    """Unpack the tkinter/Tcl/Tk payload from tcltk.msi into *destination*.

    Reads the embedded ``cab1.cab`` stream with msi.dll, expands it with
    Windows' built-in expand.exe, maps its files through the MSI tables and
    copies the selected pieces to their install paths below runtime/.
    Tcl's ``license.terms`` is not in the MSI; the official 8.6.15 text from
    ``licenses/TCL-LICENSE.txt`` is added next to the Tcl library.  Tk's
    license.terms is one of the MSI files and is kept there untouched.
    Returns (files, bytes) added under *destination*.
    """
    rows = _tk_install_rows(msi_path)
    present = {relative for _, relative, _ in rows}
    for required in (
        "DLLs/_tkinter.pyd",
        "DLLs/tcl86t.dll",
        "DLLs/tk86t.dll",
        "Lib/tkinter/__init__.py",
        "Lib/tkinter/ttk.py",
        "tcl/tcl8.6/init.tcl",
        "tcl/tk8.6/tk.tcl",
    ):
        if required not in present:
            raise RuntimeError(f"tcltk.msi payload is missing {required}")
    if len(rows) < 900:
        raise RuntimeError(f"unexpectedly few Tk files selected from {msi_path.name}: {len(rows)}")

    scratch = CACHE / "tk-unpack"
    if scratch.exists():
        shutil.rmtree(scratch)
    scratch.mkdir(parents=True)
    try:
        cab = scratch / "cab1.cab"
        with _MsiDatabase(msi_path) as db:
            cab_size = db.stream("cab1.cab", cab)
        log(f"  embedded cab1.cab: {cab_size} bytes")
        expand = Path(os.environ.get("SystemRoot", r"C:\Windows")) / "System32" / "expand.exe"
        if not expand.is_file():
            raise RuntimeError(f"Windows expand.exe not found: {expand}")
        result = subprocess.run(
            [str(expand), "-F:*", str(cab), str(scratch)],
            capture_output=True,
            text=True,
            errors="replace",
        )
        if result.returncode:
            raise RuntimeError(
                f"expand.exe failed ({result.returncode}) unpacking {cab.name}: "
                f"{(result.stderr or result.stdout).strip()[-500:]}"
            )
        unpacked = {p.name for p in scratch.iterdir() if p.is_file()}
        missing = [key for key, _, _ in rows if key not in unpacked]
        if missing:
            raise RuntimeError(f"tcltk.msi CAB is missing {len(missing)} expected files, e.g. {missing[:3]}")
        total = 0
        for key, relative, size in rows:
            target = destination / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(scratch / key, target)
            total += size
    finally:
        shutil.rmtree(scratch, ignore_errors=True)

    tcl_license = ROOT / "licenses" / "TCL-LICENSE.txt"
    if not tcl_license.is_file():
        raise RuntimeError(f"Missing Tcl license text: {tcl_license}")
    target = destination / "tcl" / "tcl8.6" / "license.terms"
    target.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(tcl_license, target)
    total += tcl_license.stat().st_size
    return len(rows) + 1, total


def extract_zip(archive: Path, destination: Path) -> None:
    destination.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(archive) as bundle:
        bundle.extractall(destination)


def remove_bytecode(root: Path) -> None:
    """Drop __pycache__ trees and loose .pyc/.pyo files (saves runtime size)."""
    for folder in sorted(root.rglob("__pycache__"), key=lambda p: len(p.parts), reverse=True):
        if folder.is_dir():
            shutil.rmtree(folder, ignore_errors=True)
    for pattern in ("*.pyc", "*.pyo"):
        for file in root.rglob(pattern):
            if file.is_file():
                file.unlink()


def _recover_interrupted_publish() -> None:
    """Restore the previous runtime if a rebuild died between its two renames."""
    if RUNTIME.exists() or not BACKUP.exists():
        return
    if (BACKUP / "python.exe").is_file():
        log("Recovering the previous runtime from an interrupted rebuild")
        os.replace(BACKUP, RUNTIME)
    else:
        shutil.rmtree(BACKUP, ignore_errors=True)


def _publish(staging: Path) -> None:
    """Swap *staging* into ``runtime/``, keeping the old tree until the swap works."""
    if BACKUP.exists():
        shutil.rmtree(BACKUP)
    if RUNTIME.exists():
        os.replace(RUNTIME, BACKUP)
    try:
        os.replace(staging, RUNTIME)
    except OSError:
        if not RUNTIME.exists() and BACKUP.exists():
            os.replace(BACKUP, RUNTIME)
        raise
    if BACKUP.exists():
        shutil.rmtree(BACKUP, ignore_errors=True)


def _runtime_stats(root: Path) -> tuple[int, int]:
    files = [p for p in root.rglob("*") if p.is_file() and p.name != "runtime-ready.json"]
    return len(files), sum(p.stat().st_size for p in files)


def stage(*, force: bool = False, verify_after: bool = True) -> bool:
    """Build the runtime in staging and publish it atomically.

    Returns True when a new runtime was built, False when the existing marker
    was accepted without --force.  Any failure before the publish step leaves
    the current runtime untouched.
    """
    _recover_interrupted_publish()
    marker = RUNTIME / "runtime-ready.json"
    if marker.is_file() and not force:
        log(f"Runtime already staged at {RUNTIME} (use --force to rebuild).")
        return False
    if not VENDOR_GAMESUB.is_dir():
        raise RuntimeError(f"Vendored GameSub package missing: {VENDOR_GAMESUB}")
    upstream_commit = UPSTREAM_COMMIT_FILE.read_text(encoding="ascii").strip()

    log("[1/6] CPython 3.12.10 embeddable distribution")
    python_zip = download(PYTHON_URL, CACHE / "python-3.12.10-embed-amd64.zip", PYTHON_SHA256)

    if STAGING.exists():
        shutil.rmtree(STAGING)
    STAGING.mkdir(parents=True)
    extract_zip(python_zip, STAGING)
    (STAGING / "python312._pth").write_text(PTH_CONTENT, encoding="ascii")
    libs = STAGING / "libs"
    libs.mkdir(parents=True, exist_ok=True)

    log("[2/6] Tcl/Tk 8.6.15 + tkinter (official tcltk.msi)")
    tk_msi = download(TK_MSI_URL, CACHE / TK_MSI_NAME, TK_MSI_SHA256, expected_size=TK_MSI_SIZE)
    tk_files, tk_bytes = install_tk(tk_msi, STAGING)
    log(f"  tcl/tk {TK_VERSION}: {tk_files} files, {tk_bytes / 1e6:.1f} MB (tkinter + Tcl/Tk libraries)")

    log("[3/6] Pinned Windows wheels")
    for package, version in WHEELS.items():
        if package == "srt":
            log(f"  installing {package}=={version} from sdist (srt.py + LICENSE)")
            fetch_sdist_file(package, version, ("srt.py",), libs)
            continue
        wheel = fetch_wheel(package, version)
        log(f"  extracting {wheel.name}")
        extract_zip(wheel, libs)

    log("[4/6] Vendored GameSub package")
    (STAGING / "app").mkdir(parents=True, exist_ok=True)
    shutil.copytree(
        VENDOR_GAMESUB,
        STAGING / "app" / "gamesub",
        ignore=shutil.ignore_patterns("__pycache__", "*.pyc", "*.pyo"),
    )

    log("[5/6] Cleaning bytecode and verifying the staged runtime")
    remove_bytecode(STAGING)
    if verify_after:
        verify(STAGING, quiet=True)

    files, size = _runtime_stats(STAGING)
    manifest = {
        "python": "3.12.10-embed-amd64",
        "python_sha256": PYTHON_SHA256,
        "wheels": WHEELS,
        "tcltk": {
            "version": TK_VERSION,
            "source": TK_MSI_NAME,
            "source_sha256": TK_MSI_SHA256,
            "files": tk_files,
            "bytes": tk_bytes,
        },
        "upstream_commit": upstream_commit,
        "built_utc": _datetime.datetime.now(_datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "runtime_files": files,
        "runtime_bytes": size,
    }
    (STAGING / "runtime-ready.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    remove_bytecode(STAGING)

    log("[6/6] Publishing runtime")
    _publish(STAGING)
    log(f"Runtime staged at {RUNTIME} ({files} files, {size / 1e6:.1f} MB before the marker)")
    return True


def verify(base: Path = RUNTIME, *, quiet: bool = False) -> str:
    """Import every runtime component and assert its pinned version.

    Runs with ``-B`` so the check does not recreate ``__pycache__`` folders.
    Raises RuntimeError with the captured stdout/stderr on failure.
    """
    python = base / "python.exe"
    if not python.is_file():
        raise RuntimeError(f"Missing runtime interpreter: {python}")
    pth = base / "python312._pth"
    if not pth.is_file():
        raise RuntimeError(f"Missing path file: {pth}")
    actual_pth = tuple(pth.read_text(encoding="ascii").splitlines())
    if actual_pth != PTH_LINES:
        raise RuntimeError(f"Unexpected python312._pth contents: {actual_pth!r}; expected {PTH_LINES!r}")
    code = (
        "import importlib.metadata as md, sys\n"
        "import cffi, numpy, scipy, soundfile, sounddevice, psutil, srt, typing_extensions, webvtt, pyaudiowpatch, numba, llvmlite, pycparser, gamesub\n"
        "import tkinter, tkinter.ttk\n"
        "expected = " + repr(WHEELS) + "\n"
        "bad = []\n"
        "for name, version in expected.items():\n"
        "    try:\n"
        "        got = md.version(name)\n"
        "    except md.PackageNotFoundError:\n"
        "        bad.append(f'{name}: metadata missing')\n"
        "        continue\n"
        "    if got != version:\n"
        "        bad.append(f'{name}: {got} != {version}')\n"
        "if bad:\n"
        "    raise SystemExit('version mismatch: ' + '; '.join(bad))\n"
        "if sys.version.split()[0] != '3.12.10':\n"
        "    raise SystemExit('wrong Python: ' + sys.version.split()[0])\n"
        "root = tkinter.Tk(); root.withdraw()\n"
        "patchlevel = str(root.tk.call('info', 'patchlevel'))\n"
        "root.destroy()\n"
        "if patchlevel != '" + TK_VERSION + "':\n"
        "    raise SystemExit('unexpected Tcl/Tk patchlevel: ' + patchlevel)\n"
        "print('Python', sys.version.split()[0])\n"
        "print('imports:', 'cffi numpy scipy soundfile sounddevice psutil srt typing_extensions webvtt pyaudiowpatch numba llvmlite pycparser gamesub tkinter tkinter.ttk')\n"
        "print('versions:', 'numpy', numpy.__version__, 'scipy', scipy.__version__, 'soundfile', soundfile.__version__, 'sounddevice', sounddevice.__version__, 'psutil', psutil.__version__, 'numba', numba.__version__, 'llvmlite', llvmlite.__version__)\n"
        "print('tkinter:', 'Tk', tkinter.TkVersion, 'Tcl', tkinter.TclVersion, 'patchlevel', patchlevel, '(Tk window created)')\n"
        "print('pins:', ' '.join(f'{k}=={v}' for k, v in expected.items()))\n"
        "print('gamesub:', gamesub.__file__)\n"
    )
    env = dict(
        os.environ,
        PYTHONDONTWRITEBYTECODE="1",
        PYTHONUTF8="1",
        PYTHONIOENCODING="utf-8",
    )
    result = subprocess.run(
        [str(python), "-B", "-c", code],
        cwd=str(base),
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=300,
        env=env,
    )
    if result.returncode != 0:
        raise RuntimeError(
            f"Runtime verification failed (exit {result.returncode}):\n"
            f"stdout:\n{result.stdout}\nstderr:\n{result.stderr}"
        )
    output = result.stdout.strip()
    if not quiet:
        lines = output.splitlines()
        log("Runtime OK: " + (lines[0] if lines else ""))
        for line in lines[1:]:
            log("  " + line)
        log("  bundled runtime: no system Python installation or PATH change is needed")
    return output


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--force", action="store_true", help="rebuild runtime/ from the download cache")
    parser.add_argument("--skip-verify", action="store_true", help="skip the import/version probe")
    args = parser.parse_args()
    try:
        stage(force=args.force, verify_after=not args.skip_verify)
        if not args.skip_verify:
            # Always probe the published runtime/ (not the staging copy) so
            # the printed paths and versions describe what will actually run.
            verify()
    except Exception as exc:  # keep setup failures readable for double-click users
        print(f"ERROR: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
