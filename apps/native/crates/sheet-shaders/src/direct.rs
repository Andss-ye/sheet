use std::collections::HashMap;

use rune::compose::EffectSlot;
use rune::image::place::fit_in_exact;
use rune::render::{CLIP_WGSL, EffectSite, OFFSCREEN_FORMAT};
use rune::{SurfaceFit, SurfacePlace, wgpu};
use wgpu::util::DeviceExt;

use crate::{Params, STILL_SECONDS, Shader, Uniform, glsl, gpu};

pub struct Input<'a> {
    pub shader: &'static Shader,
    pub params: &'a Params,
    pub size: (f32, f32),
    pub scale: f32,
    pub still: bool,
    pub radii: [f32; 4],
}

impl Input<'_> {
    pub fn animated(&self) -> bool {
        !self.still && self.params.number("speed") != 0.0
    }

    fn time(&self, elapsed: f32) -> f32 {
        let seconds = STILL_SECONDS + if self.animated() { elapsed } else { 0.0 };
        seconds * self.params.number("speed") as f32
    }
}

struct Program {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    block: glsl::Block,
    samples_noise: bool,
}

#[derive(Default)]
pub struct Renderer {
    programs: HashMap<&'static str, Option<Program>>,
    blits: HashMap<wgpu::TextureFormat, Option<Blit>>,
    sources: HashMap<u32, Source>,
    noise: Option<(wgpu::TextureView, wgpu::Sampler, f32)>,
}

struct Source {
    size: (u32, u32),
    view: wgpu::TextureView,
    used: bool,
}

struct Blit {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
}

impl Renderer {
    pub fn begin_frame(&mut self) {
        for source in self.sources.values_mut() { source.used = false; }
    }

    pub fn end_prepare(&mut self) {
        self.sources.retain(|_, source| source.used);
    }

    pub fn prepare(
        &mut self, device: &wgpu::Device, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder,
        slot: EffectSlot<'_>, input: &Input<'_>, elapsed: f32,
    ) {
        if !visible(slot.rect, slot.instance.clip) { return; }
        let Some(program) = self.programs.entry(&input.shader.name).or_insert_with(|| {
            match compile(device, input.shader) {
                Ok(program) => Some(program),
                Err(error) => {
                    eprintln!("Sheet could not draw shader {}: {error}", input.shader.name);
                    None
                }
            }
        }) else { return };
        let noise = program.samples_noise.then(|| self.noise.get_or_insert_with(|| gpu::paper_noise(device, queue)));
        let draw = gpu::Draw::new(input.shader, input.params, input.size, input.scale, 0.0);
        let mut values = input.shader.uniforms(input.params);
        values.insert("u_time".into(), Uniform::Float(input.time(elapsed)));
        values.insert("u_resolution".into(), Uniform::Vec2([draw.pixels.0 as f32, draw.pixels.1 as f32]));
        values.insert("u_pixelRatio".into(), Uniform::Float(draw.scale));
        values.insert("u_noiseTextureAspectRatio".into(), Uniform::Float(noise.as_ref().map_or(1.0, |n| n.2)));
        let bytes = glsl::pack(&program.block, &values);
        // Bindings keep the immutable buffer alive through submission. A sibling draw never
        // changes these bytes, even when both draws share the same shader and target format.
        let buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("paper draw uniforms"), contents: &bytes, usage: wgpu::BufferUsages::UNIFORM,
        });
        let mut bindings = vec![wgpu::BindGroupEntry { binding: 0, resource: buffer.as_entire_binding() }];
        if let Some((view, sampler, _)) = noise {
            bindings.extend([
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(sampler) },
            ]);
        }
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("paper draw"), layout: &program.layout, entries: &bindings,
        });
        let source = self.sources.entry(slot.index).or_insert_with(|| Source::new(device, draw.pixels));
        if source.size != draw.pixels { *source = Source::new(device, draw.pixels); }
        source.used = true;
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("paper source"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &source.view, depth_slice: None, resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
            })],
            ..Default::default()
        });
        pass.set_pipeline(&program.pipeline);
        pass.set_bind_group(0, &bind, &[]);
        pass.draw(0..6, 0..1);
    }

    pub fn draw(&mut self, device: &wgpu::Device, pass: &mut wgpu::RenderPass<'_>, site: &EffectSite<'_>, input: &Input<'_>) -> bool {
        let Some(source) = self.sources.get(&site.index) else { return false };
        if site.size.contains(&0) || site.scissor[2..].contains(&0) { return false; }
        let Some(blit) = self.blits.entry(site.format).or_insert_with(|| {
            Blit::new(device, site.format).inspect_err(|e| eprintln!("Sheet could not composite shaders: {e}")).ok()
        }) else { return false };
        let (rect, uv) = image_placement(site.instance.rect, source.size);
        let [_, _, w, h] = rect;
        let mut bytes = Vec::with_capacity(112);
        let floats = rect.into_iter().chain(uv).chain([
            site.size[0] as f32, site.size[1] as f32,
            if !site.srgb_blend || site.format.is_srgb() { 1.0 } else { 0.0 }, site.opacity,
        ]).chain(input.radii.map(|r| (r * site.scale).min(w.min(h) * 0.5)))
            .chain(site.instance.clip).chain([site.origin[0], site.origin[1], site.fade_stops[0], site.fade_stops[1]]);
        bytes.extend(floats.flat_map(f32::to_le_bytes));
        bytes.extend(site.instance.fade.into_iter().flat_map(u32::to_le_bytes));
        let buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("paper image uniforms"), contents: &bytes, usage: wgpu::BufferUsages::UNIFORM,
        });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("paper image"), layout: &blit.layout, entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: buffer.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&source.view) },
            ],
        });
        pass.set_viewport(0.0, 0.0, site.size[0] as f32, site.size[1] as f32, 0.0, 1.0);
        pass.set_pipeline(&blit.pipeline);
        pass.set_bind_group(0, &bind, &[]);
        pass.draw(0..6, 0..1);
        input.animated()
    }
}

fn visible([x, y, w, h]: [f32; 4], [left, top, right, bottom]: [f32; 4]) -> bool {
    w > 0.0 && h > 0.0 && right > left && bottom > top
        && x < right + 0.5 && y < bottom + 0.5 && x + w > left - 0.5 && y + h > top - 0.5
}

fn image_placement(rect: [f32; 4], size: (u32, u32)) -> ([f32; 4], [f32; 4]) {
    let (rect, crop) = fit_in_exact(Some(SurfaceFit::Fill), SurfacePlace::default(), rect, [rect[2], rect[3]], size, 0.0);
    let (w, h) = (size.0 as f32, size.1 as f32);
    (rect, [(crop[0] * w).round(), (crop[1] * h).round(), (crop[2] - crop[0]) * w, (crop[3] - crop[1]) * h])
}

impl Source {
    fn new(device: &wgpu::Device, size: (u32, u32)) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("paper source"),
            size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
            mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2,
            format: OFFSCREEN_FORMAT, usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        Self { size, view: texture.create_view(&Default::default()), used: false }
    }
}

impl Blit {
    fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Result<Self, String> {
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("paper image"), entries: &[
            wgpu::BindGroupLayoutEntry { binding: 0, visibility: wgpu::ShaderStages::VERTEX_FRAGMENT, count: None,
                ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None } },
            wgpu::BindGroupLayoutEntry { binding: 1, visibility: wgpu::ShaderStages::FRAGMENT, count: None,
                ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: false }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false } },
        ] });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("paper image"), bind_group_layouts: &[Some(&layout)], immediate_size: 0,
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("paper image"), source: wgpu::ShaderSource::Wgsl(blit_source().into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("paper image"), layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
            primitive: Default::default(), depth_stencil: None, multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module, entry_point: Some("fs"), compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format, blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING), write_mask: wgpu::ColorWrites::ALL })],
            }),
            multiview_mask: None, cache: None,
        });
        if let Some(error) = gpu::pollster_block(scope.pop()) { return Err(error.to_string()); }
        Ok(Self { pipeline, layout })
    }
}

fn blit_source() -> String {
    [CLIP_WGSL, include_str!("blit.wgsl")].concat()
}

fn compile(device: &wgpu::Device, shader: &Shader) -> Result<Program, String> {
    let r = glsl::rewrite(crate::vertex_source(), &shader.fragment).map_err(|e| e.to_string())?;
    let vs = gpu::to_wgsl(&r.vertex, naga::ShaderStage::Vertex)?;
    let fs = gpu::to_wgsl(&r.fragment, naga::ShaderStage::Fragment)?;
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let module = |source: String| device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(&shader.name), source: wgpu::ShaderSource::Wgsl(source.into()),
    });
    let (vs, fs) = (module(vs), module(fs));
    let mut entries = vec![wgpu::BindGroupLayoutEntry {
        binding: 0, visibility: wgpu::ShaderStages::VERTEX_FRAGMENT, count: None,
        ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
    }];
    if r.samples_noise {
        entries.extend([
            wgpu::BindGroupLayoutEntry {
                binding: 1, visibility: wgpu::ShaderStages::FRAGMENT, count: None,
                ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2, visibility: wgpu::ShaderStages::FRAGMENT, count: None,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            },
        ]);
    }
    let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("paper draw"), entries: &entries });
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("paper draw"), bind_group_layouts: &[Some(&layout)], immediate_size: 0,
    });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(&shader.name), layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState { module: &vs, entry_point: Some("main"), compilation_options: Default::default(), buffers: &[] },
        primitive: Default::default(), depth_stencil: None, multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module: &fs, entry_point: Some("main"), compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState { format: OFFSCREEN_FORMAT, blend: None, write_mask: wgpu::ColorWrites::ALL })],
        }),
        multiview_mask: None, cache: None,
    });
    if let Some(error) = gpu::pollster_block(scope.pop()) {
        return Err(error.to_string());
    }
    Ok(Program { pipeline, layout, block: r.block, samples_noise: r.samples_noise })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paper_image_uses_the_fill_crop() {
        let rect = [11., 21., 100., 50.];
        assert_eq!(image_placement(rect, (200, 100)), (rect, [0., 0., 200., 100.]));
        assert_eq!(image_placement(rect, (200, 200)), (rect, [0., 50., 200., 100.]));
        assert_eq!(image_placement(rect, (0, 0)), (rect, [0.; 4]));
    }

    #[test]
    fn paper_sources_skip_empty_and_clipped_slots() {
        let clip = [0., 0., 50., 50.];
        assert!(visible([10., 20., 10., 10.], clip));
        assert!(!visible([10., 20., 0., 10.], clip));
        assert!(!visible([60., 20., 10., 10.], clip));
        assert!(!visible([f32::NAN, 20., 10., 10.], clip));
        assert!(!visible([10., 20., 10., 10.], [0.; 4]));
    }

    #[test]
    fn direct_shader_sources_validate() {
        for shader in crate::all() {
            let source = glsl::rewrite(crate::vertex_source(), &shader.fragment).expect("rewrite Paper shader");
            for (source, stage) in [(&source.vertex, naga::ShaderStage::Vertex), (&source.fragment, naga::ShaderStage::Fragment)] {
                if let Err(error) = gpu::to_wgsl(source, stage) {
                    panic!("{} {stage:?}: {error}", shader.name);
                }
            }
        }
        assert!(glsl::rewrite("uniform mat4 unsupported;", "").is_err());
    }

    #[test]
    fn direct_animation_uses_the_paper_still_phase() {
        let shader = crate::get("mesh-gradient").expect("mesh-gradient");
        let params = shader.defaults();
        let mut input = Input { shader, params: &params, size: (300., 200.), scale: 2., still: false, radii: [0.; 4] };
        assert!(input.animated());
        assert_eq!(input.time(3.), 7.);
        input.still = true;
        assert!(!input.animated());
        assert_eq!(input.time(3.), 4.);
        let stopped = shader.parse_params(&serde_json::json!({"speed": 0}));
        input.params = &stopped;
        input.still = false;
        assert!(!input.animated());
        assert_eq!(input.time(3.), 0.);
    }
}
