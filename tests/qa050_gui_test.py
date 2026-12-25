#!/usr/bin/env python3
"""VeyraSub 0.5.0 targeted native-GUI QA (pills + native editor categories/4 regions/linger).

This is deliberately NOT the old full gui_test/e2e suite and does not touch
legacy assets/settings.html (0.5.0 acceptance is the native editor + main window).

Phases (run after the lead announces 0.5.0 has landed and compiled):
  inspect  launch once, print main/editor hit ids + state (diagnostic first run)
  pills    Idle: four main.kind.<radio|music|npc|police> chips, toggle+save,
           at-least-one rule, persistence
  editor   four regions incl. Police, per-region linger +/- stepper, native editor
           category chips (toggle/save/cancel/last-one), police drag+resize, save,
           reopen, cancel, restore defaults
  running  mock backend Running: pills + editor category chips disabled/locked,
           linger still editable; stop unlocks; filtered enabled_kinds on next Start

Staging under .cache\\qa\\0.5.0\\app contains binaries/runtime/assets/mock package
only: NO data/GameSub or recognition resources are copied or junctioned. The running
phase passes an explicit --manifest <workspace real manifest> and --python <sys python>
to the mock worker only for the duration of the test.

    python tests\\qa050_gui_test.py --phases inspect
    python tests\\qa050_gui_test.py --phases pills,editor,running
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import time
import traceback
from datetime import datetime
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

import gui_harness as H  # noqa: E402

QA = ROOT / ".cache" / "qa" / "0.5.0"
STAGING = QA / "app"
REPORTS = QA / "reports"
SCREENS = QA / "screens"
RUN = QA / "run"
LOGS = RUN / "logs"
RECORDS = RUN / "records"

EXE = ROOT / "bin" / "veyrasub.exe"
CORE = ROOT / "bin" / "veyrasub-core.exe"
MANIFEST = ROOT.parent / "data" / "GameSub" / ".distribution" / "resources.json"

REGIONS = ("talk", "music", "npc", "police")
ALL_KINDS = ["radio", "music", "npc", "police"]
KIND_LABEL_ZH = {"radio": "电台", "music": "音乐", "npc": "NPC", "police": "警察"}
DEFAULT_LINGER = 1000

# Native editor category chip candidates (final ids are confirmed by --phases inspect
# once gui-editor-dev lands; keep the list short and exact-first).
EDITOR_KIND_CANDS = {
    "radio": ["editor.category.radio", "editor.kind.radio", "editor.kinds.radio", "kind.radio"],
    "music": ["editor.category.music", "editor.kind.music", "editor.kinds.music", "kind.music"],
    "npc": ["editor.category.npc", "editor.kind.npc", "editor.kinds.npc", "kind.npc"],
    "police": ["editor.category.police", "editor.kind.police", "editor.kinds.police", "kind.police"],
}


class Recorder:
    def __init__(self, args):
        self.args = args
        self.checks = []
        self.notes = []
        self.screens = []

    def add(self, group, name, ok, detail=""):
        ok = bool(ok)
        detail = "" if detail is None else str(detail)
        if len(detail) > 1200:
            detail = detail[:1200] + "…"
        self.checks.append({"group": group, "name": name, "ok": ok, "detail": detail})
        print(f"{'PASS' if ok else 'FAIL'} [{group}] {name} :: {detail}", flush=True)
        return ok

    def note(self, group, text):
        text = str(text)
        self.notes.append({"group": group, "text": text})
        print(f"NOTE [{group}] {text}", flush=True)


# ---------------------------------------------------------------------------
# staging (no recognition data copied/junctioned)
# ---------------------------------------------------------------------------
def _region(key):
    geo = {
        "talk": (48.0, 500.0, 1270.0, 200.0, 32.0, "#FFFFFF"),
        "music": (48.0, 24.0, 1270.0, 300.0, 36.0, "#FFE4A3"),
        "npc": (48.0, 340.0, 820.0, 145.0, 30.0, "#DDF4FF"),
        "police": (888.0, 340.0, 430.0, 145.0, 30.0, "#FFE4D6"),
    }[key]
    return {
        "x": geo[0], "y": geo[1], "width": geo[2], "height": geo[3],
        "font_size": geo[4], "color": geo[5],
        "background_color": "#0B0E17", "background_opacity": 0.76,
        "shadow_enabled": True, "shadow_color": "#000000", "shadow_opacity": 0.86,
        "shadow_blur": 2.0, "shadow_offset_x": 1.5, "shadow_offset_y": 2.0,
        "linger_ms": DEFAULT_LINGER,
    }


def default_config(kinds=None):
    return {
        "opacity": 0.94, "mode": "bilingual", "delay_ms": 0, "visible": True,
        "enabled_kinds": list(kinds if kinds is not None else ALL_KINDS),
        "regions": {k: _region(k) for k in REGIONS},
    }


def _bin_state():
    out = {}
    for p in (EXE, CORE):
        out[p.name] = {"sha256": H.sha256_file(p), "size": p.stat().st_size,
                       "mtime": datetime.fromtimestamp(p.stat().st_mtime).isoformat(timespec="seconds")}
    return out


def build_staging(qa: Recorder, force=False):
    for p in (REPORTS, SCREENS, LOGS, RECORDS):
        p.mkdir(parents=True, exist_ok=True)
    for src in (EXE, CORE, ROOT / "runtime", ROOT / "assets"):
        if not src.exists():
            qa.add("setup", f"required source exists: {src}", False)
            return None
    marker_path = STAGING / ".qa_staging.json"
    want = {"version": "0.5.0", "bin": _bin_state(), "data_copied": False}
    old = H.read_json(marker_path)
    if (not force and isinstance(old, dict) and old.get("bin") == want["bin"]
            and old.get("version") == want["version"] and (STAGING / "config.json").is_file()
            and (STAGING / "bin" / "veyrasub.exe").is_file() and (STAGING / "bin" / "veyrasub-core.exe").is_file()
            and (STAGING / "runtime").is_dir() and (STAGING / "assets").is_dir()
            and (STAGING / "gamesub").is_dir()):
        return {"reused": True, "marker": old}
    if STAGING.exists():
        H.safe_remove_tree(STAGING)
    STAGING.mkdir(parents=True, exist_ok=True)
    (STAGING / "bin").mkdir(parents=True, exist_ok=True)
    for name in ("veyrasub.exe", "veyrasub-core.exe"):
        shutil.copy2(ROOT / "bin" / name, STAGING / "bin" / name)
    t0 = time.time()
    nrt = H.clone_runtime(ROOT / "runtime", STAGING / "runtime")
    nasset = H.clone_tree_hardlink(ROOT / "assets", STAGING / "assets")
    shutil.copytree(HERE / "mock_app" / "gamesub", STAGING / "gamesub")
    H.write_json(STAGING / "config.json", default_config())
    info = dict(want)
    info.update({"runtime_files": nrt, "asset_files": nasset, "seconds": round(time.time() - t0, 2),
                 "data_dir_present": (STAGING / "data").exists()})
    H.write_json(marker_path, info)
    qa.note("setup", f"staging built at {STAGING} (runtime={nrt}, assets={nasset}, no data dir)")
    return info


def reset_staging(config=None):
    H.write_json(STAGING / "config.json", config if config is not None else default_config())
    for rel in ("runtime/instance.json", "runtime/gui-test-port.txt", "ui-state.json",
                "logs/veyrasub.log", "logs/veyrasub-core.log"):
        p = STAGING / rel
        try:
            if p.is_dir():
                shutil.rmtree(p, ignore_errors=True)
            elif p.exists():
                p.unlink()
        except OSError:
            pass
    man = STAGING / "runtime" / "manifests"
    if man.is_dir():
        for p in man.iterdir():
            try:
                p.unlink()
            except OSError:
                pass


def disk_config():
    return H.read_json(STAGING / "config.json")


def wait_config(pred, timeout=4.0, interval=0.05):
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        last = disk_config()
        try:
            if isinstance(last, dict) and pred(last):
                return last
        except Exception:
            pass
        time.sleep(interval)
    return last if isinstance(last, dict) and pred(last) else None


# ---------------------------------------------------------------------------
# session / view helpers
# ---------------------------------------------------------------------------
def hit_by_id(view, hid, window=None):
    pool = view.get("hits") or []
    for h in pool:
        if h.get("id") == hid and (window is None or h.get("window") in (None, window)):
            return h
    return None


def hit_or_sub(view, candidates, window=None):
    c = H.hit_candidates(view.get("hits") or [], candidates, window=window)
    return c[0] if c else None


def pill_hits(view):
    return {k: hit_or_sub(view, [f"main.kind.{k}"], window="main") for k in ALL_KINDS}


def editor_kind_hits(view):
    out = {}
    pool = [h for h in (view.get("hits") or []) if h.get("window") in (None, "editor")]
    for k in ALL_KINDS:
        hit = H.hit_candidates(pool, EDITOR_KIND_CANDS[k])[:1]
        if not hit:
            hit = [h for h in pool if "kind" in str(h.get("id", "")).lower()
                   and (str(h.get("id", "")).lower().endswith("." + k) or f".{k}." in str(h.get("id", "")).lower())][:1]
        out[k] = hit[0] if hit else None
    return out


def editor_linger_hits(view, key):
    return (hit_by_id(view, f"toolbar.{key}.linger.minus", "editor"),
            hit_by_id(view, f"toolbar.{key}.linger.plus", "editor"))


def on_map(hits):
    return {k: (None if not h else h.get("on")) for k, h in hits.items()}


def is_disabled(hit):
    """Editor hits omit ``disabled`` when false; treat missing as enabled."""
    return bool((hit or {}).get("disabled"))


def cfg_kinds(cfg):
    return (cfg or {}).get("enabled_kinds")


def config_snapshot():
    try:
        raw = (STAGING / "config.json").read_bytes()
        return raw
    except OSError:
        return b""


def core_state(url):
    if not url:
        return None, "no backend_url"
    base = str(url).rstrip("/")
    st, js, txt, _h, err = H.http_json(base + "/api/state", timeout=2.0)
    if st == 200 and isinstance(js, dict):
        return js, ""
    return None, err or f"HTTP {st}: {txt[:120]}"


def wait_core(url, pred, timeout=25.0):
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        js, _err = core_state(url)
        if js is not None:
            last = js
            try:
                if pred(js):
                    return js
            except Exception:
                pass
        time.sleep(0.06)
    return last if last is not None and pred(last) else None


class Session:
    def __init__(self, qa: Recorder, name: str, args=(), env=None):
        self.qa = qa
        self.name = name
        self.args = list(args)
        self.env = env or {}
        self.app = None
        self.api = None
        self.driver = None
        self.main_hwnd = 0
        self.err = ""

    def start(self):
        self.app = H.GuiApp(STAGING / "bin" / "veyrasub.exe", args=self.args, name=f"qa050_gui_{self.name}",
                            cwd=str(STAGING), env=self.env, restrict_path=True, log_dir=LOGS)
        self.app.start()
        self.api, _raw, err = H.connect_gui_api(STAGING, gui_pid=self.app.pid, timeout=25.0)
        if self.api is None:
            self.err = f"connect_gui_api failed: {err}; log={self.app.log_tail(800)}"
            self.qa.add(self.name, "GUI test API reachable", False, self.err)
            return None
        self.driver = H.GuiDriver(self.api, self.app.pid, self.app)
        self.main_hwnd = self.app.wait_main_window(15.0)
        if not self.main_hwnd:
            self.err = f"main window not found; log={self.app.log_tail(800)}"
            self.qa.add(self.name, "main window visible", False, self.err)
            return None
        return self

    def view(self):
        raw, err = self.api.get_state(timeout=1.5)
        if raw is None:
            return None, err
        return H.state_view(raw), ""

    def wait_view(self, pred, timeout=5.0, desc=""):
        raw, elapsed, err = self.api.wait_view(pred, timeout=timeout, desc=desc)
        if raw is None:
            return None, err or "timeout"
        return H.state_view(raw), ""

    def click(self, target, window="main", settle=0.18, timeout=4.0):
        return self.driver.click_hit(target, window=window, settle=settle, timeout=timeout)

    def drag(self, target, dx, dy, window="editor", timeout=4.0):
        return self.driver.drag_hit(target, dx, dy, window=window, timeout=timeout)

    def press_key(self, key, window="editor"):
        return self.driver.press_key(key, window=window)

    def hwnd_for(self, window):
        return self.driver.hwnd_for(window)

    def shot(self, filename, window="main"):
        if self.qa.args.no_screenshots:
            return None
        hwnd = self.hwnd_for(window)
        if not hwnd:
            return None
        path = SCREENS / filename
        try:
            info = H.capture_window(hwnd, path=path, allow_fallback=True)
            self.qa.screens.append(str(path))
            self.qa.note(self.name, f"screenshot {filename}: method={info.get('method')} blank={((info.get('stats') or {}).get('blank'))}")
            return str(path)
        except Exception as exc:
            self.qa.note(self.name, f"screenshot {filename} failed: {exc}")
            return None

    def dispose(self):
        if self.app is not None:
            self.app.dispose(timeout=4.0)

    def exit_via_button(self):
        before_rc = self.app.poll() if self.app else None
        res = self.click("main.exit", "main", settle=0.2) if before_rc is None else {"ok": True, "skipped": True}
        rc = self.app.wait(6.0) if self.app else None
        left = self.app.related_descendants() if self.app else []
        self.qa.add(self.name, "exit button closes GUI with rc=0 and no child processes",
                    res.get("ok") and rc == 0 and not left,
                    f"click_ok={res.get('ok')} rc={rc} descendants={[p.get('name') for p in left]} err={res.get('error')}")
        return rc == 0


# ---------------------------------------------------------------------------
# phases
# ---------------------------------------------------------------------------
def phase_inspect(qa: Recorder):
    reset_staging()
    s = Session(qa, "inspect").start()
    if not s:
        return
    try:
        v, err = s.view()
        if not v:
            qa.add("inspect", "GET /api/gui-state", False, err)
            return
        hit_rows = [h for h in v["hits"] if h.get("window") == "main"]
        qa.note("inspect", "main hits: " + json.dumps([{k: h.get(k) for k in ("id", "label", "kind", "on", "disabled", "x", "y", "w", "h") if h.get(k) is not None} for h in hit_rows], ensure_ascii=False))
        qa.add("inspect", "main pills main.kind.<radio|music|npc|police> present",
               all(pill_hits(v)[k] for k in ALL_KINDS), json.dumps(on_map(pill_hits(v))))
        s.shot("qa050_gui_00_main_idle.png", "main")
        res = s.click("main.settings", "main", settle=0.3)
        eh = s.app.wait_editor_window(8.0)
        v2, err = s.wait_view(lambda vv: bool(vv.get("editor_open")) or vv.get("editor_rect") is not None, 4.0)
        if not v2:
            qa.add("inspect", "editor opens", False, f"click={res} err={err} log={s.app.log_tail(500)}")
            return
        rows = [h for h in v2["hits"] if h.get("window") == "editor"]
        qa.note("inspect", "editor hit ids: " + json.dumps([h["id"] for h in rows], ensure_ascii=False))
        qa.note("inspect", "editor hits: " + json.dumps([{k: h.get(k) for k in ("id", "label", "kind", "on", "disabled", "color", "x", "y", "w", "h") if h.get(k) is not None} for h in rows], ensure_ascii=False))
        qa.note("inspect", "draft keys=" + json.dumps(list((v2.get("draft") or {}).keys()), ensure_ascii=False) + " regions=" + json.dumps(list(((v2.get("draft") or {}).get("regions") or {}).keys())))
        qa.note("inspect", "editor_kind_hits=" + json.dumps({k: (h or {}).get("id") for k, h in editor_kind_hits(v2).items()}, ensure_ascii=False))
        s.shot("qa050_gui_00_editor.png", "editor")
        s.press_key("esc", "editor")
    finally:
        s.dispose()


def phase_pills(qa: Recorder):
    reset_staging(default_config())
    s = Session(qa, "pills").start()
    if not s:
        return
    g = "pills"
    try:
        v, err = s.wait_view(lambda vv: all(pill_hits(vv)[k] for k in ALL_KINDS), 5.0)
        if not v:
            qa.add(g, "four resource-card pills present", False, err)
            return
        pills = pill_hits(v)
        qa.add(g, "resource-card pills are main.kind.radio/music/npc/police", all(pills[k] and pills[k].get("id") == f"main.kind.{k}" for k in ALL_KINDS),
               json.dumps({k: (p or {}).get("id") for k, p in pills.items()}))
        qa.add(g, "default state: all four chips ON and enabled (Idle)",
               all(pills[k].get("on") is True and not is_disabled(pills[k]) for k in ALL_KINDS),
               f"on={on_map(pills)} disabled={ {k: pills[k].get('disabled') for k in ALL_KINDS} }")
        qa.add(g, "chips have kind labels/colors", all(pills[k].get("color") for k in ALL_KINDS) and all((pills[k].get("label") or "") for k in ALL_KINDS),
               json.dumps({k: (pills[k].get("label"), pills[k].get("color")) for k in ALL_KINDS}, ensure_ascii=False))
        s.shot("qa050_gui_01_pills_idle.png", "main")

        def after_click_wait(expected_kinds, seconds=2.5):
            cfg = wait_config(lambda c: cfg_kinds(c) == expected_kinds, timeout=seconds)
            if cfg is None:
                return None
            vv, e = s.wait_view(lambda v: v.get("config") and cfg_kinds(v["config"]) == expected_kinds, timeout=1.5)
            return vv or s.view()[0]

        res = s.click("main.kind.music", "main", settle=0.15)
        v1 = after_click_wait(["radio", "npc", "police"])
        qa.add(g, "click music chip -> config.json enabled_kinds=['radio','npc','police']", bool(v1) and res.get("ok"),
               f"click_ok={res.get('ok')} disk={cfg_kinds(disk_config())} err={res.get('error')}")
        if v1:
            p1 = pill_hits(v1)
            qa.add(g, "after music off: music.on=false, radio/npc/police on, all still enabled",
                   p1["music"] and p1["music"].get("on") is False and all(p1[k].get("on") is True for k in ("radio", "npc", "police"))
                   and all(not is_disabled(p1[k]) for k in ALL_KINDS),
                   f"on={on_map(p1)} disabled={ {k: p1[k].get('disabled') for k in ALL_KINDS} }")

        for key, exp in (("radio", ["npc", "police"]), ("npc", ["police"])):
            s.click(f"main.kind.{key}", "main", settle=0.15)
            vv = after_click_wait(exp)
            qa.add(g, f"click {key} chip -> enabled_kinds={exp}", bool(vv), f"disk={cfg_kinds(disk_config())}")

        # last-one protection: click the only ON chip (police)
        s.click("main.kind.police", "main", settle=0.15)
        time.sleep(0.45)
        v_last, _ = s.view()
        p_last = pill_hits(v_last) if v_last else {}
        qa.add(g, "clicking the LAST selected chip keeps it ON (at least one kind)",
               bool(v_last) and cfg_kinds(disk_config()) == ["police"] and p_last.get("police", {}).get("on") is True
               and all(p_last[k].get("on") is False for k in ("radio", "music", "npc")),
               f"disk={cfg_kinds(disk_config())} on={on_map(p_last)}")

        for key, exp in (("radio", ["radio", "police"]), ("music", ["radio", "music", "police"]),
                         ("npc", ["radio", "music", "npc", "police"])):
            s.click(f"main.kind.{key}", "main", settle=0.15)
            vv = after_click_wait(exp)
            qa.add(g, f"re-enable {key} -> enabled_kinds={exp}", bool(vv), f"disk={cfg_kinds(disk_config())}")
        qa.add(g, "chips persisted to staging config.json (all four ON again)", cfg_kinds(disk_config()) == ALL_KINDS,
               f"disk={cfg_kinds(disk_config())}")
        s.exit_via_button()
    finally:
        s.dispose()


def _open_editor(qa: Recorder, s: Session, group="editor"):
    res = s.click("main.settings", "main", settle=0.28)
    eh = s.app.wait_editor_window(8.0)
    v, err = s.wait_view(lambda vv: bool(vv.get("editor_open")) or vv.get("editor_rect") is not None, 4.0)
    ok = bool(res.get("ok")) and bool(eh) and v is not None and isinstance(v.get("draft"), dict)
    qa.add(group, "设置 opens native editor with draft", ok,
           f"click_ok={res.get('ok')} hwnd={eh} editor_open={v.get('editor_open') if v else None} err={err or res.get('error')}")
    return (v if ok else None)


def _close_editor_save(qa: Recorder, s: Session, group="editor"):
    res = s.click("editor.save", "editor", settle=0.2)
    v, err = s.wait_view(lambda vv: not (vv.get("editor_open") or vv.get("editor_rect")), timeout=5.0)
    ok = bool(res.get("ok")) and v is not None
    qa.add(group, "保存并关闭 closes the editor back to main", ok,
           f"click_ok={res.get('ok')} editor_open={v.get('editor_open') if v else 'timeout'} err={err or res.get('error')}")
    time.sleep(0.25)
    return ok


def phase_editor(qa: Recorder):
    reset_staging(default_config())
    s = Session(qa, "editor").start()
    if not s:
        return
    g = "editor"
    try:
        v = _open_editor(qa, s)
        if not v:
            return
        draft = v.get("draft") or {}
        regs = draft.get("regions") or {}
        qa.add(g, "draft contains four regions talk/music/npc/police", all(k in regs for k in REGIONS),
               f"regions={list(regs)}")
        pol = regs.get("police") or {}
        qa.add(g, "Police region defaults: x=888 y=340 w=430 h=145 font=30 color=#FFE4D6",
               H.config_matches({"x": 888, "y": 340, "width": 430, "height": 145, "font_size": 30, "color": "#FFE4D6"}, pol),
               json.dumps({k: pol.get(k) for k in ("x", "y", "width", "height", "font_size", "color", "linger_ms")}))
        qa.add(g, "all four regions default linger_ms=1000",
               all((regs.get(k) or {}).get("linger_ms") == 1000 for k in REGIONS),
               json.dumps({k: (regs.get(k) or {}).get("linger_ms") for k in REGIONS}))
        for k in REGIONS:
            mv = hit_by_id(v, f"region.{k}.move", "editor")
            minus, plus = editor_linger_hits(v, k)
            qa.add(g, f"{k}: body drag hit + toolbar linger -/+ hits exist with labels",
                   bool(mv) and bool(minus) and bool(plus) and not is_disabled(minus) and not is_disabled(plus),
                   f"move={bool(mv)} minus={bool(minus)} plus={bool(plus)} labels={(minus or {}).get('label')}/{(plus or {}).get('label')}")
        s.shot("qa050_gui_02_editor_four_regions.png", "editor")

        # select police by clicking its body
        res = s.click("region.police.move", "editor", settle=0.25)
        v_sel, err = s.wait_view(lambda vv: bool(hit_by_id(vv, "region.police.resize.se", "editor")), 2.0)
        handles = [d for d in ("nw", "n", "ne", "e", "se", "s", "sw", "w") if v_sel and hit_by_id(v_sel, f"region.police.resize.{d}", "editor")]
        qa.add(g, "clicking Police body selects it (8 Police resize handles exposed)",
               bool(v_sel) and len(handles) == 8, f"click_ok={res.get('ok')} handles={handles} err={err}")

        # --- native editor category controls ---
        kh = editor_kind_hits(v_sel or v)
        found = {k: (h or {}).get("id") for k, h in kh.items()}
        qa.add(g, "native editor has four category controls (radio/music/npc/police)", all(kh[k] for k in ALL_KINDS),
               f"ids={json.dumps(found, ensure_ascii=False)}")
        if all(kh[k] for k in ALL_KINDS):
            qa.add(g, "editor category controls default: all ON and enabled (Idle)",
                   all(kh[k].get("on") is True and not is_disabled(kh[k]) for k in ALL_KINDS),
                   f"on={on_map(kh)} disabled={ {k: kh[k].get('disabled') for k in ALL_KINDS} }")

            def click_kind(k, settle=0.12):
                hid = kh[k]["id"]
                return s.click(hid, "editor", settle=settle)

            def wait_draft_kinds(exp, timeout=2.0):
                vv, _e = s.wait_view(lambda v: v.get("draft") and cfg_kinds(v["draft"]) == exp, timeout)
                return vv

            # npc off -> 3 kinds
            click_kind("npc")
            vk = wait_draft_kinds(["radio", "music", "police"])
            qa.add(g, "editor: uncheck NPC -> draft.enabled_kinds=['radio','music','police']",
                   bool(vk), f"draft_kinds={cfg_kinds((vk or s.view()[0] or {}).get('draft'))} disk={cfg_kinds(disk_config())}")
            # npc back on, then switch radio/music/police OFF to leave only NPC
            click_kind("npc", settle=0.14)
            vk = wait_draft_kinds(ALL_KINDS)
            for k in ("radio", "music", "police"):
                click_kind(k, settle=0.10)
            vk = wait_draft_kinds(["npc"])
            qa.add(g, "editor: unchecking radio/music/police leaves only NPC", bool(vk),
                   f"draft_kinds={cfg_kinds((vk or s.view()[0] or {}).get('draft'))}")
            kh = editor_kind_hits(vk) if vk else kh
            # clicking last selected (npc) must keep it ON
            click_kind("npc")
            time.sleep(0.3)
            v_last, _ = s.view()
            qa.add(g, "editor: clicking the LAST category chip keeps NPC ON",
                   bool(v_last) and cfg_kinds(v_last["draft"]) == ["npc"] and editor_kind_hits(v_last).get("npc", {}).get("on") is True,
                   f"draft_kinds={cfg_kinds((v_last or {}).get('draft'))} on={on_map(editor_kind_hits(v_last) if v_last else {})}")
            qa.add(g, "editor: last remaining ON category chip is marked disabled",
                   bool(v_last) and is_disabled(editor_kind_hits(v_last).get("npc")),
                   f"npc_hit={editor_kind_hits(v_last).get('npc') if v_last else None}")
            qa.add(g, "editor category toggles do not write config.json before save",
                   cfg_kinds(disk_config()) == ALL_KINDS, f"disk={cfg_kinds(disk_config())}")
            # back to all four then turn music OFF as final persisted selection
            kh = editor_kind_hits(v_last) if v_last else kh
            for k in ("radio", "music", "police"):
                click_kind(k, settle=0.10)
            vk = wait_draft_kinds(ALL_KINDS)
            if vk:
                kh = editor_kind_hits(vk)
                click_kind("music", settle=0.14)
                vk = wait_draft_kinds(["radio", "npc", "police"])
            qa.add(g, "editor: final draft enabled_kinds=['radio','npc','police'] (music off)", bool(vk),
                   f"draft_kinds={cfg_kinds((vk or s.view()[0] or {}).get('draft'))}")

        # --- per-region linger stepper on Police ---
        # make sure Police is selected again (category clicks do not change selection)
        res = s.click("region.police.move", "editor", settle=0.2)
        s.wait_view(lambda vv: bool(hit_by_id(vv, "region.police.resize.se", "editor")), 2.0)

        def pol_linger():
            vv, _e = s.view()
            return ((vv or {}).get("draft") or {}).get("regions", {}).get("police", {}).get("linger_ms")

        steps = [("minus", 3, 700), ("plus", 5, 1200), ("minus", 12, 0), ("minus", 1, 0), ("plus", 2, 200)]
        for ctl, n, expect in steps:
            for _ in range(n):
                s.click(f"toolbar.police.linger.{ctl}", "editor", settle=0.055, timeout=2.0)
            time.sleep(0.12)
            got = pol_linger()
            qa.add(g, f"Police toolbar linger.{ctl} x{n} -> draft police.linger_ms={expect}", got == expect,
                   f"got={got} expected={expect}")
        qa.add(g, "linger edits stay in draft (disk still 1000 before save)",
               ((disk_config() or {}).get("regions") or {}).get("police", {}).get("linger_ms") == 1000,
               f"disk_police={((disk_config() or {}).get('regions') or {}).get('police', {}).get('linger_ms')}")

        # --- save: category + linger + default geometry ---
        disk_before = disk_config()
        if not _close_editor_save(qa, s):
            return
        disk1 = wait_config(lambda c: ((c.get("regions") or {}).get("police") or {}).get("linger_ms") == 200, timeout=3.0)
        qa.add(g, "save writes police.linger_ms=200 and enabled_kinds=['radio','npc','police']",
               bool(disk1) and cfg_kinds(disk1) == ["radio", "npc", "police"],
               f"kinds={cfg_kinds(disk1 or disk_config())} police_linger={((disk1 or disk_config() or {}).get('regions') or {}).get('police', {}).get('linger_ms')}")
        disk1 = disk_config() or {}
        regs1 = disk1.get("regions") or {}
        qa.add(g, "save keeps other regions linger_ms=1000 and Police default geometry/style",
               all((regs1.get(k) or {}).get("linger_ms") == 1000 for k in ("talk", "music", "npc"))
               and H.config_matches({"x": 888, "y": 340, "width": 430, "height": 145, "font_size": 30, "color": "#FFE4D6",
                                    "background_color": "#0B0E17", "shadow_enabled": True, "shadow_color": "#000000"},
                                   regs1.get("police") or {}),
               json.dumps(regs1.get("police"), ensure_ascii=False)[:500])

        # --- reopen: loaded from disk, drag move + SE resize, save ---
        v2 = _open_editor(qa, s)
        if not v2:
            return
        d2 = v2.get("draft") or {}
        r2 = d2.get("regions") or {}
        qa.add(g, "reopen editor loads saved linger=200 and enabled_kinds",
               (r2.get("police") or {}).get("linger_ms") == 200 and cfg_kinds(d2) == ["radio", "npc", "police"],
               f"police_linger={(r2.get('police') or {}).get('linger_ms')} kinds={cfg_kinds(d2)}")
        kh2 = editor_kind_hits(v2)
        qa.add(g, "reopen editor chips reflect disk: music off, others on",
               kh2.get("music", {}).get("on") is False and all(kh2[k].get("on") is True for k in ("radio", "npc", "police")),
               f"on={on_map(kh2)}")
        scale = float(v2.get("dpi_scale") or 1.0)
        before_drag = dict(r2.get("police") or {})
        res = s.drag("region.police.move", 60.0, 40.0, "editor")
        v3, err = s.wait_view(lambda vv: abs((((vv.get("draft") or {}).get("regions") or {}).get("police") or {}).get("x", 0) - (before_drag.get("x", 0) + 60.0 / scale)) <= 2.0, 2.5)
        pol3 = ((v3 or s.view()[0] or {}).get("draft") or {}).get("regions", {}).get("police", {})
        qa.add(g, "drag Police body by (60,40) px moves draft x/y by (+60/+40)/scale",
               bool(v3) and res.get("ok") and abs(pol3.get("y", 0) - (before_drag.get("y", 0) + 40.0 / scale)) <= 2.0
               and abs(pol3.get("width", 0) - before_drag.get("width", 0)) <= 0.75
               and abs(pol3.get("height", 0) - before_drag.get("height", 0)) <= 0.75,
               f"drag_ok={res.get('ok')} scale={scale} before=({before_drag.get('x')},{before_drag.get('y')},{before_drag.get('width')},{before_drag.get('height')}) after=({pol3.get('x')},{pol3.get('y')},{pol3.get('width')},{pol3.get('height')}) err={err or res.get('error')}")
        s.shot("qa050_gui_03_editor_police_moved.png", "editor")
        s.wait_view(lambda vv: bool(hit_by_id(vv, "region.police.resize.se", "editor")), 2.0)
        before_resize = dict(pol3)
        res2 = s.drag("region.police.resize.se", 40.0, 20.0, "editor")
        pol4, err2 = None, ""
        deadline = time.time() + 2.5
        while time.time() < deadline:
            vv, _e = s.view()
            p4 = (((vv or {}).get("draft") or {}).get("regions") or {}).get("police") or {}
            if abs(p4.get("width", 0) - (before_resize.get("width", 0) + 40.0 / scale)) <= 2.0:
                pol4 = p4
                break
            time.sleep(0.05)
        qa.add(g, "drag Police SE resize handle by (40,20) px grows draft w/h by (+40/+20)/scale",
               pol4 is not None and res2.get("ok") and abs(pol4.get("height", 0) - (before_resize.get("height", 0) + 20.0 / scale)) <= 2.0
               and abs(pol4.get("x", 0) - before_resize.get("x", 0)) <= 0.75 and abs(pol4.get("y", 0) - before_resize.get("y", 0)) <= 0.75,
               f"resize_ok={res2.get('ok')} scale={scale} before={before_resize} after={pol4} err={err2 or res2.get('error')}")
        v_draft, _e = s.view()
        d_final = (v_draft or {}).get("draft") or {}
        pol_final = (d_final.get("regions") or {}).get("police") or {}
        if not _close_editor_save(qa, s):
            return
        time.sleep(0.2)
        disk2 = disk_config() or {}
        pol_disk = ((disk2.get("regions") or {}).get("police") or {})
        qa.add(g, "save after move/resize writes Police geometry matching draft (tol 1.0 logical)",
               all(isinstance(pol_disk.get(k), (int, float)) and abs(float(pol_disk.get(k)) - float(pol_final.get(k))) <= 1.01
                   for k in ("x", "y", "width", "height", "linger_ms"))
               and cfg_kinds(disk2) == ["radio", "npc", "police"],
               f"draft=({pol_final.get('x')},{pol_final.get('y')},{pol_final.get('width')},{pol_final.get('height')},{pol_final.get('linger_ms')}) "
               f"disk=({pol_disk.get('x')},{pol_disk.get('y')},{pol_disk.get('width')},{pol_disk.get('height')},{pol_disk.get('linger_ms')}) kinds={cfg_kinds(disk2)}")

        # --- reopen: move + cancel leaves config.json byte-identical ---
        bytes_before = config_snapshot()
        v4 = _open_editor(qa, s)
        if not v4:
            return
        p_before_cancel = dict(((v4.get("draft") or {}).get("regions") or {}).get("police") or {})
        s.drag("region.police.move", -25.0, -15.0, "editor")
        v5, _err = s.wait_view(lambda vv: abs((((vv.get("draft") or {}).get("regions") or {}).get("police") or {}).get("x", 0) - (p_before_cancel.get("x", 0) - 25.0 / scale)) <= 2.0, 2.5)
        qa.add(g, "drag in editor changes draft before cancel", bool(v5),
               f"before_x={p_before_cancel.get('x')} draft_x={(((v5 or s.view()[0] or {}).get('draft') or {}).get('regions') or {}).get('police', {}).get('x')}")
        res_c = s.click("editor.cancel", "editor", settle=0.2)
        v6, err6 = s.wait_view(lambda vv: not (vv.get("editor_open") or vv.get("editor_rect")), 4.0)
        time.sleep(0.25)
        bytes_after = config_snapshot()
        qa.add(g, "cancel closes editor and leaves config.json byte-identical (discards move)",
               bool(res_c.get("ok")) and v6 is not None and bytes_before == bytes_after,
               f"click_ok={res_c.get('ok')} editor_closed={v6 is not None} bytes_equal={bytes_before == bytes_after} err={err6 or res_c.get('error')}")

        # --- reopen: restore defaults in draft, cancel does not write ---
        v7 = _open_editor(qa, s)
        if not v7:
            return
        res_r = s.click("editor.restore_defaults", "editor", settle=0.3)
        v8, err8 = s.wait_view(lambda vv: H.config_matches({"x": 888, "y": 340, "width": 430, "height": 145, "linger_ms": 1000},
                                                          (((vv.get("draft") or {}).get("regions") or {}).get("police") or {})), 2.5)
        if v8:
            dr = v8.get("draft") or {}
            qa.add(g, "恢复默认 resets draft Police to 888,340,430,145 linger=1000 and enabled_kinds to all four",
                   cfg_kinds(dr) == ALL_KINDS and all((dr["regions"].get(k) or {}).get("linger_ms") == 1000 for k in REGIONS),
                   f"kinds={cfg_kinds(dr)} lingers={json.dumps({k: (dr['regions'].get(k) or {}).get('linger_ms') for k in REGIONS})}")
        else:
            qa.add(g, "恢复默认 resets draft Police geometry/linger to defaults", False,
                   f"click_ok={res_r.get('ok')} err={err8} draft_police={(((v7.get('draft') or {}).get('regions') or {}).get('police'))}")
        s.click("editor.cancel", "editor", settle=0.2)
        s.wait_view(lambda vv: not (vv.get("editor_open") or vv.get("editor_rect")), 4.0)
        time.sleep(0.25)
        qa.add(g, "restore-defaults + cancel leaves config.json byte-identical",
               config_snapshot() == bytes_after, f"bytes_equal={config_snapshot() == bytes_after}")

        s.exit_via_button()
    finally:
        s.dispose()


def mock_env(rec_name="gui_record.json"):
    return {
        "VEYRASUB_MOCK_RECORD": str(RECORDS / rec_name),
        "VEYRASUB_MOCK_CAPTIONS": "off",
        "VEYRASUB_MOCK_MUSIC": "off",
        "VEYRASUB_MOCK_LIB": str(HERE / "mock_worker.py"),
        "VEYRASUB_MOCK_LOG": str(LOGS / "qa050_gui_worker.log"),
        "VEYRASUB_MOCK_MANIFEST_AWARE": "1",
    }


def phase_running(qa: Recorder):
    g = "running"
    if not MANIFEST.is_file():
        qa.add(g, "workspace real manifest available for explicit --manifest", False, str(MANIFEST))
        return
    reset_staging(default_config())
    rec_path = RECORDS / "gui_record.json"
    try:
        rec_path.unlink()
    except OSError:
        pass
    args = ["--gui", "--app-dir", str(STAGING), "--config", str(STAGING / "config.json"),
            "--manifest", str(MANIFEST), "--python", sys.executable, "--verbose"]
    s = Session(qa, "running", args=args, env=mock_env()).start()
    if not s:
        return
    try:
        v, err = s.wait_view(lambda vv: all(pill_hits(vv)[k] for k in ALL_KINDS), 6.0)
        if not v:
            qa.add(g, "initial idle GUI with four pills", False, err)
            return
        qa.add(g, "initial status Idle, no backend, chips enabled",
               v.get("status") == "idle" and not v.get("backend_pid")
               and all(not is_disabled(pill_hits(v)[k]) for k in ALL_KINDS),
               f"status={v.get('status')} raw={v.get('status_raw')} backend_pid={v.get('backend_pid')} on={on_map(pill_hits(v))}")

        # --- Start (mock worker) ---
        res = s.click("main.start_stop", "main", settle=0.25)
        t0 = time.time()
        vr, err = s.wait_view(lambda vv: vv.get("status") == "running" and bool(vv.get("backend_pid")), 20.0)
        qa.add(g, "click start -> Running with backend pid/url", bool(vr) and res.get("ok"),
               f"click_ok={res.get('ok')} elapsed={time.time() - t0:.2f}s status={(vr or s.view()[0] or {}).get('status')} pid={(vr or {}).get('backend_pid')} err={err or res.get('error')}")
        if not vr:
            qa.add(g, "backend log tail", False, s.app.log_tail(900))
            return
        url = vr.get("backend_url")
        core = wait_core(url, lambda s: (s.get("status") or {}).get("resources_loaded") == 4, 25.0)
        cst = (core or {}).get("status") or {}
        qa.add(g, "mock backend resources_loaded==4 / total==4 with all kinds",
               bool(core) and cst.get("resources_loaded") == 4 and cst.get("resources_total") == 4,
               f"url={url} loaded={cst.get('resources_loaded')} total={cst.get('resources_total')} worker={str(cst.get('worker'))[:100]}")
        vsync, _es = s.wait_view(lambda vv: vv.get("resources_loaded") == 4 and vv.get("resources_total") == 4, 4.0)
        qa.add(g, "GUI /api/gui-state mirrors Running loaded/total 4/4 (resource card badge + progress)",
               bool(vsync), f"gui_loaded={(vsync or {}).get('resources_loaded')} gui_total={(vsync or {}).get('resources_total')}")
        s.shot("qa050_gui_04_running.png", "main")

        # --- pills disabled while Running; click has no effect ---
        vr2, err = s.wait_view(lambda vv: all(pill_hits(vv)[k] and pill_hits(vv)[k].get("disabled") is True for k in ALL_KINDS), 3.0)
        pr = pill_hits(vr2) if vr2 else pill_hits(s.view()[0] or {})
        qa.add(g, "Running: all four resource-card chips disabled=true, still ON",
               bool(vr2) and all(pr[k].get("disabled") is True for k in ALL_KINDS) and all(pr[k].get("on") is True for k in ALL_KINDS),
               f"disabled={ {k: (pr[k] or {}).get('disabled') for k in ALL_KINDS} } on={on_map(pr)}")
        before_kinds = cfg_kinds(disk_config())
        r_click = s.click("main.kind.music", "main", settle=0.2)
        time.sleep(0.45)
        v_after_click, _e = s.view()
        qa.add(g, "Running: clicking disabled music chip does NOT change config",
               cfg_kinds(disk_config()) == before_kinds == ALL_KINDS and bool(v_after_click)
               and cfg_kinds(v_after_click.get("config")) == ALL_KINDS and pill_hits(v_after_click)["music"].get("on") is True,
               f"click_dispatched={r_click.get('dispatched')} disk={cfg_kinds(disk_config())} gui={cfg_kinds((v_after_click or {}).get('config'))}")

        # --- editor while Running: category chips locked, linger editable ---
        ve = _open_editor(qa, s, g)
        if ve:
            d_run = ve.get("draft") or {}
            qa.add(g, "Running: editor draft reflects Running config (all kinds, linger 1000)",
                   cfg_kinds(d_run) == ALL_KINDS and ((d_run.get("regions") or {}).get("police") or {}).get("linger_ms") == 1000,
                   f"kinds={cfg_kinds(d_run)} police_linger={((d_run.get('regions') or {}).get('police') or {}).get('linger_ms')}")
            khr = editor_kind_hits(ve)
            qa.add(g, "Running: native editor category controls disabled=true and ON",
                   all(khr[k] and khr[k].get("disabled") is True and khr[k].get("on") is True for k in ALL_KINDS),
                   f"ids={json.dumps({k: (h or {}).get('id') for k, h in khr.items()}, ensure_ascii=False)} disabled={ {k: (h or {}).get('disabled') for k, h in khr.items()} }")
            if all(khr[k] for k in ALL_KINDS):
                s.click(khr["music"]["id"], "editor", settle=0.2)
                time.sleep(0.35)
                vk, _e = s.view()
                qa.add(g, "Running: clicking disabled editor music chip does NOT change draft.enabled_kinds",
                       bool(vk) and cfg_kinds((vk or {}).get("draft")) == ALL_KINDS,
                       f"draft_kinds={cfg_kinds(((vk or {}).get('draft')))}")
                # linger is still editable while Running
                s.click("region.police.move", "editor", settle=0.2)
                minus, _plus = editor_linger_hits((s.view()[0] or {}), "police") if s.view()[0] else (None, None)
                minus_view = (s.view()[0] or {})
                mh = hit_by_id(minus_view, "toolbar.police.linger.minus", "editor")
                qa.add(g, "Running: Police linger - button is NOT disabled", bool(mh) and not is_disabled(mh),
                       f"hit={bool(mh)} disabled={(mh or {}).get('disabled')}")
                for _ in range(2):
                    s.click("toolbar.police.linger.minus", "editor", settle=0.08, timeout=2.0)
                v_lin, _e = s.wait_view(lambda vv: ((vv.get("draft") or {}).get("regions", {}).get("police", {}) or {}).get("linger_ms") == 800, 2.0)
                qa.add(g, "Running: linger - x2 changes draft police.linger_ms 1000 -> 800", bool(v_lin),
                       f"draft_police={(((v_lin or s.view()[0] or {}).get('draft') or {}).get('regions') or {}).get('police', {}).get('linger_ms')}")
                _close_editor_save(qa, s, g)
                disk_r = wait_config(lambda c: (((c.get("regions") or {}).get("police") or {}).get("linger_ms")) == 800, 3.0)
                core_r = wait_core(url, lambda s: (((s.get("config") or {}).get("regions") or {}).get("police") or {}).get("linger_ms") == 800, 4.0)
                qa.add(g, "Running save writes linger=800 to config.json and live core /api/state (kinds unchanged)",
                       bool(disk_r) and cfg_kinds(disk_r) == ALL_KINDS and bool(core_r)
                       and cfg_kinds((core_r or {}).get("config")) == ALL_KINDS,
                       f"disk_kinds={cfg_kinds(disk_r or disk_config())} core_applied={bool(core_r)} core_error={(core_r or s.view()[0] or {}).get('last_error')}")
                v_after_editor, _e = s.view()
                qa.add(g, "after Running save: backend pid unchanged & chips still disabled",
                       bool(v_after_editor) and v_after_editor.get("status") == "running"
                       and v_after_editor.get("backend_pid") == vr.get("backend_pid")
                       and all((pill_hits(v_after_editor)[k] or {}).get("disabled") is True for k in ALL_KINDS),
                       f"status={(v_after_editor or {}).get('status')} pid={(v_after_editor or {}).get('backend_pid')}")

        # --- stop -> Idle unlocks chips ---
        res_stop = s.click("main.start_stop", "main", settle=0.2)
        t_stop = time.time()
        vi, err = s.wait_view(lambda vv: vv.get("status") == "idle" and not vv.get("backend_pid"), 8.0)
        stop_elapsed = time.time() - t_stop
        time.sleep(0.5)
        core_dead = not H.pid_alive(vr.get("backend_pid"))
        qa.add(g, "click start/stop while Running -> Idle, backend exited, no related descendants",
               bool(vi) and res_stop.get("ok") and core_dead and not s.app.related_descendants(),
               f"click_ok={res_stop.get('ok')} elapsed={stop_elapsed:.2f}s status={(vi or s.view()[0] or {}).get('status')} core_alive={not core_dead} desc={[p.get('name') for p in s.app.related_descendants()]}")
        v_unlock, _e = s.wait_view(lambda vv: all(not is_disabled(pill_hits(vv)[k]) for k in ALL_KINDS), 3.0)
        qa.add(g, "after stop: chips unlocked (disabled=false)", bool(v_unlock),
               f"disabled={ {k: (pill_hits(v_unlock or s.view()[0] or {}).get(k) or {}).get('disabled') for k in ALL_KINDS} }")

        # --- Idle: turn music OFF via chip, persisted to config.json ---
        s.click("main.kind.music", "main", settle=0.15)
        v_off = wait_config(lambda c: cfg_kinds(c) == ["radio", "npc", "police"], 3.0)
        v_off_view, _e = s.wait_view(lambda vv: cfg_kinds(vv.get("config")) == ["radio", "npc", "police"], 2.0)
        poff = pill_hits(v_off_view or s.view()[0] or {})
        qa.add(g, "Idle: click music chip -> disk enabled_kinds=['radio','npc','police'], music.on=false",
               bool(v_off) and poff.get("music", {}).get("on") is False and all(poff[k].get("on") is True for k in ("radio", "npc", "police")),
               f"disk={cfg_kinds(v_off or disk_config())} on={on_map(poff)}")
        s.shot("qa050_gui_05_idle_music_off.png", "main")

        # --- Start again: filtered kinds take effect (3 resources) ---
        try:
            rec_path.unlink()
        except OSError:
            pass
        res_start2 = s.click("main.start_stop", "main", settle=0.25)
        vr3, err3 = s.wait_view(lambda vv: vv.get("status") == "running" and bool(vv.get("backend_pid")), 20.0)
        if not vr3:
            qa.add(g, "second start with enabled_kinds=['radio','npc','police'] reaches Running", False,
                   f"click_ok={res_start2.get('ok')} err={err3 or res_start2.get('error')} log={s.app.log_tail(600)}")
            return
        url3 = vr3.get("backend_url")
        core3 = wait_core(url3, lambda s: (s.get("status") or {}).get("resources_loaded") == 3, 25.0)
        cst3 = (core3 or {}).get("status") or {}
        rec3 = H.read_json(rec_path) or {}
        man_path = STAGING / "runtime" / "manifests" / "veyrasub-resources.json"
        man3 = H.read_json(man_path) or {}
        man_ids = [r.get("id") for r in (man3.get("resources") or []) if isinstance(r, dict)]
        qa.add(g, "next Start applies enabled_kinds: manifest & worker only radio/npc/police_unified",
               man_ids == ["radio", "npc", "police_unified"] and rec3.get("resource_ids") == ["radio", "npc", "police_unified"],
               f"manifest_ids={man_ids} worker_ids={rec3.get('resource_ids')} manifest_aware={rec3.get('manifest_aware')}")
        qa.add(g, "second Start: core resources_loaded=3 / total=3 (no music)",
               bool(core3) and cst3.get("resources_loaded") == 3 and cst3.get("resources_total") == 3,
               f"loaded={cst3.get('resources_loaded')} total={cst3.get('resources_total')} worker={str(cst3.get('worker'))[:100]}")
        vsync3, _es3 = s.wait_view(lambda vv: vv.get("resources_loaded") == 3 and vv.get("resources_total") == 3, 4.0)
        qa.add(g, "second Start: GUI state mirrors loaded/total 3/3 (music filtered)",
               bool(vsync3), f"gui_loaded={(vsync3 or {}).get('resources_loaded')} gui_total={(vsync3 or {}).get('resources_total')}")
        vrun3, _e = s.wait_view(lambda vv: all((pill_hits(vv)[k] or {}).get("disabled") is True for k in ALL_KINDS), 3.0)
        p3 = pill_hits(vrun3 or s.view()[0] or {})
        qa.add(g, "Running with music disabled: music.on=false, others on=true, all disabled=true",
               p3.get("music", {}).get("on") is False and all(p3[k].get("on") is True for k in ("radio", "npc", "police"))
               and all(p3[k].get("disabled") is True for k in ALL_KINDS),
               f"on={on_map(p3)} disabled={ {k: p3[k].get('disabled') for k in ALL_KINDS} }")

        # --- stop, then exit gracefully ---
        s.click("main.start_stop", "main", settle=0.2)
        vi2, err = s.wait_view(lambda vv: vv.get("status") == "idle" and not vv.get("backend_pid"), 8.0)
        time.sleep(0.4)
        qa.add(g, "second backend stopped -> Idle, core exited", bool(vi2) and not H.pid_alive(vr3.get("backend_pid")),
               f"status={(vi2 or s.view()[0] or {}).get('status')} core_alive={H.pid_alive(vr3.get('backend_pid'))} err={err}")
        s.exit_via_button()
    finally:
        s.dispose()


ALL_PHASES = ["inspect", "pills", "editor", "running"]


def main(argv=None):
    ap = argparse.ArgumentParser(description="VeyraSub 0.5.0 targeted native GUI QA")
    ap.add_argument("--phases", "--phase", dest="phases", default="pills,editor,running",
                    help="comma separated: inspect,pills,editor,running (or 'all')")
    ap.add_argument("--no-screenshots", action="store_true")
    ap.add_argument("--report", default="qa050_gui_report.json")
    ap.add_argument("--rebuild-staging", action="store_true")
    ap.add_argument("--list-phases", action="store_true")
    args = ap.parse_args(argv)
    if args.list_phases:
        print("\n".join(ALL_PHASES))
        return 0
    phases = ALL_PHASES if args.phases.strip().lower() == "all" else [p.strip() for p in args.phases.split(",") if p.strip()]
    bad = [p for p in phases if p not in ALL_PHASES]
    if bad:
        print("unknown phases:", bad, "valid:", ALL_PHASES)
        return 2
    for p in (REPORTS, SCREENS, RUN, LOGS, RECORDS):
        p.mkdir(parents=True, exist_ok=True)
    qa = Recorder(args)
    started = datetime.now().isoformat(timespec="seconds")
    build_info = build_staging(qa, force=args.rebuild_staging)
    if build_info is None:
        print("staging build failed")
        return 2
    qa.add("setup", "QA staging has no data/GameSub resources copied or junctioned",
           not (STAGING / "data").exists(), f"staging={STAGING} data_exists={(STAGING / 'data').exists()}")
    phase_results = {}
    for p in phases:
        t0 = time.time()
        before = len(qa.checks)
        try:
            {"inspect": phase_inspect, "pills": phase_pills, "editor": phase_editor, "running": phase_running}[p](qa)
            status = "error" if any(not c["ok"] for c in qa.checks[before:]) else "passed"
        except Exception as exc:
            status = "error"
            qa.add(p, "phase raised unexpected exception", False, f"{type(exc).__name__}: {exc}\n{traceback.format_exc()[-1000:]}")
        phase_results[p] = {"status": status, "seconds": round(time.time() - t0, 2), "checks": len(qa.checks) - before}
    passed = sum(1 for c in qa.checks if c["ok"])
    failed = sum(1 for c in qa.checks if not c["ok"])
    result = "passed" if failed == 0 and all(v["status"] == "passed" for v in phase_results.values()) else "failed"
    report = {
        "suite": "qa050_gui", "version": "0.5.0", "started_at": started,
        "finished_at": datetime.now().isoformat(timespec="seconds"), "argv": sys.argv,
        "phases": phases, "phase_results": phase_results, "result": result,
        "summary": {"passed": passed, "failed": failed, "total": len(qa.checks)},
        "checks": qa.checks, "notes": qa.notes, "screenshots": qa.screens,
        "staging": {"path": str(STAGING), "info": build_info},
        "manifest_for_mock_run": str(MANIFEST),
        "bin": _bin_state(),
    }
    ts = datetime.now().strftime("%Y%m%d_%H%M%S")
    out = REPORTS / args.report
    out.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    try:
        out.with_name(f"{out.stem}_{ts}{out.suffix}").write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    except OSError:
        pass
    print(f"\nQA050 GUI {result.upper()}: passed={passed} failed={failed} total={len(qa.checks)}")
    print("report:", out)
    print("screens:", len(qa.screens), "in", SCREENS)
    return 0 if result == "passed" else 1


if __name__ == "__main__":
    sys.exit(main())
