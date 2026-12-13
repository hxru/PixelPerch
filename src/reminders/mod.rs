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
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Preset { pub enabled: bool, pub title: String, pub detail: String, pub interval: u32, pub due: i64, pub sound: Option<SoundPrefs> }
pub fn preset_id(i:usize)->u64 { u64::MAX-i as u64 }
pub fn preset_index(id:u64)->Option<usize>{if id>=u64::MAX-1 {Some((u64::MAX-id)as usize)}else{None}}
fn presets()->[Preset;2] { [
    Preset{enabled:false,title:"Time for some water".into(),detail:"A glass keeps you fresh".into(),interval:60,due:0,sound:None},
    Preset{enabled:false,title:"Time to move".into(),detail:"Stand up and stretch for a bit".into(),interval:45,due:0,sound:None},
] }
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Data { pub entries: Vec<Reminder>, pub history: Vec<History>, pub defaults: SoundPrefs, pub serial: u64, pub presets:[Preset;2], pub show_actions:bool, pub show_type_icon:bool, pub dismiss_seconds:u32 }
impl Default for Data {fn default()->Self{Self{entries:Vec::new(),history:Vec::new(),defaults:SoundPrefs::default(),serial:0,presets:presets(),show_actions:false,show_type_icon:true,dismiss_seconds:5}}}
impl Data {
    pub fn active_entries(&self)->Vec<Reminder>{
        let mut entries=self.entries.clone();
        for(i,p)in self.presets.iter().enumerate(){if p.enabled {
            entries.push(Reminder{id:preset_id(i),title:p.title.clone(),detail:p.detail.clone(),scheduled:p.due,anchor:p.due,due:p.due,repeat:4,interval:p.interval,end:"23:59".into(),day:1,sound:p.sound.clone()});
        }}
        entries
    }
}
pub fn toggle_preset(i:usize){ if i>=2{return;} if change(|d|{let p=&mut d.presets[i];p.enabled=!p.enabled;if p.enabled{p.due=now()+i64::from(p.interval.clamp(1,1440))*60;}}){reset_alert(preset_id(i));} }
pub fn next_preset_due(due:i64,at:i64,minutes:u32)->i64{
    let step=i64::from(minutes.clamp(1,1440))*60;
    if due>at{due}else{due.saturating_add((at.saturating_sub(due)/step+1).saturating_mul(step))}
}

#[derive(Default)]
struct Runtime { data: Data, active: Option<u64>, started: bool, next_sound: i64, next_popup: i64, snooze_menu: bool, error: String, auto_until: Option<i64> }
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
pub fn passive_active()->bool { STATE.with_borrow(|s|s.auto_until.is_some()) }
pub fn has_due() -> bool { let t=now(); STATE.with_borrow(|s| s.data.entries.iter().any(|r| r.due <= t) || s.data.presets.iter().any(|p|p.enabled&&p.due<=t)) }
pub fn is_due(id: u64) -> bool { let t=now(); STATE.with_borrow(|s| if let Some(i)=preset_index(id){let p=&s.data.presets[i];p.enabled&&p.due<=t}else{s.data.entries.iter().any(|r| r.id == id && r.due <= t)}) }
fn reset_alert(id: u64) {
    STATE.with_borrow_mut(|s| { if s.active == Some(id) { sound::stop(); s.active=None; s.started=false; s.snooze_menu=false; s.auto_until=None; } });
}
pub fn done(id: u64) { finish(id,true); }
fn finish(id:u64,completed:bool){
    let at=now();
    if change(|d| {
        if let Some(i)=preset_index(id){let p=&mut d.presets[i];if !p.enabled{return;}
            if completed{d.history.insert(0,History{title:p.title.clone(),at});d.history.truncate(500);}
            p.due=next_preset_due(p.due,at,p.interval);return;
        }
        if let Some(i)=d.entries.iter().position(|r| r.id==id) {
            let r=d.entries.remove(i);
            if completed {d.history.insert(0,History{title:r.title.clone(),at});d.history.truncate(500);}
            if let Some(n)=next_due(&r,at.max(r.scheduled)) {
                d.entries.push(Reminder{scheduled:n,due:n,..r});
            }
        }
    }) { reset_alert(id); }
}
pub fn snooze(id: u64, minutes: u32) {
    if change(|d| { let due=now()+i64::from(minutes)*60; if let Some(i)=preset_index(id){d.presets[i].due=due;}else if let Some(r)=d.entries.iter_mut().find(|r| r.id==id) { r.due=due; } }) { reset_alert(id); }
}
pub fn delete(id:u64) { if preset_index(id).is_some(){return;} if change(|d| d.entries.retain(|r|r.id!=id)) { reset_alert(id); } }

pub fn tick(enabled: bool, can_show: bool) -> Option<PopupKind> {
    let elapsed=STATE.with_borrow(|s|if enabled && s.auto_until.is_some_and(|t|now()>=t){s.active}else{None});
    if let Some(id)=elapsed{finish(id,false);}
    STATE.with_borrow_mut(|s| {
        let t=now();
        let entries=s.data.active_entries();
        let r=s.active.and_then(|id| entries.iter().find(|r|r.id==id && r.due<=t)).or_else(||entries.iter().filter(|r|r.due<=t).min_by_key(|r|(r.due,r.id))).cloned();
        let Some(r)=r else { if s.active.take().is_some(){sound::stop();} s.started=false; s.auto_until=None; return None; };
        if s.active!=Some(r.id) {
            if s.active.is_some(){sound::stop();}
            s.active=Some(r.id); s.started=false; s.snooze_menu=false; s.next_popup=0; s.next_sound=0; s.auto_until=None;
        }
        if !enabled {
            if s.started {sound::stop(); s.started=false; s.next_popup=0; s.auto_until=None;}
            return None;
        }
        if !s.started && !can_show{return None;}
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
            let actions=s.data.show_actions;
            let seconds=s.data.dismiss_seconds.clamp(3,30);
            if !actions{s.auto_until=Some(t+i64::from(seconds)+1);}
            Some(PopupKind::SmartReminder {id:r.id,title:r.title,detail:r.detail,actions,type_icon:s.data.show_type_icon,duration_ms:if actions{30_000}else{u64::from(seconds)*1000}})
        } else {None}
    })
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ActionKind { Presets, TogglePreset(usize), EditPreset(usize), ToggleActions, ToggleTypeIcon, DismissSeconds(u32), Manage, InOneMinute, New, Edit(u64), History, Back, Defaults, Schedule, Sound, Field(usize), Clear(usize), CycleRepeat, CycleMode, CycleSound, SelectRepeat(usize), SelectMode(usize), SelectSound(usize), PreviewSound(usize), SelectSoundInterval(u32), Volume(i32), VolumeTrack, SetVolume(u8), ChooseWav, SoundInterval, Inherit, Preview, Save, Delete(u64), Done(u64), SnoozeMenu(u64), Snooze(u64,u32), Page(i32) }
pub fn popup_action(a: ActionKind) {
    match a {
        ActionKind::Done(id)=>done(id),
        ActionKind::Snooze(id,m)=>snooze(id,m),
        ActionKind::SnoozeMenu(_)=>STATE.with_borrow_mut(|s|s.snooze_menu=!s.snooze_menu),
        _=>{}
    }
}
// Reminders have their own subtle violet accent, even in a monochrome theme.
pub const ACCENT: Rgba = Rgba(0xB4,0xA0,0xFF,0xFF);
pub const INK: Rgba = Rgba(0x25,0x1B,0x40,0xFF);
pub fn popup_height(actions:bool)->f32{if actions{112.0}else{72.0}}
pub fn tint(alpha:u8)->Rgba { Rgba(ACCENT.0,ACCENT.1,ACCENT.2,alpha) }
pub fn tile(p:&mut Painter,r:RectF,glyph:char){
    p.round_rect(r,10.0,tint(0x25));
    p.round_rect_stroke(r,10.0,1.0,tint(0x38));
    p.icon(glyph,r,18.0,ACCENT);
}
pub fn card(p:&mut Painter,r:RectF,selected:bool){
    let t=p.theme.text;
    p.round_rect(r,12.0,if selected{tint(0x13)}else{Rgba(t.0,t.1,t.2,0x08)});
    p.round_rect_stroke(r,12.0,1.0,if selected{tint(0x66)}else{Rgba(t.0,t.1,t.2,0x20)});
}
pub fn button(p:&mut Painter,r:RectF,label:&str,accent:bool,a:ActionKind,hits:&mut Vec<HitRegion>) {
    let t=p.theme.clone();
    let primary=accent && matches!(a,ActionKind::New|ActionKind::Save|ActionKind::Done(_));
    let c=if primary{ACCENT}else if accent{tint(0x28)}else{Rgba(t.text.0,t.text.1,t.text.2,0x0E)};
    p.round_rect(r,9.0,c);
    if !primary {p.round_rect_stroke(r,9.0,1.0,if accent{tint(0x88)}else{Rgba(t.text.0,t.text.1,t.text.2,0x23)});}
    p.text(label,r,&TextStyle{size:12.0,weight:600,color:if primary{INK}else if accent{ACCENT}else{t.text},align:Align::Center,..TextStyle::default()});
    hits.push(HitRegion{rect:r,action:Action::Reminder(a),drag:false});
}
pub fn type_colour(id:u64)->Rgba{match preset_index(id){Some(0)=>Rgba(0x60,0xB5,0xFF,0xFF),Some(1)=>Rgba(0x5A,0xDE,0x98,0xFF),_=>ACCENT}}
pub fn type_tile(p:&mut Painter,r:RectF,id:u64,alarm:bool){
    let c=type_colour(id);
    p.round_rect(r,if alarm{10.0}else{r.h/2.0},Rgba(c.0,c.1,c.2,0x25));
    if alarm{p.icon('\u{E916}',r,20.0,c);return;}
    match preset_index(id){
        Some(0)=>{let x=r.x+r.w/2.0;let y=r.y+r.h/2.0;for j in 0..8{let f=j as f32/7.0;p.circle(x,y-8.0+f*10.0,1.0+f*6.0,c);}p.circle(x,y+3.0,7.0,c);},
        Some(1)=>{p.round_rect(RectF{x:r.x+r.w*0.28,y:r.y+r.h*0.23,w:7.0,h:13.0},3.5,c);p.round_rect(RectF{x:r.x+r.w*0.54,y:r.y+r.h*0.45,w:7.0,h:13.0},3.5,c);},
        _=>p.icon('\u{EA8F}',r,18.0,c),
    }
}
pub fn draw_popup(p:&mut Painter,r:RectF,id:u64,title:&str,detail:&str,actions:bool,type_icon:bool,hits:&mut Vec<HitRegion>) {
    let t=p.theme.clone();let menu=actions&&STATE.with_borrow(|s|s.snooze_menu);
    let pad=15.0;let x=r.x+pad;let w=r.w-2.0*pad;
    let header_h=if actions{68.0}else{r.h};
    type_tile(p,RectF{x,y:r.y+(header_h-44.0)/2.0,w:44.0,h:44.0},id,true);
    let tw=w-56.0-if type_icon{47.0}else{0.0};
    if type_icon{type_tile(p,RectF{x:x+w-38.0,y:r.y+(header_h-38.0)/2.0,w:38.0,h:38.0},id,false);}
    p.text(if menu{"Snooze for"}else{title},RectF{x:x+56.0,y:r.y+(header_h-44.0)/2.0,w:tw,h:24.0},&TextStyle{size:15.5,weight:700,color:t.text,..TextStyle::default()});
    p.text(if detail.is_empty(){"It's time for your reminder."}else{detail},RectF{x:x+56.0,y:r.y+(header_h-44.0)/2.0+25.0,w:tw,h:19.0},&TextStyle{size:12.0,color:t.subtext,..TextStyle::default()});
    if !actions{return;}
    let y=r.y+r.h-43.0;
    p.round_rect(RectF{x,y:y-5.0,w,h:1.0},0.5,Rgba(t.text.0,t.text.1,t.text.2,0x16));
    if menu{let bw=(w-15.0)/4.0;for(i,m)in [5,10,15,30].into_iter().enumerate(){button(p,RectF{x:x+i as f32*(bw+5.0),y,w:bw,h:31.0},&format!("{m} min"),false,ActionKind::Snooze(id,m),hits);}}
    else {let bw=(w-8.0)/2.0;button(p,RectF{x,y,w:bw,h:31.0},"Snooze",false,ActionKind::SnoozeMenu(id),hits);button(p,RectF{x:x+bw+8.0,y,w:bw,h:31.0},"Done",true,ActionKind::Done(id),hits);}
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn permanent_presets_and_passive_defaults(){let d=Data::default();assert_eq!(d.presets[0].interval,60);assert_eq!(d.presets[1].interval,45);assert!(!d.show_actions);assert!(d.active_entries().is_empty());assert_eq!(next_preset_due(100,160,1),220);}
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
