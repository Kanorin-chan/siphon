//! Learns how his speaker sounds at the mic and subtracts it: a partitioned Kalman filter in the frequency domain.
//! Then a light clean-up of what the filter could not explain. His voice only raises the filter's doubt, never its step.
use std::sync::Arc;

use realfft::num_complex::Complex32 as C;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};

/// 10 ms at 48 kHz.
pub const N: usize = 480;
const F: usize = N + 1;
/// The longest way from the output thread over speaker and room to the mic that it can learn, in blocks of 10 ms.
/// His monitor alone takes over 100 ms to play what it gets over HDMI.
const PARTS: usize = 40;

/// How fast it forgets a room. Lower follows him moving about faster, higher cancels a bit deeper.
const REMEMBER: f32 = 0.998;
/// How far the clean-up overshoots what it thinks is left. More removes more, and dulls him while both talk.
/// Tuned on a recording of his speaker in his room, up to shouting, and on made-up rooms.
const OVERSHOOT: f32 = 8.0;
/// How unsure it is about a weight it never learned, for the first block of the room; later blocks are quieter.
/// Also the most it may ever become: the doubt it adds grows with the weights, so without this ceiling big weights
/// made room for bigger ones until they ran away. Found 2026-12-21 after about an hour of quiet sound and his voice.
const PRIOR: f32 = 0.05;
const PRIOR_FALL: f32 = 0.9;
/// Echo power left after 10 ms, for the part of the room longer than the filter.
const FADE: f32 = 0.7;

/// A delay turns high pitches further than low ones. Read from 200 Hz to 2 kHz, every so many blocks.
const TELLS: std::ops::Range<usize> = 4..40;
pub const SPAN: usize = 64;

type Spec = [C; F];
const NIL: C = C::new(0.0, 0.0);

struct Fft {
    to: Arc<dyn RealToComplex<f32>>,
    back: Arc<dyn ComplexToReal<f32>>,
    time: [f32; N * 2],
    work: Vec<C>,
}

impl Fft {
    fn new() -> Self {
        let mut p = RealFftPlanner::new();
        let (to, back) = (p.plan_fft_forward(N * 2), p.plan_fft_inverse(N * 2));
        let work = vec![NIL; to.get_scratch_len().max(back.get_scratch_len())];
        Self { to, back, time: [0.0; N * 2], work }
    }

    /// `time` to a spectrum.
    fn go(&mut self, out: &mut Spec) {
        let n = self.to.get_scratch_len();
        let _ = self.to.process_with_scratch(&mut self.time, out, &mut self.work[..n]);
    }

    /// A spectrum to `time`. Eats the spectrum.
    fn come(&mut self, s: &mut Spec) {
        (s[0].im, s[F - 1].im) = (0.0, 0.0);
        let n = self.back.get_scratch_len();
        let _ = self.back.process_with_scratch(s, &mut self.time, &mut self.work[..n]);
        self.time.iter_mut().for_each(|v| *v /= (N * 2) as f32);
    }
}

/// The path from one side of the output to the mic.
struct Path {
    /// The last two blocks.
    past: [[f32; N]; 2],
    x: Vec<Spec>,
    w: Vec<Spec>,
    /// How unsure each weight is.
    p: Vec<[f32; F]>,
}

pub struct Canceller {
    fft: Fft,
    /// From the left and the right side of the output.
    way: [Path; 2],
    /// Power of the last block: the mic, and what was left after subtracting.
    pub depth: [f32; 2],
    /// How many frames later than `SPAN` blocks ago the room answers, by what the filter learned. There once per span.
    pub moved: Option<f32>,
    /// The filter as it was then, the part that tells: side, block, pitch.
    before: Vec<[C; TELLS.end]>,
    since: usize,
    at: usize,
    fix: usize,
    doubt: [f32; F],
    clean: CleanUp,
}

impl Canceller {
    pub fn new() -> Self {
        // Later parts of a room are quieter, so it starts out surer about them.
        let path = || Path { past: [[0.0; N]; 2], x: vec![[NIL; F]; PARTS], w: vec![[NIL; F]; PARTS], p: (0..PARTS).map(|i| [PRIOR * PRIOR_FALL.powi(i as i32); F]).collect() };
        Self { fft: Fft::new(), way: [path(), path()], depth: [0.0; 2], moved: None, before: vec![[NIL; TELLS.end]; PARTS * 2], since: 0, at: 0, fix: 0, doubt: [0.0; F], clean: CleanUp::new() }
    }

    /// `played` is [left, right], from a little after this moment on the mic. Mic in, voice out, 10 ms later.
    pub fn run(&mut self, mic: &mut [f32; N], played: &[[f32; N]; 2]) {
        self.at = (self.at + PARTS - 1) % PARTS;
        let mut echo = [NIL; F];
        // What the filter still might get wrong, as power.
        let mut open = [1e-9f32; F];
        for (s, new) in self.way.iter_mut().zip(played) {
            self.fft.time[..N].copy_from_slice(&s.past[0]);
            self.fft.time[N..].copy_from_slice(new);
            s.past = [*new, s.past[0]];
            self.fft.go(&mut s.x[self.at]);
            for i in 0..PARTS {
                let (x, w, p) = (&s.x[(self.at + i) % PARTS], &s.w[i], &s.p[i]);
                for f in 0..F {
                    echo[f] += x[f] * w[f];
                    open[f] += 0.5 * p[f] * x[f].norm_sqr();
                }
            }
        }
        self.fft.come(&mut echo);
        let heard: [f32; N] = std::array::from_fn(|i| self.fft.time[N + i]);
        let left: [f32; N] = std::array::from_fn(|i| mic[i] - heard[i]);
        self.depth = [&*mic, &left].map(|b| b.iter().map(|s| s * s).sum());
        // Learn from what is left.
        self.fft.time[..N].fill(0.0);
        self.fft.time[N..].copy_from_slice(&left);
        let mut e = [NIL; F];
        self.fft.go(&mut e);
        for f in 0..F {
            let now = e[f].norm_sqr();
            self.doubt[f] = 0.8 * self.doubt[f] + 0.2 * now;
            // Louder than expected is him talking, so believe it at once.
            open[f] += self.doubt[f].max(now);
        }
        let keep = REMEMBER * REMEMBER;
        for s in &mut self.way {
            for i in 0..PARTS {
                let (x, w, p) = (&s.x[(self.at + i) % PARTS], &mut s.w[i], &mut s.p[i]);
                for f in 0..F {
                    let step = p[f] / open[f];
                    w[f] += x[f].conj() * e[f] * step;
                    p[f] = (keep * (1.0 - 0.5 * step * x[f].norm_sqr()).max(0.0) * p[f] + (1.0 - keep) * w[f].norm_sqr() + 1e-10).min(PRIOR * PRIOR_FALL.powi(i as i32));
                }
            }
            // Each block of weights may only reach 10 ms. Keeping all to that every time is costly, so in turns.
            for i in [self.fix, (self.fix + PARTS / 2) % PARTS] {
                self.fft.come(&mut s.w[i]);
                self.fft.time[N..].fill(0.0);
                self.fft.go(&mut s.w[i]);
            }
        }
        self.fix = (self.fix + 1) % PARTS;
        self.since += 1;
        self.moved = (self.since == SPAN).then(|| self.look_back());
        let played = self.way.iter().map(|s| TALK.map(|f| s.x[self.at][f].norm_sqr()).sum::<f32>()).sum();
        *mic = self.clean.run(&mut self.fft, &left, &heard, played, self.depth);
    }
}

impl Canceller {
    fn look_back(&mut self) -> f32 {
        let (mut turn, mut all) = (0f32, 1e-12f32);
        for (old, new) in self.before.iter_mut().zip(self.way.iter().flat_map(|s| &s.w)) {
            for f in TELLS {
                let (w, c) = (f as f32 * std::f32::consts::PI / N as f32, new[f] * old[f].conj());
                (turn, all) = (turn - w * c.im, all + w * w * c.re.max(0.0));
                old[f] = new[f];
            }
        }
        self.since = 0;
        (turn / all).clamp(-8.0, 8.0)
    }

    /// The biggest weight and the biggest doubt anywhere in the filter. For the soak test: they must not run away.
    pub fn biggest(&self) -> [f32; 2] {
        let top = |m: f32, v: f32| if v > m || v.is_nan() { v } else { m };
        let w = self.way.iter().flat_map(|s| s.w.iter().flatten()).map(|c| c.norm_sqr()).fold(0.0, top).sqrt();
        [w, self.way.iter().flat_map(|s| s.p.iter().flatten()).copied().fold(0.0, top)]
    }

    /// Debug: the numbers that decide what comes out of one block.
    pub fn state(&self) -> String {
        let c = &self.clean;
        let mx = |v: &[f32]| v.iter().fold(0f32, |m, x| m.max(x.abs()));
        let mn = |v: &[f32]| v.iter().fold(f32::MAX, |m, x| m.min(*x));
        let w = self.way.iter().flat_map(|s| s.w.iter().flatten()).map(|c| c.norm_sqr()).fold(0f32, f32::max).sqrt();
        format!("w {w:.2e} depth {:.2e}/{:.2e} lately {:.2e} now {:.2e} rest {:?} open {:.4} proven {:.3} gain {:.2e}..{:.2e} leak {:.2e}..{:.2e} echo<={:.2e} tail<={:.2e}", self.depth[0], self.depth[1], c.lately, c.now, c.rest, c.open, c.proven, mn(&c.gain), mx(&c.gain), mn(&c.leak), mx(&c.leak), mx(&c.echo), mx(&c.tail))
    }

    /// Debug: every number that carries over from block to block, and whether it is still a number.
    pub fn sick(&self) -> String {
        let bad = |v: &mut dyn Iterator<Item = f32>| v.filter(|x| !x.is_finite()).count();
        let mut out = String::new();
        for (k, s) in self.way.iter().enumerate() {
            let n = [bad(&mut s.w.iter().flatten().flat_map(|c| [c.re, c.im])), bad(&mut s.p.iter().flatten().copied()), bad(&mut s.x.iter().flatten().flat_map(|c| [c.re, c.im])), bad(&mut s.past.iter().flatten().copied())];
            if n.iter().any(|v| *v > 0) { out += &format!(" side{k} w,p,x,past={n:?}"); }
        }
        let c = &self.clean;
        let n = [bad(&mut self.doubt.iter().copied()), bad(&mut c.echo.iter().copied()), bad(&mut c.leak.iter().copied()), bad(&mut c.gain.iter().copied()), bad(&mut c.tail.iter().copied()), bad(&mut c.past.iter().flatten().copied())];
        if n.iter().any(|v| *v > 0) { out += &format!(" doubt,echo,leak,gain,tail,past={n:?}"); }
        for (name, v) in [("lately", c.lately), ("now", c.now), ("open", c.open), ("proven", c.proven), ("rest0", c.rest[0]), ("rest3", c.rest[3]), ("depth0", self.depth[0]), ("depth1", self.depth[1])] {
            if !v.is_finite() { out += &format!(" {name}={v}"); }
        }
        out
    }

    /// What it leaves of the speaker at best, lately, as power. 1 = nothing proven.
    pub fn left(&self) -> f32 {
        self.clean.proven
    }

    /// Forgets the room and starts learning again, without new memory.
    pub fn forget(&mut self) {
        for s in &mut self.way {
            s.past = [[0.0; N]; 2];
            s.x.iter_mut().for_each(|x| *x = [NIL; F]);
            s.w.iter_mut().for_each(|w| *w = [NIL; F]);
            s.p.iter_mut().enumerate().for_each(|(i, p)| *p = [PRIOR * PRIOR_FALL.powi(i as i32); F]);
        }
        (self.doubt, self.depth, self.moved, self.since) = ([0.0; F], [0.0; 2], None, 0);
        self.before.iter_mut().for_each(|b| *b = [NIL; TELLS.end]);
        self.clean.forget();
    }

    /// From now on it gets the played sound one block later than before. Moves what it learned along.
    pub fn one_block_later(&mut self) {
        self.at = (self.at + 1) % PARTS;
        for s in &mut self.way {
            s.w.rotate_left(1);
            s.w[PARTS - 1] = [NIL; F];
            s.p.rotate_left(1);
            s.p[PARTS - 1] = s.p[PARTS - 2];
            s.past[0] = s.past[1];
        }
        self.look_back();
    }
}

/// Turns down what still sounds like the echo, bin by bin, as far as his own voice does not cover it.
struct CleanUp {
    window: [f32; N * 2],
    past: [[f32; N]; 2],
    tail: [f32; N],
    /// Power of the echo we took out, fading like a room does.
    echo: [f32; F],
    /// How much of that is usually left over.
    leak: [f32; F],
    gain: [f32; F],
    /// Power lately played, for as long as it can still be on its way.
    lately: f32,
    /// Power in the mic now.
    now: f32,
    /// How much of what is played is still in the mic when nobody talks, for each loudness by itself: a small speaker
    /// distorts when it is loud. Starts out expecting a lot, so a loudness it never heard is muted, not let through.
    rest: [f32; LOUD.len() + 1],
    /// How far it is open for his voice.
    open: f32,
    /// Mic and left over, smoothed.
    depth: [f32; 2],
    /// What the filter leaves of the speaker at best, lately. 1 = nothing proven, and it goes back there by itself.
    proven: f32,
}

/// Borders between the loudnesses, in dB of what is played.
const LOUD: [f32; 3] = [-30.0, -20.0, -12.0];
/// Where voices are: 200 Hz to 6 kHz.
const TALK: std::ops::Range<usize> = 4..120;

impl CleanUp {
    fn forget(&mut self) {
        let window = self.window;
        *self = Self { window, ..Self::new() };
    }

    fn new() -> Self {
        let window = std::array::from_fn(|i| (std::f32::consts::PI * (i as f32 + 0.5) / (N * 2) as f32).sin());
        Self { window, past: [[0.0; N]; 2], tail: [0.0; N], echo: [0.0; F], leak: [0.5; F], gain: [1.0; F], lately: 0.0, now: 0.0, rest: [0.05, 0.1, 0.2, 0.3], open: 1.0, depth: [0.0; 2], proven: 1.0 }
    }

    fn run(&mut self, fft: &mut Fft, left: &[f32; N], heard: &[f32; N], played: f32, depth: [f32; 2]) -> [f32; N] {
        let mut spec = [[NIL; F]; 2];
        for ((s, new), past) in spec.iter_mut().zip([left, heard]).zip(&mut self.past) {
            for i in 0..N {
                (fft.time[i], fft.time[N + i]) = (past[i] * self.window[i], new[i] * self.window[N + i]);
            }
            *past = *new;
            fft.go(s);
        }
        let [e, y] = &mut spec;
        let mut want = [0f32; F];
        let (mut all, mut ours) = (1e-9f32, 1e-9f32);
        for f in 0..F {
            self.echo[f] = y[f].norm_sqr().max(self.echo[f] * FADE);
            // Never louder than the mic itself: while it learns, the filter can guess wrong.
            let raw = e[f] + y[f];
            if raw.norm_sqr() < e[f].norm_sqr() {
                e[f] = raw;
            }
            let power = e[f].norm_sqr() + 1e-12;
            if self.echo[f] > 1e-5 {
                // The lowest this gets is when only the speaker plays. His voice is on top of it, so creep up slowly.
                let now = (power / self.echo[f]).min(4.0);
                self.leak[f] += (now - self.leak[f]) * if now < self.leak[f] { 0.2 } else { 0.002 };
            }
            if TALK.contains(&f) {
                all += power;
                ours += self.leak[f] * self.echo[f];
            }
            want[f] = (1.0 - OVERSHOOT * self.leak[f] * self.echo[f] / power).max(0.01);
        }
        // Nobody but the speaker: everything down, not only the bins that look like it.
        self.lately = played.max(self.lately * 0.95);
        self.now += (all - self.now) * 0.5;
        // The spectrum of a block adds up to its power times its length squared.
        let db = 10.0 * (self.lately / (N * N * 4) as f32 + 1e-10).log10();
        let class = LOUD.iter().filter(|b| db > **b).count();
        let rest = &mut self.rest[class];
        if db > -65.0 {
            let share = (self.now / self.lately).min(0.3);
            *rest += (share - *rest) * if share < *rest { 0.04 } else { 0.002 };
        }
        (0..2).for_each(|i| self.depth[i] += (depth[i] - self.depth[i]) * 0.2);
        // Forgotten within a minute or so: until then he may have moved, or the speaker's clock slid.
        self.proven += (1.0 - self.proven) * 0.0007;
        if db > -40.0 && self.depth[0] > 1e-3 {
            let left = self.depth[1] / self.depth[0];
            if left < self.proven {
                self.proven += (left - self.proven) * 0.05;
            }
        }
        // Proven, it takes his voice by what the filter says is left. Until then it only opens for much more than the
        // speaker can explain, and only if that lasts: a scream out of nowhere is muted, not let through.
        let doubt = if class == 0 { 0.0 } else { ((self.proven - 0.15) / 0.2).clamp(0.0, 1.0) };
        let (margin, quick) = ([2.0, 2.5, 4.0, 6.0][class], [0.7, 0.5, 0.25, 0.15][class]);
        let voice = ((self.now / (*rest * self.lately + 1e-9) - margin) / (margin * 2.0)).clamp(0.003, 1.0);
        let easy = ((all / ours - 2.0) / 4.0).clamp(0.1, 1.0);
        let voice = easy + (voice.min(easy) - easy) * doubt;
        self.open += (voice - self.open) * if voice > self.open { quick + (1.0 - quick) * (1.0 - doubt) } else { 0.4 + 0.6 * (1.0 - doubt) };
        let voice = self.open;
        for f in 0..F {
            let (a, b) = (want[f.saturating_sub(1)], want[(f + 1).min(F - 1)]);
            let g = (a + want[f] * 2.0 + b) / 4.0 * voice;
            self.gain[f] += (g - self.gain[f]) * 0.6;
            e[f] *= self.gain[f];
        }
        fft.come(e);
        let out = std::array::from_fn(|i| self.tail[i] + fft.time[i] * self.window[i]);
        (0..N).for_each(|i| self.tail[i] = fft.time[N + i] * self.window[N + i]);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mutes_a_loud_sound_it_never_heard() {
        let mut c = Canceller::new();
        let (mut x, mut wait) = (1u32, std::collections::VecDeque::from(vec![0.0f32; 9000]));
        let (mut before, mut after) = (0f32, 0f32);
        for b in 0..150 {
            let mut play = [[0f32; N]; 2];
            let mut mic: [f32; N] = std::array::from_fn(|i| {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                // Half a second of silence, then full blast.
                let s = if b < 50 { 0.0 } else { (x >> 16) as f32 / 65536.0 * 1.8 - 0.9 };
                (play[0][i], play[1][i]) = (s, s);
                wait.push_back(s);
                wait.pop_front().unwrap() * 0.2
            });
            before += mic.iter().map(|s| s * s).sum::<f32>();
            c.run(&mut mic, &play);
            after += mic.iter().map(|s| s * s).sum::<f32>();
        }
        let cut = 10.0 * (after / before).log10();
        assert!(cut < -20.0, "{cut:.1} dB");
    }

    #[test]
    fn takes_the_speaker_out_and_leaves_his_voice() {
        let mut c = Canceller::new();
        let (mut x, mut wait) = (1u32, std::collections::VecDeque::from(vec![0.0f32; 2000]));
        let (mut before, mut after, mut his, mut kept) = (0f32, 0f32, 0f32, 0f32);
        let mut late = [0f32; N];
        for b in 0..600 {
            // 4 s of speaker alone, then 2 s of only him.
            let (speaker, voice) = (b < 400, b >= 400);
            let mut mic = [0f32; N];
            let mut play = [[0f32; N]; 2];
            for i in 0..N {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                let s = if speaker { (x >> 16) as f32 / 65536.0 - 0.5 } else { 0.0 };
                (play[0][i], play[1][i]) = (s, s * 0.5);
                wait.push_back(s);
                // Two ways through the room.
                mic[i] = wait[900] * 0.2 + wait[0] * 0.1;
                wait.pop_front();
            }
            let echo = mic.map(|v| v * v).iter().sum::<f32>();
            let say: [f32; N] = std::array::from_fn(|i| if voice { ((b * N + i) as f32 * 0.05).sin() * 0.1 } else { 0.0 });
            (0..N).for_each(|i| mic[i] += say[i]);
            c.run(&mut mic, &play);
            let out = mic.map(|v| v * v).iter().sum::<f32>();
            if (200..395).contains(&b) {
                (before, after) = (before + echo, after + out);
            }
            if b > 450 {
                (his, kept) = (his + late.map(|v| v * v).iter().sum::<f32>(), kept + out);
            }
            late = say;
        }
        let (cut, voice) = (10.0 * (after / before).log10(), 10.0 * (kept / his).log10());
        assert!(cut < -30.0 && voice.abs() < 0.5, "speaker {cut:.1} dB, voice {voice:.1} dB");
    }
}
