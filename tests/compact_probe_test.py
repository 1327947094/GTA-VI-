"""Compact index equivalence, including stable ties and old-track switch evidence."""
import unittest
from unittest.mock import patch

import numpy as np

from gamesub import rust_dsp
from gamesub.compact_postings import CompactLibrary, CompactPostings, grouped_votes
from gamesub.config import Config


def library(runs, cap=240):
    index = object.__new__(CompactPostings)
    index.frame_bits = 12
    index.frame_mask = 4095
    index.empty = np.empty((0, 2), dtype=np.uint32)
    index.cap = cap
    index.counts = np.array([len(run) for run in runs], dtype=np.uint16)
    index.offsets = np.array([0, *index.counts.cumsum()], dtype=np.uint32)
    index.packed = np.array([(t << 12) | f for run in runs for t, f in run], dtype=np.uint32)
    lib = object.__new__(CompactLibrary)
    lib.index = index
    lib.cfg = Config()
    lib.tracks = {i: (str(i), '', 300.) for i in range(1, 10)}
    lib.by_id = {str(i): i for i in lib.tracks}
    return lib


@unittest.skipUnless(rust_dsp._probe_kernel(), 'Build the native compact index kernel first')
class CompactProbeTest(unittest.TestCase):
    def test_scores_ties_and_hit_order(self):
        rng = np.random.default_rng(845)
        for trial in range(24):
            runs = [[(int(rng.integers(1, 7)), int(rng.integers(0, 36)))
                     for _ in range(int(rng.integers(0, 10)))] for _ in range(40)]
            lib = library(runs, cap=7)
            query = {int(h): set(rng.integers(0, 50, size=3).tolist()) for h in rng.permutation(len(runs))}
            original, scores = grouped_votes(query, lib.index)
            lib.cfg = Config(min_votes=2*(trial%6+1), track_votes=3)
            anchor = ('1', 2.) if trial%2 else None
            floor = min(lib.cfg.min_votes//2, 3) if anchor else lib.cfg.min_votes//2
            actual, ranked = lib._probe_votes(query, anchor)
            expected = [row for row in scores.most_common() if row[1] >= floor]
            self.assertEqual(list(ranked.most_common()), expected)
            offsets = {(n, d+dx) for (n, d), _ in expected for dx in (-1, 0, 1)}
            if anchor:
                offsets.update((1, d) for d in range(-50, 37))
            for key in offsets:
                self.assertEqual(actual.get(key, ()), original.get(key, ()))

    def test_switch_keeps_weak_old_track_and_exact_match(self):
        pcm = np.ones(11025, np.float32)
        marks = [(i*2, i) for i in range(2, 21)]
        for shared in (0, 6, 19):
            # Spread the old recording over separately sub-threshold offsets.
            runs = [[] for _ in range(21)]
            for i, (t, h) in enumerate(marks):
                runs[h].append((2, 100+t))
                if i >= len(marks)-shared:
                    runs[h].append((1, 50+t+(i%7)*3-9))
            lib = library(runs)
            for anchor in (None, ('1', 1.+50*256/11025), ('2', 1.+100*256/11025)):
                args = (pcm, 8., anchor, .5, lambda _: marks)
                with patch.object(rust_dsp, '_probe_kernel', return_value=None):
                    expected = lib._probe(*args)
                with patch.object(lib, '_votes', side_effect=AssertionError('unexpected fallback')):
                    actual = lib._probe(*args)
                self.assertEqual(actual, expected)
                self.assertEqual(actual.discovery.audio_id, '2')
                if anchor and anchor[0] == '1':
                    self.assertEqual(actual.can_switch, shared == 0)

    def test_empty_hot_invalid_and_unsupported_indexes(self):
        lib = library([[], [(1, 3)]*4], cap=3)
        self.assertEqual(lib._probe_votes({0: {1}, 1: {3}}, None)[0], {})
        self.assertIsNone(lib._probe_votes({0: {-1}}, None))
        lib.index.offsets[1] = 9
        self.assertIsNone(lib._probe_votes({0: {1}}, None))
        lib.index.offsets = lib.index.offsets.astype(np.uint64)
        self.assertIsNone(lib._probe_votes({0: {1}}, None))

    def test_capacity_never_returns_partial_candidates(self):
        lib = library([[(1, t) for t in range(240)]])
        self.assertIsNone(lib._probe_votes({0: set(range(60))}, None))


if __name__ == '__main__':
    unittest.main()
