# M5b — Music (design note, for approval)

Source: docs/research/audio-music.md.

**Done when:** exploring the castle, grounds, Hogsmeade and an Overland region
plays HL's own score for that area; entering combat, mounting a broom or a
beast, or opening a menu switches music with musical crossfades; all decoded
from the player's install, no Wwise runtime, nothing shipped.

## What we know
- All HL music is ONE Wwise bank: `Phoenix/Content/WwiseAudio/windows/music_akb.bnk`
  (Wwise bank v140) → 169 switch containers, 607 playlist containers,
  1,741 segments, 2,244 tracks, 638 events; audio is Wwise-Vorbis `.wem`
  (loose files in legacy paks 0/1/11).
- The area/state → music wiring is compiled into HL's native code; banks carry
  no name table. So the *music* is recoverable, the *rules* are ours.

## Pipeline
1. **hlconv `music`**: parse `music_akb.bnk` HIRC fully (switch containers →
   playlists → segments → tracks, entry/exit cues, loop points, transition
   rules, stingers), extract the referenced `.wem`, convert to standard Ogg
   Vorbis with **Ww2Ogg.Core (BSD-3)** — no re-encode, lossless repack. Output
   `%LOCALAPPDATA%\OpenHL\cache\<build>\music\` : `*.ogg` + `music_graph.json`.
2. **Recover names (so we know which music is which)**: Wwise IDs are FNV-1
   hashes of lower-cased names. Hash a dictionary of candidates — every event
   name we already have (638, e.g. `EVC_01_M04_FeldcroftExplore`,
   `FGB_01_M12_Combat01_End`), region/location/map names from the game DB
   (Locations, MapHogwartsRegions, FastTravelLocations, Overland tile/region
   prefixes), generic Wwise music vocabulary (Explore, Combat, Stealth, Flying,
   Broom, Mount, Hippogriff, Menu, Day, Night, Interior, Exterior, Intensity,
   Low/Med/High, Castle, Hogsmeade, …) and combinations — and match them to the
   switch-group/state/switch IDs. This is how community tools recover Wwise
   names; it should label most containers without anyone listening.
3. **Our own music director (client, `audio/` module)**: game state =
   `area` (from world regions + DB map regions around the player) ×
   `activity` (explore / combat / flying / mounted / stealth / menu) × time of
   day. A small data file `assets/music/rules.ron` maps state → music
   container ids (seeded automatically from step 2, editable). Plays with
   `bevy_kira_audio` (MIT/Apache): beat/bar-aligned transitions using the
   segments' cues, crossfades, combat intensity layers where the graph has them,
   stingers on state changes. Volume settings + mute key.
4. **Curation fallback**: `openhl music` — a small browser that lists every
   container with its recovered name, plays it, and lets us tag unlabeled ones
   into rules.ron. Only needed for whatever step 2 can't name.

## As built (2026-09-29)
- **Converter**: `hlconv music` (tools/hlconv/README.md). All 1,094 referenced media converted (aoTuV codebooks,
  chosen per file by decoding), 2.4 GB `.wem` → 2.6 GB `.ogg`, 47.5 h of segments. Graph + names in the cache.
- **Native export (2026-10-06, release blocker)**: players have no hlconv, so the export is ported to
  `crates/hlassets/src/music/` (`bank.rs` = MusicBank.cs, `names.rs` = MusicNames.cs, `mod.rs` = MusicExport.cs,
  `json.rs` = System.Text.Json's exact output form). `openhl prepare` builds it with progress; otherwise the
  client builds it on a worker thread at first launch (HUD: "music: preparing ...") and starts the director when
  `music_graph.json` lands (written last, atomically; an interrupted run resumes, existing `.ogg` kept).
  `openhl music` builds it too. ~11-15 s for all 1,094 files on 8 threads, 2.6 GB.
  Verified against the hlconv-written cache (`cargo test -p hlassets --release music::tests::matches -- --include-ignored`
  with `OPENHL_MUSIC_TEST_OUT=<scratch>`): all 1,094 `.ogg` byte-identical, `music_graph.json` the same size and
  semantically identical except 29 names that differ only in letter case (hlconv kept whichever case variant its
  hash-ordered file enumeration met first; the port picks the Title_Case spelling deterministically; ids, and
  so `rules.ron`, are unaffected). Porting it found an `oozextract` bug (a 4-byte bit load shortened at the end of
  the input) that failed 6 music `.wem` in pakchunk0; fixed in `vendor/oozextract/src/decoder/mod.rs` ("OpenHL patch").
- **The rules are HL's, not ours, after all**: the bank's switch containers key on HL's own state groups
  (`Location_General`, `Location`, `TimeOfDay`, `AvatarMount`, `EnemyProximity`, `Enemies`, `Season`, the
  mission groups…), and name recovery labels them. So the director does not pick containers: it sets those
  states and evaluates HL's own decision trees from the bank's single root switch (#269109809) — castle suite,
  exterior/overland suite, broom and hippogriff flight, combat by enemy type, Hogsmeade rings, menu, day/night,
  winter all fall out of HL's data. `assets/music/rules.ron` maps area × activity × time of day → those states.
- **Player** (`crates/client/src/audio/`): kira clock scheduling; segments start on their exit/entry cues
  (pre-entry and post-exit tails honoured), playlists follow sequence/random × step/continuous, loop counts,
  weights and avoid-repeat; transitions use the changed switch's rule (sync immediate/grid/bar/beat/marker/exit,
  fade-out time/offset/curve, fade-in, entry cue / same time / last exit position, transition segments), with a
  1.5 s crossfade where no rule applies. Stingers (2026-10-15): HL's music events (`Music_Stinger_BroomMount`,
  `_Chest_Open`, `_MerlinPuzzleSolve`, `_Revelio_PeterM`, `_PlayerXP_LevelUp`) play their stinger segment over the music,
  resolved as Wwise does (trigger stingers on the playing branch, or HL's state-driven `Music_Stinger_Override`
  selector), with the stinger's don't-repeat time. Activities come from gameplay (`audio/activity.rs`: engaged
  hostile creatures or a PvP exchange with a 6 s hold, broom, flying mount or ridden graphorn, Disillusionment), and
  the front end's menu music and the world's music are a hard cut (1 s fade-out, then the new music), never overlapping.
  Escapes: `docs/properties/env-escapes.md`.
- **Deliberate deviations**: a container entered fresh never opens on one of HL's silent "rest" segments (HL's
  castle playlist alternates cues with 120 s of silence); area changes are debounced 1 s; fade curves are
  approximated with kira easings.
- **Verify**: `openhl music --resolve "G=V;…" | --area <region> [--activity a] [--night] | --list | --tree <id>
  | --play <id> [--seconds N] [--dry] | --verify [N]`; in game `openhl play --world` (M mute, -/= volume, F9 force
  activity, F10 readout) or `openhl level --world --music --autopath …` (logs every state → container switch).

## Later (not this milestone)
Ambient beds and SFX reuse the same pipeline for the other ~800 banks
(footsteps, spells, UI); voice lines.

## Risks
- Name recovery may leave some region themes unlabeled → a listen-and-tag pass.
- Wwise interactive details (random/sequence weights, exact transition sync)
  are approximated by our player; musically close, not bit-exact.
- Size: music `.wem` subset only (not the full 5.2 GB of audio).

Effort: ~2–3 weeks for a solid v1 (research estimate); can run in parallel
with M2.5 and M3 because it touches separate code.
