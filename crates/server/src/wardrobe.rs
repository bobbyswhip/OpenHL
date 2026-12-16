//! Stream G (2026-10-21): wands, brooms and restyling, server side. Builds on the replicated,
//! persisted `Appearance` (its new `wand` / `broom` / `broom_tier` fields ride the existing
//! `SetAppearance`, `persist::save_changes` and the store's appearance JSON); nothing here is a
//! parallel system.
//!
//! - **Ownership** ([`enforce_ownership`]): a wand handle needs its `Recipe_Wand*`, a broom its
//!   `Broom*` item, an upgrade tier its `Broom_Upgrade*` recipe (all in the character's inventory).
//!   Checked whenever the look or the inventory changes, once the saved inventory is restored.
//! - **Use** ([`use_item`], from `inventory::handle_use`): using a broom equips it, an upgrade recipe
//!   applies its tier, a wand-handle recipe puts that handle on the wand (HL's gear-screen swaps).
//! - **Buy** ([`on_bought`], from `inventory::handle_buy`): a broom bought at Spintwitches is equipped
//!   at once, an upgrade applied, a handle fitted (`OPENHL_BROOM_AUTO_EQUIP=0` only adds them to the bag).
//! - **Venues** ([`gate_look`], from `main::receive_appearance`): HL restyles only at Madame Snelling's
//!   salon (`HM_SalonVendor`) and makes wands at Ollivanders (`HM_Ollivanders_Vendor`): body edits
//!   from anywhere else, and any wand edit away from Ollivanders, are refused and the old values kept
//!   (a handle swap anywhere is `UseItem` on its recipe). Gear and dyes are not venue-bound. The broom
//!   and its tier are never taken from `SetAppearance` (only bought / used): a client's stale saved look
//!   (sent on every connect) cannot unequip them.
//!
//! Env escapes (docs/properties/env-escapes.md): `OPENHL_WARDROBE_OWNERSHIP=0`, `OPENHL_BROOM_AUTO_EQUIP=0`,
//! `OPENHL_SALON_ONLY=0`, `OPENHL_WAND_AT_OLLIVANDERS=0`.

use std::path::Path;

use avian3d::prelude::Position;
use bevy::prelude::*;
use rusqlite::{Connection, OpenFlags};
use shared::{
    appearance::Appearance,
    brooms,
    social::env_on,
    wands,
};

use crate::inventory::Inventory;

/// `wardrobe.*` properties (docs/properties/wardrobe.md).
pub mod tuning {
    shared::tunables! {
        prefix = "wardrobe";
        /// How close to Madame Snelling's salon counter (HL `HM_SalonVendor`) a player must be to restyle.
        #[prop(unit = "m", min = 1.0, max = 100.0)]
        pub static SALON_M: f32 = 12.0;
        /// How close to Ollivanders' counter (HL `HM_Ollivanders_Vendor`) a player must be to change their wand.
        #[prop(unit = "m", min = 1.0, max = 100.0)]
        pub static OLLIVANDERS_M: f32 = 12.0;
    }
}
pub use tuning::*;

/// The permission node that lets a player restyle and change their wand anywhere (owner 2026-10-21:
/// "dev may open the character creator anywhere"). Held by `server.toml [permissions] admins` (or a
/// grant), the same admin concept as `openhl.chat.global`; ownership rules still apply.
pub const DEV_NODE: &str = "openhl.restyle.anywhere";

/// Which rules are on (env, read once).
#[derive(Resource, Clone, Copy, Debug, PartialEq, Eq)]
pub struct WardrobeSwitches {
    pub ownership: bool,
    pub auto_equip: bool,
    pub salon_only: bool,
    pub wand_at_ollivanders: bool,
}

impl WardrobeSwitches {
    pub fn from_env() -> Self {
        Self {
            ownership: env_on("OPENHL_WARDROBE_OWNERSHIP"),
            auto_equip: env_on("OPENHL_BROOM_AUTO_EQUIP"),
            salon_only: env_on("OPENHL_SALON_ONLY"),
            wand_at_ollivanders: env_on("OPENHL_WAND_AT_OLLIVANDERS"),
        }
    }
}

impl Default for WardrobeSwitches {
    fn default() -> Self {
        Self { ownership: true, auto_equip: true, salon_only: true, wand_at_ollivanders: true }
    }
}

/// The venues' counters in this world's frame (from HL's `Locations`; `None` = not in this world, so
/// that rule cannot be met and only the env escape lifts it).
#[derive(Resource, Clone, Debug, Default)]
pub struct Venues {
    pub salon: Option<Vec3>,
    pub ollivanders: Option<Vec3>,
}

/// UE cm -> this world's metres (`origin`: the world's `origin_ue_cm`; UE (x, y, z) -> (x, z, y)).
pub fn ue_to_world(p: [f64; 3], origin: [f32; 3]) -> Vec3 {
    Vec3::new((p[0] - origin[0] as f64) as f32, (p[2] - origin[2] as f64) as f32, (p[1] - origin[1] as f64) as f32) * 0.01
}

/// One HL `Locations` row's position (world frame) and yaw (UE `ZRot`, degrees).
pub fn hl_location(conn: &Connection, id: &str, origin: [f32; 3]) -> Option<(Vec3, f32)> {
    conn.query_row("SELECT XPos, YPos, ZPos, ZRot FROM Locations WHERE LocationID = ?1", [id], |r| Ok(([r.get::<_, f64>(0)?, r.get::<_, f64>(1)?, r.get::<_, f64>(2)?], r.get::<_, Option<f64>>(3)?.unwrap_or(0.0))))
        .ok()
        .map(|(p, yaw)| (ue_to_world(p, origin), yaw as f32))
}

impl Venues {
    pub fn load(db: &Path, origin: [f32; 3]) -> Self {
        let Ok(conn) = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY) else { return Self::default() };
        Self { salon: hl_location(&conn, "HM_SalonVendor", origin).map(|l| l.0), ollivanders: hl_location(&conn, "HM_Ollivanders_Vendor", origin).map(|l| l.0) }
    }

    fn near(at: Option<Vec3>, venue: Option<Vec3>, m: f32) -> bool {
        matches!((at, venue), (Some(a), Some(v)) if a.distance(v) <= m)
    }
}

/// Owns item `id` (carried)?
fn owns(inv: &Inventory, id: &str) -> bool {
    inv.qty(id) > 0
}

/// The highest broom upgrade tier the character owns.
fn owned_tier(inv: &Inventory) -> u8 {
    brooms::UPGRADES.iter().enumerate().filter(|(_, u)| owns(inv, u)).map(|(i, _)| i as u8 + 1).max().unwrap_or(0)
}

/// Clears what the character does not own; returns what was cleared (for the log).
pub fn strip_unowned(look: &mut Appearance, inv: &Inventory) -> Vec<&'static str> {
    let mut out = vec![];
    let w = look.wand.sanitized();
    if w != look.wand {
        look.wand = w;
        out.push("invalid wand values");
    }
    if look.wand.handle != 0 && !wands::handle_recipe(look.wand.handle).is_some_and(|r| owns(inv, &r)) {
        look.wand.handle = 0;
        out.push("wand handle (no recipe)");
    }
    if look.broom != 0 && !brooms::broom(look.broom).is_some_and(|b| owns(inv, b.item)) {
        look.broom = 0;
        out.push("broom (not owned)");
    }
    let tier = owned_tier(inv);
    if look.broom_tier > tier {
        look.broom_tier = tier;
        out.push("broom upgrade (no recipe)");
    }
    out
}

/// Keeps every field of `old` that `new` may not change from where the player stands.
/// Returns the refusal shown to the player (`None`: nothing was held back). `dev`: the player holds
/// [`DEV_NODE`]: no venue rule (the broom stays server-owned).
pub fn gate_look(old: &Appearance, new: &mut Appearance, at: Option<Vec3>, venues: &Venues, sw: WardrobeSwitches, dev: bool) -> Option<&'static str> {
    let mut why = None;
    // Server-owned: bought at Spintwitches or used from the bag (`use_item`, `on_bought`).
    new.broom = old.broom;
    new.broom_tier = old.broom_tier;
    // Server-owned: the family comes from the name, Flying points from the attribute sheet.
    new.family = old.family;
    new.flying = old.flying;
    if dev {
        return None;
    }
    if sw.wand_at_ollivanders && new.wand != old.wand && !Venues::near(at, venues.ollivanders, OLLIVANDERS_M.get()) {
        new.wand = old.wand;
        why = Some("Wands are made at Ollivanders in Hogsmeade");
    }
    if sw.salon_only && !Venues::near(at, venues.salon, SALON_M.get()) {
        let mut body = new.clone();
        // What is not a body restyle: gear and dyes (the gear screen), the wand (above), the broom, the house (school-locked).
        body.gear = old.gear;
        body.dyes = old.dyes;
        body.wand = old.wand;
        body.broom = old.broom;
        body.broom_tier = old.broom_tier;
        body.house = old.house;
        if body != *old {
            let keep = (new.gear, new.dyes, new.wand, new.broom, new.broom_tier, new.house);
            *new = old.clone();
            (new.gear, new.dyes, new.wand, new.broom, new.broom_tier, new.house) = keep;
            why = Some("Visit Madame Snelling's salon in Hogsmeade to restyle");
        }
    }
    why
}

/// `inventory::handle_use` for wardrobe items: `Some(Ok(text))` applied, `Some(Err(why))` refused,
/// `None` not a wardrobe item.
pub fn use_item(item: &str, inv: &Inventory, look: &mut Appearance) -> Option<Result<&'static str, &'static str>> {
    if let Some(id) = brooms::broom_id(item) {
        if !owns(inv, item) {
            return Some(Err("not carried"));
        }
        look.broom = id;
        return Some(Ok("broom equipped"));
    }
    if let Some(t) = brooms::upgrade_tier(item) {
        if !owns(inv, item) {
            return Some(Err("not carried"));
        }
        look.broom_tier = t;
        return Some(Ok("broom upgrade applied"));
    }
    if let Some(h) = wands::handle_of_recipe(item) {
        if !owns(inv, item) {
            return Some(Err("not carried"));
        }
        if look.wand.tip == 0 {
            return Some(Err("choose a wand at Ollivanders first"));
        }
        look.wand.handle = h;
        return Some(Ok("wand handle fitted"));
    }
    None
}

/// `inventory::handle_buy` after a purchase: brooms are equipped, upgrades applied, handles fitted
/// (a handle only onto a wand that takes one). Returns whether the look changed.
pub fn on_bought(item: &str, look: &mut Appearance, sw: WardrobeSwitches) -> bool {
    if !sw.auto_equip {
        return false;
    }
    let before = look.clone();
    if let Some(id) = brooms::broom_id(item) {
        look.broom = id;
    } else if let Some(t) = brooms::upgrade_tier(item) {
        look.broom_tier = look.broom_tier.max(t);
    } else if let Some(h) = wands::handle_of_recipe(item)
        && look.wand.tip != 0
    {
        look.wand.handle = h;
    }
    *look != before
}

/// Ownership check on every look / inventory change of a restored player (see the module doc;
/// only players carry an `Inventory`).
#[allow(clippy::type_complexity)]
fn enforce_ownership(
    sw: Res<WardrobeSwitches>,
    mut players: Query<(&mut Appearance, &Inventory, &shared::net::PlayerName), (Without<crate::persist::Restore>, Or<(Changed<Appearance>, Changed<Inventory>)>)>,
) {
    if !sw.ownership {
        return;
    }
    for (mut look, inv, name) in &mut players {
        let mut fixed = look.clone();
        let cleared = strip_unowned(&mut fixed, inv);
        if !cleared.is_empty() {
            info!("wardrobe: {}'s look kept to what they own ({})", name.0, cleared.join(", "));
            *look = fixed;
        }
    }
}

/// Where a player stands (for [`gate_look`]): `None` between worlds or in a dungeon.
pub fn overland_feet(pos: Option<&Position>, world: Option<&shared::net::PlayerWorld>) -> Option<Vec3> {
    matches!(world, None | Some(shared::net::PlayerWorld::Overland)).then_some(())?;
    pos.map(|p| p.0 - Vec3::Y * shared::movement::FLOAT_HEIGHT)
}

pub struct WardrobePlugin {
    pub db: Option<std::path::PathBuf>,
    pub origin: [f32; 3],
}

impl Plugin for WardrobePlugin {
    fn build(&self, app: &mut App) {
        let sw = WardrobeSwitches::from_env();
        let venues = self.db.as_deref().map(|db| Venues::load(db, self.origin)).unwrap_or_default();
        info!(
            "wardrobe: ownership {}, broom auto-equip {}, salon-only restyle {} (salon {:?}), wands at Ollivanders {} ({:?})",
            sw.ownership, sw.auto_equip, sw.salon_only, venues.salon, sw.wand_at_ollivanders, venues.ollivanders
        );
        app.insert_resource(sw).insert_resource(venues).add_systems(Update, enforce_ownership);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shared::inventory::ItemStack;
    use shared::wands::WandLook;

    fn inv(items: &[&str]) -> Inventory {
        Inventory { items: items.iter().map(|i| ItemStack { id: (*i).to_owned(), qty: 1 }).collect(), ..default() }
    }

    #[test]
    fn unowned_handles_brooms_and_tiers_are_stripped() {
        let mut a = Appearance { wand: WandLook { tip: 2, handle: 17, wood: 3, ..default() }, broom: brooms::broom_id("BroomWildFire").unwrap(), broom_tier: 3, ..default() };
        let cleared = strip_unowned(&mut a, &inv(&["Broom_Upgrade1"]));
        assert_eq!(cleared.len(), 3);
        assert_eq!((a.wand.handle, a.broom, a.broom_tier, a.wand.tip, a.wand.wood), (0, 0, 1, 2, 3));
        let mut b = Appearance { wand: WandLook { tip: 2, handle: 17, ..default() }, broom: brooms::broom_id("BroomWildFire").unwrap(), broom_tier: 2, ..default() };
        assert!(strip_unowned(&mut b, &inv(&["Recipe_Wand06_Var2", "BroomWildFire", "Broom_Upgrade2"])).is_empty());
    }

    #[test]
    fn use_and_buy_apply_hl_items() {
        let mut a = Appearance::default();
        let bag = inv(&["BroomMoonTrimmer", "Broom_Upgrade2", "Recipe_Wand01_Var1"]);
        assert_eq!(use_item("BroomMoonTrimmer", &bag, &mut a), Some(Ok("broom equipped")));
        assert_eq!(a.broom, brooms::broom_id("BroomMoonTrimmer").unwrap());
        assert_eq!(use_item("Broom_Upgrade2", &bag, &mut a), Some(Ok("broom upgrade applied")));
        assert_eq!(a.broom_tier, 2);
        assert_eq!(use_item("Recipe_Wand01_Var1", &bag, &mut a), Some(Err("choose a wand at Ollivanders first")));
        a.wand.tip = 5;
        assert_eq!(use_item("Recipe_Wand01_Var1", &bag, &mut a), Some(Ok("wand handle fitted")));
        assert_eq!(a.wand.handle, 1);
        assert_eq!(use_item("BroomWildFire", &bag, &mut a), Some(Err("not carried")));
        assert_eq!(use_item("Wiggenweld", &bag, &mut a), None);
        let mut b = Appearance::default();
        assert!(on_bought("BroomEmberDash", &mut b, WardrobeSwitches::default()));
        assert_eq!(b.broom, brooms::broom_id("BroomEmberDash").unwrap());
        assert!(!on_bought("BroomEmberDash", &mut Appearance::default(), WardrobeSwitches { auto_equip: false, ..default() }));
        assert!(!on_bought("Recipe_Wand01_Var1", &mut Appearance::default(), WardrobeSwitches::default()), "no tip: no handle");
    }

    #[test]
    fn venues_gate_restyles_and_wands() {
        let v = Venues { salon: Some(Vec3::new(100.0, 0.0, 0.0)), ollivanders: Some(Vec3::new(-100.0, 0.0, 0.0)) };
        let sw = WardrobeSwitches::default();
        let old = Appearance::default();
        // Away from both: hair held back, gear kept; the broom is never the client's to set.
        let mut new = Appearance { hair_style: 5, gear: [3, 0, 0, 0, 0, 0], broom: 2, ..old.clone() };
        assert!(gate_look(&old, &mut new, Some(Vec3::ZERO), &v, sw, false).is_some());
        assert_eq!((new.hair_style, new.gear[0], new.broom), (1, 3, 0));
        // A stale saved look sent on connect cannot unequip a bought broom or swap the handle.
        let old_w = Appearance { wand: WandLook { tip: 4, handle: 1, ..default() }, broom: 6, broom_tier: 2, ..default() };
        let mut stale = Appearance { wand: WandLook { tip: 4, handle: 0, ..default() }, ..default() };
        assert!(gate_look(&old_w, &mut stale, Some(Vec3::ZERO), &v, sw, false).is_some());
        assert_eq!((stale.wand, stale.broom, stale.broom_tier), (old_w.wand, 6, 2));
        let mut wood = Appearance { wand: WandLook { tip: 4, handle: 1, wood: 7, ..default() }, ..default() };
        assert!(gate_look(&old_w, &mut wood, Some(Vec3::ZERO), &v, sw, false).is_some());
        assert_eq!(wood.wand, old_w.wand);
        // At the salon: the restyle goes through. At Ollivanders: the wand does.
        let mut hair = Appearance { hair_style: 5, ..old.clone() };
        assert_eq!(gate_look(&old, &mut hair, Some(Vec3::new(95.0, 0.0, 0.0)), &v, sw, false), None);
        assert_eq!(hair.hair_style, 5);
        let mut wood = Appearance { wand: WandLook { tip: 4, handle: 1, wood: 7, ..default() }, ..default() };
        assert_eq!(gate_look(&old_w, &mut wood, Some(Vec3::new(-95.0, 0.0, 0.0)), &v, sw, false), None);
        // Escapes off: anything anywhere.
        let mut any = Appearance { hair_style: 5, wand: WandLook { tip: 3, ..default() }, ..old.clone() };
        assert_eq!(gate_look(&old, &mut any, None, &v, WardrobeSwitches { salon_only: false, wand_at_ollivanders: false, ..default() }, false), None);
        assert_eq!(any.hair_style, 5);
        // A dev (`DEV_NODE`) restyles and changes the wand anywhere; the broom stays the server's.
        let mut dev = Appearance { hair_style: 5, wand: WandLook { tip: 3, ..default() }, broom: 4, ..old.clone() };
        assert_eq!(gate_look(&old, &mut dev, Some(Vec3::ZERO), &v, sw, true), None);
        assert_eq!((dev.hair_style, dev.wand.tip, dev.broom), (5, 3, 0));
        // The same change from a player who is not a dev is held back.
        let mut player = Appearance { hair_style: 5, wand: WandLook { tip: 3, ..default() }, ..old.clone() };
        assert!(gate_look(&old, &mut player, Some(Vec3::ZERO), &v, sw, false).is_some());
        assert_eq!((player.hair_style, player.wand.tip), (1, 0));
    }

    #[test]
    fn ownership_system_initialises_and_strips() {
        let mut app = App::new();
        app.insert_resource(WardrobeSwitches::default()).add_systems(Update, enforce_ownership);
        let p = app
            .world_mut()
            
            .spawn((shared::net::PlayerName("Ada".into()), inv(&[]), Appearance { broom: 3, ..default() }))
            .id();
        app.update();
        assert_eq!(app.world().get::<Appearance>(p).unwrap().broom, 0);
    }

    fn default<T: Default>() -> T {
        T::default()
    }
}
