use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use insv::Insv;

pub fn run(path: &Path, ranges: &[String], out: Option<PathBuf>) -> Result<()> {
    let file = Insv::open(path)?;
    let fps = file.video_tracks().next().map(|t| t.samples.len() as f64 / t.duration_s()).context("no video track")?;
    let out = out.unwrap_or_else(|| path.parent().unwrap_or(Path::new(".")).join("trimmed"));
    for r in ranges {
        let (a, b) = parse_range(r)?;
        let t = std::time::Instant::now();
        let o = insv::trim::trim(&file, (a * fps).round() as usize, (b * fps).round() as usize, &out)?;
        println!(
            "{r}: frames {}..{} ({:.2}s–{:.2}s) → {} ({:.1} MB) in {:.0?}",
            o.start_frame,
            o.end_frame,
            o.start_frame as f64 / fps,
            o.end_frame as f64 / fps,
            o.path.display(),
            o.bytes as f64 / 1e6,
            t.elapsed()
        );
    }
    Ok(())
}

/// `START-END` in seconds.
pub fn parse_range(r: &str) -> Result<(f64, f64)> {
    let (a, b) = r.split_once('-').with_context(|| format!("range {r:?} is not START-END"))?;
    let (a, b) = (parse_time(a)?, parse_time(b)?);
    if b <= a {
        bail!("range {r:?} ends before it starts");
    }
    Ok((a, b))
}

/// Seconds as `12.5`, `1:05` or `1:02:03.5`.
pub fn parse_time(s: &str) -> Result<f64> {
    s.trim().split(':').try_fold(0.0, |acc, part| Ok(acc * 60.0 + part.parse::<f64>().with_context(|| format!("bad time {s:?}"))?))
}
