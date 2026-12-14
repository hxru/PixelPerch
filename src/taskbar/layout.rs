//! Pure layout of one dock: Start and the app icons, a divider, then the
//! "^" button, tray icons, battery and clock.
//!
//! A dock lays out along its length: left to right on a bottom or top
//! dock, top to bottom on a left or right one. Below, "along" sizes are
//! measured that way; every cell spans the dock's full thickness, and
//! positions are relative to the dock's own corner.

use crate::layout::RectF;

/// Space before the first cell and after the last.
pub const DOCK_PAD: f32 = 6.0;
pub const BUTTON_W: f32 = 36.0;
/// The slot holding the thin line between the apps and the rest.
pub const DIVIDER: f32 = 13.0;
pub const CHEVRON_W: f32 = 26.0;
pub const TRAY_W: f32 = 30.0;
/// Battery icon and percentage, side by side (stacked on a vertical dock).
pub const BATTERY_LEN: f32 = 62.0;
pub const BATTERY_LEN_V: f32 = 40.0;
/// Time over date (the short two-line clock on a vertical dock).
pub const CLOCK_LEN: f32 = 74.0;
pub const CLOCK_LEN_V: f32 = 40.0;
/// The keyboard language: three letters over two (one line down a side).
pub const LANG_LEN: f32 = 48.0;
pub const LANG_LEN_V: f32 = 36.0;
/// The strip that shows the desktop, at the very end.
pub const DESKTOP_W: f32 = 16.0;

/// Where everything on one dock goes (DIPs, from the dock's corner).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct DockParts {
    /// The dock's length.
    pub len: f32,
    pub start: RectF,
    /// None when it's switched off.
    pub search: Option<RectF>,
    pub tasks: Vec<RectF>,
    /// Shown when not every app fits; lists the rest.
    pub more: Option<RectF>,
    pub divider: RectF,
    /// The "^" button for tray icons kept off the dock.
    pub chevron: Option<RectF>,
    pub tray: Vec<RectF>,
    /// None on a PC without a microphone, or when it's switched off.
    pub mic: Option<RectF>,
    /// Only with more than one keyboard language.
    pub lang: Option<RectF>,
    /// The network: its speed on a click.
    pub net: Option<RectF>,
    /// Quick settings, on a PC without a battery.
    pub quick: Option<RectF>,
    /// None on a PC without a battery.
    pub battery: Option<RectF>,
    /// Only when it's switched on (the notch shows the time too).
    pub clock: Option<RectF>,
    /// The "Show desktop" strip, when it's switched on.
    pub desktop: Option<RectF>,
}

/// What a dock holds besides Start.
#[derive(Clone, Copy, Debug, Default)]
pub struct Contents {
    pub search: bool,
    pub tasks: usize,
    pub tray: usize,
    pub chevron: bool,
    pub mic: bool,
    pub lang: bool,
    pub net: bool,
    pub quick: bool,
    pub battery: bool,
    pub clock: bool,
    pub desktop: bool,
}

/// Lays out a dock `thick` DIPs thick that may be at most `max_len` long,
/// with Start's and the apps' buttons `button` long.
pub fn layout_dock(thick: f32, max_len: f32, vertical: bool, contents: Contents, button: f32) -> DockParts {
    layout_dock_spaced(thick,max_len,vertical,contents,button,0.0)
}

/// Extra space only between app buttons, not in the icon itself or in tray cells.
pub fn layout_dock_spaced(thick:f32,max_len:f32,vertical:bool,contents:Contents,button:f32,spacing:f32)->DockParts {
    let spacing=spacing.clamp(0.0,20.0);
    let Contents { search, tasks, tray, chevron, mic, lang, net, quick, battery, clock, desktop } = contents;
    let cell = |at: f32, size: f32| {
        if vertical { RectF { x: 0.0, y: at, w: thick, h: size } } else { RectF { x: at, y: 0.0, w: size, h: thick } }
    };
    let (battery_len, clock_len) = if vertical { (BATTERY_LEN_V, CLOCK_LEN_V) } else { (BATTERY_LEN, CLOCK_LEN) };
    let battery_len = if battery { battery_len } else { 0.0 };
    let clock_len = if clock { clock_len } else { 0.0 };
    // With nothing after it, there is nothing to divide.
    let divider_len = if tray > 0 || chevron || mic || lang || net || quick || battery || clock || desktop { DIVIDER } else { 0.0 };
    let desktop_len = if desktop { DESKTOP_W } else { 0.0 };
    let mic_len = if mic { TRAY_W } else { 0.0 };
    let icons_len = TRAY_W * (usize::from(net) + usize::from(quick)) as f32;
    let lang_len = match (lang, vertical) {
        (false, _) => 0.0,
        (true, false) => LANG_LEN,
        (true, true) => LANG_LEN_V,
    };
    let tail = divider_len + if chevron { CHEVRON_W } else { 0.0 } + TRAY_W * tray as f32 + mic_len + lang_len + icons_len + battery_len + clock_len + desktop_len;
    let stride=button+spacing;
    let search_len = if search { stride } else { 0.0 };
    let fixed = DOCK_PAD + button + search_len + tail + DOCK_PAD;

    // When the apps don't fit, keep a slot for "more".
    let (shown, more) = if fixed + stride * tasks as f32 <= max_len {
        (tasks, false)
    } else {
        ((((max_len - fixed - stride) / stride).floor().max(0.0) as usize).min(tasks), true)
    };

    let mut at = DOCK_PAD;
    let mut take = |size: f32| {
        let r = cell(at, size);
        at += size;
        r
    };
    let start = take(button);
    let search = search.then(|| {take(spacing);take(button)});
    let task_cells = (0..shown).map(|_| {take(spacing);take(button)}).collect();
    let more = more.then(|| {take(spacing);take(button)});
    let divider = take(divider_len);
    let chevron = chevron.then(|| take(CHEVRON_W));
    let tray_cells = (0..tray).map(|_| take(TRAY_W)).collect();
    let mic = mic.then(|| take(mic_len));
    let lang = lang.then(|| take(lang_len));
    let net = net.then(|| take(TRAY_W));
    let quick = quick.then(|| take(TRAY_W));
    let battery = battery.then(|| take(battery_len));
    let clock = clock.then(|| take(clock_len));
    let desktop = desktop.then(|| take(desktop_len));
    DockParts { len: at + DOCK_PAD, start, search, tasks: task_cells, more, divider, chevron, tray: tray_cells, mic, lang, net, quick, battery, clock, desktop }
}

/// The same dock stretched to `span` (DIP): Start and the apps
/// centred on it, and from the divider on at its far end, as Windows'
/// taskbar has them. Apps that can't be centred stop before the divider.
pub fn stretch(parts: &DockParts, span: f32, vertical: bool) -> DockParts {
    let room = span - parts.len;
    if room <= 0.0 {
        return parts.clone();
    }
    let along = |r: &RectF| if vertical { (r.y, r.h) } else { (r.x, r.w) };
    let last = parts.more.or(parts.tasks.last().copied()).unwrap_or(parts.start);
    let (from, _) = along(&parts.start);
    let (at, len) = along(&last);
    let head = ((span - from - (at + len)) / 2.0).clamp(0.0, room);
    let shift = |by: f32| move |r: RectF| if vertical { RectF { y: r.y + by, ..r } } else { RectF { x: r.x + by, ..r } };
    let (h, t) = (shift(head), shift(room));
    DockParts {
        len: span,
        start: h(parts.start),
        search: parts.search.map(h),
        tasks: parts.tasks.iter().copied().map(h).collect(),
        more: parts.more.map(h),
        divider: t(parts.divider),
        chevron: parts.chevron.map(t),
        tray: parts.tray.iter().copied().map(t).collect(),
        mic: parts.mic.map(t),
        lang: parts.lang.map(t),
        net: parts.net.map(t),
        quick: parts.quick.map(t),
        battery: parts.battery.map(t),
        clock: parts.clock.map(t),
        desktop: parts.desktop.map(t),
    }
}

/// Add only the room actually used by growing cells; the tray follows them.
pub fn magnified(parts: &DockParts, room: f32, vertical: bool, lens: super::lens::Lens, style: super::lens::Style, origin: f32) -> DockParts {
    if room <= 0.0 || lens.strength <= 0.0 { return parts.clone(); }
    let along = |r: RectF| if vertical { (r.y, r.h) } else { (r.x, r.w) };
    let resize = |r: RectF, by: f32, extra: f32| {
        if vertical { RectF { y: r.y + by, h: r.h + extra, ..r } }
        else { RectF { x: r.x + by, w: r.w + extra, ..r } }
    };
    let cells: Vec<RectF> = std::iter::once(parts.start).chain(parts.search).chain(parts.tasks.iter().copied()).collect();
    let desired: Vec<f32> = cells.iter().map(|r| {
        let (at, len) = along(*r);
        len * (lens.scale_with(origin + at + len / 2.0, len, style) - 1.0)
    }).collect();
    let total: f32 = desired.iter().sum();
    let factor = if total > room { room / total } else { 1.0 };
    let used = total * factor;
    let mut shift = 0.0;
    let mut expanded = cells.into_iter().zip(desired).map(|(r, extra)| {
        let extra = extra * factor;
        let next = resize(r, shift, extra);
        shift += extra;
        next
    });
    let mut out = if vertical { parts.moved(0.0, used) } else { parts.moved(used, 0.0) };
    out.len += used;
    out.start = expanded.next().unwrap_or(parts.start);
    out.search = parts.search.and_then(|_| expanded.next());
    out.tasks = expanded.collect();
    out
}

impl DockParts {
    /// The same parts with every cell moved by (`dx`, `dy`): from the dock's
    /// corner to its place in a larger window.
    pub fn moved(&self, dx: f32, dy: f32) -> DockParts {
        let m = |r: RectF| RectF { x: r.x + dx, y: r.y + dy, ..r };
        DockParts {
            len: self.len,
            start: m(self.start),
            search: self.search.map(m),
            tasks: self.tasks.iter().copied().map(m).collect(),
            more: self.more.map(m),
            divider: m(self.divider),
            chevron: self.chevron.map(m),
            tray: self.tray.iter().copied().map(m).collect(),
            mic: self.mic.map(m),
            lang: self.lang.map(m),
            net: self.net.map(m),
            quick: self.quick.map(m),
            battery: self.battery.map(m),
            clock: self.clock.map(m),
            desktop: self.desktop.map(m),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Just the battery and the clock.
    const ENDS: Contents = Contents { search: false, tasks: 0, tray: 0, chevron: false, mic: false, lang: false, net: false, quick: false, battery: true, clock: true, desktop: false };

    #[test]
    fn extra_icon_spacing_preserves_icon_size_and_tray_size(){
        let c=Contents{search:true,tasks:3,tray:2,clock:true,..Default::default()};
        for vertical in [false,true]{
            let base=layout_dock(60.0,1000.0,vertical,c,BUTTON_W);
            let spaced=layout_dock_spaced(60.0,1000.0,vertical,c,BUTTON_W,12.0);
            let along=|r:RectF|if vertical{(r.y,r.h)}else{(r.x,r.w)};
            assert_eq!(spaced.len-base.len,48.0);
            let (a,w)=along(spaced.tasks[0]);let (b,v)=along(spaced.tasks[1]);
            assert_eq!(w,BUTTON_W);assert_eq!(v,BUTTON_W);assert_eq!(b-a-w,12.0);
            assert_eq!(along(spaced.tray[0]).1,along(base.tray[0]).1);
            let crowded=layout_dock_spaced(60.0,base.len,vertical,c,BUTTON_W,20.0);
            assert!(crowded.more.is_some());assert!(crowded.len<=base.len);
        }
    }

    #[test]
    fn magnification_allocates_room_without_overlapping_cells() {
        let style = super::super::lens::Style { enabled: true, growth: 0.7, reach: 2.0, displace: true, ..Default::default() };
        for vertical in [false, true] {
            let base = layout_dock(70.0, 1000.0, vertical, Contents { tasks: 5, clock: true, ..Default::default() }, BUTTON_W);
            let rest = magnified(&base, 80.0, vertical, super::super::lens::Lens::default(), style, 0.0);
            let grown = magnified(&base, 80.0, vertical, super::super::lens::Lens::full(130.0), style, 0.0);
            let bounds = |r: RectF| if vertical { (r.y, r.y + r.h) } else { (r.x, r.x + r.w) };
            assert_eq!(rest, base);
            assert!(grown.len > rest.len && grown.len <= rest.len + 80.0);
            assert!(bounds(grown.clock.unwrap()).0 > bounds(rest.clock.unwrap()).0);
            assert_ne!(rest.tasks, grown.tasks);
            let mut end = bounds(grown.start).1;
            for cell in &grown.tasks {
                let (a, b) = bounds(*cell);
                assert!(a + 0.001 >= end);
                end = b;
            }
            assert!(end <= bounds(grown.divider).0 + 0.001);
        }
    }

    #[test]
    fn the_show_desktop_strip_ends_the_dock() {
        let all = Contents { search: false, tasks: 3, tray: 1, chevron: true, mic: true, lang: false, net: false, quick: false, battery: true, clock: true, desktop: false };
        let without = layout_dock(48.0, 1536.0, false, all, BUTTON_W);
        let with = layout_dock(48.0, 1536.0, false, Contents { desktop: true, ..all }, BUTTON_W);
        let d = with.desktop.expect("the strip");
        assert_eq!(with.len, without.len + DESKTOP_W);
        assert_eq!((d.x, d.w, d.h), (with.len - DOCK_PAD - DESKTOP_W, DESKTOP_W, 48.0));
        assert_eq!(without.desktop, None);
        // On its own it still has a divider before it.
        let alone = layout_dock(48.0, 1536.0, false, Contents { desktop: true, ..Contents::default() }, BUTTON_W);
        assert_eq!(alone.divider.w, DIVIDER);
        // Down a side dock it ends the column.
        let v = layout_dock(48.0, 900.0, true, Contents { desktop: true, ..all }, BUTTON_W).desktop.unwrap();
        assert_eq!((v.w, v.h), (48.0, DESKTOP_W));
    }

    #[test]
    fn the_keyboard_language_sits_between_the_microphone_and_the_battery() {
        let all = Contents { search: false, tasks: 3, tray: 1, chevron: true, mic: true, lang: false, net: false, quick: false, battery: true, clock: true, desktop: false };
        let without = layout_dock(48.0, 1536.0, false, all, BUTTON_W);
        let with = layout_dock(48.0, 1536.0, false, Contents { lang: true, ..all }, BUTTON_W);
        let l = with.lang.expect("the language");
        assert_eq!(with.len, without.len + LANG_LEN);
        assert_eq!((l.x, l.w), (219.0 + TRAY_W, LANG_LEN));
        assert_eq!(with.battery.map(|b| b.x), without.battery.map(|b| b.x + LANG_LEN));
        assert_eq!(without.lang, None);
        assert_eq!(with.moved(10.0, 0.0).lang.map(|m| m.x), Some(l.x + 10.0));
        let v = layout_dock(48.0, 900.0, true, Contents { lang: true, ..all }, BUTTON_W).lang.unwrap();
        assert_eq!((v.w, v.h), (48.0, LANG_LEN_V));
    }

    #[test]
    fn a_full_width_dock_keeps_its_apps_centred_and_the_rest_at_the_end() {
        let all = Contents { search: false, tasks: 3, tray: 1, chevron: true, mic: true, lang: true, net: false, quick: false, battery: true, clock: true, desktop: true };
        let fit = layout_dock(48.0, 1536.0, false, all, BUTTON_W);
        let full = stretch(&fit, 1536.0, false);
        assert_eq!(full.len, 1536.0);
        // Start and the apps, centred on the dock.
        let (head_start, head_end) = (full.start.x, full.tasks[2].x + full.tasks[2].w);
        assert!(((head_start + head_end) / 2.0 - 768.0).abs() < 0.01);
        assert_eq!(full.tasks[0].x - full.start.x, fit.tasks[0].x - fit.start.x);
        // The tray and the rest, at the end, as they were laid out.
        let end = full.desktop.unwrap();
        assert_eq!(end.x + end.w, 1536.0 - DOCK_PAD);
        assert_eq!(full.clock.unwrap().x - full.divider.x, fit.clock.unwrap().x - fit.divider.x);
        // Down a side, the same along its length.
        let v = stretch(&layout_dock(48.0, 900.0, true, all, BUTTON_W), 900.0, true);
        assert_eq!(v.desktop.map(|d| d.y + d.h), Some(900.0 - DOCK_PAD));
        assert_eq!(v.start.x, 0.0);
    }

    #[test]
    fn a_dock_with_no_room_to_stretch_stays_as_it_is() {
        let fit = layout_dock(48.0, 1536.0, false, Contents { search: false, tasks: 30, ..ENDS }, BUTTON_W);
        assert_eq!(stretch(&fit, fit.len, false), fit);
        assert_eq!(stretch(&fit, fit.len - 50.0, false), fit);
        // Apps too many to centre: they stop before the tray, never on it.
        let crowded = layout_dock(48.0, 400.0, false, Contents { search: false, tasks: 7, ..ENDS }, BUTTON_W);
        let full = stretch(&crowded, crowded.len + 10.0, false);
        let last = full.tasks.last().unwrap();
        assert!(last.x + last.w <= full.divider.x + 0.01);
    }

    #[test]
    fn the_network_and_quick_settings_buttons_sit_before_the_battery() {
        let p = layout_dock(48.0, 1536.0, false, Contents { net: true, quick: true, ..ENDS }, BUTTON_W);
        let (net, quick, battery) = (p.net.unwrap(), p.quick.unwrap(), p.battery.unwrap());
        assert_eq!((net.w, quick.w), (TRAY_W, TRAY_W));
        assert_eq!((net.x + net.w, quick.x + quick.w), (quick.x, battery.x));
        assert_eq!(p.len, layout_dock(48.0, 1536.0, false, ENDS, BUTTON_W).len + 2.0 * TRAY_W);
        let moved = stretch(&p, p.len + 100.0, false);
        assert_eq!(moved.net.map(|r| r.x), Some(net.x + 100.0));
    }

    #[test]
    fn dock_is_as_long_as_its_contents() {
        let all = Contents { search: false, tasks: 3, tray: 1, chevron: true, mic: true, lang: false, net: false, quick: false, battery: true, clock: true, desktop: false };
        let p = layout_dock(48.0, 1536.0, false, all, BUTTON_W);
        assert_eq!(p.len, 391.0);
        assert_eq!((p.start.x, p.tasks[2].x, p.divider.x, p.clock.map(|c| c.x)), (6.0, 114.0, 150.0, Some(311.0)));
        // The microphone sits between the tray icons and the battery.
        assert_eq!(p.mic.map(|m| (m.x, m.w)), Some((219.0, TRAY_W)));
        // Without the clock it ends after the battery.
        let p = layout_dock(48.0, 1536.0, false, Contents { clock: false, ..all }, BUTTON_W);
        assert_eq!((p.len, p.clock), (317.0, None));
        let p = layout_dock(48.0, 1536.0, false, Contents { mic: false, ..all }, BUTTON_W);
        assert_eq!((p.len, p.mic), (361.0, None));
    }

    #[test]
    fn search_comes_right_after_start_and_the_apps_make_room() {
        let p = layout_dock(48.0, 1536.0, false, Contents { search: true, tasks: 2, ..ENDS }, BUTTON_W);
        let without = layout_dock(48.0, 1536.0, false, Contents { search: false, tasks: 2, ..ENDS }, BUTTON_W);
        assert_eq!((p.search.map(|s| s.x), p.tasks[0].x, p.len), (Some(42.0), 78.0, without.len + BUTTON_W));
        assert_eq!(p.moved(10.0, 0.0).search.map(|s| s.x), Some(52.0));
        // A full dock still ends at the side.
        let p = layout_dock(48.0, 600.0, false, Contents { search: true, tasks: 30, ..ENDS }, BUTTON_W);
        assert!(p.len <= 600.0 && p.more.is_some());
    }

    #[test]
    fn with_only_apps_there_is_no_divider() {
        let p = layout_dock(48.0, 1536.0, false, Contents { search: false, tasks: 1, ..Contents::default() }, BUTTON_W);
        assert_eq!((p.divider.w, p.len), (0.0, 84.0));
    }

    #[test]
    fn crowded_dock_stops_at_the_side_and_shows_more() {
        let p = layout_dock(48.0, 600.0, false, Contents { search: false, tasks: 30, ..ENDS }, BUTTON_W);
        assert!(p.len <= 600.0 && p.more.is_some() && p.tasks.len() < 30);
    }

    #[test]
    fn vertical_dock_runs_top_to_bottom() {
        let p = layout_dock(48.0, 864.0, true, Contents { search: false, tasks: 2, ..ENDS }, BUTTON_W);
        assert_eq!(p.start, RectF { x: 0.0, y: 6.0, w: 48.0, h: 36.0 });
        assert_eq!((p.battery.map(|b| b.h), p.clock.map(|c| c.h), p.len), (Some(40.0), Some(40.0), 213.0));
    }

    #[test]
    fn no_battery_means_no_battery_cell() {
        assert!(layout_dock(48.0, 1536.0, false, Contents::default(), BUTTON_W).battery.is_none());
    }

    #[test]
    fn moved_parts_keep_their_sizes() {
        let p = layout_dock(48.0, 1536.0, false, Contents { search: false, tasks: 1, ..ENDS }, BUTTON_W);
        let m = p.moved(10.0, 2.0);
        assert_eq!(m.start, RectF { x: 16.0, y: 2.0, w: 36.0, h: 48.0 });
        assert_eq!((m.tasks[0].x, m.len), (52.0, p.len));
        assert_eq!((m.battery.map(|b| b.x), m.clock.map(|c| c.x)), (p.battery.map(|b| b.x + 10.0), p.clock.map(|c| c.x + 10.0)));
    }

    #[test]
    fn zero_tasks_still_place_the_start_button() {
        assert_eq!(layout_dock(48.0, 1536.0, false, ENDS, BUTTON_W).start.w, 36.0);
    }
}
