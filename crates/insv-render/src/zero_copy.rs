//! Zero-copy import of decoded frames: each NV12 plane of VideoToolbox's
//! IOSurface-backed pixel buffers becomes a Metal texture aliasing the same
//! memory, wrapped as a wgpu texture. Saves ~44 MB of copies per frame pair.

use insv_decode::Frame;
use objc2_core_video::CVPixelBufferGetIOSurface;
use objc2_metal::{MTLDevice, MTLPixelFormat, MTLStorageMode, MTLTextureDescriptor, MTLTextureType, MTLTextureUsage};
use wgpu::hal::{self, api::Metal};

/// Luma and chroma textures for one lens, or `None` if the frame (or the
/// wgpu backend) doesn't allow zero-copy import.
pub fn import(device: &wgpu::Device, frame: &Frame) -> Option<[wgpu::Texture; 2]> {
    // SAFETY: we only read the raw Metal device to create textures on it.
    let hal_device = unsafe { device.as_hal::<Metal>() }?;
    let surface = CVPixelBufferGetIOSurface(Some(frame.pixel_buffer()))?;
    let planes = [(0, wgpu::TextureFormat::R8Unorm, MTLPixelFormat::R8Unorm), (1, wgpu::TextureFormat::Rg8Unorm, MTLPixelFormat::RG8Unorm)];
    let mut out = Vec::with_capacity(2);
    for (plane, format, mtl_format) in planes {
        let (width, height) = frame.plane_size(plane);
        let (width, height) = (width as u32, height as u32);
        // SAFETY: the descriptor matches the IOSurface plane's format and size;
        // the caller keeps the pixel buffer alive while the texture is in use.
        unsafe {
            let desc =
                MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(mtl_format, width as usize, height as usize, false);
            desc.setUsage(MTLTextureUsage::ShaderRead);
            desc.setStorageMode(MTLStorageMode::Shared);
            let raw = hal_device.raw_device().newTextureWithDescriptor_iosurface_plane(&desc, &surface, plane)?;
            let hal_texture =
                hal::metal::Device::texture_from_raw(raw, format, MTLTextureType::Type2D, 1, 1, hal::CopyExtent { width, height, depth: 1 }, None);
            out.push(device.create_texture_from_hal::<Metal>(
                hal_texture,
                &wgpu::TextureDescriptor {
                    label: Some("iosurface plane"),
                    size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                },
                // Holds a decoded frame, only ever sampled.
                wgpu::TextureUses::RESOURCE,
            ));
        }
    }
    out.try_into().ok()
}
