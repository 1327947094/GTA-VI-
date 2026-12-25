//! Music snapshot state and rolling-lyrics queue.
//!
//! `MusicController` owns the active lyric snapshot and a fixed rolling buffer
//! of `visible_lines + 1` cue slots. At rest the current cue sits in the focus
//! slot (`visible_lines / 2`); the last slot is below the lyrics viewport.
//! When the upstream focus advances to the next buffered entry, the whole
//! buffer rolls up by one slot. Only when that animation finishes is the top
//! entry deleted and the preloaded bottom entry added.
//!
//! Time is passed in explicitly (`Instant` for animation, QPC microseconds for
//! `valid_until_us`) so everything here is deterministic and unit-testable.

use crate::config::{MAX_LYRIC_LINES, MIN_LYRIC_LINES};
use crate::protocol::{MusicCue, MusicState};
use std::time::{Duration, Instant};

/// Duration of one whole-column lyric roll (520 ms, smoothstep ease-in-out).
pub const SCROLL_DURATION_MS: u64 = 520;
pub const SCROLL_DURATION: Duration = Duration::from_millis(SCROLL_DURATION_MS);

/// The lyric row a snapshot wants highlighted. During the intro or an
/// interlude (`current_index == -1`) the next upcoming cue is centred; when it
/// becomes current the focus does not move, it only brightens.
pub fn focus_target(music: &MusicState) -> i64 {
    if music.current_index >= 0 {
        music.current_index
    } else {
        let upcoming = music
            .cues
            .iter()
            .find(|cue| {
                cue.start_seconds >= music.position_seconds
                    && cue.end_seconds > music.position_seconds
            })
            .map(|cue| cue.index);
        upcoming.or_else(|| music.first_cue_index()).unwrap_or(music.current_index)
    }
}

fn same_song(previous: &MusicState, next: &MusicState) -> bool {
    if !previous.audio_id.is_empty() || !next.audio_id.is_empty() {
        previous.audio_id == next.audio_id
    } else {
        previous.title == next.title && previous.artist == next.artist
    }
}

fn visible_count(lines: u32) -> usize {
    lines.clamp(MIN_LYRIC_LINES, MAX_LYRIC_LINES) as usize
}

/// Slot containing the highlighted cue at rest: one centre-biased slot for
/// even counts, the exact middle for odd counts.
pub fn focus_slot(visible_lines: usize) -> usize {
    visible_lines / 2
}

/// Build the ideal resting buffer around `target`: `F` previous cues,
/// the target, the remaining visible cues below it, plus one hidden cue.
/// The returned vector always has `visible_lines + 1` slots; slots without a
/// cue at the start/end of the song are `None`.
pub fn build_buffer(music: &MusicState, target: i64, visible_lines: usize) -> Vec<Option<MusicCue>> {
    let n = visible_lines.max(1);
    let focus = focus_slot(n);
    let mut out = vec![None; n + 1];
    if music.cues.is_empty() {
        return out;
    }
    let sorted = &music.cues;
    let pos = sorted
        .iter()
        .position(|cue| cue.index == target)
        .or_else(|| sorted.iter().position(|cue| cue.index == music.current_index))
        .unwrap_or(0);
    for back in 0..=focus.min(pos) {
        out[focus - back] = Some(sorted[pos - back].clone());
    }
    // Slots after focus run through the last buffer slot (the hidden +1).
    for ahead in 1..=(n - focus) {
        if let Some(cue) = sorted.get(pos + ahead) {
            out[focus + ahead] = Some(cue.clone());
        }
    }
    out
}

#[derive(Clone, Debug)]
struct Roll {
    started: Instant,
    target: i64,
    /// Cue to place in the last (hidden) slot only after this roll finishes.
    appended: Option<MusicCue>,
}

#[derive(Debug)]
pub struct MusicController {
    active: Option<MusicState>,
    /// When an explicit clear (`None`, or an already-expired snapshot) began
    /// the linger window. `None` while active means the origin is the
    /// snapshot's own `valid_until_us`.
    cleared_at_us: Option<i64>,
    /// Number of visible lyric entries (1..=7); buffer length is this + 1.
    visible_lines: usize,
    /// Slots 0..=visible_lines; the focus slot holds the current target at
    /// rest. During a roll this is still the pre-roll buffer.
    buffer: Vec<Option<MusicCue>>,
    roll: Option<Roll>,
    revision: u64,
}

/// Immutable view of the rolling buffer for one render. `progress` is eased
/// 0..1 while `rolling` is true, otherwise 0 (the buffer is at rest).
#[derive(Clone, Debug)]
pub struct LyricFrame<'a> {
    pub slots: &'a [Option<MusicCue>],
    pub progress: f32,
    pub rolling: bool,
}

impl Default for MusicController {
    fn default() -> Self {
        Self::new()
    }
}

impl MusicController {
    pub fn new() -> Self {
        let visible_lines = 3;
        Self {
            active: None,
            cleared_at_us: None,
            visible_lines,
            buffer: vec![None; visible_lines + 1],
            roll: None,
            revision: 0,
        }
    }

    pub fn active(&self) -> Option<&MusicState> {
        self.active.as_ref()
    }

    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    /// Monotonic change counter for content changes (snapshot replaced,
    /// cleared, expired, roll committed or capacity changed). Purely
    /// positional animation progress is not a revision change.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    fn touch(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn visible_lines(&self) -> usize {
        self.visible_lines
    }

    pub fn focus_slot(&self) -> usize {
        focus_slot(self.visible_lines)
    }

    /// Buffer slots (`visible_lines + 1`) at the current instant; during a
    /// roll this is the unchanged pre-roll queue.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn slots(&self) -> &[Option<MusicCue>] {
        &self.buffer
    }

    /// Index of the highlighted entry; `None` only before any cue arrives or
    /// for a snapshot with no displayable cue.
    pub fn focus_index(&self) -> Option<i64> {
        self.buffer.get(self.focus_slot()).and_then(|slot| slot.as_ref()).map(|cue| cue.index)
    }

    /// Change the configured visible count. A resize/stylesheet-style change
    /// rebuilds the queue around the active target without animating.
    pub fn set_visible_lines(&mut self, lines: u32, now: Instant) -> bool {
        let n = visible_count(lines);
        if n == self.visible_lines {
            return false;
        }
        self.visible_lines = n;
        self.roll = None;
        if let Some(active) = self.active.clone() {
            self.buffer = build_buffer(&active, focus_target(&active), n);
            self.touch();
        } else {
            self.buffer = vec![None; n + 1];
        }
        let _ = now;
        true
    }

    /// Drop the active snapshot. Returns true when something changed.
    pub fn clear(&mut self) -> bool {
        let had_state = self.active.take().is_some();
        let had_linger = self.cleared_at_us.take().is_some();
        let had_roll = self.roll.take().is_some();
        let had_rows = self.buffer.iter().any(Option::is_some);
        self.buffer = vec![None; self.visible_lines + 1];
        if had_state || had_linger || had_roll || had_rows {
            self.touch();
            true
        } else {
            false
        }
    }

    /// Feed a `music` event. `Some` is a snapshot, `None` asks to clear.
    /// Returns true only when a *valid* snapshot was accepted. `None` and
    /// already-expired snapshots do not clear at once: they keep the current
    /// snapshot visible for its linger window (`linger_ms`, or immediately
    /// when that is zero).
    pub fn on_event(
        &mut self,
        event: Option<MusicState>,
        now_us: i64,
        now: Instant,
        linger_ms: u32,
    ) -> bool {
        let Some(music) = event.filter(|m| now_us <= m.valid_until_us) else {
            self.begin_linger(now_us, linger_ms);
            return false;
        };
        let target = focus_target(&music);
        let same_previous = self.active.as_ref().is_some_and(|p| same_song(p, &music));
        if !same_previous {
            // First snapshot or a new song mid-roll: never carry the previous
            // song's rows/animation into the new track.
            self.roll = None;
            self.buffer = build_buffer(&music, target, self.visible_lines);
        } else if let Some(roll) = self.roll.as_mut() {
            // A roll is atomic: snapshots arriving before it settles must not
            // delete/insert rows or restart it. Only the pending bottom cue is
            // refreshed when the upstream still points at the same target.
            if target == roll.target {
                let ideal = build_buffer(&music, target, self.visible_lines);
                roll.appended = ideal.last().cloned().flatten();
            }
        } else {
            let previous_target = self.focus_index();
            let adjacent_next = self
                .buffer
                .get(self.focus_slot() + 1)
                .and_then(|slot| slot.as_ref())
                .map(|cue| cue.index)
                == Some(target);
            if previous_target != Some(target) && adjacent_next {
                // The incoming target was already visible/preloaded one slot
                // below: roll the whole column up and keep the source buffer
                // intact until the animation completes.
                let ideal = build_buffer(&music, target, self.visible_lines);
                self.roll = Some(Roll {
                    started: now,
                    target,
                    appended: ideal.last().cloned().flatten(),
                });
            } else {
                // First snapshot, a new song, backward/skip jumps or a missing
                // target rebuild directly with no fake scroll.
                self.buffer = build_buffer(&music, target, self.visible_lines);
            }
        }
        self.active = Some(music);
        self.cleared_at_us = None;
        self.touch();
        true
    }

    fn begin_linger(&mut self, now_us: i64, linger_ms: u32) {
        if self.active.is_none() {
            self.cleared_at_us = None;
            return;
        }
        if linger_ms == 0 {
            self.clear();
            return;
        }
        let inserted = self.cleared_at_us.is_none();
        let origin = *self.cleared_at_us.get_or_insert(now_us);
        let deadline = origin.saturating_add(i64::from(linger_ms).saturating_mul(1_000));
        if now_us > deadline {
            self.clear();
        } else if inserted {
            self.touch();
        }
    }

    /// Expire the snapshot after its QPC validity window plus `linger_ms`, and
    /// commit a completed roll (delete the top entry and append the bottom
    /// one). Returns true only when the snapshot was cleared.
    pub fn tick(&mut self, now_us: i64, now: Instant, linger_ms: u32) -> bool {
        let Some(active) = self.active.as_ref() else {
            self.cleared_at_us = None;
            return false;
        };
        let origin = self.cleared_at_us.unwrap_or(active.valid_until_us);
        let deadline = origin.saturating_add(i64::from(linger_ms).saturating_mul(1_000));
        if now_us > deadline {
            self.clear();
            return true;
        }
        if self.roll.as_ref().is_some_and(|roll| {
            now.saturating_duration_since(roll.started) >= SCROLL_DURATION
        }) {
            self.finish_roll(now);
        }
        false
    }

    fn finish_roll(&mut self, now: Instant) {
        let Some(roll) = self.roll.take() else { return };
        // The resting queue for the target this roll settled on. Upstream
        // snapshots often carry only the current neighbourhood, so the
        // pre-roll buffer can have empty slots that are filled in by the
        // time the animation completes (e.g. the next visible cue was not
        // known yet, or the old buffer only had a shorter lookahead).
        let ideal = self
            .active
            .as_ref()
            .map(|active| build_buffer(active, roll.target, self.visible_lines));
        // The only queue mutation happens here: drop top, append bottom.
        if !self.buffer.is_empty() {
            self.buffer.rotate_left(1);
            let last = self.buffer.len() - 1;
            self.buffer[last] = roll.appended;
            if let Some(ideal) = &ideal {
                // Rows that survived the rotation keep their identity (and
                // any incoming animation); only slots the source buffer did
                // not know about are preloaded from the ideal window.
                for (slot, wanted) in self.buffer.iter_mut().zip(ideal.iter()) {
                    if slot.is_none() {
                        *slot = wanted.clone();
                    }
                }
            }
        }
        // If upstream moved again while this roll was running, either start a
        // queued adjacent roll from the freshly committed queue or rebuild for
        // backward/skipped/lost targets.
        if let Some(active) = self.active.clone() {
            let target = focus_target(&active);
            if target != roll.target {
                let adjacent_next = self
                    .buffer
                    .get(self.focus_slot() + 1)
                    .and_then(|slot| slot.as_ref())
                    .map(|cue| cue.index)
                    == Some(target);
                if adjacent_next {
                    let ideal = build_buffer(&active, target, self.visible_lines);
                    self.roll = Some(Roll {
                        started: now,
                        target,
                        appended: ideal.last().cloned().flatten(),
                    });
                } else {
                    self.buffer = build_buffer(&active, target, self.visible_lines);
                }
            } else if self.buffer.last().is_some_and(Option::is_none) {
                // Late lookahead for the hidden +1 slot: fill it without
                // touching any visible row or restarting an animation.
                let ideal = build_buffer(&active, target, self.visible_lines);
                if let Some(hidden) = ideal.last().cloned().flatten() {
                    if let Some(last) = self.buffer.last_mut() {
                        *last = Some(hidden);
                    }
                }
            }
        }
        self.touch();
    }

    /// Smoothstep progress (0..1) of the active roll at `now`; empty when the
    /// buffer is at rest.
    pub fn roll_progress(&self, now: Instant) -> Option<f32> {
        let roll = self.roll.as_ref()?;
        let elapsed = now.saturating_duration_since(roll.started).as_secs_f32();
        let t = (elapsed / (SCROLL_DURATION_MS as f32 / 1000.0)).clamp(0.0, 1.0);
        if t >= 1.0 {
            return Some(1.0);
        }
        Some(t * t * (3.0 - 2.0 * t))
    }

    /// Animation frame for the renderer: the pre-roll buffer and eased
    /// progress while rolling, or the resting buffer with progress 0.
    pub fn lyric_frame(&self, now: Instant) -> LyricFrame<'_> {
        match self.roll.as_ref() {
            Some(_) => LyricFrame {
                slots: &self.buffer,
                progress: self.roll_progress(now).unwrap_or(0.0).clamp(0.0, 1.0),
                rolling: true,
            },
            None => LyricFrame { slots: &self.buffer, progress: 0.0, rolling: false },
        }
    }

    /// Whether a roll still has visible motion left. The host keeps the music
    /// region dirty while this is true.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_animating(&self, now: Instant) -> bool {
        self.roll.as_ref().is_some_and(|roll| {
            now.saturating_duration_since(roll.started) < SCROLL_DURATION
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::MusicCue;

    fn cue(index: i64, original: &str, translation: &str) -> MusicCue {
        MusicCue {
            index,
            start_seconds: index as f64 * 4.0,
            end_seconds: index as f64 * 4.0 + 4.0,
            original: original.into(),
            translation: translation.into(),
        }
    }

    fn cues(range: std::ops::RangeInclusive<i64>) -> Vec<MusicCue> {
        range.map(|i| cue(i, &format!("line {i}"), &format!("第{i}句"))).collect()
    }

    fn snapshot(audio_id: &str, current_index: i64, cues: Vec<MusicCue>, valid_until_us: i64) -> MusicState {
        MusicState {
            title: "Neon Rain".into(),
            artist: "Veyra FM".into(),
            instrumental: false,
            audio_id: audio_id.into(),
            current_index,
            cues,
            position_seconds: 0.0,
            playout_us: 0,
            valid_until_us,
        }
    }

    fn ids(music: &MusicController) -> Vec<Option<i64>> {
        music.slots().iter().map(|slot| slot.as_ref().map(|c| c.index)).collect()
    }

    #[test]
    fn first_snapshot_and_intro_do_not_scroll() {
        let t0 = Instant::now();
        let mut music = MusicController::new();
        let intro = snapshot("song", -1, vec![cue(5, "upcoming", "下一句"), cue(6, "later", "再下句")], 100_000);
        assert!(music.on_event(Some(intro), 1_000, t0, 0));
        assert!(music.is_active());
        assert_eq!(music.focus_index(), Some(5));
        assert_eq!(ids(&music), vec![None, Some(5), Some(6), None]);
        assert!(!music.is_animating(t0));

        // Entering the first real lyric keeps the same target and queue.
        let first = snapshot("song", 5, vec![cue(5, "first", "第一句"), cue(6, "next", "下一句"), cue(7, "later", "再下一句")], 100_000);
        assert!(music.on_event(Some(first), 1_100, t0 + Duration::from_millis(30), 0));
        assert_eq!(music.focus_index(), Some(5));
        assert_eq!(ids(&music), vec![None, Some(5), Some(6), Some(7)]);
        assert!(!music.is_animating(t0 + Duration::from_millis(40)));
    }

    #[test]
    fn interlude_focuses_the_upcoming_cue_not_the_previous_first_row() {
        let t0 = Instant::now();
        let mut music = MusicController::new();
        let mut cues = vec![
            cue(16, "previous", "上一句"),
            cue(17, "upcoming", "下一句"),
            cue(18, "later", "再下一句"),
            cue(19, "even later", "更后一句"),
        ];
        cues[0].start_seconds = 0.0;
        cues[0].end_seconds = 4.0;
        cues[1].start_seconds = 6.0;
        cues[1].end_seconds = 10.0;
        let mut gap = snapshot("song", -1, cues.clone(), 100_000);
        gap.position_seconds = 4.5;
        assert!(music.on_event(Some(gap), 1_000, t0, 0));
        assert_eq!(music.focus_index(), Some(17), "the upcoming line must stay centred in a gap");
        assert_eq!(ids(&music), vec![Some(16), Some(17), Some(18), Some(19)]);
        assert!(!music.is_animating(t0));

        let mut boundary = snapshot("song", -1, cues.clone(), 100_000);
        boundary.position_seconds = 6.0;
        music.on_event(Some(boundary), 1_100, t0, 0);
        assert_eq!(music.focus_index(), Some(17));

        // Outro: no upcoming cue, keep the last line as the fallback.
        cues.truncate(1);
        let mut outro = snapshot("song", -1, cues, 100_000);
        outro.position_seconds = 4.5;
        let mut outro_music = MusicController::new();
        outro_music.on_event(Some(outro), 1_200, t0, 0);
        assert_eq!(outro_music.focus_index(), Some(16));
    }

    #[test]
    fn entering_the_next_verse_from_a_gap_does_not_scroll() {
        let t0 = Instant::now();
        let mut music = MusicController::new();
        let mut cues = cues(16..=19);
        cues[0].start_seconds = 0.0;
        cues[0].end_seconds = 4.0;
        cues[1].start_seconds = 6.0;
        cues[1].end_seconds = 10.0;
        let mut gap = snapshot("song", -1, cues.clone(), 100_000);
        gap.position_seconds = 4.5;
        music.on_event(Some(gap), 1_000, t0, 0);
        let mut current = snapshot("song", 17, cues, 100_000);
        current.position_seconds = 6.1;
        music.on_event(Some(current), 1_100, t0 + Duration::from_millis(50), 0);
        assert_eq!(music.focus_index(), Some(17));
        assert!(!music.is_animating(t0 + Duration::from_millis(60)));
    }

    #[test]
    fn advancing_index_scrolls_with_520ms_smooth_ease_and_mutates_only_after_completion() {
        let t0 = Instant::now();
        let mut music = MusicController::new();
        let window = snapshot("song", 0, cues(0..=4), 100_000);
        music.on_event(Some(window), 0, t0, 0);
        assert_eq!(ids(&music), vec![None, Some(0), Some(1), Some(2)]);
        assert_eq!(music.roll_progress(t0), None);

        let next = snapshot("song", 1, cues(0..=5), 100_000);
        let start = t0 + Duration::from_millis(10);
        assert!(music.on_event(Some(next), 10, start, 0));
        assert!(music.is_animating(start + Duration::from_millis(1)));
        // The queue must still be untouched during the roll.
        assert_eq!(ids(&music), vec![None, Some(0), Some(1), Some(2)]);
        // Smoothstart: the first 10 ms barely move the column.
        let early = music.roll_progress(start + Duration::from_millis(10)).unwrap();
        assert!(early < 0.01, "smoothstart too fast: {early}");
        let quarter = music.roll_progress(start + Duration::from_millis(130)).unwrap();
        let expected_quarter = 0.25f32 * 0.25 * (3.0 - 2.0 * 0.25);
        assert!((quarter - expected_quarter).abs() < 1e-4, "smoothstep at quarter time: {quarter} vs {expected_quarter}");
        let half = music.roll_progress(start + Duration::from_millis(260)).unwrap();
        assert!((half - 0.5).abs() < 1e-4, "smoothstep at half: {half}");
        // Right before the end nothing has been removed or appended yet.
        assert!(!music.tick(SCROLL_DURATION.as_millis() as i64, start + Duration::from_millis(519), 0));
        assert_eq!(ids(&music), vec![None, Some(0), Some(1), Some(2)]);
        // The completion tick deletes the top slot and appends the new bottom.
        assert!(!music.tick(1_000, start + SCROLL_DURATION, 0));
        assert_eq!(ids(&music), vec![Some(0), Some(1), Some(2), Some(3)]);
        assert_eq!(music.focus_index(), Some(1));
        assert!(!music.is_animating(start + SCROLL_DURATION));
        assert_eq!(music.roll_progress(start + SCROLL_DURATION), None);
    }

    #[test]
    fn all_visible_lines_and_hidden_slot_stay_exactly_one_extra() {
        let t0 = Instant::now();
        for lines in 1..=MAX_LYRIC_LINES {
            let mut music = MusicController::new();
            music.set_visible_lines(lines, t0);
            assert_eq!(music.slots().len(), lines as usize + 1);
            let focus = lines as usize / 2;
            assert_eq!(music.focus_slot(), focus);
            let window = snapshot("song", 5, cues(0..=11), 100_000);
            music.on_event(Some(window), 0, t0, 0);
            let got = ids(&music);
            assert_eq!(got.len(), lines as usize + 1);
            assert_eq!(got[focus], Some(5));
            for (slot, id) in got.iter().enumerate() {
                let offset = slot as i64 - focus as i64;
                assert_eq!(*id, Some(5 + offset), "line count {lines}, slot {slot}");
            }
        }
    }

    #[test]
    fn changing_visible_lines_rebuilds_around_active_target_without_animation() {
        let t0 = Instant::now();
        let mut music = MusicController::new();
        music.on_event(Some(snapshot("song", 3, cues(0..=10), 100_000)), 0, t0, 0);
        assert_eq!(ids(&music), vec![Some(2), Some(3), Some(4), Some(5)]);
        let rev = music.revision();
        assert!(music.set_visible_lines(5, t0));
        assert!(music.revision() > rev);
        assert_eq!(music.focus_slot(), 2);
        assert_eq!(ids(&music), vec![Some(1), Some(2), Some(3), Some(4), Some(5), Some(6)]);
        assert!(!music.is_animating(t0));
        assert!(!music.set_visible_lines(5, t0), "same capacity must be a no-op");
        // Sanitised/out-of-range requests clamp to the supported 1..=7.
        assert!(music.set_visible_lines(99, t0));
        assert_eq!(music.visible_lines(), 7);
    }

    #[test]
    fn resending_same_index_does_not_restart_the_roll() {
        let t0 = Instant::now();
        let mut music = MusicController::new();
        music.on_event(Some(snapshot("song", 0, cues(0..=3), 100_000)), 0, t0, 0);
        let cur = snapshot("song", 1, cues(0..=5), 100_000);
        music.on_event(Some(cur.clone()), 10, t0, 0);
        let t = t0 + Duration::from_millis(200);
        let before = music.roll_progress(t).unwrap();
        assert!(before > 0.25 && before < 0.45, "mid animation: {before}");
        assert!(music.on_event(Some(cur), 20, t, 0));
        let later = music.roll_progress(t + Duration::from_millis(100)).unwrap();
        // Without restart: t = 300/520 -> smoothstep ≈ 0.614; a restart would be ≈ 0.09.
        assert!(later > 0.55, "re-sent current index must keep the animation running: {later}");
        assert!(later >= before);
    }

    #[test]
    fn retarget_during_roll_queues_the_next_slot_or_rebuilds_for_a_skip() {
        let t0 = Instant::now();
        let mut music = MusicController::new();
        music.on_event(Some(snapshot("song", 0, cues(0..=5), 100_000)), 0, t0, 0);
        // Roll 0 -> 1 is active.
        music.on_event(Some(snapshot("song", 1, cues(0..=6), 100_000)), 10, t0, 0);
        let t1 = t0 + Duration::from_millis(200);
        // Before the current roll ends upstream already moves to the next one.
        assert!(music.on_event(Some(snapshot("song", 2, cues(0..=7), 100_000)), 20, t1, 0));
        assert_eq!(ids(&music), vec![None, Some(0), Some(1), Some(2)], "first roll source stays intact");
        assert!(!music.tick(30, t0 + SCROLL_DURATION, 0));
        // Commit 0->1, then immediately start the queued adjacent 1->2 roll.
        assert_eq!(ids(&music), vec![Some(0), Some(1), Some(2), Some(3)]);
        assert_eq!(music.focus_index(), Some(1), "queued roll starts at the committed focus");
        assert!(music.is_animating(t0 + SCROLL_DURATION));
        assert!(!music.tick(40, t0 + SCROLL_DURATION * 2, 0));
        assert_eq!(ids(&music), vec![Some(1), Some(2), Some(3), Some(4)]);
        assert_eq!(music.focus_index(), Some(2));

        // A jump over more than one slot settles immediately on the new target.
        let mut music = MusicController::new();
        music.on_event(Some(snapshot("song", 0, cues(0..=5), 100_000)), 0, t0, 0);
        music.on_event(Some(snapshot("song", 1, cues(0..=6), 100_000)), 10, t0, 0);
        music.on_event(Some(snapshot("song", 3, cues(0..=7), 100_000)), 20, t1, 0);
        music.tick(30, t0 + SCROLL_DURATION, 0);
        assert_eq!(music.focus_index(), Some(3));
        assert!(music.roll.is_none(), "skipped targets rebuild directly, no queued multi-roll");
        assert_eq!(ids(&music), vec![Some(2), Some(3), Some(4), Some(5)]);
    }

    #[test]
    fn late_hidden_lookahead_is_filled_without_restarting_or_duplicating() {
        let t0 = Instant::now();
        let mut music = MusicController::new();
        music.on_event(Some(snapshot("song", 0, cues(0..=2), 100_000)), 0, t0, 0);
        assert_eq!(ids(&music), vec![None, Some(0), Some(1), Some(2)]);
        // Advance with no following hidden cue available yet.
        music.on_event(Some(snapshot("song", 1, cues(0..=2), 100_000)), 10, t0, 0);
        let t = t0 + Duration::from_millis(100);
        music.on_event(Some(snapshot("song", 1, cues(0..=3), 100_000)), 20, t, 0);
        assert!(music.roll.is_some());
        assert_eq!(ids(&music), vec![None, Some(0), Some(1), Some(2)]);
        music.tick(30, t0 + SCROLL_DURATION, 0);
        assert_eq!(ids(&music), vec![Some(0), Some(1), Some(2), Some(3)]);
        assert_eq!(music.focus_index(), Some(1));
    }

    #[test]
    fn roll_completion_preloads_next_visible_cue_missing_from_the_source_window() {
        let t0 = Instant::now();
        let mut music = MusicController::new();
        // Window [current, next] only: no lookahead for the hidden slot yet.
        music.on_event(Some(snapshot("song", 0, cues(0..=1), 100_000)), 0, t0, 0);
        assert_eq!(ids(&music), vec![None, Some(0), Some(1), None]);
        // Advancing one cue brings the three-cue neighbourhood [prev, current, next].
        music.on_event(Some(snapshot("song", 1, cues(0..=2), 100_000)), 10, t0, 0);
        assert!(music.is_animating(t0 + Duration::from_millis(1)));
        assert!(!music.tick(20, t0 + SCROLL_DURATION, 0));
        // cue2 is the visible "next" row now; it must not be lost just because
        // the ideal buffer's hidden +1 slot is empty.
        assert_eq!(ids(&music), vec![Some(0), Some(1), Some(2), None]);
        assert_eq!(music.focus_index(), Some(1));
        assert!(!music.is_animating(t0 + SCROLL_DURATION));

        // A second consecutive advance with another shifted window must keep
        // the same invariant: focus row = current, slot 2 = next.
        let t1 = t0 + Duration::from_millis(700);
        music.on_event(Some(snapshot("song", 2, cues(1..=3), 100_000)), 30, t1, 0);
        assert!(music.tick(40, t1 + SCROLL_DURATION, 0) == false);
        assert_eq!(ids(&music), vec![Some(1), Some(2), Some(3), None]);
        assert_eq!(music.focus_index(), Some(2));
    }

    #[test]
    fn queued_roll_fills_new_rows_from_the_latest_window_before_advancing_again() {
        let t0 = Instant::now();
        let mut music = MusicController::new();
        music.on_event(Some(snapshot("song", 0, cues(0..=1), 100_000)), 0, t0, 0);
        // 0 -> 1 roll starts with only [prev, current, next] for target 0.
        music.on_event(Some(snapshot("song", 1, cues(0..=2), 100_000)), 10, t0, 0);
        // Upstream moves to 2 mid-roll; its window is cues 1..=3.
        let t_mid = t0 + Duration::from_millis(120);
        music.on_event(Some(snapshot("song", 2, cues(1..=3), 100_000)), 20, t_mid, 0);
        assert!(!music.tick(30, t0 + SCROLL_DURATION, 0));
        // Committing 0 -> 1 must preload cue2 into the visible next slot so
        // the queued 1 -> 2 roll can actually run from the committed queue.
        assert_eq!(ids(&music), vec![Some(0), Some(1), Some(2), Some(3)]);
        assert_eq!(music.focus_index(), Some(1));
        assert!(music.is_animating(t0 + SCROLL_DURATION));
        assert!(!music.tick(40, t0 + SCROLL_DURATION * 2, 0));
        assert_eq!(ids(&music), vec![Some(1), Some(2), Some(3), None]);
        assert_eq!(music.focus_index(), Some(2));
    }

    #[test]
    fn new_song_or_cleared_state_resets_without_animation() {
        let t0 = Instant::now();
        let mut music = MusicController::new();
        music.on_event(Some(snapshot("song-a", 3, cues(3..=5), 100_000)), 0, t0, 0);
        assert!(music.on_event(Some(snapshot("song-b", 10, vec![cue(10, "b", "")], 100_000)), 10, t0, 0));
        assert_eq!(music.focus_index(), Some(10));
        assert!(music.roll.is_none());
        assert!(!music.is_animating(t0));

        assert!(music.clear());
        assert!(!music.is_active());
        assert!(ids(&music).iter().all(Option::is_none));
        assert!(music.on_event(Some(snapshot("song-c", 7, vec![cue(7, "c", "")], 100_000)), 20, t0, 0));
        assert_eq!(music.focus_index(), Some(7));
        assert!(!music.is_animating(t0));
    }

    #[test]
    fn new_song_arriving_mid_roll_discards_the_old_queue_and_animation() {
        let t0 = Instant::now();
        let mut music = MusicController::new();
        music.on_event(Some(snapshot("song-a", 0, cues(0..=5), 100_000)), 0, t0, 0);
        music.on_event(Some(snapshot("song-a", 1, cues(0..=5), 100_000)), 10, t0, 0);
        assert!(music.is_animating(t0 + Duration::from_millis(50)));
        let mid = t0 + Duration::from_millis(100);
        // Even with the same numeric target, a different audio id is a new
        // song and must replace the queue immediately.
        music.on_event(Some(snapshot("song-b", 11, vec![cue(10, "x", "x10"), cue(11, "y", "x11")], 100_000)), 20, mid, 0);
        assert!(!music.is_animating(mid));
        assert_eq!(ids(&music), vec![Some(10), Some(11), None, None]);
        assert_eq!(music.focus_index(), Some(11));
    }

    #[test]
    fn natural_expiry_clears_after_linger_and_zero_linger_keeps_old_boundary() {
        let t0 = Instant::now();
        let mut music = MusicController::new();
        let valid_until = 5_000;
        assert!(music.on_event(
            Some(snapshot("song", 0, vec![cue(0, "a", "")], valid_until)),
            valid_until,
            t0,
            1_000
        ));
        assert!(music.is_active(), "valid_until is inclusive");
        assert!(!music.tick(valid_until, t0, 1_000));
        assert!(!music.tick(valid_until + 1, t0, 1_000));
        assert!(music.is_active(), "snapshot lingers after valid_until");
        assert!(!music.tick(valid_until + 1_000_000, t0, 1_000), "deadline inclusive");
        assert!(music.is_active());
        assert!(music.tick(valid_until + 1_000_001, t0, 1_000));
        assert!(!music.is_active());
        assert!(!music.tick(valid_until + 1_000_002, t0, 1_000));

        let mut music = MusicController::new();
        assert!(music.on_event(Some(snapshot("song", 0, vec![cue(0, "a", "")], 90_000)), 1, t0, 0));
        assert!(music.is_active());
        assert!(!music.tick(90_000, t0, 0));
        assert!(music.tick(90_001, t0, 0));
        assert!(!music.is_active());
    }

    #[test]
    fn none_keeps_snapshot_for_linger_and_zero_linger_clears_immediately() {
        let t0 = Instant::now();
        let mut music = MusicController::new();
        assert!(music.on_event(Some(snapshot("song", 0, vec![cue(0, "a", "")], 90_000)), 1, t0, 1_000));
        assert!(!music.on_event(None, 2, t0, 1_000), "None is not an accepted snapshot");
        assert!(music.is_active(), "None keeps the snapshot during linger");
        assert!(!music.tick(2 + 1_000_000, t0, 1_000), "clear time + linger deadline inclusive");
        assert!(music.is_active());
        assert!(music.tick(2 + 1_000_001, t0, 1_000));
        assert!(!music.is_active());
        assert!(!music.on_event(None, 10, t0, 1_000), "None with nothing active is a no-op");
        assert!(!music.is_active());

        let mut music = MusicController::new();
        assert!(music.on_event(Some(snapshot("song", 0, vec![cue(0, "a", "")], 90_000)), 1, t0, 0));
        assert!(!music.on_event(None, 2, t0, 0), "None is not an accepted snapshot");
        assert!(!music.is_active());
    }

    #[test]
    fn new_snapshot_replaces_immediately_during_linger_and_expired_snapshot_lingers() {
        let t0 = Instant::now();
        let mut music = MusicController::new();
        assert!(music.on_event(Some(snapshot("song", 0, vec![cue(0, "a", "")], 5_000)), 0, t0, 1_000));
        assert!(!music.tick(5_500, t0, 1_000));
        assert!(music.is_active());
        // A valid new snapshot replaces the lingering one right away.
        let newer = snapshot("song-2", 3, vec![cue(3, "b", "")], 100_000);
        assert!(music.on_event(Some(newer), 6_000, t0, 1_000));
        assert_eq!(music.active().unwrap().audio_id, "song-2");
        assert_eq!(music.active().unwrap().valid_until_us, 100_000);
        assert!(!music.tick(100_001, t0, 1_000), "old valid_until no longer applies");
        assert!(music.is_active());
        assert!(!music.tick(1_100_000, t0, 1_000), "new natural origin 100_000 + linger inclusive");
        assert!(music.tick(1_100_001, t0, 1_000), "new natural origin 100_000 + linger");
        assert!(!music.is_active());

        // An already-expired snapshot is treated like a clear: it starts the
        // linger window instead of dropping the currently visible snapshot.
        let mut music = MusicController::new();
        assert!(music.on_event(Some(snapshot("song", 0, vec![cue(0, "a", "")], 90_000_000)), 0, t0, 1_000));
        assert!(!music.on_event(Some(snapshot("old", 1, vec![cue(1, "b", "")], 500)), 1_000, t0, 1_000));
        assert_eq!(music.active().unwrap().audio_id, "song");
        assert!(!music.tick(1_001_000, t0, 1_000));
        assert!(music.is_active());
        assert!(music.tick(1_001_001, t0, 1_000));
        assert!(!music.is_active());
    }

    #[test]
    fn repeated_none_does_not_extend_linger() {
        let t0 = Instant::now();
        let mut music = MusicController::new();
        assert!(music.on_event(Some(snapshot("song", 0, vec![cue(0, "a", "")], 100_000_000)), 0, t0, 1_000));
        assert!(!music.on_event(None, 5_000_000, t0, 1_000));
        assert!(!music.on_event(None, 5_500_000, t0, 1_000));
        assert!(!music.tick(6_000_000, t0, 1_000), "first clear origin + linger is inclusive");
        assert!(music.is_active());
        assert!(music.tick(6_000_001, t0, 1_000), "repeated None must not restart the window");
        assert!(!music.is_active());
    }

    #[test]
    fn expired_snapshot_is_not_accepted_and_revision_tracks_changes() {
        let t0 = Instant::now();
        let mut music = MusicController::new();
        let before = music.revision();
        assert!(!music.on_event(Some(snapshot("song", 0, vec![cue(0, "a", "")], 100)), 101, t0, 0));
        assert!(!music.is_active());
        assert_eq!(music.revision(), before, "an already-expired snapshot changes nothing");
        assert!(music.on_event(Some(snapshot("song", 0, vec![cue(0, "a", "")], 100_000)), 100, t0, 0));
        assert_ne!(music.revision(), before);
        let rev = music.revision();
        assert!(music.on_event(Some(snapshot("song", 1, vec![cue(0, "a", ""), cue(1, "b", "")], 100_000)), 110, t0, 0));
        assert_ne!(music.revision(), rev);
    }
}
