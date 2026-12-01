# M4c — Voices, dialogue, lip-sync (design note, for approval)

Source: docs/research/customization-voices-seasons.md Part B; audio pipeline from M5b.

**Done when:** students and villagers speak HL's own lines (barks, eavesdrop conversations) with
lip-sync on our heads and subtitles; your character's voice type speaks its lines; every player
hears the same NPC say the same line at the same time.

## Facts
- VO = Wwise .wem (per language, e.g. en-us) — same decode path as music (Ww2Ogg/aoTuV).
- Lines keyed by `LineID` (e.g. `abrahamronen_10668`); `DEV_SGX_Line_Overrides` (4,371 rows);
  32,396 baked lip-sync AnimSequences under `/Game/Animation/LipSync/en-us/<speaker>/`.
- Barks: `AcknowledgementRules` (cooldown-scored); conversations: `EavesdropConversations`
  (archetype speakers); story dialogue is Sequencer/native-driven (not in tables) — later.
- Player fully voiced both genders (`playermale`/`playerfemale`, ~4,700 lines each).
- Subtitles from the localization string tables.

## Build
- Runtime asset core: VO event → .wem → Ogg (on demand, cached), lip-sync clips (face bones/
  curves) via the anim decoder, subtitle strings.
- Server: decides who speaks — bark rules (cooldowns, proximity, context), eavesdrop
  conversations scheduled with the M4a population; sends `Speak{speaker, line_id, start_tick}`
  to clients in range.
- Client: 3D positional voice playback (kira), lip-sync clip on the head layered over body
  animation, subtitles UI; language setting.

## Direction: our own voices, then live NPC conversation (owner, 2026-09-30)
OpenHL will ship its OWN character audio (AI-generated), and later live generated dialogue so
players can talk to NPCs. HL's baked lip-sync stays as the REFERENCE for what good facial
animation looks like on these heads (and to derive the mapping below).
- **Viseme → HL facial-control table**: ~15 mouth shapes, each a blend of HL's ~70 FACS morph
  controls, derived by analysing how HL's baked lines drive the controls for known phonemes.
- **Offline custom lines**: TTS phoneme/word timings (or Rhubarb Lip Sync, MIT, from audio +
  script) → visemes → the same curve format as HL lines.
- **Live conversation (streaming)**: player speech/text → server → LLM (NPC persona + context)
  → streaming TTS returning audio chunks WITH phoneme/character timestamps → server relays audio
  (Opus, ~24 kbps per speaking NPC) + viseme events to every client in range (server-authoritative:
  everyone hears the same line) → client jitter buffer (~150–250 ms) plays audio and visemes on
  one shared clock, with coarticulation smoothing; text timings arrive slightly ahead of audio,
  giving look-ahead for anticipatory mouth shapes. Fallback when no timings: a real-time
  audio-driven viseme estimator (spectral/energy features), also used for player voice chat.
  "Thinking" behaviour (listening pose, glance, filler) covers LLM latency. Target end-to-end
  ≈ 1 s from the player finishing to the NPC starting to speak.

## As built (2026-09-30)
- **Converter**: `hlconv vo --out <dir>` (tools/hlconv/README.md, `VoiceExport.cs`). Line discovery
  is asset-tree-first — `Animation/LipSync/<locale>/<speaker>/anim_<speaker>_<id>` — needing no DB
  row (docs/research/customization-voices-seasons.md Part B.6 §1): 287 speaker folders, 31,011
  en-us lines at build 20773316. Subtitles/mood come from `DEV_SGX_Line_Overrides` — a real
  `WITHOUT ROWID` SQLite table — read with a new from-scratch pure-managed SQLite table reader
  (`SqliteMini.cs`: table + index B-tree walk, overflow pages, the record format; no
  `Microsoft.Data.Sqlite`, which would ship a native `e_sqlite3.dll` against hlconv's own "no extra
  native code at runtime" rule). 3,858 en-* transcripts recovered live (`abrahamronen_10668` matches
  the research doc's sample row exactly). `AcknowledgementRules` (219 barks), `EavesdropConversations`
  (215) and `EavesdropCharacters` (45 archetypes) are dumped verbatim to `vo_barks.json`/
  `vo_eavesdrop_*.json` for the M4a population agent (see below) — not evaluated here.
- **WEM resolution — the one heuristic in this pipeline**: each speaker has a per-language dialogue
  bank, `WwiseAudio/windows/<locale>/dialogue_<speaker>.bnk` (264 at this build; loose media at
  `WwiseAudio/windows/<locale>/<id>.wem` — a different, locale-scoped layout from music's flat
  `WwiseAudio/windows/<id>.wem`). Unlike music's switch/state ids or ambience's named
  `/Game/WWise/Events/**` assets, these dialogue banks carry one Sound HIRC object per line with no
  wrapping Event and no companion UE event asset (`/Game/WWise/Events/Dialogue` doesn't exist) — so
  there is no name→id join to make. Checked and ruled out empirically: the Sound objects' ids are not
  `FNV1(LineID)`, `FNV1(Play_+LineID)`, or any other authoring-convention hash tried. The join
  actually used is **duration matching** (`VoiceBank.cs`, a from-scratch Wwise Sound/Event/Action
  HIRC reader — sharing the BKHD/DIDX/DATA/HIRC framing and the NodeBaseParams/Event/Action readers
  with `MusicBank.cs` via a new `WwiseChunks.cs`, per this brief's "reuse the music conversion code"):
  decode every Sound's media in a bank, read every lip-sync `AnimSequence`'s own duration (cheap — no
  glTF conversion needed for this), and greedily pair the closest-duration (line, media) pairs first.
  A bank's Sound count tracks its speaker's line count closely (e.g. abrahamronen: 159 media / 160
  lines), so this resolves the great majority correctly; every match records its gap
  (`audio_match_diff_ms`) and anything over 250 ms is flagged `audio_match_low_confidence` rather than
  silently trusted.
- **Sample built** at build 20773316: 142 lines (abrahamronen + eleazarfig speaker samples, 90
  eavesdrop lines from 15 conversations' archetype participants — joined `EavesdropConversations`'
  `Abbreviation` through `EavesdropCharacters` to the `RegistryID` the lip-sync folders are named
  after — and 12 player lines), 0 audio/lip-sync failures, ~30% low-confidence duration matches
  (documented, not hidden). Output: `%LOCALAPPDATA%\OpenHL\cache\20773316\vo\` (vo_index.json,
  vo/*.ogg, lipsync/<speaker>/*.glb, vo_barks.json, vo_eavesdrop_*.json), ~945 MB (see Risks).
- **Lip-sync, shipped layer**: the facial rig also exists as ~36 named bones baked into the *same*
  `Biped_Skeleton` as the body (not a separate head skeleton) — `face`, `jaw`, `mouth_bag`,
  `teeth_upr`/`teeth_lwr`, `tongue_jaw`+`tongue_01`..`06`, `eye_left`/`eye_right`, `eye_lid_*` (in/out
  × left/right), `brow_*` (in/out × left/right), `lip_*` (corners/upper/lower × left/right +
  `lip_upper2`/`lip_lower2`), `nose` — confirmed live from a lip-sync `AnimSequence`'s own `Skeleton`
  reference and `hlconv export //Game/RiggedObjects/Characters/Biped_Skeleton`'s bone list. Every
  lip-sync clip is additive-baked-onto-ref-pose across the *whole* 260-bone skeleton by CUE4Parse's
  ACL decoder (`animated_bones: 260` in the export sidecar) — the client keeps only these 36 curves
  after retargeting, which is what makes adding the clip unmasked (weight 1, no mask) safe: nothing
  else survives in it to override the body. **This layer is real and wired end to end (confirmed live:
  `voice: lip-sync node NodeIndex(8) ready for abrahamronen_10668 (36 face-bone tracks kept)`), but the
  bone motion it carries is subtle** — see "Known gap" below for why, and the real fix.
- **Known gap — the real facial performance is morph-target curves, not these bones.** `hlconv props`
  on the lip-sync `AnimSequence` shows a `CompressedCurveNames` list of ~70 FACS-style names
  (`jaw_drop_mid`, `o_wide`, `mm`, `lips_corner_l`, `brows_up_out_r`, `cheek_raise_l`, …) — this, not
  the 36 skeleton bones above, is HL's actual per-line facial performance data (matches the research
  doc's SpeechGraphics/FaceFX framing). Confirmed these are real vertex morph targets, not a red
  herring: `hlconv props //Game/RiggedObjects/Characters/Human/Heads/Young_M/SK_Young_M_Head_Master`
  lists ~70 `MorphTargets` with names matching the curve list exactly (`eye_in_l`, `eye_out_r`, …); the
  body mesh used for verification (`SK_Biped_M`) has none, which is why this needs the *head* piece
  specifically, not the combined preview mesh `assets/animsets/biped.ron` points `--character` at
  today. **Next step, precisely scoped**: (1) `AnimExport.cs` needs to also read the `AnimSequence`'s
  curve track data (currently only bone `Tracks` are read) and emit it — either baked into the glb as
  a `KHR`/standard glTF morph-target-weights animation channel (needs the target mesh's morph target
  order to align the weight array) or as named `(curve_name, keyframes)` pairs in the JSON sidecar for
  the client to match against the mesh's own morph target names at load; (2) export the head mesh
  *with* `--morphs` (the flag already exists in `MeshExport.cs`); (3) `voice::promote_pending_lipsync`
  drives a `MorphWeights` component on the head mesh instead of (or alongside) the bone layer. Not
  attempted this session — real curve names and real matching morph targets are both confirmed, so
  this is implementation work, not further research.
  **Done (M4 follow-up, 2026-09-30):** (1) `AnimExport.cs` writes the clip's float curves into the
  sidecar (`"curves": {name: [value per frame]}`, 112 on `anim_abrahamronen_10668`; any `hlconv vo
  --force` / `export` of a lip-sync clip now carries them); (2) `hlconv avatar` exports every head with
  its 144 morph targets (and patches CUE4Parse-Conversion's zero-delta morph accessors, which have no
  `bufferView` and which Bevy's glTF loader rejects); (3) `voice::drive_morphs` sets each head's
  `MorphWeights` by morph-target name from the active line's curves (0 once the line ends), alongside the
  bone layer. Verified: `openhl voice --line abrahamronen_10668 --character <avatar>\Biped_Skeleton.glb
  <avatar>\SK_YM_Head_HunkyBritish_Master.glb --materials <avatar> --yaw 0 --pitch 0 --zoom 1.3
  --focus-height 0.3` — mouth open mid-line, closed after it.
- **Client** (`crates/client/src/voice/`): `Speak{speaker, line_id}` → kira spatial 3D playback (its
  own `AudioManager`, one `SpatialTrackBuilder` per line, a single `ListenerHandle` tracking the
  camera) + the bone-based lip-sync layer above, added to the speaker's animset's *shared*
  `AnimationGraph` (cached per line id, reused by every character that speaks it after — the same
  sharing model `anim::runtime::Compiled` already uses for body clips) + a subtitle line (below the
  crosshair, most-recent-speaker-wins when several overlap). `anim::AnimSetDef` gained `face_bones`
  (`assets/animsets/biped.ron` lists the 36 above); the anim compiler masks every body-state clip off
  that group (`anim::FACE_MASK_GROUP`) so body animation can never touch the face regardless of clip
  content — belt-and-braces alongside the curve-filtering. (M6's combat-overlay work landed
  concurrently and took mask groups 1/2 for upper/lower body, confirming group 0 stayed reserved for
  this.)
- **Verify**: `openhl voice --line <id> [--character <rig.glb>] [<view flags>...]` wraps the `view`
  viewer (`--animset biped`, fires `Speak` once the rig's ready); `--screenshot`/`--exit-after`/
  `--zoom`/`--focus-height` all pass through unchanged for grabbing mouth-open vs. mouth-closed
  frames. Audio decode sanity is inherited for free: every `.ogg` already passed
  `MusicExport.ToOgg`'s peak-≤2.0 codebook-selection gate (the same check `hlconv music` uses), so no
  separate noise check was needed here.

## Later (not this milestone)
Server-authoritative bark/eavesdrop triggering (M4a — see "What the server must send" below): the
rule tables are exported but not evaluated. Story/mission dialogue (Sequencer/native-driven per the
research, not table-driven) is out of scope. Additional languages: the pipeline is
locale-parameterized (`--language`) but only en-us was built this session. Wiring `voice::VoicePlugin`
into `play.rs` (the real multiplayer client, not just the debug viewer) waits on M4a's real `Speak`
events — `VoiceSettings::parse_flag`/`USAGE` already mirror `audio::MusicSettings`'s shape for that.

## Risks
- WEM resolution is a heuristic (duration matching), not a confirmed id join — a wrong match plays a
  different but same-speaker, similar-length line, never silence or a crash, and every match's gap is
  recorded (`audio_match_diff_ms`) so a low-confidence pairing is visible, not hidden.
- Large speakers (`playermale`/`playerfemale`, ~4,700 lines each) require converting their *whole*
  dialogue bank's media once to build the duration-match pool, even for a tiny requested sample — a
  fixed one-time cost (~1–2 minutes, most of the pipeline's disk footprint at this scale), not a
  per-run cost after that first conversion.
- Subtitle coverage is sparse by construction (3,858 of 31,011 en-us lines have a
  `DEV_SGX_Line_Overrides` row) — an unlabeled-subtitle gap, not a bug, mirroring M5b's own
  "curation cost" framing for unnamed music containers.

## What the server must send (for M4a)
- `Speak{speaker: EntityId, line_id: String}` to clients in interest range, exactly like the
  movement/combat event model — the client resolves `line_id` to its own cached ogg/lip-sync/subtitle
  locally; no audio data crosses the network.
- **Barks**: score/cooldown over `AcknowledgementRules` (`VOEventID, TemporaryEventID, RuleType,
  Score, NPCType, TogglingSystem, MaxCount, Cooldown, PlayInExclusiveMission`). Note for the M4a
  agent: this table is Wwise-event-name keyed, not `LineID`-keyed — barks read as generic
  audio-plus-reaction triggers, not necessarily lip-synced dialogue, unless a further join surfaces.
- **Eavesdrop**: `EavesdropConversations` (`ConversationID, Participant1..4` as `Abbreviation`,
  `Location`) joined through `EavesdropCharacters` (`Abbreviation → RegistryID`) to pick the
  archetype speaker(s) at a location; `RegistryID` lowercased is both the lip-sync speaker folder and
  the dialogue bank name (`dialogue_<registryid>.bnk`) directly — no further lookup needed.
- **Player dialogue**: keyed by the player's own `GenderVoice` (M4-customization's
  `Appearance.voice_gender`), selecting the `playermale`/`playerfemale` speaker bucket.
