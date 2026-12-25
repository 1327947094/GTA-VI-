#!/usr/bin/env python3
"""VeyraSub 0.3.0 native desktop App — GUI acceptance test (QA owned).

Run with a bare system Python (ctypes + stdlib only):
    python tests/gui_test.py                       # all phases (default,editor,styles,run,real)
    python tests/gui_test.py --phase default
    python tests/gui_test.py --phase editor,styles  # comma separated
    python tests/gui_test.py --phase run --no-screenshots
    python tests/gui_test.py --phase real --real-timeout 600
    python tests/gui_test.py --phase inspect       # dump gui-state + hits (adaptation aid)

Phases
  default  staged exe launched with NO arguments: visible VeyraSubAppClass main window, PE GUI
           subsystem, no console/bat, Idle, no backend/core child, no browser; main screenshot;
           device dropdown; click 设置 -> VeyraSubEditorClass layered fullscreen editor with
           WS_EX_LAYERED|TOPMOST|TOOLWINDOW and no caption, STILL no backend/browser; Esc cancels
           back to main (foreground) with config byte-identical; 退出 exits cleanly; relaunch
           works (mutex released); a second instance exits and brings the first window forward.
  editor   no-arg launch -> 设置: drag talk body (x/y follow cursor in logical px), drag 8 handles
           (nw/n/ne/e/se/s/sw/w exist; se/e/w/nw exercised): working copy changes immediately in
           gui-state.draft, config.json untouched; 保存并关闭 writes config.json, closes editor,
           main back in foreground; reopen shows saved draft; 恢复默认 resets draft only; 取消
           discards; Esc discards.
  styles   explicit `--gui --app-dir --config <temp config>`: per region (talk/music/npc):
           background palette (>=12 swatches + opacity stepper + clamp), text palette (click
           applies & closes), font +/- (step 2, clamp 16..96), shadow toggle, shadow popover
           (enabled, >=12 colours, opacity -/+ 0.05, blur -/+ 1, x/y offset -/+ 0.5); baseline
           config untouched, live preview screenshot diff before save; save -> config JSON fields
           match draft for all 3 regions.  Bottom bar: 4 mode segments, global opacity -/+ (0.05,
           clamp 0.20..1.0), delay -/+ (50ms, clamp 0..2000), 恢复默认, save -> JSON verified.
  run      mock worker (--python sys.executable + VEYRASUB_MOCK_*): click 启动字幕 -> GUI Running,
           veyrasub-core.exe child, instance.json matches, core /api/state resources_loaded==4;
           open 设置 while running, change style/mode, save -> core /api/state reflects new config
           immediately, same backend pid; click 停止字幕 -> Idle, core/worker gone, instance.json
           gone, port closed; start again + 退出 while running -> GUI rc 0 and all children gone;
           relaunch works.
  real     same start/config/stop/exit flow with the bundled runtime (no --python override),
           waiting up to --real-timeout (default 480s) for resources_loaded==4; asserts worker
           python is <staging>/runtime/python.exe (no system Python); GUI process is native.
           Expensive (minutes) — run alone or after the mock phases.
  hotkeys  OPTIONAL (real system input): Ctrl+Alt+O opens editor, Ctrl+Alt+H toggles core
           visible, Ctrl+Alt+Q exits GUI+backend.  Not part of `all` (steals real keyboard focus).
  inspect  launches staged GUI, opens editor, dumps raw gui-state + hit table; best-effort exit.

Outputs
  reports:     .cache/qa/0.3.0/reports/gui_report.json (+ timestamped copy, state dumps)
  screenshots: .cache/qa/0.3.0/screens/*.png
  run/logs:    .cache/qa/0.3.0/run/logs/*.log
  staging:     .cache/qa/0.3.0/app (bin copies + hard-linked runtime + assets + mock gamesub)

Nothing in the real VeyraSub app_dir / config.json / ui-state.json is modified by this script;
only .cache/qa/0.3.0 is written (plus screenshots inside it).
"""
from __future__ import annotations

import argparse
import copy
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

sys.path.insert(0, str(Path(__file__).resolve().parent))
import gui_harness as H  # noqa: E402

ROOT = H.ROOT
QA = H.QA_DIR
RUN = H.RUN_DIR
REPORTS = H.REPORTS_DIR
SCREENS = H.SCREENS_DIR
TESTS = H.TESTS_DIR
STAGING = H.STAGING_DIR

CHECKS: list[dict] = []
SCREENSHOTS: list[dict] = []
REPORT: dict = {}
ARGS = None
NO_SHOTS = False

MODES = ["bilingual", "zh_only", "zh_priority", "source_only"]
REGIONS = ("talk", "music", "npc")
HANDLES = ("nw", "n", "ne", "e", "se", "s", "sw", "w")


# ===========================================================================
# Result bookkeeping
# ===========================================================================
def jd(obj, limit: int = 1600) -> str:
    if isinstance(obj, str):
        s = obj
    else:
        try:
            s = json.dumps(obj, ensure_ascii=False)
        except Exception:
            s = repr(obj)
    return s if len(s) <= limit else s[:limit] + f"…(+{len(s) - limit})"


def add(group: str, name: str, ok, detail="") -> bool:
    if ok is None:
        tag = "NOTE"
    elif ok:
        tag = "PASS"
    else:
        tag = "FAIL"
    if detail is None:
        detail = ""
    if not isinstance(detail, str):
        detail = jd(detail, 4000)
    item = {"group": group, "name": name, "ok": None if ok is None else bool(ok), "detail": detail[:4000]}
    CHECKS.append(item)
    line = f"{tag} [{group}] {name}"
    if detail:
        line += " :: " + detail[:500].replace("\n", " ")
    print(line, flush=True)
    return item["ok"] is True


def note(group: str, name: str, detail=""):
    return add(group, name, None, detail)


def _safe(pred, arg) -> bool:
    try:
        return bool(pred(arg))
    except Exception:
        return False


def close(a, b, tol: float = 0.011) -> bool:
    try:
        return abs(float(a) - float(b)) <= tol
    except Exception:
        return False


# ===========================================================================
# Target aliases (hit ids).  GUI implementers were given the first spelling;
# the rest are tolerated fallbacks so a rename does not require test surgery.
# ===========================================================================
MAIN_SETTINGS = ["main.settings", "main.setting", "main.btn.settings", "main.gear", "settings.open", "settings"]
MAIN_START = ["main.start_stop", "main.start", "main.stop", "main.toggle_run", "main.primary", "main.run", "start_stop"]
MAIN_EXIT = ["main.exit", "main.btn.exit", "main.quit", "main.close", "exit"]
MAIN_DEVICE = ["main.device", "main.device.trigger", "main.device_select", "main.device_button", "main.device.selector", "device_select", "device.trigger"]
MAIN_DEVICE_REFRESH = ["main.device.refresh", "main.device_refresh", "device_refresh", "device.refresh"]
ED_SAVE = ["editor.save", "editor.save_close", "editor.save_and_close", "editor.btn.save", "bottom.save", "save_close", "bar_save", "save"]
ED_CANCEL = ["editor.cancel", "editor.btn.cancel", "bottom.cancel", "bar_cancel", "cancel"]
ED_RESTORE = ["editor.restore_defaults", "editor.restore", "editor.reset", "editor.defaults", "bottom.restore_defaults", "bar_reset", "restore_defaults", "restore"]
BG_POP = ("bgpop", "bg_pop", "bg.popover", "popover.bg", "pop.bg", "bgpalette", "bg.palette", "popover_bg")
TEXT_POP = ("textpop", "text_pop", "text.popover", "popover.text", "pop.text", "textpalette", "text.palette", "popover_text")
SHADOW_POP = ("shadowpop", "shadow_pop", "shadow.popover", "popover.shadow", "pop.shadow", "shadowpalette", "popover_shadow")


def mode_targets(mode: str):
    return [f"editor.mode.{mode}", f"mode.{mode}", f"mode_{mode}", f"editor.{mode}", f"editor.mode.{mode}.segment",
            f"mode.{mode}.segment", f"editor.mode_{mode}"]


def region_move(key: str):
    return [f"region.{key}.move", f"editor.region.{key}.move", f"region.{key}.body", f"region.{key}.move_body",
            f"region.{key}.drag", f"editor.region.{key}.body", f"region.{key}.select", f"region_{key}_body",
            f"editor.region_{key}.move", f"region_{key}.move"]


def region_resize(key: str, h: str):
    return [f"region.{key}.resize.{h}", f"region.{key}.handle.{h}", f"editor.region.{key}.resize.{h}",
            f"region.{key}.resize_handle.{h}", f"region.{key}.{h}", f"region.{key}.handle_{h}",
            f"handle_{key}_{h}", f"handle.{key}.{h}", f"region_{key}_handle_{h}", f"region_{key}_resize_{h}"]


def toolbar(key: str, part: str):
    table = {
        "bg": ["bg", "background", "bg.color", "bgcolor", "bg_button", "bg.btn"],
        "text": ["text", "text.color", "textcolor", "text_color", "color", "text_button"],
        "font.minus": ["font.minus", "font_minus", "fontsize.minus", "fontsize_minus", "font.dec", "font.size.minus"],
        "font.plus": ["font.plus", "font_plus", "fontsize.plus", "fontsize_plus", "font.inc", "font.size.plus"],
        "shadow.toggle": ["shadow.toggle", "shadow_toggle", "shadow.enabled", "shadow_enabled", "shadow.switch", "shadow"],
        "shadow.more": ["shadow.more", "shadow_more", "shadow.options", "shadow.settings", "shadow.expand", "shadow.dropdown"],
    }[part]
    ux = {
        "bg": "bg", "text": "text", "font.minus": "font_minus", "font.plus": "font_plus",
        "shadow.toggle": "shadow", "shadow.more": "more",
    }[part]
    out = [f"toolbar_{key}_{ux}"] + [f"toolbar.{key}.{s}" for s in table] + [f"editor.toolbar.{key}.{s}" for s in table]
    out += [f"toolbar.{key}.shadow.{s}" for s in table] if part.startswith("shadow") else []
    out += [f"toolbar_{key}_{s}" for s in table]
    return out


def pop_action(prefixes, action: str):
    """Candidate hit ids for a popover stepper/toggle: <prefix>.<action> and _ variant."""
    out = []
    # UX_SPEC short names on the popover_* prefix: popover_shadow_enable, popover_shadow_x_minus...
    short = {"opacity.minus": "opacity_minus", "opacity.plus": "opacity_plus", "blur.minus": "blur_minus",
             "blur.plus": "blur_plus", "enabled": "enable", "offset_x.minus": "x_minus", "offset_x.plus": "x_plus",
             "offset_y.minus": "y_minus", "offset_y.plus": "y_plus"}
    if action in short:
        for p in prefixes:
            out.append(f"{p}_{short[action]}")
    for p in prefixes:
        out.append(f"{p}.{action}")
        out.append(f"{p}_{action.replace('.', '_')}")
    # a couple of common verb variants
    base, _, tail = action.partition(".")
    if tail in ("minus", "plus"):
        alt = {"minus": ("dec", "decrease", "sub", "-"), "plus": ("inc", "increase", "add", "+")}[tail]
        for a in alt:
            for p in prefixes:
                out.append(f"{p}.{base.lower()}.{a}" if a not in ("-", "+") else f"{p}.{base.lower()}.{a}")
    return out


# ===========================================================================
# View / draft / hit helpers
# ===========================================================================
def view_now(api):
    raw, err = api.get_state()
    if raw is None:
        return None, err
    return H.state_view(raw), ""


def view_last(api):
    raw = api.last_state
    return H.state_view(raw) if isinstance(raw, dict) else None


def free_point_in_hit(view, hit, margin: float = 6.0, step: float = 4.0):
    """Pick a point inside `hit` that no OTHER hit rect covers.

    Region cards can overlap after the user moves them; a body's geometric centre
    may then sit under another region's toolbar/handles, and hit-testing (correctly)
    selects the top-most element.  Drags on a body should start from a clear spot.
    """
    if not isinstance(hit, dict) or not all(k in hit for k in ("x", "y", "w", "h")):
        return None
    others = [h for h in (view or {}).get("hits", [])
              if isinstance(h, dict) and h.get("id") != hit.get("id") and all(k in h for k in ("x", "y", "w", "h"))]

    def covered(x, y):
        for o in others:
            ox, oy = float(o["x"]), float(o["y"])
            if ox <= x <= ox + float(o["w"]) and oy <= y <= oy + float(o["h"]):
                return True
        return False

    x0, y0 = float(hit["x"]) + margin, float(hit["y"]) + margin
    x1, y1 = float(hit["x"]) + float(hit["w"]) - margin, float(hit["y"]) + float(hit["h"]) - margin
    if x1 < x0 or y1 < y0:
        return None
    cx, cy = H.hit_center(hit)
    best, bestd = None, 1e30
    yy = y0
    while yy <= y1:
        xx = x0
        while xx <= x1:
            if not covered(xx, yy):
                d = (xx - cx) ** 2 + (yy - cy) ** 2
                if d < bestd:
                    best, bestd = (round(xx), round(yy)), d
            xx += step
        yy += step
    return best


def editor_hits(view):
    return [h for h in (view or {}).get("hits", []) if str(h.get("window", "")).lower() == "editor"]


def _idl(h) -> str:
    return str(h.get("id", "")).lower()


def find_swatch_hits(view, kind: str):
    hits = editor_hits(view)
    groups = {
        "bg": ("bgpop", "bg_pop", "bg.swatch", "bgswatch", "background.swatch", "bg.palette", "bgpalette",
               "popover_bg_swatch", "popover.bg.swatch", "popover_bg.color", "popover.bg.color"),
        "text": ("textpop", "text_pop", "text.swatch", "textswatch", "text.palette", "textpalette",
                 "popover_text_swatch", "popover.text.swatch", "popover_text.color", "popover.text.color"),
        "shadow": ("shadowpop", "shadow_pop", "shadow.swatch", "shadowswatch", "shadow.palette", "shadowpalette",
                   "popover_shadow_swatch", "popover.shadow.swatch", "popover_shadow.color"),
    }
    for pat in groups[kind]:
        sel = [h for h in hits if pat in _idl(h)]
        if sel:
            # Same prefix is shared by the popover's other hits (bgpop.opacity.*,
            # shadowpop.enabled, ...).  A palette swatch is a kind="swatch" hit
            # carrying a #RRGGBB colour; keep only those.
            sw = [h for h in sel if str(h.get("kind", "")).lower() == "swatch" or hit_color(h) is not None]
            return sw or sel
    sel = []
    for h in hits:
        i = _idl(h)
        if "swatch" not in i and str(h.get("kind", "")).lower() not in ("swatch", "color", "color_swatch"):
            continue
        if kind == "shadow":
            if "shadow" in i:
                sel.append(h)
        elif kind == "text":
            if "text" in i and "shadow" not in i:
                sel.append(h)
        else:
            if "shadow" not in i and "text" not in i and ("bg" in i or "background" in i):
                sel.append(h)
    return sel


def hit_color(h):
    for k in ("color", "hex", "value", "swatch_color", "hex_color"):
        v = h.get(k)
        if isinstance(v, str) and re.fullmatch(r"#[0-9a-fA-F]{6}", v.strip()):
            return v.strip().upper()
    return None


def find_device_options(view):
    out = []
    for h in (view or {}).get("hits", []):
        if str(h.get("window", "")).lower() != "main":
            continue
        i = _idl(h)
        kind = str(h.get("kind", "")).lower()
        if kind in ("device", "device_option", "device_item", "device.item", "deviceoption") or (
            "device" in i and any(w in i for w in ("option", "item", "entry", "row"))
        ):
            out.append(h)

    def keyf(h):
        m = re.search(r"(\d+)(?!.*\d)", _idl(h))
        return int(m.group(1)) if m else 10 ** 6

    out.sort(key=keyf)
    return out


def region_of(cfg, key: str) -> dict:
    return ((cfg or {}).get("regions") or {}).get(key) or {}


def selected_id(view):
    sel = (view or {}).get("selected_device")
    if isinstance(sel, dict):
        for k in ("id", "device_id"):
            if k in sel:
                return sel[k]
        return sel.get("name")
    return sel


def device_label_of(entry) -> str:
    if isinstance(entry, dict):
        return str(entry.get("name") or entry.get("label") or "")
    return str(entry or "")


def device_matches(view, expected_id, expected_name, expected_default=False) -> bool:
    """Accept either id or display name in selected_device (lead m00163: display name)."""
    sel = (view or {}).get("selected_device")
    nm = (view or {}).get("selected_device_name")
    if expected_default:
        if sel is None or sel == "" or sel == 0:
            return nm in (None, "") or not expected_name or nm == expected_name
        return isinstance(sel, str) and (sel == H.DEFAULT_DEVICE_LABEL or (bool(expected_name) and sel == expected_name))
    if expected_id not in (None, "") and sel == expected_id:
        return True
    if expected_name and isinstance(sel, str) and sel == expected_name:
        return True
    if expected_name and nm == expected_name:
        return True
    return False


def ui_state_matches(u, expected_id, expected_name, expected_default=False) -> bool:
    if not isinstance(u, dict):
        return False
    vals: list[str] = []

    def collect(o, depth=0):
        if depth > 4:
            return
        if isinstance(o, str):
            vals.append(o)
        elif isinstance(o, dict):
            for v in o.values():
                collect(v, depth + 1)
        elif isinstance(o, list):
            for v in o[:100]:
                collect(v, depth + 1)

    collect(u)
    if expected_default:
        return any(k in u for k in ("device_id", "selected_device", "device", "device_name", "selected_device_name", "name", "id"))
    if expected_id and expected_id in vals:
        return True
    if expected_name and expected_name in vals:
        return True
    return False


def wait_draft(api, pred, timeout: float = 2.5):
    """Wait until gui-state.draft exists and pred(draft) is truthy."""
    raw, el, err = api.wait_view(lambda v: isinstance(v.get("draft"), dict) and _safe(pred, v["draft"]), timeout=timeout)
    if raw is None:
        return None, el, err
    return H.state_view(raw)["draft"], el, ""


def wait_view_pred(api, pred, timeout: float = 6.0, desc: str = ""):
    raw, el, err = api.wait_view(pred, timeout=timeout, desc=desc)
    if raw is None:
        return None, el, err
    return H.state_view(raw), el, ""


def wait_config(path: Path, pred, timeout: float = 3.5):
    t0 = time.time()
    last = None
    while time.time() - t0 < timeout:
        last = H.read_json(path)
        if isinstance(last, dict) and _safe(pred, last):
            return last, time.time() - t0, ""
        time.sleep(0.06)
    return None, time.time() - t0, f"last config={jd(last, 400)}"


def core_state(url: str):
    if not url:
        return None, "no backend url"
    st, obj, text, _h, err = H.http_request(url.rstrip("/") + "/api/state", timeout=1.6)
    if st == 200 and isinstance(obj, dict):
        return obj, ""
    return None, err or f"HTTP {st} {text[:140]}"


def wait_core_state(url: str, pred, timeout: float, interval: float = 0.12):
    t0 = time.time()
    last = None
    lerr = ""
    while time.time() - t0 < timeout:
        obj, err = core_state(url)
        if obj is not None:
            last = obj
            try:
                if pred(obj):
                    return obj, time.time() - t0, ""
            except Exception as exc:
                lerr = f"predicate error: {exc!r}"
        else:
            lerr = err
        time.sleep(interval)
    return None, time.time() - t0, lerr or f"last={jd(last, 400)}"


def core_url(state_or_view) -> str:
    if not isinstance(state_or_view, dict):
        return ""
    url = state_or_view.get("backend_url")
    if not url:
        b = state_or_view.get("backend")
        if isinstance(b, dict):
            url = b.get("url")
        elif isinstance(b, str):
            url = b
    return str(url or "").rstrip("/")


def core_json(url: str, path: str, method: str = "GET", payload=None, timeout: float = 2.0):
    if not url:
        return None, "no backend url"
    st, obj, text, _h, err = H.http_request(url.rstrip("/") + path, method=method, payload=payload, timeout=timeout)
    if st == 200 and obj is not None:
        return obj, ""
    return None, err or f"HTTP {st} {text[:200]}"


# --- screenshots -------------------------------------------------------------
def shot_window(hwnd, filename: str, group: str) -> dict:
    path = None if NO_SHOTS else (SCREENS / filename)
    cap = H.capture_window(hwnd, path=path)
    info = {k: v for k, v in cap.items() if k != "bgra"}
    info["name"] = filename
    if path is not None and cap.get("file"):
        info["file"] = str(path)
        SCREENSHOTS.append(info)
    return info


def shot_variants(hwnd, stem: str) -> dict:
    if NO_SHOTS:
        res = {}
        for method in ("printwindow", "screen"):
            try:
                info = H.capture_printwindow(hwnd) if method == "printwindow" else H.capture_screen_region(H.window_rect(hwnd))
            except Exception as exc:
                res[method] = {"error": repr(exc)}
                continue
            res[method] = {k: v for k, v in info.items() if k != "bgra"}
        return res
    res = H.capture_variants(hwnd, SCREENS, stem)
    for method, entry in res.items():
        if entry.get("file"):
            SCREENSHOTS.append({"name": f"{stem}.{method}.png", "file": entry["file"], "method": method,
                                "stats": entry.get("stats", {})})
    return res


def full_screen(name: str | None = None):
    w, h, buf = H.grab_screen()
    path = None
    if name and not NO_SHOTS:
        path = SCREENS / name
        H.save_bgra_png(path, w, h, buf)
        SCREENSHOTS.append({"name": name, "file": str(path), "method": "screen_full", "width": w, "height": h})
    return w, h, buf, (str(path) if path else None)


def shot_ok(entry: dict | None) -> bool:
    return bool(entry) and isinstance(entry.get("stats"), dict) and entry["stats"].get("blank") is False and entry.get("w", 0) > 0


# ===========================================================================
# Context: staging, launching, API connect
# ===========================================================================
class Ctx:
    def __init__(self, args):
        self.args = args
        self.staging = STAGING
        self.build_info = None
        self.manifest = None
        self.dll = H.enable_dpi_awareness()
        H.reset_outputs([RUN / "logs", REPORTS, SCREENS])

    def ensure_staging(self, force: bool = False):
        bins = {}
        missing = []
        for name in H.EXE_NAMES:
            p = ROOT / "bin" / name
            if p.is_file():
                bins[name] = H.sha256_file(p)
            else:
                missing.append(str(p))
        if missing:
            raise RuntimeError("0.3.0 binaries not built yet: " + ", ".join(missing))
        marker = self.staging / ".qa_build.json"
        existing = H.read_json(marker) or {}
        core_ok = (self.staging / "bin" / "veyrasub-core.exe").is_file() and (self.staging / "bin" / "veyrasub.exe").is_file()
        data_ok = (self.staging / "data" / "GameSub" / ".distribution" / "resources.json").is_file()
        if force or not core_ok or not data_ok or existing.get("bins") != bins or self.args.rebuild:
            info = H.build_staging(ROOT, self.staging, config=H.default_config())
            info["bins"] = bins
            H.write_json(marker, info)
            self.build_info = info
            print(f"[staging] built {self.staging} in {info.get('build_seconds')}s (runtime files={info.get('runtime_files')})", flush=True)
        else:
            self.build_info = existing
        if not self.manifest:
            mf = H.resolve_manifest(ROOT)
            self.manifest = str(mf) if mf else None
        return self.build_info

    def prepare(self, config_name: str = "config.json", config: dict | None = None):
        """Reset mutable files in staging for a fresh GUI launch."""
        self.ensure_staging()
        cfg_path = self.staging / config_name
        H.write_json(cfg_path, config if config is not None else H.default_config())
        for rel in ("runtime/instance.json", "runtime/gui-test-port.txt", "ui-state.json", "logs/veyrasub.log"):
            p = self.staging / rel
            try:
                if p.exists():
                    p.unlink()
            except OSError:
                pass
        for p in (self.staging / "runtime" / "manifests").glob("*.json"):
            try:
                p.unlink()
            except OSError:
                pass
        return cfg_path

    def config_path(self, name: str = "config.json") -> Path:
        return self.staging / name


def launch_gui(ctx: Ctx, name: str, args, env=None, restrict_path: bool = True) -> H.GuiApp:
    exe = ctx.staging / "bin" / "veyrasub.exe"
    app = H.GuiApp(exe, args, name=name, cwd=ctx.staging, env=env, restrict_path=restrict_path, log_dir=RUN / "logs")
    app.start()
    return app


def connect_gui(ctx: Ctx, app: H.GuiApp, timeout: float = 25.0):
    api, raw, err = H.connect_gui_api(ctx.staging, gui_pid=app.pid, timeout=timeout)
    return api, raw, err


def dump_state(api, tag: str):
    if api is None or not isinstance(api.last_state, dict):
        return None
    p = REPORTS / f"gui_state_{tag}.json"
    try:
        H.write_json(p, api.last_state)
    except Exception:
        return None
    REPORT.setdefault("state_dumps", []).append(str(p))
    return str(p)


def main_foreground_check(group: str, name: str, pid: int, timeout: float = 3.5):
    fg, el = H.wait_until(lambda: H.foreground_pid() == pid, timeout=timeout, interval=0.05)
    hwnd = H.foreground_window()
    detail = f"foreground pid={H.foreground_pid()} class={H.window_class(hwnd) if hwnd else ''!r} gui_pid={pid} waited={el:.2f}s"
    add(group, name, bool(fg), detail)
    return bool(fg)


# ===========================================================================
# Popover / swatch helpers (editor phases)
# ===========================================================================
def open_popover(api, drv, key: str, part: str, kind: str, timeout: float = 3.0):
    """Click a toolbar button and wait for the popover's >=1 swatch hits."""
    r = drv.click_hit(toolbar(key, part), window="editor", settle=0.12)
    if not r.get("ok"):
        return r, None
    t0 = time.time()
    last = None
    while time.time() - t0 < timeout:
        v, _err = view_now(api)
        if v is not None:
            last = v
            if find_swatch_hits(v, kind):
                return r, v
        time.sleep(0.05)
    return r, last


def close_popover_blank(api, drv, editor_hwnd: int, kind: str, timeout: float = 2.5):
    """Click blank scrim at the bottom-left corner; wait until the popover's swatches are gone."""
    _l, _t, r, b = H.client_rect(editor_hwnd)
    H.click(editor_hwnd, 4, b - 4, settle=0.15)
    t0 = time.time()
    gone = False
    while time.time() - t0 < timeout:
        v, _err = view_now(api)
        if v is not None:
            gone = not find_swatch_hits(v, kind)
            if gone:
                break
        time.sleep(0.06)
    return gone


def choose_swatch(api, drv, view, kind: str, field: str, current_value: str, prefer: int):
    """Click a palette swatch whose colour differs from current_value; wait for draft update.

    Returns dict(ok, swatches, count, chosen_id, expected, error).
    """
    swatches = find_swatch_hits(view, kind)
    colors = [hit_color(h) for h in swatches]
    cur = str(current_value or "").upper()
    distinct = [i for i, c in enumerate(colors) if c and c != cur]
    if distinct:
        idx = distinct[min(prefer, len(distinct) - 1)]
    else:
        idx = min(prefer, len(swatches) - 1)
    sw = swatches[idx]
    expected = colors[idx]
    sid = sw.get("id")
    r = drv.click_hit({"id": sid, "window": "editor"}, window="editor", settle=0.10)

    def pred(d):
        val = region_of(d, "").get(field) if False else None
        return False  # replaced below

    # wait for the draft field to take the expected colour (or just change when colour unknown)
    def field_changed(d):
        for k in REGIONS:
            pass
        return False

    return {"ok": r.get("ok", False), "swatches": swatches, "count": len(swatches), "colors": colors,
            "chosen_id": sid, "expected": expected, "index": idx, "error": r.get("error", ""), "dispatched": r}


def wait_region_field(api, key: str, field: str, expected, timeout: float = 2.5):
    def pred(d):
        v = region_of(d, key).get(field)
        if expected is None:
            return v is not None
        if isinstance(expected, str):
            return str(v).upper() == expected.upper()
        return v == expected
    return wait_draft(api, pred, timeout=timeout)


def step_check(api, drv, target, page: str, key: str, field: str, delta: float, tol: float = 0.011,
               group: str = "styles", label: str = "", timeout: float = 2.5):
    """Read draft[field], click target, wait until field == old + delta (within tol)."""
    v, err = view_now(api)
    if v is None or not isinstance(v.get("draft"), dict):
        return None, None, None, False
    before = region_of(v["draft"], key).get(field) if key else (v["draft"].get(field))
    r = drv.click_hit(target, window="editor", settle=0.06)
    if not r.get("ok"):
        return before, None, r, False
    expect = float(before) + delta

    def pred(d):
        val = region_of(d, key).get(field) if key else d.get(field)
        return close(val, expect, tol)

    d, el, werr = wait_draft(api, pred, timeout=timeout)
    after = None
    if d is not None:
        after = region_of(d, key).get(field) if key else d.get(field)
    else:
        v2, _ = view_now(api)
        if v2 and isinstance(v2.get("draft"), dict):
            after = region_of(v2["draft"], key).get(field) if key else v2["draft"].get(field)
    ok = bool(d is not None and close(after, expect, tol))
    return before, after, r, ok


# ===========================================================================
# Phase: default
# ===========================================================================
def phase_default(ctx: Ctx):
    g = "default"
    exe = ctx.staging / "bin" / "veyrasub.exe"
    cfg_path = ctx.prepare("config.json", H.default_config())
    REPORT["staging"] = ctx.build_info

    add(g, "veyrasub.exe PE subsystem = WINDOWS_GUI (native windowed app, not console/bat)",
        H.pe_subsystem(exe) == 2, f"subsystem={H.pe_subsystem(exe)} size={exe.stat().st_size}")
    for name, h in ctx.build_info.get("bin", {}).items():
        note(g, f"staged binary {name}", f"sha256={h.get('sha256','')[:16]} mtime={h.get('mtime')}")

    before_browsers = H.browser_pids()
    app = launch_gui(ctx, "default_noargs", [])
    app2 = None
    app3 = None
    try:
        hwnd = app.wait_main_window(15)
        add(g, "double-click equivalent: NO-ARG launch shows visible main window", bool(hwnd),
            f"hwnd={hwnd} pid={app.pid} rc={app.poll()} log={app.log_tail(600)!r}")
        if not hwnd:
            return
        info = H.window_info(hwnd)
        add(g, "main window class is VeyraSubAppClass (owned by GUI pid)", info["class"] == H.MAIN_CLASS and info["pid"] == app.pid,
            f"class={info['class']} pid={info['pid']}")
        add(g, "no console window is created for the GUI process", H.pe_subsystem(exe) == 2, "PE subsystem 2")

        api, raw, err = connect_gui(ctx, app, timeout=25)
        add(g, "VEYRASUB_GUI_TEST=1 exposes runtime/gui-test-port.txt + GET /api/gui-state",
            api is not None, err or (api.base if api else ""))
        if api is None:
            note(g, "GUI log tail", app.log_tail(1500))
            return
        drv = H.GuiDriver(api, app.pid, app)
        sv, el, werr = wait_view_pred(api, lambda v: v["status"] == "idle" and v["main_rect"] and v.get("backend_url") in (None, ""),
                                      timeout=8, desc="idle initial state")
        if sv is None:
            add(g, "initial gui-state has Idle + main rect", False, f"err={werr} raw={jd(api.last_state, 600)}")
            sv = view_last(api) or {"hits": []}
        else:
            add(g, "initial gui-state: status Idle, editor null, backend null, last_error empty",
                sv["status"] == "idle" and sv["editor_rect"] is None and not sv["backend_url"] and sv["backend_pid"] in (None, 0, "")
                and not sv["last_error"], f"status={sv['status_raw']!r} editor={sv['editor_rect']} backend={sv['backend_url']}/{sv['backend_pid']} err={sv['last_error']!r}")
        res_l, res_t = sv.get("resources_loaded"), sv.get("resources_total")
        add(g, "fresh Idle gui-state reports manifest resource count 4/4 (staging has data/GameSub/.distribution)",
            res_l == 4 and res_t == 4, f"resources_loaded/total={res_l}/{res_t} data={ctx.build_info.get('data')}")
        dump_state(api, "default_initial")

        # --- geometry cross checks ------------------------------------------
        add(g, "gui-state main_window_rect matches Win32 GetWindowRect of main window",
            bool(sv.get("main_rect")) and sv["main_rect"] == info["rect"], f"state={sv.get('main_rect')} win32={info['rect']}")
        add(g, "gui-state main client size matches Win32 GetClientRect",
            bool(sv.get("main_client")) and (sv["main_client"]["w"], sv["main_client"]["h"]) == (info["client_w"], info["client_h"]),
            f"state={sv.get('main_client')} win32=({info['client_w']},{info['client_h']})")
        sys_dpi = H.system_dpi()
        dpi_scale = sys_dpi / 96.0
        add(g, "gui-state dpi_scale == GetDpiForSystem()/96", close(sv.get("dpi_scale"), dpi_scale, 0.011),
            f"state={sv.get('dpi_scale')} expected={dpi_scale} dpi={sys_dpi}")
        scale = dpi_scale or 1.0
        lw, lh = info["client_w"] / scale, info["client_h"] / scale
        add(g, "main window logical client size is about 1040x690 (1000..1090 x 650..740)",
            1000 <= lw <= 1090 and 650 <= lh <= 740, f"logical={lw:.1f}x{lh:.1f} physical={info['client_w']}x{info['client_h']} scale={scale:.2f}")
        note(g, "main window placement", f"rect={info['rect']} style=0x{info['style']:X} exstyle=0x{info['exstyle']:X}")
        add(g, "main window is visible and not minimized", info["visible"] and not info["iconic"], info)

        # --- no backend / no browser on plain launch -------------------------
        time.sleep(1.0)
        rel = app.related_descendants()
        add(g, "no backend/core/worker child process before clicking 启动字幕", not rel, [f"{p['name']}#{p['pid']}" for p in rel])
        add(g, "runtime/instance.json is NOT written before start", not (ctx.staging / "runtime" / "instance.json").exists())
        sv2, _ = view_now(api)
        if sv2:
            add(g, "gui-state still Idle / no backend after 1s idle", sv2["status"] == "idle" and not sv2["backend_url"]
                and sv2["backend_pid"] in (None, 0, "") and sv2["editor_rect"] is None,
                f"status={sv2['status_raw']} backend={sv2['backend_url']}/{sv2['backend_pid']} editor={sv2['editor_rect']}")
        new_browsers = H.browser_pids() - before_browsers
        add(g, "no browser process was spawned by GUI launch", not new_browsers, sorted(new_browsers))
        wins = H.enum_windows(pid=app.pid, visible_only=True)
        add(g, "only the main window is visible on launch (no editor, no browser/WebView window)",
            bool(wins) and all(w["class"] == H.MAIN_CLASS for w in wins), [(w["class"], w["title"]) for w in wins])
        add(g, "no console host (cmd.exe / conhost.exe) child of GUI", not any(p["name"].lower() in ("cmd.exe", "conhost.exe", "powershell.exe", "pwsh.exe") for p in app.descendants()),
            [p["name"] for p in app.descendants()])

        # --- main screenshot --------------------------------------------------
        cap = shot_window(hwnd, "01_main_default.png", g)
        st = cap.get("stats", {})
        add(g, "main window screenshot captured (PrintWindow, fallback BitBlt)",
            (NO_SHOTS or (cap.get("file") and Path(cap["file"]).is_file() and Path(cap["file"]).stat().st_size > 8000)), f"method={cap.get('method')} file={cap.get('file')} size={Path(cap['file']).stat().st_size if cap.get('file') and Path(cap['file']).exists() else 0}")
        add(g, "main window screenshot is non-blank with brand surface (dark base, amber accents, bright text)",
            st.get("blank") is False and st.get("dark_fraction", 0) > 0.30 and st.get("amber_fraction", 0) > 0.0005
            and st.get("bright_fraction", 0) > 0.0005 and st.get("quantized_colors", 0) >= 24, st)

        # --- hits sanity ------------------------------------------------------
        hits = sv.get("hits", [])
        bad_hits = [(h.get("id"), H.hit_problem(h)) for h in hits if H.hit_problem(h)]
        add(g, "all main-window hits have numeric client rects inside the client area",
            bool(hits) and not bad_hits, f"hits={len(hits)} bad={bad_hits[:6]}")
        cw, ch = info["client_w"], info["client_h"]
        outside = []
        for h in hits:
            if str(h.get("window", "")).lower() != "main":
                continue
            if not (h["x"] >= -2 and h["y"] >= -2 and h["x"] + h["w"] <= cw + 2 and h["y"] + h["h"] <= ch + 2):
                outside.append(h.get("id"))
        add(g, "main hits lie inside the main client area", not outside, outside[:12])
        for label, target in (("启动字幕 (start/stop)", MAIN_START), ("设置", MAIN_SETTINGS), ("退出", MAIN_EXIT), ("设备选择器", MAIN_DEVICE)):
            cs = H.hit_candidates(hits, target, window="main")
            add(g, f"hits cover {label} button", bool(cs), f"ids={[h.get('id') for h in hits][:30]}")
        devices = sv.get("devices") or []
        add(g, "devices list is non-empty and starts with the system-default entry (id '')",
            bool(devices) and isinstance(devices[0], dict) and devices[0].get("id") in ("", None) and "is_default" in devices[0] or
            (bool(devices) and isinstance(devices[0], dict) and devices[0].get("id") in ("", None)),
            devices[:4])
        add(g, "gui-state exposes selected device", "selected_device" in (sv.get("raw") or {}) or sv.get("selected_device") is not None,
            sv.get("selected_device"))

        # --- device dropdown (optional extra coverage) -------------------------
        r = drv.click_hit(MAIN_DEVICE, window="main", settle=0.14)
        opts = []
        vdev = None
        if r.get("ok"):
            rawd, eld, _e = api.wait_state(lambda raw: bool(find_device_options(H.state_view(raw))), timeout=2.5)
            if rawd is not None:
                vdev = H.state_view(rawd)
                opts = find_device_options(vdev)
        add(g, "clicking the device selector lists device option hits (system default + enumerated)",
            bool(opts), f"options={[o.get('id') for o in opts]} devices={[d.get('name') if isinstance(d, dict) else d for d in devices][:5]}")
        if opts:
            pick = 1 if len(opts) > 1 else 0
            is_default = pick == 0
            opt = opts[pick]
            expected_id = opt.get("device_id", opt.get("id_value", opt.get("value")))
            expected_name = opt.get("label") or opt.get("name") or opt.get("device_name")
            dev_list = [d for d in devices if isinstance(d, dict)]
            has_default_entry = bool(dev_list) and str(dev_list[0].get("id", "")) == ""
            idx_map = pick if has_default_entry else pick - 1
            entry = dev_list[idx_map] if 0 <= idx_map < len(dev_list) else {}
            if expected_id is None:
                expected_id = "" if is_default else entry.get("id")
            if not expected_name:
                expected_name = H.DEFAULT_DEVICE_LABEL if is_default else entry.get("name")
            ropt = drv.click_hit({"id": opt.get("id"), "window": "main"}, window="main", settle=0.15)
            raw_after, _el, _er = api.wait_state(lambda raw: not find_device_options(H.state_view(raw)), timeout=2.5)
            add(g, "clicking a device option closes the dropdown", bool(ropt.get("ok")) and raw_after is not None,
                f"option={opts[pick].get('id')} closed={raw_after is not None}")
            if raw_after is not None:
                v_after = H.state_view(raw_after)
                ok_sel = device_matches(v_after, expected_id, expected_name, is_default)
                add(g, "selected device in gui-state follows the clicked option (display name or id)", ok_sel,
                    f"selected_device={v_after.get('selected_device')!r} selected_device_name={v_after.get('selected_device_name')!r} "
                    f"expected id={expected_id!r} name={expected_name!r} is_default={is_default} devices={len(devices)}")
                ui_state, elu, erru = wait_config(ctx.staging / "ui-state.json",
                                                  lambda u: ui_state_matches(u, expected_id, expected_name, is_default), timeout=2.5)
                add(g, "choosing a device writes ui-state.json identifying the chosen device",
                    ui_state is not None, f"waited={elu:.2f}s err={erru} file={ctx.staging / 'ui-state.json'} content={jd(H.read_json(ctx.staging / 'ui-state.json'), 300)}")
        else:
            note(g, "device dropdown could not be exercised (no option hits); selector target aliases may need adapting")

        # --- click 设置 -> editor, still no backend / browser ------------------
        r = drv.click_hit(MAIN_SETTINGS, window="main", settle=0.12)
        add(g, "PostMessage click on 设置 hit is dispatched", bool(r.get("ok")), {k: r.get(k) for k in ("id", "x", "y", "error")})
        ed = app.wait_editor_window(7)
        add(g, "clicking 设置 opens visible editor window of class VeyraSubEditorClass", bool(ed),
            f"hwnd={ed} pid={app.pid} visible_windows={[(w['class'], w['title']) for w in H.enum_windows(pid=app.pid, visible_only=True)]}")
        if not ed:
            return
        sv_ed, eled, erred = wait_view_pred(api, lambda v: v["editor_rect"] is not None, timeout=4)
        add(g, "gui-state editor_rect becomes non-null while editor is open", sv_ed is not None,
            f"err={erred} editor_rect={(sv_ed or view_last(api) or {}).get('editor_rect')}")
        einfo = H.window_info(ed)
        if sv_ed is not None and sv_ed.get("editor_rect"):
            same = all(abs(a - b) <= 2 for a, b in zip(sv_ed["editor_rect"], einfo["rect"]))
            add(g, "gui-state editor_rect matches Win32 editor window rect", same, f"state={sv_ed['editor_rect']} win32={einfo['rect']}")
        work = H.work_area_physical()
        fits = (abs(einfo["rect"][0] - work[0]) <= 16 and abs(einfo["rect"][1] - work[1]) <= 16
                and abs(einfo["rect"][2] - work[2]) <= 16 and abs(einfo["rect"][3] - work[3]) <= 16)
        add(g, "editor covers the primary work area (fullscreen transparent panel)", fits, f"editor={einfo['rect']} work_area={work}")
        ex = einfo["exstyle"]
        add(g, "editor window has WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW", (ex & H.WS_EX_LAYERED) and (ex & H.WS_EX_TOPMOST) and (ex & H.WS_EX_TOOLWINDOW),
            f"exstyle=0x{ex:X}")
        add(g, "editor window has no title bar/caption (WS_CAPTION clear)", (einfo["style"] & 0x00C00000) == 0, f"style=0x{einfo['style']:X}")
        add(g, "editor window reports visible", einfo["visible"], einfo)
        add(g, "main window still exists behind editor", H.is_window(hwnd) and H.window_info(hwnd)["visible"],
            f"rect={H.window_info(hwnd)['rect']}")
        if sv_ed is not None and isinstance(sv_ed.get("draft"), dict):
            note(g, "editor draft exposed in gui-state.draft", f"mode={sv_ed['draft'].get('mode')} regions={list((sv_ed['draft'].get('regions') or {}).keys())}")
        else:
            note(g, "gui-state.draft not exposed while editor is open (style/geometry draft checks will report missing)", "")

        # still no backend / browser after opening settings
        time.sleep(0.9)
        rel = app.related_descendants()
        add(g, "settings click does NOT start backend (no core/worker child process)", not rel, [f"{p['name']}#{p['pid']}" for p in rel])
        add(g, "settings click does NOT write runtime/instance.json", not (ctx.staging / "runtime" / "instance.json").exists())
        sv_ed2, _ = view_now(api)
        if sv_ed2:
            add(g, "gui-state after opening 设置: still Idle, backend null, no last_error",
                sv_ed2["status"] == "idle" and not sv_ed2["backend_url"] and sv_ed2["backend_pid"] in (None, 0, "") and not sv_ed2["last_error"],
                f"status={sv_ed2['status_raw']} backend={sv_ed2['backend_url']}/{sv_ed2['backend_pid']} err={sv_ed2['last_error']!r}")
            add(g, "gui-state exposes editor-window hits (save/cancel/restore + toolbars) while editor open",
                bool(editor_hits(sv_ed2)) and all(H.hit_candidates(sv_ed2["hits"], t, window="editor") for t in (ED_SAVE, ED_CANCEL, ED_RESTORE)),
                f"editor_hits={len(editor_hits(sv_ed2))} sample={[h.get('id') for h in editor_hits(sv_ed2)][:24]}")
        add(g, "no new browser process after opening settings", not (H.browser_pids() - before_browsers), sorted(H.browser_pids() - before_browsers))
        other_wins = [w for w in H.enum_windows(pid=app.pid, visible_only=True) if w["class"] not in (H.MAIN_CLASS, H.EDITOR_CLASS)]
        add(g, "no browser/WebView/settings-page window appears when clicking 设置", not other_wins, [(w["class"], w["title"]) for w in other_wins])
        add(g, "no browser process is a descendant of GUI", not any(p["name"].lower() in H.BROWSER_PROCESS_NAMES for p in app.descendants()),
            [p["name"] for p in app.descendants()])
        dump_state(api, "default_editor_open")

        # editor screenshots (window surface + composited screen region)
        ev = shot_variants(ed, "02_editor")
        pw, sc = ev.get("printwindow", {}), ev.get("screen", {})
        add(g, "editor PrintWindow(PW_RENDERFULLCONTENT) capture saved and non-blank", shot_ok(pw) and (NO_SHOTS or bool(pw.get("file"))),
            {k: pw.get(k) for k in ("file", "w", "h", "error")} | {"stats": (pw.get("stats") or {}).get("blank")})
        add(g, "editor composited screen-region capture saved and non-blank (desktop visible through scrim)", shot_ok(sc) and (NO_SHOTS or bool(sc.get("file"))),
            {k: sc.get(k) for k in ("file", "w", "h", "error")} | {"stats": (sc.get("stats") or {}).get("blank")})
        note(g, "editor screenshot stats", {"printwindow": pw.get("stats"), "screen": sc.get("stats")})

        # --- Esc cancels: editor closes, main foreground, config unchanged ---
        before_bytes = cfg_path.read_bytes()
        before_stat = cfg_path.stat().st_mtime_ns
        rk = drv.press_key("esc", window="editor")
        add(g, "PostMessage WM_KEYDOWN/WM_KEYUP Esc dispatched to editor", bool(rk.get("ok")), rk)
        gone = H.wait_window_gone(ed, timeout=4.0)
        add(g, "Esc closes the editor window", gone, f"editor_hwnd_still_visible={H.is_window(ed) and bool(H.user32.IsWindowVisible(ed))}")
        sv_closed, elc, errc = wait_view_pred(api, lambda v: v["editor_rect"] is None, timeout=3.5)
        add(g, "gui-state editor_rect returns to null after Esc", sv_closed is not None, f"err={errc} waited={elc:.2f}s")
        main_foreground_check(g, "after editor closes, foreground returns to GUI main window", app.pid)
        add(g, "Esc cancel leaves config.json byte-identical (mtime unchanged)",
            cfg_path.read_bytes() == before_bytes and cfg_path.stat().st_mtime_ns == before_stat,
            f"bytes_equal={cfg_path.read_bytes() == before_bytes} mtime_equal={cfg_path.stat().st_mtime_ns == before_stat}")
        sv_closed2, _ = view_now(api)
        if sv_closed2:
            add(g, "after cancel: still Idle, no backend, status untouched", sv_closed2["status"] == "idle" and not sv_closed2["backend_url"],
                f"status={sv_closed2['status_raw']} backend={sv_closed2['backend_url']}")

        # --- 退出 exits cleanly ----------------------------------------------
        r = drv.click_hit(MAIN_EXIT, window="main", settle=0.12)
        add(g, "PostMessage click on 退出 hit is dispatched", bool(r.get("ok")), {k: r.get(k) for k in ("id", "x", "y", "error")})
        rc = app.wait(8.0)
        add(g, "退出 button closes the GUI process (exit code 0)", rc == 0, f"rc={rc} alive={app.alive()} log={app.log_tail(400)!r}")
        rel = app.related_descendants()
        add(g, "no related child processes remain after GUI exit", not rel, [f"{p['name']}#{p['pid']}" for p in rel])
        add(g, "runtime/instance.json absent after GUI exit", not (ctx.staging / "runtime" / "instance.json").exists())

        # --- mutex release / single instance ---------------------------------
        app2 = launch_gui(ctx, "default_relaunch", [])
        hwnd2 = app2.wait_main_window(12)
        add(g, "relaunch after clean exit shows main window again (single-instance mutex released)", bool(hwnd2), f"hwnd={hwnd2} pid={app2.pid} rc={app2.poll()}")
        if not hwnd2:
            note(g, "relaunch log", app2.log_tail(800))
            return
        api2, _raw2, err2 = connect_gui(ctx, app2, timeout=20)
        if api2 is None:
            add(g, "relaunched GUI test API reachable", False, err2)
            return
        drv2 = H.GuiDriver(api2, app2.pid, app2)
        app3 = launch_gui(ctx, "default_second_instance", ["--verbose"])
        rc3 = app3.wait(8.0)
        add(g, "second instance with same exe exits by itself (single-instance mutex)", rc3 is not None, f"rc={rc3}")
        add(g, "first instance keeps running when a second instance starts", app2.alive(), f"alive={app2.alive()} rc={app2.poll()}")
        fg, elfg = H.wait_until(lambda: H.foreground_pid() == app2.pid and H.window_class(H.foreground_window()) == H.MAIN_CLASS, timeout=3.0, interval=0.05)
        add(g, "second instance brings the existing main window to the foreground", bool(fg),
            f"foreground pid={H.foreground_pid()} class={H.window_class(H.foreground_window()) if H.foreground_window() else ''!r} waited={elfg:.2f}s")
        r2 = drv2.click_hit(MAIN_EXIT, window="main", settle=0.12)
        rc2 = app2.wait(8.0)
        add(g, "relaunched instance exits via 退出 with code 0", bool(r2.get("ok")) and rc2 == 0, f"rc={rc2} click={r2.get('ok')}")
        rel2 = app2.related_descendants()
        add(g, "no related child processes remain after relaunched instance exits", not rel2, [f"{p['name']}#{p['pid']}" for p in rel2])
    finally:
        for a in (app3, app2, app):
            if a is not None:
                a.dispose(timeout=2.0)


# ===========================================================================
# Phase: editor (geometry drag/resize, save/cancel, restore defaults)
# ===========================================================================
def open_settings_and_wait(ctx, app, api, drv, group: str, tag: str = ""):
    r = drv.click_hit(MAIN_SETTINGS, window="main", settle=0.12)
    if not r.get("ok"):
        add(group, "click 设置 dispatched" + (f" ({tag})" if tag else ""), False, r)
        return 0, None
    ed = app.wait_editor_window(7)
    if not ed:
        add(group, "editor window appears after clicking 设置" + (f" ({tag})" if tag else ""), False,
            f"visible={[(w['class'], w['title']) for w in H.enum_windows(pid=app.pid, visible_only=True)]}")
        return 0, None
    sv, el, err = wait_view_pred(api, lambda v: v["editor_rect"] is not None and isinstance(v.get("draft"), dict), timeout=5)
    if sv is None:
        sv = view_last(api)
        add(group, "gui-state exposes editor_rect + draft after opening editor" + (f" ({tag})" if tag else ""), False,
            f"err={err} view={jd(sv, 500) if sv else None}")
    else:
        # On the very first frame after the window appears the hit list can still be
        # partially populated; wait until the full editor hit set is published.
        sv_ready, _el2, _err2 = wait_view_pred(
            api, lambda v: v["editor_rect"] is not None and isinstance(v.get("draft"), dict)
            and len(v.get("hits") or []) >= 30, timeout=3.0)
        if sv_ready is not None:
            sv = sv_ready
    return ed, sv


def phase_editor(ctx: Ctx):
    g = "editor"
    cfg_path = ctx.prepare("config.json", H.default_config())
    before_bytes = cfg_path.read_bytes()
    before_stat = cfg_path.stat().st_mtime_ns
    scale = H.system_dpi() / 96.0
    app = launch_gui(ctx, "editor_noargs", [])
    try:
        hwnd = app.wait_main_window(15)
        add(g, "no-arg launch shows main window", bool(hwnd), f"hwnd={hwnd} pid={app.pid}")
        if not hwnd:
            return
        api, raw, err = connect_gui(ctx, app, timeout=25)
        add(g, "GUI test API reachable", api is not None, err)
        if api is None:
            return
        drv = H.GuiDriver(api, app.pid, app)
        sv, el, werr = wait_view_pred(api, lambda v: v["status"] == "idle" and v["main_rect"], timeout=8)
        ed, sv = open_settings_and_wait(ctx, app, api, drv, g)
        if not ed or not sv or not isinstance(sv.get("draft"), dict):
            return
        add(g, "editor opens with a working-copy draft in gui-state", True, f"draft mode={sv['draft'].get('mode')} keys={list(sv['draft'].keys())}")
        hits = sv["hits"]

        # hits coverage: 3 region bodies + 8 handles per region (select each region first so its handles are visible)
        missing = []
        for key in REGIONS:
            cs = H.hit_candidates(hits, region_move(key), window="editor")
            if not cs:
                missing.append(f"region.{key}.move")
            rsel = drv.click_hit(region_move(key), window="editor", settle=0.14)
            if not rsel.get("ok"):
                missing.append(f"select:{key}")
            handle_ids = []
            for h in HANDLES:
                hc = drv.wait_hit(region_resize(key, h), window="editor", timeout=1.2)
                if hc[0]:
                    handle_ids.append(hc[0].get("id"))
                else:
                    missing.append(f"region.{key}.resize.{h}")
            add(g, f"region '{key}' has all 8 resize handle hits (nw,n,ne,e,se,s,sw,w)", len(handle_ids) == 8,
                f"ids={handle_ids}" if handle_ids else f"missing={[m for m in missing if m.startswith('region.' + key)]}")
        add(g, "hits cover move bodies + 8 resize handles for each of the 3 regions", not missing, missing[:12])
        v, _ = view_now(api)
        hits = v["hits"]
        bad = [(h.get("id"), H.hit_problem(h)) for h in hits if H.hit_problem(h)]
        add(g, "all editor hits have numeric positive-size rects", not bad, bad[:6])

        # ---- drag talk region body: move ------------------------------------
        draft0 = v["draft"]
        talk0 = region_of(draft0, "talk")
        dx_phys, dy_phys = 100.0, -50.0
        ddx, ddy = dx_phys / scale, dy_phys / scale
        r = drv.drag_hit(region_move("talk"), dx_phys, dy_phys, window="editor", steps=14, duration=0.32)
        add(g, "drag on talk region body dispatched (WM_LBUTTONDOWN + WM_MOUSEMOVE(MK_LBUTTON) + WM_LBUTTONUP)",
            bool(r.get("ok")), {k: r.get(k) for k in ("id", "start", "end", "error")})
        d, el, werr = wait_draft(api, lambda d: close(region_of(d, "talk").get("x"), talk0["x"] + ddx, 2.0) and close(region_of(d, "talk").get("y"), talk0["y"] + ddy, 2.0), timeout=3.0)
        if d is None:
            v2, _ = view_now(api)
            got = region_of(v2["draft"], "talk") if v2 and v2.get("draft") else None
            add(g, "dragging talk moves x/y by cursor delta (logical px = physical / dpi_scale)", False,
                f"expected x={talk0['x'] + ddx:.1f} y={talk0['y'] + ddy:.1f} got={ {k: got.get(k) for k in ('x','y','width','height')} if got else None} err={werr}")
            d = v2["draft"] if v2 and v2.get("draft") else None
        else:
            talk1 = region_of(d, "talk")
            add(g, "dragging talk moves x/y by cursor delta (logical px = physical / dpi_scale)",
                close(talk1["x"], talk0["x"] + ddx, 2.0) and close(talk1["y"], talk0["y"] + ddy, 2.0),
                f"from ({talk0['x']},{talk0['y']}) to ({talk1['x']},{talk1['y']}) expected (+{ddx:.1f},+{ddy:.1f})")
            add(g, "dragging talk body does not change width/height", close(talk1["width"], talk0["width"], 0.011) and close(talk1["height"], talk0["height"], 0.011),
                f"w {talk0['width']}->{talk1['width']} h {talk0['height']}->{talk1['height']}")
            add(g, "other regions unaffected by talk drag", all(H.config_matches(region_of(draft0, k), region_of(d, k)) for k in ("music", "npc")), "")
        add(g, "config.json on disk is NOT written while editing (unsaved drag)", cfg_path.read_bytes() == before_bytes and cfg_path.stat().st_mtime_ns == before_stat,
            f"bytes_equal={cfg_path.read_bytes() == before_bytes} mtime_equal={cfg_path.stat().st_mtime_ns == before_stat}")
        if NO_SHOTS is False:
            full_screen("03_editor_talk_dragged.png")

        # ---- resize via handles ---------------------------------------------
        talk_now = region_of(d or draft0, "talk")
        # SE corner: +80 x, +40 y physical -> width += 80/scale, height += 40/scale (x/y unchanged)
        r = drv.drag_hit(region_resize("talk", "se"), 80.0, 40.0, window="editor", steps=12, duration=0.28)
        add(g, "drag on talk SE handle dispatched", bool(r.get("ok")), {k: r.get(k) for k in ("id", "start", "end", "error")})
        exp_w, exp_h = talk_now["width"] + 80.0 / scale, talk_now["height"] + 40.0 / scale
        d, el, werr = wait_draft(api, lambda d: close(region_of(d, "talk").get("width"), exp_w, 2.0) and close(region_of(d, "talk").get("height"), exp_h, 2.0), timeout=3.0)
        if d is None:
            v2, _ = view_now(api)
            add(g, "SE handle drag resizes talk width/height by cursor delta, x/y unchanged", False,
                f"expected w={exp_w:.1f} h={exp_h:.1f} got={region_of(v2['draft'], 'talk') if v2 and v2.get('draft') else None} err={werr}")
            d = (v2 or {}).get("draft") or d
        else:
            t = region_of(d, "talk")
            add(g, "SE handle drag resizes talk width/height by cursor delta, x/y unchanged",
                close(t["width"], exp_w, 2.0) and close(t["height"], exp_h, 2.0) and close(t["x"], talk_now["x"], 0.6) and close(t["y"], talk_now["y"], 0.6),
                f"w {talk_now['width']}->{t['width']} (exp {exp_w:.1f}) h {talk_now['height']}->{t['height']} (exp {exp_h:.1f}) x {talk_now['x']}->{t['x']} y {talk_now['y']}->{t['y']}")
        if d is None:
            return
        # E edge handle: +40 x -> width += 40/scale (height unchanged)
        t0 = region_of(d, "talk")
        r = drv.drag_hit(region_resize("talk", "e"), 40.0, 0.0, window="editor", steps=10, duration=0.24)
        d, el, werr = wait_draft(api, lambda d: close(region_of(d, "talk").get("width"), t0["width"] + 40.0 / scale, 2.0), timeout=3.0)
        if d is None:
            add(g, "E edge handle drag resizes talk width only", False, f"err={werr}")
            return
        t1 = region_of(d, "talk")
        add(g, "E edge handle drag resizes talk width by cursor delta, height unchanged",
            close(t1["width"], t0["width"] + 40.0 / scale, 2.0) and close(t1["height"], t0["height"], 0.011),
            f"w {t0['width']}->{t1['width']} (exp {t0['width'] + 40.0 / scale:.1f}) h {t0['height']}->{t1['height']}")
        # NW corner handle: -40 x, -20 y -> x -= 40/scale, y -= 20/scale, width += 40/scale, height += 20/scale
        t0 = t1
        r = drv.drag_hit(region_resize("talk", "nw"), -40.0, -20.0, window="editor", steps=10, duration=0.24)
        exp = dict(x=t0["x"] - 40.0 / scale, y=t0["y"] - 20.0 / scale, width=t0["width"] + 40.0 / scale, height=t0["height"] + 20.0 / scale)
        d, el, werr = wait_draft(api, lambda d: close(region_of(d, "talk").get("x"), exp["x"], 2.0) and close(region_of(d, "talk").get("width"), exp["width"], 2.0), timeout=3.0)
        if d is None:
            add(g, "NW corner handle drag moves top-left and grows width/height", False, f"expected={ {k: round(v,1) for k,v in exp.items()} } err={werr}")
            return
        t2 = region_of(d, "talk")
        add(g, "NW corner handle drag moves top-left and grows width/height accordingly",
            close(t2["x"], exp["x"], 2.0) and close(t2["y"], exp["y"], 2.0) and close(t2["width"], exp["width"], 2.0) and close(t2["height"], exp["height"], 2.0),
            f"got x={t2['x']:.1f} y={t2['y']:.1f} w={t2['width']:.1f} h={t2['height']:.1f} expected x={exp['x']:.1f} y={exp['y']:.1f} w={exp['width']:.1f} h={exp['height']:.1f}")
        add(g, "still no config.json write before saving", cfg_path.read_bytes() == before_bytes and cfg_path.stat().st_mtime_ns == before_stat, "")
        sv_pre, _ = view_now(api)
        draft_pre_save = copy.deepcopy(sv_pre["draft"])
        note(g, "draft geometry before save", {k: {f: region_of(draft_pre_save, k).get(f) for f in ("x", "y", "width", "height")} for k in REGIONS})

        # ---- save & close ----------------------------------------------------
        r = drv.click_hit(ED_SAVE, window="editor", settle=0.12)
        add(g, "PostMessage click on 保存并关闭 dispatched", bool(r.get("ok")), {k: r.get(k) for k in ("id", "x", "y", "error")})
        gone = H.wait_window_gone(ed, timeout=5.0)
        add(g, "saving closes the editor window", gone, f"editor_visible={H.is_window(ed) and bool(H.user32.IsWindowVisible(ed))}")
        saved, els, errs = wait_config(cfg_path, lambda c: H.config_matches(draft_pre_save, c), timeout=3.5)
        add(g, "保存并关闭 writes config.json matching the edited working copy (x/y/width/height)",
            saved is not None, f"waited={els:.2f}s err={errs or ''}")
        if saved is not None:
            talk_saved = region_of(saved, "talk")
            add(g, "saved talk geometry equals expected after drag+3 handle resizes (not defaults)",
                close(talk_saved["x"], draft_pre_save["regions"]["talk"]["x"], 0.011) and close(talk_saved["y"], draft_pre_save["regions"]["talk"]["y"], 0.011)
                and close(talk_saved["width"], draft_pre_save["regions"]["talk"]["width"], 0.011) and close(talk_saved["height"], draft_pre_save["regions"]["talk"]["height"], 0.011)
                and not close(talk_saved["x"], 48.0, 0.5), {k: talk_saved.get(k) for k in ("x", "y", "width", "height")})
            add(g, "saved music/npc regions stay at defaults (only talk moved/resized)",
                all(H.config_matches(H.default_region(k), region_of(saved, k)) for k in ("music", "npc")),
                {k: region_of(saved, k) for k in ("music", "npc")})
            add(g, "saved config includes the 8 new per-region style fields with defaults for untouched style",
                all(all(k in region_of(saved, rk) for k in H._REGION_STYLE) for rk in REGIONS), list(talk_saved.keys()))
            add(g, "config.json mtime advanced after save", cfg_path.stat().st_mtime_ns != before_stat, f"changed={cfg_path.stat().st_mtime_ns != before_stat}")
        sv_after, ela, erra = wait_view_pred(api, lambda v: v["editor_rect"] is None, timeout=3.5)
        add(g, "gui-state editor_rect null after save", sv_after is not None, f"err={erra}")
        main_foreground_check(g, "after save, main window returns to foreground", app.pid)
        if sv_after is not None:
            add(g, "after save: status Idle, backend still not started", sv_after["status"] == "idle" and not sv_after["backend_url"], f"status={sv_after['status_raw']}")
            add(g, "gui-state config reflects saved geometry", H.config_matches(draft_pre_save, sv_after.get("config") or {}),
                {k: region_of(sv_after.get("config") or {}, "talk").get(k) for k in ("x", "y", "width", "height")})
        saved_geom_talk = copy.deepcopy(region_of(saved or draft_pre_save, "talk"))
        saved_cfg = saved or copy.deepcopy(draft_pre_save)

        # ---- reopen shows saved draft; 恢复默认 only resets draft; cancel discards ----
        ed, sv = open_settings_and_wait(ctx, app, api, drv, g, tag="reopen")
        if not ed or not sv or not isinstance(sv.get("draft"), dict):
            return
        d = sv["draft"]
        add(g, "reopening editor loads the saved config as working copy (talk geometry persisted)",
            close(region_of(d, "talk").get("x"), saved_geom_talk["x"], 0.011) and close(region_of(d, "talk").get("width"), saved_geom_talk["width"], 0.011),
            {k: region_of(d, "talk").get(k) for k in ("x", "y", "width", "height")})
        bytes_before_restore = cfg_path.read_bytes()
        r = drv.click_hit(ED_RESTORE, window="editor", settle=0.15)
        add(g, "PostMessage click on 恢复默认 dispatched", bool(r.get("ok")), {k: r.get(k) for k in ("id", "x", "y", "error")})
        d, el, werr = wait_draft(api, lambda d: all(H.config_matches(H.default_region(k), region_of(d, k)) for k in REGIONS), timeout=3.0)
        add(g, "恢复默认 resets all 3 regions back to defaults in the working copy (draft)",
            d is not None, f"err={werr} talk={region_of(d or {}, 'talk') if d else None}")
        add(g, "恢复默认 does not write config.json (still saved geometry on disk, requires save)",
            cfg_path.read_bytes() == bytes_before_restore and not H.config_matches(H.default_region("talk"), region_of(H.read_json(cfg_path) or {}, "talk")),
            f"disk_talk={ {k: region_of(H.read_json(cfg_path) or {}, 'talk').get(k) for k in ('x','width')} }")
        # cancel via button -> disk unchanged (still saved geometry, not defaults)
        r = drv.click_hit(ED_CANCEL, window="editor", settle=0.12)
        add(g, "PostMessage click on 取消 dispatched", bool(r.get("ok")), {k: r.get(k) for k in ("id", "x", "y", "error")})
        add(g, "取消 closes the editor window", H.wait_window_gone(ed, timeout=4.0), "")
        add(g, "取消 discards restore-defaults edit: config.json unchanged (saved geometry kept)",
            cfg_path.read_bytes() == bytes_before_restore, f"bytes_equal={cfg_path.read_bytes() == bytes_before_restore}")
        main_foreground_check(g, "after cancel, main window returns to foreground", app.pid)

        # edited-but-cancelled drag: reopen, drag music, cancel button; disk & draft on reopen unchanged
        ed, sv = open_settings_and_wait(ctx, app, api, drv, g, tag="cancel-drag")
        if not ed or not sv or not isinstance(sv.get("draft"), dict):
            return
        music0 = region_of(sv["draft"], "music")
        r = drv.drag_hit(region_move("music"), 50.0, 25.0, window="editor", steps=10, duration=0.24)
        d, el, werr = wait_draft(api, lambda d: close(region_of(d, "music").get("x"), music0["x"] + 50.0 / scale, 2.0), timeout=2.5)
        add(g, "dragging music changes draft.music.x (before cancel)", d is not None, f"from {music0['x']} expected {music0['x'] + 50.0 / scale:.1f} err={werr}")
        bytes_before_cancel = cfg_path.read_bytes()
        r = drv.click_hit(ED_CANCEL, window="editor", settle=0.12)
        add(g, "取消 closes editor after unsaved drag", H.wait_window_gone(ed, timeout=4.0), "")
        add(g, "取消 discards drag: config.json byte-identical to before", cfg_path.read_bytes() == bytes_before_cancel, "")
        main_foreground_check(g, "after cancel, main window returns to foreground", app.pid)

        # Reset to the default layout through the editor so the npc drag below starts
        # from a layout where the npc card centre is not covered by the moved talk toolbar.
        ed, sv = open_settings_and_wait(ctx, app, api, drv, g, tag="reset-defaults")
        if not ed or not sv or not isinstance(sv.get("draft"), dict):
            return
        r = drv.click_hit(ED_RESTORE, window="editor", settle=0.15)
        add(g, "reopen after cancel: 恢复默认 dispatched again", bool(r.get("ok")), r)
        d, el, werr = wait_draft(api, lambda d: all(H.config_matches(H.default_region(k), region_of(d, k)) for k in REGIONS), timeout=3.0)
        add(g, "恢复默认 resets the working copy to defaults for the npc stage", d is not None, f"err={werr}")
        r = drv.click_hit(ED_SAVE, window="editor", settle=0.15)
        ed_gone = H.wait_window_gone(ed, timeout=4.0)
        add(g, "saving restored defaults closes the editor", bool(r.get("ok")) and ed_gone, f"click={r.get('ok')} gone={ed_gone}")
        saved_defaults, elsd, errsd = wait_config(cfg_path, lambda c: H.config_matches(H.default_config(), c), timeout=3.5)
        add(g, "saved defaults restore config.json to default geometry (npc centre unobstructed)",
            saved_defaults is not None, f"err={errsd}")
        main_foreground_check(g, "after defaults save, main window returns to foreground", app.pid)

        # Esc path after editing: reopen, drag npc, send Esc, disk unchanged & draft reverts
        ed, sv = open_settings_and_wait(ctx, app, api, drv, g, tag="esc-drag")
        if not ed or not sv or not isinstance(sv.get("draft"), dict):
            return
        npc0 = region_of(sv["draft"], "npc")
        v_now, _ = view_now(api)
        npc_hit = (H.hit_candidates((v_now or {}).get("hits", []), region_move("npc"), window="editor") or [None])[0]
        npc_pt = free_point_in_hit(v_now, npc_hit) if npc_hit else None
        bytes_before_esc = cfg_path.read_bytes()
        drv.drag_hit(region_move("npc"), 35.0, 20.0, window="editor", steps=8, duration=0.2, at=npc_pt)
        d, el, werr = wait_draft(api, lambda d: close(region_of(d, "npc").get("x"), npc0["x"] + 35.0 / scale, 2.0), timeout=2.5)
        add(g, "dragging npc changes draft.npc.x", d is not None, f"err={werr} at={npc_pt}")
        rk = drv.press_key("esc", window="editor")
        add(g, "Esc dispatched to editor for cancel path", bool(rk.get("ok")), rk)
        add(g, "Esc closes editor after drag", H.wait_window_gone(ed, timeout=4.0), "")
        add(g, "Esc cancel leaves config.json byte-identical", cfg_path.read_bytes() == bytes_before_esc, "")
        main_foreground_check(g, "after Esc cancel, main window returns to foreground", app.pid)

        # clean exit via 退出
        r = drv.click_hit(MAIN_EXIT, window="main", settle=0.1)
        rc = app.wait(8.0)
        add(g, "退出 exits GUI cleanly (rc 0) after editing phase", rc == 0, f"rc={rc}")
        rel = app.related_descendants()
        add(g, "no backend/worker spawned during editing phases", not rel, [f"{p['name']}#{p['pid']}" for p in rel])
    finally:
        app.dispose(timeout=2.0)


# ===========================================================================
# Phase: styles (per-region toolbar styling + bottom global bar)
# ===========================================================================
def phase_styles(ctx: Ctx):
    g = "styles"
    # default config.json (app_dir default) is reset and must stay untouched; the
    # explicit --config file passed to the GUI is a SEPARATE path that gets saved.
    styles_cfg = H.default_config()
    default_cfg_path = ctx.prepare("config.json", H.default_config())
    styles_cfg_path = ctx.staging / "config_styles.json"
    H.write_json(styles_cfg_path, styles_cfg)
    default_bytes = default_cfg_path.read_bytes()
    default_stat = default_cfg_path.stat().st_mtime_ns
    scale = H.system_dpi() / 96.0
    args = ["--gui", "--app-dir", str(ctx.staging), "--config", str(ctx.staging / "config_styles.json"), "--verbose"]
    REPORT["styles_argv"] = args
    app = launch_gui(ctx, "styles_explicit", args)
    try:
        hwnd = app.wait_main_window(15)
        add(g, "explicit `--gui --app-dir --config <temp>` launch shows main window", bool(hwnd), f"hwnd={hwnd} pid={app.pid}")
        if not hwnd:
            return
        api, raw, err = connect_gui(ctx, app, timeout=25)
        add(g, "GUI test API reachable (explicit args)", api is not None, err)
        if api is None:
            return
        drv = H.GuiDriver(api, app.pid, app)
        sv, el, werr = wait_view_pred(api, lambda v: v["status"] == "idle" and v["main_rect"], timeout=8)
        if sv is not None:
            add(g, "initial gui-state config equals fixture loaded from --config", H.config_matches(styles_cfg, sv.get("config") or {}),
                f"mode={ (sv.get('config') or {}).get('mode') } regions={(sv.get('config') or {}).get('regions', {}).keys()}")
        ed, sv = open_settings_and_wait(ctx, app, api, drv, g, tag="styles")
        if not ed or not sv or not isinstance(sv.get("draft"), dict):
            return
        dump_state(api, "styles_editor_initial")

        # screenshot before styling (full screen, for live-preview diff later)
        fw0, fh0, fb0, file0 = full_screen("04_editor_before_styles.png")
        initial_draft = copy.deepcopy(sv["draft"])
        note(g, "initial draft styles", {k: {f: region_of(initial_draft, k).get(f) for f in ("background_color", "background_opacity", "color", "font_size", "shadow_enabled", "shadow_color", "shadow_opacity", "shadow_blur", "shadow_offset_x", "shadow_offset_y")} for k in REGIONS})

        final_draft = None
        all_ok = True
        for ri, key in enumerate(REGIONS):
            add(g, f"[{key}] select region (click body)", bool(drv.click_hit(region_move(key), window="editor", settle=0.14).get("ok")), "")
            cur = region_of(initial_draft, key)

            # ---- background palette popover ----
            r, vpop = open_popover(api, drv, key, "bg", "bg")
            add(g, f"[{key}] click 背景 toolbar button opens bg popover with preset swatches",
                bool(r.get("ok")) and vpop is not None and bool(find_swatch_hits(vpop, "bg")),
                f"click={ {k: r.get(k) for k in ('id','error')} } swatches={[h.get('id') for h in find_swatch_hits(vpop or {}, 'bg')][:14]}")
            if vpop is None or not find_swatch_hits(vpop, "bg"):
                all_ok = False
                continue
            sw = find_swatch_hits(vpop, "bg")
            colors = [hit_color(h) for h in sw]
            add(g, f"[{key}] bg popover has >=12 preset swatches with #RRGGBB colours", len(sw) >= 12 and all(c is not None for c in colors),
                f"count={len(sw)} colors={colors}")
            distinct = [i for i, c in enumerate(colors) if c and c != str(cur.get("background_color", "")).upper()]
            pick = distinct[min(ri * 2 + 1, len(distinct) - 1)] if distinct else min(2, len(sw) - 1)
            exp_bg = colors[pick]
            sid = sw[pick].get("id")
            r = drv.click_hit({"id": sid, "window": "editor"}, window="editor", settle=0.08)
            d, el, werr = wait_draft(api, lambda d: (str(region_of(d, key).get("background_color", "")).upper() == exp_bg) if exp_bg else
                                     (str(region_of(d, key).get("background_color", "")).upper() != str(cur.get("background_color", "")).upper()), timeout=2.5)
            got_bg = region_of(d or {}, key).get("background_color")
            add(g, f"[{key}] clicking 背景 swatch {pick} applies background_color immediately in draft",
                d is not None, f"swatch_id={sid} expected={exp_bg} got={got_bg} err={werr}")
            if d is None:
                all_ok = False
            # popover may stay open; re-open if selecting closed it
            vchk, _ = view_now(api)
            if not find_swatch_hits(vchk or {}, "bg"):
                r2, vchk = open_popover(api, drv, key, "bg", "bg")
            vchk = vchk or vpop
            # find opacity stepper inside bg popover
            minus_t = pop_action(BG_POP, "opacity.minus")
            plus_t = pop_action(BG_POP, "opacity.plus")
            has_minus = bool(H.hit_candidates(vchk["hits"], minus_t, window="editor"))
            has_plus = bool(H.hit_candidates(vchk["hits"], plus_t, window="editor"))
            add(g, f"[{key}] bg popover exposes opacity − / + steppers", has_minus and has_plus,
                f"minus={has_minus} plus={has_plus} popover_hits={[h.get('id') for h in editor_hits(vchk) if any(w in _idl(h) for w in ('bgpop','bg_pop','opacity'))][:16]}")
            if has_plus:
                # +1 step
                b0 = region_of((view_now(api)[0] or {}).get("draft") or {}, key).get("background_opacity")
                rp = drv.click_hit(plus_t, window="editor", settle=0.08)
                d, el, werr = wait_draft(api, lambda d: close(region_of(d, key).get("background_opacity"), float(b0) + 0.05, 0.011) or close(region_of(d, key).get("background_opacity"), float(b0) + 0.10, 0.011), timeout=2.2)
                after = region_of(d or {}, key).get("background_opacity")
                step = (float(after) - float(b0)) if (after is not None and b0 is not None) else None
                add(g, f"[{key}] bg opacity + increases the draft value by 0.05 or 0.10 (clamped <=1.0)",
                    d is not None and step is not None and (close(step, 0.05, 0.011) or close(step, 0.10, 0.011)) and float(after) <= 1.0 + 1e-4,
                    f"before={b0} after={after} step={step} err={werr}")
                if d is None:
                    all_ok = False
                else:
                    # drive to clamp 1.0, then minus once
                    for _ in range(8):
                        b0 = after
                        drv.click_hit(plus_t, window="editor", settle=0.05)
                        d, el, werr = wait_draft(api, lambda d: not close(region_of(d, key).get("background_opacity"), float(b0), 0.0001), timeout=1.0)
                        vv, _ = view_now(api)
                        after = region_of((vv or {}).get("draft") or {}, key).get("background_opacity")
                        if d is None or after is None or close(after, 1.0, 0.011) or close(after, b0, 0.0001):
                            break
                    add(g, f"[{key}] bg opacity + clamps at 1.0", close(after, 1.0, 0.011), f"value={after}")
                    if has_minus:
                        rp = drv.click_hit(minus_t, window="editor", settle=0.08)
                        d, el, werr = wait_draft(api, lambda d: float(region_of(d, key).get("background_opacity", 9)) < float(after) - 0.01, timeout=2.0)
                        after2 = region_of(d or {}, key).get("background_opacity")
                        add(g, f"[{key}] bg opacity − decreases the draft value (step 0.05 or 0.10)", d is not None and after2 is not None and (close(float(after) - float(after2), 0.05, 0.011) or close(float(after) - float(after2), 0.10, 0.011)),
                            f"{after} -> {after2}")
            # close popover by clicking blank area outside
            closed = close_popover_blank(api, drv, ed, "bg")
            add(g, f"[{key}] clicking outside closes the bg popover", closed, "")
            if not closed:
                all_ok = False

            # ---- text palette popover (click applies & closes) ----
            r, vpop = open_popover(api, drv, key, "text", "text")
            sw = find_swatch_hits(vpop or {}, "text")
            colors = [hit_color(h) for h in sw]
            add(g, f"[{key}] click 文字 toolbar button opens text popover with >=12 coloured swatches",
                bool(r.get("ok")) and len(sw) >= 12 and all(c is not None for c in colors),
                f"count={len(sw)} colors={colors}")
            if len(sw) >= 12:
                cur_txt = region_of((view_now(api)[0] or {}).get("draft") or {}, key).get("color", "#FFFFFF")
                distinct = [i for i, c in enumerate(colors) if c and c != str(cur_txt).upper()]
                pick = distinct[min(ri, len(distinct) - 1)] if distinct else 0
                exp_txt = colors[pick]
                r = drv.click_hit({"id": sw[pick].get("id"), "window": "editor"}, window="editor", settle=0.08)
                d, el, werr = wait_draft(api, lambda d: str(region_of(d, key).get("color", "")).upper() == str(exp_txt).upper(), timeout=2.5)
                add(g, f"[{key}] clicking 文字 swatch applies text colour immediately", d is not None,
                    f"swatch_id={sw[pick].get('id')} expected={exp_txt} got={region_of(d or {}, key).get('color')} err={werr}")
                if d is None:
                    all_ok = False
                closed_auto = H.wait_until(lambda: not find_swatch_hits(view_now(api)[0] or {}, "text"), timeout=2.5, interval=0.06)[0]
                add(g, f"[{key}] selecting a 文字 colour closes the text popover automatically", bool(closed_auto), "")
                if not closed_auto:
                    all_ok = False
                    close_popover_blank(api, drv, ed, "text")
            else:
                all_ok = False
                close_popover_blank(api, drv, ed, "text")

            # ---- font size stepper (step 2; clamp 16..96) ----
            v, _ = view_now(api)
            f0 = region_of(v["draft"], key).get("font_size")
            rp = drv.click_hit(toolbar(key, "font.plus"), window="editor", settle=0.07)
            d, el, werr = wait_draft(api, lambda d: close(region_of(d, key).get("font_size"), float(f0) + 2.0, 0.011), timeout=2.2)
            add(g, f"[{key}] font + increases font_size in draft by 2 px", d is not None, f"{f0} -> {region_of(d or {}, key).get('font_size')} err={werr} click={rp.get('id')}")
            if d is None:
                all_ok = False
                continue
            f1 = region_of(d, key).get("font_size")
            rm = drv.click_hit(toolbar(key, "font.minus"), window="editor", settle=0.07)
            d, el, werr = wait_draft(api, lambda d: close(region_of(d, key).get("font_size"), float(f1) - 2.0, 0.011), timeout=2.2)
            add(g, f"[{key}] font − decreases font_size in draft by 2 px", d is not None, f"{f1} -> {region_of(d or {}, key).get('font_size')} err={werr}")
            if d is None:
                all_ok = False
                continue
            if key == "talk":
                # clamp at 96 then at 16, then settle at 34
                clicks = 0
                val = region_of(d, key).get("font_size")
                while clicks < 40 and not close(val, 96.0, 0.011):
                    hit, _ = drv.wait_hit(toolbar(key, "font.plus"), window="editor", timeout=1.0)
                    if not hit:
                        break
                    drv.click_hit(toolbar(key, "font.plus"), window="editor", settle=0.04)
                    clicks += 1
                    v2, _ = view_now(api)
                    val = region_of((v2 or {}).get("draft") or {}, key).get("font_size")
                add(g, f"[{key}] font + clamps at 96 px (after {clicks} extra clicks)", close(val, 96.0, 0.011), f"value={val}")
                clicks = 0
                while clicks < 50 and not close(val, 16.0, 0.011):
                    hit, _ = drv.wait_hit(toolbar(key, "font.minus"), window="editor", timeout=1.0)
                    if not hit:
                        break
                    drv.click_hit(toolbar(key, "font.minus"), window="editor", settle=0.04)
                    clicks += 1
                    v2, _ = view_now(api)
                    val = region_of((v2 or {}).get("draft") or {}, key).get("font_size")
                add(g, f"[{key}] font − clamps at 16 px (after {clicks} extra clicks)", close(val, 16.0, 0.011), f"value={val}")
                for _ in range(9):
                    drv.click_hit(toolbar(key, "font.plus"), window="editor", settle=0.04)
                d, el, werr = wait_draft(api, lambda d: close(region_of(d, key).get("font_size"), 34.0, 0.011), timeout=2.5)
                add(g, f"[{key}] font + x9 from 16 px reaches 34 px", d is not None, f"got={region_of(d or {}, key).get('font_size')}")
            else:
                # set a non-default value: 40 for music, 28 for npc (from 36/30 -> steps of 2)
                target_fs = 40.0 if key == "music" else 28.0
                steps = int(round((target_fs - float(region_of(d, key).get("font_size"))) / 2.0))
                for _ in range(abs(steps)):
                    drv.click_hit(toolbar(key, "font.plus" if steps > 0 else "font.minus"), window="editor", settle=0.05)
                d, el, werr = wait_draft(api, lambda d: close(region_of(d, key).get("font_size"), target_fs, 0.011), timeout=2.5)
                add(g, f"[{key}] font stepper sets font_size to {target_fs:.0f} px", d is not None, f"got={region_of(d or {}, key).get('font_size')}")

            # ---- shadow toggle + shadow popover ----
            v, _ = view_now(api)
            s_enabled0 = region_of(v["draft"], key).get("shadow_enabled")
            r = drv.click_hit(toolbar(key, "shadow.toggle"), window="editor", settle=0.08)
            d, el, werr = wait_draft(api, lambda d: region_of(d, key).get("shadow_enabled") is (not s_enabled0), timeout=2.2)
            add(g, f"[{key}] shadow toolbar toggle flips shadow_enabled in draft (immediate)", d is not None, f"{s_enabled0} -> {region_of(d or {}, key).get('shadow_enabled')} err={werr}")
            if d is None:
                all_ok = False
            r = drv.click_hit(toolbar(key, "shadow.toggle"), window="editor", settle=0.08)
            d, el, werr = wait_draft(api, lambda d: region_of(d, key).get("shadow_enabled") is bool(s_enabled0), timeout=2.2)
            add(g, f"[{key}] shadow toggle flips back (toggle works both ways)", d is not None, f"got={region_of(d or {}, key).get('shadow_enabled')}")

            r, vpop = open_popover(api, drv, key, "shadow.more", "shadow")
            sw = find_swatch_hits(vpop or {}, "shadow")
            colors = [hit_color(h) for h in sw]
            add(g, f"[{key}] 阴影 more opens shadow popover with >=12 coloured swatches",
                bool(r.get("ok")) and len(sw) >= 12 and all(c is not None for c in colors),
                f"count={len(sw)} colors={colors} click={ {k: r.get(k) for k in ('id','error')} }")
            if len(sw) < 12:
                all_ok = False
                close_popover_blank(api, drv, ed, "shadow")
                continue
            cur_sc = region_of((view_now(api)[0] or {}).get("draft") or {}, key).get("shadow_color", "#000000")
            distinct = [i for i, c in enumerate(colors) if c and c != str(cur_sc).upper()]
            pick = distinct[min(ri + 3, len(distinct) - 1)] if distinct else 0
            exp_sc = colors[pick]
            drv.click_hit({"id": sw[pick].get("id"), "window": "editor"}, window="editor", settle=0.08)
            d, el, werr = wait_draft(api, lambda d: str(region_of(d, key).get("shadow_color", "")).upper() == str(exp_sc).upper(), timeout=2.5)
            add(g, f"[{key}] shadow popover swatch applies shadow_color immediately", d is not None,
                f"expected={exp_sc} got={region_of(d or {}, key).get('shadow_color')} err={werr}")
            if d is None:
                all_ok = False
            # popover could have closed after swatch; reopen if needed
            v2, _ = view_now(api)
            if not find_swatch_hits(v2 or {}, "shadow"):
                r, vpop = open_popover(api, drv, key, "shadow.more", "shadow")
                v2 = vpop or v2
            # enabled toggle inside popover
            en_t = pop_action(SHADOW_POP, "enabled")
            v2, _ = view_now(api)
            if H.hit_candidates((v2 or {}).get("hits", []), en_t, window="editor"):
                cur_en = region_of(v2["draft"], key).get("shadow_enabled")
                drv.click_hit(en_t, window="editor", settle=0.07)
                d, el, werr = wait_draft(api, lambda d: region_of(d, key).get("shadow_enabled") is (not cur_en), timeout=2.0)
                add(g, f"[{key}] shadow popover 启用 toggle flips shadow_enabled", d is not None, f"{cur_en} -> {region_of(d or {}, key).get('shadow_enabled')}")
                drv.click_hit(en_t, window="editor", settle=0.07)
                d, el, werr = wait_draft(api, lambda d: region_of(d, key).get("shadow_enabled") is bool(cur_en), timeout=2.0)
                add(g, f"[{key}] shadow popover 启用 toggle flips back", d is not None, f"got={region_of(d or {}, key).get('shadow_enabled')}")
            else:
                note(g, f"[{key}] shadowpop.enabled hit not found (toggle verified via toolbar)", "")

            # steppers: opacity (+0.05, clamp 1.0 then -0.05), blur (+1, clamp 0..16), offset_x/offset_y (+0.5)
            def pop_step(label, action, field, delta, tol=0.011, clamp_hi=None, clamp_lo=None):
                nonlocal all_ok
                vv, _ = view_now(api)
                cur_val = region_of((vv or {}).get("draft") or {}, key).get(field)
                tgt = pop_action(SHADOW_POP, action)
                hitc = H.hit_candidates((vv or {}).get("hits", []), tgt, window="editor")
                if not hitc:
                    add(g, f"[{key}] shadow {label} stepper hit exists", False, f"candidates={tgt[:4]}")
                    all_ok = False
                    return None
                drv.click_hit(tgt, window="editor", settle=0.06)
                exp = cur_val + delta
                if clamp_hi is not None:
                    exp = min(exp, clamp_hi)
                if clamp_lo is not None:
                    exp = max(exp, clamp_lo)
                d, el, werr = wait_draft(api, lambda d: close(region_of(d, key).get(field), exp, tol), timeout=2.2)
                got = region_of(d or {}, key).get(field)
                add(g, f"[{key}] shadow {label} {action.split('.')[-1]} changes {field} by {delta:+g} (expected {exp:.3f})",
                    d is not None, f"{cur_val} -> {got} err={werr} hit={hitc[0].get('id')}")
                if d is None:
                    all_ok = False
                return got

            if cur_sc is not None:
                # ensure popover open for all steppers
                pass
            vv, _ = view_now(api)
            if not H.hit_candidates((vv or {}).get("hits", []), pop_action(SHADOW_POP, "opacity.plus"), window="editor"):
                r, _ = open_popover(api, drv, key, "shadow.more", "shadow")
            # shadow opacity: +0.05, +0.05, then clamp to 1.0 via plus, then -0.05 -> final ~0.95 (or recorded)
            got = pop_step("opacity", "opacity.plus", "shadow_opacity", 0.05, 0.011, clamp_hi=1.0)
            if got is not None and key == "talk":
                # push to clamp 1.0
                for _ in range(8):
                    vv2, _ = view_now(api)
                    cur = region_of((vv2 or {}).get("draft") or {}, key).get("shadow_opacity")
                    if cur is None or close(cur, 1.0, 0.011):
                        break
                    drv.click_hit(pop_action(SHADOW_POP, "opacity.plus"), window="editor", settle=0.05)
                    d, _, _ = wait_draft(api, lambda d: not close(region_of(d, key).get("shadow_opacity"), cur, 0.0001), timeout=1.0)
                vv3, _ = view_now(api)
                cur = region_of((vv3 or {}).get("draft") or {}, key).get("shadow_opacity")
                add(g, f"[{key}] shadow opacity + clamps at 1.0", close(cur, 1.0, 0.011), f"value={cur}")
            got = pop_step("opacity", "opacity.minus", "shadow_opacity", -0.05, 0.011, clamp_lo=0.0)
            # blur: plus x2 -> +2 (check clamp at 0 on talk then restore to ~5)
            pop_step("blur", "blur.plus", "shadow_blur", 1.0, 0.011, clamp_hi=16.0)
            if key == "talk":
                # clamp at 0: minus repeatedly
                for _ in range(12):
                    vv2, _ = view_now(api)
                    cur = region_of((vv2 or {}).get("draft") or {}, key).get("shadow_blur")
                    if cur is None or close(cur, 0.0, 0.011):
                        break
                    drv.click_hit(pop_action(SHADOW_POP, "blur.minus"), window="editor", settle=0.05)
                    wait_draft(api, lambda d: not close(region_of(d, key).get("shadow_blur"), cur, 0.0001), timeout=1.0)
                vv3, _ = view_now(api)
                cur = region_of((vv3 or {}).get("draft") or {}, key).get("shadow_blur")
                add(g, f"[{key}] shadow blur − clamps at 0", close(cur, 0.0, 0.011), f"value={cur}")
                for _ in range(5):
                    drv.click_hit(pop_action(SHADOW_POP, "blur.plus"), window="editor", settle=0.05)
                d, _, _ = wait_draft(api, lambda d: close(region_of(d, key).get("shadow_blur"), 5.0, 0.011), timeout=2.0)
                add(g, f"[{key}] shadow blur + x5 from 0 reaches 5", d is not None, f"got={region_of(d or {}, key).get('shadow_blur')}")
            else:
                pop_step("blur", "blur.minus", "shadow_blur", -1.0, 0.011, clamp_lo=0.0)
            pop_step("offset_x", "offset_x.plus", "shadow_offset_x", 0.5, 0.011)
            pop_step("offset_x", "offset_x.minus", "shadow_offset_x", -0.5, 0.011)
            pop_step("offset_y", "offset_y.plus", "shadow_offset_y", 0.5, 0.011)
            pop_step("offset_y", "offset_y.minus", "shadow_offset_y", -0.5, 0.011)
            closed = close_popover_blank(api, drv, ed, "shadow")
            add(g, f"[{key}] clicking outside closes the shadow popover", closed, "")
            if not closed:
                all_ok = False
            v_after_region, _ = view_now(api)
            note(g, f"[{key}] draft styles after region loop", {f: region_of((v_after_region or {}).get("draft") or {}, key).get(f) for f in ("background_color", "background_opacity", "color", "font_size", "shadow_enabled", "shadow_color", "shadow_opacity", "shadow_blur", "shadow_offset_x", "shadow_offset_y")})

        # ---- unsaved state: disk untouched, live preview visible -------------
        v_before_save, _ = view_now(api)
        draft_final_before_save = copy.deepcopy((v_before_save or {}).get("draft") or {})
        add(g, "editing styles never wrote config files before 保存 (config_styles.json + default config.json untouched)",
            styles_cfg_path.read_bytes() == json.dumps(styles_cfg, ensure_ascii=False, indent=2).encode("utf-8") + b"\n" or H.config_matches(styles_cfg, H.read_json(styles_cfg_path) or {}),
            f"disk_equals_original={H.config_matches(styles_cfg, H.read_json(styles_cfg_path) or {})}")
        add(g, "default app_dir config.json was never touched while using --config (bytes & mtime unchanged)",
            default_cfg_path.read_bytes() == default_bytes and default_cfg_path.stat().st_mtime_ns == default_stat, "")
        fw1, fh1, fb1, file1 = full_screen("05_editor_after_styles_unsaved.png")
        if fw0 == fw1 and fh0 == fh1 and fb0:
            diff = H.diff_stats(fb0, fb1, fw0, fh0, thresh=10.0)
            add(g, "live preview: editor screen visibly changed after style edits BEFORE saving",
                diff["fraction"] > 0.001, diff)
        else:
            note(g, "live preview diff skipped (screen size changed)", "")

        # sanity on draft styles across regions
        dr = draft_final_before_save
        add(g, "draft: all 3 regions have distinct non-default background colors",
            len({str(region_of(dr, k).get("background_color", "")).upper() for k in REGIONS}) == 3
            and all(str(region_of(dr, k).get("background_color", "")).upper() != "#0B0E17" for k in REGIONS),
            {k: region_of(dr, k).get("background_color") for k in REGIONS})
        add(g, "draft: all 3 regions have distinct non-default text colors",
            len({str(region_of(dr, k).get("color", "")).upper() for k in REGIONS}) == 3,
            {k: region_of(dr, k).get("color") for k in REGIONS})
        add(g, "draft: all 3 regions have distinct non-default shadow colors",
            len({str(region_of(dr, k).get("shadow_color", "")).upper() for k in REGIONS}) == 3,
            {k: region_of(dr, k).get("shadow_color") for k in REGIONS})
        add(g, "draft: font sizes differ from defaults for talk=34, music=40, npc=28",
            close(region_of(dr, "talk").get("font_size"), 34.0) and close(region_of(dr, "music").get("font_size"), 40.0) and close(region_of(dr, "npc").get("font_size"), 28.0),
            {k: region_of(dr, k).get("font_size") for k in REGIONS})
        for k in REGIONS:
            rk = region_of(dr, k)
            ok_bounds = (0.0 <= float(rk.get("background_opacity", -1)) <= 1.0 and 0.0 <= float(rk.get("shadow_opacity", -1)) <= 1.0
                         and 0.0 <= float(rk.get("shadow_blur", -1)) <= 16.0 and -8.0 <= float(rk.get("shadow_offset_x", 99)) <= 8.0
                         and -8.0 <= float(rk.get("shadow_offset_y", 99)) <= 8.0 and 16.0 <= float(rk.get("font_size", 0)) <= 96.0)
            add(g, f"draft [{k}] style values within contract ranges", ok_bounds,
                {f: rk.get(f) for f in ("background_opacity", "shadow_opacity", "shadow_blur", "shadow_offset_x", "shadow_offset_y", "font_size")})
            valid_hex = all(isinstance(rk.get(f), str) and re.fullmatch(r"#[0-9A-F]{6}", rk.get(f)) for f in ("background_color", "color", "shadow_color"))
            add(g, f"draft [{k}] colors are uppercase #RRGGBB", valid_hex,
                {f: rk.get(f) for f in ("background_color", "color", "shadow_color")})

        # ---- save styles & verify config JSON ---------------------------------
        r = drv.click_hit(ED_SAVE, window="editor", settle=0.12)
        add(g, "PostMessage click on 保存并关闭 dispatched (styles)", bool(r.get("ok")), {k: r.get(k) for k in ("id", "x", "y", "error")})
        add(g, "saving styles closes the editor", H.wait_window_gone(ed, timeout=5.0), "")
        saved, els, errs = wait_config(styles_cfg_path, lambda c: H.config_matches(dr, c), timeout=3.5)
        add(g, "保存并关闭 writes all per-region style fields to the --config file (JSON matches draft)",
            saved is not None, f"waited={els:.2f}s err={errs or ''}")
        if saved is not None:
            mismatch = []
            for k in REGIONS:
                for f in ("x", "y", "width", "height", "font_size", "color", "background_color", "background_opacity",
                          "shadow_enabled", "shadow_color", "shadow_opacity", "shadow_blur", "shadow_offset_x", "shadow_offset_y"):
                    exp = region_of(dr, k).get(f)
                    got = region_of(saved, k).get(f)
                    if not H.config_matches(exp, got):
                        mismatch.append((k, f, exp, got))
            add(g, "saved JSON per-region fields (geometry + 8 style fields + font/color) equal draft", not mismatch, mismatch[:10])
            add(g, "saved JSON keeps global fields at defaults before bottom-bar edits",
                saved.get("mode") == "bilingual" and close(saved.get("opacity"), 0.94) and saved.get("delay_ms") == 0 and saved.get("visible") is True,
                {k: saved.get(k) for k in ("mode", "opacity", "delay_ms", "visible")})
            add(g, "default app_dir config.json still untouched after styles save",
                default_cfg_path.read_bytes() == default_bytes and default_cfg_path.stat().st_mtime_ns == default_stat, "")
        main_foreground_check(g, "after styles save, main window returns to foreground", app.pid)
        if saved is None:
            return

        # ---- global bottom bar: modes, opacity, delay, restore defaults ------
        ed, sv = open_settings_and_wait(ctx, app, api, drv, g, tag="global")
        if not ed or not sv or not isinstance(sv.get("draft"), dict):
            return
        add(g, "reopened editor draft contains the saved per-region styles",
            all(H.config_matches(region_of(saved["regions"], k), region_of(sv["draft"], k)) for k in ("talk", "music", "npc")),
            f"draft_talk_bg={region_of(sv['draft'], 'talk').get('background_color')} saved_talk_bg={region_of(saved['regions'], 'talk').get('background_color')}")
        for mode in ("zh_only", "zh_priority", "source_only", "bilingual", "source_only"):
            r = drv.click_hit(mode_targets(mode), window="editor", settle=0.08)
            if not r.get("ok"):
                # segment target might be region-less e.g. "mode_seg.zh_only"
                r = drv.click_hit({"where": lambda h, m=mode: ("mode" in _idl(h) or "tab" in _idl(h) or "seg" in _idl(h)) and m in _idl(h) and "editor.mode" not in _idl(h)}, window="editor", settle=0.08)
            d, el, werr = wait_draft(api, lambda d: d.get("mode") == mode, timeout=2.0)
            add(g, f"[bottom bar] caption mode segment '{mode}' sets draft.mode = {mode}",
                d is not None, f"click={ {k: r.get(k) for k in ('id','error')} } got={((view_now(api)[0] or {}).get('draft') or {}).get('mode')} err={werr}")
            if d is None and r.get("ok") is False:
                # maybe seg id contains mode differently; try lower-case suffix in all hits
                close_popover_blank(api, drv, ed, "bg")

        # overall opacity: step 0.05; clamp 1.0; clamp 0.20; then +5 steps -> 0.45; record actual
        v, _ = view_now(api)
        o0 = v["draft"].get("opacity")
        rp = drv.click_hit(["editor.opacity.plus", "opacity.plus", "global.opacity.plus", "bottom.opacity.plus"], window="editor", settle=0.07)
        d, el, werr = wait_draft(api, lambda d: close(d.get("opacity"), float(o0) + 0.05, 0.011), timeout=2.2)
        add(g, "[bottom bar] overall opacity + raises it by 0.05", d is not None, f"{o0} -> {((view_now(api)[0] or {}).get('draft') or {}).get('opacity')} err={werr} click={ {k: rp.get(k) for k in ('id','error')} }")
        if d is None:
            return
        cur = d.get("opacity")
        # clamp at 1.0
        clicks = 0
        while clicks < 12 and not close(cur, 1.0, 0.011):
            drv.click_hit(["editor.opacity.plus", "opacity.plus", "global.opacity.plus", "bottom.opacity.plus"], window="editor", settle=0.05)
            clicks += 1
            v2, _ = view_now(api)
            cur = ((v2 or {}).get("draft") or {}).get("opacity")
        add(g, "[bottom bar] overall opacity + clamps at 1.00", close(cur, 1.0, 0.011), f"value={cur} after {clicks} clicks")
        # drive down to 0.20 clamp (up to 30 clicks)
        clicks = 0
        while clicks < 30 and not close(cur, 0.20, 0.011):
            hit, _ = drv.wait_hit(["editor.opacity.minus", "opacity.minus", "global.opacity.minus", "bottom.opacity.minus"], window="editor", timeout=1.0)
            if not hit:
                break
            drv.click_hit(["editor.opacity.minus", "opacity.minus", "global.opacity.minus", "bottom.opacity.minus"], window="editor", settle=0.04)
            clicks += 1
            v2, _ = view_now(api)
            cur = ((v2 or {}).get("draft") or {}).get("opacity")
        add(g, "[bottom bar] overall opacity − clamps at 0.20 (lead ruling: 0.20..1.0)", close(cur, 0.20, 0.011), f"value={cur} after {clicks} clicks")
        for _ in range(5):
            drv.click_hit(["editor.opacity.plus", "opacity.plus", "global.opacity.plus", "bottom.opacity.plus"], window="editor", settle=0.05)
        d, el, werr = wait_draft(api, lambda d: close(d.get("opacity"), 0.45, 0.011), timeout=2.5)
        add(g, "[bottom bar] overall opacity + x5 from 0.20 reaches 0.45", d is not None, f"got={((view_now(api)[0] or {}).get('draft') or {}).get('opacity')}")

        # delay: +50 x2, -50 -> 50, clamp 0, then +50 x7 -> 350
        v, _ = view_now(api)
        dl0 = v["draft"].get("delay_ms")
        drv.click_hit(["editor.delay.plus", "delay.plus", "global.delay.plus", "bottom.delay.plus"], window="editor", settle=0.06)
        d, el, werr = wait_draft(api, lambda d: d.get("delay_ms") == dl0 + 50, timeout=2.0)
        add(g, "[bottom bar] delay + raises delay_ms by 50 ms", d is not None, f"{dl0} -> {((view_now(api)[0] or {}).get('draft') or {}).get('delay_ms')} err={werr}")
        if d is None:
            return
        for _ in range(2):
            drv.click_hit(["editor.delay.plus", "delay.plus", "global.delay.plus", "bottom.delay.plus"], window="editor", settle=0.05)
        d, el, werr = wait_draft(api, lambda d: d.get("delay_ms") == dl0 + 150, timeout=2.0)
        add(g, "[bottom bar] delay + adds 50 ms per click (3 clicks -> +150)", d is not None, f"got={((view_now(api)[0] or {}).get('draft') or {}).get('delay_ms')}")
        clicks = 0
        while clicks < 12:
            v2, _ = view_now(api)
            cur = ((v2 or {}).get("draft") or {}).get("delay_ms")
            if cur == 0:
                break
            drv.click_hit(["editor.delay.minus", "delay.minus", "global.delay.minus", "bottom.delay.minus"], window="editor", settle=0.04)
            clicks += 1
        v2, _ = view_now(api)
        add(g, "[bottom bar] delay − clamps at 0 ms", ((v2 or {}).get("draft") or {}).get("delay_ms") == 0, f"value={((v2 or {}).get('draft') or {}).get('delay_ms')}")
        for _ in range(7):
            drv.click_hit(["editor.delay.plus", "delay.plus", "global.delay.plus", "bottom.delay.plus"], window="editor", settle=0.05)
        d, el, werr = wait_draft(api, lambda d: d.get("delay_ms") == 350, timeout=2.5)
        add(g, "[bottom bar] delay + x7 from 0 reaches 350 ms", d is not None, f"got={((view_now(api)[0] or {}).get('draft') or {}).get('delay_ms')}")
        before_global_save = copy.deepcopy((view_now(api)[0] or {}).get("draft") or {})
        note(g, "global draft before save", {k: before_global_save.get(k) for k in ("mode", "opacity", "delay_ms", "visible")})

        # 恢复默认 in reopened editor: resets regions (and optionally globals) in draft only; save then verify
        r = drv.click_hit(ED_RESTORE, window="editor", settle=0.15)
        d, el, werr = wait_draft(api, lambda d: all(H.config_matches(H.default_region(k), region_of(d, k)) for k in REGIONS), timeout=3.0)
        add(g, "[bottom bar] 恢复默认 resets all region geometry/styles in draft", d is not None, f"err={werr}")
        add(g, "恢复默认 does not write the config file (still styled config saved earlier)",
            not all(H.config_matches(H.default_region(k), region_of(H.read_json(styles_cfg_path) or {}, k)) for k in REGIONS), "")
        if d is not None:
            note(g, "恢复默认 global fields outcome (both allowed; must be documented by GUI)", {k: d.get(k) for k in ("mode", "opacity", "delay_ms", "visible")})
            # set a non-default mode/opacity/delay again before saving so we can verify global edits persist
            for mode in ("zh_priority",):
                drv.click_hit(mode_targets(mode), window="editor", settle=0.08)
                d, _, _ = wait_draft(api, lambda d: d.get("mode") == mode, timeout=2.0)
            # opacity after restore: Config::default() => 0.94.  Drive down to
            # the 0.20 clamp by reading the draft, then +5 steps => 0.45.
            cur_op = None
            for _ in range(30):
                v2, _ = view_now(api)
                cur_op = ((v2 or {}).get("draft") or {}).get("opacity")
                if cur_op is not None and close(cur_op, 0.20, 0.011):
                    break
                drv.click_hit(["editor.opacity.minus", "opacity.minus", "global.opacity.minus", "bottom.opacity.minus"], window="editor", settle=0.04)
            for _ in range(5):
                drv.click_hit(["editor.opacity.plus", "opacity.plus", "global.opacity.plus", "bottom.opacity.plus"], window="editor", settle=0.05)
            # delay: reset to 0 then +4 -> 200
            c = 0
            while c < 50:
                v3, _ = view_now(api)
                dv = ((v3 or {}).get("draft") or {}).get("delay_ms")
                if dv == 0:
                    break
                drv.click_hit(["editor.delay.minus", "delay.minus", "global.delay.minus", "bottom.delay.minus"], window="editor", settle=0.04)
                c += 1
            for _ in range(4):
                drv.click_hit(["editor.delay.plus", "delay.plus", "global.delay.plus", "bottom.delay.plus"], window="editor", settle=0.05)
            d, el, werr = wait_draft(api, lambda d: d.get("mode") == "zh_priority" and d.get("delay_ms") == 200 and close(d.get("opacity"), 0.45, 0.011)
                                     and all(H.config_matches(H.default_region(k), region_of(d, k)) for k in REGIONS), timeout=3.0)
            _vd, _ = view_now(api)
            _dg = (_vd or {}).get("draft") or {}
            _gshort = {k: _dg.get(k) for k in ("mode", "opacity", "delay_ms")}
            add(g, "after 恢复默认: draft = default regions + chosen globals (mode zh_priority, opacity 0.45, delay 200ms)",
                d is not None, f"got={_gshort} err={werr}")
            final_global = copy.deepcopy(d or {})
            r = drv.click_hit(ED_SAVE, window="editor", settle=0.12)
            add(g, "保存并关闭 dispatched (after 恢复默认 + globals)", bool(r.get("ok")), r.get("id"))
            add(g, "editor closes after final save", H.wait_window_gone(ed, timeout=5.0), "")
            saved2, els, errs = wait_config(styles_cfg_path, lambda c: H.config_matches(final_global, c), timeout=3.5)
            add(g, "saved config: regions back to defaults after 恢复默认 + save; globals saved (mode/opacity/delay_ms)",
                saved2 is not None, f"err={errs or ''} saved={ {k: (saved2 or {}).get(k) for k in ('mode','opacity','delay_ms','visible')} }")
            if saved2 is not None:
                add(g, "saved JSON: all 3 regions equal default geometry/styles (恢复默认 saved)",
                    all(H.config_matches(H.default_region(k), region_of(saved2, k)) for k in REGIONS),
                    {k: {f: region_of(saved2, k).get(f) for f in ("font_size", "color", "background_color", "shadow_blur")} for k in REGIONS})
                add(g, "saved JSON: mode == zh_priority, opacity ≈ 0.45, delay_ms == 200, visible true",
                    saved2.get("mode") == "zh_priority" and close(saved2.get("opacity"), 0.45) and saved2.get("delay_ms") == 200 and saved2.get("visible") is True,
                    {k: saved2.get(k) for k in ("mode", "opacity", "delay_ms", "visible")})
                add(g, "saved JSON: opacity within GUI range 0.20..1.0", 0.20 <= float(saved2.get("opacity", -1)) <= 1.0 and 0 <= int(saved2.get("delay_ms", -1)) <= 2000,
                    f"opacity={saved2.get('opacity')} delay_ms={saved2.get('delay_ms')}")
        main_foreground_check(g, "after final save, main window returns to foreground", app.pid)
        r = drv.click_hit(MAIN_EXIT, window="main", settle=0.1)
        rc = app.wait(8.0)
        add(g, "退出 exits GUI cleanly (rc 0) after styles phase", rc == 0, f"rc={rc}")
    finally:
        app.dispose(timeout=2.0)
        for p in (ctx.staging / "config_styles.json",):
            try:
                if p.exists():
                    p.unlink()
            except OSError:
                pass


# ===========================================================================
# Phase: run (mock backend: start/stop/settings-while-running/exit)
# ===========================================================================
def backend_tree_info(app: H.GuiApp):
    rel = app.related_descendants()
    out = []
    for p in rel:
        out.append({"pid": p["pid"], "ppid": p["ppid"], "name": p["name"], "path": H.process_image_path(p["pid"])})
    return out


def wait_backend_ready(ctx: Ctx, api, app, g: str, prefix: str, timeout: float, require_resources: bool = True):
    """Wait for GUI status Running + backend pid/url + core /api/state; returns (view, core_url, core_state|None)."""
    sv, el, err = wait_view_pred(api, lambda v: v["status"] == "running" and bool(v["backend_url"]) and v["backend_pid"] not in (None, 0, ""), timeout=timeout)
    add(g, f"{prefix}: GUI status becomes 运行中 (Running) with backend url + pid", sv is not None,
        f"waited={el:.2f}s err={err} last={jd({k: (view_last(api) or {}).get(k) for k in ('status','status_raw','backend_url','backend_pid','last_error')}, 400)}")
    if sv is None:
        return None, "", None
    url = core_url(sv)
    core_pid = sv.get("backend_pid")
    add(g, f"{prefix}: backend_pid ({core_pid}) is a live descendant of the GUI process",
        bool(core_pid) and any(p["pid"] == core_pid for p in app.related_descendants()),
        f"descendants={[(p['pid'], p['name']) for p in app.related_descendants()]}")
    st = None
    if require_resources:
        st, el2, err2 = wait_core_state(url, lambda s: s.get("status", {}).get("resources_loaded") == 4
                                        or bool(s.get("status", {}).get("last_error")), timeout=min(60.0, max(15.0, timeout)), interval=0.2)
        status_d = (st or {}).get("status") or {}
        add(g, f"{prefix}: core /api/state reports resources_loaded == 4 (worker ready)", status_d.get("resources_loaded") == 4,
            f"waited={el2:.2f}s status={jd(status_d, 500)} err={err2}")
        add(g, f"{prefix}: worker/resources have no error (resources_issues empty, last_error empty)",
            status_d.get("resources_issues") == [] and not status_d.get("last_error"), f"issues={status_d.get('resources_issues')} last_error={status_d.get('last_error')!r}")
    else:
        st, el2, err2 = wait_core_state(url, lambda s: isinstance(s.get("status"), dict), timeout=min(30.0, max(10.0, timeout)), interval=0.2)
    return sv, url, st


def phase_run(ctx: Ctx):
    g = "run"
    cfg_path = ctx.prepare("config.json", H.default_config())
    if not ctx.manifest:
        add(g, "manifest data/GameSub/.distribution/resources.json available", False, "missing manifest source")
        return
    mock_rec = RUN / "mock_record.json"
    for p in (mock_rec, RUN / "mock_worker_lines.log"):
        try:
            if p.exists():
                p.unlink()
        except OSError:
            pass
    env = {
        "VEYRASUB_MOCK_RECORD": str(mock_rec),
        "VEYRASUB_MOCK_CAPTIONS": "off",
        "VEYRASUB_MOCK_MUSIC": "off",
        "VEYRASUB_MOCK_LIB": str(TESTS / "mock_worker.py"),
        "VEYRASUB_MOCK_LOG": str(RUN / "mock_worker_lines.log"),
    }
    args = ["--gui", "--app-dir", str(ctx.staging), "--config", str(cfg_path), "--verbose",
            "--python", sys.executable, "--manifest", ctx.manifest]
    REPORT["run_argv"] = args
    before_browsers = H.browser_pids()
    app = launch_gui(ctx, "run_mock", args, env=env, restrict_path=True)
    tracked: set[int] = set()
    try:
        hwnd = app.wait_main_window(15)
        add(g, "GUI launched with --python <system python> (mock worker) + --manifest shows main window", bool(hwnd),
            f"hwnd={hwnd} pid={app.pid} log={app.log_tail(500)!r}")
        if not hwnd:
            return
        api, raw, err = connect_gui(ctx, app, timeout=25)
        add(g, "[mock] GUI test API reachable", api is not None, err)
        if api is None:
            return
        drv = H.GuiDriver(api, app.pid, app)
        sv, el, werr = wait_view_pred(api, lambda v: v["status"] == "idle" and v["main_rect"], timeout=8)
        if sv is None:
            add(g, "[mock] initial gui-state Idle", False, werr)
            return
        add(g, "[mock] initial state Idle, backend null, no children", not app.related_descendants() and not sv["backend_url"],
            {"status": sv["status_raw"], "backend": sv["backend_url"], "desc": [p["name"] for p in app.related_descendants()]})

        # ---- start ----
        r = drv.click_hit(MAIN_START, window="main", settle=0.08)
        add(g, "[mock] PostMessage click on 启动字幕 dispatched", bool(r.get("ok")), {k: r.get(k) for k in ("id", "x", "y", "error")})
        sv, url, st = wait_backend_ready(ctx, api, app, g, "mock", timeout=ctx.args.mock_timeout)
        if sv is None:
            note(g, "run log tail", app.log_tail(1500))
            return
        # record backend identity & process tree
        core_pid = sv["backend_pid"]
        tree = backend_tree_info(app)
        REPORT["run_mock_tree"] = tree
        tracked |= {p["pid"] for p in app.related_descendants()}
        core_entries = [p for p in tree if p["pid"] == core_pid]
        add(g, "mock: backend process is veyrasub-core.exe from staging/bin",
            bool(core_entries) and core_entries[0]["name"].lower() == "veyrasub-core.exe" and core_entries[0]["path"].lower() == str(ctx.staging / "bin" / "veyrasub-core.exe").lower(),
            core_entries)
        worker_entries = [p for p in tree if p["name"].lower() in ("python.exe", "pythonw.exe")]
        add(g, "mock: worker python is a child of core (tree contains python.exe with --python override)",
            bool(worker_entries), [(p["name"], p["pid"], p["ppid"], p["path"]) for p in tree])
        # instance.json
        inst, eli, erri = wait_config(ctx.staging / "runtime" / "instance.json", lambda i: int(i.get("pid", 0)) == int(core_pid), timeout=3.0)
        add(g, "mock: runtime/instance.json written with pid == backend_pid and settings_url", inst is not None and bool(inst.get("settings_url")),
            f"file={inst} err={erri}")
        if inst:
            add(g, "mock: instance.json settings_url matches gui-state backend_url", str(inst.get("settings_url", "")).rstrip("/") == url.rstrip("/"),
                f"instance={inst.get('settings_url')} gui={url}")
        add(g, "mock: gui-state status Running has no last_error", not sv["last_error"] and sv["status"] == "running", f"last_error={sv['last_error']!r}")
        core_sv2, _ = core_state(url)
        if core_sv2:
            cfg_core = core_sv2.get("config") or {}
            add(g, "[mock] core /api/state config matches default fixture", H.config_matches(H.default_config(), cfg_core), f"mode={cfg_core.get('mode')} opacity={cfg_core.get('opacity')}")
        add(g, "[mock] starting backend did not spawn any browser process", not (H.browser_pids() - before_browsers), sorted(H.browser_pids() - before_browsers))
        note(g, "[mock] core state after ready", (st or {}).get("status"))
        dump_state(api, "run_mock_running")
        cap = shot_window(hwnd, "06_running_mock.png", g)
        add(g, "[mock] running-state main screenshot non-blank", shot_ok(cap), f"file={cap.get('file')} method={cap.get('method')}")
        if NO_SHOTS is False:
            full_screen("06_running_mock_screen.png")

        # ---- open settings while running & change config ----
        ed = app.wait_editor_window(7) if drv.click_hit(MAIN_SETTINGS, window="main", settle=0.12).get("ok") else 0
        add(g, "[mock] while Running, clicking 设置 opens the editor", bool(ed), f"hwnd={ed}")
        if not ed:
            return
        sv_ed, eled, erred = wait_view_pred(api, lambda v: v["editor_rect"] is not None and isinstance(v.get("draft"), dict), timeout=5)
        if sv_ed is None:
            add(g, "[mock] editor draft available while backend running", False, erred)
            return
        add(g, "[mock] backend keeps running while editor open (same pid/url, core responsive)",
            sv_ed["status"] == "running" and sv_ed["backend_pid"] == core_pid and sv_ed["backend_url"] == sv["backend_url"] and bool(core_state(url)[0]),
            f"status={sv_ed['status_raw']} pid={sv_ed['backend_pid']} (was {core_pid})")
        add(g, "[mock] editor draft initial mode/opacity matches running core config",
            sv_ed["draft"].get("mode") == (core_sv2 or {}).get("config", {}).get("mode") and close(sv_ed["draft"].get("opacity"), (core_sv2 or {}).get("config", {}).get("opacity")),
            f"draft=({sv_ed['draft'].get('mode')},{sv_ed['draft'].get('opacity')}) core=({(core_sv2 or {}).get('config', {}).get('mode')},{(core_sv2 or {}).get('config', {}).get('opacity')})")
        before_draft = copy.deepcopy(sv_ed["draft"])

        # mode -> zh_only
        r = drv.click_hit(mode_targets("zh_only"), window="editor", settle=0.08)
        d, el, werr = wait_draft(api, lambda d: d.get("mode") == "zh_only", timeout=2.5)
        add(g, "[mock] while running: mode segment sets draft.mode = zh_only", d is not None, f"click={ {k: r.get(k) for k in ('id','error')} } err={werr}")
        # talk font +2 twice
        for _ in range(2):
            drv.click_hit(toolbar("talk", "font.plus"), window="editor", settle=0.06)
        exp_fs = float(region_of(before_draft, "talk").get("font_size", 32)) + 4.0
        d, el, werr = wait_draft(api, lambda d: close(region_of(d, "talk").get("font_size"), exp_fs, 0.011), timeout=2.5)
        add(g, "[mock] while running: talk font + x2 updates draft.font_size by +4", d is not None, f"expected={exp_fs} got={region_of(d or {}, 'talk').get('font_size')} err={werr}")
        # delay +50 once
        drv.click_hit(["editor.delay.plus", "delay.plus", "global.delay.plus", "bottom.delay.plus"], window="editor", settle=0.06)
        d, el, werr = wait_draft(api, lambda d: d.get("delay_ms") == int(before_draft.get("delay_ms", 0)) + 50, timeout=2.5)
        add(g, "[mock] while running: delay +50 updates draft.delay_ms", d is not None, f"got={((view_now(api)[0] or {}).get('draft') or {}).get('delay_ms')} err={werr}")
        # background colour talk via bg popover swatch (if available)
        r, vpop = open_popover(api, drv, "talk", "bg", "bg")
        sw = find_swatch_hits(vpop or {}, "bg")
        colors = [hit_color(h) for h in sw]
        if len(sw) >= 2 and all(c is not None for c in colors):
            cur_bg = str(region_of(before_draft, "talk").get("background_color", "")).upper()
            cand = [i for i, c in enumerate(colors) if c != cur_bg]
            pick = cand[2] if len(cand) > 2 else cand[0]
            exp_bg = colors[pick]
            drv.click_hit({"id": sw[pick].get("id"), "window": "editor"}, window="editor", settle=0.08)
            d, el, werr = wait_draft(api, lambda d: str(region_of(d, "talk").get("background_color", "")).upper() == exp_bg, timeout=2.5)
            add(g, "[mock] while running: talk background swatch updates draft.background_color", d is not None, f"expected={exp_bg} err={werr}")
            close_popover_blank(api, drv, ed, "bg")
        else:
            note(g, "[mock] bg popover swatches unavailable while running; skipped colour change", "")
        draft_before_save = copy.deepcopy((view_now(api)[0] or {}).get("draft") or {})
        note(g, "[mock] draft before save while running", {k: draft_before_save.get(k) for k in ("mode", "opacity", "delay_ms")})
        t_save = time.time()
        r = drv.click_hit(ED_SAVE, window="editor", settle=0.10)
        add(g, "[mock] while running: 保存并关闭 dispatched", bool(r.get("ok")), {k: r.get(k) for k in ("id", "x", "y", "error")})
        add(g, "[mock] while running: editor closes after save", H.wait_window_gone(ed, timeout=5.0), "")
        # core /api/state must reflect new config immediately
        core_new, elc, errc = wait_core_state(url, lambda s: H.config_matches(draft_before_save, s.get("config") or {}), timeout=4.0, interval=0.08)
        add(g, "[mock] running core /api/state reflects edited config immediately after save (no restart)",
            core_new is not None, f"waited={elc:.2f}s err={errc}")
        if core_new is not None:
            new_cfg = core_new.get("config") or {}
            add(g, "[mock] core applied values: mode zh_only, talk font_size +4, delay_ms +50, talk background_color changed",
                new_cfg.get("mode") == "zh_only" and close(region_of(new_cfg, "talk").get("font_size"), exp_fs, 0.011)
                and new_cfg.get("delay_ms") == int(before_draft.get("delay_ms", 0)) + 50
                and (str(region_of(new_cfg, "talk").get("background_color", "")).upper() == str(region_of(draft_before_save, "talk").get("background_color", "")).upper()),
                {k: new_cfg.get(k) for k in ("mode", "opacity", "delay_ms")} | {"talk": {f: region_of(new_cfg, "talk").get(f) for f in ("font_size", "background_color", "color", "shadow_blur")}})
        sv_after, elsv, errsv = wait_view_pred(api, lambda v: v["editor_rect"] is None and H.config_matches(draft_before_save, v.get("config") or {}), timeout=3.5)
        add(g, "[mock] after save: gui-state editor null, config updated, backend_pid unchanged (no restart)",
            sv_after is not None and sv_after["backend_pid"] == core_pid and sv_after["backend_url"] == sv["backend_url"] and sv_after["status"] == "running",
            f"err={errsv} status={(sv_after or {}).get('status_raw')} pid={(sv_after or {}).get('backend_pid')} (was {core_pid})")
        add(g, "[mock] backend process is still the same live pid after applying config", H.pid_alive(core_pid) and any(p["pid"] == core_pid for p in app.related_descendants()),
            f"core_pid={core_pid} alive={H.pid_alive(core_pid)}")
        disk_cfg, eld, errd = wait_config(cfg_path, lambda c: H.config_matches(draft_before_save, c), timeout=3.0)
        add(g, "[mock] config.json on disk updated by running core (same as core /api/state)", disk_cfg is not None, errd or "")
        main_foreground_check(g, "after save while running, main window back in foreground", app.pid)
        cap = shot_window(hwnd, "07_running_after_config.png", g)
        add(g, "[mock] main screenshot after live config change non-blank", shot_ok(cap), f"file={cap.get('file')}")
        dump_state(api, "run_mock_after_config")

        # ---- stop ----
        t_stop = time.time()
        r = drv.click_hit(MAIN_START, window="main", settle=0.08)
        add(g, "[mock] PostMessage click on 停止字幕 (same primary button) dispatched", bool(r.get("ok")), {k: r.get(k) for k in ("id", "x", "y", "error")})
        sv_idle, eli2, erri2 = wait_view_pred(api, lambda v: v["status"] == "idle" and not v["backend_url"] and v["backend_pid"] in (None, 0, ""), timeout=10.0)
        stop_elapsed = time.time() - t_stop
        add(g, "[mock] clicking 停止字幕 returns GUI to Idle with backend cleared", sv_idle is not None, f"waited={eli2:.2f}s err={erri2}")
        add(g, "[mock] stop completes promptly (< 5s; graceful POST quit rather than timeout kill)", stop_elapsed < 5.0, f"elapsed={stop_elapsed:.2f}s")
        gone = H.wait_pid_gone(core_pid, timeout=6.0)
        add(g, "[mock] core process exits after stop", gone, f"core_pid={core_pid} alive={H.pid_alive(core_pid)}")
        no_children, _ = H.wait_until(lambda: not app.related_descendants(), timeout=6.0, interval=0.1)
        add(g, "[mock] no core/worker descendants remain after stop", bool(no_children), [(p["pid"], p["name"]) for p in app.related_descendants()])
        add(g, "[mock] runtime/instance.json removed after stop", not (ctx.staging / "runtime" / "instance.json").exists(), "")
        port = int(url.rsplit(":", 1)[1].split("/")[0]) if url else 0
        if port:
            closed, elp = H.wait_until(lambda: not H.port_open(port), timeout=3.0, interval=0.1)
            add(g, "[mock] core loopback HTTP port closed after stop", bool(closed), f"port={port}")
        add(g, "[mock] GUI stays alive after stop (rc None) and exposes no last_error", app.alive() and sv_idle is not None and not sv_idle["last_error"],
            f"alive={app.alive()} rc={app.poll()}")
        cap = shot_window(hwnd, "08_idle_after_stop.png", g)
        add(g, "[mock] idle screenshot after stop non-blank", shot_ok(cap), f"file={cap.get('file')}")
        dump_state(api, "run_mock_idle")

        # ---- start again; exit while running -> graceful shutdown of core ----
        r = drv.click_hit(MAIN_START, window="main", settle=0.08)
        sv2, url2, st2 = wait_backend_ready(ctx, api, app, g, "mock(restart)", timeout=ctx.args.mock_timeout)
        if sv2 is None:
            return
        core_pid2 = sv2["backend_pid"]
        url2 = core_url(sv2)
        tracked |= {p["pid"] for p in app.related_descendants()}
        add(g, "[mock] restart: backend pid differs from previous run (fresh core process)", core_pid2 != core_pid, f"{core_pid} -> {core_pid2}")
        # exit while running
        r = drv.click_hit(MAIN_EXIT, window="main", settle=0.10)
        add(g, "[mock] while running: PostMessage click on 退出 dispatched", bool(r.get("ok")), {k: r.get(k) for k in ("id", "x", "y", "error")})
        rc = app.wait(12.0)
        add(g, "[mock] 退出 while running closes GUI gracefully (rc 0)", rc == 0, f"rc={rc} alive={app.alive()}")
        # every tracked pid gone (core, worker)
        all_gone, elg = H.wait_until(lambda: all(not H.pid_alive(pid) for pid in tracked), timeout=8.0, interval=0.1)
        add(g, "[mock] exit while running: all core/worker pids terminate (no orphan processes)", bool(all_gone),
            {pid: H.pid_alive(pid) for pid in sorted(tracked)})
        add(g, "[mock] exit while running: runtime/instance.json removed", not (ctx.staging / "runtime" / "instance.json").exists(), "")
        if url2:
            p2 = int(url2.rsplit(":", 1)[1].split("/")[0])
            closed2, _ = H.wait_until(lambda: not H.port_open(p2), timeout=3.0, interval=0.1)
            add(g, "[mock] exit while running: core loopback port closed", bool(closed2), f"port={p2}")
        add(g, "[mock] no browser process spawned across the whole run phase", not (H.browser_pids() - before_browsers), sorted(H.browser_pids() - before_browsers))

        # relaunch works after exit-while-running (mutex released)
        app2 = launch_gui(ctx, "run_mock_relaunch", ["--gui", "--app-dir", str(ctx.staging), "--config", str(cfg_path), "--verbose"], env=env)
        try:
            hwnd2 = app2.wait_main_window(12)
            add(g, "[mock] relaunch after exit-while-running shows main window (mutex released, no leftover instance)",
                bool(hwnd2), f"hwnd={hwnd2} pid={app2.pid} rc={app2.poll()}")
            if hwnd2:
                api_r, _, err_r = connect_gui(ctx, app2, timeout=20)
                if api_r is not None:
                    drv_r = H.GuiDriver(api_r, app2.pid, app2)
                    # it should start Idle and have picked up the saved config
                    svr, _, _ = wait_view_pred(api_r, lambda v: v["status"] == "idle", timeout=6)
                    if svr:
                        add(g, "[mock] relaunch starts Idle and loads saved config from disk", svr["status"] == "idle" and H.config_matches(draft_before_save, svr.get("config") or {}),
                            f"mode={(svr.get('config') or {}).get('mode')}")
                    r = drv_r.click_hit(MAIN_EXIT, window="main", settle=0.1)
                    rc_r = app2.wait(8.0)
                    add(g, "[mock] relaunched instance exits via 退出 (rc 0)", rc_r == 0, f"rc={rc_r}")
        finally:
            app2.dispose(timeout=2.0)
    finally:
        app.dispose(timeout=2.0)
        # last-resort cleanup of any tracked pid still alive (test must not leak children)
        leftovers = [pid for pid in tracked if H.pid_alive(pid)]
        for pid in leftovers:
            try:
                subprocess.run(["taskkill", "/PID", str(pid), "/T", "/F"], capture_output=True, timeout=15, creationflags=0x08000000)
            except Exception:
                pass
        if leftovers:
            note(g, "cleanup: force-killed leaked test pids", leftovers)


# ===========================================================================
# Phase: real (bundled runtime python + real worker resources)
# ===========================================================================
def phase_real(ctx: Ctx):
    g = "real"
    cfg_path = ctx.prepare("config.json", H.default_config())
    if not ctx.manifest:
        add(g, "manifest data/GameSub/.distribution/resources.json available", False, "missing manifest source")
        return
    args = ["--gui", "--app-dir", str(ctx.staging), "--config", str(cfg_path), "--verbose", "--manifest", ctx.manifest]
    REPORT["real_argv"] = args
    timeout = float(ctx.args.real_timeout)
    before_browsers = H.browser_pids()
    app = launch_gui(ctx, "run_real", args, env=None, restrict_path=True)
    tracked: set[int] = set()
    try:
        hwnd = app.wait_main_window(15)
        add(g, "GUI launched with bundled runtime (no --python override) shows main window", bool(hwnd), f"hwnd={hwnd} pid={app.pid} log={app.log_tail(600)!r}")
        if not hwnd:
            return
        add(g, "GUI process exe is native veyrasub.exe (not python/browser/bat)",
            H.process_image_path(app.pid).lower() == str(ctx.staging / "bin" / "veyrasub.exe").lower() and H.pe_subsystem(ctx.staging / "bin" / "veyrasub.exe") == 2,
            H.process_image_path(app.pid))
        api, raw, err = connect_gui(ctx, app, timeout=25)
        add(g, "[real] GUI test API reachable", api is not None, err)
        if api is None:
            return
        drv = H.GuiDriver(api, app.pid, app)
        sv, el, werr = wait_view_pred(api, lambda v: v["status"] == "idle" and v["main_rect"], timeout=8)
        if sv is None:
            add(g, "[real] initial Idle state", False, werr)
            return
        t_start = time.time()
        r = drv.click_hit(MAIN_START, window="main", settle=0.08)
        add(g, "[real] click 启动字幕 dispatched", bool(r.get("ok")), {k: r.get(k) for k in ("id", "x", "y", "error")})
        # Wait for Running (GUI) first with a shorter bound; core /api/state can respond before resources are loaded.
        sv_run, el1, err1 = wait_view_pred(api, lambda v: v["status"] == "running" and bool(v["backend_url"]) and v["backend_pid"] not in (None, 0, ""), timeout=min(90.0, timeout))
        add(g, "[real] GUI status becomes Running with backend url + pid", sv_run is not None, f"waited={el1:.2f}s err={err1} last={jd({k: (view_last(api) or {}).get(k) for k in ('status','status_raw','backend_url','backend_pid','last_error')}, 500)}")
        if sv_run is None:
            note(g, "[real] GUI log tail", app.log_tail(1500))
            return
        url = core_url(sv_run)
        core_pid = sv_run["backend_pid"]
        tracked |= {p["pid"] for p in app.related_descendants()}
        st0, els0, errs0 = wait_core_state(url, lambda s: isinstance(s.get("status"), dict), timeout=20, interval=0.2)
        add(g, "[real] core /api/state responds", st0 is not None, f"waited={els0:.2f}s err={errs0}")
        # process tree / bundled python
        tree = backend_tree_info(app)
        REPORT["real_tree"] = tree
        core_entries = [p for p in tree if p["pid"] == core_pid]
        add(g, "[real] backend process is staging/bin/veyrasub-core.exe", bool(core_entries) and core_entries[0]["name"].lower() == "veyrasub-core.exe"
            and core_entries[0]["path"].lower() == str(ctx.staging / "bin" / "veyrasub-core.exe").lower(), core_entries)
        worker = [p for p in tree if p["name"].lower() in ("python.exe", "pythonw.exe")]
        bundled_py = str(ctx.staging / "runtime" / "python.exe").lower()
        add(g, "[real] worker python.exe is the bundled <staging>/runtime/python.exe (no system Python)",
            bool(worker) and all(p["path"].lower() == bundled_py for p in worker), [(p["name"], p["pid"], p["path"]) for p in worker])
        note(g, "[real] backend process tree", [(p["name"], p["pid"], p["ppid"]) for p in tree])
        dump_state(api, "run_real_starting")
        # wait for 4/4 resources (radio/music/npc/police_unified)
        remaining = max(10.0, timeout - (time.time() - t_start))
        st, elr, errr = wait_core_state(url, lambda s: s.get("status", {}).get("resources_loaded") == 4
                                        or bool(s.get("status", {}).get("last_error"))
                                        or any(w in str(s.get("status", {}).get("worker", "")) for w in ("退出", "失败", "错误")), timeout=remaining, interval=0.25)
        status_d = (st or {}).get("status") or {}
        loaded = status_d.get("resources_loaded")
        REPORT["real_status"] = status_d
        add(g, "[real] worker reports resources_loaded == 4/4 (real bundled runtime + recognition resources)",
            loaded == 4, f"waited={elr:.1f}s total={time.time() - t_start:.1f}s loaded={loaded}/{status_d.get('resources_total')} worker={status_d.get('worker')!r} detail={status_d.get('worker_detail')!r} issues={status_d.get('resources_issues')} last_error={status_d.get('last_error')!r} err={errr}")
        add(g, "[real] resources_issues empty and worker not in error", status_d.get("resources_issues") == [] and not status_d.get("last_error"),
            f"issues={status_d.get('resources_issues')} last_error={status_d.get('last_error')!r}")
        sv_r2, _ = view_now(api)
        add(g, "[real] GUI still Running with same backend pid after worker ready",
            bool(sv_r2) and sv_r2["status"] == "running" and sv_r2["backend_pid"] == core_pid, f"status={(sv_r2 or {}).get('status_raw')} pid={(sv_r2 or {}).get('backend_pid')}")
        # The GUI polls core /api/state on its own timer; wait until its own snapshot
        # (and main-window resource card) reflects 4/4, then give D2D a moment to repaint.
        sv_res, elres, errres = wait_view_pred(api, lambda v: v.get("resources_loaded") == 4 and v.get("resources_total") == 4, timeout=6.0)
        add(g, "[real] GUI gui-state reflects resources 4/4 before running screenshot",
            sv_res is not None, f"waited={elres:.2f}s resources={(sv_res or {}).get('resources_loaded')}/{(sv_res or {}).get('resources_total')} err={errres}")
        time.sleep(0.4)
        cap = shot_window(hwnd, "09_real_running.png", g)
        add(g, "[real] running screenshot non-blank", shot_ok(cap), f"file={cap.get('file')}")
        dump_state(api, "run_real_running")

        # ---- settings while running: change mode + talk font + opacity; save ----
        r = drv.click_hit(MAIN_SETTINGS, window="main", settle=0.12)
        ed = app.wait_editor_window(7) if r.get("ok") else 0
        add(g, "[real] while Running, clicking 设置 opens editor", bool(ed), f"hwnd={ed} click={r.get('ok')}")
        if not ed:
            return
        sv_ed, _el, erred = wait_view_pred(api, lambda v: v["editor_rect"] is not None and isinstance(v.get("draft"), dict), timeout=6)
        if sv_ed is None:
            add(g, "[real] editor draft available while running", False, erred)
            return
        before_draft = copy.deepcopy(sv_ed["draft"])
        r = drv.click_hit(mode_targets("zh_only"), window="editor", settle=0.08)
        wait_draft(api, lambda d: d.get("mode") == "zh_only", timeout=2.5)
        drv.click_hit(toolbar("talk", "font.plus"), window="editor", settle=0.06)
        exp_fs = float(region_of(before_draft, "talk").get("font_size", 32)) + 2.0
        wait_draft(api, lambda d: close(region_of(d, "talk").get("font_size"), exp_fs, 0.011), timeout=2.5)
        drv.click_hit(["editor.opacity.minus", "opacity.minus", "global.opacity.minus", "bottom.opacity.minus"], window="editor", settle=0.06)
        exp_op = float(before_draft.get("opacity", 0.94)) - 0.05
        wait_draft(api, lambda d: close(d.get("opacity"), exp_op, 0.011), timeout=2.5)
        draft_before_save = copy.deepcopy((view_now(api)[0] or {}).get("draft") or {})
        add(g, "[real] draft modified while running (mode zh_only, talk font +2, opacity -0.05)",
            draft_before_save.get("mode") == "zh_only" and close(draft_before_save.get("opacity"), exp_op, 0.011) and close(region_of(draft_before_save, "talk").get("font_size"), exp_fs, 0.011),
            {k: draft_before_save.get(k) for k in ("mode", "opacity", "delay_ms")})
        r = drv.click_hit(ED_SAVE, window="editor", settle=0.10)
        add(g, "[real] 保存并关闭 dispatched while running", bool(r.get("ok")), r.get("id"))
        add(g, "[real] editor closes after save", H.wait_window_gone(ed, timeout=5.0), "")
        core_new, elc, errc = wait_core_state(url, lambda s: H.config_matches(draft_before_save, s.get("config") or {}), timeout=4.0, interval=0.08)
        add(g, "[real] running core /api/state reflects edited config immediately (mode/opacity/talk font)", core_new is not None,
            f"waited={elc:.2f}s err={errc} got_mode={((core_new or {}).get('config') or {}).get('mode')}")
        sv_a, _, _ = wait_view_pred(api, lambda v: v["editor_rect"] is None and H.config_matches(draft_before_save, v.get("config") or {}), timeout=4.0)
        add(g, "[real] after save: editor closed, gui-state config updated, backend pid unchanged",
            sv_a is not None and sv_a["backend_pid"] == core_pid and sv_a["status"] == "running", f"pid={(sv_a or {}).get('backend_pid')} (was {core_pid})")
        disk_cfg, _, errd = wait_config(cfg_path, lambda c: H.config_matches(draft_before_save, c), timeout=3.0)
        add(g, "[real] config.json on disk updated by running core", disk_cfg is not None, errd)

        # ---- stop ----
        t_stop = time.time()
        drv.click_hit(MAIN_START, window="main", settle=0.08)
        sv_idle, eli, erri = wait_view_pred(api, lambda v: v["status"] == "idle" and not v["backend_url"] and v["backend_pid"] in (None, 0, ""), timeout=12.0)
        add(g, "[real] 停止字幕 returns GUI to Idle", sv_idle is not None, f"waited={eli:.2f}s err={erri}")
        add(g, "[real] stop completes promptly (<5s)", time.time() - t_stop < 5.0, f"elapsed={time.time() - t_stop:.2f}s")
        add(g, "[real] core process exits after stop", H.wait_pid_gone(core_pid, timeout=7.0), f"core_pid={core_pid}")
        no_children, _ = H.wait_until(lambda: not app.related_descendants(), timeout=7.0, interval=0.1)
        add(g, "[real] no core/worker descendants remain after stop", bool(no_children), [(p["pid"], p["name"]) for p in app.related_descendants()])
        add(g, "[real] runtime/instance.json removed after stop", not (ctx.staging / "runtime" / "instance.json").exists(), "")
        port = int(url.rsplit(":", 1)[1].split("/")[0])
        closed, _ = H.wait_until(lambda: not H.port_open(port), timeout=3.0, interval=0.1)
        add(g, "[real] core loopback port closed after stop", bool(closed), f"port={port}")

        # ---- start again and exit while running ----
        drv.click_hit(MAIN_START, window="main", settle=0.08)
        sv2, el2, err2 = wait_view_pred(api, lambda v: v["status"] == "running" and bool(v["backend_url"]) and v["backend_pid"] not in (None, 0, ""), timeout=min(90.0, timeout))
        if sv2 is None:
            add(g, "[real] restart Running", False, f"waited={el2:.2f}s err={err2}")
            return
        core_pid2 = sv2["backend_pid"]
        tracked |= {p["pid"] for p in app.related_descendants()}
        # give core a moment to spawn worker so the test proves the worker is also reaped
        for _ in range(20):
            if any(p["name"].lower() in ("python.exe", "pythonw.exe") for p in app.related_descendants()):
                tracked |= {p["pid"] for p in app.related_descendants()}
                break
            time.sleep(0.15)
        note(g, "[real] exit-while-running tracked pids", sorted(tracked))
        r = drv.click_hit(MAIN_EXIT, window="main", settle=0.10)
        add(g, "[real] while running: 退出 click dispatched", bool(r.get("ok")), r.get("id"))
        rc = app.wait(15.0)
        add(g, "[real] 退出 while running closes GUI gracefully (rc 0)", rc == 0, f"rc={rc} alive={app.alive()}")
        all_gone, elg = H.wait_until(lambda: all(not H.pid_alive(pid) for pid in tracked), timeout=10.0, interval=0.1)
        add(g, "[real] exit while running: all core/worker pids terminate (no orphans)", bool(all_gone), {pid: H.pid_alive(pid) for pid in sorted(tracked)})
        add(g, "[real] exit while running: runtime/instance.json removed", not (ctx.staging / "runtime" / "instance.json").exists(), "")
        add(g, "[real] no browser process spawned across real phase", not (H.browser_pids() - before_browsers), sorted(H.browser_pids() - before_browsers))
    finally:
        app.dispose(timeout=2.0)
        leftovers = [pid for pid in tracked if H.pid_alive(pid)]
        for pid in leftovers:
            try:
                subprocess.run(["taskkill", "/PID", str(pid), "/T", "/F"], capture_output=True, timeout=15, creationflags=0x08000000)
            except Exception:
                pass
        if leftovers:
            note(g, "cleanup: force-killed leaked test pids", leftovers)


# ===========================================================================
# Phase: inspect (dump raw state + hits for adaptation)
# ===========================================================================
def phase_inspect(ctx: Ctx):
    g = "inspect"
    ctx.prepare("config.json", H.default_config())
    app = launch_gui(ctx, "inspect_noargs", [])
    try:
        hwnd = app.wait_main_window(15)
        add(g, "inspect: main window appears", bool(hwnd), f"hwnd={hwnd} pid={app.pid} rc={app.poll()}")
        if not hwnd:
            note(g, "log", app.log_tail(1500))
            return
        api, raw, err = connect_gui(ctx, app, timeout=25)
        add(g, "inspect: test API reachable", api is not None, err or (api.base if api else ""))
        if api is None:
            note(g, "log", app.log_tail(1500))
            return
        drv = H.GuiDriver(api, app.pid, app)
        time.sleep(0.8)
        dump_state(api, "inspect_main")
        v = view_last(api) or {}
        print("== MAIN hits ==")
        for h in v.get("hits", []):
            if str(h.get("window", "")) == "main":
                print(f"  {h.get('id')!r:40} x={h.get('x')} y={h.get('y')} w={h.get('w')} h={h.get('h')} " + " ".join(f"{k}={h[k]!r}" for k in h if k not in ("id", "window", "x", "y", "w", "h"))[:140])
        r = drv.click_hit(MAIN_SETTINGS, window="main", settle=0.3)
        ed = app.wait_editor_window(6)
        add(g, "inspect: editor opens after clicking 设置", bool(ed), f"hwnd={ed} click={ {k: r.get(k) for k in ('id','error')} }")
        if ed:
            ev_wait, _el, _werr = wait_view_pred(
                api, lambda v: v.get("editor_rect") is not None and isinstance(v.get("draft"), dict), timeout=5)
            if ev_wait is None:
                # refresh the cache so the dump shows the raw state even when the
                # editor snapshot is missing (diagnostic only, not a hard failure here)
                api.get_state()
            time.sleep(0.25)
            dump_state(api, "inspect_editor")
            v = view_last(api) or {}
            print("== EDITOR hits ==")
            for h in v.get("hits", []):
                if str(h.get("window", "")) == "editor":
                    extra = " ".join(f"{k}={h[k]!r}" for k in h if k not in ("id", "window", "x", "y", "w", "h"))
                    print(f"  {h.get('id')!r:46} x={h.get('x')} y={h.get('y')} w={h.get('w')} h={h.get('h')} {extra[:160]}")
            print("== top-level keys ==", list((api.last_state or {}).keys()))
            print("== editor_rect ==", v.get("editor_rect"), "draft keys ==", list((v.get("draft") or {}).keys()) if v.get("draft") else None)
            ev = shot_variants(ed, "inspect_editor")
            for m, e in ev.items():
                note(g, f"inspect: editor {m} capture", {k: e.get(k) for k in ("file", "w", "h", "error")})
            drv.press_key("esc", window="editor")
            H.wait_window_gone(ed, timeout=3.0)
        drv.click_hit(MAIN_EXIT, window="main", settle=0.12)
        rc = app.wait(8.0)
        note(g, "inspect: exit rc", rc)
    finally:
        app.dispose(timeout=2.0)


# ===========================================================================
# Phase: hotkeys (optional, real system keyboard input)
# ===========================================================================
def phase_hotkeys(ctx: Ctx):
    g = "hotkeys"
    cfg_path = ctx.prepare("config.json", H.default_config())
    if not ctx.manifest:
        add(g, "manifest available", False, "missing")
        return
    env = {
        "VEYRASUB_MOCK_RECORD": str(RUN / "mock_record.json"),
        "VEYRASUB_MOCK_CAPTIONS": "off", "VEYRASUB_MOCK_MUSIC": "off",
        "VEYRASUB_MOCK_LIB": str(TESTS / "mock_worker.py"), "VEYRASUB_MOCK_LOG": str(RUN / "mock_worker_lines.log"),
    }
    args = ["--gui", "--app-dir", str(ctx.staging), "--config", str(cfg_path), "--verbose",
            "--python", sys.executable, "--manifest", ctx.manifest]
    app = launch_gui(ctx, "hotkeys_mock", args, env=env)
    try:
        hwnd = app.wait_main_window(15)
        add(g, "hotkeys: main window appears", bool(hwnd), f"hwnd={hwnd}")
        if not hwnd:
            return
        api, _, err = connect_gui(ctx, app, timeout=25)
        add(g, "hotkeys: test API reachable", api is not None, err)
        if api is None:
            return
        drv = H.GuiDriver(api, app.pid, app)
        H.bring_to_front(hwnd)
        time.sleep(0.5)
        note(g, "hotkeys: foreground before Ctrl+Alt+O", f"pid={H.foreground_pid()} class={H.window_class(H.foreground_window()) if H.foreground_window() else ''}")
        H.system_hotkey(("ctrl", "alt"), "o")
        ed = app.wait_editor_window(4)
        add(g, "hotkeys: Ctrl+Alt+O opens the editor window", bool(ed), f"hwnd={ed}")
        if ed:
            drv.press_key("esc", window="editor")
            H.wait_window_gone(ed, timeout=3.0)
        # start backend with mock worker
        drv.click_hit(MAIN_START, window="main", settle=0.08)
        sv, _, _ = wait_view_pred(api, lambda v: v["status"] == "running" and bool(v["backend_url"]), timeout=ctx.args.mock_timeout)
        add(g, "hotkeys: backend reaches Running (mock)", sv is not None, f"status={(sv or {}).get('status_raw')}")
        if sv:
            url = core_url(sv)
            # move foreground to something else so hotkey is global
            H.bring_to_front(hwnd)
            time.sleep(0.4)
            H.system_hotkey(("ctrl", "alt"), "h")
            toggled, elt, errt = wait_core_state(url, lambda s: (s.get("config") or {}).get("visible") is False, timeout=3.0, interval=0.08)
            add(g, "hotkeys: Ctrl+Alt+H toggles core config.visible false", toggled is not None, f"waited={elt:.2f}s err={errt}")
            H.system_hotkey(("ctrl", "alt"), "h")
            back, elb, errb = wait_core_state(url, lambda s: (s.get("config") or {}).get("visible") is True, timeout=3.0, interval=0.08)
            add(g, "hotkeys: Ctrl+Alt+H again toggles visible back to true", back is not None, f"waited={elb:.2f}s err={errb}")
            tracked = {p["pid"] for p in app.related_descendants()}
            H.system_hotkey(("ctrl", "alt"), "q")
            rc = app.wait(10.0)
            add(g, "hotkeys: Ctrl+Alt+Q exits GUI (rc 0)", rc == 0, f"rc={rc}")
            all_gone, _ = H.wait_until(lambda: all(not H.pid_alive(pid) for pid in tracked), timeout=8.0)
            add(g, "hotkeys: Ctrl+Alt+Q also terminates backend core/worker", bool(all_gone), {pid: H.pid_alive(pid) for pid in tracked})
    finally:
        app.dispose(timeout=2.0)


# ===========================================================================
# main / runner
# ===========================================================================
ALL_PHASES = ["default", "editor", "styles", "run", "real"]
PHASE_FUNCS = {
    "default": phase_default, "editor": phase_editor, "styles": phase_styles, "run": phase_run,
    "real": phase_real, "inspect": phase_inspect, "hotkeys": phase_hotkeys,
}


def parse_args(argv=None):
    ap = argparse.ArgumentParser(description="VeyraSub 0.3.0 GUI acceptance test")
    ap.add_argument("--phase", "--phases", dest="phase", default="all",
                    help="all | comma list of: default,editor,styles,run,real,inspect,hotkeys (hotkeys not in all)")
    ap.add_argument("--no-screenshots", action="store_true", help="do not write PNG screenshots")
    ap.add_argument("--rebuild", action="store_true", help="force rebuilding the staging app_dir")
    ap.add_argument("--mock-timeout", type=float, default=60.0, help="seconds to wait for mock backend Running")
    ap.add_argument("--real-timeout", type=float, default=480.0, help="seconds to wait for real worker resources 4/4")
    ap.add_argument("--report", default="gui_report.json", help="report file name under reports/")
    ap.add_argument("--list-phases", action="store_true")
    return ap.parse_args(argv)


def main(argv=None) -> int:
    global ARGS, NO_SHOTS, REPORT
    args = parse_args(argv)
    ARGS = args
    NO_SHOTS = bool(args.no_screenshots)
    if args.list_phases:
        print("phases:", "all =", ",".join(ALL_PHASES), "+ inspect/hotkeys optional")
        return 0
    names = []
    for p in str(args.phase).split(","):
        p = p.strip().lower()
        if not p:
            continue
        if p == "all":
            names += ALL_PHASES
        elif p in PHASE_FUNCS:
            names.append(p)
        else:
            print(f"unknown phase: {p} (known: all,{','.join(PHASE_FUNCS)})", file=sys.stderr)
            return 2
    # de-dupe preserving order
    seen = set()
    names = [n for n in names if not (n in seen or seen.add(n))]
    ts = datetime.now().strftime("%Y%m%d_%H%M%S")
    H.reset_outputs([RUN / "logs", REPORTS, SCREENS])
    REPORT = {
        "title": "VeyraSub 0.3.0 native desktop App — GUI acceptance",
        "started_at": datetime.now().astimezone().isoformat(timespec="seconds"),
        "argv": sys.argv,
        "phases_requested": names,
        "checks": CHECKS,
        "screenshots": SCREENSHOTS,
    }
    print(f"VeyraSub GUI QA :: phases={names} no_screenshots={NO_SHOTS}", flush=True)
    print(f"python={sys.version.split()[0]} dpi_aware={H.enable_dpi_awareness()} dpi={H.system_dpi()} screen={H.screen_size()} work={H.work_area_physical()}", flush=True)
    ctx = None
    phase_results = {}
    exit_code = 0
    try:
        ctx = Ctx(args)
        try:
            ctx.ensure_staging()
        except Exception as exc:
            add("setup", "staging app_dir can be prepared (0.3.0 binaries built & runtime present)", False, f"{exc}")
            REPORT["phase_results"] = {}
            return finalize(REPORT, ts, names, {}, started=time.time(), setup_failed=True)
        REPORT["staging"] = ctx.build_info
        REPORT["manifest"] = ctx.manifest
        REPORT["env"] = {"python": sys.version.split()[0], "dpi": H.system_dpi(), "dpi_scale": H.system_dpi() / 96.0,
                         "screen": list(H.screen_size()), "work_area": list(H.work_area_physical())}
        for name in names:
            before = len(CHECKS)
            t0 = time.time()
            print(f"\n=== PHASE {name} " + "=" * 46, flush=True)
            try:
                PHASE_FUNCS[name](ctx)
                crashed = None
            except Exception as exc:
                crashed = f"{type(exc).__name__}: {exc}"
                add(name, "phase completed without unexpected exception", False, crashed + "\n" + traceback.format_exc()[-1800:])
                print(traceback.format_exc(), flush=True)
            dt = time.time() - t0
            new = CHECKS[before:]
            fails = [c for c in new if c["ok"] is False]
            passes = [c for c in new if c["ok"] is True]
            status = "error" if crashed else ("failed" if fails else "passed")
            phase_results[name] = {"status": status, "seconds": round(dt, 2), "pass": len(passes), "fail": len(fails),
                                   "notes": len(new) - len(passes) - len(fails)}
            print(f"--- phase {name}: {status} (pass={len(passes)} fail={len(fails)} {dt:.1f}s)", flush=True)
            if status != "passed":
                exit_code = 1
    except Exception as exc:
        add("setup", "GUI test run completed", False, f"{type(exc).__name__}: {exc}\n" + traceback.format_exc()[-1500:])
        exit_code = 1
    finally:
        pass
    return finalize(REPORT, ts, names, phase_results, started=None, setup_failed=False, exit_code=exit_code)


def finalize(report: dict, ts: str, names, phase_results, started=None, setup_failed=False, exit_code: int = 0) -> int:
    report["finished_at"] = datetime.now().astimezone().isoformat(timespec="seconds")
    report["phase_results"] = phase_results
    report["checks"] = CHECKS
    report["screenshots"] = SCREENSHOTS
    passes = sum(1 for c in CHECKS if c["ok"] is True)
    fails = sum(1 for c in CHECKS if c["ok"] is False)
    notes = sum(1 for c in CHECKS if c["ok"] is None)
    report["summary"] = {"pass": passes, "fail": fails, "note": notes, "total": len(CHECKS),
                         "failed_checks": [f"[{c['group']}] {c['name']}" for c in CHECKS if c["ok"] is False][:80]}
    if setup_failed:
        exit_code = 2
    report["exit_code"] = exit_code
    H.reset_outputs([REPORTS])
    primary = REPORTS / (ARGS.report if ARGS else "gui_report.json")
    stamp = REPORTS / f"gui_report_{ts}.json"
    for p in (primary, stamp):
        try:
            H.write_json(p, report)
        except Exception as exc:
            print(f"failed to write report {p}: {exc}", flush=True)
    print(f"\n=== SUMMARY pass={passes} fail={fails} note={notes} exit={exit_code}", flush=True)
    if fails:
        print("FAILED CHECKS:", flush=True)
        for c in CHECKS:
            if c["ok"] is False:
                print(f"  FAIL [{c['group']}] {c['name']} :: {c['detail'][:300]}", flush=True)
    print(f"report: {primary} ({primary.exists()})", flush=True)
    print(f"report copy: {stamp}", flush=True)
    if SCREENSHOTS:
        print(f"screenshots: {len(SCREENSHOTS)} files under {SCREENS}", flush=True)
    return int(exit_code)


if __name__ == "__main__":
    sys.exit(main())
