//! Castle-magic research probe (docs/design/castle-magic.md):
//! `magic_probe actors <map> <class substring> [max] [maxlen]` placed actors of a class with their
//! properties and their components' properties · `magic_probe pkg <package> [export substring] [maxlen]`
//! every export of a package (blueprint CDOs, components, curves) with its properties.
use hlassets::provider::Provider;
use hlassets::zen::{ObjRef, Object};

fn clip(s: &str, n: usize) -> String {
    if s.len() <= n { s.to_owned() } else { format!("{}...[{} more]", s.get(..n).unwrap_or(""), s.len() - n) }
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let install = hlassets::locate::find_install()?;
    let p = Provider::for_install(&install)?;
    let mode = args.first().map(String::as_str).unwrap_or("");
    match mode {
        "actors" => {
            let h = p.header_by_path(&args[1])?;
            let want = args[2].to_ascii_lowercase();
            let max: usize = args.get(3).and_then(|v| v.parse().ok()).unwrap_or(3);
            let maxlen: usize = args.get(4).and_then(|v| v.parse().ok()).unwrap_or(400);
            let mut n = 0;
            for i in 0..h.exports.len() {
                let e = &h.exports[i];
                if e.is_template() || e.data_offset == u64::MAX {
                    continue;
                }
                let chain = p.class_chain(&h, i);
                if !chain.first().is_some_and(|c| c.to_ascii_lowercase().contains(&want)) {
                    continue;
                }
                n += 1;
                if n > max {
                    continue;
                }
                let o = Object::load(&p, h.clone(), i)?;
                println!("=== actor {} [{}]", e.name, chain.join("<"));
                for pr in &o.props.0 {
                    println!("  {} = {}", pr.name, clip(&format!("{:?}", pr.value), maxlen));
                }
                for j in 0..h.exports.len() {
                    let ej = &h.exports[j];
                    if ej.is_template() || ej.data_offset == u64::MAX {
                        continue;
                    }
                    if let ObjRef::Export { index, .. } = p.resolve(&h, ej.outer) {
                        if index as usize == i {
                            let c = Object::load(&p, h.clone(), j)?;
                            println!("  -- comp {} [{}]", ej.name, p.class_chain(&h, j).join("<"));
                            for pr in &c.props.0 {
                                println!("       {} = {}", pr.name, clip(&format!("{:?}", pr.value), maxlen));
                            }
                        }
                    }
                }
            }
            println!("{n} actors");
        }
        "pkg" => {
            let h = p.header_by_path(&args[1])?;
            let want = args.get(2).map(|s| s.to_ascii_lowercase()).filter(|s| !s.is_empty());
            let maxlen: usize = args.get(3).and_then(|v| v.parse().ok()).unwrap_or(600);
            for i in 0..h.exports.len() {
                let e = &h.exports[i];
                if e.data_offset == u64::MAX {
                    continue;
                }
                if want.as_ref().is_some_and(|w| !e.name.to_ascii_lowercase().contains(w)) {
                    continue;
                }
                let Ok(o) = Object::load(&p, h.clone(), i) else { continue };
                println!("#{i} {} [{}] native {}", e.name, p.class_chain(&h, i).join("<"), o.bytes.len() - o.native_pos);
                for pr in &o.props.0 {
                    println!("    {} = {}", pr.name, clip(&format!("{:?}", pr.value), maxlen));
                }
            }
        }
        // `imports <package>`: every import resolved to its package path and name (what `Object(-n)` means).
        "imports" => {
            let h = p.header_by_path(&args[1])?;
            for (n, _) in h.imports.iter().enumerate() {
                let r = p.resolve_package_index(&h, -(n as i32) - 1);
                println!("-{} {} :: {}", n + 1, p.obj_package_path(r).unwrap_or_default(), p.obj_name(r).unwrap_or_default());
            }
        }
        // `bytecode <package> <function substring>`: a crude Kismet listing, every 4-byte window
        // that is a package index naming an import/export, floats after EX_FloatConst (0x1E),
        // strings (0x1F) and names; enough to read what a blueprint function calls and with what.
        "bytecode" => {
            let h = p.header_by_path(&args[1])?;
            let want = args[2].to_ascii_lowercase();
            for i in 0..h.exports.len() {
                let e = &h.exports[i];
                if e.data_offset == u64::MAX || !e.name.to_ascii_lowercase().contains(&want) {
                    continue;
                }
                let Ok(o) = Object::load(&p, h.clone(), i) else { continue };
                let b = &o.bytes[o.native_pos.min(o.bytes.len())..];
                println!("#{i} {} [{}] {} native bytes", e.name, p.class_chain(&h, i).join("<"), b.len());
                let mut k = 0;
                let mut line = String::new();
                while k + 4 <= b.len() {
                    let idx = i32::from_le_bytes([b[k], b[k + 1], b[k + 2], b[k + 3]]);
                    let name = if idx != 0 && idx.unsigned_abs() < 100_000 { p.obj_name(p.resolve_package_index(&h, idx)) } else { None };
                    if let Some(n) = name.filter(|n| n.len() > 2) {
                        line.push_str(&format!(" @{k}:{n}"));
                        k += 4;
                        continue;
                    }
                    if b[k] == 0x1E && k + 5 <= b.len() {
                        let f = f32::from_le_bytes([b[k + 1], b[k + 2], b[k + 3], b[k + 4]]);
                        if f.is_finite() && f.abs() < 1e6 && (f.abs() > 1e-6 || f == 0.0) && f.fract().abs() < 1e-3 + 0.99 {
                            line.push_str(&format!(" @{k}:F{f}"));
                        }
                    }
                    k += 1;
                }
                println!("{line}");
            }
        }
        _ => eprintln!("usage: magic_probe actors <map> <class> [max] [maxlen] | pkg <package> [export] [maxlen]"),
    }
    Ok(())
}
