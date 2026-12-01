//! Dev-only: measures `hlassets::vo` line -> media pairing against the transcript-verified truth set
//! (`%LOCALAPPDATA%/OpenHL/scratch/testqueue/vo-truth.json`, rows `[line_id, _, lipsync_s, media_s, media_id, _]`;
//! `vo_truth_eval [truth.json] [locale]`). Prints per-speaker and total accuracy, and every miss.
use std::collections::HashMap;

use hlassets::{locate, provider::Provider, sfx::SfxCache, vo};

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let truth_path = args.next().unwrap_or_else(|| format!("{}/OpenHL/scratch/testqueue/vo-truth.json", std::env::var("LOCALAPPDATA").unwrap_or_default()));
    let locale = args.next().unwrap_or_else(|| "en-us".into());
    let truth: Vec<serde_json::Value> = serde_json::from_str(&std::fs::read_to_string(&truth_path)?)?;
    let truth: HashMap<String, u32> = truth.iter().filter_map(|r| Some((r[0].as_str()?.to_ascii_lowercase(), r[4].as_u64()? as u32))).collect();
    let mut speakers: Vec<String> = truth.keys().filter_map(|l| l.rsplit_once('_').map(|x| x.0.to_owned())).collect();
    speakers.sort();
    speakers.dedup();
    println!("truth: {} lines over {speakers:?}", truth.len());

    let install = locate::find_install()?;
    let p = Provider::for_install(&install)?;
    let sfx = SfxCache::open(&install)?;
    let (mut tot_ok, mut tot_n, mut tot_unpaired) = (0usize, 0usize, 0usize);
    for sp in &speakers {
        let t = std::time::Instant::now();
        let lines = vo::speaker_lines(&p, Some(&sfx), sp, &locale)?;
        let by_id: HashMap<&str, &vo::VoLine> = lines.iter().map(|l| (l.id.as_str(), l)).collect();
        let (mut ok, mut n, mut unpaired) = (0usize, 0usize, 0usize);
        let mut misses = vec![];
        let bank = sfx.dialogue_bank(&locale, sp).ok();
        // What the media itself says it is: HL writes the line id into each `.wem`'s RIFF `labl`.
        let label = |m: u32| bank.as_ref().and_then(|b| sfx.media_bytes(b, m).ok()).and_then(|w| hlassets::waveinfo::wem_label(&w)).unwrap_or_else(|| "?".into());
        for (lid, media) in truth.iter().filter(|(l, _)| l.starts_with(&format!("{sp}_"))) {
            n += 1;
            match by_id.get(lid.as_str()).and_then(|l| l.media) {
                Some((m, _)) if m == *media => ok += 1,
                Some((m, gap)) => misses.push(format!("{lid}: got {m} (gap {gap:.0} ms, its wem label {:?}) truth says {media} (wem label {:?})", label(m), label(*media))),
                None => {
                    unpaired += 1;
                    misses.push(format!("{lid}: unpaired, want {media}"));
                }
            }
        }
        let paired = lines.iter().filter(|l| l.media.is_some()).count();
        let joined = lines.iter().filter(|l| l.joined).count();
        println!("{sp}: {ok}/{n} right ({:.1}%), {unpaired} unpaired; {paired}/{} lines paired ({joined} via waveinfo.bin) in {:.0} ms", 100.0 * ok as f32 / n.max(1) as f32, lines.len(), t.elapsed().as_secs_f32() * 1000.0);
        for m in misses.iter().take(12) {
            println!("   {m}");
        }
        tot_ok += ok;
        tot_n += n;
        tot_unpaired += unpaired;
    }
    println!("TOTAL {tot_ok}/{tot_n} right ({:.1}%), {tot_unpaired} unpaired", 100.0 * tot_ok as f32 / tot_n.max(1) as f32);
    Ok(())
}
