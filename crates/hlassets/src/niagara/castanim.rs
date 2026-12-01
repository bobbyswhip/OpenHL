//! Which animation HL plays for a spell cast and for its hit reactions, read from HL's own data
//! (docs/design/spell-vfx.md §"Cast and hit animations"):
//!
//! ```text
//! spell tool CDO (BP_*Spell) ── ExecutionClassMap["Default" | "Flourish"] ──► ABL_* ability
//!    (no entry: the generic wand-cast abilities, ABL_WandCast / ABL_WandCast_LightCombo1)
//! ABL_* ── AblPlayAnimationArchitectTask.m_AnimationTags ──► "AA.AnimPlayerName.<X>"
//! AnimationArchitect assets (ADA_Student_Male, ADA_Human, ...) ── ConnectionArray
//!    [GameplayTags ∋ tag] ── AssetProxies[0].AnimationAsset ──► /Game/Animation/Human/<anim>
//! ```
//!
//! Reactions use the same AnimationArchitect tables; the tag per spell comes from the
//! reaction a spell causes (HL's own `Hit*` / `Rct*` player names, see [`reaction_tag`]).

use anyhow::{Context, Result};

use crate::props::{Properties, Value};
use crate::provider::Provider;
use crate::zen::Object;

/// The AnimationArchitect tables a player avatar resolves through, most specific first.
pub const AVATAR_ADA: [&str; 4] = [
    "/Game/Data/AnimationArchitect/Human/UnrealAssets/ADA_Student_Male",
    "/Game/Data/AnimationArchitect/Human/UnrealAssets/ADA_Student_Female",
    "/Game/Data/AnimationArchitect/Human/UnrealAssets/ADA_Human",
    "/Game/Data/AnimationArchitect/Human/UnrealAssets/ADA_Reactions",
];

/// Generic casts when a tool names no ability of its own.
pub const GENERIC_CAST: &str = "/Game/Pawn/Student/Abilities/Attacks/ABL_WandCast";
pub const GENERIC_BASIC: &str = "/Game/Pawn/Student/Abilities/Attacks/ABL_WandCast_LightCombo1";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CastAnim {
    /// The ability package played (`ABL_*`).
    pub ability: String,
    /// Its AnimationArchitect tags.
    pub tags: Vec<String>,
    /// The animation asset (package path) the first resolvable tag maps to.
    pub anim: Option<String>,
}

fn package_of(path: &str) -> String {
    path.split('.').next().unwrap_or(path).to_owned()
}

fn main_props(p: &Provider, pkg: &str) -> Result<(Object, std::sync::Arc<crate::zen::PackageHeader>)> {
    let h = p.header_by_path(pkg)?;
    let i = h.main_export().context("no exports")?;
    Ok((Object::load(p, h.clone(), i)?, h))
}

/// A spell tool's ability for the cast: `ExecutionClassMap["Default"]`, else `["Flourish"]`.
pub fn tool_ability(p: &Provider, tool: &str) -> Result<Option<String>> {
    let h = p.header_by_path(tool)?;
    let cdo = (0..h.exports.len()).find(|&i| h.exports[i].is_cdo()).context("no class default object")?;
    let o = Object::load(p, h.clone(), cdo)?;
    let Some(Value::Map(entries)) = o.props.get("ExecutionClassMap") else { return Ok(None) };
    let find = |key: &str| {
        entries.iter().find_map(|(k, v)| {
            let name = k.as_name()?;
            if !name.eq_ignore_ascii_case(key) {
                return None;
            }
            let i = v.as_object().filter(|i| *i != 0)?;
            p.obj_package_path(o.resolve(p, i)).map(|s| package_of(&s))
        })
    };
    Ok(find("Default").or_else(|| find("Flourish")))
}

/// The AnimationArchitect tags an ability's animation task plays.
pub fn ability_tags(p: &Provider, ability: &str) -> Result<Vec<String>> {
    let h = p.header_by_path(&package_of(ability))?;
    let mut tags = vec![];
    for i in 0..h.exports.len() {
        if p.class_name(&h, i) != "AblPlayAnimationArchitectTask" {
            continue;
        }
        let o = Object::load(p, h.clone(), i)?;
        if let Some(Value::Names(n)) = o.props.get("m_AnimationTags") {
            for t in n {
                if !tags.contains(t) {
                    tags.push(t.clone());
                }
            }
        }
    }
    Ok(tags)
}

/// One AnimationArchitect table: tag → animation asset package.
#[derive(Clone, Debug, Default)]
pub struct AnimTable(pub Vec<(Vec<String>, String)>);

impl AnimTable {
    pub fn load(p: &Provider, ada: &str) -> Result<AnimTable> {
        let (o, h) = main_props(p, ada)?;
        let mut out = vec![];
        for c in o.props.array("ConnectionArray").unwrap_or(&[]).iter().filter_map(Value::as_struct) {
            let tags = match c.get("GameplayTags") {
                Some(Value::Names(n)) => n.clone(),
                _ => continue,
            };
            let asset = c.array("AssetProxies").unwrap_or(&[]).iter().filter_map(Value::as_struct).find_map(|a: &Properties| {
                let i = a.object("AnimationAsset").filter(|i| *i != 0)?;
                p.obj_package_path(p.resolve_package_index(&h, i))
            });
            if let Some(a) = asset {
                out.push((tags, package_of(&a)));
            }
        }
        Ok(AnimTable(out))
    }
    /// The asset whose connection is keyed by exactly `tag` (else the first one containing it).
    pub fn find(&self, tag: &str) -> Option<&str> {
        self.0.iter().find(|(t, _)| t.len() == 1 && t[0] == tag).or_else(|| self.0.iter().find(|(t, _)| t.iter().any(|x| x == tag))).map(|(_, a)| a.as_str())
    }
}

/// The avatar tables ([`AVATAR_ADA`]), loaded once by the caller.
pub fn avatar_tables(p: &Provider) -> Vec<AnimTable> {
    AVATAR_ADA.iter().filter_map(|a| AnimTable::load(p, a).ok()).collect()
}

pub fn resolve_tag<'a>(tables: &'a [AnimTable], tag: &str) -> Option<&'a str> {
    tables.iter().find_map(|t| t.find(tag))
}

/// The cast animation of a spell tool (`basic` = the basic-cast tool, which HL plays as a
/// light combo strike).
pub fn cast_animation(p: &Provider, tables: &[AnimTable], tool: &str, basic: bool) -> Result<CastAnim> {
    let ability = match tool_ability(p, tool)? {
        Some(a) => a,
        None if basic => GENERIC_BASIC.to_owned(),
        None => GENERIC_CAST.to_owned(),
    };
    let tags = ability_tags(p, &ability)?;
    let anim = tags.iter().find_map(|t| resolve_tag(tables, t)).map(str::to_owned);
    Ok(CastAnim { ability, tags, anim })
}

/// HL's AnimationArchitect player name for the reaction a spell causes on its target.
pub fn reaction_tag(spell_key: &str) -> &'static str {
    match spell_key {
        "Levioso" => "AA.AnimPlayerName.HitLevioso_Start",
        "Petrificus" => "AA.AnimPlayerName.HitPetrificus_Start",
        "Stupefy" | "Bombarda" | "Confringo" | "Depulso" | "Descendo" | "AncientFinisher" => "AA.AnimPlayerName.HitKnockDown_Fwd",
        "Flipendo" => "AA.AnimPlayerName.HitSplat_Fwd",
        "Expelliarmus" | "Diffindo" | "Incendio" | "Glacius" => "AA.AnimPlayerName.HitStumble_Fwd",
        _ => "AA.AnimPlayerName.HitSmall",
    }
}
