//! Compact reminder editor, schedule and independent audio preferences.
use chrono::{Local,Datelike};
use super::*;
use crate::panels::{Panel,PanelId,Ctx};
use crate::events::AppEvent;
use crate::ui::field::Field;

#[derive(Default,PartialEq)]
enum View { #[default] List, History, Schedule, Sound, Defaults }
#[derive(Default)]
pub struct ReminderPanel {
    view:View, fields:[Field;6], focus:Option<usize>, id:Option<u64>,
    repeat:usize, prefs:SoundPrefs, inherit:bool, page:usize, message:String,
}
impl ReminderPanel {
    fn release(&mut self){if let Some(i)=self.focus.take(){self.fields[i].release();}}
    fn editor(&mut self,id:Option<u64>){
        self.release(); self.id=id;self.message.clear();
        let d=data(); let r=id.and_then(|id|d.entries.iter().find(|r|r.id==id));
        let at=r.and_then(|r|local(if r.repeat==4 && r.anchor!=0{r.anchor}else{r.scheduled})).unwrap_or_else(||(Local::now()+chrono::Duration::minutes(1)).naive_local());
        self.fields[0].text=r.map(|r|r.title.clone()).unwrap_or_default();
        self.fields[1].text=r.map(|r|r.detail.clone()).unwrap_or_default();
        self.fields[2].text=at.format("%Y-%m-%d").to_string();
        self.fields[3].text=at.format("%H:%M").to_string();
        self.fields[4].text=r.map(|r|r.interval.to_string()).unwrap_or("60".into());
        self.fields[5].text=r.map(|r|r.end.clone()).unwrap_or("17:00".into());
        self.repeat=r.map(|r|r.repeat).unwrap_or(0).min(4);
        self.inherit=r.is_none_or(|r|r.sound.is_none());
        self.prefs=r.and_then(|r|r.sound.clone()).unwrap_or(d.defaults);
        self.view=View::Schedule;
    }
    fn save(&mut self){
        self.release();
        let title=self.fields[0].text.trim().to_owned();
        if title.is_empty(){self.message="Enter a title".into();self.view=View::Schedule;return;}
        let Some(at)=parse_time(&self.fields[2].text,&self.fields[3].text) else{self.message="Use YYYY-MM-DD and HH:MM".into();self.view=View::Schedule;return;};
        if at+59<now() && self.id.is_none(){self.message="Choose a future time".into();self.view=View::Schedule;return;}
        let interval=self.fields[4].text.parse::<u32>().ok().filter(|n|(1..=1440).contains(n));
        let end=self.fields[5].text.clone();
        if self.repeat==4 && (interval.is_none() || chrono::NaiveTime::parse_from_str(&end,"%H:%M").ok().zip(local(at).map(|d|d.time())).is_none_or(|(e,s)|e<s)){
            self.message="Interval 1–1440 min; end must follow start".into();self.view=View::Schedule;return;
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
        }){self.view=View::List;self.page=0;self.message.clear();}else{self.message=error();}
    }
    fn text(p:&mut Painter,r:RectF,s:&str,strong:bool){
        let c=if strong{p.theme.text}else{p.theme.subtext};
        p.text(s,r,&TextStyle{size:if strong{13.0}else{11.5},weight:if strong{600}else{400},color:c,..TextStyle::default()});
    }
    fn field(&self,p:&mut Painter,r:RectF,i:usize,hint:&str,hits:&mut Vec<HitRegion>){
        let t=p.theme.clone();p.round_rect(r,7.0,Rgba(t.text.0,t.text.1,t.text.2,0x17));
        self.fields[i].draw(p,RectF{x:r.x+7.0,w:r.w-31.0,..r},hint,12.0);
        hits.push(HitRegion{rect:RectF{w:r.w-22.0,..r},action:Action::Reminder(ActionKind::Field(i)),drag:false});
        button(p,RectF{x:r.x+r.w-22.0,w:22.0,..r},"×",false,ActionKind::Clear(i),hits);
    }
    fn row(p:&mut Painter,r:RectF,labels:&[(&str,ActionKind)],hits:&mut Vec<HitRegion>){
        let w=(r.w-4.0*(labels.len().saturating_sub(1))as f32)/labels.len().max(1)as f32;
        for(i,(l,a))in labels.iter().enumerate(){button(p,RectF{x:r.x+i as f32*(w+4.0),w,..r},l,matches!(a,ActionKind::Save|ActionKind::New),a.clone(),hits);}
    }
    fn list(&self,p:&mut Painter,a:RectF,hits:&mut Vec<HitRegion>,history:bool){
        let d=data(); let mut entries=d.entries;entries.sort_by_key(|r|(r.due,r.id));
        let top=RectF{h:26.0,..a};
        Self::row(p,top,&[("Reminders",ActionKind::Back),("+ New",ActionKind::New),("History",ActionKind::History),("Sound settings",ActionKind::Defaults)],hits);
        let count=if history{d.history.len()}else{entries.len()};
        let per=((a.h-65.0)/44.0).floor().max(1.0)as usize;
        let page=self.page.min(count.saturating_sub(1)/per);
        if count==0{Self::text(p,RectF{y:a.y+42.0,h:24.0,..a},if history{"No completed reminders"}else{"No reminders yet. Add one to get started."},false);}
        for j in 0..per {
            let i=page*per+j;let y=a.y+32.0+j as f32*44.0;
            let r=RectF{y,h:40.0,..a};
            let t=p.theme.clone();p.round_rect(r,9.0,Rgba(t.text.0,t.text.1,t.text.2,0x12));
            if history{
                let Some(h)=d.history.get(i)else{break};
                Self::text(p,RectF{x:r.x+8.0,w:r.w-16.0,h:20.0,..r},&h.title,true);
                Self::text(p,RectF{x:r.x+8.0,y:y+20.0,w:r.w-16.0,h:18.0,..r},&label(h.at),false);
            }else{
                let Some(v)=entries.get(i)else{break};
                let due=v.due<=now();
                Self::text(p,RectF{x:r.x+8.0,w:r.w-194.0,h:20.0,..r},&v.title,true);
                Self::text(p,RectF{x:r.x+8.0,y:y+20.0,w:r.w-194.0,h:18.0,..r},&format!("{} · {}",if due{"Due".into()}else{label(v.due)},REPEATS[v.repeat.min(4)]),false);
                let right=RectF{x:r.x+r.w-180.0,y:y+7.0,w:172.0,h:26.0};
                Self::row(p,right,&[("Edit",ActionKind::Edit(v.id)),(if due{"Done"}else{"Delete"},if due{ActionKind::Done(v.id)}else{ActionKind::Delete(v.id)}),("Snooze",ActionKind::Snooze(v.id,5))],hits);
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
}
impl Panel for ReminderPanel{
    fn id(&self)->PanelId{PanelId::Reminders}
    fn on_open(&mut self,_:&mut Ctx){}
    fn on_close(&mut self,_:&mut Ctx){self.release();}
    fn draw(&mut self,p:&mut Painter,a:RectF,hits:&mut Vec<HitRegion>){
        match self.view{View::List=>self.list(p,a,hits,false),View::History=>self.list(p,a,hits,true),View::Schedule=>self.schedule(p,a,hits),View::Sound|View::Defaults=>self.sound_page(p,a,hits)}
    }
    fn on_action(&mut self,a:&Action,ctx:&mut Ctx)->bool{
        let Action::Reminder(a)=a else{return false;};
        match *a{
            ActionKind::New=>self.editor(None),
            ActionKind::Edit(id)=>self.editor(Some(id)),
            ActionKind::History=>{self.release();self.view=View::History;self.page=0;},
            ActionKind::Back=>{self.release();self.view=View::List;self.page=0;},
            ActionKind::Defaults=>{self.release();self.prefs=data().defaults;self.view=View::Defaults;self.inherit=false;self.message.clear();},
            ActionKind::Schedule=>{self.release();self.view=View::Schedule;},
            ActionKind::Sound=>{self.release();self.view=View::Sound;},
            ActionKind::Field(i)=>{self.release();self.focus=Some(i);self.fields[i].focus(ctx.hwnd);},
            ActionKind::Clear(i)=>{self.fields[i].text.clear();},
            ActionKind::CycleRepeat=>self.repeat=(self.repeat+1)%REPEATS.len(),
            ActionKind::CycleMode=>{self.inherit=false;self.prefs.mode=(self.prefs.mode+1)%MODES.len();},
            ActionKind::CycleSound=>{self.inherit=false;self.prefs.sound=(self.prefs.sound+1)%SOUNDS.len();},
            ActionKind::Volume(n)=>{self.inherit=false;self.prefs.volume=(i32::from(self.prefs.volume)+n).clamp(0,100)as u8;},
            ActionKind::VolumeTrack=>{},
            ActionKind::SetVolume(v)=>{self.inherit=false;self.prefs.volume=v.min(100);},
            ActionKind::ChooseWav=>{sound::choose(ctx.tx.clone());},
            ActionKind::SoundInterval=>{self.inherit=false;self.prefs.seconds=match self.prefs.seconds{5=>10,10=>15,15=>30,_=>5};},
            ActionKind::Inherit=>{self.inherit=!self.inherit;if self.inherit{self.prefs=data().defaults;}},
            ActionKind::Preview=>{if has_due(){self.message="Complete or snooze the active reminder first".into();}else{let prefs=if self.inherit{data().defaults}else{self.prefs.clone()};self.message=sound::play(&prefs,false).err().unwrap_or("Preview playing".into());}},
            ActionKind::Save=>{if self.view==View::Defaults{if self.prefs.sound==6 && self.prefs.wav.is_empty(){self.message="Choose a WAV file first".into();return true;}let prefs=self.prefs.clone();if change(|d|d.defaults=prefs){self.view=View::List;self.message.clear();}else{self.message=error();}}else{self.save();}},
            ActionKind::Delete(id)=>delete(id),
            ActionKind::Done(id)=>done(id),
            ActionKind::Snooze(id,m)=>{if is_due(id){snooze(id,m);}},
            ActionKind::SnoozeMenu(_)=>{},
            ActionKind::Page(n)=>self.page=(self.page as i32+n).max(0)as usize,
        }
        true
    }
    fn on_event(&mut self,e:&AppEvent,_:&mut Ctx)->bool{
        if let AppEvent::ReminderSound(r)=e {
            match r {
                Ok(path)=>{self.prefs.sound=6;self.prefs.wav=path.clone();self.inherit=false;self.message="Custom sound imported".into();},
                Err(e)=>self.message=e.clone(),
            }
            return true;
        }
        false
    }
    fn on_char(&mut self,c:char,_:&mut Ctx)->bool{
        let Some(i)=self.focus else{return false;};
        if c=='\r'||c=='\u{1b}'{self.release();}else{self.fields[i].type_char(c);}true
    }
    fn holds_open(&self)->bool{self.focus.is_some_and(|i|self.fields[i].has_keyboard())}
    fn on_wheel(&mut self,d:i32)->bool{if matches!(self.view,View::List|View::History){self.page=(self.page as i32-if d>0{1}else{-1}).max(0)as usize;true}else{false}}
}
