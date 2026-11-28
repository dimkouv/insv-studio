// Seam analysis (prefixed with common.wgsl), per frame:
//
//   colour: per-azimuth mean Y/Cb/Cr of each lens where both see the seam
//   reduce: per-lens correction towards the mean of both, smoothed in time

struct Analysis {
    // Restart temporal smoothing (1) or continue (0).
    reset: f32,
    pad0: f32,
    pad1: f32,
    pad2: f32,
}

@group(1) @binding(0) var<uniform> a: Analysis;
@group(1) @binding(1) var input: texture_2d<f32>;

// Mean (Y, Cb, Cr, count) of lens `y` (0/1) where both lenses see the seam.
@fragment
fn fs_colour(@builtin(position) pos: vec4f) -> @location(0) vec4f {
    let col = u32(pos.x);
    let k = u32(pos.y);
    var acc = vec4f(0.0);
    for (var i = 0u; i < 2u; i++) {
        let phi = (f32(col) + 0.25 + 0.5 * f32(i)) / f32(COLS);
        for (var j = 0u; j < 12u; j++) {
            let beta = (-0.6 + 1.2 * (f32(j) + 0.5) / 12.0) * band();
            let d = seam_dir(phi, beta);
            let h0 = project(u.lens[0], d);
            let h1 = project(u.lens[1], d);
            if !(h0.ok && h1.ok) {
                continue;
            }
            let y0 = textureSampleLevel(luma0, samp, h0.uv, 0.0).r;
            let y1 = textureSampleLevel(luma1, samp, h1.uv, 0.0).r;
            // Clipped highlights say nothing about exposure.
            if max(y0, y1) > 0.97 || min(y0, y1) < 0.03 {
                continue;
            }
            if k == 0u {
                acc += vec4f(y0, textureSampleLevel(chroma0, samp, h0.uv, 0.0).rg - 0.5, 1.0);
            } else {
                acc += vec4f(y1, textureSampleLevel(chroma1, samp, h1.uv, 0.0).rg - 0.5, 1.0);
            }
        }
    }
    return acc;
}

// Per-lens correction towards the average of both lenses, smoothed in time.
@fragment
fn fs_reduce(@builtin(position) pos: vec4f) -> @location(0) vec4f {
    let k = i32(pos.x);
    var m0 = vec4f(0.0);
    var m1 = vec4f(0.0);
    for (var c = 0; c < i32(COLS); c++) {
        m0 += textureLoad(input, vec2i(c, 0), 0);
        m1 += textureLoad(input, vec2i(c, 1), 0);
    }
    let previous = textureLoad(gains, vec2i(k, 0), 0);
    if m0.w < 50.0 || m1.w < 50.0 {
        return previous;
    }
    let mean0 = m0.xyz / m0.w;
    let mean1 = m1.xyz / m1.w;
    let goal = 0.5 * (mean0 + mean1);
    let own = select(mean1, mean0, k == 0);
    let correction = vec4f(clamp(goal.x / max(own.x, 1e-3), 0.75, 1.33), goal.yz - own.yz, 1.0);
    let rate = select(0.08, 1.0, a.reset > 0.5 || previous.w < 0.5);
    return mix(previous, correction, rate);
}
