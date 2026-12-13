//! Compact reminder editor, schedule and independent audio preferences.
use chrono::{Local,Datelike};
use super::*;
use crate::panels::{Panel,PanelId,Ctx};
use crate::events::AppEvent;
use crate::ui::field::Field;

#[derive(Default,PartialEq)]
enum View { #[default] List, Presets, History, Schedule, Sound, Defaults }
#[derive(Default)]
pub struct ReminderPanel {
    view:View, fields:[Field;6], focus:Option<usize>, id:Option<u64>,
    preset:Option<usize>, repeat:usize, prefs:SoundPrefs, inherit:bool, page:usize, message:String,
    imported: std::sync::Arc<std::sync::Mutex<Option<Result<String,String>>>>,
}
impl ReminderPanel {
    pub fn release(&mut self){if let Some(i)=self.focus.take(){self.fields[i].release();}}
    fn editor(&mut self,id:Option<u64>){
        self.release(); self.id=id; self.preset=None;self.message.clear();
        let d=data(); let r=id.and_then(|id|d.entries.iter().find(|r|r.id==id));
        let at=r.and_then(|r|local(if r.repeat==4 && r.anchor!=0{r.anchor}else{r.scheduled})).unwrap_or_else(||(Local::now()+chrono::Duration::minutes(1)).naive_local());
        self.fields[0].text=r.map(|r|r.title.clone()).unwrap_or_default();
        self.fields[1].text=r.map(|r|r.detail.clone()).unwrap_or_default();
        self.fields[2].text=at.format("%Y-%m-%d").to_string();
        self.fields[3].text=at.format("%H:%M").to_string();
        self.fields[4].text=r.map(|r|r.interval.to_string()).unwrap_or("60".into());
        self.fields[5].text=r.map(|r|r.end.clone()).unwrap_or("23:59".into());
        self.repeat=r.map(|r|r.repeat).unwrap_or(0).min(4);
        self.inherit=r.is_none_or(|r|r.sound.is_none());
        self.prefs=r.and_then(|r|r.sound.clone()).unwrap_or(d.defaults);
        self.view=View::Schedule;
    }
    fn edit_preset(&mut self,i:usize){
        if i>=2{return;}
        self.release();self.id=None;self.preset=Some(i);self.message.clear();
        let d=data();let p=&d.presets[i];
        self.fields[0].text=p.title.clone();self.fields[1].text=p.detail.clone();self.fields[4].text=p.interval.to_string();
        self.inherit=p.sound.is_none();self.prefs=p.sound.clone().unwrap_or(d.defaults);self.view=View::Schedule;
    }
    fn save(&mut self){
        self.release();
        let title=self.fields[0].text.trim().to_owned();
        if title.is_empty(){self.message="Enter a title".into();self.view=View::Schedule;return;}
        if let Some(i)=self.preset{
            let Some(interval)=self.fields[4].text.trim().parse::<u32>().ok().filter(|n|(1..=1440).contains(n))else{self.message="Enter an interval of 1–1440 minutes.".into();self.view=View::Schedule;return;};
            if !self.inherit&&self.prefs.sound==6&&self.prefs.wav.is_empty(){self.message="Choose a WAV file first".into();self.view=View::Sound;return;}
            let detail=self.fields[1].text.clone();let sound=(!self.inherit).then(||self.prefs.clone());
            if change(|d|{let p=&mut d.presets[i];p.title=title;p.detail=detail;p.sound=sound;if p.interval!=interval{p.due=now()+i64::from(interval)*60;}p.interval=interval;}){self.view=View::Presets;self.preset=None;self.message="Preset saved.".into();}else{self.message=error();}
            return;
        }
        if self.fields[2].text.trim().is_empty(){self.message="Enter a date (YYYY-MM-DD).".into();self.view=View::Schedule;return;}
        if self.fields[3].text.trim().is_empty(){self.message="Enter a time (HH:MM).".into();self.view=View::Schedule;return;}
        let Some(at)=parse_time(&self.fields[2].text,&self.fields[3].text) else{self.message="Invalid date or time. Use YYYY-MM-DD and HH:MM.".into();self.view=View::Schedule;return;};
        if at+59<now() && self.id.is_none(){self.message="Choose a future time".into();self.view=View::Schedule;return;}
        let interval=self.fields[4].text.trim().parse::<u32>().ok().filter(|n|(1..=1440).contains(n));
        let end=self.fields[5].text.trim().to_owned();
        if self.repeat==4 {
            if interval.is_none(){self.message="Enter an interval of 1–1440 minutes.".into();self.view=View::Schedule;return;}
            let Some(end_time)=chrono::NaiveTime::parse_from_str(end.trim(),"%H:%M").ok() else{self.message="Enter an end time (HH:MM).".into();self.view=View::Schedule;return;};
            if local(at).is_none_or(|d|end_time<d.time()){self.message="End time cannot be earlier than the start time.".into();self.view=View::Schedule;return;}
        }
        if !self.inherit && self.prefs.sound==6 && self.prefs.wav.is_empty(){self.message="Choose a WAV file first".into();self.view=View::Sound;return;}
        let detail=self.fields[1].text.clone();
        let sound=(!self.inherit).then(||self.prefs.clone());
        let id=self.id;
        let repeat=self.repeat;
        if change(|d|{
            let old=id.and_then(|id|d.entries.iter().find(|r|r.id==id)).cloned();
            let id=id.unwrap_or_else(||{d.serial=d.serial.saturating_add(1);d.serial});
            let same=old.as_ref().filter(|r|r.repeat==repeat && (r.scheduled==at || (r.repeat==4 && r.anchor==at)));
            let due=same.map_or(at,|r|r.due);
            let scheduled=same.map_or(at,|r|r.scheduled);
            let anchor=same.map_or(at,|r|if r.anchor==0 {at}else{r.anchor});
            let day=same.map_or_else(||local(at).map_or(1,|d|d.day()),|r|r.day);
            d.entries.retain(|r|r.id!=id);
            d.entries.push(Reminder{id,title,detail,scheduled,anchor,due,repeat,interval:interval.unwrap_or(60),end,day,sound});
        }){self.view=View::List;self.page=0;self.message="Reminder saved successfully.".into();}else{self.message=error();}
    }
    fn text(p:&mut Painter,r:RectF,s:&str,strong:bool){
        let c=if strong{p.theme.text}else{p.theme.subtext};
        p.text(s,r,&TextStyle{size:if strong{14.0}else{12.0},weight:if strong{600}else{400},color:c,..TextStyle::default()});
    }
    fn field(&self,p:&mut Painter,r:RectF,i:usize,hint:&str,hits:&mut Vec<HitRegion>){
        let t=p.theme.clone();p.round_rect(r,9.0,Rgba(t.text.0,t.text.1,t.text.2,0x09));
        p.round_rect_stroke(r,9.0,1.0,if self.fields[i].active(){ACCENT}else{Rgba(t.text.0,t.text.1,t.text.2,0x32)});
        self.fields[i].draw(p,RectF{x:r.x+10.0,w:r.w-38.0,..r},hint,13.0);
        hits.push(HitRegion{rect:RectF{w:r.w-22.0,..r},action:Action::Reminder(ActionKind::Field(i)),drag:false});
        button(p,RectF{x:r.x+r.w-22.0,w:22.0,..r},"×",false,ActionKind::Clear(i),hits);
    }
    fn row(p:&mut Painter,r:RectF,labels:&[(&str,ActionKind)],hits:&mut Vec<HitRegion>){
        let w=(r.w-4.0*(labels.len().saturating_sub(1))as f32)/labels.len().max(1)as f32;
        for(i,(l,a))in labels.iter().enumerate(){button(p,RectF{x:r.x+i as f32*(w+4.0),w,..r},l,matches!(a,ActionKind::Save|ActionKind::New|ActionKind::Done(_)),*a,hits);}
    }
    fn list(&self,p:&mut Painter,a:RectF,hits:&mut Vec<HitRegion>,history:bool){
        let d=data(); let mut entries=d.active_entries();entries.sort_by_key(|r|(r.due,r.id));
        tile(p,RectF{x:a.x,y:a.y,w:32.0,h:32.0},'\u{E916}');
        Self::text(p,RectF{x:a.x+42.0,y:a.y,w:a.w-306.0,h:20.0},if history{"History"}else{"Reminders"},true);
        Self::text(p,RectF{x:a.x+42.0,y:a.y+18.0,w:a.w-306.0,h:16.0},&format!("{} {}",if history{d.history.len()}else{entries.len()},if history{"completed"}else{"scheduled"}),false);
        button(p,RectF{x:a.x+a.w-264.0,y:a.y+2.0,w:36.0,h:28.0},"+",true,ActionKind::New,hits);
        button(p,RectF{x:a.x+a.w-222.0,y:a.y+2.0,w:76.0,h:28.0},if history{"Upcoming"}else{"History"},false,if history{ActionKind::Back}else{ActionKind::History},hits);
        button(p,RectF{x:a.x+a.w-140.0,y:a.y+2.0,w:140.0,h:28.0},"Manage in Settings",true,ActionKind::Manage,hits);
        let count=if history{d.history.len()}else{entries.len()};
        let per=((a.h-73.0)/49.0).floor().max(1.0)as usize;
        let page=self.page.min(count.saturating_sub(1)/per);
        if count==0{
            let empty=RectF{y:a.y+42.0,h:(a.h-76.0).max(44.0),..a};
            card(p,empty,false);
            Self::text(p,RectF{x:empty.x+14.0,y:empty.y+6.0,w:empty.w-28.0,h:24.0,..empty},if history{"No completed reminders"}else{"You're all caught up"},true);
            if !history{button(p,RectF{x:empty.x+14.0,y:empty.y+32.0,w:135.0,h:26.0},"+ Add reminder",true,ActionKind::New,hits);}
        }
        for j in 0..per {
            let i=page*per+j;let y=a.y+39.0+j as f32*49.0;
            let r=RectF{y,h:45.0,..a};
            if history{
                let Some(h)=d.history.get(i)else{break};
                card(p,r,false);
                Self::text(p,RectF{x:r.x+8.0,w:r.w-16.0,h:20.0,..r},&h.title,true);
                Self::text(p,RectF{x:r.x+8.0,y:y+20.0,w:r.w-16.0,h:18.0,..r},&label(h.at),false);
            }else{
                let Some(v)=entries.get(i)else{break};
                let due=v.due<=now();
                card(p,r,due);
                tile(p,RectF{x:r.x+7.0,y:y+6.0,w:32.0,h:32.0},'\u{E916}');
                Self::text(p,RectF{x:r.x+47.0,w:r.w-235.0,y:y+3.0,h:21.0,..r},&v.title,true);
                Self::text(p,RectF{x:r.x+47.0,y:y+24.0,w:r.w-235.0,h:17.0,..r},&format!("{} · {}",if due{"Due now".into()}else{label(v.due)},if preset_index(v.id).is_some(){"Preset"}else{REPEATS[v.repeat.min(4)]}),false);
                let right=RectF{x:r.x+r.w-180.0,y:y+7.0,w:172.0,h:26.0};
                if preset_index(v.id).is_some(){button(p,right,"Manage in Settings",false,ActionKind::Manage,hits);}else{Self::row(p,right,&[("Edit",ActionKind::Edit(v.id)),(if due{"Done"}else{"Delete"},if due{ActionKind::Done(v.id)}else{ActionKind::Delete(v.id)}),("Snooze",ActionKind::Snooze(v.id,5))],hits);}
            }
        }
        let foot=RectF{y:a.y+a.h-26.0,h:25.0,..a};
        if count>per{Self::row(p,RectF{x:foot.x+foot.w-120.0,w:120.0,..foot},&[("‹",ActionKind::Page(-1)),("›",ActionKind::Page(1))],hits);}
        let msg=error();Self::text(p,RectF{w:foot.w-125.0,..foot},if msg.is_empty(){if history{"Completed history"}else{"Snooze from the list: 5 min"}}else{&msg},false);
    }
    fn schedule(&self,p:&mut Painter,a:RectF,hits:&mut Vec<HitRegion>){
        Self::row(p,RectF{h:25.0,..a},&[("Back",ActionKind::Back),("Schedule",ActionKind::Schedule),("Sound",ActionKind::Sound),("Save",ActionKind::Save)],hits);
        let h=26.0;let w=(a.w-6.0)/2.0;
        let r=|y:f32,x:f32,w:f32|RectF{x:a.x+x,y:a.y+y,w,h};
        self.field(p,r(30.0,0.0,w),0,"Title",hits);self.field(p,r(30.0,w+6.0,w),1,"Description (optional)",hits);
        self.field(p,r(60.0,0.0,w),2,"YYYY-MM-DD",hits);self.field(p,r(60.0,w+6.0,w),3,"HH:MM",hits);
        button(p,r(90.0,0.0,w),&format!("Repeat: {} ›",REPEATS[self.repeat]),false,ActionKind::CycleRepeat,hits);
        if self.repeat==4{
            self.field(p,r(90.0,w+6.0,w),4,"Interval minutes",hits);
            self.field(p,r(120.0,0.0,w),5,"End time HH:MM",hits);
            Self::text(p,r(120.0,w+6.0,w),"Daily window · date/time is start",false);
        }
        let msg=if self.message.is_empty(){"Date: YYYY-MM-DD · Time: HH:MM (24h)"}else{&self.message};
        Self::text(p,RectF{y:a.y+a.h-22.0,h:22.0,..a},msg,false);
    }
    fn sound_page(&self,p:&mut Painter,a:RectF,hits:&mut Vec<HitRegion>){
        let defaults=self.view==View::Defaults;
        Self::row(p,RectF{h:25.0,..a},&[("Back",if defaults{ActionKind::Back}else{ActionKind::Schedule}),("Preview",ActionKind::Preview),("Save",ActionKind::Save)],hits);
        let h=25.0;let w=(a.w-6.0)/2.0;let r=|y:f32,x:f32,w:f32|RectF{x:a.x+x,y:a.y+y,w,h};
        if !defaults{button(p,r(30.0,0.0,a.w),if self.inherit{"Use default sound: ON"}else{"Use default sound: OFF"},false,ActionKind::Inherit,hits);}
        let y=if defaults{30.0}else{60.0};
        button(p,r(y,0.0,w),&format!("{} ›",SOUNDS[self.prefs.sound.min(6)]),false,ActionKind::CycleSound,hits);
        button(p,r(y,w+6.0,w),&format!("{} ›",MODES[self.prefs.mode.min(3)]),false,ActionKind::CycleMode,hits);
        let v=self.prefs.volume;
        Self::text(p,r(y+30.0,0.0,95.0),&format!("Volume {v}%"),true);
        let track=r(y+30.0,100.0,a.w-108.0);
        let t=p.theme.clone();
        p.round_rect(RectF{y:track.y+10.0,h:5.0,..track},2.5,Rgba(t.text.0,t.text.1,t.text.2,0x25));
        let f=f32::from(v.min(100))/100.0;
        p.progress(RectF{y:track.y+10.0,h:5.0,..track},f,t.accent);
        p.round_rect(RectF{x:track.x+track.w*f-6.0,y:track.y+6.0,w:12.0,h:12.0},6.0,t.text);
        hits.push(HitRegion{rect:track,action:Action::Reminder(ActionKind::VolumeTrack),drag:true});
        if self.prefs.mode==1{button(p,r(y+60.0,0.0,w),&format!("Every {} sec ›",self.prefs.seconds),false,ActionKind::SoundInterval,hits);}
        if self.prefs.sound==6{button(p,r(y+60.0,w+6.0,w),if self.prefs.wav.is_empty(){"Choose WAV"}else{"Change WAV"},false,ActionKind::ChooseWav,hits);}
        Self::text(p,RectF{y:a.y+a.h-22.0,h:22.0,..a},if self.message.is_empty(){"Volume affects reminders only. Custom WAV: 16-bit PCM."}else{&self.message},false);
    }

    fn preview(&mut self, index: Option<usize>) {
        if has_due() { self.message="Complete or snooze the active reminder first".into(); return; }
        let mut prefs=if self.inherit{data().defaults}else{self.prefs.clone()};
        if let Some(i)=index {prefs.sound=i.min(6);}
        if prefs.volume==0 {self.message="Volume is 0%. Raise it to hear a preview.".into();return;}
        self.message=sound::play(&prefs,false).err().unwrap_or_else(||format!("Playing {}",SOUNDS[prefs.sound.min(6)]));
    }
    pub fn poll_import(&mut self) {
        let imported=self.imported.lock().unwrap_or_else(|e|e.into_inner()).take();
        if let Some(r)=imported {self.imported_sound(&r);}
    }
    fn imported_sound(&mut self,r:&Result<String,String>) {
        match r {
            Ok(path)=>{self.prefs.sound=6;self.prefs.wav=path.clone();self.inherit=false;self.message="Custom sound imported".into();},
            Err(e)=>self.message=e.clone(),
        }
    }
    /// A full-size settings card with explicit selections, rather than cycling.
    pub fn draw_settings(&self,p:&mut Painter,a:RectF,hits:&mut Vec<HitRegion>) {
        let t=p.theme.clone();
        let box_at=|y:f32,h:f32|RectF{y:a.y+y,h,..a};
        let text=|p:&mut Painter,r:RectF,s:&str|Self::text(p,r,s,true);
        let sub=|p:&mut Painter,r:RectF,s:&str|Self::text(p,r,s,false);
        let w=(a.w-10.0)/2.0;
        let col=|y:f32,i:usize,h:f32|RectF{x:a.x+i as f32*(w+10.0),y:a.y+y,w,h};
        match self.view {
            View::List|View::History=>{
                let history=self.view==View::History;
                let d0=data();
                let hero=box_at(0.0,76.0);
                card(p,hero,true);
                tile(p,RectF{x:a.x+12.0,y:a.y+16.0,w:44.0,h:44.0},'\u{E916}');
                p.text("Smart Reminders",RectF{x:a.x+68.0,y:a.y+10.0,w:a.w-208.0,h:27.0},&TextStyle{size:19.0,weight:700,color:t.text,..TextStyle::default()});
                sub(p,RectF{x:a.x+68.0,y:a.y+39.0,w:a.w-208.0,h:22.0},&format!("{} scheduled · {} completed",d0.entries.len(),d0.history.len()));
                button(p,RectF{x:a.x+a.w-130.0,y:a.y+22.0,w:118.0,h:32.0},"+ Add reminder",true,ActionKind::New,hits);
                let nav=box_at(88.0,32.0);
                let nw=(nav.w-18.0)/4.0;
                for(i,(name,act,active))in [("Water & Move",ActionKind::Presets,false),("Upcoming",ActionKind::Back,!history),("History",ActionKind::History,history),("Sound settings",ActionKind::Defaults,false)].into_iter().enumerate(){
                    button(p,RectF{x:nav.x+i as f32*(nw+6.0),w:nw,..nav},name,active,act,hits);
                }
                let d=data();let mut entries=d.entries;entries.sort_by_key(|r|(r.due,r.id));
                let count=if history{d.history.len()}else{entries.len()};
                text(p,box_at(137.0,24.0),if history{"Completed reminders"}else{"Upcoming reminders"});
                sub(p,box_at(162.0,18.0),&format!("{count} {}",if history{"completed"}else{"scheduled"}));
                let per=4;
                let page=self.page.min(count.saturating_sub(1)/per);
                if count==0{
                    card(p,box_at(190.0,152.0),false);
                    let center=a.x+a.w/2.0;
                    tile(p,RectF{x:center-20.0,y:a.y+205.0,w:40.0,h:40.0},'\u{E916}');
                    p.text(if history{"No completed reminders yet"}else{"No upcoming reminders"},box_at(252.0,25.0),&TextStyle{size:15.0,weight:600,color:t.text,align:Align::Center,..TextStyle::default()});
                    if !history{button(p,RectF{x:center-75.0,y:a.y+290.0,w:150.0,h:32.0},"+ Add reminder",true,ActionKind::New,hits);}
                }
                for j in 0..per {
                    let idx=page*per+j;let r=box_at(190.0+j as f32*70.0,63.0);
                    if history {
                        let Some(h)=d.history.get(idx)else{break};
                        card(p,r,false);
                        tile(p,RectF{x:r.x+10.0,y:r.y+11.0,w:40.0,h:40.0},'\u{E73E}');
                        text(p,RectF{x:r.x+62.0,w:r.w-74.0,y:r.y+9.0,h:24.0},&h.title);
                        sub(p,RectF{x:r.x+62.0,w:r.w-74.0,y:r.y+33.0,h:20.0},&label(h.at));
                    }else {
                        let Some(v)=entries.get(idx)else{break};
                        let due=v.due<=now();
                        card(p,r,due);
                        tile(p,RectF{x:r.x+10.0,y:r.y+11.0,w:40.0,h:40.0},'\u{E916}');
                        text(p,RectF{x:r.x+62.0,y:r.y+8.0,w:r.w-250.0,h:25.0},&v.title);
                        let repeat=if v.repeat==4{format!("Every {} min",v.interval)}else{REPEATS[v.repeat.min(4)].to_owned()};
                        sub(p,RectF{x:r.x+62.0,y:r.y+33.0,w:r.w-250.0,h:20.0},&format!("{} · {repeat}",if due{"Due now".into()}else{label(v.due)}));
                        Self::row(p,RectF{x:r.x+r.w-180.0,y:r.y+15.0,w:170.0,h:28.0},&[("Edit",ActionKind::Edit(v.id)),(if due{"Done"}else{"Delete"},if due{ActionKind::Done(v.id)}else{ActionKind::Delete(v.id)}),("Snooze",ActionKind::Snooze(v.id,5))],hits);
                    }
                }
                if count>per {Self::row(p,box_at(478.0,30.0),&[("Previous",ActionKind::Page(-1)),("Next",ActionKind::Page(1))],hits);}
                let err=error();
                if !err.is_empty(){sub(p,box_at(518.0,20.0),&err);}
                else if !self.message.is_empty(){sub(p,box_at(518.0,20.0),&self.message);}
            }
            View::Presets=>{
                Self::row(p,box_at(0.0,34.0),&[("Upcoming",ActionKind::Back),("Water & Move",ActionKind::Presets),("Sound settings",ActionKind::Defaults),("+ Add reminder",ActionKind::New)],hits);
                text(p,box_at(44.0,24.0),"Permanent reminders");
                sub(p,box_at(70.0,20.0),"Enable a preset to start its recurring interval.");
                let d=data();
                for(i,pr)in d.presets.iter().enumerate(){
                    let r=box_at(101.0+i as f32*92.0,82.0);
                    card(p,r,pr.enabled);
                    type_tile(p,RectF{x:r.x+12.0,y:r.y+16.0,w:42.0,h:42.0},preset_id(i),false);
                    text(p,RectF{x:r.x+65.0,y:r.y+8.0,w:r.w-210.0,h:24.0},if i==0{"Water"}else{"Move"});
                    sub(p,RectF{x:r.x+65.0,y:r.y+34.0,w:r.w-210.0,h:19.0},&format!("Every {} min",pr.interval));
                    sub(p,RectF{x:r.x+65.0,y:r.y+55.0,w:r.w-210.0,h:17.0},&pr.title);
                    button(p,RectF{x:r.x+r.w-140.0,y:r.y+13.0,w:60.0,h:29.0},if pr.enabled{"ON"}else{"OFF"},pr.enabled,ActionKind::TogglePreset(i),hits);
                    button(p,RectF{x:r.x+r.w-74.0,y:r.y+13.0,w:62.0,h:29.0},"Edit",false,ActionKind::EditPreset(i),hits);
                }
                text(p,box_at(291.0,24.0),"Popup style");
                let r=box_at(324.0,46.0);card(p,r,false);
                text(p,RectF{x:r.x+12.0,w:r.w-110.0,..r},"Show Snooze & Done");
                button(p,RectF{x:r.x+r.w-78.0,y:r.y+7.0,w:66.0,h:32.0},if d.show_actions{"ON"}else{"OFF"},d.show_actions,ActionKind::ToggleActions,hits);
                let r=box_at(378.0,46.0);card(p,r,false);
                text(p,RectF{x:r.x+12.0,w:r.w-110.0,..r},"Right-side type icon");
                button(p,RectF{x:r.x+r.w-78.0,y:r.y+7.0,w:66.0,h:32.0},if d.show_type_icon{"ON"}else{"OFF"},d.show_type_icon,ActionKind::ToggleTypeIcon,hits);
                text(p,box_at(433.0,22.0),"Auto dismiss (when actions are off)");
                let sw=(a.w-18.0)/4.0;for(i,n)in [3,5,10,15].into_iter().enumerate(){button(p,RectF{x:a.x+i as f32*(sw+6.0),y:a.y+460.0,w:sw,h:32.0},&format!("{n}s"),d.dismiss_seconds==n,ActionKind::DismissSeconds(n),hits);}
                sub(p,box_at(503.0,22.0),if self.message.is_empty(){"Passive reminders repeat without pressing Done."}else{&self.message});
            }
            View::Schedule=>{
                Self::row(p,box_at(0.0,34.0),&[("Cancel",ActionKind::Back),("Schedule",ActionKind::Schedule),("Sound",ActionKind::Sound),("Save reminder",ActionKind::Save)],hits);
                // Section headings and outlined input fields provide the form hierarchy.
                if self.message.is_empty() {
                    p.text(if self.id.is_some(){"Edit reminder"}else{"New reminder"},box_at(44.0,26.0),&TextStyle{size:19.0,weight:700,color:t.text,..TextStyle::default()});
                } else {
                    let alert=box_at(43.0,30.0);
                    p.round_rect(alert,7.0,Rgba(0xB8,0x38,0x38,0x55));
                    p.text(&self.message,RectF{x:alert.x+8.0,w:alert.w-16.0,..alert},&TextStyle{size:12.0,weight:600,color:Rgba(0xFF,0xC2,0xC2,0xFF),..TextStyle::default()});
                }
                text(p,box_at(79.0,20.0),"Title");
                self.field(p,box_at(102.0,35.0),0,"e.g. Drink water",hits);
                text(p,box_at(145.0,20.0),"Description (optional)");
                self.field(p,box_at(168.0,35.0),1,"e.g. Take a moment to hydrate",hits);
                if self.preset.is_some(){
                    text(p,box_at(220.0,24.0),"Every (minutes)");self.field(p,box_at(247.0,35.0),4,"1–1440",hits);
                    sub(p,box_at(291.0,22.0),"Repeats automatically while PixelPerch is running.");
                }else{
                text(p,RectF{w:(w-105.0).max(100.0),..col(211.0,0,20.0)},"Date (YYYY-MM-DD)");
                button(p,RectF{x:a.x+w-96.0,y:a.y+208.0,w:96.0,h:23.0},"In 1 min",false,ActionKind::InOneMinute,hits);
                text(p,col(211.0,1,20.0),"Time (24-hour HH:MM)");
                self.field(p,col(234.0,0,35.0),2,"YYYY-MM-DD",hits);
                self.field(p,col(234.0,1,35.0),3,"HH:MM",hits);
                text(p,box_at(278.0,20.0),"Repeat");
                let sw=(a.w-16.0)/5.0;
                for(i,name)in REPEATS.iter().enumerate(){button(p,RectF{x:a.x+i as f32*(sw+4.0),y:a.y+301.0,w:sw,h:38.0},name,self.repeat==i,ActionKind::SelectRepeat(i),hits);}
                if self.repeat==4 {
                    text(p,col(343.0,0,20.0),"Every (minutes)");
                    text(p,col(343.0,1,20.0),"End time (HH:MM)");
                    self.field(p,col(366.0,0,34.0),4,"60",hits);
                    self.field(p,col(366.0,1,34.0),5,"23:59",hits);
                    sub(p,box_at(405.0,20.0),"Uses the scheduled time as the daily start.");
                }
                }
                let info=box_at(if self.preset.is_some(){340.0}else{447.0},64.0);
                card(p,info,true);
                tile(p,RectF{x:info.x+10.0,y:info.y+12.0,w:38.0,h:38.0},'\u{E8D6}');
                text(p,RectF{x:info.x+60.0,y:info.y+8.0,w:info.w-182.0,h:24.0},if self.inherit{"Default sound"}else{SOUNDS[self.prefs.sound.min(6)]});
                sub(p,RectF{x:info.x+60.0,y:info.y+33.0,w:info.w-182.0,h:20.0},"Customize audio and volume");
                button(p,RectF{x:info.x+info.w-110.0,y:info.y+16.0,w:98.0,h:32.0},"Sound ›",false,ActionKind::Sound,hits);
            }
            View::Sound|View::Defaults=>{
                let defaults=self.view==View::Defaults;
                Self::row(p,box_at(0.0,34.0),&[("Back",if defaults{ActionKind::Back}else{ActionKind::Schedule}),("Preview Sound",ActionKind::Preview),("Save",ActionKind::Save)],hits);
                p.text(if defaults{"Bubble Pop Collection"}else{"Reminder sound"},box_at(41.0,26.0),&TextStyle{size:19.0,weight:700,color:t.text,..TextStyle::default()});
                if !defaults {
                    button(p,box_at(67.0,28.0),if self.inherit{"Use default sound: ON"}else{"Use default sound: OFF"},self.inherit,ActionKind::Inherit,hits);
                } else {
                    sub(p,box_at(67.0,28.0),"Choose a sound and press Play to listen.");
                }
                let prefs=if self.inherit{data().defaults}else{self.prefs.clone()};
                for(i,name)in SOUNDS.iter().take(6).enumerate(){
                    let r=col(102.0+(i/2)as f32*55.0,i%2,49.0);
                    card(p,r,prefs.sound==i);
                    let icon=RectF{x:r.x+7.0,y:r.y+9.0,w:31.0,h:31.0};
                    p.round_rect(icon,8.0,tint(0x25));
                    p.icon('\u{E8D6}',icon,15.0,ACCENT);
                    p.text(name,RectF{x:r.x+44.0,y:r.y+4.0,w:r.w-91.0,h:22.0},&TextStyle{size:12.0,weight:600,color:t.text,..TextStyle::default()});
                    sub(p,RectF{x:r.x+44.0,y:r.y+26.0,w:r.w-91.0,h:18.0},if prefs.sound==i{"Selected"}else{"Bubble sound"});
                    hits.push(HitRegion{rect:RectF{w:r.w-45.0,..r},action:Action::Reminder(ActionKind::SelectSound(i)),drag:false});
                    button(p,RectF{x:r.x+r.w-40.0,y:r.y+9.0,w:32.0,h:31.0},"▶",false,ActionKind::PreviewSound(i),hits);
                }
                let r=box_at(275.0,34.0);
                if prefs.wav.is_empty(){
                    button(p,r,"Choose custom WAV",false,ActionKind::ChooseWav,hits);
                }else{
                    button(p,RectF{w:r.w-192.0,..r},"Custom WAV",prefs.sound==6,ActionKind::SelectSound(6),hits);
                    button(p,RectF{x:r.x+r.w-188.0,w:94.0,..r},"Change WAV",false,ActionKind::ChooseWav,hits);
                    button(p,RectF{x:r.x+r.w-90.0,w:90.0,..r},"▶ Play WAV",false,ActionKind::PreviewSound(6),hits);
                }
                text(p,box_at(322.0,20.0),"Playback mode");
                let sw=(a.w-12.0)/4.0;
                for(i,name)in MODES.iter().enumerate(){button(p,RectF{x:a.x+i as f32*(sw+4.0),y:a.y+345.0,w:sw,h:30.0},name,prefs.mode==i,ActionKind::SelectMode(i),hits);}
                if prefs.mode==1 {
                    sub(p,box_at(381.0,18.0),"Repeat sound every");
                    let sw=(a.w-12.0)/4.0;
                    for(i,n)in [5,10,15,30].into_iter().enumerate(){button(p,RectF{x:a.x+i as f32*(sw+4.0),y:a.y+401.0,w:sw,h:26.0},&format!("{n}s"),prefs.seconds==n,ActionKind::SelectSoundInterval(n),hits);}
                }
                let v=prefs.volume.min(100);
                text(p,RectF{w:110.0,..box_at(440.0,30.0)},&format!("Volume {v}%"));
                let track=RectF{x:a.x+115.0,y:a.y+440.0,w:a.w-123.0,h:30.0};
                let frac=f32::from(v)/100.0;
                p.round_rect(RectF{y:track.y+13.0,h:5.0,..track},2.5,Rgba(t.text.0,t.text.1,t.text.2,0x25));
                p.progress(RectF{y:track.y+13.0,h:5.0,..track},frac,ACCENT);
                p.round_rect(RectF{x:track.x+track.w*frac-7.0,y:track.y+9.0,w:14.0,h:14.0},7.0,t.text);
                hits.push(HitRegion{rect:track,action:Action::Reminder(ActionKind::VolumeTrack),drag:true});
                sub(p,box_at(482.0,24.0),if self.message.is_empty(){"Reminder volume is independent of music and Windows volume."}else{&self.message});
            }
        }
    }
    pub fn handle(&mut self,a:ActionKind,hwnd:windows::Win32::Foundation::HWND,tx:Option<&crate::events::EventSender>)->bool {
        match a { 
            ActionKind::Manage=>{},
            ActionKind::Presets=>{self.release();self.preset=None;self.view=View::Presets;self.message.clear();},
            ActionKind::TogglePreset(i)=>toggle_preset(i),
            ActionKind::EditPreset(i)=>self.edit_preset(i),
            ActionKind::ToggleActions=>{change(|d|d.show_actions=!d.show_actions);},
            ActionKind::ToggleTypeIcon=>{change(|d|d.show_type_icon=!d.show_type_icon);},
            ActionKind::DismissSeconds(n)=>{change(|d|d.dismiss_seconds=n.clamp(3,30));},
            ActionKind::SelectRepeat(i)=>self.repeat=i.min(4),
            ActionKind::SelectMode(i)=>{self.inherit=false;self.prefs.mode=i.min(3);},
            ActionKind::SelectSound(i)=>{self.inherit=false;self.prefs.sound=i.min(6);},
            ActionKind::SelectSoundInterval(n)=>{self.inherit=false;self.prefs.seconds=n.clamp(5,30);},
            ActionKind::PreviewSound(i)=>self.preview(Some(i)),

            ActionKind::InOneMinute=>{
                let at=(Local::now()+chrono::Duration::minutes(1)).naive_local();
                self.fields[2].text=at.format("%Y-%m-%d").to_string();
                self.fields[3].text=at.format("%H:%M").to_string();
                self.message.clear();
            }
            ActionKind::New=>self.editor(None),
            ActionKind::Edit(id)=>self.editor(Some(id)),
            ActionKind::History=>{self.release();self.view=View::History;self.page=0;},
            ActionKind::Back=>{self.release();self.view=if self.preset.take().is_some(){View::Presets}else{View::List};self.page=0;},
            ActionKind::Defaults=>{self.release();self.preset=None;self.prefs=data().defaults;self.view=View::Defaults;self.inherit=false;self.message.clear();},
            ActionKind::Schedule=>{self.release();self.view=View::Schedule;},
            ActionKind::Sound=>{self.release();self.view=View::Sound;},
            ActionKind::Field(i)=>{self.release();self.focus=Some(i);self.fields[i].focus(hwnd);},
            ActionKind::Clear(i)=>{self.fields[i].text.clear();},
            ActionKind::CycleRepeat=>self.repeat=(self.repeat+1)%REPEATS.len(),
            ActionKind::CycleMode=>{self.inherit=false;self.prefs.mode=(self.prefs.mode+1)%MODES.len();},
            ActionKind::CycleSound=>{self.inherit=false;self.prefs.sound=(self.prefs.sound+1)%SOUNDS.len();},
            ActionKind::Volume(n)=>{self.inherit=false;self.prefs.volume=(i32::from(self.prefs.volume)+n).clamp(0,100)as u8;},
            ActionKind::VolumeTrack=>{},
            ActionKind::SetVolume(v)=>{self.inherit=false;self.prefs.volume=v.min(100);},
            ActionKind::ChooseWav=>{if let Some(tx)=tx{sound::choose(tx.clone());}else{let mailbox=self.imported.clone();sound::choose_with(move|r|*mailbox.lock().unwrap_or_else(|e|e.into_inner())=Some(r));}},
            ActionKind::SoundInterval=>{self.inherit=false;self.prefs.seconds=match self.prefs.seconds{5=>10,10=>15,15=>30,_=>5};},
            ActionKind::Inherit=>{self.inherit=!self.inherit;if self.inherit{self.prefs=data().defaults;}},
            ActionKind::Preview=>self.preview(None),
            ActionKind::Save=>{if self.view==View::Defaults{if self.prefs.sound==6 && self.prefs.wav.is_empty(){self.message="Choose a WAV file first".into();return true;}let prefs=self.prefs.clone();if change(|d|d.defaults=prefs){self.view=View::List;self.message.clear();}else{self.message=error();}}else{self.save();}},
            ActionKind::Delete(id)=>delete(id),
            ActionKind::Done(id)=>done(id),
            ActionKind::Snooze(id,m)=>{if is_due(id){snooze(id,m);}},
            ActionKind::SnoozeMenu(_)=>{},
            ActionKind::Page(n)=>{self.page=(self.page as i32+n).max(0)as usize;},
        }
        true
    }
    pub fn input(&mut self,c:char)->bool{
        let Some(i)=self.focus else{return false;};
        self.message.clear();
        if c=='\r'||c=='\u{1b}'{self.release();}else{self.fields[i].type_char(c);}true
    }
 }
impl Panel for ReminderPanel {
    fn id(&self)->PanelId{PanelId::Reminders}
    fn on_open(&mut self,_:&mut Ctx){}
    fn on_close(&mut self,_:&mut Ctx){self.release();}
    fn draw(&mut self,p:&mut Painter,a:RectF,hits:&mut Vec<HitRegion>){
        match self.view{View::List|View::Presets=>self.list(p,a,hits,false),View::History=>self.list(p,a,hits,true),View::Schedule=>self.schedule(p,a,hits),View::Sound|View::Defaults=>self.sound_page(p,a,hits)}
    }
    fn on_action(&mut self,a:&Action,ctx:&mut Ctx)->bool{
        let Action::Reminder(a)=a else{return false;};
        if *a==ActionKind::Manage {crate::settings::window::open_reminders(ctx.dev);return true;}
        self.handle(*a,ctx.hwnd,Some(ctx.tx))
    }
    fn on_event(&mut self,e:&AppEvent,_:&mut Ctx)->bool{
        if let AppEvent::ReminderSound(r)=e {self.imported_sound(r);return true;}
        false
    }
    fn on_char(&mut self,c:char,_:&mut Ctx)->bool{self.input(c)}
    fn holds_open(&self)->bool{self.focus.is_some_and(|i|self.fields[i].has_keyboard())}
    fn on_wheel(&mut self,d:i32)->bool{if matches!(self.view,View::List|View::History){self.page=(self.page as i32-if d>0{1}else{-1}).max(0)as usize;true}else{false}}
}
