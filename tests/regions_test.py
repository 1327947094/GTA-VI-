#!/usr/bin/env python3
"""VeyraSub 0.2.1 acceptance: three region windows, per-region geometry/colour/font size,
and the music scroll animation (real veyrasub.exe, --demo).

Run with a Python that has numpy (the bundled runtime has numpy 2.x):
    runtime\\python.exe tests\\regions_test.py
Optional:
    --skip-scroll      skip the scroll-frame sampling (fast smoke)
    --keep-config      do not delete .cache/qa/0.2.1/regions/regions-config.json before the run

Report: .cache\\qa\\0.2.1\\reports\\regions_report.json
Images: .cache\\qa\\0.2.1\\regions\\*.png  (PrintWindow of each region's own layered surface)

Design notes
------------
* The demo timeline (rust-dev, 0.2.0): 0.00s radio talk caption -> 2.40s npc caption ->
  4.80s music snapshot intro (index -1) -> 5.30s index 0 -> 6.10s index 1 -> 6.90s index 2 ->
  7.70s index 3 -> 8.95s music clear -> 9.25s podcast talk caption -> 11.35s clear -> 11.95s round end.
  --demo is resident: the round loops with a ~0.6 s clear pause.
* Window rectangles are physical pixels = logical region * (system DPI / 96), clamped to the
  physical primary work area. This process is made per-monitor DPI aware first.
* "Bright" text pixels in a PrintWindow capture are the rendered overlay itself (not a screen
  grab): GDI screen capture of WS_EX_LAYERED windows is environment dependent (see 0.1.0 notes).
* Colours are verified by hue: among saturated bright pixels of a region capture, the share
  within 25 degrees of the configured colour hue must dominate. The label pill may use its own
  accent colour (allowed by the contract), so we require a majority share rather than 100%.
* Scroll: for the 0->1 focus transition the three visible lines all shift up by one row. We
  sample PrintWindow frames every few tens of ms and compare the bright-row centroid:
  the last frame must be visibly higher than the stable index-0 frame, with intermediate
  centroid values (i.e. real animation frames, not a single jump), plus >=4 distinct frame hashes.
* The source label text (电台/播客/对话) is not OCR'd. Instead the pill-area pixels of the
  radio and podcast captures must differ, and the state.source_kind is checked separately.
"""
from __future__ import annotations

import argparse
import colorsys
import copy
import hashlib
import json
import sys
import time
import traceback
from datetime import datetime
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import e2e_test as E  # noqa: E402  (shared helpers: process/HTTP/screenshot/window utils)

try:
    import numpy as np
except Exception as exc:  # pragma: no cover
    print(f"numpy is required for regions_test.py; run it with VeyraSub\\runtime\\python.exe ({exc!r})")
    sys.exit(3)

QA2 = E.QA2
OUT = QA2 / "regions"
REPORTS = QA2 / "reports"
# 0.3.0: launch_demo/Running use bin\veyrasub-core.exe (LAUNCH_EXE); report that
# binary's hash rather than the GUI-subsystem veyrasub.exe wrapper.
EXE = E.LAUNCH_EXE
REPORT: dict = {}
CHECKS: list = []


def add(group: str, name: str, ok, detail=""):
    ok = bool(ok)
    CHECKS.append({"group": group, "name": name, "ok": ok, "detail": str(detail)[:2400]})
    line = ("PASS " if ok else "FAIL ") + f"[{group}] {name}"
    if detail != "":
        line += f" :: {str(detail)[:260]}"
    print(line, flush=True)


def note(group: str, name: str, detail=""):
    CHECKS.append({"group": group, "name": name, "ok": None, "detail": str(detail)[:2400]})
    print(f"NOTE [{group}] {name} :: {str(detail)[:300]}", flush=True)


# ---------------------------------------------------------------------------
# image analysis (numpy)
# ---------------------------------------------------------------------------
def frame_metrics(buf, w: int, h: int, y_frac: float = 0.30) -> dict:
    """Bright-row centroid of the lyric band (below the top y_frac) + hash.

    Two thresholds: 'all' (luma >= 55) includes the dim neighbour lines; 'bright'
    (luma >= 140) is essentially the current/bright line only.
    """
    a = np.frombuffer(bytes(buf), dtype=np.uint8).reshape(h, w, 4)
    b = a[..., 0].astype(np.float32)
    g = a[..., 1].astype(np.float32)
    r = a[..., 2].astype(np.float32)
    luma = 0.114 * b + 0.587 * g + 0.299 * r
    y0 = int(h * y_frac)
    rowmin = max(6, int(w * 0.004))

    def centroid(mask_rows):
        rows = mask_rows[y0:].astype(np.float64)
        sel = rows >= rowmin
        n = float(rows[sel].sum())
        if n <= 0:
            return None
        ys = np.arange(y0, h, dtype=np.float64)[sel]
        return round(float((ys * rows[sel]).sum() / n), 2)

    rows_all = (luma >= 55.0).sum(axis=1)
    rows_bright = (luma >= 140.0).sum(axis=1)
    out = {
        "hash": hashlib.sha1(bytes(buf)).hexdigest()[:16],
        "bright140": int(rows_bright.sum()),
        "lyric_centroid": centroid(rows_all),
        "bright_centroid": centroid(rows_bright),
    }
    return out


def row_clusters_from_rows(rows, thr: int, merge_gap: int = 2):
    """Runs of rows with >= thr bright pixels (gaps <= merge_gap are merged)."""
    out = []
    start = None
    for i, v in enumerate(list(rows) + [0]):
        if v >= thr and start is None:
            start = i
        elif v < thr and start is not None:
            seg = [int(x) for x in rows[start:i]]
            out.append({"top": start, "bottom": i - 1, "height": i - start, "peak": max(seg), "sum": sum(seg)})
            start = None
    merged = []
    for c in out:
        if merged and c["top"] - merged[-1]["bottom"] - 1 <= merge_gap:
            m = merged[-1]
            m["bottom"] = c["bottom"]
            m["height"] = m["bottom"] - m["top"] + 1
            m["peak"] = max(m["peak"], c["peak"])
            m["sum"] += c["sum"]
        else:
            merged.append(dict(c))
    merged.sort(key=lambda c: (-c["height"], c["top"]))
    return merged


def clusters_of_frame(buf, w: int, h: int, luma_thr: float = 130.0, thr: int | None = None):
    a = np.frombuffer(bytes(buf), dtype=np.uint8).reshape(h, w, 4)
    b = a[..., 0].astype(np.float32)
    g = a[..., 1].astype(np.float32)
    r = a[..., 2].astype(np.float32)
    luma = 0.114 * b + 0.587 * g + 0.299 * r
    rows = (luma >= luma_thr).sum(axis=1)
    if thr is None:
        thr = max(4, int(w * 0.003))
    return row_clusters_from_rows(rows.tolist(), thr)


def text_pixels(buf, w: int, h: int, thr: float = 120.0) -> int:
    """Count pixels at/above a luminance threshold.

    The generic crop_stats() 'bright' count uses luma >= 190 (fine for white text), but a
    region colour such as #FF8FB3 has luma ~181 and would count zero.  This per-region check
    just asks whether the region surface carries a substantial amount of lit text pixels.
    """
    a = np.frombuffer(bytes(buf), dtype=np.uint8).reshape(h, w, 4).astype(np.float32)
    luma = 0.114 * a[..., 0] + 0.587 * a[..., 1] + 0.299 * a[..., 2]
    return int((luma >= thr).sum())


def hex_hue(color: str) -> float:
    r = int(color[1:3], 16) / 255.0
    g = int(color[3:5], 16) / 255.0
    b = int(color[5:7], 16) / 255.0
    return colorsys.rgb_to_hsv(r, g, b)[0] * 360.0


def hue_shares(buf, w: int, h: int, colors) -> dict:
    """Share of saturated bright pixels within 25 degrees of each colour's hue."""
    a = np.frombuffer(bytes(buf), dtype=np.uint8).reshape(h, w, 4).astype(np.float32)
    b, g, r = a[..., 0], a[..., 1], a[..., 2]
    mx = np.maximum(np.maximum(r, g), b)
    mn = np.minimum(np.minimum(r, g), b)
    delta = mx - mn
    luma = 0.114 * b + 0.587 * g + 0.299 * r
    sel = (luma >= 110.0) & (delta >= 40.0) & (mx >= 120.0)
    n = int(sel.sum())
    if n == 0:
        return {"n": 0, "shares": {}}
    rr, gg, bb, dd, mm = r[sel], g[sel], b[sel], delta[sel], mx[sel]
    hue = np.zeros(n, dtype=np.float32)
    m = mm == rr
    hue[m] = ((gg[m] - bb[m]) / dd[m]) % 6.0
    m = (mm == gg) & ~(mm == rr)
    hue[m] = (bb[m] - rr[m]) / dd[m] + 2.0
    m = (mm == bb) & ~(mm == rr) & ~(mm == gg)
    hue[m] = (rr[m] - gg[m]) / dd[m] + 4.0
    hue = (hue * 60.0) % 360.0
    shares = {}
    for c in colors:
        eh = hex_hue(c)
        d = np.abs(hue - eh)
        d = np.minimum(d, 360.0 - d)
        shares[c] = round(float((d <= 25.0).mean()), 4)
    return {"n": n, "shares": shares}


# ---------------------------------------------------------------------------
# window geometry / style / capture
# ---------------------------------------------------------------------------
def geometry_checks(g: str, inst, state, key: str, tag: str, require_visible=None):
    """Check the region window of config `key` in `state` (rect/title/class/styles).

    Returns (window_info | None, expected_rect, region_cfg).
    """
    reg = state["config"]["regions"][key]
    dpi = E.system_dpi()
    wa = E.work_area_physical()
    exp = E.expected_window_rect(reg, dpi, wa)
    wins = E.overlay_map(inst.pid)
    w = wins.get(key)
    rec = {"expected": exp, "window": w, "region": reg, "dpi": dpi, "work_area": list(wa),
           "all_titles": {k: v.get("title") for k, v in wins.items()}}
    REPORT.setdefault("windows", {})[tag] = rec
    if not w:
        add(g, f"{tag}: region window exists (title VeyraSub Overlay · {key})", False,
            f"found={[(v.get('title'), v.get('class')) for v in wins.values()]}")
        return None, exp, reg
    add(g, f"{tag}: window title is '{E.OVERLAY_TITLES[key]}'", w["title"] == E.OVERLAY_TITLES[key], w["title"])
    add(g, f"{tag}: window class is VeyraSubOverlayClass", w["class"] == "VeyraSubOverlayClass", w["class"])
    got = w["rect"]
    diff = [abs(a - b) for a, b in zip(got, exp)]
    add(g, f"{tag}: physical GetWindowRect == logical region x(dpi {dpi}/96) clamped to work area (expected {exp}, got {got}, tol 2px)",
        max(diff) <= 2, f"diff={diff} region={reg} work_area_logical={state.get('work_area')} physical_work_area={list(wa)}")
    ex = w["exstyle"]
    st = w["style"]
    flags = {
        "WS_EX_LAYERED": bool(ex & E.WS_EX_LAYERED),
        "WS_EX_TRANSPARENT (click-through)": bool(ex & E.WS_EX_TRANSPARENT),
        "WS_EX_TOPMOST": bool(ex & E.WS_EX_TOPMOST),
        "WS_EX_TOOLWINDOW (no taskbar)": bool(ex & E.WS_EX_TOOLWINDOW),
        "WS_EX_NOACTIVATE": bool(ex & E.WS_EX_NOACTIVATE),
        "WS_POPUP without WS_CAPTION": bool(st & E.WS_POPUP) and not (st & E.WS_CAPTION),
    }
    for k, v in flags.items():
        add(g, f"{tag}: style {k}", v, f"style={st:#x} exstyle={ex:#x}")
    if require_visible is not None:
        add(g, f"{tag}: IsWindowVisible == {require_visible}", bool(w["visible"]) == bool(require_visible),
            f"visible={w['visible']}")
    cx, cy = int((got[0] + got[2]) / 2), int((got[1] + got[3]) / 2)
    hit = E.window_from_point(cx, cy)
    add(g, f"{tag}: WindowFromPoint(centre {cx},{cy}) does not hit the overlay hwnd (click-through)", hit != w["hwnd"],
        f"hit={hit} hwnd={w['hwnd']}")
    add(g, f"{tag}: overlay is not the foreground window (no focus stolen)", E.foreground_hwnd() != w["hwnd"],
        f"foreground={E.foreground_hwnd()} hwnd={w['hwnd']}")
    return w, exp, reg


def capture_window(w, name: str):
    """PrintWindow of the overlay's own surface -> .cache/qa/0.2.1/regions/<name>.png + metrics."""
    ok, buf = E.print_window_capture(w["hwnd"], w["width"], w["height"])
    stats = E.crop_stats(w["width"], w["height"], buf) if ok else {"bright": 0}
    path = OUT / name
    if ok:
        E.write_png(path, w["width"], w["height"], buf)
    return ok, buf, stats, path


def hue_check(g: str, tag: str, buf, w: int, h: int, color: str):
    all_colors = ["#FFD166", "#7DE2FF", "#FF8FB3"]
    hs = hue_shares(buf, w, h, all_colors)
    REPORT.setdefault("hue", {})[tag] = hs
    share = (hs.get("shares") or {}).get(color, 0.0)
    others = {c: v for c, v in (hs.get("shares") or {}).items() if c != color}
    add(g, f"{tag}: region colour {color} (hue {hex_hue(color):.0f}°) dominates the saturated bright pixels (>=50% within 25°)",
        hs.get("n", 0) > 0 and share >= 0.5 and all(share > v for v in others.values()),
        f"share={share} others={others} n={hs.get('n')}")


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--skip-scroll", action="store_true")
    ap.add_argument("--keep-config", action="store_true")
    args = ap.parse_args(argv)
    E.enable_dpi_awareness()
    OUT.mkdir(parents=True, exist_ok=True)
    REPORTS.mkdir(parents=True, exist_ok=True)
    cfg = OUT / "regions-config.json"
    if cfg.exists() and not args.keep_config:
        cfg.unlink()
    REPORT.update({"started": datetime.now().isoformat(timespec="seconds"),
                   "exe": str(EXE), "exe_sha256": hashlib.sha256(EXE.read_bytes()).hexdigest(),
                   "exe_bytes": EXE.stat().st_size, "argv": vars(args)})
    print(f"exe {EXE} sha256={REPORT['exe_sha256'][:16]}...", flush=True)
    inst = None

    try:
        log_off = E.snapshot_app_logs()
        inst, url, port, info = E.launch_demo(cfg, "regions_main", ["--verbose"])
        if not url:
            add("regions", "demo instance started", False, "no settings URL (see log)")
            return 1
        REPORT["url"] = url
        add("regions", "demo instance started with --demo --config <qa> --app-dir ROOT", True, f"pid={inst.pid} url={url}")
        st, el, err = E.wait_state(url, lambda s: "演示" in str(s.get("status", {}).get("worker", "")), 25)
        if not st:
            add("regions", "/api/state reachable with demo worker", False, f"elapsed={el:.1f}s err={err}")
            return 1
        REPORT["initial_state"] = {"work_area": st.get("work_area"), "version": st.get("version"),
                                   "font": st.get("font"), "status": st.get("status")}
        add("regions", "state.version == 0.4.0", st.get("version") == "0.4.0", st.get("version"))
        if st.get("version") != "0.4.0":
            add("regions", "abort: exe is not the 0.4.0 build; region-window acceptance needs three-region windows/music status", False, st.get("version"))
            raise RuntimeError(f"abort: exe reports version {st.get('version')!r}, not 0.4.0")
        dpi = E.system_dpi()
        wa = E.work_area_physical()
        wl = st.get("work_area") or {}
        add("regions", f"work_area logical x dpi {dpi}/96 == physical work area {wa[2] - wa[0]}x{wa[3] - wa[1]}",
            isinstance(wl.get("width"), int) and isinstance(wl.get("height"), int)
            and abs(wl["width"] * dpi / 96.0 - (wa[2] - wa[0])) <= 2 and abs(wl["height"] * dpi / 96.0 - (wa[3] - wa[1])) <= 2,
            f"work_area={wl} dpi={dpi} physical_work_area={list(wa)}")

        # ---------------- default config: all three windows + geometry ----------------
        s0, el0, _ = E.wait_state(url, lambda s: s["status"].get("caption_active") and s["status"].get("source_kind") in ("radio", "podcast"), 30, interval=0.03)
        if s0:
            wins = E.overlay_map(inst.pid)
            add("default", "three region windows exist at default config (talk/music/npc)", all(k in wins for k in ("talk", "music", "npc")),
                {k: (v.get("title"), v.get("visible")) for k, v in wins.items()})
            add("default", "only the talk window is visible while a talk caption is shown",
                bool(wins.get("talk", {}).get("visible")) and not wins.get("npc", {}).get("visible") and not wins.get("music", {}).get("visible"),
                {k: wins.get(k, {}).get("visible") for k in ("talk", "music", "npc")})
            geo = {}
            for key in ("talk", "music", "npc"):
                w, exp, reg = geometry_checks("default", inst, s0, key, f"default_{key}",
                                              require_visible=(key == "talk") if key == "talk" else None)
                geo[key] = {"window": w, "expected": exp, "region": reg}
            w = (geo.get("talk") or {}).get("window")
            if w:
                ok, buf, stats, path = capture_window(w, "print_default_talk.png")
                tp = text_pixels(buf, w["width"], w["height"]) if ok else 0
                add("default", "default talk window PrintWindow contains bright caption pixels (bilingual)", ok and tp > 500,
                    f"text_px={tp} {stats} -> {path.name}")
                REPORT["default_window"] = geo
        else:
            add("default", "a talk caption became active in the default config", False, f"elapsed={el0:.1f}s")

        # ---------------- distinctive per-region config ----------------
        vcfg = {
            "opacity": 0.94, "mode": "bilingual", "delay_ms": 0, "visible": True,
            "regions": {
                "talk": {"x": 300, "y": 24, "width": 1400, "height": 230, "font_size": 44, "color": "#FFD166"},
                "music": {"x": 80, "y": 280, "width": 1300, "height": 320, "font_size": 40, "color": "#7DE2FF"},
                "npc": {"x": 150, "y": 640, "width": 1700, "height": 200, "font_size": 34, "color": "#FF8FB3"},
            },
        }
        REPORT["vcfg"] = vcfg
        stc, j, _t, _h, herr = E.http(url + "api/config", "POST", vcfg, timeout=4.0)
        add("regions", "POST distinctive region config -> 200 ok:true", stc == 200 and isinstance(j, dict) and j.get("ok") is True,
            f"status={stc} {str(j)[:200]} err={herr}")
        sv, _e, _err = E.wait_state(url, lambda s: E.config_matches(vcfg, s.get("config")), 5)
        add("regions", "distinctive region config is visible in /api/state", bool(sv) and E.config_matches(vcfg, sv.get("config")),
            (sv or {}).get("config"))
        time.sleep(0.10)  # let the main loop re-render the current caption with the new region config

        # ---------------- talk / radio (bilingual) ----------------
        radio_buf = None
        radio_w = None
        s_radio, el_r, _ = E.wait_state(url, lambda s: s["status"].get("caption_active") and s["status"].get("source_kind") == "radio", 32, interval=0.025)
        if s_radio:
            radio_w, exp, reg = geometry_checks("talk", inst, s_radio, "talk", "talk_radio", require_visible=True)
            wins = E.overlay_map(inst.pid)
            add("talk radio", "npc and music windows are hidden while the talk caption is shown",
                not wins.get("npc", {}).get("visible") and not wins.get("music", {}).get("visible"),
                {k: wins.get(k, {}).get("visible") for k in ("talk", "music", "npc")})
            if radio_w:
                ok, radio_buf, stats, path = capture_window(radio_w, "print_talk_radio.png")
                REPORT["radio_capture"] = {"stats": stats, "path": str(path), "state": s_radio.get("status")}
                tp = text_pixels(radio_buf, radio_w["width"], radio_w["height"]) if ok else 0
                add("talk radio", "PrintWindow of the talk window has bright rendered caption pixels", ok and tp > 500,
                    f"text_px={tp} {stats}")
                hue_check("talk radio", "talk_radio", radio_buf, radio_w["width"], radio_w["height"], "#FFD166")
                cl = clusters_of_frame(radio_buf, radio_w["width"], radio_w["height"])
                REPORT["talk_radio_clusters"] = cl[:10]
                add("talk radio", "talk window contains >=2 bright text row-clusters (label + caption lines)",
                    len(cl) >= 2, [{"top": c["top"], "height": c["height"], "peak": c["peak"]} for c in cl[:6]])
                radio_clusters = cl
            else:
                radio_clusters = []
        else:
            add("talk", "radio talk caption became active with the distinctive config", False, f"elapsed={el_r:.1f}s")
            radio_clusters = []

        # ---------------- npc (bilingual) ----------------
        s_npc, el_n, _ = E.wait_state(url, lambda s: s["status"].get("caption_active") and s["status"].get("source_kind") == "npc", 30, interval=0.025)
        if s_npc:
            npc_w, exp, reg = geometry_checks("npc", inst, s_npc, "npc", "npc_bilingual", require_visible=True)
            # The talk card fades out over ~0.19 s (speed 5.0/s from opacity .94) while the npc
            # caption is already fully shown; allow that fade window for the talk window to hide.
            talk_hidden = None
            t_h0 = time.time()
            while time.time() - t_h0 < 0.75:
                wins = E.overlay_map(inst.pid)
                if not wins.get("talk", {}).get("visible"):
                    talk_hidden = {k: wins.get(k, {}).get("visible") for k in ("talk", "music", "npc")}
                    break
                time.sleep(0.01)
            add("npc", "talk window hides after its fade-out while the npc caption is shown (<=0.75s)",
                talk_hidden is not None,
                f"hidden_after_ms={round((time.time() - t_h0) * 1000)} obs={talk_hidden}")
            if npc_w:
                ok, buf, stats, path = capture_window(npc_w, "print_npc.png")
                REPORT["npc_capture"] = {"stats": stats, "path": str(path), "state": s_npc.get("status")}
                tp = text_pixels(buf, npc_w["width"], npc_w["height"]) if ok else 0
                add("npc", "PrintWindow of the npc window has bright rendered caption pixels", ok and tp > 500,
                    f"text_px={tp} (luma>=120; #FF8FB3 luma~181 is under crop_stats' 190 'bright' cutoff) {stats}")
                hue_check("npc", "npc", buf, npc_w["width"], npc_w["height"], "#FF8FB3")
                cl = clusters_of_frame(buf, npc_w["width"], npc_w["height"])
                REPORT["npc_clusters"] = cl[:10]
        else:
            add("npc", "npc caption became active with the distinctive config (bilingual shows the source line)", False, f"elapsed={el_n:.1f}s")

        # ---------------- music: snapshot, colour, geometry + scroll 0 -> 1 ----------------
        s_m0, el_m, _ = E.wait_state(url, lambda s: s["status"].get("music_active") and s["status"].get("music_current_index") == 0, 34, interval=0.025)
        if s_m0:
            add("music", "state: music_active with current_index 0 (intro -1 already passed)", True, s_m0["status"].get("music_current_index"))
            add("music", "state: caption_active false / source_kind null while music snapshot is active",
                not s_m0["status"].get("caption_active") and s_m0["status"].get("source_kind") is None,
                {"caption_active": s_m0["status"].get("caption_active"), "source_kind": s_m0["status"].get("source_kind")})
            mw, exp, reg = geometry_checks("music", inst, s_m0, "music", "music_index0", require_visible=True)
            wins = E.overlay_map(inst.pid)
            add("music", "talk and npc windows are hidden while the music snapshot is shown",
                not wins.get("talk", {}).get("visible") and not wins.get("npc", {}).get("visible"),
                {k: wins.get(k, {}).get("visible") for k in ("talk", "music", "npc")})
            ok0, buf0, m0 = False, b"", {}
            if mw:
                # Timing: index 0 is current from 5.30 s to 6.10 s only.  Keep the critical path
                # short: one quick PrintWindow + numpy centroid, then wait for the index flip.
                # The pure-Python crop_stats/hue/cluster analyses are deferred until after the
                # scroll frames have been sampled (they would otherwise eat the index-0 window).
                time.sleep(0.10)
                ok0, buf0 = E.print_window_capture(mw["hwnd"], mw["width"], mw["height"])
                if ok0:
                    m0 = frame_metrics(buf0, mw["width"], mw["height"])
                    path0 = OUT / "print_music_index0.png"
                    E.write_png(path0, mw["width"], mw["height"], buf0)
                    REPORT["music_index0"] = {"metrics": m0, "path": str(path0), "state": s_m0["status"]}
                    add("music index0", "quick PrintWindow capture of the music window at index 0 has lyric pixels (bright140 count)",
                        m0.get("bright140", 0) > 500, m0)
                else:
                    add("music index0", "PrintWindow capture of the music window at index 0", False, "PrintWindow failed")

                if not args.skip_scroll and ok0:
                    s_now = E.http(url + "api/state", timeout=2.0)[1] or {}
                    if (s_now.get("status") or {}).get("music_current_index") != 0:
                        note("scroll", "index 0 window passed before scroll sampling could start", "sampling skipped this run")
                    else:
                        s_tr, el_tr, _e2 = E.wait_state(url, lambda s: s["status"].get("music_active") and s["status"].get("music_current_index") == 1, 20, interval=0.012)
                        if not s_tr:
                            add("scroll", "state: music current_index reaches 1 for the 0->1 transition", False, f"elapsed={el_tr:.1f}s")
                        else:
                            t0 = time.time()
                            frames = []
                            while time.time() - t0 < 0.58:
                                ts = time.time() - t0
                                okf, bufn = E.print_window_capture(mw["hwnd"], mw["width"], mw["height"])
                                if not okf:
                                    break
                                fm = frame_metrics(bufn, mw["width"], mw["height"])
                                fm["t_ms"] = round(ts * 1000.0, 1)
                                frames.append((fm, bytes(bufn)))
                                stn = E.http(url + "api/state", timeout=1.0)[1] or {}
                                fm["state_index"] = (stn.get("status") or {}).get("music_current_index")
                                if fm["state_index"] not in (None, 1):
                                    break
                            saved = []
                            for i, (fm, bufn) in enumerate(frames):
                                fn = f"scroll_{i:02d}_{int(fm['t_ms']):03d}ms_idx{fm.get('state_index')}.png"
                                E.write_png(OUT / fn, mw["width"], mw["height"], bufn)
                                fm["file"] = fn
                                saved.append(fm)
                            REPORT["scroll_frames"] = saved
                            REPORT["scroll_before"] = m0
                            cs = [f["lyric_centroid"] for f in saved if f.get("lyric_centroid") is not None]
                            hashes = {f["hash"] for f in saved}
                            add("scroll", "captured >=3 PrintWindow frames during the 0->1 transition (frame loop ran)",
                                len(saved) >= 3, f"frames={len(saved)} first_t={saved[0]['t_ms'] if saved else None}ms")
                            if cs:
                                # When index 1 arrives the cue window becomes [0,1,2] (a third, dim line
                                # appears at the bottom), then the whole lyric column glides UP by one
                                # row step over ~420 ms.  The very first captured frame (t=0, right when
                                # state index flips) therefore has the text mass lowest on screen (the
                                # new bottom cue is already laid out); the settled last frame has the
                                # smallest centroid.  The settled index-0 capture (m0) is a different
                                # cue window ([0,1]) and only serves as a layout baseline: the centred
                                # current line ends up at the same height again after the scroll.
                                before_c = float(m0["lyric_centroid"]) if m0.get("lyric_centroid") is not None else None
                                peak_c = float(max(cs))
                                last_c = float(cs[-1])
                                delta = last_c - peak_c
                                inter = [c for c in cs if (last_c + 3.0) < c < (peak_c - 3.0)]
                                add("scroll", f"lyric column moves UP during the 0->1 scroll: first-frame centroid {peak_c:.1f}px -> settled {last_c:.1f}px (delta {delta:+.1f}px)",
                                    delta <= -6.0, f"centroids={[round(c, 1) for c in cs]} first_t={saved[0]['t_ms']}ms")
                                add("scroll", ">=2 captured frames have intermediate centroid values (continuous animation, not a single jump)",
                                    len(inter) >= 2, f"intermediate={len(inter)} of {len(cs)} frames: {[round(c, 1) for c in inter]}")
                                add("scroll", ">=4 distinct frame hashes across the transition (animated frame content)",
                                    len(hashes) >= 4, f"distinct={len(hashes)} of {len(saved)}")
                                add("scroll", "after the scroll settles, the centred current line is at the same height as the pre-scroll index-0 layout (current line stays centred)",
                                    before_c is not None and abs(before_c - last_c) <= 8.0,
                                    f"index0 settled centroid={before_c} index1 settled centroid={last_c}")
                                if before_c is not None:
                                    REPORT["scroll_delta"] = {"first_frame": peak_c, "settled": last_c,
                                                              "delta": round(delta, 2), "index0_baseline": before_c}
                            else:
                                add("scroll", "lyric centroids available in transition frames", False, f"frames={cs[:5]}")
                            # settled index 1 capture right after the loop (index 2 starts at 6.90 s)
                            time.sleep(0.03)
                            ok1, buf1 = E.print_window_capture(mw["hwnd"], mw["width"], mw["height"])
                            if ok1:
                                path1 = OUT / "print_music_index1.png"
                                E.write_png(path1, mw["width"], mw["height"], buf1)
                                m1 = frame_metrics(buf1, mw["width"], mw["height"])
                                stats1 = E.crop_stats(mw["width"], mw["height"], buf1)
                                REPORT["music_index1"] = {"stats": stats1, "metrics": m1, "path": str(path1)}
                                tp1 = text_pixels(buf1, mw["width"], mw["height"])
                                add("music index1", "settled PrintWindow after the 0->1 transition still has bright lyric pixels", tp1 > 500,
                                    f"text_px={tp1} {stats1}")
                            REPORT["scroll_summary"] = {"before": m0.get("lyric_centroid"), "frames": [f.get("lyric_centroid") for f in saved]}
                else:
                    note("scroll", "scroll frame sampling skipped/failed dependency", f"ok0={ok0} skip_flag={args.skip_scroll}")

                # detailed index-0 analysis (slow pure-Python stats) after the time-critical scroll sampling
                if ok0:
                    stats0 = E.crop_stats(mw["width"], mw["height"], buf0)
                    REPORT["music_index0"]["stats"] = stats0
                    tp0 = text_pixels(buf0, mw["width"], mw["height"])
                    add("music index0", "PrintWindow of the music window at index 0 has bright rendered lyric pixels", tp0 > 500,
                        f"text_px={tp0} {stats0}")
                    hue_check("music index0", "music_index0", buf0, mw["width"], mw["height"], "#7DE2FF")
                    c0 = clusters_of_frame(buf0, mw["width"], mw["height"])
                    REPORT["music_index0_clusters"] = c0[:10]
                    add("music index0", "lyrics block at index 0: >=3 bright text row-clusters (label/title + lyric lines)",
                        len(c0) >= 3, [{"top": c["top"], "height": c["height"], "peak": c["peak"]} for c in c0[:8]])
        else:
            add("music", "music snapshot with current_index 0 became active", False, f"elapsed={el_m:.1f}s")

        # ---------------- podcast (talk region again) + label-difference evidence ----------------
        s_pod, el_p, _ = E.wait_state(url, lambda s: s["status"].get("caption_active") and s["status"].get("source_kind") == "podcast", 32, interval=0.025)
        if s_pod:
            pw, exp, reg = geometry_checks("podcast", inst, s_pod, "talk", "talk_podcast", require_visible=True)
            if pw:
                ok, pod_buf, stats, path = capture_window(pw, "print_talk_podcast.png")
                REPORT["podcast_capture"] = {"stats": stats, "path": str(path), "state": s_pod.get("status")}
                tpp = text_pixels(pod_buf, pw["width"], pw["height"]) if ok else 0
                add("podcast", "PrintWindow of the talk window shows the podcast caption (bright pixels)", ok and tpp > 500,
                    f"text_px={tpp} {stats}")
                hue_check("podcast", "talk_podcast", pod_buf, pw["width"], pw["height"], "#FFD166")
                if radio_buf is not None and radio_w and (radio_w["width"], radio_w["height"]) == (pw["width"], pw["height"]):
                    # pill area (top-left of the card); the label pill differs between 电台 and 播客
                    rx0, ry0, rx1, ry1 = 0, 0, int(pw["width"] * 0.30), int(pw["height"] * 0.34)
                    crop_radio = b"".join(bytes(radio_buf[(y * radio_w["width"] + rx0) * 4:(y * radio_w["width"] + rx1) * 4]) for y in range(ry0, ry1))
                    crop_pod = b"".join(bytes(pod_buf[(y * pw["width"] + rx0) * 4:(y * pw["width"] + rx1) * 4]) for y in range(ry0, ry1))
                    h1 = hashlib.sha1(crop_radio).hexdigest()[:12]
                    h2 = hashlib.sha1(crop_pod).hexdigest()[:12]
                    REPORT["label_crop_hashes"] = {"radio": h1, "podcast": h2}
                    add("podcast", "label/pill-area pixels differ between radio and podcast captures (different source label rendering; no OCR)",
                        h1 != h2, f"radio={h1} podcast={h2}")
        else:
            add("podcast", "podcast talk caption became active", False, f"elapsed={el_p:.1f}s")

        # ---------------- zh_only: untranslated NPC caption must NOT be shown ----------------
        cur = (E.http(url + "api/state", timeout=2.0)[1] or {})
        zcfg = copy.deepcopy(vcfg)
        zcfg["mode"] = "zh_only"
        stc, j, _t, _h, _e = E.http(url + "api/config", "POST", zcfg, timeout=4.0)
        add("zh_only", "POST distinctive config with mode zh_only -> 200", stc == 200 and isinstance(j, dict) and j.get("ok") is True, f"status={stc}")
        E.wait_state(url, lambda s: E.config_matches(zcfg, s.get("config")), 5)
        t_sw = time.time()
        samples = 0
        active_kinds = {}
        bad_active_untranslated = []
        transient_untranslated = []
        radio_seen = False
        radio_was_active = False
        radio_end_t = None
        music_on_t = None
        music_off_t = None
        podcast_after_music_t = None
        gap_no_caption = 0.0
        prev_t = None
        prev_active = False
        zh_buf = None
        zh_w = None
        deadline = time.time() + 42
        phase_done_at = None
        while time.time() < deadline:
            s = E.http(url + "api/state", timeout=2.0)[1]
            now_t = time.time()
            if not isinstance(s, dict) or s.get("config", {}).get("mode") != "zh_only":
                time.sleep(0.02)
                continue
            samples += 1
            stt = s["status"]
            act = bool(stt.get("caption_active"))
            kind = stt.get("source_kind")
            tr = stt.get("translation_available")
            mact = bool(stt.get("music_active"))
            if prev_t is not None and (not act) and (not prev_active):
                if radio_end_t is not None and music_on_t is None and not mact:
                    gap_no_caption += now_t - prev_t
            prev_t = now_t
            prev_active = act
            if act:
                active_kinds[kind] = active_kinds.get(kind, 0) + 1
                if tr is not True:
                    ent = f"+{(now_t - t_sw) * 1000:.0f}ms active kind={kind!r} translation_available={tr!r}"
                    if now_t - t_sw < 0.35:
                        transient_untranslated.append(ent)
                    else:
                        bad_active_untranslated.append(ent)
                if kind == "radio" and tr is True:
                    radio_seen = True
                    radio_was_active = True
                    if zh_buf is None:
                        ww = E.overlay_map(inst.pid).get("talk")
                        if ww and ww.get("visible"):
                            okz, bz, sz, pz = capture_window(ww, "print_talk_zh_only.png")
                            if okz:
                                zh_buf = bytes(bz)
                                zh_w = (ww["width"], ww["height"])
                                REPORT["zh_only_capture"] = {"stats": sz, "path": str(pz), "state": stt}
            elif radio_was_active:
                radio_was_active = False
                if radio_end_t is None:
                    radio_end_t = now_t
            # ordered sequence for ONE round: radio (zh) -> ends -> [npc caption suppressed: gap] -> music on -> music off -> podcast (zh)
            if radio_end_t is not None and music_on_t is None and mact:
                music_on_t = now_t
            if music_on_t is not None and music_off_t is None and not mact:
                music_off_t = now_t
            if music_off_t is not None and podcast_after_music_t is None and act and kind == "podcast" and tr is True:
                podcast_after_music_t = now_t
            if radio_seen and podcast_after_music_t is not None:
                phase_done_at = now_t
                break
            time.sleep(0.022)
        saw_radio_zh = radio_seen
        saw_podcast_zh = "podcast" in active_kinds
        REPORT["zh_only"] = {"samples": samples, "active_kinds": active_kinds,
                             "bad_active_untranslated": bad_active_untranslated[:5],
                             "transient_untranslated": transient_untranslated[:5],
                             "saw_radio_zh": saw_radio_zh, "saw_podcast_zh": saw_podcast_zh,
                             "radio_end_t": radio_end_t, "music_on_t": music_on_t, "music_off_t": music_off_t,
                             "podcast_after_music_t": podcast_after_music_t,
                             "gap_no_caption_s": round(gap_no_caption, 2),
                             "span_s": round((phase_done_at or time.time()) - t_sw, 1)}
        add("zh_only", "radio and podcast translated captions are shown in zh_only mode",
            radio_seen and podcast_after_music_t is not None,
            f"radio={radio_seen} podcast_after_music={podcast_after_music_t is not None} active_kinds={active_kinds}")
        add("zh_only", "no untranslated caption is ever active once settled (caption_active=false when translation_available=false)",
            not bad_active_untranslated, bad_active_untranslated[:3])
        add("zh_only", "source_kind 'npc' is never active in zh_only mode (npc has no translation -> cleared)",
            "npc" not in active_kinds, active_kinds)
        gap_rm = None if (radio_end_t is None or music_on_t is None) else round(music_on_t - radio_end_t, 2)
        add("zh_only", "the no-caption stretch between radio ending and music starting is >= 1.5 s (npc caption suppressed, not displayed)",
            gap_rm is not None and gap_rm >= 1.5,
            f"radio_end->music_start={gap_rm}s; accumulated no-caption gap={gap_no_caption:.2f}s")
        add("zh_only", "one full phase was sampled (radio -> [npc gap] -> music on -> music off -> podcast)",
            phase_done_at is not None, f"samples={samples} span={(phase_done_at or time.time()) - t_sw:.1f}s")
        if transient_untranslated:
            note("zh_only", "transient untranslated-active samples <350ms after POST (config-applied handshake race)", transient_untranslated[:2])
        if zh_buf is not None and zh_w and radio_buf is not None and radio_w:
            clz = clusters_of_frame(zh_buf, zh_w[0], zh_w[1])
            REPORT["zh_only_clusters"] = clz[:10]
            add("zh_only", "zh_only radio capture has fewer text row-clusters than the bilingual radio capture (translation-only)",
                len(clz) < len(radio_clusters), f"bilingual={len(radio_clusters)} zh_only={len(clz)}")
            tpz = text_pixels(zh_buf, zh_w[0], zh_w[1])
            add("zh_only", "zh_only radio capture contains bright text", tpz > 500,
                f"text_px={tpz} {E.crop_stats(zh_w[0], zh_w[1], zh_buf)}")
        else:
            note("zh_only", "zh_only screenshot not captured", f"buf={zh_buf is not None}")

        # ---------------- font size evidence: talk 44 -> 30 ----------------
        fcfg = copy.deepcopy(vcfg)
        fcfg["regions"]["talk"]["font_size"] = 30
        stc, j, _t, _h, _e = E.http(url + "api/config", "POST", fcfg, timeout=4.0)
        E.wait_state(url, lambda s: E.config_matches(fcfg, s.get("config")), 5)
        add("font_size", "POST talk font_size 30 (bilingual restored) -> 200", stc == 200 and isinstance(j, dict) and j.get("ok") is True, f"status={stc}")
        s_f, el_f, _ = E.wait_state(url, lambda s: s["status"].get("caption_active") and s["status"].get("source_kind") == "radio"
                                    and E.config_matches(fcfg, s.get("config")), 32, interval=0.025)
        if s_f:
            time.sleep(0.06)
            fw = E.overlay_map(inst.pid).get("talk")
            add("font_size", "talk window visible with radio caption at font_size 30", bool(fw and fw.get("visible")), bool(fw))
            if fw:
                exp = E.expected_window_rect(fcfg["regions"]["talk"], E.system_dpi(), E.work_area_physical())
                add("font_size", "talk window rect unchanged by font_size change (only rendering differs)",
                    max(abs(a - b) for a, b in zip(fw["rect"], exp)) <= 2, f"rect={fw['rect']} expected={exp}")
                ok, bufn, statsn, pathn = capture_window(fw, "print_talk_radio_font30.png")
                tpf = text_pixels(bufn, fw["width"], fw["height"]) if ok else 0
                add("font_size", "font_size 30 talk capture has bright text", ok and tpf > 500, f"text_px={tpf} {statsn}")
                if ok:
                    cl30 = clusters_of_frame(bufn, fw["width"], fw["height"])
                    REPORT["font30_clusters"] = cl30[:10]
                    h44 = max((c["height"] for c in radio_clusters), default=0)
                    h30 = max((c["height"] for c in cl30), default=0)
                    add("font_size", f"tallest text row-cluster shrinks with the font (44px logical -> {h44}px physical run; 30px logical -> {h30}px run)",
                        h44 > 0 and h30 > 0 and h44 >= h30 + 4, f"h44={h44} h30={h30}")
                    REPORT["font_size_metric"] = {"h44": h44, "h30": h30}
        else:
            add("font_size", "radio caption with font_size 30 became active", False, f"elapsed={el_f:.1f}s")

        # ---------------- quit + logs ----------------
        rc = E.wait_post_quit(inst, url, port, timeout=12.0)
        inst = inst if rc is None else inst
        texts = {"app_stdout": inst.text() if inst else ""}
        texts.update(E.collect_app_logs(log_off))
        bad = {k: [ln for ln in v.splitlines() if any(s in ln for s in ("Traceback (most recent call last)", "VASR protocol error", "panicked at"))]
               for k, v in texts.items()}
        bad = {k: v for k, v in bad.items() if v}
        add("logs", "app logs after launch contain no Python traceback / VASR protocol error / Rust panic", not bad,
            {k: v[:3] for k, v in bad.items()} or "clean")
        hits = [ln for v in texts.values() for ln in v.splitlines() if "fallback" in ln.lower() or "字体回退" in ln or "回退到" in ln]
        add("logs", "no font fallback mentioned in app logs", not hits, hits[:5])
        add("quit", "settings quit terminates the demo instance cleanly (rc 0) and removes instance.json", rc == 0 and not E.INSTANCE.exists(),
            f"rc={rc} instance_exists={E.INSTANCE.exists()}")
    except Exception as exc:
        add("regions", "regions_test completed without exception", False, f"{exc!r}")
        traceback.print_exc()
    finally:
        if inst is not None and inst.alive():
            try:
                inst.kill()
            except Exception:
                pass

    REPORT["checks"] = CHECKS
    failures = [c for c in CHECKS if c["ok"] is False]
    REPORT["passed"] = sum(1 for c in CHECKS if c["ok"] is True)
    REPORT["failed"] = len(failures)
    REPORT["failures"] = [{"group": c["group"], "name": c["name"], "detail": c["detail"][:500]} for c in failures]
    REPORT["noted"] = sum(1 for c in CHECKS if c["ok"] is None)
    REPORT["finished"] = datetime.now().isoformat(timespec="seconds")
    REPORT["result"] = "failed" if failures else "passed"
    out = REPORTS / "regions_report.json"
    out.write_text(json.dumps(REPORT, ensure_ascii=False, indent=1, default=str), encoding="utf-8")
    print(f"\nresult={REPORT['result']} passed={REPORT['passed']} failed={REPORT['failed']} noted={REPORT['noted']}")
    for f in failures[:40]:
        print(f"  FAILED [{f['group']}] {f['name']} :: {f['detail'][:200]}")
    print(f"report: {out}")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
