// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 OpenHL contributors
//! The plugin author guide's examples (docs/plugins/README.md §5), as one plugin that builds in
//! CI. Each rule is off until the owner sets it in this plugin's `config.toml`. An SDK sample:
//! the server bundle doesn't ship it.

use openhl_plugin_sdk::{
    events::{FlooMut, UiActionKind, VendorTradeMut},
    prelude::*,
};
use serde::Deserialize;

#[derive(Deserialize, Default)]
#[serde(default)]
struct Config {
    whitelist: Vec<String>,
    vendor_tax_pct: u32,
    free_floo: bool,
    chests_closed: bool,
    ko_secs: f64,
    /// `/shop`: a plugin-run shop window (item id, price in Galleons). Empty: no `/shop`.
    shop: Vec<(String, u32)>,
    /// A duelling arena: a sphere (x, y, z in world metres, radius) where PvP is on even inside a
    /// sanctuary. None: no arena.
    arena: Option<[f32; 4]>,
}

const SHOP: &str = "examples-shop";
const CONFIRM: &str = "examples-confirm";
const ARENA: &str = "examples-arena";

#[derive(Default)]
struct Examples {
    cfg: Config,
}

impl Plugin for Examples {
    fn on_load(&mut self) -> Result<(), String> {
        self.cfg = config::<Config>()?;
        Ok(())
    }

    fn on_enable(&mut self) -> Result<(), String> {
        // Subscribe only to what a rule needs: unsubscribed events cost nothing.
        if !self.cfg.whitelist.is_empty() {
            subscribe(EventKind::PlayerPreLogin, Priority::Normal, false, None);
        }
        if self.cfg.vendor_tax_pct > 0 {
            subscribe(EventKind::VendorBuy, Priority::Normal, true, None);
        }
        if self.cfg.free_floo {
            subscribe(EventKind::PlayerFloo, Priority::Normal, true, None);
        }
        if self.cfg.chests_closed {
            subscribe(EventKind::ObjectInteract, Priority::Normal, true, None);
        }
        // A property override (plugin layer): needs `properties.write:combat.ko_secs`.
        if self.cfg.ko_secs > 0.0 {
            host::set_property("combat.ko_secs", &PropValue::F(self.cfg.ko_secs)).map_err(|e| format!("combat.ko_secs: {e:?}"))?;
        }
        if !self.cfg.shop.is_empty() {
            command("shop", "/shop", "Open the example shop", None)?;
        }
        command("confirm", "/confirm", "Open an example confirm dialog", None)?;
        // Window events only ever reach the plugin that opened the window.
        subscribe(EventKind::PlayerUi, Priority::Normal, false, None);
        if let Some([x, y, z, r]) = self.cfg.arena {
            // A higher priority than a sanctuary's 0 wins where they overlap.
            let zone = host::Zone {
                id: ARENA.into(),
                name: "Duelling Arena".into(),
                shape: host::Shape::Sphere((Vec3 { x, y, z }, r)),
                priority: 10,
                flags: vec![("pvp".into(), "allow".into())],
                banner: true,
            };
            host::define_zone(&zone).map_err(|e| format!("arena: {e:?}"))?;
            let only_arena = Filter { players_only: true, zones: vec![ARENA.into()], windows: vec![] };
            subscribe(EventKind::PlayerZoneEnter, Priority::Monitor, false, Some(only_arena));
        }
        command("examples", "/examples", "What the SDK examples plugin is doing", None)?;
        Ok(())
    }

    fn on_disable(&mut self, _reason: &str) {
        // Plugin-layer overrides are dropped with the plugin anyway; this is explicit.
        if self.cfg.ko_secs > 0.0 {
            host::clear_property("combat.ko_secs");
        }
    }

    fn on_event(&mut self, ev: &Event, _cancelled: bool) -> Outcome {
        match ev {
            // Cancel = refuse the join; the reason is the kick text.
            Event::PlayerPreLogin(p) if !self.cfg.whitelist.iter().any(|n| n.eq_ignore_ascii_case(&p.name)) => Outcome::Cancel(Some("This server is whitelisted.".into())),
            // Modify = change the trade: here the unit price.
            Event::VendorBuy(t) => {
                let taxed = t.unit_price + t.unit_price * self.cfg.vendor_tax_pct / 100;
                Outcome::Modify(EventMut::VendorBuy(VendorTradeMut { qty: None, unit_price: Some(taxed) }))
            }
            Event::PlayerFloo(_) => Outcome::Modify(EventMut::PlayerFloo(FlooMut { cost: Some(0) })),
            Event::ObjectInteract(i) if i.family == "chest" => Outcome::Cancel(Some("The chests are sealed on this server.".into())),
            Event::PlayerZoneEnter(z) if z.zone == ARENA => {
                let _ = host::toast(&Target::Player(z.player), &lit("You enter the arena: duels are on here."));
                Outcome::Pass
            }
            // A confirm dialog's buttons arrive as `click` with the button id as the widget.
            Event::PlayerUi(u) if u.window == CONFIRM && u.action == UiActionKind::Click => {
                let _ = host::toast(&Target::Player(u.player), &lit(format!("You chose: {}", u.widget)));
                Outcome::Pass
            }
            Event::PlayerUi(u) if u.window == SHOP && u.action == UiActionKind::Select => {
                self.buy(u.player, &u.value);
                Outcome::Pass
            }
            _ => Outcome::Pass,
        }
    }

    fn on_command(&mut self, sender: Option<u64>, name: &str, _args: &[String]) -> Result<String, String> {
        if name == "confirm" {
            let player = sender.ok_or("players only")?;
            let buttons = vec![host::Button { id: "yes".into(), label: lit("Yes") }, host::Button { id: "no".into(), label: lit("No") }];
            host::confirm(player, CONFIRM, &lit("Example"), &lit("Do you want to continue?"), &buttons).map_err(|e| format!("{e:?}"))?;
            return Ok(String::new());
        }
        if name == "shop" {
            let player = sender.ok_or("players only")?;
            self.open_shop(player)?;
            return Ok(String::new());
        }
        let c = &self.cfg;
        Ok(format!(
            "whitelist: {} name(s); shop tax: {}%; free Floo: {}; chests closed: {}; combat.ko_secs: {:?}",
            c.whitelist.len(),
            c.vendor_tax_pct,
            c.free_floo,
            c.chests_closed,
            host::get_property("combat.ko_secs")
        ))
    }
}

impl Examples {
    /// An item-grid window in HL's vendor frame: one cell per line, priced.
    fn open_shop(&self, player: u64) -> Result<(), String> {
        let cells = self
            .cfg
            .shop
            .iter()
            .map(|(item, price)| host::ItemCell { id: item.clone(), item: item.clone(), count: 1, price: Some(*price), enabled: true })
            .collect();
        let w = host::Window {
            id: SHOP.into(),
            title: lit("Example Shop"),
            frame: host::Frame::Vendor,
            body: Some(lit("Select an item to buy it.")),
            cells,
            columns: 4,
            text_input: None,
        };
        host::open_window(player, &w).map_err(|e| format!("{e:?}"))
    }

    /// `select` carries the cell id (here, the item id). Gold first, then the item; refund if
    /// the item can't be given.
    fn buy(&self, player: u64, item: &str) {
        let Some((_, price)) = self.cfg.shop.iter().find(|(i, _)| i == item) else { return };
        let say = |t: String| {
            let _ = host::toast(&Target::Player(player), &lit(t));
        };
        if host::add_gold(player, -(*price as i64), "sdk-examples shop").is_err() {
            say(format!("You need {price} Galleons."));
            return;
        }
        match host::give_item(player, item, 1, "sdk-examples shop") {
            Ok(1) => say(format!("Bought {item} for {price} Galleons.")),
            _ => {
                let _ = host::add_gold(player, *price as i64, "sdk-examples shop refund");
                say("That item can't be given right now.".into());
            }
        }
    }
}

export_plugin!(Examples);
