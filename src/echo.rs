//! Takes what his speaker plays out of the mic, so others do not hear themselves or his videos.
//! The output thread hands over a copy of everything it plays, with the moment it comes out of the speaker.
//! The mic's thread lines that up with the mic, sample by sample, and `cancel.rs` subtracts it.
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::cancel::{Canceller, N, SPAN};

/// Windows counts time in 100 ns.
const FRAME: f64 = 1e7 / 48000.0;
/// Time stamps can be wrong by tens of milliseconds in the same direction, and then the mic would hear a sound before
/// we think it was played, which no filter can learn. But it was always handed to us before. So the mic is lined up
/// with the newest sound there is, minus this, for the blocks that arrive late.
const SPARE: f64 = 96.0;
/// Seconds of played sound it can look back on: 1.4.
const KEEP: usize = 1 << 16;
/// Half a second.
const TOO_OLD: f64 = 24000.0;

/// The output thread's end.
pub struct Played {
    tx: rtrb::Producer<f32>,
    sent: u64,
    start: Arc<AtomicU64>,
}

/// The mic thread's end.
pub struct Echo {
    rx: rtrb::Consumer<f32>,
    /// When the very first frame would have been played, f64 bits. Moves a little when the two clocks drift apart.
    start: Arc<AtomicU64>,
    past: Vec<[f32; 2]>,
    got: u64,
    pub at: Place,
    pub own: Box<Canceller>,
    /// How far ahead of the time stamps it looks.
    pub ahead: f64,
    /// A speaker can run on its own clock, which no time stamp tells. How far it has slid, and how fast, frames a block.
    slide: f64,
    pub speed: f64,
    /// Blocks that came too late for that, lately.
    late: f64,
    sums: Sums,
    /// Its own watch: power in a stretch of 1 s, and how many such stretches in a row removed nothing.
    watch: Sums,
    stuck: u32,
    on: bool,
    input: Vec<f32>,
    out: VecDeque<f32>,
    #[cfg(debug_assertions)]
    tape: Tape,
}

/// What it did over the last few seconds, for the self check and the log. Loudness in dB.
#[derive(Clone, Copy, Debug)]
pub struct Report {
    pub played: f32,
    pub mic: f32,
    /// After subtracting, and after the clean-up too.
    pub left: f32,
    pub out: f32,
    pub ahead_ms: f32,
    pub ppm: f32,
    /// Times it moved back a block, and times it lost its place and started over.
    pub shifts: u32,
    pub restarts: u32,
}

/// Before the first report: nothing heard yet.
impl Default for Report {
    fn default() -> Self {
        Self { played: -120.0, mic: -120.0, left: -120.0, out: -120.0, ahead_ms: 0.0, ppm: 0.0, shifts: 0, restarts: 0 }
    }
}

/// It watches itself: when the speaker is clearly in the mic and nothing comes off for this long, it starts over.
/// Added 2026-12-21: twice a Siphon that had run for a day removed nothing, and only a restart helped.
const STUCK_BLOCKS: u32 = 3000;

#[derive(Default)]
struct Sums {
    power: [f64; 4],
    blocks: u32,
    shifts: u32,
    restarts: u32,
}

pub fn pair() -> (Played, Echo) {
    let (tx, rx) = rtrb::RingBuffer::new(48000);
    let start = Arc::new(AtomicU64::new(0));
    let echo = Echo { rx, start: start.clone(), past: vec![[0.0; 2]; KEEP], got: 0, at: Place::default(), own: Box::new(Canceller::new()), ahead: 0.0, slide: 0.0, speed: 0.0, late: 0.0, sums: Sums::default(), watch: Sums::default(), stuck: 0, on: false, input: Vec::with_capacity(N * 4), out: VecDeque::with_capacity(N * 4), #[cfg(debug_assertions)] tape: Tape::default() };
    (Played { tx, sent: 0, start }, echo)
}

impl Played {
    /// A stereo block whose first frame leaves the speaker at `when`.
    pub fn play(&mut self, block: &[f32], when: f64) {
        if let Ok(w) = self.tx.write_chunk_uninit(block.len()) {
            self.start.store((when - self.sent as f64 * FRAME).to_bits(), Relaxed);
            w.fill_from_iter(block.iter().copied());
            self.sent += block.len() as u64 / 2;
        }
    }
}

/// Where in the played sound the mic is now. Time stamps jump around by parts of a millisecond, and a filter that
/// is off by one frame cancels nothing above a few kHz. But both clocks run steadily, so the truth is a straight
/// line through the time stamps: this fits one, over up to two minutes.
#[derive(Default)]
pub struct Place {
    pub at: f64,
    /// Frames per block that the mic's clock runs away from the output's.
    pub drift: f64,
    pub seen: f64,
    /// Average miss over the last third of a second, to notice when the line itself has jumped.
    pub miss: f64,
    far: u32,
}

impl Place {
    /// Start of the next block in the played sound, from what the time stamps say.
    fn next(&mut self, says: f64) -> f64 {
        let guess = self.at + N as f64 + self.drift;
        let off = says - guess;
        // 2 ms away for a tenth of a second: another device, or the output stood still.
        self.far = if off.abs() > 96.0 { self.far + 1 } else { 0 };
        if self.seen == 0.0 || self.far > 10 {
            *self = Self { at: says, seen: 1.0, ..Default::default() };
            return says;
        }
        if self.far > 0 {
            // One bad time stamp says nothing.
            self.at = guess;
            return guess;
        }
        self.miss += (off - self.miss) * 0.03;
        if self.miss.abs() > 12.0 && self.seen > 100.0 {
            // The output skipped a moment. The room is still the same, so go along at once.
            self.at = guess + self.miss;
            (self.miss, self.seen) = (0.0, self.seen.min(300.0));
            return self.at;
        }
        // Least squares for a line, one point at a time.
        self.seen = (self.seen + 1.0).min(12000.0);
        let n = self.seen;
        self.at = guess + off * (4.0 * n - 2.0) / (n * (n + 1.0));
        self.drift = (self.drift + off * 6.0 / (n * (n + 1.0))).clamp(-0.25, 0.25);
        self.at
    }
}

impl Echo {
    /// Stereo in place. `when` is the moment the first frame reached the mic.
    /// While off it only keeps the played sound from piling up.
    pub fn run(&mut self, buf: &mut [f32], when: f64, on: bool) {
        self.fetch();
        if on != self.on {
            self.on = on;
            (self.input.clear(), self.out.clear());
            self.at = Place::default();
        }
        if !on {
            return;
        }
        let mut when = when - self.input.len() as f64 * FRAME;
        self.input.extend(buf.chunks_exact(2).map(|f| (f[0] + f[1]) * 0.5));
        while self.input.len() >= N {
            let mut block: [f32; N] = std::array::from_fn(|i| self.input[i]);
            let start = f64::from_bits(self.start.load(Relaxed));
            let played = if start == 0.0 {
                [[0.0; N]; 2]
            } else {
                let at = self.at.next((when - start) / FRAME);
                let most = self.got as f64 - N as f64 - 2.0;
                if self.at.seen <= 1.0 {
                    (self.ahead, self.slide, self.late) = (most - SPARE - at, 0.0, 0.0);
                    self.sums.restarts += 1;
                }
                // One late block is let go. If they keep coming too late, go back a whole block, filter and all.
                self.late = self.late * 0.99 + f64::from(at + self.ahead - self.slide > most);
                if self.late > 8.0 {
                    (self.ahead, self.late) = (self.ahead - N as f64, 0.0);
                    self.own.one_block_later();
                    self.sums.shifts += 1;
                }
                // No speaker is that late. The clock correction ran away while it had nothing to learn from.
                if self.got as f64 - (at + self.ahead - self.slide) > TOO_OLD {
                    self.own.forget();
                    (self.at, self.speed) = (Place::default(), 0.0);
                }
                self.look(at + self.ahead - self.slide)
            };
            #[cfg(debug_assertions)]
            self.tape.add(&block, &played);
            let p = |b: &[f32]| b.iter().map(|s| (*s as f64).powi(2)).sum::<f64>();
            let before = [p(&played[0]), self.own.depth[0] as f64];
            self.own.run(&mut block, &played);
            let s = &mut self.sums;
            for (sum, v) in s.power.iter_mut().zip([before[0], p(&self.input[..N]), self.own.depth[1] as f64, p(&block)]) {
                *sum += v;
            }
            s.blocks += 1;
            let w = &mut self.watch;
            for (sum, v) in w.power.iter_mut().zip([before[0], p(&self.input[..N]), self.own.depth[1] as f64, p(&block)]) {
                *sum += v;
            }
            w.blocks += 1;
            if w.blocks == 100 {
                let w = std::mem::take(&mut self.watch);
                let db = |p: f64| 10.0 * (p / (100.0 * N as f64) + 1e-12).log10();
                // Something plays, the mic hears it well under that (not him talking), and next to nothing came off.
                let idle = db(w.power[0]) > -45.0 && db(w.power[1]) > -62.0 && db(w.power[1]) < db(w.power[0]) - 8.0 && db(w.power[1]) - db(w.power[3]) < 2.0;
                self.stuck = if idle { self.stuck + 100 } else { 0 };
                if self.stuck >= STUCK_BLOCKS {
                    self.own.forget();
                    (self.at, self.speed, self.stuck) = (Place::default(), 0.0, 0);
                    self.sums.restarts += 1;
                }
            }
            if let Some(moved) = self.own.moved {
                // All of it at once and it starts to swing.
                self.speed = (self.speed + moved as f64 / SPAN as f64 * 0.4).clamp(-0.25, 0.25);
            }
            self.slide += self.speed;
            self.out.extend(&block);
            self.input.drain(..N);
            when += N as f64 * FRAME;
        }
        for f in buf.chunks_exact_mut(2) {
            // Short only at the start, and then it stays just long enough for the blocks this mic sends.
            let s = self.out.pop_front().unwrap_or(0.0);
            (f[0], f[1]) = (s, s);
        }
    }

    /// Debug: what is no longer a number, here or in the filter.
    pub fn sick(&self) -> String {
        let mut s = self.own.sick();
        for (n, v) in [("at", self.at.at), ("drift", self.at.drift), ("miss", self.at.miss), ("ahead", self.ahead), ("slide", self.slide), ("speed", self.speed), ("late", self.late)] {
            if !v.is_finite() { s += &format!(" {n}={v}"); }
        }
        if self.past.iter().flatten().any(|v| !v.is_finite()) { s += " played-history"; }
        if self.out.iter().any(|v| !v.is_finite()) { s += " out-queue"; }
        s
    }

    /// What it did since the last time this was asked.
    pub fn report(&mut self) -> Report {
        let s = std::mem::take(&mut self.sums);
        let db = |p: f64| (10.0 * (p / (s.blocks.max(1) as f64 * N as f64) + 1e-12).log10()) as f32;
        Report { played: db(s.power[0]), mic: db(s.power[1]), left: db(s.power[2]), out: db(s.power[3]), ahead_ms: (self.ahead / 48.0) as f32, ppm: (self.speed / N as f64 * 1e6) as f32, shifts: s.shifts, restarts: s.restarts }
    }

    fn fetch(&mut self) {
        let n = self.rx.slots() / 2 * 2;
        let Ok(c) = self.rx.read_chunk(n) else { return };
        for (i, s) in c.into_iter().enumerate() {
            self.past[(self.got as usize + i / 2) % KEEP][i % 2] = s;
        }
        self.got += n as u64 / 2;
    }

    /// Ten milliseconds of played sound from `at`, between two frames if need be. Silence where there is none.
    fn look(&self, at: f64) -> [[f32; N]; 2] {
        let (first, t) = (at.floor() as i64, at.fract() as f32);
        let frame = |i: i64| if i >= 0 && (i as u64) < self.got && i as u64 + (KEEP as u64) > self.got { self.past[i as usize % KEEP] } else { [0.0; 2] };
        let mut out = [[0.0; N]; 2];
        for i in 0..N {
            let p: [[f32; 2]; 4] = std::array::from_fn(|j| frame(first + i as i64 + j as i64 - 1));
            for (s, o) in out.iter_mut().enumerate() {
                let [p0, p1, p2, p3] = [p[0][s], p[1][s], p[2][s], p[3][s]];
                let (c1, c2, c3) = (0.5 * (p2 - p0), p0 - 2.5 * p1 + 2.0 * p2 - 0.5 * p3, 0.5 * (p3 - p0) + 1.5 * (p1 - p2));
                o[i] = ((c3 * t + c2) * t + c1) * t + p1;
            }
        }
        out
    }
}

/// For tuning on the real speaker, never in the version he uses: while the file `go` is in the folder SIPHON_SELFTEST,
/// the mic and the played sound, lined up, are kept. Taking `go` away writes them to `tape.f32`: mic, left, right.
#[cfg(debug_assertions)]
#[derive(Default)]
struct Tape {
    blocks: usize,
    on: bool,
    sound: Vec<f32>,
}

#[cfg(debug_assertions)]
impl Tape {
    fn add(&mut self, mic: &[f32; N], played: &[[f32; N]; 2]) {
        self.blocks += 1;
        if self.blocks.is_multiple_of(50) {
            let Some(dir) = std::env::var_os("SIPHON_SELFTEST").map(std::path::PathBuf::from) else { return };
            let go = dir.join("go").exists();
            if self.on && !go {
                let _ = std::fs::write(dir.join("tape.f32"), self.sound.iter().flat_map(|s| s.to_le_bytes()).collect::<Vec<u8>>());
                self.sound = Vec::new();
            }
            self.on = go;
        }
        // Two minutes at most.
        if self.on && self.sound.len() < 120 * 48000 * 3 {
            self.sound.extend((0..N).flat_map(|i| [mic[i], played[0][i], played[1][i]]));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_two_clocks_that_drift_apart_behind_jumpy_time_stamps() {
        // 80 millionths apart, time stamps wrong by up to 0.4 ms.
        let (mut p, mut x, mut worst) = (Place::default(), 1u32, 0f64);
        for i in 0..18000u32 {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            let jump = (x >> 16) as f64 / 65536.0 * 38.4 - 19.2;
            let truth = 5000.0 + i as f64 * 480.0 * (1.0 + 80e-6);
            let got = p.next(truth + jump);
            if i > 3000 {
                worst = worst.max((got - truth).abs());
            }
        }
        assert!(worst < 1.5, "{worst:.2} frames off");
    }

    /// His monitor does this: 70 millionths. Here it is 250, so the filter also has to move back a block on the way.
    #[test]
    fn follows_a_speaker_that_runs_on_its_own_clock() {
        let (mut out, mut ear) = pair();
        let mut x = 1u32;
        let mut noise = || {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            (x >> 16) as f32 / 65536.0 - 0.5
        };
        // Noise without the highest pitches, or the line between two frames is too rough a guess.
        let mut last = [0f32; 3];
        let sound: Vec<f32> = (0..1600 * N).map(|_| { last = [noise(), last[0], last[1]]; (last[0] + last[1] * 2.0 + last[2]) / 4.0 }).collect();
        let send = |out: &mut Played, i: usize| out.play(&sound[i * N..(i + 1) * N].iter().flat_map(|s| [*s; 2]).collect::<Vec<_>>(), 1e12 + i as f64 * 1e5);
        send(&mut out, 0);
        let mut left = [0f32; 2];
        for i in 0..1590 {
            send(&mut out, i + 1);
            let mut mic: Vec<f32> = (0..N).flat_map(|j| {
                // It sounds 60 ms later at first, and a little sooner all the time.
                let at = (i * N + j) as f64 * (1.0 + 250e-6) - 2880.0;
                let (k, t) = (at.floor(), at.fract() as f32);
                let s = if k < 0.0 { 0.0 } else { sound[k as usize] * (1.0 - t) + sound[k as usize + 1] * t };
                [s * 0.3; 2]
            }).collect();
            ear.run(&mut mic, 1e12 + i as f64 * 1e5, true);
            if i >= 1300 {
                (0..2).for_each(|s| left[s] += ear.own.depth[s]);
            }
        }
        let (cut, ppm) = (10.0 * (left[1] / left[0]).log10(), ear.speed / N as f64 * 1e6);
        assert!(cut < -15.0 && (ppm + 250.0).abs() < 40.0, "{cut:.1} dB, {ppm:.0} ppm");
    }

    /// What his log showed after a day: the speaker plays, the mic hears it about 12 dB lower, nothing comes off.
    /// Then it starts over. Him talking over the music must never look like that.
    #[test]
    fn starts_over_when_nothing_comes_off_but_not_while_he_talks() {
        let restarts = |mic_of: &dyn Fn(f32, f32) -> f32| {
            let (mut out, mut ear) = pair();
            let mut x = 7u32;
            let mut noise = move || { x = x.wrapping_mul(1664525).wrapping_add(1013904223); (x >> 16) as f32 / 65536.0 - 0.5 };
            let sound: Vec<f32> = (0..4600 * N).map(|_| noise() * 0.055).collect();
            let other: Vec<f32> = (0..4600 * N).map(|_| noise()).collect();
            let send = |out: &mut Played, i: usize| out.play(&sound[i * N..(i + 1) * N].iter().flat_map(|s| [*s; 2]).collect::<Vec<_>>(), 1e12 + i as f64 * 1e5);
            send(&mut out, 0);
            let mut n = 0;
            for i in 0..4500 {
                send(&mut out, i + 1);
                let mut mic: Vec<f32> = (i * N..(i + 1) * N).flat_map(|k| [mic_of(sound[k], other[k]); 2]).collect();
                ear.run(&mut mic, 1e12 + i as f64 * 1e5, true);
                n += ear.report().restarts;
            }
            n
        };
        // A sound in the mic, 12 dB under what plays, that no filter can explain.
        assert!(restarts(&|_, o| o * 0.0138) >= 1);
        // Him talking, louder than the music.
        assert_eq!(restarts(&|s, o| s * 0.25 + o * 0.2), 1);
    }

    /// After days of running it looked for sound that was long gone, and heard nothing ever again.
    #[test]
    fn never_looks_for_sound_that_is_long_gone() {
        let (mut out, mut ear) = pair();
        let send = |out: &mut Played, i: usize| out.play(&[0.1; N * 2], 1e12 + i as f64 * 1e5);
        send(&mut out, 0);
        let mut heard = Vec::new();
        for i in 0..3000 {
            send(&mut out, i + 1);
            // What 62 millionths add up to in seven hours.
            if i == 200 { ear.slide = 72000.0 }
            ear.run(&mut [0.0; N * 2], 1e12 + i as f64 * 1e5, true);
            if i % 500 == 499 { heard.push(ear.report().played) }
        }
        assert!(*heard.last().unwrap() > -30.0, "{heard:?}");
    }

    #[test]
    fn finds_its_place_again_after_the_output_stood_still() {
        let mut p = Place::default();
        (0..500).for_each(|i| _ = p.next(i as f64 * 480.0));
        // 1 ms lost, then everything starts over somewhere else.
        let got = (500..600).map(|i| p.next(i as f64 * 480.0 + 48.0)).last().unwrap();
        assert!((got - (599.0 * 480.0 + 48.0)).abs() < 3.0, "{got}");
        let got = (500..600).map(|i| p.next(i as f64 * 480.0 - 30000.0)).last().unwrap();
        assert!((got - (599.0 * 480.0 - 30000.0)).abs() < 1.0, "{got}");
    }
}
