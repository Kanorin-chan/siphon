//! Everything the mic goes through before the mixer: echo cancelling, then noise cancelling or noise reduction, then the gate, then the compressor.
//! Runs in the mic's capture thread.
use crate::denoise::{Denoise, Work};
use crate::dsp::Leveler;
use crate::echo::Echo;

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Knobs {
    /// Take out what his speaker plays.
    pub echo: bool,
    /// 0 = off for each of these, 1 = as strong as it gets.
    pub ai: f32,
    pub background: f32,
    pub impact: f32,
    pub gate: Option<Threshold>,
    /// Compressor, 0 = off, 1 = full.
    pub even: f32,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Threshold {
    Auto,
    Db(f32),
}

/// What the gate sees and does, for the window.
#[derive(Clone, Copy)]
pub struct GateView {
    pub level: f32,
    pub threshold: f32,
    pub open: bool,
}

pub struct Chain {
    echo: Option<Echo>,
    /// Missing when the model could not be loaded. The gate still works then.
    ai: Option<Denoise>,
    cleaning: bool,
    gate: Gate,
    leveler: Leveler,
}

impl Chain {
    pub fn new(echo: Option<Echo>, ai: Option<Denoise>) -> Self {
        Self { echo, ai, cleaning: false, gate: Gate::new(), leveler: Leveler::default() }
    }

    pub fn echo_report(&mut self) -> Option<crate::echo::Report> {
        self.echo.as_mut().map(|e| e.report())
    }

    /// What echo cancelling leaves of the speaker at best, as power.
    pub fn echo_left(&self) -> f32 {
        self.echo.as_ref().map_or(1.0, |e| e.own.left())
    }

    /// Stereo in place. `when` is the moment the first frame reached the mic, in Windows' 100 ns.
    pub fn run(&mut self, buf: &mut [f32], when: f64, k: &Knobs) -> GateView {
        // First, while the echo still sounds like what was played.
        if let Some(e) = self.echo.as_mut() {
            e.run(buf, when, k.echo);
        }
        // Cancelling takes out both kinds of noise already, so the other two rest while it is on.
        let work = if k.ai > 0.0 { Work::All(k.ai) } else { Work::Parts { steady: k.background, sudden: k.impact } };
        let clean = k.ai + k.background + k.impact > 0.0;
        if let Some(ai) = self.ai.as_mut().filter(|_| clean) {
            if !self.cleaning {
                ai.forget();
            }
            ai.run(buf, work);
        }
        self.cleaning = clean;
        let view = self.gate.run(buf, k.gate);
        self.leveler.run(buf, k.even);
        view
    }
}

// ---------------------------------------------------------------- gate

/// It decides once per millisecond.
const TICK: usize = 48;
/// The gate sees a sound this many ms before it has to let it through, so word starts are not cut.
const SEES: u32 = 10;
const AHEAD: usize = SEES as usize * TICK;
/// And this many of them have to be loud. A key press is over sooner, so it does not open the gate.
const LOUD: u32 = 5;
/// Stays open this long after the last loud moment, so it does not chop between syllables.
const HOLD: u32 = 180;
/// Closes this much lower than it opens, so it does not flutter around the threshold.
const SLACK_DB: f32 = 6.0;

pub struct Gate {
    wait: [[f32; 2]; AHEAD],
    at: usize,
    on: bool,
    peak: f32,
    count: usize,
    level: f32,
    /// One bit per ms, newest lowest: was it loud?
    loud: u32,
    hold: u32,
    gain: f32,
    auto: Auto,
}

/// The automatic threshold sits this far up from the quiet of the room to his voice, but never more than `UNDER_DB`
/// below the voice. Tuned on 4 voices and 4 noises: half way up, it swallowed soft word starts.
const UP: f32 = 0.35;
const UNDER_DB: f32 = 40.0;

struct Auto {
    ticks: u32,
    floor: [f32; 2],
    voice: f32,
}

impl Auto {
    fn new() -> Self {
        Self { ticks: 0, floor: [0.0; 2], voice: -90.0 }
    }

    fn tick(&mut self, level: f32) -> f32 {
        if self.ticks.is_multiple_of(1500) {
            self.floor = [if self.ticks == 0 { 0.0 } else { self.floor[1] }, 0.0];
        }
        self.ticks = self.ticks.wrapping_add(1);
        self.floor[1] = self.floor[1].min(level);
        // Learns a louder voice in a second or two, so one bump on the desk does not count as his voice.
        // Forgets it slowly, 0.2 dB a second.
        self.voice = if level > self.voice { level.min(self.voice.max(-60.0) + 0.04) } else { self.voice - 0.0002 };
        let floor = self.floor[0].min(self.floor[1]);
        let voice = self.voice.max(floor + 30.0).max(-35.0);
        (floor + (voice - floor) * UP).max(voice - UNDER_DB).clamp(-60.0, -30.0)
    }
}

impl Gate {
    fn new() -> Self {
        Self { wait: [[0.0; 2]; AHEAD], at: 0, on: false, peak: 0.0, count: 0, level: -90.0, loud: 0, hold: 0, gain: 1.0, auto: Auto::new() }
    }

    fn run(&mut self, buf: &mut [f32], threshold: Option<Threshold>) -> GateView {
        if self.on != threshold.is_some() {
            // What it learned about the room and the voice stays.
            (self.on, self.wait, self.loud, self.hold) = (threshold.is_some(), [[0.0; 2]; AHEAD], 0, 0);
        }
        let mut view = GateView { level: -90.0, threshold: -90.0, open: true };
        for f in buf.chunks_exact_mut(2) {
            self.peak = self.peak.max(f[0].abs()).max(f[1].abs());
            self.count += 1;
            if self.count == TICK {
                let now = 20.0 * self.peak.max(3e-5).log10();
                // Falls 1 dB a millisecond, so single waves do not count as quiet.
                self.level = now.max(self.level - 1.0);
                (self.peak, self.count) = (0.0, 0);
                let found = self.auto.tick(self.level);
                let t = match threshold {
                    Some(Threshold::Db(t)) => t,
                    _ => found,
                };
                self.loud = (self.loud << 1 | u32::from(now > t)) & ((1 << SEES) - 1);
                let opens = self.loud.count_ones() >= LOUD;
                self.hold = if opens || (self.hold > 0 && self.level > t - SLACK_DB) { HOLD } else { self.hold.saturating_sub(1) };
                view.level = view.level.max(self.level);
                view.threshold = t;
            }
            if !self.on {
                continue;
            }
            let old = std::mem::replace(&mut self.wait[self.at], [f[0], f[1]]);
            self.at = (self.at + 1) % AHEAD;
            // Opens within 3 ms, closes over about 100.
            let (to, speed) = if self.hold > 0 { (1.0, 0.015) } else { (0.0, 0.0006) };
            self.gain += (to - self.gain) * speed;
            (f[0], f[1]) = (old[0] * self.gain, old[1] * self.gain);
        }
        view.open = !self.on || self.hold > 0;
        view
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(from: f32, secs: f32, amp: f32) -> Vec<f32> {
        (0..(48000.0 * secs) as usize).flat_map(|i| [((from + i as f32 / 48000.0) * 440.0 * std::f32::consts::TAU).sin() * amp; 2]).collect()
    }

    fn loudest(b: &[f32]) -> f32 {
        b.iter().fold(0.0, |m, s| m.max(s.abs()))
    }

    #[test]
    fn gate_closes_on_quiet_and_keeps_the_start_of_a_word() {
        let mut g = Gate::new();
        let mut b = [tone(0.0, 1.0, 0.003), tone(1.0, 0.5, 0.2), tone(1.5, 1.5, 0.003)].concat();
        b.chunks_mut(960).for_each(|c| _ = g.run(c, Some(Threshold::Db(-40.0))));
        let at = |secs: f32| (secs * 48000.0) as usize * 2;
        assert!(loudest(&b[at(0.5)..at(0.99)]) < 1e-4, "quiet before: {}", loudest(&b[at(0.5)..at(0.99)]));
        // Fully open by the time the word comes out, so nothing of it is missing.
        assert!(loudest(&b[at(1.0105)..at(1.0135)]) > 0.18);
        assert!(loudest(&b[at(2.5)..]) < 1e-4);
    }

    #[test]
    fn automatic_threshold_ends_up_between_room_and_voice() {
        let mut a = Auto::new();
        let mut t = 0.0;
        for i in 0..20000 {
            t = a.tick(if i % 4000 < 1500 { -22.0 } else { -62.0 });
        }
        assert!((-51.0..=-45.0).contains(&t), "{t}");
        // A bump on the desk, 50 ms at full level, changes next to nothing.
        let bumped = (0..50).map(|_| a.tick(0.0)).last().unwrap();
        assert!(bumped - t < 1.5, "{t} -> {bumped}");
    }

    #[test]
    fn old_sound_does_not_come_back_when_cleaning_is_turned_on_again() {
        let mut c = Chain::new(None, Some(Denoise::new().unwrap()));
        let (on, off) = (Knobs { impact: 1e-6, ..Default::default() }, Knobs::default());
        // Blocks of 7 ms, so some sound is always left waiting inside.
        tone(0.0, 0.5, 0.3).chunks_mut(672).for_each(|b| _ = c.run(b, 0.0, &on));
        let mut quiet = vec![0.0; 48000];
        quiet.chunks_mut(672).for_each(|b| _ = c.run(b, 0.0, &off));
        quiet.chunks_mut(672).for_each(|b| _ = c.run(b, 0.0, &on));
        assert!(loudest(&quiet) < 0.01, "{}", loudest(&quiet));
    }
}
