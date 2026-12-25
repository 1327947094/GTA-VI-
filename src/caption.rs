//! Caption scheduling: local delay, early expiry, per-region linger and
//! display-mode filtering.
//!
//! Kept free of Windows APIs and clocks so the state machine can be unit
//! tested with synthetic QPC timestamps. The caller feeds worker caption
//! events and wall-clock microseconds into this type.
//!
//! `CaptionState` owns the three non-music regions (`Talk`, `Npc`, `Police`);
//! each one has an independent active cue, delayed-event queue and linger
//! origin. Music captions are handled by `MusicController` and are ignored
//! here even if a worker still emits one.

use crate::config::{Config, RegionKey};
use crate::overlay::{CaptionContent, compose_caption};
use crate::protocol::CaptionEvent;
use std::collections::VecDeque;

/// Bound on pending delayed events per region. The oldest pending entry is
/// dropped when a ninth arrives, so a long positive delay can never grow one
/// region's queue without limit.
pub const MAX_QUEUED_CAPTIONS: usize = 8;

const REGION_COUNT: usize = 4;

#[derive(Clone, Debug)]
pub struct ActiveCaption {
    pub event: CaptionEvent,
    pub content: CaptionContent,
}

#[derive(Clone, Debug)]
struct Pending {
    event: CaptionEvent,
    due_us: i64,
}

#[derive(Clone, Debug, Default)]
struct RegionState {
    active: Option<ActiveCaption>,
    queue: VecDeque<Pending>,
    /// When a clear event (`None`) started this region's linger window. `None`
    /// means no explicit clear was consumed, so the origin is the active
    /// cue's own `valid_until_us`.
    cleared_at_us: Option<i64>,
}

#[derive(Debug)]
pub struct CaptionState {
    regions: [RegionState; REGION_COUNT],
    revision: u64,
}

impl Default for CaptionState {
    fn default() -> Self {
        Self::new()
    }
}

impl CaptionState {
    pub fn new() -> Self {
        Self {
            regions: std::array::from_fn(|_| RegionState::default()),
            revision: 0,
        }
    }

    /// Active cue for a specific non-music region (may be in its fade-in
    /// animation or its linger window).
    pub fn active_for(&self, key: RegionKey) -> Option<&ActiveCaption> {
        if key == RegionKey::Music {
            return None;
        }
        self.regions[key.index()].active.as_ref()
    }

    /// First active cue in canonical region order (`Talk`, `Npc`, `Police`).
    /// Main's render loop reads every region through `active_for`; this
    /// convenience accessor remains for tests and status fallbacks.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn active(&self) -> Option<&ActiveCaption> {
        RegionKey::ALL
            .into_iter()
            .filter(|key| *key != RegionKey::Music)
            .find_map(|key| self.regions[key.index()].active.as_ref())
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_active(&self) -> bool {
        self.active().is_some()
    }

    /// Monotonic change counter; bumping it tells the renderer to repaint even
    /// when the new cue happens to have identical text.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn revision(&self) -> u64 {
        self.revision
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn queued(&self) -> usize {
        self.regions.iter().map(|region| region.queue.len()).sum()
    }

    fn touch(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    /// Drop everything, used on worker exit and shutdown.
    pub fn clear(&mut self) {
        for region in &mut self.regions {
            region.queue.clear();
            region.active = None;
            region.cleared_at_us = None;
        }
        self.touch();
    }

    /// Feed one worker caption event. `None` is a clear event.
    ///
    /// `Some` is split into regions; disabled regions and `Music` are skipped.
    /// With a positive `delay_ms` each routed cue enters its region's queue
    /// until the delay elapses. `None` cancels that region's pending delayed
    /// cues and starts its linger window immediately (or clears at once when
    /// `linger_ms == 0`).
    pub fn on_event(&mut self, event: Option<CaptionEvent>, now_us: i64, cfg: &Config) {
        match event {
            Some(event) => {
                for (key, routed) in event.split_by_region() {
                    if key == RegionKey::Music || !cfg.is_region_enabled(key) {
                        continue;
                    }
                    if cfg.delay_ms > 0 {
                        let due_us = now_us
                            .saturating_add(i64::from(cfg.delay_ms).saturating_mul(1_000));
                        let region = &mut self.regions[key.index()];
                        if region.queue.len() >= MAX_QUEUED_CAPTIONS {
                            // Drop the oldest pending event (possibly stale).
                            region.queue.pop_front();
                        }
                        region.queue.push_back(Pending { event: routed, due_us });
                    } else {
                        self.apply_some(key, routed, now_us, cfg);
                    }
                }
            }
            None => {
                for key in RegionKey::ALL {
                    if key != RegionKey::Music {
                        self.begin_linger(key, now_us, cfg);
                    }
                }
            }
        }
    }

    /// Advance timers: release queued cues that are due, then retire active
    /// cues whose validity window plus linger has passed.
    pub fn tick(&mut self, now_us: i64, cfg: &Config) {
        for key in RegionKey::ALL {
            if key == RegionKey::Music {
                continue;
            }
            loop {
                let next = {
                    let region = &mut self.regions[key.index()];
                    match region.queue.front() {
                        Some(front) if front.due_us <= now_us => region.queue.pop_front(),
                        _ => None,
                    }
                };
                let Some(pending) = next else {
                    break;
                };
                self.apply_some(key, pending.event, now_us, cfg);
            }
            self.expire_region(key, now_us, cfg);
        }
    }

    /// Apply a config change. Pending delayed events are discarded on every
    /// config revision. When `delay_ms` changed the current cues and linger
    /// origins are cleared as before, because their timelines belong to the
    /// old delay. Otherwise each active cue is re-evaluated under the new mode
    /// and linger duration: only `linger_ms` changing moves the deadline
    /// (`valid_until_us + linger_ms` or clear time + `linger_ms`) instead of
    /// dropping the cue; disabled regions are cleared immediately.
    pub fn on_config_change(&mut self, previous: &Config, next: &Config, now_us: i64) {
        for region in &mut self.regions {
            region.queue.clear();
        }
        let delay_changed = previous.delay_ms != next.delay_ms;
        for key in RegionKey::ALL {
            if key == RegionKey::Music {
                continue;
            }
            let linger_ms = next.regions.get(key).linger_ms;
            let enabled = next.is_region_enabled(key);
            let region = &mut self.regions[key.index()];
            if delay_changed || !enabled {
                region.active = None;
                region.cleared_at_us = None;
                continue;
            }
            let Some(active) = region.active.as_mut() else {
                region.cleared_at_us = None;
                continue;
            };
            let origin = region.cleared_at_us.unwrap_or(active.event.valid_until_us);
            if linger_expired(origin, now_us, next.delay_ms, linger_ms) {
                region.active = None;
                region.cleared_at_us = None;
                continue;
            }
            match compose_caption(&active.event, next.mode) {
                Some(content) => active.content = content,
                None => {
                    region.active = None;
                    region.cleared_at_us = None;
                }
            }
        }
        self.touch();
    }

    fn apply_some(&mut self, key: RegionKey, event: CaptionEvent, now_us: i64, cfg: &Config) {
        {
            let region = &mut self.regions[key.index()];
            region.cleared_at_us = None;
            // A newly released/arrived cue must still be inside its original
            // validity window; linger only extends an already active cue.
            if caption_expired(event.valid_until_us, now_us, cfg.delay_ms) {
                region.active = None;
            } else {
                match compose_caption(&event, cfg.mode) {
                    Some(content) => region.active = Some(ActiveCaption { event, content }),
                    None => region.active = None,
                }
            }
        }
        self.touch();
    }

    fn begin_linger(&mut self, key: RegionKey, now_us: i64, cfg: &Config) {
        let linger_us = i64::from(cfg.regions.get(key).linger_ms).saturating_mul(1_000);
        let mut changed = false;
        {
            let region = &mut self.regions[key.index()];
            if !region.queue.is_empty() {
                region.queue.clear();
                changed = true;
            }
            if region.active.is_none() {
                region.cleared_at_us = None;
                return;
            }
            if linger_us == 0 {
                region.active = None;
                region.cleared_at_us = None;
                changed = true;
            } else {
                // Repeated clear events do not extend an already running
                // linger window; the first clear fixes its origin.
                let origin = *region.cleared_at_us.get_or_insert(now_us);
                if effective_now_us(now_us, cfg.delay_ms)
                    > origin.saturating_add(linger_us)
                {
                    region.active = None;
                    region.cleared_at_us = None;
                    changed = true;
                } else if origin == now_us {
                    changed = true;
                }
            }
        }
        if changed {
            self.touch();
        }
    }

    fn expire_region(&mut self, key: RegionKey, now_us: i64, cfg: &Config) {
        let linger_ms = cfg.regions.get(key).linger_ms;
        let region = &mut self.regions[key.index()];
        let Some(active) = region.active.as_ref() else {
            region.cleared_at_us = None;
            return;
        };
        let origin = region.cleared_at_us.unwrap_or(active.event.valid_until_us);
        if linger_expired(origin, now_us, cfg.delay_ms, linger_ms) {
            region.active = None;
            region.cleared_at_us = None;
            self.touch();
        }
    }
}

/// After the original validity window ends, an active cue stays visible until
/// `origin + linger_ms` (strictly: the deadline itself is still visible).
/// `origin` is the cue's `valid_until_us` for natural expiry or the clear
/// event's timestamp for an explicit clear.
fn linger_expired(origin_us: i64, now_us: i64, delay_ms: i32, linger_ms: u32) -> bool {
    let deadline = origin_us.saturating_add(i64::from(linger_ms).saturating_mul(1_000));
    effective_now_us(now_us, delay_ms) > deadline
}

/// The clock the caption timeline is judged against. A negative `delay_ms`
/// asks for the cue to be retired early, so its expiry is checked against a
/// clock that runs ahead by that amount.
pub fn effective_now_us(now_us: i64, delay_ms: i32) -> i64 {
    if delay_ms < 0 {
        now_us.saturating_add(i64::from(-i64::from(delay_ms)).saturating_mul(1_000))
    } else {
        now_us
    }
}

/// A cue stays valid while `effective_now <= valid_until_us`: it expires only
/// strictly after its validity window. Linger is applied separately on top.
pub fn caption_expired(valid_until_us: i64, now_us: i64, delay_ms: i32) -> bool {
    effective_now_us(now_us, delay_ms) > valid_until_us
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{CaptionMode, Config};
    use crate::overlay::compose_caption;
    use crate::protocol::{CaptionChannel, CaptionEvent};

    fn cfg() -> Config {
        let mut cfg = Config::default();
        cfg.opacity = 0.94;
        cfg.mode = CaptionMode::Bilingual;
        cfg.delay_ms = 0;
        cfg.visible = true;
        cfg
    }

    fn cue(source_kind: &str, translation: &str, valid_until_us: i64) -> CaptionEvent {
        let translated = !translation.trim().is_empty();
        CaptionEvent {
            source: format!("source from {source_kind}"),
            translation: translation.to_string(),
            has_translation: translated,
            valid_until_us,
            source_kind: source_kind.to_string(),
            channels: Vec::new(),
        }
    }

    fn with_linger(mut cfg: Config, key: RegionKey, linger_ms: u32) -> Config {
        cfg.regions.get_mut(key).linger_ms = linger_ms;
        cfg
    }

    #[test]
    fn immediate_event_becomes_active_then_lingers_until_validity_plus_linger() {
        // valid_until is inclusive; after it the cue lingers `linger_ms` more.
        let mut state = CaptionState::new();
        let config = cfg();
        assert_eq!(config.regions.talk.linger_ms, 1_000);
        state.on_event(Some(cue("radio", "中文译文", 5_000)), 1_000, &config);
        let active = state.active_for(RegionKey::Talk).expect("active after immediate cue");
        assert_eq!(active.event.source_kind, "radio");
        assert_eq!(active.content.main, "中文译文");
        assert_eq!(active.content.secondary.as_deref(), Some("source from radio"));

        state.tick(5_000, &config);
        assert!(state.is_active());
        state.tick(5_001, &config);
        assert!(state.is_active(), "cue lingers after its upstream validity ends");
        // deadline = valid_until 5_000 + 1_000_000 us (inclusive).
        state.tick(1_005_000, &config);
        assert!(state.is_active(), "linger deadline itself is still visible");
        state.tick(1_005_001, &config);
        assert!(!state.is_active(), "strictly after valid_until + linger it clears");
    }

    #[test]
    fn clear_event_lingers_then_clears_and_zero_linger_is_immediate() {
        let mut state = CaptionState::new();
        let config = cfg();
        state.on_event(Some(cue("radio", "译文", 50_000)), 100, &config);
        assert!(state.is_active());
        state.on_event(None, 200, &config);
        assert!(state.is_active(), "clear holds the current cue for its linger window");
        state.tick(200 + 1_000_000, &config);
        assert!(state.is_active(), "clear + linger deadline is inclusive");
        state.tick(200 + 1_000_001, &config);
        assert!(!state.is_active());

        // linger_ms = 0 keeps the old immediate-clear behaviour.
        let mut state = CaptionState::new();
        let config = with_linger(cfg(), RegionKey::Talk, 0);
        state.on_event(Some(cue("radio", "译文", 50_000)), 100, &config);
        state.on_event(None, 200, &config);
        assert!(!state.is_active(), "zero linger clears immediately");
    }

    #[test]
    fn positive_delay_queues_until_due_time() {
        let mut state = CaptionState::new();
        let mut config = cfg();
        config.delay_ms = 500;
        let before = state.revision();
        state.on_event(Some(cue("radio", "译文", 1_000_000)), 1_000, &config);
        assert!(!state.is_active(), "must not show before delay elapses");
        assert_eq!(state.queued(), 1);
        assert_eq!(state.revision(), before, "queueing alone does not change the active cue");

        state.tick(1_000 + 499_999, &config);
        assert!(!state.is_active());
        assert_eq!(state.queued(), 1);

        state.tick(1_000 + 500_000, &config);
        assert!(state.is_active());
        assert_eq!(state.queued(), 0);
    }

    #[test]
    fn clear_event_starts_linger_directly_under_positive_delay_and_drops_pending_cues() {
        let mut state = CaptionState::new();
        let mut config = cfg();
        state.on_event(Some(cue("radio", "译文", 100_000_000)), 0, &config);
        assert!(state.is_active());
        config.delay_ms = 2_000;
        state.on_event(Some(cue("radio", "新译文", 100_000_000)), 1_000, &config);
        assert_eq!(state.queued(), 1);
        // None is not delayed by the appearance delay: it cancels the pending
        // cue and starts the linger window at its arrival time.
        config.delay_ms = 0;
        state.on_event(None, 2_000, &config);
        assert_eq!(state.queued(), 0, "clear drops pending delayed cues");
        assert!(state.is_active(), "current cue stays for linger");
        state.tick(2_000 + 999_999, &config);
        assert!(state.is_active());
        state.tick(2_000 + 1_000_001, &config);
        assert!(!state.is_active(), "never replaced by a cue queued before the clear");
    }

    #[test]
    fn negative_delay_retires_cue_early_with_and_without_linger() {
        // With default linger 1000 ms the deadline is valid_until + 1_000_000.
        let mut state = CaptionState::new();
        let mut config = cfg();
        config.delay_ms = -1_000;
        let valid_until = 10_000_000;
        state.on_event(Some(cue("radio", "译文", valid_until)), 9_000_000, &config);
        assert!(state.is_active(), "effective_now == valid_until is still valid");
        state.tick(9_000_000, &config);
        assert!(state.is_active());
        state.tick(9_000_001, &config);
        assert!(state.is_active(), "negative delay only moves the clock; linger still applies");
        // effective_now = now + 1_000_000 > valid_until + linger = 11_000_000.
        state.tick(10_000_000, &config);
        assert!(state.is_active(), "deadline inclusive");
        state.tick(10_000_001, &config);
        assert!(!state.is_active(), "effective_now > valid_until + linger expires early");

        // Zero lingering restores the strict original early-expiry boundary.
        let mut state = CaptionState::new();
        let config = with_linger(cfg(), RegionKey::Talk, 0);
        let mut config = { let mut c = config; c.delay_ms = -1_000; c };
        state.on_event(Some(cue("radio", "译文", valid_until)), 9_000_000, &config);
        state.tick(9_000_000, &config);
        assert!(state.is_active());
        state.tick(9_000_001, &config);
        assert!(!state.is_active());
        config.delay_ms = 0;
    }

    #[test]
    fn negative_delay_does_not_show_an_already_retired_event() {
        let mut state = CaptionState::new();
        let mut config = cfg();
        config.delay_ms = -500;
        state.on_event(Some(cue("npc", "译文", 2_000_000)), 1_500_001, &config);
        assert!(!state.is_active(), "linger does not resurrect a cue that arrives stale");
    }

    #[test]
    fn negative_delay_with_negative_clear_linger_can_clear_on_arrival() {
        let mut state = CaptionState::new();
        let mut config = cfg();
        config.delay_ms = -500;
        config.regions.npc.linger_ms = 100;
        state.on_event(Some(cue("npc", "译文", 100_000_000)), 0, &config);
        state.on_event(None, 1_000, &config);
        // effective_now = now + 500_000 > now + 100_000 (linger).
        assert!(!state.is_active());
    }

    #[test]
    fn queued_event_that_expires_before_due_is_not_shown() {
        let mut state = CaptionState::new();
        let mut config = cfg();
        config.delay_ms = 500;
        state.on_event(Some(cue("radio", "译文", 400_000)), 0, &config);
        state.tick(500_000, &config);
        assert!(!state.is_active(), "stale delayed cue must be dropped at dequeue, not lingered");
        assert_eq!(state.queued(), 0);
    }

    #[test]
    fn queue_is_bounded_and_drops_oldest() {
        let mut state = CaptionState::new();
        let mut config = cfg();
        config.delay_ms = 1_000;
        for i in 0..MAX_QUEUED_CAPTIONS {
            let mut event = cue("radio", "译文", 100_000_000);
            event.source = format!("cue {i}");
            state.on_event(Some(event), i as i64, &config);
        }
        assert_eq!(state.queued(), MAX_QUEUED_CAPTIONS);

        let mut ninth = cue("radio", "译文", 100_000_000);
        ninth.source = "cue 8".into();
        state.on_event(Some(ninth), 8, &config);
        assert_eq!(state.queued(), MAX_QUEUED_CAPTIONS, "queue never exceeds capacity");

        // Due times are 1_000_000 ..= 1_000_007 for cues 0..=7. At
        // 1_000_000 nothing is due yet, so the dropped oldest event (cue 0)
        // never appears; each following tick releases exactly one more cue.
        state.tick(1_000_000, &config);
        assert!(!state.is_active(), "the dropped oldest event must never show");
        assert_eq!(state.queued(), MAX_QUEUED_CAPTIONS);
        for expected in 1..=8 {
            state.tick(1_000_000 + expected as i64, &config);
            let active = state.active().expect("next cue active");
            assert_eq!(active.event.source, format!("cue {expected}"));
        }
        assert_eq!(state.queued(), 0);
    }

    #[test]
    fn config_change_clears_queue_always_and_cue_only_when_delay_changes() {
        let mut state = CaptionState::new();
        let mut config = cfg();
        state.on_event(Some(cue("radio", "译文", 100_000_000)), 0, &config);
        assert!(state.is_active());
        config.delay_ms = 500;
        state.on_event(Some(cue("radio", "译文", 100_000_000)), 5, &config);
        state.on_event(Some(cue("radio", "译文", 100_000_000)), 6, &config);
        assert_eq!(state.queued(), 2);
        let next = {
            let mut c = config.clone();
            c.regions.talk.font_size = 44.0;
            c
        };
        state.on_config_change(&config, &next, 20);
        assert_eq!(state.queued(), 0, "every config change discards delayed events");
        assert!(state.is_active(), "active cue unaffected when delay is unchanged");

        let mut changed_delay = next.clone();
        changed_delay.delay_ms = 250;
        state.on_config_change(&next, &changed_delay, 30);
        assert!(!state.is_active(), "delay change clears current cue");
        assert_eq!(state.queued(), 0);
    }

    #[test]
    fn mode_change_recomposes_and_clears_untranslated_in_zh_only() {
        let mut state = CaptionState::new();
        let config = cfg();
        let npc = cue("npc", "", 50_000);
        state.on_event(Some(npc), 1_000, &config);
        assert!(state.is_active(), "bilingual shows source-only cues");
        assert_eq!(state.active().unwrap().content.main, "source from npc");

        let mut zh_only = config.clone();
        zh_only.mode = CaptionMode::ZhOnly;
        state.on_config_change(&config, &zh_only, 1_100);
        assert!(!state.is_active(), "zh_only drops an untranslated cue");
        assert!(compose_caption(&cue("npc", "", 50_000), CaptionMode::ZhOnly).is_none());

        // A translated cue survives the same mode switch, with recomposed content.
        state.on_event(Some(cue("radio", "中文译文", 50_000)), 1_200, &zh_only);
        assert!(state.is_active());
        let mut back = zh_only.clone();
        back.mode = CaptionMode::Bilingual;
        state.on_config_change(&zh_only, &back, 1_300);
        let active = state.active().expect("translated cue survives bilingual switch");
        assert_eq!(active.content.main, "中文译文");
        assert_eq!(active.content.secondary.as_deref(), Some("source from radio"));
    }

    #[test]
    fn clear_resets_queue_and_cue() {
        let mut state = CaptionState::new();
        let mut config = cfg();
        state.on_event(Some(cue("radio", "译文", 100_000)), 0, &config);
        config.delay_ms = 500;
        state.on_event(Some(cue("radio", "译文", 100_000)), 10, &config);
        state.clear();
        assert!(!state.is_active());
        assert_eq!(state.queued(), 0);
        let rev = state.revision();
        assert_eq!(rev, state.revision());
    }

    #[test]
    fn regions_are_independent_and_mixed_captions_split_by_region() {
        let mut state = CaptionState::new();
        let mut config = cfg();
        config.regions.police.linger_ms = 200;
        let event = CaptionEvent {
            source: "Police one.\nRadio host.".into(),
            translation: "警务一。\n电台主持。".into(),
            has_translation: true,
            valid_until_us: 10_000_000,
            source_kind: "mixed".into(),
            channels: vec![
                CaptionChannel {
                    source: "Police one.".into(),
                    translation: "警务一。".into(),
                    has_translation: true,
                    source_kind: "police".into(),
                },
                CaptionChannel {
                    source: "Radio host.".into(),
                    translation: "电台主持。".into(),
                    has_translation: true,
                    source_kind: "radio".into(),
                },
            ],
        };
        state.on_event(Some(event), 0, &config);
        let talk = state.active_for(RegionKey::Talk).expect("radio channel goes to Talk");
        assert_eq!(talk.event.source, "Radio host.");
        assert_eq!(talk.content.main, "电台主持。");
        let police = state.active_for(RegionKey::Police).expect("police channel goes to Police");
        assert_eq!(police.event.source, "Police one.");
        assert_eq!(police.content.main, "警务一。");
        assert!(state.active_for(RegionKey::Music).is_none());
        assert!(state.active_for(RegionKey::Npc).is_none());
        assert_eq!(state.active().unwrap().event.source, "Radio host.");

        // Talk lingers until 11_000_000, Police with its shorter linger only
        // until 10_200_000. They expire independently.
        state.tick(10_200_000, &config);
        assert!(state.active_for(RegionKey::Police).is_some(), "police deadline inclusive");
        assert!(state.active_for(RegionKey::Talk).is_some());
        state.tick(10_200_001, &config);
        assert!(state.active_for(RegionKey::Police).is_none(), "police region cleared on its own");
        assert!(state.active_for(RegionKey::Talk).is_some(), "talk region is unaffected");
        state.tick(11_000_000, &config);
        assert!(state.active_for(RegionKey::Talk).is_some());
        state.tick(11_000_001, &config);
        assert!(state.active_for(RegionKey::Talk).is_none());
    }

    #[test]
    fn clear_uses_each_regions_own_linger() {
        let mut state = CaptionState::new();
        let mut config = cfg();
        config.regions.talk.linger_ms = 1_000;
        config.regions.npc.linger_ms = 300;
        state.on_event(Some(cue("radio", "译文", 100_000_000)), 0, &config);
        state.on_event(Some(cue("npc", "译文", 100_000_000)), 0, &config);
        state.on_event(None, 5_000_000, &config);
        assert!(state.active_for(RegionKey::Talk).is_some());
        assert!(state.active_for(RegionKey::Npc).is_some());
        state.tick(5_300_000, &config);
        assert!(state.active_for(RegionKey::Npc).is_some());
        state.tick(5_300_001, &config);
        assert!(state.active_for(RegionKey::Npc).is_none());
        assert!(state.active_for(RegionKey::Talk).is_some());
        state.tick(5_999_999, &config);
        assert!(state.active_for(RegionKey::Talk).is_some());
        state.tick(6_000_001, &config);
        assert!(state.active_for(RegionKey::Talk).is_none());
    }

    #[test]
    fn new_cue_replaces_immediately_without_waiting_for_linger() {
        let mut state = CaptionState::new();
        let config = cfg();
        state.on_event(Some(cue("radio", "旧译文", 10_000_000)), 0, &config);
        state.on_event(None, 10_500_000, &config);
        assert!(state.is_active());
        state.on_event(Some(cue("radio", "新译文", 30_000_000)), 10_600_000, &config);
        let active = state.active_for(RegionKey::Talk).unwrap();
        assert_eq!(active.content.main, "新译文");
        assert_eq!(active.event.valid_until_us, 30_000_000);
        // New cue gets its own natural deadline: 30_000_000 + 1_000_000.
        state.tick(31_000_000, &config);
        assert!(state.is_active());
        state.tick(31_000_001, &config);
        assert!(!state.is_active());
    }

    #[test]
    fn positive_delay_still_queues_replacement_during_linger() {
        let mut state = CaptionState::new();
        let mut config = cfg();
        state.on_event(Some(cue("npc", "旧译文", 10_000_000)), 0, &config);
        state.on_event(None, 10_500_000, &config);
        config.delay_ms = 200;
        state.on_event(Some(cue("npc", "新译文", 30_000_000)), 10_600_000, &config);
        assert_eq!(state.queued(), 1);
        assert_eq!(state.active_for(RegionKey::Npc).unwrap().content.main, "旧译文");
        state.tick(10_600_000 + 199_999, &config);
        assert_eq!(state.active_for(RegionKey::Npc).unwrap().content.main, "旧译文");
        state.tick(10_600_000 + 200_000, &config);
        assert_eq!(state.active_for(RegionKey::Npc).unwrap().content.main, "新译文");
    }

    #[test]
    fn linger_config_change_moves_deadline_without_clearing() {
        let mut state = CaptionState::new();
        let config = cfg();
        state.on_event(Some(cue("radio", "译文", 10_000_000)), 0, &config);
        // Extend talk linger from 1000 to 2000 at 10_500_000 (natural window
        // would have kept it until 11_000_000).
        let extended = with_linger(config.clone(), RegionKey::Talk, 2_000);
        state.on_config_change(&config, &extended, 10_500_000);
        assert!(state.is_active(), "changing linger must not drop the cue");
        state.tick(12_000_000, &extended);
        assert!(state.is_active(), "extended deadline = 10_000_000 + 2_000_000");
        state.tick(12_000_001, &extended);
        assert!(!state.is_active());

        // Shortening the linger below what has already elapsed clears now.
        let mut state = CaptionState::new();
        state.on_event(Some(cue("radio", "译文", 10_000_000)), 0, &config);
        let shortened = with_linger(config.clone(), RegionKey::Talk, 100);
        state.on_config_change(&config, &shortened, 10_500_000);
        assert!(!state.is_active(), "new deadline 10_100_000 is already past");
    }

    #[test]
    fn linger_config_change_extends_explicit_clear_from_its_origin() {
        let mut state = CaptionState::new();
        let config = cfg();
        state.on_event(Some(cue("police", "译文", 100_000_000)), 0, &config);
        state.on_event(None, 5_000_000, &config);
        let longer = with_linger(config.clone(), RegionKey::Police, 3_000);
        state.on_config_change(&config, &longer, 5_500_000);
        assert!(state.active_for(RegionKey::Police).is_some());
        state.tick(8_000_000, &longer);
        assert!(state.active_for(RegionKey::Police).is_some(), "origin 5_000_000 + 3_000_000");
        state.tick(8_000_001, &longer);
        assert!(state.active_for(RegionKey::Police).is_none());
    }

    #[test]
    fn disabled_regions_skip_cues_and_are_cleared_by_config_change() {
        let mut state = CaptionState::new();
        let mut config = cfg();
        config.enabled_kinds = vec!["radio".into(), "police".into()];
        state.on_event(Some(cue("radio", "译文", 50_000_000)), 0, &config);
        state.on_event(Some(cue("npc", "译文", 50_000_000)), 0, &config);
        assert!(state.active_for(RegionKey::Talk).is_some());
        assert!(state.active_for(RegionKey::Npc).is_none(), "disabled npc cue is skipped");
        // Music captions never enter CaptionState.
        state.on_event(Some(cue("music", "歌词", 50_000_000)), 0, &config);
        assert!(state.active_for(RegionKey::Music).is_none());
        assert_eq!(state.queued(), 0);

        let mut next = config.clone();
        next.enabled_kinds = vec!["npc".into()];
        state.on_config_change(&config, &next, 100);
        assert!(state.active_for(RegionKey::Talk).is_none(), "disabled active region clears");
        state.on_event(Some(cue("npc", "译文", 50_000_000)), 200, &next);
        state.on_event(Some(cue("radio", "译文", 50_000_000)), 200, &next);
        assert!(state.active_for(RegionKey::Npc).is_some());
        assert!(state.active_for(RegionKey::Talk).is_none());
    }

    #[test]
    fn mixed_caption_with_untranslated_channel_uses_source_placeholder() {
        let mut state = CaptionState::new();
        let config = cfg();
        let line = r#"{"event":"caption","source":"Host line.\nNPC line.","translation":"主持台词。\nNPC line.","source_kind":"mixed","valid_until_us":8000000,"channels":[{"source_kind":"radio","source_text":"Host line.","translated_text":"主持台词。"},{"source_kind":"npc","source_text":"NPC line.","translated_text":""}]}"#;
        let event = crate::protocol::parse_caption_line(line).unwrap().unwrap();
        state.on_event(Some(event), 0, &config);
        let talk = state.active_for(RegionKey::Talk).unwrap();
        assert_eq!(talk.content.main, "主持台词。");
        assert_eq!(talk.content.secondary.as_deref(), Some("Host line."));
        let npc = state.active_for(RegionKey::Npc).unwrap();
        assert_eq!(npc.content.main, "NPC line.");
        assert_eq!(npc.content.secondary, None);
        assert!(!npc.event.is_translated());
        // zh_only keeps Talk (translated) but drops untranslated Npc.
        let mut zh = config.clone();
        zh.mode = CaptionMode::ZhOnly;
        state.on_config_change(&config, &zh, 1_000);
        assert!(state.active_for(RegionKey::Talk).is_some());
        assert!(state.active_for(RegionKey::Npc).is_none());
    }

    #[test]
    fn per_region_queues_are_capacity_bounded_and_cleared_by_none() {
        let mut state = CaptionState::new();
        let mut config = cfg();
        config.delay_ms = 500;
        for i in 0..MAX_QUEUED_CAPTIONS {
            let mut radio = cue("radio", "译文", 100_000_000);
            radio.source = format!("radio {i}");
            let mut npc = cue("npc", "译文", 100_000_000);
            npc.source = format!("npc {i}");
            state.on_event(Some(radio), i as i64, &config);
            state.on_event(Some(npc), i as i64, &config);
        }
        assert_eq!(state.queued(), MAX_QUEUED_CAPTIONS * 2, "each region has its own bound");
        // A clear cancels both regions' pending cues without touching anything active.
        state.on_event(None, 10, &config);
        assert_eq!(state.queued(), 0);

        // Each region keeps only its newest 8 queued cues.
        for i in 0..=MAX_QUEUED_CAPTIONS {
            let mut radio = cue("radio", "译文", 100_000_000);
            radio.source = format!("radio {i}");
            let mut npc = cue("npc", "译文", 100_000_000);
            npc.source = format!("npc {i}");
            state.on_event(Some(radio), 1_000 + i as i64, &config);
            state.on_event(Some(npc), 1_000 + i as i64, &config);
        }
        assert_eq!(state.queued(), MAX_QUEUED_CAPTIONS * 2);
        // Cue 0 was dropped in both regions; cue 1 appears at due 501_001.
        state.tick(501_000, &config);
        assert!(state.active_for(RegionKey::Talk).is_none());
        assert!(state.active_for(RegionKey::Npc).is_none());
        state.tick(501_001, &config);
        assert_eq!(state.active_for(RegionKey::Talk).unwrap().event.source, "radio 1");
        assert_eq!(state.active_for(RegionKey::Npc).unwrap().event.source, "npc 1");
    }

    #[test]
    fn effective_now_only_moves_forward_for_negative_delay() {
        assert_eq!(effective_now_us(1_000, 0), 1_000);
        assert_eq!(effective_now_us(1_000, 250), 1_000);
        assert_eq!(effective_now_us(1_000, -250), 251_000);
        assert!(!caption_expired(1_000, 1_000, 0));
        assert!(caption_expired(1_000, 1_001, 0));
    }
}
