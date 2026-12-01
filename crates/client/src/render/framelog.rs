//! Dev-only per-frame dungeon light log (RC41): `OPENHL_DUNGEON_FRAMELOG=1`. For 10 s after every
//! curtain lift (`transit::REVEALS`) it logs, each frame: the world, the camera's environment-map
//! components and intensities, the global ambient, the colour-grading exposure, the auto-exposure
//! range and speeds, the latest exposure / meter readback and the visible reflection probes. Pair
//! with `OPENHL_EXPOSURE_READBACK_FRAMES=4`. Nothing runs without the variable.

use bevy::light::{AtmosphereEnvironmentMapLight, EnvironmentMapLight, GeneratedEnvironmentMapLight, LightProbe};
use bevy::prelude::*;
use bevy::render::view::ColorGrading;

pub fn enabled() -> bool {
    std::env::var("OPENHL_DUNGEON_FRAMELOG").is_ok_and(|v| v == "1")
}

pub struct FrameLogPlugin;

impl Plugin for FrameLogPlugin {
    fn build(&self, app: &mut App) {
        if enabled() {
            app.add_systems(Last, log);
        }
    }
}

#[allow(clippy::type_complexity)]
fn log(
    time: Res<Time<Real>>,
    world: Option<Res<crate::dungeons::travel::CurrentWorld>>,
    ambient: Res<GlobalAmbientLight>,
    transit: Option<Res<crate::transit::TransitView>>,
    cams: Query<
        (
            Entity,
            &Camera,
            Option<&EnvironmentMapLight>,
            Option<&GeneratedEnvironmentMapLight>,
            Option<&AtmosphereEnvironmentMapLight>,
            Option<&ColorGrading>,
            Option<&bevy::post_process::auto_exposure::AutoExposure>,
            (Option<&DistanceFog>, Option<&bevy::post_process::bloom::Bloom>, Has<bevy::anti_alias::taa::TemporalAntiAliasing>, Option<&bevy::light::VolumetricFog>),
        ),
        With<Camera3d>,
    >,
    probes: Query<&InheritedVisibility, (With<LightProbe>, With<EnvironmentMapLight>, Without<Camera>)>,
    mut seen: Local<u32>,
    mut until: Local<f32>,
    mut frame: Local<u32>,
    mut hist_seq: Local<u32>,
    // Dungeon flat frames (2026-10-16): per-frame correlates of a one-frame veil: the applied
    // exposure, the display-referred adaptation (StandardMaterial / layers weight, fog card factor,
    // spell VFX gain), this frame's asset rewrites, unadapted cards, and the frame time.
    diag: (
        Option<Res<super::postfx::AppliedExposure>>,
        Option<Res<super::emissive_adapt::DisplayEmissive>>,
        Option<Res<crate::spellvfx::render::SpellAdapt>>,
        Option<Res<Assets<super::fogcards::FogCardMaterial>>>,
    ),
    mut ev: (
        MessageReader<AssetEvent<StandardMaterial>>,
        MessageReader<AssetEvent<crate::hlmaterial::layers::LayersMaterial>>,
        MessageReader<AssetEvent<super::fogcards::FogCardMaterial>>,
        MessageReader<AssetEvent<Image>>,
    ),
) {
    let now = time.elapsed_secs();
    let n = crate::transit::REVEALS.load(std::sync::atomic::Ordering::Relaxed);
    if n != *seen {
        *seen = n;
        *until = now + 10.0;
        *frame = 0;
    }
    // (Transit drawable gate round: also every frame behind the curtain while the world camera draws.)
    let phase = transit.as_deref().map(|t| t.phase);
    let held = matches!(phase, Some(crate::transit::Phase::Held | crate::transit::Phase::Revealing));
    if now > *until && !held {
        return;
    }
    *frame += 1;
    let seq = bevy::post_process::auto_exposure::openhl_readback_seq();
    if seq != *hist_seq {
        *hist_seq = seq;
        if let Some((bins, min_log, range)) = bevy::post_process::auto_exposure::openhl_histogram() {
            let total: u64 = bins.iter().map(|&b| b as u64).sum::<u64>().max(1);
            let lit: Vec<String> = bins.iter().enumerate().filter(|(_, b)| **b as u64 * 1000 >= total).map(|(i, b)| format!("{i}:{:.1}%", *b as f64 * 100.0 / total as f64)).collect();
            info!("framelog: histogram #{seq} log2 {min_log:.2}+{range:.2} (bin i at log2 {min_log:.2}+(i-1)/62*{range:.2}) | bins >= 0.1 %: {}", lit.join(" "));
        }
    }
    let probes_on = probes.iter().filter(|v| v.get()).count();
    {
        let n = |it: usize| it;
        let (std_n, lay_n, card_n, img_n) = (n(ev.0.read().count()), n(ev.1.read().count()), n(ev.2.read().count()), n(ev.3.read().count()));
        let cards = diag.3.as_deref().map(|c| (c.len(), c.iter().filter(|(_, m)| m.params.pad0 == 0).count()));
        info!(
            "framelog: diag f{} dt {:.1} ms applied {:?} emissive {:?} stops / weight {:?} spell x{:?} | asset events std {std_n} layers {lay_n} cards {card_n} images {img_n} | cards {:?} (total, factor 1)",
            *frame,
            time.delta_secs() * 1000.0,
            diag.0.as_deref().and_then(|a| a.stops),
            diag.1.as_deref().map(|d| d.applied()),
            diag.1.as_deref().map(|d| d.weight),
            diag.2.as_deref().map(|s| s.0),
            cards,
        );
    }
    for (e, cam, env, gen_env, atmo, grading, ae, (fog, bloom, taa, vfog)) in &cams {
        if !cam.is_active {
            continue;
        }
        info!(
            "framelog: f{} {:.2}s phase {phase:?} world {:?} cam {e:?} order {} clear {:?} env {:?} gen {:?} atmo {:?} ambient {:.4} grading_exp {:?} ae range {:?} speeds {:?} | fog {:?} bloom {:?} taa {taa} vfog {:?} | readback #{} exposure {:?} meter {:?} | reflection probes visible {probes_on}",
            *frame,
            10.0 - (*until - now),
            world.as_deref(),
            cam.order,
            cam.clear_color,
            env.map(|x| x.intensity),
            gen_env.map(|x| x.intensity),
            atmo.map(|x| x.intensity),
            ambient.brightness,
            grading.map(|g| g.global.exposure),
            ae.map(|a| a.range.clone()),
            ae.map(|a| (a.speed_brighten, a.speed_darken, a.exponential_transition_distance)),
            fog.map(|f| (f.color.to_srgba().to_f32_array(), format!("{:?}", f.falloff))),
            bloom.map(|b| b.intensity),
            vfog.map(|v| (v.ambient_intensity, v.step_count)),
            bevy::post_process::auto_exposure::openhl_readback_seq(),
            bevy::post_process::auto_exposure::openhl_exposure(),
            bevy::post_process::auto_exposure::openhl_meter().map(|m| (m.0 + super::sky::ue_ev100_offset(), m.1, m.2)),
        );
    }
}
