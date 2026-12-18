//! App: owns config, devices, the island visual, panels and the tray; reacts
//! to window messages and `AppEvent`s on the UI thread.
//!
//! The closed island (collapsed pill or slim line) is click-through: a 100 ms
//! poll watches the cursor and opens the island after it rests there for
//! `hover_delay_ms`. The open island takes mouse input normally.

use std::sync::mpsc::Receiver;

use windows::Foundation::Numerics::Vector2;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::Input::Ime::{GCS_COMPSTR, GCS_RESULTSTR, IME_COMPOSITION_STRING, ISC_SHOWUICOMPOSITIONWINDOW, ImmGetCompositionStringW, ImmGetContext, ImmReleaseContext};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VIRTUAL_KEY, VK_BACK, VK_LWIN};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, HWND_TOPMOST, IsWindowVisible, KillTimer, PostMessageW, RegisterWindowMessageW, SW_HIDE, SW_SHOWNOACTIVATE,
    SPI_SETDESKWALLPAPER, SW_SHOWNORMAL, SWP_NOACTIVATE, SetTimer, SetWindowPos, ShowWindow, WM_CAPTURECHANGED, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_SETTINGCHANGE, WM_LBUTTONDOWN,
    WM_LBUTTONUP,
    DefWindowProcW, WM_IME_COMPOSITION, WM_IME_ENDCOMPOSITION, WM_IME_SETCONTEXT, WM_IME_STARTCOMPOSITION,
    WM_CHAR, WM_CLIPBOARDUPDATE, WM_CLOSE, WM_HOTKEY, WM_KEYDOWN, WM_MOUSEMOVE, WM_SYSCHAR, WM_SYSKEYUP, WM_MOUSEWHEEL, WM_MOUSEHWHEEL, WM_RBUTTONUP, WM_TIMER,
};
use windows::core::{HSTRING, Result, w};

use crate::i18n::{tr, trf};
use crate::config::{self, Config, ConfigHolder, Dodge, FollowMode};
use crate::events::{
    AppEvent, EventSender, WM_APP_ANIM_DONE, WM_APP_EVENT, WM_APP_FOREGROUND, WM_APP_PICKER, WM_APP_PREVIEW, WM_APP_QUIT, WM_APP_SHOW, WM_APP_TRAY,
};
use crate::layout::{RectF, RectI, SizeClass, corner_radius, frame_rect, island_rect, island_size_dip};
use crate::log;
use crate::monitors::{self, MonitorInfo};

use crate::music::panel::MusicPanel;
use crate::panels::{Ctx, Panel, PanelId, panel_order};
use crate::popups::sources::{self, AudioWatch, BluetoothWatch, WifiWatch};
use crate::popups::volume_keys::{self, VolumeKeys};
use crate::setup::identity::Outcome;
use crate::popups::{self as popup, PopupKind, PopupQueue};
use crate::preview::{Preview, Signal};
use crate::presence::{HoverDwell, Presence, SmartPill, catch_zone, hover_zone, custom_presence, rest_size};
use crate::render::device::RenderDevice;
use crate::render::island::IslandVisual;
use crate::search::panel::SearchAction;
use crate::taskbar::{self, clock};
use crate::tools::{self, News, capture, picker::{self, Picked, Picker}};
use crate::ui::hit::{Action, HitRegion, drag_action, drag_out, hit_test};
use crate::ui::painter::{Align, Painter, TextCache, TextStyle, draw_on};
use crate::ui::tabs::{TAB_ROW_HEIGHT, TabSlide, TabWheel, draw_tabs, draw_update, step_tab};
use crate::ui::touch::{self, Lift, TouchDrag};
use crate::update::{self, Finished, Status};
use crate::window::tray::{Tray, TrayCommand};
use crate::window::hotkeys::{Hotkeys, JOBS, Job, Refused};
use crate::window::{foreground, overlay};

const TIMER_COLLAPSE: usize = 1;
const TIMER_POLL: usize = 2;
const TIMER_POPUP: usize = 3;
/// Twice a second while the open panel shows something that moves (seek bar, lyrics).
const TIMER_TICK: usize = 4;
/// Waits after a clipboard change before reading it, so the copying app
/// can finish writing (reading at once makes its write fail).
const TIMER_CLIP: usize = 5;
const CLIP_SETTLE_MS: u32 = 150;
/// Windows' volume popup can come a little after ours.
const OSD_AWAY_MS: u64 = 2500;
/// The idle island's clock moves on.
const TIMER_IDLE: usize = 6;
/// Now and then, with "Change every day" on: is there a new wallpaper?
const TIMER_DAILY: usize = 7;
/// The file preview follows the selection.
const TIMER_PREVIEW: usize = 8;
/// The island closes before a screenshot asked for in it.
const TIMER_SHOT: usize = 9;
const SHOT_WAIT_MS: u32 = 450;
const GLYPH_UPDATE: char = '\u{E896}';
const GLYPH_BELL_OFF: char = '\u{E7ED}';
/// Windows have settled after another one came to the front.
const TIMER_SETTLE: usize = 11;
const SETTLE_MS: u32 = 400;
/// A browser can finish going fullscreen late: look again a few times after
/// each window event, then rest.
const TIMER_RECHECK: usize = 12;
const RECHECK_MS: u32 = 500;
const RECHECK_LOOKS: u32 = 6;
/// Asks again for keys another program had.
const TIMER_KEYS: usize = 10;
/// A second look at the work area: Windows can finish moving it a little later.
const TIMER_AREA: usize = 13;
const TIMER_LYRICS: usize = 14;
const TIMER_REMINDERS: usize = 15;
const TIMER_LYRIC_REPEAT: usize = 16;
const TIMER_INDICATOR: usize = 17;
const HOVER_ALPHA: u8 = 0x1C;
/// A turn of the wheel is spread over frames, a frame every this long (ms).
/// The timer runs only while a turn is still being given out.
const TIMER_SCROLL: usize = 18;
const SCROLL_FRAME_MS: u32 = 16;
/// The pointer moving over a scrolling tab wakes its bar this often at most (ms).
const BAR_WAKE_MS: u64 = 500;
/// How much of what is left of a wheel turn each frame takes.
const SCROLL_EASE: f32 = 0.3;
/// Below this much of a notch (of 120) left, the rest goes at once.
const SCROLL_REST: f32 = 6.0;
const LYRIC_TRANSITION_MS: u64 = 180;
const LYRIC_RESIZE_MS: u64 = 240;
const AREA_AGAIN_MS: u32 = 400;
/// Room between a bar along the top and the island below it (DIP): more
/// than a dock grows under the pointer.
const BAR_CLEAR_DIP: f32 = 6.0;
/// How far below such a bar the closed island catches the pointer (DIP).
const BAR_CATCH_DIP: f32 = 30.0;
const DAILY_MS: u32 = 30 * 60_000;
/// The idle island while a timer runs.
const COUNTDOWN_MS: u32 = 1000;
/// The idle island's text (DIP), and the gap between time and day.
const IDLE_TEXT: f32 = 12.5;
const IDLE_GAP: f32 = 8.0;
/// Pointer travel (DIP) with the button down that turns a click into a drag.
const DRAG_START_DIP: f32 = 6.0;
/// Live activity on the closed island: art at the left, bars at the right (DIP).
const LIVE_ART: f32 = 22.0;
const LIVE_BARS_W: f32 = 19.5;
const LIVE_BARS_H: f32 = 14.0;
const LIVE_PAD: f32 = 7.0;
// The original spacing, used as the baseline for width compensation.
const LIVE_BASE_GAP: f32 = 8.0;
fn music_spacing(c: &config::CustomCfg) -> f32 { c.music_content_spacing.clamp(5,30) as f32 }
const WM_INPUT: u32 = 0x00FF;
const WM_POWERBROADCAST: u32 = 0x0218;
/// Cursor poll while the island is visible: hover dwell and monitor follow.
const POLL_MS: u32 = 100;
/// From Win32_UI_Controls; defined here to avoid pulling in that whole feature.
const WM_MOUSELEAVE: u32 = 0x02A3;
/// One wheel notch: a finger's swipe turns the tabs by this much.
const WHEEL_NOTCH: i32 = 120;
/// Content fades in during the shape transition, without waiting for a spring completion.
const FADE_IN_MS: i64 = 160;
const FADE_IN_DELAY_MS: i64 = 90;

pub struct App {
    pub cfg: ConfigHolder,
    config_text: String,
    tx: EventSender,
    rx: Receiver<AppEvent>,
    dev: RenderDevice,
    visual: IslandVisual,
    /// The music's colour the island is tinted with, while it plays.
    tinted: Option<crate::config::Rgba>,
    /// Whether the island is solid now (see `solid_closed`).
    solid_now: bool,
    text: TextCache,
    monitor: MonitorInfo,
    monitor_count: usize,
    size: SizeClass,
    presence: Presence,
    dwell: HoverDwell,
    smart: SmartPill,
    smart_region: bool,
    smart_open_press: bool,
    lyric_repeat: Option<(i32, Option<(String,String)>)>,
    lyric_measure: std::cell::RefCell<Option<(String,f32)>>,
    lyric_line: Option<String>,
    lyric_changed_at: u64,
    lyric_resize: Option<LyricResize>,
    lyric_timer_ms: u32,
    notification_layout: std::cell::RefCell<Option<(PopupKind, f32, popup::NotificationLayout)>>,
    shown_popup: Option<PopupKind>,
    indicator_since: Option<u64>,
    indicator_timer: bool,
    /// Where the window currently is (physical px).
    window_rect: RectI,
    /// Where the island is heading (physical px).
    target_rect: RectI,
    /// Where the island may sit: the screen less any bar along its top.
    area: RectI,
    /// The strip Windows keeps free for the island, when it does (#28).
    reserved: Option<RectI>,
    paused: bool,
    polling: bool,
    tracking_leave: bool,
    collapse_pending: bool,
    panels: Vec<Box<dyn Panel>>,
    active: usize,
    hits: Vec<HitRegion>,
    /// What the pointer is over in the open island, lit by the compositor.
    hover: crate::ui::hover::Hover,
    /// Wheel turns not yet given to the tab, and what was left of the last
    /// whole step: a turn is spread over some frames.
    wheel_pending: f32,
    wheel_carry: f32,
    /// How the open tab scrolls, from its last drawing, and where its bar is.
    scroll: Option<crate::ui::scroll::ScrollInfo>,
    /// The bar being dragged: how far into the thumb it was taken.
    bar_drag: Option<f32>,
    bar_shown: Option<RectF>,
    /// When the bar last woke (ms): moving over the tab wakes it at most this often.
    bar_woke: u64,
    /// The seek bar being dragged (DIP rect), while the button is down.
    /// A slider or seek bar being dragged: its rect and its action.
    dragging: Option<(RectF, Action)>,
    /// Looks left before the re-check timer stops.
    recheck_looks: u32,
    /// A tab pressed in the top row: which, where, and whether it has moved.
    tab_drag: Option<(PanelId, f32, bool)>,
    /// Something that can be dragged out is pressed (DIP point): moving
    /// 6 DIP does this.
    press: Option<(f32, f32, Action)>,
    /// The wheel over the tabs (or sideways) going from tab to tab.
    tab_wheel: TabWheel,
    tab_slide: TabSlide,
    /// A finger on the open island, from touch-down to lift.
    touch: Option<TouchDrag>,
    /// The active panel follows the pointer until the button is up.
    pressed_in: bool,
    /// The first half of a character that comes in two.
    half_char: Option<u16>,
    /// What a keyboard that composes (Vietnamese Telex, Chinese, Japanese) is
    /// still putting together, as typed into the field so far.
    ime_typed: String,
    popups: PopupQueue,
    /// Popups that wait until the island can show them.
    waiting: Vec<PopupKind>,
    audio: Option<AudioWatch>,
    bluetooth: Option<BluetoothWatch>,
    /// Wi-Fi networks joined and left, while their popup is on (#74).
    wifi: Option<WifiWatch>,
    /// Holds the volume keys so only the notch shows the volume popup.
    volume_keys: Option<VolumeKeys>,
    /// Opened from the dock: stays open until this tick (ms) or until the
    /// pointer arrives, as it starts far from the island.
    held_until: Option<u64>,
    brightness: Option<windows::Win32::System::Power::HPOWERNOTIFY>,
    /// The first brightness broadcast after registering is the current value.
    brightness_primed: bool,
    caps_registered: bool,
    hotkeys: Hotkeys,
    refused: Refused,
    preview: Option<Preview>,
    picker: Option<Picker>,
    /// The screenshot waiting for the island to close is of the whole screen.
    shot_whole: bool,
    /// The wallpaper section a new picture comes from every day.
    daily_from: Option<crate::wallpaper::sources::Section>,
    /// The calendar was opened for want of music, not picked.
    stood_in: bool,
    tray: Tray,
    taskbar_created: u32,
    /// Single-instance mutex; released early on Restart.
    mutex: HANDLE,
}

#[derive(Clone,Copy)]
struct LyricResize { from:i32, to:i32, started:u64 }
impl LyricResize {
    fn width(self, now:u64)->i32 {
        let t=(now.saturating_sub(self.started) as f32/LYRIC_RESIZE_MS as f32).clamp(0.0,1.0);
        // Time-based ease-in-out, independent of how many events arrive.
        let ease=t*t*(3.0-2.0*t);
        (self.from as f32+(self.to-self.from) as f32*ease).round() as i32
    }
}
fn lyric_marquee_offset(travel:f32,age:u64)->f32{
    ((age.saturating_sub(350))as f32*0.045).min(travel.max(0.0))
}
#[cfg(test)]
#[test]
fn adaptive_lyric_width_converges_without_overshoot(){
    for (start,target) in [(240,780),(780,240),(300,301)]{
        let motion=LyricResize{from:start,to:target,started:1000};
        let mut prev=start;
        for t in 0..=LYRIC_RESIZE_MS {
            let w=motion.width(1000+t);
            assert!((start.min(target)..=start.max(target)).contains(&w));
            assert!(if target>=start {w>=prev} else {w<=prev});
            prev=w;
        }
        assert_eq!(motion.width(1000+LYRIC_RESIZE_MS),target);
        assert_eq!(motion.width(1000+LYRIC_RESIZE_MS+100),target);
    }
    assert_eq!(lyric_marquee_offset(100.0,349),0.0);
    assert!(lyric_marquee_offset(100.0,1000)>0.0);
    assert_eq!(lyric_marquee_offset(100.0,10_000),100.0);
}

/// Corner radius (px), whether the top is flush with the screen edge, and
/// shoulder width (px) for a state.
/// Whether an event that changed the panels needs the island redrawn. The slim
/// line only shows the music colour, so it redraws just when that changes.
fn needs_redraw(size: SizeClass, changed: bool, before: Option<crate::config::Rgba>, after: Option<crate::config::Rgba>) -> bool {
    changed && (size != SizeClass::Slim || before != after)
}

fn shape_of(island: &crate::config::IslandCfg, size: SizeClass, scale: f32) -> (f32, Option<crate::render::shoulder::Edge>, f32) {
    let hang = island.shape == crate::config::Shape::Hanging || size == SizeClass::Slim;
    let edge = hang.then_some(crate::render::shoulder::Edge::Top);
    (corner_radius(island, size, scale), edge, crate::layout::shoulder_dip(island, size) * scale)
}

/// The unread count on the closed island (#73): small, in the accent colour.
const STRIP_BADGE_H: f32 = 13.0;
const STRIP_BADGE_TEXT: f32 = 8.5;
/// Dark text on the accent, as on the island's accent buttons.
const STRIP_BADGE_INK: crate::config::Rgba = crate::config::Rgba(0x10, 0x10, 0x12, 0xFF);

/// A badge whose text is `text_w` wide, from `x`, centred on the line at `mid`.
fn strip_badge_rect(x: f32, mid: f32, text_w: f32) -> RectF {
    let w = (text_w + 6.0).max(STRIP_BADGE_H);
    RectF { x, y: mid - STRIP_BADGE_H / 2.0, w, h: STRIP_BADGE_H }
}

fn strip_badge_style() -> TextStyle {
    TextStyle { size: STRIP_BADGE_TEXT, weight: 700, color: STRIP_BADGE_INK, align: Align::Center, ..TextStyle::default() }
}

#[derive(Clone, Copy)]
struct IndicatorLook {
    style: config::IndicatorStyle,
    color: config::Rgba,
    size: f32,
    alpha: f32,
}
impl IndicatorLook {
    fn new(c: &config::CustomCfg, accent: config::Rgba, age: u64) -> Self {
        let style = if c.notification_indicator { c.indicator_style } else { config::IndicatorStyle::Hidden };
        let duration = c.indicator_duration.clamp(0.5, 5.0) * 1000.0;
        let t = age as f32 / duration;
        let alpha = match c.indicator_animation {
            config::IndicatorAnimation::Static => 1.0,
            config::IndicatorAnimation::Fade => { let x = t.clamp(0.0,1.0); x*x*(3.0-2.0*x) },
            config::IndicatorAnimation::Breathing => 0.4 + 0.6 * (0.5 + 0.5*(t.fract()*std::f32::consts::TAU).cos()),
        };
        Self { style, color: c.indicator_color.resolve(accent, c.indicator_custom_color), size: c.indicator_size.clamp(3,12) as f32, alpha }
    }
    fn visible(self, ind: &crate::panels::StripIndicator) -> bool {
        ind.badge.is_none() || self.style != config::IndicatorStyle::Hidden
    }
    fn ink(self, color: config::Rgba, opacity: f32) -> config::Rgba {
        config::Rgba(color.0,color.1,color.2,(color.3 as f32*self.alpha*opacity).round() as u8)
    }
    fn badge_style(self) -> TextStyle {
        TextStyle { size: (self.size+2.5).clamp(6.0,14.5), ..strip_badge_style() }
    }
}
fn indicator_width(p: &mut Painter, ind: &crate::panels::StripIndicator, glyph_w: f32, look: IndicatorLook) -> f32 {
    use config::IndicatorStyle::*;
    match (&ind.badge,look.style) {
        (None,_) => glyph_w,
        (_,Hidden|Glow) => 0.0,
        (_,Dot) => look.size+4.0,
        (Some(n),Count|Outline) => (p.text_width(n,&look.badge_style()).ceil()+6.0).max(look.size+7.0),
    }
}
fn draw_indicator(p: &mut Painter, ind: &crate::panels::StripIndicator, slot: RectF, size: f32, look: IndicatorLook) {
    use config::IndicatorStyle::*;
    let Some(n) = &ind.badge else { p.icon(ind.glyph,slot,size,ind.color); return };
    let color=look.ink(look.color,1.0);
    let mid=slot.y+slot.h/2.0;
    match look.style {
        Hidden|Glow => {},
        Dot => {
            let d=look.size.min(slot.h);
            p.round_rect(RectF{x:slot.x+(slot.w-d)/2.0,y:mid-d/2.0,w:d,h:d},d/2.0,color);
        }
        Count|Outline => {
            let mut st=look.badge_style();
            let h=(look.size+7.0).min(slot.h);
            let w=indicator_width(p,ind,slot.w,look);
            let r=RectF{x:slot.x+(slot.w-w)/2.0,y:mid-h/2.0,w,h};
            if look.style==Count {
                p.round_rect(r,h/2.0,color);
                st.color=look.ink(STRIP_BADGE_INK,1.0);
            } else {
                p.round_rect_stroke(r,h/2.0,0.9,color);
                st.color=color;
            }
            p.text(n,r,&st);
        }
    }
}
fn draw_indicator_glow(p: &mut Painter, area: RectF, look: IndicatorLook) {
    let w=(look.size*6.0).min(area.w*0.65);
    for (extra,h,opacity) in [(10.0,5.0,0.10),(5.0,3.5,0.22),(0.0,1.5,0.9)] {
        let width=(w+extra).min(area.w);
        p.round_rect(RectF{x:area.x+(area.w-width)/2.0,y:area.y+area.h-h-1.0,w:width,h},h/2.0,look.ink(look.color,opacity));
    }
}

/// The closed island with nothing going on: the time, the day (or what is
/// left of a running timer), and a dot for unread notifications.
fn draw_idle(p: &mut Painter, area: RectF, theme: &crate::config::Theme, dot: Option<crate::panels::StripIndicator>, countdown: Option<String>, look: IndicatorLook) {
    let time = clock::clock_text().0;
    let soft_color = if countdown.is_some() { theme.accent } else { theme.subtext };
    let day = countdown.unwrap_or_else(clock::day_text);
    let bold = TextStyle { size: IDLE_TEXT, weight: 600, color: theme.text, ..TextStyle::default() };
    let soft = TextStyle { size: IDLE_TEXT, color: soft_color, ..TextStyle::default() };
    let (tw, dw) = (p.text_width(&time, &bold).ceil() + 1.0, p.text_width(&day, &soft).ceil() + 1.0);
    let mark = match &dot {
        Some(d) if d.badge.is_some() && look.style == config::IndicatorStyle::Glow => 0.0,
        Some(d) => indicator_width(p, d, 12.0, look) + 2.0,
        None => 0.0,
    };
    let x = area.x + ((area.w - tw - IDLE_GAP - dw - mark) / 2.0).max(8.0);
    p.text(&time, RectF { x, y: area.y, w: tw, h: area.h }, &bold);
    p.text(&day, RectF { x: x + tw + IDLE_GAP, y: area.y, w: dw, h: area.h }, &soft);
    if let Some(d) = dot {
        draw_indicator(p, &d, RectF { x: x + tw + IDLE_GAP + dw + 2.0, y: area.y, w: mark - 2.0, h: area.h }, 9.0, look);
        if d.badge.is_some() && look.style == config::IndicatorStyle::Glow { draw_indicator_glow(p,area,look); }
    }
}

fn make_panel(id: PanelId, tx: &EventSender) -> Box<dyn Panel> {
    match id {
        PanelId::Music => Box::new(MusicPanel::new(tx.clone())),
        PanelId::Ai => Box::new(crate::ai::panel::AiPanel::default()),
        PanelId::Calendar => Box::new(crate::calendar::panel::CalendarPanel::new(tx)),
        PanelId::Notes => Box::new(crate::notes::panel::NotesPanel::new()),
        PanelId::Shelf => Box::new(crate::shelf::panel::ShelfPanel::new()),
        PanelId::ScreenTime => Box::new(crate::screentime::panel::TimePanel::new()),
        PanelId::Widgets => Box::new(crate::widgets::panel::WidgetsPanel::new()),
        PanelId::Wallpapers => Box::new(crate::wallpaper::panel::WallPanel::new()),
        PanelId::Search => Box::new(crate::search::panel::SearchPanel::new()),
        PanelId::Tools => Box::new(tools::panel::ToolsPanel::new()),
        PanelId::TaskMgr => Box::new(crate::taskmgr::panel::TaskPanel::new()),
        PanelId::Clipboard => Box::new(crate::clipboard::panel::ClipPanel::new()),
        PanelId::Notifications => Box::new(crate::notifications::panel::NotifPanel::new(tx)),
        PanelId::Controls => Box::new(crate::controls::panel::ControlsPanel::new()),
        PanelId::Reminders => Box::new(crate::reminders::ReminderPanel::default()),
    }
}

/// The tab the island opens on: a notification's own while one shows.
fn tab_on_open(popup: Option<&PopupKind>, ids: &[PanelId], active: usize) -> usize {
    match popup {
        Some(PopupKind::Notification { .. }) => ids.iter().position(|i| *i == PanelId::Notifications).unwrap_or(active),
        _ => active,
    }
}

/// The app a click on `popup` opens: a notification's, when known.
fn app_of_popup(popup: Option<&PopupKind>) -> Option<&str> {
    match popup {
        Some(PopupKind::Notification { aumid, .. }) if !aumid.is_empty() => Some(aumid),
        _ => None,
    }
}

fn panel_ids(cfg: &Config) -> Vec<PanelId> {
    // The dock's battery opens Windows' quick settings instead.
    let windows_quick = cfg.taskbar.enabled && cfg.taskbar.battery == crate::config::BatteryOpens::Windows;
    let order: Vec<PanelId> = panel_order(&cfg.panels).into_iter().filter(|id| !(windows_quick && *id == PanelId::Controls)).collect();
    if order.is_empty() { vec![PanelId::Music] } else { order }
}

/// Whether the tray icon shows: the setting, or the dock is off. With the
/// dock off there is no other menu, so the icon is the way to Settings,
/// Pause, Restart and Quit. A preview dock counts as on: its menu is there.
/// Without it, a right-click on the island (or the dock) has its menu.
fn tray_visible(cfg: &Config) -> bool {
    cfg.general.show_tray_icon
}

/// Builds panels in config order, reusing existing ones (they keep their
/// state and background services).
fn arrange_panels(ids: &[PanelId], mut old: Vec<Box<dyn Panel>>, tx: &EventSender) -> Vec<Box<dyn Panel>> {
    ids.iter()
        .map(|id| match old.iter().position(|p| p.id() == *id) {
            Some(i) => old.swap_remove(i),
            None => make_panel(*id, tx),
        })
        .collect()
}

fn read_config_text() -> String {
    std::fs::read_to_string(config::config_path()).unwrap_or_default()
}

impl App {
    pub fn new(cfg: Config, tx: EventSender, rx: Receiver<AppEvent>, mutex: HANDLE) -> Result<Self> {
        let hwnd = tx.hwnd();
        let dev = RenderDevice::new()?;
        let mut visual = IslandVisual::new(&dev, hwnd)?;
        visual.content_from_island();
        visual.set_theme(cfg.active_theme())?;
        let monitor = choose_monitor(&cfg).unwrap_or(MonitorInfo {
            id: String::new(),
            rect: RectI { left: 0, top: 0, right: 1920, bottom: 1080 },
            scale: 1.0,
            primary: true,
        });
        let tray = Tray::add(hwnd, tray_visible(&cfg));
        let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        crate::calendar::feeds::set_notes(cfg.calendar.notes);
        crate::music::session::set_music_only(cfg.custom.music_only);
        crate::music::session::set_player(&cfg.music.player);
        let panels = arrange_panels(&panel_ids(&cfg), Vec::new(), &tx);
        config::watch::spawn(config::data_dir(), tx.clone());
        let mut app = App {
            cfg: ConfigHolder { current: cfg },
            config_text: read_config_text(),
            tx,
            rx,
            dev,
            visual,
            tinted: None,
            solid_now: false,
            text: TextCache::default(),
            monitor,
            monitor_count: monitors::enumerate().len(),
            size: SizeClass::Collapsed,
            presence: Presence::Normal,
            dwell: HoverDwell::default(),
            smart: SmartPill::default(),
            smart_region: false,
            smart_open_press: false,
            lyric_repeat: None,
            lyric_measure: std::cell::RefCell::new(None),
            lyric_line: None,
            lyric_changed_at: 0,
            lyric_resize: None,
            lyric_timer_ms: 0,
            notification_layout: std::cell::RefCell::new(None),
            shown_popup: None,
            indicator_since: None,
            indicator_timer: false,
            window_rect: RectI::default(),
            target_rect: RectI::default(),
            area: RectI::default(),
            reserved: None,
            paused: false,
            polling: false,
            tracking_leave: false,
            collapse_pending: false,
            panels,
            active: 0,
            hits: Vec::new(),
            hover: Default::default(),
            wheel_pending: 0.0,
            wheel_carry: 0.0,
            scroll: None,
            bar_drag: None,
            bar_shown: None,
            bar_woke: 0,
            dragging: None,
            recheck_looks: 0,
            tab_drag: None,
            press: None,
            tab_wheel: TabWheel::default(),
            tab_slide: TabSlide::default(),
            touch: None,
            pressed_in: false,
            half_char: None,
            ime_typed: String::new(),
            popups: PopupQueue::default(),
            waiting: Vec::new(),
            audio: None,
            bluetooth: None,
            wifi: None,
            volume_keys: None,
            held_until: None,
            brightness: None,
            brightness_primed: false,
            caps_registered: false,
            hotkeys: Hotkeys::default(),
            refused: Refused::default(),
            preview: None,
            picker: None,
            shot_whole: false,
            daily_from: None,
            stood_in: false,
            tray,
            taskbar_created,
            mutex,
        };
        app.resize_content()?;
        overlay::set_click_through(hwnd, true);
        taskbar::sync(&app.cfg.current, &app.dev, &app.tx);
        app.update_foreground_watch();
        app.presence = app.compute_presence();
        app.place(app.rest_size(), false)?;
        app.redraw();
        app.apply_visibility();
        app.update_sources();
        popup::osd::watch();
        app.tell_tabs();
        crate::shelf::drop::accept(hwnd, app.tx.clone());
        if let Err(e) = crate::clipboard::watch::listen(hwnd) {
            log::debug(&format!("clipboard listener failed: {e}"));
        }
        app.apply_autostart();
        unsafe { SetTimer(Some(hwnd), TIMER_REMINDERS, 1000, None); }
        app.look_at_wallpaper(false);
        match update::finish() {
            Some(Finished::New) => app.note(GLYPH_UPDATE, tr("Updated"), &trf("This is PixelPerch {}", &[&env!("CARGO_PKG_VERSION")])),
            Some(Finished::Not) => app.push_popup(PopupKind::Error(tr("The update couldn't be put in place. Nothing has changed.").into())),
            None => {}
        }
        Ok(app)
    }

    /// Starts/stops popup sources to match `popups.*` flags.
    fn update_sources(&mut self) {
        let p = self.cfg.current.popups.clone();
        let hwnd = self.hwnd();
        let t = &self.cfg.current.taskbar;
        if p.volume || p.mic || (t.enabled && t.mic) {
            if self.audio.is_none() {
                self.audio = AudioWatch::new(self.tx.clone())
                    .inspect_err(|e| log::debug(&format!("audio watch failed: {e}")))
                    .ok();
            }
        } else {
            self.audio = None;
        }
        if p.caps_lock != self.caps_registered {
            if p.caps_lock {
                self.caps_registered = sources::register_caps_lock(hwnd).is_ok();
            } else {
                sources::unregister_caps_lock();
                self.caps_registered = false;
            }
        }
        if p.brightness && self.brightness.is_none() {
            self.brightness_primed = false;
            self.brightness = sources::register_brightness(hwnd);
        } else if !p.brightness {
            if let Some(h) = self.brightness.take() {
                sources::unregister_brightness(h);
            }
        }
        if p.bluetooth || p.bluetooth_gone {
            if self.bluetooth.is_none() {
                self.bluetooth = BluetoothWatch::new(self.tx.clone())
                    .inspect_err(|e| log::debug(&format!("bluetooth watch failed: {e}")))
                    .ok();
            }
        } else {
            self.bluetooth = None;
        }
        if p.wifi {
            if self.wifi.is_none() {
                self.wifi = WifiWatch::new(self.tx.clone()).inspect_err(|e| log::debug(&format!("wifi watch failed: {e}"))).ok();
            }
        } else {
            self.wifi = None;
        }
        if p.volume {
            if self.volume_keys.is_none() {
                self.volume_keys = VolumeKeys::start().inspect_err(|e| log::debug(e)).ok();
            }
        } else {
            self.volume_keys = None;
        }
        self.update_volume_keys();
        self.update_daily();
        update::sync(self.cfg.current.general.updates, &self.tx);
        self.update_hotkeys();
        if !self.cfg.current.preview.enabled {
            self.preview = None;
        } else if self.preview.is_none() {
            self.preview = Some(Preview::start(self.tx.clone(), TIMER_PREVIEW));
        }
    }

    /// Asks Windows for the keys in the settings.
    fn update_hotkeys(&mut self) {
        let hwnd = self.hwnd();
        let mut refused = Vec::new();
        for job in JOBS {
            let has = |id| self.panels.iter().any(|p| p.id() == id);
            let key = match job {
                Job::Search if has(PanelId::Search) => self.cfg.current.search.key,
                Job::Screenshot if has(PanelId::Tools) => self.cfg.current.screenshots.key,
                _ => Default::default(),
            };
            if !self.hotkeys.set(hwnd, job, key) {
                refused.push(key);
            }
        }
        for key in self.refused.note(&refused) {
            self.push_popup(PopupKind::Error(trf("{} is taken by another app. Pick other keys in Settings, Tabs.", &[&key])));
        }
        unsafe {
            match self.refused.wait() {
                Some(ms) => {
                    SetTimer(Some(hwnd), TIMER_KEYS, ms, None);
                }
                None => {
                    let _ = KillTimer(Some(hwnd), TIMER_KEYS);
                }
            }
        }
    }

    /// The search key: opens the Search tab ready to type, or closes it.
    fn toggle_search(&mut self) {
        let Some(idx) = self.panels.iter().position(|p| p.id() == PanelId::Search) else { return };
        if self.size == SizeClass::Expanded && self.active == idx && self.panels[idx].holds_open() {
            self.collapse();
            return;
        }
        if self.show_tab(PanelId::Search) {
            self.panel_action(&Action::Search(SearchAction::Focus));
        }
    }

    /// The screenshot key, or the Tools tab once the island has closed.
    fn take_shot(&mut self, whole: bool) {
        // Pressed again: never mind.
        if self.picker.take().is_some() {
            return;
        }
        let at = if whole { self.monitor.rect } else { capture::whole() };
        let grabbed = capture::grab(at).and_then(|shot| {
            if whole {
                capture::save(shot, self.tx.clone());
            } else {
                self.picker = Some(Picker::open(shot, self.hwnd(), &self.dev, &self.text, self.cfg.current.active_theme())?);
            }
            Ok(())
        });
        if let Err(e) = grabbed {
            log::debug(&format!("screenshot failed: {e}"));
            self.note(tools::panel::GLYPH_TROUBLE, tr("No screenshot"), tr("Windows didn't allow it just now"));
        }
    }

    fn on_picker(&mut self, s: picker::Signal, lparam: LPARAM) {
        let Some(p) = &mut self.picker else { return };
        let Some(end) = p.on_signal(s, lparam, &self.dev, &self.text, self.cfg.current.active_theme()) else { return };
        self.picker = None;
        if let Picked::Part(shot) = end {
            capture::save(shot, self.tx.clone());
        }
    }

    fn note(&mut self, glyph: char, title: &str, detail: &str) {
        self.push_popup(PopupKind::Note { glyph, title: title.into(), detail: detail.into() });
    }

    /// News for the Tools tab: what the island itself does about it.
    fn on_tool(&mut self, n: &News) {
        match n {
            News::DragIn => {
                self.select_tab(PanelId::Tools);
            }
            News::Files(_) => {
                if self.show_tab(PanelId::Tools) {
                    self.held_until = Some(Self::now_ms() + DOCK_HOLD_MS);
                }
            }
            News::Shot(Ok(s)) => {
                use crate::clipboard::watch::{Payload, write};
                let copied = self.cfg.current.screenshots.copy
                    && write(self.hwnd(), Payload::Image { png: &s.png, dib: &s.dib }).inspect_err(|e| log::debug(&format!("screenshot copy failed: {e}"))).is_ok();
                let detail = if copied { tr("Copied, and kept in the Tools tab") } else { tr("Kept in the Tools tab") };
                self.note(tools::panel::GLYPH_SHOT, tr("Screenshot taken"), detail);
            }
            News::Shot(Err(e)) => {
                log::debug(&format!("screenshot not kept: {e}"));
                self.note(tools::panel::GLYPH_TROUBLE, tr("No screenshot"), tr("It couldn't be saved"));
            }
            News::Shots(_) | News::Progress { .. } | News::Converted { .. } => {}
        }
    }

    /// Files dragged over the island: the shelf shows where to drop them.
    fn on_shelf(&mut self, n: &crate::shelf::News) {
        use crate::shelf::News;
        let (News::Over { x, y, .. } | News::Dropped { x, y, .. }) = n else { return };
        if !self.show_tab(PanelId::Shelf) {
            return;
        }
        if matches!(n, News::Dropped { .. }) {
            self.held_until = Some(Self::now_ms() + DOCK_HOLD_MS);
        }
        let s = self.monitor.scale;
        let (x, y) = ((x - self.target_rect.left) as f32 / s, (y - self.target_rect.top) as f32 / s);
        self.with_active(|p, _| p.on_hover(x, y));
    }

    /// Opens the island on a tab; false when it can't open now.
    fn show_tab(&mut self, id: PanelId) -> bool {
        if self.size == SizeClass::Expanded {
            self.select_tab(id);
        } else if let Some(idx) = self.panels.iter().position(|p| p.id() == id) {
            // Straight onto the tab (expanding opens it).
            self.active = idx;
            self.stood_in = false;
            self.expand();
        }
        self.size == SizeClass::Expanded && self.panels[self.active].id() == id
    }

    /// Looks for the picture of the day now and then while that is on.
    fn update_daily(&mut self) {
        let from = self.cfg.current.wallpapers.section();
        if from == self.daily_from {
            return;
        }
        self.daily_from = from;
        unsafe {
            if from.is_some() {
                SetTimer(Some(self.hwnd()), TIMER_DAILY, DAILY_MS, None);
                self.tx.send(AppEvent::DailyWallpaper);
            } else {
                let _ = KillTimer(Some(self.hwnd()), TIMER_DAILY);
            }
        }
    }

    /// The volume keys are ours exactly while the notch would show their
    /// popup; otherwise Windows handles them and shows its own.
    fn update_volume_keys(&self) {
        let shows = self.cfg.current.popups.volume
            && !self.paused
            && self.presence != Presence::Hidden
            && self.size != SizeClass::Expanded;
        volume_keys::set_taking(shows && self.volume_keys.is_some());
    }

    fn now_ms() -> u64 {
        unsafe { GetTickCount64() }
    }

    // The reminder clock also catches lost fullscreen events and expired
    // popup timers. No periodic repaint of an otherwise healthy island.
    fn recover_island(&mut self) {
        if self.paused { return; }
        if self.presence == Presence::Hidden || self.presence == Presence::Slim || self.presence == Presence::Smart {
            self.on_foreground();
        }
        if self.presence == Presence::Hidden { return; }
        let now = Self::now_ms();
        if self.size.is_popup() {
            let current = self.popups.current(now).cloned();
            let needs_sync = current.as_ref().is_none_or(|k|
                self.size != k.size() || self.target_rect != self.popup_target(k.size(), Some(k)));
            if needs_sync { self.show_current_popup(); }
        }
        // Never retain the thin line clipping region after returning to a pill.
        if self.smart_region && !self.smart_clickable(){
            self.clear_smart_region();
            if self.size==SizeClass::Expanded {overlay::set_click_through(self.hwnd(), false);}
            else if self.size.is_popup(){self.show_current_popup();}
            else {self.restore_closed(false);}
        }
        // A stale timer may have reset Smart Pill without moving its shape.
        if self.rest_changed() {
            if self.adaptive_lyrics() && self.size==SizeClass::Collapsed && self.rest_size()==SizeClass::Collapsed{self.refresh_rest();}
            else{self.restore_closed(false);}
        }
        self.arm_smart_line();
        if !unsafe { IsWindowVisible(self.hwnd()) }.as_bool() {
            log::debug("island recovery: visible state but window hidden");
            self.apply_visibility();
            if self.size.is_popup() { self.show_current_popup(); }
            else if self.size != SizeClass::Expanded { self.restore_closed(false); }
        }
    }

    fn tick_reminders(&mut self) {
        self.recover_island();
        let due = crate::reminders::has_due();
        let screen = self.monitor.rect;
        let full = due && foreground::screen_state(&foreground::app_windows(screen), screen).0;
        let enabled = !self.paused && self.presence != Presence::Hidden && !full;
        let current = self.popups.current(Self::now_ms()).cloned();
        if let Some(PopupKind::SmartReminder { id, .. }) = current.as_ref() {
            if !enabled || !crate::reminders::is_due(*id) {
                self.popups.dismiss_smart(*id, Self::now_ms());
                if self.presence != Presence::Hidden && self.size != SizeClass::Expanded { self.show_current_popup(); }
            }
        }
        let can_show = enabled && self.size != SizeClass::Expanded && self.popups.current(Self::now_ms()).is_none();
        if let Some(k) = crate::reminders::tick(enabled, can_show) { self.push_popup(k); }
        if self.size == SizeClass::Expanded && self.panels[self.active].id() == PanelId::Reminders { self.redraw(); }
    }

    /// Queues a popup and shows it unless the island is open, hidden or paused.
    fn push_popup(&mut self, k: PopupKind) {
        if self.paused || self.presence == Presence::Hidden || self.size == SizeClass::Expanded {
            if k.can_wait() {
                self.waiting.push(k);
            }
            return;
        }
        let dur = self.cfg.current.popups.duration_ms as u64;
        if k.doubles_windows() {
            popup::osd::keep_away(dur.max(OSD_AWAY_MS));
        }
        self.popups.push(k, Self::now_ms(), dur);
        self.show_current_popup();
    }

    /// The island can be seen again, closed: what has waited for that.
    fn show_waiting(&mut self) {
        for k in std::mem::take(&mut self.waiting) {
            self.push_popup(k);
        }
    }

    /// Shows the current popup (growing into popup size if needed) or, when
    /// none is left, returns to the closed island (or opens it if hovered).
    fn show_current_popup(&mut self) {
        let now = Self::now_ms();
        let current = self.popups.current(now).cloned();
        // A queued WM_TIMER may arrive after collapse or a click has already
        // closed the popup. Never reset the live smart line for that message.
        if current.is_none() && !self.size.is_popup() {
            unsafe { let _ = KillTimer(Some(self.hwnd()), TIMER_POPUP); }
            return;
        }
        if self.paused || self.presence == Presence::Hidden {
            // Keep the queue; its clock continues while hidden. Do not move
            // or fade the window until it is visible again.
            if current.is_none() {
                unsafe { let _ = KillTimer(Some(self.hwnd()), TIMER_POPUP); }
            }
            return;
        }
        self.tab_slide = TabSlide::default();
        self.clear_smart_region();
        self.smart.reset();
        // A notification can be clicked to open its app; the rest let
        // clicks through to what is under them.
        let clickable = app_of_popup(current.as_ref()).is_some() || matches!(current.as_ref(), Some(PopupKind::SmartReminder { actions:true, .. }));
        let showing = current.as_ref().map(PopupKind::size);
        if self.size != SizeClass::Expanded {
            overlay::set_click_through(self.hwnd(), !clickable);
        }
        let Some(size) = showing else {
            self.shown_popup=None;
            unsafe {
                let _ = KillTimer(Some(self.hwnd()), TIMER_POPUP);
            }
            if self.size.is_popup() {
                if self.cursor_inside() && !crate::reminders::passive_active() {
                    self.expand();
                } else {
                    self.close_popup();
                }
            }
            return;
        };
        let target = self.popup_target(size, current.as_ref());
        let new_notice=matches!(current.as_ref(),Some(PopupKind::Notification{..}))
            && self.shown_popup.as_ref()!=current.as_ref();
        self.shown_popup=current.clone();
        if self.size != size || self.target_rect != target {
            let _ = self.visual.set_content_opacity(0.0);
            let _ = self.visual.set_bars(None);
            if let Err(e) = self.place(size, true) {
                log::debug(&format!("popup place failed: {e}; retrying without animation"));
                if let Err(e) = self.place(size, false) {
                    log::debug(&format!("popup retry failed: {e}"));
                    let _ = self.visual.set_content_opacity(1.0);
                    unsafe { SetTimer(Some(self.hwnd()), TIMER_POPUP, 1000, None); }
                    return;
                }
            }
            // Popup content must start at the new origin even when shrinking.
            let _ = self.visual.settle_content();
            self.redraw();
            if self.visual.fade_content(1.0, FADE_IN_MS, FADE_IN_DELAY_MS).is_err() {
                let _ = self.visual.set_content_opacity(1.0);
            }
        } else {
            // A new notification of the same dimensions still gets a brief
            // content fade, but an event for the same popup never restarts it.
            if new_notice { let _=self.visual.set_content_opacity(0.0); }
            self.redraw();
            if new_notice && self.visual.fade_content(1.0, 130, 0).is_err() {
                let _=self.visual.set_content_opacity(1.0);
            }
        }
        self.update_bars();
        if let Some(deadline) = self.popups.deadline() {
            let wait = deadline.saturating_sub(now).max(1) as u32;
            unsafe {
                SetTimer(Some(self.hwnd()), TIMER_POPUP, wait, None);
            }
        }
    }

    /// Back to the closed island from a popup.
    fn close_popup(&mut self) {
        self.restore_closed(true);
    }

    /// Prepare the new content at its target origin as soon as the shape
    /// starts moving. A slow, interrupted or non-animated spring must never
    /// leave a visible pill with its content faded out.
    fn restore_closed(&mut self, animate: bool) {
        self.shown_popup=None;
        // Restoring from the clipped Smart Pill line must settle the geometry
        // synchronously; an interrupted spring can leave the pill invisible.
        // Settle Smart Pill's closed geometry and input region together.
        let animate = animate && self.presence != Presence::Smart;
        let _ = self.visual.set_bars(None);
        let _ = self.visual.set_content_opacity(0.0);
        if let Err(e) = self.place(self.rest_size(), animate) {
            log::debug(&format!("closed island place failed: {e}; retrying without animation"));
            if let Err(e) = self.place(self.rest_size(), false) {
                log::debug(&format!("closed island retry failed: {e}"));
            }
        }
        // A popup or an expanded panel may previously have taken input.
        if !self.smart_clickable() { overlay::set_click_through(self.hwnd(), true); } else {self.arm_smart_line();}
        if let Err(e) = self.visual.settle_content() {
            log::debug(&format!("closed content settle failed: {e}"));
        }
        self.redraw();
        if animate {
            if self.visual.fade_content(1.0, FADE_IN_MS, 0).is_err() {
                let _ = self.visual.set_content_opacity(1.0);
            }
        } else {
            let _ = self.visual.set_content_opacity(1.0);
        }
        self.update_bars();
    }

    fn hwnd(&self) -> HWND {
        self.tx.hwnd()
    }

    /// The size the island takes while closed.
    fn rest_size(&self) -> SizeClass {
        let live = self.panels.iter().any(|p| p.live().is_some());
        let island = &self.cfg.current.island;
        if self.presence == Presence::Smart && self.smart.slim { SizeClass::Slim }
        else { rest_size(self.presence, live, island.idle, island.music_line) }
    }

    fn adaptive_lyrics(&self)->bool{
        let c=&self.cfg.current.custom;
        c.live_lyrics&&c.lyrics_adaptive_width
    }

    fn lyrics_width(&self) -> Option<f32> {
        let gap = music_spacing(&self.cfg.current.custom);
        if self.cfg.current.custom.live_lyrics {
            if self.adaptive_lyrics(){
                if let Some(line)=self.panels.iter().find_map(|p|p.compact_lyric(Self::now_ms())){
                    let mut cache=self.lyric_measure.borrow_mut();
                    let text=if let Some((_,w))=cache.as_ref().filter(|(old,_)|old==&line){*w}else{
                        let w=crate::ui::painter::compact_lyric_width(&self.dev.dwrite,&line).unwrap_or_else(||line.chars().count() as f32*12.0);
                        *cache=Some((line,w));
                        w
                    };
                    let sh=2.0*crate::layout::shoulder_dip(&self.cfg.current.island,SizeClass::Collapsed);
                    // Art, both gaps, side padding, equaliser and shoulders.
                    return Some((text+2.0*LIVE_PAD+LIVE_ART+LIVE_BARS_W+2.0*gap+4.0+sh+6.0).ceil());
                }
            }else if let Some(w)=self.panels.iter().find_map(|p|p.compact_lyric_width()){return Some(w+2.0*(gap-LIVE_BASE_GAP));}
        }
        let (title, artist) = self.panels.iter().find_map(|p| p.compact_track())?;
        let extra = 2.0*(gap-LIVE_BASE_GAP).max(0.0);
        let title_width=104.0 + title.chars().count().max(artist.chars().count()) as f32 * 7.0 + extra;
        // Preserve the normal title width policy, allowing only the requested spacing extra.
        let normal = self.cfg.current.island.collapsed_w;
        let cap = if self.cfg.current.custom.lyrics_only_width { normal } else { self.manual_lyrics_limit() };
        Some(title_width.min(cap).max(normal).max((normal+extra).min(self.manual_lyrics_limit())))
    }

    fn manual_lyrics_limit(&self)->f32{
        let c=&self.cfg.current;
        (c.custom.lyrics_max_width.clamp(220,500)as f32).min(self.monitor.rect.width()as f32/self.monitor.scale).max(c.island.collapsed_w)
    }

    fn lyrics_limit(&self) -> f32 {
        if !self.adaptive_lyrics(){return self.manual_lyrics_limit();}
        // Keep clear of the screen edges, even on a small secondary monitor.
        (self.monitor.rect.width()as f32/self.monitor.scale-48.0).max(self.cfg.current.island.collapsed_w)
    }

    fn lyric_island(&self) -> config::IslandCfg {
        let mut island = self.cfg.current.island.clone();
        if let Some(w) = self.lyrics_width() {
            island.collapsed_w = w.min(self.lyrics_limit()).max(island.collapsed_w);
        }
        island
    }

    fn island_frame_for(&self,area:RectI,_size:SizeClass)->RectI{
        let mut island=self.cfg.current.island.clone();
        // Keep the HWND origin identical across lyric resizing and menu transitions.
        // Changing the frame and compositor offset on separate frames causes jumps.
        island.collapsed_w=self.lyrics_limit();
        frame_rect(area,self.monitor.scale,&island)
    }
    fn island_frame(&self,area:RectI)->RectI{self.island_frame_for(area,self.size)}

    fn compact_lyric(&self, now: u64) -> Option<String> {
        if self.size != SizeClass::Collapsed || !self.cfg.current.custom.live_lyrics { return None; }
        self.panels.iter().find_map(|p| p.compact_lyric(now))
    }

    /// Only the line takes input, and only after the shape has settled.
    fn smart_line(&self) -> bool {
        self.presence == Presence::Smart && self.smart.slim && self.size == SizeClass::Slim && !self.paused
    }

    fn smart_clickable(&self)->bool{self.presence==Presence::Smart && !self.paused && self.size!=SizeClass::Expanded && !self.size.is_popup()}

    fn clear_smart_region(&mut self) {
        if self.smart_region {
            overlay::set_click_through(self.hwnd(), true);
            if overlay::set_smart_region(self.hwnd(), None) { self.smart_region = false; }
            else {log::debug("smart region clear failed; will retry");}
        }
    }

    fn arm_smart_line(&mut self) {
        if !self.smart_clickable() || self.smart_region { return; }
        let t = self.target_rect;
        let w = self.window_rect;
        // A slightly taller click target makes the very thin line easy to hit.
        let bottom=if self.smart_line(){t.bottom.max(t.top+(8.0*self.monitor.scale).round()as i32).min(w.bottom)}else{t.bottom};
        let local = RectI { left: t.left - w.left, top: t.top - w.top, right: t.right - w.left, bottom: bottom - w.top };
        if overlay::set_smart_region(self.hwnd(), Some(local)) {
            self.smart_region = true;
            overlay::set_click_through(self.hwnd(), false);
        }
    }

    fn smart_hover_zone(&self) -> RectI {
        let island = &self.cfg.current.island;
        let live = self.panels.iter().any(|p| p.live().is_some());
        let size = rest_size(Presence::Smart, live, island.idle, island.music_line);
        let pill = island_rect(self.area, self.monitor.scale, &self.lyric_island(), size);
        let line = island_rect(self.area, self.monitor.scale, island, SizeClass::Slim);
        pill.union(&line).union(&self.target_rect)
    }

    /// Whether music started or ended while closed, for another size.
    fn rest_changed(&self) -> bool {
        let closed = self.size != SizeClass::Expanded && !self.size.is_popup();
        closed && !self.paused && self.presence != Presence::Hidden && (self.size != self.rest_size()
            || self.target_rect != self.popup_target(self.size,None))
    }

    /// The closed island takes its new size.
    fn refresh_rest(&mut self) {
        if !self.rest_changed() {
            return;
        }
        if self.adaptive_lyrics()&&self.size==SizeClass::Collapsed&&self.rest_size()==SizeClass::Collapsed{
            self.step_lyric_width();
        }else{self.restore_closed(true);}
    }

    // Advance shape, album art, text and bars from the same pixel rectangle.
    // No independent compositor width spring can leave the edge elements behind.
    fn step_lyric_width(&mut self){
        let desired=self.popup_target(SizeClass::Collapsed,None);
        let old=self.target_rect;
        let diff=desired.width()-old.width();
        if diff==0 {
            self.lyric_resize=None;
            if desired!=old {self.restore_closed(false);}
            return;
        }
        let now=Self::now_ms();
        if self.lyric_resize.is_none_or(|m|m.to!=desired.width()) {
            self.lyric_resize=Some(LyricResize{from:old.width(),to:desired.width(),started:now});
        }
        let motion=self.lyric_resize.unwrap();
        let width=motion.width(now);
        if width==motion.to {self.lyric_resize=None;}
        if width==old.width() {
            if self.compact_lyric(now)!=self.lyric_line {self.redraw();}
            self.update_lyric_timer();
            return;
        }
        let area=self.island_area();
        let left=area.left+(area.width()-width).div_euclid(2);
        let target=RectI{left,right:left+width,..desired};
        let s=self.monitor.scale;
        let (radius,hang,shoulder)=shape_of(&self.cfg.current.island,self.size,s);
        let frame=self.island_frame(self.island_area());
        if frame!=self.window_rect{self.restore_closed(false);return;}
        self.clear_smart_region();
        let result=self.visual.set_shape(Vector2{x:width as f32,y:target.height()as f32},Vector2{x:(target.left-frame.left)as f32,y:(target.top-frame.top)as f32},radius,hang,shoulder,false);
        if let Err(e)=result{log::debug(&format!("lyric resize failed: {e}"));self.restore_closed(false);return;}
        self.target_rect=target;
        self.arm_smart_line();
        self.redraw();
        self.update_bars();
    }

    /// The content surface is always expanded-size; the island clip reveals part of it.
    fn resize_content(&mut self) -> Result<()> {
        let (w, h) = island_size_dip(&self.cfg.current.island, SizeClass::Expanded);
        let w = w.max(self.lyrics_limit());
        let s = self.monitor.scale;
        self.visual.resize_content(&self.dev, (w * s).ceil(), (h * s).ceil())
    }

    fn music_volume(&self, kind: Option<&PopupKind>) -> bool {
        matches!(kind, Some(PopupKind::Volume { .. })) && self.panels.iter().any(|p| p.live().is_some())
    }

    fn notification_layout(&self, kind:&PopupKind)->Option<popup::NotificationLayout> {
        let PopupKind::Notification{app,title,body,..}=kind else {return None;};
        let cfg=&self.cfg.current.island;
        let sh=2.0*crate::layout::shoulder_dip(cfg,SizeClass::Popup);
        let max=(island_size_dip(cfg,SizeClass::Popup).0-sh)
            .min(self.monitor.rect.width() as f32/self.monitor.scale-sh-16.0).max(100.0);
        let mut cache=self.notification_layout.borrow_mut();
        if let Some((old,w,layout))=cache.as_ref() {
            if old==kind && *w==max { return Some(layout.clone()); }
        }
        let layout=popup::notification_layout(app,title,body,max,|text,size,weight|
            crate::ui::painter::measure_text_width(&self.dev.dwrite,text,size,weight)
                .unwrap_or_else(||text.chars().count() as f32*size*0.6));
        *cache=Some((kind.clone(),max,layout.clone()));
        Some(layout)
    }

    fn popup_target(&self, size: SizeClass, kind: Option<&PopupKind>) -> RectI {
        let effective = if size == SizeClass::Idle { self.cfg.current.island.clone() } else { self.lyric_island() };
        let mut target = island_rect(self.island_area(), self.monitor.scale, &effective, size);
        if size == SizeClass::Popup {
            if let Some(PopupKind::SmartReminder {actions,..})=kind {target.bottom=target.top+(crate::reminders::popup_height(*actions)*self.monitor.scale).round() as i32;}
            if let Some(layout)=kind.and_then(|k|self.notification_layout(k)) {
                let sh=2.0*crate::layout::shoulder_dip(&effective,SizeClass::Popup);
                let w=((layout.width+sh)*self.monitor.scale).round() as i32;
                let area=self.island_area();
                target.left=area.left+(area.width()-w).div_euclid(2);
                target.right=target.left+w;
                target.bottom=target.top+(layout.height*self.monitor.scale).round() as i32;
            }
        }
        if size == SizeClass::Level && self.music_volume(kind) {
            let width = (self.lyric_island().collapsed_w.max(330.0) * self.monitor.scale).round() as i32;
            let w = width.min(self.island_frame_for(self.island_area(),size).width());
            let center = target.left + target.width() / 2;
            target.left = center - w / 2;
            target.right = target.left + w;
        }
        target
    }

    /// Moves/resizes the island to `size` on the current monitor.
    ///
    /// The window stays where it is (`frame_rect`, room for every size) and
    /// the island springs to its new size and place inside it. The window
    /// moves only for another monitor or island settings.
    pub fn place(&mut self, size: SizeClass, animate: bool) -> Result<()> {
        self.lyric_resize=None;
        self.clear_smart_region();
        let effective = self.lyric_island();
        let island = &effective;
        let scale = self.monitor.scale;
        let area = self.island_area();
        let popup_kind = self.popups.current(Self::now_ms()).cloned();
        let target = self.popup_target(size, popup_kind.as_ref());
        let (radius, hang, shoulder) = shape_of(island, size, scale);
        let tsize = Vector2 { x: target.width() as f32, y: target.height() as f32 };
        let frame = self.island_frame_for(area,size);
        let moved = self.window_rect != frame;
        if moved {
            self.move_window(frame)?;
        }
        let offset = Vector2 { x: (target.left - frame.left) as f32, y: (target.top - frame.top) as f32 };
        self.visual.set_shape(tsize, offset, radius, hang, shoulder, animate && !moved)?;
        self.size = size;
        self.target_rect = target;
        self.area = area;
        self.arm_smart_line();
        if self.presence == Presence::Smart && !self.smart_line() {unsafe {let _=SetWindowPos(self.hwnd(),Some(HWND_TOPMOST),0,0,0,0,windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE|windows::Win32::UI::WindowsAndMessaging::SWP_NOSIZE|SWP_NOACTIVATE);}}
        self.keep_room();
        self.update_volume_keys();
        Ok(())
    }

    /// The screen less any bar along its top (#18).
    fn island_area(&self) -> RectI {
        let screen = self.monitor.rect;
        let clear = (BAR_CLEAR_DIP * self.monitor.scale).round() as i32;
        crate::layout::island_space(screen, crate::monitors::work_area(screen), clear, self.cfg.current.island.reserve)
    }

    /// Has Windows keep the strip above the closed island free, or stop (#28).
    fn keep_room(&mut self) {
        let island = &self.cfg.current.island;
        let want = island.reserve.then(|| crate::layout::reserved_strip(self.monitor.rect, self.monitor.scale, island));
        self.reserved = taskbar::appbar::apply(self.hwnd(), taskbar::geometry::Side::Top, self.reserved, want);
        if want.is_some() && self.reserved.is_none() {
            log::debug("island: Windows wouldn't keep room for it");
        }
    }

    /// A bar came, went or moved: the island goes below it, or back up.
    fn follow_work_area(&mut self) {
        let frame = self.island_frame(self.island_area());
        if frame != self.window_rect
            && let Err(e) = self.place(self.size, false)
        {
            log::debug(&format!("place after work area change failed: {e}"));
        }
    }

    fn move_window(&mut self, r: RectI) -> Result<()> {
        unsafe {
            SetWindowPos(self.hwnd(), Some(HWND_TOPMOST), r.left, r.top, r.width(), r.height(), SWP_NOACTIVATE)?;
        }
        self.window_rect = r;
        Ok(())
    }

    /// Shape completion only settles geometry and the smart line's input.
    /// Content is already drawn; an old completion must not restart its fade.
    fn finish_shrink(&mut self) {
        if let Err(e) = self.visual.settle_content() {
            log::debug(&format!("content settle failed: {e}"));
        }
        self.arm_smart_line();
    }

    /// Where the island's top-left is in the window (pixels): the window has
    /// room for every size.
    fn island_origin(&self) -> (i32, i32) {
        (self.target_rect.left - self.window_rect.left, self.target_rect.top - self.window_rect.top)
    }

    /// Redraws the content surface for the current state.
    fn redraw(&mut self) {
        let theme = self.cfg.current.active_theme().clone();
        let (cw, ch) = island_size_dip(&self.cfg.current.island, self.size);
        let cw = if self.size == SizeClass::Collapsed || self.size.is_popup() { self.target_rect.width() as f32 / self.monitor.scale } else { cw };
        let ch = if self.size.is_popup() { self.target_rect.height() as f32 / self.monitor.scale } else { ch };
        // Draw inside the body: a hanging notch's shoulders take the outer columns.
        let sh = crate::layout::shoulder_dip(&self.cfg.current.island, self.size);
        let full = RectF { x: sh, y: 0.0, w: cw - 2.0 * sh, h: ch };
        let size = self.size;
        let active = self.active;
        let marker = self.tab_slide.frame(Self::now_ms());
        let order: Vec<PanelId> = self.panels.iter().map(|p| p.id()).collect();
        let popup_kind = self.popups.current(Self::now_ms()).cloned();
        let notice_layout=popup_kind.as_ref().and_then(|k|self.notification_layout(k));
        let live = self.panels.iter().find_map(|p| p.live());
        let glow = slim_glow(live.as_ref().map(|l| l.color), self.cfg.current.music.tint);
        // Without a picture there is no colour of its own to take.
        self.follow_music_colour(live.as_ref().filter(|l| l.art.is_some()).map(|l| l.color));
        let now = Self::now_ms();
        let line = self.compact_lyric(now);
        if line != self.lyric_line {
            self.lyric_line = line;
            self.lyric_changed_at = now;
        }
        let lyric = self.lyric_line.as_deref();
        let track = self.panels.iter().find_map(|p| p.compact_track());
        let progress = (now.saturating_sub(self.lyric_changed_at) as f32 / LYRIC_TRANSITION_MS as f32).clamp(0.0, 1.0);
        let animation = self.cfg.current.custom.lyrics_animation;
        let lyric_age=now.saturating_sub(self.lyric_changed_at);
        let adaptive=self.adaptive_lyrics();
        let gap=music_spacing(&self.cfg.current.custom);
        let unread = self.panels.iter().any(|p| p.strip_indicator().is_some_and(|i| i.badge.is_some()));
        if unread { self.indicator_since.get_or_insert(now); } else { self.indicator_since=None; }
        let age=now.saturating_sub(self.indicator_since.unwrap_or(now));
        let look=IndicatorLook::new(&self.cfg.current.custom,theme.accent,age);
        let show = !self.paused && self.presence != Presence::Hidden && (size==SizeClass::Idle || (size==SizeClass::Collapsed && live.is_none()));
        let anim = self.cfg.current.custom.indicator_animation;
        let animate=show && unread && look.style!=config::IndicatorStyle::Hidden && match anim {
            config::IndicatorAnimation::Static => false,
            config::IndicatorAnimation::Fade => age < (self.cfg.current.custom.indicator_duration.clamp(0.5,5.0)*1000.0) as u64,
            config::IndicatorAnimation::Breathing => true,
        };
        if animate != self.indicator_timer {
            self.indicator_timer=animate;
            unsafe { if animate { SetTimer(Some(self.hwnd()),TIMER_INDICATOR,33,None); } else { let _=KillTimer(Some(self.hwnd()),TIMER_INDICATOR); } }
        }
        let panels = &mut self.panels;
        let mut hits = Vec::new();
        let mut shapes = Vec::new();
        let res = draw_on(self.visual.content_surface(), &self.dev.dwrite, &self.text, &theme, self.monitor.scale, |p| {
            match size {
                SizeClass::Expanded => {
                    p.keep_shapes();
                    let area = draw_tabs(p, full, &order, order[active], marker, &mut hits);
                    if matches!(update::status(), Status::Ready(_)) {
                        draw_update(p, full, order.len(), &mut hits);
                    }
                    panels[active].draw(p, area, &mut hits);
                    shapes = p.take_shapes();
                }
                SizeClass::Slim => {
                    // No room for art here: the line may glow in the music's colour.
                    if let Some(c) = glow {
                        p.round_rect(full, full.h / 2.0, c);
                    }
                }
                SizeClass::Idle => {
                    let dot = panels.iter().filter_map(|p| p.strip_indicator()).filter(|i| look.visible(i)).max_by_key(|i| i.badge.is_some());
                    draw_idle(p, full, &theme, dot, panels.iter().find_map(|p| p.countdown()), look);
                }
                SizeClass::Level | SizeClass::Popup if popup_kind.is_some() => {
                    if let Some(k) = &popup_kind {
                        if matches!(k, PopupKind::Volume { .. }) && live.is_some() && full.w >= 270.0 {
                            let l = live.as_ref().unwrap();
                            let art = RectF { x: full.x + LIVE_PAD, y: (full.h - LIVE_ART) / 2.0, w: LIVE_ART, h: LIVE_ART };
                            match &l.art {
                                Some(bmp) => p.image(bmp, art, 7.0),
                                None => p.icon('\u{E8D6}', art, 13.0, l.color),
                            }
                            let x = art.x + art.w + 3.0;
                            let right = full.x + full.w - LIVE_PAD - LIVE_BARS_W - 8.0;
                            popup::draw(p, RectF { x, y: 0.0, w: right - x, h: full.h }, k);
                        } else if let PopupKind::SmartReminder { id, title, detail, actions, type_icon, .. } = k {
                            crate::reminders::draw_popup(p, full, *id, title, detail, *actions, *type_icon, &mut hits);
                        } else if let Some(layout)=&notice_layout {
                            popup::draw_notification(p,full,k,layout);
                        } else {
                            popup::draw(p, full, k);
                        }
                    }
                }
                SizeClass::Collapsed if live.is_some() => {
                    if let Some(l) = &live {
                        let r = RectF { x: full.x + LIVE_PAD, y: (full.h - LIVE_ART) / 2.0, w: LIVE_ART, h: LIVE_ART };
                        match &l.art {
                            Some(bmp) => p.image(bmp, r, 7.0),
                            None => p.icon('\u{E8D6}', r, 13.0, l.color),
                        }
                        if let Some(line) = lyric {
                            let x = r.x + r.w + gap;
                            let right = full.x + full.w - LIVE_PAD - 4.0 - LIVE_BARS_W - gap;
                            let w = right - x;
                            if w > 12.0 {
                                let (dy, alpha) = match animation {
                                    config::LyricAnimation::Fade => (0.0, progress),
                                    config::LyricAnimation::Slide => (5.0 * (1.0 - progress), progress),
                                    config::LyricAnimation::None => (0.0, 1.0),
                                };
                                let c = theme.text;
                                let st = TextStyle { size: 12.0, weight: 500, color: config::Rgba(c.0, c.1, c.2, (c.3 as f32 * alpha).round() as u8), align: crate::ui::painter::Align::Center, ..TextStyle::default() };
                                let viewport=RectF{x,y:dy,w,h:full.h-dy};
                                let measured=p.text_width(line,&st).ceil()+3.0;
                                if adaptive && measured>w{
                                    let travel=(measured-w).max(0.0);
                                    let offset=lyric_marquee_offset(travel,lyric_age);
                                    p.push_clip(viewport);
                                    p.text(line,RectF{x:x-offset,w:measured,..viewport},&TextStyle{align:crate::ui::painter::Align::Left,ellipsis:false,..st});
                                    p.pop_clip();
                                }else{p.text(line,viewport,&st);}
                            }
                        } else if let Some((title, artist)) = &track {
                            let x = r.x + r.w + gap;
                            let w = full.x + full.w - LIVE_PAD - 4.0 - LIVE_BARS_W - gap - x;
                            if w > 12.0 {
                                let title_style = TextStyle { size: 11.5, weight: 600, color: theme.text, align: crate::ui::painter::Align::Center, ..TextStyle::default() };
                                let artist_style = TextStyle { size: 10.0, color: theme.subtext, ..title_style };
                                if artist.is_empty() || full.h < 30.0 {
                                    let name = if artist.is_empty() { title.clone() } else { format!("{title} — {artist}") };
                                    p.text(&name, RectF { x, y: 0.0, w, h: full.h }, &title_style);
                                } else {
                                    p.text(title, RectF { x, y: 1.0, w, h: full.h / 2.0 }, &title_style);
                                    p.text(artist, RectF { x, y: full.h / 2.0, w, h: full.h / 2.0 - 1.0 }, &artist_style);
                                }
                            }
                        }
                    }
                }
                // A popup on its way out has nothing left to show.
                SizeClass::Level | SizeClass::Popup => {}
                SizeClass::Collapsed => {
                    let indicators: Vec<_> = panels.iter().filter_map(|p| p.strip_indicator()).filter(|i| look.visible(i)).collect();
                    if look.style==config::IndicatorStyle::Glow && indicators.iter().any(|i| i.badge.is_some()) { draw_indicator_glow(p,full,look); }
                    let indicators: Vec<_> = indicators.into_iter().filter(|i| i.badge.is_none() || look.style!=config::IndicatorStyle::Glow).collect();
                    let widths: Vec<f32> = indicators.iter().map(|i| indicator_width(p, i, 16.0, look).max(16.0)).collect();
                    let mut x = full.x + full.w - 14.0 - widths.iter().sum::<f32>();
                    for (ind, w) in indicators.iter().zip(widths) {
                        draw_indicator(p, ind, RectF { x, y: 0.0, w, h: full.h }, 11.0, look);
                        x += w;
                    }
                }
            }
        });
        if let Err(e) = res {
            log::debug(&format!("redraw failed: {e}"));
        }
        let seen = crate::ui::scroll::take();
        self.hits = hits;
        self.hover.set_shapes(shapes);
        self.apply_hover();
        self.sync_scrollbar(seen, false);
        self.update_tick();
    }

    /// Moves the scrollbar to the tab's thumb. It shows when the tab has been
    /// scrolled (by anything), or the pointer is over the part that scrolls.
    fn sync_scrollbar(&mut self, now: Option<crate::ui::scroll::ScrollInfo>, hovered: bool) {
        let before = self.scroll;
        self.scroll = now;
        let thumb = now.and_then(|i| i.thumb());
        let moved = before.zip(now).is_some_and(|(a, b)| a.offset != b.offset || a.view != b.view);
        let near = now.zip(self.hover.pointer()).is_some_and(|(i, (x, y))| i.over(x, y));
        let wake = thumb.is_some() && (moved || hovered || near || self.bar_drag.is_some());
        if thumb == self.bar_shown && !wake {
            return;
        }
        if wake {
            self.bar_woke = Self::now_ms();
        }
        self.bar_shown = thumb;
        let s = self.monitor.scale;
        let px = thumb.map(|t| RectF { x: t.x * s, y: t.y * s, w: t.w * s, h: t.h * s });
        let text = self.cfg.current.active_theme().text;
        let col = crate::config::Rgba(text.0, text.1, text.2, 0x8C);
        if let Err(e) = self.visual.set_scrollbar(px, crate::ui::scroll::THICK / 2.0 * s, col, wake, crate::ui::hover::animations_on()) {
            log::debug(&format!("scrollbar failed: {e}"));
        }
    }

    fn stop_smooth_scroll(&mut self) {
        self.wheel_pending = 0.0;
        self.wheel_carry = 0.0;
        unsafe { let _ = KillTimer(Some(self.hwnd()), TIMER_SCROLL); }
    }

    /// Gives the tab a turn of the wheel a bit at a time, easing out.
    fn scroll_step(&mut self) {
        let part = if self.wheel_pending.abs() < SCROLL_REST { self.wheel_pending } else { self.wheel_pending * SCROLL_EASE };
        self.wheel_pending -= part;
        let total = part + self.wheel_carry;
        let n = total.trunc();
        self.wheel_carry = total - n;
        if self.wheel_pending == 0.0 {
            self.wheel_carry = 0.0;
            unsafe {
                let _ = KillTimer(Some(self.hwnd()), TIMER_SCROLL);
            }
        }
        if n != 0.0 && self.size == SizeClass::Expanded && self.panels[self.active].on_wheel(n as i32) {
            self.redraw();
        }
    }

    /// A press on the scrollbar's thumb starts dragging it.
    fn grab_bar(&mut self, lparam: LPARAM) -> bool {
        let (x, y) = self.dip_from_lparam(lparam);
        let Some(info) = self.scroll.filter(|i| i.grabs(x, y)) else { return false };
        self.stop_smooth_scroll();
        self.bar_drag = Some(info.along(x, y) - info.thumb_start());
        self.apply_hover();
        self.sync_scrollbar(self.scroll, true);
        self.press = None;
        self.touch = None;
        unsafe {
            SetCapture(self.hwnd());
        }
        true
    }

    /// The thumb follows the pointer, and so does the tab.
    fn drag_bar(&mut self, x: f32, y: f32) {
        let (Some(info), Some(into)) = (self.scroll, self.bar_drag) else { return };
        self.panels[self.active].set_scroll(info.offset_for(info.along(x, y) - into));
        self.redraw();
    }

    /// Lights what the pointer is over (or puts the light out), from the hit
    /// regions of the last drawing.
    fn apply_hover(&mut self) {
        if self.size != SizeClass::Expanded || self.bar_drag.is_some() {
            self.hover.set_pointer(None);
        }
        let (cw, ch) = island_size_dip(&self.cfg.current.island, self.size);
        self.hover.set_area(RectF { x: 0.0, y: 0.0, w: cw, h: ch });
        if !self.hover.sync(&self.hits) {
            return;
        }
        let s = self.monitor.scale;
        let text = self.cfg.current.active_theme().text;
        let lit = self.hover.lit().map(|(r, radius)| (RectF { x: r.x * s, y: r.y * s, w: r.w * s, h: r.h * s }, radius * s));
        let (r, radius) = lit.unzip();
        if let Err(e) = self.visual.set_hover(r, radius.unwrap_or(0.0), crate::config::Rgba(text.0, text.1, text.2, HOVER_ALPHA), crate::ui::hover::animations_on()) {
            log::debug(&format!("hover failed: {e}"));
        }
    }

    /// Runs the redraw timer only while the open panel needs it, at its rate.
    fn update_tick(&mut self) {
        self.update_lyric_timer();
        let want = if self.size == SizeClass::Expanded {
            let panel = self.panels[self.active].tick_ms();
            if self.tab_slide.running() { Some(panel.unwrap_or(16).min(16)) } else { panel }
        } else { None };
        unsafe {
            if let Some(ms) = want {
                SetTimer(Some(self.hwnd()), TIMER_TICK, ms, None);
            } else {
                let _ = KillTimer(Some(self.hwnd()), TIMER_TICK);
            }
            if self.size == SizeClass::Idle {
                let counting = self.panels.iter().any(|p| p.countdown().is_some());
                SetTimer(Some(self.hwnd()), TIMER_IDLE, if counting { COUNTDOWN_MS } else { clock::delay_now() }, None);
            } else {
                let _ = KillTimer(Some(self.hwnd()), TIMER_IDLE);
            }
        }
    }

    fn update_lyric_timer(&mut self) {
        let active = !self.paused && self.presence != Presence::Hidden
            && self.size == SizeClass::Collapsed && self.cfg.current.custom.live_lyrics
            && self.panels.iter().any(|p| p.compact_lyric_width().is_some());
        if !active || !self.adaptive_lyrics() {self.lyric_resize=None;}
        let want=if !active {0} else if self.lyric_resize.is_some() {16} else {33};
        if want==self.lyric_timer_ms {return;}
        self.lyric_timer_ms=want;
        unsafe {
            if want>0 { SetTimer(Some(self.hwnd()), TIMER_LYRICS, want, None); }
            else { let _ = KillTimer(Some(self.hwnd()), TIMER_LYRICS); }
        }
    }

    fn on_lyric_tick(&mut self) {
        if self.paused || self.presence == Presence::Hidden || self.size != SizeClass::Collapsed || !self.cfg.current.custom.live_lyrics
            || !self.panels.iter().any(|p| p.compact_lyric_width().is_some()) {
            self.lyric_resize=None;
            self.update_lyric_timer();
            return;
        }
        let now = Self::now_ms();
        let changing = self.cfg.current.custom.lyrics_animation != config::LyricAnimation::None
            && self.lyric_line.is_some() && now.saturating_sub(self.lyric_changed_at) <= LYRIC_TRANSITION_MS + 50;
        if self.rest_changed(){self.refresh_rest();return;}
        if self.lyric_resize.take().is_some() { self.update_lyric_timer(); }
        let scrolling=self.adaptive_lyrics() && self.lyric_line.is_some() && self.lyrics_width().is_some_and(|w|{
            let travel=(w-self.lyrics_limit()).max(0.0);
            travel>0.0 && now.saturating_sub(self.lyric_changed_at)<=350+(travel/0.045).ceil()as u64+100
        });
        if changing || scrolling || self.compact_lyric(now) != self.lyric_line { self.redraw(); }
    }

    /// Equaliser bars on the closed pill while something plays.
    fn update_bars(&mut self) {
        let live = self.panels.iter().find_map(|p| p.live());
        let popup = self.popups.current(Self::now_ms()).cloned();
        let music_volume = self.size == SizeClass::Level && self.music_volume(popup.as_ref())
            && self.target_rect.width() as f32 / self.monitor.scale - 2.0 * crate::layout::shoulder_dip(&self.cfg.current.island, self.size) >= 270.0;
        let show = (self.size == SizeClass::Collapsed || music_volume) && !self.paused && self.presence != Presence::Hidden;
        let place = match (show, live) {
            (true, Some(l)) => {
                let (_, h) = island_size_dip(&self.cfg.current.island, self.size);
                let w = self.target_rect.width() as f32 / self.monitor.scale;
                let sh = crate::layout::shoulder_dip(&self.cfg.current.island, self.size);
                let s = self.monitor.scale;
                Some(((w - sh - LIVE_PAD - 4.0 - LIVE_BARS_W) * s, (h - LIVE_BARS_H) / 2.0 * s, LIVE_BARS_H * s, s, l.color))
            }
            _ => None,
        };
        if let Err(e) = self.visual.set_bars(place) {
            log::debug(&format!("bars failed: {e}"));
        }
    }

    /// Gives an event to every panel; redraws if any of them changed.
    fn route_to_panels(&mut self, e: &AppEvent) {
        let hwnd = self.tx.hwnd();
        let before = self.panels.iter().find_map(|p| p.live()).map(|l| l.color);
        let mut changed = false;
        for p in self.panels.iter_mut() {
            let mut ctx = Ctx { cfg: &self.cfg.current, tx: &self.tx, hwnd, dev: &self.dev };
            changed |= p.on_event(e, &mut ctx);
        }
        let after = self.panels.iter().find_map(|p| p.live()).map(|l| l.color);
        // About to change size: drawn again once it has.
        if !self.rest_changed() {
            if needs_redraw(self.size, changed, before, after) {
                self.redraw();
            }
            self.update_bars();
        }
        self.refresh_rest();
        let popups: Vec<PopupKind> = self.panels.iter_mut().flat_map(|p| p.take_popups()).collect();
        for k in popups {
            self.push_popup(k);
        }
    }

    fn expand(&mut self) {
        if self.paused || self.presence == Presence::Hidden || self.size == SizeClass::Expanded {
            return;
        }
        self.clear_smart_region();
        self.smart.reset();
        // Reminders behind the one showing come once it is closed again.
        self.waiting.extend(self.popups.clear());
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_POPUP);
        }
        overlay::set_click_through(self.hwnd(), false);
        let _ = self.visual.set_content_opacity(0.0);
        let _ = self.visual.set_bars(None);
        if let Err(e) = self.place(SizeClass::Expanded, true) {
            log::debug(&format!("expand failed: {e}"));
            return;
        }
        self.with_active(|p, ctx| p.on_open(ctx));
        self.redraw();
        self.look_at_wallpaper(false);
        let _ = self.visual.fade_content(1.0, FADE_IN_MS, FADE_IN_DELAY_MS);
    }

    fn stop_lyric_repeat(&mut self) {
        self.lyric_repeat = None;
        unsafe { let _ = KillTimer(Some(self.hwnd()), TIMER_LYRIC_REPEAT); }
    }

    fn collapse(&mut self) {
        if self.lyric_repeat.is_some() {
            self.stop_lyric_repeat();
            unsafe { let _ = ReleaseCapture(); }
        }
        self.collapse_pending = false;
        self.held_until = None;
        self.smart_open_press=false;
        if self.size != SizeClass::Expanded {
            return;
        }
        overlay::set_click_through(self.hwnd(), true);
        self.dwell.block_until_leave();
        self.stop_smooth_scroll();
        if self.bar_drag.take().is_some() { unsafe { let _ = ReleaseCapture(); } }
        self.end_tab_drag();
        self.dragging = None;
        self.press = None;
        self.pressed_in = false;
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_TICK);
        }
        self.with_active(|p, ctx| p.on_close(ctx));
        self.restore_closed(true);
    }

    /// Runs `f` on the active panel with a context.
    fn with_active<R>(&mut self, f: impl FnOnce(&mut dyn Panel, &mut Ctx) -> R) -> R {
        let hwnd = self.tx.hwnd();
        let mut ctx = Ctx { cfg: &self.cfg.current, tx: &self.tx, hwnd, dev: &self.dev };
        f(self.panels[self.active].as_mut(), &mut ctx)
    }

    /// The dock's battery was clicked: the notch's Quick Controls, or
    /// Windows' own quick settings when the notch can't show them.
    fn open_controls(&mut self) {
        let tab = self.panels.iter().position(|p| p.id() == PanelId::Controls);
        let can = tab.is_some() && !self.paused && self.presence != Presence::Hidden;
        let open = self.size == SizeClass::Expanded;
        match (controls_action(can), tab) {
            // A second click closes it, like Windows' own quick settings.
            (ControlsAction::Notch, Some(idx)) if open && self.active == idx => self.collapse(),
            (ControlsAction::Notch, Some(_)) if open => self.select_tab(PanelId::Controls),
            (ControlsAction::Notch, Some(idx)) => {
                // Collapsed: open straight onto the tab (expand opens it).
                self.active = idx;
                self.expand();
                if self.size == SizeClass::Expanded {
                    self.held_until = Some(unsafe { GetTickCount64() } + DOCK_HOLD_MS);
                }
            }
            _ => crate::controls::system::send_keys(&[VK_LWIN.0, u16::from(b'A')]),
        }
    }

    /// Opened by the pointer: the calendar instead of an empty Music tab.
    fn pick_first_tab(&mut self) {
        let at = |id| self.panels.iter().position(|p| p.id() == id);
        let playing = self.panels.iter().any(|p| p.live().is_some());
        (self.active, self.stood_in) = first_tab(self.active, at(PanelId::Music), at(PanelId::Calendar), playing, self.stood_in);
    }

    /// Wheel steps towards the next tab (`delta` > 0) or the one before.
    fn turn_tabs(&mut self, delta: i32) {
        let step = self.tab_wheel.turn(delta);
        let to = step_tab(self.active, self.panels.len(), step);
        if to != self.active {
            self.select_tab(self.panels[to].id());
        }
    }

    fn select_tab(&mut self, id: PanelId) {
        self.stood_in = false;
        let Some(idx) = self.panels.iter().position(|p| p.id() == id) else { return };
        if idx == self.active {
            return;
        }
        self.stop_smooth_scroll();
        if self.bar_drag.take().is_some() { unsafe { let _ = ReleaseCapture(); } }
        self.with_active(|p, ctx| p.on_close(ctx));
        if !matches!(self.tab_drag, Some((_, _, true))) {
            self.tab_slide.start(self.active, idx, Self::now_ms());
        }
        self.active = idx;
        self.with_active(|p, ctx| p.on_open(ctx));
        self.redraw();
    }

    /// Moves the pressed tab to the place under the pointer.
    fn drag_tab(&mut self, x: f32) {
        let Some((id, start, moved)) = self.tab_drag else { return };
        // A shaky click is still a click.
        if !moved && (x - start).abs() < 6.0 {
            return;
        }
        self.tab_drag = Some((id, start, true));
        self.tab_slide = TabSlide::default();
        // The dragged tab is the open one, so the island comes back to it.
        if !moved {
            self.select_tab(id);
        }
        let under = self.hits.iter().find_map(|h| match h.action {
            Action::SelectTab(t) if x >= h.rect.x && x < h.rect.x + h.rect.w => Some(t),
            _ => None,
        });
        let at = |t| self.panels.iter().position(|p| p.id() == t);
        let (Some(from), Some(to)) = (at(id), under.and_then(at)) else { return };
        if from == to {
            return;
        }
        let active = self.panels[self.active].id();
        let panel = self.panels.remove(from);
        self.panels.insert(to, panel);
        self.active = self.panels.iter().position(|p| p.id() == active).unwrap_or(0);
        self.redraw();
    }

    /// Lets go of a tab and saves the new order; whether it had been dragged.
    fn end_tab_drag(&mut self) -> bool {
        let Some((_, _, moved)) = self.tab_drag.take() else { return false };
        if moved {
            let shown: Vec<PanelId> = self.panels.iter().map(|p| p.id()).collect();
            let list = crate::panels::reordered(&self.cfg.current.panels, &shown);
            let toml = crate::settings::edit::toml_array(&list);
            let version = config::PANELS_VERSION.to_string();
            match crate::settings::edit::save_keys("", &[("panels", &toml), ("panels_version", &version)]) {
                Ok(_) => {
                    self.cfg.current.panels = list;
                    crate::settings::window::reread();
                }
                Err(e) => log::debug(&e),
            }
        }
        moved
    }

    /// A mouse message's point, from the island's top-left (pixels).
    fn island_px(&self, lparam: LPARAM) -> (i32, i32) {
        let (ox, oy) = self.island_origin();
        ((lparam.0 & 0xFFFF) as i16 as i32 - ox, ((lparam.0 >> 16) & 0xFFFF) as i16 as i32 - oy)
    }

    fn dip_from_lparam(&self, lparam: LPARAM) -> (f32, f32) {
        let (x, y) = self.island_px(lparam);
        (x as f32 / self.monitor.scale, y as f32 / self.monitor.scale)
    }

    fn drag_to(&mut self, x: f32, done: bool) {
        let Some((r, base)) = &self.dragging else { return };
        let f = ((x - r.x) / r.w).clamp(0.0, 1.0);
        let a = drag_action(base, f, done);
        self.panel_action(&a);
    }

    fn panel_action(&mut self, a: &Action) {
        if self.with_active(|p, ctx| p.on_action(a, ctx)) {
            self.redraw();
        }
    }

    fn on_click(&mut self, x_px: i32, y_px: i32) {
        let s = self.monitor.scale;
        let Some(hit) = hit_test(&self.hits, x_px as f32 / s, y_px as f32 / s).cloned() else { return };
        let redraw = match &hit.action {
            Action::SelectTab(id) => {
                self.select_tab(*id);
                // Clicked to search: type at once.
                *id == PanelId::Search && self.with_active(|p, ctx| p.on_action(&Action::Search(SearchAction::Focus), ctx))
            }
            Action::Update => {
                self.install_update();
                false
            }
            #[allow(unreachable_patterns)]
            a => self.with_active(|p, ctx| p.on_action(a, ctx)),
        };
        if redraw {
            self.redraw();
        }
    }

    pub fn on_event(&mut self, e: AppEvent) {
        taskbar::on_event(&e);
        // The Quick Controls tab shows these too.
        if matches!(e, AppEvent::Volume { .. } | AppEvent::MicMuted(_) | AppEvent::Brightness(_)) {
            self.route_to_panels(&e);
        }
        match e {
            AppEvent::ConfigChanged => self.reload_config(),
            AppEvent::WorkArea => {
                self.follow_work_area();
                unsafe {
                    SetTimer(Some(self.hwnd()), TIMER_AREA, AREA_AGAIN_MS, None);
                }
            }
            AppEvent::Run(cmd) => self.run_tray(cmd),
            AppEvent::OpenControls => self.open_controls(),
            AppEvent::CloseIsland => self.collapse(),
            AppEvent::Tool(n) => {
                self.on_tool(&n);
                self.route_to_panels(&AppEvent::Tool(n));
            }
            AppEvent::Shelf(n) => {
                self.on_shelf(&n);
                self.route_to_panels(&AppEvent::Shelf(n));
            }
            AppEvent::Screenshot { whole } => {
                self.collapse();
                self.shot_whole = whole;
                unsafe {
                    SetTimer(Some(self.hwnd()), TIMER_SHOT, SHOT_WAIT_MS, None);
                }
            }
            AppEvent::Preview(n) => {
                if let Some(p) = &mut self.preview {
                    p.on_news(n, &self.dev, self.cfg.current.active_theme());
                }
            }
            AppEvent::WallpaperColours => self.on_wallpaper_colours(),
            AppEvent::AppIcon { aumid, size, pixels } => {
                crate::ui::app_icons::add(&self.dev, aumid, size, &pixels);
                self.redraw();
            }
            AppEvent::Update(s) => self.on_update(s),
            AppEvent::Identity(ref how) => {
                self.on_identity(how);
                self.route_to_panels(&e);
            }
            AppEvent::ShowRequested => self.set_paused(false),
            AppEvent::ConfigError(e) => {
                log::debug(&format!("config.toml: {e}"));
                self.push_popup(PopupKind::Error(e.to_string()));
            }
            AppEvent::AudioDeviceChanged => {
                if let Some(a) = &mut self.audio {
                    a.rebind();
                }
            }
            AppEvent::Volume { level, muted } if self.cfg.current.popups.volume => {
                self.push_popup(PopupKind::Volume { level, muted });
            }
            AppEvent::MicMuted(m) if self.cfg.current.popups.mic => self.push_popup(PopupKind::Mic(m)),
            AppEvent::CapsLock(on) if self.cfg.current.popups.caps_lock => self.push_popup(PopupKind::Caps(on)),
            AppEvent::Brightness(b) if self.cfg.current.popups.brightness => {
                self.push_popup(PopupKind::Brightness(b));
            }
            AppEvent::BluetoothConnected { name, battery } if self.cfg.current.popups.bluetooth => {
                self.push_popup(PopupKind::Bluetooth { name, battery });
            }
            AppEvent::BluetoothDisconnected { name } if self.cfg.current.popups.bluetooth_gone => {
                self.push_popup(PopupKind::BluetoothGone { name });
            }
            AppEvent::WifiChanged { name, connected } if self.cfg.current.popups.wifi => {
                self.push_popup(PopupKind::Wifi { name, connected });
            }
            AppEvent::Media(_)
            | AppEvent::Lyrics { .. }
            | AppEvent::Weather { .. }
            | AppEvent::TimerEnded(_)
            | AppEvent::ReminderDue
            | AppEvent::ReminderSound(_)
            | AppEvent::CalendarsChanged
            | AppEvent::EventSoon { .. }
            | AppEvent::Wallpaper(_)
            | AppEvent::DailyWallpaper
            | AppEvent::Search(_)
            | AppEvent::TaskSample(_)
            | AppEvent::ClipboardChanged
            | AppEvent::Notifications(_)
            | AppEvent::NotificationAccess(_)
            | AppEvent::Controls(_) => self.route_to_panels(&e),
            AppEvent::Volume { .. }
            | AppEvent::MicMuted(_)
            | AppEvent::CapsLock(_)
            | AppEvent::Brightness(_)
            | AppEvent::BluetoothConnected { .. }
            | AppEvent::BluetoothDisconnected { .. }
            | AppEvent::WifiChanged { .. }
            | AppEvent::TrayChanged => {}
        }
    }

    /// Re-reads config.toml; on a parse error the last good config stays.
    fn reload_config(&mut self) {
        let text = read_config_text();
        if text == self.config_text {
            return;
        }
        self.config_text = text;
        if let Err(e) = self.cfg.reload(&self.config_text) {
            self.on_event(AppEvent::ConfigError(e));
            return;
        }
        self.apply_config();
        self.apply_autostart();
        self.look_at_wallpaper(false);
    }

    /// The desktop's picture has other colours: the config means them now.
    fn on_wallpaper_colours(&mut self) {
        if self.cfg.reload(&self.config_text).is_ok() && self.cfg.current.theme == config::WALLPAPER_THEME {
            self.apply_config();
        }
        crate::settings::window::reread();
    }

    /// Looks whether the island's colours still are the desktop's.
    fn look_at_wallpaper(&self, changed: bool) {
        if self.cfg.current.theme == config::WALLPAPER_THEME {
            crate::wallpaper::colours::look(changed, self.tx.clone());
        }
    }

    fn apply_autostart(&self) {
        if let Err(e) = crate::autostart::apply(self.cfg.current.general.start_with_windows) {
            log::debug(&format!("start with windows failed: {e}"));
        }
    }

    /// The island's theme, its tint leaning towards the music's colour
    /// while it plays (with that option on).
    fn island_theme(&self) -> crate::config::Theme {
        let theme = self.cfg.current.active_theme().clone();
        let theme = match self.tinted {
            Some(c) => crate::config::Theme { tint: crate::render::music_tint(theme.tint, c), ..theme },
            None => theme,
        };
        if self.solid_now { solid_of(theme) } else { theme }
    }

    fn set_island_theme(&mut self) {
        if let Err(e) = self.visual.set_theme(&self.island_theme()) {
            log::debug(&format!("theme failed: {e}"));
        }
    }

    /// Tints the island with the playing music's colour, or stops.
    fn follow_music_colour(&mut self, live: Option<crate::config::Rgba>) {
        let want = music_colour(live, self.cfg.current.music.tint, self.size);
        let solid = solid_closed(self.cfg.current.island.solid, self.size);
        if want != self.tinted || solid != self.solid_now {
            self.tinted = want;
            self.solid_now = solid;
            self.set_island_theme();
        }
    }

    fn apply_config(&mut self) {
        // Settings may have switched it already; the words are drawn again below.
        if crate::i18n::apply(&self.cfg.current.general.language) {
            // Changed in the file: an open Settings window follows too.
            crate::settings::window::reread();
        }
        self.set_island_theme();
        crate::calendar::feeds::set_notes(self.cfg.current.calendar.notes);
        crate::music::session::set_music_only(self.cfg.current.custom.music_only);
        crate::music::session::set_player(&self.cfg.current.music.player);
        self.tray.set_visible(tray_visible(&self.cfg.current));
        let cfg = &self.cfg.current;
        taskbar::sync(cfg, &self.dev, &self.tx);
        let new_order = panel_ids(cfg);
        let old_order: Vec<PanelId> = self.panels.iter().map(|p| p.id()).collect();
        if new_order != old_order {
            self.tab_slide = TabSlide::default();
            let active_id = old_order.get(self.active).copied();
            let old = std::mem::take(&mut self.panels);
            self.panels = arrange_panels(&new_order, old, &self.tx);
            self.active = active_id.and_then(|id| self.panels.iter().position(|p| p.id() == id)).unwrap_or(0);
        }
        let hwnd = self.hwnd();
        for p in self.panels.iter_mut() {
            let mut ctx = Ctx { cfg: &self.cfg.current, tx: &self.tx, hwnd, dev: &self.dev };
            p.on_config(&mut ctx);
        }
        self.update_foreground_watch();
        self.tell_tabs();
        self.clear_smart_region();
        self.smart.reset();
        self.presence = self.compute_presence();
        if self.size != SizeClass::Expanded {
            self.size = self.rest_size();
        }
        self.refresh_monitor();
        self.on_foreground();
        self.apply_visibility();
        self.update_sources();
        self.redraw();
    }

    fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        taskbar::set_paused(paused);
        if paused {
            self.clear_smart_region();
            self.smart.reset();
            self.collapse();
        }
        self.apply_visibility();
        if !paused && self.presence != Presence::Hidden && self.size.is_popup() {
            self.show_current_popup();
        }
        self.refresh_rest();
    }

    /// Shows/hides the window for pause and fullscreen, and runs the poll only
    /// while the island is visible.
    fn apply_visibility(&mut self) {
        let show = !self.paused && self.presence != Presence::Hidden;
        self.update_volume_keys();
        let _ = self.visual.set_visible(show);
        unsafe {
            let _ = ShowWindow(self.hwnd(), if show { SW_SHOWNOACTIVATE } else { SW_HIDE });
        }
        self.set_polling(show);
        if show{self.arm_smart_line();}
        self.update_lyric_timer();
        for p in self.panels.iter_mut() {
            p.on_visibility(show);
        }
    }

    fn set_polling(&mut self, on: bool) {
        if !on && !self.polling { return; }
        self.polling = on;
        unsafe {
            if on {
                SetTimer(Some(self.hwnd()), TIMER_POLL, if self.presence == Presence::Smart { 25 } else { POLL_MS }, None);
            } else {
                let _ = KillTimer(Some(self.hwnd()), TIMER_POLL);
            }
        }
    }

    fn refresh_monitor(&mut self) {
        self.monitor_count = monitors::enumerate().len();
        if let Some(m) = choose_monitor(&self.cfg.current) {
            if m.id != self.monitor.id {
                self.clear_smart_region();
                self.smart.reset();
                if self.presence == Presence::Smart && self.size == SizeClass::Slim { self.size = self.rest_size(); }
            }
            self.monitor = m;
        }
        if let Err(e) = self.resize_content().and_then(|_| self.place(self.size, false)) {
            log::debug(&format!("place failed: {e}"));
        }
        self.redraw();
    }

    /// Dragged files go to the tabs there are.
    fn tell_tabs(&self) {
        let has = |id| self.panels.iter().any(|p| p.id() == id);
        crate::shelf::drop::set_tabs(has(PanelId::Shelf), has(PanelId::Tools));
    }

    /// Foreground hooks run only when something depends on them.
    fn update_foreground_watch(&self) {
        let i = &self.cfg.current.island;
        if i.hide_in_fullscreen || i.dodge != Dodge::Off || self.cfg.current.custom.smart_pill || taskbar::enabled() {
            foreground::start(self.hwnd());
        } else {
            foreground::stop();
        }
    }

    fn compute_presence(&self) -> Presence {
        let cfg = &self.cfg.current.island;
        let screen = self.monitor.rect;
        let (fullscreen, maximized) = foreground::screen_state(&foreground::app_windows(screen), screen);
        custom_presence(fullscreen, maximized, cfg, self.cfg.current.custom.smart_pill)
    }

    fn on_foreground(&mut self) {
        let new = self.compute_presence();
        if new == self.presence {
            return;
        }
        let was_hidden = self.presence == Presence::Hidden;
        self.clear_smart_region();
        self.smart.reset();
        self.dwell = HoverDwell::default();
        self.presence = new;
        if new == Presence::Hidden {
            self.collapse();
        } else if self.size.is_popup() && self.popups.current(Self::now_ms()).is_some() {
            // A foreground change during a live popup must not erase it.
            self.show_current_popup();
        } else if self.size != SizeClass::Expanded {
            // Coming back from hidden: jump, don't animate from a stale shape.
            self.restore_closed(!was_hidden);
        }
        self.apply_visibility();
        self.update_bars();
    }

    /// Cursor poll: hover dwell opens the island; follows the cursor across
    /// monitors while closed; collapses if the cursor left without a leave event.
    fn on_poll(&mut self) {
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_err() {
            return;
        }
        // A capture can be lost while a topmost, non-activating window opens.
        if self.smart_open_press && unsafe{windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(windows::Win32::UI::Input::KeyboardAndMouse::VK_LBUTTON.0 as i32)}>=0{
            self.smart_open_press=false;
            unsafe{let _=ReleaseCapture();}
        }
        if self.dragging.is_some() || self.bar_drag.is_some() || self.tab_drag.is_some() || self.pressed_in || self.smart_open_press || self.picker.is_some() {
            return;
        }
        let inside = self.hot_zone().contains(pt.x, pt.y);
        let now = unsafe { GetTickCount64() };
        let delay = self.cfg.current.island.hover_delay_ms;
        if self.size == SizeClass::Expanded {
            self.dwell.update(inside, now, delay);
            if inside {
                self.held_until = None;
            }
            if !inside && !self.collapse_pending && !held_open(self.held_until, now) && !self.panels[self.active].holds_open() {
                self.schedule_collapse();
            }
            return;
        }
        if matches!(self.popups.current(now), Some(PopupKind::SmartReminder { .. })) && self.size.is_popup() { return; }
        let smart = self.presence == Presence::Smart && !self.size.is_popup();
        if smart {
            self.arm_smart_line();
            let inside_pill = self.smart_hover_zone().contains(pt.x, pt.y);
            let c = &self.cfg.current.custom;
            if self.smart.update(inside_pill, now, c.smart_collapse_ms.min(1000), c.smart_restore_ms.min(1500)) {
                self.refresh_rest();
            }
            self.dwell.update(false, now, delay);
        } else if self.dwell.update(inside, now, delay) {
            self.pick_first_tab();
            let ids: Vec<PanelId> = self.panels.iter().map(|p| p.id()).collect();
            self.active = tab_on_open(self.popups.current(now), &ids, self.active);
            self.expand();
            return;
        }
        if !self.waiting.is_empty() {
            self.show_waiting();
        }
        let follow = self.cfg.current.general.follow == FollowMode::Follow;
        if follow && self.monitor_count > 1 && !inside {
            if let Some(m) = monitors::cursor_monitor() {
                if m.id != self.monitor.id {
                    self.refresh_monitor();
                    self.on_foreground();
                }
            }
        }
    }

    fn schedule_collapse(&mut self) {
        self.collapse_pending = true;
        let delay = self.cfg.current.island.collapse_delay_ms;
        unsafe {
            SetTimer(Some(self.hwnd()), TIMER_COLLAPSE, delay, None);
        }
    }

    fn open_settings(&self) {
        crate::settings::window::open(&self.dev);
        // For the card of the theme made from it.
        crate::wallpaper::colours::look(false, self.tx.clone());
    }

    fn run_tray(&mut self, cmd: TrayCommand) {
        match cmd {
            TrayCommand::OpenSettings => self.open_settings(),
            TrayCommand::TogglePause => self.set_paused(!self.paused),
            TrayCommand::Restart => unsafe {
                // Release the single-instance mutex so the new copy can start.
                let _ = CloseHandle(self.mutex);
                self.mutex = HANDLE::default();
                if let Ok(exe) = std::env::current_exe() {
                    let _ = std::process::Command::new(exe).spawn();
                }
                self.quit();
            },
            TrayCommand::Quit => self.quit(),
            TrayCommand::Update => self.install_update(),
            TrayCommand::ShowWindowsTaskbar => match crate::settings::edit::save_key("taskbar", "enabled", "false") {
                // Act at once; the config watcher's reload then finds nothing to change.
                Ok(cfg) => taskbar::sync(&cfg, &self.dev, &self.tx),
                Err(e) => {
                    log::debug(&format!("taskbar off failed: {e}"));
                    self.push_popup(PopupKind::Error(e));
                }
            },
        }
    }

    /// The setup takes over, and starts the new version.
    fn install_update(&mut self) {
        match update::install() {
            Ok(()) => self.quit(),
            Err(e) => self.push_popup(PopupKind::Error(e)),
        }
    }

    fn on_update(&mut self, s: Status) {
        let version = match &s {
            Status::Upstream { version, .. } => version.clone(),
            _ => String::new(),
        };
        if update::note(s) && self.cfg.current.custom.notify_upstream_updates {
            self.note(GLYPH_UPDATE, "Upstream update available", &format!("v{version}: custom integration required. See Settings."));
        }
        crate::settings::window::refresh();
        self.redraw();
    }

    /// Notifications were set up, or not.
    fn on_identity(&mut self, how: &Outcome) {
        match how {
            // It counts from the next start on.
            Outcome::Done => self.run_tray(TrayCommand::Restart),
            Outcome::Declined => self.note(GLYPH_BELL_OFF, tr("Not set up"), tr("Permission wasn't given")),
            Outcome::Failed(e) => self.push_popup(PopupKind::Error(trf("Notifications couldn't be set up: {}", &[e]))),
        }
    }

    /// Not at once: destroying the window frees what is running here.
    fn quit(&self) {
        unsafe {
            let _ = PostMessageW(Some(self.hwnd()), WM_APP_QUIT, WPARAM(0), LPARAM(0));
        }
    }

    /// The tray icon's menu, at the cursor.
    fn show_app_menu(&mut self) {
        if let Some(cmd) = self.tray.show_menu(self.paused, taskbar::enabled(), matches!(update::status(), Status::Ready(_)), crate::window::tray::wants_dark_menu(self.cfg.current.active_theme())) {
            self.run_tray(cmd);
        }
    }

    fn track_leave(&mut self) {
        if self.tracking_leave {
            return;
        }
        let mut tme = TRACKMOUSEEVENT {
            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: self.hwnd(),
            dwHoverTime: 0,
        };
        self.tracking_leave = unsafe { TrackMouseEvent(&mut tme).is_ok() };
    }

    /// The area that counts as "on the island" right now.
    fn hot_zone(&self) -> RectI {
        if self.size == SizeClass::Expanded {
            hover_zone(self.target_rect, self.area.top)
        } else {
            let px = |d: f32| (d * self.monitor.scale).round() as i32;
            catch_zone(self.target_rect, self.area.top, self.monitor.rect.top, px(BAR_CLEAR_DIP), px(BAR_CATCH_DIP))
        }
    }

    fn cursor_inside(&self) -> bool {
        let mut pt = POINT::default();
        unsafe { GetCursorPos(&mut pt).is_ok() && self.hot_zone().contains(pt.x, pt.y) }
    }

    /// Makes the field show `want` where the composition was: Backspace
    /// over the part that changed, then the rest typed, as keys would.
    fn ime_retype(&mut self, want: &str) {
        let (back, add) = ime_steps(&self.ime_typed, want);
        let mut changed = false;
        for _ in 0..back {
            changed |= self.with_active(|p, ctx| p.on_key(VK_BACK, ctx));
            changed |= self.with_active(|p, ctx| p.on_char('\u{8}', ctx));
        }
        for c in add.chars() {
            changed |= self.with_active(|p, ctx| p.on_char(c, ctx));
        }
        self.ime_typed = want.to_string();
        if changed {
            self.redraw();
        }
    }

    /// Returns `Some` when the message was fully handled.
    pub fn handle_message(&mut self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match msg {
            // The stable adaptive frame is wider than the expanded menu. Do not
            // intercept input in its invisible margins.
            windows::Win32::UI::WindowsAndMessaging::WM_NCHITTEST if self.adaptive_lyrics() && self.size==SizeClass::Expanded => {
                let x=(lparam.0 & 0xFFFF) as i16 as i32;
                let y=((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                if !self.target_rect.contains(x,y) { Some(LRESULT(-1)) } else { None }
            }
            crate::events::WM_APP_CONFIG_REFRESH => { self.reload_config(); Some(LRESULT(0)) }
            WM_APP_EVENT => {
                while let Ok(e) = self.rx.try_recv() {
                    self.on_event(e);
                }
                Some(LRESULT(0))
            }
            WM_SETTINGCHANGE => {
                // Transparency effects switched on/off: glass or dense tint.
                self.set_island_theme();
                if wparam.0 == SPI_SETDESKWALLPAPER.0 as usize {
                    self.look_at_wallpaper(true);
                }
                // A bar along the top came, went or moved: the island goes below it.
                if wparam.0 == windows::Win32::UI::WindowsAndMessaging::SPI_SETWORKAREA.0 as usize {
                    self.follow_work_area();
                }
                None
            }
            WM_APP_SHOW => {
                self.set_paused(false);
                if wparam.0 == 1 {
                    self.open_settings();
                }
                Some(LRESULT(0))
            }
            WM_APP_ANIM_DONE => {
                self.finish_shrink();
                Some(LRESULT(0))
            }
            WM_APP_FOREGROUND => {
                // Once more in a moment: some change after they have said so.
                self.recheck_looks = RECHECK_LOOKS;
                unsafe {
                    SetTimer(Some(self.hwnd()), TIMER_SETTLE, SETTLE_MS, None);
                    SetTimer(Some(self.hwnd()), TIMER_RECHECK, RECHECK_MS, None);
                }
                self.on_foreground();
                taskbar::on_foreground();
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN if self.smart_clickable() => {
                self.pick_first_tab();
                self.expand();
                if self.size==SizeClass::Expanded{self.smart_open_press=true;unsafe{SetCapture(self.hwnd());}}
                Some(LRESULT(0))
            },
            WM_LBUTTONDOWN if self.size == SizeClass::Expanded && !touch::from_finger() && self.grab_bar(lparam) => Some(LRESULT(0)),
            WM_MOUSEMOVE if self.bar_drag.is_some() => {
                let (x, y) = self.dip_from_lparam(lparam);
                self.drag_bar(x, y);
                Some(LRESULT(0))
            }
            WM_LBUTTONUP if self.bar_drag.is_some() => {
                self.bar_drag = None;
                unsafe {
                    let _ = ReleaseCapture();
                }
                if !self.cursor_inside() {
                    self.schedule_collapse();
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN => {
                self.smart_open_press=false;
                let (x, y) = self.dip_from_lparam(lparam);
                if self.size == SizeClass::Expanded && self.panels[self.active].id()==PanelId::Music {
                    if let Some(Action::LyricsDelay(delta)) = hit_test(&self.hits,x,y).map(|h|h.action.clone()) {
                        if delta != 0 {
                            let track=self.panels[self.active].compact_track();
                            self.lyric_repeat=Some((delta,track));
                            unsafe { SetCapture(self.hwnd()); SetTimer(Some(self.hwnd()),TIMER_LYRIC_REPEAT,400,None); }
                            self.panel_action(&Action::LyricsDelay(delta));
                            return Some(LRESULT(0));
                        }
                    }
                }
                // A mouse may drag a tab; a finger swipes between them.
                if self.size == SizeClass::Expanded && y < TAB_ROW_HEIGHT && !touch::from_finger() {
                    if let Some(Action::SelectTab(id)) = hit_test(&self.hits, x, y).map(|h| h.action.clone()) {
                        self.tab_drag = Some((id, x, false));
                        self.press = None;
                        self.touch = None;
                        unsafe {
                            SetCapture(self.hwnd());
                        }
                        return Some(LRESULT(0));
                    }
                }
                if let Some(h) = hit_test(&self.hits, x, y).filter(|h| h.drag).cloned() {
                    unsafe {
                        SetCapture(self.hwnd());
                    }
                    self.dragging = Some((h.rect, h.action.clone()));
                    self.drag_to(x, false);
                }
                self.press = hit_test(&self.hits, x, y).and_then(|h| drag_out(&h.action)).map(|a| (x, y, a));
                if self.dragging.is_none() && self.size == SizeClass::Expanded && self.with_active(|p, ctx| p.on_press(x, y, ctx)) {
                    unsafe {
                        SetCapture(self.hwnd());
                    }
                    self.pressed_in = true;
                    self.redraw();
                }
                self.touch = None;
                // A finger may swipe or scroll: it doesn't drag items out.
                if self.size == SizeClass::Expanded && self.dragging.is_none() && !self.pressed_in && touch::from_finger() {
                    self.press = None;
                    self.touch = Some(TouchDrag::new(x, y, y < TAB_ROW_HEIGHT));
                    unsafe {
                        SetCapture(self.hwnd());
                    }
                }
                Some(LRESULT(0))
            }
            WM_CLIPBOARDUPDATE => {
                unsafe {
                    SetTimer(Some(self.hwnd()), TIMER_CLIP, CLIP_SETTLE_MS, None);
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_SCROLL => {
                self.scroll_step();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_AREA => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_AREA);
                }
                self.follow_work_area();
                None
            }
            WM_TIMER if wparam.0 == TIMER_INDICATOR => {
                self.redraw();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_IDLE => {
                // The next minute (redrawing sets the timer again).
                self.redraw();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_RECHECK => {
                self.recheck_looks = self.recheck_looks.saturating_sub(1);
                if self.recheck_looks == 0 {
                    unsafe {
                        let _ = KillTimer(Some(self.hwnd()), TIMER_RECHECK);
                    }
                }
                self.on_foreground();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_SETTLE => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_SETTLE);
                }
                self.on_foreground();
                taskbar::on_foreground();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_DAILY => {
                self.route_to_panels(&AppEvent::DailyWallpaper);
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_CLIP => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_CLIP);
                }
                self.route_to_panels(&AppEvent::ClipboardChanged);
                Some(LRESULT(0))
            }
            WM_CHAR if self.size == SizeClass::Expanded => {
                let c = joined(&mut self.half_char, wparam.0 as u16);
                if c.is_some_and(|c| self.with_active(|p, ctx| p.on_char(c, ctx))) {
                    self.redraw();
                }
                Some(LRESULT(0))
            }
            // A keyboard that composes shows what it puts together in a box of
            // its own, away from our drawn field. The box is turned off and
            // the composition is typed into the field as it changes.
            WM_IME_SETCONTEXT => {
                let lp = LPARAM(lparam.0 & !(ISC_SHOWUICOMPOSITIONWINDOW as isize));
                Some(unsafe { DefWindowProcW(self.hwnd(), msg, wparam, lp) })
            }
            WM_IME_STARTCOMPOSITION if self.size == SizeClass::Expanded => {
                self.ime_typed.clear();
                Some(LRESULT(0))
            }
            WM_IME_COMPOSITION if self.size == SizeClass::Expanded => {
                let flags = lparam.0 as u32;
                if flags & GCS_RESULTSTR.0 != 0 {
                    let done = ime_string(self.hwnd(), GCS_RESULTSTR);
                    self.ime_retype(&done);
                    self.ime_typed.clear();
                }
                if flags & GCS_COMPSTR.0 != 0 || flags & GCS_RESULTSTR.0 == 0 {
                    // Nothing named: the composition was taken back.
                    let now = if flags & GCS_COMPSTR.0 != 0 { ime_string(self.hwnd(), GCS_COMPSTR) } else { String::new() };
                    self.ime_retype(&now);
                }
                Some(LRESULT(0))
            }
            WM_IME_ENDCOMPOSITION if self.size == SizeClass::Expanded => {
                // Ended with nothing given: what was shown goes.
                self.ime_retype("");
                Some(LRESULT(0))
            }
            WM_APP_PREVIEW => {
                if let (Some(p), Some(s)) = (&mut self.preview, Signal::from_id(wparam.0)) {
                    p.on_signal(s, lparam, &self.dev, self.cfg.current.active_theme());
                }
                Some(LRESULT(0))
            }
            WM_APP_PICKER => {
                if let Some(s) = picker::Signal::from_id(wparam.0) {
                    self.on_picker(s, lparam);
                }
                Some(LRESULT(0))
            }
            WM_CLOSE => {
                // Alt+F4 while typing in the island.
                self.collapse();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_KEYS => {
                self.update_hotkeys();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_SHOT => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_SHOT);
                }
                self.take_shot(self.shot_whole);
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_PREVIEW => {
                if let Some(p) = &mut self.preview {
                    p.on_timer();
                }
                Some(LRESULT(0))
            }
            WM_HOTKEY => {
                match Job::from_id(wparam.0) {
                    Some(Job::Search) if self.picker.is_none() => self.toggle_search(),
                    Some(Job::Screenshot) => self.take_shot(false),
                    _ => {}
                }
                Some(LRESULT(0))
            }
            WM_KEYDOWN if self.size == SizeClass::Expanded => {
                let key = VIRTUAL_KEY(wparam.0 as u16);
                if self.with_active(|p, ctx| p.on_key(key, ctx)) {
                    self.redraw();
                }
                Some(LRESULT(0))
            }
            // Alt let go after Alt+Space: no menu to go into.
            WM_SYSKEYUP | WM_SYSCHAR if self.size == SizeClass::Expanded => Some(LRESULT(0)),
            // Sideways (a tilted wheel, two fingers on a touchpad) goes from tab
            // to tab anywhere on the island: right is the next one.
            WM_MOUSEHWHEEL if self.size == SizeClass::Expanded => {
                self.turn_tabs(((wparam.0 >> 16) & 0xFFFF) as i16 as i32);
                Some(LRESULT(0))
            }
            WM_MOUSEWHEEL if self.size == SizeClass::Expanded => {
                let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as i32;
                // The wheel tells where on the screen, everything else where in the window.
                let (sx, sy) = ((lparam.0 & 0xFFFF) as i16 as i32, ((lparam.0 >> 16) & 0xFFFF) as i16 as i32);
                let s = self.monitor.scale;
                let (x, y) = ((sx - self.target_rect.left) as f32 / s, (sy - self.target_rect.top) as f32 / s);
                if delta != 0 && matches!(hit_test(&self.hits,x,y).map(|h| &h.action),Some(Action::LyricsDelay(0))) {
                    self.panel_action(&Action::LyricsDelay(delta.signum()*1000));
                    return Some(LRESULT(0));
                }
                // Over the tabs it goes from tab to tab: down is the next one.
                if y < TAB_ROW_HEIGHT {
                    self.turn_tabs(-delta);
                    return Some(LRESULT(0));
                }
                self.panels[self.active].on_hover(x, y);
                if self.panels[self.active].smooth_wheel() && self.scroll.is_some_and(|i| i.max() > 0.5 && i.over(x, y)) && crate::ui::hover::animations_on() {
                    // Turning back drops what was left of the other way.
                    if (delta as f32).signum() != self.wheel_pending.signum() {
                        self.wheel_pending = 0.0;
                        self.wheel_carry = 0.0;
                    }
                    self.wheel_pending += delta as f32;
                    unsafe {
                        SetTimer(Some(self.hwnd()), TIMER_SCROLL, SCROLL_FRAME_MS, None);
                    }
                    return Some(LRESULT(0));
                }
                if self.panels[self.active].on_wheel(delta) {
                    self.redraw();
                }
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE if self.touch.is_some() => {
                // A finger still down keeps the island open.
                self.collapse_pending = false;
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_COLLAPSE);
                }
                let (x, y) = self.dip_from_lparam(lparam);
                let notches = self.touch.as_mut().map_or(0, |t| t.move_to(x, y));
                if notches != 0 && y >= TAB_ROW_HEIGHT {
                    self.panels[self.active].on_hover(x, y);
                    if self.panels[self.active].on_wheel(notches) {
                        self.redraw();
                    }
                }
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE if self.press.is_some() => {
                let (x, y) = self.dip_from_lparam(lparam);
                if let Some((_, _, a)) = self.press.take_if(|(px, py, _)| (x - *px).hypot(y - *py) >= DRAG_START_DIP) {
                    self.panel_action(&a);
                }
                Some(LRESULT(0))
            }
            // Taken away (another window came up): no button-up follows.
            WM_CAPTURECHANGED => {
                self.stop_lyric_repeat();
                self.smart_open_press=false;
                self.end_tab_drag();
                if std::mem::take(&mut self.pressed_in) && self.with_active(|p, ctx| p.on_press_end(false, ctx)) {
                    self.redraw();
                }
                self.dragging = None;
                let bar_released = self.bar_drag.take().is_some();
                self.press = None;
                // A finger kept the island open; with it gone, close as a
                // pointer that left would.
                if (self.touch.take().is_some() || bar_released) && !self.cursor_inside() {
                    self.schedule_collapse();
                }
                None
            }
            WM_MOUSEMOVE if self.tab_drag.is_some() => {
                let (x, _) = self.dip_from_lparam(lparam);
                self.drag_tab(x);
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE if self.pressed_in => {
                let (x, y) = self.dip_from_lparam(lparam);
                self.panels[self.active].on_press_move(x, y);
                self.redraw();
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE if self.dragging.is_some() => {
                let (x, _) = self.dip_from_lparam(lparam);
                self.drag_to(x, false);
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE => {
                self.collapse_pending = false;
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_COLLAPSE);
                }
                self.track_leave();
                if self.size == SizeClass::Expanded && !touch::from_finger() {
                    let (x, y) = self.dip_from_lparam(lparam);
                    self.hover.set_pointer(Some((x, y)));
                    self.apply_hover();
                    // The pointer over a scrolling tab shows its bar.
                    if self.scroll.is_some_and(|i| i.over(x, y)) && Self::now_ms().saturating_sub(self.bar_woke) > BAR_WAKE_MS {
                        self.sync_scrollbar(self.scroll, true);
                    }
                }
                Some(LRESULT(0))
            }
            WM_MOUSELEAVE => {
                self.tracking_leave = false;
                self.hover.set_pointer(None);
                self.apply_hover();
                self.schedule_collapse();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_COLLAPSE => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_COLLAPSE);
                }
                self.collapse_pending = false;
                if self.tab_drag.is_none() && self.bar_drag.is_none() && !self.cursor_inside() && !self.panels[self.active].holds_open() {
                    self.collapse();
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_POLL => {
                self.on_poll();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_POPUP => {
                self.show_current_popup();
                Some(LRESULT(0))
            }
            WM_INPUT => {
                if let Some(on) = sources::caps_lock_from_raw_input(lparam) {
                    self.on_event(AppEvent::CapsLock(on));
                }
                // DefWindowProc must still run for WM_INPUT cleanup.
                None
            }
            WM_POWERBROADCAST => {
                if let Some(b) = sources::brightness_from_broadcast(wparam, lparam) {
                    if self.brightness_primed {
                        self.on_event(AppEvent::Brightness(b));
                    }
                    self.brightness_primed = true;
                }
                Some(LRESULT(1))
            }
            WM_LBUTTONUP if self.lyric_repeat.is_some() => {
                self.stop_lyric_repeat();
                unsafe { let _ = ReleaseCapture(); }
                if !self.cursor_inside() { self.schedule_collapse(); }
                Some(LRESULT(0))
            }
            WM_LBUTTONUP if self.smart_open_press=>{
                self.smart_open_press=false;
                unsafe{let _=ReleaseCapture();}
                Some(LRESULT(0))
            }
            WM_LBUTTONUP if self.smart_clickable() => {
                self.pick_first_tab();
                self.expand();
                Some(LRESULT(0))
            }
            WM_LBUTTONUP if self.size.is_popup() => {
                if let Some(PopupKind::SmartReminder { id, .. }) = self.popups.current(Self::now_ms()).cloned() {
                    let (x,y) = self.dip_from_lparam(lparam);
                    if let Some(hit) = hit_test(&self.hits, x, y).cloned() {
                        if let Action::Reminder(a) = hit.action {
                            crate::reminders::popup_action(a);
                            if !crate::reminders::is_due(id) {
                                self.popups.dismiss_smart(id, Self::now_ms());
                                self.dwell.block_until_leave();
                                if self.popups.current(Self::now_ms()).is_some() {self.show_current_popup();}
                                else {
                                    unsafe { let _ = KillTimer(Some(self.hwnd()), TIMER_POPUP); }
                                    overlay::set_click_through(self.hwnd(), true);
                                    self.close_popup();
                                }
                            } else { self.redraw(); }
                        }
                    }
                    return Some(LRESULT(0));
                }
                if let Some(id) = app_of_popup(self.popups.current(Self::now_ms())).map(str::to_owned) {
                    // Checked and opened as a shell item, never as a command line.
                    crate::taskbar::pins::launch_app(&id);
                    self.waiting.extend(self.popups.clear());
                    unsafe {
                        let _ = KillTimer(Some(self.hwnd()), TIMER_POPUP);
                    }
                    overlay::set_click_through(self.hwnd(), true);
                    // The app is coming: the island doesn't open under the pointer.
                    self.dwell.block_until_leave();
                    self.close_popup();
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONUP => {
                if self.tab_drag.is_some() {
                    // Saved before letting go, as with sliders below.
                    let moved = self.end_tab_drag();
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    if !moved {
                        let (x, y) = self.island_px(lparam);
                        self.on_click(x, y);
                    } else if !self.cursor_inside() {
                        self.schedule_collapse();
                    }
                    return Some(LRESULT(0));
                }
                if let Some(t) = self.touch.take() {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    let (x, y) = self.dip_from_lparam(lparam);
                    let lift = t.lift(x, y);
                    match lift {
                        Lift::Tap => {}
                        Lift::NextTab => self.turn_tabs(WHEEL_NOTCH),
                        Lift::PreviousTab => self.turn_tabs(-WHEEL_NOTCH),
                        Lift::Close => self.collapse(),
                        Lift::Nothing => {}
                    }
                    // The finger held the close back; lifted off the island,
                    // it closes as a pointer that left would.
                    if !matches!(lift, Lift::Close) && !self.cursor_inside() {
                        self.schedule_collapse();
                    }
                    if t.moved() {
                        self.press = None;
                        return Some(LRESULT(0));
                    }
                }
                if self.dragging.is_some() {
                    // Finished before letting go: that runs WM_CAPTURECHANGED
                    // at once, which drops the drag.
                    let (x, _) = self.dip_from_lparam(lparam);
                    self.drag_to(x, true);
                    self.dragging = None;
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    return Some(LRESULT(0));
                }
                self.press = None;
                if std::mem::take(&mut self.pressed_in) {
                    let redraw = self.with_active(|p, ctx| p.on_press_end(true, ctx));
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    if redraw {
                        self.redraw();
                    }
                    return Some(LRESULT(0));
                }
                let (x, y) = self.island_px(lparam);
                self.on_click(x, y);
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_REMINDERS => {
                self.tick_reminders();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_LYRIC_REPEAT => {
                if let Some((delta,track)) = self.lyric_repeat.clone() {
                    if self.size==SizeClass::Expanded && self.panels[self.active].id()==PanelId::Music
                        && self.panels[self.active].compact_track()==track
                        && unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(windows::Win32::UI::Input::KeyboardAndMouse::VK_LBUTTON.0 as i32) } < 0 {
                        self.panel_action(&Action::LyricsDelay(delta.signum()*1000));
                        unsafe { SetTimer(Some(self.hwnd()),TIMER_LYRIC_REPEAT,180,None); }
                    } else {
                        self.stop_lyric_repeat();
                        unsafe { let _ = ReleaseCapture(); }
                    }
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_LYRICS => {
                self.on_lyric_tick();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_TICK => {
                if self.size == SizeClass::Expanded {
                    self.redraw();
                }
                Some(LRESULT(0))
            }
            // The tray icon's menu, also when that icon is hidden (#22).
            WM_RBUTTONUP => {
                self.show_app_menu();
                Some(LRESULT(0))
            }
            WM_APP_TRAY => {
                let mouse = (lparam.0 as u32) & 0xFFFF;
                if mouse == WM_RBUTTONUP || mouse == WM_LBUTTONUP {
                    self.show_app_menu();
                }
                Some(LRESULT(0))
            }
            WM_DISPLAYCHANGE | WM_DPICHANGED => {
                self.picker = None;
                self.refresh_monitor();
                self.on_foreground();
                taskbar::on_displays_changed();
                Some(LRESULT(0))
            }
            m if m == self.taskbar_created && m != 0 => {
                self.tray.readd();
                popup::osd::watch();
                Some(LRESULT(0))
            }
            _ => None,
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        taskbar::shutdown();
        tools::convert::end();
        foreground::stop();
        popup::osd::stop();
        if let Some(h) = self.brightness.take() {
            sources::unregister_brightness(h);
        }
        if !self.mutex.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.mutex);
            }
        }
    }
}

/// The composing keyboard's string of this kind (what it is putting
/// together, or what it gives).
fn ime_string(hwnd: HWND, kind: IME_COMPOSITION_STRING) -> String {
    unsafe {
        let ctx = ImmGetContext(hwnd);
        if ctx.is_invalid() {
            return String::new();
        }
        let bytes = ImmGetCompositionStringW(ctx, kind, None, 0);
        let mut buf = vec![0u16; (bytes.max(0) as usize).div_ceil(2)];
        if !buf.is_empty() {
            ImmGetCompositionStringW(ctx, kind, Some(buf.as_mut_ptr().cast()), bytes as u32);
        }
        let _ = ImmReleaseContext(hwnd, ctx);
        String::from_utf16_lossy(&buf)
    }
}

/// How to get from what is typed (`shown`) to `want`: how many characters
/// to take back, then what to type. Only the part that differs is redone.
fn ime_steps(shown: &str, want: &str) -> (usize, String) {
    let same = shown.chars().zip(want.chars()).take_while(|(a, b)| a == b).count();
    (shown.chars().count() - same, want.chars().skip(same).collect())
}

/// The character a `WM_CHAR` completes: some (emoji) come as two.
fn joined(half: &mut Option<u16>, unit: u16) -> Option<char> {
    let first = half.take();
    if (0xD800..0xDC00).contains(&unit) {
        *half = Some(unit);
        return None;
    }
    char::decode_utf16(first.into_iter().chain([unit])).last()?.ok()
}

fn choose_monitor(cfg: &Config) -> Option<MonitorInfo> {
    let list = monitors::enumerate();
    let cursor = monitors::cursor_monitor().map(|m| m.id);
    monitors::pick_monitor(cfg.general.follow, cfg.general.fixed_monitor.as_deref(), cursor.as_deref(), &list).cloned()
}

/// Opens config.toml in the default editor, creating an empty one if missing.
fn open_settings_file() {
    let path = config::config_path();
    if !path.exists() {
        let _ = std::fs::write(&path, "# PixelPerch settings. Empty = all defaults. See README for every option.\n");
    }
    unsafe {
        ShellExecuteW(None, w!("open"), &HSTRING::from(path.as_os_str()), None, None, SW_SHOWNORMAL);
    }
}

/// Loads config at startup; on error returns defaults plus the error.
pub fn load_startup_config() -> (Config, Option<config::ConfigError>) {
    match config::parse(&read_config_text()) {
        Ok(c) => (c, None),
        Err(e) => (Config::default(), Some(e)),
    }
}

/// How long the notch, opened from the dock, waits for the pointer.
const DOCK_HOLD_MS: u64 = 5_000;

/// Whether an island opened from the dock is still waiting for the pointer.
fn held_open(until: Option<u64>, now: u64) -> bool {
    until.is_some_and(|t| now < t)
}

/// The tab to open with `active` last used, and whether the calendar stands
/// in for Music: it does while nothing plays, until music is back.
fn first_tab(active: usize, music: Option<usize>, calendar: Option<usize>, playing: bool, stood_in: bool) -> (usize, bool) {
    match (music, calendar) {
        (Some(m), Some(c)) if active == m && !playing => (c, true),
        (Some(m), Some(c)) if active == c && playing && stood_in => (m, false),
        _ => (active, stood_in),
    }
}

/// What a click on the dock's battery opens.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ControlsAction {
    /// The notch, on its Quick Controls tab.
    Notch,
    /// Windows' quick settings (Win+A).
    WindowsQuickSettings,
}

/// `notch_can`: the notch has its Quick Controls tab and can open now.
fn controls_action(notch_can: bool) -> ControlsAction {
    if notch_can { ControlsAction::Notch } else { ControlsAction::WindowsQuickSettings }
}

/// The music's colour the island takes (`[music] tint`): closed only, so
/// the open island's text stays easy to read whatever the colour.
/// Whether the island is solid: asked for, and closed (open, it stays glass).
fn solid_closed(on: bool, size: SizeClass) -> bool {
    on && size != SizeClass::Expanded
}

/// `theme` with its tint as one solid colour.
fn solid_of(theme: crate::config::Theme) -> crate::config::Theme {
    let crate::config::Rgba(r, g, b, _) = theme.tint;
    crate::config::Theme { backdrop: crate::config::Backdrop::Solid, tint: crate::config::Rgba(r, g, b, 0xFF), ..theme }
}

/// The thin line's glow: the music's colour, only when the island is asked
/// to take it (Settings, Music); otherwise it keeps its own colour (#7).
fn slim_glow(music: Option<crate::config::Rgba>, on: bool) -> Option<crate::config::Rgba> {
    music.filter(|_| on).map(|c| crate::config::Rgba(c.0, c.1, c.2, 0xCC))
}

fn music_colour(live: Option<crate::config::Rgba>, on: bool, size: SizeClass) -> Option<crate::config::Rgba> {
    live.filter(|_| on && size != SizeClass::Expanded)
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_unread_badge_is_a_small_pill_centred_on_its_line() {
        // #73: smaller than the old 11 pt dot's line, round for one digit.
        let one = strip_badge_rect(10.0, 17.0, 5.0);
        assert_eq!((one.w, one.h), (STRIP_BADGE_H, STRIP_BADGE_H));
        assert!((one.y + one.h / 2.0 - 17.0).abs() < 0.01);
        let two = strip_badge_rect(10.0, 17.0, 11.0);
        assert!(two.w > two.h, "\"9+\" is a pill");
        assert_eq!(two.x, 10.0);
    }

    use super::*;
    #[test]
    fn a_composition_is_retyped_only_where_it_changed() {
        // Telex: "vie" then "viee" shows "viê", then "vieet" gives "viêt".
        assert_eq!(ime_steps("", "vie"), (0, "vie".into()));
        assert_eq!(ime_steps("vie", "viê"), (1, "ê".into()));
        assert_eq!(ime_steps("viê", "viêt"), (0, "t".into()));
        assert_eq!(ime_steps("viêt", "việt"), (2, "ệt".into()));
        assert_eq!(ime_steps("việt", ""), (4, String::new()));
        assert_eq!(ime_steps("abc", "abc"), (0, String::new()));
    }

    use crate::config::Rgba;

    #[test]
    fn the_tray_icon_can_be_hidden_with_or_without_the_dock() {
        let mut cfg = Config::default();
        cfg.general.show_tray_icon = false;
        // A right-click on the island has its menu (#22).
        assert!(!tray_visible(&cfg));
        cfg.general.show_tray_icon = true;
        assert!(tray_visible(&cfg));
    }

    #[test]
    fn the_thin_line_takes_the_music_colour_only_when_asked() {
        let song = Rgba(0xE0, 0xE0, 0xE0, 0xFF);
        assert_eq!(slim_glow(Some(song), true), Some(Rgba(0xE0, 0xE0, 0xE0, 0xCC)));
        assert_eq!(slim_glow(Some(song), false), None, "off: the line keeps the island's own colour");
        assert_eq!(slim_glow(None, true), None, "nothing playing");
    }

    fn notice(aumid: &str) -> PopupKind {
        PopupKind::Notification { app: "App".into(), title: "Hi".into(), aumid: aumid.into(), body: String::new() }
    }

    #[test]
    fn a_notification_showing_opens_the_island_on_its_tab() {
        let ids = [PanelId::Music, PanelId::Notifications];
        assert_eq!(tab_on_open(Some(&notice("a.b")), &ids, 0), 1);
        assert_eq!(tab_on_open(Some(&PopupKind::Error("x".into())), &ids, 0), 0, "other popups keep the tab");
        assert_eq!(tab_on_open(None, &ids, 0), 0);
        assert_eq!(tab_on_open(Some(&notice("a.b")), &[PanelId::Music], 0), 0, "no tab to show it in");
    }

    #[test]
    fn a_click_on_a_notification_opens_the_app_it_came_from() {
        assert_eq!(app_of_popup(Some(&notice("com.squirrel.Discord.Discord"))), Some("com.squirrel.Discord.Discord"));
        assert_eq!(app_of_popup(Some(&notice(""))), None, "nothing known to open");
        assert_eq!(app_of_popup(Some(&PopupKind::Error("x".into()))), None);
        assert_eq!(app_of_popup(None), None);
    }

    #[test]
    fn windows_quick_settings_on_the_battery_takes_the_controls_tab_off_the_island() {
        use crate::config::BatteryOpens;
        let mut cfg = Config::default();
        assert!(panel_ids(&cfg).contains(&PanelId::Controls));
        cfg.taskbar.battery = BatteryOpens::Windows;
        // With the dock off, the battery button isn't there: the tab stays.
        assert!(panel_ids(&cfg).contains(&PanelId::Controls));
        cfg.taskbar.enabled = true;
        let ids = panel_ids(&cfg);
        assert!(!ids.contains(&PanelId::Controls));
        assert_eq!(ids.len(), panel_ids(&Config::default()).len() - 1);
    }

    #[test]
    fn a_solid_closed_island_hides_what_is_behind_but_the_open_one_stays_glass() {
        use crate::config::{Backdrop, Rgba, Theme};
        for size in [SizeClass::Slim, SizeClass::Idle, SizeClass::Collapsed] {
            assert!(solid_closed(true, size));
            assert!(!solid_closed(false, size));
        }
        assert!(!solid_closed(true, SizeClass::Expanded));
        let glass = Theme { tint: Rgba(0x20, 0x30, 0x40, 0x80), ..Theme::default() };
        let s = solid_of(glass.clone());
        assert_eq!((s.backdrop, s.tint), (Backdrop::Solid, Rgba(0x20, 0x30, 0x40, 0xFF)));
        assert_eq!(s.text, glass.text);
    }

    #[test]
    fn the_music_colour_is_on_the_closed_island_only() {
        let c = Some(Rgba(250, 250, 250, 255));
        for size in [SizeClass::Slim, SizeClass::Idle, SizeClass::Collapsed, SizeClass::Level, SizeClass::Popup] {
            assert_eq!(music_colour(c, true, size), c, "{size:?}");
        }
        assert_eq!(music_colour(c, true, SizeClass::Expanded), None, "open, the text must stay easy to read");
        assert_eq!(music_colour(c, false, SizeClass::Collapsed), None, "not chosen");
        assert_eq!(music_colour(None, true, SizeClass::Collapsed), None);
    }

    #[test]
    fn notch_opened_from_the_dock_waits_for_the_pointer() {
        assert!(held_open(Some(6_000), 1_000));
        assert!(!held_open(Some(6_000), 6_000));
        assert!(!held_open(None, 1_000));
    }

    #[test]
    fn the_calendar_stands_in_for_silent_music_only() {
        let (m, c) = (Some(0), Some(1));
        assert_eq!(first_tab(0, m, c, false, false), (1, true));
        assert_eq!(first_tab(1, m, c, true, true), (0, false));
        // Picked by hand, it stays; other tabs always do.
        assert_eq!(first_tab(1, m, c, true, false), (1, false));
        assert_eq!(first_tab(4, m, c, false, false), (4, false));
        assert_eq!(first_tab(0, m, None, false, false), (0, false));
    }

    #[test]
    fn battery_opens_the_notch_tab_or_windows_quick_settings() {
        assert_eq!(controls_action(true), ControlsAction::Notch);
        assert_eq!(controls_action(false), ControlsAction::WindowsQuickSettings);
    }

    #[test]
    fn characters_that_come_in_two_are_put_together() {
        let mut half = None;
        assert_eq!(joined(&mut half, u16::from(b'a')), Some('a'));
        assert_eq!(joined(&mut half, 0xD83D), None);
        assert_eq!(joined(&mut half, 0xDC4D), Some('👍'));
        assert_eq!(joined(&mut half, 0xD83D), None);
        assert_eq!(joined(&mut half, u16::from(b'b')), Some('b'));
        assert_eq!(joined(&mut half, 0xDC4D), None);
    }

    #[test]
    fn slim_line_redraws_when_the_music_colour_changes() {
        let (a, b) = (Some(Rgba(1, 2, 3, 255)), Some(Rgba(9, 9, 9, 255)));
        assert!(needs_redraw(SizeClass::Slim, true, a, b));
        assert!(needs_redraw(SizeClass::Slim, true, None, a));
        assert!(!needs_redraw(SizeClass::Slim, true, a, a));
        assert!(needs_redraw(SizeClass::Collapsed, true, a, a));
        assert!(!needs_redraw(SizeClass::Expanded, false, a, b));
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_closed() {
        let theme = crate::config::Theme::default();
        crate::ui::painter::shot::clear("closed", 160, 30, |p| draw_idle(p, RectF { x: 0.0, y: 0.0, w: 160.0, h: 30.0 }, &theme, None, None, IndicatorLook::new(&config::CustomCfg::default(),theme.accent,0)));
    }
}