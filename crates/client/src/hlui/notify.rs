//! HL's item / loot notifications (`UI_BP_NotificationPanel` top-right, one
//! `UI_BP_NotificationItem` per entry: HL's paper-strip header, the item's HL icon in its frame
//! with a count, HL's `NotificationIN` / `NotificationOUT` animations).
//!
//! Anything can post one with the [`HlNotify`] message (`item` = an item id: HL's icon and
//! display name are looked up; or a plain `header`). Items gained in our inventory sync (loot,
//! purchases, gathering: any source) and galleons gained are posted automatically.

use std::collections::HashMap;

use bevy::prelude::*;
use bevy::window::PrimaryWindow;

use super::HlUi;
use super::anim::HlAnimPlayer;
use super::build::{HlInstance, set_image, set_shown, set_text, set_tint, spawn_widget};
use crate::inventory::PlayerInventory;
use crate::ui_theme::UiTheme;

pub const PANEL: &str = "UI_BP_NotificationPanel";
pub const ITEM: &str = "UI_BP_NotificationItem";
const SHOW_S: f32 = 4.0;
const OUT_S: f32 = 1.0;
const MAX_SHOWN: usize = 4;
/// Waiting notifications beyond this are dropped (a runaway poster can't grow the queue forever).
const MAX_QUEUED: usize = 24;

/// Post a notification: `item` (an item id: HL's icon, and HL's name when `header` is empty) and
/// a `count` (shown in the icon's corner when > 1).
#[derive(Message, Clone, Debug, Default)]
pub struct HlNotify {
    pub item: Option<String>,
    pub header: String,
    pub count: u32,
}

#[derive(Resource, Default)]
struct HlNotifications {
    root: Option<Entity>,
    inst: Option<HlInstance>,
    queue: Vec<HlNotify>,
    shown: Vec<Shown>,
    last_inv: Option<(u32, HashMap<String, u32>)>,
    /// No real sync seen yet (the resource is still the empty default).
    unsynced: bool,
}

struct Shown {
    holder: Entity,
    /// Text-only notifications' header (empty for item ones), for [`enqueue`]'s dedupe.
    header: String,
    inst: HlInstance,
    age: f32,
    out: bool,
}

pub fn register(app: &mut App) {
    app.add_message::<HlNotify>().init_resource::<HlNotifications>().init_resource::<NotifyStack>().add_systems(Update, (inventory_gains, collect, show).chain());
}

/// How far down the item notifications reach (logical px from the top of their box, 0 when none
/// is up): the HUD's text toasts (`hudextra`) start below them (ui-20: the two stacks overlapped
/// at the top right).
#[derive(Resource, Default, Clone, Copy, PartialEq)]
pub struct NotifyStack(pub f32);

/// One item notification's height plus its gap, in design units.
const ITEM_STEP: f32 = 87.0 + 6.0;

/// Posts what the latest inventory sync added (items and galleons).
fn inventory_gains(inv: Option<Res<PlayerInventory>>, mut st: ResMut<HlNotifications>, mut tx: MessageWriter<HlNotify>) {
    let Some(inv) = inv else { return };
    if !inv.is_changed() {
        return;
    }
    let now: HashMap<String, u32> = inv.items.iter().map(|s| (s.id.clone(), s.qty)).collect();
    let first = std::mem::take(&mut st.unsynced);
    if let Some((money, before)) = &st.last_inv {
        for (id, q) in &now {
            let had = before.get(id).copied().unwrap_or(0);
            // An equipped piece leaving the bag and coming back isn't loot.
            let worn = inv.equipped.iter().flatten().any(|e| e == id);
            if *q > had && !worn {
                tx.write(HlNotify { item: Some(id.clone()), header: String::new(), count: q - had });
            }
        }
        // The first sync replaces the client's empty default (no join sync yet): its money
        // isn't a gain.
        if inv.money > *money && !first {
            tx.write(HlNotify { item: Some("Galleons".into()), header: String::new(), count: inv.money - money });
        }
    }
    if st.last_inv.is_none() {
        st.unsynced = true;
    }
    st.last_inv = Some((inv.money, now));
}

/// Queue `n` unless it is a text-only notification identical to one already waiting or on
/// screen (`live`: headers of text-only ones not yet fading out), or the queue is full. Item
/// gains are never merged (two pickups of the same item are two notifications).
fn enqueue(queue: &mut Vec<HlNotify>, live: &[&str], n: HlNotify) -> bool {
    if n.item.is_none() && (live.contains(&n.header.as_str()) || queue.iter().any(|q| q.item.is_none() && q.header == n.header)) {
        return false;
    }
    if queue.len() >= MAX_QUEUED {
        warn!("hlui: notification queue full, dropping {:?}", if n.header.is_empty() { n.item.as_deref().unwrap_or("") } else { n.header.as_str() });
        return false;
    }
    queue.push(n);
    true
}

fn collect(mut rx: MessageReader<HlNotify>, mut st: ResMut<HlNotifications>, mut ui: ResMut<HlUi>) {
    let st = &mut *st;
    for n in rx.read() {
        let live: Vec<&str> = st.shown.iter().filter(|s| !s.out).map(|s| s.header.as_str()).collect();
        enqueue(&mut st.queue, &live, n.clone());
    }
    if !st.queue.is_empty() {
        ui.request(PANEL);
        ui.request(ITEM);
        let ids: Vec<String> = st.queue.iter().filter_map(|n| n.item.clone()).collect();
        ui.request_icons(ids.iter().map(String::as_str));
    }
}

#[allow(clippy::too_many_arguments)]
fn show(
    mut commands: Commands,
    mut st: ResMut<HlNotifications>,
    ui: Res<HlUi>,
    theme: Res<UiTheme>,
    time: Res<Time<Real>>,
    win: Query<&Window, With<PrimaryWindow>>,
    mut players: Query<&mut HlAnimPlayer>,
    mut stack: ResMut<NotifyStack>,
) {
    let dt = time.delta_secs();
    let (wsize, sf) = win.single().map(|w| (crate::shot::view_size(w), w.scale_factor())).unwrap_or((Vec2::new(1920.0, 1080.0), 1.0));
    let scale = ui.dpi_scale(wsize, sf);
    let want = NotifyStack(st.shown.len() as f32 * ITEM_STEP * scale);
    if *stack != want {
        *stack = want;
    }
    // Age and retire.
    let mut i = 0;
    while i < st.shown.len() {
        st.shown[i].age += dt;
        let (age, out) = (st.shown[i].age, st.shown[i].out);
        if age > SHOW_S && !out {
            st.shown[i].out = true;
            let s = &st.shown[i];
            if let Ok(mut p) = players.get_mut(s.holder) {
                p.play(&s.inst, "NotificationOUT", false);
            }
        }
        if age > SHOW_S + OUT_S {
            if let Ok(mut ec) = commands.get_entity(st.shown[i].holder) {
                ec.despawn();
            }
            st.shown.remove(i);
        } else {
            i += 1;
        }
    }
    if st.queue.is_empty() || st.shown.len() >= MAX_SHOWN || !theme.settled() || ui.ready(PANEL).is_none() || ui.ready(ITEM).is_none() {
        return;
    }
    if st.inst.is_none() {
        let root = commands.spawn((Node { position_type: PositionType::Absolute, left: px(0), top: px(0), right: px(0), bottom: px(0), ..default() }, GlobalZIndex(45), Name::new("HL notifications"))).id();
        let Some((_, inst)) = spawn_widget(&mut commands, &ui, &theme, PANEL, Some(root), None, scale, sf) else { return };
        for hide in ["Overlay_0", "challengeBorder", "InvalidationBox_0"] {
            if let Some(e) = inst.get(hide) {
                set_shown(&mut commands, e, false);
            }
        }
        st.root = Some(root);
        st.inst = Some(inst);
    }
    // Wait for this one's icon (if it has one) so it pops in complete.
    let n = st.queue[0].clone();
    if let Some(id) = &n.item
        && !ui.icons.contains_key(id.as_str())
    {
        return;
    }
    st.queue.remove(0);
    info!("hlui: notification {:?} x{}", n.item, n.count);
    let Some(boxe) = st.inst.as_ref().and_then(|i| i.get("NotificationsBox")) else { return };
    let holder = Node { width: px(500.0 * scale), height: px(87.0 * scale), margin: UiRect::bottom(px(6.0 * scale)), flex_shrink: 0.0, ..default() };
    let Some((h, item)) = spawn_widget(&mut commands, &ui, &theme, ITEM, Some(boxe), Some(holder), scale, sf) else { return };
    let header = if !n.header.is_empty() { n.header.clone() } else { n.item.as_deref().and_then(|id| ui.item_name(id)).map(str::to_owned).unwrap_or_else(|| n.item.as_deref().map(crate::inventory::display_label).unwrap_or_default()) };
    // rc167: a gear piece's two numbers on a second line under its name (the subheader is the count badge).
    let stats = n.item.as_deref().and_then(crate::inventory::stats_line).filter(|_| n.header.is_empty());
    let header = match &stats {
        Some(s) => format!("{header}\n{s}"),
        None => header,
    };
    if let Some(t) = item.get("Header") {
        set_text(&mut commands, t, header);
        // rc167: a gear piece's name in its HL rarity colour.
        if let Some(r) = n.item.as_deref().and_then(crate::inventory::gear_rarity).filter(|_| n.header.is_empty()) {
            set_tint(&mut commands, t, super::vendor::rarity_color(&theme, r, "Text"));
        }
    }
    match n.item.as_deref().and_then(|id| ui.icon(id)) {
        Some(img) => {
            if let Some(e) = item.get("Icon") {
                set_image(&mut commands, e, img);
            }
        }
        None => {
            if let Some(e) = item.get("iconBorder") {
                set_shown(&mut commands, e, false);
            }
        }
    }
    if let Some(e) = item.get("ItemCountPanel") {
        set_shown(&mut commands, e, n.count > 1);
    }
    if let Some(e) = item.get("Subheader") {
        set_text(&mut commands, e, n.count.to_string());
    }
    for hide in ["QuestBack", "compareArrow"] {
        if let Some(e) = item.get(hide) {
            set_shown(&mut commands, e, false);
        }
    }
    let inst = item.clone();
    commands.entity(h).queue(move |mut ew: EntityWorldMut| {
        if let Some(mut p) = ew.get_mut::<HlAnimPlayer>() {
            p.play(&inst, "NotificationIN", false);
        }
    });
    let header = if n.item.is_none() { n.header } else { String::new() };
    st.shown.push(Shown { holder: h, header, inst: item, age: 0.0, out: false });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(h: &str) -> HlNotify {
        HlNotify { item: None, header: h.into(), count: 0 }
    }

    #[test]
    fn identical_text_notifications_are_merged() {
        let mut q = Vec::new();
        assert!(enqueue(&mut q, &[], text("Caught!")));
        assert!(!enqueue(&mut q, &[], text("Caught!")));
        assert!(enqueue(&mut q, &[], text("Bell")));
        // Already on screen (not fading out): merged too.
        assert!(!enqueue(&mut Vec::new(), &["Caught!"], text("Caught!")));
        assert_eq!(q.len(), 2);
    }

    #[test]
    fn item_gains_are_never_merged() {
        let mut q = Vec::new();
        let item = HlNotify { item: Some("Galleons".into()), header: String::new(), count: 5 };
        assert!(enqueue(&mut q, &[""], item.clone()));
        assert!(enqueue(&mut q, &[""], item));
        assert_eq!(q.len(), 2);
    }

    #[test]
    fn queue_is_bounded() {
        let mut q = Vec::new();
        for i in 0..MAX_QUEUED * 3 {
            enqueue(&mut q, &[], text(&format!("n{i}")));
        }
        assert_eq!(q.len(), MAX_QUEUED);
    }
}
