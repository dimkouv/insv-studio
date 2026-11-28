// RGB (gamma-encoded BT.709) → NV12, BT.709 limited range, for the encoder.

@group(0) @binding(0) var rgb: texture_2d<f32>;

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    let p = vec2f(f32((i << 1u) & 2u), f32(i & 2u)) * 2.0 - 1.0;
    return vec4f(p, 0.0, 1.0);
}

const KR: f32 = 0.2126;
const KB: f32 = 0.0722;

fn luma(c: vec3f) -> f32 {
    return KR * c.r + (1.0 - KR - KB) * c.g + KB * c.b;
}

@fragment
fn fs_y(@builtin(position) pos: vec4f) -> @location(0) vec4f {
    let c = textureLoad(rgb, vec2i(pos.xy), 0).rgb;
    return vec4f((16.0 + 219.0 * luma(c)) / 255.0, 0.0, 0.0, 1.0);
}

@fragment
fn fs_uv(@builtin(position) pos: vec4f) -> @location(0) vec4f {
    // 4:2:0 with centred chroma: average the 2×2 block.
    let p = vec2i(pos.xy) * 2;
    let c = (textureLoad(rgb, p, 0).rgb + textureLoad(rgb, p + vec2i(1, 0), 0).rgb
        + textureLoad(rgb, p + vec2i(0, 1), 0).rgb + textureLoad(rgb, p + vec2i(1, 1), 0).rgb) * 0.25;
    let y = luma(c);
    let cb = (c.b - y) / (2.0 * (1.0 - KB));
    let cr = (c.r - y) / (2.0 * (1.0 - KR));
    return vec4f((128.0 + 224.0 * cb) / 255.0, (128.0 + 224.0 * cr) / 255.0, 0.0, 1.0);
}
