// Final pass before encoding: cross-fade between two rendered views, fade
// to black, contrast-adaptive sharpening and a gentle colour lift. Works on
// gamma-encoded BT.709 RGB.

struct Post {
    // weight of `b` (cross-fade), brightness multiplier (fade), sharpening 0..1, vibrance
    params: vec4f,
    // contrast (S-curve amount)
    params2: vec4f,
}

@group(0) @binding(0) var<uniform> p: Post;
@group(0) @binding(1) var a: texture_2d<f32>;
@group(0) @binding(2) var b: texture_2d<f32>;

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    let q = vec2f(f32((i << 1u) & 2u), f32(i & 2u)) * 2.0 - 1.0;
    return vec4f(q, 0.0, 1.0);
}

fn px(pos: vec2i) -> vec3f {
    let q = clamp(pos, vec2i(0), vec2i(textureDimensions(a)) - 1);
    var c = textureLoad(a, q, 0).rgb;
    if p.params.x > 0.0 {
        c = mix(c, textureLoad(b, q, 0).rgb, p.params.x);
    }
    return c;
}

@fragment
fn fs(@builtin(position) pos: vec4f) -> @location(0) vec4f {
    let i = vec2i(pos.xy);
    var c = px(i);
    let sharpen = p.params.z;
    if sharpen > 0.0 {
        // AMD FidelityFX CAS: sharpen less where local contrast is already high,
        // so edges don't ring and noise isn't amplified.
        let n = px(i + vec2i(0, -1));
        let s = px(i + vec2i(0, 1));
        let w = px(i + vec2i(-1, 0));
        let e = px(i + vec2i(1, 0));
        let mn = min(c, min(min(n, s), min(w, e)));
        let mx = max(c, max(max(n, s), max(w, e)));
        let amp = sqrt(clamp(min(mn, 1.0 - mx) / max(mx, vec3f(1e-4)), vec3f(0.0), vec3f(1.0)));
        let k = amp * (-1.0 / mix(8.0, 5.0, sharpen));
        c = clamp((c + (n + s + w + e) * k) / (1.0 + 4.0 * k), vec3f(0.0), vec3f(1.0));
    }
    // Gentle S-curve.
    c = mix(c, c * c * (3.0 - 2.0 * c), p.params2.x);
    // Vibrance: saturate muted colours more than already vivid ones.
    let l = dot(c, vec3f(0.2126, 0.7152, 0.0722));
    let sat = max(c.r, max(c.g, c.b)) - min(c.r, min(c.g, c.b));
    c = mix(vec3f(l), c, 1.0 + p.params.w * (1.0 - sat));
    return vec4f(clamp(c * p.params.y, vec3f(0.0), vec3f(1.0)), 1.0);
}
