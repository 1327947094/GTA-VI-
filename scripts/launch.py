#!/usr/bin/env python3
"""VeyraSub 外挂字幕的启动器（仅使用 Python 标准库）。

双击 ``启动字幕.bat`` 时会运行这个脚本：先询问要采集的回环播放设备，再把
``bin\\veyrasub.exe`` 作为独立的后台进程启动。图形界面用 tkinter；没有
tkinter 时会退回到控制台编号菜单。加 ``--console`` 可以强制使用控制台菜单。

启动器只负责：枚举设备、记住选择、启动 exe、报告启动阶段的错误。它不会
安装或修改 runtime，不会结束任何已有进程，也不会接触游戏进程。
"""

from __future__ import annotations

import argparse
import datetime as _datetime
import json
import os
import subprocess
import sys
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Optional, Sequence

if sys.version_info < (3, 10):
    print(
        "VeyraSub 启动器需要 Python 3.10 或更高版本（当前为 {}.{}）。".format(
            sys.version_info.major, sys.version_info.minor
        ),
        file=sys.stderr,
    )
    raise SystemExit(2)


APP_NAME = "VeyraSub 外挂字幕"
TAGLINE = "外部回环采集 · 本地指纹识别 · 不改游戏"
DEFAULT_UI_LABEL = "系统默认输出（跟随 Windows 切换）"
# 传给 exe 的标签（见 README 的 --device-label 说明）；它与界面上的默认项文案略有不同。
DEFAULT_CLI_LABEL = "系统默认输出（跟随切换）"
CHECK_TEXT = "启动后打开设置面板（推荐首次启动勾选）"
VISIBLE_DEVICE_ROWS = 5
ENUMERATION_TIMEOUT_SECONDS = 15.0
STARTUP_PROBE_SECONDS = 1.0  # 启动后等待这么久，再检查 exe 是否已经退出。

CREATE_NO_WINDOW = getattr(subprocess, "CREATE_NO_WINDOW", 0x08000000) if os.name == "nt" else 0
CREATE_NEW_PROCESS_GROUP = getattr(subprocess, "CREATE_NEW_PROCESS_GROUP", 0x00000200) if os.name == "nt" else 0

# Dark amber palette shared with the settings page.
BG = "#0a0c11"
CARD = "#10141c"
LINE = "#252c3a"
TEXT = "#eef1f7"
MUTED = "#a3aec0"
DIM = "#838fa3"
ACCENT = "#ffc15a"
ACCENT_ACTIVE = "#ffd480"
WARN = "#ffc98a"


# ---------------------------------------------------------------------------
# Paths and data


@dataclass(frozen=True)
class Paths:
    root: Path

    @property
    def exe(self) -> Path:
        return self.root / "bin" / "veyrasub.exe"

    @property
    def runtime(self) -> Path:
        return self.root / "runtime" / "python.exe"

    @property
    def manifest(self) -> Path:
        return self.root / "data" / "GameSub" / ".distribution" / "resources.json"

    @property
    def parent_manifest(self) -> Path:
        return self.root.parent / "data" / "GameSub" / ".distribution" / "resources.json"

    @property
    def prefs(self) -> Path:
        return self.root / "launcher.json"

    @property
    def logs_dir(self) -> Path:
        return self.root / "logs"

    @property
    def launcher_log(self) -> Path:
        return self.root / "logs" / "launcher.log"

    @property
    def app_log(self) -> Path:
        return self.root / "logs" / "veyrasub.log"


def resolve_paths(root: Optional[Path] = None) -> Paths:
    if root is None:
        root = Path(__file__).resolve().parent.parent
    return Paths(Path(root).resolve())


@dataclass(frozen=True)
class Device:
    id: str
    name: str
    is_default: bool = False


@dataclass(frozen=True)
class Enumeration:
    devices: tuple[Device, ...] = ()
    error: Optional[str] = None


@dataclass(frozen=True)
class Preferences:
    device_id: Optional[str] = None
    device_label: str = DEFAULT_CLI_LABEL
    open_settings: bool = True


@dataclass(frozen=True)
class LaunchResult:
    outcome: str  # "running" | "already_running" | "failed" | "spawn_error"
    returncode: Optional[int]
    message: str


# ---------------------------------------------------------------------------
# Small helpers


def _short(text: str, limit: int = 240) -> str:
    collapsed = " ".join(str(text).split())
    if len(collapsed) <= limit:
        return collapsed
    return collapsed[: limit - 1].rstrip() + "…"


def _last_nonempty_line(text: str) -> str:
    for line in reversed(text.splitlines()):
        if line.strip():
            return _short(line, 240)
    return ""


def _log(paths: Paths, message: str) -> None:
    """Append one line to logs\\launcher.log; logging must never block a launch."""
    try:
        paths.logs_dir.mkdir(parents=True, exist_ok=True)
        stamp = _datetime.datetime.now().strftime("%Y-%m-%d %H:%M:%S")
        with paths.launcher_log.open("a", encoding="utf-8", errors="replace") as fh:
            fh.write(f"[{stamp}] {message.rstrip()}\n")
    except OSError:
        pass


def find_manifest(paths: Paths) -> Optional[Path]:
    """Return an existing GameSub manifest.

    The upstream GameSub data usually lives beside VeyraSub (the parent
    workspace's ``data\\GameSub``), and the exe itself also checks both
    locations.  We therefore accept either and never pass ``--manifest``.
    """
    for candidate in (paths.manifest, paths.parent_manifest):
        try:
            if candidate.is_file():
                return candidate
        except OSError:
            continue
    return None


def missing_requirements(paths: Paths) -> list[str]:
    missing: list[str] = []
    try:
        exe_ok = paths.exe.is_file()
    except OSError:
        exe_ok = False
    try:
        runtime_ok = paths.runtime.is_file()
    except OSError:
        runtime_ok = False
    if not exe_ok:
        missing.append("exe")
    if not runtime_ok:
        missing.append("runtime")
    return missing


def prerequisite_message(paths: Paths, missing: Sequence[str]) -> str:
    lines = ["无法启动 VeyraSub：缺少以下必需文件。", ""]
    if "exe" in missing:
        lines.append(f"  · 字幕程序：{paths.exe}")
    if "runtime" in missing:
        lines.append(f"  · 内置运行时：{paths.runtime}")
    lines += [
        "",
        "请在 VeyraSub 目录中依次执行：",
        r"  python scripts\setup_runtime.py",
        r"  powershell -ExecutionPolicy Bypass -File build.ps1",
        "",
    ]
    if "runtime" not in missing:
        lines.append("内置运行时已经存在；如果只是尚未构建，直接执行上面的 build.ps1 即可。")
    elif "exe" not in missing:
        lines.append("字幕程序已经存在，只需先用 setup_runtime.py 重新准备内置运行时。")
    else:
        lines.append("setup_runtime.py 准备内置 Python 运行时；build.ps1 编译 Rust 并生成 bin\\veyrasub.exe。")
    return "\n".join(lines)


# ---------------------------------------------------------------------------
# Device enumeration


def enumerate_devices(paths: Paths, timeout: float = ENUMERATION_TIMEOUT_SECONDS) -> Enumeration:
    """Run ``bin\\veyrasub.exe --list-devices`` and parse its JSON stdout."""
    argv = [str(paths.exe), "--list-devices"]
    kwargs: dict = dict(
        cwd=str(paths.root),
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        timeout=timeout,
        check=False,
    )
    if os.name == "nt":
        kwargs["creationflags"] = CREATE_NO_WINDOW
    try:
        proc = subprocess.run(argv, **kwargs)
    except subprocess.TimeoutExpired:
        return Enumeration(error=f"设备枚举超时（{timeout:g} 秒内没有返回）")
    except OSError as exc:
        return Enumeration(error=f"无法运行设备枚举：{_short(str(exc), 180)}")

    stdout = (proc.stdout or b"").decode("utf-8", errors="replace").strip()
    stderr = (proc.stderr or b"").decode("utf-8", errors="replace").strip()
    if proc.returncode != 0:
        detail = _last_nonempty_line(stderr) or _last_nonempty_line(stdout)
        suffix = f"：{detail}" if detail else ""
        return Enumeration(error=f"设备枚举失败（退出码 {proc.returncode}）{suffix}")
    if not stdout:
        return Enumeration(error="设备枚举没有输出任何内容")
    try:
        raw = json.loads(stdout.lstrip("\ufeff"))
    except ValueError as exc:
        return Enumeration(error=f"设备枚举输出不是有效的 JSON：{_short(str(exc), 160)}")
    if not isinstance(raw, list):
        return Enumeration(error="设备枚举输出不是 JSON 数组")

    devices: list[Device] = []
    seen: set[str] = set()
    for item in raw:
        if not isinstance(item, dict):
            continue
        ident = item.get("id")
        name = item.get("name")
        if not isinstance(ident, str) or not ident.strip():
            continue
        if ident in seen:
            continue
        if not isinstance(name, str) or not name.strip():
            name = ident
        seen.add(ident)
        devices.append(Device(ident, name.strip(), item.get("is_default") is True))
    if raw and not devices:
        return Enumeration(error="设备枚举返回的条目缺少 id 或 name")
    return Enumeration(devices=tuple(devices), error=None)


def device_rows(enumeration: Enumeration) -> list[dict]:
    """Build the selectable rows: default-following output first, then devices."""
    rows = [{
        "kind": "default",
        "device_id": None,
        "label": DEFAULT_CLI_LABEL,
        "display": DEFAULT_UI_LABEL,
    }]
    for dev in enumeration.devices:
        display = dev.name + ("  · 默认设备" if dev.is_default else "")
        rows.append({
            "kind": "device",
            "device_id": dev.id,
            "label": dev.name,
            "display": display,
        })
    return rows


def resolve_initial_selection(prefs: Preferences, rows: Sequence[dict]) -> tuple[int, Optional[str]]:
    """Pick the saved device, or fall back to the system default output."""
    if prefs.device_id:
        for index, row in enumerate(rows):
            if row.get("device_id") == prefs.device_id:
                return index, None
        return 0, "上次选择的设备当前不可用，已回退到系统默认输出。"
    return 0, None


# ---------------------------------------------------------------------------
# launcher.json


def load_preferences(path: Path) -> tuple[Preferences, Optional[str]]:
    try:
        text = path.read_text(encoding="utf-8-sig")
    except FileNotFoundError:
        return Preferences(), None
    except OSError as exc:
        return Preferences(), f"无法读取上次选择（{path.name}）：{_short(str(exc), 140)}；已使用默认设置。"
    try:
        data = json.loads(text)
    except ValueError:
        return Preferences(), f"{path.name} 不是有效的 JSON，已使用默认设置。"
    if not isinstance(data, dict):
        return Preferences(), f"{path.name} 格式不正确，已使用默认设置。"

    raw_id = data.get("device_id")
    device_id = raw_id.strip() if isinstance(raw_id, str) and raw_id.strip() else None
    raw_label = data.get("device_label")
    if device_id is None:
        device_label = DEFAULT_CLI_LABEL
    elif isinstance(raw_label, str) and raw_label.strip():
        device_label = raw_label.strip()
    else:
        device_label = device_id
    raw_open = data.get("open_settings")
    open_settings = raw_open if isinstance(raw_open, bool) else True
    return Preferences(device_id, device_label, open_settings), None


def save_preferences(path: Path, prefs: Preferences) -> Optional[str]:
    payload = {
        "device_id": prefs.device_id,
        "device_label": prefs.device_label,
        "open_settings": bool(prefs.open_settings),
    }
    text = json.dumps(payload, ensure_ascii=False, indent=2) + "\n"
    tmp = path.with_name(path.name + ".tmp")
    try:
        tmp.write_bytes(text.encode("utf-8"))
        os.replace(tmp, path)
        return None
    except OSError as exc:
        try:
            tmp.unlink()
        except OSError:
            pass
        return f"无法保存上次选择到 {path.name}：{_short(str(exc), 140)}"


# ---------------------------------------------------------------------------
# Launching the exe


def build_command(paths: Paths, prefs: Preferences, demo: bool = False) -> list[str]:
    args: list[str] = [str(paths.exe)]
    if prefs.device_id:
        args += ["--device-id", prefs.device_id, "--device-label", prefs.device_label]
    else:
        args += ["--device-label", DEFAULT_CLI_LABEL]
    if prefs.open_settings:
        args.append("--open-settings")
    if demo:
        args.append("--demo")
    return args


def launch_app(paths: Paths, prefs: Preferences, demo: bool = False) -> LaunchResult:
    """Start the exe detached with no pipes attached, wait briefly and classify."""
    argv = build_command(paths, prefs, demo)
    _log(paths, "启动：" + subprocess.list2cmdline(argv))

    flags = (CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP) if os.name == "nt" else 0
    out_handle = None
    try:
        try:
            paths.logs_dir.mkdir(parents=True, exist_ok=True)
            out_handle = paths.launcher_log.open("ab")
        except OSError:
            out_handle = None
        try:
            proc = subprocess.Popen(
                argv,
                cwd=str(paths.root),
                stdin=subprocess.DEVNULL,
                stdout=out_handle if out_handle is not None else subprocess.DEVNULL,
                stderr=out_handle if out_handle is not None else subprocess.DEVNULL,
                creationflags=flags,
                close_fds=True,
            )
        except OSError as exc:
            message = (
                "无法启动字幕程序："
                + _short(str(exc), 220)
                + "\n\n请确认 bin\\veyrasub.exe 完整、没有被拦截，并查看日志：\n"
                + f"  {paths.app_log}\n  {paths.launcher_log}"
            )
            _log(paths, "启动失败（无法创建进程）：" + _short(str(exc), 220))
            return LaunchResult("spawn_error", None, message)
    finally:
        if out_handle is not None:
            try:
                out_handle.close()
            except OSError:
                pass

    time.sleep(STARTUP_PROBE_SECONDS)
    rc = proc.poll()
    if rc is None:
        _log(paths, f"已启动，进程仍在运行（PID {proc.pid}）；启动器退出，后台继续。")
        return LaunchResult("running", None, "")
    if rc == 0:
        _log(paths, "exe 以退出码 0 结束：已通知正在运行的实例，或完成了其他即时操作。")
        return LaunchResult("already_running", 0, "")
    message = (
        f"字幕程序启动失败（退出码 {rc}）。\n\n请查看日志：\n  {paths.app_log}\n  {paths.launcher_log}\n\n"
        "常见原因：runtime 不完整、data\\GameSub 资源清单缺失，或启动参数被拒绝。"
    )
    _log(paths, f"启动失败：exe 在 {STARTUP_PROBE_SECONDS:g} 秒内以退出码 {rc} 结束。")
    return LaunchResult("failed", rc, message)


# ---------------------------------------------------------------------------
# Console fallback


def _safe_input(prompt: str) -> Optional[str]:
    try:
        return input(prompt)
    except (EOFError, KeyboardInterrupt):
        print()
        return None


def run_console(paths: Paths, enumeration: Enumeration, prefs: Preferences, warnings: Sequence[str]) -> int:
    if sys.version_info < (3, 10):  # defensive; the module guard normally already fired
        return 2
    rows = device_rows(enumeration)
    initial_index, fallback_notice = resolve_initial_selection(prefs, rows)

    print()
    print(APP_NAME)
    print(TAGLINE)
    print("=" * 52)
    print("输出设备：")
    for number, row in enumerate(rows, start=1):
        print(f"  {number}) {row['display']}")
    print()
    print("资源仅启用 电台 / 音乐 / NPC；不采集麦克风，不修改系统默认音频设备。")
    for warning in warnings:
        print(f"提示：{warning}")
    if fallback_notice:
        print(f"提示：{fallback_notice}")
    print()

    # 1. Device
    selected = initial_index
    while True:
        raw = _safe_input(f"请选择输出设备编号 [1-{len(rows)}，回车={initial_index + 1}，q=取消] > ")
        if raw is None or raw.strip().lower() in ("q", "quit", "exit"):
            print("已取消，未启动字幕。")
            return 0
        text = raw.strip()
        if text == "":
            selected = initial_index
            break
        if text.isdigit() and 1 <= int(text) <= len(rows):
            selected = int(text) - 1
            break
        print(f"请输入 1 到 {len(rows)} 之间的数字，或输入 q 取消。")

    # 2. Open settings after launch
    default_open = "是" if prefs.open_settings else "否"
    while True:
        raw = _safe_input(f"启动后打开设置面板？（推荐首次启动勾选）[Y/n，回车={default_open}] > ")
        if raw is None:
            print("已取消，未启动字幕。")
            return 0
        text = raw.strip().lower()
        if text == "":
            open_settings = prefs.open_settings
            break
        if text in ("y", "yes", "是", "1"):
            open_settings = True
            break
        if text in ("n", "no", "否", "0"):
            open_settings = False
            break
        print("请输入 y 或 n（直接回车沿用上次选择）。")

    # 3. Normal launch or demo
    while True:
        print()
        print("请选择操作：")
        print("  1) 启动字幕（回车）")
        print("  2) 演示模式（无音频）—— 仅用于界面演示与验收，不采集音频")
        print("  0) 取消")
        raw = _safe_input("操作 [0-2，回车=1] > ")
        if raw is None:
            print("已取消，未启动字幕。")
            return 0
        text = raw.strip().lower()
        if text == "":
            action = 1
            break
        if text in ("0", "q", "quit", "exit"):
            print("已取消，未启动字幕。")
            return 0
        if text in ("1", "2"):
            action = int(text)
            break
        print("请输入 0、1 或 2。")

    row = rows[selected]
    chosen = Preferences(device_id=row["device_id"], device_label=row["label"], open_settings=open_settings)
    save_error = save_preferences(paths.prefs, chosen)
    if save_error:
        print(f"提示：{save_error}（本次启动不受影响）", file=sys.stderr)

    result = launch_app(paths, chosen, demo=(action == 2))
    if result.outcome == "running":
        print("VeyraSub 已启动，字幕后端在后台继续运行。可以关闭此窗口。")
        return 0
    if result.outcome == "already_running":
        print("已通知正在运行的实例打开设置页。")
        print("提示：当前设备/演示选择不会生效；如需更改，请先在设置页退出字幕，再重新启动。")
        return 0
    print()
    print(result.message, file=sys.stderr)
    return 1


# ---------------------------------------------------------------------------
# tkinter GUI


def _tk_available() -> bool:
    try:
        import tkinter  # noqa: F401
        return True
    except Exception:
        return False


def _enable_dpi_awareness() -> None:
    if os.name != "nt":
        return
    try:
        import ctypes
        try:
            ctypes.windll.shcore.SetProcessDpiAwareness(1)  # system DPI aware
        except Exception:
            ctypes.windll.user32.SetProcessDPIAware()
    except Exception:
        pass


def _show_tk_error(title: str, message: str) -> bool:
    try:
        import tkinter as tk
        from tkinter import messagebox
    except Exception:
        return False
    root = None
    try:
        root = tk.Tk()
        root.withdraw()
        try:
            root.attributes("-topmost", True)
        except Exception:
            pass
        messagebox.showerror(title, message, parent=root)
        return True
    except Exception:
        return False
    finally:
        if root is not None:
            try:
                root.destroy()
            except Exception:
                pass


class _TkLauncher:
    """The small, intentionally dependency-free tkinter device picker."""

    def __init__(self, paths: Paths, enumeration: Enumeration, prefs: Preferences, warnings: Sequence[str]):
        import tkinter as tk
        from tkinter import font as tkfont
        from tkinter import ttk

        self.tk = tk
        self.ttk = ttk
        self.paths = paths
        self.enumeration = enumeration
        self.prefs = prefs
        self.result = 0
        self._launching = False

        self.rows = device_rows(enumeration)
        self.selected, fallback_notice = resolve_initial_selection(prefs, self.rows)
        self.warnings = list(warnings)
        if fallback_notice:
            self.warnings.append(fallback_notice)

        self.root = tk.Tk()
        self.root.withdraw()
        self.root.title(APP_NAME)
        self.root.configure(bg=BG)
        self.root.resizable(False, False)
        self.root.protocol("WM_DELETE_WINDOW", self._cancel)
        self.root.bind("<Escape>", self._on_escape)

        try:
            dpi = float(self.root.winfo_fpixels("1i"))
        except Exception:
            dpi = 96.0
        self.scale = max(1.0, min(dpi / 96.0, 3.0)) if dpi > 0 else 1.0

        families = set(tkfont.families(self.root))
        self.family = "Microsoft YaHei UI" if "Microsoft YaHei UI" in families else (
            "Microsoft YaHei" if "Microsoft YaHei" in families else "Segoe UI"
        )
        self.mono = "Cascadia Mono" if "Cascadia Mono" in families else (
            "Consolas" if "Consolas" in families else "Courier New"
        )

        self._init_style()
        self._build_ui()
        self._set_icon()
        self._populate_rows()
        self._place_window()
        self.root.after(60, self._focus_initial)
        self.root.after(700, self._release_topmost)

    # -- geometry / fonts ---------------------------------------------------

    def px(self, value: float) -> int:
        return int(round(value * self.scale))

    def font(self, px: float, weight: str = "normal") -> tuple[str, int, str]:
        return (self.family, -max(1, self.px(px)), weight)

    def _work_area(self) -> tuple[int, int, int, int]:
        if os.name == "nt":
            try:
                import ctypes
                from ctypes import wintypes
                rect = wintypes.RECT()
                # SPI_GETWORKAREA = 0x0030 (primary monitor work area, excluding taskbar)
                if ctypes.windll.user32.SystemParametersInfoW(0x0030, 0, ctypes.byref(rect), 0):
                    return rect.left, rect.top, rect.right - rect.left, rect.bottom - rect.top
            except Exception:
                pass
        return 0, 0, self.root.winfo_screenwidth(), self.root.winfo_screenheight()

    def _place_window(self) -> None:
        self.root.update_idletasks()
        width = max(self.px(640), self.root.winfo_reqwidth())
        height = self.root.winfo_reqheight()
        left, top, work_w, work_h = self._work_area()
        x = left + max(0, (work_w - width) // 2)
        y = top + max(0, (work_h - height) // 2)
        self.root.geometry(f"{width}x{height}+{x}+{y}")
        self.root.deiconify()
        try:
            self.root.lift()
        except Exception:
            pass
        try:
            self.root.attributes("-topmost", True)
        except Exception:
            pass

    def _release_topmost(self) -> None:
        try:
            self.root.attributes("-topmost", False)
        except Exception:
            pass

    def _focus_initial(self) -> None:
        try:
            self.listbox.focus_set()
        except Exception:
            pass

    def _set_icon(self) -> None:
        """Draw a tiny amber 'V' app icon with PhotoImage (no external files)."""
        try:
            size = 32
            icon = self.tk.PhotoImage(width=size, height=size)

            def dist_to_segment(px: float, py: float, ax: float, ay: float, bx: float, by: float) -> float:
                dx, dy = bx - ax, by - ay
                if dx == 0 and dy == 0:
                    return ((px - ax) ** 2 + (py - ay) ** 2) ** 0.5
                t = ((px - ax) * dx + (py - ay) * dy) / (dx * dx + dy * dy)
                t = max(0.0, min(1.0, t))
                cx, cy = ax + t * dx, ay + t * dy
                return ((px - cx) ** 2 + (py - cy) ** 2) ** 0.5

            def inside_round_rect(x: float, y: float) -> bool:
                x1, y1, x2, y2, r = 2.0, 2.0, float(size - 2), float(size - 2), 7.0
                if not (x1 <= x <= x2 and y1 <= y <= y2):
                    return False
                if x < x1 + r and y < y1 + r:
                    return (x - (x1 + r)) ** 2 + (y - (y1 + r)) ** 2 <= r * r
                if x > x2 - r and y < y1 + r:
                    return (x - (x2 - r)) ** 2 + (y - (y1 + r)) ** 2 <= r * r
                if x < x1 + r and y > y2 - r:
                    return (x - (x1 + r)) ** 2 + (y - (y2 - r)) ** 2 <= r * r
                if x > x2 - r and y > y2 - r:
                    return (x - (x2 - r)) ** 2 + (y - (y2 - r)) ** 2 <= r * r
                return True

            for y in range(size):
                colors = []
                for x in range(size):
                    fx, fy = x + 0.5, y + 0.5
                    color = BG
                    if inside_round_rect(fx, fy):
                        color = ACCENT
                        if (dist_to_segment(fx, fy, 9.5, 9.0, 16.0, 23.0) <= 2.3 or
                                dist_to_segment(fx, fy, 16.0, 23.0, 22.5, 9.0) <= 2.3):
                            color = "#231605"
                    colors.append(color)
                icon.put("{" + " ".join(colors) + "}", to=(0, y))
            self._icon = icon
            self.root.iconphoto(True, icon)
        except Exception:
            pass

    # -- styling / widgets --------------------------------------------------

    def _init_style(self) -> None:
        style = self.ttk.Style(self.root)
        try:
            style.theme_use("clam")
        except self.tk.TclError:
            pass
        # clam's Checkbutton.indicator draws its box/check with these element
        # options (indicatorbackground / indicatorforeground), not
        # "indicatorcolor".  Keep the native ttk widget for real keyboard and
        # accessibility behaviour while giving it an on-palette look.
        style.configure(
            "Veyra.TCheckbutton",
            background=BG,
            foreground="#dfe6f1",
            font=self.font(12),
            focuscolor=ACCENT,
            indicatorbackground="#141a26",
            indicatorforeground=ACCENT,
            upperbordercolor="#4b5770",
            lowerbordercolor="#30394b",
            indicatorsize=self.px(16),
            padding=(0, self.px(2)),
        )
        style.map(
            "Veyra.TCheckbutton",
            background=[("active", BG), ("selected", BG), ("disabled", BG)],
            foreground=[("disabled", DIM)],
            indicatorbackground=[("selected", "#2b2518"), ("active", "#1a1f2b"), ("!selected", "#141a26")],
            indicatorforeground=[("selected", ACCENT), ("disabled", DIM), ("!selected", DIM)],
        )
        # The classic tk.Scrollbar keeps a native light track on Windows, which
        # breaks the dark list card when there are more than five devices.
        # Style the ttk scrollbar explicitly with clam's trough/thumb colours.
        style.configure(
            "Veyra.Vertical.TScrollbar",
            background="#30394b",
            troughcolor=CARD,
            bordercolor=CARD,
            darkcolor="#30394b",
            lightcolor="#30394b",
            arrowcolor=MUTED,
            arrowsize=self.px(8),
            gripcount=0,
            width=self.px(9),
        )
        style.map(
            "Veyra.Vertical.TScrollbar",
            background=[("pressed", "#5b6c8a"), ("active", "#4a566d")],
            arrowcolor=[("pressed", TEXT), ("active", TEXT)],
        )
        self.style = style

    def _paint_mark(self, canvas, size: int) -> None:
        r = size * 0.30
        x2 = size - 1
        points = [
            r, 0, x2 - r, 0, x2, 0, x2, r,
            x2, x2 - r, x2, x2, x2 - r, x2, r, x2,
            0, x2, 0, x2 - r, 0, r, 0, 0,
        ]
        canvas.create_polygon(points, smooth=True, splinesteps=36, fill=ACCENT, outline="")
        canvas.create_text(size / 2, size / 2 - self.px(1), text="V", fill="#231605",
                           font=self.font(22, "bold"))

    def _build_ui(self) -> None:
        tk = self.tk
        ttk = self.ttk
        px = self.px
        root = self.root

        outer = tk.Frame(root, bg=BG)
        outer.pack(fill="both", expand=True, padx=px(28), pady=(px(22), px(18)))
        self.outer = outer

        # Header: mark, title/tagline, LOCAL badge.
        header = tk.Frame(outer, bg=BG)
        header.pack(fill="x")
        mark = tk.Canvas(header, width=px(46), height=px(46), bg=BG, highlightthickness=0, bd=0)
        mark.pack(side="left")
        self._paint_mark(mark, px(46))
        brand = tk.Frame(header, bg=BG)
        brand.pack(side="left", padx=(px(13), 0), fill="x", expand=True)
        tk.Label(brand, text=APP_NAME, bg=BG, fg=TEXT, font=self.font(20, "bold"), anchor="w").pack(anchor="w")
        tk.Label(brand, text=TAGLINE, bg=BG, fg=MUTED, font=self.font(11.5), anchor="w").pack(anchor="w", pady=(px(3), 0))
        tk.Label(header, text="LOCAL", bg="#1c1a14", fg=ACCENT,
                 font=(self.mono, -max(1, px(10)), "bold"), padx=px(8), pady=px(4)).pack(side="right", anchor="n", pady=(px(4), 0))

        tk.Frame(outer, bg=LINE, height=1).pack(fill="x", pady=(px(18), px(15)))

        # Device section.
        heading = tk.Frame(outer, bg=BG)
        heading.pack(fill="x")
        tk.Label(heading, text="输出设备", bg=BG, fg=TEXT, font=self.font(12.5, "bold"), anchor="w").pack(side="left")
        tk.Label(heading, text="回环采集只读取所选播放设备", bg=BG, fg=DIM,
                 font=self.font(10.5), anchor="e").pack(side="right")

        list_card = tk.Frame(outer, bg=CARD, highlightthickness=1, highlightbackground=LINE,
                             highlightcolor=LINE, bd=0)
        list_card.pack(fill="x", pady=(px(9), 0))
        list_card.grid_columnconfigure(0, weight=1)
        visible_rows = max(1, min(VISIBLE_DEVICE_ROWS, len(self.rows)))
        self.listbox = tk.Listbox(
            list_card,
            height=visible_rows,
            width=1,
            selectmode="browse",
            exportselection=False,
            activestyle="none",
            bd=0,
            relief="flat",
            highlightthickness=0,
            bg=CARD,
            fg="#dce3ef",
            selectbackground="#2b2518",
            selectforeground="#ffe3ae",
            disabledforeground=DIM,
            font=self.font(13),
            takefocus=1,
            cursor="hand2",
        )
        self.listbox.grid(row=0, column=0, sticky="nsew", padx=(px(8), px(2)), pady=px(6))
        if len(self.rows) > VISIBLE_DEVICE_ROWS:
            self.scrollbar = ttk.Scrollbar(
                list_card, orient="vertical", command=self.listbox.yview,
                style="Veyra.Vertical.TScrollbar",
            )
            self.scrollbar.grid(row=0, column=1, sticky="ns", padx=(0, px(4)), pady=px(6))
            self.listbox.configure(yscrollcommand=self.scrollbar.set)
        else:
            self.scrollbar = None
        self.listbox.bind("<<ListboxSelect>>", self._on_select)
        self.listbox.bind("<Return>", lambda _e: self._request_launch(False))
        self.listbox.bind("<KP_Enter>", lambda _e: self._request_launch(False))
        self.listbox.bind("<Button-1>", self._on_list_click, add="+")

        if self.warnings:
            warning_text = "\n".join("•  " + item for item in self.warnings)
            self.warning_label = tk.Label(
                outer, text=warning_text, bg=BG, fg=WARN, font=self.font(11),
                justify="left", anchor="w", wraplength=px(584),
            )
            self.warning_label.pack(fill="x", pady=(px(8), 0))

        self.open_settings_var = tk.BooleanVar(master=root, value=bool(self.prefs.open_settings))
        self.checkbutton = ttk.Checkbutton(
            outer, text=CHECK_TEXT, variable=self.open_settings_var,
            style="Veyra.TCheckbutton", takefocus=True, cursor="hand2",
        )
        self.checkbutton.pack(anchor="w", fill="x", pady=(px(12), 0))

        tk.Label(
            outer,
            text="资源仅启用 电台 / 音乐 / NPC；不采集麦克风，不修改系统默认音频设备。",
            bg=BG, fg=DIM, font=self.font(11), anchor="w", justify="left",
            wraplength=px(584),
        ).pack(fill="x", pady=(px(8), 0))

        tk.Frame(outer, bg=LINE, height=1).pack(fill="x", pady=(px(16), px(10)))
        tk.Label(
            outer,
            text="启动后本窗口会自动关闭，字幕与识别在后台继续运行。",
            bg=BG, fg=DIM, font=self.font(10.5), anchor="w",
        ).pack(fill="x")

        footer = tk.Frame(outer, bg=BG)
        footer.pack(fill="x", pady=(px(12), 0))
        footer.grid_columnconfigure(2, weight=1)
        self.footer = footer

        self.demo_btn = tk.Button(
            footer, text="演示模式（无音频）", command=lambda: self._request_launch(True),
            bg="#191d27", fg="#ffd48a", activebackground="#242838", activeforeground="#ffe3ae",
            disabledforeground="#7c7566", relief="flat", bd=0, highlightthickness=1,
            highlightbackground="#3a3425", highlightcolor=ACCENT, padx=px(12), pady=px(9),
            font=self.font(11.5), cursor="hand2", takefocus=1,
        )
        self.demo_btn.grid(row=0, column=0, sticky="w")
        self.cancel_btn = tk.Button(
            footer, text="取消（Esc）", command=self._cancel,
            bg=BG, fg="#b8c2d3", activebackground="#171c27", activeforeground=TEXT,
            disabledforeground=DIM, relief="flat", bd=0, highlightthickness=1,
            highlightbackground=BG, highlightcolor=ACCENT, padx=px(10), pady=px(9),
            font=self.font(11.5), cursor="hand2", takefocus=1,
        )
        self.cancel_btn.grid(row=0, column=1, sticky="w", padx=(px(6), 0))
        self.launch_btn = tk.Button(
            footer, text="启动字幕", command=lambda: self._request_launch(False),
            bg=ACCENT, fg="#231605", activebackground=ACCENT_ACTIVE, activeforeground="#231605",
            disabledforeground="#8d7a55", relief="flat", bd=0, highlightthickness=2,
            highlightbackground=BG, highlightcolor="#fff2cc", padx=px(24), pady=px(10),
            font=self.font(13.5, "bold"), cursor="hand2", takefocus=1,
        )
        self.launch_btn.grid(row=0, column=3, sticky="e")

    # -- row model ----------------------------------------------------------

    def _row_text(self, index: int) -> str:
        marker = "●  " if index == self.selected else "○  "
        return marker + self.rows[index]["display"]

    def _populate_rows(self) -> None:
        self.listbox.delete(0, "end")
        for index in range(len(self.rows)):
            self.listbox.insert("end", self._row_text(index))
        self.listbox.selection_clear(0, "end")
        self.listbox.selection_set(self.selected)
        self.listbox.activate(self.selected)
        self.listbox.see(self.selected)

    def _paint_rows(self) -> None:
        """Refresh the radio-like glyphs while keeping one selected row."""
        for index in range(len(self.rows)):
            text = self._row_text(index)
            if self.listbox.get(index) != text:
                self.listbox.delete(index)
                self.listbox.insert(index, text)
        self.listbox.selection_clear(0, "end")
        self.listbox.selection_set(self.selected)
        self.listbox.activate(self.selected)
        self.listbox.see(self.selected)

    def _on_select(self, _event=None) -> None:
        try:
            selected = self.listbox.curselection()
        except self.tk.TclError:
            return
        if not selected:
            return
        index = int(selected[0])
        if index == self.selected:
            return
        self.selected = index
        self._paint_rows()

    def _on_list_click(self, _event=None) -> None:
        try:
            self.root.after_idle(self.listbox.focus_set)
        except Exception:
            pass

    def _on_escape(self, _event=None) -> None:
        self._cancel()

    # -- actions ------------------------------------------------------------

    def _set_buttons_enabled(self, enabled: bool) -> None:
        state = "normal" if enabled else "disabled"
        for button in (self.launch_btn, self.demo_btn, self.cancel_btn):
            try:
                button.configure(state=state)
            except Exception:
                pass

    def _cancel(self) -> None:
        if self._launching:
            return
        self.result = 0
        try:
            self.root.destroy()
        except Exception:
            pass

    def _request_launch(self, demo: bool) -> None:
        if self._launching:
            return
        self._launching = True
        self._set_buttons_enabled(False)
        self.launch_btn.configure(text="正在启动演示…" if demo else "正在启动…")
        try:
            self.root.update_idletasks()
        except Exception:
            pass

        try:
            row = self.rows[self.selected]
            chosen = Preferences(
                device_id=row.get("device_id"),
                device_label=row["label"],
                open_settings=bool(self.open_settings_var.get()),
            )
            save_error = save_preferences(self.paths.prefs, chosen)
            if save_error:
                _log(self.paths, save_error)
            result = launch_app(self.paths, chosen, demo=demo)
        except Exception as exc:  # keep the window alive even if something unexpected failed
            _log(self.paths, f"启动器内部错误：{exc!r}")
            result = LaunchResult("spawn_error", None, f"启动器内部错误：{exc}")

        self._launching = False
        if result.outcome == "running":
            self.result = 0
            try:
                self.root.destroy()
            except Exception:
                pass
            return

        self._set_buttons_enabled(True)
        self.launch_btn.configure(text="启动字幕")

        from tkinter import messagebox

        if result.outcome == "already_running":
            message = "已通知正在运行的实例打开设置页。"
            message += "\n\n当前选择的设备或演示参数不会生效；如需更改，请先在设置页退出字幕，再重新启动。"
            if save_error:
                message += f"\n\n注意：{save_error}"
            self.result = 0
            try:
                messagebox.showinfo(APP_NAME, message, parent=self.root)
            except Exception:
                pass
            try:
                self.root.destroy()
            except Exception:
                pass
            return

        message = result.message
        if save_error:
            message += f"\n\n另外：{save_error}"
        try:
            messagebox.showerror("VeyraSub 启动失败", message, parent=self.root)
        except Exception:
            pass

    def run(self) -> int:
        try:
            self.root.mainloop()
        finally:
            try:
                self.root.destroy()
            except Exception:
                pass
        return self.result


def run_gui(paths: Paths, enumeration: Enumeration, prefs: Preferences, warnings: Sequence[str]) -> int:
    try:
        launcher = _TkLauncher(paths, enumeration, prefs, warnings)
    except Exception as exc:
        _log(paths, f"无法创建图形界面：{exc!r}")
        print(f"无法打开图形界面（{exc}），已切换到控制台模式。", file=sys.stderr)
        return run_console(paths, enumeration, prefs, warnings)
    return launcher.run()


def _find_system_tk_python() -> Optional[list[str]]:
    """Transitional fallback only: find a system Python 3.10+ that has tkinter.

    The bundled ``runtime\\python.exe`` is the primary interpreter.  While a
    runtime build does not yet ship tkinter, the launcher can hand the GUI off
    to an already-installed system Python instead of dropping straight to the
    console menu.  Nothing here runs when the current interpreter already has
    tkinter (or when ``--console`` was requested).
    """
    import shutil

    candidates: list[list[str]] = []
    py_launcher = shutil.which("py")
    if py_launcher:
        candidates.append([py_launcher, "-3"])

    own = os.path.normcase(os.path.abspath(sys.executable))
    seen: set[str] = set()
    for name in ("python", "python3"):
        found = shutil.which(name)
        if not found:
            continue
        normalized = os.path.normcase(os.path.abspath(found))
        if normalized == own or normalized in seen:
            continue
        seen.add(normalized)
        candidates.append([found])

    probe = "import sys, tkinter; raise SystemExit(0 if sys.version_info >= (3, 10) else 1)"
    for prefix in candidates:
        kwargs: dict = dict(
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=8,
            check=False,
        )
        if os.name == "nt":
            kwargs["creationflags"] = CREATE_NO_WINDOW
        try:
            probe_result = subprocess.run(prefix + ["-c", probe], **kwargs)
        except (OSError, subprocess.TimeoutExpired):
            continue
        if probe_result.returncode == 0:
            return prefix
    return None


def _try_system_gui_handoff(argv: Sequence[str]) -> Optional[int]:
    """Re-run this script with a system tkinter Python; return its exit code."""
    prefix = _find_system_tk_python()
    if prefix is None:
        return None
    command = prefix + ["-B", str(Path(__file__).resolve()), *argv]
    _log(resolve_paths(), "当前 Python 没有 tkinter，尝试用系统 Python 打开图形界面。")
    print("提示：当前内置 Python 缺少 tkinter，正在尝试用系统 Python 打开图形界面（过渡兜底）…", file=sys.stderr)
    try:
        return subprocess.call(command)
    except OSError:
        return None


# ---------------------------------------------------------------------------
# Entry point


def parse_args(argv: Optional[Sequence[str]] = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        prog="launch.py",
        description="VeyraSub 外挂字幕启动器：选择回环播放设备并启动 bin\\veyrasub.exe。",
    )
    parser.add_argument(
        "--console",
        action="store_true",
        help="不打开图形选择器，直接在控制台用编号菜单选择设备",
    )
    return parser.parse_args(argv)


def main(argv: Optional[Sequence[str]] = None) -> int:
    args = parse_args(argv)
    paths = resolve_paths()

    missing = missing_requirements(paths)
    if missing:
        message = prerequisite_message(paths, missing)
        print(message, file=sys.stderr)
        if not args.console and _tk_available():
            _enable_dpi_awareness()
            _show_tk_error("VeyraSub 无法启动", message)
        return 2

    if not args.console and not _tk_available():
        # Transitional compatibility: the bundled runtime may not include
        # tkinter yet.  Ask an existing system Python with tkinter to run the
        # same GUI.  With no such Python, fall through to the console menu.
        raw_argv = list(sys.argv[1:] if argv is None else argv)
        handed_off = _try_system_gui_handoff([item for item in raw_argv if item != "--console"])
        if handed_off is not None:
            return handed_off

    enumeration = enumerate_devices(paths)
    if enumeration.error:
        _log(paths, "设备枚举失败：" + enumeration.error)
    prefs, prefs_warning = load_preferences(paths.prefs)

    warnings: list[str] = []
    if prefs_warning:
        warnings.append(prefs_warning)
    if find_manifest(paths) is None:
        warnings.append(
            "未找到资源清单 data\\GameSub\\.distribution\\resources.json。"
            "请确认工作区中有 data\\GameSub（位于 VeyraSub 内或与 VeyraSub 同级）；"
            "否则启动后无法加载识别资源。"
        )
    if enumeration.error:
        warnings.append("无法枚举播放设备：" + enumeration.error + "。仍可使用系统默认输出。")
    elif not enumeration.devices:
        warnings.append("未找到活动的播放设备；仍可使用系统默认输出，或在 Windows 声音设置中确认设备已启用。")

    if args.console:
        return run_console(paths, enumeration, prefs, warnings)
    if not _tk_available():
        print("当前内置 Python 缺少 tkinter，也未找到可用的系统 Python 图形界面；已切换到控制台菜单。", file=sys.stderr)
        return run_console(paths, enumeration, prefs, warnings)

    _enable_dpi_awareness()
    try:
        return run_gui(paths, enumeration, prefs, warnings)
    except Exception as exc:
        _log(paths, f"图形界面运行失败：{exc!r}")
        print(f"图形界面运行失败（{exc}），已切换到控制台模式。", file=sys.stderr)
        return run_console(paths, enumeration, prefs, warnings)


if __name__ == "__main__":
    raise SystemExit(main())
