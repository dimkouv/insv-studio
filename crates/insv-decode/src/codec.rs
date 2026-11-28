//! Encoder settings and output shared by the platform encoders.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    H264,
    Hevc,
}

impl Codec {
    /// MP4 sample entry type and decoder configuration box type.
    pub fn fourccs(self) -> ([u8; 4], [u8; 4]) {
        match self {
            Codec::H264 => (*b"avc1", *b"avcC"),
            Codec::Hevc => (*b"hvc1", *b"hvcC"),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct EncoderConfig {
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub bitrate: u32,
    /// Keyframe interval in frames.
    pub keyframe_interval: u32,
}

pub struct EncodedSample {
    /// Length-prefixed NAL units (4-byte lengths).
    pub data: Vec<u8>,
    pub keyframe: bool,
}
