//! IMU samples (trailer id 0x03) and per-frame exposures (ids 0x04 / 0x0c).

use crate::{Result, bad, u64_le};

#[derive(Debug, Clone, Copy)]
pub struct ImuSample {
    /// Camera clock, microseconds.
    pub t_us: u64,
    /// Acceleration in g.
    pub accel: [f32; 3],
    /// Angular rate in °/s.
    pub gyro: [f32; 3],
}

pub(crate) const IMU_SAMPLE_LEN: usize = 20;

/// Samples are `t_us u64` + 6 × `u16` with a 0x8000 bias (accel xyz, gyro xyz),
/// scaled so that ±32768 maps to the full-scale range from the metadata.
pub fn parse_imu(b: &[u8], (accel_range, gyro_range): (f64, f64)) -> Result<Vec<ImuSample>> {
    if !b.len().is_multiple_of(IMU_SAMPLE_LEN) {
        return bad(format!("imu record length {} is not a multiple of {IMU_SAMPLE_LEN}", b.len()));
    }
    let (ka, kg) = ((accel_range / 32768.0) as f32, (gyro_range / 32768.0) as f32);
    Ok(b.as_chunks::<IMU_SAMPLE_LEN>()
        .0
        .iter()
        .map(|s| {
            let v = |i: usize| (u16::from_le_bytes([s[8 + 2 * i], s[9 + 2 * i]]) as i32 - 0x8000) as f32;
            ImuSample { t_us: u64_le(s, 0), accel: [v(0) * ka, v(1) * ka, v(2) * ka], gyro: [v(3) * kg, v(4) * kg, v(5) * kg] }
        })
        .collect())
}

#[derive(Debug, Clone, Copy)]
pub struct Exposure {
    /// Camera clock, microseconds.
    pub t_us: u64,
    pub exposure_s: f64,
}

pub(crate) const EXPOSURE_LEN: usize = 16;

pub fn parse_exposures(b: &[u8]) -> Result<Vec<Exposure>> {
    if !b.len().is_multiple_of(EXPOSURE_LEN) {
        return bad(format!("exposure record length {} is not a multiple of {EXPOSURE_LEN}", b.len()));
    }
    Ok(b.as_chunks::<EXPOSURE_LEN>().0.iter().map(|e| Exposure { t_us: u64_le(e, 0), exposure_s: f64::from_bits(u64_le(e, 8)) }).collect())
}
