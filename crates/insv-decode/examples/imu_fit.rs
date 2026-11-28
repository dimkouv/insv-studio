//! Finds the IMU → camera-body axis mapping (and IMU time offset / gyro scale) by
//! checking which gyro interpretation best predicts frame-to-frame image motion.
//! This is how `insv::motion::IMU_TO_BODY` was derived; rerun it for new cameras.
//!
//!     cargo run --release -p insv-decode --example imu_fit -- file.insv
use insv::calib::{self, Mat3, Vec3};
use std::sync::Arc;

const EW: usize = 256;
const EH: usize = 128;
const DS: usize = 8; // luma downsample factor before projecting

fn main() {
    let path = std::env::args().nth(1).unwrap();
    let file = Arc::new(insv::Insv::open(&path).unwrap());
    let calib = file.meta.calibration.clone().unwrap();
    let imu = file.imu().unwrap();
    let exp = file.exposures(0).unwrap();
    let first = file.meta.first_frame_us.unwrap();
    let pre = exp.iter().take_while(|e| e.t_us < first).count();
    let frame_t = |i: usize| exp[pre + i].t_us as f64;

    // Decode frames and build small grayscale equirects.
    let n_frames = 360;
    let player = insv_decode::Player::new(file.clone()).unwrap();
    player.set_playing(true);
    let rots: Vec<Mat3> = (0..2).map(|i| calib.lenses[i].body_to_lens(i)).collect();
    let mut eq: Vec<Vec<f32>> = Vec::new();
    while eq.len() < n_frames {
        let Some(f) = player.try_next() else {
            std::thread::yield_now();
            continue;
        };
        let f = f.unwrap();
        let small: Vec<(Vec<f32>, usize)> = f
            .lenses
            .iter()
            .map(|l| {
                let lk = l.lock();
                let p = &lk.planes[0];
                let w = p.width / DS;
                let mut out = vec![0f32; w * w];
                for y in 0..w {
                    for x in 0..w {
                        let mut s = 0u32;
                        for yy in 0..DS {
                            for xx in 0..DS {
                                s += p.data[(y * DS + yy) * p.bytes_per_row + x * DS + xx] as u32;
                            }
                        }
                        out[y * w + x] = s as f32 / (DS * DS) as f32;
                    }
                }
                (out, w)
            })
            .collect();
        let mut img = vec![f32::NAN; EW * EH];
        for y in 0..EH {
            for x in 0..EW {
                let d = dir(x as f64 + 0.5, y as f64 + 0.5);
                let (mut acc, mut ws) = (0.0, 0.0);
                for i in 0..2 {
                    let dl = calib::apply(&rots[i], d);
                    let th = dl[2].clamp(-1.0, 1.0).acos().to_degrees();
                    let w = ((95.0 - th) / 10.0).clamp(0.0, 1.0);
                    if w <= 0.0 {
                        continue;
                    }
                    let (u, v) = calib.lenses[i].project(dl);
                    let s = small[i].1 as f64 / calib.lenses[i].sensor_size;
                    let (px, py) = ((u + 0.5) * s - 0.5, (v + 0.5) * s - 0.5);
                    if let Some(c) = bilinear(&small[i].0, small[i].1, small[i].1, px, py) {
                        acc += c * w;
                        ws += w;
                    }
                }
                if ws > 0.0 {
                    img[y * EW + x] = (acc / ws) as f32;
                }
            }
        }
        eq.push(img);
    }

    // Candidate signed permutations (all 48).
    let perms = [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]];
    let mut cands: Vec<Mat3> = Vec::new();
    for p in perms {
        for sg in 0..8 {
            let mut m = [[0.0; 3]; 3];
            for i in 0..3 {
                m[i][p[i]] = if sg >> i & 1 == 1 { -1.0 } else { 1.0 };
            }
            cands.push(m);
        }
    }

    let step = 3;
    let pairs: Vec<(usize, usize)> = (0..n_frames - step).step_by(2).map(|i| (i, i + step)).collect();
    let score = |m: &Mat3, offset_us: f64| -> f64 {
        let mut tot = 0.0;
        for &(a, b) in &pairs {
            let dr = integrate(&imu, m, frame_t(a) + offset_us, frame_t(b) + offset_us);
            tot += err(&eq[a], &eq[b], &dr);
        }
        tot / pairs.len() as f64
    };
    let identity = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    let base = {
        let mut t = 0.0;
        for &(a, b) in &pairs {
            t += err(&eq[a], &eq[b], &identity);
        }
        t / pairs.len() as f64
    };
    println!("no-rotation baseline error {base:.3}");
    let mut res: Vec<(f64, usize)> = cands.iter().enumerate().map(|(i, m)| (score(m, 0.0), i)).collect();
    res.sort_by(|a, b| a.0.total_cmp(&b.0));
    for &(e, i) in res.iter().take(5) {
        println!("{e:.3}  M={:?}", cands[i]);
    }
    let best = cands[res[0].1];
    for off in [-40e3, -20e3, -10e3, -5e3, 0.0, 5e3, 10e3, 20e3, 40e3] {
        println!("offset {:+6.1} ms: {:.3}", off / 1e3, score(&best, off));
    }
    for scale in [0.9, 0.95, 1.0, 1.05, 1.1] {
        let m = best.map(|r| r.map(|v| v * scale));
        println!("gyro scale {scale}: {:.3}", score(&m, 0.0));
    }
}

fn dir(x: f64, y: f64) -> Vec3 {
    let lon = (x / EW as f64 - 0.5) * 2.0 * std::f64::consts::PI;
    let lat = (0.5 - y / EH as f64) * std::f64::consts::PI;
    [lat.cos() * lon.sin(), -lat.sin(), lat.cos() * lon.cos()]
}

fn lookup(img: &[f32], d: Vec3) -> Option<f64> {
    let lon = d[0].atan2(d[2]);
    let lat = (-d[1]).clamp(-1.0, 1.0).asin();
    let x = (lon / (2.0 * std::f64::consts::PI) + 0.5) * EW as f64 - 0.5;
    let y = (0.5 - lat / std::f64::consts::PI) * EH as f64 - 0.5;
    bilinear(img, EW, EH, x.rem_euclid(EW as f64 - 1.0), y)
}

fn bilinear(img: &[f32], w: usize, h: usize, x: f64, y: f64) -> Option<f64> {
    if x < 0.0 || y < 0.0 || x >= (w - 1) as f64 || y >= (h - 1) as f64 {
        return None;
    }
    let (x0, y0) = (x as usize, y as usize);
    let (fx, fy) = (x - x0 as f64, y - y0 as f64);
    let p = |xx: usize, yy: usize| img[yy * w + xx] as f64;
    let v = (p(x0, y0) * (1.0 - fx) + p(x0 + 1, y0) * fx) * (1.0 - fy) + (p(x0, y0 + 1) * (1.0 - fx) + p(x0 + 1, y0 + 1) * fx) * fy;
    if v.is_nan() { None } else { Some(v) }
}

/// Body rotation from time a to b: R(b) = R(a) · ΔR, so image_b(d) = image_a(ΔR d).
fn integrate(imu: &[insv::imu::ImuSample], m: &Mat3, ta: f64, tb: f64) -> Mat3 {
    let mut r = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    for w in imu.windows(2) {
        let (t0, t1) = (w[0].t_us as f64, w[1].t_us as f64);
        let (lo, hi) = (t0.max(ta), t1.min(tb));
        if hi <= lo {
            continue;
        }
        let g = w[0].gyro.map(|v| (v as f64).to_radians());
        let wb = calib::apply(m, g);
        let dt = (hi - lo) / 1e6;
        r = calib::mul(r, exp_so3(wb.map(|v| v * dt)));
    }
    r
}

fn exp_so3(v: Vec3) -> Mat3 {
    let th = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if th < 1e-12 {
        return [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    }
    let k = v.map(|x| x / th);
    let (s, c) = th.sin_cos();
    let kx = [[0.0, -k[2], k[1]], [k[2], 0.0, -k[0]], [-k[1], k[0], 0.0]];
    std::array::from_fn(|i| {
        std::array::from_fn(|j| (if i == j { 1.0 } else { 0.0 }) + s * kx[i][j] + (1.0 - c) * (0..3).map(|l| kx[i][l] * kx[l][j]).sum::<f64>())
    })
}

fn err(a: &[f32], b: &[f32], dr: &Mat3) -> f64 {
    let (mut e, mut n) = (0.0, 0);
    for y in (8..EH - 8).step_by(2) {
        for x in (0..EW).step_by(2) {
            let d = dir(x as f64 + 0.5, y as f64 + 0.5);
            let vb = b[y * EW + x];
            if vb.is_nan() {
                continue;
            }
            if let Some(va) = lookup(a, calib::apply(dr, d)) {
                e += (va - vb as f64).abs();
                n += 1;
            }
        }
    }
    e / n.max(1) as f64
}
