// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 OpenHL contributors
//! Rust SDK for OpenHL server plugins (docs/design/plugins.md §19.3).
//!
//! A plugin is a WebAssembly component (`wasm32-wasip2`, `crate-type = ["cdylib"]`) that
//! implements [`Plugin`] and exports it with [`export_plugin!`]:
//!
//! ```ignore
//! use openhl_plugin_sdk::prelude::*;
//!
//! #[derive(Default)]
//! struct Hello;
//!
//! impl Plugin for Hello {
//!     fn on_enable(&mut self) -> Result<(), String> {
//!         subscribe(EventKind::PlayerJoin, Priority::Normal, false, None);
//!         command("hello", "/hello", "Say hello", None)?;
//!         Ok(())
//!     }
//!     fn on_event(&mut self, ev: &Event, _cancelled: bool) -> Outcome {
//!         if let Event::PlayerJoin(j) = ev {
//!             let _ = host::toast(&Target::Player(j.player), &lit(format!("Welcome, {}!", j.name)));
//!         }
//!         Outcome::Pass
//!     }
//! }
//!
//! export_plugin!(Hello);
//! ```
//!
//! Everything the server offers is in [`host`] (the generated WIT bindings of
//! `openhl:plugin/host`) and [`events`]; this crate adds the lifecycle trait, batching, config
//! parsing and small helpers.

#[doc(hidden)]
#[cfg(not(feature = "packs"))]
pub mod bindings {
    wit_bindgen::generate!({
        path: "../../crates/plugin-api/wit",
        world: "plugin",
        pub_export_macro: true,
        export_macro_name: "__export_world_plugin",
        default_bindings_module: "openhl_plugin_sdk::bindings",
    });
}

/// Feature `packs`: the same plugin world plus `openhl:packs/packs` (the server's content pack:
/// sounds, music, props, cell icons; docs/design/content-packs.md §5.2). Needs a server with
/// content-pack support; the plugin still declares `api = "0.1"`.
#[doc(hidden)]
#[cfg(feature = "packs")]
pub mod bindings {
    wit_bindgen::generate!({
        path: ["../../crates/plugin-api/wit", "../../crates/plugin-api/wit-packs"],
        world: "openhl:packs/plugin-packs",
        // The 0.1 interfaces come from the other package: generated here too (same paths).
        generate_all,
        pub_export_macro: true,
        export_macro_name: "__export_world_plugin",
        default_bindings_module: "openhl_plugin_sdk::bindings",
    });
}

pub use bindings::openhl::plugin::{events, host, types};
/// The content-pack calls (feature `packs`).
#[cfg(feature = "packs")]
pub use bindings::openhl::packs::packs;

pub mod prelude {
    pub use crate::events::{Delivery, Event, EventKind, EventMut, Filter, Outcome};
    pub use crate::host::{self, Level, Target};
    pub use crate::types::{Error as HostError, PropValue, Text, Vec3};
    pub use crate::{Plugin, command, config, debug, error, export_plugin, info, lit, loc, subscribe, warn};
    pub use crate::types::Priority;
}

use events::{Delivery, Event, Outcome};

/// A server plugin. Every method has a default; implement what you use.
pub trait Plugin: Default + 'static {
    /// Declare things (properties are readable); no subscriptions or world access yet.
    fn on_load(&mut self) -> Result<(), String> {
        Ok(())
    }
    /// Subscribe to events, register commands and services, define zones.
    fn on_enable(&mut self) -> Result<(), String> {
        Ok(())
    }
    /// `reason`: "stop" | "reload" | "dependency" | "failed".
    fn on_disable(&mut self, _reason: &str) {}
    /// One event (hot events arrive batched, but the SDK hands them over one by one in order).
    /// `cancelled`: whether an earlier handler cancelled it.
    fn on_event(&mut self, _ev: &Event, _cancelled: bool) -> Outcome {
        Outcome::Pass
    }
    /// A command this plugin registered. `sender` = the player's entity id, `None` = console.
    fn on_command(&mut self, _sender: Option<u64>, name: &str, _args: &[String]) -> Result<String, String> {
        Err(format!("/{name}: not handled"))
    }
    /// A call to a service this plugin provides.
    fn on_service(&mut self, name: &str, method: &str, _payload: &[u8]) -> Result<Vec<u8>, String> {
        Err(format!("{name}: no method {method}"))
    }
}

/// Exports a [`Plugin`] type as the component's `world plugin`.
#[macro_export]
macro_rules! export_plugin {
    ($ty:ty) => {
        const _: () = {
            use std::cell::RefCell;
            thread_local! {
                static PLUGIN: RefCell<Option<$ty>> = const { RefCell::new(None) };
            }
            fn with<R>(f: impl FnOnce(&mut $ty) -> R) -> R {
                PLUGIN.with(|p| {
                    let mut p = p.borrow_mut();
                    f(p.get_or_insert_with(<$ty as Default>::default))
                })
            }
            struct Guest;
            impl $crate::bindings::Guest for Guest {
                fn on_load() -> Result<(), String> {
                    with(|p| $crate::Plugin::on_load(p))
                }
                fn on_enable() -> Result<(), String> {
                    with(|p| $crate::Plugin::on_enable(p))
                }
                fn on_disable(reason: String) {
                    with(|p| $crate::Plugin::on_disable(p, &reason))
                }
                fn on_event(d: $crate::events::Delivery) -> $crate::events::Outcome {
                    with(|p| $crate::Plugin::on_event(p, &d.ev, d.cancelled))
                }
                fn on_batch(ds: Vec<$crate::events::Delivery>) -> Vec<$crate::events::Outcome> {
                    with(|p| $crate::__run_batch(p, ds))
                }
                fn on_command(sender: Option<u64>, name: String, args: Vec<String>) -> Result<String, String> {
                    with(|p| $crate::Plugin::on_command(p, sender, &name, &args))
                }
                fn on_service(name: String, method: String, payload: Vec<u8>) -> Result<Vec<u8>, String> {
                    with(|p| $crate::Plugin::on_service(p, &name, &method, &payload))
                }
            }
            $crate::bindings::__export_world_plugin!(Guest with_types_in $crate::bindings);
        };
    };
}

#[doc(hidden)]
pub fn __run_batch<P: Plugin>(p: &mut P, ds: Vec<Delivery>) -> Vec<Outcome> {
    ds.iter().map(|d| p.on_event(&d.ev, d.cancelled)).collect()
}

/// Subscribes to an event kind; returns the subscription id.
pub fn subscribe(kind: events::EventKind, prio: types::Priority, ignore_cancelled: bool, filter: Option<events::Filter>) -> u32 {
    events::subscribe(kind, prio, ignore_cancelled, filter.as_ref())
}

/// Registers a command (the player needs `permission`, when given; the console always may).
pub fn command(name: &str, usage: &str, description: &str, permission: Option<&str>) -> Result<(), String> {
    host::register_command(&host::CommandSpec { name: name.into(), usage: usage.into(), description: description.into(), permission: permission.map(Into::into), console: true }).map_err(|e| format!("{e:?}"))
}

/// The plugin's effective `config.toml`, deserialised into `T` (missing keys → `T`'s serde defaults).
pub fn config<T: serde::de::DeserializeOwned>() -> Result<T, String> {
    toml::from_str(&host::config()).map_err(|e| format!("config.toml: {e}"))
}

/// A literal display text.
pub fn lit(s: impl Into<String>) -> types::Text {
    types::Text::Lit(s.into())
}

/// An HL localisation key (resolved by each client in its player's language).
pub fn loc(key: impl Into<String>) -> types::Text {
    types::Text::Loc(key.into())
}

pub fn debug(msg: &str) {
    host::log(host::Level::Debug, msg);
}
pub fn info(msg: &str) {
    host::log(host::Level::Info, msg);
}
pub fn warn(msg: &str) {
    host::log(host::Level::Warn, msg);
}
pub fn error(msg: &str) {
    host::log(host::Level::Error, msg);
}

/// Per-character data helpers (namespaced by the host to this plugin).
pub mod data {
    use crate::{host, types::PropValue};

    pub fn get_i64(player: u64, key: &str) -> i64 {
        match host::data_get(player, key) {
            Some(PropValue::I(i)) => i,
            _ => 0,
        }
    }

    /// Adds `by` to an integer counter and returns the new value.
    pub fn incr(player: u64, key: &str, by: i64) -> i64 {
        let v = get_i64(player, key) + by;
        let _ = host::data_set(player, key, Some(&PropValue::I(v)));
        v
    }
}
