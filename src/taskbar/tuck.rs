//! Carries out the docks' hiding (see `hide`): reads the windows on each
//! screen, slides docks in and out, and watches the pointer while one is
//! out over a window.

use std::collections::HashSet;

use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_STYLE, GetCursorPos, GetSystemMetrics, GetWindowLongW, GetWindowRect, IsIconic, IsWindowArranged, IsWindowVisible, IsZoomed, KillTimer, SM_CXSCREEN,
    SM_CYSCREEN, SetTimer, WS_CAPTION, WS_THICKFRAME,
};
use windows::core::BOOL;

use super::hide::{Hiding, Place, Seen, cover_of};
use super::{Host, winwatch};
use crate::config::BarWidth;
use crate::layout::RectI;
use crate::{log, monitors};

/// The pointer has rested against a tucked dock's edge.
pub(super) const TIMER_EDGE: usize = 3;
/// Looks whether the pointer has left a dock that is out over a window.
pub(super) const TIMER_AWAY: usize = 4;
/// How long the pointer must push before the dock comes (a pointer only
/// passing along the edge doesn't call it).
const EDGE_MS: u32 = 120;
const AWAY_MS: u32 = 250;

/// The desktop (there are small helper windows of its class too).
fn is_whole_desktop(hwnd: HWND) -> bool {
    let mut r = RECT::default();
    unsafe {
        IsWindowVisible(hwnd).as_bool()
            && monitors::is_desktop(&winwatch::class_of(hwnd))
            && GetWindowRect(hwnd, &mut r).is_ok()
            && r.right - r.left >= GetSystemMetrics(SM_CXSCREEN)
            && r.bottom - r.top >= GetSystemMetrics(SM_CYSCREEN)
    }
}

fn pointer_in(r: RectI) -> bool {
    let mut p = POINT::default();
    let ok = unsafe { GetCursorPos(&mut p) }.is_ok();
    ok && p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
}

/// `wanted` windows that are on screen and the desktop, the front one first.
fn in_front_order(wanted: &HashSet<isize>) -> Vec<HWND> {
    struct Walk<'a>(&'a HashSet<isize>, Vec<HWND>);
    unsafe extern "system" fn each(hwnd: HWND, lp: LPARAM) -> BOOL {
        // SAFETY: lp is the &mut Walk passed below, alive for the call.
        let walk = unsafe { &mut *(lp.0 as *mut Walk) };
        let on_screen = if walk.0.contains(&(hwnd.0 as isize)) { !unsafe { IsIconic(hwnd) }.as_bool() } else { is_whole_desktop(hwnd) };
        if on_screen {
            walk.1.push(hwnd);
        }
        BOOL(1)
    }
    let mut walk = Walk(wanted, Vec::new());
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut walk as *mut Walk as isize));
    }
    walk.1
}

/// Whether a dock runs along its screen's whole edge (#21): always, never,
/// or while a window on that screen is maximised.
pub(super) fn wants_full(width: BarWidth, maximised_here: bool) -> bool {
    match width {
        BarWidth::Fit => false,
        BarWidth::Full => true,
        BarWidth::Maximized => maximised_here,
    }
}

/// Whether Start or Search is open in front on the screen `id`.
fn panel_here(id: &str) -> bool {
    winwatch::shell_panel_in_front().is_some()
        && winwatch::foreground().and_then(|h| see(HWND(h as *mut _))).is_some_and(|(on, _)| on == id)
}

/// A window and the screen it is on.
fn see(hwnd: HWND) -> Option<(String, Seen)> {
    let mut r = RECT::default();
    unsafe {
        GetWindowRect(hwnd, &mut r).ok()?;
        let screen = monitors::info_for(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST))?;
        let seen = Seen {
            rect: RectI { left: r.left, top: r.top, right: r.right, bottom: r.bottom },
            maximised: IsZoomed(hwnd).as_bool(),
            snapped: IsWindowArranged(hwnd).as_bool(),
            framed: GetWindowLongW(hwnd, GWL_STYLE) as u32 & (WS_THICKFRAME.0 | WS_CAPTION.0) != 0,
            class: winwatch::class_of(hwnd),
        };
        Some((screen.id, seen))
    }
}

impl Host {
    /// The windows changed: docks go or come back as `hide` says.
    pub(super) fn refresh_hiding(&mut self) {
        let wanted: HashSet<isize> = self.tasks.handles().collect();
        let seen: Vec<(isize, String, Seen)> = in_front_order(&wanted).into_iter().filter_map(|h| see(h).map(|(id, s)| (h.0 as isize, id, s))).collect();
        self.note_screens(seen.iter().filter(|(_, _, s)| !monitors::is_desktop(&s.class)).map(|(h, id, _)| (*h, id.clone())).collect());
        let windows: Vec<(String, Seen)> = seen.into_iter().map(|(_, id, s)| (id, s)).collect();
        for i in 0..self.bars.len() {
            let Some(dock) = self.bars[i].dock() else { continue };
            let screen = &self.bars[i].monitor;
            // The desktop is one window over all screens.
            let here: Vec<Seen> = windows.iter().filter(|(id, s)| *id == screen.id || monitors::is_desktop(&s.class)).map(|(_, s)| s.clone()).collect();
            let cover = cover_of(&here, screen.rect, dock, self.cfg.hiding());
            let busy = self.in_use(i);
            let next = self.bars[i].hiding.set_cover(cover, busy).set_panel(panel_here(&screen.id), busy);
            let was_out = self.bars[i].hiding.place() == Place::Out;
            let maximized = here.iter().take_while(|s| !monitors::is_desktop(&s.class)).any(|s| s.maximised);
            let full = wants_full(self.cfg.width, maximized);
            let resize = self.bars[i].full != full;
            self.bars[i].full = full;
            let background_changed = match self.bars[i].update_adaptive_background(maximized, &self.custom, &self.theme) {
                Ok(changed) => changed,
                Err(e) => { log::debug(&format!("adaptive dock background failed: {e}")); false }
            };
            self.apply_hiding(i, next);
            // A newly opened dock is already drawn by apply_hiding.
            if was_out && self.bars[i].hiding.place() == Place::Out {
                if resize { self.redraw(i); }
                else if background_changed { self.bars[i].repaint(&self.dev, &self.text, &self.theme); }
            }
        }
    }

    /// Where the windows on screen are now. Minimised ones stay with the
    /// screen they were last on.
    fn note_screens(&mut self, now: Vec<(isize, String)>) {
        let mut next = self.screens.clone();
        next.extend(now);
        next.retain(|h, _| self.tasks.window(*h).is_some());
        if next != self.screens {
            self.screens = next;
            if self.apart() {
                self.redraw_all();
            }
        }
    }

    /// The pointer is on dock `i` or still at the edge that called it, or a
    /// menu of it is open.
    fn in_use(&self, i: usize) -> bool {
        let b = &self.bars[i];
        (b.hiding.place() == Place::Out && pointer_in(b.rect))
            || (b.hiding.watching() && pointer_in(b.strip()))
            || self.flyout.as_ref().is_some_and(|f| f.bar == i)
            || self.peek.as_ref().is_some_and(|p| p.bar == i)
    }

    fn apply_hiding(&mut self, i: usize, next: Hiding) {
        let was = std::mem::replace(&mut self.bars[i].hiding, next);
        if was.watching() != next.watching() {
            let hwnd = Some(self.bars[i].hwnd);
            unsafe {
                if next.watching() {
                    SetTimer(hwnd, TIMER_AWAY, AWAY_MS, None);
                } else {
                    let _ = KillTimer(hwnd, TIMER_AWAY);
                }
            }
        }
        if was.place() == next.place() {
            return;
        }
        let done = if next.place() == Place::Out {
            // Drawn before it slides in: it may be out of date.
            let ready = self.bars[i].open_up();
            self.redraw(i);
            ready.and_then(|_| self.bars[i].slide_in())
        } else {
            self.tip.hide();
            self.close_peek();
            self.set_hover(i, None);
            if self.flyout.as_ref().is_some_and(|f| f.bar == i) {
                self.close_flyout();
            }
            self.bars[i].put_away(was.place())
        };
        if let Err(e) = done {
            log::debug(&format!("taskbar hide failed: {e}"));
        }
    }

    /// The pointer touched the window of a tucked dock. The time runs from
    /// the first touch: a hand is never quite still, and starting again with
    /// every move would keep the dock away for as long as it pushes.
    pub(super) fn on_edge_touch(&mut self, i: usize) {
        let b = &mut self.bars[i];
        if !b.edge_touched && b.hiding.place() == Place::Tucked && pointer_in(b.strip()) {
            b.edge_touched = unsafe { SetTimer(Some(b.hwnd), TIMER_EDGE, EDGE_MS, None) } != 0;
        }
    }

    /// Still pushing after a moment: the dock comes.
    pub(super) fn on_edge_timer(&mut self, i: usize) {
        unsafe {
            let _ = KillTimer(Some(self.bars[i].hwnd), TIMER_EDGE);
        }
        self.bars[i].edge_touched = false;
        if pointer_in(self.bars[i].strip()) {
            self.call_out(i);
        }
    }

    /// Brings a tucked dock out over the window.
    pub(super) fn call_out(&mut self, i: usize) {
        let next = self.bars[i].hiding.call();
        self.apply_hiding(i, next);
    }

    pub(super) fn on_away_timer(&mut self, i: usize) {
        let next = self.bars[i].hiding.look(self.in_use(i));
        self.apply_hiding(i, next);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_dock_goes_full_width_as_its_setting_says() {
        use crate::config::BarWidth;
        assert!(!wants_full(BarWidth::Fit, true));
        assert!(wants_full(BarWidth::Full, false));
        assert!(wants_full(BarWidth::Maximized, true));
        assert!(!wants_full(BarWidth::Maximized, false));
    }
}
