//! NAL units: Annex B start-code streams (what encoders emit) to MP4's
//! 4-byte length-prefixed samples, and the `avcC` / `hvcC` decoder
//! configuration records built from the parameter sets.

/// The NAL units of an Annex B byte stream, without start codes.
pub fn annexb(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut nals = Vec::with_capacity(starts.len());
    for (k, &s) in starts.iter().enumerate() {
        let mut end = starts.get(k + 1).map_or(data.len(), |&n| n - 3);
        // Trailing zeros belong to the next start code (00 00 00 01) or are padding.
        while end > s && data[end - 1] == 0 {
            end -= 1;
        }
        if end > s {
            nals.push(&data[s..end]);
        }
    }
    nals
}

/// NAL units with 4-byte big-endian length prefixes.
pub fn length_prefixed<'a>(nals: impl IntoIterator<Item = &'a [u8]>) -> Vec<u8> {
    let mut out = Vec::new();
    for n in nals {
        out.extend_from_slice(&(n.len() as u32).to_be_bytes());
        out.extend_from_slice(n);
    }
    out
}

pub fn h264_type(nal: &[u8]) -> u8 {
    nal.first().map_or(0, |b| b & 0x1f)
}

pub fn hevc_type(nal: &[u8]) -> u8 {
    nal.first().map_or(0, |b| (b >> 1) & 0x3f)
}

pub const H264_SPS: u8 = 7;
pub const H264_PPS: u8 = 8;
pub const H264_AUD: u8 = 9;
pub const HEVC_VPS: u8 = 32;
pub const HEVC_SPS: u8 = 33;
pub const HEVC_PPS: u8 = 34;
pub const HEVC_AUD: u8 = 35;

/// The `avcC` payload for one SPS and PPS (4-byte NAL lengths, 4:2:0 8-bit).
pub fn avcc(sps: &[u8], pps: &[u8]) -> Option<Vec<u8>> {
    // Lengths are stored in 16 bits.
    if sps.len() < 4 || sps.len() > u16::MAX as usize || pps.len() > u16::MAX as usize {
        return None;
    }
    let mut b = vec![1, sps[1], sps[2], sps[3], 0xfc | 3, 0xe0 | 1];
    b.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    b.extend_from_slice(sps);
    b.push(1);
    b.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    b.extend_from_slice(pps);
    // High-profile extension (ISO/IEC 14496-15 §5.3.3.1.2).
    if matches!(sps[1], 100 | 110 | 122 | 144) {
        let ext = h264_sps_format(sps).unwrap_or((1, 0, 0));
        b.extend_from_slice(&[0xfc | ext.0, 0xf8 | ext.1, 0xf8 | ext.2, 0]);
    }
    Some(b)
}

/// The `hvcC` payload for a VPS, SPS and PPS (4-byte NAL lengths).
pub fn hvcc(vps: &[u8], sps: &[u8], pps: &[u8]) -> Option<Vec<u8>> {
    // Lengths are stored in 16 bits.
    if [vps, sps, pps].iter().any(|n| n.len() > u16::MAX as usize) {
        return None;
    }
    let info = hevc_sps_info(sps)?;
    let mut b = Vec::with_capacity(23 + vps.len() + sps.len() + pps.len() + 15);
    b.push(1);
    b.extend_from_slice(&info.ptl);
    b.extend_from_slice(&[0xf0, 0x00, 0xfc, 0xfc | info.chroma_format, 0xf8 | info.bit_depth_luma_minus8, 0xf8 | info.bit_depth_chroma_minus8, 0, 0]);
    b.push(((info.max_sub_layers_minus1 + 1) << 3) | ((info.temporal_id_nesting as u8) << 2) | 3);
    b.push(3);
    for (kind, nal) in [(HEVC_VPS, vps), (HEVC_SPS, sps), (HEVC_PPS, pps)] {
        b.push(0x80 | kind);
        b.extend_from_slice(&1u16.to_be_bytes());
        b.extend_from_slice(&(nal.len() as u16).to_be_bytes());
        b.extend_from_slice(nal);
    }
    Some(b)
}

/// A NAL unit's payload with emulation-prevention bytes removed.
fn rbsp(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &b in nal {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn bit(&mut self) -> Option<u32> {
        let byte = *self.data.get(self.pos / 8)?;
        let bit = (byte >> (7 - self.pos % 8)) & 1;
        self.pos += 1;
        Some(bit as u32)
    }

    fn bits(&mut self, n: usize) -> Option<u32> {
        (0..n).try_fold(0, |acc, _| Some((acc << 1) | self.bit()?))
    }

    fn skip(&mut self, n: usize) -> Option<()> {
        self.pos += n;
        (self.pos <= self.data.len() * 8).then_some(())
    }

    /// Unsigned Exp-Golomb.
    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some((1u32 << zeros) - 1 + self.bits(zeros)?)
    }
}

/// (chroma_format_idc, bit_depth_luma_minus8, bit_depth_chroma_minus8) of a
/// High-profile H.264 SPS.
fn h264_sps_format(sps: &[u8]) -> Option<(u8, u8, u8)> {
    let data = rbsp(sps);
    let mut r = Bits { data: &data, pos: 8 };
    let profile = r.bits(8)?;
    r.skip(16)?;
    r.ue()?; // seq_parameter_set_id
    if !matches!(profile, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135) {
        return Some((1, 0, 0));
    }
    let chroma = r.ue()?;
    if chroma == 3 {
        r.skip(1)?;
    }
    Some((chroma as u8, r.ue()? as u8, r.ue()? as u8))
}

struct HevcSpsInfo {
    /// general_profile_space … general_level_idc: the 12 bytes hvcC copies.
    ptl: [u8; 12],
    max_sub_layers_minus1: u8,
    temporal_id_nesting: bool,
    chroma_format: u8,
    bit_depth_luma_minus8: u8,
    bit_depth_chroma_minus8: u8,
}

fn hevc_sps_info(sps: &[u8]) -> Option<HevcSpsInfo> {
    let data = rbsp(sps);
    // 2-byte NAL header, then vps_id(4) max_sub_layers_minus1(3) nesting(1).
    let mut r = Bits { data: &data, pos: 16 };
    r.skip(4)?;
    let max_sub_layers_minus1 = r.bits(3)? as u8;
    let temporal_id_nesting = r.bit()? == 1;
    let ptl: [u8; 12] = data.get(3..15)?.try_into().ok()?;
    r.skip(96)?;
    // Sub-layer profile/level presence, then the per-layer fields.
    let mut present = Vec::new();
    for _ in 0..max_sub_layers_minus1 {
        present.push((r.bit()?, r.bit()?));
    }
    if max_sub_layers_minus1 > 0 {
        r.skip(2 * (8 - max_sub_layers_minus1 as usize))?;
    }
    for (profile, level) in present {
        r.skip(88 * profile as usize + 8 * level as usize)?;
    }
    r.ue()?; // sps_seq_parameter_set_id
    let chroma_format = r.ue()? as u8;
    if chroma_format == 3 {
        r.skip(1)?;
    }
    r.ue()?; // width
    r.ue()?; // height
    if r.bit()? == 1 {
        for _ in 0..4 {
            r.ue()?;
        }
    }
    let bit_depth_luma_minus8 = r.ue()? as u8;
    let bit_depth_chroma_minus8 = r.ue()? as u8;
    Some(HevcSpsInfo { ptl, max_sub_layers_minus1, temporal_id_nesting, chroma_format, bit_depth_luma_minus8, bit_depth_chroma_minus8 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_annexb_with_both_start_codes() {
        let data = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 0, 0, 3, 1];
        let nals = annexb(&data);
        assert_eq!(nals, vec![&[0x67, 1, 2][..], &[0x68, 3], &[0x65, 0, 0, 3, 1]]);
        assert_eq!(length_prefixed(nals.iter().copied())[..7], [0, 0, 0, 3, 0x67, 1, 2]);
    }

    #[test]
    fn removes_emulation_prevention() {
        assert_eq!(rbsp(&[1, 0, 0, 3, 1, 0, 0, 3, 0, 0, 0, 3]), vec![1, 0, 0, 1, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn exp_golomb() {
        // 1 → 0, 010 → 1, 011 → 2, 00100 → 3
        let data = [0b1010_0110, 0b0100_0000];
        let mut r = Bits { data: &data, pos: 0 };
        assert_eq!([r.ue(), r.ue(), r.ue(), r.ue()], [Some(0), Some(1), Some(2), Some(3)]);
    }
}
