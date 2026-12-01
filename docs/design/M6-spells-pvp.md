# M6 — Spells & PvP, server-authoritative (design note, for approval)

Sources: old repo docs/COMBAT.md + server/spells.py / spells_gamestats.py (27 spells from HL's
`SpellDefinition`: school, cast type, damage, mana, cooldown, range, projectile speed ~8000 uu/s,
CC effect/duration), docs/research/world-objects.md (VFX families), M3 as built.

**Done when:** two players duel in the courtyard: cast from a spell bar with HL's cast
animations, wand and VFX; projectiles fly and hit or miss for both identically; Protego blocks;
dodging works; health/mana HUD updates; knocked-out players respawn at the infirmary; nothing
the client claims about damage is trusted.

## Rules (from COMBAT.md, kept)
Server decides every outcome. Players are players — no NPC boss bars, battle music or hard
lock-on; health shown overhead; death = server event → infirmary respawn.

## Data
Spell stats from HL's `SpellDefinition` (+ curated table we own for PvP balance). Cast/impact
animations (wand cast clips as an upper-body masked layer in the biped anim set), wand meshes,
projectile/impact VFX rebuilt in our particle system (objects module) from HL's textures/params,
spell SFX (Wwise SFX banks via the music/VO pipeline).

## Netcode
- Input: `CastSpell{spell, aim_dir, target?, input_tick}`; Protego/dodge as inputs.
- Server validates (cooldown, mana, range, line of sight), spawns the projectile as a replicated
  entity simulated with the same shared code; hits resolved on the server with **lag
  compensation** (rewind targets to the shooter's view time, bounded); damage/CC/knockback
  applied server-side, replicated as events + state (`Health`, `Mana`, `Status`).
- Client: predicts its own cast (animation + VFX immediately), server confirms/denies
  (`castdeny` rolls back the VFX); remote casts play from replicated events.
- Anti-cheat: rate/cooldown/mana/range/LOS all server-side; aim sanity checks.

## Scope for M6
Core duel set first: Basic Cast, Stupefy, Expelliarmus, Levioso, Accio, Depulso, Incendio,
Confringo, Protego, dodge roll; KO + infirmary respawn; HUD (health, mana/ancient energy
replaced by our mana, spell bar, cooldowns); duel zones optional flag (PvP on/off by area).
Then the remaining spells, spell loadouts, combos, NPC combat (with M4a/M4b).

## Order
Health/mana/KO/respawn → cast pipeline (input → server → replicated projectile → hit) with
Basic Cast → Protego/dodge → the core set with VFX/animation → HUD polish.

## As built (2026-09-30)

### Shape
- **Shared** (`crates/shared/src/combat.rs`): the whole rulebook, used by server and client alike.
  - The spell table (8 spells) and CC effects.
  - Constants for health/mana/regen/KO/Protego/dodge/cooldowns/rewind/rate limits.
  - Replicated components: `Vitals`, `CombatState` (KO/stun/disarm/knock/Protego/i-frame deadlines, all in server ticks), `Cooldowns`, `PlayerId` (peer id; lightyear 0.30 has no component entity-map API) and `Projectile` (replicated once).
  - Messages: `CastSpell` C→S with `view_tick`, `CastResult` S→C, `SpellFx` S→C.
  - Geometry: `wand_tip`, a segment-vs-capsule sweep, the cone test and `PosHistory`.
  - `Projectile::pos_at(tick)` is deterministic, so a bolt is one message and both sides draw the same line.
- **Input** (`movement.rs`, `net.rs`): Protego and dodge are `PlayerInput` bits. That keeps them predicted, and makes them rollback- and replay-safe.
  - Dodge is a tnua `TnuaBuiltinDash` of 3.5 m in 0.35 s: sideways/forward along the move direction, backwards when standing.
  - `gate_combat_input` zeroes input while stunned/KO and drops dodge on cooldown. It runs in the same FixedUpdate slot on the server and the predicting client, so neither side ever diverges on it.
- **Server** (`crates/server/src/combat.rs`) decides everything.
  - Casts are validated: alive/not stunned/not disarmed, per-spell cooldown + global 0.3 s, mana, aim sanity, ≤ 6 casts/s. Then mana is paid, cooldowns set, and either a replicated `Projectile` is spawned or the Incendio cone is resolved on the spot.
  - Projectiles step each tick in FixedPostUpdate. A world ray runs first (character bodies excluded), then capsule sweeps against every other player **where they were `rewind` ticks ago**. `rewind = min(now − view_tick, 15)`, and `PosHistory` holds 40 ticks.
  - Protego blocks inside ±80° of facing and drains 6 mana/s. A blocked hit costs half its damage in mana; Depulso breaks it.
  - Dodge gives 0.3 s of i-frames and has a 1 s cooldown. Stupefy stuns, Expelliarmus disarms, Levioso lifts, Accio pulls, Depulso pushes, Confringo explodes (3 m radius, falloff).
  - At 0 hp the player is KO'd for 5 s, then wakes at the infirmary with full health and mana.
  - A `combat stats:` line is logged every 10 s while anything changed.
- **Infirmary:** the respawn point is HL's `FT_HW_HospitalWing` fast-travel point. The world export only contains `SUB_HospitalWing_Ext` (no ward interior), so the server ray-casts once at startup and uses the highest real surface under the point: (25.75, 46.67, −55.44), 6.4 m below it. When the interior sublevel is exported, that surface becomes the ward floor with no code change.
- **Client** (`crates/client/src/net/{combat,spellfx,hud,wand}.rs`, `anim/`):
  - **Controls:** LMB = Basic Cast, 1–7 = the core set, Q (hold) = Protego, Left Alt = dodge.
  - **Aim:** the crosshair ray, snapped to a remote player's chest within 0.9 m.
  - **Own casts are predicted:** the cast animation and bolt start immediately. A refused cast removes the bolt and shows the reason in the HUD.
  - **Others' bolts and FX** play on the remote-interpolation timeline (`RenderTick`), so a bolt leaves the caster's hand where you see them. Events that involve us play at once.
  - **Upper-body cast layer:**
    - `anim/def.rs` gains `upper_body_root` + `overlays`. The runtime assigns mask groups (upper = the `Spine` subtree, lower = the rest).
    - Overlays play masked over the locomotion machine with `w/(1−Σw)` weights, which is exactly fraction `w` because Bevy's blend node normalises.
    - `play` is one-shot; `hold` stays until released.
    - Clips come from HL: `Hu_*` cast light/heavy, Protego start/loop, hit, dodge L/R, knockdown, KO loop (`assets/animsets/biped.ron`).
  - **VFX** use the objects module's particle system (`objects::vfx`): glowing bolts with trails, impact/block/fizzle bursts with point lights, an Incendio flame cone, and Protego bubbles, coloured per spell.
  - **Wand:** HL's `SK_Wands_Wand01` sits on the `SKT_RightHand` socket and is re-attached if M4 rebuilds the rig.
  - **HUD:** HP/mana bars, an 8-slot spell bar with cooldown fill and a red "can't cast" state, a crosshair, and a banner (KO countdown / Stunned / Disarmed / refusal reason). Overhead health bars sat on other players (grey when KO'd, blue under Protego) until M4b, which removed them (players must not have bars) and gave HL's enemy bar to enemies only (docs/design/M4b-enemies.md). No boss bars, no lock-on.
- **Bots:** `--bot duel` random-walks, casts at the nearest standing player every 1.2–3 s with movement lead, and meets incoming bolts with Protego (40 %) or a dodge (25 %). Script steps `cast <spell>`, `face`, `protego`, `dodge` drive a windowed client for screenshots.

### Results
Run `m6_nolag`: server plus two headless `duel` bots, local UDP, 150 s (logs in the scratchpad `m6_nolag/`).

| Check | Result |
|---|---|
| Casts validated server-side | 25 casts, 0 refused (the bots respect cooldowns/mana) |
| Hits / blocks / misses | 17 hits, 2 Protego blocks (Basic Cast; Confringo), 6 misses (wall impact or range fizzle) |
| Lag compensation | rewind mean 7.0 ticks (116 ms = the 100 ms interpolation delay + ½ RTT), max 14 ticks (233 ms), under the 15-tick cap |
| CC | Accio pull, Depulso push, Expelliarmus, Incendio cone (25 dmg), all resolved by the server |
| KO → infirmary | Bot2 KO'd at 05:57:40.95, respawned 05:57:45.95 (exactly 5 s), region → `hw_hospitalwing` |
| Movement under combat | 0 snaps; corrections mean 0.02–0.12 m; RTT 13–16 ms; 7.5–8 KB/s down and 6–7 KB/s up per client, the same as M3 plus combat |
| Cleanup | all started processes exited on `/quit`; none left |

**Windowed run** (`m6_win1`: server + 2 duel bots + a windowed client with scripted casts and 23 screenshots, local UDP, 3 min):

| Check | Result |
|---|---|
| Combat totals | 125 casts (0 refused), 65 hits, 4 Protego blocks, 49 misses |
| KO / respawn | 4 KOs, 4 infirmary respawns, including the windowed player |
| Rewind | mean 6.8 ticks (113 ms), max 15 (the cap) |
| On screen | HUD bars and spell bar, overhead bars (blue under Protego), crosshair, bolts, bursts, Protego bubbles (own and remote), cast and Protego poses on the upper-body layer |
| Remote avatars | animated 38 ms after spawn |
| Cleanup | all processes exited |

What the screenshots and logs showed, and what was changed afterwards:
- **Bodies didn't turn to aim.** A standing character kept its old facing, so casts and Protego (which is facing-based) pointed the wrong way.
  - `PlayerInput::aim`: the client holds it 0.6 s after a cast (`camera::AimHold`), and Protego counts too. tnua then turns the body to the camera yaw on both server and client.
  - Bolts leave from `cast_origin(pos, dir)`, the wand tip of a body already facing the aim, on both sides.
  - Duel bots turn to their target or the incoming bolt.
- **Spell colours washed to white.** Emissive was too hot (6000 nits), so every colour clipped. Now 1500 / 700 / 900.
- **Incendio drew as big opaque yellow discs.** It is now particle flames, puffs and embers along the cone.
- **Confringo's splash hit its own caster.** The caster is now skipped.
- **The wand failed to load** ("unapproved" absolute asset path). It now loads through the `scratch://` asset source.

These fixes build and pass clippy but **have not been re-run**. Smart App Control blocked the rebuilt server, `target\debug\openhl-server.exe`, at launch (02:30 build, and again at 03:00). Earlier the client `target\debug\openhl.exe` (02:00 build) was blocked once too. I did not rebuild to re-roll.

The small white-blue blob at the bots' necks in the screenshots appears in every frame, with or without Protego. It comes from the M4 appearance build (probably an untextured collar), not from combat FX.
### Known gaps
- Only the 8-spell core set; the remaining HL spells, loadouts and combos come later.
  **Update 2026-10-01** (roadmap item 7, docs/design/gear-inventory.md): 9 more spells landed —
  Arresto Momentum, Glacius, Descendo, Diffindo, "Bombarda" (via `Expulso`'s stats), Flipendo,
  Petrificus Totalus, Disillusionment, and an Ancient Magic finisher — `Spell::ALL` is now 17,
  `Cooldowns`/`Vitals` resized accordingly (protocol bump). Loadouts/combos still later.
- No duel-zone flag yet.
- Spell SFX are not wired (the Wwise pipeline is another agent's).
- The ward interior isn't in the world export, so the respawn lands on the exterior surface below it (see Infirmary above).
- Confringo splash damage isn't counted in the stats line's hit/KO totals (it is logged per target).
