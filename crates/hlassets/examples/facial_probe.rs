//! Dev-only: confirms HL's cooked facial clips (`/Game/Animation/Human/Facial/...`) exist in the
//! install and that their morph curves decode (client `face` module, docs/design facial-anim).
//! Lists every package under the facial folders, then for each decodes the AnimSequence and prints
//! duration, frame count, curve count and the most active curves. `FACIAL_FILTER=<substr>` limits it.
use hlassets::{locate, provider::Provider};

fn main() -> anyhow::Result<()> {
    let install = locate::find_install()?;
    let p = Provider::for_install(&install)?;
    // `FACIAL_POSES=1`: each facial pose asset's viseme table (a few poses' strongest curves).
    if std::env::var_os("FACIAL_POSES").is_some() {
        let mut assets: Vec<String> = p.packages().map(|(_, path, _)| path.to_owned()).filter(|x| x.ends_with("_Facial_Anim_PoseAsset")).collect();
        assets.sort();
        for a in &assets {
            match hlassets::export::facepose::read(&p, a) {
                Ok(fp) => {
                    println!("{a}: {} poses, additive {}", fp.poses.len(), fp.additive);
                    for (n, cs) in fp.poses.iter().filter(|(n, _)| ["Pose_AON", "Pose_PBM", "Pose_Blink", "Pose_EAH"].contains(&n.as_str())) {
                        let mut cs = cs.clone();
                        cs.sort_by(|a, b| b.1.abs().total_cmp(&a.1.abs()));
                        println!("   {n}: {}", cs.iter().take(6).map(|(c, v)| format!("{c}={v:.2}")).collect::<Vec<_>>().join(" "));
                    }
                }
                Err(e) => println!("{a}: {e:#}"),
            }
        }
        return Ok(());
    }
    // `facial_probe <speaker>...`: lip-sync coverage of those voices instead (every line's clip
    // decoded; how many carry morph curves, and how many of those curves the human face set has).
    let speakers: Vec<String> = std::env::args().skip(1).collect();
    if !speakers.is_empty() {
        let idle = hlassets::decode::anim::decode(&p, "/Game/Animation/Human/Facial/States/Hu_Facial_Cmbt_anm")?;
        let face: std::collections::HashSet<&str> = idle.curves.iter().map(|c| c.name.as_str()).collect();
        for sp in &speakers {
            let lines = hlassets::vo::lipsync_lines(&p, sp, "en-us");
            let (mut ok, mut no_curves, mut bad, mut overlap) = (0, 0, 0, 0usize);
            for (_, pkg) in &lines {
                match hlassets::decode::anim::decode(&p, pkg) {
                    Ok(seq) if seq.curves.is_empty() => no_curves += 1,
                    Ok(seq) => {
                        if ok == 0 && std::env::var_os("FACIAL_NAMES").is_some() {
                            let mut n: Vec<String> = seq.curves.iter().map(|c| format!("{}{}", if face.contains(c.name.as_str()) { "" } else { "!" }, c.name)).collect();
                            n.sort();
                            println!("  {pkg}: {}", n.join(" "));
                        }
                        ok += 1;
                        overlap += seq.curves.iter().filter(|c| face.contains(c.name.as_str())).count() * 100 / seq.curves.len().max(1);
                    }
                    Err(_) => bad += 1,
                }
            }
            println!("{sp}: {} lines, {ok} with morph curves (mean {}% of names in the human face set), {no_curves} without curves, {bad} undecodable", lines.len(), overlap / ok.max(1));
        }
        return Ok(());
    }
    // `FACIAL_INFLUENCES=<name substr>,...`: per matching skeletal mesh (LOD0), how many vertices use
    // more than 4 bone influences and how much weight the top-4 fold drops (`export::skeletal::top4`).
    if let Ok(list) = std::env::var("FACIAL_INFLUENCES") {
        let want: Vec<String> = list.split(',').map(|s| s.to_ascii_lowercase()).collect();
        let mut pkgs: Vec<String> = p
            .packages()
            .map(|(_, path, _)| path.to_owned())
            .filter(|x| x.starts_with("/Game/RiggedObjects/Characters/") && want.iter().any(|w| x.to_ascii_lowercase().ends_with(w.as_str())))
            .collect();
        pkgs.sort();
        for pkg in pkgs.iter().take(40) {
            let opt = hlassets::decode::skeletalmesh::Options { lod0_only: true, morphs: false };
            let Ok(m) = hlassets::decode::skeletalmesh::decode(&p, pkg, opt) else { continue };
            let Some(lod) = m.lods.first() else { continue };
            let n = lod.influences;
            let nv = if n > 0 { lod.weights.len() / n } else { 0 };
            let (mut over, mut lost_sum, mut lost_max) = (0usize, 0f32, 0f32);
            for v in 0..nv {
                let mut w: Vec<u8> = lod.weights[v * n..(v + 1) * n].iter().copied().filter(|x| *x > 0).collect();
                if w.len() > 4 {
                    over += 1;
                    w.sort_unstable_by(|a, b| b.cmp(a));
                    let total: f32 = w.iter().map(|x| *x as f32).sum();
                    let lost: f32 = w[4..].iter().map(|x| *x as f32).sum::<f32>() / total.max(1.0);
                    lost_sum += lost;
                    lost_max = lost_max.max(lost);
                }
            }
            println!(
                "{pkg}\t{nv} verts\t{n} influence slots\t{over} verts >4 ({:.1}%)\tdropped weight mean {:.1}% max {:.1}%",
                100.0 * over as f32 / nv.max(1) as f32,
                100.0 * lost_sum / over.max(1) as f32,
                100.0 * lost_max
            );
        }
        return Ok(());
    }
    // `FACIAL_LIPSYNC_SCAN=<n>`: n lip-sync clips spread over all speakers: does a line drive the
    // morphs by FACS curves or only by `Pose_*` curves, and how far do its jaw bones open?
    if let Ok(n) = std::env::var("FACIAL_LIPSYNC_SCAN") {
        let n: usize = n.parse().unwrap_or(40);
        let mut all: Vec<String> = p.packages().map(|(_, path, _)| path.to_owned()).filter(|x| x.starts_with("/Game/Animation/LipSync/en-us/")).collect();
        all.sort();
        let step = (all.len() / n.max(1)).max(1);
        println!("({} lip-sync packages, every {step}th)", all.len());
        let jaw_bones = ["jaw", "teeth_lwr", "tongue_jaw", "lip_lower"];
        for pkg in all.iter().step_by(step).take(n) {
            let Ok((seq, skel, clip)) = hlassets::decode::anim::decode_with_skeleton(&p, pkg, None) else { continue };
            let pose = seq.curves.iter().filter(|c| c.name.starts_with("Pose_")).count();
            let facs = seq.curves.len() - pose;
            let mut open = vec![];
            for b in jaw_bones {
                let Some(bi) = skel.refs.bones.iter().position(|x| x.name == b) else { continue };
                let Some(Some(tr)) = clip.tracks.get(bi) else { continue };
                let r0 = tr[0].rot;
                let m = tr.iter().map(|x| 2.0 * (x.rot[0] * r0[0] + x.rot[1] * r0[1] + x.rot[2] * r0[2] + x.rot[3] * r0[3]).abs().min(1.0).acos().to_degrees()).fold(0.0f32, f32::max);
                open.push(format!("{b} {m:.1}"));
            }
            println!("{pkg}\t{:.1}s\tpose curves {pose}\tFACS curves {facs}\tadd {}\tjaw motion (deg over clip): {}", seq.sequence_length, seq.additive_type, open.join(", "));
        }
        return Ok(());
    }
    // `FACIAL_POSE_DUMP=<pose asset>`: its PoseContainer layout (tracks, each pose's fields and the
    // bone transforms that differ from the base pose), to check what HL's pose assets drive by bones.
    if let Ok(pkg) = std::env::var("FACIAL_POSE_DUMP") {
        use hlassets::{props::Value, zen::{ObjRef, Object}};
        let h = p.header_by_path(&pkg)?;
        let i = h.main_export().ok_or_else(|| anyhow::anyhow!("no main export"))?;
        let o = Object::load_ref(&p, ObjRef::Export { pkg: h.id, index: i as u32 })?;
        for prop in &o.props.0 {
            let v = format!("{:?}", prop.value);
            println!("{} = {}", prop.name, &v[..v.len().min(160)]);
        }
        let pc = o.props.strukt("PoseContainer").ok_or_else(|| anyhow::anyhow!("PoseContainer"))?;
        for prop in &pc.0 {
            let v = format!("{:?}", prop.value);
            println!("  PoseContainer.{} = {}", prop.name, &v[..v.len().min(300)]);
        }
        let tracks: Vec<String> = pc.array("Tracks").unwrap_or(&[]).iter().filter_map(|v| v.as_name().map(str::to_owned)).collect();
        println!("tracks ({}): {}", tracks.len(), tracks.join(" "));
        let names: Vec<String> = pc.array("PoseNames").unwrap_or(&[]).iter().filter_map(|v| v.as_name().map(str::to_owned)).collect();
        if let Some(poses) = pc.array("Poses") {
            for (k, pd) in poses.iter().enumerate().take(64) {
                let Some(s) = pd.as_struct() else { continue };
                if k == 0 {
                    for prop in &s.0 {
                        let v = format!("{:?}", prop.value);
                        println!("  Poses[0].{} = {}", prop.name, &v[..v.len().min(400)]);
                    }
                }
                let Some(ls) = s.array("LocalSpacePose") else { continue };
                let mut moved = vec![];
                for (ti, x) in ls.iter().enumerate() {
                    let Value::Struct { props, .. } = x else { continue };
                    let r = props.get("Rotation").map(|v| format!("{v:?}")).unwrap_or_default();
                    let t = props.get("Translation").map(|v| format!("{v:?}")).unwrap_or_default();
                    moved.push(format!("#{ti}: R{r} T{t}"));
                }
                println!("pose {} {}: {} transforms; {}", k, names.get(k).map_or("?", |s| s.as_str()), ls.len(), moved.iter().cloned().collect::<Vec<_>>().join(" | "));
            }
        }
        return Ok(());
    }
    // `FACIAL_BONES=<package>`: that clip's bone tracks: per bone, the largest rotation (deg) and
    // translation (cm) away from the bind pose and across the clip (does the face move by bones?).
    if let Ok(pkg) = std::env::var("FACIAL_BONES") {
        let (seq, skel, clip) = hlassets::decode::anim::decode_with_skeleton(&p, &pkg, None)?;
        println!("{pkg}: {} frames, additive {}, {} animated bones of {}", clip.frames, seq.additive_type, clip.animated_bones(), skel.refs.len());
        let ang = |a: [f32; 4], b: [f32; 4]| {
            let d = (a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3]).abs().min(1.0);
            2.0 * d.acos().to_degrees()
        };
        let dist = |a: [f32; 3], b: [f32; 3]| ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt();
        for (bi, tr) in clip.tracks.iter().enumerate() {
            let Some(tr) = tr else { continue };
            let bind = skel.refs.pose[bi];
            let (mut rb, mut tb, mut rc, mut tc) = (0f32, 0f32, 0f32, 0f32);
            for x in tr {
                rb = rb.max(ang(x.rot, bind.rot));
                tb = tb.max(dist(x.trans, bind.trans));
                rc = rc.max(ang(x.rot, tr[0].rot));
                tc = tc.max(dist(x.trans, tr[0].trans));
            }
            println!("  {:<22} vs bind: rot {rb:6.2} deg trans {tb:5.2} cm | over clip: rot {rc:6.2} deg trans {tc:5.2} cm", skel.refs.bones[bi].name);
            // `FACIAL_TRACE=1`: moving bones' angle from the bind pose every 0.25 s.
            if std::env::var_os("FACIAL_TRACE").is_some() && rb > 0.5 {
                let step = ((clip.frames as f32 / seq.sequence_length.max(1e-3)) * 0.25).max(1.0) as usize;
                let v: Vec<String> = tr.iter().step_by(step).map(|x| format!("{:.1}", ang(x.rot, bind.rot))).collect();
                println!("      {}", v.join(" "));
            }
        }
        return Ok(());
    }
    let filter = std::env::var("FACIAL_FILTER").unwrap_or_default().to_ascii_lowercase();
    let mut hits: Vec<String> = p
        .packages()
        .map(|(_, path, _)| path.to_owned())
        .filter(|path| {
            let l = path.to_ascii_lowercase();
            (l.contains("/animation/human/facial/") || l.contains("aimeyes")) && l.contains(&filter)
        })
        .collect();
    hits.sort_unstable();
    println!("({} facial packages)", hits.len());
    for h in &hits {
        match hlassets::decode::anim::decode(&p, h) {
            Ok(seq) => {
                let mut act: Vec<(f32, &str)> = seq
                    .curves
                    .iter()
                    .map(|c| {
                        let (lo, hi) = c.keys.iter().fold((f32::MAX, f32::MIN), |(a, b), k| (a.min(k.value), b.max(k.value)));
                        (if c.keys.is_empty() { 0.0 } else { hi.max(-lo).max(hi - lo) }, c.name.as_str())
                    })
                    .collect();
                act.sort_by(|a, b| b.0.total_cmp(&a.0));
                let top: Vec<String> = act.iter().take(8).map(|(v, n)| format!("{n}={v:.2}")).collect();
                let keys: usize = seq.curves.iter().map(|c| c.keys.len()).sum();
                println!(
                    "{h}\t{:.2}s\t{} frames\t{} curves ({} keys)\tadd={}\ttracks={}\t{}",
                    seq.sequence_length,
                    seq.num_frames,
                    seq.curves.len(),
                    keys,
                    seq.additive_type,
                    seq.track_to_bone.len(),
                    top.join(" ")
                );
                // `FACIAL_DUMP=smile_l,jaw_drop_mid`: those curves sampled every 0.5 s.
                if let Ok(names) = std::env::var("FACIAL_DUMP") {
                    for n in names.split(',') {
                        if let Some(c) = seq.curves.iter().find(|c| c.name == n) {
                            let mut t = 0.0;
                            let mut vals = vec![];
                            while t <= seq.sequence_length + 1e-3 {
                                vals.push(format!("{:.2}", c.sample(t)));
                                t += 0.5;
                            }
                            println!("    {n}: {}", vals.join(" "));
                        }
                    }
                }
            }
            Err(e) => println!("{h}\t(not an AnimSequence: {e:#})"),
        }
    }
    Ok(())
}
