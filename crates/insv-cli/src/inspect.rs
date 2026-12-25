use std::path::Path;

use anyhow::Result;
use insv::{Insv, trailer};

pub fn run(path: &Path, raw_meta: bool) -> Result<()> {
    let t0 = std::time::Instant::now();
    let f = Insv::open(path)?;
    let imu = f.imu()?;
    let exposures = [f.exposures(0)?, f.exposures(1)?];
    let elapsed = t0.elapsed();

    let m = &f.meta;
    println!("{} — {} (serial {}, firmware {})", path.display(), m.camera, m.serial, m.firmware);
    println!("  recorded {}  as {}", m.created, m.original_path.as_deref().unwrap_or("?"));

    println!("\nTracks");
    for t in &f.tracks {
        let fps = t.samples.len() as f64 / t.duration_s();
        println!(
            "  #{} {} {:<8} {:>4}x{:<4} {:>5} samples  {:6.3}s  {:6.3} /s  ({})",
            t.id,
            fourcc(&t.handler),
            fourcc(&t.codec),
            t.width,
            t.height,
            t.samples.len(),
            t.duration_s(),
            fps,
            t.handler_name
        );
    }

    let tr = &f.trailer;
    println!("\nTrailer v{} at offset {}, {} bytes", tr.version, tr.start, tr.len);
    for r in &tr.records {
        println!("  0x{:02x} fmt {} {:>10} bytes  {}", r.id, r.format, r.len, trailer::record_name(r.id));
    }

    println!("\nCalibration");
    if let Some(c) = &m.crop {
        println!("  video shows {}x{} of the sensor's {}x{}, offset {:?}", c.size.0, c.size.1, c.source.0, c.source.1, c.offset);
    }
    match &m.calibration {
        Some(c) => {
            for (i, l) in c.lenses.iter().enumerate() {
                println!(
                    "  lens {i}: xi {} f ({:.2}, {:.2}) c ({:.2}, {:.2}) rot {:?}° t {:?} m k {:?} p {:?}",
                    l.xi, l.fx, l.fy, l.cx, l.cy, l.rotation_deg, l.translation_m, l.k, l.p
                );
            }
        }
        None => println!("  (not found){}", m.offset.as_deref().map(|o| format!("; legacy offset {o}")).unwrap_or_default()),
    }

    println!("\nTiming (camera clock)");
    if let (Some(a), Some(b)) = (m.first_frame_us, m.last_frame_us) {
        println!("  frames {}..{} µs ({:.3}s), {} frames", a, b, (b - a) as f64 / 1e6, m.frame_count.unwrap_or(0));
    }
    for (i, e) in exposures.iter().enumerate() {
        let Some(first) = m.first_frame_us else { break };
        let preroll = e.iter().take_while(|x| x.t_us < first).count();
        let shutter: Vec<f64> = e.iter().map(|x| x.exposure_s).collect();
        let (lo, hi) = shutter.iter().fold((f64::MAX, 0f64), |(lo, hi), &s| (lo.min(s), hi.max(s)));
        println!("  lens {i} exposures: {} ({preroll} pre-roll), shutter 1/{:.0}..1/{:.0}s", e.len(), 1.0 / hi, 1.0 / lo);
    }

    if let (Some(first), Some(last)) = (imu.first(), imu.last()) {
        let n = imu.len() as f64;
        let rate = (n - 1.0) / ((last.t_us - first.t_us) as f64 / 1e6);
        let mut mags: Vec<f32> = imu.iter().map(|s| norm(s.accel)).collect();
        mags.sort_by(f32::total_cmp);
        let gyro_mean: Vec<f64> = (0..3).map(|k| imu.iter().map(|s| s.gyro[k] as f64).sum::<f64>() / n).collect();
        let gyro_peak = imu.iter().map(|s| norm(s.gyro)).fold(0f32, f32::max);
        println!("\nIMU: {} samples at {rate:.1} Hz, {}..{} µs, range ±{}g / ±{}°/s", imu.len(), first.t_us, last.t_us, m.imu_range.0, m.imu_range.1);
        println!("  |accel| median {:.3} g (expect ≈1.0)", mags[mags.len() / 2]);
        println!("  gyro mean {:.2?} °/s, peak {:.1} °/s", gyro_mean, gyro_peak);
    }

    println!("\nparsed in {elapsed:.2?}");

    if raw_meta {
        let mut s = String::new();
        insv::meta::dump(f.record(trailer::ID_METADATA).unwrap_or_default(), 2, &mut s);
        println!("\nRaw metadata\n{s}");
    }
    Ok(())
}

fn fourcc(b: &[u8; 4]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn norm(v: [f32; 3]) -> f32 {
    (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt()
}
