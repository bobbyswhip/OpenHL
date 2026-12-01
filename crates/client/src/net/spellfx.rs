//! M6 spell visuals (windowed): projectile heads with a trail and light, impact
//! bursts, the Protego bubble and Incendio's flames. Built from Bevy meshes with
//! bright emissive materials (bloom does the glow) plus the objects module's
//! particle emitters (`objects::vfx`) where the world is loaded.

// Bevy systems take their queries as parameters.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use std::collections::HashMap;

use bevy::{light::NotShadowCaster, prelude::*};
use shared::combat::{FxKind, Spell};

use crate::objects::vfx::{LayerKind, LayerSpec, MatSpec, ParticleParams, VfxEmitter};

/// HL-ish colour of each spell (linear RGB, unit brightness).
pub fn spell_color(spell: Spell) -> Vec3 {
    match spell {
        Spell::BasicCast => Vec3::new(1.0, 0.85, 0.55),
        Spell::Stupefy => Vec3::new(1.0, 0.12, 0.08),
        Spell::Expelliarmus => Vec3::new(1.0, 0.3, 0.1),
        Spell::Levioso => Vec3::new(0.75, 0.35, 1.0),
        Spell::Accio => Vec3::new(0.6, 0.3, 1.0),
        Spell::Depulso => Vec3::new(0.45, 0.4, 1.0),
        Spell::Incendio => Vec3::new(1.0, 0.45, 0.08),
        Spell::Confringo => Vec3::new(1.0, 0.35, 0.05),
        Spell::ArrestoMomentum => Vec3::new(0.5, 0.85, 1.0),
        Spell::Glacius => Vec3::new(0.4, 0.75, 1.0),
        Spell::Descendo => Vec3::new(0.55, 0.4, 0.3),
        Spell::Diffindo => Vec3::new(0.85, 0.9, 1.0),
        Spell::Bombarda => Vec3::new(1.0, 0.5, 0.15),
        Spell::Flipendo => Vec3::new(0.65, 0.5, 1.0),
        Spell::Petrificus => Vec3::new(0.3, 0.3, 0.35),
        Spell::Disillusionment => Vec3::new(0.5, 1.0, 0.75),
        Spell::AncientFinisher | Spell::AncientThrow => Vec3::new(1.0, 0.82, 0.2),
        // Spell gameplay (minimal arms): Transformation yellow (Control), the Unforgivables green,
        // the utility spells white.
        Spell::Transformation => Vec3::new(1.0, 0.8, 0.25),
        Spell::Crucio | Spell::Imperio | Spell::AvadaKedavra => Vec3::new(0.2, 1.0, 0.3),
        Spell::Lumos | Spell::Reparo | Spell::WingardiumLeviosa | Spell::Evanesco | Spell::Conjuration => Vec3::new(0.9, 0.95, 1.0),
    }
}

pub const PROTEGO_COLOR: Vec3 = Vec3::new(0.35, 0.65, 1.0);
/// Emissive strength (the camera exposes for daylight, so glows need thousands of nits).
// (Low enough that a colour's hue survives tonemapping: at 6000 every spell clipped to white.)
const HEAD_NITS: f32 = 1500.0;
const TRAIL_NITS: f32 = 700.0;
const BURST_NITS: f32 = 700.0;

/// Shared meshes and per-colour materials.
#[derive(Resource)]
pub struct SpellAssets {
    sphere: Handle<Mesh>,
    trail: Handle<Mesh>,
    mats: HashMap<(u8, u8), Handle<StandardMaterial>>,
}

pub fn setup_spell_assets(mut commands: Commands, mut meshes: ResMut<Assets<Mesh>>) {
    commands.insert_resource(SpellAssets {
        sphere: meshes.add(Sphere::new(1.0).mesh().ico(3).expect("ico sphere")),
        // Unit cylinder along +Y (scaled along the flight direction).
        trail: meshes.add(Cylinder::new(1.0, 1.0)),
        mats: HashMap::new(),
    });
}

impl SpellAssets {
    fn mat(&mut self, materials: &mut Assets<StandardMaterial>, color: Vec3, nits: f32, alpha: f32, key: (u8, u8)) -> Handle<StandardMaterial> {
        self.mats
            .entry(key)
            .or_insert_with(|| {
                materials.add(StandardMaterial {
                    base_color: Color::linear_rgba(color.x, color.y, color.z, alpha),
                    emissive: LinearRgba::rgb(color.x * nits, color.y * nits, color.z * nits),
                    unlit: true,
                    alpha_mode: if alpha < 1.0 { AlphaMode::Add } else { AlphaMode::Opaque },
                    ..default()
                })
            })
            .clone()
    }
}

fn glow_layer(key: &str, kind: LayerKind, color: Vec3, count: u32, life: f32, size: f32, spread: f32, rise: f32) -> LayerSpec {
    let c = color.extend(1.0);
    LayerSpec {
        kind,
        mat: MatSpec {
            key: format!("spell_{key}"),
            texture: None,
            file: None,
            params: ParticleParams {
                channel: Vec4::X,
                remap_min: c * 8.0,
                remap_max: c * 40.0,
                // Procedural glow (x = 2), remap exponent 1, gain 1.
                misc: Vec4::new(2.0, 1.0, 1.0, 0.0),
                exposure: Vec4::new(crate::world::light_units::EXPOSURE_GAIN, 1.0 / (1.2 * 2f32.powf(7.0)), 0.0, 0.0),
            },
        },
        grid: UVec2::ONE,
        pivot_v: 0.5,
        size: Vec2::splat(size),
        count,
        life,
        rise,
        spread,
        color: Vec4::ONE,
    }
}

/// R26 (release cut; authenticity-audit rows 10/36/37): the homemade bolt / burst / flame art
/// draws only with `OPENHL_SPELL_PLACEHOLDER=1`. By default a spell without HL's effect (library
/// not loaded yet, or no HL system for that stage) draws nothing, per the owner's no-homemade-art
/// rule. Sound and gameplay are unaffected.
pub fn placeholders_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("OPENHL_SPELL_PLACEHOLDER").is_ok_and(|v| v == "1"))
}

/// Logs (once per spell and what) a spell effect HL's library didn't draw, so the gaps can be
/// listed from one duel run (`spell fx: no HL visual for ...`).
pub fn note_no_visual(spell: Spell, what: &str) {
    static SEEN: std::sync::Mutex<Option<std::collections::HashSet<(u8, String)>>> = std::sync::Mutex::new(None);
    let Ok(mut g) = SEEN.lock() else { return };
    if g.get_or_insert_with(Default::default).insert((spell as u8, what.to_owned())) {
        info!("spell fx: no HL visual for {} {what} ({})", spell.name(), if placeholders_enabled() { "placeholder drawn" } else { "nothing drawn" });
    }
}

/// A spell projectile in flight (head + trail + light + sparkle), facing `dir`. Without
/// [`placeholders_enabled`] only the bare (invisible) entity is spawned, so callers that hang a
/// `Bolt` on it keep working.
pub fn spawn_projectile_visual(
    commands: &mut Commands,
    assets: &mut SpellAssets,
    materials: &mut Assets<StandardMaterial>,
    spell: Spell,
    pos: Vec3,
    dir: Vec3,
) -> Entity {
    if !placeholders_enabled() {
        note_no_visual(spell, "projectile");
        let rot = Quat::from_rotation_arc(Vec3::NEG_Z, dir.normalize_or(Vec3::NEG_Z));
        return commands.spawn((Name::new(format!("{} bolt", spell.name())), Transform::from_translation(pos).with_rotation(rot), Visibility::default())).id();
    }
    let color = spell_color(spell);
    let head = assets.mat(materials, color, HEAD_NITS, 1.0, (spell as u8, 0));
    let trail = assets.mat(materials, color, TRAIL_NITS, 0.6, (spell as u8, 1));
    let rot = Quat::from_rotation_arc(Vec3::NEG_Z, dir.normalize_or(Vec3::NEG_Z));
    let seed = (pos.x * 13.1 + pos.z * 7.7).fract().abs();
    commands
        .spawn((
            Name::new(format!("{} bolt", spell.name())),
            Transform::from_translation(pos).with_rotation(rot),
            Visibility::default(),
            PointLight { color: Color::linear_rgb(color.x, color.y, color.z), intensity: 90_000.0, range: 7.0, shadow_maps_enabled: false, ..default() },
            children![
                (Mesh3d(assets.sphere.clone()), MeshMaterial3d(head), Transform::from_scale(Vec3::splat(0.07)), NotShadowCaster),
                (
                    // A streak behind the head (-Z is forward, so the trail sits at +Z).
                    Mesh3d(assets.trail.clone()),
                    MeshMaterial3d(trail),
                    Transform::from_xyz(0.0, 0.0, 0.8)
                        .with_rotation(Quat::from_rotation_x(std::f32::consts::FRAC_PI_2))
                        .with_scale(Vec3::new(0.035, 1.6, 0.035)),
                    NotShadowCaster,
                ),
                (
                    Transform::default(),
                    Visibility::default(),
                    VfxEmitter {
                        family: "spell".into(),
                        seed,
                        layers: vec![
                            glow_layer(&format!("{}_twinkle", spell as u8), LayerKind::Twinkle, color, 14, 0.25, 0.07, 0.12, 0.0),
                            glow_layer(&format!("{}_embers", spell as u8), LayerKind::Embers, color, 10, 0.35, 0.025, 0.08, 0.2),
                        ],
                    },
                ),
            ],
        ))
        .id()
}

/// Short-lived effect: grows its mesh child and dims its light, then despawns.
#[derive(Component)]
pub struct FxLife {
    t: f32,
    life: f32,
    grow: f32,
    light0: f32,
}

impl FxLife {
    /// For effects built outside this module (e.g. `floo::travel`'s departure/arrival flame):
    /// lives `life` s, its mesh children scale by `grow` (0 = no mesh child to scale), its
    /// `PointLight` (if any) starts at `light0` and fades to 0 — same shape `spawn_burst` uses.
    pub fn new(life: f32, grow: f32, light0: f32) -> Self {
        Self { t: 0.0, life, grow, light0 }
    }
}

/// A burst where a spell hit / was blocked / hit a wall / fizzled.
pub fn spawn_burst(commands: &mut Commands, assets: &mut SpellAssets, materials: &mut Assets<StandardMaterial>, spell: Spell, kind: FxKind, pos: Vec3) {
    if !placeholders_enabled() {
        note_no_visual(spell, &format!("{kind:?} burst"));
        return;
    }
    let (color, size, life, light) = match kind {
        FxKind::Blocked => (PROTEGO_COLOR, 0.9, 0.4, 150_000.0),
        FxKind::Fizzle => (spell_color(spell), 0.25, 0.25, 20_000.0),
        FxKind::Hit => (spell_color(spell), 0.6, 0.45, 150_000.0),
        _ => (spell_color(spell), 0.45, 0.35, 80_000.0),
    };
    let (size, life, light) = if spell == Spell::Confringo && kind != FxKind::Fizzle { (2.4, 0.6, 600_000.0) } else { (size, life, light) };
    let key = (spell as u8, if kind == FxKind::Blocked { 3 } else { 2 });
    let mat = assets.mat(materials, color, BURST_NITS, 0.7, key);
    let seed = (pos.x * 3.7 + pos.y * 5.3).fract().abs();
    commands.spawn((
        Name::new(format!("{} {kind:?}", spell.name())),
        Transform::from_translation(pos),
        Visibility::default(),
        PointLight { color: Color::linear_rgb(color.x, color.y, color.z), intensity: light, range: 6.0 + size * 3.0, shadow_maps_enabled: false, ..default() },
        // The solid core stays small (a big additive sphere reads as a flat disc); the
        // particles and the light carry the size.
        FxLife { t: 0.0, life, grow: size.min(0.5), light0: light },
        children![
            (Mesh3d(assets.sphere.clone()), MeshMaterial3d(mat), Transform::from_scale(Vec3::splat(size * 0.2)), NotShadowCaster),
            (
                Transform::default(),
                Visibility::default(),
                VfxEmitter {
                    family: "spell".into(),
                    seed,
                    layers: vec![glow_layer(&format!("{}_burst", key.0), LayerKind::Twinkle, color, 24, life, 0.09, size * 0.6, 0.3)],
                },
            ),
        ],
    ));
}

/// Incendio: a jet of flame from the wand along `dir`: particle flames and
/// embers widening along the cone (no solid meshes: those read as discs).
pub fn spawn_flames(commands: &mut Commands, _assets: &mut SpellAssets, _materials: &mut Assets<StandardMaterial>, pos: Vec3, dir: Vec3, range: f32) {
    if !placeholders_enabled() {
        note_no_visual(Spell::Incendio, "flames");
        return;
    }
    let color = spell_color(Spell::Incendio);
    let rot = Quat::from_rotation_arc(Vec3::NEG_Z, dir.normalize_or(Vec3::NEG_Z));
    for i in 1..=6 {
        let u = i as f32 / 6.0;
        let d = range * u;
        let size = 0.18 + 0.35 * u;
        commands.spawn((
            Name::new("Incendio flame"),
            Transform::from_translation(pos + rot * Vec3::NEG_Z * d),
            Visibility::default(),
            FxLife { t: -0.03 * i as f32, life: 0.55, grow: 0.0, light0: 0.0 },
            children![(
                Transform::default(),
                Visibility::default(),
                VfxEmitter {
                    family: "spell".into(),
                    seed: i as f32 * 0.17,
                    layers: vec![
                        glow_layer("incendio_puff", LayerKind::Twinkle, Vec3::new(1.0, 0.35, 0.05), 6, 0.3, size * 0.45, size * 0.35, 0.0),
                        glow_layer("incendio_flame", LayerKind::Flame, color, 3, 0.4, size * 0.5, size * 0.3, 0.8),
                        glow_layer("incendio_embers", LayerKind::Embers, color, 8, 0.6, 0.03, size * 0.5, 1.0),
                    ],
                },
            )],
        ));
    }
    commands.spawn((
        Name::new("Incendio light"),
        Transform::from_translation(pos + rot * Vec3::NEG_Z * (range * 0.5)),
        Visibility::default(),
        PointLight { color: Color::linear_rgb(color.x, color.y, color.z), intensity: 400_000.0, range: range + 4.0, shadow_maps_enabled: false, ..default() },
        FxLife { t: 0.0, life: 0.5, grow: 0.0, light0: 400_000.0 },
    ));
}

pub fn tick_fx(
    mut commands: Commands,
    time: Res<Time>,
    mut q: Query<(Entity, &mut FxLife, Option<&mut PointLight>, Option<&Children>)>,
    mut meshes: Query<&mut Transform, With<Mesh3d>>,
) {
    let dt = time.delta_secs();
    for (e, mut fx, light, children) in &mut q {
        fx.t += dt;
        let k = (fx.t / fx.life).clamp(0.0, 1.0);
        if fx.t >= fx.life {
            commands.entity(e).despawn();
            continue;
        }
        if let Some(mut l) = light {
            l.intensity = fx.light0 * (1.0 - k) * (1.0 - k);
        }
        if fx.grow > 0.0 {
            // Swell fast, then shrink away.
            let s = fx.grow * (k * 4.0).min(1.0) * (1.0 - k).sqrt().max(0.02) * 0.5;
            for c in children.into_iter().flatten() {
                if let Ok(mut tf) = meshes.get_mut(*c) {
                    tf.scale = Vec3::splat(s.max(0.001));
                }
            }
        }
    }
}

/// Marks a body's Protego (an invisible child; HL's own shield effects play on the body, the
/// homemade sphere is gone: docs/design/authenticity-audit.md row 10).
#[derive(Component)]
pub struct ProtegoBubble;
