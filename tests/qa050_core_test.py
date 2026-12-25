#!/usr/bin/env python3
"""VeyraSub 0.5.0 targeted integration QA (mock worker -> real core -> overlays).

Scope (deliberately NOT the old full e2e/gui/regions/protocol suites):
  * mock_worker.py opt-in fixtures (old default output preserved),
  * real ``bin\\veyrasub-core.exe`` driven through the mock worker: mixed
    channel split/merge (radio+police, radio+podcast, police+police),
    four-region coexistence, enabled_kinds manifest filtering, per-region
    ``linger_ms`` (valid_until expiry and caption clear), visual overlay checks.

Run after the lead announces that 0.5.0 has landed and compiled:
    python tests\\qa050_core_test.py --phases fixtures,focused
    python tests\\qa050_core_test.py --phases focused --no-screenshots

Outputs: .cache\\qa\\0.5.0\\reports\\qa050_core_report*.json, screens in
.cache\\qa\\0.5.0\\screens\\qa050_core_*.png, logs in .cache\\qa\\0.5.0\\run\\logs.
"""

from __future__ import annotations

import argparse
import ctypes
import json
import os
import shutil
import subprocess
import sys
import threading
import time
import traceback
from datetime import datetime
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

import gui_harness as H  # noqa: E402
import mock_worker as M  # noqa: E402

QA = ROOT / ".cache" / "qa" / "0.5.0"
REPORTS = QA / "reports"
SCREENS = QA / "screens"
RUN = QA / "run"
LOGS = RUN / "logs"
CFGS = RUN / "configs"
RECORDS = RUN / "records"
CORE = ROOT / "bin" / "veyrasub-core.exe"

OVERLAY_CLASS = "VeyraSubOverlayClass"
REGIONS = ("talk", "music", "npc", "police")
OVERLAY_TITLES = {k: f"VeyraSub Overlay · {k}" for k in REGIONS}
TITLE_KEY = {v: k for k, v in OVERLAY_TITLES.items()}
ALL_KINDS = ["radio", "music", "npc", "police"]
KIND_RESOURCE = {"radio": "radio", "music": "music", "npc": "npc", "police": "police_unified"}


class Recorder:
    def __init__(self, args):
        self.args = args
        self.checks = []
        self.notes = []
        self.screens = []
        self.results = {}

    def add(self, group, name, ok, detail=""):
        ok = bool(ok)
        detail = "" if detail is None else str(detail)
        if len(detail) > 1200:
            detail = detail[:1200] + "…"
        rec = {"group": group, "name": name, "ok": ok, "detail": detail}
        self.checks.append(rec)
        print(f"{'PASS' if ok else 'FAIL'} [{group}] {name} :: {detail}", flush=True)
        return ok

    def note(self, group, text):
        text = str(text)
        self.notes.append({"group": group, "text": text})
        print(f"NOTE [{group}] {text}", flush=True)

    def shot(self, filename):
        p = SCREENS / filename
        self.screens.append(str(p))
        return p


# ---------------------------------------------------------------------------
# mock worker fixtures
# ---------------------------------------------------------------------------
def phase_fixtures(qa: Recorder):
    g = "fixtures"
    if not (HERE / "mock_worker.py").is_file():
        qa.add(g, "mock_worker.py present", False)
        return
    tmp = RUN / "fixtures"
    H.safe_remove_tree(tmp)
    tmp.mkdir(parents=True, exist_ok=True)

    def make(args_over=None, env_over=None):
        ns = argparse.Namespace(captions="off", music="off", event_key="event", no_credit=False,
                                credit_delay_ms=0, die_after_audio=None, resources=None)
        if args_over:
            for k, v in args_over.items():
                setattr(ns, k, v)
        saved = {}
        for k, v in (env_over or {}).items():
            saved[k] = os.environ.get(k)
            os.environ[k] = v
        try:
            w = M.MockWorker(ns, tmp / f"{time.time_ns()}.json", None)
        finally:
            for k, v in saved.items():
                if v is None:
                    os.environ.pop(k, None)
                else:
                    os.environ[k] = v
        return w

    # old default: four hard-coded channels, unchanged single/stack captions
    w = make()
    qa.add(g, "old default ready.channels/resource ids unchanged",
           w.resource_ids == ["radio", "music", "npc", "police_unified"], w.resource_ids)
    qa.add(g, "manifest-aware is opt-in (off by default)", w.manifest_aware is False)
    old_shapes = {
        "radio": (["radio"], "radio"),
        "npc": (["npc"], "npc"),
        "npc_nozh": (["npc"], "npc"),
        "police": (["police"], "police"),
        "music": (["music"], "music"),
        "police_stack": (["police", "police"], "mixed"),
    }
    for name, (kinds, top) in old_shapes.items():
        f = w._caption_fields(name, 5000.0, 3)
        got = [c["source_kind"] for c in f["channels"]]
        qa.add(g, f"old caption fixture {name}: channels={kinds} top={top}",
               got == kinds and f["source_kind"] == top, f"kinds={got} top={f['source_kind']}")
    f_nz = w._caption_fields("npc_nozh", 5000.0, 1)
    qa.add(g, "old npc_nozh: channel translated_text empty, top-level translation=source",
           f_nz["channels"][0]["translated_text"] == "" and f_nz["translation"] == f_nz["source"],
           f"translated_len={len(f_nz['channels'][0]['translated_text'])}")

    # new opt-in fixtures
    exp_new = {"radio_police": ["radio", "police"], "radio_podcast": ["radio", "podcast"]}
    for name, kinds in exp_new.items():
        f = w._caption_fields(name, 5000.0, 4)
        got = [c["source_kind"] for c in f["channels"]]
        ok = (got == kinds and f["source_kind"] == "mixed" and "\n" in f["source"]
              and "\n" in f["translation"] and all(c["translated_text"] for c in f["channels"]))
        qa.add(g, f"new opt-in fixture {name}: channels {kinds} split-ready mixed", ok,
               f"kinds={got} top={f['source_kind']} lines={f['source'].count(chr(10)) + 1}")

    # manifest-aware mode
    mf = tmp / "filtered.json"
    H.write_json(mf, {"version": 1, "resources": [
        {"id": "radio", "enabled": True}, {"id": "npc", "enabled": False},
        {"id": "music", "enabled": True}, {"id": "police_unified", "enabled": True}]})
    w2 = make({"resources": str(mf)}, {"VEYRASUB_MOCK_MANIFEST_AWARE": "1"})
    qa.add(g, "manifest-aware reads enabled manifest ids in order",
           w2.resource_ids == ["radio", "music", "police_unified"], w2.resource_ids)
    try:
        w3 = make({"resources": str(tmp / "missing.json")}, {"VEYRASUB_MOCK_MANIFEST_AWARE": "1"})
        qa.add(g, "manifest-aware missing manifest fails loudly", False, f"resource_ids={w3.resource_ids}")
    except ValueError as exc:
        qa.add(g, "manifest-aware missing manifest fails loudly", True, str(exc)[:160])


# ---------------------------------------------------------------------------
# core process + overlay observation
# ---------------------------------------------------------------------------
def default_config(kinds=None, talk_linger=None, music_linger=None):
    # Visual QA makes the preview cards fully opaque so pixel checks never
    # depend on whatever the user's desktop happens to show behind them.
    cfg = {"opacity": 1.0,
           "enabled_kinds": list(kinds if kinds is not None else ALL_KINDS),
           "delay_ms": 0, "visible": True,
           "regions": {k: {"linger_ms": 1000, "background_opacity": 1.0,
                           "shadow_enabled": False} for k in REGIONS}}
    if talk_linger is not None:
        cfg["regions"]["talk"]["linger_ms"] = int(talk_linger)
    if music_linger is not None:
        cfg["regions"]["music"]["linger_ms"] = int(music_linger)
    return cfg


def overlay_windows(pid):
    out = {}
    for w in H.enum_windows(pid=pid, visible_only=False):
        if w.get("class") == OVERLAY_CLASS and w.get("title") in TITLE_KEY:
            out[TITLE_KEY[w["title"]]] = w
    return out


class CoreRun:
    def __init__(self, qa, name, cfg, *, captions="off", music="off", manifest_aware=False,
                 timeout=35.0, app_dir=None, extra_env=None):
        self.qa = qa
        self.name = name
        self.cfg = cfg
        self.captions = captions
        self.music = music
        self.manifest_aware = manifest_aware
        self.timeout = timeout
        self.app_dir = Path(app_dir) if app_dir else (RUN / "mock_app")
        self.log_path = LOGS / f"qa050_core_{name}.log"
        self.proc = None
        self.url = None
        self.pid = None
        self.cfg_path = CFGS / f"{name}.json"
        self.record_path = RECORDS / f"{name}.json"
        self.extra_env = dict(extra_env or {})
        self.instance_path = None

    def start(self):
        for p in (REPORTS, SCREENS, LOGS, CFGS, RECORDS):
            p.mkdir(parents=True, exist_ok=True)
        H.write_json(self.cfg_path, self.cfg)
        if self.record_path.exists():
            self.record_path.unlink()
        rt = self.app_dir / "runtime"
        rt.mkdir(parents=True, exist_ok=True)
        self.instance_path = rt / "instance.json"
        for p in (self.instance_path, rt / "gui-test-port.txt", self.app_dir / "ui-state.json",
                  self.app_dir / "logs" / "veyrasub.log"):
            try:
                p.unlink()
            except OSError:
                pass
        env = dict(os.environ)
        for k in list(env):
            if k.startswith("VEYRASUB_MOCK_") or k in ("VEYRASUB_NO_BROWSER", "VEYRASUB_GUI_TEST"):
                env.pop(k, None)
        env.update({
            "VEYRASUB_NO_BROWSER": "1", "PYTHONUTF8": "1", "PYTHONIOENCODING": "utf-8",
            "VEYRASUB_MOCK_LIB": str(HERE / "mock_worker.py"),
            "VEYRASUB_MOCK_RECORD": str(self.record_path),
            "VEYRASUB_MOCK_LOG": str(LOGS / f"qa050_core_{self.name}_worker.log"),
            "VEYRASUB_MOCK_CAPTIONS": self.captions,
            "VEYRASUB_MOCK_MUSIC": self.music,
        })
        if self.manifest_aware:
            env["VEYRASUB_MOCK_MANIFEST_AWARE"] = "1"
        env.update(self.extra_env)
        argv = [str(CORE), "--python", sys.executable, "--app-dir", str(self.app_dir),
                "--config", str(self.cfg_path), "--verbose"]
        logf = open(self.log_path, "wb")
        self._logf = logf
        self.proc = subprocess.Popen(argv, cwd=str(ROOT), env=env, stdin=subprocess.DEVNULL,
                                     stdout=logf, stderr=subprocess.STDOUT,
                                     creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        self.pid = self.proc.pid
        return self

    def log_text(self):
        try:
            self._logf.flush()
        except Exception:
            pass
        try:
            return self.log_path.read_text(encoding="utf-8", errors="replace")
        except OSError:
            return ""

    def overlays(self):
        return overlay_windows(self.pid) if self.pid else {}

    def visible_keys(self):
        return {k for k, w in self.overlays().items() if w.get("visible")}

    def state(self):
        if not self.url:
            return None
        st, js, _text, _h, err = H.http_json(self.url + "api/state", timeout=2.0)
        return js if st == 200 and isinstance(js, dict) else None

    def status(self):
        s = self.state()
        return (s or {}).get("status") or {}

    def wait_url(self, timeout=None):
        deadline = time.time() + (timeout or self.timeout)
        while time.time() < deadline:
            if self.proc.poll() is not None:
                return None
            info = H.read_json(self.instance_path) if self.instance_path else None
            if isinstance(info, dict):
                pid = info.get("pid")
                url = info.get("settings_url")
                if isinstance(url, str) and url.startswith("http") and (pid is None or pid == self.pid):
                    self.url = url if url.endswith("/") else url + "/"
                    return self.url
            time.sleep(0.04)
        return None

    def wait_ready(self, expect_loaded=4, timeout=None, require_clean=True):
        """Wait for instance URL + resources_loaded==expect_loaded (+issues empty)."""
        deadline = time.time() + (timeout or self.timeout)
        if self.url is None and self.wait_url(timeout) is None:
            return None
        last = None
        while time.time() < deadline:
            if self.proc.poll() is not None:
                return None
            s = self.state()
            if s:
                st = s.get("status") or {}
                last = st
                loaded = st.get("resources_loaded")
                issues = st.get("resources_issues")
                worker = str(st.get("worker") or "")
                if loaded == expect_loaded and (issues in (None, [], ()) or not require_clean):
                    if require_clean and ("失败" in worker or "错误" in worker):
                        return s
                    return s
            time.sleep(0.04)
        if last is not None:
            self.last_status = last
        return None

    def record(self):
        return H.read_json(self.record_path)

    def stop(self, timeout=6.0):
        rc = None
        if self.proc is not None and self.proc.poll() is None:
            if self.url:
                try:
                    H.http_json(self.url + "api/action", method="POST", payload={"action": "quit"}, timeout=2.0)
                except Exception:
                    pass
            try:
                rc = self.proc.wait(timeout=timeout)
            except subprocess.TimeoutExpired:
                try:
                    H.related_descendants(self.pid)
                except Exception:
                    pass
                subprocess.run(["taskkill", "/PID", str(self.pid), "/T", "/F"],
                               capture_output=True, timeout=15)
                try:
                    rc = self.proc.wait(timeout=4)
                except Exception:
                    rc = None
        elif self.proc is not None:
            rc = self.proc.poll()
        try:
            self._logf.close()
        except Exception:
            pass
        return rc


class VisibilityTracker(threading.Thread):
    """Records first-visible and next-hidden transitions of one overlay window."""

    def __init__(self, run: CoreRun, key: str):
        super().__init__(daemon=True)
        # NB: do not name this attribute ``run`` — it would shadow Thread.run.
        self.core = run
        self.key = key
        self.stop_evt = threading.Event()
        self.t_start = None
        self.t_first_vis = None
        self.t_hidden = None
        self.hwnd = 0

    def run(self):
        while not self.stop_evt.is_set():
            if not self.hwnd:
                w = self.core.overlays().get(self.key)
                if w:
                    self.hwnd = w["hwnd"]
            if self.hwnd:
                vis = bool(H.user32.IsWindowVisible(self.hwnd))
                now = time.time()
                if vis and self.t_first_vis is None:
                    self.t_first_vis = now
                if self.t_first_vis is not None and not vis and self.t_hidden is None:
                    self.t_hidden = now
                    return
            time.sleep(0.012)

    def wait_done(self, timeout=8.0):
        deadline = time.time() + timeout
        while time.time() < deadline:
            if self.t_hidden is not None:
                return True
            if self.core.proc.poll() is not None:
                return False
            time.sleep(0.02)
        return self.t_hidden is not None

    def span_ms(self):
        if self.t_first_vis is None or self.t_hidden is None:
            return None
        return (self.t_hidden - self.t_first_vis) * 1000.0


def bright_pixels(w, h, bgra, luma_min=150.0):
    """Count bright glyph pixels. Pair with opaque card backgrounds in QA."""
    if not bgra or w <= 0 or h <= 0:
        return 0
    mv = memoryview(bgra)
    n = min(w * h, len(mv) // 4)
    count = 0
    b = mv[: n * 4]
    need = int(luma_min * 1000)
    for i in range(0, n * 4, 4):
        # BGRA: luma weights R=299, G=587, B=114 (x1000)
        if 114 * b[i] + 587 * b[i + 1] + 299 * b[i + 2] >= need:
            count += 1
    return count


def grab_region(rect):
    l, t, r, b = [int(v) for v in rect]
    w, h, buf = H.grab_screen((l, t, r, b))
    return w, h, buf, bright_pixels(w, h, buf)


def save_shot(qa: Recorder, name, w, h, buf):
    if qa.args.no_screenshots or not buf or w <= 0 or h <= 0:
        return None
    path = qa.shot(name)
    H.write_png(path, w, h, buf)
    return str(path)


def sample_regions(qa: Recorder, run: CoreRun, baselines: dict, prefix=None, keys=REGIONS):
    wins = run.overlays()
    out = {}
    for k in keys:
        w = wins.get(k)
        if not w:
            out[k] = {"visible": False, "missing": True}
            continue
        try:
            cw, ch, buf, bright = grab_region(w["rect"])
        except Exception as exc:
            out[k] = {"visible": bool(w.get("visible")), "rect": w["rect"], "error": str(exc)}
            continue
        base = baselines.get(k) or {}
        rect_ok = (tuple(base.get("rect") or ()) == tuple(w["rect"]) and base.get("w") == cw
                   and base.get("h") == ch)
        ink = bright if rect_ok else None
        entry = {"visible": bool(w.get("visible")), "rect": list(w["rect"]), "w": cw, "h": ch,
                 "ink": ink, "delta": ink, "rect_ok": rect_ok}
        # Only persist on-screen evidence for windows that are actually shown;
        # a hidden capture would just be a screenshot of the user's desktop.
        if prefix and entry["visible"]:
            fn = f"qa050_core_{prefix}_{k}.png"
            entry["file"] = save_shot(qa, fn, cw, ch, buf)
        out[k] = entry
    return out


def wait_visible_set(run: CoreRun, expected: set, timeout=3.0):
    deadline = time.time() + timeout
    vis = set()
    while time.time() < deadline:
        vis = run.visible_keys()
        if vis == expected:
            return vis, True
        if run.proc.poll() is not None:
            break
        time.sleep(0.03)
    return vis, vis == set(expected)


def launch_and_check(qa: Recorder, name, cfg, captions, music, expected_visible: set,
                     *, baselines, prefix=None, manifest_aware=False, expect_loaded=4,
                     status_checks=None, rec_checks=None, post=None, settle=0.45):
    g = name
    run = CoreRun(qa, name, cfg, captions=captions, music=music, manifest_aware=manifest_aware).start()
    try:
        st = run.wait_ready(expect_loaded=expect_loaded)
        if not st:
            qa.add(g, "core ready with mock resources_loaded", False,
                   f"loaded_expected={expect_loaded} last={getattr(run, 'last_status', None)} log={run.log_text()[-500:]}")
            return
        qa.add(g, "core ready with mock resources_loaded", True,
               f"pid={run.pid} loaded={run.status().get('resources_loaded')} total={run.status().get('resources_total')}")
        if captions in ("off", "none", "", "0"):
            time.sleep(0.25)
            vis = run.visible_keys()
        else:
            vis, ok = wait_visible_set(run, expected_visible, timeout=3.0)
            time.sleep(settle)
            vis = run.visible_keys()
        qa.add(g, f"visible overlay regions == {sorted(expected_visible)}", vis == expected_visible,
               f"actual={sorted(vis)}")
        samples = sample_regions(qa, run, baselines, prefix=prefix)
        for k in REGIONS:
            s = samples.get(k) or {}
            if k in expected_visible:
                if expected_visible == {k} or prefix:
                    d = s.get("delta")
                    qa.add(g, f"overlay {k}: visible with rendered ink", bool(s.get("visible")) and d is not None and d >= 250,
                           f"ink_bright_pixels={s.get('ink')} rect={s.get('rect')} file={s.get('file')}")
            else:
                # Screen pixels belong to the live desktop when our layered
                # window is hidden, so hidden state is judged by window state.
                qa.add(g, f"overlay {k}: hidden (window not visible)",
                       s.get("visible") is False,
                       f"visible={s.get('visible')} bright_scan={s.get('ink')} (desktop background ignored)")
        state = run.state() or {}
        status = state.get("status") or {}
        qa.note(g, "status=" + json.dumps({k: status.get(k) for k in (
            "caption_active", "source_kind", "translation_available", "music_active", "music_current_index",
            "music_cues_count", "resources_loaded", "resources_total", "worker") if k in status}, ensure_ascii=False))
        if status_checks:
            for label, pred in status_checks.items():
                got = status
                try:
                    ok = bool(pred(status))
                except Exception as exc:
                    ok = False
                    got = f"pred error {exc}"
                qa.add(g, f"status: {label}", ok, f"status_snapshot={ {k: status.get(k) for k in ('caption_active','source_kind','translation_available','music_active','music_current_index','music_cues_count')} }")
        if rec_checks:
            rec = run.record() or {}
            rec_checks(qa, g, rec, status)
        if post:
            post(qa, g, run, state, samples, status)
        return samples, status
    finally:
        rc = run.stop()
        left = H.related_descendants(run.pid) if run.pid else []
        qa.add(g, "core exited and no related descendants remain", rc is not None and not left,
               f"rc={rc} descendants={[p.get('name') for p in left]}")


def phase_focused(qa: Recorder):
    H.enable_dpi_awareness()
    if not CORE.is_file():
        qa.add("setup", "bin/veyrasub-core.exe present", False, str(CORE))
        return

    # fresh mock app copy (program shim + our mock_worker.py; no recognition data)
    app = RUN / "mock_app"
    if app.exists():
        H.safe_remove_tree(app)
    shutil.copytree(HERE / "mock_app", app)
    shutil.copy2(HERE / "mock_worker.py", app / "mock_worker.py")

    # ---- 1. baseline: all four overlay windows exist, hidden; capture desktop ----
    base_run = CoreRun(qa, "base", default_config(), captions="off", music="off")
    baselines = {}
    try:
        st = base_run.start().wait_ready()
        ok = bool(st)
        qa.add("base", "core ready with 4 default resources", ok, f"status={(base_run.status() or {}).get('resources_loaded')}")
        if ok:
            time.sleep(0.35)
            wins = base_run.overlays()
            qa.add("base", "four overlay windows exist (talk/music/npc/police)",
                   set(wins) == set(REGIONS), f"found={sorted(wins)} details={ {k: (v.get('class'), v.get('title')) for k, v in wins.items()} }")
            qa.add("base", "all overlay windows hidden before captions",
                   all(not w.get("visible") for w in wins.values()),
                   f"visible={base_run.visible_keys()}")
            for k in REGIONS:
                w = wins.get(k)
                if not w:
                    continue
                base = w.get("rect") or [0, 0, 0, 0]
                cw, ch = int(base[2] - base[0]), int(base[3] - base[1])
                baselines[k] = {"rect": list(base), "w": cw, "h": ch}
            qa.note("base", "opaque-card baselines=" + json.dumps(baselines, ensure_ascii=False))
    finally:
        rc = base_run.stop()
        qa.add("base", "baseline core stopped cleanly", rc is not None, f"rc={rc}")

    if not baselines:
        qa.add("setup", "desktop baselines captured", False, "cannot run visual scenarios")
        return

    # ---- 2. caption split/merge visibility + ink comparisons ----
    def st_caption(kind):
        return lambda st: bool(st.get("caption_active")) and st.get("source_kind") == kind and st.get("translation_available") is True

    radio = launch_and_check(qa, "radio", default_config(), "hold:radio", "off", {"talk"},
                             baselines=baselines, prefix="radio", status_checks={"caption_active, radio, translation": st_caption("radio")})

    rp = launch_and_check(qa, "radio_podcast", default_config(), "hold:radio_podcast", "off", {"talk"},
                          baselines=baselines, prefix="radio_podcast",
                          status_checks={"caption_active, radio, translation": st_caption("radio")})
    if radio and rp:
        r_ink = max(0, (radio[0].get("talk") or {}).get("delta") or 0)
        rp_ink = max(0, (rp[0].get("talk") or {}).get("delta") or 0)
        qa.add("radio_podcast", "radio+podcast merged into ONE Talk card with MORE ink than radio-only",
               rp_ink > r_ink * 1.15, f"radio_only_delta={r_ink} radio_podcast_delta={rp_ink} ratio={rp_ink / max(1, r_ink):.2f}")
        qa.add("radio_podcast", "Talk ink has no Police-style separate region visible",
               (rp[0].get("police") or {}).get("visible") is False, f"police={rp[0].get('police')}")

    police = launch_and_check(qa, "police", default_config(), "hold:police", "off", {"police"},
                              baselines=baselines, prefix="police", status_checks={"caption_active, police, translation": st_caption("police")})
    pstack = launch_and_check(qa, "police_stack", default_config(), "hold:police_stack", "off", {"police"},
                              baselines=baselines, prefix="police_stack",
                              status_checks={"caption_active, police, translation": st_caption("police")})
    if police and pstack:
        p_ink = max(0, (police[0].get("police") or {}).get("delta") or 0)
        ps_ink = max(0, (pstack[0].get("police") or {}).get("delta") or 0)
        qa.add("police_stack", "police+police stacked in ONE Police card with MORE ink than single police",
               ps_ink > p_ink * 1.15, f"police_single_delta={p_ink} police_stack_delta={ps_ink} ratio={ps_ink / max(1, p_ink):.2f}")

    mix = launch_and_check(qa, "radio_police", default_config(), "hold:radio_police", "off", {"talk", "police"},
                           baselines=baselines, prefix="radio_police",
                           status_checks={"caption_active, Talk first => radio, translation": st_caption("radio")})
    if mix and radio and police:
        t_ink = max(0, (mix[0].get("talk") or {}).get("delta") or 0)
        p_ink = max(0, (mix[0].get("police") or {}).get("delta") or 0)
        r_ink = max(0, (radio[0].get("talk") or {}).get("delta") or 0)
        single_p = max(0, (police[0].get("police") or {}).get("delta") or 0)
        qa.add("radio_police", "Talk ink matches radio-only card (not merged with police)",
               t_ink >= r_ink * 0.55 and t_ink <= r_ink * 1.6,
               f"mix_talk_delta={t_ink} radio_only_delta={r_ink}")
        qa.add("radio_police", "Police ink matches police-only card",
               p_ink >= single_p * 0.55 and p_ink <= single_p * 1.6,
               f"mix_police_delta={p_ink} police_only_delta={single_p}")

    # ---- 3. quad: Talk + Music + Npc + Police all visible together ----
    def quad_post(qa2, g, run, state, samples, status):
        inks = {k: (samples.get(k) or {}).get("ink") for k in REGIONS}
        qa2.add(g, "all four regions rendered (no region masks another)",
                all((samples.get(k) or {}).get("visible") and (samples.get(k) or {}).get("delta", 0) >= 250 for k in REGIONS),
                f"visible={sorted(run.visible_keys())} inks={inks}")

    # "hold:0" is lyric index 0 (not the intro); the intro is "hold:intro" (-1).
    launch_and_check(qa, "quad", default_config(), "quad", "hold:intro", set(REGIONS),
                     baselines=baselines, prefix="quad",
                     status_checks={"music priority: music_active true": lambda st: st.get("music_active") is True,
                                    "music priority: caption_active false": lambda st: st.get("caption_active") is False,
                                    "music intro current_index == -1": lambda st: st.get("music_current_index") == -1},
                     post=quad_post, settle=0.65)

    # ---- 4. enabled_kinds filtering (manifest-aware mock worker) ----
    def manifest_post(expected_ids, expected_total):
        def post(qa2, g, run, state, samples, status):
            man = H.read_json(app / "runtime" / "manifests" / "veyrasub-resources.json") or {}
            rows = man.get("resources") if isinstance(man, dict) else None
            ids = [r.get("id") for r in rows if isinstance(r, dict)] if isinstance(rows, list) else None
            qa2.add(g, f"filtered manifest keeps only {expected_ids}", ids == expected_ids, f"manifest_ids={ids}")
            log = run.log_text()
            qa2.add(g, "log reports filtered manifest", "识别资源清单已过滤" in log,
                    f"log_has_filter={'识别资源清单已过滤' in log} tail={log[-300:]}")
            rec = run.record() or {}
            qa2.add(g, "mock worker announced only enabled resource ids", rec.get("resource_ids") == expected_ids,
                    f"resource_ids={rec.get('resource_ids')} manifest_aware={rec.get('manifest_aware')}")
            qa2.add(g, "state resources_total/loaded match selected kinds",
                    status.get("resources_total") == expected_total and status.get("resources_loaded") == expected_total,
                    f"loaded={status.get('resources_loaded')} total={status.get('resources_total')} expected={expected_total}")
        return post

    launch_and_check(qa, "kinds_radio_police", default_config(kinds=["radio", "police"]), "quad", "hold:0",
                     {"talk", "police"}, baselines=baselines, prefix="kinds_radio_police",
                     manifest_aware=True, expect_loaded=2,
                     post=manifest_post(["radio", "police_unified"], 2), settle=0.6)
    launch_and_check(qa, "kinds_radio_only", default_config(kinds=["radio"]), "quad", "hold:0",
                     {"talk"}, baselines=baselines, prefix="kinds_radio_only",
                     manifest_aware=True, expect_loaded=1,
                     post=manifest_post(["radio"], 1), settle=0.6)
    launch_and_check(qa, "kinds_music_only", default_config(kinds=["music"]), "quad", "hold:0",
                     {"music"}, baselines=baselines, prefix="kinds_music_only",
                     manifest_aware=True, expect_loaded=1,
                     post=manifest_post(["music"], 1), settle=0.6)

    # ---- 5. per-region linger_ms timing ----
    def timing_run(name, captions, music, talk_linger, low_ms, high_ms):
        g = name + "_timing"
        run = CoreRun(qa, name, default_config(talk_linger=talk_linger), captions=captions, music=music).start()
        tracker = VisibilityTracker(run, "talk")
        tracker.start()
        try:
            st = run.wait_ready(expect_loaded=4)
            if not st:
                qa.add(g, "core ready for timing", False, f"last={getattr(run, 'last_status', None)} log={run.log_text()[-400:]}")
                return None
            done = tracker.wait_done(timeout=max(4.0, (high_ms + 1500) / 1000.0))
            span = tracker.span_ms()
            ok = done and span is not None and low_ms <= span <= high_ms
            qa.add(g, f"visible window span within [{low_ms:.0f},{high_ms:.0f}]ms (linger={talk_linger}ms, {captions})",
                   ok, f"span_ms={None if span is None else round(span, 1)} events first_vis={tracker.t_first_vis} hidden={tracker.t_hidden} done={done}")
            return span
        finally:
            rc = run.stop()
            qa.add(g, "core stopped cleanly after timing", rc is not None, f"rc={rc}")

    e0 = timing_run("linger_expire_0", "pulse:radio:600:0", "off", 0, 500, 1300)
    e1600 = timing_run("linger_expire_1600", "pulse:radio:600:0", "off", 1600, 2000, 3000)
    if e0 is not None and e1600 is not None:
        qa.add("linger_expire", "linger 1600ms keeps the Talk overlay up ~1.6s longer after valid_until expiry",
               e1600 - e0 >= 1150, f"span(linger=0)={e0:.0f}ms span(linger=1600)={e1600:.0f}ms delta={e1600 - e0:.0f}ms")
    n0 = timing_run("linger_clear_0", "pulse:radio:5000:500", "off", 0, 400, 1150)
    n1600 = timing_run("linger_clear_1600", "pulse:radio:5000:500", "off", 1600, 1900, 2900)
    if n0 is not None and n1600 is not None:
        qa.add("linger_clear", "caption clear (None) also honours per-region linger_ms",
               n1600 - n0 >= 1150, f"span(linger=0)={n0:.0f}ms span(linger=1600)={n1600:.0f}ms delta={n1600 - n0:.0f}ms")


# ---------------------------------------------------------------------------
# runner
# ---------------------------------------------------------------------------
ALL_PHASES = ["fixtures", "focused"]


def main(argv=None):
    ap = argparse.ArgumentParser(description="VeyraSub 0.5.0 targeted core integration QA")
    ap.add_argument("--phases", default=",".join(ALL_PHASES),
                    help="comma separated: fixtures,focused (or 'all')")
    ap.add_argument("--no-screenshots", action="store_true")
    ap.add_argument("--report", default="qa050_core_report.json")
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
    for p in (REPORTS, SCREENS, RUN, LOGS, CFGS, RECORDS):
        p.mkdir(parents=True, exist_ok=True)
    started = datetime.now().isoformat(timespec="seconds")
    qa = Recorder(args)
    phase_results = {}
    for p in phases:
        t0 = time.time()
        before = len(qa.checks)
        try:
            {"fixtures": phase_fixtures, "focused": phase_focused}[p](qa)
            status = "error" if any(not c["ok"] for c in qa.checks[before:]) else "passed"
        except Exception as exc:
            status = "error"
            qa.add(p, "phase raised unexpected exception", False, f"{type(exc).__name__}: {exc}\n{traceback.format_exc()[-900:]}")
        phase_results[p] = {"status": status, "seconds": round(time.time() - t0, 2),
                            "checks": len(qa.checks) - before}
    passed = sum(1 for c in qa.checks if c["ok"])
    failed = sum(1 for c in qa.checks if not c["ok"])
    result = "passed" if failed == 0 and all(v["status"] == "passed" for v in phase_results.values()) else "failed"
    report = {
        "suite": "qa050_core", "version": "0.5.0", "started_at": started,
        "finished_at": datetime.now().isoformat(timespec="seconds"), "argv": sys.argv,
        "phases": phases, "phase_results": phase_results,
        "result": result, "summary": {"passed": passed, "failed": failed, "total": len(qa.checks)},
        "checks": qa.checks, "notes": qa.notes, "screenshots": qa.screens,
        "core_exe": str(CORE), "core_sha256": H.sha256_file(CORE) if CORE.is_file() else None,
        "core_size": CORE.stat().st_size if CORE.is_file() else None,
    }
    ts = datetime.now().strftime("%Y%m%d_%H%M%S")
    out = REPORTS / args.report
    out.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    stamp = out.with_name(f"{out.stem}_{ts}{out.suffix}")
    try:
        stamp.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    except OSError:
        pass
    print(f"\nQA050 CORE {result.upper()}: passed={passed} failed={failed} total={len(qa.checks)}")
    print("report:", out)
    print("screens:", len(qa.screens), "in", SCREENS)
    return 0 if result == "passed" else 1


if __name__ == "__main__":
    sys.exit(main())
