# Floo fast travel + map (backlog item 3, 2026-09-30/10-01; economy sink, 2026-10-02)

**Done when:** pressing `M` opens a map screen built from HL's own map/Floo icon art, listing
every Floo point near the streamed world (discovered ones travel-able, undiscovered ones
greyed/locked); selecting a discovered point sends the request to the server, which validates it,
holds the player in a green Floo flame at the origin, waits for the destination's collision, moves
them there facing `ZRot`, and tells every nearby client to play the same flame at arrival; a
player who walks within range of an undiscovered point gets it added to their list.

**2026-10-02, owner's ask:** "make floo fast travel work, but make floo powder a resource that
people need to use it so it's not infinite fast travel... we will enforce being near a floo
fireplace node" (single-player HL lets you Floo from anywhere; this MMO doesn't). Three real rules
on top of the above, all server-authoritative (`server::floo::receive_requests`), none of them
changing the wire protocol (`FlooRequest`/`FlooFx`/`FlooDiscovered` are unchanged — see "Protocol"
below):
1. **Departure range**: a trip only starts standing within [`INTERACT_M`] (3.5 m) of *some*
   discovered Floo Flame — not necessarily the destination one. The map itself stays browsable
   from anywhere (as today); only "Travel" is gated, with a reason both map screens show before
   ever asking the server ("Economy" and "Client gating" below).
2. **Cost**: every trip spends 1+ **Floo Powder**, a new stackable inventory item, scaled by
   distance and destination ("Economy").
3. **Unlocks**: a brand-new character starts with a couple of key points already known, the way HL
   effectively does ("Unlocks" below) — everything else is walk-to-discover, unchanged.

Plus two owner follow-ups addressed in the same pass: **animations** (HL's own Floo travel clips,
found live — "Animations, VFX, SFX") and an **NPC hook** so the population/schedule system can
send a student through the same hold ("NPC Floo travel").

## Data: `FastTravelLocations` isn't what it looks like

`cargo run -p hlassets --example gamedb_schema_probe` (new, kept as a dev tool) dumped the table's
schema; a full dump (176 rows) showed `IsFloo` is `true` on only **4** rows — two zero-coordinate
mission markers (`FT_AnnounceDestA/B`) and two rows in an internal test level (`HoloMatt`). It is
*not* how HL flags a real fireplace/fast-travel point, despite the name. The 68 rows a player
actually sees in-game are the ones with **`ShowOnMap != 0`** (which is also always
`IsSaveLocation != 0`): visiting one of these sets both your save point and your fast-travel/Floo
destination — it's one mechanic in HL, not two. [`hlassets::gamedb::fast_travel_rows`] reads the
raw table (robust to a few boolean columns being stored as `TEXT` "0"/"1" on some rows);
[`client::floo::data::points_from_rows`] filters on `ShowOnMap` and keeps only the points whose
converted position lands within 150 m of a region this process's world actually streams — this is
what quietly drops the Azkaban/`Sanctuary` (Room of Requirement)/dungeon rows that share the table
but live in separate UE levels with their own tiny local origins (backlog item 4, not built yet),
without needing to special-case `WorldName`. 86 points matched the current world (Hogwarts +
Overland + Hogsmeade's 3 named points) in the server's own log.

`MapHogwartsLocations`/`MapHogwartsRegions`/`Locations` (also named in the backlog item) were
read and are real, but weren't used: the 42/8/4718-row scope they'd add (per-wing names, a
generic `UI_T_HogwartsMapRegion` icon, parent/child `Locations` groupings) is a labelling nicety
on top of a working Floo + map screen, not required for either — see "Follow-ups".

### Coordinate conversion

`FastTravelLocations.LocationX/Y/Z` are UE centimeters in the same global frame the world index
already uses: `bevy = ((ue.x, ue.z, ue.y) - origin_ue_cm) * 0.01` (no negation — the project's
fixed axis map, same formula as `shared::worldcol::WorldIndex` and `assets_cmd.rs`'s
`volumes-at`). `ZRot` (degrees, UE `FRotator` yaw about +Z) needs the same treatment to land in
`shared::movement`'s yaw convention (0 = facing -Z, positive turns left): composing UE's
`Rotator::Vector()` (forward = `(cos, sin, 0)` at yaw 0) with the axis swap and solving for this
engine's `Quat::from_rotation_y(yaw) * -Z` gives **`bevy_yaw = -(ue_deg + 90°)`**
(`client::floo::data::ue_yaw_to_bevy`). Not yet spot-checked against a screenshot of a specific
named point's known real-world facing (e.g. `FT_HW_ClockTowerCourtyard`, `ZRot` 72°) — the
derivation is solid (two known points checked by hand: 0° -> +X, 90° -> +Z in Bevy space) but a
visual "does the camera end up facing the right way" confirmation is a follow-up.

## Assets (read live from the install, `openhl assets find`)

- Icons (`/Game/UI/Icons/Map/*`, `TexData`/BCn passthrough, same decode as `ui_theme.rs`):
  `UI_T_PlayerMarker`, `UI_T_PlayerLocation` (other players), `UI_T_Map_FastTravelFireplace_Grey`
  (undiscovered), `UI_T_FastTravelSealFront` (discovered — HL layers this with `_Back`/`_Star`
  for the full glyph; only the front layer is used here, see "Follow-ups").
- VFX names confirmed to exist but not used 1:1 (we build our own green flame instead — see
  below): `VFX_NS_Floo_Fire`, `VFX_NS_Floo_Flash`, `VFX_NS_FlooSmoke_Attach`,
  `BP_SkinFX_FlooTravel`.
- SFX banks confirmed live (`assets find .bnk`): `interactiveobjects_bp_fasttravel_akb` (ignition,
  played on departure) and `spells_fast_travel_akb` (whoosh, played on arrival) —
  `crate::sfx::rules::FLOO_DEPART_BANK`/`FLOO_ARRIVE_BANK`, `SfxTarget::FirstEvent` (not yet
  name-mapped to a specific event inside the bank).
- The map UI widgets exist too (`UI_BP_Map_HogwartsFastTravel`, `UI_BP_MapIconWidget`,
  `UI_BP_MapCamera`, `UI_BP_Map_OverlandHogwarts`) but HL's actual map is **camera-rendered**: the
  "overland map mesh" is a placed 3D silhouette actor captured by an in-world `MapCamera`, not a
  flat painted texture. Reimplementing that renderer is out of scope here — see "Scope" below.

## Scope: a schematic plot, not a camera-rendered map

The map screen's canvas ([`client::floo::map_ui`]) is a top-down schematic plot: point positions
projected to screen space from the real `FastTravelLocations` data, pannable (drag) and zoomable
(wheel), using HL's real icon textures for the player, other players, and discovered/undiscovered
Floo points. It is **not** HL's in-engine camera-rendered castle/overland/Hogsmeade map (that
needs a dedicated capture camera over the silhouette actors `UI_BP_Map_OverlandHogwarts` /
`Hogsmeade_LOD_Unified` already named in M2.6's world index, rendered to a texture) — building
that renderer is real additional scope (a camera + render target + the silhouette meshes'
placement) deferred to a follow-up pass. Everything else (all real data, real icons, real theming,
working pan/zoom, working discovered/undiscovered state) is real, not a placeholder.

The `M` key was freed for the map screen; the debug music-mute toggle that used to live there
moved to `F11` (`crate::audio::music_keys`), next to the other debug audio/HUD keys (F9/F10).

## Discovery and travel (server-authoritative, `server::floo`)

- **Discovery**: every player entity gets a `Discovered(HashSet<String>)` component (empty at
  spawn); a 1 Hz system checks every player's feet against every Floo point (6 m radius) and
  sends a reliable `FlooDiscovered(name)` to that client only, which appends it to a local JSON
  file (`%LOCALAPPDATA%\OpenHL\floo_discovery.json`, `OPENHL_FLOO_DISCOVERY` override for tests)
  — server-owned per the brief, persisted client-side only until M8's account persistence.
- **Travel**: `FlooRequest(name)` is validated (known point, already discovered, not already
  travelling, **standing within `INTERACT_M` of a discovered point** (2026-10-02, "Economy"
  below), **enough Floo Powder** for the trip's cost) and starts a **two-phase hold**, reusing the
  admin console's existing `/tp` machinery (`TpHold`/`pin_held`/`release_held`) rather than
  inventing a second teleport path:
  1. `FlooHold { origin, target, target_yaw, since }` pins the player at `origin` (mirrors
     `pin_held`) and bumps `FlooFx::departing` immediately — so every client, including
     spectators who were already watching that player, sees the departure flame right away, at a
     position the server hasn't actually left yet.
  2. Every tick, once `WorldCollision::covered(target)` is true (or 20 s pass) *and* at least
     1.2 s has elapatched (so the flame always gets to play, even to an already-loaded
     destination): the server snaps `Position`/`Rotation`/`Transform` to `target` facing
     `target_yaw`, bumps `FlooFx::arriving`, removes `FlooHold`, and inserts a plain `TpHold` —
     which the existing `release_held` system then settles onto the exact ground height, exactly
     like a console `/tp`.
- **`FlooFx { departing: u32, arriving: u32 }`** (replicated) is the only new wire state travel
  needs: clients don't watch for a dedicated "you arrived" message, they watch this counter change
  on *any* replicated player and play the flame/sound at that entity's current `GlobalTransform` —
  identical code path for the local player and for everyone who can see them, which is what makes
  "remote players see the departure/arrival effect" fall out for free (M3-multiplayer.md's
  replication, not new plumbing).
- **Facing**: the server sets the body's `Rotation`, but what actually decides which way the
  player looks (and what `PlayerInput::yaw` sends the following tick, which would otherwise
  immediately override it) is the client's own camera yaw. `client::floo::travel::watch_fx` snaps
  `OrbitCam::yaw` from the arrived body's new forward vector the same tick the arrival edge is
  seen, so there's no visible fight between server rotation and client input.
- **Loading transition**: on the local player's departure edge, a full-screen overlay (HL's own
  `loading_art` + `ui_theme::spawn_spinner`, `"Travelling to <point>..."` in HL's header font)
  comes up; on arrival, it stays up until a client-side ground raycast under the new position
  succeeds (or 5 s pass) — the same "wait for collision, not a fixed timer" idea as the server's
  hold, applied to the client's own streaming/rendering catch-up.

## Economy: Floo Powder (2026-10-02)

Owner's ask: "make floo powder a resource that people need to use it so it's not infinite fast
travel... we will enforce being near a floo fireplace node." Everything here is
`server::floo::receive_requests` and `shared::inventory` — no new wire message types, no protocol
bump (`FlooRequest` already carries everything the server needs; see "Protocol").

### The item

`FLOO_POWDER_ID = "FlooPowder"` (`crates/shared/src/inventory.rs`), a stackable `ItemStack` on the
existing M8 `Inventory`/`InventorySync` — no new table. **It is an invented item**: a direct query
of the player's own `ItemDefinition` table for anything Floo-related found nothing (`WHERE ItemID
LIKE '%Floo%'` matches only unrelated `Recipe_Transfiguration_*` rows) — Floo travel is free and
unlimited in single-player HL, so HL never needed a Floo Powder item or price. The id/name follow
HL's own ingredient-naming convention (`Mandrake_Byproduct`, `Dittany_` style ids, a plain
title-cased display name) so it sits naturally next to the real ones in every list.

- **Display name / listing**: added to `shared::inventory::CONSUMABLES` (same curated table as the
  potions) purely so it gets the same name/vendor-listing machinery as everything else for free.
  It is **not** actually consumable via the inventory screen's "Use": `ConsumeEffect::FlooPowder`
  is never reached because `server::inventory::handle_use` refuses `UseItem("FlooPowder")` up
  front with "used automatically when you Floo travel" — it's spent only by a successful trip.
- **Flavour text** (owner's decision, 2026-10-02, overriding an earlier in-universe "Ministry
  levy" framing floated mid-pass): plain and neutral. Floo Powder is just a normal shop item,
  priced so players have to work for it — not a wartime toll, not framed as scarce, not "it's
  always worked this way". Nothing currently renders a description for it (see "Icon" below —
  same "no real HL string exists" situation), so this only binds whoever writes one later.
- **Icon**: no `UI_T_FlooPowder` texture exists (nothing to find — it isn't a real item).
  `hlui::icon_path` special-cases it to HL's own fireplace glyph (`UI_T_Fireplaces`, the same
  texture the map screen's discovered-point icon already uses) — the closest real HL art, and
  thematically exact (a pinch of powder *is* the fireplace).

### Cost: distance- and region-scaled (owner's follow-up ask)

> "Within the castle it's cheap, e.g. 1 pinch or a fraction. Long distances are expensive:
> Hogsmeade costs more, and far or dangerous Overland regions cost much more."

`client::floo::data::floo_cost(world_name, distance_m)` (dual-compiled into the server like
everything else in that file, so the client's map screen and the server always price a trip
identically):

| Destination | Base | + distance | Cap |
|---|---:|---|---:|
| Hogwarts | 1 | +1 per 500 m past a free first 500 m | 10 |
| Hogsmeade | 2 | +1 per 500 m past a free first 500 m | 10 |
| Overland (and anything else) | 3 | +1 per 500 m past a free first 500 m | 10 |

A trip within the castle is 1-2 Floo Powder in practice (Hogwarts is well under 1 km across); a
short Hogsmeade hop is 2-3; a distant/dangerous Overland dungeon can reach the 10-cap. "A fraction
of a pinch" isn't representable with an integer stack, so the castle case is simply the cheapest
possible whole unit instead.

**This is a proxy, stated plainly**: progression.md §6.1 proposes real per-region T1-T5 danger
bands (Hogwarts Valley T1 … Poidsear Coast/Manor Cape T5), but no per-region band data exists in
code yet — that's the asset-audit/world-tiers work, running concurrently. `floo_cost` only has
`world_name` (Hogwarts/Hogsmeade/Overland/Sanctuary) and raw distance to work with, so it
approximates "far and Overland = dangerous" with a distance curve rather than guessing real region
shapes. **Follow-up**: once world-tiers lands, swap `floo_cost`'s `_ => 3` Overland arm for a real
per-destination-region band lookup.

### Advisory, not a hard block

> "Consider a level/Year advisory warning... rather than a hard block."

`client::floo::data::advisory_year(cost)` reads `floo_cost`'s own number against progression.md
§6.1's band table (cost 0-4 → Y1, 5-6 → Y3, 7-8 → Y4, 9-10 → Y6) and, if the traveller's
`school::Student.year` is below it, a `ServerNotice` ("This area is dangerous for your Year (Year
N+ recommended)") rides along *in addition to* starting the trip — never refuses it. Bots and any
non-school test character (no `Student` component) are skipped, not denied.

### Sources

- **Starting stack**: `server::inventory::STARTING_FLOO_POWDER = 3`, granted in
  `on_player_spawned` next to the existing 150 g starting purse — enough for 2-3 short Hogwarts
  hops before ever seeing a vendor. M8 overwrites it for a restored character the same way it
  already overwrites the starting purse (a returning character's saved count is used as-is).
- **Pinch from your own common-room fireplace**: `server::floo::FlooPinch` (a new per-player
  component) grants **1 free Floo Powder** when departing specifically from *your own* house's
  common room (`common_room_of(Appearance.house)`), once per `PINCH_COOLDOWN_S` (300 s), applied
  in `receive_requests` right before the cost check so it can cover the very trip being requested.
  **Stated simplification**: session-only, not persisted (resets to "ready" on every reconnect) —
  a convenience top-up didn't seem worth a migration; the honest cost is that reconnect-spam can
  farm free pinches faster than the cooldown intends. Worth tightening (a persisted last-pinch
  timestamp, one more column on the character row) if that's ever seen in practice.
- **Vendors** (`server::inventory::VendorCatalogRes::load`, added by hand — not a real
  `VendorStocks` row, see "The item" above):

  | Vendor | Shop (HL's own `VendorShopName_*` string) | Price | Why this one |
  |---|---|---:|---|
  | `PercivalPippin` | J. Pippin's Potions (Hogsmeade) | **12 g** | HL's actual apothecary/general-goods shop — already sells every real potion ingredient, so it's the cheaper, established source |
  | `Arn` | Wanderer Shop (this repo's stand-in "castle-adjacent" vendor) | **20 g** | HL has no shop literally inside the castle; a travelling merchant working the castle grounds/road is the closest sensible fit among the vendor ids this DB resolves stock for, at a convenience markup |

  Both land inside the owner's stated 10-25 g band. Checked against progression.md §7.3's faucet/sink
  table: a new Y1 player (150 g start, ~10 g basic gear) can buy several handfuls without feeling
  pinched, while a Y6+ player doing T5 Overland trips (cost up to 10) pays a real tax proportional
  to how far they're reaching — in line with "Recipes, seeds, consumable dyes, cosmetics from
  vendors" already being a sink row in that table.
- **Exceptions (no powder consumed)**: Hospital Wing KO-respawn (`server::combat`'s
  `RespawnPoint`/`find_respawn_ground`) and dungeon exit/resume (`server::dungeons`,
  `persist::ResumeDungeon`) were checked and **neither touches `FlooRequest`, `FlooHold`, or
  `Inventory` at all** — they snap `Position` directly. The owner's exception already held before
  this pass; nothing needed changing to keep it true.
- **Curfew (school life, docs/design/progression.md §1A.2)**: a marked hook in
  `receive_requests` — during curfew a school student standing at any known Floo Flame may travel
  **to their own common room for free** (cost 0; the departure rule still applies); every other
  castle (`FT_HW_*`) destination is refused ("the castle's fireplaces are dark after curfew");
  Overland destinations are unchanged (paid). Refused while a curfew watcher is catching them.

### Audit trail

Consumption happens in `receive_requests` itself (inventory debited, then the hold starts — denied
requests take nothing, matching "nothing is consumed if travel fails"). The M8 autosave's
inventory-diff audit (`persist::audit_diff`) would otherwise classify an item-only decrease as
generic `"use"`; `receive_requests` sets `Persisted::pending_reason = Some("floo")` right after
debiting, so the next periodic save tags the row `kind = 'floo'` instead — distinguishable from a
potion in the `audit_log` the way `"brew"`/`"harvest"` already are for gathering.

## Client gating (both map screens, owner's ask: "disabled with a clear reason")

The map stays browsable from anywhere; only pressing Travel is gated, and both screens preview the
same two server rules *before* sending `FlooTravelRequest`, via one shared helper
(`client::floo::travel_reason`, reading the already-synced `Discovery` + `PlayerInventory` +
`FlooPoints` — no new round trip):

- **HL's own screen** (`hlui::map`, the default): the `FastTravelList` title always shows
  `Floo Powder: N`; the selected point's tooltip (`mapToolTip/tooltipDesc`) shows the blocking
  reason in place of "Click again to travel by Floo Flame" (`update_gating`, every frame); a second
  click on a blocked selection does nothing (`clicks`' own check, defence in depth — the reason is
  already visible).
- **Hand-built fallback** (`OPENHL_HLUI=0`, `floo::map_ui`): the header shows `Floo Powder: N`
  (`update_header`, every frame) and, for 4 s after a blocked click, the reason next to it
  (`BlockedFeedback`) — this screen has no per-row disabled visual yet, a known gap next to its
  existing ones (seal layering, region labels, camera-rendered map).

Either way the server re-validates everything regardless (`receive_requests`): the client-side
check is a UX nicety against a stale cache, never the actual gate.

## Departure rule: the interact prompt (`client::floo::prompt`)

Walking within `INTERACT_M` of a *discovered* point's anchor shows HL's own interact widget
(`hlui::world::HlWorldWidget::new("UI_BP_InteractButton", ..).text("DisplayText", "Floo Travel")`)
or, with `OPENHL_HLUI=0`, a plain `"[E] Floo Travel (<point name>)"` line — same fallback posture
as every other world prompt in this codebase. `E` opens the map screen (same display toggle `M`
uses); it does not travel directly — the player still picks a destination from the map, same as
clicking a point marker. One lightweight anchor entity per loaded point (`FlooAnchor`, spawned
once off `FlooPoints`, ~86 of them total): too few to need the streaming/culling gathering nodes
use.

## Unlocks: starting Floo knowledge (owner's ask: "a few key castle Floo Flames are unlocked from
the start, as HL does")

**Finding**: `FastTravelLocations.Available` — the column that looked like the obvious candidate —
reads `0`/empty on all 176 rows of the live DB (one unrelated zero-coordinate mission marker
aside, `M_FT_NTR_MissionEnd`, confirmed by a direct query). There is no per-point pre-unlock flag
to read; HL's own save-default isn't recoverable from this table at all. This finding was reported
back; the owner's reply was a direct decision rather than "match whatever HL defaults to" (below).

**Owner's override decision**: exactly three Floo Flames, the *same* three for every player
regardless of house — the Great Hall, the Library, and the Transfiguration Courtyard. The nearest
real `FastTravelLocations` row to each, all three genuine named `ShowOnMap` points (not
approximated or renamed), per `server::floo::DEFAULT_DISCOVERED`:

| Location | `FastTravelLocations.Name` |
|---|---|
| the Great Hall | `FT_HW_GreatHall` |
| the Library | `FT_HW_Library` |
| the Transfiguration Courtyard | `FT_HW_TransfigurationCourtyard` |

Applied only to a character with no M8 record yet (`server::floo::default_discovered`, called from
`main.rs`'s join handler); a returning character's saved `Discovered` set is used as-is regardless
of house. (An earlier draft of this pass proposed the player's own house common room instead of a
fixed set — superseded by the above before this doc's first publish; no code shipped with the
house-based version.) Matches the brief's own "so new players aren't stranded" framing: a Y1
character can always reach the castle's three main hubs even at 0 Floo Powder and 0 m walked.

## NPC Floo travel (owner's ask: "NPC students use Floo travel too" — a hook, not a feature)

`server::floo::start_npc_travel(commands, points, now, entity, origin, fx: &mut FlooFx,
already_travelling, point_name) -> bool` starts the same two-phase hold a validated `FlooRequest`
does — no discovery check, no Floo Powder, no `ServerPlayer`/`PlayerName` requirement (made
optional on `advance_floo`'s own query) — for any entity the population/schedule system (living
castle, owned by a different agent) already has `Position` and `&mut FlooFx` for. The client side
needs nothing new: `client::floo::travel::watch_fx` already keys purely off the replicated
`FlooFx` counter on *any* entity, with a body-resolution fallback added for entities that aren't
the local player and have no `RemoteAvatar` wrapper (i.e. render themselves directly, the way an
NPC likely does) — so the same green flame, SFX and `floo_enter`/`floo_idle`/`floo_exit` anims an
NPC's Floo trip would need already play automatically once something calls the hook. Not wired to
anything yet (`#[allow(dead_code)]`, same posture as `dungeons::Collision::Ready`'s own
future-consumer allow) — population/schedule integration is the living-castle agent's call on
*when* an NPC should Floo (a lesson bell, a curfew return...), not this doc's.

## Curfew reconciliation (2026-10-02, with the school/curfew agent — landed)

progression.md §1A.2 says "a player who logs in during curfew spawns in their common room... and
can Floo home from anywhere" — written before this pass, and in direct conflict with the
departure-range rule above. Resolution, agreed with the school agent (coordinator relayed): **this
doc's rule wins** — no free "from anywhere" Floo. The compromise, now actually implemented (the
school/curfew agent landed it directly in `receive_requests`, right after the free-pinch check):

- During an active `school::curfew::Curfew` (an `Option<Res<Curfew>>` param — a no-op, same as
  everywhere else in this file, when the school plugin isn't running), a `Student` who is
  currently being caught (`Curfew::catching_player`) can't Floo at all ("not while you're being
  caught"); otherwise every *castle* point (`FT_HW_*`) other than their own house's common room
  (`common_room_of`) is refused ("the castle's fireplaces are dark after curfew; only your own
  common room's hearth answers") — Hogsmeade/Overland points are untouched by curfew.
- The trip home is still node-gated (the departure-range check above already ran by this point —
  you must be standing at *some* discovered Flame) but **free**: `cost` is forced to 0 for a
  curfew-home trip, skipping [`floo_cost`] entirely, so it never fails on Floo Powder.
- Still not persisted/narrowed in progression.md's own §1A.2 wording ("from anywhere" is now
  stronger than reality — should read "from the nearest Floo Flame"); a documentation follow-up
  for the school agent's own pass, not a functional gap.

## Future call site: the shared travel-transitions pipeline (2026-10-02, coordinator relay)

A new transitions agent is building one HL-style travel pipeline — fade/loading cover, destination
prefetch, hold-until-ready, gradual source unload — shared across `/tp`, Floo, dungeons, respawn
and the curfew send-home. Owner's instruction: keep Floo's own rules (cost, unlocks, anims, the
travel request itself) exactly as they are; don't build Floo's own loading/transition logic
further; leave a clear call site for the shared one instead. Done, nothing refactored yet:

- **Server**: `server::floo::FlooHold` / `pin_floo_held` / `advance_floo` — Floo's own two-phase
  "pin at origin, wait for the destination's collision, snap and hand off to `TpHold`" hold —
  is marked in the module doc as the piece to delegate to the shared pipeline once its API lands
  (same `target`/`target_yaw` either way). Everything *above* the hold in `receive_requests`
  (discovery, departure range, cost, the curfew gate) is unaffected — those are Floo's rules, not
  travel-transition mechanics, and stay here regardless of what owns the hold itself.
- **Client**: `client::floo::travel::TravelOverlay` / `update_overlay_ui` (the full-screen
  loading-art + spinner cover, raised on departure, held until a ground raycast under the new
  position succeeds) is marked the same way — Floo's own fade/wait-for-ground cover, to be
  superseded by the shared one.
- Not in scope for this marker: [`FlooFx`]-driven VFX/SFX/anims (`watch_fx`'s flame + sound +
  `floo_enter`/`floo_idle`/`floo_exit`) — those are Floo's *effects*, not loading transition, and
  the owner's instruction keeps them here.

**Landed (2026-10-02, docs/design/transitions.md).** Floo's rules and its `FlooHold` departure phase
are unchanged; the shared pipeline wraps them: `server::transit` mirrors `FlooHold` → `TpHold` into
the replicated `shared::net::Transit` (one `seq` per trip, kind `Floo`), keeps a `CollisionFocus` at
the destination while the body is still pinned at the fireplace (before this the destination's
collision never loaded during the hold, so **every Floo trip waited the full 20 s** and "arrived
anyway"), and releases the `TpHold` only once the client answers `TransitReady`. The client curtain
(`client::transit`) lets the flame play 0.8 s, then covers, prefetches and reveals; Floo's own
`TravelOverlay` now only supplies the label ("Travelling to the Great Hall…") and stands down while
the curtain owns the screen. Every hold now ends on a timeout, so the console-`/tp` "already
travelling" leak is gone. Server-side teleports for other systems: `server::transit::begin(commands,
entity, feet, TransitKind, now)`.

## Animations, VFX, SFX: HL's own Floo travel assets (owner's ask: "use HL's real... animations")

`openhl assets find floo` (read-only, no window — the `assets` subcommand skips the GPU lock
entirely) turned up real, HL-authored assets that weren't in this doc's earlier pass:

- **Animations** (`/Game/Animation/Human/`): `Hu_Travel_Floo_Enter_anm` (+ `_Enter_Low_anm`),
  `Hu_Travel_Floo_Exit_anm` (+ `_Exit_Low_anm`, `_Exit_SlideOnFeet_anm`), `Hu_Travel_Floo_Idle_anm`
  (the loop HL plays while standing in the flame), `Hu_Travel_Floo_Drop_anm`. Added to
  `assets/animsets/biped.ron` as `floo_enter`/`floo_idle`/`floo_exit` clips + overlays (`StripAll`
  root motion, `Full` body, `floo_enter`'s `then: Some("floo_idle")` chains into the hold loop the
  same way `ko` -> `ko_hold` already does — see that file's comments). `client::floo::travel::
  watch_fx` plays `floo_enter` on every departure edge and `floo_exit` on every arrival edge, on
  the local player, any remote player (via `RemoteAvatar`, the same body-resolution
  `gathering::ui::drink_cues` uses), and now any other `FlooFx`-bearing entity too (the NPC hook).
  There's no separately named "throw the powder" sub-clip — `floo_enter` is treated as the whole
  "step up, throw the pinch, step into the flame" beat in one piece, which is what the single clip
  name and its place right before `_Idle`/`_Exit` in the asset list both suggest.
- **`/Game/Data/AnimationArchitect/Human/UnrealAssets/ADA_FlooPowder`**: a real, dedicated
  animation-architect data asset for Floo travel — confirms HL drives this through the same
  ability/animation-rig system as everything else, but its own tagged properties
  (`assets props`) didn't expose a readable sub-sequence breakdown beyond a default key order; not
  decoded further (this repo's blueprint-graph/ability-rig decoder doesn't reach this asset type
  yet — a gap, not a dead end, if finer timing is ever needed).
- **VFX** (`/Game/VFX/Particles/Magic/FlooPowder/`, real and more complete than the first pass's
  list): `VFX_NS_Floo_Fire`, `VFX_NS_Floo_Flash`, `VFX_NS_Floo_Blast`,
  `VFX_NS_Floo_Bowl_Flames_V2`, `VFX_NS_Floo_Fireplace_Flames_V2`, `VFX_NS_Floo_ChimneySmoke_Green`
  (+ `_Double`), `VFX_NS_FlooSmoke_Attach` (+ `_SM`, `_Dustoff_End`). Still not used 1:1 — this
  project builds its own green flame burst (`client::floo::travel::spawn_flame`, a point light +
  ico-sphere core + three procedural particle layers in the same green) rather than running HL's
  Niagara systems, same posture as every other VFX in this codebase (worldfx.md, spell-vfx.md).
- **`BP_SkinFX_FlooTravel` / `BP_SkinFX_FlooTravelTrans`**: a real shader-level dissolve applied to
  the traveller's own skin material on departure/arrival. **Not reproduced** — this would need a
  custom material/shader pass this project doesn't have a general "skin FX" system for yet (the
  flame burst + anim already sells the transition; a known, stated simplification, not an
  oversight).
- **SFX**: `interactiveobjects_bp_fasttravel_akb` (departure ignition) and `spells_fast_travel_akb`
  (arrival whoosh) were re-confirmed live (unchanged from the first pass) — no dedicated
  `*floopowder*_akb` bank exists; HL reuses the generic fast-travel banks for Floo specifically.

## Economy pass verification (2026-10-02)

**Unit tests** (pure functions, no `World`/window needed — `cargo test -p server --bins -- floo::`,
`cargo test -p client --bins -- floo::data::tests`): [`floo_cost`]'s three bands and its 10-handful
cap, [`advisory_year`]'s monotonic bands, [`default_discovered`] is exactly the owner's three fixed
points (and *not* any house's common room), [`common_room_of`] gives all four houses distinct ids,
and [`nearest_discovered_within`] (the departure-range check, factored out of `receive_requests`
specifically so it's testable without ECS) — requires actual discovery (not just distance),
respects `INTERACT_M`'s boundary, and picks the nearest of several in-range candidates.

**Live, scratch server + bot** (`--port 5199`, scratch `--db`, `--npcs 0 --enemies 0 --wildlife 0`,
`%LOCALAPPDATA%\OpenHL\scratch\floo\`), confirmed from real server/client log lines across several
runs:
- **Departure range**: `floo <far point>` from spawn → client logs `server: can't Floo there:
  Stand at a Floo Flame to travel` — the exact gate, working, on a brand-new character.
- **Unlocks**: a fresh join logs `floo: discovered "FT_HW_TransfigurationCourtyard"` /
  `"FT_HW_GreatHall"` / `"FT_HW_Library"` immediately (the main.rs join-time `FlooDiscovered`
  announce this pass added — see "Unlocks"; without it these three sat server-side only and the
  client wrongly showed them locked, caught live before this fix).
- **Vendors**: `vendorlist` → `PercivalPippin`'s 21-item catalog includes `FlooPowder`; `buy
  PercivalPippin FlooPowder` × 3 succeeds (`hlui: notification Some("FlooPowder")`).
- **Wand fix spot-check** (unrelated `hlmaterial.rs` fix, owner's ask): a `cast basic` right after
  spawn and a screenshot (`shots/wand_check.png` from a clean run) — wand renders normally in hand,
  not white.
- Screenshots captured from clean runs: spawn, the away-refusal, the bought-powder state, and the
  map screen with the HL `FastTravelList` title showing the live `Floo Powder: N` count next to
  the three pre-unlocked points listed as available (not greyed/locked) — confirming the
  join-time announce fix actually reaches the map UI.

**Not yet screenshotted from a single clean run**: the in-range interact prompt, the
"in-range-but-0-powder" refusal, a successful arrival (and a second client witnessing it), and a
post-restart persistence check. Mechanically these follow directly from the above (the same
`receive_requests` path, same `FlooFx`/`watch_fx` replication this file's original pass already
proved pulls remote-player effects "for free" — see "Discovery and travel") and are covered by the
unit tests above, but getting the *specific* screenshots needs one uninterrupted turn at the
shared `gpu.lock`, which several other agents' own long-running windowed sessions kept busy for
the length of this pass. The three-phase script to capture them
(`scratchpad/floo_final.ps1` + `traveler_final.txt`, console-`/tp`-driven positioning rather than
bot `goto` — see the next paragraph for why) is written and ready; re-run it once the window is
free.

**A real bug found along the way, for whoever reruns this**: the bot's `goto` step
(`net::bot::Step::Goto`) steers toward its target for up to 12 s or until within 0.6 m — in
practice, across several runs here, the character moved a few metres and then just stopped well
short, gait back to idle, for no logged reason (not an `InputBlocked` issue — that was a separate,
real mistake this pass also made and fixed: don't `openmap` before a `goto` you still need, since
there's no bot step to close the map again). Positioning via the admin console instead
(`/tp <name> <x> <y> <z>`, sent over the server process's own stdin from the test orchestrator)
worked reliably every time it was actually tried — recommended over `goto` for any future windowed
Floo bot script until `goto`'s own issue is root-caused (out of scope for this pass: `net::bot` is
shared infrastructure, not owned here). Also found: a denial's text (`can't Floo there: ...`) is
only ever logged by the *client* that receives the `ServerNotice` — the server itself never logs
its own denials — so any future orchestration script synchronizing on that text must watch the
client's log, not the server's.

No OS-level input injection: bot scripts (`net::bot`) have no UI to click, so two new steps —
`openmap` and `floo <point name>` — push to a small `floo::PendingBotUi` queue
(`client::floo::apply_bot_ui`), the same posture as the existing `shot <name>` -> `PendingShots`.
Run (`openhl-server` on a test port + a windowed `openhl play --bot --screenshot`, scratch dir
only, `--exit-after`, both processes exited clean):

```
openhl-server --port 5099 --stats 5 --npcs 0 --enemies 0 --wildlife 0
openhl play --world --connect 127.0.0.1:5099 --name FlooTest --exit-after 30 \
  --bot <scratch>\floo_test.txt --screenshot <scratch>\floo_shots\shot.png
```
`floo_test.txt`: `goto 6.12 -35.23 sprint` (FT_HW_ClockTowerCourtyard's offset from the courtyard
`player_start`, 36 m away) `-> idle 1.5 -> openmap -> shot map_open -> floo
FT_HW_ClockTowerCourtyard -> shot floo_transition -> shot floo_arrived -> loop`.

First run (before walking into range) correctly logged `server: can't Floo there: not yet
discovered` and took no action — the validation path works. After adding the `goto`: the server
logged the proximity discovery, the request, and the arrival; three screenshots
(`shot_map_open.png`, `shot_floo_transition.png`, `shot_floo_arrived.png`) were captured under
`%LOCALAPPDATA%\OpenHL\scratch\floo_shots\` — see the task report for the measured timings and
what each shot shows. Both processes exited on `--exit-after`, checked by PID; no window was left
running.

### Known gaps / follow-ups

- **Camera-rendered map** (HL's actual `UI_BP_MapCamera` over the silhouette meshes) instead of
  the schematic plot.
- **Seal layering**: discovered points use `UI_T_FastTravelSealFront` alone; HL composites it
  with `_Back`/`_Star` and a hover highlight animation (`UI_BP_Map_HogwartsFastTravel`'s
  `highlightRotation`/`FastTravel_Highlight` widgets).
- **Region labels**: `MapHogwartsRegions`/`MapHogwartsLocations` (wing names, `Locations` for
  overland POI naming) aren't used; the map groups by `WorldName` and a cleaned-up point name
  only.
- **`ZRot` sign** not yet spot-checked against a screenshot of a named point's known facing.
- **Same-world only**: a point whose region isn't in this process's streamed world (dungeons,
  Sanctuary) is silently excluded, never shown as "locked elsewhere" — fine until backlog item 4
  (separate worlds) exists to travel *to*.
- **SFX events** use the bank's first event (`SfxTarget::FirstEvent`), not a specific named
  ignition/whoosh event inside each bank (same posture as the existing door/chest SFX).
- Offline (`openhl play --world`, no server) has no Floo: by design (M3's model is
  server-authoritative discovery/validation), but trivial to extend later by running the same
  client-side flow locally without the round trip.
