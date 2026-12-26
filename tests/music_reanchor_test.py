"""Focused tests for wide local song re-anchoring and fast NPC cadence.

Run with the bundled runtime:
    runtime\\python.exe tests\\music_reanchor_test.py
"""
import sys
import unittest
from pathlib import Path

import numpy as np

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "runtime" / "app"))

from gamesub.config import Config  # noqa: E402
from gamesub.conversation_completion import ConversationEngine  # noqa: E402
from gamesub.fingerprint import Evidence, Match  # noqa: E402
from gamesub.live import Display, Engine  # noqa: E402


def tone(seconds=6.0, rate=11025):
    t = np.arange(round(seconds * rate), dtype="float64") / rate
    return (0.05 * np.sin(2 * np.pi * 440 * t)).astype("float32")


class _FakeLib:
    def __init__(self):
        self.cfg = Config(window=6.0, warmup=2.35)
        self.audio_channel_mask = 0
        self.by_id = {}
        self.tracks = {}
        self.answer = Evidence()
        self.route = None
        self.evidence_calls = []
        self.reanchor_calls = []

    def evidence(self, y, end, expected=None, elapsed=None):
        self.evidence_calls.append(dict(end=end, seconds=round(len(y) / self.cfg.rate, 3),
                                        expected=expected, elapsed=elapsed))
        return self.answer

    def reanchor(self, y, audio_id, end, projected, radius=2.0):
        self.reanchor_calls.append(dict(audio_id=audio_id, end=end, projected=projected,
                                        radius=radius, seconds=round(len(y) / self.cfg.rate, 3),
                                        length=len(y)))
        if callable(self.route):
            return self.route(audio_id, end, projected, radius, y)
        return self.route


class LocalReanchorTest(unittest.TestCase):
    def _locked_engine(self):
        lib = _FakeLib()
        display = Display()
        display.duration = 180.0
        engine = Engine(lib, display, song_channel=True)
        engine.loaded = "song-a"
        original = Match("song-a", 5.0, 2.5, 0.95, 10, 0, 0.1)
        engine.tracker._lock(original, 5.0, 2.5)
        return engine, lib, original

    def test_engine_uses_wide_local_match_when_normal_evidence_is_missing(self):
        engine, lib, _ = self._locked_engine()
        measured = Match("song-a", 8.2, 5.0, 0.8, 10, 0, 0.1)
        lib.route = lambda audio_id, end, projected, radius, y: measured
        y = tone()
        engine.step(y, 5.0)
        self.assertEqual(len(lib.reanchor_calls), 1)
        call = lib.reanchor_calls[0]
        self.assertEqual(call["audio_id"], "song-a")
        self.assertEqual(call["end"], 5.0)
        self.assertAlmostEqual(call["projected"], 7.5)  # 5.0 + (5.0 - 2.5)
        self.assertEqual(call["radius"], 2.0)
        self.assertEqual(call["length"], len(y))  # full six-second wide window
        # Normal path first tried 1.5 s, then the full window, and found nothing.
        self.assertEqual([row["seconds"] for row in lib.evidence_calls], [1.5, 6.0])
        line = engine.tracker.line
        self.assertEqual(line.state, "LOCKED")
        self.assertEqual(line.audio_id, "song-a")
        self.assertEqual(line.pos, 8.2)  # adopted measured position, not slewed
        self.assertIs(line.match, measured)
        self.assertEqual(engine.tracker.last_confirmed_at, 5.0)
        self.assertEqual(engine.tracker.reason, "reanchored")
        self.assertIs(engine.tracker.line, engine.tracker.anchor)
        self.assertIs(engine.d.line, line)

    def test_stereo_reanchor_receives_one_full_length_audio_view(self):
        engine, lib, _ = self._locked_engine()
        samples = tone()
        checked = []
        def check_view(audio_id, end, projected, radius, y):
            np.testing.assert_array_equal(y, samples)
            checked.append(end)
        lib.route = check_view
        engine.step(np.column_stack((np.zeros_like(samples), samples)), 5.)
        self.assertEqual(checked, [5.])

    def test_normal_continuation_skips_wide_search(self):
        engine, lib, _ = self._locked_engine()
        lib.answer = Evidence(continuation=Match("song-a", 7.6, 5.0, 0.9, 10, 0, 0.1))
        lib.route = lambda *args: Match("song-a", 9.0, 5.0, 0.8, 10, 0, 0.1)
        engine.step(tone(), 5.0)
        self.assertEqual(lib.reanchor_calls, [])
        self.assertEqual([row["seconds"] for row in lib.evidence_calls], [1.5])
        line = engine.tracker.line
        self.assertEqual(line.state, "LOCKED")
        self.assertEqual(engine.tracker.last_confirmed_at, 5.0)
        # The normal continuation slews rather than jumping to the wide match.
        self.assertLess(line.pos, 7.7)

    def test_different_song_discovery_is_not_overridden_by_wide_old_match(self):
        engine, lib, _ = self._locked_engine()
        lib.answer = Evidence(discovery=Match("song-b", 3.0, 5.0, 0.95, 12, 0, 0.1))
        lib.route = lambda *args: Match("song-a", 8.2, 5.0, 0.8, 10, 0, 0.1)
        engine.step(tone(), 5.0)
        self.assertEqual(lib.reanchor_calls, [])
        self.assertEqual(engine.tracker.line.state, "LOCKED")
        self.assertEqual(engine.tracker.line.audio_id, "song-a")

    def test_ambiguous_evidence_skips_wide_search(self):
        engine, lib, _ = self._locked_engine()
        lib.answer = Evidence(ambiguous=True)
        lib.route = lambda *args: Match("song-a", 8.2, 5.0, 0.8, 10, 0, 0.1)
        engine.step(tone(), 5.0)
        self.assertEqual(lib.reanchor_calls, [])

    def test_wide_search_is_throttled_and_stops_with_hold_window(self):
        engine, lib, _ = self._locked_engine()
        lib.route = lambda *args: None
        y = tone()
        # Missing evidence starts fast cadence; wide attempts at most every 0.5 s.
        for end in (5.0, 5.25, 5.5, 5.75, 6.0):
            engine.step(y, end)
        self.assertEqual([row["end"] for row in lib.reanchor_calls], [5.0, 5.5, 6.0])
        # Exactly 30 s after the last confirmation the hint is no longer valid.
        self.assertIsNone(engine.tracker.reanchor_hint(32.5))


class _ConversationBase:
    def __init__(self):
        self.calls = []

    def step(self, y, end, fast=False):
        self.calls.append((y, end, fast))
        return "discovery"


class FastCadenceForwardingTest(unittest.TestCase):
    def test_conversation_engine_forwards_fast_cadence(self):
        engine = ConversationEngine.__new__(ConversationEngine)
        engine.base = _ConversationBase()
        engine._finish_step = lambda y, end, discovery, started: (end, discovery, started >= 0)
        self.assertEqual(engine.step(b"pcm", 10.0, fast=True), (10.0, "discovery", True))
        self.assertEqual(engine.base.calls, [(b"pcm", 10.0, True)])
        engine.step(b"pcm2", 10.25)
        self.assertEqual(engine.base.calls[-1], (b"pcm2", 10.25, False))


if __name__ == "__main__":
    unittest.main(verbosity=2)
