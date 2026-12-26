//! Filters, limiter and the per-channel chain. Everything is 48 kHz stereo f32.
use serde::{Deserialize, Serialize};
use std::f64::consts::PI;

pub const SR: f64 = 48000.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Kind {
    Peak,
    LowShelf,
    HighShelf,
    HighPass,
    LowPass,
    Notch,
}

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub struct Band {
    pub on: bool,
    pub kind: Kind,
    pub freq: f32,
    pub gain: f32,
    pub q: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Coef {
    pub b: [f64; 3],
    pub a: [f64; 2],
}

impl Coef {
    pub const FLAT: Coef = Coef { b: [1.0, 0.0, 0.0], a: [0.0, 0.0] };

    /// RBJ cookbook biquads.
    pub fn new(b: &Band, sr: f64) -> Coef {
        let gainless = matches!(b.kind, Kind::HighPass | Kind::LowPass | Kind::Notch);
        if !b.on || (!gainless && b.gain.abs() < 0.01) {
            return Coef::FLAT;
        }
        let amp = 10f64.powf(b.gain as f64 / 40.0);
        let w = 2.0 * PI * (b.freq as f64).clamp(10.0, sr * 0.49) / sr;
        let (sn, cs) = w.sin_cos();
        let al = sn / (2.0 * (b.q as f64).max(0.05));
        let sq = 2.0 * amp.sqrt() * al;
        let (b0, b1, b2, a0, a1, a2) = match b.kind {
            Kind::Peak => (1.0 + al * amp, -2.0 * cs, 1.0 - al * amp, 1.0 + al / amp, -2.0 * cs, 1.0 - al / amp),
            Kind::LowShelf => (
                amp * ((amp + 1.0) - (amp - 1.0) * cs + sq),
                2.0 * amp * ((amp - 1.0) - (amp + 1.0) * cs),
                amp * ((amp + 1.0) - (amp - 1.0) * cs - sq),
                (amp + 1.0) + (amp - 1.0) * cs + sq,
                -2.0 * ((amp - 1.0) + (amp + 1.0) * cs),
                (amp + 1.0) + (amp - 1.0) * cs - sq,
            ),
            Kind::HighShelf => (
                amp * ((amp + 1.0) + (amp - 1.0) * cs + sq),
                -2.0 * amp * ((amp - 1.0) + (amp + 1.0) * cs),
                amp * ((amp + 1.0) + (amp - 1.0) * cs - sq),
                (amp + 1.0) - (amp - 1.0) * cs + sq,
                2.0 * ((amp - 1.0) - (amp + 1.0) * cs),
                (amp + 1.0) - (amp - 1.0) * cs - sq,
            ),
            Kind::HighPass => ((1.0 + cs) / 2.0, -(1.0 + cs), (1.0 + cs) / 2.0, 1.0 + al, -2.0 * cs, 1.0 - al),
            Kind::LowPass => ((1.0 - cs) / 2.0, 1.0 - cs, (1.0 - cs) / 2.0, 1.0 + al, -2.0 * cs, 1.0 - al),
            Kind::Notch => (1.0, -2.0 * cs, 1.0, 1.0 + al, -2.0 * cs, 1.0 - al),
        };
        Coef { b: [b0 / a0, b1 / a0, b2 / a0], a: [a1 / a0, a2 / a0] }
    }

    pub fn db_at(&self, freq: f64, sr: f64) -> f64 {
        let w = 2.0 * PI * freq / sr;
        let (s1, c1) = w.sin_cos();
        let (s2, c2) = (2.0 * w).sin_cos();
        let n = ((self.b[0] + self.b[1] * c1 + self.b[2] * c2).powi(2) + (self.b[1] * s1 + self.b[2] * s2).powi(2)).sqrt();
        let d = ((1.0 + self.a[0] * c1 + self.a[1] * c2).powi(2) + (self.a[0] * s1 + self.a[1] * s2).powi(2)).sqrt();
        20.0 * (n / d).max(1e-9).log10()
    }
}

/// 10 EQ bands + bass, voice, treble.
pub const STAGES: usize = 13;

#[derive(Clone, Copy)]
pub struct ChanParams {
    pub coefs: [Coef; STAGES],
    /// Run the EQ at 96 kHz. The coefficients must be made for that rate.
    pub double: bool,
    pub boost: f32,
    /// Smart Volume, 0 = off, 1 = full.
    pub smart: f32,
    /// [what he hears, what others hear]
    pub gain: [f32; 2],
}

impl Default for ChanParams {
    fn default() -> Self {
        Self { coefs: [Coef::FLAT; STAGES], double: false, boost: 1.0, smart: 0.0, gain: [1.0, 0.0] }
    }
}

/// 48 kHz to 96 kHz and back, so the EQ bends treble exactly like Sonar's. Costs 23 frames (0.5 ms).
const HALF: [f64; 12] = [
    0.632420862, -0.199922295, 0.107763115, -0.0653483873,
    0.0406155241, -0.0248430266, 0.0145667164, -0.00799312952,
    0.00398393369, -0.00171891836, 0.000578822824, -0.000103216435,
];
const TAPS: usize = HALF.len() * 2;

#[derive(Clone, Copy, Default)]
struct Half {
    past: [f64; TAPS],
}

impl Half {
    /// Pushes one sample. Gives the value halfway between the two middle ones, and the newer of those two.
    fn push(&mut self, x: f64) -> (f64, f64) {
        self.past.copy_within(1.., 0);
        self.past[TAPS - 1] = x;
        let mid = TAPS / 2;
        let sum = HALF.iter().enumerate().map(|(i, h)| h * (self.past[mid + i] + self.past[mid - 1 - i])).sum();
        (sum, self.past[mid])
    }
}

/// Filter memory for one stereo channel.
pub struct Chain {
    up: [Half; 2],
    down: [Half; 2],
    /// Holds the plain samples until the filtered ones catch up.
    wait: [[f64; HALF.len()]; 2],
    z: [[[f64; 2]; 2]; STAGES],
    boost: f32,
    smart: Leveler,
    gain: [f32; 2],
}

impl Default for Chain {
    fn default() -> Self {
        Self { up: Default::default(), down: Default::default(), wait: [[0.0; HALF.len()]; 2], z: [[[0.0; 2]; 2]; STAGES], boost: 1.0, smart: Leveler::default(), gain: [0.0; 2] }
    }
}

impl Chain {
    /// EQ, Volume Boost and Smart Volume, in place.
    pub fn eq(&mut self, buf: &mut [f32], p: &ChanParams) {
        let filter = |z: &mut [[[f64; 2]; 2]; STAGES], side: usize, mut x: f64| {
            for (c, z) in p.coefs.iter().zip(z.iter_mut()).filter(|(c, _)| **c != Coef::FLAT) {
                let z = &mut z[side];
                let y = c.b[0] * x + z[0];
                z[0] = c.b[1] * x - c.a[0] * y + z[1];
                z[1] = c.b[2] * x - c.a[1] * y;
                x = y;
            }
            x
        };
        for fr in buf.chunks_exact_mut(2) {
            for (side, s) in fr.iter_mut().enumerate() {
                if !p.double {
                    *s = filter(&mut self.z, side, *s as f64) as f32;
                    continue;
                }
                let (between, plain) = self.up[side].push(*s as f64);
                let first = filter(&mut self.z, side, between);
                let second = filter(&mut self.z, side, plain);
                let (around, _) = self.down[side].push(first);
                let wait = &mut self.wait[side];
                let held = wait[0];
                wait.copy_within(1.., 0);
                wait[HALF.len() - 1] = second;
                *s = (0.5 * (held + around)) as f32;
            }
        }
        for (c, z) in p.coefs.iter().zip(self.z.iter_mut()) {
            if *c == Coef::FLAT {
                *z = [[0.0; 2]; 2];
            }
        }
        for fr in buf.chunks_exact_mut(2) {
            self.boost += (p.boost - self.boost) * 0.004;
            fr[0] *= self.boost;
            fr[1] *= self.boost;
        }
        self.smart.run(buf, p.smart);
    }

    /// Adds `buf` into `out` through one side's fader. Returns the peak after the fader.
    pub fn send(&mut self, side: usize, buf: &[f32], out: &mut [f32], p: &ChanParams) -> f32 {
        let (g, mut peak) = (&mut self.gain[side], 0f32);
        for (fr, o) in buf.chunks_exact(2).zip(out.chunks_exact_mut(2)) {
            *g += (p.gain[side] - *g) * 0.004;
            let (l, r) = (fr[0] * *g, fr[1] * *g);
            o[0] += l;
            o[1] += r;
            peak = peak.max(l.abs()).max(r.abs());
        }
        peak
    }
}

/// Evens out loud and quiet without adding delay. Smart Volume on the apps, the compressor on the mic.
pub struct Leveler {
    low: [f32; 2],
    power: f32,
    count: usize,
    goal: f32,
    gain: f32,
}

impl Default for Leveler {
    fn default() -> Self {
        Self { low: [0.0; 2], power: 0.0, count: 0, goal: 1.0, gain: 1.0 }
    }
}

impl Leveler {
    /// Everything is pulled towards this loudness, in dB.
    const TARGET: f32 = -20.0;
    /// At full, two sounds end up this much of their distance closer together.
    const PULL: f32 = 0.8;
    const DOWN: f32 = -24.0;
    const UP: f32 = 12.0;
    /// Below this it stops lifting, so hiss and fade-outs stay quiet. Nothing is lifted 10 dB under it.
    const QUIET: f32 = -50.0;

    /// `amount` goes from 0 (off) to 1.
    pub fn run(&mut self, buf: &mut [f32], amount: f32) {
        if amount <= 0.0 && (self.gain - 1.0).abs() < 1e-3 {
            *self = Self::default();
            return;
        }
        for fr in buf.chunks_exact_mut(2) {
            let mut p = 0.0;
            for (x, low) in fr.iter().zip(&mut self.low) {
                // Bass under about 100 Hz does not count, or every kick drum would duck the music.
                *low += (x - *low) * 0.013;
                p += (x - *low).powi(2) * 0.5;
            }
            // Hears louder within 5 ms, quieter over 100.
            self.power += (p - self.power) * if p > self.power { 0.004 } else { 0.0002 };
            self.count += 1;
            if self.count >= 16 {
                self.count = 0;
                let level = 10.0 * (self.power + 1e-12).log10();
                let mut db = (amount * Self::PULL * (Self::TARGET - level)).clamp(Self::DOWN, Self::UP);
                if db > 0.0 {
                    db *= ((level - Self::QUIET) / 10.0 + 1.0).clamp(0.0, 1.0);
                }
                self.goal = 10f32.powf(db / 20.0);
            }
            // Turns down in 3 ms, back up over 400, so a bang is caught and speech does not pump.
            self.gain += (self.goal - self.gain) * if self.goal < self.gain { 0.007 } else { 0.00005 };
            fr[0] *= self.gain;
            fr[1] *= self.gain;
        }
    }
}

/// Stops boosted EQ from clipping. Instant attack, ~80 ms release.
pub struct Limiter(f32);

impl Default for Limiter {
    fn default() -> Self {
        Self(1.0)
    }
}

impl Limiter {
    pub fn run(&mut self, buf: &mut [f32]) {
        const CEIL: f32 = 0.98;
        for fr in buf.chunks_exact_mut(2) {
            let p = fr[0].abs().max(fr[1].abs());
            let want = if p > CEIL { CEIL / p } else { 1.0 };
            self.0 = if want < self.0 { want } else { self.0 + (want - self.0) * 0.00026 };
            fr[0] *= self.0;
            fr[1] *= self.0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What really happens to a tone, in dB.
    fn heard(c: Coef, freq: f64, double: bool) -> f64 {
        let mut p = ChanParams { double, ..Default::default() };
        p.coefs[0] = c;
        let mut b: Vec<f32> = (0..96000).flat_map(|i| [(2.0 * PI * freq * i as f64 / SR).sin() as f32 * 0.1; 2]).collect();
        Chain::default().eq(&mut b, &p);
        let late = &b[96000..];
        let rms = (late.iter().map(|s| (*s as f64).powi(2)).sum::<f64>() / late.len() as f64).sqrt();
        20.0 * (rms / (0.1 / 2f64.sqrt())).log10()
    }

    fn tone(freq: f64, secs: f64, db: f32) -> Vec<f32> {
        let amp = 10f32.powf(db / 20.0) * 2f32.sqrt();
        (0..(secs * SR) as usize).flat_map(|i| [(2.0 * PI * freq * i as f64 / SR).sin() as f32 * amp; 2]).collect()
    }

    /// Loudness in dB.
    fn rms(b: &[f32]) -> f32 {
        10.0 * (b.iter().map(|s| s * s).sum::<f32>() / b.len() as f32 + 1e-12).log10()
    }

    #[test]
    fn leveler_brings_loud_and_quiet_together_but_leaves_hiss_alone() {
        // 24 dB apart, then hiss. Each part is measured once it has settled.
        let heard = |amount: f32| {
            let mut b = [tone(1000.0, 3.0, -38.0), tone(1000.0, 3.0, -14.0), tone(1000.0, 3.0, -70.0)].concat();
            let mut l = Leveler::default();
            b.chunks_mut(288).for_each(|c| l.run(c, amount));
            [2.0, 5.0, 8.0].map(|s| rms(&b[(s * SR) as usize * 2..((s + 0.9) * SR) as usize * 2]))
        };
        let (off, half, full) = (heard(0.0), heard(0.5), heard(1.0));
        assert_eq!(off.map(f32::round), [-38.0, -14.0, -70.0]);
        assert!((half[1] - half[0] - 14.4).abs() < 1.5, "{half:?}");
        // The quiet end stops at 12 dB up, so it can not come all the way.
        assert!(full[1] - full[0] < 8.5 && full[1] > full[0], "{full:?}");
        assert!((full[2] + 70.0).abs() < 1.0, "{full:?}");
    }

    #[test]
    fn leveler_keeps_tones_clean_and_catches_a_bang() {
        for freq in [60.0, 200.0, 1000.0] {
            let mut b = tone(freq, 2.0, -12.0);
            Leveler::default().run(&mut b, 1.0);
            let x: Vec<f64> = b[96000..].iter().step_by(2).map(|s| *s as f64).collect();
            // What is left after taking the tone itself out.
            let (mut s, mut c) = (0.0, 0.0);
            let w = |i: usize| (2.0 * PI * freq * i as f64 / SR).sin_cos();
            x.iter().enumerate().for_each(|(i, v)| (s, c) = (s + v * w(i).0, c + v * w(i).1));
            let n = x.len() as f64 / 2.0;
            let rest: f64 = x.iter().enumerate().map(|(i, v)| (v - s / n * w(i).0 - c / n * w(i).1).powi(2)).sum::<f64>() / x.len() as f64;
            let all = x.iter().map(|v| v * v).sum::<f64>() / x.len() as f64;
            assert!(10.0 * (rest / all).log10() < -40.0, "{freq} Hz: {:.0} dB", 10.0 * (rest / all).log10());
        }
        let mut b = [tone(1000.0, 2.0, -40.0), tone(1000.0, 0.2, -6.0)].concat();
        Leveler::default().run(&mut b, 1.0);
        assert!(rms(&b[(2.02 * SR) as usize * 2..]) < -10.0, "{}", rms(&b[(2.02 * SR) as usize * 2..]));
    }

    /// The drawn curve must match what really happens to sound, at both rates.
    #[test]
    fn curve_matches_audio() {
        for double in [false, true] {
            let sr = if double { SR * 2.0 } else { SR };
            for kind in [Kind::Peak, Kind::LowShelf, Kind::HighShelf, Kind::HighPass, Kind::LowPass] {
                for freq in [80.0, 1000.0, 8500.0, 16000.0] {
                    let c = Coef::new(&Band { on: true, kind, freq, gain: 8.0, q: 1.0 }, sr);
                    for f in [50.0, 200.0, 1000.0, 5000.0, 12000.0, 18000.0] {
                        let (got, want) = (heard(c, f, double), c.db_at(f, sr));
                        assert!(want < -35.0 || (got - want).abs() < 0.1, "{kind:?} {freq} at {f}, double {double}: {got:.2} instead of {want:.2}");
                    }
                }
            }
        }
    }

    /// With a flat EQ the 96 kHz trip only delays the sound.
    #[test]
    fn double_rate_is_transparent() {
        let p = ChanParams { double: true, ..Default::default() };
        let x: Vec<f32> = (0..9600).map(|i| ((i * 7919 % 2000) as f32 / 1000.0 - 1.0) * 0.1 * ((i as f32) * 0.05).sin()).collect();
        let slow: Vec<f32> = x.windows(8).map(|w| w.iter().sum::<f32>() / 8.0).collect();
        let mut b: Vec<f32> = slow.iter().flat_map(|s| [*s; 2]).collect();
        Chain::default().eq(&mut b, &p);
        let worst = (200..9000).map(|i| (b[(i + 23) * 2] - slow[i]).abs()).fold(0.0, f32::max);
        assert!(worst < 0.0005, "off by {worst}");
    }

    #[test]
    fn limiter_holds_ceiling() {
        let mut b = vec![3.0f32; 2000];
        Limiter::default().run(&mut b);
        assert!(b.iter().all(|s| s.abs() <= 0.981));
    }
}
