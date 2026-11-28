//! Minimal ISO-BMFF reader: tracks, sample tables and HEVC parameter sets.

use crate::{Error, Result, bad};

#[derive(Debug, Clone, Copy)]
pub struct Sample {
    /// Absolute file offset.
    pub offset: u64,
    pub size: u32,
    /// Decode time in track timescale units.
    pub dts: u64,
    /// Composition offset in track timescale units (0 without B-frames).
    pub cts_offset: i32,
    pub keyframe: bool,
}

impl Sample {
    pub fn pts(&self) -> i64 {
        self.dts as i64 + self.cts_offset as i64
    }
}

/// HEVC decoder configuration from the `hvcC` box.
#[derive(Debug, Clone, Default)]
pub struct HevcConfig {
    /// Byte length of each NAL unit size prefix in samples (usually 4).
    pub nal_length_size: u8,
    /// VPS, SPS and PPS NAL units, in that order.
    pub parameter_sets: Vec<Vec<u8>>,
}

#[derive(Debug, Clone, Default)]
pub struct Track {
    pub id: u32,
    pub handler: [u8; 4],
    pub handler_name: String,
    pub codec: [u8; 4],
    pub width: u32,
    pub height: u32,
    pub timescale: u32,
    pub duration: u64,
    pub sample_count: u32,
    pub samples: Vec<Sample>,
    pub hevc: Option<HevcConfig>,
    /// Raw payload of the `stsd` box (sample descriptions).
    pub stsd: Vec<u8>,
}

impl Track {
    pub fn duration_s(&self) -> f64 {
        self.duration as f64 / self.timescale.max(1) as f64
    }

    /// Index of the last keyframe at or before sample `i`.
    pub fn keyframe_before(&self, i: usize) -> usize {
        (0..=i.min(self.samples.len().saturating_sub(1))).rev().find(|&k| self.samples[k].keyframe).unwrap_or(0)
    }
}

pub(crate) fn be32(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(b[at..at + 4].try_into().unwrap())
}

/// Iterates `(type, payload)` of the boxes directly inside `b`, stopping at
/// the first malformed header (e.g. when reaching the insv trailer).
pub(crate) fn boxes(b: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    let mut i = 0usize;
    std::iter::from_fn(move || {
        let (mut size, kind, mut header) = (r32(b, i)? as usize, fourcc_at(b, i + 4)?, 8usize);
        if size == 1 {
            size = usize::try_from(r64(b, i + 8)?).ok()?;
            header = 16;
        } else if size == 0 {
            size = b.len() - i;
        }
        let end = i.checked_add(size)?;
        if size < header || end > b.len() {
            return None;
        }
        let payload = &b[i + header..end];
        i = end;
        Some((kind, payload))
    })
}

/// Big-endian u32 at `at`, if `b` is long enough.
fn r32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

fn r64(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(b.get(at..at.checked_add(8)?)?.try_into().ok()?))
}

fn fourcc_at(b: &[u8], at: usize) -> Option<[u8; 4]> {
    b.get(at..at.checked_add(4)?)?.try_into().ok()
}

pub(crate) fn child<'a>(b: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    boxes(b).find(|(k, _)| k == kind).map(|(_, p)| p)
}

fn path<'a>(b: &'a [u8], kinds: &[&[u8; 4]]) -> Option<&'a [u8]> {
    kinds.iter().try_fold(b, |b, k| child(b, k))
}

pub fn read_tracks(file: &[u8]) -> Result<Vec<Track>> {
    let Some(moov) = child(file, b"moov") else { return bad("no moov box") };
    let tracks: Vec<Track> = boxes(moov).filter(|(k, _)| k == b"trak").map(|(_, trak)| parse_trak(trak)).collect::<Result<_>>()?;
    // Sample data must lie inside the file (a truncated copy can't be played).
    for t in &tracks {
        if let Some(s) = t.samples.iter().find(|s| s.offset.checked_add(s.size as u64).is_none_or(|end| end > file.len() as u64)) {
            return bad(format!("sample data at offset {} runs past the end of the file (an unfinished copy?)", s.offset));
        }
    }
    Ok(tracks)
}

fn parse_trak(trak: &[u8]) -> Result<Track> {
    let mut t = Track::default();
    if let Some(tkhd) = child(trak, b"tkhd") {
        let v1 = tkhd.first() == Some(&1);
        t.id = r32(tkhd, if v1 { 20 } else { 12 }).unwrap_or(0);
        if tkhd.len() >= 8 {
            t.width = r32(tkhd, tkhd.len() - 8).unwrap_or(0) >> 16;
            t.height = r32(tkhd, tkhd.len() - 4).unwrap_or(0) >> 16;
        }
    }
    let Some(mdia) = child(trak, b"mdia") else { return bad("trak without mdia") };
    if let Some(mdhd) = child(mdia, b"mdhd") {
        let parsed = if mdhd.first() == Some(&1) { r32(mdhd, 20).zip(r64(mdhd, 24)) } else { r32(mdhd, 12).zip(r32(mdhd, 16).map(u64::from)) };
        (t.timescale, t.duration) = parsed.ok_or_else(|| Error::Format("truncated mdhd".into()))?;
    }
    if let Some(hdlr) = child(mdia, b"hdlr") {
        t.handler = fourcc_at(hdlr, 8).unwrap_or_default();
        t.handler_name = String::from_utf8_lossy(hdlr.get(24..).unwrap_or_default()).trim_end_matches('\0').to_owned();
    }
    let Some(stbl) = path(mdia, &[b"minf", b"stbl"]) else { return Ok(t) };
    if let Some(stsd) = child(stbl, b"stsd") {
        t.stsd = stsd.to_vec();
        t.codec = fourcc_at(stsd, 12).unwrap_or_default();
        // stsd: version/flags(4) count(4), then the first sample entry box.
        // A VisualSampleEntry has 78 bytes of fixed fields before its child boxes.
        let entry = stsd.get(8..).unwrap_or_default();
        if t.handler == *b"vide" && entry.len() > 8 + 78 {
            let entry_len = (r32(entry, 0).unwrap_or(0) as usize).min(entry.len());
            if let Some(children) = entry.get(8 + 78..entry_len) {
                t.hevc = child(children, b"hvcC").map(parse_hvcc).transpose()?;
            }
        }
    }
    t.samples = parse_samples(stbl)?;
    t.sample_count = t.samples.len() as u32;
    Ok(t)
}

fn parse_hvcc(b: &[u8]) -> Result<HevcConfig> {
    if b.len() < 23 {
        return bad("hvcC too short");
    }
    let mut cfg = HevcConfig { nal_length_size: (b[21] & 3) + 1, parameter_sets: Vec::new() };
    let mut i = 23;
    for _ in 0..b[22] {
        let Some(&[_, hi, lo]) = b.get(i..i + 3) else { return bad("truncated hvcC") };
        i += 3;
        for _ in 0..u16::from_be_bytes([hi, lo]) {
            let Some(len) = b.get(i..i + 2).map(|l| u16::from_be_bytes([l[0], l[1]]) as usize) else {
                return bad("truncated hvcC");
            };
            let Some(nal) = b.get(i + 2..i + 2 + len) else { return bad("truncated hvcC") };
            cfg.parameter_sets.push(nal.to_vec());
            i += 2 + len;
        }
    }
    Ok(cfg)
}

/// Full-box payload after the 4-byte version/flags, with the entry count,
/// if it holds `count` entries of `entry` bytes.
fn table<'a>(stbl: &'a [u8], kind: &[u8; 4], entry: usize) -> Result<Option<(usize, &'a [u8])>> {
    let Some(b) = child(stbl, kind) else { return Ok(None) };
    let Some(n) = r32(b, 4) else { return bad(format!("truncated {}", String::from_utf8_lossy(kind))) };
    let n = n as usize;
    let data = &b[8..];
    if n.checked_mul(entry).is_none_or(|len| len > data.len()) {
        return bad(format!("truncated {}", String::from_utf8_lossy(kind)));
    }
    Ok(Some((n, data)))
}

/// Field `at` of a table, already checked to be in range by [`table`].
fn field(d: &[u8], at: usize) -> u32 {
    r32(d, at).unwrap_or(0)
}

fn parse_samples(stbl: &[u8]) -> Result<Vec<Sample>> {
    let Some(stsz) = child(stbl, b"stsz") else { return Ok(Vec::new()) };
    let (Some(fixed_size), Some(count)) = (r32(stsz, 4), r32(stsz, 8)) else { return bad("truncated stsz") };
    let count = count as usize;
    if fixed_size == 0 && count.checked_mul(4).and_then(|l| l.checked_add(12)).is_none_or(|l| stsz.len() < l) {
        return bad("truncated stsz");
    }
    let size = |i: usize| if fixed_size != 0 { fixed_size } else { field(stsz, 12 + 4 * i) };

    let chunk_offsets: Vec<u64> = if let Some((n, d)) = table(stbl, b"stco", 4)? {
        (0..n).map(|i| field(d, 4 * i) as u64).collect()
    } else if let Some((n, d)) = table(stbl, b"co64", 8)? {
        (0..n).map(|i| r64(d, 8 * i).unwrap_or(0)).collect()
    } else {
        return bad("no chunk offset table");
    };

    // stsc: runs of (first_chunk, samples_per_chunk, description_index), 1-based.
    let Some((stsc_n, stsc)) = table(stbl, b"stsc", 12)? else { return bad("no stsc") };
    let runs: Vec<(usize, usize)> = (0..stsc_n)
        .map(|i| match (field(stsc, 12 * i) as usize).checked_sub(1) {
            Some(first) => Ok((first, field(stsc, 12 * i + 4) as usize)),
            None => bad("stsc chunk numbers start at 1"),
        })
        .collect::<Result<_>>()?;

    // Don't trust `count` for an allocation size; the tables grow it as needed.
    let mut samples = Vec::with_capacity(count.min(1 << 20));
    for (r, &(first_chunk, per_chunk)) in runs.iter().enumerate() {
        let end_chunk = runs.get(r + 1).map_or(chunk_offsets.len(), |n| n.0);
        let Some(chunks) = chunk_offsets.get(first_chunk..end_chunk) else { return bad("stsc refers to chunks that don't exist") };
        for &chunk_offset in chunks {
            let mut offset = chunk_offset;
            for _ in 0..per_chunk {
                if samples.len() == count {
                    break;
                }
                let size = size(samples.len());
                samples.push(Sample { offset, size, dts: 0, cts_offset: 0, keyframe: true });
                offset = offset.checked_add(size as u64).ok_or_else(|| Error::Format("sample offsets overflow".into()))?;
            }
        }
    }
    if samples.len() != count {
        return bad(format!("sample tables describe {} of {count} samples", samples.len()));
    }

    let Some((stts_n, stts)) = table(stbl, b"stts", 8)? else { return bad("no stts") };
    let mut deltas = (0..stts_n).flat_map(|i| std::iter::repeat_n(field(stts, 8 * i + 4), field(stts, 8 * i) as usize));
    let mut dts = 0u64;
    for s in &mut samples {
        s.dts = dts;
        dts = dts.saturating_add(deltas.next().unwrap_or(0) as u64);
    }

    if let Some((n, ctts)) = table(stbl, b"ctts", 8)? {
        let mut offsets = (0..n).flat_map(|i| std::iter::repeat_n(field(ctts, 8 * i + 4) as i32, field(ctts, 8 * i) as usize));
        for s in &mut samples {
            s.cts_offset = offsets.next().unwrap_or(0);
        }
    }

    // Without stss every sample is a sync sample.
    if let Some((n, stss)) = table(stbl, b"stss", 4)? {
        samples.iter_mut().for_each(|s| s.keyframe = false);
        for i in 0..n {
            if let Some(s) = (field(stss, 4 * i) as usize).checked_sub(1).and_then(|k| samples.get_mut(k)) {
                s.keyframe = true;
            }
        }
    }
    Ok(samples)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Corrupted indexes (damaged cards, crafted files) must give errors,
    /// never panics.
    #[test]
    fn corrupted_indexes_never_panic() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../sample.insv");
        let Ok(file) = std::fs::File::open(path) else { return };
        // SAFETY: read-only test mapping.
        let map = unsafe { memmap2::Mmap::map(&file).unwrap() };
        let Some(moov_at) = boxes(&map)
            .scan(0usize, |at, (kind, payload)| {
                let start = *at;
                *at += payload.len() + 8;
                Some((kind, start, payload.len()))
            })
            .find(|(k, ..)| k == b"moov")
            .map(|(_, start, len)| (start, len + 8))
        else {
            return;
        };
        let (start, len) = moov_at;
        let original = map[..start + len].to_vec();
        let mut seed = 0x9e3779b97f4a7c15u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for round in 0..400 {
            let mut data = original.clone();
            for _ in 0..1 + round % 8 {
                let at = start + (next() as usize % len);
                data[at] = next() as u8;
            }
            if round % 5 == 0 {
                data.truncate(start + (next() as usize % len));
            }
            let result = std::panic::catch_unwind(|| read_tracks(&data).map(|t| t.len()));
            assert!(result.is_ok(), "panicked on corruption round {round}");
        }
    }
}
