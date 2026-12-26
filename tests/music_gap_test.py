"""Regression tests for VeyraSub's music-presentation patch.

Run with the bundled runtime (numpy is required by gamesub):
    runtime\\python.exe tests\\music_gap_test.py

VeyraSub holds the last confirmed song timeline for at most 30 s from the
latest confirmation (any accepted lock/continuation).  Intro/instrumental
breaks and an unconfirmed new-song candidate keep the old song highlighted and
advancing; a confirmed new lock replaces it immediately and the song's natural
end (line.stamp + duration - line.pos) still clears the snapshot on time.

0.6.1: the snapshot cue window is bounded to eight text cues (up to three
before the center, the center, up to four after it) so the interface can keep
its N+1 queue for 1..7 visible lyric lines.
"""
import math
import sys
import unittest
from pathlib import Path

import numpy as np

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "runtime" / "app"))

from gamesub.config import Config
from gamesub.continuity import AudioContinuity
from gamesub.fingerprint import Evidence, Match
from gamesub.live import Display
from gamesub.music import MusicTracker, song_snapshot

METADATA = {"title": "Song", "artist": "Artist", "instrumental": False}
CUES = [(i, i + 0.85, f"Line {i}", f"翻译{i}", "") for i in range(40)]
# Longer cue coverage for tests that keep the clock running for ~30 s.
HOLD_CUES = [(i, i + 0.98, f"Line {i}", f"翻译{i}", "") for i in range(40)]
DURATION = 180.0


def hit(now, pos, audio_id="song-a", age=4.3):
    return Evidence(
        discovery=Match(audio_id, pos, now, 0.95, 31, 1, age),
        can_switch=True,
    )


class MusicGapTest(unittest.TestCase):
    def setUp(self):
        self.tracker = MusicTracker(Config(window=6, warmup=2.35))

    def lock(self, audio_id="song-a", pos=10.0, age=4.3):
        self.tracker.update(hit(2.0, pos, audio_id, age), 2.0)
        self.tracker.update(hit(2.5, pos + 0.5, audio_id, age), 2.5)
        self.assertEqual(self.tracker.line.state, "LOCKED")
        self.assertEqual(self.tracker.line.audio_id, audio_id)
        return self.tracker.line

    def test_confirmed_song_holds_for_thirty_seconds(self):
        line = self.lock("song-a", 0.0)  # last confirmation at 2.5 s
        self.assertEqual(self.tracker.last_confirmed_at, 2.5)
        self.assertAlmostEqual(line.expires, 2.5 + 30.0)
        for now in (3.0, 8.0, 15.0, 25.0, 32.4):  # 29.9 s after confirmation
            self.tracker.update(Evidence(), now)
            self.assertEqual(self.tracker.line.state, "LOCKED")
            self.assertEqual(self.tracker.line.audio_id, "song-a")
            song = song_snapshot(METADATA, HOLD_CUES, self.tracker.line, DURATION, 0.0, now)
            self.assertIsNotNone(song, f"song vanished {now - 2.5:.1f}s after confirmation")
            expected = int(0.5 + now - 2.5)
            self.assertEqual(song["current_index"], expected)
            self.assertEqual([c["index"] for c in song["cues"]],
                             list(range(max(0, expected - 3), min(40, expected + 5))))
        # 29.9 s after the last confirmation is still inside the hold window;
        # the deadline itself (30.0 s) already clears the snapshot.
        self.assertIsNotNone(song_snapshot(METADATA, HOLD_CUES, self.tracker.line, DURATION, 0.0, 32.4))
        self.assertIsNone(song_snapshot(METADATA, HOLD_CUES, self.tracker.line, DURATION, 0.0, 32.5))
        # 30.1 s after the last confirmation the tracker returns super's result.
        self.tracker.update(Evidence(), 32.6)
        self.assertEqual(self.tracker.line.state, "LOST")
        self.assertIsNone(song_snapshot(METADATA, HOLD_CUES, self.tracker.line, DURATION, 0.0, 32.6))

    def test_four_second_evidence_gap_keeps_music_active_and_advancing(self):
        line = self.lock()  # pos 10.5 at 2.5
        self.assertAlmostEqual(line.expires, 2.5 + 30.0)
        for now in (3.0, 3.5, 4.0, 4.5, 5.0, 5.5, 6.0, 12.0, 20.0):
            self.tracker.update(Evidence(), now)
            song = song_snapshot(METADATA, CUES, self.tracker.line, DURATION, 0.0, now + 0.1)
            self.assertIsNotNone(song, f"lyrics vanished at {now}s")
            current = int(10.5 + now + 0.1 - 2.5)
            self.assertEqual(song["current_index"], current)
            self.assertEqual([c["index"] for c in song["cues"]],
                             list(range(max(0, current - 3), min(40, current + 5))))

    def test_interline_gap_highlights_last_played_line(self):
        line = self.lock()
        # At 2.9 s the position is 10.9: cue 10 ended at 10.85 and cue 11
        # starts at 11.0. The last played cue stays highlighted and the
        # upcoming verse is shown as the dimmed "after" neighbor.
        song = song_snapshot(METADATA, CUES, line, DURATION, 0.0, 2.9)
        self.assertIsNotNone(song)
        self.assertEqual(song["current_index"], 10)
        self.assertEqual([c["index"] for c in song["cues"]], list(range(7, 15)))
        self.assertEqual(song["cues"][3]["original"], "Line 10")
        # At 3.0 s the position is 11.0 and cue 11 becomes active.
        resumed = song_snapshot(METADATA, CUES, line, DURATION, 0.0, 3.0)
        self.assertEqual(resumed["current_index"], 11)
        self.assertEqual([c["index"] for c in resumed["cues"]], list(range(8, 16)))

    def test_outro_keeps_last_played_line_highlighted(self):
        line = self.lock()
        # At 32.0 s the position is 40.0, after the last cue (ends 39.85),
        # while the 30 s hold window is still open.
        song = song_snapshot(METADATA, CUES, line, DURATION, 0.0, 32.0)
        self.assertIsNotNone(song)
        self.assertEqual(song["current_index"], 39)
        self.assertEqual([c["index"] for c in song["cues"]], [36, 37, 38, 39])

    def test_intro_has_no_current_line_and_centers_on_next_verse(self):
        line = self.lock()
        intro = [(i + 20.0, i + 20.85, f"Line {i}", f"翻译{i}", "") for i in range(10)]
        # At 2.5 s the position is 10.5: before the first cue at 20.0.
        song = song_snapshot(METADATA, intro, line, DURATION, 0.0, 2.5)
        self.assertIsNotNone(song)
        self.assertEqual(song["current_index"], -1)
        # The intro still has an upcoming lookahead queue after its center.
        self.assertEqual([c["index"] for c in song["cues"]], [0, 1, 2, 3, 4])

    def test_default_queue_has_prev_center_next_and_next_next(self):
        line = self.lock()
        song = song_snapshot(METADATA, CUES, line, DURATION, 0.0, 3.0)
        self.assertIsNotNone(song)
        self.assertEqual(song["current_index"], 11)
        indices = [c["index"] for c in song["cues"]]
        self.assertEqual(indices, [8, 9, 10, 11, 12, 13, 14, 15])
        # The default three-line layout consumes N+1=4 entries around the
        # center: one above it, the center, the next visible line and one more
        # hidden line below. At most three "before" cues put the center at 3.
        center_at = indices.index(song["current_index"])
        self.assertEqual(indices[center_at - 1:center_at + 3], [10, 11, 12, 13])
        self.assertEqual(len(song["cues"]), 8)
        self.assertEqual(song["cues"][3]["original"], "Line 11")
        self.assertEqual(song["cues"][3]["start_seconds"], 11.0)
        self.assertEqual(song["cues"][3]["end_seconds"], 11.85)

    def test_window_is_bounded_to_eight_text_cues(self):
        line = self.lock()
        for now in (3.0, 3.5, 8.0, 15.0, 20.0, 25.0, 30.0, 31.0, 32.0):
            song = song_snapshot(METADATA, CUES, line, DURATION, 0.0, now)
            self.assertIsNotNone(song)
            ids = [c["index"] for c in song["cues"]]
            self.assertLessEqual(len(ids), 8, f"window at {now}s: {ids}")
            self.assertEqual(ids, sorted(ids))
            self.assertTrue(all(0 <= i < len(CUES) for i in ids))
            self.assertTrue(all((CUES[i][2] or "").strip() or (CUES[i][3] or "").strip()
                                for i in ids))
            if song["current_index"] >= 0:
                self.assertIn(song["current_index"], ids)
        # A mid-song position with enough neighbours on both sides fills all
        # eight slots: three before, the center, four after.
        song = song_snapshot(METADATA, CUES, line, DURATION, 0.0, 15.0)
        ids = [c["index"] for c in song["cues"]]
        self.assertEqual(ids, [20, 21, 22, 23, 24, 25, 26, 27])
        self.assertEqual(song["current_index"], 23)
        self.assertEqual(ids.index(song["current_index"]), 3)

    def test_textless_cues_are_skipped_for_the_window(self):
        line = self.lock()
        cues = [(i, i + 0.9, f"Line {i}" if i % 2 == 0 else "",
                 f"翻译{i}" if i % 2 == 0 else "  ", "") for i in range(20)]
        # At 3.0 s the position is 11.0: inside the textless odd cue 11, so the
        # last played text cue 10 stays highlighted as the center.
        song = song_snapshot(METADATA, cues, line, DURATION, 0.0, 3.0)
        self.assertIsNotNone(song)
        self.assertEqual(song["current_index"], 10)
        self.assertEqual([c["index"] for c in song["cues"]],
                         [4, 6, 8, 10, 12, 14, 16, 18])
        self.assertEqual(song["cues"][0]["start_seconds"], 4.0)
        self.assertEqual(song["cues"][0]["end_seconds"], 4.9)
        self.assertTrue(all(c["original"].startswith("Line ") for c in song["cues"]))
        # A song whose cues carry no text at all yields an empty queue instead
        # of raising or inventing a current line.
        blank = [(i, i + 1.0, "", "", "") for i in range(5)]
        empty = song_snapshot(METADATA, blank, line, DURATION, 0.0, 3.0)
        self.assertIsNotNone(empty)
        self.assertEqual(empty["current_index"], -1)
        self.assertEqual(empty["cues"], [])

    def test_song_end_still_hides_snapshot_immediately(self):
        line = self.lock()
        # Song end = line.stamp + duration - line.pos = 2.5 + 15 - 10.5 = 7.0.
        # The 30 s hold (expires 32.5) must not extend the natural end.
        self.assertAlmostEqual(line.expires, 32.5)
        song = song_snapshot(METADATA, CUES, line, 15.0, 0.0, 6.9)
        self.assertIsNotNone(song)
        self.assertEqual(song["valid_until_us"], 7_000_000)
        self.assertIsNone(song_snapshot(METADATA, CUES, line, 15.0, 0.0, 7.0))
        self.assertIsNone(song_snapshot(METADATA, CUES, line, 15.0, 0.0, 7.1))
        # The tracker still holds the LOCKED timeline, but the snapshot is
        # already gone at the natural end and stays gone while held.
        self.tracker.update(Evidence(), 8.0)
        self.assertEqual(self.tracker.line.state, "LOCKED")
        self.assertIsNone(song_snapshot(METADATA, CUES, self.tracker.line, 15.0, 0.0, 8.0))

    def test_silence_holds_music_for_thirty_seconds_then_clears(self):
        self.lock("song-a", 0.0)  # last confirmation 2.5, hold until 32.5
        for now in (3.0, 5.0, 8.9, 15.0, 25.0, 32.4):
            self.tracker.update(Evidence(), now, silent=True)
            self.assertEqual(self.tracker.line.state, "LOCKED")
            self.assertEqual(self.tracker.line.audio_id, "song-a")
            song = song_snapshot(METADATA, HOLD_CUES, self.tracker.line, DURATION, 0.0, now)
            self.assertIsNotNone(song, f"lyrics vanished during silent gap at {now}s")
            self.assertEqual(song["current_index"], int(0.5 + now - 2.5))
        self.assertIsNone(song_snapshot(METADATA, HOLD_CUES, self.tracker.line, DURATION, 0.0, 32.5))
        self.tracker.update(Evidence(), 32.5, silent=True)
        self.assertEqual(self.tracker.line.state, "LOST")
        self.assertIsNone(song_snapshot(METADATA, HOLD_CUES, self.tracker.line, DURATION, 0.0, 32.6))

    def test_new_song_candidate_keeps_old_song_until_confirmed(self):
        self.lock("song-a", 0.0)  # confirmation at 2.5
        for now in (3.0, 4.0, 5.0, 6.0, 7.0, 8.0):
            self.tracker.update(Evidence(), now)
        # 6 s after the last anchor is outside track_memory=5, so the new song
        # enters the normal two-hit confirmation instead of relying on an anchor.
        old_revision = self.tracker.line.revision
        self.tracker.update(hit(8.5, 5.0, "song-b"), 8.5)
        self.assertEqual(self.tracker.line.audio_id, "song-a")
        self.assertEqual(self.tracker.line.state, "LOCKED")
        self.assertEqual(self.tracker.line.revision, old_revision)
        song = song_snapshot(METADATA, HOLD_CUES, self.tracker.line, DURATION, 0.0, 8.6)
        self.assertEqual(song["audio_id"], "song-a")
        self.assertEqual(song["current_index"], int(0.5 + 8.6 - 2.5))
        # A lone candidate that disappears again must not disturb the held song.
        self.tracker.update(Evidence(), 9.0)
        self.assertEqual(self.tracker.line.audio_id, "song-a")
        self.assertEqual(self.tracker.line.state, "LOCKED")
        # Two consistent hits confirm song-b; it replaces song-a immediately
        # even though song-a's 30 s hold has not expired.
        self.tracker.update(hit(9.5, 5.0, "song-b"), 9.5)
        self.assertEqual(self.tracker.line.audio_id, "song-a")
        self.tracker.update(hit(10.0, 5.5, "song-b"), 10.0)
        self.assertEqual(self.tracker.line.audio_id, "song-b")
        self.assertEqual(self.tracker.line.state, "LOCKED")
        self.assertEqual(self.tracker.line.revision, old_revision + 1)
        self.assertEqual(self.tracker.last_confirmed_at, 10.0)
        self.assertAlmostEqual(self.tracker.line.expires, 10.0 + 30.0)
        song = song_snapshot(METADATA, HOLD_CUES, self.tracker.line, DURATION, 0.0, 10.1)
        self.assertEqual(song["audio_id"], "song-b")
        self.assertEqual(song["current_index"], 5)

    def test_continuation_refreshes_the_thirty_second_window(self):
        self.lock("song-a", 0.0)  # confirmation at 2.5, expires 32.5
        continuation = Evidence(continuation=Match("song-a", 4.0, 6.0, 0.9, 20, 1, 1.0))
        self.tracker.update(continuation, 6.0)
        self.assertEqual(self.tracker.line.state, "LOCKED")
        self.assertEqual(self.tracker.last_confirmed_at, 6.0)
        self.assertAlmostEqual(self.tracker.line.expires, 36.0)
        # The clock stays alive ~29.9 s after the refreshed confirmation...
        self.tracker.update(Evidence(), 35.9)
        self.assertEqual(self.tracker.line.state, "LOCKED")
        self.assertIsNotNone(song_snapshot(METADATA, HOLD_CUES, self.tracker.line, DURATION, 0.0, 35.9))
        # ...and clears once 30 s have passed since that confirmation.
        self.tracker.update(Evidence(), 36.0)
        self.assertEqual(self.tracker.line.state, "LOST")
        self.assertIsNone(song_snapshot(METADATA, HOLD_CUES, self.tracker.line, DURATION, 0.0, 36.0))

    def test_display_snapshot_keeps_held_song_until_hold_expires(self):
        line = self.lock("song-a", 0.0)  # expires 32.5
        display = Display()
        display.music = METADATA
        display.cues = HOLD_CUES
        display.duration = DURATION
        display.source_kind = "music"
        display.line = line
        for now in (5.0, 20.0, 32.4):
            song = display.snapshot(now, filter_stereo=True)["music"]
            self.assertIsNotNone(song, f"Display dropped held music at {now}s")
            self.assertEqual(song["audio_id"], "song-a")
            self.assertEqual(song["current_index"], int(0.5 + now - 2.5))
            self.assertEqual(song["valid_until_us"], 32_500_000)
        # At the hold expiry the unmodified Display.snapshot clears music even
        # though no new tracker update arrived.
        self.assertIsNone(display.snapshot(32.5, filter_stereo=True)["music"])
        self.assertIsNone(display.snapshot(33.0, filter_stereo=True)["music"])


class _Playing:
    def __init__(self, playing=True):
        self.playing = playing


class MusicContinuityTest(unittest.TestCase):
    """Audio-continuity hold path used by Engine (song channel)."""

    def setUp(self):
        self.tracker = MusicTracker(Config(window=6, warmup=2.35))
        self.playing = _Playing(True)

    def lock(self, audio_id="song-a", pos=0.0):
        self.tracker.update(hit(2.0, pos, audio_id), 2.0, continuity=self.playing)
        self.tracker.update(hit(2.5, pos + 0.5, audio_id), 2.5, continuity=self.playing)
        self.assertEqual(self.tracker.line.state, "LOCKED")
        self.assertEqual(self.tracker.line.audio_id, audio_id)
        return self.tracker.line

    def test_music_mode_bridges_quiet_gap_and_recent_recovery_only(self):
        self.tracker.music_mode = True
        self.lock()
        def confirm(now):
            self.tracker.update(hit(now, now-2., "song-a"), now, continuity=self.playing)
        confirm(3.)
        confirm(3.5)
        self.tracker.update(Evidence(), 4., silent=True, continuity=self.playing)
        self.tracker.update(Evidence(), 6., continuity=self.playing)
        self.assertEqual(self.tracker.line.state, "LOCKED")
        confirm(6.5)
        confirm(7.)
        confirm(7.5)
        self.tracker.update(Evidence(), 28., continuity=self.playing)
        self.assertEqual(self.tracker.line.state, "LOCKED")
        self.tracker.update(Evidence(), 29.5, continuity=self.playing)
        self.assertEqual(self.tracker.line.state, "LOST")

    def test_stable_song_drops_before_late_dispatch(self):
        self.lock()
        for now in (3., 3.5):
            self.tracker.update(hit(now, now-2., "song-a"), now, continuity=self.playing)
        self.tracker.update(Evidence(), 4.75, continuity=self.playing)
        self.assertEqual(self.tracker.line.state, "LOCKED")
        self.tracker.update(Evidence(), 5., continuity=self.playing)
        self.assertEqual(self.tracker.line.state, "LOST")
        self.assertIsNotNone(self.tracker.reanchor_hint(5.))
        self.tracker.police_at = 6.
        self.tracker.update(Evidence(), 6., continuity=self.playing)
        self.assertEqual(self.tracker.line.state, "LOST")

    def test_recent_dispatch_preserves_masked_stable_song(self):
        self.lock()
        for now in (3., 3.5):
            self.tracker.update(hit(now, now-2., "song-a"), now, continuity=self.playing)
        self.tracker.police_at = 2.75
        self.tracker.update(Evidence(), 6., continuity=self.playing)
        self.assertEqual(self.tracker.line.state, "LOCKED")

    def test_withdrawn_song_discards_cached_lyric(self):
        from threading import Condition
        from types import SimpleNamespace
        from gamesub.multi import Channel
        channel = SimpleNamespace(cv=Condition(), resource=SimpleNamespace(id="music"),
                                  published=Display(), presentation=object())
        self.assertIsNone(Channel.caption(channel, 5., 0.))
        self.assertIsNone(channel.presentation)

    def test_dispatch_only_bridges_an_existing_song_for_a_bounded_time(self):
        self.lock()
        self.tracker.police_at = 9.0
        self.tracker.update(Evidence(), 12.5, continuity=self.playing)
        self.assertEqual(self.tracker.line.audio_id, "song-a")
        self.assertEqual(self.tracker.last_confirmed_at, 2.5)
        self.tracker.police_at = 19.0
        self.tracker.update(Evidence(), 24.25, continuity=self.playing)
        self.assertEqual(self.tracker.line.state, "LOCKED")
        self.tracker.update(Evidence(), 24.5, continuity=self.playing)
        self.assertEqual(self.tracker.line.state, "LOST")
        self.tracker.police_at = 25.0
        self.tracker.update(Evidence(), 25.0, continuity=self.playing)
        self.assertEqual(self.tracker.line.state, "LOST")

    def test_dispatch_does_not_block_switch_or_extend_next_song(self):
        self.lock()
        self.tracker.police_at = 9.0
        for now in (13., 13.5):
            self.tracker.update(hit(now, now-13., "song-b"), now, continuity=self.playing)
        self.assertEqual(self.tracker.line.audio_id, "song-b")
        self.tracker.update(Evidence(), 23.5, continuity=self.playing)
        self.assertEqual(self.tracker.line.state, "LOST")

    def test_continuous_playback_hides_after_support_grace(self):
        self.lock("song-a", 0.0)  # last confirmation 2.5, support grace ends 12.5
        for now in (3.0, 4.0, 5.0, 6.0, 8.0, 12.0):
            # The coarse per-window silent flag may flicker; continuity rules.
            self.tracker.update(Evidence(), now, silent=True, continuity=self.playing)
            self.assertEqual(self.tracker.line.state, "LOCKED")
            self.assertEqual(self.tracker.line.audio_id, "song-a")
            song = song_snapshot(METADATA, HOLD_CUES, self.tracker.line, DURATION, 0.0, now)
            self.assertIsNotNone(song, f"music hidden at {now}s while audio still plays")
            self.assertEqual(self.tracker.reason, "held_playing")
        # No direct confirmation and no wide re-anchor for 10 s: hide the old
        # timeline, while retaining its anchor for recovery during the hold.
        self.tracker.update(Evidence(), 12.5, silent=True, continuity=self.playing)
        self.assertEqual(self.tracker.line.state, "LOST")
        self.assertEqual(self.tracker.reason, "unsupported")
        self.assertIsNone(song_snapshot(METADATA, HOLD_CUES, self.tracker.line, DURATION, 0.0, 12.5))
        hint = self.tracker.reanchor_hint(12.5)
        self.assertEqual(hint, ("song-a", 10.5))
        self.assertIsNone(self.tracker.reanchor_hint(12.75))  # throttled

    def test_same_song_candidate_at_support_boundary_gets_one_grace_window(self):
        self.lock("song-a", 0.0)  # last confirmation 2.5
        # First hit arrives exactly 10 s after confirmation: the old lyrics
        # stay while the candidate is pending instead of flashing off.
        self.tracker.update(hit(12.5, 10.5), 12.5, continuity=self.playing)
        self.assertEqual(self.tracker.candidate.audio_id, "song-a")
        self.assertEqual(self.tracker.hits, 1)
        self.assertEqual(self.tracker.line.state, "LOCKED")
        self.assertEqual(self.tracker.line.audio_id, "song-a")
        self.assertEqual(self.tracker.reason, "held_playing")
        self.assertIsNotNone(song_snapshot(METADATA, HOLD_CUES, self.tracker.line, DURATION, 0.0, 12.5))
        # One more consistent hit completes the normal two-hit confirmation.
        self.tracker.update(hit(12.75, 10.75), 12.75, continuity=self.playing)
        self.assertEqual(self.tracker.line.state, "LOCKED")
        self.assertEqual(self.tracker.last_confirmed_at, 12.75)
        self.assertEqual(self.tracker.reason, "confirmed")
        self.assertIsNotNone(song_snapshot(METADATA, HOLD_CUES, self.tracker.line, DURATION, 0.0, 12.75))

    def test_same_song_pending_candidate_without_second_hit_still_hides(self):
        self.lock("song-a", 0.0)  # last confirmation 2.5
        self.tracker.update(hit(12.5, 10.5), 12.5, continuity=self.playing)
        self.assertEqual(self.tracker.line.state, "LOCKED")
        self.tracker.update(Evidence(), 13.0, continuity=self.playing)
        self.assertEqual(self.tracker.line.state, "LOST")
        self.assertEqual(self.tracker.reason, "unsupported")
        self.assertIsNone(song_snapshot(METADATA, HOLD_CUES, self.tracker.line, DURATION, 0.0, 13.0))

    def test_wide_reanchor_restores_hidden_song_at_measured_position(self):
        self.lock("song-a", 0.0)  # last confirmation 2.5, anchor pos 0.5
        self.tracker.update(Evidence(), 12.5, continuity=self.playing)
        self.assertEqual(self.tracker.line.state, "LOST")
        previous_revision = self.tracker.line.revision
        hint = self.tracker.reanchor_hint(12.5)
        self.assertEqual(hint, ("song-a", 10.5))
        self.assertIsNone(self.tracker.reanchor_hint(12.75))  # throttled
        # Wait out the interval: the projection keeps advancing with audio time.
        hint = self.tracker.reanchor_hint(13.0)
        self.assertEqual(hint, ("song-a", 11.0))
        # A different song cannot use this path.
        rejected = Match("song-b", 11.0, 13.0, 0.9, 12, 0, 0.1)
        self.assertIs(self.tracker.accept_reanchor(rejected, 13.0), self.tracker.line)
        self.assertEqual(self.tracker.line.state, "LOST")
        # A strong same-song local match (up to 2 s from the projection) is
        # adopted at its measured position, not slewed from the projection.
        measured = Match("song-a", 12.0, 13.0, 0.8, 10, 0, 0.1)
        line = self.tracker.accept_reanchor(measured, 13.0)
        self.assertEqual(line.state, "LOCKED")
        self.assertEqual(line.audio_id, "song-a")
        self.assertEqual(line.match, measured)
        self.assertEqual(line.pos, 12.0)
        self.assertEqual(line.stamp, 13.0)
        self.assertEqual(self.tracker.last_confirmed_at, 13.0)
        self.assertGreater(self.tracker.line.revision, previous_revision)
        self.assertEqual(self.tracker.reason, "reanchored")
        song = song_snapshot(METADATA, HOLD_CUES, line, DURATION, 0.0, 13.4)
        self.assertIsNotNone(song)
        self.assertEqual(song["audio_id"], "song-a")
        # A confirmed re-anchor refreshes the support clock.
        for now in (14.0, 20.0, 22.0):
            self.tracker.update(Evidence(), now, continuity=self.playing)
            self.assertEqual(self.tracker.line.state, "LOCKED")
        self.tracker.update(Evidence(), 23.0, continuity=self.playing)  # exactly 10 s
        self.assertEqual(self.tracker.line.state, "LOST")

    def test_real_stop_hides_after_three_seconds(self):
        self.lock("song-a", 0.0)
        self.playing.playing = False
        for now in (3.0, 4.0, 5.0, 5.5, 5.9):
            self.tracker.update(Evidence(), now, continuity=self.playing)
            self.assertEqual(self.tracker.line.state, "LOCKED")
            self.assertEqual(self.tracker.reason, "stopped_hold")
        self.tracker.update(Evidence(), 6.0, continuity=self.playing)  # 3.0 s stopped
        self.assertEqual(self.tracker.line.state, "LOST")
        self.assertEqual(self.tracker.reason, "stopped_3s")
        self.assertIsNone(song_snapshot(METADATA, HOLD_CUES, self.tracker.line, DURATION, 0.0, 6.0))

    def test_brief_stop_resumes_same_held_song_and_anchor(self):
        self.lock("song-a", 0.0)
        self.playing.playing = False
        self.tracker.update(Evidence(), 3.0, continuity=self.playing)
        self.tracker.update(Evidence(), 4.5, continuity=self.playing)
        self.assertEqual(self.tracker.line.state, "LOCKED")
        self.playing.playing = True
        self.tracker.update(Evidence(), 5.0, continuity=self.playing)
        self.assertEqual(self.tracker.line.state, "LOCKED")
        self.assertEqual(self.tracker.line.audio_id, "song-a")
        song = song_snapshot(METADATA, HOLD_CUES, self.tracker.line, DURATION, 0.0, 5.1)
        self.assertIsNotNone(song)
        # The original anchor survived the short stop: a continuation still locks.
        continuation = Evidence(continuation=Match("song-a", 4.0, 5.0, 0.9, 20, 1, 1.0))
        self.tracker.update(continuation, 5.0, continuity=self.playing)
        self.assertEqual(self.tracker.line.state, "LOCKED")
        self.assertEqual(self.tracker.last_confirmed_at, 5.0)

    def test_unconfirmed_different_song_never_hides_old_song(self):
        self.lock("song-a", 0.0)
        for now in (3.0, 3.5, 4.0):
            weak = Evidence(
                discovery=Match("song-b", 5.0 + (now - 3.0), now, 0.8, 9, 2, 1.0),
                can_lock=False, can_switch=False)
            self.tracker.update(weak, now, continuity=self.playing)
            self.assertEqual(self.tracker.line.state, "LOCKED")
            self.assertEqual(self.tracker.line.audio_id, "song-a")
            self.assertIsNotNone(song_snapshot(METADATA, HOLD_CUES, self.tracker.line, DURATION, 0.0, now))

    def test_confirmed_new_song_replaces_old_while_playing(self):
        self.lock("song-a", 0.0)
        self.tracker.update(hit(3.0, 5.0, "song-b"), 3.0, continuity=self.playing)
        self.assertEqual(self.tracker.line.audio_id, "song-a")  # lone hit keeps old
        self.tracker.update(hit(3.5, 5.5, "song-b"), 3.5, continuity=self.playing)
        self.assertEqual(self.tracker.line.audio_id, "song-b")
        self.assertEqual(self.tracker.line.state, "LOCKED")
        self.assertEqual(self.tracker.last_confirmed_at, 3.5)
        song = song_snapshot(METADATA, HOLD_CUES, self.tracker.line, DURATION, 0.0, 3.6)
        self.assertEqual(song["audio_id"], "song-b")

    def test_natural_end_still_hides_while_audio_continues(self):
        line = self.lock("song-a", 10.0)  # pos 10.5 at 2.5
        # Natural end = 2.5 + 15 - 10.5 = 7.0 even though audio keeps playing.
        self.assertIsNotNone(song_snapshot(METADATA, CUES, line, 15.0, 0.0, 6.9))
        self.tracker.update(Evidence(), 7.0, continuity=self.playing)
        self.assertEqual(self.tracker.line.state, "LOCKED")
        self.assertIsNone(song_snapshot(METADATA, CUES, self.tracker.line, 15.0, 0.0, 7.0))


class AudioContinuityTest(unittest.TestCase):
    def setUp(self):
        self.rate = 11025
        self.det = AudioContinuity(rate=self.rate)
        self.t = 0.0

    def feed(self, seconds, db=None):
        n = round(self.rate * seconds)
        if db is None:
            y = np.zeros(n, dtype="float32")
        else:
            amp = 10 ** (db / 20.0) * math.sqrt(2)
            t = np.arange(n, dtype="float64") / self.rate + self.t
            y = (amp * np.sin(2 * np.pi * 440 * t)).astype("float32")
        self.t += seconds
        return self.det.feed(y, self.t)

    def test_hysteresis_and_gap_tolerance(self):
        self.assertFalse(self.det.playing)
        self.assertTrue(self.feed(0.3, -24))      # audible -> playing
        self.assertTrue(self.det.playing)
        self.assertTrue(self.feed(0.2, None))     # short dip: still playing
        self.assertTrue(self.det.playing)
        self.assertFalse(self.feed(0.3, None))    # total gap 0.5 s > 0.35 -> stopped
        self.assertFalse(self.det.playing)
        self.assertFalse(self.feed(0.3, -64))     # below enter -62 -> not resumed
        self.assertFalse(self.det.playing)
        self.assertTrue(self.feed(0.3, -55))      # above enter -> resumed
        self.assertTrue(self.det.playing)
        self.assertTrue(self.feed(0.3, -64))      # quiet passage above exit -68 stays playing
        self.assertTrue(self.det.playing)

    def test_overlapping_window_only_consumes_new_audio(self):
        self.feed(0.3, -24)
        self.assertTrue(self.det.playing)
        # A stale/duplicate end must not be consumed twice.
        end = self.t
        self.det.feed(np.zeros(2000, dtype="float32"), end)
        self.assertTrue(self.det.playing)


if __name__ == "__main__":
    unittest.main(verbosity=2)
