"""Portable fallback for runtimes without the native DSP kernels."""
import numpy as np


def eligible_offsets(keys, minimum):
    """Return eligible +/-1 vote centers in ascending order for sorted keys."""
    if len(keys) < minimum:
        return np.empty(0, np.int64), np.empty(0, np.int64)
    # A center needs a consecutive group of minimum hits spanning <=2 frames.
    left, right = keys[:len(keys)-minimum+1], keys[minimum-1:]
    valid = right-left <= 2
    low, high = right[valid]-1, left[valid]+1
    centers = np.unique(np.concatenate((low, high, low[high-low == 2]+1)))
    counts = np.searchsorted(keys, centers+1, side='right')-np.searchsorted(keys, centers-1)
    return centers, counts


def forward(s, threshold, gaussian, decay, max_peaks):
    rows, cols = s.shape
    peaks = np.zeros((rows, cols))
    for col in range(cols):
        # Original sorts descending (value, frequency), after testing against
        # the threshold at the start of the column, not after each update.
        candidates = []
        for f in range(rows):
            local = (f == 0 or s[f, col] >= s[f-1, col]) and (f == rows-1 or s[f+1, col] < s[f, col])
            if local and s[f, col] > threshold[f]:
                candidates.append((s[f, col], f))
        candidates.sort(reverse=True)
        for val, f in candidates[:max_peaks]:
            np.maximum(threshold, val * gaussian[rows-f:2*rows-f], out=threshold)
            peaks[f, col] = 1
        threshold *= decay
    return peaks


def backward(s, peaks, threshold, gaussian, decay):
    rows, cols = s.shape
    for col in range(cols, 0, -1):
        candidates = []
        for f in range(rows):
            if peaks[f, col-1]:
                candidates.append((s[f, col-1], f))
        candidates.sort(reverse=True)
        for val, f in candidates:
            if val >= threshold[f]:
                np.maximum(threshold, val * gaussian[rows-f:2*rows-f], out=threshold)
                if col < cols:
                    peaks[f, col] = 0
            else:
                peaks[f, col-1] = 0
        threshold *= decay
    return peaks


def pair(peaks, mindt, targetdt, targetdf, fanout):
    result = np.empty((len(peaks) * fanout, 4), np.int64)
    n = 0
    for i in range(len(peaks)):
        col, f = peaks[i]
        count = 0
        for j in range(i+1, len(peaks)):
            col2, f2 = peaks[j]
            if col2 >= col + targetdt or count >= fanout:
                break
            if col2 >= col + mindt and abs(f2-f) < targetdf:
                result[n] = (col, f, f2, col2-col)
                n += 1
                count += 1
    return result[:n]
