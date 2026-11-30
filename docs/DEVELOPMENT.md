# Development

## Building

You need Rust (from [rustup.rs](https://rustup.rs)), clang, pkg-config and FFmpeg's development files:

```sh
# Arch
sudo pacman -S clang ffmpeg
# Debian / Ubuntu
sudo apt install clang pkg-config libavcodec-dev libavformat-dev libavutil-dev libswresample-dev libva-dev libasound2-dev
```

Then:

```sh
cargo build --release          # target/release/insv-studio and target/release/insv
cargo test --workspace         # tests that need footage use ./sample.insv when it's there
packaging/linux/install.sh     # optional: install your build with a launcher entry and the .insv file type
```

FFmpeg 6.1 (Ubuntu 24.04) and newer work. The same code builds on macOS, with VideoToolbox, Metal and CoreAudio instead of VAAPI, Vulkan and ALSA; there it needs only Rust and the Xcode command-line tools (`xcode-select --install`), no FFmpeg.

CI checks formatting (`cargo fmt --all --check`), runs the tests, and fails on any `cargo clippy --workspace --all-targets -- -D warnings` warning.

## The AppImage

The AppImage is built on Ubuntu 22.04 so it runs on distributions from 2022 on. It bundles FFmpeg (built from source with VAAPI, x264, x265 and the SoX resampler) but uses the system's GPU drivers, libva, Vulkan and audio.

- `packaging/appimage/build-local.sh` builds it on any Linux machine without root, in a bubblewrap sandbox.
- `packaging/appimage/build.sh` does the actual build, as root in an `ubuntu:22.04` container (as in CI).

Both write to `dist/`. Every download (FFmpeg, rustup, linuxdeploy) is pinned and checked against a SHA-256 hash.

## The macOS app

`packaging/macos/build.sh` builds `INSV Studio.app`, universal (Apple silicon and Intel) for macOS 11 and newer, with both programs inside (`Contents/MacOS/insv-studio` and `Contents/MacOS/insv`), and zips it to `dist/INSV_Studio-<version>-macos.zip`. It needs both Rust targets (`rustup target add aarch64-apple-darwin x86_64-apple-darwin`); `TARGETS=aarch64-apple-darwin` builds a quicker single-architecture app. The binaries use only system frameworks, so nothing is bundled.

The app is signed ad hoc, not with a Developer ID, and isn't notarized, so a copy downloaded with a browser has to be allowed once in System Settings → Privacy & Security; `install.sh` downloads with curl, which doesn't quarantine the app.

## Branches and releases

Work happens on `develop`. Every push to `main` publishes a GitHub release with the AppImage, the macOS app and their `SHA256SUMS` (`.github/workflows/release.yml`). The release uses the version in `Cargo.toml` if it hasn't been released yet, otherwise the next patch version after the latest release. To make a minor or major release, raise the version in `Cargo.toml` first. Release builds are stamped with the release's version (`INSV_VERSION`); builds from source report the one in `Cargo.toml`, so raise it after each release too.

`install.sh` installs or updates the AppImage (Linux) or the app (macOS) from the latest release. To test it against another location, set `INSV_STUDIO_RELEASE_URL` to a directory that serves the downloads and `SHA256SUMS` (a `file://` URL works); on macOS, `INSV_STUDIO_APPS` changes where the app goes.

## Code layout

| Crate | What it does |
|---|---|
| `insv` | Reads `.insv` files: MP4 sample tables, the trailer (metadata, lens calibration, motion sensor, exposures), motion estimation, lossless trimming, the MP4 writer |
| `insv-ffmpeg` | FFmpeg bindings generated from the installed headers, the VAAPI device, H.264/HEVC parameter-set helpers |
| `insv-decode` | Decodes both lenses in a pipelined player; H.264/HEVC encoding (FFmpeg with VAAPI or software, VideoToolbox on macOS) |
| `insv-render` | GPU stitching and reprojection with wgpu: per-clip lens calibration, colour matching across the seam, offscreen rendering for exports |
| `insv-audio` | Song and camera audio decoding, loudness and beat analysis, the mix, AAC encoding, playback |
| `insv-export` | Rendered exports (timeline, transitions, decode, render, encode, mux) and the project file format |
| `insv-viewer` | The `insv-studio` app (eframe/egui) |
| `insv-cli` | The `insv` command-line tool |

```text
.insv (memory-mapped) → both HEVC tracks → hardware decoder, a few frames in flight
  → GPU textures → fragment shader: view ray → stabilized camera frame → lens projection → colour → seam blend
  → screen (playback) | RGB→NV12 on the GPU → H.264/HEVC encoder → MP4 (export)
audio: camera AAC + song → mix → audio output (the playback clock) | AAC encoder → MP4
```

A few details:

- **Stitching.** The lens calibration stored by the camera is 2–3° off for video, so each clip is first calibrated from its own footage. The lenses are aligned for distant scenery and their brightness and colour are matched across the seam every frame. Where they still disagree, such as something close to the camera, one lens is shown instead of a ghost of both.
- **Playback resolution.** VAAPI frames are copied from GPU memory to the CPU and back into wgpu, which costs more than decoding them. While playing, frames are halved first (VA-API video processing; a 2×2 mean in the software decoder's conversion), a quarter of the pixels to copy; when playback stops, the frame on screen is decoded again at full size. VideoToolbox frames reach Metal without copies and stay full size.
- **Exports** are framed like the bright frame in the view. Sound is AAC-LC, 256 kbit/s, 48 kHz stereo, through the same mixer as playback.
- **Lossless trimming** starts each cut on the keyframe at or before its start (every 2 s on the X5). Frames are bit-identical to the source, and the trailer is rebuilt with the motion and exposure data trimmed to match, so Insta360's software still opens the result.
- **Edits** are saved next to the recording as `<file>.insv.segments`, or in `~/.local/share/insv-studio/projects/` when that folder is read-only: segments, transitions, music and keyframes.
- **Projection.** Normal and tiny-planet views are one projection, a virtual camera `depth` sphere radii behind the centre (0: rectilinear, 1: stereographic), so views can blend between them. Zoom is the field of view of the export frame, not of the window.
- **Keyframes** pin views to source frames (so they stay with the footage when segments change) and are evaluated per frame by playback and every export (`crates/insv-export/src/keyframes.rs`). Each property follows its own monotone cubic Hermite curve: no overshoot, still at the first and last keyframe, and only stopping in between where the move turns around. Yaw and tilt take the shorter way round; zoom changes in proportion (log scale).

## Debugging

Run from a terminal to see the log. Environment variables:

| Variable | Effect |
|---|---|
| `INSV_FFMPEG_LOG=1` | Include FFmpeg's own log |
| `INSV_HWACCEL=0` | Decode and encode on the CPU |
| `INSV_VAAPI_DEVICE=/dev/dri/renderD129` | Pick the GPU used for VAAPI |
| `INSV_ENCODER=vaapi`, `software` or an FFmpeg encoder name | Pick the export encoder |

For automated checks, `insv-studio clip.insv --snapshot out.png [--frame N] [--mode perspective|equirect|planet] [--size WxH]` renders one frame through the GPU path and prints timings (`insv-studio --help` lists every option). `INSV_UI_SCREENSHOT=ui.png insv-studio [clip.insv]` saves a screenshot of the window and quits; see `crates/insv-viewer/src/main.rs` for the other `INSV_UI_*` variables, which play, open dialogs or export before the screenshot.
