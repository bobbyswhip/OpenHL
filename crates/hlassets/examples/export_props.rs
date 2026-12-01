//! Dev-only: `export_props <package path> <export name or index>...` prints those exports' properties.
use hlassets::{locate, provider::Provider, zen::{ObjRef, Object}};
fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let p = Provider::for_install(&install)?;
    let a: Vec<String> = std::env::args().skip(1).collect();
    let h = p.header_by_path(&a[0])?;
    for w in &a[1..] {
        let idx = w.parse::<usize>().ok().or_else(|| h.exports.iter().position(|e| e.name == *w));
        let Some(i) = idx else { println!("{w}: not found"); continue };
        let o = Object::load_ref(&p, ObjRef::Export { pkg: h.id, index: i as u32 })?;
        println!("#{i} {} ({}) {:#?}", h.exports[i].name, p.class_name(&h, i), o.props);
    }
    Ok(())
}
