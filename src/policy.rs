//! Per-app output routing. Uses an undocumented Windows interface (same one the
//! Windows volume mixer uses), so a Windows update can break this file.
use std::sync::atomic::{AtomicBool, Ordering};
use std::{ffi::c_void, path::PathBuf};

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::Threading::*;
use windows::Win32::System::WinRT::RoGetActivationFactory;
use windows_core::{GUID, HRESULT, PCWSTR, HSTRING, IUnknown, IUnknown_Vtbl, interface};

#[interface("ab3d4648-e242-459f-b02f-541c70306324")]
unsafe trait IAudioPolicyConfigFactory: IUnknown {
    // 3 IInspectable slots + 19 unrelated ones we never call.
    unsafe fn p0(&self) -> HRESULT;
    unsafe fn p1(&self) -> HRESULT;
    unsafe fn p2(&self) -> HRESULT;
    unsafe fn p3(&self) -> HRESULT;
    unsafe fn p4(&self) -> HRESULT;
    unsafe fn p5(&self) -> HRESULT;
    unsafe fn p6(&self) -> HRESULT;
    unsafe fn p7(&self) -> HRESULT;
    unsafe fn p8(&self) -> HRESULT;
    unsafe fn p9(&self) -> HRESULT;
    unsafe fn p10(&self) -> HRESULT;
    unsafe fn p11(&self) -> HRESULT;
    unsafe fn p12(&self) -> HRESULT;
    unsafe fn p13(&self) -> HRESULT;
    unsafe fn p14(&self) -> HRESULT;
    unsafe fn p15(&self) -> HRESULT;
    unsafe fn p16(&self) -> HRESULT;
    unsafe fn p17(&self) -> HRESULT;
    unsafe fn p18(&self) -> HRESULT;
    unsafe fn p19(&self) -> HRESULT;
    unsafe fn p20(&self) -> HRESULT;
    unsafe fn p21(&self) -> HRESULT;
    unsafe fn set_persisted(&self, pid: u32, flow: i32, role: i32, device: *mut c_void) -> HRESULT;
    unsafe fn get_persisted(&self, pid: u32, flow: i32, role: i32, device: *mut *mut c_void) -> HRESULT;
}

#[interface("f8679f50-850a-41cf-9c72-430f290290c8")]
unsafe trait IPolicyConfig: IUnknown {
    unsafe fn get_mix_format(&self, id: PCWSTR, f: *mut *mut c_void) -> HRESULT;
    unsafe fn get_device_format(&self, id: PCWSTR, default: i32, f: *mut *mut c_void) -> HRESULT;
    unsafe fn reset_device_format(&self, id: PCWSTR) -> HRESULT;
    unsafe fn set_device_format(&self, id: PCWSTR, endpoint: *mut c_void, mix: *mut c_void) -> HRESULT;
    unsafe fn p4(&self) -> HRESULT;
    unsafe fn p5(&self) -> HRESULT;
    unsafe fn p6(&self) -> HRESULT;
    unsafe fn p7(&self) -> HRESULT;
    unsafe fn p8(&self) -> HRESULT;
    unsafe fn p9(&self) -> HRESULT;
    unsafe fn set_default_endpoint(&self, id: PCWSTR, role: i32) -> HRESULT;
}

/// Makes a device Windows' default for one role: 0 apps, 1 media, 2 calls.
fn set_default_role(id: &str, role: usize) -> windows_core::Result<()> {
    const CLIENT: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
    let h = HSTRING::from(id);
    unsafe {
        let c: IPolicyConfig = CoCreateInstance(&CLIENT, None, CLSCTX_ALL)?;
        c.set_default_endpoint(PCWSTR(h.as_ptr()), role as i32).ok()
    }
}

/// The same for all three roles.
pub fn set_default(id: &str) -> windows_core::Result<()> {
    (0..3).try_for_each(|role| set_default_role(id, role))
}

// ---- standing in for the Windows default speaker and microphone ----
// An app left on Default has to come through us without anybody setting anything.
// On disk before it is done, so whoever is left can undo it.

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Side {
    Speaker,
    Mic,
}

impl Side {
    fn file(self) -> PathBuf {
        data_dir().join(if self == Side::Speaker { "default-speaker.json" } else { "default-mic.json" })
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
pub struct StandIn {
    ours: String,
    /// Device ids, one per role.
    pub before: Routes,
}

/// Windows is shutting down: put things back and touch nothing after that.
pub static ENDING: AtomicBool = AtomicBool::new(false);

pub fn standing_in(side: Side) -> Option<StandIn> {
    std::fs::read(side.file()).ok().and_then(|b| serde_json::from_slice(&b).ok())
}

/// Device ids of the default speaker or microphone for apps, media and calls.
pub fn defaults_now(side: Side) -> windows_core::Result<Routes> {
    use windows::Win32::Media::Audio::*;
    let mut out = Routes::default();
    unsafe {
        let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        for (slot, role) in out.iter_mut().zip([eConsole, eMultimedia, eCommunications]) {
            let id = e.GetDefaultAudioEndpoint(if side == Side::Speaker { eRender } else { eCapture }, role)?.GetId()?;
            *slot = String::from_utf16_lossy(id.as_wide());
            CoTaskMemFree(Some(id.0.cast()));
        }
    }
    Ok(out)
}

/// What to put back later: the newest choice that was not one of our silent devices, else `spare`.
fn remember(before: &Routes, now: &Routes, silent: &[String], spare: &str) -> Routes {
    std::array::from_fn(|i| {
        let ok = |id: &&String| !id.is_empty() && !silent.contains(id);
        Some(&now[i]).filter(ok).or(Some(&before[i]).filter(ok)).map_or_else(|| spare.to_string(), String::clone)
    })
}

/// Makes `ours` the default. Safe to call again and again. True when it was not the default yet.
pub fn stand_in(side: Side, ours: &str, silent: &[String], spare: &str) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    let (now, old) = (defaults_now(side)?, standing_in(side));
    let before = remember(&old.as_ref().map(|o| o.before.clone()).unwrap_or_default(), &now, silent, spare);
    let new = StandIn { ours: ours.into(), before };
    if old.as_ref() != Some(&new) {
        std::fs::write(side.file(), serde_json::to_vec_pretty(&new)?)?;
    }
    if now.iter().all(|n| n == ours) {
        return Ok(false);
    }
    set_default(ours)?;
    Ok(true)
}

/// Gives the default back. A choice made since then by him or another program stays.
pub fn step_back(side: Side) {
    let Some(s) = standing_in(side) else { return };
    let ours = |role: usize| defaults_now(side).is_ok_and(|n| n[role] == s.ours);
    for role in (0..3).filter(|r| ours(*r)) {
        let _ = set_default_role(&s.before[role], role);
        // That device may be unplugged by now. Any real one beats silence.
        if ours(role) {
            let real = if side == Side::Speaker { crate::engine::speakers() } else { crate::engine::mics() };
            let _ = real.into_iter().take_while(|_| ours(role)).map(|o| set_default_role(&o.id, role)).count();
        }
    }
    let _ = std::fs::remove_file(side.file());
}

pub fn step_back_both() {
    step_back(Side::Speaker);
    step_back(Side::Mic);
}

/// Windows is about to end us, guard included. After this nothing is left to put things back.
pub fn end_session() {
    ENDING.store(true, Ordering::Relaxed);
    let _ = std::thread::spawn(|| {
        let _ = wasapi::initialize_mta();
        step_back_both();
        restore_except(&|_| false);
    })
    .join();
}

/// Steam's cable hands raw samples across, so both ends need the same format or the pitch is wrong.
/// Returns true when the microphone end had to be changed.
pub fn match_formats(speaker: &str, mic: &str) -> windows_core::Result<bool> {
    const CLIENT: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
    let (s, m) = (HSTRING::from(speaker), HSTRING::from(mic));
    let null = std::ptr::null_mut::<c_void>();
    let (mut want, mut mix, mut now) = (null, null, null);
    unsafe {
        let c: IPolicyConfig = CoCreateInstance(&CLIENT, None, CLSCTX_ALL)?;
        c.get_device_format(PCWSTR(s.as_ptr()), 0, &mut want).ok()?;
        c.get_mix_format(PCWSTR(s.as_ptr()), &mut mix).ok()?;
        c.get_device_format(PCWSTR(m.as_ptr()), 0, &mut now).ok()?;
        // WAVEFORMATEX is 18 packed bytes: channels, rate and bits all have to agree.
        let head = |p: *mut c_void| std::slice::from_raw_parts(p as *const u8, 16);
        let differs = head(want) != head(now);
        let r = if differs { c.set_device_format(PCWSTR(m.as_ptr()), want, mix).ok() } else { Ok(()) };
        [want, mix, now].into_iter().for_each(|p| CoTaskMemFree(Some(p)));
        r.map(|_| differs)
    }
}

/// Writes a device's format back unchanged. Windows then cuts off everything that uses it, like its Sound window does.
pub fn kick(id: &str) -> windows_core::Result<()> {
    const CLIENT: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
    let id = HSTRING::from(id);
    let (mut now, mut mix) = (std::ptr::null_mut::<c_void>(), std::ptr::null_mut::<c_void>());
    unsafe {
        let c: IPolicyConfig = CoCreateInstance(&CLIENT, None, CLSCTX_ALL)?;
        c.get_device_format(PCWSTR(id.as_ptr()), 0, &mut now).ok()?;
        c.get_mix_format(PCWSTR(id.as_ptr()), &mut mix).ok()?;
        let r = c.set_device_format(PCWSTR(id.as_ptr()), now, mix).ok();
        [now, mix].into_iter().for_each(|p| CoTaskMemFree(Some(p)));
        r
    }
}

/// Is there an entry that starts us with Windows?
pub fn starts_with_windows() -> bool {
    use windows::Win32::System::Registry::*;
    let key = HSTRING::from(r"Software\Microsoft\Windows\CurrentVersion\Run");
    unsafe { RegGetValueW(HKEY_CURRENT_USER, &key, &HSTRING::from("Siphon"), RRF_RT_REG_SZ, None, None, None) }.is_ok()
}

pub fn volume_of(id: &str) -> windows_core::Result<IAudioEndpointVolume> {
    use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator};
    unsafe {
        let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        e.GetDevice(&HSTRING::from(id))?.Activate(CLSCTX_ALL, None)
    }
}

/// Puts the cable's microphone end at 0 dB. Steam's sits at +5.3 dB, which would clip.
pub fn neutral_volume(mic: &str) -> windows_core::Result<()> {
    unsafe { volume_of(mic)?.SetMasterVolumeLevel(0.0, std::ptr::null()) }
}

/// Console, multimedia, communications.
pub type Routes = [String; 3];

fn factory() -> windows_core::Result<IAudioPolicyConfigFactory> {
    unsafe { RoGetActivationFactory(&HSTRING::from("Windows.Media.Internal.AudioPolicyConfig")) }
}

/// Empty string = the app follows the Windows default.
pub fn get(pid: u32) -> windows_core::Result<Routes> {
    let f = factory()?;
    let mut out = Routes::default();
    for (role, slot) in out.iter_mut().enumerate() {
        let mut h: *mut c_void = std::ptr::null_mut();
        unsafe { f.get_persisted(pid, 0, role as i32, &mut h).ok()? };
        let s: HSTRING = unsafe { std::mem::transmute(h) };
        *slot = s.to_string_lossy();
    }
    Ok(out)
}

pub fn set(pid: u32, routes: &Routes) -> windows_core::Result<()> {
    let f = factory()?;
    for (role, dev) in routes.iter().enumerate() {
        let h = HSTRING::from(dev.as_str());
        unsafe { f.set_persisted(pid, 0, role as i32, std::mem::transmute_copy(&h)).ok()? };
    }
    Ok(())
}

const STORE: &str = r"Software\Microsoft\Multimedia\Audio\DefaultEndpoint";

/// Same as `set`, for an app that is not running. Edits where Windows remembers the choice.
pub fn set_closed(exe: &str, routes: &Routes) -> windows_core::Result<usize> {
    use windows::Win32::System::Registry::*;
    // Windows stores "\Device\HarddiskVolumeN\path", so compare without the drive.
    let tail = exe.get(2..).unwrap_or(exe).to_lowercase();
    let mut hit = 0;
    unsafe {
        let mut root = HKEY::default();
        RegOpenKeyExW(HKEY_CURRENT_USER, &HSTRING::from(STORE), None, KEY_READ, &mut root).ok()?;
        let mut names = Vec::new();
        loop {
            let mut buf = [0u16; 256];
            let mut n = buf.len() as u32;
            if RegEnumKeyExW(root, names.len() as u32, Some(windows_core::PWSTR(buf.as_mut_ptr())), &mut n, None, None, None, None).is_err() {
                break;
            }
            names.push(String::from_utf16_lossy(&buf[..n as usize]));
        }
        for name in names {
            let mut key = HKEY::default();
            if RegOpenKeyExW(root, &HSTRING::from(&name), None, KEY_READ | KEY_WRITE, &mut key).is_err() {
                continue;
            }
            let mut buf = [0u16; 1024];
            let mut n = (buf.len() * 2) as u32;
            let ok = RegGetValueW(key, None, None, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut n)).is_ok();
            let path = String::from_utf16_lossy(&buf[..(n as usize / 2).min(buf.len())]).to_lowercase();
            if ok && path.trim_end_matches('\0').ends_with(&tail) {
                for (role, dev) in routes.iter().enumerate() {
                    let v = HSTRING::from(format!("{role:03}_000"));
                    if dev.is_empty() {
                        let _ = RegDeleteValueW(key, &v);
                        let _ = RegDeleteValueW(key, &HSTRING::from(format!("{role:03}_000_p")));
                    } else {
                        let w: Vec<u8> = dev.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
                        RegSetValueExW(key, &v, None, REG_SZ, Some(&w)).ok()?;
                    }
                }
                hit += 1;
            }
            let _ = RegCloseKey(key);
        }
        let _ = RegCloseKey(root);
    }
    Ok(hit)
}

/// `{0.0.0.00000000}.{guid}` -> the long form the routing interface wants.
pub fn long_id(id: &str) -> String {
    format!(r"\\?\SWD#MMDEVAPI#{id}#{{e6327cad-dcec-4949-ae8a-991e976a79d2}}")
}

pub fn exe_path(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        let r = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, windows_core::PWSTR(buf.as_mut_ptr()), &mut n);
        let _ = CloseHandle(h);
        r.ok()?;
        Some(String::from_utf16_lossy(&buf[..n as usize]))
    }
}

pub fn wait_exit(pid: u32) {
    wait_ms(pid, INFINITE);
}

/// True when it is gone in time.
pub fn wait_exit_for(pid: u32, most: std::time::Duration) -> bool {
    wait_ms(pid, most.as_millis() as u32)
}

fn wait_ms(pid: u32, ms: u32) -> bool {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) else { return true };
        let gone = WaitForSingleObject(h as HANDLE, ms) == windows::Win32::Foundation::WAIT_OBJECT_0;
        let _ = CloseHandle(h);
        gone
    }
}

/// Ends a process the hard way.
pub fn end(pid: u32) {
    unsafe {
        if let Ok(h) = OpenProcess(PROCESS_TERMINATE, false, pid) {
            let _ = TerminateProcess(h, 1);
            let _ = CloseHandle(h);
        }
    }
}

/// Every running process started from this exe.
pub fn running(exe: &str) -> Vec<u32> {
    use windows::Win32::System::ProcessStatus::EnumProcesses;
    let mut ids = vec![0u32; 4096];
    let mut got = 0;
    if unsafe { EnumProcesses(ids.as_mut_ptr(), (ids.len() * 4) as u32, &mut got) }.is_err() {
        return Vec::new();
    }
    ids.truncate(got as usize / 4);
    ids.retain(|p| exe_path(*p).is_some_and(|e| e.eq_ignore_ascii_case(exe)));
    ids
}

// ---- journal: where each app played before we moved it ----

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct Moved {
    pub exe: String,
    pub before: Routes,
}

pub fn data_dir() -> PathBuf {
    let d = PathBuf::from(std::env::var("LOCALAPPDATA").unwrap_or_else(|_| ".".into())).join("siphon");
    let _ = std::fs::create_dir_all(&d);
    d
}

fn journal() -> PathBuf {
    data_dir().join("moved-apps.json")
}

pub fn journal_read() -> Vec<Moved> {
    std::fs::read(journal()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

pub fn journal_write(v: &[Moved]) -> std::io::Result<()> {
    if v.is_empty() {
        let _ = std::fs::remove_file(journal());
        return Ok(());
    }
    std::fs::write(journal(), serde_json::to_vec_pretty(v)?)
}

/// Puts back every moved app except those in `keep`. Returns how many are still waiting:
/// a closed app can only be put back once it runs again (Windows caches the choice).
pub fn restore_except(keep: &dyn Fn(&str) -> bool) -> usize {
    let j = journal_read();
    if j.is_empty() {
        return 0;
    }
    let before = j.len();
    let (mut left, mut waiting) = (Vec::new(), 0);
    for m in j {
        if keep(&m.exe) {
            left.push(m);
            continue;
        }
        let pids = running(&m.exe);
        let done = !pids.is_empty() && pids.iter().filter(|p| set(**p, &m.before).is_ok()).count() > 0;
        if !done {
            // Covers the case where the PC restarts before the app does.
            let _ = set_closed(&m.exe, &m.before);
            waiting += 1;
            left.push(m);
        }
    }
    if left.len() != before {
        let _ = journal_write(&left);
    }
    waiting
}

/// Held by the real app, so a leftover guard knows to stand down.
pub struct MainLock(HANDLE);

// The project's first name. Kept, so copies of any age never run together.
const LOCK: windows_core::PCWSTR = windows_core::w!("sonar-clone-main");

pub fn lock_main() -> Option<MainLock> {
    unsafe {
        let h = CreateMutexW(None, false, LOCK).ok()?;
        if windows::Win32::Foundation::GetLastError() == windows::Win32::Foundation::ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(h);
            return None;
        }
        Some(MainLock(h))
    }
}

impl Drop for MainLock {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Runs in a second copy of the exe: waits for the app to end, then puts the default speaker, the default mic and every app back.
pub fn guard(pid: u32) {
    wait_exit(pid);
    loop {
        if let Ok(h) = unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, LOCK) } {
            let _ = unsafe { CloseHandle(h) };
            return; // a new instance took over
        }
        step_back_both();
        if restore_except(&|_| false) == 0 {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(1200));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembers_his_speaker_and_never_a_silent_one() {
        let r = |a: &str, b: &str, c: &str| [a.to_string(), b.to_string(), c.to_string()];
        let silent = ["game".to_string(), "parked".to_string()];
        let go = |before: &Routes, now: &Routes| remember(before, now, &silent, "spare");
        assert_eq!(go(&r("", "", ""), &r("ear", "ear", "desk")), r("ear", "ear", "desk"));
        // Already ours, after a restart: what was remembered stays.
        assert_eq!(go(&r("ear", "ear", "desk"), &r("game", "game", "game")), r("ear", "ear", "desk"));
        // He picked another one in Windows while we ran.
        assert_eq!(go(&r("ear", "ear", "ear"), &r("desk", "game", "game")), r("desk", "ear", "ear"));
        assert_eq!(go(&r("", "parked", ""), &r("game", "parked", "game")), r("spare", "spare", "spare"));
    }
}
