//! The project's song, loaded and analysed in the background.

use std::{
    path::PathBuf,
    sync::{Arc, mpsc},
};

use insv_audio::Song;

use crate::{edit::Edit, export_dialog::MusicStatus};

#[derive(Default)]
enum State {
    #[default]
    Empty,
    Loading(mpsc::Receiver<anyhow::Result<Arc<Song>>>),
    Ready(Arc<Song>),
    Failed {
        missing: bool,
        error: String,
    },
}

#[derive(Default)]
pub struct SongSlot {
    path: Option<PathBuf>,
    state: State,
}

impl SongSlot {
    /// Starts loading the project's song if it changed.
    pub fn sync(&mut self, edit: &mut Edit) {
        let wanted = edit.project.music.as_ref().map(|m| m.path.clone());
        if wanted == self.path {
            return;
        }
        self.path = wanted.clone();
        self.state = match wanted {
            None => State::Empty,
            Some(path) if !path.exists() => State::Failed { missing: true, error: format!("{} not found", path.display()) },
            Some(path) => {
                let (tx, rx) = mpsc::channel();
                std::thread::Builder::new()
                    .name("insv-song".into())
                    .spawn(move || {
                        let _ = tx.send(Song::load(&path));
                    })
                    .expect("spawning song loader");
                State::Loading(rx)
            }
        };
    }

    /// Follows the project and picks up a finished load. A newly loaded
    /// song without a beat grid gets the detected one.
    pub fn poll(&mut self, edit: &mut Edit) {
        self.sync(edit);
        if let State::Loading(rx) = &self.state
            && let Ok(result) = rx.try_recv()
        {
            self.state = match result {
                Ok(song) => {
                    if edit.project.music.as_ref().is_some_and(|m| m.grid.is_none()) {
                        let grid = song.grid;
                        edit.quiet(|p| {
                            if let Some(m) = &mut p.music {
                                m.grid = Some(grid);
                            }
                        });
                    }
                    State::Ready(song)
                }
                Err(e) => State::Failed { missing: false, error: format!("{e:#}") },
            };
        }
    }

    pub fn song(&self) -> Option<&Arc<Song>> {
        match &self.state {
            State::Ready(s) => Some(s),
            _ => None,
        }
    }

    pub fn loading(&self) -> bool {
        matches!(self.state, State::Loading(_))
    }

    /// Why there's no song although the project has one.
    pub fn problem(&self) -> Option<(bool, &str)> {
        match &self.state {
            State::Failed { missing, error } => Some((*missing, error)),
            _ => None,
        }
    }

    pub fn status(&self) -> MusicStatus {
        match (&self.state, &self.path) {
            (State::Ready(_), Some(p)) => MusicStatus::Ready(p.file_stem().unwrap_or_default().to_string_lossy().into_owned()),
            (State::Loading(_), _) => MusicStatus::Loading,
            (State::Failed { .. }, _) => MusicStatus::Missing,
            _ => MusicStatus::None,
        }
    }
}
