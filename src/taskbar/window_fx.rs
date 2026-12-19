//! Experimental, opt-in dock-click window transitions. Genie uses one
//! compositor-driven animation and a temporary window-only image; Scale
//! and Fade & Scale retain DWM thumbnails. No global setting changes.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::Once;
use std::time::Instant;
mod genie;
use windows::Foundation::Numerics::Vector2;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE,
    DWM_TNP_SOURCECLIENTAREAONLY, DWM_TNP_VISIBLE, DWMWA_EXTENDED_FRAME_BOUNDS, DWMWA_TRANSITIONS_FORCEDISABLED,
    DwmFlush, DwmGetWindowAttribute, DwmSetWindowAttribute, DwmQueryThumbnailSourceSize, DwmRegisterThumbnail,
    DwmUnregisterThumbnail, DwmUpdateThumbnailProperties,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetForegroundWindow, GetWindowDisplayAffinity, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId,
    GWL_EXSTYLE,
    HWND_TOPMOST, IsIconic, IsWindowVisible, KillTimer, MA_NOACTIVATE,
    RegisterClassExW, SWP_NOACTIVATE, SWP_SHOWWINDOW, SWP_HIDEWINDOW, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetTimer, SetWindowPos,
    WM_MOUSEACTIVATE, WM_NCHITTEST, WM_TIMER, WNDCLASSEXW, WS_EX_NOACTIVATE,
    WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{BOOL, Interface, PCWSTR, w};

use crate::config::{CustomCfg, WindowEffect};
use crate::layout::RectI;
use crate::render::device::RenderDevice;
use super::{geometry::Side, winwatch};

const CLASS:PCWSTR=w!("PixelPerchWindowEffect");
const TIMER:usize=1;
const FRAME_MS:u32=16;
#[cfg(test)]
const STRIPS:usize=genie::BANDS;
const REMEMBERED:usize=32;
// Deformation duration remains user-configurable. Only the final image
// handoff uses a short compositor blend, with a bounded watchdog.
const HANDOFF_HOLD_MS:u64=24;
const HANDOFF_FADE_MS:u64=64;
const HANDOFF_MAX_MS:u64=160;
// Do not hide an actual window until the stationary snapshot has been
// presented by the compositor. If preparation stalls, use Windows.
const MINIMIZE_PREPARE_MS:u64=36;
const MINIMIZE_PREPARE_MAX_MS:u64=180;
// Ordinary foreground images expire after five seconds. A just-restored
// image can bridge at most another 1.5s while its actual refresh is pending.
const EXTERNAL_FRESH_MS:u64=5_000;
const EXTERNAL_RESTORE_GRACE_MS:u64=1_500;
const EXTERNAL_REFRESH_AGE_MS:u64=4_000;
fn restore_image_deadline(captured:u64,restored:u64)->u64{
    captured.saturating_add(EXTERNAL_FRESH_MS).max(restored.saturating_add(EXTERNAL_RESTORE_GRACE_MS))
        .min(captured.saturating_add(EXTERNAL_FRESH_MS+EXTERNAL_RESTORE_GRACE_MS))
}
// Keep the 10D total retained-image ceiling, sharing it between the two caches.
const EXTERNAL_RECENT_LIMIT:usize=2;
const TOTAL_CACHED_IMAGES:usize=3;
fn external_capacity(restore_count:usize)->usize{
    EXTERNAL_RECENT_LIMIT.min(TOTAL_CACHED_IMAGES.saturating_sub(restore_count))
}
const EXTERNAL_EVENT_MAX_MS:u32=250;
fn fresh_external_event(now:u32,event:u32)->bool{now.wrapping_sub(event)<=EXTERNAL_EVENT_MAX_MS}

#[derive(Clone)]
struct Location {
    hwnd:isize,
    pid:u32,
    rect:RectI,
    picture:Option<genie::Snapshot>,
}

struct ExternalSnapshot {
    hwnd:isize,
    pid:u32,
    full:RectI,
    visible:RectI,
    regions:Vec<RectI>,
    captured:u64,
    valid_until:u64,
    picture:genie::Snapshot,
}

thread_local! {
    static EXTERNAL:RefCell<VecDeque<ExternalSnapshot>>=const{RefCell::new(VecDeque::new())};
    static ACTIVE:RefCell<Option<Motion>>=const{RefCell::new(None)};
    // Geometry and at most two short-lived GPU window images, never on disk.
    static LOCATIONS:RefCell<VecDeque<Location>>=const{RefCell::new(VecDeque::new())};
}

fn now()->u64 { unsafe{GetTickCount64()} }
fn process(h:HWND)->u32 {
    let mut pid=0;
    unsafe{GetWindowThreadProcessId(h,Some(&mut pid));}
    pid
}
fn bounds(h:HWND)->Option<RectI>{
    let mut r=RECT::default();
    unsafe {
        if DwmGetWindowAttribute(h,DWMWA_EXTENDED_FRAME_BOUNDS,(&mut r as *mut RECT).cast(),size_of::<RECT>() as u32).is_err() {
            GetWindowRect(h,&mut r).ok()?;
        }
    }
    let r=RectI{left:r.left,top:r.top,right:r.right,bottom:r.bottom};
    (r.width()>0 && r.height()>0).then_some(r)
}
fn inside(r:RectI,m:RectI)->bool {
    r.width()>0 && r.height()>0 && r.left>=m.left && r.top>=m.top && r.right<=m.right && r.bottom<=m.bottom
}
/// Check a rectangle against the actual display union, not just the
/// virtual bounding box (which can include gaps with portrait monitors).
fn covered_by_displays(r:RectI,displays:&[RectI])->bool {
    if r.width()<=0 || r.height()<=0{return false;}
    let mut uncovered=vec![r];
    for m in displays {
        let mut next=Vec::new();
        for u in uncovered {
            let i=RectI{left:u.left.max(m.left),top:u.top.max(m.top),
                right:u.right.min(m.right),bottom:u.bottom.min(m.bottom)};
            if i.width()<=0 || i.height()<=0 {next.push(u);continue;}
            for p in [
                RectI{right:i.left,..u},
                RectI{left:i.right,..u},
                RectI{left:i.left,right:i.right,bottom:i.top,..u},
                RectI{left:i.left,right:i.right,top:i.bottom,..u},
            ] {
                if p.width()>0 && p.height()>0{next.push(p);}
            }
        }
        if next.is_empty(){return true;}
        uncovered=next;
    }
    false
}
/// The bounding rectangle and precise union of visible monitor pieces.
/// If the window spans staggered displays (landscape + portrait), the
/// bounding rectangle contains an off-desktop gap. Preserve that gap as
/// transparent pixels in the window-only snapshot, rather than rejecting
/// the transition or displaying pixels from the hidden part of the window.
fn visible_genie_geometry(r:RectI,displays:&[RectI])->Option<(RectI,Vec<RectI>)>{
    if r.width()<=0 || r.height()<=0{return None;}
    let mut regions:Vec<RectI>=displays.iter().map(|m|RectI{
        left:r.left.max(m.left),top:r.top.max(m.top),
        right:r.right.min(m.right),bottom:r.bottom.min(m.bottom),
    }).filter(|i|i.width()>0 && i.height()>0).collect();
    let visible=regions.iter().copied().reduce(|a,b|a.union(&b))?;
    if covered_by_displays(visible,&regions){
        // Common case: no mask gap or overlapping monitor pieces.
        regions=vec![visible];
    }else{
        // Stable order for cached image validation, including display clones.
        regions.sort_by_key(|r|(r.left,r.top,r.right,r.bottom));
        regions.dedup();
    }
    Some((visible,regions))
}
/// Bound overlay allocation even if there is physical empty desktop space
/// between the source and the dock. Genie already has a visible source mask.
fn bounded_transition_frame(from:RectI,to:RectI,dock_monitor:RectI)->Option<RectI>{
    if from.width()<=0 || from.height()<=0 || !inside(to,dock_monitor){return None;}
    let frame=from.union(&to);
    if frame.width()>8192 || frame.height()>8192{return None;}
    Some(frame)
}
/// The other effects require a complete rectangular source.
fn valid_transition_frame(from:RectI,to:RectI,source_displays:&[RectI],dock_monitor:RectI)->Option<RectI>{
    if !covered_by_displays(from,source_displays){return None;}
    bounded_transition_frame(from,to,dock_monitor)
}

/// Only suppress the specific foreign window's DWM transition if its
/// previous setting can be read and the write succeeds. Never touch the
/// user's global animation setting. The guard is held just for the actual
/// minimize/restore call and compositor handoff, not the animation lifetime.
struct NativeTransitionGuard {
    hwnd:HWND,
    pid:u32,
    previous:BOOL,
}
impl NativeTransitionGuard {
    fn acquire(hwnd:HWND,pid:u32)->Option<Self>{
        let mut previous=BOOL(0);
        let read=unsafe{DwmGetWindowAttribute(hwnd,DWMWA_TRANSITIONS_FORCEDISABLED,
            (&mut previous as *mut BOOL).cast(),size_of::<BOOL>() as u32)};
        if let Err(e)=read{
            crate::log::debug(&format!("genie: native transition state unavailable ({e}); leaving Windows alone"));
            return None;
        }
        if previous.as_bool(){return None;} // Already disabled by its owner.
        let disabled=BOOL(1);
        let result=unsafe{DwmSetWindowAttribute(hwnd,DWMWA_TRANSITIONS_FORCEDISABLED,
            (&disabled as *const BOOL).cast(),size_of::<BOOL>() as u32)};
        if let Err(e)=result{
            crate::log::debug(&format!("genie: native transition suppression unavailable ({e})"));
            return None;
        }
        crate::log::debug("genie: native window transition suppressed for handoff");
        Some(Self{hwnd,pid,previous})
    }
}
impl Drop for NativeTransitionGuard {
    fn drop(&mut self){
        if process(self.hwnd)!=self.pid{return;}
        let result=unsafe{DwmSetWindowAttribute(self.hwnd,DWMWA_TRANSITIONS_FORCEDISABLED,
            (&self.previous as *const BOOL).cast(),size_of::<BOOL>() as u32)};
        if result.is_err(){crate::log::debug("genie: could not restore window transition setting");}
    }
}
/// Give the compositor one opportunity to present the current overlay
/// before changing the native window or releasing the overlay. This is
/// only used at the two handoff boundaries, never on animation frames.
fn flush_handoff(){
    unsafe{let _=DwmFlush();}
}
fn target_icon(r:RectI)->RectI {
    let n=((r.width().min(r.height()) as f32)*0.72).round().max(1.0) as i32;
    let x=r.left+(r.width()-n)/2;
    let y=r.top+(r.height()-n)/2;
    RectI{left:x,top:y,right:x+n,bottom:y+n}
}
fn lerp(a:i32,b:i32,t:f32)->i32 {(a as f32+(b-a) as f32*t).round() as i32}
fn ease(t:f32)->f32{let x=t.clamp(0.0,1.0);x*x*(3.0-2.0*x)}
fn cut(a:i32,b:i32,i:usize,n:usize)->i32{a+((b-a) as i64*i as i64/n as i64) as i32}

/// Each strip uses a contiguous source and destination interval along the
/// dock's inward axis. The cross-axis taper travels towards the dock.
fn strip_destination(from:RectI,to:RectI,side:Side,effect:WindowEffect,i:usize,n:usize,t:f32)->RectI {
    let p=ease(t);
    let mid=(i as f32+0.5)/n as f32;
    let near=if matches!(side,Side::Bottom|Side::Right){mid}else{1.0-mid};
    let taper=if effect==WindowEffect::Genie {
        (p+0.74*(std::f32::consts::PI*p).sin()*(near-0.5)).clamp(0.0,1.0)
    }else{p};
    let x0=lerp(from.left,to.left,p);let x1=lerp(from.right,to.right,p);
    let y0=lerp(from.top,to.top,p);let y1=lerp(from.bottom,to.bottom,p);
    if side.is_vertical(){
        RectI{left:cut(x0,x1,i,n),right:cut(x0,x1,i+1,n),top:lerp(from.top,to.top,taper),bottom:lerp(from.bottom,to.bottom,taper)}
    }else{
        RectI{left:lerp(from.left,to.left,taper),right:lerp(from.right,to.right,taper),top:cut(y0,y1,i,n),bottom:cut(y0,y1,i+1,n)}
    }
}
fn strip_source(w:i32,h:i32,side:Side,i:usize,n:usize)->RECT{
    if side.is_vertical(){RECT{left:cut(0,w,i,n),right:cut(0,w,i+1,n),top:0,bottom:h}}
    else{RECT{left:0,right:w,top:cut(0,h,i,n),bottom:cut(0,h,i+1,n)}}
}
fn local(r:RectI,frame:RectI)->RECT{
    RECT{left:r.left-frame.left,top:r.top-frame.top,right:r.right-frame.left,bottom:r.bottom-frame.top}
}

struct Thumb(isize);
impl Drop for Thumb { fn drop(&mut self){unsafe{let _=DwmUnregisterThumbnail(self.0);}} }

struct Overlay {
    hwnd:HWND,
    target:Option<DesktopWindowTarget>,
    thumbs:Vec<Thumb>,
    frame:RectI,
    source_size:(i32,i32),
    genie:Option<genie::Surface>,
}
impl Overlay {
    fn open(dev:&RenderDevice,source:HWND,frame:RectI,effect:WindowEffect,picture:Option<genie::Snapshot>,
        from:RectI,to:RectI,side:Side,restoring:bool)->Option<Self>{
        register();
        let instance=unsafe{GetModuleHandleW(None)}.ok()?;
        let ex=WS_EX_TOOLWINDOW|WS_EX_TOPMOST|WS_EX_NOACTIVATE|WS_EX_TRANSPARENT|WS_EX_NOREDIRECTIONBITMAP;
        let hwnd=unsafe{
            CreateWindowExW(ex,CLASS,w!(""),WS_POPUP,frame.left,frame.top,frame.width(),frame.height(),None,None,Some(instance.into()),None)
        }.ok()?;
        let mut o=Self{hwnd,target:None,thumbs:Vec::new(),frame,source_size:(0,0),genie:None};
        // A transparent composition target beneath DWM's pictures, as in the
        // regular window-preview renderer. No glass or opaque backdrop.
        let interop:ICompositorDesktopInterop=dev.compositor.cast().ok()?;
        let target=unsafe{interop.CreateDesktopWindowTarget(hwnd,effect==WindowEffect::Genie)}.ok()?;
        let root=dev.compositor.CreateContainerVisual().ok()?;
        root.SetRelativeSizeAdjustment(Vector2{x:1.0,y:1.0}).ok()?;
        target.SetRoot(&root).ok()?;
        o.target=Some(target);
        if effect==WindowEffect::Genie {
            o.genie=Some(genie::Surface::new(dev,&root,frame,picture?,from,to,side,restoring)?);
            return Some(o);
        }
        let first=Thumb(unsafe{DwmRegisterThumbnail(hwnd,source)}.ok()?);
        let size=unsafe{DwmQueryThumbnailSourceSize(first.0)}.ok()?;
        if size.cx<1 || size.cy<1 {return None;}
        o.source_size=(size.cx,size.cy);
        o.thumbs.push(first);
        Some(o)
    }
    fn frame(&self,from:RectI,to:RectI,side:Side,effect:WindowEffect,t:f32)->bool{
        let n=self.thumbs.len();
        let opacity=match effect {
            WindowEffect::FadeScale=>(255.0*(1.0-ease(t))).round() as u8,
            _=> (255.0*(1.0-0.65*ease(((t-0.82)/0.18).clamp(0.0,1.0)))).round() as u8,
        };
        if self.genie.is_some(){return true;} // Genie has its own compositor clock.
        for (i,thumb) in self.thumbs.iter().enumerate(){
            let r=strip_destination(from,to,side,effect,i,n,t);
            let visible=r.width()>0 && r.height()>0 && opacity>0;
            let p=DWM_THUMBNAIL_PROPERTIES{
                dwFlags:if visible {DWM_TNP_RECTDESTINATION|DWM_TNP_RECTSOURCE|DWM_TNP_OPACITY|DWM_TNP_VISIBLE|DWM_TNP_SOURCECLIENTAREAONLY}else{DWM_TNP_VISIBLE},
                rcDestination:local(r,self.frame),
                rcSource:strip_source(self.source_size.0,self.source_size.1,side,i,n),
                opacity,
                fVisible:BOOL(if visible{1}else{0}),
                fSourceClientAreaOnly:BOOL(0),
            };
            if unsafe{DwmUpdateThumbnailProperties(thumb.0,&p)}.is_err(){return false;}
        }
        true
    }
    fn hide(&self){
        unsafe{let _=SetWindowPos(self.hwnd,None,0,0,0,0,
            SWP_HIDEWINDOW|SWP_NOACTIVATE|SWP_NOMOVE|SWP_NOSIZE|SWP_NOZORDER);}
    }
    fn show(&self,dock:HWND)->bool{
        unsafe{
            // Genie is a temporary window image, not part of the task icon.
            // Keep it directly behind the existing topmost dock so even a
            // transparent dock draws its real icons over the shrinking image.
            // Do not change the dock's own position or z-order.
            let after=if self.genie.is_some(){
                if dock.0.is_null() || !IsWindowVisible(dock).as_bool()
                    || (GetWindowLongPtrW(dock,GWL_EXSTYLE)&WS_EX_TOPMOST.0 as isize)==0{return false;}
                dock
            }else{HWND_TOPMOST};
            SetWindowPos(self.hwnd,Some(after),self.frame.left,self.frame.top,self.frame.width(),self.frame.height(),SWP_SHOWWINDOW|SWP_NOACTIVATE).is_ok()
            && SetTimer(Some(self.hwnd),TIMER,FRAME_MS,None)!=0
        }
    }
}
impl Drop for Overlay {
    fn drop(&mut self){
        self.thumbs.clear();
        self.genie.take();
        self.target.take();
        unsafe{let _=KillTimer(Some(self.hwnd),TIMER);let _=DestroyWindow(self.hwnd);}
    }
}

/// Only created after the actual app has been told to restore. A new click,
/// topology change or shutdown can drop the overlay immediately without
/// restoring that same window a second time.
struct RestoreHandoff {
    started:Instant,
    fading:Option<Instant>,
}

fn matching_handoff_rect(a:RectI,b:RectI)->bool{
    [(a.left,b.left),(a.top,b.top),(a.right,b.right),(a.bottom,b.bottom)]
        .iter().all(|(x,y)|(*x as i64-*y as i64).abs()<=2)
}

struct MinimizeHandoff {
    picture:Option<genie::Snapshot>,
    full:RectI,
    foreground:HWND,
}

struct Motion {
    overlay:Overlay,
    h:isize,
    pid:u32,
    from:RectI,
    to:RectI,
    side:Side,
    effect:WindowEffect,
    restoring:bool,
    start:Instant,
    duration:u64,
    handoff:Option<RestoreHandoff>,
    pending_minimize:Option<MinimizeHandoff>,
}

impl Motion {
    fn valid(&self)->bool {process(HWND(self.h as *mut _))==self.pid}
    fn pending_source_valid(&self,p:&MinimizeHandoff)->bool{
        let hwnd=HWND(self.h as *mut _);
        self.valid() && unsafe{!IsIconic(hwnd).as_bool() && IsWindowVisible(hwnd).as_bool()
            && GetForegroundWindow()==p.foreground} && bounds(hwnd)==Some(p.full)
    }

    /// Called outside the ACTIVE borrow: ShowWindow can send messages.
    /// Only after the compositor's preparation batch completes do we hide
    /// the original and start the ordinary Genie animation.
    fn begin_minimize_handoff(&mut self)->bool{
        let Some(p)=self.pending_minimize.take()else{return false;};
        if !self.pending_source_valid(&p){return false;}
        let hwnd=HWND(self.h as *mut _);
        if !self.overlay.genie.as_ref().is_some_and(|g|g.completed() && g.hold_open()){
            // Preparation timed out. Drop the overlay before the regular
            // Windows minimize so a half-prepared image cannot flash.
            crate::log::debug("genie: minimize preparation unavailable; using Windows");
            self.overlay.hide();
            winwatch::minimize(self.h);
            return false;
        }
        flush_handoff();
        let native=NativeTransitionGuard::acquire(hwnd,self.pid);
        winwatch::minimize(self.h);
        flush_handoff();
        drop(native);
        if !self.valid() || !unsafe{IsIconic(hwnd)}.as_bool(){return false;}
        remember_location(self.h,self.pid,self.from,p.picture);
        let Some(g)=&mut self.overlay.genie else{return false;};
        if !g.start(self.duration,false){
            crate::log::debug("genie: minimize animation start failed after native minimize");
            return false;
        }
        self.start=Instant::now();
        true
    }

    fn tick(&mut self)->bool{
        if !self.valid(){return false;}
        let hwnd=HWND(self.h as *mut _);
        if let Some(handoff)=&mut self.handoff{
            // Do not leave a fading picture in front of another app or
            // reanimate a window that the user just minimized again.
            if unsafe{IsIconic(hwnd).as_bool() || !IsWindowVisible(hwnd).as_bool()
                || GetForegroundWindow()!=hwnd}{return false;}
            let elapsed=handoff.started.elapsed().as_millis() as u64;
            if elapsed>=HANDOFF_MAX_MS{return false;}
            if let Some(fade)=handoff.fading{
                return (fade.elapsed().as_millis() as u64)<HANDOFF_FADE_MS+FRAME_MS as u64;
            }
            if elapsed>=HANDOFF_HOLD_MS{
                if !self.overlay.genie.as_ref().is_some_and(|g|g.fade_handoff(HANDOFF_FADE_MS)){return false;}
                handoff.fading=Some(Instant::now());
            }
            return true;
        }
        // If Windows or the app changed the state in the meantime, do not
        // force a stale transition over the user.
        if !unsafe{IsIconic(hwnd)}.as_bool(){return false;}
        if let Some(g)=&self.overlay.genie{
            // The timer is only a lifetime/validity watchdog. No per-frame
            // painting or transform updates for the Genie effect.
            let elapsed=self.start.elapsed().as_millis() as u64;
            if elapsed>=self.duration+150{return false;}
            return !(elapsed+16>=self.duration && g.completed());
        }
        let p=(self.start.elapsed().as_secs_f32()*1000.0/self.duration as f32).clamp(0.0,1.0);
        if p>=1.0{return false;}
        let ok=self.overlay.frame(self.from,self.to,self.side,self.effect,if self.restoring{1.0-p}else{p});
        if !ok{crate::log::debug("window effect: renderer frame failed; finishing with native action");}
        ok
    }

    /// Normal completed Genie restore only: hold its last open frame
    /// above the newly restored window, allow DWM a presentation, then
    /// fade out. Do not blend if Windows restored to different bounds or
    /// focus was taken by another window.
    fn begin_restore_handoff(&mut self)->bool{
        if self.handoff.is_some() || !self.restoring || self.effect!=WindowEffect::Genie || !self.valid(){return false;}
        let hwnd=HWND(self.h as *mut _);
        if !unsafe{IsIconic(hwnd)}.as_bool(){return false;}
        if !self.overlay.genie.as_ref().is_some_and(|g|g.hold_open()){return false;}
        // Mark the action before activating: even a failed handoff must
        // never issue a second restore in finish().
        self.handoff=Some(RestoreHandoff{started:Instant::now(),fading:None});
        let native=NativeTransitionGuard::acquire(hwnd,self.pid);
        winwatch::activate(self.h);
        flush_handoff();
        drop(native);
        if !self.valid() || unsafe{IsIconic(hwnd).as_bool() || !IsWindowVisible(hwnd).as_bool()
            || GetForegroundWindow()!=hwnd}{return false;}
        let displays:Vec<_>=crate::monitors::enumerate().into_iter().map(|m|m.rect).collect();
        let actual=bounds(hwnd).and_then(|r|visible_genie_geometry(r,&displays)).map(|(r,_)|r);
        if !actual.is_some_and(|r|matching_handoff_rect(r,self.from)){
            crate::log::debug("genie: restored geometry changed, skipping image blend");
            return false;
        }
        self.handoff=Some(RestoreHandoff{started:Instant::now(),fading:None});
        true
    }

    fn finish(mut self){
        if let Some(p)=self.pending_minimize.take(){
            // An intervening click/settings change can finish the requested
            // minimize without leaving a delayed native action behind.
            self.overlay.hide();
            if self.pending_source_valid(&p){
                winwatch::minimize(self.h);
            }
            return;
        }
        if self.handoff.is_none() && self.restoring && self.valid() && unsafe{IsIconic(HWND(self.h as *mut _))}.as_bool(){
            let _native=if self.effect==WindowEffect::Genie{
                NativeTransitionGuard::acquire(HWND(self.h as *mut _),self.pid)
            }else{None};
            winwatch::activate(self.h);
            if self.effect==WindowEffect::Genie{flush_handoff();}
        }
        // Overlay dropped even if the real window disappeared.
    }
}

/// Finish a pending dock click before a fresh one or a settings change.
pub fn finish(){
    let old=ACTIVE.with(|a|a.try_borrow_mut().ok().and_then(|mut a|a.take()));
    if let Some(m)=old{m.finish();}
}
/// A window brought forward by the user outside the dock no longer has a
/// reliable saved minimisation rectangle.
pub fn prune(){
    let restore_count=LOCATIONS.with(|c|{
        let mut c=c.borrow_mut();
        // Closed windows (and recycled HWNDs) cannot use a restore image.
        // Drop their GPU resources now instead of retaining them until TTL.
        c.retain(|r| process(HWND(r.hwnd as *mut _))==r.pid);
        let mut count=0;
        for r in c.iter_mut().rev(){
            if let Some(p)=&r.picture {
                if p.expired() || count>=2 {r.picture=None;}
                else {count+=1;}
            }
        }
        count
    });
    let tick=now();
    EXTERNAL.with(|c|{
        let mut c=c.borrow_mut();
        c.retain(|s|tick<=s.valid_until
            && process(HWND(s.hwnd as *mut _))==s.pid);
        let limit=external_capacity(restore_count);
        while c.len()>limit{
            // A minimized cached HWND might be awaiting its passive event.
            // Keep it preferentially; otherwise evict the oldest image.
            let i=c.iter().position(|s|!unsafe{IsIconic(HWND(s.hwnd as *mut _))}.as_bool()).unwrap_or(0);
            c.remove(i);
        }
    });
}
pub fn forget_restored(h:isize,seed_external:bool){
    prune();
    if !unsafe{IsIconic(HWND(h as *mut _))}.as_bool(){
        if seed_external{let _=seed_external_from_restore(h);}
        LOCATIONS.with(|c|c.borrow_mut().retain(|r|r.hwnd!=h));
    }
}
/// Shutdown or monitor topology changed: don't activate a window after exit.
pub fn cancel(){
    let old=ACTIVE.with(|a|a.try_borrow_mut().ok().and_then(|mut a|a.take()));
    drop(old);
    LOCATIONS.with(|c|c.borrow_mut().clear());
    clear_external();
}

fn register(){
    static ONCE:Once=Once::new();
    ONCE.call_once(||unsafe{
        let Ok(instance)=GetModuleHandleW(None)else{return;};
        let wc=WNDCLASSEXW{cbSize:size_of::<WNDCLASSEXW>() as u32,lpfnWndProc:Some(wndproc),hInstance:instance.into(),lpszClassName:CLASS,..Default::default()};
        RegisterClassExW(&wc);
    });
}
unsafe extern "system" fn wndproc(hwnd:HWND,msg:u32,wp:WPARAM,lp:LPARAM)->LRESULT{
    match msg {
        WM_NCHITTEST=>return LRESULT(-1), // HTTRANSPARENT
        WM_MOUSEACTIVATE=>return LRESULT(MA_NOACTIVATE as isize),
        WM_TIMER if wp.0==TIMER=>{
            let old=ACTIVE.with(|a|{
                let Ok(mut a)=a.try_borrow_mut()else{return None;};
                let Some(m)=a.as_mut()else{return None;};
                if m.overlay.hwnd!=hwnd{return None;}
                if let Some(p)=&m.pending_minimize{
                    let ready=m.overlay.genie.as_ref().is_some_and(|g|g.completed());
                    let timed_out=m.start.elapsed().as_millis() as u64>=MINIMIZE_PREPARE_MAX_MS;
                    return if ready || timed_out || !m.pending_source_valid(p){a.take()}else{None};
                }
                if !m.tick(){a.take()}else{None}
            });
            if let Some(mut m)=old{
                // Release the RefCell borrow before ShowWindow/activation:
                // those APIs may send synchronous window messages.
                let keep=if m.pending_minimize.is_some(){m.begin_minimize_handoff()}
                    else{m.begin_restore_handoff()};
                if keep{
                    ACTIVE.with(|a|{
                        if let Ok(mut a)=a.try_borrow_mut(){
                            if a.is_none(){*a=Some(m);}
                        }
                    });
                }else{m.finish();}
            }
            return LRESULT(0);
        }
        _=>{}
    }
    unsafe{DefWindowProcW(hwnd,msg,wp,lp)}
}

/// The experiment is scoped to the existing explicit borderless Genie opt-in.
pub fn external_enabled(cfg:&CustomCfg)->bool{
    cfg.window_animations && cfg.window_effect==WindowEffect::Genie
        && cfg.genie_borderless_capture && crate::ui::hover::animations_on()
        && std::env::var_os("PIXELPERCH_DISABLE_UNIVERSAL_GENIE").is_none()
}

pub fn clear_external(){EXTERNAL.with(|c|c.borrow_mut().clear());}
pub fn discard_external(h:isize){EXTERNAL.with(|c|c.borrow_mut().retain(|s|s.hwnd!=h));}

fn remember_external(s:ExternalSnapshot){
    EXTERNAL.with(|c|{
        let mut c=c.borrow_mut();
        c.retain(|r|r.hwnd!=s.hwnd);
        c.push_back(s);
    });
    prune();
}

/// Report only opaque window identity and cache age, never window content.
pub fn external_cache_state()->String{
    let tick=now();
    EXTERNAL.with(|c|c.borrow().iter().map(|s|format!("{}:{}ms",s.hwnd,tick.saturating_sub(s.captured)))
        .collect::<Vec<_>>().join(","))
}

fn active_motion()->bool{
    ACTIVE.with(|a|a.try_borrow().map_or(true,|a|a.is_some()))
}

pub fn external_capture_busy()->bool{active_motion()}

pub fn external_needs_refresh(h:isize)->bool{
    let hwnd=HWND(h as *mut _);
    EXTERNAL.with(|c|!c.borrow().iter().any(|s|
        s.hwnd==h && s.pid==process(hwnd) && bounds(hwnd)==Some(s.full)
        && now().saturating_sub(s.captured)<EXTERNAL_REFRESH_AGE_MS))
}

/// A rapid second minimize can occur before WGC has captured the newly
/// restored window. Reuse its already retained bitmap (not a new image) only
/// if genuinely recent, the same process, and the same visible geometry.
/// Never extend its original timestamp or steal a pending native minimize's
/// foreground image.
pub fn seed_external_from_restore(h:isize)->bool{
    let hwnd=HWND(h as *mut _);
    let pid=process(hwnd);
    let mut affinity=0u32;
    if pid==0 || pid==std::process::id() || unsafe{GetForegroundWindow()!=hwnd
        || IsIconic(hwnd).as_bool() || !IsWindowVisible(hwnd).as_bool()}
        || (unsafe{GetWindowDisplayAffinity(hwnd,&mut affinity)}.is_ok() && affinity!=0){return false;}
    let Some(full)=bounds(hwnd)else{return false;};
    let displays:Vec<_>=crate::monitors::enumerate().into_iter().map(|m|m.rect).collect();
    let Some((visible,regions))=visible_genie_geometry(full,&displays)else{return false;};
    let saved=LOCATIONS.with(|c|c.borrow().iter().rev().find(|r|
        r.hwnd==h && r.pid==pid && r.rect==visible).and_then(|r|r.picture.clone()));
    let Some(picture)=saved else{return false;};
    let captured=picture.captured_at();
    if now().saturating_sub(captured)>EXTERNAL_FRESH_MS || !picture.matches_regions(&regions){return false;}
    if EXTERNAL.with(|c|c.borrow().iter().any(|s|
        s.hwnd==h && s.pid==pid && s.full==full && s.captured>=captured)){return false;}
    let valid_until=restore_image_deadline(captured,now());
    remember_external(ExternalSnapshot{hwnd:h,pid,full,visible,regions,captured,valid_until,picture});
    if external_bounds(h).is_some(){
        crate::log::debug(&format!("genie native: reused recent restore image hwnd={h} age_ms={} refresh due",now().saturating_sub(captured)));
        true
    }else{false}
}

// Called at a debounced foreground change / periodic refresh, never from
// the event callback. Only an eligible visible foreground window is read.
pub fn refresh_external(dev:&RenderDevice,cfg:&CustomCfg,h:isize){
    prune();
    if !external_enabled(cfg){clear_external();return;}
    if active_motion(){return;}
    let hwnd=HWND(h as *mut _);
    let pid=process(hwnd);
    if pid==0 || pid==std::process::id() || unsafe{GetForegroundWindow()!=hwnd
        || IsIconic(hwnd).as_bool() || !IsWindowVisible(hwnd).as_bool()}{return;}
    let Some(full)=bounds(hwnd)else{return;};
    let displays:Vec<_>=crate::monitors::enumerate().into_iter().map(|m|m.rect).collect();
    let Some((visible,regions))=visible_genie_geometry(full,&displays)else{return;};
    // Keep a matching recent image until the new capture succeeds. A failed
    // refresh is not a reason to lose an otherwise usable snapshot.
    EXTERNAL.with(|c|c.borrow_mut().retain(|s|s.hwnd!=h ||
        (s.pid==pid && s.full==full && s.regions==regions)));
    let started=now();
    let Some(picture)=genie::capture_cached(dev,hwnd,full,visible,&regions)else{
        crate::log::debug(&format!("genie native: no usable borderless foreground image hwnd={h}"));
        return;
    };
    if process(hwnd)!=pid || bounds(hwnd)!=Some(full) || unsafe{GetForegroundWindow()!=hwnd
        || IsIconic(hwnd).as_bool() || !IsWindowVisible(hwnd).as_bool()}{
        crate::log::debug(&format!("genie native: foreground changed during capture hwnd={h}"));
        return;
    }
    let captured=picture.captured_at();
    remember_external(ExternalSnapshot{
        hwnd:h,pid,full,visible,regions,captured,valid_until:captured.saturating_add(EXTERNAL_FRESH_MS),picture
    });
    let external_bytes=EXTERNAL.with(|c|c.borrow().iter().map(|s|s.picture.pixel_bytes()).sum::<usize>());
    let restore_bytes=LOCATIONS.with(|c|c.borrow().iter().filter_map(|s|s.picture.as_ref())
        .map(genie::Snapshot::pixel_bytes).sum::<usize>());
    crate::log::debug(&format!("genie native: foreground image ready hwnd={h} capture_ms={} retained_pixels_kib={} (not process RAM)",
        now().saturating_sub(started),(external_bytes+restore_bytes)/1024));
}

pub fn external_bounds(h:isize)->Option<RectI>{
    EXTERNAL.with(|c|c.borrow().iter().find(|s|s.hwnd==h
        && now()<=s.valid_until).map(|s|s.visible))
}

/// Native minimize has already occurred. Play the retained image instead of
/// trying to recapture a minimized 160x28 window. Do not issue a second
/// ShowWindow, suppress DWM, or disturb an in-progress dock animation.
pub fn play_external(dev:&RenderDevice,cfg:&CustomCfg,h:isize,event_time:u32,
    anchor:RectI,monitor:RectI,side:Side,dock:HWND)->bool
{
    if !external_enabled(cfg) || active_motion()
        || !fresh_external_event(now() as u32,event_time){
        discard_external(h);return false;
    }
    let saved=EXTERNAL.with(|c|{
        let mut c=c.borrow_mut();
        let i=c.iter().position(|s|s.hwnd==h)?;
        c.remove(i)
    });
    let Some(s)=saved else{return false;};
    let hwnd=HWND(h as *mut _);
    let mut affinity=0u32;
    if now()>s.valid_until || process(hwnd)!=s.pid
        || !unsafe{IsIconic(hwnd)}.as_bool()
        || (unsafe{GetWindowDisplayAffinity(hwnd,&mut affinity)}.is_ok() && affinity!=0){return false;}
    let displays:Vec<_>=crate::monitors::enumerate().into_iter().map(|m|m.rect).collect();
    let Some((from,regions))=visible_genie_geometry(s.full,&displays)else{return false;};
    if from!=s.visible || regions!=s.regions || !s.picture.matches_regions(&regions){return false;}
    let Some((anchor,_))=visible_genie_geometry(anchor,&[monitor])else{return false;};
    let to=target_icon(anchor);
    let Some(frame)=bounded_transition_frame(from,to,monitor)else{return false;};
    let Some(mut overlay)=Overlay::open(dev,hwnd,frame,WindowEffect::Genie,
        Some(s.picture.clone()),from,to,side,false)else{return false;};
    if process(hwnd)!=s.pid || !unsafe{IsIconic(hwnd)}.as_bool(){return false;}
    let duration=cfg.window_duration(false) as u64;
    let Some(g)=&mut overlay.genie else{return false;};
    if !g.hold_open(){return false;}
    if !overlay.show(dock){return false;}
    // No preparation blend is possible: the original is already minimized.
    if !overlay.genie.as_mut().is_some_and(|g|g.start(duration,false)){return false;}
    remember_location(h,s.pid,from,Some(s.picture));
    let motion=Motion{overlay,h,pid:s.pid,from,to,side,effect:WindowEffect::Genie,
        restoring:false,start:Instant::now(),duration,handoff:None,pending_minimize:None};
    ACTIVE.with(|a|*a.borrow_mut()=Some(motion));
    crate::log::debug(&format!("genie native: cached minimize played hwnd={h} age_ms={}",now().saturating_sub(s.captured)));
    true
}

/// Only called for explicit task-icon clicks, never for shell events.
/// Restore requires a location from a successful dock minimise.
pub fn play(dev:&RenderDevice,cfg:&CustomCfg,h:isize,anchor:RectI,monitor:RectI,side:Side,dock:HWND,restoring:bool)->bool{
    finish();
    prune();
    if !cfg.genie_borderless_capture{genie::reset_borderless_access();}
    if !cfg.window_animations || cfg.window_effect==WindowEffect::Default ||
        (restoring && !cfg.window_animate_restore) || !crate::ui::hover::animations_on(){return false;}
    let hwnd=HWND(h as *mut _);
    let pid=process(hwnd);
    if pid==0 || unsafe{IsIconic(hwnd)}.as_bool()!=restoring || !unsafe{IsWindowVisible(hwnd)}.as_bool(){return false;}
    // An enlarged/edge-aligned dock icon can be partially outside the
    // monitor, particularly with transparent docks and mixed DPI. Use
    // its visible portion for Genie; keep other effects unchanged.
    let anchor=if inside(anchor,monitor){anchor}
        else if cfg.window_effect==WindowEffect::Genie{
            let Some((r,_))=visible_genie_geometry(anchor,&[monitor])else{
                crate::log::debug("genie: dock icon has no visible destination");
                return false;
            };
            r
        }else{return false;};
    let saved=if restoring{
        LOCATIONS.with(|c|c.borrow().iter().rev().find(|r|r.hwnd==h && r.pid==pid).cloned())
    }else{None};
    let from=if restoring{saved.as_ref().map(|r|r.rect)}else{bounds(hwnd)};
    let Some(from)=from else{
        crate::log::debug("window effect: no remembered restore bounds; using Windows");
        return false;
    };
    // The destination is always the dock icon that the user actually
    // clicked. A Genie image can cross connected displays in physical
    // screen coordinates; the real window is never moved. Keep the unchanged
    // single-monitor rule for the other experimental effects.
    let full=from;
    let source_displays=if cfg.window_effect==WindowEffect::Genie{
        let mut displays:Vec<_>=crate::monitors::enumerate().into_iter().map(|m|m.rect).collect();
        if !displays.contains(&monitor){displays.push(monitor);}
        displays
    }else{vec![monitor]};
    let (from,regions)=if cfg.window_effect==WindowEffect::Genie{
        let Some((visible,regions))=visible_genie_geometry(from,&source_displays)else{
            crate::log::debug("genie: no visible window area; using Windows");
            return false;
        };
        // Cached snapshots already have their precise visible bounds. If
        // the desktop changed, don't stretch their pixels to a new crop.
        if restoring && visible!=from{
            crate::log::debug("genie: remembered visible bounds changed; using Windows");
            return false;
        }
        (visible,regions)
    }else{(from,Vec::new())};
    let to=target_icon(anchor);
    let frame=if cfg.window_effect==WindowEffect::Genie{
        bounded_transition_frame(from,to,monitor)
    }else{valid_transition_frame(from,to,&source_displays,monitor)};
    let Some(frame)=frame else{
        crate::log::debug("window effect: invalid monitor transition bounds; using Windows");
        return false;
    };
    let picture=if cfg.window_effect==WindowEffect::Genie{
        let p=if restoring{saved.and_then(|r|r.picture).filter(|p|!p.expired() && p.matches_regions(&regions))}
            else{genie::capture(dev,hwnd,full,from,&regions,cfg.genie_borderless_capture)};
        if p.is_none(){
            crate::log::debug("window effect: no usable window image; using native animation");
            return false;
        }
        p
    }else{None};
    // Capture may take one compositor frame. Don't animate a stale
    // image if the clicked window has closed, moved, or been minimized
    // by another action during that wait.
    if cfg.window_effect==WindowEffect::Genie && !restoring
        && (process(hwnd)!=pid || unsafe{IsIconic(hwnd).as_bool() || !IsWindowVisible(hwnd).as_bool()}
            || bounds(hwnd)!=Some(full)){
        crate::log::debug("genie: source changed while capturing");
        return false;
    }
    let Some(mut overlay)=Overlay::open(dev,hwnd,frame,cfg.window_effect,picture.clone(),from,to,side,restoring)else{
        crate::log::debug("window effect: renderer setup failed; using Windows");
        return false;
    };
    if !overlay.frame(from,to,side,cfg.window_effect,if restoring{1.0}else{0.0}) || !overlay.show(dock){
        crate::log::debug("window effect: initial frame failed; using Windows");
        return false;
    }
    let duration=cfg.window_duration(restoring) as u64;
    let genie_minimize=cfg.window_effect==WindowEffect::Genie && !restoring;
    if genie_minimize{
        let Some(g)=&mut overlay.genie else{return false;};
        if !g.prepare_minimize(MINIMIZE_PREPARE_MS){
            crate::log::debug("genie: minimize preparation could not start; using Windows");
            return false;
        }
        let pending_minimize=Some(MinimizeHandoff{picture,full,foreground:unsafe{GetForegroundWindow()}});
        let motion=Motion{overlay,h,pid,from,to,side,effect:cfg.window_effect,restoring,start:Instant::now(),duration,handoff:None,pending_minimize};
        ACTIVE.with(|a|*a.borrow_mut()=Some(motion));
        return true;
    }
    if let Some(g)=&mut overlay.genie{
        if !g.start(duration,restoring){
            crate::log::debug("window effect: compositor start failed; using Windows");
            return false;
        }
    }
    let motion=Motion{overlay,h,pid,from,to,side,effect:cfg.window_effect,restoring,start:Instant::now(),duration,handoff:None,pending_minimize:None};
    ACTIVE.with(|a|*a.borrow_mut()=Some(motion));
    // Preserve the existing Scale/FadeScale path.
    if !restoring{
        remember_location(h,pid,from,picture);
        winwatch::minimize(h);
    }
    true
}

fn remember_location(h:isize,pid:u32,rect:RectI,picture:Option<genie::Snapshot>){
    LOCATIONS.with(|c|{
        let mut c=c.borrow_mut();
        c.retain(|r|r.hwnd!=h);
        c.push_back(Location{hwnd:h,pid,rect,picture});
        while c.len()>REMEMBERED{c.pop_front();}
    });
    prune();
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn restore_grace_does_not_renew_an_old_snapshot_forever(){
        assert_eq!(restore_image_deadline(1000,3000),6000);
        assert_eq!(restore_image_deadline(1000,5700),7200);
        assert_eq!(restore_image_deadline(1000,9000),7500);
    }
    #[test]
    fn external_cache_shares_the_existing_three_image_budget(){
        assert_eq!(external_capacity(0),2);
        assert_eq!(external_capacity(1),2);
        assert_eq!(external_capacity(2),1);
    }
    #[test]
    fn external_minimize_events_are_recent_even_across_tick_wrap(){
        assert!(fresh_external_event(1200,1000));
        assert!(!fresh_external_event(1260,1000));
        assert!(fresh_external_event(10,u32::MAX-10));
        assert!(!fresh_external_event(1000,1001));
    }
    #[test]
    fn genie_transition_accepts_secondary_screens_on_all_sides(){
        let primary=RectI{left:0,top:0,right:1920,bottom:1080};
        let dock=RectI{left:900,top:1020,right:940,bottom:1060};
        for secondary in [
            RectI{left:-1920,top:0,right:0,bottom:1080},
            RectI{left:1920,top:0,right:3840,bottom:1080},
            RectI{left:0,top:-1080,right:1920,bottom:0},
            RectI{left:0,top:1080,right:1920,bottom:2160},
        ]{
            let from=RectI{left:secondary.left+40,top:secondary.top+30,right:secondary.right-20,bottom:secondary.bottom-10};
            assert_eq!(valid_transition_frame(from,dock,&[secondary,primary],primary),Some(from.union(&dock)));
        }
        let offscreen=RectI{left:-100,top:0,right:100,bottom:300};
        assert!(valid_transition_frame(offscreen,dock,&[primary],primary).is_none());
    }
    #[test]
    fn genie_accepts_window_spanning_landscape_and_portrait(){
        let main=RectI{left:0,top:0,right:1920,bottom:1080};
        let portrait=RectI{left:1920,top:-400,right:3000,bottom:1520};
        let dock=RectI{left:900,top:1020,right:940,bottom:1060};
        let across=RectI{left:1450,top:240,right:2600,bottom:850};
        assert_eq!(valid_transition_frame(across,dock,&[main,portrait],main),
            Some(across.union(&dock)));
        // The monitor seam is covered, but the empty space above the
        // landscape display is not.
        let gap=RectI{top:-100,..across};
        assert!(valid_transition_frame(gap,dock,&[main,portrait],main).is_none());
        // Scale/FadeScale still use the dock monitor alone.
        assert!(valid_transition_frame(across,dock,&[main],main).is_none());
        // Reversing layout and monitor order must work in physical pixels.
        let left=RectI{left:-1080,top:-400,right:0,bottom:1520};
        let span=RectI{left:-800,top:200,right:500,bottom:900};
        assert_eq!(valid_transition_frame(span,dock,&[left,main],main),
            Some(span.union(&dock)));
        assert!(covered_by_displays(span,&[main,left]));
    }
    #[test]
    fn genie_crops_partly_offscreen_windows_on_each_edge(){
        let screen=RectI{left:0,top:0,right:1920,bottom:1080};
        let dock=RectI{left:900,top:1020,right:940,bottom:1060};
        for (raw,expected) in [
            (RectI{left:-500,top:100,right:700,bottom:800},
                RectI{left:0,top:100,right:700,bottom:800}),
            (RectI{left:1500,top:100,right:2600,bottom:850},
                RectI{left:1500,top:100,right:1920,bottom:850}),
            (RectI{left:100,top:-300,right:900,bottom:500},
                RectI{left:100,top:0,right:900,bottom:500}),
            (RectI{left:300,top:700,right:1000,bottom:1400},
                RectI{left:300,top:700,right:1000,bottom:1080}),
        ]{
            assert_eq!(visible_genie_geometry(raw,&[screen]),Some((expected,vec![expected])));
            assert_eq!(valid_transition_frame(expected,dock,&[screen],screen),Some(expected.union(&dock)));
            // Non-Genie effects still reject the original offscreen rect.
            assert!(valid_transition_frame(raw,dock,&[screen],screen).is_none());
        }
        let hidden=RectI{left:-900,top:100,right:-100,bottom:800};
        assert!(visible_genie_geometry(hidden,&[screen]).is_none());
        let on_screen=RectI{left:50,top:80,right:1500,bottom:900};
        assert_eq!(visible_genie_geometry(on_screen,&[screen]),Some((on_screen,vec![on_screen])));
    }
    #[test]
    fn genie_crops_negative_coordinates_and_preserves_connected_display_seam(){
        let main=RectI{left:0,top:0,right:1920,bottom:1080};
        let left=RectI{left:-1080,top:-400,right:0,bottom:1520};
        let raw=RectI{left:-1450,top:200,right:600,bottom:900};
        let visible=RectI{left:-1080,..raw};
        assert_eq!(visible_genie_geometry(raw,&[main,left]),Some((visible,vec![visible])));
        assert_eq!(visible_genie_geometry(raw,&[left,main]),Some((visible,vec![visible])));
        // A source spanning the unoccupied desktop gap now keeps two
        // visible pieces, and the missing area is transparent in the image.
        let gap=RectI{top:-150,..raw};
        let masked=RectI{left:-1080,..gap};
        let pieces=vec![RectI{right:0,..masked},RectI{left:0,top:0,..masked}];
        assert_eq!(visible_genie_geometry(gap,&[main,left]),Some((masked,pieces.clone())));
        assert_eq!(visible_genie_geometry(gap,&[left,main]),Some((masked,pieces)));
        let dock=RectI{left:900,top:1020,right:940,bottom:1060};
        assert_eq!(bounded_transition_frame(masked,dock,main),Some(masked.union(&dock)));
        assert!(valid_transition_frame(masked,dock,&[main,left],main).is_none());
        // The user's portrait monitor extends below the landscape monitor.
        let right=RectI{left:1920,top:-400,right:3000,bottom:1520};
        let across=RectI{left:1000,top:500,right:2900,bottom:1400};
        assert_eq!(visible_genie_geometry(across,&[main,right]),Some((across,vec![
            RectI{right:1920,bottom:1080,..across},RectI{left:1920,..across},
        ])));
        // A window partly outside only the portrait monitor still works.
        let portrait=RectI{left:-1500,top:-600,right:-200,bottom:850};
        let cropped=RectI{left:-1080,top:-400,..portrait};
        assert_eq!(visible_genie_geometry(portrait,&[main,left]),
            Some((cropped,vec![cropped])));
    }
    #[test]
    fn genie_accepts_every_partly_visible_corner_of_offset_displays(){
        let primary=RectI{left:0,top:0,right:1920,bottom:1080};
        let portrait=RectI{left:1920,top:-420,right:3000,bottom:1500};
        let left=RectI{left:-1280,top:100,right:0,bottom:1124};
        let displays=[left,primary,portrait];
        let dock=RectI{left:920,top:1030,right:960,bottom:1070};
        for m in displays {
            for (x,y) in [(m.left,m.top),(m.right,m.top),(m.left,m.bottom),(m.right,m.bottom),
                (m.left,(m.top+m.bottom)/2),(m.right,(m.top+m.bottom)/2),
                ((m.left+m.right)/2,m.top),((m.left+m.right)/2,m.bottom)]{
                let raw=RectI{left:x-400,top:y-350,right:x+400,bottom:y+350};
                let (visible,regions)=visible_genie_geometry(raw,&displays).unwrap();
                assert!(!regions.is_empty());
                assert!(regions.iter().all(|r|inside(*r,visible)));
                assert_eq!(bounded_transition_frame(visible,dock,primary),Some(visible.union(&dock)));
                assert_eq!(visible_genie_geometry(visible,&displays),Some((visible,regions)));
            }
        }
        // An icon that protrudes from the bottom of a monitor is still
        // usable as long as the on-screen part is nonempty.
        let anchor=RectI{left:900,top:1035,right:970,bottom:1100};
        let (visible,_)=visible_genie_geometry(anchor,&[primary]).unwrap();
        assert!(inside(target_icon(visible),primary));
    }
    #[test]
    fn restore_blend_only_matches_the_same_visible_window_rectangle(){
        let r=RectI{left:-200,top:250,right:800,bottom:900};
        assert!(matching_handoff_rect(r,r));
        assert!(matching_handoff_rect(r,RectI{left:-198,bottom:898,..r}));
        assert!(!matching_handoff_rect(r,RectI{left:-195,..r}));
        // A restore to another snap zone or monitor must not leave a ghost.
        assert!(!matching_handoff_rect(r,r.union(&RectI{left:-1200,top:0,right:1200,bottom:980})));
    }
    #[test]
    fn strips_start_and_end_at_exact_rectangles_on_all_edges(){
        let from=RectI{left:-800,top:40,right:-100,bottom:540};
        let to=RectI{left:-420,top:700,right:-380,bottom:740};
        for side in [Side::Bottom,Side::Top,Side::Left,Side::Right]{
            for (p,expected) in [(0.0,from),(1.0,to)]{
                let all=(0..STRIPS).map(|i|strip_destination(from,to,side,WindowEffect::Genie,i,STRIPS,p)).reduce(|a,b|a.union(&b)).unwrap();
                assert_eq!(all,expected);
            }
        }
    }
    #[test]
    fn strips_are_contiguous_and_near_dock_tapers_earlier(){
        let from=RectI{left:100,top:50,right:900,bottom:600};
        let to=RectI{left:480,top:820,right:520,bottom:860};
        let rows:Vec<_>=(0..STRIPS).map(|i|strip_destination(from,to,Side::Bottom,WindowEffect::Genie,i,STRIPS,0.5)).collect();
        assert!(rows.windows(2).all(|pair|pair[0].bottom==pair[1].top));
        assert!(rows[0].width()>rows[STRIPS-1].width());
    }
    #[test]
    fn genie_bands_have_no_gaps_in_either_axis(){
        let from=RectI{left:-823,top:23,right:801,bottom:941};
        let to=RectI{left:100,top:960,right:141,bottom:1001};
        for side in [Side::Bottom,Side::Top,Side::Left,Side::Right]{
            for t in [0.0,0.125,0.5,0.75,0.9,1.0]{
                for i in 0..STRIPS-1{
                    let a=strip_destination(from,to,side,WindowEffect::Genie,i,STRIPS,t);
                    let b=strip_destination(from,to,side,WindowEffect::Genie,i+1,STRIPS,t);
                    let sa=strip_source(1624,918,side,i,STRIPS);
                    let sb=strip_source(1624,918,side,i+1,STRIPS);
                    if side.is_vertical(){assert_eq!(a.right,b.left);assert_eq!(sa.right,sb.left);}
                    else {assert_eq!(a.bottom,b.top);assert_eq!(sa.bottom,sb.top);}
                }
            }
        }
    }
    #[test]
    fn scale_uses_the_whole_rectangle_and_no_stagger(){
        let a=RectI{left:0,top:0,right:100,bottom:100};
        let b=RectI{left:40,top:200,right:60,bottom:220};
        let r=strip_destination(a,b,Side::Bottom,WindowEffect::Scale,0,1,0.5);
        assert_eq!(r,RectI{left:20,top:100,right:80,bottom:160});
    }
}
