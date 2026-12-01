//! Economy Stage B (docs/design/economy.md §2.3, §6.5): HL's Overland regions as economic zones,
//! and what a Contested knock-out takes.
//!
//! - [`RegionIndex`]: HL's region outlines (`hlassets::export::regions`, `BP_RegionSpline_C`) →
//!   the allowance ring (`gathering.allowance_regions`), the Wilds, or Contested ground
//!   (`gathering.contested_regions`, owner decision §11.1 #3). Without outlines (a `--cache`
//!   server, a failed read) the whole Overland is the ring: everything stays per player, as
//!   before, so nobody is ever locked out.
//! - [`ContestedGround`]: on an Overland player standing in a Contested region (re-tagged each
//!   second), with a short notice on the way in and out. `combat` reads it for the PvP-consent
//!   rule; `dungeon_world::contested_pvp` reads it (through [`ContestedKo`]) for knock-outs.
//! - [`ContestedKo`]: a Contested knock-out's material share (`gathering.ko_material_frac` of one
//!   random raw-material stack, at most `gathering.ko_material_cap`) and the one store
//!   transaction that writes both characters with paired `pvp` audit rows.

use avian3d::prelude::Position;
use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use lightyear::prelude::{server::ClientOf, *};
use shared::{
    inventory::ItemStack,
    net::{PlayerName, PlayerWorld, ReliableChannel, ServerNotice},
};

use super::{CraftCatalog, NodeRules, Zone};
use crate::{ServerPlayer, inventory::Inventory, persist::Persisted, store::Store};

/// HL's region outlines and the world origin (to go from Bevy metres back to UE centimetres).
#[derive(Resource, Default, Clone)]
pub struct RegionIndex {
    pub shapes: Vec<hlassets::export::regions::RegionShape>,
    pub origin: [f32; 3],
    /// Each shape's largest outline area (cm²): where outlines overlap, the smaller one wins.
    areas: Vec<f32>,
}

/// HL's spline enum names the castle's region `HogwartsInitialRegion`; its game DB (`WorldRegions`,
/// what the properties use) calls it `HogwartsRegion`.
const SPLINE_ALIASES: &[(&str, &str)] = &[("HogwartsInitialRegion", "HogwartsRegion")];

fn area(o: &[[f32; 2]]) -> f32 {
    (0..o.len()).map(|i| (o[i][0] * o[(i + 1) % o.len()][1] - o[(i + 1) % o.len()][0] * o[i][1]) as f64).sum::<f64>().abs() as f32 * 0.5
}

impl RegionIndex {
    /// `known`: HL's `WorldRegions` names; outlines of anything else (the whole-map `MapBounds`)
    /// are dropped. Empty: keep every outline but `MapBounds`.
    pub fn new(mut shapes: Vec<hlassets::export::regions::RegionShape>, origin: [f32; 3], known: &[String]) -> Self {
        for s in &mut shapes {
            if let Some((_, to)) = SPLINE_ALIASES.iter().find(|(from, _)| s.key == *from) {
                s.key = (*to).to_owned();
            }
        }
        shapes.retain(|s| if known.is_empty() { s.key != "MapBounds" } else { known.contains(&s.key) });
        let areas = shapes.iter().map(|s| s.outlines.iter().map(|o| area(o)).fold(0.0, f32::max)).collect();
        RegionIndex { shapes, origin, areas }
    }

    /// HL's region at a UE point (cm): the smallest outline that holds it.
    pub fn region_at_ue(&self, x: f32, y: f32) -> Option<&str> {
        (0..self.shapes.len()).filter(|&i| self.shapes[i].contains(x, y)).min_by(|a, b| self.areas[*a].total_cmp(&self.areas[*b])).map(|i| self.shapes[i].key.as_str())
    }

    /// The economic zone of an Overland UE point, and its region.
    pub fn zone_at_ue(&self, x: f32, y: f32, rules: &NodeRules) -> (Zone, Option<&str>) {
        if self.shapes.is_empty() {
            return (Zone::Ring, None);
        }
        let region = self.region_at_ue(x, y);
        (zone_of(region, rules), region)
    }

    /// [`Self::zone_at_ue`] for an Overland point (Bevy metres).
    pub fn zone_at(&self, p: Vec3, rules: &NodeRules) -> (Zone, Option<&str>) {
        self.zone_at_ue(p.x * 100.0 + self.origin[0], p.z * 100.0 + self.origin[1], rules)
    }
}

/// The zone of an HL region (`None`: outside every outline = the Wilds).
pub fn zone_of(region: Option<&str>, rules: &NodeRules) -> Zone {
    let Some(r) = region else { return Zone::Wilds };
    if super::ALLOWANCE_REGIONS.get().iter().any(|a| a.eq_ignore_ascii_case(r)) {
        Zone::Ring
    } else if rules.contested && super::CONTESTED_REGIONS.get().iter().any(|a| a.eq_ignore_ascii_case(r)) {
        Zone::Contested
    } else {
        Zone::Wilds
    }
}

/// On an Overland player standing in a Contested region: its HL region key.
#[derive(Component, Clone, Debug, PartialEq, Eq)]
pub struct ContestedGround(pub String);

/// Tags Overland players in Contested regions (once a second), with a notice on the way in and out.
pub(super) fn tag_players(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut next: Local<f32>,
    rules: Res<NodeRules>,
    regions: Res<RegionIndex>,
    players: Query<(Entity, &Position, &PlayerWorld, &ServerPlayer, Option<&PlayerName>, Option<&ContestedGround>)>,
    mut notice: Query<&mut MessageSender<ServerNotice>, With<ClientOf>>,
) {
    let now = time.elapsed_secs();
    if now < *next {
        return;
    }
    *next = now + 1.0;
    for (e, pos, world, sp, name, had) in &players {
        let here = match world {
            PlayerWorld::Overland if sp.placed => match regions.zone_at(pos.0, &rules) {
                (Zone::Contested, Some(r)) => Some(r.to_owned()),
                _ => None,
            },
            _ => None,
        };
        if here.as_deref() == had.map(|g| g.0.as_str()) {
            continue;
        }
        let who = name.map_or("?", |n| n.0.as_str());
        let text = match &here {
            Some(r) => {
                info!("gathering: {who} enters Contested ground ({r})");
                commands.entity(e).insert(ContestedGround(r.clone()));
                (had.is_none()).then(|| "Contested ground".to_owned())
            }
            None => {
                info!("gathering: {who} leaves Contested ground");
                commands.entity(e).remove::<ContestedGround>();
                Some("You leave Contested ground".to_owned())
            }
        };
        if let (Some(text), Ok(mut tx)) = (text, notice.get_mut(sp.link)) {
            tx.send::<ReliableChannel>(ServerNotice { text, kicked: false });
        }
    }
}

/// HL item types a Contested knock-out may take from (docs/design/economy.md §6.5: forageables,
/// plant products, enemy drops, Moonstone; never gear, potions, recipes, seeds, by-products, beasts).
pub const RAW_MATERIAL_TYPES: &[&str] = &["Forageable", "PlantByProduct", "EnemyDrop", "Resource"];

/// The share of one raw-material stack a knock-out takes: `frac` of a stack (rounded down, at most
/// `cap`), from the stack `seed` picks among those that give at least one.
pub fn material_share(inv: &Inventory, raw: &std::collections::HashSet<String>, frac: f32, cap: u32, seed: u64) -> Option<ItemStack> {
    let mut stacks: Vec<(&str, u32)> = inv.items.iter().filter(|s| raw.contains(&s.id)).map(|s| (s.id.as_str(), ((s.qty as f32 * frac.clamp(0.0, 1.0)).floor() as u32).min(cap))).filter(|(_, q)| *q > 0).collect();
    if stacks.is_empty() {
        return None;
    }
    stacks.sort_unstable();
    let (id, qty) = stacks[(shared::gathering::stable_id(&seed.to_string()) % stacks.len() as u64) as usize];
    Some(ItemStack { id: id.to_owned(), qty })
}

/// What `dungeon_world::contested_pvp` needs from Stage B: where a knock-out is Contested, the
/// material share, and the one-transaction commit of both characters.
#[derive(SystemParam)]
pub struct ContestedKo<'w, 's> {
    rules: Option<Res<'w, NodeRules>>,
    cat: Option<Res<'w, CraftCatalog>>,
    store: Option<Res<'w, Store>>,
    ground: Query<'w, 's, &'static ContestedGround>,
    persisted: Query<'w, 's, &'static mut Persisted>,
}

impl ContestedKo<'_, '_> {
    fn rules(&self) -> NodeRules {
        self.rules.as_deref().copied().unwrap_or_else(NodeRules::env)
    }

    /// Where a knock-out of `victim` in `world` is Contested: the dungeon's key (not the Room of
    /// Requirement), or (Stage B) the Contested region the victim stood in. `None`: not Contested.
    pub fn place(&self, victim: Entity, world: &PlayerWorld) -> Option<String> {
        match world {
            PlayerWorld::Dungeon(key) => (!crate::dungeons::is_room_of_requirement(key)).then(|| key.clone()),
            PlayerWorld::Overland => self.ground.get(victim).ok().filter(|_| self.rules().contested).map(|g| g.0.clone()),
        }
    }

    /// Moves the material share from the victim to the victor (`OPENHL_PVP_MATERIAL_DROP=0`: none).
    pub fn take_material(&self, victim: &mut Inventory, victor: &mut Inventory, seed: u64) -> Option<ItemStack> {
        if !self.rules().material_drop {
            return None;
        }
        let cat = self.cat.as_deref()?;
        let s = material_share(victim, &cat.raw_materials, super::KO_MATERIAL_FRAC.get(), super::KO_MATERIAL_CAP.get(), seed)?;
        let qty = victim.take(&s.id, s.qty);
        victor.add(&s.id, qty);
        (qty > 0).then_some(ItemStack { qty, ..s })
    }

    /// Writes both characters' inventories (the purse and the material share) in one store
    /// transaction, audited `pvp` with the counterpart's character id as the detail.
    pub fn commit(&mut self, victim: (Entity, &Inventory), victor: (Entity, &Inventory)) {
        let Some(store) = self.store.as_deref() else { return };
        let ids = [victim.0, victor.0].map(|e| self.persisted.get(e).ok().map(|p| p.character_id));
        let mut sides = vec![];
        for (i, (e, inv)) in [victim, victor].into_iter().enumerate() {
            let Ok(mut p) = self.persisted.get_mut(e) else { continue };
            let other = ids[1 - i].map_or_else(|| "ko".to_owned(), |c| format!("ko:{c}"));
            let Some((snap, mut audit)) = crate::persist::take_inventory_change(&mut p, inv, "pvp") else { continue };
            for a in &mut audit {
                a.detail = other.clone();
            }
            sides.push(crate::store::nodes::InvCommit { account: p.account_id, character: p.character_id, snap, audit });
        }
        if !sides.is_empty() {
            store.save("contested knock-out", move |r| r.commit_inventories(&sides, crate::store::now()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(key: &str, x0: f32, x1: f32) -> hlassets::export::regions::RegionShape {
        hlassets::export::regions::RegionShape { key: key.into(), outlines: vec![vec![[x0, 0.0], [x1, 0.0], [x1, 1000.0], [x0, 1000.0]]] }
    }

    #[test]
    fn zones_from_regions() {
        let r = RegionIndex::new(vec![square("MapBounds", -9e6, 9e6), square("HogwartsInitialRegion", 0.0, 1000.0), square("ForbiddenForestRegion", 1000.0, 2000.0), square("NorthCoastRegion", 2000.0, 3000.0)], [0.0; 3], &[]);
        assert_eq!(r.shapes.len(), 3, "MapBounds isn't a region");
        assert_eq!(r.region_at_ue(500.0, 500.0), Some("HogwartsRegion"), "HL's spline alias");
        let nested = RegionIndex::new(vec![square("NorthCoastRegion", 0.0, 3000.0), square("NorthSwamp", 1000.0, 2000.0)], [0.0; 3], &["NorthCoastRegion".into(), "NorthSwamp".into()]);
        assert_eq!(nested.region_at_ue(1500.0, 500.0), Some("NorthSwamp"), "the smaller outline wins");
        let on = NodeRules::ON;
        assert_eq!(r.zone_at_ue(500.0, 500.0, &on).0, Zone::Ring);
        assert_eq!(r.zone_at_ue(1500.0, 500.0, &on), (Zone::Contested, Some("ForbiddenForestRegion")));
        assert_eq!(r.zone_at_ue(2500.0, 500.0, &on).0, Zone::Wilds);
        assert_eq!(r.zone_at_ue(9000.0, 500.0, &on).0, Zone::Wilds, "outside every outline");
        assert_eq!(r.zone_at_ue(1500.0, 500.0, &NodeRules { contested: false, ..on }).0, Zone::Wilds, "escape: no Contested regions");
        // Bevy metres: x = (ue.x - origin.x) / 100, z = (ue.y - origin.y) / 100.
        assert_eq!(r.zone_at(Vec3::new(15.0, 0.0, 5.0), &on).0, Zone::Contested);
        assert_eq!(RegionIndex::default().zone_at_ue(1500.0, 500.0, &on).0, Zone::Ring, "no outlines: per player everywhere");
    }

    #[test]
    fn material_share_is_a_quarter_capped_and_raw_only() {
        let raw: std::collections::HashSet<String> = ["LeechJuice", "Moonstone", "Spider_Fang"].iter().map(|s| s.to_string()).collect();
        let inv = |items: &[(&str, u32)]| Inventory { items: items.iter().map(|(i, q)| ItemStack { id: (*i).into(), qty: *q }).collect(), ..default() };
        assert_eq!(material_share(&inv(&[("LeechJuice", 12)]), &raw, 0.25, 10, 1), Some(ItemStack { id: "LeechJuice".into(), qty: 3 }));
        assert_eq!(material_share(&inv(&[("Moonstone", 200)]), &raw, 0.25, 10, 1).map(|s| s.qty), Some(10), "at most 10");
        assert_eq!(material_share(&inv(&[("Moonstone", 3)]), &raw, 0.25, 10, 1), None, "a quarter of 3 is nothing");
        assert_eq!(material_share(&inv(&[("Maxima", 40), ("Mooncalf_Byproduct", 40)]), &raw, 0.25, 10, 1), None, "never potions or by-products");
        let two = inv(&[("LeechJuice", 8), ("Spider_Fang", 8)]);
        let picks: std::collections::HashSet<String> = (0..32).filter_map(|s| material_share(&two, &raw, 0.25, 10, s)).map(|s| s.id).collect();
        assert_eq!(picks.len(), 2, "the stack is picked at random");
    }
}
