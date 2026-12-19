//! Experimental caption-button Genie. A dedicated, narrow hook takes
//! only a complete, verified physical click on a foreground window's
//! native minimize button. All rendering remains on the dock UI thread.
//! No DLL injection, keyboard interception, registry writes or image cache.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Mutex;
use std::thread::JoinHandle;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CAPTION_BUTTON_BOUNDS};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_MENU, VK_SHIFT, VK_LWIN, VK_RWIN};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GA_ROOT, GetAncestor, GetForegroundWindow, GetGUIThreadInfo, GetMessageW,
    GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, GUITHREADINFO, GWL_EXSTYLE, GWL_STYLE,
    HC_ACTION, HTMINBUTTON, IsIconic, IsWindowVisible, LLMHF_INJECTED, MSG, MSLLHOOKSTRUCT,
    PM_NOREMOVE, PeekMessageW, PostMessageW, PostThreadMessageW, SC_MINIMIZE, SMTO_ABORTIFHUNG,
    SMTO_BLOCK, SMTO_ERRORONEXIT, SendMessageTimeoutW, SetWindowsHookExW, UnhookWindowsHookEx,
    WH_MOUSE_LL, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_NCHITTEST, WM_QUIT, WM_SYSCOMMAND,
    WS_EX_TOOLWINDOW, WS_EX_NOACTIVATE, WS_MINIMIZEBOX, WS_SYSMENU, WindowFromPoint,
};
use crate::events::WM_APP_TITLEBAR_MINIMIZE;

static TARGET: AtomicIsize = AtomicIsize::new(0);
static PAUSED: AtomicBool = AtomicBool::new(false);
// UI-owned list of running windows with a real, visible dock icon.
// Never wait for the UI thread inside the low-level input callback.
static ELIGIBLE: Mutex<Vec<isize>> = Mutex::new(Vec::new());

pub(super) fn publish_eligible(windows: Vec<isize>) {
    if let Ok(mut list)=ELIGIBLE.lock(){*list=windows;}
}

fn eligible(h: isize)->bool{
    ELIGIBLE.try_lock().ok().is_some_and(|list|list.contains(&h))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Click {
    hwnd: isize,
    pid: u32,
}
thread_local! {
    static PRESSED: Cell<Option<Click>> = const { Cell::new(None) };
}

pub(super) fn set_paused(paused: bool) {
    PAUSED.store(paused, Ordering::Release);
}

pub(super) struct TitlebarClicks {
    thread_id: u32,
    handle: Option<JoinHandle<()>>,
}

impl TitlebarClicks {
    pub(super) fn start(target: HWND) -> Result<Self, String> {
        TARGET.store(target.0 as isize, Ordering::Release);
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = std::thread::Builder::new().name("titlebar-genie".into())
            .spawn(move || run(&tx)).map_err(|e| format!("titlebar Genie: {e}"))?;
        match rx.recv() {
            Ok(Ok(thread_id)) => Ok(Self { thread_id, handle: Some(handle) }),
            Ok(Err(e)) => {
                TARGET.store(0, Ordering::Release);
                let _ = handle.join();
                Err(e)
            }
            Err(_) => {
                TARGET.store(0, Ordering::Release);
                let _ = handle.join();
                Err("titlebar Genie hook thread ended early".into())
            }
        }
    }

    pub(super) fn report_to(&self, target: HWND) {
        TARGET.store(target.0 as isize, Ordering::Release);
    }
}

impl Drop for TitlebarClicks {
    fn drop(&mut self) {
        TARGET.store(0, Ordering::Release);
        publish_eligible(Vec::new());
        unsafe { let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)); }
        if let Some(h) = self.handle.take() { let _ = h.join(); }
    }
}

fn run(ready: &Sender<Result<u32, String>>) {
    let mut msg = MSG::default();
    let id = unsafe {
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
        GetCurrentThreadId()
    };
    let hook = unsafe {
        GetModuleHandleW(None).and_then(|m| SetWindowsHookExW(WH_MOUSE_LL, Some(hook_proc), Some(m.into()), 0))
    };
    let hook = match hook {
        Ok(h) => h,
        Err(e) => { let _ = ready.send(Err(format!("titlebar Genie hook: {e}"))); return; }
    };
    if ready.send(Ok(id)).is_ok() {
        while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {}
    }
    unsafe { let _ = UnhookWindowsHookEx(hook); }
}

fn pid(hwnd: HWND) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)); }
    pid
}

pub(super) fn valid_source(h: isize, expected_pid: u32) -> bool {
    if expected_pid == 0 || expected_pid == std::process::id() { return false; }
    let hwnd = HWND(h as *mut _);
    !hwnd.is_invalid() && pid(hwnd) == expected_pid && unsafe {
        GetForegroundWindow() == hwnd && GetAncestor(hwnd, GA_ROOT) == hwnd
            && IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool()
    }
}

// WM_NCHITTEST packs signed screen coordinates, including monitors to
// the left or above the primary. Reject coordinates it cannot represent.
fn packed_point(pt: POINT) -> Option<LPARAM> {
    let x = i16::try_from(pt.x).ok()? as u16 as u32;
    let y = i16::try_from(pt.y).ok()? as u16 as u32;
    Some(LPARAM((x | (y << 16)) as isize))
}

fn inside(r: RECT, p: POINT) -> bool {
    p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
}

fn modifiers() -> bool {
    [VK_CONTROL, VK_MENU, VK_SHIFT, VK_LWIN, VK_RWIN].iter()
        .any(|k| unsafe { GetAsyncKeyState(i32::from(k.0)) < 0 })
}

/// Verify the active window's actual DWM caption area and its native hit
/// target. No coordinate guessing for custom-drawn buttons. The only
/// potentially cross-thread message is strictly time-bounded, and this
/// runs only within the caption-button prefilter, never on mouse moves.
fn minimize_at(pt: POINT, require_eligible: bool) -> Option<Click> {
    if modifiers() { return None; }
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_invalid() || (require_eligible && !eligible(hwnd.0 as isize)) { return None; }
    let p = pid(hwnd);
    if !valid_source(hwnd.0 as isize, p) { return None; }
    let mut rect = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rect) }.ok()?;
    if !inside(rect, pt) || pt.y.saturating_sub(rect.top) > 256 { return None; }
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32;
    let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
    if style & WS_MINIMIZEBOX.0 == 0 || style & WS_SYSMENU.0 == 0
        || ex & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) != 0 { return None; }

    let mut caption = RECT::default();
    unsafe { DwmGetWindowAttribute(hwnd, DWMWA_CAPTION_BUTTON_BOUNDS,
        (&mut caption as *mut RECT).cast(), size_of::<RECT>() as u32) }.ok()?;
    let local = POINT { x: pt.x.saturating_sub(rect.left), y: pt.y.saturating_sub(rect.top) };
    if !inside(caption, local) { return None; }

    // Leave existing drags, menus, modal captures and overlapping windows
    // alone. In particular, never swallow a click through another window.
    let mut gui = GUITHREADINFO { cbSize: size_of::<GUITHREADINFO>() as u32, ..Default::default() };
    unsafe { GetGUIThreadInfo(0, &mut gui) }.ok()?;
    if !gui.hwndCapture.0.is_null() || !gui.hwndMenuOwner.0.is_null() { return None; }
    let under = unsafe { WindowFromPoint(pt) };
    if under.is_invalid() || unsafe { GetAncestor(under, GA_ROOT) } != hwnd { return None; }

    let mut hit = 0usize;
    let ok = unsafe { SendMessageTimeoutW(hwnd, WM_NCHITTEST, WPARAM(0), packed_point(pt)?,
        SMTO_ABORTIFHUNG | SMTO_BLOCK | SMTO_ERRORONEXIT, 18, Some(&mut hit)) };
    if ok.0 == 0 || hit != HTMINBUTTON as usize { return None; }
    Some(Click { hwnd: hwnd.0 as isize, pid: p })
}

/// Preserve the app's own minimize command (some apps minimize to tray).
/// Never issue a second request on timeout; the original one may still run.
pub(super) fn native_minimize(h: isize, wait: bool) {
    let hwnd = HWND(h as *mut _);
    unsafe {
        if wait {
            let _ = SendMessageTimeoutW(hwnd, WM_SYSCOMMAND, WPARAM(SC_MINIMIZE as usize), LPARAM(0),
                SMTO_ABORTIFHUNG | SMTO_BLOCK | SMTO_ERRORONEXIT, 100, None);
        } else {
            let _ = PostMessageW(Some(hwnd), WM_SYSCOMMAND, WPARAM(SC_MINIMIZE as usize), LPARAM(0));
        }
    }
}

unsafe extern "system" fn hook_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code != HC_ACTION as i32 || !matches!(wp.0 as u32, WM_LBUTTONDOWN | WM_LBUTTONUP) {
        return unsafe { CallNextHookEx(None, code, wp, lp) };
    }
    // SAFETY: HC_ACTION supplies an MSLLHOOKSTRUCT for mouse input.
    let m = unsafe { &*(lp.0 as *const MSLLHOOKSTRUCT) };
    if m.flags & LLMHF_INJECTED != 0 { return unsafe { CallNextHookEx(None, code, wp, lp) }; }

    if wp.0 as u32 == WM_LBUTTONUP {
        if let Some(press) = PRESSED.take() {
            // Both halves of a taken click are consumed. Releasing away
            // from the button, or after switching windows, cancels it.
            if minimize_at(m.pt,false) == Some(press) {
                let target = HWND(TARGET.load(Ordering::Acquire) as *mut _);
                let posted = !target.is_invalid() && !PAUSED.load(Ordering::Acquire) && unsafe {
                    PostMessageW(Some(target), WM_APP_TITLEBAR_MINIMIZE,
                        WPARAM(press.hwnd as usize), LPARAM(press.pid as isize)).is_ok()
                };
                if !posted && valid_source(press.hwnd, press.pid) { native_minimize(press.hwnd, false); }
            }
            return LRESULT(1);
        }
    } else {
        PRESSED.set(None);
        if TARGET.load(Ordering::Acquire) != 0 && !PAUSED.load(Ordering::Acquire) {
            if let Some(press) = minimize_at(m.pt,true) {
                PRESSED.set(Some(press));
                return LRESULT(1);
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_coordinates_keep_negative_monitor_offsets() {
        let encoded = packed_point(POINT { x: -1920, y: -100 }).unwrap().0 as u32;
        assert_eq!(encoded as u16 as i16, -1920);
        assert_eq!((encoded >> 16) as u16 as i16, -100);
        assert!(packed_point(POINT { x: 40000, y: 0 }).is_none());
    }

    #[test]
    fn only_the_actual_caption_bounds_qualify() {
        let r = RECT { left: 100, top: 0, right: 240, bottom: 32 };
        assert!(inside(r, POINT { x: 100, y: 10 }));
        assert!(!inside(r, POINT { x: 240, y: 10 }));
        assert!(!inside(r, POINT { x: 120, y: 32 }));
    }
}
