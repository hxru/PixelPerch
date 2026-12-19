//! Single-window Windows Graphics Capture snapshot for Genie.
//! No desktop capture, persistent stream, picker, or file output. The
//! capture session and frame pool close before a real window is minimized.

use std::cell::RefCell;
use std::time::{Duration,Instant};
use windows::core::{Interface,factory};
use windows::Graphics::Capture::{Direct3D11CaptureFrame,Direct3D11CaptureFramePool,GraphicsCaptureItem,GraphicsCaptureSession,GraphicsCaptureAccess,GraphicsCaptureAccessKind};
use windows::Security::Authorization::AppCapabilityAccess::AppCapabilityAccessStatus;
use windows::Graphics::DirectX::{DirectXPixelFormat,Direct3D11::IDirect3DDevice};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX,D3D11_CPU_ACCESS_READ,D3D11_MAP_FLAG_DO_NOT_WAIT,D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE,D3D11_TEXTURE2D_DESC,D3D11_USAGE_STAGING,ID3D11Texture2D,ID3D11Multithread,
};
use windows::Win32::Graphics::Dxgi::{IDXGIDevice,DXGI_ERROR_WAS_STILL_DRAWING};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM,DXGI_SAMPLE_DESC};
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice,IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;

use crate::layout::RectI;
use crate::render::device::RenderDevice;
use super::scaled_edge;

// The wait is only for the first frame and nonblocking GPU readback.
// Never keep a session running while the window is minimized. Bound
// transient textures even if a mostly offscreen window is very large.
const WAIT_MS:u64=75;
const MAX_DIM:i32=8192;
const MAX_PIXELS:i64=16_777_216;

struct Pool(Direct3D11CaptureFramePool);
impl Drop for Pool {fn drop(&mut self){let _=self.0.Close();}}
struct Session(GraphicsCaptureSession);
impl Drop for Session {fn drop(&mut self){let _=self.0.Close();}}
struct Frame(Direct3D11CaptureFrame);
impl Drop for Frame {fn drop(&mut self){let _=self.0.Close();}}
// The free-threaded pool can share D3D's immediate context. Protect it
// temporarily while capture is active and restore its previous state on
// every return, after the session and pool have been closed.
struct ContextGuard {thread:ID3D11Multithread,previous:bool}
impl ContextGuard {
    fn new(dev:&RenderDevice)->Option<Self>{
        let ctx=unsafe{dev.d3d.GetImmediateContext()}.ok()?;
        let thread:ID3D11Multithread=ctx.cast().ok()?;
        let previous=unsafe{thread.SetMultithreadProtected(true)}.as_bool();
        Some(Self{thread,previous})
    }
}
impl Drop for ContextGuard {
    fn drop(&mut self){unsafe{let _=self.thread.SetMultithreadProtected(self.previous);}}
}

fn reasonable_size(w:i32,h:i32)->bool{
    w>0 && h>0 && w<=MAX_DIM && h<=MAX_DIM && w as i64*h as i64<=MAX_PIXELS
}

/// A capture item usually has the DWM visible frame's size, while some
/// window types include the outer invisible resize border. Match exact
/// dimensions first; accept at most two pixels of rounding on DWM bounds.
/// Do not infer an origin from the monitor or clamp the window's position.
fn capture_rect(full:RectI,outer:Option<RectI>,from:RectI,w:i32,h:i32)->Option<RectI>{
    let fits=|r:RectI|from.left>=r.left && from.top>=r.top && from.right<=r.right && from.bottom<=r.bottom;
    let exact=|r:RectI|r.width()==w && r.height()==h && fits(r);
    let r=if exact(full){full}
        else if let Some(r)=outer.filter(|r|exact(*r)){r}
        else if fits(full) && (full.width() as i64-w as i64).abs()<=2
            && (full.height() as i64-h as i64).abs()<=2{full}
        else{return None;};
    let sw=r.width();let sh=r.height();
    if sw<1 || sh<1 || w<1 || h<1{return None;}
    let crop=RectI{
        left:scaled_edge(from.left,r.left,sw,w) as i32,
        top:scaled_edge(from.top,r.top,sh,h) as i32,
        right:scaled_edge(from.right,r.left,sw,w) as i32,
        bottom:scaled_edge(from.bottom,r.top,sh,h) as i32,
    };
    (crop.width()>0 && crop.height()>0).then_some(crop)
}

// Request consent asynchronously, once per opt-in/capture thread. Keep the
// operation alive without waiting on a UI thread. Windows alone controls
// whether the outline may be suppressed; denial keeps the normal session.
enum BorderAccess {
    Unrequested,
    Pending(Box<dyn FnMut()->Option<bool>>),
    Granted,
    Denied,
}
thread_local! {
    static BORDER_ACCESS: RefCell<BorderAccess> = const { RefCell::new(BorderAccess::Unrequested) };
}

pub(super) fn reset_borderless_access(){
    BORDER_ACCESS.with(|state|{
        if let Ok(mut state)=state.try_borrow_mut(){*state=BorderAccess::Unrequested;}
    });
}

fn borderless_allowed(enabled:bool)->bool{
    if !enabled{return false;}
    BORDER_ACCESS.with(|state|{
        let Ok(mut state)=state.try_borrow_mut()else{return false;};
        if matches!(&*state,BorderAccess::Unrequested){
            match GraphicsCaptureAccess::RequestAccessAsync(GraphicsCaptureAccessKind::Borderless){
                Ok(op)=>{
                    *state=BorderAccess::Pending(Box::new(move||{
                        // WinRT AsyncStatus: Started=0, Completed=1.
                        // The other terminal statuses do not grant access.
                        match op.Status().map(|status|status.0){
                            Ok(0)=>None,
                            Ok(1)=>Some(op.GetResults().map(|access|{
                                crate::log::debug(&format!("genie WGC: borderless permission result {access:?}"));
                                access==AppCapabilityAccessStatus::Allowed
                            }).unwrap_or(false)),
                            _=>Some(false),
                        }
                    }));
                }
                Err(e)=>{
                    crate::log::debug(&format!("genie WGC: borderless permission unavailable ({e})"));
                    *state=BorderAccess::Denied;
                }
            }
        }
        match &mut *state{
            BorderAccess::Pending(poll)=>match poll(){
                Some(true)=>{*state=BorderAccess::Granted;true}
                Some(false)=>{*state=BorderAccess::Denied;false}
                None=>false,
            },
            BorderAccess::Granted=>true,
            _=>false,
        }
    })
}

/// Grab one compositor frame of exactly the clicked HWND. Free-threaded
/// delivery does not require dispatching messages inside the click handler.
/// The outline remains enabled unless the user opts in and Windows grants
/// borderless access.
pub(super) fn capture(dev:&RenderDevice,hwnd:HWND,full:RectI,outer:Option<RectI>,from:RectI,w:i32,h:i32,borderless:bool,require_borderless:bool)->Option<Vec<u8>>{
    if !GraphicsCaptureSession::IsSupported().ok()?{return None;}
    let hide_outline=borderless_allowed(borderless);
    if require_borderless && !hide_outline{return None;}
    let interop=factory::<GraphicsCaptureItem,IGraphicsCaptureItemInterop>().ok()?;
    let item:GraphicsCaptureItem=unsafe{interop.CreateForWindow(hwnd)}.map_err(|e|{
        crate::log::debug(&format!("genie WGC: cannot create window capture item ({e})"));
    }).ok()?;
    let size=item.Size().ok()?;
    if !reasonable_size(size.Width,size.Height){return None;}
    let _context_guard=ContextGuard::new(dev)?;
    let dxgi:IDXGIDevice=dev.d3d.cast().ok()?;
    let d3d:IDirect3DDevice=unsafe{CreateDirect3D11DeviceFromDXGIDevice(&dxgi)}.ok()?.cast().ok()?;
    let pool=Pool(Direct3D11CaptureFramePool::CreateFreeThreaded(&d3d,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,1,size).ok()?);
    let session=Session(pool.0.CreateCaptureSession(&item).ok()?);
    let _=session.0.SetIsCursorCaptureEnabled(false);
    if hide_outline{
        if let Err(e)=session.0.SetIsBorderRequired(false){
            crate::log::debug(&format!("genie WGC: borderless session unsupported ({e})"));
            if require_borderless{return None;}
        }
    }
    session.0.StartCapture().ok()?;
    let deadline=Instant::now()+Duration::from_millis(WAIT_MS);
    let frame=loop{
        if let Ok(frame)=pool.0.TryGetNextFrame(){break Frame(frame);}
        if Instant::now()>=deadline{
            crate::log::debug("genie WGC: first frame deadline");
            return None;
        }
        std::thread::sleep(Duration::from_millis(2));
    };
    let content=frame.0.ContentSize().ok()?;
    if !reasonable_size(content.Width,content.Height){return None;}
    let Some(crop)=capture_rect(full,outer,from,content.Width,content.Height)else{
        crate::log::debug(&format!("genie WGC: capture content size {}x{} does not match window frame {}x{}",
            content.Width,content.Height,full.width(),full.height()));
        return None;
    };
    let surface=frame.0.Surface().ok()?;
    let access:IDirect3DDxgiInterfaceAccess=surface.cast().ok()?;
    let texture:ID3D11Texture2D=unsafe{access.GetInterface()}.ok()?;
    let result=read_crop(dev,&texture,crop,w,h,deadline);
    if result.is_none(){crate::log::debug("genie WGC: crop readback unavailable");}
    // Explicit order: release the frame first, then the capture session,
    // then its pool. The returned buffer belongs only to this window.
    drop(texture);
    drop(access);
    drop(surface);
    drop(frame);
    drop(session);
    drop(pool);
    result
}

fn read_crop(dev:&RenderDevice,texture:&ID3D11Texture2D,crop:RectI,w:i32,h:i32,deadline:Instant)->Option<Vec<u8>>{
    let sw=crop.width();let sh=crop.height();
    if !reasonable_size(sw,sh) || w<1 || h<1 || crop.left<0 || crop.top<0{return None;}
    unsafe{
        let mut desc=D3D11_TEXTURE2D_DESC::default();
        texture.GetDesc(&mut desc);
        if crop.right as u32>desc.Width || crop.bottom as u32>desc.Height
            || desc.Format!=DXGI_FORMAT_B8G8R8A8_UNORM || desc.SampleDesc.Count!=1{return None;}
        let staging_desc=D3D11_TEXTURE2D_DESC{
            Width:sw as u32,Height:sh as u32,MipLevels:1,ArraySize:1,
            Format:DXGI_FORMAT_B8G8R8A8_UNORM,SampleDesc:DXGI_SAMPLE_DESC{Count:1,Quality:0},
            Usage:D3D11_USAGE_STAGING,BindFlags:0,CPUAccessFlags:D3D11_CPU_ACCESS_READ.0 as u32,MiscFlags:0,
        };
        let mut staging=None;
        dev.d3d.CreateTexture2D(&staging_desc,None,Some(&mut staging)).ok()?;
        let staging:ID3D11Texture2D=staging?;
        let ctx=dev.d3d.GetImmediateContext().ok()?;
        let area=D3D11_BOX{left:crop.left as u32,top:crop.top as u32,front:0,
            right:crop.right as u32,bottom:crop.bottom as u32,back:1};
        ctx.CopySubresourceRegion(&staging,0,0,0,0,texture,0,Some(&area));
        ctx.Flush();
        let mut mapped=D3D11_MAPPED_SUBRESOURCE::default();
        loop {
            match ctx.Map(&staging,0,D3D11_MAP_READ,D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,Some(&mut mapped)){
                Ok(())=>break,
                Err(e) if e.code()==DXGI_ERROR_WAS_STILL_DRAWING && Instant::now()<deadline=>{
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(_)=>return None,
            }
        }
        let pitch=mapped.RowPitch as usize;
        if mapped.pData.is_null() || pitch<(sw as usize*4){
            ctx.Unmap(&staging,0);
            return None;
        }
        // Downsample only the cropped visible envelope, not the entire
        // virtual desktop or the original full-size window. No mapped
        // pointers survive unmapping.
        let mut px=vec![0u8;w as usize*h as usize*4];
        for y in 0..h as usize {
            let sy=sample_pixel(y,h as usize,sh as usize);
            let row=std::slice::from_raw_parts(mapped.pData.cast::<u8>().add(sy*pitch),sw as usize*4);
            let dest=&mut px[y*w as usize*4..(y+1)*w as usize*4];
            if w==sw{dest.copy_from_slice(row);}
            else{
                for x in 0..w as usize{
                    let sx=sample_pixel(x,w as usize,sw as usize);
                    dest[x*4..x*4+4].copy_from_slice(&row[sx*4..sx*4+4]);
                }
            }
        }
        ctx.Unmap(&staging,0);
        Some(px)
    }
}

fn sample_pixel(i:usize,dst:usize,src:usize)->usize{
    (((2*i+1)*src)/(2*dst)).min(src-1)
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn aligns_a_negative_coordinate_window_to_its_visible_crop(){
        let full=RectI{left:-240,top:-180,right:760,bottom:620};
        let outer=RectI{left:-248,top:-188,right:768,bottom:628};
        let from=RectI{left:0,top:0,right:760,bottom:620};
        assert_eq!(capture_rect(full,Some(outer),from,1000,800),
            Some(RectI{left:240,top:180,right:1000,bottom:800}));
        assert_eq!(capture_rect(full,Some(outer),from,1016,816),
            Some(RectI{left:248,top:188,right:1008,bottom:808}));
        assert!(capture_rect(full,Some(outer),from,440,350).is_none());
    }
    #[test]
    fn tolerates_only_small_dwm_rounding(){
        let full=RectI{left:1920,top:-300,right:2920,bottom:700};
        let from=RectI{left:2000,top:-100,right:2920,bottom:700};
        assert_eq!(capture_rect(full,None,from,999,1001),
            Some(RectI{left:80,top:200,right:999,bottom:1001}));
        assert!(capture_rect(full,None,from,990,1001).is_none());
    }
    #[test]
    fn readback_sampling_never_leaves_crop(){
        for (src,dst) in [(1,2),(2,1),(1920,900),(800,800),(2160,1080)]{
            let indices:Vec<_>=(0..dst).map(|i|sample_pixel(i,dst,src)).collect();
            assert!(indices.iter().all(|i|*i<src));
            assert!(indices.windows(2).all(|w|w[0]<=w[1]));
            if src==dst{assert_eq!(indices,(0..src).collect::<Vec<_>>());}
        }
    }
}
