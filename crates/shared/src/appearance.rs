//! M4 character appearance (docs/design/M4-customization.md, research
//! `customization-voices-seasons.md` Part A): what the creator edits, the renderer
//! builds and the network replicates (once / on change, via `shared::net`).
//!
//! Every id is **ours**, assigned by the client's avatar catalog (hlconv `avatar`
//! → `catalog.json`): a 1-based position in that category's per-gender list,
//! sorted by HL row name (`HairMale014`, `GA_Outfit_003`...), so it is stable for
//! a game build. `0` always means "none" (or, for the required picks, "the
//! gender's first option"). Nothing here knows about meshes or textures; the
//! client resolves ids through the catalog and clamps unknown ones.
//!
//! Size: postcard (lightyear's wire format) encodes this in ~60-70 bytes; see
//! the `serialized_size` test.

use bevy::prelude::*;
use serde::{Deserialize, Serialize};

/// Body mesh set (HL `EGenderEnum`). Independent of pronoun and voice, as in HL.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Gender {
    #[default]
    Male,
    Female,
}

impl Gender {
    /// The catalog's key for this gender's option lists.
    pub fn key(self) -> &'static str {
        match self {
            Gender::Male => "male",
            Gender::Female => "female",
        }
    }
}

/// HL `EGenderPronoun`: flavour only (dialogue), no render effect.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Pronoun {
    #[default]
    HeHim,
    SheHer,
    TheyThem,
}

/// HL `EGenderVoice`: picks the `playermale` / `playerfemale` VO bank.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum VoiceGender {
    #[default]
    Male,
    Female,
}

/// Hogwarts house: selects the gear's per-house material params (robe colours...).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum House {
    #[default]
    Gryffindor,
    Hufflepuff,
    Ravenclaw,
    Slytherin,
}

impl House {
    pub const ALL: [House; 4] = [House::Gryffindor, House::Hufflepuff, House::Ravenclaw, House::Slytherin];
    /// The catalog's key (`gear.<id>.<gender>.items.<item>.house.<key>`).
    pub fn key(self) -> &'static str {
        match self {
            House::Gryffindor => "gryffindor",
            House::Hufflepuff => "hufflepuff",
            House::Ravenclaw => "ravenclaw",
            House::Slytherin => "slytherin",
        }
    }
}

/// One face-marking layer: HL's head material has exactly four overlay slots, each
/// filled by one `FACEMARKING<n>` preset (0 = complexion base, 1 = freckles /
/// redness, 2 = features: scars, moles, 3 = makeup mask).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Marking {
    /// 1-based preset in `FACEMARKING<layer>` for the gender; 0 = layer off.
    pub id: u8,
    /// 0..=255 → 0..1 multiplier on the preset's own opacity.
    pub opacity: u8,
}

/// Gear slots, in `Appearance::gear` order (DB `GearSlotTypes`).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GearSlot {
    Head,
    Face,
    Neck,
    Back,
    Hand,
    Outfit,
}

impl GearSlot {
    pub const ALL: [GearSlot; 6] = [GearSlot::Head, GearSlot::Face, GearSlot::Neck, GearSlot::Back, GearSlot::Hand, GearSlot::Outfit];
    /// The catalog's `gear.<id>.slot` value.
    pub fn key(self) -> &'static str {
        match self {
            GearSlot::Head => "Head",
            GearSlot::Face => "Face",
            GearSlot::Neck => "Neck",
            GearSlot::Back => "Back",
            GearSlot::Hand => "Hand",
            GearSlot::Outfit => "Outfit",
        }
    }
}

/// Makeup colour channels, in `Appearance::makeup` order (`MAKEUP_*` categories).
pub const MAKEUP_CATEGORIES: [&str; 4] = ["MAKEUP_BLUSH", "MAKEUP_EYELINER", "MAKEUP_EYESHADOW", "MAKEUP_LIP"];
/// Face-marking layers, in `Appearance::markings` order.
pub const MARKING_CATEGORIES: [&str; 4] = ["FACEMARKING0", "FACEMARKING1", "FACEMARKING2", "FACEMARKING3"];
/// Dye channels per gear slot: overrides for the item's cloth-swatch regions 1..=4
/// (HL numbers a garment's main fabrics first).
pub const DYE_CHANNELS: usize = 4;

/// A character's look. Replicated on change (M3), saved by the creator as RON
/// (`%LOCALAPPDATA%\OpenHL\characters\<name>.ron`), built by the client's
/// `appearance` module for every character (local, remote, NPC).
#[derive(Component, Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Appearance {
    pub gender: Gender,
    /// `DT_AvatarFullbodyPresets` row this look started from (1-based within the
    /// gender; 0 = none). Informational: the fields below are authoritative.
    pub body_preset: u8,
    /// HEADSTYLE: the head mesh (face shape comes only from this; HL has no morphs).
    pub head: u8,
    /// SKINCOLOR: head + arms skin texture set.
    pub skin: u8,
    /// EYECOLOR (iris colours). HL has no separate eye-shape pick: eye shape is the head.
    pub eye_color: u8,
    /// EYEBROWSHAPE / EYEBROWCOLOR.
    pub brow_shape: u8,
    pub brow_color: u8,
    /// HAIRSTYLE (mesh) / HAIRCOLOR (root, tip, dye colours + painted hair cap).
    pub hair_style: u8,
    pub hair_color: u8,
    /// FACEMARKING0..3: complexion, freckles, features (scars/moles), makeup mask.
    pub markings: [Marking; 4],
    /// MAKEUP_BLUSH / _EYELINER / _EYESHADOW / _LIP colour presets (0 = none).
    pub makeup: [u8; 4],
    pub pronoun: Pronoun,
    pub voice: VoiceGender,
    /// HL's `CurrentVoicePitch`: a small signed offset, -10..=10.
    pub voice_pitch: i8,
    /// 1-based index into the catalog's `heritage` list (0 = unset). Cosmetic flag.
    pub heritage: u8,
    pub house: House,
    /// Per [`GearSlot::ALL`]: 1-based gear appearance (catalog `gear`, filtered
    /// to that slot, sorted by GA id); 0 = nothing (Outfit falls back to the
    /// school uniform). Glasses are ordinary `Face` gear.
    pub gear: [u16; 6],
    /// Per gear slot, per dye channel ([`DYE_CHANNELS`]): 1-based index into the
    /// catalog's `dyes` palette (a low/high tint pair); 0 = the item's own colour.
    pub dyes: [[u8; DYE_CHANNELS]; 6],
    /// Stream G: the character's wand (HL's wand creator; `crate::wands`). Chosen at character
    /// creation, changed at Ollivanders; a handle needs its `Recipe_Wand*` (the server checks).
    pub wand: crate::wands::WandLook,
    /// Stream G: the equipped broom (`crate::brooms` wire id; 0 = the flying-class broom). Only a
    /// broom the character owns (the server checks).
    pub broom: u8,
    /// Stream G: the broom upgrade tier applied (0..=3, HL's `Broom_Upgrade1..3`; owned recipes only).
    pub broom_tier: u8,
    /// The character's family (`crate::bloodline` id; 0 = none yet). The server sets it from the character's
    /// name: a client's value is never kept.
    #[serde(default)]
    pub family: u8,
    /// Flying points (`crate::bloodline::Attr::Flying`), set by the server: broom speed, read by the flight
    /// step on both sides.
    #[serde(default)]
    pub flying: u8,
}

impl Default for Appearance {
    /// A male student with the gender's first options and the school uniform.
    fn default() -> Self {
        Self {
            gender: Gender::Male,
            body_preset: 1,
            head: 1,
            skin: 1,
            eye_color: 1,
            brow_shape: 1,
            brow_color: 1,
            hair_style: 1,
            hair_color: 1,
            markings: [Marking::default(); 4],
            makeup: [0; 4],
            pronoun: Pronoun::HeHim,
            voice: VoiceGender::Male,
            voice_pitch: 0,
            heritage: 0,
            house: House::Gryffindor,
            gear: [0; 6],
            dyes: [[0; DYE_CHANNELS]; 6],
            wand: crate::wands::WandLook::default(),
            broom: 0,
            broom_tier: 0,
            family: 0,
            flying: 0,
        }
    }
}

impl Appearance {
    /// The gear id in `slot`.
    pub fn gear(&self, slot: GearSlot) -> u16 {
        self.gear[slot as usize]
    }
    pub fn set_gear(&mut self, slot: GearSlot, id: u16) {
        self.gear[slot as usize] = id;
    }
    pub fn dyes(&self, slot: GearSlot) -> [u8; DYE_CHANNELS] {
        self.dyes[slot as usize]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serialized_size() {
        // Worst case: every field set to a large value.
        let a = Appearance {
            gender: Gender::Female,
            body_preset: 15,
            head: 15,
            skin: 24,
            eye_color: 25,
            brow_shape: 20,
            brow_color: 32,
            hair_style: 52,
            hair_color: 32,
            markings: [Marking { id: 13, opacity: 255 }; 4],
            makeup: [10; 4],
            pronoun: Pronoun::TheyThem,
            voice: VoiceGender::Female,
            voice_pitch: -10,
            heritage: 4,
            house: House::Slytherin,
            gear: [465; 6],
            dyes: [[255; DYE_CHANNELS]; 6],
            wand: crate::wands::WandLook { tip: 24, handle: 42, wood: 38, core: 3, length: 23, flex: 20 },
            broom: 19,
            broom_tier: 3,
            family: 0,
            flying: 0,
        };
        let bytes = postcard::to_allocvec(&a).expect("postcard");
        let dflt = postcard::to_allocvec(&Appearance::default()).expect("postcard");
        println!("Appearance postcard size: worst {} bytes, default {} bytes", bytes.len(), dflt.len());
        assert!(bytes.len() <= 96, "{} bytes", bytes.len());
        assert_eq!(postcard::from_bytes::<Appearance>(&bytes).expect("roundtrip"), a);
    }

    /// Stream G: a look saved before the wand / broom fields (store JSON, creator RON) still loads,
    /// with HL's default wand and the flying-class broom.
    #[test]
    #[cfg(feature = "net")] // serde_json comes with `net`
    fn old_saved_looks_load_with_default_wand_and_broom() {
        let mut v = serde_json::to_value(Appearance::default()).expect("json");
        let m = v.as_object_mut().expect("object");
        m.remove("wand");
        m.remove("broom");
        m.remove("broom_tier");
        let a: Appearance = serde_json::from_value(v).expect("old look");
        assert_eq!(a.wand, crate::wands::WandLook::default());
        assert_eq!((a.broom, a.broom_tier), (0, 0));
        let with = Appearance { wand: crate::wands::WandLook { tip: 3, handle: 7, wood: 2, core: 1, length: 5, flex: 9 }, broom: 4, broom_tier: 1, ..Appearance::default() };
        let back: Appearance = serde_json::from_str(&serde_json::to_string(&with).expect("json")).expect("parse");
        assert_eq!(back, with);
    }
}
