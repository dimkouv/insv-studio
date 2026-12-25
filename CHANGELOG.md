# Changelog

## Unreleased

- Playback no longer freezes on a computer that decodes slower than the recording plays: it skips ahead and keeps
  showing frames, and says so once, also when the CPU is doing the decoding (#13).
- The lenses are stitched with the part of the sensor the recording's video mode uses, read from its metadata, instead
  of assuming all of it. When the lenses can't be lined up from the picture, the editor says so (#13).
- `insv inspect` prints the sensor crop, and the Performance overlay whether the GPU or the CPU decodes.
- macOS: INSV Studio is released as a universal app (Apple silicon and Intel) for macOS 11 and newer, using the
  Mac's own video hardware (VideoToolbox) and Metal. `install.sh` installs it in `~/Applications`, with the
  `insv-studio` and `insv` commands; the zip on the releases page works too (allow it once in System Settings, as it
  isn't notarized).
- Builds from source report the current version (0.0.3) instead of 0.0.1.
- Keyframes: pin the view (direction, zoom, depth and tilt) to moments of the recording, and playback and every
  export move smoothly between them. Add one with K or the button next to the play controls, then change the view
  to reframe it. Moves are smooth (easing out and in, flowing through keyframes in between, never overshooting),
  linear or hold-then-cut. Keyframes show on the clip and sequence timelines, where they can be dragged to retime
  them or right-clicked; they're saved with the edit, undoable, and used by `insv export`.
- A Depth control for the view: from a normal lens (0%) to the tiny-planet projection (100%), so a keyframe can turn
  a tiny planet into a normal view.
- Zoom is the export frame's field of view, so the framing is the same at any window size and in `insv export`.
- Playback uses far less CPU: while playing, the picture is decoded at half resolution (scaled by the GPU's video
  engine), and a paused picture is always full. On a 4K 100 fps recording playback takes half a CPU core instead of
  more than a whole one. View → Playback switches to full resolution, and the choice is remembered.
- Photos: the Photo button next to Export (or P) saves the frame on screen as a 4K JPEG of the bright 9:16 or 16:9
  area, rendered from the full-resolution frame with supersampling, the Enhance look and the colour filter, into
  the exports folder.
- Recordings open about four times faster (0.24 s instead of 0.9 s for an 11-minute 100 fps clip), and exports start
  without recomputing the stabilization the editor already has.

## 0.0.1 — first public release

INSV Studio views, cuts and exports Insta360 `.insv` 360° video on Linux, distributed as an AppImage for x86-64
distributions from about 2022 on (Ubuntu 22.04, Debian 12, Fedora 36 and newer).
Install or update it with `curl -fsSL https://raw.githubusercontent.com/dimkouv/insv-studio/main/install.sh | sh`.

- Real-time playback of the X5's dual-lens recordings, stitched on the GPU (Vulkan), with per-clip lens
  calibration and colour matching across the seam; perspective, 360° and tiny-planet views.
- Stabilization and horizon levelling from the camera's motion sensor; 10 colour filters.
- Cutting with a clip timeline and a sequence timeline; music with loudness normalization and beat detection; cuts
  snap to bars and beats; undo/redo. Edits are saved next to the recording (or in
  `~/.local/share/insv-studio/projects/` when that folder is read-only).
- Exports: the whole recording, lossless `.insv` cuts, one video per segment, or one merged video with cuts,
  cross-fades or fades through black; 9:16 or 16:9 up to 4K, H.264 or HEVC, with mixed AAC sound. Exports show
  exactly the bright frame of the view. High-frame-rate clips export at up to 60 fps by default (100 → 50 fps,
  normal speed) or at their full rate; a hardware encoder that can't handle a size falls back to the CPU.
- A start screen with recent recordings; Clip / Sequence playback with Home to go back to the start; a layout that
  keeps every control reachable at small window sizes.
- Hardened against damaged or crafted files: malformed MP4 indexes are errors, never crashes; songs open only
  from local files.
- Hardware decoding and encoding through VAAPI (Intel, AMD), with automatic fallback to the CPU (FFmpeg software
  decoding, x264/x265).
- Damaged recordings play and export: undecodable frames repeat the previous frame and damaged audio packets
  become silence, keeping sound in sync.
- Files that can't be opened explain why in the window, with *Open another file…*.
- Command-line tool `insv` (also `INSV_Studio-….AppImage insv …`): `inspect`, lossless `trim`, video `export`.

Known limitations: only dual-track `.insv` recordings (tested on the X5); removing the card while one of its
recordings is open crashes the app; exports run at about 2× real time on integrated graphics.
