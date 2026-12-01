//! `UDataTable` rows: after the table's own tagged properties, `i32` row count,
//! then per row its `FName` and the row struct's tagged properties.
//!
//! Reference: UE 4.27 `UDataTable::LoadStructData` (Apache-2.0 CUE4Parse `UDataTable`),
//! reimplemented.

use anyhow::{Context, Result};

use crate::props::{Properties, read_fname, read_tagged};
use crate::provider::Provider;
use crate::reader::Reader;
use crate::zen::Object;

/// Every row of the data table in `path`: (row name, row properties).
pub fn rows(p: &Provider, path: &str) -> Result<Vec<(String, Properties)>> {
    let h = p.header_by_path(path)?;
    let idx = h.main_export().context("data table has no exports")?;
    let o = Object::load(p, h.clone(), idx)?;
    let mut r = Reader::at(&o.bytes, o.native_pos);
    let n = r.count(8)?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let name = read_fname(&mut r, &h.names)?;
        let props = read_tagged(&mut r, &h.names).with_context(|| format!("row {name}"))?;
        out.push((name, props));
    }
    Ok(out)
}
