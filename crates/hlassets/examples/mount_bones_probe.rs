//! Dev-only, temporary: list bone names on a creature skeleton, to find the real
//! rider-seat bone (backlog item 8: thestral rider seat uses the wrong bone).
use hlassets::{decode::skeleton, locate, provider::Provider};

fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let p = Provider::for_install(&install)?;
    let args: Vec<String> = std::env::args().skip(1).collect();
    let path = args.first().cloned().unwrap_or_else(|| "/Game/RiggedObjects/Characters/Creatures/Horses/Thestral/SK_Thestral_Skeleton".to_owned());
    let s = skeleton::decode(&p, &path)?;
    println!("skeleton {} ({} bones)", s.object_path(), s.refs.len());

    // World-space bind pose per bone (rotation ignored for child scale, assumed 1).
    let mut world: Vec<([f32; 4], [f32; 3])> = vec![([0.0, 0.0, 0.0, 1.0], [0.0, 0.0, 0.0]); s.refs.len()];
    for (i, b) in s.refs.bones.iter().enumerate() {
        let local = &s.refs.pose[i];
        if b.parent < 0 {
            world[i] = (local.rot, local.trans);
        } else {
            let (pq, pp) = world[b.parent as usize];
            let wp = add3(pp, rotate(pq, local.trans));
            let wq = qmul(pq, local.rot);
            world[i] = (wq, wp);
        }
    }

    for (i, b) in s.refs.bones.iter().enumerate() {
        let hit = b.name.to_ascii_lowercase();
        let flag = if hit.contains("mount") || hit.contains("attach") || hit.contains("seat") || hit.contains("rider") { " <<<" } else { "" };
        let (_, p) = world[i];
        println!("  {i:>3} parent={:>4} {:<32} world=({:>8.1},{:>8.1},{:>8.1}){}", b.parent, b.name, p[0], p[1], p[2], flag);
    }
    println!("sockets:");
    for sk in &s.sockets {
        let bi = s.refs.index_of(&sk.bone);
        let base = bi.map(|i| world[i]);
        println!("  {:?}  bone_world={:?}", sk, base);
    }
    Ok(())
}

fn rotate(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    // Standard quat*vec*quat_conj.
    let (qx, qy, qz, qw) = (q[0], q[1], q[2], q[3]);
    let (vx, vy, vz) = (v[0], v[1], v[2]);
    let uvx = qy * vz - qz * vy;
    let uvy = qz * vx - qx * vz;
    let uvz = qx * vy - qy * vx;
    let uuvx = qy * uvz - qz * uvy;
    let uuvy = qz * uvx - qx * uvz;
    let uuvz = qx * uvy - qy * uvx;
    [vx + 2.0 * (qw * uvx + uuvx), vy + 2.0 * (qw * uvy + uuvy), vz + 2.0 * (qw * uvz + uuvz)]
}

fn qmul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let (ax, ay, az, aw) = (a[0], a[1], a[2], a[3]);
    let (bx, by, bz, bw) = (b[0], b[1], b[2], b[3]);
    [aw * bx + ax * bw + ay * bz - az * by, aw * by - ax * bz + ay * bw + az * bx, aw * bz + ax * by - ay * bx + az * bw, aw * bw - ax * bx - ay * by - az * bz]
}

fn add3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
