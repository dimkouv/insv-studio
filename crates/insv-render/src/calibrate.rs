//! Seam calibration from the footage itself.
//!
//! The camera's lens calibration doesn't quite line the two lenses up in
//! video, which doubles or smears everything along the seam: measured on X5
//! clips, lens 1 is off by a small rotation (up to ~2.6°) and principal-point
//! offset, the same on every clip of a camera. (The scale is right once the
//! sensor crop of the video mode is applied, see `Calibration::cropped`; the
//! fit only has to correct it by up to ~0.3%.)
//!
//! The fit: decode a few keyframes spread over the clip, measure in sectors
//! around the overlap ring where lens 1 must look to match lens 0 (ZNCC
//! search, textured sectors only), then solve for the lens corrections whose
//! effect reproduces those offsets (robust Gauss–Newton). Near objects
//! (parallax) are outliers here.

use std::sync::Arc;

use anyhow::Result;
use insv::{
    Insv,
    calib::{Calibration, Lens, Mat3, apply, mul, rot_x, rot_y, rot_z},
};
use insv_decode::Player;
use rayon::prelude::*;

/// Corrections to the camera's lens calibration.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SeamFit {
    /// Extra rotation of lens 1 (x, y, z in its own frame), degrees.
    pub rotation_deg: [f64; 3],
    /// Focal-length scale applied to both lenses, minus one.
    pub scale: f64,
    /// Principal-point shift of lens 1, sensor pixels.
    pub centre: [f64; 2],
    /// Residual misalignment after the fit (degrees, robust RMS).
    pub residual_deg: f64,
    /// Sector measurements the fit used.
    pub samples: usize,
}

impl SeamFit {
    fn from_params(p: &[f64; 6]) -> Self {
        Self { rotation_deg: [p[0], p[1], p[2]], scale: p[3], centre: [p[4], p[5]], residual_deg: 0.0, samples: 0 }
    }

    /// Lens `i` with this correction, and its body → lens rotation.
    pub fn apply(&self, calib: &Calibration, i: usize) -> (Lens, Mat3) {
        let mut l = calib.lenses[i].clone();
        l.fx *= 1.0 + self.scale;
        l.fy *= 1.0 + self.scale;
        let mut rot = l.body_to_lens(i);
        if i == 1 {
            l.cx += self.centre[0];
            l.cy += self.centre[1];
            let [x, y, z] = self.rotation_deg.map(f64::to_radians);
            rot = mul(mul(rot_z(z), mul(rot_y(y), rot_x(x))), rot);
        }
        (l, rot)
    }
}

/// Half-resolution luma of one lens.
struct Luma {
    w: usize,
    h: usize,
    px: Vec<f32>,
    /// Image pixels per sensor pixel.
    scale: f64,
}

impl Luma {
    /// `frame`'s luma at half resolution (2×2 means), as floats.
    fn halved(frame: &insv_decode::Frame, lens: &Lens) -> Self {
        let locked = frame.lock();
        let p = &locked.planes[0];
        let (w, h) = (p.width / 2, p.height / 2);
        let mut px = vec![0f32; w * h];
        for y in 0..h {
            let (r0, r1) = (&p.data[2 * y * p.bytes_per_row..], &p.data[(2 * y + 1) * p.bytes_per_row..]);
            for x in 0..w {
                px[y * w + x] = (r0[2 * x] as f32 + r0[2 * x + 1] as f32 + r1[2 * x] as f32 + r1[2 * x + 1] as f32) * 0.25;
            }
        }
        Self { w, h, px, scale: w as f64 / lens.sensor_size }
    }

    fn sample(&self, (x, y): (f64, f64)) -> Option<f32> {
        let (x, y) = (x * self.scale, y * self.scale);
        if x < 0.0 || y < 0.0 || x >= (self.w - 1) as f64 || y >= (self.h - 1) as f64 {
            return None;
        }
        let (xi, yi) = (x as usize, y as usize);
        let (fx, fy) = ((x - xi as f64) as f32, (y - yi as f64) as f32);
        let p = |a: usize, b: usize| self.px[b * self.w + a];
        let top = p(xi, yi) * (1.0 - fx) + p(xi + 1, yi) * fx;
        let bottom = p(xi, yi + 1) * (1.0 - fx) + p(xi + 1, yi + 1) * fx;
        Some(top * (1.0 - fy) + bottom * fy)
    }
}

/// Directions around the seam: `axis` is lens 0's optical axis (body
/// frame), `e1`/`e2` span the seam plane.
#[derive(Clone, Copy)]
pub struct SeamFrame {
    pub axis: [f64; 3],
    pub e1: [f64; 3],
    pub e2: [f64; 3],
}

impl SeamFrame {
    pub fn new(calib: &Calibration) -> Self {
        let r = calib.lenses[0].body_to_lens(0);
        // Lens 0's axis in the body frame: the third row of body → lens.
        let axis = r[2];
        let helper = if axis[0].abs() < 0.9 { [1.0, 0.0, 0.0] } else { [0.0, 1.0, 0.0] };
        let e1 = normalize(cross(axis, helper));
        let e2 = cross(axis, e1);
        Self { axis, e1, e2 }
    }

    /// Body direction at seam azimuth `phi` and elevation `beta` (towards lens 0), radians.
    pub fn dir(&self, phi: f64, beta: f64) -> [f64; 3] {
        let (sp, cp) = phi.sin_cos();
        let (sb, cb) = beta.sin_cos();
        std::array::from_fn(|c| cb * (cp * self.e1[c] + sp * self.e2[c]) + sb * self.axis[c])
    }
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn normalize(v: [f64; 3]) -> [f64; 3] {
    let n = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    v.map(|x| x / n)
}

const SECTORS: usize = 36;
const FRAMES: usize = 6;
/// Sectors matching worse than this (1 − ZNCC) are left out.
const RELIABLE: f64 = 0.35;
/// A fit leaving more than this (degrees) matched the wrong things: good ones
/// leave up to 1.0° on X5 clips, and on calibrations made wrong on purpose
/// the fits that came out left 1.4° or more.
const MAX_RESIDUAL_DEG: f64 = 1.25;

/// 1 − ZNCC between lens 0 at seam directions and lens 1 looking `offset`
/// (dβ, dφ, degrees) further, over one sector; `None` when untextured.
fn sector_cost(frame: &SeamFrame, lenses: &[(Lens, Mat3); 2], images: &[Luma; 2], sector: usize, offset: (f64, f64)) -> Option<f64> {
    let (mut n, mut s0, mut s1, mut s00, mut s11, mut s01) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    for i in 0..40 {
        for j in 0..16 {
            let phi = (sector as f64 + i as f64 / 40.0) / SECTORS as f64 * std::f64::consts::TAU;
            let beta = (-4.0 + j as f64 * 0.5f64).to_radians();
            let d0 = frame.dir(phi, beta);
            let d1 = frame.dir(phi + offset.1.to_radians(), beta + offset.0.to_radians());
            let a = images[0].sample(lenses[0].0.project(apply(&lenses[0].1, d0)));
            let b = images[1].sample(lenses[1].0.project(apply(&lenses[1].1, d1)));
            if let (Some(x), Some(y)) = (a, b) {
                let (x, y) = (x as f64, y as f64);
                n += 1.0;
                s0 += x;
                s1 += y;
                s00 += x * x;
                s11 += y * y;
                s01 += x * y;
            }
        }
    }
    let v0 = s00 / n - (s0 / n).powi(2);
    let v1 = s11 / n - (s1 / n).powi(2);
    if n < 100.0 || v0 < 30.0 || v1 < 30.0 {
        return None;
    }
    Some(1.0 - (s01 / n - s0 * s1 / n / n) / (v0 * v1).sqrt())
}

/// Where lens 1 must look (dβ, dφ) to match lens 0 in this sector, with the
/// match cost; coarse grid then refinement.
fn measure(frame: &SeamFrame, lenses: &[(Lens, Mat3); 2], images: &[Luma; 2], sector: usize) -> Option<(f64, f64, f64)> {
    let cost = |o: (f64, f64)| sector_cost(frame, lenses, images, sector, o).unwrap_or(f64::MAX);
    sector_cost(frame, lenses, images, sector, (0.0, 0.0))?;
    let mut best = (f64::MAX, 0.0, 0.0);
    for db in -5..=5 {
        for dp in -3..=3 {
            let o = (db as f64 * 0.8, dp as f64 * 0.8);
            let c = cost(o);
            if c < best.0 {
                best = (c, o.0, o.1);
            }
        }
    }
    let mut step = 0.8;
    while step > 0.05 {
        step *= 0.5;
        let (b0, p0) = (best.1, best.2);
        for db in -1..=1 {
            for dp in -1..=1 {
                let o = (b0 + db as f64 * step, p0 + dp as f64 * step);
                let c = cost(o);
                if c < best.0 {
                    best = (c, o.0, o.1);
                }
            }
        }
    }
    (best.0 < RELIABLE).then_some((best.1, best.2, best.0))
}

/// Offset (dβ, dφ) at which `original` sees what `corrected` sees at seam azimuth `phi`.
fn offset_between(frame: &SeamFrame, original: &(Lens, Mat3), corrected: &(Lens, Mat3), phi: f64) -> (f64, f64) {
    let target = corrected.0.project(apply(&corrected.1, frame.dir(phi.to_radians(), 0.0)));
    let f = |db: f64, dp: f64| {
        let q = original.0.project(apply(&original.1, frame.dir((phi + dp).to_radians(), db.to_radians())));
        (q.0 - target.0, q.1 - target.1)
    };
    let (mut db, mut dp) = (0.0, 0.0);
    for _ in 0..6 {
        let e = f(db, dp);
        let h = 1e-3;
        let (a, b) = (f(db + h, dp), f(db, dp + h));
        let j = [[(a.0 - e.0) / h, (b.0 - e.0) / h], [(a.1 - e.1) / h, (b.1 - e.1) / h]];
        let det = j[0][0] * j[1][1] - j[0][1] * j[1][0];
        if det.abs() < 1e-12 {
            break;
        }
        db -= (j[1][1] * e.0 - j[0][1] * e.1) / det;
        dp -= (-j[1][0] * e.0 + j[0][0] * e.1) / det;
    }
    (db, dp)
}

/// Fits the seam correction for `file`. `None` if the lenses can't be matched:
/// the clip has too little texture along the seam, or its calibration is too
/// far off.
pub fn fit(file: &Arc<Insv>) -> Result<Option<SeamFit>> {
    let calib = file.meta.calibration.clone().ok_or_else(|| anyhow::anyhow!("no lens calibration"))?;
    let track = file.video_tracks().next().ok_or_else(|| anyhow::anyhow!("no video track"))?;
    let count = track.samples.len();
    // Keyframes spread over the clip decode without pre-roll.
    let mut frames: Vec<usize> = (1..=FRAMES).map(|i| track.keyframe_before(i * count / (FRAMES + 1))).collect();
    frames.dedup();

    let mut player = Player::new(file.clone())?;
    let mut sets = Vec::new();
    for &f in &frames {
        player.seek(f);
        let decoded = player.next().ok_or_else(|| anyhow::anyhow!("the decoder stopped"))??;
        sets.push(std::array::from_fn(|i| Luma::halved(&decoded.lenses[i], &calib.lenses[i])));
    }
    drop(player);

    let frame = SeamFrame::new(&calib);
    let original: [(Lens, Mat3); 2] = std::array::from_fn(|i| (calib.lenses[i].clone(), calib.lenses[i].body_to_lens(i)));
    // (azimuth°, dβ, dφ, weight)
    let measurements: Vec<(f64, f64, f64, f64)> = sets
        .par_iter()
        .flat_map(|images| {
            (0..SECTORS)
                .into_par_iter()
                .filter_map(|s| measure(&frame, &original, images, s).map(|(db, dp, c)| ((s as f64 + 0.5) / SECTORS as f64 * 360.0, db, dp, 1.0 - c)))
        })
        .collect();
    if measurements.len() < 12 {
        return Ok(None);
    }

    // The offset a correction `p` produces: lens 1's minus lens 0's.
    let predict = |p: &[f64; 6], phi: f64| {
        let fit = SeamFit::from_params(p);
        let (c0, c1) = (fit.apply(&calib, 0), fit.apply(&calib, 1));
        let (a, b) = (offset_between(&frame, &original[1], &c1, phi), offset_between(&frame, &original[0], &c0, phi));
        (a.0 - b.0, a.1 - b.1)
    };
    let mut p = [0.0f64; 6];
    let steps = [1e-3, 1e-3, 1e-3, 1e-5, 1e-2, 1e-2];
    let mut weights: Vec<f64> = measurements.iter().map(|m| m.3).collect();
    let mut rms = 0.0;
    for _ in 0..8 {
        let mut a = [[0.0f64; 6]; 6];
        let mut g = [0.0f64; 6];
        let (mut err, mut total) = (0.0, 0.0);
        for (m, w) in measurements.iter().zip(&weights) {
            let base = predict(&p, m.0);
            let r = [m.1 - base.0, m.2 - base.1];
            err += w * (r[0] * r[0] + r[1] * r[1]);
            total += w;
            let jac: [[f64; 2]; 6] = std::array::from_fn(|k| {
                let mut q = p;
                q[k] += steps[k];
                let v = predict(&q, m.0);
                [(v.0 - base.0) / steps[k], (v.1 - base.1) / steps[k]]
            });
            for i in 0..6 {
                for c in 0..2 {
                    g[i] += w * jac[i][c] * r[c];
                    for k in 0..6 {
                        a[i][k] += w * jac[i][c] * jac[k][c];
                    }
                }
            }
        }
        rms = (err / total.max(1e-9)).sqrt();
        for (i, row) in a.iter_mut().enumerate() {
            row[i] = row[i] * (1.0 + 1e-6) + 1e-9;
        }
        let x = solve6(a, g);
        for k in 0..6 {
            p[k] += x[k];
        }
        // Huber weights: parallax and mismatches count less.
        weights = measurements
            .iter()
            .map(|m| {
                let b = predict(&p, m.0);
                let r = ((m.1 - b.0).powi(2) + (m.2 - b.1).powi(2)).sqrt();
                m.3 * if r < 0.3 { 1.0 } else { 0.3 / r }
            })
            .collect();
    }
    let sane = rms < MAX_RESIDUAL_DEG && p[3].abs() < 0.1 && p[..3].iter().all(|r| r.abs() < 5.0) && p[4..].iter().all(|c| c.abs() < 150.0);
    Ok(sane.then(|| SeamFit { residual_deg: rms, samples: measurements.len(), ..SeamFit::from_params(&p) }))
}

/// Solves the 6×6 system `a x = b` (Gaussian elimination with pivoting).
fn solve6(mut a: [[f64; 6]; 6], mut b: [f64; 6]) -> [f64; 6] {
    for i in 0..6 {
        let pivot = (i..6).max_by(|&x, &y| a[x][i].abs().total_cmp(&a[y][i].abs())).unwrap();
        a.swap(i, pivot);
        b.swap(i, pivot);
        let pivot_row = a[i];
        for k in i + 1..6 {
            let f = a[k][i] / pivot_row[i];
            for (v, p) in a[k][i..].iter_mut().zip(&pivot_row[i..]) {
                *v -= f * p;
            }
            b[k] -= f * b[i];
        }
    }
    let mut x = [0.0; 6];
    for i in (0..6).rev() {
        x[i] = (b[i] - (i + 1..6).map(|c| a[i][c] * x[c]).sum::<f64>()) / a[i][i];
    }
    x
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn solves_linear_systems() {
        let mut a = [[0.0; 6]; 6];
        for (i, row) in a.iter_mut().enumerate() {
            for (j, v) in row.iter_mut().enumerate() {
                *v = if i == j { 4.0 } else { 1.0 / (1.0 + (i + j) as f64) };
            }
        }
        let x = [1.0, -2.0, 0.5, 3.0, 0.0, -1.0];
        let b: [f64; 6] = std::array::from_fn(|i| (0..6).map(|j| a[i][j] * x[j]).sum());
        let got = solve6(a, b);
        assert!(got.iter().zip(&x).all(|(g, e)| (g - e).abs() < 1e-9), "{got:?}");
    }

    #[test]
    fn fits_the_x5_seam() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../sample.insv");
        let Ok(file) = Insv::open(path) else { return };
        let fit = fit(&Arc::new(file)).unwrap().expect("enough texture");
        // The sensor crop from the metadata leaves next to no focal-scale error.
        assert!(fit.scale.abs() < 0.005, "{fit:?}");
        assert!(fit.residual_deg < 0.5, "{fit:?}");
    }
}
