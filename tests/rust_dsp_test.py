"""Direct checks for the optional DSP library and its fallback."""
from pathlib import Path
import unittest

import numpy as np
from scipy.ndimage import median_filter

from gamesub import rust_dsp


class LibraryPathTest(unittest.TestCase):
    def test_bundled_paths(self):
        contents = Path.cwd() / 'VeyraSub.app' / 'Contents'
        module = Path('runtime/app/gamesub/rust_dsp.py')
        self.assertEqual(rust_dsp.library_path(contents / 'Resources' / module, 'darwin'),
                         contents / 'Frameworks/libveyra_dsp.dylib')
        self.assertEqual(rust_dsp.library_path(Path.cwd() / module, 'win32'),
                         Path.cwd() / 'bin/veyra_dsp.dll')
        self.assertIsNone(rust_dsp.library_path(Path.cwd() / module, 'darwin'))


@unittest.skipUnless(rust_dsp.library() is not None, 'Build the native DSP library first')
class RustDspTest(unittest.TestCase):
    def test_vote_order_and_evidence(self):
        rng = np.random.default_rng(7)
        for minimum in (3, 4, 6, 9):
            for limit in (1, 9, 256):
                times = rng.integers(0, 100, size=48)
                pairs = list(enumerate(times.tolist()))
                rows, ends, evidence = [], [], {}
                for pair, t in zip(pairs, times.tolist()):
                    for n in (1, 65537, 1000000):
                        for delta in rng.integers(-10, 10, size=rng.integers(0, 5)):
                            offset = int(delta) + 12
                            rows.append((n << 10) + offset + t)
                            key = (n << 32) + (1 << 31) + offset
                            for center in (key-1, key, key+1):
                                evidence.setdefault(center, []).append(pair)
                    ends.append(len(rows))
                chosen = sorted((k for k, v in evidence.items() if len(v) >= minimum),
                                key=lambda k: (-len(evidence[k]), k))[:limit]
                result = rust_dsp.rank(np.array(rows, np.uint32), np.array(ends),
                                       times, 10, minimum, limit, pairs)
                self.assertEqual(result, (chosen, {k: set(evidence[k]) for k in chosen}))

    def test_capacity_falls_back_without_partial_votes(self):
        result = rust_dsp.rank(np.ones(5000, np.uint32), np.array([5000]),
                               np.array([0]), 10, 3, 3, [(42, 0)])
        self.assertIsNone(result)

    def test_median_matches_reference(self):
        x = np.random.default_rng(11).normal(size=(102, 17)).T
        for samples in (x, np.round(x), x[:, :1]):
            np.testing.assert_array_equal(rust_dsp.median21(samples),
                                          median_filter(samples, size=(1, 21), mode='nearest'))


if __name__ == '__main__':
    unittest.main()
