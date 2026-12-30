<p align="center"><img src="assets/icon.png" width="110" alt=""></p>
<h1 align="center">Kine</h1>
<p align="center">A small and simple open source screen recorder for Windows.</p>
<p align="center"><img src="assets/window.png" width="330" alt="Recording in Kine"> <img src="assets/settings.png" width="330" alt="The settings"></p>

## What it does

- **Records your screen or one window** at 15 to 120 fps
- **Replays:** press a shortcut to save the last moments, from 5 seconds to 20 minutes
- **Sound** from everything, or only from the programs you tick
- **Your mic**, with noise suppression against keyboard clicks and fans
- **Stays out of the way** in the system tray, with shortcuts that work in games
- **Dark, light and black themes**, or your own colors, and your own picture as the app icon
- **Updates itself** when you click Update
- **Safe:** if the PC crashes, the recording is saved the next time you open Kine

Kine asks GitHub once a day if there is a new version. You can turn that off in the settings. It sends nothing else.

It leaves out streaming, scenes and webcams on purpose, to stay small.

## How to use it

1. Pick what to record.
2. Press **Record**, or <kbd>Alt</kbd> + <kbd>F9</kbd>. Press it again to stop.
3. Double-click the "Saved" line to find your video. Videos go to `Videos\Kine`.

| To... | Do this |
| --- | --- |
| Save a replay | Tick **Replay**, then press <kbd>Alt</kbd> + <kbd>F10</kbd> |
| Change settings | Click the gear at the top |
| Change the look | Settings, then **Look**. Your icon is only for you |
| Hide Kine | Close the window. It keeps running by the clock |
| Quit Kine | Right-click its icon by the clock, then **Quit** |
| Update Kine | Click **Update** in the bottom corner when it shows up |
| Pick the sound for replays | Open **Sound from** under **Replay**, and tick what they should hear |
| Change the replay length | Type the seconds in the settings and press <kbd>Enter</kbd> |
| Change a shortcut | Click it in the settings, then press the new keys |

## Get it

Download `Kine.exe` from the [latest release](https://github.com/bunsigh/Kine/releases/latest) and open it. There is
nothing to install, but put it in a folder of its own, because it keeps its settings next to it.

Windows may warn you the first time, because Kine isn't signed. Click **More info**, then **Run anyway**.

You can also [build it yourself](docs/building.md).

## The name

Kine is short for kinescope, the old way of recording live TV by filming the screen.

## Licence

The code is under the [MIT licence](LICENSE). The icon picture is not part of it.
The noise suppression is [DeepFilterNet](https://github.com/Rikorose/DeepFilterNet), also [MIT](licences/DeepFilterNet.txt).
The other libraries are in [Libraries.txt](licences/Libraries.txt).
