#!/usr/bin/env python3
"""Targeted VeyraSub 0.6.0 native-GUI smoke (not a full suite).

Covers only this release's changed paths:
  * root VeyraSub.exe launch (no old bin\\veyrasub.exe needed)
  * default resource root = <app>\\data (linked here to the workspace's
    existing recognition bundle for the test only; nothing is copied into
    the software tree/package) and resource counters populated
  * main.tray hides the main window while the process keeps running
  * X/WM_CLOSE exits the GUI cleanly
  * GUI binary carries the embedded icon resource

The resource chooser/import dialogs are not driven here; validation and
import behavior are covered by the Rust resources/backend tests instead.

Run with the bundled runtime:
    runtime\\python.exe tests\\qa060_focus_test.py
QA output: .cache\\qa\\0.6.0\\
"""
from __future__ import annotations

import ctypes
import json
import shutil
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
sys.path.insert(0, str(HERE))
import gui_harness as H  # noqa: E402

QA = ROOT / ".cache" / "qa" / "0.6.0"
APP = QA / "app"
LOGS = QA / "logs"
REPORTS = QA / "reports"
ROOT_EXE = ROOT / "VeyraSub.exe"
CORE = ROOT / "bin" / "veyrasub-core.exe"
DATA_PARENT = ROOT.parent / "data"


def stage():
    for d in (APP, QA / "logs", QA / "reports"):
        d.mkdir(parents=True, exist_ok=True)
    if APP.exists():
        # Remove the old data junction without following it.
        data = APP / "data"
        if data.exists():
            try:
                import _winapi
                _winapi.RemoveDirectory(str(data))
            except Exception:
                shutil.rmtree(data, ignore_errors=True)
        H.safe_remove_tree(APP)
    (APP / "bin").mkdir(parents=True)
    shutil.copy2(ROOT_EXE, APP / "VeyraSub.exe")
    shutil.copy2(CORE, APP / "bin" / "veyrasub-core.exe")
    H.clone_runtime(ROOT / "runtime", APP / "runtime")
    H.clone_tree_hardlink(ROOT / "assets", APP / "assets")
    cfg = H.default_config()
    cfg["resource_dir"] = ""
    H.write_json(APP / "config.json", cfg)
    # Test-only link to the existing workspace recognition bundle.
    H.make_junction(APP / "data", DATA_PARENT / "GameSub")
    for rel in ("runtime/instance.json", "runtime/gui-test-port.txt"):
        p = APP / rel
        if p.exists():
            p.unlink()


class QAReport:
    def __init__(self):
        self.items = []

    def add(self, name, ok, detail=""):
        self.items.append({"name": name, "ok": bool(ok), "detail": str(detail)})
        print(("PASS " if ok else "FAIL ") + name + (" :: " + str(detail) if detail else ""), flush=True)

    def save(self):
        path = REPORTS / "qa060_gui_focus.json"
        H.write_json(path, {"items": self.items, "passed": sum(1 for i in self.items if i["ok"]),
                            "failed": sum(1 for i in self.items if not i["ok"])})
        return path


def pe_has_icon(exe: Path) -> bool:
    data = exe.read_bytes()
    # RT_GROUP_ICON = 14 / RT_ICON = 3; proper check via LoadLibraryExW below.
    k32 = ctypes.WinDLL("kernel32", use_last_error=True)
    k32.LoadLibraryExW.argtypes = [ctypes.c_wchar_p, ctypes.c_void_p, ctypes.c_uint32]
    k32.LoadLibraryExW.restype = ctypes.c_void_p
    k32.FindResourceW.argtypes = [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p]
    k32.FindResourceW.restype = ctypes.c_void_p
    k32.FreeLibrary.argtypes = [ctypes.c_void_p]
    h = k32.LoadLibraryExW(str(exe), None, 0x2)  # LOAD_LIBRARY_AS_DATAFILE
    if not h:
        return False
    try:
        # Group icon resource id 1, type 14
        return bool(k32.FindResourceW(h, ctypes.c_void_p(1), ctypes.c_void_p(14)))
    finally:
        k32.FreeLibrary(h)


def run():
    stage()
    qa = QAReport()
    qa.add("root VeyraSub.exe exists + core in bin", ROOT_EXE.is_file() and CORE.is_file())
    qa.add("GUI PE contains RT_GROUP_ICON id 1", pe_has_icon(ROOT_EXE))
    app = H.GuiApp(APP / "VeyraSub.exe", args=["--app-dir", str(APP), "--verbose"],
                   name="qa060_focus", cwd=str(APP), restrict_path=True, log_dir=LOGS)
    api = None
    try:
        app.start()
        api, _raw, err = H.connect_gui_api(APP, gui_pid=app.pid, timeout=25.0)
        qa.add("GUI test API reachable via root exe", api is not None, err)
        if api is None:
            print(app.log_tail(2000))
            return qa
        main_hwnd = app.wait_main_window(15.0)
        qa.add("main window visible", bool(main_hwnd))
        raw, err = api.get_state()
        view = H.state_view(raw) if raw else {}
        qa.add("idle state", view.get("status") == "idle", view.get("status_raw"))
        # resource counters (may load shortly after startup)
        deadline = time.time() + 8
        resource_seen = None
        keys = []
        while time.time() < deadline:
            raw, _ = api.get_state()
            if raw:
                keys = sorted(raw.keys())
                r = raw.get("resources") if isinstance(raw.get("resources"), dict) else raw
                total = r.get("resources_total", raw.get("resources_total"))
                loaded = r.get("resources_loaded", raw.get("resources_loaded"))
                if total:
                    resource_seen = (loaded, total)
                    break
            time.sleep(0.2)
        qa.add("default resource root <app>\\data linked to real bundle is discovered (resources_total > 0)",
               bool(resource_seen), f"counts={resource_seen} keys={keys}")
        hits = api.hits("main")
        ids = [h.get("id") for h in hits]
        qa.add("new controls present: main.tray, main.resources.choose/import",
               all(x in ids for x in ("main.tray", "main.resources.choose", "main.resources.import")),
               f"ids={ids}")
        # Hide to tray
        res = H.GuiDriver(api, app.pid, app).click_hit("main.tray", window="main")
        qa.add("click main.tray dispatched", bool(res.get("ok")), res)
        time.sleep(0.6)
        main_visible = bool(app.wait_main_window(0.5))
        qa.add("main window hidden after hide-to-tray", not main_visible)
        qa.add("process still alive after hiding", app.alive())
        raw2, err2 = api.get_state()
        status_after = H.state_view(raw2).get("status") if raw2 else "?"
        qa.add("GUI still responsive while hidden to tray", raw2 is not None, status_after)
        # Second launch should restore the existing main window (single instance).
        second = H.GuiApp(APP / "VeyraSub.exe", args=["--app-dir", str(APP)],
                          name="qa060_second_instance", cwd=str(APP), restrict_path=True, log_dir=LOGS)
        try:
            second.start()
            deadline = time.time() + 8
            restored = False
            while time.time() < deadline:
                if H.find_window(H.MAIN_CLASS, pid=app.pid, visible_only=True):
                    restored = True
                    break
                time.sleep(0.15)
            qa.add("launching a second instance restores the hidden main window", restored,
                   f"second_rc={second.poll()} first_alive={app.alive()}")
            qa.add("second instance exits (single instance)", second.wait(6) is not None or not second.alive())
        finally:
            if second.alive():
                second.kill_tree("second-instance cleanup")
            second.close()
        # X closes/exits gracefully (planned behavior for 0.6.0)
        driver = H.GuiDriver(api, app.pid, app)
        hwnd = driver.main_hwnd()
        qa.add("main window visible again before close test", bool(hwnd))
        if hwnd:
            H._post(hwnd, 0x0010, 0, 0)  # WM_CLOSE
            exited = app.wait(12)
            qa.add("WM_CLOSE exits the app cleanly", exited == 0 and not app.alive(), f"rc={app.rc}")
    finally:
        if app.alive():
            app.kill_tree("qa060 cleanup")
        app.close()
        log = app.text()
        if log:
            (LOGS / "qa060_focus_tail.txt").write_text(log[-6000:], encoding="utf-8")
    return qa


if __name__ == "__main__":
    report = run()
    path = report.save()
    print("report:", path)
    sys.exit(1 if any(not i["ok"] for i in report.items) else 0)
