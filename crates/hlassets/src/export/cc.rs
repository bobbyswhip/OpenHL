//! HL's named-character looks (`CustomizableCharacterDefinition`, `/Game/Data/CC/<group>/DA_<id>`):
//! which skeletal pieces make up a named NPC (head, hair, upper body, beard, robe...) and its
//! material overrides. A ghost's look, for example (docs/design/npc-schedules.md "Ghosts"):
//! `DA_ExtraGhostCharacterM1` = head `NPC_AM_GHOExtraGhostCharacterM2_Master`, hair
//! `SK_GHO_M_Hair_GHOHair01_WigTall_Master`, upper `SK_HUM_M_CMBH_DarkWizardVest_Ghost_Headless_Master`,
//! `Ghostify_Opacity` 0.6 and a blue `Skin Base Color Tint`. The one-off ghosts (Fat Friar, Nick)
//! are a single "Head" piece whose mesh is the whole body.

use anyhow::{Context, Result};

use crate::{
    props::Value,
    provider::Provider,
    zen::Object,
};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CharacterLook {
    /// (slot, skeletal mesh package path), in the definition's order.
    pub pieces: Vec<(String, String)>,
    /// Scalar overrides merged over every piece (`Ghostify_Opacity`, `Ghostify_EdgeOpacityPower`...).
    pub scalars: Vec<(String, f32)>,
    /// Vector overrides (`Skin Base Color Tint`...).
    pub vectors: Vec<(String, [f32; 4])>,
    pub scale: f32,
    /// Items that couldn't be resolved, and why (diagnostics).
    pub skipped: Vec<String>,
    /// Each piece's own material overrides (same order as `pieces`): the item's
    /// `ScalarOverrides` / `VectorOverrides` / `TextureOverrides` (texture leaf names) — robe and
    /// house colours, hair dye, skin tone, eye colour.
    pub piece_params: Vec<PieceParams>,
    /// The definition's package path.
    pub path: String,
}

/// One piece's material overrides (see [`CharacterLook::piece_params`]).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PieceParams {
    pub scalars: Vec<(String, f32)>,
    pub vectors: Vec<(String, [f32; 4])>,
    pub textures: Vec<(String, String)>,
}

impl CharacterLook {
    pub fn scalar(&self, name: &str) -> Option<f32> {
        self.scalars.iter().find(|(n, _)| n == name).map(|(_, v)| *v)
    }
    pub fn vector(&self, name: &str) -> Option<[f32; 4]> {
        self.vectors.iter().find(|(n, _)| n == name).map(|(_, v)| *v)
    }
}

/// The main export of `path`, loaded.
fn main_object(p: &Provider, path: &str) -> Result<Object> {
    let h = p.header_by_path(path)?;
    let i = h.main_export().with_context(|| format!("{path}: no main export"))?;
    Object::load(p, h, i)
}

/// Reads one `CustomizableCharacterDefinition` (package path) and resolves each `CharacterPiece`
/// (body items, then the default outfit's items) to its `DefaultMesh`.
pub fn customizable_character(p: &Provider, path: &str) -> Result<CharacterLook> {
    let o = main_object(p, path)?;
    let mut look = CharacterLook { scale: o.props.get("Scale").and_then(|v| if let Value::Float(f) = v { Some(*f) } else { None }).unwrap_or(1.0), ..Default::default() };
    // Body pieces (head, hair, beard) live in `CharacterItems`; clothing (the ghosts' `Upper`
    // dress/vest, robes) in `Outfits["Default"].OutfitItems` (or the first outfit).
    let mut items: Vec<&(Value, Value)> = Vec::new();
    if let Some(Value::Map(m)) = o.props.get("CharacterItems") {
        items.extend(m.iter());
    }
    if let Some(Value::Map(outfits)) = o.props.get("Outfits") {
        let pick = outfits.iter().find(|(k, _)| k.as_name() == Some("Default")).or(outfits.first());
        if let Some(Value::Map(m)) = pick.and_then(|(_, v)| v.as_struct()).and_then(|s| s.get("OutfitItems")) {
            items.extend(m.iter());
        }
    }
    look.path = path.to_owned();
    for (k, v) in items {
        let (Some(slot), Some(item)) = (k.as_name(), v.as_struct()) else { continue };
        let mut pp = PieceParams::default();
        if let Some(Value::Map(m)) = item.get("ScalarOverrides") {
            for (n, x) in m {
                if let (Some(n), Value::Float(f)) = (n.as_name(), x) {
                    look.scalars.push((n.to_owned(), *f));
                    pp.scalars.push((n.to_owned(), *f));
                }
            }
        }
        if let Some(Value::Map(m)) = item.get("VectorOverrides") {
            for (n, x) in m {
                if let (Some(n), Some(c)) = (n.as_name(), x.as_linear_color()) {
                    look.vectors.push((n.to_owned(), c));
                    pp.vectors.push((n.to_owned(), c));
                }
            }
        }
        if let Some(Value::Map(m)) = item.get("TextureOverrides") {
            for (n, x) in m {
                if let (Some(n), Some(i)) = (n.as_name(), x.as_object())
                    && let Some(t) = p.obj_name(o.resolve(p, i))
                {
                    pp.textures.push((n.to_owned(), t));
                }
            }
        }
        let Some(pi) = item.object("CharacterPiece") else {
            look.skipped.push(format!("{slot}: no CharacterPiece"));
            continue;
        };
        let piece_ref = o.resolve(p, pi);
        let Some(piece_path) = p.obj_package_path(piece_ref) else {
            look.skipped.push(format!("{slot}: unresolved piece {piece_ref:?}"));
            continue;
        };
        let piece = match main_object(p, &piece_path) {
            Ok(x) => x,
            Err(e) => {
                look.skipped.push(format!("{slot}: {piece_path}: {e:#}"));
                continue;
            }
        };
        let Some(mi) = piece.props.object("DefaultMesh") else {
            look.skipped.push(format!("{slot}: {piece_path} has no DefaultMesh"));
            continue;
        };
        match p.obj_package_path(piece.resolve(p, mi)) {
            Some(mesh) => {
                look.pieces.push((slot.to_owned(), mesh));
                look.piece_params.push(pp);
            }
            None => look.skipped.push(format!("{slot}: {piece_path}: unresolved DefaultMesh")),
        }
    }
    Ok(look)
}

/// Compact text form for the wire (`shared::net::Npc::look`): `cc;def=<package>;op=<opacity>;tint=r,g,b;<mesh>;<mesh>...`
/// with mesh package leaf names. Parsed by [`parse_wire`].
pub fn to_wire(look: &CharacterLook) -> String {
    let mut s = String::from("cc");
    if !look.path.is_empty() {
        s.push_str(&format!(";def={}", look.path));
    }
    if let Some(o) = look.scalar("Ghostify_Opacity") {
        s.push_str(&format!(";op={o:.3}"));
    }
    if let Some(c) = look.vector("Skin Base Color Tint") {
        s.push_str(&format!(";tint={:.3},{:.3},{:.3}", c[0], c[1], c[2]));
    }
    for (_, m) in &look.pieces {
        s.push(';');
        s.push_str(m.rsplit('/').next().unwrap_or(m));
    }
    s
}

/// The definition package a wire string names (`def=`), for the client to read the pieces'
/// material overrides itself from the install (they'd make the wire string kilobytes long).
pub fn wire_def(s: &str) -> Option<&str> {
    s.strip_prefix("cc;")?.split(';').find_map(|p| p.strip_prefix("def="))
}

/// What [`to_wire`] wrote: (mesh leaf names, ghost opacity, tint). A plain mesh name (no `cc;`
/// prefix) is one piece with no overrides.
pub fn parse_wire(s: &str) -> (Vec<String>, Option<f32>, Option<[f32; 3]>) {
    let Some(rest) = s.strip_prefix("cc;").or_else(|| (s == "cc").then_some("")) else { return (vec![s.to_owned()], None, None) };
    let (mut meshes, mut op, mut tint) = (vec![], None, None);
    for part in rest.split(';').filter(|x| !x.is_empty()) {
        if part.starts_with("def=") {
            continue;
        }
        if let Some(v) = part.strip_prefix("op=") {
            op = v.parse().ok();
        } else if let Some(v) = part.strip_prefix("tint=") {
            let c: Vec<f32> = v.split(',').filter_map(|x| x.parse().ok()).collect();
            if c.len() == 3 {
                tint = Some([c[0], c[1], c[2]]);
            }
        } else {
            meshes.push(part.to_owned());
        }
    }
    (meshes, op, tint)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_round_trip() {
        let look = CharacterLook {
            pieces: vec![("Head".into(), "/Game/A/NPC_Head".into()), ("Hair".into(), "/Game/B/SK_Hair".into())],
            scalars: vec![("Ghostify_Opacity".into(), 0.6)],
            vectors: vec![("Skin Base Color Tint".into(), [0.28, 0.4, 0.47, 1.0])],
            scale: 1.0,
            ..Default::default()
        };
        let w = to_wire(&look);
        assert_eq!(w, "cc;op=0.600;tint=0.280,0.400,0.470;NPC_Head;SK_Hair");
        let (m, op, t) = parse_wire(&w);
        assert_eq!(m, vec!["NPC_Head".to_owned(), "SK_Hair".to_owned()]);
        assert_eq!(op, Some(0.6));
        assert!(t.is_some_and(|t| (t[0] - 0.28).abs() < 1e-3));
        assert_eq!(parse_wire("SK_Ghost_FatFriar_Master").0, vec!["SK_Ghost_FatFriar_Master".to_owned()]);
        let named = CharacterLook { path: "/Game/Data/CC/Student/DA_X".into(), ..look };
        let w = to_wire(&named);
        assert_eq!(wire_def(&w), Some("/Game/Data/CC/Student/DA_X"));
        assert_eq!(parse_wire(&w).0, vec!["NPC_Head".to_owned(), "SK_Hair".to_owned()]);
        assert_eq!(wire_def("SK_Ghost_FatFriar_Master"), None);
    }
}
