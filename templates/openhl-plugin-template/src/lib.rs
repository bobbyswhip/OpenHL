// SPDX-License-Identifier: MIT OR Apache-2.0
//! {{plugin_name}}: an OpenHL server plugin (docs/plugins/QUICKSTART.md).

use openhl_plugin_sdk::prelude::*;
use serde::Deserialize;

#[derive(Deserialize, Default)]
#[serde(default)]
struct Config {
    greeting: String,
}

#[derive(Default)]
struct MyPlugin {
    cfg: Config,
}

impl Plugin for MyPlugin {
    fn on_load(&mut self) -> Result<(), String> {
        self.cfg = config::<Config>()?;
        Ok(())
    }

    fn on_enable(&mut self) -> Result<(), String> {
        subscribe(EventKind::PlayerJoin, Priority::Normal, false, None);
        command("{{project-name}}", "/{{project-name}}", "Say hello", None)?;
        Ok(())
    }

    fn on_event(&mut self, ev: &Event, _cancelled: bool) -> Outcome {
        if let Event::PlayerJoin(j) = ev {
            let _ = host::toast(&Target::Player(j.player), &lit(self.cfg.greeting.replace("{name}", &j.name)));
        }
        Outcome::Pass
    }

    fn on_command(&mut self, _sender: Option<u64>, _name: &str, _args: &[String]) -> Result<String, String> {
        Ok("Hello!".into())
    }
}

export_plugin!(MyPlugin);
