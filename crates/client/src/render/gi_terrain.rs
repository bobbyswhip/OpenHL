//! Landscape height grid for the GI bake (`gi.rs`).
//!
//! Terrain colliders only exist within ~150 m of the focus and foliage has none,
//! so the bake cannot see the valleys through physics. Instead it reads the
//! exported landscape heights (`terrain.json` + `terrain_heights.bin`, the same
//! files the terrain renderer streams; docs/design/M2.5-terrain-format.md)
//! straight from the level dir: `<dir>/terrain.json` and every
//! `<dir>/regions/*/*/terrain.json`, keeping only components that overlap the
//! requested rectangle. They are rasterised into a max-height grid (`CELL`
//! spacing) plus a coarse max grid (`COARSE`×`CELL`) used to skip empty air
//! while marching rays. Visibility-layer holes (caves) are ignored.
//!
//! Read-only: nothing here touches the terrain module's state or files.

use std::{
    fs::File,
    hash::{Hash, Hasher},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

use bevy::prelude::*;

use crate::terrain::data::TerrainJson;

/// Content hash of a file's bytes (cache keys: content, not path metadata).
fn content_hash(bytes: &[u8]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

/// Height grid spacing (m).
pub const CELL: f32 = 4.0;
/// Coarse max-grid block, in cells.
const COARSE: usize = 8;

pub struct HeightGrid {
    min: Vec2,
    nx: usize,
    nz: usize,
    /// Max terrain height per cell (`NEG_INFINITY` = no landscape).
    h: Vec<f32>,
    coarse: Vec<f32>,
    cnx: usize,
    cnz: usize,
    /// Highest terrain point in the grid.
    top: f32,
    pub components: usize,
}

/// All landscape layer files below a level dir, each with a content hash for cache
/// keys (`gi.rs::cache_key`): the file's own bytes plus, for a `terrain.json`, its
/// paired `terrain_heights.bin` (the heights actually baked; `add_file` above).
/// Content, not path metadata, so a same-bytes rewrite of the runtime cache (every
/// launch in `--direct` mode, or a format-version bump) still hits `gi_bake.bin`.
pub fn layer_files(dir: &Path) -> Vec<(PathBuf, u64)> {
    let mut out = vec![];
    let mut push = |p: PathBuf| {
        let Ok(bytes) = std::fs::read(&p) else { return };
        out.push((p.clone(), content_hash(&bytes)));
        if let Ok(json) = serde_json::from_slice::<TerrainJson>(&bytes) {
            let hp = p.parent().unwrap_or(Path::new(".")).join(&json.heights_file);
            if let Ok(hb) = std::fs::read(&hp) {
                let hash = content_hash(&hb);
                out.push((hp, hash));
            }
        }
    };
    push(dir.join("terrain.json"));
    if let Ok(regions) = std::fs::read_dir(dir.join("regions")) {
        let mut regions: Vec<_> = regions.flatten().map(|e| e.path()).collect();
        regions.sort();
        for r in regions {
            if let Ok(tiers) = std::fs::read_dir(&r) {
                let mut tiers: Vec<_> = tiers.flatten().map(|e| e.path()).collect();
                tiers.sort();
                for t in tiers {
                    push(t.join("terrain.json"));
                }
            }
        }
    }
    out
}

/// A landscape layer file `HeightGrid::build` parses (`terrain.json`), not a paired heights blob.
fn is_layer_json(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case("json"))
}

impl HeightGrid {
    /// Rasterises every landscape component overlapping `[lo, hi]` (world XZ).
    /// `None` if there is no landscape there.
    pub fn build(files: &[PathBuf], lo: Vec2, hi: Vec2) -> Option<HeightGrid> {
        let nx = ((hi.x - lo.x) / CELL).ceil().max(1.0) as usize;
        let nz = ((hi.y - lo.y) / CELL).ceil().max(1.0) as usize;
        let mut g = HeightGrid {
            min: lo,
            nx,
            nz,
            h: vec![f32::NEG_INFINITY; nx * nz],
            coarse: vec![],
            cnx: nx.div_ceil(COARSE),
            cnz: nz.div_ceil(COARSE),
            top: f32::NEG_INFINITY,
            components: 0,
        };
        // `layer_files` also lists each paired `terrain_heights.bin` (for the cache hash only);
        // `add_file` reads it through its terrain.json, so only the .json files are parsed here.
        for file in files.iter().filter(|f| is_layer_json(f)) {
            if let Err(e) = g.add_file(file, lo, hi) {
                warn!("render: GI terrain: skipping {}: {e:#}", file.display());
            }
        }
        if g.components == 0 {
            return None;
        }
        g.coarse = vec![f32::NEG_INFINITY; g.cnx * g.cnz];
        for z in 0..nz {
            for x in 0..nx {
                let v = g.h[z * nx + x];
                let c = &mut g.coarse[(z / COARSE) * g.cnx + x / COARSE];
                *c = c.max(v);
                g.top = g.top.max(v);
            }
        }
        Some(g)
    }

    fn add_file(&mut self, file: &Path, lo: Vec2, hi: Vec2) -> anyhow::Result<()> {
        let json: TerrainJson = serde_json::from_slice(&std::fs::read(file)?)?;
        let v = json.grid.verts;
        if json.format != 1 || v < 2 {
            anyhow::bail!("unsupported terrain.json");
        }
        let v3 = |a: [f64; 3]| Vec3::new(a[0] as f32, a[1] as f32, a[2] as f32);
        let mut heights: Option<File> = None;
        let q = (v - 1) as f32;
        for c in &json.components {
            let (o, sx, sy, up) = (v3(c.origin_m), v3(c.step_x_m), v3(c.step_y_m), v3(c.up_m));
            let corners = [o, o + sx * q, o + sy * q, o + (sx + sy) * q];
            let cmin = corners.iter().fold(Vec2::splat(f32::MAX), |m, p| m.min(p.xz()));
            let cmax = corners.iter().fold(Vec2::splat(f32::MIN), |m, p| m.max(p.xz()));
            if cmax.x < lo.x || cmax.y < lo.y || cmin.x > hi.x || cmin.y > hi.y {
                continue;
            }
            if heights.is_none() {
                let dir = file.parent().unwrap_or(Path::new("."));
                heights = Some(File::open(dir.join(&json.heights_file))?);
            }
            let f = heights.as_mut().expect("heights file");
            let mut raw = vec![0u8; c.heights.bytes as usize];
            if raw.len() != v * v * 2 {
                anyhow::bail!("component {}: heights size mismatch", c.name);
            }
            f.seek(SeekFrom::Start(c.heights.offset))?;
            f.read_exact(&mut raw)?;
            for y in 0..v {
                for x in 0..v {
                    let i = y * v + x;
                    let h = u16::from_le_bytes([raw[i * 2], raw[i * 2 + 1]]) as f32;
                    let p = o + sx * x as f32 + sy * y as f32 + up * ((h - 32768.0) / 128.0);
                    let (cx, cz) = ((p.x - self.min.x) / CELL, (p.z - self.min.y) / CELL);
                    if cx < 0.0 || cz < 0.0 {
                        continue;
                    }
                    let (cx, cz) = (cx as usize, cz as usize);
                    if cx < self.nx && cz < self.nz {
                        let cell = &mut self.h[cz * self.nx + cx];
                        *cell = cell.max(p.y);
                    }
                }
            }
            self.components += 1;
        }
        Ok(())
    }

    fn cell(&self, x: i64, z: i64) -> f32 {
        if x < 0 || z < 0 || x >= self.nx as i64 || z >= self.nz as i64 {
            return f32::NEG_INFINITY;
        }
        self.h[z as usize * self.nx + x as usize]
    }

    /// Terrain height under a world point (bilinear between cell centres; `None`
    /// where there is no landscape).
    pub fn height(&self, p: Vec3) -> Option<f32> {
        let fx = (p.x - self.min.x) / CELL - 0.5;
        let fz = (p.z - self.min.y) / CELL - 0.5;
        let (x0, z0) = (fx.floor() as i64, fz.floor() as i64);
        let (tx, tz) = (fx - x0 as f32, fz - z0 as f32);
        let c = [self.cell(x0, z0), self.cell(x0 + 1, z0), self.cell(x0, z0 + 1), self.cell(x0 + 1, z0 + 1)];
        if c.iter().all(|v| v.is_finite()) {
            Some((c[0] * (1.0 - tx) + c[1] * tx) * (1.0 - tz) + (c[2] * (1.0 - tx) + c[3] * tx) * tz)
        } else {
            // Landscape edge: the nearest finite corner.
            let w = [(1.0 - tx) * (1.0 - tz), tx * (1.0 - tz), (1.0 - tx) * tz, tx * tz];
            c.iter().zip(w).filter(|(v, _)| v.is_finite()).max_by(|a, b| a.1.total_cmp(&b.1)).map(|(v, _)| *v)
        }
    }

    /// Highest landscape point in the world XZ rectangle `[lo, hi)` (by its `CELL` cells;
    /// `NEG_INFINITY` where there is none). Used by the far terrain shadow (terrain/heightshadow.rs).
    pub fn max_over(&self, lo: Vec2, hi: Vec2) -> f32 {
        let x0 = ((lo.x - self.min.x) / CELL).floor() as i64;
        let z0 = ((lo.y - self.min.y) / CELL).floor() as i64;
        let x1 = (((hi.x - self.min.x) / CELL).ceil() as i64).max(x0 + 1);
        let z1 = (((hi.y - self.min.y) / CELL).ceil() as i64).max(z0 + 1);
        let mut m = f32::NEG_INFINITY;
        for z in z0..z1 {
            for x in x0..x1 {
                m = m.max(self.cell(x, z));
            }
        }
        m
    }

    /// Terrain normal from the height gradient.
    pub fn normal(&self, p: Vec3) -> Vec3 {
        let e = CELL;
        let h = |dx: f32, dz: f32| self.height(p + Vec3::new(dx, 0.0, dz)).unwrap_or(p.y);
        Vec3::new(h(-e, 0.0) - h(e, 0.0), 2.0 * e, h(0.0, -e) - h(0.0, e)).normalize_or(Vec3::Y)
    }

    /// (min, max) terrain height over a world XZ rectangle, if any landscape.
    pub fn range(&self, lo: Vec2, hi: Vec2) -> Option<(f32, f32)> {
        let x0 = (((lo.x - self.min.x) / CELL).floor().max(0.0) as usize).min(self.nx);
        let x1 = (((hi.x - self.min.x) / CELL).ceil().max(0.0) as usize).min(self.nx);
        let z0 = (((lo.y - self.min.y) / CELL).floor().max(0.0) as usize).min(self.nz);
        let z1 = (((hi.y - self.min.y) / CELL).ceil().max(0.0) as usize).min(self.nz);
        let (mut a, mut b) = (f32::MAX, f32::MIN);
        for z in z0..z1 {
            for v in &self.h[z * self.nx + x0..z * self.nx + x1] {
                if v.is_finite() {
                    a = a.min(*v);
                    b = b.max(*v);
                }
            }
        }
        (a <= b).then_some((a, b))
    }

    /// Distance along `d` (unit) from `p` to the terrain surface, up to `max`.
    pub fn march(&self, p: Vec3, d: Vec3, max: f32) -> Option<f32> {
        let block = CELL * COARSE as f32;
        let mut t = 0.3;
        let mut prev = 0.0;
        while t < max {
            let q = p + d * t;
            if d.y >= 0.0 && q.y > self.top {
                return None;
            }
            let (fx, fz) = ((q.x - self.min.x) / block, (q.z - self.min.y) / block);
            if fx < 0.0 || fz < 0.0 || fx >= self.cnx as f32 || fz >= self.cnz as f32 {
                // Left the grid: heading out, nothing more to hit.
                return None;
            }
            let cmax = self.coarse[fz as usize * self.cnx + fx as usize];
            if q.y > cmax + 0.5 {
                // Above everything in this block: jump to its exit (plus a little).
                let exit = |f: f32, dir: f32| {
                    if dir.abs() < 1e-5 {
                        f32::MAX
                    } else {
                        let edge = if dir > 0.0 { f.floor() + 1.0 } else { f.floor() };
                        (edge - f) * block / dir
                    }
                };
                let step = exit(fx, d.x).min(exit(fz, d.z)).clamp(CELL * 0.5, block);
                prev = t;
                t += step + 0.05;
                continue;
            }
            if let Some(h) = self.height(q)
                && q.y < h
            {
                // Refine between the last point above and this one.
                let (mut a, mut b) = (prev, t);
                for _ in 0..5 {
                    let m = 0.5 * (a + b);
                    let r = p + d * m;
                    if self.height(r).is_some_and(|h| r.y < h) {
                        b = m;
                    } else {
                        a = m;
                    }
                }
                return Some(b);
            }
            prev = t;
            t += (CELL * 0.5).max(t * 0.02);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_parses_only_layer_json() {
        assert!(is_layer_json(Path::new("regions/a/t/terrain.json")));
        assert!(!is_layer_json(Path::new("regions/a/t/terrain_heights.bin")));
        // A heights blob alone is skipped silently: no layer, no grid.
        assert!(HeightGrid::build(&[PathBuf::from("no/such/terrain_heights.bin")], Vec2::ZERO, Vec2::ONE).is_none());
    }

    fn flat_with_hill() -> HeightGrid {
        // 100x100 cells, ground at 0, a 40 m wall at x >= 60 cells.
        let (nx, nz) = (100, 100);
        let mut h = vec![0.0; nx * nz];
        for z in 0..nz {
            for x in 60..nx {
                h[z * nx + x] = 40.0;
            }
        }
        let mut g = HeightGrid {
            min: Vec2::ZERO,
            nx,
            nz,
            h,
            coarse: vec![],
            cnx: nx.div_ceil(COARSE),
            cnz: nz.div_ceil(COARSE),
            top: 40.0,
            components: 1,
        };
        g.coarse = vec![f32::NEG_INFINITY; g.cnx * g.cnz];
        for z in 0..nz {
            for x in 0..nx {
                let c = &mut g.coarse[(z / COARSE) * g.cnx + x / COARSE];
                *c = c.max(g.h[z * nx + x]);
            }
        }
        g
    }

    #[test]
    fn march_hits_wall_and_ground() {
        let g = flat_with_hill();
        let p = Vec3::new(100.0, 10.0, 200.0);
        // Towards the wall (starts at x = 240 m).
        let t = g.march(p, Vec3::X, 400.0).expect("wall");
        assert!((t - 140.0).abs() < 5.0, "{t}");
        // Straight down onto the ground.
        let t = g.march(p, Vec3::NEG_Y, 400.0).expect("ground");
        assert!((t - 10.0).abs() < 0.5, "{t}");
        // Up and away from the wall: sky.
        assert!(g.march(p, Vec3::new(-0.5, 0.5, 0.0).normalize(), 400.0).is_none());
        assert_eq!(g.range(Vec2::ZERO, Vec2::splat(100.0)), Some((0.0, 0.0)));
        assert!(g.normal(Vec3::new(100.0, 0.0, 100.0)).y > 0.99);
    }
}
