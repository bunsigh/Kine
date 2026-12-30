# Building Kine

You need Windows, [Rust](https://rustup.rs) and [Git](https://git-scm.com). You don't need a C compiler.

1. Get Rust's GNU version for Windows:

   ```
   rustup toolchain install stable-x86_64-pc-windows-gnu
   ```

2. Get the code:

   ```
   git clone https://github.com/bunsigh/Kine.git
   cd Kine
   rustup override set stable-x86_64-pc-windows-gnu
   ```

3. Build the three small helpers. The first lines of each file say why it's there.

   ```
   mkdir tools/linker
   rustc -O tools/ld.rs -o tools/linker/ld.exe
   rustc -O tools/dlltool.rs -o tools/dlltool.exe
   rustc -O tools/cc.rs -o tools/cc.exe
   ```

4. Copy `.cargo/config.example.toml` to `.cargo/config.toml`. In the copy, change `C:/path/to/kine` to the
   full path of your folder, in all three places. Use forward slashes.

5. Build it. This takes a few minutes the first time.

   ```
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
