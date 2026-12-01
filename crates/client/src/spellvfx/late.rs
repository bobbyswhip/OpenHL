//! Systems loaded into the [`Library`] on demand, after its startup load: the level-placed VFX
//! (`crate::world::levelfx`) name their HL Niagara systems as tiers stream in, so only the ones
//! near the player are decoded, compiled (HL's VectorVM scripts + GPU compute shaders) and get
//! their materials / textures / meshes. Requests are batched (one background load at a time,
//! [`BATCH_WAIT_S`] after the last request) and merged on the main thread exactly as the startup
//! load is ([`super::load_library`]); a loaded system is then playable with [`super::play_system`]
//! or [`play_placed`].
//!
//! `OPENHL_SPELLVFX_LATE=0` refuses every request (A/B: only the startup library plays).

use std::collections::HashSet;

use super::*;

/// Wait this long after the last request before starting a load (tiers stream in bursts).
const BATCH_WAIT_S: f32 = 1.0;
/// At most this many systems per background load (the rest wait for the next one).
const MAX_BATCH: usize = 48;

/// The on-demand queue (see the module doc).
#[derive(Resource, Default)]
pub struct LateSystems {
    queue: Vec<String>,
    /// Every path ever requested (queued, loading, loaded or failed).
    seen: HashSet<String>,
    task: Option<Task<LoadResult>>,
    last_request: f32,
    /// Systems loaded / failed so far.
    pub loaded: usize,
    pub failed: usize,
    /// Texture handles of late loads (materials of a later load may share them).
    textures: HashMap<String, Handle<Image>>,
    /// Systems in the running load.
    in_flight: usize,
}

fn disabled() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| std::env::var("OPENHL_SPELLVFX_LATE").is_ok_and(|v| v == "0"))
}

impl LateSystems {
    /// Asks for `paths` (Niagara package paths) to be loaded; paths the library already has or
    /// that were asked for before are ignored. Returns how many were queued.
    pub fn request<'a>(&mut self, lib: &Library, now: f32, paths: impl IntoIterator<Item = &'a str>) -> usize {
        if disabled() || !real_enabled() {
            return 0;
        }
        let mut n = 0;
        for p in paths {
            if self.seen.contains(p) || lib.chains.contains_key(&extra_key(p)) {
                continue;
            }
            self.seen.insert(p.to_owned());
            self.queue.push(p.to_owned());
            n += 1;
        }
        if n > 0 {
            self.last_request = now;
        }
        n
    }

    /// Whether `path` was ever asked for (queued, loading, loaded or failed).
    pub fn requested(&self, path: &str) -> bool {
        self.seen.contains(path)
    }

    /// Requests still waiting or loading.
    pub fn pending(&self) -> usize {
        self.queue.len() + usize::from(self.task.is_some())
    }
}

pub(super) fn build(app: &mut App) {
    app.init_resource::<LateSystems>().add_systems(Update, late_load.after(load_library));
}

/// Starts batched loads and merges finished ones into the library.
fn late_load(
    time: Res<Time<Real>>,
    mut late: ResMut<LateSystems>,
    mut lib: ResMut<Library>,
    mut images: ResMut<Assets<Image>>,
    mut mats: ResMut<Assets<render::SpellVfxMaterial>>,
    mut gpu: ResMut<render::GpuLibrary>,
) {
    if !lib.ready() {
        return;
    }
    let now = time.elapsed_secs();
    if let Some(task) = late.task.as_mut() {
        let Some(res) = block_on(future::poll_once(task)) else { return };
        late.task = None;
        let LoadResult { chains, materials, textures, meshes, report } = res;
        for r in &report {
            info!("spellvfx late: {r}");
        }
        for (path, t) in textures {
            let mut img = t.into_image();
            img.sampler = bevy::image::ImageSampler::Descriptor(bevy::image::ImageSamplerDescriptor {
                address_mode_u: bevy::image::ImageAddressMode::Repeat,
                address_mode_v: bevy::image::ImageAddressMode::Repeat,
                mag_filter: bevy::image::ImageFilterMode::Linear,
                min_filter: bevy::image::ImageFilterMode::Linear,
                mipmap_filter: bevy::image::ImageFilterMode::Linear,
                ..default()
            });
            let h = images.add(img);
            late.textures.insert(path, h);
        }
        // Only the new materials are built; their textures may be earlier late loads'.
        let new_mats: HashMap<String, MatInfo> = materials.into_iter().filter(|(k, _)| !gpu.materials.contains_key(k)).collect();
        let tex = late.textures.clone();
        gpu.build(&new_mats, &tex, &mut images, &mut mats);
        for (k, m) in meshes {
            gpu.meshes.entry(k).or_insert_with(|| Arc::new(m));
        }
        let ok = chains.len();
        lib.chains.extend(chains);
        lib.stats.materials += new_mats.len();
        lib.materials.extend(new_mats);
        late.loaded += ok;
        late.failed += late.in_flight.saturating_sub(ok);
        late.in_flight = 0;
        return;
    }
    if late.queue.is_empty() || now - late.last_request < BATCH_WAIT_S {
        return;
    }
    let take = late.queue.len().min(MAX_BATCH);
    let batch: Vec<String> = late.queue.drain(..take).collect();
    late.in_flight = batch.len();
    // What the library already holds is not loaded again.
    let known_mats: HashSet<String> = gpu.materials.keys().cloned().collect();
    let known_meshes: HashSet<String> = gpu.meshes.keys().cloned().collect();
    let known_tex: HashSet<String> = late.textures.keys().cloned().collect();
    late.task = Some(AsyncComputeTaskPool::get().spawn(async move { load_batch(batch, known_mats, known_meshes, known_tex) }));
}

/// Background: the startup load's steps ([`super::load_all`]) for `paths` alone.
fn load_batch(paths: Vec<String>, known_mats: HashSet<String>, known_meshes: HashSet<String>, known_tex: HashSet<String>) -> LoadResult {
    let t0 = std::time::Instant::now();
    let mut out = LoadResult { chains: HashMap::new(), materials: HashMap::new(), textures: HashMap::new(), meshes: HashMap::new(), report: vec![] };
    let p = match crate::world::direct::shared_provider() {
        Ok(p) => p,
        Err(e) => {
            out.report.push(format!("no install ({e:#})"));
            return out;
        }
    };
    let mut pending: Vec<(String, sim::CompiledSystem, Vec<Vec<Option<String>>>)> = vec![];
    let mut failed = 0;
    for path in &paths {
        // A malformed system must never take the client down: a panic is a failed load.
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            asset::load_system(&p, path).and_then(|sys| {
                let materials: Vec<Vec<Option<String>>> = sys.emitters.iter().map(|e| e.renderers.iter().map(|r| r.material.clone().or_else(|| r.meshes.first().map(|m| format!("mesh:{m}")))).collect()).collect();
                sim::CompiledSystem::new(sys).map(|cs| (cs, materials))
            })
        }));
        match r {
            Ok(Ok((cs, m))) => pending.push((path.clone(), cs, m)),
            Ok(Err(e)) => {
                failed += 1;
                out.report.push(format!("{path}: {e:#}"));
            }
            Err(_) => {
                failed += 1;
                out.report.push(format!("{path}: panicked while loading"));
            }
        }
    }
    // HL's compute shaders for the GPU emitters (cached per game build, as the startup load).
    let mut gpu_jobs: Vec<(usize, usize, asset::Script)> = vec![];
    for (k, (_, cs, _)) in pending.iter().enumerate() {
        for (i, s) in cs.gpu_scripts() {
            gpu_jobs.push((k, i, s));
        }
    }
    if !gpu_jobs.is_empty() {
        let cache = hlassets::locate::find_install().ok().and_then(|i| hlassets::locate::cache_dir(&i.build_id).ok()).map(|d| d.join("spellvfx_gpu_v1"));
        let built = hlassets::niagara::gpu::build_programs(&p, &gpu_jobs.iter().map(|j| j.2.clone()).collect::<Vec<_>>(), cache.as_deref());
        for ((k, i, _), b) in gpu_jobs.iter().zip(built) {
            match b {
                Ok(prog) => pending[*k].1.attach_gpu([(*i, prog)]),
                Err(e) => out.report.push(format!("GPU emitter {}#{i}: {e:#}", pending[*k].0)),
            }
        }
    }
    let mut effect_types: HashMap<String, Option<hlassets::props::Properties>> = HashMap::new();
    let mut systems: Vec<Arc<LoadedSystem>> = vec![];
    for (path, cs, materials) in pending {
        let et = cs.system.effect_type.as_ref().and_then(|t| effect_types.entry(t.clone()).or_insert_with(|| scalability::load_effect_type(&p, t)).clone());
        let tiers = [0, 1, 2, 3].map(|q| scalability::resolve(&cs.system, et.as_ref(), q));
        let collides = cs.emitters.iter().any(|e| e.runnable() && e.uses_collision());
        let ls = Arc::new(LoadedSystem { path: path.clone(), compiled: Arc::new(cs), materials, tiers, collides });
        let mut c = Chain::default();
        c.stages.insert("World".to_owned(), (vec![super::StageSystem::world(ls.clone())], vec![]));
        out.chains.insert(extra_key(&path), c);
        systems.push(ls);
    }
    for ls in &systems {
        for e in &ls.compiled.emitters {
            for r in &e.emitter.renderers {
                for path in r.material.iter().chain(r.override_materials.iter().flatten()) {
                    if !known_mats.contains(path) {
                        let first = !out.materials.contains_key(path);
                        let mi = out.materials.entry(path.clone()).or_insert_with(|| render::mat_info(&p, path, &r.kind));
                        render::view_face_for(mi, e.cascade, first);
                    }
                }
                for m in &r.meshes {
                    let key = format!("mesh:{m}");
                    if !known_meshes.contains(&key)
                        && !out.meshes.contains_key(&key)
                        && let Some(md) = render::load_mesh(&p, m)
                    {
                        for mp in md.materials.iter().flatten() {
                            if !known_mats.contains(mp) {
                                let first = !out.materials.contains_key(mp);
                                let mi = out.materials.entry(mp.clone()).or_insert_with(|| render::mat_info(&p, mp, "mesh"));
                                render::view_face_for(mi, e.cascade, first);
                            }
                        }
                        out.meshes.insert(key, md);
                    }
                }
            }
        }
    }
    let tex_paths: std::collections::BTreeSet<String> = out.materials.values().flat_map(|m| m.textures.iter().flatten().cloned()).filter(|t| !known_tex.contains(t)).collect();
    for path in tex_paths {
        match crate::ui_theme::load_tex_vfx(&p, &path, 1024) {
            Ok(t) => {
                out.textures.insert(path, t);
            }
            Err(e) => out.report.push(format!("texture {path}: {e:#}")),
        }
    }
    out.report.push(format!(
        "{} of {} requested systems loaded ({failed} failed), {} materials, {} textures, {} meshes in {:.0} ms",
        out.chains.len(),
        paths.len(),
        out.materials.len(),
        out.textures.len(),
        out.meshes.len(),
        t0.elapsed().as_secs_f32() * 1000.0
    ));
    out
}

/// Plays a loaded [`EXTRA_SYSTEMS`] / [`LateSystems`] system as a placed component: at `pos`
/// with HL's own component rotation `rot_ue` (UE world quaternion) and scale `scale_ue` (UE
/// axes), `user` parameters set, looping until stopped (`max_age` infinite: the ambient tick
/// rate applies). Its floor is looked for once ([`super::ground_effects`]) when an emitter
/// collides. Nothing plays when the library has no such system.
pub fn play_placed(commands: &mut Commands, lib: &Library, path: &str, pos: Vec3, rot_ue: [f32; 4], scale_ue: [f32; 3], user: &[(String, Vec<f32>)]) -> Played {
    play_placed_following(commands, lib, path, pos, rot_ue, scale_ue, user, None)
}

/// [`play_placed`] riding `follow`'s position (HL's ambient volume container attached to the
/// player, `world::levelfx`); the followed entity's despawn deactivates it where it stands.
#[allow(clippy::too_many_arguments)]
pub fn play_placed_following(commands: &mut Commands, lib: &Library, path: &str, pos: Vec3, rot_ue: [f32; 4], scale_ue: [f32; 3], user: &[(String, Vec<f32>)], follow: Option<Entity>) -> Played {
    let mut out = Played::default();
    if !lib.ready() {
        return out;
    }
    let Some((systems, _)) = lib.chains.get(&extra_key(path)).and_then(|c| c.stages.get("World")) else { return out };
    let tier = (lib.quality as usize).min(3);
    // The same pattern on every client: seeded by where it stands.
    let seed = (pos.x.to_bits() as u64) << 32 ^ (pos.y.to_bits() as u64) << 11 ^ pos.z.to_bits() as u64;
    for st in systems {
        let ls = &st.sys;
        let mut inst = sim::Instance::new(ls.compiled.clone(), seed | 1);
        inst.set_scalability(&ls.tiers[tier].1);
        inst.owner.position = to_ue(pos);
        inst.owner.rotation = rot_ue;
        inst.owner.scale = scale_ue;
        for (n, v) in user {
            inst.set_user(n, &v.iter().flat_map(|f| f.to_le_bytes()).collect::<Vec<u8>>());
        }
        let owner = inst.owner;
        let fx = Effect {
            view: Arc::new(sim::Snapshot { owner, ..Default::default() }),
            sim: SimSlot::Idle(Box::new(inst)),
            sys: ls.clone(),
            follow,
            rot_ue,
            age: 0.0,
            max_age: f32::INFINITY,
            attach: Attach::None,
            stopping: false,
            culled: false,
            owner,
            pending_dt: 0.0,
            tier,
            body_pts: None,
            body_topo: None,
            ground: None,
            world: None,
            ground_looked: false,
            user_set: vec![],
            stop_age: None,
            catchup: 0.0,
        };
        out.effects.push(commands.spawn((Name::new(format!("HL level fx {}", ls.path.rsplit('/').next().unwrap_or(""))), fx)).id());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_dedupe_and_batch() {
        let lib = Library::default();
        let mut late = LateSystems::default();
        assert_eq!(late.request(&lib, 1.0, ["/Game/VFX/A", "/Game/VFX/B", "/Game/VFX/A"]), 2);
        assert_eq!(late.request(&lib, 2.0, ["/Game/VFX/B"]), 0, "asked before");
        assert_eq!(late.pending(), 2);
        assert_eq!(late.last_request, 1.0);
    }

    #[test]
    fn late_load_initialises_in_world() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_plugins(bevy::asset::AssetPlugin::default()).init_asset::<Image>().init_asset::<render::SpellVfxMaterial>();
        app.init_resource::<Library>().init_resource::<render::GpuLibrary>().init_resource::<LateSystems>();
        app.add_systems(Update, late_load);
        app.update();
        app.update();
    }
}
