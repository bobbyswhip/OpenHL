# Weather (docs/FEATURE-GAPS.md "Weather (rain/storm)", 2026-10-02)

**Done when:** the server picks a weather state everyone shares (rain, storm, fog, overcast),
transitions between them, and clients show rain/snow particles, wet ground, overcast sky/lighting,
wind on foliage, thunder/lightning for storms, and HL's weather audio; snow only in winter.

## What HL has (research census, docs/research/customization-voices-seasons.md Part C.2)

One global `MaterialParameterCollection`, `MP_EnvironmentalGlobals`, carries the weather scalars
every seasonal material reads: `Overcast`, `Precipitation`, `Raining`/`RainCoverage`/`RainIntensity`,
`Snowing`/`SnowCoverage`/`SnowIntensity`, `StormType`/`StormIntensity`/`StormCoverage`,
`LightningFrequency`, plus a "Weather Animation/Coverage/Edge/Surface" scalar group driving a single
**global, decal-style wet/snowy surface overlay** (not a per-object material swap). Separately,
`docs/design/visuals.md`'s own `/Weather/D_WeatherSequences` census found every season's rotation is
`Overcast_01` (0.2) / `Overcast_Windy_01` (0.5) / `Overcast_Heavy_01` (1.0, each season's default) /
`LightRain` / `Misty` — **no "clear" entry** (`WEA_Clear` is a scripted one-off only) — driving
`OvercastPPV` (grading) and `OvercastGlobalBlendable` (Mie scattering 0.01→0.05, already wired as
`render::postfx::Weather`/`OPENHL_OVERCAST` before this pass, previously dev-knob-only).

`WeatherKind::Clear` and `WeatherKind::Storm` (`shared/weather.rs`) are this feature's own additions
on top of those real fields — stated once there — since the rotation census found no literal "clear"
or "storm" sequence name, even though the underlying scalars for both exist in the data model.

## As built

- **`shared/weather.rs`**: `WeatherKind` (7 presets) with `targets()` → a `WeatherState` (overcast,
  rain, snow, fog, storm, wind, all HL's own scalar names), `WeatherState::ease_toward` (the actual
  per-tick blend). `LightningFlash` (payload-less strike message).
- **`server/weather.rs`** (`WeatherPlugin`): one `WeatherDirector` per server — rolls a preset from
  the rotation (weighted so `OvercastHeavy`/`Overcast` dominate, matching HL's own "heavy overcast
  is the default"), eases `WeatherState` toward it every tick (25 s cross-fade half-life, ~4 minute
  holds ±40%), and broadcasts the already-blended state to every client once a second
  (`WeatherState` doubles as the wire message, same posture as `clock.rs`'s `TimeSync`). Lightning
  strikes every 6–20 s scaled by `storm` intensity, broadcast as `LightningFlash` so every client
  flashes/thunders at the same moment. `--season winter` gates snow ("snow in winter") — a
  deliberately small stand-in for M4d's real calendar, which isn't server-side yet (see
  `M4d-seasons.md`'s own "Status": season is a client-only `--season` preview today — this reads
  the same flag name rather than inventing a second idea of season). `--weather <kind>` starts
  forced on a preset; `/weather [kind|auto]` console command for live testing.
- **`client/weather.rs`** (`WeatherPlugin`, native only — uses `objects::wind`/`sfx`, so it's
  behind the same `#[cfg(not(wasm32))]` gate those are): receives `WeatherState` and eases it
  locally (3 s half-life) so the ~1 Hz broadcast doesn't step the visuals; `OPENHL_WEATHER=<kind>`
  previews a preset with no server (viewer/screenshot passes).
  - **Rain/snow particles**: a pooled "rain box" of 420 quads around the camera (thin streaks for
    rain, flat flakes for snow), recycled when they fall/drift out of a 14 m × 16 m volume —
    cheap, no new render pass, scales with `rain`/`snow` intensity, off indoors (reuses the same
    `WorldStream` interior-region check `render::postfx` makes for its own indoor/outdoor blend
    domain, read-only, no shared code with that file).
  - **Wet surfaces**: HL's own model is one global decal-style overlay, not per-material (see
    above) — this pass's stand-in is a large, camera-following, semi-transparent dark+glossy disc
    at ground level that fades in with `rain`/`storm`, faithful to "one global overlay" rather than
    touching every ground material.
  - **Wind on foliage**: `objects::wind::WindRegistry::rescale` (new method) rescales every live
    wind material's baked intensity/speed/amplitude from its pristine per-material baseline
    (`Twin::base`, a small additive field) by `WeatherState.wind` — called only when the gust
    changes by more than a small threshold, not every frame, so it doesn't touch the per-frame
    render path.
  - **Thunder/lightning**: a brief white screen overlay + a transient, far-off `PointLight` (**not**
    a second `DirectionalLight`** — `render::clouds`/`render::gi` have unfiltered
    `Query<&DirectionalLight, ..>`, so a second one would leak into cloud/GI lighting every flash; a
    point light carries no such singleton assumption), plus a thunder one-shot if a bank is
    configured (see "Audio" below).
  - **Overcast → sky/post-process hand-off**: `bridge_postfx` writes the one public
    `render::postfx::Weather.overcast` field every time it changes — the pre-existing
    `OvercastPPV`/Mie-scattering consumer (previously only driven by the `OPENHL_OVERCAST` dev
    env var) now tracks the real server weather automatically. No other line in `render/postfx.rs`,
    `render/ppv.rs`, `render/grade.rs` or `daynight/` was touched — `rain`/`storm`/`fog` are
    exposed on `WeatherState` for the lighting pass to read directly for anything beyond overcast
    (storm darkening, fog density, exposure response), per the task's coordination note.
  - **Audio** (census'd, 2026-10-02 update): wired through the exact same `assets/sfx/*.ron` +
    `Sfx`/`SfxEvent`/`LoopWant` pipeline `sfx::ambience` already uses. `event_names_probe`/
    `sfx_probe` (both pre-existing dev tools) against the real install (build 20773316) found the
    real bank: `ambience_weather_rain_akb` (3 events, 1 switch, 37 sounds), holding
    `/Game/WWise/Events/Ambience/Weather/Rain/{Amb_2D_Rain, Amb_2D_Rain_Stop,
    Amb3D_Storm_ThunderClaps_Play}` — a real rain loop and a real thunder-clap event, not a guess.
    `client::weather::default_rules()` hardcodes these (so a fresh checkout works with no RON
    file), and `assets/sfx/weather.ron` documents/overrides them the same way `ambience.ron` does
    for area beds. Not census'd: HL's per-surface rain-hitting variants
    (`Ambience/WorldFXs/Rain/Amb3D_Rain_<Wood|Metal|Concrete|...>_Play`) — one global loop covers
    all of OpenHL's weather today, not per-surface.
- **Protocol**: `WeatherState` (new replicated message) and `LightningFlash` (new replicated
  message) — `PROTOCOL_ID` bumped to `…0019` alongside the vendor/swim changes landing in the same
  pass (see `gear-inventory.md`/`water.md`'s own "As built" sections).

## Verification status, honestly

Code + static self-review only this pass. `cargo check`/`cargo clippy` for `shared`/`server`/
`client` were queued behind other agents' concurrent builds on the shared `target\agents` dir at
the time of writing (many simultaneous `cargo`/`rustc` processes observed — see the top-level task
report for the exact outcome once it lands). **No bot run, no screenshots of rain/a storm, and no
`OPENHL_FRAME_LOG` capture happened this session** — the task's own verification bullet for this
feature is not yet satisfied; next session should run a scratch server with `--weather storm
--season winter` (or the client's own `OPENHL_WEATHER=storm` for a no-server preview), confirm
particles/wet overlay/wind gust/lightning all render, and capture the requested screenshots plus a
60 fps frame-log pass.

## Not built / known gaps

- Exact HL `D_WeatherSequences` per-season weighting (this pass picks its own reasonable weights
  from the census notes, not the real per-sequence probabilities, which weren't found broken out
  by season in the data read so far).
- Region-specific weather (Forbidden Forest mist, say) — everything here is one global state,
  matching what the census actually found (no evidence of per-region weather overrides in HL's base
  game, only the overcast/season *grading* volumes already being per-region via `ppv.rs`).
- Real wet/snow surface decal-style overlay fidelity (this pass's single disc is a stand-in, not
  HL's per-texel coverage/edge/surface shader group).
- Rain/snow visually interacting with roofs/eaves (no occlusion test — particles fall through
  geometry above the camera; acceptable for an outdoor-ambient effect, not physically accurate).
- Per-surface rain SFX variants (see "Audio" above — the global loop/thunder bank is now real).
