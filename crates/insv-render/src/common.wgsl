// Shared by the view shader and the seam analysis: uniforms, lens textures,
// the Mei lens projection and the seam geometry.

struct Lens {
    // Rows of the body → lens rotation.
    rot0: vec4f,
    rot1: vec4f,
    rot2: vec4f,
    // xi, fx, fy, 1 / sensor_size
    proj: vec4f,
    // cx, cy
    center: vec4f,
    // k1, k2, k3
    radial: vec4f,
    // p1, p2
    tangential: vec4f,
}

struct Uniforms {
    // Rows of the view → body rotation.
    view0: vec4f,
    view1: vec4f,
    view2: vec4f,
    // aspect, zoom scale, mode (0 perspective, 1 equirect), output is sRGB
    params: vec4f,
    // blend end angle (rad), blend width (rad), supersample (0/1), perspective
    // depth (0 normal … 1 stereographic)
    blend: vec4f,
    // Colour grade: exposure, contrast, saturation, fade | temperature, tint,
    // vignette, strength | shadow tint, 1 / frame width | highlight tint, 1 / frame height
    grade0: vec4f,
    grade1: vec4f,
    grade2: vec4f,
    grade3: vec4f,
    // Seam: lens 0's axis + analysed half-band (rad) | seam-plane basis e1 |
    // e2 | colour matching (0/1) in w
    seam_axis: vec4f,
    seam_e1: vec4f,
    seam_e2: vec4f,
    seam_t: vec4f,
    lens: array<Lens, 2>,
}

@group(0) @binding(0) var<uniform> u: Uniforms;
@group(0) @binding(1) var samp: sampler;
@group(0) @binding(2) var luma0: texture_2d<f32>;
@group(0) @binding(3) var chroma0: texture_2d<f32>;
@group(0) @binding(4) var luma1: texture_2d<f32>;
@group(0) @binding(5) var chroma1: texture_2d<f32>;
// Per-lens colour correction: (luma gain, Cb offset, Cr offset, valid) at x = lens.
@group(0) @binding(6) var gains: texture_2d<f32>;

const PI: f32 = 3.14159265;
const TAU: f32 = 6.2831853;
const COLS: u32 = 512u;

struct VsOut {
    @builtin(position) pos: vec4f,
    @location(0) ndc: vec2f,
}

@vertex
fn vs(@builtin(vertex_index) i: u32) -> VsOut {
    // One triangle covering the viewport.
    let p = vec2f(f32((i << 1u) & 2u), f32(i & 2u)) * 2.0 - 1.0;
    return VsOut(vec4f(p, 0.0, 1.0), p);
}

// Lens-frame direction, texture coordinates and validity of a body ray.
struct LensHit {
    d: vec3f,
    uv: vec2f,
    ok: bool,
}

fn project(l: Lens, body: vec3f) -> LensHit {
    let d = normalize(vec3f(dot(l.rot0.xyz, body), dot(l.rot1.xyz, body), dot(l.rot2.xyz, body)));
    let m = d.xy / (d.z + l.proj.x);
    let r2 = dot(m, m);
    let radial = 1.0 + r2 * (l.radial.x + r2 * (l.radial.y + r2 * l.radial.z));
    let p1 = l.tangential.x;
    let p2 = l.tangential.y;
    let xd = m.x * radial + 2.0 * p1 * m.x * m.y + p2 * (r2 + 2.0 * m.x * m.x);
    let yd = m.y * radial + p1 * (r2 + 2.0 * m.y * m.y) + 2.0 * p2 * m.x * m.y;
    // Calibration pixel centres are at integer coordinates.
    let uv = (vec2f(l.proj.y * xd, l.proj.z * yd) + l.center.xy + 0.5) * l.proj.w;
    let ok = all(uv >= vec2f(0.0)) && all(uv <= vec2f(1.0)) && d.z > -0.5;
    return LensHit(d, uv, ok);
}

fn seam_dir(phi01: f32, beta: f32) -> vec3f {
    let a = phi01 * TAU;
    return cos(beta) * (cos(a) * u.seam_e1.xyz + sin(a) * u.seam_e2.xyz) + sin(beta) * u.seam_axis.xyz;
}

fn band() -> f32 {
    return u.seam_axis.w;
}

// Lens `k`'s colour correction applied to full-range Y and centred CbCr.
fn match_colour(k: u32, yc: vec3f) -> vec3f {
    if u.seam_t.w < 0.5 {
        return yc;
    }
    let g = textureLoad(gains, vec2i(i32(k), 0), 0);
    if g.w < 0.5 {
        return yc;
    }
    return vec3f(yc.x * g.x, yc.yz + g.yz);
}
