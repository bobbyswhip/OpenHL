//! Economy Stage G (docs/design/economy.md §6.4): `/stall visit <name>` opens HL's vendor screen
//! (`UI_BP_Vendor`) on a player's Market Day stall. The stall is the vendor id `stall:<name>`; the
//! server answers its `VendorOpen` / `BuyItem` (`server::worldloop::stalls`), so buying from a stall
//! is buying from a shop: the same screen, tiles and details panel. Every other `/stall ...` line
//! (licence, open, sell, close, buy) is a server command and goes out as chat.

use std::sync::Mutex;

use bevy::prelude::*;

use super::vendor::{HlUiBot, HlUiBotCmd};

static OUT: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The vendor id of `name`'s stall.
pub fn vendor_id(name: &str) -> String {
    format!("stall:{name}")
}

/// `/stall visit <name>`: taken here (`true`), the screen opens next frame.
pub fn command(line: &str) -> bool {
    let w: Vec<&str> = line.split_whitespace().collect();
    match w.as_slice() {
        ["/stall", "visit", name] => {
            OUT.lock().unwrap_or_else(|e| e.into_inner()).push((*name).to_owned());
            true
        }
        _ => false,
    }
}

/// The `/stall visit` names queued since the last call (the windowed screen opens each; a headless
/// bot sends the screen's `VendorOpen`, `net::bot_headless`).
pub fn take_visits() -> Vec<String> {
    std::mem::take(&mut *OUT.lock().unwrap_or_else(|e| e.into_inner()))
}

fn open(mut bot: Option<ResMut<HlUiBot>>, mut browser: Option<ResMut<crate::inventory::VendorBrowser>>) {
    let names = take_visits();
    for name in names {
        let id = vendor_id(&name);
        if let Some(b) = browser.as_deref_mut()
            && !b.vendors.iter().any(|v| v.0 == id)
        {
            b.vendors.push((id.clone(), format!("{name}'s stall")));
        }
        info!("hlui: visiting {name}'s stall");
        if let Some(bot) = bot.as_deref_mut() {
            bot.0.push(HlUiBotCmd::Vendor { id, sell: false });
        }
    }
}

pub fn register(app: &mut App) {
    app.add_systems(Update, open);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visit_opens_the_vendor_screen_on_the_stall() {
        assert!(!command("/stall open"), "a server command");
        assert!(!command("/stall"));
        let mut app = App::new();
        app.add_plugins(MinimalPlugins).init_resource::<HlUiBot>().init_resource::<crate::inventory::VendorBrowser>();
        register(&mut app);
        assert!(command("/stall visit Ada"));
        app.update();
        let bot = app.world().resource::<HlUiBot>();
        assert!(matches!(bot.0.as_slice(), [HlUiBotCmd::Vendor { id, sell: false }] if id == "stall:Ada"));
        assert!(app.world().resource::<crate::inventory::VendorBrowser>().vendors.iter().any(|v| v.0 == "stall:Ada" && v.1 == "Ada's stall"));
    }
}
