"""Short police replies use a second window only after an empty search."""
import unittest
from types import SimpleNamespace
from unittest.mock import patch

import numpy as np

from gamesub.config import Config
from gamesub.fingerprint import Evidence, Match
from gamesub.live import Display, Engine
from gamesub.multi import Channel


class PoliceReplyTest(unittest.TestCase):
    def setUp(self):
        self.cfg = Config(window=2.35, interval=.25, warmup=1.5)
        self.windows = []
        self.primary = Evidence()
        self.pcm = np.full((round(self.cfg.rate*2.35), 2), .05, dtype=np.float32)
        self.engine = Engine(SimpleNamespace(cfg=self.cfg, evidence=self.probe), Display())
        self.engine.last_police_lock = 10.

    def probe(self, y, end, expected, elapsed):
        self.windows.append(y.shape)
        if len(y) == len(self.pcm):
            return self.primary
        return Evidence(discovery=Match("reply", 1., end, .9, 12, 0, .1), query_view="ch1")

    def test_strong_onset_requires_aligned_waveform(self):
        from gamesub.target_fingerprint import TargetOptions, WaveformVerifier
        sr = self.cfg.rate
        verifier = WaveformVerifier(sr, TargetOptions())
        rng = np.random.default_rng(42)
        ref = rng.normal(size=3*sr)
        query = np.r_[np.zeros(sr), ref[:sr]]
        self.assertIsNone(verifier(query, ref, 1.))
        self.assertIsNotNone(verifier(query, ref, 1., strong_onset=True))
        self.assertIsNone(verifier(query, ref[::-1], 1., strong_onset=True))
        self.assertIsNone(verifier(ref[:sr//2], ref, .5, strong_onset=True))

    def test_short_reply_still_requires_confirmation(self):
        match = self.engine.step(self.pcm, 12.)
        self.assertEqual(self.windows, [self.pcm.shape, (round(self.cfg.rate*1.5), 2)])
        self.assertEqual(match.audio_id, "reply")
        self.assertNotEqual(self.engine.tracker.line.state, "LOCKED")

    def test_opening_needs_independent_matching_suffix(self):
        from gamesub.target_fingerprint import TargetOptions, WaveformVerifier, short_pair
        sr = self.cfg.rate
        verifier = WaveformVerifier(sr, TargetOptions())
        rng = np.random.default_rng(43)
        ref = rng.normal(size=3*sr)
        pcm = np.r_[np.zeros(sr), ref[:sr]]
        pair = short_pair(verifier, pcm, ref, 1., 1., opening=True)
        self.assertLessEqual(pair['fit_last'], pair['held_first'])
        self.assertGreater(pair['held_corr'], .99)
        self.assertIsNone(short_pair(verifier, pcm, ref, 1., .9, opening=True))
        pcm[pair['held_first']:] = rng.normal(size=len(pcm)-pair['held_first'])
        self.assertIsNone(short_pair(verifier, pcm, ref, 1., 1., opening=True))

    def test_empty_probes_are_spaced_but_primary_still_runs_every_tick(self):
        self.engine.lib.evidence = lambda y, *args: self.windows.append(len(y)) or Evidence()
        for end in (11., 11.25, 11.5):
            self.engine.step(self.pcm, end)
        full, short = len(self.pcm), round(1.5*self.cfg.rate)
        self.assertEqual(self.windows, [full, short, full, full, short])
        self.engine.reset()
        self.assertIsNone(self.engine.last_reply_probe)

    def test_music_uses_only_confirmed_police_times_up_to_its_window(self):
        resource = SimpleNamespace(id="police_unified", config=self.cfg)
        with patch("gamesub.multi.threading.Thread.start"):
            channel = Channel(resource)
        with channel.cv:
            for stamp in (10.25, 10., 10.):
                match = Match("reply", 1., stamp, .9, 12, 0, .1)
                channel._record_police_lock(SimpleNamespace(state="LOCKED", match=match))
            channel._record_police_lock(SimpleNamespace(state="LOST", match=None))
        self.assertIsNone(channel.police_lock_at(9.75))
        self.assertEqual(channel.police_lock_at(10.), 10.)
        self.assertEqual(channel.police_lock_at(10.5), 10.25)
        channel.reset()
        self.assertIsNone(channel.police_lock_at(10.5))

    def test_no_retry_on_conflict_timeout_or_reset(self):
        self.primary = Evidence(ambiguous=True)
        self.engine.step(self.pcm, 11.)
        self.primary = Evidence()
        with patch("gamesub.live.time.perf_counter", side_effect=[1., 1.3, 1.31]):
            self.engine.step(self.pcm, 12.)
        self.engine.step(self.pcm, 13.25)
        self.engine.reset()
        self.engine.step(self.pcm, 11.)
        self.assertEqual(self.windows, [self.pcm.shape]*4)


if __name__ == "__main__":
    unittest.main()
