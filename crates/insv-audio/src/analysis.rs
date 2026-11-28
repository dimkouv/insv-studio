//! Song analysis: integrated loudness (BS.1770 / EBU R128), a waveform
//! overview and a beat grid (tempo + downbeat phase).

use crate::{CHANNELS, RATE};

/// Frames per waveform peak (10 ms).
pub const PEAK_BIN: usize = 480;

/// Peak absolute level per [`PEAK_BIN`] frames.
pub fn peaks(pcm: &[f32]) -> Vec<f32> {
    pcm.chunks(PEAK_BIN * CHANNELS as usize).map(|c| c.iter().fold(0f32, |m, s| m.max(s.abs()))).collect()
}

struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    z: [f64; 2],
}

impl Biquad {
    fn run(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

/// Integrated loudness in LUFS (BS.1770-4 K-weighting, 400 ms blocks with
/// 75% overlap, absolute and relative gating), at 48 kHz.
pub fn loudness(pcm: &[f32]) -> f32 {
    let k_weighting = || {
        [
            Biquad { b: [1.53512485958697, -2.69169618940638, 1.19839281085285], a: [-1.69065929318241, 0.73248077421585], z: [0.0; 2] },
            Biquad { b: [1.0, -2.0, 1.0], a: [-1.99004745483398, 0.99007225036621], z: [0.0; 2] },
        ]
    };
    let mut filters = [k_weighting(), k_weighting()];
    // Mean square per 100 ms step.
    let step = RATE as usize / 10;
    let mut steps = Vec::new();
    let mut acc = 0f64;
    for (i, frame) in pcm.as_chunks::<2>().0.iter().enumerate() {
        for (c, &s) in frame.iter().enumerate() {
            let [f1, f2] = &mut filters[c];
            let y = f2.run(f1.run(s as f64));
            acc += y * y;
        }
        if (i + 1) % step == 0 {
            steps.push(acc / step as f64);
            acc = 0.0;
        }
    }
    let blocks: Vec<f64> = steps.windows(4).map(|w| w.iter().sum::<f64>() / 4.0).collect();
    let lufs = |power: f64| -0.691 + 10.0 * power.max(1e-12).log10();
    let gated_mean = |threshold: f64| {
        let kept: Vec<f64> = blocks.iter().copied().filter(|&p| lufs(p) > threshold).collect();
        (!kept.is_empty()).then(|| kept.iter().sum::<f64>() / kept.len() as f64)
    };
    let Some(above_absolute) = gated_mean(-70.0) else { return -70.0 };
    let relative = lufs(above_absolute) - 10.0;
    lufs(gated_mean(relative).unwrap_or(above_absolute)) as f32
}

/// An evenly spaced beat grid.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BeatGrid {
    pub bpm: f64,
    /// Song time (seconds) of one downbeat (bar start).
    pub anchor: f64,
    pub beats_per_bar: u32,
}

impl BeatGrid {
    pub fn period(&self) -> f64 {
        60.0 / self.bpm
    }

    /// Beats within song times `[from, to)`: (time, is bar start).
    pub fn beats(&self, from: f64, to: f64) -> impl Iterator<Item = (f64, bool)> + use<> {
        let (p, anchor, bar) = (self.period(), self.anchor, self.beats_per_bar.max(1) as i64);
        let first = ((from - anchor) / p).ceil() as i64;
        (first..).map(move |k| (anchor + k as f64 * p, k.rem_euclid(bar) == 0)).take_while(move |&(t, _)| t < to)
    }

    /// The beat nearest song time `t` (bars only if `bars`).
    pub fn nearest(&self, t: f64, bars: bool) -> f64 {
        let p = self.period() * if bars { self.beats_per_bar.max(1) as f64 } else { 1.0 };
        self.anchor + ((t - self.anchor) / p).round() * p
    }
}

/// Onset-strength envelope frame rate (Hz).
const ENV_RATE: f64 = 100.0;
const HOP: usize = (RATE as f64 / ENV_RATE) as usize;
const ONSET_WINDOW: usize = 1024;

/// Detects tempo (60–200 BPM, preferring ~120) and the downbeat phase.
pub fn beat_grid(pcm: &[f32]) -> BeatGrid {
    let env = onset_envelope(pcm);
    let fallback = BeatGrid { bpm: 120.0, anchor: 0.0, beats_per_bar: 4 };
    if env.len() < 400 {
        return fallback;
    }

    // Tempo: autocorrelation of the envelope, with each lag's score summed
    // over its first harmonics and weighted towards 120 BPM.
    let lag_range = (ENV_RATE * 60.0 / 200.0) as usize..=(ENV_RATE * 60.0 / 60.0) as usize;
    let max_lag = *lag_range.end() * 4 + 2;
    let ac: Vec<f64> = (0..=max_lag).map(|lag| env.iter().zip(&env[lag.min(env.len())..]).map(|(a, b)| a * b).sum::<f64>()).collect();
    let score = |lag: f64| {
        let at = |l: f64| {
            let (i, f) = (l.floor() as usize, l.fract());
            if i + 1 >= ac.len() { 0.0 } else { ac[i] * (1.0 - f) + ac[i + 1] * f }
        };
        let bpm = 60.0 * ENV_RATE / lag;
        let weight = (-0.5 * ((bpm / 120.0).log2() / 0.9).powi(2)).exp();
        weight * (at(lag) + 0.5 * at(2.0 * lag) + 0.25 * at(4.0 * lag))
    };
    let best = lag_range.clone().max_by(|&a, &b| score(a as f64).total_cmp(&score(b as f64))).unwrap() as f64;
    // Refine to a tenth of a frame.
    let lag = (-10..=10).map(|d| best + d as f64 * 0.1).max_by(|&a, &b| score(a).total_cmp(&score(b))).unwrap();

    // Phase and exact period: the comb of beats collecting the most onset
    // energy. Over a whole song even a 0.01-frame period error drifts by
    // tens of milliseconds, so the period is refined jointly with the phase.
    let comb = |phase: f64, step: f64| {
        let mut sum = 0.0;
        let mut t = phase;
        while (t as usize) + 1 < env.len() {
            let (i, f) = (t as usize, t.fract());
            sum += env[i] * (1.0 - f) + env[i + 1] * f;
            t += step;
        }
        sum
    };
    let best_phase = |lag: f64| {
        let coarse = (0..(lag * 4.0) as usize).map(|i| i as f64 * 0.25).max_by(|&a, &b| comb(a, lag).total_cmp(&comb(b, lag))).unwrap();
        let fine = (-5..=5).map(|d| coarse + d as f64 * 0.05).max_by(|&a, &b| comb(a, lag).total_cmp(&comb(b, lag))).unwrap();
        (fine, comb(fine, lag))
    };
    let (lag, phase) = (-20..=20)
        .map(|d| lag + d as f64 * 0.01)
        .map(|l| (l, best_phase(l)))
        .max_by(|a, b| a.1.1.total_cmp(&b.1.1))
        .map(|(l, (p, _))| (l, p))
        .unwrap();
    // Downbeat: of the four beats in a bar, the one with the strongest comb of bars.
    let downbeat = (0..4).map(|j| phase + j as f64 * lag).max_by(|&a, &b| comb(a, lag * 4.0).total_cmp(&comb(b, lag * 4.0))).unwrap();
    // Envelope frames are stamped at their window's centre.
    let anchor = (downbeat + ONSET_WINDOW as f64 / 2.0 / HOP as f64) / ENV_RATE;
    BeatGrid { bpm: 60.0 * ENV_RATE / lag, anchor, beats_per_bar: 4 }
}

/// Spectral-flux onset strength at [`ENV_RATE`], mean-removed and rectified.
fn onset_envelope(pcm: &[f32]) -> Vec<f64> {
    const N: usize = ONSET_WINDOW;
    let hop = HOP;
    let frames = pcm.len() / 2;
    if frames < N {
        return Vec::new();
    }
    let window: Vec<f64> = (0..N).map(|i| 0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / N as f64).cos()).collect();
    let fft = Fft::new(N);
    let (mut re, mut im) = (vec![0.0; N], vec![0.0; N]);
    let mut prev = vec![0.0; N / 2];
    let mut flux = Vec::with_capacity(frames / hop);
    for start in (0..frames - N).step_by(hop) {
        for i in 0..N {
            let j = 2 * (start + i);
            re[i] = (pcm[j] + pcm[j + 1]) as f64 * 0.5 * window[i];
            im[i] = 0.0;
        }
        fft.run(&mut re, &mut im);
        let mut f = 0.0;
        // Up to ~8 kHz, log-compressed magnitudes.
        for k in 1..N / 6 {
            let mag = (1.0 + 100.0 * (re[k] * re[k] + im[k] * im[k]).sqrt()).ln();
            f += (mag - prev[k]).max(0.0);
            prev[k] = mag;
        }
        flux.push(f);
    }
    // Subtract a moving average (~0.5 s) to keep only the peaks.
    let half = (ENV_RATE * 0.25) as usize;
    let mut prefix = vec![0.0; flux.len() + 1];
    for (i, f) in flux.iter().enumerate() {
        prefix[i + 1] = prefix[i] + f;
    }
    (0..flux.len())
        .map(|i| {
            let (a, b) = (i.saturating_sub(half), (i + half + 1).min(flux.len()));
            (flux[i] - (prefix[b] - prefix[a]) / (b - a) as f64).max(0.0)
        })
        .collect()
}

/// In-place radix-2 FFT.
struct Fft {
    n: usize,
    twiddles: Vec<(f64, f64)>,
}

impl Fft {
    fn new(n: usize) -> Self {
        let twiddles = (0..n / 2).map(|k| {
            let a = -std::f64::consts::TAU * k as f64 / n as f64;
            (a.cos(), a.sin())
        });
        Self { n, twiddles: twiddles.collect() }
    }

    fn run(&self, re: &mut [f64], im: &mut [f64]) {
        let n = self.n;
        let bits = n.trailing_zeros();
        for i in 0..n {
            let j = i.reverse_bits() >> (usize::BITS - bits);
            if j > i {
                re.swap(i, j);
                im.swap(i, j);
            }
        }
        let mut len = 2;
        while len <= n {
            let step = n / len;
            for start in (0..n).step_by(len) {
                for k in 0..len / 2 {
                    let (wr, wi) = self.twiddles[k * step];
                    let (a, b) = (start + k, start + k + len / 2);
                    let (xr, xi) = (re[b] * wr - im[b] * wi, re[b] * wi + im[b] * wr);
                    re[b] = re[a] - xr;
                    im[b] = im[a] - xi;
                    re[a] += xr;
                    im[a] += xi;
                }
            }
            len *= 2;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A click track: short decaying noise bursts every beat, louder on bars.
    fn clicks(bpm: f64, offset: f64, seconds: f64) -> Vec<f32> {
        let n = (seconds * RATE as f64) as usize;
        let period = 60.0 / bpm * RATE as f64;
        let mut pcm = vec![0f32; n * 2];
        let mut seed = 1u32;
        let mut k = 0;
        loop {
            let start = (offset * RATE as f64 + k as f64 * period) as usize;
            if start >= n {
                break;
            }
            let amp = if k % 4 == 0 { 0.9 } else { 0.4 };
            for i in 0..2400.min(n - start) {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let noise = (seed >> 9) as f32 / (1 << 23) as f32 - 1.0;
                let s = noise * amp * (-(i as f32) / 300.0).exp();
                pcm[2 * (start + i)] = s;
                pcm[2 * (start + i) + 1] = s;
            }
            k += 1;
        }
        pcm
    }

    #[test]
    fn finds_tempo_and_downbeat() {
        for (bpm, offset) in [(128.0, 0.31), (95.0, 1.1), (150.0, 0.05)] {
            let grid = beat_grid(&clicks(bpm, offset, 30.0));
            assert!((grid.bpm - bpm).abs() < 0.5, "{bpm}: got {}", grid.bpm);
            // The anchor sits on a bar (every 4th click from `offset`).
            let bar = 4.0 * 60.0 / bpm;
            let off = ((grid.anchor - offset) / bar).round() * bar + offset - grid.anchor;
            assert!(off.abs() < 0.02, "{bpm}: anchor {} vs bars at {offset} + k·{bar}", grid.anchor);
        }
    }

    #[test]
    fn full_scale_sine_is_about_minus_3_lufs() {
        let pcm: Vec<f32> = (0..RATE as usize * 5)
            .flat_map(|i| {
                let s = (i as f32 * 997.0 * std::f32::consts::TAU / RATE as f32).sin();
                [s, s]
            })
            .collect();
        // BS.1770: a 0 dBFS 1 kHz sine reads −3 LUFS per channel, so 0 LUFS in both.
        let l = loudness(&pcm);
        assert!((l - 0.0).abs() < 0.3, "{l}");
    }

    #[test]
    fn grid_iterates_beats_and_bars() {
        let g = BeatGrid { bpm: 120.0, anchor: 1.0, beats_per_bar: 4 };
        let beats: Vec<_> = g.beats(0.0, 3.0).collect();
        assert_eq!(beats.first(), Some(&(0.0, false)));
        assert!(beats.contains(&(1.0, true)) && beats.contains(&(2.5, false)) && beats.contains(&(3.0 - 0.5, false)));
        assert_eq!(g.nearest(2.8, true), 3.0);
        assert_eq!(g.nearest(2.2, false), 2.0);
    }
}
