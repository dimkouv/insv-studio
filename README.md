<div align="center">
  <img src="assets/logo.svg" alt="" width="96" height="96" />
  <h1>INSV Studio</h1>
  <p>View, cut and export Insta360 <code>.insv</code> 360° video on Linux and macOS.</p>
</div>

![INSV Studio with a 360° clip open](assets/sample.png)

INSV Studio opens the camera's dual-lens recordings directly and stitches them on the GPU in real time. You can look around, stabilize the shot, level the horizon, mark the parts you want to keep, put music under them, and export MP4 videos or lossless `.insv` cuts.

## Install

On Linux and macOS:

```sh
curl -fsSL https://raw.githubusercontent.com/dimkouv/insv-studio/main/install.sh | sh
```

Run the same command again to update. To uninstall, end the command with `sh -s -- --uninstall` instead of `sh`.

### Linux

The installer puts the latest AppImage in `~/.local/bin` and adds INSV Studio to your app launcher, so `.insv` files open with it. You can also download the AppImage from the [latest release](https://github.com/dimkouv/insv-studio/releases/latest), make it executable (`chmod +x`) and run it.

It needs x86-64 Linux from about 2022 on (Ubuntu 22.04, Debian 12, Fedora 36 or newer) and a GPU with Vulkan support. For smooth playback, install a VAAPI driver for hardware video decoding (`intel-media-driver` for Intel, Mesa for AMD). Without one, everything still works on the CPU, only slower.

### macOS

The installer puts INSV Studio in `~/Applications`, where Launchpad and Spotlight find it, and the `insv-studio` and `insv` commands in `~/.local/bin`.

You can also download `INSV_Studio-…-macos.zip` from the [latest release](https://github.com/dimkouv/insv-studio/releases/latest), open it and move INSV Studio to Applications. The app isn't notarized by Apple, so the first time you open a downloaded copy, macOS says it can't check it: open System Settings → Privacy & Security and click *Open Anyway*. (A copy installed with the command above doesn't need this.)

It needs macOS 11 Big Sur or newer, on Apple silicon or Intel (it has been tested on Apple silicon). Video is decoded and encoded by the Mac's own hardware (VideoToolbox) and rendered with Metal; nothing else needs to be installed.

## What it does

- Plays the camera's recordings in real time, including 100 fps clips, in a normal view, the full 360° panorama or tiny planet.
- Stabilizes the shot and levels or locks the horizon using the camera's motion sensor.
- Cuts: mark the parts to keep with I and O, then play them back to back as a sequence.
- Animates the framing with keyframes: pin a direction, zoom, depth and tilt to moments of the clip, and the view moves smoothly between them, e.g. from a tiny planet into a normal view and up to the sky.
- Adds music, loudness-normalized, with cuts that snap to its beats.
- Exports the whole clip or your segments as H.264 or HEVC MP4, 9:16 or 16:9, up to 4K: joined with cuts, cross-fades or fades through black, or one video per segment.
- Exports lossless `.insv` cuts that Insta360's own software can still edit.
- Saves 4K photos of any frame, framed like the video (P).
- Applies colour filters.

It was developed with the Insta360 X5. Other cameras that record dual-lens `.insv` files may work but haven't been tested; reports are welcome.

## Keyboard shortcuts

| Key | Action |
|---|---|
| Space | Play / pause (Shift+Space: the sequence) |
| I / O | Mark the start / end of a segment |
| ← / → | Previous / next frame |
| Home | Back to the start |
| 1 / 2 / 3 | Normal / 360° / tiny planet |
| K | Add a keyframe with the current view (Shift+K removes it) |
| P | Save a 4K photo of the frame |
| H / S | Horizon / stabilization |
| Ctrl+Z (⌘Z on macOS) | Undo |
| ? | All shortcuts |

## Command line

The installer also adds `insv`, a command-line tool for the same recordings:

```sh
insv inspect clip.insv                            # camera, tracks, calibration, motion data
insv trim clip.insv -r 5-12 -r 1:05-1:30          # lossless .insv cuts
insv export clip.insv -r 4-10 -r 15-20 --merge    # one MP4 from two segments
insv export clip.insv --merge                     # the segments, music and keyframes set in the editor
```

With the AppImage alone, run it as `./INSV_Studio-*.AppImage insv …`; with the macOS app alone, as `"/Applications/INSV Studio.app/Contents/MacOS/insv" …`.

## Troubleshooting

- **Playback stutters** (Linux): check that `vainfo` lists `VAProfileHEVCMain`, and that View → Playback is set to Half (the default). On computers with two GPUs, choose one with `INSV_VAAPI_DEVICE=/dev/dri/renderD129`.
- **The AppImage doesn't start** (Linux): it needs FUSE (the `fuse3` package). Without it, run it with `--appimage-extract-and-run`.
- **A recording won't open**: INSV Studio needs the camera's original `.insv` files, with one video track per lens (as the X5 records them). Recordings cut short (battery, card removed) and unfinished copies can't be opened (the error message says which), nor can recordings from older cameras that put both lenses in one video track.
- **Double-clicking a recording in the Finder doesn't open it** (macOS): not supported yet. Open it from INSV Studio (*Open a video…*, or drag it into the window), or run `insv-studio clip.insv`.
- **"INSV Studio can't be opened"** (macOS): see [macOS](#macos) above for allowing a downloaded copy once.
- Don't remove the memory card while one of its recordings is open: the app will crash.

When [reporting a problem](https://github.com/dimkouv/insv-studio/issues), please include the output of `insv-studio --version` (and on Linux, `vainfo`), and what the app printed in the terminal.

## Development

Building from source, the AppImage and how the code is organized: [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md).

## License

INSV Studio is free software under the GNU General Public License v3.0 or later; see [LICENSE](LICENSE). The AppImage bundles third-party components, listed in [THIRD_PARTY.md](packaging/appimage/THIRD_PARTY.md).

INSV Studio is an independent project, not affiliated with or endorsed by Insta360. Insta360 is a trademark of its owner.
