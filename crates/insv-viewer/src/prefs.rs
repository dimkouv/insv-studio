//! Small things kept between runs, in `$XDG_CONFIG_HOME/insv-studio/`
//! (`~/.config/insv-studio/`).

use std::path::PathBuf;

/// `name` in the app's config folder.
pub fn file(name: &str) -> Option<PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(config.join("insv-studio").join(name))
}

/// Writes `text` to the config file `name`, creating the folder if needed.
pub fn write(name: &str, text: &str) {
    let Some(file) = file(name) else { return };
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(e) = std::fs::write(&file, text) {
        eprintln!("saving {}: {e}", file.display());
    }
}

/// The width the sidebar was last given, in points.
pub fn sidebar_width() -> Option<f32> {
    std::fs::read_to_string(file("sidebar-width")?).ok()?.trim().parse().ok().filter(|w: &f32| w.is_finite())
}

pub fn set_sidebar_width(width: f32) {
    write("sidebar-width", &format!("{width:.0}\n"));
}
