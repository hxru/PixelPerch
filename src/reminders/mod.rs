//! Custom reminders: separate persistent store and audio; no dock or music changes.
mod sound;
mod panel;
pub use panel::ReminderPanel;

use chrono::{Local, TimeZone, NaiveDate, NaiveDateTime, NaiveTime, Datelike, Timelike, Days, Months};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use crate::popups::PopupKind;
use crate::ui::{hit::{Action, HitRegion}, painter::{Painter, TextStyle, Align}};
use crate::layout::RectF;
use crate::config::Rgba;

pub const SOUNDS: [&str; 7] = ["Bubble Pop Original", "Soft Bubble", "Double Pop", "Mochi Pop", "Water Drop", "Bouncy Pop", "Custom WAV"];
pub const MODES: [&str; 4] = ["Play once", "Repeat", "Alarm", "Silent"];
pub const REPEATS: [&str; 5] = ["Once", "Daily", "Weekly", "Monthly", "Interval"];

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct SoundPrefs { pub sound: usize, pub mode: usize, pub volume: u8, pub seconds: u32, pub wav: String }
impl Default for SoundPrefs {
    fn default() -> Self { Self { sound: 0, mode: 0, volume: 60, seconds: 10, wav: String::new() } }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Reminder {
    pub id: u64, pub title: String, pub detail: String, pub scheduled: i64,
    #[serde(default)] pub anchor: i64,
    pub due: i64, pub repeat: usize, pub interval: u32, pub end: String,
    pub day: u32, pub sound: Option<SoundPrefs>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct History { pub title: String, pub at: i64 }
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Data { pub entries: Vec<Reminder>, pub history: Vec<History>, pub defaults: SoundPrefs, pub serial: u64 }

#[derive(Default)]
struct Runtime { data: Data, active: Option<u64>, started: bool, next_sound: i64, next_popup: i64, snooze_menu: bool, error: String }
thread_local! {
    static STATE: RefCell<Runtime> = RefCell::new(Runtime {
        data: crate::kept::load(&path()), ..Runtime::default()
    });
}
fn path() -> std::path::PathBuf { crate::config::data_dir().join("smart-reminders.json") }
pub fn now() -> i64 { Local::now().timestamp() }
pub fn data() -> Data { STATE.with_borrow(|s| s.data.clone()) }
pub fn error() -> String { STATE.with_borrow(|s| s.error.clone()) }
pub fn change(f: impl FnOnce(&mut Data)) -> bool {
    STATE.with_borrow_mut(|s| {
        let mut new = s.data.clone(); f(&mut new);
        match crate::kept::save(&path(), &new) {
            Ok(()) => { s.data = new; s.error.clear(); true }
            Err(e) => { s.error = format!("Could not save reminders: {e}"); false }
        }
    })
}
pub fn local(ts: i64) -> Option<NaiveDateTime> { Local.timestamp_opt(ts, 0).single().map(|v| v.naive_local()) }
pub fn stamp(d: NaiveDateTime) -> Option<i64> { Local.from_local_datetime(&d).earliest().map(|v| v.timestamp()) }
pub fn parse_time(d: &str, t: &str) -> Option<i64> {
    let date = NaiveDate::parse_from_str(d.trim(), "%Y-%m-%d").ok()?;
    let time = NaiveTime::parse_from_str(t.trim(), "%H:%M").ok()?;
    stamp(date.and_time(time))
}
pub fn label(ts: i64) -> String { local(ts).map(|d| d.format("%d %b %Y · %H:%M").to_string()).unwrap_or_default() }
fn next_due(r: &Reminder, at: i64) -> Option<i64> {
    let base = local(if r.anchor == 0 { r.scheduled } else { r.anchor })?;
    let after = local(at)?;
    if r.repeat == 0 { return None; }
    if r.repeat == 4 {
        let end = NaiveTime::parse_from_str(&r.end, "%H:%M").ok()?;
        let step = i64::from(r.interval.clamp(1, 1440));
        // The interval is anchored to the first start time, not the completion time.
        let start = base.time();
        if end < start { return None; }
        let mut date = after.date().max(base.date());
        for _ in 0..3 {
            let mut t = date.and_time(start);
            if t <= after {
                let n = (after - t).num_minutes() / step + 1;
                t = t.checked_add_signed(chrono::Duration::minutes(n * step))?;
            }
            if t.date() == date && t.time() <= end {
                if let Some(v) = stamp(t) { if v > at { return Some(v); } }
            }
            date = date.checked_add_days(Days::new(1))?;
        }
        return None;
    }
    let mut next = base;
    for _ in 0..40000 {
        let date = match r.repeat {
            1 => next.date().checked_add_days(Days::new(1))?,
            2 => next.date().checked_add_days(Days::new(7))?,
            3 => {
                let first = next.date().with_day(1)?.checked_add_months(Months::new(1))?;
                (1..=r.day.clamp(1,31)).rev().find_map(|d| first.with_day(d))?
            }
            _ => return None,
        };
        next = date.and_time(base.time());
        if let Some(v) = stamp(next) { if v > at { return Some(v); } }
    }
    None
}
pub fn has_due() -> bool { let t=now(); STATE.with_borrow(|s| s.data.entries.iter().any(|r| r.due <= t)) }
pub fn is_due(id: u64) -> bool { let t=now(); STATE.with_borrow(|s| s.data.entries.iter().any(|r| r.id == id && r.due <= t)) }
fn reset_alert(id: u64) {
    STATE.with_borrow_mut(|s| { if s.active == Some(id) { sound::stop(); s.active=None; s.started=false; s.snooze_menu=false; } });
}
pub fn done(id: u64) {
    let at=now();
    if change(|d| {
        if let Some(i)=d.entries.iter().position(|r| r.id==id) {
            let r=d.entries.remove(i);
            d.history.insert(0,History{title:r.title.clone(),at});
            d.history.truncate(500);
            if let Some(n)=next_due(&r,at.max(r.scheduled)) {
                d.entries.push(Reminder{scheduled:n,due:n,..r});
            }
        }
    }) { reset_alert(id); }
}
pub fn snooze(id: u64, minutes: u32) {
    if change(|d| { if let Some(r)=d.entries.iter_mut().find(|r| r.id==id) { r.due=now()+i64::from(minutes)*60; } }) { reset_alert(id); }
}
pub fn delete(id:u64) { if change(|d| d.entries.retain(|r|r.id!=id)) { reset_alert(id); } }

pub fn tick(enabled: bool, can_show: bool) -> Option<PopupKind> {
    STATE.with_borrow_mut(|s| {
        let t=now();
        let r=s.active.and_then(|id| s.data.entries.iter().find(|r|r.id==id && r.due<=t)).or_else(||s.data.entries.iter().filter(|r|r.due<=t).min_by_key(|r|(r.due,r.id))).cloned();
        let Some(r)=r else { if s.active.take().is_some(){sound::stop();} s.started=false; return None; };
        if s.active!=Some(r.id) {
            if s.active.is_some(){sound::stop();}
            s.active=Some(r.id); s.started=false; s.snooze_menu=false; s.next_popup=0; s.next_sound=0;
        }
        if !enabled {
            if s.started {sound::stop(); s.started=false; s.next_popup=0;}
            return None;
        }
        let prefs=r.sound.as_ref().unwrap_or(&s.data.defaults).clone();
        if !s.started || (prefs.mode==1 && t>=s.next_sound) {
            if prefs.mode!=3 && prefs.volume>0 {
                if let Err(e)=sound::play(&prefs,prefs.mode==2){s.error=e;}
            }
            s.started=true;
            s.next_sound=t+i64::from(prefs.seconds.clamp(5,60));
        }
        if can_show && t>=s.next_popup {
            s.next_popup=t+60;
            Some(PopupKind::SmartReminder {id:r.id,title:r.title,detail:r.detail})
        } else {None}
    })
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ActionKind { Manage, InOneMinute, New, Edit(u64), History, Back, Defaults, Schedule, Sound, Field(usize), Clear(usize), CycleRepeat, CycleMode, CycleSound, SelectRepeat(usize), SelectMode(usize), SelectSound(usize), PreviewSound(usize), SelectSoundInterval(u32), Volume(i32), VolumeTrack, SetVolume(u8), ChooseWav, SoundInterval, Inherit, Preview, Save, Delete(u64), Done(u64), SnoozeMenu(u64), Snooze(u64,u32), Page(i32) }
pub fn popup_action(a: ActionKind) {
    match a {
        ActionKind::Done(id)=>done(id),
        ActionKind::Snooze(id,m)=>snooze(id,m),
        ActionKind::SnoozeMenu(_)=>STATE.with_borrow_mut(|s|s.snooze_menu=!s.snooze_menu),
        _=>{}
    }
}
pub fn button(p:&mut Painter,r:RectF,label:&str,accent:bool,a:ActionKind,hits:&mut Vec<HitRegion>) {
    let t=p.theme.clone();
    let c=if accent {Rgba(t.accent.0,t.accent.1,t.accent.2,0x65)} else {Rgba(t.text.0,t.text.1,t.text.2,0x19)};
    p.round_rect(r,8.0,c);
    p.text(label,r,&TextStyle{size:11.5,weight:600,color:t.text,align:Align::Center,..TextStyle::default()});
    hits.push(HitRegion{rect:r,action:Action::Reminder(a),drag:false});
}
pub fn draw_popup(p:&mut Painter,r:RectF,id:u64,title:&str,detail:&str,hits:&mut Vec<HitRegion>) {
    let t=p.theme.clone();
    let menu=STATE.with_borrow(|s|s.snooze_menu);
    p.icon('\u{EA8F}',RectF{x:r.x+9.0,y:r.y+7.0,w:24.0,h:24.0},16.0,t.accent);
    p.text(title,RectF{x:r.x+39.0,y:r.y+4.0,w:r.w-50.0,h:20.0},&TextStyle{size:13.0,weight:700,color:t.text,..TextStyle::default()});
    if menu {
        let w=(r.w-30.0)/4.0;
        for (i,m) in [5,10,15,30].into_iter().enumerate() {
            button(p,RectF{x:r.x+8.0+i as f32*(w+4.0),y:r.y+30.0,w,h:23.0},&format!("{m} min"),false,ActionKind::Snooze(id,m),hits);
        }
    } else {
        p.text(detail,RectF{x:r.x+12.0,y:r.y+29.0,w:(r.w-160.0).max(30.0),h:22.0},&TextStyle{size:11.0,color:t.subtext,..TextStyle::default()});
        button(p,RectF{x:r.x+r.w-142.0,y:r.y+30.0,w:68.0,h:23.0},"Snooze",false,ActionKind::SnoozeMenu(id),hits);
        button(p,RectF{x:r.x+r.w-69.0,y:r.y+30.0,w:59.0,h:23.0},"Done",true,ActionKind::Done(id),hits);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn interval_respects_end_and_next_day() {
        let Some(s)=parse_time("2026-12-13","09:00") else{return};
        let r=Reminder{id:1,title:"Test".into(),detail:String::new(),scheduled:s,anchor:s,due:s,repeat:4,interval:60,end:"11:00".into(),day:13,sound:None};
        assert_eq!(next_due(&r,s),Some(s+3600));
        assert_eq!(next_due(&r,s+7200),parse_time("2026-12-14","09:00"));
        let mut r=r; r.scheduled=s+7200;
        assert_eq!(next_due(&r,s+7200),parse_time("2026-12-14","09:00"));
    }
    #[test] fn monthly_keeps_original_day() {
        let Some(s)=parse_time("2027-01-31","09:00") else{return};
        let mut r=Reminder{id:1,title:"Test".into(),detail:String::new(),scheduled:s,anchor:s,due:s,repeat:3,interval:60,end:"17:00".into(),day:31,sound:None};
        let n=next_due(&r,s).unwrap(); assert_eq!(Some(n),parse_time("2027-02-28","09:00"));
        r.scheduled=n; assert_eq!(next_due(&r,n),parse_time("2027-03-31","09:00"));
    }
}
