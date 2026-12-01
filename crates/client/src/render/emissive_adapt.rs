//! Display-referred emissive adaptation (RC41 render-152 root cause).
//!
//! HL's display-referred emissives (`MF_AutoExposureAdaptation` masters, `hlmaterial::layers::
//! DISPLAY_REFERRED_EMISSIVE`: emissive_exposure_weight 0, no exposure gain) cancel the eye
//! adaptation in the material: they show at the same on-screen brightness whatever the exposure.
//! Ours skip only the camera's fixed exposure; Bevy's auto exposure scales the whole image after the
//! material (tonemapping) and meters them first. In a dark cave the eye opens +4..+12 stops, so
//! they were shown 2^4..2^12 too bright and they dominated the meter. The GPU bisect (one session,
//! `render::bisect`) measured it on Cav_Dungeon_03: pre-clamp meter UE EV100 12.4 at baseline,
//! 2.3 with only the StandardMaterial emissives off, ~13.6 with any other category off (cards,
//! custom materials, translucent, water, local lights, clear colour, probes / env / ambient).
//!
//! Fix, as `spellvfx::render::adapt_gain` already does for spell VFX: those emissives are scaled by
//! `2^-(applied_stops - APPLIED_REF_STOPS)` through their exposure weight, never their colour (the daylight reference, so the Overland by day is
//! unchanged), eased over ~1 s, touched only when the factor moves by more than a quarter stop.
//! New and rewritten materials (streaming, twins, LOD copies) get the current weight; the colour is
//! never scaled, so nothing can compound (RC41: the first version scaled the colour and rebased on
//! every Modified event, and copies of an already-scaled material stacked it: a layers proxy in
//! Cairn_Dungeon_8 climbed from 1.2 to 38). Fog sheets / godrays (`fogcards.wgsl`, display-referred additive) take the same
//! factor through their params. Scope: `OPENHL_EMISSIVE_ADAPT` = `all` (default since the RC45 night pass:
//! everywhere, as HL), `dungeons` (separate worlds only, the Overland keeps factor 1: RC41-RC45), `0` (off, RC40).
//!
//! RC45 night pass: with the Overland at factor 1, its display-referred emissives (castle and
//! Hogsmeade windows, lamps, candles: `layers texture proxy` emissive 6-60) were shown 2^11 brighter
//! than HL under the night exposure (+12 stops), pulling the meter and, once the bloom floor was fixed
//! (vendored `bevy_post_process` bloom, `OPENHL_BLOOM_FLOOR`), blooming at that energy. HL's
//! `MF_AutoExposureAdaptation` cancels the eye on the Overland as in the dungeons, so the night windows
//! glow at their daylight on-screen level, as HL. (It was not the night veil: that was the bloom floor.)

use std::collections::HashMap;

use bevy::prelude::*;

/// `AppliedExposure` stops at the daylight reference the display gain was tuned at (render-55).
pub const APPLIED_REF_STOPS: f32 = 0.7;
/// The factor's range in stops (bright scenes may lift display emissives at most this much).
pub const RANGE_STOPS: (f32, f32) = (-12.0, 3.0);
/// Hysteresis (stops) before materials are rewritten.
const STEP_STOPS: f32 = 0.25;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Off,
    Dungeons,
    All,
}

pub fn parse_scope(v: Option<&str>) -> Scope {
    match v.map(str::trim) {
        Some("0" | "off" | "false") => Scope::Off,
        Some("dungeons" | "dungeon") => Scope::Dungeons,
        _ => Scope::All,
    }
}

pub fn scope() -> Scope {
    static V: std::sync::OnceLock<Scope> = std::sync::OnceLock::new();
    *V.get_or_init(|| parse_scope(std::env::var("OPENHL_EMISSIVE_ADAPT").ok().as_deref()))
}

/// The emissive factor's target exponent (stops) for the applied exposure, in scope.
pub fn target_stops(applied: Option<f32>, in_scope: bool) -> f32 {
    match applied.filter(|s| s.is_finite()) {
        Some(s) if in_scope => (-(s - APPLIED_REF_STOPS)).clamp(RANGE_STOPS.0, RANGE_STOPS.1),
        _ => 0.0,
    }
}

/// Whether a material is a display-referred emissive this adapts: any `emissive_exposure_weight`
/// other than exactly 1 (scene-referred) with a non-black emissive. Display-referred masters start
/// at 0 and carry [`weight_for`]'s value once adapted, so a clone (texstream / LOD / twin copies)
/// is still recognised and simply gets the current weight again.
pub fn display_emissive(m: &StandardMaterial) -> bool {
    m.emissive_exposure_weight != 1.0 && (m.emissive.red > 0.0 || m.emissive.green > 0.0 || m.emissive.blue > 0.0)
}

/// The camera's fixed exposure factor (`Exposure { ev100: DEFAULT_EV100 }`: 2^-EV / 1.2).
pub fn camera_exposure() -> f32 {
    2f32.powf(-super::DEFAULT_EV100) / 1.2
}

/// Bevy multiplies emissive by `mix(1, view.exposure, weight)` (`pbr_functions.wgsl`). The weight
/// that makes that factor `k`: `(1 - k) / (1 - e)`. RC41 root fix for the compounding: the factor
/// lives in the weight (set absolutely from `k`, idempotent), never in the emissive colour, which
/// stays whatever its owner wrote. `k` is kept above `e / 4` (positive factor).
pub fn weight_for(k: f32, e: f32) -> f32 {
    let k = k.max(e * 0.25);
    let w = (1.0 - k) / (1.0 - e).max(1e-6);
    // Exactly 1 is the scene-referred marker: nudge off it.
    if w == 1.0 { 1.0 - 1e-6 } else { w }
}

#[derive(Resource, Default)]
pub struct DisplayEmissive {
    /// The applied factor's exponent (stops) and the eased target.
    applied: f32,
    smooth: Option<f32>,
    /// The exposure weight now applied to display-referred materials (0 = factor 1).
    pub weight: f32,
}

/// Whether a layers material's base is display-referred: any weight other than exactly 1. The
/// layers shader keeps `emissive.a` (the weight) for its own emissive term too (`layers.wgsl`:
/// `emissive.rgb * s.emis + s.e * lp.gain`), so candles / lamp glass / props whose glow comes from
/// the extension (black base colour) are covered as well.
pub fn display_layers(m: &crate::hlmaterial::layers::LayersMaterial) -> bool {
    m.base.emissive_exposure_weight != 1.0
}

/// `OPENHL_EMISSIVE_ADAPT_LAYERS=0`: the layers materials keep their weight (RC41 first pass, audit item 1).
pub fn layers_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_EMISSIVE_ADAPT_LAYERS").is_ok_and(|v| v.trim() == "0"))
}

pub struct EmissiveAdaptPlugin;

impl Plugin for EmissiveAdaptPlugin {
    fn build(&self, app: &mut App) {
        if scope() == Scope::Off {
            return;
        }
        let chain = (
            adapt,
            adapt_cards.run_if(resource_exists::<Assets<super::fogcards::FogCardMaterial>>),
            adapt_layers.run_if(resource_exists::<Assets<crate::hlmaterial::layers::LayersMaterial>>.and(|| layers_enabled())),
        )
            .chain();
        // Dungeon flat frames (2026-10-16): an owner that rewrites a display-referred material
        // (streaming, LOD copies, a twin) writes weight 0 (factor 1), and this pass repairs it from
        // the material's `Modified` event. Those events are sent by `Assets::asset_events`
        // (`AssetEventSystems`, PostUpdate); unordered against it this pass saw them a frame late
        // about half the time, and the material was extracted and drawn one frame at factor 1:
        // 2^11 too bright in a cave. `OPENHL_EMISSIVE_ADAPT_ORDER=0` = unordered.
        if std::env::var("OPENHL_EMISSIVE_ADAPT_ORDER").is_ok_and(|v| v.trim() == "0") {
            app.init_resource::<DisplayEmissive>().add_systems(PostUpdate, chain);
        } else {
            app.init_resource::<DisplayEmissive>().add_systems(PostUpdate, chain.after(bevy::asset::AssetEventSystems));
        }
    }
}

impl DisplayEmissive {
    /// The applied factor's exponent (stops; 0 = factor 1).
    pub fn applied(&self) -> f32 {
        self.applied
    }
}

fn adapt(
    mut st: ResMut<DisplayEmissive>,
    applied: Option<Res<super::postfx::AppliedExposure>>,
    world: Option<Res<crate::dungeons::travel::CurrentWorld>>,
    time: Res<Time<Real>>,
    mut mats: ResMut<Assets<StandardMaterial>>,
    mut events: MessageReader<AssetEvent<StandardMaterial>>,
    mut logged: Local<f32>,
) {
    let in_scope = match scope() {
        Scope::Off => false,
        Scope::All => true,
        Scope::Dungeons => super::ppv::areafog::in_separate_world(world.as_deref()),
    };
    let target = target_stops(applied.as_deref().and_then(|a| a.stops), in_scope);
    // Leaving scope snaps back (the Overland must not ease through a cave's factor).
    let e = st.smooth.get_or_insert(target);
    *e = if in_scope { *e + (target - *e) * time.delta_secs().clamp(0.0, 1.0) } else { target };
    let want = *e;
    let cam_e = camera_exposure();
    let changed = (want - st.applied).abs() >= STEP_STOPS || (want == 0.0 && st.applied != 0.0);
    if changed {
        st.applied = want;
    }
    let w = if st.applied == 0.0 { 0.0 } else { weight_for(2f32.powf(st.applied), cam_e) };
    st.weight = w;
    if changed {
        let ids: Vec<AssetId<StandardMaterial>> = mats.iter().filter(|(_, m)| display_emissive(m) && (m.emissive_exposure_weight - w).abs() > 1e-7).map(|(i, _)| i).collect();
        let n = ids.len();
        for id in ids {
            if let Some(mut m) = mats.get_mut(id) {
                m.emissive_exposure_weight = w;
            }
        }
        if (want - *logged).abs() >= 1.0 || (want == 0.0 && *logged != 0.0) {
            *logged = want;
            info!("render: display-referred emissives x2^{want:.2} via exposure weight {w:.6} ({n} material(s) updated; applied exposure {:?} stops, scope {:?})", applied.as_deref().and_then(|a| a.stops), scope());
        }
    }
    // New / rewritten materials (owners write weight 0 again): the current weight.
    let touched: Vec<AssetId<StandardMaterial>> = events
        .read()
        .filter_map(|ev| match ev {
            AssetEvent::Added { id } | AssetEvent::Modified { id } => Some(*id),
            _ => None,
        })
        .collect();
    for id in touched {
        if mats.get(id).is_some_and(|m| display_emissive(m) && (m.emissive_exposure_weight - w).abs() > 1e-7)
            && let Some(mut m) = mats.get_mut(id)
        {
            m.emissive_exposure_weight = w;
        }
    }
}

/// The same weight on `LayersMaterial` bases (audit item 1: HL's display-referred masters, MM_Candles,
/// MM_LampInterior, MM_Prop, glass, are layers materials; the StandardMaterial-only pass left them
/// at weight 0, i.e. 2^(applied - 0.7) too bright in a cave: the Cairn_Dungeon_8 "proxy at 38").
fn adapt_layers(st: Res<DisplayEmissive>, mut mats: ResMut<Assets<crate::hlmaterial::layers::LayersMaterial>>, mut events: MessageReader<AssetEvent<crate::hlmaterial::layers::LayersMaterial>>, mut last: Local<Option<u32>>) {
    let w = st.weight;
    let touched: Vec<AssetId<crate::hlmaterial::layers::LayersMaterial>> = events
        .read()
        .filter_map(|ev| match ev {
            AssetEvent::Added { id } | AssetEvent::Modified { id } => Some(*id),
            _ => None,
        })
        .collect();
    let ids: Vec<AssetId<crate::hlmaterial::layers::LayersMaterial>> = if *last != Some(w.to_bits()) { mats.ids().collect() } else { touched };
    *last = Some(w.to_bits());
    for id in ids {
        if mats.get(id).is_some_and(|m| display_layers(m) && (m.base.emissive_exposure_weight - w).abs() > 1e-7)
            && let Some(mut m) = mats.get_mut(id)
        {
            m.base.emissive_exposure_weight = w;
        }
    }
}

/// `fogcards.wgsl`'s factor bits (`CardParams::pad0`; 0 = 1).
pub fn card_bits(k: f32) -> u32 {
    if k == 1.0 { 0 } else { k.to_bits() }
}

/// Fog sheets / godrays (display-referred additive): the same factor through their params.
fn adapt_cards(st: Res<DisplayEmissive>, mut cards: ResMut<Assets<super::fogcards::FogCardMaterial>>, mut events: MessageReader<AssetEvent<super::fogcards::FogCardMaterial>>, mut last: Local<u32>) {
    let bits = card_bits(2f32.powf(st.applied));
    // (Modified too, dungeon flat frames 2026-10-16: a rewritten card comes back with `pad0` 0.)
    let added: Vec<AssetId<super::fogcards::FogCardMaterial>> = events.read().filter_map(|e| if let AssetEvent::Added { id } | AssetEvent::Modified { id } = e { Some(*id) } else { None }).collect();
    let ids: Vec<AssetId<super::fogcards::FogCardMaterial>> = if bits != *last { cards.ids().collect() } else { added };
    *last = bits;
    for id in ids {
        if cards.get(id).is_some_and(|c| c.params.pad0 != bits)
            && let Some(mut c) = cards.get_mut(id)
        {
            c.params.pad0 = bits;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_follows_the_eye_in_scope_only() {
        assert_eq!(target_stops(Some(APPLIED_REF_STOPS), true), 0.0);
        assert_eq!(target_stops(Some(12.7), true), -12.0);
        assert!((target_stops(Some(4.7), true) + 4.0).abs() < 1e-5);
        assert_eq!(target_stops(Some(-5.0), true), 3.0);
        assert_eq!(target_stops(Some(9.0), false), 0.0);
        assert_eq!(target_stops(None, true), 0.0);
        assert_eq!(target_stops(Some(f32::NAN), true), 0.0);
    }

    #[test]
    fn card_factor_bits() {
        assert_eq!(card_bits(1.0), 0);
        assert_eq!(f32::from_bits(card_bits(0.25)), 0.25);
    }

    #[test]
    fn scope_parses() {
        // RC45 night pass: everywhere by default, as HL (`dungeons` = RC41-RC45).
        assert_eq!(parse_scope(None), Scope::All);
        assert_eq!(parse_scope(Some("all")), Scope::All);
        assert_eq!(parse_scope(Some("1")), Scope::All);
        assert_eq!(parse_scope(Some("0")), Scope::Off);
        assert_eq!(parse_scope(Some("dungeons")), Scope::Dungeons);
    }

    #[test]
    fn weight_gives_the_factor() {
        let e = camera_exposure();
        for k in [1.0f32, 0.5, 2f32.powf(-8.0), 2f32.powf(-11.0), 4.0] {
            let w = weight_for(k, e);
            let f = 1.0 + w * (e - 1.0);
            assert!((f.log2() - k.max(e * 0.25).log2()).abs() < 0.02, "k {k} w {w} f {f}");
            assert!(w != 1.0);
        }
    }

    #[test]
    fn only_display_referred_emissives() {
        let mut m = StandardMaterial { emissive: LinearRgba::rgb(0.125, 0.125, 0.125), emissive_exposure_weight: 0.0, ..default() };
        assert!(display_emissive(&m));
        m.emissive_exposure_weight = 0.9993;
        assert!(display_emissive(&m), "an adapted one stays display-referred");
        m.emissive_exposure_weight = 1.0;
        assert!(!display_emissive(&m));
        m.emissive_exposure_weight = 0.0;
        m.emissive = LinearRgba::BLACK;
        assert!(!display_emissive(&m));
    }

    #[test]
    fn adapts_without_compounding_and_restores() {
        use crate::dungeons::travel::CurrentWorld;
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()))
            .init_asset::<StandardMaterial>()
            .init_resource::<DisplayEmissive>()
            .insert_resource(super::super::postfx::AppliedExposure { stops: Some(8.7) })
            .insert_resource(CurrentWorld::Dungeon("Cav_Dungeon_03".into()))
            .add_systems(Update, adapt);
        let base = LinearRgba::rgb(0.5, 0.5, 0.5);
        let h = app.world_mut().resource_mut::<Assets<StandardMaterial>>().add(StandardMaterial { emissive: base, emissive_exposure_weight: 0.0, ..default() });
        let scene = app.world_mut().resource_mut::<Assets<StandardMaterial>>().add(StandardMaterial { emissive: base, emissive_exposure_weight: 1.0, ..default() });
        for _ in 0..4 {
            app.update();
        }
        let get = |app: &App, h: &Handle<StandardMaterial>| app.world().resource::<Assets<StandardMaterial>>().get(h).unwrap().clone();
        let m = get(&app, &h);
        assert_eq!(m.emissive, base, "the colour is never touched");
        let f = 1.0 + m.emissive_exposure_weight * (camera_exposure() - 1.0);
        assert!((f.log2() + 8.0).abs() < 0.3, "{f}");
        // A clone of the adapted material (texstream / twins) keeps the same factor: no compounding.
        let clone = app.world_mut().resource_mut::<Assets<StandardMaterial>>().add(m.clone());
        for _ in 0..3 {
            app.update();
        }
        assert_eq!(get(&app, &clone).emissive, base);
        assert!((get(&app, &clone).emissive_exposure_weight - m.emissive_exposure_weight).abs() < 1e-6);
        assert_eq!(get(&app, &scene).emissive_exposure_weight, 1.0, "scene-referred untouched");
        // RC45 night pass: the Overland is in scope too (as HL), so the same eye keeps the same factor
        // there (`OPENHL_EMISSIVE_ADAPT=dungeons` snapped it back to 1, RC41-RC45).
        app.insert_resource(CurrentWorld::Overland);
        app.update();
        app.update();
        assert_eq!(scope(), Scope::All);
        assert!((get(&app, &h).emissive_exposure_weight - m.emissive_exposure_weight).abs() < 1e-6);
    }

}
