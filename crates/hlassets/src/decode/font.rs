//! `UFont` (composite font) and `UFontFace` → the TrueType / OpenType bytes the
//! game draws its UI with.
//!
//! - A `UFont`'s `CompositeFont.DefaultTypeface.Fonts` lists named faces
//!   (`Font`, `Body`, `BodyItalic`, ...); each `FFontData` points at a `UFontFace`
//!   (see `props`' native `FontData` struct).
//! - A cooked `UFontFace` with the default streaming policy keeps its data outside
//!   the package: the cooker writes it next to the package as `<package>.ufont`
//!   (`UFontFace::GetCookedFilename`), which in HL lives in the legacy paks. That
//!   file is the raw font. An inline face (`EFontLoadingPolicy::Inline`) carries
//!   an `FFontFaceData` (`TArray<uint8>`) after its properties instead.
//!
//! Reference: UE 4.27 `UFontFace::Serialize` / `FFontFaceData::Serialize`, CUE4Parse
//! `UFontFace` (Apache-2.0), reimplemented.

use anyhow::{Context, Result, bail};

use crate::props::Value;
use crate::provider::Provider;
use crate::reader::Reader;
use crate::zen::Object;

/// A composite font's default typeface: (face name, `UFontFace` package path), in order.
pub fn typefaces(p: &Provider, font_path: &str) -> Result<Vec<(String, String)>> {
    let h = p.header_by_path(font_path)?;
    let idx = h.main_export().context("font has no exports")?;
    let o = Object::load(p, h.clone(), idx)?;
    let composite = o.props.strukt("CompositeFont").context("no CompositeFont")?;
    let fonts = composite.strukt("DefaultTypeface").and_then(|t| t.array("Fonts")).context("no DefaultTypeface.Fonts")?;
    let mut out = vec![];
    for f in fonts {
        let Some(s) = f.as_struct() else { continue };
        let name = s.name("Name").unwrap_or_default().to_owned();
        let Some(Value::Struct { props, .. }) = s.get("Font") else { continue };
        let Some(face) = props.object("FontFaceAsset").filter(|i| *i != 0) else { continue };
        let r = p.resolve_package_index(&h, face);
        if let Some(path) = p.obj_package_path(r) {
            out.push((name, path));
        }
    }
    Ok(out)
}

/// The font file (TTF/OTF) of a `UFontFace` package.
pub fn face_bytes(p: &Provider, face_path: &str) -> Result<Vec<u8>> {
    let h = p.header_by_path(face_path)?;
    let idx = h.main_export().context("font face has no exports")?;
    let o = Object::load(p, h.clone(), idx)?;
    // Inline data: bCooked (bool32) then FFontFaceData's TArray<uint8>.
    if o.bytes.len() > o.native_pos + 8 {
        let mut r = Reader::at(&o.bytes, o.native_pos);
        if r.bool32().unwrap_or(false)
            && let Ok(n) = r.count(1)
            && n > 12
            && let Ok(data) = r.take(n)
            && is_font(data)
        {
            return Ok(data.to_vec());
        }
    }
    // Streamed: `<package>.ufont` next to the package.
    let cooked = format!("{}.ufont", h.path);
    let data = p.read_pak_file(&cooked).with_context(|| format!("reading {cooked}"))?;
    if !is_font(&data) {
        bail!("{cooked} is not a TrueType/OpenType font ({} bytes)", data.len());
    }
    Ok(data)
}

/// The bytes of a composite font's face called `name` (`Font`, `Body`, ...), else its first face.
pub fn font_bytes(p: &Provider, font_path: &str, name: Option<&str>) -> Result<(String, Vec<u8>)> {
    let faces = typefaces(p, font_path)?;
    let pick = name
        .and_then(|n| faces.iter().find(|(f, _)| f.eq_ignore_ascii_case(n)))
        .or_else(|| faces.first())
        .with_context(|| format!("{font_path} has no typefaces"))?;
    Ok((pick.1.clone(), face_bytes(p, &pick.1)?))
}

/// sfnt magic: TrueType 1.0, `OTTO` (CFF), `true`, or a collection (`ttcf`).
pub fn is_font(b: &[u8]) -> bool {
    b.len() > 12 && matches!(&b[..4], [0, 1, 0, 0] | b"OTTO" | b"true" | b"ttcf")
}
