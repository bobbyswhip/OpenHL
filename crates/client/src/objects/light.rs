//! Light fixtures: HL's point/spot light components (converted like the level's
//! lights, see `world::light_units`) with `AnimatedLightComponent` flicker, switched
//! by the day/night cycle the way HL's `BP_LightFixture_Master` does
//! (`DayNightLocalLightControllerComponent` + its `On During Day` / `SunLight Min/Max`).

use bevy::{light::NotShadowCaster, prelude::*};
use serde_json::Value;

use super::{ObjectOwned, ObjectSettings, vfx::VfxEmitter};
use crate::world::{LevelEntity, LocalShadowCaster, light_units};

/// HL's AnimatedLight "math based" flicker: two waves (`WaveSpeed1/2`) between
/// `MinIntensity` and 1 of the light's authored intensity.
#[derive(Component, Clone, Debug)]
pub struct Flicker {
    pub base: f32,
    pub wave1: f32,
    pub wave2: f32,
    pub min: f32,
    pub phase: f32,
}

/// On a light fixture object's root: HL's day/night switch.
///
/// `BP_LightFixture_Master`: fixtures with `On During Day` false are lit only when the
/// sun is weak — `SunLight Min/Max` (0.25..1 on the Overland fixtures) is the window of
/// the rig's normalised sun intensity (`C_SunLight_Altitude_Directionallight_Intensity`)
/// over which they fade from fully lit to off: lit from sunset (the sun at the horizon
/// is 0.31) through the night, off once the sun is 20° up. Interior candles and
/// chandeliers (`On During Day` true, the master's default) stay lit.
#[derive(Component, Clone, Copy, Debug)]
pub struct NightFixture {
    pub on_during_day: bool,
    pub min: f32,
    pub max: f32,
    /// 0 (off) .. 1 (fully lit), set by [`switch`].
    pub factor: f32,
    /// HL `Static Only Shadows` (UE `CastDynamicShadow` off): its lights' shadows take no
    /// animated casters (`bevy::light::StaticOnlyShadows`), so characters cast none from it.
    pub static_only_shadows: bool,
    /// 0..1 multiplier on the factor: HL torches placed unlit stay at 0 until lit
    /// (`super::torch`, Incendio via the server's replicated state); every other fixture is 1.
    pub gate: f32,
}

impl NightFixture {
    pub fn from_hl(hl: Option<&Value>) -> Self {
        let on_during_day = hl.and_then(|h| h.get("On During Day")).and_then(Value::as_bool).unwrap_or(true);
        let mm = hl.and_then(|h| h.get("SunLight Min/Max"));
        let f = |k: &str, d: f32| mm.and_then(|m| m.get(k)).and_then(Value::as_f64).map_or(d, |x| x as f32);
        let (min, max) = (f("X", 0.25), f("Y", 1.0));
        let static_only_shadows = hl.and_then(|h| h.get("Static Only Shadows")).and_then(Value::as_bool).unwrap_or(false);
        NightFixture { on_during_day, min: min.min(max - 0.01), max, factor: 1.0, static_only_shadows, gate: 1.0 }
    }

    fn factor_for(&self, sun_unit: f32) -> f32 {
        if self.on_during_day {
            return self.gate;
        }
        let t = ((sun_unit - self.min) / (self.max - self.min)).clamp(0.0, 1.0);
        (1.0 - t * t * (3.0 - 2.0 * t)) * self.gate
    }
}

pub(super) fn spawn(commands: &mut Commands, part: Entity, spec: &Value, flicker: Option<&Value>, settings: &ObjectSettings) {
    let f = |k: &str| spec.get(k).and_then(Value::as_f64).map(|x| x as f32);
    let visible = spec.get("visible").and_then(Value::as_bool).unwrap_or(true);
    if !visible && !settings.always_lit {
        return;
    }
    if !settings.lights {
        // Perf A/B only (`OPENHL_OBJECT_LIGHTS=0`): no real-time light, no FixtureLight
        // bookkeeping. Emissive materials on the fixture mesh itself are untouched.
        return;
    }
    let units = spec.get("units").and_then(Value::as_str).unwrap_or("Unitless");
    let spot = spec.get("type").and_then(Value::as_str) == Some("spot");
    let outer = f("outer_deg").unwrap_or(44.0).clamp(1.0, 89.0);
    let lm = light_units::local_lumens(f("intensity").unwrap_or(0.0).max(0.0), units, spot.then_some(outer));
    let c = spec.get("color").and_then(Value::as_array).map_or([1.0; 3], |a| {
        let g = |i: usize| a.get(i).and_then(Value::as_f64).unwrap_or(1.0) as f32;
        [g(0), g(1), g(2)]
    });
    let temp = f("temperature_k").map_or([1.0; 3], light_units::kelvin_rgb);
    let color = Color::srgb(c[0] * temp[0], c[1] * temp[1], c[2] * temp[2]);
    let range = f("radius_m").filter(|r| *r > 0.0).unwrap_or(5.0);
    // UE lights shine along +X; Bevy's along -Z (R_y(-90°) maps -Z onto +X).
    let tf = Transform::from_rotation(Quat::from_rotation_y(-std::f32::consts::FRAC_PI_2));
    let mut e = if spot {
        let inner = f("inner_deg").unwrap_or(0.0).clamp(0.0, outer);
        commands.spawn((
            SpotLight { intensity: lm, color, range, inner_angle: inner.to_radians(), outer_angle: outer.to_radians(), shadow_maps_enabled: false, ..default() },
            tf,
        ))
    } else {
        commands.spawn((PointLight { intensity: lm, color, range, shadow_maps_enabled: false, ..default() }, tf))
    };
    let shadows = spec.get("shadows").and_then(Value::as_bool).unwrap_or(false);
    e.insert((ChildOf(part), ObjectOwned, LevelEntity, NotShadowCaster, FixtureLight { range, base: lm, factor: 1.0, shadows }, Visibility::Hidden));
    // HL `VolumetricScatteringIntensity` (UE default 1; older caches lack it).
    e.insert(crate::render::volfog::LightScatter(f("volumetric_scattering").unwrap_or(1.0)));
    if let Some(src) = spec.get("source").and_then(Value::as_str) {
        e.insert(ObjectLightSource(src.to_owned()));
    }
    if let Some(fl) = flicker.filter(|v| v.get("enabled").and_then(Value::as_bool) != Some(false)) {
        let g = |k: &str, d: f32| fl.get(k).and_then(Value::as_f64).map_or(d, |x| x as f32);
        let seed = (lm.to_bits() ^ range.to_bits()).wrapping_mul(2654435761) % 1000;
        e.insert(Flicker {
            base: lm,
            wave1: g("wave_speed1", 12.0),
            wave2: g("wave_speed2", 17.0),
            min: g("min_intensity", 0.65).clamp(0.0, 1.0),
            phase: seed as f32 * 0.00628,
        });
    }
}

/// The `<Level>:<Actor>.<Component>` of a fixture light, the key `world::spawn_lights` gives the
/// same component's level copy (`dnlights::LevelLightSource`).
#[derive(Component, Clone, Debug)]
pub struct ObjectLightSource(pub String);

/// `OPENHL_OBJECT_LIGHT_DEDUPE=0`: a light the objects layer runs also keeps its level copy (both
/// shine, the level one without flicker or day/night switch: RC53 and before).
pub fn dedupe_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_OBJECT_LIGHT_DEDUPE").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off")))
}

/// On a level light whose objects-layer duplicate was removed ([`pair_level_copies`]): the fixture
/// object's root (its [`NightFixture`] switch) and HL's flicker, applied to the level copy by
/// [`drive_level_twins`] on its own authored intensity.
#[derive(Component, Clone, Debug)]
pub struct LevelTwin {
    pub root: Option<Entity>,
    /// The level copy's authored intensity (lm), as `world::spawn_lights` set it.
    pub base: f32,
    pub flicker: Option<Flicker>,
}

/// What a paired source's objects copy contributed, kept after that copy is gone so a level copy
/// that respawns (tier reload) gets it again.
#[derive(Resource, Default)]
pub struct TwinRegistry(pub std::collections::HashMap<String, (Option<Entity>, Option<Flicker>)>);

/// One light, one copy, and it is the level's. A plain `PointLight` / `SpotLight` actor with an
/// `AnimatedLightComponent` (the objects layer's `light` family: the Undercroft's and the
/// basements' lanterns and braziers, the Forbidden Forest's green 5 cd `PointLight_FireFly*`
/// under the `WFX_FireFlies*` WorldFX actors) is in both the tier's `level.json` lights and its
/// `objects.json`, and both spawned it, so it shone twice.
///
/// The level copy is the one that lights the room as authored: always present, shadows per HL,
/// no distance cull and no count cap. The objects copy is spawned hidden and shown only by
/// [`cull`] (within 30 m / 3x range, nearest `fixture_lights` 8-32 by tier), without shadows and
/// below its parked part's visibility; dropping the level copy (the 2026-10-28 first version)
/// left dense interiors to that capped copy (RC54 gate: Undercroft crypt x0.24, Hufflepuff
/// basement x0.93). So the objects copy is removed once its level copy exists, and its flicker and
/// fixture switch move onto the level copy ([`LevelTwin`]). An objects light with no level copy
/// (unlit torches given HL's lit setup, `visible: false` lights) is never touched. A level copy HL's
/// day/night controller drives (`dnlights`) or the day/night rig switches (`NightOnlyLight`,
/// `DaylightFill`) keeps that drive; it only loses the duplicate.
pub(super) fn pair_level_copies(
    mut commands: Commands,
    new_obj: Query<(), Added<ObjectLightSource>>,
    new_level: Query<(), Added<crate::render::ppv::dnlights::LevelLightSource>>,
    obj: Query<(Entity, &ObjectLightSource, &ChildOf, Option<&Flicker>)>,
    parents: Query<&ChildOf, Without<ObjectLightSource>>,
    level: Query<(Entity, &crate::render::ppv::dnlights::LevelLightSource, Option<&PointLight>, Option<&SpotLight>, Has<LevelTwin>)>,
    mut reg: ResMut<TwinRegistry>,
    mut total: Local<usize>,
) {
    if !dedupe_enabled() || (new_obj.is_empty() && new_level.is_empty()) {
        return;
    }
    // Objects copies waiting for their level copy.
    let mut waiting: std::collections::HashMap<&str, Entity> = std::collections::HashMap::new();
    for (e, src, part, fl) in &obj {
        let root = parents.get(part.parent()).map_or(part.parent(), ChildOf::parent);
        reg.0.insert(src.0.clone(), (Some(root), fl.cloned()));
        waiting.insert(src.0.as_str(), e);
    }
    let mut n = 0;
    for (e, src, p, s, twinned) in &level {
        let Some((root, flicker)) = reg.0.get(&src.0).cloned() else { continue };
        if let Some(o) = waiting.get(src.0.as_str()) {
            // Strip the light, keep the entity: `switch` / `cull` may still queue inserts on it this
            // frame (a despawn here panicked their commands: RC54 fix run, LocalShadowCaster).
            commands.entity(*o).try_remove::<(PointLight, SpotLight, FixtureLight, Flicker, ObjectLightSource, LocalShadowCaster)>();
            n += 1;
        } else if twinned {
            continue;
        }
        let base = p.map(|p| p.intensity).or(s.map(|s| s.intensity)).unwrap_or(0.0);
        commands.entity(e).try_insert(LevelTwin { root, base, flicker });
    }
    if n > 0 {
        *total += n;
        info!("objects: {n} duplicate fixture lights folded into their level copies ({} in all)", *total);
    }
}

/// [`drive_level_twins`] also plays HL's AnimatedLight flicker on the level copy (`OPENHL_TWIN_FLICKER=0`:
/// steady, as RC54b). RC54b turned it off: the 2026-10-29 fix run measured the Forbidden Forest's
/// firefly view x2.19 with it, read as `render::volfog` scatter reaching only lights re-extracted
/// every frame. The interiors pass could not reproduce either: that run was Medium (no volumetric
/// fog there), and on the current tree flicker on vs off gives the forest view x1.001 (Medium,
/// 46 vs 47 bright blobs) and x1.002 (High, 3 vs 5 blobs), the crypt x0.97-0.98; the fog list is the
/// same with steady lights (light census, 6-8 of 16 volumetric lights in view). HL flickers them.
pub fn twin_flicker() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_TWIN_FLICKER").is_ok_and(|v| v.trim() == "0" || v.eq_ignore_ascii_case("off")))
}

/// The objects copy's fixture switch (and, with [`twin_flicker`], its flicker) on a [`LevelTwin`].
/// Written only when the value moves (a steady light stays unchanged, as RC53's level copy).
/// Lights the day/night rig or HL's controller drives are left to them.
#[allow(clippy::type_complexity)]
pub(super) fn drive_level_twins(
    time: Res<Time>,
    settings: Res<ObjectSettings>,
    roots: Query<&NightFixture>,
    mut lights: Query<
        (&LevelTwin, Option<&mut PointLight>, Option<&mut SpotLight>),
        (Without<crate::world::NightOnlyLight>, Without<crate::world::DaylightFill>, Without<crate::render::ppv::dnlights::DayNightCurveLight>),
    >,
) {
    let t = time.elapsed_secs() * settings.time_scale;
    let flick = twin_flicker();
    for (tw, p, s) in &mut lights {
        let factor = tw.root.and_then(|r| roots.get(r).ok()).map_or(1.0, |nf| nf.factor);
        let wave = tw.flicker.as_ref().filter(|_| flick).map_or(1.0, |f| flicker_scale(f, t));
        let i = tw.base * factor * wave;
        let moved = |cur: f32| (cur - i).abs() > 1e-4 * tw.base.max(1e-6);
        if let Some(mut p) = p
            && moved(p.intensity)
        {
            p.intensity = i;
        }
        if let Some(mut s) = s
            && moved(s.intensity)
        {
            s.intensity = i;
        }
    }
}

/// HL's AnimatedLight "math based" flicker at time `t`: `min`..1 of the authored intensity.
fn flicker_scale(f: &Flicker, t: f32) -> f32 {
    // Two incommensurate waves (HL's WaveSpeed1/2), 0..1.
    let w = 0.5 + 0.25 * ((t * f.wave1 + f.phase).sin() + (t * f.wave2 * 1.37 + f.phase * 3.1).sin());
    f.min + (1.0 - f.min) * w.clamp(0.0, 1.0)
}

/// Marks a fixture light (distance-culled: HL has hundreds per wing, each costs clustering + shading).
#[derive(Component)]
pub struct FixtureLight {
    pub range: f32,
    /// Authored intensity (lm) and the day/night switch factor on it.
    pub base: f32,
    pub factor: f32,
    /// HL casts shadows from it: while lit it competes for the nearest-shadow budget
    /// (`world::LocalShadowSettings`, the nearest 2 within 30 m).
    pub shadows: bool,
}

/// Below this switch factor a fixture is off (hidden, no flame, no shadow slot).
const OFF: f32 = 0.02;

/// The day/night switch (4× a second): each fixture's factor, its lights' intensity,
/// shadow eligibility and flames.
pub(super) fn switch(
    time: Res<Time>,
    mut next: Local<f32>,
    mut commands: Commands,
    dn: Option<Res<crate::daynight::DayNight>>,
    mut roots: Query<(Entity, &mut NightFixture)>,
    parents: Query<&ChildOf>,
    mut lights: Query<(Entity, &ChildOf, &mut FixtureLight, Option<&mut PointLight>, Option<&mut SpotLight>, Has<Flicker>, Has<LocalShadowCaster>)>,
    mut emitters: Query<(&ChildOf, &mut Visibility), With<VfxEmitter>>,
    mut count: Local<usize>,
) {
    // New fixtures (a tier streamed in) are switched at once, not up to 0.25 s later lit.
    let n = lights.iter().count() + roots.iter().count();
    let fresh = n != *count;
    *count = n;
    if time.elapsed_secs() < *next && !fresh {
        return;
    }
    *next = time.elapsed_secs() + 0.25;
    // Without the cycle (or with it off) fixtures keep their authored state: lit.
    let sun_unit = dn.as_deref().filter(|_| crate::daynight::enabled()).map_or(0.0, |d| d.sun_unit);
    let mut changed = vec![];
    for (e, mut nf) in &mut roots {
        let f = nf.factor_for(sun_unit);
        if (nf.factor - f).abs() > 1e-3 || fresh {
            nf.factor = f;
            changed.push((e, f));
        }
    }
    let factor_of = |root: Entity| roots.get(root).map(|(_, nf)| nf.factor).unwrap_or(1.0);
    let static_only_of = |root: Entity| roots.get(root).is_ok_and(|(_, nf)| nf.static_only_shadows);
    for (e, part, mut fl, mut p, mut s, flickers, caster) in &mut lights {
        let root = parents.get(part.parent()).map_or(part.parent(), ChildOf::parent);
        let f = factor_of(root);
        if (fl.factor - f).abs() > 1e-3 || fl.is_added() {
            fl.factor = f;
            if !flickers {
                if let Some(p) = p.as_mut() {
                    p.intensity = fl.base * f;
                }
                if let Some(s) = s.as_mut() {
                    s.intensity = fl.base * f;
                }
            }
        }
        let want_caster = fl.shadows && f > OFF;
        if want_caster != caster {
            if want_caster {
                commands.entity(e).insert(LocalShadowCaster);
                if static_only_of(root) {
                    commands.entity(e).insert(bevy::light::StaticOnlyShadows);
                }
            } else {
                commands.entity(e).remove::<LocalShadowCaster>();
                if let Some(p) = p.as_mut() {
                    p.shadow_maps_enabled = false;
                }
                if let Some(s) = s.as_mut() {
                    s.shadow_maps_enabled = false;
                }
            }
        }
    }
    if !changed.is_empty() {
        for (part, mut vis) in &mut emitters {
            let Some(f) = changed.iter().find(|(r, _)| *r == part.parent()).map(|c| c.1) else { continue };
            let want = if f > OFF { Visibility::Inherited } else { Visibility::Hidden };
            if *vis != want {
                *vis = want;
            }
        }
    }
}

/// RC34 (owner: lamps and candles glow at noon): on each drawn primitive of a light fixture object
/// (objects layer), its fixture root. The fixture's own glow — lamp glass (`MM_LampInterior`) and
/// candles (`MM_Candles`) — follows the root's [`NightFixture::factor`], as HL's
/// `BP_LightFixture_Master` / `BP_Candles` switch their MIDs (lamp `Emissive Multiplier` 0 when off;
/// candles swap to `NoGlowMaterial` = `MI_Candles_Noglow`, `Emissive Intensity` 0).
#[derive(Component, Clone, Copy, Debug)]
pub struct EmissiveSwitch(pub Entity);

/// `OPENHL_LAMP_SWITCH=0`: the fixtures' glass and candles keep a constant glow (RC33).
pub fn lamp_switch_enabled() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| !std::env::var("OPENHL_LAMP_SWITCH").is_ok_and(|v| v == "0" || v.eq_ignore_ascii_case("off")))
}

/// The per-instance `MeshTag` the layers shader reads for MODE_LAMP / MODE_CANDLE (layers.wgsl, the
/// emissive line): the low 16 bits are the "off" amount, 0 = lit (every untagged entity), 65535 = off.
pub fn off_tag(lit: f32) -> u32 {
    ((1.0 - lit.clamp(0.0, 1.0)) * 65535.0).round() as u32
}

/// Whether a tag update is worth a re-extraction: a 1/64 step, or reaching fully lit / off.
fn tag_moved(old: u32, new: u32) -> bool {
    old != new && (old.abs_diff(new) >= 1024 || new == 0 || new == 65535)
}

/// A level-drawn lamp part's glow: the matching fixture object's switch (`<Level>:<Actor>`, its own
/// `On During Day` / `SunLight Min/Max`) when the objects layer has it; else, for an actor whose
/// light HL exported switched off (`visible: false`, the proxy for `On During Day` false), the
/// default fixture window over the sun; else lit.
fn level_lamp_factor(actor: Option<f32>, night_switched: bool, sun_night: f32) -> f32 {
    match actor {
        Some(f) => f,
        None if night_switched => sun_night,
        None => 1.0,
    }
}

type LampPart<'a> = (
    Entity,
    &'a MeshMaterial3d<crate::hlmaterial::layers::LayersMaterial>,
    Option<&'a EmissiveSwitch>,
    Option<&'a crate::world::tier::LampActor>,
    Option<&'a mut bevy::mesh::MeshTag>,
);

/// Lamp parts that just got their layers material, switch or actor (see [`drive_emissive`]).
type NewLampFilter = (
    Or<(With<EmissiveSwitch>, With<crate::world::tier::LampActor>)>,
    Or<(Changed<MeshMaterial3d<crate::hlmaterial::layers::LayersMaterial>>, Added<EmissiveSwitch>, Added<crate::world::tier::LampActor>)>,
);

/// `OPENHL_LAMP_FRESH_COUNT=1`: [`drive_emissive`]'s immediate pass on any part-count change (RC34).
fn lamp_fresh_by_count() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("OPENHL_LAMP_FRESH_COUNT").is_ok_and(|v| v == "1"))
}

/// The fixtures' glow (4× a second, after [`switch`]): each lamp / candle primitive's emissive
/// follows its fixture's day/night factor through its `MeshTag` ([`off_tag`]). Only primitives whose
/// layers material is MODE_LAMP / MODE_CANDLE are tagged (the frames and the icicle mode's bounds
/// tag are left alone). The plain `StandardMaterial` path (`OPENHL_LAYERS=0`) is not switched.
pub(super) fn drive_emissive(
    time: Res<Time>,
    mut next: Local<f32>,
    mut count: Local<usize>,
    mut commands: Commands,
    dn: Option<Res<crate::daynight::DayNight>>,
    roots: Query<(&NightFixture, Option<&super::WorldObject>)>,
    mats: Res<Assets<crate::hlmaterial::layers::LayersMaterial>>,
    mut parts: Query<LampPart, Or<(With<EmissiveSwitch>, With<crate::world::tier::LampActor>)>>,
    new_parts: Query<(), NewLampFilter>,
    new_roots: Query<(), Added<NightFixture>>,
    mut last_log: Local<f32>,
) {
    if !lamp_switch_enabled() {
        return;
    }
    // RC35 (rc34-frames.md): an immediate pass only for lamp parts that just got their layers
    // material (or switch), not on every part-count change: lodpark parks / unparks change the
    // count almost every frame, and an unparked part kept its tag. `OPENHL_LAMP_FRESH_COUNT=1`:
    // the RC34 count rule (A/B).
    let fresh = if lamp_fresh_by_count() {
        let n = parts.iter().count() + roots.iter().count();
        let f = n != *count;
        *count = n;
        f
    } else {
        !new_parts.is_empty() || !new_roots.is_empty()
    };
    if time.elapsed_secs() < *next && !fresh {
        return;
    }
    *next = time.elapsed_secs() + 0.25;
    use crate::hlmaterial::layers::{MODE_CANDLE, MODE_LAMP};
    // The level's switched lights use the fixtures' default window (daynight `drive_local_lights`).
    let sun_unit = dn.as_deref().filter(|_| crate::daynight::enabled()).map_or(0.0, |d| d.sun_unit);
    let sun_night = NightFixture::from_hl(Some(&serde_json::json!({"On During Day": false}))).factor_for(sun_unit);
    let by_id: std::collections::HashMap<&str, f32> = roots.iter().filter_map(|(nf, o)| o.map(|o| (o.id.as_str(), nf.factor))).collect();
    let (mut lamps, mut off) = (0usize, 0usize);
    for (e, m, sw, actor, tag) in &mut parts {
        if !mats.get(&m.0).is_some_and(|m| matches!(m.extension.p.mode, MODE_LAMP | MODE_CANDLE)) {
            continue;
        }
        lamps += 1;
        let lit = match (sw, actor) {
            (Some(sw), _) => roots.get(sw.0).map_or(1.0, |(nf, _)| nf.factor),
            (None, Some(a)) => level_lamp_factor(by_id.get(&*a.key).copied(), a.night_switched, sun_night),
            (None, None) => 1.0,
        };
        let want = off_tag(lit);
        off += usize::from(want >= 32768);
        match tag {
            Some(mut t) => {
                if tag_moved(t.0 & 0xFFFF, want) {
                    t.0 = (t.0 & !0xFFFF) | want;
                }
            }
            None if want != 0 => {
                commands.entity(e).try_insert(bevy::mesh::MeshTag(want));
            }
            None => {}
        }
    }
    if fresh && time.elapsed_secs() - *last_log > 5.0 {
        *last_log = time.elapsed_secs();
        info!("lamp glow: {lamps} lamp / candle parts switched, {off} off (sun {sun_unit:.2})");
    }
}

/// Lights farther than this (or 3× their range) are hidden (re-checked 4× a second).
const LIGHT_CULL_M: f32 = 30.0;

/// At most this many fixture lights are real-time (clustered-light cost scales with the
/// count, not just their range — docs/design/performance.md "Objects layer, per-subsystem
/// cost": Hogsmeade's many lanterns were the standout case). Only the nearest this many
/// (of the ones already in range) stay real-time; the rest fall back to their emissive
/// material, same as a light HL authored off. HL itself doesn't run hundreds of simultaneous
/// dynamic lights either.
const MAX_VISIBLE: usize = 24;

pub(super) fn cull(
    time: Res<Time>,
    mut next: Local<f32>,
    cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>,
    mut lights: Query<(Entity, &FixtureLight, &GlobalTransform, &mut Visibility)>,
    mut nearest: Local<Vec<(f32, Entity)>>,
    // Hardware scaling (crate::hw): the tier's cap on real-time fixture lights (High = MAX_VISIBLE).
    knobs: Option<Res<crate::hw::ScalingKnobs>>,
) {
    if time.elapsed_secs() < *next {
        return;
    }
    let max_visible = knobs.as_deref().map_or(MAX_VISIBLE, |k| k.0.fixture_lights);
    *next = time.elapsed_secs() + 0.25;
    let Some(cam) = cams.iter().find(|(_, c)| c.is_active).map(|(t, _)| t.translation()) else { return };
    nearest.clear();
    for (e, fl, gt, vis) in &lights {
        let reach = LIGHT_CULL_M.max(fl.range * 3.0);
        let d2 = gt.translation().distance_squared(cam);
        if fl.factor > OFF && d2 <= reach * reach {
            nearest.push((cap_rank(d2, *vis != Visibility::Hidden), e));
        }
    }
    nearest.sort_by(|a, b| a.0.total_cmp(&b.0));
    nearest.truncate(max_visible);
    for (e, _, _, mut vis) in &mut lights {
        let want = if nearest.iter().any(|(_, n)| *n == e) { Visibility::Inherited } else { Visibility::Hidden };
        if *vis != want {
            *vis = want;
        }
    }
}

/// A real-time fixture light keeps its slot until a hidden one is this much nearer (m).
const CAP_HYSTERESIS_M: f32 = 2.0;

/// Rank of a light in range for the [`MAX_VISIBLE`] cap (squared metres, smaller first). RC22 owner
/// report "lighting is inconsistent in the castle": in halls with more fixtures than the cap (the
/// Great Hall's candles, corridor sconces) the 24th and 25th nearest lights swapped 4x a second as
/// the player walked, popping pools of light on and off. A light already on now counts
/// [`CAP_HYSTERESIS_M`] nearer.
fn cap_rank(d2: f32, on: bool) -> f32 {
    if on {
        let d = (d2.sqrt() - CAP_HYSTERESIS_M).max(0.0);
        d * d
    } else {
        d2
    }
}

pub(super) fn flicker(
    time: Res<Time>,
    settings: Res<ObjectSettings>,
    mut points: Query<(&Flicker, &FixtureLight, Option<&mut PointLight>, Option<&mut SpotLight>, &ViewVisibility)>,
) {
    let t = time.elapsed_secs() * settings.time_scale;
    for (f, fl, p, s, vv) in &mut points {
        if !vv.get() {
            continue;
        }
        let i = f.base * flicker_scale(f, t) * fl.factor;
        if let Some(mut p) = p {
            p.intensity = i;
        }
        if let Some(mut s) = s {
            s.intensity = i;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The level copy stays and lights at its authored intensity with HL's flicker and the
    /// fixture's switch; the objects duplicate goes; an objects light with no level copy (an unlit
    /// torch's lit setup) and an unowned level light are untouched.
    #[test]
    fn object_duplicate_folds_into_the_level_copy() {
        use crate::render::ppv::dnlights::LevelLightSource;
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.init_resource::<TwinRegistry>();
        app.insert_resource(super::super::ObjectSettings::from_env());
        // `switch` in the same frame (unordered) must not trip over the stripped duplicate (RC54 fix-run panic).
        app.add_systems(Update, ((pair_level_copies, drive_level_twins).chain(), switch));
        let w = app.world_mut();
        let src = "Undercroft:PointLight_Lantern3.LightComponent0";
        let level = w.spawn((LevelLightSource(src.into()), PointLight { intensity: 400.0, ..default() })).id();
        let lone = w.spawn((LevelLightSource("Undercroft:Brazier.PointLight".into()), PointLight { intensity: 900.0, ..default() })).id();
        let mut nf = NightFixture::from_hl(None);
        // `switch` recomputes the factor: an on-during-day fixture at half gate (a dimmed torch) gives 0.5.
        nf.gate = 0.5;
        let root = w.spawn(nf).id();
        let part = w.spawn(ChildOf(root)).id();
        let flick = Flicker { base: 1.0, wave1: 2.0, wave2: 1.3, min: 0.5, phase: 0.0 };
        let dup = w.spawn((ChildOf(part), ObjectLightSource(src.into()), PointLight::default(), flick, FixtureLight { range: 5.0, base: 1.0, factor: 1.0, shadows: true })).id();
        let torch = w.spawn((ChildOf(part), ObjectLightSource("Undercroft:BP_Torch_C_2.PointLight".into()), PointLight::default())).id();
        app.update();
        app.update();
        let w = app.world();
        assert!(w.get::<PointLight>(dup).is_none() && w.get::<ObjectLightSource>(dup).is_none(), "the objects duplicate is no light any more");
        assert!(w.get_entity(torch).is_ok(), "an objects light without a level copy stays");
        let tw = w.get::<LevelTwin>(level).expect("the level copy carries the twin");
        assert_eq!((tw.root, tw.base), (Some(root), 400.0));
        let i = w.get::<PointLight>(level).unwrap().intensity;
        // Flicker on by default (`OPENHL_TWIN_FLICKER=0` = steady): 400 lm x the switch 0.5.
        let want = if twin_flicker() { 100.0..=200.0 } else { 199.99..=200.01 };
        assert!(want.contains(&i), "400 lm x switch 0.5, got {i}");
        assert!(w.get::<LevelTwin>(lone).is_none());
        assert_eq!(w.get::<PointLight>(lone).unwrap().intensity, 900.0);
    }

    #[test]
    fn capped_lights_keep_their_slot_within_the_hysteresis() {
        // On at 11 m vs off at 10 m: the lit one stays first.
        assert!(cap_rank(11.0 * 11.0, true) < cap_rank(10.0 * 10.0, false));
        // Off at 8 m beats on at 11 m.
        assert!(cap_rank(8.0 * 8.0, false) < cap_rank(11.0 * 11.0, true));
        assert_eq!(cap_rank(1.0, true), 0.0);
    }

    #[test]
    fn lanterns_follow_the_sun() {
        let hl = serde_json::json!({"On During Day": false, "SunLight Min/Max": {"X": 0.25, "Y": 1.0}});
        let n = NightFixture::from_hl(Some(&hl));
        assert_eq!(n.factor_for(1.0), 0.0); // full day
        assert!(n.factor_for(0.312) > 0.95); // sun on the horizon
        assert_eq!(n.factor_for(0.0), 1.0); // night
        let candle = NightFixture::from_hl(Some(&serde_json::json!({"On During Day": true})));
        assert_eq!(candle.factor_for(1.0), 1.0);
        assert!(!candle.static_only_shadows);
        let post = NightFixture::from_hl(Some(&serde_json::json!({"Static Only Shadows": true})));
        assert!(post.static_only_shadows);
    }

    #[test]
    fn off_tag_encodes_the_switch() {
        assert_eq!(off_tag(1.0), 0); // lit = untagged
        assert_eq!(off_tag(0.0), 65535);
        assert_eq!(off_tag(0.5), 32768);
        assert_eq!(off_tag(2.0), 0);
        assert_eq!(off_tag(-1.0), 65535);
        // 1/64 steps, but always reach the ends.
        assert!(!tag_moved(1000, 1500));
        assert!(tag_moved(1000, 3000));
        assert!(tag_moved(500, 0));
        assert!(tag_moved(65000, 65535));
        assert!(!tag_moved(0, 0));
    }

    #[test]
    fn level_lamps_take_the_fixture_switch() {
        // The fixture object's own factor wins (its On During Day / SunLight Min/Max).
        assert_eq!(level_lamp_factor(Some(0.3), false, 1.0), 0.3);
        assert_eq!(level_lamp_factor(Some(1.0), true, 0.0), 1.0);
        // No object: HL's hidden (night-only) light → the night window; else lit (RC33).
        assert_eq!(level_lamp_factor(None, true, 0.0), 0.0);
        assert_eq!(level_lamp_factor(None, false, 0.0), 1.0);
    }

    #[test]
    fn light_systems_initialise_in_world() {
        let mut world = World::new();
        IntoSystem::into_system(switch).initialize(&mut world);
        IntoSystem::into_system(drive_emissive).initialize(&mut world);
        IntoSystem::into_system(pair_level_copies).initialize(&mut world);
        IntoSystem::into_system(drive_level_twins).initialize(&mut world);
    }

    /// Noon: a lamp post's glass (`On During Day` false) goes dark, a candle (`On During Day` true)
    /// and a lamp of an unswitched actor stay lit, a level lamp of a hidden-light actor without
    /// object follows the night window; at midnight all are lit again.
    #[test]
    fn lamp_glow_follows_the_fixture() {
        use crate::hlmaterial::layers::{LayersExt, LayersMaterial, LayersParams, MODE_CANDLE, MODE_LAMP};
        use crate::world::tier::LampActor;
        use bevy::mesh::MeshTag;
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()));
        app.init_asset::<LayersMaterial>();
        let mk = |app: &mut App, mode: u32| {
            let m = LayersMaterial { base: StandardMaterial::default(), extension: LayersExt::new(LayersParams { mode, ..default() }) };
            app.world_mut().resource_mut::<Assets<LayersMaterial>>().add(m)
        };
        let (lamp, candle, other) = (mk(&mut app, MODE_LAMP), mk(&mut app, MODE_CANDLE), mk(&mut app, 1));
        let mut dn = crate::daynight::DayNight::default();
        dn.sun_unit = 1.0;
        app.insert_resource(dn);
        app.add_systems(Update, (switch, drive_emissive).chain());
        let post_hl = serde_json::json!({"On During Day": false, "SunLight Min/Max": {"X": 0.25, "Y": 1.0}});
        let w = app.world_mut();
        let obj = |id: &str| super::super::WorldObject { id: id.into(), class: "BP".into(), family: "light".into(), layer: 0 };
        let post = w.spawn((NightFixture::from_hl(Some(&post_hl)), obj("L:Post"))).id();
        let cand = w.spawn((NightFixture::from_hl(Some(&serde_json::json!({"On During Day": true}))), obj("L:Candle"))).id();
        let glass = w.spawn((MeshMaterial3d(lamp.clone()), EmissiveSwitch(post))).id();
        let frame = w.spawn((MeshMaterial3d(other), EmissiveSwitch(post))).id();
        let wick = w.spawn((MeshMaterial3d(candle.clone()), EmissiveSwitch(cand))).id();
        let level_post = w.spawn((MeshMaterial3d(lamp.clone()), LampActor { key: "L:Post".into(), night_switched: false })).id();
        let level_hidden = w.spawn((MeshMaterial3d(lamp.clone()), LampActor { key: "L:Gone".into(), night_switched: true })).id();
        let level_plain = w.spawn((MeshMaterial3d(lamp), LampActor { key: "L:Gone2".into(), night_switched: false })).id();
        app.update();
        app.update();
        let tag = |app: &App, e: Entity| app.world().get::<MeshTag>(e).map_or(0, |t| t.0 & 0xFFFF);
        if !lamp_switch_enabled() {
            return; // OPENHL_LAMP_SWITCH=0 in the test env: nothing is tagged (RC33).
        }
        assert_eq!(tag(&app, glass), 65535);
        assert!(app.world().get::<MeshTag>(frame).is_none(), "frames are not tagged");
        assert_eq!(tag(&app, wick), 0);
        assert_eq!(tag(&app, level_post), 65535);
        assert_eq!(tag(&app, level_hidden), 65535);
        assert_eq!(tag(&app, level_plain), 0);
        let _ = cand;
        // Midnight (the 4 Hz gates are bypassed by a fresh lamp part and fixture).
        app.world_mut().resource_mut::<crate::daynight::DayNight>().sun_unit = 0.0;
        let candle2 = mk(&mut app, MODE_CANDLE);
        app.world_mut().spawn(NightFixture::from_hl(None));
        app.world_mut().spawn((MeshMaterial3d(candle2), EmissiveSwitch(post)));
        app.update();
        app.update();
        assert_eq!(tag(&app, glass), 0);
        assert_eq!(tag(&app, level_post), 0);
        assert_eq!(tag(&app, level_hidden), 0);
    }
}
