//! Settings, presets, and the read-only import of presets from an installed Sonar.
use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use crate::dsp::{Band, ChanParams, Coef, Kind, SR};
use crate::engine::{MIX, Params};
use crate::mic::{Knobs, Threshold};
use crate::policy::data_dir;

pub const GAME: usize = 0;
pub const CHAT: usize = 1;
pub const MEDIA: usize = 2;
pub const MIC: usize = 4;
pub const CHANS: usize = 5;
/// Earphone, speaker, other.
pub const SLOTS: usize = 3;
pub const OTHER: usize = 2;
/// Sonar's own numbering in its database, in our channel order.
const SONAR_ID: [i64; CHANS] = [1, 2, 4, 5, 3];
pub const NAMES: [&str; CHANS] = ["Game", "Chat", "Media", "Aux", "Mic"];

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Preset {
    pub name: String,
    pub own: bool,
    pub eq_on: bool,
    pub bands: [Band; 10],
    pub bass: f32,
    pub voice: f32,
    pub treble: f32,
    pub boost: f32,
    #[serde(default)]
    pub smart_on: bool,
    #[serde(default = "half")]
    pub smart: f32,
}

impl Default for Preset {
    fn default() -> Self {
        let f = [31.0, 62.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0];
        let bands = f.map(|freq| Band { on: true, kind: Kind::Peak, freq, gain: 0.0, q: 0.7071 });
        Self { name: "Custom".into(), own: true, eq_on: true, bands, bass: 0.0, voice: 0.0, treble: 0.0, boost: 0.0, smart_on: false, smart: half() }
    }
}

/// The rate Sonar runs each channel's EQ at. It changes the shape of high bands.
pub fn rate(ch: usize) -> f64 {
    if ch == CHAT || ch == MIC { SR } else { SR * 2.0 }
}

impl Preset {
    /// Measured from Sonar with sweeps, 2026-12-17: three bells, within 0.04 dB.
    fn tone(&self) -> [Band; 3] {
        let b = |kind, freq, gain, q| Band { on: true, kind, freq, gain, q };
        [b(Kind::Peak, 80.0, self.bass, 0.7071), b(Kind::Peak, 2000.0, self.voice, 0.5), b(Kind::Peak, 8000.0, self.treble, 0.7071)]
    }

    pub fn coefs(&self, ch: usize) -> [Coef; 13] {
        if !self.eq_on {
            return [Coef::FLAT; 13];
        }
        let t = self.tone();
        std::array::from_fn(|i| Coef::new(if i < 10 { &self.bands[i] } else { &t[i - 10] }, rate(ch)))
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Strip {
    /// [personal, stream]
    pub vol: [f32; 2],
    pub on: [bool; 2],
    pub mute: [bool; 2],
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct OutCfg {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Config {
    /// [earphone, speaker, any other device]. Only `active` ever plays.
    pub outs: Vec<OutCfg>,
    pub active: usize,
    /// eq[channel][output]: the thing Sonar can't do. What plays now, saved or not.
    pub eq: [Vec<Preset>; CHANS],
    /// 5 channels, then master.
    pub strips: [Strip; CHANS + 1],
    pub chatmix: f32,
    pub favs: Vec<(usize, String)>,
    /// Speaker end of the virtual cable. Other apps pick its microphone end.
    #[serde(default)]
    pub stream: OutCfg,
    #[serde(default)]
    pub mic: OutCfg,
    /// Skip Windows' mixer for less delay.
    #[serde(default)]
    pub direct: bool,
    /// Where he dragged each app: exe path -> channel.
    #[serde(default)]
    pub apps: BTreeMap<String, usize>,
    /// Presets he picked for a game himself: exe path -> preset name.
    #[serde(default)]
    pub game_presets: BTreeMap<String, String>,
    /// His saved versions of presets: (channel, output, preset).
    #[serde(default)]
    pub kept: Vec<(usize, usize, Preset)>,
    /// Presets he added to a channel, on top of the ones from Sonar.
    #[serde(default)]
    pub added: Vec<(usize, Preset)>,
    /// False in settings from before the Save button, where every edit counted as saved.
    #[serde(default)]
    pub by_hand: bool,
    /// Look for a new version once a day. Off: never online unless he clicks.
    #[serde(default)]
    pub daily: bool,
    /// When that was last done, Unix seconds.
    #[serde(default)]
    pub looked: u64,
    #[serde(default = "yes")]
    pub denoise_on: bool,
    #[serde(default = "half")]
    pub denoise: f32,
    #[serde(default)]
    pub mic_fx: MicFx,
    #[serde(default)]
    pub window: WindowCfg,
}

/// The mic cards besides noise cancelling. All but echo are off at first, like they were in his Sonar.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct MicFx {
    /// Echo cancelling. On from the start: without echo it leaves the mic alone.
    pub echo: bool,
    /// Noise reduction, 0 = off, 1 = full.
    pub background: f32,
    pub impact: f32,
    pub gate: bool,
    pub gate_auto: bool,
    /// Where the gate opens when it is not automatic.
    pub gate_db: f32,
    pub even_on: bool,
    pub even: f32,
}

impl Default for MicFx {
    fn default() -> Self {
        Self { echo: true, background: 0.0, impact: 0.0, gate: false, gate_auto: true, gate_db: -60.0, even_on: false, even: 0.5 }
    }
}

/// How big he left the window. Size is in Windows' points, before our own zoom, and never the maximised size.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub struct WindowCfg {
    pub size: [f32; 2],
    pub maximized: bool,
}

impl Default for WindowCfg {
    fn default() -> Self {
        Self { size: [1280.0, 780.0], maximized: false }
    }
}

impl WindowCfg {
    pub const MIN: [f32; 2] = [1000.0, 600.0];

    /// Read before the window exists, so it opens at the right size instead of jumping.
    pub fn load() -> Self {
        #[derive(Deserialize)]
        struct Only {
            #[serde(default)]
            window: WindowCfg,
        }
        let saved = std::fs::read(data_dir().join("config.json")).ok();
        saved.and_then(|b| serde_json::from_slice::<Only>(&b).ok()).map(|o| o.window).unwrap_or_default()
    }

    /// What to remember now. `size` is in our zoomed points. A minimised window has no size worth keeping.
    pub fn seen(self, size: [f32; 2], zoom: f32, maximized: bool, minimized: bool) -> Self {
        let size = size.map(|v| (v * zoom).round());
        if minimized || size[0] < 1.0 || size[1] < 1.0 {
            return self;
        }
        Self { size: if maximized { self.size } else { size }, maximized }
    }
}

fn yes() -> bool {
    true
}

/// Where his slider sits in Sonar.
fn half() -> f32 {
    0.5
}

pub struct Library {
    pub presets: Vec<(usize, Preset)>,
    /// Sonar's game ids -> preset name.
    pub games: HashMap<String, String>,
}

impl Config {
    pub fn load(outputs: &[crate::engine::Output]) -> (Config, Library) {
        let mut lib = Library::load();
        let saved = std::fs::read(data_dir().join("config.json")).ok().and_then(|b| serde_json::from_slice(&b).ok());
        let mut c: Config = saved.unwrap_or_else(|| Config::first_run(&lib));
        // Settings saved before the third slot existed have two.
        c.outs.resize_with(SLOTS, OutCfg::default);
        c.eq.iter_mut().for_each(|e| e.resize_with(SLOTS, Preset::default));
        // Device ids can change, after a driver update or just because a monitor woke up. The name finds it again.
        for d in &mut c.outs {
            if let Some(o) = crate::engine::same_device(outputs, &d.id, &d.name) {
                *d = OutCfg { id: o.id.clone(), name: o.name.clone() };
            }
        }
        let known = |d: &OutCfg| outputs.iter().any(|o| o.id == d.id);
        if !known(&c.outs[0]) || !known(&c.outs[1]) {
            let mut spare: Vec<_> = crate::engine::first_outputs(outputs).into_iter().flatten().map(|o| OutCfg { id: o.id, name: o.name }).collect();
            for i in 0..2 {
                if !known(&c.outs[i]) {
                    let at = spare.iter().position(|s| s.id != c.outs[1 - i].id);
                    c.outs[i] = at.map_or_else(OutCfg::default, |at| spare.remove(at));
                }
            }
        }
        if c.active >= SLOTS || !outputs.iter().any(|o| o.id == c.outs[c.active].id) {
            c.active = 0;
        }
        let _ = std::fs::remove_dir_all(import_dir());
        lib.add(&c.added);
        c.adopt_edits(&lib);
        (c, lib)
    }

    fn first_run(lib: &Library) -> Config {
        let used = sonar_selected();
        let eq = std::array::from_fn(|ch| {
            let p = used.iter().find(|u| u.0 == ch).map(|u| u.1.clone()).unwrap_or_default();
            vec![p; SLOTS]
        });
        let strip = |p, s| Strip { vol: [1.0; 2], on: [p, s], mute: [false; 2] };
        let strips = [strip(true, false), strip(true, false), strip(true, false), strip(false, false), strip(false, true), strip(true, true)];
        let favs = sonar_favourites().into_iter().filter(|f| lib.presets.iter().any(|p| p.0 == f.0 && p.1.name == f.1)).collect();
        Config { outs: vec![OutCfg::default(); SLOTS], active: 0, eq, strips, chatmix: 0.0, favs, stream: OutCfg::default(), mic: OutCfg::default(), direct: false, apps: BTreeMap::new(), game_presets: BTreeMap::new(), kept: Vec::new(), added: Vec::new(), by_hand: false, daily: false, looked: 0, denoise_on: true, denoise: 0.5, mic_fx: MicFx::default(), window: WindowCfg::default() }
    }

    fn mine(&self, ch: usize, slot: usize, name: &str) -> Option<&Preset> {
        self.kept.iter().find(|k| k.0 == ch && k.1 == slot && k.2.name == name).map(|k| &k.2)
    }

    /// Puts preset `p` on a channel, in his saved version if there is one. Unsaved changes are dropped.
    pub fn load_preset(&mut self, ch: usize, slot: usize, p: &Preset) {
        self.eq[ch][slot] = self.mine(ch, slot, &p.name).unwrap_or(p).clone();
    }

    /// The preset in use as it was last saved, or the original.
    pub fn saved(&self, lib: &Library, ch: usize, slot: usize) -> Preset {
        let name = &self.eq[ch][slot].name;
        self.mine(ch, slot, name).cloned().unwrap_or_else(|| lib.original(ch, name))
    }

    pub fn edited(&self, lib: &Library, ch: usize, slot: usize) -> bool {
        self.eq[ch][slot] != self.saved(lib, ch, slot)
    }

    pub fn save_preset(&mut self, ch: usize, slot: usize) {
        let now = self.eq[ch][slot].clone();
        self.kept.retain(|k| !(k.0 == ch && k.1 == slot && k.2.name == now.name));
        self.kept.push((ch, slot, now));
    }

    /// Once: what he had from before the Save button counts as saved.
    fn adopt_edits(&mut self, lib: &Library) {
        if std::mem::replace(&mut self.by_hand, true) {
            return;
        }
        for (ch, slot) in (0..CHANS).flat_map(|ch| (0..SLOTS).map(move |s| (ch, s))) {
            if self.edited(lib, ch, slot) {
                self.save_preset(ch, slot);
            }
        }
    }

    pub fn save(&self) {
        if let Ok(b) = serde_json::to_vec_pretty(self) {
            let _ = std::fs::write(data_dir().join("config.json"), b);
        }
    }

    /// Which EQ a channel uses now. The mic does not depend on the output.
    pub fn slot(&self, ch: usize) -> usize {
        if ch == MIC { 0 } else { self.active }
    }

    pub fn mic_knobs(&self) -> Knobs {
        let fx = &self.mic_fx;
        let at = if fx.gate_auto { Threshold::Auto } else { Threshold::Db(fx.gate_db) };
        Knobs { echo: fx.echo, ai: if self.denoise_on { self.denoise } else { 0.0 }, background: fx.background, impact: fx.impact, gate: fx.gate.then_some(at), even: if fx.even_on { fx.even } else { 0.0 } }
    }

    pub fn params(&self) -> Params {
        let vol = |s: &Strip, side: usize| if s.on[side] && !s.mute[side] { s.vol[side] * s.vol[side] } else { 0.0 };
        let master = &self.strips[CHANS];
        let mut p = Params { master: [vol(master, 0), vol(master, 1)], ..Default::default() };
        for ch in 0..MIX {
            let e = &self.eq[ch][self.slot(ch)];
            let mix = match ch {
                GAME => (1.0 - self.chatmix).min(1.0),
                CHAT => (1.0 + self.chatmix).min(1.0),
                _ => 1.0,
            };
            p.ch[ch] = ChanParams { coefs: e.coefs(ch), double: rate(ch) > SR, boost: 10f32.powf(e.boost / 20.0), smart: if e.smart_on { e.smart } else { 0.0 }, gain: [vol(&self.strips[ch], 0) * mix, vol(&self.strips[ch], 1)] };
        }
        p
    }
}

// ---------------------------------------------------------------- Sonar import (read only)

/// One per process: two copies of the app reading at once used to pull the file from under each other.
fn import_dir() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("siphon-import-{}", std::process::id()))
}

/// Works on a copy, so Sonar's live database is never locked or written.
fn sonar_db() -> Option<rusqlite::Connection> {
    let src = std::path::Path::new(r"C:\ProgramData\SteelSeries\GG\apps\sonar\db");
    let dst = import_dir();
    std::fs::create_dir_all(&dst).ok()?;
    for f in ["database.db", "database.db-wal", "database.db-shm"] {
        let _ = std::fs::remove_file(dst.join(f));
        let _ = std::fs::copy(src.join(f), dst.join(f));
    }
    rusqlite::Connection::open(dst.join("database.db")).ok()
}

fn parse(name: String, is_preset: bool, data: &str) -> Option<Preset> {
    let j: serde_json::Value = serde_json::from_str(data).ok()?;
    let val = |k: &str| {
        let s = &j[k];
        if s["enabled"].as_bool().unwrap_or(false) { s["value"].as_f64().unwrap_or(0.0) as f32 } else { 0.0 }
    };
    let mut p = Preset { name, own: !is_preset, bass: val("bassBoostState"), voice: val("voiceClarityState"), treble: val("trebleBoostState"), ..Default::default() };
    p.boost = j["generalGain"].as_f64().unwrap_or(0.0) as f32;
    if j["smartVolume"]["enabled"].as_bool().unwrap_or(false) {
        (p.smart_on, p.smart) = (true, j["smartVolume"]["volumeLevel"].as_f64().unwrap_or(0.5) as f32);
    }
    p.eq_on = j["parametricEQ"]["enabled"].as_bool().unwrap_or(true);
    for (i, b) in p.bands.iter_mut().enumerate() {
        let f = &j["parametricEQ"][format!("filter{}", i + 1)];
        let n = |k: &str, d: f32| f[k].as_f64().map_or(d, |v| v as f32);
        *b = Band {
            on: f["enabled"].as_bool().unwrap_or(true),
            kind: match f["type"].as_str().unwrap_or("") {
                "lowShelving" => Kind::LowShelf,
                "highShelving" => Kind::HighShelf,
                "highPass" => Kind::HighPass,
                "lowPass" => Kind::LowPass,
                "notchFilter" => Kind::Notch,
                _ => Kind::Peak,
            },
            freq: n("frequency", b.freq),
            gain: n("gain", 0.0),
            q: n("qFactor", 0.7071),
        };
    }
    Some(p)
}

fn rows(sql: &str) -> Vec<(usize, Preset)> {
    let Some(db) = sonar_db() else { return Vec::new() };
    let Ok(mut st) = db.prepare(sql) else { return Vec::new() };
    let Ok(it) = st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, bool>(2)?, r.get::<_, String>(3)?))) else {
        return Vec::new();
    };
    it.flatten().filter_map(|(v, n, p, d)| Some((SONAR_ID.iter().position(|x| *x == v)?, parse(n, p, &d)?))).collect()
}

fn sonar_games() -> HashMap<String, String> {
    let read = || -> rusqlite::Result<HashMap<String, String>> {
        let db = sonar_db().ok_or(rusqlite::Error::InvalidQuery)?;
        let mut st = db.prepare("select name, game_ids from configs where vad = 1 and game_ids is not null")?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        Ok(rows.flatten().flat_map(|(name, ids)| ids.split(',').map(|i| (i.trim().to_string(), name.clone())).collect::<Vec<_>>()).collect())
    };
    read().unwrap_or_default()
}

fn sonar_selected() -> Vec<(usize, Preset)> {
    rows("select c.vad, c.name, c.is_preset, c.data from selected_config s join configs c on c.id = s.config_id")
}

fn sonar_favourites() -> Vec<(usize, String)> {
    let v = rows("select vad, name, is_preset, data from configs where is_favorite = 1 order by favorite_position");
    v.into_iter().map(|(c, p)| (c, p.name)).collect()
}

impl Library {
    /// A preset as it came. Flat when it is not in the list.
    pub fn original(&self, ch: usize, name: &str) -> Preset {
        let hit = self.presets.iter().find(|p| p.0 == ch && p.1.name == name).map(|p| p.1.clone());
        hit.unwrap_or_else(|| Preset { name: name.into(), ..Default::default() })
    }

    /// His own go in between the others. One with the same name stays out, or he could not tell them apart.
    fn add(&mut self, more: &[(usize, Preset)]) {
        for m in more {
            if !self.presets.iter().any(|p| p.0 == m.0 && p.1.name == m.1.name) {
                self.presets.push(m.clone());
            }
        }
        self.presets.sort_by_key(|p| p.1.name.to_lowercase());
    }

    fn load() -> Library {
        let keep = data_dir().join("presets.json");
        let presets = rows("select vad, name, is_preset, data from configs order by name collate nocase");
        if !presets.is_empty() {
            // Our own copy, so nothing is lost once Sonar is uninstalled.
            if let Ok(b) = serde_json::to_vec(&presets) {
                let _ = std::fs::write(keep, b);
            }
            let games = sonar_games();
            // Never replace a good copy with nothing.
            if let Some(b) = serde_json::to_vec(&games).ok().filter(|_| !games.is_empty()) {
                let _ = std::fs::write(data_dir().join("games.json"), b);
            }
            return Library { presets, games };
        }
        let presets = std::fs::read(keep).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let games = std::fs::read(data_dir().join("games.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Library { presets, games }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_size_survives_zoom_maximise_and_minimise() {
        let first = WindowCfg::default();
        // 1400 x 900 in Windows' points is what our 0.86 zoom reports as 1627.9 x 1046.5.
        let resized = first.seen([1400.0 / 0.86, 900.0 / 0.86], 0.86, false, false);
        assert_eq!(resized, WindowCfg { size: [1400.0, 900.0], maximized: false });
        let big = resized.seen([2200.0, 1200.0], 0.86, true, false);
        assert_eq!(big, WindowCfg { size: [1400.0, 900.0], maximized: true });
        assert_eq!(big.seen([0.0, 0.0], 0.86, false, true), big);
        assert_eq!(big.seen([0.0, 0.0], 0.86, false, false), big);
    }

    #[test]
    fn a_moved_dot_changes_the_preset_only_when_saved() {
        let named = |n: &str| Preset { name: n.into(), ..Default::default() };
        let lib = Library { presets: vec![(MEDIA, named("Bass")), (MEDIA, named("Flat"))], games: HashMap::new() };
        let mut c = Config::first_run(&lib);
        c.adopt_edits(&lib);
        let gain = |c: &Config, slot: usize| c.eq[MEDIA][slot].bands[2].gain;
        let switch = |c: &mut Config| { c.load_preset(MEDIA, 1, &named("Flat")); c.load_preset(MEDIA, 1, &named("Bass")); };
        c.load_preset(MEDIA, 0, &named("Bass"));
        c.load_preset(MEDIA, 1, &named("Bass"));

        c.eq[MEDIA][1].bands[2].gain = 5.0;
        assert!(c.edited(&lib, MEDIA, 1) && !c.edited(&lib, MEDIA, 0));
        switch(&mut c);
        assert_eq!(gain(&c, 1), 0.0);

        c.eq[MEDIA][1].bands[2].gain = 5.0;
        c.save_preset(MEDIA, 1);
        assert!(!c.edited(&lib, MEDIA, 1));
        c.eq[MEDIA][1].bands[2].gain = 9.0;
        assert_eq!(c.saved(&lib, MEDIA, 1).bands[2].gain, 5.0);
        switch(&mut c);
        assert_eq!((gain(&c, 1), gain(&c, 0)), (5.0, 0.0));
        assert_eq!(lib.original(MEDIA, "Bass").bands[2].gain, 0.0);
    }

    #[test]
    fn an_added_preset_shows_up_once_and_only_on_its_channel() {
        let named = |n: &str, gain: f32| { let mut p = Preset { name: n.into(), ..Default::default() }; p.bands[0].gain = gain; p };
        let mut lib = Library { presets: vec![(GAME, named("Apex", 1.0)), (MEDIA, named("Bass", 2.0))], games: HashMap::new() };
        lib.add(&[(MEDIA, named("Apex", 3.0)), (MEDIA, named("Bass", 9.0))]);
        assert_eq!(lib.presets.len(), 3);
        assert_eq!([(GAME, "Apex"), (MEDIA, "Apex"), (MEDIA, "Bass")].map(|(ch, n)| lib.original(ch, n).bands[0].gain), [1.0, 3.0, 2.0]);
    }

    #[test]
    fn edits_from_before_the_save_button_count_as_saved() {
        let lib = Library { presets: Vec::new(), games: HashMap::new() };
        let mut c = Config::first_run(&lib);
        let mut stale = c.eq[MEDIA][1].clone();
        stale.bands[2].gain = 9.0;
        c.kept.push((MEDIA, 1, stale));
        c.eq[MEDIA][1].bands[2].gain = 5.0;
        c.adopt_edits(&lib);
        assert_eq!((c.saved(&lib, MEDIA, 1).bands[2].gain, c.edited(&lib, MEDIA, 1)), (5.0, false));
        // Only the first time: after that a change waits for the button.
        c.eq[MEDIA][1].bands[2].gain = 7.0;
        c.adopt_edits(&lib);
        assert!(c.edited(&lib, MEDIA, 1));
    }

    #[test]
    fn settings_from_before_this_still_load() {
        let mut old = serde_json::to_value(Config::first_run(&Library { presets: Vec::new(), games: HashMap::new() })).unwrap();
        ["window", "mic_fx"].iter().for_each(|k| assert!(old.as_object_mut().unwrap().remove(*k).is_some()));
        let p = old["eq"][0][0].as_object_mut().unwrap();
        assert!(p.remove("smart").is_some() && p.remove("smart_on").is_some());
        let c = serde_json::from_value::<Config>(old).unwrap();
        assert_eq!((c.eq[0][0].smart_on, c.eq[0][0].smart), (false, 0.5));
        assert_eq!((c.window, c.mic_fx), (WindowCfg::default(), MicFx::default()));
    }
}
