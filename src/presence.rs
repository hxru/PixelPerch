//! Whether the island should be hidden, slim or normal, and hover dwell.
//! Pure logic; the Win32 side lives in `app.rs`.

use crate::config::{Dodge, Idle, IslandCfg};
use crate::layout::{RectI, SizeClass};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Presence {
    /// Not shown at all (fullscreen app, with `hide_in_fullscreen`).
    Hidden,
    /// A thin line at the top edge (a maximized window is under the island).
    Slim,
    /// A maximised window is underneath; the custom hover state chooses the size.
    Smart,
    Normal,
}

/// Decides how the island shows given what is on its monitor.
pub fn presence(fullscreen: bool, maximized: bool, cfg: &IslandCfg) -> Presence {
    if fullscreen && cfg.hide_in_fullscreen {
        return Presence::Hidden;
    }
    if (fullscreen || maximized) && cfg.dodge == Dodge::Slim {
        return Presence::Slim;
    }
    Presence::Normal
}

/// Smart Pill takes precedence over dodge only over maximised, non-fullscreen windows.
pub fn custom_presence(fullscreen: bool, maximized: bool, cfg: &IslandCfg, enabled: bool) -> Presence {
    if enabled && maximized && !fullscreen { Presence::Smart } else { presence(fullscreen, maximized, cfg) }
}

/// Delayed two-way transition. The caller supplies the original pill's
/// hover zone even when the thin line is showing.
#[derive(Default)]
pub struct SmartPill {
    pub slim: bool,
    since: Option<u64>,
}

impl SmartPill {
    pub fn update(&mut self, inside: bool, now: u64, collapse_ms: u32, restore_ms: u32) -> bool {
        if inside == self.slim {
            self.since = None;
            return false;
        }
        let since = *self.since.get_or_insert(now);
        let delay = if inside { collapse_ms } else { restore_ms };
        if now.saturating_sub(since) < delay as u64 { return false; }
        self.slim = inside;
        self.since = None;
        true
    }

    pub fn reset(&mut self) { *self = Self::default(); }
}

/// The size the island takes while closed; `live` is whether something
/// (music) is going on, and `music_line` keeps the thin line through it.
pub fn rest_size(presence: Presence, live: bool, idle: Idle, music_line: bool) -> SizeClass {
    match (presence, live, idle) {
        (Presence::Smart, false, Idle::Clock) => SizeClass::Idle,
        (Presence::Smart, _, _) => SizeClass::Collapsed,
        (Presence::Slim, _, _) | (_, false, Idle::Line) => SizeClass::Slim,
        (_, true, _) if music_line => SizeClass::Slim,
        (_, false, Idle::Clock) => SizeClass::Idle,
        _ => SizeClass::Collapsed,
    }
}

/// Tracks how long the pointer has rested on the closed island.
#[derive(Default)]
pub struct HoverDwell {
    since: Option<u64>,
    fired: bool,
    /// Set after the island closes: the pointer must leave before it can
    /// open again (otherwise a pointer resting on the closed island would
    /// reopen it straight away, over and over).
    blocked: bool,
}

impl HoverDwell {
    /// Feed the pointer state at `now_ms`; returns true once per stay, when
    /// the pointer has been inside for at least `delay_ms`.
    pub fn update(&mut self, inside: bool, now_ms: u64, delay_ms: u32) -> bool {
        if !inside {
            *self = Self::default();
            return false;
        }
        if self.blocked {
            return false;
        }
        let since = *self.since.get_or_insert(now_ms);
        if !self.fired && now_ms - since >= delay_ms as u64 {
            self.fired = true;
            return true;
        }
        false
    }

    pub fn block_until_leave(&mut self) {
        self.blocked = true;
    }
}

/// The area that counts as "on the island" while it is open: its window
/// plus the strip above it up to the monitor's top edge (where the slim line
/// and the screen edge are), so resting there doesn't close it.
pub fn hover_zone(window: RectI, monitor_top: i32) -> RectI {
    RectI { top: monitor_top.min(window.top), ..window }
}

/// The area that counts as "on" the closed island. At the screen's top edge
/// that is the island: the edge stops the pointer on it. Below a bar
/// (`area_top` lower than `monitor_top`) nothing stops it there, and the slim
/// line is a few px tall, so the strip runs from the bar's edge (`clear` px
/// up) to at least `catch` px below the island's top.
pub fn catch_zone(island: RectI, area_top: i32, monitor_top: i32, clear: i32, catch: i32) -> RectI {
    if area_top <= monitor_top {
        return island;
    }
    RectI { top: area_top - clear, bottom: island.bottom.max(area_top + catch), ..island }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn below_a_bar_the_closed_island_catches_the_pointer_in_a_taller_strip() {
        let line = RectI { left: 900, top: 53, right: 1020, bottom: 57 };
        // At the screen's top edge the edge stops the pointer: the island as it is.
        assert_eq!(catch_zone(line, 0, 0, 5, 35), line);
        // Below a bar: from the bar's edge down to `catch` below it.
        assert_eq!(catch_zone(line, 53, 0, 5, 35), RectI { top: 48, bottom: 88, ..line });
        // An island taller than that keeps its own height.
        let tall = RectI { bottom: 120, ..line };
        assert_eq!(catch_zone(tall, 53, 0, 5, 35), RectI { top: 48, ..tall });
    }

    fn cfg(hide: bool, dodge: Dodge) -> IslandCfg {
        IslandCfg { hide_in_fullscreen: hide, dodge, ..IslandCfg::default() }
    }

    #[test]
    fn smart_mode_respects_fullscreen_and_original_dodge_when_disabled() {
        let c = cfg(true, Dodge::Slim);
        assert_eq!(custom_presence(false, true, &c, true), Presence::Smart);
        assert_eq!(custom_presence(true, true, &c, true), Presence::Hidden);
        assert_eq!(custom_presence(false, true, &c, false), Presence::Slim);
        assert_eq!(custom_presence(false, false, &c, true), Presence::Normal);
        assert_eq!(rest_size(Presence::Smart, false, Idle::Line, false), SizeClass::Collapsed);
        assert_eq!(rest_size(Presence::Smart, true, Idle::Clock, true), SizeClass::Collapsed);
    }

    #[test]
    fn smart_pill_restores_only_after_leaving_the_original_zone() {
        let mut s = SmartPill::default();
        assert!(s.update(true, 0, 0, 200));
        assert!(s.slim);
        assert!(!s.update(true, 1000, 0, 200));
        assert!(!s.update(false, 1100, 0, 200));
        assert!(!s.update(true, 1200, 0, 200));
        assert!(!s.update(false, 1300, 0, 200));
        assert!(s.update(false, 1500, 0, 200));
        assert!(!s.slim);
        assert!(!s.update(true, 1600, 100, 200));
        assert!(s.update(true, 1700, 100, 200));
        s.reset();
        assert!(!s.slim);
    }

    #[test]
    fn fullscreen_hides_when_enabled() {
        assert_eq!(presence(true, false, &cfg(true, Dodge::Slim)), Presence::Hidden);
    }

    #[test]
    fn fullscreen_without_hide_falls_back_to_dodge() {
        assert_eq!(presence(true, false, &cfg(false, Dodge::Slim)), Presence::Slim);
        assert_eq!(presence(true, false, &cfg(false, Dodge::Off)), Presence::Normal);
    }

    #[test]
    fn with_nothing_going_on_the_empty_pill_goes() {
        assert_eq!(rest_size(Presence::Normal, false, Idle::Clock, false), SizeClass::Idle);
        assert_eq!(rest_size(Presence::Normal, false, Idle::Line, false), SizeClass::Slim);
        assert_eq!(rest_size(Presence::Normal, false, Idle::Pill, false), SizeClass::Collapsed);
        assert_eq!(rest_size(Presence::Normal, true, Idle::Line, false), SizeClass::Collapsed);
        assert_eq!(rest_size(Presence::Slim, true, Idle::Clock, false), SizeClass::Slim);
    }

    #[test]
    fn music_can_keep_the_thin_line() {
        assert_eq!(rest_size(Presence::Normal, true, Idle::Line, true), SizeClass::Slim);
        assert_eq!(rest_size(Presence::Normal, true, Idle::Clock, true), SizeClass::Slim);
        // Without music the idle choice still decides.
        assert_eq!(rest_size(Presence::Normal, false, Idle::Clock, true), SizeClass::Idle);
        assert_eq!(rest_size(Presence::Normal, true, Idle::Line, false), SizeClass::Collapsed);
    }

    #[test]
    fn maximized_goes_slim_unless_dodge_off() {
        assert_eq!(presence(false, true, &cfg(true, Dodge::Slim)), Presence::Slim);
        assert_eq!(presence(false, true, &cfg(true, Dodge::Off)), Presence::Normal);
        assert_eq!(presence(false, false, &cfg(true, Dodge::Slim)), Presence::Normal);
    }

    #[test]
    fn dwell_fires_once_after_delay_and_resets_on_leave() {
        let mut d = HoverDwell::default();
        assert!(!d.update(true, 1000, 250));
        assert!(!d.update(true, 1200, 250));
        assert!(d.update(true, 1250, 250));
        assert!(!d.update(true, 1400, 250), "fires once per stay");
        assert!(!d.update(false, 1500, 250));
        assert!(!d.update(true, 1600, 250));
        assert!(d.update(true, 1850, 250));
    }

    #[test]
    fn blocked_dwell_needs_a_leave_before_firing_again() {
        let mut d = HoverDwell::default();
        d.block_until_leave();
        assert!(!d.update(true, 0, 0));
        assert!(!d.update(true, 1000, 250), "still blocked while the pointer never left");
        assert!(!d.update(false, 1100, 250));
        assert!(!d.update(true, 1200, 250));
        assert!(d.update(true, 1450, 250));
    }

    #[test]
    fn hover_zone_reaches_the_monitor_top() {
        let w = RectI { left: 600, top: 10, right: 1300, bottom: 335 };
        let z = hover_zone(w, 0);
        assert_eq!(z, RectI { left: 600, top: 0, right: 1300, bottom: 335 });
        assert!(z.contains(900, 3), "pointer on the slim line counts as inside the open island");
    }

    #[test]
    fn zero_delay_fires_immediately() {
        let mut d = HoverDwell::default();
        assert!(d.update(true, 5, 0));
    }
}
