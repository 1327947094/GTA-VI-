"""Optional native kernels. All array storage belongs to the calling worker."""
import ctypes as ct
from functools import lru_cache
import os
from pathlib import Path
import sys

import numpy as np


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
    chosen = centers[:count].tolist()
    grouped = {center: set() for center in chosen}
    for hit in hits[:used.value].tolist():
        grouped[chosen[hit >> 32]].add(pairs[hit & 0xffffffff])
    return chosen, grouped
