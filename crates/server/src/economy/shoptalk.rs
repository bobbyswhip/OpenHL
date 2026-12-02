//! Lore-loop §3: **shop talk**. Opening a shop gives one line from its real state, as an HL toast with
//! the shop's name: the game Friday's ask "before the Saturday rush" (`quests::commissions::RUSH_ORDER`),
//! a line a market event emptied ("Out of Wiggenweld since the Pox"), an empty shelf, the dearest line
//! ("Moonstone's dear this week") or a flooded one. At most one line per player, shop and game day
//! (`worldloop::market_day_id`); a shop with nothing to say says nothing.
//!
//! Escape: `OPENHL_SHOP_TALK=0` (no lines). Properties: `economy.talk_dear_mul`, `economy.talk_cheap_mul`.

use std::{
    collections::HashSet,
    sync::Mutex,
};

use bevy::prelude::*;
use lightyear::prelude::{MessageSender, server::ClientOf};
use shared::{
    net::ReliableChannel,
    quests::{NoticeKind, QuestNotice, Txt},
};

use super::stock::{Line, ShopStock, StockOp};
use crate::{
    ServerPlayer,
    quests::happenings::{MarketEvent, MarketEvents},
    store::now,
};

pub mod tuning {
    shared::tunables! {
        prefix = "economy";
        /// Lore-loop §3: a shop calls a line "dear this week" at this × its scaled HL price or more.
        #[prop(min = 1.0, max = 10.0)]
        pub static TALK_DEAR_MUL: f32 = 1.25;
        /// ... and "cheap: the shelves are full" at this × or less.
        #[prop(min = 0.0, max = 1.0)]
        pub static TALK_CHEAP_MUL: f32 = 0.8;
    }
}
pub use tuning::*;

/// `OPENHL_SHOP_TALK=0`: shops say nothing on opening.
pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| shared::social::env_on("OPENHL_SHOP_TALK"))
}

static OPENED: Mutex<Vec<(Entity, String)>> = Mutex::new(Vec::new());

/// `inventory::handle_vendor_open`: `player` opened `vendor`'s shop (in reach, served).
pub fn opened(player: Entity, vendor: &str) {
    if enabled() {
        OPENED.lock().unwrap_or_else(|e| e.into_inner()).push((player, vendor.to_owned()));
    }
}

static CONSOLE: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Console `/shoptalk <name> <vendor>` (operators and tests): as if `<name>` had opened that shop.
pub fn push_console(line: String) {
    CONSOLE.lock().unwrap_or_else(|e| e.into_inner()).push(line);
}

fn console(players: Query<(Entity, &shared::net::PlayerName), With<ServerPlayer>>) {
    for line in std::mem::take(&mut *CONSOLE.lock().unwrap_or_else(|e| e.into_inner())) {
        let w: Vec<&str> = line.split_whitespace().collect();
        match (w.get(1), w.get(2)) {
            (Some(name), Some(vendor)) => match players.iter().find(|(_, p)| p.0.eq_ignore_ascii_case(name)) {
                Some((e, _)) => opened(e, vendor),
                None => println!("/shoptalk: no player named {name}"),
            },
            _ => println!("usage: /shoptalk <name> <vendor id>"),
        }
    }
}

/// The short name an event goes by in a shopkeeper's mouth.
fn since(ev: MarketEvent) -> &'static str {
    match ev {
        MarketEvent::DragonPox => "the Pox",
        MarketEvent::TrollSeason => "the trolls came down",
        MarketEvent::GoblinUnrest => "the goblins got restless",
        MarketEvent::PoacherRaid => "the poachers came",
        _ => "the rush",
    }
}

/// What `vendor` says: its living `lines` (item, line), the `events` in force, today's weekday (0 Sunday)
/// and the rush order (vendor, item). `None`: nothing worth saying.
pub fn line(vendor: &str, lines: &[(&str, &Line)], events: &[MarketEvent], weekday: u8, rush: Option<(&str, &str)>) -> Option<String> {
    let label = crate::quests::model::item_label;
    if weekday == 5
        && let Some((v, item)) = rush
        && v == vendor
    {
        return Some(format!("{} wanted before the Saturday rush.", label(item)));
    }
    let emptied_by = |item: &str| {
        events.iter().copied().find(|e| e.stock_effects().iter().any(|f| (f.vendor == vendor || f.vendor == "*") && f.item == item && matches!(f.op, StockOp::StockMul(m) if m < 1.0)))
    };
    let mut empty: Vec<&(&str, &Line)> = lines.iter().filter(|(_, l)| l.on_shelf() == 0).collect();
    empty.sort_by_key(|(i, _)| *i);
    if let Some((item, ev)) = empty.iter().find_map(|(i, _)| emptied_by(i).map(|e| (*i, e))) {
        return Some(format!("Out of {} since {}.", label(item), since(ev)));
    }
    if let Some((item, _)) = empty.first() {
        return Some(format!("Out of {} until the next delivery.", label(item)));
    }
    let ratio = |l: &Line| l.price() as f32 / l.base.max(1) as f32;
    let by_ratio = |a: &&(&str, &Line), b: &&(&str, &Line)| ratio(a.1).total_cmp(&ratio(b.1)).then(b.0.cmp(a.0));
    if let Some((item, _)) = lines.iter().filter(|(_, l)| ratio(l) >= TALK_DEAR_MUL.get()).max_by(by_ratio) {
        return Some(format!("{}'s dear this week.", label(item)));
    }
    if let Some((item, _)) = lines.iter().filter(|(_, l)| ratio(l) <= TALK_CHEAP_MUL.get()).min_by(by_ratio) {
        return Some(format!("{}'s cheap: the shelves are full.", label(item)));
    }
    None
}

/// rc78: the title scribe's line (`sinks.title_vendor`; `OPENHL_TITLE_SHOP=0`: none).
pub fn title_line(vendor: &str) -> Option<String> {
    (crate::sinks::titles_enabled() && vendor == crate::sinks::TITLE_VENDOR.get()).then(|| format!("Titles lettered for your nameplate, from {} g: /titles.", crate::sinks::title_prices().first().copied().unwrap_or(0)))
}

/// Who heard which shop on which game day.
#[derive(Resource, Default)]
pub struct ShopTalk {
    said: HashSet<(Entity, String, i64)>,
    pub lines: u32,
}

/// Opened shops say their line (once per player, shop and game day).
fn talk(
    mut talk: ResMut<ShopTalk>,
    stock: Option<Res<ShopStock>>,
    events: Option<Res<MarketEvents>>,
    players: Query<&ServerPlayer>,
    mut notices: Query<&mut MessageSender<QuestNotice>, With<ClientOf>>,
) {
    let opened = std::mem::take(&mut *OPENED.lock().unwrap_or_else(|e| e.into_inner()));
    if opened.is_empty() {
        return;
    }
    let unix = now();
    let day = crate::worldloop::market_day_id(unix);
    talk.said.retain(|k| k.2 == day);
    let evs: Vec<MarketEvent> = events.as_deref().map(|e| e.active.iter().map(|a| a.0).collect()).unwrap_or_default();
    let rush = crate::quests::commissions::rush_order();
    let weekday = crate::worldloop::game_weekday(unix);
    for (player, vendor) in opened {
        if talk.said.contains(&(player, vendor.clone(), day)) {
            continue;
        }
        let lines: Vec<(&str, &Line)> = stock.as_deref().map(|s| s.lines.iter().filter(|((v, _), _)| *v == vendor).map(|((_, i), l)| (i.as_str(), l)).collect()).unwrap_or_default();
        // rc78: with nothing else to say, the title scribe says what he letters (`sinks`).
        let Some(text) = line(&vendor, &lines, &evs, weekday, rush.as_ref().map(|r| (r.0.as_str(), r.1.as_str()))).or_else(|| title_line(&vendor)) else { continue };
        talk.said.insert((player, vendor.clone(), day));
        talk.lines += 1;
        let header = match crate::quests::commissions::shop(&vendor).0 {
            "a Hogsmeade shop" => "The shopkeeper",
            name => name,
        };
        info!("shop talk: {header} to {player:?}: {text}");
        if let Ok(sp) = players.get(player)
            && let Ok(mut tx) = notices.get_mut(sp.link)
        {
            tx.send::<ReliableChannel>(QuestNotice { kind: NoticeKind::Progress, header: Txt::en(header), text: Txt::en(text), have: 0, need: 0, quest: None });
        }
    }
}

pub struct ShopTalkPlugin;

impl Plugin for ShopTalkPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<ShopTalk>().add_systems(Update, (console, talk).chain());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn l(base: u32, stock: f32) -> Line {
        Line { base, target: 40, stock, mul: 1.0, rate: 1.0 }
    }

    #[test]
    fn shops_say_what_is_true() {
        let full = l(10, 40.0);
        let gone = l(10, 0.0);
        let dear = l(10, 12.0);
        let cheap = l(10, 120.0);
        // The Pox empties J. Pippin's Wiggenweld (HL's `WoundCleaning`).
        let pox = [MarketEvent::DragonPox];
        assert_eq!(line("PercivalPippin", &[("WoundCleaning", &gone), ("Edurus", &full)], &pox, 2, None).as_deref(), Some("Out of Wiggenweld Potion since the Pox."));
        assert!(line("PercivalPippin", &[("Edurus", &gone)], &[], 2, None).unwrap().ends_with("until the next delivery."));
        assert_eq!(line("ThomasBrown", &[("Moonstone", &dear), ("Edurus", &full)], &[], 2, None).as_deref(), Some("Moonstone's dear this week."));
        assert!(line("TimothyTeasdale", &[("Mallowsweet_Byproduct", &cheap)], &[], 2, None).unwrap().ends_with("the shelves are full."));
        assert_eq!(line("TimothyTeasdale", &[("Mallowsweet_Byproduct", &full)], &[], 2, None), None, "nothing worth saying");
        // Game Friday: Pippin asks before the Saturday rush; other shops don't.
        let rush = Some(("PercivalPippin", "WoundCleaning"));
        assert!(line("PercivalPippin", &[("Edurus", &full)], &[], 5, rush).unwrap().ends_with("before the Saturday rush."));
        assert_eq!(line("ThomasBrown", &[("Edurus", &full)], &[], 5, rush), None);
        assert_eq!(line("PercivalPippin", &[("Edurus", &full)], &[], 4, rush), None, "only on Friday");
    }

    /// One line per player, shop and game day, in a World.
    #[test]
    fn talk_initialises_and_speaks_once() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).add_plugins(ShopTalkPlugin);
        app.insert_resource(ShopStock::new([("ThomasBrown".to_owned(), "Moonstone".to_owned(), 10)]));
        app.world_mut().resource_mut::<ShopStock>().lines.values_mut().for_each(|l| l.stock = 5.0);
        let p = app.world_mut().spawn_empty().id();
        opened(p, "ThomasBrown");
        app.update();
        opened(p, "ThomasBrown");
        app.update();
        assert_eq!(app.world().resource::<ShopTalk>().lines, 1);
    }
}
