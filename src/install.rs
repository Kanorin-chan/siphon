//! A download is only a download: this puts Siphon in its own folder, updates the one that is there, and takes it off
//! the PC again. Everything is for this user only, so Windows never asks for admin rights.
use crate::{policy, tray, update};
use std::path::{Path, PathBuf};
use std::time::Duration;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{HSTRING, Interface, PCWSTR, w};

/// Test builds must not touch the entries of the real one.
const NAME: &str = if cfg!(debug_assertions) { "Siphon test" } else { "Siphon" };
const RUN: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const NO_WINDOW: u32 = 0x0800_0000;

type Version = [u32; 3];
type Res<T> = Result<T, String>;

/// Where Siphon lives once it is installed.
pub fn home() -> PathBuf {
    policy::data_dir().join("app").join("siphon.exe")
}

/// What a fresh start finds.
#[derive(Debug, PartialEq)]
enum Meet {
    /// This is the installed one.
    Home,
    /// He said before that this copy stays where it is.
    Stays,
    Nothing,
    Older(Version),
    Same,
    Newer(Version),
}

fn meet(me: &str, home: &str, stays: &str, mine: Version, there: Option<Version>) -> Meet {
    match there {
        _ if me.eq_ignore_ascii_case(home) => Meet::Home,
        _ if me.eq_ignore_ascii_case(stays) => Meet::Stays,
        None => Meet::Nothing,
        Some(v) if v < mine => Meet::Older(v),
        Some(v) if v > mine => Meet::Newer(v),
        Some(_) => Meet::Same,
    }
}

/// The version Windows shows in a file's properties. `None` when there is no such file.
fn version_of(exe: &Path) -> Option<Version> {
    use windows::Win32::Storage::FileSystem::*;
    if !exe.exists() {
        return None;
    }
    let name = HSTRING::from(exe);
    let read = || unsafe {
        let n = GetFileVersionInfoSizeW(&name, None);
        let mut b = vec![0u8; n as usize];
        GetFileVersionInfoW(&name, None, n, b.as_mut_ptr().cast()).ok()?;
        let (mut at, mut len) = (std::ptr::null_mut(), 0);
        if !VerQueryValueW(b.as_ptr().cast(), w!("\\"), &mut at, &mut len).as_bool() || (len as usize) < size_of::<VS_FIXEDFILEINFO>() {
            return None;
        }
        let v = (at as *const VS_FIXEDFILEINFO).read_unaligned();
        Some([v.dwFileVersionMS >> 16, v.dwFileVersionMS & 0xffff, v.dwFileVersionLS >> 16])
    };
    // A file that says nothing is broken, so anything is newer.
    Some(read().unwrap_or_default())
}

fn say(v: Version) -> String {
    format!("{}.{}.{}", v[0], v[1], v[2])
}

fn stays_file() -> PathBuf {
    policy::data_dir().join("stays.txt")
}

fn ask(text: &str, buttons: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    // So the whole way can be tried without somebody clicking.
    #[cfg(debug_assertions)]
    if let Ok(a) = std::env::var("SIPHON_ANSWER") {
        println!("asked: {}", text.lines().next().unwrap_or_default());
        return if a == "yes" { IDYES } else if a == "no" { IDNO } else { IDCANCEL };
    }
    // Not just "Siphon": the window is found by that title.
    unsafe { MessageBoxW(None, &HSTRING::from(text), w!("Siphon setup"), buttons | MB_SETFOREGROUND | MB_TOPMOST) }
}

/// Before the window opens. True when this copy has done its work and should end.
pub fn at_start(by_him: bool) -> bool {
    // A build in the project folder is no download.
    if cfg!(debug_assertions) && std::env::var_os("SIPHON_ANSWER").is_none() {
        return false;
    }
    let Ok(me) = std::env::current_exe() else { return false };
    let (home, mine) = (home(), update::numbers(update::VERSION).unwrap_or_default());
    let stays = std::fs::read_to_string(stays_file()).unwrap_or_default();
    let found = meet(&me.to_string_lossy(), &home.to_string_lossy(), &stays, mine, version_of(&home));
    if found == Meet::Home {
        sign_in(&home);
        // In a test, his real one keeps the screen.
        return cfg!(debug_assertions);
    }
    if !by_him {
        return false;
    }
    let (first, text) = match found {
        Meet::Home | Meet::Stays => return false,
        Meet::Same => return open(&home),
        Meet::Newer(v) => {
            ask(&format!("You already have Siphon {}, which is newer than this download ({}).\n\nIt opens now. You can delete this file.", say(v), say(mine)), MB_OK | MB_ICONINFORMATION);
            return open(&home);
        }
        Meet::Nothing => (true, "Install Siphon?\n\nIt gets its own folder and a Start menu entry, and starts with Windows. Then you can delete this download.\n\nNo: only run it from here.".to_string()),
        Meet::Older(v) => (false, format!("Update Siphon from {} to {}?\n\nYour settings stay. Your sound stops for a few seconds. Then you can delete this download.\n\nNo: open the one you have.", say(v), say(mine))),
    };
    match (ask(&text, MB_YESNOCANCEL | MB_ICONQUESTION), first) {
        (IDYES, _) => {
            match put(&me, &home, first) {
                // Starts it, and goes back to the one before if it does not run.
                Ok(()) => update::after(0, &home),
                Err(e) => _ = ask(&e, MB_OK | MB_ICONWARNING),
            }
            true
        }
        (IDNO, true) => {
            let _ = std::fs::write(stays_file(), &*me.to_string_lossy());
            false
        }
        (IDNO, false) => open(&home),
        _ => true,
    }
}

/// Opens the installed one, or brings its window to the front when it runs. Always true: we are done.
fn open(home: &Path) -> bool {
    let _ = std::process::Command::new(home).spawn();
    true
}

/// `siphon install`: the same without a question and without starting it.
pub fn quietly() -> Res<()> {
    let (me, home) = (std::env::current_exe().map_err(|e| e.to_string())?, home());
    if me.to_string_lossy().eq_ignore_ascii_case(&home.to_string_lossy()) {
        sign_in(&home);
        return start_with_windows(&home);
    }
    put(&me, &home, true)
}

fn put(me: &Path, home: &Path, first: bool) -> Res<()> {
    let wrong = |e: std::io::Error| format!("Siphon can't be installed: {e}");
    std::fs::create_dir_all(home.parent().ok_or("no folder")?).map_err(wrong)?;
    // Read and written, not copied: a copy keeps the mark of a download, and Windows would ask again at every start.
    let new = home.with_extension("new.exe");
    std::fs::read(me).and_then(|b| std::fs::write(&new, b)).map_err(wrong)?;
    quit_running();
    if home.exists() { update::swap(home, &new)? } else { update::rename(&new, home).map_err(wrong)? }
    sign_in(home);
    if first {
        start_with_windows(home)?;
    }
    Ok(())
}

/// Ends the Siphon that runs, wherever it was started, and waits until the sound is back with Windows.
fn quit_running() {
    #[cfg(debug_assertions)]
    if std::env::var_os("SIPHON_ANSWER").is_some() {
        return;
    }
    let Some(pid) = tray::ask_to_quit() else { return };
    // Before 0.1.2 nobody listens to that. Then its crash helper puts the sound back.
    if !policy::wait_exit_for(pid, Duration::from_secs(6)) {
        policy::end(pid);
        policy::wait_exit_for(pid, Duration::from_secs(3));
    }
    for _ in 0..50 {
        if policy::standing_in(policy::Side::Speaker).is_none() && policy::standing_in(policy::Side::Mic).is_none() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

// ---------------------------------------------------------------- what Windows knows about us

fn entry() -> HSTRING {
    HSTRING::from(format!(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{NAME}"))
}

fn write_text(key: &HSTRING, name: &str, v: &str) -> windows_core::Result<()> {
    let b: Vec<u16> = v.encode_utf16().chain([0]).collect();
    unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, key, &HSTRING::from(name), REG_SZ.0, Some(b.as_ptr().cast()), b.len() as u32 * 2).ok() }
}

fn write_number(key: &HSTRING, name: &str, v: u32) -> windows_core::Result<()> {
    unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, key, &HSTRING::from(name), REG_DWORD.0, Some((&raw const v).cast()), 4).ok() }
}

fn read_text(key: &HSTRING, name: &str) -> Option<String> {
    let (mut b, mut n) = ([0u16; 512], 1024u32);
    unsafe { RegGetValueW(HKEY_CURRENT_USER, key, &HSTRING::from(name), RRF_RT_REG_SZ, None, Some(b.as_mut_ptr().cast()), Some(&mut n)).ok().ok()? };
    Some(String::from_utf16_lossy(&b[..(n as usize / 2).saturating_sub(1)]))
}

/// The line in Windows' list of apps, and the Start menu. Only when something is new, so what he removed stays removed.
fn sign_in(home: &Path) {
    let (key, there) = (entry(), home.to_string_lossy().to_string());
    let known = read_text(&key, "DisplayVersion");
    if known.as_deref() == Some(update::VERSION) {
        return;
    }
    let folder = home.parent().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
    let texts = [
        ("DisplayName", NAME.to_string()),
        ("DisplayVersion", update::VERSION.to_string()),
        ("Publisher", "Kanorin".to_string()),
        ("DisplayIcon", there.clone()),
        ("InstallLocation", folder),
        ("UninstallString", format!("\"{there}\" uninstall")),
        ("URLInfoAbout", update::HOME.to_string()),
    ];
    let size = std::fs::metadata(home).map_or(0, |m| (m.len() / 1024) as u32);
    let _ = texts.iter().try_for_each(|(n, v)| write_text(&key, n, v));
    let _ = [("NoModify", 1), ("NoRepair", 1), ("EstimatedSize", size)].iter().try_for_each(|(n, v)| write_number(&key, n, *v));
    if known.is_none() {
        let _ = shortcut(home);
    }
}

fn start_with_windows(home: &Path) -> Res<()> {
    let v = format!("\"{}\" --tray", home.display());
    write_text(&unsafe { RUN.to_hstring() }, NAME, &v).map_err(|e| format!("Siphon is installed, but can't start with Windows: {e}"))
}

fn shortcut_file() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("APPDATA")?).join(r"Microsoft\Windows\Start Menu\Programs").join(format!("{NAME}.lnk")))
}

fn shortcut(home: &Path) -> windows_core::Result<()> {
    let (Some(file), home) = (shortcut_file(), home.to_path_buf()) else { return Ok(()) };
    // Own thread: the window needs its own COM mode on the main one.
    let make = move || unsafe {
        use windows::Win32::System::Com::*;
        use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let l: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_ALL)?;
        l.SetPath(&HSTRING::from(home.as_path()))?;
        l.SetDescription(w!("Audio mixer, EQ and clean mic"))?;
        l.cast::<IPersistFile>()?.Save(&HSTRING::from(file.as_path()), true)
    };
    std::thread::spawn(make).join().unwrap_or(Ok(()))
}

// ---------------------------------------------------------------- and off again

/// Windows' list of apps starts this.
pub fn remove() -> Res<()> {
    let home = home();
    let folder = policy::data_dir();
    if ask(&format!("Remove Siphon from this PC?\n\nYour speaker, microphone and apps go back to Windows.\nYour settings and presets stay in {}", folder.display()), MB_YESNO | MB_ICONQUESTION) != IDYES {
        return Ok(());
    }
    quit_running();
    policy::step_back_both();
    policy::restore_except(&|_| false);
    unsafe {
        let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, &HSTRING::from(NAME));
        let _ = RegDeleteKeyW(HKEY_CURRENT_USER, &entry());
    }
    if let Some(f) = shortcut_file() {
        let _ = std::fs::remove_file(f);
    }
    let _ = std::fs::remove_file(stays_file());
    // A crash helper can still wait for an app to open again. What it waits for is written down already.
    let me = std::process::id();
    policy::running(&home.to_string_lossy()).into_iter().filter(|p| *p != me).for_each(policy::end);
    forget_files(&home)
}

/// A program can't delete its own file while it runs, so a small command does that a moment later. Only our own
/// files by name, and the folder only when nothing else is in it.
fn forget_files(home: &Path) -> Res<()> {
    use std::os::windows::process::CommandExt;
    let files = [home.to_path_buf(), home.with_extension("old.exe"), home.with_extension("new.exe")];
    let mut c = std::process::Command::new("cmd.exe");
    // The names travel as variables: whatever is in a user name, cmd does not read it as a command.
    for (i, f) in files.iter().enumerate() {
        c.env(format!("SIPHON_F{i}"), f);
    }
    c.env("SIPHON_DIR", home.parent().ok_or("no folder")?);
    c.raw_arg(r#"/d /c "ping -n 3 127.0.0.1 >nul & del /q "%SIPHON_F0%" "%SIPHON_F1%" "%SIPHON_F2%" & rmdir "%SIPHON_DIR%"""#);
    c.current_dir(std::env::temp_dir()).creation_flags(NO_WINDOW).spawn().map(|_| ()).map_err(|e| format!("Siphon's files are still there: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_download_knows_what_to_do() {
        let go = |me: &str, stays: &str, there| meet(me, r"C:\me\app\siphon.exe", stays, [0, 1, 2], there);
        let dl = r"C:\me\Downloads\siphon (1).exe";
        assert_eq!(go(r"c:\ME\app\Siphon.exe", "", Some([0, 1, 2])), Meet::Home);
        assert_eq!(go(dl, "", None), Meet::Nothing);
        assert_eq!(go(dl, dl, None), Meet::Stays);
        assert_eq!(go(dl, r"C:\elsewhere\siphon.exe", Some([0, 1, 1])), Meet::Older([0, 1, 1]));
        assert_eq!(go(dl, "", Some([0, 1, 2])), Meet::Same);
        // 10 is more than 2, also as text.
        assert_eq!(go(dl, "", Some([0, 1, 10])), Meet::Newer([0, 1, 10]));
    }
}
