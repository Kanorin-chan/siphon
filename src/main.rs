#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod cancel;
mod check;
mod denoise;
mod dsp;
mod echo;
mod engine;
mod games;
mod mic;
mod model;
mod policy;
mod probe;
mod tray;
mod ui;
mod update;

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    // The window needs its own COM mode on this thread; everything else wants MTA.
    if !matches!(a.first().map(String::as_str), None | Some("shot") | Some("--tray")) {
        let _ = wasapi::initialize_mta();
    }
    let s = |i: usize| a.get(i).map(String::as_str).unwrap_or("");
    let f = |i: usize, d: f32| a.get(i).and_then(|v| v.parse().ok()).unwrap_or(d);
    let r = match s(0) {
        "devices" => probe::devices(),
        "guard" => {
            policy::guard(s(1).parse().unwrap_or(0));
            Ok(())
        }
        "tone" => probe::play(s(1), f(2, 3.0), f(3, 440.0), f(4, 0.1), s(5) == "click"),
        "ours" => probe::ours(s(1), f(2, 7.0), f(3, 0.05)),
        "split" => probe::split(s(1), f(2, 0.05)),
        "outdelay" => probe::out_delay(s(1), f(2, 0.05)),
        "crash" => probe::crash(),
        "clean" => probe::clean(s(1), f(2, 30.0), f(3, 0.02)),
        "direct" => probe::direct(s(1), f(2, 10.0) as u32),
        "small" => probe::small(s(1)),
        "moves" => probe::moves(f(1, 10.0) as u32),
        "noise" => probe::noise(s(1), s(2)),
        "listeners" => probe::listeners(),
        "through" => probe::through(s(1), s(2), s(3), s(4)),
        "sweep" => probe::sweep(s(1), s(2), f(3, 0.03), s(4), f(5, 0.0)),
        "oursweep" => probe::oursweep(f(1, 0.0) as usize, f(2, 0.0) as usize, s(3), s(4)),
        "clicker" => probe::clicker(s(1), f(2, 10.0), f(3, 0.2), s(4)),
        "air" => probe::air(s(1), s(2), f(3, 0.2), s(4)),
        "talk" => probe::talk(s(1), f(2, 30.0), s(3)),
        "chain" => probe::chain(&a[1..].iter().map(String::as_str).collect::<Vec<_>>()),
        "loud" => probe::loud(s(1)),
        "ear" => probe::ear(f(1, 0.0) as u32, s(2), f(3, 60.0), s(4)),
        "clock" => probe::clock(s(1), f(2, 50.0)),
        "slip" => probe::slip(f(1, 0.0) as u32, s(2), f(3, 90.0)),
        "late" => probe::late(s(1), f(2, 20.0), f(3, 1.0) as i64, s(4)),
        "pump" => probe::pump(f(1, 0.0) as u32, f(2, 20.0), &a[3..].iter().map(String::as_str).collect::<Vec<_>>()),
        "lanes" => probe::lanes(s(1), &a[2..].iter().map(String::as_str).collect::<Vec<_>>()),
        "defaults" => probe::defaults(s(1), s(2)),
        "standmic" => probe::standmic(s(1), s(2), s(3) == "leave"),
        "games" => probe::games(),
        "micfile" => probe::micfile(s(1), s(2), [f(3, 0.0), f(4, 0.0), f(5, 0.0), f(7, 0.0)], s(6), s(8), f(9, 0.0)),
        "room" => probe::room(s(1), s(2), f(3, 20.0), s(4)),
        "tape" => probe::tape(s(1), s(2)),
        "live" => probe::live(s(1)),
        "say" => probe::say(s(1), s(2)),
        "reopen" => probe::reopen(s(1)),
        "kick" => probe::kick(s(1)),
        "soak2" => probe::soak2(s(1), s(2), f(3, 1.0), f(4, 1.0) as u32),
        "soak" => probe::soak(s(1), f(2, 1.0), f(3, 1.0) as u32),
        "leak" => probe::leak(s(1), s(2), f(3, 20.0)),
        "gate" => probe::gate(s(1), f(2, 6.0), f(3, 0.0), s(4), s(5)),
        "cable" => probe::cable(s(1), f(2, 8.0)),
        "switch" => probe::switch(s(1), s(2), f(3, 10.0) as u32, f(4, 0.004)),
        "captest" => probe::captest(s(1)),
        "delay" => probe::delay(s(1), s(2), f(3, 6.0), f(4, 0.05)),
        "routes" => probe::routes(s(1).parse().unwrap_or(0)),
        "shot" => window(Some((s(1).into(), s(2).into())), false, s(3)),
        "install" => install(),
        "after-update" => {
            update::after(s(1).parse().unwrap_or(0), s(2).as_ref());
            Ok(())
        }
        #[cfg(debug_assertions)]
        "update-try" => update::try_out(s(1)),
        #[cfg(debug_assertions)]
        "newkey" => update::new_key(s(1)),
        #[cfg(debug_assertions)]
        "sign" => update::sign(s(1), s(2), s(3), s(4)),
        "ico" => std::fs::write(s(1), tray::ico_file()).map_err(Into::into),
        "--tray" => window(None, true, ""),
        _ => window(None, false, ""),
    };
    if let Err(e) = r {
        eprintln!("ERROR {e}");
        std::process::exit(1);
    }
}

/// Copies this exe to its own folder, so rebuilds never touch the running one, and starts it with Windows.
fn install() -> Result<(), Box<dyn std::error::Error>> {
    let dir = policy::data_dir().join("app");
    std::fs::create_dir_all(&dir)?;
    let to = dir.join("siphon.exe");
    // A running exe can be renamed, not overwritten.
    if to.exists() {
        let old = dir.join("siphon.old.exe");
        let _ = std::fs::remove_file(&old);
        update::rename(&to, &old)?;
    }
    std::fs::copy(std::env::current_exe()?, &to)?;
    let run = format!("\"{}\" --tray", to.display());
    let ok = std::process::Command::new("reg")
        .args(["add", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run", "/v", "Siphon", "/t", "REG_SZ", "/d", &run, "/f"])
        .status()?;
    println!("installed to {}, starts with Windows: {}", to.display(), ok.success());
    Ok(())
}

/// `size` is for screenshots only, like "1000x600".
fn window(shot: Option<(String, String)>, hidden: bool, size: &str) -> Result<(), Box<dyn std::error::Error>> {
    // Two copies would fight over the same apps: show the one that runs instead.
    // Plain screenshots use a demo engine, so those may run next to it.
    let demo = shot.as_ref().is_some_and(|s| !matches!(s.0.as_str(), "drag" | "lowlat"));
    let _lock = if demo { None } else { policy::lock_main() };
    if _lock.is_none() && !demo {
        tray::show_running();
        return Ok(());
    }
    // Screenshots use the standard size unless told otherwise, so they can be compared.
    let mut saved = if shot.is_some() { model::WindowCfg::default() } else { model::WindowCfg::load() };
    if let Some((w, h)) = size.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))) {
        saved.size = [w, h];
    }
    let icon = eframe::egui::IconData { rgba: tray::icon_pixels(64), width: 64, height: 64 };
    let view = eframe::egui::ViewportBuilder::default().with_title(if demo { "Siphon demo" } else { tray::TITLE }).with_visible(!hidden).with_icon(icon);
    let opt = eframe::NativeOptions {
        viewport: view.with_inner_size(saved.size).with_min_inner_size(model::WindowCfg::MIN),
        ..Default::default()
    };
    eframe::run_native("Siphon", opt, Box::new(|cc| Ok(Box::new(ui::Window::new(cc, shot, hidden, demo)))))?;
    Ok(())
}
