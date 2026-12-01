//! Dev-only: `socket_xf <skeleton or mesh package> <socket>...` prints each socket's parent bone and its
//! local transform converted exactly as the glb exporter does (`gl_trs`: metres, glTF axes), as RON
//! literals for `assets/creature_weapons.ron` (docs/design/enemies.md §13).
use hlassets::{
    decode::{acl::Xform, math::DQ, skeleton},
    export::skeletal::gl_trs,
    locate,
    provider::Provider,
};

fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let p = Provider::for_install(&install)?;
    let mut args = std::env::args().skip(1);
    let path = args.next().ok_or_else(|| anyhow::anyhow!("socket_xf <skeleton package> <socket>..."))?;
    let s = skeleton::decode(&p, &path)?;
    for want in args {
        match s.sockets.iter().find(|k| k.name.eq_ignore_ascii_case(&want)) {
            Some(k) => {
                let q = DQ::from_rotator(k.rotation[0] as f64, k.rotation[1] as f64, k.rotation[2] as f64);
                let (t, r, _) = gl_trs(&Xform { rot: [q.x as f32, q.y as f32, q.z as f32, q.w as f32], trans: k.location, scale: k.scale }, false);
                println!("{}: bone {} pos ({:.4}, {:.4}, {:.4}) rot ({:.4}, {:.4}, {:.4}, {:.4})", k.name, k.bone, t[0], t[1], t[2], r[0], r[1], r[2], r[3]);
            }
            None => println!("{want}: not a socket of {path} ({} sockets)", s.sockets.len()),
        }
    }
    Ok(())
}
