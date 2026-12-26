"""Focused tests for VeyraSub's search-stage acceleration and radio hand-off.

Run with the bundled runtime:
    runtime\\python.exe tests\\search_cadence_test.py
"""
import sys
import threading
import types
import unittest
from pathlib import Path

import numpy as np

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "runtime" / "app"))

from gamesub.config import Config
from gamesub.fingerprint import Evidence, Match
from gamesub.live import Display, Engine
from gamesub.multi import (Channel, MultiEngine, MUSIC_SEARCH_BUDGET, RADIO_MUSIC_LEAD,
                           RADIO_SEARCH_BUDGET, RADIO_YIELD_SECONDS, SEARCH_INTERVAL)
from gamesub.police_metadata import PoliceState
from gamesub.tracker import Timeline
from gamesub.veyra_worker import _stream_cadence


class _Continuity:
    def __init__(self, playing=True):
        self.playing = playing


class _Tracker:
    def __init__(self, line, anchor):
        self.line = line
        self.anchor = anchor
        self.reason = "searching"


class _Engine:
    def __init__(self, line, anchor, playing=True, duration=180.0):
        self.tracker = _Tracker(line, anchor)
        self.continuity = _Continuity(playing)
        self.d = Display()
        self.d.duration = duration


def _channel(resource_id, engine, peer=None):
    channel = Channel.__new__(Channel)
    channel.resource = types.SimpleNamespace(id=resource_id)
    channel.engine = engine
    channel.search_peer = peer
    channel.base_interval = 0.5
    channel.interval = 0.5
    channel.last_lock_end = None
    channel.music_until = None
    channel.music_ended_at = None
    channel.music_end_mark = None
    channel._was_playing = False
    channel._fast_active = False
    channel._fast_start = None
    return channel


class SearchCadenceTest(unittest.TestCase):
    def test_presets_follow_active_resources_and_bound_game_work(self):
        engine = _Engine(Timeline(), None)
        music = _channel("music", engine)
        radio = _channel("radio", engine)
        group = types.SimpleNamespace(channels=[radio, music])
        MultiEngine._link_search_peers(group)
        music.music_until = 200.
        for end in (1., 30.):
            radio._update_search_state(engine, end)
            self.assertEqual(radio.interval, .25)
        radio.last_full_search = 30.
        self.assertTrue(radio._short_search(30.25))
        self.assertFalse(radio._short_search(30.5))
        group.channels.extend([_channel("npc", engine), _channel("police_unified", engine)])
        MultiEngine._link_search_peers(group)
        radio._update_search_state(engine, 31.)
        self.assertEqual(radio.interval, .5)
        self.assertFalse(music.music_mode)
        music.published = engine.d
        music.pending = None
        music._fast_active = True
        music.last_full_search = 31.
        self.assertFalse(music._short_search(32.))
        npc = group.channels[2]
        npc.published = Display()
        npc.published.work_ms = 260.
        self.assertTrue(music._short_search(33.))
        self.assertFalse(music._short_search(33.5))
        music._update_search_state(engine, 33.5)
        self.assertEqual(music.interval, .5)
        npc.published.work_ms = 50.
        music._update_search_state(engine, 33.75)
        self.assertEqual(music.interval, .25)
        engine.d.work_ms = 300.
        self.assertTrue(music._short_search(35.))
        music._update_search_state(engine, 35.)
        self.assertEqual(music.interval, .5)

    def test_music_search_uses_quarter_second_until_budget(self):
        engine = _Engine(Timeline("LOST"), None)
        channel = _channel("music", engine)
        channel._update_search_state(engine, 10.0)
        self.assertTrue(channel._fast_active)
        self.assertEqual(channel.interval, SEARCH_INTERVAL)
        channel._update_search_state(engine, 10.0 + MUSIC_SEARCH_BUDGET - 0.01)
        self.assertEqual(channel.interval, SEARCH_INTERVAL)
        channel._update_search_state(engine, 10.0 + MUSIC_SEARCH_BUDGET)
        self.assertFalse(channel._fast_active)
        self.assertEqual(channel.interval, 0.5)

    def test_music_lock_restores_tracking_cadence_and_publishes_end(self):
        line = Timeline("LOCKED", "song-a", 10.0, 20.0, 50.0)
        engine = _Engine(line, line, duration=180.0)
        channel = _channel("music", engine)
        channel._update_search_state(engine, 20.0)
        self.assertFalse(channel._fast_active)
        self.assertEqual(channel.interval, 0.5)
        self.assertEqual(channel.last_lock_end, 20.0)
        self.assertAlmostEqual(channel.music_until, 20.0 + 180.0 - 10.0)

    def test_music_stop_disables_fast_search(self):
        engine = _Engine(Timeline("LOST"), None, playing=False)
        channel = _channel("music", engine)
        channel._update_search_state(engine, 10.0)
        self.assertFalse(channel._fast_active)
        self.assertEqual(channel.interval, 0.5)
        self.assertIsNone(channel.music_until)

    def test_radio_waits_while_music_plays_then_searches_fast_near_song_end(self):
        music_engine = _Engine(Timeline("LOCKED", "song-a", 10.0, 20.0, 50.0), None, duration=180.0)
        music = _channel("music", music_engine)
        music.music_until = 190.0
        radio_engine = _Engine(Timeline("LOST"), None)
        radio = _channel("radio", radio_engine, peer=music)
        radio._update_search_state(radio_engine, 100.0)  # far from song end
        self.assertFalse(radio._fast_active)
        self.assertEqual(radio.interval, 0.5)
        radio._update_search_state(radio_engine, 190.0 - RADIO_MUSIC_LEAD - 0.01)
        self.assertFalse(radio._fast_active)  # still just before the lead window
        radio._update_search_state(radio_engine, 190.0 - RADIO_MUSIC_LEAD)
        self.assertTrue(radio._fast_active)
        self.assertEqual(radio.interval, SEARCH_INTERVAL)
        # Budget expires while music is still not locked.
        radio._update_search_state(radio_engine,
                                   190.0 - RADIO_MUSIC_LEAD + RADIO_SEARCH_BUDGET)
        self.assertFalse(radio._fast_active)
        self.assertEqual(radio.interval, 0.5)

    def test_radio_fresh_lock_restores_tracking_cadence(self):
        radio_engine = _Engine(Timeline("LOST"), None)
        radio = _channel("radio", radio_engine)
        radio._update_search_state(radio_engine, 10.0)
        self.assertTrue(radio._fast_active)
        line = Timeline("LOCKED", "radio-x", 3.0, 10.5, 20.0)
        radio_engine.tracker.line = line
        radio_engine.tracker.anchor = line
        radio._update_search_state(radio_engine, 10.5)
        self.assertFalse(radio._fast_active)
        self.assertEqual(radio.interval, 0.5)
        self.assertEqual(radio.last_lock_end, 10.5)

    def test_music_song_end_opens_post_song_window(self):
        line = Timeline("LOCKED", "song-a", 10.0, 20.0, 50.0)
        engine = _Engine(line, line, playing=True, duration=180.0)
        music = _channel("music", engine)
        music._update_search_state(engine, 20.0)
        self.assertAlmostEqual(music.music_until, 190.0)
        self.assertIsNone(music.music_ended_at)
        # The scheduled end of the locked song has passed.
        music._update_search_state(engine, 190.25)
        self.assertIsNone(music.music_until)
        self.assertAlmostEqual(music.music_ended_at, 190.0)
        # A song that stops before its scheduled end also opens the window.
        engine2 = _Engine(line, line, playing=True, duration=180.0)
        music2 = _channel("music", engine2)
        music2._update_search_state(engine2, 20.0)
        engine2.continuity.playing = False
        music2._update_search_state(engine2, 100.0)
        self.assertAlmostEqual(music2.music_ended_at, 100.0)

    def test_radio_keeps_fast_cadence_through_opening_talk_after_song(self):
        music = _channel("music", _Engine(Timeline("LOST"), None, playing=False))
        music.music_ended_at = 100.0
        radio_engine = _Engine(Timeline("LOST"), None)
        radio = _channel("radio", radio_engine, peer=music)
        radio._update_search_state(radio_engine, 101.0)
        self.assertTrue(radio._fast_active)
        self.assertEqual(radio.interval, SEARCH_INTERVAL)
        # A locked first clip must not drop the cadence for the next clips.
        line = Timeline("LOCKED", "radio-x", 1.0, 102.0, 110.0)
        radio_engine.tracker.line = line
        radio_engine.tracker.anchor = line
        radio._update_search_state(radio_engine, 102.0)
        self.assertTrue(radio._fast_active)
        self.assertEqual(radio.interval, SEARCH_INTERVAL)
        radio._update_search_state(radio_engine, 100.0 + RADIO_SEARCH_BUDGET)
        self.assertFalse(radio._fast_active)
        self.assertEqual(radio.interval, 0.5)


class StreamCadenceTest(unittest.TestCase):
    def _resource(self, resource_id, **kw):
        return types.SimpleNamespace(id=resource_id, config=Config(**kw), conversations=None)

    def test_radio_and_music_only_supply_quarter_second_capture_ticks(self):
        resources = [self._resource("radio", window=2.35, interval=0.5, warmup=1.5),
                     self._resource("music", window=6.0, interval=0.5, warmup=2.35)]
        cfg = _stream_cadence(resources, types.SimpleNamespace(channels=[], provider=None))
        self.assertEqual(cfg.interval, SEARCH_INTERVAL)

    def test_dialogue_and_police_fast_capture_unchanged(self):
        npc = types.SimpleNamespace(id="npc", config=Config(window=2.35, interval=0.5, warmup=1.5),
                                    conversations=object())
        resources = [self._resource("radio", window=2.35, interval=0.5, warmup=1.5), npc]
        cfg = _stream_cadence(resources, types.SimpleNamespace(channels=[], provider=None))
        self.assertEqual(cfg.interval, 0.125)
        provider = types.SimpleNamespace(fast_scan=True)
        cfg = _stream_cadence(resources, types.SimpleNamespace(channels=[], provider=provider))
        self.assertEqual(cfg.interval, 0.125)


class ChannelTickTest(unittest.TestCase):
    def _channel(self, interval):
        channel = Channel.__new__(Channel)
        channel.resource = types.SimpleNamespace(id="radio", priority=30)
        channel.cv = threading.Condition()
        channel.closed = False
        channel.error = ""
        channel.broadcast = None
        channel.npc_probe_capable = False
        channel.interval = interval
        channel.warmup = 1.5
        channel.last_submitted = None
        channel.pending = None
        channel.focus_pending = False
        channel.replaced_windows = 0
        channel.mission_waiting = False
        channel.media_due = None
        channel.media_check = None
        channel.generation = 0
        return channel

    def _window(self, end):
        samples = np.zeros(round(2.0 * 11025), dtype=np.float32)
        return types.SimpleNamespace(end=end, samples=samples, rate=11025)

    def test_fast_radio_accepts_quarter_second_capture_ticks(self):
        channel = self._channel(SEARCH_INTERVAL)
        accepted = []
        for end in (10.0, 10.125, 10.25, 10.375, 10.5):
            channel.submit(self._window(end))
            if channel.last_submitted == end:
                accepted.append(end)
        self.assertEqual(accepted, [10.0, 10.25, 10.5])

    def test_normal_radio_ignores_quarter_second_ticks(self):
        channel = self._channel(0.5)
        accepted = []
        for end in (10.0, 10.125, 10.25, 10.375, 10.5):
            channel.submit(self._window(end))
            if channel.last_submitted == end:
                accepted.append(end)
        self.assertEqual(accepted, [10.0, 10.5])


class _FakeLib:
    def __init__(self):
        self.cfg = Config(window=6.0, warmup=0.75, interval=0.5)
        self.audio_channel_mask = 0
        self.calls = []

    def evidence(self, y, end, expected=None, elapsed=None):
        self.calls.append(round(len(y) / self.cfg.rate, 3))
        return Evidence()


class EngineSearchQueryTest(unittest.TestCase):
    def _tone(self, seconds, rate=11025):
        t = np.arange(round(seconds * rate), dtype="float64") / rate
        return (0.1 * np.sin(2 * np.pi * 440 * t)).astype("float32")

    def test_music_fast_tick_queries_only_short_tail(self):
        lib = _FakeLib()
        engine = Engine(lib, Display(), song_channel=True)
        y = self._tone(6.0)
        engine.step(y, 10.0, fast=True)
        self.assertEqual(lib.calls, [1.5])
        lib.calls.clear()
        engine.step(y, 10.5, fast=False)
        self.assertEqual(lib.calls, [1.5, 6.0])

    def test_radio_fast_tick_queries_short_tail_and_normal_tick_full_window(self):
        lib = _FakeLib()
        engine = Engine(lib, Display(), speech_channel=True)
        y = self._tone(2.35)
        engine.step(y, 10.0, fast=True)
        self.assertEqual(lib.calls, [1.5])
        lib.calls.clear()
        engine.step(y, 10.5, fast=False)
        self.assertEqual(lib.calls, [2.35])


class RadioYieldTest(unittest.TestCase):
    def _engine(self, last_lock_end):
        music = Channel.__new__(Channel)
        music.resource = types.SimpleNamespace(id="music", priority=15)
        music.cv = threading.RLock()
        music.published = Display()
        music.published.music = {"title": "Song", "artist": "Artist", "instrumental": False}
        music.published.cues = [(i, i + 0.9, f"Line {i}", "", "") for i in range(40)]
        music.published.duration = 180.0
        music.published.source_kind = "music"
        music.published.line = Timeline("LOCKED", "song-a", 10.0, 10.0, 40.0,
                                        Match("song-a", 10.0, 10.0, 0.95, 30, 1, 0.5))
        music.published.media_stereo_blocked = False
        music.last_lock_end = last_lock_end
        music.engine = types.SimpleNamespace(tracker=types.SimpleNamespace(reason="held_playing"))
        music.music = types.MethodType(Channel.music, music)
        music.captions = lambda now, offset: []
        music.error = ""
        music.processed_windows = 0
        music.replaced_windows = 0
        music.stream_stats = {}

        radio = Channel.__new__(Channel)
        radio.resource = types.SimpleNamespace(id="radio", priority=30)
        radio.cv = threading.RLock()
        radio.published = Display()
        radio.error = ""
        radio.processed_windows = 0
        radio.replaced_windows = 0
        radio.stream_stats = {}
        radio.caption = lambda now, offset, filter_stereo=True: {
            "channel": "radio", "priority": 30, "audio_id": "radio-x",
            "source_text": "Hello", "translated_text": "你好",
            "valid_until_us": int((now + 1.0) * 1e6),
            "capture_timestamp": now, "source_kind": "radio",
        }
        engine = MultiEngine.__new__(MultiEngine)
        engine.channels = [music, radio]
        engine.police = PoliceState()
        engine.discovery = None
        engine.rescue_discovery = None
        engine.offset = 0.0
        return engine

    def test_radio_speech_yields_music_after_one_second_without_music_confirmation(self):
        engine = self._engine(last_lock_end=10.0)
        # Music was confirmed 0.5 s ago: keep showing lyrics even while radio talks.
        snap = engine.snapshot(now=10.5)
        self.assertIsNotNone(snap["music"])
        # No music confirmation for more than RADIO_YIELD_SECONDS: hide music.
        snap = engine.snapshot(now=10.0 + RADIO_YIELD_SECONDS + 0.01)
        self.assertIsNone(snap["music"])
        self.assertEqual(snap["music_reason"], "radio_speech")
        self.assertTrue(snap["captions"])

    def test_music_stays_when_radio_not_talking(self):
        engine = self._engine(last_lock_end=10.0)
        engine.channels[1].caption = lambda now, offset, filter_stereo=True: None
        snap = engine.snapshot(now=20.0)
        self.assertIsNotNone(snap["music"])

    def test_music_hidden_reason_reports_natural_end(self):
        engine = self._engine(last_lock_end=10.0)
        engine.channels[1].caption = lambda now, offset, filter_stereo=True: None
        snap = engine.snapshot(now=180.0)
        self.assertIsNone(snap["music"])
        self.assertEqual(snap["music_reason"], "natural_end")


if __name__ == "__main__":
    unittest.main(verbosity=2)
