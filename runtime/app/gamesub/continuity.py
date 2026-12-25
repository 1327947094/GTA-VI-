"""Audio-continuity detector for keeping the music presentation on screen.

The music region must survive quiet passages, ducking and momentary capture
dips while the game audio is still playing, but must not stay on screen after
playback really stopped.  This detector consumes only the newest PCM since the
previous feed and measures short-frame RMS with hysteresis around the silence
gate; a silent gap longer than ``gap_tolerance`` marks playback as stopped.
"""
import math

import numpy as np


class AudioContinuity:
    FRAME_SECONDS = 0.05
    ENTER_DB = -62.0
    EXIT_DB = -68.0
    GAP_TOLERANCE = 0.35

    def __init__(self, rate=11025, *, frame_seconds=FRAME_SECONDS, enter_db=ENTER_DB,
                 exit_db=EXIT_DB, gap_tolerance=GAP_TOLERANCE):
        self.rate = float(rate)
        self.frame_seconds = float(frame_seconds)
        self.enter_db = float(enter_db)
        self.exit_db = float(exit_db)
        self.gap_tolerance = float(gap_tolerance)
        self.reset()

    def reset(self):
        self.last_end = None
        self.playing = False
        self.audible_since = None
        self.last_audible_end = None
        self.stopped_at = None

    def state(self):
        return self.playing

    def feed(self, pcm, end):
        """Consume the newest audio ending at monotonic ``end`` (seconds)."""
        y = np.asarray(pcm, dtype='float32')
        if y.ndim > 1:
            y = y.mean(axis=1)
        if not len(y):
            return self.playing
        frame = max(1, round(self.rate * self.frame_seconds))
        if self.last_end is None:
            # Start with the newest short frame; earlier audio predates monitoring.
            segment = y[-frame:]
            start = end - len(segment) / self.rate
        else:
            if end <= self.last_end:
                return self.playing
            count = min(len(y), int(round((end - self.last_end) * self.rate)))
            if count <= 0:
                return self.playing
            segment = y[-count:]
            start = end - len(segment) / self.rate
            self.last_end = end
        if self.last_end is None:
            self.last_end = end
        for offset in range(0, len(segment), frame):
            block = segment[offset:offset + frame]
            if len(block) < max(1, frame // 2):
                break
            rms = float(np.sqrt(np.mean(block.astype('float64') ** 2)))
            level = 20.0 * math.log10(max(1e-5, rms))
            frame_end = start + (offset + len(block)) / self.rate
            threshold = self.exit_db if self.playing else self.enter_db
            if level >= threshold:
                self.last_audible_end = frame_end
                if not self.playing:
                    self.playing = True
                    self.audible_since = start + offset / self.rate
                    self.stopped_at = None
            elif self.playing and frame_end - self.last_audible_end > self.gap_tolerance:
                self.playing = False
                self.stopped_at = self.last_audible_end
        return self.playing
