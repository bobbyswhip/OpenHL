//! M3 network protocol (docs/design/M3-multiplayer.md), shared by `openhl-server`
//! and `openhl play --connect`. Renderer-free.
//!
//! Add [`ProtocolPlugin`] AFTER lightyear's `ClientPlugins` / `ServerPlugins` and
//! before the client / server entity is spawned (lightyear requires that order).
//!
//! What goes over the wire:
//! - **Input**, client → server, every tick: `ActionState<PlayerInput>` (lightyear's
//!   native input path: redundancy against loss, input buffers for rollback).
//!   [`apply_net_input`] copies it into the controller's `PlayerInput` each fixed
//!   tick, so the server runs the exact movement code the client predicts with.
//! - **State**, server → clients, at [`SEND_INTERVAL`]: avian `Position`,
//!   `Rotation`, `LinearVelocity`, `AngularVelocity` (predicted + rolled back),
//!   to the owning client only (M09, `server::netstate`), and to everyone the
//!   compact [`NetState`] (server tick, quantised body, animation fields; the
//!   client rebuilds [`NetLoco`] from it) for snapshot interpolation.
//! - **Once / on change**: [`PlayerName`], [`Appearance`] (M4 character creator),
//!   [`WorldObjectId`] + [`InteractState`] (world objects module: doors, chests).
//! - **Messages** on [`ReliableChannel`]: [`Hello`] (dev-token join: a name),
//!   [`ServerNotice`] (kick reason, teleport, console text), [`ClientReport`]
//!   (the client's own prediction / interpolation stats, logged by the server),
//!   [`TimeSync`] (the server's game clock: day/night for everyone),
//!   [`ObjectUseRequest`] / [`CollectibleFound`] / [`ChestLooted`] (world interactivity:
//!   collectibles & puzzles, docs/design/collectibles.md); [`InventorySync`] / [`EquipItem`] /
//!   [`UnequipSlot`] / [`UseItem`] / vendor messages (gear/inventory/vendors, roadmap item 7,
//!   docs/design/gear-inventory.md).

use std::time::Duration;

use avian3d::{prelude::*, schedule::PhysicsSystems};
use bevy::{ecs::entity::MapEntities, prelude::*};
use bevy_tnua::TnuaUserControlsSystems;
use lightyear::prelude::{
    input::{InputConfig, native::{ActionState, InputPlugin}},
    *,
};
use serde::{Deserialize, Serialize};

pub use crate::combat::{CastResult, CastSpell, CombatState, Cooldowns, FxKind, PlayerId, Projectile, SpellFx, Vitals};
pub use crate::inventory::{
    BuyItem, EquipItem, InventorySync, SellItem, TradeResult, UnequipSlot, UseItem, UseResult, VendorCatalog, VendorList, VendorListRequest, VendorOpen,
};
use crate::{
    flight::{BroomGait, Flight, FlightBlocked, FlightSystems, MAX_FLIGHT_SPEED, MoveMode},
    movement::{Character, PlayerInput, TICK_HZ},
};

/// Netcode connection timeout (seconds without a packet before either side drops the session),
/// carried in every connect token (the server takes it from the token, not from its own config).
/// The client's netcode and UDP IO run as main-schedule systems, so a long main-thread stall
/// sends no keep-alives at all: render-129's cold-home first loads stalled 20-26 s and one 19 s
/// stall timed a client out of the server at the old 15 s. 60 s covers those with margin; the
/// cost is that a crashed peer (no disconnect packet) lingers up to 60 s before the other side
/// notices. The same value also bounds the connect-request wait on an unreachable address.
pub const NETCODE_TIMEOUT_SECS: i32 = 60;

/// Netcode protocol id; bump when the protocol changes incompatibly.
pub const PROTOCOL_ID: u64 = 0x4f48_4c5f_4d33_003e; // 003e: families and attributes (docs/design/bloodlines.md: `Appearance::family` / `flying`, `SchoolSync::sheet` / `points_free`, `SchoolAction::SpendPoint`); 003d: content packs (docs/design/content-packs.md §5.4: `packs::PackSync`, `packs::PackAudio`, replicated `packs::PackProp`, `plugin_ui::PatchOp::SetIcon` appended); 003c: rc167 rolled gear (no new wire type: a dropped piece's id carries its roll, `<GearID>~<defence>.<damage>`, and the client maps it back to its HL GearID for name, icon and rarity; an older client would show such ids raw); 003b: rc95 traversal (MoveMode::Mantle, MovePhase::StepUp/Climb/ClimbHigh/Vault appended: an older peer would mis-decode Flight / NetLoco); 003a: rc94 HL locomotion (Flight.aim_pitch appended; the predicted on-foot model, broom pitch ease and mount gaits changed on both sides: an older peer would mis-decode Flight and mispredict every move); 0039: Room shell and lighting identity (no new wire type: a Room's style travels as the DecorItem with ror::SHELL_UID in RorSync::items, which an older client would draw as a stray decor object); 0038: Room of Requirement decorating (new messages ror::RorRequest / ror::RorSync; per-player Room instances: an older peer lacks the messages and would show everyone's Room as one); 0037: social pass — study groups, nameplates, mentoring, formal duels (new messages groups::GroupsRequest / groups::GroupsSync, a replicated groups::Nameplate on every player, plugin_ui::ChatChannel::Group appended: an older peer would mis-decode ChatSend / ChatLine and lacks the messages; polish pass, same id: groups::DuelCmd::Club appended for the Tuesday Duelling Club bracket); 0036: economy wave 4 — Stage F Loom, craft mastery, house projects (InventorySync.gear appended: gear instances with Loom levels, trait, binding; new messages inventory::EquipGear, crafts::CraftsRequest / CraftsSync; an older peer would mis-decode InventorySync); 0035: economy wave 3 — Stage C Herbology plots, Room of Requirement generators, Vivarium needs (GatherAction Fertilise/PayRent/Conjure/RunGenerator/CollectGenerator/Feed/Brush/Breed/BuyLicence/ExpandPen/FenceSell appended; CraftJob.left/fertilised/slot, JobKind::Generate/Breed, OwnedBeast.fed_until/brushed_until/biome, CraftSync.plot/generators/vivarium appended: an older peer would mis-decode CraftSync) and Stage E (exchange::ExchangeRequest/ExchangeSync; QuestKind::Commission and QuestAction::Deliver appended: an older peer would mis-decode QuestSync/QuestAction; its clause in docs/design/economy.md §10); 0034: economy wave 2 — Stage D trade window + Owl Post (trade::TradeRequest/TradeSync, trade::MailRequest/MailList/MailArrived; an older peer lacks these messages) and Stage B shared gathering nodes (its clause in docs/design/economy.md §10); 0033: NPC alive round 2 (NpcTask::React and NpcTask::GroundSit appended: HL's `DragonFight_React_*` clips on NPCs beside a spell impact, HL's `FreeSit_*` ground-sit loops at ground-sit stations; an older peer would mis-decode Npc); 0032: PvP consent (CombatState.duel appended, SetDuelFlag C->S; an older peer would mis-decode CombatState); 0031: spell stage parity (CombatState.protego_tick appended: remote shields on the render timeline; an older peer would drop the field and mis-decode CombatState); 0030: flight broom tiers + house brooms (no new wire type: unupgraded brooms fly slower and boost drains above 7.5 m on both sides, OPENHL_BROOM_TIERS; an older peer would mispredict flight); 002f: wands / brooms / Gringotts bank (Appearance.wand/broom/broom_tier appended; bank::BankRequest, bank::BankSync); 002e: quests / achievements / collections (quests::QuestSync, QuestTrack, QuestNotice, HappeningSync, QuestAction); 002d: Flying Keys' House Token deposit (flykeys::TokenDeposit, flykeys::HouseChestSync); 002c: spell impact normals (SpellFx.normal, i8x3: the server sweep's wall / body / prop surface normal); 002b: Flying Keys (flykeys::FlyingKey component, FlyingKeySlap); 002a: spell feel (CastSpell.target, Projectile.target: HL bolt homing on the caster's lock / auto-target; HL bolt speeds; no mana); 0029: the Room of Requirement as a plain shared room (no new wire type: its exit is HL's `BP_LevelChange_Hogwarts`, resolved on both sides, so an older client would show the way out where the server refuses it); 0028: dungeon interactions (no new wire type: dungeon movers replicate `WorldReact` motion a client now relies on — raised floors start lowered —, dungeon props' `WorldReact` in the dungeon's room, key locks answer `UnlockRequest { pick_secs: 0 }`); 0027: player social actions (SocialRequest, Social: emotes, sitting, interaction clips); 0026: shared-world environment (WeatherKind::Snow, HL WEA_Snow_01_SR); 0025: dungeon safe-footing rescue (TransitKind::Rescue, black fade); 0024: enemy AI telegraphs (CreatureState windup_cs/flags); 0023: spell gameplay (Spell Transformation/Crucio/Imperio/AvadaKedavra + slottable Lumos/Reparo/WingardiumLeviosa/Evanesco/Conjuration, SPELL_COUNT 27 (Cooldowns resized), CombatState react/lift/transform/curse/imperio/burn fields, UtilitySpell Wingardium/Evanesco/Conjuration); 0022: server plugins (PluginUi, UiEvent, ChatSend/ChatLine/ChatComplete/ChatCompletions, PropertySync); 0021: M09 bandwidth (NetState replaces NetLoco + the avian body for non-owners); 0020: server-owned seasons (SeasonSync); 0002: M4 appearance in Hello + SetAppearance; 0003: M6 combat; 0004: M3b flight; 0005: M4a NPCs; 0006: M3b hippogriff; 0007: M4a seat animation; 0008: day/night TimeSync; 0009: M4b creatures; 000a: Floo fast travel; 000b: dungeons & separate worlds; 000c: world interactivity (collectibles & puzzles); 000d: gear/inventory/vendors + 9 more spells & Ancient Magic (Vitals/Cooldowns resized); 000e: M8 persistence (ProgressSync); 000f: M9 voice chat (VoiceChannel, VoiceUp/VoiceDown/VoiceMute); 0010: FxKind::ShieldBroken (Protego shield break); 0011: spell ↔ world interactions (WorldReact, WorldPatch); 0012: NPC schedules & ambient life (Npc kind/task/look, StairPhase); 0013: potions, gathering & magical beasts (HarvestNode, CraftStation, Beast, BeingCaptured, PotionEffects, PlantTurret, GatherRequest/GatherResult/CraftSync); 0014: Alohomora (UnlockRequest, UnlockResult, NetLocked); 0015: utility spells (UtilityCast, UtilityFx, LumosLit, Follower); 0016: school life (SchoolSync, SchoolEvent, LessonState, HouseStandings, CurfewStatus, SchoolAction, LessonTarget, DetentionSpot); 0017: ClassSlot::elective (canon curriculum); 0018: NPC voices (NpcSpeech); 0019: shopkeeper NPCs (NpcKind::Vendor, VendorCatalog ok/reason), weather (WeatherState), swim buoyancy (Flight.water_surface_y); 001a: transitions (Transit, TransitReady); 001b: school combat XP / exams / Hogsmeade (SchoolSync fields, SchoolAction::SitExam); 001c: combat feel (Spell::AncientThrow, CombatState counter/combo/control, Projectile.flags, FxKind PerfectBlock/Combo/PerfectDodge/Takedown, SetLoadout/LoadoutSync); 001d: traversal polish (PlayerInput broom/mount press counters, Flight phase/landing/wading/boost meter, NetLoco phase/wading; 001e: enemy coloured shields (CombatState.shield); 001f: world-event vignettes (VignetteActor))
/// Dev-mode join (M3; `openhl-server --auth dev`): a fixed all-zero netcode key, so any client
/// can mint its own connect token (`Authentication::Manual`) under any name. Account servers
/// (M8, `--auth openhl`) use a random per-process key instead and hand out per-session
/// connect tokens over HTTPS (docs/design/M8-persistence-accounts.md).
pub const DEV_PRIVATE_KEY: [u8; 32] = [0; 32];

/// M8: what an account server's connect token binds (in the token's encrypted 256-byte user
/// data, readable only with the server's key): the account and character this connection
/// plays. Dev-mode (manual) tokens carry all-zero user data, i.e. no binding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TokenBinding {
    pub account_id: i64,
    pub character_id: i64,
}

const BINDING_MAGIC: &[u8; 8] = b"OHLACCT1";

impl TokenBinding {
    pub fn encode(&self) -> [u8; 256] {
        let mut out = [0u8; 256];
        out[..8].copy_from_slice(BINDING_MAGIC);
        out[8..16].copy_from_slice(&self.account_id.to_le_bytes());
        out[16..24].copy_from_slice(&self.character_id.to_le_bytes());
        out
    }

    pub fn decode(data: &[u8; 256]) -> Option<TokenBinding> {
        if &data[..8] != BINDING_MAGIC {
            return None;
        }
        let i = |r: std::ops::Range<usize>| i64::from_le_bytes(data[r].try_into().unwrap_or_default());
        Some(TokenBinding { account_id: i(8..16), character_id: i(16..24) })
    }
}
pub const DEFAULT_PORT: u16 = 5000;
/// Server → client state rate (~30 Hz; the simulation runs at 60 Hz).
pub const SEND_INTERVAL: Duration = Duration::from_millis(33);

/// `dungeons.disabled` and the beacon gating (declared here, not in `server::dungeons`, so clients
/// receive them through `PropertySync` and hide sealed entrances' beacons and map icons, and gate
/// the rest, live when they change).
pub mod dungeon_tuning {
    crate::tunables! {
        prefix = "dungeons";
        /// Dungeon worlds whose Overland entrances refuse entry (matched against the world key
        /// or the entrance's dungeon name, any case). The refusal is a short notice to the player
        /// plus a log line, and clients hide the entrance's beacon and map icon. It only gates the
        /// normal entrance request: the world itself stays in the build, and a server plugin can
        /// still send a player there explicitly (e.g. Azkaban as a jail). The default holds
        /// `Azkaban_Dungeon`, an empty story world (one collider) players would otherwise fall
        /// through, and `Pensieve_Tomb_2`, a story-only entrance whose `DungeonEntrances` row is a
        /// placeholder (round coordinates, yaw 0, no fast-travel point or content columns) 93 m
        /// under the Overland surface with no collision around it.
        #[prop(scope = Replicated)]
        pub static DISABLED: Vec<String> = vec!["Azkaban_Dungeon".to_owned(), "Pensieve_Tomb_2".to_owned()];
        /// When clients raise HL's world beacon (the light pillar) over an Overland dungeon
        /// entrance, as HL does: `tracked` = only while the entrance is the waypoint selected on
        /// the map, `near` = only within `dungeons.beacon_near_m` of it, `tracked+near` = either,
        /// `always` = on every open entrance. The effect stops as soon as the condition ends.
        #[prop(scope = Replicated, choices = &["tracked+near", "tracked", "near", "always"])]
        pub static BEACON_MODE: String = "tracked+near".to_owned();
        /// How close (to the local player) an Overland dungeon entrance raises its beacon in the
        /// `near` / `tracked+near` modes of `dungeons.beacon_mode`.
        #[prop(scope = Replicated, unit = "m", min = 0.0)]
        pub static BEACON_NEAR_M: f32 = 40.0;
    }
}

/// Whether `dungeons.disabled` seals the entrance with this world key / dungeon name.
/// RC63: the Room of Requirement counts as listed while `ror.enabled` is off.
pub fn dungeon_sealed(world_key: &str, dungeon_name: &str) -> bool {
    (!crate::ror::enabled() && (crate::ror::is_room(world_key) || crate::ror::is_room(dungeon_name)))
        || dungeon_tuning::DISABLED.get().iter().any(|d| d.eq_ignore_ascii_case(world_key) || d.eq_ignore_ascii_case(dungeon_name))
}

/// Travel refusals ([`ServerNotice`] text prefixes, shared so the client recognises them without a
/// protocol change): a refused dungeon entrance / exit (`server::dungeons`), a refused Floo
/// request, and a Floo jump that failed after it started (powder refunded). The client cancels
/// and releases that request's destination prefetch on any of them ([`travel_refusal`]).
pub const REFUSED_GO: &str = "can't go there: ";
pub const REFUSED_FLOO: &str = "can't Floo there: ";
pub const FLOO_SPUTTERED: &str = "The Floo network sputtered";
/// Refused because a travel is already under way: either a duplicate of the request that was just
/// accepted (no cancel), or a request made during some other travel (a refusal).
pub const ALREADY_TRAVELLING: &str = "already travelling";

/// What a [`ServerNotice`] text means for a pending travel request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TravelRefusal {
    /// The request was refused.
    Refused,
    /// Refused as [`ALREADY_TRAVELLING`]: a refusal unless the request's own jump starts.
    Busy,
    /// An accepted jump failed and the player stayed put (a sputtered Floo).
    Aborted,
}

/// [`TravelRefusal`] of a notice text (`None`: not about travel).
pub fn travel_refusal(text: &str) -> Option<TravelRefusal> {
    if text.starts_with(FLOO_SPUTTERED) {
        return Some(TravelRefusal::Aborted);
    }
    let why = text.strip_prefix(REFUSED_GO).or_else(|| text.strip_prefix(REFUSED_FLOO))?;
    Some(if why == ALREADY_TRAVELLING { TravelRefusal::Busy } else { TravelRefusal::Refused })
}

/// Collision layer bit of **client-only** colliders: world parts a windowed client builds that the
/// server doesn't simulate (the objects module's door leaves, moving-staircase steps, interior
/// object parts). The networked local player neither collides with nor stands on them, so its
/// prediction runs against exactly the world the server simulates (a client-only collider under
/// the spawn caused the M3 post-join rollback storm, docs/design/M3-multiplayer.md "Join rollback
/// storm"). Offline characters keep the default filters and still collide with them. Bit 31:
/// the server's dungeon instances use bits 1..=28 (`server::dungeons`), HL's invisible
/// player blockers bit 29 (`movement::BLOCKER_LAYER`), the client's creature proxies bit 30.
pub const CLIENT_ONLY_LAYER: u32 = 1 << 31;

/// Layers for a client-only collider: its own bit, colliding with everything else.
pub fn client_only_layers() -> CollisionLayers {
    CollisionLayers::new(CLIENT_ONLY_LAYER, LayerMask::ALL)
}

/// Layers for the predicted local player: the default membership, every filter but
/// [`CLIENT_ONLY_LAYER`].
pub fn predicted_player_layers() -> CollisionLayers {
    CollisionLayers::new(LayerMask::DEFAULT, LayerMask(!CLIENT_ONLY_LAYER))
}

/// Rollback tolerances on the body's rotation and on a flyer's yaw (rad). The rotation is pure
/// yaw for every character; a facing difference alone never moves anyone (position catches the
/// real divergences at 2 cm), and the client now smooths rotation corrections (WP-FL6), so the
/// old 0.05 rad mostly bought rollbacks for late inputs.
pub const ROTATION_ROLLBACK_RAD: f32 = 0.1;
pub const FLIGHT_YAW_ROLLBACK_RAD: f32 = 0.15;

/// The fixed simulation step shared by lightyear and `MovementPlugin`.
pub fn tick_duration() -> Duration {
    Duration::from_secs_f64(1.0 / TICK_HZ)
}

// ---------------------------------------------------------------------------
// Replicated components
// ---------------------------------------------------------------------------

/// Display name (dev token), replicated once.
#[derive(Component, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct PlayerName(pub String);

/// Per-tick movement extras the avian components don't carry. `tick` is the
/// server's simulation tick when the state was taken: remote clients use it to
/// place snapshots on the server timeline (jitter-free interpolation).
#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Default)]
pub struct NetLoco {
    pub tick: u32,
    pub grounded: bool,
    /// M3b: movement mode, broom gait and the broom's visual bank / pitch (rad),
    /// time-aligned with the snapshot for the remote players' animation.
    pub mode: MoveMode,
    pub gait: BroomGait,
    pub bank: f32,
    pub pitch: f32,
    /// M3b: which creature is mounted (meaningless off a mount).
    pub mount_kind: crate::flight::MountKind,
    /// M4a: sitting in a real seat (NPCs only), time-aligned with the snapshot so a
    /// remote body's sit/stand animation matches its position.
    pub seated: bool,
    /// Traversal polish: the scripted stretch playing (mount / dismount / touchdown / hard
    /// landing / charge) and the wading amount (0..255 = 0..1), for remote animation.
    #[serde(default)]
    pub phase: crate::flight::MovePhase,
    #[serde(default)]
    pub wading: u8,
}

/// Position quantum of [`NetState`]: 1/512 m (~2 mm).
pub const NET_POS_Q: f32 = 512.0;
/// Velocity quantum of [`NetState`]: 1 cm/s (range ±327 m/s).
pub const NET_VEL_Q: f32 = 100.0;
/// Bank / pitch quantum of [`NetState`]: 1/2000 rad.
pub const NET_ANGLE_Q: f32 = 2000.0;

/// M09 bandwidth: a body's per-tick state on the wire, the only per-tick component every
/// client receives for a body it doesn't own. It replaces the avian `Position` /
/// `Rotation` / `LinearVelocity` / `AngularVelocity` plus [`NetLoco`] (~70 B per send) with
/// ~25 B of quantised varints: position at 2 mm, velocity at 1 cm/s, a pure-yaw rotation as 2
/// bytes. The server builds it from the body after the fixed loop (`server::netstate`); the
/// client rebuilds `NetLoco` from it, and `Position` / `Rotation` / `LinearVelocity` on bodies it
/// doesn't predict (`client::net::apply_net_state`). The avian components (plus `Flight`,
/// `Cooldowns`, `Stuck`) reach only the owning client, which predicts with them.
#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Default)]
pub struct NetState {
    pub tick: u32,
    pub pos: [i32; 3],
    pub rot: NetRot,
    pub vel: [i16; 3],
    /// Bit 0 grounded, bit 1 seated.
    pub flags: u8,
    /// The movement-mode / animation fields; `None` (1 byte) on foot with nothing playing.
    pub anim: Option<NetAnim>,
}

/// [`NetState`]'s rarely-set animation fields (broom, mount, scripted phase, wading).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Default)]
pub struct NetAnim {
    pub mode: MoveMode,
    pub gait: BroomGait,
    pub mount_kind: crate::flight::MountKind,
    pub phase: crate::flight::MovePhase,
    pub bank: i16,
    pub pitch: i16,
    pub wading: u8,
}

/// [`NetState`]'s rotation: a pure yaw (every character) as 16 bits of a turn, else the
/// whole quaternion at 1/32767.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub enum NetRot {
    Yaw([u8; 2]),
    Full([i16; 4]),
}

impl Default for NetRot {
    fn default() -> Self {
        NetRot::Yaw([0, 0])
    }
}

impl NetRot {
    pub fn encode(q: Quat) -> Self {
        let q = q.normalize();
        if q.x.abs() < 1e-4 && q.z.abs() < 1e-4 {
            let yaw = (2.0 * q.y.atan2(q.w)).rem_euclid(std::f32::consts::TAU);
            let v = ((yaw / std::f32::consts::TAU * 65536.0).round() as u32 & 0xffff) as u16;
            NetRot::Yaw(v.to_le_bytes())
        } else {
            let c = |x: f32| (x.clamp(-1.0, 1.0) * 32767.0).round() as i16;
            NetRot::Full([c(q.x), c(q.y), c(q.z), c(q.w)])
        }
    }

    pub fn decode(self) -> Quat {
        match self {
            NetRot::Yaw(b) => Quat::from_rotation_y(u16::from_le_bytes(b) as f32 / 65536.0 * std::f32::consts::TAU),
            NetRot::Full(v) => {
                let q = Quat::from_xyzw(v[0] as f32, v[1] as f32, v[2] as f32, v[3] as f32);
                if q.length_squared() > 0.0 { q.normalize() } else { Quat::IDENTITY }
            }
        }
    }
}

impl NetState {
    pub fn encode(loco: &NetLoco, pos: Vec3, rot: Quat, vel: Vec3) -> Self {
        let p = |x: f32| (x * NET_POS_Q).round().clamp(i32::MIN as f32, i32::MAX as f32) as i32;
        let v = |x: f32| (x * NET_VEL_Q).round().clamp(i16::MIN as f32, i16::MAX as f32) as i16;
        let a = |x: f32| (x * NET_ANGLE_Q).round().clamp(i16::MIN as f32, i16::MAX as f32) as i16;
        let anim = NetAnim {
            mode: loco.mode,
            gait: loco.gait,
            mount_kind: loco.mount_kind,
            phase: loco.phase,
            bank: if loco.bank.is_finite() { a(loco.bank) } else { 0 },
            pitch: if loco.pitch.is_finite() { a(loco.pitch) } else { 0 },
            wading: loco.wading,
        };
        NetState {
            tick: loco.tick,
            pos: [p(pos.x), p(pos.y), p(pos.z)],
            rot: NetRot::encode(rot),
            vel: [v(vel.x), v(vel.y), v(vel.z)],
            flags: loco.grounded as u8 | (loco.seated as u8) << 1,
            anim: (anim != NetAnim::default()).then_some(anim),
        }
    }

    pub fn loco(&self) -> NetLoco {
        let a = self.anim.unwrap_or_default();
        NetLoco {
            tick: self.tick,
            grounded: self.flags & 1 != 0,
            mode: a.mode,
            gait: a.gait,
            bank: a.bank as f32 / NET_ANGLE_Q,
            pitch: a.pitch as f32 / NET_ANGLE_Q,
            mount_kind: a.mount_kind,
            seated: self.flags & 2 != 0,
            phase: a.phase,
            wading: a.wading,
        }
    }

    pub fn position(&self) -> Vec3 {
        Vec3::new(self.pos[0] as f32, self.pos[1] as f32, self.pos[2] as f32) / NET_POS_Q
    }

    pub fn rotation(&self) -> Quat {
        self.rot.decode()
    }

    pub fn velocity(&self) -> Vec3 {
        Vec3::new(self.vel[0] as f32, self.vel[1] as f32, self.vel[2] as f32) / NET_VEL_Q
    }
}

/// M4a: this replicated character is a scheduled NPC (server AI, not a person):
/// its HL `CharacterID` and what it is doing now (the schedule activity).
/// Clients render it exactly like a remote player, without a name tag.
#[derive(Component, Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Npc {
    pub character: String,
    pub activity: String,
    /// What it is (docs/design/npc-schedules.md): ghosts float and draw translucent.
    pub kind: crate::ambient::NpcKind,
    /// What it is doing where it stands (the client holds the task's HL station clip).
    pub task: crate::ambient::NpcTask,
    /// HL's own one-off skeletal mesh for this character (`SK_Ghost_FatFriar_Master`), drawn
    /// instead of the modular student when the install has it.
    pub look: Option<String>,
}

/// An NPC speaking one of HL's voice lines (docs/design/npc-schedules.md "Voices"): the server
/// picks who says what and when; every client in the room plays the same line from the same
/// moment (a late joiner seeks into it). `line` is HL's `LineID` (`<speaker>_<id>`, the lip-sync
/// folder + dialogue bank name and the line number).
#[derive(Component, Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct NpcSpeech {
    pub line: String,
    /// Server tick the line started on.
    pub since_tick: u32,
    /// Its length (s), so clients ignore a finished line.
    pub duration: f32,
}

/// Character look: the M4 creator's struct (`shared::appearance`), replicated on
/// change only. The server copies it from the client's [`Hello`].
pub use crate::appearance::Appearance;

/// Stable id of a world object (the level instance's `source`, e.g.
/// `"Door_12.StaticMeshComponent0"`), so every peer maps it to its own
/// streamed entity. Filled by the world objects module.
#[derive(Component, Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Hash)]
pub struct WorldObjectId(pub String);

/// Authoritative interactable state (placeholder the objects module fills):
/// door open, chest looted, 0..1 animation progress.
#[derive(Component, Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct InteractState {
    pub open: bool,
    pub looted: bool,
    pub progress: f32,
}

/// Floo fast travel (docs/design/floo-map.md): bumped by the server on the travelling player's
/// entity at the two visible edges of a trip — departing (still at the origin point) and
/// arriving (already snapped to the destination, same tick the position replicates). Every
/// client (the traveller and any spectator) watches both counters change and plays the flame
/// VFX/SFX at that entity's *current* position, so remote players see the same departure and
/// arrival effect with no extra messages. Counters (not booleans) so flooing to the same point
/// twice in a row still produces a change event.
#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct FlooFx {
    pub departing: u32,
    pub arriving: u32,
}

/// Dungeons & separate worlds (backlog item 4, docs/design/dungeons.md): which world a player's
/// entity is simulated in. `Overland` clients see the Overland's rooms; `Dungeon(key)` clients
/// share the one instance of that `key` with everyone else inside it. Replicated once (changes
/// are a snap, not something to interpolate) so a spectating client (there isn't one yet, but
/// the room switch alone hides a dungeon's occupants from Overland players regardless).
#[derive(Component, Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Hash, Default)]
pub enum PlayerWorld {
    #[default]
    Overland,
    Dungeon(String),
}

/// What started a transition (docs/design/transitions.md). Only changes the client's label and
/// the departure delay; every kind goes through the same hold / prefetch / reveal pipeline.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum TransitKind {
    /// Admin `/tp` (dev).
    #[default]
    Teleport,
    Floo,
    Dungeon,
    /// KO → the Hospital Wing.
    Respawn,
    /// Caught after curfew → escorted to the common room.
    Curfew,
    /// Collision dungeon-1: the fall guard put the body back on its last safe footing (a few
    /// metres away, already loaded). Not a journey: the owner's curtain is a plain black fade, no
    /// loading art, label or progress (HL's own out-of-world recovery is a fade). Last, so the
    /// wire indices of the others are unchanged.
    Rescue,
}

/// A player's long jump, server-authoritative (docs/design/transitions.md): replicated on the
/// player entity while any server hold (`/tp`, Floo, dungeon door, respawn, curfew escort) pins
/// it. The owner covers the screen, prefetches `dest`, keeps its predicted body exactly where the
/// server pins it (`pin` + float height, zero velocity: no rollbacks while held) and answers
/// [`TransitReady`] once its own copy of the destination is loaded; the server releases the body
/// only after its collision **and** that answer (or a timeout). Never removed, only deactivated,
/// so `seq` keeps counting.
#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Default)]
pub struct Transit {
    /// Bumped per transition; [`TransitReady`] echoes it.
    pub seq: u32,
    pub active: bool,
    pub kind: TransitKind,
    /// Feet position the server pins the body at right now (the departure point while the Floo
    /// flame / dungeon door plays, then the destination).
    pub pin: Vec3,
    /// Destination feet, in the destination world's own frame (a dungeon's, for a dungeon entry).
    pub dest: Vec3,
    /// The body is at the destination (`pin == dest`); false while still departing.
    pub arrived: bool,
}

impl Transit {
    /// Body position the server holds while active (both sides use this exact value).
    pub fn pinned_body(&self) -> Vec3 {
        self.pin + Vec3::Y * (crate::movement::FLOAT_HEIGHT + 0.05)
    }
}

/// Client → server: the owner's side of [`Transit`] `seq` is ready (destination near set,
/// ground and first textures loaded behind its loading screen).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransitReady(pub u32);

/// Mirrors [`FlooFx`] for dungeon entrances/exits: bumped on `entering`/`leaving` at the two
/// visible edges of a transition (still-at-the-door, then already-at-the-other-side). No flame —
/// clients fade through the loading overlay instead (reusing `floo::travel`'s, see
/// `client::dungeons::travel`).
#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct DungeonFx {
    pub entering: u32,
    pub leaving: u32,
}

impl MapEntities for PlayerInput {
    fn map_entities<M: EntityMapper>(&mut self, _: &mut M) {}
}

/// World interactivity (backlog item 6, docs/design/collectibles.md): client -> server, "I'm
/// interacting with this world object" (E key in reach) — collectibles (Field Guide pages, moth
/// paintings, astronomy tables, Demiguise statues), chests and Merlin Trial pieces. Braziers and
/// balloons need no request: the server already sees the spell hit directly (`server::combat`'s
/// `WorldSpellHit`), the same way a door needs no click (`server::doors`' own proximity check).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ObjectUseRequest(pub String);

/// Server -> client, owner only: a collectible this player has permanently found (Field Guide
/// page, moth painting, astronomy table, Demiguise statue, balloon). `kind` is one of
/// `"field_guide_page" | "moth_painting" | "astronomy_table" | "demiguise_statue" | "balloon"`
/// (a plain string, not an enum, so the collection log can show one the client doesn't know about
/// yet without a protocol bump). Persisted only on the client (`client::collect::progress`,
/// mirrors `floo::discovery`) until M8's account persistence.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct CollectibleFound {
    pub id: String,
    pub kind: String,
    pub name: Option<String>,
}

/// Server -> client, owner only: a chest's per-player loot roll (docs/design/collectibles.md
/// "chests": instanced per player, not shared — each player gets their own roll of the same
/// chest). Persisted the same way as [`CollectibleFound`].
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ChestLooted {
    pub id: String,
    pub items: Vec<String>,
}

/// Client -> server: this player solved the Alohomora minigame on the padlocked door / chest
/// with this object id, `pick_secs` after starting it ([`crate::locks`]).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct UnlockRequest {
    pub id: String,
    pub pick_secs: f32,
}

/// Server -> client, owner only: the answer to an [`UnlockRequest`] (`reason` is one of
/// [`crate::locks::reason`] when refused).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct UnlockResult {
    pub id: String,
    pub ok: bool,
    pub reason: String,
}

/// On a server door entity (with [`WorldObjectId`] + [`InteractState`]): whether its padlock is
/// locked right now. Only padlocked doors carry it; a door's own data says it starts locked, so
/// the server spawns this once someone unlocks it (and flips it back when it relocks).
#[derive(Component, Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct NetLocked(pub bool);

// ---------------------------------------------------------------------------
// Messages and channels
// ---------------------------------------------------------------------------

/// Ordered reliable channel for the join handshake, notices and reports.
pub struct ReliableChannel;

/// Client → server, once after connecting: the dev token (just a name).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Hello {
    pub name: String,
    /// `CARGO_PKG_VERSION` of the client, logged by the server.
    pub version: String,
    /// Headless bot (logged; bots are ordinary players otherwise).
    pub bot: bool,
    /// M4: the character the player built (`openhl play --character <name>`); the
    /// server puts it on the player entity, which replicates it to everyone.
    #[serde(default)]
    pub appearance: Appearance,
}

/// Client -> server: the player re-dressed (the creator's F12 overlay in play).
/// The server replaces the player's replicated `Appearance`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SetAppearance(pub Appearance);

/// Client -> server: "take me to this Floo point" (its `FastTravelLocations.Name`, the map
/// screen's selection). The server validates it (a known, streamable point this player has
/// discovered) and either starts the trip (see [`FlooFx`]) or answers with a [`ServerNotice`].
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct FlooRequest(pub String);

/// Server -> client: proximity discovered a new Floo point for this player (server-owned; the
/// client only persists it locally until M8's account persistence lands).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct FlooDiscovered(pub String);

/// Client -> server: "let me through this entrance/exit" (a `DungeonEntrances.DungeonName`
/// row, e.g. `Cav_Dungeon_03` or its `_EXIT`). The server validates proximity to that marker in
/// the player's current world and either starts the transition (see [`DungeonFx`]) or answers
/// with a [`ServerNotice`] (docs/design/dungeons.md).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct DungeonEnterRequest(pub String);

/// M8, server -> owner, once on join: everything the server has persisted for this character's
/// per-player progress. The client *replaces* its local caches (`client::floo::discovery`,
/// `client::collect::progress`) with it — the server is the source of truth — without the
/// "Found:" toasts the live [`FlooDiscovered`] / [`CollectibleFound`] / [`ChestLooted`] raise.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct ProgressSync {
    pub floo: Vec<String>,
    pub found: Vec<CollectibleFound>,
    pub looted: Vec<ChestLooted>,
}

/// Server → client text (kick reason, teleports, console broadcasts).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ServerNotice {
    pub text: String,
    /// The server is dropping this client (`/kick`): disconnect and exit.
    pub kicked: bool,
}

/// Server → client: the server is stopping (`/quit`, `/restart`, Ctrl+C, any graceful exit), sent
/// to every connected client just before their links are closed, so the Disconnected panel can say
/// why instead of a transport error.
///
/// Carried inside a [`ServerNotice`] (`kicked: false`) whose text starts with
/// [`SHUTDOWN_PREFIX`] / [`RESTART_PREFIX`]: no new message registration, so no protocol change,
/// and an older client still logs a readable line. Build the notice with
/// [`ServerShutdown::notice`]; recognise it with [`ServerShutdown::from_notice`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerShutdown {
    /// The server says it is coming back (`/restart`): "try again in a minute" rather than "gone".
    pub restarting: bool,
    /// The admin's own words (`/quit <message>`), may be empty.
    pub message: String,
}

/// [`ServerNotice`] text prefix of a [`ServerShutdown`] that is not coming back.
pub const SHUTDOWN_PREFIX: &str = "The server is shutting down.";
/// [`ServerNotice`] text prefix of a [`ServerShutdown`] that is restarting.
pub const RESTART_PREFIX: &str = "The server is restarting.";

impl ServerShutdown {
    /// The wire form: a non-kick [`ServerNotice`].
    pub fn notice(&self) -> ServerNotice {
        ServerNotice { text: self.player_text(), kicked: false }
    }

    /// Recognises a shutdown notice (None: any other notice).
    pub fn from_notice(n: &ServerNotice) -> Option<Self> {
        let (restarting, rest) = if let Some(r) = n.text.strip_prefix(RESTART_PREFIX) {
            (true, r)
        } else {
            (false, n.text.strip_prefix(SHUTDOWN_PREFIX)?)
        };
        Some(Self { restarting, message: rest.trim().to_owned() })
    }

    /// Plain-language text for the player ("The server is restarting. Back in 5 minutes").
    pub fn player_text(&self) -> String {
        let head = if self.restarting { RESTART_PREFIX } else { SHUTDOWN_PREFIX };
        let msg = self.message.trim();
        if msg.is_empty() { head.to_owned() } else { format!("{head} {msg}") }
    }
}

/// Server → client, every second and whenever an admin sets it: the server's game
/// clock (M4a; also drives day/night and, later, the M4d calendar). Clients advance
/// it locally at `scale` and ease towards each sync, so every player sees the same
/// sun (docs/design/visuals.md, "Day and night").
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct TimeSync {
    /// Game days since the server started (moon / star drift, calendar).
    pub days: u32,
    /// 0 = Sunday .. 6 = Saturday (HL's schedules are a weekly timetable).
    pub weekday: u8,
    /// Minutes after midnight, 0..1440.
    pub minutes: f32,
    /// Game minutes per real second (0.5 = HL's 48-minute day).
    pub scale: f32,
}

/// M02 (upgrade checklist): the server calendar's season and holiday, sent when a client
/// connects and on every change (`server::seasons`). `season`: HL index (fall 1, winter 2,
/// spring 3, summer 4); `holiday`: 0 none, 1 Halloween, 2 Christmas.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct SeasonSync {
    pub season: u8,
    pub holiday: u8,
}

/// Client → server every few seconds: what the client measured (the server
/// logs it next to its own per-link RTT / bandwidth).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct ClientReport {
    pub rtt_ms: f32,
    /// Rollbacks and resimulated ticks in the window.
    pub rollbacks: u32,
    pub rollback_ticks: u32,
    /// Visual corrections of the local player in the window: count, mean, max (m), snaps (> SNAP).
    pub corrections: u32,
    pub correction_mean_m: f32,
    pub correction_max_m: f32,
    pub snaps: u32,
    /// Remote players: share of frames spent extrapolating, and extrapolation
    /// error when the late snapshot arrived (mean / max, m).
    pub remote_extrapolating_pct: f32,
    pub remote_extrap_err_mean_m: f32,
    pub remote_extrap_err_max_m: f32,
    /// Largest unexpected per-frame displacement of a rendered remote player (m).
    pub remote_pop_max_m: f32,
    /// Largest adaptive remote interpolation delay in the window (ms).
    pub remote_delay_ms: f32,
    pub bytes_in_per_s: f32,
    pub bytes_out_per_s: f32,
    pub fps: f32,
}

// ---------------------------------------------------------------------------
// Protocol
// ---------------------------------------------------------------------------

/// Registers inputs, components, messages and channels (identically on both sides).
pub struct ProtocolPlugin;

impl Plugin for ProtocolPlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(InputPlugin::<PlayerInput> {
            config: InputConfig::<PlayerInput> {
                // Remote players are interpolated, not predicted: nobody needs others' inputs.
                rebroadcast_inputs: false,
                ..default()
            },
        });

        app.add_channel::<ReliableChannel>(ChannelSettings {
            mode: ChannelMode::OrderedReliable(ReliableSettings::default()),
            ..default()
        })
        .add_direction(NetworkDirection::Bidirectional);
        app.register_message::<Hello>().add_direction(NetworkDirection::ClientToServer);
        app.register_message::<ClientReport>().add_direction(NetworkDirection::ClientToServer);
        app.register_message::<SetAppearance>().add_direction(NetworkDirection::ClientToServer);
        app.register_message::<ServerNotice>().add_direction(NetworkDirection::ServerToClient);
        app.register_message::<TimeSync>().add_direction(NetworkDirection::ServerToClient);
        app.register_message::<SeasonSync>().add_direction(NetworkDirection::ServerToClient);
        // Weather (docs/FEATURE-GAPS.md "Weather (rain/storm)"): same posture as `TimeSync` —
        // the server's already-blended `WeatherState` doubles as the wire message.
        app.register_message::<crate::weather::WeatherState>().add_direction(NetworkDirection::ServerToClient);
        app.register_message::<crate::weather::LightningFlash>().add_direction(NetworkDirection::ServerToClient);
        // Floo fast travel (docs/design/floo-map.md).
        app.register_message::<FlooRequest>().add_direction(NetworkDirection::ClientToServer);
        app.register_message::<FlooDiscovered>().add_direction(NetworkDirection::ServerToClient);
        // Dungeons & separate worlds (docs/design/dungeons.md).
        app.register_message::<DungeonEnterRequest>().add_direction(NetworkDirection::ClientToServer);
        // Transitions (docs/design/transitions.md).
        app.register_message::<TransitReady>().add_direction(NetworkDirection::ClientToServer);
        // World interactivity: collectibles & puzzles (docs/design/collectibles.md).
        app.register_message::<ObjectUseRequest>().add_direction(NetworkDirection::ClientToServer);
        app.register_message::<UnlockRequest>().add_direction(NetworkDirection::ClientToServer);
        app.register_message::<UnlockResult>().add_direction(NetworkDirection::ServerToClient);
        app.register_message::<crate::utility::UtilityCast>().add_direction(NetworkDirection::ClientToServer);
        app.register_message::<crate::utility::UtilityFx>().add_direction(NetworkDirection::ServerToClient);
        app.register_message::<CollectibleFound>().add_direction(NetworkDirection::ServerToClient);
        app.register_message::<ChestLooted>().add_direction(NetworkDirection::ServerToClient);
        // Flying Keys (HL COM_19, `crate::flykeys`): the claimer's slap.
        app.register_message::<crate::flykeys::FlyingKeySlap>().add_direction(NetworkDirection::ClientToServer);
        app.register_message::<crate::flykeys::TokenDeposit>().add_direction(NetworkDirection::ClientToServer);
        app.register_message::<crate::flykeys::HouseChestSync>().add_direction(NetworkDirection::ServerToClient);
        // M8 persistence (docs/design/M8-persistence-accounts.md).
        app.register_message::<ProgressSync>().add_direction(NetworkDirection::ServerToClient);
        // Gear / inventory / vendors (roadmap item 7, docs/design/gear-inventory.md). All on
        // `ReliableChannel`: inventory changes are rare (loot, equip, trades), never per-tick.
        app.register_message::<InventorySync>().add_direction(NetworkDirection::ServerToClient);
        app.register_message::<EquipItem>().add_direction(NetworkDirection::ClientToServer);
        app.register_message::<UnequipSlot>().add_direction(NetworkDirection::ClientToServer);
        app.register_message::<UseItem>().add_direction(NetworkDirection::ClientToServer);
        app.register_message::<UseResult>().add_direction(NetworkDirection::ServerToClient);
        app.register_message::<VendorListRequest>().add_direction(NetworkDirection::ClientToServer);
        app.register_message::<VendorList>().add_direction(NetworkDirection::ServerToClient);
        app.register_message::<VendorOpen>().add_direction(NetworkDirection::ClientToServer);
        app.register_message::<VendorCatalog>().add_direction(NetworkDirection::ServerToClient);
        app.register_message::<BuyItem>().add_direction(NetworkDirection::ClientToServer);
        app.register_message::<SellItem>().add_direction(NetworkDirection::ClientToServer);
        app.register_message::<TradeResult>().add_direction(NetworkDirection::ServerToClient);
        // M9 voice chat (docs/design/M9-voice-chat.md).
        crate::voice::register(app);
        // Potions, gathering & magical beasts (docs/design/potions-gathering.md).
        crate::gathering::register(app);
        crate::social::register(app);
        // Stream G: Gringotts vault (`bank::BankRequest`, `bank::BankSync`).
        crate::bank::register(app);
        // School life (docs/design/progression.md §1A).
        crate::school::register(app);
        crate::quests::register(app);
        // Economy Stage D: the trade window and the Owl Post (`trade::TradeRequest` ... `trade::MailArrived`).
        crate::trade::register(app);
        // Economy Stage E: the Gringotts Exchange (`exchange::ExchangeRequest`, `exchange::ExchangeSync`).
        crate::exchange::register(app);
        // Economy Stage F: craft skills, the Enchanted Loom, house projects (`crafts::CraftsRequest`,
        // `crafts::CraftsSync`, `inventory::EquipGear`).
        crate::crafts::register(app);
        // Social pass (protocol 0037, docs/design/social.md): `groups::GroupsRequest`, `groups::GroupsSync`,
        // the replicated `groups::Nameplate`.
        crate::groups::register(app);
        // Room of Requirement decorating (protocol 0038): `ror::RorRequest`, `ror::RorSync`.
        crate::ror::register(app);
        // Server plugins (docs/design/plugins.md §13-14): plugin UI, text chat, property sync.
        app.register_message::<crate::plugin_ui::PluginUi>().add_direction(NetworkDirection::ServerToClient);
        app.register_message::<crate::plugin_ui::UiEvent>().add_direction(NetworkDirection::ClientToServer);
        app.register_message::<crate::plugin_ui::ChatSend>().add_direction(NetworkDirection::ClientToServer);
        app.register_message::<crate::plugin_ui::ChatLine>().add_direction(NetworkDirection::ServerToClient);
        app.register_message::<crate::plugin_ui::ChatComplete>().add_direction(NetworkDirection::ClientToServer);
        app.register_message::<crate::plugin_ui::ChatCompletions>().add_direction(NetworkDirection::ServerToClient);
        app.register_message::<crate::plugin_ui::PropertySync>().add_direction(NetworkDirection::ServerToClient);
        // Content packs (protocol 003d, docs/design/content-packs.md §5.4).
        app.register_message::<crate::packs::PackSync>().add_direction(NetworkDirection::ServerToClient);
        app.register_message::<crate::packs::PackAudio>().add_direction(NetworkDirection::ServerToClient);
        app.component::<crate::packs::PackProp>().replicate();

        app.component::<PlayerName>().replicate();
        // M09: `NetState` is the per-tick body state on the wire; `NetLoco` is rebuilt from it.
        app.component::<NetState>().replicate();
        app.component::<Appearance>().replicate();
        app.component::<WorldObjectId>().replicate();
        app.component::<InteractState>().replicate();
        app.component::<NetLocked>().replicate();
        app.component::<crate::utility::LumosLit>().replicate();
        app.component::<crate::utility::Follower>().replicate();
        app.component::<Npc>().replicate();
        app.component::<NpcSpeech>().replicate();
        app.component::<FlooFx>().replicate();
        app.component::<PlayerWorld>().replicate();
        app.component::<DungeonFx>().replicate();
        app.component::<Transit>().replicate();
        // Spell ↔ world interactions (docs/design/spell-world-interactions.md).
        app.component::<crate::worldfx::WorldReact>().replicate();
        app.component::<crate::worldfx::WorldPatch>().replicate_once();
        // NPC schedules & ambient life (docs/design/ambient-life.md): the Grand Staircase.
        app.component::<crate::ambient::StairPhase>().replicate();
        // M4b enemies & wildlife (crate::enemy).
        app.component::<crate::enemy::Creature>().replicate_once();
        app.component::<crate::enemy::CreatureState>().replicate();
        app.component::<crate::vignette::VignetteActor>().replicate_once();
        app.component::<crate::flykeys::FlyingKey>().replicate();

        // Physics state: replicated to everyone in range, predicted (with rollback)
        // only on the owning client. Tolerances keep float-spring noise from
        // triggering a rollback every packet; real divergence is far larger.
        app.component::<Position>()
            .replicate()
            .predict()
            .with_rollback_condition(|c: &Position, p: &Position| c.0.distance(p.0) > 0.02);
        app.component::<Rotation>()
            .replicate()
            .predict()
            .with_rollback_condition(|c: &Rotation, p: &Rotation| c.angle_between(*p) > ROTATION_ROLLBACK_RAD);
        app.component::<LinearVelocity>()
            .replicate()
            .predict()
            .with_rollback_condition(|c: &LinearVelocity, p: &LinearVelocity| c.0.distance(p.0) > 0.3);
        app.component::<AngularVelocity>()
            .replicate()
            .predict()
            .with_rollback_condition(|c: &AngularVelocity, p: &AngularVelocity| c.0.distance(p.0) > 1.0);
        // Stuck recovery (crate::movement::Stuck): predicted so a free-up lands on the same tick
        // on both sides. Only the counter is on the wire; a few ticks apart is no reason to replay.
        app.component::<crate::movement::Stuck>()
            .replicate()
            .predict()
            .with_rollback_condition(|c: &crate::movement::Stuck, p: &crate::movement::Stuck| c.ticks.abs_diff(p.ticks) > 10);

        // M6 combat (docs/design/M6-spells-pvp.md; rules in `crate::combat`).
        app.add_channel::<CombatChannel>(ChannelSettings {
            mode: ChannelMode::UnorderedReliable(ReliableSettings::default()),
            priority: 5.0,
            ..default()
        })
        .add_direction(NetworkDirection::Bidirectional);
        app.register_message::<CastSpell>().add_direction(NetworkDirection::ClientToServer);
        app.register_message::<CastResult>().add_direction(NetworkDirection::ServerToClient);
        app.register_message::<SpellFx>().add_direction(NetworkDirection::ServerToClient);
        // Combat feel (docs/design/combat-feel.md): HL's four spell sets.
        app.register_message::<crate::combat::SetLoadout>().add_direction(NetworkDirection::ClientToServer);
        app.register_message::<crate::combat::LoadoutSync>().add_direction(NetworkDirection::ServerToClient);
        // PvP consent (protocol 0032): open / close duelling.
        app.register_message::<crate::combat::SetDuelFlag>().add_direction(NetworkDirection::ClientToServer);
        app.component::<PlayerId>().replicate_once();
        app.component::<Vitals>().replicate();
        app.component::<CombatState>().replicate();
        app.component::<Cooldowns>().replicate();
        app.component::<Projectile>().replicate_once();

        // M3b flight state (crate::flight): predicted with rollback like the body.
        // WP-FL7 (flight-rendering.md J3): the yaw is a spring toward the replicated input yaw, so
        // a small difference with matching speeds is a late-input artefact that converges on
        // its own (and any real divergence shows in Position within a tick or two). It used to
        // roll back at 0.05 rad, unwrapped: a flyer heading across +-180 deg mispredicted every
        // tick. Now wrapped, at 0.15 rad.
        app.component::<Flight>().replicate().predict().with_rollback_condition(|c: &Flight, p: &Flight| {
            c.mode != p.mode
                || (c.forward - p.forward).abs() > 0.3
                || (c.vertical - p.vertical).abs() > 0.3
                || (c.lateral - p.lateral).abs() > 0.3
                || ((c.yaw - p.yaw + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI).abs() > FLIGHT_YAW_ROLLBACK_RAD
        });

        app.add_systems(
            FixedUpdate,
            (apply_net_input, gate_combat_input, block_flight)
                .chain()
                .before(FlightSystems)
                .before(TnuaUserControlsSystems),
        )
        .add_systems(
            FixedPostUpdate,
            (hover_lifted, enforce_speed_caps)
                .chain()
                .after(PhysicsSystems::StepSimulation)
                .before(PhysicsSystems::Writeback),
        )
        // Spell gameplay (2026-10-15): while a spell moves a body (Levioso's float, an Accio pull,
        // a Depulso / Flipendo / Descendo flight) its controller's motor is off, so the walk's
        // braking and the float spring don't eat the motion (`combat.spell_motion_owns_body`).
        .add_systems(
            FixedUpdate,
            spell_motion_owns_body
                .after(bevy_tnua::prelude::TnuaPipelineSystems::Logic)
                .before(bevy_tnua::prelude::TnuaPipelineSystems::Motors),
        );
    }
}

/// Unordered reliable channel for casts, cast results and spell events.
pub struct CombatChannel;

/// Stunned / knocked-out characters don't move (keeping their facing), a dodge on cooldown
/// doesn't start, and an `ArrestoMomentum`-equivalent slow cuts ground movement to
/// [`crate::combat::SLOW_FACTOR`] (roadmap item 7): applied to the input on the server and in
/// client prediction alike, from the replicated [`CombatState`] / [`Cooldowns`].
pub fn gate_combat_input(timeline: Res<LocalTimeline>, mut q: Query<(&mut PlayerInput, &CombatState, Option<&Cooldowns>)>) {
    let tick = timeline.tick().0;
    for (mut input, state, cd) in &mut q {
        if state.stunned(tick) {
            if input.move_dir != Vec2::ZERO || input.jump || input.dodge || input.protego || input.sprint {
                // (`neutral` keeps the broom / mount press counters: zeroing one reads as a press.)
                *input = input.neutral();
            }
        } else {
            if input.dodge && cd.is_some_and(|c| c.dodge_ready > tick) {
                input.dodge = false;
            }
            if state.slowed(tick) && input.move_dir != Vec2::ZERO {
                input.move_dir *= crate::combat::SLOW_FACTOR.get();
                input.sprint = false;
            }
        }
    }
}

/// Combat feel: a body held by Levioso (or arrested by Arresto Momentum, G03) hangs in the air
/// (falls no faster than [`crate::combat::LIFT_HOVER_FALL`]) for the combo window, on the server
/// and in the owner's prediction alike (from the replicated [`CombatState`]).
///
/// Spell gameplay (2026-10-15, `combat.levioso_float`): a levitated body floats like HL's
/// `ABL_Levitated_Start` → `_Loop` — it rises to [`crate::combat::LEVIOSO_HEIGHT`] above where it
/// was hit over [`crate::combat::LEVIOSO_RISE_SECS`] and hangs there, bobbing, held in place, for
/// the whole hold ([`levitate_step`]); then gravity takes it (HL `ABL_Levitated_Land`).
fn hover_lifted(timeline: Res<LocalTimeline>, mut q: Query<(&CombatState, &mut LinearVelocity, Option<&Position>), With<Character>>) {
    let tick = timeline.tick().0;
    let float = crate::combat::LEVIOSO_FLOAT.get();
    for (st, mut v, pos) in &mut q {
        if float
            && st.lifted(tick)
            && !st.knocked_out(tick)
            && let Some(p) = pos
        {
            let nv = levitate_step(st, tick, p.0.y, v.0);
            if nv != v.0 {
                v.0 = nv;
            }
            continue;
        }
        if (st.lifted(tick) || st.arrested(tick)) && v.y < crate::combat::LIFT_HOVER_FALL.get() {
            v.y = crate::combat::LIFT_HOVER_FALL.get();
        }
        let vy = descendo_step(st, tick, v.y);
        if vy != v.y {
            v.y = vy;
        }
    }
}

/// HL Descendo on a grounded target (2026-10-15): the server throws it up
/// ([`crate::combat::DESCENDO_POP_SPEED`]); once [`crate::combat::DESCENDO_POP_SECS`] have passed
/// in the knock-back, the slam takes over (Descendo's table `up`, downwards), on the server and in
/// the owner's prediction alike. Anything else: `vy` unchanged.
pub fn descendo_step(st: &CombatState, tick: u32, vy: f32) -> f32 {
    if st.react_spell != crate::combat::Spell::Descendo as u8 || !st.knocked_back(tick) || st.knocked_out(tick) {
        return vy;
    }
    let pop = (crate::combat::DESCENDO_POP_SECS.get() * crate::movement::TICK_HZ as f32).round() as u32;
    if tick < st.react_since.saturating_add(pop) {
        return vy;
    }
    let slam = match crate::combat::Spell::Descendo.def().effect {
        crate::combat::Effect::Push { up, .. } if up < 0.0 => up,
        _ => return vy,
    };
    vy.min(slam)
}

/// One tick of a levitated body's float: the velocity that holds it on HL's float curve
/// ([`crate::combat::levitate_offset`] above [`CombatState::lift_y`]), horizontal drift damped
/// (HL `BP_LeviosoSpell.LinearDamping` 1.5 keeps the body where it was lifted).
pub fn levitate_step(st: &CombatState, tick: u32, y: f32, v: Vec3) -> Vec3 {
    let t = tick.saturating_sub(st.control_since) as f32 / crate::movement::TICK_HZ as f32;
    let target = st.lift_y + crate::combat::levitate_offset(t, 0.0);
    let damp = 1.0 - (1.5 / crate::movement::TICK_HZ as f32);
    Vec3::new(v.x * damp, crate::combat::levitate_vy(y, target), v.z * damp)
}

/// Spell gameplay: zeroes the character controller's motor of a body a spell is moving
/// (levitated, pulled, knocked back / slammed), on the server and in the owner's prediction.
fn spell_motion_owns_body(timeline: Res<LocalTimeline>, mut q: Query<(&CombatState, &mut bevy_tnua::TnuaMotor), With<Character>>) {
    if !crate::combat::SPELL_MOTION_OWNS_BODY.get() {
        return;
    }
    let tick = timeline.tick().0;
    for (st, mut m) in &mut q {
        if !st.knocked_out(tick) && (st.lifted(tick) || st.knocked_back(tick)) {
            m.lin = bevy_tnua::TnuaVelChange::ZERO;
            m.ang = bevy_tnua::TnuaVelChange::ZERO;
        }
    }
}

/// Knocked-out characters fall off their broom (and can't mount): the flight
/// module lands anyone whose [`FlightBlocked`] is set.
pub fn block_flight(mut commands: Commands, timeline: Res<LocalTimeline>, q: Query<(Entity, &CombatState, Option<&FlightBlocked>)>) {
    let tick = timeline.tick().0;
    for (e, st, blocked) in &q {
        let b = st.knocked_out(tick);
        if blocked.map(|x| x.0) != Some(b) {
            commands.entity(e).insert(FlightBlocked(b));
        }
    }
}

/// Horizontal cap: above the dodge roll (10 m/s) and the push/pull effects;
/// sprint is 5.8 (ARCHITECTURE §4 validation).
pub const MAX_GROUND_SPEED: f32 = 12.0;
/// Upward cap (a full jump leaves the ground at ~5 m/s).
pub const MAX_RISE_SPEED: f32 = 10.0;
/// HL's fall cap, 2000 uu/s.
pub const MAX_FALL_SPEED: f32 = 20.0;

/// Networked play only (server and the predicting client alike, so they agree):
/// clamps character velocities to HL's caps after each physics step. Walking is
/// never affected; what it stops is a physics blow-up (e.g. the float spring of a
/// capsule wedged in a thin foliage trimesh) turning into a 100 m launch.
fn enforce_speed_caps(timeline: Res<LocalTimeline>, mut q: Query<(&mut LinearVelocity, Option<&Flight>, Option<&CombatState>), With<Character>>) {
    let tick = timeline.tick().0;
    for (mut v, flight, st) in &mut q {
        // M3b: flying, the integrator caps each axis; this bounds the total.
        if flight.is_some_and(|f| f.flying()) {
            if v.length() > MAX_FLIGHT_SPEED {
                v.0 = v.0.clamp_length_max(MAX_FLIGHT_SPEED);
            }
            continue;
        }
        let h = Vec2::new(v.x, v.z);
        let (hl, y) = (h.length(), v.y);
        // Spell gameplay: a body a Force spell sends flying may go at HL's `MaxVelocity`.
        let cap = if st.is_some_and(|st| st.knocked_back(tick)) { MAX_GROUND_SPEED.max(crate::combat::KNOCK_MAX_SPEED.get()) } else { MAX_GROUND_SPEED };
        if hl > cap || !(-MAX_FALL_SPEED..=MAX_RISE_SPEED).contains(&y) {
            let h = if hl > cap { h * (cap / hl) } else { h };
            v.0 = Vec3::new(h.x, y.clamp(-MAX_FALL_SPEED, MAX_RISE_SPEED), h.y);
        }
    }
}

// ---------------------------------------------------------------------------
// Bandwidth accounting
// ---------------------------------------------------------------------------

/// Wire bytes of one link (netcode-encrypted payloads, i.e. everything but the
/// UDP/IP headers). Insert on a link entity; [`TrafficPlugin`] counts.
#[derive(Component, Default, Debug, Clone, Copy)]
pub struct LinkTraffic {
    pub bytes_in: u64,
    pub bytes_out: u64,
    pub packets_in: u64,
    pub packets_out: u64,
}

/// Counts [`LinkTraffic`] between the transport and the connection layer.
pub struct TrafficPlugin;

impl Plugin for TrafficPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(PreUpdate, count_rx.after(LinkSystems::Receive).before(ConnectionSystems::Receive))
            .add_systems(PostUpdate, count_tx.after(ConnectionSystems::Send).before(LinkSystems::Send));
    }
}

fn count_rx(mut q: Query<(&mut Link, &mut LinkTraffic)>) {
    for (mut link, mut t) in &mut q {
        let n = link.recv.len();
        for _ in 0..n {
            let Some(p) = link.recv.pop() else { break };
            t.bytes_in += p.len() as u64;
            t.packets_in += 1;
            link.recv.push_raw(p);
        }
    }
}

fn count_tx(mut q: Query<(&mut Link, &mut LinkTraffic)>) {
    for (mut link, mut t) in &mut q {
        let n = link.send.len();
        for _ in 0..n {
            let Some(p) = link.send.pop() else { break };
            t.bytes_out += p.len() as u64;
            t.packets_out += 1;
            link.send.push(p);
        }
    }
}

/// Networked input → the movement controller's `PlayerInput`, every fixed tick
/// (also during rollback replay, where lightyear restores the historic input).
pub fn apply_net_input(mut q: Query<(&ActionState<PlayerInput>, &mut PlayerInput)>) {
    let clean = sanitise_inputs();
    for (net, mut input) in &mut q {
        let mut next = net.0.clone();
        if clean {
            sanitise_input(&mut next);
        }
        if *input != next {
            *input = next;
        }
    }
}

/// Server hardening (2026-10-30): a non-finite yaw / pitch / move direction (a forged or corrupt
/// input) would NaN the body it drives; it is zeroed instead, the same on both sides so prediction
/// agrees. Returns true when anything was changed. `OPENHL_INPUT_SANITISE=0`: copied as sent.
pub fn sanitise_input(i: &mut PlayerInput) -> bool {
    let bad = !i.yaw.is_finite() || !i.pitch.is_finite() || !i.move_dir.is_finite();
    if bad {
        if !i.yaw.is_finite() {
            i.yaw = 0.0;
        }
        if !i.pitch.is_finite() {
            i.pitch = 0.0;
        }
        if !i.move_dir.is_finite() {
            i.move_dir = Vec2::ZERO;
        }
    }
    bad
}

fn sanitise_inputs() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("OPENHL_INPUT_SANITISE").is_ok_and(|v| v.trim() == "0"))
}

#[cfg(test)]
mod netstate_tests {
    use super::*;

    /// M09: a walking body's wire state stays ~25 bytes, and every rotation round-trips.
    #[test]
    fn wire_state_is_compact() {
        let loco = NetLoco { tick: 3_000_000, grounded: true, ..default() };
        let st = NetState::encode(&loco, Vec3::new(120.5, 53.0, -310.25), Quat::from_rotation_y(2.0), Vec3::new(4.2, 0.0, -2.1));
        let n = postcard::to_allocvec(&st).unwrap().len();
        assert!(n <= 24, "{n} bytes"); // 4 tick + 9 pos + 3 yaw + 5 vel + flags + anim tag
        let flying = NetLoco { mode: MoveMode::Broom, bank: 0.4, pitch: -0.1, ..loco };
        let f = NetState::encode(&flying, Vec3::ZERO, Quat::IDENTITY, Vec3::ZERO);
        assert_eq!(f.loco(), NetLoco { bank: 0.4, pitch: -0.1, ..flying });
        assert_eq!(postcard::from_bytes::<NetState>(&postcard::to_allocvec(&st).unwrap()).unwrap(), st);
        for q in [Quat::from_rotation_y(-3.1), Quat::from_rotation_y(0.0), Quat::from_rotation_x(0.3) * Quat::from_rotation_y(1.0), Quat::from_rotation_z(-1.2)] {
            assert!(NetState::encode(&loco, Vec3::ZERO, q, Vec3::ZERO).rotation().angle_between(q) < 1e-3, "{q:?}");
        }
    }
}

#[cfg(test)]
mod sanitise_tests {
    use super::*;

    /// A NaN / infinite yaw, pitch or move direction is zeroed; a finite input is untouched.
    #[test]
    fn non_finite_inputs_are_zeroed() {
        let mut ok = PlayerInput { yaw: 1.0, pitch: -0.2, move_dir: Vec2::new(0.0, 1.0), ..default() };
        let before = ok.clone();
        assert!(!sanitise_input(&mut ok));
        assert_eq!(ok, before);
        let mut bad = PlayerInput { yaw: f32::NAN, pitch: f32::INFINITY, move_dir: Vec2::new(f32::NAN, 1.0), ..default() };
        assert!(sanitise_input(&mut bad));
        assert_eq!((bad.yaw, bad.pitch, bad.move_dir), (0.0, 0.0, Vec2::ZERO));
    }
}

#[cfg(test)]
mod shutdown_tests {
    use super::*;

    #[test]
    fn shutdown_notice_round_trips() {
        for restarting in [false, true] {
            for message in ["", "back in 5 minutes"] {
                let s = ServerShutdown { restarting, message: message.into() };
                let n = s.notice();
                assert!(!n.kicked, "a shutdown is not a kick (the client must not exit the game)");
                assert_eq!(ServerShutdown::from_notice(&n), Some(s));
            }
        }
        assert_eq!(ServerShutdown { restarting: true, message: "soon".into() }.player_text(), "The server is restarting. soon");
        assert_eq!(ServerShutdown::from_notice(&ServerNotice { text: "[server] hi".into(), kicked: false }), None);
        assert_eq!(travel_refusal(&ServerShutdown { restarting: false, message: String::new() }.player_text()), None);
    }
}

#[cfg(test)]
mod spell_motion_tests {
    use super::*;

    /// Spell gameplay: the levitation and motor-handoff systems initialise.
    #[test]
    fn spell_motion_systems_initialise() {
        let mut w = World::new();
        let mut a = IntoSystem::into_system(hover_lifted);
        a.initialize(&mut w);
        let mut b = IntoSystem::into_system(spell_motion_owns_body);
        b.initialize(&mut w);
        let mut c = IntoSystem::into_system(enforce_speed_caps);
        c.initialize(&mut w);
    }

    /// A levitated body hit while standing rises to the float and is held there.
    #[test]
    fn levitate_step_rises_and_holds() {
        let st = CombatState { control_spell: crate::combat::Spell::Levioso as u8, control_since: 100, control_until: 100 + 480, lift_y: 0.0, ..default() };
        let (mut y, mut v) = (0.0f32, Vec3::ZERO);
        for t in 100..400 {
            v = levitate_step(&st, t, y, v);
            y += v.y / crate::movement::TICK_HZ as f32;
        }
        assert!((y - crate::combat::LEVIOSO_HEIGHT.get()).abs() < 0.15, "{y}");
    }
}


#[cfg(test)]
mod descendo_tests {
    use super::*;
    use crate::combat::{Spell, ticks};

    /// HL Descendo on a grounded body: rising through the pop, slammed after
    /// `combat.descendo_pop_secs`, untouched outside its knock-back or for other spells.
    #[test]
    fn descendo_pops_then_slams() {
        let st = CombatState { react_spell: Spell::Descendo as u8, react_since: 1000, react_until: 1000 + ticks(2.0), knock_until: 1000 + ticks(0.9), stun_until: 1000 + ticks(2.0), ..default() };
        let slam = match Spell::Descendo.def().effect {
            crate::combat::Effect::Push { up, .. } => up,
            _ => unreachable!(),
        };
        assert_eq!(descendo_step(&st, 1001, 10.0), 10.0, "the pop keeps rising");
        let after = 1000 + ticks(crate::combat::DESCENDO_POP_SECS.get()) + 1;
        assert_eq!(descendo_step(&st, after, 6.0), slam);
        assert_eq!(descendo_step(&st, after, slam - 3.0), slam - 3.0, "never slows a faster fall");
        assert_eq!(descendo_step(&st, 1000 + ticks(1.0), 6.0), 6.0, "after the knock-back");
        let other = CombatState { react_spell: Spell::Depulso as u8, ..st };
        assert_eq!(descendo_step(&other, after, 6.0), 6.0);
    }
}
