//! Dev-only: HL voice lines natively (`hlassets::vo`), e.g.
//! `vo_probe t3studentgryffindormale1 [en-us]` — line count, duration-match quality, transcripts,
//! and one line converted to Ogg (docs/design/npc-schedules.md "Voices").
use hlassets::{gamedb::GameDb, locate, provider::Provider, sfx::SfxCache, vo};

fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let p = Provider::for_install(&install)?;
    let mut args = std::env::args().skip(1);
    let speaker = args.next().unwrap_or_else(|| "t3studentgryffindormale1".into());
    let locale = args.next().unwrap_or_else(|| "en-us".into());
    let t = std::time::Instant::now();
    let all = vo::speakers(&p, &locale);
    println!("{} speakers in {locale} ({:.0} ms); sample {:?}", all.len(), t.elapsed().as_secs_f32() * 1000.0, &all[..all.len().min(8)]);
    let sfx = SfxCache::open(&install)?;
    let t = std::time::Instant::now();
    let lines = vo::speaker_lines(&p, Some(&sfx), &speaker, &locale)?;
    let matched = lines.iter().filter(|l| l.media.is_some()).count();
    let low = lines.iter().filter(|l| l.low_confidence()).count();
    println!("{speaker}: {} lines, {matched} with media ({low} low-confidence) in {:.0} ms", lines.len(), t.elapsed().as_secs_f32() * 1000.0);
    let db = GameDb::open(&install)?;
    let tr = vo::transcripts(db.conn(), &locale);
    let with_text = lines.iter().filter(|l| tr.contains_key(&l.id)).count();
    println!("transcripts: {} total, {with_text} for this speaker", tr.len());
    for l in lines.iter().filter(|l| tr.contains_key(&l.id)).take(6) {
        println!("  {} {:.2}s {:?} \"{}\"", l.id, l.duration, l.media, tr[&l.id]);
    }
    // HL's subtitle dictionary covers every voiced line (`sub-enus.bin`).
    if let Ok(loc) = hlassets::decode::loc::load(&p, "enus") {
        // `LOC_GREP=<substring>`: dictionary keys / texts containing it (bark research).
        if let Ok(g) = std::env::var("LOC_GREP") {
            let g = g.to_ascii_lowercase();
            let mut hits: Vec<(&String, &String)> = loc.map.iter().filter(|(k, v)| k.to_ascii_lowercase().contains(&g) || v.to_ascii_lowercase().contains(&g)).collect();
            hits.sort();
            println!("LOC_GREP {g}: {} hits", hits.len());
            for (k, v) in hits.iter().take(40) {
                println!("  {k} = {v}");
            }
        }
        let with = lines.iter().filter(|l| loc.get(&l.id).is_some()).count();
        println!("dictionary: {with} of {} lines have text; samples:", lines.len());
        for l in lines.iter().filter(|l| loc.get(&l.id).is_some()).step_by(9).take(30) {
            println!("  {} {:.1}s \"{}\"", l.id, l.duration, loc.get(&l.id).unwrap_or_default());
        }
    }
    if let Some(l) = lines.iter().find(|l| l.media.is_some_and(|(_, d)| d < 50.0)) {
        let bank = sfx.dialogue_bank(&locale, &speaker)?;
        let ogg = sfx.ogg_path_in(&bank, l.media.unwrap().0, &locale)?;
        println!("converted {} -> {}", l.id, ogg.display());
    }
    Ok(())
}
