#!/usr/bin/env python3
"""Protocol-level smoke test for VeyraSub's VASR v2 link.

Two parts, both pure Python (no Rust executable needed):

A. Mock self-test -- starts tests/mock_worker.py, sends RESET / CONFIG / AUDIO
   frames, checks credit refunds, caption/clear events, the mock_app
   ``python -m gamesub ... veyra-worker`` entry point, and that malformed
   CONFIG / AUDIO payloads are rejected with exit code 2.

B. Real runtime -- starts the staged GameSub worker
   ``runtime\\python.exe -m gamesub --resources <manifest> --language zh-Hans
   veyra-worker``, waits for ready/resource_status (loaded=4, loading=0,
   issues=[]: radio, music, npc and police_unified), streams 48000 Hz / 2 ch /
   f32le PCM stamped with Windows QPC microseconds, checks every credit comes
   back, then sends QUIT and checks a clean exit.

Run:  python tests/protocol_smoke.py            (mock + real)
      python tests/protocol_smoke.py --mock-only
      python tests/protocol_smoke.py --real-only
Exit code 0 = all executed checks passed (a missing runtime is reported as
SKIP, not a pass); 1 = a check failed; 2 = --require-real and real was skipped.
"""

from __future__ import annotations

import argparse
import array
import ctypes
import json
import math
import os
import queue
import shutil
import struct
import subprocess
import sys
import threading
import time
from datetime import datetime
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TESTS = Path(__file__).resolve().parent
QA = ROOT / ".cache" / "qa"
WORK = QA / "protocol_smoke"

# 0.2.1: police dispatch captions are enabled through the `police_unified`
# resource (ready.channels carries resource ids; a caption's source_kind is
# "police" for police lines, including stacked ones normalized from "mixed").
ALLOWED_RESOURCE_IDS = ("radio", "music", "npc", "police_unified")
EXPECTED_ENABLED = ["music", "npc", "police_unified", "radio"]
EXPECTED_CHANNELS = {"radio", "music", "npc", "police_unified"}
# Mirrors src/manifest.rs PATH_FIELDS.  Only those fields are absolutized;
# `config` only when it is a string (an inline object is kept as-is).
PATH_FIELDS = (
    "database",
    "index",
    "conversations",
    "track_index",
    "templates",
    "spectral_templates",
    "police_metadata",
    "references",
    "police_reset_audio",
    "mission_lyrics",
    "config",
    "subtitles",
)

MAGIC = 0x52534156
HEADER = struct.Struct("<IIQqII")
CONFIG, RESET, AUDIO, QUIT, GAP = 1, 2, 3, 4, 5
SAMPLE_RATE, CHANNELS, MASK = 48000, 2, 3
QPC_FREQ = None


def qpc_now_us() -> int:
    """Windows QueryPerformanceCounter in microseconds (ctypes, no shortcuts)."""
    global QPC_FREQ
    if os.name == "nt":
        k32 = ctypes.windll.kernel32
        k32.QueryPerformanceCounter.argtypes = [ctypes.POINTER(ctypes.c_int64)]
        k32.QueryPerformanceCounter.restype = ctypes.c_int
        k32.QueryPerformanceFrequency.argtypes = [ctypes.POINTER(ctypes.c_int64)]
        k32.QueryPerformanceFrequency.restype = ctypes.c_int
        if QPC_FREQ is None:
            f = ctypes.c_int64()
            if not k32.QueryPerformanceFrequency(ctypes.byref(f)) or f.value <= 0:
                raise OSError("QueryPerformanceFrequency failed")
            QPC_FREQ = f.value
        c = ctypes.c_int64()
        if not k32.QueryPerformanceCounter(ctypes.byref(c)):
            raise OSError("QueryPerformanceCounter failed")
        return (c.value * 1_000_000) // QPC_FREQ
    return time.monotonic_ns() // 1000


def frame(kind: int, epoch: int, playout_us: int, payload: bytes = b"") -> bytes:
    return HEADER.pack(MAGIC, kind, epoch, playout_us, len(payload), 0) + payload


def config_payload() -> bytes:
    return json.dumps(
        {
            "protocol": 2,
            "sample_rate": SAMPLE_RATE,
            "channels": CHANNELS,
            "channel_mask": MASK,
            "sample_format": "f32le",
            "offset_ms": 0,
            "media_stereo_filter": True,
            "npc_mode": "precision",
            "radio_label": "电台",
            "podcast_label": "播客",
        },
        ensure_ascii=False,
    ).encode("utf-8")


def audio_chunk(frames: int, start_frame: int, sine: bool = True) -> bytes:
    """Interleaved f32le stereo PCM; a quiet 440 Hz tone or digital silence."""
    a = array.array("f")
    for i in range(frames):
        if sine:
            v = 0.05 * math.sin(2.0 * math.pi * 440.0 * (start_frame + i) / SAMPLE_RATE)
        else:
            v = 0.0
        a.append(v)
        a.append(v)
    if sys.byteorder != "little":
        a.byteswap()
    return a.tobytes()


class WorkerProc:
    """Subprocess wrapper with an asynchronously collected NDJSON event list."""

    def __init__(self, cmd, cwd, env=None, name="worker", stderr_path=None):
        self.name = name
        self.cmd = [str(c) for c in cmd]
        self.stdout_lines = []
        self.events = []
        self.non_json = []
        self.stderr_text = ""
        self.cv = threading.Condition()
        self.proc = subprocess.Popen(
            self.cmd,
            cwd=str(cwd),
            env=env,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            bufsize=0,
        )
        self._threads = []
        t = threading.Thread(target=self._read_stdout, daemon=True)
        t.start()
        self._threads.append(t)
        t = threading.Thread(target=self._read_stderr, args=(stderr_path,), daemon=True)
        t.start()
        self._threads.append(t)

    def _read_stdout(self):
        stream = self.proc.stdout
        try:
            for raw in iter(stream.readline, b""):
                text = raw.decode("utf-8", "replace").strip()
                if not text:
                    continue
                now = time.monotonic()
                with self.cv:
                    self.stdout_lines.append(text)
                    try:
                        parsed = json.loads(text)
                    except ValueError:
                        self.non_json.append(text)
                        parsed = None
                    if isinstance(parsed, dict):
                        parsed["_recv_mono"] = now
                        self.events.append(parsed)
                    self.cv.notify_all()
        except (OSError, ValueError):
            pass
        finally:
            with self.cv:
                self.cv.notify_all()

    def _read_stderr(self, stderr_path):
        try:
            data = self.proc.stderr.read()
            self.stderr_text = data.decode("utf-8", "replace")
            if stderr_path:
                Path(stderr_path).write_text(self.stderr_text, encoding="utf-8")
        except OSError:
            pass

    # -- sending --------------------------------------------------------
    def send(self, data: bytes):
        self.proc.stdin.write(data)
        self.proc.stdin.flush()

    def send_frame(self, kind: int, epoch: int, playout_us: int = 0, payload: bytes = b""):
        self.send(frame(kind, epoch, playout_us, payload))

    def send_config(self, epoch: int, payload: bytes | None = None):
        self.send_frame(RESET, epoch, 0)
        self.send_frame(CONFIG, epoch, 0, config_payload() if payload is None else payload)

    # -- receiving ------------------------------------------------------
    def mark(self) -> int:
        with self.cv:
            return len(self.events)

    def wait_event(self, predicate, timeout: float, after: int = 0):
        """Return the first event at index >= after matching predicate."""
        deadline = time.monotonic() + timeout
        with self.cv:
            while True:
                for ev in self.events[after:]:
                    if predicate(ev):
                        return ev
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    return None
                self.cv.wait(min(remaining, 0.25))

    def wait_until(self, predicate, timeout: float) -> bool:
        deadline = time.monotonic() + timeout
        with self.cv:
            while not predicate(self):
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    return False
                self.cv.wait(min(remaining, 0.25))
            return True

    # -- teardown -------------------------------------------------------
    def kill(self):
        try:
            if self.proc.poll() is None:
                self.proc.kill()
        except OSError:
            pass
        try:
            self.proc.wait(timeout=5)
        except Exception:
            pass
        for stream in (self.proc.stdin, self.proc.stdout, self.proc.stderr):
            try:
                stream.close()
            except Exception:
                pass


class Checks:
    def __init__(self, section: str):
        self.section = section
        self.items = []

    def add(self, name: str, ok: bool, detail=""):
        self.items.append({"name": name, "ok": bool(ok), "detail": str(detail)[:600]})
        print(("  PASS  " if ok else "  FAIL  ") + f"[{self.section}] {name}" + (f" :: {detail}" if detail and not ok else ""))
        return bool(ok)

    def skip(self, name: str, reason: str):
        self.items.append({"name": name, "ok": None, "detail": reason[:600]})
        print(f"  SKIP  [{self.section}] {name} :: {reason}")


# --------------------------------------------------------------------------
# A. mock self-test
# --------------------------------------------------------------------------

def mock_selftest(checks: Checks):
    mock_py = TESTS / "mock_worker.py"
    tmp = WORK / "mock"
    if tmp.exists():
        shutil.rmtree(tmp, ignore_errors=True)
    tmp.mkdir(parents=True, exist_ok=True)
    record = tmp / "record.json"
    log = tmp / "mock.log"
    env = dict(os.environ)
    env.update({"PYTHONUTF8": "1", "PYTHONIOENCODING": "utf-8", "PYTHONUNBUFFERED": "1"})
    w = WorkerProc(
        [sys.executable, str(mock_py), "--record", str(record), "--captions", "auto:0.9",
         "--event-key", "event", "--log", str(log)],
        cwd=tmp,
        env=env,
        name="mock_worker",
    )
    frames_ok = True
    try:
        ready = w.wait_event(lambda e: e.get("event") == "ready", 10)
        checks.add("mock: ready event", ready is not None, ready)
        checks.add(
            "mock: ready channels radio/music/npc/police_unified",
            bool(ready) and set(ready.get("channels") or []) == EXPECTED_CHANNELS,
            ready.get("channels") if ready else None,
        )
        status = w.wait_event(
            lambda e: e.get("event") == "resource_status" and e.get("loaded") == 4, 10
        )
        checks.add(
            "mock: resource_status loaded=4 loading=0 issues=[]",
            bool(status) and status.get("loading") == 0 and status.get("issues") == [],
            status,
        )

        w.send_config(epoch=1)
        chunk_frames = SAMPLE_RATE // 50  # 20 ms
        sent_bytes = 0
        base = qpc_now_us() - 100_000
        for i in range(12):
            payload = audio_chunk(chunk_frames, i * chunk_frames)
            sent_bytes += len(payload)
            w.send_frame(AUDIO, 1, base + i * 20_000, payload)
            time.sleep(0.003)

        # credit: exactly one refund per audio frame, total equals bytes sent
        got = w.wait_until(
            lambda p: sum(e.get("bytes", 0) for e in p.events if e.get("event") == "credit") >= sent_bytes,
            10,
        )
        credits = [e for e in w.events if e.get("event") == "credit"]
        checks.add("mock: credit returned for every AUDIO frame", got and len(credits) == 12, f"credits={len(credits)} bytes_sent={sent_bytes}")
        checks.add(
            "mock: credit byte total equals audio bytes",
            sum(e.get("bytes", 0) for e in credits) == sent_bytes,
            f"credits={sum(e.get('bytes', 0) for e in credits)} sent={sent_bytes}",
        )

        # caption events: first translated radio, then a no-translation channel
        cap1 = w.wait_event(lambda e: e.get("event") == "caption" and e.get("channels"), 10)
        ok_cap = False
        if cap1:
            ch = cap1["channels"][0]
            ok_cap = (
                cap1.get("source_kind") == "radio"
                and ch.get("source_text")
                and ch.get("translated_text")
                and isinstance(cap1.get("valid_until_us"), int)
                and cap1["valid_until_us"] > qpc_now_us() - 5_000_000
            )
        checks.add("mock: caption with channels + valid_until_us (radio, translated)", ok_cap, cap1)
        cap_nozh = w.wait_event(
            lambda e: e.get("event") == "caption" and e.get("channels")
            and e["channels"][0].get("translated_text") == "",
            10,
        )
        checks.add(
            "mock: no-translation caption (translated_text empty, top-level fallback = source)",
            bool(cap_nozh) and bool(cap_nozh.get("channels")),
            cap_nozh.get("source_kind") if cap_nozh else None,
        )
        # wait for the clear emitted after the music caption
        clear = w.wait_event(
            lambda e: e.get("event") == "caption" and not e.get("source") and e.get("valid_until_us") is None,
            15,
        )
        checks.add("mock: clear caption event", clear is not None, clear.get("reason") if clear else None)

        w.send_frame(QUIT, 0, 0)
        try:
            rc = w.proc.wait(timeout=8)
        except subprocess.TimeoutExpired:
            rc = None
        checks.add("mock: exit 0 after QUIT", rc == 0, f"rc={rc}")
        rec = json.loads(record.read_text(encoding="utf-8"))
        r = rec["received"]
        checks.add(
            "mock: record counts reset=1 config=1 audio=12 quit=1",
            r["reset"] == 1 and r["config"] == 1 and r["audio"] == 12 and r["quit"] == 1,
            r,
        )
        checks.add(
            "mock: record last_format 48000/2/mask 3",
            rec.get("last_format")
            == {"sample_rate": 48000, "channels": 2, "channel_mask": 3, "bytes_per_frame": 8},
            rec.get("last_format"),
        )
        checks.add("mock: record has no protocol errors", rec.get("protocol_errors") == [], rec.get("protocol_errors"))
        checks.add(
            "mock: record audio/credit totals match",
            rec.get("audio_bytes") == sent_bytes and rec.get("credit_sent_bytes") == sent_bytes,
            f"audio={rec.get('audio_bytes')} credit={rec.get('credit_sent_bytes')}",
        )
        checks.add(
            "mock: record captured captions (radio + no-zh)",
            any(c.get("name") == "radio" for c in rec.get("captions_sent", [])),
            [c.get("name") for c in rec.get("captions_sent", [])],
        )
    finally:
        w.kill()
    checks.add("mock selftest: no non-JSON stdout lines", w.non_json == [], w.non_json[:3])

    # --- invalid CONFIG is rejected with exit 2 -------------------------
    for label, bad_cfg in (
        ("mask bits != channels", {"protocol": 2, "sample_rate": 48000, "channels": 2, "channel_mask": 7, "sample_format": "f32le"}),
        ("sample_format not f32le", {"protocol": 2, "sample_rate": 48000, "channels": 2, "channel_mask": 3, "sample_format": "s16le"}),
        ("channels out of range", {"protocol": 2, "sample_rate": 48000, "channels": 9, "channel_mask": 0x1FF, "sample_format": "f32le"}),
        ("protocol != 2", {"protocol": 1, "sample_rate": 48000, "channels": 2, "channel_mask": 3, "sample_format": "f32le"}),
    ):
        rec = tmp / ("badcfg_" + label.replace(" ", "_") + ".json")
        bw = WorkerProc(
            [sys.executable, str(mock_py), "--record", str(rec), "--captions", "off"], cwd=tmp, env=env, name="mock_badcfg"
        )
        try:
            bw.wait_event(lambda e: e.get("event") == "ready", 5)
            bw.send_config(1, json.dumps(bad_cfg).encode("utf-8"))
            try:
                brc = bw.proc.wait(timeout=6)
            except subprocess.TimeoutExpired:
                brc = None
            brec = json.loads(rec.read_text(encoding="utf-8")) if rec.exists() else {}
            checks.add(
                f"mock rejects invalid CONFIG ({label}) with exit 2",
                brc == 2 and bool(brec.get("protocol_errors")),
                f"rc={brc} errors={brec.get('protocol_errors')}",
            )
        finally:
            bw.kill()

    # --- AUDIO payload not divisible by 4*channels ----------------------
    rec = tmp / "bad_audio.json"
    bw = WorkerProc(
        [sys.executable, str(mock_py), "--record", str(rec), "--captions", "off"], cwd=tmp, env=env, name="mock_badaudio"
    )
    try:
        bw.wait_event(lambda e: e.get("event") == "ready", 5)
        bw.send_config(1)
        bw.send_frame(AUDIO, 1, qpc_now_us(), b"\x00" * 12)  # 12 bytes = 3 f32 samples, 2ch f32 needs multiple of 8
        try:
            brc = bw.proc.wait(timeout=6)
        except subprocess.TimeoutExpired:
            brc = None
        brec = json.loads(rec.read_text(encoding="utf-8")) if rec.exists() else {}
        checks.add(
            "mock rejects AUDIO not divisible by 4*channels with exit 2",
            brc == 2 and any("divisible" in e for e in brec.get("protocol_errors", [])),
            f"rc={brc} errors={brec.get('protocol_errors')}",
        )
    finally:
        bw.kill()

    # --- `python -m gamesub ... veyra-worker` (the exact Rust command) ---
    # The embedded runtime is isolated (python312._pth), so `-m gamesub` there always
    # resolves runtime/app/gamesub no matter the cwd.  When protocol_smoke itself runs
    # under that runtime, use a non-isolated system Python for this check so the copied
    # mock package in cwd wins (e2e_test.py always launches the mock through system Python).
    def pick_mock_app_python():
        runtime_dir = (ROOT / "runtime").resolve()
        candidates = [sys.executable, shutil.which("python"), shutil.which("python3"), shutil.which("py")]
        seen = set()
        for cand in candidates:
            if not cand:
                continue
            key = str(cand).lower()
            if key in seen:
                continue
            seen.add(key)
            try:
                probe = subprocess.run(
                    [cand, "-c", "import sys; print(sys.executable)"],
                    capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=20,
                )
            except Exception:  # noqa: BLE001
                continue
            inner_text = (probe.stdout or "").strip()
            if probe.returncode != 0 or not inner_text:
                continue
            try:
                inner = Path(inner_text).resolve()
            except OSError:
                continue
            if inner == runtime_dir or runtime_dir in inner.parents:
                continue
            return cand, str(inner)
        return None, None

    app = WORK / "mock_app"
    if app.exists():
        shutil.rmtree(app, ignore_errors=True)
    shutil.copytree(TESTS / "mock_app", app)
    shutil.copy2(mock_py, app / "mock_worker.py")
    rec = app / "runtime" / "mock_record.json"
    rec.parent.mkdir(parents=True, exist_ok=True)
    env2 = dict(env)
    env2.update(
        {
            "VEYRASUB_MOCK_RECORD": str(rec),
            "VEYRASUB_MOCK_CAPTIONS": "auto:0.9",
            "VEYRASUB_MOCK_LIB": str(app / "mock_worker.py"),
        }
    )
    app_python, app_python_inner = pick_mock_app_python()
    if app_python is None:
        checks.skip(
            "mock_app: python -m gamesub ... veyra-worker emits ready",
            "no non-isolated Python available (embedded runtime ignores cwd for -m gamesub); rerun with system python",
        )
    else:
        checks.add(
            "mock_app: runner for `-m gamesub` is a non-isolated Python (cwd mock package wins)",
            True, f"{app_python} -> {app_python_inner}",
        )
        mw = WorkerProc(
            [app_python, "-m", "gamesub", "--resources", "ignored-manifest.json", "--language", "zh-Hans", "veyra-worker"],
            cwd=app,
            env=env2,
            name="mock_app",
        )
        try:
            mr = mw.wait_event(lambda e: e.get("event") == "ready", 10)
            checks.add("mock_app: python -m gamesub ... veyra-worker emits ready", mr is not None, mr)
            checks.add(
                "mock_app: ready channels are radio/music/npc/police_unified",
                bool(mr) and set(mr.get("channels") or []) == EXPECTED_CHANNELS,
                mr.get("channels") if mr else None,
            )
            ms = mw.wait_event(lambda e: e.get("event") == "resource_status", 10)
            checks.add("mock_app: resource_status loaded=4", bool(ms) and ms.get("loaded") == 4, ms)
            mc = mw.wait_event(lambda e: e.get("event") == "caption" and e.get("channels"), 10)
            checks.add("mock_app: caption event received", mc is not None, mc.get("source_kind") if mc else None)
            try:
                mw.send_frame(QUIT, 0)
            except OSError as exc:
                checks.add("mock_app: QUIT frame accepted", False, repr(exc))
            try:
                mrc = mw.proc.wait(timeout=8)
            except subprocess.TimeoutExpired:
                mrc = None
            checks.add("mock_app: exit 0 after QUIT", mrc == 0, f"rc={mrc}")
            if rec.exists():
                mrec = json.loads(rec.read_text(encoding="utf-8"))
                checks.add(
                    "mock_app: record written to <app>/runtime/mock_record.json",
                    mrec.get("received", {}).get("quit") == 1,
                    mrec.get("exit_reason"),
                )
            else:
                checks.add("mock_app: record written to <app>/runtime/mock_record.json", False, "missing " + str(rec))
        finally:
            mw.kill()

    # --- 0.2.1 police caption hold scenarios (single + stacked/mixed) ---
    # `hold:police` emits one police line (source_kind "police").
    # `hold:police_stack` emits the upstream stacked shape: top-level
    # source_kind "mixed" with two channels that are both source_kind
    # "police" and newline-joined text.
    for scen, top_kind, n_chan, needle in (
        ("police", "police", 1, "这里是自由城警察局"),
        ("police_stack", "mixed", 2, "嫌疑人已徒步逃向码头方向"),
    ):
        rec = tmp / f"hold_{scen}.json"
        hw = WorkerProc(
            [sys.executable, str(mock_py), "--record", str(rec), "--captions", f"hold:{scen}"],
            cwd=tmp,
            env=env,
            name=f"mock_hold_{scen}",
        )
        try:
            hr = hw.wait_event(lambda e: e.get("event") == "ready", 10)
            hc = hw.wait_event(lambda e: e.get("event") == "caption" and e.get("channels"), 10)
            chans = (hc or {}).get("channels") or []
            hok = (
                bool(hr)
                and bool(hc)
                and hc.get("source_kind") == top_kind
                and len(chans) == n_chan
                and all(c.get("channel") == "police" and c.get("source_kind") == "police" for c in chans)
                and needle in (hc.get("translation") or "")
                and isinstance(hc.get("valid_until_us"), int)
                and hc["valid_until_us"] > qpc_now_us() + 3_000_000
            )
            checks.add(
                f"mock hold:{scen}: source_kind={top_kind}, {n_chan} police channel(s), translated, long valid_until_us",
                hok,
                {
                    "source_kind": (hc or {}).get("source_kind"),
                    "channels": [(c.get("channel"), c.get("source_kind")) for c in chans],
                    "translation": (hc or {}).get("translation"),
                },
            )
            if scen == "police_stack":
                checks.add(
                    "mock hold:police_stack: top-level mixed, newline-joined translation, all channels police",
                    bool(hc)
                    and hc.get("source_kind") == "mixed"
                    and "\n" in (hc.get("translation") or "")
                    and all(c.get("source_kind") == "police" for c in chans),
                    (hc or {}).get("translation"),
                )
            hw.send_frame(QUIT, 0, 0)
            try:
                hrc = hw.proc.wait(timeout=8)
            except subprocess.TimeoutExpired:
                hrc = None
            hrec = json.loads(rec.read_text(encoding="utf-8")) if rec.exists() else {}
            checks.add(
                f"mock hold:{scen}: exit 0 after QUIT; record lists captions_sent {scen}",
                hrc == 0 and any(c.get("name") == scen for c in hrec.get("captions_sent", [])),
                {"rc": hrc, "captions": [c.get("name") for c in hrec.get("captions_sent", [])]},
            )
        finally:
            hw.kill()


# --------------------------------------------------------------------------
# A2. mock music snapshots (upstream `event: "music"`, 0.2.0 scrolling lyrics)
# --------------------------------------------------------------------------

def mock_music_selftest(checks: Checks):
    """Validate the mock's upstream-shaped music snapshot stream (no exe needed)."""
    mock_py = TESTS / "mock_worker.py"
    tmp = WORK / "mock_music"
    if tmp.exists():
        shutil.rmtree(tmp, ignore_errors=True)
    tmp.mkdir(parents=True, exist_ok=True)
    record = tmp / "record.json"
    env = dict(os.environ)
    env.update({"PYTHONUTF8": "1", "PYTHONIOENCODING": "utf-8", "PYTHONUNBUFFERED": "1"})
    w = WorkerProc(
        [sys.executable, str(mock_py), "--record", str(record), "--captions", "off",
         "--music", "auto:0.12"],
        cwd=tmp, env=env, name="mock_music",
    )
    try:
        ready = w.wait_event(lambda e: e.get("event") == "ready", 10)
        checks.add("mock music: ready event", ready is not None, ready)
        first_m = w.wait_event(
            lambda e: e.get("event") == "music" and isinstance(e.get("music"), dict), 8)
        t_qpc = qpc_now_us()
        first = first_m.get("music") if first_m else None
        checks.add(
            "mock music: upstream envelope keys (event, epoch, offset_ms, npc_mode, npc_mode_revision, reason, music)",
            bool(first_m) and all(k in first_m for k in (
                "event", "epoch", "offset_ms", "npc_mode", "npc_mode_revision", "reason", "music"))
            and first_m.get("event") == "music" and first_m.get("reason") == "update",
            {k: (v if k != "music" else "<object>") for k, v in (first_m or {}).items()},
        )
        checks.add(
            "mock music: intro current_index == -1 with one upcoming cue (index 0)",
            isinstance(first, dict) and first.get("current_index") == -1
            and [(c.get("index"), c.get("original") is not None) for c in first.get("cues", [])] == [(0, True)],
            {"current_index": (first or {}).get("current_index"), "cues": (first or {}).get("cues")},
        )
        checks.add(
            "mock music: snapshot carries title/artist/instrumental/audio_id/position_seconds",
            isinstance(first, dict) and bool(first.get("title")) and isinstance(first.get("artist"), str)
            and first.get("instrumental") is False and bool(first.get("audio_id"))
            and isinstance(first.get("position_seconds"), (int, float)),
            {k: (first or {}).get(k) for k in ("title", "artist", "instrumental", "audio_id", "position_seconds")},
        )
        checks.add(
            "mock music: valid_until_us/playout_us are QPC microseconds, valid_until in the future, playout < valid_until",
            isinstance(first, dict) and isinstance(first.get("valid_until_us"), int)
            and isinstance(first.get("playout_us"), int)
            and first["valid_until_us"] > t_qpc - 50_000 and first["valid_until_us"] > first["playout_us"]
            and abs(t_qpc - first["playout_us"]) < 5_000_000,
            {"now_qpc_us": t_qpc, "valid_until_us": (first or {}).get("valid_until_us"),
             "playout_us": (first or {}).get("playout_us")},
        )
        # Auto cycle: intro -> 0..5 -> hold -> music:null -> pause -> intro ...
        got = w.wait_until(
            lambda p: any(e.get("event") == "music" and e.get("music") is None for e in p.events)
            and len({e["music"].get("current_index") for e in p.events
                     if e.get("event") == "music" and isinstance(e.get("music"), dict)}) >= 7,
            10,
        )
        music_evs = [e for e in w.events if e.get("event") == "music"]
        snaps = [e["music"] for e in music_evs if isinstance(e.get("music"), dict)]
        clears = [e for e in music_evs if "music" in e and e.get("music") is None]
        indices = {m.get("current_index") for m in snaps}
        checks.add(
            "mock music: auto cycle progresses through intro -1 and indices 0..5",
            got and {-1, 0, 1, 2, 3, 4, 5}.issubset(indices), sorted(i for i in indices if isinstance(i, int)),
        )
        checks.add(
            "mock music: music:null clear event sent with full envelope",
            bool(clears) and all(k in clears[0] for k in ("epoch", "offset_ms", "npc_mode", "music"))
            and clears[0].get("event") == "music" and clears[0].get("music") is None,
            clears[0] if clears else None,
        )
        windows_ok = True
        window_bad = []
        cues_by_index: dict[int, dict] = {}
        for m in snaps:
            ci = m.get("current_index")
            cs = m.get("cues") or []
            ids = [c.get("index") for c in cs]
            if not ids or ids != sorted(ids) or len(ids) > 3:
                windows_ok = False
                window_bad.append({"current_index": ci, "indices": ids})
                continue
            for c in cs:
                cues_by_index.setdefault(c.get("index"), c)
            if ci == -1:
                if ids != [0]:
                    windows_ok = False
                    window_bad.append({"current_index": ci, "indices": ids})
            else:
                if ci not in ids or any(abs(i - ci) > 1 for i in ids) or ids != list(range(ids[0], ids[-1] + 1)):
                    windows_ok = False
                    window_bad.append({"current_index": ci, "indices": ids})
        checks.add(
            "mock music: every cues window <=3 ascending and centred on current_index (intro -> [0])",
            windows_ok, window_bad[:4],
        )
        checks.add(
            "mock music: at least 4 lyric lines with original + non-empty Chinese translation",
            len(cues_by_index) >= 4 and all(
                isinstance(c.get("original"), str) and c["original"].strip()
                and isinstance(c.get("translation"), str) and c["translation"].strip()
                and isinstance(c.get("start_seconds"), (int, float))
                and isinstance(c.get("end_seconds"), (int, float))
                and c["end_seconds"] > c["start_seconds"]
                for c in cues_by_index.values()),
            {"count": len(cues_by_index), "indices": sorted(cues_by_index)},
        )
        # position_seconds of the current line sits inside [start, end)
        pos_ok = True
        bad_pos = []
        for m in snaps:
            ci = m.get("current_index")
            if ci is None or ci < 0:
                continue
            cur = next((c for c in m.get("cues", []) if c.get("index") == ci), None)
            ps = m.get("position_seconds")
            if not cur or not isinstance(ps, (int, float)) or not (cur["start_seconds"] <= ps < cur["end_seconds"]):
                pos_ok = False
                bad_pos.append({"current_index": ci, "position_seconds": ps, "cue": cur and (cur["start_seconds"], cur["end_seconds"])})
        checks.add(
            "mock music: position_seconds of current line falls inside its [start_seconds,end_seconds)",
            pos_ok, bad_pos[:3],
        )
        w.send_frame(QUIT, 0, 0)
        try:
            rc = w.proc.wait(timeout=8)
        except subprocess.TimeoutExpired:
            rc = None
        checks.add("mock music: exit 0 after QUIT", rc == 0, f"rc={rc}")
        if record.exists():
            rec = json.loads(record.read_text(encoding="utf-8"))
            checks.add(
                "mock music: record has music snapshots/clears and no protocol errors",
                rec.get("music_snapshots_sent", 0) >= 7 and rec.get("music_clears_sent", 0) >= 1
                and rec.get("protocol_errors") == [],
                {k: rec.get(k) for k in ("music_snapshots_sent", "music_clears_sent", "protocol_errors")},
            )
            kinds = [e.get("kind") for e in rec.get("music_sent", [])]
            checks.add(
                "mock music: record music_sent tracks both snapshots and clear",
                "snapshot" in kinds and "clear" in kinds
                and all(e.get("current_index") in {-1, 0, 1, 2, 3, 4, 5} for e in rec.get("music_sent", [])
                        if e.get("kind") == "snapshot"),
                {"kinds": sorted(set(kinds)), "entries": len(kinds)},
            )
        else:
            checks.add("mock music: record written", False, str(record))
    finally:
        w.kill()
    checks.add("mock music: no non-JSON stdout lines", w.non_json == [], w.non_json[:3])

    # --- instrumental snapshot: cues [], instrumental true -----------------
    rec2 = tmp / "record_instrumental.json"
    w2 = WorkerProc(
        [sys.executable, str(mock_py), "--record", str(rec2), "--captions", "off",
         "--music", "instrumental"],
        cwd=tmp, env=env, name="mock_music_instrumental",
    )
    try:
        ev = w2.wait_event(lambda e: e.get("event") == "music", 8)
        m = (ev or {}).get("music") or {}
        checks.add(
            "mock music: instrumental snapshot (instrumental=true, cues=[], current_index=-1)",
            m.get("instrumental") is True and m.get("cues") == [] and m.get("current_index") == -1
            and bool(m.get("title")),
            {k: m.get(k) for k in ("title", "instrumental", "current_index", "cues")},
        )
        w2.send_frame(QUIT, 0, 0)
        try:
            rc2 = w2.proc.wait(timeout=8)
        except subprocess.TimeoutExpired:
            rc2 = None
        checks.add("mock music: instrumental worker exits 0 after QUIT", rc2 == 0, f"rc={rc2}")
    finally:
        w2.kill()


# --------------------------------------------------------------------------
# B. real runtime
# --------------------------------------------------------------------------

def probe_gamesub(python: str, cwd: Path, env: dict) -> tuple[bool, str]:
    try:
        r = subprocess.run(
            [python, "-c", "import gamesub, sys; print(getattr(gamesub,'__file__','?')); print(sys.version.split()[0])"],
            cwd=str(cwd),
            env=env,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=60,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        return False, str(exc)
    return r.returncode == 0, ((r.stdout or "") + (r.stderr or "")).strip()[:400]


def _absolutize(value, base: Path):
    """Recursively make relative path strings absolute in a path field."""
    if isinstance(value, str):
        if not value.strip():
            return value
        path = Path(value)
        if path.is_absolute():
            return value
        return str(base.joinpath(*[p for p in path.parts if p != "."]))
    if isinstance(value, list):
        return [_absolutize(v, base) for v in value]
    if isinstance(value, dict):
        return {k: _absolutize(v, base) for k, v in value.items()}
    return value


def build_filtered_manifest(root: Path) -> Path:
    """Absolute-path manifest keeping radio/music/npc/police_unified.

    Mirrors src/manifest.rs: ALLOWED_IDS only (unknown ids are dropped), every
    PATH_FIELDS entry is absolutized against the GameSub data root, and
    ``config`` is absolutized only when it is a string (inline config objects
    are kept untouched).  Covers track_index / templates / spectral_templates
    / police_metadata for the police_unified resource, not just the four
    fields radio/npc use.
    """
    base = root.parent / "data" / "GameSub"
    src = base / ".distribution" / "resources.json"
    if not src.is_file():
        src = base / "resources.json"
    doc = json.loads(src.read_text(encoding="utf-8"))
    keep = []
    for row in doc["resources"]:
        if row.get("id") not in ALLOWED_RESOURCE_IDS:
            continue
        cleaned = dict(row)
        cleaned["enabled"] = True
        for field in PATH_FIELDS:
            if field not in cleaned:
                continue
            if field == "config" and not isinstance(cleaned[field], str):
                continue
            cleaned[field] = _absolutize(cleaned[field], base)
        keep.append(cleaned)
    out = WORK / "runtime_manifest.json"
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps({"version": 1, "resources": keep}, ensure_ascii=False, indent=1), encoding="utf-8")
    return out


def pick_manifest(root: Path, explicit: str | None) -> tuple[Path, str]:
    if explicit:
        return Path(explicit), "explicit"
    man_dir = root / "runtime" / "manifests"
    if man_dir.is_dir():
        files = sorted(man_dir.glob("*.json"), key=lambda p: p.stat().st_mtime, reverse=True)
        for candidate in files:
            try:
                doc = json.loads(candidate.read_text(encoding="utf-8"))
                enabled = sorted(r.get("id") for r in doc.get("resources", []) if r.get("enabled", True))
            except Exception:  # noqa: BLE001 - ignore unreadable candidates
                continue
            # Never reuse a manifest generated by an older exe that dropped
            # police_unified (or any other partial file).
            if enabled == EXPECTED_ENABLED:
                return candidate, "runtime/manifests (generated by veyrasub.exe, 4 resources)"
    return build_filtered_manifest(root), "test-built 4-resource manifest (no current runtime/manifests manifest)"


def real_runtime_test(checks: Checks, args, report: dict):
    python = Path(args.python) if args.python else ROOT / "runtime" / "python.exe"
    report["python"] = str(python)
    if not python.is_file():
        checks.skip("real runtime: python.exe present", f"missing {python}")
        report["skip_reason"] = f"runtime interpreter missing: {python}"
        return
    checks.add("real runtime: interpreter present", True, str(python))

    clean_env = dict(os.environ)
    clean_env.pop("PYTHONPATH", None)
    clean_env.update({"PYTHONUTF8": "1", "PYTHONIOENCODING": "utf-8", "PYTHONUNBUFFERED": "1", "GAMESUB_OBS_PORT": "0"})

    candidates = []
    if args.cwd:
        candidates.append(Path(args.cwd))
    candidates += [ROOT / "runtime" / "app", ROOT / "runtime", ROOT / "app", ROOT]
    found = None
    last_probe = ""
    for cand in candidates:
        if not cand.is_dir():
            continue
        ok, text = probe_gamesub(str(python), cand, clean_env)
        last_probe = text
        if ok:
            found = cand
            break
    fallback = False
    if found is None:
        src = Path(args.gamesub_src) if args.gamesub_src else (ROOT.parent / "_upstream" / "scripts" / "gamesub" / "python")
        if (src / "gamesub").is_dir():
            env = dict(clean_env)
            env["PYTHONPATH"] = str(src)
            ok, text = probe_gamesub(str(python), ROOT, env)
            if ok:
                found = ROOT
                clean_env = env
                fallback = True
                last_probe = text
    if found is None:
        checks.skip("real runtime: gamesub importable from staged runtime", last_probe or "import failed")
        report["skip_reason"] = "gamesub not importable with staged runtime python: " + last_probe
        return
    checks.add("real runtime: gamesub importable", True, f"cwd={found} fallback_src={fallback} probe={last_probe.splitlines()[0] if last_probe else ''}")
    if fallback:
        report["fallback_to_upstream_source"] = True
        checks.add("real runtime: staged runtime contains gamesub (no PYTHONPATH)", False, "used upstream source fallback; runtime not fully staged")
    else:
        checks.add("real runtime: staged runtime contains gamesub (no PYTHONPATH)", True, str(found))

    try:
        manifest, how = pick_manifest(ROOT, args.manifest)
    except Exception as exc:  # noqa: BLE001
        checks.add("real runtime: filtered manifest available", False, repr(exc))
        report["skip_reason"] = f"manifest unavailable: {exc!r}"
        return
    report["manifest"] = str(manifest)
    report["manifest_source"] = how
    try:
        mdoc = json.loads(manifest.read_text(encoding="utf-8"))
        enabled = [r.get("id") for r in mdoc.get("resources", []) if r.get("enabled", True)]
        checks.add(
            "real runtime: manifest enables exactly radio/music/npc/police_unified",
            sorted(enabled) == EXPECTED_ENABLED,
            f"enabled={enabled} source={how}",
        )
    except Exception as exc:  # noqa: BLE001
        checks.add("real runtime: manifest readable JSON", False, repr(exc))
        report["skip_reason"] = f"manifest unreadable: {exc!r}"
        return

    stderr_path = WORK / "real_worker_stderr.log"
    w = WorkerProc(
        [str(python), "-m", "gamesub", "--resources", str(manifest), "--language", "zh-Hans", "veyra-worker"],
        cwd=found,
        env=clean_env,
        name="real_worker",
        stderr_path=stderr_path,
    )
    t0 = time.monotonic()
    try:
        ready = w.wait_event(lambda e: e.get("event") == "ready", args.load_timeout)
        report["ready_seconds"] = round(time.monotonic() - t0, 2)
        checks.add("real runtime: ready within load timeout", ready is not None, f"{report['ready_seconds']}s elapsed")
        if ready is None:
            err = w.wait_event(lambda e: e.get("event") == "error", 0.1)
            report["failure_detail"] = {"error_event": err, "stderr_tail": w.stderr_text[-2000:], "stdout_tail": w.stdout_lines[-10:]}
            checks.add("real runtime: worker reported no startup error", False, err or w.stderr_text[-400:])
            return
        report["ready_event"] = {k: v for k, v in ready.items() if not k.startswith("_")}
        checks.add(
            "real runtime: ready advertises audio protocol 2",
            isinstance(ready.get("audio_protocols"), list) and 2 in ready["audio_protocols"],
            ready.get("audio_protocols"),
        )
        checks.add(
            "real runtime: ready channels == radio/music/npc/police_unified (resource ids)",
            set(ready.get("channels") or []) == EXPECTED_CHANNELS,
            ready.get("channels"),
        )

        t_status0 = time.monotonic()
        status = w.wait_event(
            lambda e: e.get("event") == "resource_status" and e.get("loaded", 0) >= 4 and e.get("loading", 0) == 0,
            args.load_timeout,
        )
        report["resource_status_seconds"] = round(time.monotonic() - t_status0, 2)
        if status is None:
            seen = [e for e in w.events if e.get("event") in ("resource_status", "error", "resource_error")]
            report["failure_detail"] = {"events": seen[-6:], "stderr_tail": w.stderr_text[-2000:]}
        checks.add(
            "real runtime: resource_status loaded=4 loading=0 issues=[]",
            bool(status) and status.get("issues") == [],
            status if status is not None else "no matching resource_status",
        )

        # stream 1.0 s of 48 kHz stereo f32 sine in 20 ms chunks
        epoch = 1
        w.send_config(epoch)
        chunk_frames = SAMPLE_RATE // 50
        total = 0
        base = qpc_now_us() - 200_000
        sent_chunks = 0
        t_audio0 = time.monotonic()
        for i in range(50):  # 50 * 20ms = 1.0s
            payload = audio_chunk(chunk_frames, i * chunk_frames)
            total += len(payload)
            w.send_frame(AUDIO, epoch, base + i * 20_000, payload)
            sent_chunks += 1
            time.sleep(0.010)
        report["audio_chunks"] = sent_chunks
        report["audio_bytes"] = total
        report["audio_send_seconds"] = round(time.monotonic() - t_audio0, 2)

        got = w.wait_until(
            lambda p: sum(e.get("bytes", 0) for e in p.events if e.get("event") == "credit") >= total,
            args.credit_timeout,
        )
        credits = [e for e in w.events if e.get("event") == "credit"]
        report["credit_messages"] = len(credits)
        report["credit_bytes"] = sum(e.get("bytes", 0) for e in credits)
        checks.add(
            "real runtime: every AUDIO frame is credited back",
            got and sum(e.get("bytes", 0) for e in credits) == total and len(credits) == sent_chunks,
            f"messages={len(credits)} credited={sum(e.get('bytes', 0) for e in credits)} sent={total} chunks={sent_chunks}",
        )
        # Give the worker a moment to process the audio; it must remain alive and quiet.
        time.sleep(1.2)
        errors = [e for e in w.events if e.get("event") in ("error", "resource_error")]
        report["error_events"] = errors[:5]
        checks.add("real runtime: no error/protocol error events during audio", not errors, errors[:2])
        alive = w.proc.poll() is None
        report["alive_after_audio"] = alive
        checks.add("real runtime: worker still alive after audio", alive, f"rc={w.proc.poll()}")
        captions = [e for e in w.events if e.get("event") == "caption"]
        report["caption_events_seen"] = len(captions)
        report["music_events_seen"] = sum(1 for e in w.events if e.get("event") == "music")
        checks.add("real runtime: no non-JSON stdout noise", w.non_json == [], w.non_json[:2])

        w.send_frame(QUIT, 0)
        try:
            rc = w.proc.wait(timeout=20)
        except subprocess.TimeoutExpired:
            rc = None
        report["quit_exit_code"] = rc
        checks.add("real runtime: exit 0 after QUIT within 20s", rc == 0, f"rc={rc}")
        has_traceback = "Traceback (most recent call last)" in w.stderr_text
        report["stderr_has_traceback"] = has_traceback
        checks.add("real runtime: no Python traceback on stderr", not has_traceback, w.stderr_text[-500:])
    finally:
        w.kill()
        # persist evidence
        (WORK / "real_worker_stdout.log").write_text("\n".join(w.stdout_lines) + "\n", encoding="utf-8")


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--mock-only", action="store_true")
    ap.add_argument("--real-only", action="store_true")
    ap.add_argument("--require-real", action="store_true", help="return 2 when the real runtime was skipped")
    ap.add_argument("--python", default=None, help="runtime python.exe (default runtime/python.exe)")
    ap.add_argument("--cwd", default=None, help="cwd for the worker (default: probe runtime/app, runtime, ...)")
    ap.add_argument("--manifest", default=None, help="filtered resource manifest")
    ap.add_argument("--gamesub-src", default=None, help="fallback parent of the gamesub package (upstream python dir)")
    # 0.2.1 loads police metadata as well; large installs can take minutes.
    ap.add_argument("--load-timeout", type=float, default=480.0)
    ap.add_argument("--credit-timeout", type=float, default=20.0)
    args = ap.parse_args(argv)

    QA.mkdir(parents=True, exist_ok=True)
    WORK.mkdir(parents=True, exist_ok=True)
    started = datetime.now().isoformat(timespec="seconds")
    report = {"started": started, "python": sys.version, "sections": {}}

    print("== A. mock worker protocol self-test ==")
    mock_checks = Checks("mock")
    if not args.real_only:
        try:
            mock_selftest(mock_checks)
        except Exception as exc:  # noqa: BLE001
            mock_checks.add("mock selftest crashed", False, repr(exc))
            import traceback

            traceback.print_exc()
        try:
            mock_music_selftest(mock_checks)
        except Exception as exc:  # noqa: BLE001
            mock_checks.add("mock music selftest crashed", False, repr(exc))
            import traceback

            traceback.print_exc()
    report["sections"]["mock"] = mock_checks.items

    real_checks = Checks("real")
    if not args.mock_only:
        print("== B. real GameSub worker protocol smoke ==")
        try:
            real_runtime_test(real_checks, args, report)
        except Exception as exc:  # noqa: BLE001
            real_checks.add("real runtime test crashed", False, repr(exc))
            import traceback

            traceback.print_exc()
    report["sections"]["real"] = real_checks.items
    report["finished"] = datetime.now().isoformat(timespec="seconds")

    all_items = mock_checks.items + real_checks.items
    report["failed"] = [i["name"] for i in all_items if i["ok"] is False]
    report["skipped"] = [i["name"] for i in all_items if i["ok"] is None]
    report["passed"] = sum(1 for i in all_items if i["ok"] is True)
    report["result"] = "failed" if report["failed"] else ("passed_with_skips" if report["skipped"] else "passed")
    report_path = QA / "protocol_smoke_report.json"
    report_path.write_text(json.dumps(report, ensure_ascii=False, indent=1), encoding="utf-8")
    print(
        f"\nresult={report['result']} passed={report['passed']} failed={len(report['failed'])} "
        f"skipped={len(report['skipped'])} report={report_path}"
    )
    if report["failed"]:
        print("FAILED: " + "; ".join(report["failed"]))
        return 1
    if args.require_real and report["skipped"]:
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
