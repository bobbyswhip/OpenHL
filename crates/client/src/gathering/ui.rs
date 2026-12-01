//! Windowed side of potions, gathering & beasts (docs/design/potions-gathering.md):
//!
//! - **Prompt + `E`**: the nearest thing in reach — a harvest node that hasn't been picked by
//!   you, a potion station / potting table (with your brew / pot's state), or a wild beast in
//!   Nab-Sack range — shown bottom-centre; `E` sends the matching [`GatherInput`]. A station
//!   with nothing of yours on it opens the brew / plant panel instead.
//! - **Panel**: your known recipes with HL's ingredients (have / need) or your seeds, one
//!   button each (HL-themed via `ui_theme`; HL's own `UI_BP_PotionStation`-style screens can
//!   replace it by sending the same [`GatherInput`]s from [`CraftView`]).
//! - **Regrowing nodes**: the tier instances that draw a node you've picked are hidden until it
//!   grows back *for you* (per-player respawn); everyone else still sees theirs.
//! - **Drink / throw cues** for every player: HL's `Hu_BM_Inv_Drink` / `_Throw` overlays and the
//!   potion's own Wwise bank (`Potions_*_AKB`), from the replicated [`PotionEffects`] counter.
//! - Economy Stage C: inside the Room of Requirement, with nothing else in reach, your plot
//!   ([`ROR_PLOT_STATION`]) is the target: `E` plants, harvests or opens HL's herbology screen for it.

use std::collections::{HashMap, HashSet};

use avian3d::prelude::Position;
use bevy::prelude::*;
use shared::{gathering::*, movement::FLOAT_HEIGHT};

use super::{CraftView, GatherInput};
use crate::{
    anim::{AnimOverlay, AnimSet},
    camera::{InputBlocked, LocalPlayer},
    inventory::PlayerInventory,
    net::avatar::RemoteAvatar,
    sfx::{SfxEvent, SfxTarget},
    ui_theme::{self, FontRole, UiTheme},
    world::tier::TierMember,
};

/// Nab-Sack prompt range (m); the server checks HL's own `CapturingDistanceMax` per species.
const CAPTURE_PROMPT_M: f32 = 12.0;

pub struct GatheringUiPlugin;

impl Plugin for GatheringUiPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<Target>()
            .init_resource::<TargetAt>()
            .init_resource::<CraftPanel>()
            .insert_resource(Hidden { index: regrow_index_enabled(), ..default() })
            .add_systems(Startup, build_roots)
            .add_systems(Update, (pick_target, prompt, hl_prompt, interact_key, panel_rebuild, panel_clicks, hide_regrowing, drink_cues, result_sounds).chain().in_set(crate::net::NetSet));
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Tgt {
    Node { id: u64, item: String },
    Station { id: u64, kind: StationKind },
    Beast { id: u64, species: String },
}

#[derive(Resource, Default)]
struct Target(Option<Tgt>);

/// Where the target is, and the prompt line for it (HL's own prompt over it, `hl_prompt`).
#[derive(Resource, Default)]
struct TargetAt {
    pos: Option<Vec3>,
    line: String,
}

/// The anchor of HL's interaction prompt (`UI_BP_InteractButton`) over the target.
#[derive(Component)]
struct HlPromptAnchor;

/// The brew / plant panel: open on a station.
#[derive(Resource, Default)]
pub struct CraftPanel {
    pub open: Option<(u64, StationKind)>,
    dirty: bool,
}

impl CraftPanel {
    /// Opens (or with `None` closes) the screen for a station.
    pub fn set(&mut self, open: Option<(u64, StationKind)>) {
        self.open = open;
        self.dirty = true;
    }
}

#[derive(Component)]
struct PromptText;

#[derive(Component)]
struct PanelRoot;

#[derive(Component, Clone, Debug)]
enum CraftAct {
    Brew(String),
    Plant(String),
    Close,
}

fn build_roots(mut commands: Commands) {
    let row = commands
        .spawn((Node { position_type: PositionType::Absolute, bottom: percent(24), left: px(0), right: px(0), justify_content: JustifyContent::Center, ..default() }, GlobalZIndex(390)))
        .id();
    commands.spawn((PromptText, ChildOf(row), Text::new(""), TextFont { font_size: 18.0.into(), ..default() }, TextColor(Color::srgb(0.95, 0.86, 0.6)), TextShadow::default()));
    commands.spawn((
        PanelRoot,
        Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), display: Display::None, justify_content: JustifyContent::Center, align_items: AlignItems::Center, ..default() },
        BackgroundColor(Color::BLACK.with_alpha(0.45)),
        GlobalZIndex(480),
    ));
}

fn label(hl: Option<&crate::hlui::HlUi>, id: &str) -> String {
    hl.and_then(|h| h.item_name(id)).map(str::to_owned).unwrap_or_else(|| crate::inventory::display_label(id))
}

/// The nearest interactable in reach (stations first, then nodes, then beasts).
fn pick_target(
    time: Res<Time<Real>>,
    view: Res<CraftView>,
    mut target: ResMut<Target>,
    mut at_res: ResMut<TargetAt>,
    me: Query<(&Position, Option<&shared::net::PlayerWorld>), With<LocalPlayer>>,
    nodes: Query<&HarvestNode>,
    stations: Query<&CraftStation>,
    beasts: Query<(&Beast, &Position)>,
) {
    let Some((at, world)) = me.iter().next().map(|p| (p.0.0, p.1.cloned())) else { return };
    let in_room = matches!(&world, Some(shared::net::PlayerWorld::Dungeon(k)) if crate::dungeons::data::is_room_of_requirement(k));
    let feet = at - Vec3::Y * FLOAT_HEIGHT;
    let now = time.elapsed_secs();
    let reach = |p: Vec3| feet.with_y(0.0).distance(p.with_y(0.0)) <= REACH_M && (feet.y - p.y).abs() < 3.0;
    let t = stations
        .iter()
        .filter(|s| reach(s.pos))
        .min_by(|a, b| a.pos.distance(feet).total_cmp(&b.pos.distance(feet)))
        .map(|s| (Tgt::Station { id: s.id, kind: s.kind }, s.pos))
        .or_else(|| {
            nodes.iter().filter(|n| reach(n.pos) && view.node_ready(n, now)).min_by(|a, b| a.pos.distance(feet).total_cmp(&b.pos.distance(feet))).map(|n| (Tgt::Node { id: n.id, item: n.item.clone() }, n.pos))
        })
        .or_else(|| {
            beasts.iter().filter(|(_, p)| p.0.distance(at) <= CAPTURE_PROMPT_M).min_by(|a, b| a.1.0.distance(at).total_cmp(&b.1.0.distance(at))).map(|(b, p)| (Tgt::Beast { id: b.id, species: b.species.clone() }, p.0))
        })
        // Economy Stage C: the Room of Requirement plot, worked anywhere in the Room.
        .or_else(|| in_room.then(|| (Tgt::Station { id: ROR_PLOT_STATION, kind: StationKind::Potting }, feet + Vec3::Y * 1.2)));
    let (t, pos) = t.map_or((None, None), |(t, p)| (Some(t), Some(p)));
    if at_res.pos != pos {
        at_res.pos = pos;
    }
    if target.0 != t {
        target.0 = t;
    }
}

/// Pots on a potting station: a greenhouse table's three, or the Room of Requirement plot's (economy Stage C).
fn pots(view: &CraftView, station: u64) -> usize {
    if station == ROR_PLOT_STATION { view.sync.plot.pots.iter().map(|p| *p as usize).sum() } else { 3 }
}

fn fmt_secs(s: i64) -> String {
    if s >= 60 { format!("{}m {:02}s", s / 60, s % 60) } else { format!("{s}s") }
}

fn prompt(
    time: Res<Time<Real>>,
    view: Res<CraftView>,
    target: Res<Target>,
    mut at: ResMut<TargetAt>,
    panel: Res<CraftPanel>,
    viv: Option<Res<super::vivarium_screen::VivariumScreen>>,
    hl: Option<Res<crate::hlui::HlUi>>,
    mut text: Query<&mut Text, With<PromptText>>,
) {
    // Economy Stage C: HL's Vivarium screen is a panel too.
    let screen_open = panel.open.is_some() || viv.as_deref().is_some_and(|v| v.open);
    let Ok(mut text) = text.single_mut() else { return };
    let now = time.elapsed_secs();
    let hl = hl.as_deref();
    let snow = view.server_now(now);
    let mut line = match &target.0 {
        _ if screen_open => String::new(),
        None => String::new(),
        Some(Tgt::Node { item, .. }) => format!("[E] Gather {}", label(hl, item)),
        Some(Tgt::Beast { species, .. }) => format!("[E] Capture the {}", label(hl, species)),
        Some(Tgt::Station { id, kind: StationKind::Brewing }) => match view.jobs_at(*id).next() {
            Some(j) if j.ready_at <= snow => format!("[E] Collect {} x{}", label(hl, &j.item), j.qty),
            Some(j) => format!("Brewing {} — {}", label(hl, &j.item), fmt_secs(j.ready_at - snow)),
            None => "[E] Brew a potion".into(),
        },
        Some(Tgt::Station { id, kind: StationKind::Potting }) => {
            let jobs: Vec<&CraftJob> = view.jobs_at(*id).collect();
            match jobs.iter().find(|j| j.ready_at <= snow) {
                Some(j) => format!("[E] Harvest {} x{}", label(hl, &j.item), j.qty),
                None if jobs.len() >= pots(&view, *id) => format!("Growing — {}", jobs.iter().map(|j| format!("{} {}", label(hl, &j.item), fmt_secs(j.ready_at - snow))).collect::<Vec<_>>().join(", ")),
                None => "[E] Plant a seed".into(),
            }
        }
    };
    // With HL's screens on, the prompt itself is HL's `UI_BP_InteractButton` over the target
    // (`hl_prompt`); this line keeps only the last result.
    if hl.is_some() && crate::hlui::enabled() {
        if at.line != line {
            at.line = std::mem::take(&mut line);
        } else {
            line.clear();
        }
    }
    if let Some((r, at)) = &view.last
        && now - at < 4.0
        && !screen_open
    {
        if !line.is_empty() {
            line.push('\n');
        }
        line.push_str(&r.text);
    }
    if text.0 != line {
        text.0 = line;
    }
}

/// HL's interaction prompt (`UI_BP_InteractButton`, HL's brackets and font) over the target.
fn hl_prompt(mut commands: Commands, at: Res<TargetAt>, hl: Option<Res<crate::hlui::HlUi>>, mut q: Query<(Entity, &mut Transform, Option<&mut crate::hlui::world::HlWorldWidget>), With<HlPromptAnchor>>) {
    if hl.is_none() || !crate::hlui::enabled() {
        return;
    }
    let want = at.pos.filter(|_| !at.line.is_empty());
    let Ok((e, mut tf, w)) = q.single_mut() else {
        if want.is_some() {
            commands.spawn((Name::new("HL interact prompt"), HlPromptAnchor, Transform::default(), GlobalTransform::default()));
        }
        return;
    };
    match (want, w) {
        (Some(p), Some(mut w)) => {
            tf.translation = p;
            w.hidden = false;
            if w.texts.first().is_none_or(|t| t.1 != at.line) {
                w.texts = vec![("DisplayText", at.line.clone())];
            }
        }
        (Some(p), None) => {
            tf.translation = p;
            commands.entity(e).insert(crate::hlui::world::HlWorldWidget::new("UI_BP_InteractButton", Vec3::Y * 0.9).text("DisplayText", at.line.clone()));
        }
        (None, Some(mut w)) => w.hidden = true,
        (None, None) => {}
    }
}

fn interact_key(
    keys: Res<ButtonInput<KeyCode>>,
    time: Res<Time<Real>>,
    blocked: Option<Res<InputBlocked>>,
    view: Res<CraftView>,
    target: Res<Target>,
    mut panel: ResMut<CraftPanel>,
    mut out: MessageWriter<GatherInput>,
) {
    if !keys.just_pressed(crate::bindings::key(crate::bindings::Act::Interact)) || blocked.is_some_and(|b| b.0) {
        return;
    }
    let snow = view.server_now(time.elapsed_secs());
    match &target.0 {
        Some(Tgt::Node { id, .. }) => {
            out.write(GatherInput(GatherAction::Harvest { node: *id }));
        }
        Some(Tgt::Beast { id, .. }) => {
            out.write(GatherInput(GatherAction::Capture { beast: *id }));
        }
        Some(Tgt::Station { id, kind }) => {
            let jobs: Vec<&CraftJob> = view.jobs_at(*id).collect();
            let ready = jobs.iter().any(|j| j.ready_at <= snow);
            match kind {
                StationKind::Brewing if ready => {
                    out.write(GatherInput(GatherAction::Collect { station: *id }));
                }
                StationKind::Potting if ready => {
                    out.write(GatherInput(GatherAction::HarvestPlant { station: *id }));
                }
                // A brew in progress: HL's screen shows its in-progress page; the hand-built panel has none.
                StationKind::Brewing if !jobs.is_empty() && !crate::hlui::enabled() => {}
                _ => {
                    panel.open = Some((*id, *kind));
                    panel.dirty = true;
                }
            }
        }
        None => {}
    }
}

fn panel_rebuild(
    mut panel: ResMut<CraftPanel>,
    view: Res<CraftView>,
    inv: Res<PlayerInventory>,
    theme: Res<UiTheme>,
    hl: Option<Res<crate::hlui::HlUi>>,
    keys: Res<ButtonInput<KeyCode>>,
    mut blocked: ResMut<InputBlocked>,
    mut root: Query<(Entity, &mut Node), With<PanelRoot>>,
    children: Query<&Children>,
    mut commands: Commands,
) {
    let Ok((root, mut node)) = root.single_mut() else { return };
    if panel.open.is_some() && keys.just_pressed(KeyCode::Escape) {
        panel.open = None;
        panel.dirty = true;
    }
    if !(panel.dirty || (panel.open.is_some() && (view.is_changed() || inv.is_changed()))) {
        return;
    }
    panel.dirty = false;
    if let Ok(kids) = children.get(root) {
        for &k in kids {
            commands.entity(k).despawn();
        }
    }
    let Some((_, kind)) = panel.open else {
        node.display = Display::None;
        blocked.0 = false;
        return;
    };
    // HL's own potion station / herbology screens (`super::hl_screen`) replace this panel.
    if crate::hlui::enabled() {
        node.display = Display::None;
        blocked.0 = true;
        return;
    }
    node.display = Display::Flex;
    blocked.0 = true;
    let hl = hl.as_deref();
    let have = |id: &str| inv.items.iter().find(|s| s.id == id).map_or(0, |s| s.qty);
    let p = ui_theme::spawn_panel(&mut commands, root, &theme, Node { flex_direction: FlexDirection::Column, width: px(560), padding: UiRect::all(px(20)), row_gap: px(6), ..default() });
    let title = if kind == StationKind::Brewing { "Potion Station" } else { "Potting Table" };
    commands.spawn((theme.text(title, 22.0, theme.gold, FontRole::Header), ChildOf(p)));
    match kind {
        StationKind::Brewing => {
            if view.sync.recipes.is_empty() {
                commands.spawn((theme.text("You don't know any recipes yet.", 15.0, theme.dim, FontRole::Body), ChildOf(p)));
            }
            for r in &view.sync.recipes {
                let ok = r.ingredients.iter().all(|i| have(&i.id) >= i.qty);
                let needs = r.ingredients.iter().map(|i| format!("{} {}/{}", label(hl, &i.id), have(&i.id), i.qty)).collect::<Vec<_>>().join(", ");
                let row = commands.spawn((Node { flex_direction: FlexDirection::Row, align_items: AlignItems::Center, column_gap: px(10), ..default() }, ChildOf(p))).id();
                ui_theme::spawn_button(&mut commands, row, &theme, &label(hl, &r.potion), CraftAct::Brew(r.potion.clone()), false, 14.0);
                commands.spawn((theme.text(format!("{needs} — {}", fmt_secs(r.brew_s as i64)), 13.0, if ok { theme.text } else { theme.error }, FontRole::Body), ChildOf(row)));
            }
        }
        StationKind::Potting => {
            let seeds: Vec<&PlantInfo> = view.sync.plants.iter().filter(|pl| have(&pl.seed) > 0).collect();
            if seeds.is_empty() {
                commands.spawn((theme.text("You have no seeds. Dogweed & Deathcap and the Magic Neep sell them.", 15.0, theme.dim, FontRole::Body), ChildOf(p)));
            }
            for pl in seeds {
                let row = commands.spawn((Node { flex_direction: FlexDirection::Row, align_items: AlignItems::Center, column_gap: px(10), ..default() }, ChildOf(p))).id();
                ui_theme::spawn_button(&mut commands, row, &theme, &label(hl, &pl.seed), CraftAct::Plant(pl.seed.clone()), false, 14.0);
                commands.spawn((
                    theme.text(format!("x{} → {} x{} in {}", have(&pl.seed), label(hl, &pl.product), pl.yield_qty, fmt_secs(pl.grow_s as i64)), 13.0, theme.text, FontRole::Body),
                    ChildOf(row),
                ));
            }
        }
    }
    let close = commands.spawn((Node { justify_content: JustifyContent::Center, margin: UiRect::top(px(10)), ..default() }, ChildOf(p))).id();
    ui_theme::spawn_button(&mut commands, close, &theme, "Close", CraftAct::Close, false, 14.0);
}

fn panel_clicks(buttons: Query<(&Interaction, &CraftAct), Changed<Interaction>>, mut panel: ResMut<CraftPanel>, mut out: MessageWriter<GatherInput>) {
    for (i, act) in &buttons {
        if *i != Interaction::Pressed {
            continue;
        }
        let Some((station, _)) = panel.open else { continue };
        match act {
            CraftAct::Brew(p) => {
                out.write(GatherInput(GatherAction::Brew { station, potion: p.clone() }));
            }
            CraftAct::Plant(s) => {
                out.write(GatherInput(GatherAction::Plant { station, seed: s.clone() }));
            }
            CraftAct::Close => {}
        }
        panel.open = None;
        panel.dirty = true;
    }
}

/// Tier mesh entities hidden per node (restored when it grows back for us).
#[derive(Resource, Default)]
struct Hidden {
    by_node: HashMap<u64, Vec<Entity>>,
    next_check: f32,
    /// Shared nodes picked clean for everyone (economy Stage B) as of the last check.
    depleted: HashSet<u64>,
    /// rc93 perf: tier instances by 1 m cell of their position (added as they stream in, removed as
    /// they go), so a re-check looks up the nodes' parts instead of testing every tier instance in
    /// the world (95-99 ms in flight).
    cells: HashMap<IVec3, Vec<Entity>>,
    /// Each indexed instance's cell.
    cell_at: HashMap<Entity, IVec3>,
    /// [`regrow_index_enabled`] (set when the plugin builds).
    index: bool,
}

/// rc93 perf: `OPENHL_REGROW_INDEX=0`: a re-check of the regrowing / depleted / proxied nodes tests
/// every tier instance (rc92; 95-99 ms main-thread frames in flight whenever a node with a
/// depleted state or a living stand-in streamed in or out).
fn regrow_index_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::perf::rc93_switch("OPENHL_REGROW_INDEX", true))
}

fn cell_of(p: Vec3) -> IVec3 {
    p.floor().as_ivec3()
}

impl Hidden {
    fn index(&mut self, e: Entity, p: Vec3) {
        let c = cell_of(p);
        if let Some(old) = self.cell_at.insert(e, c) {
            self.unindex_from(e, old);
        }
        self.cells.entry(c).or_default().push(e);
    }

    fn unindex(&mut self, e: Entity) {
        if let Some(c) = self.cell_at.remove(&e) {
            self.unindex_from(e, c);
        }
    }

    fn unindex_from(&mut self, e: Entity, c: IVec3) {
        if let Some(v) = self.cells.get_mut(&c) {
            v.retain(|x| *x != e);
            if v.is_empty() {
                self.cells.remove(&c);
            }
        }
    }

    /// Tier instances within 5 cm of each part (`parts`: node id, position), each once: the pairs
    /// the full scan finds (a part and an instance within 5 cm are at most one cell apart).
    fn at_parts(&self, parts: &[(u64, Vec3)], pos: impl Fn(Entity) -> Option<Vec3>) -> Vec<(Entity, u64)> {
        let mut seen = HashSet::new();
        let mut out = vec![];
        for (id, p) in parts {
            let base = cell_of(*p);
            for dx in -1..=1 {
                for dy in -1..=1 {
                    for dz in -1..=1 {
                        for e in self.cells.get(&(base + IVec3::new(dx, dy, dz))).into_iter().flatten() {
                            if pos(*e).is_some_and(|q| q.distance_squared(*p) < 0.05 * 0.05) && seen.insert(*e) {
                                out.push((*e, *id));
                            }
                        }
                    }
                }
            }
        }
        out
    }
}

/// Hides the tier instances drawing the nodes regrowing for this player (per-player respawn) and
/// the shared nodes picked clean for everyone (economy Stage B, `HarvestNode::stock` 0).
fn hide_regrowing(
    time: Res<Time<Real>>,
    view: Res<CraftView>,
    mut hidden: ResMut<Hidden>,
    proxy: Res<super::living::ProxyHide>,
    nodes: Query<&HarvestNode>,
    // `Allow<Disabled>`: parked LOD parts (`world::lodpark`) are hidden too.
    mut tier: Query<(Entity, &Transform, &mut Visibility), (With<TierMember>, bevy::ecs::query::Allow<bevy::ecs::entity_disabling::Disabled>)>,
    added: Query<Entity, Added<TierMember>>,
    added_parked: Query<(Entity, &Transform), (Added<TierMember>, bevy::ecs::query::Allow<bevy::ecs::entity_disabling::Disabled>)>,
    mut removed: RemovedComponents<TierMember>,
) {
    let now = time.elapsed_secs();
    let index = hidden.index;
    if index {
        // Every frame, so the index stays complete (cheap: only what streamed in / out).
        for (e, tf) in &added_parked {
            hidden.index(e, tf.translation);
        }
        for e in removed.read() {
            hidden.unindex(e);
        }
    }
    if !(view.is_changed() || proxy.is_changed() || now >= hidden.next_check || !added.is_empty()) {
        return;
    }
    hidden.next_check = now + 1.0;
    // Regrowing for us, picked clean for everyone, plus the nodes a living forageable
    // (`living.rs`) stands in for.
    let mut want: HashSet<u64> = view.sync.cooldowns.iter().filter(|(_, t)| *t > view.server_now(now)).map(|(id, _)| *id).collect();
    let depleted: HashSet<u64> = nodes.iter().filter(|n| n.depleted()).map(|n| n.id).collect();
    let depleted_changed = depleted != hidden.depleted;
    if depleted_changed {
        hidden.depleted = depleted.clone();
    }
    want.extend(depleted);
    want.extend(proxy.0.iter().copied());
    // Grown back: show again.
    let back: Vec<u64> = hidden.by_node.keys().copied().filter(|id| !want.contains(id)).collect();
    for id in back {
        for e in hidden.by_node.remove(&id).unwrap_or_default() {
            if let Ok((_, _, mut v)) = tier.get_mut(e) {
                *v = Visibility::Inherited;
            }
        }
    }
    // Newly regrowing (or newly streamed-in instances of one): hide the meshes at its parts.
    let parts: Vec<(u64, Vec3)> = nodes.iter().filter(|n| want.contains(&n.id)).flat_map(|n| n.parts.iter().map(move |p| (n.id, *p))).collect();
    if parts.is_empty() {
        return;
    }
    let full = view.is_changed() || proxy.is_changed() || depleted_changed;
    // rc93 perf: a full re-check looks the parts up in the cell index.
    if full && index {
        for (e, id) in hidden.at_parts(&parts, |e| tier.get(e).ok().map(|q| q.1.translation)) {
            if let Ok((_, _, mut vis)) = tier.get_mut(e)
                && *vis != Visibility::Hidden
            {
                *vis = Visibility::Hidden;
                hidden.by_node.entry(id).or_default().push(e);
            }
        }
        return;
    }
    let mut cells: HashMap<IVec3, Vec<(u64, Vec3)>> = HashMap::new();
    for (id, p) in parts {
        cells.entry(p.floor().as_ivec3()).or_default().push((id, p));
    }
    // A sync re-checks every tier instance (rare: on a harvest / join); otherwise only the
    // instances that streamed in since last frame.
    let check: Vec<Entity> = if full { tier.iter().map(|q| q.0).collect() } else { added.iter().collect() };
    for e in check {
        let Ok((_, tf, mut vis)) = tier.get_mut(e) else { continue };
        let base = tf.translation.floor().as_ivec3();
        let mut hit = None;
        'n: for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    if let Some(v) = cells.get(&(base + IVec3::new(dx, dy, dz)))
                        && let Some((id, _)) = v.iter().find(|(_, p)| p.distance_squared(tf.translation) < 0.05 * 0.05)
                    {
                        hit = Some(*id);
                        break 'n;
                    }
                }
            }
        }
        if let Some(id) = hit
            && *vis != Visibility::Hidden
        {
            *vis = Visibility::Hidden;
            hidden.by_node.entry(id).or_default().push(e);
        }
    }
}

/// HL's Wwise bank for a consumable's use.
fn use_bank(item: &str) -> &'static str {
    match shared::inventory::base_item(item) {
        "WoundCleaning" => "potions_health_akb",
        "Edurus" => "potions_ederus_akb",
        "Maxima" => "potions_maxima_akb",
        "AMFillPotion" => "potions_focus_akb",
        "AutoDamagePotion" => "potions_thunderbrew_akb",
        "InvisibilityPotion" => "potions_invisibility_akb",
        "FelixFelicis" => "potions_felixfelicis_akb",
        "Mandrake_Byproduct" => "magicalcreatures_mandrake_akb",
        "ChompingCabbage_Byproduct" => "enemies_chomping_cabbage_akb",
        "VenomousTentacula_Byproduct" => "magicalcreatures_venom_tentacula_akb",
        _ => "potions_health_akb",
    }
}

fn is_thrown(item: &str) -> bool {
    matches!(item, "Mandrake_Byproduct" | "ChompingCabbage_Byproduct" | "VenomousTentacula_Byproduct" | "TrollMucus")
}

/// Every player's drink / throw: HL's animation overlay on their body and the potion's sound.
fn drink_cues(
    mut commands: Commands,
    changed: Query<(Entity, &PotionEffects, &Position, Has<LocalPlayer>), Changed<PotionEffects>>,
    avatars: Query<(Entity, &RemoteAvatar)>,
    children: Query<&Children>,
    sets: Query<(), With<AnimSet>>,
    mut overlays: Query<&mut AnimOverlay>,
    sfx: Option<ResMut<Messages<SfxEvent>>>,
    mut seen: Local<HashMap<Entity, u8>>,
) {
    let mut sfx = sfx;
    for (e, fx, pos, local) in &changed {
        let first = !seen.contains_key(&e);
        let prev = seen.insert(e, fx.use_seq);
        if first || prev == Some(fx.use_seq) || fx.last_item.is_empty() {
            continue;
        }
        let body = if local { Some(e) } else { avatars.iter().find(|(_, a)| a.data == e).map(|(av, _)| av) };
        let anim = body.and_then(|b| std::iter::once(b).chain(children.iter_descendants(b)).find(|d| sets.contains(*d)));
        let play = Some(if is_thrown(&fx.last_item) { "drink_throw" } else { "drink" }.to_owned());
        if let Some(t) = anim {
            match overlays.get_mut(t) {
                Ok(mut o) => o.play = play,
                Err(_) => {
                    commands.entity(t).try_insert(AnimOverlay { play, hold: None });
                }
            }
        }
        if let Some(s) = sfx.as_mut() {
            s.write(SfxEvent::at(use_bank(&fx.last_item), SfxTarget::FirstEvent, pos.0));
        }
        debug!("gathering: {e:?} used {} (seq {})", fx.last_item, fx.use_seq);
    }
}

/// HL's foraging / station sounds for our own successful actions.
fn result_sounds(view: Res<CraftView>, me: Query<&Position, With<LocalPlayer>>, sfx: Option<ResMut<Messages<SfxEvent>>>, mut last: Local<f32>) {
    let (Some((r, at)), Some(mut sfx)) = (&view.last, sfx) else { return };
    if *at == *last || !r.ok {
        return;
    }
    *last = *at;
    let Some(p) = me.iter().next().map(|p| p.0) else { return };
    let item = r.gained.first().map(|g| g.id.as_str()).unwrap_or("");
    let bank = match (r.action.as_str(), item) {
        ("harvest", "LeechJuice") => "interactiveobjects_bp_leechforagable_akb",
        ("harvest", "LacewingFlies") => "bp_lacewingfly_akb",
        ("harvest", "HorklumpJuice") => "bp_horklump_akb",
        ("harvest", "AshwinderEggs") => "bp_ashwindereggs_akb",
        ("harvest", "LeapingToadstool_Byproduct") => "bp_leapingtoadstool_akb",
        ("harvest", "Moonstone") => "bp_moonstone_akb",
        ("brew" | "collect", _) => "stations_potions_akb",
        ("plant" | "harvestplant", _) => "sancstudy_physics_planter_akb",
        ("capture", _) => "sanctuary_bioshared_beastitems_akb",
        _ => return,
    };
    sfx.write(SfxEvent::at(bank, SfxTarget::FirstEvent, p));
}

#[cfg(test)]
mod regrow_tests {
    use super::*;
    use crate::world::tier::TierId;

    fn node(id: u64, parts: Vec<Vec3>, stock: u8) -> HarvestNode {
        HarvestNode { id, item: "Leech".into(), qty: 1, class: "BP_Test_C".into(), pos: Vec3::ZERO, parts, stock }
    }

    fn world() -> (World, Schedule) {
        let mut w = World::new();
        w.insert_resource(Time::<Real>::default());
        w.init_resource::<CraftView>();
        w.insert_resource(Hidden { index: true, ..default() });
        w.init_resource::<super::super::living::ProxyHide>();
        let mut s = Schedule::default();
        s.add_systems(hide_regrowing);
        (w, s)
    }

    /// rc93 perf: the system initialises in a World, and a depleted node streaming in after its
    /// tier instances hides them through the cell index (instances within 5 cm only, also across a
    /// cell edge); a despawned instance leaves no stale hit.
    #[test]
    fn regrow_index_hides_the_parts_instances() {
        let (mut w, mut s) = world();
        let tag = TierMember(TierId(1));
        let near = w.spawn((tag, Transform::from_xyz(1.999, 0.0, 0.0), Visibility::Inherited)).id();
        let far = w.spawn((tag, Transform::from_xyz(2.2, 0.0, 0.0), Visibility::Inherited)).id();
        let gone = w.spawn((tag, Transform::from_xyz(5.0, 0.0, 0.0), Visibility::Inherited)).id();
        s.run(&mut w);
        w.despawn(gone);
        s.run(&mut w);
        w.spawn(node(7, vec![Vec3::new(2.01, 0.0, 0.0), Vec3::new(5.0, 0.0, 0.0)], 0));
        // The once-a-second check (the test clock does not advance).
        w.resource_mut::<Hidden>().next_check = 0.0;
        s.run(&mut w);
        assert_eq!(*w.get::<Visibility>(near).unwrap(), Visibility::Hidden);
        assert_eq!(*w.get::<Visibility>(far).unwrap(), Visibility::Inherited);
        assert_eq!(w.resource::<Hidden>().by_node.get(&7).map(Vec::len), Some(1));
    }

    /// The index lookup finds the same (instance, node) pairs as testing every instance.
    #[test]
    fn regrow_index_matches_the_full_scan() {
        let mut h = Hidden::default();
        let mut pos = HashMap::new();
        let mut world = World::new();
        for i in 0..400 {
            let p = Vec3::new((i % 20) as f32 * 0.5 - 0.02 * (i % 3) as f32, 0.0, (i / 20) as f32 * 0.5 + 0.01 * (i % 5) as f32);
            let e = world.spawn_empty().id();
            h.index(e, p);
            pos.insert(e, p);
        }
        let parts: Vec<(u64, Vec3)> = (0..60).map(|j| (j as u64, Vec3::new((j % 20) as f32 * 0.5 + 0.03, 0.0, (j / 3) as f32 * 0.5 - 0.02))).collect();
        let got: HashSet<(Entity, u64)> = h.at_parts(&parts, |e| pos.get(&e).copied()).into_iter().collect();
        let want: HashSet<(Entity, u64)> = pos.iter().filter_map(|(e, q)| parts.iter().find(|(_, p)| p.distance_squared(*q) < 0.05 * 0.05).map(|(id, _)| (*e, *id))).collect();
        assert_eq!(got.iter().map(|x| x.0).collect::<HashSet<_>>(), want.iter().map(|x| x.0).collect::<HashSet<_>>());
        assert!(!want.is_empty());
    }
}
