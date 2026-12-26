"""A compact, scope-limited song signature for music masked by voices and gameplay."""
import base64
from math import gcd

import numpy as np
from .rust_dsp import resample_poly, zero_phase, correlate

RATE = 5000
# Third-order Butterworth bandpass, 145–2050 Hz at 5000 Hz.
FILTER = np.array([
    [0.46451845307302103, 0.9290369061460421, 0.46451845307302103, 1.0, 1.334765717488574, 0.5876144677998183],
    [1.0, 0.0, -1.0, 1.0, -0.29390000764226876, -0.4364736280837685],
    [1.0, -2.0, 1.0, 1.0, -1.8070542247163999, 0.838242257558019],
])


def bandlimited(pcm, rate):
    divisor = gcd(RATE, rate)
    x = resample_poly(pcm, RATE//divisor, rate//divisor) if rate != RATE else pcm
    return zero_phase(FILTER, x).astype(np.float32)


def encode(pcm, rate):
    filtered = bandlimited(pcm, rate)
    return dict(samples=len(filtered),
                signs=base64.b64encode(np.packbits(filtered >= 0).tobytes()).decode('ascii'))


class SongProbe:
    def __init__(self, encoded):
        count = int(encoded['samples'])
        packed = base64.b64decode(encoded['signs'], validate=True)
        if not 3*RATE <= count <= 720*RATE or len(packed) != (count+7)//8:
            raise ValueError('invalid mission song signature')
        self.ref = np.unpackbits(np.frombuffer(packed, np.uint8), count=count).astype(np.float32)
        self.ref *= 2.
        self.ref -= 1.

    def supports(self, sample, start, origin):
        """Check only the predicted position. This cannot find or move a clock."""
        center = round((start - origin) * RATE)
        radius = round(.12 * RATE)
        size = len(sample)
        if center < radius or center + size + radius > len(self.ref):
            return False
        norm = np.linalg.norm(sample) * size**.5
        if norm < .02:
            return False
        ref = self.ref[center-radius:center+size+radius]
        scores = np.abs(correlate(ref, sample))
        peak = int(scores.argmax())
        # A coincidental peak nearby is not support. The strongest response
        # must be within four milliseconds of the already known position.
        return abs(peak - radius) <= round(.004 * RATE) and scores[peak] >= .055 * norm

    def match(self, sample, start, minimum_origin, origin=None):
        # Scan only this scene's pending or active song. Signed samples
        # retain alignment while discarding amplitude. Voices that bury
        # spectral landmarks can still leave a measurable correlation.
        size = len(sample)
        norm = np.linalg.norm(sample)*size**.5
        if norm < .02:
            return None
        left = 0
        right = min(len(self.ref)-size+1, round((start-minimum_origin)*RATE)+1)
        if origin is not None:
            center = round((start-origin)*RATE)
            left = max(0, center-round(.23*RATE))
            right = min(right, center+round(.23*RATE)+1)
        if right <= left:
            return None
        scores = np.abs(correlate(self.ref[left:right+size-1], sample)) / norm
        at = int(scores.argmax())
        score = float(scores[at])
        if score < (.128 if origin is not None else .157):
            return None
        if origin is None:
            # Reject repeats that offer two incompatible playback clocks.
            others = max(float(np.max(scores[:max(0, at - RATE//2)], initial=0)),
                         float(np.max(scores[at + RATE//2:], initial=0)))
            if score-others < .037:
                return None
        return start-(left+at)/RATE
