//! The project being edited, saved next to the media file after every
//! change, with undo / redo for the session.

use std::path::PathBuf;

pub use insv_export::project::{Music, Project, Segment};

/// Undo steps kept.
const HISTORY: usize = 200;

pub struct Edit {
    pub project: Project,
    media: PathBuf,
    undo: Vec<Project>,
    redo: Vec<Project>,
    /// State before the gesture (drag) in progress, if any.
    gesture: Option<Project>,
    /// Bumped on every change, including live ones during a gesture.
    pub revision: u64,
}

impl Edit {
    pub fn load(media: PathBuf) -> Self {
        Self { project: Project::load(&media), media, undo: Vec::new(), redo: Vec::new(), gesture: None, revision: 0 }
    }

    fn save(&self) {
        if let Err(e) = self.project.save(&self.media) {
            eprintln!("saving {}: {e}", insv_export::project::sidecar_path(&self.media).display());
        }
    }

    fn commit(&mut self, before: Project) {
        if before != self.project {
            self.undo.push(before);
            if self.undo.len() > HISTORY {
                self.undo.remove(0);
            }
            self.redo.clear();
            self.save();
        }
    }

    /// One undoable change.
    pub fn change(&mut self, f: impl FnOnce(&mut Project)) {
        let before = self.project.clone();
        f(&mut self.project);
        self.revision += 1;
        self.commit(before);
    }

    /// A change that isn't worth an undo step (e.g. filling in a detected
    /// beat grid).
    pub fn quiet(&mut self, f: impl FnOnce(&mut Project)) {
        f(&mut self.project);
        self.revision += 1;
        self.save();
    }

    /// Starts a gesture: changes made through [`Edit::live`] until
    /// [`Edit::end_gesture`] form one undo step.
    pub fn begin_gesture(&mut self) {
        if self.gesture.is_none() {
            self.gesture = Some(self.project.clone());
        }
    }

    /// The project as it was when the current gesture began.
    pub fn gesture_start(&self) -> Option<&Project> {
        self.gesture.as_ref()
    }

    /// A change within a gesture.
    pub fn live(&mut self, f: impl FnOnce(&mut Project)) {
        f(&mut self.project);
        self.revision += 1;
    }

    pub fn end_gesture(&mut self) {
        if let Some(before) = self.gesture.take() {
            self.commit(before);
        }
    }

    pub fn undo(&mut self) {
        self.end_gesture();
        if let Some(p) = self.undo.pop() {
            self.redo.push(std::mem::replace(&mut self.project, p));
            self.revision += 1;
            self.save();
        }
    }

    pub fn redo(&mut self) {
        self.end_gesture();
        if let Some(p) = self.redo.pop() {
            self.undo.push(std::mem::replace(&mut self.project, p));
            self.revision += 1;
            self.save();
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undo_redo_and_gestures() {
        let media = std::env::temp_dir().join(format!("insvedit-undo-test-{}.insv", std::process::id()));
        let mut e = Edit::load(media.clone());
        e.change(|p| p.add_segment(10, 20));
        e.change(|p| p.add_segment(30, 40));
        e.begin_gesture();
        for end in 41..50 {
            e.live(|p| p.segments[1].end = end);
        }
        e.end_gesture();
        assert_eq!(e.project.segments[1].end, 49);
        e.undo();
        assert_eq!(e.project.segments[1].end, 40, "a whole drag is one step");
        e.undo();
        assert_eq!(e.project.segments.len(), 1);
        e.redo();
        assert_eq!(e.project.segments.len(), 2);
        // A new change drops the redo history.
        e.change(|p| p.original_volume = 0.5);
        assert!(!e.can_redo());
        // Reloading reads back what was saved.
        assert_eq!(Edit::load(media.clone()).project, e.project);
        let _ = std::fs::remove_file(insv_export::project::sidecar_path(&media));
    }
}
