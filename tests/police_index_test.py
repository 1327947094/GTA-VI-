"""Native police streaming index, phase reuse, and verifier batch checks."""
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import numpy as np

from gamesub import rust_dsp
from gamesub.config import Config
from gamesub.target_fingerprint import TargetLibrary, TargetExtractor, TargetOptions, WaveformVerifier
from gamesub.unified_fingerprint import UnifiedTargetLibrary


@unittest.skipUnless(rust_dsp._police_library(), 'Build the police index kernels first')
class PoliceReaderTest(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        path = Path(tmp.name) / '测试 索引.npy'
        # Two tracks share a support bucket. An oversized hash must be
        # skipped and duplicate owners must preserve every query time.
        rng = np.random.default_rng(132)
        runs = []
        for i in range(100):
            rows = (rng.integers(1, 1128000, size=143) << 10) + rng.integers(0, 652, 143)
            runs.append([*rows, (7 << 10)+i+5, ((7+2**19) << 10)+i+5, (15 << 10)+i+7])
        runs.extend([[], [11]*251])
        sizes = np.array(list(map(len, runs)), dtype=np.uint32)
        np.save(path, np.array([r for run in runs for r in run], dtype=np.uint32))
        self.index = SimpleNamespace(counts=sizes, offsets=np.array([0, *sizes.cumsum()], np.uint64),
            packed=np.load(path, mmap_mode='r'), frame_bits=10, frame_mask=1023, cap=250)
        self.addCleanup(self.index.packed._mmap.close)
        self.reader = rust_dsp.PoliceReader.open(self.index)
        self.assertIsNotNone(self.reader)
        self.addCleanup(self.reader.close)

    def test_mixed_offsets_match_reference_across_cache_hits(self):
        lib = object.__new__(TargetLibrary)
        lib.posting_index = self.index
        query = {i: {i, i+2} for i in range(102)}
        pairs = [(h,t) for h,ts in query.items() for t in ts]
        for minimum, limit in [(6, 256), (4, 2), (9, 1), (6, 256)]:
            lib.options = TargetOptions(offset_limit=limit)
            expected = lib._packed_candidates(query, minimum)
            self.assertTrue(expected[0])
            self.assertEqual(self.reader.probe(pairs, minimum, limit), expected)
        self.assertEqual(self.reader.probe([(100, 1), (101, 1)], 6, 3), ([], {}, {}))

    def test_invalid_bounds_and_close(self):
        self.index.offsets[1] = 2000000
        with self.assertRaises(ValueError):
            self.reader.probe([(0, 1)], 6, 3)
        self.reader.close()
        self.assertIsNone(self.reader.probe([(2, 1)], 6, 3))

    def test_old_library_uses_existing_reader(self):
        with patch.object(rust_dsp, '_police_library', return_value=None):
            self.assertIsNone(rust_dsp.PoliceReader.open(self.index))


class ReuseTest(unittest.TestCase):
    def test_three_passes_share_only_identical_spectra(self):
        y = np.random.default_rng(4).normal(size=25909).astype('float32')
        extractors = [TargetExtractor(11025, d, m) for d,m in
                      [(70, 'raw'), (70, 'combined'), (140, 'raw')]]
        expected = [ex(y[i:]) for ex in extractors for i in (0, 128)]
        spectra = {}
        with patch.object(rust_dsp, 'magnitude', wraps=rust_dsp.magnitude) as call:
            got = [ex(y[i:], spectra=spectra, shift=i) for ex in extractors for i in (0, 128)]
        self.assertEqual(call.call_count, 2)
        for a,b in zip(expected,got):
            np.testing.assert_array_equal(a, b)

    def test_filter_once_per_view_after_overlap_check(self):
        lib = object.__new__(UnifiedTargetLibrary)
        lib.cfg, lib.options = Config(), TargetOptions()
        lib.verifier = WaveformVerifier(11025, lib.options)
        lib.tracks = {n: (str(n), '', 3.) for n in (1, 2)}
        lib.identities = {n: ('source'+str(n), 'standard') for n in (1, 2)}
        lib.last_diagnostics = {'candidates': []}
        rng = np.random.default_rng(82)
        ref = rng.normal(size=33075)
        lib.references = lambda _: ref
        x = rng.normal(size=25909)
        with patch.object(lib.verifier, '_filter', wraps=lib.verifier._filter) as call:
            for y in (x, x[::-1]):
                lib._verify([dict(n=n, count=15, score=15., position=.3) for n in (1,2)], y, 4.)
                lib._verify([dict(n=n, count=15, score=15., position=2.) for n in (1,2)], y, 4.)
        self.assertEqual(call.call_count, 6)
        self.assertEqual(sum(np.shares_memory(args[0], x) for args,_ in call.call_args_list), 2)


if __name__ == '__main__':
    unittest.main()
