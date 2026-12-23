use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::Instant;

use rune::NativeSurface;
use rune::compose::{Compositor, CpuFrame, DeviceKey, Frame};
use rune::native_surface::GpuFrame;
use sheet_appkit::ShaderSurface;
use sheet_shaders::gpu::{Draw, Renderer};
use sheet_shaders::{Job, JobKey, STILL_SECONDS};

use crate::App;

pub fn enabled() -> bool {
    static ENABLED: LazyLock<bool> = LazyLock::new(|| {
        std::env::var_os("SHEET_NATIVE_SHADER_SURFACE").is_some()
            && !rune::is_headless()
            && !sheet_shaders::gpu::cpu_only()
    });
    *ENABLED
}

struct Node {
    job: Job,
    surface: NativeSurface,
}

#[derive(Default)]
pub struct Shaders(HashMap<String, Arc<Node>>);

impl Shaders {
    pub fn take_animated_nodes(&mut self, jobs: &mut Vec<Job>) {
        let mut old = std::mem::take(&mut self.0);
        jobs.retain(|job| {
            let JobKey::Node(id) = &job.key else { return true; };
            if !job.animated() { return true; }
            let node = old.remove(id).filter(|old| {
                std::ptr::eq(old.job.shader, job.shader)
                    && old.job.params == job.params && old.job.size == job.size
                    && old.job.scale == job.scale
            }).unwrap_or_else(|| Arc::new(Node { job: job.clone(), surface: NativeSurface::new() }));
            self.0.insert(id.clone(), node);
            false
        });
    }

    pub fn clear(&mut self) { self.0.clear(); }
}

pub struct Media<'a> {
    pub shaders: &'a Shaders,
    pub fallback: &'a sheet_render::Frames,
}

impl sheet_render::Media for Media<'_> {
    fn frame(&self, node: &str) -> Option<rune::Pixels> {
        self.fallback.nodes.get(node).cloned()
    }

    fn native_surface(&self, node: &str) -> Option<&NativeSurface> {
        self.shaders.0.get(node).map(|node| &node.surface)
    }
}

struct Target {
    node: Arc<Node>,
    renderer: Renderer,
    slots: Vec<ShaderSurface>,
    seq: u64,
}

type Publication = (NativeSurface, GpuFrame, u64);

#[derive(Default)]
pub struct Producer {
    key: Option<DeviceKey>,
    targets: HashMap<String, Target>,
    start: Option<Instant>,
    active: bool,
}

impl Producer {
    fn produce(&mut self, frame: &mut Frame<'_, App>, publications: &mut Vec<Publication>) -> Result<(), String> {
        let Some(ed) = frame.rt.state.editor() else {
            self.targets.clear();
            return Ok(());
        };
        if !frame.rt.live_visible() { return Ok(()); }
        if self.key != Some(frame.device_key()) {
            self.targets.clear();
            self.key = Some(frame.device_key());
        }
        let nodes = &ed.native_shaders.0;
        self.targets.retain(|id, target| nodes.get(id).is_some_and(|n| Arc::ptr_eq(n, &target.node)));
        self.active = !nodes.is_empty();
        if !self.active { return Ok(()); }
        let seconds = STILL_SECONDS + self.start.get_or_insert_with(Instant::now).elapsed().as_secs_f32();
        for (id, node) in nodes {
            let target = self.targets.entry(id.clone()).or_insert_with(|| Target {
                node: node.clone(),
                renderer: Renderer::for_target(frame.device, frame.queue, ShaderSurface::FORMAT),
                slots: Vec::new(),
                seq: 0,
            });
            let Job { shader, params, size, scale, .. } = &node.job;
            let draw = Draw::new(shader, params, *size, *scale, seconds);
            let seq = target.seq + 1;
            let mut gpu = None;
            for slot in &target.slots {
                gpu = slot.encode(draw, &mut target.renderer, frame.encoder).map_err(|e| e.to_string())?;
                if gpu.is_some() { break; }
            }
            if gpu.is_none() && target.slots.len() < 3 {
                let slot = ShaderSurface::new(frame.device, draw.pixel_size())?;
                gpu = slot.encode(draw, &mut target.renderer, frame.encoder).map_err(|e| e.to_string())?;
                target.slots.push(slot);
            }
            if let Some(gpu) = gpu {
                target.seq = seq;
                publications.push((node.surface.clone(), gpu, seq));
            }
        }
        Ok(())
    }
}

impl Compositor<App> for Producer {
    fn animating(&self) -> bool { self.active }
    fn draws_own(&self) -> bool { false }
    fn supports_cpu(&self) -> bool { true }

    fn render_cpu(&mut self, frame: &mut CpuFrame<'_, App>) {
        let _ = frame.draw_ui();
    }

    fn render(&mut self, frame: &mut Frame<'_, App>) {
        frame.draw_ui();
        self.active = false;
        let mut publications = Vec::new();
        if let Err(error) = self.produce(frame, &mut publications) {
            eprintln!("Sheet shader surface: {error}");
            self.active = false;
        }
        if !publications.is_empty() {
            frame.encoder.on_submitted_work_done(move || {
                for (surface, gpu, seq) in publications {
                    if let Err(error) = surface.push_gpu_frame(gpu, seq) {
                        eprintln!("Sheet shader frame: {error}");
                    }
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_animated_canvas_jobs_mount_native_surfaces() {
        let shader = sheet_shaders::all().iter().find(|shader| shader.name == "mesh-gradient").unwrap();
        let job = |key, speed, still| Job {
            key,
            shader,
            params: shader.parse_params(&serde_json::json!({ "speed": speed })),
            size: (300.0, 200.0),
            scale: 2.0,
            still,
        };
        let mut surfaces = Shaders::default();
        let mut jobs = vec![
            job(JobKey::Node("live".into()), 1, false),
            job(JobKey::Node("paused".into()), 0, false),
            job(JobKey::Node("still".into()), 1, true),
            job(JobKey::Gallery("mesh-gradient"), 1, false),
        ];
        surfaces.take_animated_nodes(&mut jobs);
        assert_eq!(jobs.len(), 3);
        assert!(surfaces.0.contains_key("live"));
        assert!(!surfaces.0.contains_key("paused"));
        assert!(!surfaces.0.contains_key("still"));

        let mut jobs = vec![job(JobKey::Node("live".into()), 0, false)];
        surfaces.take_animated_nodes(&mut jobs);
        assert_eq!(jobs.len(), 1);
        assert!(surfaces.0.is_empty());
    }
}
