// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 OpenHL contributors
//! The smallest useful plugin: a config value, a command, an event and a toast
//! (docs/design/plugins.md §19.4).

use openhl_plugin_sdk::prelude::*;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(default)]
struct Config {
    /// What new arrivals are told.
    greeting: String,
}

impl Default for Config {
    fn default() -> Self {
        Config { greeting: "Welcome to the server, {name}!".into() }
    }
}

#[derive(Default)]
struct Hello {
    cfg: Option<Config>,
}

impl Plugin for Hello {
    fn on_load(&mut self) -> Result<(), String> {
        self.cfg = Some(config::<Config>()?);
        Ok(())
    }

    fn on_enable(&mut self) -> Result<(), String> {
        subscribe(EventKind::PlayerJoin, Priority::Normal, false, None);
        command("hello", "/hello [name]", "Say hello", None)?;
        info("hello-world enabled");
        Ok(())
    }

    fn on_event(&mut self, ev: &Event, _cancelled: bool) -> Outcome {
        if let Event::PlayerJoin(j) = ev {
            let text = self.cfg.as_ref().map_or_else(Default::default, |c| c.greeting.replace("{name}", &j.name));
            let _ = host::toast(&Target::Player(j.player), &lit(text));
        }
        Outcome::Pass
    }

    fn on_command(&mut self, sender: Option<u64>, _name: &str, args: &[String]) -> Result<String, String> {
        let who = match (args.first(), sender.and_then(host::player)) {
            (Some(n), _) => n.clone(),
            (None, Some(p)) => p.name,
            (None, None) => "console".into(),
        };
        Ok(format!("Hello, {who}!"))
    }
}

export_plugin!(Hello);
