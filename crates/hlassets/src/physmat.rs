//! Physical material of a material (instance) by name, for footsteps on static-mesh floors
//! (`client::world::floors`): HL keeps `PhysMaterial` on the material (`MI_HW_StoneFloor_*` ->
//! `DA_Stone_PPM`), inherited down the instance `Parent` chain. Names are resolved to package
//! paths through one index of the install's `/Game` packages (built once, ~200k names).

use std::collections::HashMap;

use crate::provider::Provider;
use crate::zen::{ObjRef, Object};

/// Lower-cased short name -> package path, for material-like packages (`MI_*`, `M_*`, `MM_*`, `MPMI_*`, ...).
pub struct NameIndex {
    by_name: HashMap<String, String>,
}

impl NameIndex {
    pub fn build(p: &Provider) -> NameIndex {
        let mut by_name = HashMap::new();
        for (_, path, _) in p.packages() {
            let Some(leaf) = path.rsplit('/').next() else { continue };
            let l = leaf.as_bytes();
            // Material-ish prefixes: M_, MI_, MM_, MF_ (functions carry none), MPMI_.
            if l.len() > 2 && (l.starts_with(b"M_") || l.starts_with(b"MI_") || l.starts_with(b"MM_") || l.starts_with(b"MPMI_") || l.starts_with(b"MIC_")) {
                by_name.entry(leaf.to_ascii_lowercase()).or_insert_with(|| path.to_owned());
            }
        }
        NameIndex { by_name }
    }

    pub fn len(&self) -> usize {
        self.by_name.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_name.is_empty()
    }

    pub fn path(&self, name: &str) -> Option<&str> {
        self.by_name.get(&name.to_ascii_lowercase()).map(String::as_str)
    }
}

/// `DA_Stone_PPM` -> `Stone`.
fn short(n: &str) -> String {
    n.strip_prefix("DA_").unwrap_or(n).strip_suffix("_PPM").unwrap_or(n).to_owned()
}

/// The short physical-material name of the material called `name` (e.g. `Stone`, `WoodCreaky`),
/// following `Parent` links up to 6 levels; `None` when none is set.
pub fn material_physmat(p: &Provider, idx: &NameIndex, name: &str) -> Option<String> {
    let mut path = idx.path(name)?.to_owned();
    for _ in 0..6 {
        let h = p.header_by_path(&path).ok()?;
        let i = h.main_export()?;
        let o = Object::load_ref(p, ObjRef::Export { pkg: h.id, index: i as u32 }).ok()?;
        if let Some(pm) = o.props.object("PhysMaterial") {
            let r = o.resolve(p, pm);
            if let Some(n) = p.obj_name(r) {
                return Some(short(&n));
            }
        }
        let parent = o.resolve(p, o.props.object("Parent")?);
        path = p.obj_package_path(parent)?;
    }
    None
}

#[cfg(test)]
mod tests {
    #[test]
    fn short_names() {
        assert_eq!(super::short("DA_Stone_PPM"), "Stone");
        assert_eq!(super::short("DA_WoodCreakyWet_PPM"), "WoodCreakyWet");
        assert_eq!(super::short("Other"), "Other");
    }
}
