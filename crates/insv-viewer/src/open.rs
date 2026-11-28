//! Picking recordings, the recent-files list, and the screen shown when a
//! file can't be opened (instead of the app silently exiting, which is all a
//! desktop user would otherwise see).

use std::path::{Path, PathBuf};

use eframe::egui;

use crate::style;

/// Asks for a recording with the system file dialog.
pub fn pick_recording() -> Option<PathBuf> {
    rfd::FileDialog::new().set_title("Open an Insta360 video").add_filter("Insta360 360° video", &["insv", "INSV"]).pick_file()
}

pub fn is_recording(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("insv"))
}

/// `$XDG_CONFIG_HOME/insv-studio/recent` (one path per line, newest first).
fn recent_file() -> Option<PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(config.join("insv-studio").join("recent"))
}

/// Recently opened recordings, newest first.
pub fn recent() -> Vec<PathBuf> {
    recent_file()
        .and_then(|f| std::fs::read_to_string(f).ok())
        .map(|s| s.lines().filter(|l| !l.is_empty()).map(PathBuf::from).collect())
        .unwrap_or_default()
}

/// Puts `path` at the top of the recent list.
pub fn remember(path: &Path) {
    let Some(file) = recent_file() else { return };
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut list = recent();
    list.retain(|p| *p != path);
    list.insert(0, path);
    list.truncate(12);
    let text: String = list.iter().map(|p| format!("{}\n", p.display())).collect();
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(file, text);
}

pub enum Action {
    Open(PathBuf),
    Home,
}

/// Shown when a recording can't be opened.
pub struct ErrorScreen {
    path: PathBuf,
    message: String,
    details: String,
}

impl ErrorScreen {
    pub fn new(path: &Path, error: &anyhow::Error) -> Self {
        eprintln!("can't open {}: {error:#}", path.display());
        let message = error.to_string();
        let mut c = message.chars();
        let message = c.next().map_or_else(String::new, |f| f.to_uppercase().chain(c).collect());
        Self { path: path.to_path_buf(), message, details: format!("{error:#}") }
    }

    pub fn show(&mut self, ui: &mut egui::Ui) -> Option<Action> {
        let mut action = None;
        let ctx = ui.ctx().clone();
        egui::CentralPanel::default().frame(egui::Frame::new().fill(style::BG)).show(ui, |ui| {
            ui.add_space((ui.available_height() * 0.25).max(24.0));
            ui.vertical_centered(|ui| {
                ui.set_max_width(560.0);
                let name = self.path.file_name().map_or_else(|| self.path.display().to_string(), |n| n.to_string_lossy().into_owned());
                ui.label(style::strong(format!("Can't open {name}")).size(22.0));
                ui.add_space(12.0);
                ui.label(egui::RichText::new(&self.message).size(14.0).color(style::TEXT_WEAK));
                ui.add_space(24.0);
                ui.horizontal(|ui| {
                    let width = 290.0;
                    ui.add_space(((ui.available_width() - width) / 2.0).max(0.0));
                    if ui.add(style::primary_button("Open another file…")).clicked()
                        && let Some(path) = pick_recording()
                    {
                        action = Some(Action::Open(path));
                    }
                    if ui.add(egui::Button::new("Back").min_size(egui::vec2(80.0, 32.0))).clicked() {
                        action = Some(Action::Home);
                    }
                });
                ui.add_space(24.0);
                egui::CollapsingHeader::new(egui::RichText::new("Technical details").color(style::TEXT_FAINT)).show(ui, |ui| {
                    ui.label(egui::RichText::new(format!("{}\n\n{}", self.path.display(), self.details)).monospace().small().color(style::TEXT_WEAK));
                    if ui.small_button("Copy").clicked() {
                        ctx.copy_text(format!("{}: {}", self.path.display(), self.details));
                    }
                });
            });
        });
        action
    }
}
