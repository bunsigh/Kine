//! What the app remembers, kept in a small text file next to it.

use std::fs;
use std::path::PathBuf;

use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{FOLDERID_Videos, KNOWN_FOLDER_FLAG, SHGetKnownFolderPath};

use crate::apps::App;

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Shortcut {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    /// Windows' number for the key: letters and digits are their own code, F1 is 112.
    pub key: u32,
}

impl Shortcut {
    pub fn modifiers(&self) -> HOT_KEY_MODIFIERS {
        let mut m = MOD_NOREPEAT;
        for (on, flag) in [(self.ctrl, MOD_CONTROL), (self.alt, MOD_ALT), (self.shift, MOD_SHIFT)] {
            if on {
                m |= flag;
            }
        }
        m
    }

    fn read(text: &str) -> Option<Self> {
        let parts: Vec<&str> = text.split(' ').collect();
        let key = parts.last()?.parse().ok()?;
        let has = |n| parts.contains(&n);
        Some(Self { ctrl: has("ctrl"), alt: has("alt"), shift: has("shift"), key })
    }

    fn write(&self) -> String {
        let mut text = String::new();
        for (held, name) in [(self.ctrl, "ctrl "), (self.alt, "alt "), (self.shift, "shift ")] {
            if held {
                text += name;
            }
        }
        text + &self.key.to_string()
    }

    pub fn name(&self) -> String {
        let mut parts = Vec::new();
        for (on, name) in [(self.ctrl, "Ctrl"), (self.alt, "Alt"), (self.shift, "Shift")] {
            if on {
                parts.push(name.to_string());
            }
        }
        parts.push(match self.key {
            112..=135 => format!("F{}", self.key - 111),
            k => (k as u8 as char).to_string(),
        });
        parts.join(" + ")
    }
}

#[derive(Clone, PartialEq, Debug)]
pub struct Settings {
    pub game: bool,
    pub game_volume: f32,
    pub mic: bool,
    pub mic_volume: f32,
    pub clean_mic: bool,
    pub folder: PathBuf,
    pub shortcut: Shortcut,
    pub fps: i64,
    /// Only record the sound of these programs. None at all is everything.
    pub sound_from: Vec<App>,
    /// How many seconds a replay holds. 0 is off.
    pub replay: u32,
    pub replay_shortcut: Shortcut,
}

pub const RATES: [i64; 3] = [30, 60, 120];
/// How many seconds the checkbox in the window turns on. The others can be set in settings.txt.
pub const REPLAY: u32 = 120;
pub const REPLAYS: [(u32, &str); 5] =
    [(0, "Off"), (30, "Last 30 seconds"), (60, "Last minute"), (120, "Last 2 minutes"), (300, "Last 5 minutes")];

impl Default for Settings {
    fn default() -> Self {
        Self {
            game: true,
            game_volume: 100.0,
            mic: true,
            mic_volume: 100.0,
            clean_mic: false,
            folder: videos().join("Kine"),
            shortcut: Shortcut { ctrl: false, alt: true, shift: false, key: 120 }, // Alt + F9
            fps: 60,
            sound_from: Vec::new(),
            replay: 0,
            replay_shortcut: Shortcut { ctrl: false, alt: true, shift: false, key: 121 }, // Alt + F10
        }
    }
}

fn videos() -> PathBuf {
    unsafe {
        match SHGetKnownFolderPath(&FOLDERID_Videos, KNOWN_FOLDER_FLAG(0), None) {
            Ok(path) => {
                let text = path.to_string().unwrap_or_default();
                CoTaskMemFree(Some(path.0 as _));
                text.into()
            }
            Err(_) => PathBuf::from("."),
        }
    }
}

fn file() -> PathBuf {
    std::env::current_exe().unwrap_or_default().with_file_name("settings.txt")
}

impl Settings {
    pub fn load() -> Self {
        Self::read(&fs::read_to_string(file()).unwrap_or_default())
    }

    pub fn save(&self) {
        let _ = fs::write(file(), self.write());
    }

    fn read(text: &str) -> Self {
        let mut s = Self::default();
        for line in text.lines() {
            let Some((name, value)) = line.split_once('=') else { continue };
            let (name, value) = (name.trim(), value.trim());
            let volume = value.parse::<f32>().ok().filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 200.0));
            match name {
                "game sound" => s.game = value == "on",
                "mic" => s.mic = value == "on",
                "noise suppression" => s.clean_mic = value == "on",
                "game volume" => s.game_volume = volume.unwrap_or(s.game_volume),
                "mic volume" => s.mic_volume = volume.unwrap_or(s.mic_volume),
                "folder" if !value.is_empty() => s.folder = value.into(),
                "shortcut" => s.shortcut = Shortcut::read(value).unwrap_or(s.shortcut),
                "replay shortcut" => s.replay_shortcut = Shortcut::read(value).unwrap_or(s.replay_shortcut),
                "frames per second" => {
                    s.fps = value.parse().ok().filter(|n| RATES.contains(n)).unwrap_or(s.fps);
                }
                "replay seconds" => {
                    s.replay = value.parse().ok().filter(|n| REPLAYS.iter().any(|r| r.0 == *n)).unwrap_or(s.replay);
                }
                "sound from" => {
                    // Neither can hold a "|" (see apps.rs), so it safely separates them.
                    let parts: Vec<&str> = value.split('|').collect();
                    let app = |p: &[&str]| App { exe: p[0].into(), name: p[1].into() };
                    s.sound_from = parts.chunks_exact(2).map(app).collect();
                }
                _ => {}
            }
        }
        s
    }

    fn write(&self) -> String {
        let on = |b| if b { "on" } else { "off" };
        let from = self.sound_from.iter().map(|a| format!("{}|{}", a.exe, a.name)).collect::<Vec<_>>().join("|");
        let from = if from.is_empty() { "everything" } else { &from };
        format!(
            "game sound = {}\ngame volume = {:.0}\nmic = {}\nmic volume = {:.0}\nnoise suppression = {}\nfolder = {}\nshortcut = {}\nframes per second = {}\n\
             sound from = {from}\nreplay seconds = {}\nreplay shortcut = {}\n",
            on(self.game),
            self.game_volume,
            on(self.mic),
            self.mic_volume,
            on(self.clean_mic),
            self.folder.display(),
            self.shortcut.write(),
            self.fps,
            self.replay,
            self.replay_shortcut.write(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_survive_a_restart() {
        let s = Settings {
            game: false,
            game_volume: 35.0,
            mic: true,
            mic_volume: 150.0,
            clean_mic: true,
            folder: r"D:\My clips = good".into(),
            shortcut: Shortcut { ctrl: true, alt: false, shift: true, key: 82 },
            fps: 120,
            sound_from: vec![
                App { exe: "RobloxPlayerBeta.exe".into(), name: "Roblox = Game".into() },
                App { exe: "Discord.exe".into(), name: "Discord".into() },
            ],
            replay: 120,
            replay_shortcut: Shortcut { ctrl: false, alt: true, shift: true, key: 122 },
        };
        assert_eq!(Settings::read(&s.write()), s);
        assert_eq!(s.shortcut.name(), "Ctrl + Shift + R");
        assert_eq!(Settings::read("rubbish\nmic volume = loud\nframes per second = 7\nreplay seconds = -1"), Settings::default());
    }
}
