//! Dev-only: a skeletal mesh's LODs (vertices, triangles, sections, materials) — NPC crowd tiers
//! research (docs/design/npc-schedules.md §5), e.g.
//! `lod_probe /Game/RiggedObjects/Characters/Human/Heads/NPC_AF_GHOExtraGhostCharacterF2/NPC_AF_GHOExtraGhostCharacterF2_Master`.
//! A bare mesh name (no `/`) is looked up by leaf.
use hlassets::{decode::skeletalmesh::{self, Options}, export::skelcache, locate, provider::Provider};

fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let p = Provider::for_install(&install)?;
    for arg in std::env::args().skip(1) {
        let path = if arg.contains('/') { arg.clone() } else { skelcache::find_package(&p, &arg, &[]).unwrap_or(arg.clone()) };
        let m = match skeletalmesh::decode(&p, &path, Options { lod0_only: false, morphs: false }) {
            Ok(m) => m,
            Err(e) => {
                println!("{path}: {e:#}");
                continue;
            }
        };
        println!("{} ({} materials, screen sizes {:?}, skipped {:?})", m.name, m.materials.len(), m.screen_sizes, m.skipped_lods);
        for l in &m.lods {
            let tris: u32 = l.sections.iter().map(|s| s.num_triangles).sum();
            let mats: Vec<String> = (0..l.sections.len()).map(|si| m.materials.get(hlassets::export::skeletal::section_material(l, si)).map_or("?".into(), |x| x.material_name.clone())).collect();
            println!("  LOD{}: {} verts, {tris} tris, {} sections {:?}", l.index, l.mesh.positions.len(), l.sections.len(), mats);
        }
    }
    Ok(())
}
