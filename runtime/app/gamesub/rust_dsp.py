"""Optional native kernels. All array storage belongs to the calling worker."""
import ctypes as ct
from functools import lru_cache
import os
from pathlib import Path
import sys
import threading
import weakref

import numpy as np
from . import portable_dsp as portable


def library_path(module, platform):
    root = Path(module).resolve().parents[3]
    if platform == 'darwin' and root.name == 'Resources':
        return root.parent / 'Frameworks' / 'libveyra_dsp.dylib'
    if platform == 'win32':
        return root / 'bin' / 'veyra_dsp.dll'
    return None


@lru_cache(maxsize=1)
def library():
    if os.environ.get('VEYRASUB_RUST_DSP') == '0':
        return None
    path = library_path(__file__, sys.platform)
    if path is None or not path.is_file():
        return None
    ptr, size = ct.c_void_p, ct.c_size_t
    try:
        dll = ct.CDLL(str(path))
        dll.veyra_rank_v1.argtypes = [ptr, size, ptr, ptr, size, ct.c_uint32,
                                     size, size, ptr, ptr, size, ptr]
        dll.veyra_rank_v1.restype = ct.c_int32
        dll.veyra_median_v1.argtypes = [ptr, ptr, size, size]
        dll.veyra_median_v1.restype = ct.c_int32
    except (OSError, AttributeError):
        return None
    return dll


def _index_array(a, dtype, writable=False):
    return (a.ndim == 1 and a.dtype == dtype and a.flags.c_contiguous
            and a.flags.aligned and (not writable or a.flags.writeable))


def count_hashes(data, counts):
    fn = getattr(library(), 'veyra_count_v1', None)
    if (fn is None or not _index_array(data, np.uint32)
            or not _index_array(counts, np.uint32, True) or len(counts) != 1 << 20):
        return False
    fn.argtypes = [ct.c_void_p, ct.c_size_t, ct.c_void_p]
    fn.restype = ct.c_int32
    if fn(data.ctypes.data, len(data), counts.ctypes.data):
        raise ValueError('Invalid candidate index size')
    return True


def invert(data, tracks, hot, positions, result, bits):
    fn = getattr(library(), 'veyra_invert_v1', None)
    if (fn is None or not _index_array(data, np.uint32) or not _index_array(tracks, np.uint32)
            or not _index_array(hot, np.bool_) or not _index_array(positions, np.uint64, True)
            or not _index_array(result, np.uint32, True) or len(hot) != 1 << 20
            or len(positions) != len(hot)):
        return False
    p, size = ct.c_void_p, ct.c_size_t
    fn.argtypes = [p, size, p, size, p, p, p, size, ct.c_uint32]
    fn.restype = ct.c_int32
    if fn(data.ctypes.data, len(data), tracks.ctypes.data, len(tracks), hot.ctypes.data,
          positions.ctypes.data, result.ctypes.data, len(result), bits):
        raise ValueError('Invalid candidate frame or offset')
    return True


@lru_cache(maxsize=1)
def _probe_kernel():
    dll = library()
    fn = getattr(dll, 'veyra_probe_v1', None)
    if fn is not None:
        p, n = ct.c_void_p, ct.c_size_t
        fn.argtypes = [p, p, n, p, n, ct.c_uint32, n, p, n, n, ct.c_int64, p, n, p, n, p]
        fn.restype = ct.c_int32
    return fn


def compact_probe(index, query, minimum, expected):
    """Borrow mapped arrays only for this call. None requests an unpruned retry."""
    fn = _probe_kernel()
    if fn is None:
        return None
    counts, offsets, packed = index.counts, index.offsets, index.packed
    if (len(offsets) != len(counts)+1 or not 2 <= index.frame_bits <= 30
            or index.cap < 0 or minimum < 1
            or any(a.ndim != 1 or a.dtype != dtype or not a.flags.c_contiguous or not a.flags.aligned
                   for a, dtype in ((counts, np.uint16), (offsets, np.uint32), (packed, np.uint32)))):
        return None
    pairs = [(h, t) for h, times in query.items() if 0 <= h < len(counts) for t in times]
    if not pairs or len(pairs) > 1_000_000 or any(not 0 <= t < 2**31-1 for _, t in pairs):
        return None
    points = np.asarray(pairs, dtype=np.uint32)
    scores = np.empty((min(65536, max(2048, 8*len(pairs))), 3), np.int64)
    hits = np.empty((min(262144, max(8192, 32*len(pairs))), 2), np.int64)
    used = ct.c_size_t()
    n = fn(counts.ctypes.data, offsets.ctypes.data, len(counts), packed.ctypes.data,
           len(packed), index.frame_bits, index.cap, points.ctypes.data, len(points),
           minimum, expected, scores.ctypes.data, len(scores), hits.ctypes.data,
           len(hits), ct.byref(used))
    if n < 0:
        return None
    return scores[:n], hits[:used.value], points


@lru_cache(maxsize=1)
def spectral_library():
    """An older DLL may still supply ranking and median filtering."""
    dll = library()
    if dll is None:
        return None
    ptr, size = ct.c_void_p, ct.c_size_t
    u32, u64 = ct.c_uint32, ct.c_uint64
    try:
        dll.veyra_spectrum_v1.argtypes = [ptr, size, ptr, size, ptr, size]
        dll.veyra_spectrum_v1.restype = ct.c_int32
        dll.veyra_onset_v1.argtypes = [ptr, size, size]
        dll.veyra_onset_v1.restype = ct.c_int32
        dll.gs_peak_prune.argtypes = [u32, u32, ptr, ptr, ptr, ct.c_double, u32, u32, ptr]
        dll.gs_peak_prune.restype = ct.c_int32
        dll.gs_peak_pair.argtypes = [ptr, u64, u32, u32, u32, u32, ptr, u64]
        dll.gs_peak_pair.restype = ct.c_int64
        if hasattr(dll, 'veyra_peak_points_v1'):
            dll.veyra_peak_points_v1.argtypes = [u32, u32, ptr, ptr, ct.c_double, u32, ptr, size]
            dll.veyra_peak_points_v1.restype = ct.c_int64
    except AttributeError:
        return None
    return dll


@lru_cache(maxsize=16)
def _peak_basis(rows, width):
    return np.exp(-.5 * (np.arange(-rows, rows+1) / width) ** 2)


def peak_points(s, decay, quota, width):
    dll = spectral_library()
    if not hasattr(dll, 'veyra_peak_points_v1') or not 0 < s.size <= 64_000_000:
        return None
    rows, cols = s.shape
    if rows > 256 or not 0 < quota <= 4096:
        return None
    s = np.require(s, dtype=np.float64, requirements=['C', 'A'])
    basis = _peak_basis(rows, width)
    out = np.empty((min(rows, int(quota))*cols, 2), dtype=np.int64)
    n = dll.veyra_peak_points_v1(rows, cols, s.ctypes.data, basis.ctypes.data,
                                 decay, int(quota), out.ctypes.data, len(out))
    return out[:n] if 0 <= n <= len(out) else None


def magnitude(samples, window, hop):
    from .vendor import stft
    dll = spectral_library()
    if (dll is not None and np.shape(window) == (512,) and np.ndim(samples) == 1
            and 512 <= len(samples) <= 16_000_000 and 0 < hop <= 512
            and (len(samples)//hop+1)*257 <= 64_000_000):
        x = np.require(samples, dtype=np.float64, requirements=['C', 'A'])
        w = np.require(window, dtype=np.float64, requirements=['C', 'A'])
        out = np.empty((257, len(x)//hop+1), np.float64)
        if not dll.veyra_spectrum_v1(x.ctypes.data, len(x), w.ctypes.data,
                                     hop, out.ctypes.data, out.size):
            return out
    return np.abs(stft.stft(samples, n_fft=len(window), hop_length=hop, window=window))


def onset(spectrum):
    """Consume the temporary log spectrum and discard the Nyquist bin."""
    dll = spectral_library()
    if dll is not None and spectrum.ndim == 2:
        rows = np.require(spectrum[:-1], dtype=np.float64, requirements=['C', 'A', 'W'])
        if not dll.veyra_onset_v1(rows.ctypes.data, *rows.shape):
            return rows
    return portable.onset(spectrum)


def median21(spectrum):
    dll = library()
    if dll is None or spectrum.ndim != 2:
        return None
    src = np.require(spectrum, dtype=np.float64, requirements=['C', 'A'])
    out = np.empty_like(src)
    if dll.veyra_median_v1(src.ctypes.data, out.ctypes.data, *src.shape):
        return None
    return out


def rank(rows, ends, times, bits, minimum, limit, pairs):
    dll = library()
    if (dll is None or not 0 < limit <= 65536 or len(ends) != len(times)
            or len(times) != len(pairs) or any(a.ndim != 1 for a in (rows, ends, times))):
        return None
    rows = np.require(rows, dtype=np.uint32, requirements=['C', 'A'])
    ends = np.require(ends, dtype=np.int64, requirements=['C', 'A'])
    times = np.require(times, dtype=np.int64, requirements=['C', 'A'])
    centers = np.empty(limit, np.int64)
    hits = np.empty(min(3*len(rows), max(4096, 32*limit)), np.uint64)
    used = ct.c_size_t()
    count = dll.veyra_rank_v1(rows.ctypes.data, len(rows), ends.ctypes.data,
                              times.ctypes.data, len(times), bits, minimum, limit,
                              centers.ctypes.data, hits.ctypes.data, len(hits), ct.byref(used))
    if count < 0:
        return None
    return _unpack_votes(centers, count, hits, used.value, pairs)


def _unpack_votes(centers, count, hits, used, pairs):
    chosen = centers[:count].tolist()
    grouped = {center: set() for center in chosen}
    for hit in hits[:used].tolist():
        grouped[chosen[hit >> 32]].add(pairs[hit & 0xffffffff])
    return chosen, grouped


@lru_cache(maxsize=1)
def _police_library():
    dll = library()
    if dll is None:
        return None
    p, n = ct.c_void_p, ct.c_size_t
    try:
        dll.veyra_police_open_v1.argtypes = [ct.c_char_p, n, ct.c_uint64, ct.c_uint64]
        dll.veyra_police_open_v1.restype = p
        dll.veyra_police_close_v1.argtypes = [p]
        dll.veyra_police_close_v1.restype = None
        dll.veyra_police_probe_v1.argtypes = [
            p, p, p, n, p, n, ct.c_uint32, n, n, n, p, p, p, n, p]
        dll.veyra_police_probe_v1.restype = ct.c_int32
    except AttributeError:
        return None
    return dll


class PoliceReader:
    """One bounded file cache per open immutable police index."""
    @classmethod
    def open(cls, index):
        dll = _police_library()
        if dll is None or sys.byteorder != 'little':
            return None
        counts, offsets, packed = index.counts, index.offsets, index.packed
        if (not isinstance(packed, np.memmap) or packed.mode != 'r'
                or len(offsets) != len(counts)+1 or not 2 <= index.frame_bits <= 30
                or not 0 < index.cap <= 65536 or packed.base is None
                or isinstance(packed.base, np.ndarray)
                or any(a.ndim != 1 or a.dtype != dtype or not a.flags.c_contiguous or not a.flags.aligned
                       for a, dtype in ((counts, np.uint32), (offsets, np.uint64), (packed, np.uint32)))):
            return None
        path = str(Path(packed.filename).resolve()).encode('utf-8')
        handle = dll.veyra_police_open_v1(path, len(path), packed.offset, len(packed))
        return cls(dll, handle, index) if handle else None

    def __init__(self, dll, handle, index):
        self.lock = threading.Lock()
        self._release = weakref.finalize(self, dll.veyra_police_close_v1, handle)
        self.dll, self.handle, self.index = dll, handle, index
        self._counts, self._offsets, self._packed = index.counts, index.offsets, index.packed

    def close(self):
        with self.lock:
            self._release()

    def probe(self, pairs, minimum, limit):
        if (not 3 <= minimum <= 255 or not 0 < limit <= 65536 or len(pairs) > 1_000_000
                or any(not 0 <= t < 2**31-1 for _, t in pairs)):
            return None
        idx = self.index
        if (idx.counts is not self._counts or idx.offsets is not self._offsets
                or idx.packed is not self._packed or len(self._offsets) != len(self._counts)+1):
            return None
        points = np.asarray(pairs, dtype=np.uint32)
        sizes = np.empty(len(points), np.uint32)
        centers = np.empty(limit, np.int64)
        hits = np.empty(max(4096, 32*limit), np.uint64)
        used = ct.c_size_t()
        with self.lock:
            if not self._release.alive:
                return None
            count = self.dll.veyra_police_probe_v1(
                self.handle, self._counts.ctypes.data, self._offsets.ctypes.data, len(self._counts),
                points.ctypes.data, len(points), idx.frame_bits, idx.cap, minimum, limit,
                sizes.ctypes.data, centers.ctypes.data, hits.ctypes.data, len(hits), ct.byref(used))
        if count == -3:
            raise ValueError('Invalid or unreadable police posting range')
        if count < 0:
            return None
        chosen, grouped = _unpack_votes(centers, count, hits, used.value, pairs)
        return chosen, grouped, dict(zip(points[:, 0].tolist(), sizes.tolist())) if chosen else {}


@lru_cache(maxsize=1)
def waveform_library():
    dll = library()
    if dll is None:
        return None
    p, n = ct.c_void_p, ct.c_size_t
    try:
        dll.veyra_resample_v1.argtypes = [p, n, n, n, n, p, n, p, n]
        dll.veyra_bandpass_v1.argtypes = [p, n, p, p]
        dll.veyra_smooth_v1.argtypes = [p, n, n, p, p]
        dll.veyra_correlate_v1.argtypes = [p, n, p, n, p]
        dll.veyra_idct_v1.argtypes = [p, n, n, p]
        dll.veyra_overlap_v1.argtypes = [p, n, p]
    except AttributeError:
        return None
    return dll


@lru_cache(maxsize=8)
def _scaled_taps(up, down):
    from .police_fingerprint import _resampling_filter
    return _resampling_filter(up, down) * np.float32(up)


def resample_poly(y, up, down, axis=0, window=None):
    """The live path supplies the cached odd, symmetric float32 FIR."""
    from .police_fingerprint import _resampling_filter
    if up == down:
        return y.copy()
    if window is None:
        window = _resampling_filter(up, down)
        if y.dtype == np.float64:
            t = np.arange(-10*max(up,down), 10*max(up,down)+1, dtype=float)
            h = np.sinc(t/max(up,down))*np.kaiser(len(t), 5.)
            window = h/h.sum()
    dll = waveform_library()
    if (dll is not None and axis == 0 and y.ndim in (1, 2) and y.dtype == np.float32
            and len(y) and 0 < up <= 65536 and 0 < down <= 65536 and up != down
            and window is _resampling_filter(up, down)):
        channels = 1 if y.ndim == 1 else y.shape[1]
        count = (len(y)*up+down-1)//down
        if 1 <= channels <= 8 and count <= 16_000_000:
            src = np.require(y, requirements=['C', 'A'])
            taps = _scaled_taps(up, down)
            out = np.empty((count,) + src.shape[1:], np.float32)
            if not dll.veyra_resample_v1(src.ctypes.data, len(src), channels, up, down,
                                         taps.ctypes.data, len(taps), out.ctypes.data, count):
                return out
    return portable.resample(y, up, down, axis, window)


# scipy.signal.butter(4, [300, 3500], fs=11025, btype='bandpass', output='sos').
# Keep the exact double coefficients of the shipped police template format.
_SOS = np.array([
    [.15049729714039098, .30099459428078196, .15049729714039098, 1., .3503448577703291, .07844557986354192],
    [1., 2., 1., 1., .6070620404933107, .5177170263385216],
    [1., -2., 1., 1., -1.6795303655842622, .7099371656463125],
    [1., -2., 1., 1., -1.8589185225188471, .8871826712067075],
])


def police_filter(rate):
    return _SOS.copy() if rate == 11025 else portable.police_filter(rate)


def zero_phase(sos, samples):
    """Odd reflection and steady-state endpoints for third-order bandpasses."""
    pad = 21
    if samples.ndim != 1 or len(samples) <= pad or sos.shape != (3, 6):
        raise ValueError('Expected mono PCM longer than 21 samples and three filter sections')
    x = np.concatenate((2*samples[0]-samples[pad:0:-1], samples,
                        2*samples[-1]-samples[-2:-pad-2:-1])).astype(float)
    fn = getattr(waveform_library(), 'veyra_zero_phase_v1', None)
    if fn is not None:
        coeff = np.require(sos, dtype=float, requirements=['C','A'])
        fn.argtypes = [ct.c_void_p, ct.c_size_t, ct.c_void_p]
        fn.restype = ct.c_int32
        if not fn(x.ctypes.data, len(x), coeff.ctypes.data):
            return x[pad:-pad]
    for _ in range(2):
        x = portable.sections(x, sos, steady=True)[::-1]
    return x[pad:-pad]


def bandpass(x, sos):
    dll = waveform_library()
    if dll is not None and np.ndim(x) == 1 and sos.shape == (4, 6):
        src = np.require(x, dtype=np.float64, requirements=['C', 'A'])
        coeff = np.require(sos, dtype=np.float64, requirements=['C', 'A'])
        out = np.empty_like(src)
        if not dll.veyra_bandpass_v1(src.ctypes.data, len(src), coeff.ctypes.data, out.ctypes.data):
            return out
    y = portable.sections(x, sos)
    y[1:] -= .9*y[:-1]
    return y


@lru_cache(maxsize=1)
def _gaussian():
    values = np.exp(-.5/25 * np.arange(-20, 21, dtype=float)**2)
    return (values / values.sum())[20:]


def smooth(s):
    dll = waveform_library()
    if dll is not None and s.ndim == 2 and s.dtype == np.float64:
        src = np.require(s, requirements=['C', 'A'])
        out = np.empty_like(src)
        if not dll.veyra_smooth_v1(src.ctypes.data, *src.shape, _gaussian().ctypes.data, out.ctypes.data):
            return out
    g = _gaussian()
    return portable.neighborhood(s, 41, 0) @ np.r_[g[:0:-1], g]


def correlate(x, ref):
    dll = waveform_library()
    if (dll is not None and x.ndim == ref.ndim == 1 and 0 < len(ref) <= len(x) <= 262144
            and x.dtype == ref.dtype == np.float64):
        a = np.require(x, requirements=['C', 'A'])
        b = np.require(ref, requirements=['C', 'A'])
        out = np.empty(len(a)-len(b)+1, np.float64)
        if not dll.veyra_correlate_v1(a.ctypes.data, len(a), b.ctypes.data, len(b), out.ctypes.data):
            return out
    return portable.correlate(x, ref)


def decode_coefficients(c):
    dll = waveform_library()
    if dll is not None and c.ndim == 2 and c.shape[1] in (176, 352):
        src = np.require(c, dtype=np.float64, requirements=['C', 'A'])
        out = np.empty_like(src)
        if not dll.veyra_idct_v1(src.ctypes.data, *src.shape, out.ctypes.data):
            return out
    return c @ portable.cosine_basis(c.shape[1])


def overlap_peaks(spec):
    dll = waveform_library()
    if dll is not None and spec.ndim == 2 and spec.shape[1] == 256:
        src = np.require(spec, dtype=np.float64, requirements=['C', 'A'])
        out = np.empty(src.shape, dtype=bool)
        if not dll.veyra_overlap_v1(src.ctypes.data, len(src), out.ctypes.data):
            return out
    view = portable.neighborhood
    contrast = spec-view(spec, 13, 1).mean(-1)
    contrast -= .75*view(contrast, 21, 0).mean(-1)
    peaks = (spec >= view(spec, 5, 1).max(-1)) & (contrast > .40)
    return view(peaks, 3, 0).any(-1)
