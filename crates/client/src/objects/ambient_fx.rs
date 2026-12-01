//! Ambient Niagara effects of the living world (docs/design/ambient-life.md): the Great Hall's
//! floating candles, cauldron and teakettle steam, chimney smoke, fountains, moth swarms, leaf
//! flurries, origami birds, the Owlery's atmosphere, bath bubbles, trophy twinkles... HL places
//! them as `NiagaraComponent`s on world actors (the objects layer's `vfx` family). The objects
//! layer's own small particle system only draws fire and candle flames; these run through the
//! spell-VFX agent's HL Niagara runtime (`crate::spellvfx`, HL's compiled emitter scripts), loaded
//! with the spell library ([`AMBIENT_SYSTEMS`] via `spellvfx::EXTRA_SYSTEMS`).
//!
//! Each effect is seeded by its position (the same spawn pattern on every client), plays while
//! the camera is within [`PLAY_M`] and stops beyond [`STOP_M`]; while it plays, a CPU flame
//! emitter the objects layer gave the same part is hidden (floating candles).

use bevy::prelude::*;

use super::vfx::VfxEmitter;

/// Play within this of the camera; stop beyond `STOP_M`.
const PLAY_M: f32 = 40.0;
const STOP_M: f32 = 52.0;
/// At most this many ambient effects at once (the nearest).
const MAX_PLAYING: usize = 24;

/// HL's looping ambient Niagara systems found on world objects (system name, package path).
pub const AMBIENT_SYSTEMS: &[(&str, &str)] = &[
    ("VFX_NS_FloatingCandles_Cheap", "/Game/VFX/Niagara/Basic/Candle/VFX_NS_FloatingCandles_Cheap"),
    ("VFX_NS_FloatingCandles_Cheap_DeathDay", "/Game/VFX/World_Events/Announce/DeathDay/VFX_NS_FloatingCandles_Cheap_DeathDay"),
    ("VFX_NS_FloatingCandles_Cheap_DeathDay_Chandelier", "/Game/VFX/World_Events/Announce/DeathDay/VFX_NS_FloatingCandles_Cheap_DeathDay_Chandelier"),
    ("VFX_NS_FloatingCandles_Cheap_DeathDay_Cluster", "/Game/VFX/World_Events/Announce/DeathDay/VFX_NS_FloatingCandles_Cheap_DeathDay_Cluster"),
    ("VFX_NS_CauldronSteam_FakeLit", "/Game/VFX/Niagara/Basic/Steam/VFX_NS_CauldronSteam_FakeLit"),
    ("VFX_NS_CauldronSteam_LG", "/Game/VFX/Niagara/Basic/Steam/VFX_NS_CauldronSteam_LG"),
    ("VFX_NS_CauldronSteam_SM", "/Game/VFX/Niagara/Basic/Steam/VFX_NS_CauldronSteam_SM"),
    ("VFX_NS_HM_Teakettle_Steam_MED", "/Game/VFX/Kits/Hogsmeade/VFX_NS_HM_Teakettle_Steam_MED"),
    ("VFX_NS_Steam_GoblinPipes", "/Game/VFX/Niagara/Basic/Steam/VFX_NS_Steam_GoblinPipes"),
    ("VFX_NS_ChimneySmoke", "/Game/VFX/Niagara/AmbientFX/Outdoor/VFX_NS_ChimneySmoke"),
    ("VFX_NS_ChimneySmoke_MultiColorGray_LG", "/Game/VFX/Kits/Hogsmeade/VFX_NS_ChimneySmoke_MultiColorGray_LG"),
    ("VFX_NS_CrystalBallSwirls", "/Game/VFX/Items/CrystalBall/VFX_NS_CrystalBallSwirls"),
    ("VFX_NS_CrystalBallSwirls_Student", "/Game/VFX/Items/CrystalBall/VFX_NS_CrystalBallSwirls_Student"),
    ("VFX_NS_CT_FountainBaseRipples", "/Game/VFX/Particles/Impacts/VFX_NS_CT_FountainBaseRipples"),
    ("VFX_NS_CT_FountainDropsTop", "/Game/VFX/Particles/Impacts/VFX_NS_CT_FountainDropsTop"),
    ("VFX_NS_CT_FountainSplash", "/Game/VFX/Particles/Impacts/VFX_NS_CT_FountainSplash"),
    ("VFX_NS_CT_FountainSpout", "/Game/VFX/Particles/Impacts/VFX_NS_CT_FountainSpout"),
    ("VFX_NS_CT_FountainStreamTop", "/Game/VFX/Particles/Impacts/VFX_NS_CT_FountainStreamTop"),
    ("VFX_NS_CT_FountainTopper", "/Game/VFX/Particles/Impacts/VFX_NS_CT_FountainTopper"),
    ("VFX_NS_DustDebrisVolume01", "/Game/VFX/Niagara/Basic/Dust/VFX_NS_DustDebrisVolume01"),
    ("VFX_NS_HeadmasterStairsLoop", "/Game/VFX/Levels/Hogwarts/VFX_NS_HeadmasterStairsLoop"),
    ("VFX_NS_HW_DirigiblePlums_Purple", "/Game/VFX/Levels/Hogwarts/VFX_NS_HW_DirigiblePlums_Purple"),
    ("VFX_NS_HW_Origami_BirdFlock", "/Game/VFX/Niagara/AmbientFX/SwarmingEffects/VFX_NS_HW_Origami_BirdFlock"),
    ("VFX_NS_HW_Owlery_AmbientAtmosphere", "/Game/VFX/Levels/Hogwarts/VFX_NS_HW_Owlery_AmbientAtmosphere"),
    ("VFX_NS_IncenseSmokeHeavy_Potion_Linger_02", "/Game/VFX/Niagara/AmbientFX/VFX_NS_IncenseSmokeHeavy_Potion_Linger_02"),
    ("VFX_NS_IncenseSmokeHeavy_Potion_Rising_02", "/Game/VFX/Niagara/AmbientFX/VFX_NS_IncenseSmokeHeavy_Potion_Rising_02"),
    ("VFX_NS_LeafFlurry_LG", "/Game/VFX/Niagara/AmbientFX/Outdoor/VFX_NS_LeafFlurry_LG"),
    ("VFX_NS_LeafFlurry_SM", "/Game/VFX/Niagara/AmbientFX/Outdoor/VFX_NS_LeafFlurry_SM"),
    // Polish lead (gathering/living.rs): the firefly swarm over every Lacewing Flies node.
    ("VFX_NS_Lacewing_Fireflies_Forage", "/Game/VFX/Niagara/AmbientFX/SwarmingEffects/VFX_NS_Lacewing_Fireflies_Forage"),
    // ... and its one-shot `Collect` component (BP_LacewingFly_C), played when the flies are caught.
    ("VFX_NS_Lacewing_Fireflies_Collect", "/Game/VFX/Niagara/AmbientFX/SwarmingEffects/VFX_NS_Lacewing_Fireflies_Collect"),
    ("VFX_NS_MothGroup", "/Game/VFX/Niagara/AmbientFX/Outdoor/VFX_NS_MothGroup"),
    ("VFX_NS_TopiaryMorph", "/Game/VFX/Niagara/AmbientFX/VFX_NS_TopiaryMorph"),
    ("VFX_NS_TrophyTwinkles", "/Game/VFX/Particles/Ambient/Indoor/VFX_NS_TrophyTwinkles"),
    ("VFX_NS_BubblesStream01", "/Game/VFX/Niagara/Basic/Bubbles/VFX_NS_BubblesStream01"),
    ("VFX_NS_HospitalBathBubbles_Stream01", "/Game/VFX/World_Events/Water/VFX_NS_HospitalBathBubbles_Stream01"),
    ("VFX_NS_HospitalBathBubbles_Stream02", "/Game/VFX/World_Events/Water/VFX_NS_HospitalBathBubbles_Stream02"),
    ("VFX_NS_HospitalBathtub_Foam01", "/Game/VFX/Niagara/Basic/Water/VFX_NS_HospitalBathtub_Foam01"),
    ("VFX_NS_HospitalBathtub_Foam02", "/Game/VFX/Niagara/Basic/Water/VFX_NS_HospitalBathtub_Foam02"),
    ("VFX_NS_WaterDripsSystem01", "/Game/VFX/Niagara/Basic/Splash/VFX_NS_WaterDripsSystem01"),
    ("VFX_NS_WaterStreamDownward01", "/Game/VFX/World_Events/Water/VFX_NS_WaterStreamDownward01"),
    ("VFX_NS_WaterStreamDownward02", "/Game/VFX/World_Events/Water/VFX_NS_WaterStreamDownward02"),
    // Castle magic (docs/design/castle-magic.md): the generic ghost body vapor (`magic::ghost_vapor`).
    ("VFX_NS_Ghost_BodyVapor", "/Game/VFX/Niagara/Basic/Ghost/VFX_NS_Ghost_BodyVapor"),
];

/// HL's placed fire systems (rc93: every `fire` family Niagara system the objects export places in
/// the castle, Hogsmeade, the camps and the dungeons). They play through HL's own Niagara runtime
/// like [`AMBIENT_SYSTEMS`], drawing the emitters the objects layer has no port for (the panning
/// flame-ring meshes, the scrolling `FlameModUV` flames, capsule-spark embers, the oil torch's
/// lit flame, the Floo embers) with their masters' graph ports; the objects layer keeps its CPU
/// flipbook for any emitter that doesn't draw here ([`FireHealth`]).
const FIRE_SYSTEMS: &[(&str, &str)] = &[
    ("VFX_NS_Fire_Uni_Brazier_Med", "/Game/VFX/Niagara/Basic/Fire/TorchFires/VFX_NS_Fire_Uni_Brazier_Med"),
    ("VFX_NS_Floo_Bowl_Flames_V2", "/Game/VFX/Particles/Magic/FlooPowder/VFX_NS_Floo_Bowl_Flames_V2"),
    ("VFX_NS_Fire_Torch_Med", "/Game/VFX/Niagara/Basic/Fire/VFX_NS_Fire_Torch_Med"),
    ("VFX_NS_Fire_Uni_Bowl_Sm", "/Game/VFX/Niagara/Basic/Fire/TorchFires/VFX_NS_Fire_Uni_Bowl_Sm"),
    ("VFX_NS_Fire_Uni_Campfire_Low", "/Game/VFX/Niagara/Basic/Fire/TorchFires/VFX_NS_Fire_Uni_Campfire_Low"),
    ("VFX_NS_Fire_Torch_DragBraz", "/Game/VFX/Niagara/Basic/Fire/VFX_NS_Fire_Torch_DragBraz"),
    ("VFX_NS_AncMag_Fire_Brazier_Med", "/Game/VFX/Niagara/AncientMagic/Fire/VFX_NS_AncMag_Fire_Brazier_Med"),
    ("VFX_NS_AncMag_Fire_Torch_Med", "/Game/VFX/Niagara/AncientMagic/Fire/VFX_NS_AncMag_Fire_Torch_Med"),
    ("VFX_NS_HW_FirePLace_Slytherin_Stove", "/Game/VFX/Levels/Hogwarts/VFX_NS_HW_FirePLace_Slytherin_Stove"),
    ("VFX_NS_Fire_Brazier_Med_Dynamic", "/Game/VFX/Niagara/Basic/Fire/VFX_NS_Fire_Brazier_Med_Dynamic"),
    ("VFX_NS_FirePLace_Small_Stove", "/Game/VFX/Particles/Ambient/Fire/FirePlace/FirePlace_Small/VFX_NS_FirePLace_Small_Stove"),
    ("VFX_NS_Fire_Uni_Brazier_Lrg", "/Game/VFX/Niagara/Basic/Fire/TorchFires/VFX_NS_Fire_Uni_Brazier_Lrg"),
    ("VFX_NS_Fire_Brazier_Med", "/Game/VFX/Niagara/Basic/Fire/VFX_NS_Fire_Brazier_Med"),
    ("VFX_NS_Fire_Uni_Fireplace_Med", "/Game/VFX/Niagara/Basic/Fire/TorchFires/VFX_NS_Fire_Uni_Fireplace_Med"),
    ("VFX_NS_Fireplace_Med_A", "/Game/VFX/Niagara/Basic/Fire/VFX_NS_Fireplace_Med_A"),
    ("VFX_NS_Fire_Uni_Teepee_Sm", "/Game/VFX/Niagara/Basic/Fire/TorchFires/VFX_NS_Fire_Uni_Teepee_Sm"),
    ("VFX_NS_Fire_Torch_Adjustable2", "/Game/VFX/Niagara/Basic/Fire/VFX_NS_Fire_Torch_Adjustable2"),
    ("VFX_NS_WendelinFire", "/Game/VFX/Niagara/AmbientFX/VFX_NS_WendelinFire"),
    ("VFX_NS_FirePLace_Small", "/Game/VFX/Particles/Ambient/Fire/FirePlace/FirePlace_Small/VFX_NS_FirePLace_Small"),
    ("VFX_NS_Fireplace_Wide", "/Game/VFX/Niagara/Basic/Fire/VFX_NS_Fireplace_Wide"),
    ("VFX_NS_Fire_Brazier_XXL", "/Game/VFX/Niagara/Basic/Fire/VFX_NS_Fire_Brazier_XXL"),
    ("VFX_NS_Fire_Uni_Log_Sm", "/Game/VFX/Niagara/Basic/Fire/TorchFires/VFX_NS_Fire_Uni_Log_Sm"),
    ("VFX_NS_FirePlace_Lrg", "/Game/VFX/Niagara/Basic/Fire/VFX_NS_FirePlace_Lrg"),
    ("VFX_NS_Floo_Fireplace_Flames_V2", "/Game/VFX/Particles/Magic/FlooPowder/VFX_NS_Floo_Fireplace_Flames_V2"),
    ("VFX_NS_Fire_Uni_Bowl_Med", "/Game/VFX/Niagara/Basic/Fire/TorchFires/VFX_NS_Fire_Uni_Bowl_Med"),
    ("VFX_NS_Fire_Uni_Teepee_L", "/Game/VFX/Niagara/Basic/Fire/TorchFires/VFX_NS_Fire_Uni_Teepee_L"),
];

/// `OPENHL_VFX_HL_FIRE=0`: placed fires are drawn by the objects layer's CPU flipbooks only (rc92;
/// no flame-ring meshes, scrolling flames, real embers or oil-torch flames).
pub fn hl_fire_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_VFX_HL_FIRE").is_ok_and(|v| v.trim() == "0"))
}

/// [`FIRE_SYSTEMS`] (none with [`hl_fire_enabled`] off).
pub fn fire_systems() -> impl Iterator<Item = (&'static str, &'static str)> {
    FIRE_SYSTEMS.iter().copied().filter(|_| hl_fire_enabled())
}

/// The package path of `system` (by name) if it is one of [`AMBIENT_SYSTEMS`] or [`fire_systems`].
pub fn ambient_path(system: &str) -> Option<&'static str> {
    AMBIENT_SYSTEMS.iter().copied().chain(fire_systems()).find(|(n, _)| *n == system).map(|(_, p)| p)
}

/// How long a fire plays before its emitters are checked ([`FireHealth`]).
const HEALTH_AFTER_S: f32 = 1.5;

/// Per (fire system path, `e:<HL emitter base name>` / `m:<material name>`): whether HL's own script
/// drew in our runtime after [`HEALTH_AFTER_S`]: live particles, or for HL's "spriteless" flames
/// (`SourceMode = Emitter`, the wall torch / Floo bowl / Ancient Magic flame) a real emitter
/// `SpriteSize`. Anything that doesn't keeps its objects-layer CPU flipbook.
#[derive(Default)]
pub struct FireHealth(pub std::collections::HashMap<(String, String), bool>);

impl FireHealth {
    fn get(&self, path: &str, key: &str) -> Option<bool> {
        self.0.get(&(path.to_owned(), key.to_owned())).copied()
    }
    /// Records one runtime emitter (a material counts as drawing if any emitter with it draws).
    fn record(&mut self, path: &str, emitter: &str, materials: &[String], ok: bool) {
        self.0.entry((path.to_owned(), format!("e:{}", super::vfx::emitter_base(emitter)))).or_insert(ok);
        for m in materials {
            *self.0.entry((path.to_owned(), format!("m:{}", super::vfx::material_base(m)))).or_insert(false) |= ok;
        }
    }
    /// Known for `path`, and none of its emitters draws.
    fn none_draws(&self, path: &str) -> bool {
        let mut it = self.0.iter().filter(|((p, k), _)| p == path && k.starts_with("e:")).peekable();
        it.peek().is_some() && it.all(|(_, ok)| !ok)
    }
    /// Whether layer `k` of `fl` draws in the runtime (by its emitter, else its material).
    fn layer(&self, path: &str, fl: &super::vfx::FireLayers, k: usize) -> Option<bool> {
        let by_emitter = fl.emitters.get(k).cloned().flatten().and_then(|e| self.get(path, &format!("e:{}", super::vfx::emitter_base(&e))));
        by_emitter.or_else(|| fl.materials.get(k).cloned().flatten().and_then(|m| self.get(path, &format!("m:{}", super::vfx::material_base(&m)))))
    }
}

/// The CPU emitter to leave beside HL's runtime: `full`'s layers at `keep` (`None`: nothing left).
fn kept_layers(full: &VfxEmitter, keep: &[usize]) -> Option<VfxEmitter> {
    let layers: Vec<_> = keep.iter().filter_map(|&k| full.layers.get(k).cloned()).collect();
    (!layers.is_empty()).then(|| VfxEmitter { family: full.family.clone(), layers, seed: full.seed })
}

/// The CPU layers to keep beside HL's runtime: those whose HL emitter is not known to draw there
/// (`health(k)`: layer `k` draws in the runtime; `None` = unknown, kept only when `keep_unknown`).
pub fn cpu_layers_to_keep(n: usize, health: impl Fn(usize) -> Option<bool>, keep_unknown: bool) -> Vec<usize> {
    (0..n)
        .filter(|&k| match health(k) {
            Some(ok) => !ok,
            None => keep_unknown,
        })
        .collect()
}

/// On an object part that hosts an ambient HL Niagara system.
#[derive(Component)]
pub struct AmbientNiagara {
    pub path: &'static str,
    /// The live effect entities (empty = not playing).
    effects: Vec<Entity>,
    /// The spell library had nothing for it (failed to load): leave the objects layer's emitter.
    unavailable: bool,
    /// When it started playing (s), for the fire emitter check ([`FireHealth`]).
    started: f32,
    /// The fire emitter check ran for this play.
    checked: bool,
    /// Which CPU layers of the parked emitter are up beside the runtime (fires).
    cpu_shown: Option<Vec<usize>>,
}

impl AmbientNiagara {
    pub fn new(path: &'static str) -> Self {
        Self { path, effects: vec![], unavailable: false, started: 0.0, checked: false, cpu_shown: None }
    }
}

/// A CPU emitter of the objects layer hidden while HL's own system plays on its part.
#[derive(Component)]
pub struct ParkedEmitter(VfxEmitter);

/// Starts / stops the ambient effects by distance (twice a second) and keeps playing ones alive.
pub(super) fn drive(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    lib: Option<Res<crate::spellvfx::Library>>,
    cams: Query<(&GlobalTransform, &Camera), With<Camera3d>>,
    mut hosts: Query<(Entity, &GlobalTransform, &mut AmbientNiagara, Option<&VfxEmitter>, Option<&ParkedEmitter>, Option<&super::vfx::FireLayers>)>,
    mut effects: Query<&mut crate::spellvfx::Effect>,
    mut logged: Local<u32>,
    mut disabled: Local<Option<bool>>,
    mut health: Local<FireHealth>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 0.5;
    if *disabled.get_or_insert_with(|| std::env::var("OPENHL_AMBIENT_FX").is_ok_and(|v| v == "0")) {
        return; // A/B: `OPENHL_AMBIENT_FX=0`
    }
    let Some(lib) = lib.filter(|l| l.ready()) else { return };
    let Some(cam) = cams.iter().find(|(_, c)| c.is_active).map(|(t, _)| t.translation()) else { return };
    let mut near: Vec<(f32, Entity)> = hosts.iter().filter(|h| !h.2.unavailable).map(|(e, gt, ..)| (gt.translation().distance(cam), e)).filter(|(d, _)| *d < PLAY_M).collect();
    near.sort_by(|a, b| a.0.total_cmp(&b.0));
    near.truncate(MAX_PLAYING);
    for (e, gt, mut host, cpu, parked, fire) in &mut hosts {
        let d = gt.translation().distance(cam);
        let playing = !host.effects.is_empty();
        // A fire that has played long enough: learn which of its HL emitters draw here and hand
        // the rest back to the objects layer.
        // (Not while HL's scalability culls it: a culled effect simulates nothing.)
        let culled = host.effects.iter().any(|fx| effects.get(*fx).is_ok_and(|f| f.culled));
        if culled && !host.checked {
            host.started = now;
        }
        if playing && !host.checked && !culled && now - host.started >= HEALTH_AFTER_S && fire.is_some() {
            host.checked = true;
            for fx in &host.effects {
                let Ok(f) = effects.get(*fx) else { continue };
                for (k, em) in f.sys.compiled.emitters.iter().enumerate() {
                    if em.emitter.renderers.is_empty() {
                        continue;
                    }
                    let mats: Vec<String> = em.emitter.renderers.iter().filter_map(|r| r.material.clone()).collect();
                    // HL's "spriteless" flames (`SourceMode = Emitter`) draw one sprite from the
                    // emitter's own parameters, not particles: they draw when that size is real.
                    let ok = if em.emitter.renderers.iter().any(|r| r.source_emitter) {
                        let size = f.view.system_float(&f.sys.compiled, &format!("{}.SpriteSize", em.emitter.name));
                        f.view.system.count > 0 && size.is_none_or(|cols| cols.iter().all(|c| c.first().is_some_and(|v| v.is_finite() && v.abs() > 0.1)))
                    } else {
                        f.view.count(k) > 0
                    };
                    health.record(host.path, &em.emitter.name, &mats, ok);
                }
            }
            if let (Some(_), Some(ParkedEmitter(full))) = (fire, parked)
                && health.none_draws(host.path)
            {
                // Nothing of it draws in our runtime: the objects layer keeps the whole fire.
                for fx in host.effects.drain(..) {
                    commands.entity(fx).try_insert(crate::spellvfx::StopEffect);
                }
                commands.entity(e).insert(full.clone()).remove::<ParkedEmitter>();
                host.unavailable = true;
                if *logged < 40 {
                    *logged += 1;
                    info!("ambient fx: {}: no emitter draws in our runtime; the objects layer keeps it", host.path.rsplit('/').next().unwrap_or(""));
                }
                continue;
            }
        }
        // The CPU layers beside the runtime: all while HL's scalability culls the effect (the
        // objects layer is the far stand-in), else those of emitters not known to draw there
        // (an exported emitter with no runtime counterpart keeps its layer once checked).
        if playing
            && let (Some(fl), Some(ParkedEmitter(full))) = (fire, parked)
        {
            let want: Vec<usize> = if culled { (0..full.layers.len()).collect() } else { cpu_layers_to_keep(full.layers.len(), |k| health.layer(host.path, fl, k), host.checked) };
            if host.cpu_shown.as_ref() != Some(&want) {
                match kept_layers(full, &want) {
                    Some(v) => {
                        commands.entity(e).insert(v);
                    }
                    None => {
                        commands.entity(e).remove::<VfxEmitter>();
                    }
                }
                host.cpu_shown = Some(want);
            }
        }
        if playing && (d > STOP_M || (!near.iter().any(|n| n.1 == e) && d > PLAY_M)) {
            for fx in host.effects.drain(..) {
                if let Ok(mut f) = effects.get_mut(fx) {
                    f.max_age = 0.0; // finishes what is alive, then the library despawns it
                }
                commands.entity(fx).try_insert(crate::spellvfx::StopEffect);
            }
            // Give the part its CPU emitter back.
            if let Some(ParkedEmitter(v)) = parked {
                commands.entity(e).insert(v.clone()).remove::<ParkedEmitter>();
            }
            host.cpu_shown = None;
            continue;
        }
        if playing {
            // Effects that follow a part live for `max_age` (60 s): ambient ones live as long as
            // they play.
            for fx in &host.effects {
                if let Ok(mut f) = effects.get_mut(*fx)
                    && f.max_age < 1e6
                {
                    f.max_age = f32::INFINITY;
                }
            }
            continue;
        }
        if !near.iter().any(|n| n.1 == e) {
            continue;
        }
        if fire.is_some() && health.none_draws(host.path) {
            host.unavailable = true;
            continue;
        }
        let dir = gt.rotation() * Vec3::X;
        // A placed fire carries its component's scale (HL's `Engine.Owner.Scale`: the oil torches
        // are placed at 1.3, some hearth fires at 0.5-0.7).
        let played = if fire.is_some() {
            crate::spellvfx::play_system_scaled(&mut commands, &lib, host.path, gt.translation(), dir, Some(e), gt.scale().abs().max_element().clamp(0.05, 20.0))
        } else {
            crate::spellvfx::play_system(&mut commands, &lib, host.path, gt.translation(), dir, Some(e))
        };
        if !played.visual() {
            host.unavailable = true;
            if *logged < 40 {
                *logged += 1;
                warn!("ambient fx: {} has no HL Niagara system loaded; the objects layer's emitter stays", host.path.rsplit('/').next().unwrap_or(""));
            }
            continue;
        }
        if *logged < 40 {
            *logged += 1;
            info!("ambient fx: {} playing at ({:.1}, {:.1}, {:.1}), {:.0} m away", host.path.rsplit('/').next().unwrap_or(""), gt.translation().x, gt.translation().y, gt.translation().z, d);
        }
        host.effects = played.effects;
        host.started = now;
        host.checked = false;
        // The part's full CPU emitter (an earlier play may have left only some layers up).
        let full = parked.map(|p| &p.0).or(cpu);
        if let Some(v) = full {
            let v = v.clone();
            // A fire keeps the CPU layers of emitters known not to draw in our runtime.
            let keep = fire.map(|fl| cpu_layers_to_keep(v.layers.len(), |k| health.layer(host.path, fl, k), false)).unwrap_or_default();
            host.cpu_shown = Some(keep.clone());
            match kept_layers(&v, &keep) {
                Some(k) => {
                    commands.entity(e).insert((ParkedEmitter(v), k));
                }
                None => {
                    commands.entity(e).insert(ParkedEmitter(v)).remove::<VfxEmitter>();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// rc93: a fire's CPU layers stay only for HL emitters that don't draw in our runtime (the wall
    /// torch's `Flame_Spriteless`); unknown ones park on play and come back if the check says so.
    #[test]
    fn fire_keeps_cpu_layers_only_for_emitters_hl_cannot_draw_here() {
        let s = |v: &str| Some(v.to_owned());
        let fl = super::super::vfx::FireLayers {
            emitters: vec![s("VFX_NE_Flame_Spriteless_2"), s("VFX_NE_MagTrig_EmberSpark001_1"), s("NiagaraEmitter")],
            materials: vec![s("VFX_MI_AncMag_BrazierFire_01"), None, s("VFX_MI_Fire_Torch_Med_Lick02")],
        };
        let mut h = FireHealth::default();
        let p = "/Game/VFX/Particles/Magic/FlooPowder/VFX_NS_Floo_Bowl_Flames_V2";
        assert_eq!(cpu_layers_to_keep(3, |k| h.layer(p, &fl, k), false), Vec::<usize>::new(), "unknown: parked");
        assert_eq!(cpu_layers_to_keep(3, |k| h.layer(p, &fl, k), true), vec![0, 1, 2]);
        h.record(p, "VFX_NE_Flame_Spriteless", &["/Game/VFX/X/VFX_MI_AncMag_BrazierFire_01.VFX_MI_AncMag_BrazierFire_01".to_owned()], false);
        h.record(p, "VFX_NE_MagTrig_EmberSpark001", &[], true);
        // The export's generic `NiagaraEmitter` is found by its material.
        h.record(p, "VFX_NE_Fire_Torch_FlameSmall", &["VFX_MI_Fire_Torch_Med_Lick02".to_owned()], true);
        assert_eq!(cpu_layers_to_keep(3, |k| h.layer(p, &fl, k), true), vec![0], "the flame stays CPU, the embers and lick are HL's");
        assert!(!h.none_draws(p));
        let torch = "/Game/VFX/Niagara/Basic/Fire/VFX_NS_Fire_Torch_Med";
        assert!(!h.none_draws(torch), "unknown is not 'none'");
        h.record(torch, "VFX_NE_Flame_Spriteless", &[], false);
        assert!(h.none_draws(torch));
        let full = VfxEmitter { family: "fire".into(), layers: vec![], seed: 0.0 };
        assert!(kept_layers(&full, &[0]).is_none());
    }

    #[test]
    fn fires_play_through_hl_niagara_unless_escaped() {
        if hl_fire_enabled() {
            assert_eq!(ambient_path("VFX_NS_Fire_Uni_Brazier_Med"), Some("/Game/VFX/Niagara/Basic/Fire/TorchFires/VFX_NS_Fire_Uni_Brazier_Med"));
            assert!(ambient_path("VFX_NS_Fire_Torch_Adjustable2").is_some(), "the oil torch");
        }
        assert!(ambient_path("VFX_NS_FloatingCandles_Cheap").is_some());
        assert_eq!(super::super::vfx::emitter_base("VFX_NE_Flame_Spriteless001_1"), "vfx_ne_flame_spriteless001");
        assert_eq!(super::super::vfx::emitter_base("VFX_NE_SimpleMesh"), "vfx_ne_simplemesh");
    }

    #[test]
    fn drive_initialises() {
        let mut w = World::new();
        let mut s = IntoSystem::into_system(drive);
        s.initialize(&mut w);
    }
}
