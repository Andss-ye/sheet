struct Draw {
    rect: vec4f,
    uv: vec4f,
    surface: vec4f,
    radii: vec4f,
    clip: vec4f,
    origin_stops: vec4f,
    fade: vec4u,
}

@group(0) @binding(0) var<uniform> draw: Draw;
@group(0) @binding(1) var source: texture_2d<f32>;

@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    let vertices = array<vec2f, 6>(vec2f(0., 1.), vec2f(1., 1.), vec2f(0., 0.), vec2f(0., 0.), vec2f(1., 1.), vec2f(1., 0.));
    let pixel = draw.rect.xy + vertices[i] * draw.rect.zw - draw.origin_stops.xy;
    return vec4f(pixel / draw.surface.xy * vec2f(2., -2.) + vec2f(-1., 1.), 0., 1.);
}

fn paper_texel(p: vec2i) -> vec4f {
    let rgba = textureLoad(source, p, 0);
    let a = u32(round(rgba.a * 255.));
    if a == 0u { return vec4f(0.); }
    let premul = vec3u(round(rgba.rgb * 255.));
    // Match the legacy RGBA8 readback's integer unpremultiply before filtering.
    let bytes = min((premul * 255u + a / 2u) / a, vec3u(255u));
    let srgb = vec3f(bytes) / 255.;
    var color = srgb;
    if draw.surface.z != 0. {
        color = select(pow((srgb + 0.055) / 1.055, vec3f(2.4)), srgb / 12.92, srgb <= vec3f(0.04045));
    }
    return vec4f(color * rgba.a, rgba.a);
}

@fragment fn fs(@builtin(position) pos: vec4f) -> @location(0) vec4f {
    let screen = pos.xy + draw.origin_stops.xy;
    let p = screen - draw.rect.xy;
    let local = p * draw.uv.zw / draw.rect.zw - 0.5;
    let base = vec2i(floor(local));
    let f = fract(local);
    let lo = vec2i(draw.uv.xy);
    let hi = min(lo + max(vec2i(draw.uv.zw) - vec2i(1), vec2i(0)), vec2i(textureDimensions(source)) - vec2i(1));
    let a = clamp(lo + base, lo, hi);
    let b = clamp(lo + base + vec2i(1), lo, hi);
    let color = mix(mix(paper_texel(a), paper_texel(vec2i(b.x, a.y)), f.x),
                    mix(paper_texel(vec2i(a.x, b.y)), paper_texel(b), f.x), f.y);
    let half = draw.rect.zw * 0.5;
    let coverage = clamp(0.5 - sd_rounded(p - half, half, draw.radii), 0., 1.);
    let clip = clip_alpha_stops(screen, draw.clip, draw.fade, draw.origin_stops.zw);
    return color * (draw.surface.w * coverage) * clip;
}
