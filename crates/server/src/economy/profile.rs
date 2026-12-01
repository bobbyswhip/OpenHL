//! rc157 (`scratch\notes\rc157-profile-protocol.md`): the **recommended pricing profile**, one opt-in switch for the
//! owner's open pricing decisions. Off by default, and off changes nothing.
//!
//! On (`OPENHL_ECON_PROFILE=recommended`, or `economy.profile = "recommended"` under `[properties]` in
//! `server.toml`), its values are written into the `server.toml` layer *under* the file: a key the owner sets in the
//! file, on the command line, by a plugin or at the console still wins. Each value is an ordinary property, so each
//! can be set back on its own (`/prop set exchange.owl_order_fee 2`).
//!
//! | property | off | recommended |
//! |---|---|---|
//! | `exchange.owl_order_fee` (an Exchange order by owl from the Owlery or the Post Office) | 2 g | 0 |
//! | `exchange.tax_min` (the goblins' least cut of a sale worth 2 g or more) | 0 | 1 g |
//! | `economy.commission_lift_margin` (`commissions::lift_pay`) | 0 (off) | 0.15 |
//! | `economy.buyback_daily` | 60 g | 40 g |
//! | `market.stall_min_year_market_day` (`stalls::licence_check_on`) | 3 | 1 |
//! | `dungeon.loot_buff_potions` (rc158, `dungeon_loot::without_buff_potions`) | true | false |
//!
//! rc160 (`scratch\notes\rc160-tune-protocol.md`): a second profile, **launch** (`OPENHL_ECON_PROFILE=launch`): every
//! value of `recommended` plus the potion-demand and Market Day settings measured together (`launch_values`):
//!
//! | property | off | launch |
//! |---|---|---|
//! | `dungeon.loot_wiggenweld_max_band` (rc159: Wiggenweld only in Tier 1 chests) | 5 | 1 |
//! | `dungeon.health_regen` (rc159: natural regeneration inside a dungeon, a share of the Overland's) | 1.0 | [`LAUNCH_HEALTH_REGEN`] |
//! | `market.crowd_fee_share` (rc159: the day's stall fees back into the crowd's purse) | 0 | 0.2 |
//! | `market.stall_tax_min` (rc159: the goblins' least cut of a stall sale) | 0 | 1 g |
//!
//! Measured and left out ([`extras`]; each one alone tips a gold gate sim, see the notes):
//! `economy.commission_brew_min_units` 2 (`commissions::brew_floor`) and `shops.brew_cost_floor` true (which the
//! lift needs to raise Wiggenweld past its own shop cap of 13 g).

use shared::props::{AnyProp, PropValue};

pub mod tuning {
    shared::tunables! {
        prefix = "economy";
        /// rc157: a named pricing profile: "" none, "recommended" the owner-decision profile (`docs/properties/env-escapes.md`,
        /// section rc157), "launch" recommended plus the potion-demand and Market Day settings (section rc160). Its values
        /// sit under this file's own keys (a key set here wins). `OPENHL_ECON_PROFILE` overrides it.
        #[prop(reload = Restart)]
        pub static PROFILE: String = String::new();
    }
}
pub use tuning::PROFILE;

/// The environment switch (`recommended`; empty, `0` or `off`: none, whatever the file says).
pub const ENV: &str = "OPENHL_ECON_PROFILE";
/// rc157's profile.
pub const RECOMMENDED: &str = "recommended";
/// rc160's profile: `recommended` and [`launch_values`].
pub const LAUNCH: &str = "launch";
/// Every profile there is.
pub const NAMES: [&str; 2] = [RECOMMENDED, LAUNCH];
/// rc160: the launch profile's `dungeon.health_regen` (measured live at 1 / 0.5 / 0.25 / 0, see the notes).
pub const LAUNCH_HEALTH_REGEN: f64 = 0.25;

/// The profile `name` stands for (any case, trimmed).
fn named(name: &str) -> Option<&'static str> {
    NAMES.into_iter().find(|n| name.trim().eq_ignore_ascii_case(n))
}

/// The properties a profile sets, and to what. `None`: no such profile.
pub fn values(name: &str) -> Option<Vec<(&'static dyn AnyProp, PropValue)>> {
    use crate::{economy::exchange, quests::commissions, worldloop::stalls};
    let name = named(name)?;
    let mut v = vec![
        (&exchange::OWL_ORDER_FEE as &dyn AnyProp, PropValue::Int(0)),
        (&exchange::TAX_MIN, PropValue::Int(1)),
        (&commissions::COMMISSION_LIFT_MARGIN, PropValue::Float(0.15)),
        (&super::BUYBACK_DAILY, PropValue::Int(40)),
        (&stalls::STALL_MIN_YEAR_MARKET_DAY, PropValue::Int(1)),
        (&crate::dungeon_loot::LOOT_BUFF_POTIONS, PropValue::Bool(false)),
    ];
    if name == LAUNCH {
        v.extend(launch_values());
    }
    Some(v)
}

/// rc160: what `launch` adds to `recommended`.
pub fn launch_values() -> Vec<(&'static dyn AnyProp, PropValue)> {
    use crate::{dungeon_loot, worldloop::crowd, worldloop::stalls};
    vec![
        (&dungeon_loot::LOOT_WIGGENWELD_MAX_BAND as &dyn AnyProp, PropValue::Int(1)),
        (&dungeon_loot::HEALTH_REGEN_IN_DUNGEONS, PropValue::Float(LAUNCH_HEALTH_REGEN)),
        (&crowd::CROWD_FEE_SHARE, PropValue::Float(0.2)),
        (&stalls::STALL_TAX_MIN, PropValue::Int(1)),
    ]
}

/// rc157: the two settings measured with the profile and left out of it (an owner may set them on their own).
pub fn extras() -> Vec<(&'static dyn AnyProp, PropValue)> {
    vec![
        (&crate::quests::commissions::COMMISSION_BREW_MIN_UNITS as &dyn AnyProp, PropValue::Int(2)),
        (&crate::inventory::shop_tuning::BREW_COST_FLOOR, PropValue::Bool(true)),
    ]
}

/// The profile asked for: `env` (`OPENHL_ECON_PROFILE`) when set, else the file's `economy.profile`. `Ok(None)`: none.
pub fn requested(env: Option<&str>, file: Option<&str>) -> Result<Option<&'static str>, String> {
    let name = match env.map(str::trim) {
        Some("" | "0" | "off") => return Ok(None),
        Some(v) => v,
        None => match file.map(str::trim) {
            None | Some("") => return Ok(None),
            Some(v) => v,
        },
    };
    named(name).map(Some).ok_or_else(|| format!("economy.profile: unknown profile {name:?} (known: \"{RECOMMENDED}\", \"{LAUNCH}\")"))
}

/// The `server.toml`-layer entries a profile adds under the file's own keys (`file`: the flattened `[properties]`):
/// every profile value whose key the file leaves out, and `economy.profile` itself when only the environment named it.
pub fn layer_entries(file: &[(String, PropValue)], env: Option<&str>) -> Result<Vec<(String, PropValue)>, String> {
    let key = PROFILE.key();
    let named = in_file(file);
    let Some(name) = requested(env, named)? else { return Ok(vec![]) };
    let mut out: Vec<(String, PropValue)> = values(name).unwrap_or_default().into_iter().map(|(p, v)| (p.key(), v)).filter(|(k, _)| !file.iter().any(|(f, _)| f == k)).collect();
    if named.is_none() {
        out.push((key, PropValue::Str(name.to_owned())));
    }
    Ok(out)
}

/// The file's `economy.profile`, if it names one.
fn in_file(file: &[(String, PropValue)]) -> Option<&str> {
    let key = PROFILE.key();
    file.iter().find(|(k, _)| *k == key).and_then(|(_, v)| match v {
        PropValue::Str(s) => Some(s.as_str()),
        _ => None,
    })
}

/// The profile in force for these `[properties]` and environment (for the start-up line), if any.
pub fn active(file: &[(String, PropValue)], env: Option<&str>) -> Option<&'static str> {
    requested(env, in_file(file)).ok().flatten()
}

/// Test only: puts the profile's values straight into the properties (`on`), or back to their defaults. Process-wide:
/// only for a test run alone (the ignored `sim_audit::profile_income`) or a run with [`ENV`] set ([`apply_env_for_sims`]).
#[cfg(test)]
pub fn set_for_test(on: bool) {
    set_named_for_test(on.then_some(RECOMMENDED));
}

/// Test only: [`set_for_test`] for any profile: every property any profile sets back to its default, then `name`'s
/// values on (`None`: all off).
#[cfg(test)]
pub fn set_named_for_test(name: Option<&str>) {
    for (p, _) in values(LAUNCH).unwrap_or_default() {
        p.put(None).expect("default");
    }
    for (p, v) in name.and_then(values).unwrap_or_default() {
        p.put(Some(&v)).expect("profile value");
    }
    let on = name.is_some();
    // The measured extras go back to their defaults with it (`sim_audit::profile_income` sets them one by one).
    if !on {
        for (p, _) in extras() {
            p.put(None).expect("default");
        }
    }
}

/// Test only: with `OPENHL_ECON_PROFILE=recommended` in the test process, the econ sims run with the profile on (the
/// gate sims call it through `sim_e::game_db`). Without it, nothing.
#[cfg(test)]
pub fn apply_env_for_sims() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if let Ok(Some(name)) = requested(std::env::var(ENV).ok().as_deref(), None) {
            set_named_for_test(Some(name));
            // `OPENHL_ECON_PROFILE_LESS=<key,...>`: those properties left at their defaults (a what-if).
            let less = std::env::var("OPENHL_ECON_PROFILE_LESS").unwrap_or_default();
            for (p, _) in values(name).unwrap_or_default() {
                if less.split(',').any(|k| k.trim() == p.key()) {
                    p.put(None).expect("default");
                }
            }
            // `OPENHL_ECON_PROFILE_PLUS=<key,...>`: and those of the [`extras`] on (a what-if).
            let plus = std::env::var("OPENHL_ECON_PROFILE_PLUS").unwrap_or_default();
            for (p, v) in extras() {
                if plus.split(',').any(|k| k.trim() == p.key()) {
                    p.put(Some(&v)).expect("extra value");
                }
            }
            eprintln!("econ sims: pricing profile {name} on ({ENV}); less [{less}]; plus [{plus}]");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_profile_is_off_unless_asked_for() {
        assert_eq!(requested(None, None), Ok(None));
        assert_eq!(requested(None, Some("")), Ok(None));
        assert_eq!(requested(Some("off"), Some("recommended")), Ok(None), "the environment wins");
        assert_eq!(requested(Some("0"), None), Ok(None));
        assert_eq!(requested(Some("recommended"), None), Ok(Some(RECOMMENDED)));
        assert_eq!(requested(None, Some("Recommended")), Ok(Some(RECOMMENDED)));
        assert!(requested(Some("cheap"), None).is_err(), "a typo keeps the server from starting");
        assert_eq!(requested(Some(" Launch "), None), Ok(Some(LAUNCH)));
        assert_eq!(requested(None, Some("launch")), Ok(Some(LAUNCH)));
        assert_eq!(requested(Some("off"), Some("launch")), Ok(None));
        assert_eq!(layer_entries(&[], None), Ok(vec![]));
        assert_eq!(PROFILE.default_value(), "");
    }

    #[test]
    fn the_profile_sits_under_the_owners_keys() {
        let all = layer_entries(&[], Some("recommended")).unwrap();
        let keys: Vec<&str> = all.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["exchange.owl_order_fee", "exchange.tax_min", "economy.commission_lift_margin", "economy.buyback_daily", "market.stall_min_year_market_day", "dungeon.loot_buff_potions", "economy.profile"]);
        // The owner keeps the owl fee at 2 g: the file's key is left alone, the rest of the profile applies.
        let file = vec![("economy.profile".to_owned(), PropValue::Str("recommended".into())), ("exchange.owl_order_fee".to_owned(), PropValue::Int(2))];
        let some = layer_entries(&file, None).unwrap();
        assert!(!some.iter().any(|(k, _)| k == "exchange.owl_order_fee" || k == "economy.profile"));
        assert_eq!(some.len(), 5);
        assert!(some.contains(&("economy.buyback_daily".to_owned(), PropValue::Int(40))));
        // Every value is one its property accepts.
        for (p, v) in values(RECOMMENDED).unwrap().into_iter().chain(extras()) {
            assert!(p.accepts(&v), "{}", p.key());
            assert!(p.decl().check(&v).is_ok(), "{} in range", p.key());
        }
    }

    #[test]
    fn the_launch_profile_is_recommended_and_four_more() {
        let rec = layer_entries(&[], Some("recommended")).unwrap();
        let launch = layer_entries(&[], Some("launch")).unwrap();
        // `recommended` is untouched: the same six values, then its name.
        let six: Vec<(String, PropValue)> = rec[..6].to_vec();
        assert_eq!(&launch[..6], &six[..], "launch starts with every recommended value");
        assert_eq!(rec.last(), Some(&("economy.profile".to_owned(), PropValue::Str("recommended".into()))));
        assert_eq!(rec.len(), 7);
        let extra: Vec<(&str, PropValue)> = launch[6..launch.len() - 1].iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
        assert_eq!(
            extra,
            [
                ("dungeon.loot_wiggenweld_max_band", PropValue::Int(1)),
                ("dungeon.health_regen", PropValue::Float(LAUNCH_HEALTH_REGEN)),
                ("market.crowd_fee_share", PropValue::Float(0.2)),
                ("market.stall_tax_min", PropValue::Int(1)),
            ]
        );
        assert_eq!(launch.last(), Some(&("economy.profile".to_owned(), PropValue::Str("launch".into()))));
        // Every launch value is one its property accepts, each differs from today's default, and none is set twice.
        let all = values(LAUNCH).unwrap();
        for (p, v) in &all {
            assert!(p.accepts(v) && p.decl().check(v).is_ok(), "{}", p.key());
            assert!(all.iter().filter(|(q, _)| q.key() == p.key()).count() == 1, "{} once", p.key());
        }
        for (p, v) in launch_values() {
            assert_ne!(p.decl().check(&v), Ok(p.decl().default), "{} changes something", p.key());
        }
        // The owner's own key wins here too: a file that keeps dungeon regeneration at 1 keeps it.
        let file = vec![("economy.profile".to_owned(), PropValue::Str("launch".into())), ("dungeon.health_regen".to_owned(), PropValue::Float(1.0))];
        let some = layer_entries(&file, None).unwrap();
        assert!(!some.iter().any(|(k, _)| k == "dungeon.health_regen" || k == "economy.profile"));
        assert_eq!(some.len(), 9);
        assert_eq!(active(&file, None), Some(LAUNCH));
        assert_eq!(active(&file, Some("recommended")), Some(RECOMMENDED), "the environment wins");
        assert_eq!(active(&[], None), None);
    }
}
