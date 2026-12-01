//! `assets/music/rules.ron`: our game state → HL's Wwise states (see the file's
//! header). Resolution of names to ids happens once at load.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use anyhow::{Context, bail};
use serde::Deserialize;

use super::graph::{MusicGraph, States};

pub type StateMap = BTreeMap<String, String>;

#[derive(Deserialize, Debug, Clone, Default)]
pub struct AreaRule {
    pub area: String,
    #[serde(default)]
    pub region: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub map_region: Option<String>,
    #[serde(default)]
    pub states: StateMap,
}

#[derive(Deserialize, Debug, Clone)]
pub struct RulesFile {
    pub root: String,
    #[serde(default)]
    pub base: StateMap,
    #[serde(default)]
    pub areas: Vec<AreaRule>,
    #[serde(default)]
    pub time_of_day: BTreeMap<String, StateMap>,
    #[serde(default)]
    pub activities: BTreeMap<String, StateMap>,
    #[serde(default)]
    pub tags: BTreeMap<String, String>,
}

/// Where the player is, as the rules see it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AreaInput {
    /// world.json region key (or --level key).
    pub region: Option<String>,
    pub kind: Option<String>,
    pub map_region: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activity {
    Explore,
    Combat,
    Flying,
    Mounted,
    Stealth,
    Menu,
}

impl Activity {
    pub const ALL: [Activity; 6] = [Activity::Explore, Activity::Combat, Activity::Flying, Activity::Mounted, Activity::Stealth, Activity::Menu];

    pub fn name(self) -> &'static str {
        match self {
            Activity::Explore => "explore",
            Activity::Combat => "combat",
            Activity::Flying => "flying",
            Activity::Mounted => "mounted",
            Activity::Stealth => "stealth",
            Activity::Menu => "menu",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.name().eq_ignore_ascii_case(s))
    }
}

pub struct Rules {
    pub file: RulesFile,
    pub path: PathBuf,
    pub root: u32,
}

/// Where rules.ron is looked for, in order (like assets/animsets).
pub fn search_paths() -> Vec<PathBuf> {
    let mut v = vec![];
    if let Some(p) = std::env::var_os("OPENHL_MUSIC_RULES") {
        v.push(PathBuf::from(p));
    }
    v.push(PathBuf::from("assets").join("music").join("rules.ron"));
    if let Some(d) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) {
        v.push(d.join("assets").join("music").join("rules.ron"));
    }
    v.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("assets").join("music").join("rules.ron"));
    v
}

impl Rules {
    pub fn load(path: Option<&Path>) -> anyhow::Result<Self> {
        let path = match path {
            Some(p) => p.to_path_buf(),
            None => match search_paths().into_iter().find(|p| p.is_file()) {
                Some(p) => p,
                None => bail!("assets/music/rules.ron not found (searched {:?})", search_paths()),
            },
        };
        let text = std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        let file: RulesFile = ron::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        let root = MusicGraph::resolve_id(&file.root);
        Ok(Self { file, path, root })
    }

    fn apply(out: &mut States, map: &StateMap) {
        for (g, v) in map {
            out.insert(MusicGraph::resolve_id(g), MusicGraph::resolve_id(v));
        }
    }

    pub fn area_rule(&self, a: &AreaInput) -> Option<&AreaRule> {
        self.file.areas.iter().find(|r| {
            let field = |pat: &Option<String>, val: &Option<String>| match pat {
                None => true,
                Some(p) => val.as_deref().is_some_and(|v| glob(p, v)),
            };
            field(&r.region, &a.region) && field(&r.kind, &a.kind) && field(&r.map_region, &a.map_region)
        })
    }

    /// Wwise states for (area, time of day, activity).
    pub fn states(&self, area: &AreaInput, night: bool, activity: Activity) -> (States, Option<String>) {
        let mut s = States::new();
        Self::apply(&mut s, &self.file.base);
        let rule = self.area_rule(area);
        if let Some(r) = rule {
            Self::apply(&mut s, &r.states);
        }
        if let Some(m) = self.file.time_of_day.get(if night { "night" } else { "day" }) {
            Self::apply(&mut s, m);
        }
        if let Some(m) = self.file.activities.get(activity.name()) {
            Self::apply(&mut s, m);
        }
        (s, rule.map(|r| r.area.clone()))
    }

    pub fn tag(&self, id: u32) -> Option<&str> {
        self.file.tags.get(&id.to_string()).map(String::as_str)
    }

    /// Rewrites only the `tags: { ... }` block of rules.ron (keeps every comment elsewhere).
    pub fn write_tag(&mut self, id: u32, text: Option<&str>) -> anyhow::Result<()> {
        match text {
            Some(t) => {
                self.file.tags.insert(id.to_string(), t.to_owned());
            }
            None => {
                self.file.tags.remove(&id.to_string());
            }
        }
        let src = std::fs::read_to_string(&self.path)?;
        let start = src.find("tags:").context("rules.ron has no `tags:` block")?;
        let open = start + src[start..].find('{').context("tags block has no `{`")?;
        let mut depth = 0;
        let mut close = None;
        let mut in_str = false;
        let mut prev = ' ';
        for (i, c) in src[open..].char_indices() {
            match c {
                '"' if prev != '\\' => in_str = !in_str,
                '{' if !in_str => depth += 1,
                '}' if !in_str => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(open + i);
                        break;
                    }
                }
                _ => {}
            }
            prev = c;
        }
        let close = close.context("unterminated tags block")?;
        let mut block = String::from("{\n");
        let mut entries: Vec<_> = self.file.tags.iter().collect();
        entries.sort_by_key(|(k, _)| k.parse::<u64>().unwrap_or(u64::MAX));
        for (k, v) in entries {
            block.push_str(&format!("        {k:?}: {v:?},\n"));
        }
        block.push_str("    }");
        let out = format!("{}{}{}", &src[..open], block, &src[close + 1..]);
        // Validate before writing.
        ron::from_str::<RulesFile>(&out).context("rewritten rules.ron does not parse")?;
        std::fs::write(&self.path, out)?;
        Ok(())
    }
}

/// `*` wildcard glob, case-insensitive.
pub fn glob(pat: &str, s: &str) -> bool {
    let (p, s) = (pat.to_ascii_lowercase(), s.to_ascii_lowercase());
    let parts: Vec<&str> = p.split('*').collect();
    if parts.len() == 1 {
        return p == s;
    }
    let mut rest = s.as_str();
    for (i, part) in parts.iter().enumerate() {
        if part.is_empty() {
            continue;
        }
        if i == 0 {
            if !rest.starts_with(part) {
                return false;
            }
            rest = &rest[part.len()..];
        } else if i == parts.len() - 1 {
            return rest.ends_with(part);
        } else {
            match rest.find(part) {
                Some(k) => rest = &rest[k + part.len()..],
                None => return false,
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs() {
        assert!(glob("hw_*", "hw_greathall"));
        assert!(glob("*hogsmeade*", "hm_Hogsmeade_02"));
        assert!(glob("hw_gryffindortower*", "hw_gryffindortower_master"));
        assert!(!glob("hw_grounds", "hw_groundsx"));
        assert!(glob("courtyard", "Courtyard"));
    }

    #[test]
    fn ids() {
        assert_eq!(super::super::graph::wwise_id("None"), super::super::graph::NONE_STATE);
        assert_eq!(MusicGraph::resolve_id("#269109809"), 269109809);
        assert_eq!(MusicGraph::resolve_id("Location"), 1176052424);
    }

    #[test]
    fn repo_rules_parse() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/music/rules.ron");
        let r = Rules::load(Some(&path)).unwrap();
        assert_eq!(r.root, 269109809);
        let castle = AreaInput { region: Some("hw_greathall".into()), kind: Some("castle_wing".into()), map_region: None };
        let (s, area) = r.states(&castle, false, Activity::Explore);
        assert_eq!(area.as_deref(), Some("castle"));
        assert_eq!(s.get(&MusicGraph::resolve_id("Location_General")), Some(&MusicGraph::resolve_id("Hogwarts")));
    }
}
