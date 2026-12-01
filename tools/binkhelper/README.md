# binkhelper

A tiny, fixed-purpose program **built with Unreal Engine** that decodes one Hogwarts Legacy Bink 2
movie (`.bk2`, `KB2n`) from the player's own install into raw, open data. OpenHL-rs's converter
(`tools/hlconv video`) runs it as a separate process and turns its output into our formats; nothing in
OpenHL-rs (Rust client, hlconv) links or loads Bink. Background and licence reasoning:
`docs/research/bink-helper.md`.

```
binkhelper <in.bk2> <out dir> [--frames a..b] [--max-dim N] [--info]
  --frames a..b  0-based half-open frame range (a.. = to the end); default all
  --max-dim N    box-downscale by an integer factor so max(w,h) <= N
  --info         write info.json only (no decode)
stdout: JSON lines ({"progress":..} / {"ok":true,...}); stderr: errors; exit 0 ok, 1 failure, 2 usage
```

Output in `<out dir>`:

| file | content |
|---|---|
| `info.json` | `width`, `height`, `frames`, `fps_num`/`fps_den`/`fps`, `duration_s`, `alpha`, `colorspace` (16 floats), `audio[]` (`index`, `id`, `rate`, `channels`, `file`, `samples`, `duration_s`), `video` (`width`, `height`, `chroma_width`, `chroma_height`, `scale`, `first_frame`, `frame_count`, `frame_bytes`) |
| `video.yuv` | exported frames back to back; each frame = Y (w·h) + Cr (cw·ch) + Cb (cw·ch) [+ A (w·h) if `alpha`], 8-bit, cw = (w+1)/2, ch = (h+1)/2 (4:2:0). Not converted to RGB. |
| `audio_<i>.wav` | 16-bit PCM per audio track in the file (e.g. HL cutscenes: 6 mono 48 kHz tracks = 5.1) |

Colour: `rgb = y*cs[12..14] + cr*cs[0..2] + cb*cs[4..6] + cs[8..10]` with y/cr/cb in 0..1 — the same
matrix the Unreal plugin's `Bink.usf` applies; the result is display-referred (sRGB-encoded). HL's files
all carry the standard full-range BT.601 matrix. HDR (ICtCp) Bink files are rejected (HL has none).

## Build (developer machine only)

Needs Unreal Engine 5.8 (Epic Games Launcher build, with the Bink Media plugin, which ships with the
engine) and Visual Studio 2022 Build Tools (MSVC v143 + Windows SDK). From the repo root:

```powershell
powershell -ExecutionPolicy Bypass -File tools\binkhelper\build.ps1 [-Engine C:\E\UE_5.8]
```

The script stages these sources to `%LOCALAPPDATA%\OpenHL\build\binkhelper` (UBT's Intermediate/Binaries
go there, never into the repo), runs Epic's `Engine\Build\BatchFiles\Build.bat BinkHelper Win64 Shipping`,
and copies the result to `%LOCALAPPDATA%\OpenHL\tools\binkhelper\binkhelper.exe`.

- **Why a Game target, not a Program**: Launcher engines refuse `TargetType.Program` ("Program targets
  are not currently supported from this engine distribution") and unique build environments. So
  `BinkHelper.Target.cs` is a Game target in the shared (precompiled UnrealGame) environment whose
  launch module is our own console module (`LaunchModuleName = "BinkHelper"`); `BinkHelper.uproject`
  sets `DisableEnginePluginsByDefault`. Only Core (and what Core needs) plus the Bink decode library get
  linked — no Engine, renderer, RHI, Slate or Launch module, no content, no GPU.
- **Size**: `binkhelper.exe` = 4.6 MB (Shipping, monolithic). Runtime needs only system DLLs and the
  standard MSVC runtime (`msvcp140`/`vcruntime140`, same as the game itself).

## API used (from the engine's BinkMedia plugin, read-only)

The plugin's `BinkMediaPlayerSDK` module is a static library (`lib/BinkUnrealWin64.lib`) plus
`include/binktiny.h`/`egttypes.h`. Its playback path (`BinkHL*` + `BinkHLRegisterTextureBuffers`) already
decodes on the CPU into caller-owned Y/Cr/Cb(/A) planes; the plugin only uploads those planes to GPU
textures and converts colour in a shader. So a headless decode needs **no RHI/GPU device**. We use the
library's classic per-frame entry points (exported by the lib; declared by us in `BinkDecl.h` because
`binktiny.h` only declares the HL subset):

| step | call |
|---|---|
| open, no playback sound tracks, keep every frame, want alpha, caller-owned buffers | `BinkOpenWithOptions(path, {TotTracks=0}, BINKSNDTRACK\|BINKNOSKIP\|BINKALPHA\|BINKNOFRAMEBUFFERS)` |
| info | `BINK` fields `Width`, `Height`, `Frames`, `FrameRate`/`FrameRateDiv`, `NumTracks`, `OpenFlags` (alpha/HDR); colour matrix = `F32 ColorSpace[16]` at byte 80 |
| frame buffers | `BinkGetFrameBuffersInfo` → allocate planes (Y/A: 32×16-aligned size; Cr/Cb half) → `BinkRegisterFrameBuffers` |
| decode | `BinkDoFrame` → planes of `Frames[FrameNum]` → `BinkNextFrame` |
| audio PCM | `BinkOpenTrack(i)` (per file track; `Frequency`, `Channels`, `MaxSize`) → after each `BinkDoFrame`, `BinkGetTrackData` = that frame's interleaved S16 samples → `BinkCloseTrack` |
| file IO | the library leaves `binkdefopen/read/seek/close` to the integration; ours use Unreal's `IPlatformFile` (UTF-8 names) |

`BinkCopyToBuffer` (RGBA blit) is declared in `binktiny.h` but compiled out of the library
(`NO_BINK_BLITTERS`), hence the raw-planes output. No sound device is ever opened (`TotTracks=0`, no
`BinkSoundUse*`).

## Licence basis (not legal advice)

- This is an Unreal Engine **Product** under the Unreal Engine EULA: built with UnrealBuildTool from the
  Launcher engine, incorporating Engine Code (Core, and the Bink library that Epic ships free with
  Unreal Engine as part of the engine) **only as object code, as an inseparable part of the exe**.
- Only **our own code** is in this directory. No Engine source is copied: `binktiny.h`/`egttypes.h` and
  `BinkUnrealWin64.lib` are referenced in place from the engine install at build time. `BinkDecl.h`
  declares only the few function prototypes/struct layouts our code calls (interface facts about the
  library's exported symbols), not engine source.
- Not an "Engine Tool": fixed single-purpose CLI (decode one movie → raw data), no editor or Developer
  modules, no authoring/encoding surface. The `BinkMediaPlayerEditor` module is never linked.
- Never redistribute the Bink `.lib`/`.dll` outside a UE-built product, and never link Bink into
  OpenHL-rs's own (non-UE) binaries — OpenHL-rs only reads this helper's output files. The helper
  binary contains no GPL/LGPL code (EULA §5 "Non-Compatible Licenses").
- The project is free / non-monetised → no royalty (EULA indirect-revenue exemption); nothing to file.
- The converted output stays on the player's machine (`%LOCALAPPDATA%\OpenHL\...`); game movies and
  frames are never committed or shared.

## Required notices / credits

Ship these with the helper (and in OpenHL-rs's credits/about screen):

- **Built with Unreal Engine.**
- "OpenHL-rs uses Unreal® Engine. Unreal® is a trademark or registered trademark of Epic Games, Inc. in
  the United States of America and elsewhere."
- "Unreal® Engine, Copyright 1998 – 2026, Epic Games, Inc. All rights reserved."
- "Uses Bink Video. Copyright © Epic Games Tools LLC (formerly RAD Game Tools)."

No Wizarding World / Warner Bros. branding is involved; crediting Epic for Epic's engine is what the
EULA asks for.
