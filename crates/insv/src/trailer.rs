//! The proprietary trailer appended after the MP4 data.
//!
//! Layout, read from the end of the file:
//!
//! ```text
//! ... [record data][footer: format u8, id u8, size u32] ...   (records, 1 per id)
//! [index record data][footer id=0]
//! [32 zero bytes][trailer_len u32][version u32][MAGIC 32 bytes]
//! ```
//!
//! The index record is a table of 10-byte entries `(id | format << 8) u16,
//! size u32, offset u32` with offsets relative to the trailer start. Records
//! are not contiguous, so walking footers backwards does not work; use the index.

use crate::{Result, bad, u32_le};

pub const MAGIC: &[u8; 32] = b"8db42d694ccc418790edff439fe026bf";
const TAIL_LEN: usize = 32 + 4 + 4 + 32;
const FOOTER_LEN: usize = 6;
const INDEX_ENTRY_LEN: usize = 10;

pub const ID_INDEX: u8 = 0x00;
pub const ID_METADATA: u8 = 0x01;
pub const ID_PREVIEW: u8 = 0x02;
pub const ID_IMU: u8 = 0x03;
pub const ID_EXPOSURE_0: u8 = 0x04;
pub const ID_EXPOSURE_1: u8 = 0x0c;

pub fn record_name(id: u8) -> &'static str {
    match id {
        ID_INDEX => "index",
        ID_METADATA => "metadata (protobuf)",
        ID_PREVIEW => "preview image (YUV420)",
        ID_IMU => "imu (accel + gyro)",
        ID_EXPOSURE_0 => "exposure, lens 0",
        ID_EXPOSURE_1 => "exposure, lens 1",
        _ => "unknown",
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Record {
    pub id: u8,
    pub format: u8,
    /// Absolute offset of the record data in the file.
    pub offset: usize,
    pub len: usize,
}

#[derive(Debug)]
pub struct Trailer {
    /// Absolute offset where the trailer starts (= end of MP4 data).
    pub start: usize,
    pub len: usize,
    pub version: u32,
    pub records: Vec<Record>,
    /// Index slot layout: the record code per 10-byte entry, 0 for empty slots.
    slots: Vec<u16>,
}

impl Trailer {
    pub fn parse(file: &[u8]) -> Result<Self> {
        let n = file.len();
        if n < TAIL_LEN + FOOTER_LEN || &file[n - 32..] != MAGIC {
            return bad("no insv trailer magic at end of file");
        }
        let len = u32_le(file, n - 40) as usize;
        let version = u32_le(file, n - 36);
        if len > n || len < TAIL_LEN + FOOTER_LEN {
            return bad(format!("trailer length {len} out of range"));
        }
        let start = n - len;

        let footer_at = n - TAIL_LEN - FOOTER_LEN;
        let (index_id, index_len) = (file[footer_at + 1], u32_le(file, footer_at + 2) as usize);
        if index_id != ID_INDEX || index_len > footer_at - start {
            return bad("trailer index record missing");
        }
        let index = &file[footer_at - index_len..footer_at];

        let mut records = Vec::new();
        let mut slots = Vec::new();
        for e in index.as_chunks::<INDEX_ENTRY_LEN>().0 {
            let code = u16::from_le_bytes([e[0], e[1]]);
            let (size, offset) = (u32_le(e, 2) as usize, u32_le(e, 6) as usize);
            slots.push(if size == 0 { 0 } else { code });
            if size == 0 {
                continue;
            }
            let rec = Record { id: code as u8, format: (code >> 8) as u8, offset: start + offset, len: size };
            let end = rec.offset + rec.len;
            if end + FOOTER_LEN > n - TAIL_LEN {
                return bad(format!("record 0x{:02x} runs past trailer end", rec.id));
            }
            let footer = &file[end..end + FOOTER_LEN];
            if footer[0] != rec.format || footer[1] != rec.id || u32_le(footer, 2) as usize != rec.len {
                return bad(format!("record 0x{:02x} footer does not match index", rec.id));
            }
            records.push(rec);
        }
        Ok(Self { start, len, version, records, slots })
    }

    /// Serialises a trailer with the same records, index layout and version,
    /// substituting record data where `replace` returns some. Records are
    /// written back to back in their original order.
    pub fn rebuild(&self, file: &[u8], mut replace: impl FnMut(u8) -> Option<Vec<u8>>) -> Vec<u8> {
        let mut records: Vec<&Record> = self.records.iter().collect();
        records.sort_by_key(|r| r.offset);
        let mut out = Vec::new();
        let mut placed = Vec::new();
        for r in records {
            let replaced = replace(r.id);
            let data = replaced.as_deref().unwrap_or(&file[r.offset..r.offset + r.len]);
            placed.push((r.id, r.format, out.len(), data.len()));
            out.extend_from_slice(data);
            out.extend_from_slice(&[r.format, r.id]);
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        }
        let index_start = out.len();
        for &code in &self.slots {
            let entry = placed.iter().find(|p| code != 0 && (p.0 as u16 | (p.1 as u16) << 8) == code);
            let (size, offset) = entry.map_or((0, 0), |p| (p.3 as u32, p.2 as u32));
            out.extend_from_slice(&code.to_le_bytes());
            out.extend_from_slice(&size.to_le_bytes());
            out.extend_from_slice(&offset.to_le_bytes());
        }
        let index_len = (out.len() - index_start) as u32;
        out.extend_from_slice(&[0, ID_INDEX]);
        out.extend_from_slice(&index_len.to_le_bytes());
        out.extend_from_slice(&[0; 32]);
        let total = (out.len() + 4 + 4 + MAGIC.len()) as u32;
        out.extend_from_slice(&total.to_le_bytes());
        out.extend_from_slice(&self.version.to_le_bytes());
        out.extend_from_slice(MAGIC);
        out
    }

    pub fn find(&self, id: u8) -> Option<&Record> {
        self.records.iter().find(|r| r.id == id)
    }

    pub fn data<'a>(&self, file: &'a [u8], id: u8) -> Option<&'a [u8]> {
        self.find(id).map(|r| &file[r.offset..r.offset + r.len])
    }
}
