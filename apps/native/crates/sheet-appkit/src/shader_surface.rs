use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rune::native_surface::{ColorInfo, GpuFrame, macos::PixelBuffer};
use rune::wgpu;
use rune_objc::cf::{CFDictionary, CFNumber};
use rune_objc::io_surface::{
    IOSurface, kIOSurfaceBytesPerElement, kIOSurfaceHeight, kIOSurfacePixelFormat, kIOSurfaceWidth,
};
use rune_objc::metal::MTLPixelFormat;
use sheet_shaders::gpu::{Draw, Renderer};

pub struct ShaderSurface {
    view: wgpu::TextureView,
    buffer: PixelBuffer,
    available: Arc<AtomicBool>,
}

impl ShaderSurface {
    pub const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8Unorm;

    pub fn new(device: &wgpu::Device, (width, height): (u32, u32)) -> Result<Self, String> {
        if !(1..=8192).contains(&width) || !(1..=8192).contains(&height) {
            return Err("invalid shader surface size".into());
        }
        let values = [width as i32, height as i32, 4, i32::from_be_bytes(*b"BGRA")]
            .map(CFNumber::from_i32);
        // SAFETY: each exported key takes a CFNumber; the four retains live through creation.
        let io = unsafe {
            let keys = [kIOSurfaceWidth, kIOSurfaceHeight, kIOSurfaceBytesPerElement, kIOSurfacePixelFormat]
                .map(|key| key.cast());
            let props = CFDictionary::from_pairs(&keys, &values.each_ref().map(|v| v.as_type_ref()));
            IOSurface::create(&props)
        }.ok_or("could not allocate shader IOSurface")?;
        let buffer = PixelBuffer::from_io_surface(&io, ColorInfo::default())?;
        let desc = wgpu::TextureDescriptor {
            label: Some("sheet shader IOSurface"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: Self::FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        };
        // SAFETY: the BGRA surface and descriptor agree; the owner retains its IOSurface.
        // The producer writes before publishing and encode excludes reuse until release.
        let texture = unsafe {
            device.texture_from_iosurface(io.as_mut_ptr().cast(), 0, MTLPixelFormat::BGRA8Unorm, &desc, Arc::new(buffer.clone()))
        }?;
        Ok(Self { view: texture.create_view(&Default::default()), buffer, available: Arc::new(AtomicBool::new(true)) })
    }

    pub fn encode(
        &self,
        draw: Draw<'_>,
        renderer: &mut Renderer,
        encoder: &mut wgpu::CommandEncoder,
        done: impl FnOnce(GpuFrame) + Send + 'static,
    ) -> Result<bool, sheet_shaders::RenderError> {
        if !self.available.swap(false, Ordering::AcqRel) { return Ok(false); }
        let available = self.available.clone();
        let gpu = GpuFrame::from_pixel_buffer(self.buffer.clone()).on_release(move || {
            available.store(true, Ordering::Release);
        });
        renderer.encode(draw, &self.view, encoder)?;
        encoder.on_submitted_work_done(move || done(gpu));
        Ok(true)
    }
}
