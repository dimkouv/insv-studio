//! Keyframed framing: views pinned to moments of the recording, and the camera
//! move between them that playback and every export render.
//!
//! Each property of the view (direction, tilt, zoom, depth) follows its own
//! curve through the keyframes. [`Ease::Smooth`] curves are monotone cubic
//! Hermite splines: they start from rest at the first keyframe and settle at
//! the last, flow through the keyframes in between when the move carries on in
//! the same direction (easing to a stop only where it turns around), and never
//! overshoot a keyframe, so the view can't swing past where it was framed.

use insv_render::{Projection, View};

/// How the view moves from a keyframe to the next.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Ease {
    /// Eases in and out, flowing through keyframes that continue the move.
    #[default]
    Smooth,
    /// At a constant speed.
    Linear,
    /// Stays, then cuts to the next keyframe's view when it's reached.
    Hold,
}

impl Ease {
    pub const ALL: [Ease; 3] = [Ease::Smooth, Ease::Linear, Ease::Hold];

    pub fn name(self) -> &'static str {
        match self {
            Ease::Smooth => "smooth",
            Ease::Linear => "linear",
            Ease::Hold => "hold",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|e| e.name() == name)
    }
}

/// A view pinned to a frame of the recording.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Keyframe {
    /// Source frame.
    pub frame: usize,
    /// The framing there: always a perspective view (any depth), with yaw and
    /// tilt in [-180°, 180°).
    pub view: View,
    /// How the view moves on to the next keyframe.
    pub ease: Ease,
}

impl Keyframe {
    /// A keyframe framing `view` at `frame`. A 360° view becomes a normal
    /// view in the same direction, as exports render it.
    pub fn new(frame: usize, view: View, ease: Ease) -> Self {
        let mut view = match view.projection {
            Projection::Equirect => View { yaw: view.yaw, pitch: view.pitch, roll: view.roll, ..View::NORMAL },
            Projection::Perspective => view,
        };
        view.yaw = wrap(view.yaw as f64) as f32;
        view.roll = wrap(view.roll as f64) as f32;
        view.pitch = view.pitch.clamp(-90.0, 90.0);
        view.depth = view.depth.clamp(0.0, 1.0);
        let range = view.fov_range();
        view.fov = view.fov.clamp(*range.start(), *range.end());
        Self { frame, view, ease }
    }
}

/// Keyframes in time order, at most one per frame.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Keyframes(Vec<Keyframe>);

impl std::ops::Deref for Keyframes {
    type Target = [Keyframe];

    fn deref(&self) -> &[Keyframe] {
        &self.0
    }
}

impl FromIterator<Keyframe> for Keyframes {
    /// Sorted by frame; of keyframes on the same frame the last one is kept.
    fn from_iter<I: IntoIterator<Item = Keyframe>>(iter: I) -> Self {
        let mut keyframes: Vec<Keyframe> = iter.into_iter().collect();
        keyframes.reverse();
        keyframes.sort_by_key(|k| k.frame);
        keyframes.dedup_by_key(|k| k.frame);
        Self(keyframes)
    }
}

impl Keyframes {
    /// The keyframe on `frame`, if any.
    pub fn index_at(&self, frame: usize) -> Option<usize> {
        self.0.binary_search_by_key(&frame, |k| k.frame).ok()
    }

    /// The last keyframe before `frame`.
    pub fn before(&self, frame: usize) -> Option<usize> {
        self.0.partition_point(|k| k.frame < frame).checked_sub(1)
    }

    /// The first keyframe after `frame`.
    pub fn after(&self, frame: usize) -> Option<usize> {
        let i = self.0.partition_point(|k| k.frame <= frame);
        (i < self.0.len()).then_some(i)
    }

    /// Keys `view` at `frame`: a new keyframe (moving on smoothly), or the
    /// view of the one already there. Returns its index.
    pub fn set(&mut self, frame: usize, view: View) -> usize {
        match self.0.binary_search_by_key(&frame, |k| k.frame) {
            Ok(i) => {
                self.set_view(i, view);
                i
            }
            Err(i) => {
                self.0.insert(i, Keyframe::new(frame, view, Ease::default()));
                i
            }
        }
    }

    pub fn set_view(&mut self, index: usize, view: View) {
        let k = &mut self.0[index];
        *k = Keyframe::new(k.frame, view, k.ease);
    }

    pub fn set_ease(&mut self, index: usize, ease: Ease) {
        self.0[index].ease = ease;
    }

    pub fn remove(&mut self, index: usize) -> Keyframe {
        self.0.remove(index)
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    /// Moves keyframe `index` to `frame`, as close as it gets without
    /// reaching its neighbours (keyframes keep their order). Returns the
    /// frame it's on.
    pub fn move_to(&mut self, index: usize, frame: usize) -> usize {
        let lo = index.checked_sub(1).map_or(0, |p| self.0[p].frame + 1);
        let hi = self.0.get(index + 1).map_or(usize::MAX, |n| n.frame - 1);
        let frame = frame.clamp(lo, hi);
        self.0[index].frame = frame;
        frame
    }

    /// The view at source frame `t` (fractional frames interpolate too):
    /// the first keyframe's before it, the last one's after it. `None`
    /// without keyframes.
    pub fn view_at(&self, t: f64) -> Option<View> {
        let k = &self.0;
        let (first, last) = (k.first()?, k.last()?);
        if t <= first.frame as f64 {
            return Some(first.view);
        }
        if t >= last.frame as f64 {
            return Some(last.view);
        }
        // k[i].frame <= t < k[i + 1].frame
        let i = k.partition_point(|kf| kf.frame as f64 <= t) - 1;
        let a = &k[i];
        if t == a.frame as f64 || a.ease == Ease::Hold {
            return Some(a.view);
        }
        let eval = |value: fn(&View) -> f64, wraps: bool| Curve::around(k, i, value, wraps).at(t);
        let depth = eval(|v| v.depth as f64, false).clamp(0.0, 1.0) as f32;
        let view = View {
            projection: Projection::Perspective,
            yaw: wrap(eval(|v| v.yaw as f64, true)) as f32,
            pitch: eval(|v| v.pitch as f64, false).clamp(-90.0, 90.0) as f32,
            roll: wrap(eval(|v| v.roll as f64, true)) as f32,
            fov: a.view.fov,
            depth,
        };
        // Zoom in proportion: the image scale changes by the same factor every frame.
        Some(view.with_scale(eval(|v| (v.scale() as f64).ln(), false).exp() as f32))
    }
}

/// `angle` in [-180°, 180°).
fn wrap(angle: f64) -> f64 {
    (angle + 180.0).rem_euclid(360.0) - 180.0
}

/// One property's curve over the segment from keyframe `i` to `i + 1`, which
/// depends on the keyframes on either side: index 1 here is keyframe `i`.
struct Curve {
    /// Frames and values of keyframes `i - 1 ..= i + 2`, where they exist.
    t: [Option<f64>; 4],
    v: [f64; 4],
    /// How keyframes `i - 1 ..= i + 1` move on.
    ease: [Option<Ease>; 3],
}

impl Curve {
    fn around(k: &[Keyframe], i: usize, value: fn(&View) -> f64, wraps: bool) -> Self {
        // Local index j is keyframe i + j - 1.
        let kf = |j: usize| (i + j).checked_sub(1).and_then(|n| k.get(n));
        let mut t = [None; 4];
        let mut v = [0.0; 4];
        for (j, (t, v)) in t.iter_mut().zip(&mut v).enumerate() {
            if let Some(kf) = kf(j) {
                *t = Some(kf.frame as f64);
                *v = value(&kf.view);
            }
        }
        if wraps {
            // Take the shorter way round between consecutive keyframes.
            for j in 2..4 {
                v[j] = v[j - 1] + wrap(v[j] - v[j - 1]);
            }
            v[0] = v[1] - wrap(v[1] - v[0]);
        }
        let ease = std::array::from_fn(|j| kf(j).map(|k| k.ease));
        Self { t, v, ease }
    }

    /// Slope of the straight line from local keyframe `j` to `j + 1`.
    fn secant(&self, j: usize) -> Option<f64> {
        Some((self.v[j + 1] - self.v[j]) / (self.t[j + 1]? - self.t[j]?))
    }

    /// Slope of a smooth curve through local keyframe `j` (1 or 2), from its
    /// neighbours: the weighted harmonic mean of the slopes on either side,
    /// or flat where the move turns around (Fritsch–Butland).
    fn through(&self, j: usize) -> f64 {
        let slope = || {
            let (d0, d1) = (self.secant(j - 1)?, self.secant(j)?);
            if d0 * d1 <= 0.0 {
                return Some(0.0);
            }
            let (h0, h1) = (self.t[j]? - self.t[j - 1]?, self.t[j + 1]? - self.t[j]?);
            let (w0, w1) = (2.0 * h1 + h0, h1 + 2.0 * h0);
            Some((w0 + w1) / (w0 / d0 + w1 / d1))
        };
        slope().unwrap_or(0.0)
    }

    /// The value at frame `t`, within the segment.
    fn at(&self, t: f64) -> f64 {
        let (t0, t1) = (self.t[1].unwrap_or(t), self.t[2].unwrap_or(t));
        let (v0, v1) = (self.v[1], self.v[2]);
        let h = t1 - t0;
        if h <= 0.0 {
            return v0;
        }
        let u = ((t - t0) / h).clamp(0.0, 1.0);
        match self.ease[1] {
            Some(Ease::Hold) => return v0,
            Some(Ease::Linear) => return v0 + (v1 - v0) * u,
            _ => {}
        }
        // Leaving keyframe i: from rest after a cut or at the start, at the
        // incoming line's speed after a linear move, else smoothly through it.
        let m0 = match self.ease[0] {
            None | Some(Ease::Hold) => 0.0,
            Some(Ease::Linear) => self.secant(0).unwrap_or(0.0),
            Some(Ease::Smooth) => self.through(1),
        };
        // Arriving at keyframe i + 1: settling if it's the last or holds,
        // at the outgoing line's speed before a linear move, else smoothly.
        let m1 = match (self.t[3], self.ease[2]) {
            (None, _) | (_, Some(Ease::Hold) | None) => 0.0,
            (_, Some(Ease::Linear)) => self.secant(2).unwrap_or(0.0),
            (_, Some(Ease::Smooth)) => self.through(2),
        };
        let (m0, m1) = monotone(m0, m1, (v1 - v0) / h);
        let (u2, u3) = (u * u, u * u * u);
        v0 * (2.0 * u3 - 3.0 * u2 + 1.0) + h * m0 * (u3 - 2.0 * u2 + u) + v1 * (3.0 * u2 - 2.0 * u3) + h * m1 * (u3 - u2)
    }
}

/// End slopes for a cubic from one value to another that rises (or falls)
/// all the way, given the straight line's slope `d` (Fritsch–Carlson).
fn monotone(m0: f64, m1: f64, d: f64) -> (f64, f64) {
    if d == 0.0 {
        return (0.0, 0.0);
    }
    let (mut a, mut b) = ((m0 / d).max(0.0), (m1 / d).max(0.0));
    let r = a * a + b * b;
    if r > 9.0 {
        let tau = 3.0 / r.sqrt();
        a *= tau;
        b *= tau;
    }
    (a * d, b * d)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(frame: usize, yaw: f32, pitch: f32, fov: f32) -> Keyframe {
        Keyframe::new(frame, View { yaw, pitch, fov, ..View::NORMAL }, Ease::Smooth)
    }

    fn eased(mut k: Keyframe, ease: Ease) -> Keyframe {
        k.ease = ease;
        k
    }

    fn at(k: &Keyframes, t: f64) -> View {
        k.view_at(t).unwrap()
    }

    #[test]
    fn nothing_to_animate_without_keyframes() {
        assert_eq!(Keyframes::default().view_at(10.0), None);
        let one: Keyframes = [key(50, 30.0, -10.0, 80.0)].into_iter().collect();
        for t in [0.0, 50.0, 1e6] {
            assert_eq!(at(&one, t), one[0].view, "one keyframe holds everywhere");
        }
    }

    #[test]
    fn passes_through_every_keyframe_and_holds_outside() {
        let k: Keyframes = [key(0, 0.0, 0.0, 100.0), key(40, 60.0, -20.0, 60.0), key(100, 90.0, 10.0, 120.0)].into_iter().collect();
        for kf in k.iter() {
            assert_eq!(at(&k, kf.frame as f64), kf.view);
        }
        assert_eq!(at(&k, -5.0), k[0].view);
        assert_eq!(at(&k, 500.0), k[2].view);
    }

    #[test]
    fn starts_and_settles_gently() {
        let k: Keyframes = [key(0, 0.0, 0.0, 100.0), key(100, 80.0, 0.0, 100.0)].into_iter().collect();
        let yaw = |t| at(&k, t).yaw as f64;
        // Hardly moving right after the first keyframe and right before the last,
        // fastest in the middle.
        assert!(yaw(1.0) < 0.05 && 80.0 - yaw(99.0) < 0.05, "{} {}", yaw(1.0), yaw(99.0));
        assert!((yaw(50.0) - 40.0).abs() < 1e-3);
        assert!(yaw(51.0) - yaw(50.0) > yaw(11.0) - yaw(10.0));
    }

    /// Values along the curve, frame by frame.
    fn samples(k: &Keyframes, f: fn(&View) -> f64) -> Vec<f64> {
        let (a, b) = (k[0].frame, k[k.len() - 1].frame);
        (a..=b).map(|t| f(&at(k, t as f64))).collect()
    }

    #[test]
    fn never_overshoots_a_keyframe() {
        // Uneven spacing and big jumps, where a plain cubic spline would swing past.
        let k: Keyframes = [
            key(0, 0.0, 0.0, 100.0),
            key(10, 5.0, -85.0, 140.0),
            key(200, 6.0, -90.0, 30.0),
            key(210, 100.0, 90.0, 150.0),
            key(400, 100.0, 0.0, 20.0),
        ]
        .into_iter()
        .collect();
        for (name, f) in
            [("pitch", (|v: &View| v.pitch as f64) as fn(&View) -> f64), ("fov", |v: &View| v.fov as f64), ("yaw", |v: &View| v.yaw as f64)]
        {
            let s = samples(&k, f);
            for w in k.windows(2) {
                let (lo, hi) = {
                    let (a, b) = (f(&w[0].view), f(&w[1].view));
                    (a.min(b) - 1e-3, a.max(b) + 1e-3)
                };
                for t in w[0].frame..=w[1].frame {
                    let v = s[t - k[0].frame];
                    assert!((lo..=hi).contains(&v), "{name} at {t} is {v}, outside {lo}..{hi}");
                }
            }
        }
    }

    #[test]
    fn flows_through_keyframes_that_continue_the_move() {
        // A pan in one direction over three keyframes doesn't stop in the middle,
        // and its speed changes continuously there.
        let k: Keyframes = [key(0, 0.0, 0.0, 100.0), key(60, 50.0, 0.0, 100.0), key(100, 120.0, 0.0, 100.0)].into_iter().collect();
        let yaw = |t| at(&k, t).yaw as f64;
        let before = yaw(60.0) - yaw(59.999);
        let after = yaw(60.001) - yaw(60.0);
        assert!(before > 1e-3, "still moving at the middle keyframe");
        assert!((before - after).abs() < 1e-5, "smooth: {before} vs {after}");
        // Where the move turns around, it eases to a stop instead.
        let back: Keyframes = [key(0, 0.0, 0.0, 100.0), key(60, 50.0, 0.0, 100.0), key(100, 10.0, 0.0, 100.0)].into_iter().collect();
        let yaw = |t| at(&back, t).yaw as f64;
        assert!((yaw(60.0) - yaw(59.999)).abs() < 1e-6);
    }

    #[test]
    fn turns_the_short_way_round() {
        let k: Keyframes = [key(0, 170.0, 0.0, 100.0), key(100, -170.0, 0.0, 100.0)].into_iter().collect();
        let yaws = samples(&k, |v| v.yaw as f64);
        assert!(yaws.iter().all(|y| y.abs() >= 170.0 - 1e-3), "through 180°, not through 0°");
        // Keyframes store yaw in [-180°, 180°), however far the view was turned.
        let spun: Keyframes = [key(0, 725.0, 0.0, 100.0)].into_iter().collect();
        assert_eq!(spun[0].view.yaw, 5.0);
    }

    #[test]
    fn linear_moves_at_constant_speed_and_hold_cuts() {
        let k: Keyframes = [eased(key(0, 0.0, 0.0, 100.0), Ease::Linear), eased(key(100, 60.0, 0.0, 100.0), Ease::Hold), key(200, -30.0, 0.0, 100.0)]
            .into_iter()
            .collect();
        for t in [10.0, 25.0, 50.0, 90.0] {
            assert!((at(&k, t).yaw as f64 - 0.6 * t).abs() < 1e-3);
        }
        assert_eq!(at(&k, 150.0).yaw, 60.0);
        assert_eq!(at(&k, 199.9).yaw, 60.0);
        assert_eq!(at(&k, 200.0).yaw, -30.0);
    }

    #[test]
    fn zooms_in_proportion() {
        let k: Keyframes = [eased(key(0, 0.0, 0.0, 120.0), Ease::Linear), key(100, 0.0, 0.0, 30.0)].into_iter().collect();
        let scale = |t| at(&k, t).scale() as f64;
        // The image scale shrinks by the same factor every frame.
        let (r1, r2) = (scale(10.0) / scale(0.0), scale(90.0) / scale(80.0));
        assert!((r1 - r2).abs() < 1e-4, "{r1} vs {r2}");
    }

    #[test]
    fn morphs_from_planet_to_normal() {
        let k: Keyframes = [Keyframe::new(0, View::PLANET, Ease::Smooth), Keyframe::new(100, View::NORMAL, Ease::Smooth)].into_iter().collect();
        let mut last_depth = 1.0;
        for t in 0..=100 {
            let v = at(&k, t as f64);
            assert!(v.depth <= last_depth + 1e-6, "depth falls steadily");
            last_depth = v.depth;
            assert!(v.fov_range().contains(&v.fov) || (v.fov - v.fov_range().end()).abs() < 0.5, "valid field of view {} at {t}", v.fov);
            assert!((-90.0..=0.0).contains(&v.pitch));
        }
        assert_eq!(at(&k, 50.0).projection, Projection::Perspective);
    }

    #[test]
    fn editing() {
        let mut k = Keyframes::default();
        assert_eq!(k.set(100, View::NORMAL), 0);
        assert_eq!(k.set(20, View::PLANET), 0);
        assert_eq!(k.set(60, View::EQUIRECT), 1);
        assert_eq!(k[1].view.projection, Projection::Perspective, "360° keys as the normal view");
        assert_eq!(k.iter().map(|k| k.frame).collect::<Vec<_>>(), [20, 60, 100]);
        k.set_ease(1, Ease::Hold);
        assert_eq!(k.set(60, View { yaw: 10.0, ..View::NORMAL }), 1);
        assert_eq!((k[1].view.yaw, k[1].ease), (10.0, Ease::Hold), "re-keying keeps the ease");
        assert_eq!((k.index_at(60), k.index_at(61)), (Some(1), None));
        assert_eq!((k.before(60), k.after(60), k.before(20), k.after(100)), (Some(0), Some(2), None, None));
        assert_eq!(k.move_to(1, 500), 99, "stops before the next keyframe");
        assert_eq!(k.move_to(1, 0), 21);
        assert_eq!(k.remove(0).frame, 20);
        assert_eq!(k.len(), 2);
        let dup: Keyframes = [key(5, 1.0, 0.0, 90.0), key(5, 2.0, 0.0, 90.0)].into_iter().collect();
        assert_eq!((dup.len(), dup[0].view.yaw), (1, 2.0), "the later of two on one frame wins");
    }
}
