//! Screen brightness: the built-in panel through WMI, external monitors
//! through DDC/CI. Both are best-effort; a PC with neither gets Unsupported.

use std::collections::HashMap;

use windows::Win32::Devices::Display::{
    DestroyPhysicalMonitors, GetMonitorBrightness, GetNumberOfPhysicalMonitorsFromHMONITOR, GetPhysicalMonitorsFromHMONITOR,
    GetVCPFeatureAndVCPFeatureReply, PHYSICAL_MONITOR, SetMonitorBrightness, SetVCPFeature,
};
use windows::Win32::Foundation::{HANDLE, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, CoSetProxyBlanket, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE,
};
use windows::Win32::System::Rpc::{RPC_C_AUTHN_WINNT, RPC_C_AUTHZ_NONE};
use windows::Win32::System::Variant::{VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_I4};
use windows::Win32::System::Wmi::{
    IWbemClassObject, IWbemLocator, IWbemServices, WBEM_FLAG_FORWARD_ONLY, WBEM_FLAG_RETURN_IMMEDIATELY, WBEM_INFINITE,
    WbemLocator,
};
use windows::core::{BOOL, BSTR, Result, w};

pub struct Display {
    wmi: Option<IWbemServices>,
    secondary: bool,
    cache: HashMap<MonitorKey, CachedBrightness>,
    target: Option<(HMONITOR, String)>,
    ddc: Vec<Ddc>,
    opened: Option<std::time::Instant>,
}

impl Display {
    pub fn new() -> Display {
        Display { wmi: connect().ok(), secondary: false, cache: HashMap::new(), target: None, ddc: Vec::new(), opened: None }
    }

    pub fn set_target(&mut self, secondary: bool) {
        if self.secondary != secondary {
            self.secondary = secondary;
            self.target = None;
            self.ddc.clear();
            self.cache.clear();
            self.opened = None;
        }
    }

    // Retain physical handles across slider writes, as upstream does.
    // Recheck the logical display identity to avoid cross-screen writes.
    fn refresh_handles(&mut self, force: bool) {
        let target = selected_monitor(self.secondary);
        let changed = self.target != target;
        if changed { self.cache.clear(); }
        let retry = self.ddc.is_empty() && self.opened.is_none_or(|t| t.elapsed().as_secs() >= 5);
        if changed || force || retry {
            self.ddc.clear();
            self.target = target;
            self.opened = Some(std::time::Instant::now());
            self.ddc = self.target.as_ref().and_then(|(h, id)| open_ddc(*h, id.clone())).into_iter().collect();
        }
    }

    // WMI's first active panel is not safely attributable with multiple
    // displays. Never use it as a fallback to an unrelated screen.
    fn wmi_allowed(&self) -> bool {
        !self.secondary && crate::monitors::enumerate().len() == 1
    }

    /// Current brightness of the selected monitor only.
    pub fn brightness(&mut self) -> Option<f32> {
        self.refresh_handles(false);
        if let Some(v) = self.ddc.iter().find_map(|m| m.get(&mut self.cache)) { return Some(v); }
        if !self.ddc.is_empty() && self.opened.is_none_or(|t| t.elapsed().as_secs() >= 5) {
            self.refresh_handles(true);
            if let Some(v) = self.ddc.iter().find_map(|m| m.get(&mut self.cache)) { return Some(v); }
        }
        if let Some(v) = self.wmi.as_ref().filter(|_| self.wmi_allowed()).and_then(|s| wmi_brightness(s).ok()) {
            return Some(v as f32 / 100.0);
        }
        None
    }

    pub fn set_brightness(&mut self, v: f32) -> bool {
        let pct = (v.clamp(0.0, 1.0) * 100.0).round() as u8;
        self.refresh_handles(false);
        let original = self.target.clone();
        // Reconnect on failure; never redirect a queued write to a different screen.
        for attempt in 0..3 {
            if attempt > 0 { self.refresh_handles(true); }
            if self.target != original { return false; }
            if self.ddc.iter().any(|m| m.set(&mut self.cache, v.clamp(0.0, 1.0), attempt > 0)) { return true; }
            if self.wmi_allowed() && self.wmi.as_ref().is_some_and(|s| wmi_set(s, pct).is_ok()) { return true; }
            if attempt < 2 { std::thread::sleep(std::time::Duration::from_millis(150)); }
        }
        false
    }
}

fn connect() -> Result<IWbemServices> {
    unsafe {
        let loc: IWbemLocator = CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER)?;
        let svc = loc.ConnectServer(&BSTR::from(r"root\wmi"), &BSTR::new(), &BSTR::new(), &BSTR::new(), 0, &BSTR::new(), None)?;
        CoSetProxyBlanket(&svc, RPC_C_AUTHN_WINNT, RPC_C_AUTHZ_NONE, None, RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE, None, EOAC_NONE)?;
        Ok(svc)
    }
}

fn first(svc: &IWbemServices, query: &str) -> Result<IWbemClassObject> {
    unsafe {
        let it = svc.ExecQuery(&BSTR::from("WQL"), &BSTR::from(query), WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY, None)?;
        let mut row = [None];
        let mut got = 0u32;
        it.Next(WBEM_INFINITE, &mut row, &mut got).ok()?;
        row[0].take().ok_or_else(|| windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL))
    }
}

fn wmi_brightness(svc: &IWbemServices) -> Result<u8> {
    let obj = first(svc, "SELECT CurrentBrightness FROM WmiMonitorBrightness WHERE Active=TRUE")?;
    let mut v = VARIANT::default();
    unsafe { obj.Get(w!("CurrentBrightness"), 0, &mut v, None, None)? };
    u32::try_from(&v).map(|x| x.min(100) as u8)
}

/// A VT_I4 variant (WMI coerces it to the property's integer type).
fn int_variant(v: i32) -> VARIANT {
    let inner = VARIANT_0_0 { vt: VT_I4, wReserved1: 0, wReserved2: 0, wReserved3: 0, Anonymous: VARIANT_0_0_0 { lVal: v } };
    VARIANT { Anonymous: VARIANT_0 { Anonymous: std::mem::ManuallyDrop::new(inner) } }
}

fn wmi_set(svc: &IWbemServices, pct: u8) -> Result<()> {
    unsafe {
        let inst = first(svc, "SELECT * FROM WmiMonitorBrightnessMethods WHERE Active=TRUE")?;
        let mut path = VARIANT::default();
        inst.Get(w!("__PATH"), 0, &mut path, None, None)?;
        let path = BSTR::try_from(&path)?;
        let mut class = None;
        svc.GetObject(&BSTR::from("WmiMonitorBrightnessMethods"), Default::default(), None, Some(&mut class), None)?;
        let class = class.ok_or_else(|| windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL))?;
        let mut def = None;
        class.GetMethod(w!("WmiSetBrightness"), 0, &mut def, std::ptr::null_mut())?;
        let def = def.ok_or_else(|| windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL))?;
        let args = def.SpawnInstance(0)?;
        args.Put(w!("Timeout"), 0, &int_variant(0), 0)?;
        args.Put(w!("Brightness"), 0, &int_variant(i32::from(pct)), 0)?;
        svc.ExecMethod(&path, &BSTR::from("WmiSetBrightness"), Default::default(), None, &args, None, None)
    }
}

/// MCCS luminance (hardware brightness), not a software gamma adjustment.
const VCP_BRIGHTNESS: u8 = 0x10;

#[derive(Clone, Copy)]
struct BrightnessRange {
    min: u32,
    current: u32,
    max: u32,
}

impl BrightnessRange {
    fn new(min: u32, current: u32, max: u32) -> Option<Self> {
        (max > min).then_some(Self { min, current, max })
    }

    fn fraction(self) -> f32 {
        (self.current.clamp(self.min, self.max) - self.min) as f32 / (self.max - self.min) as f32
    }

    fn value(self, fraction: f32) -> u32 {
        self.min + ((self.max - self.min) as f64 * f64::from(fraction.clamp(0.0, 1.0))).round() as u32
    }
}

fn standard_range(handle: HANDLE) -> Option<BrightnessRange> {
    let (mut min, mut cur, mut max) = (0, 0, 0);
    let ok = unsafe { GetMonitorBrightness(handle, &mut min, &mut cur, &mut max) } != 0;
    if ok { BrightnessRange::new(min, cur, max) } else { None }
}

/// Some monitors omit luminance from their advertised capabilities, but still
/// answer its VCP command. Probe the code directly on the selected handle.
fn vcp_range(handle: HANDLE) -> Option<BrightnessRange> {
    let (mut cur, mut max) = (0, 0);
    let ok = unsafe { GetVCPFeatureAndVCPFeatureReply(handle, VCP_BRIGHTNESS, None, &mut cur, Some(&mut max)) } != 0;
    if ok { BrightnessRange::new(0, cur, max) } else { None }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Method { Vcp, Standard }

impl Method {
    fn other(self) -> Self {
        match self { Self::Vcp => Self::Standard, Self::Standard => Self::Vcp }
    }

    fn read(self, h: HANDLE) -> Option<BrightnessRange> {
        match self { Self::Vcp => vcp_range(h), Self::Standard => standard_range(h) }
    }

    fn write(self, h: HANDLE, value: u32) -> bool {
        unsafe {
            match self {
                Self::Vcp => SetVCPFeature(h, VCP_BRIGHTNESS, value) != 0,
                Self::Standard => SetMonitorBrightness(h, value) != 0,
            }
        }
    }
}

#[derive(Clone, Copy)]
struct CachedBrightness {
    method: Method,
    range: BrightnessRange,
    misses: u8,
}

// Keep caches separate by logical display, physical index and description.
// A cache never authorizes writing to a handle on another display.
type MonitorKey = (String, usize, Vec<u16>);

/// External monitors that speak DDC/CI.
struct Ddc(Vec<PHYSICAL_MONITOR>, String);

impl Ddc {
    fn key(&self, i: usize, m: &PHYSICAL_MONITOR) -> MonitorKey {
        // PHYSICAL_MONITOR is packed; copy the field before borrowing it.
        let description = m.szPhysicalMonitorDescription;
        (self.1.clone(), i, description.to_vec())
    }

    fn get(&self, cache: &mut HashMap<MonitorKey, CachedBrightness>) -> Option<f32> {
        self.0.iter().enumerate().find_map(|(i, m)| {
            let key = self.key(i, m);
            let old = cache.get(&key).copied();
            let method = old.map_or(Method::Standard, |c| c.method);
            let h = m.hPhysicalMonitor;
            if let Some(range) = method.read(h) {
                cache.insert(key, CachedBrightness { method, range, misses: 0 });
                return Some(range.fraction());
            }
            // A busy DDC bus can miss an occasional read. Keep the last
            // confirmed value briefly instead of disabling the slider.
            if let Some(mut c) = old {
                c.misses = c.misses.saturating_add(1);
                cache.insert(key.clone(), c);
                if c.misses <= 2 { return Some(c.range.fraction()); }
            }
            let method = method.other();
            if let Some(range) = method.read(h) {
                cache.insert(key, CachedBrightness { method, range, misses: 0 });
                return Some(range.fraction());
            }
            None
        })
    }

    fn set(&self, cache: &mut HashMap<MonitorKey, CachedBrightness>, v: f32, allow_fallback: bool) -> bool {
        let mut any = false;
        for (i, m) in self.0.iter().enumerate() {
            let h = m.hPhysicalMonitor;
            let key = self.key(i, m);
            let old = cache.get(&key).copied();
            let preferred = old.map_or(Method::Standard, |c| c.method);
            for method in [preferred, preferred.other()] {
                if method != preferred && old.is_some() && !allow_fallback { break; }
                // Use the previously confirmed range; no compulsory read
                // immediately before a write on an already known monitor.
                let range = old.filter(|c| c.method == method).map(|c| c.range).or_else(|| method.read(h));
                let Some(mut range) = range else { continue };
                let target = range.value(v);
                if method.write(h, target) {
                    range.current = target;
                    cache.insert(key.clone(), CachedBrightness { method, range, misses: 0 });
                    any = true;
                    break;
                }
                // Some monitors apply a command despite a failed response.
                // Only count that as success if a fresh read confirms it.
                std::thread::sleep(std::time::Duration::from_millis(100));
                if let Some(actual) = method.read(h) {
                    cache.insert(key.clone(), CachedBrightness { method, range: actual, misses: 0 });
                    if actual.current.abs_diff(actual.value(v)) <= 1 {
                        any = true;
                        break;
                    }
                }
            }
        }
        any
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brightness_scales_to_the_reported_hardware_range() {
        let range = BrightnessRange::new(0, 40, 200).unwrap();
        assert_eq!(range.fraction(), 0.2);
        assert_eq!(range.value(0.8), 160);
        assert_eq!(range.value(1.5), 200);
        let range = BrightnessRange::new(10, 50, 90).unwrap();
        assert_eq!(range.fraction(), 0.5);
        assert_eq!(range.value(0.0), 10);
        assert_eq!(range.value(0.5), 50);
        assert!(BrightnessRange::new(0, 0, 0).is_none());
    }
}

impl Drop for Ddc {
    fn drop(&mut self) {
        if !self.0.is_empty() {
            unsafe {
                let _ = DestroyPhysicalMonitors(&self.0);
            }
        }
    }
}

fn selected_monitor(secondary: bool) -> Option<(HMONITOR, String)> {
    unsafe extern "system" fn each(h: HMONITOR, _: HDC, _: *mut RECT, out: LPARAM) -> BOOL {
        let list = unsafe { &mut *(out.0 as *mut Vec<HMONITOR>) };
        list.push(h);
        BOOL(1)
    }
    let mut mons: Vec<HMONITOR> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut mons as *mut _ as isize));
    }
    let mut selected: Vec<_> = mons.into_iter().filter_map(|h| crate::monitors::info_for(h).map(|m| (h, m)))
        .filter(|(_, m)| m.primary != secondary).collect();
    selected.sort_by(|a, b| a.1.id.cmp(&b.1.id));
    selected.into_iter().next().map(|(h, info)| (h, info.id))
}

fn open_ddc(h: HMONITOR, id: String) -> Option<Ddc> {
    unsafe {
        let mut n = 0u32;
        GetNumberOfPhysicalMonitorsFromHMONITOR(h, &mut n).ok()?;
        if n == 0 { return None; }
        let mut list = vec![PHYSICAL_MONITOR::default(); n as usize];
        GetPhysicalMonitorsFromHMONITOR(h, &mut list).ok()?;
        Some(Ddc(list, id))
    }
}
