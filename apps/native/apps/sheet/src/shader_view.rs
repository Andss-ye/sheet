use std::collections::HashMap;

use sheet_shaders::{Params, Shader, direct::Input};

const FIRST_NODE: u32 = 0x10000;
const FIRST_GALLERY: u32 = 0x8000;

struct NodeShader {
    rect: [f32; 4],
    shader: &'static Shader,
    params: Params,
}

pub(crate) struct LiveShaders {
    version: Option<u64>,
    marks: HashMap<String, u32>,
    nodes: HashMap<u32, NodeShader>,
    next_mark: u32,
    scale: f32,
    view: Option<[f32; 4]>,
}

impl Default for LiveShaders {
    fn default() -> Self {
        Self { version: None, marks: HashMap::new(), nodes: HashMap::new(), next_mark: FIRST_NODE, scale: 2.0, view: None }
    }
}

fn on_screen(view: Option<[f32; 4]>, [x, y, w, h]: [f32; 4]) -> bool {
    view.is_none_or(|[x0, y0, x1, y1]| x + w >= x0 && x <= x1 && y + h >= y0 && y <= y1)
}

impl LiveShaders {
    pub fn sync(
        &mut self, version: u64, layout: &sheet_layout::Layout, styled: &sheet_css::StyledTree,
        doc: &sheet_model::Document, zoom: f32, view: Option<[f32; 4]>,
    ) {
        if self.version != Some(version) {
            self.version = Some(version);
            let mut previous = std::mem::take(&mut self.marks);
            self.nodes.clear();
            for b in layout.boxes.iter().filter(|b| !b.anonymous) {
                let node = &styled.nodes[b.styled];
                if !node.attributes.contains_key(sheet_shaders::NAME_ATTRIBUTE) { continue; }
                let Some(id) = node.node_id() else { continue };
                let Some((shader, params)) = sheet_shaders::info(doc.nodes.get(id)) else { continue };
                let mark = *self.marks.entry(id.to_owned()).or_insert_with(|| previous.remove(id).unwrap_or_else(|| {
                    let mark = self.next_mark;
                    self.next_mark += 1;
                    mark
                }));
                self.nodes.insert(mark, NodeShader { rect: b.rect, shader, params });
            }
        }
        self.view = view;
        let zoom_scale = (2.0 * zoom).log2().ceil().exp2().clamp(0.25, 2.0);
        let visible: f32 = self.nodes.values().filter(|node| on_screen(view, node.rect))
            .map(|node| node.rect[2] * node.rect[3] * zoom_scale * zoom_scale).sum();
        const BUDGET: f32 = 2.5e6;
        let factor = if visible > BUDGET { ((BUDGET / visible).sqrt() * 8.0).floor().max(1.0) / 8.0 } else { 1.0 };
        self.scale = (zoom_scale * factor).max(0.25);
    }

    pub fn input(&self, mark: u32, radii: [f32; 4]) -> Option<Input<'_>> {
        let node = self.nodes.get(&mark)?;
        let visible = on_screen(self.view, node.rect);
        Some(Input {
            shader: node.shader, params: &node.params, size: (node.rect[2], node.rect[3]),
            scale: if visible { self.scale } else { 0.25 }, still: !visible, radii,
        })
    }
}

impl sheet_render::Media for LiveShaders {
    fn frame(&self, _: &str) -> Option<rune::Pixels> { None }

    fn effect(&self, node: &str) -> Option<u32> {
        self.marks.get(node).copied()
    }
}

pub(crate) fn gallery_mark(index: usize) -> u32 {
    FIRST_GALLERY + index as u32
}

pub(crate) fn gallery_input(mark: u32, radii: [f32; 4]) -> Option<Input<'static>> {
    let index = mark.checked_sub(FIRST_GALLERY)? as usize;
    let shaders = sheet_shaders::all();
    let shader = shaders.get(index)?;
    static DEFAULTS: std::sync::OnceLock<Vec<Params>> = std::sync::OnceLock::new();
    let params = DEFAULTS.get_or_init(|| shaders.iter().map(Shader::defaults).collect()).get(index)?;
    Some(Input { shader, params, size: crate::editor::GALLERY_TILE, scale: 2.0, still: false, radii })
}
