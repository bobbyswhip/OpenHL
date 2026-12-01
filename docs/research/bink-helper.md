# Bink 2 video: an Unreal-built helper to decode it for the Bevy client

Research only (2026-09-29). Not legal advice — I am not a lawyer; this is a plain reading of the
current Unreal Engine EULA plus what a read-only inspection of this PC and the Hogwarts Legacy
Creator Kit actually shows, with reasoning shown so it can be checked or overruled. Builds on
`docs/ARCHITECTURE.md` §1 (legal model) and `docs/research/world-objects.md` §4/§6.4 (the Bink 2
blocker: 142 `.bk2` files, 9.4 GB, `KB2n` signature = Bink 2, no open decoder exists).

**One-paragraph verdict.** Building a small, fixed-purpose Unreal Engine "Program" that links only
`Core` + the `BinkMedia` plugin, compiles it in Shipping/object-code form, and bundles it with
OpenHL-rs to decode a *player's own* `.bk2` files into an open format at first run is **allowed
with conditions** under the current Unreal Engine EULA — provided the tool is distributed as
compiled object code (never as Engine source or raw Bink DLLs lifted out of the install), never
exposes a general Bink-authoring/dev-tool surface to end users (that would tip it into a
restricted "Engine Tool"), and the project stays free/non-monetized (so the royalty math is moot
regardless). This is in fact *the only currently-free way to touch Bink 2 at all*: Epic bundled
Bink into Unreal Engine for free after acquiring RAD Game Tools in 2021, but RAD still sells Bink
licenses separately to anyone using it **outside** Unreal Engine — so routing the decode through a
genuine UE build is what avoids a paid RAD license, not a workaround of one.

**Outcome (2026-09-29, built).** UE 5.8 (Launcher) installed; the helper exists: `tools/binkhelper`
(source + README with licence basis and notices) → `%LOCALAPPDATA%\OpenHL\tools\binkhelper\binkhelper.exe`,
**4.6 MB**, Shipping. Findings that change §2/§3 below: (1) the Launcher engine *does* ship the plugin
Source, and the Bink library decodes on the CPU into caller-owned Y/Cr/Cb planes — no RHI/GPU needed
(`BinkCopyToBuffer` is compiled out, so the helper emits raw 4:2:0 planes + the file's colour matrix);
(2) installed engines refuse `TargetType.Program`, so it is a Game target with our own console launch
module (links Core + the Bink lib only, not Engine/renderer) — the 2a size, not 2b's; (3) audio comes out
as per-track PCM via `BinkOpenTrack`/`BinkGetTrackData`, no sound device. `hlconv video` converts the
output: Atlas loops → BC1 KTX2 frame-atlas flipbooks, audio → Ogg Vorbis; long videos deferred (no open
video encoder yet). Details: `tools/binkhelper/README.md`, `tools/hlconv/README.md` (`video`).

---

## 1. Licensing

### 1.1 Source of the text

Fetched from `https://cdn2.unrealengine.com/unreal-engine-end-user-license-agreement-d2812e10c642.pdf`
(the file linked from `unrealengine.com/eula/unreal`, the direct URL was blocked with HTTP 403 for
fetching but this PDF is the same document served from Epic's CDN). This is the current general
Unreal Engine EULA (not the older, now-superseded "For Publishing"/"For Creators" variants — see
§7(b) of the Agreement itself, which says this one supersedes those for Licensed Technology).

### 1.2 Definitions that matter

> **"Engine Code"** means the Source Code (as defined below) and object code of Unreal Engine,
> including any future versions made available to you by us under this Agreement and any object
> code compiled from that Source Code. — §1

> If you develop products, services, or any other projects that (i) are made using any Licensed
> Technology or (ii) combine any Licensed Technology with any other software or content
> (collectively **"Products"**)... — §3

> **"Distribute"** means, with respect to a Product, to provide or otherwise make a copy of the
> Product available publicly or to any other person or entity or make the Product's functionality
> available on a network. — §3

> **"Engine Tools"** means the (i) editors and other tools included in the Engine Code; (ii) any
> code and modules in either the Developer or Editor folders, including in object code format,
> whether statically or dynamically linked; and (iii) other software that may be used to develop
> standalone products based on the Licensed Technology. — §3(a) footnote

> \* If your Product includes Engine Tools, it may only be Distributed pursuant to (C) above [i.e.
> only to other parties separately licensed by Epic, via the Marketplace or a GitHub fork]. — §3(a)

Our helper's own module, `BinkMediaPlayer` (see §3 below), is declared `"Type": "Runtime"` in its
`.uplugin`, not a Developer/Editor-folder module, and it is not itself "software... used to develop
standalone products" — it just decodes files. As long as we keep it that way (a fixed CLI: convert
this one file, not a general SDK/editor surface), it is not an "Engine Tool" and is not subject to
the Marketplace/GitHub-only restriction. The plugin's sibling module, `BinkMediaPlayerEditor`
(`"Type": "Editor"`), *would* count as an Engine Tool if we ever shipped it — we don't need it in a
headless converter and must not link it into anything end-user-facing.

### 1.3 Is our helper a "Product," and does it need to pay a royalty?

> Any Product that you Distribute that incorporates Licensed Technology must incorporate the
> Licensed Technology only in object code and only as an inseparable part of the Product. — §3

> **Non-Engine Products (e.g., Rendered Video Files).** You will not owe us any royalty payments
> for Distributing Products that (i) do not include any Engine Code, (ii) do not require any Engine
> Code to run and (iii) do not include Starter Content in source format ("Non-Engine Products") to
> any person or entity. This means, for example, you will not owe us royalties for Distributing:
> rendered video files (e.g., broadcast or streamed video files, cartoons, movies, or images)
> created using the Engine Code... — §3(a)(i)

The **converted video output** (the WebM/KTX2/Ogg files the helper produces on the player's
machine) is squarely a "rendered video file" / "asset file" under this clause — royalty-free to
have existed at all, by design, and it never leaves the player's PC anyway (see §1.5).

The **helper executable itself** is a different question: it *does* contain compiled Engine Code
(Core + BinkMedia, statically/dynamically linked into the .exe) and *does* require that Engine Code
to run, so it is an ordinary "Product" under §3, not a "Non-Engine Product." That routes it to:

> **Indirect Revenue.** You will not owe us any royalty payments for Distributing Products to any
> person or entity if the Products do not directly generate revenue... — §3(a)(ii)

If OpenHL-rs stays free (as it currently is), this exemption applies outright — $0 revenue, $0
royalty, no threshold math needed. If that ever changes, the actual royalty terms are generous
enough that a hobby project is very unlikely to ever owe anything:

> You agree to pay Epic a royalty equal to 5% of all Royalty Revenue... the first $1,000,000 in
> lifetime gross revenue for each Royalty Product [is excluded]... revenue attributable to a
> Royalty Product from a calendar quarter during which the gross revenue for such Royalty Product
> is less than $10,000 [is excluded]. — Royalty Addendum §3–4(b)

### 1.4 The Bink-specific point: why routing through Unreal is the free path

> Epic Games has acquired RAD Game Tools... Bink Video and Bink Audio [are] now available in
> Unreal Engine for free... RAD will continue supporting and selling licenses for their products
> across all industries and those that don't use Unreal Engine.

— Epic's 2021 announcement, "Bink Video and Bink Audio now available in Unreal Engine for free"
(`unrealengine.com/en-US/blog/bink-video-and-bink-audio-now-available-in-unreal-engine-for-free`),
corroborated independently by `gamingonlinux.com`'s and `wccftech.com`'s coverage of the RAD
acquisition ("the technologies will remain available to licensees even outside of Unreal Engine").

This is the load-bearing fact for the whole plan: Bink 2 is **not** free to use in general — RAD
still sells it directly to non-Unreal customers — but it *is* bundled free as ordinary Engine Code
for anyone building with Unreal Engine, subject to the same EULA terms as the rest of the engine.
Confirmed directly in the Creator Kit's plugin metadata (`BinkMedia.uplugin`): `"CreatedBy": "Epic
Games, Inc."`, `"FriendlyName": "Bink Media"` — it ships as first-party Engine Code, not as a
separately-licensed `/Engine/Extras/ThirdPartyNotUE/` standalone tool (that folder is reserved, per
EULA §6(b), for third-party software licensed directly by its own authors under separate terms;
Bink isn't there).

This means: **if we ever bypassed Unreal and tried to link a raw Bink 2 decoder directly into a
Rust/Bevy binary**, we would not be using "Engine Code" at all — we'd need our own direct license
from RAD (contact point: `radgametools.com/sales.htm`), and cost/terms are unknown, presumably
commercial. Copying `Bink2ForUnreal.exe` or its DLLs out of the Creator Kit install and relinking
them into a non-UE binary would also run into EULA §4 ("How You Can Share the Licensed Technology
When It Isn't Part of a Product") — that section only lets you share Engine Code with *other UE
licensees*, not bundle raw engine DLLs into an unrelated product. The only clean path to free Bink
2 decoding is to actually compile a genuine, if small, Unreal Engine binary and let *that* do the
decode.

### 1.5 Converting the player's own video: any separate IP issue?

This is a Warner Bros./Avalanche copyright question, not an Epic/RAD one, and it's the same
question `ARCHITECTURE.md` §1 already answers for every other asset type: the player owns a
licensed copy of the game; nothing is extracted from it and redistributed; the conversion happens
entirely on the player's own machine and the output stays in their `%LOCALAPPDATA%` cache, never
committed or shared. No decryption or DRM circumvention is involved (`.bk2` files are not
encrypted — same "no anti-circumvention" posture already established for the unencrypted paks in
`ARCHITECTURE.md`, row 3), so 17 U.S.C. §1201 doesn't come into play either. The closest analogy is
personal-use format-shifting of media you legally own (e.g., ripping your own DVD) — not a
bulletproof, universally-recognized right in every jurisdiction, but low practical risk here
specifically *because* nothing is distributed by us and no protection is being broken. This is the
same "known risk, stated once" posture the architecture doc already takes for the project as a
whole; it doesn't get materially riskier just because the asset type is video instead of a mesh.

### 1.6 What would make it unambiguously, maximally clean

1. **Object code only, never source or raw DLLs.** Ship the compiled helper .exe; never redistribute
   Engine source or copy Bink's DLLs out of an install and relink them elsewhere.
2. **Keep the helper's interface fixed and narrow** (a CLI that takes one `.bk2` path and writes
   one output, nothing more) so it can't be read as "software... used to develop standalone
   products" (the Engine Tools test in §1.2) — that would force Marketplace/GitHub-only
   distribution, which end users can't use directly.
3. **Never link `BinkMediaPlayerEditor`** (the Editor-folder module) into anything shipped — Editor
   modules are Engine Tools by definition regardless of how they're used.
4. **Don't statically combine the helper's Engine Code with GPL/LGPL(static)/CC-BY-SA code** in the
   same binary (EULA §5(a), "Non-Compatible Licenses"). This is easy here because the plan already
   keeps the helper a fully separate OS process from the Bevy `client`/`hlconv` binaries — no Rust
   crate ever links against Engine Code, and vice versa.
5. **Add the two required credit lines** if/when the project has a credits or about screen:
   `"[Product name] uses Unreal® Engine. Unreal® is a trademark or registered trademark of Epic
   Games, Inc. in the United States of America and elsewhere."` and the copyright line (EULA §6(a))
   — only mandatory "if a Product... has credits," but cheap to include regardless. This does not
   conflict with `ARCHITECTURE.md`'s no-HL/WB-branding rule: that rule is about Wizarding
   World/Warner Bros. trademarks specifically; crediting Epic for Epic's own engine is a different
   trademark holder and is exactly what the EULA asks for.
6. **"Built with Unreal" splash screens are not required** by this EULA (no splash-screen clause
   appears anywhere in it); that used to be a Bink-plugin-specific note in very old UE4 versions'
   docs, not a current EULA obligation. No general "notify Epic of release" duty exists either —
   the only notice requirement is the royalty pre-Distribution notice form at
   `unrealengine.com/release`, and it's only triggered by an actual Royalty Product (i.e., once the
   project is no longer free/non-monetized). Nothing to file while the project stays free.

---

## 2. Technical: leanest build, ranked

### 2a. A UE5 "Program" target linking only `Core` + `BinkMedia` (leanest)

Modeled on Epic's own sample Program targets (e.g. `BlankProgram`, `UnrealPak`, `ShaderCompileWorker`)
— a `TargetType.Program` build pulls in only the engine modules it explicitly depends on, skipping
Slate/UMG/the Editor and (for most Program targets) the full renderer.

**What's in the plugin.** From `BinkforUnrealEngine.pdf` (read from the Creator Kit's
`Engine/Binaries/ThirdParty/Bink/`), the plugin wraps a genuine standalone C API:

> **7. Bink Plugin API** — There a bunch of other controls to the Bink plugin API as well. You can
> call any of the functions in `binkplugin.h` when you have special needs (seeking, pausing, etc).

and decode is CPU-capable by default (GPU-assist is optional and Epic's own doc recommends leaving
it *off* on Windows/Linux: *"Bink is already super fast on these platforms anyway... have a way to
turn it off in the UI"*). That's encouraging for a headless build — a pure CPU decode path plausibly
doesn't need a live RHI/GPU device at all. What's **not confirmed this pass**: whether pulling raw
decoded YUV frames out via `binkplugin.h` directly (bypassing Unreal's `UMediaPlayer`/`MediaTexture`
wrapper, which does render to a GPU texture) is actually exposed cleanly enough for a headless
Program, because **the Creator Kit ships this plugin as binaries only — no `Source/` folder, no
`binkplugin.h`, no buildable module code** (confirmed: `Engine\Plugins\Media\BinkMedia\` here
contains only `Binaries/Win64/*.dll` and the `.uplugin` — nothing else). Verifying feasibility needs
a real UE5 install (binary Launcher install ships full Source alongside the binaries) — flagged as
the first thing to check once UE5 is installed, before writing any code.

One more concrete data point from the plugin metadata: `BinkMediaPlayer`'s `.uplugin` entry has
`"BlacklistTargets": [ "Server" ]` — it explicitly refuses to load on a dedicated-server target type.
That's a different TargetType than `Program`, so it likely doesn't block this plan, but it does
underline that this plugin was authored with a live game/client target in mind, not a headless tool
— another reason to verify against real UE5 source rather than assume.

- **Binary size**: rough estimate, not measured — a Shipping `Core`-only Program is typically in the
  10–20 MB range; each Bink DLL (`bink2w64.dll`-class libraries) is a few MB (the encoder tool found
  here, `Bink2ForUnreal.exe`, is 2.05 MB as a reference point for how heavy RAD's own binaries run).
  Ballpark **15–40 MB** total for the helper, vs. hundreds of MB to multiple GB for a packaged game.
- **Needs the full engine installed to *build***: yes — either the free Epic Games Launcher binary
  install of UE5 (Source is included with binary installs for C++ users; no GitHub account linking
  required for this), or UE5 from Epic's GitHub source (does require linking a GitHub account to an
  Epic account, free, one-time OAuth at `epicgames.com/id` — only needed if engine-source patches
  become necessary later, not for building an ordinary Program target).
- **Disk cost on the dev machine**: a full UE5 install with default platform support typically runs
  **40–100+ GB**; trimming optional platforms/starter content/debug symbols in the installer can
  bring it down, but it's still tens of GB — this cost is entirely on the *developer's* machine, not
  the end user's (the shipped artifact is just the small helper .exe).
- **Build tooling**: Visual Studio 2022 with the "Desktop development with C++" workload (MSVC v143
  toolset + a recent Windows SDK) is what UE5.x requires; this PC's Build Tools already has the
  matching pieces (§3).

### 2b. A minimal packaged UE game/app (Shipping, no content, headless-ish), decode-and-exit

Same engine dependency and licensing analysis as 2a, but built as an ordinary Game/Client
`TargetType` instead of `Program`. This pulls in Slate/UMG/the renderer by default regardless of
`-nullrhi` at *runtime* (that flag affects whether a GPU device gets created when the exe runs, not
what got statically linked into the exe at build time) — so it's meaningfully bigger (**150–300+ MB**
Shipping, no content) for no functional benefit here, since the tool never needs a window, input, or
a game loop. **Only becomes necessary** if 2a's investigation shows the low-level `binkplugin.h`
frame-pull genuinely requires a live RHI/render-target to extract pixels (i.e., GPU render-to-texture
turns out unavoidable) — then this is the fallback, not a first choice.

### 2c. Other options

- **License Bink directly from RAD**, bypassing Unreal entirely (`radgametools.com/sales.htm`).
  Architecturally simpler (no engine dependency at all, could be a small C shim called from Rust via
  FFI) but reintroduces the direct commercial license the whole UE-helper plan exists to avoid —
  keep as a fallback only if 2a/2b prove infeasible.
- **Don't decode Bink at all**: per `world-objects.md` §4/§6.4, most "moving portraits" the player
  actually sees are probably not Bink video in the first place (179 `VFX_BP_AmbientPainting_Frame_C`
  actors sampled use a static material slot, no `BinkMediaPlayer`/`MediaTexture` on the base
  Blueprint) — shipping the generic picture-frame + physical-response reaction first, with zero new
  tech, and treating actual Bink video as a small, possibly-permanently-skipped feature, remains a
  legitimate fallback independent of the licensing question.

### 2d. Output format for the Bevy client (Bevy has no built-in video player)

- **Short looping portraits** (the `Atlas/` moving-portrait/tapestry/newspaper set — small file
  count, short loops): pre-decode once, at conversion time, to a compact **KTX2 (BCn-compressed)
  frame-texture flipbook**, exactly the same pattern the project's own VFX pipeline already needs
  for `VFX_MI_Fire_Flipbook_LRG`-style sprite flipbooks (`world-objects.md` §3). No runtime video
  decoder needed at all for these — just an animated-UV material the renderer already has to support.
  Audio (ambient voice/music) → decode Bink's audio track once to **Ogg Vorbis**, played as an
  ordinary looping sound cue via the project's existing `kira` audio stack.
- **Long-form video** (`FMV/` cutscenes, credits, intro; `SpellPreviews/` unlock clips): real video
  playback is unavoidable here. Decode once, offline, to an **AV1-in-WebM** (preferred) or
  **VP9-in-WebM** container — both are royalty-free codecs by design, which is exactly the property
  needed to avoid reintroducing a licensing problem one layer up:
  - **`dav1d`** (VideoLAN's AV1 decoder, **BSD-2-Clause**) via Rust bindings (`dav1d-rs`), or the
    pure-Rust `rav1d` reimplementation (also BSD) — small, fast, good fit for a Bevy-embedded
    decoder.
  - **`libvpx`** (Google's VP8/VP9, **BSD-3-Clause**) as a fallback if AV1 tooling proves awkward on
    the *encoding* side during conversion (AV1 encoders like `libaom`/`rav1e` are slower than VP9's,
    but that only matters for the one-time offline conversion step, not runtime playback — lean
    toward AV1 for its better compression on a 9.4 GB source set).
  - Audio: same Ogg Vorbis treatment as the short loops, muxed or kept as a sidecar synced by
    timestamp, following the same JSON-sidecar pattern `hlconv` already uses for animations.
- **Division of labor, to keep the UE-licensed surface minimal**: the UE helper's only job is
  `.bk2` → raw YUV frames + PCM audio (or directly into WebM if bundling `libaom`/`libvpx` inside the
  helper turns out convenient — optional, not required). The actual AV1/VP9 encode and Ogg Vorbis
  encode happen afterward in ordinary Rust/.NET code already in the `hlconv` pipeline, using only
  BSD-licensed, non-Unreal tooling — so the only place Epic/RAD's terms ever apply is the one small
  helper binary, not the rest of the asset pipeline or the client.

---

## 3. This PC, checked read-only

- **No Unreal Engine 5 installed.** `C:\Program Files\Epic Games` contains only `DirectXRedist`,
  `GameInputRedist`, and `Launcher` — no `UE_5.*` folder anywhere.
- **Epic Games Launcher is installed**, with exactly one manifest item in
  `C:\ProgramData\Epic\EpicGamesLauncher\Data\Manifests\`: `CCD8779CE36E8FC3FC0E3A9C98E3A2B3.item` →
  `DisplayName: "Hogwarts Legacy Creator Kit"`, `InstallLocation:
  C:\Program Files\E\HogwartsLegacyCreatorKit`, `AppVersionString: 1404437`. No UE5, no other Epic
  titles registered.
- **Visual Studio**: no full VS IDE — only **Visual Studio Build Tools 2022**, `17.14.39` (August
  2026 release, `installationVersion 17.14.37614.0`), installed 2026-08-27. It already has the C++
  toolchain UE5.x needs: **MSVC `14.44.35207`** (`VC\Tools\MSVC\14.44.35207`) and **Windows 10 SDK
  `10.0.26100.0`** (`Windows Kits\10\Include\10.0.26100.0`) — both current enough for UE5.3+'s
  VS2022/MSVC-v143 requirement. Not verified this pass (read-only, didn't probe further): whether
  the "Desktop development with C++" workload's full component set (ATL/MFC, exact optional
  sub-components UBT's prerequisite checker looks for) and a .NET SDK for `UnrealBuildTool` are
  present — worth a quick `dotnet --version` / component-list check before a real build attempt.
- **Hogwarts Legacy Creator Kit** (`UE4.27`, at `C:\Program Files\E\HogwartsLegacyCreatorKit`) does
  contain the Bink plugin:
  - `Engine\Plugins\Media\BinkMedia\BinkMedia.uplugin` — `"Version": 2.0`, `"CreatedBy": "Epic
    Games, Inc."`, two modules: `BinkMediaPlayer` (`Runtime`, blacklisted on `Server` targets) and
    `BinkMediaPlayerEditor` (`Editor`). **Binaries only** — `Binaries\Win64\UE4Editor-BinkMediaPlayer.dll`
    and `...BinkMediaPlayerEditor.dll`; no `Source/` folder, so no `binkplugin.h` header or buildable
    module code ships in this Kit.
  - `Engine\Binaries\ThirdParty\Bink\Bink2ForUnreal.exe` (2.05 MB, an **encoder**, not a decoder —
    "You create Bink files using the 'Bink 2 Encoder for Unreal'...") and
    `BinkforUnrealEngine.pdf` (Epic's own plugin usage doc, read in full for §1.4/§2a above).
  - **UE4.27 Bink was indeed free** — confirmed by Epic's own 2021 announcement that free bundling
    began with UE 4.27+ / UE5 Early Access specifically, matching what's found here: a complete,
    apparently unrestricted `BinkMedia` plugin (disabled by default, but present with no license-key
    gating visible in its `.uplugin`).
- No decode-only Bink CLI was found anywhere on this PC — only the encoder tool. A helper will need
  to actually embed the plugin's playback code path, not just shell out to an existing RAD tool.

---

## 4. Recommended plan

| Step | What | Effort | Bloat cost |
|---|---|---|---|
| 1 | Confirm the project stays free/non-monetized (it already is) — makes the whole royalty analysis moot regardless of what the helper links | none | none |
| 2 | Owner installs UE5 via the free Epic Games Launcher (same account already used for the HL Creator Kit); no GitHub link needed for this path | ~1 hr owner time, $0 cost | ~40–100 GB on the **dev** machine only (trim optional platforms/content in the installer to reduce this); **zero** cost to end users, who only ever get the small helper .exe |
| 3 | Prototype a `Program`-type target (à la `BlankProgram`) enabling only `Core` + `BinkMedia`; first task is literally just seeing whether `binkplugin.h`'s low-level API (now visible once real UE5 Source is present) can pull raw frames without an RHI/render-target | small–medium; mostly investigation, this is the one open technical question this pass couldn't resolve without installing the engine | dev-time only |
| 4 | If headless decode isn't possible, fall back to a minimal packaged Shipping app (2b) that decodes-and-exits | medium | helper grows to ~150–300 MB, still dev/build-time only, still never reaches the shipped Bevy client size in a meaningful way since it's a separate one-time-run tool |
| 5 | Encode helper output to AV1/WebM (long clips) or KTX2 flipbook + Ogg Vorbis (short loops) entirely in existing Rust/.NET `hlconv` code — no Unreal/Epic terms apply to this step | small–medium, mostly wiring into the existing "convert on demand, cached by build id" pipeline (`ARCHITECTURE.md` §3) | none beyond ordinary BSD-licensed crates (`dav1d-rs`/`rav1d`, `vpx-rs`-equivalent) |
| 6 | Ship the compiled helper .exe alongside `hlconv`; the client calls it once per not-yet-cached `.bk2`, same pattern as every other asset type | small (wiring) | one extra small binary (§2a/2b size estimates) bundled with the installer, invoked rarely (first-run only, per build id) |
| 7 | If step 3 shows the helper can't be made lean (RHI unavoidable) *and* the size/complexity isn't worth it, the honest fallback is: skip Bink video for now (per `world-objects.md` §6.3/§6.4, the generic picture-frame feature ships with zero new tech either way) and revisit a direct RAD license only if video becomes a real priority | — | — |

**What the owner needs to do**: install Unreal Engine 5 through the Epic Games Launcher (free,
same account as the Creator Kit) — that's the only blocking action; everything else here is
engineering investigation once the engine is present to actually read `BinkMedia`'s `Source/`
folder and confirm the headless-decode question in §2a/step 3.
