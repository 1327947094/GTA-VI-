#!/usr/bin/env python3
"""0.6.1 最终包候选 最小 root 启动核对（qa-dev，2026-12-25）。

* 来源：`.cache\\qa\\0.6.1\\final_pkg_candidate\\VeyraSub`（只读；不改原解压）。
* 复制到 `.cache\\qa\\0.6.1\\pkg_smoke\\app`；仅把 **test copy** 的 `bin\\veyrasub-core.exe`
  互斥量名等长改成 `Local\\VeyraSubFinalZZ`（避开用户旧实例），同时记录原样哈希。
* 用 **copy 自带的 runtime**（`<copy>\\runtime\\python.exe`，PATH 限制为 System32），
  隔离 `--app-dir <copy>`；`data` 用测试专用 junction 指向工作区既有识别资源（不打包资源）。
* 步骤：root GUI 主窗可见 → GUI test API 可达 → 点击 `main.start_stop` 启动字幕（真实
  runtime worker）→ 确认状态/资源加载、确认子进程 python 来自 copy 的 runtime、
  worker 命令行是 `-m gamesub ... veyra-worker` → PrintWindow 截图 → `main.exit` 退出。
* 报告：`.cache\\qa\\0.6.1\\reports\\qa061_pkg_smoke.json`；截图 `.cache\\qa\\0.6.1\\pkg_smoke\\shots\\`。

只做最小核对，不重跑 33 项 qa061 场景。运行：runtime\\python.exe tests\\qa061_pkg_smoke.py
"""
from __future__ import annotations

import hashlib
import json
import os
import shutil
import subprocess
import sys
import time
import ctypes
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
sys.path.insert(0, str(HERE))
import gui_harness as H  # noqa: E402

QA = ROOT / ".cache" / "qa" / "0.6.1"
CANDIDATE = QA / "final_pkg_candidate" / "VeyraSub"
SMOKE = QA / "pkg_smoke"
APP = SMOKE / "app"
LOGS = SMOKE / "logs"
SHOTS = SMOKE / "shots"
REPORTS = QA / "reports"
DATA_TARGET = ROOT.parent / "data" / "GameSub"

NEEDLE = "Local\\VeyraSubOverlay".encode("utf-16-le") + b"\x00\x00"
QA_MUTEX = "Local\\VeyraSubFinalZZ".encode("utf-16-le") + b"\x00\x00"  # 21 chars, same byte length
EXPECT_ROOT = "E6FCE0BDAEF0B1CE82E897E0E0546276283D4A033E9404DC69DCB505CBAA3915"
EXPECT_CORE = "CE429F49D39DE250920B8FAE22DAEADF5048B1A60352E727DE5C2DFF5AB0A504"

CHECKS: list[dict] = []


def add(name: str, ok: bool, detail="") -> bool:
    CHECKS.append({"name": name, "ok": bool(ok), "detail": str(detail)})
    print(("PASS " if ok else "FAIL ") + name + ((" :: " + str(detail)) if detail != "" else ""), flush=True)
    return bool(ok)


def sha256(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


class _PBI(ctypes.Structure):
    _fields_ = [("Reserved1", ctypes.c_void_p), ("PebBaseAddress", ctypes.c_void_p),
                ("Reserved2", ctypes.c_void_p * 2), ("UniqueProcessId", ctypes.c_void_p),
                ("Reserved3", ctypes.c_void_p)]


def process_cmdline(pid: int) -> str:
    """Read another process's command line via PEB (NtQueryInformationProcess + ReadProcessMemory).

    沙箱里 Get-CimInstance Win32_Process 会“拒绝访问”，所以不用 WMI。
    """
    try:
        k = ctypes.WinDLL("kernel32", use_last_error=True)
        ntdll = ctypes.WinDLL("ntdll")
        k.OpenProcess.restype = ctypes.c_void_p
        k.OpenProcess.argtypes = [ctypes.c_uint32, ctypes.c_int, ctypes.c_uint32]
        k.ReadProcessMemory.argtypes = [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p,
                                        ctypes.c_size_t, ctypes.POINTER(ctypes.c_size_t)]
        ntdll.NtQueryInformationProcess.argtypes = [ctypes.c_void_p, ctypes.c_uint32, ctypes.c_void_p,
                                                    ctypes.c_uint32, ctypes.POINTER(ctypes.c_uint32)]
        h = k.OpenProcess(0x1000 | 0x0010, 0, int(pid))  # QUERY_LIMITED_INFORMATION | VM_READ
        if not h:
            return ""
        try:
            pbi = _PBI()
            ret = ctypes.c_uint32()
            if ntdll.NtQueryInformationProcess(h, 0, ctypes.byref(pbi), ctypes.sizeof(pbi), ctypes.byref(ret)) != 0:
                return ""

            def read(addr: int, n: int) -> bytes:
                buf = ctypes.create_string_buffer(n)
                got = ctypes.c_size_t()
                ok = k.ReadProcessMemory(h, ctypes.c_void_p(addr), buf, n, ctypes.byref(got))
                return buf.raw[:got.value] if ok else b""

            peb = read(pbi.PebBaseAddress, 0x40)
            if len(peb) < 0x28:
                return ""
            pp = int.from_bytes(peb[0x20:0x28], "little")
            par = read(pp, 0x100)
            if len(par) < 0x80:
                return ""
            ln = int.from_bytes(par[0x70:0x72], "little")
            ptr = int.from_bytes(par[0x78:0x80], "little")
            return read(ptr, ln).decode("utf-16-le", "replace")
        finally:
            k.CloseHandle(h)
    except Exception as exc:
        print("process_cmdline failed:", exc, flush=True)
        return ""


def stage() -> dict:
    info = {}
    if not CANDIDATE.is_dir():
        raise RuntimeError(f"candidate missing: {CANDIDATE}")
    SMOKE.mkdir(parents=True, exist_ok=True)
    if APP.exists():
        d = APP / "data"
        if d.exists() and os.path.isjunction(d):
            try:
                import _winapi
                _winapi.RemoveDirectory(str(d))
            except Exception:
                pass
        H.safe_remove_tree(APP)
    for d in (LOGS, SHOTS, REPORTS):
        d.mkdir(parents=True, exist_ok=True)
    # robocopy /E（复制目录树；0-7 为成功）
    r = subprocess.run(["robocopy", str(CANDIDATE), str(APP), "/E", "/COPY:DAT", "/NFL", "/NDL", "/NJH", "/NJS", "/NP"],
                       capture_output=True, text=True, timeout=600)
    info["robocopy_rc"] = int(r.returncode)
    if r.returncode >= 8:
        raise RuntimeError(f"robocopy failed rc={r.returncode}: {(r.stdout or '')[-500:]} {(r.stderr or '')[-500:]}")
    # 原解压 & 复制件哈希
    info["candidate_root_sha"] = sha256(CANDIDATE / "VeyraSub.exe")
    info["candidate_core_sha"] = sha256(CANDIDATE / "bin" / "veyrasub-core.exe")
    info["copy_root_sha"] = sha256(APP / "VeyraSub.exe")
    info["copy_core_sha_before_patch"] = sha256(APP / "bin" / "veyrasub-core.exe")
    # 只改 test copy 的 core 互斥量（等长）
    core = APP / "bin" / "veyrasub-core.exe"
    data = core.read_bytes()
    info["mutex_occurrences_before"] = data.count(NEEDLE)
    if data.count(NEEDLE) != 1:
        raise RuntimeError(f"mutex needle count = {data.count(NEEDLE)} (expected 1)")
    core.write_bytes(data.replace(NEEDLE, QA_MUTEX))
    info["copy_core_sha_after_patch"] = sha256(core)
    # 清理复制时可能带过来的运行时残留（若候选里有）
    for rel in ("runtime/instance.json", "runtime/gui-test-port.txt", "runtime/gui-core.log", "runtime/mock_record.json"):
        p = APP / rel
        if p.exists():
            try:
                p.unlink()
                info.setdefault("removed_leftovers", []).append(rel)
            except Exception:
                pass
    info["exists_runtime_python"] = (APP / "runtime" / "python.exe").is_file()
    info["exists_worker_files"] = (APP / "runtime" / "app" / "gamesub" / "__main__.py").is_file()
    # 测试专用资源 junction（不复制资源，也不写入软件交付目录）
    if DATA_TARGET.is_dir():
        H.make_junction(APP / "data", DATA_TARGET)
        info["data_junction"] = str(DATA_TARGET)
    return info


def main() -> int:
    H.enable_dpi_awareness()
    info = stage()
    print("stage:", json.dumps({k: v for k, v in info.items() if k != "candidate_root_sha"}, ensure_ascii=False), flush=True)
    add("test copy root exe SHA256 == package candidate E6FC…3915; core pre-patch == CE429F…A504",
        info["copy_root_sha"].lower() == EXPECT_ROOT.lower() and info["copy_core_sha_before_patch"].lower() == EXPECT_CORE.lower()
        and info["candidate_root_sha"].lower() == EXPECT_ROOT.lower() and info["candidate_core_sha"].lower() == EXPECT_CORE.lower(),
        f"root={info['copy_root_sha'][:12]}… core={info['copy_core_sha_before_patch'][:12]}…")
    add("test copy core mutex renamed in place (1 occurrence → QA name, same length 44 bytes)",
        info.get("mutex_occurrences_before") == 1 and info["copy_core_sha_after_patch"] != info["copy_core_sha_before_patch"],
        f"patched_core_sha={info['copy_core_sha_after_patch'][:16]}…")
    add("test copy carries bundled runtime python.exe + runtime\\app\\gamesub", info["exists_runtime_python"] and info["exists_worker_files"])

    app = H.GuiApp(APP / "VeyraSub.exe", args=["--app-dir", str(APP)], name="pkg_smoke",
                   cwd=str(APP), restrict_path=True, log_dir=LOGS)
    api = None
    driver = None
    raw = None
    try:
        app.start()
        info["gui_pid"] = app.pid
        api, raw, err = H.connect_gui_api(APP, gui_pid=app.pid, timeout=25.0)
        add("root main window visible + GUI test API (/api/gui-state) reachable on the copied package",
            api is not None and bool(app.wait_main_window(15.0)),
            f"err={err} hwnd={app.wait_main_window(2.0) if api is not None else None}")
        if api is None:
            return 1
        driver = H.GuiDriver(api, app.pid, app)
        v = H.state_view(raw) if raw else {}
        info["idle_state"] = {k: v.get(k) for k in ("status", "status_raw", "resources_loaded", "resources_total", "worker", "selected_device")}
        info["state_keys"] = sorted(raw.keys()) if isinstance(raw, dict) else None
        hits = api.hits("main")
        ids = [h.get("id") for h in hits]
        info["main_hits"] = ids
        (LOGS / "main_hits_idle.json").write_text(json.dumps(hits, ensure_ascii=False, indent=1), encoding="utf-8")
        print("idle:", json.dumps(info["idle_state"], ensure_ascii=False, default=str), flush=True)
        print("main hits:", ids, flush=True)
        mh = app.wait_main_window(5.0)
        if mh:
            try:
                H.capture_window(mh, path=SHOTS / "pkg_main_idle.png", allow_fallback=True)
                info["idle_shot"] = str(SHOTS / "pkg_main_idle.png")
            except Exception as exc:
                print("idle shot failed:", exc)
        add("idle state reachable: status Idle, resources listed (worker not started yet)",
            v.get("status") == "idle", f"status={v.get('status')} raw={v.get('status_raw')} hits={ids[:8]}")
        add("main.start_stop control is present", "main.start_stop" in ids)

        # --- 启动字幕（GUI 会用 copy 自带 runtime / bin core / 隔离 app-dir 的 manifest 路径）---
        res = driver.click_hit("main.start_stop", window="main", settle=0.25, timeout=4.0)
        t0 = time.time()
        vr, e1, err1 = api.wait_view(lambda vv: vv.get("status") == "running" and bool(vv.get("backend_pid")), timeout=25.0)
        info["start_click_ok"] = bool(res.get("ok"))
        info["start_seconds"] = round(time.time() - t0, 2)
        add("click main.start_stop → GUI status Running with backend pid", bool(res.get("ok")) and vr is not None,
            f"click_ok={res.get('ok')} elapsed={info['start_seconds']}s status={(vr or {}).get('status')} backend_pid={(vr or {}).get('backend_pid')} err={err1}")
        if vr is None:
            print(app.log_tail(2000), flush=True)
            return 1
        info["backend_pid"] = vr.get("backend_pid")
        info["backend_url"] = vr.get("backend_url")
        # 等 GUI 状态 / 核心 API 的资源加载
        loaded = None
        st = None
        for _ in range(240):  # up to ~60s: wait until all resources loaded (worker 运行中) or timeout
            raw2, _ = api.get_state()
            if raw2:
                loaded = raw2.get("resources_loaded")
                total = raw2.get("resources_total")
                worker_txt = str(raw2.get("worker") or "")
                if isinstance(loaded, int) and isinstance(total, int) and loaded >= total and loaded >= 3:
                    st = raw2
                    break
                if "运行中" in worker_txt and isinstance(loaded, int) and loaded >= 3:
                    st = raw2
                    break
            time.sleep(0.25)
        info["gui_running_state"] = {k: (st or {}).get(k) for k in ("status", "worker", "worker_detail", "resources_loaded", "resources_total", "selected_device", "selected_device_name", "packets_sent", "backend_pid")}
        info["resources_loaded"] = (st or {}).get("resources_loaded")
        info["resources_total"] = (st or {}).get("resources_total")
        print("running:", json.dumps(info["gui_running_state"], ensure_ascii=False, default=str), flush=True)
        add("click start → core loads all resources through the copied package's runtime/data (resources_loaded == total, worker 运行中)",
            bool(st) and (st.get("resources_loaded") or 0) >= 3 and (st.get("resources_loaded") or 0) == st.get("resources_total")
            and "运行中" in str(st.get("worker") or ""),
            f"loaded={info['resources_loaded']} total={info['resources_total']} worker={str((st or {}).get('worker'))[:80]} detail={str((st or {}).get('worker_detail'))[:80]}")

        # --- 子进程与命令行（确认 worker 用的 python 来自 copy runtime）---
        time.sleep(0.8)
        desc = H.related_descendants(app.pid)
        info["descendants"] = desc
        info["images"] = {str(p["pid"]): H.process_image_path(p["pid"]) for p in desc}
        info["cmdlines"] = {str(p["pid"]): process_cmdline(p["pid"]) for p in desc}
        print("descendants:", [(p.get("pid"), p.get("name")) for p in desc], flush=True)
        for p in desc:
            print("  proc:", p.get("pid"), p.get("name"), "|", info["images"].get(str(p["pid"])), "|", str(info["cmdlines"].get(str(p["pid"])))[:400], flush=True)
        runtime_dir = str(APP / "runtime").lower()
        py_rows = [{"pid": p["pid"], "name": p.get("name"), "image": info["images"].get(str(p["pid"]), ""),
                    "cmdline": info["cmdlines"].get(str(p["pid"]), "")}
                   for p in desc if str(p.get("name") or "").lower() == "python.exe"]
        worker_rows = [r for r in py_rows if "veyra-worker" in r["cmdline"] and "gamesub" in r["cmdline"]]
        add("real worker process is running from the copied package's bundled runtime (ExecutablePath under <copy>\\runtime, cmdline -m gamesub … veyra-worker)",
            bool(py_rows) and all(str(r["image"]).lower().startswith(runtime_dir) for r in py_rows) and bool(worker_rows),
            f"python rows={[(r['pid'], r['image']) for r in py_rows][:3]} worker_cmdlines={[r['cmdline'][:220] for r in worker_rows][:2]}")
        core_rows = [{"pid": p["pid"], "image": info["images"].get(str(p["pid"]), "")} for p in desc
                     if str(p.get("name") or "").lower() == "veyrasub-core.exe"]
        add("core child is the test-copy bin\\veyrasub-core.exe (mutex-patched copy)",
            bool(core_rows) and all(os.path.normcase(r["image"]) == os.path.normcase(str(APP / "bin" / "veyrasub-core.exe")) for r in core_rows),
            f"core rows={[(r['pid'], r['image']) for r in core_rows][:2]} cmdline={str(info['cmdlines'].get(str(core_rows[0]['pid']), ''))[:200] if core_rows else ''}")

        # 截图（主窗 running）
        mh = app.wait_main_window(3.0)
        if mh:
            try:
                H.capture_window(mh, path=SHOTS / "pkg_main_running.png", allow_fallback=True)
                info["running_shot"] = str(SHOTS / "pkg_main_running.png")
            except Exception as exc:
                print("running shot failed:", exc)

        # 记录核心 API /api/state 的只读摘要（若 backend_url 可用）
        try:
            url = vr.get("backend_url")
            if url:
                hcode = url.rstrip("/") + "/api/state"
                status, obj, text, _hdr, herr = H.http_json(hcode, timeout=4.0)
                info["core_state_http"] = status
                if isinstance(obj, dict):
                    cs = obj.get("status") or {}
                    info["core_state_summary"] = {
                        "version": obj.get("version"),
                        "worker": cs.get("worker"),
                        "capture": cs.get("capture"),
                        "resources_loaded": cs.get("resources_loaded"),
                        "resources_total": cs.get("resources_total"),
                        "packets_sent": cs.get("packets_sent"),
                        "last_error": cs.get("last_error"),
                    }
                    print("core state:", json.dumps(info["core_state_summary"], ensure_ascii=False, default=str)[:500], flush=True)
        except Exception as exc:
            info["core_state_error"] = repr(exc)

        # --- 退出 ---
        ex = driver.click_hit("main.exit", window="main", settle=0.3, timeout=4.0)
        rc = app.wait(12)
        info["exit_rc"] = rc
        info["exit_click_ok"] = bool(ex.get("ok"))
        if rc is None:
            app.kill_tree("pkg smoke cleanup")
            rc = app.poll()
        time.sleep(0.4)
        left = H.related_descendants(app.pid) if app.poll() is not None else []
        add("main.exit → GUI exits rc=0; no leftover core/worker child processes",
            rc == 0 and not left, f"rc={rc} exit_click_ok={info['exit_click_ok']} left={left}")
        info["instance_exists_after_exit"] = (APP / "runtime" / "instance.json").exists()
        # 日志文件清单（打包 GUI 通常写 logs 或 runtime 日志）
        info["app_log_files"] = [str(p.relative_to(APP)) for p in APP.rglob("*.log") if p.is_file() and "runtime\\libs" not in str(p)][:15]
    except Exception as exc:
        import traceback
        traceback.print_exc()
        add("pkg smoke completed without exception", False, repr(exc))
    finally:
        try:
            if app.alive():
                try:
                    app.kill_tree("pkg smoke finally")
                except Exception:
                    pass
            desc = app.related_descendants()
            if desc:
                add("no leftover descendants after cleanup", False, str(desc)[:300])
            app.close()
            try:
                (LOGS / "gui_stdout_tail.txt").write_text(app.text()[-6000:], encoding="utf-8")
            except Exception:
                pass
        except Exception as exc:
            print("cleanup note:", exc, flush=True)

    passed = sum(1 for c in CHECKS if c["ok"])
    failed = sum(1 for c in CHECKS if not c["ok"])
    report = {"generated": time.strftime("%Y-%m-%d %H:%M:%S"), "candidate": str(CANDIDATE), "app": str(APP),
              "info": info, "checks": CHECKS, "passed": passed, "failed": failed}
    H.write_json(REPORTS / "qa061_pkg_smoke.json", report)
    print(f"\nresult: passed={passed} failed={failed} report={REPORTS / 'qa061_pkg_smoke.json'}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
