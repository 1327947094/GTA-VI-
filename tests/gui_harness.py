#!/usr/bin/env python3
"""Pure-Python helper library for VeyraSub 0.3.0 native GUI acceptance tests.

Only ctypes (Win32), urllib and the standard library are used, so the harness
works with a bare system Python and never imports the app's bundled runtime.

What it provides
----------------
* window discovery / geometry        find_window, wait_for_window, enum_windows, window_rect,
                                     client_rect, client_to_screen, ...
* input through PostMessage          click, drag, send_key  (+ optional real-input fallbacks)
* screenshots                         capture_window / capture_variants / save_png / image_stats
* process helpers                     process_table, descendants, pid_alive, pe_subsystem
* loopback JSON                      http_request, http_json
* GUI test API client                 read_port_file, connect_gui_api, GuiTestAPI, state_view
* GUI driver                          GuiDriver (hit lookup -> real click/drag/key)
* app lifecycle                       GuiApp (launch, wait windows, graceful exit, kill tree)
* isolated staging app_dir            build_staging, clone_runtime, default_config

Everything here treats GUI state as data.  The test author decides what passes.
"""
from __future__ import annotations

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
import urllib.error
import urllib.request
import zlib
from ctypes import wintypes
from datetime import datetime
from pathlib import Path

# ---------------------------------------------------------------------------
# Paths (project root = parent of tests/)
# ---------------------------------------------------------------------------
TESTS_DIR = Path(__file__).resolve().parent
ROOT = TESTS_DIR.parent
WORKSPACE = ROOT.parent
QA_DIR = ROOT / ".cache" / "qa" / "0.4.0"
RUN_DIR = QA_DIR / "run"
REPORTS_DIR = QA_DIR / "reports"
SCREENS_DIR = QA_DIR / "screens"
STAGING_DIR = QA_DIR / "app"
PROJECT_EXE = ROOT / "bin" / "veyrasub.exe"
PROJECT_CORE = ROOT / "bin" / "veyrasub-core.exe"
DEFAULT_MANIFEST = WORKSPACE / "data" / "GameSub" / ".distribution" / "resources.json"

MAIN_CLASS = "VeyraSubAppClass"
EDITOR_CLASS = "VeyraSubEditorClass"

EXE_NAMES = ("veyrasub.exe", "veyrasub-core.exe")
RELATED_PROCESS_NAMES = {"veyrasub.exe", "veyrasub-core.exe", "python.exe", "pythonw.exe"}
BROWSER_PROCESS_NAMES = {
    "msedge.exe", "chrome.exe", "firefox.exe", "iexplore.exe", "opera.exe",
    "brave.exe", "vivaldi.exe", "360se.exe", "360chrome.exe", "qqbrowser.exe",
    "sogouexplorer.exe", "ucbrowser.exe", "launcher.exe",
}

# ---------------------------------------------------------------------------
# 0.3.0 config defaults (mirrors src/config.rs; used for fresh fixtures)
# ---------------------------------------------------------------------------
REGION_KEYS = ("talk", "music", "npc")
_REGION_BASE = {
    "talk": {"x": 48.0, "y": 500.0, "width": 1270.0, "height": 200.0, "font_size": 32.0, "color": "#FFFFFF"},
    "music": {"x": 48.0, "y": 24.0, "width": 1270.0, "height": 300.0, "font_size": 36.0, "color": "#FFE4A3"},
    "npc": {"x": 48.0, "y": 340.0, "width": 820.0, "height": 145.0, "font_size": 30.0, "color": "#DDF4FF"},
}
_REGION_STYLE = {
    "background_color": "#0B0E17",
    "background_opacity": 0.76,
    "shadow_enabled": True,
    "shadow_color": "#000000",
    "shadow_opacity": 0.86,
    "shadow_blur": 2.0,
    "shadow_offset_x": 1.5,
    "shadow_offset_y": 2.0,
}


def default_region(key: str) -> dict:
    out = dict(_REGION_BASE[key])
    out.update(_REGION_STYLE)
    return out


def default_config() -> dict:
    return {
        "opacity": 0.94,
        "mode": "bilingual",
        "delay_ms": 0,
        "visible": True,
        "regions": {k: default_region(k) for k in REGION_KEYS},
    }


def read_json(path):
    try:
        return json.loads(Path(path).read_text(encoding="utf-8"))
    except Exception:
        return None


def write_json(path, obj):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(path.name + ".tmp")
    tmp.write_text(json.dumps(obj, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    os.replace(tmp, path)


def config_matches(expect, got) -> bool:
    """Recursive compare for config JSON: floats within 0.011, everything else exact."""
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


# ===========================================================================
# 1. Win32 bindings (ctypes)
# ===========================================================================
user32 = ctypes.WinDLL("user32", use_last_error=True)
gdi32 = ctypes.WinDLL("gdi32", use_last_error=True)
kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)

LRESULT = ctypes.c_ssize_t
WNDENUMPROC = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)


def _proto(dll, name, restype, argtypes):
    try:
        fn = getattr(dll, name)
    except AttributeError:
        return None
    fn.restype = restype
    fn.argtypes = argtypes
    return fn


# user32 -------------------------------------------------------------------
_proto(user32, "EnumWindows", wintypes.BOOL, [WNDENUMPROC, wintypes.LPARAM])
_proto(user32, "GetWindowThreadProcessId", wintypes.DWORD, [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)])
_proto(user32, "GetClassNameW", ctypes.c_int, [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int])
_proto(user32, "GetWindowTextW", ctypes.c_int, [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int])
_proto(user32, "GetWindowTextLengthW", ctypes.c_int, [wintypes.HWND])
_proto(user32, "IsWindow", wintypes.BOOL, [wintypes.HWND])
_proto(user32, "IsWindowVisible", wintypes.BOOL, [wintypes.HWND])
_proto(user32, "IsIconic", wintypes.BOOL, [wintypes.HWND])
_proto(user32, "GetWindowRect", wintypes.BOOL, [wintypes.HWND, ctypes.POINTER(wintypes.RECT)])
_proto(user32, "GetClientRect", wintypes.BOOL, [wintypes.HWND, ctypes.POINTER(wintypes.RECT)])
_proto(user32, "ClientToScreen", wintypes.BOOL, [wintypes.HWND, ctypes.POINTER(wintypes.POINT)])
_proto(user32, "ScreenToClient", wintypes.BOOL, [wintypes.HWND, ctypes.POINTER(wintypes.POINT)])
_proto(user32, "GetForegroundWindow", wintypes.HWND, [])
_proto(user32, "SetForegroundWindow", wintypes.BOOL, [wintypes.HWND])
_proto(user32, "BringWindowToTop", wintypes.BOOL, [wintypes.HWND])
_proto(user32, "ShowWindow", wintypes.BOOL, [wintypes.HWND, ctypes.c_int])
_proto(user32, "WindowFromPoint", wintypes.HWND, [wintypes.POINT])
_proto(user32, "GetAncestor", wintypes.HWND, [wintypes.HWND, wintypes.UINT])
_proto(user32, "GetWindowLongPtrW", ctypes.c_ssize_t, [wintypes.HWND, ctypes.c_int])
_proto(user32, "GetSystemMetrics", ctypes.c_int, [ctypes.c_int])
_proto(user32, "GetDC", wintypes.HDC, [wintypes.HWND])
_proto(user32, "ReleaseDC", ctypes.c_int, [wintypes.HWND, wintypes.HDC])
_proto(user32, "PrintWindow", wintypes.BOOL, [wintypes.HWND, wintypes.HDC, wintypes.UINT])
_proto(user32, "PostMessageW", wintypes.BOOL, [wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM])
_proto(user32, "MapVirtualKeyW", wintypes.UINT, [wintypes.UINT, wintypes.UINT])
_proto(user32, "SystemParametersInfoW", wintypes.BOOL, [wintypes.UINT, wintypes.UINT, ctypes.c_void_p, wintypes.UINT])
_proto(user32, "GetDpiForSystem", wintypes.UINT, [])
_proto(user32, "GetDpiForWindow", wintypes.UINT, [wintypes.HWND])
_proto(user32, "SetCursorPos", wintypes.BOOL, [ctypes.c_int, ctypes.c_int])
_proto(user32, "GetCursorPos", wintypes.BOOL, [ctypes.POINTER(wintypes.POINT)])
_proto(user32, "mouse_event", None, [wintypes.DWORD, wintypes.DWORD, wintypes.DWORD, wintypes.DWORD, ctypes.c_size_t])
_proto(user32, "keybd_event", None, [wintypes.BYTE, wintypes.BYTE, wintypes.DWORD, ctypes.c_size_t])
_proto(user32, "GetWindow", wintypes.HWND, [wintypes.HWND, wintypes.UINT])
_proto(user32, "GetWindowThreadProcessId", wintypes.DWORD, [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)])

# gdi32 --------------------------------------------------------------------
_proto(gdi32, "CreateCompatibleDC", wintypes.HDC, [wintypes.HDC])
_proto(gdi32, "CreateCompatibleBitmap", wintypes.HBITMAP, [wintypes.HDC, ctypes.c_int, ctypes.c_int])
_proto(gdi32, "SelectObject", wintypes.HGDIOBJ, [wintypes.HDC, wintypes.HGDIOBJ])
_proto(gdi32, "BitBlt", wintypes.BOOL, [wintypes.HDC, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int,
                                        wintypes.HDC, ctypes.c_int, ctypes.c_int, wintypes.DWORD])
_proto(gdi32, "DeleteObject", wintypes.BOOL, [wintypes.HGDIOBJ])
_proto(gdi32, "DeleteDC", wintypes.BOOL, [wintypes.HDC])
_proto(gdi32, "GetDIBits", ctypes.c_int, [wintypes.HDC, wintypes.HBITMAP, wintypes.UINT, wintypes.UINT,
                                          ctypes.c_void_p, ctypes.c_void_p, wintypes.UINT])

# kernel32 -----------------------------------------------------------------
_proto(kernel32, "CreateToolhelp32Snapshot", wintypes.HANDLE, [wintypes.DWORD, wintypes.DWORD])
_proto(kernel32, "CloseHandle", wintypes.BOOL, [wintypes.HANDLE])
_proto(kernel32, "OpenProcess", wintypes.HANDLE, [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD])
_proto(kernel32, "GetExitCodeProcess", wintypes.BOOL, [wintypes.HANDLE, ctypes.POINTER(wintypes.DWORD)])
_proto(kernel32, "QueryFullProcessImageNameW", wintypes.BOOL,
       [wintypes.HANDLE, wintypes.DWORD, wintypes.LPWSTR, ctypes.POINTER(wintypes.DWORD)])

GWL_STYLE, GWL_EXSTYLE = -16, -20
WS_EX_TOPMOST = 0x00000008
WS_EX_TRANSPARENT = 0x00000020
WS_EX_TOOLWINDOW = 0x00000080
WS_EX_LAYERED = 0x00080000
WS_EX_NOACTIVATE = 0x08000000
GWL_EXSTYLE_MASK = 0xFFFFFFFFFFFFFFFF


def enable_dpi_awareness() -> bool:
    """Make this test process per-monitor DPI aware (physical pixel coordinates)."""
    ok = False
    try:
        fn = user32.SetProcessDpiAwarenessContext
        fn.restype = wintypes.BOOL
        fn.argtypes = [ctypes.c_void_p]
        fn(ctypes.c_void_p(-4))  # DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2
        ok = True
    except Exception:
        pass
    if not ok:
        try:
            ctypes.windll.shcore.SetProcessDpiAwareness(2)
            ok = True
        except Exception:
            pass
    if not ok:
        try:
            user32.SetProcessDPIAware()
            ok = True
        except Exception:
            pass
    return ok


def system_dpi() -> int:
    try:
        return int(user32.GetDpiForSystem())
    except Exception:
        return 96


def screen_size():
    return int(user32.GetSystemMetrics(0)), int(user32.GetSystemMetrics(1))


def work_area_physical():
    """(left, top, right, bottom) of the primary monitor work area, physical px."""
    try:
        r = wintypes.RECT()
        if user32.SystemParametersInfoW(0x0030, 0, ctypes.byref(r), 0) and r.right > r.left and r.bottom > r.top:
            return (r.left, r.top, r.right, r.bottom)
    except Exception:
        pass
    w, h = screen_size()
    return (0, 0, w, h)


# --- window primitives -----------------------------------------------------
def _hwnd(value) -> int:
    try:
        return int(value or 0)
    except Exception:
        return 0


def is_window(hwnd) -> bool:
    return bool(hwnd) and bool(user32.IsWindow(hwnd))


def window_class(hwnd) -> str:
    buf = ctypes.create_unicode_buffer(256)
    n = user32.GetClassNameW(hwnd, buf, 256)
    return buf.value if n else ""


def window_text(hwnd) -> str:
    n = user32.GetWindowTextLengthW(hwnd)
    buf = ctypes.create_unicode_buffer(n + 2)
    user32.GetWindowTextW(hwnd, buf, n + 2)
    return buf.value


def window_rect(hwnd):
    r = wintypes.RECT()
    if not user32.GetWindowRect(hwnd, ctypes.byref(r)):
        raise OSError(f"GetWindowRect failed hwnd={hwnd} err={ctypes.get_last_error()}")
    return (int(r.left), int(r.top), int(r.right), int(r.bottom))


def client_rect(hwnd):
    r = wintypes.RECT()
    if not user32.GetClientRect(hwnd, ctypes.byref(r)):
        raise OSError(f"GetClientRect failed hwnd={hwnd} err={ctypes.get_last_error()}")
    return (int(r.left), int(r.top), int(r.right), int(r.bottom))


def client_size(hwnd):
    l, t, r, b = client_rect(hwnd)
    return (r - l, b - t)


def client_to_screen(hwnd, x: int, y: int):
    p = wintypes.POINT(int(x), int(y))
    if not user32.ClientToScreen(hwnd, ctypes.byref(p)):
        raise OSError(f"ClientToScreen failed hwnd={hwnd}")
    return (int(p.x), int(p.y))


def screen_to_client(hwnd, x: int, y: int):
    p = wintypes.POINT(int(x), int(y))
    if not user32.ScreenToClient(hwnd, ctypes.byref(p)):
        raise OSError(f"ScreenToClient failed hwnd={hwnd}")
    return (int(p.x), int(p.y))


def window_pid(hwnd) -> int:
    pid = wintypes.DWORD(0)
    user32.GetWindowThreadProcessId(hwnd, ctypes.byref(pid))
    return int(pid.value)


def window_style(hwnd) -> int:
    return int(user32.GetWindowLongPtrW(hwnd, GWL_STYLE)) & GWL_EXSTYLE_MASK


def window_exstyle(hwnd) -> int:
    return int(user32.GetWindowLongPtrW(hwnd, GWL_EXSTYLE)) & GWL_EXSTYLE_MASK


def window_info(hwnd) -> dict:
    hwnd = _hwnd(hwnd)
    if not hwnd:
        return {}
    rect = window_rect(hwnd)
    cl, ct, cr, cb = client_rect(hwnd)
    origin = None
    try:
        origin = client_to_screen(hwnd, 0, 0)
    except Exception:
        pass
    return {
        "hwnd": hwnd,
        "pid": window_pid(hwnd),
        "class": window_class(hwnd),
        "title": window_text(hwnd),
        "rect": list(rect),
        "width": rect[2] - rect[0],
        "height": rect[3] - rect[1],
        "client": [cl, ct, cr, cb],
        "client_w": cr - cl,
        "client_h": cb - ct,
        "client_origin": list(origin) if origin else None,
        "visible": bool(user32.IsWindowVisible(hwnd)),
        "iconic": bool(user32.IsIconic(hwnd)),
        "style": window_style(hwnd),
        "exstyle": window_exstyle(hwnd),
    }


def enum_windows(pid: int | None = None, visible_only: bool = False) -> list[dict]:
    """All top-level windows (optionally filtered by owning process and visibility)."""
    out: list[int] = []

    @WNDENUMPROC
    def cb(hwnd, _lparam):
        try:
            if pid is not None and window_pid(hwnd) != pid:
                return True
            if visible_only and not user32.IsWindowVisible(hwnd):
                return True
            out.append(_hwnd(hwnd))
        except Exception:
            pass
        return True

    user32.EnumWindows(cb, 0)
    return [window_info(h) for h in out if is_window(h)]


def find_window(class_name: str, pid: int | None = None, visible_only: bool = True) -> int:
    """hwnd of the first top-level window whose class matches (case-insensitive)."""
    want = class_name.lower()
    for w in enum_windows(pid=pid, visible_only=visible_only):
        if w["class"].lower() == want:
            return w["hwnd"]
    return 0


def find_windows(class_name: str, pid: int | None = None, visible_only: bool = False) -> list[int]:
    want = class_name.lower()
    return [w["hwnd"] for w in enum_windows(pid=pid, visible_only=visible_only) if w["class"].lower() == want]


def wait_for_window(class_name: str, pid: int | None = None, visible_only: bool = True,
                    timeout: float = 10.0, poll: float = 0.04) -> int:
    deadline = time.time() + timeout
    while True:
        hwnd = find_window(class_name, pid=pid, visible_only=visible_only)
        if hwnd:
            return hwnd
        if time.time() >= deadline:
            return 0
        time.sleep(poll)


def wait_window_gone(hwnd, timeout: float = 5.0, poll: float = 0.04) -> bool:
    deadline = time.time() + timeout
    while time.time() < deadline:
        if not is_window(hwnd) or not user32.IsWindowVisible(hwnd):
            return True
        time.sleep(poll)
    return not is_window(hwnd) or not user32.IsWindowVisible(hwnd)


def wait_class_gone(class_name: str, pid: int | None = None, timeout: float = 5.0, poll: float = 0.04) -> bool:
    deadline = time.time() + timeout
    while time.time() < deadline:
        if not find_window(class_name, pid=pid, visible_only=True):
            return True
        time.sleep(poll)
    return not find_window(class_name, pid=pid, visible_only=True)


def foreground_window() -> int:
    return _hwnd(user32.GetForegroundWindow())


def foreground_pid() -> int:
    hwnd = foreground_window()
    return window_pid(hwnd) if hwnd else 0


def window_from_point(x: int, y: int) -> int:
    hwnd = _hwnd(user32.WindowFromPoint(wintypes.POINT(int(x), int(y))))
    if not hwnd:
        return 0
    root = _hwnd(user32.GetAncestor(hwnd, 2))  # GA_ROOT
    return root or hwnd


def bring_to_front(hwnd) -> bool:
    """Best-effort foreground switch (only for real-input / hotkey diagnostics)."""
    try:
        if user32.IsIconic(hwnd):
            user32.ShowWindow(hwnd, 9)  # SW_RESTORE
        else:
            user32.ShowWindow(hwnd, 5)  # SW_SHOW
        user32.BringWindowToTop(hwnd)
        return bool(user32.SetForegroundWindow(hwnd))
    except Exception:
        return False


# --- PostMessage input ------------------------------------------------------
WM_MOUSEMOVE = 0x0200
WM_LBUTTONDOWN = 0x0201
WM_LBUTTONUP = 0x0202
WM_LBUTTONDBLCLK = 0x0203
WM_RBUTTONDOWN = 0x0204
WM_RBUTTONUP = 0x0205
WM_KEYDOWN = 0x0100
WM_KEYUP = 0x0101
WM_SYSKEYDOWN = 0x0104
WM_SYSKEYUP = 0x0105

MK_LBUTTON = 0x0001
MK_RBUTTON = 0x0002
MK_SHIFT = 0x0004
MK_CONTROL = 0x0008

VK = {
    "esc": 0x1B, "escape": 0x1B, "enter": 0x0D, "return": 0x0D, "tab": 0x09,
    "space": 0x20, "backspace": 0x08, "delete": 0x2E, "left": 0x25, "up": 0x26,
    "right": 0x27, "down": 0x28, "home": 0x24, "end": 0x23, "ctrl": 0x11, "alt": 0x12,
    "shift": 0x10, "o": 0x4F, "h": 0x48, "q": 0x51,
}
EXTENDED_KEYS = {0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27, 0x28, 0x2D, 0x2E}


def _lparam_xy(x: int, y: int) -> int:
    return ((int(y) & 0xFFFF) << 16) | (int(x) & 0xFFFF)


def _post(hwnd, msg: int, wparam: int, lparam: int) -> bool:
    ok = bool(user32.PostMessageW(hwnd, msg, wparam, lparam))
    return ok


def _mouse_msg(hwnd, msg: int, x: int, y: int, wparam: int) -> bool:
    return _post(hwnd, msg, wparam, _lparam_xy(x, y))


def mouse_move(hwnd, x: int, y: int, mk: int = 0) -> bool:
    return _mouse_msg(hwnd, WM_MOUSEMOVE, x, y, mk)


def click(hwnd, x: int, y: int, button: str = "left", count: int = 1, hold: float = 0.03,
          move_first: bool = True, settle: float = 0.0) -> dict:
    """Post a real click (move -> down -> up) at client coordinates."""
    x, y = int(round(x)), int(round(y))
    down, up = (WM_LBUTTONDOWN, WM_LBUTTONUP) if button == "left" else (WM_RBUTTONDOWN, WM_RBUTTONUP)
    mk = MK_LBUTTON if button == "left" else MK_RBUTTON
    posted = []
    down_posted = False
    if move_first:
        posted.append(mouse_move(hwnd, x, y, 0))
        time.sleep(0.02)
    for i in range(int(count)):
        posted.append(_mouse_msg(hwnd, down, x, y, mk))
        down_posted = down_posted or bool(posted[-1])
        time.sleep(max(0.005, hold))
        posted.append(_mouse_msg(hwnd, up, x, y, 0))
        if i + 1 < count:
            time.sleep(0.03)
    if settle:
        time.sleep(settle)
    # `dispatched` requires every message to be accepted.  A control such as "退出"
    # may destroy its window while handling WM_LBUTTONDOWN, so the following
    # mouse-up legitimately fails; `down_posted` tells the caller the press landed.
    return {"dispatched": all(posted), "down_posted": down_posted, "step_results": posted,
            "steps": len(posted), "x": x, "y": y, "count": int(count)}


def drag(hwnd, start, end, steps: int = 12, duration: float = 0.25, button: str = "left",
         hold: float = 0.03, settle: float = 0.12) -> dict:
    """Post a real drag: move -> down -> interpolated moves with MK_LBUTTON -> up."""
    sx, sy = int(round(start[0])), int(round(start[1]))
    ex, ey = int(round(end[0])), int(round(end[1]))
    steps = max(1, int(steps))
    mk = MK_LBUTTON if button == "left" else MK_RBUTTON
    down, up = (WM_LBUTTONDOWN, WM_LBUTTONUP) if button == "left" else (WM_RBUTTONDOWN, WM_RBUTTONUP)
    posted = [mouse_move(hwnd, sx, sy, 0)]
    time.sleep(0.04)
    posted.append(_mouse_msg(hwnd, down, sx, sy, mk))
    time.sleep(hold)
    dt = max(0.0, duration) / steps
    for i in range(1, steps + 1):
        t = i / steps
        x = int(round(sx + (ex - sx) * t))
        y = int(round(sy + (ey - sy) * t))
        posted.append(_mouse_msg(hwnd, WM_MOUSEMOVE, x, y, mk))
        if dt > 0:
            time.sleep(dt)
    time.sleep(hold)
    posted.append(_mouse_msg(hwnd, WM_MOUSEMOVE, ex, ey, mk))
    time.sleep(0.02)
    posted.append(_mouse_msg(hwnd, up, ex, ey, 0))
    if settle:
        time.sleep(settle)
    return {"dispatched": all(posted), "steps": len(posted), "start": [sx, sy], "end": [ex, ey]}


def _key_lparam(vk: int, up: bool = False) -> int:
    scan = 0
    try:
        scan = int(user32.MapVirtualKeyW(vk, 0)) & 0xFF
    except Exception:
        pass
    lp = 1 | (scan << 16)
    if vk in EXTENDED_KEYS:
        lp |= (1 << 24)
    if up:
        lp |= (1 << 30) | (1 << 31)
    return lp & 0xFFFFFFFF


def send_key(hwnd, key, hold: float = 0.03) -> dict:
    """Post WM_KEYDOWN + WM_KEYUP for a named key (esc/enter/tab/...) or VK int."""
    vk = VK.get(str(key).lower(), key) if not isinstance(key, int) else key
    vk = int(vk)
    down_ok = _post(hwnd, WM_KEYDOWN, vk, _key_lparam(vk, False))
    time.sleep(max(0.005, hold))
    up_ok = _post(hwnd, WM_KEYUP, vk, _key_lparam(vk, True))
    # The key-down is the action.  Editor Esc handling closes the window in
    # response to WM_KEYDOWN, so the trailing WM_KEYUP can legitimately fail
    # (same pattern as a self-closing button in click()).
    return {"dispatched": bool(down_ok), "down_posted": bool(down_ok), "up_posted": bool(up_ok), "vk": vk}


# --- optional real (system) input for hotkey/manual diagnostics -------------
_MOUSE_EVENT_LEFTDOWN, _MOUSE_EVENT_LEFTUP = 0x0002, 0x0004
_KEYEVENTF_KEYUP = 0x0002


def _vk(key) -> int:
    return int(VK[str(key).lower()]) if not isinstance(key, int) else int(key)


def system_key(key, down: bool = True, extended: bool = False) -> None:
    """keybd_event (real input) — only for hotkey tests / PostMessage diagnostics."""
    vk = _vk(key)
    flags = 0 if down else _KEYEVENTF_KEYUP
    if extended:
        flags |= 0x0001
    user32.keybd_event(vk, 0, flags, 0)


def system_hotkey(modifiers, key, hold: float = 0.04) -> None:
    mods = [_vk(m) for m in modifiers]
    for m in mods:
        system_key(m, True)
        time.sleep(0.02)
    time.sleep(0.04)
    system_key(key, True)
    time.sleep(hold)
    system_key(key, False)
    for m in reversed(mods):
        time.sleep(0.02)
        system_key(m, False)


def real_click(screen_x: int, screen_y: int, hold: float = 0.04) -> None:
    """Physical mouse click at screen coordinates (last-resort diagnostic)."""
    user32.SetCursorPos(int(screen_x), int(screen_y))
    time.sleep(0.05)
    user32.mouse_event(_MOUSE_EVENT_LEFTDOWN, 0, 0, 0, 0)
    time.sleep(hold)
    user32.mouse_event(_MOUSE_EVENT_LEFTUP, 0, 0, 0, 0)


def real_drag(start_screen, end_screen, steps: int = 16, duration: float = 0.35) -> None:
    sx, sy = int(start_screen[0]), int(start_screen[1])
    ex, ey = int(end_screen[0]), int(end_screen[1])
    user32.SetCursorPos(sx, sy)
    time.sleep(0.08)
    user32.mouse_event(_MOUSE_EVENT_LEFTDOWN, 0, 0, 0, 0)
    time.sleep(0.08)
    for i in range(1, steps + 1):
        t = i / steps
        user32.SetCursorPos(int(round(sx + (ex - sx) * t)), int(round(sy + (ey - sy) * t)))
        time.sleep(duration / steps)
    time.sleep(0.08)
    user32.mouse_event(_MOUSE_EVENT_LEFTUP, 0, 0, 0, 0)


# ===========================================================================
# 2. Screenshots and image analysis
# ===========================================================================
class BITMAPINFOHEADER(ctypes.Structure):
    _fields_ = [
        ("biSize", wintypes.DWORD), ("biWidth", wintypes.LONG), ("biHeight", wintypes.LONG),
        ("biPlanes", wintypes.WORD), ("biBitCount", wintypes.WORD), ("biCompression", wintypes.DWORD),
        ("biSizeImage", wintypes.DWORD), ("biXPelsPerMeter", wintypes.LONG), ("biYPelsPerMeter", wintypes.LONG),
        ("biClrUsed", wintypes.DWORD), ("biClrImportant", wintypes.DWORD),
    ]


class BITMAPINFO(ctypes.Structure):
    _fields_ = [("bmiHeader", BITMAPINFOHEADER), ("bmiColors", wintypes.DWORD * 3)]


def _dib_bits(memdc, hbmp, w: int, h: int):
    bi = BITMAPINFO()
    bi.bmiHeader.biSize = ctypes.sizeof(BITMAPINFOHEADER)
    bi.bmiHeader.biWidth = w
    bi.bmiHeader.biHeight = -h  # top-down
    bi.bmiHeader.biPlanes = 1
    bi.bmiHeader.biBitCount = 32
    bi.bmiHeader.biCompression = 0  # BI_RGB
    buf = ctypes.create_string_buffer(max(1, w * h * 4))
    lines = gdi32.GetDIBits(memdc, hbmp, 0, h, buf, ctypes.byref(bi), 0)
    return lines, buf


def print_window(hwnd, width: int, height: int, flag: int = 2):
    """PrintWindow(hwnd, memdc, flag) -> (ok, bgra_topdown_bytes, w, h)."""
    hdc_screen = user32.GetDC(None)
    mem = gdi32.CreateCompatibleDC(hdc_screen)
    hbmp = gdi32.CreateCompatibleBitmap(hdc_screen, width, height)
    old = gdi32.SelectObject(mem, hbmp)
    ok = 0
    lines = 0
    buf = None
    try:
        ok = int(user32.PrintWindow(hwnd, mem, flag))
        lines, buf = _dib_bits(mem, hbmp, width, height)
    finally:
        gdi32.SelectObject(mem, old)
        gdi32.DeleteObject(hbmp)
        gdi32.DeleteDC(mem)
        user32.ReleaseDC(None, hdc_screen)
    if lines != height or buf is None:
        return False, b"", width, height
    return bool(ok), bytes(buf.raw), width, height


def grab_screen(region=None):
    """GDI BitBlt of the primary screen (or a region) with CAPTUREBLT.

    region = (left, top, right, bottom) in physical pixels; clipped to the primary screen.
    Returns (w, h, bgra_topdown_bytes).
    """
    sw, sh = screen_size()
    if region is None:
        left, top, right, bottom = 0, 0, sw, sh
    else:
        left, top, right, bottom = (int(v) for v in region)
        left, top = max(0, left), max(0, top)
        right, bottom = min(sw, right), min(sh, bottom)
    w, h = right - left, bottom - top
    if w <= 0 or h <= 0:
        return 0, 0, b""
    SRCCOPY = 0x00CC0020
    CAPTUREBLT = 0x40000000
    hdc_screen = user32.GetDC(None)
    mem = gdi32.CreateCompatibleDC(hdc_screen)
    hbmp = gdi32.CreateCompatibleBitmap(hdc_screen, w, h)
    old = gdi32.SelectObject(mem, hbmp)
    ok = 0
    lines = 0
    buf = None
    try:
        ok = gdi32.BitBlt(mem, 0, 0, w, h, hdc_screen, left, top, SRCCOPY | CAPTUREBLT)
        lines, buf = _dib_bits(mem, hbmp, w, h)
    finally:
        gdi32.SelectObject(mem, old)
        gdi32.DeleteObject(hbmp)
        gdi32.DeleteDC(mem)
        user32.ReleaseDC(None, hdc_screen)
    if not ok or lines != h or buf is None:
        raise OSError(f"screen BitBlt failed ok={ok} lines={lines} region={(left, top, right, bottom)}")
    return w, h, bytes(buf.raw)


def write_png(path, width: int, height: int, bgra) -> Path:
    """Write top-down BGRA bytes as an opaque RGB PNG (pure Python)."""
    path = Path(path)
    if len(bgra) != width * height * 4:
        raise ValueError(f"pixel buffer size mismatch: {len(bgra)} != {width}*{height}*4")
    rgb = bytearray(width * height * 3)
    rgb[0::3] = bgra[2::4]
    rgb[1::3] = bgra[1::4]
    rgb[2::3] = bgra[0::4]
    stride = width * 3
    raw = bytearray()
    for y in range(height):
        raw.append(0)
        raw += rgb[y * stride:(y + 1) * stride]

    def chunk(tag: bytes, data: bytes) -> bytes:
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)

    png = b"\x89PNG\r\n\x1a\n"
    png += chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
    png += chunk(b"IDAT", zlib.compress(bytes(raw), 4))
    png += chunk(b"IEND", b"")
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(png)
    return path


def save_bgra_png(path, width: int, height: int, bgra) -> dict:
    t0 = time.time()
    write_png(path, width, height, bgra)
    return {"path": str(path), "width": width, "height": height, "bytes": Path(path).stat().st_size,
            "write_s": round(time.time() - t0, 3)}


def image_stats(width: int, height: int, bgra, max_samples: int = 250_000) -> dict:
    """Coarse statistics used to prove a capture is not blank / has brand colours."""
    n = width * height
    if n <= 0 or len(bgra) < n * 4:
        return {"width": width, "height": height, "samples": 0, "blank": True, "reason": "empty buffer"}
    step = max(1, n // max_samples)
    samples = 0
    nonblack = bright = dark = amber = 0
    luma_sum = luma_sq = 0.0
    colors = set()
    i = 0
    step4 = step * 4
    limit = n * 4
    while i < limit:
        b = bgra[i]
        g = bgra[i + 1]
        r = bgra[i + 2]
        luma = 0.114 * b + 0.587 * g + 0.299 * r
        samples += 1
        luma_sum += luma
        luma_sq += luma * luma
        if luma > 10:
            nonblack += 1
        if luma >= 180:
            bright += 1
        if luma < 70:
            dark += 1
        if r > 180 and 90 < g < 225 and b < 160 and r > g > b:
            amber += 1
        if samples <= 60_000:
            colors.add((r >> 4, g >> 4, b >> 4))
        i += step4
    samples = max(1, samples)
    mean = luma_sum / samples
    var = max(0.0, luma_sq / samples - mean * mean)
    out = {
        "width": width,
        "height": height,
        "samples": samples,
        "mean_luma": round(mean, 2),
        "luma_std": round(var ** 0.5, 2),
        "nonblack_fraction": round(nonblack / samples, 4),
        "dark_fraction": round(dark / samples, 4),
        "bright_fraction": round(bright / samples, 4),
        "amber_fraction": round(amber / samples, 4),
        "quantized_colors": len(colors),
        "sha1": hashlib.sha1(bgra).hexdigest()[:16],
    }
    out["blank"] = bool(out["nonblack_fraction"] < 0.01 or out["luma_std"] < 0.8 or out["quantized_colors"] < 3)
    return out


def diff_stats(a, b, width: int, height: int, max_samples: int = 200_000, thresh: float = 12.0) -> dict:
    """Fraction of sampled pixels whose luma changed by more than thresh."""
    if len(a) != len(b):
        raise ValueError("buffers differ in size")
    n = width * height
    if n <= 0:
        return {"fraction": 0.0, "samples": 0, "mean_abs": 0.0}
    step = max(1, n // max_samples) * 4
    samples = changed = 0
    total = 0.0
    limit = min(len(a), n * 4)
    i = 0
    while i < limit:
        db = abs(a[i] - b[i])
        dg = abs(a[i + 1] - b[i + 1])
        dr = abs(a[i + 2] - b[i + 2])
        d = 0.114 * db + 0.587 * dg + 0.299 * dr
        total += d
        samples += 1
        if d > thresh:
            changed += 1
        i += step
    samples = max(1, samples)
    return {"fraction": round(changed / samples, 4), "samples": samples, "mean_abs": round(total / samples, 2)}


def capture_printwindow(hwnd, flag: int = 2) -> dict:
    rect = window_rect(hwnd)
    w, h = rect[2] - rect[0], rect[3] - rect[1]
    ok, buf, w, h = print_window(hwnd, w, h, flag)
    info = {"method": "printwindow", "flag": flag, "window_ok": ok, "w": w, "h": h, "rect": list(rect)}
    if buf:
        info["stats"] = image_stats(w, h, buf)
        info["bgra"] = buf
    else:
        info["stats"] = {"blank": True, "reason": "no buffer"}
    return info


def capture_screen_region(rect) -> dict:
    ri = [int(v) for v in rect]
    w, h, buf = grab_screen(ri)
    info = {"method": "screen", "w": w, "h": h, "rect": ri}
    if w and h:
        info["stats"] = image_stats(w, h, buf)
        info["bgra"] = buf
    else:
        info["stats"] = {"blank": True, "reason": "empty region"}
    return info


def capture_window(hwnd, path=None, flag: int = 2, allow_fallback: bool = True) -> dict:
    """Capture a window.  PrintWindow(PW_RENDERFULLCONTENT) first, BitBlt screen region
    fallback when PrintWindow returns blank/failed.  Optionally write PNG to `path`."""
    pw = capture_printwindow(hwnd, flag=flag)
    chosen = pw
    attempts = {"printwindow": {k: v for k, v in pw.items() if k != "bgra"}}
    if (pw["stats"].get("blank", True) or not pw.get("bgra")) and allow_fallback:
        try:
            sc = capture_screen_region(pw["rect"])
            attempts["screen"] = {k: v for k, v in sc.items() if k != "bgra"}
            if not sc["stats"].get("blank", True) or not pw.get("bgra"):
                chosen = sc
        except Exception as exc:
            attempts["screen"] = {"error": repr(exc)}
    info = {k: v for k, v in chosen.items() if k != "bgra"}
    info["attempts"] = attempts
    if path is not None and chosen.get("bgra"):
        info["file"] = str(write_png(path, chosen["w"], chosen["h"], chosen["bgra"]))
        info["stats"] = chosen["stats"]
    return info


def capture_variants(hwnd, out_dir, stem: str, flag: int = 2) -> dict:
    """Save both PrintWindow and screen-region captures (for layered/transparent windows)."""
    out_dir = Path(out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    res = {}
    for method in ("printwindow", "screen"):
        try:
            info = capture_printwindow(hwnd, flag=flag) if method == "printwindow" else capture_screen_region(window_rect(hwnd))
        except Exception as exc:
            res[method] = {"error": repr(exc)}
            continue
        entry = {k: v for k, v in info.items() if k != "bgra"}
        if info.get("bgra"):
            p = out_dir / f"{stem}.{method}.png"
            write_png(p, info["w"], info["h"], info["bgra"])
            entry["file"] = str(p)
        res[method] = entry
    return res


# ===========================================================================
# 3. Processes
# ===========================================================================
class PROCESSENTRY32W(ctypes.Structure):
    _fields_ = [
        ("dwSize", wintypes.DWORD), ("cntUsage", wintypes.DWORD), ("th32ProcessID", wintypes.DWORD),
        ("th32DefaultHeapID", ctypes.c_size_t), ("th32ModuleID", wintypes.DWORD), ("cntThreads", wintypes.DWORD),
        ("th32ParentProcessID", wintypes.DWORD), ("pcPriClassBase", wintypes.LONG), ("dwFlags", wintypes.DWORD),
        ("szExeFile", wintypes.WCHAR * 260),
    ]


_proto(kernel32, "Process32FirstW", wintypes.BOOL, [wintypes.HANDLE, ctypes.POINTER(PROCESSENTRY32W)])
_proto(kernel32, "Process32NextW", wintypes.BOOL, [wintypes.HANDLE, ctypes.POINTER(PROCESSENTRY32W)])

TH32CS_SNAPPROCESS = 0x00000002


def process_table() -> list[dict]:
    snap = kernel32.CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)
    out = []
    if not snap or snap == wintypes.HANDLE(-1).value:
        return out
    try:
        entry = PROCESSENTRY32W()
        entry.dwSize = ctypes.sizeof(PROCESSENTRY32W)
        if kernel32.Process32FirstW(snap, ctypes.byref(entry)):
            while True:
                out.append({"pid": int(entry.th32ProcessID), "ppid": int(entry.th32ParentProcessID), "name": entry.szExeFile})
                if not kernel32.Process32NextW(snap, ctypes.byref(entry)):
                    break
    finally:
        kernel32.CloseHandle(snap)
    return out


def descendants(pid: int) -> list[dict]:
    """All live descendant processes of pid (BFS over the snapshot)."""
    table = process_table()
    result = []
    seen = {int(pid)}
    frontier = {int(pid)}
    while frontier:
        kids = [p for p in table if p["ppid"] in frontier and p["pid"] not in seen]
        if not kids:
            break
        for k in kids:
            seen.add(k["pid"])
            result.append(k)
        frontier = {k["pid"] for k in kids}
    return result


def related_descendants(pid: int) -> list[dict]:
    return [p for p in descendants(pid) if p["name"].lower() in RELATED_PROCESS_NAMES]


def pid_alive(pid: int) -> bool:
    if not pid:
        return False
    return any(p["pid"] == int(pid) for p in process_table())


def process_image_path(pid: int) -> str:
    """Full executable path of a live process ('' when unavailable)."""
    if not pid:
        return ""
    h = kernel32.OpenProcess(0x1000, False, int(pid))  # PROCESS_QUERY_LIMITED_INFORMATION
    if not h:
        return ""
    try:
        buf = ctypes.create_unicode_buffer(1024)
        size = wintypes.DWORD(1024)
        if kernel32.QueryFullProcessImageNameW(h, 0, buf, ctypes.byref(size)):
            return buf.value
        return ""
    finally:
        kernel32.CloseHandle(h)


def pid_exit_code(pid: int):
    h = kernel32.OpenProcess(0x1000, False, int(pid))  # PROCESS_QUERY_LIMITED_INFORMATION
    if not h:
        return None
    try:
        code = wintypes.DWORD(0)
        if kernel32.GetExitCodeProcess(h, ctypes.byref(code)):
            return int(code.value)
        return None
    finally:
        kernel32.CloseHandle(h)


def wait_pid_gone(pid: int, timeout: float = 8.0, poll: float = 0.08) -> bool:
    deadline = time.time() + timeout
    while time.time() < deadline:
        if not pid_alive(pid):
            return True
        time.sleep(poll)
    return not pid_alive(pid)


def browser_pids() -> set[int]:
    return {p["pid"] for p in process_table() if p["name"].lower() in BROWSER_PROCESS_NAMES}


def wait_until(pred, timeout: float = 5.0, interval: float = 0.05):
    """Poll pred() until truthy.  Returns (value_or_None, elapsed_seconds)."""
    t0 = time.time()
    while time.time() - t0 < timeout:
        try:
            v = pred()
        except Exception:
            v = None
        if v:
            return v, time.time() - t0
        time.sleep(interval)
    return None, time.time() - t0


def pe_subsystem(exe_path) -> int | None:
    """IMAGE_OPTIONAL_HEADER.Subsystem (2 = WINDOWS_GUI, 3 = WINDOWS_CUI)."""
    try:
        data = Path(exe_path).read_bytes()
        if data[:2] != b"MZ":
            return None
        pe = struct.unpack_from("<I", data, 0x3C)[0]
        if data[pe:pe + 4] != b"PE\x00\x00":
            return None
        return int(struct.unpack_from("<H", data, pe + 24 + 68)[0])
    except Exception:
        return None


# ===========================================================================
# 4. HTTP + GUI test API
# ===========================================================================
class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


_OPENER = urllib.request.build_opener(urllib.request.ProxyHandler({}))


def http_request(url: str, method: str = "GET", payload=None, timeout: float = 4.0,
                 raw_body: bytes | None = None, headers: dict | None = None):
    """Returns (status:int|None, parsed_json|None, text:str, headers:dict, error:str)."""
    data = None
    hdrs = {"Accept": "*/*"}
    if headers:
        hdrs.update(headers)
    if raw_body is not None:
        data = raw_body
        hdrs["Content-Type"] = "application/json"
    elif payload is not None:
        data = json.dumps(payload, ensure_ascii=False).encode("utf-8")
        hdrs["Content-Type"] = "application/json"
    req = urllib.request.Request(url, data=data, method=method, headers=hdrs)
    try:
        with _OPENER.open(req, timeout=timeout) as resp:
            body = resp.read()
            text = body.decode("utf-8", "replace")
            rh = {k.lower(): v for k, v in resp.headers.items()}
            try:
                parsed = json.loads(body) if body else None
            except ValueError:
                parsed = None
            return resp.status, parsed, text, rh, ""
    except urllib.error.HTTPError as exc:
        try:
            body = exc.read()
        except Exception:
            body = b""
        text = body.decode("utf-8", "replace")
        try:
            parsed = json.loads(body) if body else None
        except ValueError:
            parsed = None
        rh = {k.lower(): v for k, v in (exc.headers or {}).items()}
        return exc.code, parsed, text, rh, ""
    except Exception as exc:
        return None, None, "", {}, f"{type(exc).__name__}: {exc}"


def http_json(url: str, method: str = "GET", payload=None, timeout: float = 4.0, headers: dict | None = None):
    return http_request(url, method=method, payload=payload, timeout=timeout, headers=headers)


def loopback_json(port: int, path: str, method: str = "GET", payload=None, timeout: float = 4.0):
    if not path.startswith("/"):
        path = "/" + path
    return http_request(f"http://127.0.0.1:{int(port)}{path}", method=method, payload=payload, timeout=timeout)


def port_open(port: int) -> bool:
    try:
        with socket.create_connection(("127.0.0.1", int(port)), timeout=0.4):
            return True
    except OSError:
        return False


def port_file(app_dir) -> Path:
    return Path(app_dir) / "runtime" / "gui-test-port.txt"


def parse_port_text(text: str) -> int | None:
    text = (text or "").strip()
    if not text:
        return None
    try:
        obj = json.loads(text)
        if isinstance(obj, dict):
            for k in ("port", "gui_test_port", "gui_port"):
                if k in obj:
                    return int(obj[k])
        elif isinstance(obj, int):
            return obj
        elif isinstance(obj, str):
            text = obj
    except Exception:
        pass
    nums = re.findall(r"\d{2,5}", text)
    if not nums:
        return None
    port = int(nums[-1])
    if 1 <= port <= 65535:
        return port
    return None


def read_port_file(app_dir):
    """Returns (port|None, raw_text, error)."""
    p = port_file(app_dir)
    try:
        raw = p.read_text(encoding="utf-8", errors="replace")
    except Exception as exc:
        return None, "", f"read {p.name}: {exc}"
    port = parse_port_text(raw)
    if port is None:
        return None, raw, f"cannot parse port from {raw!r}"
    return port, raw, ""


def gui_state_url(port: int) -> str:
    return f"http://127.0.0.1:{int(port)}/api/gui-state"


# --- state normalization ----------------------------------------------------
STATUS_MAP = {
    "idle": "idle", "未启动": "idle", "未运行": "idle", "已停止": "idle", "stopped": "idle", "not started": "idle",
    "starting": "starting", "启动中": "starting", "启动中…": "starting", "启动中...": "starting",
    "running": "running", "运行中": "running",
    "stopping": "stopping", "停止中": "stopping", "停止中…": "stopping", "停止中...": "stopping",
    "error": "error", "出错": "error", "错误": "error", "失败": "error", "failed": "error",
}


def normalize_status(value) -> str:
    if isinstance(value, dict):
        value = value.get("state") or value.get("status") or value.get("text") or ""
    s = str(value or "").strip().lower()
    if s in STATUS_MAP:
        return STATUS_MAP[s]
    key = s.rstrip(".…· ").strip()
    if key in STATUS_MAP:
        return STATUS_MAP[key]
    for k, v in STATUS_MAP.items():
        if len(k) >= 2 and k in s:
            return v
    return s


def _as_rect(value):
    """Normalize a rect-ish value to [l,t,r,b] or None."""
    if value is None:
        return None
    if isinstance(value, dict):
        for k in ("rect", "window_rect", "bounds"):
            if k in value:
                return _as_rect(value[k])
        if all(k in value for k in ("left", "top", "right", "bottom")):
            return [int(value["left"]), int(value["top"]), int(value["right"]), int(value["bottom"])]
        if all(k in value for k in ("x", "y", "w", "h")):
            return [int(value["x"]), int(value["y"]), int(value["x"]) + int(value["w"]), int(value["y"]) + int(value["h"])]
        if all(k in value for k in ("x", "y", "width", "height")):
            return [int(value["x"]), int(value["y"]), int(value["x"]) + int(value["width"]), int(value["y"]) + int(value["height"])]
        return None
    if isinstance(value, (list, tuple)):
        if len(value) == 4:
            try:
                return [int(round(float(v))) for v in value]
            except Exception:
                return None
        if len(value) == 2:
            try:
                return [0, 0, int(round(float(value[0]))), int(round(float(value[1])))]
            except Exception:
                return None
    return None


def _as_size(value):
    """Normalize a client-size value to {'w': int, 'h': int} or None."""
    if value is None:
        return None
    if isinstance(value, dict):
        for k in ("client", "client_size", "client_rect", "rect"):
            if k in value:
                r = _as_size(value[k])
                if r:
                    return r
        if all(k in value for k in ("left", "top", "right", "bottom")):
            return {"w": int(value["right"]) - int(value["left"]), "h": int(value["bottom"]) - int(value["top"])}
        for wk, hk in (("w", "h"), ("width", "height"), ("client_w", "client_h")):
            if wk in value and hk in value:
                return {"w": int(round(float(value[wk]))), "h": int(round(float(value[hk])))}
        return None
    if isinstance(value, (list, tuple)):
        if len(value) == 2:
            return {"w": int(round(float(value[0]))), "h": int(round(float(value[1])))}
        if len(value) == 4:
            return {"w": int(round(float(value[2]))) - int(round(float(value[0]))),
                    "h": int(round(float(value[3]))) - int(round(float(value[1])))}
    return None


def _first(d: dict, keys):
    for k in keys:
        if k in d and d[k] is not None:
            return d[k]
    return None


def state_view(raw) -> dict:
    """Flatten the /api/gui-state snapshot (tolerant to reasonable field renames)."""
    if not isinstance(raw, dict):
        return {"raw": raw, "status": "", "backend_url": None, "backend_pid": None, "editor_rect": None,
                "main_rect": None, "main_client": None, "dpi_scale": None, "devices": [],
                "selected_device": None, "selected_device_name": None, "config": None, "draft": None,
                "last_error": None, "hits": []}
    pid = raw.get("gui_pid", raw.get("pid"))
    backend = raw.get("backend")
    backend_url = raw.get("backend_url")
    backend_pid = raw.get("backend_pid", raw.get("core_pid"))
    if isinstance(backend, dict):
        backend_url = backend_url or backend.get("url") or backend.get("base_url")
        backend_pid = backend_pid if backend_pid is not None else backend.get("pid")
    elif isinstance(backend, str) and not backend_url:
        backend_url = backend
    status = raw.get("status")
    if isinstance(status, dict):
        status_obj = status
        status_text = status.get("state") or status.get("status") or status.get("text")
    else:
        status_obj = None
        status_text = status
    main = raw.get("main_window", raw.get("main"))
    main_rect = _as_rect(_first(raw, ("main_window_rect", "main_rect", "window_rect")))
    if main_rect is None and isinstance(main, dict):
        main_rect = _as_rect(_first(main, ("rect", "window_rect", "bounds")))
    main_client = _as_size(_first(raw, ("main_window_client_size", "main_window_client", "main_client", "client_size")))
    if main_client is None and isinstance(main, dict):
        main_client = _as_size(_first(main, ("client", "client_size", "client_rect")))
        if main_client is None:
            main_client = _as_size(main)
    editor_raw = _first(raw, ("editor_rect", "editor_window_rect", "editor_window", "editor"))
    if isinstance(editor_raw, bool):
        editor_raw = None
    editor_rect = _as_rect(editor_raw) if editor_raw is not None else None
    editor_hwnd = _first(raw, ("editor_hwnd",))
    if isinstance(editor_raw, dict):
        editor_hwnd = editor_hwnd if editor_hwnd is not None else editor_raw.get("hwnd")
    try:
        dpi_scale = raw.get("dpi_scale")
        if dpi_scale is None:
            dpi_scale = raw.get("scale")
        if dpi_scale is None and raw.get("dpi"):
            dpi_scale = float(raw["dpi"]) / 96.0
        dpi_scale = float(dpi_scale) if dpi_scale is not None else None
    except Exception:
        dpi_scale = None
    hits_raw = raw.get("hits")
    hits = []
    if isinstance(hits_raw, list):
        for h in hits_raw:
            if isinstance(h, dict):
                hits.append(h)
    devices = raw.get("devices") if isinstance(raw.get("devices"), list) else []
    selected = raw.get("selected_device", raw.get("selected_device_id", raw.get("device")))
    if selected is None and isinstance(raw.get("ui_state"), dict):
        selected = raw["ui_state"].get("device_id") or raw["ui_state"].get("selected_device")
    selected_name = raw.get("selected_device_name")
    if selected_name is None and isinstance(raw.get("ui_state"), dict):
        selected_name = raw["ui_state"].get("device_name") or raw["ui_state"].get("selected_device_name")
    config = raw.get("config")
    if isinstance(config, dict) and isinstance(config.get("regions"), dict):
        cfg = config
    else:
        cfg = None
    draft = _first(raw, ("draft", "working_config", "working_copy", "editor_config", "config_draft"))
    if not isinstance(draft, dict) or not isinstance(draft.get("regions"), dict):
        draft = None
    return {
        "raw": raw,
        "pid": pid,
        "status": normalize_status(status_text),
        "status_raw": status_text,
        "status_obj": status_obj,
        "backend_url": backend_url,
        "backend_pid": backend_pid if backend_pid is not None else None,
        "editor_rect": editor_rect,
        "editor_hwnd": editor_hwnd,
        "main_rect": main_rect,
        "main_client": main_client,
        "dpi_scale": dpi_scale,
        "devices": devices,
        "selected_device": selected,
        "selected_device_name": selected_name,
        "config": cfg,
        "draft": draft,
        "last_error": raw.get("last_error"),
        "resources_loaded": raw.get("resources_loaded"),
        "resources_total": raw.get("resources_total"),
        "hits": hits,
        "editor_open": bool(raw.get("editor_open")) if "editor_open" in raw else editor_rect is not None,
        "main_hwnd": raw.get("main_hwnd") or (main.get("hwnd") if isinstance(main, dict) else None),
    }


def _state_pid(raw):
    if not isinstance(raw, dict):
        return None
    v = raw.get("gui_pid", raw.get("pid"))
    try:
        return int(v) if v is not None else None
    except Exception:
        return None


def connect_gui_api(app_dir, gui_pid: int | None = None, timeout: float = 25.0, poll: float = 0.06):
    """Wait for <app_dir>/runtime/gui-test-port.txt and a responding /api/gui-state.

    Returns (GuiTestAPI | None, first_state_raw | None, error_str).
    """
    t0 = time.time()
    path = port_file(app_dir)
    last_err = f"port file not found: {path}"
    deadline = t0 + timeout
    while time.time() < deadline:
        port = None
        if path.exists():
            port, raw_text, err = read_port_file(app_dir)
            if port is None:
                last_err = err
            else:
                status, obj, text, _hdrs, herr = http_json(gui_state_url(port), timeout=1.2)
                if status == 200 and isinstance(obj, dict):
                    spid = _state_pid(obj)
                    if gui_pid is None or spid is None or spid == int(gui_pid):
                        api = GuiTestAPI(port, app_dir)
                        api.last_state = obj
                        return api, obj, ""
                    last_err = f"state pid {spid} != launched gui pid {gui_pid}"
                else:
                    last_err = herr or f"GET /api/gui-state -> {status}: {text[:160]}"
        if gui_pid is not None and not pid_alive(gui_pid):
            return None, None, f"GUI process {gui_pid} exited before test API became ready ({last_err})"
        time.sleep(poll)
    return None, None, f"timeout {timeout:.1f}s waiting for gui test API: {last_err}"


class GuiTestAPI:
    """Client for the GUI's loopback test API (VEYRASUB_GUI_TEST=1 only)."""

    def __init__(self, port: int, app_dir=None):
        self.port = int(port)
        self.base = f"http://127.0.0.1:{self.port}"
        self.app_dir = Path(app_dir) if app_dir else None
        self.last_state = None
        self.last_error = ""

    def get_state(self, timeout: float = 1.5):
        """Returns (raw_state | None, error)."""
        status, obj, text, _hdrs, err = http_json(self.base + "/api/gui-state", timeout=timeout,
                                                    headers={"Cache-Control": "no-cache"})
        if status == 200 and isinstance(obj, dict):
            self.last_state = obj
            return obj, ""
        e = err or f"GET /api/gui-state -> {status}: {text[:200]}"
        self.last_error = e
        return None, e

    def view(self, timeout: float = 1.5):
        raw, err = self.get_state(timeout=timeout)
        return (state_view(raw) if raw is not None else None), err

    def wait_state(self, pred, timeout: float = 8.0, interval: float = 0.05, desc: str = ""):
        """Poll until pred(raw_state) is truthy.  Returns (matched_state|None, elapsed, last_error).

        The last observed state is available as self.last_state even on timeout.
        """
        t0 = time.time()
        last_err = ""
        while True:
            raw, err = self.get_state()
            if raw is None:
                last_err = err
            else:
                try:
                    if pred(raw):
                        return raw, time.time() - t0, ""
                except Exception as exc:
                    last_err = f"predicate error: {exc!r}"
            if time.time() - t0 >= timeout:
                return None, time.time() - t0, last_err or f"predicate never true ({desc})" if desc else (last_err or "predicate never true")
            time.sleep(interval)

    def wait_view(self, pred, timeout: float = 8.0, interval: float = 0.05, desc: str = ""):
        """Like wait_state but pred receives the normalized state_view dict."""
        return self.wait_state(lambda raw: pred(state_view(raw)), timeout=timeout, interval=interval, desc=desc)

    # convenience wrappers ---------------------------------------------------
    def hits(self, window: str | None = None, state=None, view=None) -> list[dict]:
        sv = view if view is not None else state_view(state if state is not None else self.last_state)
        out = []
        for h in sv.get("hits", []):
            if window is not None:
                hw = h.get("window")
                if hw is not None and str(hw).lower() != window:
                    continue
            out.append(h)
        return out


# --- hit matching -----------------------------------------------------------
def _hit_id(hit) -> str:
    return str(hit.get("id", ""))


def _hit_matches_dict(hit: dict, spec: dict, window: str | None = None) -> bool:
    if not isinstance(hit, dict):
        return False
    win = spec.get("window", window)
    if win is not None:
        hw = hit.get("window")
        if hw is not None and str(hw).lower() != str(win).lower():
            return False
    hid = _hit_id(hit)
    if "id" in spec:
        want = spec["id"] if isinstance(spec["id"], (list, tuple, set)) else [spec["id"]]
        if hid not in [str(x) for x in want]:
            return False
    if "ids" in spec:
        if hid not in [str(x) for x in spec["ids"]]:
            return False
    if "contains" in spec:
        c = spec["contains"]
        cs = [c] if isinstance(c, str) else list(c)
        if not any(str(x) in hid for x in cs):
            return False
    if "id_contains" in spec:
        c = spec["id_contains"]
        cs = [c] if isinstance(c, str) else list(c)
        if not any(str(x) in hid for x in cs):
            return False
    if "id_suffix" in spec:
        c = spec["id_suffix"]
        cs = [c] if isinstance(c, str) else list(c)
        if not any(hid.endswith(str(x)) for x in cs):
            return False
    if "region" in spec:
        region = str(spec["region"])
        if hit.get("region") is not None:
            if str(hit.get("region")) != region:
                return False
        elif f".{region}." not in f".{hid}.":
            return False
    if "kind" in spec and str(hit.get("kind", "")).lower() != str(spec["kind"]).lower():
        return False
    if "label_contains" in spec:
        label = str(hit.get("label") or hit.get("text") or "")
        c = spec["label_contains"]
        cs = [c] if isinstance(c, str) else list(c)
        if not any(str(x) in label for x in cs):
            return False
    if "color" in spec:
        if str(hit.get("color", "")).upper() != str(spec["color"]).upper():
            return False
    if "on" in spec and hit.get("on") is not None and bool(hit.get("on")) != bool(spec["on"]):
        return False
    if "where" in spec and not spec["where"](hit):
        return False
    if "not" in spec and _hit_matches_dict(hit, spec["not"], window=window):
        return False
    return True


def hit_candidates(hits: list[dict], target, window: str | None = None):
    """Return matching hits ordered best-first.

    target: str id (exact first, then substring), list/tuple of candidate ids, callable(hit),
            or dict spec (see _hit_matches_dict).
    """
    pool = []
    for h in hits:
        if not isinstance(h, dict):
            continue
        if window is not None:
            hw = h.get("window")
            if hw is not None and str(hw).lower() != window.lower():
                continue
        pool.append(h)
    if callable(target):
        return [h for h in pool if target(h)]
    if isinstance(target, dict):
        spec = dict(target)
        if window is not None and "window" not in spec:
            spec["window"] = window
        return [h for h in pool if _hit_matches_dict(h, spec, window=window)]
    cands = [target] if isinstance(target, str) else [str(x) for x in target]
    # pass 1: exact id, in candidate order
    for c in cands:
        exact = [h for h in pool if _hit_id(h) == c]
        if exact:
            return exact
    # pass 2: substring, in candidate order (shortest id = most specific)
    for c in cands:
        sub = [h for h in pool if c in _hit_id(h)]
        if sub:
            sub.sort(key=lambda h: (len(_hit_id(h)), _hit_id(h)))
            return sub
    return []


def hit_center(hit: dict):
    x = float(hit.get("x", 0)) + float(hit.get("w", 0)) / 2.0
    y = float(hit.get("y", 0)) + float(hit.get("h", 0)) / 2.0
    return (int(round(x)), int(round(y)))


def hit_problem(hit: dict) -> str:
    """Sanity-check a hit rectangle/coordinates; returns '' when usable."""
    if not isinstance(hit, dict):
        return "not a dict"
    for k in ("x", "y", "w", "h"):
        if k not in hit:
            return f"missing {k}"
        if isinstance(hit[k], bool) or not isinstance(hit[k], (int, float)):
            return f"{k} is not numeric: {hit[k]!r}"
    if float(hit["w"]) <= 0 or float(hit["h"]) <= 0:
        return f"non-positive size {hit['w']}x{hit['h']}"
    return ""


# ===========================================================================
# 5. GUI process + driver
# ===========================================================================
def build_gui_env(extra: dict | None = None, restrict_path: bool = True) -> dict:
    """Child environment: test API on, browser opens forbidden, mock vars stripped."""
    env = {}
    for k, v in os.environ.items():
        ku = k.upper()
        if ku.startswith("VEYRASUB_MOCK_") or ku in ("VEYRASUB_NO_BROWSER", "VEYRASUB_GUI_TEST"):
            continue
        env[k] = v
    if restrict_path:
        sysroot = os.environ.get("SystemRoot", r"C:\Windows")
        env["PATH"] = os.path.join(sysroot, "System32")
    env["VEYRASUB_GUI_TEST"] = "1"
    env["VEYRASUB_NO_BROWSER"] = "1"
    for k, v in (extra or {}).items():
        if v is None:
            env.pop(k, None)
        else:
            env[str(k)] = str(v)
    return env


class GuiApp:
    """One launched veyrasub.exe GUI process with log capture and cleanup helpers."""

    def __init__(self, exe, args=(), name: str = "gui", cwd=None, env: dict | None = None,
                 restrict_path: bool = True, log_dir=None):
        self.exe = Path(exe)
        self.args = [str(a) for a in args]
        self.name = name
        self.cwd = str(cwd) if cwd else str(self.exe.parent)
        self.extra_env = dict(env or {})
        self.restrict_path = restrict_path
        log_dir = Path(log_dir) if log_dir else RUN_DIR / "logs"
        self.log_path = log_dir / f"{name}.log"
        self.log_dir = log_dir
        self.proc: subprocess.Popen | None = None
        self.pid: int | None = None
        self._log = None
        self.started_at: float | None = None
        self.rc = None

    @property
    def argv(self):
        return [str(self.exe)] + self.args

    def start(self):
        self.log_dir.mkdir(parents=True, exist_ok=True)
        self._log = open(self.log_path, "wb")
        env = build_gui_env(self.extra_env, restrict_path=self.restrict_path)
        self.started_at = time.time()
        self.proc = subprocess.Popen(
            self.argv, cwd=self.cwd, env=env, stdin=subprocess.DEVNULL,
            stdout=self._log, stderr=subprocess.STDOUT, creationflags=0x08000000,  # CREATE_NO_WINDOW
        )
        self.pid = self.proc.pid
        return self.pid

    # --- lifecycle ---------------------------------------------------------
    def poll(self):
        if self.proc is None:
            return None
        rc = self.proc.poll()
        if rc is not None:
            self.rc = rc
        return rc

    def alive(self) -> bool:
        return self.proc is not None and self.proc.poll() is None

    def wait(self, timeout: float):
        if self.proc is None:
            return None
        try:
            rc = self.proc.wait(timeout=timeout)
            self.rc = rc
            return rc
        except subprocess.TimeoutExpired:
            return None

    def wait_main_window(self, timeout: float = 15.0, class_name: str = MAIN_CLASS) -> int:
        if self.pid is None:
            return 0
        return wait_for_window(class_name, pid=self.pid, visible_only=True, timeout=timeout)

    def wait_editor_window(self, timeout: float = 8.0, class_name: str = EDITOR_CLASS) -> int:
        if self.pid is None:
            return 0
        return wait_for_window(class_name, pid=self.pid, visible_only=True, timeout=timeout)

    def descendants(self) -> list[dict]:
        return descendants(self.pid) if self.pid else []

    def related_descendants(self) -> list[dict]:
        return related_descendants(self.pid) if self.pid else []

    def wait_no_related_descendants(self, timeout: float = 8.0, poll: float = 0.08) -> bool:
        ok, _ = wait_until(lambda: not related_descendants(self.pid), timeout=timeout, interval=poll)
        return bool(ok)

    def text(self) -> str:
        try:
            if self._log is not None:
                self._log.flush()
        except Exception:
            pass
        try:
            return self.log_path.read_text(encoding="utf-8", errors="replace")
        except OSError:
            return ""

    def log_tail(self, limit: int = 4000) -> str:
        return self.text()[-limit:]

    def kill_tree(self, reason: str = "cleanup"):
        """Force-kill this GUI process and its whole process tree (test cleanup)."""
        try:
            if self.proc is not None and self.proc.poll() is None:
                subprocess.run(["taskkill", "/PID", str(self.pid), "/T", "/F"],
                               capture_output=True, timeout=20, creationflags=0x08000000)
                try:
                    self.proc.wait(timeout=6)
                except subprocess.TimeoutExpired:
                    self.proc.kill()
                    try:
                        self.proc.wait(timeout=3)
                    except Exception:
                        pass
            self.rc = self.proc.poll() if self.proc is not None else self.rc
        except Exception:
            pass

    def close(self):
        try:
            if self._log is not None:
                self._log.close()
        except Exception:
            pass
        self._log = None

    def dispose(self, timeout: float = 8.0):
        """Graceful wait, then force-kill and close the log (safe in finally blocks)."""
        if self.alive():
            self.wait(timeout)
        if self.alive():
            self.kill_tree()
        self.close()


class GuiDriver:
    """High-level access: state -> hit -> PostMessage click/drag/key on the right window."""

    def __init__(self, api: GuiTestAPI, gui_pid: int, app: GuiApp | None = None,
                 main_class: str = MAIN_CLASS, editor_class: str = EDITOR_CLASS):
        self.api = api
        self.pid = int(gui_pid)
        self.app = app
        self.main_class = main_class
        self.editor_class = editor_class
        self._main = 0
        self._editor = 0
        self.last_error = ""

    # --- windows -----------------------------------------------------------
    def refresh_handles(self):
        self._main = find_window(self.main_class, pid=self.pid, visible_only=True)
        self._editor = find_window(self.editor_class, pid=self.pid, visible_only=True)
        return self._main, self._editor

    def main_hwnd(self) -> int:
        if self._main and is_window(self._main) and user32.IsWindowVisible(self._main):
            return self._main
        self._main = find_window(self.main_class, pid=self.pid, visible_only=True)
        return self._main

    def editor_hwnd(self) -> int:
        if self._editor and is_window(self._editor) and user32.IsWindowVisible(self._editor):
            return self._editor
        self._editor = find_window(self.editor_class, pid=self.pid, visible_only=True)
        return self._editor

    def hwnd_for(self, window: str) -> int:
        return self.main_hwnd() if window == "main" else self.editor_hwnd()

    # --- state -------------------------------------------------------------
    def state(self, timeout: float = 1.5):
        return self.api.get_state(timeout=timeout)

    def view(self, timeout: float = 1.5):
        return self.api.view(timeout=timeout)

    def wait_view(self, pred, timeout: float = 8.0, interval: float = 0.05, desc: str = ""):
        return self.api.wait_view(pred, timeout=timeout, interval=interval, desc=desc)

    def wait_hit(self, target, window: str | None = None, timeout: float = 4.0, interval: float = 0.05):
        """Wait until the target hit appears in a fresh snapshot.  Returns (hit|None, view|None)."""
        t0 = time.time()
        last_view = None
        while True:
            raw, err = self.api.get_state()
            if raw is not None:
                last_view = state_view(raw)
                cs = hit_candidates(last_view["hits"], target, window=window)
                if cs:
                    return cs[0], last_view
            if time.time() - t0 >= timeout:
                self.last_error = ((err + "; ") if err else "") + f"hit not found: {target!r} window={window} ({desc_hit(last_view)})"
                return None, last_view
            time.sleep(interval)

    def wait_hit_gone(self, target, window: str | None = None, timeout: float = 3.0, interval: float = 0.05):
        t0 = time.time()
        while True:
            raw, _err = self.api.get_state()
            if raw is not None:
                v = state_view(raw)
                if not hit_candidates(v["hits"], target, window=window):
                    return True
            if time.time() - t0 >= timeout:
                return False
            time.sleep(interval)

    # --- actions -----------------------------------------------------------
    def click_hit(self, target, window: str | None = None, settle: float = 0.10, timeout: float = 4.0,
                  dx: int = 0, dy: int = 0, real: bool = False, retries: int = 2) -> dict:
        """Find the hit in a fresh snapshot and click its centre.

        Returns {ok, action, hit, id, x, y, dispatched, error}.  Retries once if the hit
        vanished or was not dispatched (layout may still be settling).
        """
        last = {"ok": False, "action": "click", "target": target if isinstance(target, (str, list, tuple)) else repr(target),
                "window": window}
        for attempt in range(max(1, retries)):
            hit, view = self.wait_hit(target, window=window, timeout=timeout if attempt == 0 else 1.5)
            if not hit:
                last["error"] = self.last_error
                continue
            prob = hit_problem(hit)
            if prob:
                last["id"] = hit.get("id")
                last["error"] = f"bad hit rect: {prob} ({hit})"
                return last
            hwnd = self.hwnd_for(str(window or hit.get("window") or "main"))
            if not hwnd:
                last["id"] = hit.get("id")
                last["error"] = f"window for {window!r} not found"
                return last
            cx, cy = hit_center(hit)
            cx += int(dx)
            cy += int(dy)
            if real:
                sx, sy = client_to_screen(hwnd, cx, cy)
                real_click(sx, sy)
                res = {"dispatched": True, "real": True}
            else:
                res = click(hwnd, cx, cy, settle=0.0)
            ok = bool(res.get("dispatched"))
            closed_self = False
            if not ok and res.get("down_posted"):
                # 退出 (and similar self-closing controls) can destroy the window
                # synchronously while handling WM_LBUTTONDOWN.  The trailing
                # WM_LBUTTONUP then fails against a dead hwnd (or the process
                # already exited).  The press landed, so count it as dispatched.
                time.sleep(0.05)
                if (not is_window(hwnd)) or (self.app is not None and not self.app.alive()):
                    ok = True
                    closed_self = True
            last.update({"ok": ok, "hit": hit, "id": hit.get("id"),
                         "x": cx, "y": cy, "hwnd": hwnd, "dispatched": ok,
                         "attempt": attempt + 1,
                         "error": "" if ok else ("PostMessage failed" if not res.get("down_posted") else "PostMessage partially failed"),
                         "window_closed_on_click": closed_self,
                         "step_results": res.get("step_results")})
            time.sleep(settle)
            if last["ok"]:
                return last
        return last

    def drag_hit(self, target, dx: float, dy: float, window: str | None = None, steps: int = 12,
                 duration: float = 0.28, settle: float = 0.18, timeout: float = 4.0,
                 real: bool = False, at: tuple[float, float] | None = None) -> dict:
        """Press on the hit centre (or `at`, a client point inside the hit), move by (dx, dy), release."""
        hit, view = self.wait_hit(target, window=window, timeout=timeout)
        if not hit:
            return {"ok": False, "action": "drag", "error": self.last_error, "target": str(target)}
        prob = hit_problem(hit)
        if prob:
            return {"ok": False, "action": "drag", "id": hit.get("id"), "error": f"bad hit rect: {prob}"}
        win = str(window or hit.get("window") or "editor")
        hwnd = self.hwnd_for(win)
        if not hwnd:
            return {"ok": False, "action": "drag", "id": hit.get("id"), "error": f"window {win!r} not found"}
        sx, sy = hit_center(hit)
        if at is not None:
            # Caller picked an uncovered point inside the hit (e.g. a region body
            # partly hidden under another region's toolbar after overlap).
            ax, ay = float(at[0]), float(at[1])
            if not (float(hit["x"]) <= ax <= float(hit["x"]) + float(hit["w"])
                    and float(hit["y"]) <= ay <= float(hit["y"]) + float(hit["h"])):
                return {"ok": False, "action": "drag", "id": hit.get("id"), "error": "at point outside hit"}
            sx, sy = ax, ay
        ex, ey = sx + dx, sy + dy
        sx, sy = int(round(sx)), int(round(sy))
        ex, ey = int(round(ex)), int(round(ey))
        if real:
            ss = client_to_screen(hwnd, sx, sy)
            es = client_to_screen(hwnd, ex, ey)
            real_drag(ss, es, steps=steps, duration=duration)
            res = {"dispatched": True, "real": True}
        else:
            res = drag(hwnd, (sx, sy), (ex, ey), steps=steps, duration=duration, settle=settle)
        time.sleep(settle)
        return {"ok": bool(res.get("dispatched")), "action": "drag", "hit": hit, "id": hit.get("id"),
                "window": win, "hwnd": hwnd, "start": [sx, sy], "end": [ex, ey],
                "dx": dx, "dy": dy, "dispatched": bool(res.get("dispatched")),
                "error": "" if res.get("dispatched") else "PostMessage failed"}

    def press_key(self, key: str, window: str = "editor", settle: float = 0.15) -> dict:
        hwnd = self.hwnd_for(window)
        if not hwnd:
            return {"ok": False, "error": f"window {window!r} not found"}
        res = send_key(hwnd, key)
        time.sleep(settle)
        return {"ok": bool(res.get("dispatched")), "action": "key", "key": key, "window": window,
                "vk": res.get("vk"), "hwnd": hwnd, "dispatched": bool(res.get("dispatched")),
                "error": "" if res.get("dispatched") else "PostMessage failed"}


def desc_hit(view) -> str:
    if not isinstance(view, dict):
        return "no state"
    ids = [str(h.get("id", "?")) for h in view.get("hits", [])]
    return "hits=[" + ", ".join(ids[:60]) + ("…" if len(ids) > 60 else "") + "]"


# ===========================================================================
# 6. Isolated staging app_dir helpers
# ===========================================================================
def safe_remove_tree(dest):
    """Remove a QA tree without ever traversing into junctions/symlinks."""
    dest = Path(dest)
    if not dest.exists():
        return
    for dirpath, dirnames, _files in os.walk(dest, topdown=True, followlinks=False):
        for d in list(dirnames):
            p = Path(dirpath) / d
            if os.path.isjunction(p) or os.path.islink(p):
                try:
                    os.rmdir(p) if os.path.isjunction(p) else os.unlink(p)
                except OSError:
                    pass
                dirnames.remove(d)
    shutil.rmtree(dest, ignore_errors=True)


def _link_or_copy(src: Path, dst: Path):
    dst.parent.mkdir(parents=True, exist_ok=True)
    try:
        os.link(src, dst)
    except OSError:
        shutil.copy2(src, dst)


def clone_tree_hardlink(src: Path, dst: Path, skip_top: set[str] | None = None,
                        skip_dirs=None, skip_exts=None) -> int:
    """Clone a directory tree using hard links (fallback copy).  Returns file count."""
    src = Path(src)
    dst = Path(dst)
    skip_top = skip_top or set()
    skip_exts = {e.lower() for e in (skip_exts or set())}
    count = 0
    for dirpath, dirnames, filenames in os.walk(src):
        rel = Path(dirpath).relative_to(src)
        (dst / rel).mkdir(parents=True, exist_ok=True)
        if skip_dirs is not None and skip_dirs(rel, dirnames):
            pass
        for d in list(dirnames):
            full = Path(dirpath) / d
            if os.path.islink(full) or os.path.isjunction(full):
                dirnames.remove(d)
            if not rel.parts and d in skip_top:
                dirnames.remove(d)
        for f in filenames:
            if not rel.parts and f in skip_top:
                continue
            if Path(f).suffix.lower() in skip_exts:
                continue
            s = Path(dirpath) / f
            t = dst / rel / f
            try:
                _link_or_copy(s, t)
                count += 1
            except OSError:
                pass
    return count


def clone_runtime(src_runtime, dst_runtime) -> int:
    """Hard-link clone of runtime/, skipping mutable/shared top-level entries."""
    src_runtime = Path(src_runtime)
    dst_runtime = Path(dst_runtime)
    dst_runtime.mkdir(parents=True, exist_ok=True)

    def skip_dirs(rel, dirnames):
        if not rel.parts and "manifests" in dirnames:
            dirnames.remove("manifests")
        return False

    n = clone_tree_hardlink(src_runtime, dst_runtime, skip_top={"instance.json"}, skip_dirs=skip_dirs)
    (dst_runtime / "manifests").mkdir(parents=True, exist_ok=True)
    return n


def sha256_file(path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def resolve_manifest(root=ROOT):
    for cand in (Path(root) / "data" / "GameSub" / ".distribution" / "resources.json",
                 Path(root).parent / "data" / "GameSub" / ".distribution" / "resources.json",
                 DEFAULT_MANIFEST):
        if cand.is_file():
            return cand
    return None


def resolve_data_dir(root=ROOT):
    """Find the real data/ tree (GameSub recipes + resources) in project or packaged layout."""
    for base in (Path(root), Path(root).parent):
        cand = base / "data"
        if (cand / "GameSub" / ".distribution" / "resources.json").is_file():
            return cand
    return None


def make_junction(link: Path, target: Path):
    """Create an NTFS directory junction link -> target (no data copied)."""
    import _winapi
    link = Path(link)
    target = Path(target)
    link.parent.mkdir(parents=True, exist_ok=True)
    if link.exists() or os.path.isjunction(link):
        raise FileExistsError(str(link))
    _winapi.CreateJunction(str(target.resolve()), str(link))


def build_staging(root=ROOT, dest=STAGING_DIR, config: dict | None = None, with_mock_package: bool = True) -> dict:
    """Create an isolated but fully functional app_dir under .cache/qa/0.3.0/app.

    Layout: bin/{veyrasub.exe, veyrasub-core.exe}, runtime/ (hard-link clone, fresh manifests dir),
    assets/ (hard-link clone; fonts), logs/, config.json (fixture), gamesub/ (mock worker package
    used only when the GUI is launched with --python <system python>).
    Raises RuntimeError when the 0.3.0 binaries are missing.
    """
    root = Path(root)
    dest = Path(dest)
    missing = [str(root / "bin" / name) for name in EXE_NAMES if not (root / "bin" / name).is_file()]
    if missing:
        raise RuntimeError("missing 0.3.0 binaries: " + ", ".join(missing))
    runtime_src = root / "runtime"
    if not runtime_src.is_dir():
        raise RuntimeError(f"missing runtime directory: {runtime_src}")
    t0 = time.time()
    safe_remove_tree(dest)
    (dest / "bin").mkdir(parents=True, exist_ok=True)
    (dest / "logs").mkdir(parents=True, exist_ok=True)
    info = {"dest": str(dest), "bin": {}, "runtime_files": 0, "asset_files": 0, "manifest": None}
    for name in EXE_NAMES:
        src = root / "bin" / name
        dst = dest / "bin" / name
        shutil.copy2(src, dst)
        info["bin"][name] = {"sha256": sha256_file(dst), "size": dst.stat().st_size,
                             "mtime": datetime.fromtimestamp(src.stat().st_mtime).isoformat(timespec="seconds")}
    info["runtime_files"] = clone_runtime(runtime_src, dest / "runtime")
    # Real app layout: <app_dir>/data/GameSub/.distribution/resources.json + recipe/data tree.
    # QA staging must mirror it, otherwise the Idle resource card has no manifest to count.
    # The data tree is multi-GB, so link it (junction) instead of copying; hardlink clone is a fallback.
    data_src = resolve_data_dir(root)
    if data_src is None:
        raise RuntimeError(f"missing data/GameSub/.distribution/resources.json under {root} or {root.parent}")
    data_dst = dest / "data"
    data_mode = "junction"
    try:
        make_junction(data_dst, data_src)
    except Exception as exc:
        safe_remove_tree(data_dst)
        try:
            n = clone_tree_hardlink(data_src, data_dst)
        except Exception as exc2:
            raise RuntimeError(f"cannot link or clone data tree {data_src} -> {data_dst}: {exc!r} / {exc2!r}")
        data_mode = "hardlink"
        info["data_files"] = n
    info["data"] = {"mode": data_mode, "source": str(data_src), "link": str(data_dst),
                    "manifest": str(data_dst / "GameSub" / ".distribution" / "resources.json")}
    assets_src = root / "assets"
    if assets_src.is_dir():
        info["asset_files"] = clone_tree_hardlink(assets_src, dest / "assets")
    else:
        (dest / "assets").mkdir(exist_ok=True)
    if with_mock_package:
        mock_src = TESTS_DIR / "mock_app" / "gamesub"
        if mock_src.is_dir():
            shutil.copytree(mock_src, dest / "gamesub", dirs_exist_ok=True)
            info["mock_package"] = str(dest / "gamesub")
    write_json(dest / "config.json", config if config is not None else default_config())
    # leftovers that must never be inherited from a previous run
    for rel in ("runtime/instance.json", "runtime/gui-test-port.txt", "ui-state.json"):
        p = dest / rel
        if p.exists():
            try:
                p.unlink()
            except OSError:
                pass
    mf = resolve_manifest(root)
    info["manifest"] = str(mf) if mf else None
    info["build_seconds"] = round(time.time() - t0, 2)
    return info


def reset_outputs(paths):
    """mkdir -p helper."""
    for p in paths:
        Path(p).mkdir(parents=True, exist_ok=True)


# sanity: prototypes that are optional stay None and are not called
__all__ = [n for n in dir() if not n.startswith("_")]
