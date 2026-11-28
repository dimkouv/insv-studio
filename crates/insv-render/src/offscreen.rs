//! Headless rendering with CPU readback, as RGBA/BGRA or as encoder-ready
//! NV12 (BT.709 limited range, converted on the GPU).
//!
//! Pipeline per frame: view A (and, during a cross-fade, view B from a second
//! frame source) → post pass (mix, fade, sharpen, colour) → NV12 → readback.

use anyhow::Result;

use crate::{Gpu, Post, Uniforms};

pub struct Offscreen {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub gpu: Gpu,
    /// Second frame source, for cross-fades.
    pub gpu_b: Gpu,
    target_a: wgpu::TextureView,
    target_b: wgpu::TextureView,
    out: wgpu::Texture,
    out_view: wgpu::TextureView,
    post: PostPass,
    readback: wgpu::Buffer,
    nv12: Nv12,
    pub width: u32,
    pub height: u32,
    /// Bytes per row in RGBA readback data (padded to wgpu's copy alignment).
    pub row_bytes: u32,
}

/// Borrowed NV12 planes; rows are `y_row` / `uv_row` bytes apart.
pub struct Nv12Planes<'a> {
    pub y: &'a [u8],
    pub y_row: usize,
    pub uv: &'a [u8],
    pub uv_row: usize,
}

struct PostPass {
    pipeline: wgpu::RenderPipeline,
    bind_group: wgpu::BindGroup,
    uniforms: wgpu::Buffer,
}

struct Nv12 {
    y: wgpu::Texture,
    uv: wgpu::Texture,
    y_view: wgpu::TextureView,
    uv_view: wgpu::TextureView,
    pipeline_y: wgpu::RenderPipeline,
    pipeline_uv: wgpu::RenderPipeline,
    bind_group: wgpu::BindGroup,
    readback: wgpu::Buffer,
    y_row: u32,
    uv_row: u32,
}

fn aligned_row(bytes: u32) -> u32 {
    bytes.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
}

/// A fullscreen-triangle pipeline with one colour target.
fn fullscreen_pipeline(
    device: &wgpu::Device,
    shader: &wgpu::ShaderModule,
    layout: &wgpu::BindGroupLayout,
    entry: &str,
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some(entry),
        bind_group_layouts: &[Some(layout)],
        ..Default::default()
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(entry),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState { module: shader, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some(entry),
            compilation_options: Default::default(),
            targets: &[Some(format.into())],
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

fn texture_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: false },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

impl Offscreen {
    /// `format` is the RGB render target format (RGBA8 or BGRA8, non-sRGB).
    /// Width and height must be even.
    pub fn new(lens_size: u32, width: u32, height: u32, format: wgpu::TextureFormat) -> Result<Self> {
        let instance = wgpu::Instance::default();
        let adapter = pollster::block_on(
            instance.request_adapter(&wgpu::RequestAdapterOptions { power_preference: wgpu::PowerPreference::HighPerformance, ..Default::default() }),
        )?;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))?;
        let gpu = Gpu::new(&device, &queue, format, lens_size);
        let gpu_b = Gpu::new(&device, &queue, format, lens_size);
        let texture = |label, format, width, height, usage| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        };
        let attachment = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC;
        let rgb = |label| texture(label, format, width, height, attachment | wgpu::TextureUsages::TEXTURE_BINDING);
        let target_a = rgb("view a").create_view(&Default::default());
        let target_b = rgb("view b").create_view(&Default::default());
        let out = rgb("post");
        let out_view = out.create_view(&Default::default());
        let row_bytes = aligned_row(width * 4);
        let buffer = |label, size| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            })
        };
        let readback = buffer("readback", (row_bytes * height) as u64);

        // Post pass: two views in, one image out.
        let shader = device.create_shader_module(wgpu::include_wgsl!("post.wgsl"));
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("post"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                texture_entry(1),
                texture_entry(2),
            ],
        });
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("post uniforms"),
            size: size_of::<Post>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let post = PostPass {
            pipeline: fullscreen_pipeline(&device, &shader, &layout, "fs", format),
            bind_group: device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("post"),
                layout: &layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: uniforms.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&target_a) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&target_b) },
                ],
            }),
            uniforms,
        };

        // NV12 conversion passes.
        let shader = device.create_shader_module(wgpu::include_wgsl!("nv12.wgsl"));
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("nv12"), entries: &[texture_entry(0)] });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("nv12"),
            layout: &layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&out_view) }],
        });
        let (y_row, uv_row) = (aligned_row(width), aligned_row(width));
        let y = texture("nv12 y", wgpu::TextureFormat::R8Unorm, width, height, attachment);
        let uv = texture("nv12 uv", wgpu::TextureFormat::Rg8Unorm, width / 2, height / 2, attachment);
        let nv12 = Nv12 {
            y_view: y.create_view(&Default::default()),
            uv_view: uv.create_view(&Default::default()),
            y,
            uv,
            pipeline_y: fullscreen_pipeline(&device, &shader, &layout, "fs_y", wgpu::TextureFormat::R8Unorm),
            pipeline_uv: fullscreen_pipeline(&device, &shader, &layout, "fs_uv", wgpu::TextureFormat::Rg8Unorm),
            bind_group,
            readback: buffer("nv12 readback", (y_row * height + uv_row * height / 2) as u64),
            y_row,
            uv_row,
        };
        Ok(Self { device, queue, gpu, gpu_b, target_a, target_b, out, out_view, post, readback, nv12, width, height, row_bytes })
    }

    fn pass<'a>(encoder: &'a mut wgpu::CommandEncoder, view: &'a wgpu::TextureView) -> wgpu::RenderPass<'a> {
        encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
            })],
            ..Default::default()
        })
    }

    /// Records view A (and B for a cross-fade) plus the post pass into `out`.
    fn encode_render(&self, a: &Uniforms, b: Option<&Uniforms>, post: &Post) -> wgpu::CommandEncoder {
        self.gpu.write_uniforms(&self.queue, a);
        let mut encoder = self.device.create_command_encoder(&Default::default());
        self.gpu.analyze(&self.queue, &mut encoder);
        self.gpu.draw(&mut Self::pass(&mut encoder, &self.target_a));
        let post = match b {
            Some(b) if post.is_crossfade() => {
                self.gpu_b.write_uniforms(&self.queue, b);
                self.gpu_b.analyze(&self.queue, &mut encoder);
                self.gpu_b.draw(&mut Self::pass(&mut encoder, &self.target_b));
                *post
            }
            _ => post.mix(0.0),
        };
        self.queue.write_buffer(&self.post.uniforms, 0, bytemuck::bytes_of(&post));
        let mut pass = Self::pass(&mut encoder, &self.out_view);
        pass.set_pipeline(&self.post.pipeline);
        pass.set_bind_group(0, &self.post.bind_group, &[]);
        pass.draw(0..3, 0..1);
        drop(pass);
        encoder
    }

    /// Makes `frame` the source for view A (zero-copy when possible).
    pub fn set_frame(&mut self, frame: std::sync::Arc<insv_decode::DecodedFrame>) {
        self.gpu.set_frame(&self.device, &self.queue, frame);
    }

    /// Makes `frame` the source for view B (the incoming clip of a cross-fade).
    pub fn set_frame_b(&mut self, frame: std::sync::Arc<insv_decode::DecodedFrame>) {
        self.gpu_b.set_frame(&self.device, &self.queue, frame);
    }

    /// Renders without reading back (for benchmarking).
    pub fn render(&self, uniforms: &Uniforms) {
        let encoder = self.encode_render(uniforms, None, &Post::default());
        self.queue.submit([encoder.finish()]);
    }

    pub fn wait(&self) -> Result<()> {
        self.device.poll(wgpu::PollType::wait_indefinitely())?;
        Ok(())
    }

    fn copy(encoder: &mut wgpu::CommandEncoder, texture: &wgpu::Texture, buffer: &wgpu::Buffer, offset: u64, row: u32) {
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer,
                layout: wgpu::TexelCopyBufferLayout { offset, bytes_per_row: Some(row), rows_per_image: Some(texture.height()) },
            },
            texture.size(),
        );
    }

    fn read<R>(&self, buffer: &wgpu::Buffer, encoder: wgpu::CommandEncoder, f: impl FnOnce(&[u8]) -> R) -> Result<R> {
        self.queue.submit([encoder.finish()]);
        let slice = buffer.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        self.wait()?;
        rx.try_recv()
            .map_err(|_| anyhow::anyhow!("GPU readback did not complete"))?
            .map_err(|e| anyhow::anyhow!("mapping the GPU readback buffer: {e}"))?;
        let result = {
            let view = slice.get_mapped_range().map_err(|e| anyhow::anyhow!("reading the GPU readback buffer: {e:?}"))?;
            f(&view)
        };
        buffer.unmap();
        Ok(result)
    }

    /// Renders and hands the RGB pixels (rows `row_bytes` apart) to `f`.
    pub fn render_read<R>(&self, uniforms: &Uniforms, post: &Post, f: impl FnOnce(&[u8]) -> R) -> Result<R> {
        let mut encoder = self.encode_render(uniforms, None, post);
        Self::copy(&mut encoder, &self.out, &self.readback, 0, self.row_bytes);
        self.read(&self.readback, encoder, f)
    }

    /// Renders view `a` (cross-faded with `b` per `post`), post-processes,
    /// converts to NV12 on the GPU and hands the planes to `f`.
    pub fn render_read_nv12<R>(&self, a: &Uniforms, b: Option<&Uniforms>, post: &Post, f: impl FnOnce(Nv12Planes<'_>) -> R) -> Result<R> {
        let n = &self.nv12;
        let mut encoder = self.encode_render(a, b, post);
        for (pipeline, view) in [(&n.pipeline_y, &n.y_view), (&n.pipeline_uv, &n.uv_view)] {
            let mut pass = Self::pass(&mut encoder, view);
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &n.bind_group, &[]);
            pass.draw(0..3, 0..1);
        }
        let uv_offset = (n.y_row * self.height) as u64;
        Self::copy(&mut encoder, &n.y, &n.readback, 0, n.y_row);
        Self::copy(&mut encoder, &n.uv, &n.readback, uv_offset, n.uv_row);
        self.read(&n.readback, encoder, |data| {
            let (y, uv) = data.split_at(uv_offset as usize);
            f(Nv12Planes { y, y_row: n.y_row as usize, uv, uv_row: n.uv_row as usize })
        })
    }
}
