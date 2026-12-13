//! Screen brightness: the built-in panel through WMI, external monitors
//! through DDC/CI. Both are best-effort; a PC with neither gets Unsupported.

use windows::Win32::Devices::Display::{
    DestroyPhysicalMonitors, GetMonitorBrightness, GetNumberOfPhysicalMonitorsFromHMONITOR, GetPhysicalMonitorsFromHMONITOR,
    PHYSICAL_MONITOR, SetMonitorBrightness,
};
use windows::Win32::Foundation::{LPARAM, RECT};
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
}

impl Display {
    pub fn new() -> Display {
        Display { wmi: connect().ok(), secondary: false }
    }

    pub fn set_target(&mut self, secondary: bool) { self.secondary = secondary; }

    // WMI's first active panel is not safely attributable with multiple
    // displays. Never use it as a fallback to an unrelated screen.
    fn wmi_allowed(&self) -> bool {
        !self.secondary && crate::monitors::enumerate().len() == 1
    }

    /// Current brightness of the selected monitor only.
    pub fn brightness(&self) -> Option<f32> {
        if let Some(v) = ddc_monitors(self.secondary).into_iter().find_map(|m| m.get()) { return Some(v); }
        if let Some(v) = self.wmi.as_ref().filter(|_| self.wmi_allowed()).and_then(|s| wmi_brightness(s).ok()) {
            return Some(v as f32 / 100.0);
        }
        None
    }

    pub fn set_brightness(&self, v: f32) -> bool {
        let pct = (v.clamp(0.0, 1.0) * 100.0).round() as u8;
        // Reopen the selected DDC/CI handles on a transient error. No cross-screen fallback.
        for attempt in 0..3 {
            if ddc_monitors(self.secondary).into_iter().any(|m| m.set(v.clamp(0.0, 1.0))) { return true; }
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

/// External monitors that speak DDC/CI.
struct Ddc(Vec<PHYSICAL_MONITOR>);

impl Ddc {
    fn get(&self) -> Option<f32> {
        self.0.iter().find_map(|m| {
            let (mut min, mut cur, mut max) = (0u32, 0u32, 0u32);
            let ok = unsafe { GetMonitorBrightness(m.hPhysicalMonitor, &mut min, &mut cur, &mut max) } != 0;
            (ok && max > min).then(|| (cur.clamp(min, max) - min) as f32 / (max - min) as f32)
        })
    }

    fn set(&self, v: f32) -> bool {
        let mut any = false;
        for m in &self.0 {
            let (mut min, mut cur, mut max) = (0u32, 0u32, 0u32);
            unsafe {
                if GetMonitorBrightness(m.hPhysicalMonitor, &mut min, &mut cur, &mut max) != 0 && max > min {
                    let target = min + ((max - min) as f32 * v).round() as u32;
                    any |= SetMonitorBrightness(m.hPhysicalMonitor, target) != 0;
                }
            }
        }
        any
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

fn ddc_monitors(secondary: bool) -> Vec<Ddc> {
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
    selected.into_iter().take(1).map(|(h, _)| h)
        .filter_map(|h| unsafe {
            let mut n = 0u32;
            GetNumberOfPhysicalMonitorsFromHMONITOR(h, &mut n).ok()?;
            let mut list = vec![PHYSICAL_MONITOR::default(); n as usize];
            GetPhysicalMonitorsFromHMONITOR(h, &mut list).ok()?;
            Some(Ddc(list))
        })
        .collect()
}
