//! Liquid glass inside the window (macOS). Native `NSGlassEffectView` only sees what is behind
//! the window, so chrome floating over Sheet's own content (the canvas toolbar, menus, the
//! palette, slider and segmented knobs) is drawn here instead: each `El::effect(LENS)` slot
//! becomes a rune-fx lens that refracts, frosts and rims what Rune drew beneath it.
//!
//! An element opts in with [`glass_layer`] as its first child; the slot's data says how frosted
//! the glass is, how much it leans toward its own shade (so text on it stays readable) and
//! which grey that shade is. Other platforms never mount a slot and keep their flat chrome.

use std::time::Instant;

use rune::compose::{Compositor, DeviceKey, EffectSlot, Frame};
use rune::render::{EffectPhase, EffectSite};
use rune::wgpu;
use rune::{El, effect};
use rune_fx::{Fx, FxFrame, FxOptions, FxRenderer, FxSlot, LensParams, Shape, rgb};

use crate::App;

/// The effect mark every glass slot carries.
pub const LENS: u32 = 0x4c45;

/// How a piece of chrome wears its glass.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Glass {
    /// 0 clear (the backdrop refracts sharp) to 1 frosted.
    pub frost: f32,
    /// 0..1: how far the body leans toward its shade, so labels read over busy content.
    pub veil: f32,
    /// The grey the body leans toward: 1 white (light appearance) down to a smoked grey in
    /// dark. Each role has its own, so a knob reads lighter than the track under it and a menu
    /// stays dark enough for its text.
    pub shade: f32,
    /// The rim's width in points: thicker glass bends more at its edge.
    pub bevel: f32,
}

impl Glass {
    /// Toolbars and pills over the canvas: clear glass the design bends through, with a smoked
    /// body just deep enough for the icons on it to read over busy content.
    pub fn chrome(dark: bool) -> Glass {
        if dark { Glass { frost: 0.0, veil: 0.32, shade: 0.1, bevel: 14.0 } } else { Glass { frost: 0.0, veil: 0.4, shade: 1.0, bevel: 14.0 } }
    }

    /// Menus and toasts: frosted, with more body, as text sits on them.
    pub fn panel(dark: bool) -> Glass {
        if dark { Glass { frost: 0.8, veil: 0.72, shade: 0.12, bevel: 10.0 } } else { Glass { frost: 0.8, veil: 0.72, shade: 1.0, bevel: 10.0 } }
    }

    /// Small knobs (the chosen segment, a slider's pill): a drop of glass a shade brighter
    /// than its track, so the choice reads.
    pub fn knob(dark: bool) -> Glass {
        if dark { Glass { frost: 0.0, veil: 0.14, shade: 0.75, bevel: 8.0 } } else { Glass { frost: 0.0, veil: 0.9, shade: 1.0, bevel: 8.0 } }
    }

    /// Tracks, capsules and buttons on the window's vibrancy (segmented tabs, the search
    /// field, ghost buttons): clear glass, the vibrancy showing through with only a whisper of
    /// body and a lit rim.
    pub fn clear(dark: bool) -> Glass {
        if dark { Glass { frost: 0.0, veil: 0.06, shade: 0.6, bevel: 10.0 } } else { Glass { frost: 0.0, veil: 0.22, shade: 0.86, bevel: 10.0 } }
    }

    /// A knob while it is held: a clear drop with a deep rim, so the track bends through it.
    pub fn drop(dark: bool) -> Glass {
        if dark { Glass { frost: 0.0, veil: 0.04, shade: 0.6, bevel: 12.0 } } else { Glass { frost: 0.0, veil: 0.06, shade: 1.0, bevel: 12.0 } }
    }
}

/// Whether in-window glass is drawn: macOS only.
pub const ON: bool = cfg!(target_os = "macos");

/// The glass slot to put first inside an element: it fills the element's box (and corner
/// radius) and draws the lens there, under the element's other children.
pub fn glass_layer(g: Glass, radius: f32) -> El {
    effect(LENS).effect_data([g.frost, g.veil, g.shade, g.bevel]).effect_backdrop(true).absolute(0.0, 0.0).w_full().h_full().radius(radius)
}

/// The lens for one slot. No lens shadow and no multiplicative tint: both read as a grey,
/// dirty glass. The body leans toward its shade through `veil` only; where the window is
/// clear (its vibrancy) the glass stays that clear too (vendored rune-fx keeps the backdrop's
/// alpha). The rim is a thin specular line, brightest where it faces the light (top left) with
/// a fainter counter-light (bottom right). On dark glass it stays quiet: a bright one reads as a
/// white outline, not light on glass. Light glass (shade 0.85 and up) takes a stronger one.
fn lens(d: [f32; 4]) -> LensParams {
    let shade = d[2].clamp(0.0, 1.0);
    let g = (shade * 255.0).round() as u32;
    let rim = if shade >= 0.85 { 0.7 } else { 0.38 };
    LensParams {
        bevel: d[3].max(2.0),
        depth: d[3].max(2.0) * 0.6,
        dispersion: 0.08,
        magnification: 1.0,
        frost: d[0].clamp(0.0, 1.0),
        shadow: 0.0,
        rim,
        tint: rgb((g << 16) | (g << 8) | g),
        tint_amount: 0.0,
        veil: d[1].clamp(0.0, 1.0),
        ..Default::default()
    }
}

fn shape(slot: &EffectSlot<'_>) -> Shape {
    let [x, y, w, h] = slot.rect.map(|v| v / slot.scale);
    let radius = slot.instance.radii.iter().map(|v| v.abs()).fold(0.0, f32::max) / slot.scale;
    Shape::rounded(x, y, w, h, radius)
}

pub struct SheetCompositor {
    glass: bool,
    start: Instant,
    animated: bool,
    shaders: sheet_shaders::direct::Renderer,
    key: Option<(DeviceKey, wgpu::TextureFormat)>,
    fx: Option<FxRenderer>,
}

impl SheetCompositor {
    pub fn new(glass: bool) -> Self {
        Self { glass, start: Instant::now(), animated: false, shaders: Default::default(), key: None, fx: None }
    }
}

impl Compositor<App> for SheetCompositor {
    fn animating(&self) -> bool {
        self.animated
    }

    fn draws_own(&self) -> bool {
        false
    }

    fn release_gpu(&mut self) {
        self.animated = false;
        self.key = None;
        self.fx = None;
        self.shaders = Default::default();
    }

    fn render(&mut self, frame: &mut Frame<'_, App>) {
        let key = (frame.device_key(), frame.format);
        if self.key != Some(key) {
            self.fx = None;
            self.shaders = Default::default();
            self.key = Some(key);
        }
        self.animated = false;
        self.shaders.begin_frame();
        if frame.rt.effect_slots().next().is_none() {
            self.shaders.end_prepare();
            frame.draw_ui();
            return;
        }
        frame.prepare_ui();
        let (device, queue, size, format) = (frame.device, frame.queue, frame.size, frame.format);
        let mut at = Vec::new();
        let mut layers = Vec::new();
        let mut placements = Vec::new();
        if self.glass {
            for slot in frame.rt.effect_slots().filter(|slot| slot.scale > 0.0 && slot.mark == LENS) {
                at.push(slot.index);
                layers.push(Fx::lens(lens(slot.data)).on(shape(&slot)));
                placements.push(FxSlot::default().scale(slot.scale).clip(slot.instance.clip, slot.instance.fade));
            }
        }
        let rt = &*frame.rt;
        let clear = rt.clear_color();
        let editor = rt.state.editor();
        let elapsed = self.start.elapsed().as_secs_f32();
        let shaders = &mut self.shaders;
        let animated = &mut self.animated;
        let input_for = |mark, data| {
            let mut input = editor.and_then(|ed| ed.live_shaders.input(mark, data))
                .or_else(|| crate::shader_view::gallery_input(mark, data))?;
            input.still |= rt.state.headless;
            Some(input)
        };
        for slot in rt.effect_slots() {
            if let Some(input) = input_for(slot.mark, slot.data) {
                shaders.prepare(device, queue, frame.encoder, slot, &input, elapsed);
            }
        }
        shaders.end_prepare();
        let mut draw_shader = |pass: &mut wgpu::RenderPass<'_>, site: &EffectSite<'_>| {
            if let Some(input) = input_for(site.mark, site.data) {
                *animated |= shaders.draw(device, pass, site, &input);
            }
        };
        if layers.is_empty() {
            frame.ui.draw_with(frame.encoder, frame.target, clear, &mut draw_shader);
            return;
        }
        let fx = self.fx.get_or_insert_with(|| {
            let mut fx = FxRenderer::new(device, format, FxOptions { dither: true });
            fx.add_format(device, wgpu::TextureFormat::Rgba16Float);
            fx
        });
        fx.set_srgb_blend(rt.srgb_blend());
        fx.prepare_with_encoder(
            device,
            queue,
            frame.encoder,
            &FxFrame { viewport: [size.0, size.1], scale: 1.0, layers: &layers, backdrop: None, sources: &[] },
            &placements,
        );
        frame.ui.draw_with_backdrop(frame.encoder, frame.target, clear, &mut |phase, site: &EffectSite<'_>| {
            let Ok(k) = at.binary_search(&site.index) else {
                if let EffectPhase::Draw(pass) = phase { draw_shader(pass, site); }
                return;
            };
            match phase {
                EffectPhase::Backdrop(enc) => {
                    if let Some(backdrop) = site.backdrop {
                        fx.blur_backdrop(device, queue, enc, backdrop, k);
                    }
                }
                EffectPhase::Draw(pass) => fx.draw_layer_in(pass, site.format, site.origin, k),
            }
        });
    }
}
