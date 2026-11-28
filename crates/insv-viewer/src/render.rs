//! egui glue for the shared GPU renderer: installs it into egui's wgpu
//! renderer and draws it through a paint callback. There are two renderers,
//! one per playback lane, so a sequence's cross-fades preview like the export.

use std::sync::{
    Arc,
    atomic::{AtomicU32, Ordering},
};

use eframe::{
    egui,
    egui_wgpu::{self, CallbackResources, CallbackTrait, RenderState, ScreenDescriptor},
    wgpu,
};
use insv_decode::DecodedFrame;
use insv_render::{Gpu, Uniforms};

struct Lanes([Gpu; 2]);

/// Creates GPU resources for two `size × size` lens images per lane inside
/// egui's renderer. Returns whether the target format is sRGB.
pub fn install(rs: &RenderState, size: u32) -> bool {
    let lanes = Lanes(std::array::from_fn(|_| Gpu::new(&rs.device, &rs.queue, rs.target_format, size)));
    rs.renderer.write().callback_resources.insert(lanes);
    rs.target_format.is_srgb()
}

/// One lane's part of a frame.
#[derive(Default)]
pub struct LaneDraw {
    pub uniforms: Option<Uniforms>,
    /// A newly decoded frame to upload before drawing.
    pub upload: Option<Arc<DecodedFrame>>,
}

pub struct ViewCallback {
    pub lanes: [LaneDraw; 2],
    /// Lane drawn first.
    pub primary: usize,
    /// Weight of the other lane drawn over it (a cross-fade).
    pub mix: Option<f32>,
    /// Receives the CPU time of the upload, in microseconds.
    pub upload_us: Arc<AtomicU32>,
}

impl CallbackTrait for ViewCallback {
    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _screen: &ScreenDescriptor,
        encoder: &mut wgpu::CommandEncoder,
        resources: &mut CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        let Lanes(gpus) = resources.get_mut().unwrap();
        for (gpu, lane) in gpus.iter_mut().zip(&self.lanes) {
            if let Some(frame) = &lane.upload {
                let t = std::time::Instant::now();
                gpu.set_frame(device, queue, frame.clone());
                self.upload_us.store(t.elapsed().as_micros() as u32, Ordering::Relaxed);
            }
            if let Some(u) = &lane.uniforms {
                gpu.write_uniforms(queue, u);
                gpu.analyze(queue, encoder);
            }
        }
        Vec::new()
    }

    fn paint(&self, _info: egui::PaintCallbackInfo, pass: &mut wgpu::RenderPass<'static>, resources: &CallbackResources) {
        let Lanes(gpus) = resources.get().unwrap();
        gpus[self.primary].draw(pass);
        if let Some(t) = self.mix {
            gpus[1 - self.primary].draw_mixed(pass, t);
        }
    }
}

pub fn paint_callback(rect: egui::Rect, callback: ViewCallback) -> egui::PaintCallback {
    egui_wgpu::Callback::new_paint_callback(rect, callback)
}
