//! DeepFilterNet3 on the mic, the low latency model. Runs in the mic's capture thread, so the mixer never waits for it.
use std::collections::VecDeque;

use df::tract::{DfParams, DfTract, RuntimeParams};
use ndarray::{ArrayView2, ArrayViewMut2};

/// 10 ms at 48 kHz, the block this model was trained on.
const N: usize = 480;
/// What a strength of 1 takes off, in dB.
const FULL: f32 = 40.0;

/// Strengths go from 0 to 1. 0.5 = at most 20 dB down, 1 = 40 dB down.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Work {
    /// Everything that is not a voice.
    All(f32),
    /// Steady noise (fan, hum) and sudden noise (keys, bumps), each by its own amount.
    Parts { steady: f32, sudden: f32 },
}

/// Can not move between threads, so build it in the one that uses it. Loading takes a moment.
pub struct Denoise {
    net: DfTract,
    work: Option<Work>,
    input: Vec<f32>,
    out: VecDeque<f32>,
    /// The raw sound, held back as long as the model takes, so the two line up.
    dry: [f32; N],
    rest: Rest,
}

impl Denoise {
    pub fn new() -> Result<Self, String> {
        let net = DfTract::new(DfParams::default(), &RuntimeParams::default()).map_err(|e| e.to_string())?;
        if net.hop_size != N {
            return Err(format!("the model wants blocks of {}, not {N}", net.hop_size));
        }
        Ok(Self { net, work: None, input: Vec::with_capacity(N * 4), out: VecDeque::with_capacity(N * 4), dry: [0.0; N], rest: Rest::new() })
    }

    /// Drops the sound it still holds. For when it has been off, or that would come out now.
    pub fn forget(&mut self) {
        self.input.clear();
        self.out.clear();
        self.dry = [0.0; N];
    }

    /// Stereo in place.
    pub fn run(&mut self, buf: &mut [f32], work: Work) {
        if self.work != Some(work) {
            // In parts we mix the noise back in ourselves, so the model gives the bare voice.
            self.net.set_atten_lim(if let Work::All(s) = work { FULL * s.min(1.0) } else { 100.0 });
            self.work = Some(work);
        }
        self.input.extend(buf.chunks_exact(2).map(|f| (f[0] + f[1]) * 0.5));
        while self.input.len() >= N {
            let mut clean = [0f32; N];
            let from = ArrayView2::from_shape((1, N), &self.input[..N]).expect("one block");
            let to = ArrayViewMut2::from_shape((1, N), &mut clean).expect("one block");
            let ok = self.net.process(from, to).is_ok();
            if let (true, Work::Parts { steady, sudden }) = (ok, work) {
                self.rest.mix(&mut clean, &self.dry, steady, sudden);
            }
            // A voice with noise beats no voice.
            self.out.extend(if ok { &clean[..] } else { &self.input[..N] });
            self.dry.copy_from_slice(&self.input[..N]);
            self.input.drain(..N);
        }
        for f in buf.chunks_exact_mut(2) {
            // Short only at the start, and then it stays just long enough for the blocks this mic sends.
            let s = self.out.pop_front().unwrap_or(0.0);
            (f[0], f[1]) = (s, s);
        }
    }
}

/// What is left when the voice is taken out. Its quietest level over a second or two is the steady part,
/// whatever sticks out above that is sudden.
struct Rest {
    blocks: usize,
    smooth: f32,
    lowest: [f32; 2],
    gain: f32,
}

impl Rest {
    /// Blocks in one look for the quietest moment, 0.8 s. Two are kept.
    const LOOK: usize = 80;

    fn new() -> Self {
        Self { blocks: 0, smooth: 0.0, lowest: [f32::MAX; 2], gain: 1.0 }
    }

    /// How much of the rest stays, for a block with this much power.
    fn keep(&mut self, power: f32, steady: f32, sudden: f32) -> f32 {
        self.smooth = if self.blocks == 0 { power } else { self.smooth * 0.7 + power * 0.3 };
        if self.blocks.is_multiple_of(Self::LOOK) {
            self.lowest = [self.lowest[1], f32::MAX];
        }
        self.blocks += 1;
        self.lowest[1] = self.lowest[1].min(self.smooth);
        // The quietest moment lies under the average of a steady noise. Double catches nearly all of it.
        let base = (self.lowest[0].min(self.lowest[1]) * 2.0).min(power);
        let gain = |s: f32| 10f32.powf(-FULL * s.clamp(0.0, 1.0) / 10.0);
        ((gain(steady) * base + gain(sudden) * (power - base)) / power).sqrt()
    }

    fn mix(&mut self, voice: &mut [f32; N], dry: &[f32; N], steady: f32, sudden: f32) {
        let power = voice.iter().zip(dry).map(|(v, d)| (d - v).powi(2)).sum::<f32>() / N as f32 + 1e-12;
        let to = self.keep(power, steady, sudden);
        // Down within 1 ms, or the start of a key press slips out. Up over the whole block.
        let step = (to - self.gain) / if to < self.gain { 48.0 } else { N as f32 };
        for (v, d) in voice.iter_mut().zip(dry) {
            if (to - self.gain).abs() > step.abs() { self.gain += step } else { self.gain = to }
            *v += (d - *v) * self.gain;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_slider_only_touches_its_own_kind_of_noise() {
        let db = |g: f32| 20.0 * g.log10();
        let run = |steady, sudden| {
            let mut r = Rest::new();
            // A hum, then one key press 30 dB above it.
            let hum = (0..300).map(|_| r.keep(1e-6, steady, sudden)).last().unwrap();
            (db(hum), db(r.keep(1e-3, steady, sudden)))
        };
        let (hum, key) = run(0.5, 0.0);
        assert!((hum + 20.0).abs() < 0.5 && key > -0.1, "{hum} {key}");
        let (hum, key) = run(0.0, 0.5);
        assert!(hum > -0.1 && (key + 20.0).abs() < 1.5, "{hum} {key}");
    }
}
