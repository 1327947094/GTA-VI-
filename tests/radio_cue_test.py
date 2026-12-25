"""Regression tests for the radio cue publication guard in VeyraSub's worker.

Run with the bundled runtime:
    runtime\\python.exe tests\\radio_cue_test.py

`_Stream.publish` used to drop every new cue that arrived while the previously
published cue had not reached its scheduled end yet.  A radio relock that moved
to the next sentence inside that window was swallowed until the old deadline.
These tests drive the real `_Stream.publish` / `Display.snapshot` code with a
recording caption sink; no audio device or worker thread is involved.
"""
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "runtime" / "app"))

from gamesub.config import Config
from gamesub.fingerprint import Match
from gamesub.live import Display
from gamesub.multi import channel_presentation
from gamesub.tracker import Timeline
from gamesub.veyra_worker import _Stream

CUES = [
    (0.0, 5.0, "旧句", "旧译", ""),
    (5.0, 9.0, "新句", "新译", ""),
]


class RecordingStream(_Stream):
    """Keep the real publish logic but capture captions instead of stdout/OBS."""

    def __init__(self, cfg):
        super().__init__(cfg)
        self.sent = []

    def _caption(self, **fields):
        self.sent.append(fields)


def locked_line(revision=1, audio_id="radio-clip", pos=0.0, stamp=10.0):
    match = Match(audio_id, pos, stamp, 0.95, 31, 1, 0.0)
    return Timeline("LOCKED", audio_id, pos, stamp, 100.0, match, revision)


def make_display():
    display = Display()
    display.offset = 0.0
    display.duration = 20.0
    display.cues = list(CUES)
    display.source_kind = "radio"
    display.music = None
    display.title = "Radio"
    display.line = locked_line()
    return display


class RadioCueTest(unittest.TestCase):
    def setUp(self):
        self.stream = RecordingStream(Config(window=6, warmup=2.35))
        self.stream.epoch = 1
        self.display = make_display()

    def publish(self, now, display=None):
        before = len(self.stream.sent)
        self.stream.publish(display or self.display, round(now * 1_000_000))
        return self.stream.sent[before:]

    def test_new_cue_before_old_deadline_is_published_immediately(self):
        first = self.publish(10.5)
        self.assertEqual(len(first), 1)
        self.assertEqual(first[0]["source"], "旧句")
        self.assertEqual(first[0]["translation"], "旧译")
        self.assertEqual(first[0]["valid_until_us"], 15_000_000)
        self.assertEqual(self.stream.presented_cue,
                         ((1, "radio-clip", 0.0, 5.0), 15_000_000))

        # At 12.0 s the radio relocks on the next sentence (revision 2) while
        # the previous sentence is scheduled to stay until 15.0 s.
        self.display.line = locked_line(revision=2, pos=5.0, stamp=12.0)
        second = self.publish(12.0)
        self.assertEqual(len(second), 1, "new cue was swallowed before old deadline")
        self.assertEqual(second[0]["source"], "新句")
        self.assertEqual(second[0]["translation"], "新译")
        self.assertEqual(second[0]["cue_start_seconds"], 5.0)
        self.assertEqual(second[0]["cue_end_seconds"], 9.0)
        self.assertEqual(second[0]["source_kind"], "radio")
        # cue end = line.stamp + cue_end - line.pos - offset = 12 + 9 - 5 = 16.
        self.assertEqual(second[0]["valid_until_us"], 16_000_000)
        self.assertEqual(self.stream.presented_cue,
                         ((2, "radio-clip", 5.0, 9.0), 16_000_000))

    def test_missing_cue_keeps_presented_line_until_old_deadline(self):
        self.publish(10.5)
        old = ((1, "radio-clip", 0.0, 5.0), 15_000_000)
        self.assertEqual(self.stream.presented_cue, old)

        # Recognition drops at 13.0 s while the old cue is still valid until
        # 15.0 s: keep showing it (do not queue a clear caption yet).
        self.display.line = Timeline("LOST")
        self.assertEqual(self.publish(13.0), [])
        self.assertEqual(self.stream.presented_cue, old)

        # Once the old deadline has passed the missing observation clears it.
        cleared = self.publish(15.1)
        self.assertEqual(len(cleared), 1)
        self.assertEqual(cleared[0]["reason"], "lost")
        self.assertEqual(cleared[0]["source"], "")
        self.assertIsNone(cleared[0]["valid_until_us"])

    def test_same_cue_does_not_shorten_existing_deadline(self):
        self.publish(10.5)
        # A clock correction keeps the same cue identity (revision, audio id,
        # cue bounds) but would end at 14.5 s. The published 15.0 s deadline
        # must win for the same cue.
        self.display.line = locked_line(revision=1, pos=1.5, stamp=11.0)
        later = self.publish(11.0)
        self.assertEqual(len(later), 1)
        self.assertEqual(later[0]["source"], "旧句")
        self.assertEqual(later[0]["valid_until_us"], 15_000_000)
        self.assertEqual(self.stream.presented_cue,
                         ((1, "radio-clip", 0.0, 5.0), 15_000_000))

    def test_new_cue_after_old_deadline_still_publishes(self):
        self.publish(10.5)
        self.display.line = locked_line(revision=2, pos=5.0, stamp=15.5)
        later = self.publish(15.5)
        self.assertEqual(len(later), 1)
        self.assertEqual(later[0]["source"], "新句")
        # 15.5 + 9 - 5 = 19.5.
        self.assertEqual(later[0]["valid_until_us"], 19_500_000)

    def test_multichannel_presenter_publishes_new_cue_early(self):
        # Multi-channel captions go through the same _Stream.publish via
        # multi.channel_presentation; make sure the fix covers that path too.
        presenter = channel_presentation(Config(window=6, warmup=2.35))
        display = make_display()
        presenter.publish(display, 10_500_000)
        self.assertIsNotNone(presenter.caption)
        self.assertEqual(presenter.caption["source"], "旧句")
        self.assertEqual(presenter.caption["valid_until_us"], 15_000_000)

        display.line = locked_line(revision=2, pos=5.0, stamp=12.0)
        presenter.publish(display, 12_000_000)
        self.assertIsNotNone(presenter.caption)
        self.assertEqual(presenter.caption["source"], "新句")
        self.assertEqual(presenter.caption["valid_until_us"], 16_000_000)


if __name__ == "__main__":
    unittest.main(verbosity=2)
