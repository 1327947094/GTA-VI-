"""Health check for an already-staged, bundled VeyraSub runtime.

Usage:  python scripts/check_runtime.py

Reads ``runtime/runtime-ready.json`` (pins must match ``setup_runtime.py``),
checks the layout (including the tkinter/Tcl/Tk files and their pin) and
``python312._pth``, then runs the same import, pinned-version and hidden
``tkinter.Tk()`` probe as ``setup_runtime.verify()``.  It never downloads and
does not write to the runtime (the probe runs with ``-B``).

The runtime is self-contained: users do not need a system Python install or
any PATH entry, and this check validates only the bundled ``runtime/`` tree.
"""

from __future__ import annotations

import json
from pathlib import Path
import sys

SCRIPTS = Path(__file__).resolve().parent
if str(SCRIPTS) not in sys.path:
    sys.path.insert(0, str(SCRIPTS))

import setup_runtime as setup  # noqa: E402


def _check_layout() -> dict:
    runtime = setup.RUNTIME
    marker = runtime / "runtime-ready.json"
    if not marker.is_file():
        raise RuntimeError(f"{marker} is missing; run scripts/setup_runtime.py --force")
    manifest = json.loads(marker.read_text(encoding="utf-8"))
    if manifest.get("python_sha256") != setup.PYTHON_SHA256:
        raise RuntimeError("runtime-ready.json Python pin differs from setup_runtime.py")
    if manifest.get("wheels") != setup.WHEELS:
        raise RuntimeError("runtime-ready.json wheel pins differ from setup_runtime.py; rebuild with --force")
    tcltk = manifest.get("tcltk") or {}
    if tcltk.get("version") != setup.TK_VERSION or tcltk.get("source_sha256") != setup.TK_MSI_SHA256:
        raise RuntimeError("runtime-ready.json Tcl/Tk pin differs from setup_runtime.py; rebuild with --force")
    for relative in (
        "python.exe",
        "python312._pth",
        "python312.zip",
        "libs/numpy/__init__.py",
        "libs/scipy/__init__.py",
        "libs/srt.py",
        "app/gamesub/__init__.py",
        "app/gamesub/veyra_worker.py",
        "DLLs/_tkinter.pyd",
        "DLLs/tcl86t.dll",
        "DLLs/tk86t.dll",
        "DLLs/zlib1.dll",
        "Lib/tkinter/__init__.py",
        "Lib/tkinter/ttk.py",
        "tcl/tcl8.6/init.tcl",
        "tcl/tcl8.6/license.terms",
        "tcl/tk8.6/tk.tcl",
    ):
        if not (runtime / relative).exists():
            raise RuntimeError(f"runtime is missing {relative}; rebuild with scripts/setup_runtime.py --force")
    pth = tuple((runtime / "python312._pth").read_text(encoding="ascii").splitlines())
    if pth != setup.PTH_LINES:
        raise RuntimeError(f"unexpected python312._pth contents: {pth!r}")
    return manifest


def main() -> int:
    try:
        manifest = _check_layout()
        setup.verify(setup.RUNTIME)
    except Exception as exc:  # report the real cause, not a traceback
        print(f"CHECK FAILED: {exc}", file=sys.stderr)
        return 1
    print(
        "CHECK OK: bundled runtime {version}, {files} files, {megabytes:.1f} MB, "
        "upstream {commit} (no system Python required)".format(
            version=manifest.get("python", "?"),
            files=manifest.get("runtime_files", "?"),
            megabytes=manifest.get("runtime_bytes", 0) / 1e6,
            commit=str(manifest.get("upstream_commit", "?"))[:12],
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
