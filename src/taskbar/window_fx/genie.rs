//! Genie: upload one window image, then compose clipped views of it.
//! All views follow one animated compositor property. No application timer
//! redraws the image or pushes band positions during playback.

mod wgc;
pub(super) fn reset_borderless_access(){wgc::reset_borderless_access();}
use std::sync::{Arc,atomic::{AtomicBool,Ordering}};
use windows::Foundation::{TimeSpan,TypedEventHandler};
use windows::Foundation::Numerics::{Vector2,Vector3};
use windows::core::{HSTRING,Result};
use windows::UI::Composition::{
    CompositionBatchTypes, CompositionDrawingSurface, CompositionPropertySet,
    CompositionScopedBatch, CompositionStretch, Compositor, ContainerVisual,
};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct2D::{D2D1_INTERPOLATION_MODE_LINEAR,ID2D1Bitmap1};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetWindowDC, ReleaseDC, SRCCOPY,
    SelectObject, StretchBlt,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow,GetWindowDisplayAffinity,GetWindowRect,IsIconic,IsWindowVisible};

use crate::config::Theme;
use crate::layout::RectI;
use crate::render::{device::RenderDevice,image::{upload_pbgra,upload_pbgra_on}};
use crate::ui::painter::{TextCache,draw_on};
use super::{now,Side};

/// Limit GPU/temporary capture memory even for 4K monitors.
const MAX_EDGE:i32=1920;
// Only proactively cached native images use the smaller resolution ceiling.
// Dock-initiated captures retain their existing full-quality policy.
const CACHED_MAX_EDGE:i32=1600;
fn snapshot_size(w:i32,h:i32,cached:bool)->(i32,i32){
    let edge=if cached{CACHED_MAX_EDGE}else{MAX_EDGE};
    let k=(edge as f32/w.max(h).max(1) as f32).min(1.0);
    ((w as f32*k).round().max(1.0) as i32,(h as f32*k).round().max(1.0) as i32)
}
pub(super) const BANDS:usize=160;
pub(super) const LIFETIME_MS:u64=120_000;

/// Native snapshots already own a compositor-ready surface. The existing
/// explicit dock path keeps its D2D bitmap representation unchanged.
#[derive(Clone)]
enum SnapshotImage{
    DockBitmap(ID2D1Bitmap1),
    NativeSurface(CompositionDrawingSurface),
}
#[derive(Clone)]
pub(super) struct Snapshot {
    image:SnapshotImage,
    w:i32,
    h:i32,
    made:u64,
    regions:Vec<RectI>,
}
impl Snapshot {
    pub(super) fn expired(&self)->bool{now().saturating_sub(self.made)>LIFETIME_MS}
    pub(super) fn captured_at(&self)->u64{self.made}
    pub(super) fn matches_regions(&self,regions:&[RectI])->bool{self.regions.as_slice()==regions}
    pub(super) fn pixel_bytes(&self)->usize{self.w as usize*self.h as usize*4}
    fn drawable(&self,dev:&RenderDevice)->Option<CompositionDrawingSurface>{
        match &self.image{
            SnapshotImage::NativeSurface(surface)=>Some(surface.clone()),
            SnapshotImage::DockBitmap(bitmap)=>{
                let surface=dev.create_surface(self.w as f32,self.h as f32).ok()?;
                let cache=TextCache::default();
                let theme=Theme::default();
                let rect=D2D_RECT_F{left:0.0,top:0.0,right:self.w as f32,bottom:self.h as f32};
                draw_on(&surface,&dev.dwrite,&cache,&theme,1.0,|p|unsafe{
                    let _=p.ctx.DrawBitmap(bitmap,Some(&rect),1.0,D2D1_INTERPOLATION_MODE_LINEAR,None,None);
                }).ok()?;
                Some(surface)
            }
        }
    }
}

/// Prepare the native cache image once, on the existing PixelPerch drawing
/// context. The upload bitmap is temporary, not retained alongside the
/// composition surface. Every Genie band can subsequently share that surface.
fn make_snapshot(dev:&RenderDevice,w:i32,h:i32,regions:&[RectI],px:&[u8],cached:bool)->Option<Snapshot>{
    let image=if cached{
        let surface=dev.create_surface(w as f32,h as f32).ok()?;
        let cache=TextCache::default();
        let theme=Theme::default();
        let rect=D2D_RECT_F{left:0.0,top:0.0,right:w as f32,bottom:h as f32};
        let mut uploaded=false;
        draw_on(&surface,&dev.dwrite,&cache,&theme,1.0,|p|{
            if let Ok(bitmap)=upload_pbgra_on(&p.ctx,w as u32,h as u32,px){
                unsafe{let _=p.ctx.DrawBitmap(&bitmap,Some(&rect),1.0,D2D1_INTERPOLATION_MODE_LINEAR,None,None);}
                uploaded=true;
            }
        }).ok()?;
        if !uploaded{return None;}
        crate::log::debug(&format!("genie native: composition snapshot {}x{} ({} KiB pixels)",w,h,w as usize*h as usize*4/1024));
        SnapshotImage::NativeSurface(surface)
    }else{
        SnapshotImage::DockBitmap(upload_pbgra(dev,w as u32,h as u32,px).ok()?)
    };
    Some(Snapshot{image,w,h,made:now(),regions:regions.to_vec()})
}

/// Map one physical source edge to its pixel in the downscaled snapshot.
/// Round shared boundaries identically, so adjacent monitors cannot cause
/// an extra one-pixel transparent seam.
fn scaled_edge(edge:i32,origin:i32,span:i32,pixels:i32)->usize{
    let offset=(edge as i64-origin as i64).clamp(0,span as i64);
    ((offset*pixels as i64+span as i64/2)/span as i64) as usize
}

/// Convert the opaque window-only capture to premultiplied BGRA, keeping
/// only pixels belonging to a connected monitor. Off-desktop pixels must
/// have zero RGB as well as zero alpha; otherwise blending during the
/// deformation can expose a fringe. Reject a blank visible image, just as
/// for the original rectangular capture.
fn mask_visible_pixels(px:&mut [u8],w:i32,h:i32,from:RectI,regions:&[RectI])->bool{
    let sw=from.width();let sh=from.height();
    if w<1 || h<1 || sw<1 || sh<1 || regions.is_empty() || px.len()!=w as usize*h as usize*4{return false;}
    if regions.len()==1 && regions[0]==from {
        // Keep the usual rectangular window's fast path unchanged.
        let first=[px[0],px[1],px[2]];
        if px.chunks_exact(4).all(|p|p[..3]==first[..]){return false;}
        for p in px.chunks_exact_mut(4){p[3]=255;}
        return true;
    }
    // GDI does not provide usable alpha. Build an exact visible mask once
    // in the existing pixel buffer, not as additional compositor visuals.
    for p in px.chunks_exact_mut(4){p[3]=0;}
    for r in regions {
        let x0=scaled_edge(r.left,from.left,sw,w);
        let x1=scaled_edge(r.right,from.left,sw,w);
        let y0=scaled_edge(r.top,from.top,sh,h);
        let y1=scaled_edge(r.bottom,from.top,sh,h);
        if x1<=x0 || y1<=y0{continue;}
        for y in y0..y1 {
            let row=y*w as usize*4;
            for p in px[row+x0*4..row+x1*4].chunks_exact_mut(4){p[3]=255;}
        }
    }
    let mut first:Option<[u8;3]>=None;
    let mut distinct=false;
    for p in px.chunks_exact_mut(4) {
        if p[3]==0{p.fill(0);continue;}
        let rgb=[p[0],p[1],p[2]];
        if let Some(previous)=first {distinct|=previous!=rgb;}
        else {first=Some(rgb);}
    }
    distinct
}

/// WGC includes the compositor's alpha (e.g. rounded window corners).
/// Preserve it inside the display mask, rather than forcing transparent
/// pixels black. GDI's undefined alpha follows the existing opaque path.
fn mask_wgc_pixels(px:&mut [u8],w:i32,h:i32,from:RectI,regions:&[RectI])->bool{
    let sw=from.width();let sh=from.height();
    if w<1 || h<1 || sw<1 || sh<1 || regions.is_empty() || px.len()!=w as usize*h as usize*4{return false;}
    let rectangular=regions.len()==1 && regions[0]==from;
    let mask:Vec<_>=if rectangular{Vec::new()}else{regions.iter().map(|r|(
        scaled_edge(r.left,from.left,sw,w),scaled_edge(r.right,from.left,sw,w),
        scaled_edge(r.top,from.top,sh,h),scaled_edge(r.bottom,from.top,sh,h)
    )).collect()};
    // Preserve the compositor alpha in place. In particular, don't allocate
    // a second full-resolution alpha buffer just to rebuild the display mask.
    let mut source_first:Option<[u8;3]>=None;
    let mut source_distinct=false;
    let mut first:Option<[u8;3]>=None;
    let mut distinct=false;
    for (y,row) in px.chunks_exact_mut(w as usize*4).enumerate(){
        for (x,p) in row.chunks_exact_mut(4).enumerate(){
            if !rectangular && !mask.iter().any(|&(x0,x1,y0,y1)|x>=x0 && x<x1 && y>=y0 && y<y1){
                p.fill(0);continue;
            }
            let rgb=[p[0],p[1],p[2]];
            if let Some(previous)=source_first{source_distinct|=previous!=rgb;}
            else{source_first=Some(rgb);}
            let a=p[3];
            if a==0{p.fill(0);continue;}
            for c in &mut p[..3]{*c=(*c).min(a);}
            let rgb=[p[0],p[1],p[2]];
            if let Some(previous)=first{distinct|=previous!=rgb;}
            else{first=Some(rgb);}
        }
    }
    source_distinct && distinct
}

/// A window entirely visible in the physical display union can usually
/// use the fast window-DC route. Edge/gap crops that needed WGC in 9E keep
/// their WGC-first path to avoid reintroducing those missing animations.
fn prefer_gdi(full:RectI,from:RectI,regions:&[RectI])->bool{
    full==from && regions.len()==1 && regions[0]==from
}

/// Detect the conspicuous empty black title strip seen in legacy GDI
/// captures. This is conservative: only almost-pure-black rows across
/// practically the full width count. Ordinary dark gray title bars do not.
fn suspect_gdi_header(px:&[u8],w:i32,h:i32)->bool{
    if w<64 || h<64 || px.len()!=w as usize*h as usize*4{return false;}
    let w=w as usize;let h=h as usize;
    let inset=(w/50).max(2);
    let width=w-2*inset;
    let limit=(h/6).clamp(6,60);
    let mut rows=0;
    for y in 0..limit {
        let row=&px[(y*w+inset)*4..(y*w+w-inset)*4];
        let black=row.chunks_exact(4).filter(|p|p[0]<=3 && p[1]<=3 && p[2]<=3).count();
        if black*100<width*98{break;}
        rows+=1;
    }
    // A single-pixel black border or tiny rounded top corner is fine.
    rows>=6
}

/// Capture the exact window selected by the dock. Ordinary, usable GDI
/// images avoid starting a capture session or showing its indicator.
/// WGC remains the primary route for clipped windows, monitor gaps, and
/// invalid/visibly incomplete GDI snapshots. No desktop or disk capture.
pub(super) fn capture(dev:&RenderDevice,hwnd:HWND,full:RectI,from:RectI,regions:&[RectI],borderless:bool)->Option<Snapshot>{
    capture_impl(dev,hwnd,full,from,regions,borderless,false)
}

/// Background snapshots are explicitly opt-in. Never start a bordered WGC
/// session for the periodic cache, even if Windows denies permission.
pub(super) fn capture_cached(dev:&RenderDevice,hwnd:HWND,full:RectI,from:RectI,regions:&[RectI])->Option<Snapshot>{
    capture_impl(dev,hwnd,full,from,regions,true,true)
}

fn capture_impl(dev:&RenderDevice,hwnd:HWND,full:RectI,from:RectI,regions:&[RectI],borderless:bool,require_borderless:bool)->Option<Snapshot>{
    if unsafe{IsIconic(hwnd).as_bool() || !IsWindowVisible(hwnd).as_bool()}{return None;}
    let mut affinity=0u32;
    if unsafe{GetWindowDisplayAffinity(hwnd,&mut affinity)}.is_ok() && affinity!=0{
        crate::log::debug("genie: window requested capture protection");
        return None;
    }
    let outer={
        let mut r=RECT::default();
        unsafe{GetWindowRect(hwnd,&mut r)}.ok().map(|_|RectI{
            left:r.left,top:r.top,right:r.right,bottom:r.bottom,
        })
    };
    let sw=from.width();let sh=from.height();
    if sw<2 || sh<2 || regions.is_empty(){return None;}
    let (w,h)=snapshot_size(sw,sh,require_borderless);

    // Keep a usable legacy candidate in RAM only for this click. If its
    // title bar looks incomplete, try WGC first, but still allow the
    // old image when WGC is unavailable (not when WGC returned blank).
    let mut legacy=None;
    let gdi_first=prefer_gdi(full,from,regions);
    if gdi_first{
        if let Some(mut px)=outer.and_then(|r|capture_gdi(hwnd,r,from,regions,w,h)){
            if mask_visible_pixels(&mut px,w,h,from,regions){
                if !suspect_gdi_header(&px,w,h){
                    crate::log::debug("genie: usable window DC; no WGC session needed");
                    return make_snapshot(dev,w,h,regions,&px,require_borderless);
                }
                // Cache capture never falls back to this incomplete image.
                if !require_borderless{legacy=Some(px);}
                crate::log::debug("genie: suspected incomplete DC header; trying WGC");
            }
        }
    }
    let px=if let Some(mut px)=wgc::capture(dev,hwnd,full,outer,from,w,h,borderless,require_borderless){
        // A blank composed frame can mean protected content. Don't fall
        // back to a different capture route to reveal these pixels.
        if !mask_wgc_pixels(&mut px,w,h,from,regions){
            crate::log::debug("genie: composed window frame blank; using Windows");
            return None;
        }
        crate::log::debug("genie: window snapshot via Windows Graphics Capture");
        drop(legacy.take());
        px
    }else if require_borderless{
        // Do not cache an incomplete image or use another capture path after
        // Windows refused a borderless capture session.
        return None;
    }else if let Some(px)=legacy{
        crate::log::debug("genie: WGC unavailable; retaining usable DC image");
        px
    }else{
        // The clipped/gap path still has the 9E per-region DC fallback.
        // For a simple window the first DC attempt already failed.
        if gdi_first{return None;}
        crate::log::debug("genie: composed frame unavailable; trying window DC");
        let mut px=capture_gdi(hwnd,outer?,from,regions,w,h)?;
        if !mask_visible_pixels(&mut px,w,h,from,regions){return None;}
        crate::log::debug("genie: window snapshot via GDI fallback");
        px
    };
    make_snapshot(dev,w,h,regions,&px,require_borderless)
}

/// Read each visible intersection from the window's own DC. This avoids
/// requesting a single source rectangle that crosses an unoccupied gap in
/// the virtual desktop. All destination offsets share the same rounding
/// as the transparency mask, including negative monitor coordinates.
fn capture_gdi(hwnd:HWND,outer:RectI,from:RectI,regions:&[RectI],w:i32,h:i32)->Option<Vec<u8>>{
    if unsafe{GetForegroundWindow()}!=hwnd{return None;}
    let sw=from.width();let sh=from.height();
    if from.left<outer.left || from.top<outer.top || from.right>outer.right || from.bottom>outer.bottom{return None;}
    let info=BITMAPINFO{bmiHeader:BITMAPINFOHEADER{
        biSize:size_of::<BITMAPINFOHEADER>() as u32,biWidth:w,biHeight:-h,biPlanes:1,
        biBitCount:32,biCompression:BI_RGB.0,..Default::default()
    },..Default::default()};
    unsafe{
        let source=GetWindowDC(Some(hwnd));
        if source.0.is_null(){return None;}
        let dc=CreateCompatibleDC(Some(source));
        if dc.0.is_null(){ReleaseDC(Some(hwnd),source);return None;}
        let mut bits=std::ptr::null_mut();
        let copied=CreateDIBSection(Some(dc),&info,DIB_RGB_COLORS,&mut bits,None,0).ok().and_then(|bmp|{
            let old=SelectObject(dc,bmp.into());
            let result=if bits.is_null(){None}else{
                let len=w as usize*h as usize*4;
                std::ptr::write_bytes(bits.cast::<u8>(),0,len);
                let mut all=true;
                for r in regions{
                    let x0=scaled_edge(r.left,from.left,sw,w) as i32;
                    let x1=scaled_edge(r.right,from.left,sw,w) as i32;
                    let y0=scaled_edge(r.top,from.top,sh,h) as i32;
                    let y1=scaled_edge(r.bottom,from.top,sh,h) as i32;
                    let dw=x1-x0;let dh=y1-y0;
                    if dw<1 || dh<1{continue;}
                    let x=r.left-outer.left;let y=r.top-outer.top;
                    let cw=r.width();let ch=r.height();
                    let done=if cw==dw && ch==dh {BitBlt(dc,x0,y0,dw,dh,Some(source),x,y,SRCCOPY).is_ok()}
                        else {StretchBlt(dc,x0,y0,dw,dh,Some(source),x,y,cw,ch,SRCCOPY).as_bool()};
                    if !done{all=false;break;}
                }
                let _=GdiFlush();
                all.then(||std::slice::from_raw_parts(bits.cast::<u8>(),len).to_vec())
            };
            SelectObject(dc,old);
            let _=DeleteObject(bmp.into());
            result
        });
        let _=DeleteDC(dc);
        ReleaseDC(Some(hwnd),source);
        copied
    }
}

/// Geometry for a clipped view of the full window image. Adjacent clips
/// overlap slightly in source pixels to avoid a transparent sampling seam.
/// Every view scales along the slicing axis by the same amount, while the
/// perpendicular taper arrives earlier at the end nearest the dock.
#[derive(Clone, Copy, Debug)]
struct Band {
    lo:f32,
    hi:f32,
    bias:f32,
}
fn band_count(span:f32)->usize{
    // Finer sampling rounds the silhouette without adding any UI-thread redraws.
    ((span/6.5).ceil() as usize).clamp(24,BANDS).min(span.ceil() as usize).max(1)
}
fn band(span:f32, i:usize, n:usize, side:Side)->Band{
    let t=i as f32/n as f32;
    let next=(i+1) as f32/n as f32;
    let near=if matches!(side,Side::Bottom|Side::Right){(t+next)*0.5}else{1.0-(t+next)*0.5};
    // Use a smooth spatial S-curve rather than a linear ramp. Its derivative
    // tapers at the shoulders and at the dock end instead of making a cone.
    // A little linear component preserves a continuous pull along the edge.
    let smooth=near*near*(3.0-2.0*near);
    let curved=0.10*near+0.90*smooth;
    Band{lo:(span*t-0.8).max(0.0),hi:(span*next+0.8).min(span),bias:curved-0.5}
}

/// Static clipped view of the source, and two motion expressions. A single
/// eased scalar on the compositor drives the entire deformation so a late
/// dock/UI-thread tick cannot present a mixture of different frame times.
fn bind_band(c:&Compositor,node:&ContainerVisual,clock:&CompositionPropertySet,
    band:Band,from:RectI,to:RectI,origin:RectI,side:Side,restoring:bool)->Result<()>{
    let vertical=side.is_vertical();
    let (w,h)=(from.width() as f32,from.height() as f32);
    let (tw,th)=(to.width() as f32,to.height() as f32);
    let (sx,sy)=(tw/w,th/h);
    let (mut x0,mut y0)=((from.left-origin.left) as f32,(from.top-origin.top) as f32);
    let (mut x1,mut y1)=((to.left-origin.left) as f32,(to.top-origin.top) as f32);
    if vertical {x0+=band.lo;x1+=band.lo*sx;}else{y0+=band.lo;y1+=band.lo*sy;}
    // Establish the initial geometry even before the expression has been
    // evaluated by the compositor.
    node.SetOffset(Vector3{x:if restoring{x1}else{x0},y:if restoring{y1}else{y0},z:0.0})?;
    node.SetScale(Vector3{x:if restoring{sx}else{1.0},y:if restoring{sy}else{1.0},z:1.0})?;
    // The longitudinal interpolation is shared exactly; the perpendicular
    // interpolation has a smooth bell-shaped lead shaped by the spatial
    // S-curve. All values remain in [0,1].
    let cross="Clamp(g.phase + 3.0*g.phase*(1.0-g.phase)*b,0.0,1.0)";
    let (px,py)=if vertical{("g.phase",cross)}else{(cross,"g.phase")};
    let pos=c.CreateExpressionAnimationWithExpression(&HSTRING::from(format!(
        "Vector3(x0 + dx*{px}, y0 + dy*{py}, 0.0)"
    )))?;
    pos.SetReferenceParameter(&HSTRING::from("g"),clock)?;
    for (k,v) in [("x0",x0),("y0",y0),("dx",x1-x0),("dy",y1-y0),("b",band.bias)]{
        pos.SetScalarParameter(&HSTRING::from(k),v)?;
    }
    node.StartAnimation(&HSTRING::from("Offset"),&pos)?;
    let scale=c.CreateExpressionAnimationWithExpression(&HSTRING::from(format!(
        "Vector3(1.0 + rx*{px}, 1.0 + ry*{py}, 1.0)"
    )))?;
    scale.SetReferenceParameter(&HSTRING::from("g"),clock)?;
    for (k,v) in [("rx",sx-1.0),("ry",sy-1.0),("b",band.bias)]{
        scale.SetScalarParameter(&HSTRING::from(k),v)?;
    }
    node.StartAnimation(&HSTRING::from("Scale"),&scale)?;
    Ok(())
}

pub(super) struct Surface {
    _texture:CompositionDrawingSurface,
    group:ContainerVisual,
    compositor:Compositor,
    clock:CompositionPropertySet,
    completed:Arc<AtomicBool>,
    batch:Option<CompositionScopedBatch>,
}
impl Surface {
    pub(super) fn new(dev:&RenderDevice,root:&ContainerVisual,origin:RectI,
        picture:Snapshot,from:RectI,to:RectI,side:Side,restoring:bool)->Option<Self>{
        let c=&dev.compositor;
        // Native cache hits reuse an immutable compositor-ready surface.
        // Dock captures still create their original full-quality texture.
        let texture=picture.drawable(dev)?;
        // Each sprite shows the same full image; a clipped parent selects
        // its own band without making separate textures or DWM thumbnails.
        let brush=c.CreateSurfaceBrushWithSurface(&texture).ok()?;
        brush.SetStretch(CompositionStretch::Fill).ok()?;
        let group=c.CreateContainerVisual().ok()?;
        let clock=c.CreatePropertySet().ok()?;
        clock.InsertScalar(&HSTRING::from("phase"),if restoring{1.0}else{0.0}).ok()?;
        group.SetSize(Vector2{x:origin.width() as f32,y:origin.height() as f32}).ok()?;
        root.Children().ok()?.InsertAtTop(&group).ok()?;
        let size=Vector2{x:from.width() as f32,y:from.height() as f32};
        let vertical=side.is_vertical();
        let span=if vertical{size.x}else{size.y};
        let n=band_count(span);
        for i in 0..n {
            let band=band(span,i,n,side);
            let node=c.CreateContainerVisual().ok()?;
            let band_size=if vertical{Vector2{x:band.hi-band.lo,y:size.y}}
                else{Vector2{x:size.x,y:band.hi-band.lo}};
            node.SetSize(band_size).ok()?;
            node.SetClip(&c.CreateInsetClip().ok()?).ok()?;
            let image=c.CreateSpriteVisual().ok()?;
            image.SetSize(size).ok()?;
            image.SetBrush(&brush).ok()?;
            image.SetOffset(if vertical{Vector3{x:-band.lo,y:0.0,z:0.0}}
                else{Vector3{x:0.0,y:-band.lo,z:0.0}}).ok()?;
            node.Children().ok()?.InsertAtTop(&image).ok()?;
            bind_band(c,&node,&clock,band,from,to,origin,side,restoring).ok()?;
            group.Children().ok()?.InsertAtTop(&node).ok()?;
        }
        // Start invisible. For minimize, reveal the stationary snapshot
        // over the original window before initiating the deformation.
        group.SetOpacity(0.0).ok()?;
        if restoring{
            let opacity=c.CreateExpressionAnimationWithExpression(&HSTRING::from("Clamp((1.0-g.phase)*6.0,0.0,1.0)")).ok()?;
            opacity.SetReferenceParameter(&HSTRING::from("g"),&clock).ok()?;
            group.StartAnimation(&HSTRING::from("Opacity"),&opacity).ok()?;
        }
        Some(Self{_texture:texture,group,compositor:c.clone(),clock,completed:Arc::new(AtomicBool::new(false)),batch:None})
    }
    /// Blend in the stationary image while the actual window is still
    /// visible. A scoped batch signals when the compositor has finished
    /// this preparation; the UI thread never waits for it synchronously.
    pub(super) fn prepare_minimize(&mut self,duration:u64)->bool{
        let result=(||->Result<()>{
            let c=&self.compositor;
            let a=c.CreateScalarKeyFrameAnimation()?;
            a.InsertKeyFrame(0.0,0.0)?;
            a.InsertKeyFrame(1.0,1.0)?;
            a.SetDuration(TimeSpan{duration:duration as i64*10_000})?;
            let batch=c.CreateScopedBatch(CompositionBatchTypes::Animation)?;
            let completed=self.completed.clone();
            let registered=batch.Completed(&TypedEventHandler::new(move |_,_|{
                completed.store(true,Ordering::Release);
                Ok(())
            }));
            let started=if registered.is_ok(){self.group.StartAnimation(&HSTRING::from("Opacity"),&a)}else{Err(windows::core::Error::empty())};
            let ended=batch.End();
            registered?;
            started?;
            ended?;
            self.batch=Some(batch);
            Ok(())
        })();
        result.is_ok()
    }

    pub(super) fn start(&mut self,duration:u64,restoring:bool)->bool{
        self.start_impl(duration,restoring).is_ok()
    }
    fn start_impl(&mut self,duration:u64,restoring:bool)->Result<()>{
        self.completed.store(false,Ordering::Release);
        self.batch.take();
        let c=&self.compositor;
        if !restoring{
            // The stationary blend finished at opacity 1. Rebind the
            // existing endpoint fade only after the real window is hidden.
            self.group.SetOpacity(1.0)?;
            let opacity=c.CreateExpressionAnimationWithExpression(&HSTRING::from("Clamp((1.0-g.phase)*6.0,0.0,1.0)"))?;
            opacity.SetReferenceParameter(&HSTRING::from("g"),&self.clock)?;
            self.group.StartAnimation(&HSTRING::from("Opacity"),&opacity)?;
        }
        let a=c.CreateScalarKeyFrameAnimation()?;
        let start=if restoring{1.0}else{0.0};
        a.InsertKeyFrame(0.0,start)?;
        let easing=c.CreateCubicBezierEasingFunction(Vector2{x:0.38,y:0.0},Vector2{x:0.62,y:1.0})?;
        a.InsertKeyFrameWithEasingFunction(1.0,1.0-start,&easing)?;
        a.SetDuration(TimeSpan{duration:duration as i64*10_000})?;
        let batch=c.CreateScopedBatch(CompositionBatchTypes::Animation)?;
        let completed=self.completed.clone();
        let registered=batch.Completed(&TypedEventHandler::new(move |_,_|{
            completed.store(true,Ordering::Release);
            Ok(())
        }));
        let started=if registered.is_ok(){self.clock.StartAnimation(&HSTRING::from("phase"),&a)}else{Err(windows::core::Error::empty())};
        let ended=batch.End();
        registered?;
        started?;
        ended?;
        self.batch=Some(batch);
        Ok(())
    }
    pub(super) fn completed(&self)->bool{self.completed.load(Ordering::Acquire)}

    /// Hold the precise fully open window image while the actual app
    /// restores underneath it. Stop both compositor expressions that
    /// control the master phase/opacity before the handoff fade.
    pub(super) fn hold_open(&self)->bool{
        let held=(||->Result<()>{
            self.clock.StopAnimation(&HSTRING::from("phase"))?;
            self.clock.InsertScalar(&HSTRING::from("phase"),0.0)?;
            self.group.StopAnimation(&HSTRING::from("Opacity"))?;
            self.group.SetOpacity(1.0)?;
            Ok(())
        })();
        held.is_ok()
    }

    /// A short compositor-only blend to the actual restored window,
    /// avoiding a hard cut between the temporary image and the app.
    pub(super) fn fade_handoff(&self,duration:u64)->bool{
        let result=(||->Result<()>{
            let a=self.compositor.CreateScalarKeyFrameAnimation()?;
            a.InsertKeyFrame(0.0,1.0)?;
            let easing=self.compositor.CreateCubicBezierEasingFunction(Vector2{x:0.25,y:0.0},Vector2{x:0.75,y:1.0})?;
            a.InsertKeyFrameWithEasingFunction(1.0,0.0,&easing)?;
            a.SetDuration(TimeSpan{duration:duration as i64*10_000})?;
            self.group.StartAnimation(&HSTRING::from("Opacity"),&a)?;
            Ok(())
        })();
        result.is_ok()
    }
}
impl Drop for Surface {
    fn drop(&mut self){
        // Cancel safely on rapid clicks, configuration changes, or shutdown.
        let _=self.clock.StopAnimation(&HSTRING::from("phase"));
        let _=self.group.Children().and_then(|children|children.RemoveAll());
        let _=self.group.StopAnimation(&HSTRING::from("Opacity"));
        self.batch.take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_snapshot_dimensions_are_bounded_without_upscaling(){
        assert_eq!(snapshot_size(1920,1080,true),(1600,900));
        assert_eq!(snapshot_size(1080,1920,true),(900,1600));
        assert_eq!(snapshot_size(1920,1080,false),(1920,1080));
        assert_eq!(snapshot_size(900,500,true),(900,500));
    }
    #[test]
    fn uniform_source_rgb_is_rejected_even_if_alpha_varies(){
        let from=RectI{left:0,top:0,right:2,bottom:1};
        let mut px=vec![100,100,100,20,100,100,100,255];
        assert!(!mask_wgc_pixels(&mut px,2,1,from,&[from]));
    }
    #[test]
    fn uneven_monitors_make_only_the_gap_transparent(){
        let from=RectI{left:-4,top:2,right:4,bottom:8};
        let regions=[
            RectI{right:0,bottom:5,..from},RectI{left:0,..from},
        ];
        // Downscaled from 8x6 source to 4x3 texture.
        let mut px=vec![12u8;4*3*4];
        px[0]=55;
        assert!(mask_visible_pixels(&mut px,4,3,from,&regions));
        for y in 0..3 {
            for x in 0..4 {
                let p=&px[(y*4+x)*4..(y*4+x+1)*4];
                if y==2 && x<2{assert_eq!(p,&[0,0,0,0]);}
                else{assert_eq!(p[3],255);}
            }
        }
        assert_eq!(scaled_edge(0,-4,8,4),2);
    }
    #[test]
    fn hidden_pixels_cannot_make_a_blank_visible_capture_usable(){
        let from=RectI{left:0,top:0,right:4,bottom:4};
        let regions=[RectI{right:2,..from}];
        let mut px=vec![17u8;4*4*4];
        // Only an off-display pixel differs.
        px[(3*4+3)*4]=91;
        assert!(!mask_visible_pixels(&mut px,4,4,from,&regions));
        assert_eq!(&px[(3*4+3)*4..(3*4+4)*4],&[0,0,0,0]);
    }
    #[test]
    fn rectangular_capture_still_uses_opaque_pixels(){
        let from=RectI{left:0,top:0,right:2,bottom:2};
        let mut px=vec![2u8;2*2*4];
        px[0]=3;
        assert!(mask_visible_pixels(&mut px,2,2,from,&[from]));
        assert!(px.chunks_exact(4).all(|p|p[3]==255));
    }
    #[test]
    fn compositor_alpha_is_preserved_inside_the_display_mask(){
        let from=RectI{left:0,top:0,right:2,bottom:2};
        let mut px=vec![
            0,0,0,0, 32,45,55,128,
            80,90,100,255, 50,60,70,255,
        ];
        assert!(mask_wgc_pixels(&mut px,2,2,from,&[from]));
        assert_eq!(&px[..4],&[0,0,0,0]);
        assert_eq!(&px[4..8],&[32,45,55,128]);
        assert_eq!(px[11],255);
    }
    #[test]
    fn compositor_mask_does_not_disclose_hidden_pixels(){
        let from=RectI{left:-2,top:0,right:2,bottom:2};
        let regions=[RectI{right:0,bottom:1,..from},RectI{left:0,..from}];
        let mut px=vec![100u8;4*2*4];
        px[0]=70;
        assert!(mask_wgc_pixels(&mut px,4,2,from,&regions));
        assert_eq!(&px[16..24],&[0,0,0,0,0,0,0,0]);
        assert_eq!(px[3],100);
    }
    #[test]
    fn hybrid_keeps_wgc_priority_for_cropped_or_masked_windows(){
        let full=RectI{left:0,top:0,right:800,bottom:600};
        assert!(prefer_gdi(full,full,&[full]));
        let crop=RectI{left:200,..full};
        assert!(!prefer_gdi(full,crop,&[crop]));
        assert!(!prefer_gdi(full,full,&[RectI{right:400,bottom:300,..full},RectI{left:400,..full}]));
    }
    #[test]
    fn hybrid_detects_blank_black_header_not_normal_dark_gray(){
        let w=120;let h=90;
        let mut px=vec![30u8;w*h*4];
        assert!(!suspect_gdi_header(&px,w as i32,h as i32));
        // Normal one-pixel border doesn't merit a capture session.
        px[..w*4].fill(0);
        assert!(!suspect_gdi_header(&px,w as i32,h as i32));
        // Missing non-client content creates a tall full-width black bar.
        px[..w*12*4].fill(0);
        assert!(suspect_gdi_header(&px,w as i32,h as i32));
        // A title with visible text or controls is not blank.
        for y in 0..12 {for x in 20..40{px[(y*w+x)*4]=200;}}
        assert!(!suspect_gdi_header(&px,w as i32,h as i32));
    }
    #[test]
    fn adjacent_view_clips_overlap_but_never_exceed_the_source(){
        for span in [2.0,50.0,720.0,1920.0,3840.0]{
            let n=band_count(span);
            for side in [Side::Left,Side::Right,Side::Top,Side::Bottom]{
                assert_eq!(band(span,0,n,side).lo,0.0);
                assert_eq!(band(span,n-1,n,side).hi,span);
                for i in 0..n-1{
                    let a=band(span,i,n,side);
                    let b=band(span,i+1,n,side);
                    assert!(a.hi>=b.lo && a.lo>=0.0 && b.hi<=span);
                    assert!(a.hi>a.lo && b.hi>b.lo);
                }
            }
        }
    }
    #[test]
    fn silhouette_bends_instead_of_forming_straight_sides(){
        let n=band_count(1080.0);
        assert!(n>=140 && n<=BANDS);
        let delta=|i:usize|band(1080.0,i+1,n,Side::Bottom).bias-band(1080.0,i,n,Side::Bottom).bias;
        assert!(delta(n/2)>delta(0)*3.0);
        assert!(delta(n/2)>delta(n-2)*3.0);
        for i in 0..n-1{
            assert!(delta(i)>0.0);
        }
    }
    #[test]
    fn taper_leads_at_the_dock_and_matches_both_endpoints(){
        let cross=|p:f32,b:f32|(p+3.0*p*(1.0-p)*b).clamp(0.0,1.0);
        for side in [Side::Left,Side::Right,Side::Top,Side::Bottom]{
            let a=band(1080.0,0,80,side);
            let b=band(1080.0,79,80,side);
            assert_eq!(cross(0.0,a.bias),0.0);
            assert_eq!(cross(1.0,b.bias),1.0);
            if matches!(side,Side::Right|Side::Bottom){assert!(cross(0.5,a.bias)<cross(0.5,b.bias));}
            else {assert!(cross(0.5,a.bias)>cross(0.5,b.bias));}
        }
    }
}
