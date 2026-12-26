"""Police query optimizations must preserve the filter, vote order and switch checks."""
from types import SimpleNamespace
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, patch

import numpy as np


from gamesub.compact_postings import CompactPostings
from gamesub.config import Config
from gamesub.fingerprint import Evidence, Library, Match
from gamesub.native_compat import time_median21
from gamesub.target_fingerprint import TargetLibrary, TargetOptions


class PoliceQueryTest(unittest.TestCase):
    @patch('gamesub.target_fingerprint.STREAM_POSTINGS_BYTES', 1)
    def test_file_runs_preserve_order_and_release_cache(self):
        with TemporaryDirectory() as tmp:
            path = Path(tmp) / 'packed.npy'
            np.save(path, np.arange(20, dtype=np.uint32))
            packed = np.load(path, mmap_mode='r')
            lib = object.__new__(TargetLibrary)
            lib.posting_index = SimpleNamespace(packed=packed, cap=4)
            lib._posting_file = lib._read_run = None
            lib.spectral_references = lib.references = None
            lib.db = Mock()
            try:
                starts = np.array([17, 0, 3, 17])
                sizes = np.array([3, 0, 2, 3])
                owners = np.repeat(np.arange(4), sizes)
                result = lib._packed_rows(starts, sizes, sizes.cumsum(), owners)
                np.testing.assert_array_equal(result, [17, 18, 19, 3, 4, 17, 18, 19])
                self.assertEqual(lib._read_run.cache_info().hits, 1)
                with self.assertRaises(ValueError):
                    lib._read_run(19, 2)
            finally:
                lib.close()
                packed._mmap.close()
            self.assertTrue(lib._posting_file.closed)
            self.assertEqual(lib._read_run.cache_info().currsize, 0)

    @patch('gamesub.native_compat._load_library', return_value=None)
    def test_exact_median_including_repeated_values_and_short_windows(self, _):
        rng = np.random.default_rng(42)
        for width in (1, 2, 10, 21, 65, 102):
            x = rng.normal(size=(width, 32)).T
            for spectrum in (x, np.rint(x), np.zeros_like(x)):
                expected = np.median(np.lib.stride_tricks.sliding_window_view(
                    np.pad(spectrum, ((0,0),(10,10)), 'edge'), 21, axis=1), axis=-1)
                np.testing.assert_array_equal(time_median21(spectrum), expected)

    @patch('gamesub.native_compat._load_library', return_value=None)
    def test_packed_and_scalar_candidates_agree(self, _):
        index = object.__new__(CompactPostings)
        index.frame_bits, index.frame_mask, index.cap = 10, 1023, 4
        index.empty = np.empty((0, 2), np.uint32)
        rows = []
        query = {}
        for i in range(12):
            t = 4*i
            query[i] = {t, t+2}
            rows.append([(n << 10) + t + 20 for n in (1, 2, 3)])
        rows.extend([[], [1024]*5, []])
        query.update({12: {3}, 13: {1, 2}, 14: set(), -1: {2}})
        index.counts = np.array(list(map(len, rows)), np.uint32)
        index.offsets = np.array([0, *index.counts.cumsum()], np.uint32)
        index.packed = np.array(sum(rows, []), np.uint32)
        lib = object.__new__(TargetLibrary)
        lib.cfg = Config(window=2.35, interval=.25)
        lib.track_slots = 4
        lib.track_duration = lambda n: 10.
        lib._rows = index.lookup
        for limit in (1, 4, 256):
            lib.options = TargetOptions(offset_limit=limit)
            lib.posting_index = SimpleNamespace(lookup=index.lookup)
            scalar = lib._candidates(query, 1.)
            self.assertTrue(scalar)
            lib.posting_index = index
            self.assertEqual(lib._candidates(query, 1.), scalar)
            self.assertEqual(lib._candidates({12: {1}, 13: {2}}, 1.), [])

    def test_only_verified_continuation_skips_switch_search(self):
        lib = object.__new__(TargetLibrary)
        lib.cfg = Config()
        lib.raw = lib._add = lib._candidates = Mock()
        match = Match('dispatch', 2., 10., .9, 12, 0, .1)
        lib._verify = Mock(return_value=match)
        pcm = np.ones(11025, np.float32)
        with patch.object(Library, 'evidence', return_value=Evidence()) as baseline:
            result = lib._mono_evidence(pcm, 10., ('dispatch', 2.), .25)
            self.assertIs(result.continuation, match)
            baseline.assert_not_called()
            for expected in (('other', 2.), ('dispatch', 4.)):
                self.assertFalse(lib._mono_evidence(pcm, 10., expected, .25).can_switch)
            self.assertEqual(baseline.call_count, 2)


if __name__ == '__main__':
    unittest.main()
