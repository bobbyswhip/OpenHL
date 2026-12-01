// OpenHL far terrain sun shadow (terrain/heightshadow.rs, WP-FL3): the shared, binding-free half.
//
// HL's heightfield distance-field shadow analogue (r.DistanceFieldShadowing, landscape only, 1 km):
// march toward the sun over the world's landscape max-height texture (HEIGHT_TEXTURE: R16Float,
// HS_CELL_M texels, toroidal in world XZ: uv = xz / (N * HS_CELL_M), repeat; -10000 = no landscape)
// beyond the sun's last cascade, and take the occluded share of the sun's diffuse term away.
//
// The texture lives at a different binding in each material (terrain.wgsl: 106/107; the bindless
// layers.wgsl: its binding arrays), so each shader writes the march loop with its own sample:
//
//     var t = HS_FIRST_M; var vis = 1.0;
//     for (var i = 0; i < HS_STEPS; i++) {
//         let q = p + l * t;
//         vis = min(vis, hs_occlusion(q.y, <height at q.xz>, t));
//         t = t * HS_GROWTH;
//         if (vis <= 0.0 || t > HS_MAX_M) { break; }
//     }
#define_import_path openhl::height_shadow

#import bevy_pbr::{
    mesh_view_bindings as view_bindings,
    mesh_view_types::{DIRECTIONAL_LIGHT_FLAGS_SHADOWS_ENABLED_BIT, DIRECTIONAL_LIGHT_FLAGS_CONTACT_SHADOWS_ENABLED_BIT},
    view_transformations::position_world_to_view,
    pbr_types::PbrInput,
    pbr_functions,
    lighting,
    shadows,
}

// rc182: true = the loss is the sun term exactly as Bevy added it (`hs_sun_loss_pbr`); heightshadow.rs
// writes false here for `OPENHL_HS_SUN_MATCH=0` (the pre-rc182 `hs_sun_loss`).
const HS_SUN_MATCH: bool = true;

// Must match heightshadow.rs CELL_M.
const HS_CELL_M: f32 = 8.0;
const HS_STEPS: i32 = 24;
const HS_FIRST_M: f32 = 10.0;
const HS_GROWTH: f32 = 1.22;
const HS_MAX_M: f32 = 1000.0;
const HS_INV_PI: f32 = 0.31830988;

// Texture coordinate of world XZ `p` in a height texture `n` texels wide.
fn hs_uv(p: vec2<f32>, n: f32) -> vec2<f32> {
    return p / (n * HS_CELL_M);
}

// Visibility of one march sample at ray height `q_y` over terrain height `h`, `t` metres out:
// soft by a penumbra growing with distance.
fn hs_occlusion(q_y: f32, h: f32, t: f32) -> f32 {
    let w = 1.0 + t * 0.04;
    return clamp((q_y + 1.0 - h) / w + 0.5, 0.0, 1.0);
}

// The shadowed sun beyond its last cascade at `world_pos`: xyz = direction to the sun, w = the fade
// (0 inside the cascades, ramping to 1 over the last 20 % of their range). w = 0: nothing to do;
// also 0 below a sun 0.02 above the horizon (the march would not leave the ground).
fn hs_sun_fade(world_pos: vec3<f32>) -> vec4<f32> {
    let n_dl = view_bindings::lights.n_directional_lights;
    for (var i = 0u; i < n_dl; i++) {
        let light = view_bindings::lights.directional_lights[i];
        if ((light.flags & DIRECTIONAL_LIGHT_FLAGS_SHADOWS_ENABLED_BIT) == 0u || light.num_cascades == 0u) {
            continue;
        }
        let far = light.cascades[light.num_cascades - 1u].far_bound;
        let depth = -position_world_to_view(world_pos).z;
        let l = light.direction_to_light;
        var fade = smoothstep(far * 0.8, far, depth);
        if (l.y <= 0.02) {
            fade = 0.0;
        }
        return vec4<f32>(l, fade);
    }
    return vec4<f32>(0.0, 1.0, 0.0, 0.0);
}

// The colour to subtract from the lit output: the occluded share (1 - vis) × fade of the shadowed
// sun's diffuse term (Bevy's albedo / pi × NoL × colour, times exposure).
fn hs_sun_loss(albedo: vec3<f32>, n: vec3<f32>, vis: f32, sun: vec4<f32>) -> vec3<f32> {
    let n_dl = view_bindings::lights.n_directional_lights;
    for (var i = 0u; i < n_dl; i++) {
        let light = view_bindings::lights.directional_lights[i];
        if ((light.flags & DIRECTIONAL_LIGHT_FLAGS_SHADOWS_ENABLED_BIT) == 0u || light.num_cascades == 0u) {
            continue;
        }
        // OpenHL: an HL pseudo light (flag bit 4) added no surface light, so there is none to take away.
        if ((light.flags & 16u) != 0u) {
            return vec3<f32>(0.0);
        }
        let nol = max(dot(n, sun.xyz), 0.0);
        return albedo * HS_INV_PI * nol * light.color.rgb * view_bindings::view.exposure * (1.0 - vis) * sun.w;
    }
    return vec3<f32>(0.0);
}

// rc182: the colour to subtract so that the shadowed sun's diffuse term ends up multiplied by the
// heightfield visibility, computed from the sun term exactly as Bevy's `directional_light` added it
// to `apply_pbr_lighting(in)`'s output: Burley diffuse x NoL x colour x the cloud cookie x the
// atmosphere's transmittance (`openhl_directional_atmosphere`) x the screen-space contact shadow,
// and against the cascade shadow already applied in the last cascade's fade band:
//   wanted visibility v = mix(1, vis, fade); Bevy applied s (cascade, 1 beyond the cascades);
//   loss = sun x contact x max(s - v, 0)   (min(s, v) is what remains: never shadowed twice).
// `hs_sun_loss` (pre-rc182) subtracted albedo / pi x NoL x colour x (1 - vis) x fade: at a low,
// clouded sun the real term is a small part of that (transmittance ~0.1-0.6 per channel at 6 deg,
// cookie down to 0.02-0.15) and in the fade band it was taken off the cascade's shadow again, so
// the subtraction ate the sky / GI light and clamped far terrain and rocks to black.
fn hs_sun_loss_pbr(in: PbrInput, vis: f32, sun: vec4<f32>) -> vec3<f32> {
    let n_dl = view_bindings::lights.n_directional_lights;
    for (var i = 0u; i < n_dl; i++) {
        let light = view_bindings::lights.directional_lights[i];
        if ((light.flags & DIRECTIONAL_LIGHT_FLAGS_SHADOWS_ENABLED_BIT) == 0u || light.num_cascades == 0u) {
            continue;
        }
        // An HL pseudo light (flag bit 4) added no surface light, so there is none to take away.
        if ((light.flags & 16u) != 0u) {
            return vec3<f32>(0.0);
        }
        let L = light.direction_to_light;
        let N = in.N;
        let nol = saturate(dot(N, L));
        if (nol <= 0.0) {
            return vec3<f32>(0.0);
        }
        let v_far = mix(1.0, vis, sun.w);
        // Inside the last cascade's fade band Bevy already applied the cascade shadow.
        var s = 1.0;
        if (sun.w < 1.0) {
            let view_z = position_world_to_view(in.world_position.xyz).z;
            s = shadows::fetch_directional_shadow(i, in.world_position, in.world_normal, view_z, in.frag_coord.xy);
        }
        let lost = max(s - v_far, 0.0);
        if (lost <= 0.0) {
            return vec3<f32>(0.0);
        }
        var contact = 1.0;
#ifdef CONTACT_SHADOWS
#ifdef DEPTH_PREPASS
        let steps = view_bindings::contact_shadows_settings.linear_steps;
        if (steps > 0u && (light.flags & DIRECTIONAL_LIGHT_FLAGS_CONTACT_SHADOWS_ENABLED_BIT) != 0u) {
            contact = pbr_functions::calculate_contact_shadow(in.world_position.xyz, in.frag_coord.xy, L, steps);
        }
#endif
#endif
        // Bevy's Fd_Burley with the same inputs (derive_lighting_input, NdotV floor, roughness clamp).
        let V = in.V;
        let H = normalize(L + V);
        let loh = saturate(dot(L, H));
        let nov = max(dot(N, V), 0.0001);
        let r = lighting::perceptualRoughnessToRoughness(in.material.perceptual_roughness);
        let f90 = 0.5 + 2.0 * r * loh * loh;
        let burley = lighting::F_Schlick(1.0, f90, nol) * lighting::F_Schlick(1.0, f90, nov) * HS_INV_PI;
        let diffuse = pbr_functions::calculate_diffuse_color(
            in.material.base_color.rgb,
            in.material.metallic,
            in.material.specular_transmission,
            in.material.diffuse_transmission,
        );
        // The cloud cookie, as `directional_light` samples it.
        var cookie = 1.0;
#ifdef LIGHT_TEXTURES
        if (light.decal_index != 0xFFFFFFFFu) {
            let lp = (view_bindings::clustered_decals.decals[light.decal_index].local_from_world * vec4(in.world_position.xyz, 1.0)).xyz;
            let uv = lp.xy * vec2(-0.5, 0.5) + 0.5;
            if (view_bindings::clustered_decals.decals[light.decal_index].tag != 0u || all(clamp(uv, vec2(0.0), vec2(1.0)) == uv)) {
                let image_index = view_bindings::clustered_decals.decals[light.decal_index].base_color_texture_index;
                cookie = textureSampleLevel(view_bindings::clustered_decal_textures[image_index], view_bindings::clustered_decal_sampler, uv - floor(uv), 0.0).r;
            } else {
                cookie = 0.0;
            }
        }
#endif
        let atmosphere = lighting::openhl_directional_atmosphere(i, in.world_position.xyz);
        return diffuse * burley * nol * light.color.rgb * cookie * atmosphere * view_bindings::view.exposure * contact * lost;
    }
    return vec3<f32>(0.0);
}
