//! Bank/event constants for [`super`]'s systems (docs/design/sfx.md). Numeric ids were read live
//! from the retail banks during development (`cargo run -p hlassets --example sfx_probe`), not
//! guessed — same posture as `audio::graph`'s `EntryCue`/`ExitCue` marker ids. Where a mapping
//! isn't curated yet, a system falls back to the bank's own Wwise `default_switch`/first
//! container, which is still correct HL behavior, just not surface/area-specific — see "Later" in
//! docs/design/sfx.md.

use hlassets::wwise::{Bank, Obj};

/// Footsteps: HL's single `Foot_Impact` event in `footsteps_akb`, a tree of switch containers
/// keyed on five groups. Their names are not in the install's asset index but they hash from
/// strings in the game exe (`Surface_Types`, `Actor_Gender`, `Actor_SubTypeID`, `Season`; the gait
/// group is `land/Walk/RUN/sprint/Jump`), and the surface values are the physical material names
/// (`DA_Dirt_PPM` -> `Dirt`, `RockWet` -> `Rock_Wet`).
pub const FOOTSTEP_BANK: &str = "footsteps_akb";
pub const FOOTSTEP_EVENT: &str = "Foot_Impact";
pub const GROUP_SURFACE: &str = "Surface_Types";
pub const GROUP_GENDER: &str = "Actor_Gender";
pub const GROUP_SUBTYPE: &str = "Actor_SubTypeID";
pub const GROUP_SEASON: &str = "Season";
/// The gait group's id (its name is unknown; confirmed from the bank: values land/Walk/RUN/sprint/Jump).
pub const GROUP_GAIT: u32 = 2117278164;

pub fn fnv(s: &str) -> u32 {
    hlassets::wwise::names::fnv(s)
}

/// Every surface value the footstep event's switch containers know.
pub fn surface_values(loaded: &hlassets::sfx::LoadedBank) -> std::collections::HashSet<u32> {
    let group = fnv(GROUP_SURFACE);
    let mut out = std::collections::HashSet::new();
    for o in loaded.bank.objects.values() {
        if let Obj::SwitchContainer(s) = o
            && s.group_id == group
        {
            out.extend(s.packages.iter().map(|p| p.switch_id));
        }
    }
    out
}

/// A physical material name (`Dirt`, `RockWet`, `Stairs_Wood`) -> the footstep surface value, with
/// the wet variants spelled `Rock_Wet`; `wet` prefers the wet variant when the bank has one.
pub fn surface_value(name: &str, wet: bool, valid: &std::collections::HashSet<u32>) -> Option<u32> {
    let dry = name.strip_suffix("Wet").map(|b| b.trim_end_matches('_')).unwrap_or(name);
    let wet_name = format!("{dry}_Wet");
    let mut order: Vec<&str> = vec![];
    if wet {
        order.push(&wet_name);
    }
    order.push(name);
    order.push(dry);
    if let Some(tail) = name.strip_prefix("Stairs_") {
        order.push(tail);
    }
    order.into_iter().map(fnv).find(|v| valid.contains(v))
}

/// Per-spell SFX bank (confirmed live against the retail catalog: `spells_<name>_akb` exists for
/// every one of HL's spells). `BasicCast` has no bank of its own (it's a wand gesture, not a named
/// spell) — the generic wand-swipe bank stands in for it.
///
/// Spell feel G10 (2026-10-18, `openhl assets find _akb.bnk` against the install): Levioso's bank is
/// `spells_leviosa_akb` (its `levioso_cast` event lives there; it was Wingardium's), Arresto's
/// `spells_arresto_akb`, Petrificus' `spells_petrificus_totalus_akb`, the Ancient Magic finisher's
/// `spells_finisher_petrificus_totalus_akb` (the old names don't exist in the install, so those
/// spells fell silent where a stage had no sound), and the slotted utility spells use their own
/// banks (Lumos, Reparo, Wingardium; Evanesco and Conjuration have none, so the wand swipe stays).
/// `OPENHL_SFX_SPELL_BANK_FIX=0` restores the old table.
pub fn spell_bank(spell: shared::combat::Spell) -> &'static str {
    use shared::combat::Spell::*;
    static FIX: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *FIX.get_or_init(|| !std::env::var("OPENHL_SFX_SPELL_BANK_FIX").is_ok_and(|v| v.trim() == "0")) {
        match spell {
            Levioso => return "spells_leviosa_akb",
            ArrestoMomentum => return "spells_arresto_akb",
            Petrificus => return "spells_petrificus_totalus_akb",
            AncientFinisher | AncientThrow => return "spells_finisher_petrificus_totalus_akb",
            Lumos => return "spells_lumos_akb",
            Reparo => return "spells_reparo_akb",
            WingardiumLeviosa => return "spells_wingardium_akb",
            _ => {}
        }
    }
    match spell {
        BasicCast => "spells_generic_wand_swipe_akb",
        Stupefy => "spells_stupefy_akb",
        Expelliarmus => "spells_expelliarmus_akb",
        Levioso => "spells_wingardium_akb",
        Accio => "spells_accio_akb",
        Depulso => "spells_depulso_akb",
        Incendio => "spells_incendio_akb",
        Confringo => "spells_confringo_akb",
        ArrestoMomentum => "spells_arrestomomentum_akb",
        Glacius => "spells_glacius_akb",
        Descendo => "spells_descendo_akb",
        Diffindo => "spells_diffindo_akb",
        // "Bombarda" uses HL's `Expulso` bank (see `shared::combat::Spell::Bombarda`'s doc).
        Bombarda => "spells_expulso_akb",
        Flipendo => "spells_flipendo_akb",
        Petrificus => "spells_petrificus_akb",
        Disillusionment => "spells_disillusionment_akb",
        AncientFinisher | AncientThrow => "spells_finisherpetrificustotalus_akb",
        // The tools' own banks (`spell_audio_probe`): Crucio's tool posts HL's Imperius events.
        Transformation => "transfiguration_akb",
        Crucio | Imperio => "spells_imperius_akb",
        AvadaKedavra => "spells_avada_kedavra_akb",
        // Utility spells play their own sounds (`utility.rs`); the generic swipe stands in.
        Lumos | Reparo | WingardiumLeviosa | Evanesco | Conjuration => "spells_generic_wand_swipe_akb",
    }
}

#[cfg(test)]
mod spell_bank_tests {
    /// G10: the banks that exist in the install (`assets find _akb.bnk`, 2026-10-18).
    #[test]
    fn spell_banks_are_hl_banks() {
        use shared::combat::Spell::*;
        if std::env::var("OPENHL_SFX_SPELL_BANK_FIX").is_ok_and(|v| v.trim() == "0") {
            return;
        }
        assert_eq!(super::spell_bank(Levioso), "spells_leviosa_akb");
        assert_eq!(super::spell_bank(ArrestoMomentum), "spells_arresto_akb");
        assert_eq!(super::spell_bank(Petrificus), "spells_petrificus_totalus_akb");
        assert_eq!(super::spell_bank(Lumos), "spells_lumos_akb");
        assert_eq!(super::spell_bank(Evanesco), "spells_generic_wand_swipe_akb");
        assert_eq!(super::spell_bank(Glacius), "spells_glacius_akb");
    }
}

/// Protego's own bank — its shield-up/down/deflect events are name-recovered individually
/// (`/Game/WWise/Events/Spells/Protego/**`, confirmed live: 15 of 19 event ids matched real asset
/// leaf names on the first try, see docs/design/sfx.md).
pub const PROTEGO_BANK: &str = "spells_protego_akb";
pub const PROTEGO_ON: &str = "spell_protego_on";
pub const PROTEGO_OFF: &str = "spell_protego_off";
pub const PROTEGO_DEFLECT: &str = "spell_protego_deflect_good";

/// Door/gate open+close bank (every `BP_Door_Template_C` instance shares this one bank per
/// `docs/research/world-objects.md` §5.1; a few named doors — e.g. `interactiveobjects_bp_
/// castledoor_materialize_akb` — have their own and aren't covered by this fallback yet).
pub const DOOR_BANK: &str = "interactiveobjects_bp_door_template_akb";
/// Chests (`BP_HouseChest_C`-shaped) share this bank.
pub const CHEST_BANK: &str = "interactiveobjects_bp_housechest_akb";

/// The front-end scenes bank (ambient front-end sounds; UI clicks use `sfx::ui::MENU_BANK`).
#[allow(dead_code)]
pub const UI_BANK: &str = "ui_frontendscenes_akb";
/// Broom flight wind/engine loop.
pub const BROOM_BANK: &str = "btt_hoverbroom_akb";

/// Floo fast travel (docs/design/floo-map.md): the fireplace ignition (departure) and the
/// whoosh/travel cue (arrival) — confirmed live (`cargo run -p hlassets --example gamedb_schema_probe`
/// / `assets find .bnk`): `interactiveobjects_bp_fasttravel_akb.bnk`, `spells_fast_travel_akb.bnk`.
pub const FLOO_DEPART_BANK: &str = "interactiveobjects_bp_fasttravel_akb";
pub const FLOO_ARRIVE_BANK: &str = "spells_fast_travel_akb";

/// The first `Event` in `bank` (a reasonable "the one obviously relevant sound" fallback for
/// small, single-purpose banks like doors/chests/UI, where the oracle-verified sample runs on
/// footsteps/spells showed 100%/0-error decode and usually just a handful of events).
pub fn first_event(bank: &Bank) -> Option<u32> {
    bank.objects.iter().filter(|(_, o)| matches!(o, Obj::Event(_))).map(|(id, _)| *id).min()
}
