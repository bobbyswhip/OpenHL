//! Dev-only: prints HL's AimEyes blink data. `AIMEYES_DUMP=1`: every `/Game/Data/AimEyes/DA_*`
//! asset's raw properties instead (glance weights, `PupilAxisOffset`, micro-look timing).
use hlassets::{
    locate,
    provider::Provider,
    zen::{ObjRef, Object},
};
fn main() -> anyhow::Result<()> {
    let p = Provider::for_install(&locate::find_install()?)?;
    if std::env::var_os("AIMEYES_DUMP").is_some() {
        let mut das: Vec<String> = p.packages().map(|(_, path, _)| path.to_owned()).filter(|x| x.contains("/AimEyes/DA_")).collect();
        das.sort();
        for d in &das {
            let h = p.header_by_path(d)?;
            let Some(i) = h.main_export() else { continue };
            let o = Object::load_ref(&p, ObjRef::Export { pkg: h.id, index: i as u32 })?;
            println!("{d}");
            for prop in &o.props.0 {
                println!("    {}[{}] = {:?}", prop.name, prop.array_index, prop.value);
            }
        }
        return Ok(());
    }
    let a = hlassets::export::aimeyes::scan(&p)?;
    println!("blink {} keys, length {:.3}s; double {} keys, length {:.3}s", a.blink.keys.len(), a.blink.length(), a.double_blink.keys.len(), a.double_blink.length());
    println!("micro-look {:?}, speaking focus {:?}, central {}", a.micro_look_s, a.speaking_focus_s, a.central_focus_weight);
    for i in 0..=20 {
        let t = a.blink.length() * i as f32 / 20.0;
        println!("t {t:.3} blink {:.3} double {:.3}", a.blink.sample(t), a.double_blink.sample(t * a.double_blink.length() / a.blink.length().max(1e-6)));
    }
    Ok(())
}
