//! Dev-only (rc86 audio): how each Wwise-Vorbis codebook library decodes a bank's media.
//! `cargo run -p hlassets --example wem_probe -- <bank> [--wav DIR] [--all] [media id ...]`
//! Per media and library: converts?, decode errors, full-length peak, and the converter's verdict
//! (`hlassets::wwise::vorbis::to_ogg`). `--all`: every media the bank's sounds reference.
//! `--wav DIR`: writes `<media>_<library>.wav` for listening by measurement (delete afterwards).
use std::io::Cursor;

use hlassets::{locate, sfx::SfxCache, wwise::Obj};
use ww2ogg::{CodebookLibrary, WwiseRiffVorbis};

fn decode_all(ogg: &[u8]) -> anyhow::Result<(u32, u16, Vec<i16>, usize)> {
    let mut r = lewton::inside_ogg::OggStreamReader::new(Cursor::new(ogg.to_vec()))?;
    let (rate, ch) = (r.ident_hdr.audio_sample_rate, r.ident_hdr.audio_channels as u16);
    let mut out = vec![];
    let mut errors = 0;
    loop {
        match r.read_dec_packet_itl() {
            Ok(Some(p)) => out.extend(p),
            Ok(None) => break,
            Err(_) => {
                errors += 1;
                if errors > 50 {
                    break;
                }
            }
        }
    }
    Ok((rate, ch, out, errors))
}

fn write_wav(path: &std::path::Path, rate: u32, ch: u16, s: &[i16]) -> std::io::Result<()> {
    let mut b = Vec::with_capacity(44 + s.len() * 2);
    let data = (s.len() * 2) as u32;
    b.extend(b"RIFF");
    b.extend((36 + data).to_le_bytes());
    b.extend(b"WAVEfmt ");
    b.extend(16u32.to_le_bytes());
    b.extend(1u16.to_le_bytes());
    b.extend(ch.to_le_bytes());
    b.extend(rate.to_le_bytes());
    b.extend((rate * ch as u32 * 2).to_le_bytes());
    b.extend((ch * 2).to_le_bytes());
    b.extend(16u16.to_le_bytes());
    b.extend(b"data");
    b.extend(data.to_le_bytes());
    for v in s {
        b.extend(v.to_le_bytes());
    }
    std::fs::write(path, b)
}

fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let install = locate::find_install()?;
    let cache = SfxCache::open(&install)?;
    let l = cache.bank(&a[0])?;
    let wav = a.iter().position(|x| x == "--wav").map(|i| std::path::PathBuf::from(&a[i + 1]));
    let mut ids: Vec<u32> = a.iter().skip(1).filter_map(|x| x.parse().ok()).collect();
    if a.iter().any(|x| x == "--all") {
        ids.extend(l.bank.objects.values().filter_map(|o| if let Obj::Sound(s) = o { Some(s.source_id) } else { None }));
        ids.sort_unstable();
        ids.dedup();
    }
    for id in ids {
        let wem = match cache.media_bytes(&l, id) {
            Ok(w) => w,
            Err(_) => match cache.ogg_path(&l, id) {
                // Loose media under the shared media dir: ogg_path finds it; re-read via its search.
                Ok(_) => {
                    println!("{id}: loose elsewhere (skipped)");
                    continue;
                }
                Err(e) => {
                    println!("{id}: {e:#}");
                    continue;
                }
            },
        };
        if let Some(d) = &wav {
            std::fs::create_dir_all(d)?;
            std::fs::write(d.join(format!("{id}.wem")), &wem)?;
        }
        let verdict =hlassets::wwise::vorbis::to_ogg_lib(&wem).map(|(_, lib, peak)| format!("{lib} peak {peak:.2}")).unwrap_or_else(|e| format!("fails: {e:#}"));
        let mut line = format!("{id}: chosen {verdict} |");
        use ww2ogg::ForcePacketFormat as F;
        for (name, lib, force) in [("aotuv", CodebookLibrary::aotuv_codebooks()?, F::NoForce), ("aotuv_mod", CodebookLibrary::aotuv_codebooks()?, F::ForceModPackets), ("aotuv_nomod", CodebookLibrary::aotuv_codebooks()?, F::ForceNoModPackets)] {
            let conv = WwiseRiffVorbis::builder(Cursor::new(&wem[..]), lib).force_packet_format(force).build().map_err(|e| e.to_string()).and_then(|mut c| {
                let mut ogg = vec![];
                c.generate_ogg(&mut ogg).map_err(|e| e.to_string())?;
                Ok(ogg)
            });
            match conv {
                Ok(ogg) => match decode_all(&ogg) {
                    Ok((rate, ch, s, errs)) => {
                        let peak = s.iter().map(|v| (*v as i32).abs()).max().unwrap_or(0) as f32 / 32768.0;
                        let rms = (s.iter().map(|v| (*v as f64 / 32768.0).powi(2)).sum::<f64>() / s.len().max(1) as f64).sqrt();
                        let clip = s.iter().filter(|v| v.unsigned_abs() >= 32767).count();
                        line += &format!(" {name}: {rate} Hz x{ch} {:.1} s peak {peak:.2} rms {:.1} dB clipped {clip} errors {errs} |", s.len() as f32 / (rate as f32 * ch as f32), 20.0 * rms.max(1e-9).log10());
                        if let Some(d) = &wav {
                            std::fs::create_dir_all(d)?;
                            write_wav(&d.join(format!("{id}_{name}.wav")), rate, ch, &s)?;
                        }
                    }
                    Err(e) => line += &format!(" {name}: converts, no decode ({e}) |"),
                },
                Err(e) => line += &format!(" {name}: {e} |"),
            }
        }
        println!("{line}");
    }
    Ok(())
}
