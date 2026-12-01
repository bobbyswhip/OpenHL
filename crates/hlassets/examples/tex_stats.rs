//! Dev-only: any texture's top mip (every BCn / raw format the exporter decodes) as per-channel
//! means, radial ring means about the centre (eye / iris sheets) and a coarse 32x16 ASCII map per
//! channel (0-9). `tex_stats <package>...` (render lead v29: iris tint and teeth masks).
use hlassets::{decode::texture, export::texture::decode_rgba, locate, provider::Provider};

fn main() -> anyhow::Result<()> {
    let p = Provider::for_install(&locate::find_install()?)?;
    for path in std::env::args().skip(1) {
        let t = texture::decode(&p, &path)?;
        let img = decode_rgba(&t)?;
        let (w, h) = (img.w as usize, img.h as usize);
        println!("{path} {w}x{h} {}", t.pixel_format);
        let px = |x: usize, y: usize, c: usize| img.d[(y * w + x) * 4 + c] as f32 / 255.0;
        for (c, name) in ["R", "G", "B", "A"].iter().enumerate() {
            let mut sum = 0.0;
            let mut rings = [(0.0f32, 0u32); 10];
            for y in 0..h {
                for x in 0..w {
                    let v = px(x, y, c);
                    sum += v;
                    let r = (((x as f32 + 0.5) / w as f32 - 0.5).hypot((y as f32 + 0.5) / h as f32 - 0.5) * 20.0) as usize;
                    if r < 10 {
                        rings[r].0 += v;
                        rings[r].1 += 1;
                    }
                }
            }
            let rings: Vec<String> = rings.iter().map(|(s, n)| format!("{:.2}", s / (*n).max(1) as f32)).collect();
            println!("{name} mean {:.3}  rings(0..0.5 step 0.05) {}", sum / (w * h) as f32, rings.join(" "));
            for gy in 0..16 {
                let line: String = (0..32)
                    .map(|gx| {
                        let v = px(gx * w / 32 + w / 64, gy * h / 16 + h / 32, c);
                        char::from_digit((v * 9.0).round().min(9.0) as u32, 10).unwrap()
                    })
                    .collect();
                println!("  {line}");
            }
        }
    }
    Ok(())
}
