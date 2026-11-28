//! Reader for Insta360 `.insv` files (developed against the X5).
//!
//! An `.insv` file is an ordinary MP4 (one HEVC track per lens + AAC audio)
//! followed by a proprietary trailer holding metadata, lens calibration,
//! IMU samples and per-frame exposure timestamps.

/// INSV Studio's version: `INSV_VERSION` at build time (set by the release
/// pipeline), otherwise the crate version.
pub const VERSION: &str = match option_env!("INSV_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};

pub mod calib;
pub mod imu;
pub mod meta;
pub mod motion;
pub mod mp4;
pub mod mp4w;
pub mod mux;
pub mod pb;
pub mod trailer;
pub mod trim;

use std::{
    fs::File,
    path::{Path, PathBuf},
};

use memmap2::Mmap;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Format(String),
}

pub type Result<T> = std::result::Result<T, Error>;

/// A new, uniquely named file next to `path` to write it into before
/// renaming it into place. Created with `create_new`, so an existing file or
/// symlink of that name (e.g. planted in a shared directory) is never
/// followed or truncated.
pub fn create_partial(path: &std::path::Path) -> std::io::Result<(PathBuf, File)> {
    let dir = path.parent().unwrap_or(std::path::Path::new("."));
    let name = path.file_name().map_or_else(|| "output".into(), |n| n.to_string_lossy().into_owned());
    let pid = std::process::id();
    for n in 0u32.. {
        let tmp = dir.join(format!(".{name}.{pid}-{n}.partial"));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(f) => return Ok((tmp, f)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 1000 => continue,
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

pub(crate) fn bad<T>(msg: impl Into<String>) -> Result<T> {
    Err(Error::Format(msg.into()))
}

pub(crate) fn u32_le(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

pub(crate) fn u64_le(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

pub struct Insv {
    map: Mmap,
    pub path: PathBuf,
    pub tracks: Vec<mp4::Track>,
    pub trailer: trailer::Trailer,
    pub meta: meta::Metadata,
}

impl Insv {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let file = File::open(&path)?;
        // SAFETY: the file is opened read-only; we assume nobody truncates it while mapped.
        let map = unsafe { Mmap::map(&file)? };
        if map.is_empty() {
            return bad("the file is empty");
        }
        let tracks = mp4::read_tracks(&map).map_err(|e| {
            Error::Format(format!(
                "this isn't a complete video file: it has no readable index. Recordings interrupted by a power loss or by \
                 removing the card, and copies that didn't finish, look like this ({e})"
            ))
        })?;
        let trailer = trailer::Trailer::parse(&map).map_err(|e| {
            Error::Format(format!(
                "this isn't an Insta360 .insv recording, or its end is missing (e.g. an unfinished copy): the camera's \
                 calibration and motion data aren't there ({e})"
            ))
        })?;
        let Some(meta_bytes) = trailer.data(&map, trailer::ID_METADATA) else {
            return bad("the recording's camera metadata is missing (trailer has no metadata record)");
        };
        let meta = meta::Metadata::parse(meta_bytes)?;
        Ok(Self { map, path, tracks, trailer, meta })
    }

    pub fn bytes(&self) -> &[u8] {
        &self.map
    }

    /// Tells the OS that bytes `range` of the file won't be needed soon, so
    /// pages already read stop counting towards this process's memory (they
    /// stay in the page cache; reading them again just maps them back).
    pub fn release(&self, range: std::ops::Range<u64>) {
        #[cfg(unix)]
        {
            let page = 4096u64;
            let start = range.start.next_multiple_of(page);
            let end = range.end.min(self.map.len() as u64) / page * page;
            if end > start {
                // SAFETY: a read-only, shared file mapping: dropping pages
                // only discards clean copies that are re-read on access.
                let _ = unsafe { self.map.unchecked_advise_range(memmap2::UncheckedAdvice::DontNeed, start as usize, (end - start) as usize) };
            }
        }
        #[cfg(not(unix))]
        let _ = range;
    }

    pub fn record(&self, id: u8) -> Option<&[u8]> {
        self.trailer.data(&self.map, id)
    }

    pub fn imu(&self) -> Result<Vec<imu::ImuSample>> {
        match self.record(trailer::ID_IMU) {
            Some(b) => imu::parse_imu(b, self.meta.imu_range),
            None => Ok(Vec::new()),
        }
    }

    /// Per-frame exposure records for `lens` (0 or 1), including pre-roll
    /// frames captured before the recording started.
    pub fn exposures(&self, lens: usize) -> Result<Vec<imu::Exposure>> {
        let id = [trailer::ID_EXPOSURE_0, trailer::ID_EXPOSURE_1][lens];
        match self.record(id) {
            Some(b) => imu::parse_exposures(b),
            None => Ok(Vec::new()),
        }
    }

    /// Video tracks in lens order (track 0 = lens 0).
    pub fn video_tracks(&self) -> impl Iterator<Item = &mp4::Track> {
        self.tracks.iter().filter(|t| t.handler == *b"vide")
    }
}
