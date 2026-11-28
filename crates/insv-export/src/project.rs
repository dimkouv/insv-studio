//! The edit of one clip: segments to keep, how they're joined, the
//! soundtrack and the keyframed framing. Persisted next to the media file
//! (`<file>.insv.segments`) so it survives restarts and the CLI renders
//! exactly what the editor shows.
//!
//! Format: one `start end` frame pair per line, then `key value` lines, with
//! one `keyframe frame yaw pitch roll fov depth ease` line per keyframe.

use std::path::{Path, PathBuf};

use insv_audio::BeatGrid;

use insv_render::View;

use crate::{
    Transition,
    keyframes::{Ease, Keyframe, Keyframes},
};

/// Frames `[start, end)`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Segment {
    pub start: usize,
    pub end: usize,
}

impl Segment {
    pub fn contains(&self, frame: usize) -> bool {
        (self.start..self.end).contains(&frame)
    }

    pub fn len(&self) -> usize {
        self.end - self.start
    }

    pub fn is_empty(&self) -> bool {
        self.start >= self.end
    }
}

#[derive(Clone, PartialEq, Debug)]
pub struct Music {
    pub path: PathBuf,
    /// Song time (seconds) playing at the start of the sequence; negative when
    /// the song starts after the sequence does.
    pub start: f64,
    /// 1.0 = the platforms' playback level (−14 LUFS).
    pub volume: f32,
    /// Beat grid, once detected or corrected by hand.
    pub grid: Option<BeatGrid>,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Project {
    pub segments: Vec<Segment>,
    pub transition: Transition,
    pub transition_s: f32,
    pub music: Option<Music>,
    /// Camera audio level; 1.0 = as recorded.
    pub original_volume: f32,
    /// The framing over time, when it's keyframed.
    pub keyframes: Keyframes,
}

impl Default for Project {
    fn default() -> Self {
        Self {
            segments: Vec::new(),
            transition: Transition::Crossfade,
            transition_s: 0.5,
            music: None,
            original_volume: 1.0,
            keyframes: Keyframes::default(),
        }
    }
}

pub fn sidecar_path(media: &Path) -> PathBuf {
    let mut name = media.file_name().unwrap_or_default().to_os_string();
    name.push(".segments");
    media.with_file_name(name)
}

/// Where the edit of `media` is kept when the sidecar can't be written next
/// to it (a read-only card or folder): `$XDG_DATA_HOME/insv-studio/projects/
/// <name>-<hash of the full path>.segments`.
pub fn fallback_path(media: &Path) -> Option<PathBuf> {
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))?;
    let full = std::fs::canonicalize(media).unwrap_or_else(|_| media.to_path_buf());
    // FNV-1a: stable across runs and Rust versions, unlike `DefaultHasher`.
    let hash = full.as_os_str().as_encoded_bytes().iter().fold(0xcbf29ce484222325u64, |h, &b| (h ^ b as u64).wrapping_mul(0x100000001b3));
    let name = media.file_name().unwrap_or_default().to_string_lossy();
    Some(data.join("insv-studio/projects").join(format!("{name}-{hash:016x}.segments")))
}

/// Writes `text` to `path`, or removes it when `text` is empty.
fn write_or_remove(path: &Path, text: &str) -> std::io::Result<()> {
    let result = if text.is_empty() { std::fs::remove_file(path) } else { std::fs::write(path, text) };
    match result {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        r => r,
    }
}

impl Transition {
    pub fn name(self) -> &'static str {
        match self {
            Transition::Cut => "cut",
            Transition::Crossfade => "crossfade",
            Transition::FadeBlack => "fade",
        }
    }

    pub fn from_name(s: &str) -> Option<Self> {
        [Transition::Cut, Transition::Crossfade, Transition::FadeBlack].into_iter().find(|t| t.name() == s)
    }
}

impl Project {
    /// Loads the edit of `media` (its sidecar, else the fallback copy); an
    /// empty project if there is none.
    pub fn load(media: &Path) -> Self {
        let text = std::fs::read_to_string(sidecar_path(media))
            .or_else(|_| fallback_path(media).map_or(Ok(String::new()), std::fs::read_to_string))
            .unwrap_or_default();
        Self::parse(&text)
    }

    fn parse(text: &str) -> Self {
        let mut p = Project::default();
        let mut music: Option<Music> = None;
        let mut keyframes = Vec::new();
        for line in text.lines() {
            let line = line.trim();
            let (key, value) = line.split_once(' ').map_or((line, ""), |(k, v)| (k, v.trim()));
            let num = |v: &str| v.parse::<f64>().ok();
            match key {
                "transition" => {
                    let mut it = value.split_whitespace();
                    if let Some(t) = it.next().and_then(Transition::from_name) {
                        p.transition = t;
                    }
                    if let Some(s) = it.next().and_then(|s| s.parse().ok()) {
                        p.transition_s = s;
                    }
                }
                "music" if !value.is_empty() => {
                    music = Some(Music { path: PathBuf::from(value), start: 0.0, volume: 1.0, grid: None });
                }
                "music_start" => {
                    if let (Some(m), Some(v)) = (&mut music, num(value)) {
                        m.start = v;
                    }
                }
                "music_volume" => {
                    if let (Some(m), Some(v)) = (&mut music, num(value)) {
                        m.volume = v as f32;
                    }
                }
                "beat_grid" => {
                    let v: Vec<f64> = value.split_whitespace().filter_map(num).collect();
                    if let (Some(m), [bpm, anchor, ..]) = (&mut music, v.as_slice())
                        && *bpm > 0.0
                    {
                        m.grid = Some(BeatGrid { bpm: *bpm, anchor: *anchor, beats_per_bar: v.get(2).map_or(4, |&b| b as u32) });
                    }
                }
                "original_volume" => {
                    if let Some(v) = num(value) {
                        p.original_volume = v as f32;
                    }
                }
                "keyframe" => {
                    let mut it = value.split_whitespace();
                    let frame = it.next().and_then(|f| f.parse::<usize>().ok());
                    let v: Vec<f32> = it.by_ref().take(5).filter_map(|n| n.parse().ok()).filter(|n: &f32| n.is_finite()).collect();
                    let ease = it.next().and_then(Ease::from_name).unwrap_or_default();
                    if let (Some(frame), &[yaw, pitch, roll, fov, depth]) = (frame, v.as_slice()) {
                        keyframes.push(Keyframe::new(frame, View { yaw, pitch, roll, fov, depth, ..View::NORMAL }, ease));
                    }
                }
                _ => {
                    if let (Some(a), Some(b)) = (key.parse::<usize>().ok(), value.parse::<usize>().ok())
                        && a < b
                    {
                        p.segments.push(Segment { start: a, end: b });
                    }
                }
            }
        }
        p.music = music;
        p.keyframes = keyframes.into_iter().collect();
        p.segments.sort_by_key(|s| s.start);
        p
    }

    fn to_text(&self) -> String {
        let mut text: String = self.segments.iter().map(|s| format!("{} {}\n", s.start, s.end)).collect();
        let default = Project::default();
        if (self.transition, self.transition_s) != (default.transition, default.transition_s) {
            text += &format!("transition {} {}\n", self.transition.name(), self.transition_s);
        }
        if let Some(m) = &self.music {
            text += &format!("music {}\nmusic_start {:.4}\nmusic_volume {}\n", m.path.display(), m.start, m.volume);
            if let Some(g) = m.grid {
                text += &format!("beat_grid {:.4} {:.4} {}\n", g.bpm, g.anchor, g.beats_per_bar);
            }
        }
        if self.original_volume != default.original_volume {
            text += &format!("original_volume {}\n", self.original_volume);
        }
        for k in self.keyframes.iter() {
            let v = k.view;
            text += &format!("keyframe {} {} {} {} {} {} {}\n", k.frame, v.yaw, v.pitch, v.roll, v.fov, v.depth, k.ease.name());
        }
        text
    }

    /// Writes the sidecar of `media` (removes it when there's nothing to
    /// keep). Where that isn't possible (read-only card or folder), the
    /// edit goes to [`fallback_path`] instead.
    pub fn save(&self, media: &Path) -> std::io::Result<()> {
        let text = if *self == Project::default() { String::new() } else { self.to_text() };
        let fallback = fallback_path(media);
        match write_or_remove(&sidecar_path(media), &text) {
            Ok(()) => {
                // The sidecar is authoritative again; drop any older fallback copy.
                if let Some(f) = &fallback {
                    let _ = write_or_remove(f, "");
                }
                Ok(())
            }
            Err(e) => {
                let Some(f) = fallback else { return Err(e) };
                if let Some(dir) = f.parent() {
                    std::fs::create_dir_all(dir)?;
                }
                write_or_remove(&f, &text)
            }
        }
    }

    /// Adds `[a, b)`, merging with any segments it overlaps or touches.
    pub fn add_segment(&mut self, a: usize, b: usize) {
        let (mut start, mut end) = (a.min(b), a.max(b));
        if start == end {
            return;
        }
        self.segments.retain(|s| {
            let overlaps = s.start <= end && start <= s.end;
            if overlaps {
                start = start.min(s.start);
                end = end.max(s.end);
            }
            !overlaps
        });
        self.segments.push(Segment { start, end });
        self.segments.sort_by_key(|s| s.start);
    }

    pub fn segment_at(&self, frame: usize) -> Option<usize> {
        self.segments.iter().position(|s| s.contains(frame))
    }

    pub fn ranges(&self) -> Vec<std::ops::Range<usize>> {
        self.segments.iter().map(|s| s.start..s.end).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn read_only_folders_keep_the_edit_elsewhere() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("insv-project-test-{}", std::process::id()));
        let (media_dir, data) = (base.join("card"), base.join("data"));
        std::fs::create_dir_all(&media_dir).unwrap();
        let media = media_dir.join("VID_1.insv");
        std::fs::write(&media, b"").unwrap();
        // SAFETY: tests in this module don't read XDG_DATA_HOME concurrently.
        unsafe { std::env::set_var("XDG_DATA_HOME", &data) };
        std::fs::set_permissions(&media_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        if std::fs::write(media_dir.join("probe"), b"").is_ok() {
            eprintln!("permissions aren't enforced (running as root?); skipping");
            let _ = std::fs::remove_dir_all(&base);
            return;
        }

        let mut p = Project::default();
        p.add_segment(10, 20);
        p.save(&media).unwrap();
        assert!(!sidecar_path(&media).exists());
        assert!(fallback_path(&media).unwrap().exists());
        assert_eq!(Project::load(&media).segments, p.segments);

        // Writable again: the sidecar takes over and the fallback copy goes away.
        std::fs::set_permissions(&media_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        p.add_segment(30, 40);
        p.save(&media).unwrap();
        assert!(sidecar_path(&media).exists());
        assert!(!fallback_path(&media).unwrap().exists());
        assert_eq!(Project::load(&media).segments, p.segments);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn add_merges_overlapping_and_sorts() {
        let mut p = Project::default();
        p.add_segment(100, 200);
        p.add_segment(10, 50);
        p.add_segment(180, 250);
        p.add_segment(300, 260);
        assert_eq!(p.segments, vec![Segment { start: 10, end: 50 }, Segment { start: 100, end: 250 }, Segment { start: 260, end: 300 }]);
    }

    #[test]
    fn round_trips_and_reads_old_sidecars() {
        let old = Project::parse("17 117\n382 481\n");
        assert_eq!(old.segments.len(), 2);
        assert_eq!(old.music, None);

        let mut p = old.clone();
        p.transition = Transition::FadeBlack;
        p.transition_s = 0.8;
        p.original_volume = 0.0;
        p.music = Some(Music {
            path: "/music/a song.mp3".into(),
            start: -1.25,
            volume: 0.9,
            grid: Some(BeatGrid { bpm: 124.5, anchor: 0.317, beats_per_bar: 4 }),
        });
        assert_eq!(Project::parse(&p.to_text()), p);
    }

    #[test]
    fn keyframes_round_trip_exactly() {
        let mut p = Project::default();
        p.keyframes.set(300, View { yaw: -37.123_456, pitch: -12.5, roll: 3.25, fov: 87.654_32, ..View::NORMAL });
        p.keyframes.set(10, View::PLANET);
        let i = p.keyframes.set(120, View { depth: 0.333_333_34, ..View::PLANET }.with_depth(0.333_333_34));
        p.keyframes.set_ease(i, Ease::Hold);
        let text = p.to_text();
        assert_eq!(Project::parse(&text), p, "{text}");
        // Lines this version can't read are skipped; a missing ease is smooth.
        let q = Project::parse("keyframe 5 1 2 3 90 0\nkeyframe 7 1 2 x 90 0 hold\nkeyframe nan\n");
        assert_eq!(q.keyframes.len(), 1);
        assert_eq!((q.keyframes[0].frame, q.keyframes[0].ease, q.keyframes[0].view.fov), (5, Ease::Smooth, 90.0));
    }
}
