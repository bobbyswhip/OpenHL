// OpenHL patch (scenecost 2026-10-31, `OPENHL_VOLFOG_HALF=1`): composites the half-resolution volumetric
// fog onto the view. The fog volumes were raymarched at half resolution into `fog_half`, each blended as
// the stock pass blends onto the view: rgb = in-scatter (premultiplied), a = the remaining transmittance
// of the background (cleared to 1, multiplied by 1 - alpha per volume). Here: view = fog.rgb + view × fog.a
// (pipeline blend One / SrcAlpha), so the result equals the volumes blended one by one onto the view.
//
// Upsampling is depth-aware: each half texel was marched to the nearest depth of its 2x2 full-resolution
// block (vendor review fix H1; `openhl_block_depth` below is the march's own function, keep the two in
// step). A full-resolution pixel takes the bilinear neighbours whose block depth matches its own
// (relative difference of reversed-Z depth, scale-free), and the closest-depth neighbour alone where
// none match. A thin object covering any pixel of a block owns that texel, so silhouettes (a lamp post
// in front of the street, a banner against the sky) keep their own fog whatever their screen position.

#import bevy_core_pipeline::fullscreen_vertex_shader::FullscreenVertexOutput

@group(0) @binding(0) var fog_half: texture_2d<f32>;
@group(0) @binding(1) var depth_full: texture_depth_2d;

// The nearest scene depth (reversed Z: the largest) of half texel `h`'s 2x2 block; `last` = the depth
// texture's size - 1 (odd-sized views clamp).
fn openhl_block_depth(h: vec2<i32>, last: vec2<i32>) -> f32 {
    let p0 = min(h * 2, last);
    let p1 = min(h * 2 + 1, last);
    return max(
        max(textureLoad(depth_full, p0, 0), textureLoad(depth_full, vec2(p1.x, p0.y), 0)),
        max(textureLoad(depth_full, vec2(p0.x, p1.y), 0), textureLoad(depth_full, p1, 0)));
}

@fragment
fn fragment(in: FullscreenVertexOutput) -> @location(0) vec4<f32> {
    let full = vec2<i32>(textureDimensions(depth_full));
    let half = vec2<i32>(textureDimensions(fog_half));
    let p = min(vec2<i32>(in.position.xy), full - 1);
    let d = textureLoad(depth_full, p, 0);

    // Half texel i is centred on full-resolution x = 2i + 1 (the corner between pixels 2i and 2i + 1).
    let f = (in.position.xy - 1.0) * 0.5;
    let base = vec2<i32>(floor(f));
    let w = f - floor(f);

    var acc = vec4(0.0);
    var wsum = 0.0;
    var best = vec4(0.0, 0.0, 0.0, 1.0);
    var best_rel = 1e9;
    for (var k = 0u; k < 4u; k += 1u) {
        let o = vec2<i32>(i32(k & 1u), i32(k >> 1u));
        let t = clamp(base + o, vec2<i32>(0), half - 1);
        let dr = openhl_block_depth(t, full - 1);
        let rel = abs(dr - d) / max(max(dr, d), 1e-7);
        let fog = textureLoad(fog_half, t, 0);
        let bw = select(1.0 - w.x, w.x, o.x == 1) * select(1.0 - w.y, w.y, o.y == 1);
        let dw = bw * exp2(-rel * 200.0);
        acc += fog * dw;
        wsum += dw;
        if (rel < best_rel) {
            best_rel = rel;
            best = fog;
        }
    }
    if (wsum < 1e-3) {
        return best;
    }
    return acc / wsum;
}
