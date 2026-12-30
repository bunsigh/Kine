# How the code is organized

| Folder | What's in it |
| --- | --- |
| `src` | Kine itself |
| `assets` | The icon and the pictures on the front page |
| `tools` | Small helpers for building Kine and making its icon |
| `assets/libraries.txt` | Windows' libraries that Kine only takes from Windows' own folder, never from next to `Kine.exe` |
| `licences` | Licences of other people's work inside Kine |

## The files in `src`

| File | What it does |
| --- | --- |
| `main.rs` | Starts Kine, and the tests without a window |
| `app.rs` | The window and the shortcuts |
| `theme.rs` | The themes and their colours |
| `icon.rs` | Kine's picture, or your own one |
| `tray.rs` | The icon by the clock and its menu |
| `dot.rs` | The red dot on the screen while recording |
| `settings.rs` | What Kine remembers |
| `startup.rs` | Opening Kine together with Windows |
| `update.rs` | Finding and installing a new version |
| `recorder.rs` | Runs one recording from start to saved file |
| `capture.rs` | Gets pictures from Windows |
| `audio.rs` | Listens to the PC and the mic, and keeps the sound in sync |
| `video.rs` | Makes the MP4 on the graphics card |
| `replay.rs` | Keeps the last minutes in a temporary file and saves them when asked |
| `apps.rs` | Finds programs, for recording only their sound |

## Good to know

Windows' MP4 reader can lose the end of a raw recording. `round_off` in `video.rs` prevents that, so always use it
before copying one.
