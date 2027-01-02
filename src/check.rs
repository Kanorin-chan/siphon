//! The self check: what works right now, in plain words. Only rules here. Who measures what is in `engine.rs :: Health`.
use crate::engine::Health;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum State {
    /// Switched off or not needed. Never a problem.
    Off,
    Good,
    /// Works, but not the way it should.
    Warn,
    Bad,
}
use State::*;

#[derive(Clone, PartialEq, Debug)]
pub struct Check {
    pub name: &'static str,
    pub says: String,
    pub state: State,
}

pub type Group = (&'static str, Vec<Check>);

/// Everything the rules look at.
#[derive(Clone, Default)]
pub struct Facts {
    /// The device he picked, and the one that really plays. Empty = none.
    pub wanted: String,
    pub playing: String,
    /// Low latency: asked for, and really on.
    pub low: [bool; 2],
    /// Something plays in Game, and in the other channels.
    pub used: [bool; 2],
    /// What Siphon adds there, in ms.
    pub delay: [f32; 2],
    /// Siphon is the Windows default speaker, and Windows is muted.
    pub default: bool,
    pub muted: bool,
    /// The microphone he picked, and the cable others listen to: picked, and really open.
    pub mic: String,
    pub cable: [String; 2],
    /// The microphone others should pick, and whether Windows gives it to apps that are set to Default.
    pub theirs: String,
    pub default_mic: bool,
    /// Noise cancelling: switched on, and loaded.
    pub ai: [bool; 2],
    pub echo: bool,
    /// What echo cancelling leaves of the speaker at best, as power. 1 = nothing learned.
    pub left: f32,
    /// The speaker plays something worth cancelling.
    pub loud: bool,
    /// What echo cancelling did over the last seconds.
    pub echo_did: crate::echo::Report,
    pub autostart: bool,
    /// Something that went wrong in the last two minutes.
    pub trouble: Option<String>,
    pub health: Health,
}

/// "Speakers (Realtek(R) Audio)" is too long for a line here.
fn short(device: &str) -> String {
    let name = device.split(" (").next().unwrap_or(device);
    // Half of all devices are called Speakers or Microphone. Then the part in brackets says more.
    if !matches!(name, "Speakers" | "Microphone" | "Headphones") {
        return name.into();
    }
    device.split_once(" (").map_or(name, |d| d.1.strip_suffix(')').unwrap_or(d.1)).into()
}

pub fn run(f: &Facts) -> [Group; 3] {
    let row = |name, state, says: &str| Check { name, says: says.into(), state };
    let h = &f.health;
    let ms = |name, i: usize, warn: f32, bad: f32| match f.delay[i] {
        _ if !f.used[i] => row(name, Off, "Nothing playing"),
        d => row(name, if d > bad { Bad } else if d > warn { Warn } else { Good }, &format!("{d:.0} ms")),
    };
    let gaps = |name, used: bool, n: u32| match n {
        _ if !used => row(name, Off, "Nothing playing"),
        // An app that just stops counts as one, so a few mean nothing.
        0..=3 => row(name, Good, "None"),
        _ => row(name, if n > 30 { Bad } else { Warn }, &format!("{n} in the last minute")),
    };
    let sound = vec![
        match (f.playing.is_empty(), f.playing == f.wanted) {
            (true, _) => row("Output", Bad, "Gone, trying again"),
            (_, true) => row("Output", Good, &short(&f.playing)),
            _ => row("Output", Warn, &format!("{} instead", short(&f.playing))),
        },
        match f.low {
            [false, _] => row("Low latency", Off, "Off"),
            [_, true] => row("Low latency", Good, "On"),
            _ => row("Low latency", Warn, "Refused by the device"),
        },
        match (f.default, f.muted) {
            (false, _) => row("Windows volume", Off, "Does not change Siphon"),
            (_, true) => row("Windows volume", Warn, "Muted"),
            _ => row("Windows volume", Good, "On"),
        },
        ms("Delay in games", 0, 20.0, 60.0),
        ms("Delay in other apps", 1, 80.0, 160.0),
        gaps("Sound gaps", f.used[0] || f.used[1], h.gaps[0]),
        match (f.low[0], f.default) {
            (false, _) => row("Catches new apps", Off, "Low latency is off"),
            (_, true) => row("Catches new apps", Good, "Yes"),
            _ => row("Catches new apps", Warn, "Another program took over"),
        },
    ];
    let streaming = !f.cable[1].is_empty();
    let on_cable: Vec<&str> = h.listening.iter().filter(|l| l.1 == f.theirs).map(|l| l.0.as_str()).collect();
    let around = h.listening.iter().find(|l| l.1 == f.mic);
    let mic = !f.mic.is_empty();
    let mic_rows = vec![
        match (mic, h.mic) {
            (false, _) => row("Microphone", Off, "None picked"),
            (_, true) => row("Microphone", Good, &short(&f.mic)),
            _ => row("Microphone", Bad, "No sound from it"),
        },
        match f.ai {
            _ if !mic => row("Noise cancellation", Off, "No microphone"),
            [false, _] => row("Noise cancellation", Off, "Off"),
            [_, true] => row("Noise cancellation", Good, "Running"),
            _ => row("Noise cancellation", Bad, "Could not start"),
        },
        match (mic && f.echo, f.left < 0.35) {
            (false, _) => row("Speaker sound removal", Off, "Off"),
            // The speaker is clearly in the mic, so say how much of it goes.
            _ if f.echo_did.played > -45.0 && f.echo_did.mic > -60.0 => {
                let cut = f.echo_did.mic - f.echo_did.out;
                row("Speaker sound removal", if cut < 6.0 { Warn } else { Good }, &format!("Takes off {cut:.0} dB"))
            }
            (_, true) => row("Speaker sound removal", Good, "Working"),
            // Normal for the first seconds, so never a warning.
            _ if f.loud => row("Speaker sound removal", Good, "Learning your room"),
            _ => row("Speaker sound removal", Good, "Ready"),
        },
        match (f.cable[0].is_empty(), streaming) {
            (true, _) => row("Virtual mic", Off, "None picked"),
            (_, true) => row("Virtual mic", Good, &short(&f.theirs)),
            _ => row("Virtual mic", Bad, "Gone, trying again"),
        },
        match (mic && streaming, f.default_mic) {
            (false, _) => row("Apps on Default", Off, "Not through Siphon"),
            (_, true) => row("Apps on Default", Good, "Get Siphon's mic"),
            _ => row("Apps on Default", Warn, "Another program took over"),
        },
        match (on_cable.is_empty(), around) {
            _ if !streaming => row("Who hears you", Off, "Nobody"),
            (false, _) => row("Who hears you", Good, &on_cable.join(", ")),
            (_, Some(a)) => row("Who hears you", Warn, &format!("{} skips Siphon", a.0)),
            _ => row("Who hears you", Off, "Nobody right now"),
        },
        gaps("Mic gaps", mic && streaming, h.gaps[1]),
    ];
    let mut siphon = vec![
        match (h.parking, h.held) {
            (2, true) => row("Silent speakers", Good, "Both found"),
            (2, _) => row("Silent speakers", Bad, "Cut off, trying again"),
            _ => row("Silent speakers", Bad, &format!("{} missing", 2 - h.parking)),
        },
        match h.helper {
            None => row("Crash helper", Off, "Not needed yet"),
            Some(true) => row("Crash helper", Good, "Standing by"),
            Some(false) => row("Crash helper", Bad, "Not running"),
        },
        if f.autostart { row("Starts with Windows", Good, "Yes") } else { row("Starts with Windows", Off, "No") },
    ];
    if let Some(t) = &f.trouble {
        siphon.push(row("Last problem", Warn, t));
    }
    [("Sound", sound), ("Mic", mic_rows), ("Siphon", siphon)]
}

/// The worst state, and how many checks are not fine.
pub fn sum(groups: &[Group]) -> (State, usize) {
    let all = || groups.iter().flat_map(|g| &g.1);
    (all().map(|c| c.state).max().unwrap_or(Off), all().filter(|c| c.state >= Warn).count())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fine() -> Facts {
        let s = String::from;
        Facts {
            wanted: s("Acer ET241Y (NVIDIA)"), playing: s("Acer ET241Y (NVIDIA)"), low: [true; 2], used: [true; 2], delay: [4.0, 45.0], default: true, muted: false,
            mic: s("Microphone (fifine Microphone)"), cable: [s("Cable"), s("Cable")], theirs: s("Microphone (Steam Streaming Microphone)"), default_mic: true,
            ai: [true; 2], echo: true, left: 0.1, loud: true, echo_did: Default::default(), autostart: true, trouble: None,
            health: Health { parking: 2, held: true, gaps: [1, 0], helper: Some(true), mic: true, listening: vec![(s("Discord"), s("Microphone (Steam Streaming Microphone)"))] },
        }
    }

    fn at(f: &Facts, name: &str) -> (State, String) {
        run(f).iter().flat_map(|g| &g.1).find(|c| c.name == name).map(|c| (c.state, c.says.clone())).unwrap()
    }

    #[test]
    fn all_green_when_all_is_well() {
        assert_eq!(sum(&run(&fine())), (Good, 0));
        assert_eq!(at(&fine(), "Microphone").1, "fifine Microphone");
        assert_eq!(at(&fine(), "Output").1, "Acer ET241Y");
    }

    #[test]
    fn each_fault_shows_in_its_own_line() {
        let with = |change: &dyn Fn(&mut Facts)| { let mut f = fine(); change(&mut f); f };
        let cases: [(&str, State, Facts); 13] = [
            ("Windows volume", Warn, with(&|f| f.muted = true)),
            ("Silent speakers", Bad, with(&|f| f.health.held = false)),
            ("Virtual mic", Bad, with(&|f| { f.cable[1].clear(); f.health.gaps = [0; 2] })),
            ("Output", Bad, with(&|f| f.playing.clear())),
            ("Output", Warn, with(&|f| f.playing = "Speakers (Realtek(R) Audio)".into())),
            ("Low latency", Warn, with(&|f| f.low[1] = false)),
            ("Delay in games", Bad, with(&|f| f.delay[0] = 90.0)),
            ("Sound gaps", Warn, with(&|f| f.health.gaps[0] = 12)),
            ("Microphone", Bad, with(&|f| f.health.mic = false)),
            ("Who hears you", Warn, with(&|f| f.health.listening[0].1 = f.mic.clone())),
            ("Apps on Default", Warn, with(&|f| f.default_mic = false)),
            ("Crash helper", Bad, with(&|f| f.health.helper = Some(false))),
            ("Silent speakers", Bad, with(&|f| f.health.parking = 1)),
        ];
        for (name, state, f) in cases {
            assert_eq!(at(&f, name).0, state, "{name}");
            assert_eq!(sum(&run(&f)), (state, 1), "{name}");
        }
    }

    #[test]
    fn switched_off_is_not_a_problem() {
        let f = Facts { wanted: "A".into(), playing: "A".into(), health: Health { parking: 2, held: true, ..Default::default() }, ..Default::default() };
        assert_eq!(sum(&run(&f)), (Good, 0));
    }
}
