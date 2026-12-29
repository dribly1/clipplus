use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Codec { Auto, Hevc, H264, Av1 }

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Quality { High, Ultra, Max }

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AudioSource { Game, Desktop, Off }

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub hotkey: String,
    pub seconds: u32,
    pub fps: u32,
    pub quality: Quality,
    pub codec: Codec,
    /// Output height; 0 records at the game's own resolution.
    pub height: u32,
    pub audio: AudioSource,
    pub mic: bool,
    /// Show the mouse cursor in clips.
    pub cursor: bool,
    pub folder: PathBuf,
    pub sound: bool,
    pub autostart: bool,
    /// Upper limit for the in-memory replay buffer.
    pub max_ram_mb: u32,
}

impl Default for Config {
    fn default() -> Self {
        let home = std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default();
        Config {
            hotkey: "F9".into(),
            seconds: 30,
            fps: 60,
            quality: Quality::Ultra,
            codec: Codec::Auto,
            height: 0,
            audio: AudioSource::Game,
            mic: false,
            cursor: true,
            folder: home.join("Videos").join("Clip+"),
            sound: true,
            autostart: false,
            max_ram_mb: 1024,
        }
    }
}

pub fn dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("ClipPlus")
}

fn path() -> PathBuf {
    dir().join("settings.json")
}

impl Config {
    pub fn load() -> Self {
        let mut c: Config = std::fs::read(path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        c.seconds = c.seconds.clamp(5, 300);
        c.fps = c.fps.clamp(30, 120);
        c.max_ram_mb = c.max_ram_mb.clamp(128, 8192);
        if parse_hotkey(&c.hotkey).is_none() {
            c.hotkey = "F9".into();
        }
        c
    }
    pub fn save(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(dir())?;
        // Write then rename, so the recorder never reads a half-written file.
        let tmp = dir().join("settings.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self).unwrap())?;
        std::fs::rename(tmp, path())
    }
    pub fn modified() -> Option<std::time::SystemTime> {
        std::fs::metadata(path()).ok()?.modified().ok()
    }
}

/// "Ctrl+Shift+F9" -> (modifier bits as in RegisterHotKey, virtual key).
pub fn parse_hotkey(s: &str) -> Option<(u32, u32)> {
    let (mut mods, mut key) = (0, None);
    for part in s.split('+').map(|p| p.trim().to_ascii_uppercase()) {
        match part.as_str() {
            "ALT" => mods |= 1,
            "CTRL" => mods |= 2,
            "SHIFT" => mods |= 4,
            p => {
                let vk = match p {
                    "INSERT" => 0x2D,
                    "HOME" => 0x24,
                    "END" => 0x23,
                    "PAGEUP" => 0x21,
                    "PAGEDOWN" => 0x22,
                    _ if p.len() == 1 && p.as_bytes()[0].is_ascii_alphanumeric() => p.as_bytes()[0] as u32,
                    _ => p.strip_prefix('F').and_then(|n| n.parse::<u32>().ok()).filter(|n| (1..=24).contains(n)).map(|n| 0x6F + n)?,
                };
                if key.replace(vk).is_some() {
                    return None;
                }
            }
        }
    }
    let vk = key?;
    // A bare letter or digit would be swallowed while playing or chatting.
    if (0x30..=0x5A).contains(&vk) && mods & 3 == 0 {
        return None;
    }
    Some((mods, vk))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hotkeys() {
        assert_eq!(parse_hotkey("F9"), Some((0, 0x78)));
        assert_eq!(parse_hotkey("ctrl + Shift+c"), Some((6, 0x43)));
        for bad in ["W", "Shift+W", "", "Ctrl", "F9+F10", "F99"] {
            assert_eq!(parse_hotkey(bad), None, "{bad}");
        }
    }
    #[test]
    fn old_or_partial_settings_still_load() {
        let c: Config = serde_json::from_str(r#"{"seconds": 45}"#).unwrap();
        assert_eq!((c.seconds, c.fps), (45, 60));
    }
}
