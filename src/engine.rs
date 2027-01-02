//! The sound path: capture each assigned app -> channel EQ -> one output device.
//! Control thread owns routing; the render thread only mixes and never blocks.
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use wasapi::*;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::System::Threading::AvSetMmThreadCharacteristicsW;
use windows_core::w;

use crate::dsp::{Chain, ChanParams, Limiter};
use crate::policy::{self, Moved, Side};

pub const MIX: usize = 5; // game, chat, media, aux, mic
const MIC: usize = 4;
/// Stands in for a process id, so the mic can be a `Source` like any app.
const MIC_PID: u32 = u32::MAX;
const GAME_PID: u32 = u32::MAX - 1;
/// How much later an app grab hands over the sound than a device grab. Measured 2026-12-17.
const APP_GRAB_LATE_MS: f64 = 35.0;
/// Games are parked here and the whole device is grabbed: in hand ~16 ms after the app plays.
pub const SILENT_DEVICE: &str = "Steam Streaming Speakers";
/// Everything else is parked on the first of these and grabbed app by app, which takes Windows ~51 ms.
/// The optical socket: a real output with nothing plugged in. Steam's cable only when there is no such socket,
/// because then it can not be the virtual mic as well.
const SILENT_OTHERS: [&str; 2] = ["Realtek Digital Output", "Steam Streaming Microphone"];
const GAME: usize = 0;
const PERIOD: usize = 480;
/// Slack while a sound is starting up, then it shrinks to what is really needed.
const START_SLACK: usize = 480;
const CAST_QUEUE: usize = PERIOD * 2;
const MAX_BLOCK: usize = 4800;

type Res<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Clone, Copy, Default)]
pub struct Params {
    pub ch: [ChanParams; MIX],
    /// [what he hears, what others hear]
    pub master: [f32; 2],
}

#[derive(Clone, Debug)]
pub struct App {
    pub exe: String,
    pub name: String,
    pub playing: bool,
    pub ch: Option<usize>,
    /// The device its own settings send it to, when it does not go where we put it.
    pub astray: Option<String>,
}

impl App {
    /// The channel it really comes through. One that holds on to the games device is in Game, wherever he put it.
    pub fn shown(&self) -> Option<usize> {
        if self.ch.is_some() && self.held() { Some(GAME) } else { self.ch }
    }

    pub fn held(&self) -> bool {
        self.astray.as_ref().is_some_and(|d| d.contains(SILENT_DEVICE) || silent_games().is_some_and(|g| g.name == *d))
    }

    /// Why it can not go to channel `ch`, and what to do about it. `None` when it can.
    pub fn stuck(&self, ch: usize) -> Option<String> {
        let on = self.astray.as_ref()?;
        match (self.held(), ch) {
            (true, GAME) => None,
            (true, _) => Some(format!("{} picked its own speaker, so it stays in Game. In its settings, set the speaker to Default.", self.name)),
            _ => Some(format!("{} plays straight to {on}. In its settings, set the speaker to Default.", self.name)),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Output {
    pub id: String,
    pub name: String,
}

#[derive(Default)]
pub struct Shared {
    pub params: Mutex<Params>,
    /// f32 bits, after the fader: [channel, then master][heard by him, by others].
    pub peaks: [[AtomicU32; 2]; MIX + 1],
    pub apps: Mutex<Vec<App>>,
    /// What the render thread really opened, not what was asked for.
    pub playing_to: Mutex<String>,
    pub gaps: AtomicU32,
    /// The newest of those: process id, and how many frames were missing.
    pub last_gaps: [AtomicU64; 8],
    /// Times Windows said that it lost some of an app's sound before we got it.
    pub torn: AtomicU32,
    /// Periods the output played without us, because we came too late. Heard as a click or a short wobble.
    pub skips: AtomicU32,
    /// Longest since the log last looked, in 0.01 ms: between two wake-ups, and our own work in one.
    pub slowest: [AtomicU32; 2],
    /// Apps that came, went or changed channel.
    pub swaps: AtomicU32,
    pub mic_gaps: AtomicU32,
    /// Empty while no stream mix is open.
    pub stream_to: Mutex<String>,
    /// The microphone other apps should pick to hear the stream mix.
    pub stream_mic: Mutex<String>,
    pub stream_gaps: AtomicU32,
    /// Times the cable had already run empty when it woke us.
    pub stream_late: AtomicU32,
    /// Measured delay of the slowest app outside the game lane, in 0.1 ms. From capture to the device playing it.
    pub delay: AtomicU32,
    /// The same for the game lane alone.
    pub delay_game: AtomicU32,
    /// The output part of that, in 0.1 ms.
    pub delay_out: AtomicU32,
    /// What the mic goes through before the mixer.
    pub mic: Mutex<crate::mic::Knobs>,
    /// The gate in dB, f32 bits: loudest level it heard since the window last looked, and where it opens. 0 = nothing yet.
    pub gate: [AtomicU32; 2],
    pub gate_open: AtomicBool,
    /// True while direct mode is really on.
    pub direct: AtomicBool,
    pub keys: Keys,
    /// Our virtual mic is the one Windows gives to apps that are set to Default.
    pub mic_ours: AtomicBool,
    pub error: Mutex<Option<String>>,
    pub error_at: Mutex<Option<Instant>>,
    pub health: Mutex<Health>,
    /// Sound blocks that came from the mic, to see that it is alive.
    mic_blocks: AtomicU32,
    /// The noise cancelling model is loaded.
    pub ai_ready: AtomicBool,
    /// What echo cancelling leaves of the speaker at best, as power, f32 bits. 1 = nothing learned yet.
    pub echo_left: AtomicU32,
    /// What echo cancelling did over the last 5 s.
    pub echo: Mutex<crate::echo::Report>,
    pub repaint: Mutex<Option<Box<dyn Fn() + Send>>>,
}

/// What the control thread finds out about us, for the self check.
#[derive(Clone, Default)]
pub struct Health {
    /// How many of the two silent devices exist, and whether our hold on them is open.
    pub parking: usize,
    pub held: bool,
    /// Dropouts in the last minute: what he hears, the mic and what others hear.
    pub gaps: [u32; 2],
    /// Is the crash helper alive? `None` while it is not needed.
    pub helper: Option<bool>,
    /// The mic sends sound.
    pub mic: bool,
    /// Who listens to which microphone right now, without us.
    pub listening: Vec<(String, String)>,
}

impl Shared {
    fn fail(&self, what: &str, e: impl std::fmt::Display) {
        *self.error.lock().unwrap() = Some(format!("{what}: {e}"));
        *self.error_at.lock().unwrap() = Some(Instant::now());
    }

    /// It works again, so the old complaint goes.
    fn solved(&self, what: &str) {
        self.error.lock().unwrap().take_if(|e| e.starts_with(what));
    }

    fn gate_says(&self, v: crate::mic::GateView) {
        self.mic_blocks.fetch_add(1, Relaxed);
        let louder = |old: u32| if old == 0 { v.level } else { v.level.max(f32::from_bits(old)) };
        let _ = self.gate[0].fetch_update(Relaxed, Relaxed, |old| Some(louder(old).to_bits()));
        self.gate[1].store(v.threshold.to_bits(), Relaxed);
        self.gate_open.store(v.open, Relaxed);
    }

    /// Level and threshold in dB. The level is only there once per sound that came in.
    pub fn take_gate(&self) -> [Option<f32>; 2] {
        [self.gate[0].swap(0, Relaxed), self.gate[1].load(Relaxed)].map(|b| (b != 0).then(|| f32::from_bits(b)))
    }

    pub fn take_peak(&self, i: usize, side: usize) -> f32 {
        f32::from_bits(self.peaks[i][side].swap(0, Relaxed))
    }
}

/// Windows' own volume and mute, as set on the silent device that stands in for his speaker.
#[derive(Default)]
pub struct Keys {
    /// f32 bits, 1 = full. 0 until it was read once, which counts as full.
    level: AtomicU32,
    muted: AtomicBool,
    /// We are the default speaker, so his volume keys land here.
    ours: AtomicBool,
}

impl Keys {
    pub fn ours(&self) -> bool {
        self.ours.load(Relaxed)
    }

    pub fn muted(&self) -> bool {
        self.muted.load(Relaxed)
    }
}

/// What the volume keys do to a channel: [what he hears, what others hear].
/// Grabbing a whole device hands it over already turned down, but not muted. Grabbing one app ignores both.
/// Measured 2026-12-18. Others never hear his volume keys.
fn keys_gain(game: bool, level: f32, muted: bool, ours: bool) -> [f32; 2] {
    let undo = if game { 1.0 / level.clamp(0.01, 1.0) } else { 1.0 };
    let mine = match (ours, muted) {
        (false, _) => undo,
        (true, true) => 0.0,
        (true, false) => if game { 1.0 } else { level },
    };
    [mine, undo]
}

pub enum Ctl {
    Output { id: String, direct: bool },
    Assign { exe: String, ch: Option<usize> },
    Stream(Output),
    Mic(String),
    /// Place every app by itself. Needed in direct mode, where the rest goes silent.
    Auto(bool),
    Quit,
}

enum Rt {
    Add(Source),
    Move { pid: u32, ch: usize },
    Drop(u32),
    Output { id: String, direct: bool, times: i64 },
    Stream(Option<rtrb::Producer<f32>>),
    /// Where to copy everything he hears, for the mic's echo canceller.
    Echo(crate::echo::Played),
    Quit,
}

// ---------------------------------------------------------------- capture

pub(crate) struct Capture {
    stop: Arc<AtomicBool>,
    /// The stream is open. False while it was cut off and tries again.
    alive: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

/// Runs one stream until it is told to stop. Windows can cut any of them off at any time: its Sound window, a driver,
/// another program. Found out on 2026-12-20, when all but the speaker stayed dead until Siphon was restarted.
fn stay(stop: &AtomicBool, alive: &AtomicBool, shared: &Shared, what: &str, mut run: impl FnMut() -> Res<()>) {
    while !stop.load(Relaxed) {
        let end = run();
        alive.store(false, Relaxed);
        if let Err(e) = end {
            shared.fail(what, e);
            for _ in 0..8 {
                if !stop.load(Relaxed) {
                    thread::sleep(Duration::from_millis(50));
                }
            }
        }
    }
}

impl Capture {
    pub(crate) fn up(&self) -> bool {
        self.alive.load(Relaxed)
    }

    pub(crate) fn end(self) {
        self.stop.store(true, Relaxed);
        let _ = self.thread.join();
    }
}

/// Every app and its children, wherever it plays.
fn app_client(pid: u32) -> Res<AudioClient> {
    Ok(AudioClient::new_application_loopback_client(pid, true)?)
}

/// Everything that plays on one device, plus a silent stream so it never stops running.
pub(crate) fn device_client(id: &str) -> Res<AudioClient> {
    Ok(DeviceEnumerator::new()?.get_device(id)?.get_iaudioclient()?)
}

/// Plays silence on a parking device, so it never stops running.
pub(crate) fn keep_awake(id: String, shared: Arc<Shared>) -> Capture {
    let (stop, alive) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
    let (flag, up) = (stop.clone(), alive.clone());
    let thread = thread::spawn(move || {
        let _ = initialize_mta();
        stay(&flag, &up, &shared, "parking device", || {
            let mut o = Open::new(&id, false)?;
            up.store(true, Relaxed);
            shared.solved("parking device");
            let quiet = [0f32; PERIOD * 4];
            while !flag.load(Relaxed) {
                let n = o.wait(PERIOD * 2)?;
                if n > 0 {
                    o.write(&quiet[..n * 2])?;
                }
            }
            o.client.stop_stream()?;
            Ok(())
        });
    });
    Capture { stop, alive, thread }
}

pub(crate) fn mic_client(id: &str) -> Res<AudioClient> {
    Ok(DeviceEnumerator::new()?.get_device(id)?.get_iaudioclient()?)
}

/// Built inside the capture thread: the noise canceller can not move between threads.
/// Gets the sound and the moment its first frame was recorded.
pub(crate) type Effect = Box<dyn FnMut(&mut [f32], f64)>;
pub(crate) type MakeEffect = Box<dyn FnOnce() -> Effect + Send>;

pub(crate) fn start_capture(make: impl Fn() -> Res<AudioClient> + Send + 'static, effect: Option<MakeEffect>, by_arrival: bool, shared: Arc<Shared>) -> (Capture, rtrb::Consumer<f32>, Arc<AtomicU64>) {
    let newest = Arc::new(AtomicU64::new(0));
    let stamp = newest.clone();
    let (mut tx, rx) = rtrb::RingBuffer::<f32>::new(48000);
    let (stop, alive) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
    let (flag, up) = (stop.clone(), alive.clone());
    let thread = thread::spawn(move || {
        let _ = initialize_mta();
        let mut effect = effect.map(|make| make());
        stay(&flag, &up, &shared, "capture", || {
            let mut c = make()?;
            let mode = StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: 0 };
            c.initialize_client(&crate::probe::fmt48(), Direction::Capture, mode, None)?;
            let ev = c.set_get_eventhandle()?;
            let cap = c.get_audiocaptureclient()?;
            pro_audio();
            c.start_stream()?;
            up.store(true, Relaxed);
            shared.solved("capture");
            let mut buf = vec![0u8; 48000 * 8];
            let mut sound = vec![0f32; 48000 * 2];
            let mut first = true;
            while !flag.load(Relaxed) {
                let _ = ev.wait_for_event(100);
                while cap.get_next_packet_size()?.unwrap_or(0) > 0 {
                    let (n, info) = cap.read_from_device(&mut buf)?;
                    // The first one always says so.
                    if info.flags.data_discontinuity && !first && effect.is_none() {
                        shared.torn.fetch_add(1, Relaxed);
                    }
                    first = false;
                    let sound = &mut sound[..n as usize * 2];
                    sound.iter_mut().zip(buf.as_chunks::<4>().0).for_each(|(s, b)| *s = f32::from_le_bytes(*b));
                    if let Some(f) = effect.as_mut() {
                        f(sound, info.timestamp as f64);
                    }
                    if let Ok(w) = tx.write_chunk_uninit(sound.len()) {
                        w.fill_from_iter(sound.iter().copied());
                        // A device grab is stamped with when it would have played, which is in the future.
                        let end = if by_arrival { crate::probe::now_100ns() as u64 } else { info.timestamp + n as u64 * 10_000_000 / 48000 };
                        stamp.store(end, Relaxed);
                    }
                }
            }
            c.stop_stream()?;
            Ok(())
        });
    });
    (Capture { stop, alive, thread }, rx, newest)
}

/// This many late blocks within a minute, and direct mode takes longer blocks.
const LATE_ENOUGH: u32 = 3;
/// 4 x 3 ms: longer than any freeze measured on 2026-12-27.
const MOST_TIMES: i64 = 4;
/// Then it may try one step shorter again: the driver that froze the PC may be gone.
const WEEK: u64 = 7 * 86400;

/// What each output needed: block size in times the shortest, and when that was found, Unix seconds.
type Needs = HashMap<String, (i64, u64)>;

/// The block size to start with on this output.
fn start_with(needs: &Needs, id: &str, now: u64) -> i64 {
    let (times, when) = needs.get(id).copied().unwrap_or((1, now));
    let times = times.clamp(1, MOST_TIMES);
    if now.abs_diff(when) > WEEK { (times / 2).max(1) } else { times }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |t| t.as_secs())
}

fn needs_file() -> std::path::PathBuf {
    policy::data_dir().join("outputs.json")
}

/// A missing or broken file only means learning it again.
fn read_needs() -> Needs {
    std::fs::read(needs_file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn pro_audio() {
    let mut idx = 0;
    let _ = unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut idx) };
}

/// One app's sound, with a buffer that shrinks until it is just big enough.
struct Source {
    pid: u32,
    ch: usize,
    rx: rtrb::Consumer<f32>,
    /// Windows' time stamp of the newest captured frame, 100 ns units.
    newest: Arc<AtomicU64>,
    /// Delay from before the sound reached us.
    before: f64,
    primed: bool,
    margin: usize,
    /// Smallest margin it has proven to need. Hiccups while starting do not count.
    learned: usize,
    windows: usize,
    low: usize,
    seen: usize,
    /// Frames still to lose (+) or stretch (-), done by playing 0.1% fast or slow.
    glide: f64,
    frac: f64,
    prev: [f32; 2],
    /// Frames since it ran dry, 0 = it did not.
    gone: usize,
}

/// Ends and starts a gap this softly, in frames: 2 ms.
const FADE: usize = 96;
/// An app without sound for this long has stopped. Shorter is a gap.
const STOPPED: usize = 24000;

impl Source {
    fn new(pid: u32, ch: usize, rx: rtrb::Consumer<f32>, newest: Arc<AtomicU64>) -> Self {
        Self { pid, ch, rx, newest, before: 0.0, primed: false, margin: START_SLACK, learned: 48, windows: 0, low: usize::MAX, seen: 0, glide: 0.0, frac: 0.0, prev: [0.0; 2], gone: 0 }
    }

    fn restart(&mut self) {
        self.primed = false;
        (self.low, self.seen, self.glide, self.frac) = (usize::MAX, 0, 0.0, 0.0);
        self.gone = 0;
    }

    /// Too little left for a whole block: plays that, lets it fade, and waits. What is late usually comes all at once,
    /// so the gap is only as long as what was really missing.
    fn run_dry(&mut self, out: &mut [f32], n: usize, fill: usize) {
        let mut at = 0;
        if self.gone == 0 && fill >= n {
            // Only the few frames extra for playing slower are not there yet. This block goes out as it is.
            self.frac = 0.0;
            at = n;
        } else if self.gone == 0 {
            if self.windows >= 2 {
                // Running for a while and still ran dry: it needs more than we thought.
                // In 3 ms steps: a PC that freezes for 10 ms must not take 20 gaps to learn that.
                self.learned = (self.learned + 144).min(1440);
            }
            (self.windows, self.low, self.seen, self.glide, self.frac) = (0, usize::MAX, 0, 0.0, 0.0);
            at = fill;
        }
        if let Ok(c) = self.rx.read_chunk(at * 2) {
            for (i, s) in c.into_iter().enumerate() {
                out[i] += s;
                self.prev[i % 2] = s;
            }
        }
        for o in out[at * 2..n * 2].chunks_exact_mut(2) {
            let left = 1.0 - self.gone.min(FADE) as f32 / FADE as f32;
            (o[0], o[1]) = (o[0] + self.prev[0] * left, o[1] + self.prev[1] * left);
            self.gone += 1;
        }
        if self.gone >= STOPPED {
            self.restart();
        }
    }

    /// Adds `n` frames into `out`. Returns how many frames were missing, once a gap is over.
    fn mix_into(&mut self, out: &mut [f32], n: usize) -> usize {
        const SPEED: f64 = 0.001;
        let fill = self.rx.slots() / 2;
        if !self.primed {
            if fill < n + self.margin {
                return 0;
            }
            if let Ok(c) = self.rx.read_chunk((fill - n - self.margin) * 2) {
                c.commit_all();
            }
            self.restart();
            self.primed = true;
        }
        let fill = self.rx.slots() / 2;
        let moving = self.glide != 0.0 || self.frac != 0.0;
        let need = if moving { n + 4 } else { n };
        if fill < need {
            self.run_dry(out, n, fill);
            return 0;
        }
        if self.gone > 0 {
            return self.come_back(out, n, fill);
        }
        self.low = self.low.min(fill - n);
        self.seen += n;
        let Ok(c) = self.rx.read_chunk(need * 2) else { return 0 };
        let (a, b) = c.as_slices();
        let at = |i: usize| if i < a.len() { a[i] } else { b[i - a.len()] };
        if !moving {
            (0..n * 2).for_each(|i| out[i] += at(i));
            self.prev = [at(n * 2 - 2), at(n * 2 - 1)];
            c.commit_all();
        } else {
            let extra = self.glide.clamp(-(n as f64) * SPEED, n as f64 * SPEED);
            let step = 1.0 + extra / n as f64;
            let prev = self.prev;
            let frame = |i: isize, s: usize| if i < 0 { prev[s] } else { at(i as usize * 2 + s) };
            for i in 0..n {
                let pos = self.frac + i as f64 * step;
                let (k, t) = (pos.floor() as isize, pos.fract() as f32);
                for s in 0..2 {
                    let (p0, p1, p2, p3) = (frame(k - 1, s), frame(k, s), frame(k + 1, s), frame(k + 2, s));
                    let (c1, c2, c3) = (0.5 * (p2 - p0), p0 - 2.5 * p1 + 2.0 * p2 - 0.5 * p3, 0.5 * (p3 - p0) + 1.5 * (p1 - p2));
                    out[i * 2 + s] += ((c3 * t + c2) * t + c1) * t + p1;
                }
            }
            let end = self.frac + n as f64 * step;
            let mut used = end.floor() as usize;
            self.frac = end.fract();
            self.glide -= extra;
            if self.glide.abs() < 1e-6 {
                // A whole number of frames is gone, so this lands back on exact samples.
                if self.frac > 0.5 {
                    used += 1;
                }
                (self.glide, self.frac) = (0.0, 0.0);
            }
            if used > 0 {
                self.prev = [at(used * 2 - 2), at(used * 2 - 1)];
            }
            c.commit(used * 2);
        }
        // Every 2 s: aim for exactly the slack it needs. Also absorbs clock drift.
        if self.seen >= 96000 {
            self.windows += 1;
            self.margin = self.learned;
            let spare = self.low as f64 - self.margin as f64;
            if self.glide == 0.0 && self.frac == 0.0 && (spare > 12.0 || spare < -(self.margin as f64) * 0.4) {
                self.glide = spare;
            }
            (self.low, self.seen) = (usize::MAX, 0);
        }
        0
    }

    /// The first block after a gap. The old sound may still be fading while the new one comes in.
    fn come_back(&mut self, out: &mut [f32], n: usize, fill: usize) -> usize {
        // More came than we want to be behind: the gap is there anyway, so skip it now.
        let (most, mut fill) = (self.learned.max(START_SLACK), fill);
        if fill > n + most + START_SLACK
            && let Ok(c) = self.rx.read_chunk((fill - n - most) * 2)
        {
            c.commit_all();
            fill = n + most;
        }
        let missing = self.gone;
        let Ok(c) = self.rx.read_chunk(n * 2) else { return 0 };
        let old = self.prev;
        for (i, s) in c.into_iter().enumerate() {
            let (k, side) = (i / 2, i % 2);
            let left = 1.0 - (self.gone + k).min(FADE) as f32 / FADE as f32;
            out[i] += s * k.min(FADE) as f32 / FADE as f32 + old[side] * left;
            self.prev[side] = s;
        }
        self.gone = 0;
        // Not enough slack yet for what it seems to need: gather it by playing a hair slower.
        self.glide = -(self.learned as f64 - (fill - n) as f64).max(0.0);
        missing
    }
}

// ---------------------------------------------------------------- render

/// One open output device.
struct Open {
    client: AudioClient,
    render: AudioRenderClient,
    event: Handle,
    clock: AudioClock,
    freq: f64,
    written: u64,
    name: String,
    /// Frames per wake-up in direct mode. `None` = through Windows' mixer.
    direct: Option<usize>,
    bytes: Vec<u8>,
}

impl Open {
    /// `direct` skips Windows' mixer: less delay, but nothing else can play on the device.
    fn new(id: &str, direct: bool) -> Res<Open> {
        Self::with_slack(id, direct, 1)
    }

    /// `times` the shortest block the device takes, in direct mode.
    fn with_slack(id: &str, direct: bool, times: i64) -> Res<Open> {
        let dev = DeviceEnumerator::new()?.get_device(id)?;
        let mut client = dev.get_iaudioclient()?;
        let fmt = if direct {
            // The one format both his devices take directly: 24 bits in 32.
            let f = WaveFormat::new(32, 24, SampleType::Int, 48000, 2, None);
            let (_, min) = client.get_device_period()?;
            // Intel HD Audio wants blocks of 128 bytes.
            let period_hns = client.calculate_aligned_period_near(min * times, Some(128), &f)?;
            client.initialize_client(&f, Direction::Render, StreamMode::EventsExclusive { period_hns }, None)?;
            f
        } else {
            let f = crate::probe::fmt48();
            let mode = StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: 0 };
            client.initialize_client(&f, Direction::Render, mode, None)?;
            f
        };
        let event = client.set_get_eventhandle()?;
        let render = client.get_audiorenderclient()?;
        let clock = client.get_audioclock()?;
        let first = if direct { client.get_buffer_size()? as usize } else { PERIOD };
        render.write_to_device(&vec![0u8; first * fmt.get_blockalign() as usize], None)?;
        let freq = clock.get_frequency()? as f64;
        client.start_stream()?;
        let name = dev.get_friendlyname()?;
        Ok(Open { client, render, event, clock, freq, written: first as u64, name, direct: direct.then_some(first), bytes: vec![0; MAX_BLOCK * 8] })
    }

    /// Waits for the device, then says how many frames it wants. `queue` only matters in shared mode.
    fn wait(&self, queue: usize) -> Res<usize> {
        let woke = self.event.wait_for_event(50).is_ok();
        match self.direct {
            Some(n) if woke => Ok(n),
            Some(_) => {
                self.client.get_current_padding()?;
                Ok(0)
            }
            None => Ok(queue.saturating_sub(self.client.get_current_padding()? as usize)),
        }
    }

    fn write(&mut self, buf: &[f32]) -> Res<()> {
        let out = self.bytes.as_chunks_mut::<4>().0.iter_mut().zip(buf);
        if self.direct.is_some() {
            out.for_each(|(b, s)| *b = (((s.clamp(-1.0, 1.0) * 8_388_607.0) as i32) << 8).to_le_bytes());
        } else {
            out.for_each(|(b, s)| *b = s.to_le_bytes());
        }
        self.render.write_to_device(&self.bytes[..buf.len() * 4], None)?;
        self.written += buf.len() as u64 / 2;
        Ok(())
    }

    /// How long until a frame written now is played, by the device's own clock. Milliseconds.
    fn queue_ms(&self) -> f64 {
        let Ok((pos, at)) = self.clock.get_position() else { return 0.0 };
        let since = (crate::probe::now_100ns() - at as f64) / 1e4;
        self.written as f64 / 48.0 - pos as f64 / self.freq * 1000.0 - since
    }
}

/// Blocks the device had to play without us. It holds two: one playing, one waiting. So a wait of nearly two blocks
/// is only close, not lost.
fn lost(wait: f64, period: f64) -> u32 {
    ((wait / period + 0.05).floor() as u32).saturating_sub(1)
}

/// In direct mode the device always has the same amount left when it wakes us. But every block that came too late
/// moves its count against ours for good, and the delay we work with would run away.
#[derive(Default)]
struct Count {
    seen: u32,
    usual: f64,
    /// By how many blocks it is off, and how often in a row it said so.
    off: (i64, u32),
}

impl Count {
    /// How many whole blocks `queue` is off, once that has lasted. Both in ms.
    fn slipped(&mut self, queue: f64, period: f64) -> i64 {
        self.seen = self.seen.saturating_add(1);
        if self.seen <= 40 {
            // Starting up. The newest ones count most.
            self.usual = if self.seen == 1 { queue } else { self.usual + (queue - self.usual) * 0.2 };
            return 0;
        }
        let blocks = ((queue - self.usual) / period).round() as i64;
        self.off = if blocks == self.off.0 { (blocks, self.off.1 + 1) } else { (blocks, 1) };
        if blocks == 0 || self.off.1 < 5 {
            return 0;
        }
        self.off = (0, 0);
        blocks
    }
}

/// For `lateness`: the ways a thread can ask to be on time.
fn on_time(how: &str) {
    use windows::Win32::System::Threading::*;
    if how.contains("eco") {
        let s = PROCESS_POWER_THROTTLING_STATE { Version: 1, ControlMask: 5, StateMask: 0 };
        let r = unsafe { SetProcessInformation(GetCurrentProcess(), ProcessPowerThrottling, &s as *const _ as *const _, size_of_val(&s) as u32) };
        if let Err(e) = r { println!("power saving: {e}") }
    }
    if how.contains("top") {
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) };
    } else {
        pro_audio();
    }
}

/// Wakes every ms by a timer, no sound involved. How often it came more than 4 ms late, and the worst.
fn bare_timer(how: &str, secs: f32) -> (usize, f64) {
    use windows::Win32::System::Threading::*;
    on_time(how);
    let Ok(t) = (unsafe { CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, 0x1F0003) }) else { return (0, -1.0) };
    let (start, mut last, mut late, mut worst) = (Instant::now(), Instant::now(), 0, 0f64);
    while start.elapsed().as_secs_f32() < secs {
        let due = -10_000i64;
        unsafe {
            let _ = SetWaitableTimer(t, &due, 0, None, None, false);
            WaitForSingleObject(t, 100);
        }
        let ms = last.elapsed().as_secs_f64() * 1e3;
        last = Instant::now();
        late += usize::from(ms > 5.0);
        worst = worst.max(ms);
    }
    (late, worst)
}

/// Plays silence in direct mode, and says how often and how late it was woken.
pub fn lateness(id: &str, secs: f32, times: i64, how: &str) -> Res<String> {
    on_time(how);
    let h = how.to_string();
    let timer = thread::spawn(move || bare_timer(&h, secs));
    let mut o = Open::with_slack(id, true, times)?;
    let quiet = vec![0f32; MAX_BLOCK * 2];
    let (start, mut last) = (Instant::now(), None::<(Instant, f64)>);
    let (mut waits, mut up, mut down, mut first, mut period) = (Vec::new(), 0, 0, None, 0.0);
    while start.elapsed().as_secs_f32() < secs {
        let n = o.wait(PERIOD)?;
        if n == 0 {
            continue;
        }
        period = n as f64 / 48.0;
        let (woke, queue) = (Instant::now(), o.queue_ms());
        if let Some((then, had)) = last {
            waits.push((woke - then).as_secs_f64() * 1e3);
            let slip = ((queue - had) / period).round();
            if slip > 0.0 { up += slip as i32 } else { down -= slip as i32 }
        }
        first.get_or_insert(queue);
        last = Some((woke, queue));
        o.write(&quiet[..n * 2])?;
    }
    let late = |x: f64| waits.iter().filter(|w| **w > period * x).count();
    let worst = waits.iter().fold(0f64, |m, w| m.max(*w));
    let (t_late, t_worst) = timer.join().unwrap_or_default();
    Ok(format!("bare timer late {t_late:4} worst {t_worst:6.2} ms   |   {period:5.2} ms blocks   woken {:6}   over 1.5 blocks {:4}   over 2 blocks {:4}   worst {worst:6.2} ms   count slipped up {up} down {down}   queue {:.1} to {:.1} ms", waits.len(), late(1.5), late(2.0), first.unwrap_or(0.0), last.map_or(0.0, |l| l.1)))
}

fn render_thread(mut rx: rtrb::Consumer<Rt>, mut trash: rtrb::Producer<Source>, shared: Arc<Shared>) {
    let _ = initialize_mta();
    pro_audio();
    let mut out: Option<Open> = None;
    let mut sources: Vec<Source> = Vec::with_capacity(64);
    let mut p = Params::default();
    let mut chains: [Chain; MIX] = Default::default();
    let mut bus = vec![0f32; MAX_BLOCK * 2];
    let mut mix = vec![0f32; MAX_BLOCK * 2];
    let mut cast = vec![0f32; MAX_BLOCK * 2];
    let mut cast_tx: Option<rtrb::Producer<f32>> = None;
    let mut played: Option<crate::echo::Played> = None;
    let mut limiter: [Limiter; 2] = Default::default();
    let mut master = [0f32; 2];
    // When it last woke, in direct mode.
    let mut last: Option<Instant> = None;
    let mut count = Count::default();
    loop {
        while let Ok(cmd) = rx.pop() {
            if matches!(cmd, Rt::Add(_) | Rt::Move { .. } | Rt::Drop(_)) {
                shared.swaps.fetch_add(1, Relaxed);
            }
            match cmd {
                Rt::Add(s) => sources.push(s),
                Rt::Move { pid, ch } => sources.iter_mut().filter(|s| s.pid == pid).for_each(|s| s.ch = ch),
                Rt::Drop(pid) => {
                    while let Some(i) = sources.iter().position(|s| s.pid == pid) {
                        let _ = trash.push(sources.swap_remove(i));
                    }
                }
                Rt::Output { id, direct, times } => {
                    (last, count) = (None, Count::default());
                    // Direct mode can't share a device with ourselves, so let go first.
                    if (direct || shared.direct.load(Relaxed))
                        && let Some(old) = out.take()
                    {
                        let _ = old.client.stop_stream();
                    }
                    let opened = Open::with_slack(&id, direct, times).or_else(|e| {
                        if !direct {
                            return Err(e);
                        }
                        shared.fail("direct mode", e);
                        Open::new(&id, false)
                    });
                    match opened {
                        Ok(o) => {
                            shared.direct.store(o.direct.is_some(), Relaxed);
                            shared.solved("output");
                            if o.direct.is_some() {
                                shared.solved("direct mode");
                            }
                            *shared.playing_to.lock().unwrap() = o.name.clone();
                            if let Some(old) = out.replace(o) {
                                let _ = old.client.stop_stream();
                            }
                            master[0] = 0.0;
                            sources.iter_mut().for_each(Source::restart);
                        }
                        Err(e) => shared.fail("output", e),
                    }
                }
                Rt::Stream(tx) => cast_tx = tx,
                Rt::Echo(p) => played = Some(p),
                Rt::Quit => {
                    if let Some(o) = out.take() {
                        let _ = o.client.stop_stream();
                    }
                    return;
                }
            }
        }
        let Some(o) = out.as_mut() else {
            thread::sleep(Duration::from_millis(5));
            continue;
        };
        // Keep exactly one period queued. More would only add delay.
        let Ok(n) = o.wait(PERIOD) else {
            shared.fail("output", "device went away");
            out = None;
            shared.playing_to.lock().unwrap().clear();
            continue;
        };
        if n == 0 {
            continue;
        }
        if let Ok(g) = shared.params.try_lock() {
            p = *g;
        }
        mix[..n * 2].fill(0.0);
        cast[..n * 2].fill(0.0);
        let (mut worst, mut game) = (0f64, 0f64);
        let now = crate::probe::now_100ns();
        let mut queue = o.queue_ms();
        let woke = Instant::now();
        if o.direct.is_some() {
            let period = n as f64 / 48.0;
            if let Some(then) = last {
                let wait = (woke - then).as_secs_f64() * 1e3;
                shared.slowest[0].fetch_max((wait * 100.0) as u32, Relaxed);
                shared.skips.fetch_add(lost(wait, period), Relaxed);
            }
            last = Some(woke);
            let gone = count.slipped(queue, period);
            o.written = o.written.saturating_add_signed(-gone * n as i64);
            queue -= gone as f64 * period;
        }
        let keys = (f32::from_bits(shared.keys.level.load(Relaxed)), shared.keys.muted.load(Relaxed), shared.keys.ours.load(Relaxed));
        let level = if keys.0 > 0.0 { keys.0 } else { 1.0 };
        for (ch, chain) in chains.iter_mut().enumerate() {
            bus[..n * 2].fill(0.0);
            for s in sources.iter_mut().filter(|s| s.ch == ch) {
                let missing = s.mix_into(&mut bus[..n * 2], n);
                if missing > 0 && ch == MIC {
                    shared.mic_gaps.fetch_add(1, Relaxed);
                } else if missing > 0 {
                    let i = shared.gaps.load(Relaxed) as usize % shared.last_gaps.len();
                    shared.last_gaps[i].store((s.pid as u64) << 32 | missing as u64, Relaxed);
                    shared.gaps.fetch_add(1, Relaxed);
                }
                if s.primed && ch != MIC {
                    let heard = s.newest.load(Relaxed) as f64 - (s.rx.slots() / 2 + n) as f64 * 1e7 / 48000.0;
                    let ms = s.before + (now - heard) / 1e4 + queue;
                    if ch == GAME { game = game.max(ms) } else { worst = worst.max(ms) }
                }
            }
            let mut c = p.ch[ch];
            c.gain.iter_mut().zip(keys_gain(ch == GAME, level, keys.1, keys.2)).for_each(|(g, k)| *g *= k);
            let c = &c;
            // His EQ fits his ears and room, so others get apps without it. The mic's EQ is for them.
            if ch == MIC {
                chain.eq(&mut bus[..n * 2], c);
            }
            let pk = chain.send(1, &bus[..n * 2], &mut cast[..n * 2], c);
            hold(&shared.peaks[ch][1], pk);
            if ch != MIC {
                chain.eq(&mut bus[..n * 2], c);
            }
            let pk = chain.send(0, &bus[..n * 2], &mut mix[..n * 2], c);
            hold(&shared.peaks[ch][0], pk);
        }
        for (side, buf) in [&mut mix, &mut cast].into_iter().enumerate() {
            for fr in buf[..n * 2].chunks_exact_mut(2) {
                master[side] += (p.master[side] - master[side]) * 0.002;
                fr[0] *= master[side];
                fr[1] *= master[side];
            }
            limiter[side].run(&mut buf[..n * 2]);
            hold(&shared.peaks[MIX][side], buf[..n * 2].iter().fold(0.0, |m, s| m.max(s.abs())));
        }
        if let Some(Ok(w)) = cast_tx.as_mut().map(|t| t.write_chunk_uninit(n * 2)) {
            w.fill_from_iter(cast[..n * 2].iter().copied());
        }
        if let Some(p) = played.as_mut() {
            p.play(&mix[..n * 2], now + queue * 1e4);
        }
        shared.delay.store((worst * 10.0) as u32, Relaxed);
        shared.delay_game.store((game * 10.0) as u32, Relaxed);
        shared.delay_out.store((queue * 10.0) as u32, Relaxed);
        if let Err(e) = o.write(&mix[..n * 2]) {
            shared.fail("output", e);
        }
        shared.slowest[1].fetch_max((woke.elapsed().as_secs_f64() * 1e5) as u32, Relaxed);
    }
}

/// Keeps the loudest peak until the window reads it.
fn hold(slot: &AtomicU32, pk: f32) {
    slot.store(pk.max(f32::from_bits(slot.load(Relaxed))).to_bits(), Relaxed);
}

/// Starts the thread that feeds a virtual cable, and gives the end to put sound into.
pub(crate) fn feed(id: String, shared: Arc<Shared>) -> (Capture, rtrb::Producer<f32>) {
    let (tx, rx) = rtrb::RingBuffer::new(48000);
    let mut src = Source::new(0, 0, rx, Default::default());
    // Start with slack instead of learning it through dropouts.
    (src.margin, src.learned) = (720, 720);
    let (stop, alive) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
    let (flag, up) = (stop.clone(), alive.clone());
    let thread = thread::spawn(move || {
        let _ = initialize_mta();
        pro_audio();
        stay(&flag, &up, &shared, "stream mix", || {
            src.restart();
            let end = stream_thread(&id, &mut src, &flag, &up, &shared);
            shared.stream_to.lock().unwrap().clear();
            end
        });
    });
    (Capture { stop, alive, thread }, tx)
}

/// Feeds the virtual cable. Its own thread, because its clock is not the output's clock.
fn stream_thread(id: &str, src: &mut Source, stop: &AtomicBool, up: &AtomicBool, shared: &Shared) -> Res<()> {
    let mut o = Open::new(id, false)?;
    up.store(true, Relaxed);
    shared.solved("stream mix");
    *shared.stream_to.lock().unwrap() = o.name.clone();
    let mut buf = [0f32; CAST_QUEUE * 2];
    while !stop.load(Relaxed) {
        // Two periods queued: the cable wakes us unevenly, and others won't notice 10 ms.
        let n = o.wait(CAST_QUEUE)?;
        if n == 0 {
            continue;
        }
        if n == CAST_QUEUE {
            shared.stream_late.fetch_add(1, Relaxed);
        }
        buf[..n * 2].fill(0.0);
        if src.mix_into(&mut buf[..n * 2], n) > 0 {
            shared.stream_gaps.fetch_add(1, Relaxed);
        }
        o.write(&buf[..n * 2])?;
    }
    o.client.stop_stream()?;
    Ok(())
}

// ---------------------------------------------------------------- control

struct Found {
    pid: u32,
    exe: String,
    playing: bool,
    /// Devices it is making sound on right now: (id, name).
    on: Vec<(String, String)>,
}

/// Where an app ended up that we wanted on `parked`, if that is somewhere else. Then grabbing it too would play
/// it twice: the game device is already grabbed whole, and on any other device he hears the app itself.
fn strayed<'a>(on: &'a [(String, String)], parked: &str, game: &str) -> Option<&'a str> {
    let there = on.iter().any(|d| d.0 == parked);
    on.iter().find(|d| d.0 == game).or_else(|| on.iter().find(|_| !there)).map(|d| d.1.as_str())
}

/// The device he means: by id, or by name when the id is gone.
pub fn same_device<'a>(all: &'a [Output], id: &str, name: &str) -> Option<&'a Output> {
    let short = |n: &'_ str| n.split(" (").next().unwrap_or_default().to_string();
    // "Speakers" and "Microphone" alone could be anything.
    let telling = !matches!(short(name).as_str(), "" | "Speakers" | "Microphone" | "Headphones");
    let by = |f: &dyn Fn(&Output) -> bool| all.iter().find(|o| f(o));
    by(&|o| o.id == id).or_else(|| by(&|o| !name.is_empty() && o.name == name)).or_else(|| by(&|o| telling && short(&o.name) == short(name)))
}

/// Which apps take sound from which microphone right now, without ourselves.
pub fn listeners() -> Vec<(String, String)> {
    let look = || -> Res<Vec<(String, String)>> {
        let mut out = Vec::new();
        let col = DeviceEnumerator::new()?.get_device_collection(Direction::Capture)?;
        for i in 0..col.get_nbr_devices()? {
            let d = col.get_device_at_index(i)?;
            let Ok(e) = d.get_iaudiosessionmanager().and_then(|m| m.get_audiosessionenumerator()) else { continue };
            for j in 0..e.get_count()? {
                let s = e.get_session(j)?;
                let pid = s.get_process_id().unwrap_or(0);
                if pid == 0 || pid == std::process::id() || !matches!(s.get_state()?, SessionState::Active) {
                    continue;
                }
                let who = (policy::exe_path(pid).map_or("Something".into(), |e| pretty(&e)), d.get_friendlyname()?);
                if !out.contains(&who) {
                    out.push(who);
                }
            }
        }
        Ok(out)
    };
    look().unwrap_or_default()
}

/// Every app with an audio session on any output.
fn find_apps() -> Res<Vec<Found>> {
    let me = std::process::id();
    let mut out: Vec<Found> = Vec::new();
    let col = DeviceEnumerator::new()?.get_device_collection(Direction::Render)?;
    for i in 0..col.get_nbr_devices()? {
        let Ok(dev) = col.get_device_at_index(i) else { continue };
        let Ok(sessions) = dev.get_iaudiosessionmanager().and_then(|m| m.get_audiosessionenumerator()) else { continue };
        let here = (dev.get_id()?, dev.get_friendlyname().unwrap_or_default());
        for j in 0..sessions.get_count()? {
            let Ok(s) = sessions.get_session(j) else { continue };
            let (Ok(pid), Ok(state)) = (s.get_process_id(), s.get_state()) else { continue };
            if pid == 0 || pid == me || matches!(state, SessionState::Expired) {
                continue;
            }
            let playing = matches!(state, SessionState::Active);
            if let Some(f) = out.iter_mut().find(|f| f.pid == pid) {
                f.playing |= playing;
                if playing && !f.on.contains(&here) {
                    f.on.push(here.clone());
                }
                continue;
            }
            let Some(exe) = policy::exe_path(pid) else { continue };
            let low = exe.to_lowercase();
            if ["steelseries", "audiodg", "lghub", "parsec", "\\siphon.exe"].iter().any(|x| low.contains(x)) && !low.contains("tone-child") {
                continue;
            }
            out.push(Found { pid, exe, playing, on: if playing { vec![here.clone()] } else { Vec::new() } });
        }
    }
    Ok(out)
}

pub fn pretty(exe: &str) -> String {
    let f = exe.rsplit('\\').next().unwrap_or(exe).trim_end_matches(".exe");
    match f {
        "Microsoft.Media.Player" => "Media Player".into(),
        "r5apex" | "r5apex_dx12" => "Apex Legends".into(),
        _ => f.into(),
    }
}

fn devices(dir: Direction, keep: fn(&str) -> bool) -> Vec<Output> {
    // Own thread: the caller is the window thread, which can not use MTA.
    let list = move || -> Res<Vec<Output>> {
        let _ = initialize_mta();
        let col = DeviceEnumerator::new()?.get_device_collection(dir)?;
        let mut v = Vec::new();
        for i in 0..col.get_nbr_devices()? {
            let d = col.get_device_at_index(i)?;
            let name = d.get_friendlyname()?;
            if keep(&name) {
                v.push(Output { id: d.get_id()?, name });
            }
        }
        Ok(v)
    };
    thread::spawn(list).join().ok().and_then(Result::ok).unwrap_or_default()
}

/// Runs in its own thread, because the window thread can not use MTA.
fn in_mta<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    thread::spawn(move || {
        let _ = initialize_mta();
        f()
    })
    .join()
    .ok()
}

/// The speakers or microphones Windows uses, or used before we stood in for them.
fn in_use(side: Side) -> Vec<String> {
    in_mta(move || policy::standing_in(side).map(|s| s.before.to_vec()).or_else(|| policy::defaults_now(side).ok().map(|d| d.to_vec()))).flatten().unwrap_or_default()
}

/// Never one that is somebody's real speaker: optical can have a receiver on it.
fn pick_silent<'a>(all: &'a [Output], in_use: &[String]) -> Option<&'a Output> {
    SILENT_OTHERS.iter().find_map(|n| all.iter().find(|o| o.name.contains(n) && !in_use.contains(&o.id)))
}

/// Where everything but games is parked. Decided once, so the engine and the window always agree.
pub fn silent_others() -> Option<&'static Output> {
    static PICKED: std::sync::OnceLock<Option<Output>> = std::sync::OnceLock::new();
    PICKED.get_or_init(|| pick_silent(&devices(Direction::Render, |_| true), &in_use(Side::Speaker)).cloned()).as_ref()
}

/// Steam's silent speaker. Without it a virtual cable does the same job, if there is another one left for the mic.
fn pick_games<'a>(all: &'a [Output], in_use: &[String]) -> Option<&'a Output> {
    let steam = all.iter().find(|o| o.name.contains(SILENT_DEVICE));
    let cables: Vec<&Output> = all.iter().filter(|o| is_cable(&o.name) && !o.name.contains("Steam Streaming")).collect();
    steam.or_else(|| cables.iter().rev().copied().find(|o| cables.len() > 1 && !in_use.contains(&o.id)))
}

/// Where games are parked, which is also Windows' default speaker while we place every app.
pub fn silent_games() -> Option<&'static Output> {
    static PICKED: std::sync::OnceLock<Option<Output>> = std::sync::OnceLock::new();
    PICKED.get_or_init(|| pick_games(&devices(Direction::Render, |_| true), &in_use(Side::Speaker)).cloned()).as_ref()
}

fn is_silent(o: &Output) -> bool {
    [silent_others(), silent_games()].iter().flatten().any(|s| s.id == o.id)
}

/// The outputs to start with on a new PC: what Windows plays to now, then any other real one.
pub fn first_outputs(all: &[Output]) -> [Option<Output>; 2] {
    let usable: Vec<&Output> = all.iter().filter(|o| !is_silent(o)).collect();
    let now = in_use(Side::Speaker);
    let first = usable.iter().find(|o| now.contains(&o.id)).or(usable.first()).copied();
    let second = usable.iter().find(|o| first.is_some_and(|f| f.id != o.id)).copied();
    [first.cloned(), second.cloned()]
}

fn real(name: &str) -> bool {
    !["Sonar", "Steam Streaming"].iter().any(|x| name.contains(x))
}

pub fn outputs() -> Vec<Output> {
    devices(Direction::Render, real)
}

/// Real speakers, to fall back on.
pub fn speakers() -> Vec<Output> {
    outputs().into_iter().filter(|o| !is_silent(o)).collect()
}

/// Real microphones, to fall back on.
pub fn mics() -> Vec<Output> {
    inputs().into_iter().filter(|o| !is_cable(&o.name)).collect()
}

/// The microphone to start with on a new PC: the one Windows uses. Never the end of a cable, or we would hear ourselves.
pub fn first_input(all: &[Output]) -> Option<&Output> {
    pick_input(all, &in_use(Side::Mic))
}

fn pick_input<'a>(all: &'a [Output], now: &[String]) -> Option<&'a Output> {
    let real = || all.iter().filter(|o| !is_cable(&o.name));
    real().find(|o| now.contains(&o.id)).or_else(|| real().next())
}

/// The microphone end of a virtual cable: same driver name in the brackets.
pub fn mic_end(speaker: &str) -> Option<Output> {
    let driver = speaker.split_once('(')?.1.trim_end_matches(')');
    let all = devices(Direction::Capture, |_| true);
    all.iter().find(|d| d.name == speaker).or_else(|| all.iter().find(|d| d.name.contains(driver))).cloned()
}

pub fn inputs() -> Vec<Output> {
    devices(Direction::Capture, real)
}

/// Devices whose speaker side comes out as a microphone in other apps.
pub fn virtual_mics() -> Vec<Output> {
    devices(Direction::Render, is_cable).into_iter().filter(|o| !is_silent(o)).collect()
}

fn is_cable(name: &str) -> bool {
    name.contains("Steam Streaming Microphone") || name.to_lowercase().contains("cable")
}

struct Control {
    shared: Arc<Shared>,
    rt: rtrb::Producer<Rt>,
    /// [games, everything else]
    park: [Option<String>; 2],
    game: Vec<Capture>,
    wanted: HashMap<String, usize>,
    auto: bool,
    /// Placed by us, not by him. Given back when auto turns off.
    guessed: Vec<String>,
    /// He took these out again, so leave them alone.
    refused: Vec<String>,
    /// Apps we hold. Games have no capture of their own.
    live: HashMap<u32, (String, Option<Capture>)>,
    /// Apps that play somewhere we did not put them: scans in a row, and the device.
    astray: HashMap<u32, (u32, String)>,
    guard: Option<std::process::Child>,
    /// Where we play, as a last resort for the default speaker, and to open it again when it went away.
    out: String,
    out_name: String,
    direct: bool,
    /// When we last asked for it, and how often again because low latency was refused.
    asked: Instant,
    again: u32,
    /// Direct mode's block, in times the shortest one. Grows when this PC wakes us too late, until we are restarted.
    times: i64,
    /// Late blocks when that was last looked at.
    late: (Instant, u32),
    /// Counters as they were, for the last minute: when, what he hears, the mic side.
    gaps: std::collections::VecDeque<(Instant, [u32; 2])>,
    mic_blocks: u32,
    rounds: u32,
    /// The echo log: the last line written, and when.
    logged: (Instant, crate::echo::Report),
    /// Skips, dry buffers and moves the sound log has already told.
    heard: [u32; 4],
    started: Instant,
    /// The volume of the silent device that stands in for his speaker.
    knob: Option<IAudioEndpointVolume>,
    /// When something else changed the default speaker under us, lately.
    pulled: Vec<Instant>,
    mic: Option<Capture>,
    stream: Option<Capture>,
    /// His real microphone, the microphone end of our cable, and all such ends on this PC.
    mic_id: String,
    cable_mic: String,
    cable_mics: Vec<String>,
    /// When the cable was last seen open.
    fed: Option<Instant>,
    /// When something else changed the default microphone under us, lately.
    mic_pulled: Vec<Instant>,
}

impl Control {
    fn send(&mut self, mut c: Rt) {
        while let Err(rtrb::PushError::Full(back)) = self.rt.push(c) {
            c = back;
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// One grab for the whole game device, open as long as we run.
    fn open_game_lane(&mut self) {
        let Some(id) = self.park[0].clone() else { return self.shared.fail("games", "no silent device for games, like Steam Streaming Speakers") };
        self.game.push(keep_awake(id.clone(), self.shared.clone()));
        let (cap, rx, newest) = start_capture(move || device_client(&id), None, true, self.shared.clone());
        self.add_app(Source::new(GAME_PID, GAME, rx, newest));
        self.game.push(cap);
        // Awake, the other lane's device hands over sound much sooner too.
        if let Some(id) = self.park[1].clone() {
            self.game.push(keep_awake(id, self.shared.clone()));
        }
    }

    /// Sends the app to the silent device of its lane, and grabs it if that lane needs it.
    fn park(&mut self, pid: u32, ch: usize) -> Res<Option<Capture>> {
        let id = self.park[usize::from(ch != GAME)].clone().ok_or("silent device not found")?;
        policy::set(pid, &std::array::from_fn(|_| policy::long_id(&id)))?;
        if ch == GAME {
            return Ok(None);
        }
        // Move first: a capture that lives through the move keeps the old device's backlog.
        thread::sleep(Duration::from_millis(150));
        let (cap, rx, newest) = start_capture(move || app_client(pid), None, false, self.shared.clone());
        let mut src = Source::new(pid, ch, rx, newest);
        src.before = APP_GRAB_LATE_MS;
        self.add_app(src);
        Ok(Some(cap))
    }

    /// On a PC that is known to freeze, an app starts with the slack it would only learn through gaps.
    fn add_app(&mut self, mut src: Source) {
        if self.times > 1 {
            src.learned = START_SLACK;
        }
        self.send(Rt::Add(src));
    }

    fn need_guard(&mut self) -> Res<()> {
        // Also when it was there and died.
        if !self.guard.as_mut().is_some_and(|g| matches!(g.try_wait(), Ok(None))) {
            self.guard = Some(spawn_guard()?);
        }
        Ok(())
    }

    /// A speaker can go away for a moment: a monitor that sleeps, a cable, a driver. Nobody else opens it again.
    fn check_output(&mut self) {
        let now = self.shared.playing_to.lock().unwrap().clone();
        if self.out.is_empty() {
            return;
        }
        let (gone, full) = (now.is_empty(), self.shared.direct.load(Relaxed) || !self.direct);
        if !gone {
            self.out_name = now;
        }
        if full && !gone {
            self.again = 0;
        }
        // A monitor that just woke up often refuses low latency at first. A few more tries, or it would stay slow.
        let slow = !gone && !full && self.again < 3 && self.asked.elapsed() > Duration::from_secs(5);
        if slow || gone && self.asked.elapsed() > Duration::from_secs(2) {
            self.again += u32::from(slow);
            self.asked = Instant::now();
            // Windows gives the same monitor a new id when it comes back differently. His had nine.
            if let Some(o) = same_device(&outputs(), &self.out, &self.out_name) {
                self.out = o.id.clone();
            }
            self.send(Rt::Output { id: self.out.clone(), direct: self.direct, times: self.times });
        }
    }

    fn check_health(&mut self) {
        let sh = self.shared.clone();
        let now = [sh.gaps.load(Relaxed) + sh.skips.load(Relaxed), sh.mic_gaps.load(Relaxed) + sh.stream_gaps.load(Relaxed)];
        self.gaps.push_back((Instant::now(), now));
        while self.gaps.front().is_some_and(|g| g.0.elapsed() > Duration::from_secs(60)) {
            self.gaps.pop_front();
        }
        let then = self.gaps.front().map_or(now, |g| g.1);
        let blocks = sh.mic_blocks.load(Relaxed);
        self.rounds += 1;
        // Looking through all microphones takes longer, so not every time.
        let listening = (self.rounds % 4 == 1).then(listeners);
        let mut h = sh.health.lock().unwrap();
        h.parking = self.park.iter().flatten().count();
        h.held = self.game.iter().all(|c| c.alive.load(Relaxed));
        h.gaps = std::array::from_fn(|i| now[i].wrapping_sub(then[i]));
        h.helper = self.guard.as_mut().map(|g| matches!(g.try_wait(), Ok(None)));
        h.mic = self.mic.is_some() && blocks != self.mic_blocks;
        if let Some(l) = listening {
            h.listening = l;
        }
        self.mic_blocks = blocks;
        drop(h);
        self.log_echo();
        self.log_sound();
        self.check_late();
    }

    /// Some PCs freeze every thread for up to 10 ms now and then: a driver, anti-cheat. Then the shortest block is
    /// too short, whatever our priority. A longer one costs a few ms, broken sound costs more.
    fn check_late(&mut self) {
        let skips = self.shared.skips.load(Relaxed);
        if !self.shared.direct.load(Relaxed) || self.asked.elapsed() < Duration::from_secs(4) {
            // Opening a device is allowed to stumble.
            self.late = (Instant::now(), skips);
            return;
        }
        if skips.wrapping_sub(self.late.1) >= LATE_ENOUGH && self.times < MOST_TIMES {
            self.times *= 2;
            self.asked = Instant::now();
            let mut needs = read_needs();
            needs.insert(self.out.clone(), (self.times, now_secs()));
            if let Ok(b) = serde_json::to_vec(&needs) {
                let _ = std::fs::write(needs_file(), b);
            }
            self.append("sound", &format!("too many late blocks, now {} times the shortest\n", self.times));
            self.send(Rt::Output { id: self.out.clone(), direct: true, times: self.times });
        } else if self.late.0.elapsed() > Duration::from_secs(60) {
            self.late = (Instant::now(), skips);
        }
    }

    /// One line for every look that found something he could have heard. Numbers only.
    fn log_sound(&mut self) {
        let sh = &self.shared;
        let now = [&sh.skips, &sh.gaps, &sh.swaps, &sh.torn].map(|c| c.load(Relaxed));
        let [wait, work] = [0, 1].map(|i| sh.slowest[i].swap(0, Relaxed) as f32 / 100.0);
        let new: [u32; 4] = std::array::from_fn(|i| now[i].wrapping_sub(self.heard[i]));
        self.heard = now;
        if new == [0; 4] {
            return;
        }
        let who = |i: u32| {
            let g = sh.last_gaps[i as usize % sh.last_gaps.len()].load(Relaxed);
            let pid = (g >> 32) as u32;
            let name = if pid == GAME_PID { "the game lane".into() } else { self.live.get(&pid).map_or_else(|| pid.to_string(), |l| pretty(&l.0)) };
            format!("  {name} {:.1} ms", (g & 0xffff_ffff) as f32 / 48.0)
        };
        let whose: String = (now[1].wrapping_sub(new[1].min(sh.last_gaps.len() as u32))..now[1]).map(who).collect();
        let up = self.started.elapsed().as_secs();
        self.append("sound", &format!(
            "{:>4}:{:02}:{:02}  output skipped {:3}  ran dry {:3}  apps moved {:3}  torn {:3}  longest wait {wait:6.2} ms  longest work {work:6.2} ms  queued {:6.1} ms  direct {}{whose}\n",
            up / 3600, up / 60 % 60, up % 60, new[0], new[1], new[2], new[3], sh.delay_out.load(Relaxed) as f32 / 10.0, sh.direct.load(Relaxed)
        ));
    }

    fn append(&self, name: &str, line: &str) {
        let path = policy::data_dir().join(format!("{name}.log"));
        if std::fs::metadata(&path).is_ok_and(|m| m.len() > 2_000_000) {
            let _ = std::fs::rename(&path, policy::data_dir().join(format!("{name}.old.log")));
        }
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = f.write_all(line.as_bytes());
        }
    }

    /// One line every 10 s while the mic is on, numbers only, so a failure hours later leaves evidence.
    fn log_echo(&mut self) {
        let r = *self.shared.echo.lock().unwrap();
        if self.mic.is_none() || self.logged.0.elapsed() < Duration::from_secs(10) || r.mic == self.logged.1.mic {
            return;
        }
        self.logged = (Instant::now(), r);
        let up = self.started.elapsed().as_secs();
        let line = format!(
            "{:>4}:{:02}:{:02}  played {:6.1}  mic {:6.1}  subtracted {:6.1}  cleaned {:6.1}  ahead {:6.1} ms  clock {:5.0} ppm  shifts {}  restarts {}  output {}\n",
            up / 3600, up / 60 % 60, up % 60, r.played, r.mic, r.left, r.out, r.ahead_ms, r.ppm, r.shifts, r.restarts, self.shared.playing_to.lock().unwrap()
        );
        self.append("echo", &line);
    }

    /// Being the default speaker is only right while we place every app and can really be heard.
    fn check_default(&mut self) {
        let Some(game) = self.park[0].clone().filter(|_| !policy::ENDING.load(Relaxed)) else { return };
        let was = self.shared.keys.ours.load(Relaxed);
        // Once we gave up we stay out of it, until he turns low latency off and on.
        if self.pulled.len() <= 5 {
            self.pulled.retain(|t| t.elapsed() < Duration::from_secs(15));
        }
        let heard = !self.shared.playing_to.lock().unwrap().is_empty();
        if !self.auto || !heard || self.pulled.len() > 5 {
            if was {
                policy::step_back(Side::Speaker);
                self.shared.keys.ours.store(false, Relaxed);
            }
            return;
        }
        let silent: Vec<String> = self.park.iter().flatten().cloned().collect();
        match self.need_guard().and_then(|_| policy::stand_in(Side::Speaker, &game, &silent, &self.out)) {
            Ok(changed) => {
                if changed && was {
                    self.pulled.push(Instant::now());
                    if self.pulled.len() > 5 {
                        self.shared.fail("default speaker", "another program keeps changing it");
                    }
                }
                self.shared.keys.ours.store(true, Relaxed);
            }
            Err(e) => self.shared.fail("default speaker", e),
        }
    }

    /// The same for the microphone, so an app on Default gets the clean one. Low latency or not.
    fn check_default_mic(&mut self) {
        if policy::ENDING.load(Relaxed) {
            return;
        }
        if !self.shared.stream_to.lock().unwrap().is_empty() {
            self.fed = Some(Instant::now());
        }
        if self.mic_pulled.len() <= 5 {
            self.mic_pulled.retain(|t| t.elapsed() < Duration::from_secs(15));
        }
        let was = self.shared.mic_ours.load(Relaxed);
        // Windows cuts the cable off for a moment now and then. Changing the default each time would disturb a call.
        let fed = self.fed.is_some_and(|t| t.elapsed() < Duration::from_secs(5));
        let whole = self.mic.is_some() && !self.cable_mic.is_empty() && self.cable_mic != self.mic_id;
        if !whole || !fed || self.mic_pulled.len() > 5 {
            // Also clears up after a run that ended with the PC.
            if was || self.started.elapsed() > Duration::from_secs(10) && policy::standing_in(Side::Mic).is_some() {
                policy::step_back(Side::Mic);
                self.shared.mic_ours.store(false, Relaxed);
            }
            return;
        }
        match self.need_guard().and_then(|_| policy::stand_in(Side::Mic, &self.cable_mic, &self.cable_mics, &self.mic_id)) {
            Ok(changed) => {
                if changed && was {
                    self.mic_pulled.push(Instant::now());
                    if self.mic_pulled.len() > 5 {
                        self.shared.fail("default microphone", "another program keeps changing it");
                    }
                }
                self.shared.mic_ours.store(true, Relaxed);
            }
            Err(e) => self.shared.fail("default microphone", e),
        }
    }

    fn read_keys(&self) {
        let Some(k) = &self.knob else { return };
        if let (Ok(db), Ok(muted)) = unsafe { (k.GetMasterVolumeLevel(), k.GetMute()) } {
            self.shared.keys.level.store(10f32.powf(db / 20.0).max(1e-5).to_bits(), Relaxed);
            self.shared.keys.muted.store(muted.as_bool(), Relaxed);
        }
    }

    /// He took an app out. The default is us now, so "its own output" has to be his real speaker by name.
    fn let_out(&self, pid: u32) {
        if self.shared.keys.ours.load(Relaxed)
            && let Some(s) = policy::standing_in(Side::Speaker)
        {
            let _ = policy::set(pid, &s.before.map(|id| policy::long_id(&id)));
        }
    }

    fn take(&mut self, pid: u32, exe: &str, ch: usize) -> Res<()> {
        self.need_guard()?;
        let mut j = policy::journal_read();
        if !j.iter().any(|m| m.exe == exe) {
            let mut before = policy::get(pid)?;
            // Parked with no record of where it was: fall back to the Windows default.
            let parked: Vec<String> = self.park.iter().flatten().map(|p| policy::long_id(p)).collect();
            before.iter_mut().filter(|b| parked.contains(b)).for_each(|b| b.clear());
            j.push(Moved { exe: exe.into(), before });
            policy::journal_write(&j)?;
        }
        let cap = self.park(pid, ch)?;
        self.live.insert(pid, (exe.into(), cap));
        Ok(())
    }

    /// Another channel for an app we already hold. Crossing lanes means parking it again.
    fn shift(&mut self, pid: u32, ch: usize) {
        let Some((exe, cap)) = self.live.get(&pid).map(|(e, c)| (e.clone(), c.is_some())) else { return };
        if cap && ch != GAME {
            return self.send(Rt::Move { pid, ch });
        }
        // One that went astray is not in the game lane, it only looks like it: no grab of its own.
        if self.astray.remove(&pid).is_none() && !cap && ch == GAME {
            return;
        }
        self.drop_pid(pid);
        match self.park(pid, ch) {
            Ok(cap) => _ = self.live.insert(pid, (exe, cap)),
            Err(e) => self.shared.fail(&pretty(&exe), e),
        }
    }

    /// Stops grabbing one process. Where it plays is put back separately.
    fn drop_pid(&mut self, pid: u32) {
        self.send(Rt::Drop(pid));
        if let Some((_, Some(c))) = self.live.remove(&pid) {
            c.end();
        }
    }

    fn set_mic(&mut self, id: Option<String>) {
        self.send(Rt::Drop(MIC_PID));
        if let Some(c) = self.mic.take() {
            c.end();
        }
        self.mic_id = id.clone().unwrap_or_default();
        self.mic_pulled.clear();
        if let Some(id) = id {
            let sh = self.shared.clone();
            let (played, echo) = crate::echo::pair();
            let fx: MakeEffect = Box::new(move || {
                // Without the model the mic still works, and the self check says so.
                let ai = crate::denoise::Denoise::new().map_err(|e| sh.fail("noise cancelling", e)).ok();
                sh.ai_ready.store(ai.is_some(), Relaxed);
                let mut chain = crate::mic::Chain::new(Some(echo), ai);
                let mut k = *sh.mic.lock().unwrap();
                let mut blocks = 0;
                Box::new(move |b, when| {
                    if let Ok(g) = sh.mic.try_lock() {
                        k = *g;
                    }
                    sh.gate_says(chain.run(b, when, &k));
                    sh.echo_left.store(chain.echo_left().to_bits(), Relaxed);
                    blocks += 1;
                    if blocks >= 500
                        && let Ok(mut r) = sh.echo.try_lock()
                        && let Some(now) = chain.echo_report()
                    {
                        (*r, blocks) = (now, 0);
                    }
                })
            });
            let (cap, rx, newest) = start_capture(move || mic_client(&id), Some(fx), false, self.shared.clone());
            let mut src = Source::new(MIC_PID, MIC, rx, newest);
            // A voice can wait 10 ms; a gap in it can not be hidden.
            (src.margin, src.learned) = (480, 480);
            self.send(Rt::Add(src));
            self.send(Rt::Echo(played));
            self.mic = Some(cap);
        }
    }

    fn set_stream(&mut self, to: Option<Output>) {
        self.send(Rt::Stream(None));
        if let Some(c) = self.stream.take() {
            c.end();
        }
        (self.cable_mic, self.fed) = (String::new(), None);
        self.mic_pulled.clear();
        let Some(to) = to else { return };
        let mic = mic_end(&to.name);
        self.cable_mic = mic.as_ref().map(|m| m.id.clone()).unwrap_or_default();
        self.cable_mics = devices(Direction::Capture, is_cable).into_iter().map(|d| d.id).collect();
        *self.shared.stream_mic.lock().unwrap() = mic.as_ref().map(|m| m.name.clone()).unwrap_or_default();
        if let Some(m) = mic {
            if to.name.contains("Steam Streaming")
                && let Err(e) = policy::match_formats(&to.id, &m.id)
            {
                self.shared.fail("virtual mic format", e);
            }
            if is_cable(&to.name)
                && let Err(e) = policy::neutral_volume(&m.id)
            {
                self.shared.fail("virtual mic volume", e);
            }
        }
        let (c, tx) = feed(to.id, self.shared.clone());
        self.stream = Some(c);
        self.send(Rt::Stream(Some(tx)));
    }

    /// Lets go of apps that ignore where we put them, and takes them back once they do follow.
    fn check_astray(&mut self, found: &[Found]) {
        let [Some(game), Some(parked)] = self.park.clone() else { return };
        for f in found.iter().filter(|f| f.playing) {
            let Some(ch) = self.wanted.get(&f.exe).copied().filter(|ch| *ch != GAME && self.live.contains_key(&f.pid)) else {
                self.astray.remove(&f.pid);
                continue;
            };
            match strayed(&f.on, &parked, &game) {
                Some(name) => {
                    let seen = self.astray.entry(f.pid).or_default();
                    *seen = (seen.0 + 1, name.to_string());
                    // Moving takes an app a moment, so once does not count.
                    if seen.0 >= 2
                        && let Some(cap) = self.live.get_mut(&f.pid).and_then(|l| l.1.take())
                    {
                        self.send(Rt::Drop(f.pid));
                        cap.end();
                    }
                }
                None => {
                    if self.astray.remove(&f.pid).is_some() && self.live.get(&f.pid).is_some_and(|l| l.1.is_none()) {
                        match self.park(f.pid, ch) {
                            Ok(cap) => _ = self.live.insert(f.pid, (f.exe.clone(), cap)),
                            Err(e) => self.shared.fail(&pretty(&f.exe), e),
                        }
                    }
                }
            }
        }
        self.astray.retain(|p, _| self.live.contains_key(p));
    }

    fn put_back_unwanted(&self) {
        let out = self.shared.keys.ours.load(Relaxed);
        policy::restore_except(&|exe| self.wanted.contains_key(exe) || (out && self.refused.iter().any(|r| r == exe)));
    }

    fn scan(&mut self) {
        let found = match find_apps() {
            Ok(f) => f,
            Err(e) => return self.shared.fail("app list", e),
        };
        if self.auto {
            for f in found.iter().filter(|f| f.playing) {
                if !self.wanted.contains_key(&f.exe) && !self.refused.contains(&f.exe) {
                    self.wanted.insert(f.exe.clone(), crate::games::channel_for(&f.exe));
                    self.guessed.push(f.exe.clone());
                }
            }
        }
        for f in &found {
            if let (Some(&ch), false) = (self.wanted.get(&f.exe), self.live.contains_key(&f.pid))
                && let Err(e) = self.take(f.pid, &f.exe, ch)
            {
                self.shared.fail(&pretty(&f.exe), e);
                self.wanted.remove(&f.exe);
            }
        }
        let gone: Vec<u32> = self.live.keys().copied().filter(|p| policy::exe_path(*p).is_none()).collect();
        gone.into_iter().for_each(|p| self.drop_pid(p));
        self.check_astray(&found);
        self.put_back_unwanted();
        let mut apps: Vec<App> = Vec::new();
        for f in found {
            let ch = self.wanted.get(&f.exe).copied();
            let astray = self.astray.get(&f.pid).filter(|a| a.0 >= 2).map(|a| a.1.clone());
            match apps.iter_mut().find(|a| a.exe == f.exe) {
                Some(a) => {
                    a.playing |= f.playing;
                    a.astray = a.astray.take().or(astray);
                }
                None => apps.push(App { name: pretty(&f.exe), exe: f.exe, playing: f.playing, ch, astray }),
            }
        }
        apps.sort_by_key(|a| a.name.to_lowercase());
        *self.shared.apps.lock().unwrap() = apps;
        if let Some(r) = self.shared.repaint.lock().unwrap().as_ref() {
            r();
        }
    }
}

/// A second copy of this exe that only waits, then puts the apps back if we died.
fn spawn_guard() -> std::io::Result<std::process::Child> {
    use std::os::windows::process::CommandExt;
    const NO_WINDOW: u32 = 0x0800_0000;
    std::process::Command::new(std::env::current_exe()?).args(["guard", &std::process::id().to_string()]).creation_flags(NO_WINDOW).spawn()
}

pub struct Engine {
    pub shared: Arc<Shared>,
    tx: mpsc::Sender<Ctl>,
    thread: Option<JoinHandle<()>>,
}

impl Engine {
    /// For screenshots: made-up apps and levels, no sound devices touched.
    pub fn demo() -> Self {
        let shared = Arc::new(Shared::default());
        let app = |name: &str, ch, playing| App { exe: format!(r"C:\demo\{name}.exe"), name: name.into(), playing, ch, astray: None };
        *shared.apps.lock().unwrap() = vec![
            app("Apex Legends", Some(0), true),
            app("Discord", Some(1), true),
            app("Media Player", Some(2), true),
            app("chrome", Some(2), false),
            app("Spotify", Some(3), false),
            app("obs64", None, true),
        ];
        *shared.playing_to.lock().unwrap() = "Speakers (Realtek(R) Audio)".into();
        *shared.stream_to.lock().unwrap() = "CABLE Input".into();
        shared.direct.store(true, Relaxed);
        shared.delay.store(600, Relaxed);
        shared.delay_game.store(240, Relaxed);
        shared.keys.ours.store(true, Relaxed);
        shared.mic_ours.store(true, Relaxed);
        shared.ai_ready.store(true, Relaxed);
        shared.echo_left.store(0.1f32.to_bits(), Relaxed);
        *shared.stream_mic.lock().unwrap() = "Microphone (Steam Streaming Microphone)".into();
        let listening = vec![("Discord".into(), "Microphone (Steam Streaming Microphone)".into())];
        *shared.health.lock().unwrap() = Health { parking: 2, held: true, gaps: [0; 2], helper: Some(true), mic: true, listening };
        Self { shared, tx: mpsc::channel().0, thread: None }
    }

    /// The same on a bad day, for a look at the self check.
    pub fn demo_broken(&self) {
        let sh = &self.shared;
        sh.playing_to.lock().unwrap().clear();
        sh.direct.store(false, Relaxed);
        sh.keys.ours.store(false, Relaxed);
        sh.mic_ours.store(false, Relaxed);
        sh.delay.store(1200, Relaxed);
        sh.fail("output", "device went away");
        let mut h = sh.health.lock().unwrap();
        (h.gaps, h.mic) = ([14, 0], false);
        h.listening[0].1 = "Microphone (fifine Microphone)".into();
    }

    /// Discord with a speaker of its own, for a look at what we say then.
    pub fn demo_stuck(&self) {
        let mut apps = self.shared.apps.lock().unwrap();
        apps.iter_mut().filter(|a| a.name == "Discord").for_each(|a| a.astray = Some(format!("Speakers ({SILENT_DEVICE})")));
    }

    /// Keeps the demo meters up.
    pub fn demo_levels(&self) {
        for (i, v) in [0.62f32, 0.34, 0.48, 0.0, 0.27, 0.7].iter().enumerate() {
            self.shared.peaks[i][0].store(v.to_bits(), Relaxed);
            self.shared.peaks[i][1].store((v * 0.8).to_bits(), Relaxed);
        }
        self.shared.gate_says(crate::mic::GateView { level: -24.0, threshold: -48.0, open: true });
    }

    pub fn start() -> Self {
        let shared = Arc::new(Shared::default());
        let (tx, rx) = mpsc::channel::<Ctl>();
        let sh = shared.clone();
        let thread = thread::spawn(move || {
            let _ = initialize_mta();
            let (rt, rt_rx) = rtrb::RingBuffer::new(256);
            let (trash_tx, mut trash) = rtrb::RingBuffer::new(64);
            let s2 = sh.clone();
            let render = thread::spawn(move || render_thread(rt_rx, trash_tx, s2));
            // The variable is for tests only.
            let find = |n: &str| crate::probe::find(n, Direction::Render).ok().and_then(|d| d.get_id().ok());
            let others = std::env::var("SIPHON_OTHERS").map_or_else(|_| silent_others().map(|o| o.id.clone()), |n| find(&n));
            let park = [silent_games().map(|o| o.id.clone()), others];
            let mut c = Control { shared: sh, rt, park, game: Vec::new(), wanted: HashMap::new(), auto: false, guessed: Vec::new(), refused: Vec::new(), live: HashMap::new(), astray: HashMap::new(), guard: None, out: String::new(), out_name: String::new(), direct: false, asked: Instant::now(), again: 0, gaps: Default::default(), mic_blocks: 0, rounds: 0, logged: (Instant::now(), Default::default()), heard: [0; 4], times: 1, late: (Instant::now(), 0), started: Instant::now(), knob: None, pulled: Vec::new(), mic: None, stream: None, mic_id: String::new(), cable_mic: String::new(), cable_mics: Vec::new(), fed: None, mic_pulled: Vec::new() };
            c.knob = c.park[0].as_ref().and_then(|id| policy::volume_of(id).ok());
            c.open_game_lane();
            let mut last = Instant::now() - Duration::from_secs(9);
            loop {
                while trash.pop().is_ok() {}
                match rx.recv_timeout(Duration::from_millis(60)) {
                    Ok(Ctl::Output { id, direct }) => {
                        (c.out, c.direct, c.asked, c.again) = (id.clone(), direct, Instant::now(), 0);
                        c.times = start_with(&read_needs(), &id, now_secs());
                        c.send(Rt::Output { id, direct, times: c.times });
                    }
                    Ok(Ctl::Stream(o)) => c.set_stream(Some(o)),
                    Ok(Ctl::Mic(id)) => c.set_mic(Some(id)),
                    Ok(Ctl::Auto(on)) => {
                        c.auto = on;
                        c.refused.clear();
                        c.pulled.clear();
                        if !on {
                            // Also clears up after a run that ended with the PC.
                            policy::step_back(Side::Speaker);
                            c.shared.keys.ours.store(false, Relaxed);
                            for exe in std::mem::take(&mut c.guessed) {
                                c.wanted.remove(&exe);
                                let pids: Vec<u32> = c.live.iter().filter(|(_, v)| v.0 == exe).map(|(p, _)| *p).collect();
                                c.put_back_unwanted();
                                pids.into_iter().for_each(|p| c.drop_pid(p));
                            }
                        }
                    }
                    Ok(Ctl::Assign { exe, ch }) => {
                        let pids: Vec<u32> = c.live.iter().filter(|(_, v)| v.0 == exe).map(|(p, _)| *p).collect();
                        match ch {
                            Some(ch) => {
                                c.guessed.retain(|g| *g != exe);
                                c.refused.retain(|g| *g != exe);
                                c.wanted.insert(exe, ch);
                                pids.into_iter().for_each(|pid| c.shift(pid, ch));
                            }
                            None => {
                                c.wanted.remove(&exe);
                                c.refused.push(exe);
                                c.put_back_unwanted();
                                for p in pids {
                                    c.let_out(p);
                                    c.drop_pid(p);
                                }
                            }
                        }
                        c.scan();
                        last = Instant::now();
                    }
                    Ok(Ctl::Quit) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                        // First, so whatever starts playing now is heard.
                        policy::step_back_both();
                        c.shared.keys.ours.store(false, Relaxed);
                        c.shared.mic_ours.store(false, Relaxed);
                        c.refused.clear();
                        c.game.drain(..).for_each(Capture::end);
                        c.set_stream(None);
                        c.set_mic(None);
                        c.wanted.clear();
                        c.put_back_unwanted();
                        let pids: Vec<u32> = c.live.keys().copied().collect();
                        pids.into_iter().for_each(|p| c.drop_pid(p));
                        c.send(Rt::Quit);
                        let _ = render.join();
                        return;
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
                c.read_keys();
                if last.elapsed() > Duration::from_millis(700) {
                    c.check_output();
                    c.check_health();
                    // Apps get their place first. Discord opens its speaker again when the default changes, and only then looks where.
                    c.scan();
                    c.check_default();
                    c.check_default_mic();
                    last = Instant::now();
                }
            }
        });
        Self { shared, tx, thread: Some(thread) }
    }

    pub fn send(&self, c: Ctl) {
        let _ = self.tx.send(c);
    }

    pub fn stop(&mut self) {
        let _ = self.tx.send(Ctl::Quit);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_a_monitor_that_came_back_with_another_id() {
        let o = |id: &str, name: &str| Output { id: id.into(), name: name.into() };
        let all = [o("1", "Speakers (Realtek(R) Audio)"), o("2", "VG272K V3 (2- NVIDIA High Definition Audio)"), o("9", "Acer ET241Y (3- NVIDIA High Definition Audio)")];
        let find = |id, name| same_device(&all, id, name).map(|o| o.id.as_str());
        assert_eq!(find("2", "anything"), Some("2"));
        assert_eq!(find("5", "Acer ET241Y (2- NVIDIA High Definition Audio)"), Some("9"));
        assert_eq!(find("5", "Speakers (USB Headset)"), None);
        assert_eq!(find("5", ""), None);
    }

    /// Once, an app's sound is 2 ms short when it is needed, and there a moment later. 12 ms blocks.
    #[test]
    fn a_hiccup_is_no_longer_than_what_was_missing() {
        let (mut tx, rx) = rtrb::RingBuffer::<f32>::new(48000);
        let mut src = Source::new(1, 2, rx, Default::default());
        let (mut quiet, mut jump, mut before) = (0, 0f32, None);
        let mut made = 0usize;
        for i in 0..400 {
            // Whatever slack it had by then is used up too.
            let there = if i == 300 { (576 - 96usize).saturating_sub(src.rx.slots() / 2) } else { (i + 1) * 576 + 480 - made };
            for _ in 0..there {
                let s = 0.5 + 0.2 * (made as f32 * 0.02).sin();
                made += 1;
                let _ = tx.push(s).and_then(|_| tx.push(s));
            }
            let mut out = [0f32; 1152];
            src.mix_into(&mut out, 576);
            for s in out.iter().step_by(2).filter(|_| i > 20) {
                quiet += usize::from(s.abs() < 0.25);
                jump = jump.max((s - before.unwrap_or(*s)).abs());
                before = Some(*s);
            }
        }
        assert!(quiet > 0 && quiet < 240, "{:.1} ms silent", quiet as f32 / 48.0);
        assert!(jump < 0.03, "cut off hard: {jump}");
    }

    /// Every 6 s the PC stands still for 15 ms. Sound comes in 10 ms pieces, goes out in 12 ms blocks.
    #[test]
    fn learns_to_live_with_a_pc_that_freezes() {
        let (mut tx, rx) = rtrb::RingBuffer::<f32>::new(48000);
        let mut src = Source::new(1, 2, rx, Default::default());
        let (mut sent, mut gaps) = (0usize, Vec::new());
        for i in 0..10_000usize {
            let now = (i + 1) * 576 + 480;
            let late = if i % 500 == 499 { 720 } else { 0 };
            while sent + 480 <= now - late {
                sent += 480;
                (0..960).for_each(|_| _ = tx.push(0.1));
            }
            let missing = src.mix_into(&mut [0.0; 1152], 576);
            if missing > 0 {
                gaps.push((i, missing));
            }
        }
        let late = gaps.iter().filter(|g| g.0 > 5000).count();
        assert!(gaps.len() <= 8 && late == 0 && gaps.iter().all(|g| g.1 <= 1152), "{gaps:?}");
        assert!(src.rx.slots() / 2 < 2400, "{} ms behind", src.rx.slots() / 96);
    }

    #[test]
    fn remembers_what_an_output_needs_but_not_forever() {
        let needs: Needs = [("hdmi".to_string(), (4, 1_000_000)), ("odd".to_string(), (99, 1_000_000))].into();
        assert_eq!(start_with(&needs, "hdmi", 1_000_000 + 3600), 4);
        assert_eq!(start_with(&needs, "hdmi", 1_000_000 + WEEK + 1), 2);
        assert_eq!(start_with(&needs, "usb", 1_000_000), 1);
        assert_eq!(start_with(&needs, "odd", 1_000_000), MOST_TIMES);
    }

    #[test]
    fn only_a_wait_of_two_blocks_loses_one() {
        let waits = [(3.0, 3.0), (5.6, 3.0), (6.1, 3.0), (9.35, 3.0), (10.69, 6.0), (21.02, 12.0), (24.5, 12.0)];
        assert_eq!(waits.map(|(w, p)| lost(w, p)), [0, 0, 1, 2, 0, 0, 1]);
    }

    #[test]
    fn late_blocks_do_not_make_the_delay_run_away() {
        let (mut c, mut extra, mut worst) = (Count::default(), 0.0, 0f64);
        for i in 0..20_100 {
            // Every 400th wake-up the device loses a block, and now and then one time stamp is nonsense.
            extra += if i % 400 == 399 { 3.0 } else { 0.0 };
            let queue = 2.0 + (i % 7) as f64 * 0.1 + extra + if i % 333 == 0 { 9.0 } else { 0.0 };
            extra -= c.slipped(queue, 3.0) as f64 * 3.0;
            worst = worst.max(extra);
        }
        assert!(extra.abs() < 0.1 && worst < 3.1, "{extra} {worst}");
    }

    #[test]
    fn parks_on_a_device_nobody_listens_to() {
        let o = |id: &str, name: &str| Output { id: id.into(), name: name.into() };
        let all = [o("1", "Speakers (USB)"), o("2", "Speakers (Steam Streaming Microphone)"), o("3", "Realtek Digital Output (Realtek(R) Audio)")];
        let pick = |all: &[Output], used: &[&str]| pick_silent(all, &used.iter().map(|s| s.to_string()).collect::<Vec<_>>()).map(|o| o.id.clone());
        assert_eq!(pick(&all, &["1"]).as_deref(), Some("3"));
        // A receiver on the optical socket, or no such socket.
        assert_eq!(pick(&all, &["3"]).as_deref(), Some("2"));
        assert_eq!(pick(&all[..2], &["1"]).as_deref(), Some("2"));
        assert_eq!(pick(&all[..1], &["1"]), None);
    }

    #[test]
    fn games_get_a_cable_only_when_one_is_left_for_the_mic() {
        let o = |id: &str, name: &str| Output { id: id.into(), name: name.into() };
        let pick = |all: &[Output], used: &str| pick_games(all, &[used.to_string()]).map(|o| o.id.clone());
        let (usb, steam) = (o("usb", "Speakers (USB)"), o("steam", "Speakers (Steam Streaming Speakers)"));
        let (a, b) = (o("a", "CABLE-A Input (VB-Audio Cable A)"), o("b", "CABLE-B Input (VB-Audio Cable B)"));
        assert_eq!(pick(&[a.clone(), b.clone(), steam.clone()], "usb").as_deref(), Some("steam"));
        assert_eq!(pick(&[usb.clone(), a.clone(), b.clone()], "usb").as_deref(), Some("b"));
        // Never one he listens to.
        assert_eq!(pick(&[usb.clone(), a.clone(), b], "b").as_deref(), Some("a"));
        assert_eq!(pick(&[usb.clone(), a], "usb"), None);
        // Steam's microphone cable has a job already.
        assert_eq!(pick(&[usb, o("m", "Speakers (Steam Streaming Microphone)")], "usb"), None);
    }

    #[test]
    fn starts_with_the_mic_windows_uses_and_never_with_a_cable() {
        let o = |id: &str, name: &str| Output { id: id.into(), name: name.into() };
        let all = [o("vb", "CABLE Output (VB-Audio Virtual Cable)"), o("cam", "Microphone (Brio 100)"), o("desk", "Microphone (fifine Microphone)")];
        let pick = |now: &str| pick_input(&all, &[now.to_string()]).map(|o| o.id.clone());
        assert_eq!(pick("desk").as_deref(), Some("desk"));
        assert_eq!(pick("vb").as_deref(), Some("cam"));
        assert_eq!(pick("gone").as_deref(), Some("cam"));
        assert_eq!(pick_input(&all[..1], &["vb".to_string()]).map(|o| &o.id), None);
    }

    #[test]
    fn says_why_an_app_will_not_move() {
        let app = |on: Option<&str>| App { exe: "d.exe".into(), name: "Discord".into(), playing: true, ch: Some(1), astray: on.map(Into::into) };
        assert_eq!(app(None).stuck(1), None);
        let games = app(Some("Speakers (Steam Streaming Speakers)"));
        assert_eq!(games.shown(), Some(GAME));
        assert!(games.stuck(1).unwrap().contains("stays in Game"));
        assert_eq!(games.stuck(GAME), None);
        assert!(app(Some("Headset (Buds)")).stuck(1).unwrap().contains("straight to Headset (Buds)"));
    }

    #[test]
    fn volume_keys_change_every_channel_once_and_only_for_him() {
        // Heard = what the grab hands over, times our gain. Grabbing the games device is turned down already.
        let heard = |game: bool, level: f32, muted, ours| keys_gain(game, level, muted, ours).map(|g| g * if game { level } else { 1.0 });
        for game in [true, false] {
            assert_eq!(heard(game, 1.0, false, true), [1.0, 1.0]);
            assert_eq!(heard(game, 0.25, false, true), [0.25, 1.0]);
            assert_eq!(heard(game, 0.25, true, true), [0.0, 1.0]);
            // Not the default: his keys are for another device, so nothing changes here.
            assert_eq!(heard(game, 0.25, true, false), [1.0, 1.0]);
        }
    }

    #[test]
    fn only_an_app_that_ignores_its_place_is_astray() {
        let on = |l: &[&str]| l.iter().map(|d| (d.to_string(), format!("{d} name"))).collect::<Vec<_>>();
        let check = |l: &[&str]| strayed(&on(l), "parked", "game").map(str::to_string);
        assert_eq!(check(&["parked"]), None);
        assert_eq!(check(&[]), None);
        // Discord told to use the game device: we already have it, with or without a second sound elsewhere.
        assert_eq!(check(&["game"]).as_deref(), Some("game name"));
        assert_eq!(check(&["parked", "game"]).as_deref(), Some("game name"));
        // A program that picked a Bluetooth speaker itself.
        assert_eq!(check(&["bluetooth"]).as_deref(), Some("bluetooth name"));
        assert_eq!(check(&["parked", "bluetooth"]), None);
    }
}
