#!/usr/bin/env python3
"""0.6.1 定向验收：音乐歌词 N 槽可见行数、滚动、折行（真实 core 渲染 + mock 上游事件）。

只覆盖 0.6.1 改动相关路径，不是全量回归：
  * mock worker（tests/mock_app，经 --python/--app-dir 拉起）+ 最新 core，走
    `VDYRASUB_MOCK_MUSIC` 固定快照/自动步进，驱动 core 真实的 VASR v2 -> AppEvent -> MusicState 链路；
  * 用 PrintWindow(flag=2) 抓真实分层窗口内容（GDI 屏幕抓图对 layered 窗口不可靠，不用于断言），
    以像素行带（luma）证明「可见歌词条数 / 焦点高亮 / 上下邻句」；
  * 覆盖 N=1 / 3 / 5 / 7 边界与宽窗口、默认 demo 时间线 3 行、520ms 滚动中/末帧、长歌词折行不跑马灯；
  * 顺带验证 /api/config 对 lyric_lines 的 0→默认、越界夹紧、负数/字符串 400。

运行（用内置 runtime 的 Python 即可，只需要标准库）：
    runtime\\python.exe tests\\qa061_roll_test.py

QA 沙箱里可能已有用户/其他代理的 VeyraSub GUI 持有 `Local\\VeyraSubOverlay` 互斥量（CreateMutexW 会
拒绝访问），本脚本默认复制一份 core exe 并把互斥量名等长替换为 QA 专用名（不改源码/不改发布物）后运行；
可用 --core-source 指定待测 core（默认取 target\\release 与 bin 下较新者）。输出：.cache\\qa\\0.6.1\\qa061\\。
"""
from __future__ import annotations

import argparse
import hashlib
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
RUN = QA / "qa061"
SHOTS = RUN / "shots"
LOGS = RUN / "logs"
REPORTS = QA / "reports"
MANIFEST = ROOT.parent / "data" / "GameSub" / ".distribution" / "resources.json"
# The mock `gamesub` package must win over the bundled runtime's real one: the old runtime
# python has runtime\app on its _pth, while a normal system Python resolves cwd\gamesub first.
SYS_PY = Path(r"E:\Program Files\Python\Python313\python.exe")
MOCK_PY = SYS_PY if SYS_PY.is_file() else Path(sys.executable)
MUTEX_NEEDLE = "Local\\VeyraSubOverlay".encode("utf-16-le") + b"\x00\x00"
MUTEX_QA = "Local\\VeyraSubQA061ZZ".encode("utf-16-le") + b"\x00\x00"

CHECKS: list[dict] = []
OBS: dict = {}


def add(name: str, ok: bool, detail="") -> bool:
    CHECKS.append({"name": name, "ok": bool(ok), "detail": str(detail)})
    print(("PASS " if ok else "FAIL ") + name + (" :: " + str(detail) if detail != "" else ""), flush=True)
    return bool(ok)


def sha_file(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def prepare_core(source: Path | None) -> Path:
    """Copy the core under test with a same-length QA mutex name (never touches the release file)."""
    cands = [p for p in (ROOT / "target" / "release" / "veyrasub-core.exe", ROOT / "bin" / "veyrasub-core.exe") if p.is_file()]
    if source is None:
        source = max(cands, key=lambda p: p.stat().st_mtime)
    data = source.read_bytes()
    cnt = data.count(MUTEX_NEEDLE)
    if cnt != 1:
        raise RuntimeError(f"互斥量名字节在 {source} 中出现 {cnt} 次，无法生成 QA 副本")
    patched = data.replace(MUTEX_NEEDLE, MUTEX_QA)
    if len(patched) != len(data) or patched == data:
        raise RuntimeError("QA core 补丁失败")
    dest = RUN / "veyrasub-core-qa.exe"
    dest.write_bytes(patched)
    OBS["core"] = {
        "source": str(source), "source_size": source.stat().st_size,
        "source_mtime": time.strftime("%Y-%m-%d %H:%M:%S", time.localtime(source.stat().st_mtime)),
        "source_sha256": sha_file(source), "qa_copy": str(dest), "qa_copy_sha256": sha_file(dest),
        "patched_mutex": "Local\\VeyraSubQA061ZZ",
    }
    return dest


def _row_counts(bgra, w: int, h: int, thr: int = 70, y_min: int = 45):
    rows = []
    for y in range(h):
        off = y * w * 4
        row = bgra[off:off + w * 4]
        cnt = 0
        mx = 0
        for bb, gg, rr in zip(row[0::4], row[1::4], row[2::4]):
            l = (rr * 299 + gg * 587 + bb * 114) // 1000
            if l >= thr:
                cnt += 1
                if l > mx:
                    mx = l
        rows.append((cnt, mx))
    return rows


def bands_of(info: dict, thr: int = 70, y_min: int = 45, gap: int = 2):
    """Lyric text bands below the header (header pill/title ends well above y=45)."""
    w, h, bgra = info["w"], info["h"], info["bgra"]
    rows = _row_counts(bgra, w, h, thr, y_min)
    bands = []
    cur = None
    last_on = None
    for y in range(y_min, h):
        cnt, mx = rows[y]
        on = cnt >= 3
        if on:
            if cur is None:
                cur = {"top": y, "bottom": y, "peak_count": cnt, "peak_luma": mx,
                       "peak_count_y": y, "peak_luma_y": y}
            else:
                cur["bottom"] = y
                if cnt > cur["peak_count"]:
                    cur["peak_count"] = cnt
                    cur["peak_count_y"] = y
                if mx > cur["peak_luma"]:
                    cur["peak_luma"] = mx
                    cur["peak_luma_y"] = y
                if y - cur["bottom"] > 0:
                    pass
            last_on = y
        else:
            if cur is not None and last_on is not None and y - last_on > gap:
                cur["height"] = cur["bottom"] - cur["top"] + 1
                cur["center_y"] = (cur["top"] + cur["bottom"]) / 2.0
                bands.append(cur)
                cur = None
                last_on = None
    if cur is not None:
        cur["height"] = cur["bottom"] - cur["top"] + 1
        cur["center_y"] = (cur["top"] + cur["bottom"]) / 2.0
        bands.append(cur)
    return bands


def band_summary(bands):
    return [{k: b[k] for k in ("top", "bottom", "height", "peak_count", "peak_luma", "center_y")} for b in bands]


def describe(bands):
    return " | ".join(f"{b['top']}-{b['bottom']} luma{b['peak_luma']} n{b['peak_count']}" for b in bands)


class CoreRun:
    """One core process driven by tests/mock_app through the real VASR v2 pipe."""

    def __init__(self, tag: str, mock_env: dict | None = None, config_mut=None, core: Path | None = None,
                 demo: bool = False):
        self.tag = tag
        self.dir = RUN / f"app_{tag}"
        if self.dir.exists():
            H.safe_remove_tree(self.dir)
        self.dir.mkdir(parents=True)
        self.log_path = LOGS / f"{tag}.log"
        self.proc = None
        self.logf = None
        self.inst = None
        self.url = None
        if demo:
            cfg = H.default_config()
            if config_mut:
                config_mut(cfg)
            H.write_json(self.dir / "config.json", cfg)
            try:
                shutil.copytree(ROOT / "assets", self.dir / "assets", dirs_exist_ok=True)
            except Exception:
                pass
            args = [str(core or OBS["_core"]), "--demo", "--config", str(self.dir / "config.json"),
                    "--app-dir", str(self.dir), "--no-hotkeys", "--verbose"]
            env = {k: v for k, v in os.environ.items() if not k.startswith("VEYRASUB_MOCK_")}
            env["VEYRASUB_NO_BROWSER"] = "1"
        else:
            shutil.copytree(HERE / "mock_app", self.dir, dirs_exist_ok=True)
            shutil.copy2(HERE / "mock_worker.py", self.dir / "mock_worker.py")
            # keep the bundled font available so rendering used here matches the shipped default
            try:
                shutil.copytree(ROOT / "assets", self.dir / "assets", dirs_exist_ok=True)
            except Exception:
                pass
            cfg = H.default_config()
            if config_mut:
                config_mut(cfg)
            H.write_json(self.dir / "config.json", cfg)
            mock_path = self.dir / "mock_record.json"
            env = {k: v for k, v in os.environ.items() if not k.startswith("VEYRASUB_MOCK_")}
            env.update({
                "VEYRASUB_MOCK_RECORD": str(mock_path),
                "VEYRASUB_MOCK_CAPTIONS": "off",
                "VEYRASUB_MOCK_LIB": str(self.dir / "mock_worker.py"),
                "VEYRASUB_NO_BROWSER": "1",
            })
            if mock_env:
                env.update({k: str(v) for k, v in mock_env.items()})
            args = [str(core or OBS["_core"]), "--python", str(MOCK_PY), "--app-dir", str(self.dir),
                    "--config", str(self.dir / "config.json"), "--manifest", str(MANIFEST),
                    "--no-hotkeys", "--verbose"]
        self.args = args
        self.env = env
        self.logf = open(self.log_path, "wb")
        self.proc = subprocess.Popen(args, cwd=str(self.dir), stdout=self.logf, stderr=subprocess.STDOUT,
                                     env=env, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))

    # --- lifecycle -------------------------------------------------------------------------
    def wait_ready(self, timeout: float = 30.0):
        t0 = time.time()
        while time.time() - t0 < timeout:
            if self.proc.poll() is not None:
                raise RuntimeError(f"{self.tag}: core 提前退出 rc={self.proc.returncode}: {self.tail()}")
            inst = H.read_json(self.dir / "runtime" / "instance.json")
            if isinstance(inst, dict) and inst.get("settings_url"):
                self.inst = inst
                self.url = str(inst["settings_url"]).rstrip("/") + "/"
                break
            time.sleep(0.05)
        if not self.url:
            raise RuntimeError(f"{self.tag}: 等待 instance.json 超时: {self.tail()}")
        st = self.wait(lambda s: bool((s.get("status") or {}).get("worker")) and
                       "演示" in str(s["status"].get("worker")) or
                       (s.get("status") or {}).get("resources_loaded", 0) >= 4 or
                       "运行中" in str((s.get("status") or {}).get("worker", "")),
                       timeout)
        return st

    def state(self):
        st, js, _t, _h, _e = H.http_json(self.url + "api/state", timeout=3.0)
        return js if isinstance(js, dict) else {}

    def wait(self, pred, timeout: float = 10.0, interval: float = 0.02):
        t0 = time.time()
        last = {}
        while time.time() - t0 < timeout:
            raw = self.state()
            last = raw
            try:
                if raw and pred(raw):
                    return raw
            except Exception:
                pass
            if self.proc.poll() is not None:
                raise RuntimeError(f"{self.tag}: core 退出 rc={self.proc.returncode}: {self.tail()}")
            time.sleep(interval)
        raise RuntimeError(f"{self.tag}: 等待条件超时 {timeout}s；last status={json_brief(last)}")

    def status(self):
        return (self.state().get("status") or {})

    def post_config(self, cfg: dict):
        st, js, text, _h, err = H.http_json(self.url + "api/config", method="POST", payload=cfg, timeout=5.0)
        return st, js, text, err

    def tail(self) -> str:
        try:
            return self.log_path.read_text(encoding="utf-8", errors="replace")[-1500:]
        except Exception:
            return ""

    def quit(self):
        if self.proc is None:
            return None
        if self.proc.poll() is None and self.url:
            try:
                H.http_json(self.url + "api/action", method="POST", payload={"action": "quit"}, timeout=3.0)
            except Exception:
                pass
        try:
            self.proc.wait(timeout=12)
        except Exception:
            try:
                self.proc.kill()
            except Exception:
                pass
        try:
            self.logf.close()
        except Exception:
            pass
        return self.proc.returncode


def json_brief(s: dict) -> str:
    st = s.get("status") if isinstance(s, dict) else s
    if not isinstance(st, dict):
        return str(s)[:300]
    keys = ("worker", "capture", "music_active", "music_current_index", "music_cues_count", "music_title",
            "caption_active", "source_kind")
    return str({k: st.get(k) for k in keys})


def music_hwnd(pid: int) -> int:
    for w in H.enum_windows(pid, visible_only=False):
        if "music" in str(w.get("title", "")).lower():
            return w["hwnd"]
    return 0


def capture(run: CoreRun, tag: str, save: bool = True) -> dict:
    hwnd = music_hwnd(run.proc.pid)
    if not hwnd:
        raise RuntimeError(f"{run.tag}: 找不到 music overlay 窗口")
    info = H.capture_printwindow(hwnd)
    if not info.get("bgra"):
        raise RuntimeError(f"{run.tag}: PrintWindow 失败 {info.get('stats')}")
    info["sha"] = hashlib.sha1(info["bgra"]).hexdigest()[:12]
    info["bands"] = bands_of(info)
    info["shot"] = None
    if save:
        p = SHOTS / f"{tag}.png"
        H.write_png(p, info["w"], info["h"], info["bgra"])
        info["shot"] = str(p)
    return info


def expected_focus_band(bands, neighbor_count_above: int):
    """The focus main line = brightest band; returns (ok, index)."""
    if not bands:
        return None
    vals = [b["peak_luma"] for b in bands]
    i = max(range(len(vals)), key=lambda k: vals[k])
    return i, vals


# ---------------------------------------------------------------------------------------------
# scenarios
# ---------------------------------------------------------------------------------------------
def scenario_hold(core: Path, tag: str, music: str, window: str | None, lyric_lines: int | None = None,
                  music_height: int | None = None, lyrics: str | None = None, expect_index: int = 2):
    def mut(cfg):
        if lyric_lines is not None:
            cfg["regions"]["music"]["lyric_lines"] = lyric_lines
        if music_height is not None:
            cfg["regions"]["music"]["height"] = music_height
    env = {"VEYRASUB_MOCK_MUSIC": music}
    if window:
        env["VEYRASUB_MOCK_MUSIC_WINDOW"] = window
    if lyrics:
        env["VEYRASUB_MOCK_MUSIC_LYRICS"] = lyrics
    run = CoreRun(tag, mock_env=env, config_mut=mut, core=core)
    out = {"tag": tag}
    try:
        run.wait_ready(30)
        st = run.wait(lambda s: (s.get("status") or {}).get("music_active") is True and
                      (s.get("status") or {}).get("music_current_index") == expect_index, 25)
        time.sleep(1.2)
        info = capture(run, tag)
        out.update({"bands": band_summary(info["bands"]), "sha": info["sha"], "shot": info["shot"],
                    "w": info["w"], "h": info["h"], "status": json_brief(st)})
        print(f"[{tag}] shot={info['shot']} sha={info['sha']} bands: {describe(info['bands'])}", flush=True)
        out["run"] = run
        return out
    except Exception:
        run.quit()
        raise


def scenario_n3(core: Path):
    results = {}
    for tag, window in (("n3_wide", "wide"), ("n3_neigh", None)):
        r = scenario_hold(core, tag, "hold:2", window)
        run = r.pop("run")
        try:
            bands = r["bands"]
            add(f"[{tag}] 固定快照 hold:2 可见 3 行（前/焦/下）",
                len(bands) == 4 and bands[0]["peak_luma"] < 160 and bands[1]["peak_luma"] >= 190
                and bands[3]["peak_luma"] < 160,
                f"bands={len(bands)} peaks={[b['peak_luma'] for b in bands]} shot={r['shot']}")
            if len(bands) == 4:
                add(f"[{tag}] 焦点主行居中且为最亮行", abs(bands[1]["center_y"] - 164.4) < 20,
                    f"center_y={bands[1]['center_y']} vs 164.4")
                add(f"[{tag}] 上邻句在焦点上方、下邻句在焦点下方",
                    bands[0]["bottom"] < bands[1]["top"] and bands[3]["top"] > bands[2]["bottom"],
                    f"{bands[0]['bottom']}/{bands[1]['top']} .. {bands[2]['bottom']}/{bands[3]['top']}")
                obs = OBS.setdefault("n3", {})
                obs[tag] = {"bands": bands, "sha": r["sha"]}
            results[tag] = r
        finally:
            run.quit()
    if "n3_wide" in results and "n3_neigh" in results:
        add("[n3] 默认邻窗与宽窗口渲染一致（同内容 hash）",
            results["n3_wide"]["sha"] == results["n3_neigh"]["sha"],
            f"{results['n3_wide']['sha']} vs {results['n3_neigh']['sha']}")
    return results.get("n3_wide")


def scenario_h0(core: Path):
    """hold:0（buffer 以 None 开头）：必须亮 cue0、下方暗 cue1；旧缺陷下是上暗 cue0 / 下亮 cue1 错位。"""
    out = {}
    for tag, window in (("h0_wide", "wide"), ("h0_neigh", None)):
        r = scenario_hold(core, tag, "hold:0", window, expect_index=0)
        run = r.pop("run")
        try:
            bands = r["bands"]
            add(f"[{tag}] hold:0 静止：焦点 cue0 亮+译文在上，下方 1 行暗 cue1（3 带；不再错位成 cue1 亮）",
                len(bands) == 3 and bands[0]["peak_luma"] >= 190 and bands[1]["peak_luma"] >= 140
                and bands[2]["peak_luma"] < 160 and abs(bands[0]["center_y"] - 146.5) <= 3.0
                and bands[0]["top"] >= 125,
                f"bands={len(bands)} peaks={[b['peak_luma'] for b in bands]} rows={[(b['top'], b['bottom']) for b in bands]} shot={r['shot']}")
            out[tag] = r
        finally:
            run.quit()
    if "h0_wide" in out and "h0_neigh" in out:
        add("[h0] hold:0 邻窗与宽窗渲染一致（同 hash）", out["h0_wide"]["sha"] == out["h0_neigh"]["sha"],
            f"{out['h0_wide']['sha']} vs {out['h0_neigh']['sha']}")
    OBS["h0"] = out


def scenario_seek(core: Path):
    """拖动播放进度跨句（同歌同 audio_id，mock `seek:1,4,2,3` 直接跳 current_index）。

    1 -> 4（向前跨 3 句）: Rust 应按新快照直接重建到 cue4 为中心；
    4 -> 2（回跳）: 同样重建；2 -> 3（相邻下一句）: 走 520ms 上滚。
    每个跳转后的静止帧应与该 index 的 hold:N 宽窗基线逐字节同 hash。
    """
    base = {}
    for i in (1, 2, 3, 4):
        r = scenario_hold(core, f"seek_base{i}", f"hold:{i}", "wide", expect_index=i)
        run = r.pop("run")
        base[i] = {"sha": r["sha"], "bands": r["bands"], "shot": r["shot"]}
        run.quit()
        print(f"[seek] baseline hold:{i} sha={r['sha']}", flush=True)
    run = CoreRun("seek_sequence", mock_env={
        "VEYRASUB_MOCK_MUSIC": "seek:1,4,2,3", "VEYRASUB_MOCK_MUSIC_WINDOW": "wide",
        "VEYRASUB_MOCK_MUSIC_SEEK_STEP": "1.7"}, core=core)
    out = {"baselines": base, "steps": {}}
    try:
        run.wait_ready(30)

        def settle(target):
            run.wait(lambda s: (s.get("status") or {}).get("music_active") is True and
                     (s.get("status") or {}).get("music_current_index") == target, 12, 0.02)
            time.sleep(0.62)
            return capture(run, f"seek_{target}", save=True)

        for target in (1, 4, 2):
            info = settle(target)
            ok = info["sha"] == base[target]["sha"]
            add(f"[seek] 拖动跨句 jump→index{target}：静止帧与 hold:{target} 基线同 hash（重建到新中心句）", ok,
                f"sha={info['sha']} baseline={base[target]['sha']} peaks={[b['peak_luma'] for b in info['bands']]} shot={info['shot']}")
            out["steps"][str(target)] = {"sha": info["sha"], "shot": info["shot"], "bands": band_summary(info["bands"])}
        info = settle(3)
        ok = info["sha"] == base[3]["sha"]
        add("[seek] 拖动落到相邻下一句（2→3）：520ms 上滚结束后的静止帧与 hold:3 基线同 hash", ok,
            f"sha={info['sha']} baseline={base[3]['sha']} peaks={[b['peak_luma'] for b in info['bands']]} shot={info['shot']}")
        out["steps"]["3"] = {"sha": info["sha"], "shot": info["shot"], "bands": band_summary(info["bands"])}
        rec = H.read_json(run.dir / "mock_record.json") or {}
        out["record"] = {"music_snapshots_sent": rec.get("music_snapshots_sent")}
        OBS["seek"] = out
    finally:
        run.quit()


def scenario_n1(core: Path):
    r = scenario_hold(core, "n1_wide", "hold:2", "wide", lyric_lines=1)
    run = r.pop("run")
    try:
        bands = r["bands"]
        add("[n1] lyric_lines=1：只显示当前句（主行+次行 2 个行带，无邻句）",
            len(bands) == 2 and bands[0]["peak_luma"] >= 190 and bands[1]["peak_luma"] >= 150,
            f"bands={len(bands)} {[(b['peak_luma']) for b in bands]} shot={r['shot']}")
        OBS["n1"] = r
    finally:
        run.quit()


def scenario_n5(core: Path):
    # 8-cue wide window (VEYRASUB_MOCK_MUSIC_LYRICS=eight), target index 3, N=5, window 1270x520.
    # Ideal buffer: [cue1,cue2,cue3,cue4,cue5,cue6] -> visible 5 = cue1,cue2,cue3*,cue4,cue5 (cue6 hidden).
    r = scenario_hold(core, "n5_wide_h520", "hold:3", "wide", lyric_lines=5, music_height=520,
                      lyrics="eight", expect_index=3)
    run = r.pop("run")
    try:
        bands = r["bands"]
        add("[n5] lyric_lines=5（高 520，8 条宽窗 target=3）：6 个文字行带 = 上2 + 焦点主+次 + 下2；第6条隐藏",
            len(bands) == 6 and bands[2]["peak_luma"] >= 190 and bands[3]["peak_luma"] >= 140
            and all(bands[k]["peak_luma"] < 160 for k in (0, 1, 4, 5)),
            f"bands={len(bands)} {[(b['top'], b['bottom'], b['peak_luma']) for b in bands]} shot={r['shot']}")
        OBS["n5"] = r
    finally:
        run.quit()


def scenario_n7(core: Path):
    # 8-cue wide window, target index 3, N=7: buffer [cue0..cue7] -> visible cue0..cue6, cue7 hidden.
    r = scenario_hold(core, "n7_wide_h520", "hold:3", "wide", lyric_lines=7, music_height=520,
                      lyrics="eight", expect_index=3)
    run = r.pop("run")
    try:
        bands = r["bands"]
        add("[n7] lyric_lines=7（高 520，8 条宽窗 target=3）：上3暗 + 焦点主+次 + 下3暗 = 8 带；第8条隐藏",
            len(bands) == 8 and bands[3]["peak_luma"] >= 190 and bands[4]["peak_luma"] >= 140
            and all(bands[k]["peak_luma"] < 160 for k in (0, 1, 2, 5, 6, 7)),
            f"bands={len(bands)} {[(b['top'], b['bottom'], b['peak_luma']) for b in bands]} shot={r['shot']}")
        OBS["n7"] = r
    finally:
        run.quit()


def scenario_capacity(core: Path):
    """默认音乐区域 1270x300 / 字号 36：N=5、N=7 实际能完整显示几条（真实固定快照，8 条宽窗，target=3）。

    历史：17:08 的 core 368f… 在默认 300 下不做高度适配，N=5 与 N=7 输出同一张图、只显示 5 条。
    17:27:53 的 core ce42… 加入按高度整体缩字（MIN_LYRIC_FIT_SCALE=0.34）后，这里断言：
      N=5 -> 6 带（上2 + 焦点主/次 + 下2）；N=7 -> 8 带（上3 + 焦点主/次 + 下3），全部在 300 高视口内，
      且 N=7 的字行高度明显小于 N=5（确实做了缩放，而不是溢出裁切）。
    """
    out = {}
    sizes = {}
    for n, expect_bands, focus in ((5, 6, 2), (7, 8, 3)):
        tag = f"cap_n{n}_default300"
        r = scenario_hold(core, tag, "hold:3", "wide", lyric_lines=n, lyrics="eight", expect_index=3)
        run = r.pop("run")
        run.quit()
        bands = r["bands"]
        peaks = [b["peak_luma"] for b in bands]
        rowss = [(b["top"], b["bottom"]) for b in bands]
        heights = [b["bottom"] - b["top"] + 1 for b in bands]
        sizes[n] = heights
        print(f"[capacity] N={n} default 1270x300 font36: bands={len(bands)} peaks={peaks} rows={rowss} shot={r['shot']}", flush=True)
        neighbors = [k for k in range(len(bands)) if k not in (focus, focus + 1)]
        above = (expect_bands - 2) // 2
        add(f"[capacity] 默认 1270x300/font36，N={n}：{expect_bands} 个行带全部在视口内（上{above}句全显 + 焦点主/译文 + 下{above}句全显），焦点字高 {heights[focus]}px",
            len(bands) == expect_bands and peaks[focus] >= 190 and peaks[focus + 1] >= 140
            and all(peaks[k] < 160 for k in neighbors)
            and bands[0]["top"] >= 40 and bands[-1]["bottom"] <= 290,
            f"bands={len(bands)} peaks={peaks} rows={rowss} shot={r['shot']}")
        out[str(n)] = r
    if 5 in sizes and 7 in sizes:
        add("[capacity] N=7 相对 N=5 确实缩小字号（焦点行高 / 邻句行高均更小；不是溢出裁切）",
            sizes[7][3] < sizes[5][2] and sizes[7][0] < sizes[5][0],
            f"N5 heights={sizes[5]} N7 heights={sizes[7]}")
    OBS["capacity"] = out


def _demo_static_pattern(idx: int, bands) -> bool:
    """Resting-frame row-band pattern for one --demo music stage (default N=3, 1270x300)."""
    if idx == -1:  # intro：只有 focus 主行 + 译文（2 带）
        return (len(bands) == 2 and bands[0]["peak_luma"] >= 190
                and bands[1]["peak_luma"] >= 140 and abs(bands[0]["center_y"] - 146.5) <= 3.0)
    if idx == 0:  # [0,1]：焦点 cue0 亮+译文，下方 cue1 暗（3 带）
        return (len(bands) == 3 and bands[0]["peak_luma"] >= 190 and bands[1]["peak_luma"] >= 140
                and bands[2]["peak_luma"] < 160 and abs(bands[0]["center_y"] - 146.5) <= 3.0)
    if idx in (1, 2):  # 3 条：上暗 / 焦点亮+译文 / 下暗（4 带）
        return (len(bands) == 4 and bands[0]["peak_luma"] < 160 and bands[1]["peak_luma"] >= 190
                and bands[2]["peak_luma"] >= 140 and bands[3]["peak_luma"] < 160
                and abs(bands[1]["center_y"] - 146.5) <= 3.0)
    if idx == 3:  # [2,3]：上方 cue2 暗，焦点 cue3 亮+译文（3 带）
        return (len(bands) == 3 and bands[0]["peak_luma"] < 160 and bands[1]["peak_luma"] >= 190
                and bands[2]["peak_luma"] >= 140 and abs(bands[1]["center_y"] - 146.5) <= 3.0)
    return False


def scenario_demo(core: Path):
    """默认 --demo：连续抓帧，直到每个 stage 的静止图案都至少出现一次（不依赖固定延迟）。"""
    run = CoreRun("demo_default", demo=True, core=core)
    out = {"stages": {}, "frames_total": 0, "seen": []}
    try:
        run.wait_ready(20)
        stages = {}
        seen = set()
        t0 = time.time()
        while time.time() - t0 < 38 and len(stages) < 5:
            st = run.status()
            idx_before = st.get("music_current_index") if st.get("music_active") else None
            info = capture(run, "demo_tmp", save=False)
            st_after = run.status()
            idx_after = st_after.get("music_current_index") if st_after.get("music_active") else None
            out["frames_total"] += 1
            for cand in (idx_before, idx_after):
                if cand is not None:
                    seen.add(cand)
                    if cand not in stages and _demo_static_pattern(cand, info["bands"]):
                        p = SHOTS / f"demo_stage{cand}.png"
                        H.write_png(p, info["w"], info["h"], info["bgra"])
                        stages[cand] = {"bands": band_summary(info["bands"]), "sha": info["sha"],
                                        "shot": str(p), "t": round(time.time() - t0, 2)}
                        print(f"[demo] stage {cand} static captured t={stages[cand]['t']}s shot={p} "
                              f"sha={info['sha']} bands: {describe(info['bands'])}", flush=True)
            time.sleep(0.005)
        out["stages"] = {str(k): v for k, v in stages.items()}
        out["seen"] = sorted(seen)
        missing = sorted(set((-1, 0, 1, 2, 3)) - set(stages))
        add("[demo] 默认 demo（N=3）五个阶段都捕捉到正确静止渲染：intro 1 行 / index0 2 行 / index1、2 各 3 行 / index3 2 行",
            not missing, f"captured={sorted(stages)} missing={missing} frames={out['frames_total']} seen={out['seen']}")
        OBS["demo"] = out
    finally:
        run.quit()


def scenario_roll(core: Path):
    """mock auto:1.8 + 宽窗：状态从 index0 -> 1 时立刻连拍，捕捉滚动中帧与滚动后静止帧。"""
    run = CoreRun("auto_roll", mock_env={"VEYRASUB_MOCK_MUSIC": "auto:1.8", "VEYRASUB_MOCK_MUSIC_WINDOW": "wide"},
                  core=core)
    out = {"frames": []}
    try:
        run.wait_ready(30)
        run.wait(lambda s: (s.get("status") or {}).get("music_active") is True and
                 (s.get("status") or {}).get("music_current_index") == 0, 25)
        # 等 state 变到 1（每次 transition 1.8s 左右）
        t0 = time.time()
        last_idx = 0
        while time.time() - t0 < 8:
            st = run.status()
            idx = st.get("music_current_index")
            if st.get("music_active") and idx == 1:
                break
            time.sleep(0.015)
        t_hit = time.time()
        frames = []
        i = 0
        while time.time() - t_hit < 1.6:
            t = time.time() - t_hit
            info = capture(run, f"roll_{i:02d}", save=True)
            st = run.status()
            frames.append({"i": i, "t": round(t, 3), "sha": info["sha"], "shot": info["shot"],
                           "bands": band_summary(info["bands"]), "idx": st.get("music_current_index")})
            print(f"[roll] f{i:02d} t={t:.2f}s idx={st.get('music_current_index')} sha={info['sha']} {describe(info['bands'])}",
                  flush=True)
            i += 1
        out["frames"] = frames
        mid = [f for f in frames if f["idx"] == 1 and f["t"] < 0.45]
        late = [f for f in frames if f["idx"] == 1 and f["t"] > 0.62]
        if late:
            final_sha = late[-1]["sha"]
            rolling_hashes = sorted({f["sha"] for f in mid if f["sha"] != final_sha})
            add("[roll] 520ms 滚动：index 切换后 0.45s 内至少捕捉到 1 个与滚动后静止帧不同的中间帧",
                len(rolling_hashes) >= 1, f"mid={[(f['t'], f['sha']) for f in mid]} final={final_sha}")
            stable_hashes = sorted({f["sha"] for f in late})
            add("[roll] 滚动后静止帧一致（>=2 帧同 hash / 或单帧 4 行带）", len(stable_hashes) == 1,
                f"late={[(f['t'], f['sha']) for f in late]}")
            lb = late[-1]["bands"]
            add("[roll] 滚动结束后 index1 静止显示 3 行（prev/index0 暗、当前 index1 亮、next index2 暗）",
                len(lb) == 4 and lb[1]["peak_luma"] >= 190 and lb[0]["peak_luma"] < 160 and lb[3]["peak_luma"] < 160,
                f"bands={len(lb)} peaks={[b['peak_luma'] for b in lb]}")
            out["final_sha"] = final_sha
        else:
            add("[roll] 捕捉到滚动后静止帧", False, f"frames={[(f['t'], f['idx']) for f in frames]}")
        OBS["roll"] = out
    finally:
        run.quit()


def scenario_wrap(core: Path):
    """长歌词：主行折行（多行），静止两帧同 hash（无跑马灯）。"""
    r = scenario_hold(core, "long_wrap", "hold:2", "wide", lyrics="long")
    run = r.pop("run")
    try:
        info1 = capture(run, "long_wrap_a", save=False)
        time.sleep(0.45)
        info2 = capture(run, "long_wrap_b", save=True)
        b1 = info1["bands"]
        b2 = info2["bands"]
        add("[wrap] 长歌词静止 0.45s 两帧完全一致（无水平跑马灯/动画）", info1["sha"] == info2["sha"],
            f"{info1['sha']} vs {info2['sha']}")
        bright_main = [b for b in b2 if b["peak_luma"] >= 190]
        add("[wrap] 长歌词折行：焦点主行占 2 个连续亮行带（单行时只有 1 个）",
            len(bright_main) == 2 and bright_main[1]["top"] - bright_main[0]["top"] <= 60,
            f"bands={len(b2)} peaks={[b['peak_luma'] for b in b2]} rows={[(b['top'], b['bottom']) for b in b2]} shot={info2['shot']}")
        add("[wrap] 上下邻句虽折行仍各有文字带（窗口 300px 固定高，邻句折行部分会被视口裁剪，属窗口高度边界）",
            len(b2) >= 7, f"bands={len(b2)} rows={[(b['top'], b['bottom']) for b in b2]}")
        OBS["wrap"] = {"a": {"sha": info1["sha"], "bands": band_summary(b1)},
                       "b": {"sha": info2["sha"], "bands": band_summary(b2), "shot": info2["shot"]}}
    finally:
        run.quit()


def scenario_config(core: Path):
    """lyric_lines 的 API 边界：0→默认 3；-1 / 字符串→400 且旧配置保留；99→夹到 7。"""
    run = CoreRun("cfg_boundary", mock_env={"VEYRASUB_MOCK_MUSIC": "hold:2", "VEYRASUB_MOCK_MUSIC_WINDOW": "wide"},
                  core=core)
    try:
        run.wait_ready(30)
        run.wait(lambda s: (s.get("status") or {}).get("music_active") is True, 25)
        st0 = run.state()
        cfg = st0.get("config")
        add("[cfg] /api/state.config 暴露 regions.music.lyric_lines（默认 3）",
            isinstance(cfg, dict) and cfg.get("regions", {}).get("music", {}).get("lyric_lines") == 3,
            (cfg.get("regions", {}).get("music", {}) if isinstance(cfg, dict) else None))
        if not isinstance(cfg, dict):
            return
        base = json.loads(json.dumps(cfg))

        def set_lines(v):
            c = json.loads(json.dumps(base))
            c["regions"]["music"]["lyric_lines"] = v
            return run.post_config(c)

        st, js, _text, err = set_lines(0)
        got = (js or {}).get("config", {}).get("regions", {}).get("music", {}).get("lyric_lines") if isinstance(js, dict) else None
        add("[cfg] lyric_lines=0 清洗为默认 3（200）", st == 200 and got == 3, f"http={st} got={got} err={err}")
        # use the cleaned config (3) as the new base
        st, s2 = H.http_json(run.url + "api/state", timeout=3)[:2]
        if isinstance(s2, dict) and isinstance(s2.get("config"), dict):
            base = s2["config"]
        st, js, _t, err = set_lines(-1)
        s3 = run.state().get("config", {})
        kept = s3.get("regions", {}).get("music", {}).get("lyric_lines")
        add("[cfg] lyric_lines=-1 返回 400 且旧配置保留", st == 400 and kept == 3, f"http={st} kept={kept} body={str(js)[:160]}")
        st, js, _t, err = set_lines("3")
        kept = run.state().get("config", {}).get("regions", {}).get("music", {}).get("lyric_lines")
        add("[cfg] lyric_lines='3'（字符串）返回 400 且旧配置保留", st == 400 and kept == 3, f"http={st} kept={kept} body={str(js)[:160]}")
        st, js, _t, err = set_lines(99)
        got = (js or {}).get("config", {}).get("regions", {}).get("music", {}).get("lyric_lines") if isinstance(js, dict) else None
        add("[cfg] lyric_lines=99 夹到 7（200）", st == 200 and got == 7, f"http={st} got={got}")
        st, js, _t, err = set_lines(3)
        add("[cfg] lyric_lines 恢复 3（200）", st == 200, f"http={st}")
    finally:
        run.quit()


def main():
    ap = argparse.ArgumentParser(description="VeyraSub 0.6.1 lyric-slot acceptance (targeted, real rendering)")
    ap.add_argument("--core-source", default=None, help="core exe to test (default: newer of target/release and bin)")
    ap.add_argument("--only", default="", help="comma-separated scenario names for debugging")
    args = ap.parse_args()
    H.enable_dpi_awareness()
    for d in (RUN, SHOTS, LOGS, REPORTS):
        d.mkdir(parents=True, exist_ok=True)
    core = prepare_core(Path(args.core_source) if args.core_source else None)
    OBS["_core"] = str(core)
    only = {x.strip() for x in args.only.split(",") if x.strip()}
    try:
        if not only or "n3" in only:
            scenario_n3(core)
        if not only or "h0" in only:
            scenario_h0(core)
        if not only or "seek" in only:
            scenario_seek(core)
        if not only or "n1" in only:
            scenario_n1(core)
        if not only or "n5" in only:
            scenario_n5(core)
        if not only or "n7" in only:
            scenario_n7(core)
        if not only or "capacity" in only:
            scenario_capacity(core)
        if not only or "demo" in only:
            scenario_demo(core)
        if not only or "roll" in only:
            scenario_roll(core)
        if not only or "wrap" in only:
            scenario_wrap(core)
        if not only or "cfg" in only:
            scenario_config(core)
    except Exception as exc:  # keep the report + print the trace with context
        import traceback
        traceback.print_exc()
        add("qa061 script completed without exception", False, repr(exc))
    passed = sum(1 for c in CHECKS if c["ok"])
    failed = sum(1 for c in CHECKS if not c["ok"])
    report = {"generated": time.strftime("%Y-%m-%d %H:%M:%S"), "python": sys.version.split()[0],
              "exe": OBS.get("core", {}), "checks": CHECKS, "passed": passed, "failed": failed,
              "observations": {k: v for k, v in OBS.items() if k != "_core"}}
    out = REPORTS / "qa061_roll_report.json"
    H.write_json(out, report)
    print(f"\nresult: passed={passed} failed={failed} report={out}")
    for c in CHECKS:
        if not c["ok"]:
            print("  FAILED:", c["name"], "::", c["detail"])
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
