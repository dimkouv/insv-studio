//! Headless rendering: decode one frame, run the view shader offscreen, save
//! a PNG and report GPU timings. Exercises exactly the viewer's GPU path.

use std::{path::Path, sync::Arc, time::Instant};

use anyhow::Result;
use insv::{
    Insv,
    motion::{Horizon, Smoothing},
};
use insv_decode::Player;
use insv_render::{Filter, Offscreen, Post, Scene, View, wgpu};

const BENCH_ITERATIONS: u32 = 100;

pub struct Options {
    pub frame: usize,
    pub view: View,
    pub horizon: Horizon,
    pub smoothing: Smoothing,
    /// The export's rendering options.
    pub supersample: bool,
    pub enhance: bool,
    pub filter: Filter,
    pub size: (u32, u32),
}

pub fn run(path: &str, out: &Path, o: Options) -> Result<()> {
    let Options { frame, view, horizon, smoothing, size, .. } = o;
    let file = Arc::new(Insv::open(path)?);
    let scene = Scene::calibrated(&file)?;
    let (w, h) = size;
    let mut gpu = Offscreen::new(scene.lens_size, w, h, wgpu::TextureFormat::Rgba8Unorm)?;

    let mut player = Player::new(file.clone())?;
    player.seek(frame);
    let decoded = loop {
        if let Some(f) = player.try_next() {
            break f?;
        }
        std::thread::yield_now();
    };

    let (index, decode_time) = (decoded.index, decoded.decode_time);
    let t = Instant::now();
    gpu.set_frame(Arc::new(decoded));
    let upload = t.elapsed();

    let uniforms = scene.uniforms(index, &view, horizon, smoothing, w as f32 / h as f32, false).with_supersampling(o.supersample).with_filter(
        o.filter,
        1.0,
        [1.0, 1.0],
    );
    let post = if o.enhance { Post::enhanced() } else { Post::default() };
    gpu.render(&uniforms);
    gpu.wait()?;
    let t = Instant::now();
    for _ in 0..BENCH_ITERATIONS {
        gpu.render(&uniforms);
    }
    gpu.wait()?;
    let per_render = t.elapsed() / BENCH_ITERATIONS;

    let rgba = gpu.render_read(&uniforms, &post, |data| {
        data.chunks(gpu.row_bytes as usize).flat_map(|r| &r[..(w * 4) as usize]).copied().collect::<Vec<u8>>()
    })?;
    image::save_buffer(out, &rgba, w, h, image::ExtendedColorType::Rgba8)?;

    println!(
        "frame {} → {} ({w}x{h}): decode {:.1} ms, {} {:.2} ms, render {:.2} ms/frame ({:.0} fps GPU-bound)",
        index,
        out.display(),
        decode_time.as_secs_f64() * 1e3,
        if gpu.gpu.zero_copy { "zero-copy import" } else { "upload" },
        upload.as_secs_f64() * 1e3,
        per_render.as_secs_f64() * 1e3,
        1.0 / per_render.as_secs_f64()
    );
    Ok(())
}
