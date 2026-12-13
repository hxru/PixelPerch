//! Play reminder audio at a private PCM gain, never change system volume.
use std::{cell::RefCell,path::PathBuf};
use super::SoundPrefs;

#[link(name="winmm")]
unsafe extern "system" { fn PlaySoundW(sound:*const u16, module:*mut std::ffi::c_void, flags:u32)->i32; }
const ASYNC:u32=1;
const NODEFAULT:u32=2;
const MEMORY:u32=4;
const LOOP:u32=8;
thread_local! { static BUFFER:RefCell<Vec<u8>>=const {RefCell::new(Vec::new())}; }
const FILES:[&str;6]=["00_Bubble_Pop_Original.wav","01_Soft_Bubble.wav","02_Double_Pop.wav","03_Mochi_Pop.wav","04_Water_Drop.wav","05_Bouncy_Pop.wav"];

pub fn stop() {
    unsafe{PlaySoundW(std::ptr::null(),std::ptr::null_mut(),0);}
    BUFFER.with_borrow_mut(|b|b.clear());
}
fn read16(b:&[u8],i:usize)->Option<u16>{Some(u16::from_le_bytes(b.get(i..i+2)?.try_into().ok()?))}
fn read32(b:&[u8],i:usize)->Option<u32>{Some(u32::from_le_bytes(b.get(i..i+4)?.try_into().ok()?))}
fn scale(mut b:Vec<u8>,volume:u8)->Option<Vec<u8>> {
    if b.get(0..4)?!=b"RIFF" || b.get(8..12)?!=b"WAVE" {return None;}
    let mut i=12;let mut fmt=false;let mut data=None;
    while i+8<=b.len(){
        let n=read32(&b,i+4)? as usize;
        let e=(i+8).checked_add(n)?;
        if e>b.len(){return None;}
        match b.get(i..i+4)?{
            b"fmt "=>{fmt=n>=16&&read16(&b,i+8)?==1&&matches!(read16(&b,i+10)?,1|2)&&read16(&b,i+22)?==16;}
            b"data"=>{data=Some(i+8..e);}
            _=>{}
        }
        i=e+(n%2);
    }
    if !fmt{return None;}
    let range=data?;
    if range.len()%2!=0{return None;}
    for v in b[range].chunks_exact_mut(2){
        let x=i16::from_le_bytes([v[0],v[1]]);
        v.copy_from_slice(&((i32::from(x)*i32::from(volume.min(100))/100) as i16).to_le_bytes());
    }
    Some(b)
}
fn read_wav(path:PathBuf)->Result<Vec<u8>,String>{
    let n=std::fs::metadata(&path).map_err(|_|"WAV file not found".to_string())?.len();
    if n>5_000_000{return Err("Use a WAV file under 5 MB".into());}
    std::fs::read(path).map_err(|e|e.to_string())
}
// Small, original synthesized fallback if the optional exact sound pack isn't installed.
fn generated(i:usize)->Vec<u8>{
    let sr=44100u32;
    let n=(sr as f32*[0.64,0.395,0.445,0.34,0.43,0.495][i.min(5)]) as u32;
    let mut b=Vec::with_capacity(44+n as usize*2);
    b.extend(b"RIFF");b.extend((36+n*2).to_le_bytes());b.extend(b"WAVEfmt ");
    b.extend(16u32.to_le_bytes());b.extend(1u16.to_le_bytes());b.extend(1u16.to_le_bytes());
    b.extend(sr.to_le_bytes());b.extend((sr*2).to_le_bytes());b.extend(2u16.to_le_bytes());b.extend(16u16.to_le_bytes());
    b.extend(b"data");b.extend((n*2).to_le_bytes());
    let f=[720.0,510.0,780.0,420.0,1040.0,620.0][i.min(5)];
    for j in 0..n{
        let t=j as f32/sr as f32;
        let pop=|s:f32,f:f32|->f32{
            if s<0.0{return 0.0;}
            let phase=std::f32::consts::TAU*(f*s+f*0.6*(1.0-(-18.0*s).exp())/18.0);
            (phase.sin()+0.17*(phase*2.0).sin())*(1.0-(-240.0*s).exp())*(-18.0*s).exp()
        };
        let mut x=pop(t,f);
        if i==2||i==5{x+=0.65*pop(t-0.13,f*1.24);}
        if i==0{x+=0.27*pop(t-0.12,f*1.35);}
        b.extend(((x.clamp(-1.0,1.0)*17000.0) as i16).to_le_bytes());
    }
    b
}
/// Import a private copy so removing the source file cannot break reminders.
pub fn choose(tx:crate::events::EventSender) {
    choose_with(move |r| tx.send(crate::events::AppEvent::ReminderSound(r)));
}
pub fn choose_with(send: impl FnOnce(Result<String,String>) + Send + 'static) {
    use std::sync::atomic::{AtomicBool,Ordering};
    static OPEN:AtomicBool=AtomicBool::new(false);
    if OPEN.swap(true,Ordering::AcqRel){return;}
    let result=std::thread::Builder::new().name("reminder-wav".into()).spawn(move||{
        use windows::Win32::System::Com::{CoInitializeEx,COINIT_APARTMENTTHREADED,CoCreateInstance,CLSCTX_INPROC_SERVER,CoTaskMemFree};
        use windows::Win32::UI::Shell::{IFileOpenDialog,FileOpenDialog,FOS_FORCEFILESYSTEM,SIGDN_FILESYSPATH};
        use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
        use windows::core::w;
        let picked=(||->windows::core::Result<String>{
            unsafe{
                CoInitializeEx(None,COINIT_APARTMENTTHREADED).ok()?;
                let dialog:IFileOpenDialog=CoCreateInstance(&FileOpenDialog,None,CLSCTX_INPROC_SERVER)?;
                dialog.SetOptions(dialog.GetOptions()?|FOS_FORCEFILESYSTEM)?;
                dialog.SetTitle(w!("Choose reminder sound"))?;
                dialog.SetFileTypes(&[COMDLG_FILTERSPEC{pszName:w!("WAV audio"),pszSpec:w!("*.wav")}])?;
                dialog.Show(None)?;
                let path=dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
                let name=path.to_string().unwrap_or_default();
                CoTaskMemFree(Some(path.0 as *const _));
                Ok(name)
            }
        })();
        if let Ok(name)=picked{
            let imported=(||->Result<String,String>{
                let bytes=read_wav(PathBuf::from(name))?;
                if scale(bytes.clone(),100).is_none(){return Err("Use a PCM 16-bit mono or stereo WAV".into());}
                let dir=crate::config::data_dir().join("reminder-sounds");
                std::fs::create_dir_all(&dir).map_err(|e|e.to_string())?;
                let id=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|e|e.to_string())?.as_nanos();
                let file=dir.join(format!("custom-{id}.wav"));
                std::fs::write(&file,bytes).map_err(|e|e.to_string())?;
                Ok(file.to_string_lossy().into_owned())
            })();
            send(imported);
        }
        OPEN.store(false,Ordering::Release);
    });
    if result.is_err(){OPEN.store(false,Ordering::Release);}
}

pub fn play(p:&SoundPrefs,repeat:bool)->Result<(),String>{
    if p.volume==0{return Ok(());}
    let raw=if p.sound==6{read_wav(PathBuf::from(&p.wav))?}else{
        let index=p.sound.min(5);
        let file=crate::config::data_dir().join("Bubble_Pop_Collection").join(FILES[index]);
        if file.is_file(){read_wav(file)?}else{generated(index)}
    };
    let bytes=scale(raw,p.volume).ok_or("Use a PCM 16-bit mono or stereo WAV".to_string())?;
    stop();
    BUFFER.with_borrow_mut(|b|{
        *b=bytes;
        let flags=ASYNC|MEMORY|NODEFAULT|if repeat{LOOP}else{0};
        if unsafe{PlaySoundW(b.as_ptr().cast(),std::ptr::null_mut(),flags)}==0{
            return Err("Windows could not play the reminder sound".into());
        }
        Ok(())
    })
}
#[cfg(test)]
mod tests{
    use super::*;
    #[test]fn volume_scales_pcm(){let b=generated(0);let z=scale(b,0).unwrap();assert!(z[44..].iter().all(|x|*x==0));}
}
