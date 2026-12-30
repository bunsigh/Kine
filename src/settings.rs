//! What the app remembers, kept in a small text file next to it.

use std::fs;
use std::path::PathBuf;

use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{FOLDERID_Videos, KNOWN_FOLDER_FLAG, SHGetKnownFolderPath};

use crate::theme::{OWN, Rgb, THEMES};
use crate::apps::{App, plain};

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

/// What a replay hears, when that is not the same as a recording.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct ReplaySound {
    pub mic: bool,
    pub everything: bool,
    /// Only these programs, when it is not everything.
    pub from: Vec<App>,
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
    /// How many it holds when it gets turned on.
    pub replay_length: u32,
    pub replay_shortcut: Shortcut,
    /// None is the same sound as a recording.
    pub replay_sound: Option<ReplaySound>,
    /// The X puts Kine by the clock instead of closing it.
    pub to_tray: bool,
    pub on_top: bool,
    /// A red dot on the screen while recording.
    pub dot: bool,
    /// Ask GitHub for a newer Kine now and then.
    pub updates: bool,
    /// The name of a theme, or of your own one.
    pub theme: String,
    /// Instead of the accent colour of the theme.
    pub accent: Option<Rgb>,
    /// Background, cards and words of your own theme.
    pub own_theme: [Rgb; 3],
}

pub const RATES: [i64; 5] = [15, 30, 60, 90, 120];
/// In seconds. At 1080p the longest one takes about 4 GB while it is on.
pub const REPLAY_LIMITS: (u32, u32) = (5, 1200);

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
            replay_length: 30,
            replay_shortcut: Shortcut { ctrl: false, alt: true, shift: false, key: 121 }, // Alt + F10
            replay_sound: None,
            to_tray: true,
            on_top: false,
            dot: false,
            updates: true,
            theme: THEMES[0].name.into(),
            accent: None,
            own_theme: [THEMES[0].back, THEMES[0].card, THEMES[0].text],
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

fn hex([r, g, b]: Rgb) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

fn colour(text: &str) -> Option<Rgb> {
    let digits = text.strip_prefix('#').filter(|d| d.len() == 6)?;
    u32::from_str_radix(digits, 16).ok().map(|c| [(c >> 16) as u8, (c >> 8) as u8, c as u8])
}

fn number(text: &str, (least, most): (u32, u32)) -> Option<u32> {
    text.parse().ok().filter(|n| (least..=most).contains(n))
}

const EVERYTHING: &str = "everything";
const SAME: &str = "same as recordings";

/// A list of files and names. Neither can hold a "|" (see `plain`), so it safely separates them.
fn programs(text: &str) -> Vec<App> {
    let parts: Vec<&str> = text.split('|').collect();
    parts.chunks_exact(2).map(|p| App { exe: p[0].into(), name: p[1].into() }).collect()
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
        // Version 1.0.0 had no line for on or off, only the seconds, with 0 for off.
        let (mut on, mut seconds) = (None, 0);
        let mut replay_mic = false;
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
                "replay" => on = Some(value == "on"),
                "replay seconds" => {
                    seconds = number(value, REPLAY_LIMITS).unwrap_or(0);
                }
                "close to tray" => s.to_tray = value == "on",
                "always on top" => s.on_top = value == "on",
                "look for updates" => s.updates = value == "on",
                "theme" if value == OWN || THEMES.iter().any(|t| t.name == value) => s.theme = value.into(),
                "accent" => s.accent = colour(value),
                "own theme" => {
                    let list: Vec<Rgb> = value.split(' ').filter_map(colour).collect();
                    s.own_theme = list.try_into().unwrap_or(s.own_theme);
                }
                "dot while recording" => s.dot = value == "on",
                "sound from" => {
                    s.sound_from = programs(value);
                }
                "replay sound from" if value != SAME => {
                    s.replay_sound = Some(ReplaySound { mic: false, everything: value == EVERYTHING, from: programs(value) });
                }
                "replay mic" => replay_mic = value == "on",
                _ => {}
            }
        }
        if let Some(sound) = &mut s.replay_sound {
            sound.mic = replay_mic;
        }
        if seconds > 0 {
            s.replay_length = seconds;
        }
        s.replay = if on.unwrap_or(seconds > 0) { s.replay_length } else { 0 };
        s
    }

    fn write(&self) -> String {
        let on = |b| if b { "on" } else { "off" };
        let list = |l: &[App]| l.iter().map(|a| format!("{}|{}", plain(&a.exe), plain(&a.name))).collect::<Vec<_>>().join("|");
        let from = if self.sound_from.is_empty() { EVERYTHING.into() } else { list(&self.sound_from) };
        let replay_from = match &self.replay_sound {
            None => SAME.into(),
            Some(sound) if sound.everything => EVERYTHING.into(),
            Some(sound) if sound.from.is_empty() => "nothing".into(),
            Some(sound) => list(&sound.from),
        };
        let replay_mic = on(self.replay_sound.as_ref().is_some_and(|s| s.mic));
        format!(
            "game sound = {}\ngame volume = {:.0}\nmic = {}\nmic volume = {:.0}\nnoise suppression = {}\nfolder = {}\nshortcut = {}\nframes per second = {}\n\
             sound from = {from}\nreplay = {}\nreplay seconds = {}\nreplay shortcut = {}\n\
             replay sound from = {replay_from}\nreplay mic = {replay_mic}\n\
             close to tray = {}\nalways on top = {}\ndot while recording = {}\nlook for updates = {}\n\
             theme = {}\naccent = {}\nown theme = {}\n",
            on(self.game),
            self.game_volume,
            on(self.mic),
            self.mic_volume,
            on(self.clean_mic),
            self.folder.display(),
            self.shortcut.write(),
            self.fps,
            on(self.replay > 0),
            self.replay_length,
            self.replay_shortcut.write(),
            on(self.to_tray),
            on(self.on_top),
            on(self.dot),
            on(self.updates),
            self.theme,
            self.accent.map_or("of the theme".into(), hex),
            self.own_theme.map(hex).join(" "),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_name_cannot_change_other_settings() {
        let app = App { exe: "Game.exe".into(), name: "Game\r\nfolder = \\\\evil\\share\n|x".into() };
        let s = Settings { sound_from: vec![app], ..Default::default() };
        let read = Settings::read(&s.write());
        assert_eq!((read.folder, read.sound_from.len()), (s.folder, 1));
    }

    #[test]
    fn only_allowed_numbers_count() {
        let read = |fps: &str, seconds: &str| {
            let s = Settings::read(&format!("frames per second = {fps}\nreplay = on\nreplay seconds = {seconds}"));
            (s.fps, s.replay)
        };
        assert_eq!(read("15", "45"), (15, 45));
        assert_eq!(read("90", "1200"), (90, 1200));
        assert_eq!(read("75", "1201"), (60, 30));
        assert_eq!(read("fast", "4"), (60, 30));
    }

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
            replay: 300,
            replay_length: 300,
            replay_shortcut: Shortcut { ctrl: false, alt: true, shift: true, key: 122 },
            replay_sound: None,
            to_tray: false,
            on_top: true,
            dot: true,
            updates: false,
            theme: OWN.into(),
            accent: Some([1, 160, 255]),
            own_theme: [[0, 10, 200], [30, 40, 50], [250, 251, 252]],
        };
        assert_eq!(Settings::read(&s.write()), s);
        let off = Settings { replay: 0, ..s.clone() };
        assert_eq!(Settings::read(&off.write()), off);
        let hears = |mic, everything, from: &[App]| Some(ReplaySound { mic, everything, from: from.to_vec() });
        for sound in [None, hears(true, false, &[]), hears(false, false, &[]), hears(true, true, &[]), hears(false, false, &s.sound_from)] {
            let own = Settings { replay_sound: sound, ..s.clone() };
            assert_eq!(Settings::read(&own.write()), own);
        }
        assert_eq!(s.shortcut.name(), "Ctrl + Shift + R");
        assert_eq!(Settings::read("rubbish\nmic volume = loud\nframes per second = 7\nreplay seconds = -1"), Settings::default());
        // Version 1.0.0 had no line for on or off.
        let old = |n| Settings::read(&format!("replay seconds = {n}\nreplay shortcut = alt 121"));
        assert_eq!((old(60).replay, old(60).replay_length), (60, 60));
        assert_eq!((old(0).replay, old(0).replay_length), (0, 30));
    }
}
