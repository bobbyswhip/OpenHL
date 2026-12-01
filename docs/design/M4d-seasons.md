# M4d — Seasons & holidays (design note, for approval)

Source: docs/research/customization-voices-seasons.md Part C.

**Done when:** the server calendar sets the season for everyone: winter brings snow on the
castle, grounds and foliage; autumn tints; Halloween (15 sublevels) and Christmas (27 sublevels)
decorations appear; music and post-process follow the season.

## Facts
- Global driver: `MP_EnvironmentalGlobals` (MaterialParameterCollection from the third-party
  EnvironmentalGlobals plugin): `Season`, `SeasonIsX` flags, per-season blend weights,
  snow/rain/storm coverage.
- Four seasonal mechanisms: live-blended landscape shaders, tint-LUT foliage, baked per-season
  LOD proxies, per-instance mesh/material swap structs; plus the holiday decoration sublevels.

## Build
- Server calendar (same game clock as M4a): season + holiday + blend → replicated global state.
- Client: a global `EnvironmentParams` uniform mirroring MP_EnvironmentalGlobals feeding our
  terrain, foliage, snow-cover and water shaders; world index exposes seasonal tier variants
  (seasonal proxies, holiday sublevels, per-instance swaps) and the streamer loads the active
  ones; Season_*_PPV grading; music `Season` state (already supported by the music director).
- Dev switch `--season winter|spring|summer|fall --holiday halloween|christmas` to preview.

## Status (2026-09-30, direct world)
- World index: per region `seasonal` (season → levels: HL's `Dependent<Season>LevelsToStream`
  plus the holiday decoration maps attached to their sibling level by name — 46 of 48 found,
  `placement_like` gives their placement) and `seasonal_proxy` (218 tiles × fall/winter/summer
  `<tile>_LOD1_<Season>`). world.json lists `<region>@<season|holiday>` regions (kinds
  `seasonal` / `holiday`) and `proxy_<season>` tiers.
- Client (`crates/client/src/world/seasons.rs`): `SeasonState` (preview flags, `SetSeason`
  message = the server hook, `calendar()` = the rule the server will run), `EnvironmentParams`
  (MP_EnvironmentalGlobals defaults from `<world>/environment.json`, season flags/smooth
  weights set; Season index fall 1 / winter 2 / spring 3 / summer 4), streamer loads the active
  seasonal/holiday regions with their parent's detail and swaps in seasonal proxies. Without a
  preview or calendar the content is unchanged.
- Not yet: shaders reading `EnvironmentParams` (snow cover, landscape season blend), Season_*_PPV
  grading, the music `Season` state, per-instance mesh/material swap structs.

## Per-component season selectors (2026-10-01)
HL's base sublevels also carry seasonal *components*: a `SeasonSelectorComponent` attached to a mesh
component holds `SeasonMeshes` (season → mesh; Hogsmeade snow caps, icicles, "Winter_Kit" snow, placed
with the winter mesh and empty in every other season) and `<Season>Materials` (per-slot materials,
e.g. a roof's `MI_..._Winter` placed in the level and `MI_...` for spring/summer/fall; also bench /
pond / courtyard materials in the castle). The editor saved the levels in their winter preview, so
without the selector the winter state drew all year.
- Exporter (`decode::level`, rt format v8, `merge` v3): level.json records carry `seasons_only`
  (the seasons a part exists in) and `season_materials` (season → slot materials); the extra
  materials are exported with the tier. Seasonal parts are never baked by the static merge.
- Client (`world/tier.rs`): parts not in the active season (`SeasonState`, default spring) are not
  spawned (nor collided); slot materials come from the active season's list. A season change applies
  to tiers loaded after it. `OPENHL_SEASON_SELECTORS=0` ignores the selectors (A/B).
- A selector mapping a season to a different mesh than the placed one exports that mesh too and writes one record per mesh (`skipped.season_mesh_swap` in
  `tier_report.json`; meshes that fail to decode: `season_mesh_swap_failed`).
