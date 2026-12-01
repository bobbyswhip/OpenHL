// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 OpenHL contributors
//! The content-pack sample: `/packdemo` rings the pack's `bell` sound where the player stands and
//! places the pack's `props/crate` model two metres away (docs/plugins/content-packs.md). Works with
//! the generated test pack (`cargo run -p packs --features testkit --example make_test_pack`).
//! Players without the pack hear nothing and see a grey box with the same collision.

use openhl_plugin_sdk::packs::{self, Prop, Quat, SoundOpts};
use openhl_plugin_sdk::prelude::*;

#[derive(Default)]
struct PackDemo {
    props: Vec<u64>,
}

impl Plugin for PackDemo {
    fn on_enable(&mut self) -> Result<(), String> {
        command("packdemo", "/packdemo", "Ring the pack's bell and place its crate in front of you.", None)?;
        Ok(())
    }

    fn on_command(&mut self, sender: Option<u64>, _name: &str, _args: &[String]) -> Result<String, String> {
        let id = sender.ok_or("players only")?;
        let me = host::player(id).ok_or("no such player")?;
        let opts = SoundOpts { volume_db: 0.0, pitch: 1.0, max_distance: 30.0, looped: false };
        packs::play_sound(&Target::Player(id), "bell", Some(me.pos), None, opts).map_err(|e| format!("{e:?}"))?;
        let at = Vec3 { x: me.pos.x + 2.0, y: me.pos.y + 0.5, z: me.pos.z };
        let prop = Prop { model: "props/crate".into(), texture: None, pos: at, rot: Quat { x: 0.0, y: 0.0, z: 0.0, w: 1.0 }, scale: 1.0, collide: true };
        let pid = packs::spawn_prop(&prop).map_err(|e| format!("{e:?}"))?;
        // Keep the last few; older crates go.
        self.props.push(pid);
        if self.props.len() > 8 {
            packs::remove_prop(self.props.remove(0));
        }
        Ok(format!("rang the bell; crate {pid} placed"))
    }
}

export_plugin!(PackDemo);
