# Portability and self-containment (audit 2026-10-01)

**Owner rule (governing).** The player-facing client relies as little as possible on what the user
has installed; it is self-contained and works on Windows, Linux (including HL installed through
Steam/Proton) and macOS. We host no downloads: the only data sources are what ships inside our
client package and the user's own HL install, read at runtime.

This note audits every runtime dependency of `openhl` (client) and `openhl-server`, records what
was fixed on 2026-10-01, and lists what remains per OS.

## Audit table

Legend: **static** = compiled into our executable (Rust, or C/C++ built from source by a build
script); **system** = OS component every supported install has; **dynamic** = shared library
loaded from the user's system; **dlopen** = loaded at runtime only if present (feature degrades or
another backend is chosen); **external** = separate program.

| Dependency | Used by | Windows | Linux | macOS | How it's linked | Status / fix |
|---|---|---|---|---|---|---|
| **Oodle** (Kraken/Mermaid/… blocks in `.ucas` and legacy `.pak`) | client, server | ✓ | ✓ | ✓ | **static** pure Rust (`oozextract` in `crates/oodle_shim`) | **FIXED.** Was a DLL downloaded from GitHub (Windows-only). Download path removed; DLL only via `OPENHL_OODLE` (dev cross-check). Byte-identical on real blocks (§Oodle). Licence decision open (§Decisions). |
| repak (legacy `.pak` index) + zstd / lz4 / flate2 | client, server | ✓ | ✓ | ✓ | static (zstd-sys C source built by `cc`) | OK. Needs a C compiler for the *target* at build time only. |
| ACL animation decompression (`native/acl_bridge.cpp`, header-only ACL 2.1) | client, server (hlassets) | ✓ | ✓ | ✓ | static C++ lib built by `cc` | OK. Header-only, no C++ runtime DLL (dumpbin: no `msvcp140`). With `+crt-static` its CRT is static too. Needs a C++17 compiler for the target at build time. |
| SQLite (`rusqlite`, `bundled`) | client, server | ✓ | ✓ | ✓ | static (amalgamation built by `cc`) | OK. |
| MSVC C runtime (`VCRUNTIME140.dll`) | client, server (Windows) | needs VC++ redist | — | — | was **dynamic** | **FIXED**: `+crt-static` for `x86_64-pc-windows-msvc` in `.cargo/config.toml`. The UCRT (`api-ms-win-crt-*`) is part of Windows 10+. |
| TLS (`rustls` + `ring`; account API pinning) | client (`shared/account`), server | ✓ | ✓ | ✓ | static (ring's C/asm built by `cc`) | OK. No OS cert store: the client pins server certificates (`known_servers.json`), the server serves its own. `ureq` + `webpki-roots` (only used for the Oodle download) **removed** from hlassets. |
| Graphics: wgpu (DX12 / Vulkan / Metal) | client | DX12 or Vulkan (system) | Vulkan via `libvulkan.so.1` (**dlopen**, Mesa or vendor driver) | Metal (system) | dlopen / system | OK. Linux needs a Vulkan driver (every current Mesa/NVIDIA install has one). No GL fallback configured on native. |
| Windowing: winit (Win32 / X11 / Wayland / AppKit) | client | system | X11 via `x11-dl` (**dlopen** libX11/libXcursor/…), Wayland via `wayland-sys` (**dlopen**) | system | dlopen | OK. |
| Audio: kira 0.12 + cpal, bevy_audio (rodio/cpal) | client (music, SFX, voices, voice chat) | WASAPI (system) | ALSA: `alsa-sys` **links `libasound.so.2`** (PulseAudio/PipeWire via its ALSA plugin) | CoreAudio (system) | dynamic on Linux | Acceptable: libasound is on every desktop distro. Build needs `libasound2-dev` + `pkg-config`. |
| Gamepads: gilrs (bevy_gilrs) | client | XInput / WGI (system) | **links `libudev.so.1`** | IOKit (system) | dynamic on Linux | Acceptable (systemd distros have it). Build needs `libudev-dev`. Could be dropped by disabling Bevy's `bevy_gilrs` feature if a target lacks udev. |
| Native folder picker: `rfd` 0.15 | client launcher | IFileDialog (system) | xdg-desktop-portal over D-Bus (`ashpd`, pure Rust) | NSOpenPanel (system) | system service | OK: falls back to the launcher's typed path field when no portal answers. |
| Registry (`winreg`) for the Steam path | hlassets | ✓ | — | — | `cfg(windows)` only | OK. |
| HL install finder | client, server | Steam registry + `libraryfolders.vdf`, Epic manifests | **FIXED**: `~/.steam/steam`, `~/.local/share/Steam`, flatpak, snap roots + every `libraryfolders.vdf`; Heroic / legendary `installed.json` for Epic | **FIXED** (best effort): `~/Library/Application Support/Steam`, CrossOver bottles | — | Paths now joined per component (`Phoenix/Content/Paks` was a backslash literal that broke on Unix). `OPENHL_GAME_DIR` and the launcher's picker cover anything else. |
| Per-user data folder (`%LOCALAPPDATA%\OpenHL`) | client, server | `%LOCALAPPDATA%\OpenHL` | **FIXED**: `$XDG_DATA_HOME/OpenHL` (`~/.local/share/OpenHL`) | **FIXED**: `~/Library/Application Support/OpenHL` | `dirs` crate | `hlassets::locate::openhl_home` / `shared::paths::openhl_home`; `OPENHL_HOME` overrides on every OS. Windows path unchanged, so existing caches stay valid. Remaining: `client/src/voicechat/mod.rs` (voice-chat agent's area) still reads `LOCALAPPDATA` directly → on Linux/macOS its `voice.ron` falls back to the temp dir. |
| `gpu.lock` (one game window) | client | `LockFileEx` | `flock` | `flock` | std `File::try_lock` | OK. Lives in the *platform* home (`shared::paths::platform_home`), never moved by `OPENHL_HOME`, so tests can't dodge it. |
| Positional reads (`seek_read` / `read_at`) | hlassets provider | ✓ | ✓ | ✓ | std | OK (`cfg(windows)` / `cfg(unix)` already). |
| Bink 2 video (`tools/binkhelper`, Unreal-built) | **dev only** (`hlconv video`) | Win64 exe | — | — | external | Client never runs it. Moving portraits play pre-decoded flipbooks if present, else HL's poster still (already graceful). Plan below. |
| `.NET` `tools/hlconv` (CUE4Parse) | **dev only** | — | — | — | external | **FIXED 2026-10-02** (§hlconv exports): no client/server code spawns or needs hlconv. Characters (default player, every remote player, the creator's catalog), broom, wand, mounts, creatures, anim sets and the viewer's default rig are all decoded from the install into the runtime cache on first use. hlconv exports are read only through dev overrides (`--mesh`, `OPENHL_AVATAR_DIR`, `scratch://`). |
| Wwise audio (`ww2ogg`, `lewton`), kira's symphonia | client | ✓ | ✓ | ✓ | static pure Rust | OK. |
| Networking (lightyear / UDP / netcode) | client, server | ✓ | ✓ | ✓ | static pure Rust | OK. |
| Python / ffmpeg / Node / VC++ redist / .NET at runtime | — | none | none | none | — | None required by the player client or the server. |

## Oodle

**Why not option b (the install's own Oodle)?** Checked on this PC: HL's install contains no
`oo2core_*` file at all (Oodle is linked statically into `HogwartsLegacy.exe`, not exported), so
there is nothing to load, on any OS. Under Proton it would anyway be a Windows PE DLL. Option b is
therefore impossible; the remaining fallback is a DLL the user names (`OPENHL_OODLE`).

**Option a: pure Rust.** Candidates on crates.io: `oozextract` 0.5.5 (MIT label; port of `ooz`),
`oozle` 0.1.5 (GPL-3.0-or-later; port of `ooz`), `ooz-sys` (bindings to the C++ `ooz`), `oodle`
(another DLL loader). Chosen: `oozextract` (pure Rust, `wide` SIMD, no C, four small `unsafe`
blocks, Kraken/Mermaid/Selkie/Leviathan/LZNA/Bitknit). It is the default backend of
`crates/oodle_shim` (the crate that `[patch]`es repak's `oodle_loader`), so both the IoStore
provider and repak's legacy-pak reader use it. A per-thread extractor avoids reallocating its
scratch per block; a panic inside the decoder is contained to that block (reported as a failed
decode, like the DLL's 0). The DLL's CRC check has no counterpart (ooz ignores block checksums);
HL's blocks don't carry them, and the IoStore sizes are still checked.

**Stock 0.5.5 is not good enough.** On the full install it failed 8 of 384,347 blocks (first as
panics, which would have killed a decode thread): its scratch arena was one 256 KiB block where C
ooz uses 0x6C000, and its u32 bit-reader loads errored where C over-reads up to 3 bytes past a
quantum. It is therefore vendored as `vendor/oozextract` (`[patch.crates-io]`, like wgpu-core /
bevy_render) with those fixes marked "OpenHL patch" (vendor/oozextract/README.md).

**Verification** (`openhl assets oodle [--every N] [--limit N] [--dll <path>] [--no-pak]`): reads
raw blocks from every retail container, decodes each with both decoders, compares byte for byte,
and hashes the output; then re-extracts the game DB from its legacy pak with the built-in decoder
and compares it with the cached copy the DLL extracted earlier. `OPENHL_OODLE_DUMP=<dir>` keeps any
failing block; `cargo test -p oodle_loader -- --ignored dumped_blocks` replays them.

## Verification results (2026-10-01, Steam build 20773316)

- **Every Oodle block of the install, byte-identical:** 384,347 blocks over 8 containers,
  54.7 GB compressed → 151.2 GB decoded, 0 mismatches (`assets oodle --every 1`).
- **Legacy pak path:** `PhoenixGameData.sqlite` (16.7 MB, Oodle) re-extracted by repak through the
  built-in decoder is identical to the cached DLL-extracted copy.
- Since every decoded byte is identical, every chunk, package and cached world blob decodes
  identically; no cache format changed (`FORMAT_VERSION` untouched). `assets skelverify m1`
  gives the same 9,395 pass / 2 fail (`skeleton_bones`, the known bone-scale convention class)
  as the DLL build.
- **Windows release client** (static CRT, built-in Oodle, launched windowed through `gpu.lock`):
  `openhl level --world` streamed the courtyard from the install: 8,277 meshes, 0 failed,
  128,452 instances, screenshot taken. `openhl doctor` reports `oodle: built-in pure-Rust decoder`.
- **Speed:** single thread, the pure-Rust decoder does ~200–260 MB/s of output vs the DLL's
  ~950–1,020 MB/s (about 4× slower); with rayon over all cores it decoded the whole install in
  87 s (DLL included in that time). Decoding only happens on cache misses on background threads,
  but a cold first launch's world materialisation pays it. Tracked as a perf item for the render /
  streaming owner; options: profile & optimise the vendored decoder (it is a straight port with
  bounds checks on every pointer access), or keep `OPENHL_OODLE` as a Windows speed-up.
- **Static CRT:** `dumpbin /dependents` on `openhl.exe` and `openhl-server.exe` shows no
  `VCRUNTIME140`, `MSVCP140` or `api-ms-win-crt-*` imports; everything left is a Windows system DLL.

**Removed:** the HTTPS download (`ureq`, `webpki-roots`), the `%LOCALAPPDATA%\OpenHL\oodle\` fetch
and the network dependency of first run. The previously downloaded DLL is left where it is (owner
cleanup); `assets oodle` uses it as its reference when present.

## hlconv exports → native decoders (2026-10-02)

**Symptom:** `openhl play --world --connect ... --bot ...` without `--character` drew an orange
capsule. The default player was `--mesh <home>\scratch\m1\mesh_SK_Biped_M.glb` (an hlconv export).
Remote players and `--character` used the M4 avatar catalog, but that catalog was *also* an hlconv
export (`hlconv avatar` → `<cache>\avatar`). The broom, wand, mounts and creatures were gated on
`scratch\` exports, and the anim sets' clip dirs on `${LOCALAPPDATA}`. A fresh player install (or
any `OPENHL_HOME` without `scratch\`) had none of it.

**Now:**
- **Catalog:** `hlassets::export::avatar` (a port of AvatarExport.cs) builds `<rt>\avatar\catalog.json`
  + `index.json` from the install on first launch (1.6–4.7 s). `openhl assets avatar --compare
  <hlconv catalog.json>` reports **0 differences** against the owner's hlconv export (562 presets,
  585 pieces, 465 gear ids, 255 dyes, same order, so saved characters and server-persisted ids are
  unchanged). Every gear appearance is available (hlconv exported only a starter set).
  `VectorOverrides` maps decode through a new property-reader hint (`props::MAP_VALUE_STRUCTS`).
- **Assets on demand** (`client::skel_native`): a native dir in the runtime cache (`<rt>\avatar\assets`,
  `<rt>\props`) decodes each skeletal mesh by its package, then writes its material JSONs and their
  parameter textures next to it (`skelcache::write_materials` / `write_texture`). hlmaterial picks the
  new files up (`hlmaterial::note_files`). A missing `.ktx2` asked for through the source is exported
  on the spot (the avatar shader's preset textures).
- **Default player:** HL's default student (`Appearance::default`, the same look the server gives a
  player without a saved one, or the look the server replicates for our body). Remote characters
  without a look are default students too. `--mesh` is now a dev override only. The capsule is the
  last resort (no install readable), logged as an error.
- **Props:** broom (`SK_FlyingClassBroom_01`), wand (`SK_Wands_Wand01`, now with its real HL
  material), mounts (`SK_Hippogriff` / `SK_Graphorn` / `SK_Thestral`) and creatures (`assets/creatures.ron`
  now names packages, no `dir`) load as `props://<Mesh>.glb`. Anim sets use `${OPENHL_HOME}` (the
  per-user folder on every OS); their clips are decoded into the mirror and the folder never has to exist.
  `openhl voice` defaults to `SK_Biped_M` decoded the same way, and `openhl view` accepts a
  `/Game/...` package path.
- Cache format **v9** (new pools only; v8 tier files are carried over too, see `cache.rs`).

**Verified** with `OPENHL_HOME` = an empty folder (Windows, release build, server + one headless bot +
one windowed client): the catalog, the 11 anim sets, the avatar parts, the broom, wand and hippogriff all
came from the install. Player and remote bot are HL students (no capsule), and the props render
with their HL materials.
Screenshots: `%LOCALAPPDATA%\OpenHL\scratch\nativeprops\run4\shot_player.png`, `shot_remote.png`;
`run6\view_broom.png`, `view_wand.png`, `view_mount.png`.

**Cost:** a fresh `OPENHL_HOME` with `--world` re-materialises the world cache: about **20–45 GB per
cold run**. That is expected for a new player, but test homes must be cleaned up afterwards.

### Wand white on a cold cache (2026-10-02)

**Symptom:** the wand (and, by the same code path, any other `props://` prop) rendered pure white
in-game, no wood/handle colour or texture at all, on some runs but not others — `run5/view_wand.png`
(white) vs. `run6/view_wand.png` (correct dark wood + copper tip), both fresh `OPENHL_HOME`s, same
binary, taken six minutes apart.

**Not the decode.** `openhl assets mat` and the new `openhl assets propmat` (decodes one skeletal
mesh + its material JSONs/textures exactly like `skel_native`, headless) both show the wand's
material (`MI_Wands_Wand01_Var2 < MM_Wand`) resolves cleanly: real `Diffuse`/`Normal`/`MRO`/
`WandGlowTexture` parameters, all four textures decode without error, and `write_materials` writes
all 10 files (4 textures × ktx2+json, the MRO's `__orm` variant, the material json) with zero
failures every time.

**The race.** `write_atomic`d files only become visible to `hlmaterial::Library` once
`note_files`/`drain_noted` classifies them (`apply_materials` drains the queue once per `Update`
tick, before building). `apply_materials` used to build a `StandardMaterial` for a `GltfMaterialName`
the first time it saw one and cache the result **forever** in `Library::built`, keyed by material
name — win or lose. Comparing `run5`'s and `run6`'s logs: in `run5` the material built at t=0.1s
found `0 ktx2` known and logged `mapped: (nothing)` for all four texture parameters; in `run6` it
built at the same instant and found all three straight away (`hlmaterial: all textures assigned at
0.29 s`). Same code, same decode, different outcome — a genuine scheduling race between the mesh's
`Scene` finishing spawn (unblocked by the very call that writes the texture files) and this
resource's own classification of the files it was just told about, not a decode or write bug.
Once a material built with nothing mapped, it was cached that way for the rest of the process —
nothing ever rebuilt it.

**Fix** (`crates/client/src/hlmaterial.rs`): `Library::material_ready(name)` checks that a
material's JSON is known *and* every texture parameter it lists is itself known
(`Library::has_tex`). `apply_materials` now defers a not-yet-cached material until it's ready,
retrying every frame, instead of building-and-caching it bald; `Library::pending_since` +
`READY_GRACE_S` (5 s, well past the ~0.3 s a prop's on-demand export actually takes) still give a
material with no texture **at all** `build_material`'s original one-time neutral-fallback instead of
deferring forever. `referenced_textures` fallbacks (decals, master-default samples) are unaffected —
those already retry through `tex_or_export`/`Deferred`.

**The real cause of the owner's white wand (2026-10-03).** The deferral above did not fix it:
the owner's own cache (`cache\20773316\rt_v9\props`) held `MI_Wands_Wand01_Var2.json` (written by
an older build) with **none of its four textures**, and `write_materials` treated "JSON exists" as
"material done", so the textures were never exported and nothing was bound, on every launch. It
now repairs such a material (`skelcache::repair_textures`: exports any listed parameter texture
missing from the dir). Any prop/creature material left JSON-only by an older build is healed the
next time its mesh is loaded. Reproduced and verified headlessly: `propmat` on a dir seeded with
the owner's stale JSON writes the 9 missing texture files. `net/wand.rs` also logs a `wand probe`
(material name, hlmaterial applied, base colour, bound texture sizes) 4 s and 15 s after each wand
appears. NPCs carry no wand (`NoWand`); only the local and remote players do.

**Verified:** `openhl assets propmat <package> [outdir]` (new, headless, no window) reproduces the
decode+write side of any `props://` asset for inspection; the live race itself needs the viewer
(`openhl view /Game/...`) over a few fresh `OPENHL_HOME` runs, since it doesn't reproduce every time.

## Bink video: cross-platform plan

- Today: `binkhelper.exe` (UE 5.8 Shipping, Win64) is run only by `hlconv video` on a developer
  machine. The client plays the resulting KTX2 flipbooks (`<cache>/movies/Atlas/...`) and otherwise
  keeps HL's poster still; a missing helper or flipbook is never an error (`objects/video.rs`).
- Players never have the helper, so for players portraits are static on every OS. That is the
  graceful floor and stays the default.
- Options, in order of preference:
  1. **Ship binkhelper with the Windows client** (EULA reasoning in docs/research/bink-helper.md)
     and convert Atlas movies on first use into the cache. Windows only; Linux/macOS keep posters.
     A Linux build of the helper is possible from UE's Linux toolchain if Epic's Bink plugin ships
     Linux libs (to check; UE does support Bink on Linux).
  2. A pure-Rust Bink 2 decoder: large (no public spec; reverse-engineering effort) and the RAD
     licence position for a non-UE decoder is unclear. Not planned.
- Cutscene FMVs are out of scope (no player-facing use yet).

## Static linking

- `+crt-static` on `x86_64-pc-windows-msvc` (`.cargo/config.toml`): removes `VCRUNTIME140.dll`, the
  only non-system DLL the release exe imported. All C/C++ deps are built by `cc`, which picks `/MT`
  from the target feature, so there is no CRT mix.
- Native code is already static: ACL bridge, SQLite, zstd, ring.
- Linux: glibc stays dynamic (normal for games; target an old-glibc build host or the Steam
  Runtime container for wide compatibility); libasound/libudev are dynamic (see table).

## Cross-compilation

`rustup target add x86_64-unknown-linux-gnu` (per-user, free) was added.

- `cargo check --target x86_64-unknown-linux-gnu -p oodle_loader -p shared --features shared/worldcol`
  **passes** (pure-Rust Oodle, the new paths module, movement / world collision).
- `-p hlassets`, `-p client`, `-p server` **cannot be checked from this PC**: their build scripts
  compile C/C++ for the target (zstd-sys, libsqlite3-sys, ring, the ACL bridge) and need a Linux C
  toolchain (`x86_64-linux-gnu-gcc` not found); `alsa-sys` / `libudev-sys` additionally need
  `pkg-config` and the target's `libasound2-dev` / `libudev-dev`. No cross toolchain is installed
  (no WSL, clang or zig). Free ways to close this, all needing an install the owner must approve:
  (1) WSL2 + Ubuntu (`apt install build-essential pkg-config libasound2-dev libudev-dev`), the
  most faithful; (2) `cargo-zigbuild` + a user-local Zig (C cross-compiles, but alsa/udev headers
  still need a Linux sysroot); (3) a Linux CI runner.
- macOS cannot be checked from Windows (needs the Apple SDK; build on a Mac or in CI).

### Linux server build (RC63, 2026-11-03): done with a user-local Zig

Toolchain, no admin and no reboot: Zig **0.17.0** (latest stable on ziglang.org; the zip's SHA-256
`b5663f69...c428` matches ziglang.org's `index.json`, and its minisign signature verifies against Zig's
published key `RWSGOq2NVecA2UPNdBUZykf1CCb147pkmdtYxgb3Ti+JO/wCYvhbAb/U`) unpacked in
`%LOCALAPPDATA%\Programs\zig\zig-x86_64-windows-0.17.0`; `cargo install cargo-zigbuild` (0.24.0);
`rustup target add aarch64-unknown-linux-gnu x86_64-unknown-linux-gnu`.

Build (Zig on `PATH`, through `cargo-guard.sh`):

    cargo zigbuild -p server --bin openhl-server --release --target aarch64-unknown-linux-gnu.2.34

The `.2.34` suffix sets the glibc floor (Amazon Linux 2023 ships glibc 2.34). Results:

| Target | Size | Dynamic deps | Highest glibc symbol |
|---|---:|---|---|
| `aarch64-unknown-linux-gnu.2.34` (Graviton) | ~103 MB, stripped PIE | `libc.so.6`, `libm.so.6` | `GLIBC_2.34` |
| `x86_64-unknown-linux-gnu.2.34` | ~114 MB, stripped PIE | `libc.so.6`, `libm.so.6`, `ld-linux-x86-64.so.2` | `GLIBC_2.34` |

- The only fix needed: Zig 0.17's clang rejects ACL 2.1's `X::template is_bound_to(...)` (no template
  argument list) by default; `crates/hlassets/build.rs` downgrades
  `missing-template-arg-list-after-template-kw` to a warning for non-MSVC compilers. zstd-sys,
  libsqlite3-sys and ring cross-compile unchanged.
- The server pulls no client-only system library: no ALSA, udev, Vulkan, X11 or Wayland in its NEEDED
  list. Bevy's render crates are compiled in (avian's debug plugin names them) but load nothing.
- Paths: the home is `OPENHL_HOME`, else `$XDG_DATA_HOME/OpenHL`; the install is `OPENHL_GAME_DIR`, else
  the Steam/Heroic probes; the store defaults to `<home>/server/openhl.db`. No Windows path literal is on a
  server code path (the ones left are tests and `--help` text).
- Console: with stdin at EOF (`/dev/null` under systemd) the console thread ends and the server keeps
  running (no spin, no exit); stop it with SIGTERM, which since RC63 takes the graceful path (save,
  backup, exit 130; ctrlc's `termination` feature).
- Not run here: the binary itself (no Linux machine). First-boot checks belong on the host.
- Upload set: HL's `.utoc` files must all be present (the provider indexes every container), but since
  RC63 a `.ucas` is opened on its first read (`OPENHL_LAZY_UCAS`), so a server box can leave out the
  containers it never reads; see `deploy/aws/hl-files.txt`.

## What remains, per OS

- **Windows:** nothing required at runtime beyond Windows 10+ and a DX12/Vulkan GPU. Open items:
  Oodle decode speed (above); Bink helper not shipped (posters only).
- **Linux server:** compiles (aarch64 and x86_64, above); not yet run on a Linux host.
- **Linux client (native build):** not yet compiled end to end (it also needs ALSA/udev headers, which
  Zig doesn't carry: a Linux sysroot, WSL2 or CI). Code paths are in place:
  data folder, Steam (native / flatpak / snap) and Heroic discovery, `gpu.lock` via flock, positional
  reads, Oodle. Runtime needs Vulkan, libasound.so.2, libudev.so.1 and an X11 or Wayland session
  (all standard on desktop distros). `client/src/voicechat/mod.rs` still keys its settings off
  `LOCALAPPDATA` (voice-chat agent's area; switch it to `shared::paths::openhl_path("voice.ron")`).
- **Linux, running the Windows build under Proton/Wine:** works as on Windows; HL's own Proton
  install is found through `OPENHL_GAME_DIR` or the picker (Wine's `C:` has no Steam registry for it).
- **macOS:** no native HL exists; players would point at a copied install or a CrossOver bottle
  (probed). Needs a Mac build + Metal validation; untested.

## Decisions for the owner

1. **Oodle licence.** `oozextract` (now vendored and patched) is labelled MIT but is a port of
   GPL-3.0-or-later `ooz`. Options:
   (a) accept it and distribute the client under GPL-3.0-compatible terms (publish source with the
   binary; every other dependency is GPL-3.0-compatible); (b) commission a clean-room decoder
   (weeks; the format is documented only by `ooz` itself); (c) revert to a user-supplied DLL
   (Windows only, breaks the owner rule on Linux/macOS). Recommended: (a). The default is easy to
   flip in `crates/oodle_shim`.
   **DECIDED 2026-10-08 (owner): (a).** GPL-3.0-or-later effective terms for `oozextract` and the
   client binary are accepted. The combined client is distributed under AGPL-3.0-or-later
   (compatible). Recorded in THIRD_PARTY.md, `vendor/oozextract/LICENSE` and the bundles' NOTICE.
2. **Bink on players' machines**: ship `binkhelper.exe` with the Windows client (option 1), or keep
   posters only.
3. ~~hlconv exports still read by the client~~: done 2026-10-02 (§hlconv exports).
4. **Linux build host**: approve one of WSL2+Ubuntu / user-local Zig / a CI runner so the Linux
   client and server can actually be compiled and tested. **Server: done 2026-11-03 with a
   user-local Zig** (§Linux server build). The client still needs one of the three.
5. **Oodle speed**: accept ~4× slower cold decode, or schedule optimisation of the vendored decoder.
6. Cleanup (owner): the old downloaded `%LOCALAPPDATA%\OpenHL\oodle\oo2core_9_win64.dll` is no
   longer used at runtime (only as the `assets oodle` reference).
