// SPDX-License-Identifier: AGPL-3.0-or-later
//! Writes the generated sample content pack (`packs::testkit::sample_pack`) into a folder:
//! `cargo run -p packs --features testkit --example make_test_pack -- <packs dir>/<folder> [id]`.
//! Self-made test content only: a cube, two images, a short sound and a short music track.

fn main() {
    let mut args = std::env::args().skip(1);
    let Some(dir) = args.next() else {
        eprintln!("usage: make_test_pack <folder> [pack id]");
        std::process::exit(2);
    };
    let id = args.next().unwrap_or_else(|| "test-pack".to_owned());
    let dir = std::path::PathBuf::from(dir);
    for (rel, bytes) in packs::testkit::sample_pack(&id) {
        let path = dir.join(&rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create folder");
        }
        std::fs::write(&path, bytes).expect("write file");
        println!("wrote {}", path.display());
    }
}
