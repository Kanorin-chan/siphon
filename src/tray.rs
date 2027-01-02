//! The icon by the clock. Own thread and message loop, so it works while the window is hidden.
use std::sync::{Arc, Mutex, mpsc};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{HSTRING, PCWSTR, w};

use crate::ui::{GLOW, PINK, WHEAT, WHITE};

pub const TITLE: &str = "Siphon";

pub enum Cmd {
    Show,
    Output(usize),
    Quit,
}

/// What the menu shows. The window keeps it up to date.
#[derive(Default)]
pub struct State {
    pub names: [String; 2],
    pub active: usize,
}

const CLICKED: u32 = WM_APP + 1;
/// A second copy was started and wants this one's window instead.
const SHOW: u32 = WM_APP + 2;
/// A newer copy wants to take our place.
const LEAVE: u32 = WM_APP + 3;
const CLASS: PCWSTR = w!("siphon-tray");
const OPEN: usize = 1;
const QUIT: usize = 2;
const OUTPUT: usize = 10;

struct Ctx {
    tx: mpsc::Sender<Cmd>,
    wake: Box<dyn Fn()>,
    state: Arc<Mutex<State>>,
}

thread_local! {
    static CTX: std::cell::RefCell<Option<Ctx>> = const { std::cell::RefCell::new(None) };
}

fn send(cmd: Cmd) {
    CTX.with(|c| {
        if let Some(c) = c.borrow().as_ref() {
            let _ = c.tx.send(cmd);
            (c.wake)();
        }
    });
}

/// Shows the main window and brings it to the front. Works from any thread or process.
pub fn show_window() -> bool {
    unsafe {
        let Ok(h) = FindWindowW(None, &HSTRING::from(TITLE)) else { return false };
        let _ = ShowWindow(h, if IsIconic(h).as_bool() { SW_RESTORE } else { SW_SHOW });
        let _ = SetForegroundWindow(h);
        true
    }
}

/// Asks the copy that is already running to show its window. Waits a little in case that one is still starting.
pub fn show_running() -> bool {
    for _ in 0..50 {
        unsafe {
            if let Ok(h) = FindWindowW(CLASS, None) {
                let mut pid = 0;
                GetWindowThreadProcessId(h, Some(&mut pid));
                // Windows only lets the program he just clicked come to the front, so hand that on.
                let _ = AllowSetForegroundWindow(pid);
                return PostMessageW(Some(h), SHOW, WPARAM(0), LPARAM(0)).is_ok();
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    false
}

/// Asks the copy that runs to quit, like its menu does. Gives its process id, or `None` when none runs.
pub fn ask_to_quit() -> Option<u32> {
    unsafe {
        let h = FindWindowW(CLASS, None).ok()?;
        let mut pid = 0;
        GetWindowThreadProcessId(h, Some(&mut pid));
        let _ = PostMessageW(Some(h), LEAVE, WPARAM(0), LPARAM(0));
        (pid != 0).then_some(pid)
    }
}

pub fn hide_window() {
    unsafe {
        if let Ok(h) = FindWindowW(None, &HSTRING::from(TITLE)) {
            let _ = ShowWindow(h, SW_HIDE);
        }
    }
}

fn menu(hwnd: HWND) {
    let (names, active) = CTX.with(|c| {
        let c = c.borrow();
        let s = c.as_ref().unwrap().state.lock().unwrap();
        (s.names.clone(), s.active)
    });
    unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        let _ = AppendMenuW(m, MF_STRING, OPEN, w!("Open"));
        let _ = AppendMenuW(m, MF_SEPARATOR, 0, None);
        for (i, label) in ["Earphone", "Speaker"].iter().enumerate() {
            let text = HSTRING::from(format!("{label}\t{}", names[i]));
            let flags = if i == active { MF_STRING | MF_CHECKED } else { MF_STRING };
            let _ = AppendMenuW(m, flags, OUTPUT + i, PCWSTR(text.as_ptr()));
        }
        let _ = AppendMenuW(m, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(m, MF_STRING, QUIT, w!("Quit (sound goes back to Windows)"));
        let mut at = POINT::default();
        let _ = GetCursorPos(&mut at);
        // Without this the menu does not close when clicking elsewhere.
        let _ = SetForegroundWindow(hwnd);
        let picked = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, at.x, at.y, None, hwnd, None).0 as usize;
        let _ = DestroyMenu(m);
        match picked {
            OPEN => send(Cmd::Show),
            QUIT => send(Cmd::Quit),
            n if n >= OUTPUT => send(Cmd::Output(n - OUTPUT)),
            _ => {}
        }
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_ENDSESSION && wp.0 != 0 {
        crate::policy::end_session();
        return LRESULT(0);
    }
    if msg == SHOW {
        send(Cmd::Show);
        return LRESULT(0);
    }
    if msg == LEAVE {
        send(Cmd::Quit);
        return LRESULT(0);
    }
    if msg == CLICKED {
        match lp.0 as u32 {
            WM_LBUTTONUP => send(Cmd::Show),
            WM_RBUTTONUP | WM_CONTEXTMENU => menu(hwnd),
            _ => {}
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// The mark, in a box of 1 x 1: a siphon, a tube that lifts a drop over and lets it out lower down.
/// The window draws it too, so it lives in one place.
pub const TUBE: f32 = 0.2;
pub const DROP: [f32; 2] = [0.16, 0.84];

pub fn tube() -> Vec<[f32; 2]> {
    let bend = (0..=16).map(|i| {
        let (s, c) = (i as f32 / 16.0 * std::f32::consts::PI).sin_cos();
        [0.5 - 0.34 * c, 0.44 - 0.34 * s]
    });
    std::iter::once([0.16, 0.52]).chain(bend).chain([[0.84, 0.9]]).collect()
}

/// The mark on a dark green tile, `n` pixels wide, as RGBA. Drawn at the size it is shown, so it stays sharp.
pub fn icon_pixels(n: usize) -> Vec<u8> {
    let px = 1.0 / n as f32;
    // How much of a pixel is covered, from its distance to the edge.
    let cover = |d: f32| (0.5 - d / px).clamp(0.0, 1.0);
    // The tile keeps a margin around the mark.
    let inset = |v: f32| (v - 0.5) / 0.7 + 0.5;
    let tube = tube();
    let to_tube = |x: f32, y: f32| {
        let near = tube.windows(2).map(|w| {
            let ([ax, ay], [bx, by]) = (w[0], w[1]);
            let (dx, dy) = (bx - ax, by - ay);
            let t = (((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
            (x - ax - t * dx).hypot(y - ay - t * dy)
        });
        near.fold(f32::MAX, f32::min)
    };
    let mut out = Vec::with_capacity(n * n * 4);
    for i in 0..n * n {
        let (x, y) = (((i % n) as f32 + 0.5) * px, ((i / n) as f32 + 0.5) * px);
        let edge = |v: f32| ((v - 0.5).abs() - 0.28).max(0.0);
        let tile = cover(edge(x).hypot(edge(y)) - 0.22);
        let (mx, my) = (inset(x), inset(y));
        let liquid = WHEAT.lerp_to_gamma(PINK, mx.clamp(0.0, 1.0));
        let drop = (mx - DROP[0]).hypot(my - DROP[1]) - TUBE * 0.6;
        let col = GLOW.lerp_to_gamma(liquid, cover((to_tube(mx, my) - TUBE / 2.0) * 0.7)).lerp_to_gamma(WHITE, cover(drop * 0.7));
        out.extend([col.r(), col.g(), col.b(), (tile * 255.0) as u8]);
    }
    out
}

/// The mark as an .ico file. `build.rs` puts it in the exe, because a pinned taskbar button shows the exe's icon, not the window's.
pub fn ico_file() -> Vec<u8> {
    let images: Vec<(usize, Vec<u8>)> = [16, 20, 24, 32, 40, 48, 64, 256].into_iter().map(|n| (n, ico_image(n))).collect();
    let mut out = vec![0, 0, 1, 0, images.len() as u8, 0];
    let mut at = 6 + 16 * images.len();
    for (n, image) in &images {
        // 256 is written as 0.
        out.extend([*n as u8, *n as u8, 0, 0, 1, 0, 32, 0]);
        out.extend((image.len() as u32).to_le_bytes());
        out.extend((at as u32).to_le_bytes());
        at += image.len();
    }
    out.extend(images.into_iter().flat_map(|(_, image)| image));
    out
}

/// One size of it: a bitmap header, the rows from bottom to top, and an empty mask (the alpha does that job).
fn ico_image(n: usize) -> Vec<u8> {
    let mut out = Vec::new();
    // The height counts the mask too.
    for v in [40, n as u32, 2 * n as u32, 1 | 32 << 16, 0, 0, 0, 0, 0, 0] {
        out.extend(v.to_le_bytes());
    }
    for row in icon_pixels(n).chunks(n * 4).rev() {
        out.extend(row.chunks(4).flat_map(|c| [c[2], c[1], c[0], c[3]]));
    }
    out.resize(out.len() + n.div_ceil(32) * 4 * n, 0);
    out
}

fn icon() -> windows_core::Result<HICON> {
    // Windows wants 16 px here, more when the screen is scaled.
    let n = unsafe { GetSystemMetrics(SM_CXSMICON) }.max(16);
    let px: Vec<u32> = icon_pixels(n as usize).chunks(4).map(|c| u32::from_be_bytes([c[3], c[0], c[1], c[2]])).collect();
    unsafe {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: n,
                biHeight: -n,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let color = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
        std::ptr::copy_nonoverlapping(px.as_ptr(), bits.cast(), px.len());
        let mask = CreateBitmap(n, n, 1, 1, None);
        let icon = CreateIconIndirect(&ICONINFO { fIcon: true.into(), hbmMask: mask, hbmColor: color, ..Default::default() });
        let _ = DeleteObject(color.into());
        let _ = DeleteObject(mask.into());
        icon
    }
}

/// Starts the icon. `wake` is called after every command, so a hidden window still reacts.
pub fn start(tx: mpsc::Sender<Cmd>, wake: Box<dyn Fn() + Send>, state: Arc<Mutex<State>>) {
    std::thread::spawn(move || unsafe {
        CTX.with(|c| *c.borrow_mut() = Some(Ctx { tx, wake, state }));
        let wc = WNDCLASSW { lpfnWndProc: Some(proc), lpszClassName: CLASS, ..Default::default() };
        RegisterClassW(&wc);
        // Never shown. Not a message-only window: those are not told when Windows shuts down.
        let Ok(hwnd) = CreateWindowExW(Default::default(), CLASS, w!(""), Default::default(), 0, 0, 0, 0, None, None, None, None) else { return };
        let mut tip = [0u16; 128];
        for (d, s) in tip.iter_mut().zip(TITLE.encode_utf16()) {
            *d = s;
        }
        let mut nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: CLICKED,
            hIcon: icon().unwrap_or_default(),
            szTip: tip,
            ..Default::default()
        };
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        nid.uFlags = NOTIFY_ICON_DATA_FLAGS(0);
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn exe_icon_is_the_mark() {
        assert!(super::ico_file() == include_bytes!("../assets/siphon.ico"), "run: siphon ico assets/siphon.ico");
    }
}
