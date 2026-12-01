//! Headless composition + validation of the rendering lead's WGSL (the terrain shader with its
//! far-shadow march, the vendored atmosphere composite with the altitude haze), through the same
//! naga_oil / naga versions Bevy builds with. `cargo test -p client shadercheck`.

#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        path::{Path, PathBuf},
    };

    use naga_oil::compose::{ComposableModuleDescriptor, Composer, NagaModuleDescriptor, ShaderDefValue, ShaderLanguage};

    fn wgsl_under(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                wgsl_under(&p, out);
            } else if p.extension().is_some_and(|x| x == "wgsl") {
                out.push(p);
            }
        }
    }

    /// Every importable Bevy / OpenHL WGSL module (vendored crates win over the registry's).
    fn composer() -> Composer {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut roots: Vec<PathBuf> = vec![repo.join("crates/client/src")];
        let vendored: Vec<String> = std::fs::read_dir(repo.join("vendor")).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        roots.extend(vendored.iter().map(|v| repo.join("vendor").join(v).join("src")));
        let home = std::env::var("CARGO_HOME").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from(std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).unwrap_or_default()).join(".cargo"));
        for reg in std::fs::read_dir(home.join("registry/src")).into_iter().flatten().flatten() {
            for c in std::fs::read_dir(reg.path()).into_iter().flatten().flatten() {
                let n = c.file_name().to_string_lossy().into_owned();
                if n.starts_with("bevy_") && n.ends_with("-0.19.1") && !vendored.iter().any(|v| n.starts_with(&format!("{v}-"))) {
                    roots.push(c.path().join("src"));
                }
            }
        }
        let mut seen = std::collections::HashSet::new();
        let mut pending = vec![];
        for r in roots {
            let mut files = vec![];
            wgsl_under(&r, &mut files);
            for f in files {
                let Ok(src) = std::fs::read_to_string(&f) else { continue };
                let Some(path) = src.lines().find_map(|l| l.trim().strip_prefix("#define_import_path").map(|p| p.trim().to_owned())) else { continue };
                if seen.insert(path) {
                    pending.push((f.to_string_lossy().into_owned(), src));
                }
            }
        }
        let mut c = Composer::non_validating().with_capabilities(naga::valid::Capabilities::all());
        loop {
            let before = pending.len();
            pending.retain(|(file, src)| {
                c.add_composable_module(ComposableModuleDescriptor { source: src, file_path: file, language: ShaderLanguage::Wgsl, as_name: None, additional_imports: &[], shader_defs: HashMap::new() })
                    .is_err()
            });
            if pending.is_empty() || pending.len() == before {
                break;
            }
        }
        c
    }

    fn defs(list: &[&str]) -> HashMap<String, ShaderDefValue> {
        let mut d: HashMap<String, ShaderDefValue> = list.iter().map(|k| (k.to_string(), ShaderDefValue::Bool(true))).collect();
        for (k, v) in [("MATERIAL_BIND_GROUP", 3), ("MAX_DIRECTIONAL_LIGHTS", 10), ("MAX_CASCADES_PER_LIGHT", 4), ("AVAILABLE_STORAGE_BUFFER_BINDINGS", 16), ("MAX_RECT_LIGHTS", 8), ("OPENHL_FOG_GROUP", 1), ("OPENHL_LOD_FADE_MS", 300), ("OPENHL_LOD_FADE_BIAS_UNITS", 4)] {
            d.insert(k.into(), ShaderDefValue::UInt(v));
        }
        d
    }

    fn check(c: &mut Composer, src: &str, file: &str, d: HashMap<String, ShaderDefValue>) {
        let module = match c.make_naga_module(NagaModuleDescriptor { source: src, file_path: file, shader_defs: d, ..Default::default() }) {
            Ok(m) => m,
            Err(e) => panic!("{file}: {}", e.emit_to_string(c)),
        };
        if let Err(e) = naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all()).validate(&module) {
            panic!("{file}: validation: {}", e.emit_to_string(src));
        }
    }

    #[test]
    fn terrain_wgsl_composes() {
        let mut c = composer();
        let src = include_str!("../terrain/terrain.wgsl");
        let main = ["VERTEX_POSITIONS", "VERTEX_NORMALS", "VERTEX_UVS", "VERTEX_UVS_A", "VERTEX_OUTPUT_INSTANCE_INDEX", "DEPTH_PREPASS", "TONEMAP_IN_SHADER"];
        check(&mut c, src, "terrain.wgsl", defs(&main));
        check(&mut c, src, "terrain.wgsl", defs(&["VERTEX_POSITIONS", "VERTEX_NORMALS", "VERTEX_OUTPUT_INSTANCE_INDEX"]));
    }

    /// The terrain geomorph vertex stage (terrain_vs.wgsl) and the grass vertex stage with its
    /// LOD crossfade (grass.wgsl), main and prepass, with and without the dither variant.
    #[test]
    fn terrain_vs_and_grass_compose() {
        let mut c = composer();
        let tvs = include_str!("../terrain/terrain_vs.wgsl");
        let grass = include_str!("../terrain/grass.wgsl");
        let main = ["VERTEX_POSITIONS", "VERTEX_NORMALS", "VERTEX_UVS", "VERTEX_UVS_A", "VERTEX_OUTPUT_INSTANCE_INDEX"];
        let pre = ["VERTEX_POSITIONS", "VERTEX_NORMALS", "VERTEX_UVS", "VERTEX_UVS_A", "PREPASS_PIPELINE", "NORMAL_PREPASS_OR_DEFERRED_PREPASS", "MOTION_VECTOR_PREPASS"];
        let shadow = ["VERTEX_POSITIONS", "PREPASS_PIPELINE", "UNCLIPPED_DEPTH_ORTHO_EMULATION"];
        for extra in [&[][..], &["VISIBILITY_RANGE_DITHER"][..], &["VERTEX_TANGENTS"][..]] {
            for base in [&main[..], &pre[..], &shadow[..]] {
                let d: Vec<&str> = base.iter().chain(extra).copied().collect();
                check(&mut c, tvs, "terrain_vs.wgsl", defs(&d));
                check(&mut c, grass, "grass.wgsl", defs(&d));
            }
        }
        // World-light pass (2026-10-20): the legacy-normal escape and the main-pass fragment.
        let legacy: Vec<&str> = main.iter().chain(&["OPENHL_GRASS_LEGACY_NORMALS"]).copied().collect();
        check(&mut c, grass, "grass.wgsl", defs(&legacy));
        let frag = include_str!("../terrain/grass_frag.wgsl");
        for extra in [&["TONEMAP_IN_SHADER"][..], &["VISIBILITY_RANGE_DITHER", "TONEMAP_IN_SHADER"][..], &["VERTEX_TANGENTS", "STANDARD_MATERIAL_NORMAL_MAP"][..]] {
            let d: Vec<&str> = main.iter().chain(extra).copied().collect();
            check(&mut c, frag, "grass_frag.wgsl", defs(&d));
        }
        // rc90 light: every grass pipeline sets OPENHL_GRASS_VT (the wind library's widened layout and
        // the moss terrain blend), vertex stages and the main-pass fragment.
        for base in [&main[..], &pre[..], &shadow[..]] {
            let d: Vec<&str> = base.iter().chain(&["OPENHL_GRASS_VT"]).copied().collect();
            check(&mut c, grass, "grass.wgsl", defs(&d));
        }
        for extra in [&["TONEMAP_IN_SHADER", "OPENHL_GRASS_VT"][..], &["VISIBILITY_RANGE_DITHER", "OPENHL_GRASS_VT"][..]] {
            let d: Vec<&str> = main.iter().chain(extra).copied().collect();
            check(&mut c, frag, "grass_frag.wgsl", defs(&d));
        }
    }

    /// Stream C (spell fidelity, 2026-10-19): the frozen-prop shell with HL's DeepFreeze port
    /// (worldfx.wgsl) and Revelio's stencil-outline material (spellvfx/revelio.wgsl: its own
    /// vertex stage, skinned and morphed variants too).
    #[test]
    fn worldfx_and_revelio_compose() {
        let mut c = composer();
        let main = ["VERTEX_POSITIONS", "VERTEX_NORMALS", "VERTEX_UVS", "VERTEX_UVS_A", "VERTEX_OUTPUT_INSTANCE_INDEX", "TONEMAP_IN_SHADER"];
        check(&mut c, include_str!("../worldfx/worldfx.wgsl"), "worldfx.wgsl", defs(&main));
        let rev = include_str!("../spellvfx/revelio.wgsl");
        for extra in [&[][..], &["SKINNED"][..], &["MORPH_TARGETS", "VERTEX_TANGENTS"][..]] {
            let d: Vec<&str> = main.iter().chain(extra).copied().collect();
            check(&mut c, rev, "revelio.wgsl", defs(&d));
        }
    }

    /// The NPC ghost material (net/ghost.wgsl, character agent): reads `globals.time`.
    #[test]
    fn ghost_wgsl_composes() {
        let mut c = composer();
        let src = include_str!("../net/ghost.wgsl");
        check(&mut c, src, "ghost.wgsl", defs(&["VERTEX_POSITIONS", "VERTEX_NORMALS", "VERTEX_UVS", "VERTEX_UVS_A", "VERTEX_OUTPUT_INSTANCE_INDEX", "TONEMAP_IN_SHADER"]));
    }

    /// The character material (appearance/avatar.wgsl + the inlined cloth library), main and
    /// prepass variants (character agent).
    #[test]
    fn avatar_wgsl_composes() {
        let mut c = composer();
        let src = crate::appearance::material::shader_source();
        let main = ["VERTEX_POSITIONS", "VERTEX_NORMALS", "VERTEX_UVS", "VERTEX_UVS_A", "VERTEX_TANGENTS", "VERTEX_OUTPUT_INSTANCE_INDEX", "TONEMAP_IN_SHADER"];
        check(&mut c, &src, "avatar.wgsl", defs(&main));
        check(&mut c, &src, "avatar.wgsl", defs(&["VERTEX_POSITIONS", "VERTEX_NORMALS", "VERTEX_UVS", "VERTEX_UVS_A", "PREPASS_PIPELINE", "MOTION_VECTOR_PREPASS", "PREPASS_FRAGMENT"]));
    }

    /// Lighting pass 3: `bevy_pbr::lighting::openhl_directional_atmosphere` (the atmosphere factor
    /// factored out of `directional_light`) in Bevy's PBR, the avatar extras and foliage
    /// transmission, with and without an atmosphere.
    #[test]
    fn directional_atmosphere_terms_compose() {
        let mut c = composer();
        let base = ["VERTEX_POSITIONS", "VERTEX_NORMALS", "VERTEX_UVS", "VERTEX_UVS_A", "VERTEX_TANGENTS", "VERTEX_OUTPUT_INSTANCE_INDEX", "TONEMAP_IN_SHADER"];
        let avatar = crate::appearance::material::shader_source();
        let pbr = include_str!("../../../../vendor/bevy_pbr/src/render/pbr.wgsl");
        let layers = include_str!("../hlmaterial/layers.wgsl");
        for extra in [&[][..], &["ATMOSPHERE"][..]] {
            let d: Vec<&str> = base.iter().chain(extra).copied().collect();
            check(&mut c, &avatar, "avatar.wgsl", defs(&d));
            check(&mut c, pbr, "pbr.wgsl", defs(&d));
            check(&mut c, layers, "layers.wgsl", defs(&d));
        }
        for (name, src) in [("avatar.wgsl", avatar.as_str()), ("layers.wgsl", layers)] {
            assert!(src.contains("lighting::openhl_directional_atmosphere("), "{name}: custom sun terms must take the atmosphere factor");
        }
    }

    /// rc182: the far heightfield shadow's matched loss (`hs_sun_loss_pbr`: cascade shadow in the fade
    /// band, contact shadow, cloud cookie, atmosphere) in the terrain and rock materials, with every
    /// combination of the defs it reads, and the `OPENHL_HS_SUN_MATCH=0` source.
    #[test]
    fn height_shadow_matched_loss_composes() {
        let mut c = composer();
        let terrain = include_str!("../terrain/terrain.wgsl");
        let layers = include_str!("../hlmaterial/layers.wgsl");
        let base = ["VERTEX_POSITIONS", "VERTEX_NORMALS", "VERTEX_UVS", "VERTEX_UVS_A", "VERTEX_TANGENTS", "VERTEX_OUTPUT_INSTANCE_INDEX", "TONEMAP_IN_SHADER"];
        let extras: [&[&str]; 4] = [
            &[],
            &["ATMOSPHERE"],
            &["CONTACT_SHADOWS", "DEPTH_PREPASS"],
            &["ATMOSPHERE", "CONTACT_SHADOWS", "DEPTH_PREPASS", "CLUSTERED_DECALS_ARE_USABLE", "LIGHT_TEXTURES"],
        ];
        for extra in extras {
            let d: Vec<&str> = base.iter().chain(extra).copied().collect();
            check(&mut c, terrain, "terrain.wgsl", defs(&d));
            check(&mut c, layers, "layers.wgsl", defs(&d));
        }
        for (name, src) in [("terrain.wgsl", terrain), ("layers.wgsl", layers)] {
            assert!(src.contains("hs_sun_loss_pbr("), "{name}: the far shadow must use the matched loss");
        }
        // The escape's source (HS_SUN_MATCH = false) composes too.
        let off = include_str!("../terrain/heightshadow.wgsl").replacen("const HS_SUN_MATCH: bool = true;", "const HS_SUN_MATCH: bool = false;", 1);
        c.add_composable_module(ComposableModuleDescriptor { source: &off, file_path: "heightshadow.wgsl", language: ShaderLanguage::Wgsl, as_name: None, additional_imports: &[], shader_defs: HashMap::new() })
            .expect("heightshadow.wgsl (escape)");
        let d: Vec<&str> = base.iter().chain(extras[3]).copied().collect();
        check(&mut c, terrain, "terrain.wgsl", defs(&d));
    }

    #[test]
    fn render_sky_wgsl_composes() {
        let mut c = composer();
        let src = include_str!("../../../../vendor/bevy_pbr/src/atmosphere/render_sky.wgsl");
        check(&mut c, src, "render_sky.wgsl", defs(&["DUAL_SOURCE_BLENDING"]));
        check(&mut c, src, "render_sky.wgsl", defs(&["MULTISAMPLED"]));
        // v11 (render-59/60 dungeon veils): UE AerialPerspectiveStartDepth on scene pixels.
        assert!(src.contains("let t_ap = max(t - settings.openhl_aerial_start, 0.0);") && src.contains("sample_aerial_view_lut(in.uv, t_ap)"), "render_sky.wgsl: aerial start depth missing");
        let types = include_str!("../../../../vendor/bevy_pbr/src/atmosphere/types.wgsl");
        assert!(types.contains("altitude_fog_distance: f32,
    // OpenHL patch: UE AerialPerspectiveStartDepth (atmosphere units).
    openhl_aerial_start: f32,
}"), "atmosphere settings: openhl_aerial_start must stay last (GpuAtmosphereSettings order)");
    }

    /// Far-field: the vendored `visibility_range_dither` (temporal 4x4 walk under TAA), through
    /// Bevy's own main and prepass fragments, with and without `OPENHL_STATIC_LOD_DITHER`.
    #[test]
    fn lod_dither_composes() {
        let mut c = composer();
        let main = include_str!("../../../../vendor/bevy_pbr/src/render/pbr.wgsl");
        let pre = include_str!("../../../../vendor/bevy_pbr/src/render/pbr_prepass.wgsl");
        let base = ["VERTEX_POSITIONS", "VERTEX_NORMALS", "VERTEX_UVS", "VERTEX_UVS_A", "VERTEX_OUTPUT_INSTANCE_INDEX", "VISIBILITY_RANGE_DITHER", "MAY_DISCARD"];
        for extra in [&[][..], &["OPENHL_STATIC_LOD_DITHER"][..]] {
            let d: Vec<&str> = base.iter().chain(extra).copied().collect();
            check(&mut c, main, "pbr.wgsl", defs(&d));
            let mut dp = d.clone();
            dp.extend(["PREPASS_PIPELINE", "PREPASS_FRAGMENT", "NORMAL_PREPASS", "NORMAL_PREPASS_OR_DEFERRED_PREPASS", "MOTION_VECTOR_PREPASS"]);
            check(&mut c, pre, "pbr_prepass.wgsl", defs(&dp));
        }
    }

    /// rc176 fade: the time-driven level fade (`mesh_functions::openhl_fade_level`, prepass globals
    /// at binding 1) in Bevy's prepass vertex (shadow switch without the dither variant, the dither
    /// with it) and OpenHL's wind / layers prepass vertices, which share the prepass globals.
    #[test]
    fn lod_fade_composes() {
        let mut c = composer();
        let pre = include_str!("../../../../vendor/bevy_pbr/src/prepass/prepass.wgsl");
        let wind = include_str!("../objects/wind_prepass.wgsl");
        let layers = include_str!("../hlmaterial/layers_prepass_vs.wgsl");
        let base = ["VERTEX_POSITIONS", "VERTEX_UVS", "VERTEX_UVS_A", "PREPASS_PIPELINE", "DEPTH_PREPASS"];
        for extra in [&[][..], &["VISIBILITY_RANGE_DITHER", "VERTEX_NORMALS", "NORMAL_PREPASS_OR_DEFERRED_PREPASS", "MOTION_VECTOR_PREPASS"][..]] {
            let d: Vec<&str> = base.iter().chain(extra).copied().collect();
            check(&mut c, pre, "prepass.wgsl", defs(&d));
            check(&mut c, wind, "wind_prepass.wgsl", defs(&d));
            check(&mut c, layers, "layers_prepass_vs.wgsl", defs(&d));
        }
    }

    /// Atmos agent: HL light clipping (`clustered_forward::openhl_light_clip`, mesh view binding
    /// 39) in Bevy's main pass (with diffuse transmission) and the volumetric fog shader.
    #[test]
    fn light_clip_composes() {
        let mut c = composer();
        let main = include_str!("../../../../vendor/bevy_pbr/src/render/pbr.wgsl");
        let base = ["VERTEX_POSITIONS", "VERTEX_NORMALS", "VERTEX_UVS", "VERTEX_UVS_A", "VERTEX_OUTPUT_INSTANCE_INDEX"];
        check(&mut c, main, "pbr.wgsl", defs(&base));
        let mut t: Vec<&str> = base.to_vec();
        t.push("STANDARD_MATERIAL_DIFFUSE_TRANSMISSION");
        check(&mut c, main, "pbr.wgsl", defs(&t));
        let fog = include_str!("../../../../vendor/bevy_pbr/src/volumetric_fog/volumetric_fog.wgsl");
        check(&mut c, fog, "volumetric_fog.wgsl", defs(&[]));
    }

    /// Lead v8: HL probe volumes' priority weight + light-leaking offset in the vendored
    /// irradiance-volume sampler (render/probes.rs `hl_intensity`), with and without binding arrays.
    #[test]
    fn hl_probe_priority_and_leak_compose() {
        let mut c = composer();
        let main = include_str!("../../../../vendor/bevy_pbr/src/render/pbr.wgsl");
        let base = ["VERTEX_POSITIONS", "VERTEX_NORMALS", "VERTEX_UVS", "VERTEX_UVS_A", "VERTEX_OUTPUT_INSTANCE_INDEX", "IRRADIANCE_VOLUME", "IRRADIANCE_VOLUMES_ARE_USABLE"];
        check(&mut c, main, "pbr.wgsl", defs(&base));
        let mut t: Vec<&str> = base.to_vec();
        t.push("MULTIPLE_LIGHT_PROBES_IN_ARRAY");
        check(&mut c, main, "pbr.wgsl", defs(&t));
        let iv = include_str!("../../../../vendor/bevy_pbr/src/light_probe/irradiance_volume.wgsl");
        assert!(iv.contains("64.0 * exp2(3.0 * min(openhl_prio, 12.0))") && iv.contains("openhl_leak / resolution") && iv.contains("openhl_iv_hl_share"), "irradiance_volume.wgsl: OpenHL HL-probe patch missing");
        // v11 dark-design rooms (probes.rs `DARK_FLAG` = 8): decoded above the packed priorities, a
        // bounded dominant weight (never 2^(20·prio): that overflowed to inf at priority 6), and
        // the ambient fill dropped by their share only.
        assert!(iv.contains("openhl_packed >= 64.0") && iv.contains("openhl_tile_irradiance * openhl_keep_tiles"), "irradiance_volume.wgsl: dark-room mask patch missing");
        assert!(iv.contains("openhl_packed >= 32.0") && iv.contains("64.0 * exp2(40.0)") && iv.contains("openhl_iv_dark_share = max(openhl_iv_dark_share, openhl_dark_weight / total_weight)"), "irradiance_volume.wgsl: dark-design patch missing");
        assert!(!iv.contains("exp2(20.0"), "irradiance_volume.wgsl: unbounded priority exponent");
        // rc90 perf: the crossfade weight decoded from the packed intensity (probes.rs `with_fade`).
        assert!(iv.contains("floor(-query_result.intensity / 128.0)") && iv.contains("clamp(openhl_tx.a, 0.0, 1.0) * openhl_fade"), "irradiance_volume.wgsl: packed fade patch missing");
        let pf = include_str!("../../../../vendor/bevy_pbr/src/render/pbr_functions.wgsl");
        assert!(pf.contains("openhl_ambient_keep = 1.0 - irradiance_volume::openhl_iv_dark_share;"), "pbr_functions.wgsl: ambient keep must follow the dark share");
    }

    /// Polish lead: spellvfx.wgsl's instanced mesh-particle variant (`VFX_INSTANCED`, the
    /// `openhl::vfx_instance` import + the storage binding 9) and the plain one both compose.
    /// RC35: the view keeps IRRADIANCE_VOLUME with an empty volume list (light_probe
    /// `openhl_stable_probe_key`); the volume block must then be skipped (count 0), as without the key.
    #[test]
    fn irradiance_block_skipped_without_volumes() {
        let pf = include_str!("../../../../vendor/bevy_pbr/src/render/pbr_functions.wgsl");
        assert!(pf.contains("if (!found_diffuse_indirect && view_bindings::light_probes.irradiance_volume_count > 0) {"), "pbr_functions.wgsl: stable-key guard missing");
        let lp = include_str!("../../../../vendor/bevy_pbr/src/light_probe/mod.rs");
        assert!(lp.contains("render_view_light_probes.is_empty() && !(C::openhl_keep_empty() && openhl_stable_probe_key())"));
    }

    #[test]
    fn spellvfx_instanced_composes() {
        let mut c = composer();
        // spellvfx.wgsl + ports.wgsl (spellvfx stream A, 2026-10-19: one module, render.rs `SHADER_SRC`).
        let src = crate::spellvfx::render::SHADER_SRC;
        check(&mut c, src, "spellvfx.wgsl", defs(&[]));
        check(&mut c, src, "spellvfx.wgsl", defs(&["VFX_INSTANCED"]));
        // Persistent sprite buffers (`OPENHL_SPELLVFX_SPRITE_BUFFERS`).
        check(&mut c, src, "spellvfx.wgsl", defs(&["VFX_PULL"]));
        // Spellvfx stream A (2026-10-19): the master-graph ports' DepthFade under a depth prepass
        // (`OPENHL_SPELLVFX_SOFT=1`), in every vertex variant.
        for v in [&["DEPTH_PREPASS"][..], &["DEPTH_PREPASS", "VFX_INSTANCED"][..], &["DEPTH_PREPASS", "VFX_PULL"][..], &["VFX_NO_DYNB"][..], &["VFX_INSTANCED", "VFX_NO_MESH_COLOR"][..]] {
            check(&mut c, src, "spellvfx.wgsl", defs(v));
        }
        for f in ["fn ultra_flare(", "fn ribbon_unlit(", "fn panning_mesh(", "fn warp_sprite(", "g: array<vec4<f32>, 16>,", "@location(8) dynb: vec4<f32>,"] {
            assert!(src.contains(f), "spellvfx.wgsl: graph port piece missing: {f}");
        }
    }

    /// `OPENHL_PBR_DEBUG` (vendored bevy_pbr mesh.rs): every single-term lighting view composes,
    /// with irradiance volumes and environment maps on.
    #[test]
    fn pbr_debug_terms_compose() {
        let mut c = composer();
        let main = include_str!("../../../../vendor/bevy_pbr/src/render/pbr.wgsl");
        for term in ["DIRECT", "IVOL", "IVRAW", "IVSHARE", "FACING", "ENVD", "ENVS", "AMBIENT", "EMISSIVE", "TRANSMITTED", "NONE", "NONFINITE"] {
            let def = format!("OPENHL_PBR_DEBUG_{term}");
            let d = ["VERTEX_POSITIONS", "VERTEX_NORMALS", "VERTEX_UVS", "VERTEX_UVS_A", "VERTEX_OUTPUT_INSTANCE_INDEX", "IRRADIANCE_VOLUME", "IRRADIANCE_VOLUMES_ARE_USABLE", "ENVIRONMENT_MAP", def.as_str()];
            check(&mut c, main, "pbr.wgsl", defs(&d));
        }
    }

    /// rc94 corridor: UE's smallest-first reflection capture compositing (environment_map.wgsl
    /// `openhl_capture_stack`, default) and Bevy's average (`OPENHL_CAPTURE_STACK=0` ->
    /// `OPENHL_CAPTURE_STOCK_BLEND`) both compose with an array of reflection probes, with and
    /// without clearcoat, and the stack sits in the multi-probe path.
    #[test]
    fn capture_stack_composes() {
        let mut c = composer();
        let main = include_str!("../../../../vendor/bevy_pbr/src/render/pbr.wgsl");
        for extra in [&[][..], &["OPENHL_CAPTURE_STOCK_BLEND"][..], &["STANDARD_MATERIAL_CLEARCOAT"][..], &["OPENHL_PBR_DEBUG_ENVS"][..]] {
            let mut d = vec!["VERTEX_POSITIONS", "VERTEX_NORMALS", "VERTEX_UVS", "VERTEX_UVS_A", "VERTEX_OUTPUT_INSTANCE_INDEX", "IRRADIANCE_VOLUME", "IRRADIANCE_VOLUMES_ARE_USABLE", "ENVIRONMENT_MAP", "MULTIPLE_LIGHT_PROBES_IN_ARRAY"];
            d.extend_from_slice(extra);
            check(&mut c, main, "pbr.wgsl", defs(&d));
        }
        let env = include_str!("../../../../vendor/bevy_pbr/src/light_probe/environment_map.wgsl");
        let multi = env.find("#ifdef MULTIPLE_LIGHT_PROBES_IN_ARRAY").expect("multi-probe path");
        let stack = env.find("fn openhl_capture_stack(").expect("capture stack");
        let single = env.find("#else   // MULTIPLE_LIGHT_PROBES_IN_ARRAY").expect("single-probe path");
        assert!(multi < stack && stack < single, "the capture stack belongs to the multi-probe path");
        assert!(env.contains("c *= 1.0 - w[j];"), "each capture is covered by the smaller ones in front of it");
    }

    /// Render lead v13: the opt-in HL-probe transmission (`OPENHL_TRANSMIT_HL_PROBES`, mesh.rs)
    /// composes with diffuse transmission, irradiance volumes and env maps, alone and with the
    /// `nonfinite` debug view.
    #[test]
    fn transmit_hl_probes_composes() {
        let mut c = composer();
        let main = include_str!("../../../../vendor/bevy_pbr/src/render/pbr.wgsl");
        for extra in [&[][..], &["OPENHL_PBR_DEBUG_NONFINITE"][..]] {
            let mut d = vec!["VERTEX_POSITIONS", "VERTEX_NORMALS", "VERTEX_UVS", "VERTEX_UVS_A", "VERTEX_OUTPUT_INSTANCE_INDEX", "IRRADIANCE_VOLUME", "IRRADIANCE_VOLUMES_ARE_USABLE", "ENVIRONMENT_MAP", "STANDARD_MATERIAL_DIFFUSE_TRANSMISSION", "OPENHL_TRANSMIT_HL_PROBES"];
            d.extend_from_slice(extra);
            check(&mut c, main, "pbr.wgsl", defs(&d));
        }
    }

    /// Atmos agent: HL pseudo lights (directional flag bit 4, skipped by the surface loops) and
    /// the fog volume terms (ambient / emissive / near fade, appended to the fog uniform) in
    /// every volumetric fog variant and in the custom shaders that loop directional lights.
    #[test]
    fn fog_terms_and_pseudo_compose() {
        let mut c = composer();
        let fog = include_str!("../../../../vendor/bevy_pbr/src/volumetric_fog/volumetric_fog.wgsl");
        for d in [&["DENSITY_TEXTURE"][..], &["ATMOSPHERE"][..], &["DENSITY_TEXTURE", "ATMOSPHERE", "MULTISAMPLED"][..]] {
            check(&mut c, fog, "volumetric_fog.wgsl", defs(d));
        }
        // Render lead v22: the volumetric light list (openhl_vol_*) sits between the near fade and the ground-fog block.
        assert!(fog.contains("openhl_vol_lights: array<vec4<u32>, 4>,\n#ifdef OPENHL_GROUND_FOG"), "fog uniform: the OpenHL fields must stay last");
        assert!(fog.contains("if (((*light).flags & 16u) != 0u) {\n            continue;"), "volumetric_fog.wgsl: pseudo lights must not scatter (render-59)");
        let main = include_str!("../../../../vendor/bevy_pbr/src/render/pbr.wgsl");
        check(&mut c, main, "pbr.wgsl", defs(&["VERTEX_POSITIONS", "VERTEX_NORMALS", "VERTEX_UVS", "VERTEX_UVS_A", "VERTEX_OUTPUT_INSTANCE_INDEX", "STANDARD_MATERIAL_DIFFUSE_TRANSMISSION"]));
        let types = include_str!("../../../../vendor/bevy_pbr/src/render/mesh_view_types.wgsl");
        assert!(types.contains("DIRECTIONAL_LIGHT_FLAGS_OPENHL_PSEUDO_BIT: u32                     = 1u << 4u;"), "custom shaders test bit 4 (16u) literally");
        for (name, src) in [
            ("avatar.wgsl", include_str!("../appearance/avatar.wgsl")),
            ("layers.wgsl", include_str!("../hlmaterial/layers.wgsl")),
            ("spellvfx.wgsl", include_str!("../spellvfx/spellvfx.wgsl")),
            ("heightshadow.wgsl", include_str!("../terrain/heightshadow.wgsl")),
        ] {
            assert!(src.contains("flags & 16u) != 0u"), "{name}: pseudo-light guard missing");
        }
    }

    /// Forest-mood (2026-10-16): UE's froxel terms in the fog uniform sit between the near fade and
    /// the volumetric light list (append-only ordering with render.rs), every fog variant still
    /// composes, and the effect stack's film grain (`post_process.wgsl` entry + `film_grain.wgsl`)
    /// composes with its binding 6.
    #[test]
    fn froxel_terms_and_film_grain_compose() {
        let mut c = composer();
        let fog = include_str!("../../../../vendor/bevy_pbr/src/volumetric_fog/volumetric_fog.wgsl");
        for d in [&[][..], &["ATMOSPHERE"][..], &["DENSITY_TEXTURE", "ATMOSPHERE", "MULTISAMPLED"][..], &["DENSITY_TEXTURE", "OPENHL_GROUND_FOG"][..]] {
            check(&mut c, fog, "volumetric_fog.wgsl", defs(d));
        }
        assert!(
            fog.contains("    openhl_near_full: f32,\n    // OpenHL patch (forest-mood 2026-10-16)") && fog.contains("    openhl_noise_step: vec4<f32>,\n    // OpenHL patch (render lead v22)"),
            "fog uniform: the froxel terms sit between openhl_near_full and openhl_vol_count"
        );
        for s in ["fn openhl_ue_depth", "fn openhl_segment", "fn openhl_noise_factor", "openhl_sun_outside_lit", "openhl_march.y"] {
            assert!(fog.contains(s), "volumetric_fog.wgsl: {s} missing");
        }
        let post = include_str!("../../../../vendor/bevy_post_process/src/effect_stack/post_process.wgsl");
        check(&mut c, post, "post_process.wgsl", defs(&[]));
        let grain = include_str!("../../../../vendor/bevy_post_process/src/effect_stack/film_grain.wgsl");
        assert!(grain.contains("@group(0) @binding(6) var<uniform> film_grain_settings"), "film grain: binding 6 after the lens distortion settings");
        // UE 4.27 `GrainFromUV` and the intensity multiply, as the kit's PostProcessTonemap.usf.
        assert!(grain.contains("fract(sin(g.x + g.y * 543.31) * 493013.0)"));
        assert!(grain.contains("grain * film_grain_settings.scale + film_grain_settings.bias"));
    }

    #[test]
    fn fogcards_wgsl_composes() {
        // The mood cards (godrays, fog sheets, RC45 fix: M_FakeVolumeFog), with and without a prepass.
        let mut c = composer();
        let src = include_str!("fogcards.wgsl");
        check(&mut c, src, "fogcards.wgsl", defs(&[]));
        check(&mut c, src, "fogcards.wgsl", defs(&["DEPTH_PREPASS"]));
    }

    /// Atmos agent: HL ground fog (`OPENHL_GROUND_FOG`, the `MM_VolFog_3D` port over the density
    /// texture binding) in every variant it is specialized with, and the plain variants beside it.
    /// The ground-fog uniform fields must stay last (append-only) and exist only under the def.
    #[test]
    fn ground_fog_composes() {
        let mut c = composer();
        let fog = include_str!("../../../../vendor/bevy_pbr/src/volumetric_fog/volumetric_fog.wgsl");
        for d in [
            &["DENSITY_TEXTURE", "OPENHL_GROUND_FOG"][..],
            &["DENSITY_TEXTURE", "OPENHL_GROUND_FOG", "ATMOSPHERE"][..],
            &["DENSITY_TEXTURE", "OPENHL_GROUND_FOG", "ATMOSPHERE", "MULTISAMPLED"][..],
            &[][..],
            &["DENSITY_TEXTURE"][..],
        ] {
            check(&mut c, fog, "volumetric_fog.wgsl", defs(d));
        }
        assert!(
            fog.contains("    openhl_gf_local_from_world: mat4x4<f32>,\n    openhl_gf: array<vec4<f32>, 14>,\n#endif\n}"),
            "fog uniform: the ground-fog fields must stay last and under OPENHL_GROUND_FOG"
        );
    }
    /// overcast-2: `pbr_light_textures` turns on the light-texture paths in every PBR main pass (the
    /// sun's cloud cookie, the forest gobo), and the cloud shader with HL's `OutputBlend` field.
    #[test]
    fn light_textures_and_cloud_output_compose() {
        let mut c = composer();
        let lt = ["CLUSTERED_DECALS_ARE_USABLE", "LIGHT_TEXTURES"];
        let main = include_str!("../../../../vendor/bevy_pbr/src/render/pbr.wgsl");
        let base = ["VERTEX_POSITIONS", "VERTEX_NORMALS", "VERTEX_UVS", "VERTEX_UVS_A", "VERTEX_OUTPUT_INSTANCE_INDEX"];
        check(&mut c, main, "pbr.wgsl", defs(&[&base[..], &lt[..]].concat()));
        let clouds = include_str!("clouds.wgsl");
        check(&mut c, clouds, "clouds.wgsl", defs(&[]));
        assert!(clouds.contains("radiance * p.output"), "clouds.wgsl: HL OutputBlend");
    }

    /// RC32 (rc32-fog-cloud Q1): the volumetric fog samples the light textures (spot gobos, point
    /// cubemaps, the sun's cloud cookie). Define on = render.rs `openhl_light_textures`: the fog at
    /// group 2, the view's binding arrays at 1 with the light-texture defs; define off
    /// (`OPENHL_VOLFOG_LIGHT_TEXTURES=0`, or no usable decal bindings) = the fog at group 1, stock.
    #[test]
    fn fog_light_textures_compose() {
        let mut c = composer();
        let fog = include_str!("../../../../vendor/bevy_pbr/src/volumetric_fog/volumetric_fog.wgsl");
        let lt = ["CLUSTERED_DECALS_ARE_USABLE", "LIGHT_TEXTURES"];
        for extra in [&[][..], &["DENSITY_TEXTURE"][..], &["ATMOSPHERE", "MULTISAMPLED"][..], &["DENSITY_TEXTURE", "OPENHL_GROUND_FOG", "ATMOSPHERE"][..]] {
            // Define on: group 2, with and without the decal bindings in the view's group 1.
            for with_lt in [true, false] {
                let list: Vec<&str> = extra.iter().chain(if with_lt { &lt[..] } else { &[][..] }).copied().collect();
                let mut d = defs(&list);
                d.insert("OPENHL_FOG_GROUP".into(), ShaderDefValue::UInt(2));
                check(&mut c, fog, "volumetric_fog.wgsl (light textures on)", d);
            }
            // Define off: stock group 1.
            check(&mut c, fog, "volumetric_fog.wgsl (light textures off)", defs(extra));
        }
        // The group-2 variant really moves every fog binding and samples all three light kinds.
        assert_eq!(fog.matches("@group(#{OPENHL_FOG_GROUP})").count(), 5, "every fog binding follows OPENHL_FOG_GROUP");
        assert!(!fog.contains("@group(1)"), "no fog binding left at group 1");
        assert_eq!(fog.matches("// OpenHL patch (RC32)").count(), 5, "RC32 hunks marked");
        assert!(fog.contains("openhl_lighting::cubemap_uv(") && fog.contains("spot_light_tan_angle)) * vec2(-0.5, 0.5) + 0.5") && fog.contains("openhl_uv - floor(openhl_uv)"));
        let rs = include_str!("../../../../vendor/bevy_pbr/src/volumetric_fog/render.rs");
        assert!(rs.contains("OPENHL_VOLFOG_LIGHT_TEXTURES") && rs.contains("set_bind_group(1, &view_bind_group.binding_array, &[])"), "render.rs: RC32 group plumbing");
    }

    /// Scenecost (2026-10-31): `OPENHL_VOLFOG_FAST=1` (`OPENHL_FOG_FAST`, the merged march with per-pixel
    /// local-light culling) composes and validates in every variant the fog is specialized with, and
    /// keeps the stock skip tests (pseudo / scale-0 directional lights, out-of-range local lights).
    #[test]
    fn fog_fast_composes() {
        let mut c = composer();
        let fog = include_str!("../../../../vendor/bevy_pbr/src/volumetric_fog/volumetric_fog.wgsl");
        let lt = ["CLUSTERED_DECALS_ARE_USABLE", "LIGHT_TEXTURES"];
        for extra in [
            &[][..],
            &["DENSITY_TEXTURE"][..],
            &["ATMOSPHERE"][..],
            &["ATMOSPHERE", "MULTISAMPLED"][..],
            &["DENSITY_TEXTURE", "OPENHL_GROUND_FOG"][..],
            &["DENSITY_TEXTURE", "OPENHL_GROUND_FOG", "ATMOSPHERE"][..],
        ] {
            for with_lt in [true, false] {
                let list: Vec<&str> = extra.iter().chain(if with_lt { &lt[..] } else { &[][..] }).chain(&["OPENHL_FOG_FAST"]).copied().collect();
                let mut d = defs(&list);
                d.insert("OPENHL_FOG_GROUP".into(), ShaderDefValue::UInt(2));
                check(&mut c, fog, "volumetric_fog.wgsl (fast)", d);
            }
            let list: Vec<&str> = extra.iter().chain(&["OPENHL_FOG_FAST"]).copied().collect();
            check(&mut c, fog, "volumetric_fog.wgsl (fast, group 1)", defs(&list));
            // `OPENHL_VOLFOG_HALF=1` (never with MSAA), with and without the merged march.
            if !extra.contains(&"MULTISAMPLED") {
                for more in [&["OPENHL_FOG_HALF"][..], &["OPENHL_FOG_HALF", "OPENHL_FOG_FAST"][..]] {
                    let list: Vec<&str> = extra.iter().chain(&lt).chain(more).copied().collect();
                    let mut d = defs(&list);
                    d.insert("OPENHL_FOG_GROUP".into(), ShaderDefValue::UInt(2));
                    check(&mut c, fog, "volumetric_fog.wgsl (half)", d);
                    // Vendor review (2026-10-31): without light textures (group 1, `OPENHL_VOLFOG_LIGHT_TEXTURES=0`).
                    let list: Vec<&str> = extra.iter().chain(more).copied().collect();
                    check(&mut c, fog, "volumetric_fog.wgsl (half, group 1)", defs(&list));
                }
            }
        }
        let composite = include_str!("../../../../vendor/bevy_pbr/src/volumetric_fog/openhl_fog_composite.wgsl");
        check(&mut c, composite, "openhl_fog_composite.wgsl", defs(&[]));
        assert!(fog.contains("let position = vec4(openhl_raster_position.xy * 2.0, openhl_raster_position.zw);"), "half: full-resolution coordinates");
        // Vendor review fix H1: the march and the composite derive one block depth (the nearest of the 2x2) the same way.
        let block_depth = |src: &str, tex: &str| {
            src.contains("fn openhl_block_depth(")
                && ["let p0 = min(h * 2, last);", "let p1 = min(h * 2 + 1, last);"].iter().all(|l| src.contains(l))
                && src.contains(&format!("max(textureLoad({tex}, p0, 0), textureLoad({tex}, vec2(p1.x, p0.y), 0))"))
                && src.contains(&format!("max(textureLoad({tex}, vec2(p0.x, p1.y), 0), textureLoad({tex}, p1, 0))"))
        };
        assert!(block_depth(fog, "depth_texture") && block_depth(composite, "depth_full"), "half: march and composite block depth differ");
        assert!(fog.contains("openhl_block_depth(vec2<i32>(openhl_raster_position.xy))") && composite.contains("let dr = openhl_block_depth(t, full - 1);"), "half: block depth not used");
        for s in ["fn openhl_fast_directional(", "fn openhl_fast_local(", "if (((*light).flags & 48u) != 0u) {", "if (distance_square * (*light).color_inverse_square_range.w >= 1.0) {\n        return vec3(0.0);"] {
            assert!(fog.contains(s), "volumetric_fog.wgsl (fast): {s} missing");
        }
        let rs = include_str!("../../../../vendor/bevy_pbr/src/volumetric_fog/render.rs");
        assert!(rs.contains("\"OPENHL_VOLFOG_FAST\"") && rs.contains("shader_defs.push(\"OPENHL_FOG_FAST\".into())"), "render.rs: OPENHL_VOLFOG_FAST plumbing");
        // Vendor review (2026-10-31): both switches default on; `=0` is the escape back to the stock pass.
        for v in ["OPENHL_VOLFOG_FAST", "OPENHL_VOLFOG_HALF"] {
            assert!(rs.contains(&format!("let on = !std::env::var(\"{v}\").is_ok_and(|v| v.trim() == \"0\"")), "render.rs: {v} must default on with `0` as the escape");
        }
    }
}
