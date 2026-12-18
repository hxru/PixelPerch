//! A single temporary window image, redrawn on one composition surface.
//! Every band is part of the same BeginDraw/EndDraw transaction, so the
//! compositor cannot expose the DWM strip updates one by one.

use windows::Foundation::Numerics::Vector2;
use windows::UI::Composition::{CompositionDrawingSurface, CompositionStretch, ContainerVisual, SpriteVisual};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct2D::{D2D1_ANTIALIAS_MODE_ALIASED,D2D1_INTERPOLATION_MODE_LINEAR,ID2D1Bitmap1};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::DirectWrite::IDWriteFactory;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetWindowDC, ReleaseDC, SRCCOPY,
    SelectObject, StretchBlt,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow,GetWindowRect};

use crate::config::{Theme,WindowEffect};
use crate::layout::RectI;
use crate::render::{device::RenderDevice,image::upload_pbgra};
use crate::ui::painter::{TextCache,draw_on};
use super::{local,now,strip_destination,strip_source,Side};

/// Limit GPU/temporary capture memory even for 4K monitors.
const MAX_EDGE:i32=1920;
pub(super) const BANDS:usize=96;
pub(super) const LIFETIME_MS:u64=120_000;

#[derive(Clone)]
pub(super) struct Snapshot {
    bitmap:ID2D1Bitmap1,
    w:i32,
    h:i32,
    made:u64,
}
impl Snapshot {
    pub(super) fn expired(&self)->bool{now().saturating_sub(self.made)>LIFETIME_MS}
}

/// Capture just the foreground window's own DC in RAM, not the desktop.
/// Do not try PrintWindow (which can block on a hung foreign window) or
/// capture other windows when the source is unavailable. Nothing is saved.
pub(super) fn capture(dev:&RenderDevice,hwnd:HWND,from:RectI)->Option<Snapshot>{
    if unsafe{GetForegroundWindow()}!=hwnd{return None;}
    let mut outer=RECT::default();
    unsafe{GetWindowRect(hwnd,&mut outer)}.ok()?;
    let x=from.left-outer.left;let y=from.top-outer.top;
    let sw=from.width();let sh=from.height();
    if sw<2||sh<2||x<0||y<0||from.right>outer.right||from.bottom>outer.bottom{return None;}
    let k=(MAX_EDGE as f32/sw.max(sh) as f32).min(1.0);
    let w=(sw as f32*k).round().max(1.0) as i32;
    let h=(sh as f32*k).round().max(1.0) as i32;
    let info=BITMAPINFO{bmiHeader:BITMAPINFOHEADER{
        biSize:size_of::<BITMAPINFOHEADER>() as u32,biWidth:w,biHeight:-h,biPlanes:1,
        biBitCount:32,biCompression:BI_RGB.0,..Default::default()
    },..Default::default()};
    let mut px=unsafe{
        let source=GetWindowDC(Some(hwnd));
        if source.0.is_null(){return None;}
        let dc=CreateCompatibleDC(Some(source));
        if dc.0.is_null(){ReleaseDC(Some(hwnd),source);return None;}
        let mut bits=std::ptr::null_mut();
        let copied=CreateDIBSection(Some(dc),&info,DIB_RGB_COLORS,&mut bits,None,0).and_then(|bmp|{
            let old=SelectObject(dc,bmp.into());
            let done=if sw==w && sh==h {BitBlt(dc,0,0,w,h,Some(source),x,y,SRCCOPY)}
                else if StretchBlt(dc,0,0,w,h,Some(source),x,y,sw,sh,SRCCOPY).as_bool() {Ok(())}
                else {Err(windows::core::Error::from_thread())};
            let _=GdiFlush();
            let result=done.map(|_|std::slice::from_raw_parts(bits.cast::<u8>(),w as usize*h as usize*4).to_vec());
            SelectObject(dc,old);
            let _=DeleteObject(bmp.into());
            result
        });
        let _=DeleteDC(dc);
        ReleaseDC(Some(hwnd),source);
        copied.ok()?
    };
    // Some protected/GPU windows provide a solid blank DC. Never animate it
    // or attempt a desktop capture to work around that.
    let first=[px[0],px[1],px[2]];
    // Inspect every pixel; tiny title text may be the only visible content.
    if px.chunks_exact(4).all(|p|p[..3]==first[..]){return None;}
    for p in px.chunks_exact_mut(4){p[3]=255;}
    let bitmap=upload_pbgra(dev,w as u32,h as u32,&px).ok()?;
    Some(Snapshot{bitmap,w,h,made:now()})
}

pub(super) struct Surface {
    surface:CompositionDrawingSurface,
    sprite:SpriteVisual,
    dwrite:IDWriteFactory,
    cache:TextCache,
    theme:Theme,
    picture:Snapshot,
}
impl Surface {
    pub(super) fn new(dev:&RenderDevice,root:&ContainerVisual,frame:RectI,picture:Snapshot)->Option<Self>{
        let surface=dev.create_surface(frame.width() as f32,frame.height() as f32).ok()?;
        let brush=dev.compositor.CreateSurfaceBrushWithSurface(&surface).ok()?;
        brush.SetStretch(CompositionStretch::None).ok()?;
        brush.SetHorizontalAlignmentRatio(0.0).ok()?;
        brush.SetVerticalAlignmentRatio(0.0).ok()?;
        let sprite=dev.compositor.CreateSpriteVisual().ok()?;
        sprite.SetSize(Vector2{x:frame.width() as f32,y:frame.height() as f32}).ok()?;
        sprite.SetBrush(&brush).ok()?;
        root.Children().ok()?.InsertAtTop(&sprite).ok()?;
        Some(Self{surface,sprite,dwrite:dev.dwrite.clone(),cache:TextCache::default(),theme:Theme::default(),picture})
    }
    pub(super) fn frame(&self,origin:RectI,from:RectI,to:RectI,side:Side,t:f32,opacity:u8)->bool{
        let src_span=if side.is_vertical(){self.picture.w}else{self.picture.h};
        let n=BANDS.min(src_span as usize).max(1);
        let to_f=|r:RECT|D2D_RECT_F{left:r.left as f32,top:r.top as f32,right:r.right as f32,bottom:r.bottom as f32};
        let result=draw_on(&self.surface,&self.dwrite,&self.cache,&self.theme,1.0,|p|{
            unsafe{p.ctx.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED);}
            // Source/destination share contiguous integer boundaries, with
            // no per-band alpha or antialias seams.
            for i in 0..n {
                let r=strip_destination(from,to,side,WindowEffect::Genie,i,n,t);
                if r.width()<=0||r.height()<=0{continue;}
                let dest=to_f(local(r,origin));
                let src=to_f(strip_source(self.picture.w,self.picture.h,side,i,n));
                unsafe{let _=p.ctx.DrawBitmap(&self.picture.bitmap,Some(&dest),1.0,D2D1_INTERPOLATION_MODE_LINEAR,Some(&src),None);}
            }
        });
        result.is_ok() && self.sprite.SetOpacity(opacity as f32/255.0).is_ok()
    }
}
