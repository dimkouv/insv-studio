//! A playback lane: one background decoder and the frame it's showing.
//! Sequence playback uses two, like the exporter, so the next segment is already
//! decoding when the current one ends and cross-fades have both sides.

use std::sync::Arc;

use insv::Insv;
use insv_decode::{DecodedFrame, Player, Resolution};
use insv_export::Layout;

/// Frames of decoding latency: while playing, frames before the one on
/// screen plus this many are decoded without being output, so the ones that
/// are output arrive on time.
const CATCH_UP: usize = 3;
/// Jumps ahead in one stretch of playback after which it's reported as too
/// slow (one or two can be a hiccup, such as a slow disk).
const SLOW_JUMPS: u32 = 3;

pub struct Lane {
    file: Arc<Insv>,
    pub player: Player,
    pub current: Option<Arc<DecodedFrame>>,
    /// Decoded ahead of the target, waiting for its turn.
    pending: Option<DecodedFrame>,
    /// A frame to hand to the GPU on the next paint.
    pub upload: Option<Arc<DecodedFrame>>,
    pub awaiting_seek: bool,
    /// The frame last sought.
    sought: usize,
    /// While catching up: the first frame that will be output. It stays put
    /// until a frame is shown; moving it on with the clock would have a decoder
    /// slower than the clip skip every frame, and the picture freeze.
    catch_up: Option<usize>,
    /// Jumps to a later keyframe since playback started.
    jumps: u32,
    /// The sequence segment this lane is positioned in (sequence playback only).
    pub clip: Option<usize>,
}

/// What [`Lane::pump`] took from the decoder.
#[derive(Default)]
pub struct Pumped {
    pub shown: u32,
    /// Smoothed decode time of the frames shown (ms), if any.
    pub decode_ms: Option<f32>,
    pub error: Option<String>,
}

impl Lane {
    /// A lane playing at `playback` resolution (see [`Player::set_playback_resolution`]).
    pub fn new(file: Arc<Insv>, playback: Resolution) -> insv_decode::Result<Self> {
        let player = Player::new(file.clone())?;
        player.set_playback_resolution(playback);
        Ok(Self { file, player, current: None, pending: None, upload: None, awaiting_seek: true, sought: 0, catch_up: None, jumps: 0, clip: None })
    }

    /// Starts or stops decoding ahead.
    pub fn set_playing(&mut self, playing: bool) {
        self.jumps = 0;
        self.player.set_playing(playing);
    }

    /// Whether decoding keeps falling behind the clip's frame rate.
    pub fn too_slow(&self) -> bool {
        self.jumps >= SLOW_JUMPS
    }

    /// Whether the picture is more than a moment away from frame `target`.
    pub fn lags(&self, target: usize) -> bool {
        self.awaiting_seek || self.index().is_some_and(|shown| shown + CATCH_UP < target)
    }

    pub fn index(&self) -> Option<usize> {
        self.current.as_ref().map(|c| c.index)
    }

    /// Once playback stops, decodes the frame on screen again at full
    /// resolution (frames shown while playing may be smaller).
    pub fn sharpen(&mut self) {
        if let Some(frame) = &self.current
            && frame.resolution != Resolution::Full
            && !self.awaiting_seek
        {
            self.seek(frame.index);
        }
    }

    pub fn seek(&mut self, index: usize) {
        self.player.seek(index);
        self.awaiting_seek = true;
        self.sought = index;
        self.catch_up = None;
        // Drain frames decoded before the seek: a decoder that ran ahead
        // into a full queue can't start on the seek until there's room.
        self.pending = match self.player.try_next() {
            Some(Ok(f)) => Some(f),
            _ => None,
        };
    }

    /// Shows the newest decoded frame not after `target` (or the first frame
    /// after a seek).
    pub fn pump(&mut self, target: usize) -> Pumped {
        // Frames that would arrive after their time aren't worth copying out
        // of the decoder (see `Player::skip_until`): frames before the target
        // never show, and once the picture is falling behind (decoding slower
        // than the clip's frame rate), the next few won't either. Right after
        // a seek nothing is behind, so a segment's first frames all show.
        let behind = !self.awaiting_seek && self.index().is_some_and(|shown| shown + 1 < target);
        if !behind {
            self.catch_up = None;
        } else if self.catch_up.is_some_and(|c| c < target) {
            // Skipping didn't catch up. Decoding can start afresh at a keyframe,
            // so carry on from the latest one, if it's ahead of the picture.
            let key = self.file.video_tracks().next().map_or(0, |t| t.keyframe_before(target));
            if self.index().is_some_and(|shown| key > shown) {
                self.jumps += 1;
                self.seek(key);
            }
        }
        self.player.skip_until(if self.awaiting_seek {
            // Whatever the clock does meanwhile, show the frame that was sought.
            self.sought
        } else if behind {
            *self.catch_up.get_or_insert(target + CATCH_UP)
        } else {
            target
        });
        let mut out = Pumped::default();
        loop {
            let frame = match self.pending.take() {
                Some(f) => f,
                None => match self.player.try_next() {
                    Some(Ok(f)) => f,
                    Some(Err(e)) => {
                        out.error = Some(e.to_string());
                        break;
                    }
                    None => break,
                },
            };
            if !self.awaiting_seek && frame.index > target {
                self.pending = Some(frame);
                break;
            }
            self.awaiting_seek = false;
            self.catch_up = None;
            out.shown += 1;
            out.decode_ms = Some(frame.decode_time.as_secs_f32() * 1000.0);
            let frame = Arc::new(frame);
            self.current = Some(frame.clone());
            self.upload = Some(frame);
        }
        out
    }

    /// Whether a frame is waiting to be shown or decoding is still catching up.
    pub fn busy(&self) -> bool {
        self.awaiting_seek || self.pending.is_some()
    }
}

/// Positions the lanes for sequence output frame `out`: segment `i` plays on
/// lane `i % 2`, and the other lane waits at the start of the next segment
/// (or shows its incoming side during a cross-fade).
pub fn follow_sequence(lanes: &mut [Lane], layout: &Layout, out: usize) -> Vec<Pumped> {
    let of = layout.frame(out);
    let primary = of.clip % 2;
    let mut pumped = Vec::new();
    if let Some(lane) = lanes.get_mut(primary) {
        if lane.clip != Some(of.clip) {
            lane.seek(of.frame);
            lane.clip = Some(of.clip);
        }
        pumped.push(lane.pump(of.frame));
    }
    let next = of.clip + 1;
    if next < layout.ranges.len()
        && let Some(lane) = lanes.get_mut(1 - primary)
    {
        let target = of.incoming.map_or(layout.ranges[next].start, |(f, _)| f);
        if lane.clip != Some(next) {
            lane.seek(target);
            lane.clip = Some(next);
        }
        if of.incoming.is_some() {
            pumped.push(lane.pump(target));
        }
    }
    pumped
}

#[cfg(test)]
mod tests {
    use super::*;
    use insv_export::Transition;

    /// Plays a three-segment cross-faded sequence in real time and checks the
    /// lanes show the planned frames.
    #[test]
    fn sequence_playback_shows_the_planned_frames() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../sample.insv");
        let Ok(file) = Insv::open(path) else { return };
        let file = Arc::new(file);
        let layout = Layout::new(&[30..90, 300..360, 600..660], Transition::Crossfade, 15);
        let mut lanes = vec![Lane::new(file.clone(), Resolution::Half).unwrap(), Lane::new(file, Resolution::Half).unwrap()];
        // Playback starts once the first frame is on screen (as the viewer
        // holds the sound until then).
        while lanes[0].index().is_none() {
            follow_sequence(&mut lanes, &layout, 0);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        for l in &mut lanes {
            l.set_playing(true);
        }
        let (mut exact, mut mixed_ok, mut mixed) = (0, 0, 0);
        let start = std::time::Instant::now();
        let frame_time = std::time::Duration::from_secs_f64(1.0 / 30.0);
        for out in 0..layout.total {
            // Wait for this output frame's time, as the audio clock would.
            if let Some(wait) = (frame_time * out as u32).checked_sub(start.elapsed()) {
                std::thread::sleep(wait);
            }
            for p in follow_sequence(&mut lanes, &layout, out) {
                assert!(p.error.is_none());
            }
            let of = layout.frame(out);
            if lanes[of.clip % 2].index() == Some(of.frame) {
                exact += 1;
            }
            if let Some((g, _)) = of.incoming {
                mixed += 1;
                if lanes[1 - of.clip % 2].index() == Some(g) {
                    mixed_ok += 1;
                }
            }
        }
        assert_eq!(exact, layout.total, "frames on time");
        assert_eq!(mixed_ok, mixed, "cross-fade frames on time");
    }

    /// With a clock faster than the decoder, playback skips but never freezes,
    /// and stays near the clock (it used to stop at the third frame).
    #[test]
    fn slow_decoding_keeps_showing_frames() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../sample.insv");
        let Ok(file) = Insv::open(path) else { return };
        let file = Arc::new(file);
        // How fast this computer decodes the clip.
        let player = Player::new(file.clone()).unwrap();
        player.set_playing(true);
        player.next().unwrap().unwrap();
        let start = std::time::Instant::now();
        for _ in 0..90 {
            player.next().unwrap().unwrap();
        }
        let speed = 90.0 / start.elapsed().as_secs_f64();
        drop(player);
        for ratio in [1.25, 2.0, 4.0] {
            let mut lane = Lane::new(file.clone(), Resolution::Half).unwrap();
            while lane.index().is_none() {
                lane.pump(0);
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            lane.set_playing(true);
            let last = lane.player.frame_count - 1;
            let (start, mut shown, mut fresh, mut longest) = (std::time::Instant::now(), 0, std::time::Instant::now(), 0.0f64);
            let mut target = 0;
            while target < last && start.elapsed().as_secs_f64() < 2.0 {
                target = ((start.elapsed().as_secs_f64() * speed * ratio) as usize).min(last);
                let pumped = lane.pump(target);
                assert!(pumped.error.is_none());
                if pumped.shown > 0 {
                    shown += pumped.shown;
                    longest = longest.max(fresh.elapsed().as_secs_f64());
                    fresh = std::time::Instant::now();
                }
                std::thread::sleep(std::time::Duration::from_millis(4));
            }
            longest = longest.max(fresh.elapsed().as_secs_f64());
            // The time it takes to decode a stretch between keyframes.
            let track = file.video_tracks().next().unwrap();
            let gop = (1..track.samples.len()).find(|&i| track.samples[i].keyframe).unwrap_or(track.samples.len()) as f64;
            println!("clock {ratio}x the decoder: {shown} frames shown, longest wait {longest:.2} s, at {:?} of {target}", lane.index());
            assert!(longest < 2.0 * gop / speed + 0.1, "frozen for {longest:.2} s at {ratio}x");
            assert!(target - lane.index().unwrap() < (3.0 * gop * ratio) as usize, "far behind at {ratio}x");
        }
    }
}
