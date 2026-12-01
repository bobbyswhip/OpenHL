# OpenHL-rs — Roadmap (DRAFT for approval, 2026-09-29)

Each milestone ends in something you can launch and judge. None starts until
its one-page design note is approved.

| # | Milestone | Done when you can… |
|---|---|---|
| M0 | **Foundation** — workspace, install locator, pak index, SQLite extract, cache layout | run `openhl doctor` and see your HL install found, ~94k packages indexed, the game DB opened (e.g. "176 fast-travel points") |
| M1 | **First character** — `hlconv` converter; player skeleton + body/head/hair meshes + idle/walk/jog/sprint anims → Bevy | open a viewer window and orbit an HL student model that plays its real idle and walk animations with correct materials |
| M2 | **Walk the courtyard** — convert the Clock Tower Courtyard sublevels; tnua controller; our animation state machine; third-person camera | run around the real courtyard in WASD with smooth locomotion blending and collision |
| M3 | **Two players** — headless server + lightyear; input prediction for you, interpolation for others; rubber-band corrections | launch server + two clients and watch each other walk around smoothly, with forced lag showing clean corrections |
| M4 | **Character creator** — modular pieces on the shared skeleton, our own appearance catalog, creator UI, replicated appearance | build a character (head, hair, skin, outfit, robe, house colours) and see another player in theirs |
| M3b | **All movement modes, server-authoritative** — broom flight, hippogriff/graphorn mounts, swimming, falling; shared simulation + mount/dismount inputs + per-mount anim sets | fly a broom or ride a hippogriff with another player watching it smoothly |
| M4 (expanded) | **Full character customization** — every HL creator option (body, head, complexion, scars/freckles/makeup, hair, eyes, voice, all gear/transmog, house) replicated compactly | build any HL character and see other players exactly as they built theirs |
| M4c | **Voices & dialogue** — NPC dialogue + ambient barks, player voice types, subtitles, lip-sync on our heads; server decides who speaks | hear students and villagers talk with moving lips, the same for every player |
| M4d | **Seasons** — server calendar drives HL's seasonal sublevels (snow in winter, Halloween pumpkins, Christmas decorations), seasonal landscape/foliage/proxies, post-process and music | the whole server sees snow fall on the castle in winter and pumpkins appear at Halloween |
| M4a | **School & village population (server)** — students on HL's class timetable, Hogsmeade/village NPCs, navmesh walking, interest-driven spawning; basic behaviours first, scaled later | watch students walk to class at the scheduled times and villagers go about Hogsmeade, identical for every player |
| M4b | **NPCs & creatures** — server-spawned NPCs with non-human skeletons, per-type data-driven anim sets, server-side AI | spawn a troll/hippogriff/spider from the server and watch it walk and animate for every client |
| M5 | **The castle** — cell streaming for the castle interior + fast-travel points | walk from the courtyard through the castle with areas loading around you |
| M5b | **Music & audio** — HL's own Wwise music decoded from the install; area- and state-driven score (regions, combat, flight, mounts, menus) with crossfades; ambient audio later | walk from the courtyard to the grounds and hear the score change; start a duel or mount a broom and hear it switch |
| Later | **NPC chat & voice chat** (deferred by owner 2026-09-30) — our own AI character audio; live LLM NPC conversation with streaming TTS + streaming lip-sync; player voice chat with audio-driven lip-sync. Plan: docs/design/M4c-voices.md "Direction" | talk to an NPC and hear it answer in character with matching lips; hear other players over voice chat with moving lips |
| M9 | **Voice chat** (owner 2026-10-01) — mic capture, Opus, server relay with proximity/mute/rate limits, jitter buffer + FEC/PLC, 3D kira playback on the speaker, raycast wall muffling, F1 settings + speaking indicator + mouth hook, transcription tap (stub). BUILT 2026-10-01, docs/design/M9-voice-chat.md; real-mic + windowed UI check pending the owner | hold V and talk to a player standing next to you; walk away and they fade out; walls muffle them |
| M6 | **Spells & PvP** — casting layer, projectiles, server-resolved hits, health/mana HUD, infirmary respawn | duel another player with server-decided hits and respawn |
| M7 | **Brooms** — flight movement mode, broom anims, flight streaming | fly over the grounds with other players visible |
| M8 | **Open world & scale** — Overland tile streaming, interest management tuning, persistence, auth | log in, keep your character, and see many players across the map |

## Decisions

Status 2026-09-29: M0 done. M1 done (textured male + female student with HL
animations in `openhl view`; known gaps: eyelash texture, hair shading).
2026-09-30: M3b, M4a, M4, M4c, M4d designs APPROVED (docs/design/). In progress: runtime
asset core (P1 + world index), M2.6 world objects, M3 multiplayer, M4 customization, M4c voice
pipeline, visuals. Queued (owner priority): M6 spells/PvP right after M3 (same agent), then M3b, then M4a; M4d after the world index; M2.6 interiors
streaming after the asset core.
## Integration backlog (owner: "keep integrating what we haven't added", 2026-10-04)
Done recently: launcher (one app, background load, HL UI), day–night + night lighting, HL LOD
tiers (shell/proxy/detail), art-style/mood pass, materials (decals/glass/lake/barriers).
Order (each = one agent, ≤3 concurrent):
1. SFX & ambience (HL's ~800 Wwise banks: footsteps by surface, doors, spells, creatures, UI, area ambience beds, weather) — IN PROGRESS
2. Enemies & wildlife (M4b): bandits/dark wizards/goblins/trolls/spiders/poachers with server AI + combat; ambient wildlife (birds, owls, deer, cats…) — FIRST SLICE BUILT 2026-09-30 (docs/design/M4b-enemies.md: dark wizards/poachers, trolls, wolves, spiders, deer/hare/owl/cat from HL's placed spawn volumes + ambient areas; server terrain collision added; goblins/inferi art next)
3. Floo fast travel + map UI — BUILT 2026-10-01 (docs/design/floo-map.md: `FastTravelLocations`'
   real `ShowOnMap` rows, not `IsFloo`; server-authoritative discovery/travel reusing `/tp`'s
   `TpHold`; `M` map screen with HL's own icons/theme, schematic plot not a camera-rendered map
   yet; verified live with screenshots + full discover→travel round trip); **economy sink pass,
   2026-10-02** (docs/design/floo-map.md "Economy"/"Client gating"/"Departure rule"/"Unlocks"/
   "Animations"/"NPC Floo travel": Floo Powder item (distance/destination-scaled cost, two HL
   vendors), departure-range gate (`INTERACT_M`), exactly 3 points pre-discovered for every
   character (Great Hall/Library/Transfiguration Courtyard, owner's override), HL's real
   `Hu_Travel_Floo_*` anims wired in, an unwired NPC-travel hook for the population/schedule
   system)
4. Dungeons & separate worlds (38 + Room of Requirement/vaults) with loading transitions via DungeonEntrances — POLISHED
   2026-10-01 (docs/design/dungeons.md "Gaps/next": dungeon enemies now spawn, world-filtered,
   77 of 159 live spawn volumes routed there; real exit door, not a stand-in, on both client and
   server independently; Room of Requirement basic biome switching via `OPENHL_ROR_BIOME`; a
   `dungeon`/`dungeonexit` bot round trip; a real render-world crash on the way back to the
   Overland found and fixed live. Live-verified end to end (screenshots) for the first time.)
5. Water beyond lakes: rivers, waterfalls, coast/sea, underwater, ripples — PARTIAL 2026-10-01
   (docs/design/water.md: ocean/swamp/pond now export+render via the existing lake pipeline,
   generalized from 2 hardcoded sublevels to every Overland `<CODE>_Water` tile; underwater
   `DistanceFog` + cheap wading/swimming ripples. River/waterfall surfaces not built — they're
   plain meshes on `MM_RiverDefault`/`MM_waterfall*` materials, not a discoverable water actor;
   needs a material-family hook in the generic mesh pipeline, not `export::water`)
6. World interactivity: collectibles (Field Guide pages, Demiguise), puzzles (braziers, moths, Merlin trials, balloons, astronomy), server-owned chest loot — BUILT
   2026-10-01 (docs/design/collectibles.md: server-owned per-player progress for Field Guide
   pages/moth paintings/astronomy tables/Demiguise statues/balloons/chest loot, server-owned
   shared state for braziers (Incendio) + two Merlin Trial types (Lumos, Pulley) chosen because
   they're the only ones with confirmed real Overland DB placements; `L` collection log + toast;
   verified live — the exporter's new `collectible`/`brazier` families confirmed against real
   placed actors, one false-positive class match caught and fixed live (`BP_FastTravel_Brazier_C`);
   Demiguise/balloon/trial classes not live-confirmed this pass, grounded in literal DB values only)
7. Gear/inventory/vendors/potions/plants; remaining spells, Ancient Magic, talents — BUILT
   2026-10-01 (docs/design/gear-inventory.md: server-owned `Inventory`/`GearPower` from HL's
   `GearItems`/`ItemDefinition`/`VendorStocks`; equip changes look (M4 `Appearance`) and M6
   damage; loot consumes M4b's `LootDrops` hook; 26 vendors (buy/sell, no physical placement
   yet); curated potions (Wiggenweld/Edurus/Maxima-equivalent, Invisibility) + Mandrake;
   8 more spells + an Ancient Magic finisher (`Spell::ALL` now 17); `I` screen. `cargo check`/
   `clippy` clean workspace-wide; no live run this pass — a game session was already up when
   this landed (single-window rule). Talents deferred per the roadmap wording.
8. Loose ends: thestral seat, swim live test, mount/dismount anims, true spline-mesh bending, invisible blocking collision, Quidditch pitch, cloth sim for robes, hair strand physics, Hogsmeade on-screen verification — PARTIAL 2026-10-01 (verification pass: gear/inventory/vendors
   fully live-tested end to end for the first time, 2 real server crashes/UX gaps fixed
   (`LootDrops` panic with enemies+wildlife off, silent `VendorOpen` on an unknown vendor); all
   17 spells cast live (`net::bot::find_spell` fix — multi-word spell names were unreachable from
   any bot script before); SFX re-confirmed via the same runs; thestral seat bone fixed (was
   `attachment_mount_01`, a bone that only coincidentally matched `spine02` for the other two
   mounts — docs/design/M3b-movement-modes.md); graphorn/thestral animsets were never registered
   in `play.rs` (fixed) and the graphorn's mounted camera pull-back fixed to its real size;
   per-creature movement capsules (was one fixed human size for every enemy kind — M4b-enemies.md);
   goblin/dugbog skeletons confirmed natively decodable, inferi likely reuse the biped rig.
   Not reached: dungeon enemies/exit/Room of Requirement biome switching (a separate backlog
   item, see dungeons.md), swim live test (code exists, navigation to open water failed this
   pass), mount/dismount transition clips, creature-sized collision only applied to movement
   bodies, not yet to combat sweeps; spline-mesh bending, blocking collision, Quidditch pitch,
   cloth/hair sim, owl perch — all untouched.
9. Polish round (dungeons, Hogsmeade, swim, performance) — PARTIAL 2026-10-01. Dungeons: see item 4
   above, the deepest piece of this pass. Hogsmeade: a live walkthrough (teleported in near the
   high street — a blind cross-country bot walk from the courtyard spawn gets stuck on castle
   walls, same issue as dungeon entrances) confirmed real village geometry/materials, NPCs nearby,
   and the vendor system fully working in Hogsmeade (22 vendors, a real buy catalog) — 7
   screenshots in `%LOCALAPPDATA%\OpenHL\scratch\hogsmeade\`; walking through an actual shop
   doorway (interior streaming) wasn't nailed down this pass (the bot ended up roof-hopping, not
   street-level, from an imprecise teleport height) — see docs/design/gear-inventory.md and
   M4a-population.md for the systems themselves. Swim: still not landed (docs/design/
   M3b-movement-modes.md's own new section) — the `/tp`-to-avoid-Floo-discovery approach works,
   but nobody has written down the Black Lake's real open-water coordinates yet, so three guessed
   points all missed; owl "perch" found to not exist as a behaviour (owls only ever circle).
   Performance: only courtyard re-measured, and it regressed (31.8/54.7 ms vs. the best prior
   23.7/31.2) — not root-caused, plausibly the world's own growth since the last pass (dungeons,
   enemies/wildlife, collectibles, vendors, SFX); castle flight/Hogsmeade/forest-fight not
   re-measured. `cargo check`/`clippy --workspace` clean throughout; release binaries rebuilt after
   a concurrent M8 protocol bump landed mid-pass.
10. Potions, gathering & magical beasts — BUILT 2026-10-02 (docs/design/potions-gathering.md):
   4,153 HL harvest spots (per-player regrowth), HL's 7 recipes at the Potions classroom stations
   and 8 plants at the Greenhouses' potting table as persisted server jobs (one store transaction
   with audit rows), potion effects incl. Focus / Thunderbrew / thrown plants, HL's brewing and
   herbology screens; 58 beast dens with HL's beasts, Nab-Sack capture into a persisted
   collection and by-products. Vivarium nurturing, gear traits and Room of Requirement
   conjuration are the follow-ups.
Deferred by owner: NPC chat/voice chat (live AI dialogue), cutscene video encoding.

M2.5 export done 2026-09-29: 243 regions / 472 tiers / 786k instances, all 196
Overland tiles with terrain, Black Lake + swamp water (30.4 GB cache).
hlconv follow-ups: write material JSON last + re-export missing slot materials on
resume; `world --regions global_*` must keep tiers holding water.json; texture
package-vs-object name mismatch (e.g. T_Cairn_Bag_Open_D); long runs leak memory
(OOM after ~83 tiles).
M2 done 2026-09-29: `openhl play --level courtyard` — real Clock Tower
Courtyard (5,005 instances, UE collision), student with the data-driven anim
state machine, tnua controller at HL speeds, third-person camera. Follow-ups:
BCn texture passthrough (PNG export = 5.7 GB, 1024 px cap, ~22 s texture
load), invisible UE blocking volumes, courtyard-aware autotest. Decisions 1 and 2 APPROVED by the owner. Local
development only — no GitHub remote.

1. **Converter language:** .NET helper on CUE4Parse now, Rust later if ever.
   No Rust library reads HL's zen packages/ACL animations yet; writing one first
   would add months before anything is on screen.
2. **Oodle:** download at first run from the public source FModel uses,
   hash-checked. Revisit the pure-Rust decoder once its licence is confirmed.
3. **First area:** Clock Tower Courtyard (known coordinates, compact, has the
   infirmary nearby).
4. **Name:** `OpenHL-rs` as a working title. Must change before any public
   release (no HL branding).
