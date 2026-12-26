"""Compare the optional Rust PCM kernels to the original SciPy paths."""
import unittest
from unittest.mock import patch

import numpy as np
try:
    from scipy import fft, ndimage, signal
except ModuleNotFoundError as exc:
    raise unittest.SkipTest("Install SciPy for development reference comparisons") from exc

from gamesub import rust_dsp as dsp
from gamesub.fingerprint import resample_audio
from gamesub.police_fingerprint import _resampling_filter
from gamesub.recognition_groups import ContinuousPCM
from gamesub.target_fingerprint import TargetOptions, WaveformVerifier
from gamesub.waveform_templates import encode, decode


class FallbackTest(unittest.TestCase):
    def test_older_library_keeps_portable_fallback(self):
        dsp.waveform_library.cache_clear()
        self.addCleanup(dsp.waveform_library.cache_clear)
        with patch.object(dsp, 'library', return_value=object()):
            self.assertIsNone(dsp.waveform_library())
            x = np.linspace(-1, 1, 9601, dtype=np.float32)
            np.testing.assert_array_equal(resample_audio(x, 48000, 11025),
                                          signal.resample_poly(x, 147, 640))
            np.testing.assert_allclose(dsp.decode_coefficients(np.ones((1, 176))),
                                          fft.idct(np.ones((1, 176)), norm='ortho'), atol=1e-12, rtol=0)


@unittest.skipUnless(dsp.waveform_library(), 'Build the native waveform kernels first')
class WaveformTest(unittest.TestCase):
    def setUp(self):
        self.rng = np.random.default_rng(41)

    def test_polyphase_taps_and_multichannel_boundaries(self):
        for up, down in ((1, 4), (147, 640), (2, 1), (441, 320), (147, 1280), (1, 20)):
            m = max(up, down)
            h = signal.firwin(20*m+1, 1/m, window=('kaiser', 5.)).astype('float32')
            np.testing.assert_array_equal(_resampling_filter(up, down), h)
            for shape in ((1,), (13, 8), (11531, 2)):
                x = self.rng.standard_normal(shape).astype('float32')[::-1]
                expected = signal.resample_poly(x, up, down, axis=0, window=h)
                np.testing.assert_array_equal(resample_audio(x, down, up), expected)

    def test_streaming_has_no_chunk_boundary_discontinuities(self):
        x = self.rng.normal(size=(49017, 2)).astype('float32')
        stream = ContinuousPCM(48000)
        y = np.concatenate([stream.push(block) for block in np.array_split(x, 137)])
        reference = signal.resample_poly(x, 147, 640, axis=0)
        self.assertGreater(len(y), 11025)
        np.testing.assert_array_equal(y, reference[:len(y)])

    def test_onset_filter_and_spectral_enhancement(self):
        x = self.rng.normal(size=25909).astype('float32')
        sos = signal.butter(4, [300, 3500], fs=11025, btype='bandpass', output='sos')
        expected = signal.lfilter([1, -.9], [1], signal.sosfilt(sos, x))
        np.testing.assert_allclose(dsp.bandpass(x, dsp.police_filter(11025)), expected, atol=1e-12)
        for cols in (1, 3, 106):
            s = self.rng.normal(size=(cols, 257)).T
            np.testing.assert_allclose(dsp.smooth(s), ndimage.gaussian_filter1d(s, 5, axis=0), atol=1e-13)
            spec = s[:-1].T
            with patch.object(dsp, 'waveform_library', return_value=None):
                expected = dsp.overlap_peaks(spec)
            np.testing.assert_array_equal(dsp.overlap_peaks(spec), expected)

    def test_valid_lags_polarity_and_dynamic_range(self):
        for n, width in ((1, 1), (450, 32), (513, 501), (8192, 4087), (25909, 24000)):
            x = self.rng.normal(size=n)
            for gain in (0., -1., 1e-9):
                ref = x[-width:]*gain
                actual = dsp.correlate(x, ref)
                expected = signal.correlate(x, ref, mode='valid', method='fft')
                np.testing.assert_allclose(actual, expected, atol=abs(gain)*1e-9, rtol=1e-10)
                if gain:
                    self.assertEqual(np.argmax(abs(actual)), n-width)

    def test_sparse_and_dense_template_decode(self):
        for width in (176, 352):
            c = self.rng.normal(size=(10, width))
            np.testing.assert_allclose(dsp.decode_coefficients(c), fft.idct(c, norm='ortho'), atol=1e-11)
        for n in (19117, 25913):
            raw = encode(self.rng.normal(size=n))
            with patch.object(dsp, 'waveform_library', return_value=None):
                expected = decode(raw, max_samples=n)
            np.testing.assert_allclose(decode(raw, max_samples=n), expected, atol=1e-11)

    def test_verifier_position_and_no_match(self):
        verifier = WaveformVerifier(11025, TargetOptions())
        ref = self.rng.normal(size=33075).astype('float32')
        for query in (-ref[110:23000], self.rng.normal(size=22890)):
            actual = verifier(query, ref, 2.1)
            with patch.object(dsp, 'waveform_library', return_value=None):
                expected = verifier(query, ref, 2.1)
            if expected is None:
                self.assertIsNone(actual)
            else:
                self.assertEqual(actual['position'], expected['position'])
                self.assertAlmostEqual(actual['correlation'], expected['correlation'], places=10)


if __name__ == '__main__':
    unittest.main()
