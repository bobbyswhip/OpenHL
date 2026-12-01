# SFX & ambience (design note)

Source: docs/research/audio-music.md §1 and §4 ("Later" — the same extract -> `ww2ogg` -> Ogg
pipeline applies unchanged to the other ~800 SFX/ambience/UI/spell banks), docs/research/world-objects.md
(Ak components on objects), M5b (music), M4c (voices).

**Done when:** footsteps, ambience beds, door/chest sounds, spell cast/impact/Protego, UI
clicks/hover and broom wind all play HL's own recorded audio, decoded straight from the player's
install **at runtime** (no hlconv step) and cached once converted.

## What's different from music/VO

M5b and M4c convert their one (music) or ~260 (dialogue) banks **once, offline**, through
`hlconv`/CUE4Parse, and the client only ever reads the resulting `.ogg`/`*.json` cache. SFX is the
opposite shape: ~1,240 banks total, almost all small and single-purpose (one per door type, one
per spell, one per UI screen, dozens of ambience beds...), used unpredictably at runtime (which
footstep surface, which spell, which door). Pre-converting all of them doesn't fit the "on demand,
cached" brief, so this milestone ports the Wwise bank/HIRC/`.wem`→Ogg path into **`hlassets`
itself** (pure Rust, no hlconv/CUE4Parse at runtime) — the same "runtime asset core" category as
mesh/texture/level decode (`docs/design/runtime-assets.md`), not the hlconv-offline category music
and VO are in.

## The bank format (confirmed live, Steam build 20773316)

A Wwise `.bnk`'s outer chunks (`BKHD`/`DIDX`/`DATA`/`HIRC`) and the HIRC object framing
(`u8 type, u32 size, u32 id, byte[] data`) are exactly what `tools/hlconv/src/WwiseChunks.cs`/
`MusicBank.cs` already decode for music — ported to Rust unchanged (`crates/hlassets/src/wwise.rs`).
SFX banks use different HIRC object types than music's switch/playlist/segment/track nodes:

| Type (confirmed via CUE4Parse's `EAKBKHircType` enum, reflected during this work) | Decoded as |
|---|---|
| 2 `Sound` | leaf media reference — same `AkBankSourceData` layout `VoiceBank.ReadSound` already proved against real VO banks, ported verbatim |
| 5 `RandomSequenceContainer` | a weighted playlist (footstep variation, UI click variants, ...) |
| 6 `SwitchContainer` | one state/switch group -> flat `value -> child node ids` map (the footstep surface switch) |
| 7 `ActorMixer` | plain grouping |
| 14 `Attenuation` | distance curve(s) + an optional cone |
| 3/4 `EventAction`/`Event` | reused verbatim from `MusicBank.cs` (proven against both music and VO banks already) |

`NodeBaseParams` (the struct every type above embeds) is `MusicBank.ReadNodeBase` ported
field-for-field — Wwise reuses this one struct across every hierarchy type, so the already-proven
music-domain reader applies unchanged.

**Two things the public format write-ups don't settle, nailed down here against real bytes**
(method: a from-scratch CUE4Parse-based oracle — `WwiseReader`/`Hierarchy[]`, part of the
NuGet dependency hlconv already uses elsewhere, reflected to confirm field names/order, not
guessed — cross-checked against this reader's own `MusicBank`-style "every object must consume
its declared size exactly" self-check, run on `footsteps_akb.bnk`'s real 962 random-sequence +
62 switch containers):

1. `RandomSequenceContainer`/`SwitchContainer` read their container-specific fixed fields (loop
   count / transition time / mode, or group id / default switch) **before** `AkChildren`, not
   after like music's own `RanSeq`/`Switch` nodes do. Confirmed by locating a known child id
   (152101268, independently read from the CUE4Parse oracle) in the raw bytes and finding the
   24-byte ranseq-params block sitting exactly between `NodeBaseParams`'s end and the children
   count — `TransitionTime` landed on a plausible 1000.0 only with this order.
2. `AkSwitchParams` (the per-switch-value fade entry) is 14 bytes, not the textbook-plausible 15
   (`is_first_only`/`continue_playback` share one packed byte, not two) — found by matching the
   object's declared size exactly to a known 5-package switch container (`group=3381515358`, the
   footstep surface switch) byte-for-byte against the oracle.
3. `CAkAttenuation`'s curve array is `[height_spread:u8][cone_enabled:u8][cone if enabled][7
   curve-usage-slot bytes][curve_count:u8][curve_count × {scaling:u8, points:u16-counted
   (x:f32,y:f32,shape:u32)}][RTPC list]` — reverse-matched by locating the exact float bytes of a
   real curve (4000.0, 550.0, 65.0, -1.0) in a 78-byte Attenuation object and working outward from
   them.

**Decode coverage, measured against real retail banks** (`cargo run -p hlassets --example
sfx_probe -- <bank>`): `footsteps_akb` 9,119/9,425 Sounds + 962/962 RandomSequenceContainers +
62/62 SwitchContainers + 3/3 Attenuations + 1/1 Event (99.5% of all decodable objects);
`spells_protego_akb`, `ui_menu_akb`, `interactiveobjects_bp_housechest_akb` 0 errors;
`interactiveobjects_bp_door_template_akb` 1/220 Sound failures; `btt_hoverbroom_akb` 2/135. The
remaining Sound failures are a plugin-sourced variant (non-file source, e.g. a tone generator) of
`AkBankSourceData` carrying extra plugin-parameter bytes this reader doesn't parse yet — logged
and skipped per-object (the same error-tolerant pattern `MusicBank`/`VoiceBank` already use), never
fatal to the bank.

## Name recovery

Music's switch-container tree has no name table and needs brute-force FNV hash-cracking
(`MusicNames.cs`) to label anything. SFX doesn't: every other Wwise domain's events are **also**
named `.uasset`s under `/Game/WWise/Events/<Category>/**` in the normal IoStore containers (not the
legacy banks) — confirmed live: 15 of `spells_protego_akb`'s 19 event ids matched real asset leaf
names on the first try (`spell_protego_on`, `spell_protego_off`, `protego_shockwave`,
`spell_protego_deflect_good/perfect/rico`, ...), by simply hashing the install's own real path
components (`hlassets::wwise::names::scan`, `crates/hlassets/src/wwise.rs`) — no affix-combination
search needed. `Sfx::find_event` (`crates/hlassets/src/sfx.rs`) wraps this for a caller that already
has an open `hlassets::provider::Provider`.

## Runtime path (`crates/hlassets`)

- `wwise.rs`: `Bank::parse(bytes)` — the HIRC reader above, plus `wwise::names::scan` and
  `wwise::vorbis::to_ogg` (Wwise-Vorbis `.wem` -> standard Ogg Vorbis via the `ww2ogg` crate — the
  same BSD-3 header/codebook-rebuild tool hlconv's `Ww2Ogg.Core` wraps in C#, now also available as
  a maintained Rust port — with the same codebook-library fallback and peak-based decode-sanity
  gate `MusicExport.ToOgg` uses, here via `lewton` to decode the first 8s and check the peak stays
  ≤ 2.0; a wrong codebook "decodes" too, just to loud noise, so this is the actual noise/clipping
  check).
- `sfx.rs`: `SfxCache` — finds a bank in the retail legacy paks by name (own lightweight pak index,
  not the full IoStore `Provider`, since SFX never needs it except for name recovery),
  `LoadedBank::event_media`/`resolve_media` walk Event -> EventAction(Play) -> container tree,
  applying switch states and picking a random-sequence entry, down to Sound leaves; `ogg_path`
  converts+caches a media id's `.wem` under `%LOCALAPPDATA%\OpenHL\cache\<build>\rt\sfx\<id>.ogg`
  (first use only; the `rt` runtime cache's usual eviction/stamp rules apply, see `cache.rs`).

## Client (`crates/client/src/sfx/`)

One `SfxEvent` message queue (`mod.rs`), drained by `play_queued`: resolve -> convert/cache -> kira
spatial playback (own `AudioManager`/listener, the same `add_spatial_sub_track` pattern M4c voice
already uses) for world sounds, centered on the listener for UI (no distance attenuation). Loops
(ambience, wind) go through `set_loop(key, Option<LoopWant>)` — starts/retargets/stops a named
loop, 1.5s fade either way; one-shots are pruned by their own duration.

Wired, in the brief's order:

1. **Footsteps** (`footsteps.rs`) — every entity with `Locomotion` (player, remote players, NPCs
   alike: one shared component, per `docs/research`'s locomotion doctrine), distance-stepped
   (~0.42 m/step) rather than foot-contact-triggered: `AnimExport.cs` exports a clip's curve/bone
   tracks today, not `AnimNotify`/`AnimNotifyState` events, so there's no baked contact marker to
   read yet — the brief explicitly allows distance as the alternative. Surface: resolved through
   the footstep bank's own switch (`rules::footstep_switch`, keyed on the real group id
   `3381515358`); every step uses the switch's own `default_switch` today, a real HL sound, just
   not surface-specific — see Later.
2. **Ambience** (`ambience.rs`) — one looping bed per world-stream region *kind* × day/night,
   `assets/sfx/ambience.ron` (castle wing, interior, town, town interior, overland, each a real
   `reverb_*`/`ambience*` bank). A seed, not a curated per-biome pass.
3. **Doors/chests** (`objects.rs`) — the first real reader of `objects::InteractChanged` (fired by
   `objects::behave::apply_requests` since M3, previously `#[allow(dead_code)]`/unread): an
   open/close edge plays the door/chest bank's lowest-id event.
4. **Spells** (`net/combat.rs::play_fx`/`body_state`) — `SfxTarget::FirstEvent` per spell bank on
   Cast/Hit/Impact/Fizzle; Protego specifically uses its three name-recovered events
   (`spell_protego_on`/`_off`/`_deflect_good`) on shield raise/lower/block.
5. **UI** (`sfx/ui.rs`) — `ui_theme::button_visuals`'s own `(&Interaction, &HlButton),
   Changed<Interaction>` chokepoint, reused for a sibling sound system: hover and press both fire.
   Wired into the in-game HUD/menus (`play::main`'s app); **not yet into the standalone launcher
   app** (`launcher::frontend::run` builds a separate `App` that doesn't add `SfxPlugin`) — see
   Later.
6. **Mounts/broom** (`mounts.rs`) — a wind loop on the local player only (what the listener hears),
   gained -24..-6 dB by `Locomotion.velocity.length()` up to 25 m/s, active while `MoveMode::Broom`
   or `MountFly`.

## Verify

- `cargo run -p hlassets --example sfx_probe -- <bank substring> [object id]` — parses a real bank,
  prints the HIRC census, per-type decode counts/errors, a sample switch's groups/values, and
  converts one resolved media end to end (wem bytes, ogg bytes, decode peak). This is the
  event→media resolution + decode-sanity check the brief asks for; run per-category (footsteps,
  a door bank, a spell bank, UI, reverb, broom) during this work, numbers above.
- `cargo run -p hlassets --example event_names_probe -- <keyword> [target ids...]` — lists real
  `/Game/WWise/Events/**` asset paths matching a keyword and which ones hash-match given ids (used
  to confirm Protego's name recovery).
- In game: `openhl play ... ` with `RUST_LOG=info` shows `sfx: on (...)`/`sfx: off (...)` at
  startup and any per-bank/per-media resolution warnings; a scripted walk (`--autotest` or a bot)
  through a footstep-bearing area plus a door and a Protego cast exercises items 1/3/4 end to end.
  **Not run this session**: the owner already had `openhl`/`openhl-server` windows open
  (`tasklist` showed two `openhl.exe` + `openhl-server.exe`), and the standing rule is one window
  at a time / never disturb a session already open — the live walk-and-log pass is the one
  verification step still pending a free window.
- Clippy: `cargo clippy -p hlassets --all-targets` and `cargo clippy -p client --bin openhl` are
  both clean (the one pre-existing `shared::movement` type-complexity warning predates this work).

## Risks / known gaps (stated plainly)

- **No physical-material -> footstep-switch table yet.** `terrain.rs`'s exporter already captures
  `physical_materials` per landscape section (`docs/research`'s terrain findings), but nothing on
  the client reads it, and StaticMesh floors (castle interiors) have no physical-material data
  exported at all. Every footstep plays the switch's `default_switch` until this is wired — not
  wrong, just not surface-specific.
- **~3% of Sound objects in a typical SFX bank don't decode** (a plugin-sourced `AkBankSourceData`
  variant, not the plain file-source one `VoiceBank.ReadSound`'s layout covers). Logged, skipped,
  never fatal; a RandomSequenceContainer that only ever picked one of those entries would be
  silent rather than falling back to another — not observed in the sampled banks (all had other,
  decodable entries) but not structurally ruled out either.
- **Door/chest open vs. close aren't distinguished** — both edges play the bank's lowest-id event
  (a real sound, just not open/close-correct). Mid-motion creak/staircase-move/clock-tick/fire-
  crackle sounds (reading `Door`/`Chest`/`Staircase`'s own progress, the way `objects::light::flicker`
  already drives torch flicker) aren't wired at all yet.
- **Ambience is one bed per region *kind*, not per placed Ak actor.** HL places individual
  `BP_Audio_Actor`/`ambient_audio_triggerbox`/room-tone instances per `docs/research`; reading
  those out of the world export (same shape as the `ak_portal`/`ak_room` acoustic graph
  `worldindex.rs` already captures for doorways) is a follow-up, not attempted here.
  `assets/sfx/ambience.ron` is a 5-entry seed, not a curated pass.
- **Spell sounds use the bank's lowest-id event for everything except Protego** (which has real
  name recovery for its three key events). The other 7 spell banks' cast/impact/fizzle sounds are
  real HL audio, just not the *specific* cast-vs-impact event — extending the name-recovery
  approach (proven on Protego) to each is mechanical, not attempted for all 8 this session.
- **UI sounds aren't wired into the standalone launcher app**, only the in-game HUD/menus inside
  `play::main`. The launcher's own `App` (`launcher::frontend::run`) would need `SfxPlugin` added
  the same way.
- ~~Attenuation curves are decoded but not yet applied~~ **Applied since RC23** (`sfx/mod.rs`
  voice manager): every positional one-shot takes the bank's own `Attenuation` for its node chain
  (`Bank::attenuation_of`, via the `AttenuationID` property — id 70 in HL's banks, calibrated from
  the data — inherited down the actor-mixer chain). Wwise stores a dB-scaled curve as *linear gain
  minus one* (`eScaling` 2: `(0,0) -> (4000,-1)` is 0 dB to silence at 40 m, eased by the segment
  shape, **not** "-1 dB"); `Attenuation::volume_db` / `lpf_at` evaluate that, and kira's own linear
  1–100 m fade is turned off (`attenuation_function(None)`). Measured on the retail
  `footsteps_akb` (`sfx::tests::footstep_attenuation_is_read_from_the_retail_bank`): max 30 m,
  -5.4 dB / LPF 10 at 10 m, -19.4 dB at 25 m. Sounds under -48 dB are not started (virtual
  voices); per-event instance limits follow the bank's `u16MaxNumInstance` (none set in
  `footsteps_akb`, so the default 6 applies) with 40 voices overall, oldest evicted; a queued
  one-shot older than 250 ms is dropped rather than played late (the RC22 footstep burst); one
  listener->source ray through the scene colliders gives -9 dB + a 1.1 kHz low-pass behind walls.

## Backlog item 8 live check (2026-10-01)

The one verification step sfx.md itself left pending ("a scripted walk... through a footstep-
bearing area plus a door") finally ran, piggybacked on the mount and gear/inventory bot test
sessions (`%LOCALAPPDATA%\OpenHL\scratch\verify\mounts\client.err`,
`...\verify\inv\client.err`, `...\verify\spells\client.err` — walking, jogging, sprinting, a
door/vendor screen, and all 17 spell casts): `sfx: on (<install>, legacy paks indexed), audio on`
at startup in every run, no crashes, no warnings beyond the already-documented ~3%-of-Sound-
objects-per-bank decode gap (`footsteps_akb.bnk`, `interactiveobjects_bp_door_template_akb.bnk`,
`btt_hoverbroom_akb.bnk` each logged their known handful of failures and kept going). No new
gaps found; nothing here changed.

## Later (not this milestone)

Full per-area ambience curation (per the `BP_Audio_Actor` placements, not per region kind);
physical-material -> footstep-switch table; per-spell name-recovered cast/impact events for the
remaining 7 spells; door/chest open-vs-close distinction + mid-motion creak/staircase/clock/fire
sounds; launcher-app UI sounds. (Attenuation curves and voice budgeting landed in RC23 — see "Known
gaps" above; footsteps from a 95-NPC Great Hall did get there in RC22.) Still open on footsteps:
`AnimExport` notifies (today the heel strike is detected from the foot bones' world speed,
`sfx::footsteps::FootPlant`), HPF curves, Wwise's real `AkCurveInterpolation` Log/Exp formulas
(approximated), and creature/mount foley banks (beasts and mounts are skipped, not given human steps).
