//! `MaterialParameterCollection` defaults — HL's global environment driver
//! `MP_EnvironmentalGlobals` (docs/design/M4d-seasons.md): season index and flags,
//! per-season blend weights, weather, day/night and sun/moon parameters.

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::props::Value;
use crate::provider::Provider;
use crate::zen::{ObjRef, Object};

/// A collection's parameters with their default values.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Collection {
    pub path: String,
    pub scalars: BTreeMap<String, f32>,
    pub vectors: BTreeMap<String, [f32; 4]>,
}

/// Reads a MaterialParameterCollection package (`ScalarParameters` / `VectorParameters`).
pub fn read(p: &Provider, path: &str) -> Result<Collection> {
    let h = p.header_by_path(path)?;
    let i = h.main_export().context("no exports")?;
    let o = Object::load_ref(p, ObjRef::Export { pkg: h.id, index: i as u32 })?;
    let mut c = Collection { path: h.path.clone(), ..Default::default() };
    for v in o.props.array("ScalarParameters").unwrap_or(&[]).iter().filter_map(Value::as_struct) {
        if let Some(n) = v.name("ParameterName") {
            c.scalars.insert(n.to_owned(), v.f32("DefaultValue").unwrap_or(0.0));
        }
    }
    for v in o.props.array("VectorParameters").unwrap_or(&[]).iter().filter_map(Value::as_struct) {
        if let Some(n) = v.name("ParameterName") {
            c.vectors.insert(n.to_owned(), v.get("DefaultValue").and_then(Value::as_linear_color).unwrap_or([0.0; 4]));
        }
    }
    Ok(c)
}

/// `MP_EnvironmentalGlobals` (found by name: it lives in the EnvironmentalGlobals plugin).
pub fn environmental_globals(p: &Provider) -> Result<Collection> {
    let path = p
        .packages()
        .find(|(_, path, _)| path.rsplit('/').next().is_some_and(|n| n.eq_ignore_ascii_case("MP_EnvironmentalGlobals")))
        .map(|(_, path, _)| path.to_owned())
        .context("MP_EnvironmentalGlobals not found")?;
    read(p, &path)
}
