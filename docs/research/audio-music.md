# How Hogwarts Legacy's music works, and a path to ours

Research-only, 2026-09-29. Read live from the retail paks with `hlconv list`/`props`, a scratch
CUE4Parse-based probe tool (not part of this repo, see §5), the Creator Kit's uncooked
`WWise`/`WWiseAudio` content, and `PhoenixGameData.sqlite`. No game audio was copied into this
repo or committed anywhere — every number below was read live from the player's own install and is
reproducible with the commands in §5. Steam build id `20773316`.

---

## 1. Where HL's audio lives

HL uses **Wwise** (Audiokinetic), not UE4's native `USoundWave`/`SoundCue` system, for essentially
everything (music, SFX, ambience, VO). Confirmed by a full file-provider scan of the retail paks
(15 mounted containers, 340,665 files total):

| Extension | Count | Total size | What |
|---|---|---|---|
| `.wem` | 53,644 | 5,185.2 MB | Wwise streamed/encoded media (the actual audio) |
| `.bnk` | 1,244 | 813.9 MB | Wwise SoundBanks (HIRC object graph: events, containers, structure) |

Both extensions live **exclusively inside the legacy (non-IoStore) portion of specific pak
containers** — never in `.ucas`/`.utoc`. Breakdown by container:

- `.wem`: `pakchunk0-WindowsNoEditor.pak` 21,107 files / 3,688.6 MB (SFX/ambience/music),
  `pakchunk11-WindowsNoEditor.pak` 32,041 files / 1,480.7 MB (this is the localized-VO pak —
  matches the Creator Kit's `WWiseAudio/windows/en-us/` folder, 32,804 files there), `pakchunk1-WindowsNoEditor.pak`
  496 files / 15.8 MB.
- `.bnk`: `pakchunk0-WindowsNoEditor.pak` 979 files / 811.3 MB, `pakchunk1-WindowsNoEditor.pak`
  265 files / 2.6 MB.

This matches the task brief's hint: pakchunk0/1/11 carry Oodle-compressed legacy-pak entries for
Wwise content specifically (confirmed live, not assumed).

**Container format inside the VFS**: every `.bnk`/`.wem` is a **loose file** at a fixed path, e.g.
`Phoenix/Content/WwiseAudio/windows/music_akb.bnk` — it is *not* wrapped in a `.uasset`. The
`/Game/WWise/Banks/**/*.uasset` files that CUE4Parse's normal `list`/`props` commands see
(802 of them; one is `/Game/WWise/Banks/Music/Music_AKB`) are thin `UAkAudioBank` stub objects
that hold only a `ShortID` (e.g. `Music_AKB`'s `ShortID: 2714661657` — confirmed equal to the
`bank_id` read directly out of `music_akb.bnk`'s `BKHD` chunk). CUE4Parse's `DefaultFileProvider`
does index the raw `.bnk`/`.wem` entries in `Provider.Files` regardless (same VFS as everything
else), it's only `hlconv`'s `list` subcommand that filters to `.uasset`/`.umap`. `hlconv props` on
a bank `.uasset` is a dead end for content; the real HIRC data must be read from the `.bnk` bytes
directly (see §5, `wwprobe extract`).

**Music specifically**: there is exactly **one** music bank in the whole game,
`/Game/WWise/Banks/Music/Music_AKB` → `Phoenix/Content/WwiseAudio/windows/music_akb.bnk`
(1,370,920 bytes). All per-mission/per-region music logic lives inside this single bank's HIRC
graph (§2). 802 total banks exist; the rest are SFX/ambience/VO domains (`Ambience`,
`AmbienceHogsmeade`, `AmbienceOverland`, `AmbientCreatures`, `AmbientObjects`, `BroomFlight`,
`Classes_Missions`, `Cutscenes`, `Enemies`, `Foley_*`, `Footsteps`, `Motion`, `Navigation`,
`Potions`, `Puzzles`, `Reverb`, `Sanctuary`, `Spells`, `Stations`, `Transfiguration`, `UI`,
`World_Events`, `WOW` — the exact category list under both `Content/WWise/Banks/` and
`Content/WWise/Events/` in the Creator Kit, useful as a ready-made taxonomy for the later ambient
work).

**Bank header / Wwise version**: `BKHD` chunk in both `music_akb.bnk` and `Init.bnk` (the global
settings bank) reads **`version = 140`**. CUE4Parse ships two HIRC type-enum tables,
`EAKBKHircType` (current) and `EAKBKHircType_v125` (legacy); the current one parsed
`music_akb.bnk`'s HIRC chunk to a byte-perfect finish (7,279/7,279 objects, end offset landed
exactly on the chunk boundary), so `version 140` uses the modern object-type layout, not the
`_v125` one. I could not pin `140` to a specific Wwise SDK release/year from public sources in
this session — irrelevant to decoding since the container/HIRC framing is stable across this
range and was validated directly against the real bytes, not assumed.

**Codec of music `.wem` files**: `fmt ` chunk on every sampled file (25 random samples from the
21,106 SFX/music `.wem`s, plus 5 targeted ones) reads `wFormatTag = 0xFFFF`, `cbSize = 0x30` (66
total fmt-chunk bytes). That is the exact, well-known signature of **Wwise-modified Vorbis**
(`WAVE_FORMAT_EXTENSIBLE` placeholder + a Wwise-specific extended-fmt tail holding setup/codebook
metadata) — the same format `ww2ogg`/`vgmstream` target. Sample rates seen: 8000/12000/32000/
36000/48000 Hz, mono and stereo, all consistent with Vorbis's variable block sizes. **No Opus
`.wem`s were found** in this build, even though CUE4Parse's Wwise support (see identifiers like
`OPUS_WEM`, `VORBIS`) generically supports both codecs across different games — HL specifically
encodes everything as Vorbis.

**HIRC object census for `Music_AKB.bnk`** (parsed to completion, all 7,279 objects, using
CUE4Parse's own `EAKBKHircType` enum for labels):

| Type | Count | Meaning |
|---|---|---|
| `MusicTrack` | 2,244 | individual audio-layer/stem tracks inside a segment |
| `MusicSegment` | 1,741 | arrangement units (entry/exit cues, tempo/meter, contained tracks) |
| `EventAction` | 1,757 | individual actions bundled by an `Event` (Play/Stop/SetState/…) |
| `MusicRandomSequenceContainer` | 607 | playlists (random or sequential) of segments |
| `Event` | 638 | externally postable triggers (roughly matches the 313 `/Game/WWise/Events/Music/*` named assets plus mission-scoped ones filed elsewhere) |
| `MusicSwitchContainer` | 169 | state/switch-driven pickers — the actual "which cue plays now" decision points |
| `State` | 111 | |
| `Attenuation` | 5 | |
| `FxCustom` | 7 | |

`Init.bnk` (356 HIRC objects, the global settings bank): 126 `AudioBus`, 115 `State`, 42
`AuxiliaryBus`, 37 `FxShareSet`, 24 `FxCustom`, 7 `Attenuation`, 5 `LFO`. No `STID` (bank-name
table) chunk is present in `Init.bnk`'s chunk list (`BKHD, INIT, STMG, HIRC, ENVS, PLAT`), so
there is no embedded human-readable name table for state/switch group IDs anywhere in the cooked
retail banks (see §2's honesty note on this).

---

## 2. How music is driven

**There is no data-driven region→music table.** `PhoenixGameData.sqlite` has 633 tables; the
region-shaped ones (`WorldRegions`, `MapHogwartsRegions`, `MapGreaterRegions`, `FastTravelRegions`,
`CombatVolumeGroupDynamic`, `EncounterSpawnZones`, `EnemyCombatThreatLevels`, `SanctuaryAreas`)
are plain name/location tables with **no Wwise/music/audio column** — confirmed by dumping their
schemas. There is also no `MusicManager`/`DynamicMusic`/`MusicState` Blueprint or DataTable
anywhere in the retail asset index (`hlconv list` for all of those returns 0 matches). The one
`BP_MusicManager` that exists (`/Game/Gameplay/Blueprints/Overland/SupportBP/BP_MusicManager`) is
a **local puzzle actor** (the Bell Tower piano — `AkBellNote`, `SM_SisterBell_B`,
`"BP COM 38 Barrel Piano Play Note"`), not a global system. There is also no `Content/WWise/States`,
`Switches`, or `GameParameters` folder in the Creator Kit (the modern per-value `AkStateValue`/
`AkSwitchValue` UAsset convention CUE4Parse itself supports via `UAkAssetDataSwitchContainer` is
present in the SDK but **unused by this game**).

**Conclusion, stated plainly**: the region/state → music glue is compiled native C++ (an
`AvaStreamingManager`-adjacent system, going by the old repo's `CASTLE-STREAMING.md` naming
convention, or similar), invisible to CUE4Parse's asset scan, that calls Wwise's
`SetState()`/`SetSwitch()`/`PostEvent()` API with string names hashed at cook time into the `u32`
group/value IDs baked into the 169 `MusicSwitchContainer` HIRC objects. Those IDs have **no
embedded name table** in the retail banks (no `STID` chunk — confirmed above), so recovering the
literal group names (`"Region"`, `"Combat"`, etc.) is not possible by reading asset data alone; it
would require brute-force hash matching of candidate strings against Wwise's public 32-bit FNV1
`AK::SoundEngine::GetIDFromString` algorithm, which is a known, documented function — a plausible
follow-up, not attempted here (diminishing returns vs. effort; see §4).

**What *is* readable and useful**: the 313 named events under `/Game/WWise/Events/Music/**`
(`/Game` = `/Game/WWise/Events/Music/…`, confirmed identical count in Creator Kit and retail) are
almost entirely **mission-scoped scripted stingers**, not general ambient loops — e.g.
`EVC_01/EVC_01_M04_FeldcroftExplore`, `FGB/FGB_01_M12_Combat01_End`, `FGS/Combat1_Start` /
`Combat1_End`, `HER_02/HER_01_M05_AshwinderExplore`, `NTR_02/NTR_02_X01_MoonstoneTreeArea_Explore`,
`AVM_01/AVM_M22_ArenaCombatPt2`, `AVM_01/AVM_M18_PostSilverStealth`,
`PRC_01/PRC_01_M11_PostCombatExplore`, plus a handful of generic ones:
`Music_ForceCombatThreat_Valid`, `Music_Diagetic_Play/Stop/Pause/Resume` (in-world diegetic
sources, e.g. the piano/lute), `Music_Stinger_Chest_Open`, `Music_Stinger_Puzzle_Solved`. The
naming convention (`<MissionCode>_M<NN>_<Label>`, suffixes `Explore`/`Combat`/`Stealth`/`Start`/
`End`/`Stinger`) is itself a usable taxonomy for tagging harvested cues by category, but it does
**not** cover the continuous open-world exploration/combat/region layer — that material sits
inside the 169 `MusicSwitchContainer`/607 `MusicRandomSequenceContainer` trees with no names
attached, reachable only by walking the bank's HIRC graph.

---

## 3. Decoding options

**No Wwise runtime is needed, and none should be used** (same legal posture as the rest of the
project, ARCHITECTURE.md §1: read the player's own files, ship no proprietary code/data). The
container format (Wwise-modified Vorbis) has been public, documented, and open-source-implemented
for over a decade; reading it is exactly the same category of work this repo already does for
`.uasset`/`.umap` via CUE4Parse (Apache-2.0, a reverse-engineered format reader).

**What's missing today**: `CUE4Parse-Conversion.dll` (already a `hlconv` dependency) only handles
native UE4 `USoundWave` PCM/ADPCM (`WAVE_FORMAT_PCM`/`WAVE_FORMAT_*_ADPCM` — confirmed by string
scan of the assembly). It has **no Vorbis or Wwise-header-fixup decoder**. `Fmod5Sharp.dll` and
`VGAudio.dll`, already vendored alongside `hlconv.dll`, target FMOD FSB5 banks and
console-specific ADPCM respectively — neither applies here.

**The known-working open pipeline** (used across the game-preservation/modding community for
exactly this problem, Wwise Vorbis → standard Ogg Vorbis):

1. **Header/codebook reconstruction** (`ww2ogg`): Wwise strips the standard Vorbis identification/
   comment/setup headers and replaces the setup header's codebooks with 10-bit indices into a
   shared external codebook library (the "aoTuV 6.03" packed codebooks) to save space. `ww2ogg`
   rebuilds a spec-valid Ogg Vorbis stream by re-expanding those indices and re-framing the
   packets — it does **not** re-encode or touch the compressed audio payload itself, so it's
   lossless and fast.
   - Original C++ (`hcs64/ww2ogg`): **BSD-3-Clause**. Ships `packed_codebooks_aoTuV_603.bin`
     (public Xiph/aoTuV-derived codebooks) under the same license.
   - **`Ww2Ogg.Core`** (`coconutbird/ww2ogg-core`), a direct C# port on NuGet: **BSD-3-Clause** —
     directly usable inside `hlconv` (also .NET) with no interop.
   - A Rust port also exists (`coconutbird/ww2ogg-rs`, crate `ww2ogg`): **BSD-3-Clause** — usable
     client-side too, though doing the fixup once in the converter and caching `.ogg` is simpler.
2. **Standard Vorbis decode**, once the stream is spec-valid:
   - .NET: **NVorbis** (MIT) — pure C#, no native deps. Only needed if the converter should decode
     to raw PCM instead of shipping `.ogg`.
   - Rust: **`lewton`** (RustAudio, dual MIT/Apache-2.0, pure Rust, no FFI) — and it's already the
     decoder wired into **`bevy_kira_audio`**'s `ogg` feature (default-on), so playing a `.ogg`
     file client-side needs no new decode work, just the dependency.

**Reference-only tools** (format documentation, not code to embed):
- `wwiser` (`bnnm/wwiser`, the definitive HIRC/bank structure reference) has **no declared
  license** (open GitHub issue asking for one, unresolved) — safe to read its docs/wiki as format
  documentation (facts and formats aren't copyrightable), unsafe to copy its source.
- `vgmstream` is **ISC** (permissive) — a legitimate fallback reference or dependency if a fuller
  decode path is ever needed, though not required for this pipeline.

**Net recommendation**: no GPL code needed anywhere in this pipeline (the one GPL-family tool
that came up in search, an unrelated same-named "vgmstream" fork, is not the one used here — the
real `vgmstream/vgmstream` is ISC). The confirmed permissive set —
`Ww2Ogg.Core` (BSD-3-Clause) in the converter, `lewton`+`bevy_kira_audio` (MIT/Apache-2.0) in the
client — keeps OpenHL-rs's own code fully redistributable under whatever license the project
picks, with zero Audiokinetic code or data involved.

---

## 4. Recommended design

**Converter (`hlconv`) — new `export-music` (or similar) command:**
1. Extract `music_akb.bnk` via the raw-file path (`Provider.Files["Phoenix/Content/WwiseAudio/
   windows/music_akb.bnk"]`, bypassing the `.uasset`-only `list`/`props` path — see §5's `wwprobe`
   proof).
2. Parse its `HIRC` chunk (straightforward: `u8 type, u32 size, u32 id, byte[size-4] body`,
   verified byte-exact above) into the object graph: `Event → EventAction[] → (target object)`,
   `MusicSwitchContainer → children (MusicSegment | MusicRandomSequenceContainer)`,
   `MusicRandomSequenceContainer → playlist items`, `MusicSegment → MusicTrack[] + markers`,
   `MusicTrack → Source(s)` (each Source references a media `.wem` by numeric short ID — either
   embedded in the bank's own small `DATA` chunk for short stingers, or one of the 21,107/32,041
   loose numbered `.wem` files in `pakchunk0`/`pakchunk11` for full-length streamed tracks).
3. For every distinct referenced media ID: extract the raw `.wem`, run the `ww2ogg` header
   fixup (`Ww2Ogg.Core`, BSD-3-Clause) against it, write a standard `.ogg` into the per-build
   cache (`%LOCALAPPDATA%\OpenHL\cache\<build>\audio\music\<id>.ogg`).
4. Emit a `music_graph.json` sidecar: cue id → `{ kind, name (from the matching `/Game/WWise/
   Events/Music/*` path when one exists), children/playlist, per-track file + trim/loop points in
   samples (from the `MusicTrack` source-clip-automation sub-structure — `AkMusicMarkerWwise` /
   `AkTrackSrcInfo` per the enum names already confirmed present in CUE4Parse), entry/exit cue
   markers on segments }`. Group/switch numeric IDs are kept as opaque numbers (see honesty note
   below) rather than invented names.

**What NOT to attempt (stated once, plainly):** rebuilding Audiokinetic's exact internal
switch-container decision logic bit-for-bit (recovering the real `"Region"`/`"Combat"` group
names via hash-cracking, replicating `AkMusicTransitionRule`'s bar/beat-quantized transition
rules) is a lot of engineering for a system whose *output* — which cue plays, and its loop points —
is fully recoverable another way (below). Treat Music_AKB as a **library of composed, already-
loopable music material**, not as a black box to be faithfully re-simulated.

**Client (Rust/Bevy) music system:**
- Add `bevy_kira_audio` (MIT/Apache-2.0; verify a version compatible with the pinned `bevy 0.19.1`
  before adding to `ARCHITECTURE.md`'s pinned-stack table) — it already wraps `kira` + `lewton` and
  plays `.ogg` out of the box.
- Build **our own** state machine over **our own** region/gameplay data (the same
  `WorldRegions`/`MapHogwartsRegions`/streaming-cell model already planned in ARCHITECTURE.md §6,
  plus `shared`'s combat/flying/mounted/stealth/menu flags — all data OpenHL-rs already owns), not
  Wwise's opaque switch containers. States to cover, per the task brief: exploration (per broad
  biome/interior — castle, Hogsmeade, Overland region, dungeon/interior), combat, flying/broom,
  mounted, stealth, day/night, menu.
- **Curation is the real cost here, not code**: because the 169 switch containers have no
  recoverable names, picking "the Hogsmeade explore loop" vs. "the Forbidden Forest explore loop"
  out of the harvested `MusicSegment`/`MusicRandomSequenceContainer` pool requires a one-time
  manual listen-and-tag pass (there is no shortcut from asset names for the *generic* ambient
  layer — only the 313 mission-scoped stingers are self-describing). Budget this explicitly.
- Playback: `kira`'s tween API gives sample-accurate crossfades and volume ramps for free; use a
  1–2 s crossfade at region/state boundaries (skip trying to beat-match/quantize transitions —
  see "what not to attempt" above) and hold-to-natural-loop-point where a segment's own loop
  region is closer than the crossfade window. Combat/stinger cues layer as short one-shots that
  duck the ambient bed (a second `kira` track at reduced volume) rather than a hard cut.
- Priority stack, simplest first: `Menu` (hard override) > `Combat` (short stingers +
  looping combat bed, duck explore) > `Flying`/`Mounted` (their own beds where curated; fall back
  to region bed if not curated) > `Stealth` (optional low layer) > `Region explore` (default).

**Ambient sound (explicitly out of scope now, path noted for later)**: the exact same
extract → `ww2ogg` → `.ogg` + graph pipeline applies unchanged to the other 801 banks
(`Ambience`, `AmbienceOverland`, `AmbientCreatures`, `Foley_*`, `Footsteps`, `World_Events`, …).
Placement is a separate problem — HL's ambient triggers are `Ak_blueprints` actors
(`ambient_audio_triggerbox`, `BP_Audio_Actor`, `BP_SplineFollowing_akComponent`,
`BP_SanctuaryAudio`, all confirmed present under `/Game/WWise/Ak_blueprints/`) placed per-`.umap`,
which the existing `.umap → JSON actor/instance transforms` step in ARCHITECTURE.md §3 already
captures generically — no new pipeline stage needed there, just a later pass to read those actors'
transforms out of the world export once it exists.

**Rough effort estimate** (one person, building on this session's research):
- HIRC parser + raw `.wem`/`.bnk` extraction inside `hlconv`, `Ww2Ogg.Core` wiring: 1–2 days
  (the parser's core loop is already proven correct in this session, ~40 lines).
- `music_graph.json` schema + track/segment/loop-point extraction: 1–2 days, iterative.
- Manual curation pass (tag ~15–30 core exploration/combat/flying loops by biome/state from the
  harvested pool): 0.5–1 day of listening, ongoing as new areas are added.
- Client playback system (state machine, crossfades, ducking, priority stack) as a first cut:
  3–5 days for a good MVP (region + combat + menu + flying); another 1–2 weeks for full parity
  (stealth layer, day/night variants, mounted-specific beds, polish).
- **Total for a solid v1: roughly 2–3 weeks.**

**Nothing here is legally risky or technically impossible** given the project's existing posture:
the audio *data* is converted from the player's own install into their own per-build cache exactly
like meshes/textures/animations already are (never committed, never redistributed); the format
knowledge used to read it is public and implemented under permissive licenses; no Audiokinetic
code, DLL, or license is touched.

---

## 5. Reproducing this research

`hlconv`'s built-in `list`/`props` only see `.uasset`/`.umap` (Commands.cs filters on those
extensions), so the raw `.bnk`/`.wem` VFS entries need a small standalone probe against the same
already-restored CUE4Parse NuGet packages (`cue4parse`/`cue4parse-conversion` 1.2.2.202609). This
was written and run as a scratch tool **outside this repo** (in the session's scratchpad,
`wwprobe.csproj`/`Program.cs`) — not part of `tools/hlconv` and not committed; it just re-mounts
the same paks the same way `HlProvider.cs` does:

```csharp
var provider = new DefaultFileProvider(dir, SearchOption.TopDirectoryOnly,
    new VersionContainer(EGame.GAME_HogwartsLegacy), StringComparer.OrdinalIgnoreCase);
// RegisterVfs() every non-"_P" .pak/.utoc in the paks dir, then provider.Mount(); provider.PostMount();
// provider.Files is a Dictionary<string, GameFile> covering every entry in every container,
// including loose .bnk/.wem — group by Path.GetExtension(path) for the §1 counts,
// or provider.SaveAsset(path) to extract one file (e.g. music_akb.bnk, Init.bnk) for local parsing.
```

HIRC objects: `u32 numItems` then `numItems ×` `{u8 type; u32 size (of id+data, not including
itself); u32 id; byte[size-4] data}` — advance `1 + 4 + size` bytes per object (the `+4` for the
size field itself is the one easy off-by-one; verified against `Music_AKB.bnk` by parsing to a
byte-exact end offset). Object type labels came from `EAKBKHircType` via reflection over the
already-loaded `CUE4Parse.dll`, not guessed.

`Provider.Files` and `GameFile` field names (`Path`, `Size`, `Vfs`, `Extension`, …) were discovered
via `System.Reflection` on the first entry rather than assumed, since no CUE4Parse source is
vendored in this repo (NuGet-only, per `hlconv.csproj`).

All `dotnet`/`python` processes used for this research were run synchronously and exited before
each next step; `dotnet build-server shutdown` was run at the end of the session.
