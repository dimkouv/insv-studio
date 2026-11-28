//! CPU reference stitcher: one frame → equirectangular image. The real-time
//! path will run the same maths in a GPU shader; this exists to validate the
//! lens model and orientation conventions.

use std::{f64::consts::PI, path::Path, process::Command};

use anyhow::{Context, Result, bail};
use insv::{
    Insv,
    calib::{self, Lens, MAX_THETA_DEG, Mat3},
};
use rayon::prelude::*;

/// Lenses cross-fade over `[MAX_THETA - BLEND_MARGIN - BLEND_WIDTH, MAX_THETA - BLEND_MARGIN]`.
const BLEND_MARGIN_DEG: f64 = 5.0;
const BLEND_WIDTH_DEG: f64 = 10.0;

struct Image {
    w: usize,
    h: usize,
    rgb: Vec<u8>,
}

impl Image {
    fn sample(&self, x: f64, y: f64) -> Option<[f32; 3]> {
        let (x, y) = (x - 0.5, y - 0.5);
        if x < 0.0 || y < 0.0 || x >= (self.w - 1) as f64 || y >= (self.h - 1) as f64 {
            return None;
        }
        let (x0, y0) = (x as usize, y as usize);
        let (fx, fy) = ((x - x0 as f64) as f32, (y - y0 as f64) as f32);
        let px = |xx: usize, yy: usize, c: usize| self.rgb[(yy * self.w + xx) * 3 + c] as f32;
        Some(std::array::from_fn(|c| {
            let top = px(x0, y0, c) * (1.0 - fx) + px(x0 + 1, y0, c) * fx;
            let bot = px(x0, y0 + 1, c) * (1.0 - fx) + px(x0 + 1, y0 + 1, c) * fx;
            top * (1.0 - fy) + bot * fy
        }))
    }
}

fn decode_frame(path: &Path, track: usize, time: f64, w: usize, h: usize) -> Result<Image> {
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-ss", &time.to_string(), "-i"])
        .arg(path)
        .args(["-map", &format!("0:v:{track}"), "-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgb24", "-"])
        .output()
        .context("running ffmpeg")?;
    if !out.status.success() || out.stdout.len() != w * h * 3 {
        bail!("ffmpeg failed to decode track {track}: {}", String::from_utf8_lossy(&out.stderr));
    }
    Ok(Image { w, h, rgb: out.stdout })
}

pub fn run(path: &Path, time: f64, width: u32, out: &Path) -> Result<()> {
    let f = Insv::open(path)?;
    let calib = f.meta.calibration.clone().context("file has no lens calibration")?;
    let tracks: Vec<_> = f.video_tracks().cloned().collect();
    if tracks.len() != 2 {
        bail!("expected 2 video tracks, found {}", tracks.len());
    }

    let t0 = std::time::Instant::now();
    let frames = std::thread::scope(|s| {
        let handles: Vec<_> =
            tracks.iter().enumerate().map(|(i, t)| s.spawn(move || decode_frame(path, i, time, t.width as usize, t.height as usize))).collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect::<Result<Vec<_>>>()
    })?;
    let t_decode = t0.elapsed();

    let lenses: Vec<(&Lens, Mat3, f64, &Image)> =
        calib.lenses.iter().enumerate().map(|(i, l)| (l, l.body_to_lens(i), frames[i].w as f64 / l.sensor_size, &frames[i])).collect();

    let (w, h) = (width as usize, width as usize / 2);
    let mut rgb = vec![0u8; w * h * 3];
    let t1 = std::time::Instant::now();
    rgb.par_chunks_mut(w * 3).enumerate().for_each(|(y, row)| {
        let lat = (0.5 - (y as f64 + 0.5) / h as f64) * PI;
        for x in 0..w {
            let lon = ((x as f64 + 0.5) / w as f64 - 0.5) * 2.0 * PI;
            let dir = [lat.cos() * lon.sin(), -lat.sin(), lat.cos() * lon.cos()];
            let (mut acc, mut wsum) = ([0f32; 3], 0f32);
            for &(lens, rot, scale, img) in &lenses {
                let d = calib::apply(&rot, dir);
                let theta = d[2].clamp(-1.0, 1.0).acos().to_degrees();
                let weight = ((MAX_THETA_DEG - BLEND_MARGIN_DEG - theta) / BLEND_WIDTH_DEG).clamp(0.0, 1.0) as f32;
                if weight <= 0.0 {
                    continue;
                }
                let (u, v) = lens.project(d);
                if let Some(c) = img.sample((u + 0.5) * scale, (v + 0.5) * scale) {
                    acc.iter_mut().zip(c).for_each(|(a, c)| *a += c * weight);
                    wsum += weight;
                }
            }
            if wsum > 0.0 {
                for c in 0..3 {
                    row[x * 3 + c] = (acc[c] / wsum).round() as u8;
                }
            }
        }
    });
    let t_stitch = t1.elapsed();

    image::save_buffer(out, &rgb, w as u32, h as u32, image::ExtendedColorType::Rgb8)?;
    println!("decode {t_decode:.2?}, stitch {t_stitch:.2?} ({w}x{h}) → {}", out.display());
    Ok(())
}
