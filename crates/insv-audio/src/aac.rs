//! AAC-LC decoding and encoding (AudioToolbox on macOS, FFmpeg elsewhere),
//! plus the MP4 `esds` plumbing around it.

use anyhow::{Context, Result, bail};

#[cfg(test)]
use crate::RATE;
#[cfg(target_os = "macos")]
pub use crate::audiotoolbox::{AacDecoder, AacEncoder};
#[cfg(not(target_os = "macos"))]
pub use crate::ffmpeg::{AacDecoder, AacEncoder};

/// An AAC stream's AudioSpecificConfig and the basics it encodes.
#[derive(Debug, Clone)]
pub struct AacConfig {
    pub asc: Vec<u8>,
    pub rate: u32,
    pub channels: u32,
}

impl AacConfig {
    pub(crate) fn from_asc(asc: Vec<u8>) -> Result<Self> {
        if asc.len() < 2 {
            bail!("AudioSpecificConfig too short");
        }
        let bits = u16::from_be_bytes([asc[0], asc[1]]);
        let rates = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350];
        let rate = *rates.get(((bits >> 7) & 0xf) as usize).context("explicit AAC sample rates are not supported")?;
        let channels = ((bits >> 3) & 0xf) as u32;
        Ok(Self { asc, rate, channels: channels.max(1) })
    }

    /// Reads the config from an MP4 `stsd` payload whose first entry is `mp4a`.
    pub fn from_stsd(stsd: &[u8]) -> Result<Self> {
        // version/flags(4) count(4) | size(4) 'mp4a' reserved(6) dref(2) reserved(8)
        // channels(2) bits(2) predefined(2) reserved(2) rate(4) | child boxes
        let entry = stsd.get(8..).context("stsd too short")?;
        if entry.get(4..8) != Some(b"mp4a") {
            bail!("audio is not AAC (mp4a)");
        }
        let size = (u32::from_be_bytes(entry[0..4].try_into()?) as usize).min(entry.len());
        let mut children = &entry[36..size];
        while children.len() >= 8 {
            let len = (u32::from_be_bytes(children[0..4].try_into()?) as usize).clamp(8, children.len());
            if &children[4..8] == b"esds" {
                // Skip version/flags.
                let asc = find_descriptor(&children[12..len], 5).context("esds has no AudioSpecificConfig")?;
                return Self::from_asc(asc.to_vec());
            }
            children = &children[len..];
        }
        bail!("mp4a has no esds")
    }

    /// ES descriptor (the `esds` payload after version/flags), which is also
    /// AudioToolbox's AAC magic cookie format.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn es_descriptor(&self, avg_bitrate: u32) -> Vec<u8> {
        let mut config = vec![0x40, 0x15, 0, 0x18, 0]; // MPEG-4 audio, audio stream, 6144-byte buffer
        config.extend_from_slice(&avg_bitrate.to_be_bytes()); // max bitrate
        config.extend_from_slice(&avg_bitrate.to_be_bytes());
        config.extend(descriptor(5, &self.asc));
        let mut es = vec![0, 1, 0]; // ES_ID 1, no flags
        es.extend(descriptor(4, &config));
        es.extend(descriptor(6, &[2])); // SLConfig: predefined MP4
        descriptor(3, &es)
    }

    /// `stsd` payload with one `mp4a` entry, for the muxer.
    pub fn stsd(&self, avg_bitrate: u32) -> Vec<u8> {
        let mut entry = vec![0u8; 6];
        entry.extend_from_slice(&1u16.to_be_bytes()); // data reference index
        entry.extend_from_slice(&[0; 8]);
        entry.extend_from_slice(&(self.channels as u16).to_be_bytes());
        entry.extend_from_slice(&16u16.to_be_bytes());
        entry.extend_from_slice(&[0; 4]);
        entry.extend_from_slice(&((self.rate.min(65535)) << 16).to_be_bytes());
        let mut esds = vec![0u8; 4];
        esds.extend(self.es_descriptor(avg_bitrate));
        entry.extend(mp4_box(b"esds", &esds));
        let mut stsd = vec![0, 0, 0, 0, 0, 0, 0, 1];
        stsd.extend(mp4_box(b"mp4a", &entry));
        stsd
    }
}

fn mp4_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut b = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
    b.extend_from_slice(kind);
    b.extend_from_slice(payload);
    b
}

fn descriptor(tag: u8, payload: &[u8]) -> Vec<u8> {
    let mut d = vec![tag];
    let n = payload.len();
    d.extend_from_slice(&[0x80 | (n >> 21) as u8 & 0x7f, 0x80 | (n >> 14) as u8 & 0x7f, 0x80 | (n >> 7) as u8 & 0x7f, n as u8 & 0x7f]);
    d.extend_from_slice(payload);
    d
}

/// Finds descriptor `tag` (searching into ES and DecoderConfig descriptors).
pub(crate) fn find_descriptor(mut b: &[u8], tag: u8) -> Option<&[u8]> {
    while b.len() >= 2 {
        let t = b[0];
        let (mut len, mut i) = (0usize, 1);
        loop {
            let c = *b.get(i)?;
            len = len << 7 | (c & 0x7f) as usize;
            i += 1;
            if c & 0x80 == 0 || i > 4 {
                break;
            }
        }
        let payload = b.get(i..i + len)?;
        if t == tag {
            return Some(payload);
        }
        // Descend into containers: ES (skip id + flags) and DecoderConfig (skip 13 bytes).
        let inner = match t {
            3 => {
                let flags = *payload.get(2)?;
                let mut skip = 3;
                if flags & 0x80 != 0 {
                    skip += 2;
                }
                if flags & 0x40 != 0 {
                    skip += 1 + *payload.get(skip)? as usize;
                }
                if flags & 0x20 != 0 {
                    skip += 2;
                }
                payload.get(skip..)
            }
            4 => payload.get(13..),
            _ => None,
        };
        if let Some(found) = inner.and_then(|p| find_descriptor(p, tag)) {
            return Some(found);
        }
        b = &b[i + len..];
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_a_sine() {
        let mut enc = AacEncoder::new(256_000).unwrap();
        assert_eq!(enc.config.rate, RATE);
        let n = RATE as usize;
        let pcm: Vec<f32> = (0..n)
            .flat_map(|i| {
                let s = (i as f32 * 440.0 * std::f32::consts::TAU / RATE as f32).sin() * 0.5;
                [s, s]
            })
            .collect();
        let mut packets = Vec::new();
        enc.encode(&pcm, true, &mut packets).unwrap();
        assert!(packets.len() >= n / 1024);

        // The stsd we write parses back to the same config.
        let parsed = AacConfig::from_stsd(&enc.config.stsd(256_000)).unwrap();
        assert_eq!(parsed.asc, enc.config.asc);

        let mut dec = AacDecoder::new(&parsed).unwrap();
        let refs: Vec<&[u8]> = packets.iter().map(Vec::as_slice).collect();
        let mut out = Vec::new();
        dec.decode(&refs, &mut out).unwrap();
        let skip = enc.priming as usize * 2;
        let rms = |s: &[f32]| (s.iter().map(|x| x * x).sum::<f32>() / s.len() as f32).sqrt();
        let decoded = &out[skip + 4096..skip + 4096 + 20000];
        assert!((rms(decoded) - rms(&pcm[4096..24096])).abs() < 0.02, "rms {} vs {}", rms(decoded), rms(&pcm[4096..24096]));
        // Aligned after removing the priming: sample-wise close.
        let err: f32 = decoded.iter().zip(&pcm[4096..24096]).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        assert!(err < 0.05, "max error {err}");
    }
}
