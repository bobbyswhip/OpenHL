//! Scripted world-event vignettes (docs/design/polish-ledger.md "World life"): a SceneRig actor is an ordinary
//! replicated creature entity plus this marker. The server spawns the actors of one run together and stamps the same
//! `start_tick`; every client then derives what the actor is doing from the solved timeline
//! (`hlassets::export::scenerig::Timeline`, file `scenerigs.json`) and the shared clock, so late joiners and every
//! player nearby see the same moment of the same scene without any per-frame replication.

use bevy::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct VignetteActor {
    /// Index into `scenerigs.json`'s rig list.
    pub rig: u16,
    /// The actor's index in that rig's `actors`.
    pub actor: u16,
    /// Server tick the rig started at.
    pub start_tick: u32,
}
