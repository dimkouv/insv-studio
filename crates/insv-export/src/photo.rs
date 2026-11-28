//! Photos: one frame rendered like an export and saved as a JPEG.

use std::{
    io::BufWriter,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result};
use image::{ExtendedColorType, ImageEncoder, codecs::jpeg::JpegEncoder};
use insv::Insv;
use insv_decode::Player;
use insv_render::{Offscreen, Scene, wgpu};

use crate::{VideoSettings, camera_stem, unique_path};

/// JPEG quality: no visible loss.
const QUALITY: u8 = 95;

/// Default path: `<camera name>_<m>m<ss.cc>s.jpg` in `out_dir`.
pub fn photo_path(file: &Insv, frame: usize, fps: f64, out_dir: &Path) -> PathBuf {
    unique_path(out_dir, &format!("{}_{}", camera_stem(file), timestamp(frame, fps)), "jpg")
}

/// `<m>m<ss.cc>s`: when source frame `frame` shows, to the hundredth of a second.
fn timestamp(frame: usize, fps: f64) -> String {
    let centiseconds = (frame as f64 / fps * 100.0).round() as u64;
    let (minutes, rest) = (centiseconds / 6000, centiseconds % 6000);
    format!("{minutes}m{:02}.{:02}s", rest / 100, rest % 100)
}

/// Renders source frame `frame` with `settings`' view, size, colour and
/// rendering options, and saves it as a JPEG at `out`. Returns its size in bytes.
pub fn export_photo(file: &Arc<Insv>, scene: &Scene, frame: usize, settings: &VideoSettings, out: &Path) -> Result<u64> {
    let (w, h) = (settings.width & !1, settings.height & !1);
    let mut gpu = Offscreen::new(scene.lens_size, w, h, wgpu::TextureFormat::Rgba8Unorm)?;
    let mut player = Player::new(file.clone())?;
    player.seek(frame);
    gpu.set_frame(Arc::new(player.next().context("the decoder stopped")??));
    let row = gpu.row_bytes as usize;
    let rgb = gpu.render_read(&settings.uniforms(scene, frame, w as f32 / h as f32), &settings.post(), |data| {
        data.chunks(row).flat_map(|r| r[..4 * w as usize].as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]])).collect::<Vec<u8>>()
    })?;

    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // Written beside the destination and renamed into place, so a failure leaves no partial photo.
    let (tmp, partial) = insv::create_partial(out)?;
    let written = (|| -> Result<()> {
        let mut writer = BufWriter::new(partial);
        JpegEncoder::new_with_quality(&mut writer, QUALITY).write_image(&rgb, w, h, ExtendedColorType::Rgb8)?;
        writer.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        Ok(std::fs::rename(&tmp, out)?)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written?;
    Ok(std::fs::metadata(out)?.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_name_the_moment() {
        assert_eq!(timestamp(0, 100.0), "0m00.00s");
        assert_eq!(timestamp(31828, 100.0), "5m18.28s");
        assert_eq!(timestamp(1799, 29.97), "1m00.03s");
    }

    #[test]
    fn saves_the_frame_as_a_jpeg_of_the_export_size() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../sample.insv");
        let Ok(file) = Insv::open(path) else { return };
        let file = Arc::new(file);
        let scene = Scene::new(&file).unwrap();
        let mut settings = VideoSettings::vertical(insv_render::View::NORMAL, insv::motion::Horizon::Off, Default::default());
        (settings.width, settings.height) = (360, 640);
        let out = std::env::temp_dir().join(format!("insv-photo-test-{}.jpg", std::process::id()));
        let bytes = export_photo(&file, &scene, 50, &settings, &out).unwrap();
        let photo = image::open(&out).unwrap().to_luma8();
        let _ = std::fs::remove_file(&out);
        assert!(bytes > 10_000, "{bytes} bytes");
        assert_eq!((photo.width(), photo.height()), (360, 640));
        let (lo, hi) = photo.pixels().fold((255, 0), |(lo, hi), p| (lo.min(p[0]), hi.max(p[0])));
        assert!(hi - lo > 50, "a flat picture ({lo}..{hi})");
    }
}
