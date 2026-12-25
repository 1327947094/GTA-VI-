"""QA: launcher entry tests (scripts/launch.py + 启动字幕.bat) in an isolated root.

Runs the *bundled* runtime\\python.exe (with tkinter) with PATH limited to System32, so a
system Python cannot be used as a fallback.  All writes (launcher.json, logs, config.json,
runtime\\instance.json, manifests) land in .cache\\qa\\launcher_root*, never in the project
root: runtime/ is a hard-link clone (large files shared, but instance.json and manifests
are private files), assets/ and data/ are read-only junctions.

Usage:  python tests/launcher_test.py [--keep]
Exit 0 = all checks passed.  Report: .cache/qa/launcher_report.json
"""
from __future__ import annotations

import argparse
import ctypes
import json
import os
import shutil
import subprocess
import sys
import time
import traceback
from datetime import datetime
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
WORKSPACE = ROOT.parent
sys.path.insert(0, str(HERE))
import e2e_test as E  # noqa: E402  (reuse http / wait_state / GDI helpers)

QA = ROOT / ".cache" / "qa"
LAUNCH = QA / "launcher_root"
LAUNCH_NORUN = QA / "launcher_root_noruntime"
REPORT: dict = {}
CHECKS: list[dict] = []
STARTED = time.time()


def add(group: str, name: str, ok, detail=""):
    if not isinstance(detail, str):
        detail = json.dumps(detail, ensure_ascii=False, default=str)
    CHECKS.append({"group": group, "name": name, "ok": ok, "detail": detail[:2000]})
    tag = "PASS" if ok is True else ("SKIP" if ok is None else "FAIL")
    line = f"  {tag}  [{group}] {name} :: {detail[:600]}"
    print(line, flush=True)


def note(group: str, name: str, detail=""):
    add(group, name, None, detail)


def generate_report():
    failures = [c for c in CHECKS if c["ok"] is False]
    skipped = [c for c in CHECKS if c["ok"] is None]
    REPORT["checks"] = CHECKS
    REPORT["passed"] = sum(1 for c in CHECKS if c["ok"] is True)
    REPORT["failed"] = len(failures)
    REPORT["failures"] = failures
    REPORT["skipped"] = len(skipped)
    REPORT["skipped_checks"] = skipped
    REPORT["finished"] = datetime.now().isoformat(timespec="seconds")
    REPORT["duration_s"] = round(time.time() - STARTED, 1)
    REPORT["result"] = "failed" if failures else "passed"
    QA.mkdir(parents=True, exist_ok=True)
    out = QA / "launcher_report.json"
    out.write_text(json.dumps(REPORT, ensure_ascii=False, indent=1, default=str), encoding="utf-8")
    return out, len(failures)


# ---------------------------------------------------------------------------
# Isolated root
# ---------------------------------------------------------------------------
def safe_remove(dest: Path):
    """Remove a QA tree without ever traversing into junctions (they point at real dirs)."""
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


def make_junction(link: Path, target: Path):
    import _winapi
    _winapi.CreateJunction(str(target), str(link))


def clone_runtime_hardlink(src: Path, dst: Path):
    """Clone runtime/ with hard links; skip mutable shared files (instance.json, manifests)."""
    skip_top = {"instance.json"}
    n = 0
    for dirpath, dirnames, filenames in os.walk(src):
        rel = Path(dirpath).relative_to(src)
        (dst / rel).mkdir(parents=True, exist_ok=True)
        if not rel.parts:
            for d in list(dirnames):
                if d.lower() == "manifests":
                    dirnames.remove(d)
            dirnames[:] = [d for d in dirnames if d.lower() != "__pycache__"]
        for f in filenames:
            if not rel.parts and f in skip_top:
                continue
            s = Path(dirpath) / f
            t = dst / rel / f
            try:
                os.link(s, t)
            except OSError:
                shutil.copy2(s, t)
            n += 1
    (dst / "manifests").mkdir(parents=True, exist_ok=True)
    return n


def make_root(dest: Path, with_runtime: bool = True):
    safe_remove(dest)
    (dest / "scripts").mkdir(parents=True)
    (dest / "bin").mkdir(parents=True)
    shutil.copy2(ROOT / "scripts" / "launch.py", dest / "scripts" / "launch.py")
    shutil.copy2(ROOT / "bin" / "veyrasub.exe", dest / "bin" / "veyrasub.exe")
    shutil.copy2(ROOT / "启动字幕.bat", dest / "启动字幕.bat")
    if with_runtime:
        clone_runtime_hardlink(ROOT / "runtime", dest / "runtime")
    for name in ("assets", "data"):
        target = ROOT / name if name == "assets" else WORKSPACE / name
        if target.exists():
            make_junction(dest / name, target)
    (dest / "logs").mkdir(exist_ok=True)
    REPORT.setdefault("roots", {})[dest.name] = str(dest)


def env_for_child():
    env = {}
    for k, v in os.environ.items():
        ku = k.upper()
        if ku in ("PATH", "PYTHONPATH", "PYTHONHOME", "PYTHONSTARTUP", "PATHEXT"):
            continue
        if ku.startswith("VEYRASUB_MOCK_"):
            continue
        env[k] = v
    # Only System32: where.exe/cmd.exe/taskkill live there, but the per-machine py launcher
    # lives in C:\Windows\py.exe and must NOT be reachable by the bat's `where py` fallback.
    env["PATH"] = r"C:\Windows\System32"
    if os.environ.get("PATHEXT"):
        env["PATHEXT"] = os.environ["PATHEXT"]
    env["PYTHONUTF8"] = "1"
    env["PYTHONIOENCODING"] = "utf-8"
    env["PYTHONNOUSERSITE"] = "1"
    env["VEYRASUB_NO_BROWSER"] = "1"
    return env


def python_visible_on_path() -> bool:
    """True if python/py would be found by `where` on the restricted child PATH."""
    for d in env_for_child()["PATH"].split(";"):
        if not d:
            continue
        for name in ("python.exe", "python3.exe", "py.exe"):
            if (Path(d) / name).exists():
                return True
    return False


def wait_instance_file(path: Path, timeout: float = 25.0, want_pid=None):
    end = time.time() + timeout
    while time.time() < end:
        inst = E.read_instance(path)
        if inst and inst.get("settings_url") and (want_pid is None or inst.get("pid") == want_pid):
            return inst
        time.sleep(0.1)
    return None


def wait_pid_gone(pid: int, timeout: float = 15.0) -> bool:
    end = time.time() + timeout
    while time.time() < end:
        if not E.pid_alive(pid):
            return True
        time.sleep(0.1)
    return False


def quit_and_verify(g: str, url: str, inst_path: Path, pid: int):
    st, j, _t, _h, err = E.http(url + "api/action", "POST", {"action": "quit"}, timeout=4.0)
    add(g, "POST /api/action quit -> 200 {ok:true}", st == 200 and isinstance(j, dict) and j.get("ok") is True,
        f"status={st} body={j} err={err}")
    add(g, "exe process exits after quit", wait_pid_gone(pid, 15.0), f"pid={pid}")
    end = time.time() + 3.0
    while time.time() < end and inst_path.exists():
        time.sleep(0.1)
    add(g, "instance.json removed after quit", not inst_path.exists(), str(inst_path))


def verify_demo_started(g: str, dest: Path, inst: dict, label: str):
    """Common checks after a launcher spawned a demo instance."""
    url = inst["settings_url"]
    if not url.endswith("/"):
        url += "/"
    pid = inst.get("pid")
    REPORT.setdefault("launched", []).append({"label": label, "pid": pid, "url": url})
    add(g, f"{label}: instance.json has pid + loopback URL", isinstance(pid, int) and url.startswith("http://127.0.0.1:"),
        f"pid={pid} url={url}")
    add(g, f"{label}: exe process alive", bool(pid) and E.pid_alive(pid), f"pid={pid}")
    # 0.2.1: the demo reports all four resources (radio, music, npc, police_unified).
    state, el, lerr = E.wait_state(url, lambda s: s["status"].get("resources_loaded") == 4, 30)
    st = (state or {}).get("status", {})
    add(g, f"{label}: /api/state reports demo worker and resources_loaded=4", st.get("resources_loaded") == 4 and "演示" in str(st.get("worker", "")),
        f"elapsed={el:.1f}s worker={st.get('worker')!r} loaded={st.get('resources_loaded')} capture={st.get('capture')!r} err={lerr}")
    add(g, f"{label}: capture field says 演示", "演示" in str(st.get("capture", "")), st.get("capture"))
    add(g, f"{label}: state.font is the bundled font", "内置" in str((state or {}).get("font", "")) or "Noto" in str((state or {}).get("font", "")),
        (state or {}).get("font"))
    add(g, f"{label}: state.settings_url equals instance URL",
        str((state or {}).get("settings_url", "")).rstrip("/") == url.rstrip("/"), (state or {}).get("settings_url"))
    act_state, act_el, _ = E.wait_state(url, lambda s: bool(s["status"].get("caption_active")), 12)
    add(g, f"{label}: caption becomes active (demo loop running)", bool(act_state and act_state["status"].get("caption_active")),
        f"elapsed={act_el:.1f}s kind={(act_state or {}).get('status', {}).get('source_kind')}")
    return url, pid


def read_text(path: Path, limit: int = 400000) -> str:
    try:
        return path.read_text(encoding="utf-8", errors="replace")[:limit]
    except OSError:
        return ""


def scan_logs(g: str, label: str, texts: dict):
    bad = []
    for name, text in texts.items():
        low = text.lower()
        if "traceback (most recent call last)" in low:
            bad.append(f"{name}: traceback")
        if "panicked at" in low:
            bad.append(f"{name}: rust panic")
        if "protocol error" in low or "vasr protocol" in low:
            bad.append(f"{name}: protocol error")
        if "缺少 tkinter" in text or "用系统 Python 打开图形界面" in text:
            bad.append(f"{name}: system-python fallback mentioned")
    add(g, f"{label}: no traceback/panic/protocol error/system-python fallback in logs", not bad, bad)
    return bad


def cleanup_instance(inst_path: Path, url=None):
    """Best-effort cleanup for finally blocks: HTTP quit, then terminate by pid."""
    inst = E.read_instance(inst_path)
    if not inst:
        return
    try:
        u = url or inst.get("settings_url")
        if u:
            E.http(u.rstrip("/") + "/api/action", "POST", {"action": "quit"}, timeout=2.0)
    except Exception:
        pass
    end = time.time() + 6
    pid = inst.get("pid")
    while time.time() < end and pid and E.pid_alive(int(pid)):
        time.sleep(0.1)
    if pid and E.pid_alive(int(pid)):
        try:
            subprocess.run(["taskkill", "/PID", str(pid), "/F"], capture_output=True, timeout=10)
        except Exception:
            pass


# ---------------------------------------------------------------------------
# Single-instance mutex probe: other agents / the user may have a real VeyraSub running
# (the named mutex Local\VeyraSubOverlay is session-global, so even an isolated-root demo
# launch is refused while any other instance is alive).  The launcher tests wait for a
# quiet window instead of misreading such a collision as a launcher failure.
# ---------------------------------------------------------------------------
def another_instance_running() -> bool:
    k32 = ctypes.WinDLL("kernel32", use_last_error=True)
    k32.OpenMutexW.argtypes = [ctypes.c_uint32, ctypes.c_int, ctypes.c_wchar_p]
    k32.OpenMutexW.restype = ctypes.c_void_p
    k32.CloseHandle.argtypes = [ctypes.c_void_p]
    h = k32.OpenMutexW(0x00100000, 0, "Local\\VeyraSubOverlay")  # SYNCHRONIZE
    if h:
        k32.CloseHandle(h)
        return True
    return False


def wait_no_other_instance(timeout: float = 45.0) -> float:
    """Wait until Local\\VeyraSubOverlay is free; returns seconds waited."""
    t0 = time.time()
    while time.time() - t0 < timeout and another_instance_running():
        time.sleep(0.25)
    return round(time.time() - t0, 2)


# ---------------------------------------------------------------------------
# Test A: console flow with the bundled runtime
# ---------------------------------------------------------------------------
def run_python_launcher(dest: Path, stdin_text: str, extra_args=(), timeout: float = 120.0):
    env = env_for_child()
    args = [str(dest / "runtime" / "python.exe"), "-B", str(dest / "scripts" / "launch.py"), *extra_args]
    p = subprocess.run(args, cwd=str(dest), input=stdin_text, capture_output=True, text=True,
                       encoding="utf-8", errors="replace", env=env, timeout=timeout)
    return p


def test_console(dest: Path):
    g = "console"
    inst_path = dest / "runtime" / "instance.json"
    try:
        REPORT["console_waited_for_other_instance_s"] = wait_no_other_instance(60.0)
        # device Enter (default) -> open settings "n" -> operation "2" (demo)
        p = run_python_launcher(dest, "\nn\n2\n", ["--console"])
        REPORT["console_stdout"] = p.stdout[-6000:]
        REPORT["console_stderr"] = p.stderr[-2000:]
        add(g, "runtime python -B scripts/launch.py --console exits 0", p.returncode == 0, f"rc={p.returncode} stderr={p.stderr[-500:]}")
        add(g, "console menu showed the device list", "请选择输出设备编号" in p.stdout and "系统默认输出（跟随 Windows 切换）" in p.stdout,
            p.stdout[:300])
        add(g, "console menu offered demo mode and reported a successful launch",
            "演示模式" in p.stdout and "VeyraSub 已启动" in p.stdout, p.stdout[-400:])
        add(g, "launcher did not fall back to a system Python (PATH=System32 only, none visible)",
            (not python_visible_on_path()) and "系统 Python" not in p.stdout, "PATH=C:\\Windows\\System32;C:\\Windows")

        prefs = None
        try:
            prefs = json.loads((dest / "launcher.json").read_text(encoding="utf-8"))
        except Exception as exc:
            add(g, "launcher.json written after choosing", False, repr(exc))
        if prefs is not None:
            REPORT["console_launcher_json"] = prefs
            add(g, "launcher.json saved the default device + open_settings=false + label",
                prefs.get("device_id") is None and prefs.get("open_settings") is False and bool(prefs.get("device_label")),
                prefs)

        inst = wait_instance_file(inst_path, 15.0)
        if not inst:
            add(g, "console launch wrote <root>/runtime/instance.json", False, f"absent {inst_path}")
            return
        url, pid = verify_demo_started(g, dest, inst, "console")
        # logs
        app_log = read_text(dest / "logs" / "veyrasub.log")
        llog = read_text(dest / "logs" / "launcher.log")
        REPORT["console_launcher_log_tail"] = llog[-1500:]
        REPORT["console_app_log_tail"] = app_log[-3000:]
        add(g, "exe log shows DEMO mode", "DEMO 模式" in app_log, app_log[-300:])
        add(g, "launcher.log recorded the command line and running PID",
            "启动：" in llog and "已启动，进程仍在运行" in llog and str(pid) in llog, llog[-400:])
        add(g, "exe wrote its own config.json under the isolated root", (dest / "config.json").exists(), str(dest / "config.json"))
        add(g, "project-root runtime/instance.json untouched during launcher test",
            not (ROOT / "runtime" / "instance.json").exists(), str(ROOT / "runtime" / "instance.json"))
        scan_logs(g, "console", {"app_log": app_log, "launcher_log": llog, "stdout": p.stdout, "stderr": p.stderr})
        quit_and_verify(g, url, inst_path, pid)
    finally:
        cleanup_instance(inst_path)


# ---------------------------------------------------------------------------
# Test B: preferences persist (second console run defaults to the saved answer)
# ---------------------------------------------------------------------------
def test_prefs_persist(dest: Path):
    g = "prefs"
    try:
        before = (dest / "launcher.json").read_bytes()
    except OSError:
        before = b""
    try:
        p = run_python_launcher(dest, "\n\n0\n", ["--console"])
        add(g, "second console run exits 0 on cancel", p.returncode == 0, f"rc={p.returncode}")
        add(g, "saved open_settings=false is offered as the default (回车=否)", "[Y/n，回车=否]" in p.stdout, p.stdout[-500:])
        add(g, "cancel does not start a subtitle process", "已取消，未启动字幕" in p.stdout and not (dest / "runtime" / "instance.json").exists(),
            p.stdout[-200:])
        after = (dest / "launcher.json").read_bytes()
        add(g, "launcher.json unchanged after cancel", before == after, f"{len(before)} -> {len(after)} bytes")
    finally:
        cleanup_instance(dest / "runtime" / "instance.json")


# ---------------------------------------------------------------------------
# Test C: GUI (no --console) with the bundled runtime tkinter
# ---------------------------------------------------------------------------
def crop_rect(buf: bytes, sw: int, sh: int, rect):
    l, t, r, b = rect
    l = max(0, min(sw, int(l)))
    t = max(0, min(sh, int(t)))
    r = max(0, min(sw, int(r)))
    b = max(0, min(sh, int(b)))
    w, h = r - l, b - t
    if w <= 0 or h <= 0:
        return 0, 0, b""
    out = bytearray()
    for y in range(t, b):
        start = (y * sw + l) * 4
        out += buf[start:start + w * 4]
    return w, h, bytes(out)


def test_gui(dest: Path):
    g = "gui"
    try:
        if (dest / "launcher.json").exists():
            (dest / "launcher.json").unlink()
    except OSError:
        pass
    env = env_for_child()
    stdout_path = QA / "launcher_gui_stdout.log"
    proc = None

    class _Proc:
        pid = None

    try:
        with open(stdout_path, "wb") as out:
            proc = subprocess.Popen(
                [str(dest / "runtime" / "python.exe"), "-B", str(dest / "scripts" / "launch.py")],
                cwd=str(dest), env=env, stdin=subprocess.DEVNULL, stdout=out, stderr=subprocess.STDOUT,
                creationflags=0x08000000)  # CREATE_NO_WINDOW
            _Proc.pid = proc.pid
            add(g, "GUI launcher started: bundled runtime python, no --console, PATH=System32 only", proc.poll() is None,
                f"pid={proc.pid}")
            wins = []
            end = time.time() + 30
            while time.time() < end:
                wins = [w for w in E.enum_windows_for_pid(proc.pid) if w["visible"] and "VeyraSub" in w["title"]]
                if wins:
                    break
                if proc.poll() is not None:
                    break
                time.sleep(0.2)
            if not wins:
                add(g, "Tk window 'VeyraSub 外挂字幕' appears from the bundled runtime (no system Python fallback)",
                    False, f"poll={proc.poll()} stdout={read_text(stdout_path)[-800:]}")
                return
            w = wins[0]
            REPORT["gui_window"] = w
            add(g, "Tk window 'VeyraSub 外挂字幕' appears from the bundled runtime (no system Python fallback)",
                True, f"title={w['title']!r} class={w['class']!r} rect={w['rect']} pid={proc.pid}")
            add(g, "Tk window size is a real dialog (>= 500x350)", w["width"] >= 500 and w["height"] >= 350,
                f"{w['width']}x{w['height']}")
            # the only python process tree here is the bundled runtime; no handoff message
            gout = read_text(stdout_path)
            add(g, "no system-Python handoff message on stdout", "系统 Python" not in gout and "过渡兜底" not in gout,
                gout[-300:])
            # screenshot: window surface (PrintWindow) + desktop crop
            try:
                pw_ok, pw_buf = E.print_window_capture(w["hwnd"], w["width"], w["height"])
                pws = E.crop_stats(w["width"], w["height"], pw_buf)
                E.write_png(QA / "launcher_gui_printwindow.png", w["width"], w["height"], pw_buf)
                REPORT["gui_printwindow_pixels"] = pws
                add(g, "PrintWindow captured the launcher window with visible content", bool(pw_ok) and pws["bright"] > 500, pws)
            except Exception as exc:
                note(g, "PrintWindow capture of Tk window failed", repr(exc))
            try:
                sw, sh = E.screen_size()
                gw, gh, gbuf = E.grab_screen()
                cw, ch, cbuf = crop_rect(gbuf, gw, gh, w["rect"])
                if cw and ch:
                    E.write_png(QA / "launcher_gui_screen.png", cw, ch, cbuf)
                    REPORT["gui_screen_crop"] = {"w": cw, "h": ch, "rect": w["rect"]}
                    cs = E.crop_stats(cw, ch, cbuf)
                    note(g, "desktop screenshot crop of launcher window saved", f"{QA / 'launcher_gui_screen.png'} stats={cs}")
            except Exception as exc:
                note(g, "desktop crop of launcher window failed", repr(exc))
            # close the window with WM_CLOSE and expect a clean exit
            E.user32.PostMessageW.argtypes = [ctypes.wintypes.HWND, ctypes.wintypes.UINT,
                                              ctypes.wintypes.WPARAM, ctypes.wintypes.LPARAM]
            E.user32.PostMessageW.restype = ctypes.wintypes.BOOL
            posted = E.user32.PostMessageW(w["hwnd"], 0x0010, 0, 0)
            add(g, "WM_CLOSE posted to the Tk window", bool(posted), f"posted={posted}")
            try:
                rc = proc.wait(timeout=12)
            except subprocess.TimeoutExpired:
                rc = None
                proc.kill()
            add(g, "launcher exits 0 after closing the window via WM_CLOSE", rc == 0, f"rc={rc}")
            add(g, "merely opening/closing the GUI does not write launcher.json", not (dest / "launcher.json").exists(),
                str(dest / "launcher.json"))
            scan_logs(g, "gui", {"stdout": gout})
    finally:
        if proc is not None and proc.poll() is None:
            try:
                proc.kill()
            except Exception:
                pass
        inst = E.read_instance(dest / "runtime" / "instance.json")
        if inst:
            cleanup_instance(dest / "runtime" / "instance.json")


# ---------------------------------------------------------------------------
# Test D: 启动字幕.bat --console
# ---------------------------------------------------------------------------
def test_bat_console(dest: Path):
    g = "bat"
    inst_path = dest / "runtime" / "instance.json"
    try:
        env = env_for_child()
        p = None
        prefs = None
        inst = None
        bat_waits = []
        for attempt in range(1, 5):
            # No launcher.json here: the first question's default must be "是"; answer "n".
            if (dest / "launcher.json").exists():
                (dest / "launcher.json").unlink()
            bat_waits.append(wait_no_other_instance(60.0))
            cmd = ["cmd.exe", "/d", "/c", str(dest / "启动字幕.bat"), "--console"]
            p = subprocess.run(cmd, cwd=str(dest), input="\nn\n2\n", capture_output=True, text=True,
                               encoding="utf-8", errors="replace", env=env, timeout=120)
            time.sleep(0.3)
            applog = read_text(dest / "logs" / "veyrasub.log")
            inst = None
            try:
                prefs = json.loads((dest / "launcher.json").read_text(encoding="utf-8"))
            except Exception:
                prefs = None
            # A collision is only when the bat's exe logged "已有 VeyraSub 实例在运行"; retry then.
            collided = "已有 VeyraSub 实例在运行" in applog and inst_path.exists() is False
            if collided and attempt < 4:
                time.sleep(1.5)
                continue
            if p.returncode == 0:
                inst = wait_instance_file(inst_path, 15.0)
            break
        REPORT["bat_waited_for_other_instance_s"] = bat_waits
        REPORT["bat_attempts"] = attempt
        REPORT["bat_stdout"] = p.stdout[-6000:]
        REPORT["bat_stderr"] = p.stderr[-2000:]
        add(g, "启动字幕.bat --console exits 0 and launches via runtime python", p.returncode == 0 and "VeyraSub 已启动" in p.stdout,
            f"rc={p.returncode} attempts={attempt} out={p.stdout[-400:]} err={p.stderr[-300:]}")
        add(g, "first-run default for 'open settings' is 是 (no prefs file yet)", "[Y/n，回车=是]" in p.stdout, p.stdout[:800])
        add(g, "console output shows the device menu from the bat entry", "请选择输出设备编号" in p.stdout, p.stdout[:200])
        if prefs is not None:
            add(g, "bat flow saved open_settings=false (answer n) to launcher.json", prefs.get("open_settings") is False, prefs)
        else:
            add(g, "bat flow wrote launcher.json", False, "absent")
        if not inst:
            add(g, "bat launch wrote <root>/runtime/instance.json", False, f"absent {inst_path}")
            return
        url, pid = verify_demo_started(g, dest, inst, "bat")
        scan_logs(g, "bat", {"stdout": p.stdout, "stderr": p.stderr, "app_log": read_text(dest / "logs" / "veyrasub.log")})
        quit_and_verify(g, url, inst_path, pid)
    finally:
        cleanup_instance(inst_path)


# ---------------------------------------------------------------------------
# Test E: missing runtime in an isolated root -> guidance, exit 2, no fallback python
# ---------------------------------------------------------------------------
def test_missing_runtime(dest: Path):
    g = "norun"
    try:
        env = env_for_child()
        cmd = ["cmd.exe", "/d", "/c", str(dest / "启动字幕.bat"), "--console"]
        p = subprocess.run(cmd, cwd=str(dest), input="\n\n", capture_output=True, text=True,
                           encoding="utf-8", errors="replace", env=env, timeout=60)
        REPORT["norun_stdout"] = p.stdout[-3000:]
        add(g, "bat with missing runtime exits 2", p.returncode == 2, f"rc={p.returncode}")
        add(g, "prints the missing-runtime guidance and repair commands",
            "未找到内置 Python 运行时" in p.stdout and "python scripts\\setup_runtime.py" in p.stdout, p.stdout[-800:])
        add(g, "with PATH=System32 only there is no system python to fall back to", not python_visible_on_path(),
            "where py/python would find nothing")
        add(g, "no process was launched and no instance file written",
            not (dest / "runtime").exists() and not (dest / "launcher.json").exists(), f"{dest}")
    finally:
        pass


def enable_dpi_awareness():
    """The desktop is at 125%; a DPI-unaware test process gets virtualized window rects and a
    clipped PrintWindow image.  Make this process per-monitor DPI aware before any window work."""
    try:
        hr = ctypes.windll.shcore.SetProcessDpiAwareness(2)
        print(f"DPI awareness: SetProcessDpiAwareness(2) hr={hr}", flush=True)
    except Exception as exc:
        print(f"DPI awareness: shcore failed {exc!r}; trying SetProcessDPIAware", flush=True)
        try:
            ctypes.windll.user32.SetProcessDPIAware()
        except Exception:
            pass
    try:
        print(f"DPI awareness: GetDpiForSystem={ctypes.windll.user32.GetDpiForSystem()}", flush=True)
    except Exception:
        pass


def main(argv=None) -> int:
    enable_dpi_awareness()
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--keep", action="store_true")
    args = ap.parse_args(argv)
    REPORT.update({
        "started": datetime.now().isoformat(timespec="seconds"),
        "exe_sha256": None, "phases": [],
    })
    try:
        exe = ROOT / "bin" / "veyrasub.exe"
        import hashlib
        REPORT["exe_sha256"] = hashlib.sha256(exe.read_bytes()).hexdigest()
        REPORT["exe_bytes"] = exe.stat().st_size
        print(f"launcher QA: exe sha256 {REPORT['exe_sha256'][:16]}... size {REPORT['exe_bytes']}", flush=True)
        print("building isolated root (hard-link runtime clone; junctions for assets/data)...", flush=True)
        make_root(LAUNCH, with_runtime=True)
        make_root(LAUNCH_NORUN, with_runtime=False)
        for name, fn in (("console", test_console), ("prefs", test_prefs_persist),
                         ("gui", test_gui), ("bat", test_bat_console), ("norun", test_missing_runtime)):
            print(f"\n=== launcher test: {name} ===", flush=True)
            REPORT["phases"].append(name)
            try:
                fn(LAUNCH if name != "norun" else LAUNCH_NORUN)
            except Exception as exc:
                add(name, f"{name} phase raised (unexpected)", False, f"{exc!r}")
                traceback.print_exc()
    finally:
        cleanup_instance(LAUNCH / "runtime" / "instance.json")
        out, nfail = generate_report()
    print(f"\nresult={'failed' if nfail else 'passed'} passed={REPORT['passed']} failed={nfail} skipped={REPORT['skipped']}")
    for f in REPORT["failures"][:20]:
        print("  FAILED: " + f"[{f['group']}] {f['name']} :: {f['detail'][:300]}")
    print(f"report: {out}")
    return 1 if nfail else 0


if __name__ == "__main__":
    sys.exit(main())
