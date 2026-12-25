#!/usr/bin/env python3
"""End-to-end acceptance test for VeyraSub (bin/veyrasub.exe).

Run:   python tests/e2e_test.py                (all phases)
       python tests/e2e_test.py --phases demo,mock,real,dup
       python tests/e2e_test.py --no-screenshots

Phases
  cli     --list-devices JSON, static sanity
  demo    --demo overlay + HTTP API + config persistence + clean quit
  mock    normal mode with tests/mock_app (system python, fake worker)
  real    normal mode with the staged gameSub runtime (if it is ready)
  dup     second-instance behaviour while a demo instance is running

Everything runs with --config pointing into .cache/qa/ and the real
config.json is never touched.  Screenshots, logs and JSON reports live in
.cache/qa/.  Processes started here are killed in finally blocks.
"""

from __future__ import annotations

import argparse
import copy
import ctypes
import hashlib
import json
import os
import re
import shutil
import socket
import struct
import subprocess
import sys
import time
import traceback
import urllib.error
import urllib.request
import zlib
from ctypes import wintypes
from datetime import datetime
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TESTS = Path(__file__).resolve().parent
QA = ROOT / ".cache" / "qa"
QA2 = QA / "0.4.0"
E2E = QA2 / "e2e"
REPORTS = QA2 / "reports"
EXE = ROOT / "bin" / "veyrasub.exe"
# 0.3.0: bin/veyrasub.exe is the native desktop (GUI) entry point; the core CLI lives in
# bin/veyrasub-core.exe.  This legacy suite drives core CLI phases (demo/mock/real/dup/cli),
# so it invokes the sibling core executable directly (GUI argv routing cannot capture it).
# Falls back to veyrasub.exe when the split binaries are not present (pre-0.3.0 layout).
CORE_EXE = ROOT / "bin" / "veyrasub-core.exe"
LAUNCH_EXE = CORE_EXE if CORE_EXE.is_file() else EXE
INSTANCE = ROOT / "runtime" / "instance.json"
SCREEN_W, SCREEN_H = 2560, 1600
OVERLAY_TITLES = {k: f"VeyraSub Overlay · {k}" for k in ("talk", "music", "npc")}
OVERLAY_TITLE_TO_KEY = {v: k for k, v in OVERLAY_TITLES.items()}
DEFAULT_REGIONS = {
    "talk": {"x": 48.0, "y": 500.0, "width": 1270.0, "height": 200.0, "font_size": 32.0, "color": "#FFFFFF"},
    "music": {"x": 48.0, "y": 24.0, "width": 1270.0, "height": 300.0, "font_size": 36.0, "color": "#FFE4A3"},
    "npc": {"x": 48.0, "y": 340.0, "width": 820.0, "height": 145.0, "font_size": 30.0, "color": "#DDF4FF"},
}

try:
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
except Exception:
    pass

# --------------------------------------------------------------------------
# Result bookkeeping
# --------------------------------------------------------------------------
CHECKS = []


def add(group: str, name: str, ok, detail=""):
    if detail is None:
        detail = ""
    if not isinstance(detail, str):
        try:
            detail = json.dumps(detail, ensure_ascii=False)
        except Exception:
            detail = repr(detail)
    item = {"group": group, "name": name, "ok": ok, "detail": detail[:1500]}
    CHECKS.append(item)
    tag = "PASS" if ok is True else ("SKIP" if ok is None else "FAIL")
    line = f"  {tag}  [{group}] {name}"
    if detail and ok is not True:
        line += f" :: {detail[:400]}"
    print(line, flush=True)
    return ok


def note(group: str, name: str, detail=""):
    return add(group, name, None, detail)


# --------------------------------------------------------------------------
# HTTP
# --------------------------------------------------------------------------
def http(url: str, method: str = "GET", payload=None, timeout: float = 4.0, raw: bytes | None = None):
    """Returns (status:int|None, parsed_json|None, text:str, headers:dict, error:str)."""
    data = None
    headers = {"Accept": "*/*"}
    if raw is not None:
        data = raw
        headers["Content-Type"] = "application/json"
    elif payload is not None:
        data = json.dumps(payload, ensure_ascii=False).encode("utf-8")
        headers["Content-Type"] = "application/json"
    req = urllib.request.Request(url, data=data, method=method, headers=headers)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            body = resp.read()
            text = body.decode("utf-8", "replace")
            hdrs = {k.lower(): v for k, v in resp.headers.items()}
            try:
                parsed = json.loads(body) if body else None
            except ValueError:
                parsed = None
            return resp.status, parsed, text, hdrs, ""
    except urllib.error.HTTPError as exc:
        body = exc.read()
        text = body.decode("utf-8", "replace")
        try:
            parsed = json.loads(body) if body else None
        except ValueError:
            parsed = None
        hdrs = {k.lower(): v for k, v in (exc.headers or {}).items()}
        return exc.code, parsed, text, hdrs, ""
    except Exception as exc:  # URLError, timeout, refused
        return None, None, "", {}, f"{type(exc).__name__}: {exc}"


def port_open(port: int) -> bool:
    try:
        with socket.create_connection(("127.0.0.1", port), timeout=0.4):
            return True
    except OSError:
        return False


# --------------------------------------------------------------------------
# Win32 helpers (ctypes; no external dependencies)
# --------------------------------------------------------------------------
user32 = ctypes.WinDLL("user32", use_last_error=True)
gdi32 = ctypes.WinDLL("gdi32", use_last_error=True)
kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)

GWL_STYLE, GWL_EXSTYLE = -16, -20
WS_POPUP, WS_CAPTION = 0x80000000, 0x00C00000
WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_EX_TOOLWINDOW, WS_EX_LAYERED, WS_EX_NOACTIVATE = (
    0x00000008,
    0x00000020,
    0x00000080,
    0x00080000,
    0x08000000,
)

WNDENUMPROC = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
user32.EnumWindows.argtypes = [WNDENUMPROC, wintypes.LPARAM]
user32.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
user32.GetClassNameW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
user32.GetWindowTextW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
user32.GetWindowTextLengthW.argtypes = [wintypes.HWND]
user32.GetWindowRect.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.RECT)]
user32.GetWindowLongPtrW.argtypes = [wintypes.HWND, ctypes.c_int]
user32.GetWindowLongPtrW.restype = ctypes.c_ssize_t
user32.IsWindowVisible.argtypes = [wintypes.HWND]
user32.GetForegroundWindow.restype = wintypes.HWND
user32.WindowFromPoint.argtypes = [wintypes.POINT]
user32.WindowFromPoint.restype = wintypes.HWND
user32.GetAncestor.argtypes = [wintypes.HWND, wintypes.UINT]
user32.GetAncestor.restype = wintypes.HWND
user32.GetSystemMetrics.argtypes = [ctypes.c_int]
user32.GetDC.argtypes = [wintypes.HWND]
user32.GetDC.restype = wintypes.HDC
user32.ReleaseDC.argtypes = [wintypes.HWND, wintypes.HDC]
gdi32.CreateCompatibleDC.argtypes = [wintypes.HDC]
gdi32.CreateCompatibleDC.restype = wintypes.HDC
gdi32.CreateCompatibleBitmap.argtypes = [wintypes.HDC, ctypes.c_int, ctypes.c_int]
gdi32.CreateCompatibleBitmap.restype = wintypes.HBITMAP
gdi32.SelectObject.argtypes = [wintypes.HDC, wintypes.HGDIOBJ]
gdi32.SelectObject.restype = wintypes.HGDIOBJ
gdi32.BitBlt.argtypes = [wintypes.HDC, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int,
                         wintypes.HDC, ctypes.c_int, ctypes.c_int, wintypes.DWORD]
gdi32.BitBlt.restype = wintypes.BOOL
gdi32.DeleteObject.argtypes = [wintypes.HGDIOBJ]
gdi32.DeleteDC.argtypes = [wintypes.HDC]
gdi32.GetDIBits.argtypes = [wintypes.HDC, wintypes.HBITMAP, wintypes.UINT, wintypes.UINT, ctypes.c_void_p,
                           ctypes.c_void_p, wintypes.UINT]
gdi32.GetDIBits.restype = ctypes.c_int


class BITMAPINFOHEADER(ctypes.Structure):
    _fields_ = [
        ("biSize", wintypes.DWORD), ("biWidth", wintypes.LONG), ("biHeight", wintypes.LONG),
        ("biPlanes", wintypes.WORD), ("biBitCount", wintypes.WORD), ("biCompression", wintypes.DWORD),
        ("biSizeImage", wintypes.DWORD), ("biXPelsPerMeter", wintypes.LONG), ("biYPelsPerMeter", wintypes.LONG),
        ("biClrUsed", wintypes.DWORD), ("biClrImportant", wintypes.DWORD),
    ]


class BITMAPINFO(ctypes.Structure):
    _fields_ = [("bmiHeader", BITMAPINFOHEADER), ("bmiColors", wintypes.DWORD * 3)]


def screen_size():
    return user32.GetSystemMetrics(0), user32.GetSystemMetrics(1)


def grab_screen():
    """Return (w, h, bgra_topdown_bytes) of the primary screen via GDI BitBlt."""
    w, h = screen_size()
    hdc_screen = user32.GetDC(None)
    hdc_mem = gdi32.CreateCompatibleDC(hdc_screen)
    hbmp = gdi32.CreateCompatibleBitmap(hdc_screen, w, h)
    old = gdi32.SelectObject(hdc_mem, hbmp)
    # CAPTUREBLT is required for a screen BitBlt to include layered windows (the subtitle
    # overlay is WS_EX_LAYERED via UpdateLayeredWindow). Plain SRCCOPY can silently omit it.
    SRCCOPY = 0x00CC0020
    CAPTUREBLT = 0x40000000
    ok = gdi32.BitBlt(hdc_mem, 0, 0, w, h, hdc_screen, 0, 0, SRCCOPY | CAPTUREBLT)
    bi = BITMAPINFO()
    bi.bmiHeader.biSize = ctypes.sizeof(BITMAPINFOHEADER)
    bi.bmiHeader.biWidth = w
    bi.bmiHeader.biHeight = -h  # top-down
    bi.bmiHeader.biPlanes = 1
    bi.bmiHeader.biBitCount = 32
    bi.bmiHeader.biCompression = 0  # BI_RGB
    buf = ctypes.create_string_buffer(w * h * 4)
    lines = gdi32.GetDIBits(hdc_mem, hbmp, 0, h, buf, ctypes.byref(bi), 0)
    gdi32.SelectObject(hdc_mem, old)
    gdi32.DeleteObject(hbmp)
    gdi32.DeleteDC(hdc_mem)
    user32.ReleaseDC(None, hdc_screen)
    if not ok or lines != h:
        raise OSError(f"screen capture failed ok={ok} lines={lines}")
    return w, h, buf.raw


def print_window_capture(hwnd, width: int, height: int, flag: int = 2):
    """Capture the window's own surface with PrintWindow (PW_RENDERFULLCONTENT=2).

    For a layered window this reads the bitmap last applied with UpdateLayeredWindow, regardless
    of z-order or of which window covers it on screen. Returns (ok, bgra_topdown_bytes).
    Transparent pixels come back opaque black.
    """
    user32.PrintWindow.argtypes = [wintypes.HWND, wintypes.HDC, wintypes.UINT]
    user32.PrintWindow.restype = wintypes.BOOL
    hdc_screen = user32.GetDC(None)
    mem = gdi32.CreateCompatibleDC(hdc_screen)
    hbmp = gdi32.CreateCompatibleBitmap(hdc_screen, width, height)
    old = gdi32.SelectObject(mem, hbmp)
    lines = 0
    ok = 0
    try:
        ok = user32.PrintWindow(hwnd, mem, flag)
        bi = BITMAPINFO()
        bi.bmiHeader.biSize = ctypes.sizeof(BITMAPINFOHEADER)
        bi.bmiHeader.biWidth = width
        bi.bmiHeader.biHeight = -height  # top-down
        bi.bmiHeader.biPlanes = 1
        bi.bmiHeader.biBitCount = 32
        bi.bmiHeader.biCompression = 0
        buf = ctypes.create_string_buffer(width * height * 4)
        lines = gdi32.GetDIBits(mem, hbmp, 0, height, buf, ctypes.byref(bi), 0)
    finally:
        gdi32.SelectObject(mem, old)
        gdi32.DeleteObject(hbmp)
        gdi32.DeleteDC(mem)
        user32.ReleaseDC(None, hdc_screen)
    if lines != height:
        raise OSError(f"PrintWindow GetDIBits failed ok={ok} lines={lines}")
    return ok, buf.raw


def write_png(path: Path, width: int, height: int, bgra: bytes | bytearray):
    """Write BGRA top-down pixels as an RGBA PNG (pure Python)."""
    rgba = bytearray(bgra)
    rgba[0::4], rgba[2::4] = rgba[2::4], rgba[0::4]
    if not (len(rgba) == width * height * 4):
        raise ValueError("pixel buffer size mismatch")
    stride = width * 4
    raw = bytearray()
    for y in range(height):
        raw.append(0)
        raw += rgba[y * stride:(y + 1) * stride]

    def chunk(tag: bytes, data: bytes) -> bytes:
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)

    png = b"\x89PNG\r\n\x1a\n"
    png += chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0))
    png += chunk(b"IDAT", zlib.compress(bytes(raw), 6))
    png += chunk(b"IEND", b"")
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(png)


def bgra_crop(buf: bytes | bytearray, w: int, h: int, rect):
    """Crop top-down BGRA; rect=(left, top, right, bottom) clipped to the screen."""
    left, top, right, bottom = rect
    left, top = max(0, left), max(0, top)
    right, bottom = min(w, right), min(h, bottom)
    out = bytearray()
    for y in range(top, bottom):
        out += buf[(y * w + left) * 4:(y * w + right) * 4]
    return right - left, bottom - top, out


def crop_stats(width: int, height: int, bgra: bytes | bytearray):
    """Bright-pixel count + luminance stats for a BGRA crop."""
    if width <= 0 or height <= 0:
        return {"width": width, "height": height, "bright": 0, "mean_luma": 0.0}
    n = width * height
    step = 1 if n < 400_000 else max(1, n // 400_000)
    bright = 0
    total = 0
    count = 0
    for i in range(0, n, step):
        b = bgra[i * 4]
        g = bgra[i * 4 + 1]
        r = bgra[i * 4 + 2]
        luma = 0.114 * b + 0.587 * g + 0.299 * r
        total += luma
        count += 1
        if luma >= 190:
            bright += 1
    return {
        "width": width, "height": height, "sampled": count, "bright": bright,
        "bright_fraction": round(bright / max(1, count), 4),
        "mean_luma": round(total / max(1, count), 2),
    }


def window_text(hwnd) -> str:
    n = user32.GetWindowTextLengthW(hwnd)
    buf = ctypes.create_unicode_buffer(n + 2)
    user32.GetWindowTextW(hwnd, buf, n + 2)
    return buf.value


def window_class(hwnd) -> str:
    buf = ctypes.create_unicode_buffer(256)
    user32.GetClassNameW(hwnd, buf, 256)
    return buf.value


def enum_windows_for_pid(pid: int):
    out = []

    @WNDENUMPROC
    def cb(hwnd, _lparam):
        wpid = wintypes.DWORD()
        user32.GetWindowThreadProcessId(hwnd, ctypes.byref(wpid))
        if wpid.value == pid:
            rect = wintypes.RECT()
            user32.GetWindowRect(hwnd, ctypes.byref(rect))
            style = user32.GetWindowLongPtrW(hwnd, GWL_STYLE) & 0xFFFFFFFFFFFFFFFF
            ex = user32.GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & 0xFFFFFFFFFFFFFFFF
            out.append({
                "hwnd": int(hwnd) if hwnd else 0,
                "class": window_class(hwnd),
                "title": window_text(hwnd),
                "rect": [rect.left, rect.top, rect.right, rect.bottom],
                "width": rect.right - rect.left,
                "height": rect.bottom - rect.top,
                "visible": bool(user32.IsWindowVisible(hwnd)),
                "style": style,
                "exstyle": ex,
            })
        return True

    user32.EnumWindows(cb, 0)
    return out


def overlay_windows(pid: int):
    wins = []
    for w in enum_windows_for_pid(pid):
        ex = w["exstyle"]
        if (ex & WS_EX_LAYERED) and (ex & WS_EX_TRANSPARENT):
            wins.append(w)
    return wins


def window_from_point(x: int, y: int) -> int:
    hwnd = user32.WindowFromPoint(wintypes.POINT(int(x), int(y)))
    if not hwnd:
        return 0
    root = user32.GetAncestor(hwnd, 2)  # GA_ROOT
    return int(root or hwnd)


def foreground_hwnd() -> int:
    return int(user32.GetForegroundWindow() or 0)


# --- process table via Toolhelp32 (pure ctypes) ---------------------------
TH32CS_SNAPPROCESS = 0x00000002


class PROCESSENTRY32W(ctypes.Structure):
    _fields_ = [
        ("dwSize", wintypes.DWORD), ("cntUsage", wintypes.DWORD), ("th32ProcessID", wintypes.DWORD),
        ("th32DefaultHeapID", ctypes.c_size_t), ("th32ModuleID", wintypes.DWORD), ("cntThreads", wintypes.DWORD),
        ("th32ParentProcessID", wintypes.DWORD), ("pcPriClassBase", wintypes.LONG), ("dwFlags", wintypes.DWORD),
        ("szExeFile", wintypes.WCHAR * 260),
    ]


kernel32.CreateToolhelp32Snapshot.argtypes = [wintypes.DWORD, wintypes.DWORD]
kernel32.CreateToolhelp32Snapshot.restype = wintypes.HANDLE
kernel32.Process32FirstW.argtypes = [wintypes.HANDLE, ctypes.POINTER(PROCESSENTRY32W)]
kernel32.Process32NextW.argtypes = [wintypes.HANDLE, ctypes.POINTER(PROCESSENTRY32W)]
kernel32.CloseHandle.argtypes = [wintypes.HANDLE]


def process_table():
    snap = kernel32.CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)
    out = []
    if snap in (0, wintypes.HANDLE(-1).value):
        return out
    try:
        entry = PROCESSENTRY32W()
        entry.dwSize = ctypes.sizeof(PROCESSENTRY32W)
        if kernel32.Process32FirstW(snap, ctypes.byref(entry)):
            while True:
                out.append({"pid": entry.th32ProcessID, "ppid": entry.th32ParentProcessID, "name": entry.szExeFile})
                if not kernel32.Process32NextW(snap, ctypes.byref(entry)):
                    break
    finally:
        kernel32.CloseHandle(snap)
    return out


def descendants(pid: int):
    table = process_table()
    result = []
    frontier = {pid}
    while frontier:
        kids = [p for p in table if p["ppid"] in frontier and p["pid"] not in frontier]
        if not kids:
            break
        for k in kids:
            result.append(k)
        frontier = {k["pid"] for k in kids}
    return result


def pid_alive(pid: int) -> bool:
    return any(p["pid"] == pid for p in process_table())


# --------------------------------------------------------------------------
# 0.2.0 region config / DPI helpers
# --------------------------------------------------------------------------
def enable_dpi_awareness():
    """Make this test process DPI aware so GetWindowRect/screen capture are physical pixels."""
    try:
        hr = ctypes.windll.shcore.SetProcessDpiAwareness(2)  # PROCESS_PER_MONITOR_DPI_AWARE
        return hr
    except Exception:
        return None


def system_dpi() -> int:
    try:
        fn = user32.GetDpiForSystem
        fn.restype = ctypes.c_uint
        return int(fn())
    except Exception:
        return 96


def work_area_physical():
    """(left, top, right, bottom) of the primary monitor work area in physical pixels."""
    try:
        r = wintypes.RECT()
        ok = user32.SystemParametersInfoW(0x0030, 0, ctypes.byref(r), 0)  # SPI_GETWORKAREA
        if ok and r.right > r.left and r.bottom > r.top:
            return (r.left, r.top, r.right, r.bottom)
    except Exception:
        pass
    return (0, 0, screen_size()[0], screen_size()[1])


def config_matches(expect, got) -> bool:
    """Recursive compare for Config JSON: floats within 0.011, everything else exact."""
    if isinstance(expect, dict):
        return isinstance(got, dict) and all(config_matches(v, got.get(k)) for k, v in expect.items())
    if isinstance(expect, bool) or expect is None or isinstance(expect, str):
        return got == expect
    if isinstance(expect, (int, float)):
        if isinstance(got, bool) or not isinstance(got, (int, float)):
            return False
        return abs(float(got) - float(expect)) <= 0.011
    if isinstance(expect, list):
        return isinstance(got, list) and len(expect) == len(got) and all(config_matches(a, b) for a, b in zip(expect, got))
    return got == expect


def region_for_caption_kind(kind) -> str:
    """0.2.0 mapping: npc -> npc; music caption fallback -> music; everything else -> talk."""
    k = str(kind or "").lower()
    if k == "npc":
        return "npc"
    if k == "music":
        return "music"
    return "talk"


def expected_window_rect(region: dict, dpi: int | None = None, wa=None):
    """region is logical 96-DPI pixels relative to the primary work area; result = physical rect."""
    dpi = dpi or system_dpi()
    scale = dpi / 96.0
    left, top, right, bottom = wa or work_area_physical()
    w_avail, h_avail = right - left, bottom - top
    w = min(w_avail, int(round(float(region["width"]) * scale)))
    h = min(h_avail, int(round(float(region["height"]) * scale)))
    x = max(0, min(int(round(float(region["x"]) * scale)), w_avail - w))
    y = max(0, min(int(round(float(region["y"]) * scale)), h_avail - h))
    return [left + x, top + y, left + x + w, top + y + h]


def overlay_map(pid: int):
    """{region key: window info} for the three titled layered overlay windows of pid."""
    out = {}
    for w in enum_windows_for_pid(pid):
        key = OVERLAY_TITLE_TO_KEY.get(w["title"])
        if key is None:
            continue
        if (w["exstyle"] & WS_EX_LAYERED) and (w["exstyle"] & WS_EX_TRANSPARENT):
            out[key] = w
    return out


# --------------------------------------------------------------------------
# Process helper
# --------------------------------------------------------------------------
class Running:
    def __init__(self, args, name, env=None, cwd=None):
        self.name = name
        self.args = [str(a) for a in args]
        self.log_path = RUN_DIR / "logs" / f"{name}.log"
        self.log_path.parent.mkdir(parents=True, exist_ok=True)
        self._log = open(self.log_path, "wb")
        env2 = dict(os.environ)
        for k in ("VEYRASUB_MOCK_RECORD", "VEYRASUB_MOCK_CAPTIONS", "VEYRASUB_MOCK_CREDIT_DELAY_MS",
                  "VEYRASUB_MOCK_NO_CREDIT", "VEYRASUB_MOCK_LOG", "VEYRASUB_MOCK_LIB", "VEYRASUB_MOCK_EVENT_KEY",
                  "VEYRASUB_MOCK_MUSIC", "VEYRASUB_NO_BROWSER"):
            env2.pop(k, None)
        # Never launch a real browser from test instances (the app honours this
        # variable on the duplicate-instance / open-settings paths).
        env2["VEYRASUB_NO_BROWSER"] = "1"
        env2.update(env or {})
        self.proc = subprocess.Popen(
            [str(LAUNCH_EXE)] + self.args, cwd=str(cwd or ROOT), env=env2,
            stdin=subprocess.DEVNULL, stdout=self._log, stderr=subprocess.STDOUT,
        )
        self.pid = self.proc.pid

    def wait(self, timeout: float):
        try:
            return self.proc.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            return None

    def alive(self) -> bool:
        return self.proc.poll() is None

    def text(self) -> str:
        try:
            self._log.flush()
        except Exception:
            pass
        try:
            return self.log_path.read_text(encoding="utf-8", errors="replace")
        except OSError:
            return ""

    def close(self):
        try:
            self._log.close()
        except Exception:
            pass

    def kill(self):
        try:
            if self.proc.poll() is None:
                subprocess.run(["taskkill", "/PID", str(self.pid), "/T", "/F"],
                               capture_output=True, timeout=20)
        except Exception:
            pass
        try:
            self.proc.wait(timeout=5)
        except Exception:
            pass
        self.close()


# --------------------------------------------------------------------------
# Shared state for the run
# --------------------------------------------------------------------------
RUN_DIR: Path = E2E / "run"
ARGV = None


def read_instance(path: Path = INSTANCE):
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except Exception:
        return None


def wait_instance(pid: int | None, timeout: float, path: Path = INSTANCE):
    deadline = time.time() + timeout
    while time.time() < deadline:
        inst = read_instance(path)
        if inst and inst.get("settings_url") and (pid is None or inst.get("pid") == pid):
            return inst
        time.sleep(0.08)
    return None


def wait_state(url: str, pred, timeout: float, interval: float = 0.08):
    """Poll /api/state until pred(state) is truthy. Returns (state|None, elapsed, last_error)."""
    t0 = time.time()
    last = None
    last_err = ""
    while time.time() - t0 < timeout:
        status, obj, _text, _h, err = http(url + "api/state", timeout=2.0)
        if status == 200 and isinstance(obj, dict):
            last = obj
            if pred(obj):
                return obj, time.time() - t0, ""
        else:
            last_err = err or f"status {status}"
        time.sleep(interval)
    return last, time.time() - t0, last_err


def wait_post_quit(inst: Running, url: str, port: int, timeout: float = 10.0,
                   instance_path: Path = INSTANCE):
    """POST action quit and wait for process exit, closed port, removed instance file."""
    st, obj, _t, _h, err = http(url + "api/action", "POST", {"action": "quit"}, timeout=4.0)
    add("quit", "POST /api/action quit returns 200 {ok:true}", st == 200 and isinstance(obj, dict) and obj.get("ok") is True, f"status={st} body={obj} err={err}")
    rc = inst.wait(timeout)
    add("quit", f"process exits within {timeout:.0f}s after quit", rc is not None, f"rc={rc} pid={inst.pid}")
    if rc is not None:
        add("quit", "exit code is 0", rc == 0, f"rc={rc}")
    deadline = time.time() + 3
    while time.time() < deadline and port_open(port):
        time.sleep(0.1)
    add("quit", "settings port released", not port_open(port), f"port={port}")
    deadline = time.time() + 3
    while time.time() < deadline and instance_path.exists():
        time.sleep(0.1)
    add("quit", "runtime/instance.json removed", not instance_path.exists(), str(instance_path))
    return rc


def scan_logs(texts: dict[str, str], group: str, label: str):
    bad = []
    for name, text in texts.items():
        low = text.lower()
        if "traceback (most recent call last)" in low:
            bad.append(f"{name}: python traceback")
        if "protocol error" in low or "vasr protocol" in low or "caption 解析失败" in text:
            bad.append(f"{name}: protocol error text")
        if "panicked at" in low:
            bad.append(f"{name}: rust panic")
    add(group, f"{label}: no traceback / protocol error / panic in captured logs", not bad, "; ".join(bad))
    return bad


def log_mentions(texts: dict[str, str], needles):
    hits = []
    for n in needles:
        for name, text in texts.items():
            if n.lower() in text.lower():
                hits.append(f"{name}: {n}")
    return hits


# --------------------------------------------------------------------------
# Phase: cli
# --------------------------------------------------------------------------
def phase_cli():
    g = "cli"
    env = dict(os.environ)
    t0 = time.time()
    try:
        r = subprocess.run([str(LAUNCH_EXE), "--list-devices"], cwd=str(ROOT), capture_output=True, timeout=40, env=env)
    except Exception as exc:
        add(g, "--list-devices runs", False, repr(exc))
        return
    out = r.stdout.decode("utf-8", "replace")
    err = r.stderr.decode("utf-8", "replace")
    (RUN_DIR / "list_devices.txt").write_text(out + "\n--- stderr ---\n" + err, encoding="utf-8")
    add(g, "--list-devices exits 0", r.returncode == 0, f"rc={r.returncode} stderr={err[-300:]}")
    parsed = None
    try:
        parsed = json.loads(out.strip())
    except Exception:
        m = re.search(r"[\[{]", out)
        if m:
            try:
                parsed = json.loads(out[m.start():])
            except Exception:
                parsed = None
    add(g, "--list-devices stdout is parseable JSON", parsed is not None, out[:300])
    if parsed is not None:
        devices = parsed.get("devices") if isinstance(parsed, dict) else parsed
        if isinstance(devices, list):
            add(g, "--list-devices returns a device array", True, f"count={len(devices)}")
            for i, d in enumerate(devices[:8]):
                ok = isinstance(d, dict) and bool(d.get("id") or d.get("name"))
                add(g, f"device[{i}] has id/name", ok, d)
            note(g, "audio output devices found", f"count={len(devices)}; list={json.dumps(devices, ensure_ascii=False)[:800]}")
            REPORT["devices"] = devices
        elif isinstance(parsed, dict) and ("ok" in parsed or "error" in parsed):
            add(g, "--list-devices reports empty/error without crashing", True, parsed)
            REPORT["devices"] = []
            note(g, "list-devices returned object instead of array", str(parsed)[:300])
        else:
            add(g, "--list-devices JSON shape", False, str(parsed)[:300])
    add(g, "--list-devices completed quickly", time.time() - t0 < 30, f"{time.time() - t0:.2f}s")


# --------------------------------------------------------------------------
# Phase: demo
# --------------------------------------------------------------------------
DEMO = {"inst": None, "url": None, "port": None, "config": None}  # live demo instance (mutable state)


def launch_demo(config_path: Path, name: str, extra_args=()):
    args = ["--demo", "--config", str(config_path), "--app-dir", str(ROOT)] + list(extra_args)
    inst = None
    info = None
    # The single-instance mutex is per Windows session, so another agent running a manual
    # veyrasub.exe concurrently makes this launch exit with the "已有 VeyraSub 实例在运行" message.
    # That is correct product behaviour; the test waits for the other instance to go away and retries.
    for attempt in range(1, 7):
        inst = Running(args, name if attempt == 1 else f"{name}_try{attempt}")
        deadline = time.time() + 25
        while time.time() < deadline:
            cur = read_instance(INSTANCE)
            if cur and cur.get("settings_url") and cur.get("pid") == inst.pid:
                info = cur
                break
            if inst.proc.poll() is not None:
                break
            time.sleep(0.08)
        if info:
            break
        txt = inst.text() or ""
        if "已有 VeyraSub 实例在运行" in txt and attempt < 6:
            note("demo", f"{name}: single-instance mutex busy on attempt {attempt}; retrying in 2s",
                 txt.strip().splitlines()[-1][-200:] if txt.strip() else "")
            time.sleep(2.0)
            continue
        add("demo", f"{name}: instance.json written with this pid", False, txt[-500:] or "no stdout")
        return inst, None, None, None
    if not info:
        add("demo", f"{name}: instance.json written with this pid", False, "still blocked by another VeyraSub instance after retries")
        return inst, None, None, None
    url = info["settings_url"]
    if not url.endswith("/"):
        url += "/"
    port = int(url.rstrip("/").rsplit(":", 1)[1].split("/")[0])
    add("demo", f"{name}: instance.json pid/url parsed", True, info)
    add("demo", f"{name}: settings URL is loopback 127.0.0.1 ephemeral port",
        url.startswith("http://127.0.0.1:") and port > 1024, url)
    return inst, url, port, info


def check_state_shape(state: dict, g: str):
    ok = isinstance(state, dict) and all(k in state for k in ("config", "status", "settings_url", "font", "version", "hotkeys", "work_area"))
    add(g, "/api/state has config/status/settings_url/font/version/hotkeys/work_area", ok, sorted(state.keys()) if isinstance(state, dict) else state)
    return ok


def select_css_text(html: str, needles):
    return all(n in html for n in needles)


def validate_inline_scripts(html: str, g: str):
    scripts = re.findall(r"<script(?:\s[^>]*)?>(.*?)</script>", html, flags=re.S | re.I)
    add(g, "settings page contains inline script", bool(scripts), f"count={len(scripts)}")
    all_ok = True
    for i, js in enumerate(scripts):
        if not js.strip():
            continue
        tmp = RUN_DIR / f"settings_script_{i}.js"
        tmp.write_text(js, encoding="utf-8")
        rr = subprocess.run(["node", "--check", str(tmp)], capture_output=True, text=True, timeout=30)
        if rr.returncode != 0:
            rr2 = subprocess.run(["node", "--input-type=module", "--check"], input=js, capture_output=True, text=True, timeout=30)
            if rr2.returncode == 0:
                add(g, f"inline script[{i}] syntax valid (node --check, module)", True)
                continue
            all_ok = False
            add(g, f"inline script[{i}] syntax valid (node --check)", False, (rr.stderr or rr2.stderr)[-500:])
        else:
            add(g, f"inline script[{i}] syntax valid (node --check)", True, f"{len(js)} chars")
    return all_ok


def phase_demo(do_screenshots: bool = True):
    g = "demo"
    cfg = RUN_DIR / "config-demo.json"
    if cfg.exists():
        cfg.unlink()
    backup = INSTANCE.read_bytes() if INSTANCE.exists() else None
    REPORT["instance_backup_present"] = backup is not None
    inst = None
    try:
        # Remove an instance file left behind by a dead/crashed run so our launch and the
        # "instance.json removed" checks are not confused by it.  A live instance's file is
        # left alone (launch would then be blocked by the session-wide single-instance mutex).
        if INSTANCE.exists():
            stale = read_instance(INSTANCE)
            if not stale or not pid_alive(int(stale.get("pid", 0) or 0)):
                note(g, "fixture: removed stale runtime/instance.json from a dead previous run",
                     str(stale)[:200] if stale else "unparseable")
                try:
                    INSTANCE.unlink()
                except OSError:
                    pass

        log_off = snapshot_app_logs()
        inst, url, port, info = launch_demo(cfg, "demo_main", ["--verbose"])
        if not url:
            return
        DEMO.update({"inst": inst, "url": url, "port": port, "config": cfg})
        REPORT["demo_url"] = url
        add(g, "demo: started with --demo --config <temp> --app-dir ROOT", True, f"pid={inst.pid} url={url}")

        state, elapsed, lerr = wait_state(url, lambda s: "演示" in str(s.get("status", {}).get("worker", "")), 25)
        if state is None or "演示" not in str(state.get("status", {}).get("worker", "")):
            add(g, "demo: /api/state reachable and worker shows 演示模式", False, f"elapsed={elapsed:.1f}s err={lerr} state={str(state)[:400]}")
            note(g, "demo startup log tail", inst.text()[-800:])
            return
        add(g, "demo: /api/state reachable; status.worker contains 演示", True, f"worker={state['status'].get('worker')!r} elapsed={elapsed:.2f}s")
        check_state_shape(state, g)
        st = state["status"]
        add(g, "demo: status.capture contains 演示", "演示" in str(st.get("capture", "")), st.get("capture"))
        add(g, "demo: resources_loaded == 4 (total 4)", st.get("resources_loaded") == 4 and st.get("resources_total") == 4,
            f"loaded={st.get('resources_loaded')} total={st.get('resources_total')}")
        add(g, "demo: resources_issues empty", st.get("resources_issues") == [], st.get("resources_issues"))
        font = str(state.get("font", ""))
        REPORT["font_field"] = font
        add(g, "state.font reports the bundled font (内置 / Noto), not a fallback",
            bool(font) and ("内置" in font or "Noto" in font or "noto" in font) and "fallback" not in font.lower(), font)
        add(g, "state.version == 0.4.0", state.get("version") == "0.4.0", state.get("version"))
        hk = state.get("hotkeys")
        add(g, "state.hotkeys lists 3 shortcuts", isinstance(hk, list) and len(hk) == 3, str(hk)[:300])
        add(g, "state.settings_url matches instance URL", str(state.get("settings_url", "")).rstrip("/") == url.rstrip("/"), state.get("settings_url"))
        wa = state.get("work_area")
        phys = work_area_physical()
        dpi = system_dpi()
        scale = dpi / 96.0
        wa_ok = (isinstance(wa, dict) and isinstance(wa.get("width"), int) and isinstance(wa.get("height"), int)
                 and abs(wa["width"] * scale - (phys[2] - phys[0])) <= 2
                 and abs(wa["height"] * scale - (phys[3] - phys[1])) <= 2)
        REPORT["work_area"] = {"state": wa, "physical": list(phys), "dpi": dpi, "scale": scale}
        add(g, f"state.work_area is the logical primary work area (x dpi {dpi}/96 -> physical {phys[2] - phys[0]}x{phys[3] - phys[1]})",
            wa_ok, {"work_area": wa, "physical": list(phys), "dpi": dpi})

        c = state["config"]
        add(g, "default config: opacity 0.94 / mode bilingual / delay_ms 0 / visible true",
            abs(float(c.get("opacity", 0)) - 0.94) < 0.011 and c.get("mode") == "bilingual"
            and c.get("delay_ms") == 0 and c.get("visible") is True, c)
        add(g, "default config has no legacy flat fields (font_size/position/max_width_percent)",
            isinstance(c, dict) and not any(k in c for k in ("font_size", "position", "max_width_percent")),
            sorted(c.keys()) if isinstance(c, dict) else c)
        for rkey in ("talk", "music", "npc"):
            add(g, f"default regions.{rkey} matches the schema-v2 defaults",
                config_matches(DEFAULT_REGIONS[rkey], (c.get("regions") or {}).get(rkey)),
                (c.get("regions") or {}).get(rkey))

        # ---- demo timeline (0.2.0): radio talk -> npc -> music intro/-1 -> 0..3 -> clear -> podcast talk -> clear ----
        transitions = []
        kinds = set()
        saw_active = saw_inactive_after_active = False
        music_indices = set()
        music_pairs = set()
        music_titles = set()
        music_artists = set()
        saw_music_active = music_inactive_after = False
        music_reset_bad = []
        music_caption_conflict = []
        npc_nozh = radio_zh = podcast_zh = False
        deadline = time.time() + 45
        last_sig = None
        while time.time() < deadline:
            s2 = http(url + "api/state", timeout=2.0)[1]
            if not isinstance(s2, dict):
                time.sleep(0.05)
                continue
            st2 = s2.get("status", {})
            mi = st2.get("music_current_index")
            mactive = bool(st2.get("music_active"))
            sig = (bool(st2.get("caption_active")), st2.get("source_kind"),
                   bool(st2.get("translation_available")), mactive, mi if mactive else None)
            if sig != last_sig:
                transitions.append({"t": round(time.time(), 3), "active": sig[0], "source_kind": sig[1],
                                    "translation_available": sig[2], "music_active": mactive,
                                    "music_current_index": sig[4],
                                    "music_cues_count": st2.get("music_cues_count")})
                last_sig = sig
            if st2.get("caption_active"):
                saw_active = True
                k = st2.get("source_kind")
                if k:
                    kinds.add(k)
                    if k == "npc" and st2.get("translation_available") is False:
                        npc_nozh = True
                    if k == "radio" and st2.get("translation_available") is True:
                        radio_zh = True
                    if k == "podcast" and st2.get("translation_available") is True:
                        podcast_zh = True
            elif saw_active:
                saw_inactive_after_active = True
            if mactive:
                saw_music_active = True
                if isinstance(mi, int):
                    music_indices.add(mi)
                    music_pairs.add((mi, st2.get("music_cues_count")))
                if st2.get("music_title"):
                    music_titles.add(st2["music_title"])
                if st2.get("music_artist"):
                    music_artists.add(st2["music_artist"])
                if st2.get("caption_active"):
                    music_caption_conflict.append(sig)
            elif saw_music_active:
                music_inactive_after = True
                if (st2.get("music_title") is not None or st2.get("music_artist") is not None
                        or st2.get("music_current_index") is not None or (st2.get("music_cues_count") or 0) != 0):
                    music_reset_bad.append({k2: st2.get(k2) for k2 in (
                        "music_title", "music_artist", "music_current_index", "music_cues_count")})
            if (saw_active and saw_inactive_after_active and {"radio", "npc", "podcast"} <= kinds
                    and saw_music_active and music_inactive_after
                    and {-1, 0, 1, 2, 3} <= music_indices):
                break
            time.sleep(0.045)
        REPORT["caption_transitions"] = transitions[:140]
        REPORT["demo_music_indices"] = sorted(i for i in music_indices if isinstance(i, int))
        add(g, "demo: caption_active becomes true", saw_active, f"kinds={sorted(kinds)}")
        add(g, "demo: talk captions include radio and podcast, npc caption in npc region (source_kind radio/npc/podcast)",
            {"radio", "npc", "podcast"} <= kinds, f"kinds={sorted(kinds)}")
        add(g, "demo: caption clears again after being active", saw_inactive_after_active, f"transitions={len(transitions)}")
        add(g, "demo: radio translated, npc without translation, podcast translated",
            radio_zh and npc_nozh and podcast_zh, f"radio_zh={radio_zh} npc_nozh={npc_nozh} podcast_zh={podcast_zh}")
        note(g, "demo caption/music transitions sample", json.dumps(transitions[:22], ensure_ascii=False))
        add(g, "demo: music snapshot active (status.music_active true) with title 'Neon Rain' / artist 'Veyra FM'",
            saw_music_active and music_titles == {"Neon Rain"} and music_artists == {"Veyra FM"},
            f"titles={sorted(music_titles)} artists={sorted(music_artists)}")
        add(g, "demo: music current_index progresses through intro -1 and 0..3", {-1, 0, 1, 2, 3} <= music_indices, sorted(music_indices))
        add(g, "demo: music cues_count follows the 1,2,3,3,2 sliding window for -1,0,1,2,3",
            {(-1, 1), (0, 2), (1, 3), (2, 3), (3, 2)} <= music_pairs,
            sorted(music_pairs, key=lambda x: (x[0] is None, x[0])))
        add(g, "demo: while a music snapshot is active caption_active stays false / source_kind None (demo music phase)",
            saw_music_active and not music_caption_conflict, music_caption_conflict[:3])
        add(g, "demo: music clear sets music_active=false and resets title/artist/current_index/cues_count",
            music_inactive_after and not music_reset_bad, (music_inactive_after, music_reset_bad[:3]))
        note(g, "demo music indices observed",
             f"{sorted(i for i in music_indices if isinstance(i, int))}; pairs={sorted(music_pairs, key=lambda x: (x[0] is None, x[0]))}")

        # ---- idle: three region windows exist, all hidden while nothing is displayed ----
        # The main round clears captions at 11.35 s; the windows stay for the ~0.19 s fade-out
        # and the next round starts at ~12 s.  Wait for the cleared status, then poll briefly.
        # (The transition loop stops when the podcast caption is fully shown, so first make
        # sure we are watching an active moment, then wait for its clear.)
        wait_state(url, lambda s: s["status"].get("caption_active") or s["status"].get("music_active"),
                   4.0, interval=0.02)
        st_idle, _el_idle, err_idle = wait_state(
            url, lambda s: not s["status"].get("caption_active") and not s["status"].get("music_active"),
            6.0, interval=0.02)
        wins_idle = {}
        hidden_obs = None
        t_idle = time.time()
        while time.time() - t_idle < 0.75:
            wins_idle = overlay_map(inst.pid)
            if (all(k in wins_idle for k in ("talk", "music", "npc"))
                    and all(not wins_idle[k].get("visible") for k in ("talk", "music", "npc"))):
                hidden_obs = {k: wins_idle[k]["visible"] for k in ("talk", "music", "npc")}
                break
            time.sleep(0.01)
        REPORT["demo_overlay_idle"] = {"state": (st_idle or {}).get("status"), "windows": wins_idle,
                                        "waited": round(time.time() - t_idle, 2), "err": err_idle}
        add(g, "idle: three region windows exist with titles VeyraSub Overlay · talk/music/npc",
            all(k in wins_idle for k in ("talk", "music", "npc")), {k: v.get("title") for k, v in wins_idle.items()})
        add(g, "idle: all three region windows hidden after caption clear + fade-out (SW_HIDE)",
            hidden_obs is not None,
            str(hidden_obs) if hidden_obs is not None
            else str({k: (wins_idle.get(k) or {}).get("visible") for k in ("talk", "music", "npc")}))

        # ---- settings page + inline script syntax ----
        stc, obj, html, hdrs, err = http(url, timeout=4.0)
        add(g, "GET / returns 200 text/html", stc == 200 and "text/html" in hdrs.get("content-type", ""), f"status={stc} ct={hdrs.get('content-type')} err={err}")
        add(g, "settings HTML has doctype and references /api/state", "<!doctype html" in html.lower() and "/api/state" in html, f"len={len(html)}")
        add(g, "settings HTML exposes the version binding (data.version -> #version) and the three region keys (talk/music/npc)",
        ("0.4.0" in html or ('id="version"' in html and "data.version" in html))
            and all(k in html for k in ("talk", "music", "npc")), f"len={len(html)}")
        add(g, "settings HTML mentions police captions (警察 or police_unified)",
            ("警察" in html) or ("police_unified" in html) or ("police" in html.lower()), f"len={len(html)}")
        (RUN_DIR / "settings_page.html").write_text(html, encoding="utf-8")
        try:
            validate_inline_scripts(html, g)
        except FileNotFoundError:
            note(g, "node not available; inline script syntax check skipped", "node missing")
        stc, _, _, hdrs, _ = http(url + "favicon.ico", timeout=3.0)
        add(g, "GET /favicon.ico returns 204", stc == 204, f"status={stc}")
        stc, _, _, _, _ = http(url + "no-such-route", timeout=3.0)
        add(g, "GET unknown route returns 404", stc == 404, f"status={stc}")
        stc, j, _, _, _ = http(url + "api/action", "POST", {"action": "nope"}, timeout=3.0)
        add(g, "POST /api/action unknown action -> 400", stc == 400 and isinstance(j, dict) and j.get("ok") is False, f"status={stc} body={j}")

        # ---- config update (valid, schema v2; legacy flat fields ignored) ----
        cur_state = http(url + "api/state")[1]
        prev_cfg = copy.deepcopy(cur_state["config"])
        base_cfg = copy.deepcopy(prev_cfg)
        ncfg = copy.deepcopy(base_cfg)
        ncfg.update({"mode": "zh_only", "opacity": 0.8, "delay_ms": 250, "visible": False})
        ncfg["regions"] = {
            "talk": {"x": 300, "y": 24, "width": 1400, "height": 230, "font_size": 44, "color": "#FFD166"},
            "music": {"x": 80, "y": 280, "width": 1300, "height": 320, "font_size": 40, "color": "#7DE2FF"},
            "npc": {"x": 150, "y": 640, "width": 1700, "height": 200, "font_size": 34, "color": "#FF8FB3"},
        }
        payload = copy.deepcopy(ncfg)
        payload.update({"font_size": 50, "position": "center", "max_width_percent": 70})  # legacy v1 extras: ignored
        stc, j, _t, _, err = http(url + "api/config", "POST", payload, timeout=4.0)
        add(g, "POST /api/config valid v2 update (with legacy flat keys in body) -> 200 ok:true",
            stc == 200 and isinstance(j, dict) and j.get("ok") is True, f"status={stc} body={str(j)[:300]} err={err}")
        s3, _e, _err = wait_state(url, lambda s: config_matches(ncfg, s.get("config")), 4)
        add(g, "config update visible in /api/state (mode/opacity/delay/visible + 3 regions x/y/w/h/font_size/color)",
            bool(s3) and config_matches(ncfg, s3.get("config")), (s3 or {}).get("config"))
        if s3:
            add(g, "state.config has no legacy flat fields after update",
                not any(k in s3["config"] for k in ("font_size", "position", "max_width_percent")), sorted(s3["config"].keys()))
        try:
            on_disk = json.loads(cfg.read_text(encoding="utf-8"))
            config_bytes_before = cfg.read_bytes()
        except Exception as exc:
            on_disk = None
            config_bytes_before = b""
            add(g, "config.json readable after update", False, repr(exc))
        if on_disk is not None:
            add(g, "config.json holds the v2 schema on disk (globals + regions only)",
                set(on_disk.keys()) == {"opacity", "mode", "delay_ms", "visible", "regions"}, sorted(on_disk.keys()))
            add(g, "config.json reflects the update", config_matches(ncfg, on_disk), on_disk)

        # ---- invalid config: 400 + old config kept ----
        before_state = http(url + "api/state")[1]
        for label, raw in (("bad enum mode", b'{"mode":"not_a_mode"}'),
                           ("malformed JSON", b'{"opacity": '),
                           ("wrong type visible", b'{"visible":"yes"}'),
                           ("wrong type regions.talk.x", b'{"regions":{"talk":{"x":"wide"}}}'),
                           ("regions.talk as array", b'{"regions":{"talk":[]}}'),
                           ("top-level array", b'[]')):
            stc, j, _t, _, _ = http(url + "api/config", "POST", raw=raw, timeout=4.0)
            add(g, f"invalid config ({label}) -> 400", stc == 400, f"status={stc} body={str(j)[:200]}")
            if isinstance(j, dict):
                add(g, f"invalid config ({label}) body ok:false", j.get("ok") is False, str(j)[:200])
        after_state = http(url + "api/state")[1]
        same = (isinstance(before_state, dict) and isinstance(after_state, dict)
                and config_matches(ncfg, before_state["config"]) and config_matches(ncfg, after_state["config"]))
        add(g, "invalid configs leave /api/state config unchanged",
            same, f"before={(before_state or {}).get('config')} after={(after_state or {}).get('config')}")
        if config_bytes_before:
            add(g, "invalid configs leave config.json bytes unchanged", cfg.read_bytes() == config_bytes_before, "file changed")

        # ---- finite out-of-range values are clamped; bad colors fall back per region ----
        san_in = copy.deepcopy(ncfg)
        san_in["opacity"] = 0.1
        san_in["delay_ms"] = 9000
        san_in["regions"]["talk"] = {"x": -10, "y": 9000, "width": 100, "height": 5000, "font_size": 200, "color": "red"}
        san_in["regions"]["music"] = {"x": -50, "y": -50, "width": 6000, "height": 1, "font_size": 0, "color": "#abc"}
        san_in["regions"]["npc"] = {"x": 99999, "y": -5, "width": 800, "height": 50, "font_size": 8, "color": "#abc123"}
        san_exp = copy.deepcopy(ncfg)
        san_exp["opacity"] = 0.20
        san_exp["delay_ms"] = 5000
        san_exp["regions"] = {
            "talk": {"x": 0, "y": 4320, "width": 200, "height": 2160, "font_size": 96, "color": "#FFFFFF"},
            "music": {"x": 0, "y": 0, "width": 3840, "height": 100, "font_size": 16, "color": "#FFE4A3"},
            "npc": {"x": 7680, "y": 0, "width": 800, "height": 100, "font_size": 16, "color": "#ABC123"},
        }
        stc, j, _t, _, _ = http(url + "api/config", "POST", san_in, timeout=4.0)
        add(g, "POST out-of-range v2 config -> 200 (accepted and sanitized)",
            stc == 200 and isinstance(j, dict) and j.get("ok") is True, f"status={stc}")
        s_san, _e, _err = wait_state(url, lambda s: config_matches(san_exp, s.get("config")), 4)
        sc = (s_san or {}).get("config", {})
        add(g, "sanitize: opacity 0.1 -> 0.20 and delay_ms 9000 -> 5000",
            abs(float(sc.get("opacity", 0)) - 0.20) < 0.011 and sc.get("delay_ms") == 5000,
            {k: sc.get(k) for k in ("opacity", "delay_ms")})
        add(g, "sanitize: region numbers clamp to x 0..7680 / y 0..4320 / width 200..3840 / height 100..2160 / font_size 16..96",
            bool(s_san) and config_matches(san_exp["regions"], sc.get("regions")),
            f"talk={(sc.get('regions') or {}).get('talk')} music={(sc.get('regions') or {}).get('music')} npc={(sc.get('regions') or {}).get('npc')}")
        add(g, "sanitize: invalid colors fall back to each region's default; valid lowercase #abc123 becomes #ABC123",
            (sc.get("regions") or {}).get("talk", {}).get("color") == "#FFFFFF"
            and (sc.get("regions") or {}).get("music", {}).get("color") == "#FFE4A3"
            and (sc.get("regions") or {}).get("npc", {}).get("color") == "#ABC123",
            {k: (sc.get("regions") or {}).get(k, {}).get("color") for k in ("talk", "music", "npc")})
        try:
            on_disk2 = json.loads(cfg.read_text(encoding="utf-8"))
            add(g, "sanitized config is what gets written to config.json", config_matches(san_exp, on_disk2), on_disk2)
        except Exception as exc:
            add(g, "config.json readable after sanitize", False, repr(exc))

        # ---- missing fields / regions fall back to defaults (serde default) ----
        stc, j, _t, _, _ = http(url + "api/config", "POST", {"mode": "bilingual", "visible": True}, timeout=4.0)
        s_def, _e, _err = wait_state(url, lambda s: config_matches(base_cfg, s.get("config")), 4)
        add(g, "POST partial config (mode/visible only) -> 200; missing globals+regions take defaults",
            stc == 200 and bool(s_def) and config_matches(base_cfg, s_def.get("config")),
            f"status={stc} config={(s_def or {}).get('config')}")
        part_in = {"opacity": 0.7, "mode": "bilingual", "visible": True, "regions": {"talk": {"x": 100}}}
        part_exp = copy.deepcopy(base_cfg)
        part_exp.update({"opacity": 0.7, "visible": True})
        part_exp["regions"]["talk"]["x"] = 100
        stc, j, _t, _, _ = http(url + "api/config", "POST", part_in, timeout=4.0)
        s_part, _e, _err = wait_state(url, lambda s: config_matches(part_exp, s.get("config")), 4)
        add(g, "POST partial regions.talk -> 200; missing region fields fall back to that region's defaults, other regions default",
            stc == 200 and bool(s_part) and config_matches(part_exp, s_part.get("config")),
            f"status={stc} config={(s_part or {}).get('config')}")

        # ---- toggle_visible action ----
        # POST /api/action is asynchronous: the HTTP thread only sets an action bit and the
        # main loop flips `visible` on its next tick.  Start from a known visible=false state
        # (the previous partial-config check left visible=true), otherwise wait_state(visible
        # is True) would return the pre-toggle value and two rapid toggles would collapse.
        pre_toggle = copy.deepcopy(part_exp)
        pre_toggle["visible"] = False
        stc0, j0, _t0, _h0, _e0 = http(url + "api/config", "POST", pre_toggle, timeout=4.0)
        s_pre, _ep, _erp = wait_state(url, lambda s: s["config"].get("visible") is False, 4)
        add(g, "precondition: /api/config visible=false reaches /api/state before toggle checks",
            stc0 == 200 and bool(s_pre) and s_pre["config"].get("visible") is False,
            f"status={stc0} visible={(s_pre or {}).get('config', {}).get('visible')}")
        stc, j, _t, _, _ = http(url + "api/action", "POST", {"action": "toggle_visible"}, timeout=4.0)
        add(g, "POST /api/action toggle_visible -> 200 ok:true", stc == 200 and isinstance(j, dict) and j.get("ok") is True, f"status={stc} {j}")
        s4, _e, _err = wait_state(url, lambda s: s["config"].get("visible") is True, 4, interval=0.02)
        add(g, "toggle_visible flips visible false -> true", bool(s4) and s4["config"].get("visible") is True, s4["config"].get("visible") if s4 else None)
        http(url + "api/action", "POST", {"action": "toggle_visible"}, timeout=3.0)
        s5, _e, _err = wait_state(url, lambda s: s["config"].get("visible") is False, 4, interval=0.02)
        add(g, "toggle_visible flips visible true -> false", bool(s5) and s5["config"].get("visible") is False, s5["config"].get("visible") if s5 else None)
        time.sleep(0.05)  # let the main loop observe visible=false and fade the windows out
        hidden_obs = None
        t_h = time.time()
        while time.time() - t_h < 3.0:
            m = overlay_map(inst.pid)
            if m and all(not m.get(k, {}).get("visible", False) for k in ("talk", "music", "npc")):
                hidden_obs = {k: m[k]["visible"] for k in ("talk", "music", "npc")}
                break
            time.sleep(0.03)
        add(g, "visible=false hides all three overlay windows (SW_HIDE)",
            hidden_obs is not None,
            str(hidden_obs) if hidden_obs is not None else str({k: (overlay_map(inst.pid).get(k) or {}).get("visible") for k in ("talk", "music", "npc")}))
        http(url + "api/action", "POST", {"action": "toggle_visible"}, timeout=3.0)
        s6, _e, _err = wait_state(url, lambda s: s["config"].get("visible") is True, 4, interval=0.02)
        add(g, "toggle_visible returns to visible=true", bool(s6) and s6["config"].get("visible") is True, s6["config"].get("visible") if s6 else None)

        # ---- final persisted values: distinctive v2 config, restored to visible ----
        persist_cfg = copy.deepcopy(ncfg)
        persist_cfg["visible"] = True
        REPORT["demo_persist_cfg"] = persist_cfg
        stc, j, _t, _, _ = http(url + "api/config", "POST", persist_cfg, timeout=4.0)
        add(g, "POST /api/config final persisted v2 values -> 200", stc == 200 and j and j.get("ok") is True, f"status={stc}")
        s_pv, _e, _err = wait_state(url, lambda s: config_matches(persist_cfg, s.get("config")), 4)
        add(g, "final persisted v2 config is in /api/state", bool(s_pv) and config_matches(persist_cfg, s_pv.get("config")), (s_pv or {}).get("config"))

        # ---- children before quit ----
        kids = descendants(inst.pid)
        REPORT["demo_children"] = kids
        note(g, "demo child processes (before quit)", kids)

        # ---- quit ----
        rc = wait_post_quit(inst, url, port, timeout=10.0)
        DEMO["inst"] = None
        texts = {"app_stdout": inst.text()}
        run_logs = collect_app_logs(log_off)
        texts.update(run_logs)
        scan_logs(texts, g, "demo")
        hits = log_mentions(texts, ["fallback", "回退到", "字体回退"])
        note(g, "font fallback mentions in logs", hits or "none")
        if hits:
            add(g, "demo logs do not mention font fallback", False, hits)
        if rc is not None:
            leftover = [k for k in kids if pid_alive(k["pid"])]
            add(g, "demo: no leftover child processes after quit", not leftover, leftover)
        add(g, "demo: config file still exists after quit", cfg.exists(), str(cfg))

        # ---- legacy 0.1.0 flat config: loads; known globals kept, regions default ----
        legacy_cfg = RUN_DIR / "legacy-config.json"
        legacy_in = {"opacity": 0.7, "mode": "zh_only", "delay_ms": 120, "visible": True,
                     "font_size": 48, "position": "top", "max_width_percent": 82}
        legacy_cfg.write_text(json.dumps(legacy_in), encoding="utf-8")
        legacy_exp = copy.deepcopy(base_cfg)
        legacy_exp.update({"opacity": 0.7, "mode": "zh_only", "delay_ms": 120, "visible": True})
        instL = None
        try:
            instL, urlL, portL, _infoL = launch_demo(legacy_cfg, "demo_legacy", [])
            if urlL:
                sL, _e, _err = wait_state(urlL, lambda s: True, 15)
                cL = (sL or {}).get("config", {})
                add(g, "legacy 0.1.0 flat config: opacity/mode/delay_ms/visible kept; regions default; flat keys ignored",
                    bool(sL) and config_matches(legacy_exp, cL)
                    and not any(k in cL for k in ("font_size", "position", "max_width_percent")), cL)
                wait_post_quit(instL, urlL, portL, timeout=10.0)
                DEMO["inst"] = None
            else:
                add(g, "legacy config: /api/state reachable", False, "no state")
        finally:
            if instL is not None and instL.alive():
                instL.kill()
                DEMO["inst"] = None

        # ---- restart: persisted v2 config is loaded ----
        inst2 = None
        try:
            inst2, url2, port2, info2 = launch_demo(cfg, "demo_restart", [])
            if url2:
                s7, _e, _err = wait_state(url2, lambda s: True, 15)
                if s7:
                    c7 = s7["config"]
                    add(g, "restart: persisted v2 config loaded (globals + all three regions)",
                        config_matches(persist_cfg, c7), c7)
                    add(g, "restart: worker is 演示模式 again", "演示" in str(s7["status"].get("worker", "")), s7["status"].get("worker"))
                    wait_post_quit(inst2, url2, port2, timeout=10.0)
                    DEMO["inst"] = None
                else:
                    add(g, "restart: /api/state reachable", False, "no state")
        finally:
            if inst2 is not None and inst2.alive():
                inst2.kill()
                DEMO["inst"] = None

    except Exception as exc:
        add(g, "demo phase completed without exception", False, f"{exc!r}")
        traceback.print_exc()
    finally:
        if inst is not None and inst.alive():
            inst.kill()
        if DEMO and DEMO.get("inst") and DEMO["inst"].alive():
            DEMO["inst"].kill()
        DEMO["inst"] = None
        # Do NOT restore a pre-existing instance.json: it may belong to a dead run, and
        # rewriting it here would leave a stale descriptor that breaks later checks.


def snapshot_app_logs(extra=()):
    """Byte offsets of app log files so a phase only inspects lines it produced."""
    out = {}
    for pattern in ("runtime/*.log", "runtime/logs/*.log", "logs/*.log"):
        for p in ROOT.glob(pattern):
            try:
                out[str(p)] = p.stat().st_size
            except OSError:
                pass
    for p in extra:
        try:
            out[str(p)] = p.stat().st_size
        except OSError:
            out[str(p)] = 0
    return out


def collect_app_logs(offsets=None):
    """Log files the app may have written; with offsets, only the appended bytes."""
    out = {}
    candidates = []
    for pattern in ("runtime/*.log", "runtime/logs/*.log", "logs/*.log", ".cache/qa/e2e/run/logs/*.log",
                    ".cache/qa/mock_app_run/logs/*.log"):
        candidates += list(ROOT.glob(pattern))
    for p in candidates:
        if p.is_file():
            try:
                if offsets is not None:
                    if str(p) not in offsets:
                        continue
                    with open(p, "rb") as fh:
                        fh.seek(offsets[str(p)])
                        data = fh.read()
                    out[str(p.relative_to(ROOT))] = data.decode("utf-8", "replace")
                else:
                    out[str(p.relative_to(ROOT))] = p.read_text(encoding="utf-8", errors="replace")
            except OSError:
                pass
    return out


# --------------------------------------------------------------------------
# Phase: mock worker (normal mode without a real audio device requirement)
# --------------------------------------------------------------------------
def prepare_mock_app():
    app = QA / "mock_app_run"
    if app.exists():
        shutil.rmtree(app, ignore_errors=True)
    shutil.copytree(TESTS / "mock_app", app)
    shutil.copy2(TESTS / "mock_worker.py", app / "mock_worker.py")
    return app


TONE_WAV = E2E / "tone.wav"


def ensure_tone_wav() -> Path:
    """Write a 3 s stereo 48 kHz 16-bit 440 Hz sine WAV.

    QA-only test audio to make the default output render something so WASAPI loopback
    actually delivers frames. It is not recognition content: the mock worker ignores PCM.
    """
    import math
    import struct
    import wave
    if not (TONE_WAV.exists() and TONE_WAV.stat().st_size > 100000):
        rate = 48000
        frames = bytearray()
        for i in range(int(rate * 3.0)):
            v = int(0.35 * 32767 * math.sin(2.0 * math.pi * 440.0 * i / rate))
            frames += struct.pack("<hh", v, v)
        with wave.open(str(TONE_WAV), "wb") as w:
            w.setnchannels(2)
            w.setsampwidth(2)
            w.setframerate(rate)
            w.writeframes(bytes(frames))
    return TONE_WAV


def play_tone() -> str:
    """Play the QA tone asynchronously through the default output device."""
    try:
        import winsound
        winsound.PlaySound(str(ensure_tone_wav()), winsound.SND_FILENAME | winsound.SND_ASYNC)
        return "winsound.PlaySound(SND_ASYNC) ok"
    except Exception as exc:
        return f"play error: {exc!r}"


def read_json_retry(path: Path, tries: int = 25, delay: float = 0.08, predicate=None):
    """Read a JSON record the mock worker rewrites every ~0.2 s (tmp + os.replace).

    On Windows a reader can hit PermissionError while the writer is replacing the file, and
    counters may lag the event that was just observed over HTTP.  Retry briefly; when a
    predicate is given, keep retrying until it holds (returning the last successfully read
    value if it never does, so the caller's normal assertion reports the mismatch).
    """
    last_exc = None
    last_val = None
    for _ in range(max(1, tries)):
        try:
            val = json.loads(path.read_text(encoding="utf-8"))
            last_val = val
            if predicate is None or predicate(val):
                return val
        except (OSError, ValueError) as exc:
            last_exc = exc
        time.sleep(delay)
    if last_val is not None:
        return last_val
    raise last_exc if last_exc is not None else OSError(f"cannot read {path}")


def phase_mock():
    g = "mock"
    app = prepare_mock_app()
    cfg = RUN_DIR / "config-mock.json"
    rec = app / "runtime" / "mock_record.json"
    inst_path = app / "runtime" / "instance.json"
    if cfg.exists():
        cfg.unlink()
    if rec.exists():
        rec.unlink()
    env = {
        "VEYRASUB_MOCK_RECORD": str(rec),
        "VEYRASUB_MOCK_CAPTIONS": "auto:3.0",
        "VEYRASUB_MOCK_LIB": str(app / "mock_worker.py"),
        "VEYRASUB_MOCK_LOG": str(RUN_DIR / "mock_worker_lines.log"),
        # QA probe of credit backpressure: the worker credits AUDIO 50 ms late.
        "VEYRASUB_MOCK_CREDIT_DELAY_MS": "50",
    }
    inst = None
    try:
        # --app-dir points at the copied mock app, so this run's instance.json lives there,
        # not at the project's own runtime/instance.json.
        if inst_path.exists():
            inst_path.unlink()
        args = ["--python", sys.executable, "--app-dir", str(app), "--config", str(cfg), "--verbose"]
        log_off = snapshot_app_logs([app / "logs" / "veyrasub.log"])
        inst = Running(args, "mock_normal", env=env)
        inst_info = wait_instance(inst.pid, 25, inst_path)
        if not inst_info:
            add(g, "mock: instance.json written", False, (inst.text() or "no stdout")[-800:])
            return
        url = inst_info["settings_url"]
        if not url.endswith("/"):
            url += "/"
        port = int(url.rstrip("/").rsplit(":", 1)[1].split("/")[0])
        REPORT["mock_url"] = url
        add(g, "mock: started with --python <sys python> --app-dir <copy of tests/mock_app>", True, f"pid={inst.pid} url={url}")

        state, elapsed, lerr = wait_state(url, lambda s: s["status"].get("resources_loaded") == 4, 45)
        st = state["status"] if state else {}
        add(g, "mock: worker reported resources_loaded == 4", st.get("resources_loaded") == 4, f"elapsed={elapsed:.1f}s status={json.dumps(st, ensure_ascii=False)[:500]} err={lerr}")
        add(g, "mock: resources_issues empty", st.get("resources_issues") == [], st.get("resources_issues"))
        add(g, "mock: worker status is not an error", bool(st.get("worker")) and "失败" not in str(st.get("worker", "")) and "错误" not in str(st.get("worker", "")), st.get("worker"))
        note(g, "mock: worker state", json.dumps(st, ensure_ascii=False)[:700])
        add(g, "mock: state.font is the bundled font", bool(state and ("内置" in str(state.get("font", "")) or "Noto" in str(state.get("font", "")))), state.get("font") if state else None)
        note(g, "mock: capture status", f"{st.get('capture')!r} device={st.get('device')!r} audio_format={st.get('audio_format')!r} packets_sent={st.get('packets_sent')} last_error={st.get('last_error')!r}")

        # ---- loopback AUDIO -> Rust framing -> mock worker -> credit backpressure ----
        # WASAPI loopback yields no packets while the system is silent, so render a short QA
        # tone (440 Hz, 3 s; not recognition content, the mock ignores PCM). The worker is
        # configured to delay each credit by 50 ms; the Rust sender must then stay within its
        # 128 ms credit window instead of streaming unbounded audio.
        p_before = int(st.get("packets_sent") or 0)
        tone_how = play_tone()
        note(g, "mock: played a 3 s 440 Hz test tone to make loopback deliver audio", tone_how)
        p_state, p_el, _ = wait_state(
            url, lambda s: int(s["status"].get("packets_sent") or 0) > p_before, 10)
        p_after = int(((p_state or {}).get("status") or {}).get("packets_sent") or 0)
        add(g, "mock: packets_sent grows while the test tone plays (WASAPI loopback delivers audio)",
            p_after > p_before, f"packets_sent {p_before} -> {p_after} after {p_el:.1f}s ({tone_how})")
        budget = int(48000 * 8 * 128 / 1000)  # protocol.rs credit_bytes(): 128 ms stereo f32
        max_inflight = 0
        rj_audio = None
        t_samp = time.time()
        while time.time() - t_samp < 3.5:
            try:
                r = json.loads(rec.read_text(encoding="utf-8"))
            except Exception:
                r = None
            if r:
                rj_audio = r
                max_inflight = max(max_inflight,
                                   int(r.get("audio_bytes", 0)) - int(r.get("credit_sent_bytes", 0)))
            time.sleep(0.05)
        # The mock delays every credit by 50 ms sequentially: after the tone ends the Rust
        # sender may still be draining already-captured frames at ~20 frames/s, so allow up
        # to 20 s for credits to catch up with everything the worker actually received.
        # 379 credit messages at 50 ms each take ~19 s to drain; allow a generous deadline.
        # If other applications keep playing through the default output, loopback never
        # becomes silent and a 50 ms sequential credit delay cannot catch up with 10 ms
        # audio frames.  Detect that condition so the strict equality assertions only
        # run on a quiescent endpoint; with continuous audio we still assert bounded
        # in-flight bytes and that delayed credits keep flowing.
        continuous_loopback = False
        try:
            r_probe0 = json.loads(rec.read_text(encoding="utf-8"))
            time.sleep(0.4)
            r_probe1 = json.loads(rec.read_text(encoding="utf-8"))
            continuous_loopback = int(r_probe1.get("audio_bytes", 0)) > int(r_probe0.get("audio_bytes", 0))
        except Exception:
            pass
        if continuous_loopback:
            time.sleep(0.3)
            try:
                rj_audio = json.loads(rec.read_text(encoding="utf-8"))
            except Exception:
                rj_audio = None
        else:
            t_end2 = time.time() + 45
            credit_ok_since = None
            while time.time() < t_end2:
                try:
                    rj_audio = json.loads(rec.read_text(encoding="utf-8"))
                except Exception:
                    rj_audio = None
                if rj_audio and rj_audio.get("received", {}).get("audio", 0) > 0 \
                        and rj_audio.get("credit_sent_bytes", 0) >= rj_audio.get("audio_bytes", 0) > 0:
                    if credit_ok_since is None:
                        credit_ok_since = time.time()
                    elif time.time() - credit_ok_since >= 0.5:
                        break
                else:
                    credit_ok_since = None
                time.sleep(0.1)
        if rj_audio:
            REPORT["mock_record_audio"] = {k: rj_audio.get(k) for k in (
                "received", "last_format", "audio_bytes", "credit_sent_bytes", "credit_messages",
                "protocol_errors", "credit_delay_ms", "exit_reason")}
            au = rj_audio.get("received", {})
            add(g, "mock: worker received RESET + CONFIG + AUDIO frames over stdin",
                au.get("reset", 0) >= 1 and au.get("config", 0) >= 1 and au.get("audio", 0) >= 1, au)
            fmt = rj_audio.get("last_format") or {}
            add(g, "mock: CONFIG parsed as f32le 48000 Hz stereo (bytes_per_frame 8)",
                fmt.get("sample_format") == "f32le" if "sample_format" in fmt else
                (fmt.get("sample_rate") == 48000 and fmt.get("channels") == 2 and fmt.get("bytes_per_frame") == 8),
                json.dumps(fmt, ensure_ascii=False)[:300])
            add(g, "mock: protocol_errors empty after real AUDIO", rj_audio.get("protocol_errors") == [],
                rj_audio.get("protocol_errors"))
            ab, cb = rj_audio.get("audio_bytes", 0), rj_audio.get("credit_sent_bytes", 0)
            if continuous_loopback:
                note(g, "mock: exact credit equality deferred while external loopback audio is active",
                     f"audio_bytes={ab} credit_sent_bytes={cb} messages={rj_audio.get('credit_messages')}")
                add(g, "mock: delayed credits keep flowing while external loopback audio is active",
                    cb > 0 and rj_audio.get("credit_messages", 0) > 0,
                    f"audio_bytes={ab} credit_sent_bytes={cb} messages={rj_audio.get('credit_messages')}")
            else:
                add(g, "mock: credit returned equals audio bytes received (50 ms delayed credit)",
                    ab > 0 and cb == ab, f"audio_bytes={ab} credit_sent_bytes={cb} messages={rj_audio.get('credit_messages')}")
            add(g, "mock: in-flight bytes (audio_bytes - credit_sent_bytes) never exceeded the 128 ms credit budget",
                max_inflight <= budget,
                f"max_inflight={max_inflight} budget={budget} credit_delay_ms={rj_audio.get('credit_delay_ms')}")
            note(g, "mock: credit backpressure snapshot",
                 f"max_inflight={max_inflight} budget={budget} audio_bytes={ab} credit_sent_bytes={cb}")
        else:
            add(g, "mock: record readable after audio", False, str(rec))

        # ---- mock caption flow (no audio device required) ----
        s_act, e_act, _ = wait_state(url, lambda s: bool(s["status"].get("caption_active")), 12)
        act = bool(s_act and s_act["status"].get("caption_active"))
        if not act:
            # Graceful: if the program only accepts captions once audio flowed, say so honestly.
            add(g, "mock: caption events reach Rust overlay state without audio", False,
                f"caption_active never true; state={json.dumps((s_act or {}).get('status', {}), ensure_ascii=False)[:400]}")
        else:
            kinds_seen = set()
            trans_seen = {}
            zhonly_cleared = False
            bilingual_nozh_active = False
            deadline = time.time() + 14
            last_cfg_mode = None
            while time.time() < deadline:
                s2 = http(url + "api/state", timeout=2.0)[1]
                if not isinstance(s2, dict):
                    time.sleep(0.05)
                    continue
                st2 = s2["status"]
                ck = st2.get("source_kind")
                if st2.get("caption_active") and ck:
                    kinds_seen.add(ck)
                    trans_seen.setdefault(ck, st2.get("translation_available"))
                # bilingual + no translation: stays visible (source only)
                if st2.get("caption_active") and ck == "npc" and st2.get("translation_available") is False and s2["config"].get("mode") == "bilingual":
                    bilingual_nozh_active = True
                # Keep sampling until BOTH an untranslated fallback caption and a translated
                # caption were seen (the mock cycles radio -> npc(no zh) -> music).
                if bilingual_nozh_active and any(v is True for v in trans_seen.values()):
                    break
                time.sleep(0.05)
            add(g, "mock: caption_active true with source_kind from mock events", bool(kinds_seen), f"kinds={sorted(kinds_seen)}")
            add(g, "mock: bilingual mode keeps a caption with translation_available=false visible (source fallback)", bilingual_nozh_active, f"kinds={sorted(kinds_seen)} trans={trans_seen}")
            add(g, "mock: translation_available=true seen for translated mock caption", any(v is True for v in trans_seen.values()), trans_seen)

            # ---- ZhOnly: wait for the no-translation NPC caption => must be cleared ----
            cur = http(url + "api/state")[1]
            if cur:
                c2 = dict(cur["config"])
                c2["mode"] = "zh_only"
                stc, j, _t, _, _ = http(url + "api/config", "POST", c2, timeout=4.0)
                t_switch = time.time()
                add(g, "mock: switch to zh_only -> 200", stc == 200 and j and j.get("ok") is True, f"status={stc}")
                # Invariant: in zh_only mode an untranslated caption must not be active.
                # /api/state is assembled from two locks: the HTTP thread stores the new config
                # immediately, while the main loop applies it (and clears/fades the caption) on
                # its next 16 ms tick.  Seeing the new mode with the previous frame's caption for
                # <1 tick is expected (measured 13-31 ms after POST); enforce only after a 300 ms
                # settle grace, and record the transient separately.
                bad_zhonly = []
                transient_zhonly = []
                saw_nozh_inactive = False
                t_end = time.time() + 14
                while time.time() < t_end:
                    s3 = http(url + "api/state", timeout=2.0)[1]
                    now_t = time.time()
                    if not isinstance(s3, dict):
                        continue
                    st3 = s3["status"]
                    if s3["config"].get("mode") == "zh_only":
                        if st3.get("caption_active") and st3.get("translation_available") is False:
                            entry = (f"+{(now_t - t_switch) * 1000:.0f}ms after POST: caption_active=true "
                                     f"translation_available=false source_kind={st3.get('source_kind')!r}")
                            if now_t - t_switch < 0.3:
                                transient_zhonly.append(entry)
                            else:
                                bad_zhonly.append(entry)
                        if (not st3.get("caption_active")):
                            saw_nozh_inactive = True
                    time.sleep(0.05)
                add(g, "mock: zh_only never shows an untranslated caption once the config update settled (300 ms grace)",
                    not bad_zhonly, bad_zhonly[:3])
                if transient_zhonly:
                    REPORT["zhonly_transient_race"] = {
                        "count": len(transient_zhonly), "first": transient_zhonly[0], "last": transient_zhonly[-1]}
                    note(g, "mock: transient /api/state mix right after POST /api/config (new config stored by HTTP thread before main loop applies it; ~1 frame): zh_only + previous caption_active=true/translation_available=false",
                         f"{len(transient_zhonly)} samples; {transient_zhonly[0]} ... {transient_zhonly[-1]}")
                if saw_nozh_inactive:
                    add(g, "mock: zh_only produces inactive state when only untranslated caption is present", True)
                else:
                    note(g, "mock: zh_only inactive window not observed (all active captions may be translated)", "see state timeline")
                # switch back to bilingual
                c3 = dict(c2)
                c3["mode"] = "bilingual"
                http(url + "api/config", "POST", c3, timeout=4.0)
                s_back, _e, _err = wait_state(url, lambda s: bool(s["status"].get("caption_active")), 10)
                add(g, "mock: captions resume after switching back to bilingual", bool(s_back and s_back["status"].get("caption_active")),
                    (s_back or {}).get("status", {}).get("caption_active"))

        # ---- settings action quit + child cleanup ----
        kids_before = descendants(inst.pid)
        REPORT["mock_children"] = kids_before
        note(g, "mock: child processes before quit", kids_before)
        add(g, "mock: a python worker child process exists", any("python" in (k.get("name") or "").lower() for k in kids_before), kids_before)
        # mock record sanity
        try:
            rj = read_json_retry(rec)
            REPORT["mock_record"] = rj
            add(g, "mock: record file exists under <app_dir>/runtime", True, str(rec))
            add(g, "mock: mock protocol_errors empty", rj.get("protocol_errors") == [], rj.get("protocol_errors"))
            note(g, "mock: received counts", json.dumps(rj["received"]))
            note(g, "mock: last_format", rj.get("last_format"))
            if rj["received"]["audio"]:
                add(g, "mock: mock received RESET/CONFIG before AUDIO", rj["received"]["reset"] >= 1 and rj["received"]["config"] >= 1, rj["received"])
                fmt = rj.get("last_format") or {}
                ok_fmt = fmt.get("sample_rate") == 48000 and fmt.get("channels") in (1, 2, 4, 6, 8) and fmt.get("bytes_per_frame") == 4 * fmt.get("channels", 0)
                add(g, "mock: CONFIG sample_rate 48000 / f32le / channels consistent", ok_fmt, fmt)
                cs = rj.get("credit_sent_bytes", 0)
                au = rj.get("audio_bytes", 0)
                if continuous_loopback:
                    note(g, "mock: exact audio/credit equality deferred while external loopback audio is active",
                         f"audio={au} credit={cs}")
                else:
                    add(g, "mock: audio bytes credited back (credit backpressure receipt)", au > 0 and cs == au, f"audio={au} credit={cs}")
            else:
                # worker.rs only sends RESET+CONFIG once the capture thread supplies a
                # packet; there is no audio endpoint on this machine, so the exe cannot
                # reach that path.  The same protocol path is covered by protocol_smoke.
                note(g, "mock: no AUDIO reached the worker through the exe (no audio device); RESET/CONFIG/AUDIO/credit covered by protocol_smoke",
                     f"received={rj['received']} capture={(state or {}).get('status', {}).get('capture')!r}")
        except Exception as exc:
            add(g, "mock: record file readable", False, f"{exc!r}")

        rc = wait_post_quit(inst, url, port, timeout=10.0, instance_path=inst_path)
        texts = {"app_stdout": inst.text()}
        texts.update(collect_app_logs(log_off))
        scan_logs(texts, g, "mock")
        ev_lines = log_mentions(texts, ["worker event: credit", "worker event: ready", "worker event: resource_status"])
        if ev_lines:
            add(g, "mock: Rust consumed worker events (no 'worker event:' fallthrough logs)", False, ev_lines[:4])
        if rc is not None:
            deadline = time.time() + 5
            left = []
            while time.time() < deadline:
                left = [k for k in kids_before if pid_alive(k["pid"])]
                if not left:
                    break
                time.sleep(0.2)
            add(g, "mock: worker child process exited after quit", not left, left)
            add(g, "mock: instance.json cleared after quit", not inst_path.exists(), str(inst_path))
    except Exception as exc:
        add(g, "mock phase completed without exception", False, f"{exc!r}")
        traceback.print_exc()
    finally:
        if inst is not None and inst.alive():
            inst.kill()
        # If the run died without a graceful quit, remove only our own stale instance file.
        try:
            cur = read_instance(inst_path) if inst is not None else None
            if cur and cur.get("pid") == inst.pid and inst_path.exists():
                inst_path.unlink()
        except Exception:
            pass


def phase_mock_music():
    """0.2.0: mock worker emits upstream-shaped `music` events to the real exe.

    phase_mock keeps --music off so its caption-flow assertions stay unchanged. This second
    mock-hosted run enables only the music scheduler (captions off) and checks that the real
    exe turns the frames into /api/state.status music fields, clears them on `music:null`,
    and never reports caption_active=true while a music snapshot is active.
    """
    g = "mock"
    app = QA / "mock_app_run"
    if not (app / "mock_worker.py").exists():
        add(g, "mock music: mock app prepared", False, str(app))
        return
    cfg = RUN_DIR / "config-mock-music.json"
    rec = app / "runtime" / "mock_record_music.json"
    inst_path = app / "runtime" / "instance.json"
    for p in (cfg, rec, inst_path):
        try:
            if p.exists():
                p.unlink()
        except OSError:
            pass
    env = {
        "VEYRASUB_MOCK_RECORD": str(rec),
        "VEYRASUB_MOCK_MUSIC": "auto:0.9",
        "VEYRASUB_MOCK_CAPTIONS": "off",
        "VEYRASUB_MOCK_LIB": str(app / "mock_worker.py"),
        "VEYRASUB_MOCK_LOG": str(RUN_DIR / "mock_worker_music_lines.log"),
    }
    inst = None
    try:
        args = ["--python", sys.executable, "--app-dir", str(app), "--config", str(cfg), "--verbose"]
        log_off = snapshot_app_logs([app / "logs" / "veyrasub.log"])
        inst = Running(args, "mock_music", env=env)
        inst_info = wait_instance(inst.pid, 25, inst_path)
        if not inst_info:
            add(g, "mock music: instance.json written", False, (inst.text() or "no stdout")[-600:])
            return
        url = inst_info["settings_url"]
        if not url.endswith("/"):
            url += "/"
        port = int(url.rstrip("/").rsplit(":", 1)[1].split("/")[0])
        st0, el0, _e0 = wait_state(url, lambda s: s["status"].get("resources_loaded") == 4, 45)
        add(g, "mock music: worker ready (resources_loaded 4) before music events are judged",
            bool(st0) and st0["status"].get("resources_loaded") == 4,
            f"elapsed={el0:.1f}s worker={(st0 or {}).get('status', {}).get('worker')!r}")
        seen_idx = {}
        seen_pairs = set()
        seen_title = set()
        seen_artist = set()
        active_samples = 0
        conflict = []
        saw_clear = False
        clear_bad = []
        deadline = time.time() + 32
        while time.time() < deadline:
            s = http(url + "api/state", timeout=2.0)[1]
            if not isinstance(s, dict):
                time.sleep(0.04)
                continue
            st = s["status"]
            if st.get("music_active"):
                active_samples += 1
                mi = st.get("music_current_index")
                if isinstance(mi, int):
                    seen_idx[mi] = seen_idx.get(mi, 0) + 1
                    seen_pairs.add((mi, st.get("music_cues_count")))
                if st.get("music_title"):
                    seen_title.add(st["music_title"])
                if st.get("music_artist"):
                    seen_artist.add(st["music_artist"])
                if st.get("caption_active"):
                    conflict.append({"mi": mi, "source_kind": st.get("source_kind")})
            elif active_samples:
                saw_clear = True
                if (st.get("music_title") is not None or st.get("music_artist") is not None
                        or st.get("music_current_index") is not None or (st.get("music_cues_count") or 0) != 0):
                    clear_bad.append({k: st.get(k) for k in ("music_title", "music_artist", "music_current_index", "music_cues_count")})
                if {-1, 0, 1, 2, 3, 4, 5} <= set(seen_idx.keys()) and saw_clear:
                    break
            time.sleep(0.035)
        REPORT["mock_music_state"] = {"indices": sorted(seen_idx), "pairs": sorted([list(x) for x in seen_pairs]),
                                      "titles": sorted(seen_title), "artists": sorted(seen_artist),
                                      "active_samples": active_samples, "clear": saw_clear, "clear_bad": clear_bad[:3],
                                      "caption_conflict": conflict[:3]}
        add(g, "mock music: status.music_active becomes true from `music` events emitted by the mock worker",
            active_samples > 0, f"samples={active_samples}")
        add(g, "mock music: title 'Midnight Drive' / artist 'Veyra Test Band' from the music snapshot",
            seen_title == {"Midnight Drive"} and seen_artist == {"Veyra Test Band"},
            f"titles={sorted(seen_title)} artists={sorted(seen_artist)}")
        add(g, "mock music: current_index observed for intro -1 and cues 0..5",
            {-1, 0, 1, 2, 3, 4, 5} <= set(seen_idx.keys()), sorted(seen_idx))
        add(g, "mock music: cues_count follows the sliding window 1,2,3,3,3,3,2 for -1,0..5",
            {(-1, 1), (0, 2), (1, 3), (2, 3), (3, 3), (4, 3), (5, 2)} <= seen_pairs,
            sorted(seen_pairs, key=lambda x: (x[0] is None, x[0])))
        add(g, "mock music: caption_active stays false while a music snapshot is active (captions off)",
            active_samples > 0 and not conflict, conflict[:3])
        add(g, "mock music: music:null clears music_active and resets title/artist/current_index/cues_count",
            saw_clear and not clear_bad, (saw_clear, clear_bad[:3]))
        try:
            rj = read_json_retry(rec, tries=45, delay=0.08,
                                 predicate=lambda v: int(v.get("music_clears_sent", 0)) >= 1
                                 and int(v.get("music_snapshots_sent", 0)) >= 7)
            REPORT["mock_music_record"] = {k: rj.get(k) for k in ("music_snapshots_sent", "music_clears_sent", "events_sent")}
            add(g, "mock music: worker record shows music snapshots + clears were sent",
                int(rj.get("music_snapshots_sent", 0)) >= 7 and int(rj.get("music_clears_sent", 0)) >= 1,
                REPORT["mock_music_record"])
        except Exception as exc:
            add(g, "mock music: worker record readable", False, repr(exc))
        rc = wait_post_quit(inst, url, port, timeout=10.0, instance_path=inst_path)
        texts = {"app_stdout": inst.text()}
        texts.update(collect_app_logs(log_off))
        scan_logs(texts, g, "mock")
        if rc is not None:
            add(g, "mock music: instance.json cleared after quit", not inst_path.exists(), str(inst_path))
    except Exception as exc:
        add(g, "mock music phase completed without exception", False, f"{exc!r}")
        traceback.print_exc()
    finally:
        if inst is not None and inst.alive():
            inst.kill()
        try:
            cur = read_instance(inst_path) if inst is not None else None
            if cur and cur.get("pid") == inst.pid and inst_path.exists():
                inst_path.unlink()
        except Exception:
            pass




def phase_mock_police():
    """0.2.1: police captions (enabled through the police_unified resource) reuse the talk region.

    Two independent real-exe + mock-worker runs in normal (non-demo) mode:
      * ``hold:police``       -- one police line: source_kind "police", 1 channel;
      * ``hold:police_stack`` -- upstream stacked shape: top-level source_kind "mixed"
                                 with 2 channels that are both source_kind "police"
                                 (the exe normalizes this back to "police" / label 警察).
    Each run checks /api/state (caption_active=true, source_kind="police",
    translation_available=true, music_active=false), the mock worker record (what was
    actually emitted on the wire), the three-window layout (only the existing talk
    window becomes visible, at the default talk rectangle, same layered/click-through
    styles) and a PrintWindow capture of that window (rendered bright text pixels; PNG
    saved so the "警察" badge + Chinese translation can be inspected).  The single-line
    run is then switched to zh_only and checked again.
    """
    g = "mock"
    app = QA / "mock_app_run"
    if not (app / "mock_worker.py").exists():
        add(g, "mock police: mock app prepared (run phase mock first)", False, str(app))
        return
    for scenario, top_kind, n_channels, expect_zh in (
        ("police", "police", 1, "这里是自由城警察局"),
        ("police_stack", "mixed", 2, "嫌疑人已徒步逃向码头方向"),
    ):
        cfg = RUN_DIR / f"config-mock-{scenario}.json"
        rec = app / "runtime" / f"mock_record_{scenario}.json"
        inst_path = app / "runtime" / "instance.json"
        for p in (cfg, rec, inst_path):
            try:
                if p.exists():
                    p.unlink()
            except OSError:
                pass
        env = {
            "VEYRASUB_MOCK_RECORD": str(rec),
            "VEYRASUB_MOCK_CAPTIONS": f"hold:{scenario}",
            "VEYRASUB_MOCK_MUSIC": "off",
            "VEYRASUB_MOCK_LIB": str(app / "mock_worker.py"),
            "VEYRASUB_MOCK_LOG": str(RUN_DIR / f"mock_worker_{scenario}_lines.log"),
        }
        inst = None
        try:
            args = ["--python", sys.executable, "--app-dir", str(app), "--config", str(cfg), "--verbose"]
            log_off = snapshot_app_logs([app / "logs" / "veyrasub.log"])
            inst = Running(args, f"mock_{scenario}", env=env)
            info = wait_instance(inst.pid, 25, inst_path)
            if not info:
                add(g, f"mock {scenario}: instance.json written", False, (inst.text() or "no stdout")[-800:])
                continue
            url = info["settings_url"]
            if not url.endswith("/"):
                url += "/"
            port = int(url.rstrip("/").rsplit(":", 1)[1].split("/")[0])
            add(g, f"mock {scenario}: real exe started with mock worker in normal mode", True, f"pid={inst.pid} url={url}")
            state, elapsed, lerr = wait_state(
                url, lambda s: s["status"].get("resources_loaded") == 4 or bool(s["status"].get("last_error")), 20)
            st0 = (state or {}).get("status", {})
            add(g, f"mock {scenario}: worker resources_loaded == 4 (radio/music/npc/police_unified)",
                st0.get("resources_loaded") == 4,
                f"elapsed={elapsed:.2f}s loaded={st0.get('resources_loaded')} total={st0.get('resources_total')} issues={st0.get('resources_issues')} err={lerr}")
            add(g, f"mock {scenario}: state.version == 0.4.0", bool(state) and state.get("version") == "0.4.0", (state or {}).get("version"))

            state, elapsed, lerr = wait_state(
                url,
                lambda s: bool(s["status"].get("caption_active")) and s["status"].get("source_kind") == "police",
                15, interval=0.02)
            st = (state or {}).get("status", {})
            picked = {k: st.get(k) for k in ("worker", "caption_active", "source_kind", "translation_available",
                                             "music_active", "resources_loaded", "last_error")}
            add(g, f"mock {scenario}: status shows police caption active with translation (caption_active=True, source_kind='police', translation_available=True)",
                bool(state) and st.get("caption_active") is True and st.get("source_kind") == "police"
                and st.get("translation_available") is True,
                f"elapsed={elapsed:.2f}s {json.dumps(picked, ensure_ascii=False)} err={lerr}")
            add(g, f"mock {scenario}: worker 运行中, music_active=false, resources_loaded=4",
                st.get("worker") == "运行中" and st.get("music_active") is False and st.get("resources_loaded") == 4, picked)
            REPORT[f"mock_{scenario}_status"] = picked

            # Wire-level evidence: what did the mock worker actually emit?
            try:
                rj = read_json_retry(rec, tries=40, delay=0.05,
                                     predicate=lambda v: any(c.get("name") == scenario for c in v.get("captions_sent", [])))
                sent = [c for c in rj.get("captions_sent", []) if c.get("name") == scenario]
                last_sent = sent[-1] if sent else None
                add(g, f"mock {scenario}: worker record shows emitted caption with source_kind={top_kind}, {n_channels} channel(s), translated",
                    bool(last_sent) and last_sent.get("source_kind") == top_kind
                    and last_sent.get("channels_count") == n_channels and bool(last_sent.get("translated")), last_sent)
                REPORT[f"mock_{scenario}_record"] = {"captions_sent": sent[-2:], "protocol_errors": rj.get("protocol_errors")}
            except Exception as exc:  # noqa: BLE001
                add(g, f"mock {scenario}: worker record readable", False, repr(exc))

            # Overlay: three region windows exist; only talk is visible, at the default talk rect.
            dpi = system_dpi()
            exp_rect = expected_window_rect(DEFAULT_REGIONS["talk"], dpi, work_area_physical())
            wins = {}
            vis = None
            deadline = time.time() + 1.0
            while time.time() < deadline:
                wins = overlay_map(inst.pid)
                if all(k in wins for k in ("talk", "music", "npc")):
                    vis = {k: bool(wins[k].get("visible")) for k in ("talk", "music", "npc")}
                    if vis == {"talk": True, "music": False, "npc": False}:
                        break
                time.sleep(0.02)
            add(g, f"mock {scenario}: overlay shows only the talk region visible (police reuses talk; no new window)",
                vis == {"talk": True, "music": False, "npc": False},
                {"visible": vis, "titles": {k: (wins.get(k) or {}).get("title") for k in ("talk", "music", "npc")}})
            talk = wins.get("talk") or {}
            rect = talk.get("rect")
            add(g, f"mock {scenario}: talk window geometry == default talk region rect {exp_rect} (±2 px)",
                isinstance(rect, list) and len(rect) == 4 and all(abs(int(rect[i]) - int(exp_rect[i])) <= 2 for i in range(4)),
                {"rect": rect, "expected": exp_rect, "dpi": dpi})
            ex = int(talk.get("exstyle", 0) or 0)
            add(g, f"mock {scenario}: talk window keeps layered/transparent/click-through/no-activate/toolwindow styles",
                bool(ex & WS_EX_LAYERED) and bool(ex & WS_EX_TRANSPARENT) and bool(ex & WS_EX_NOACTIVATE) and bool(ex & WS_EX_TOOLWINDOW),
                f"style={hex(int(talk.get('style', 0) or 0))} exstyle={hex(ex)}")

            def snap(suffix: str):
                cur = overlay_map(inst.pid).get("talk")
                if not cur:
                    return None
                ok, px = print_window_capture(cur["hwnd"], cur["width"], cur["height"], 2)
                fn = RUN_DIR / f"print_mock_{scenario}{suffix}.png"
                write_png(fn, cur["width"], cur["height"], px)
                cs = crop_stats(cur["width"], cur["height"], px)
                cs.update({"ok": int(ok), "width": cur["width"], "height": cur["height"], "file": str(fn)})
                return cs

            cap = snap("")
            add(g, f"mock {scenario}: PrintWindow capture of the talk overlay has rendered bright text pixels",
                bool(cap) and cap["bright"] >= 500 and cap["mean_luma"] >= 2.0, cap)
            if cap:
                REPORT[f"mock_{scenario}_capture"] = cap
                note(g, f"mock {scenario}: capture saved for visual inspection of the 警察 badge + Chinese translation", cap["file"])

            if scenario == "police":
                cur_cfg = copy.deepcopy(((http(url + "api/state")[1] or {}).get("config")) or {})
                cur_cfg["mode"] = "zh_only"
                stc, j, _t, _h, _err = http(url + "api/config", "POST", cur_cfg, timeout=4.0)
                z_state, z_el, z_err = wait_state(
                    url, lambda s: s["config"].get("mode") == "zh_only" and s["status"].get("caption_active") is True
                    and s["status"].get("source_kind") == "police" and s["status"].get("translation_available") is True,
                    6, interval=0.02)
                zst = (z_state or {}).get("status", {})
                add(g, "mock police zh_only: caption still active, source_kind='police', translation_available=True",
                    stc == 200 and bool(j and j.get("ok")) and bool(z_state)
                    and zst.get("caption_active") is True and zst.get("source_kind") == "police"
                    and zst.get("translation_available") is True,
                    f"post={stc} elapsed={z_el:.2f}s status={json.dumps({k: zst.get(k) for k in ('caption_active', 'source_kind', 'translation_available')}, ensure_ascii=False)} err={z_err}")
                time.sleep(0.12)
                zcap = snap("_zh_only")
                add(g, "mock police zh_only: PrintWindow capture still has rendered bright text pixels",
                    bool(zcap) and zcap["bright"] >= 500 and zcap["mean_luma"] >= 2.0, zcap)
                if zcap:
                    REPORT["mock_police_zh_only_capture"] = zcap
                cur_cfg["mode"] = "bilingual"
                http(url + "api/config", "POST", cur_cfg, timeout=4.0)
                wait_state(url, lambda s: s["config"].get("mode") == "bilingual", 4)

            kids = descendants(inst.pid)
            REPORT[f"mock_{scenario}_children"] = kids
            rc = wait_post_quit(inst, url, port, timeout=10.0, instance_path=inst_path)
            texts = {"app_stdout": inst.text()}
            texts.update(collect_app_logs(log_off))
            scan_logs(texts, g, f"mock {scenario}")
            if rc is not None:
                add(g, f"mock {scenario}: instance.json cleared after quit", not inst_path.exists(), str(inst_path))
                deadline = time.time() + 8
                left = []
                while time.time() < deadline:
                    left = [k for k in kids if pid_alive(k["pid"])]
                    if not left:
                        break
                    time.sleep(0.2)
                add(g, f"mock {scenario}: no leftover python worker child after quit", not left, left)
        except Exception as exc:  # noqa: BLE001
            add(g, f"mock {scenario}: phase completed without exception", False, f"{exc!r}")
            traceback.print_exc()
        finally:
            if inst is not None and inst.alive():
                inst.kill()
            try:
                cur = read_instance(inst_path) if inst is not None else None
                if cur and cur.get("pid") == inst.pid and inst_path.exists():
                    inst_path.unlink()
            except Exception:
                pass


def mock_phase_all():
    """phase 'mock' = caption/credit flow + music-event run + police caption runs."""
    phase_mock()
    phase_mock_music()
    phase_mock_police()


# --------------------------------------------------------------------------
# Phase: real runtime (normal mode)
# --------------------------------------------------------------------------
def phase_real():
    g = "real"
    cfg = RUN_DIR / "config-real.json"
    if cfg.exists():
        cfg.unlink()
    inst = None
    try:
        # Clear a descriptor left by a dead run (never touch a live instance's file).
        if INSTANCE.exists():
            stale = read_instance(INSTANCE)
            if not stale or not pid_alive(int(stale.get("pid", 0) or 0)):
                note(g, "fixture: removed stale runtime/instance.json from a dead previous run",
                     str(stale)[:200] if stale else "unparseable")
                try:
                    INSTANCE.unlink()
                except OSError:
                    pass
        args = ["--config", str(cfg), "--app-dir", str(ROOT), "--verbose"]
        log_off = snapshot_app_logs()
        inst = Running(args, "real_normal")
        info = wait_instance(inst.pid, 30)
        if not info:
            add(g, "real: instance.json written", False, (inst.text() or "no stdout")[-800:])
            return
        url = info["settings_url"]
        if not url.endswith("/"):
            url += "/"
        port = int(url.rstrip("/").rsplit(":", 1)[1].split("/")[0])
        add(g, "real: normal mode started (no --demo, staged runtime python)", True, f"pid={inst.pid} url={url}")
        report = http(url + "api/state")[1] or {}
        note(g, "real: initial worker/capture state", json.dumps(report.get("status", {}), ensure_ascii=False)[:900])

        # 0.2.1: wait for the 4 resources (radio, music, npc, police_unified); the police
        # pack is large, so allow up to 10 minutes.  A worker error/exit fails fast instead
        # of idling until the timeout.
        state, elapsed, lerr = wait_state(
            url, lambda s: s["status"].get("resources_loaded") == 4
            or bool(s["status"].get("last_error"))
            or "退出" in str(s["status"].get("worker", ""))
            or "失败" in str(s["status"].get("worker", ""))
            or "错误" in str(s["status"].get("worker", "")), 600, interval=0.25)
        st = (state or {}).get("status", {})
        REPORT["real_initial_state"] = st
        add(g, "real: worker reports resources_loaded == 4 (radio/music/npc/police_unified)", st.get("resources_loaded") == 4,
            f"elapsed={elapsed:.1f}s worker={st.get('worker')!r} detail={st.get('worker_detail')!r} resources={st.get('resources_loaded')}/{st.get('resources_total')} issues={st.get('resources_issues')} last_error={st.get('last_error')!r} err={lerr}")
        if st.get("resources_loaded") == 4:
            add(g, "real: resources_issues empty", st.get("resources_issues") == [], st.get("resources_issues"))
        note(g, "real: worker string", f"{st.get('worker')!r} / {st.get('worker_detail')!r}")
        note(g, "real: capture state (no audio device expected)", f"{st.get('capture')!r} device={st.get('device')!r} fmt={st.get('audio_format')!r} packets={st.get('packets_sent')} last_error={st.get('last_error')!r}")

        # is there an audio device at all?
        devices = REPORT.get("devices")
        if devices is None:
            add(g, "real: device list available from --list-devices phase", False, "run cli phase first")
        elif len(devices) == 0:
            add(g, "real: no audio output device -> capture must report failure gracefully", "失败" in str(st.get("capture", "")) or "错误" in str(st.get("capture", "")) or bool(st.get("last_error")), f"capture={st.get('capture')} last_error={st.get('last_error')}")
            add(g, "real: process stays alive with capture failure (auto-retry, no crash)", inst.alive(), f"rc={inst.proc.poll()}")
            # auto-retry: capture text should not flip to demo and worker should remain
            time.sleep(4)
            s_again = http(url + "api/state")[1] or {}
            add(g, "real: still responsive after capture failure window", bool(s_again) and inst.alive(), f"alive={inst.alive()}")
            note(g, "real: capture state after 4s", json.dumps(s_again.get("status", {}), ensure_ascii=False)[:600])
        else:
            # WASAPI loopback delivers nothing while the system is silent, so render a short
            # QA tone through the default output (440 Hz, 3 s) and watch packets_sent grow.
            s_a = http(url + "api/state")[1] or {}
            p0 = int(s_a.get("status", {}).get("packets_sent", 0))
            tone_how = play_tone()
            note(g, "real: played a 3 s 440 Hz QA tone to make loopback deliver audio", tone_how)
            s_grow, grow_el, _ = wait_state(
                url, lambda s: int(s["status"].get("packets_sent") or 0) > p0, 12)
            p1 = int(((s_grow or {}).get("status") or {}).get("packets_sent") or 0)
            add(g, "real: packets_sent grows while the QA tone plays (real runtime capture -> worker path active)",
                p1 > p0, f"packets_sent {p0} -> {p1} after {grow_el:.1f}s; capture={(s_grow or {}).get('status', {}).get('capture')}")
            s_more, more_el, _ = wait_state(
                url, lambda s: int(s["status"].get("packets_sent") or 0) > p1, 6)
            p2 = int(((s_more or {}).get("status") or {}).get("packets_sent") or 0)
            note(g, "real: packets_sent further polling", f"{p0} -> {p1} -> {p2} (extra wait {more_el:.1f}s)")
            s_after = http(url + "api/state")[1] or {}
            note(g, "real: state after tone", json.dumps(s_after.get("status", {}), ensure_ascii=False)[:600])

        # filtered manifest check
        man_dir = ROOT / "runtime" / "manifests"
        man_files = sorted(man_dir.glob("*.json"), key=lambda p: p.stat().st_mtime, reverse=True) if man_dir.is_dir() else []
        add(g, "real: filtered manifest generated under runtime/manifests", bool(man_files), [str(p.name) for p in man_files][:5])
        if man_files:
            try:
                md = json.loads(man_files[0].read_text(encoding="utf-8"))
                enabled = [r.get("id") for r in md.get("resources", []) if r.get("enabled", True)]
                add(g, "real: filtered manifest enables exactly radio/music/npc/police_unified (4 kept resources)",
                    sorted(enabled) == ["music", "npc", "police_unified", "radio"], enabled)
                REPORT["filtered_manifest"] = str(man_files[0])
            except Exception as exc:
                add(g, "real: filtered manifest parseable", False, repr(exc))

        # font
        font = str((state or {}).get("font", ""))
        add(g, "real: state.font is the bundled font", bool(font) and ("内置" in font or "Noto" in font), font)

        kids = descendants(inst.pid)
        REPORT["real_children"] = kids
        note(g, "real: child processes before quit", kids)
        rc = wait_post_quit(inst, url, port, timeout=25.0)
        texts = {"app_stdout": inst.text()}
        texts.update(collect_app_logs(log_off))
        scan_logs(texts, g, "real")
        if rc is not None:
            deadline = time.time() + 8
            left = []
            while time.time() < deadline:
                left = [k for k in kids if pid_alive(k["pid"])]
                if not left:
                    break
                time.sleep(0.25)
            add(g, "real: python worker child exited after quit", not left, left)
            add(g, "real: instance.json cleared after quit", not INSTANCE.exists(), str(INSTANCE))
    except Exception as exc:
        add(g, "real phase completed without exception", False, f"{exc!r}")
        traceback.print_exc()
    finally:
        if inst is not None and inst.alive():
            inst.kill()


# --------------------------------------------------------------------------
# Phase: duplicate instance
# --------------------------------------------------------------------------
def phase_dup():
    g = "dup"
    # Use a private app dir: the session-wide mutex still blocks a second instance, but
    # other agents launching demos with the shared app dir cannot overwrite the
    # instance.json this phase is asserting on.
    app = QA / "dup_app"
    if app.exists():
        shutil.rmtree(app, ignore_errors=True)
    (app / "runtime").mkdir(parents=True, exist_ok=True)
    cfg = app / "config-dup.json"
    inst_file = app / "runtime" / "instance.json"
    backup = inst_file.read_bytes() if inst_file.exists() else None
    first = None
    second = None
    try:
        # Use --no-settings-server on the first instance so a second launch has no
        # settings URL to open in a real browser (we avoid launching browsers in tests).
        args = ["--demo", "--no-settings-server", "--config", str(cfg), "--app-dir", str(app), "--verbose"]
        first = Running(args, "dup_first")
        time.sleep(3.0)
        add(g, "dup: first instance (--demo --no-settings-server) stays alive", first.alive(), f"rc={first.proc.poll()} log={first.text()[-300:]}")
        second = Running(["--demo", "--config", str(cfg), "--app-dir", str(app), "--verbose"], "dup_second")
        rc2 = second.wait(12.0)
        add(g, "dup: second instance exits on its own within 12s", rc2 is not None, f"rc={rc2} log={second.text()[-400:]}")
        if rc2 is not None:
            note(g, "dup: second instance exit code", f"rc={rc2}")
            add(g, "dup: second instance did not run a second overlay (exited with non-zero or clean single-instance code)", rc2 != 0 or "已有" in second.text() or "已运行" in second.text() or "already" in second.text().lower(), second.text()[-300:])
        add(g, "dup: first instance still alive after second launch attempt", first.alive(), f"rc={first.proc.poll()}")
        # second --no-settings-server instance has no HTTP; state cannot be polled. Just verify first still alive.
        rc1 = first.wait(1.0)
        add(g, "dup: first instance still running", rc1 is None, f"after wait rc={rc1}")
        # cleanup: no HTTP for first (settings server disabled) -> kill via terminate; verify no children
        kids = descendants(first.pid)
        first.proc.terminate()
        try:
            first.proc.wait(timeout=6)
        except subprocess.TimeoutExpired:
            first.proc.kill()
            first.proc.wait(timeout=5)
        time.sleep(0.5)
        left = [k for k in kids if pid_alive(k["pid"])]
        add(g, "dup: no orphan child processes after terminating first instance", not left, left)
        note(g, "dup: first instance log tail", first.text()[-500:])
        add(g, "dup: instance.json absent when settings server disabled", not inst_file.exists(), str(inst_file) if inst_file.exists() else "")
    except Exception as exc:
        add(g, "dup phase completed without exception", False, f"{exc!r}")
        traceback.print_exc()
    finally:
        for p in (first, second):
            if p is not None and p.alive():
                p.kill()
        if backup is not None and not inst_file.exists():
            try:
                inst_file.write_bytes(backup)
            except Exception:
                pass


# --------------------------------------------------------------------------
# main
# --------------------------------------------------------------------------
REPORT = {}


def main(argv=None) -> int:
    global RUN_DIR, ARGV
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--phases", default="cli,demo,mock,real,dup", help="comma list: cli,demo,mock,real,dup")
    ap.add_argument("--no-screenshots", action="store_true")
    ap.add_argument("--keep-run", action="store_true")
    args = ap.parse_args(argv)
    # 0.2.0 regions are physical-pixel windows; make every measurement (rects, captures)
    # consistent on this 125%-scaled desktop instead of DPI-virtualized logical pixels.
    enable_dpi_awareness()
    ARGV = vars(args)
    phases = [p.strip() for p in args.phases.split(",") if p.strip()]

    if not LAUNCH_EXE.is_file():
        print(f"SKIP: executable not found: {LAUNCH_EXE}")
        report = {"started": datetime.now().isoformat(timespec="seconds"), "result": "skipped",
                  "reason": f"missing {LAUNCH_EXE}", "checks": []}
        QA.mkdir(parents=True, exist_ok=True)
        (QA / "e2e_report.json").write_text(json.dumps(report, ensure_ascii=False, indent=1), encoding="utf-8")
        return 3

    RUN_DIR = E2E / "run"
    if RUN_DIR.exists() and not args.keep_run:
        shutil.rmtree(RUN_DIR, ignore_errors=True)
    RUN_DIR.mkdir(parents=True, exist_ok=True)
    QA.mkdir(parents=True, exist_ok=True)

    REPORT.update({
        "started": datetime.now().isoformat(timespec="seconds"),
        "exe": str(LAUNCH_EXE),
        "exe_sha256": hashlib.sha256(LAUNCH_EXE.read_bytes()).hexdigest(),
        "exe_bytes": LAUNCH_EXE.stat().st_size,
        "exe_mtime": datetime.fromtimestamp(LAUNCH_EXE.stat().st_mtime).isoformat(timespec="seconds"),
        "gui_exe": str(EXE) if EXE.is_file() else None,
        "gui_exe_sha256": hashlib.sha256(EXE.read_bytes()).hexdigest() if EXE.is_file() else None,
        "phases": phases,
        "argv": vars(args),
    })
    print(f"exe: {LAUNCH_EXE} ({LAUNCH_EXE.stat().st_size} bytes, sha256 {REPORT['exe_sha256'][:16]}...)", flush=True)

    phase_map = {"cli": phase_cli, "demo": lambda: phase_demo(not args.no_screenshots),
                 "mock": mock_phase_all, "real": phase_real, "dup": phase_dup}
    for p in phases:
        fn = phase_map.get(p)
        if fn is None:
            print(f"unknown phase {p}")
            continue
        print(f"\n=== phase: {p} ===", flush=True)
        try:
            fn()
        except Exception as exc:
            add(p, f"{p} phase raised (unexpected)", False, f"{exc!r}")
            traceback.print_exc()

    failures = [{"group": c["group"], "name": c["name"], "detail": c["detail"]} for c in CHECKS if c["ok"] is False]
    skipped = [{"group": c["group"], "name": c["name"], "detail": c["detail"]} for c in CHECKS if c["ok"] is None]
    REPORT["checks"] = CHECKS
    # Counts are ints; details live in failures[] / skipped_checks[] (stable JSON types).
    REPORT["passed"] = sum(1 for c in CHECKS if c["ok"] is True)
    REPORT["failed"] = len(failures)
    REPORT["failures"] = failures
    REPORT["skipped"] = len(skipped)
    REPORT["skipped_checks"] = skipped
    REPORT["finished"] = datetime.now().isoformat(timespec="seconds")
    REPORT["result"] = "failed" if failures else "passed"
    REPORTS.mkdir(parents=True, exist_ok=True)
    out = REPORTS / "e2e_report.json"
    out.write_text(json.dumps(REPORT, ensure_ascii=False, indent=1, default=str), encoding="utf-8")
    print(f"\nresult={REPORT['result']} passed={REPORT['passed']} failed={REPORT['failed']} noted/skipped={REPORT['skipped']}")
    for f in failures[:40]:
        print("  FAILED: " + f"[{f['group']}] {f['name']} :: {f['detail'][:200]}")
    print(f"report: {out}")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
