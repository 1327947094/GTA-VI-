"""Bounded song presentation from confirmed game-recording timelines."""
import json
import re
from bisect import bisect_right
from dataclasses import replace
from .fingerprint import Evidence
from .tracker import Timeline, Tracker


_FINAL_PERIODS = re.compile(r'''[.。．]+(?=[\s.。．"'”’」』）)\]】》〉}»]*$)''')


def lyric_text(value):
    """Format lyric line endings without changing stored text or cue timing."""
    return '\n'.join(_FINAL_PERIODS.sub('', line).rstrip()
                     for line in str(value or '').splitlines())


class MusicTracker(Tracker):
    """Keep a confirmed song's clock across masking/breaks, with bounded expiry."""
    # VeyraSub local patch: game music can pause, duck or drop below the capture
    # gate during an intro, an instrumental break or a quiet passage.  Hold the
    # last confirmed timeline for at most 30 s from the latest confirmation (any
    # accepted lock/continuation).  A new song still needs the normal two-hit
    # confirmation; once super() locks it, the new audio_id/revision replaces
    # the held song immediately.  song_snapshot keeps the natural track end
    # (stamp + duration - pos) as a hard deadline, unaffected by this hold.
    HOLD_SECONDS = 30.0
    # Keep the earlier short-silence grace so search anchors survive a brief
    # quiet gap without a full re-confirmation; after that the 30 s hold takes
    # over until the last confirmation's window expires.
    SILENCE_GRACE = 6.0
    # 0.6.0 station switch: if audio stays audible (non-silent) after a silent
    # gap but neither the old song nor any new song can be matched for this
    # long, the old timeline belongs to another station/recording. Keep the
    # old lyrics for this short grace only, not for the full 30 s hold.
    AFTER_SILENCE_GRACE = 1.5
    # Audio-continuity path: while the captured audio really stopped playing,
    # keep the last confirmed song for this grace only, then clear it.
    STOP_GRACE = 3.0
    # Precision-first presentation of uncertain song matches: while audio is
    # still playing, a confirmed timeline is hidden after this long without
    # either a direct confirmation or a wide local re-anchor.  The 8..12 s
    # product window is centred at 10 s.
    SUPPORT_GRACE = 10.0
    # A confirmed dispatch can mask music. It never confirms the song itself.
    POLICE_GRACE = 12.0
    MASKED_LIMIT = 22.0
    # A stable song that abruptly loses support outside a dispatch should
    # stop displaying quickly. Keep the search anchor for recovery.
    DROPOUT_GRACE = 1.5
    DISPATCH_LOOKBACK = 4.0
    # If a same-song candidate is already pending at the support boundary,
    # give it one extra window to finish the normal confirmation instead of
    # flashing the old lyrics off and straight back on.
    SAME_SONG_GRACE = 0.5
    # Wide local re-anchor around the projected position (seconds, at most
    # once per this interval while normal confirmation is missing).
    REANCHOR_RADIUS = 2.0
    REANCHOR_INTERVAL = 0.5

    def __init__(self, cfg):
        # VeyraSub local patch: keep the original search behaviour
        # (track_memory=5) and a coast that never cuts a confirmed clock short.
        # The effective presentation window is last_confirmed_at + 30 s,
        # applied in _lock() and update().
        super().__init__(replace(cfg, coast=12., track_memory=5.))
        self.last_confirmed_at = None
        self.stable_hits = 0
        self.music_mode = False
        self.recovered_at = None
        self.quiet_gap = False
        self.police_at = None
        self.silence_since = None
        self.after_silence = False
        self.unmatched_since = None
        self.stop_since = None
        self.reason = ''
        self._reanchor_checked_at = None

    def _lock(self, match, pos, now):
        if self.line.audio_id != match.audio_id:
            self.recovered_at = None
        elif self.last_confirmed_at is not None and now-self.last_confirmed_at >= 2.:
            self.recovered_at = now
        self.quiet_gap = False
        consecutive = (self.line.audio_id == match.audio_id
                       and self.last_confirmed_at is not None
                       and 0 < now-self.last_confirmed_at <= self.DROPOUT_GRACE)
        self.stable_hits = min(3, self.stable_hits+1) if consecutive else 1
        super()._lock(match, pos, now)
        self.last_confirmed_at = now
        self.stop_since = None
        self.silence_since = None
        self.after_silence = False
        self.unmatched_since = None
        self.reason = 'confirmed'
        hold_until = now + self.HOLD_SECONDS
        # Keep the published clock alive for the whole hold window. Keep line
        # and anchor the same object: Engine._apply_evidence checks identity to
        # recognize the selected reference anchor.
        self.line = self.anchor = replace(self.line, expires=max(self.line.expires, hold_until))
        self._reanchor_checked_at = None

    def reanchor_hint(self, now):
        """Projected old-song position for a throttled wide local search.

        The anchor survives a support-grace hide, so a strong local match can
        restore the presentation during the same bounded hold window.
        """
        anchor = self.anchor
        if (anchor is None or not anchor.audio_id or self.last_confirmed_at is None
                or not 0 <= now-self.last_confirmed_at < self.HOLD_SECONDS
                or now > anchor.source_end
                or not 0 <= now-anchor.stamp <= self.HOLD_SECONDS):
            return None
        if (self._reanchor_checked_at is not None
                and now-self._reanchor_checked_at < self.REANCHOR_INTERVAL):
            return None
        self._reanchor_checked_at = now
        return anchor.audio_id, anchor.pos+now-anchor.stamp

    def accept_reanchor(self, match, now):
        """Adopt a strong wide-window same-song match at its measured position."""
        anchor = self.anchor
        if (anchor is None or match.audio_id != anchor.audio_id
                or self.last_confirmed_at is None
                or not 0 <= now-self.last_confirmed_at < self.HOLD_SECONDS):
            return self.line
        self.revision += 1
        self._lock(match, match.offset_seconds, now)
        self.reason = 'reanchored'
        return self.line

    def update(self, evidence, now, silent=False, continuity=None):
        if continuity is not None:
            if self.music_mode and silent and self.line.state == 'LOCKED':
                self.quiet_gap = True
            return self._update_continuous(evidence, now, continuity)
        return self._update_legacy(evidence, now, silent)

    def _update_continuous(self, evidence, now, continuity):
        """Hold a confirmed song while captured audio is continuously playing.

        Confirmed police traffic can extend SUPPORT_GRACE up to MASKED_LIMIT.
        The Engine keeps searching for local re-anchors during that gap.
        A new song still replaces the old one as soon as super()
        confirms its lock; the natural song end and the 30 s confirmation
        bound also apply.
        """
        old = self.line
        playing = bool(continuity.playing)
        hold_until = (None if self.last_confirmed_at is None
                      else self.last_confirmed_at + self.HOLD_SECONDS)
        holding = (old.state == 'LOCKED' and bool(old.audio_id)
                   and hold_until is not None and now < hold_until)
        if holding and not playing:
            # Real stop: keep the clock for a short grace, then clear line+anchor.
            if self.stop_since is None:
                self.stop_since = now
            if now - self.stop_since < self.STOP_GRACE:
                self.reason = 'stopped_hold'
                self.line = replace(old, expires=max(old.expires, hold_until))
                return self.line
            self.stop_since = None
            self.after_silence = False
            self.unmatched_since = None
            self.reason = 'stopped_3s'
            return super().update(Evidence(), now, True)
        if playing:
            self.stop_since = None
            self.silence_since = None
            self.after_silence = False
            self.unmatched_since = None
        # Audio is playing (or there is no locked timeline to hold): let the
        # generic tracker process acoustic evidence. A different-song discovery
        # must not be blocked by the old song's anchor.
        saved_anchor = self.anchor
        incoming = evidence.discovery
        if (incoming is not None and old.state == 'LOCKED' and old.audio_id
                and incoming.audio_id != old.audio_id and not evidence.can_switch):
            self.anchor = None
        line = super().update(evidence, now, False)
        if self.anchor is None and saved_anchor is not None:
            self.anchor = saved_anchor
        # A fresh lock accepted by super() (same song or confirmed new song)
        # is used at once.
        if line.state == 'LOCKED' and line is not old:
            self.reason = 'confirmed'
            return line
        # While audio keeps playing, keep missing or unconfirmed evidence only
        # within the support grace.  A pending same-song candidate gets one
        # extra window to confirm rather than flashing off at the boundary.
        if holding and playing:
            elapsed = now-self.last_confirmed_at
            grace = self.SUPPORT_GRACE
            if (self.stable_hits >= 3 and (self.police_at is None
                    or self.last_confirmed_at-self.police_at > self.DISPATCH_LOOKBACK)):
                grace = self.DROPOUT_GRACE
            # Without a police worker, rely on a brief dip or recent recovery
            # of this same song. A clean cutoff still uses the short deadline.
            if self.music_mode:
                if self.quiet_gap:
                    grace = max(grace, self.SILENCE_GRACE)
                if (self.recovered_at is not None
                        and 0 <= self.last_confirmed_at-self.recovered_at <= self.SUPPORT_GRACE):
                    grace = self.MASKED_LIMIT
            if self.police_at is not None and self.last_confirmed_at < self.police_at <= now:
                grace = min(self.MASKED_LIMIT, self.police_at-self.last_confirmed_at+self.POLICE_GRACE)
            if elapsed >= grace:
                pending_same = (self.candidate is not None and self.hits >= 1
                                and bool(old.audio_id)
                                and self.candidate.audio_id == old.audio_id)
                if not (pending_same
                        and elapsed < min(self.MASKED_LIMIT, grace+self.SAME_SONG_GRACE)):
                    self.reason = 'unsupported'
                    self.line = Timeline('LOST')
                    return self.line
            self.reason = 'held_playing'
            self.line = replace(old, expires=max(old.expires, hold_until))
            return self.line
        self.reason = 'searching'
        return line

    def _update_legacy(self, evidence, now, silent=False):
        """Pre-continuity behaviour, kept for callers without an audio detector."""
        old = self.line
        if silent:
            if self.silence_since is None:
                self.silence_since = now
            if (now-self.silence_since < self.SILENCE_GRACE
                    and old.state == 'LOCKED' and now < old.expires):
                self.unmatched_since = None
                return old
            # A long silence clears the old line and anchor through super();
            # it is no longer a "returning from silence" boundary.
            self.after_silence = False
            self.unmatched_since = None
        else:
            # Remember that this non-silent window resumes after a silent gap;
            # keep the flag until the old song is supported again or dropped.
            if self.silence_since is not None:
                self.after_silence = True
                self.silence_since = None
        # 0.6.0 station switch: a discovery for a different song must not be
        # blocked by the old song's anchor. Without evidence.can_switch the
        # generic tracker treats it as "relocating" and discards the candidate
        # on every window until the old anchor expires (or for the whole 30 s
        # hold), leaving the previous station's lyrics up. Hide the old anchor
        # for this update so the new song enters the normal two-hit discovery;
        # keep the old line (and restore the anchor if nothing locks) so a
        # spurious one-off discovery still lets the old song continue.
        saved_anchor = self.anchor
        incoming = evidence.discovery
        if (incoming is not None and old.state == 'LOCKED' and old.audio_id
                and incoming.audio_id != old.audio_id and not evidence.can_switch):
            self.anchor = None
        line = super().update(evidence, now, silent)
        if self.anchor is None and saved_anchor is not None:
            self.anchor = saved_anchor
        # A *fresh* lock accepted by super() (a new Timeline object) is either
        # evidence for the same song or a confirmed new song; use it at once.
        # The old held Timeline object returned unchanged is handled below.
        if line.state == 'LOCKED' and line is not old:
            self.after_silence = False
            self.unmatched_since = None
            return line
        # VeyraSub local patch (0.6.0): when the listener switches the radio
        # station, the new recording is discovered at once but may be unable to
        # lock yet (or may never satisfy the short-candidate PCM requirement).
        # After two consistent hits for a *different* audio_id the old lyrics
        # are known to be stale: drop the old song now instead of hiding it
        # behind the 30 s hold. A lone unconfirmed candidate still leaves the
        # old song visible, so a single stray discovery cannot blank the lyrics.
        if (old.state == 'LOCKED' and old.audio_id and self.candidate is not None
                and self.candidate.audio_id != old.audio_id
                and self.hits >= self.cfg.confirm):
            self.after_silence = False
            self.unmatched_since = None
            self.line = line
            return line
        # Missing evidence, silence or an unconfirmed same-song candidate: keep
        # the last confirmed timeline (and its advancing clock / lyrics) until
        # the 30 s window from the last confirmation has elapsed.
        if old.state == 'LOCKED' and self.last_confirmed_at is not None:
            hold_until = self.last_confirmed_at + self.HOLD_SECONDS
            if now < hold_until:
                supported = (evidence.ambiguous or evidence.discovery is not None
                             or evidence.continuation is not None)
                if supported:
                    self.unmatched_since = None
                elif self.after_silence:
                    # Non-silent, unsupported audio right after a silent gap:
                    # give a same-song re-lock a short moment, then drop the
                    # old station's lyrics instead of holding them for 30 s.
                    if self.unmatched_since is None:
                        self.unmatched_since = now
                    elif now - self.unmatched_since >= self.AFTER_SILENCE_GRACE:
                        self.after_silence = False
                        self.unmatched_since = None
                        self.line = Timeline('LOST')
                        return self.line
                self.line = replace(old, expires=max(old.expires, hold_until))
                return self.line
        return line


def song_metadata(encoded):
    try:
        info = json.loads(encoded or '{}')
    except (ValueError, TypeError):
        return None
    if not isinstance(info, dict) or not isinstance(info.get('categories'), list) or 'music' not in info['categories']:
        return None
    title, artist = info.get('title'), info.get('artist', '')
    if not isinstance(title, str) or not title.strip() or not isinstance(artist, str):
        return None
    return dict(title=title.strip(), artist=artist.strip(), instrumental=info.get('instrumental') is True)


def song_snapshot(metadata, cues, line, duration, offset, now):
    if not metadata or line.state != 'LOCKED' or now >= line.expires:
        return None
    position = line.pos + now - line.stamp
    if not 0 <= position <= duration:
        return None
    at = position + offset
    deadline = min(line.expires, line.stamp + duration - line.pos)
    if deadline <= now:
        return None
    following = bisect_right(cues, at, key=lambda cue: cue[0])

    def has_text(i):
        return any((text or '').strip() for text in cues[i][2:4])

    current = next((i for i in range(following-1, -1, -1)
                    if at < cues[i][1] and has_text(i)), -1)
    if current >= 0:
        center = current
    else:
        # Between verses (interlude) or after the last verse: keep highlighting
        # the last text cue that actually started. During the intro none has
        # played yet, so current_index stays -1 and center is the next verse.
        last_played = next((i for i in range(following-1, -1, -1)
                            if has_text(i)), -1)
        if last_played >= 0:
            current = center = last_played
        else:
            center = next((i for i in range(following, len(cues))
                           if has_text(i)), None)
    stop = center if center is not None else following
    # The interface caches a queue of N+1 entries for 1..7 visible lines. The
    # widest layout (7 lines) needs three text cues above its center, the
    # center, three visible lines below and one hidden bottom entry: at most
    # 3 + 1 + 4 = 8 cues. Give back that bounded window (the consumer decides
    # how many entries it currently shows); never send the whole song.
    before = []
    for i in range(stop-1, -1, -1):
        if has_text(i):
            before.append(i)
            if len(before) == 3:
                break
    before.reverse()
    after = []
    if center is not None:
        for i in range(center+1, len(cues)):
            if has_text(i):
                after.append(i)
                if len(after) == 4:
                    break
    indices = before + ([center] if center is not None else []) + after
    window = []
    for i in indices:
        a, b, original, translation, _ = cues[i]
        window.append(dict(index=i, start_seconds=a, end_seconds=b,
                           original=lyric_text(original), translation=lyric_text(translation)))
    return dict(metadata, audio_id=line.audio_id, current_index=current, cues=window,
                position_seconds=round(at, 3), playout_us=round(line.stamp*1_000_000),
                valid_until_us=round(deadline*1_000_000))


def presentation_key(music):
    if music is None:
        return None
    return (music['audio_id'], music['title'], music['artist'], music['instrumental'],
            music['current_index'], music['valid_until_us'],
            tuple((c['index'], c['start_seconds'], c['end_seconds'], c['original'], c['translation'])
                  for c in music['cues']))
