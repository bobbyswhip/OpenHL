# Spell gameplay: what every spell does to its target, as in HL

Owner: spell-gameplay agent (2026-10-15). Builds on M6 (M6-spells-pvp.md) and combat feel
(combat-feel.md). The server decides every outcome; clients show it from replicated state.
Per-spell status table: `%LOCALAPPDATA%\OpenHL\scratch\research\spell-gameplay.md`.

## HL sources
- `PhoenixGameData.sqlite` `SpellDefinition`: `CooldownTime`, `Range`, `DamageCharacter`,
  `DurationPlayer` / `DurationCharacter` / `DurationCreature`, `SizeLimit`, `PlayerShieldBreaker`,
  `EnemyShieldBreaker`, `ProjectileSpeed`, `ChargeTime`.
- `SpellKnowledge` categories: `CC` (Control, yellow), `Forceful` (Force, purple), `Heavy` (Damage,
  red, Expelliarmus included), `DarkArts` (the Unforgivables), `Tool` / `Sanctuary` (utility).
- Spell tool CDOs (`openhl assets props`): `BP_AccioSpell` (`EndThreshold` 200, `MaxVelocity` 2500),
  `BP_DepulsoSpell` (25000 + 700 × mass impulse, 6° launch, `LeviosoImpulseScale` 1.5),
  `BP_ArrestoMomentumSpell` (`CharacterTimeDilation` 0.02), `BP_ImperiusSpell`
  (`bCanAffectPlayer` false), `BP_WingardiumSpell` (175–700 cm carry, `MaxHeight` 600),
  `TerminatePreviousEffects` (Depulso, Descendo, Flipendo, Expelliarmus end a Levioso float).
- Reaction abilities `/Game/Pawn/Student/Abilities/Reactions/ABL_*` and their clips
  (`ABL_Levitated_Start` gravity ×0 with its `Apex` notify at 0.83 s → `_Loop` → `_Land`, ...).

## Model (`shared::combat`)
- `Spell` gains Transformation (19), Crucio (20), Imperio (21), AvadaKedavra (22) and the slottable
  utility spells Lumos, Reparo, WingardiumLeviosa, Evanesco, Conjuration (23–27). `Spell::utility()`
  routes the utility ones to `UtilityCast`; the server refuses them as `CastSpell`.
- `Effect` gains `Transform`, `Curse { dps, secs, writhe }`, `Imperius`, `Kill`.
- Per-victim lengths: `cc_secs(spell, VictimClass, table)` from `hl_durations` (player / character /
  creature). `server::combat::victim_kind` maps players, humanoid factions (dark wizards, goblins,
  undead) and creature factions (beasts, spiders, trolls, guardians). `size_limit` / `size_of_kind`
  apply HL's `SizeLimit` (Transformation `M`).
- `CombatState` (replicated) gains `react_spell/since/until` (the body reaction a spell started),
  `control_since`, `lift_y`, `transformed_until`, `curse_until`, `imperio_until/master`,
  `burn_until`.
- **Status API**: `Status`, `StatusSet`, `CombatState::{has, statuses, incapacitated,
  imperio_master, reacting_to, accio_follow_up, transformed}`. The enemy AI reads it; the client
  animates from it.

## Server (`server::combat`)
- `hit_numbers` / `resolve_gated` take a `VictimInfo` (class, size, hp, caster id). Effects:
  - **Levioso** floats the body: `lift_y` + `control_since`, held by `shared::net::levitate_step`
    (rise to `combat.levioso_height` over `combat.levioso_rise_secs`, bob, drift damped). Basic
    Casts and Damage spells land without ending it (juggling; a Damage combo keeps the float);
    `ends_levitation` spells end it.
  - **Accio** yanks the body to `combat.accio_stop_m` from the caster at up to
    `combat.knock_max_speed`; a Basic Cast (`accio_follow_up_combo`) or an enemy melee strike in
    `combat.accio_followup_secs` after is a combo.
  - **Arresto** adds a stun for the hold (`combat.arresto_freezes`).
  - **Transformation**, **Crucio** (writhe stun, then the curse's damage over time in
    `combat_tick`, credited to the caster for the KO), **Imperius** (enemies only), **Avada
    Kedavra** (all hp; boss shield → `combat.avada_boss_damage`; Protego can't stop it).
  - Incendio / Confringo set non-players alight (`combat.burn_dps`, 5 s).
- `friendly()` replaces `same_side` for bolts, cones and blasts (Imperius sides).
- `ServerCastFlags` + `Projectile::UNBLOCKABLE`: the enemy AI's red attacks ignore Protego.
- While a spell moves a body (levitated, pulled, knocked back) its tnua motor is off
  (`shared::net::spell_motion_owns_body`, `combat.spell_motion_owns_body`) and the horizontal cap is
  `combat.knock_max_speed` (HL `MaxVelocity`), on the server and in the owner's prediction.
- The Unforgivables: `shared::combat::player_castable` / `may_slot` refuse them unless
  `combat.unforgivables_unlocked` (default **off**; this project's servers keep it off). The school
  never teaches them and the store never saves them.

## Utility (`server::utility`, `server::worldfx`)
- Wingardium Leviosa: `ReactWorld::wingardium` grabs / carries / drops a movable object through its
  replicated `WorldReact` (move segments at 10 Hz while the key is held).
- Evanesco: `ReactWorld::vanish` (`GoneCause::Vanished`), back after the respawn rule.
- Conjuration: the cast effect only (HL allows it only in the Room of Requirement / Vivarium).

## Client
- `net::status::status_hold` holds HL's reaction clips from the state (levitate, frozen, petrified,
  writhe, pulled, slammed, sent, Avada death); `StatusEdges` plays the end clip and edge-only
  reactions (disarmed, flip) and writes `StatusEdge` messages for status VFX (presentation side).
  `OPENHL_STATUS_ANIMS=0` turns the holds off.
- Controls: utility spells cast from their slot (Wingardium held); Revelio on `Act::Revelio` (R).

## Ancient Magic (still cut; what implementing it would take)
- **Data**: HL's finishers are `SpellDefinition` `Finisher*` rows (DamageCharacter 250, ranges
  10–50 m, a few with 8–15 s holds: `FinisherDeepFreeze`, `FinisherPetrificusTotalus`,
  `FinisherFireStorm`, `FinisherScarabBurst`) plus `BP_AMBossKillerSpell`; each is a scripted
  sequence (`ABL_Finisher_*` abilities, `Hu_AM_Spell_*` clips, a camera move) chosen by the target.
- **Server**: the meter exists (`Vitals::ancient`, 5 sections) and `AncientFinisher` / `AncientThrow`
  are already spells; finishers would need per-target selection (HL picks the finisher by enemy
  type), a lock of both bodies for the sequence (caster and victim invulnerable, others' hits
  refused), and the throw's object pick-up (nearest movable world object, `worldfx`).
- **Client**: paired animations (caster + victim, `Hu_Finisher_*` / `DW_*` sync clips) played on both
  bodies in sync from a replicated "finisher started" event, HL's finisher camera, AM VFX.
- **PvP**: HL's finishers are instant kills on non-bosses; a PvP version needs a damage cap and a
  counterplay window, which is why the owner cut it (2026-10-06) together with the Unforgivables.
