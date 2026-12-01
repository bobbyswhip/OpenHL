# Combat feel: HL's moment-to-moment duelling, server-authoritative

Owner: combat-feel agent. Builds on M6 (docs/design/M6-spells-pvp.md), the M4b enemies, spell VFX
(spell-vfx.md) and school progression (progression.md §3, §5). Widgets and visuals (the lock-on
reticle, attack telegraphs, feedback flashes) belong to the authenticity pass
(authenticity-audit.md). This module owns the **behaviour and the data** they read.

## Goal

The multiplayer version of the single-player game's combat. That means HL's spell sets, dodge
roll, Protego with its perfect-timing counter, the Basic Cast chain, spell-category combos,
auto-target and lock-on, Ancient Magic and stealth takedowns. The server decides every outcome,
and the client predicts what HL lets the player feel at once: its own animation, bolt and
combo step.

## HL's own numbers (read from the install)

The values below were read with `openhl assets props <package>` (Able ability assets and spell
tool CDOs) and `sql_probe` (`PhoenixGameData.sqlite`).

| Rule | HL source | Value used |
|---|---|---|
| Dodge i-frames | `ABL_DodgeRoll` notifies `BeginInvincible` 0.0001 s → `EndInvincible` 0.744 s | `DODGE_IFRAME_SECS` 0.744 |
| Dodge re-use | `ABL_DodgeRoll` `ablInputContextTask_2` clears `noDodging` at 22 frames (30 fps) | `DODGE_COOLDOWN` 0.733 |
| Perfect Protego window | `BP_ProtegoSpell.LevelDataArray[0].PerfectTime` | `PROTEGO_PERFECT_SECS` 0.1 (+ defender view delay, see below) |
| Perfect Protego result | `PerfectBounceBackPercent` 100, `DeflectedMaxCharacterDamage` 30 | the bolt reflects to its caster, damage capped at 15 (×0.5 scale) |
| Counter | `ABL_WandCast_ProtegoRetaliation` (Stupefy from Protego); `SpellDefinition` Stupefy cooldown 0 | Basic Cast while shielding = Stupefy, free |
| Basic Cast chain | `ABL_WandCast_LightCombo1..3` → `LightFinisher`; `FireWand` 0.27/0.20/0.20 s; next light cast 5 frames after `FireWand`; `ResetAtFrame` 30/30/36 | cooldown 0.4 s; chain resets after 1.0/1.0/1.2 s; 4th cast = finisher |
| Finisher damage | `SpellDefinition` `StupefyLightHeavy` 10 vs `StupefyLight` 5 | ×2 + a small knockdown |
| Spell cooldowns | `SpellDefinition.CooldownTime` | Accio 8, Arresto 15, Confringo 10, Depulso 10, Descendo 10, Diffindo 15, Expelliarmus 10, Expulso ("Bombarda") 15, Flipendo 5, Glacius 10, Incendio 8, Levioso 8, Petrificus 10 |
| CC on players | `SpellDefinition.DurationPlayer` | Glacius 3, Levioso 3, Arresto 3, Petrificus 4.867 s |
| Stealth takedown | `SpellDefinition` `StealthTakedown`: Range 550, Cooldown 1.25, DamageCharacter 250 | 5.5 m, 1.25 s, 125 damage (×0.5) |
| Spell sets | `RPG_GEN_SpellLoadouts` / `DA_SwapLoadout` | 4 sets × 4 slots (all four baseline) |
| Ancient Magic | HL's 5-section finisher meter, one charge per finisher | finisher = 1 section (20) |

The numbers that are ours are marked as such in `shared::combat`. They are: mana; the damage
scale; Stupefy's 6 s when it is slotted; Disillusionment's 12 s buff (HL uses a toggle); the
combo multipliers; the AM throw; meter gain; and the dodge-chain rule.

## Design

### 1. Spell loadouts (`shared::combat` loadout types, `server::loadout`, `net::combat::ClientLoadout`)
- 4 sets × 4 slots. Keys **1–4** cast the active set's slots. **Shift+1–4** switch sets. The
  d-pad switches sets too. (HL's PC default is F1–F4, but F1 is the voice-chat panel here.)
- Switching is instant on the client. The server stores the active set so that a rejoin
  restores it.
- Only learned spells (`school::SpellGate::allows`) can be slotted. The server sanitises every
  `SetLoadout` (learned, slottable, no duplicate within a set) and answers with `LoadoutSync`.
- Newly learned spells auto-fill empty slots in HL's default order (Levioso, Accio, Depulso,
  Incendio, …). Spells that can no longer be cast leave their slot. With `--progression off`,
  all 15 slottable spells fit in the 16 slots.
- `CastSpell` for a slottable spell that isn't in any set is refused ("not in your spell
  sets"). Basic Cast, Ancient Magic and the Protego counter have their own buttons.
- Persisted in M8: `spell_loadouts` (migration 5), stored as 16 `spell_key`s.
- HUD: HL's own `UI_BP_ActionRingItem` slots in `PCActionRing` show the active set (four
  slots, keys 1–4), plus a "Set N" label.

### 2. Dodge roll
- HL's i-frames (0.744 s) and re-use (0.733 s). Dodging uses the existing tnua dash and the
  `dodge_l/r` overlays.
- **Ours, for PvP:** a second roll within 1.6 s gets half the i-frames, and a third gets none.
  Without this, HL's chainable roll would give permanent invulnerability.
- **Perfect dodge:** a bolt whose sweep passes through a body inside its i-frames sends
  `FxKind::PerfectDodge`, once per bolt and target. HL slows time here; a shared world can't,
  so this is feedback only.

### 3. Protego perfect block → Stupefy counter
- The server records the tick Protego went up (`CombatPriv::protego_since`).
- A blockable hit landing within `PerfectTime` (6 ticks) **plus the defender's own view
  delay** (estimated from their casts' `view_tick`, capped at `MAX_REWIND_SECS`) is perfect.
  The defender reacted to the bolt they saw, which was drawn ~100 ms + ½ RTT late.
- A perfect block:
  - costs no mana;
  - sends `FxKind::PerfectBlock`;
  - spawns the bolt back at its caster as a new projectile owned by the defender, flagged
    `REFLECTED` (damage cap 15). The caster can perfect-block it back again.
- Any block opens `CombatState::counter_until` for 1 s. While Protego is held or the counter is
  open, **Basic Cast becomes Stupefy**. That counter Stupefy is free of mana and of Stupefy's
  own cooldown (HL's Stupefy has none), and it spends the counter.

### 4. Combos (talent-free baseline)
- Categories follow HL's spell colours (`shared::combat::category`):
  - Control: Levioso, Arresto, Glacius;
  - Force: Accio, Depulso, Descendo, Flipendo;
  - Damage: Incendio, Confringo, Diffindo, Bombarda;
  - Essential: the rest.
- A Control spell that lands holds its target (`control_until` / `control_spell`) for its CC
  duration. Levioso's hold makes the body **hover**: `net::hover_lifted` caps the fall at
  0.35 m/s on both the server and the owner's prediction.
- A Force or Damage spell on a held target is a combo (`shared::combat::combo`): ×1.5 damage,
  and Force spells add +8 flat. The combo consumes the hold. HL's own pairings get special
  effects:
  - Levioso → Accio: a big yank;
  - Levioso → Depulso / Flipendo: a fling;
  - Levioso → Descendo: a slam at ×2;
  - Glacius → any Damage spell: a shatter at ×2.
- Each combo sends `FxKind::Combo`, with `amount` = the bonus damage.

### 5. Lock-on targeting (`net::lockon`, data only)
- **Auto-target** (HL): a cast with no body under the crosshair aims at the best target in a
  25° cone within 35 m that is in line of sight. That target becomes the **soft lock** for 2.5 s
  and is refreshed by each cast at it.
- **Lock** (middle mouse) holds the target until it is toggled off, is KO'd, stealths or leaves
  40 m. **Tab** cycles clockwise.
- On an enemy, the camera eases toward a hard lock (HL's loose lock-on camera). On a player
  it doesn't: a lock is just aim. There are no boss bars or music for players, and the server
  registers no lock at all.
- Exposed as `LockOn { target, id, hard, is_player, point }`. The authenticity pass draws HL's
  `UI_BP_AimLock_Reticule` from it.

### 6. Basic cast combo chain
- Shared `advance_combo` runs on the server (authoritative: the finisher flag rides on the
  projectile) and on the client (animation).
- The steps use HL's `CmbtWandAtkLight_Fwd_01/02/03` and the light finisher clips (`cast`,
  `cast_l2`, `cast_l3`, `cast_finisher` overlays, each falling back to the generic cast).

### 7. Ancient Magic
- **Finisher** (X, or R as before) costs one meter section, as in HL.
- **Throw** (T, new `Spell::AncientThrow`) costs half a section. It is a heavy hurled object:
  30 damage, a push, unblockable, and it breaks Protego.
- Meter gain was cut to 3 per hit dealt and 3.5 per hit taken, so a section takes 6–8
  exchanges.
- The throw unlocks together with the finisher (`spell_key` → `AncientFinisher`, Year 3).

### 8. Petrificus stealth takedowns
- Petrificus cast while Disillusioned at a hostile creature takes it down instantly (HL
  `StealthTakedown`: 125 damage, then Petrificus' bind on a survivor; 1.25 s cooldown, no
  mana). The creature must be unaware (not Alert/Engage/Flee), within 5.5 m and in front of
  the aim. It sends `FxKind::Takedown` and a `Hit`.
- **PvP, per the design** (progression.md §1A.2, §5): there are no instant kills on players. A
  stealth Petrificus on a player is a normal projectile with HL's 4.867 s bind.
  Disillusionment **drops on any cast** (the potion's stealth doesn't).

### 9. Cooldowns, casting UI and the hit / telegraph read
- The cooldown values are HL's (table above), shown by the HL slot shade.
- `net::lockon::Threats` lists every remote bolt that will reach us within 1 s, soonest first,
  with `unblockable` (Protego won't stop it). The authenticity pass draws HL's attack-indicator
  Niagara from it.
- `net::combat::CombatFeelEvent` reports perfect blocks, combos, perfect dodges, takedowns and
  our counters/finishers for feedback and audio.

## Wire changes (protocol 001c)
- `Spell::AncientThrow` (`SPELL_COUNT` 18).
- `CombatState`: `counter_until`, `combo_step`, `combo_until`, `control_until`, `control_spell`.
- `Projectile.flags`.
- New `FxKind` values: `PerfectBlock`, `Combo`, `PerfectDodge`, `Takedown`.
- New messages: `SetLoadout` (C→S) and `LoadoutSync` (S→C) on `CombatChannel`.
- Store migration 5: `spell_loadouts`.

## As built (2026-10-03)

### Code map
| File | What |
|---|---|
| `crates/shared/src/combat.rs` | HL timings, `ancient_cost`, `CombatState` fields + `advance_combo`, `Projectile` flags, the new `FxKind`s, `category`/`combo`, the loadout types (`SetLoadout`, `LoadoutSync`, `sanitize_loadout`, `fill_loadout`) and the tests `combo_chain_and_finisher`, `category_combos`, `loadout_rules`, `hl_timings` |
| `crates/shared/src/net.rs` | protocol 001c (`SetLoadout`/`LoadoutSync` registered); `hover_lifted` (Levioso hover, FixedPostUpdate before the speed caps) |
| `crates/server/src/combat.rs` | dodge i-frames + chain rule; perfect-block window, reflect, counter; Basic Cast chain/finisher; combos in `resolve_hit`; Control holds; AM costs; stealth takedowns; Disillusionment drops on cast; perfect-dodge events; the `combat feel:` stats line; tests (`finisher_doubles_and_reflect_caps`, `control_then_combo`, `block_opens_counter`, `perfect_window_grows_with_view_delay`) |
| `crates/server/src/loadout.rs` | `SpellLoadout`: store load, `SetLoadout` handling, learned-spell sweep, save + `LoadoutSync` |
| `crates/server/src/store/{mod,sqlite}.rs` | migration 5 `spell_loadouts`; `Repo::{load,save}_loadout`; test `spell_loadouts_round_trip` |
| `crates/client/src/net/combat.rs` | keys (1–4 / Shift+1–4 / d-pad / X / T / LMB-as-counter); `ClientLoadout`, `LoadoutIntent`, `ClientCombo`, `CombatFeelEvent`; client-side checks matching the server; chain/counter/parry/takedown overlays; HL-only Protego (no homemade sphere) |
| `crates/client/src/net/lockon.rs` | `LockOn`, `Threats`, auto-target, soft/hard lock, Tab cycle, loose camera on enemies |
| `crates/client/src/hlui/hud.rs` | HL ring = the active set's 4 slots + "Set N" |
| `crates/client/src/net/bot.rs` | duel bot: spell sets + switches, Basic Cast chains, Control→follow-up combos, late Protego (perfect attempts), counters |
| `assets/animsets/biped.ron` | `cast_l2`, `cast_l3`, `cast_finisher`, `cast_counter`, `protego_parry` overlays (HL clips, with fallbacks) |
| Others' files touched minimally | `shared/school.rs` (`spell_key(AncientThrow)` → `AncientFinisher`), `client/spellvfx/mod.rs`, `client/net/spellfx.rs` (AncientThrow colour; `spawn_bubble` removed), `client/sfx/rules.rs` (AncientThrow bank), `server/school/lessons.rs` (test `Projectile` init) |

### Verification (headless; `%LOCALAPPDATA%\OpenHL\scratch\combatfeel\run.sh`, scratch DB + port 5417)
Unit tests: `shared` 35/35, `server` 66/66 (including the new ones). Clippy is clean on the files above.

| Run | Result |
|---|---|
| `run2 a`: 2 dev duel bots, 3 min, Ben re-joined to Ada every 15 s | 142 casts (8 refused: cooldown/stunned), 91 hits, 12 blocks, 7 KOs. **Perfect blocks 6** (each reflected), **counters 18**, **finishers 11**, **combos 3** (incl. "Levioso → Flipendo"), **perfect dodges 6**. Rewind mean 7.4 ticks. Set switches 1→2→3→4→1 logged server-side |
| `run8 a`: account bots promoted to Year 7 + `/grantspell all` | 185 casts, perfect blocks 9, counters 17, finishers 25, combos 2 ("Glacius shatter"), perfect dodges 19 |
| `run7 a` (Year 1 grant) | the sets hold only what's learned (`Levioso,Stupefy`): learned-only slotting works through `SpellGate` |
| `run7 b` / `run8 b`: restart on the same store | `loadout: restored (...)`; the client gets the same sets |
| `run5 t`: Disillusionment → `/spawn DW_Poacher_Grunt` 4 m ahead → Petrificus | `Tak takes down Poacher Grunt from stealth for 45 (hp 0)`; then AM throw 30 and finisher 40 land (`OPENHL_DEV_ANCIENT_FULL`) |
| Cleanup | every process I started exited (scripts `wait` on all of them) |

Windowed checks are queued as `testqueue\requests\combat-1.md`: the HUD ring, chain/parry animations,
no homemade Protego sphere, AM effects.

### Follow-up (combat-2): `FireWand` timing and HL's roll
- **Spells fire at HL's `FireWand`** (`shared::combat::fire_delay`, read with
  `cargo run -p hlassets --example combat_probe -- fire`):

  | Ability | `FireWand` (s) |
  |---|---|
  | Light combo 1 / 2 / 3 / finisher | 0.267 / 0.200 / 0.200 / 0.254 |
  | Generic `ABL_WandCast` (also used for the `ABL_WandFlourish_*` tools, which have no `FireWand`) | 0.333 |
  | Diffindo | 0.403 |
  | Disillusionment | 0.361 |
  | AM finisher | 0.467 |

  - **Server:** cooldown, mana and validation happen at the press. A projectile is spawned
    at once with `spawn_tick = press + fire` and steps only after that, so the replicated entity
    costs nothing extra and every client already waits for `spawn_tick`.
  - Cones (Incendio, the AM finisher) wait in `PendingCones` and resolve from the caster's
    wand where they stand at the fire tick.
  - Lag compensation is unchanged: the rewind is the caster's view delay, measured at the press.
  - The bolt leaves from `fire_origin`, the wand tip after the body keeps moving at its
    horizontal velocity, computed the same way on both sides.
  - Server-side casts (enemy AI) fire at once, because the enemy brains already time their
    own wind-up. A stealth takedown is instant.
  - **Client:** the cast animation and HL's prep effect start at the press. The predicted bolt
    stays hidden until the same delay, then flies (`Bolt::local_start` = press + delay). The
    muzzle flash and cone effects play at `FireWand` (`LocalFires`).
  - Others' cone effects wait `SpellFx::amount` (a Cast now carries its fire delay) on the
    remote timeline (`RemoteCones`).
- **Dodge = HL's roll** (`shared::movement::DODGE_DIST/SECS`, read with `combat_probe roll`):
  - `ABL_DodgeRoll` plays `Hu_Cmbt_DdgeRll_Fwd/Lft/Rht_anm` at 1.03×. Its root moves at
    4.615 m/s for 0.8 s, then eases out to 4.87 m by 1.47 s, and
    `C_DodgeRollTranslationMultiplier` boosts frames 2–14 up to 1.5×.
  - The dash is the full-speed part, **4.6 m in 0.78 s** (5.9 m/s). Its brake to jog speed
    stands in for the 1.2 m ease-out. Was 3.5 m / 0.35 s.
  - The roll clips are the `roll_f/l/r` overlays (fallback: the old sidestep clips).
  - Remote rolls always show forward, and a third chained roll (no i-frames) shows no roll
    on remote bodies.
- **The join-time `server_late_input_mismatch` burst** comes from input-timeline sync
  converging with `no_input_delay`, not from combat or the press counters. A note is in
  M3b-movement-modes.md for traversal.

- **Test framing:** a new bot step, `camarm <dist m> <pitch deg>` (`camera::ScriptCamArm`),
  with `orbit <deg>` frames scripted screenshots side-on. The `combat-3` tester request uses
  it for timed shots at press, `FireWand` and impact. After two framing failures (a camera
  behind the head, then one facing a corridor wall), `combat-4` duels in the open meadow at
  (-77, -26, 348). It orbits relative to Ben's direction (`face`, then `orbit 60`), and asserts
  framing from the log: `play::take_bot_shots` `framing` lines now include other players.

### Known gaps / next
- A cast during its own wind-up doesn't root the caster (HL sets `noMoving` until `FireWand`
  + 16 frames). The bolt origin extrapolates the movement instead. Kept on purpose for PvP feel
  (owner 2026-10-05: unrestricted PvP must feel good): a server-side root can't be predicted
  from the press tick the server never sees, so every cast would cost the caster a correction.
- **G03 (2026-10-05):** a caster stunned, disarmed or KO'd between the press and `FireWand`
  loses the bolt (HL: the hit reaction cancels the cast ability): `server::combat::interrupted`,
  a `Fizzle` at the wand that ends every client's drawn bolt, `interrupts` in the `combat feel`
  stats line. Mana and cooldown stay spent. Cones (Incendio) still fire unless the caster is KO'd.
  **Arresto Momentum** now arrests momentum: the target keeps `ARRESTO_KEEP` (10 %) of its
  velocity, any knock-back ends, and an airborne body hangs (`CombatState::arrested`, the same
  hover as Levioso, predicted from the replicated state) for the 3 s hold while its walking is
  slowed as before. Levioso → Arresto keeps a lifted target up; Arresto on a Depulso'd body
  stops it mid-flight.
- **G03 / PvP under lag (2026-10-06):**
  - Cones are interrupted too. The server's pending Incendio checks `can_cast` at `FireWand`, so a stun or disarm in the wind-up sends a `Fizzle`.
  - On the client, `RemoteCones` carries (caster, cast id) and a Fizzle cancels the pending remote flame. Our own `LocalFires` carry the cast id, and `fire_local` skips our muzzle or cone while our replicated state can't cast.
  - Someone else's bolt that passes within `THREAT_RADIUS` (3 m) of us now leaves the wand on the remote timeline, then catches up to our predicted tick over `CATCHUP_TICKS` (`net::combat::threat_draw_tick`). It is held at our body for ≤ `THREAT_HOLD_SECS` until its verdict.
  - Before, at 140 ms RTT, a bolt aimed at us was drawn 10–15 m behind its real position and vanished mid-air on the hit. That also made dodges and Protego timed on it ~0.25 s late.
  - Tests: `net::combat::pain_tests::{threatening_bolts_catch_up_to_our_timeline, move_bolts_initialises, fire_local_initialises}`. The headless `v2duel/cone1` run logged an Incendio interrupt. Windowed check: game-6.
- **No world time dilation** on perfect blocks/dodges: a shared world can't slow time. Since
  2026-10-18 (spell feel G6) the client slows only its own rig's animation clock briefly and plays
  HL's parry shake (`client::spellvfx::feel`).
- **Spell feel pass (2026-10-18, protocol 002a; owner decisions):**
  - Bolts fly at HL's `ProjectileSpeed`: 120 m/s for Basic Cast and Stupefy, 80 for the duel
    spells, 40 for Diffindo.
  - Bolts home on the caster's lock / auto-target (`CastSpell.target` → `Projectile.target` →
    `shared::combat::BoltPath`). This uses HL's `HomingAccelerationMagnitude` (400 m/s²; Accio
    1000) within 40 m. It is server-authoritative in `server::combat::steer_bolts`, toward the
    target at the caster's rewound view, and predicted the same way in `net::combat::move_bolts`.
  - Homing is a magnet, not a guided missile: it pulls a bolt about 1 m onto a target 20 m out.
    It stops once the bolt has passed, or when the target rolls.
  - There is **no mana** (`combat.mana_costs` off): cooldowns only, Protego is free, and the HUD
    has no mana bar. The mana fields are kept dormant.
  - The caster's Accio pull / Descendo slam, HL impact shakes and hit-stop, and the utility casts
    are client-side.
  - Escapes: docs/properties/env-escapes.md.
  - HL's own cast-ability data (`niagara_probe castanims`) maps Levioso, Accio, Incendio,
    Confringo, Arresto, Descendo, Expulso and Transformation to the generic `ABL_WandCast`
    (`Hu_Cmbt_Atk_Cast_Fwd_Hvy_01_Spin`), and Glacius / Petrificus to `ABL_WandFlourish`
    (`Charge_Expulso`), exactly as `spellvfx::cast_overlay` already does.
- **AM throw** hurls a conjured object (a projectile with AM VFX), not a world prop picked up
  near the caster.
- **No loadout editor UI:** loadouts change through auto-fill, set switching and `SetLoadout`
  from bots. HL's spell-assignment menu belongs with the authenticity pass's menus.
- **Spell-slot glyphs and set-swap art:** HL's own versions are authenticity rows 16 and 3.
- **PvP zones** (progression.md §5.1) aren't built yet. Takedowns already refuse players.
- Lightyear logs `server_late_input_mismatch` for a second or so at bot join in every run. This
  is not from combat code: `PlayerInput` is unchanged here.

## Coordination: enemy coloured shields (enemies agent)

Enemies with an HL `DefenseLevel` carry `CombatState.shield` (A yellow/Control, B purple/Force,
C/D red/Damage, boss white/Damage; Ancient breaks all). `combat::resolve_hit` is the one
place that applies it: a held shield breaks only to the matching `shared::combat::category`,
anything else bounces (`FxKind::Blocked`, no damage). If you change `SpellCategory` or the spell
set, keep `shield_breaker` in sync. Details: enemies.md section 14.

## 10. PvP / PvE gameplay pass (combat agent, 2026-10-30, protocol 0032)

Audit and plan: `%LOCALAPPDATA%\OpenHL\scratch\notes\combat-plan.md` (every castable spell and enemy rule against
HL's `PhoenixGameData.sqlite`); results: `combat-protocol.md`. What changed:

- **PvP consent, opt-in** (`combat.pvp_consent`, off by default: PvP stays unrestricted per the owner's 2026-10-06 rule; an admin turns it on, `OPENHL_PVP_CONSENT=1`). With it on, in the Overland world a player's spells, blasts
  and cones only hurt another player when both have opened duelling (`CombatState::duel`, the Duelling key, default P,
  `SetDuelFlag`). A closed player is no target at all: bolts pass through, cones and blasts skip them, and lock-on /
  auto-target leave them out (`net::lockon::DuelView`). Other hits between players (thrown potions, world blasts) are
  cancelled by `combat::consent_gate` in the `HitGate`. Dungeons stay Contested. Opening is immediate; closing waits
  `combat.pvp_flag_off_secs` (10 s, ours) after the player's last PvP hit, so the flag can't end a fight. The flag
  survives a respawn. HL has no PvP, so the feedback is HL's notification strip ("Duelling open / closed").
- **Enemy spells deal HL's own damage** (`combat.enemy_spell_hl_damage`). The brain hands each spell attack's
  `EnemyAttackData.DamageLevel` (× 0.5, × the group scale) to the cast (`ServerCasts::damage`); the bolt carries it
  (`BoltDamage`, server-only) into the hit and its blast. Before, a poacher grunt's `SmAtk` (HL 35 → 17.5) hit for
  Basic Cast's 10 and nothing a caster fired was group-scaled (enemies.md §8's gap). Counter-attack casts still use
  the player table.
- **Melee under latency** (`combat.melee_view_delay`). A strike on a player is judged the player's view delay
  (≤ `combat.max_rewind_secs`) after its hit frame, so a dodge or Protego timed on the swing they see counts.
- **Protego vs melee** (`combat.melee_parry_stagger_secs`). A blocked strike opens the Stupefy counter (as a blocked
  bolt does); a perfect one (raised within HL's `PerfectTime` of the strike) staggers the attacker 1.2 s and sends
  `FxKind::PerfectBlock`.
- **Perfect Protego is the player's** (`OPENHL_ENEMY_PERFECT_BLOCK=1` = before). An enemy's freshly raised shield no
  longer reflects bolts; a new coloured shield used to turn back even the spell of its own colour.

Tests: `server::combat::sim` runs the plugin's real systems under lightyear + avian with scripted bots, no network or
client: `one_v_three_poachers` (HL poacher numbers, red attacks, dodge, parry, Levioso → Diffindo, coloured shields,
Glacius → Confringo, Accio, all three KO'd), `one_v_one_duel` (consent, Stupefy, Levioso's player hold, perfect
Protego reflect, lag-compensated rewind, the close delay, KO → infirmary), `dungeons_stay_contested`; plus unit
tests on the HL tables, enemy bolt damage, melee delay, parry windows and the consent rule.

## 11. Combat round 2: the playable loop (combat2 agent, 2026-10-30, no protocol change)

Plan: `%LOCALAPPDATA%\OpenHL\scratch\notes\combat2-plan.md`; results, TTK and XP tables: `combat2-protocol.md`.

- **Switchable spell damage table** (`combat.spell_damage_table` = `m6` | `hl` | `hlpvp`, default **hlpvp**;
  `OPENHL_SPELL_DAMAGE_TABLE=m6` = the M6 numbers exactly). Each `combat.spell.<x>.damage` defaults to its row in
  the selected table, so a value set there still wins. `hl` is HL's `DamageCharacter` × 0.5; `hlpvp` keeps HL's
  heavy spells, a Basic Cast chain of 5 / 5 / 5 / 10 (HL's unscaled `StupefyLight` and its finisher), Stupefy 8,
  Confringo 15, and set-up spells (Levioso, Accio, Glacius, Flipendo, Depulso) at 0 as in HL: combos add damage.
  Server-only scope, so no client or wire change.

  | Time to kill (harness, every cast landing, 0.45 s cadence) | m6 | hlpvp | hl |
  |---|---|---|---|
  | Poacher grunt / goblin (45 hp), Basic Cast only | 4 casts, 1.8 s | 8 casts, 3.6 s | 15 casts, 6.8 s |
  | Player (100 hp), Basic Cast only | 8 casts, 3.6 s | 16 casts, 7.2 s | 32 casts, 14.4 s |
  | Player, heavy rotation (Confringo, Diffindo, Bombarda, Incendio, Expelliarmus, Stupefy, then Basic) | 5 casts, 2.2 s | 7 casts, 3.2 s | 10 casts, 4.5 s |

  In live fights Protego, dodges and misses stretch these several-fold; the ordering is what the table controls.
- **Counter-attacks deal HL's damage** (`enemy.counter_hl_damage`, `OPENHL_COUNTER_HL_DAMAGE=0` = the player table):
  the `CounterAttack*` row's `DamageLevel` rides `CounterDef::damage` through the hop / counter cast to
  `ServerCasts::damage` (27.5 for `Dmg3_Moderate_1Low`, 37.5 for the captain's escape), scaled like the attacks.
- **Combat XP on HL's shape** (`school/xp.rs`): kills are weighted by HL's `ExperienceActions` family rows
  normalised to the dark wizard (goblins / spiders 0.5, trolls / dugbogs / acromantulas 2.5;
  `school.xp_hl_families`); a cleared bandit camp pays HL's `Challenge_Progress_BanditCamps` 80 × the level
  difference to the players at it (`school.xp_camp_clear`, via the `enemies::CampClears` hook); HL's
  `ExperienceLevels` curve is a switch (`school.xp_curve_hl`, off: our 50-level curve stays). XP flows the same with
  `--progression on` and `off` (ungated students, cap 50).
- **Spell × target matrix** (`combat::sim::spell_effects_land_on_players_as_on_enemies`): every duel-pool spell and
  Transformation cast at a player and at a poacher through the real plugin. Holds follow HL's `DurationPlayer` /
  `DurationCharacter` (Levioso 3 / 8 s, Glacius 3 / 10, Arresto 3 / 15, Petrificus 4.867 / 30, Transformation 3 / 15);
  Stupefy 2 s and Expelliarmus 3 s on both; Accio, Depulso, Flipendo and Descendo move both; damage is the table's on
  both; only characters burn (Incendio, Confringo). No holes found: nothing changed in `resolve_gated`.
