//! Command-line tests for development. Not used by the app.
use std::{process::Command, thread, time::Duration};
use wasapi::*;
use windows::Win32::Media::Audio::ISimpleAudioVolume;
use windows::core::Interface;

type Res<T> = Result<T, Box<dyn std::error::Error>>;

pub fn fmt48() -> WaveFormat {
    WaveFormat::new(32, 32, SampleType::Float, 48000, 2, None)
}

pub fn find(name: &str, dir: Direction) -> Res<Device> {
    let col = DeviceEnumerator::new()?.get_device_collection(dir)?;
    for i in 0..col.get_nbr_devices()? {
        let d = col.get_device_at_index(i)?;
        if d.get_friendlyname()?.contains(name) {
            return Ok(d);
        }
    }
    Err(format!("no device matching '{name}'").into())
}

/// Plays a sine, or short clicks every 500 ms when `click` is set.
pub fn play(dev: &str, secs: f32, freq: f32, amp: f32, click: bool) -> Res<()> {
    let mut c = match dev {
        "default" => AudioClient::new_default_device_client(Direction::Render)?,
        _ => find(dev, Direction::Render)?.get_iaudioclient()?,
    };
    let mode = StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: 0 };
    c.initialize_client(&fmt48(), Direction::Render, mode, None)?;
    let ev = c.set_get_eventhandle()?;
    let r = c.get_audiorenderclient()?;
    c.start_stream()?;
    let (mut n, total) = (0usize, (secs * 48000.0) as usize);
    while n < total {
        let k = c.get_available_space_in_frames()? as usize;
        let mut buf = Vec::with_capacity(k * 8);
        for _ in 0..k {
            let on = !click || (n % 24000 >= 12000 && n % 24000 < 12240);
            let s = if on { (n as f32 * freq * std::f32::consts::TAU / 48000.0).sin() * amp } else { 0.0 };
            buf.extend_from_slice(&s.to_le_bytes());
            buf.extend_from_slice(&s.to_le_bytes());
            n += 1;
        }
        r.write_to_device(&buf, None)?;
        let _ = ev.wait_for_event(500);
    }
    c.stop_stream()?;
    Ok(())
}

/// (time in 100 ns units, left sample) for `secs`, from an initialised capture client.
fn record(mut c: AudioClient, secs: f32) -> Res<Vec<(f64, f32)>> {
    let mode = StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: 0 };
    c.initialize_client(&fmt48(), Direction::Capture, mode, None)?;
    let ev = c.set_get_eventhandle()?;
    let cap = c.get_audiocaptureclient()?;
    c.start_stream()?;
    let mut out = Vec::new();
    let mut buf = vec![0u8; 48000 * 8];
    let t0 = std::time::Instant::now();
    while t0.elapsed().as_secs_f32() < secs {
        let _ = ev.wait_for_event(100);
        while cap.get_next_packet_size()?.unwrap_or(0) > 0 {
            let (n, info) = cap.read_from_device(&mut buf)?;
            for i in 0..n as usize {
                let s = f32::from_le_bytes(buf[i * 8..i * 8 + 4].try_into()?);
                out.push((info.timestamp as f64 + i as f64 * 1e7 / 48000.0, s));
            }
        }
    }
    c.stop_stream()?;
    Ok(out)
}

fn peak(v: &[(f64, f32)]) -> f32 {
    v.iter().fold(0.0, |m, s| m.max(s.1.abs()))
}

fn set_volume(pid: u32, vol: f32, mute: bool) -> Res<()> {
    let col = DeviceEnumerator::new()?.get_device_collection(Direction::Render)?;
    for i in 0..col.get_nbr_devices()? {
        let m = unsafe {
            col.get_device_at_index(i)?.as_immdevice().Activate::<windows::Win32::Media::Audio::IAudioSessionManager2>(
                windows::Win32::System::Com::CLSCTX_ALL,
                None,
            )?
        };
        unsafe {
            let e = m.GetSessionEnumerator()?;
            for j in 0..e.GetCount()? {
                let s: windows::Win32::Media::Audio::IAudioSessionControl2 = e.GetSession(j)?.cast()?;
                if s.GetProcessId()? == pid {
                    let v: ISimpleAudioVolume = s.cast()?;
                    v.SetMasterVolume(vol, std::ptr::null())?;
                    v.SetMute(mute, std::ptr::null())?;
                }
            }
        }
    }
    Ok(())
}

/// Can we grab one app, and does muting it mute our copy?
pub fn captest(dev: &str) -> Res<()> {
    let mut child = Command::new(std::env::current_exe()?).args(["tone", dev, "9", "440", "0.1"]).spawn()?;
    thread::sleep(Duration::from_millis(800));
    for (label, vol, mute) in [("normal", 1.0, false), ("volume 50%", 0.5, false), ("muted", 1.0, true), ("unmuted", 1.0, false)] {
        set_volume(child.id(), vol, mute)?;
        thread::sleep(Duration::from_millis(250));
        let c = AudioClient::new_application_loopback_client(child.id(), true)?;
        let r = record(c, 1.0)?;
        println!("{label:<11} captured {:>6} frames, peak {:.4} (sent 0.1000)", r.len(), peak(&r));
    }
    child.wait()?;
    Ok(())
}

fn onsets(v: &[(f64, f32)]) -> Vec<f64> {
    let th = peak(v) * 0.25;
    let mut out: Vec<f64> = Vec::new();
    if th < 0.0005 {
        return out;
    }
    for &(t, s) in v {
        if s.abs() > th && out.last().is_none_or(|l| t - l > 3_000_000.0) {
            out.push(t);
        }
    }
    out
}

fn spawn_rec(name: &str, secs: f32) -> thread::JoinHandle<Result<Vec<(f64, f32)>, String>> {
    let name = name.to_string();
    thread::spawn(move || {
        let _ = initialize_mta();
        let r = find(&name, Direction::Render).and_then(|d| Ok(d.get_iaudioclient()?)).and_then(|c| record(c, secs));
        r.map_err(|e| e.to_string())
    })
}

fn report(a: &[(f64, f32)], b: &[(f64, f32)]) {
    let (oa, ob) = (onsets(a), onsets(b));
    let mut d: Vec<f64> = oa.iter().filter_map(|t| ob.iter().map(|u| (u - t) / 1e4).find(|x| (-5.0..400.0).contains(x))).collect();
    d.sort_by(|x, y| x.total_cmp(y));
    if d.is_empty() {
        println!("NO MATCH, peak in {:.4} out {:.4}", peak(a), peak(b));
    } else {
        println!("delay ms: median {:.1}  min {:.1}  max {:.1}  ({} of {} clicks)", d[d.len() / 2], d[0], d[d.len() - 1], d.len(), oa.len());
    }
}

/// Clicks into `from`, then compares when each click shows up on `from` and on `to`.
pub fn delay(from: &str, to: &str, secs: f32, amp: f32) -> Res<()> {
    let (a, b) = (spawn_rec(from, secs), spawn_rec(to, secs));
    thread::sleep(Duration::from_millis(300));
    play(from, secs - 0.8, 2000.0, amp, true)?;
    report(&a.join().unwrap()?, &b.join().unwrap()?);
    Ok(())
}

/// Starts a separate app (a renamed copy of us) playing to the Windows default.
fn fake_app(secs: f32, freq: f32, amp: f32, click: bool) -> Res<(std::process::Child, String)> {
    let exe = std::env::current_exe()?.with_file_name("tone-child.exe");
    std::fs::copy(std::env::current_exe()?, &exe)?;
    let args = ["tone".into(), "default".into(), secs.to_string(), freq.to_string(), amp.to_string(), if click { "click" } else { "" }.into()];
    Ok((Command::new(&exe).args(args).spawn()?, exe.to_string_lossy().replace('/', "\\")))
}

fn engine_on(out: &str) -> Res<crate::engine::Engine> {
    use crate::engine::*;
    // Same for a leftover guard: hold the lock until the test process ends.
    std::mem::forget(crate::policy::lock_main());
    let e = Engine::start();
    e.shared.params.lock().unwrap().master = [1.0; 2];
    e.send(Ctl::Output { id: find(out, Direction::Render)?.get_id()?, direct: false });
    Ok(e)
}

/// Same click test, but through our engine.
pub fn ours(out: &str, secs: f32, amp: f32) -> Res<()> {
    use crate::engine::*;
    let mut e = engine_on(out)?;
    let (mut child, exe) = fake_app(secs + 5.0, 2000.0, amp, true)?;
    thread::sleep(Duration::from_millis(600));
    println!("before: {:?}", crate::policy::get(child.id())?[0]);
    e.send(Ctl::Assign { exe: exe.clone(), ch: Some(0) });
    thread::sleep(Duration::from_millis(3500));
    println!("moved:  {:?}", crate::policy::get(child.id())?[0]);
    let pid = child.id();
    let (a, b) = (spawn_rec(SILENT_DEVICE, secs), spawn_rec(out, secs));
    let app = thread::spawn(move || {
        let _ = initialize_mta();
        record_arrival(AudioClient::new_application_loopback_client(pid, true).unwrap(), secs).map_err(|e| e.to_string())
    });
    let (a, b, (arr, st, _)) = (a.join().unwrap()?, b.join().unwrap()?, app.join().unwrap()?);
    print!("silent device -> output:  ");
    report(&a, &b);
    print!("app grab (stamp) -> output: ");
    report(&st, &b);
    print!("app grab (in hand) -> output: ");
    report(&arr, &b);
    let sh = e.shared.clone();
    println!("gaps {}  engine's own reading {:.1} ms  error {:?}", sh.gaps.load(std::sync::atomic::Ordering::Relaxed), sh.delay.load(std::sync::atomic::Ordering::Relaxed) as f32 / 10.0, sh.error.lock().unwrap());
    e.stop();
    println!("put back: {:?}  journal left: {}", crate::policy::get(child.id())?[0], crate::policy::journal_read().len());
    child.kill()?;
    Ok(())
}

/// Flips between two outputs while an app plays; counts how often the sound really moved.
pub fn switch(a: &str, b: &str, flips: u32, amp: f32) -> Res<()> {
    use crate::engine::*;
    let mut e = engine_on(a)?;
    let secs = flips as f32 * 0.8 + 1.0;
    let (mut child, exe) = fake_app(secs + 6.0, 440.0, amp, false)?;
    thread::sleep(Duration::from_millis(600));
    e.send(Ctl::Assign { exe, ch: Some(2) });
    thread::sleep(Duration::from_millis(1500));
    let ids = [find(a, Direction::Render)?.get_id()?, find(b, Direction::Render)?.get_id()?];
    let (ra, rb) = (spawn_rec(a, secs), spawn_rec(b, secs));
    thread::sleep(Duration::from_millis(500));
    let mut at = Vec::new();
    for i in 1..=flips as usize {
        at.push(std::time::Instant::now());
        e.send(Ctl::Output { id: ids[i % 2].clone(), direct: false });
        thread::sleep(Duration::from_millis(800));
    }
    let r = [ra.join().unwrap()?, rb.join().unwrap()?];
    let start = r[0][0].0.min(r[1][0].0);
    // Loudness per 10 ms on both outputs.
    let env = |v: &[(f64, f32)]| {
        let mut w = vec![0f32; (secs * 100.0) as usize + 50];
        for &(t, s) in v {
            let i = ((t - start) / 1e5) as usize;
            if i < w.len() {
                w[i] = w[i].max(s.abs());
            }
        }
        w
    };
    let (ea, eb) = (env(&r[0]), env(&r[1]));
    let th = amp * 0.3;
    let (mut silent, mut worst, mut run, mut both, mut moves, mut side) = (0, 0, 0, 0, 0, 0i32);
    for i in 20..(secs * 100.0) as usize - 60 {
        let (x, y) = (ea[i] > th, eb[i] > th);
        if !x && !y {
            silent += 1;
            run += 1;
            worst = worst.max(run);
        } else {
            run = 0;
        }
        both += (x && y) as u32;
        let now = if x && !y { 1 } else if y && !x { 2 } else { side };
        if side != 0 && now != side {
            moves += 1;
        }
        side = now;
    }
    println!("flips asked {flips}, sound moved {moves} times | longest gap {} ms, total silent {} ms, on both at once {} ms", worst * 10, silent * 10, both * 10);
    println!("gaps {}  error {:?}", e.shared.gaps.load(std::sync::atomic::Ordering::Relaxed), e.shared.error.lock().unwrap());
    e.stop();
    child.kill()?;
    Ok(())
}

pub fn devices() -> Res<()> {
    let col = DeviceEnumerator::new()?.get_device_collection(Direction::Render)?;
    for i in 0..col.get_nbr_devices()? {
        let d = col.get_device_at_index(i)?;
        let c = d.get_iaudioclient()?;
        let f = c.get_mixformat()?;
        let p = c.get_shared_mode_engine_period(&f);
        // Only asks the driver, changes nothing. Spatial Audio needs a silent device that takes 7.1.
        let takes = |ch: usize, mask: u32| [(16, 16, SampleType::Int), (32, 24, SampleType::Int), (32, 32, SampleType::Int), (24, 24, SampleType::Int), (32, 32, SampleType::Float)].into_iter().any(|(store, valid, kind)| c.is_supported(&WaveFormat::new(store, valid, kind, 48000, ch, Some(mask)), ShareMode::Exclusive).is_ok_and(|other| other.is_none()));
        let many = [("stereo", takes(2, 0x3)), ("5.1", takes(6, 0x3f)), ("7.1", takes(8, 0x63f))];
        let many: Vec<_> = many.iter().filter(|m| m.1).map(|m| m.0).collect();
        println!("{:<62} {} Hz {} ch  periods {:?}  driver takes {many:?}", d.get_friendlyname()?, f.get_samplespersec(), f.get_nchannels(), p.map(|p| (p.min, p.default)));
    }
    Ok(())
}

/// Read-only: where Windows sends this app.
pub fn routes(pid: u32) -> Res<()> {
    println!("{:?}\n{:#?}", crate::policy::exe_path(pid), crate::policy::get(pid)?);
    Ok(())
}

pub fn now_100ns() -> f64 {
    use windows::Win32::System::Performance::*;
    let (mut c, mut f) = (0i64, 0i64);
    unsafe {
        let _ = QueryPerformanceCounter(&mut c);
        let _ = QueryPerformanceFrequency(&mut f);
    }
    c as f64 * 1e7 / f as f64
}

/// (arrival time, stamped time, sample) per sample, to see where the waiting happens.
fn record_arrival(mut c: AudioClient, secs: f32) -> Res<(Vec<(f64, f32)>, Vec<(f64, f32)>, Vec<u32>)> {
    let mode = StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: 0 };
    c.initialize_client(&fmt48(), Direction::Capture, mode, None)?;
    let ev = c.set_get_eventhandle()?;
    let cap = c.get_audiocaptureclient()?;
    c.start_stream()?;
    let (mut arr, mut st, mut sizes) = (Vec::new(), Vec::new(), Vec::new());
    let mut buf = vec![0u8; 48000 * 8];
    let t0 = std::time::Instant::now();
    while t0.elapsed().as_secs_f32() < secs {
        let _ = ev.wait_for_event(100);
        while cap.get_next_packet_size()?.unwrap_or(0) > 0 {
            let (n, info) = cap.read_from_device(&mut buf)?;
            let now = now_100ns();
            sizes.push(n);
            for i in 0..n as usize {
                let s = f32::from_le_bytes(buf[i * 8..i * 8 + 4].try_into()?);
                arr.push((now, s));
                st.push((info.timestamp as f64 + i as f64 * 1e7 / 48000.0, s));
            }
        }
    }
    c.stop_stream()?;
    Ok((arr, st, sizes))
}

/// Splits the delay: silent device -> our capture, and our write -> real output.
pub fn split(out: &str, amp: f32) -> Res<()> {
    let med = |a: &[(f64, f32)], b: &[(f64, f32)]| {
        let (oa, ob) = (onsets(a), onsets(b));
        let mut d: Vec<f64> = oa.iter().filter_map(|t| ob.iter().map(|u| (u - t) / 1e4).find(|x| (-60.0..200.0).contains(x))).collect();
        d.sort_by(|x, y| x.total_cmp(y));
        if d.is_empty() { f64::NAN } else { d[d.len() / 2] }
    };
    for _ in 0..3 {
        let mut child = Command::new(std::env::current_exe()?).args(["tone", crate::engine::SILENT_DEVICE, "7", "2000", "0.05", "click"]).spawn()?;
        thread::sleep(Duration::from_millis(700));
        let pid = child.id();
        let ep = spawn_rec(crate::engine::SILENT_DEVICE, 4.0);
        let pl = thread::spawn(move || {
            let _ = initialize_mta();
            record_arrival(AudioClient::new_application_loopback_client(pid, true).unwrap(), 4.0).map_err(|e| e.to_string())
        });
        let (ep, (arr, st, sizes)) = (ep.join().unwrap()?, pl.join().unwrap()?);
        child.wait()?;
        println!("app capture: stamped {:+.1} ms, in our hands {:+.1} ms after the silent device | packet sizes {:?}", med(&ep, &st), med(&ep, &arr), &sizes[sizes.len() / 2..sizes.len() / 2 + 6]);
    }
    for _ in 0..4 {
        out_delay(out, amp)?;
    }
    Ok(())
}

/// Output side: write a click at a known moment, see when the real output plays it.
pub fn out_delay(out: &str, amp: f32) -> Res<()> {
    let d = find(out, Direction::Render)?;
    let f = d.get_iaudioclient()?.get_mixformat()?;
    for low in [false, true] {
        let mut c = d.get_iaudioclient()?;
        if low {
            c.initialize_shared_audio_stream(&f, TimingMode::Events, c.get_shared_mode_engine_period(&f)?.min)?;
        } else {
            c.initialize_client(&fmt48(), Direction::Render, StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: 0 }, None)?;
        }
        let (ev, r) = (c.set_get_eventhandle()?, c.get_audiorenderclient()?);
        let rec = spawn_rec(out, 3.0);
        thread::sleep(Duration::from_millis(300));
        c.start_stream()?;
        let (mut wrote, mut pads) = (Vec::new(), Vec::new());
        for k in 0..230 {
            let _ = ev.wait_for_event(100);
            pads.push(c.get_current_padding()?);
            let on = k % 50 == 25;
            let mut b = Vec::with_capacity(480 * 8);
            for i in 0..480 {
                let s = if on && i < 240 { (i as f32 * 2000.0 * std::f32::consts::TAU / 48000.0).sin() * amp } else { 0.0 };
                b.extend_from_slice(&s.to_le_bytes());
                b.extend_from_slice(&s.to_le_bytes());
            }
            if on {
                wrote.push(now_100ns());
            }
            r.write_to_device(&b, None)?;
        }
        c.stop_stream()?;
        let heard = onsets(&rec.join().unwrap()?);
        let mut ms: Vec<f64> = wrote.iter().filter_map(|t| heard.iter().map(|u| (u - t) / 1e4).find(|x| (-20.0..200.0).contains(x))).collect();
        ms.sort_by(|x, y| x.total_cmp(y));
        println!("output {}: {:.1?} ms  buffer {} queued {:?}", if low { "low-latency mode" } else { "normal mode     " }, ms, c.get_buffer_size()?, &pads[100..104]);
    }
    Ok(())
}

/// Worst cases: engine killed while holding an app; app closed while parked and opened later.
pub fn crash() -> Res<()> {
    use crate::{engine::Ctl, policy};
    let short = |r: policy::Routes| r.map(|s| s.split(".{").nth(1).map_or("default".to_string(), |x| x[..8].to_string()))[0].clone();
    if std::env::args().nth(2).as_deref() == Some("victim") {
        let _lock = policy::lock_main();
        let e = engine_on("Speakers (Realtek")?;
        e.send(Ctl::Assign { exe: std::env::args().nth(3).unwrap_or_default(), ch: Some(0) });
        thread::sleep(Duration::from_secs(60));
        return Ok(());
    }
    for app_closes_too in [false, true] {
        let (mut app, exe) = fake_app(40.0, 440.0, 0.0, false)?;
        thread::sleep(Duration::from_millis(700));
        let mut us = Command::new(std::env::current_exe()?).args(["crash", "victim", &exe]).spawn()?;
        thread::sleep(Duration::from_millis(2500));
        println!("app closes too: {app_closes_too}\n  while we run:      {}", short(policy::get(app.id())?));
        if app_closes_too {
            app.kill()?;
            app.wait()?;
        }
        us.kill()?; // hard kill, no cleanup of our own
        us.wait()?;
        thread::sleep(Duration::from_millis(2500));
        if app_closes_too {
            println!("  waiting in journal: {}", policy::journal_read().len());
            app = fake_app(40.0, 440.0, 0.0, false)?.0;
            thread::sleep(Duration::from_millis(3000));
        }
        println!("  after we crashed:  {}   journal left: {}", short(policy::get(app.id())?), policy::journal_read().len());
        app.kill()?;
        app.wait()?;
    }
    Ok(())
}

/// Test 3: a tone goes into the stream mix only; what comes out of the virtual mic?
pub fn cable(speaker: &str, secs: f32) -> Res<()> {
    use crate::engine::*;
    let dev = find(speaker, Direction::Render)?;
    let to = Output { id: dev.get_id()?, name: dev.get_friendlyname()? };
    let mic = mic_end(&to.name).ok_or("no microphone end")?;
    println!("{} -> {}", to.name, mic.name);
    let format = |when: &str| -> Res<()> {
        let f = DeviceEnumerator::new()?.get_device(&mic.id)?.get_device_format()?;
        println!("  mic end {when}: {} Hz, {} ch, {} bit", f.get_samplespersec(), f.get_nchannels(), f.get_bitspersample());
        Ok(())
    };
    format("before")?;
    let mut e = engine_on("Speakers (Realtek")?;
    {
        let mut p = e.shared.params.lock().unwrap();
        p.ch.iter_mut().for_each(|c| c.gain = [0.0, 1.0]);
        p.ch[0].coefs[0] = crate::dsp::Coef::new(&crate::dsp::Band { on: true, kind: crate::dsp::Kind::Peak, freq: 1000.0, gain: 12.0, q: 1.0 }, crate::dsp::SR);
    }
    e.send(Ctl::Stream(to));
    let (mut child, exe) = fake_app(secs + 8.0, 1000.0, 0.1, false)?;
    thread::sleep(Duration::from_millis(700));
    e.send(Ctl::Assign { exe: exe.clone(), ch: Some(0) });
    thread::sleep(Duration::from_millis(4000));
    format("now")?;
    let (id, pid) = (mic.id.clone(), child.id());
    let rec = thread::spawn(move || {
        let _ = initialize_mta();
        let r = DeviceEnumerator::new().and_then(|d| d.get_device(&id)).and_then(|d| d.get_iaudioclient());
        r.map_err(Into::into).and_then(|c| record(c, secs)).map_err(|e: Box<dyn std::error::Error>| e.to_string())
    });
    let into = find(speaker, Direction::Render)?.get_audiometerinformation()?;
    let mut log = Vec::new();
    while !rec.is_finished() {
        for (i, side) in [(0, 1), (MIX, 1)] {
            e.shared.take_peak(i, side);
        }
        thread::sleep(Duration::from_millis(120));
        log.push(format!("{:.3}>{:.3}>{:.3} vol{:.2}", e.shared.take_peak(0, 1), e.shared.take_peak(MIX, 1), into.get_peak_value()?, volume_of(pid).unwrap_or(-1.0)));
    }
    let rec = rec.join().unwrap()?;
    tone_health("through us", &rec);
    println!("  while recording, app > stream mix > into cable, app volume: {:?}", &log[..log.len().min(7)]);
    e.send(Ctl::Assign { exe, ch: None });
    thread::sleep(Duration::from_millis(800));
    {
        use std::sync::atomic::Ordering::Relaxed as R;
        let s = &e.shared;
        println!("  ran dry: app {} cable {}   cable late {}   error: {:?}", s.gaps.load(R), s.stream_gaps.load(R), s.stream_late.load(R), s.error.lock().unwrap());
    }
    child.kill()?;
    child.wait()?;
    // Now only the real mic. Looks at loudness, keeps nothing.
    let id = inputs().into_iter().find(|i| i.name.contains("fifine")).ok_or("no fifine mic")?.id;
    let quiet = peak(&record(DeviceEnumerator::new()?.get_device(&mic.id)?.get_iaudioclient()?, 1.0)?);
    e.send(Ctl::Mic(id));
    thread::sleep(Duration::from_millis(1200));
    let voice = peak(&record(DeviceEnumerator::new()?.get_device(&mic.id)?.get_iaudioclient()?, 2.0)?);
    println!("  real mic through it: loudness {quiet:.5} with mic off, {voice:.5} with mic on");
    e.stop();
    drop(e);
    // The same cable without us, to see whose fault any damage is.
    let name = speaker.to_string();
    let direct = thread::spawn(move || {
        let _ = initialize_mta();
        let _ = play(&name, secs + 1.5, 1000.0, 0.1, false);
    });
    thread::sleep(Duration::from_millis(800));
    let rec = record(DeviceEnumerator::new()?.get_device(&mic.id)?.get_iaudioclient()?, secs)?;
    tone_health("cable alone", &rec);
    let _ = direct.join();
    Ok(())
}

/// Is the sound he hears whole? Listens to the real output while one app plays a tone.
pub fn clean(out: &str, secs: f32, amp: f32) -> Res<()> {
    use crate::engine::*;
    let mut e = engine_on(out)?;
    let (mut child, exe) = fake_app(secs + 8.0, 1000.0, amp, false)?;
    thread::sleep(Duration::from_millis(700));
    e.send(Ctl::Assign { exe: exe.clone(), ch: Some(0) });
    thread::sleep(Duration::from_millis(4000));
    let rec = spawn_rec(out, secs).join().unwrap()?;
    tone_health("what he hears", &rec);
    println!("  dropouts counted: {}   error: {:?}", e.shared.gaps.load(std::sync::atomic::Ordering::Relaxed), e.shared.error.lock().unwrap());
    e.send(Ctl::Assign { exe, ch: None });
    thread::sleep(Duration::from_millis(800));
    child.kill()?;
    child.wait()?;
    e.stop();
    Ok(())
}

/// Pitch, level, and where a 1000 Hz tone got damaged.
fn tone_health(what: &str, rec: &[(f64, f32)]) {
    let x: Vec<f64> = rec.iter().skip(4800).map(|s| s.1 as f64).collect();
    let amp = |a: &[f64], f: f64| {
        let (mut re, mut im) = (0.0, 0.0);
        for (i, s) in a.iter().enumerate() {
            let (sn, cs) = (std::f64::consts::TAU * f * i as f64 / 48000.0).sin_cos();
            re += s * cs;
            im += s * sn;
        }
        2.0 * (re * re + im * im).sqrt() / a.len() as f64
    };
    // Short window on purpose: drift correction plays up to 0.1% off, which a 1 s window reads as silence.
    let one = &x[..4800.min(x.len())];
    let best = (100..6000).step_by(5).map(|f| (f, amp(one, f as f64))).max_by(|a, b| a.1.total_cmp(&b.1)).unwrap();
    // A click or a dropout shows up as a 20 ms slice where the tone is weaker.
    let slices: Vec<f64> = x.chunks_exact(960).map(|c| amp(c, 1000.0)).collect();
    let mut sorted = slices.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let mid = sorted[sorted.len() / 2];
    let bad = slices.iter().filter(|a| **a < mid * 0.97 || **a > mid * 1.03).count();
    println!("{what}: {} Hz at {:.3}, damaged 20 ms slices {bad} of {}", best.0, best.1, slices.len());
    let mut runs: Vec<(usize, usize, f64)> = Vec::new();
    for (i, a) in slices.iter().enumerate().filter(|(_, a)| **a < mid * 0.97 || **a > mid * 1.03) {
        match runs.last_mut() {
            Some(r) if i - r.1 <= 2 => (r.1, r.2) = (i, r.2.min(*a / mid)),
            _ => runs.push((i, i, *a / mid)),
        }
    }
    for r in runs.iter().take(12) {
        println!("    at {:>6.2} s for {:>4} ms, down to {:.0}%", r.0 as f64 * 0.02, (r.1 - r.0 + 1) * 20, r.2 * 100.0);
    }
    if runs.len() > 12 {
        println!("    and {} more", runs.len() - 12);
    }
}

/// Delay by the device's own clock, normal mode against direct mode. Silent.
pub fn direct(out: &str, secs: u32) -> Res<()> {
    use crate::engine::*;
    use std::sync::atomic::Ordering::Relaxed as R;
    let mut e = engine_on(out)?;
    let id = find(out, Direction::Render)?.get_id()?;
    let (mut child, exe) = fake_app(secs as f32 * 2.0 + 14.0, 440.0, 0.0, false)?;
    thread::sleep(Duration::from_millis(700));
    e.send(Ctl::Assign { exe: exe.clone(), ch: Some(0) });
    // The full load: mic, noise cancelling and stream mix running too.
    e.shared.mic.lock().unwrap().ai = 0.5;
    if let Some(m) = inputs().into_iter().find(|i| i.name.contains("fifine")) {
        e.send(Ctl::Mic(m.id));
    }
    if let Some(s) = virtual_mics().into_iter().next() {
        e.send(Ctl::Stream(s));
    }
    for direct in [false, true] {
        e.send(Ctl::Output { id: id.clone(), direct });
        thread::sleep(Duration::from_millis(4500));
        let s = &e.shared;
        let g0 = (s.gaps.load(R), s.mic_gaps.load(R), s.stream_gaps.load(R));
        let (mut all, mut outs) = (Vec::new(), Vec::new());
        for _ in 0..secs * 10 {
            thread::sleep(Duration::from_millis(100));
            all.push(s.delay.load(R).max(s.delay_game.load(R)) as f32 / 10.0);
            outs.push(s.delay_out.load(R) as f32 / 10.0);
        }
        all.sort_by(|a, b| a.total_cmp(b));
        outs.sort_by(|a, b| a.total_cmp(b));
        println!(
            "{:<7} really direct: {:<5}  total {:.1} ms (low {:.1}, high {:.1})  of which output {:.1} ms   dropouts: apps {} mic {} others {}   error {:?}",
            if direct { "direct" } else { "normal" },
            s.direct.load(R),
            all[all.len() / 2],
            all[0],
            all[all.len() - 1],
            outs[outs.len() / 2],
            s.gaps.load(R) - g0.0,
            s.mic_gaps.load(R) - g0.1,
            s.stream_gaps.load(R) - g0.2,
            s.error.lock().unwrap().take()
        );
    }
    e.send(Ctl::Assign { exe, ch: None });
    thread::sleep(Duration::from_millis(900));
    child.kill()?;
    child.wait()?;
    e.stop();
    Ok(())
}

/// Do captured blocks get smaller when the silent device runs on a small period?
pub fn small(dev: &str) -> Res<()> {
    let d = find(dev, Direction::Render)?;
    for small in [false, true] {
        // Holding one small-period stream open makes Windows run the whole device that way.
        let mut keep = d.get_iaudioclient()?;
        let f = keep.get_mixformat()?;
        let p = keep.get_shared_mode_engine_period(&f)?;
        if small {
            keep.initialize_shared_audio_stream(&f, TimingMode::Events, p.min)?;
            let _ev = keep.set_get_eventhandle()?;
            keep.start_stream()?;
        }
        let mut child = Command::new(std::env::current_exe()?).args(["tone", dev, "6", "2000", "0.02", "click"]).spawn()?;
        thread::sleep(Duration::from_millis(900));
        let pid = child.id();
        let ep = spawn_rec(dev, 3.0);
        let (arr, st, sizes) = record_arrival(AudioClient::new_application_loopback_client(pid, true)?, 3.0)?;
        let ep = ep.join().unwrap()?;
        let late = |a: &[(f64, f32)]| {
            let (oa, ob) = (onsets(&ep), onsets(a));
            let mut v: Vec<f64> = oa.iter().filter_map(|t| ob.iter().map(|u| (u - t) / 1e4).find(|x| (-60.0..100.0).contains(x))).collect();
            v.sort_by(|a, b| a.total_cmp(b));
            if v.is_empty() { f64::NAN } else { v[v.len() / 2] }
        };
        let m = sizes.len() / 2;
        println!("{} period {} of {} Hz | captured blocks {:?} | in our hands {:+.1} ms (stamped {:+.1})", if small { "small " } else { "normal" }, if small { p.min } else { p.default }, f.get_samplespersec(), &sizes[m..m + 5], late(&arr), late(&st));
        child.kill()?;
        child.wait()?;
    }
    Ok(())
}

/// The app's own volume in Windows' mixer. Windows lowers this by itself during calls.
fn volume_of(pid: u32) -> Option<f32> {
    let col = DeviceEnumerator::new().ok()?.get_device_collection(Direction::Render).ok()?;
    let mut low: Option<f32> = None;
    for i in 0..col.get_nbr_devices().ok()? {
        let d = col.get_device_at_index(i).ok()?;
        unsafe {
            let m = d.as_immdevice().Activate::<windows::Win32::Media::Audio::IAudioSessionManager2>(windows::Win32::System::Com::CLSCTX_ALL, None).ok()?;
            let e = m.GetSessionEnumerator().ok()?;
            for j in 0..e.GetCount().ok()? {
                let s: windows::Win32::Media::Audio::IAudioSessionControl2 = e.GetSession(j).ok()?.cast().ok()?;
                if s.GetProcessId().ok() == Some(pid) && s.GetState().ok()?.0 == 1 {
                    let v = s.cast::<ISimpleAudioVolume>().ok()?.GetMasterVolume().ok()?;
                    low = Some(low.map_or(v, |l| l.min(v)));
                }
            }
        }
    }
    low
}

/// Where an app's sound is right now: (device, state, loudness) for each of its sessions.
fn sessions(pid: u32) -> Res<Vec<String>> {
    let col = DeviceEnumerator::new()?.get_device_collection(Direction::Render)?;
    let mut v = Vec::new();
    for i in 0..col.get_nbr_devices()? {
        let d = col.get_device_at_index(i)?;
        let e = d.get_iaudiosessionmanager()?.get_audiosessionenumerator()?;
        for j in 0..e.get_count()? {
            let s = e.get_session(j)?;
            if s.get_process_id().ok() == Some(pid) {
                let mut pk = 0f32;
                for _ in 0..15 {
                    pk = pk.max(s.get_audiometerinformation()?.get_peak_value()?);
                    thread::sleep(Duration::from_millis(10));
                }
                v.push(format!("{} {:?} {:.3}", &d.get_friendlyname()?[..22.min(d.get_friendlyname()?.len())], s.get_state()?, pk));
            }
        }
    }
    Ok(v)
}

/// Drags an app in again and again; says where the sound is when we get silence.
pub fn moves(times: u32) -> Res<()> {
    use crate::engine::*;
    let mut e = engine_on("Speakers (Realtek")?;
    e.shared.params.lock().unwrap().master = [0.0, 0.0];
    e.shared.params.lock().unwrap().ch[0].gain = [1.0, 0.0];
    let mut bad = 0;
    for i in 1..=times {
        let (mut child, exe) = fake_app(30.0, 1000.0, 0.1, false)?;
        thread::sleep(Duration::from_millis(600));
        e.send(Ctl::Assign { exe: exe.clone(), ch: Some(0) });
        thread::sleep(Duration::from_millis(1800));
        let mut heard = Vec::new();
        for _ in 0..4 {
            e.shared.take_peak(0, 0);
            thread::sleep(Duration::from_millis(400));
            heard.push((e.shared.take_peak(0, 0) * 1000.0).round() / 1000.0);
        }
        if heard.last().is_none_or(|h| *h < 0.05) {
            bad += 1;
            println!("move {i}: SILENT {heard:?}  app still running: {}  ran dry {}  app's sessions: {:?}", child.try_wait()?.is_none(), e.shared.gaps.load(std::sync::atomic::Ordering::Relaxed), sessions(child.id())?);
            let c = AudioClient::new_application_loopback_client(child.id(), true)?;
            println!("         a fresh capture hears {:.3}", peak(&record(c, 0.6)?));
        }
        e.send(Ctl::Assign { exe, ch: None });
        thread::sleep(Duration::from_millis(500));
        child.kill()?;
        child.wait()?;
        thread::sleep(Duration::from_millis(300));
    }
    println!("{bad} silent of {times}   error {:?}", e.shared.error.lock().unwrap());
    e.stop();
    Ok(())
}

/// The echo canceller on a tape from a self test. Prints how loud the mic was in each 4 s, what was left after
/// subtracting, after the clean-up, and with noise cancelling on top. The last one goes to `to`, if given, raw mono f32.
pub fn tape(file: &str, to: &str) -> Res<()> {
    let x: Vec<f32> = std::fs::read(file)?.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
    let (mut out, mut ear) = crate::echo::pair();
    let mut kept = Vec::new();
    let mut ai = crate::denoise::Denoise::new()?;
    let db = |p: f64| 10.0 * (p / 192000.0 + 1e-10).log10();
    println!("  from   played      mic   subtracted   cleaned up     + AI    slide ppm");
    let blocks: Vec<&[f32]> = x.chunks_exact(N * 3).collect();
    const N: usize = 480;
    // TAPE_GAP=block,blocks: the output goes away there for that long, like a monitor that sleeps, then comes back.
    let gap: Vec<usize> = std::env::var("TAPE_GAP").unwrap_or_default().split(',').filter_map(|v| v.parse().ok()).collect();
    let (from, long) = (gap.first().copied().unwrap_or(usize::MAX), gap.get(1).copied().unwrap_or(0));
    let away = |i: usize| (from..from + long).contains(&i);
    // While it was away nothing was sent, so afterwards the same sound comes with a later time stamp.
    let late = |i: usize| if i >= from + long { long as f64 * 1e5 } else { 0.0 };
    let send = |out: &mut crate::echo::Played, i: usize| {
        if away(i) {
            return;
        }
        let b: Vec<f32> = blocks.get(i).map_or(vec![0.0; N * 2], |b| b.chunks_exact(3).flat_map(|f| [f[1], f[2]]).collect());
        out.play(&b, 1e12 + i as f64 * 1e5 + late(i));
    };
    send(&mut out, 0);
    let mut sum = [0f64; 5];
    for (i, b) in blocks.iter().enumerate() {
        send(&mut out, i + 1);
        let mut mic: Vec<f32> = b.chunks_exact(3).flat_map(|f| [if away(i) { 0.0 } else { f[0] }; 2]).collect();
        ear.run(&mut mic, 1e12 + i as f64 * 1e5 + late(i), true);
        let p = |v: &[f32]| v.iter().map(|s| (*s as f64).powi(2)).sum::<f64>() / 2.0;
        let clean = p(&mic);
        ai.run(&mut mic, crate::denoise::Work::All(1.0));
        kept.extend(mic.iter().step_by(2).flat_map(|s| s.to_le_bytes()));
        let played: f64 = b.chunks_exact(3).map(|f| (f[1] as f64).powi(2)).sum();
        sum.iter_mut().zip([played, ear.own.depth[0] as f64, ear.own.depth[1] as f64, clean, p(&mic)]).for_each(|(s, v)| *s += v);
        if i % 400 == 399 {
            let v = std::mem::take(&mut sum).map(db);
            println!("{:4} s  {:7.1}  {:7.1}   {:10.1}   {:10.1}  {:7.1}  {:8.0}", i / 100 - 3, v[0], v[1], v[2], v[3], v[4], ear.speed / 480.0 * 1e6);
        }
    }
    if !to.is_empty() {
        std::fs::write(to, kept)?;
    }
    Ok(())
}

/// A tape exactly as it went live: the canceller gets the same blocks, already steered. Every second: average and
/// loudest peak of the mic, and of what is left after the canceller and noise cancelling. The gate looks at peaks.
pub fn live(file: &str) -> Res<()> {
    let x: Vec<f32> = std::fs::read(file)?.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
    let (mut c, mut ai) = (crate::cancel::Canceller::new(), crate::denoise::Denoise::new()?);
    let db = |v: f32| 20.0 * v.max(1e-5).log10();
    println!("  sec  played    mic (peak)     cleaned (peak)    + AI (peak)");
    for (s, part) in x.chunks_exact(48000 * 3).enumerate() {
        let mut v = [[0f32; 2]; 4];
        for b in part.chunks_exact(480 * 3) {
            let mut mic: [f32; 480] = std::array::from_fn(|i| b[i * 3]);
            let played: [[f32; 480]; 2] = std::array::from_fn(|s| std::array::from_fn(|i| b[i * 3 + 1 + s]));
            let mut note = |i: usize, b: &[f32]| v[i] = [v[i][0] + b.iter().map(|s| s * s).sum::<f32>(), b.iter().fold(v[i][1], |m, s| m.max(s.abs()))];
            note(0, &played[0]);
            note(1, &mic);
            c.run(&mut mic, &played);
            note(2, &mic);
            let mut st: Vec<f32> = mic.iter().flat_map(|s| [*s; 2]).collect();
            ai.run(&mut st, crate::denoise::Work::All(1.0));
            note(3, &st.iter().step_by(2).copied().collect::<Vec<_>>());
        }
        let t = v.map(|v| (db((v[0] / 48000.0).sqrt()), db(v[1])));
        println!("{s:5}  {:6.1}  {:6.1} ({:5.1})  {:6.1} ({:5.1})  {:6.1} ({:5.1})", t[0].0, t[1].0, t[1].1, t[2].0, t[2].1, t[3].0, t[3].1);
    }
    Ok(())
}

/// Plays a raw mono f32 file into a device, OUT LOUD if Siphon takes that device.
pub fn say(file: &str, into: &str) -> Res<()> {
    play_file(file, &find(into, Direction::Render)?.get_id()?)
}

/// Raw 48 kHz mono f32 into a device, by id.
fn play_file(file: &str, into: &str) -> Res<()> {
    let x: Vec<f32> = std::fs::read(file)?.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
    let mut c = DeviceEnumerator::new()?.get_device(into)?.get_iaudioclient()?;
    c.initialize_client(&fmt48(), Direction::Render, StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: 0 }, None)?;
    let (ev, r) = (c.set_get_eventhandle()?, c.get_audiorenderclient()?);
    c.start_stream()?;
    let mut n = 0;
    while n < x.len() {
        let k = (c.get_available_space_in_frames()? as usize).min(x.len() - n);
        r.write_to_device(&x[n..n + k].iter().flat_map(|s| [s.to_le_bytes(), s.to_le_bytes()].concat()).collect::<Vec<u8>>(), None)?;
        n += k;
        let _ = ev.wait_for_event(100);
    }
    Ok(c.stop_stream()?)
}

/// How much of `from`, a device apps play into, is left of it on the real mic. For the moments when something played and the mic heard it.
/// Works next to a running Siphon. Only prints loudness, nothing is kept. With `file` (raw mono f32) it plays that
/// into `from` once, OUT LOUD, and keeps the mic and the played sound in target/selftest/: ask him first, for both.
pub fn room(mic: &str, from: &str, secs: f32, file: &str) -> Res<()> {
    use crate::{echo, engine::*, mic::{Chain, Knobs}};
    use std::sync::{Arc, Mutex};
    let (mic, from) = (find(mic, Direction::Capture)?.get_id()?, find(from, Direction::Render)?.get_id()?);
    let play_to = from.clone();
    let shared = Arc::new(Shared::default());
    let (mut outs, mut ears): (Vec<_>, Vec<_>) = (0..2).map(|_| echo::pair()).unzip();
    let power = |b: &[f32]| b.iter().map(|s| s * s).sum::<f32>() / b.len() as f32;
    let loud = Arc::new(Mutex::new(0f32));
    let l = loud.clone();
    // [mic, played]: the moment of every block, and the sound.
    let kept = Arc::new(Mutex::new([(Vec::<f64>::new(), Vec::<f32>::new()), (Vec::new(), Vec::new())]));
    let keep = !file.is_empty();
    let (k0, k1) = (kept.clone(), kept.clone());
    let note = move |to: &Mutex<[(Vec<f64>, Vec<f32>); 2]>, i: usize, x: &[f32], when: f64| {
        if keep {
            let k = &mut to.lock().unwrap()[i];
            k.0.extend([when, x.len() as f64 / 2.0]);
            k.1.extend_from_slice(x);
        }
    };
    let played: MakeEffect = Box::new(move || Box::new(move |x, when| {
        outs.iter_mut().for_each(|o| o.play(x, when));
        note(&k1, 1, x, when);
        let mut l = l.lock().unwrap();
        *l = (*l * 0.9).max(power(x));
    }));
    // Per mic block: played, raw, subtracted only, cleaned up, with AI, AI alone.
    let rows = Arc::new(Mutex::new(Vec::<[f32; 6]>::new()));
    let (r, place) = (rows.clone(), Arc::new(Mutex::new(String::new())));
    let pl = place.clone();
    let heard: MakeEffect = Box::new(move || {
        let ai = || crate::denoise::Denoise::new().ok();
        let (mut both, mut plain, mut ear) = (Chain::new(ears.pop(), ai()), Chain::new(None, ai()), ears.pop().unwrap());
        let mut copy = Vec::new();
        Box::new(move |x, when| {
            note(&k0, 0, x, when);
            let mut row = [*loud.lock().unwrap(), power(x), 0.0, 0.0, 0.0, 0.0];
            let mut go = |f: &mut dyn FnMut(&mut [f32])| {
                copy.clear();
                copy.extend_from_slice(x);
                f(&mut copy);
                power(&copy)
            };
            row[3] = go(&mut |b| ear.run(b, when, true));
            row[2] = ear.own.depth[1] / 480.0;
            let k = Knobs { echo: true, ai: 1.0, ..Default::default() };
            row[4] = go(&mut |b| _ = both.run(b, when, &k));
            row[5] = go(&mut |b| _ = plain.run(b, when, &k));
            r.lock().unwrap().push(row);
            let a = &ear.at;
            *pl.lock().unwrap() = format!("looks {:.1} ms ahead, speaker clock {:.0} ppm, time stamps: {:.1} frames off, drift {:.0} ppm, steady for {:.0} s", ear.ahead / 48.0, ear.speed / 480.0 * 1e6, a.miss, a.drift / 480.0 * 1e6, a.seen / 100.0);
        })
    });
    let (out, _rx, _) = start_capture(move || device_client(&from), Some(played), false, shared.clone());
    let (cap, _rx2, _) = start_capture(move || mic_client(&mic), Some(heard), false, shared.clone());
    if !file.is_empty() {
        // Loading the model takes a moment.
        thread::sleep(Duration::from_secs(4));
        play_file(file, &play_to)?;
    }
    // Waits for this many seconds with sound in them, 4 minutes at most.
    for _ in 0..if file.is_empty() { 240 } else { 1 } {
        thread::sleep(Duration::from_secs(1));
        if rows.lock().unwrap().iter().skip(500).filter(|r| r[0] > 3e-4).count() as f32 > secs * 100.0 {
            break;
        }
    }
    (out.end(), cap.end());
    if keep {
        std::fs::create_dir_all("target/selftest")?;
        for (k, name) in kept.lock().unwrap().iter().zip(["mic", "played"]) {
            std::fs::write(format!("target/selftest/{name}.times"), k.0.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>())?;
            std::fs::write(format!("target/selftest/{name}.f32"), k.1.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>())?;
        }
    }
    let db = |p: f32| 10.0 * (p + 1e-10).log10();
    let rows = rows.lock().unwrap();
    println!("{}   error {:?}", place.lock().unwrap(), shared.error.lock().unwrap());
    // 200 ms at a time.
    let sum: Vec<[f32; 6]> = rows.chunks(20).map(|c| std::array::from_fn(|i| db(c.iter().map(|r| r[i]).sum::<f32>() / c.len() as f32))).collect();
    for (name, lo, hi) in [("quiet", -50.0, -30.0), ("loud", -30.0, -22.0), ("very loud", -22.0, 0.0)] {
        let some: Vec<_> = sum.iter().skip(25).filter(|r| r[0] > lo && r[0] <= hi && r[1] > -62.0).collect();
        println!("{name}, played {lo:.0} to {hi:.0} dB: {} moments", some.len());
        if some.len() < 5 {
            continue;
        }
        for (i, what) in [(1, "mic as it is"), (5, "AI only"), (2, "subtracted"), (3, "  + clean-up"), (4, "  + AI")] {
            let mut v: Vec<f32> = some.iter().map(|r| r[i]).collect();
            v.sort_by(f32::total_cmp);
            let q = |t: f32| v[(t * (v.len() - 1) as f32) as usize];
            println!("   {what:<24} best quarter {:6.1}   half {:6.1}   worst quarter {:6.1}", q(0.25), q(0.5), q(0.75));
        }
    }
    Ok(())
}

/// Hours of everyday sound through the echo canceller, many times faster than real. `tape` is a self test recording.
/// Music that fades out, silence, quiet hiss, him talking. Prints when the filter grows or his voice stops coming through.
pub fn soak(file: &str, hours: f32, seed: u32) -> Res<()> {
    const N: usize = 480;
    let x: Vec<f32> = std::fs::read(file)?.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
    let tape: Vec<&[f32]> = x.chunks_exact(N * 3).collect();
    let mut c = crate::cancel::Canceller::new();
    let mut r = seed.wrapping_mul(2654435761) | 1;
    let mut rnd = move || { r ^= r << 13; r ^= r >> 17; r ^= r << 5; r as f32 / u32::MAX as f32 };
    let (mut at, mut said, mut heard, mut worst) = (0usize, 0f64, 0f64, 0f32);
    let blocks = (hours * 360000.0) as usize;
    let (mut left, mut gain, mut talk, mut shift) = (0, 1f32, false, 0);
    for b in 0..blocks {
        if left == 0 {
            // A new stretch, 2 to 40 s: how loud the PC is (often silent or very quiet), and whether he talks.
            left = 200 + (rnd() * 3800.0) as usize;
            gain = match (rnd() * 6.0) as u32 { 0 => 0.0, 1 => 1e-5, 2 => 1e-4, 3 => 1e-2, 4 => 0.3, _ => 1.0 };
            talk = rnd() > 0.5;
            at = (rnd() * (tape.len() - 1) as f32) as usize;
        }
        left -= 1;
        at = (at + 1) % tape.len();
        let t = tape[at];
        let played: [[f32; N]; 2] = std::array::from_fn(|s| std::array::from_fn(|i| t[i * 3 + 1 + s] * gain));
        let w = b as f32 * N as f32;
        let voice: [f32; N] = std::array::from_fn(|i| if talk { ((w + i as f32) % 48000.0 * 0.03).sin() * 0.05 * (1.0 + ((b / 25 % 4) as f32 - 1.5) * 0.5) } else { 0.0 });
        let mut mic: [f32; N] = std::array::from_fn(|i| t[i * 3] * gain + voice[i] + (rnd() - 0.5) * 0.002);
        c.run(&mut mic, &played);
        // His monitor's clock makes it move back a block every two and a half minutes.
        if b % 14700 == 14699 {
            c.one_block_later();
            shift += 1;
        }
        let p = |v: &[f32]| v.iter().map(|s| (*s as f64).powi(2)).sum::<f64>();
        if talk {
            (said, heard) = (said + p(&voice), heard + p(&mic));
        }
        let big = c.biggest()[0];
        if b % 30000 == 29999 || big.is_nan() {
            let [w, d] = c.biggest();
            println!("seed {seed}  {:5.2} h  biggest weight {w:9.3e}  doubt {d:9.3e}  his voice comes out at {:6.1} dB  shifts {shift}", b as f32 / 360000.0, 10.0 * (heard / said.max(1e-9)).log10());
            (said, heard) = (0.0, 0.0);
            worst = worst.max(w);
            if w.is_nan() {
                println!("seed {seed}  BROKEN after {:.2} h", b as f32 / 360000.0);
                return Ok(());
            }
        }
    }
    println!("seed {seed}  survived {hours} h, biggest weight {worst:.3e}");
    Ok(())
}

/// Cuts off everything on an unused output, the way Windows does it, and watches our three kinds of streams:
/// the one that keeps it awake, the grab of the whole device, and the one that feeds a cable. Silent.
pub fn kick(out: &str) -> Res<()> {
    use crate::engine::*;
    use std::sync::{Arc, atomic::{AtomicU32, Ordering::Relaxed}};
    let id = find(out, Direction::Render)?.get_id()?;
    let shared = Arc::new(Shared::default());
    let got = Arc::new(AtomicU32::new(0));
    let (n, i2) = (got.clone(), id.clone());
    let count: MakeEffect = Box::new(move || Box::new(move |_, _| _ = n.fetch_add(1, Relaxed)));
    let awake = keep_awake(id.clone(), shared.clone());
    let (cap, _rx, _) = start_capture(move || device_client(&i2), Some(count), true, shared.clone());
    let (cable, _tx) = feed(id.clone(), shared.clone());
    let look = |when: &str| {
        let a = got.load(Relaxed);
        thread::sleep(Duration::from_millis(1000));
        println!("{when:<22} grabbed {:3} blocks a second   hold {}   cable {}   error {:?}", got.load(Relaxed) - a, if awake.up() { "alive" } else { "DEAD" }, if shared.stream_to.lock().unwrap().is_empty() { "DEAD" } else { "alive" }, shared.error.lock().unwrap());
    };
    thread::sleep(Duration::from_millis(1200));
    look("before");
    crate::policy::kick(&id)?;
    look("cut off, 0 to 1 s");
    thread::sleep(Duration::from_millis(1500));
    look("after 3 s");
    thread::sleep(Duration::from_millis(1500));
    look("after 5 s");
    for _ in 0..2 {
        crate::policy::kick(&id)?;
        thread::sleep(Duration::from_millis(1300));
    }
    look("after two more");
    [awake, cap, cable].into_iter().for_each(|c| c.end());
    Ok(())
}

/// The whole echo chain, time stamps and clock following included, through hours of everyday sound, fast.
/// `tape` = a self test recording (its sound is already lined up, so the right clock is 0 ppm), `voice` = him talking.
/// Every 5 minutes: the clock it believes, and how much comes off when the speaker plays and he is quiet.
pub fn soak2(tape: &str, voice: &str, hours: f32, seed: u32) -> Res<()> {
    const N: usize = 480;
    let load = |f: &str| -> Res<Vec<f32>> { Ok(std::fs::read(f)?.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect()) };
    let (x, him) = (load(tape)?, load(voice)?);
    let blocks_of: Vec<&[f32]> = x.chunks_exact(N * 3).collect();
    // DRIFT_PPM: two real clocks. The mic samples that many millionths faster than the speaker plays (his: about -68),
    // but its time stamps count as if it ran exactly at 48 kHz. Both happen in the same real time: the speaker plays
    // in real time, Siphon has the sound a little earlier, and the mic hears it in real time.
    let drift: f64 = std::env::var("DRIFT_PPM").ok().and_then(|v| v.parse().ok()).unwrap_or(0.0) * 1e-6;
    let tape_mic: Vec<f32> = x.chunks_exact(3).map(|f| f[0]).collect();
    let heard_at = |k: f64| {
        let n = tape_mic.len() - 1;
        let k = k.rem_euclid((blocks_of.len() - 1) as f64 * N as f64);
        let (i, t) = (k.floor() as usize % n, k.fract() as f32);
        tape_mic[i] * (1.0 - t) + tape_mic[i + 1] * t
    };
    let (mut out, mut ear) = crate::echo::pair();
    let mut r = seed.wrapping_mul(2654435761) | 1;
    let mut rnd = move || { r ^= r << 13; r ^= r >> 17; r ^= r << 5; r as f32 / u32::MAX as f32 };
    let total = (hours * 360000.0) as usize;
    let (mut left, mut gain, mut talk, mut at, mut said) = (0usize, 1f32, false, 0usize, 0usize);
    let (mut sums, mut worst_ppm) = ([0f64; 2], 0f32);
    let (mut fine, mut quiet_seen) = (true, false);
    let mut sent = 1usize;
    let play = |out: &mut crate::echo::Played, b: &[f32], g: f32, i: usize| out.play(&b.chunks_exact(3).flat_map(|f| [f[1] * g, f[2] * g]).collect::<Vec<_>>(), 1e12 + i as f64 * 1e5);
    play(&mut out, blocks_of[0], 0.0, 0);
    for i in 0..total {
        if left == 0 {
            // 5 s to 2 min of: silence, very quiet, quiet or normal sound; and him talking or not.
            left = 500 + (rnd() * 11500.0) as usize;
            gain = match (rnd() * 5.0) as u32 { 0 => 0.0, 1 => 0.03, 2 => 0.2, _ => 1.0 };
            talk = rnd() > 0.6;
        }
        left -= 1;
        at = (at + 1) % (blocks_of.len() - 1);
        if drift == 0.0 {
            play(&mut out, blocks_of[at + 1], gain, i + 1);
        } else {
            // What the speaker has played by the end of this mic block, plus one block Siphon already sent.
            let by = ((i + 1) as f64 / (1.0 + drift)) as usize + 2;
            while sent < by {
                play(&mut out, blocks_of[sent % (blocks_of.len() - 1)], gain, sent);
                sent += 1;
            }
        }
        let b = blocks_of[at];
        let mut mic: Vec<f32> = (0..N).flat_map(|j| {
            let v = if talk { him[(said + j) % him.len()] } else { 0.0 };
            let echo = if drift == 0.0 { b[j * 3] } else { heard_at(((i * N + j) as f64) / (1.0 + drift)) };
            [echo * gain + v + (rnd() - 0.5) * 0.0006; 2]
        }).collect();
        if talk {
            said += N;
        }
        let raw: f64 = mic.iter().step_by(2).map(|s| (*s as f64).powi(2)).sum();
        let every: usize = std::env::var("SICK_EVERY").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
        let from: usize = std::env::var("SICK_FROM").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
        let look = i >= from && i % every == 0;
        let mic_before = mic.clone();
        let trace: usize = std::env::var("TRACE_AT").ok().and_then(|v| v.parse().ok()).unwrap_or(usize::MAX);
        if (trace..trace.saturating_add(12)).contains(&i) {
            let e = |v: &[f32]| 10.0 * (v.iter().step_by(2).map(|s| s * s).sum::<f32>() / 480.0 + 1e-20).log10();
            println!("block {i} in {:.1} dB | {}", e(&mic), ear.own.state());
        }
        ear.run(&mut mic, 1e12 + i as f64 * 1e5, true);
        let after = if look { ear.sick() } else { String::new() };
        let silent = mic.iter().all(|v| *v == 0.0) && mic_before.iter().any(|v| *v != 0.0);
        if look && silent && !quiet_seen {
            quiet_seen = true;
            println!("FIRST EXACT SILENCE at block {i} ({:.4} h): sick={after:?}  gain {gain} talk {talk}", i as f32 / 360000.0);
        }
        if look && !after.is_empty() && fine {
            println!("FIRST BROKEN at block {i} ({:.3} h): {after}\n   mic in finite: {}  gain {gain}  talk {talk}  stretch left {left}", i as f32 / 360000.0, mic.iter().all(|v| v.is_finite()));
            return Ok(());
        }
        fine = after.is_empty() || !look && fine;
        if !talk && gain >= 0.2 {
            sums[0] += raw;
            sums[1] += mic.iter().step_by(2).map(|s| (*s as f64).powi(2)).sum::<f64>();
        }
        if i % 30000 == 29999 {
            let rep = ear.report();
            let cut = if sums[0] > 0.0 { 10.0 * (sums[1] / sums[0]).log10() } else { f64::NAN };
            worst_ppm = worst_ppm.max(rep.ppm.abs());
            println!("seed {seed}  {:5.2} h  clock {:6.1} ppm  ahead {:6.1} ms  shifts {:3}  restarts {}  comes off {:6.1} dB", i as f32 / 360000.0, rep.ppm, rep.ahead_ms, rep.shifts, rep.restarts, cut);
            sums = [0.0; 2];
        }
    }
    println!("seed {seed}  done, clock wandered up to {worst_ppm:.0} ppm");
    Ok(())
}

/// Does a lost output come back by itself, and what does the self check see? Silent.
pub fn reopen(out: &str) -> Res<()> {
    let mut e = engine_on(out)?;
    let name = || e.shared.playing_to.lock().unwrap().clone();
    thread::sleep(Duration::from_millis(2500));
    let before = name();
    e.shared.playing_to.lock().unwrap().clear();
    let t = std::time::Instant::now();
    while name().is_empty() && t.elapsed().as_secs() < 10 {
        thread::sleep(Duration::from_millis(20));
    }
    let h = e.shared.health.lock().unwrap().clone();
    println!("{before:?} lost, then {:?} after {:.1} s\nsilent devices {}  helper {:?}  listening {:?}  starts with Windows {}", name(), t.elapsed().as_secs_f32(), h.parking, h.helper, h.listening, crate::policy::starts_with_windows());
    e.stop();
    Ok(())
}

/// Next to a running Siphon: how loud the real mic is, how loud the mic is that others listen to, and which apps
/// play on which device meanwhile. Only prints loudness, nothing is kept or played.
pub fn leak(mic: &str, theirs: &str, secs: f32) -> Res<()> {
    use crate::engine::*;
    use std::sync::{Arc, Mutex};
    let shared = Arc::new(Shared::default());
    let sums = Arc::new(Mutex::new([0f64; 2]));
    let mut caps = Vec::new();
    for (i, name) in [mic, theirs].into_iter().enumerate() {
        let (id, s) = (find(name, Direction::Capture)?.get_id()?, sums.clone());
        let add: MakeEffect = Box::new(move || Box::new(move |x, _| s.lock().unwrap()[i] += x.iter().map(|s| (*s as f64).powi(2)).sum::<f64>()));
        caps.push(start_capture(move || mic_client(&id), Some(add), false, shared.clone()));
    }
    let col = DeviceEnumerator::new()?.get_device_collection(Direction::Render)?;
    let mut meters = Vec::new();
    for i in 0..col.get_nbr_devices()? {
        let d = col.get_device_at_index(i)?;
        let name = d.get_friendlyname()?;
        if let Ok(v) = crate::policy::volume_of(&d.get_id()?) {
            unsafe { println!("{:<45} volume {:3.0}%  muted {}", &name[..45.min(name.len())], v.GetMasterVolumeLevelScalar()? * 100.0, v.GetMute()?.as_bool()) };
        }
        let e = d.get_iaudiosessionmanager()?.get_audiosessionenumerator()?;
        for j in 0..e.get_count()? {
            let s = e.get_session(j)?;
            let who = crate::policy::exe_path(s.get_process_id()?).map_or("system".into(), |e| pretty(&e));
            meters.push((format!("{who} > {}", &name[..20.min(name.len())]), s.get_audiometerinformation()?));
        }
    }
    println!("  sec  real mic  others get   playing");
    for i in 0..secs as u32 {
        let mut top = vec![0f32; meters.len()];
        for _ in 0..20 {
            thread::sleep(Duration::from_millis(50));
            top.iter_mut().zip(&meters).for_each(|(t, m)| *t = t.max(m.1.get_peak_value().unwrap_or(0.0)));
        }
        let v = std::mem::take(&mut *sums.lock().unwrap()).map(|p| 10.0 * (p / 96000.0 + 1e-10).log10());
        let on: Vec<_> = top.iter().zip(&meters).filter(|t| *t.0 > 0.001).map(|(t, m)| format!("{} {:.0}", m.0, 20.0 * t.log10())).collect();
        println!("{i:5}  {:8.1}  {:10.1}   {}", v[0], v[1], on.join(" | "));
    }
    caps.into_iter().for_each(|c| c.0.end());
    println!("error {:?}", shared.error.lock().unwrap());
    Ok(())
}

/// What the gate does with the real mic, through the engine, and what others would get. Only prints levels:
/// nothing is recorded, and `out` (the engine needs one to run) is opened but gets silence.
pub fn gate(mic: &str, secs: f32, ai: f32, at: &str, out: &str) -> Res<()> {
    use crate::{engine::*, mic::Threshold};
    let m = inputs().into_iter().find(|i| i.name.contains(mic)).ok_or("no such mic")?;
    let mut e = engine_on(out)?;
    {
        let mut p = e.shared.params.lock().unwrap();
        p.master = [0.0, 1.0];
        p.ch[crate::model::MIC].gain = [0.0, 1.0];
    }
    let at = at.parse().map_or(Threshold::Auto, Threshold::Db);
    *e.shared.mic.lock().unwrap() = crate::mic::Knobs { echo: true, ai, gate: Some(at), ..Default::default() };
    e.send(Ctl::Mic(m.id));
    for i in 0..(secs * 4.0) as u32 {
        thread::sleep(Duration::from_millis(250));
        let [level, t] = e.shared.take_gate().map(|v| v.map_or("-".into(), |v| format!("{v:.0}")));
        println!("{:5.2} s  level {level:>4}  opens at {t:>4}  {}  others get {:.0} dB", i as f32 / 4.0, if e.shared.gate_open.load(std::sync::atomic::Ordering::Relaxed) { "OPEN" } else { "muted" }, 20.0 * e.shared.take_peak(crate::model::MIC, 1).max(1e-6).log10());
    }
    println!("{}  error {:?}", m.name, e.shared.error.lock().unwrap());
    e.stop();
    Ok(())
}

/// `played` is what the speaker played meanwhile, raw stereo, or nothing. Its clock runs `ppm` millionths faster
/// than the mic's, and the time stamps jump around by 0.3 ms like real ones.
/// A whole recording through the mic chain. Raw 48 kHz mono f32 files. `gate` is off, auto or dB.
pub fn micfile(from: &str, to: &str, [ai, background, impact, even]: [f32; 4], gate: &str, played: &str, ppm: f32) -> Res<()> {
    use crate::mic::{Chain, Knobs, Threshold};
    let x: Vec<f32> = std::fs::read(from)?.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
    let mut st: Vec<f32> = x.iter().flat_map(|s| [*s; 2]).collect();
    let heard: Vec<f32> = if played.is_empty() { Vec::new() } else { std::fs::read(played)?.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect() };
    let (mut out, ear) = crate::echo::pair();
    let echo = !heard.is_empty();
    let mut chain = Chain::new(echo.then(|| ear), if ai + background + impact > 0.0 { Some(crate::denoise::Denoise::new()?) } else { None });
    let gate = match gate {
        "off" => None,
        "auto" => Some(Threshold::Auto),
        db => Some(Threshold::Db(db.parse()?)),
    };
    let t = std::time::Instant::now();
    let (mut open, mut last) = (0usize, 0.0);
    for (i, c) in st.chunks_mut(960).enumerate() {
        // The output thread is always some blocks ahead of the speaker.
        for j in if i == 0 { 0..3 } else { i + 2..i + 3 } {
            let when = 1e12 + j as f64 * 1e5 + ((j * 7919) % 61) as f64 * 100.0 - 3000.0;
            out.play(heard.get(j * 960..(j + 1) * 960).unwrap_or(&[0.0; 960]), when);
        }
        let v = chain.run(c, 1e12 + i as f64 * 1e5 * (1.0 + ppm as f64 * 1e-6), &Knobs { echo, ai, background, impact, gate, even });
        open += usize::from(v.open);
        last = v.threshold;
    }
    let cpu = t.elapsed().as_secs_f64() / (x.len() as f64 / 48000.0) * 100.0;
    println!("{cpu:.2} {:.0} {last:.0}", open as f32 * 48000.0 / x.len() as f32);
    Ok(std::fs::write(to, st.chunks_exact(2).flat_map(|f| f[0].to_le_bytes()).collect::<Vec<_>>())?)
}

/// Our noise cancelling on a known voice plus known noise. Raw 48 kHz mono f32 files.
pub fn noise(clean: &str, noise: &str) -> Res<()> {
    let load = |p: &str| -> Res<Vec<f32>> { Ok(std::fs::read(p)?.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect()) };
    let (voice, noise) = (load(clean)?, load(noise)?);
    let mixed: Vec<f32> = voice.iter().zip(&noise).map(|(v, n)| v + n).collect();
    let db = |v: &[f32]| 10.0 * (v.iter().map(|s| (*s as f64).powi(2)).sum::<f64>() / v.len().max(1) as f64).max(1e-14).log10();
    // How much of `x` is the clean voice, against everything else.
    let quality = |x: &[f32], v: &[f32]| {
        let dot = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(p, q)| *p as f64 * *q as f64).sum::<f64>();
        let g = dot(x, v) / dot(v, v);
        let (mut s, mut e) = (0.0, 0.0);
        for (p, q) in x.iter().zip(v) {
            s += (g * *q as f64).powi(2);
            e += (*p as f64 - g * *q as f64).powi(2);
        }
        10.0 * (s / e).log10()
    };
    for strength in [0.5, 1.0] {
        let mut d = crate::denoise::Denoise::new()?;
        let mut st: Vec<f32> = mixed.iter().flat_map(|s| [*s; 2]).collect();
        let t = std::time::Instant::now();
        st.chunks_mut(960).for_each(|c| d.run(c, crate::denoise::Work::All(strength)));
        let cpu = t.elapsed().as_secs_f64() / (mixed.len() as f64 / 48000.0) * 100.0;
        let out: Vec<f32> = st.chunks_exact(2).map(|f| f[0]).collect();
        // Find the real delay instead of trusting the docs.
        let lag = (0..2400).step_by(8).max_by(|a, b| quality(&out[*a + 48000..], &voice[48000..]).total_cmp(&quality(&out[*b + 48000..], &voice[48000..]))).unwrap();
        let out = &out[lag..];
        let gaps: Vec<usize> = (100..out.len() / 480).filter(|i| db(&voice[i * 480..(i + 1) * 480]) < -70.0).collect();
        let level = |x: &[f32]| db(&gaps.iter().flat_map(|i| x[i * 480..(i + 1) * 480].iter().copied()).collect::<Vec<_>>());
        println!(
            "strength {strength}: noise between words {:.0} dB -> {:.0} dB   voice against noise {:.1} dB -> {:.1} dB   adds {:.0} ms   cpu {cpu:.1}% of one core",
            level(&mixed),
            level(out),
            quality(&mixed[48000..], &voice[48000..]),
            quality(&out[48000..], &voice[48000..]),
            lag as f32 / 48.0
        );
    }
    Ok(())
}

/// Which preset would each installed Steam game get?
pub fn games() -> Res<()> {
    let (_, lib) = crate::model::Config::load(&[]);
    let names: Vec<String> = lib.presets.iter().filter(|p| p.0 == crate::model::GAME).map(|p| p.1.name.clone()).collect();
    println!("{} game links known", lib.games.len());
    for root in [r"C:\Program Files (x86)\Steam", r"F:\SteamLibrary", r"D:\SteamLibrary", r"W:\SteamLibrary", r"C:\SteamLibrary"] {
        let Ok(dirs) = std::fs::read_dir(format!(r"{root}\steamapps\common")) else { continue };
        for d in dirs.flatten() {
            let dir = d.file_name().to_string_lossy().to_string();
            let exe = format!(r"{root}\steamapps\common\{dir}\game.exe");
            println!("  {dir:<42} -> {}", crate::games::preset_for(&exe, &lib.games, &names).unwrap_or_else(|| "-".into()));
        }
    }
    for exe in [r"C:\Nexon\Library\maplestory\appdata\MapleStory.exe", r"F:\osu!\osu!.exe", r"C:\Games\Valorant.exe"] {
        println!("  {:<42} -> {}", exe, crate::games::preset_for(exe, &lib.games, &names).unwrap_or_else(|| "-".into()));
    }
    Ok(())
}

/// Who is using a microphone right now?
pub fn listeners() -> Res<()> {
    crate::engine::listeners().iter().for_each(|(who, mic)| println!("{mic} <- {who}"));
    Ok(())
}

/// Plays a file into one device while recording another. Raw 48 kHz mono f32 files.
pub fn through(into: &str, from: &str, file: &str, out: &str) -> Res<()> {
    let x: Vec<f32> = std::fs::read(file)?.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
    let secs = x.len() as f32 / 48000.0;
    let from = from.to_string();
    let rec = thread::spawn(move || {
        let _ = initialize_mta();
        find(&from, Direction::Capture).and_then(|d| Ok(d.get_iaudioclient()?)).and_then(|c| record(c, secs + 1.5)).map_err(|e| e.to_string())
    });
    thread::sleep(Duration::from_millis(500));
    let mut c = find(into, Direction::Render)?.get_iaudioclient()?;
    c.initialize_client(&fmt48(), Direction::Render, StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: 0 }, None)?;
    let (ev, r) = (c.set_get_eventhandle()?, c.get_audiorenderclient()?);
    c.start_stream()?;
    let mut n = 0;
    while n < x.len() {
        let k = (c.get_available_space_in_frames()? as usize).min(x.len() - n);
        let b: Vec<u8> = x[n..n + k].iter().flat_map(|s| [s.to_le_bytes(), s.to_le_bytes()].concat()).collect();
        r.write_to_device(&b, None)?;
        n += k;
        let _ = ev.wait_for_event(100);
    }
    let rec = rec.join().unwrap()?;
    c.stop_stream()?;
    std::fs::write(out, rec.iter().flat_map(|s| s.1.to_le_bytes()).collect::<Vec<u8>>())?;
    println!("{} s recorded, peak {:.3}", rec.len() / 48000, peak(&rec));
    Ok(())
}

/// Log sweep into one output, recorded at another. Writes raw 48 kHz mono f32.
pub fn sweep(into: &str, at: &str, amp: f32, out: &str, lead: f32) -> Res<()> {
    const SECS: f32 = 6.0;
    let rec = spawn_rec(at, SECS + lead + 1.6);
    thread::sleep(Duration::from_millis(500));
    let mut c = find(into, Direction::Render)?.get_iaudioclient()?;
    c.initialize_client(&fmt48(), Direction::Render, StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: 0 }, None)?;
    let (ev, r) = (c.set_get_eventhandle()?, c.get_audiorenderclient()?);
    let total = (SECS * 48000.0) as usize;
    let ratio = (22000f64 / 15.0).ln();
    let x: Vec<f32> = (0..total)
        .map(|i| {
            let t = i as f64 / total as f64;
            let phase = std::f64::consts::TAU * 15.0 * SECS as f64 / ratio * ((t * ratio).exp() - 1.0);
            let fade = (t * 60.0).min((1.0 - t) * 200.0).min(1.0);
            (phase.sin() * fade) as f32 * amp
        })
        .collect();
    c.start_stream()?;
    // Time for our engine to pick this process up first.
    for _ in 0..(lead * 100.0) as u32 {
        let k = c.get_available_space_in_frames()? as usize;
        r.write_to_device(&vec![0u8; k * 8], None)?;
        let _ = ev.wait_for_event(100);
    }
    let mut n = 0;
    while n < total {
        let k = (c.get_available_space_in_frames()? as usize).min(total - n);
        let b: Vec<u8> = x[n..n + k].iter().flat_map(|s| [s.to_le_bytes(), s.to_le_bytes()].concat()).collect();
        r.write_to_device(&b, None)?;
        n += k;
        let _ = ev.wait_for_event(100);
    }
    let rec = rec.join().unwrap()?;
    c.stop_stream()?;
    let raw = |v: &mut dyn Iterator<Item = f32>| v.flat_map(|s| s.to_le_bytes()).collect::<Vec<u8>>();
    std::fs::write(format!("{out}.in"), raw(&mut x.iter().copied()))?;
    std::fs::write(format!("{out}.out"), raw(&mut rec.iter().map(|s| s.1)))?;
    println!("{into}: peak {:.3}", peak(&rec));
    Ok(())
}

/// The same sweep through our engine, with his saved settings for one channel and output.
pub fn oursweep(ch: usize, slot: usize, at: &str, out: &str) -> Res<()> {
    use crate::engine::*;
    let (mut cfg, _) = crate::model::Config::load(&outputs());
    cfg.active = slot;
    let mut e = engine_on(at)?;
    *e.shared.params.lock().unwrap() = cfg.params();
    let exe = std::env::current_exe()?.with_file_name("tone-child.exe");
    std::fs::copy(std::env::current_exe()?, &exe)?;
    let mut child = Command::new(&exe).args(["sweep", SILENT_DEVICE, at, "0.03", out, "4"]).spawn()?;
    thread::sleep(Duration::from_millis(900));
    e.send(Ctl::Assign { exe: exe.to_string_lossy().replace('/', "\\"), ch: Some(ch) });
    child.wait()?;
    e.stop();
    println!("{} on output {slot}, bass {}", cfg.eq[ch][slot].name, cfg.eq[ch][slot].bass);
    Ok(())
}

/// A separate app that clicks twice a second and notes when it handed each click to Windows.
pub fn clicker(dev: &str, secs: f32, amp: f32, log: &str) -> Res<()> {
    let mut c = match dev {
        "default" => AudioClient::new_default_device_client(Direction::Render)?,
        _ => find(dev, Direction::Render)?.get_iaudioclient()?,
    };
    c.initialize_client(&fmt48(), Direction::Render, StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: 0 }, None)?;
    let (ev, r) = (c.set_get_eventhandle()?, c.get_audiorenderclient()?);
    c.start_stream()?;
    let (mut n, mut times) = (0usize, String::new());
    while n < (secs * 48000.0) as usize {
        let k = c.get_available_space_in_frames()? as usize;
        let now = now_100ns();
        let mut b = Vec::with_capacity(k * 8);
        for i in 0..k {
            let at = (n + i) % 24000;
            if at == 12000 {
                times.push_str(&format!("{}\n", now + i as f64 * 1e7 / 48000.0));
            }
            let s = if (12000..12240).contains(&at) { ((at - 12000) as f32 * 2000.0 * std::f32::consts::TAU / 48000.0).sin() * amp } else { 0.0 };
            b.extend_from_slice(&s.to_le_bytes());
            b.extend_from_slice(&s.to_le_bytes());
        }
        r.write_to_device(&b, None)?;
        std::fs::write(log, &times)?;
        n += k;
        let _ = ev.wait_for_event(200);
    }
    Ok(())
}

/// When the clicks arrive after being sent: the middle of all clicks, so one-off noises drop out.
fn arrival(rec: &[(f64, f32)], sent: &[f64]) -> Option<(f64, usize, f32)> {
    const STEP: usize = 12;
    const WIN: usize = 144;
    const LEN: usize = 1200;
    let mut all: Vec<Vec<f32>> = Vec::new();
    for s in sent {
        let i0 = rec.partition_point(|x| x.0 < *s);
        if i0 == 0 || i0 + LEN * STEP + WIN > rec.len() {
            continue;
        }
        let skew = ((rec[i0].0 - s) / 1e7 * 48000.0) as f32;
        if skew > 48.0 {
            continue;
        }
        let env = (0..LEN).map(|j| {
            let (mut re, mut im) = (0.0, 0.0);
            for k in 0..WIN {
                let a = k as f32 * 2000.0 * std::f32::consts::TAU / 48000.0;
                let x = rec[i0 + j * STEP + k].1;
                re += x * a.cos();
                im += x * a.sin();
            }
            (re * re + im * im).sqrt() / WIN as f32
        });
        all.push(env.collect());
    }
    if all.len() < 6 {
        return None;
    }
    let mid: Vec<f32> = (0..LEN)
        .map(|j| {
            let mut v: Vec<f32> = all.iter().map(|e| e[j]).collect();
            v.sort_by(|a, b| a.total_cmp(b));
            v[v.len() / 2]
        })
        .collect();
    let top = mid.iter().fold(0f32, |m, x| m.max(*x));
    let mut quiet = mid.clone();
    quiet.sort_by(|a, b| a.total_cmp(b));
    let at = mid.iter().position(|x| *x > top * 0.5)?;
    Some(((at * STEP) as f64 / 48.0, all.len(), top / quiet[quiet.len() / 2].max(1e-9)))
}

/// The first 200 ms after each click, one after the other, for `tools/wave_chart.py`.
fn save_clicks(rec: &[(f64, f32)], sent: &[f64], file: &str) -> Res<()> {
    const LEN: usize = 9600;
    let from = |s: &f64| Some(rec.partition_point(|x| x.0 < *s)).filter(|i| *i > 0 && i + LEN <= rec.len() && rec[*i].0 - s < 10_000.0);
    let bytes: Vec<u8> = sent.iter().filter_map(from).flat_map(|i| rec[i..i + LEN].iter().flat_map(|x| x.1.to_le_bytes())).collect();
    Ok(std::fs::write(file, bytes)?)
}

/// True delay through the air: an earbud held against a microphone. Same app, five routes.
/// With a folder in `keep`, the recorded clicks stay there.
pub fn air(out: &str, mic: &str, amp: f32, keep: &str) -> Res<()> {
    use crate::{engine::*, policy};
    const SECS: f32 = 10.0;
    // Tells a leftover guard that someone is in charge, or it gives our test app away.
    let _lock = policy::lock_main().ok_or("close the window first")?;
    let exe = std::env::current_exe()?.with_file_name("tone-child.exe");
    std::fs::copy(std::env::current_exe()?, &exe)?;
    let name = exe.to_string_lossy().replace('/', "\\");
    let log = std::env::temp_dir().join("siphon-clicks.txt");
    let id = find(out, Direction::Render)?.get_id()?;
    let sonar = find("Sonar - Gaming", Direction::Render)?.get_id()?;
    let silent = find(SILENT_DEVICE, Direction::Render)?.get_id()?;
    let others = silent_others().ok_or("no silent device for the other apps")?.id.clone();
    let mut base = None;
    for (what, to, ours) in [("Windows alone", &id, None), ("Sonar", &sonar, None), ("ours, Game", &silent, Some((false, 0))), ("ours, Game, low latency", &silent, Some((true, 0))), ("ours, Media, low latency", &others, Some((true, 2)))] {
        let mut e = ours.map(|(direct, _)| {
            let e = Engine::start();
            e.shared.params.lock().unwrap().master = [1.0, 0.0];
            e.send(Ctl::Output { id: id.clone(), direct });
            e
        });
        let launch = || Command::new(&exe).args(["clicker", "default", "60", &amp.to_string(), &log.to_string_lossy()]).spawn();
        // Every route gets a fresh app that starts where it belongs, like a game would.
        let mut first = launch()?;
        thread::sleep(Duration::from_millis(700));
        policy::set(first.id(), &std::array::from_fn(|_| policy::long_id(to)))?;
        first.kill()?;
        first.wait()?;
        let mut child = launch()?;
        thread::sleep(Duration::from_millis(700));
        if let (Some(e), Some((_, ch))) = (&e, ours) {
            e.send(Ctl::Assign { exe: name.clone(), ch: Some(ch) });
        }
        thread::sleep(Duration::from_millis(5000));
        let rec = record(find(mic, Direction::Capture)?.get_iaudioclient()?, SECS)?;
        let sent: Vec<f64> = std::fs::read_to_string(&log)?.lines().filter_map(|l| l.parse().ok()).collect();
        if let Some(e) = &e {
            e.send(Ctl::Assign { exe: name.clone(), ch: None });
            thread::sleep(Duration::from_millis(700));
        }
        policy::set(child.id(), &Default::default())?;
        child.kill()?;
        child.wait()?;
        match arrival(&rec, &sent) {
            Some((m, n, clear)) if clear > 4.0 => {
                let b = *base.get_or_insert(m);
                println!("{what:<25} {m:>6.1} ms from app to ear   adds {:>5.1} ms   ({n} clicks, {clear:.0}x above the room)", m - b);
                if !keep.is_empty() {
                    std::fs::create_dir_all(keep)?;
                    save_clicks(&rec, &sent, &format!("{keep}/{} {m:.1}.f32", what.replace(',', "")))?;
                }
            }
            r => println!("{what:<25} not heard clearly {r:?}"),
        }
        if let Some(e) = e.as_mut() {
            use std::sync::atomic::Ordering::Relaxed as R;
            println!("{:<25} really direct: {}   our own reading {:.1} ms   dropouts {}   {:?}", "", e.shared.direct.load(R), e.shared.delay.load(R).max(e.shared.delay_game.load(R)) as f32 / 10.0, e.shared.gaps.load(R), e.shared.error.lock().unwrap());
            e.stop();
        }
    }
    Ok(())
}

/// Records the raw mic and Sonar's cleaned mic together, then cleans the raw one ourselves.
pub fn talk(mic: &str, secs: f32, dir: &str) -> Res<()> {
    std::fs::create_dir_all(dir)?;
    let take = |name: &str| {
        let name = name.to_string();
        thread::spawn(move || {
            let _ = initialize_mta();
            find(&name, Direction::Capture).and_then(|d| Ok(d.get_iaudioclient()?)).and_then(|c| record(c, secs)).map_err(|e| e.to_string())
        })
    };
    let (raw, sonar) = (take(mic), take("Sonar - Microphone"));
    let (raw, sonar) = (raw.join().unwrap()?, sonar.join().unwrap()?);
    let save = |n: &str, v: &mut dyn Iterator<Item = f32>| std::fs::write(format!("{dir}/{n}.f32"), v.flat_map(|s| s.to_le_bytes()).collect::<Vec<u8>>());
    save("raw", &mut raw.iter().map(|s| s.1))?;
    save("sonar", &mut sonar.iter().map(|s| s.1))?;
    for s in [0.5f32, 1.0] {
        let mut st: Vec<f32> = raw.iter().flat_map(|x| [x.1; 2]).collect();
        let mut d = crate::denoise::Denoise::new()?;
        st.chunks_mut(960).for_each(|c| d.run(c, crate::denoise::Work::All(s)));
        save(&format!("ours{}", (s * 100.0) as u32), &mut st.chunks_exact(2).map(|f| f[0]))?;
    }
    println!("recorded {} s, raw peak {:.3}, Sonar peak {:.3}", raw.len() / 48000, peak(&raw), peak(&sonar));
    Ok(())
}

/// Where the time goes before we even have the sound: app -> silent device -> our hands.
pub fn chain(devs: &[&str]) -> Res<()> {
    use crate::policy;
    let exe = std::env::current_exe()?.with_file_name("tone-child.exe");
    std::fs::copy(std::env::current_exe()?, &exe)?;
    let log = std::env::temp_dir().join("siphon-clicks.txt");
    for dev in devs {
        let id = find(dev, Direction::Render)?.get_id()?;
        let launch = || Command::new(&exe).args(["clicker", "default", "40", "0.02", &log.to_string_lossy()]).spawn();
        let mut first = launch()?;
        thread::sleep(Duration::from_millis(700));
        policy::set(first.id(), &std::array::from_fn(|_| policy::long_id(&id)))?;
        first.kill()?;
        first.wait()?;
        let mut child = launch()?;
        thread::sleep(Duration::from_millis(1500));
        let ep = find(dev, Direction::Render)?.get_iaudioclient()?;
        let pid = child.id();
        let a = thread::spawn(move || {
            let _ = initialize_mta();
            record_arrival(AudioClient::new_application_loopback_client(pid, true).unwrap(), 8.0).map_err(|e| e.to_string())
        });
        let (ea, es, esz) = record_arrival(ep, 8.0)?;
        let (aa, ast, asz) = a.join().unwrap()?;
        let sent: Vec<f64> = std::fs::read_to_string(&log)?.lines().filter_map(|l| l.parse().ok()).collect();
        policy::set(child.id(), &Default::default())?;
        child.kill()?;
        child.wait()?;
        // Arrival times repeat within a block, so line samples up by their stamp and add the block's lateness.
        let late = |arr: &[(f64, f32)], st: &[(f64, f32)]| {
            let mut v: Vec<f64> = arr.iter().zip(st).map(|(a, s)| (a.0 - s.0) / 1e4).collect();
            v.sort_by(|a, b| a.total_cmp(b));
            v[v.len() / 2]
        };
        let show = |x: &[(f64, f32)]| arrival(x, &sent).map_or(f64::NAN, |r| r.0);
        println!(
            "{:<26} app grab: click stamped {:.1} ms after the app sent it, in hand about {:.1} ms later (blocks {}) | whole device: stamped {:.1}, in hand {:.1} later (blocks {})",
            &dev[..dev.len().min(26)],
            show(&ast),
            late(&aa, &ast),
            asz[asz.len() / 2],
            show(&es),
            late(&ea, &es),
            esz[esz.len() / 2]
        );
    }
    Ok(())
}

/// How loud is a microphone right now? Keeps nothing.
pub fn loud(mic: &str) -> Res<()> {
    let r = record(find(mic, Direction::Capture)?.get_iaudioclient()?, 2.0)?;
    println!("{mic}: loudest {:.4}", peak(&r));
    Ok(())
}

/// Is direct mode woken in time on this device, with blocks of `times` the shortest? Silent.
pub fn late(out: &str, secs: f32, times: i64, how: &str) -> Res<()> {
    let id = find(out, Direction::Render)?.get_id()?;
    println!("{}", crate::engine::lateness(&id, secs, times, how).map_err(|e| e.to_string())?);
    Ok(())
}

/// The delay from `a` to `m`, in ms, for 4 s around each `hop` of 2 s, and how clear it is. Skipped sound changes it
/// for good.
fn delays(a: &[f32], m: &[f32]) -> Vec<(usize, f32, f32)> {
    use realfft::num_complex::Complex32;
    const WIN: usize = 1 << 15;
    let mut plan = realfft::RealFftPlanner::<f32>::new();
    let (fwd, back) = (plan.plan_fft_forward(WIN * 2), plan.plan_fft_inverse(WIN * 2));
    let spec = |v: &[f32]| {
        let (mut x, mut y) = (vec![0f32; WIN * 2], fwd.make_output_vec());
        x[..v.len()].copy_from_slice(v);
        let _ = fwd.process(&mut x, &mut y);
        y
    };
    let part: Vec<Vec<Complex32>> = (0..a.len().saturating_sub(WIN * 2) / 24000).map(|k| {
        let (x, y) = (spec(&a[k * 24000..k * 24000 + WIN]), spec(&m[k * 24000..k * 24000 + WIN * 2]));
        x.iter().zip(&y).enumerate().map(|(i, (x, y))| {
            let (z, hz) = (x.conj() * y, i as f32 * 48000.0 / (WIN * 2) as f32);
            if (300.0..8000.0).contains(&hz) { z / (z.norm() + 1e-9) } else { Complex32::default() }
        }).collect()
    }).collect();
    (0..part.len().saturating_sub(7)).step_by(4).map(|k| {
        let mut sum = fwd.make_output_vec();
        part[k..k + 8].iter().for_each(|p| sum.iter_mut().zip(p).for_each(|(s, v)| *s += v));
        let mut r = back.make_output_vec();
        let _ = back.process(&mut sum, &mut r);
        let best = (0..WIN).max_by(|i, j| r[*i].abs().total_cmp(&r[*j].abs())).unwrap();
        let noise = (r[..WIN].iter().map(|v| v * v).sum::<f32>() / WIN as f32).sqrt();
        ((k + 4) * 24000, best as f32 / 48.0, r[best].abs() / noise.max(1e-9))
    }).collect()
}

/// Loudness of the high part of a sound, where a room rings least, in dB per 5 ms.
fn high_part(r: &[(f64, f32)], t0: f64, steps: usize) -> Vec<f32> {
    let (mut low, mut sum) = ([0f32; 2], vec![(0f32, 0u32); steps]);
    for (t, s) in r {
        low[0] += (s - low[0]) * 0.23;
        let a = s - low[0];
        low[1] += (a - low[1]) * 0.23;
        let b = a - low[1];
        let i = (t - t0) / 50_000.0;
        if i >= 0.0 && (i as usize) < steps {
            sum[i as usize].0 += b * b;
            sum[i as usize].1 += 1;
        }
    }
    sum.iter().map(|(p, n)| 10.0 * (p / (*n).max(1) as f32 + 1e-12).log10()).collect()
}

/// Collects one sound without a break, the last half minute of it.
fn keep_on(from: Option<u32>, id: String) -> std::sync::Arc<std::sync::Mutex<Vec<(f64, f32)>>> {
    let all: std::sync::Arc<std::sync::Mutex<Vec<(f64, f32)>>> = Default::default();
    let to = all.clone();
    thread::spawn(move || {
        let _ = initialize_mta();
        let go = || -> Res<()> {
            let mut c = match from {
                Some(pid) => AudioClient::new_application_loopback_client(pid, true)?,
                None => DeviceEnumerator::new()?.get_device(&id)?.get_iaudioclient()?,
            };
            c.initialize_client(&fmt48(), Direction::Capture, StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: 0 }, None)?;
            let (ev, cap) = (c.set_get_eventhandle()?, c.get_audiocaptureclient()?);
            c.start_stream()?;
            let mut buf = vec![0u8; 48000 * 8];
            loop {
                let _ = ev.wait_for_event(100);
                while cap.get_next_packet_size()?.unwrap_or(0) > 0 {
                    let (n, info) = cap.read_from_device(&mut buf)?;
                    let mut v = to.lock().unwrap();
                    for i in 0..n as usize {
                        let one = |k: usize| -> Res<f32> { Ok(f32::from_le_bytes(buf[i * 8 + k..i * 8 + k + 4].try_into()?)) };
                        v.push((info.timestamp as f64 + i as f64 * 1e7 / 48000.0, (one(0)? + one(4)?) * 0.5));
                    }
                    let old = v.len().saturating_sub(48000 * 30);
                    if old > 48000 {
                        v.drain(..old);
                    }
                }
            }
        };
        if let Err(e) = go() {
            eprintln!("{e}")
        }
    });
    all
}

/// Listens without a break: does the speaker go quiet while the app plays on? One line per find, and one a minute.
/// Only times and loudness are written, never sound.
pub fn ear(pid: u32, mic: &str, minutes: f32, log: &str) -> Res<()> {
    use std::io::Write;
    let id = find(mic, Direction::Capture)?.get_id()?;
    let (app, ear) = (keep_on(Some(pid), String::new()), keep_on(None, id));
    // UTC+8, only for the log.
    let wall = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs_f64() + 8.0 * 3600.0;
    let clock = |t: f64| {
        let s = t.rem_euclid(86400.0);
        format!("{:02}:{:02}:{:04.1}", s as u32 / 3600, s as u32 / 60 % 60, s % 60.0)
    };
    let (start, mut told, mut holed, mut lines) = (std::time::Instant::now(), 0f64, 0f64, 0);
    let (mut curve, mut timed) = ([0f64; 2], 0f64);
    while start.elapsed().as_secs_f32() < minutes * 60.0 {
        thread::sleep(Duration::from_secs(10));
        let (a, m) = (app.lock().unwrap().clone(), ear.lock().unwrap().clone());
        if a.len() < 48000 * 20 || m.len() < 48000 * 20 {
            continue;
        }
        let (qpc, now) = (now_100ns(), wall());
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(log)?;
        // Both loudness curves, 10 ms a step: seconds of the day, which one, dB.
        let mut all = std::io::BufWriter::new(std::fs::OpenOptions::new().create(true).append(true).open(format!("{log}.csv"))?);
        for (k, v) in [&a, &m].into_iter().enumerate() {
            for part in v.chunks_exact(480).filter(|p| p[0].0 > curve[k]) {
                let p = part.iter().map(|s| s.1 * s.1).sum::<f32>() / 480.0;
                writeln!(all, "{:.2},{k},{:.1}", (now - (qpc - part[0].0) / 1e7).rem_euclid(86400.0), 10.0 * (p + 1e-12).log10())?;
            }
            curve[k] = v[v.len() / 480 * 480 - 1].0;
        }
        // Nothing at all for a moment, in the middle of loud sound: the app did not deliver in time.
        let mut run = 0;
        for (i, s) in a.iter().enumerate() {
            if s.1.abs() < 1e-7 {
                run += 1;
                continue;
            }
            if (96..48000).contains(&run) && i > run + 480 && i + 480 < a.len() {
                let (before, after) = (peak(&a[i - run - 480..i - run]), peak(&a[i..i + 480]));
                let at = now - (qpc - s.0) / 1e7;
                if before > 0.01 && after > 0.01 && at > holed {
                    // Does it go on where it stopped? The step across the hole against a usual step.
                    let step = (i..i + 240).map(|k| (a[k + 1].1 - a[k].1).abs()).sum::<f32>() / 240.0;
                    let over = (s.1 - a[i - run - 1].1).abs() / step.max(1e-6);
                    writeln!(f, "{} HOLE of {:.1} ms in the app's own sound, step across it {over:.1} x usual", clock(at), run as f32 / 48.0)?;
                    holed = at;
                }
            }
            run = 0;
        }
        let t0 = a[0].0.max(m[0].0);
        let even = |r: &[(f64, f32)]| {
            let mut v = vec![0f32; 48000 * 30];
            for (t, s) in r {
                let i = ((t - t0) / 1e7 * 48000.0).round();
                if i >= 0.0 && (i as usize) < v.len() {
                    v[i as usize] = *s;
                }
            }
            v
        };
        let mut all = std::fs::OpenOptions::new().create(true).append(true).open(format!("{log}.lag"))?;
        for (at, ms, clear) in delays(&even(&a), &even(&m)) {
            let t = t0 + at as f64 / 48000.0 * 1e7;
            if t > timed + 1.9e7 {
                writeln!(all, "{},{ms:.2},{clear:.1}", clock(now - (qpc - t) / 1e7))?;
                timed = t;
            }
        }
        let steps = ((a[a.len() - 1].0.min(m[m.len() - 1].0) - t0) / 50_000.0) as usize;
        if steps < 2000 {
            continue;
        }
        let (a, m) = (high_part(&a, t0, steps), high_part(&m, t0, steps));
        let mean = |v: &[f32]| v.iter().sum::<f32>() / v.len() as f32;
        // Where the two loudness curves fit best, 0 to 500 ms.
        let n = steps - 100;
        let fit = |lag: usize| {
            let (x, y) = (&a[..n], &m[lag..lag + n]);
            let (mx, my) = (mean(x), mean(y));
            let (mut xy, mut xx, mut yy) = (0.0, 0.0, 0.0);
            for (x, y) in x.iter().zip(y) {
                (xy, xx, yy) = (xy + (x - mx) * (y - my), xx + (x - mx).powi(2), yy + (y - my).powi(2));
            }
            xy / (xx * yy).sqrt().max(1e-9)
        };
        let (lag, good) = (0..100).map(|l| (l, fit(l))).max_by(|x, y| x.1.total_cmp(&y.1)).unwrap();
        lines += 1;
        if lines % 6 == 1 {
            writeln!(f, "{} listening, {} ms later, fits {good:.2}, app {:.0} dB, mic {:.0} dB", clock(now), lag * 5, mean(&a), mean(&m))?;
        }
        let mut diff: Vec<f32> = (0..n).filter(|i| a[*i] > -60.0).map(|i| m[i + lag] - a[i]).collect();
        if good < 0.8 || diff.len() < n / 4 {
            continue;
        }
        diff.sort_by(|x, y| x.total_cmp(y));
        let usual = diff[diff.len() / 2];
        let (mut run, mut deep) = (0, 0f32);
        for i in 0..n {
            // The quietest of the last 20 ms, so a drum hit that is a moment off does not count.
            let should = (i.saturating_sub(3)..=i).map(|k| a[k]).fold(f32::MAX, f32::min) + usual;
            let low = m[i + lag] - should;
            if a[i] > -50.0 && low < -12.0 {
                (run, deep) = (run + 1, deep.min(low));
                continue;
            }
            let at = now - (qpc - (t0 + (i + lag) as f64 * 50_000.0)) / 1e7;
            if run >= 2 && at > told {
                writeln!(f, "{} QUIET for {} ms, {:.0} dB too low, the app played on", clock(at - run as f64 * 0.005), run * 5, -deep)?;
                told = at;
            }
            (run, deep) = (0, 0.0);
        }
    }
    Ok(())
}

/// How far a microphone's clock is off the PC's, in millionths: what it counts, and what its time stamps say.
pub fn clock(mic: &str, secs: f32) -> Res<()> {
    let (came, says, _) = record_arrival(find(mic, Direction::Capture)?.get_iaudioclient()?, secs)?;
    // The line under the arrivals: a block can come late, never early.
    let slope = |v: &[(f64, f32)]| {
        let part = v.len() / 4;
        let low = |from: usize| (from..from + part).step_by(48).map(|i| (v[i].0 / 1e7 - i as f64 / 48000.0, i)).min_by(|a, b| a.0.total_cmp(&b.0)).unwrap();
        let (a, b) = (low(48000), low(v.len() - part));
        (b.0 - a.0) / ((b.1 - a.1) as f64 / 48000.0) * 1e6
    };
    println!("{mic}: by arrival {:+.0} ppm, by its time stamps {:+.0} ppm", slope(&came), slope(&says));
    Ok(())
}

/// Does the speaker skip by itself? Compares what an app plays with what the mic hears, and prints the delay over
/// time. Also looks for holes in the app's own sound. Keeps nothing.
pub fn slip(pid: u32, mic: &str, secs: f32) -> Res<()> {
    use realfft::num_complex::Complex32;
    const WIN: usize = 1 << 15;
    let id = find(mic, Direction::Capture)?.get_id()?;
    let ear = thread::spawn(move || {
        let _ = initialize_mta();
        record_arrival(DeviceEnumerator::new().unwrap().get_device(&id).unwrap().get_iaudioclient().unwrap(), secs).map(|r| r.1).map_err(|e| e.to_string())
    });
    let (_, app, _) = record_arrival(AudioClient::new_application_loopback_client(pid, true)?, secs)?;
    let ear = ear.join().unwrap()?;
    // Both on one even time line, by their own stamps.
    let t0 = app[0].0.max(ear[0].0);
    let even = |r: &[(f64, f32)]| {
        let mut v = vec![0f32; (secs * 48000.0) as usize];
        for (t, s) in r {
            let i = ((t - t0) / 1e7 * 48000.0).round();
            if i >= 0.0 && (i as usize) < v.len() { v[i as usize] = *s }
        }
        v
    };
    println!("{} and {} frames, app loudest {:.3}, mic loudest {:.3}", app.len(), ear.len(), peak(&app), peak(&ear));
    let (a, m) = (even(&app), even(&ear));
    let mut run = 0;
    for (i, s) in app.iter().enumerate() {
        if s.1 == 0.0 { run += 1; continue }
        if (48..24000).contains(&run) && i > run + 480 {
            let before = peak(&app[i - run - 480..i - run]);
            if before > 0.01 { println!("hole in the app's own sound: {:.1} ms at {:.2} s, {before:.3} before it", run as f32 / 48.0, (s.0 - t0) / 1e7) }
        }
        run = 0;
    }
    let mut plan = realfft::RealFftPlanner::<f32>::new();
    let (fwd, back) = (plan.plan_fft_forward(WIN * 2), plan.plan_fft_inverse(WIN * 2));
    let spec = |v: &[f32]| {
        let mut x = vec![0f32; WIN * 2];
        x[..v.len()].copy_from_slice(v);
        let mut y = fwd.make_output_vec();
        let _ = fwd.process(&mut x, &mut y);
        y
    };
    // The beat fits in many places, but only the truth fits all the time. So: everything together, for every drift.
    let starts: Vec<usize> = (0..a.len().saturating_sub(WIN * 2)).step_by(WIN / 2).collect();
    let fits: Vec<Vec<f32>> = starts.iter().map(|&at| {
        let (x, y) = (spec(&a[at..at + WIN]), spec(&m[at..at + WIN * 2]));
        let mut c: Vec<Complex32> = x.iter().zip(&y).enumerate().map(|(k, (x, y))| {
            let (z, hz) = (x.conj() * y, k as f32 * 48000.0 / (WIN * 2) as f32);
            if (300.0..6000.0).contains(&hz) { z / (z.norm() + 1e-9) } else { Complex32::default() }
        }).collect();
        let mut r = back.make_output_vec();
        let _ = back.process(&mut c, &mut r);
        r.truncate(WIN);
        r
    }).collect();
    let try_all = |from: usize, to: usize| {
        let mut found: Vec<(f32, i32, usize)> = Vec::new();
        for ppm in (-200..=200).step_by(10) {
            let mut sum = vec![0f32; WIN];
            for (r, at) in fits[from..to].iter().zip(&starts[from..to]) {
                let off = ((*at - starts[from]) as f64 * ppm as f64 * 1e-6).round() as i64;
                for (l, s) in sum.iter_mut().enumerate() {
                    *s += r.get((l as i64 + off) as usize).copied().unwrap_or(0.0);
                }
            }
            let noise = (sum.iter().map(|v| v * v).sum::<f32>() / WIN as f32).sqrt();
            let best = (0..WIN).max_by(|i, j| sum[*i].abs().total_cmp(&sum[*j].abs())).unwrap();
            found.push((sum[best].abs() / noise, ppm, best));
        }
        found.sort_by(|a, b| b.0.total_cmp(&a.0));
        found
    };
    for f in try_all(0, fits.len()).iter().take(4) {
        println!("whole {secs:.0} s: delay {:7.2} ms at the start, drifting {:4} ppm, clear {:4.1}", f.2 as f32 / 48.0, f.1, f.0);
    }
    let third = fits.len() / 3;
    for i in 0..3 {
        let f = try_all(i * third, (i + 1) * third)[0];
        println!("part {}: delay {:7.2} ms, clear {:4.1}", i + 1, f.2 as f32 / 48.0, f.0);
    }
    Ok(())
}

/// How hard the limiter works on what an app plays right now, with the Media settings of each config file.
/// Silent, and keeps nothing.
pub fn pump(pid: u32, secs: f32, configs: &[&str]) -> Res<()> {
    use crate::dsp::{Chain, Limiter};
    let (_, rec, _) = record_arrival(AudioClient::new_application_loopback_client(pid, true)?, secs)?;
    println!("{:.1} s of sound, loudest {:.2}", rec.len() as f32 / 48000.0, peak(&rec));
    for file in configs {
        let c: crate::model::Config = serde_json::from_slice(&std::fs::read(file)?)?;
        let p = c.params();
        let (mut chain, mut lim) = (Chain::default(), Limiter::default());
        let (mut top, mut worst, mut over, mut dips, mut held) = (0f32, 0f32, [0usize; 3], 0, false);
        for block in rec.chunks(128) {
            let mut b: Vec<f32> = block.iter().flat_map(|x| [x.1, x.1]).collect();
            chain.eq(&mut b, &p.ch[2]);
            let mut out = vec![0f32; b.len()];
            top = top.max(chain.send(0, &b, &mut out, &p.ch[2]));
            let dry = out.clone();
            lim.run(&mut out);
            for (a, z) in dry.iter().zip(&out).step_by(2).filter(|(a, _)| a.abs() > 1e-3) {
                let down = 20.0 * (a / z).log10();
                worst = worst.max(down);
                over.iter_mut().zip([0.5, 3.0, 6.0]).for_each(|(n, l)| *n += usize::from(down > l));
                if down > 3.0 && !held { dips += 1 }
                held = if held { down > 1.5 } else { down > 3.0 };
            }
        }
        let part = over.map(|n| n as f32 * 100.0 / rec.len() as f32);
        println!("{:<28} peak {:5.2}   turned down at most {worst:4.1} dB   over 0.5 dB {:3.0}%  3 dB {:3.0}%  6 dB {:3.0}%   {:.1} dips a second", c.eq[2][c.active].name, top, part[0], part[1], part[2], dips as f32 / secs);
    }
    Ok(())
}

/// App to output without a microphone, for each lane and parking place. Normal mode only: direct mode can't be recorded.
pub fn lanes(out: &str, others: &[&str]) -> Res<()> {
    use crate::{engine::*, policy};
    use std::sync::atomic::Ordering::Relaxed as R;
    let _lock = policy::lock_main().ok_or("close the window first")?;
    let exe = std::env::current_exe()?.with_file_name("tone-child.exe");
    std::fs::copy(std::env::current_exe()?, &exe)?;
    let name = exe.to_string_lossy().replace('/', "\\");
    let log = std::env::temp_dir().join("siphon-clicks.txt");
    let id = find(out, Direction::Render)?.get_id()?;
    for (ch, park) in std::iter::once((0, SILENT_DEVICE)).chain(others.iter().map(|o| (2, *o))) {
        // Safe here: this process is the only one reading it, between engines.
        unsafe { if ch == 0 { std::env::remove_var("SIPHON_OTHERS") } else { std::env::set_var("SIPHON_OTHERS", park) } };
        let mut e = Engine::start();
        e.shared.params.lock().unwrap().master = [1.0, 0.0];
        e.send(Ctl::Output { id: id.clone(), direct: false });
        let mut child = Command::new(&exe).args(["clicker", "default", "60", "0.05", &log.to_string_lossy()]).spawn()?;
        thread::sleep(Duration::from_millis(700));
        e.send(Ctl::Assign { exe: name.clone(), ch: Some(ch) });
        thread::sleep(Duration::from_millis(2500));
        let g0 = e.shared.gaps.load(R);
        thread::sleep(Duration::from_millis(12000));
        let rec = spawn_rec(out, 8.0).join().unwrap()?;
        let sent: Vec<f64> = std::fs::read_to_string(&log)?.lines().filter_map(|l| l.parse().ok()).collect();
        let got = arrival(&rec, &sent);
        println!("{:<8} parked on {park:<26} {:>6.1} ms app to output   dropouts {} at start, {} after   {:?}", if ch == 0 { "Game" } else { "Media" }, got.map_or(f64::NAN, |g| g.0), g0, e.shared.gaps.load(R) - g0, e.shared.error.lock().unwrap());
        e.send(Ctl::Assign { exe: name.clone(), ch: None });
        thread::sleep(Duration::from_millis(800));
        child.kill()?;
        child.wait()?;
        e.stop();
    }
    Ok(())
}

/// Makes `cable` the default microphone the way the engine does, and gives the old one back. Calls on Default notice it.
/// With `leave` it stops half way, like a crash. The next run without it has to clean up.
pub fn standmic(cable: &str, his: &str, leave: bool) -> Res<()> {
    use crate::policy::{Side::Mic, defaults_now, stand_in, standing_in, step_back};
    let show = |when: &str| -> Res<()> {
        let names: Vec<String> = defaults_now(Mic)?.iter().map(|id| DeviceEnumerator::new().and_then(|e| e.get_device(id)?.get_friendlyname()).unwrap_or_default()).collect();
        println!("{when:<8} {names:?}  remembered: {}", standing_in(Mic).is_some());
        Ok(())
    };
    if cable.is_empty() || his.is_empty() {
        return Err("name the cable's microphone end and the real microphone".into());
    }
    let (ours, his) = (find(cable, Direction::Capture)?.get_id()?, find(his, Direction::Capture)?.get_id()?);
    show("before")?;
    let first = stand_in(Mic, &ours, std::slice::from_ref(&ours), &his).map_err(|e| e.to_string())?;
    show("ours")?;
    println!("changed: {first}, and when asked again: {}", stand_in(Mic, &ours, std::slice::from_ref(&ours), &his).map_err(|e| e.to_string())?);
    if !leave {
        step_back(Mic);
        show("after")?;
    }
    Ok(())
}

/// Windows' defaults back to real devices, so nothing depends on Sonar running.
/// Without names it only shows them. An empty name used to match the first device, and made that the default.
pub fn defaults(out: &str, mic: &str) -> Res<()> {
    for (name, dir) in [(out, Direction::Render), (mic, Direction::Capture)] {
        if !name.is_empty() {
            crate::policy::set_default(&find(name, dir)?.get_id()?)?;
        }
        let now = DeviceEnumerator::new()?.get_default_device_for_role(dir, Role::Communications)?.get_friendlyname()?;
        println!("default {}: {now}", if dir == Direction::Render { "output" } else { "mic" });
    }
    Ok(())
}
