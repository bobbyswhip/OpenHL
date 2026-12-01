//! In-process combat integration tests (combat agent, 2026-10-30; docs/design/combat-feel.md §10):
//! the real `ServerCombatPlugin` systems (cast validation and cooldowns, projectiles and their
//! lag-compensated sweeps, the hit gate, apply, `combat_tick`'s KO / respawn) under lightyear's
//! server plugins and avian, on a flat floor, with scripted bots. No network link, no client: the
//! server's own cast path (`ServerCasts`, which the enemy AI uses) carries every bot's spells, and
//! enemy strikes go through `MeleeHits` exactly as the enemy brain sends them.
//!
//! The poachers carry HL's numbers (`PhoenixGameData.sqlite`, cache 20773316, × 0.5 = our 100-hp
//! scale): `NPCLevelScaling.Health` 90 → 45 hp; `EnemyDefenseParams.DefenseLevel` grunt none,
//! soldier `TypeA` (yellow), mage `TypeB` (purple); `EnemyAttackData` grunt `SmAtk_DW_Poacher`
//! `Dmg2_Small_1Low` 35 → 17.5 (a Basic Cast bolt), soldier `CloseAtk_DW_Poacher` `Dmg4_Large_1Low`
//! 75 → 37.5 (melee, `UnblockableByPlayer` 1), mage `LgAtk_DW_Poacher` `Dmg3_Moderate_1Low` 55 → 27.5
//! (a red Confringo).

use std::time::Duration;

use bevy::{asset::AssetPlugin, state::app::StatesPlugin, time::TimeUpdateStrategy};
use shared::{
    enemy::{CREATURE_ID_TAG, Creature, Faction, HitBody},
    net::{PlayerName, PlayerWorld},
};

use super::*;

const HZ: f32 = TICK_HZ as f32;
/// HL `NPCLevelScaling.Health` 90 for every `DW_Poacher_*` grunt / soldier / mage, × 0.5.
const POACHER_HP: f32 = 45.0;
const GRUNT_BOLT: f32 = 35.0 * 0.5;
const SOLDIER_CLOSE: f32 = 75.0 * 0.5;
const MAGE_LARGE: f32 = 55.0 * 0.5;

struct Sim {
    app: App,
    next_cast: u32,
}

impl Sim {
    fn new() -> Sim {
        Sim::build(false)
    }

    /// rc94 locomotion stage 5: with the shared movement stack too (bodies get their capsule,
    /// controller and the knock-back / lift / pull motion integrates), for displacement measurements.
    fn with_movement() -> Sim {
        Sim::build(true)
    }

    fn build(movement: bool) -> Sim {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, TransformPlugin, AssetPlugin::default(), StatesPlugin));
        app.init_asset::<Mesh>();
        app.add_plugins(PhysicsPlugins::default());
        if movement {
            app.add_plugins(shared::movement::MovementPlugin);
        }
        app.add_plugins(lightyear::prelude::server::ServerPlugins { tick_duration: Duration::from_secs_f64(1.0 / TICK_HZ) });
        app.add_plugins(shared::net::ProtocolPlugin);
        app.add_plugins(ServerCombatPlugin);
        // One fixed tick per update, whatever the wall clock does.
        app.insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs_f64(1.0 / TICK_HZ)));
        app.world_mut().spawn(Server::default());
        app.world_mut().spawn((Name::new("Floor"), RigidBody::Static, Collider::half_space(Vec3::Y)));
        app.finish();
        app.cleanup();
        app.update();
        Sim { app, next_cast: 1 }
    }

    fn tick(&self) -> u32 {
        self.app.world().resource::<LocalTimeline>().tick().0
    }

    fn step(&mut self, n: u32) {
        for _ in 0..n {
            self.app.update();
        }
    }

    fn secs(&mut self, s: f32) {
        self.step((s * HZ).round() as u32);
    }

    /// A player at `feet` facing `face` (a world point).
    fn player(&mut self, name: &str, id: u64, feet: Vec3, face: Vec3) -> Entity {
        let pos = feet + Vec3::Y * FLOAT_HEIGHT;
        let rot = Quat::from_rotation_y(f32::atan2(-(face.x - feet.x), -(face.z - feet.z)));
        self.app
            .world_mut()
            .spawn((
                Name::new(name.to_owned()),
                ServerPlayer { link: Entity::PLACEHOLDER, peer: PeerId::Netcode(id), placed: true, spawned_at: 0.0, cell: None },
                Character,
                PlayerName(name.into()),
                PlayerInput::default(),
                PlayerWorld::Overland,
                Position(pos),
                Rotation(rot),
                LinearVelocity::ZERO,
                Transform::from_translation(pos).with_rotation(rot),
            ))
            .id()
    }

    /// A poacher (HL `DW_Poacher_*`) with its coloured shield type (`SHIELD_*`, 0 = none).
    fn poacher(&mut self, def: &str, n: u64, feet: Vec3, shield: u8) -> Entity {
        let pos = feet + Vec3::Y * FLOAT_HEIGHT;
        // Facing the player at the origin (the brain turns to its target; Protego is frontal).
        let rot = Quat::from_rotation_y(f32::atan2(feet.x, feet.z));
        let mut e = self.app.world_mut().spawn((
            Name::new(def.to_owned()),
            Character,
            PlayerName(def.replace("DW_", "").replace('_', " ")),
            PlayerInput::default(),
            Position(pos),
            Rotation(rot),
            LinearVelocity::ZERO,
            // (avian keeps Position / Rotation in step with the Transform: set both.)
            Transform::from_translation(pos).with_rotation(rot),
            Creature { kind: "darkwizard".into(), def: def.into(), variant: 0, hostile: true, level: 1, max_hp: POACHER_HP },
            Faction::DarkWizards,
            HitBody::default(),
        ));
        e.insert(creature_combat(CREATURE_ID_TAG | n, POACHER_HP, shield));
        if shield != 0 {
            e.insert((ShieldDeflects { limit: 4, count: 0 }, PlayerInput { protego: true, ..default() }));
        }
        e.id()
    }

    fn id(&self, e: Entity) -> u64 {
        self.app.world().get::<PlayerId>(e).expect("PlayerId").0
    }
    fn pos(&self, e: Entity) -> Vec3 {
        self.app.world().get::<Position>(e).expect("Position").0
    }
    fn hp(&self, e: Entity) -> f32 {
        self.app.world().get::<Vitals>(e).expect("Vitals").hp
    }
    fn st(&self, e: Entity) -> CombatState {
        *self.app.world().get::<CombatState>(e).expect("CombatState")
    }
    fn st_mut(&mut self, e: Entity) -> Mut<'_, CombatState> {
        self.app.world_mut().get_mut::<CombatState>(e).expect("CombatState")
    }
    fn input(&mut self, e: Entity) -> Mut<'_, PlayerInput> {
        self.app.world_mut().get_mut::<PlayerInput>(e).expect("PlayerInput")
    }

    /// `caster` casts `spell` at `target`'s chest through the server's own cast path, with
    /// `flags` (red) and `damage` (an enemy attack's HL damage). Returns the cast id.
    fn cast(&mut self, caster: Entity, spell: Spell, target: Entity, flags: u8, damage: Option<f32>) -> u32 {
        let from = cast_origin(self.pos(caster), self.pos(target) - self.pos(caster));
        let dir = (self.pos(target) + Vec3::Y * 0.35 - from).normalize();
        let id = self.next_cast;
        self.next_cast += 1;
        let tick = self.tick();
        let mut casts = self.app.world_mut().resource_mut::<ServerCasts>();
        casts.0.push((caster, CastSpell { spell, cast_id: id, aim_dir: dir, view_tick: tick, target: 0 }));
        casts.flag(caster, id, flags);
        if let Some(d) = damage {
            casts.damage(caster, id, d);
        }
        id
    }

    /// An enemy melee strike landing now (the brain's hit frame).
    fn strike(&mut self, attacker: Entity, target: Entity, damage: f32, unblockable: bool) {
        self.app.world_mut().resource_mut::<MeleeHits>().0.push(MeleeHit { attacker, target, damage, unblockable, shove: 0.0, origin: None });
    }

    /// Steps until `cond` holds (at most `max_secs`); the ticks it took.
    fn until(&mut self, max_secs: f32, mut cond: impl FnMut(&Sim) -> bool) -> Option<u32> {
        let start = self.tick();
        for _ in 0..(max_secs * HZ) as u32 {
            if cond(self) {
                return Some(self.tick() - start);
            }
            self.app.update();
        }
        cond(self).then(|| self.tick() - start)
    }

    /// Moves a body (Position and the Transform avian syncs it from).
    fn teleport(&mut self, e: Entity, pos: Vec3) {
        self.app.world_mut().get_mut::<Position>(e).expect("pos").0 = pos;
        self.app.world_mut().get_mut::<Transform>(e).expect("tf").translation = pos;
    }

    fn set_view_delay(&mut self, e: Entity, ticks: u32) {
        self.app.world_mut().get_mut::<CombatPriv>(e).expect("CombatPriv").view_delay = ticks;
    }
}

/// The harness runs: lightyear's timeline ticks once per update and the combat plugin's systems
/// initialise and run together (B0001 for the whole plugin, not system by system).
#[test]
fn harness_ticks_and_runs_the_plugin() {
    let mut sim = Sim::new();
    let t0 = sim.tick();
    sim.step(30);
    assert_eq!(sim.tick() - t0, 30, "one fixed tick per update");
    let p = sim.player("Ada", 1, Vec3::ZERO, Vec3::NEG_Z);
    sim.step(2);
    assert_eq!(sim.hp(p), MAX_HEALTH.get(), "the spawn observer gave the player its combat components");
}

/// Scripted 1 v 3 against HL poachers: crowd control per victim class, coloured shields broken by
/// their colour, HL's own enemy damage on bolts (red through Protego), a dodge through a red melee
/// strike, a melee strike that lands, a perfect parry, combos, and every poacher knocked out.
#[test]
fn one_v_three_poachers() {
    // (Serialised with the other harness runs: the TTK run flips the damage table.)
    let _serial = super::consent_mode(false);
    let mut sim = Sim::new();
    let me = sim.player("Ada", 1, Vec3::ZERO, Vec3::new(0.0, 0.0, -10.0));
    // Spread so no one stands on another's line of fire.
    let grunt = sim.poacher("DW_Poacher_Grunt", 1, Vec3::new(-8.0, 0.0, -10.0), 0);
    let soldier = sim.poacher("DW_Poacher_Soldier", 2, Vec3::new(0.0, 0.0, -3.0), SHIELD_A);
    let mage = sim.poacher("DW_Poacher_Mage", 3, Vec3::new(8.0, 0.0, -12.0), SHIELD_B);
    sim.step(2);
    sim.set_view_delay(me, 8);
    let mut taken = 0.0;

    // The grunt's bolt (HL `SmAtk` 17.5, not Basic Cast's 10) lands on an unshielded player.
    sim.cast(grunt, Spell::BasicCast, me, 0, Some(GRUNT_BOLT));
    sim.until(1.0, |s| s.hp(me) < MAX_HEALTH.get()).expect("the grunt's bolt lands");
    assert!((MAX_HEALTH.get() - sim.hp(me) - GRUNT_BOLT).abs() < 0.01, "HL damage {GRUNT_BOLT}, got {}", MAX_HEALTH.get() - sim.hp(me));
    taken += GRUNT_BOLT;

    // The soldier's red close attack: a dodge (i-frames) as the swing lands evades it, even though
    // the strike was judged a view delay late (`combat.melee_view_delay`).
    sim.strike(soldier, me, SOLDIER_CLOSE, true);
    sim.step(3);
    sim.input(me).dodge = true;
    sim.step(1);
    sim.input(me).dodge = false;
    sim.secs(0.5);
    assert!((MAX_HEALTH.get() - taken - sim.hp(me)).abs() < 0.01, "the dodge (pressed 3 ticks after the hit frame, inside the view delay) evades it");

    // A second strike, no dodge: it lands for HL's 37.5, red goes through a raised Protego.
    sim.secs(1.0);
    sim.input(me).protego = true;
    sim.step(2);
    sim.strike(soldier, me, SOLDIER_CLOSE, true);
    sim.secs(0.4);
    taken += SOLDIER_CLOSE;
    assert!((MAX_HEALTH.get() - taken - sim.hp(me)).abs() < 0.01, "red melee is unblockable: hp {}", sim.hp(me));

    // A blockable strike against a Protego raised just before it lands: a perfect parry, the
    // attacker staggers and the Stupefy counter opens.
    sim.input(me).protego = false;
    sim.secs(0.5);
    sim.strike(soldier, me, SOLDIER_CLOSE, false);
    sim.step(4);
    sim.input(me).protego = true;
    sim.secs(0.3);
    assert!((MAX_HEALTH.get() - taken - sim.hp(me)).abs() < 0.01, "a blocked strike does no damage");
    let tick = sim.tick();
    assert!(sim.st(me).counter_open(tick), "a blocked strike opens the counter");
    assert!(sim.st(soldier).stunned(tick), "a perfect parry staggers the attacker");
    sim.input(me).protego = false;
    sim.step(1);

    // The mage's large attack: a red Confringo through Protego, at HL's 27.5 (+ no blast on us).
    sim.input(me).protego = true;
    sim.step(2);
    let before = sim.hp(me);
    sim.cast(mage, Spell::Confringo, me, Projectile::UNBLOCKABLE, Some(MAGE_LARGE));
    sim.until(1.0, |s| s.hp(me) < before).expect("the mage's red Confringo lands through Protego");
    assert!((before - sim.hp(me) - MAGE_LARGE).abs() < 0.01, "HL damage {MAGE_LARGE}, got {}", before - sim.hp(me));
    taken += MAGE_LARGE;
    sim.input(me).protego = false;
    sim.step(2);

    // Our turn. Levioso on the (unshielded) grunt: HL `DurationCharacter` 8 s float.
    sim.secs(0.5);
    sim.cast(me, Spell::Levioso, grunt, 0, None);
    sim.until(1.0, |s| s.st(grunt).lifted(s.tick())).expect("Levioso lands");
    let g = sim.st(grunt);
    assert_eq!(g.control_until - g.control_since, ticks(8.0), "Levioso on a humanoid: HL DurationCharacter 8 s");
    // Levioso → Diffindo: a Damage spell on a levitated body is a combo and the float stays (juggle).
    sim.secs(0.4);
    let ghp = sim.hp(grunt);
    sim.cast(me, Spell::Diffindo, grunt, 0, None);
    sim.until(1.5, |s| s.hp(grunt) < ghp).expect("Diffindo lands");
    let diffindo = Spell::Diffindo.def().damage * COMBO_DAMAGE_MUL.get();
    assert!(((ghp - sim.hp(grunt)) - diffindo.min(ghp)).abs() < 0.01, "Levioso → Diffindo is a x{} combo", COMBO_DAMAGE_MUL.get());
    assert!(sim.hp(grunt) <= 0.0 || sim.st(grunt).lifted(sim.tick()), "a Damage combo keeps the float");
    // Basic Casts finish it (the chain's own cooldown paces them).
    for _ in 0..12 {
        if sim.st(grunt).knocked_out(sim.tick()) {
            break;
        }
        sim.cast(me, Spell::BasicCast, grunt, 0, None);
        sim.secs(0.45);
    }
    assert!(sim.st(grunt).knocked_out(sim.tick()) && sim.hp(grunt) <= 0.0, "the grunt is knocked out");

    // The soldier's yellow shield: Basic Cast bounces, Glacius (Control, yellow) breaks it and freezes
    // (HL `DurationCharacter` 10 s), then Confringo shatters the ice (x2).
    sim.secs(0.6);
    // (The parry's stagger cleared its input, as any stun does: its brain raises the shield again.)
    sim.input(soldier).protego = true;
    sim.step(2);
    let shp = sim.hp(soldier);
    sim.cast(me, Spell::BasicCast, soldier, 0, None);
    sim.secs(0.5);
    assert_eq!(sim.hp(soldier), shp, "Basic Cast bounces off a yellow shield");
    assert!(sim.st(soldier).protego);
    sim.cast(me, Spell::Glacius, soldier, 0, None);
    sim.until(1.0, |s| s.st(soldier).controlled_by(s.tick()) == Some(Spell::Glacius)).expect("Glacius breaks the yellow shield and freezes");
    let so = sim.st(soldier);
    assert!(!so.protego, "the yellow shield is broken");
    // (The brain keeps a broken shield down for HL's `RecoverTimeInReaction`.)
    sim.input(soldier).protego = false;
    assert_eq!(so.control_until - so.control_since, ticks(10.0), "Glacius on a humanoid: HL DurationCharacter 10 s");
    sim.secs(0.4);
    let shp = sim.hp(soldier);
    sim.cast(me, Spell::Confringo, soldier, 0, None);
    sim.until(1.0, |s| s.hp(soldier) < shp).expect("Confringo lands");
    assert!(sim.hp(soldier) <= 0.0 || ((shp - sim.hp(soldier)) - Spell::Confringo.def().damage * 2.0).abs() < 0.01, "Glacius → Confringo shatters (x2)");
    for _ in 0..12 {
        if sim.st(soldier).knocked_out(sim.tick()) {
            break;
        }
        sim.cast(me, Spell::BasicCast, soldier, 0, None);
        sim.secs(0.45);
    }
    assert!(sim.st(soldier).knocked_out(sim.tick()), "the soldier is knocked out");

    // The mage's purple shield: Accio (Force, purple) breaks it and pulls it in; Basic Casts finish.
    sim.secs(0.6);
    sim.cast(me, Spell::Accio, mage, 0, None);
    sim.until(1.0, |s| !s.st(mage).protego).expect("Accio breaks the purple shield");
    sim.input(mage).protego = false;
    for _ in 0..14 {
        if sim.st(mage).knocked_out(sim.tick()) {
            break;
        }
        sim.cast(me, Spell::BasicCast, mage, 0, None);
        sim.secs(0.45);
    }
    assert!(sim.st(mage).knocked_out(sim.tick()), "the mage is knocked out");
    // The player took exactly HL's numbers (no regen yet: hit within the regen delay... allow regen).
    assert!(sim.hp(me) >= MAX_HEALTH.get() - taken - 0.01, "damage taken {taken}, hp {}", sim.hp(me));
    assert!(!sim.st(me).knocked_out(sim.tick()));
}

/// Scripted 1 v 1 duel: consent (closed = a bolt passes through, open = it lands), Stupefy's stun,
/// Levioso's HL player duration, a perfect Protego reflecting a bolt, lag compensation, the
/// duelling flag's close delay, then a KO and the infirmary respawn.
#[test]
fn one_v_one_duel() {
    let _consent = super::consent_mode(true);
    let mut sim = Sim::new();
    let a = sim.player("Ada", 1, Vec3::ZERO, Vec3::new(0.0, 0.0, -12.0));
    let b = sim.player("Ben", 2, Vec3::new(0.0, 0.0, -12.0), Vec3::ZERO);
    sim.step(2);
    sim.set_view_delay(b, 8);

    // Consent mode: neither has opened duelling, so A's Basic Cast flies through B (Overland).
    sim.cast(a, Spell::BasicCast, b, 0, None);
    sim.secs(0.5);
    assert_eq!(sim.hp(b), MAX_HEALTH.get(), "no consent, no PvP damage");
    sim.st_mut(a).duel = true;
    sim.st_mut(b).duel = true;
    sim.secs(0.5);

    // Stupefy (slotted): 15 damage and its 2 s stun.
    sim.cast(a, Spell::Stupefy, b, 0, None);
    let t = sim.until(1.0, |s| s.hp(b) < MAX_HEALTH.get()).expect("Stupefy lands");
    assert!(t <= 8, "120 m/s over ~12 m: {t} ticks");
    let st = sim.st(b);
    assert!((MAX_HEALTH.get() - sim.hp(b) - Spell::Stupefy.def().damage).abs() < 0.01);
    assert!(st.stun_until > sim.tick() && st.stun_until - sim.tick() <= ticks(2.0));
    // Its cooldown refuses a recast right away (6 s).
    let before = sim.hp(b);
    sim.secs(2.2);
    sim.cast(a, Spell::Stupefy, b, 0, None);
    sim.secs(0.5);
    assert_eq!(sim.hp(b), before, "Stupefy is on its 6 s cooldown");

    // Levioso on a player: HL `DurationPlayer` 3 s.
    sim.cast(a, Spell::Levioso, b, 0, None);
    sim.until(1.0, |s| s.st(b).lifted(s.tick())).expect("Levioso lands");
    let st = sim.st(b);
    assert_eq!(st.control_until - st.control_since, ticks(3.0), "Levioso on a player: HL DurationPlayer 3 s");
    sim.secs(3.5);
    assert!(!sim.st(b).lifted(sim.tick()));

    // A perfect Protego: raised just before the bolt arrives, it reflects it at A (damage capped).
    let (ahp, bhp) = (sim.hp(a), sim.hp(b));
    sim.cast(a, Spell::BasicCast, b, 0, None);
    sim.step(3);
    sim.input(b).protego = true;
    sim.secs(0.6);
    assert_eq!(sim.hp(b), bhp, "blocked");
    assert!(sim.hp(a) < ahp && ahp - sim.hp(a) <= REFLECT_MAX_DAMAGE.get() + 0.01, "the bolt came back at A: {}", ahp - sim.hp(a));
    sim.input(b).protego = false;
    sim.secs(0.5);

    // Lag compensation: B was on A's line a few ticks ago and has stepped off since; a bolt with
    // that rewind still hits (A aimed at what it saw), one without misses.
    let off = sim.pos(b) + Vec3::new(3.0, 0.0, 0.0);
    let on = sim.pos(b);
    let shoot = |sim: &mut Sim, rewind: u32| {
        let from = cast_origin(sim.pos(a), on - sim.pos(a));
        let dir = (on + Vec3::Y * 0.35 - from).normalize();
        let tick = sim.tick();
        let id = sim.id(a);
        sim.app.world_mut().spawn((Projectile { spell: Spell::BasicCast, caster: id, cast_id: 900 + rewind, origin: from, dir, spawn_tick: tick, rewind, flags: 0, target: 0 }, Replicate::to_clients(NetworkTarget::All)));
    };
    sim.teleport(b, off);
    sim.step(1);
    let bhp = sim.hp(b);
    shoot(&mut sim, 0);
    sim.secs(0.4);
    assert_eq!(sim.hp(b), bhp, "no rewind: B is off the line now");
    // B back on the line for 20 ticks, then off as the shot leaves; with a 12-tick rewind (the
    // shooter's view delay, under the 15-tick cap) its sweep meets B where A saw it.
    sim.teleport(b, on);
    sim.step(20);
    sim.teleport(b, off);
    shoot(&mut sim, 12);
    sim.secs(0.4);
    assert!(sim.hp(b) < bhp, "rewound to the shooter's view, the bolt hits where B was");
    sim.teleport(b, on);
    sim.step(2);

    // B asks to close duelling mid-fight: it waits `combat.pvp_flag_off_secs` after the last hit.
    {
        let tick = sim.tick();
        let mut pv = sim.app.world_mut().get_mut::<CombatPriv>(b).expect("priv");
        assert!(pv.last_pvp > 0 && tick - pv.last_pvp < ticks(2.0), "the PvP hit was stamped");
        pv.duel_close_at = tick;
    }
    sim.secs(1.0);
    assert!(sim.st(b).duel, "still open: a PvP hit less than {} s ago", PVP_FLAG_OFF_SECS.get());
    sim.secs(PVP_FLAG_OFF_SECS.get());
    assert!(!sim.st(b).duel, "closed once the fight cooled down");
    sim.st_mut(b).duel = true;

    // Basic Casts to a KO, then the infirmary 5 s later with full health; the flag survives.
    let mut casts = 0;
    while !sim.st(b).knocked_out(sim.tick()) && casts < 40 {
        sim.cast(a, Spell::BasicCast, b, 0, None);
        sim.secs(0.45);
        casts += 1;
    }
    assert!(sim.st(b).knocked_out(sim.tick()), "B is knocked out after {casts} Basic Casts");
    let woke = sim.until(KO_SECS.get() + 1.0, |s| !s.st(b).knocked_out(s.tick())).expect("B wakes up");
    assert!(woke <= ticks(KO_SECS.get()) + 2);
    sim.step(1);
    assert_eq!(sim.hp(b), MAX_HEALTH.get(), "respawned with full health");
    // (The ward point is dropped onto the floor under it: compare across the ground.)
    assert!(sim.pos(b).xz().distance(INFIRMARY_FEET.xz()) < 5.0, "in the infirmary: {:?}", sim.pos(b));
    assert!(sim.st(b).duel, "the duelling flag survives the respawn");
}

/// Dungeons stay Contested: two closed players in the same dungeon still hurt each other.
#[test]
fn dungeons_stay_contested() {
    let _consent = super::consent_mode(true);
    let mut sim = Sim::new();
    let a = sim.player("Ada", 1, Vec3::ZERO, Vec3::new(0.0, 0.0, -10.0));
    let b = sim.player("Ben", 2, Vec3::new(0.0, 0.0, -10.0), Vec3::ZERO);
    for e in [a, b] {
        sim.app.world_mut().entity_mut(e).insert(PlayerWorld::Dungeon("TestDungeon".into()));
    }
    sim.step(2);
    sim.cast(a, Spell::BasicCast, b, 0, None);
    sim.until(1.0, |s| s.hp(b) < MAX_HEALTH.get()).expect("a Contested hit lands without consent");
}

/// The default (owner 2026-10-06): unrestricted open-world PvP. Two players who never touched the
/// Duelling flag fight in the Overland world, to a KO.
#[test]
fn open_world_ffa_by_default() {
    let _consent = super::consent_mode(false);
    let mut sim = Sim::new();
    let a = sim.player("Ada", 1, Vec3::ZERO, Vec3::new(0.0, 0.0, -10.0));
    let b = sim.player("Ben", 2, Vec3::new(0.0, 0.0, -10.0), Vec3::ZERO);
    sim.step(2);
    assert!(!sim.st(a).duel && !sim.st(b).duel);
    sim.cast(a, Spell::BasicCast, b, 0, None);
    sim.until(1.0, |s| s.hp(b) < MAX_HEALTH.get()).expect("an open-world hit lands without any flag");
    let mut casts = 0;
    while !sim.st(b).knocked_out(sim.tick()) && casts < 40 {
        sim.cast(a, Spell::BasicCast, b, 0, None);
        sim.secs(0.45);
        casts += 1;
    }
    assert!(sim.st(b).knocked_out(sim.tick()), "FFA to a KO");
}

/// One cell of the spell × target matrix: what a single landed cast did.
#[derive(Debug, Clone)]
struct Cell {
    damage: f32,
    statuses: Vec<Status>,
    /// The longest hold it started (s): stun, control, disarm, slow, transform, knock-back.
    hold: f32,
    burning: bool,
}

/// `caster` casts `spell` at `victim` (fresh bodies, full health) and records the hit.
fn land(sim: &mut Sim, caster: Entity, victim: Entity, spell: Spell) -> Option<Cell> {
    let hp0 = sim.hp(victim);
    sim.cast(caster, spell, victim, 0, None);
    sim.until(1.5, |s| s.hp(victim) < hp0 || !s.st(victim).statuses(s.tick()).is_empty())?;
    sim.step(2);
    let tick = sim.tick();
    let st = sim.st(victim);
    let hold = [st.stun_until, st.control_until, st.disarm_until, st.slow_until, st.transformed_until, st.knock_until]
        .into_iter()
        .map(|u| if u > tick { u - tick + 2 } else { 0 })
        .max()
        .unwrap_or(0) as f32
        / HZ;
    Some(Cell { damage: hp0 - sim.hp(victim), statuses: Status::ALL.into_iter().filter(|x| st.has(*x, tick)).collect(), hold, burning: st.burn_until > tick })
}

/// One displacing hit, measured (rc94 locomotion stage 5): the farthest horizontal travel and the
/// highest lift (m) from where the victim stood, and the time (s) until it is free again (no knock,
/// control or stun left) and back on its feet within 0.1 m of the floor.
#[derive(Clone, Copy, Debug)]
struct Move {
    dist: f32,
    lift: f32,
    free: f32,
}

fn displace(sim: &mut Sim, caster: Entity, victim: Entity, spell: Spell) -> Option<Move> {
    let p0 = sim.pos(victim);
    sim.cast(caster, spell, victim, 0, None);
    sim.until(1.5, |s| !s.st(victim).statuses(s.tick()).is_empty() || s.pos(victim).distance(p0) > 0.05)?;
    let (mut dist, mut lift) = (0.0f32, 0.0f32);
    let t0 = sim.tick();
    let mut free = None;
    for _ in 0..(12.0 * HZ) as u32 {
        sim.step(1);
        let p = sim.pos(victim);
        dist = dist.max((p - p0).with_y(0.0).length());
        lift = lift.max(p.y - p0.y);
        let tick = sim.tick();
        let st = sim.st(victim);
        let held = [st.stun_until, st.control_until, st.knock_until].into_iter().any(|u| u > tick);
        if !held && (p.y - p0.y).abs() < 0.1 {
            free = Some((tick - t0) as f32 / HZ);
            break;
        }
    }
    Some(Move { dist, lift, free: free.unwrap_or(f32::INFINITY) })
}

/// Crowd-control displacement / launch / recovery on a player and on an HL poacher (rc94 locomotion
/// stage 5): each displacing spell through the real plugin, measured; printed as `CCMOVE` rows for the
/// HL comparison in the locomotion protocol note (HL references: `Hu_Rct_Knockdown_Bwd_Start_anm`
/// launch 1.25 m apex, ~4 m to touchdown; `BP_AccioSpell` `EndThreshold` 200 cm; Levioso's rise to
/// `combat.levioso_height`). Asserts the shapes: knock-backs travel away, Accio ends near its caster,
/// Levioso lifts to its height, Descendo stays put, every hold ends.
#[test]
fn cc_displacement_matrix() {
    let _serial = super::consent_mode(false);
    let mut sim = Sim::with_movement();
    let spells = [Spell::Depulso, Spell::Flipendo, Spell::Accio, Spell::Levioso, Spell::Descendo, Spell::Stupefy, Spell::Expelliarmus, Spell::Glacius, Spell::Petrificus, Spell::ArrestoMomentum];
    let mut rows = vec![];
    for (i, spell) in spells.into_iter().enumerate() {
        let x = i as f32 * 60.0;
        let (pid, cid) = (300 + 2 * i as u64, 301 + 2 * i as u64);
        let a = sim.player("Caster", pid, Vec3::new(x, 0.0, 0.0), Vec3::new(x, 0.0, -8.0));
        let p = sim.player("Victim", 3000 + pid, Vec3::new(x, 0.0, -8.0), Vec3::new(x, 0.0, 0.0));
        let b = sim.player("Caster2", cid, Vec3::new(x + 25.0, 0.0, 0.0), Vec3::new(x + 25.0, 0.0, -8.0));
        let c = sim.poacher("DW_Poacher_Grunt", 700 + i as u64, Vec3::new(x + 25.0, 0.0, -8.0), 0);
        sim.step(2);
        let on_p = displace(&mut sim, a, p, spell);
        let on_c = displace(&mut sim, b, c, spell);
        rows.push((spell, on_p, on_c));
    }
    let fmt = |m: &Option<Move>| m.map_or("no hit".to_owned(), |m| format!("dist {:5.2} m  lift {:5.2} m  free {:5.2} s", m.dist, m.lift, m.free));
    for (spell, p, c) in &rows {
        println!("CCMOVE {:<16} | player {} | poacher {}", format!("{spell:?}"), fmt(p), fmt(c));
    }
    let get = |s: Spell| rows.iter().find(|r| r.0 == s).map(|r| (r.1.unwrap(), r.2.unwrap())).unwrap();
    for s in [Spell::Depulso, Spell::Flipendo] {
        let (p, c) = get(s);
        assert!(p.dist > 1.0 && c.dist > 1.0, "{s:?} knocks back: {p:?} / {c:?}");
    }
    let (p, c) = get(Spell::Accio);
    assert!(p.dist > 3.0 && c.dist > 3.0, "Accio pulls toward the caster (8 m away): {p:?} / {c:?}");
    let (p, _) = get(Spell::Levioso);
    assert!((p.lift - shared::combat::LEVIOSO_HEIGHT.get()).abs() < 0.35, "Levioso lifts to its height: {p:?}");
    // Every hold ends within the window, except HL's long character holds (Petrificus 30 s, Arresto 15 s,
    // `DurationCharacter`), which outlast the 12 s measurement.
    for (spell, p, c) in &rows {
        assert!(p.unwrap().free.is_finite(), "{spell:?}: the hold on a player ends ({p:?})");
        let long = shared::combat::hl_durations(*spell).1.is_some_and(|c| c > 11.0);
        assert!(long || c.unwrap().free.is_finite(), "{spell:?}: the hold on a poacher ends ({c:?})");
    }
}

/// The spell × target matrix (combat round 2): every duel-pool spell plus Transformation cast at a
/// player and at an HL poacher (a humanoid `Character`), through the real plugin. Proves the cells
/// docs/design/combat-feel.md §11 lists: HL `DurationPlayer` vs `DurationCharacter` holds, the
/// table's damage on both (no player discount), burn on characters only (HL `DurationPlayer` 0).
#[test]
fn spell_effects_land_on_players_as_on_enemies() {
    let _serial = super::consent_mode(false);
    let mut sim = Sim::new();
    let spells = [
        Spell::Stupefy,
        Spell::Expelliarmus,
        Spell::Levioso,
        Spell::Accio,
        Spell::Depulso,
        Spell::Incendio,
        Spell::Confringo,
        Spell::ArrestoMomentum,
        Spell::Glacius,
        Spell::Descendo,
        Spell::Diffindo,
        Spell::Bombarda,
        Spell::Flipendo,
        Spell::Petrificus,
        Spell::Transformation,
    ];
    let mut rows = vec![];
    for (i, spell) in spells.into_iter().enumerate() {
        let x = i as f32 * 40.0;
        let (pid, cid) = (100 + 2 * i as u64, 101 + 2 * i as u64);
        // The player victim 6 m north of its caster; the poacher 6 m north of a second caster 20 m east.
        let a = sim.player("Caster", pid, Vec3::new(x, 0.0, 0.0), Vec3::new(x, 0.0, -6.0));
        let p = sim.player("Victim", 1000 + pid, Vec3::new(x, 0.0, -6.0), Vec3::new(x, 0.0, 0.0));
        let b = sim.player("Caster2", cid, Vec3::new(x + 20.0, 0.0, 0.0), Vec3::new(x + 20.0, 0.0, -6.0));
        let c = sim.poacher("DW_Poacher_Grunt", 500 + i as u64, Vec3::new(x + 20.0, 0.0, -6.0), 0);
        sim.step(2);
        let on_p = land(&mut sim, a, p, spell);
        let on_c = land(&mut sim, b, c, spell);
        rows.push((spell, on_p, on_c));
        sim.secs(0.2);
    }
    let fmt = |c: &Option<Cell>| match c {
        Some(c) => format!("{:>5.1} hp {:>6.2} s {}{:?}", c.damage, c.hold, if c.burning { "burn " } else { "" }, c.statuses),
        None => "no hit".to_owned(),
    };
    println!("MATRIX table {}", shared::spell_props::SPELL_DAMAGE_TABLE.get());
    for (spell, p, c) in &rows {
        println!("MATRIX {:<16} | player {:<64} | poacher {}", format!("{spell:?}"), fmt(p), fmt(c));
    }
    let near = |a: f32, b: f32| (a - b).abs() <= 3.0 / HZ + 1e-3;
    for (spell, p, c) in &rows {
        let p = p.as_ref().unwrap_or_else(|| panic!("{spell:?} lands on a player"));
        let c = c.as_ref().unwrap_or_else(|| panic!("{spell:?} lands on a poacher"));
        let dmg = spell.def().damage;
        // The table's damage on both (Confringo / Bombarda are blasts: full at the impact).
        if dmg > 0.0 {
            assert!(p.damage >= dmg * 0.5 - 0.01 && p.damage <= dmg + 0.01, "{spell:?} on a player: {} vs {dmg}", p.damage);
            assert!(c.damage >= p.damage - 0.01, "{spell:?}: no less on a poacher ({} vs {})", c.damage, p.damage);
        } else {
            assert_eq!(p.damage, 0.0, "{spell:?} deals no damage on a player");
        }
        // Burn (Incendio / Confringo): characters only (HL `DurationPlayer` 0).
        assert!(!p.burning, "{spell:?}: players never burn");
        // HL's per-class holds where HL sets one.
        let (hp, hc, _) = shared::combat::hl_durations(*spell);
        if !matches!(spell, Spell::Accio | Spell::Descendo)
            && let (Some(hp), Some(hc)) = (hp, hc)
        {
            assert!(near(p.hold, hp), "{spell:?} on a player holds HL's {hp} s, got {}", p.hold);
            assert!(near(c.hold, hc), "{spell:?} on a poacher holds HL's {hc} s, got {}", c.hold);
        }
    }
    let cell = |s: Spell| rows.iter().find(|r| r.0 == s).map(|r| (r.1.clone().unwrap(), r.2.clone().unwrap())).unwrap();
    let has = |c: &Cell, st: Status| c.statuses.contains(&st);
    let (p, c) = cell(Spell::Stupefy);
    assert!(has(&p, Status::Stunned) && has(&c, Status::Stunned));
    let (p, c) = cell(Spell::Expelliarmus);
    assert!(has(&p, Status::Disarmed) && has(&c, Status::Disarmed), "a short no-cast window on players too");
    let (p, c) = cell(Spell::Levioso);
    assert!(has(&p, Status::Levitated) && has(&c, Status::Levitated));
    let (p, c) = cell(Spell::Glacius);
    assert!(has(&p, Status::Frozen) && has(&c, Status::Frozen));
    let (p, c) = cell(Spell::Petrificus);
    assert!(has(&p, Status::Petrified) && has(&c, Status::Petrified));
    let (p, c) = cell(Spell::ArrestoMomentum);
    assert!(has(&p, Status::Arrested) || has(&p, Status::Slowed));
    assert!(has(&c, Status::Arrested) || has(&c, Status::Slowed));
    let (p, c) = cell(Spell::Transformation);
    assert!(has(&p, Status::Transformed) && has(&c, Status::Transformed));
    let (_, c) = cell(Spell::Incendio);
    assert!(c.burning, "Incendio sets a character alight");
    for s in [Spell::Depulso, Spell::Flipendo] {
        let (p, c) = cell(s);
        assert!(has(&p, Status::KnockedBack) && has(&c, Status::KnockedBack), "{s:?} knocks both back");
    }
    let (p, c) = cell(Spell::Accio);
    assert!(has(&p, Status::Pulled) && has(&c, Status::Pulled), "Accio pulls both");
}

/// Time-to-kill per damage table (combat round 2): Basic Cast chains on an HL poacher grunt (45 hp)
/// and on a player (100 hp), and a heavy rotation on a player, through the real plugin (cooldowns,
/// the chain's finisher; no combos). Prints `TTK` rows for the protocol note; asserts the ordering
/// the tables were built for (m6 fastest, hl slowest, hlpvp between).
#[test]
fn time_to_kill_per_damage_table() {
    let _serial = super::consent_mode(false);
    let set = |t: &str| {
        shared::spell_props::register();
        crate::props_cfg::with_layers(|l| l.set_console("combat.spell_damage_table", &shared::props::PropValue::Str(t.into()))).expect("combat.spell_damage_table");
    };
    let rotation = [Spell::Confringo, Spell::Diffindo, Spell::Bombarda, Spell::Incendio, Spell::Expelliarmus, Spell::Stupefy];
    let mut out = vec![];
    for table in ["m6", "hlpvp", "hl"] {
        set(table);
        let mut row = vec![];
        for (case, heavy, poacher) in [("grunt basic", false, true), ("player basic", false, false), ("player heavy", true, false)] {
            let mut sim = Sim::new();
            let a = sim.player("Ada", 1, Vec3::ZERO, Vec3::new(0.0, 0.0, -6.0));
            let v = if poacher { sim.poacher("DW_Poacher_Grunt", 9, Vec3::new(0.0, 0.0, -6.0), 0) } else { sim.player("Ben", 2, Vec3::new(0.0, 0.0, -6.0), Vec3::ZERO) };
            sim.step(2);
            let t0 = sim.tick();
            let mut ready: std::collections::HashMap<Spell, u32> = Default::default();
            let mut casts = 0;
            while !sim.st(v).knocked_out(sim.tick()) && casts < 200 {
                let now = sim.tick();
                let spell = if heavy { rotation.into_iter().find(|s| ready.get(s).is_none_or(|t| now >= *t)).unwrap_or(Spell::BasicCast) } else { Spell::BasicCast };
                ready.insert(spell, now + ticks(spell.def().cooldown) + 3);
                sim.cast(a, spell, v, 0, None);
                sim.secs(0.45);
                casts += 1;
            }
            assert!(sim.st(v).knocked_out(sim.tick()), "{table} {case}: no KO in {casts} casts");
            let secs = (sim.tick() - t0) as f32 / HZ;
            println!("TTK {table:<6} {case:<13} {casts:>3} casts {secs:>5.1} s");
            row.push((casts, secs));
        }
        out.push(row);
    }
    crate::props_cfg::with_layers(|l| l.reset_console("combat.spell_damage_table")).expect("reset");
    // m6 <= hlpvp <= hl in casts, every case.
    for c in 0..3 {
        assert!(out[0][c].0 <= out[1][c].0 && out[1][c].0 <= out[2][c].0, "case {c}: {:?}", out.iter().map(|r| r[c]).collect::<Vec<_>>());
    }
}
