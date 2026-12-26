"""Direct checks for the optional DSP library and its fallback."""
from pathlib import Path
import unittest
from unittest.mock import patch

import numpy as np


from gamesub import rust_dsp


@unittest.skipUnless(rust_dsp.spectral_library(), 'Build the spectral kernels first')
class SpectrumTest(unittest.TestCase):
    def test_peak_points_preserve_plateau_and_band_edges(self):
        from gamesub.police_fingerprint import fast_analyzer
        an = fast_analyzer(70)
        rng = np.random.default_rng(7)
        for rows, cols in ((1, 1), (24, 8), (256, 102)):
            samples = rng.integers(-2, 5, size=(rows, cols)).astype(float)
            actual = rust_dsp.peak_points(samples, .98, an.maxpksperframe, an.f_sd)
            self.assertIsNotNone(actual)
            with patch.object(rust_dsp, 'peak_points', return_value=None):
                np.testing.assert_array_equal(actual, an.peak_points(samples, .98))

    def test_onset_reused_only_for_matching_phase(self):
        from gamesub.target_fingerprint import TargetExtractor
        x = np.random.default_rng(90).normal(size=25909).astype('float32')
        cache = {}
        for shift in (0, 128):
            raw = TargetExtractor(11025, 70, 'raw')
            dense = TargetExtractor(11025, 140, 'raw')
            raw(x[shift:], spectra=cache, shift=shift)
            expected = dense(x[shift:])
            with patch.object(rust_dsp, 'onset', side_effect=AssertionError):
                actual = TargetExtractor(11025, 140, 'raw')(x[shift:], spectra=cache, shift=shift)
            np.testing.assert_array_equal(actual, expected)

    def test_reflected_frames_and_onset(self):
        def reference(x):
            y = x.copy()
            for i in range(1, x.shape[1]):
                y[:, i] = x[:, i] + (.98*y[:, i-1]-x[:, i-1])
            return y
        from gamesub.vendor import stft
        rng = np.random.default_rng(17)
        window = np.hanning(514)[1:-1]
        for n in (512, 513, 1024, 16537, 66150):
            x = rng.normal(size=(n, 2)).astype('float32')[:, 1]
            expected = abs(stft.stft(x, 512, 256, window))
            actual = rust_dsp.magnitude(x, window, 256)
            np.testing.assert_allclose(actual, expected, rtol=1e-11, atol=1e-11)
            np.testing.assert_allclose(rust_dsp.onset(actual),
                reference(expected)[:-1], atol=1e-10)
            with patch.object(rust_dsp, 'spectral_library', return_value=None):
                np.testing.assert_array_equal(rust_dsp.magnitude(x, window, 256), expected)

    def test_live_hashes_match_stock_without_numba(self):
        from gamesub.vendor.landmark import Analyzer, landmarks2hashes
        from gamesub.police_fingerprint import fast_analyzer
        rng = np.random.default_rng(42)
        noise = rng.standard_normal(25909).astype('float32')
        impulse = np.zeros(1024)
        impulse[::257] = 1.
        for density in (20, 70, 140):
            stock = Analyzer(density)
            with patch.dict('sys.modules', {'numba': None, 'gamesub.police_landmark_fast': None}):
                native = fast_analyzer(density)
                for samples in (noise, noise[128:], impulse, noise[:512]):
                    expected = stock.find_peaks(samples, 11025)
                    actual = native.find_peaks(samples, 11025)
                    np.testing.assert_array_equal(actual, expected)
                    np.testing.assert_array_equal(landmarks2hashes(native.peaks2landmarks(actual)),
                                                  landmarks2hashes(stock.peaks2landmarks(expected)))

    def test_enhanced_features_match_reference(self):
        from gamesub.target_fingerprint import TargetExtractor
        x = np.random.default_rng(22).normal(size=25909).astype('float32')
        for mode in ('raw', 'combined', 'adaptive'):
            actual = TargetExtractor(11025, 70, mode)(x)
            with patch.object(rust_dsp, 'spectral_library', return_value=None):
                expected = TargetExtractor(11025, 70, mode)(x)
            np.testing.assert_array_equal(actual, expected)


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
                                          np.median(np.lib.stride_tricks.sliding_window_view(
                                              np.pad(samples, ((0,0),(10,10)), 'edge'), 21, axis=1), axis=-1))


if __name__ == '__main__':
    unittest.main()
