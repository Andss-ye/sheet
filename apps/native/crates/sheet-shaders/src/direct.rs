use std::collections::HashMap;

use rune::{render::EffectSite, wgpu};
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
    programs: HashMap<(&'static str, wgpu::TextureFormat), Option<Program>>,
    noise: Option<(wgpu::TextureView, wgpu::Sampler, f32)>,
}

impl Renderer {
    /// Draw inside Rune's current pass. Rune has already set the slot's scissor.
    pub fn draw(
        &mut self, device: &wgpu::Device, queue: &wgpu::Queue, pass: &mut wgpu::RenderPass<'_>,
        site: &EffectSite<'_>, input: Input<'_>, elapsed: f32,
    ) -> bool {
        let [x, y, w, h] = site.instance.rect;
        if w <= 0.0 || h <= 0.0 || site.size.contains(&0) || site.scissor[2] == 0 || site.scissor[3] == 0 {
            return false;
        }
        let Some(program) = self.programs.entry((&input.shader.name, site.format)).or_insert_with(|| {
            match compile(device, input.shader, site.format) {
                Ok(program) => Some(program),
                Err(error) => {
                    eprintln!("Sheet could not draw shader {}: {error}", input.shader.name);
                    None
                }
            }
        }) else { return false };
        let noise = program.samples_noise.then(|| self.noise.get_or_insert_with(|| gpu::paper_noise(device, queue)));
        let draw = gpu::Draw::new(input.shader, input.params, input.size, input.scale, 0.0);
        let mut values = input.shader.uniforms(input.params);
        values.insert("u_time".into(), Uniform::Float(input.time(elapsed)));
        values.insert("u_resolution".into(), Uniform::Vec2([draw.pixels.0 as f32, draw.pixels.1 as f32]));
        values.insert("u_pixelRatio".into(), Uniform::Float(draw.scale));
        values.insert("u_noiseTextureAspectRatio".into(), Uniform::Float(noise.as_ref().map_or(1.0, |n| n.2)));
        values.insert("sheet_rect".into(), Uniform::Vec4([x - site.origin[0], y - site.origin[1], w, h]));
        values.insert("sheet_target".into(), Uniform::Vec4([
            site.size[0] as f32, site.size[1] as f32,
            if !site.srgb_blend || site.format.is_srgb() { 1.0 } else { 0.0 }, site.opacity,
        ]));
        values.insert("sheet_radii".into(), Uniform::Vec4(input.radii.map(|r| (r * site.scale).min(w.min(h) * 0.5))));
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
        pass.set_viewport(0.0, 0.0, site.size[0] as f32, site.size[1] as f32, 0.0, 1.0);
        pass.set_pipeline(&program.pipeline);
        pass.set_bind_group(0, &bind, &[]);
        pass.draw(0..6, 0..1);
        input.animated()
    }
}

fn compile(device: &wgpu::Device, shader: &Shader, format: wgpu::TextureFormat) -> Result<Program, String> {
    let r = glsl::rewrite_for_target(crate::vertex_source(), &shader.fragment, true).map_err(|e| e.to_string())?;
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
            targets: &[Some(wgpu::ColorTargetState { format, blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING), write_mask: wgpu::ColorWrites::ALL })],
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
    fn direct_shader_sources_validate() {
        for shader in crate::all() {
            let source = glsl::rewrite_for_target(crate::vertex_source(), &shader.fragment, true).expect("rewrite Paper shader");
            for (source, stage) in [(&source.vertex, naga::ShaderStage::Vertex), (&source.fragment, naga::ShaderStage::Fragment)] {
                if let Err(error) = gpu::to_wgsl(source, stage) {
                    panic!("{} {stage:?}: {error}", shader.name);
                }
            }
        }
        assert!(glsl::rewrite_for_target("uniform mat4 unsupported;", "", true).is_err());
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
