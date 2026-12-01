//! Dev-only: raw HIRC object census and hex dumps. Args: <bank name> [type id ...]; with ids, dumps
//! those objects (decimal ids). With no ids, prints counts per type and the ids of types 15/16/18/8.
use hlassets::{locate, sfx::SfxCache};
fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let cache = SfxCache::open(&install)?;
    let a: Vec<String> = std::env::args().skip(1).collect();
    let b = cache.bank_bytes(&a[0])?;
    let want: Vec<u32> = a[1..].iter().filter_map(|s| s.parse().ok()).collect();
    // find HIRC
    let mut o = 12usize;
    let mut hirc = None;
    // chunks: BKHD first
    let mut pos = 0usize;
    while pos + 8 <= b.len() {
        let tag = &b[pos..pos + 4];
        let len = u32::from_le_bytes(b[pos + 4..pos + 8].try_into().unwrap()) as usize;
        if tag == b"HIRC" { hirc = Some(pos + 8); }
        pos += 8 + len;
    }
    let _ = &mut o;
    let h = hirc.ok_or_else(|| anyhow::anyhow!("no HIRC"))?;
    let count = u32::from_le_bytes(b[h..h + 4].try_into().unwrap()) as usize;
    let mut p = h + 4;
    let mut census = std::collections::BTreeMap::<u8, usize>::new();
    for _ in 0..count {
        let ty = b[p];
        let size = u32::from_le_bytes(b[p + 1..p + 5].try_into().unwrap()) as usize;
        let id = u32::from_le_bytes(b[p + 5..p + 9].try_into().unwrap());
        *census.entry(ty).or_default() += 1;
        let body = &b[p + 5..p + 5 + size];
        if want.contains(&id) {
            println!("type {ty} id {id} size {size}");
            for (i, c) in body.chunks(16).enumerate() {
                println!("{:04x}: {}", i * 16, c.iter().map(|x| format!("{x:02x}")).collect::<Vec<_>>().join(" "));
            }
        } else if want.is_empty() && matches!(ty, 8 | 15 | 16 | 18) {
            println!("type {ty} id {id} size {size}");
        }
        p += 5 + size;
    }
    println!("census {census:?}");
    Ok(())
}
