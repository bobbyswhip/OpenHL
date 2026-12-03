// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 OpenHL contributors
//! `plugin.toml` (docs/design/plugins.md §8.1), discovery and load order (§8.2).

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use serde::Deserialize;

/// The WIT API version this host implements (`openhl:plugin@0.1.x`).
pub const API_MAJOR: u32 = 0;
pub const API_MINOR: u32 = 1;

#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub plugin: PluginSection,
    #[serde(default)]
    pub dependencies: BTreeMap<String, String>,
    #[serde(default, rename = "soft-dependencies")]
    pub soft_dependencies: BTreeMap<String, String>,
    #[serde(default, rename = "load-before")]
    pub load_before: LoadBefore,
    #[serde(default)]
    pub provides: Provides,
    #[serde(default)]
    pub permissions: Permissions,
    #[serde(default)]
    pub limits: Limits,
    #[serde(default)]
    pub commands: Vec<CommandDecl>,
    #[serde(default, rename = "permission-nodes")]
    pub permission_nodes: Vec<PermissionNode>,
}

#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct PluginSection {
    pub id: String,
    pub name: String,
    pub version: String,
    /// `"MAJOR.MINOR"` of the WIT API it was built against.
    pub api: String,
    #[serde(default)]
    pub authors: Vec<String>,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_entry")]
    pub entry: String,
    #[serde(default)]
    pub website: Option<String>,
}

fn default_entry() -> String {
    "plugin.wasm".into()
}

#[derive(Deserialize, Clone, Debug, Default)]
#[serde(deny_unknown_fields)]
pub struct LoadBefore {
    #[serde(default)]
    pub ids: Vec<String>,
}

#[derive(Deserialize, Clone, Debug, Default)]
#[serde(deny_unknown_fields)]
pub struct Provides {
    #[serde(default)]
    pub services: Vec<String>,
}

#[derive(Deserialize, Clone, Debug, Default)]
#[serde(deny_unknown_fields)]
pub struct Permissions {
    #[serde(default)]
    pub capabilities: Vec<String>,
}

#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    #[serde(default = "default_memory_mb")]
    pub memory_mb: u32,
    #[serde(default = "default_tick_budget_us")]
    pub tick_budget_us: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { memory_mb: default_memory_mb(), tick_budget_us: default_tick_budget_us() }
    }
}

fn default_memory_mb() -> u32 {
    64
}
fn default_tick_budget_us() -> u32 {
    300
}

#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct CommandDecl {
    pub name: String,
    #[serde(default)]
    pub usage: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub permission: Option<String>,
}

#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct PermissionNode {
    pub node: String,
    #[serde(default = "default_node_default")]
    pub default: String,
    #[serde(default)]
    pub description: String,
}

fn default_node_default() -> String {
    "admin".into()
}

/// Every capability the host knows (docs/design/plugins.md §8.3). `properties.write:<glob>` is
/// matched by prefix.
pub const CAPABILITIES: &[&str] = &[
    "entity.health",
    "entity.effects",
    "entity.spawn",
    "entity.manage-any",
    "player.kick",
    "player.teleport",
    "player.wallet",
    "inventory.give",
    "inventory.take",
    "economy.gold",
    "progression.xp",
    "progression.house-points",
    "progression.spells",
    "npc.control",
    "world.time",
    "world.weather",
    "world.objects",
    "zones.define",
    "content.items",
    "content.spells",
    "content.recipes",
    "content.vendors",
    "storage.kv",
    "storage.sql",
    "gamedb.read",
    "ui.send",
    "ui.broadcast",
    "chat.send",
    "commands.register",
    "permissions.manage",
    "services.provide",
    "packs.audio",
    "packs.props",
];

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 48 && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') && !id.starts_with('-')
}

impl Manifest {
    pub fn parse(text: &str) -> Result<Manifest, String> {
        let m: Manifest = toml::from_str(text).map_err(|e| e.to_string())?;
        m.validate()?;
        Ok(m)
    }

    pub fn id(&self) -> &str {
        &self.plugin.id
    }

    fn validate(&self) -> Result<(), String> {
        if !valid_id(&self.plugin.id) {
            return Err(format!("plugin.id {:?}: lower-case letters, digits and '-' only (max 48)", self.plugin.id));
        }
        let (maj, min) = parse_api(&self.plugin.api).ok_or_else(|| format!("plugin.api {:?}: \"MAJOR.MINOR\"", self.plugin.api))?;
        // Pre-1.0: the current and the previous minor (§19.2).
        if maj != API_MAJOR || min > API_MINOR || (API_MAJOR == 0 && min + 1 < API_MINOR) {
            return Err(format!("built for API {}.{}; this server implements {API_MAJOR}.{API_MINOR}", maj, min));
        }
        parse_version(&self.plugin.version).ok_or_else(|| format!("plugin.version {:?}: semver", self.plugin.version))?;
        for c in &self.permissions.capabilities {
            if !(CAPABILITIES.contains(&c.as_str()) || c.starts_with("properties.write:")) {
                return Err(format!("unknown capability {c:?}"));
            }
        }
        if self.plugin.entry.contains("..") || Path::new(&self.plugin.entry).is_absolute() {
            return Err("plugin.entry must be a file inside the plugin folder".into());
        }
        Ok(())
    }

    /// The capabilities requested but not in `granted` (`all-requested` grants everything).
    pub fn missing_grants(&self, granted: &Grant) -> Vec<String> {
        match granted {
            Grant::AllRequested => vec![],
            Grant::List(g) => self.permissions.capabilities.iter().filter(|c| !g.contains(*c)).cloned().collect(),
        }
    }
}

/// What the server owner granted a plugin in `server.toml`.
#[derive(Clone, Debug)]
pub enum Grant {
    AllRequested,
    List(BTreeSet<String>),
}

impl Grant {
    pub fn allows(&self, requested: &[String], cap: &str) -> bool {
        let has = |c: &String| c == cap || (c.ends_with('*') && cap.starts_with(c.trim_end_matches('*'))) || prop_glob(c, cap);
        let req = requested.iter().any(has);
        match self {
            Grant::AllRequested => req,
            Grant::List(g) => req && g.iter().any(has),
        }
    }
}

/// `properties.write:combat.*` covers `properties.write:combat.ko_secs`.
fn prop_glob(pattern: &str, cap: &str) -> bool {
    match (pattern.strip_prefix("properties.write:"), cap.strip_prefix("properties.write:")) {
        (Some(p), Some(k)) => p == "*" || p == k || (p.ends_with(".*") && k.starts_with(&p[..p.len() - 1])),
        _ => false,
    }
}

fn parse_api(s: &str) -> Option<(u32, u32)> {
    let (a, b) = s.trim().split_once('.')?;
    Some((a.parse().ok()?, b.parse().ok()?))
}

/// `MAJOR.MINOR.PATCH` (pre-release/build suffixes ignored).
pub fn parse_version(s: &str) -> Option<(u64, u64, u64)> {
    let core = s.trim().split(['-', '+']).next()?;
    let mut it = core.split('.');
    let v = (it.next()?.parse().ok()?, it.next()?.parse().ok()?, it.next()?.parse().ok()?);
    it.next().is_none().then_some(v)
}

/// Does `version` satisfy `req` (`^x.y`, `~x.y.z`, `=x.y.z`, `*`, or a bare `x.y` = caret)?
pub fn version_matches(req: &str, version: &str) -> bool {
    let Some(v) = parse_version(version) else { return false };
    let req = req.trim();
    if req == "*" || req.is_empty() {
        return true;
    }
    let (op, rest) = match req.chars().next() {
        Some(c @ ('^' | '~' | '=')) => (c, &req[1..]),
        _ => ('^', req),
    };
    let parts: Vec<u64> = rest.trim().split('.').filter_map(|p| p.parse().ok()).collect();
    let r = (parts.first().copied().unwrap_or(0), parts.get(1).copied().unwrap_or(0), parts.get(2).copied().unwrap_or(0));
    match op {
        '=' => v == r,
        '~' => v.0 == r.0 && v.1 == r.1 && v >= r,
        _ => {
            if v < r {
                return false;
            }
            if r.0 > 0 {
                v.0 == r.0
            } else if r.1 > 0 || parts.len() >= 2 {
                v.0 == 0 && v.1 == r.1
            } else {
                v.0 == 0
            }
        }
    }
}

/// A plugin folder found under `plugins/`.
#[derive(Clone, Debug)]
pub struct Found {
    /// The installed plugin (`plugin.toml`, the wasm, `config.default.toml`): read only.
    pub dir: PathBuf,
    pub manifest: Manifest,
    /// Where this host keeps the plugin's own state (`config.toml`, `data/`): writable. The
    /// same as `dir` unless the server moves it ([`Found::with_state_root`]).
    pub state_dir: PathBuf,
}

impl Found {
    pub fn new(dir: PathBuf, manifest: Manifest) -> Found {
        Found { state_dir: dir.clone(), dir, manifest }
    }

    /// Keeps this plugin's state under `<root>/<id>/` instead of its install folder.
    pub fn with_state_root(mut self, root: &Path) -> Found {
        self.state_dir = root.join(self.manifest.id());
        self
    }
}

/// Scans `plugins/*/plugin.toml`. Returns the good ones and (folder, error) for the rest.
pub fn discover(plugins_dir: &Path) -> (Vec<Found>, Vec<(PathBuf, String)>) {
    let (mut ok, mut bad) = (vec![], vec![]);
    let Ok(rd) = std::fs::read_dir(plugins_dir) else { return (ok, bad) };
    let mut dirs: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.is_dir() && p.join("plugin.toml").is_file()).collect();
    dirs.sort();
    let mut seen = BTreeSet::new();
    for dir in dirs {
        match std::fs::read_to_string(dir.join("plugin.toml")).map_err(|e| e.to_string()).and_then(|t| Manifest::parse(&t)) {
            Ok(m) if !seen.insert(m.plugin.id.clone()) => bad.push((dir, format!("duplicate plugin id {}", m.plugin.id))),
            Ok(m) => ok.push(Found::new(dir, m)),
            Err(e) => bad.push((dir, e)),
        }
    }
    (ok, bad)
}

/// Topological load order (§8.2): hard dependencies must exist with a matching version (else that
/// plugin and its dependants are refused); soft dependencies and `load-before` only order. Cycles
/// refuse every plugin in them. Ties break by id. Returns (ordered ids, refused id → reason).
pub fn load_order(found: &[Found]) -> (Vec<String>, BTreeMap<String, String>) {
    let by_id: BTreeMap<&str, &Manifest> = found.iter().map(|f| (f.manifest.id(), &f.manifest)).collect();
    let mut refused: BTreeMap<String, String> = BTreeMap::new();
    // Missing / mismatched hard deps, transitively.
    loop {
        let mut changed = false;
        for (id, m) in &by_id {
            if refused.contains_key(*id) {
                continue;
            }
            for (dep, req) in &m.dependencies {
                let why = match by_id.get(dep.as_str()) {
                    None => Some(format!("needs {dep} {req}, which isn't installed")),
                    Some(d) if !version_matches(req, &d.plugin.version) => Some(format!("needs {dep} {req}, found {}", d.plugin.version)),
                    Some(_) if refused.contains_key(dep) => Some(format!("needs {dep}, which was refused")),
                    _ => None,
                };
                if let Some(why) = why {
                    refused.insert(id.to_string(), why);
                    changed = true;
                    break;
                }
            }
        }
        if !changed {
            break;
        }
    }
    // Edges a → b: a loads before b.
    let live: BTreeSet<&str> = by_id.keys().copied().filter(|id| !refused.contains_key(*id)).collect();
    let mut before: BTreeMap<&str, BTreeSet<&str>> = live.iter().map(|id| (*id, BTreeSet::new())).collect();
    for id in &live {
        let m = by_id[id];
        for dep in m.dependencies.keys().chain(m.soft_dependencies.keys()) {
            if live.contains(dep.as_str()) {
                before.get_mut(dep.as_str()).map(|s| s.insert(*id));
            }
        }
        for later in &m.load_before.ids {
            if live.contains(later.as_str()) {
                before.get_mut(id).map(|s| s.insert(later.as_str()));
            }
        }
    }
    let mut indeg: BTreeMap<&str, usize> = live.iter().map(|id| (*id, 0)).collect();
    for outs in before.values() {
        for o in outs {
            *indeg.get_mut(o).unwrap_or(&mut 0) += 1;
        }
    }
    let mut ready: BTreeSet<&str> = indeg.iter().filter(|(_, n)| **n == 0).map(|(id, _)| *id).collect();
    let mut order = vec![];
    while let Some(id) = ready.pop_first() {
        order.push(id.to_owned());
        for o in &before[id] {
            let n = indeg.get_mut(o).expect("node");
            *n -= 1;
            if *n == 0 {
                ready.insert(o);
            }
        }
    }
    for id in live {
        if !order.iter().any(|o| o == id) {
            refused.insert(id.to_owned(), "dependency cycle".into());
        }
    }
    (order, refused)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// State (config.toml, data/) moves out of the install folder; the manifest and wasm stay.
    #[test]
    fn state_root_moves_state_only() {
        let f = m("alpha", "").with_state_root(Path::new("home/server/plugins"));
        assert_eq!(f.dir, PathBuf::from("alpha"));
        assert_eq!(f.state_dir, PathBuf::from("home/server/plugins").join("alpha"));
        assert_eq!(m("beta", "").state_dir, PathBuf::from("beta"));
    }

    fn m(id: &str, extra: &str) -> Found {
        let t = format!("[plugin]\nid = \"{id}\"\nname = \"{id}\"\nversion = \"0.1.0\"\napi = \"0.1\"\n{extra}");
        Found::new(PathBuf::from(id), Manifest::parse(&t).unwrap())
    }

    #[test]
    fn manifest_validation() {
        assert!(Manifest::parse("[plugin]\nid = \"Bad Id\"\nname = \"x\"\nversion = \"0.1.0\"\napi = \"0.1\"").is_err());
        assert!(Manifest::parse("[plugin]\nid = \"x\"\nname = \"x\"\nversion = \"0.1.0\"\napi = \"9.0\"").is_err());
        assert!(Manifest::parse("[plugin]\nid = \"x\"\nname = \"x\"\nversion = \"0.1.0\"\napi = \"0.1\"\n[permissions]\ncapabilities = [\"root\"]").is_err());
        assert!(Manifest::parse("[plugin]\nid = \"x\"\nname = \"x\"\nversion = \"0.1.0\"\napi = \"0.1\"\nentry = \"../evil.wasm\"").is_err());
        let ok = Manifest::parse("[plugin]\nid = \"x\"\nname = \"x\"\nversion = \"0.1.0\"\napi = \"0.1\"\n[permissions]\ncapabilities = [\"ui.send\", \"properties.write:pvp.*\"]").unwrap();
        let g = Grant::List(["ui.send".to_owned()].into());
        assert_eq!(ok.missing_grants(&g), vec!["properties.write:pvp.*".to_owned()]);
        assert!(Grant::AllRequested.allows(&ok.permissions.capabilities, "properties.write:pvp.default"));
        assert!(!Grant::AllRequested.allows(&ok.permissions.capabilities, "properties.write:combat.ko_secs"));
        assert!(!g.allows(&ok.permissions.capabilities, "properties.write:pvp.default"));
    }

    #[test]
    fn versions() {
        assert!(version_matches("^0.1", "0.1.7"));
        assert!(!version_matches("^0.1", "0.2.0"));
        assert!(version_matches("^1.2", "1.9.0"));
        assert!(!version_matches("^1.2", "2.0.0"));
        assert!(version_matches("~0.1.2", "0.1.5"));
        assert!(!version_matches("=0.1.2", "0.1.3"));
        assert!(version_matches("*", "5.0.0"));
    }

    #[test]
    fn order_and_refusals() {
        let f = vec![
            m("c", "[dependencies]\nb = \"^0.1\""),
            m("b", "[soft-dependencies]\na = \"^0.1\""),
            m("a", ""),
            m("z", "[load-before]\nids = [\"a\"]"),
            m("needs-missing", "[dependencies]\nghost = \"^1\""),
            m("chain", "[dependencies]\nneeds-missing = \"^0.1\""),
            m("x", "[dependencies]\ny = \"*\""),
            m("y", "[dependencies]\nx = \"*\""),
        ];
        let (order, refused) = load_order(&f);
        assert_eq!(order, vec!["z", "a", "b", "c"]);
        assert!(refused["needs-missing"].contains("isn't installed"));
        assert!(refused["chain"].contains("refused"));
        assert_eq!(refused["x"], "dependency cycle");
        assert_eq!(refused["y"], "dependency cycle");
    }
}
