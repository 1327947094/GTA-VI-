"""Focused regression tests for VeyraSub's radio-speech anchor memory.

Run with the bundled runtime:
    runtime\\python.exe tests\\radio_first_sentence_test.py

A radio reference recording is a whole episode (typically minutes long). DJ
talk can return after music, a song intro or a pause much longer than the
generic 2 s track_memory. The BroadcastSpeechTracker keeps its confirmed
playhead for the whole recording (bounded by the reference's source_end), so
the returning line is a continuation and locks on its first hit. New episodes
and replayed/relocated occurrences still need the normal two-hit confirmation.
"""
import sys
import unittest
from dataclasses import replace
from pathlib import Path

import numpy as np

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "runtime" / "app"))

from gamesub.config import Config
from gamesub.fingerprint import Evidence, Match
from gamesub.live import Display, Engine
from gamesub.music import MusicTracker, song_snapshot
from gamesub.tracker import BroadcastSpeechTracker

EPISODE = "radio-episode-a"
EPISODE_SECONDS = 703.85


def hit(now, pos, audio_id=EPISODE, age=0.1, switch=False):
    return Evidence(
        discovery=Match(audio_id, pos, now, 0.95, 31, 1, age),
        can_switch=switch,
        can_confirm_switch=True,
    )


class RadioAnchorMemoryTest(unittest.TestCase):
    def setUp(self):
        # Production defaults: window 2.35, interval 0.5, confirm 2, track_memory 2.0.
        self.cfg = Config()
        self.tracker = BroadcastSpeechTracker(self.cfg)

    def lock(self, audio_id=EPISODE, pos=100.0, start=2.0):
        self.tracker.update(hit(start, pos, audio_id), start)
        self.tracker.update(hit(start + 0.5, pos + 0.5, audio_id), start + 0.5)
        line = self.tracker.line
        self.assertEqual(line.state, "LOCKED")
        self.assertEqual(line.audio_id, audio_id)
        # Engine._apply_evidence stamps the matched reference duration.
        line = replace(line, source_end=line.stamp + EPISODE_SECONDS - line.pos)
        self.tracker.line = self.tracker.anchor = line
        return line

    def assert_first_hit_locks(self, now, audio_id=EPISODE, pos=None):
        if pos is None:
            # Expected projection after the gap: lock ended at pos at stamp.
            pos = 100.5 + (now - 2.5)
        line = self.tracker.update(hit(now, pos, audio_id), now)
        self.assertEqual(line.state, "LOCKED", f"first returning hit at {now}s must lock")
        self.assertEqual(line.audio_id, audio_id)
        return line

    def test_song_intro_then_radio_first_line_locks_on_first_hit(self):
        self.lock()  # stamp 2.5, pos 100.5, episode ends at ~706.35
        # A song intro plays for 18 s: non-radio audio, no radio discovery.
        for i in range(36):
            now = 3.0 + i * 0.5
            self.tracker.update(Evidence(), now)
        # Radio line returns at its projected position: one hit is enough and
        # the lock uses the existing revision (initial lock was revision 1).
        line = self.assert_first_hit_locks(21.5)
        self.assertEqual(line.revision, 1)

    def test_first_sentence_after_song_end_locks_on_first_hit(self):
        self.lock()
        # A full three-minute song in between (much longer than 2 s track_memory).
        for i in range(360):
            now = 3.0 + i * 0.5
            self.tracker.update(Evidence(), now)
        self.assert_first_hit_locks(183.5)

    def test_long_silence_keeps_anchor_for_the_rest_of_the_episode(self):
        self.lock()
        # Silent windows clear the display line but must keep the anchor.
        for now in (3.0, 5.0, 8.0, 15.0, 30.0, 60.0):
            self.tracker.update(Evidence(), now, silent=True)
            self.assertEqual(self.tracker.line.state, "LOST")
        self.assert_first_hit_locks(60.5)

    def test_anchor_expires_after_the_reference_recording_ends(self):
        line = self.lock()
        end = line.source_end
        self.tracker.update(Evidence(), end - 0.1, silent=True)
        # Just after the episode the same id at a new position is a new
        # occurrence: it must not lock on the first hit.
        now = end + 0.5
        first = self.tracker.update(hit(now, 10.0), now)
        self.assertNotEqual(first.state, "LOCKED")
        second = self.tracker.update(hit(now + 0.5, 10.5), now + 0.5)
        self.assertEqual(second.state, "LOCKED")
        self.assertEqual(second.audio_id, EPISODE)

    def test_replayed_same_episode_at_a_jumped_position_needs_two_hits(self):
        self.lock()  # projected ~112 at t=14; a strong new discovery can switch
        first = self.tracker.update(hit(14.0, 10.0, switch=True), 14.0)
        self.assertNotEqual(first.state, "LOCKED")
        self.assertEqual(first.state, "SWITCHING")
        self.assertIsNone(first.audio_id)
        second = self.tracker.update(hit(14.5, 10.5, switch=True), 14.5)
        self.assertEqual(second.state, "LOCKED")
        self.assertAlmostEqual(second.pos, 10.5)

    def test_new_episode_still_needs_two_hits(self):
        self.lock()
        for now in (5.0, 10.0, 20.0):
            self.tracker.update(Evidence(), now)
        first = self.tracker.update(hit(20.5, 3.0, "radio-episode-b", switch=True), 20.5)
        self.assertNotEqual(first.state, "LOCKED")
        self.assertEqual(first.state, "SWITCHING")
        self.assertIsNone(first.audio_id)
        second = self.tracker.update(hit(21.0, 3.5, "radio-episode-b", switch=True), 21.0)
        self.assertEqual(second.state, "LOCKED")
        self.assertEqual(second.audio_id, "radio-episode-b")
        self.assertEqual(second.revision, 2)

    def test_continuation_evidence_locks_immediately_without_discovery(self):
        self.lock()
        for now in (3.0, 10.0, 40.0):
            self.tracker.update(Evidence(), now)
        cont = Evidence(continuation=Match(EPISODE, 138.0, 40.5, 0.9, 20, 1, 0.1))
        line = self.tracker.update(cont, 40.5)
        self.assertEqual(line.state, "LOCKED")
        self.assertEqual(line.audio_id, EPISODE)


METADATA = {"title": "Song", "artist": "Artist", "instrumental": False}
CUES = [(i, i + 0.98, f"Line {i}", f"翻译{i}", "") for i in range(40)]


class RadioStationSwitchMusicTest(unittest.TestCase):
    """Switching stations must not leave the previous song's lyrics up."""

    def setUp(self):
        self.tracker = MusicTracker(Config(window=6, warmup=2.35))

    def lock(self, audio_id="song-a", pos=100.0):
        self.tracker.update(Evidence(
            discovery=Match(audio_id, pos, 2.0, 0.95, 31, 1, 4.3), can_switch=True), 2.0)
        self.tracker.update(Evidence(
            discovery=Match(audio_id, pos + 0.5, 2.5, 0.95, 31, 1, 4.3), can_switch=True), 2.5)
        self.assertEqual(self.tracker.line.state, "LOCKED")
        self.assertEqual(self.tracker.line.audio_id, audio_id)

    def song(self, now):
        return song_snapshot(METADATA, CUES, self.tracker.line, 180.0, 0.0, now)

    def test_confirmed_new_station_candidate_clears_old_lyrics_without_lock(self):
        self.lock("song-a", 100.0)
        self.assertIsNotNone(self.song(3.0))
        # New station's recording discovered (different audio_id). First hit is
        # still a lone candidate: the old song stays briefly visible.
        new = lambda pos, now: Evidence(
            discovery=Match("song-b", pos, now, 0.8, 12, 1, 0.1), can_switch=False)
        self.tracker.update(new(5.0, 3.0), 3.0)
        self.assertEqual(self.tracker.line.audio_id, "song-a")
        self.assertIsNotNone(self.song(3.1))
        # Two consistent hits confirm it is a different song. Even when it
        # cannot lock yet (can_lock=False), the old lyrics must not linger for
        # the 30 s hold.
        evidence = Evidence(
            discovery=Match("song-b", 5.5, 3.5, 0.8, 12, 1, 0.1),
            can_switch=False, can_lock=False)
        self.tracker.update(evidence, 3.5)
        self.assertNotEqual(self.tracker.line.audio_id, "song-a")
        self.assertNotEqual(self.tracker.line.state, "LOCKED")
        self.assertIsNone(self.song(3.6))

    def test_switch_to_unrelated_audio_drops_old_song_after_short_grace(self):
        # Model a station change: a silent gap, then non-silent audio that is
        # neither the old song nor any new locked/discovered song.
        self.lock("song-a", 100.0)
        self.tracker.update(Evidence(), 3.0, silent=True)
        self.tracker.update(Evidence(), 3.5, silent=True)
        self.assertIsNotNone(self.song(3.6), "during the silent gap the old song still holds")
        # New station audio starts at 4.0 and stays unsupported.
        self.tracker.update(Evidence(), 4.0)
        self.assertIsNotNone(self.song(4.1), "still inside the short after-silence grace")
        self.tracker.update(Evidence(), 5.0)
        self.tracker.update(Evidence(), 6.0)
        self.assertIsNone(self.song(6.1))
        self.assertNotEqual(self.tracker.line.state, "LOCKED")


class _FakeDB:
    def execute(self, *_args):
        return self

    def fetchone(self):
        return (None,)


class _FakeLib:
    """Only the surface Engine.step/_apply_evidence touches, no real index."""

    def __init__(self, script):
        self.cfg = Config()
        self.candidate_ttl = 0.0
        self.audio_channel_mask = 0
        self.tracks = {1: ("audio_x", "Radio Show", EPISODE_SECONDS)}
        self.by_id = {EPISODE: 1}
        self.db = _FakeDB()
        self.script = script
        self.seen_expected = []

    def cues(self, _audio_id):
        return []

    def evidence(self, _y, end, expected, _elapsed):
        self.seen_expected.append((end, expected))
        return self.script.get(end, Evidence())


class RadioEngineIntegrationTest(unittest.TestCase):
    """The real Engine path stamps the reference duration on source_end and
    hands `expected` to discovery; the returning first line must lock on one
    hit after a long song intro."""

    def test_engine_first_line_after_long_intro_locks_without_second_hit(self):
        projected = 100.5 + (20.5 - 2.5)
        script = {
            2.0: Evidence(discovery=Match(EPISODE, 100.0, 2.0, 0.95, 31, 1, 0.0, reference_id=EPISODE)),
            2.5: Evidence(discovery=Match(EPISODE, 100.5, 2.5, 0.95, 31, 1, 0.0, reference_id=EPISODE)),
            20.5: Evidence(discovery=Match(EPISODE, projected, 20.5, 0.95, 31, 1, 0.0, reference_id=EPISODE)),
        }
        lib = _FakeLib(script)
        display = Display()
        engine = Engine(lib, display, speech_channel=True)
        pcm = np.full(round(11025 * 2.35), 0.1, dtype=np.float32)
        for end in (2.0, 2.5, 3.0, 5.0, 10.0, 15.0, 20.0, 20.5):
            engine.step(pcm, end)
            expected = lib.seen_expected[-1][1]
            if 3.0 <= end <= 20.0:
                self.assertIsNotNone(expected, f"anchor lost before {end}s")
            if end == 2.5:
                line = display.line
                self.assertEqual(line.state, "LOCKED")
                # Engine stamps the full 703.85 s episode duration.
                self.assertAlmostEqual(line.source_end, 2.5 + EPISODE_SECONDS - 100.5)
            if end == 20.5:
                self.assertEqual(expected[0], EPISODE)
                self.assertAlmostEqual(expected[1], projected)
                self.assertEqual(display.line.state, "LOCKED")
                self.assertEqual(display.line.audio_id, EPISODE)
                self.assertEqual(display.line.revision, 1)  # no second-hit increment

    def test_compact_radio_match_bounds_anchor_without_reference_id(self):
        # Compact radio libraries address their reference by audio_id directly;
        # the real fingerprint Match carries no reference_id. The anchor must
        # still expire with the reference recording instead of projecting forever.
        script = {
            2.0: Evidence(discovery=Match(EPISODE, 1.0, 2.0, 0.95, 31, 1, 0.0)),
            2.5: Evidence(discovery=Match(EPISODE, 1.5, 2.5, 0.95, 31, 1, 0.0)),
        }
        lib = _FakeLib(script)
        lib.tracks = {1: (EPISODE, "Radio speech clip", 7.5)}
        display = Display()
        engine = Engine(lib, display, speech_channel=True)
        pcm = np.full(round(11025 * 2.35), 0.1, dtype=np.float32)
        engine.step(pcm, 2.0)
        engine.step(pcm, 2.5)
        line = display.line
        self.assertEqual(line.state, "LOCKED")
        self.assertEqual(line.audio_id, EPISODE)
        self.assertAlmostEqual(line.source_end, 2.5 + 7.5 - 1.5)
        self.assertIsNotNone(engine.tracker.expected(8.0))
        engine.step(pcm, 9.0)
        self.assertIsNone(lib.seen_expected[-1][1])


if __name__ == "__main__":
    unittest.main(verbosity=2)
