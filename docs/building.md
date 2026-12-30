# Building Kine

GitHub builds Kine from this code after every change, with [these steps](../.github/workflows/build.yml).

To build it yourself, you need Windows, [Git](https://git-scm.com) and [Rust](https://rustup.rs). Rust also offers to
install Microsoft's C++ build tools. Say yes, Kine needs them.

```
git clone https://github.com/bunsigh/Kine.git
cd Kine
cargo build --release
```

Kine is now at `target/release/Kine.exe`. It's one file and needs nothing else, so you can put it anywhere.
Its settings go in a `settings.txt` next to it.

To find your way in the code, see [how the code is organized](code.md).

## Testing

`cargo test` runs the tests. One of them shows Kine's icon by the clock for a moment.

You can also record without opening the window. This records the screen for 10 seconds:

```
Kine.exe --test 10 C:\some\folder screen
```

Instead of `screen`, you can write part of a window's title. Add any of these at the end:

| Option | What it does |
| --- | --- |
| `fps=120` | Sets the frame rate |
| `mic` or `cleanmic` | Records the mic, without or with noise suppression |
| `app=Some.exe,Other.exe` | Only records the sound of those programs |
| `replay=30` | Tests a replay of 30 seconds instead |
| `dot` | Shows the red dot |

`Kine.exe --test clean from.raw to.raw` runs the noise suppression on a sound file (48 kHz, mono, 32-bit float)
without playing anything.

`Kine.exe --test update` looks for a new version and downloads it, without installing it.
