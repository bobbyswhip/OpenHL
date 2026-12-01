//! Alohomora (docs/design/spell-world-interactions.md, "Alohomora"; rules in `shared::locks`):
//! HL's padlocked doors and chests. E on a padlock opens the lock minigame — HL's own is a
//! stick-turning puzzle (`BP_AlohomoraLock`, whose graph we can't run), ours keeps its shape:
//! turn the dial (mouse, or A / D) until the lock glows, hold it there and the tumbler clicks;
//! harder locks have more tumblers and tighter sweet spots. Solving it asks the server
//! (`UnlockRequest`), which checks reach, the lock and the player's Alohomora level and unlocks
//! (a door for everyone, a chest for this player); offline the objects module's own `Unlock`
//! request does it.
//!
//! Bots (`InputSource::Scripted`) solve it themselves at a human-ish pace, so `use` script steps
//! drive the whole flow end to end.

use bevy::{
    input::mouse::AccumulatedMouseMotion,
    prelude::*,
    tasks::{AsyncComputeTaskPool, Task, block_on, futures_lite::future},
};
use lightyear::prelude::{Connected, MessageReceiver, MessageSender};
use shared::{
    locks::minigame,
    net::{ReliableChannel, UnlockRequest, UnlockResult},
};

use crate::{
    camera::{InputBlocked, InputSource, LocalPlayer},
    net::NetClient,
    objects::{InteractAction, InteractKind, InteractRequest, InteractState, ObjectSettings, WorldObject},
    ui_theme::{FontRole, UiTheme},
};

/// HL's spell icon and its glow, drawn in the middle of the dial.
const ICON_TEX: &str = "/Game/UI/Icons/Spells/UI_T_alohomora";
const GLOW_TEX: &str = "/Game/UI/FX/SpellGlow/UI_T_spell_alohomora_glow";
/// Seconds the dial must stay on a sweet spot for its tumbler to click.
const HOLD_SECS: f32 = 0.55;
/// Dial speed with A / D (deg/s) and per mouse count.
const KEY_DEG_S: f32 = 140.0;
const MOUSE_DEG: f32 = 0.35;
/// The dial's size (px) and the marker's track radius.
const DIAL_PX: f32 = 250.0;
const TRACK_PX: f32 = 108.0;

/// Start picking this padlocked object (from the objects module's E handling).
#[derive(Message, Clone, Copy, Debug)]
pub struct StartPick {
    pub object: Entity,
}

#[derive(Debug, Clone, PartialEq)]
enum Phase {
    Picking,
    /// Solved; waiting for the server's answer.
    Asking,
    /// Done (unlocked or refused): the message shows until this time, then the dial closes.
    Closing { until: f32, ok: bool },
}

#[derive(Debug)]
struct Pick {
    object: Entity,
    id: String,
    kind: InteractKind,
    level: u8,
    /// Sweet spots (deg) of the tumblers, the current one, the dial angle (deg).
    targets: Vec<f32>,
    current: usize,
    tolerance: f32,
    angle: f32,
    hold: f32,
    glow: f32,
    clicked_at: f32,
    started: f32,
    phase: Phase,
    message: String,
}

#[derive(Resource, Default)]
struct Picking(Option<Pick>);

#[derive(Resource, Default)]
struct LockArt {
    task: Option<Task<Vec<(String, crate::ui_theme::TexData)>>>,
    started: bool,
    icon: Option<Handle<Image>>,
    glow: Option<Handle<Image>>,
}

#[derive(Component)]
struct DialRoot;
#[derive(Component)]
struct DialRing;
#[derive(Component)]
struct DialGlow;
#[derive(Component)]
struct DialMarker;
#[derive(Component)]
struct DialIcon;
#[derive(Component)]
struct DialPips;
#[derive(Component)]
struct DialText;
#[derive(Component)]
struct DialTitle;
#[derive(Component)]
struct LockPrompt;

pub struct AlohomoraPlugin;

impl Plugin for AlohomoraPlugin {
    fn build(&self, app: &mut App) {
        app.add_message::<StartPick>()
            .init_resource::<Picking>()
            .init_resource::<LockArt>()
            .add_systems(Startup, build_ui)
            .init_resource::<Lock3d>()
            .add_systems(Update, (load_art, prompt, start, play, answer, lock3d, draw).chain());
    }
}

/// HL's own Alohomora lock (`BP_AlohomoraLock`'s `SK_AlohomoraLock`, decoded with its
/// `MI_AlohomoraLock_01/02` materials: `props://`, `skel_native`) held close in front of the
/// camera, as HL frames it (its CineCamera sits ~53 cm from the lock). Our dial drives HL's
/// `outerWheel` bone, solved tumblers turn the `innerWheel`, and the shackle (`lock_01`) lifts
/// on success. The 2D ring stays only until the mesh has loaded (and with `OPENHL_HLUI=0`).
const LOCK_MESH: &str = "/Game/RiggedObjects/Environments/AlohomoraLock/SK_AlohomoraLock";
/// Camera-space placement (m): HL's camera-to-lock distance.
const LOCK_AT: Vec3 = Vec3::new(0.0, -0.03, -0.53);

#[derive(Resource, Default)]
struct Lock3d {
    root: Option<Entity>,
    /// (outerWheel, innerWheel, lock_01) bones and their rest rotations / translation.
    bones: Option<(Entity, Quat, Entity, Quat, Entity, Vec3)>,
    inner: f32,
}

impl Lock3d {
    fn ready(&self) -> bool {
        self.bones.is_some()
    }
}

#[allow(clippy::too_many_arguments)]
fn lock3d(
    mut commands: Commands,
    time: Res<Time<Real>>,
    picking: Res<Picking>,
    assets: Res<AssetServer>,
    mut lock: ResMut<Lock3d>,
    cams: Query<(Entity, &Camera), With<Camera3d>>,
    children: Query<&Children>,
    names: Query<&Name>,
    mut tfs: Query<&mut Transform>,
) {
    let want = picking.0.is_some() && crate::hlui::enabled();
    if !want {
        if let Some(r) = lock.root.take() {
            commands.entity(r).try_despawn();
        }
        lock.bones = None;
        lock.inner = 0.0;
        return;
    }
    let Some(p) = &picking.0 else { return };
    let Some(root) = lock.root else {
        let Some((cam, _)) = cams.iter().find(|(_, c)| c.is_active) else { return };
        let Some(path) = crate::skel_native::prop(LOCK_MESH) else { return };
        let r = commands
            .spawn((Name::new("HL Alohomora lock"), Transform::from_translation(LOCK_AT), Visibility::default(), WorldAssetRoot(assets.load(GltfAssetLabel::Scene(0).from_asset(path))), ChildOf(cam)))
            .id();
        // HL lights its lock with two close spots; one soft key light reads the same here.
        commands.spawn((PointLight { intensity: 40_000.0, range: 2.0, shadow_maps_enabled: false, color: Color::srgb(0.95, 0.97, 1.0), ..default() }, Transform::from_xyz(0.15, 0.25, 0.45), ChildOf(r)));
        lock.root = Some(r);
        return;
    };
    if lock.bones.is_none() {
        let find = |n: &str| children.iter_descendants(root).find(|&d| names.get(d).is_ok_and(|x| x.as_str() == n));
        if let (Some(o), Some(i), Some(s)) = (find("outerWheel"), find("innerWheel"), find("lock_01"))
            && let (Ok(to), Ok(ti), Ok(ts)) = (tfs.get(o), tfs.get(i), tfs.get(s))
        {
            lock.bones = Some((o, to.rotation, i, ti.rotation, s, ts.translation));
        }
        return;
    }
    let Some((o, orest, i, irest, s, srest)) = lock.bones else { return };
    // The wheels turn about the lock's face normal (UE Y = model Z).
    if let Ok(mut t) = tfs.get_mut(o) {
        t.rotation = Quat::from_rotation_z(-p.angle.to_radians()) * orest;
    }
    let n = p.targets.len().max(1) as f32;
    let done = matches!(p.phase, Phase::Closing { ok: true, .. } | Phase::Asking);
    let goal = if done { 360.0 } else { p.current as f32 * 360.0 / n };
    let dt = time.delta_secs();
    lock.inner += (goal - lock.inner) * (1.0 - (-8.0 * dt).exp());
    if let Ok(mut t) = tfs.get_mut(i) {
        t.rotation = Quat::from_rotation_z(lock.inner.to_radians()) * irest;
    }
    if let Ok(mut t) = tfs.get_mut(s) {
        let lift = if matches!(p.phase, Phase::Closing { ok: true, .. }) { 0.03 } else { 0.0 };
        t.translation = t.translation.lerp(srest + Vec3::Y * lift, 1.0 - (-10.0 * dt).exp());
    }
}

/// splitmix64 → 0..1.
fn rand01(seed: &mut u64) -> f32 {
    *seed = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut x = *seed;
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    ((x ^ (x >> 31)) >> 40) as f32 / (1u64 << 24) as f32
}

/// Signed shortest difference a - b (deg, -180..180).
fn ang_diff(a: f32, b: f32) -> f32 {
    (a - b + 540.0).rem_euclid(360.0) - 180.0
}

fn load_art(mut art: ResMut<LockArt>, mut images: ResMut<Assets<Image>>) {
    if !art.started {
        art.started = true;
        art.task = Some(AsyncComputeTaskPool::get().spawn(async move {
            let Ok(p) = crate::world::direct::shared_provider() else { return vec![] };
            [ICON_TEX, GLOW_TEX].iter().filter_map(|path| crate::ui_theme::load_tex(&p, path, 256).ok().map(|t| (path.to_string(), t))).collect()
        }));
    }
    let Some(task) = art.task.as_mut() else { return };
    let Some(done) = block_on(future::poll_once(task)) else { return };
    art.task = None;
    for (path, t) in done {
        let mut img = t.into_image();
        // HL draws these additively (black = nothing): turn brightness into alpha for our blend.
        if let Some(data) = img.data.as_mut()
            && matches!(img.texture_descriptor.format, bevy::render::render_resource::TextureFormat::Rgba8UnormSrgb | bevy::render::render_resource::TextureFormat::Rgba8Unorm)
        {
            for px in data.as_chunks_mut::<4>().0 {
                px[3] = px[3].min(px[0].max(px[1]).max(px[2]));
            }
        }
        let h = images.add(img);
        if path == ICON_TEX {
            art.icon = Some(h);
        } else {
            art.glow = Some(h);
        }
    }
}

fn build_ui(mut commands: Commands) {
    // "[E] Alohomora" over the nearest padlock in reach (same place as the gathering prompts).
    let row = commands.spawn((Node { position_type: PositionType::Absolute, bottom: percent(28), left: px(0), right: px(0), justify_content: JustifyContent::Center, ..default() }, GlobalZIndex(391))).id();
    commands.spawn((LockPrompt, ChildOf(row), Text::new(""), TextFont { font_size: 18.0.into(), ..default() }, TextColor(Color::srgb(0.95, 0.86, 0.6)), TextShadow::default()));
    // The dial: a ring, a glow that brightens near the sweet spot, a marker on the ring, HL's
    // Alohomora icon in the middle, one pip per tumbler, and a line of help.
    let root = commands
        .spawn((
            DialRoot,
            Node { position_type: PositionType::Absolute, left: px(0), right: px(0), top: px(0), bottom: px(0), display: Display::None, flex_direction: FlexDirection::Column, justify_content: JustifyContent::Center, align_items: AlignItems::Center, row_gap: px(14), ..default() },
            BackgroundColor(Color::BLACK.with_alpha(0.35)),
            GlobalZIndex(470),
        ))
        .id();
    commands.spawn((DialTitle, ChildOf(root), Text::new("Alohomora"), TextFont { font_size: 30.0.into(), ..default() }, TextColor(Color::srgb(0.93, 0.8, 0.45)), TextShadow::default()));
    let dial = commands.spawn((Node { width: px(DIAL_PX), height: px(DIAL_PX), justify_content: JustifyContent::Center, align_items: AlignItems::Center, ..default() }, ChildOf(root))).id();
    commands.spawn((
        DialGlow,
        Node { position_type: PositionType::Absolute, width: px(DIAL_PX), height: px(DIAL_PX), border_radius: BorderRadius::MAX, ..default() },
        BackgroundColor(Color::srgba(1.0, 0.78, 0.35, 0.0)),
        ChildOf(dial),
    ));
    commands.spawn((
        DialRing,
        Node { position_type: PositionType::Absolute, width: px(DIAL_PX - 20.0), height: px(DIAL_PX - 20.0), border: UiRect::all(px(4)), border_radius: BorderRadius::MAX, ..default() },
        BorderColor::all(Color::srgba(0.85, 0.72, 0.4, 0.8)),
        BackgroundColor(Color::srgba(0.05, 0.04, 0.03, 0.75)),
        ChildOf(dial),
    ));
    commands.spawn((DialIcon, Node { width: px(96), height: px(96), ..default() }, ImageNode::default(), Visibility::Hidden, ChildOf(dial)));
    commands.spawn((
        DialMarker,
        Node { position_type: PositionType::Absolute, width: px(20), height: px(20), border_radius: BorderRadius::MAX, border: UiRect::all(px(2)), ..default() },
        BackgroundColor(Color::srgb(1.0, 0.9, 0.6)),
        BorderColor::all(Color::srgb(0.35, 0.25, 0.1)),
        ChildOf(dial),
    ));
    commands.spawn((DialPips, Node { flex_direction: FlexDirection::Row, column_gap: px(10), ..default() }, ChildOf(root)));
    commands.spawn((DialText, ChildOf(root), Text::new(""), TextFont { font_size: 17.0.into(), ..default() }, TextColor(Color::srgb(0.9, 0.88, 0.82)), TextShadow::default()));
}

/// The nearest padlocked interactable in reach (what E would pick).
fn nearest_lock<'a>(p: Vec3, settings: &ObjectSettings, objs: &'a Query<(Entity, &GlobalTransform, &WorldObject, &InteractState)>) -> Option<(Entity, &'a InteractState)> {
    objs.iter()
        .map(|(e, t, _, st)| (e, st, t.translation().distance(p)))
        .filter(|(_, _, d)| *d <= settings.interact_radius)
        .min_by(|a, b| a.2.total_cmp(&b.2))
        .filter(|(_, st, _)| st.locked)
        .map(|(e, st, _)| (e, st))
}

fn prompt(settings: Res<ObjectSettings>, picking: Res<Picking>, me: Query<&GlobalTransform, With<LocalPlayer>>, objs: Query<(Entity, &GlobalTransform, &WorldObject, &InteractState)>, mut text: Query<&mut Text, With<LockPrompt>>) {
    let Ok(mut text) = text.single_mut() else { return };
    let line = match me.iter().next() {
        Some(p) if picking.0.is_none() => match nearest_lock(p.translation(), &settings, &objs) {
            Some((_, st)) if st.lock == crate::objects::LockDifficulty::NeedsKey && shared::locks::key_locks_on() => "[E] Use a key".to_owned(),
            Some((_, st)) if st.lock == crate::objects::LockDifficulty::NeedsKey => "Locked — this one needs a key".to_owned(),
            Some((_, st)) => format!("[E] Alohomora{}", match st.lock.level() {
                0 | 1 => String::new(),
                l => format!(" (level {l} lock)"),
            }),
            None => String::new(),
        },
        _ => String::new(),
    };
    if text.0 != line {
        text.0 = line;
    }
}

fn start(
    time: Res<Time<Real>>,
    mut starts: MessageReader<StartPick>,
    mut picking: ResMut<Picking>,
    objs: Query<(&WorldObject, &InteractState)>,
    mut tx: Query<&mut MessageSender<UnlockRequest>, (With<NetClient>, With<Connected>)>,
) {
    for s in starts.read() {
        if picking.0.is_some() {
            continue;
        }
        let Ok((obj, st)) = objs.get(s.object) else { continue };
        // A key lock: no minigame — the server checks our bag for its HL key item.
        if st.lock == crate::objects::LockDifficulty::NeedsKey {
            let now = time.elapsed_secs();
            let (phase, message) = match tx.single_mut() {
                Ok(mut tx) => {
                    tx.send::<ReliableChannel>(UnlockRequest { id: obj.id.clone(), pick_secs: 0.0 });
                    info!("alohomora: trying a key on {}", obj.id);
                    (Phase::Asking, "Trying a key…".to_owned())
                }
                Err(_) => (Phase::Closing { until: now + 2.0, ok: false }, "Locked — this one needs a key".to_owned()),
            };
            picking.0 = Some(Pick { object: s.object, id: obj.id.clone(), kind: st.kind, level: 1, targets: vec![0.0], current: 0, tolerance: 0.0, angle: 0.0, hold: 0.0, glow: 0.0, clicked_at: -10.0, started: now, phase, message });
            continue;
        }
        let level = st.lock.level().clamp(1, 3) as u8;
        let (n, tolerance) = minigame(level);
        let now = time.elapsed_secs();
        let mut seed = obj.id.bytes().fold((now.to_bits() as u64) << 20, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3));
        // Sweet spots well apart from each other (and from where the dial starts, at the top).
        let mut targets = vec![];
        let mut last = 0.0f32;
        for _ in 0..n {
            let t = (last + 70.0 + rand01(&mut seed) * 220.0).rem_euclid(360.0);
            targets.push(t);
            last = t;
        }
        info!("alohomora: picking {} (level {level}: {n} tumblers, ±{tolerance}°)", obj.id);
        picking.0 = Some(Pick {
            object: s.object,
            id: obj.id.clone(),
            kind: st.kind,
            level,
            targets,
            current: 0,
            tolerance,
            angle: 0.0,
            hold: 0.0,
            glow: 0.0,
            clicked_at: -10.0,
            started: now,
            phase: Phase::Picking,
            message: String::new(),
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn play(
    time: Res<Time<Real>>,
    keys: Res<ButtonInput<KeyCode>>,
    mouse: Res<AccumulatedMouseMotion>,
    source: Option<Res<InputSource>>,
    settings: Res<ObjectSettings>,
    mut picking: ResMut<Picking>,
    me: Query<&GlobalTransform, With<LocalPlayer>>,
    objs: Query<&GlobalTransform, With<InteractState>>,
    mut tx: Query<&mut MessageSender<UnlockRequest>, (With<NetClient>, With<Connected>)>,
    mut req: MessageWriter<InteractRequest>,
) {
    let Some(p) = picking.0.as_mut() else { return };
    let now = time.elapsed_secs();
    let dt = time.delta_secs().min(0.1);
    if let Phase::Closing { until, .. } = p.phase {
        if now >= until {
            picking.0 = None;
        }
        return;
    }
    // Walking away or Esc stops it.
    let away = match (me.iter().next(), objs.get(p.object)) {
        (Some(a), Ok(b)) => a.translation().distance(b.translation()) > settings.interact_radius + 1.5,
        _ => true,
    };
    if away || keys.just_pressed(KeyCode::Escape) {
        info!("alohomora: stopped picking {}", p.id);
        picking.0 = None;
        return;
    }
    if p.phase != Phase::Picking {
        return;
    }
    let target = p.targets[p.current];
    if source.as_deref() == Some(&InputSource::Scripted) {
        // A bot turns toward the sweet spot like a player would, overshooting a little.
        let d = ang_diff(target, p.angle);
        p.angle += d.signum() * (d.abs().min(KEY_DEG_S * 0.8 * dt));
    } else {
        let mut turn = mouse.delta.x * MOUSE_DEG;
        if keys.pressed(KeyCode::KeyD) || keys.pressed(KeyCode::ArrowRight) {
            turn += KEY_DEG_S * dt;
        }
        if keys.pressed(KeyCode::KeyA) || keys.pressed(KeyCode::ArrowLeft) {
            turn -= KEY_DEG_S * dt;
        }
        p.angle += turn;
    }
    p.angle = p.angle.rem_euclid(360.0);
    let off = ang_diff(p.angle, target).abs();
    let want_glow = (1.0 - off / (p.tolerance * 5.0)).clamp(0.0, 1.0).powi(2);
    p.glow += (want_glow - p.glow) * (dt * 10.0).min(1.0);
    if off <= p.tolerance {
        p.hold += dt;
    } else {
        p.hold = (p.hold - dt * 2.0).max(0.0);
    }
    if p.hold < HOLD_SECS {
        return;
    }
    // Click: this tumbler is set.
    p.hold = 0.0;
    p.current += 1;
    p.clicked_at = now;
    if p.current < p.targets.len() {
        return;
    }
    let secs = now - p.started;
    match tx.single_mut() {
        Ok(mut tx) => {
            tx.send::<ReliableChannel>(UnlockRequest { id: p.id.clone(), pick_secs: secs });
            p.phase = Phase::Asking;
            p.message = "Unlocking…".into();
            info!("alohomora: solved {} in {secs:.1} s; asking the server", p.id);
        }
        Err(_) => {
            // Offline: the objects module's own rules unlock it (and a chest opens).
            req.write(InteractRequest { object: p.object, action: InteractAction::Unlock });
            if p.kind == InteractKind::Chest {
                req.write(InteractRequest { object: p.object, action: InteractAction::Use });
            }
            p.phase = Phase::Closing { until: now + 1.0, ok: true };
            p.message = "Unlocked".into();
            info!("alohomora: solved {} in {secs:.1} s (offline)", p.id);
        }
    }
}

/// The server's answer: unlock our copy (a chest then opens, which loots it through the usual
/// `ObjectUseRequest`), or say why not.
fn answer(
    time: Res<Time<Real>>,
    mut rx: Query<&mut MessageReceiver<UnlockResult>, With<NetClient>>,
    mut picking: ResMut<Picking>,
    mut objs: Query<(Entity, &WorldObject, &mut InteractState)>,
    mut req: MessageWriter<InteractRequest>,
) {
    let Ok(mut rx) = rx.single_mut() else { return };
    let now = time.elapsed_secs();
    for r in rx.receive() {
        info!("alohomora: server {} {}{}", if r.ok { "unlocked" } else { "refused" }, r.id, if r.reason.is_empty() { String::new() } else { format!(" ({})", r.reason) });
        if r.ok
            && let Some((e, _, mut st)) = objs.iter_mut().find(|(_, o, _)| o.id == r.id)
        {
            st.locked = false;
            st.revision += 1;
            if st.kind == InteractKind::Chest {
                req.write(InteractRequest { object: e, action: InteractAction::Use });
            }
        }
        if let Some(p) = picking.0.as_mut().filter(|p| p.id == r.id) {
            p.phase = Phase::Closing { until: now + if r.ok { 1.0 } else { 2.5 }, ok: r.ok };
            p.message = if r.ok { "Unlocked".into() } else { format!("It won't open — {}", r.reason) };
        }
    }
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn draw(
    time: Res<Time<Real>>,
    picking: Res<Picking>,
    art: Res<LockArt>,
    theme: Option<Res<UiTheme>>,
    blocked: Option<ResMut<InputBlocked>>,
    mut commands: Commands,
    mut root: Query<&mut Node, (With<DialRoot>, Without<DialMarker>)>,
    mut marker: Query<&mut Node, (With<DialMarker>, Without<DialRoot>)>,
    mut glow: Query<&mut BackgroundColor, (With<DialGlow>, Without<DialRing>)>,
    mut ring: Query<&mut BorderColor, With<DialRing>>,
    mut icon: Query<(&mut ImageNode, &mut Visibility), With<DialIcon>>,
    pips: Query<(Entity, Option<&Children>), With<DialPips>>,
    mut text: Query<&mut Text, (With<DialText>, Without<DialTitle>)>,
    mut title: Query<&mut TextFont, With<DialTitle>>,
    mut last_pips: Local<(usize, usize)>,
    // (Grouped: a bevy system takes at most 16 parameters.)
    (lock, mut dial_vis, mut root_bg, mut blocking): (Res<Lock3d>, Query<&mut Visibility, (Or<(With<DialRing>, With<DialGlow>, With<DialMarker>)>, Without<DialIcon>)>, Query<&mut BackgroundColor, (With<DialRoot>, Without<DialGlow>)>, Local<bool>),
) {
    let Ok(mut root) = root.single_mut() else { return };
    let shown = picking.0.is_some();
    // Input: held while the dial is up, released (once) when it closes; never touched otherwise.
    // This used to write `b.0 = shown` whenever they differed, i.e. `false` on every frame no
    // lock was being picked: under the player launcher that overwrote the menus' input hold
    // from the first frame, and the first click on a menu locked and hid the cursor (owner
    // play-test 2026-10-12, RC21: "never had control of the client").
    if let Some(mut b) = blocked {
        if shown && !b.0 {
            b.0 = true;
            *blocking = true;
        } else if !shown && *blocking {
            *blocking = false;
            b.0 = false;
        }
    }
    // Main-thread pass: change-only (an identical write every frame dirtied UI layout).
    let display = if shown { Display::Flex } else { Display::None };
    if root.display != display {
        root.display = display;
    }
    // HL's 3D lock replaces the 2D ring once it has loaded (title, pips and help stay).
    let ring_vis = if lock.ready() { Visibility::Hidden } else { Visibility::Inherited };
    for mut v in &mut dial_vis {
        if *v != ring_vis {
            *v = ring_vis;
        }
    }
    if let Ok(mut bg) = root_bg.single_mut() {
        let a = if lock.ready() { 0.0 } else { 0.35 };
        if bg.0.alpha() != a {
            bg.0 = Color::BLACK.with_alpha(a);
        }
    }
    let Some(p) = &picking.0 else {
        *last_pips = (usize::MAX, usize::MAX);
        return;
    };
    let now = time.elapsed_secs();
    if let Some(t) = &theme
        && let Ok(mut f) = title.single_mut()
        && f.font != t.font(FontRole::Header)
    {
        f.font = t.font(FontRole::Header);
    }
    // Marker on the ring (0° = top, clockwise).
    if let Ok(mut m) = marker.single_mut() {
        let a = p.angle.to_radians();
        m.left = px(DIAL_PX * 0.5 + TRACK_PX * a.sin() - 10.0);
        m.top = px(DIAL_PX * 0.5 - TRACK_PX * a.cos() - 10.0);
    }
    let click = (1.0 - (now - p.clicked_at) / 0.35).clamp(0.0, 1.0);
    let done_ok = matches!(p.phase, Phase::Closing { ok: true, .. });
    let g = if done_ok { 1.0 } else { p.glow.max(click) };
    if let Ok(mut bg) = glow.single_mut() {
        bg.0 = Color::srgba(1.0, 0.78, 0.35, 0.08 + 0.42 * g);
    }
    if let Ok(mut rc) = ring.single_mut() {
        *rc = BorderColor::all(Color::srgba(0.85 + 0.15 * g, 0.72 + 0.2 * g, 0.4 + 0.3 * g, 0.8 + 0.2 * g));
    }
    if let Ok((mut img, mut vis)) = icon.single_mut()
        && !lock.ready()
    {
        let h = if g > 0.5 { art.glow.clone().or_else(|| art.icon.clone()) } else { art.icon.clone() };
        if let Some(h) = h {
            if img.image != h {
                img.image = h;
            }
            *vis = Visibility::Inherited;
        }
    }
    if lock.ready()
        && let Ok((_, mut vis)) = icon.single_mut()
        && *vis != Visibility::Hidden
    {
        *vis = Visibility::Hidden;
    }
    // One pip per tumbler: set ones filled.
    if let Ok((pe, kids)) = pips.single()
        && *last_pips != (p.targets.len(), p.current)
    {
        *last_pips = (p.targets.len(), p.current);
        for &k in kids.into_iter().flatten() {
            commands.entity(k).despawn();
        }
        for i in 0..p.targets.len() {
            let set = i < p.current;
            commands.spawn((
                Node { width: px(16), height: px(16), border: UiRect::all(px(2)), border_radius: BorderRadius::MAX, ..default() },
                BackgroundColor(if set { Color::srgb(0.98, 0.82, 0.4) } else { Color::srgba(0.0, 0.0, 0.0, 0.5) }),
                BorderColor::all(Color::srgb(0.85, 0.72, 0.4)),
                ChildOf(pe),
            ));
        }
    }
    if let Ok(mut t) = text.single_mut() {
        let line = match &p.phase {
            Phase::Picking => format!("Turn the dial (mouse, or A / D) until the lock glows, then hold it there.   Level {} lock — Esc to stop", p.level),
            _ => p.message.clone(),
        };
        if t.0 != line {
            t.0 = line;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn angles_wrap() {
        assert_eq!(ang_diff(10.0, 350.0), 20.0);
        assert_eq!(ang_diff(350.0, 10.0), -20.0);
        let mut s = 7;
        assert!((0..100).all(|_| (0.0..1.0).contains(&rand01(&mut s))));
    }
}
