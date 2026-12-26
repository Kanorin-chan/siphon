//! Which preset belongs to a running game, and which channel an app most likely wants.
use std::collections::HashMap;

use crate::model::{CHAT, GAME, MEDIA};

/// A Steam game's folder, and its id when the manifest next to it is still there.
fn steam_game(exe: &str) -> Option<(Option<String>, String)> {
    let low = exe.to_lowercase();
    let at = low.find("\\steamapps\\common\\")?;
    let dir = exe[at + 18..].split('\\').next()?.to_string();
    for f in std::fs::read_dir(format!("{}\\steamapps", &exe[..at])).ok()?.flatten() {
        let name = f.file_name().to_string_lossy().to_string();
        let Some(id) = name.strip_prefix("appmanifest_").and_then(|n| n.strip_suffix(".acf")) else { continue };
        let text = std::fs::read_to_string(f.path()).unwrap_or_default();
        let folder = text.lines().find(|l| l.contains("\"installdir\"")).and_then(|l| l.split('"').nth(3));
        if folder.is_some_and(|d| d.eq_ignore_ascii_case(&dir)) {
            return Some((Some(id.to_string()), dir));
        }
    }
    Some((None, dir))
}

fn plain(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// Preset name for a game. `links` maps Sonar's ids (`1_` + Steam id) to preset names.
pub fn preset_for(exe: &str, links: &HashMap<String, String>, names: &[String]) -> Option<String> {
    let steam = steam_game(exe);
    if let Some(p) = steam.as_ref().and_then(|(id, _)| links.get(&format!("1_{}", id.as_ref()?))) {
        return Some(p.clone());
    }
    let stem = exe.rsplit('\\').next()?.trim_end_matches(".exe");
    let tries = [steam.map(|s| plain(&s.1)), Some(plain(stem)), Some(plain(&crate::engine::pretty(exe)))];
    names.iter().find(|n| tries.iter().flatten().any(|t| t.len() > 3 && *t == plain(n))).cloned()
}

/// First guess for an app he has not placed himself.
pub fn channel_for(exe: &str) -> usize {
    let low = exe.to_lowercase();
    let has = |l: &[&str]| l.iter().any(|x| low.contains(x));
    if has(&["discord", "teamspeak", "telegram", "whatsapp", "zoom", "teams"]) {
        CHAT
    } else if has(&["\\steamapps\\common\\", "\\nexon\\", "\\epic games\\", "\\riot games\\", "\\ea games\\", "osu!"]) {
        GAME
    } else {
        MEDIA
    }
}
