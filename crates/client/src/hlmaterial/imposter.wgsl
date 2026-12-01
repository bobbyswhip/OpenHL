// HL's crosshatch imposter cards (`MM_CombinedCrosshatch_Fixed_Normals`, every tree's last LOD and
// every FarFoliage cluster; docs/research/far-field-rendering.md §1.1), shared by the layers
// FOLIAGE fragment (`LAYERS_IMPOSTER`) and its prepass fragment (imposter_prepass.wgsl), so the
// depth prepass and the main pass discard the same pixels.
//
// Kit graph (bTangentSpaceNormal = False):
//   Normal      = normalize(Transform[Camera -> World](NormalTex.rgb * lerp((-1,-1,-1), (1,-1,-1),
//                 TwoSidedSign * 0.5 + 0.5)))      -- the normal map is in camera space
//   OpacityMask = ShadowReplace(DitherTemporalAA((1 - Opacity.R + Opacity_Mask_Offset) *
//                 pow(|VertexNormalWS . normalize(ObjectPositionWS - CameraPositionWS)|, 1.25) *
//                 PerInstanceFadeAmount), shadow: without the view term)
#define_import_path openhl::imposter

#import bevy_pbr::mesh_view_bindings::view

// UE's masked clip value (the master leaves OpacityMaskClipValue at its 1/3 default):
// DitherTemporalAA adds (noise - 0.5), so coverage ~= fade + (0.5 - 1/3).
const CLIP_BIAS: f32 = 0.16666667;

fn jittered() -> bool {
    return view.clip_from_view[2].x != 0.0 || view.clip_from_view[2].y != 0.0;
}

// DitherTemporalAA stand-in: interleaved gradient noise, static by default; walking per frame
// under TAA only with `OPENHL_IMPOSTER_TEMPORAL=1` (`IMPOSTER_TEMPORAL`): the walk flickered where
// our TAA can't converge (2026-10-04 owner report).
fn noise(frag: vec2<f32>) -> f32 {
    var p = floor(frag);
#ifdef IMPOSTER_TEMPORAL
    if jittered() {
        p = p + 5.588238 * f32(view.frame_count % 64u);
    }
#endif
    return fract(52.9829189 * fract(dot(p, vec2<f32>(0.06711056, 0.00583715))));
}

// The card's plane normal from screen derivatives of the world position (cards are flat quads, so
// this is UE's VertexNormalWS up to sign, which the abs() below ignores). Call it in uniform
// control flow, before any discard.
fn face_normal(world_pos: vec3<f32>) -> vec3<f32> {
    let n = cross(dpdy(world_pos), dpdx(world_pos));
    let l = length(n);
    return select(vec3<f32>(0.0, 1.0, 0.0), n / max(l, 1e-12), l > 1e-12);
}

// ShadowReplace: directional shadow views (orthographic) cast the whole card.
fn shadow_view() -> bool {
    return view.clip_from_view[3][3] == 1.0;
}

// True when the pixel survives the view-angle fade (cards turned edge-on to the camera dither out).
fn keep(world_pos: vec3<f32>, face_n: vec3<f32>, frag: vec2<f32>) -> bool {
    if shadow_view() {
        return true;
    }
    let v = normalize(world_pos - view.world_position);
    let fade = pow(abs(dot(face_n, v)), 1.25);
    return fade + CLIP_BIAS > noise(frag);
}

// World normal from a camera-space normal-map sample (UE camera space: X right, Y up, Z forward;
// Bevy view space: Z backward). Front faces: (x, -y, -z)_UE = (x, -y, z)_Bevy; back faces mirror X.
fn camera_normal(t: vec4<f32>, is_front: bool) -> vec3<f32> {
    let xy = t.rg * 2.0 - 1.0;
    let z = sqrt(max(1.0 - dot(xy, xy), 0.0));
    let s = select(-1.0, 1.0, is_front);
    let nv = vec3<f32>(s * xy.x, -xy.y, z);
    return normalize((view.world_from_view * vec4<f32>(nv, 0.0)).xyz);
}

// No normal map bound yet: the card faces the camera.
fn camera_facing_normal() -> vec3<f32> {
    return normalize((view.world_from_view * vec4<f32>(0.0, 0.0, 1.0, 0.0)).xyz);
}
