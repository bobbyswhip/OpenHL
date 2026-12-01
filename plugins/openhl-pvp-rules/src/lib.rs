// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 OpenHL contributors
//! PvP rules & sanctuaries (docs/design/plugins.md §18.4), the first-party sample plugin.
//!
//! PvP is unrestricted by default. With `safezones_enabled = true` the configured sanctuaries
//! become host zones flagged `pvp=deny` (enforced natively by the server's combat gate, so no
//! plugin call per spell), with HL's zone banner on entry and a hint plate the first time.
//! Admins add / remove sphere sanctuaries at runtime with `/safezone` (kept in plugin storage).
//! Uses only the public API: zones, events, commands, permissions, storage, UI, game DB.

use openhl_plugin_sdk::prelude::*;
use serde::Deserialize;

#[derive(Deserialize, Default)]
#[serde(default)]
struct Config {
    safezones_enabled: bool,
    banner: bool,
    hint: bool,
    floo_radius_m: Option<f32>,
    safezone: Vec<SafezoneCfg>,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
struct SafezoneCfg {
    id: String,
    name: String,
    regions: Vec<String>,
    locations: Vec<String>,
    center: Option<[f32; 3]>,
    radius: Option<f32>,
}

/// What `/pvp` says outside sanctuaries: the server's own combat rule (`combat.pvp_consent`, which a
/// plugin can't read: both modes are named).
const PVP_RULE: &str = "PvP is unrestricted in the open world unless this server runs consent mode (combat.pvp_consent), where both players open duelling with P first. Dungeons are always Contested.";

/// Runtime sanctuaries (`/safezone add`), stored as `id|name|x|y|z|r` lines.
const KV_KEY: &str = "runtime-safezones";

#[derive(Default)]
struct PvpRules {
    cfg: Config,
    /// Zone ids this plugin defined (to list / remove).
    zones: Vec<(String, String)>,
    runtime: Vec<(String, String, Vec3, f32)>,
}

fn zone(id: &str, name: &str, shape: host::Shape, banner: bool) -> host::Zone {
    host::Zone { id: id.into(), name: name.into(), shape, priority: 0, flags: vec![("pvp".into(), "deny".into())], banner }
}

impl PvpRules {
    fn define(&mut self, z: host::Zone) {
        let (id, name) = (z.id.clone(), z.name.clone());
        match host::define_zone(&z) {
            Ok(()) => self.zones.push((id, name)),
            Err(e) => warn(&format!("safezone {id}: {e:?}")),
        }
    }

    fn load_runtime(&mut self) {
        let Some(bytes) = host::kv_get(KV_KEY) else { return };
        let text = String::from_utf8_lossy(&bytes).into_owned();
        self.runtime = text
            .lines()
            .filter_map(|l| {
                let f: Vec<&str> = l.split('|').collect();
                let n = |i: usize| f.get(i).and_then(|v| v.parse::<f32>().ok());
                Some((f.first()?.to_string(), f.get(1)?.to_string(), Vec3 { x: n(2)?, y: n(3)?, z: n(4)? }, n(5)?))
            })
            .collect();
    }

    fn save_runtime(&self) {
        let text: String = self.runtime.iter().map(|(id, name, c, r)| format!("{id}|{name}|{}|{}|{}|{r}\n", c.x, c.y, c.z)).collect();
        if let Err(e) = host::kv_set(KV_KEY, text.as_bytes()) {
            warn(&format!("saving sanctuaries: {e:?}"));
        }
    }

    fn define_all(&mut self) {
        let banner = self.cfg.banner;
        for s in self.cfg.safezone.clone() {
            let name = if s.name.is_empty() { "Sanctuary".to_owned() } else { s.name.clone() };
            for (i, r) in s.regions.iter().enumerate() {
                self.define(zone(&format!("{}#r{i}", s.id), &name, host::Shape::Region(r.clone()), banner));
            }
            let radius = s.radius.unwrap_or(15.0);
            for (i, l) in s.locations.iter().enumerate() {
                match host::hl_location(l) {
                    Some(loc) => self.define(zone(&format!("{}#l{i}", s.id), &name, host::Shape::Sphere((loc.pos, radius)), banner)),
                    None => warn(&format!("safezone {}: no HL location {l}", s.id)),
                }
            }
            if let Some(c) = s.center {
                self.define(zone(&s.id, &name, host::Shape::Sphere((Vec3 { x: c[0], y: c[1], z: c[2] }, radius)), banner));
            }
        }
        if let Some(r) = self.cfg.floo_radius_m.filter(|r| *r > 0.0) {
            // Every Overland Floo Flame shown on the map (HL `FastTravelLocations`).
            match host::gamedb_query("SELECT Name, LocationX, LocationY, LocationZ FROM FastTravelLocations WHERE WorldName = 'Overland' AND ShowOnMap != 0", &[]) {
                Ok(rows) => {
                    for row in rows.rows {
                        let f = |i: usize| match row.get(i) {
                            Some(PropValue::F(x)) => *x as f32,
                            Some(PropValue::I(x)) => *x as f32,
                            _ => f32::NAN,
                        };
                        let name = match row.first() {
                            Some(PropValue::S(s)) => s.clone(),
                            _ => continue,
                        };
                        let c = host::ue_to_world(Vec3 { x: f(1), y: f(2), z: f(3) });
                        if c.x.is_finite() {
                            self.define(zone(&format!("floo#{name}"), "Floo Flame", host::Shape::Sphere((c, r)), false));
                        }
                    }
                }
                Err(e) => warn(&format!("floo sanctuaries: {e:?}")),
            }
        }
        for (id, name, c, r) in self.runtime.clone() {
            self.define(zone(&id, &name, host::Shape::Sphere((c, r)), banner));
        }
        info(&format!("{} sanctuary zone(s) defined (pvp=deny)", self.zones.len()));
    }
}

impl Plugin for PvpRules {
    fn on_load(&mut self) -> Result<(), String> {
        self.cfg = config::<Config>()?;
        Ok(())
    }

    fn on_enable(&mut self) -> Result<(), String> {
        command("pvp", "/pvp [status|where]", "Whether PvP is on where you stand", None)?;
        command("safezone", "/safezone list | add <id> <radius-m> [name...] | remove <id>", "Manage sanctuaries", Some("pvp-rules.admin"))?;
        self.load_runtime();
        if self.cfg.safezones_enabled {
            self.define_all();
            if self.cfg.hint {
                subscribe(EventKind::PlayerZoneEnter, Priority::Monitor, false, None);
            }
        } else {
            info("PvP unrestricted (safezones_enabled = false)");
        }
        Ok(())
    }

    fn on_event(&mut self, ev: &Event, _cancelled: bool) -> Outcome {
        if let Event::PlayerZoneEnter(z) = ev
            && self.zones.iter().any(|(id, _)| *id == z.zone)
        {
            let _ = host::hint(z.player, "pvp-sanctuary", &lit("Sanctuary"), &lit("You're in a sanctuary: duelling other players is not possible here."));
        }
        Outcome::Pass
    }

    fn on_command(&mut self, sender: Option<u64>, name: &str, args: &[String]) -> Result<String, String> {
        let me = sender.and_then(host::player);
        match (name, args.first().map(String::as_str)) {
            ("pvp", Some("where")) => {
                let p = me.ok_or("players only")?;
                Ok(format!("region {} at ({:.1}, {:.1}, {:.1})", p.region.unwrap_or_else(|| "-".into()), p.pos.x, p.pos.y, p.pos.z))
            }
            ("pvp", _) => {
                if !self.cfg.safezones_enabled && self.runtime.is_empty() {
                    return Ok(PVP_RULE.into());
                }
                let Some(p) = me else { return Ok(format!("{} sanctuary zone(s) defined", self.zones.len())) };
                let here: Vec<String> = host::zones_at(p.pos).into_iter().filter(|z| self.zones.iter().any(|(id, _)| id == z)).collect();
                Ok(if here.is_empty() { format!("No sanctuary here. {PVP_RULE}") } else { format!("Sanctuary ({}): PvP is off here.", here.join(", ")) })
            }
            ("safezone", Some("list")) => Ok(if self.zones.is_empty() { "no sanctuaries".into() } else { self.zones.iter().map(|(id, n)| format!("{id} — {n}")).collect::<Vec<_>>().join("\n") }),
            ("safezone", Some("add")) => {
                let p = me.ok_or("stand where the sanctuary should be (players only)")?;
                let id = args.get(1).ok_or("usage: /safezone add <id> <radius-m> [name...]")?.clone();
                let r: f32 = args.get(2).and_then(|r| r.parse().ok()).filter(|r: &f32| *r > 0.0 && *r < 5000.0).ok_or("radius: a number of metres")?;
                let name = if args.len() > 3 { args[3..].join(" ") } else { "Sanctuary".into() };
                if id.contains('|') || name.contains('|') {
                    return Err("no '|' in ids or names".into());
                }
                self.runtime.retain(|z| z.0 != id);
                self.runtime.push((id.clone(), name.clone(), p.pos, r));
                self.save_runtime();
                if self.cfg.safezones_enabled {
                    self.zones.retain(|z| z.0 != id);
                    self.define(zone(&id, &name, host::Shape::Sphere((p.pos, r)), self.cfg.banner));
                    Ok(format!("sanctuary {id} ({r} m) added here"))
                } else {
                    Ok(format!("sanctuary {id} saved; it applies once safezones_enabled = true in the plugin's config.toml"))
                }
            }
            ("safezone", Some("remove")) => {
                let id = args.get(1).ok_or("usage: /safezone remove <id>")?;
                let before = self.runtime.len();
                self.runtime.retain(|z| z.0 != *id);
                if before == self.runtime.len() {
                    return Err(format!("no runtime sanctuary {id} (config ones are edited in config.toml)"));
                }
                self.save_runtime();
                host::remove_zone(id);
                self.zones.retain(|z| z.0 != *id);
                Ok(format!("sanctuary {id} removed"))
            }
            _ => Err("usage: /pvp [status|where] | /safezone list | add <id> <radius-m> [name...] | remove <id>".into()),
        }
    }
}

export_plugin!(PvpRules);
