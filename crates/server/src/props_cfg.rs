// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 OpenHL contributors
//! The server side of the property registry (docs/design/plugins.md §12): `server.toml`, the
//! override layers, the `/prop` console, `openhl-server props dump`, and the `PropertySync` that
//! carries `replicated` / `predicted` values to clients.

use std::{
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
};

use bevy::prelude::*;
use lightyear::prelude::{server::ClientOf, *};
use shared::{
    net::ReliableChannel,
    plugin_ui::PropertySync,
    props::{self, Layers, PropValue, Scope},
};

static LAYERS: LazyLock<Mutex<Layers>> = LazyLock::new(|| Mutex::new(Layers::default()));

/// Runs `f` on the process-wide override layers.
pub fn with_layers<R>(f: impl FnOnce(&mut Layers) -> Result<R, String>) -> Result<R, String> {
    let mut l = LAYERS.lock().unwrap_or_else(|p| p.into_inner());
    f(&mut l)
}

/// Every property group the server knows. Add new groups here (and nowhere else).
pub fn register_all() {
    crate::npc_tuning::register();
    crate::netstate::tuning::register();
    crate::plugins::tuning::register_all();
    crate::school::curfew::tuning::register();
    crate::school::prefects::tuning::register();
    crate::tale::tuning::register();
    crate::school::hogsmeade::tuning::register();
    crate::school::discipline::tuning::register();
    crate::school::lessons::tuning::register();
    crate::school::practical::tuning::register();
    crate::school::early::tuning::register();
    crate::school::clubs::tuning::register();
    crate::school::wellfed::tuning::register();
    crate::school::awards::tuning::register();
    crate::inventory::tuning::register();
    crate::gear::tuning::register();
    crate::inventory::shop_tuning::register();
    crate::economy::tuning::register();
    crate::economy::profile::tuning::register();
    crate::conduct::tuning::register();
    crate::contraband::tuning::register();
    crate::groups::tuning::register();
    crate::ror::tuning::register();
    crate::economy::stock::tuning::register();
    crate::economy::exchange::tuning::register();
    crate::economy::loom::tuning::register();
    crate::crafts::tuning::register();
    crate::school::house::project_tuning::register();
    crate::quests::content::bundle_tuning::register();
    crate::quests::commissions::tuning::register();
    crate::quests::cupboard::tuning::register();
    crate::floo::tuning::register();
    crate::gathering::tuning::register();
    crate::beasts::tuning::register();
    crate::plots::tuning::register();
    crate::vivarium::tuning::register();
    crate::worldloop::tuning::register();
    crate::worldloop::stalls::tuning::register();
    crate::worldloop::crowd::tuning::register();
    crate::wildlife::tuning::register();
    crate::enemies::tuning::register();
    crate::worldboss::tuning::register();
    crate::enemy_ai::tuning::register();
    crate::enemy_barks::tuning::register();
    crate::dungeon_world::tuning::register();
    crate::dungeon_loot::tuning::register();
    crate::dungeons::tuning::register();
    crate::dungeons::jail_tuning::register();
    crate::collectibles::tuning::register();
    crate::flykeys::tuning::register();
    crate::quests::tuning::register();
    crate::quests::isidora::tuning::register();
    crate::quests::hotspots::tuning::register();
    crate::worldfx::tuning::register();
    crate::spelldoors::tuning::register();
    crate::doors::tuning::register();
    crate::voice::tuning::register();
    crate::utility::tuning::register();
    crate::weather::tuning::register();
    crate::seasons::tuning::register();
    crate::clock::tuning::register();
    crate::persist::tuning::register();
    crate::persist::world_policy::register();
    crate::transit::tuning::register();
    crate::joinwarm::tuning::register();
    crate::combat::tuning::register();
    // Stream G: restyle / wand venues, Gringotts.
    crate::wardrobe::tuning::register();
    crate::bank::tuning::register();
    crate::trade::tuning::register();
    crate::owlpost::tuning::register();
    crate::prophet::tuning::register();
    crate::economy::shoptalk::tuning::register();
    crate::economy::fund::tuning::register();
    crate::rp::tuning::register();
    crate::sinks::tuning::register();
    shared::plugin_ui::register_shared_properties();
    crate::body_tuning::register();
    crate::cheats::tuning::register();
    crate::session::tuning::register();
    crate::store::realm::tuning::register();
    crate::server_tuning::register();
    crate::auth::tuning::register();
    crate::packs::tuning::register();
}

/// `server.toml` (docs/design/plugins.md §8.3, §12.3), parsed.
#[derive(Resource, Clone, Debug, Default)]
pub struct ServerToml {
    /// Where it was read from (`None` in tests).
    #[allow(dead_code)]
    pub path: Option<PathBuf>,
    pub table: toml::Table,
}

impl ServerToml {
    pub fn section(&self, name: &str) -> Option<&toml::Table> {
        self.table.get(name).and_then(|v| v.as_table())
    }
}

const DEFAULT_SERVER_TOML: &str = r#"# OpenHL server configuration (docs/design/plugins.md). Every key is optional.
#
# [properties]: override any documented property (docs/properties/*.md), e.g.
#   combat.ko_secs = 8.0
# [properties.locked]: keys plugins may not override.
# [plugin.<id>]: enable/disable a plugin and grant the capabilities its plugin.toml requests.
# [permissions]: who may run admin-only plugin commands.

[properties]

[properties.locked]
keys = []

[permissions]
# Character names (case-insensitive) with every permission node. "admin": the admin account's character
# (console `/admin claim`, then `/resetpassword admin`).
admins = ["admin"]

# [permissions.grants]
# "SomeName" = ["pvp-rules.admin"]

[plugin.hello-world]
enabled = true
grant = "all-requested"

[plugin.openhl-schedules]
enabled = true
grant = "all-requested"

[plugin.openhl-pvp-rules]
enabled = true
grant = "all-requested"
"#;

/// Loads `server.toml` (writing the documented default the first time). Errors keep the server
/// from starting: a typo in the owner's config must not silently run defaults.
pub fn load_server_toml(path: &Path) -> Result<ServerToml, String> {
    if !path.exists() {
        if let Some(d) = path.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        std::fs::write(path, DEFAULT_SERVER_TOML).map_err(|e| format!("{}: {e}", path.display()))?;
        info!("config: wrote the default {}", path.display());
    }
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let table: toml::Table = toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    for k in stray_sections(&table) {
        // Logging is not up yet when the config loads.
        eprintln!("openhl-server: {} [{k}] is not read; properties go under [properties.{k}]", path.display());
    }
    Ok(ServerToml { path: Some(path.to_owned()), table })
}

/// Top-level keys of `server.toml` nothing reads (a `[exchange]` meant as `[properties.exchange]`).
fn stray_sections(table: &toml::Table) -> Vec<&str> {
    table.keys().map(String::as_str).filter(|k| !matches!(*k, "properties" | "plugin" | "permissions")).collect()
}

/// Applies `[properties]` (layer 2) and `[properties.locked]`. Returns the problems found.
pub fn apply_server_toml(cfg: &ServerToml) -> Vec<String> {
    let mut errs = vec![];
    let mut t = cfg.section("properties").cloned().unwrap_or_default();
    let locked = t.remove("locked");
    let json = match serde_json::to_value(&t) {
        Ok(j) => j,
        Err(e) => return vec![format!("[properties]: {e}")],
    };
    let mut flat = vec![];
    props::flatten("", &mut flat, &json);
    // rc157: a pricing profile (`economy.profile` / `OPENHL_ECON_PROFILE`) goes in under the file's own keys.
    let profile = match crate::economy::profile::layer_entries(&flat, std::env::var(crate::economy::profile::ENV).ok().as_deref()) {
        Ok(p) => p,
        Err(e) => return vec![format!("server.toml [properties] {e}")],
    };
    if !profile.is_empty() {
        // Logging is not up yet when the config loads.
        let name = crate::economy::profile::active(&flat, std::env::var(crate::economy::profile::ENV).ok().as_deref()).unwrap_or_default();
        eprintln!("openhl-server: economy profile {name:?}: {}", profile.iter().map(|(k, v)| format!("{k} = {v}")).collect::<Vec<_>>().join(", "));
    }
    with_layers(|l| {
        for (k, v) in &profile {
            if let Err(e) = l.set_toml(k, v) {
                errs.push(format!("economy profile {e}"));
            }
        }
        for (k, v) in &flat {
            if let Err(e) = l.set_toml(k, v) {
                errs.push(format!("server.toml [properties] {e}"));
            }
        }
        if let Some(keys) = locked.as_ref().and_then(|v| v.get("keys")).and_then(|v| v.as_array()) {
            for k in keys.iter().filter_map(|k| k.as_str()) {
                if props::decl(k).is_none() {
                    errs.push(format!("server.toml [properties.locked]: unknown property {k}"));
                }
                l.lock(k);
            }
        }
        // Who may sign in (`auth.*`: trusted ticket keys, the IP and ban checks) is the host's alone: plugins can't change it.
        for d in props::decls().into_iter().filter(|d| d.key.starts_with("auth.")) {
            l.lock(&d.key);
        }
        Ok(())
    })
    .ok();
    errs
}

/// Command-line shortcuts for properties (`--curfew`, `--lesson-secs`, `--save-interval`, ...),
/// written into the server.toml layer after the file: a flag wins over the file, and the
/// plugin / console layers still win over both.
pub fn apply_flags(flags: &[(&str, PropValue)]) -> Vec<String> {
    let mut errs = vec![];
    with_layers(|l| {
        for (k, v) in flags {
            if let Err(e) = l.set_toml(k, v) {
                errs.push(format!("command line {k}: {e}"));
            }
        }
        Ok(())
    })
    .ok();
    errs
}

/// `openhl-server props dump --out <dir> [--check]` (docs/design/plugins.md §12.5).
pub fn dump(args: &[String]) -> i32 {
    let mut out = PathBuf::from("docs/properties");
    let mut check = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--out" => out = it.next().map(PathBuf::from).unwrap_or(out),
            "--check" => check = true,
            other => {
                eprintln!("props dump: unknown argument {other}\nusage: openhl-server props dump [--out <dir>] [--check]");
                return 2;
            }
        }
    }
    register_all();
    let files = props::render_docs();
    let mut stale = vec![];
    for (name, text) in &files {
        let p = out.join(name);
        let have = std::fs::read_to_string(&p).unwrap_or_default().replace("\r\n", "\n");
        if have == *text {
            continue;
        }
        if check {
            stale.push(p.display().to_string());
        } else {
            if let Err(e) = std::fs::create_dir_all(&out).and_then(|_| std::fs::write(&p, text)) {
                eprintln!("props dump: {}: {e}", p.display());
                return 1;
            }
            println!("wrote {}", p.display());
        }
    }
    if check && !stale.is_empty() {
        eprintln!("props dump --check: stale (run `openhl-server props dump`):\n  {}", stale.join("\n  "));
        return 1;
    }
    println!("{} properties in {} namespaces{}", props::decls().len(), files.len() - 1, if check { ": docs up to date" } else { "" });
    0
}

/// Console lines for `/prop`, forwarded by main's console.
#[derive(Resource, Default)]
pub struct PropCommands(pub Vec<String>);

pub struct PropsPlugin;

impl Plugin for PropsPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<PropCommands>().add_systems(Update, (prop_commands, sync_clients));
        with_layers(|l| {
            l.finish_boot();
            Ok(())
        })
        .ok();
    }
}

fn prop_commands(mut cmds: ResMut<PropCommands>) {
    for line in std::mem::take(&mut cmds.0) {
        println!("{}", prop_command(&line));
    }
}

/// `/prop get <key> | set <key> <value> | reset <key> | list [prefix]`.
pub fn prop_command(line: &str) -> String {
    let w: Vec<&str> = line.split_whitespace().collect();
    let usage = "usage: /prop get <key> | /prop set <key> <value> | /prop reset <key> | /prop list [prefix]";
    match w.get(1).copied() {
        Some("get") => {
            let Some(k) = w.get(2) else { return usage.into() };
            let Some(d) = props::decl(k) else { return format!("unknown property {k}") };
            let src = with_layers(|l| Ok(l.effective(k).1)).map(|s| s.to_string()).unwrap_or_default();
            format!(
                "{k} = {} ({src}; default {}, {}{}, {:?}/{:?})\n  {}",
                props::get(k).map(|v| v.to_string()).unwrap_or_default(),
                d.default,
                d.ty,
                if d.meta.unit.is_empty() { String::new() } else { format!(" {}", d.meta.unit) },
                d.meta.scope,
                d.meta.reload,
                d.doc.replace('\n', " ")
            )
        }
        Some("set") => {
            let (Some(k), true) = (w.get(2), w.len() > 3) else { return usage.into() };
            let Some(d) = props::decl(k) else { return format!("unknown property {k}") };
            let raw = w[3..].join(" ");
            match PropValue::parse(d.ty, &raw).and_then(|v| with_layers(|l| l.set_console(k, &v))) {
                Ok(()) => format!("{k} = {}", props::get(k).map(|v| v.to_string()).unwrap_or_default()),
                Err(e) => e,
            }
        }
        Some("reset") => {
            let Some(k) = w.get(2) else { return usage.into() };
            match with_layers(|l| l.reset_console(k)) {
                Ok(()) => format!("{k} = {} (console override dropped)", props::get(k).map(|v| v.to_string()).unwrap_or_default()),
                Err(e) => e,
            }
        }
        Some("list") => {
            let pre = w.get(2).copied().unwrap_or("");
            let rows: Vec<String> = props::decls().into_iter().filter(|d| d.key.starts_with(pre)).map(|d| format!("  {} = {}", d.key, props::get(&d.key).map(|v| v.to_string()).unwrap_or_default())).collect();
            format!("{} properties{}:\n{}", rows.len(), if pre.is_empty() { String::new() } else { format!(" under {pre}") }, rows.join("\n"))
        }
        _ => usage.into(),
    }
}

/// The client-visible properties (`replicated` + `predicted`).
fn client_entries() -> Vec<(String, PropValue)> {
    props::decls().into_iter().filter(|d| d.meta.scope != Scope::Server).filter_map(|d| props::get(&d.key).map(|v| (d.key, v))).collect()
}

/// Full table to every new link; changed values to everyone when the registry's revision moves.
fn sync_clients(
    mut last_rev: Local<u64>,
    mut last: Local<Vec<(String, PropValue)>>,
    mut rev_no: Local<u32>,
    mut links: Query<(&mut MessageSender<PropertySync>, Ref<Connected>), With<ClientOf>>,
) {
    let rev = props::revision();
    if rev != *last_rev || last.is_empty() {
        *last_rev = rev;
        let now = client_entries();
        let changed: Vec<(String, PropValue)> = now.iter().filter(|e| !last.contains(e)).cloned().collect();
        if !changed.is_empty() && !last.is_empty() {
            *rev_no += 1;
            for (mut tx, _) in &mut links {
                tx.send::<ReliableChannel>(PropertySync { rev: *rev_no, full: false, entries: changed.clone() });
            }
        }
        *last = now;
    }
    for (mut tx, connected) in &mut links {
        if connected.is_added() {
            tx.send::<ReliableChannel>(PropertySync { rev: *rev_no, full: true, entries: last.clone() });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_server_toml_parses_and_applies() {
        let t: toml::Table = toml::from_str(DEFAULT_SERVER_TOML).unwrap();
        assert!(stray_sections(&t).is_empty());
        let typo: toml::Table = toml::from_str("[exchange]
median_min_trades = 5
[properties.exchange]
reference_hold = 2.0
").unwrap();
        assert_eq!(stray_sections(&typo), ["exchange"]);
        let cfg = ServerToml { path: None, table: t };
        register_all();
        assert!(apply_server_toml(&cfg).is_empty());
        assert!(cfg.section("plugin").unwrap().contains_key("openhl-pvp-rules"));
        // rc77 (live run s1b): the written file named no admins (`admins = []` overrides the code default), so a
        // new server's `admin` character could not moderate from chat.
        let admins = cfg.section("permissions").and_then(|p| p.get("admins")).and_then(|a| a.as_array()).cloned().unwrap_or_default();
        assert_eq!(admins, vec![toml::Value::String(crate::auth::names::ADMIN.to_owned())]);
    }

    #[test]
    fn prop_console() {
        register_all();
        assert!(prop_command("/prop get plugins.call_deadline_ms").starts_with("plugins.call_deadline_ms = "));
        assert!(prop_command("/prop get nope.nope").contains("unknown"));
        assert!(prop_command("/prop list plugins.").contains("plugins.call_deadline_ms"));
    }

    #[test]
    fn sync_system_initialises() {
        let mut world = World::new();
        let mut s = IntoSystem::into_system(sync_clients);
        s.initialize(&mut world);
        let mut p = IntoSystem::into_system(prop_commands);
        world.init_resource::<PropCommands>();
        p.initialize(&mut world);
    }
}
