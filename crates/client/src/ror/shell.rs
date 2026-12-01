//! The Room of Requirement's shell: HL's conjured structure (ror-shell pass, 2026-11-01).
//!
//! HL builds the revealed Room at run time: its levels hold `TransfigurationPlaceholder`s (the hub
//! floor, walls, alcoves, ceiling, archways, balcony, bookshelf units...), each naming a conjurable
//! object in HL's default style (`_Potnr`). The world index streams what HL streams in a freshly
//! revealed Room (`hlassets::worldindex::ror_dropped_levels`: no pre-reveal Room of Hidden Things), the
//! placeholders' default Blueprints collide on both sides (`hlassets::decode::level`, collision only),
//! and this module draws each Room's shell in that Room's style:
//! - **Style**: HL's Transform All, per Room. The owner transforms the Room on the conjuration HUD's
//!   Transform page (a `shared::ror::SHELL_UID` restyle); everyone inside (guests too) gets it with the
//!   Room's `RorSync`. No style chosen: the placeholders' own (`ObjectID`).
//! - **Lighting identity**: HL's identity follows the hub floor's style; the style's identity goes to
//!   `render::sanctuary::SanctuaryLighting::room` (sun, probes, roof spots, post).
//!
//! `OPENHL_ROR_SHELL=0`: no shell; every Study level streams as before (both sides).
//! `OPENHL_ROR_TRANSFORM=0`: HL's default style and lighting identity in every Room.

use std::sync::{Arc, Mutex};

use bevy::prelude::*;
use shared::net::PlayerWorld;

use super::data::DecorCatalog;
use super::{RorCatalogView, RorView};
use crate::camera::LocalPlayer;

pub fn transform_enabled() -> bool {
    shared::social::env_on("OPENHL_ROR_TRANSFORM")
}

/// One piece of the shell (Bevy space, the Room's frame).
#[derive(Clone, Debug, PartialEq)]
pub struct Piece {
    pub category: String,
    /// HL's default item (`ObjectID`).
    pub item: String,
    pub at: Transform,
}

/// The shell's pieces, once read from the install (`None` until then, or without HL data).
#[derive(Resource, Default, Clone)]
pub struct ShellPieces(pub Option<Arc<Vec<Piece>>>);

type Slot = Arc<Mutex<Option<Vec<Piece>>>>;

#[derive(Resource)]
struct ShellTask(Slot);

/// A drawn piece.
#[derive(Component, Clone, Debug)]
pub struct ShellObj {
    pub idx: usize,
    pub item: String,
    pub built: bool,
}

pub(super) fn register(app: &mut App) {
    app.init_resource::<ShellPieces>().add_systems(Startup, start).add_systems(Update, (poll, room_identity, sync_shell, build_shell).chain().in_set(crate::net::NetSet));
}

/// UE world transform -> Bevy (the fixed axis map, `hlassets::decode::math::gl`).
pub fn bevy_of(x: &hlassets::decode::math::Xf) -> Transform {
    use hlassets::decode::math::gl;
    let q = gl::rot(x.r);
    Transform {
        translation: Vec3::new((x.t.x * 0.01) as f32, (x.t.z * 0.01) as f32, (x.t.y * 0.01) as f32),
        rotation: Quat::from_xyzw(q.x as f32, q.y as f32, q.z as f32, q.w as f32).normalize(),
        scale: Vec3::new(x.s.x as f32, x.s.z as f32, x.s.y as f32),
    }
}

fn start(mut commands: Commands) {
    if !hlassets::worldindex::ror_shell_enabled() || !super::render::meshes_enabled() {
        return;
    }
    let slot: Slot = Default::default();
    let out = slot.clone();
    std::thread::Builder::new()
        .name("ror shell".into())
        .spawn(move || {
            let r = (|| -> anyhow::Result<Vec<Piece>> {
                let install = hlassets::locate::find_install()?;
                let p = crate::world::direct::shared_provider()?;
                let rt = hlassets::export::world::rt_dir(&hlassets::locate::cache_dir(&install.build_id)?)?;
                let key = shared::ror::ROOM_KEY;
                let path = rt.join("worlds").join(hlassets::export::sanitize(key)).join("index.json");
                let (ix, _) = hlassets::worldindex::load_or_build_separate_world(&p, &install.build_id, key, &path, false)?;
                let levels: Vec<String> = ix.regions.iter().flat_map(|r| r.detail.iter().cloned()).collect();
                Ok(hlassets::decode::level::transfig_placeholders(&p, &levels)
                    .into_iter()
                    .filter(|ph| !ph.object_id.is_empty())
                    .map(|ph| Piece { category: ph.category, item: ph.object_id, at: bevy_of(&ph.world) })
                    .collect())
            })();
            match r {
                Ok(v) => {
                    info!("ror: the Room's shell: {} HL placeholder piece(s)", v.len());
                    *out.lock().unwrap_or_else(|e| e.into_inner()) = Some(v);
                }
                Err(e) => warn!("ror: no Room shell ({e:#})"),
            }
        })
        .ok();
    commands.insert_resource(ShellTask(slot));
}

fn poll(mut commands: Commands, task: Option<Res<ShellTask>>, mut pieces: ResMut<ShellPieces>) {
    let Some(t) = task else { return };
    let Some(v) = t.0.try_lock().ok().and_then(|mut s| s.take()) else { return };
    pieces.0 = Some(Arc::new(v));
    commands.remove_resource::<ShellTask>();
}

/// The Room's chosen style (index into HL's styles) while I'm inside a Room that has one.
pub fn room_style(view: &RorView, world: Option<&PlayerWorld>) -> Option<u8> {
    if !transform_enabled() || !super::in_room(world) {
        return None;
    }
    let s = view.sync.as_ref().filter(|s| s.inside)?;
    s.items.iter().find(|d| d.uid == shared::ror::SHELL_UID).map(|d| d.variant)
}

/// The item a piece shows in `style`: a structure piece takes HL's variant of that style; anything
/// else (and no style) HL's own.
pub fn styled_item<'a>(cat: Option<&'a DecorCatalog>, piece: &'a Piece, style: Option<u8>) -> &'a str {
    match (cat, style) {
        (Some(c), Some(s)) => c.structure_item(&piece.category, s).unwrap_or(&piece.item),
        _ => &piece.item,
    }
}

/// The Room's lighting identity follows its style (HL: the hub floor's).
fn room_identity(view: Res<RorView>, cat: Res<RorCatalogView>, me: Query<&PlayerWorld, With<LocalPlayer>>, lighting: Option<ResMut<crate::render::sanctuary::SanctuaryLighting>>) {
    let Some(mut l) = lighting else { return };
    let style = room_style(&view, me.iter().next());
    let want = style.and_then(|s| cat.0.as_deref().and_then(|c| c.styles.get(usize::from(s)))).and_then(|s| crate::render::sanctuary::Identity::parse(s));
    if l.room != want {
        l.room = want;
    }
}

fn sync_shell(mut commands: Commands, pieces: Res<ShellPieces>, view: Res<RorView>, cat: Res<RorCatalogView>, me: Query<&PlayerWorld, With<LocalPlayer>>, mut objs: Query<(Entity, &mut ShellObj)>) {
    let world = me.iter().next();
    let Some(pieces) = pieces.0.as_ref().filter(|_| super::in_room(world)) else {
        for (e, _) in &objs {
            commands.entity(e).despawn();
        }
        return;
    };
    let style = room_style(&view, world);
    let mut have = vec![false; pieces.len()];
    for (e, mut o) in &mut objs {
        let Some(p) = pieces.get(o.idx) else {
            commands.entity(e).despawn();
            continue;
        };
        have[o.idx] = true;
        let item = styled_item(cat.0.as_deref(), p, style);
        if o.item != item {
            commands.entity(e).despawn_children();
            o.item = item.to_owned();
            o.built = false;
        }
    }
    for (i, p) in pieces.iter().enumerate().filter(|(i, _)| !have[*i]) {
        commands.spawn((Name::new(format!("HL Room shell {}", p.category)), ShellObj { idx: i, item: styled_item(cat.0.as_deref(), p, style).to_owned(), built: false }, p.at, Visibility::default()));
    }
}

fn build_shell(mut commands: Commands, assets: Res<AssetServer>, mut objs: Query<(Entity, &mut ShellObj)>) {
    for (e, mut o) in &mut objs {
        if o.built {
            continue;
        }
        let Some(parts) = super::render::item_parts(&o.item) else { continue };
        o.built = true;
        super::render::spawn_parts(&mut commands, &assets, e, parts, "HL Room shell part");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shared::ror::{DecorItem, RorSync, SHELL_UID};

    #[test]
    fn pieces_take_the_rooms_style() {
        let cat = DecorCatalog::from_rows(&super::super::data::tests::rows());
        let floor = Piece { category: "Sanc_FloorHub".into(), item: "Sanc_FloorHub_Potnr".into(), at: Transform::IDENTITY };
        let station = Piece { category: "Sanc_IdentificationStation".into(), item: "Sanc_IdentificationStation_01".into(), at: Transform::IDENTITY };
        assert_eq!(styled_item(Some(&cat), &floor, None), "Sanc_FloorHub_Potnr", "no style: HL's own");
        assert_eq!(styled_item(Some(&cat), &floor, Some(1)), "Sanc_FloorHub_Hbgst");
        assert_eq!(styled_item(Some(&cat), &station, Some(1)), "Sanc_IdentificationStation_01", "not structure: HL's own");
        assert_eq!(styled_item(None, &floor, Some(1)), "Sanc_FloorHub_Potnr");
        let room = PlayerWorld::Dungeon("Sanctuary".into());
        let shell = DecorItem { uid: SHELL_UID, kind: "Sanc_FloorHub".into(), variant: 2, colour: 0, pos: Vec3::ZERO, yaw: 0.0, spot: None };
        let mut view = RorView { sync: Some(RorSync { inside: true, items: vec![shell], ..default() }), ..default() };
        assert_eq!(room_style(&view, Some(&room)), transform_enabled().then_some(2));
        assert_eq!(room_style(&view, Some(&PlayerWorld::Overland)), None);
        view.sync.as_mut().unwrap().inside = false;
        assert_eq!(room_style(&view, Some(&room)), None, "a Room I'm not in");
    }

    #[test]
    fn ue_transform_follows_the_axis_map() {
        use hlassets::decode::math::{D3, DQ, Xf};
        let x = Xf { t: D3::new(0.0, 1400.0, 100.0), r: DQ::from_rotator(0.0, 90.0, 0.0), s: D3::ONE };
        let t = bevy_of(&x);
        assert!((t.translation - Vec3::new(0.0, 1.0, 14.0)).length() < 1e-4);
        assert!((t.rotation * Vec3::X - Vec3::Z).length() < 1e-4, "UE yaw 90 turns X to Bevy Z");
    }

    #[test]
    fn systems_initialise() {
        let mut world = World::new();
        let mut s = Schedule::default();
        s.add_systems((poll, room_identity, sync_shell, build_shell));
        s.initialize(&mut world).unwrap();
    }
}
