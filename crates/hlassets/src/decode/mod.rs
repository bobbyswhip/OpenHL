//! Per-asset-type decoders: package bytes → plain, engine-neutral structs.
//!
//! - [`texture`]: `UTexture2D` format, size, sRGB and every mip's bytes.
//! - [`staticmesh`]: `UStaticMesh` LOD render data, sections, slots, bounds.
//! - [`level`]: umaps → placed instances (placement chains, ISM/HISM/foliage), lights.
//! - [`material`]: material-instance parameter chains.
//! - [`font`]: `UFont` / `UFontFace` → the TTF/OTF bytes (UI text).
//! - [`datatable`]: `UDataTable` rows (e.g. the UI colour table).
//! - [`bcn`]: lossless BCn repacks + hlconv's encoders (texture variants).
//! - [`math`]: UE-space math and the one UE → glTF conversion.

pub mod acl;
pub mod anim;
// Hair / dress / hat dangle bones (AnimBP AnimDynamics nodes; client::animdyn).
pub mod animdyn;
pub mod bc6h;
pub mod bc7;
pub mod bcn;
pub mod bulk;
// Cables at rest (docs/design/asset-gaps.md).
pub mod cablemesh;
// Robe / coat Chaos clothing (client::animdyn::cloth).
pub mod cloth;
pub mod datatable;
pub mod font;
// Permanent boundaries vs run-time gates / light cards (docs/design/asset-gaps.md).
pub mod gates;
pub mod landscape_grass;
pub mod level;
pub mod loc;
pub mod material;
pub mod math;
pub mod mpc;
pub mod skeletalmesh;
pub mod skeleton;
// Bent spline-mesh segments (docs/design/asset-gaps.md).
pub mod splinemesh;
pub mod staticmesh;
pub mod texture;
pub mod umg;
