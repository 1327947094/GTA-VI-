#!/usr/bin/env python3
"""Mock of the upstream ``gamesub ... veyra-worker`` sidecar for VeyraSub tests.

It speaks the VASR v2 stdin framing (magic 0x52534156, little endian header
``<IIQqII``: magic, kind, epoch, playout_us, size, reserved) and writes NDJSON
events on stdout using the *upstream* field name ``event`` (the real worker at
``gamesub/veyra_worker.py`` emits ``{"event": "ready", ...}`` etc.).  Pricing
the mock on the real wire format is deliberate: a Rust side that only reads
``"type"`` is broken against the unmodified upstream worker.

The module is usable in three ways:

* ``python tests/mock_worker.py ...``                    (standalone)
* ``python -m gamesub --resources M --language zh-Hans veyra-worker``
  with ``tests/mock_app`` copied to a working directory (see
  ``tests/mock_app/gamesub/__main__.py``)
* imported by ``tests/protocol_smoke.py`` for a protocol self-test.

Configuration (CLI flags win, environment is the fallback because the Rust
executable passes a fixed command line):

--record PATH  / VEYRASUB_MOCK_RECORD         JSON stats file
--captions SPEC / VEYRASUB_MOCK_CAPTIONS      off | auto[:hold_s] | hold:<name>
                                             (radio | npc | npc_nozh | music | police | clear)
                                             0.5.0 opt-in:
                                             quad            radio+police + npc together
                                             pulse:<name>:<valid_ms>:<clear_after_ms>
                                                             (clear_after_ms=0: valid_until only)
--music SPEC   / VEYRASUB_MOCK_MUSIC          off | auto[:step_s] | hold:intro|<index> | expire | instrumental
--event-key K  / VEYRASUB_MOCK_EVENT_KEY      event (default) | type | both
--credit-delay-ms N / VEYRASUB_MOCK_CREDIT_DELAY_MS   delay before credit
--no-credit    / VEYRASUB_MOCK_NO_CREDIT=1    never refund credit (backpressure)
--die-after-audio N / VEYRASUB_MOCK_DIE_AFTER_AUDIO   exit(7) after N AUDIO frames
--log PATH     / VEYRASUB_MOCK_LOG            optional human-readable log

0.5.0 opt-in env VEYRASUB_MOCK_MANIFEST_AWARE=1: read the filtered manifest
passed via --resources and announce its enabled ids in ready.channels /
resource_status.loaded (old default output stays the four hard-coded ids).
"""

from __future__ import annotations

import argparse
import ctypes
import json
import os
import struct
import sys
import threading
import time
from datetime import datetime, timezone
from pathlib import Path

MAGIC = 0x52534156
HEADER = struct.Struct("<IIQqII")
CONFIG, RESET, AUDIO, QUIT, GAP = 1, 2, 3, 4, 5
KIND_NAMES = {CONFIG: "CONFIG", RESET: "RESET", AUDIO: "AUDIO", QUIT: "QUIT", GAP: "GAP"}
MAX_PAYLOAD = 16384
AUDIO_PROTOCOL_VERSION = 2

_QPC_FREQ = None


def qpc_now_us() -> int:
    """Windows QPC microseconds (the clock the worker and Rust share)."""
    if os.name == "nt":
        global _QPC_FREQ
        k32 = ctypes.windll.kernel32
        k32.QueryPerformanceCounter.argtypes = [ctypes.POINTER(ctypes.c_int64)]
        k32.QueryPerformanceCounter.restype = ctypes.c_int
        k32.QueryPerformanceFrequency.argtypes = [ctypes.POINTER(ctypes.c_int64)]
        k32.QueryPerformanceFrequency.restype = ctypes.c_int
        if _QPC_FREQ is None:
            freq = ctypes.c_int64()
            if not k32.QueryPerformanceFrequency(ctypes.byref(freq)) or freq.value <= 0:
                raise OSError("QueryPerformanceFrequency failed")
            _QPC_FREQ = freq.value
        counter = ctypes.c_int64()
        if not k32.QueryPerformanceCounter(ctypes.byref(counter)):
            raise OSError("QueryPerformanceCounter failed")
        return (counter.value * 1_000_000) // _QPC_FREQ
    return time.monotonic_ns() // 1000


class ProtocolError(ValueError):
    pass


# Caption scenarios.  `translated=False` means the channel has no Chinese
# translation: the top-level `translation` equals the source (as the upstream
# `translated_text or source_text` join does) while the channel's own
# translated_text is empty.  Rust must decide translation_available from the
# channel payload, not from the top-level fallback.
CAPTIONS = {
    "radio": {
        "kind": "radio",
        "source": "This is Radio Los Santos, bringing you the latest from the streets.",
        "translation": "这里是洛圣都电台，为你带来街头最新消息。",
        "translated": True,
    },
    "npc": {
        "kind": "npc",
        "source": "Hey! You there. Get over here, right now.",
        "translation": "喂！你。马上过来。",
        "translated": True,
    },
    "npc_nozh": {
        "kind": "npc",
        "source": "No translation is available for this line.",
        "translation": "",
        "translated": False,
    },
    "music": {
        "kind": "music",
        "source": "The city lights are fading, slow and low.",
        "translation": "城市灯火渐暗，缓缓落下。",
        "translated": True,
    },
    # 0.2.1: police dispatch captions.  The upstream worker emits these with
    # source_kind/channel "police" (a single visible line; the resource id is
    # "police_unified" and only appears in ready.channels).  The host maps the
    # kind to the existing talk region with the card label "警察".
    "police": {
        "kind": "police",
        "source": "This is the Liberty City Police Department. Stay calm and remain where you are.",
        "translation": "这里是自由城警察局，请保持冷静。",
        "translated": True,
    },
    # 0.2.1 stacked police captions: the upstream worker joins 2-3 simultaneous
    # police lines with "\n" and flattens the top-level source_kind to "mixed"
    # while every channels[] entry still has source_kind "police".  The host
    # normalizes "mixed" + all-police channels back to a police caption.
    "police_stack": {
        "kind": "police",
        "source_kind": "mixed",
        "stack": [
            {
                "source": "Unit 12, respond to a 10-54 at the harbor docks.",
                "translation": "12号单位，请前往港区码头处理一起危及生命的事件。",
            },
            {
                "source": "Suspect fled on foot toward the pier. Approach with caution.",
                "translation": "嫌疑人已徒步逃向码头方向，请谨慎接近。",
            },
        ],
        "translated": True,
    },
    # 0.5.0: mixed-source caption events.  Every channels[] entry keeps its
    # own source_kind; the host splits radio+police into Talk + Police,
    # radio+podcast into a single Talk caption, and police+police into one
    # Police caption.
    "radio_police": {
        "kind": "mixed",
        "source_kind": "mixed",
        "channels": [
            {
                "kind": "radio",
                "source": "This is Radio Los Santos, bringing you the latest from the streets.",
                "translation": "这里是洛圣都电台，为你带来街头最新消息。",
                "translated": True,
            },
            {
                "kind": "police",
                "source": "This is the Liberty City Police Department. Stay calm and remain where you are.",
                "translation": "这里是自由城警察局，请保持冷静。",
                "translated": True,
            },
        ],
        "translated": True,
    },
    "radio_podcast": {
        "kind": "mixed",
        "source_kind": "mixed",
        "channels": [
            {
                "kind": "radio",
                "source": "This is Radio Los Santos, bringing you the latest from the streets.",
                "translation": "这里是洛圣都电台，为你带来街头最新消息。",
                "translated": True,
            },
            {
                "kind": "podcast",
                "source": "Welcome back to the Morning Brew podcast, where every voice has a story.",
                "translation": "欢迎回到晨间播客，每个声音都有故事。",
                "translated": True,
            },
        ],
        "translated": True,
    },
}

AUTO_CYCLE = ["radio", "npc_nozh", "music", None]

# Music snapshot scenario in the exact shape the upstream GameSub worker emits
# (`gamesub.vyra_worker._music` + `gamesub.music.song_snapshot`):
#   {"event":"music","epoch":..,"offset_ms":..,"npc_mode":..,"npc_mode_revision":..,
#    "reason":"update","music":{title,artist,instrumental,audio_id,current_index,
#    cues:[{index,start_seconds,end_seconds,original,translation}],position_seconds,
#    playout_us,valid_until_us}}
# `music: null` clears the music overlay.  The cues window is a sliding window of
# at most three lines (previous/current/next); an intro has current_index == -1
# and only the first upcoming cue.  All time fields are QPC microseconds.
MUSIC_SONG = {
    "title": "Midnight Drive",
    "artist": "Veyra Test Band",
    "instrumental": False,
    "audio_id": "mock-song-001",
}
MUSIC_INSTRUMENTAL = {
    "title": "Rainy Night",
    "artist": "Veyra Ensemble",
    "instrumental": True,
    "audio_id": "mock-song-002",
}
MUSIC_LYRICS = [
    {"index": 0, "start_seconds": 0.0, "end_seconds": 4.0,
     "original": "Neon lights are calling out my name.",
     "translation": "霓虹灯光在呼唤我的名字。"},
    {"index": 1, "start_seconds": 4.0, "end_seconds": 8.0,
     "original": "City shadows dancing in the rain.",
     "translation": "城市倒影在雨中起舞。"},
    {"index": 2, "start_seconds": 8.0, "end_seconds": 12.0,
     "original": "Turn the radio up, let the silence fade.",
     "translation": "调高收音机，让沉默消散。"},
    {"index": 3, "start_seconds": 12.0, "end_seconds": 16.0,
     "original": "We are running through the midnight drive.",
     "translation": "我们奔驰在午夜的路上。"},
    {"index": 4, "start_seconds": 16.0, "end_seconds": 20.0,
     "original": "Every heartbeat keeps the dream alive.",
     "translation": "每一次心跳都让梦想延续。"},
    {"index": 5, "start_seconds": 20.0, "end_seconds": 24.0,
     "original": "Hold the moment, never say goodbye.",
     "translation": "留住此刻，永远不要说再见。"},
]

# 0.6.1 QA fixture: opt-in long lines (VEYRASUB_MOCK_MUSIC_LYRICS=long) used to
# check wrapping inside the rolling lyric column.  Same indices/timings as the
# default song so hold:/auto: specs work unchanged.
MUSIC_LYRICS_LONG = [
    {"index": 0, "start_seconds": 0.0, "end_seconds": 4.0,
     "original": "Neon lights are calling out my name across the empty avenue tonight, and every window glows.",
     "translation": "霓虹灯光在今晚空荡的街口一遍遍呼唤着我的名字，每一扇窗户都亮着微光。"},
    {"index": 1, "start_seconds": 4.0, "end_seconds": 8.0,
     "original": "City shadows dancing in the rain, reflections running down the glass until the morning comes again.",
     "translation": "城市的影子在雨里起舞，水珠顺着玻璃一路滑落，直到清晨再一次来到我们身边。"},
    {"index": 2, "start_seconds": 8.0, "end_seconds": 12.0,
     "original": "Turn the radio up, let the silence fade away into a chorus that we used to sing together on the long way home.",
     "translation": "调高收音机的音量，让沉默消散在那首我们曾在漫长回家路上一起唱过的歌里。"},
    {"index": 3, "start_seconds": 12.0, "end_seconds": 16.0,
     "original": "We are running through the midnight drive, headlights painting lines across the road that never seems to end.",
     "translation": "我们奔驰在午夜的路上，车灯在似乎永远没有尽头的路面上画下一道道光线。"},
    {"index": 4, "start_seconds": 16.0, "end_seconds": 20.0,
     "original": "Every heartbeat keeps the dream alive, even when the city sleeps and all the stars have hidden far behind the clouds.",
     "translation": "每一次心跳都让梦想延续，哪怕整座城市都已入睡，所有星光都躲进了云层背后。"},
    {"index": 5, "start_seconds": 20.0, "end_seconds": 24.0,
     "original": "Hold the moment, never say goodbye, because the song is still playing softly and the night is not over yet.",
     "translation": "留住此刻，永远不要说再见，因为歌声仍在轻轻回响，夜晚也还没有走到尽头。"},
]


# 0.6.1 QA fixture: opt-in 8-cue lyrics (VEYRASUB_MOCK_MUSIC_LYRICS=eight) so a
# wide window has enough neighbours for N=5/7 (3 before the target, 4 after).
MUSIC_LYRICS_EIGHT = MUSIC_LYRICS + [
    {"index": 6, "start_seconds": 24.0, "end_seconds": 28.0,
     "original": "Morning light is breaking over rooftops, and the city starts to breathe again.",
     "translation": "晨光正越过屋顶洒下来，城市又开始缓缓呼吸。"},
    {"index": 7, "start_seconds": 28.0, "end_seconds": 32.0,
     "original": "We will meet again beneath the streetlights when the evening falls.",
     "translation": "当夜幕再次降临时，我们会在路灯下重逢。"},
]


def _iso_now() -> str:
    return datetime.now(timezone.utc).astimezone().isoformat(timespec="milliseconds")


def validate_config_payload(payload: bytes, epoch: int) -> dict:
    """Validate a VASR v2 CONFIG payload the way the protocol requires."""
    try:
        cfg = json.loads(payload.decode("utf-8"))
    except (UnicodeDecodeError, ValueError) as exc:
        raise ProtocolError(f"CONFIG is not valid UTF-8 JSON: {exc}") from exc
    if not isinstance(cfg, dict):
        raise ProtocolError("CONFIG must be a JSON object")
    protocol = cfg.get("protocol")
    if protocol != AUDIO_PROTOCOL_VERSION or type(protocol) is not int:
        raise ProtocolError(f"CONFIG protocol must be 2, got {protocol!r}")
    rate = cfg.get("sample_rate")
    channels = cfg.get("channels")
    mask = cfg.get("channel_mask")
    if type(rate) is not int or not 6000 <= rate <= 192000:
        raise ProtocolError(f"CONFIG sample_rate out of range: {rate!r}")
    if type(channels) is not int or not 1 <= channels <= 8:
        raise ProtocolError(f"CONFIG channels out of range: {channels!r}")
    if type(mask) is not int or mask <= 0 or (mask & ~0x3FFFF) or mask.bit_count() != channels:
        raise ProtocolError(f"CONFIG channel_mask invalid for {channels} channels: {mask!r}")
    if cfg.get("sample_format") != "f32le":
        raise ProtocolError(f"CONFIG sample_format must be f32le, got {cfg.get('sample_format')!r}")
    if "offset_ms" in cfg and (type(cfg["offset_ms"]) is not int or not -5000 <= cfg["offset_ms"] <= 5000):
        raise ProtocolError(f"CONFIG offset_ms out of range: {cfg['offset_ms']!r}")
    if "media_stereo_filter" in cfg and type(cfg["media_stereo_filter"]) is not bool:
        raise ProtocolError("CONFIG media_stereo_filter must be a boolean")
    if "npc_mode" in cfg and cfg["npc_mode"] not in ("precision", "completion"):
        raise ProtocolError(f"CONFIG npc_mode invalid: {cfg['npc_mode']!r}")
    for label in ("radio_label", "podcast_label"):
        if label in cfg and not isinstance(cfg[label], str):
            raise ProtocolError(f"CONFIG {label} must be a string")
    return cfg


class MockWorker:
    """State machine + stdin reader + stdout event writer for the mock."""

    def __init__(self, args: argparse.Namespace, record_path: Path, log_path: Path | None):
        self.args = args
        self.record_path = record_path
        self.log_path = log_path
        self.lock = threading.RLock()
        self.out_lock = threading.Lock()
        self.stop = threading.Event()
        self.dirty = False
        self.last_flush = 0.0
        self.event_key = args.event_key
        self.no_credit = bool(args.no_credit)
        self.credit_delay_ms = max(0, int(args.credit_delay_ms or 0))
        self.captions_spec = (args.captions or "off").strip().lower()
        self.music_spec = (getattr(args, "music", None) or "off").strip().lower()
        # 0.6.1 QA opt-ins (defaults keep every existing fixture unchanged).
        # VEYRASUB_MOCK_MUSIC_WINDOW=all sends the whole mock song (6 cues) so
        # upstream lyric windows larger than the old 3-cue neighbour window can
        # be exercised with regions.music.lyric_lines = 3/5/7.
        lyric_mode = os.environ.get("VEYRASUB_MOCK_MUSIC_LYRICS", "short").strip().lower()
        if lyric_mode in ("long", "wrap"):
            self.music_lyrics = MUSIC_LYRICS_LONG
        elif lyric_mode in ("eight", "wide8", "8"):
            self.music_lyrics = MUSIC_LYRICS_EIGHT
        else:
            self.music_lyrics = MUSIC_LYRICS
        self.music_window_mode = os.environ.get("VEYRASUB_MOCK_MUSIC_WINDOW", "neighbors").strip().lower()
        self.manifest_aware = os.environ.get("VEYRASUB_MOCK_MANIFEST_AWARE", "") in ("1", "true", "yes", "on")
        self.resource_ids = ["radio", "music", "npc", "police_unified"]
        self.resources_manifest = None
        if self.manifest_aware:
            mf = getattr(args, "resources", None)
            if not mf or not os.path.isfile(mf):
                raise ValueError(f"VEYRASUB_MOCK_MANIFEST_AWARE=1 needs readable --resources manifest, got {mf!r}")
            doc = json.loads(Path(mf).read_text(encoding="utf-8"))
            rows = doc.get("resources") if isinstance(doc, dict) else None
            if not isinstance(rows, list):
                raise ValueError(f"manifest {mf} has no resources[] list")
            ids = []
            for row in rows:
                if not isinstance(row, dict) or row.get("enabled") is False:
                    continue
                rid = row.get("id") or row.get("name")
                if isinstance(rid, str) and rid:
                    ids.append(rid)
            self.resource_ids = ids
            self.resources_manifest = str(mf)
        self.channels = 1
        self.sample_rate = 16000
        self.channel_mask = 4
        self.configured = False
        self.audio_credit_queue: list[int] | None = None  # filled in main()

        self.record = {
            "role": "mock_worker",
            "pid": os.getpid(),
            "argv": list(sys.argv),
            "cwd": os.getcwd(),
            "started_at": _iso_now(),
            "updated_at": _iso_now(),
            "event_key": self.event_key,
            "received": {"reset": 0, "config": 0, "audio": 0, "quit": 0, "gap": 0, "eof": False},
            "configs": [],
            "last_config": None,
            "last_format": None,
            "audio_bytes": 0,
            "audio_samples": 0,
            "audio_before_config": 0,
            "audio_epoch_changes": 0,
            "first_audio_epoch": None,
            "last_audio_epoch": None,
            "last_audio_playout_us": None,
            "first_audio_qpc_us": None,
            "last_audio_qpc_us": None,
            "credit_queued_bytes": 0,
            "credit_sent_bytes": 0,
            "credit_messages": 0,
            "credit_delay_ms": self.credit_delay_ms,
            "no_credit": self.no_credit,
            "captions_spec": self.captions_spec,
            "manifest_aware": self.manifest_aware,
            "resources_manifest": self.resources_manifest,
            "resource_ids": list(self.resource_ids),
            "events_sent": {"ready": 0, "resource_status": 0, "caption": 0, "credit": 0, "music": 0},
            "captions_sent": [],
            "music_spec": self.music_spec,
            "music_window_mode": self.music_window_mode,
            "music_lyrics_mode": "long" if self.music_lyrics is MUSIC_LYRICS_LONG else "short",
            "music_sent": [],
            "music_snapshots_sent": 0,
            "music_clears_sent": 0,
            "music_last": None,
            "protocol_errors": [],
            "exit_reason": None,
            "exit_code": None,
        }

    # -- persistence -----------------------------------------------------
    def flush(self, force: bool = False) -> None:
        with self.lock:
            now = time.monotonic()
            if not force and (not self.dirty or now - self.last_flush < 0.2):
                return
            self.record["updated_at"] = _iso_now()
            text = json.dumps(self.record, ensure_ascii=False, indent=1)
            self.dirty = False
            self.last_flush = now
        tmp = self.record_path.with_name(self.record_path.name + f".{os.getpid()}.tmp")
        try:
            self.record_path.parent.mkdir(parents=True, exist_ok=True)
            tmp.write_text(text, encoding="utf-8")
            os.replace(tmp, self.record_path)
        except OSError as exc:  # never crash the protocol over diagnostics
            self.log(f"record write failed: {exc}")

    def log(self, text: str) -> None:
        if not self.log_path:
            return
        try:
            self.log_path.parent.mkdir(parents=True, exist_ok=True)
            with open(self.log_path, "a", encoding="utf-8") as fh:
                fh.write(f"[{_iso_now()}] {text}\n")
        except OSError:
            pass

    def _flush_loop(self) -> None:
        while not self.stop.wait(0.2):
            try:
                self.flush()
            except Exception:  # pragma: no cover - diagnostics only
                pass

    # -- stdout events ---------------------------------------------------
    def send_event(self, event: str, **fields) -> None:
        payload = {"event": event, **fields}
        if self.event_key == "type":
            payload = {"type": event, **fields}
        elif self.event_key == "both":
            payload = {"event": event, "type": event, **fields}
        line = json.dumps(payload, ensure_ascii=False, allow_nan=False, separators=(",", ":"))
        with self.out_lock:
            try:
                sys.stdout.write(line + "\n")
                sys.stdout.flush()
            except (BrokenPipeError, OSError):
                self.stop.set()
        with self.lock:
            if event in self.record["events_sent"]:
                self.record["events_sent"][event] += 1
            self.dirty = True
        self.log(f"-> {event} {line[:400]}")

    # -- inbound frames --------------------------------------------------
    def on_config(self, epoch: int, payload: bytes) -> None:
        cfg = validate_config_payload(payload, epoch)
        with self.lock:
            self.sample_rate = cfg["sample_rate"]
            self.channels = cfg["channels"]
            self.channel_mask = cfg["channel_mask"]
            self.configured = True
            if len(self.record["configs"]) < 10:
                self.record["configs"].append({"epoch": epoch, **cfg})
            self.record["last_config"] = {"epoch": epoch, **cfg}
            self.record["last_format"] = {
                "sample_rate": cfg["sample_rate"],
                "channels": cfg["channels"],
                "channel_mask": cfg["channel_mask"],
                "bytes_per_frame": 4 * cfg["channels"],
            }
        self.flush(True)

    def on_reset(self, epoch: int) -> None:
        with self.lock:
            self.record["received"]["reset"] += 1
        # Upstream RESET only drops recognition state; it emits no event.

    def on_audio(self, epoch: int, playout_us: int, payload: bytes) -> None:
        with self.lock:
            r = self.record
            r["received"]["audio"] += 1
            channels = self.channels
            if len(payload) % (4 * channels):
                self.record["protocol_errors"].append(
                    f"AUDIO payload {len(payload)} not divisible by 4*channels ({channels})"
                )
                raise ProtocolError(
                    f"AUDIO payload {len(payload)} bytes is not a whole number of {channels}-channel f32 frames"
                )
            if not self.configured:
                r["audio_before_config"] += 1
            now = qpc_now_us()
            r["audio_bytes"] += len(payload)
            r["audio_samples"] += len(payload) // 4
            if r["first_audio_qpc_us"] is None:
                r["first_audio_qpc_us"] = now
            r["last_audio_qpc_us"] = now
            if r["first_audio_epoch"] is None:
                r["first_audio_epoch"] = epoch
            elif epoch != r["last_audio_epoch"]:
                r["audio_epoch_changes"] += 1
            r["last_audio_epoch"] = epoch
            r["last_audio_playout_us"] = playout_us
            if self.no_credit:
                pass
            else:
                r["credit_queued_bytes"] += len(payload)
                assert self.audio_credit_queue is not None
                self.audio_credit_queue.put((len(payload), self.credit_delay_ms))
            self.dirty = True
        if self.args.die_after_audio and self.record["received"]["audio"] >= self.args.die_after_audio:
            self.log("simulated crash after audio")
            self.record["exit_reason"] = "simulated_crash"
            self.record["exit_code"] = 7
            self.flush(True)
            os._exit(7)

    # -- background threads ---------------------------------------------
    def credit_sender(self, queue) -> None:
        while True:
            item = queue.get()
            if item is None:
                return
            nbytes, delay_ms = item
            if delay_ms > 0:
                if self.stop.wait(delay_ms / 1000.0):
                    return
            with self.lock:
                self.record["credit_sent_bytes"] += nbytes
                self.record["credit_messages"] += 1
                self.dirty = True
            self.send_event("credit", bytes=nbytes)

    def _caption_fields(self, name: str, valid_ms: float, seq: int) -> dict:
        spec = CAPTIONS[name]
        now = qpc_now_us()
        until = now + int(valid_ms * 1000)
        pieces = spec.get("channels") or spec.get("stack") or [
            {"source": spec["source"], "translation": spec["translation"]}
        ]
        channels = []
        for piece in pieces:
            kind = piece.get("kind", spec["kind"])
            translated = piece.get("translated", spec.get("translated", True))
            channels.append(
                {
                    "channel": kind,
                    "source_text": piece["source"],
                    "translated_text": piece["translation"] if translated else "",
                    "source_kind": kind,
                    "speaker": "",
                    "priority": 10,
                    "audio_id": f"mock-{kind}-{seq}",
                    "valid_until_us": until,
                    "playout_us": now - 120_000,
                }
            )
        source_text = "\n".join(c["source_text"] for c in channels)
        if spec.get("translated", True):
            # Upstream: translation = "\n".join(translated_text or source_text)
            translation_text = "\n".join(c["translated_text"] or c["source_text"] for c in channels)
        else:
            translation_text = source_text
        with self.lock:
            epoch = self.record["last_audio_epoch"] or 0
            cfg = self.record["last_config"] or {}
        return {
            "epoch": epoch,
            "offset_ms": cfg.get("offset_ms", 0),
            "npc_mode": cfg.get("npc_mode", "precision"),
            "npc_mode_revision": 0,
            "source": source_text,
            "translation": translation_text,  # upstream joins fallback text
            "audio_id": channels[0]["audio_id"],
            "reason": "update",
            "state": "LOCKED",
            "valid_until_us": until,
            "playout_us": now - 120_000,
            # Upstream flattens simultaneous lines to "mixed" (unless a single
            # line is visible); channels keep their own per-channel kind.
            "source_kind": spec.get("source_kind", spec["kind"]),
            "channels": channels,
        }

    def send_caption(self, name: str, valid_ms: float, seq: int) -> None:
        fields = self._caption_fields(name, valid_ms, seq)
        with self.lock:
            rec = {
                "name": name,
                "qpc_us": qpc_now_us(),
                "valid_until_us": fields["valid_until_us"],
                "source_kind": fields["source_kind"],
                "channels_count": len(fields["channels"]),
                "translated": CAPTIONS[name]["translated"],
                "seq": seq,
            }
            self.record["captions_sent"].append(rec)
            self.record["captions_sent"] = self.record["captions_sent"][-50:]
        self.send_event("caption", **fields)

    def send_clear(self, seq: int) -> None:
        with self.lock:
            epoch = self.record["last_audio_epoch"] or 0
            self.record["captions_sent"].append({"name": None, "qpc_us": qpc_now_us(), "seq": seq})
            self.record["captions_sent"] = self.record["captions_sent"][-50:]
        self.send_event(
            "caption",
            epoch=epoch,
            offset_ms=0,
            npc_mode="precision",
            npc_mode_revision=0,
            source="",
            translation="",
            audio_id="",
            reason="lost",
            state="SEARCHING",
            valid_until_us=None,
            playout_us=None,
        )

    # -- music snapshots (upstream `event: "music"`, not a caption) -------
    def _music_context(self) -> dict:
        with self.lock:
            epoch = self.record["last_audio_epoch"] or 0
            cfg = self.record["last_config"] or {}
        return {
            "epoch": epoch,
            "offset_ms": cfg.get("offset_ms", 0),
            "npc_mode": cfg.get("npc_mode", "precision"),
            "npc_mode_revision": 0,
        }

    def _music_fields(self, current_index: int, valid_ms: float, instrumental: bool = False) -> dict:
        now = qpc_now_us()
        until = now + int(valid_ms * 1000)
        if instrumental:
            meta = dict(MUSIC_INSTRUMENTAL)
            cues: list[dict] = []
            current = -1
            position = 0.0
        else:
            meta = dict(MUSIC_SONG)
            lyrics = self.music_lyrics
            n = len(lyrics)
            current = max(-1, min(int(current_index), n - 1))
            if current < 0:
                # Intro: focus is the first upcoming cue and it is the only one sent.
                window = [lyrics[0]]
                position = 0.0
            elif self.music_window_mode in ("all", "wide", "full", "8"):
                # 0.6.1 QA opt-in: whole (mock) song window, still capped at 8.
                window = lyrics[:8]
                position = round(float(lyrics[current]["start_seconds"]) + 0.25, 3)
            else:
                lo, hi = max(0, current - 1), min(n - 1, current + 1)
                window = [lyrics[i] for i in range(lo, hi + 1)]
                position = round(float(lyrics[current]["start_seconds"]) + 0.25, 3)
            cues = [dict(c) for c in window]
        music = {
            **meta,
            "current_index": current,
            "cues": cues,
            "position_seconds": position,
            "playout_us": now - 150_000,
            "valid_until_us": until,
        }
        return {"reason": "update", **self._music_context(), "music": music}

    def send_music_snapshot(self, current_index: int, valid_ms: float, seq: int,
                            instrumental: bool = False) -> None:
        fields = self._music_fields(current_index, valid_ms, instrumental)
        music = fields["music"]
        with self.lock:
            self.record["music_snapshots_sent"] += 1
            self.record["music_last"] = music
            entry = {
                "kind": "snapshot",
                "seq": seq,
                "qpc_us": qpc_now_us(),
                "current_index": music["current_index"],
                "instrumental": music["instrumental"],
                "audio_id": music["audio_id"],
                "cues_indices": [c["index"] for c in music["cues"]],
                "position_seconds": music["position_seconds"],
                "valid_until_us": music["valid_until_us"],
                "playout_us": music["playout_us"],
            }
            self.record["music_sent"].append(entry)
            self.record["music_sent"] = self.record["music_sent"][-120:]
            self.dirty = True
        self.send_event("music", **fields)

    def send_music_clear(self, seq: int) -> None:
        with self.lock:
            self.record["music_clears_sent"] += 1
            self.record["music_last"] = None
            self.record["music_sent"].append(
                {"kind": "clear", "seq": seq, "qpc_us": qpc_now_us(), "reason": "update"})
            self.record["music_sent"] = self.record["music_sent"][-120:]
            self.dirty = True
        # Upstream sends the full envelope with "music": null on clear.
        self.send_event("music", reason="update", **self._music_context(), music=None)

    def music_scheduler(self) -> None:
        spec = self.music_spec
        if spec in ("", "off", "none", "0"):
            return
        try:
            if self.stop.wait(0.40):
                return
            seq = 0
            if spec == "instrumental":
                seq += 1
                self.send_music_snapshot(-1, 3_600_000.0, seq, instrumental=True)
                return
            if spec == "expire":
                seq += 1
                self.send_music_snapshot(0, 700.0, seq)
                return
            if spec.startswith("hold:"):
                name = spec.split(":", 1)[1].strip() or "intro"
                idx = -1 if name in ("intro", "-1") else int(name)
                if not -1 <= idx < len(self.music_lyrics):
                    raise ValueError(f"music index out of range: {idx}")
                seq += 1
                self.send_music_snapshot(idx, 3_600_000.0, seq)
                return
            if spec.startswith("seek:"):
                # QA fixture for "drag playback across lines": jump the song
                # pointer (same song, valid long-lived snapshots). Targets are
                # comma separated, e.g. seek:1,4,2,3 ; step via env.
                targets = []
                for part in spec.split(":", 1)[1].split(","):
                    part = part.strip()
                    if part:
                        targets.append(-1 if part in ("intro", "-1") else int(part))
                if not targets:
                    raise ValueError("seek: needs at least one target index")
                for tgt in targets:
                    if not -1 <= tgt < len(self.music_lyrics):
                        raise ValueError(f"music seek target out of range: {tgt}")
                step = float(os.environ.get("VEYRASUB_MOCK_MUSIC_SEEK_STEP", "1.6"))
                for tgt in targets:
                    seq += 1
                    self.send_music_snapshot(tgt, 3_600_000.0, seq)
                    if self.stop.wait(step):
                        return
                return
            if spec == "auto":
                step = 0.72
            elif spec.startswith("auto:"):
                step = float(spec.split(":", 1)[1])
            else:
                raise ValueError(f"unknown music spec {spec!r}")
            step = max(0.08, step)
            valid_ms = max(900.0, step * 1500.0)
            while not self.stop.is_set():
                seq += 1
                self.send_music_snapshot(-1, valid_ms, seq)
                if self.stop.wait(step):
                    return
                for i in range(len(self.music_lyrics)):
                    seq += 1
                    self.send_music_snapshot(i, valid_ms, seq)
                    if self.stop.wait(step):
                        return
                # Hold the last line, then clear with music:null.
                if self.stop.wait(step * 1.2):
                    return
                seq += 1
                self.send_music_clear(seq)
                if self.stop.wait(max(0.35, step * 1.5)):
                    return
        except Exception as exc:
            with self.lock:
                self.record["protocol_errors"].append(f"music scheduler: {exc!r}")
                self.dirty = True
            self.log(f"music scheduler failed: {exc!r}")
            self.flush(True)

    def caption_scheduler(self) -> None:
        spec = self.captions_spec
        if spec in ("", "off", "none", "0"):
            return
        try:
            if self.stop.wait(0.40):
                return
            seq = 0
            if spec == "quad":
                # 0.5.0 four-region fixture: radio+police mixed (Talk + Police)
                # followed by an NPC caption; pair with VEYRASUB_MOCK_MUSIC=hold:intro.
                seq += 1
                self.send_caption("radio_police", 3600_000.0, seq)
                if self.stop.wait(0.12):
                    return
                seq += 1
                self.send_caption("npc", 3600_000.0, seq)
                return
            if spec.startswith("pulse:"):
                # pulse:<name>:<valid_ms>:<clear_after_ms> — timed fixture for
                # linger_ms checks. clear_after_ms=0 lets valid_until_us expire.
                parts = spec.split(":")
                if len(parts) not in (3, 4):
                    raise ValueError(f"pulse spec needs name:valid_ms[:clear_after_ms], got {spec!r}")
                name = parts[1].strip()
                if name not in CAPTIONS:
                    raise ValueError(f"unknown pulse caption {name!r}")
                valid_ms = float(parts[2])
                clear_after_ms = float(parts[3]) if len(parts) == 4 and parts[3] != "" else 0.0
                seq += 1
                self.send_caption(name, valid_ms, seq)
                if clear_after_ms > 0:
                    if self.stop.wait(clear_after_ms / 1000.0):
                        return
                    seq += 1
                    self.send_clear(seq)
                return
            if spec.startswith("hold:"):
                name = spec.split(":", 1)[1].strip() or "radio"
                if name == "clear":
                    self.send_clear(seq)
                    return
                if name not in CAPTIONS:
                    raise ValueError(f"unknown hold caption {name!r}")
                self.send_caption(name, 3600_000.0, seq)
                return
            if spec == "auto":
                hold = 3.0
            elif spec.startswith("auto:"):
                hold = float(spec.split(":", 1)[1])
            else:
                raise ValueError(f"unknown captions spec {spec!r}")
            hold = max(0.9, hold)
            valid_ms = max(300.0, (hold - 0.5) * 1000.0)
            while not self.stop.is_set():
                for name in AUTO_CYCLE:
                    seq += 1
                    if name is None:
                        self.send_clear(seq)
                    else:
                        self.send_caption(name, valid_ms, seq)
                    if self.stop.wait(hold):
                        return
        except Exception as exc:  # surface as a protocol-like error, never a silent thread death
            with self.lock:
                self.record["protocol_errors"].append(f"caption scheduler: {exc!r}")
                self.dirty = True
            self.log(f"caption scheduler failed: {exc!r}")
            self.flush(True)

    # -- stdin reader ----------------------------------------------------
    def run(self) -> int:
        fd = sys.stdin.fileno()
        if os.name == "nt":
            import msvcrt

            msvcrt.setmode(fd, os.O_BINARY)
        self.flush(True)

        credit_queue: "queue.Queue" = __import__("queue").Queue()
        self.audio_credit_queue = credit_queue
        threading.Thread(target=self.credit_sender, args=(credit_queue,), daemon=True).start()
        threading.Thread(target=self._flush_loop, daemon=True).start()
        threading.Thread(target=self.caption_scheduler, daemon=True).start()
        threading.Thread(target=self.music_scheduler, daemon=True).start()

        self.send_event(
            "ready",
            protocol=1,
            audio_protocols=[1, AUDIO_PROTOCOL_VERSION],
            # ready.channels is the list of loaded resource ids (upstream
            # `[r.id for r in resources]`), hence "police_unified"; a caption's
            # source_kind for police dispatch lines is "police".
            channels=list(self.resource_ids),
            npc_modes=["precision", "completion"],
            reports_resource_status=True,
            language="zh-Hans",
        )
        # The real worker reports resource_status after the first load; keep a
        # short delay so consumers must actually process the event stream.
        if not self.stop.wait(0.12):
            self.send_event(
                "resource_status", loaded=len(self.resource_ids), loading=0, issues=[], language="zh-Hans"
            )

        exit_code = 0
        try:
            while True:
                raw = _read_exact(fd, HEADER.size, eof=True)
                if raw is None:
                    with self.lock:
                        self.record["received"]["eof"] = True
                        self.record["exit_reason"] = self.record["exit_reason"] or "eof"
                    break
                magic, kind, epoch, playout_us, size, reserved = HEADER.unpack(raw)
                if magic != MAGIC:
                    raise ProtocolError(f"invalid VASR magic {magic:#010x}")
                if reserved != 0:
                    raise ProtocolError("VASR reserved field must be 0")
                if size > MAX_PAYLOAD:
                    raise ProtocolError(f"VASR payload {size} exceeds {MAX_PAYLOAD}")
                if kind not in KIND_NAMES:
                    raise ProtocolError(f"unknown VASR frame kind {kind}")
                payload = _read_exact(fd, size) if size else b""
                if kind == AUDIO:
                    if size == 0 or size % 4:
                        raise ProtocolError("AUDIO payload must be a non-empty whole number of float32 samples")
                    self.on_audio(epoch, playout_us, payload)
                else:
                    if kind != CONFIG and size:
                        raise ProtocolError(f"{KIND_NAMES[kind]} frame must not carry a payload")
                    if kind == CONFIG:
                        with self.lock:
                            self.record["received"]["config"] += 1
                        self.on_config(epoch, payload)
                    elif kind == RESET:
                        self.on_reset(epoch)
                    elif kind == GAP:
                        with self.lock:
                            self.record["received"]["gap"] += 1
                    elif kind == QUIT:
                        with self.lock:
                            self.record["received"]["quit"] += 1
                            self.record["exit_reason"] = "quit"
                        break
                self.flush()
        except ProtocolError as exc:
            with self.lock:
                self.record["protocol_errors"].append(str(exc))
                self.record["exit_reason"] = "protocol_error"
                self.record["exit_code"] = 2
            self.log(f"protocol error: {exc}")
            exit_code = 2
        except OSError as exc:
            with self.lock:
                self.record["protocol_errors"].append(f"stdin OSError: {exc}")
                self.record["exit_reason"] = "stdin_error"
                self.record["exit_code"] = 1
            exit_code = 1
        finally:
            self.stop.set()
            try:
                credit_queue.put_nowait(None)
            except Exception:
                pass
            with self.lock:
                if self.record["exit_code"] is None:
                    self.record["exit_code"] = exit_code
                if self.record["exit_reason"] is None:
                    self.record["exit_reason"] = "normal"
            self.flush(True)
            self.log(f"exit {exit_code} reason={self.record['exit_reason']}")
        return exit_code


def _read_exact(fd: int, size: int, eof: bool = False):
    data = bytearray()
    while len(data) < size:
        chunk = os.read(fd, size - len(data))
        if not chunk:
            if eof and not data:
                return None
            raise ProtocolError("truncated VASR frame")
        data.extend(chunk)
    return bytes(data)


# -- helpers for test harnesses --------------------------------------------

def encode_frame(kind: int, epoch: int, playout_us: int, payload: bytes = b"") -> bytes:
    if len(payload) > MAX_PAYLOAD:
        raise ValueError("payload too large")
    return HEADER.pack(MAGIC, kind, epoch, playout_us, len(payload), 0) + payload


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(description="VeyraSub mock veyra-worker", add_help=True)
    p.add_argument("positional", nargs="*", help="ignored (e.g. veyra-worker)")
    p.add_argument("--resources", default=None, help="ignored: Rust passes the filtered manifest")
    p.add_argument("--language", default="zh-Hans", help="ignored")
    p.add_argument("--record", default=None, help="JSON stats output path")
    p.add_argument("--captions", default=None, help="off | auto[:hold_s] | hold:<name>")
    p.add_argument("--music", default=None,
                   help="off | auto[:step_s] | hold:intro|<index> | expire | instrumental")
    p.add_argument("--event-key", choices=["event", "type", "both"], default=None)
    p.add_argument("--credit-delay-ms", type=int, default=None)
    p.add_argument("--no-credit", action="store_true")
    p.add_argument("--die-after-audio", type=int, default=None)
    p.add_argument("--log", default=None)
    return p


def _default_record_path() -> Path:
    cwd = Path.cwd()
    if (cwd / "runtime").is_dir():
        return cwd / "runtime" / "mock_record.json"
    return cwd / "mock_record.json"


def main(argv=None) -> int:
    argv = list(sys.argv[1:] if argv is None else argv)
    args, unknown = build_parser().parse_known_args(argv)
    # Be liberal: Rust may add future flags.  Record them only via argv.
    _ = unknown

    env = os.environ
    if args.record is None:
        args.record = env.get("VEYRASUB_MOCK_RECORD")
    if args.captions is None:
        args.captions = env.get("VEYRASUB_MOCK_CAPTIONS", "off")
    if args.music is None:
        args.music = env.get("VEYRASUB_MOCK_MUSIC", "off")
    if args.event_key is None:
        args.event_key = env.get("VEYRASUB_MOCK_EVENT_KEY", "event")
    if args.credit_delay_ms is None:
        try:
            args.credit_delay_ms = int(env.get("VEYRASUB_MOCK_CREDIT_DELAY_MS", "0"))
        except ValueError:
            args.credit_delay_ms = 0
    if not args.no_credit:
        args.no_credit = env.get("VEYRASUB_MOCK_NO_CREDIT", "") in ("1", "true", "yes", "on")
    if args.die_after_audio is None:
        try:
            args.die_after_audio = int(env.get("VEYRASUB_MOCK_DIE_AFTER_AUDIO", "0")) or None
        except ValueError:
            args.die_after_audio = None
    log_path = args.log or env.get("VEYRASUB_MOCK_LOG")

    record_path = Path(args.record) if args.record else _default_record_path()
    record_path = record_path.resolve()
    worker = MockWorker(args, record_path, Path(log_path) if log_path else None)
    return worker.run()


if __name__ == "__main__":
    sys.exit(main())
