//! `openhl assets soundscape-render <place> [options]` (rc86 audio): listen by measurement. Runs
//! the client's own soundscape for N seconds at one place and writes what it would have played
//! to a WAV: the ambience bed ([`super::ambience`] + [`super::beds`]), the placed emitters
//! ([`super::emitters`], one-shots through the real playback worker), the room reverb send and
//! HL's music director ([`crate::audio::engine`]), all mixed by kira exactly as in the game but
//! pulled from an offline output ([`crate::audio::out`]) instead of the sound card. No window, no
//! speakers. Paced at real time (`--speed` to go faster) so the decoder threads, Wwise-style
//! one-shot timers and the music clock behave as they do in play.
//!
//! Options: `--night`, `--secs N` (30), `--skip S` (4, warm-up not written), `--out file.wav`,
//! `--indoor 0|1` (else the place's region decides), `--only bed|emitters|music` (a stem),
//! `--speed X` (1). The place is a region key or `vol:<HL lerp volume name / tag value>`.
//!
//! rc109 room acoustics: `--source at:x,y,z` plays a test source there (default HL's charms-class
//! walla, `--source-event <event path>`), re-posted every 8 s through the real one-shot path, so
//! HL's rooms and portals decide what reaches the listener (`--only source` = that stem alone);
//! `--portal <i>=<0..1>` holds a portal shut / open; `--cases` lists the listener's room, its
//! portals and the rooms one and two portals away (with a point to stand in each) and exits.

use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use bevy::prelude::*;

use super::{Job, Sfx, SfxEvent, SfxSettings, SfxStop, ambience, areastate::AudioArea, emitters};
use crate::audio::{
    engine::Engine,
    graph::{self, MusicGraph},
    out,
    rules::{Activity, AreaInput, Rules},
};

/// Positional one-shots queued by the emitters: straight to the playback worker (the game's
/// queue adds a one-ray occlusion test against the level's colliders, which the render has not
/// loaded: every source counts as in line of sight).
fn drain(sfx: Option<Res<Sfx>>, settings: Res<SfxSettings>, mut events: MessageReader<SfxEvent>) {
    let Some(sfx) = sfx else {
        events.clear();
        return;
    };
    let listener = sfx.backend.lock().unwrap().as_ref().map(|b| b.listener_pos);
    let jobs = sfx.jobs.lock().unwrap();
    // `OPENHL_SFX_LOG=1`: the worker's per-voice lines, as in the game.
    let log = std::env::var("OPENHL_SFX_LOG").is_ok_and(|v| v == "1");
    for ev in events.read() {
        let dist_m = ev.pos.zip(listener).map(|(p, l)| p.distance(l));
        // rc109: HL's rooms and portals, as in the game.
        let heard = ev.pos.zip(listener).and_then(|(p, l)| super::acoustics::hear(l, p));
        let _ = jobs.send(Job { ev: ev.clone(), queued: Instant::now(), dist_m, occluded: false, heard, volume_db: settings.volume_db, muted: settings.muted, log });
    }
}

struct Opts {
    place: String,
    night: bool,
    secs: f32,
    skip: f32,
    out: std::path::PathBuf,
    indoor: Option<bool>,
    only: Option<String>,
    speed: f32,
    source: Option<Vec3>,
    source_event: String,
    portals: Vec<(u32, f32)>,
    cases: bool,
}

/// `at:x,y,z` (feet, as a log line gives it) -> the ear 1.6 m above.
fn at_point(s: &str) -> Result<Vec3> {
    let t = s.strip_prefix("at:").unwrap_or(s);
    let v: Vec<f32> = t.split(',').map(|x| x.trim().parse::<f32>()).collect::<Result<_, _>>().with_context(|| format!("{s}: want at:x,y,z"))?;
    anyhow::ensure!(v.len() == 3, "{s}: want at:x,y,z");
    Ok(Vec3::new(v[0], v[1] + 1.6, v[2]))
}

fn parse(args: &[String]) -> Result<Opts> {
    let mut o = Opts {
        place: String::new(),
        night: false,
        secs: 30.0,
        skip: 4.0,
        out: "soundscape.wav".into(),
        indoor: None,
        only: None,
        speed: 1.0,
        source: None,
        source_event: "/Game/WWise/Events/Ambience/Hogwarts/Charms/Amb_3D_charms_class_walla_loop".into(),
        portals: vec![],
        cases: false,
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || it.next().cloned().with_context(|| format!("{a} needs a value"));
        match a.as_str() {
            "--night" => o.night = true,
            "--secs" => o.secs = val()?.parse()?,
            "--skip" => o.skip = val()?.parse()?,
            "--out" => o.out = val()?.into(),
            "--indoor" => o.indoor = Some(val()? == "1"),
            "--only" => o.only = Some(val()?),
            "--speed" => o.speed = val()?.parse::<f32>()?.clamp(0.25, 8.0),
            "--source" => o.source = Some(at_point(&val()?)?),
            "--source-event" => o.source_event = val()?,
            "--portal" => {
                let v = val()?;
                let (i, x) = v.split_once('=').with_context(|| format!("--portal {v}: want <index>=<0..1>"))?;
                o.portals.push((i.parse()?, x.parse()?));
            }
            "--cases" => o.cases = true,
            p if !p.starts_with("--") => o.place = p.to_owned(),
            other => anyhow::bail!("unknown option {other}"),
        }
    }
    anyhow::ensure!(!o.place.is_empty(), "soundscape-render <place> [--night] [--secs N] [--skip S] [--out file.wav] [--indoor 0|1] [--only bed|emitters|music] [--speed X]");
    Ok(o)
}

/// `--cases`: the listener's room, each portal on it (open or shut) with the room behind and the
/// rooms one portal further, each with a point to stand in (Bevy feet, for `--source at:`).
fn print_cases(app: &mut App, listener: Vec3) -> Result<()> {
    let t0 = Instant::now();
    while super::acoustics::graph().is_none() && t0.elapsed() < Duration::from_secs(60) {
        app.update();
        std::thread::sleep(Duration::from_millis(20));
    }
    let g = super::acoustics::graph().context("HL's rooms did not load")?;
    let feet = |p: Vec3| format!("at:{:.2},{:.2},{:.2}", p.x, p.y - 1.6, p.z);
    let here = g.room_of(g.to_ue(listener));
    println!("cases: listener {} in {}", feet(listener), g.room_name(here));
    for (pi, next) in g.neighbours(here) {
        let p = g.portal_point(pi).unwrap_or(listener);
        let stand = next.and_then(|r| g.room_point(r));
        println!("  portal {pi} ({}) at {} -> {} stand {}", if g.is_open(pi) { "open" } else { "shut" }, feet(p), g.room_name(next), stand.map_or("-".into(), feet));
        for (pj, far) in g.neighbours(next).into_iter().filter(|(pj, far)| *pj != pi && *far != here) {
            let stand = far.and_then(|r| g.room_point(r));
            println!("      then portal {pj} ({}) -> {} stand {}", if g.is_open(pj) { "open" } else { "shut" }, g.room_name(far), stand.map_or("-".into(), feet));
        }
    }
    Ok(())
}

pub fn main(args: &[String]) -> Result<()> {
    let o = parse(args)?;
    let want = |s: &str| o.only.as_deref().is_none_or(|x| x == s);
    out::go_offline();
    let install = hlassets::locate::find_install()?;
    let rt = hlassets::export::world::rt_dir(&hlassets::locate::cache_dir(&install.build_id)?)?;
    let provider = hlassets::provider::Provider::for_install(&install)?;
    let (vols, _) = hlassets::export::lerp_volumes::load_or_scan(&provider, &rt.join("lerp_volumes.json"))?;
    drop(provider);
    let (rs, origin) = super::probe::world_regions(&rt)?;
    let pl = super::probe::place(&o.place, &vols, &rs, origin)?;
    let indoor = o.indoor.unwrap_or(pl.indoor);
    println!("render {} at ({:.1}, {:.1}, {:.1}): area {} ({}), indoor {indoor}, {}", o.place, pl.p.x, pl.p.y, pl.p.z, pl.region, pl.kind, if o.night { "night" } else { "day" });
    println!("  HL volume states: {:?}", pl.tags);

    let mut app = App::new();
    app.add_plugins((MinimalPlugins, bevy::log::LogPlugin { filter: "warn,openhl=info,client=info,openhl::sfx::emitters=debug".into(), ..default() }));
    let sfx = super::open().context("no SFX (install / audio)")?;
    app.insert_resource(sfx)
        .init_resource::<SfxSettings>()
        .insert_resource(AudioArea { tags: pl.tags.clone(), scalars: pl.scalars.clone(), indoor, region: Some((pl.region.clone(), pl.kind.clone())), tags_ready: true })
        .insert_resource(crate::daynight::DayNight { night: o.night, ..default() })
        .insert_resource(emitters::InteriorBoxes(super::probe::interior_boxes(&rs)))
        .add_message::<SfxEvent>()
        .add_message::<SfxStop>()
        .add_message::<crate::audio::MusicStinger>();
    app.world_mut().spawn((Camera3d::default(), Transform::from_translation(pl.p), GlobalTransform::from_translation(pl.p)));
    if want("bed") {
        app.add_systems(Update, ambience::ambience.before(drain));
    }
    if want("emitters") {
        app.add_systems(Update, emitters::drive.before(drain));
    }
    app.add_systems(Update, (drain, super::reverb::drive, super::acoustics::drive, super::apply_bus, super::update_listener, super::prune).chain());
    if o.cases {
        return print_cases(&mut app, pl.p);
    }
    if let Some(src) = o.source {
        let (event, listener, portals) = (o.source_event.clone(), pl.p, o.portals.clone());
        let mut next = 0.0f32;
        let mut forced = false;
        app.add_systems(Update, (move |sfx: Option<Res<Sfx>>, time: Res<Time>, mut out: MessageWriter<SfxEvent>| {
            let Some(sfx) = sfx else { return };
            // With the model on, wait for HL's rooms; off (`OPENHL_ACOUSTICS=0`), the rc108 rule.
            let g = super::acoustics::graph();
            if g.is_none() && super::acoustics::enabled() {
                return;
            }
            if !forced
                && let Some(g) = g
            {
                forced = true;
                for &(i, v) in &portals {
                    g.force(i, v);
                }
            }
            let now = time.elapsed_secs();
            if now < next {
                return;
            }
            next = now + 8.0;
            let Some(r) = emitters::resolve(&sfx, &event) else {
                println!("  source: {event} not in the install's banks");
                return;
            };
            let what = g.filter(|_| super::acoustics::enabled()).map_or("acoustics off".to_string(), |g| super::acoustics::describe(&g.hear(listener, src)));
            println!("  source at ({:.1}, {:.1}, {:.1}), {:.1} m: {what}", src.x, src.y, src.z, src.distance(listener));
            out.write(SfxEvent::at(r.bank, super::SfxTarget::Id(r.id), src));
        })
        .before(drain));
    }

    // Music, as the director would ask for it here (explore, this area, HL's volume states).
    let mut music = None;
    if want("music") {
        let settings = crate::audio::MusicSettings::default();
        let graph = MusicGraph::load(&MusicGraph::default_dir()?)?;
        let rules = Rules::load(settings.rules.as_deref())?;
        let mut area = AreaInput { region: Some(pl.region.clone()), kind: Some(pl.kind.clone()), map_region: None };
        if pl.kind == "castle_wing" {
            area.map_region = crate::audio::load_map_regions().into_iter().min_by(|a, b| a.pos.distance_squared(pl.p).total_cmp(&b.pos.distance_squared(pl.p))).map(|r| r.name);
        }
        let (mut states, label) = rules.states(&area, o.night, Activity::Explore);
        if crate::audio::hl_states_enabled() {
            for (g, v) in &pl.tags {
                states.entry(graph::wwise_id(g)).or_insert_with(|| graph::wwise_id(v));
            }
        }
        let mut engine = Engine::new(graph, true, 1);
        engine.set_master(settings.volume_db, settings.muted);
        println!("  music: {} at {:+.0} dB", label.as_deref().unwrap_or("-"), settings.volume_db);
        music = Some((engine, rules.root, states));
    }

    let rate = out::OFFLINE_RATE as usize;
    let tick = rate / 60;
    let total = ((o.secs + o.skip) * 60.0) as usize;
    let skip = (o.skip * 60.0) as usize;
    let mut wav: Vec<f32> = Vec::with_capacity(rate * 2 * o.secs as usize + tick * 2);
    let t0 = Instant::now();
    for i in 0..total {
        app.update();
        if let Some((engine, root, states)) = music.as_mut() {
            engine.update(*root, states);
            for l in engine.log.drain(..) {
                println!("  music: {l}");
            }
        }
        let mut buf = vec![];
        out::render(tick, &mut buf);
        if i >= skip {
            wav.extend_from_slice(&buf);
        }
        // Real-time pacing (scaled): decoders, one-shot timers and the clock see game time.
        let due = Duration::from_secs_f64((i + 1) as f64 / 60.0 / o.speed as f64);
        if let Some(wait) = due.checked_sub(t0.elapsed()) {
            std::thread::sleep(wait);
        }
    }
    if let Some(dir) = o.out.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    out::write_wav(&o.out, out::OFFLINE_RATE, &wav)?;
    let rms = (wav.iter().map(|s| (*s as f64).powi(2)).sum::<f64>() / wav.len().max(1) as f64).sqrt();
    println!("wrote {} ({:.1} s, rms {:.1} dBFS)", o.out.display(), wav.len() as f32 / 2.0 / rate as f32, 20.0 * rms.max(1e-9).log10());
    Ok(())
}
