"""Preparation helpers for police audio; the runtime matcher remains Library.

Decode preserved mono Opus packets in process, with the same 312-sample skip
and native-rate interpretation as the verified police WAV extraction.
"""
import ctypes
import ctypes.util
import importlib.util
import sys
from functools import lru_cache
from math import gcd
from pathlib import Path

import numpy as np
from .rust_dsp import resample_poly


def load_asset_reader(asset_directory):
    path = Path(asset_directory) / '提取单条原声.py'
    spec = importlib.util.spec_from_file_location('police_asset_reader', path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def asset_ids(bank, stream_ids):
    """Preserve known IDs, disambiguating genuine within-bank hash collisions."""
    from collections import Counter
    counts = Counter(map(int, stream_ids))
    return [f'audio_{bank}_{int(sid):08x}' + (f'_s{i:05d}' if counts[int(sid)]>1 else '')
            for i, sid in enumerate(stream_ids)]


@lru_cache(maxsize=4)
def _resampling_filter(up, down):
    # scipy.signal.resample_poly's default Kaiser filter, at the same dtype
    # as radio mono(). Avoid redesigning identical taps a million times.
    maximum = max(up, down)
    if maximum == 1:
        return np.ones(1, np.float32)
    t = np.arange(-10*maximum, 10*maximum+1, dtype=np.float64)
    h = np.sinc(t/maximum) * np.kaiser(len(t), 5.)
    return (h / h.sum()).astype(np.float32)


def preparation_mono(pcm, source_rate, target_rate):
    y = pcm.astype(np.float32) / 32768
    if source_rate == target_rate:
        return y
    g = gcd(source_rate, target_rate)
    up, down = target_rate//g, source_rate//g
    return resample_poly(y, up, down, window=_resampling_filter(up, down))


class OpusDecoder:
    def __init__(self):
        bundled = Path(sys.executable).with_name('opus.dll')
        name = str(bundled) if sys.platform == 'win32' and bundled.is_file() else ctypes.util.find_library('opus')
        if not name and Path('/opt/homebrew/lib/libopus.dylib').exists():
            name = '/opt/homebrew/lib/libopus.dylib'
        if not name:
            raise RuntimeError('Preparation requires libopus')
        self.lib = ctypes.CDLL(name)
        self.lib.opus_decoder_create.argtypes = [ctypes.c_int32, ctypes.c_int, ctypes.POINTER(ctypes.c_int)]
        self.lib.opus_decoder_create.restype = ctypes.c_void_p
        self.lib.opus_decoder_destroy.argtypes = [ctypes.c_void_p]
        self.lib.opus_decode.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_int32,
                                        ctypes.c_void_p, ctypes.c_int, ctypes.c_int]
        self.lib.opus_decode.restype = ctypes.c_int

    def decode(self, entry):
        sid, count, rate, packets = entry
        error = ctypes.c_int()
        state = self.lib.opus_decoder_create(48000, 1, ctypes.byref(error))
        if error.value or not state:
            raise RuntimeError(f'opus_decoder_create: {error.value}')
        # Maximum legal Opus packet duration is 120 ms at the decoding rate.
        scratch = np.empty(5760, np.int16)
        parts = []
        try:
            for packet in packets:
                n = self.lib.opus_decode(state, packet, len(packet), scratch.ctypes.data, 5760, 0)
                if n < 0:
                    raise RuntimeError(f'Opus decode {sid:08x}: {n}')
                parts.append(scratch[:n].copy())
        finally:
            self.lib.opus_decoder_destroy(state)
        pcm = np.concatenate(parts)[312:312 + count]
        if len(pcm) != count:
            raise ValueError(f'Truncated stream {sid:08x}: {len(pcm)} != {count}')
        return pcm


@lru_cache(maxsize=12)
def _spread_basis(size, width):
    indices = np.arange(size)
    return np.exp(-.5*((indices[None,:]-indices[:,None])/width)**2)


def fast_analyzer(density):
    """Optional preparation acceleration. Tests require identical stock hashes.

    The native path computes the spectrum, onset emphasis and landmark pairs.
    The saved library uses the unmodified runtime fingerprint signature.
    """
    from .vendor.landmark import Analyzer, locmax
    from .rust_dsp import magnitude, onset
    from .native_compat import analyzer_loops
    forward, backward, pair = analyzer_loops()

    class FastAnalyzer(Analyzer):
        def spreadpeaksinvector(self, vector, width=4.0):
            # The forward and backward initial envelopes use the same fixed
            # Gaussian basis. Gather all peak columns in one NumPy operation.
            size = len(vector)
            peaks = locmax(vector, indices=True)
            if not len(peaks):
                return np.zeros(size)
            basis = _spread_basis(size, width)
            return np.maximum(0., (basis[peaks]*vector[peaks,None]).max(axis=0))

        def peak_points(self, s, decay):
            from .rust_dsp import peak_points
            points = peak_points(s, decay, self.maxpksperframe, self.f_sd)
            if points is not None:
                return points
            p = self._decaying_threshold_fwd_prune(s, decay)
            p = self._decaying_threshold_bwd_prune_peaks(s, p, decay)
            return np.column_stack(np.nonzero(p.T))

        def find_peaks(self, d, sr, *, spectrum=None, spectra=None, shift=0):
            if not len(d):
                return []
            decay = 1 - .01*(self.density*np.sqrt(self.n_hop/352.8)/35)
            key = ('raw-onset', shift)
            s = spectra.get(key) if spectra is not None else None
            if s is None:
                s = spectrum if spectrum is not None else magnitude(
                    d, np.hanning(self.n_fft+2)[1:-1], self.n_hop)
                maximum = np.max(s)
                if maximum > 0:
                    s = np.log(np.maximum(s, maximum/1e6))
                    s -= np.mean(s)
                s = onset(s)
                if spectra is not None:
                    spectra[key] = s
            return self.peak_points(s, decay).tolist()

        def _decaying_threshold_fwd_prune(self, sgram, a_dec):
            threshold = self.spreadpeaksinvector(np.max(sgram[:, :min(10, sgram.shape[1])], axis=1), self.f_sd)
            gaussian = np.exp(-.5 * (np.arange(-len(threshold), len(threshold) + 1) / self.f_sd) ** 2)
            return forward(sgram, threshold, gaussian, a_dec, self.maxpksperframe)

        def _decaying_threshold_bwd_prune_peaks(self, sgram, peaks, a_dec):
            threshold = self.spreadpeaksinvector(sgram[:, -1], self.f_sd)
            gaussian = np.exp(-.5 * (np.arange(-len(threshold), len(threshold) + 1) / self.f_sd) ** 2)
            return backward(sgram, peaks, threshold, gaussian, a_dec)

        def peaks2landmarks(self, peaks):
            a = np.asarray(peaks, dtype=np.int64).reshape(-1, 2)
            return pair(a, self.mindt, self.targetdt, self.targetdf, self.maxpairsperpeak)

    return FastAnalyzer(density)
