//! ISO-BMFF writing helpers shared by the trimmer and the exporter.

pub fn boxed(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 8);
    out.extend_from_slice(&(payload.len() as u32 + 8).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    out
}

pub fn full_box(kind: &[u8; 4], version: u8, flags: u32, body: &[u8]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(body.len() + 4);
    payload.extend_from_slice(&(flags | (version as u32) << 24).to_be_bytes());
    payload.extend_from_slice(body);
    boxed(kind, &payload)
}

/// Rebuilds a container's children: `f` returns a new payload for a child
/// (same box type), or `None` to copy it unchanged.
pub fn rebuild_children(payload: &[u8], mut f: impl FnMut(&[u8; 4], &[u8]) -> Option<Vec<u8>>) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len());
    for (kind, child) in crate::mp4::boxes(payload) {
        let new = f(&kind, child);
        out.extend_from_slice(&boxed(&kind, new.as_deref().unwrap_or(child)));
    }
    out
}

/// Overwrites a big-endian integer of `width` bytes at `at`.
pub fn put_be(payload: &mut [u8], at: usize, width: usize, value: u64) {
    payload[at..at + width].copy_from_slice(&value.to_be_bytes()[8 - width..]);
}

/// Sample tables for one track, one sample per chunk.
#[derive(Debug, Default, Clone)]
pub struct SampleTable {
    pub sizes: Vec<u32>,
    pub offsets: Vec<u64>,
    pub durations: Vec<u32>,
    /// Composition offsets; `None` omits `ctts`.
    pub cts_offsets: Option<Vec<i32>>,
    /// 1-based sync sample numbers; `None` omits `stss` (all samples sync).
    pub sync: Option<Vec<u32>>,
}

impl SampleTable {
    pub fn duration(&self) -> u64 {
        self.durations.iter().map(|&d| d as u64).sum()
    }

    /// `stts`, `ctts`, `stsc`, `stsz`, `stco`/`co64` and `stss` boxes (no `stsd`).
    pub fn boxes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend(full_box(b"stts", 0, 0, &run_length(self.durations.iter().copied())));
        if let Some(cts) = &self.cts_offsets {
            out.extend(full_box(b"ctts", 0, 0, &run_length(cts.iter().map(|&c| c as u32))));
        }
        let mut stsc = 1u32.to_be_bytes().to_vec();
        for v in [1u32, 1, 1] {
            stsc.extend_from_slice(&v.to_be_bytes());
        }
        out.extend(full_box(b"stsc", 0, 0, &stsc));

        let mut stsz = Vec::with_capacity(8 + 4 * self.sizes.len());
        stsz.extend_from_slice(&0u32.to_be_bytes());
        stsz.extend_from_slice(&(self.sizes.len() as u32).to_be_bytes());
        self.sizes.iter().for_each(|s| stsz.extend_from_slice(&s.to_be_bytes()));
        out.extend(full_box(b"stsz", 0, 0, &stsz));

        let mut chunks = (self.offsets.len() as u32).to_be_bytes().to_vec();
        if self.offsets.iter().any(|&o| o > u32::MAX as u64) {
            self.offsets.iter().for_each(|o| chunks.extend_from_slice(&o.to_be_bytes()));
            out.extend(full_box(b"co64", 0, 0, &chunks));
        } else {
            self.offsets.iter().for_each(|&o| chunks.extend_from_slice(&(o as u32).to_be_bytes()));
            out.extend(full_box(b"stco", 0, 0, &chunks));
        }

        if let Some(sync) = &self.sync {
            let mut stss = (sync.len() as u32).to_be_bytes().to_vec();
            sync.iter().for_each(|s| stss.extend_from_slice(&s.to_be_bytes()));
            out.extend(full_box(b"stss", 0, 0, &stss));
        }
        out
    }
}

/// `(count, value)` run-length table with a leading entry count.
fn run_length(values: impl Iterator<Item = u32>) -> Vec<u8> {
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for v in values {
        match runs.last_mut() {
            Some((n, last)) if *last == v => *n += 1,
            _ => runs.push((1, v)),
        }
    }
    let mut out = (runs.len() as u32).to_be_bytes().to_vec();
    for (n, v) in runs {
        out.extend_from_slice(&n.to_be_bytes());
        out.extend_from_slice(&v.to_be_bytes());
    }
    out
}
