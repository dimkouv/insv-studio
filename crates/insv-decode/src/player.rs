//! Background decoding of both lenses in lockstep.
//!
//! The decode thread keeps several frames in flight on the hardware decoder
//! and runs ahead of playback into a small bounded queue. Seeks bump a
//! generation counter so the UI can discard frames already in flight.

use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TryRecvError},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use insv::{Insv, mp4::Track};

use crate::{Decoder, Error, Frame, Resolution, Result};

/// What becomes of a submitted frame.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Out {
    /// Decoded only as a reference, without output (before a seek target).
    Hidden,
    /// Decoded and output, but dropped without being copied out of the
    /// decoder (playback catching up, see [`Player::skip_until`]).
    Skipped,
    /// Delivered to the consumer.
    Shown,
}

/// Frames decoded ahead of the display while playing.
const QUEUE_DEPTH: usize = 4;
/// Frame pairs submitted to the hardware decoder ahead of the oldest output.
const IN_FLIGHT: usize = 3;
/// While decoding forwards, file pages more than this many frames behind
/// are released (see [`insv::Insv::release`]), every this many frames.
const RELEASE_BEHIND: usize = 256;

pub struct DecodedFrame {
    pub generation: u64,
    pub index: usize,
    pub lenses: [Frame; 2],
    /// The size the lenses came out at.
    pub resolution: Resolution,
    /// Whether the hardware decoded it, rather than the CPU.
    pub hardware: bool,
    /// Wall time spent decoding this frame pair (and any seek pre-roll).
    pub decode_time: Duration,
}

enum Command {
    Seek { index: usize, generation: u64 },
    Play(bool),
    PlaybackResolution(Resolution),
}

pub struct Player {
    commands: Sender<Command>,
    frames: Receiver<Result<DecodedFrame>>,
    /// While playing, frames before this are decoded but not output
    /// (`usize::MAX`: none), see [`Player::skip_until`].
    skip_until: Arc<AtomicUsize>,
    generation: u64,
    pub frame_count: usize,
    pub fps: f64,
    thread: Option<JoinHandle<()>>,
}

impl Player {
    pub fn new(file: Arc<Insv>) -> Result<Self> {
        let tracks: Vec<Track> = file.video_tracks().cloned().collect();
        if tracks.len() != 2 {
            return Err(Error::Insv(insv::Error::Format(format!(
                "this recording has {} video track(s), but a dual-lens .insv with two (one per lens) is needed. Low-resolution \
                 preview files (.lrv) and single-lens recordings aren't supported",
                tracks.len()
            ))));
        }
        let decoder = |t: &Track| Decoder::new(t.hevc.as_ref().ok_or(Error::NoHevcConfig)?, t.timescale);
        let decoders = [decoder(&tracks[0])?, decoder(&tracks[1])?];
        let frame_count = tracks.iter().map(|t| t.samples.len()).min().unwrap_or(0);
        let fps = tracks[0].samples.len() as f64 / tracks[0].duration_s();

        let (commands, command_rx) = mpsc::channel();
        let (frame_tx, frames) = mpsc::sync_channel(QUEUE_DEPTH);
        let skip_until = Arc::new(AtomicUsize::new(usize::MAX));
        let player_skip_until = skip_until.clone();
        let thread = std::thread::Builder::new()
            .name("insv-decode".into())
            .spawn(move || DecodeLoop { file, tracks, skip_until, decoders, commands: command_rx, frames: frame_tx }.run())
            .expect("spawning decode thread");

        let mut player = Self { commands, frames, skip_until: player_skip_until, generation: 0, frame_count, fps, thread: Some(thread) };
        player.seek(0);
        Ok(player)
    }

    /// Requests frame `index`; frames from before the seek are discarded.
    pub fn seek(&mut self, index: usize) {
        // A skip point from before the seek must not hide the frames after it.
        self.skip_until.store(usize::MAX, Ordering::Relaxed);
        self.generation += 1;
        let _ = self.commands.send(Command::Seek { index: index.min(self.frame_count - 1), generation: self.generation });
    }

    pub fn set_playing(&self, playing: bool) {
        let _ = self.commands.send(Command::Play(playing));
    }

    /// The resolution of frames output while playing (full by default).
    /// Frames output while paused, such as after a seek, are full size.
    pub fn set_playback_resolution(&self, resolution: Resolution) {
        let _ = self.commands.send(Command::PlaybackResolution(resolution));
    }

    /// While playing, frames before `index` are decoded (they're needed as
    /// references) but not output, which skips copying them out of the
    /// decoder. Live playback passes a little past the frame on screen, so a
    /// decoder slower than the clip's frame rate catches up instead of
    /// drifting behind the sound; exports pass the next frame they use.
    pub fn skip_until(&self, index: usize) {
        self.skip_until.store(index, Ordering::Relaxed);
    }

    /// Blocks until the next decoded frame of the current generation is ready.
    /// Returns `None` if the decode thread has stopped.
    pub fn next(&self) -> Option<Result<DecodedFrame>> {
        loop {
            match self.frames.recv() {
                Ok(Ok(f)) if f.generation != self.generation => continue,
                Ok(r) => return Some(r),
                Err(_) => return None,
            }
        }
    }

    /// Next decoded frame of the current generation, if one is ready.
    pub fn try_next(&self) -> Option<Result<DecodedFrame>> {
        loop {
            match self.frames.try_recv() {
                Ok(Ok(f)) if f.generation != self.generation => continue,
                Ok(r) => return Some(r),
                Err(_) => return None,
            }
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // Closing both channels ends the decode loop; drain so it isn't blocked on send.
        let (dead_tx, _) = mpsc::channel();
        self.commands = dead_tx;
        while self.frames.try_recv().is_ok() {}
        if let Some(t) = self.thread.take() {
            while !t.is_finished() {
                while self.frames.try_recv().is_ok() {}
                std::thread::sleep(Duration::from_millis(1));
            }
            let _ = t.join();
        }
    }
}

struct DecodeLoop {
    file: Arc<Insv>,
    tracks: Vec<Track>,
    skip_until: Arc<AtomicUsize>,
    decoders: [Decoder; 2],
    commands: Receiver<Command>,
    frames: SyncSender<Result<DecodedFrame>>,
}

impl DecodeLoop {
    fn run(mut self) {
        let count = self.tracks.iter().map(|t| t.samples.len()).min().unwrap_or(0);
        let (mut next, mut target, mut generation) = (0usize, 0usize, 0u64);
        let (mut playing, mut playback) = (false, Resolution::Full);
        // Whether a frame should be produced even while paused (after a seek).
        let mut pending_seek = false;
        // Submitted frames: (index, output, submitted at).
        let mut in_flight: VecDeque<(usize, Out, Instant)> = VecDeque::new();
        // File offset up to which pages have been released.
        let mut released = 0u64;

        loop {
            let busy = !in_flight.is_empty() || (playing && next < count) || pending_seek;
            let command = if busy {
                match self.commands.try_recv() {
                    Ok(c) => Some(c),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => return,
                }
            } else {
                match self.commands.recv_timeout(Duration::from_millis(100)) {
                    Ok(c) => Some(c),
                    Err(RecvTimeoutError::Timeout) => continue,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            };
            match command {
                Some(Command::Seek { index, generation: g }) => {
                    generation = g;
                    target = index;
                    // When the target is ahead and no keyframe lies in between, carry on
                    // decoding towards it, without showing the frames on the way. A
                    // target already submitted (`next` is the first that isn't) has to be
                    // decoded again, from the keyframe.
                    let key = self.tracks[0].keyframe_before(index);
                    if key < next && next <= index {
                        for (_, out, _) in &mut in_flight {
                            if *out == Out::Shown {
                                *out = Out::Skipped;
                            }
                        }
                    } else {
                        if let Err(e) = self.decoders.iter_mut().try_for_each(Decoder::flush) {
                            let _ = self.frames.send(Err(e));
                        }
                        in_flight.clear();
                        next = key;
                    }
                    pending_seek = true;
                    continue;
                }
                Some(Command::Play(p)) => {
                    playing = p;
                    continue;
                }
                Some(Command::PlaybackResolution(r)) => {
                    playback = r;
                    continue;
                }
                None => {}
            }

            // Keep the decoder fed; while paused, decode no further than the seek target.
            while (playing || pending_seek) && in_flight.len() < IN_FLIGHT && next < count && (playing || next <= target) {
                let skip = self.skip_until.load(Ordering::Relaxed);
                let out = if next < target {
                    Out::Hidden
                } else if playing && skip != usize::MAX && next < skip {
                    Out::Skipped
                } else {
                    Out::Shown
                };
                if let Err(e) = self.submit(next, out != Out::Hidden) {
                    let _ = self.frames.send(Err(e));
                    pending_seek = false;
                    break;
                }
                in_flight.push_back((next, out, Instant::now()));
                next += 1;
                if next % (RELEASE_BEHIND / 2) == 0 && next > RELEASE_BEHIND {
                    let behind = next - RELEASE_BEHIND;
                    let upto = self.tracks.iter().map(|t| t.samples[behind].offset).min().unwrap_or(0);
                    if upto > released {
                        self.file.release(released..upto);
                        released = upto;
                    } else if upto + (64 << 20) < released {
                        // Went back (a seek): release from here again later.
                        released = upto;
                    }
                }
            }

            let Some((index, out, submitted)) = in_flight.pop_front() else { continue };
            match out {
                Out::Hidden => continue,
                Out::Skipped => {
                    // Decoded and received, just not copied out of the decoder.
                    for d in &mut self.decoders {
                        let _ = d.skip(index);
                    }
                    continue;
                }
                Out::Shown => {}
            }
            pending_seek = false;
            let frame = self.collect(index, if playing { playback } else { Resolution::Full }).map(|lenses| {
                let full = lenses[0].plane_size(0).0 >= self.tracks[0].width as usize;
                let resolution = if full { Resolution::Full } else { Resolution::Half };
                DecodedFrame { generation, index, lenses, resolution, hardware: self.hardware(), decode_time: submitted.elapsed() }
            });
            if self.frames.send(frame).is_err() {
                return;
            }
        }
    }

    /// VideoToolbox is only used with hardware decoding.
    #[cfg(target_os = "macos")]
    fn hardware(&self) -> bool {
        true
    }

    #[cfg(not(target_os = "macos"))]
    fn hardware(&self) -> bool {
        self.decoders.iter().all(|d| d.backend() == crate::Backend::Vaapi)
    }

    /// Submits sample `i` of both lenses to the hardware decoder.
    #[cfg(target_os = "macos")]
    fn submit(&mut self, i: usize, output: bool) -> Result<()> {
        let bytes = self.file.bytes();
        for (d, t) in self.decoders.iter_mut().zip(&self.tracks) {
            let s = &t.samples[i];
            d.submit(&bytes[s.offset as usize..][..s.size as usize], s.pts(), output, i)?;
        }
        Ok(())
    }

    /// Collects frame `i` of both lenses. VideoToolbox's frames reach the GPU
    /// without copies, so they're never scaled.
    #[cfg(target_os = "macos")]
    fn collect(&mut self, i: usize, _: Resolution) -> Result<[Frame; 2]> {
        Ok([self.decoders[0].wait(i)?, self.decoders[1].wait(i)?])
    }

    /// Submits sample `i` of both lenses. Software decoding happens right
    /// here, so the two lenses decode in parallel; VAAPI is fastest driven
    /// from one thread.
    #[cfg(not(target_os = "macos"))]
    fn submit(&mut self, i: usize, output: bool) -> Result<()> {
        let bytes = self.file.bytes();
        let [d0, d1] = &mut self.decoders;
        let (s0, s1) = (&self.tracks[0].samples[i], &self.tracks[1].samples[i]);
        if d0.backend() == crate::Backend::Vaapi {
            d0.submit(&bytes[s0.offset as usize..][..s0.size as usize], s0.pts(), output, i)?;
            return d1.submit(&bytes[s1.offset as usize..][..s1.size as usize], s1.pts(), output, i);
        }
        std::thread::scope(|scope| {
            let other = scope.spawn(|| d1.submit(&bytes[s1.offset as usize..][..s1.size as usize], s1.pts(), output, i));
            let first = d0.submit(&bytes[s0.offset as usize..][..s0.size as usize], s0.pts(), output, i);
            let second = other.join().expect("decode thread panicked");
            first.and(second)
        })
    }

    /// Collects frame `i` of both lenses at `resolution`.
    #[cfg(not(target_os = "macos"))]
    fn collect(&mut self, i: usize, resolution: Resolution) -> Result<[Frame; 2]> {
        let [d0, d1] = &mut self.decoders;
        if d0.backend() == crate::Backend::Vaapi {
            return Ok([d0.wait(i, resolution)?, d1.wait(i, resolution)?]);
        }
        std::thread::scope(|scope| {
            let other = scope.spawn(|| d1.wait(i, resolution));
            let first = d0.wait(i, resolution);
            Ok([first?, other.join().expect("decode thread panicked")?])
        })
    }
}
