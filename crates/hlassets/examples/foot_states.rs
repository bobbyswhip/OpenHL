//! Dev-only: Foot_Impact media per surface/gait with the full HL switch states.
use hlassets::{locate, sfx::SfxCache, wwise::names::fnv};
use std::collections::HashMap;
fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let cache = SfxCache::open(&install)?;
    let l = cache.bank("footsteps_akb")?;
    let ev = fnv("Foot_Impact");
    for surf in ["Stone", "Grass", "Dirt", "Wood", "Water_Shallow", "Rock_Wet", "Marble", "Cloth", "Gravel", "Snow", "Mud", "Metal", "Sand"] {
        for (who, sub, g) in [("Player", "Player", "male"), ("Student", "Student", "Female")] {
            let _ = who;
            let mut st = HashMap::new();
            st.insert(fnv("Surface_Types"), fnv(surf));
            st.insert(2117278164, fnv("RUN"));
            st.insert(fnv("Actor_Gender"), fnv(g));
            st.insert(fnv("Actor_SubTypeID"), fnv(sub));
            st.insert(fnv("Season"), fnv("Fall"));
            let mut k = 0usize;
            let m = l.event_media(ev, &st, &mut |n| { k += 1; k % n.max(1) });
            let oggs: Vec<bool> = m.iter().map(|id| cache.ogg_path(&l, *id).is_ok()).collect();
            println!("{surf:14} {sub:8} -> {m:?} decodable {oggs:?}");
        }
    }
    Ok(())
}
