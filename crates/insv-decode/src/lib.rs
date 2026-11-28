//! Hardware HEVC decoding of both lenses of an `.insv` in lockstep, and
//! H.264 / HEVC encoding for exports.
//!
//! Backends: VideoToolbox on macOS (frames stay in IOSurfaces for zero-copy
//! GPU import); FFmpeg elsewhere (VAAPI hardware decoding/encoding when
//! available, multi-threaded software otherwise). Both hand out NV12
//! full-range frames with the same [`Frame`] / [`Locked`] interface, at the
//! recording's resolution or, for a lighter preview, half of it.

mod codec;
mod player;

#[cfg(target_os = "macos")]
mod videotoolbox;
#[cfg(target_os = "macos")]
pub use videotoolbox::{Decoder, Frame, Locked};
#[cfg(target_os = "macos")]
#[path = "encode_videotoolbox.rs"]
pub mod encode;

#[cfg(not(target_os = "macos"))]
mod ffmpeg;
#[cfg(not(target_os = "macos"))]
pub use ffmpeg::{Backend, Decoder, Frame, Locked};
#[cfg(not(target_os = "macos"))]
#[path = "encode_ffmpeg.rs"]
pub mod encode;

pub use player::{DecodedFrame, Player};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0} failed with OSStatus {1}")]
    Os(&'static str, i32),
    #[cfg(not(target_os = "macos"))]
    #[error(transparent)]
    Ffmpeg(#[from] insv_ffmpeg::Error),
    #[error("track has no HEVC configuration")]
    NoHevcConfig,
    #[error(transparent)]
    Insv(#[from] insv::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

/// The size frames are decoded at.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Resolution {
    /// The recording's own.
    #[default]
    Full,
    /// Half the width and height: a quarter of the pixels to copy out of the
    /// decoder and on to the GPU. Where frames reach the GPU without copies
    /// (VideoToolbox), or the hardware can't scale them, they stay full size.
    Half,
}

#[cfg(target_os = "macos")]
fn check(what: &'static str, status: i32) -> Result<()> {
    if status == 0 { Ok(()) } else { Err(Error::Os(what, status)) }
}

/// One plane of a locked NV12 frame (0 = luma, 1 = interleaved CbCr).
pub struct Plane<'a> {
    pub data: &'a [u8],
    pub width: usize,
    pub height: usize,
    pub bytes_per_row: usize,
}
