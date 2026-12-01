# Web client — one-day proof (2026-09-29)

**Question asked:** can `openhl view` (the character/mesh viewer) run as WebAssembly
in Chrome, loading the player's own converted assets, instead of a native `.exe` —
so Smart App Control blocking fresh native `openhl.exe` builds stops being a wall.

**Verdict: yes, and it's proven end to end**, not just argued — including with the
real animated Hogwarts Legacy student character, not just a stand-in prop. A
trimmed `client` crate builds for `wasm32-unknown-unknown`, `wasm-bindgen` packages
it, and it renders the real `SK_Biped_M` character — fully textured (uniform,
skin, hair, eyes), skinned to its 188-bone skeleton, and **animated through the
data-driven `anim` state machine** (idle → walk → jog → sprint → slow down, the
same `assets/animsets/biped.ron` the native viewer uses) — in **headless Chrome
via real WebGPU** (`backend: BrowserWebGpu`, not a WebGL fallback), loading the
glb/KTX2/material JSON from a local HTTP server. Screenshots:
`shots/biped_walk.png`, `shots/biped_jog.png` (mid-stride, different frames —
proving motion, not a single static pose); paths in "Evidence" below.

The **production File System Access asset reader is also implemented** —
`showDirectoryPicker` behind a real button click, permission + the picked handle
persisted in IndexedDB so returning players skip the click, a custom `AssetReader`
over the handle including range reads — and compiles clean for wasm32. It can't be
exercised by this session's automated headless Chrome (the picker needs a real
user gesture, and no synthetic input is used on this machine regardless), so it's
verified by compilation and code review, not a screenshot; "Production path:
File System Access" below has the one-line manual test for a person to run.

## What works (verified today)

1. **Toolchain, no SAC blocks hit.**
   - `rustup target add wasm32-unknown-unknown` — clean.
   - `wasm-bindgen` CLI: official prebuilt
     `wasm-bindgen-0.2.129-x86_64-pc-windows-msvc.tar.gz` from the GitHub release
     matching the `Cargo.lock` version, downloaded to
     `%LOCALAPPDATA%\OpenHL\webtools\`, SHA-256 verified against the release's
     published `.sha256sum` before running. `wasm-bindgen.exe --version` and the
     real `--target web` invocation both ran without an Application Control
     prompt or `os error 4551`.
   - `cargo build -p client --target wasm32-unknown-unknown --bin openhl` —
     succeeds (dev profile; see "sizes" for why release wasn't attempted).
   - One real SAC-shaped false alarm, ruled out, not a policy block: the first
     `cargo check --target wasm32-unknown-unknown` failed with
     `E0463 can't find crate for 'assert_type_match'` (a `bevy_reflect`
     proc-macro dependency). `cargo clean -p assert_type_match && cargo build -p
     assert_type_match` fixed it — a stale/corrupt host-side artifact from an
     earlier build, not an Application Control denial (no `4551` / `0x800711C7`
     / "Application Control policy" text anywhere in the output). Recorded here
     per the crash-discipline habit even though it's not an OpenHL crash.

2. **`shared` (bevy ECS, avian3d, bevy-tnua) compiles clean for wasm32** with no
   code changes — good sign for eventually porting the real netcode/movement
   sim, since the physics/animation stack itself has no native-only assumptions.

3. **`client` compiles and *links* for wasm32** after cfg-gating (below) — a real
   `.wasm` artifact, not just `cargo check`.

4. **`wasm-bindgen --target web` packages it** into `openhl.js` + `openhl_bg.wasm`
   with zero errors, using the exact toolchain rule above.

5. **It runs in headless Chrome and renders through real WebGPU**, textured and
   shadowed, loading a real hlconv-converted mesh + KTX2 materials from a local
   HTTP server:
   - `AdapterInfo { ..., backend: BrowserWebGpu, ... }` in the console log —
     confirmed WebGPU, not the WebGL2 fallback (`bevy`'s default; see "gotchas").
   - Material build log shows the *same* `hlmaterial` mapping logic as native:
     `material MI_Ivy_B_Green [MI_Ivy_B_Green < MM_Foliage_Master, BLEND_Masked,
     two-sided] generic`, base color + normal + packed-MRO all resolved. (First
     pass, a small foliage prop — see next point for the real character.)
   - `hlmaterial: all textures assigned at 1.12 s`, then `focus: center ≈ origin,
     radius 1.238` (the orbit camera auto-framed the model) — the same systems
     `viewer.rs` runs natively, unmodified.

6. **The real `SK_Biped_M` student character renders, textured and animated**,
   from `%LOCALAPPDATA%\OpenHL\scratch\m1\` (`mesh_SK_Biped_M.glb` + its
   `materials\` + the 7 `anim_Hu_BM_*.glb` clips — exactly what native
   `openhl view` takes):
   - Every material class resolved correctly: hair (`MM_HairSheet`), eyes
     (`MM_Eye`), eyelashes (`MM_Eyelash`, translucent), skin (`MM_Skin` /
     `MM_Skin_Simple`), and the uniform pieces (`MM_BasicMRO`) — nine materials
     total, the full character, not a cherry-picked one.
   - `anim::runtime`: `animset biped: loading 7 clips from hlweb0 (biped.ron)`,
     each clip's reference speed measured correctly (walk 1.5 m/s, jog 4.75 m/s,
     sprint 7.0 m/s — matching the `.ron`'s own numbers), then
     `entity 388v0: animset biped attached (188 named nodes)` — the same
     joint-name retargeting the native viewer uses, on the real skeleton.
   - `anim::demo`'s `--speed-ramp` (query param `ramp=1`) scripted the ground
     speed through the whole blend and logged a foot-slip ratio near 1.0 the
     entire time (0.93, 1.01, 0.94, 1.00, 0.95, 1.03, 1.01, 0.94 — 1.0 = no
     foot sliding), confirming the animation is actually synced to the
     (simulated) motion, not just looping: `slip check t=2.52: ground 1.56 m/s,
     stance foot back-speed 1.57 m/s, ratio 1.01`.
   - Two screenshots ~3 s apart during the ramp show different mid-stride poses
     (`biped_walk.png`, `biped_jog.png`) — motion, not one static frame.
   - `FrameTimeDiagnosticsPlugin` + a JS-heap read every 2 s (added for this
     pass — see "Measurements"): 94–140 fps (mean ≈120), 7.3–11.7 ms/frame,
     12.6–39 MiB JS heap, for the whole run including asset load.

## What was built to get there

### Toolchain / build

- `rustup target add wasm32-unknown-unknown` (already on the machine now).
- `wasm-bindgen` CLI pinned to match `Cargo.lock`'s `wasm-bindgen = 0.2.129`, at
  `%LOCALAPPDATA%\OpenHL\webtools\wasm-bindgen-0.2.129-x86_64-pc-windows-msvc\`.
- Build: `cargo build -p client --target wasm32-unknown-unknown --bin openhl`
  (same `[[bin]] name = "openhl"`, no new binary target needed — see "web entry
  point" below for why).
- Package: `wasm-bindgen --target web --out-dir <dir> --out-name openhl
  --no-typescript target\wasm32-unknown-unknown\debug\openhl.wasm`.

### Cargo.toml (`crates/client/Cargo.toml`)

- `hlassets` and `kira`/`cpal` moved to
  `[target.'cfg(not(target_arch = "wasm32"))'.dependencies]`. `hlassets` pulls
  `rusqlite` (bundled sqlite, needs a C compiler for the *target*) and
  `repak`'s `oodle`/`compression` features (`zstd-sys`, also C); this machine
  has no `clang`/wasm sysroot, so these fail immediately and cleanly
  (`error occurred in cc-rs: failed to find tool "clang"`, then
  `getrandom`'s "the wasm*-unknown-unknown targets are not supported by
  default" for an old transitive `rand`). No workaround attempted — the web
  build reads the browser's own asset handle instead of the game install
  directly, so it never needed these.
- Added `wasm32`-only deps: `wasm-bindgen`, `wasm-bindgen-futures`, `js-sys`,
  `console_error_panic_hook`, `web-time` (drop-in for `std::time::Instant`,
  which **panics** at runtime on `wasm32-unknown-unknown` — it compiles, it
  just always fails), `getrandom/js`, and a `web-sys` feature list covering
  `fetch` (`Window`, `Response`), DOM manipulation for the status line/button
  (`Document`, `Element`, `HtmlElement`, `Event`/`EventTarget`), File System
  Access (`FileSystemHandle`/`FileSystemDirectoryHandle`/`FileSystemFileHandle`
  and friends), minimal IndexedDB (`IdbFactory`/`IdbDatabase`/`IdbObjectStore`/
  `IdbRequest`/...), and `Performance` (JS heap size logging).
- New `.cargo/config.toml`: `rustflags = ["--cfg=web_sys_unstable_apis"]` for
  the `wasm32-unknown-unknown` target only. The File System Access `web-sys`
  bindings are gated behind this flag upstream; without it, `fsa.rs`/`web.rs`'s
  production-path code doesn't compile at all (not a runtime failure — a hard
  `error: cannot find function` at the call sites). No effect on the native
  build.
- Added `bevy`'s `"webgpu"` feature alongside the existing default `"webgl2"`
  (bevy's default). **This one line is the difference between a WebGL2
  fallback and real WebGPU** — see "gotcha #1" below; without it the same code
  ran, but through ANGLE/Vulkan-over-GL and hit a framebuffer-validation crash
  bevy's post-processing stack doesn't expect on that path.

### Code (`crates/client/src`)

- `main.rs`: `mod play/perf/terrain/water/audio` and the `hlassets` import are
  `#[cfg(not(target_arch = "wasm32"))]`. `mod texstream` is native-only too
  (below). A `#[cfg(target_arch = "wasm32")] mod web;` supplies the wasm
  `fn main()`; the native `fn main()` (CLI, `doctor`, `gpu_lock`) is unchanged
  and still compiles.
- `world/mod.rs`: split so `render::gi`/`render::sky` (which read `LevelState`/
  `light_units` to decide sky and exposure even in the viewer, where the state
  just stays `Idle`) don't need the loader. `colliders` (pure avian3d geometry,
  no IO) stays universal; `inspect`/`stream`/`tier` (the `std::fs`-backed level
  loader) are native-only. `LevelState`/`LevelPhase`/`LevelStats`/`LevelEntity`/
  `light_units`/`parse_tf` stay universal (plain data + math, no IO).
- `hlmaterial.rs` — the part worth reading closely if this gets extended:
  - **The real blocker wasn't compiling, it was the library index.**
    `Library::index_dir` calls `std::fs::read_dir` to discover which
    `.json`/`.ktx2`/`.png` files exist in a material folder. That call
    *compiles* on wasm32 (rustc's stub just returns `Err`, doesn't panic — most
    `std::fs`/`std::env` calls behave this way on `wasm32-unknown-unknown`,
    which is why so little of this file needed touching) but always finds
    nothing, so every material would silently fall back to flat grey. Fixed by
    adding `Library::index_manifest` (same classify-by-extension logic, fed a
    file-name list instead of a directory scan) and a `json_text: HashMap`
    that `read_json` checks before hitting disk — both filled from a
    **pre-fetched manifest** (see "asset access" below) instead of scanned.
  - `write_blocking()` on `GltfExtensionHandlers`'s lock (`async-lock`) is
    `#[cfg(not(target_family = "wasm"))]` upstream — nothing to block on with
    one thread. Swapped for `try_write()` (uncontended at plugin-build time on
    every target).
  - The GPU-texture path (`Job::tex`, `JobKind::Gpu`) is native-only
    `texstream::TexId` + the mip-tail/partial-range streamer, or wasm-only
    `Handle<Image>` loaded whole through the ordinary `AssetServer`
    (`server.load("hlmat0://Foo.ktx2")`). **wasm gets no texture streaming**:
    every KTX2 loads its full mip chain in one shot via Bevy's own KTX2 loader
    (confirmed already used natively as the "can't cut this file" fallback, so
    it's a proven decode path, just now the *only* path on web).
- `viewer.rs`: `run()`/`parse()`/`main()` (CLI, `std::fs` file checks,
  `std::path::absolute`) stay native-only. New `run_web(args, asset_root,
  materials_dir, manifest)` registers one relative asset source instead of one
  per file's native directory, then shares every system after that
  (`setup`, `bind_parts`, `build_clips`, `focus_model`, `keys`, `orbit_camera`,
  `hud`, `auto_exit`) unmodified with the native build.
- `web.rs`: the browser entry point. Picks a path by whether the URL has
  dev/test query params (`root`/`mesh`/`mdir`, plus `yaw`/`pitch`/`zoom`/`scale`/
  `exit_after`/`screenshot`/`animset`/`ramp`): if so, the HTTP dev/test path
  (`fetch()`es the material manifest + every `.json`'s text, then
  `viewer::run_web`); if not, shows a "Choose OpenHL folder" button and runs the
  File System Access production path once it's clicked (see below). Page status
  ("make the page state obvious") is a `<p id="openhl-status">` `web.rs` creates
  and updates itself, not a separate hand-written script.
- `fsa.rs` (new, wasm32 only): `FsaAssetReader`, a Bevy `AssetReader` over a
  picked `FileSystemDirectoryHandle` — `read`/`is_directory` via
  `getDirectoryHandle`/`getFileHandle`/`getFile`, plus `list_names` (real
  directory enumeration via `.keys()`, an async iterator) for the material index
  and `read_range` (`File.slice(start, end)`) as the primitive a future wasm
  `texstream` would need (not wired in — see "go/no-go").
- `idb.rs` (new, wasm32 only): a minimal raw IndexedDB key-value store (one
  database, one object store, one key) that persists the picked directory
  handle — handles are structured-cloneable but not JSON, so `localStorage`
  can't hold one.
- `anim/def.rs`, `anim/mod.rs`: `load_from_text`/`register_sources_wasm` — the
  wasm equivalents of `def::load`/`register_sources`, parsing an already-fetched
  (or embedded) `.ron` text instead of `std::fs::read_to_string`-ing it, with no
  existence checks (the browser can't stat). The clip directory is whatever
  asset source the mesh already loads from (`"hlweb0"`), since the native
  convention already puts anim clips next to the mesh.

## Asset access

**Dev/test path (implemented and proven today):** the converted-asset folder is
served by a plain static HTTP server (`python -m http.server`, bound to
`127.0.0.1` only) rooted so the page and a `world/` copy are siblings; `?root=`
and `?mdir=` are relative URLs under that root. Since Bevy's own
`AssetSourceBuilder::platform_default` already resolves to
`bevy_asset::io::wasm::HttpWasmAssetReader` on `wasm32` (fetch-based), meshes
load with **zero custom `AssetReader` code** — only the material *index*
(file listing + JSON text) needed the manifest workaround above, because that
part bypasses the asset server and hits `std::fs` directly.

A tiny generator (`_manifest.json` = a JSON array of file names in the material
directory) has to run before serving; today that was one inline Python
one-liner, not yet a checked-in `tools/web-manifest.py` — the doc comments in
`web.rs` reference that filename as where it belongs. **Never copies game
assets into the repo**: the manifest step and the HTTP root both point at a
local scratch copy under `%LOCALAPPDATA%\OpenHL\scratch\`, same rule as native.

**Production path — implemented, compiles, not automatable:** `web.rs` shows a
"Choose OpenHL folder" button when the page has no dev query params. Clicking it
(inside the click handler's own call stack, so the user-activation gesture is
still live when `showDirectoryPicker()` is actually invoked) gets a
`FileSystemDirectoryHandle`, which `idb.rs` saves to IndexedDB. `fsa.rs`'s
`FsaAssetReader` then serves as the `hlweb0`/`hlmat0` Bevy asset sources exactly
like the HTTP reader does, so `viewer::run_web`'s shared tail (`setup`,
`bind_parts`, `build_clips`, ...) doesn't know or care which backend it's
talking to (`viewer::WebMeshSource`/`WebMaterialsSource` pick the reader; see
`viewer.rs`). Unlike the HTTP path, the material index is built from a **real
directory listing** (`FileSystemDirectoryHandle::keys()`, an async iterator) —
no manifest workaround needed, because that's exactly the capability plain HTTP
doesn't have and File System Access does. On a later visit, `web.rs` first
checks IndexedDB and `handle.queryPermission()` (no gesture needed to *query*,
only to *request*); if still granted, it skips the button entirely.

This needed one build-time addition: the File System Access bindings in
`web-sys` (`showDirectoryPicker`, `FileSystemHandle` permissions,
`FileSystemDirectoryHandle::keys/values/entries`) are gated behind
`--cfg web_sys_unstable_apis` upstream. `.cargo/config.toml` now sets that flag
for the `wasm32-unknown-unknown` target only (no effect on the native build).

**Why this can't be in the automated proof**: `showDirectoryPicker()` requires a
live user-activation gesture; no combination of headless Chrome flags or CDP
calls substitutes for one (and this machine's rules forbid synthetic input
regardless). So this path is verified by `cargo check`/`cargo build` for
`wasm32-unknown-unknown` succeeding (it does — `fsa.rs`/`idb.rs`/`web.rs`'s
production code all compile) and by code review, not a screenshot.

**Manual test for a person to run:**
1. `python -m http.server 8743 --bind 127.0.0.1` from `%LOCALAPPDATA%\OpenHL\scratch\`
   (same served directory the dev/test path uses — `webclient\` holds the wasm/JS,
   `m1\` is a ready-made test folder with the converted student character).
2. Open `http://127.0.0.1:8743/index.html` (no query string) in a normal
   browser window.
3. Click **"Choose OpenHL folder"**, pick `m1` in the file dialog.
4. **Expect**: the status line updates ("found mesh_SK_Biped_M.glb; reading
   materials...", then "192 material files, ... json sidecars; starting the
   viewer..."), then the textured student appears and automatically plays
   through idle → walk → jog → sprint → slow down (the same ramp the automated
   HTTP-path proof captured). Reloading the page afterward should skip the
   button and load straight from the remembered folder.

## Gotchas hit (each is a real, reproducible finding, not speculation)

1. **Bevy defaults to WebGL2 on wasm, not WebGPU.** `bevy`'s `default` feature
   list includes `"webgl2"`; `"webgpu"` is a separate, non-default feature.
   Without it, the exact same code ran fine — `AdapterInfo { ..., backend: Gl,
   driver_info: "WebGL 2.0 (OpenGL ES 3.0 Chromium)", ... }` — until first
   frame, where it hit `GL_INVALID_FRAMEBUFFER_OPERATION:
   glCopyTexSubImage2D: Framebuffer is incomplete: Depth stencil texture in
   color attachment` → `CONTEXT_LOST_WEBGL` → Bevy's own render-error handler
   quit the app. That's a real incompatibility between `RenderQualityPlugin`'s
   post-process stack (HDR, tonemap, bloom, SSAO, MSAA config) and the
   ANGLE-over-Vulkan WebGL2 translation path in this Chrome build — **not**
   investigated further, because adding the one-line `"webgpu"` feature made it
   moot: same code, `backend: BrowserWebGpu`, no crash, renders correctly. If a
   real WebGPU path weren't available (older browsers), that WebGL2 bug would
   need its own fix.
2. **`--virtual-time-budget` is the wrong tool for a continuously-rendering
   WebGPU page.** It's built for network/timer determinism during page *load*;
   once the last network fetch quiesces it considers the budget satisfied and
   tears the page down, regardless of the nominal ms value or whether
   `requestAnimationFrame` has run enough times yet. Every run with it stopped
   at exactly the same point — right after the glTF scene finished spawning,
   before the *next* frame's material/texture systems ran — at both 20 s and
   90 s budgets. Fix: run Chrome normally (real wall clock,
   `--remote-debugging-port`, no `--virtual-time-budget`), `sleep` for real
   seconds, then pull a screenshot over the DevTools Protocol
   (`Page.captureScreenshot`) instead of the one-shot `--screenshot` CLI flag.
3. **`--use-angle=vulkan` crashed WebGPU adapter creation** on this machine
   (`"A valid external Instance reference no longer exists"` → Rust panic in
   `bevy_render::renderer`, `unreachable` trap). Switching to
   `--use-angle=d3d11 --use-cmd-decoder=passthrough` (still headless, still
   `--enable-unsafe-webgpu`) fixed it. Not root-caused further — logged as a
   flag choice, not a code bug, since it reproduced identically across runs and
   is specific to this GPU/driver/Chrome combination.
4. **The material-library log line undercounts on wasm** — `Library::index`
   logs `"N json, N ktx2, N png"` before the wasm manifest merge runs (it's a
   different code path from `index_dir`), so the console always shows `0 json,
   0 ktx2, 0 png` even when the manifest fills them in a moment later and
   materials build correctly. Cosmetic; not fixed today, noted so it isn't
   mistaken for a real failure next time.

## Measurements

Foliage prop (small, first pass) vs. the real `SK_Biped_M` student character
(full skeleton, 9 materials, 7 anim clips):

| | Foliage prop | Student character |
|---|---|---|
| wasm binary (dev, debuginfo=0) | 146 MB | 153 MB (+ FSA/IndexedDB/animset code) |
| `wasm-bindgen` output | `openhl.js` 168 KB + `.wasm` 143 MB | `openhl.js` 181 KB + `.wasm` 144 MB |
| `wasm-bindgen` processing time | 17–19 s | ~30 s |
| Test asset set on disk | 4.8 MB (1 mesh, 1 material) | ~670 MB folder (mesh + 192 material files; only the referenced textures actually fetch) |
| Page load → all materials built | ~5.7 s | ~1.1 s (`hlmaterial: all textures assigned at 1.12 s`, from a warm local server) |
| **Frame time** (`FrameTimeDiagnosticsPlugin`, logged every 2 s) | not measured (added after) | **94–140 fps, mean ≈120 (7.3–11.7 ms/frame)**, for the whole run incl. asset streaming-in |
| **JS heap** (`performance.memory.usedJSHeapSize`) | not measured | **12.6–39.1 MiB** over the run |

wasm build time (`cargo build --target wasm32-unknown-unknown`) was ~5–8 min for
either scene (dominated by `bevy`/`wgpu`'s own compile, not asset size).
`wasm-bindgen` CLI itself: prebuilt binary, checksum-verified, no SAC issue (see
"What works").

**Release build not attempted for wasm**: `docs/BUILD-EN­V.md` already documents
`--release` as SAC-blocked natively (`icu_normalizer_data`/`icu_segmenter_data`
build scripts); build scripts run on the host regardless of `--target`, so the
same block almost certainly applies here too, and per the standing rule this
wasn't re-tested "just to re-roll a verdict." **146 MB dev is not a shippable
number** — a real release build (`opt-level = "z"`/`"s"`, LTO, `wasm-opt -Oz`)
would very plausibly bring this to the 15–40 MB range typical of Bevy-on-web
projects, but that's a claim from general Bevy/wasm experience, not something
measured here.

## What wasn't tested

- **The File System Access production path end to end.** Implemented, compiles
  for wasm32, verified by code review — not exercised in a real browser, because
  `showDirectoryPicker()` needs a live user gesture (see "Asset access"). The
  manual test above is the way to actually run it.
- **Partial/range KTX2 reads** (`FsaAssetReader::read_range` exists but nothing
  calls it yet — see "go/no-go"; this proof's textures all load whole).
- **IndexedDB persistence across a real second visit** — the save/load code
  compiles and follows the standard pattern, but confirming "reload the page and
  it skips the button" needs the same manual click as the rest of the FSA path.
- **Memory at a scale that would stress the ~4 GB wasm32 ceiling.** The student
  character's JS heap (≤39 MiB) is nowhere near it; see "go/no-go" for why this
  matters far more for the *world* client (1.8 GB of meshes alone) than for the
  viewer.
- **The world streamer / netcode port** — out of scope for this proof by design
  (see "go/no-go").

## Go/no-go for porting the full world client

**Go, with the streaming architecture treated as load-bearing, not an
optimization.** The character viewer — now proven with the *real* student
character, not a stand-in: 188 bones, 9 materials, 7 animation clips, the actual
data-driven state machine, ~120 fps / 8–12 ms frame time in headless Chrome — is
still the easy 20%: one character, one camera, a fixed small asset set. The full
client (`world::tier`, `world::stream`, `texstream`, physics, netcode) is a
different cost profile:

- **CPU: single-threaded is real, and it's not just "slower."** wasm32 without
  the `atomics`/`bulk-memory` target features and a `SharedArrayBuffer`-based
  thread pool (which `bevy_tasks` supports but this build didn't enable, and
  which needs `Cross-Origin-Opener-Policy`/`Cross-Origin-Embedder-Policy`
  headers the dev `python -m http.server` doesn't send) runs Bevy's
  `AsyncComputeTaskPool` cooperatively on one thread. Natively, collider
  trimesh building, texture streaming's mip-tail decode, and glTF parsing all
  run in parallel with the main render loop; on today's wasm build they'd all
  compete with rendering for the same thread's time slice. `texstream` itself
  is excluded from wasm today specifically because of this plus its
  `Instant`-based pool-fitting logic — porting it (not just bypassing it as
  this proof did) means re-deriving its time-slicing against
  `bevy_platform`'s wasm clock and re-testing the pool math without real
  background threads.
- **Memory: 32-bit wasm's ~4 GB address space is a hard ceiling**, and the
  existing single-region cache blows past it on its own — the courtyard
  level's `world/meshes/` alone is **1.8 GB** on disk before decompression
  into GPU-ready buffers. `texstream`'s whole design (a fixed-size resident
  pool, demand-driven mip selection, dropping textures nothing's using) is
  *exactly* the mechanism this needs, doubly so once meshes/colliders are
  competing for the same address space — but see above, it isn't ported yet.
  `memory64` (wasm's 64-bit linear memory proposal) would remove the ceiling
  but needs `wasm64-unknown-unknown` (nightly-only in this toolchain today, a
  different ABI, and Chrome support for it is still experimental) — not a
  near-term fix, plan around the 4 GB limit rather than waiting on it.
- **Asset IO**: neither backend does partial-range reads yet. The HTTP path
  would need `Range` requests (server-dependent; Python's stdlib `http.server`
  doesn't support them, a real server would); the FSA path has the primitive
  (`FsaAssetReader::read_range`, `File.slice(start, end)`, added this pass) but
  nothing calls it — `texstream` itself is still native-only (see "Cargo.toml"),
  so porting it to actually use `read_range` (and an HTTP-Range equivalent) is
  the real remaining work, not inventing the mechanism.
- **What already de-risks the port**: `shared` (the actual gameplay sim —
  avian3d, bevy-tnua, the ECS) compiles for wasm32 today with **zero changes**.
  `hlassets` is the only crate with a hard, structural wasm32 incompatibility
  (native C deps), and it's already isolated behind `hlassets`-specific calls
  in `main.rs`/`world::{inspect,stream}` — nothing else in the client reaches
  into it. That's a much smaller, better-contained boundary than "everything
  might need porting."

**Bottom line**: the character viewer proves the *mechanism* (wasm32 build,
WebGPU render, browser-native asset fetch, no SAC exposure) works today. The
full world client is a real second project on top of it — mainly re-deriving
`texstream` and the tier loader's concurrency model for a single-threaded,
memory-bounded runtime — not a bigger version of today's cfg-gating exercise.

## Evidence

All in the session scratchpad (`%LOCALAPPDATA%\Temp\claude\...\scratchpad\`; not
copied into the repo — byproducts of local test runs, not design artifacts, and
never game assets per the repo's own rule):

- `shots/proof6.png` — the foliage prop, first WebGPU render (textured, shadowed).
- `shots/biped_walk.png`, `shots/biped_jog.png` — the real student character,
  textured, mid-stride, ~3 s apart (proves motion). `shots/biped_end.png` — a
  closer framing of the same character after the ramp settled.
- `chrome_run6.log` (foliage prop), `chrome_biped2.log` (student character, full
  material list + `anim::runtime` clip-loading trail + the foot-slip-checked
  speed ramp + `FrameTimeDiagnosticsPlugin`/JS-heap lines quoted above).

Code: `crates/client/Cargo.toml`, `.cargo/config.toml`,
`crates/client/src/{main.rs, web.rs, fsa.rs, idb.rs, viewer.rs, hlmaterial.rs,
world/mod.rs, anim/mod.rs, anim/def.rs}`.
