//! rc111: the voice relay's room cull. The clients play a voice through HL's Wwise rooms and
//! portals (`hlassets::acoustics`, the client's `sfx::acoustics`): through a shut castle door or
//! a castle wall it is silence. The relay used to send those frames anyway (the 40 m range was its
//! only cull), so a listener in a busy castle decoded a class of voices it then muted. This module
//! loads the same HL rooms and portals and tells the relay when a talker → listener pair is
//! silent for sure, so its frames are not sent. No wire change: a client never knows.
//!
//! Conservative by design (a dropped voice that should be heard is worse than a wasted frame):
//! - every doorway starts open ([`Graph::unknown_open`]); only an Overland door the server itself
//!   holds shut (`doors.rs`, the same state the clients' doors follow) closes its doorway, and only
//!   [`DOOR_SWING_S`] after it shut (the clients' leaf swings closed over ~3 s);
//! - a room next door (one doorway away, open or shut) is always relayed: a client may run the
//!   next-door leak (`OPENHL_ACOUSTICS_LEAK_DB`, a client setting the server cannot see);
//! - within [`hlassets::acoustics::SEEN_DIRECT_M`] with no shut doorway on the straight line the
//!   client may hear it in plain view (its own collision ray): relayed;
//! - the listener is tested at the body and at four points [`CAMERA_REACH_M`] around it (a
//!   windowed client hears at its camera, which can sit behind the player in another room);
//! - no HL room data (a `--cache` server, a failed sweep), or a separate world HL gives fewer than
//!   two rooms (most dungeons): relayed on range alone;
//! - hysteresis: a pair is culled only after [`CULL_AFTER_S`] of "silent" (past the clients' 300 ms
//!   fade and 0.5 s pause), with a path limit [`ENTER_MARGIN_M`] / [`LEAVE_MARGIN_M`] past the
//!   voice range; a culled pair is re-tested every [`CULLED_EVERY_S`] and at once on any door
//!   change, and resumes on the first test that could hear it, before the client's own 5 Hz test
//!   and fade-in, so no first syllable is lost.
//!
//! `voice.room_cull = false` turns it off (range only, as rc110).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, mpsc};

use bevy::prelude::*;
use hlassets::acoustics::{Graph, Route, SEEN_DIRECT_M};
use shared::voice::VOICE_RANGE_M;

/// A door the server shut still counts open this long (s): the clients' leaf swings closed.
pub const DOOR_SWING_S: f32 = 4.0;
/// "Silent" this long (s) before a pair is culled.
pub const CULL_AFTER_S: f32 = 1.0;
/// A culled pair resumes when a doorway path is within the range plus this (m)...
pub const ENTER_MARGIN_M: f32 = 5.0;
/// ...and a relayed pair counts silent only past the range plus this (m).
pub const LEAVE_MARGIN_M: f32 = 8.0;
/// A culled pair is tested this often (s); a relayed one every [`RELAYED_EVERY_S`].
pub const CULLED_EVERY_S: f32 = 0.1;
pub const RELAYED_EVERY_S: f32 = 0.25;
/// Where a windowed client's camera may be, around the listener's body (m): rings at the default
/// arm and past the zoomed-out arm (the client's orbit camera: 4 m default, 8 m `DIST_MAX`; walls
/// pull it in), eight directions each.
pub const CAMERA_REACH_M: [f32; 2] = [4.0, 8.5];

/// Whether a voice from `talker` (Bevy, its head) can reach `listener` (its head) in `g`, with
/// doorway paths up to the voice range plus `margin` m. `true` whenever unsure.
pub fn could_hear(g: &Graph, listener: Vec3, talker: Vec3, margin: f32) -> bool {
    let (l, s) = (g.to_ue(listener), g.to_ue(talker));
    if g.same_space_ue(l, s) || g.next_door_ue(l, s) {
        return true;
    }
    // rc111 verify: a client may have shut a doorway the server counts open, and then its route
    // falls back to the wall (heard when it passes sound) or its plain-view ray, whatever route
    // the open doorway gives here (a long path past the range). So both come first. The
    // plain-view reach takes at most 2 m of the margin (a body walks ~0.5 m per test).
    if g.wall_passes_ue(l, s) || (listener.distance(talker) < SEEN_DIRECT_M + margin.min(2.0) && !g.shut_between_ue(l, s)) {
        return true;
    }
    let h = g.hear_ue(l, s);
    match h.route {
        Route::Direct | Route::Wall => true,
        Route::Portals(_) => h.dist_m <= VOICE_RANGE_M + margin,
        Route::Silent => false,
    }
}

/// [`could_hear`] from the listener's body or anywhere its camera may be.
pub fn could_hear_around(g: &Graph, listener: Vec3, talker: Vec3, margin: f32) -> bool {
    could_hear(g, listener, talker, margin)
        || CAMERA_REACH_M.iter().any(|r| {
            (0..8).any(|k| {
                let a = k as f32 * std::f32::consts::FRAC_PI_4;
                could_hear(g, listener + Vec3::new(a.cos() * r, 1.0, a.sin() * r), talker, margin)
            })
        })
}

#[derive(Clone, Copy)]
struct Pair {
    relay: bool,
    quiet_since: Option<f32>,
    next: f32,
    doors: u64,
}

struct Loaded {
    data: hlassets::reverb::ReverbData,
    origin: [f64; 3],
    rt: std::path::PathBuf,
}

/// HL's rooms for the relay, and each pair's state.
#[derive(Resource, Default)]
pub struct VoiceRooms {
    rx: Option<Mutex<mpsc::Receiver<anyhow::Result<Loaded>>>>,
    started: bool,
    loaded: Option<Arc<Loaded>>,
    overland: Option<Arc<Graph>>,
    worlds: HashMap<String, Option<Arc<Graph>>>,
    /// Door id -> the portals it stands in (Overland).
    door_links: HashMap<String, Vec<u32>>,
    /// Door id -> when the server last held it open.
    door_open_at: HashMap<String, f32>,
    /// The doorways the server's doors hold shut now, and a counter bumped when they change.
    shut: Vec<u32>,
    doors_gen: u64,
    pairs: HashMap<(u64, u64), Pair>,
}

impl VoiceRooms {
    /// The graph for world `key` (`"overland"` or a dungeon key); `None`: relay on range alone.
    fn graph(&mut self, key: &str) -> Option<Arc<Graph>> {
        if key == "overland" {
            return self.overland.clone();
        }
        let l = self.loaded.clone()?;
        self.worlds
            .entry(key.to_owned())
            .or_insert_with(|| {
                let levels = hlassets::acoustics::separate_world_levels(&l.rt, key)?;
                let (rooms, portals) = hlassets::acoustics::of_levels(&l.data.rooms, &l.data.portals, &levels);
                let mut g = Graph::new(&rooms, &portals, l.data.envs.as_ref(), [0.0; 3]);
                g.unknown_open = true;
                g.set_state(&HashMap::new());
                info!("voice: room cull in {key}: {} rooms, {} doorways{}", g.room_count(), g.portal_count(), if g.room_count() < 2 { " (fewer than two rooms: range only there)" } else { "" });
                (g.room_count() >= 2).then(|| Arc::new(g))
            })
            .clone()
    }

    /// Whether the relay sends `talker`'s frames to `listener` now (heads, Bevy, world `key`).
    pub fn relay(&mut self, key: &str, talker: (u64, Vec3), listener: (u64, Vec3), now: f32) -> bool {
        if !crate::voice::ROOM_CULL.get() {
            return true;
        }
        let Some(g) = self.graph(key) else { return true };
        let gen_now = self.doors_gen;
        let p = self.pairs.entry((talker.0, listener.0)).or_insert(Pair { relay: true, quiet_since: None, next: 0.0, doors: gen_now });
        if now < p.next && p.doors == gen_now {
            return p.relay;
        }
        p.doors = gen_now;
        p.next = now + if p.relay { RELAYED_EVERY_S } else { CULLED_EVERY_S };
        let margin = if p.relay { LEAVE_MARGIN_M } else { ENTER_MARGIN_M };
        let was = p.relay;
        if could_hear_around(&g, listener.1, talker.1, margin) {
            p.relay = true;
            p.quiet_since = None;
        } else {
            let since = *p.quiet_since.get_or_insert(now);
            if now - since >= CULL_AFTER_S {
                p.relay = false;
            }
        }
        if p.relay != was {
            debug!("voice: room cull {:#x} -> {:#x}: {} (talker {:.1}, listener {:.1})", talker.0, listener.0, if p.relay { "relayed again" } else { "culled" }, talker.1, listener.1);
        }
        p.relay
    }

    /// Forgets pairs with a player who left.
    pub fn retain(&mut self, live: &std::collections::HashSet<u64>) {
        self.pairs.retain(|(a, b), _| live.contains(a) && live.contains(b));
    }
}

/// Loads HL's rooms once (a background thread: the cached sweep, else a fresh one from the install,
/// as the clients do) and follows the server's doors.
pub fn drive(time: Res<Time>, mut rooms: ResMut<VoiceRooms>, doors: Option<Res<crate::doors::Doors>>) {
    if !crate::voice::ROOM_CULL.get() {
        return;
    }
    if !rooms.started {
        rooms.started = true;
        let (tx, rx) = mpsc::channel();
        rooms.rx = Some(Mutex::new(rx));
        let spawned = std::thread::Builder::new().name("openhl-voicerooms".into()).spawn(move || {
            let run = || -> anyhow::Result<Loaded> {
                let install = hlassets::locate::find_install()?;
                let rt = hlassets::export::world::rt_dir(&hlassets::locate::cache_dir(&install.build_id)?)?;
                let cache = rt.join("reverb.json");
                // A first start builds the world index meanwhile: the sweep places streamed levels
                // by its hints (`ak_rooms::streamer_hints`), so wait for it (at most 10 min).
                for _ in 0..300 {
                    if rt.join("index.json").exists() {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_secs(2));
                }
                let data = match hlassets::reverb::load_cached(&cache) {
                    Some(d) => d,
                    None => {
                        let p = hlassets::provider::Provider::for_install(&install)?;
                        let sfx = hlassets::sfx::SfxCache::open(&install)?;
                        hlassets::reverb::load_or_scan(&p, &sfx, &cache)?.0
                    }
                };
                let origin = std::fs::read(rt.join("world").join("world.json"))
                    .ok()
                    .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                    .and_then(|v| v.get("origin_ue_cm").and_then(|o| o.as_array()).map(|a| a.iter().map(|x| x.as_f64().unwrap_or(0.0)).collect::<Vec<_>>()))
                    .and_then(|v| <[f64; 3]>::try_from(v).ok())
                    .unwrap_or([354430.0, -443246.0, -83000.0]);
                Ok(Loaded { data, origin, rt })
            };
            let _ = tx.send(run());
        });
        if let Err(e) = spawned {
            warn!("voice: room cull off (no thread: {e})");
        }
    }
    if let Some(rx) = rooms.rx.take() {
        match rx.lock().ok().and_then(|r| r.try_recv().ok()) {
            Some(Ok(l)) => {
                let mut g = Graph::new(&l.data.rooms, &l.data.portals, l.data.envs.as_ref(), l.origin);
                g.unknown_open = true;
                g.set_state(&HashMap::new());
                info!("voice: room cull on: {} HL rooms, {} doorways (all open unless the server holds their door shut; next door always relayed)", g.room_count(), g.portal_count());
                rooms.overland = Some(Arc::new(g));
                rooms.loaded = Some(Arc::new(l));
            }
            Some(Err(e)) => warn!("voice: room cull off: no HL room data ({e:#})"),
            None => rooms.rx = Some(rx),
        }
    }
    // The server's doors: a doorway is shut only while every door in it has been shut a while.
    let (Some(g), Some(doors)) = (rooms.overland.clone(), doors) else { return };
    let now = time.elapsed_secs();
    let st = &mut *rooms;
    let mut by_portal: HashMap<u32, f32> = HashMap::new();
    for (id, pos, open) in crate::doors::door_states(&doors) {
        if open {
            st.door_open_at.insert(id.to_owned(), now);
        }
        let swinging = st.door_open_at.get(id).is_some_and(|t| now - *t < DOOR_SWING_S);
        let links = st.door_links.entry(id.to_owned()).or_insert_with(|| g.portals_at_door(g.to_ue(pos)));
        for &p in links.iter() {
            let v = by_portal.entry(p).or_insert(0.0);
            *v = v.max(if open || swinging { 1.0 } else { 0.0 });
        }
    }
    let mut shut: Vec<u32> = by_portal.iter().filter(|(_, v)| **v < 0.5).map(|(p, _)| *p).collect();
    shut.sort_unstable();
    if shut != st.shut {
        debug!("voice: room cull: {} of {} door-linked doorways held shut by the server's doors", shut.len(), by_portal.len());
        st.shut = shut;
        st.doors_gen += 1;
        g.set_state(&by_portal);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hlassets::export::ak_rooms::{Portal, Room};

    fn room(c: [f64; 3], half: [f64; 3]) -> Room {
        Room { bus: "IndoorHogwartsSmall".into(), level: "L".into(), ue: c, rot: [0.0, 0.0, 0.0, 1.0], half_cm: half, priority: 1.0, room: true, room_priority: 1.0, wall_occlusion: 1.0, send: 1.0, reverb: true }
    }

    /// A corridor A (y -290..290) with classroom B north (door at x 0, shut by HL), store room C
    /// north of B (open archway at x 600), and annex D east of A with no doorway. Origin 0.
    fn castle() -> Graph {
        castle_with(1000.0)
    }

    /// [`castle`] with corridor A reaching `west` cm west of x 0.
    fn castle_with(west: f64) -> Graph {
        let rooms = vec![
            room([(1000.0 - west) / 2.0, 0.0, 150.0], [(1000.0 + west) / 2.0, 290.0, 150.0]),
            room([0.0, 800.0, 150.0], [1000.0, 490.0, 150.0]),
            room([600.0, 1800.0, 150.0], [400.0, 490.0, 150.0]),
            room([1600.0, 0.0, 150.0], [590.0, 290.0, 150.0]),
        ];
        let s = std::f64::consts::FRAC_1_SQRT_2;
        let door = |c: [f64; 3], closed: bool| Portal { level: "L".into(), name: "P".into(), ue: c, rot: [0.0, 0.0, s, s], half_cm: [20.0, 80.0, 120.0], closed, door: closed.then(|| "L:BP_Door_Template".into()) };
        // HL's curve shape (Init.bnk, synthetic copy): full transmission loss = silent.
        use hlassets::reverb::{EnvCurve, ObsOcc};
        let c = |pts: &[(f32, f32, u32)], scaling: u8| EnvCurve { enabled: true, scaling, points: pts.to_vec() };
        let curves = ObsOcc {
            obstruction: [c(&[(0.0, 0.0, 7), (100.0, -0.7488, 4)], 2), c(&[(0.0, 0.0, 4), (100.0, 57.0, 4)], 0), EnvCurve::default()],
            occlusion: [c(&[(0.0, 0.0, 7), (100.0, -1.0, 4)], 2), c(&[(0.0, 0.0, 4), (100.0, 60.0, 4)], 0), EnvCurve::default()],
        };
        let mut g = Graph::new(&rooms, &[door([0.0, 300.0, 120.0], true), door([600.0, 1300.0, 120.0], true)], Some(&curves), [0.0; 3]);
        g.unknown_open = true;
        g.set_state(&HashMap::new());
        g
    }

    fn at(x: f64, y: f64) -> Vec3 {
        Vec3::new((x / 100.0) as f32, 1.6, (y / 100.0) as f32)
    }

    #[test]
    fn next_door_and_unknown_doors_are_relayed() {
        let g = castle();
        // Corridor -> classroom: next door, relayed whatever the door does (the client's leak).
        g.set_state(&HashMap::from([(0, 0.0)]));
        assert!(could_hear(&g, at(600.0, 0.0), at(0.0, 700.0), 5.0));
        // The store room two doors away through a door the server holds shut: culled.
        // (26 m apart: past the plain-view reach with no margin; the margin keeps it relayed.)
        assert!(!could_hear(&g, at(-800.0, 0.0), at(800.0, 2100.0), 0.0));
        assert!(could_hear(&g, at(-800.0, 0.0), at(800.0, 2100.0), 5.0));
        // No door state (all open): relayed.
        g.set_state(&HashMap::new());
        assert!(could_hear(&g, at(-800.0, 0.0), at(800.0, 2100.0), 0.0));
    }

    #[test]
    fn a_walled_room_with_no_doorway_is_culled_unless_in_view() {
        let g = castle();
        // The annex D shares only a wall with the classroom B (no portal, not next door): silent.
        // 26 m apart with no shut doorway on the line, beyond the plain-view reach: culled.
        assert!(!could_hear(&g, at(-900.0, 900.0), at(1800.0, 0.0), 0.0));
        // Within the plain-view reach: relayed (the client's ray decides).
        assert!(could_hear(&g, at(900.0, 900.0), at(1400.0, 0.0), 0.0));
    }

    #[test]
    fn a_pair_is_culled_after_the_hold_and_resumes_at_once() {
        crate::voice::tuning::register();
        // The cull ships off (`voice.room_cull` false); this test turns it on.
        crate::props_cfg::with_layers(|l| l.set_console("voice.room_cull", &shared::props::PropValue::Bool(true))).expect("voice.room_cull");
        // A long corridor: the listener stays past the plain-view reach from every camera point.
        let mut r = VoiceRooms { overland: Some(Arc::new(castle_with(2400.0))), ..Default::default() };
        r.overland.as_ref().unwrap().set_state(&HashMap::from([(0, 0.0)]));
        // 40 m apart (past the plain-view reach from every camera point), two doorways, the first shut.
        let (talker, far) = ((1, at(900.0, 2250.0)), (2, at(-2200.0, -250.0)));
        assert!(r.relay("overland", talker, far, 0.0), "relayed until silent for the hold");
        assert!(r.relay("overland", talker, far, 0.5));
        assert!(!r.relay("overland", talker, far, 1.3), "culled after {CULL_AFTER_S} s");
        // The door opens: the next frame re-tests at once (door change) and relays.
        r.overland.as_ref().unwrap().set_state(&HashMap::new());
        r.doors_gen += 1;
        assert!(r.relay("overland", talker, far, 1.31));
        // No data for a dungeon: relayed.
        assert!(r.relay("Cav_Dungeon_03", talker, far, 2.0));
        crate::props_cfg::with_layers(|l| l.reset_console("voice.room_cull")).expect("reset");
        // Off (the default): the same silent pair is relayed on range alone.
        assert!(r.relay("overland", talker, far, 5.0));
    }

    /// rc111 verify: a zoomed-out camera (8 m arm) can stand within the plain-view reach of a
    /// talker the body cannot hear: relayed.
    #[test]
    fn a_zoomed_out_camera_keeps_the_voice() {
        let g = castle_with(2400.0);
        // Body in the corridor 34 m west of the walled annex D, no doorway between.
        let (body, talker) = (at(-1700.0, 0.0), at(1700.0, 0.0));
        assert!(!could_hear(&g, body, talker, ENTER_MARGIN_M), "the body alone hears nothing");
        assert!(could_hear_around(&g, body, talker, ENTER_MARGIN_M), "the camera 8.5 m east is within the plain-view reach");
    }

    /// rc111 verify (real data, `OPENHL_RC111_RT=<rt dir>`, `--ignored --nocapture`): random
    /// talker / listener pairs within the voice range in the castle; the listener's ear (a windowed
    /// client's camera) up to 8.5 m from its body. Any pair a client could hear (HL's start state or
    /// every doorway open, leak 0 or -30, plain view assumed clear) that the cull would drop is a
    /// failure; prints them.
    #[test]
    #[ignore]
    fn real_data_never_culls_an_audible_pair() {
        let Some(rt) = std::env::var_os("OPENHL_RC111_RT").map(std::path::PathBuf::from) else { return };
        let data = hlassets::reverb::load_cached(&rt.join("reverb.json")).expect("reverb.json");
        let o = [354430.0, -443246.0, -83000.0];
        let mk = |open_all: bool, leak: f32| {
            let mut g = Graph::new(&data.rooms, &data.portals, data.envs.as_ref(), o);
            g.unknown_open = open_all;
            g.leak_db = leak;
            g.set_state(&HashMap::new());
            g
        };
        let server = mk(true, 0.0);
        let clients = [("hl", mk(false, 0.0)), ("hl-leak", mk(false, -30.0)), ("open-leak", mk(true, -30.0))];
        let audible = |g: &Graph, ear: Vec3, t: Vec3| {
            let h = g.hear(ear, t);
            if h.through_wall() && ear.distance(t) < SEEN_DIRECT_M && !g.shut_between_ue(g.to_ue(ear), g.to_ue(t)) {
                return true;
            }
            match h.route {
                Route::Direct => ear.distance(t) < VOICE_RANGE_M,
                Route::Wall => h.gain_db > hlassets::acoustics::SILENT_DB + 1.0,
                Route::Portals(_) => h.dist_m < VOICE_RANGE_M,
                Route::Silent => false,
            }
        };
        let centre = Vec3::new(100.0, 0.0, -150.0);
        let pts: Vec<Vec3> = (0..server.room_count() as u32).filter_map(|s| server.room_point(s)).filter(|p| p.distance(centre) < 350.0).collect();
        let mut seed: u64 = 0x9e3779b97f4a7c15;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as f32 / (1u64 << 53) as f32
        };
        let n: usize = std::env::var("OPENHL_RC111_PAIRS").ok().and_then(|v| v.parse().ok()).unwrap_or(20000);
        let (mut tested, mut heard, mut culled, mut fails) = (0usize, [0usize; 3], 0usize, [0usize; 3]);
        let mut shown = 0;
        let mut old_fails = [0usize; 3];
        while tested < n {
            let a = pts[(rnd() * pts.len() as f32) as usize % pts.len()];
            let b = pts[(rnd() * pts.len() as f32) as usize % pts.len()];
            let j = |r: &mut dyn FnMut() -> f32| Vec3::new((r() - 0.5) * 6.0, 0.0, (r() - 0.5) * 6.0);
            let (body, talker) = (a + j(&mut rnd), b + j(&mut rnd));
            if body.distance(talker) > VOICE_RANGE_M {
                continue;
            }
            tested += 1;
            // The ear: the body (headless), within 4 m, or 4-8.5 m (zoomed-out camera).
            let band = tested % 3;
            let r = [0.0, rnd() * 4.0, 4.0 + rnd() * 4.5][band];
            let ang = rnd() * std::f32::consts::TAU;
            let ear = body + if band == 0 { Vec3::ZERO } else { Vec3::new(ang.cos() * r, 1.0, ang.sin() * r) };
            let keep = could_hear_around(&server, body, talker, ENTER_MARGIN_M);
            // As first built: four points 4 m around.
            let keep_old = could_hear(&server, body, talker, ENTER_MARGIN_M) || [Vec3::X, Vec3::NEG_X, Vec3::Z, Vec3::NEG_Z].iter().any(|d| could_hear(&server, body + *d * 4.0 + Vec3::Y, talker, ENTER_MARGIN_M));
            culled += !keep as usize;
            for (k, (name, g)) in clients.iter().enumerate() {
                if audible(g, ear, talker) {
                    heard[band] += (k == 0) as usize;
                    old_fails[band] += !keep_old as usize;
                    if !keep {
                        fails[band] += 1;
                        if shown < 25 {
                            shown += 1;
                            let h = g.hear(ear, talker);
                            println!("FAIL [{name}] band {band} body {body:.1} ear {ear:.1} talker {talker:.1}: {}", hlassets::acoustics::describe_in(g, &h));
                        }
                    }
                }
            }
        }
        println!("pairs {tested} (within {VOICE_RANGE_M} m), cull drops {culled}; heard by an HL-state client per ear band [body, <=4 m, 4-8.5 m] {heard:?}; audible-but-culled (any client variant) {fails:?}; with the first 4-point ring (these rules) {old_fails:?}");
    }

    #[test]
    fn drive_initialises() {
        crate::voice::tuning::register();
        let mut app = App::new();
        // `started`: no load thread (it would read the install and write a cache).
        app.add_plugins(MinimalPlugins).insert_resource(VoiceRooms { started: true, ..Default::default() }).add_systems(Update, drive);
        app.update();
    }
}
