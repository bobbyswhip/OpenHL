//! Dev-only: where a station clip puts the body. For each clip package argument prints the
//! length and, at frame 0 / middle, the translation of the first bones (root / pelvis chain)
//! in UE cm, to learn how a multi-person seated station clip aligns with the station origin.
use hlassets::{decode::anim, locate, provider::Provider};

fn main() -> anyhow::Result<()> {
    let p = Provider::for_install(&locate::find_install()?)?;
    for a in std::env::args().skip(1) {
        let (seq, skel, clip) = anim::decode_with_skeleton(&p, &a, None)?;
        println!("{a}: {} frames, {:.2}s", clip.frames, seq.sequence_length);
        for (i, b) in skel.refs.bones.iter().enumerate() {
            let low = b.name.to_lowercase();
            if i > 3 && !low.contains("pelvis") && !low.contains("head") {
                continue;
            }
            let Some(Some(t)) = clip.tracks.get(i) else { continue };
            let f = |k: usize| {
                let x = t[k.min(t.len() - 1)];
                format!("({:.1},{:.1},{:.1}) rot[{:.2},{:.2},{:.2},{:.2}]", x.trans[0], x.trans[1], x.trans[2], x.rot[0], x.rot[1], x.rot[2], x.rot[3])
            };
            println!("  {:>12} f0 {}  mid {}", b.name, f(0), f(clip.frames / 2));
        }
    }
    Ok(())
}
