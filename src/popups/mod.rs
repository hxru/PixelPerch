//! Short popups (volume, mic, caps lock, brightness, Bluetooth, errors,
//! notifications), one at a time: levels and single words in a small pill,
//! the rest at `SizeClass::Popup`.

pub mod osd;
pub mod sources;
pub mod volume_keys;

use std::collections::VecDeque;
use std::mem::discriminant;

use crate::i18n::{tr, trf};
use crate::config::Rgba;
use crate::layout::{RectF, SizeClass};
use crate::ui::painter::{Align, Painter, TextStyle};

#[derive(Clone, Debug, PartialEq)]
pub enum PopupKind {
    Volume { level: f32, muted: bool },
    Mic(bool),
    Caps(bool),
    Brightness(u8),
    Bluetooth { name: String, battery: Option<u8> },
    /// A Bluetooth device went away (#74).
    BluetoothGone { name: String },
    /// A Wi-Fi network joined, or left (#74).
    Wifi { name: String, connected: bool },
    Error(String),
    /// The Widgets tab's timer ran out.
    Timer { minutes: u32 },
    /// A reminder from the Calendar tab.
    Reminder { what: String, when: String },
    SmartReminder { id: u64, title: String, detail: String, actions: bool, type_icon: bool, duration_ms: u64 },
    /// `aumid`: the app it came from, opened by a click (empty: unknown).
    Notification { app: String, title: String, aumid: String, body: String },
    /// Something the Tools tab has done (or couldn't do).
    Note { glyph: char, title: String, detail: String },
}

const ERROR_MS: u64 = 5000;
const TIMER_MS: u64 = 8000;
const REMINDER_MS: u64 = 12_000;
const LONG_MS: u64 = 3000;

impl PopupKind {
    /// How long this kind shows; `configured` is `popups.duration_ms`.
    fn duration(&self, configured: u64) -> u64 {
        match self {
            PopupKind::Error(_) => ERROR_MS,
            PopupKind::Timer { .. } => TIMER_MS,
            PopupKind::Reminder { .. } => REMINDER_MS,
            PopupKind::SmartReminder { duration_ms, .. } => *duration_ms,
            PopupKind::Notification { body, .. } if !body.trim().is_empty() => 5000,
            PopupKind::Bluetooth { .. } | PopupKind::BluetoothGone { .. } | PopupKind::Wifi { .. } | PopupKind::Notification { .. } | PopupKind::Note { .. } => LONG_MS,
            _ => configured,
        }
    }

    /// The island's size for it.
    pub fn size(&self) -> SizeClass {
        match self {
            PopupKind::Volume { .. } | PopupKind::Brightness(_) | PopupKind::Mic(_) | PopupKind::Caps(_) => SizeClass::Level,
            PopupKind::Bluetooth { .. } | PopupKind::BluetoothGone { .. } | PopupKind::Wifi { .. } | PopupKind::Error(_) | PopupKind::Timer { .. } | PopupKind::Reminder { .. } | PopupKind::SmartReminder { .. } | PopupKind::Notification { .. } | PopupKind::Note { .. } => {
                SizeClass::Popup
            },
        }
    }

    /// Windows has a popup of its own for it.
    pub fn doubles_windows(&self) -> bool {
        matches!(self, PopupKind::Volume { .. } | PopupKind::Brightness(_))
    }

    /// Waits until it can be seen, when the island is hidden or open.
    pub fn can_wait(&self) -> bool {
        matches!(self, PopupKind::Reminder { .. })
    }

    /// `other` takes its place; two reminders both show.
    fn same_variant(&self, other: &PopupKind) -> bool {
        if matches!(self, PopupKind::Notification { .. }) { return false; }
        discriminant(self) == discriminant(other) && (!self.can_wait() || self == other)
    }
}

/// One popup at a time. A popup of the same kind replaces the showing one
/// (or a waiting one) and restarts its timer; other kinds wait in order. A
/// waiting popup's time starts when the one before it ends.
#[derive(Default)]
pub struct PopupQueue {
    showing: Option<(PopupKind, u64)>,
    waiting: VecDeque<(PopupKind, u64)>,
}

impl PopupQueue {
    pub fn push(&mut self, k: PopupKind, now_ms: u64, duration_ms: u64) {
        let dur = k.duration(duration_ms);
        if let Some((cur, deadline)) = &mut self.showing {
            if cur.same_variant(&k) {
                *cur = k;
                *deadline = now_ms + dur;
                return;
            }
        } else {
            self.showing = Some((k, now_ms + dur));
            return;
        }
        if let Some(slot) = self.waiting.iter_mut().find(|(w, _)| w.same_variant(&k)) {
            *slot = (k, dur);
        } else {
            // Limit bursts of chat popups; the notification panel still retains every message.
            if matches!(k, PopupKind::Notification { .. }) && self.waiting.iter().filter(|(w,_)| matches!(w, PopupKind::Notification { .. })).count() >= 8 { return; }
            self.waiting.push_back((k, dur));
        }
    }

    /// The popup to show at `now_ms`, advancing past expired ones.
    pub fn current(&mut self, now_ms: u64) -> Option<&PopupKind> {
        while let Some((_, deadline)) = self.showing {
            if now_ms < deadline {
                break;
            }
            self.showing = self.waiting.pop_front().map(|(k, d)| (k, deadline + d));
        }
        self.showing.as_ref().map(|(k, _)| k)
    }

    /// Dismiss only this reminder; preserve other popup types and their queue.
    pub fn dismiss_smart(&mut self, id: u64, now: u64) {
        let matches_id = |k: &PopupKind| matches!(k, PopupKind::SmartReminder { id: i, .. } if *i == id);
        self.waiting.retain(|(k, _)| !matches_id(k));
        if self.showing.as_ref().is_some_and(|(k, _)| matches_id(k)) {
            self.showing = self.waiting.pop_front().map(|(k, d)| (k, now + d));
        }
    }

    /// When the showing popup ends (for arming a one-shot timer).
    pub fn deadline(&self) -> Option<u64> {
        self.showing.as_ref().map(|(_, d)| *d)
    }

    /// Empties it; those that hadn't shown yet and must be seen come back.
    pub fn clear(&mut self) -> Vec<PopupKind> {
        self.showing = None;
        self.waiting.drain(..).map(|(k, _)| k).filter(PopupKind::can_wait).collect()
    }
}

/// What a popup shows: an icon, a title, a detail line and optionally a level bar.
#[derive(Clone, Debug, PartialEq)]
pub struct PopupContent {
    pub glyph: char,
    pub title: String,
    pub detail: String,
    /// 0..=1 for level popups (volume, brightness).
    pub level: Option<f32>,
    /// Muted: its level bar is dimmed.
    pub muted: bool,
}

fn on_off(b: bool) -> String {
    if b { tr("On").into() } else { tr("Off").into() }
}

pub fn popup_content(k: &PopupKind) -> PopupContent {
    let (glyph, title, detail, level) = match k {
        PopupKind::Volume { level, muted } => {
            let glyph = match (*muted, *level) {
                (true, _) => '\u{E74F}',
                (_, l) if l < 0.01 => '\u{E992}',
                (_, l) if l < 0.34 => '\u{E993}',
                (_, l) if l < 0.67 => '\u{E994}',
                _ => '\u{E995}',
            };
            let detail = if *muted { tr("Muted").into() } else { format!("{}%", (level * 100.0).round() as u32) };
            (glyph, tr("Volume").into(), detail, Some(*level))
        }
        PopupKind::Mic(muted) => {
            let glyph = if *muted { '\u{EC54}' } else { '\u{E720}' };
            (glyph, tr("Microphone").into(), if *muted { tr("Muted").into() } else { tr("On").into() }, None)
        }
        PopupKind::Caps(on) => ('\u{E765}', tr("Caps Lock").into(), on_off(*on), None),
        PopupKind::Brightness(b) => ('\u{E706}', tr("Brightness").into(), format!("{b}%"), Some(*b as f32 / 100.0)),
        PopupKind::Bluetooth { name, battery } => {
            let detail = match battery {
                Some(b) => format!("{} · {b}%", tr("Connected")),
                None => tr("Connected").into(),
            };
            ('\u{E702}', name.clone(), detail, None)
        }
        PopupKind::BluetoothGone { name } => ('\u{E702}', name.clone(), tr("Disconnected").into(), None),
        PopupKind::Wifi { name, connected } => {
            let word = if *connected { tr("Connected") } else { tr("Disconnected") };
            ('\u{E701}', name.clone(), word.into(), None)
        }
        PopupKind::Error(msg) => ('\u{E783}', tr("Settings error").into(), msg.clone(), None),
        PopupKind::Timer { minutes } => ('\u{E916}', tr("Time's up").into(), trf("Your {} minute timer", &[minutes]), None),
        PopupKind::SmartReminder { title, detail, .. } => ('\u{EA8F}', title.clone(), detail.clone(), None),
        PopupKind::Reminder { what, when } => ('\u{E787}', what.clone(), when.clone(), None),
        PopupKind::Notification { app, title, .. } => ('\u{EA8F}', app.clone(), title.clone(), None),
        PopupKind::Note { glyph, title, detail } => (*glyph, title.clone(), detail.clone(), None),
    };
    let muted = matches!(k, PopupKind::Volume { muted: true, .. });
    PopupContent { glyph, title, detail, level, muted }
}

/// The small pill: an icon, then a bar and its number, or a name and a word.
fn draw_small(p: &mut Painter, r: RectF, c: &PopupContent) {
    let theme = p.theme.clone();
    let icon = RectF { x: r.x + 12.0, y: r.y, w: 20.0, h: r.h };
    p.icon(c.glyph, icon, 15.0, theme.text);
    let word = TextStyle { size: 12.5, weight: 600, color: theme.text, align: Align::Right, ..TextStyle::default() };
    let (left, right) = (icon.x + icon.w + 10.0, r.x + r.w - 16.0);
    // Room for the word, however long it is in this language.
    let word_w = (p.text_width(&c.detail, &word).ceil() + 2.0).clamp(46.0, (right - left) / 2.0);
    p.text(&c.detail, RectF { x: right - word_w, y: r.y, w: word_w, h: r.h }, &word);
    let rest = RectF { x: left, y: r.y, w: right - word_w - 8.0 - left, h: r.h };
    match c.level {
        Some(level) => {
            let color = if c.muted { theme.subtext } else { theme.accent };
            p.progress(RectF { y: r.y + (r.h - 5.0) / 2.0, h: 5.0, ..rest }, level, color);
        }
        None => p.text(&c.title, rest, &TextStyle { align: Align::Left, ..word }),
    }
}

/// Draws a popup filling `r` (the island at the popup's size).
/// Only lift explicit Discord context from a separate toast text line.
fn discord_preview<'a>(app: &'a str, title: &'a str, body: &'a str) -> (String, &'a str, &'a str) {
    if !app.to_ascii_lowercase().contains("discord") {
        return (app.to_owned(),title,body);
    }
    let is_context=|v:&str| [" • #"," · #"," / #"," > #"," | #"," — #"].iter().any(|sep|v.contains(*sep));
    // A separate server/channel line is unambiguous only with an explicit separator.
    if let Some((context,rest))=body.split_once('\n') {
        if is_context(context) {
            return (context.trim().to_owned(),title,rest);
        }
    }
    // Discord sometimes includes context after the sender in its title.
    if let Some((sender,context))=title.split_once(" — ") {
        if is_context(context) {
            return (context.trim().to_owned(),sender.trim(),body);
        }
    }
    (app.to_owned(),title,body)
}

/// Shared geometry for the notification popup and its text. All dimensions
/// are DIPs inside the shoulders; the app adds them once when placing it.
#[derive(Clone,Debug)]
pub struct NotificationLayout {
    pub width:f32,
    pub height:f32,
    context:String,
    title:String,
    lines:Vec<String>,
}
const NOTICE_TEXT_LEFT:f32=56.0;
const NOTICE_RIGHT:f32=14.0;
const NOTICE_GAP:f32=4.0;
const NOTICE_MIN:f32=220.0;

fn notice_lines(body:&str, max:f32, measure:&mut impl FnMut(&str,f32,u16)->f32)->Vec<String>{
    let mut lines=Vec::new();
    let mut line=String::new();
    let mut truncated=false;
    // Bound even pathological toasts from a third-party app.
    let clipped:String=body.chars().take(600).collect();
    'words: for word in clipped.split_whitespace() {
        let candidate=if line.is_empty(){word.to_owned()}else{format!("{line} {word}")};
        if measure(&candidate,13.0,400)<=max {
            line=candidate;
            continue;
        }
        if !line.is_empty() {
            lines.push(std::mem::take(&mut line));
            if lines.len()==3 {truncated=true; break;}
        }
        if measure(word,13.0,400)<=max {
            line=word.to_owned();
            continue;
        }
        // A long URL or word still wraps, even without spaces.
        for ch in word.chars() {
            line.push(ch);
            if measure(&line,13.0,400)>max && line.chars().count()>1 {
                line.pop();
                lines.push(std::mem::take(&mut line));
                if lines.len()==3 {truncated=true; break 'words;}
                line.push(ch);
            }
        }
    }
    if !line.is_empty() && lines.len()<3 {lines.push(line);}
    truncated |= body.chars().count()>600;
    if truncated {
        if let Some(last)=lines.last_mut(){
            while !last.is_empty() && measure(&format!("{last}…"),13.0,400)>max {last.pop();}
            last.push('…');
        }
    }
    lines
}

pub fn notification_layout(app:&str,title:&str,body:&str,max_width:f32,mut measure:impl FnMut(&str,f32,u16)->f32)->NotificationLayout {
    let (context,title,body)=discord_preview(app,title,body);
    let context=context.trim().to_owned();
    let title=title.trim().to_owned();
    let max_text=(max_width-NOTICE_TEXT_LEFT-NOTICE_RIGHT-NOTICE_GAP).max(20.0);
    let lines=notice_lines(body,max_text,&mut measure);
    let mut text_width=measure(&context,11.0,500).max(measure(&title,13.0,600));
    for line in &lines {text_width=text_width.max(measure(line,13.0,400));}
    let width=(text_width.ceil()+NOTICE_TEXT_LEFT+NOTICE_RIGHT+NOTICE_GAP)
        .max(NOTICE_MIN.min(max_width)).min(max_width);
    let height=if lines.is_empty(){54.0}else{44.0+16.0*lines.len() as f32};
    NotificationLayout {width,height,context,title,lines}
}

pub fn draw_notification(p:&mut Painter,r:RectF,k:&PopupKind,layout:&NotificationLayout) {
    let PopupKind::Notification{aumid,..}=k else{return;};
    let theme=p.theme.clone();
    // Top-align the icon with the two header lines, not the body.
    let tile=RectF{x:r.x+12.0,y:r.y+9.0,w:36.0,h:36.0};
    if let Some(bmp)=crate::ui::app_icons::get(aumid) {
        p.scaled_image(&bmp,RectF{x:tile.x+4.0,y:tile.y+4.0,w:28.0,h:28.0});
    } else {
        let accent=theme.accent;
        p.round_rect(tile,10.0,Rgba(accent.0,accent.1,accent.2,0x2E));
        p.icon('\u{EA8F}',tile,16.0,accent);
    }
    let x=r.x+NOTICE_TEXT_LEFT;
    let w=(r.w-NOTICE_TEXT_LEFT-NOTICE_RIGHT).max(1.0);
    let label=TextStyle{size:11.0,weight:500,color:theme.subtext,..Default::default()};
    let sender=TextStyle{size:13.0,weight:600,color:theme.text,..Default::default()};
    let message=TextStyle{size:13.0,color:theme.subtext,..Default::default()};
    p.text(&layout.context,RectF{x,y:r.y+7.0,w,h:15.0},&label);
    p.text(&layout.title,RectF{x,y:r.y+22.0,w,h:17.0},&sender);
    for (i,line) in layout.lines.iter().enumerate(){
        p.text(line,RectF{x,y:r.y+41.0+i as f32*16.0,w,h:16.0},&message);
    }
}

pub fn draw(p: &mut Painter, r: RectF, k: &PopupKind) {
    if let PopupKind::Notification{app,title,body,..}=k {
        let layout=notification_layout(app,title,body,r.w,|text,size,weight|
            p.text_width(text,&TextStyle{size,weight,..Default::default()}));
        return draw_notification(p,r,k,&layout);
    }
    let c = popup_content(k);
    if k.size() == SizeClass::Level {
        return draw_small(p, r, &c);
    }
    let theme = p.theme.clone();
    let accent = if matches!(k, PopupKind::Error(_)) { Rgba(0xFF, 0x6B, 0x6B, 0xFF) } else { theme.accent };
    let tile = RectF { x: r.x + 12.0, y: r.y + (r.h - 40.0) / 2.0, w: 40.0, h: 40.0 };
    p.round_rect(tile, 12.0, Rgba(accent.0, accent.1, accent.2, 0x2E));
    p.icon(c.glyph, tile, 18.0, accent);

    let text_x = tile.x + tile.w + 12.0;
    let text_w = r.x + r.w - 16.0 - text_x;
    let title = TextStyle { size: 13.0, weight: 600, color: theme.text, ..TextStyle::default() };
    let sub = TextStyle { size: 12.0, weight: 400, color: theme.subtext, ..TextStyle::default() };
    p.text(&c.title, RectF { x: text_x, y: r.y + 10.0, w: text_w, h: 20.0 }, &title);
    p.text(&c.detail, RectF { x: text_x, y: r.y + 30.0, w: text_w, h: 18.0 }, &sub);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discord_context_is_used_only_when_supplied() {
        assert_eq!(discord_preview("Discord","haru","Server • #general\nHi"),("Server • #general".into(),"haru","Hi"));
        assert_eq!(discord_preview("Discord","haru — Server / #chat","Hi"),("Server / #chat".into(),"haru","Hi"));
        assert_eq!(discord_preview("Discord","#general","Hi"),("Discord".into(),"#general","Hi"));
    }

    #[test]
    fn previews_are_compact_and_bounded() {
        let measure=|s:&str,_:f32,_:u16|s.chars().count() as f32*7.0;
        let short=notification_layout("Chat","Sender","Hi",380.0,measure);
        assert_eq!(short.height,60.0);
        assert_eq!(short.width,220.0);
        let long=notification_layout("Chat","Sender",&"word ".repeat(100),380.0,measure);
        assert_eq!(long.lines.len(),3);
        assert!(long.lines.last().unwrap().ends_with('…'));
        assert_eq!(long.height,92.0);
        assert!(long.width<=380.0);
        let url=notification_layout("Chat","Sender",&"x".repeat(300),380.0,measure);
        assert!(url.lines.last().unwrap().ends_with('…'));
        let dc=notification_layout("Discord","Sender","Server • #general\nHi",380.0,measure);
        assert_eq!(dc.context,"Server • #general");
        assert_eq!(dc.lines,vec!["Hi".to_string()]);
        assert_eq!(dc.height,short.height);
        assert_eq!(notification_layout("Chat","Sender","",380.0,measure).height,54.0);
    }

    #[test]
    fn volume_content_shows_percent_and_mute_glyph() {
        let c = popup_content(&PopupKind::Volume { level: 0.42, muted: false });
        assert_eq!((c.title.as_str(), c.detail.as_str(), c.level), ("Volume", "42%", Some(0.42)));
        let m = popup_content(&PopupKind::Volume { level: 0.42, muted: true });
        assert_eq!((m.glyph, m.detail.as_str()), ('\u{E74F}', "Muted"));
    }

    #[test]
    fn a_device_or_network_that_goes_away_says_disconnected() {
        // #74, with names made up here.
        let b = popup_content(&PopupKind::BluetoothGone { name: "Buds".into() });
        assert_eq!((b.glyph, b.title.as_str(), b.detail.as_str()), ('\u{E702}', "Buds", "Disconnected"));
        let on = popup_content(&PopupKind::Wifi { name: "Home".into(), connected: true });
        assert_eq!((on.title.as_str(), on.detail.as_str()), ("Home", "Connected"));
        let off = popup_content(&PopupKind::Wifi { name: "Home".into(), connected: false });
        assert_eq!(off.detail, "Disconnected");
        for k in [PopupKind::BluetoothGone { name: "x".into() }, PopupKind::Wifi { name: "x".into(), connected: true }] {
            assert_eq!(k.size(), SizeClass::Popup);
        }
    }

    #[test]
    fn bluetooth_content_shows_battery_when_known() {
        let c = popup_content(&PopupKind::Bluetooth { name: "Buds".into(), battery: Some(80) });
        assert_eq!((c.title.as_str(), c.detail.as_str(), c.level), ("Buds", "Connected · 80%", None));
        let n = popup_content(&PopupKind::Bluetooth { name: "Mouse".into(), battery: None });
        assert_eq!(n.detail, "Connected");
    }

    #[test]
    fn caps_and_mic_content() {
        assert_eq!(popup_content(&PopupKind::Caps(true)).detail, "On");
        assert_eq!(popup_content(&PopupKind::Mic(true)).glyph, '\u{EC54}');
        assert_eq!(popup_content(&PopupKind::Brightness(70)).level, Some(0.7));
    }

    #[test]
    fn same_kind_replaces_and_extends() {
        let mut q = PopupQueue::default();
        q.push(PopupKind::Volume { level: 0.2, muted: false }, 0, 1500);
        q.push(PopupKind::Volume { level: 0.4, muted: false }, 1000, 1500);
        assert_eq!(q.current(2400), Some(&PopupKind::Volume { level: 0.4, muted: false }));
        assert_eq!(q.current(2600), None);
    }

    #[test]
    fn different_kind_queues_fifo() {
        let mut q = PopupQueue::default();
        q.push(PopupKind::Caps(true), 0, 1500);
        q.push(PopupKind::Mic(true), 100, 1500);
        assert_eq!(q.current(200), Some(&PopupKind::Caps(true)));
        assert_eq!(q.current(1600), Some(&PopupKind::Mic(true)));
        assert_eq!(q.current(3200), None);
    }

    #[test]
    fn two_reminders_for_the_same_time_both_show() {
        let r = |what: &str| PopupKind::Reminder { what: what.into(), when: "Today, 18:00".into() };
        let mut q = PopupQueue::default();
        q.push(r("a"), 0, 1000);
        q.push(r("b"), 0, 1000);
        q.push(r("c"), 0, 1000);
        assert_eq!(q.current(REMINDER_MS - 1), Some(&r("a")));
        assert_eq!(q.current(REMINDER_MS + 1), Some(&r("b")));
        assert_eq!(q.current(2 * REMINDER_MS + 1), Some(&r("c")));
    }

    #[test]
    fn opening_the_island_keeps_the_reminders_not_shown_yet() {
        let r = |what: &str| PopupKind::Reminder { what: what.into(), when: "Today, 18:00".into() };
        let mut q = PopupQueue::default();
        q.push(r("seen"), 0, 1000);
        q.push(PopupKind::Timer { minutes: 5 }, 0, 1000);
        q.push(r("next"), 0, 1000);
        assert_eq!(q.clear(), [r("next")]);
        assert_eq!(q.current(0), None);
    }

    #[test]
    fn expired_popup_advances() {
        let mut q = PopupQueue::default();
        q.push(PopupKind::Brightness(50), 0, 1000);
        q.push(PopupKind::Caps(false), 0, 1000);
        assert_eq!(q.current(1001), Some(&PopupKind::Caps(false)));
        assert!(q.deadline().is_some());
    }

    #[test]
    fn error_uses_5000ms() {
        let mut q = PopupQueue::default();
        q.push(PopupKind::Error("bad".into()), 0, 1500);
        assert!(q.current(4999).is_some());
        assert!(q.current(5001).is_none());
    }

    #[test]
    fn bluetooth_and_notification_use_3000ms() {
        let mut q = PopupQueue::default();
        q.push(PopupKind::Bluetooth { name: "Buds".into(), battery: Some(80) }, 0, 1500);
        assert!(q.current(2999).is_some());
        assert!(q.current(3001).is_none());
    }

    #[test]
    fn same_kind_waiting_in_queue_is_updated_in_place() {
        let mut q = PopupQueue::default();
        q.push(PopupKind::Caps(true), 0, 1000);
        q.push(PopupKind::Volume { level: 0.1, muted: false }, 0, 1000);
        q.push(PopupKind::Volume { level: 0.9, muted: false }, 10, 1000);
        assert_eq!(q.current(1001), Some(&PopupKind::Volume { level: 0.9, muted: false }));
    }
}
