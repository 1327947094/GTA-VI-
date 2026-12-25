#!/usr/bin/env python3
"""0.6.1 最小 root GUI smoke（定向，非全量）：

* 根 `VeyraSub.exe`（0.6.1 构建）在隔离的 `.cache\\qa\\0.6.1\\root_smoke\\app` 下启动，
  `bin\\veyrasub-core.exe` 放 0.6.1 修复版 core 的 QA 互斥量副本（不碰 bin 里的发布物，也不受用户旧实例影响；
  根 exe 的 `--core` 是“转发给核心 CLI”的开关，不能用于 GUI 启动）；
* 主窗可见 + GUI test API 可达 + 状态正常；
* 打开原生编辑器：仅选中音乐区时出现 `toolbar.music.lyrics.minus/plus`（显示“3 条”），
  其他区选中时不存在；+ 到 7 时 + 禁用、− 到 1 时 − 禁用；回到 3 后保存 → config.json
  `regions.music.lyric_lines == 3`，重新打开编辑器仍显示 3；
* 退出后进程 rc=0、无子进程残留，附截图（PrintWindow）与日志。

运行：runtime\\python.exe tests\\qa061_root_smoke.py   （输出 .cache\\qa\\0.6.1\\reports\\qa061_root_smoke.json）
"""
from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
sys.path.insert(0, str(HERE))
import gui_harness as H  # noqa: E402

QA = ROOT / ".cache" / "qa" / "0.6.1"
SMOKE = QA / "root_smoke"
APP = SMOKE / "app"
LOGS = SMOKE / "logs"
SHOTS = SMOKE / "shots"
REPORTS = QA / "reports"
ROOT_EXE = ROOT / "VeyraSub.exe"
CORE_SOURCE_CANDIDATES = [ROOT / "target" / "release" / "veyrasub-core.exe", ROOT / "bin" / "veyrasub-core.exe"]
DATA_LINK_TARGET = ROOT.parent / "data" / "GameSub"
NEEDLE = "Local\\VeyraSubOverlay".encode("utf-16-le") + b"\x00\x00"
QA_MUTEX = "Local\\VeyraSubRootSmokeZZ".encode("utf-16-le") + b"\x00\x00"  # 21 chars, same length as original

CHECKS: list[dict] = []


def add(name: str, ok: bool, detail="") -> bool:
    CHECKS.append({"name": name, "ok": bool(ok), "detail": str(detail)})
    print(("PASS " if ok else "FAIL ") + name + (" :: " + str(detail) if detail != "" else ""), flush=True)
    return bool(ok)


def sha256(path: Path) -> str:
    import hashlib
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for c in iter(lambda: f.read(1 << 20), b""):
            h.update(c)
    return h.hexdigest()


def stage(core_source: Path | None = None) -> tuple[Path, Path]:
    SMOKE.mkdir(parents=True, exist_ok=True)
    if APP.exists():
        data = APP / "data"
        if data.exists() and os.path.isjunction(data):
            try:
                import _winapi
                _winapi.RemoveDirectory(str(data))
            except Exception:
                pass
        H.safe_remove_tree(APP)
    for d in (APP, LOGS, SHOTS, REPORTS):
        d.mkdir(parents=True, exist_ok=True)
    (APP / "bin").mkdir(exist_ok=True)
    shutil.copy2(ROOT_EXE, APP / "VeyraSub.exe")
    # the QA core: prefer the fresh qa061 QA copy; else build one from the newest core build
    qa_core = QA / "qa061" / "veyrasub-core-qa.exe"
    if core_source is None and qa_core.is_file():
        core = qa_core
    else:
        src = core_source
        if src is None:
            cands = [p for p in CORE_SOURCE_CANDIDATES if p.is_file()]
            src = max(cands, key=lambda p: p.stat().st_mtime)
        data = src.read_bytes()
        assert data.count(NEEDLE) == 1, "互斥量名字节出现次数 != 1"
        core = SMOKE / "veyrasub-core-qa.exe"
        core.write_bytes(data.replace(NEEDLE, QA_MUTEX))
    # keep a copy beside the root exe as well (the GUI may look next to its own binary)
    shutil.copy2(core, APP / "bin" / "veyrasub-core.exe")
    H.clone_runtime(ROOT / "runtime", APP / "runtime")
    H.clone_tree_hardlink(ROOT / "assets", APP / "assets")
    cfg = H.default_config()
    H.write_json(APP / "config.json", cfg)
    # test-only link to the existing workspace recognition bundle (nothing copied into the software tree)
    if DATA_LINK_TARGET.is_dir():
        try:
            H.make_junction(APP / "data", DATA_LINK_TARGET)
        except Exception as exc:
            print("junction data skipped:", exc)
    # 这些是克隆 runtime 时从工作区 runtime 带来的旧 QA 残留，清掉以免误当成本次运行的日志/记录
    for rel in ("runtime/instance.json", "runtime/gui-test-port.txt", "runtime/gui-core.log", "runtime/mock_record.json"):
        p = APP / rel
        if p.exists():
            p.unlink()
    return core, APP


def find_hit(hits, hid):
    for h in hits:
        if h.get("id") == hid:
            return h
    return None


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--core-source", default=None)
    args = ap.parse_args()
    H.enable_dpi_awareness()
    core, app_dir = stage(Path(args.core_source) if args.core_source else None)
    info = {"root_exe": str(ROOT_EXE), "root_exe_bytes": ROOT_EXE.stat().st_size,
            "root_exe_mtime": time.strftime("%Y-%m-%d %H:%M:%S", time.localtime(ROOT_EXE.stat().st_mtime)),
            "root_exe_sha256": sha256(ROOT_EXE), "core_copy": str(core), "core_copy_sha256": sha256(core)}
    print("root:", json.dumps(info, ensure_ascii=False), flush=True)
    # core version string (same binary the GUI will launch)
    try:
        out = subprocess.run([str(core), "--version"], capture_output=True, text=True, timeout=10)
        ver = (out.stdout or out.stderr).strip()
        add("core (QA copy) --version prints veyrasub 0.6.1", "0.6.1" in ver, ver)
        info["core_version"] = ver
    except Exception as exc:
        add("core --version runs", False, repr(exc))

    # NOTE: 根 exe 把 `--core` 视为“旧核心 CLI 转发”标志（见 src/bin/veyrasub.rs），不能用于桌面 GUI。
    # GUI 默认找同级或 bin\ 下的 veyrasub-core.exe —— 所以把 QA core 副本放进 APP\bin\ 即可。
    app = H.GuiApp(APP / "VeyraSub.exe", args=["--app-dir", str(APP), "--verbose"],
                   name="qa061_root_smoke", cwd=str(APP), restrict_path=True, log_dir=LOGS)
    api = None
    driver = None
    raw = None
    try:
        app.start()
        api, raw, err = H.connect_gui_api(APP, gui_pid=app.pid, timeout=25.0)
        add("root GUI test API reachable (/api/gui-state)", api is not None, err)
        if api is None:
            print(app.log_tail(2000), flush=True)
            return 1
        driver = H.GuiDriver(api, app.pid, app)
        main_hwnd = app.wait_main_window(15.0)
        add("root main window visible", bool(main_hwnd), f"hwnd={main_hwnd}")
        if main_hwnd:
            p = SHOTS / "root_main_idle.png"
            try:
                ci = H.capture_window(main_hwnd, path=p, allow_fallback=True)
                info["main_shot"] = str(p)
                print("main shot:", ci.get("method"), (ci.get("stats") or {}).get("blank"), flush=True)
            except Exception as exc:
                print("main shot failed:", exc)
        v = H.state_view(raw) if raw else {}
        info["state_keys"] = sorted(raw.keys()) if isinstance(raw, dict) else None
        print("state summary:", json.dumps({k: v.get(k) for k in ("status", "status_raw", "selected_device", "dpi_scale") if k in v}, ensure_ascii=False, default=str)[:500], flush=True)
        ver_in_state = raw.get("version") if isinstance(raw, dict) else None
        info["version_in_state"] = ver_in_state
        # /api/gui-state 没有 version 字段；用根 exe 哈希 + QA core 的 --version 判定构建身份。
        add("root exe is the 0.6.1 build (SHA256 e6fc…3915, 17:00:26) and its core copy reports 'veyrasub 0.6.1'",
            info["root_exe_sha256"] == "e6fce0bdaef0b1ce82e897e0e0546276283d4a033e9404dc69dcb505cbaa3915"
            and "0.6.1" in info.get("core_version", ""),
            f"root_sha={info['root_exe_sha256'][:12]}… core_version={info.get('core_version')!r}")

        hwnds = {w["title"]: w for w in H.enum_windows(app.pid, visible_only=True)}
        info["visible_titles"] = list(hwnds)[:10]
        # --- open editor ---
        res = driver.click_hit("main.settings", window="main", settle=0.3, timeout=4.0)
        eh = app.wait_editor_window(8.0)
        vv, e2, last_err = api.wait_view(lambda vv: bool(vv.get("editor_open")), timeout=4.0)
        add("click main.settings opens native editor (draft present)", bool(res.get("ok")) and bool(eh) and vv is not None and isinstance((vv or {}).get("draft"), dict),
            f"click_ok={res.get('ok')} hwnd={eh} err={(vv or {}).get('error') if False else ''}")
        if vv is None:
            print(app.log_tail(1500), flush=True)
            return 1
        hits = api.hits("editor")
        ids = [h.get("id") for h in hits]
        info["editor_hit_ids_count"] = len(ids)
        (LOGS / "editor_hits_initial.json").write_text(json.dumps(hits, ensure_ascii=False, indent=1), encoding="utf-8")
        # default selected = talk -> no lyrics stepper
        add("lyrics stepper is NOT shown while default (talk) region is selected",
            find_hit(hits, "toolbar.music.lyrics.minus") is None and find_hit(hits, "toolbar.music.lyrics.plus") is None,
            f"selected={vv.get('selected')}")
        # capture editor initial
        hwnd_ed = eh
        if hwnd_ed:
            try:
                p = SHOTS / "root_editor_initial.png"
                H.capture_window(hwnd_ed, path=p, allow_fallback=True)
                info["editor_initial_shot"] = str(p)
            except Exception as exc:
                print("editor shot failed:", exc)

        # select music region
        mv = find_hit(hits, "region.music.move")
        add("editor has region.music.move hit", mv is not None, str(mv)[:300] if mv else "")
        res = driver.click_hit("region.music.move", window="editor", settle=0.28, timeout=4.0)
        vv, e3, last_err = api.wait_view(lambda vv: find_hit(vv.get("hits", []), "toolbar.music.lyrics.minus") is not None, timeout=3.0)
        hits = api.hits("editor")
        minus = find_hit(hits, "toolbar.music.lyrics.minus")
        plus = find_hit(hits, "toolbar.music.lyrics.plus")
        # hits 的 label 是 aria 文本（“减少显示歌词条数”…），显示的“3 条”在 value 字段里
        add("selecting music region shows toolbar.music.lyrics.minus/plus with value '3 条'",
            minus is not None and plus is not None and str((plus or {}).get("value", "")) == "3 条" and str((minus or {}).get("value", "")) == "3 条",
            f"minus_value={(minus or {}).get('value')!r}; plus_value={(plus or {}).get('value')!r}")
        (LOGS / "editor_hits_music.json").write_text(json.dumps(hits, ensure_ascii=False, indent=1), encoding="utf-8")
        # stepper labels around control
        for h in hits:
            if str(h.get("id", "")).startswith("toolbar.music.lyrics"):
                print("  hit:", {k: h.get(k) for k in ("id", "label", "disabled", "x", "y", "w", "h")}, flush=True)

        def cur_lines():
            raw2, _e = api.get_state()
            draft = (raw2 or {}).get("draft") or {}
            return ((draft.get("regions") or {}).get("music") or {}).get("lyric_lines")

        def hit_now(hid):
            return find_hit(api.hits("editor"), hid)

        if minus is not None and plus is not None and res.get("ok"):
            add("music region select leaves lyric_lines draft == 3", cur_lines() == 3, cur_lines())
            # click + four times to reach 7
            ok_plus = True
            for _ in range(4):
                rr = driver.click_hit("toolbar.music.lyrics.plus", window="editor", settle=0.22, timeout=4.0)
                ok_plus = ok_plus and bool(rr.get("ok"))
                time.sleep(0.05)
            time.sleep(0.25)
            lines7 = cur_lines()
            add("click + four times -> draft lyric_lines == 7; + disabled at 7", lines7 == 7 and bool((hit_now("toolbar.music.lyrics.plus") or {}).get("disabled")),
                f"lines={lines7} plus={hit_now('toolbar.music.lyrics.plus')}")
            if eh:
                try:
                    p = SHOTS / "root_editor_music_7.png"
                    H.capture_window(eh, path=p, allow_fallback=True)
                    info["editor_music7_shot"] = str(p)
                except Exception as exc:
                    print("editor shot failed:", exc)
            # click - six times to reach 1
            for _ in range(6):
                rr = driver.click_hit("toolbar.music.lyrics.minus", window="editor", settle=0.22, timeout=4.0)
                time.sleep(0.05)
            time.sleep(0.25)
            lines1 = cur_lines()
            add("click - six times -> draft lyric_lines == 1; - disabled at 1", lines1 == 1 and bool((hit_now("toolbar.music.lyrics.minus") or {}).get("disabled")),
                f"lines={lines1} minus={hit_now('toolbar.music.lyrics.minus')}")
            # back to 3 and save
            for _ in range(2):
                driver.click_hit("toolbar.music.lyrics.plus", window="editor", settle=0.22, timeout=4.0)
                time.sleep(0.05)
            time.sleep(0.2)
            add("click + twice -> draft lyric_lines back to 3", cur_lines() == 3, cur_lines())

        rs = driver.click_hit("editor.save", window="editor", settle=0.2, timeout=4.0)
        vv2, e4, last_err = api.wait_view(lambda vv: not vv.get("editor_open"), timeout=5.0)
        add("click editor.save closes editor", bool(rs.get("ok")) and vv2 is not None, f"click_ok={rs.get('ok')}")
        time.sleep(0.4)
        disk = H.read_json(APP / "config.json") or {}
        ll = ((disk.get("regions") or {}).get("music") or {}).get("lyric_lines")
        add("config.json on disk has regions.music.lyric_lines == 3 after save", ll == 3, f"lyric_lines={ll}")
        info["disk_config_music_lyrics"] = ll
        # reopen editor and verify persisted 3
        res2 = driver.click_hit("main.settings", window="main", settle=0.3, timeout=4.0)
        eh2 = app.wait_editor_window(8.0)
        vv3, e5, last_err = api.wait_view(lambda vv: bool(vv.get("editor_open")) and isinstance(vv.get("draft"), dict), timeout=4.0)
        # 编辑器可能保留上次选中的区域（music），也可能回到默认 talk：按需再点一次音乐区
        if find_hit((vv3 or {}).get("hits", []), "toolbar.music.lyrics.plus") is None:
            driver.click_hit("region.music.move", window="editor", settle=0.28, timeout=4.0)
        vv4, e6, last_err = api.wait_view(lambda vv: find_hit(vv.get("hits", []), "toolbar.music.lyrics.plus") is not None, timeout=3.0)
        plus2 = hit_now("toolbar.music.lyrics.plus") if vv4 is not None else None
        d3 = ((vv3 or {}).get("draft", {}).get("regions", {}).get("music", {}) or {}).get("lyric_lines")
        add("reopening editor after save shows persisted state (draft=3; stepper value '3 条' on music)",
            bool(eh2) and d3 == 3 and plus2 is not None and str(plus2.get("value", "")) == "3 条",
            f"editor_hwnd={eh2} draft={d3} plus_value={(plus2 or {}).get('value')!r} reopen_click_ok={res2.get('ok')}")
        driver.press_key("esc", "editor")
        time.sleep(0.3)
    except Exception as exc:
        import traceback
        traceback.print_exc()
        add("root smoke completed without exception", False, repr(exc))
    finally:
        try:
            if app.alive():
                # exit through the main window's exit button when available (as qa050 does)
                if driver is not None and app.poll() is None:
                    try:
                        rv, _ = api.get_state()
                        if rv is not None and not H.state_view(rv).get("editor_open"):
                            driver.click_hit("main.exit", window="main", settle=0.25, timeout=3.0)
                    except Exception:
                        pass
                if app.wait(6) is None:
                    app.kill_tree("qa061 root smoke cleanup")
        finally:
            children = app.related_descendants()
            rc = app.poll()
            add("root GUI exits cleanly (exit button) with rc=0 and no leftover child processes",
                rc == 0 and not children, f"rc={rc} descendants={[p.get('name') for p in children]}")
            app.close()
            try:
                (LOGS / "app_log_tail.txt").write_text(app.text()[-12000:], encoding="utf-8")
            except Exception:
                pass
    passed = sum(1 for c in CHECKS if c["ok"])
    failed = sum(1 for c in CHECKS if not c["ok"])
    report = {"generated": time.strftime("%Y-%m-%d %H:%M:%S"), "info": info, "checks": CHECKS,
              "passed": passed, "failed": failed}
    REPORTS.mkdir(parents=True, exist_ok=True)
    H.write_json(REPORTS / "qa061_root_smoke.json", report)
    print(f"\nresult: passed={passed} failed={failed} report={REPORTS / 'qa061_root_smoke.json'}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
