# Clip+

Instant replay for Minecraft on Windows 10/11. It keeps the last stretch of gameplay in memory and
saves it when you press F9.

> **Early version.** Tested with a simulated game, and tried on one Windows PC so far. Reports are
> welcome.

## Install
1. Download [ClipPlus.zip](https://github.com/dribly1/clipplus/raw/download/ClipPlus.zip),
   unzip it anywhere and run `clipplus.exe`. It isn't signed, so Windows may warn you: choose **More info**, then
   **Run anyway**.
2. Play. The square in the settings window turns green when it's recording.
3. Press **F9** to save. Clips go to `Videos\Clip+`.

Closing the settings window keeps Clip+ running in the tray. Right-click the tray icon to quit.

## Good to know
- The mouse cursor shows in clips whenever the game shows it (menus, inventory). You can turn that
  off in the settings. If your cursor disappears while Clip+ runs, use borderless fullscreen.
- If a clip won't open in the Windows player, that player lacks HEVC support. Use VLC, or pick
  H.264 under Format.
- For the smoothest clips use borderless fullscreen, and cap the game's fps a little below what your
  PC can hold, so the graphics card isn't at 100% all the time.
- With the microphone on, clips have three sound tracks: mix, game, microphone.
- Problems are written to `%LOCALAPPDATA%\ClipPlus\clipplus.log`.
- `clipplus.exe --selftest C:\some\folder` records a simulated game, to check your graphics card.

## Build (Linux cross-compile)
`scripts/build-ffmpeg.sh`, then `cargo build --release`. Tests: `cargo test --no-run`, run the test
exe with `scripts/winerun.sh`; `scripts/check_clip.py` measures a self-test clip and
`scripts/mux_test.sh` checks the MP4 writer. `scripts/package.sh` makes the download, which
lives on the `download` branch.

Needs the Rust target `x86_64-pc-windows-gnu`, mingw-w64, nasm, make, git and pkg-config; Wine,
ffmpeg and Python with NumPy for the tests.

## License
Clip+ is MIT licensed, see `LICENSE`. It is not affiliated with Mojang or Microsoft.

The built program statically links FFmpeg 8.1.4, which is under the LGPL 2.1 or later. FFmpeg isn't
in this repository: `scripts/build-ffmpeg.sh` downloads its source and shows the exact build
options. If you share a built `clipplus.exe`, include FFmpeg's license, say that it uses FFmpeg, and
offer the matching FFmpeg source. The Rust libraries keep their own licenses.
