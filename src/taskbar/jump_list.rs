//! Optional Windows document-list integration. Never writes Windows' Jump
//! Lists or changes the process AppUserModelID. Unsupported items are skipped.
use std::path::Path;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Shell::{ApplicationDocumentLists, IApplicationDocumentLists, IShellItem, ADLT_RECENT, ADLT_FREQUENT, SIGDN_NORMALDISPLAY, SIGDN_DESKTOPABSOLUTEPARSING};
use windows::Win32::UI::Shell::Common::IObjectArray;
use windows::core::{HSTRING, PWSTR};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrowserAction { New, Private }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Browser { Chrome, Edge, Firefox, Brave }

pub fn browser(exe: &str) -> Option<Browser> {
    let path = Path::new(exe);
    if !path.is_absolute() { return None; }
    match path.file_name()?.to_str()?.to_ascii_lowercase().as_str() {
        "chrome.exe" => Some(Browser::Chrome),
        "msedge.exe" => Some(Browser::Edge),
        "firefox.exe" => Some(Browser::Firefox),
        "brave.exe" => Some(Browser::Brave),
        _ => None,
    }
}

pub fn browser_actions(exe: &str) -> Vec<(&'static str, BrowserAction)> {
    let private = match browser(exe) {
        Some(Browser::Chrome | Browser::Brave) => "New incognito window",
        Some(Browser::Edge) => "New InPrivate window",
        Some(Browser::Firefox) => "New private window",
        None => return Vec::new(),
    };
    vec![("New window", BrowserAction::New), (private, BrowserAction::Private)]
}

fn argument(browser: Browser, action: BrowserAction) -> &'static str {
    match (browser, action) {
        (Browser::Firefox, BrowserAction::New) => "-new-window",
        (Browser::Firefox, BrowserAction::Private) => "-private-window",
        (_, BrowserAction::New) => "--new-window",
        (Browser::Edge, BrowserAction::Private) => "--inprivate",
        (_, BrowserAction::Private) => "--incognito",
    }
}

/// Executable comes from the dock's own app group, never from a document
/// or arbitrary command line. Arguments are fixed and do not use a shell.
pub fn launch_browser(exe: &str, action: BrowserAction) {
    let Some(kind) = browser(exe) else { return };
    if !Path::new(exe).is_file() { return; }
    if let Err(e) = std::process::Command::new(exe).arg(argument(kind, action)).spawn() {
        crate::log::debug(&format!("jump list browser launch failed: {e}"));
    }
}

unsafe fn take_string(p: PWSTR) -> Option<String> {
    let value = unsafe { p.to_string() }.ok();
    unsafe { CoTaskMemFree(Some(p.0 as *const _)) };
    value.filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
}

/// Read a small bounded number of actual Windows destinations. Shell links
/// that need custom arguments are deliberately not flattened into paths.
pub fn destinations(id: &str) -> Vec<(String, String)> {
    if !super::pins::valid_app_id(id) { return Vec::new(); }
    unsafe {
        let Ok(list): windows::core::Result<IApplicationDocumentLists> = CoCreateInstance(&ApplicationDocumentLists, None, CLSCTX_INPROC_SERVER) else { return Vec::new() };
        if list.SetAppID(&HSTRING::from(id)).is_err() { return Vec::new(); }
        let mut out: Vec<(String, String)> = Vec::new();
        for kind in [ADLT_RECENT, ADLT_FREQUENT] {
            let Ok(array): windows::core::Result<IObjectArray> = list.GetList(kind, 6) else { continue };
            for index in 0..array.GetCount().unwrap_or(0).min(6) {
                let Ok(item): windows::core::Result<IShellItem> = array.GetAt(index) else { continue };
                let Some(label) = item.GetDisplayName(SIGDN_NORMALDISPLAY).ok().and_then(|p| take_string(p)) else { continue };
                let Some(target) = item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING).ok().and_then(|p| take_string(p)) else { continue };
                if out.iter().any(|(_, t)| t.eq_ignore_ascii_case(&target)) { continue; }
                out.push((label, target));
                if out.len() >= 6 { return out; }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn browser_actions_are_fixed_and_require_absolute_program_paths() {
        assert_eq!(browser(r"C:\Apps\chrome.exe"), Some(Browser::Chrome));
        assert_eq!(browser("chrome.exe"), None);
        assert_eq!(browser(r"C:\Apps\notepad.exe"), None);
        assert_eq!(argument(Browser::Chrome, BrowserAction::Private), "--incognito");
        assert_eq!(argument(Browser::Edge, BrowserAction::Private), "--inprivate");
        assert_eq!(argument(Browser::Firefox, BrowserAction::Private), "-private-window");
    }
}
