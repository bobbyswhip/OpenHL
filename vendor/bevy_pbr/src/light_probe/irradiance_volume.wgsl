#define_import_path bevy_pbr::irradiance_volume

#import bevy_pbr::light_probe::{light_probe_iterator_new, light_probe_iterator_next}
#import bevy_pbr::mesh_view_bindings::{
    irradiance_volumes,
    irradiance_volume,
    irradiance_volume_sampler,
    light_probes,
};
#import bevy_pbr::clustered_forward::ClusterableObjectIndexRanges

#ifdef LIGHTMAP
#import bevy_pbr::mesh_view_types::LIGHT_PROBE_FLAG_AFFECTS_LIGHTMAPPED_MESH_DIFFUSE;
#endif

#ifdef IRRADIANCE_VOLUMES_ARE_USABLE

// OpenHL patch (render-54): the share of the last `irradiance_volume_light` result that came from
// HL's probe volumes (0..1). pbr_functions.wgsl drops Bevy's uniform ambient by it: where HL's
// probe data exists it is the whole indirect diffuse, as in HL (no ambient term).
var<private> openhl_iv_hl_share: f32 = 0.0;
// OpenHL patch (render lead v11): the share that came from HL volumes in rooms HL designs dark
// (render/probes.rs `dark_design_volumes`: the room's own PPV clamps AutoExposureMaxBrightness to
// EV100 <= 1 and the volume has no sky occlusion). pbr_functions.wgsl drops our uniform ambient
// fill by it, so those rooms are lit by their own lights and HL's (near-black) probes, as in HL.
var<private> openhl_iv_dark_share: f32 = 0.0;
// OpenHL patch (render lead v14): the last sample's total volume weight (0 = no volume covers the
// fragment, or only masked tiles); `OPENHL_PBR_DEBUG=ivshare` shows it.
var<private> openhl_iv_weight: f32 = 0.0;

// See:
// https://advances.realtimerendering.com/s2006/Mitchell-ShadingInValvesSourceEngine.pdf
// Slide 28, "Ambient Cube Basis"
fn irradiance_volume_light(
    world_position: vec3<f32>,
    N: vec3<f32>,
    clusterable_object_index_ranges: ptr<function, ClusterableObjectIndexRanges>,
) -> vec3<f32> {
    // Find all irradiance volumes that contain the fragment. We're going to
    // accumulate all the irradiance from them in a weighted sum.
    var iterator = light_probe_iterator_new(
        world_position,
        /*is_irradiance_volume=*/ true,
        clusterable_object_index_ranges,
    );

    var total_weight = 0.0;
    var total_irradiance = vec3(0.0);
    var openhl_hl_weight = 0.0;
    var openhl_dark_weight = 0.0;
    // v11 dark-room masks (render/probes.rs `DarkMask`: HL's IndoorsOnly PPV boxes that clamp
    // exposure to EV100 <= 1). Inside one, the overland tiles' light (packed priority 0) and the
    // ambient fill are dropped, and so are our own ray-cast GI volumes (gi.rs; HL has none): the
    // room is lit by its own volumes and lights only. Those are accumulated apart and scaled by
    // (1 - mask) after the loop.
    var openhl_mask = 0.0;
    var openhl_tile_irradiance = vec3(0.0);
    var openhl_tile_weight = 0.0;
    var openhl_tile_hl_weight = 0.0;

    while (true) {
        var query_result = light_probe_iterator_next(&iterator);

        // If there was no irradiance volume found, we're done.
        if (query_result.texture_index < 0) {
            break;
        }

        // If we're lightmapped, and the irradiance volume contributes no diffuse
        // light, then bail out.
    #ifdef LIGHTMAP
        if ((query_result.flags & LIGHT_PROBE_FLAG_AFFECTS_LIGHTMAPPED_MESH_DIFFUSE) == 0u) {
            continue;
        }
    #endif  // LIGHTMAP

    #ifdef MULTIPLE_LIGHT_PROBES_IN_ARRAY
        let irradiance_volume_texture = irradiance_volumes[query_result.texture_index];
    #else
        let irradiance_volume_texture = irradiance_volume;
    #endif

        let atlas_resolution = vec3<f32>(textureDimensions(irradiance_volume_texture));
        let resolution = vec3<f32>(textureDimensions(irradiance_volume_texture) / vec3(1u, 2u, 3u));

        // OpenHL patch (render/probes.rs): a negative intensity marks one of HL's baked probe
        // volumes and packs -(1 + priority + leak / 2): HL's `Priority` (higher volumes win, as
        // HL composites front to back) and its `LightLeakingCorrection` (cells). The atlas
        // already carries the volume's full scale. A dark-design volume adds 8 to the priority
        // (priorities are packed as 0..6).
        let openhl_hl = query_result.intensity < 0.0;
        // OpenHL patch (rc90 perf, render/probes.rs `with_fade`): an HL volume's crossfade rides in
        // the packed value as 128 x q (weight 2^(-q/4), q >= 127 = none) instead of a re-uploaded
        // atlas per fade step (a 100 MiB 3D texture rebuilt 12 times on the main thread when
        // flying into an Overland tile).
        let openhl_fade_q = select(0.0, floor(-query_result.intensity / 128.0), openhl_hl);
        let openhl_fade = select(exp2(-0.25 * openhl_fade_q), 0.0, openhl_fade_q >= 127.0);
        let openhl_meta = -query_result.intensity - 128.0 * openhl_fade_q;
        let openhl_packed = max(floor(openhl_meta) - 1.0, 0.0);
        if (openhl_hl && openhl_packed >= 64.0) {
            // A mask volume: no light of its own (its texture is never sampled).
            openhl_mask = max(openhl_mask, query_result.weight);
            continue;
        }
        // RC42: priorities pack as 0..31 (dark adds 32, a mask 64; was 0..6 / 8 / 16), the weight
        // exponent saturates at 12 (8^12: far below f32's range with the f16 atlas).
        let openhl_dark = openhl_hl && openhl_packed >= 32.0;
        let openhl_prio = openhl_packed - select(0.0, 32.0, openhl_dark);
        let openhl_leak = fract(openhl_meta) * 2.0;

        // Make sure to clamp to the edges to avoid texture bleed.
        var unit_pos = (query_result.light_from_world * vec4(world_position, 1.0f)).xyz;
        // HL's light-leaking correction: sample `leak` cells along the normal (in cell space),
        // so ground and walls read the probes on their open side rather than those buried in them.
        let openhl_nc = (query_result.light_from_world * vec4(N, 0.0)).xyz * resolution;
        if (openhl_hl && openhl_leak > 0.0 && dot(openhl_nc, openhl_nc) > 1e-12) {
            unit_pos += normalize(openhl_nc) * openhl_leak / resolution;
        }
        let stp = clamp((unit_pos + 0.5) * resolution, vec3(0.5f), resolution - vec3(0.5f));
        let uvw = stp / atlas_resolution;

        // The bottom half of each cube slice is the negative part, so choose it if applicable on each
        // slice.
        let neg_offset = select(vec3(0.0f), vec3(0.5f), N < vec3(0.0f));

        let uvw_x = uvw + vec3(0.0f, neg_offset.x, 0.0f);
        let uvw_y = uvw + vec3(0.0f, neg_offset.y, 1.0f / 3.0f);
        let uvw_z = uvw + vec3(0.0f, neg_offset.z, 2.0f / 3.0f);

        let openhl_tx = textureSampleLevel(irradiance_volume_texture, irradiance_volume_sampler, uvw_x, 0.0);
        let rgb_x = openhl_tx.rgb;
        // OpenHL v15: HL's inside mask (render/probes.rs `build_atlas` writes it to alpha; 1 where a
        // volume has none, and in our own GI volumes). HL: `ProbeAlpha = InsideMask`, and a sample
        // the mask clips (< 1e-5) contributes nothing, so the next volume by priority lights it.
        let openhl_inside = select(1.0, clamp(openhl_tx.a, 0.0, 1.0) * openhl_fade, openhl_hl);
        if (openhl_inside < 0.00001) {
            continue;
        }
        let rgb_y = textureSampleLevel(irradiance_volume_texture, irradiance_volume_sampler, uvw_y, 0.0).rgb;
        let rgb_z = textureSampleLevel(irradiance_volume_texture, irradiance_volume_sampler, uvw_z, 0.0).rgb;

        // Use Valve's formula to sample.
        let NN = N * N;
        // OpenHL patch (docs/design/render-fidelity-plan.md item 10): a negative intensity marks
        // HL's baked probe volumes (render/probes.rs), which outweigh our own ray-cast GI volumes
        // where both overlap (×64), as HL's data is the reference where it exists.
        // render-54: a higher HL priority *replaces* lower ones (HL composites by priority): 2^20 per
        // level, so a lower volume is ~1e-6 inside a higher one and edges still blend through
        // the falloff. Was 8^priority: at the Sealed Door the HN_BB tile (priority 0, sun bounce +
        // sky, ~250 units) still leaked 1/64 of itself into the priority-2 room (0 bounce, no sky).
        // render-55: 2^(20·prio) (strict replacement) blacked out castle faces where a sky-blocked
        // high-priority room / EXT volume overlaps them; back to 8^prio. That exponent also
        // overflowed f32 (prio 6: 2^126 x irradiance = inf, the char-3 central-hall white-out).
        // Dark-design volumes (v11) dominate everything else (2^40 vs <= 2^18; bounded: f16 atlas
        // max x 2^46 stays far below f32 max), which stops the tile leak into those rooms only.
        let w = query_result.weight * openhl_inside * select(1.0, select(64.0 * exp2(3.0 * min(openhl_prio, 12.0)), 64.0 * exp2(40.0), openhl_dark), openhl_hl);
        let openhl_e = (rgb_x * NN.x + rgb_y * NN.y + rgb_z * NN.z) * select(query_result.intensity, 1.0, openhl_hl) * w;
        if (!openhl_hl || (!openhl_dark && openhl_prio < 0.5)) {
            openhl_tile_irradiance += openhl_e;
            openhl_tile_weight += w;
            openhl_tile_hl_weight += select(0.0, w, openhl_hl);
            continue;
        }
        total_irradiance += openhl_e;

        total_weight += w;
        if (openhl_hl) {
            openhl_hl_weight += w;
        }
        if (openhl_dark) {
            openhl_dark_weight += w;
        }
    }

    let openhl_keep_tiles = 1.0 - clamp(openhl_mask, 0.0, 1.0);
    total_irradiance += openhl_tile_irradiance * openhl_keep_tiles;
    total_weight += openhl_tile_weight * openhl_keep_tiles;
    openhl_hl_weight += openhl_tile_hl_weight * openhl_keep_tiles;

    openhl_iv_hl_share = 0.0;
    openhl_iv_dark_share = clamp(openhl_mask, 0.0, 1.0);
    openhl_iv_weight = total_weight;
    if (total_weight != 0.0) {
        total_irradiance /= total_weight;
        openhl_iv_hl_share = openhl_hl_weight / total_weight;
        openhl_iv_dark_share = max(openhl_iv_dark_share, openhl_dark_weight / total_weight);
    }

    return total_irradiance;
}

#endif  // IRRADIANCE_VOLUMES_ARE_USABLE
