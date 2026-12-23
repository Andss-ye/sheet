use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::Instant;

use rune::NativeSurface;
use rune::compose::{Compositor, CpuFrame, DeviceKey, Frame};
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
    pub fn take_nodes(&mut self, jobs: &mut Vec<Job>) {
        let mut old = std::mem::take(&mut self.0);
        jobs.retain(|job| {
            let JobKey::Node(id) = &job.key else { return true; };
            let node = old.remove(id).filter(|old| {
                std::ptr::eq(old.job.shader, job.shader)
                    && old.job.params == job.params && old.job.size == job.size
                    && old.job.scale == job.scale && old.job.still == job.still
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

#[derive(Default)]
pub struct Producer {
    key: Option<DeviceKey>,
    targets: HashMap<String, Target>,
    start: Option<Instant>,
    active: bool,
}

impl Producer {
    fn produce(&mut self, frame: &mut Frame<'_, App>) -> Result<(), String> {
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
        let elapsed = self.start.get_or_insert_with(Instant::now).elapsed().as_secs_f32();
        let wake = frame.rt.core().frame.live.waker();
        for (id, node) in nodes {
            let target = self.targets.entry(id.clone()).or_insert_with(|| Target {
                node: node.clone(),
                renderer: Renderer::for_target(frame.device, frame.queue, ShaderSurface::FORMAT),
                slots: Vec::new(),
                seq: 0,
            });
            let Job { shader, params, size, scale, still, .. } = &node.job;
            let animated = !still && params.number("speed") != 0.0;
            if !animated && target.seq != 0 { continue; }
            self.active |= animated;
            let seconds = if animated { STILL_SECONDS + elapsed } else { STILL_SECONDS };
            let draw = Draw::new(shader, params, *size, *scale, seconds);
            let seq = target.seq + 1;
            let publish = || {
                let surface = node.surface.clone();
                let wake = (!animated).then(|| wake.clone());
                move |gpu| {
                    if let Err(error) = surface.push_gpu_frame(gpu, seq) {
                        eprintln!("Sheet shader frame: {error}");
                    } else if let Some(wake) = wake {
                        wake.notify();
                    }
                }
            };
            let mut encoded = false;
            for slot in &target.slots {
                if slot.encode(draw, &mut target.renderer, frame.encoder, publish()).map_err(|e| e.to_string())? {
                    encoded = true;
                    break;
                }
            }
            if !encoded && target.slots.len() < 3 {
                let slot = ShaderSurface::new(frame.device, draw.pixel_size())?;
                encoded = slot.encode(draw, &mut target.renderer, frame.encoder, publish()).map_err(|e| e.to_string())?;
                target.slots.push(slot);
            }
            if encoded { target.seq = seq; }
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
        if let Err(error) = self.produce(frame) {
            eprintln!("Sheet shader surface: {error}");
            self.active = false;
        }
    }
}
