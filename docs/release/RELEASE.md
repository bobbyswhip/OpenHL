# Releasing OpenHL

Release cut: docs/research/upgrade-checklist.md §"Release cut" (target ~2026-10-13). This file covers
T01 (bundles), F06 (cold first run), T05 (cache upgrade/repair), T02 (portrait sidecar) and the
crash-hardening and log side of P08/P10.

Rules that shape everything here (owner): the client is self-contained (no user-installed
dependencies, no hosted downloads, cross-platform code); no Hogwarts Legacy content is ever
shipped, because everything is read from the player's own install at runtime; and the
Unreal-built `binkhelper` is the one authorised extra binary.

## Build the bundles

Before every cut, run `cargo audit` in the repo root (install once: `cargo install cargo-audit --locked`). Fix or note every vulnerability it lists before publishing; see SECURITY-HANDOFF-2026-11-17.md.

From the repo root, on the Windows build PC:

```powershell
powershell -ExecutionPolicy Bypass -File tools\release\build-release.ps1            # build + package
powershell -ExecutionPolicy Bypass -File tools\release\build-release.ps1 -SkipBuild # package the current exes
```

What the script does (`tools/release/build-release.ps1`):

1. **Source id.** It SHA-256s every file under `crates/`, `vendor/`, `assets/` and `tools/release/`,
   plus `Cargo.toml`, `Cargo.lock` and `.cargo/config.toml`. The build stamp is
   `<version>+<12 hex>`, where the version is `[workspace.package] version` in `Cargo.toml`.
2. **Build.** `cargo build --release --locked -p client -p server` in `target\agents` with 4 jobs at
   below-normal priority. It waits while `testqueue\QUIET.lock` exists. Windows builds link the C
   runtime statically (`.cargo/config.toml`), so the exes need no VC++ redistributable.
3. **Stage.** Output goes to `%LOCALAPPDATA%\OpenHL\scratch\release\<version>\{player,server}`. An
   existing `<version>` folder is renamed aside, never deleted.
4. **Guard.** The build fails if any game-type file (`.pak/.utoc/.ucas/.uasset/.bk2/.sqlite/.glb/.ktx2/.wem/.bnk/.ogg`)
   ended up in a bundle.
5. **Manifest.** `manifest.json` records the version, stamp, `PROTOCOL_ID`, the cache
   `FORMAT_VERSION`, the source hash, rustc/cargo versions, and every file's size and SHA-256. The
   script also writes `OpenHL-<v>-windows-x64-{player,server}.zip` and `SHA256SUMS.txt`.

**Snapshot rule (many agents editing).** The build is a snapshot of the tree at build start:
- The source hash and `build_start_utc` in the manifest are taken right before cargo runs.
- If any source file changes between build start and build end, cargo may have compiled a
  half-edited file. The script rebuilds once; if it happens again it stops and asks for a code
  freeze.
- Edits after the build ended don't matter.
- `-SkipBuild` packages whatever exes exist, so it gives no snapshot guarantee. The manifest says so,
  and it is never used for a release candidate. The coordinator calls a short code freeze for the RC
  build.

**Reproducibility.** The same source id and toolchain (`rustc`/`cargo` are in the manifest) with
`--locked` give the same dependency graph. The repo is not a git checkout, so the source hash
stands in for a commit id.

The exes are not bit-for-bit reproducible across machines. One reason is that
`env!("CARGO_MANIFEST_DIR")` dev fallbacks (anim sets, creature tables, music rules) and registry
panic paths embed the build PC's paths. These are only fallbacks: the bundle's `assets/` folder is
found first.

Removing the embedded paths would mean `--remap-path-prefix` in a separate target dir, which costs
a full rebuild and about 15 GB. C: had no room for that this week.

### Bundle contents

| player/ | |
|---|---|
| `openhl.exe` | the client: launcher, game, `prepare`, `report`, `--version` |
| `assets/` | OpenHL's own data (anim-set / creature / music-rule RON files, ~0.4 MB). No game content. |
| `tools/binkhelper/` | `binkhelper.exe` (Unreal-built Bink 2 decoder for moving portraits) + `msvcp140.dll`, `vcruntime140.dll`, `vcruntime140_1.dll` (Microsoft's redistributable VC++ runtime, app-local, from the Build Tools `VC\Redist` folder) + its README |
| `licenses/` | `THIRD_PARTY.md`, `NOTICE.txt` |
| `README.txt`, `make-report.cmd`, `send-report.cmd`, `openhl-build.txt` | player instructions, one-click bug report, send a written report (`openhl report <file>`), build stamp |

| server/ | |
|---|---|
| `openhl-server.exe` | headless server |
| `licenses/`, `README-SERVER.txt`, `start-server.cmd`, `openhl-build.txt` | |
| `plugins/<id>/` | First-party server plugins (`plugin.toml`, `plugin.wasm` built for `wasm32-wasip2`, `config.default.toml`): `openhl-schedules` and `openhl-pvp-rules`. The SDK sample `hello-world` is not shipped. The script also fails the build when `docs/properties` doesn't match `openhl-server props dump --check`. |

## Version stamping and mismatches

- `PROTOCOL_ID` (`crates/shared/src/net.rs`) is the wire-compatibility pin. Bump it on any
  incompatible protocol change; the bundle manifest records it.
- `shared::version` provides `VERSION` (compiled in) and `build_stamp()`, which reads
  `openhl-build.txt` next to the exe; a dev build without that file reports `dev`. The stamp is a
  runtime file on purpose: a compile-time env stamp would rebuild every crate that depends on
  `shared` whenever dev and release builds alternate in the shared target dir.
- `openhl --version` and `openhl-server --version` print `OpenHL 0.1.0 (build 0.1.0+…, protocol 0x…)`.
  The server also logs that line at startup.
- **Server list.** `/v1/health` now carries `protocol` and `version`. A server on another
  protocol is listed as **Wrong version**. Pressing Join shows the sentence from
  `shared::version::mismatch_message`, for example: "Version mismatch: this server runs OpenHL 0.2.0
  (protocol 0x…21), your client is OpenHL 0.1.0 (protocol 0x…20). Update your client to play here."
- **Joining.** `POST /v1/connect` carries the client's `protocol`, and a server on another
  protocol answers 409 with the same sentence instead of issuing a token that would time out
  silently.
- Both fields are `serde(default)`, so old clients and servers interoperate exactly as before:
  missing means unknown, and the check is skipped.
- Dev-auth direct joins (no HTTP) can still only time out. Their message now says "is the
  server running, and on the same OpenHL version as you, protocol 0x…?".

## Player install and first run (F06)

1. Unzip the player zip anywhere, then double-click `openhl.exe`. There is no installer, and
   nothing is written outside `%LOCALAPPDATA%\OpenHL` (`OPENHL_HOME` moves it).
2. **Finding the install** (`hlassets::locate`):
   - It tries the folder saved in `settings.ron`, then Steam (the registry's SteamPath plus
     every `libraryfolders.vdf` library), then Epic (the launcher's `.item` manifests; on
     Linux/macOS, Heroic/legendary).
   - If none is found, the folder screen asks for the folder.
   - A picked folder may be the install root, any folder inside it (`Phoenix`,
     `Phoenix\Content\Paks`, `Phoenix\Binaries\Win64`) or above it (`steamapps\common`, a
     library root). `locate::resolve_root` finds the root, and the root is what gets saved.
   - A bad pick gets a plain sentence (`locate::explain_bad_dir`): the folder does not exist, is a
     file, or is not an HL folder. In the last case it names the marker it looked for and the
     store-still-updating case.
3. **Cache key.**
   - An auto-detected install is keyed by its Steam build id or Epic version.
   - A manually picked folder inside a Steam library now uses that library's appmanifest build id
     (the same cache auto-detection uses; before this it was a separate `manual` cache).
   - Any other manual folder is keyed by a fingerprint of its retail containers' names and sizes
     (`manual-<hex>`, `locate::manual_build_id`), so a game patch gets a fresh cache instead of
     stale data.
4. **Preparation.**
   - It checks disk space first: under 5 GB free on the cache drive it refuses with a sentence
     that names the drive and the fix (`release::low_disk_message`).
   - Then it opens the containers and builds the world index (the launcher's progress bar and
     stage line).
   - **Resume:** every cache writer is temp-file + rename, so an interrupted first run leaves no
     half-written file in use; the next launch redoes only the unfinished step. The index is one
     atomic file, and tiers, meshes and textures are produced on demand.
5. **Headless equivalent, for testing and support:**
   ```
   openhl prepare [--game-dir <dir>] [--verify | --repair] [--deep] [--no-world]
   ```
   It prints the version, the OpenHL folder, install/store/build, the cache path, free space,
   then "world ready in N s" (with a "still working" tick every 10 s). Exit code 1 means a
   failure, with the reason. For a cold run on a scratch profile, without touching the real
   cache or settings, set `OPENHL_HOME=<scratch>` and `OPENHL_SETTINGS=<scratch>\settings.ron`.

## Cache upgrade and repair (T05)

- **Upgrade (existing).** `rt_format.txt` stamps a cache dir with `hlassets::cache::FORMAT_VERSION`
  (14 since 2026-10-07; v14 regenerates meshes, materials and `worlds/` instead of carrying them). A stale stamp makes the runtime open a fresh `rt_v<N>` that hard-links the unchanged
  pools from the newest older dir (`cache::carry_over`, with per-pool minimum versions and
  vertex-colour masters re-exported). Old dirs are never modified. A new game build gets a new
  `<build>` folder.
- **Verify/repair (new, `hlassets::cachecheck`, `openhl prepare --verify|--repair`).** It walks the
  current rt dir and reports:
  - `*.part`/`*.tmp` leftovers (unfinished writes);
  - empty blobs;
  - glbs whose magic, version or declared length is wrong (truncated);
  - ktx2 files with a bad identifier or header;
  - with `--deep`, unparseable JSON.

  It also lists other `rt*` dirs as safe to delete while closed.
- **Repair** deletes partial files older than 10 minutes, so it never races a running writer. It
  moves damaged complete files to `<cache>\<build>\quarantine\<UTC time>\…`, a same-volume rename
  that keeps evidence for bug reports. Everything moved is regenerated on demand the next time it
  is needed.
- `--verify` exits 1 when it finds anything, so it can gate scripts.

## Cache size (owner: "no huge bloat")

Census of `cache73316` on 2026-10-06, with hard links counted once:

- **Before:** 1.15 TB, made up of every rt_v2..v13, rt_cold2/3 and a stale plain `rt\`.
- **Current version:** about 145 GB per cache version, of which 135 GB is KTX2.
  - Formats: BCn pass-through only. No RGBA or PNG bloat (0.3 GB) and no debug dumps.
  - 3,016 textures are 4096² with all 11 mips; the top mip is 75% of a texture's bytes.
  - 43 GB is the same texture stored again in `worlds\<dungeon>`, `props\` and `avatar\`.

What runs now (no format change, landed):

- **Auto-purge** (`hlassets::cache::purge_stale_in_background`, from `rt_dir`): once the current
  `rt_v<N>` is stamped (and `carry_over` has finished), a background thread removes:
  - older `rt_v<N>` (newer ones belong to a newer build and are kept);
  - stray `rt_*` dirs (test or cold-start copies);
  - leftover `rt_trash_*`;
  - everything in a stale plain `rt\` except `sfx\`.

  Each entry is renamed to `rt_trash_*` first, so a half-deleted dir is never used. An entry that is
  in use is skipped until the next launch. Nothing is purged when `OPENHL_RT_DIR` points outside
  the cache folder, and `OPENHL_CACHE_PURGE=0` turns purging off.
- **Shared texture pool** (`cache::shared_texture` / `dedupe_textures`): a texture written into a
  separate world, `props\` or `avatar\` that is byte-identical to its `world\materials` twin
  becomes a hard link. Every ktx2 writer does this, and an existing cache is deduped once
  (`dedupe_v1.txt` marker). First run on the owner's cache: 6,806 files linked, 24.3 GB freed.
- **Player controls:** `openhl prepare --purge` (purge plus dedupe, in the foreground) and
  `openhl prepare --clear-cache` (delete this build's whole cache; it is rebuilt from the install).
- **Dev-only folders.** `cache\<build>\{world,levels,avatar,music,look}` are hlconv / pre-export
  output used by `--cache` bots and tools. A player build never creates them. Tests and agents
  point `OPENHL_HOME` or `OPENHL_RT_DIR` at scratch folders and never write into the player's cache
  (for example, `cache/video-test` must not exist on a player PC).

### Cache v14 plan: stream textures from the install (owner direction, 2026-10-07)

Owner: "could we make the cache stream from the game files … for it to be lightweight this would be
ideal". Textures are 135 of the 145 GB, and they are HL's own BCn passed through. So v14 stops
caching base textures and reads their mips straight from the install's IoStore/pak chunks when
texstream wants them.

- **Measured first** (40 random 4096² world textures, `openhl assets tex`, one thread): decoding a
  whole texture from the install takes 19 ms warm and 22 ms cold (p90 23 / 26 ms, max 29 ms) for
  about 11 MB of BCn. That is the package parse plus Oodle for all 11–12 mips; a per-mip read from a
  precomputed locator skips the parse.
- **Per-mip install reads** (`decode::texture::{locate, read_mip}`, bench `openhl assets texstream`,
  same 40 textures, one thread, every mip byte-identical to a full decode):

  | Step | Mean | p90 | Max |
  |---|---|---|---|
  | locate | 0.07 ms | | 0.43 ms |
  | 4096² top mip (8 MiB, about 1.4 GB/s Oodle) | 5.7 ms | 7.3 ms | 7.9 ms |
  | Every other mip | 10.4 ms | 12.8 ms | |
  | Tail ≤ 64 px | 0 | | |

  280 of 520 mips are inline in the export, which is why the tail costs nothing.
- **Render lead v18's decisions:**
  - Install reads run on a dedicated 3-thread, below-normal priority pool ordered by texstream
    demand (`OPENHL_TEX_THREADS`). v18 owns it; it is not the Bevy IO or AsyncCompute pool.
  - At most threads × 2 reads in flight.
  - Inline tails are parsed lazily.
  - The switch is `OPENHL_TEX_INSTALL=0` (ktx2 files).
- **1. Texture locator instead of texture files.**
  - The world exporter stops writing `<tex>.ktx2` for pass-through textures. It writes the sidecar
    `<tex>.json` with a `"stream"` block: format, sRGB, full size, and per mip
    (w, h, chunk id + offset + length | package range | inline bytes for the tiny tail mips).
  - The locator is valid for the build id (the cache folder is per build). The client checks each
    chunk's length on read; on a mismatch it re-locates once.
  - New hlassets API: `texture::locate(provider, package) -> TexLayout` and
    `texture::read_levels(provider, &TexLayout, from, to) -> Vec<Vec<u8>>`, using
    `Provider::read_chunk_range`, which decompresses only the Oodle blocks that range covers.
- **2. texstream (owned by render lead v18; interface agreed before code).**
  - `request(path)` is unchanged for hlmaterial. When `<tex>.ktx2` is absent and the sidecar has
    `"stream"`, the texture's source is the install.
  - The header comes from the layout, with no file read.
  - Chain loads read levels `k..n` from the provider on the async compute pool, with at most N
    install reads in flight.
  - The mip tail (≤ 64 px) comes from inline bytes in the sidecar, so first paint costs no Oodle.
  - The v14 safety rules carry over: retry after a timeout, the real level recorded on fallback,
    and nothing loaded while the reads are busy.
- **3. Variants.**
  - `__orm` (13.6 GB) is a lossless per-block BC1 endpoint rewrite of the base, so it is computed
    per mip at load and not cached.
  - `__alpha`, `__height`, `__ao`, `__season`, imposter bakes and RGBA fallbacks (about 3.5 GB) stay
    cached, as zstd ktx2.
- **4. Meshes, materials, indices** (about 10 GB) stay cached. They fill lazily as now, with
  mikktspace tangents in the glbs.
  - New: an LRU size cap as a property (default 15 GB, replacing `OPENHL_RT_CACHE_GB`'s 60) that
    evicts meshes and variants.
- **5. Music and SFX** are unchanged.
- **Expected:** cache ≤ 15 GB (from 145).
- **Measured, cold convert** of the same 14 regions on a scratch home (`OPENHL_CACHE_V14=1`): the
  v14 streaming format beats v13 on both size and time.

  | | v13 | v14 streaming |
  |---|---|---|
  | Size | 10.3 GB | 614 MB (17× smaller) |
  | Conversion time | 25 s | 23 s |

  - Textures 374 MB: 2,433 base stubs 7 MB, 672 `__orm`/`__ao` stubs 1.5 MB. The re-encoded
    variants stay as full files: `__season` 205, `__imposter` 52, `__height` 40, terrain layers 52
    and `__alpha` 17 MB.
  - Meshes 171 MB.
  - The two tier failures are the same as v13's (a Bink media texture and the height variants of BC1
    masks).
  - Scaled to the whole world (145 GB at v13), that projects to about 9 GB.
- **Still to measure (windowed, render lead v19):** transit reveal, flight, close-up quality and
  texpool fetch latency/CPU, on a test pair with `FORMAT_VERSION` 14.
- **Measure:**
  - total cache size after a fresh install plus a tour;
  - texture fetch latency and CPU during flight and transit (stats line: fetch count, MiB, ms);
  - first-load and transit reveal times against the current cache;
  - close-up quality, with no blur on arrival.
- If direct reads make transit or flight measurably worse, report it rather than falling back to a
  big cache.
- The previous v14 plan below (zstd + external top mips) is superseded for base textures. zstd stays
  for the cached variants.

Cache v14, previous plan (superseded for base textures by the plan above):

- **zstd per KTX2 level** (`ktx2::write_ext`, supercompression scheme 2, level 3) on every
  texture export. On HL's BCn it measured 2.0x at about 200 MB/s to encode and more than 650 MB/s
  to decode (Python binding).
- **External top mips** (`ExportOpts::max_dim`, world textures only):
  - Levels larger than `CACHE_MAX_DIM` are not written. The file's key/value data
    `OpenHL.externalTop = "<count> <package>"` names them.
  - texstream fetches them from the install (`texture::top_mips`) on the async compute pool. At
    most 2 run at once, each with a 4 s timeout.
  - A timeout is a strike (retry after 30 s; 3 strikes give up for the session). A hard error
    (missing package, size mismatch) gives up at once.
  - While a fetch can't start, nothing is loaded and the upgrade stays owed.
  - `OPENHL_TEX_EXTERNAL_TOP=0` never fetches. The stats line reports the fetch count, MiB and
    average ms.
- Characters and props keep every level (they load whole), with zstd only.
- **Tangents in the cache** (requested by render lead v18): `export::glb::write_lod` writes mikktspace
  TANGENT per primitive, computed the same way Bevy's `Mesh::generate_tangents` does. Each such
  primitive carries the `extras` flag `{"openhl_tangents":"mikk1"}`, and the client skips
  regenerating them (about 1.4 ms of the 2 ms per glb at load). The flag is per primitive, so mixed
  caches stay correct. Merged tier meshes (`export::merge`, `MERGE_VERSION` 6) compute the same
  tangents on the final merged geometry and carry the same flag. v14 drops `world/meshes` from the carry-over so every mesh regenerates once,
  together with the textures. The test `release::tests::exported_tangents_match_bevy` asserts the
  output is bit-identical to Bevy's.
- **Measured** on the same 14 regions, each on a scratch home: v13 10.3 GB, v14 4.86 GB (at max
  dim 2048), conversion 25 s → 29 s.
- **Target ≤ 30 GB per version.** max dim 2048 projects to about 40 GB; 1024 projects to about
  25 GB but fetches more from the install at close range. The rendering lead decides after the
  load-CPU measurement.

## Logs, crashes and reports (P08/P10 support)

- **Log file.** Windowed sessions (the launcher, `openhl play`) write the same log they print to
  `%LOCALAPPDATA%\OpenHL\logs\openhl-<UTC>.log` (newest 10 kept; `release::log_layer` through
  `LogPlugin::custom_layer`). Under `--features systrace` the systrace layer replaces it.
- **Crash file.** A panic anywhere writes `logs\crash-<UTC>.txt` (version, thread, args, message
  with location, backtrace; newest 20 kept) before the usual output. Release builds have no debug
  info, so the backtrace is mostly addresses, but the message and `file:line` are always there.
- **`openhl report`** (or `make-report.cmd`) writes `reports\openhl-report-<UTC>.txt`. It contains
  the version, OS, RAM, CPUs, the GPU, install/store/build, the cache dirs with their format
  stamps, free space, whether binkhelper was found, `settings.ron`, the newest 5 crash files and
  the tails of the 3 newest logs. Home-folder paths are cut to `~`, and account names, character
  names and server addresses become `<account>`, `<character>` and `<server>`. It never includes
  characters, sign-in tokens, keys, `voice.ron` or server DBs.
- **`openhl report <file>`** (or a file dropped on `send-report.cmd`) sends a report the player
  wrote to `POST /v1/reports` as kind `report`: summary = its first line, detail = the text (at
  most 48 KB, refused rather than cut), fingerprint = the text with whitespace collapsed (the same
  file twice is one row). `--attach-log` adds the newest log's tail and `hardware.ron`, scrubbed,
  as far as they fit. No dialog; the local hourly/daily caps and a 429 still apply.

### Crash classes and what the release carries

`docs/CRASH-LEDGER.md` does not exist in this repo (the ledger of that name belonged to the old
UE4SS mod). The classes come from checklist rows P08 and P10:

| Class | State in the release build |
|---|---|
| Bevy B0001 query access conflicts | fixed per pair; `*_systems_initialise` tests catch new ones at `cargo test` time |
| Inserts on despawned entities (streamed world/effects) | fixed per pair (try-insert patterns) |
| Missing resources on menu exit / Exit-to-Menu | fixed; `exit_to_menu_systems_initialise` test |
| Probe / bind-group layout mismatch | fixed (render/probes) |
| RAM exhaustion, frame-rate collapse, stalls | **safety watchdog** (`client::safety`): always on in every build; exits with code 4 when available RAM stays under 4 GB for 3 s. The FPS (code 5) and no-frame (code 6) guards run only in automated runs, so a slow PC isn't killed. The reason goes to the log first, so it lands in the log file and the report. |
| Long-session resource growth (P10) | broom decoder reopen and footstep slots fixed in tests; heap census logged by `perf` every 10 s; no hours-long soak yet |
| Monitor loss during shutdown (hang) | **open** |
| Panics in general | crash file + report (above) |

P08's acceptance ("one combined build") is what this bundle is: one stamped pair for every
lane to test against. It is not proven by any single earlier pair.

## Moving paintings (T02)

The client looks for `tools/binkhelper/binkhelper.exe` next to `openhl.exe` (`video_convert::find_helper`;
`OPENHL_BINKHELPER` overrides it), so the player bundle's layout is the release layout.

On first sight of a painting, a below-normal background thread converts each portrait atlas once.
It writes into `cache\<build>\movies\Atlas\<atlas>\`, working in `_tmp` and writing
`flipbook.json` last, so an interrupted conversion simply resumes. A failed atlas gets
`_failed.txt` and is retried after 6 h. Until an atlas is done, and whenever the helper is
missing, paintings show HL's poster stills.

The helper links the VC++ 2015-2022 runtime (`msvcp140`, `vcruntime140`, `vcruntime140_1`); the
script ships those app-local next to it. Windows' UCRT (`api-ms-win-crt-*`) is part of Windows
10 and 11.

The helper is Windows-only. Linux/macOS builds (T03, blocked) fall back to stills.

## Hosting a server

See `server/README-SERVER.txt`. In short:

- The host needs Hogwarts Legacy installed, because the server builds world collision, NPC
  schedules and the like from it (`OPENHL_GAME_DIR` if it is not auto-detected).
- Run `openhl-server.exe --bind 0.0.0.0 --port 5000` and open UDP and TCP 5000.
- A non-loopback bind runs in accounts mode with a self-signed certificate that clients pin;
  `--tls-cert/--tls-key` use a real one.
- The DB is `%LOCALAPPDATA%\OpenHL\server\openhl.db`, with nightly backups.
- Never use `--auth dev` on the internet.

## Linux / macOS (T03): post-release

Decision (release agent v2, 2026-10-07): no Linux or macOS build host exists, so 0.1.0 ships
Windows bundles only, and T03 is a **post-release item**. Nothing in the code blocks it; what is
missing is a machine that can compile and run the C/C++ parts and the platform audio/input
libraries.

Already cross-platform:
- Install discovery covers Steam (native, Proton, flatpak, snap), CrossOver and Heroic/legendary.
- Paths come from `shared::paths` / `hlassets::locate::openhl_home`, which give
  `~/.local/share/OpenHL` on Linux and `~/Library/Application Support/OpenHL` on macOS.
  `render/adapter.rs`'s `gpu_seen.txt` now uses `shared::paths::platform_home` too; before, it
  used `LOCALAPPDATA` or `~/.local/share` on every non-Windows OS.
- Oodle is pure Rust. SQLite, zstd, ring and the ACL bridge build from source with `cc`.
- Free space comes from `sysinfo`, and the log, crash and report code is std-only.
- `gpu.lock` uses std file locks.
- `cargo check --target x86_64-unknown-linux-gnu -p oodle_loader -p shared` passes.

What a Linux build needs (docs/design/portability.md has the full audit):
1. **A build host.** The owner must approve one of: WSL2 + Ubuntu (WSL is not installed on
   the build PC: `wsl -l` says so); a Linux CI runner; or `cargo-zigbuild` with a
   user-local Zig, which also needs a Linux sysroot for the alsa/udev headers. Packages:
   `build-essential pkg-config libasound2-dev libudev-dev`. Build on an old glibc (or in the
   Steam Runtime container) for wide compatibility.
2. **Runtime libraries on the player's PC:** a Vulkan driver, `libasound.so.2`,
   `libudev.so.1`, and an X11 or Wayland session. Every desktop distro has these, so the
   self-contained rule holds.
3. **`build-release.sh`**, a twin of the PowerShell script: the same source hash, snapshot rule,
   game-file guard, manifest and tar.gz output.
4. **Paintings stay stills:** binkhelper is Windows-only. A Linux helper needs Epic's Bink
   plugin libraries for Linux, which hasn't been checked.
5. **First acceptance:** a cold `openhl prepare` against a Proton install of HL, then a
   windowed session and a server smoke test.

What a macOS build needs:
1. A Mac or a macOS CI runner (the Apple SDK can't be used from Windows), plus Metal validation.
2. There is no native macOS Hogwarts Legacy, so players point OpenHL at a copied install or a
   CrossOver bottle (CrossOver is probed). This is untested.
3. Code signing and notarisation, or Gatekeeper blocks an unsigned app. That needs an Apple
   developer account, which is the owner's decision.

Running the Windows build under Proton or Wine should work as it does on Windows, with
`OPENHL_GAME_DIR` or the picker pointing at the install, but nobody has tested it.

## Handoff: release agent (2026-10-06)

- **Staged bundle:** `%LOCALAPPDATA%\OpenHL\scratch\release\0.1.0\`, stamp `0.1.0+a89d7cd41aa9`,
  protocol `0x…0022`, cache format 13. It includes server plugins `openhl-pvp-rules` and
  `openhl-schedules` and 306 documented properties.
  - Headless server smoke test (scratch home and DB): both plugins enabled, clean `/quit`.
  - Open with the plugin agent: the server writes plugin `config.toml`, `data\` and `.cache\` next
    to the exe, which fails in a read-only install folder. I asked for them to move to
    `OPENHL_HOME\server\plugins`.
  - Earlier stamps are kept beside it as `0.1.0.old-*`. Also kept: `0.1.0.BROKEN-mismatched-*`, a
    stale pair staged after a failed build. Never use it.
  It contains the player and server folders, both zips,
  `manifest.json` and `SHA256SUMS.txt`. `--version` works for both exes, and binkhelper runs from
  `tools\binkhelper` with its app-local VC++ DLLs.
- **Verified headless:**
  - A bad `--game-dir` gives the plain-sentence error and exit 1.
  - A cold `openhl prepare` on a scratch `OPENHL_HOME`, with the folder picked *inside* the install
    (`Phoenix\Content\Paks`), resolved to the root and used the Steam build id: index 1947 regions,
    ready in 6.1 s.
  - `openhl prepare --purge` on the owner's cache.
  - Unit tests pass: hlassets `cache` / `cachecheck` / `ktx2` / `locate` (12) and client
    `texstream` / `release` (7).
- **rel-1 results:**
  - PASS: the cold launcher run into the game (playable 155.5 s cold) and `openhl report`.
  - FAIL: the folder screen. The bug predates this work: the folder app had no ShotPlugin.
    It is fixed in `launcher/ui.rs` `run_folder_app`.
- **rel-2** (folder re-check, binkhelper moving portraits at the viaduct paintings) is with tester
  ab6aa00c2e0567b88. Act on its result.
- **rel-2 results:** PASS. The folder screen is fixed (exits in 7 s, no schedule warning). The
  bundled binkhelper converted 9 portrait atlases in about 111 s with no block and no leftover
  process, and all 9 `flipbook.json` files were written. Motion in stills is plausible but not
  proven by the shots.
- **Music: fixed (native port by af9774006e3a597d7, `hlassets::music`).**
  - `openhl prepare` has a music step, and the client builds the score in the background at first
    launch.
  - Headless cold `prepare` from the staged bundle (stamp `0.1.0+245484f92148`) on a fresh scratch
    home: world 7.4 s, music 14.2 s (1,094 media, 0 failed, 2.6 GB), exit 0.
  - `rel-3` (windowed first launch on a fresh music folder) PASSED:
    - The background build exported 1,094 media (0 failed, 2,728 MB) in 31 s.
    - The graph was written and the director started (main menu, then the overland exploration
      suite at t=65 s). No panic or crash file.
    - Frame times while exporting with the world also loading: p50 12-24 ms, p99 46-80 ms;
      afterwards p50 14-21 ms, p99 18-29 ms.
    - The "preparing" HUD screenshot was not captured.
  - What follows is the original note.
- **(Was) RELEASE BLOCKER: no music on a fresh install.** The music director needs
  `<cache>\<build>\music\music_graph.json` and the converted ogg files, which only the .NET
  `tools/hlconv music` writes. A player has no hlconv, so a fresh install logs
  `music: off - reading ...music_graph.json` and plays silent. The Rust building blocks exist
  (`hlassets::wwise` HIRC parser, `wwise::vorbis::to_ogg` used by the SFX cache); the port of
  `MusicExport.cs` / `MusicBank.cs` / `MusicNames.cs` (about 1,170 lines) is missing. Asked the
  coordinator for an owner and a decision (port natively, or ship without music).
- **Dev-tool dependency audit (2026-10-06):** music is the only cache a player can't produce. Every other
  folder the client or server reads is produced natively from the install: PhoenixGameData, daynight,
  look, movies, spellvfx_gpu, `rt` (world tiers, avatar, props, skel including `skel\scratch` for the
  creature clips, sfx, vo and dungeon worlds on demand). Top-level `world\`, `levels\`, `avatar\` and
  `vo\` are dev-only (hlconv output for `--cache` bots, `openhl level`, `OPENHL_AVATAR_DIR` and the old
  VO viewer).
- **Open:**
  1. v14 bump. Set `FORMAT_VERSION = 14` in `hlassets/src/cache.rs`, after build11 and in one
     test-only pair. Remove the `OPENHL_CACHE_V14` / `OPENHL_CACHE_MAX_DIM` measurement knobs in
     `export/texture.rs::cache_opts`. Put the zstd path into the raw ktx2 readers in
     `terrain/data.rs` and `water/data.rs`: replace their `read_ktx2` with
     `hlassets::export::ktx2::read_levels`, which they still need before the bump. Check that
     `world/stream.rs`'s survey only uses file sizes. Then stage the pair and ping render lead v16
     (a0df6a62b6d268bc4) for the warm-courtyard, flight and close-look measurements. Measure a full
     cold convert time and total size; the projection is about 40 GB at max dim 2048.
  2. texstream: the top-mip fetch still parks one AsyncCompute thread for up to 4 s, with at most 2
     at a time. A pure oneshot stage would remove that; it follows the render lead's measurement.
  3. Bit-for-bit reproducibility (`--remap-path-prefix` in a separate target dir) is not done.
  4. Linux/macOS bundles are blocked by T03.
- **Cargo rule:** always go through `testqueue\tools\cargo-guard.sh` (or
  `scratch\release\cargo-quiet.sh`). Both refuse while QUIET.lock exists.

## Handoff: release agent (2026-10-07, later)

- **Bundles.** `scratch\release\0.1.0` is the last good bundle: `0.1.0+a89d7cd41aa9`, protocol
  `0x…0022`, with 2 server plugins.
  - Restaging is blocked on a code freeze. The snapshot guard in `build-release.ps1` stopped twice
    because sources changed during the build.
  - Ask the coordinator for the freeze window (about 25 min). Then run `build-release.ps1` without
    `-SkipBuild`, then the server smoke test: scratch `OPENHL_HOME` and `--db`, `/plugins`, `/quit`,
    and diff the server folder before and after, which must show no change.
  - Folders set aside, kept and never used: `0.1.0.old-*`, `0.1.0.BROKEN-mismatched-*`,
    `0.1.0.incomplete-*`.
- **Cache v14 (install streaming).** Measured 17× smaller and slightly faster (see "Cache v14 plan").
  - Mine, landed: `hlassets::decode::texture::{locate, read_mip}`, `bulk::locate_payload`,
    `export::texture::{top_mips, stream_levels, Derive, cache_opts}` (`CACHE_MAX_DIM` = 64, stub
    export, `OPENHL_TEX_INSTALL`), `ktx2::{write_ext, kv_value, DERIVE_KEY}`, mikktspace tangents in
    `glb.rs` and `merge.rs` (`MERGE_VERSION` 6), the cache purge and dedupe, and the
    `openhl assets texstream` bench.
  - Render lead v19 (a9f39d81b606f9797) owns `texstream.rs` and `texpool.rs`. They are wiring
    `ExtTop.derive` → `stream_levels`.
  - **Next:**
    1. When v19 is ready, prepare the v14 test pair: set `cache::FORMAT_VERSION = 14`, remove
       `OPENHL_CACHE_V14` and `OPENHL_CACHE_MAX_DIM` in `export/texture.rs::cache_opts`, and drop
       `world/meshes` from `CARRY_LINK` in `cache.rs` so meshes regenerate with tangents.
    2. v19 measures transit, flight and close-up quality. Report the numbers to the coordinator, and
       flag any regression; never fall back to a big cache silently.
    3. Measure a full fresh-install plus tour cache size.
    4. Lower the `OPENHL_RT_CACHE_GB` default (60) once the real total is known.
- **Cargo:** always go through `testqueue\tools\cargo-guard.sh` or `scratch\release\cargo-quiet.sh`.
  Both refuse while `QUIET.lock` exists and fail on any error line or a missing "Finished" line.

## Release candidate (2026-10-07)

- **RC staged** at `%LOCALAPPDATA%\OpenHL\scratch\release\0.1.0`, built under a code freeze:
  - stamp `0.1.0+ffe079612f71`, protocol `0x…0022`, `build_start_utc` 2026-10-07T11:46:32Z;
  - it includes gameplay v7's M08 (idle dungeon unload), the G36 test, the M06 world-persistence
    policy, both server plugins and binkhelper;
  - `docs/properties` was regenerated (313 properties in 25 namespaces) before the final pass;
  - server smoke test PASSED: 2 plugins enabled, plugin state outside the bundle, clean
    shutdown, and the bundle folder unchanged by the run.
- **v14 test pair = the RC exes** with `OPENHL_CACHE_V14=1` on a scratch `OPENHL_HOME` (client and
  server). This avoids flipping `FORMAT_VERSION` in the shared tree. Warm home for the 14 sample
  regions: `scratch\release\m14s`. Render lead v19 measures transit, flight and close-up quality
  against render-84/86. The real bump (`FORMAT_VERSION` 14, knobs removed, carry list without
  meshes and textures) lands after that measurement passes.

## Handoff: release agent v2 (2026-10-07)

- **Landed (no format change):**
  - `hlassets::cache::pending_upgrade` and its test.
  - The launcher's one-time upgrade message: `PrepEvent::Upgrading`. The stage line reads
    "Updating your game-file cache for this OpenHL version (one time)", then "Re-preparing the
    castle and grounds for this OpenHL version, one time only (n/m areas)".
  - The `openhl prepare` line `cache upgrade : format N -> M`.
  - `render/adapter.rs` `gpu_seen.txt` now uses `shared::paths::platform_home`.
  - `cargo test -p hlassets cache::` and `cargo check -p client` both pass in release.
- **Docs:** `docs/release/README-PLAYER.md`, `README-SERVER.md` and `RELEASE-NOTES.md`.
  README-PLAYER's "Disk use" assumes format 14; fix it if the flip doesn't land. The release
  notes' feature list is marked to confirm against the final RC. The bundled
  `tools/release/README-SERVER.txt` now gives the plugin config path.
- **T03** is now a post-release item (section above). WSL is not installed on the build PC.
- **v14 flip:** the script is ready at `scratch\release\flip_v14.py`. Run it from the repo root
  only after render lead v19 passes render-91. It sets FORMAT_VERSION to 14, removes the two
  knobs, and stops carrying `world/meshes`, `world/materials` and `worlds/` from v13. It also
  adds the test `v14_does_not_carry_v13_textures_meshes_or_worlds`.
  - render-91 (tester): no panic; cache 8.4 GB after warm-up, T and F.
  - Warm T reveal is better in 5 of 8 jumps, worse in jumps 6, 7 and 8 (+8.4, +3.4, +4.8 s).
    Covered-worst is better in 7 of 8, and no post-reveal frame is over 50 ms.
  - Overland flight p99 is 75.6 ms (124.4 before).
- **Upgrade test home:** `scratch\release\up13` is a v13 cache made by the RC exe, seeded with
  fake v13 `world/materials`, `world/meshes` and `worlds/` files plus `sfx`. After the flip, run
  `openhl prepare` from the new build with `OPENHL_HOME` set to it. Expect the
  `cache upgrade : format 13 -> 14` line, `rt_v14` holding none of the `fake13` files except
  `world/objects`, and plain `rt\` purged down to `sfx\` (`prepare --purge` finishes it in the
  foreground).
- **Public export trial:** `scratch\export\trial-20261007T120859` has 1,416 files and 0 findings.
  An extra grep found no public IPs, wallet addresses or owner names. Redo it after the freeze.

## RC2 (2026-10-07): BLOCKED, not staged

- **Build.** The 09:12 freeze build compiled but stopped at the guard: `docs/properties` was
  stale (README, bodies, enemy). Nothing was staged, and FREEZE.lock was moved aside.
- **Blocker (gameplay v8): no collision on an upgraded cache.**
  - The v14 carry-over linked v13's tier files (`world/regions`) but not `world/meshes` or the
    key tables.
  - The tiers counted as materialised, every mesh was "unknown mesh key", and worldcol dropped
    the errors (`let _ = ensure_mesh`).
  - Result: 0 bodies on the server and the headless client, so players fell through the world.
  - The owner's real cache had exactly this `rt_v14` (1,508 tiers, 0 meshes). Its `rt_v13` was
    intact.
- **Fixes (release v2):**
  - v14 carries only `skel`, `index.json`, `encounters.json`, `vo` and `gathering.json`.
    Tiers, meshes, materials, `worlds/`, `world/objects`, `avatar` and `props` regenerate, and
    `carry_over` never links `world/regions` without both pools.
  - **Self-healing:** `cache::validate_rt` checks every current-format dir at `rt_dir`. It flags a
    wrong stamp, a missing stamp older than 10 min, tiers with no `meshes/_keys.json` or
    `materials/_keys.json`, or more than half of the meshes in 48 sampled tiers missing from the
    keys. A failing dir is renamed to `rt_v14.invalid-<unix time>` (`quarantine_rt`) and rebuilt
    clean, with the reason in the log. If the rename fails because the dir is in use, start-up
    fails with a plain sentence.
  - worldcol logs every failed `ensure_mesh`; nothing is dropped silently anymore.
  - **Purge safety:** older formats (`rt_v<N>` with N lower, stale plain `rt\`) are purged in the
    background only by a release bundle (`openhl-build.txt` next to the exe) or with
    `OPENHL_CACHE_PURGE=1`. Dev and agent builds never delete an older format.
    `openhl prepare --purge` still purges everything. Strays, trash and `.invalid-*` dirs are
    always purged.
  - Tests: `cache::purge_tests::{validate_rt_catches_tiers_without_mesh_keys,
    v14_does_not_carry_v13_textures_meshes_or_worlds}`.
- **RC gate** (`tools/release/rc-gate.sh <bundle> <new scratch dir> <old-format home>`), required
  for every RC from RC3 on. It runs a dedicated server plus a headless `--world` client on three
  homes: fresh, upgraded (a `cp -al` copy of `scratch\release\m13`), and broken (upgraded plus a
  current-stamp `rt_v14` holding carried tiers and no keys). Each must show server colliders > 0
  and "local player placed" with no "no ground". The broken case must also log "is unusable".
- **RC3 must include:**
  - plugins v2's chat → plugins fix, `.ohlp` packages and `plugin pack` (315 properties);
  - UI v3's chat `line_bundle` duplicate-TextShadow panic fix. Without it, the first chat line
    crashes the client once server chat works.
  - `docs/properties` regenerated just before the freeze.

## RC3 (2026-10-07): staged, gate PASS

- **Bundle:** `scratch\release\0.1.0` = `0.1.0+310215b429ef`, protocol `0x…0022`, cache format 14,
  build start 14:12:58Z, built under the coordinator's 09:57 freeze.
  - It includes plugins v2's chat → plugins fix, `.ohlp` and `plugin pack`; UI v3's chat
    TextShadow panic fix and launcher Rename (Rename needs an owner click check); and
    `docs/properties` at 315.
  - The first RC3 build, `0.1.0+8f773790bc8d`, is set aside as
    `0.1.0.SUPERSEDED-8f773790bc8d-validate-false-positive`. Never use it.
- **Freeze fix (render-94 false positive).** Before this fix, the client and a local server each
  overwrote `meshes/_keys.json` with only their own keys.
  - `validate_rt` now counts a mesh as broken only when it has no key AND no glb.
  - `RtWorld::save_keys` merges the on-disk table (`MeshKeys::absorb`) under a
    `_keys.json.lock` (create_new, waits 2 s, a lock older than 30 s is stale), then replaces the
    file atomically.
  - After the gate's two runs on one home, the fresh home's table held 5,720 keys and no lock was
    left behind.
- **Smoke test:** 2 plugins enabled, plugin state under the scratch home, `/plugins` and `/quit`
  clean, bundle file list unchanged. `--version` is right for both exes.
- **RC gate** (`gate-rc3`): fresh, fresh-again, upgraded-from-v13 and pre-broken-rt_v14 all PASS
  (server colliders 44,666, player placed, no "no ground"). The broken case was quarantined and
  rebuilt; fresh-again was not quarantined.
- **Public export:** `scratch\export\rc3-310215b429ef`, 1,428 files including `templates/`,
  0 scan findings. An extra grep found no owner name and no public IPs.
- **Still open:**
  - the owner's real cache holds a broken `rt_v14` (it self-quarantines on the next v14 open);
  - the `OPENHL_RT_CACHE_GB` default (60) should drop now that a full tour measures 8.4 GB;
  - exes are not bit-for-bit reproducible;
  - T03 is post-release;
  - the release notes' feature list needs confirming against the RC3 acceptance results.

## RC4 prep (2026-10-07)

- **Scope (coordinator):** RC3 is superseded before the owner gets it. RC4 adds:
  - rendering v20's night-sky fix (shader exposure, Milky Way constant, `OPENHL_NIGHT_SKY_GAIN`);
    no cache bump;
  - vendored `OPENHL_WGPU_PROF`, now opt-in;
  - gameplay v8's dungeon collision blockers (editor meshes and inverted sky spheres) and the
    per-world fall rescue;
  - UI v3's toast-overlap fix;
  - gameplay v9's Azkaban entry refusal and G42 re-sweep (waiting on v9, ac05d8cafd75bfc3c).
- **Render lane, test switches:** v19's audit plus v20's confirmation say every test-only switch
  defaults OFF. The product features that default ON each have an `=0` kill switch.
- **New gate case: `dungeon`** (`GATE_ONLY=dungeon` runs it alone).
  - On the fresh home, `/dungeon send Gatedungeon $GATE_DUNGEON` (default `Cairn_Dungeon_2`).
  - The server's per-client pos samples are checked from about 10 s after the send. To pass:
    - y stays within −10/+30 m of the first settled sample;
    - the player stays under 150 m from that sample;
    - there are no `fall guard` or infirmary-respawn lines after the send;
    - the client logs `dungeon-net: now in Some(Dungeon`;
    - the client never logs "no ground".
  - Validated on RC3, which lacks v8's fixes: **FAIL**, as expected. The player bounced between
    y −22 and +2 under repeated fall-guard rescues and was sent back to the overland, so the case
    catches the reported bug.
- **Harness fix:** `wait_for` returned 1 whenever its match came after the first wait (the until
  loop's status was the failed `[ -ge ]` test). That silently skipped feeder steps. It now ends
  with `return 0`.
- **Pre-RC4 dungeon check** on a dev build of the tree (~18:20, `scratch\release\pregate4-bin`):
  - Cairn_Dungeon_8: PASS (settled at y 3.3, 0 rescues).
  - Cairn_Dungeon_2: **FAIL**. The server logs "arrivals land at (0,0,0)", so `arrival_spot` kept
    the origin, but the player falls through it every 20 s (9 fall-guard rescues in 60 s).
    "arrived" is also logged before "arrivals land".
  - Sent to gameplay v9 (G42 re-sweep) and main. The RC4 freeze waits for Cairn_2 to pass the
    gate on a tree build, plus v9's Azkaban and protocol/DB answer.
- **Cairn_Dungeon_2 resolved (gameplay v9).** The ~18:20 build predated the fix; the
  "arrivals land at (0,0,0)" line comes from the landing recorder, not from `arrival_spot`.
  - On the v9a pair (`scratch\gameplay\bin\v9a`, 18:39 UTC, bundled as
    `scratch\release\pregate4b-bin`), the dungeon gate passes: Cairn_2 lands at (−22.4, 2.7, 23.1),
    Cairn_5 and Cairn_13 at the origin, each steady for 60 s with 0 rescues. Cairn_8 passed earlier.
  - v9 also landed: Azkaban refused by the new property `dungeons.disabled` (default
    `["Azkaban_Dungeon"]`; `/dungeon send` bypasses it); the G42 re-sweep, where all 7 failing
    routes are OK; the no-door exit stand-in following the landing; and client prefetch dedupe.
  - No PROTOCOL_ID change and no DB migration. `docs/properties` is at 318.
- **RC4 is ready for a freeze.** Regenerate `docs/properties` right before it if any lane added
  properties.

## RC4 (2026-10-07): staged, gate PASS

- **Bundle:** `scratch\release\0.1.0` = `0.1.0+339f8e24ab72`, protocol `0x…0022`, cache format 14,
  build start 19:15:02Z, under the coordinator's RC4 freeze. `docs/properties` is at 319.
  - It includes: v20's night sky, the `paging_cut` VRAM lever and the opt-in `OPENHL_WGPU_PROF`;
    v8's dungeon collision and fall-rescue fixes; v9's Azkaban refusal (`dungeons.disabled`), the
    G42 arrival/exit fixes and prefetch dedupe; and UI v3's toast overlap.
  - **`enemy.client_proxies` defaults to false** (approved one-line change in `shared/src/enemy.rs`):
    v9's client creature proxies are experimental and opt-in, and RELEASE-NOTES says so.
  - A bundled `server.toml` was tried first and dropped. The server puts plugin state next to its
    config file, so it wrote `plugins/.cache` and the plugin `config.toml` files into the bundle,
    a regression of the read-only install fix. That build, `0.1.0+8c9b40f1f2df`, is set aside as
    `0.1.0.SUPERSEDED-8c9b40f1f2df-bundled-servertoml`. Never use it.
- **Smoke test:** PASS. 2 plugins enabled; `/prop get enemy.client_proxies` gave "= false (default)";
  bundle file list unchanged.
- **RC gate** (`gate-rc4`): fresh, fresh-again, dungeon (Cairn_Dungeon_2 lands at
  (−22.4, 2.7, 23.1), 42 samples, 0 rescues), upgraded and broken all PASS.
- **Public export:** `scratch\export\rc4-339f8e24ab72`, 1,429 files, 0 findings.
- **Next:** v20's owner-build gate on this bundle.

## RC4 not shipped; RC5 prep (2026-10-07)

- **render-99 FAIL:** RC4's central hall runs at about 60 ms steady (VRAM pressure and/or a CPU
  specialize regression), so RC4 doesn't go to the owner.
- **RC5 must carry:**
  - gameplay v9's dungeon fixes: the settled-landing exit, Pensieve_Tomb_2 sealed, and creatures
    inert only when proxies are on. No protocol change, no migration, 319 properties;
  - render v20's hall fix: avatar textures bypassing the 1024 cap on a fresh cache (r84), possibly
    the interior far-tier drop, and whatever the specialize-counter run finds.
- **The coordinator calls the freeze** once v20's r84 passes a fresh-home 6-minute hall run. The full
  gate then reruns on RC5.
- **Gate:** the dungeon case now loops over `GATE_DUNGEONS` (default
  `Cairn_Dungeon_2 Herbology_Forgotten_Dungeon`).
  - Pre-check on v9's v9d pair (`scratch\release\pregate5-bin`): both PASS. Cairn_2 is steady at
    (−22.4, 2.7, 23.1); Herbology is steady at (−7.6, 11.1, −17.1). Both had 0 rescues.
  - The gate checks arrival only; v9's rr1/rr3 cover the exits.
- **RC5 also carries** gameplay v9's render-104 prefetch-leak fix:
  - Shared refusal notices (`shared::net::travel_refusal`).
  - On a refusal, `transit.rs` drops the destination prefetch at once and purges warm tiers within
    60 m for 6 s. An unanswered prefetch is released after 15 s.
  - `direct.rs` `forget_dungeon` handles a refused dungeon door.
  - No protocol change and no migration. Pair: `gameplay\bin\v9e`.
  - The Floo path is covered by unit tests only, since bots have no Floo map. v9's headless
    dungeon check is pending QUIET.
  - **Update:** v9's headless refusal check now passes (`scratch\gameplay\v9\ref3`, rebuilt pair
    `gameplay\bin\v9e` 00:40 EDT), after one more fix. The client records the transit sequence
    when it sends a request, so another jump already running (such as a /tp) no longer counts as
    the request's own.
    - Refused as "already travelling" during a /tp: released after the 2 s grace.
    - Refused as "this way is sealed": released at once, with the in-flight tier work cancelled.

## RC5 (2026-10-08): staged, gate PASS

- **Bundle:** `scratch\release\0.1.0` = `0.1.0+74439186632b`, protocol `0x…0022`, cache format 14,
  build start 06:54:14Z, under the coordinator's RC5 freeze. 319 properties.
  - It includes everything in the coordinator's RC5 list: the r99 render fixes and the 60 s log
    rate-limit; v9's dungeon exits, the Pensieve seal and the refused-travel prefetch release; the
    night sky; the avatar cap; `paging_cut`; L4/L1; the interior far-drop; the adaptive shadow
    budget; and `enemy.client_proxies` = false.
  - RC4 is set aside as `0.1.0.RC4-339f8e24ab72-notshipped`.
- **Smoke test:** PASS. 2 plugins enabled. `enemy.client_proxies` = false and
  `dungeons.disabled` = [Azkaban_Dungeon, Pensieve_Tomb_2] (both defaults). Bundle unchanged.
- **RC gate** (`gate-rc5`): fresh, fresh-again, dungeon Cairn_Dungeon_2 (steady at −22.4, 2.7,
  23.1), dungeon Herbology_Forgotten_Dungeon (steady at −7.6, 11.1, −17.1), upgraded and broken
  all PASS. One `sleep: Permission denied` came from the harness's own feeder, a transient fork
  failure under memory pressure; that case still passed.
- **Public export:** `scratch\export\rc5-74439186632b`, 1,429 files, 0 findings.
- **RELEASE-NOTES** gained a known issue (coordinator): about 30% CPU slowdown after a long
  teleport or mass unload until restart (the Windows allocator), fix planned for RC6.
- **Next:** v22's owner-build gate.
- **game-19 (gameplay v9, windowed, on RC5 with a fresh home):** PASS.
  - The server refused a Floo from the central hall to the Clock Tower Courtyard ("not yet
    discovered"). The client released the prefetch at once (31 µs), and no courtyard regions
    loaded (render-104 had 37).
  - Frame p50 stayed 21–25 ms. Tier meshes held at 1,659 MiB and VRAM at about 4.86 GB.
  - The Floo path of the prefetch-leak fix is now covered by a windowed run, not only unit tests.
- **render-110 S1 timeout (coordinator asked):** a harness start-up race, not a client or
  cold-cache failure.
  - S1's `server.log` stayed at 0 bytes for the whole 29 s, and no `srv.db` was created. So the
    server process never started writing; on a working start, its first lines come within 0.1 s.
  - The harness started the client a fixed 4 s after launching the server, with no readiness
    check. The client then did exactly what it should: one 15 s netcode request, then the plain
    "couldn't connect … within 20 s" message.
  - The likely cause is the first launch of a freshly copied 114 MB exe (copied 03:22, run 03:37)
    being held at start-up (an AV scan, for example). That can't be proven from the files.
  - The retry S2 was effectively the real fresh-cache run, since S1's server never touched
    `rc5srv`. The server listened 3 s after start and the client connected in 0.5 s. The server
    placed the player after 16.6 s (collision around the spawn), the client 2.2 s later: 18.8 s
    from join.
  - The launcher path: a player joins a server that is already running. Accounts mode fails fast
    with a sentence if the HTTPS endpoint is down; dev mode times out with the "is the server
    running…" sentence.
  - Docs: README-PLAYER and README-SERVER now give the about-20 s first-join placement time and
    the "listening on udp" readiness line.
  - Harness advice: wait for `listening on udp` before starting the client (rc-gate already waits
    for it).
  - Post-release candidate: a client-side connect retry while the server is still starting.

## Licence checklist (owner/legal; doesn't block owner RCs) — 2026-10-08

Scanned with `tools/release/crate_licenses.py` over all 1,065 `Cargo.lock` packages. Every crate's
declared licence is permissive (MIT, Apache-2.0 incl. the LLVM exception, BSD, ISC, Zlib, Unicode,
BSL-1.0, MIT-0, Unlicense, CC0) or file-level MPL-2.0. **No GPL-2.0-only, AGPL-incompatible or
proprietary crate is compiled into the exes.** The tool lists the whole lock file, so it
over-includes optional and other-OS crates. Items to decide or confirm:

1. **oozextract (vendored, `vendor/oozextract`, MIT as published) is a Rust port of `ooz`
   (GPL-3.0-or-later).** It's compatible with our AGPL-3.0-or-later core (GPL-3.0 §13 allows
   combining with AGPL), but it means the client binary's effective licence terms include
   GPL-3.0-or-later. Recommended: keep it, and say so in THIRD_PARTY.md (it already does) and in
   the public README. It's already the open decision in docs/design/portability.md "Decisions" 1.
   Also, the vendored copy has **no licence file**; add the upstream MIT text plus a note on our
   modifications.
2. **binkhelper (`tools/binkhelper`, a separate exe in the player bundle).** It's built with Unreal
   Engine 5.8 and ships the Engine and Bink library as object code under the UE EULA.
   docs/research/bink-helper.md has the reasoning: object code only, not an Engine Tool, a free
   project. It's a separate program that the client launches, never links to, so it is "mere
   aggregation" next to the AGPL client.
   **Its own sources carry no licence header or SPDX tag**, and the repo-wide LICENSE is AGPL. AGPL
   source can't be distributed combined with proprietary UE object code, so binkhelper's own source
   needs its own licence: MIT, or "UE EULA, Licensee Content".
   Owner decision, with a legal look at EULA §3(a) and §5 royalties staying moot.
   The app-local `msvcp140` and `vcruntime140*.dll` next to it are under the VS redistribution terms
   (listed in NOTICE.txt).
3. **steamworks / steamworks-sys** (Valve's proprietary SDK) appear in `Cargo.lock` only as an
   optional `lightyear_steam` dependency. They are **not compiled** (no artefacts in the build, no
   `steam_api` import), and no Steam DLL ships. Nothing to do. Keep lightyear's `steam` feature off.
4. **Vendored crates:** bevy_camera, bevy_light, bevy_pbr, bevy_post_process, bevy_render and
   wgpu-core are MIT OR Apache-2.0, with upstream licence files kept, plus our patches.
   - Our modifications to them: confirm we license them under the same MIT OR Apache-2.0, which is
     simplest for upstreaming, rather than AGPL. Add a line to THIRD_PARTY.md saying so.
   - oozextract: see item 1.
5. **160 crates ship no licence file** (full list in Part 1 of `licenses/THIRD_PARTY-CRATES.txt`,
   tagged "no licence file in the crate"). Their declared SPDX licence applies; they're mostly
   Bevy/wasmtime/cranelift sub-crates whose workspace roots ship the text.
   - For MIT-family entries, legal may want the standard text appended once with the copyright
     holder from the crate's authors.
   - 6 have no local sources (other-OS only, not compiled on Windows): enum-as-inner, memfd,
     redox_users, rustix-linux-procfs, sysctl, xattr.
   - repak (git dep) declares no licence in its Cargo.toml but ships LICENSE-APACHE and
     LICENSE-MIT; it's fine.
6. **Mozilla Public License 2.0** crates are file-level copyleft: fine as unmodified dependencies.
   If we ever patch one, the patched files must stay MPL and their source must be offered.
7. **Before the public source release:** generate THIRD_PARTY-CRATES from the exact build graph
   (`cargo metadata` with the release features) instead of the whole lock, to drop
   optional/other-OS noise.

- **Owner decisions (2026-10-08), applied for RC6:**
  1. binkhelper's own source is **MIT**. Added `tools/binkhelper/LICENSE` with a scope note: the
     built exe links Unreal Engine code under Epic's EULA, and it's a separate program not linked
     into the client. Added SPDX MIT headers to its 4 C++/C# sources. The bundle ships it as
     `tools/binkhelper/LICENSE.txt`, and NOTICE says so.
  2. oozextract: **GPL-3.0-or-later effective terms accepted.** Added `vendor/oozextract/LICENSE`
     (upstream MIT plus the provenance note). Recorded in portability.md decision 1, THIRD_PARTY.md
     and NOTICE. NOTICE now has a "Licence of OpenHL itself" section: the client and server are
     AGPL-3.0-or-later, plugins via LICENSE-PLUGINS, and the oozextract terms are compatible.
  3. Our patches to the vendored Bevy/wgpu crates are **MIT OR Apache-2.0** (THIRD_PARTY.md, NOTICE).
  - Checklist items 1, 2 and 4 are resolved. Items 5–7 (crates with no licence file, the MPL note,
    and generating notices from the exact build graph) stay open for before the public release.

## RC6 (2026-10-08): staged, gate PASS

- **Bundle:** `scratch\release\0.1.0` = `0.1.0+3955060a71cd`, protocol `0x…0022`, cache format 14,
  build start 10:10:56Z, under the coordinator's RC6 freeze. 319 properties.
  - It includes render v23's r101: the mimalloc global allocator (static, no new DLL imports), the
    texture pool returning to its floor after a paging cut, and 4 MiB GPU allocator blocks.
  - Also everything in the tree since RC5.
  - The crate licence notices: `licenses/THIRD_PARTY-CRATES.txt` in both bundles; 1,065 packages,
    159 without a licence file.
  - The owner's licence decisions: binkhelper is MIT (with `tools/binkhelper/LICENSE.txt` in the
    bundle), the oozextract GPL-3.0+ terms are accepted, and the vendored patches are
    MIT OR Apache-2.0.
  - The RC6 RELEASE-NOTES: mimalloc, the slowdown issue fixed, texture recovery fixed.
  - RC5 is set aside as `0.1.0.RC5-74439186632b`.
- **Smoke test:** PASS. 2 plugins enabled; `enemy.client_proxies` = false;
  `dungeons.disabled` = [Azkaban_Dungeon, Pensieve_Tomb_2]; bundle unchanged.
- **RC gate** (`gate-rc6`): fresh, fresh-again, dungeon Cairn_Dungeon_2, dungeon
  Herbology_Forgotten_Dungeon, upgraded and broken all PASS. Both dungeons were steady with 0
  rescues.
- **Public export:** `scratch\export\rc6-3955060a71cd`, 1,432 files, 0 findings.
- **Next:** v23's owner-build gate.

## RC7 queue (2026-10-08)

- **Gameplay v9 (standing down; its handoff is in upgrade-checklist.md):** sealed dungeon
  entrances are hidden on clients.
  - `dungeons.disabled` is now replicated (`shared::net::dungeon_tuning`; same key and default), so
    clients drop the violet beacon and the map icon for sealed entrances and update live.
  - No protocol change and no migration. 319 properties (scope changed to replicated). Server tests
    (161) and a new client test pass. Pair: `gameplay\bin\v9f`.
  - **RC7 check:** the scope change alters `docs/properties`, so regenerate it before the freeze.
    Mixed-version check: an RC6 client against an RC7 server must ignore the unknown replicated key.
  - **Expected mixed-version result (v9):** an RC6 client's `props::apply_remote` skips the unknown
    key and logs one `WARN properties from the server: unknown property dungeons.disabled` per
    sync, then applies the rest normally. That client still shows beacons for sealed entrances, and
    the server still refuses entry. The RC7 check passes if exactly that warning appears and
    nothing fails.

## RC6 owner-build gate (render-113, tester v19): PASS

- All parts passed on `0.1.0+3955060a71cd`: S, W, H, G5, B, F, T and SKY. The exe hashes match the
  manifest.
- Hall p50 is 15.5–20.6 ms through the night. The courtyard after /tp has p50 15.5–17.6 ms, with the
  reveal at 11.6 s.
- **Flag (not blocking):** on the T keenbridge jump the texture pool dipped to 767 MiB during the
  reveal, then recovered to 1406 MiB. That is below the 1000 MiB floor seen in render-112, but the
  paging protection is meant to cut under pressure and it recovered, which is the RC6 fix working.
  The render lead decides whether it needs a follow-up.
- Report: `testqueue\results\render-113.md`.
- **Render lead v23's verdict: GO for `0.1.0+3955060a71cd`.**
  - Hall p50 15.5–18.2 ms by day and night; courtyard after /tp 15.5–17.6 ms with the reveal at
    11.6 s.
  - B 17–18 ms; F comparable to RC5; T reveals 19.9 / 12.7 / 15.6 / 11.2 s.
  - The texture pool never fell below 1000 MiB in H. Heap probe flat. No holes, no crash.
  - The keenbridge dip to 767 MiB is during T only, and it recovered.
- **RC7 items (release v2, coordinator 2026-10-08):**
  1. **Cache size cap default is 20 GB (was 60):** `cache::DEFAULT_CAP_GB` and `cache::cap_bytes()`;
     `OPENHL_RT_CACHE_GB` still overrides (values ≤ 0 are ignored). `RtWorld::open` logs any
     eviction. Tests: `size_cap_evicts_least_recently_used_meshes_only` checks:
     - the oldest-accessed glbs go first and the newest stay;
     - sidecars and textures are never evicted;
     - a cap below the non-evictable size leaves the cache alone.
     `default_cap_is_20_gb_and_env_overrides` covers the default. README-PLAYER documents the cap.
     Note: Windows may not update last-access times, so the order can fall back to file times;
     the evicted meshes are regenerated on demand either way.
  2. **Licence notices from the exact build graph:**
     - `build-release.ps1` now runs `cargo tree --locked --offline -p client -p server -e normal
       --target x86_64-pc-windows-msvc` (resolved features), and `crate_licenses.py --tree` keeps
       only those crates: 610 third-party crates (was 1,065 from the whole lock). Steamworks,
       candle and other optional or other-OS crates drop out.
     - All 61 crates that ship no licence file now get the standard text of their declared
       licence: MIT with the crate's listed authors as holders, Apache-2.0 / the LLVM exception /
       MPL-2.0 from a copy another crate ships, and BSL-1.0, Zlib, MIT-0, CC0-1.0 and BSD-3-Clause
       inline.
     - repak's texts come from its git workspace root. ww2ogg's BSD holder line names the port
       and points to the original ww2ogg's COPYING, for legal to confirm. 0 unresolved.
     - Licence census of the graph: everything is MIT, Apache, BSD, ISC, Zlib, Unicode,
       BSL, CC0, MIT-0, 0BSD or BlueOak alternatives, plus MPL-2.0 (8 crates).
  3. **Client connect retry:** `net::watch_connection` sends an unanswered connection request
     again up to 3 times within 60 s (`CONNECT_RETRIES`, `CONNECT_BUDGET_S`) before failing with
     "couldn't connect … within N s". It covers a server that is still starting. The launcher
     test string is updated, and README-PLAYER mentions it.
     - Verified headless (`scratch\release\retrytest`, flat world, a tree build): the client was
       started 25 s before its server. It logged "no answer … after 15 s (it may still be
       starting); trying again (1/3)", connected once the server listened, and was placed 0.3 s
       later. Exit 0.

## RC7 review notes (2026-10-08)

- **Trailer capture tooling is dev-only and off by default.** It's safe to ship in RC7. Reviewed:
  `client/src/cine.rs`; the `cine` and `waitwall` bot steps in `net/bot.rs`; and `play.rs`
  `capture_window` / `window_resolution`.
  - A camera path only starts from a `cine` bot step, which needs `--bot <script>`, a dev flag the
    launcher never passes. `OPENHL_CINE` is only read by that step. With no path, `drive` and
    `hide_ui` return at once. `on_frame` ignores screenshots that aren't cine frames.
  - Frames are written only when a path runs AND `OPENHL_CAPTURE_DIR` is set; the writer is opened
    in `start` and nowhere else. `OPENHL_CINE_EXIT` and `OPENHL_CINE_UI` are opt-in (`=1`).
  - `OPENHL_CAPTURE_DIR` also changes the window (unfocused, always-on-bottom, 1:1 scale); without
    it the window is the default.
  - `waitwall <unix secs>` is a bot step only, capped at 10 minutes.
- **Legal-glance list (before the public release):**
  - **repak 0.2.3** (git dependency, trumank/repak tag v0.2.3): its Cargo.toml declares no
    licence; the notices use the LICENSE-MIT and LICENSE-APACHE from its git workspace root.
    Confirm that the dual licence covers the `repak` crate.
  - **ww2ogg 0.1.0** (ww2ogg-rs, BSD-3-Clause, no licence file): a Rust port of hcs64's ww2ogg.
    The notice's copyright line names the port's contributors and points to the original
    project's COPYING for its holders. Confirm the original holders, and whether the original
    BSD notice must be reproduced verbatim.
  - Also from the checklist above: our standard-text MIT notices name the crate's Cargo.toml
    authors as holders (61 crates); legal may want spot checks.

## RC7 (2026-10-08): staged, gate PASS

- **Bundle:** `scratch\release\0.1.0` = `0.1.0+6cb79f5e61a0`, protocol `0x…0022`, cache format 14,
  build start 13:49:54Z, under the coordinator's RC7 freeze (released 09:51 local, as
  `FREEZE.lock.released-rc7-0951`). 319 properties; `docs/properties` was already current.
  - It includes the RC7 queue: sealed-entrance beacon hiding (`dungeons.disabled` replicated), the
    20 GB cache cap default, licence notices from the exact build graph (610 crates, 61 given
    standard texts, 0 unresolved), the connect retry, and the dev-only cine/capture tooling (off by
    default; see review notes above).
  - RC6 is set aside as `0.1.0.RC6-3955060a71cd`.
- **Smoke test** (`srvsmoke-rc7`): PASS. 2 plugins enabled; `enemy.client_proxies` = false;
  `dungeons.disabled` = [Azkaban_Dungeon, Pensieve_Tomb_2] with scope Replicated; bundle unchanged.
- **RC gate** (`gate-rc7b`, old-format home `scratch\release\m13`): all 6 cases PASS (fresh,
  fresh-again, Cairn_Dungeon_2, Herbology_Forgotten_Dungeon, upgraded, and broken, which was
  quarantined and rebuilt).
  - The first run, `gate-rc7.INVALID-wrong-oldhome-up13`, is not a result. It used `up13` as the old
    home, and `up13` has no `rt/world/regions`, so the broken fixture was never built and that case
    "failed". **The old-format home for rc-gate is always `m13`**, never `up13` (the v13→v14
    upgrade-message home).
- **Public export:** `scratch\export\rc7-6cb79f5e61a0`, 1,433 files, 0 findings.
- **Mixed-version check** (`scratch\release\mixed-rc6c-rc7s`, headless): PASS. An RC6 client
  (`0.1.0.RC6-3955060a71cd`) ran against the RC7 server.
  - The client logged exactly one `WARN properties from the server: unknown property
    dungeons.disabled` per sync: at join, and again after a live `/prop set dungeons.disabled`
    from the server console.
  - The client was placed after 23 s. The server refused Azkaban_Dungeon and Pensieve_Tomb_2
    ("this way is sealed", `refused (dungeons.disabled)`), and the client released each prefetch.
    Cairn_Dungeon_2, the control, was refused with "not in reach", which shows the ordinary path
    still runs.
  - No panic or error, and both processes exited 0. The client's other warnings (unhandled
    `WeatherState` and `FlooDiscovered` messages) are the usual headless noise; the RC7 gate's
    fresh client has the same.
- **Owner staging:** the coordinator decided RC7 is not staged for the owner on its own. The
  owner-build render gate runs on RC8.
- **Next:** RC8 after rendering v24 (remote player appearance, night sky, waterfalls, Incendio edges).

## RC8 (2026-10-08): staged, gate PASS, NOT SHIPPED

- **Bundle:** `scratch\release\0.1.0` = `0.1.0+6851b98a1fbf`, protocol `0x…0022`, cache format 14,
  build start 17:35:05Z, a clean snapshot under the coordinator's RC8 freeze (released as
  `FREEZE.lock.released-rc8-1343`). 321 properties, with `docs/properties` already current.
  - It adds render v24/v25 on top of RC7: the night black-out fix (`SkyState::sky_scale`), the
    night-sky lift, HL-style dungeon beacons (`dungeons.beacon_mode` = tracked+near and
    `dungeons.beacon_near_m` = 40, both replicated), the Incendio smoke mask, the waterfall
    proxy/whitewater and lake sky reflection, the hair TRT tint, and bots honouring `--character`.
    render-116 passed on v25b.
  - RC7 is set aside as `0.1.0.RC7-6cb79f5e61a0`.
  - RELEASE-NOTES gained a "Graphics fixes (RC8)" section and the beacon line.
- **Smoke test** (`srvsmoke-rc8`): PASS. 2 plugins; `enemy.client_proxies` = false;
  `dungeons.disabled` and both beacon properties at their defaults and Replicated; bundle unchanged.
- **RC gate** (`gate-rc8`, old home `m13`): all 6 cases PASS. Broken was quarantined and rebuilt.
- **Public export:** `scratch\export\rc8-6851b98a1fbf`, 1,433 files, 0 findings.
- **NOT SHIPPED (coordinator, owner-build gate NO-GO):** the Great Hall at night is near-black,
  a regression from the `sky_scale` night fix. Rendering v25 has a fix in the tree; RC9 follows
  once it verifies. Never give `0.1.0+6851b98a1fbf` to the owner. When RC9 is built, set this
  bundle aside as `0.1.0.RC8-6851b98a1fbf-notshipped`.
- **RELEASE-NOTES:** the "Fixed: black nights" line in "Graphics fixes (RC8)" must be checked
  against RC9's hall-at-night result before publishing.

## RC9 (2026-10-08): staged, gate PASS, NOT SHIPPED

- **Bundle:** `scratch\release\0.1.0` = `0.1.0+29ba78056f93`, protocol `0x…0022`, cache format 14,
  build start 21:01:24Z, a clean snapshot under the coordinator's RC9 freeze (released as
  `FREEZE.lock.released-rc9-1711`). 321 properties.
  - It adds render v25g on top of RC8:
    - the D3 irradiance-fallback validation-crash fix (vendored bevy_pbr `irradiance_volume.rs` and
      bevy_render `fallback_image.rs` `openhl_d3_zero`, approved by main);
    - the probe sky and hemisphere floor fix (`HEMI_NIGHT_FLOOR`), so the hall at night matches RC6;
    - the night-sky lift now also cuts, so the Milky Way isn't blown out;
    - the LIGHTSHAFT soft beacon;
    - the dev-only `OPENHL_UPLOAD_MIB` knob.
  - RC8 is set aside as `0.1.0.RC8-6851b98a1fbf-notshipped`.
  - RELEASE-NOTES: the "Graphics fixes" section now covers the crash fix, night lighting indoors
    and out (which replaces "black nights"), the Milky Way, the soft beacon and `OPENHL_UPLOAD_MIB`
    (dev only).
- **Smoke test** (`srvsmoke-rc9`): PASS (same checks as RC8); bundle unchanged.
- **RC gate** (`gate-rc9`, old home `m13`): all 6 cases PASS.
  - Observation, not a failure: Herbology_Forgotten_Dungeon took 23.8 s from "building" to arrival
    (RC8: 5.8 s). The player was held at the origin meanwhile, so the gate's first settled sample
    reads (0.0, 0.1, 0.0). It then landed at (−7.6, 11.1, −17.1) and stayed there with 0 rescues.
    RC9 changed no server code, so this is most likely machine load. If a later gate repeats it,
    look at the dungeon build time.
- **Public export:** `scratch\export\rc9-29ba78056f93`, 1,433 files, 0 findings.
- **NOT SHIPPED (coordinator, owner gate NO-GO):** everything else passed, but:
  - the Great Hall at night goes near-black as time passes naturally;
  - the Milky Way is blocky and too bright.
  Rendering is fixing both; RC10 follows. Never give `0.1.0+29ba78056f93` to the owner. When RC10
  is built, set this bundle aside as `0.1.0.RC9-29ba78056f93-notshipped`.
- **RELEASE-NOTES:** the "night lighting, indoors and out" and the Milky Way lines in "Graphics
  fixes" must be checked against RC10's owner gate before publishing.

## RC10 (2026-10-09): staged, gate PASS

- **Bundle:** `scratch\release\0.1.0` = `0.1.0+e0683b0755eb`, protocol `0x…0022`, cache format 14,
  build start 04:36:32Z. 321 properties.
  - Built under the RC10 freeze: release v3 took `FREEZE.lock` on the coordinator's instruction and
    released it as `FREEZE.lock.released-rc10-0037`.
  - Compiled first through `cargo-guard.sh` (`build-rc10.log`). `build-release.ps1` then took the
    snapshot hash and its own cargo step was a no-op (0.68 s), so the snapshot rule holds.
  - It adds render lead v26's hall-night and Milky Way fixes: render/mod.rs `apply_cameras`,
    reflections.rs, probes.rs, daynight/sky_objects.rs, and the vendored bevy_pbr
    atmosphere/environment.rs LUT re-borrow (kept, reviewed by main).
  - RC9 is set aside as `0.1.0.RC9-29ba78056f93-notshipped`.
- **Smoke test** (`srvsmoke-rc10`): PASS (same checks as RC8/RC9); bundle unchanged.
- **RC gate** (`gate-rc10`, old home `m13`): all 6 cases PASS. Herbology built at normal speed this
  time, so the RC9 slowness was load.
- **Public export:** `scratch\export\rc10-e0683b0755eb`, 1,433 files, 0 findings.
- **Next:** the owner gate, render-119 (tester). The coordinator stages `play\build16` only after it
  passes. Recheck the release notes' night-lighting and Milky Way lines against render-119.

## RC10 not shipped; RC11 (2026-10-09): staged, gate PASS

- **RC10** (`0.1.0+e0683b0755eb`) was superseded by RC11 before an owner gate result (coordinator).
  It is set aside as `0.1.0.RC10-e0683b0755eb-notshipped`. Never use it.
- **Bundle:** `scratch\release\0.1.0` = `0.1.0+f426381c7a46`, protocol `0x…0022`, cache format 14,
  build start 08:36:09Z. 321 properties.
  - Same procedure as RC10: `FREEZE.lock` taken (released as `FREEZE.lock.released-rc11-0437`),
    compiled through `cargo-guard.sh` (`build-rc11.log`), then snapshotted by `build-release.ps1`,
    whose cargo step was a no-op.
  - It adds render lead v27's work:
    - the vendored bevy_pbr light_probe/generate.rs `OpenhlEnvFilterGate`, approved by main: the sky
      env map is re-filtered at most every 0.5 s, and `OPENHL_SKY_ENV_PERIOD=0` restores stock;
    - the decals.rs camera fix: decals no longer pick the depth-prepass-less minimap camera, so they
      draw the same with or without /tp.
- **Smoke test** (`srvsmoke-rc11`): PASS; bundle unchanged.
- **RC gate** (`gate-rc11`, old home `m13`): all 6 cases PASS.
- **Public export:** `scratch\export\rc11-f426381c7a46`, 1,433 files, 0 findings.
- **Owner gate:** render-120, filed by release at `testqueue\requests\render-120.md` (v27's draft
  with the RC11 hash filled in) after the headless gate finished. The coordinator stages
  `play\build16` only after it passes. The release notes' night-lighting and Milky Way lines are
  still to be confirmed against it.

## RC11 = owner build16; RC12 (2026-10-09): staged, gate PASS

- **RC11** (`0.1.0+f426381c7a46`) passed render-120 (all parts) and is the owner's build16. Its
  bundle is kept as `0.1.0.RC11-f426381c7a46`. It is not "notshipped".
- **Bundle:** `scratch\release\0.1.0` = `0.1.0+d16d227e7ceb`, protocol `0x…0022`, cache format 14,
  build start 12:51:13Z. 321 properties.
  - It is RC11 plus the broom seating fix: client `net/broom.rs`, `anim/def.rs`, `anim/retarget.rs`,
    `play.rs`, `assets/animsets/broom.ron` (new, in the bundle) and `biped.ron`; and a dev-only
    `cine.rs` pose log.
  - `FREEZE.lock` taken at 12:46:09Z, released as `FREEZE.lock.released-rc12-0911`.
  - **Freeze breach, cleared:** `crates/client/src/cine.rs` was written at 12:46:41Z (the trailer
    agent's final pose log), during the cargo-guard compile. `build-release.ps1` hashed the tree
    after it (12:51:13Z); its own cargo step recompiled (9 min) and the snapshot check passed, so
    the bundle matches its source hash. The coordinator checked the edit (gated behind `cine.path`
    and `OPENHL_CAPTURE_DIR`; `drive()` returns early) and confirmed RC12 without a rebuild.
    Lesson: before the stage step, check for files changed after the freeze time.
- **Smoke test** (`srvsmoke-rc12`): PASS; bundle unchanged.
- **RC gate** (`gate-rc12`, old home `m13`): all 6 cases PASS.
- **Public export:** `scratch\export\rc12-d16d227e7ceb`, 1,433 files, 0 findings.
- **Owner gate:** render-121 (short broom gate) is filed at `testqueue\requests\render-121.md`. It
  covers L2/L3 flights with remotes, F timing, hands on the handle for the local rider and a remote
  in hover/flight/turbo, the doubled water-ripple watch, a quick H/T and 0 validation errors. The
  coordinator puts RC12 into `play\build16` himself.

## RC13 (2026-10-09): staged, gate PASS

- **RC12** (`0.1.0+d16d227e7ceb`) is in the owner's build16. Its bundle is kept as
  `0.1.0.RC12-d16d227e7ceb`, not marked notshipped.
- **Bundle:** `scratch\release\0.1.0` = `0.1.0+bffd8f6ea603`, protocol `0x…0022`, cache format 14,
  build start 17:55:18Z. 321 properties.
  - It is RC12 plus the fixer's three fixes:
    - the broom downshift ease (`shared/src/flight.rs`, so server and client);
    - the Stupefy VFX squares (client `spellvfx/spellvfx.wgsl`, `render.rs`);
    - the knockdown fall-through (client `anim/retarget.rs`, `footik.rs`,
      `assets/animsets/biped.ron`).
  - Freeze taken at 17:47:15Z and released as `FREEZE.lock.released-rc13-1356`. **0 source files
    changed after the freeze** (checked before packaging). Compiled through cargo-guard; the
    stage's cargo step was a no-op (0.96 s).
- **Smoke test** (`srvsmoke-rc13`): PASS; bundle unchanged.
- **RC gate** (`gate-rc13`, old home `m13`): all 6 cases PASS.
- **Public export:** `scratch\export\rc13-bffd8f6ea603`, 1,433 files, 0 findings.
- **Owner gate:** render-122 (short) is filed at `testqueue\requests\render-122.md`. It covers:
  - the duel, with `squares.py` = 0 hits;
  - `/ko` of the local player and a remote, from a wide downward camera;
  - the sprint-release downshift, checked in `poses.csv`;
  - a broom seating regression check;
  - a quick H and T, and 0 validation errors.
  F and the H p50 limits are skipped while the box has 2 monitors (60 Hz lock). The coordinator
  stages build16.

## RC14 (2026-10-09): staged, gate PASS

- **RC13** (`0.1.0+bffd8f6ea603`) is in the owner's build16. Its bundle is kept as
  `0.1.0.RC13-bffd8f6ea603`, not marked notshipped.
- **Bundle:** `scratch\release\0.1.0` = `0.1.0+8f536dbc2dd2`, protocol `0x…0022`, cache format 14,
  build start 22:21:41Z. 321 properties.
  - It is RC13 plus two client fixes:
    - **White disc on KO'd bodies:** `render/warmup.rs` puts the warm-up proxies under 1 mm and
      behind the camera; `transit.rs` adds the `OPENHL_KO_PREFETCH=0` test switch.
    - **Crowd NPC looks:** `net/npcs.rs` uses whole-character culling bounds per look piece and
      copies the head face pose to the skeleton; `hlmaterial.rs` makes the eye-shadow layer use its
      Tint Color.
  - Freeze taken at 22:15:23Z and released as `FREEZE.lock.released-rc14-1823`. 0 source files
    changed after the freeze. Compiled through cargo-guard; the stage's cargo step was a no-op.
- **Smoke test** (`srvsmoke-rc14`): PASS; bundle unchanged.
- **RC gate** (`gate-rc14`, old home `m13`): all 6 cases PASS.
- **Public export:** `scratch\export\rc14-8f536dbc2dd2`, 1,433 files, 0 findings.
- **Owner gate:** render-123 (short) is filed at `testqueue\requests\render-123.md`. It covers:
  - crowd NPCs whole and with normal faces in the courtyard and Hogsmeade, against
    `headbug\evidence_before_after.png`;
  - local `/ko` without the white disc, 3 runs;
  - no stray white specks around the greenhouses and Herbology;
  - regressions: broom seating, duel squares = 0, KO bodies on the floor;
  - a quick H and T, and 0 validation errors.
  F and the H p50 limits are skipped (2 monitors).

## RC15 (2026-10-10): staged, gate PASS

- **RC14** (`0.1.0+8f536dbc2dd2`) is in the owner's build16. Its bundle is kept as
  `0.1.0.RC14-8f536dbc2dd2`, not marked notshipped.
- **Bundle:** `scratch\release\0.1.0` = `0.1.0+a208ce349371`, protocol `0x…0022`, cache format 14,
  build start 01:39:10Z. 321 properties.
  - It is RC14 plus client changes:
    - `net/npcs.rs`: NPC looks are hidden until whole, with a 10 s fallback;
    - `hlmaterial.rs`: master default textures, so far rock isn't white, and a grey no-albedo
      fallback;
    - unverified in game: `render/probes.rs` loads HL tile probe volumes from 300 m
      (`OPENHL_HL_PROBES_TILE_M=25` restores the old rule);
    - unverified in game: `world/areas.rs` streams rooms by camera and broom position
      (`OPENHL_CAMERA_ROOMS=0` restores the old rule).
  - Freeze taken at 01:32:18Z and released as `FREEZE.lock.released-rc15-2140`. 0 source files
    changed after the freeze. Compiled through cargo-guard; the stage's cargo step was a no-op.
- **Smoke test** (`srvsmoke-rc15`): PASS; bundle unchanged.
- **RC gate** (`gate-rc15`, old home `m13`): all 6 cases PASS.
- **Public export:** `scratch\export\rc15-a208ce349371`, 1,433 files, 0 findings.
- **Owner gate:** render-124 is filed at `testqueue\requests\render-124.md`. It covers:
  - timing against RC14, with a `PROBES_TILE_M=25` A/B rerun if a metric regresses;
  - flying into the castle, with no empty interiors;
  - the crowd on a cold cache over the first 60 s;
  - the trailer-pose terrain and hills, against `render\v28\sheet_before_after.png`;
  - regressions.
  It also has a disk-space guard (render-123 ran C: down to 2 GB).
- **Disk:** C: 174 GB free after the gate. `scratch\release` holds every RC bundle and every gate
  home (render-123 measured 178 GB). Nothing is deleted under the no-delete rule; the owner or main
  can decide to remove old `gate-*`, `srvsmoke-*` and superseded `0.1.0.*` folders.

## RC16 (2026-10-10): staged, gate PASS

- **RC15** (`0.1.0+a208ce349371`) is in the owner's build16. Its bundle is kept as
  `0.1.0.RC15-a208ce349371`.
- **Bundle:** `scratch\release\0.1.0` = `0.1.0+75a19831cffc`, protocol `0x…0022`, cache format 14,
  build start 07:03:02Z. 321 properties.
  - It is RC15 plus:
    - **the cold-cache first-launch race and server cold /tp fix:** validation once per process, a
      grace period for builds in progress, a per-read header re-check, atomic writes, and the server
      waiting while ground builds. Files: hlassets cache.rs and export/{world,skelcache,avatar}.rs;
      client texstream.rs, hlmaterial.rs, render/fogcards.rs; shared worldcol.rs; server
      transit.rs;
    - **white NPC eyes:** client render/shading.rs (no clear coat on eyes), plus an eye-material
      log line in net/npcs.rs.
  - Freeze taken at 06:57:27Z and released as `FREEZE.lock.released-rc16-0304`. 0 source files
    changed after the freeze. Compiled through cargo-guard; the stage's cargo step was a no-op.
- **Smoke test** (`srvsmoke-rc16`): PASS; bundle unchanged.
- **RC gate** (`gate-rc16`, old home `m13`): all 6 cases PASS.
  - fresh and fresh-again: 0 `is unusable` lines, 0 "descriptor" lines and 0 read failures in all
    four logs, and no `.invalid-*` folder.
  - broken: still quarantined ("921 of 921 referenced meshes have no file either"), moved aside and
    rebuilt. The new grace period does not hide a truly broken cache.
- **Public export:** `scratch\export\rc16-75a19831cffc`, 1,433 files, 0 findings.
- **Owner gate:** render-125 (short) is filed at `testqueue\requests\render-125.md`. It covers:
  - 3 cold client first launches with 0 quarantines and 0 descriptor errors;
  - a cold server home with `/tp` to Hogsmeade;
  - eyes on HM_TwistedAlleyDayT4:0 and other faces;
  - regressions;
  - a quick H and T against render-124.

## RC16 superseded; RC17 (2026-10-10): staged, gate PASS

- **RC16** (`0.1.0+75a19831cffc`) was superseded by RC17 before shipping. That is not a bad build.
  It is set aside as `0.1.0.RC16-75a19831cffc-superseded`. **RC15** stays in build16
  (`0.1.0.RC15-a208ce349371`).
- **Bundle:** `scratch\release\0.1.0` = `0.1.0+fd4679bc299b`, protocol `0x…0022`, cache format 14,
  build start 13:44:01Z. **326 properties** (npc +5).
  - It is RC16 plus:
    - vendored, approved by main: modified-mesh relocation hardening
      (`OPENHL_RELOCATE_MODIFIED=0` = stock), the view-return wipe with a 2-frame guard
      (`OPENHL_VIEW_RETURN_WIPE=0` = stock), and the inert camera.rs hook
      `OPENHL_DEBUG_VIEWLESS_FILE`;
    - client: shot.rs, winfocus.rs (new; WS_EX_NOACTIVATE in background mode and a taskbar flash),
      camera.rs, texstream.rs, idle fidgets, and the Protego block reaction;
    - server: `/stage` and crowd strollers.
  - **Dependencies:** `crates/client/Cargo.toml` adds direct deps `winit =0.30.13` and
    `raw-window-handle 0.6`, plus windows-sys features. Against RC16, `Cargo.lock` gains only those
    two names in the `client` package's dependency list, with no new packages, and `--locked` built
    clean. The licence notices are unchanged at 610 crates (both were already in Bevy's graph) and
    list both. Note: the edit converted `crates/client/Cargo.toml` from LF to CRLF (harmless).
  - Freeze taken at 13:24:28Z and released as `FREEZE.lock.released-rc17-0945`. 0 source files
    changed after the freeze. Compiled through cargo-guard; the stage's cargo step was a no-op.
  - **docs/properties:** the first stage stopped on "docs/properties is stale"
    (`stage-rc17-propsstale.log`). `npc.md` had been regenerated, but `README.md`'s index still said
    `npc | 26`. Release fixed that one line to 31, which made the docs match `props dump` exactly.
    `docs/` is outside the source hash, so the stamp didn't change.
- **Smoke test** (`srvsmoke-rc17`): PASS; bundle unchanged. With `--npcs 0`, `/stage` is accepted
  silently (population is off), so render-126 covers it with NPCs on.
- **RC gate** (`gate-rc17`, old home `m13`): all 6 cases PASS. The fresh client logs have 0
  `is unusable`, 0 descriptor and 0 `gained focus` lines; broken was quarantined and rebuilt.
- **Public export:** `scratch\export\rc17-fd4679bc299b`, 1,433 files, 0 findings.
- **Owner gate:** render-126 is filed at `testqueue\requests\render-126.md`. It covers:
  - 3 cold first launches with the viewless file (the "bins wiped" line, no sheets);
  - 0 `background window gained focus` lines;
  - well-square strollers and fidgets at 13:00;
  - Protego under 3 hits;
  - idle fidgets;
  - RC16 and older regressions, plus `/stage AesopSharp`;
  - H and T against render-124 and 125.
  Every client launch uses `OPENHL_CAPTURE_DIR`.

## RC18 (2026-10-10): staged, gate PASS

- **Pre-freeze checks (coordinator):**
  - full suites through cargo-guard (`test-rc18.log`): client 403, server 167, shared 75 and
    hlassets 102 passed, plus movement_headless 8. 0 failed.
  - `props dump --check` on a server built from the tree: 351 properties in 26 namespaces, docs up
    to date.
- **Bundle:** `scratch\release\0.1.0` = `0.1.0+ef310b781b3e`, protocol `0x…0022`, cache format 14,
  build start 20:09:25Z. **351 properties** (new namespace `npclife`).
  - It is RC17 plus:
    - the Protego hold (combat.rs and spellvfx Sustain);
    - `/stage` always embodies, with a StagedPin when no ground is found (server population.rs);
    - spell VFX fidelity (spellvfx render.rs/wgsl and hlassets niagara/sim.rs);
    - living NPCs (npc_life.rs, which is new, plus npcs.rs, lookat.rs, anim/*, shared
      ambient.rs/plugin_ui.rs, server population.rs/stations.rs/npc_tuning.rs, npc.ron and the
      docs regen).
  - Freeze taken at 20:03:14Z and released as `FREEZE.lock.released-rc18-1611`. 0 files under
    crates/vendor/assets/tools/release/docs/properties changed after the freeze. Compiled through
    cargo-guard; the stage's cargo step relinked for 15.7 s and its snapshot check passed.
  - RC17 is set aside as `0.1.0.RC17-fd4679bc299b`.
- **Smoke test** (`srvsmoke-rc18`): PASS; `npclife.enabled` = true (Replicated); bundle unchanged.
- **RC gate** (`gate-rc18`, old home `m13`): all 6 cases PASS. The fresh client logs have 0
  unusable, descriptor, `gained focus` or panic lines.
- **Public export:** `scratch\export\rc18-ef310b781b3e`, 1,439 files, 0 findings. Licence notices:
  610 crates, 0 unresolved.
- **Owner gate:** render-127 is filed at `testqueue\requests\render-127.md`. It covers:
  - (a) the Protego 6.5 s hold with 1 ProtegoActivate;
  - (b) `/stage AesopSharp 5 1 -33.5 90` visible within about 1 s, and `off`;
  - (c) all 11 duel spells formed from the first frame, judging squares.py hits from zoomed crops;
  - (d) the Great Hall at 18:40 (0 `playing=[]` diners, eat/talk/look, about 56-60 fps with about
    90 NPCs) and Hogsmeade clip cycling;
  - (e) `npclife.enabled false` restores RC17;
  - the standard regressions.

## RC19 (2026-10-11): staged, gate PASS

- **Pre-freeze:**
  - suites through cargo-guard (`test-rc19.log`): client 467, server 181, shared 78 and hlassets
    117 passed, plus movement_headless 8. 0 failed.
  - `props dump --check`: 358 properties in 26 namespaces, up to date.
  - `OPENHL_SKY_FALLBACK` is opt-in (`=1`).
  - The vendored bevy_pbr safe-tangents patch is marked "OpenHL patch" with the
    `OPENHL_SAFE_TANGENTS=0` escape.
  - The new build.rs files (client/server/hlassets) embed the icon and VERSIONINFO via
    `crates/winres/winres.rs`.
- **Bundle:** `scratch\release\0.1.0` = `0.1.0+320023cfda92`, protocol `0x…0022`, cache format 14,
  build start 13:46:18Z, 1,304 source files.
  - Freeze taken at 13:37:58Z and released as `FREEZE.lock.released-rc19-0947`; 0 post-freeze
    changes. Compiled through cargo-guard; the stage's cargo step was a no-op.
  - RC18 is set aside as `0.1.0.RC18-ef310b781b3e`.
  - **Zips (zip-bundle.ps1):** 114 + 15 entries, 0 backslash paths, and every entry's SHA-256
    matches manifest.json. The two manifest-only entries are the bundle-root `cargo-tree.txt` and
    `THIRD_PARTY-CRATES.txt`. SHA256SUMS matches.
  - **Exe VersionInfo:** 0.1.0, "OpenHL game client and launcher" / "OpenHL dedicated server",
    product OpenHL.
- **Smoke test** (`srvsmoke-rc19`): PASS. `/quit <msg>` logs "told 0 connected client(s) 'The
  server is shutting down. …'". Bundle unchanged.
- **RC gate** (`gate-rc19`, old home `m13`): all 6 cases PASS. The fresh client logs have 0
  unusable, descriptor, `gained focus` or panic lines.
  - Herbology now settles at (−8.6, 15.8, −15.6), about 4.7 m higher than before (−7.6, 11.1,
    −17.1). It is steady with 0 rescues. Probably the new collision/landing work; noted for gameplay.
  - The headless gate clients log no `hw: Detected` line; render-128 checks it on a windowed start.
- **Public export:**
  - The first run found 2 findings: the absolute tree path in `docs/release/readiness-audit.md:5`.
    That run is set aside as `rc19-320023cfda92.INVALID-2findings`.
  - On the coordinator's go, release replaced the path with "the repo root". A grep of `docs/` found
    no other user paths.
  - The rerun `scratch\export\rc19b-320023cfda92` has 1,486 files and 0 findings.
- **Owner gate:** render-128 is filed at `testqueue\requests\render-128.md`. It covers lighting
  (incl. hall brightness vs RC18), paths, spell VFX, collision, living NPCs, chat, launcher, the
  shutdown notice, packaging, hardware detection and the minimised cold hide, plus the standard
  regressions. Every launch uses `OPENHL_CAPTURE_DIR` + `OPENHL_CAPTURE_START_MINIMISED=1`.
- **Disk hygiene (new standing rule):** once RC19's gate passed, `gate-rc18` and `srvsmoke-rc18`
  were deleted. Each was one `Remove-Item -LiteralPath` after checking for no reparse points and no
  processes. m13 was intact afterwards (10,696 files; the gate's upgraded/broken homes are
  hard-link copies). From now on, the previous RC's gate and srvsmoke dirs are deleted when the
  new RC passes. C: has 164 GB free.

## RC19 not shipped; RC20 (2026-10-11): staged, gate PASS

- **RC19** (`0.1.0+320023cfda92`) was not staged for the owner. render-128 had 4 FAILs: the
  Herbology arrival, the hall-table /tp, the cold hide and the Devil's Snare roots. It is set aside
  as `0.1.0.RC19-320023cfda92-notshipped`. build16 is still RC18.
- **Pre-freeze:**
  - suites through cargo-guard (`test-rc20.log`): client 478, server 183, shared 81 and hlassets
    117 passed, plus movement_headless 8. 0 failed.
  - `props dump --check`: 358 properties in 26 namespaces, up to date.
- **Bundle:** `scratch\release\0.1.0` = `0.1.0+9ed34f8453a9`, protocol `0x…0022`, cache format 14,
  build start 22:24:57Z.
  - Freeze taken at 22:19:21Z and released as `FREEZE.lock.released-rc20-1826`; 0 post-freeze
    changes. Compiled through cargo-guard; the stage's cargo step was a no-op.
  - Zips: 114 + 15 entries, 0 backslash paths.
- **Contents vs RC19:**
  - the minimise-during-load HUD crash fix (hlui/hud.rs, shot.rs);
  - texture-pool cut pacing and the governor measuring against the driver budget (render/vram.rs,
    hw/governor.rs);
  - placement fixes (shared worldcol.rs, server transit.rs, dungeons.rs);
  - the Devil's Snare material (hlmaterial.rs);
  - the minimap camera despawned when idle (hlui/map3d.rs);
  - the hardware-scaling defaults (docs/design/hardware-scaling.md §0);
  - `--no-sfx` (play.rs) and `--help` on every subcommand.
- **Smoke test** (`srvsmoke-rc20`): PASS. `openhl play|prepare|report --help` exit 0;
  `/quit <msg>` notice logged; bundle unchanged.
- **RC gate** (`gate-rc20`, old home `m13`): all 6 cases PASS.
  - **Herbology now settles at (−9.8, 11.4, −17.5)**, the expected floor spot (RC19 was on the beams
    at 15.8). 0 rescues.
  - The fresh client logs have 0 unusable, descriptor, `gained focus` or panic lines; broken was
    quarantined and rebuilt.
- **Public export:** `scratch\export\rc20-9ed34f8453a9`, 0 findings. A grep of `docs/` found no
  user paths.
- **Owner gate:** render-129 is filed at `testqueue\requests\render-129.md`. It covers:
  - RC19's 4 FAILs, with cold hide ×4 each showing `hud: dropped 7 idle HL panels` once, no panic
    and no OOM;
  - the hw lines (recommended High, no below-normal threads, no `hw governor:`) and "existing
    settings kept";
  - RAM vs RC19;
  - `--no-sfx` and `--help`;
  - the shadow map ×1 indoors, the minimap and M;
  - a quiet H re-time with NPC stretches only and whole-box CPU;
  - the regressions.
- **Disk hygiene:** `gate-rc19` and `srvsmoke-rc19` deleted, one `Remove-Item -LiteralPath` each
  after the checks. m13 is intact (10,696 files). C: has 145 GB free.

## RC20 = build16; RC21 (2026-10-12): staged, gate PASS

- **RC20** (`0.1.0+9ed34f8453a9`) is in build16 (the coordinator staged it at 01:40; RC18 is kept as
  build16-rc18). Its bundle is kept as `0.1.0.RC20-9ed34f8453a9`. render-129 found 4 open items:
  the cold-hide timeout, a Herbology DeviceLost plus the wash, the "existing settings kept" log, and
  the Low launcher 120 s timeout.
- **Clean rebuild (coordinator):** an unattended `cargo build --release` at 01:59 may have picked up
  a half-edited hw/mod.rs.
  - Under the freeze (taken at 07:21:26Z), `cargo clean --release -p client -p server -p shared
    -p hlassets` removed 4,040 files (13.7 GiB).
  - The suites then rebuilt and ran (client 490, server 184, shared 81, hlassets 117,
    movement_headless 8; 0 failed), and `cargo build --release` recompiled shared, client and server.
  - hw/mod.rs was last written at 06:00:36Z, before the freeze, and 0 files changed after the freeze.
- **Bundle:** `scratch\release\0.1.0` = `0.1.0+f2f55119e189`, protocol `0x…0022`, cache format 14,
  build start 07:31:21Z. 358 properties. The stage's cargo step was a no-op. Freeze released as
  `FREEZE.lock.released-rc21-0332`. Zips have 0 backslash entries.
- **Contents vs RC20:**
  - crowd knobs for Very Low/Low (hw/crowd.rs, net/npcs.rs);
  - HL button FX in the launcher (menu_button.rs, hlui/uimat.rs, buttonfx.wgsl, umg.rs);
  - the R finisher slot and Ancient bar hidden (net/hud.rs);
  - a progress-aware launcher join watchdog (launcher/frontend.rs);
  - buffered hw preflight log lines (hw/mod.rs);
  - Floo toasts only near the flame (hlui/hudextra.rs);
  - netcode timeout 15 → 60 s plus a stall-watchdog path dump (shared net.rs, client net/mod.rs,
    server auth/http.rs, transit.rs, world/direct.rs);
  - volume-domain fog materials not drawn as surfaces (world/tier.rs).
- **Smoke test** (`srvsmoke-rc21`): PASS; bundle unchanged.
- **RC gate** (`gate-rc21`, old home `m13`): all 6 cases PASS.
  - Herbology at (−9.8, 11.4, −17.5), 0 rescues.
  - The fresh client logs have 0 unusable, descriptor, focus, panic or timeout lines.
  - **The headless gate clients log no `hw:` lines**, so `hw: allocator purge delay 0 ms` is
    confirmed by the tester on a windowed start (render-130).
- **Public export:** `scratch\export\rc21-f2f55119e189`, 0 findings.
- **Owner gate:** render-130 (focused, about 2.5 h) is filed at `testqueue\requests\render-130.md`.
  Release spawned the tester (v25) at 03:55 local; part 1 (smoke) goes to main first.
- **Disk hygiene:** `gate-rc20` and `srvsmoke-rc20` deleted after the checks; m13 intact (10,696
  files); C: has 148 GB free.
- **render-130 result (tester v25, 06:05 local): no FAIL.** Every gate item passes, including the
  smoke runs (fresh and warm, about 5.5 min each, 0 panics), the Low cold join (127.6 s, no 120 s
  panel), the settings-kept line, cold hide 2/2, the HUD, the Very Low crowd and the regressions.
  `hw: allocator purge delay 0 ms` appears in every windowed log.
  - Watches:
    - H p50 is 18.5 ms vs RC20's 17.5, with the owner active during the take;
    - the client hangs about 60 s after a server `/quit`;
    - the Very Low launcher's first frame is slow (about 6-9 s);
    - High night NPCs and hair look pale cyan.
  - Report: `testqueue\results\render-130.md`.

## RC21 = build16 (2026-10-12); post-playtest items

- The coordinator staged RC21 (`0.1.0+f2f55119e189`) in `play\build16`, with matching hashes. RC20
  is now `play\build16-rc20`. The owner is playtesting, and all agents are on HARD STOP (no builds,
  tests, renders, launches or GPU work) until the coordinator lifts it in AGENT-RULES.md.
- **Post-playtest items** (render-130 watches, none gating):
  1. **Server `/quit` 60 s client hang.** The client logs "The server is shutting down." but only
     disconnects 60 s later with ConnectionTimedOut, in every run. That matches the new 60 s netcode
     timeout. The client should disconnect as soon as it gets the shutdown notice.
  2. **High-tier night NPCs and hair look pale cyan / flat-lit** in the Great Hall at night; Very Low
     looks normal. Evidence: `testqueue\results\render-130\CROWDH\keep\close_last.png`.
  3. **Hall timing:** the NPC-loaded hall p50 is 18.5 ms (RC20 17.5) and p99 is 28.4 ms (RC20 22.8),
     with whole-box CPU about 5 points higher. The owner was active during the take, so re-time on
     a quiet box before acting on it.
  4. **Very Low launcher button frames arrive late:** missing at 6 s, present by 9 s. On High they
     are present at 6 s.
- Also noted by the tester:
  - under the capture env the settings line reads "settings keep Low (test / capture run: nothing
    written)"; the literal "existing settings kept" only appears on a non-capture run;
  - chat `/r` needs two windowed clients for a full round trip;
  - the Herbology wash is still a known open watch.

## RC22 (2026-10-12): staged, gate PASS, fast owner gate GO

- The coordinator lifted the HARD STOP for this cut only. RC21 (build16) is kept as
  `0.1.0.RC21-f2f55119e189`.
- **Bundle:** `scratch\release\0.1.0` = `0.1.0+524a924b5a72`, protocol `0x…0022`, cache format 14,
  build start 13:09:12Z. 358 properties.
  - The freeze was taken at 13:02Z; `cargo clean --release` ran on the workspace crates, then a full
    recompile; 0 post-freeze changes; released as `FREEZE.lock.released-rc22-0909`.
  - Full suites were skipped for speed (coordinator's "fast" cut).
  - Hashes: openhl.exe `2a28d807…c535`, openhl-server.exe `e58992d1…1c51`; zips in SHA256SUMS.
- **Contents vs RC21:**
  - **launcher cursor/input:** alohomora.rs no longer writes InputBlocked(false) every frame; new
    `gameplay_active`, `cursor_policy` and winfocus policy logging; the floo-map and voice keys are
    gated;
  - **loading screen:** the HL art fit (it was 65,536 px wide), the HDR UI pipeline warm-up, and the
    %/hint layout (hlui/loading.rs, loadscreen.rs).
- **Smoke test** PASS; **rc-gate** (`gate-rc22`, m13) 6/6 PASS; **export** 0 findings.
- **Fast owner gate render-131** (tester v26, spawned by release; `testqueue\results\render-131.md`):
  **GO, no FAIL**.
  - Smoke fresh and warm, 0 panic, validation or DeviceLost.
  - Launcher lines `cursor visible true grab None … Launcher | input held true`, with 0 hold-release
    and 0 grab WARNs.
  - Loading screen: art full-frame, bar fill and caps, %, hint, no world flash.
  - Hall `/tp` at y 10.05.
  - The in-game grab can't be observed in capture runs (no grab for an unfocused, bot-driven window);
    its precondition (InGame, input held false) passes.
- **Watches:**
  - the first warm smoke hit the 8 fps safety watchdog (exit 5) while release's rc-gate broken case
    loaded in parallel, and the clean rerun passed. **Lesson: don't run the headless rc-gate during
    windowed tester parts;** run them one after the other;
  - the loading-screen 0% label shows "-0%";
  - the first hint's key glyphs are missing;
  - the 60 s client hang after `/quit` is unchanged from RC21.
- **Disk hygiene:** `gate-rc21` and `srvsmoke-rc21` deleted after the checks; m13 intact; C: has
  230 GB free.

## RC22 = build16; RC23 (2026-10-12): staged, gate PASS, owner gate running

- RC22 (`0.1.0+524a924b5a72`) went into build16 after render-131 (GO). Its bundle is kept as
  `0.1.0.RC22-524a924b5a72`.
- **Pre-freeze / clean:** freeze taken at 16:00:52Z. `cargo clean --release` on the workspace crates,
  then the full suites passed: client 535, server 188, shared 87, hlassets 127, movement_headless
  9; 0 failed. Then a clean release build. 0 post-freeze changes; freeze released as
  `FREEZE.lock.released-rc23-1214`.
- **Bundle:** `scratch\release\0.1.0` = `0.1.0+b882a32325a7`, build start 16:13:37Z, 358 properties.
  - openhl.exe `a2f1cdad…339f`
  - openhl-server.exe `77dc5b7e…a1bf`
  - zips in SHA256SUMS
- **Contents vs RC22:** the 7 playtest-feedback agents' changes (audio, camera/anim cursor policy,
  collision/doors/stair proxies/FallGuard, visuals/hourglass claims/probe budget, spell anchoring,
  traversal UX, and export GATHER_VERSION 3 with the pawn-only BLOCKER_LAYER bit 29, dungeon slots
  28 and JUMP_HEIGHT 0.8).
- **Smoke test** PASS; **export** 0 findings (1,491 files).
- **RC gate** (`gate-rc23`, m13): 6/6 PASS.
  - Server colliders are now 41,919 (were 44,666), consistent with the blockers moving to the
    pawn-only layer and claimed level instances.
  - Fresh first placement 28.7 s; fresh-again 2.0 s.
- **GATHER_VERSION 2→3 on an existing v14 cache:** rc-gate's "upgraded" case starts from v13, so
  it doesn't cover this. An extra headless run (`gather3-rc23`) used a hard-link copy of RC22's warm
  gate home:
  - 79 region `level.json` files were regenerated (1,712 files rewritten);
  - colliders 41,919, the same as fresh;
  - the player was placed 0.7 s after joining, so the regen cost is acceptable.

  Consider adding a "previous-RC warm home" case to rc-gate.
- **Owner gate render-132** (about 75 min, tester v27 spawned by release after the headless work):
  `testqueue\requests\render-132.md`.
- **Disk hygiene:** `gate-rc22` and `srvsmoke-rc22` deleted after the checks; m13 intact; C: has
  220 GB free.
- **render-132 result: NO-GO** (`testqueue\results\render-132.md`).
  - **Grand Staircase:** no server stair collision. Every flying-stair manager loads with "0 walkable
    proxies", and the BP_FlyingStairManager_C objects in objects.json have no `_COL` parts. Likely
    an objects-export / GATHER_VERSION 3 or claim-takeover regression.
  - **Safety watchdog exit 6:** a 20 s render stall at the Viaduct after `/time` + `/tp`. It is
    intermittent; the rerun was clean.
  - **Harbour rescue not demonstrated:** a `/tp` onto the seabed makes the seabed the safe footing, so
    a swimmer in the dead end is never rescued.
  - **Soft:** a 1,296-start voice spike when the hall crowd loads (the caps evict 1,278 of them).
  - Everything else passes.
  - build16 stays on RC22. The RC23 bundle stays staged until a fix and recut.
- **Recut pending:** three fix agents are working on (1) the staircase `_COL`, over-claim and seabed
  rescue, (2) the render Prepare stall / watchdog, and (3) the footstep burst and the two-player
  diners. The RC23 bundle stays staged until the coordinator asks for the recut.
- **Next tester brief must say:**
  - `squares.py` is at `scratch\trailer\tools\squares.py`;
  - deletes are PowerShell single-file `Remove-Item -LiteralPath` only, never bash `rm` (render-132's
    tester used `rm -f` on its own marker file).

## RC23 not shipped; RC24 (2026-10-12): staged, gate PASS, render-133 GO except harbour rescue

- RC23 is set aside as `0.1.0.RC23-b882a32325a7-notshipped`.
- **RC24** `0.1.0+d70212bc1cd8`:
  - freeze at 19:12:40Z; the clean had already run when the coordinator's speed plan arrived, so
    there was no second clean;
  - full suites: client 546, server 191, shared 88, hlassets 127, movement 9; 0 failed;
  - incremental release build; staged at 15:25 local; 0 post-freeze changes;
  - smoke test PASS, export 0 findings, rc-gate 6/6 PASS (`swim: 23 volume(s) found in global_water`);
  - openhl.exe `ecd9c5ad…ed15`, openhl-server.exe `fc5ef73b…82ea`.
- **New fast flow (coordinator):**
  - the rc-gate runs while the tester writes ONE driver plus ONE checker script;
  - the driver starts on the `gate-rc24.done` marker and runs unattended;
  - one batched JEV triage;
  - one fresh-home smoke, everything else warm.

  It took 41 min from the marker to the verdict.
- **render-133** (`testqueue\results\render-133.md`): everything passes except **B/12, the harbour
  stranded-in-water rescue**. The bot swims into the dead end and stays at 0.1 m/s ("Swim (Hover)")
  with no fall-guard line.
  - Possible cause (unconfirmed): the rule only counts while there is move input, and the bot's
    `run` may not send move input while swimming.
  - Watches: no single hourglass shot showed all four frames (framing only); `far-tier shed ON` had
    no OFF line before exit.
- **Disk hygiene:** `gate-rc23`, `srvsmoke-rc23` and `gather3-rc23` deleted after the checks; m13
  intact; C: has 233 GB free.
- **RC24 = build16** (the coordinator staged it with verified hashes; RC22 is now `build16-rc22`). The
  owner is playtesting RC24, and release is stood down. The harbour rescue is with a fix agent.
- **Pending cleanup (deferred during the playtest so disk I/O can't cause hitches):**
  `scratch\tester\h133_c` and `h133_s` (the render-133 tester homes) and any raw frames under
  `results\render-133\*\cap`. Keep `tester\r133` (scripts) and `tester\bin\rc24`.

## RC25 (2026-10-13): CPU phases done; windowed gate waits for the GPU hold

- **Context:** the NVIDIA GPU was lost (AGENT-RULES HOLD, 00:20), so only CPU work is allowed until
  the owner reboots. Headless clients never touch the GPU (main.rs), so the rc-gate can run.
- **Build:**
  - freeze 04:26:30Z, released as `FREEZE.lock.released-rc25-0032`;
  - incremental release build (no clean), 0 post-freeze changes.
- **Bundle:** `scratch\release\0.1.0` = `0.1.0+2af517bce2fa`, build start 04:32:03Z, 358 properties.
  - openhl.exe `819dfd3c…67f0`
  - openhl-server.exe `745da5e3…320c`
  - zips in SHA256SUMS
- **Contents vs RC24:**
  - harbour-rescue water rule;
  - doors (approach-open, reshut on leaving interest);
  - invisible walls (decode/gates.rs, light cards don't collide, 42 gated blockers dropped);
  - flight LOD geomorph and flight-lag work (map3d merge, minimap cascades, lodpark, grass upload
    throttle, `OPENHL_PREPARE_SPLIT` off);
  - texture mip bias and off-screen-first texstream;
  - forest height fog and town_interior indoors;
  - NPC health/heal/hide-until-complete/broom preload/local anim repair/skeleton reconnect;
  - shot.rs canvas_pace.
- **CPU phases, all PASS:**
  - full suites in parallel with the rc-gate: client 574, server 193, shared 91, hlassets 130, plus
    integration tests 1 and 9; 0 failed;
  - rc-gate 6/6 (`gate-rc25`). Colliders 41,877 (RC24: 41,919, consistent with 42 gated blockers
    dropped). The fresh client logs have 0 unusable, descriptor or panic lines;
  - server smoke test PASS; export 0 findings.
- **render-134** is drafted from render-133 plus: lookhealth partial/culled = 0 in Hogsmeade and the
  Great Hall, animhealth frozen/T-pose = 0, no `animhealth: LOCAL` lines across broom
  mount/dismount/remount, VRAM flat and under 7 GB, and B/12 with `run jog 180 40`.
  - Filed only after the coordinator lifts the GPU hold.
- **Disk hygiene:** `gate-rc24`, `srvsmoke-rc24` and the render-133 tester homes `tester\h133_c` and
  `h133_s` deleted after the checks. m13 is intact; C: has 172 GB free.
- **render-134 (RC25, tester v29, about 68 min): NO-GO on F and G.** Everything else passes,
  including the B/12 harbour rescue (now firing "stranded in water") and X2.
  - **F (animhealth):** frozen 76 and T-pose 5 after teleports out of the dinner hall ("graph
    swapped out (anim LOD skip)"); 2 LOCAL lines on a generic broom dismount.
  - **G (VRAM):** the X1B client hit a driver figure of 7,198 MiB at t≈437 s (far-tier shed ON); the
    guard stopped it.
  - **X1:** the grass throttle roughly halves sprint and turbo p95/p99 (A6 sprint p99 192.9/106.0 →
    B6 50.8/38.8 ms); grass_popin 3 vs 3.
  - Report: `testqueue\results\render-134.md`.
- render-134 tester homes (`tester\h134_c`, `h134_c2`, `h134_s`) deleted after the checks. Kept:
  `tester\r134` (scripts) and `tester\bin\rc25`. C: has 168 GB free. The tester's VRAM guard now uses
  the client's own `vram:` figure (7 GB) with a 7.7 GB whole-GPU backstop: desktop apps hold
  1-1.3 GB of the whole-GPU total.
- **RC25 = build16 (conditional GO, coordinator):** staged with verified hashes despite the F/G NO-GO,
  for the owner's playtest. RC24 is now `play\build16-rc24`. The PLAYTEST HOLD is in AGENT-RULES. A
  fix agent is working on F (animhealth) and G (VRAM) for RC26. Release is idle.

## RC26 (2026-10-13): headless PASS, render-135 running

- Under the relaxed playtest hold (no build16 client running; the build16 server PID 26340 is not
  touched). RC25 (build16, conditional GO) is kept as `0.1.0.RC25-2af517bce2fa`.
- **Build:** freeze 10:28:59Z, incremental build, 0 post-freeze changes; released as
  `FREEZE.lock.released-rc26-0634`.
- **Bundle:** `0.1.0+752157816edc`, build start 10:34:27Z.
  - openhl.exe `61437289…287d`
  - openhl-server.exe `f01a5c61…8cd4`
- **Contents vs RC25:**
  - F/G fixes: anim/health.rs, biped.ron broom exits, first-visible-frame animate, vram slack cap;
  - small fixes: -0%, key glyph fallback, 6 s net silence watchdog;
  - lighting: meter debias, EV100 photo default;
  - colour: in-place LUT bake, CAS 0.35;
  - mesh eviction: meshevict.rs and tier far-mesh eviction.
- **Headless, all PASS:**
  - suites: client 596, server 193, shared 91, hlassets 130 (+1, +9);
  - rc-gate 6/6 (colliders 41,877);
  - smoke test PASS; export 0 findings.
- **render-135** (tester v30, scripts in `tester\r135`, driver started 06:55 local): render-134's
  parts plus R1 (F/G re-check, X1 VRAM step under 1 GB), R2 colour, R3 mesh eviction, R4 lighting
  sheet (informational) and netwatch.
- **Disk hygiene:** `gate-rc25` and `srvsmoke-rc25` deleted after the checks; m13 intact; C: has
  163 GB free.

## RC gate policy (coordinator, 2026-10-13, effective from render-135; owner request)
1. **Feature agents self-verify.** Each agent verifies its own change with one targeted GPU run when
   it finishes. That evidence carries into the RC, and the gate doesn't redo it.
2. **The RC gate is about 30 min:**
   - a **fixed smoke set** (about 15 min): launch, load and join; one short castle walk with doors
     and stairs; one short broom flight; crash watch; VRAM flat; lookhealth/animhealth counters;
   - **targeted checks only for areas changed since the last GO**, each a single short run, never
     a full repeat.
3. **Full regression** (the render-134 suite) runs at most once a day, unattended, while the machine
   is idle and the owner isn't playing. It never blocks handing the owner a build unless the smoke
   fails.
4. **RCs are cut only when the owner wants to playtest.** Between playtests, agents develop and
   self-verify.

Release-side flow per RC, unchanged: freeze → incremental build → suites ∥ headless rc-gate →
smoke + export → stage → tester (smoke set plus changed-area checks, scripted driver/checker, one JEV
call).
- **render-135 verdict (tester v30, sent to main at about 08:18): NO-GO; keep RC25 for today's
  playtest.**
  - **Blocking:**
    - the riding broom rig reads frozen=1 (`broom state Ride still … no visible cause`), JEV FAIL
      0.89;
    - R3: a texture-pool cut (1500 → 1000 MiB) 12 s after far-mesh eviction came on, with 297
      candidates left, during the world load; JEV FAIL 0.83.
  - **Borderline:** X1B VRAM step. The only step over 1 GB is +1,952 MiB at the initial world load;
    the largest in flight is +767. JEV FAIL at low confidence (0.55).
  - **Fixed vs RC25:**
    - NPC frozen 0 and T-pose 0, and 0 LOCAL lines;
    - no 7 GB flight spike (peak 6.2 GB);
    - the 0% label;
    - colour (R2 PASS: s35 vs s0 within 1–2 units; the control shows the old shift);
    - netwatch (panel at 0.0 s on `/quit`, 6.0 s on a kill);
    - harbour rescue and parapet (SEA on foot).
  - **Watch:** X1B sprint p95 regressed vs RC25 B6.
  - R4 lighting runs after the verdict.
  - Report: `testqueue\results\render-135.md`.
- **Coordinator ruling:** the 1 GB VRAM-step rule covers **in-flight steps only**, not the initial
  world load, so X1B's step is a PASS (the tester's checker is updated to match). The remaining
  blockers are the broom rig frozen=1 and the R3 load-time pool cut.
- **Next, RC26b (short gate per the new policy):** the smoke set plus re-checks of the R1 broom, R3
  (mev-low pool cut) and X1B flight timing only (the p95 regression vs RC25 B6). Base the driver on
  `scratch\tester\r135`.
- **GPU LOST again at about 08:43 local**, during the tester's R4 lighting pass on the RC26 exe
  (nvidia-smi: "GPU is lost. Reboot the system"; it was OK at 08:42). All GPU work is stopped and the
  tester told to stop and document the last VRAM state. A reboot is needed. That makes the second
  GPU loss today, plus a power-off at 04:03.
  - The loss came during R4 `base` (08:42:52-58) right after a courtyard teleport, at normal load:
    client "5799 of 8017 MiB in use (driver 6248/6934)", whole-GPU 7146 MiB, no stall or DeviceLost
    before it. Then a wgpu `get_mapped_range` validation panic (a consequence of the loss). Crash
    file: `tester\h135_c\logs\crash-20261013-124258.txt`. Partial R4 shots exist; there is no sheet.
    Points to hardware, driver or power rather than VRAM pressure.
- **Not cleaned yet, on purpose:** `scratch\tester\h135_c` holds the GPU-loss crash file
  (`logs\crash-20261013-124258.txt`), so it and `h135_s` stay until the GPU loss has been looked at.
  `tester\r135` (scripts) and `tester\bin\rc26` stay for RC26b. The release-side `gate-rc26` and
  `srvsmoke-rc26` stay until the next RC passes (standing rule).

## RC26b (2026-10-13): staged, gate PASS, render-136 GO with watches
- RC26 set aside as `0.1.0.RC26-752157816edc-notshipped`. Freeze 12:58:47Z, released as
  `FREEZE.lock.released-rc26b-0904`; incremental build (no clean), 0 post-freeze changes.
- **Bundle:** `scratch\release\0.1.0` = `0.1.0+31ad672a9b59`, build start 13:04:14Z, 358 properties.
  - openhl.exe `6151ab6e…16e8`; openhl-server.exe `f01a5c61…8cd4` (unchanged from RC26).
- **Contents vs RC26:** anim health probe exempts static clips (broom Ride); meshevict warm-up hold
  during the initial load (+ one vram.rs parameter).
- **Headless, all PASS:** suites client 600, server 193, shared 91, hlassets 130 (+1, +9); rc-gate 6/6
  (`gate-rc26b`, colliders 41,877); smoke test PASS (bundle unchanged); export 0 findings (1,500 files).
- **render-136** (release-run short gate, `testqueue\results\render-136.md`, scripts `tester\r136`):
  smoke PASS; R1 broom frozen 0 in flight PASS; R3 no pool cut while candidates remain PASS.
  Watches: LOCAL BroomFly lines on the long flight route (pre-existing, same in RC26 X1B); FLY in-flight
  VRAM step +1042 MiB (peak 6.26 GB); **transit.rs gate give-up not sticky** → R3 spawn held to the
  180 s cap (fix: count `given_up` in `ok`).
- **Disk hygiene:** `gate-rc26`, `srvsmoke-rc26` and homes `tester\h136_c`/`h136_s` deleted; m13 intact
  (10,696 files); C: 138 GB free. `tester\h135_c` (GPU-loss crash file) kept.

## RC27 (2026-10-13): staged, gate PASS, render-137 GO with watches
- RC26b set aside as `0.1.0.RC26b-31ad672a9b59`. Freeze 14:31:09Z, released as
  `FREEZE.lock.released-rc27-1044`; incremental build (no clean), 0 post-freeze changes.
- **Bundle:** `scratch\release\0.1.0` = `0.1.0+3e7465318f60`, build start 14:38:39Z, 358 properties.
  - openhl.exe `c1086573…6336`; openhl-server.exe `f01a5c61…8cd4` (unchanged since RC26).
- **Contents vs RC26b:** only `crates/client/src/transit.rs`. A gate that has given up stays ok, and
  a gate that passed then regressed is stall-tracked again (gives up after 10 s). This fixes
  render-136 W2. Tests: `transit::gate_tests` (+3).
- **Headless, all PASS:** suites client 603, server 193, shared 91, hlassets 130 (+1, +9); rc-gate 6/6
  (`gate-rc27`, colliders 41,877); smoke test PASS (bundle unchanged, 2 plugins); export 0 findings
  (1,500 files).
- **render-137** (release-run short gate, `testqueue\results\render-137.md`, scripts `tester\r137`):
  - smoke PASS;
  - **R3 low-VRAM spawn released at 26.1 s** (RC26b: 180.3 s cap); FLY 24.8 s; fresh-home first
    spawn 54.4 s (textures regressed and then gave up, as designed);
  - R3 flight: sprint p95 wavg 34.1, turbo 31.0 ms;
  - no pool cut while candidates remain; broom frozen 0 in every case.
  - **Watches:**
    - the pre-existing 10 LOCAL BroomFly lines on the long flight;
    - **new:** one 17.8 s client main-thread stall in FLY. The guard's nvidia-smi blocked at the same
      time while the CPU-only server ran normally, and there was no TDR event. It looks like a
      GPU-driver or system stall; R3 on the same route had none.
- **Disk hygiene:** `gate-rc26b`, `srvsmoke-rc26b`, the export copy and homes `tester\h137_c`/`h137_s`
  deleted (h136_* were already gone); m13 intact (10,696 files); C: 133 GB free. `tester\h135_c`
  (GPU-loss crash file) kept.

## RC28 (2026-10-13): staged, headless PASS, render-138 NO-GO (smoke crash watch)
- RC27 is set aside as `0.1.0.RC27-3e7465318f60`. Freeze from 18:36:48Z, released as
  `FREEZE.lock.released-rc28-1505`; incremental build (no clean), 0 post-freeze changes.
- **Bundle:** `scratch\release\0.1.0` = `0.1.0+c8642c8d5727`, build start 18:45:15Z, 358 properties.
  - openhl.exe `34632380…706f`; openhl-server.exe `dbb1be10…4a6f` (changed: doors).
- **Contents vs RC27:**
  - A: fidget cut on move and animhealth static-trunk exemption;
  - B: frameless door +90° closed pose on client and server, and no drawing of `_COL` proxies;
  - C: atmosphere transmittance on the character sun and foliage (vendor `pbr_lighting.wgsl` patch), plus
    the indoor exposure policy;
  - D: old LOD held until the new one is drawable, lodpark wake-ahead, far trees kept, fog on the main
    camera only, meshevict counter;
  - also touched: `render/postfx.rs`, `shadercheck.rs` and `sky.rs`.
- **Headless, all PASS:** suites client 613, server 193, shared 92, hlassets 130 (+1, +9); rc-gate 6/6
  (`gate-rc28`, colliders 41,877); smoke test PASS (2 plugins, bundle unchanged); export 0 findings
  (1,500 files).
- **render-138** (`testqueue\results\render-138.md`, scripts `tester\r138`):
  - **Targeted, all PASS:**
    - the North Hall locked door is closed and blocks; the Template3 door is closed;
    - the potions cauldrons draw with no grey boxes;
    - the midday Great Hall and staircase are no longer crushed (luma 144–158 vs RC27 17–46), with no
      neon hair;
    - fidget is cut on move with sliding 0;
    - fly-around: 953 handover waits and 0 reload failures;
    - forest: trees and fog present, z -1,253.
  - **Blocker:** the fresh-home smoke exited on the safety watchdog (7.1 fps over 30 s) after a 14.5 s
    main-thread stall at broom mount with nvidia-smi blocked (driver 5960/6893 MiB). RC27 on the same flow
    the same day was clean. One more 12.3 s RC28 stall (ROOF28D) didn't trip it. The class is
    pre-existing (RC27 FLY 17.8 s, RC26b 28 s), but the root cause is unproven.
  - **Lesson:** never run the GPU smoke while `cargo test` or the rc-gate is still running. Run 1 was
    starved and is invalid.
  - **Watches:**
    - **new**, forest canopy whiteout: `meter.rs` `track_indoors` still treats canopy as indoors, and the
      EV100 6 clamp blows daylight white for 2–3 s (fix: the same canopy exclusion as `heightfog.rs`);
    - a Black Lake void under forced eviction and shed (no like-for-like RC27 comparison);
    - the North Hall basement washed out (pre-existing).
- **Disk:** C: 66 GB free. Gate dirs, `export\rc28` and homes `h138*` are kept, and `objfix_home`/`lit3_*`
  are deleted only after a GO.

## RC29 (2026-10-13): staged, gate PASS, render-140 GO with watches
- RC28 is set aside as `0.1.0.RC28-c8642c8d5727-notshipped`. Freeze from 21:12:52Z, released as
  `FREEZE.lock.released-rc29-1727`; incremental build (no clean, 14 min), 0 post-freeze changes.
- **Bundle:** `scratch\release\0.1.0` = `0.1.0+21140c28226e`, build start 21:27:08Z, 358 properties.
  - openhl.exe `0883349a…09df`; openhl-server.exe `109e6f8d…fc91`.
- **Contents vs RC28:**
  - `safety.rs`: the watchdog is stall-tolerant;
  - persistent wgpu pipeline cache (`OPENHL_HOME\cache\gpu`, switch `OPENHL_PIPELINE_CACHE`) and
    pipeline compile timing (vendor `bevy_render` `pipeline_cache.rs`);
  - `meter.rs`: area-context indoors, the broom always counts as outdoors, and the cover-only lift is capped at 1 stop;
  - `world/areas.rs`: on a broom the exterior is never hidden and terrain is never paused;
  - `render/vram.rs`: low-memory shed exit, lever ceiling, flap guard and UE pool semantics;
  - the parity work (`OPENHL_PACKED_VERTICES`, `OPENHL_SHADOW_PARITY`, `OPENHL_LAZY_SPOT_RESERVE`) ships
    default-OFF and was not enabled in the gate.
- **Headless, all PASS:**
  - suites: client 631, server 193, shared 92, hlassets 130 (+1, +9);
  - rc-gate 6/6 (`gate-rc29`, colliders 41,877);
  - smoke test PASS (2 plugins, bundle unchanged);
  - export: 0 findings (1,502 files).
  - GPU runs started only after the compile and rc-gate had finished.
- **render-140** (`testqueue\results\render-140.md`, scripts `tester\r140`): **GO.**
  - Crash watch is clean in all 4 runs: no stall over 3 s after join and no watchdog exit. The only
    stalls were at load time (16.7 s, before join).
  - A warm second run seeded the pipeline cache from 45 MB, and slow compiles fell from 121 to 10.
  - Forest canopy by day: no white-out (luma ≤ 93).
  - Central-tower fly-around: at most 7 tiers hidden in flight (RC28: 674). The Black Lake and the roofs
    are present.
  - The RC28 features re-confirm: North Hall door, potions cauldrons, daytime interior with no neon hair.
  - **Watches:**
    - whole-device VRAM peak 7.40 GB in SMOKE (client 6.6 GB);
    - WARM VRAM creep of +0.9 GB;
    - midday interiors are darker than RC28 (luma 38–75) but not crushed;
    - static `forage_toadstool` rigs are counted as frozen/T-pose by animhealth (pre-existing);
    - a 0.8 s `DeepInterior` context blip on the broom at `hwi_centraltower_int`, with no tiers hidden.
- **Disk hygiene:**
  - deleted `gate-rc28`, `srvsmoke-rc28`, `export\rc28`, `tester\bin\r139` and the homes `h138*`, `h139_*`,
    `h140_*`, `objfix_home` and `lit3_*`;
  - `tester\h135_c` kept; m13 intact (10,696 files);
  - C: 118 GB free.

## RC30 (2026-10-14): staged, headless PASS, render-141 NO-GO on defaults (shard spot), GO with the vendored mesh patches off
- RC29 is set aside as `0.1.0.RC29-21140c28226e`. Freeze from 06:44:09Z, released as
  `FREEZE.lock.released-rc30-0251`; incremental build (no clean, 6 min), 0 changes during the build.
- **Bundle:** `scratch\release\0.1.0` = `0.1.0+601fb969b913`, build start 06:50:34Z, 358 properties,
  protocol `0x…0022` (unchanged: the only shared change is `weather.rs` season tables, no wire types).
  - openhl.exe `4451204b…55ff`; openhl-server.exe `60154ee9…27b4`.
- **Contents vs RC29:**
  - regional mood (`render/ppv/mood.rs`, `dnlights.rs`, areafog/postfx/meter/volfog/daynight);
  - weather lighting and the seasonal weather roll;
  - packed vertices `ue8` and far-mesh minimum 64 MiB by default;
  - the default look preset with robe;
  - the vendored mesh relocate audit/repair and compaction churn hold (ON by default, "OpenHL patch"
    with env escapes, verified);
  - the cast-gate swim message.
- **Headless, all PASS:**
  - suites: client 655, server 194, shared 94, hlassets 130 (+1, +9);
  - rc-gate 6/6 (`gate-rc30`, colliders 41,877);
  - smoke test PASS (2 plugins, bundle unchanged, `/weather` answers);
  - export: 0 findings (1,506 files).
- **render-141** (`testqueue\results\render-141.md`, scripts `tester\r141`):
  - **Pass:**
    - fresh-home smoke; crash watch clean in 3 runs;
    - client VRAM peak 6.4 GB (same as RC29);
    - lookhealth/animhealth clean;
    - Clock Tower courtyard sunlit with blue sky, no sun-off;
    - Ravenclaw stair/balcony not blown out;
    - forest by day dark and misty, at dusk moonlight shafts (98 day/night lights);
    - heavy overcast flatter than clear;
    - no-character run wears uniform plus robe.
  - **FAIL, shard spot (91.2, 4.75, -70.2):** intermittent wrong geometry (floating brick half-arches
    and translucent white domes in the castle garden). It appears in 3 of 5 RC30 sessions on defaults,
    0 of 2 with `OPENHL_RELOCATE_AUDIT=0 OPENHL_MESH_COMPACT_CHURN=0`, and not at all in RC29. The
    repair audit logs 0 mismatches, so it doesn't see the problem.
  - Per the RC30 brief, the patches go off by default. That was **not done**: after the freeze, RC31
    "overcast-2" work landed in 20 files, including the `pbr_light_textures` feature and a vendored
    volumetric_fog patch. A rebuild would carry that work, so the coordinator has to decide:
    - (a) the staged RC30 plus those two env vars in the playtest launch; or
    - (b) RC30b with the defaults flipped.
  - `look\daynightlights.json` isn't bundled. The client extracts it in the background on the first
    launch and uses it from the next.
- **Disk:** no GO yet, so the RC29 gate folders, `areamood\rc30\bin`, `research\wx` and the `rc30fix`
  bins are kept. Home `tester\h141_c` is kept for an RC30b re-check. C: 72 GB free.

## RC31 (2026-10-14): staged, headless PASS, render-142 NO-GO (shard spot not fixed by the patches being off)
- RC30 is set aside as `0.1.0.RC30-601fb969b913`. Freeze from 09:20:48Z, released as
  `FREEZE.lock.released-rc31-0532`; incremental build (10 min 44 s), 0 changes during the freeze.
- **Bundle:** `scratch\release\0.1.0` = `0.1.0+28e8cdae4c34`, protocol `0x…0022` (unchanged).
  - openhl.exe `a721fac8…68f8`; openhl-server.exe `af6b57d1…96e0`.
- **Contents:** overcast-2 (misty overcast 1.0 plus fog definitions; the cloud-shadow cookie via
  `DirectionalLightTexture`, retiring the caster; cloud overcast lighting; HeightFogContribution
  0.5; forest-only gobos with `pbr_light_textures` and `render/gobo.rs`; day/night light table v2)
  and the vendored mesh patches defaulting OFF (`rc31_defaults_are_off`).
- **Headless, all PASS:**
  - suites: client 667, server 194, shared 95, hlassets 130. They ran on the tree after the freeze
    release: one first-run failure was a test added at 05:42, which is not in RC31;
  - rc-gate 6/6;
  - smoke test PASS;
  - export 0 findings.
- **render-142** (`testqueue\results\render-142.md`, scripts `tester\r142`):
  - **Pass:**
    - smoke (join, doors, stairs, broom); crash watch clean;
    - VRAM peak 6.49 GB (RC30 6.43);
    - courtyard at clear noon unchanged;
    - Overcast, Misty and Heavy visibly greyer;
    - forest at dusk with gobos on 64 spots, no validation errors, no quit;
    - Ravenclaw balcony not blown out;
    - light-texture slots at most 2 of 8.
  - **FAIL, shard spot:** arches and domes appear in 2 of 6 default sessions and in 2 of 6 with
    `OPENHL_MESH_COMPACT=0`. Neither the vendored patches nor compaction is the cause. Next
    candidates (untested): `OPENHL_PACKED_VERTICES=0`, `OPENHL_FAR_MESH_MIN_MIB=0`,
    `OPENHL_FAR_MESH_EVICT=0`.
  - **Watches:**
    - a pink rock patch at courtyard frame `cy_f180` on the short route;
    - the client exits on "Monitor removed".
- **Disk:** NO-GO, so the RC30 gate folders and the `h142_*` homes are kept. C: has 51 GB free.

## RC32 (2026-10-14): staged, gate PASS, render-144 GO with watches
- RC31 is set aside as `0.1.0.RC31-28e8cdae4c34`. Freeze from 16:32:08Z, released as
  `FREEZE.lock.released-rc32-1254`. Build (11 min 18 s), suites, staging and export all ran under the
  freeze, with 0 source changes during it. RC33's files are dated after the release.
- **Bundle:** `scratch\release\0.1.0` = `0.1.0+6d6878aa4aff`, build start 16:54:00Z, protocol `0x…0022`
  (unchanged).
  - openhl.exe `a8dc6ffc…c89f`; openhl-server.exe `af7c5c94…9c8d`.
- **Contents:** overcast cloud-shade cookie and overcast EV; volfog light textures (vendored, approved);
  monitor guard plus surface Lost → recreate (vendored, approved); movement-freeze fix (door latch, 10 s
  door hold, gap rule, server spawn and `/tp start` on the floor); Caught notice and notification
  dedupe; F9 glitch tagger (music key moved to Shift+F11); darkening pass; Forbidden Forest moss/leaves
  blend layer (sidecar SHADING_VERSION 4) and paths following the camera.
- **Headless, all PASS:**
  - suites: client 697, server 196, shared 95, hlassets 132;
  - rc-gate 6/6. `m13` was gone, so the new old-format home is `release\old13-rc32`: a hard-link copy
    of RC31's gate home with `rt_format.txt` restamped 13. RC31's current-format home made the
    broken case a harness false-FAIL;
  - smoke test PASS;
  - export 0 findings (1,510 files).
- **render-144** (`testqueue\results\render-144.md`, scripts `tester\r144`): **GO.**
  - Smoke, doors (Ravenclaw dorms and Gryffindor common room: no freeze, 0 door-block latches), spawn and
    `/tp start` on a floor, forest without white smears, courtyard clear and overcast, night interiors
    readable, Ravenclaw balcony, F9 autopick (jsonl, shot, highlight) and Caught posted once all pass.
  - Client VRAM peak 6.1 GB (RC31 6.5 GB).
  - **Watches:** the shard spot (known); 10 s door-hold give-ups are frequent; transient flat red ground
    patches in the forest in play mode (not the blend layer: level A/B clean); a cyan doorway glow in
    the Gryffindor common room at night; the monitor guard was not exercised.

## RC33 (2026-10-14): staged, gate PASS, render-145 GO with watches
- RC32 is set aside as `0.1.0.RC32-6d6878aa4aff`. Freeze from 18:44:13Z, released as
  `FREEZE.lock.released-rc33-1457`, with 0 changes during it.
- **Bundle:** `0.1.0+f325273b8769`, build start 18:56:33Z, protocol `0x…0022`.
  - openhl.exe `6dbba4bc…67ab`; openhl-server.exe `f4168f7f…01f1`.
- **Contents:** regional mood blending (areafog, mood, volfog, groundfog, weather, postfx,
  weather/lighting), with the switches `OPENHL_HL_VOLFOG_DISTANCE`, `OPENHL_HL_BOOL_BLEND`,
  `OPENHL_REGIONAL_VOLFOG_RAMP`, `OPENHL_INDOORS_FILTER` and `OPENHL_GROUNDFOG_WEATHER` (all on).
- **Headless, all PASS:** suites client 703, server 196, shared 95, hlassets 132; rc-gate 6/6 on
  `old13-rc32`; smoke test; export 0 findings.
- **render-145:** **GO.** The RC32 checks all pass again.
  - Forest frame time: ground fog at 500 m vs 60 m is not measurable (mean 14.1 vs 14.2 ms, p99 29 vs
    31 ms, `--novsync`).
  - **Watches:**
    - a blue haze in the Gryffindor common room at night in play mode (not reproduced in level mode by
      RC32 vs RC33 or by any switch);
    - flat red patches on the forest floor (play mode only);
    - the shard spot (known).

## RC34 (2026-10-14): staged, gate PASS, render-146 GO
- RC33 is set aside as `0.1.0.RC33-f325273b8769` (this is the build the coordinator staged for the
  owner). `0.1.0` = RC34 `0.1.0+d01da20b835d`.
  - openhl.exe `3ddd715d…5b6c`; openhl-server.exe `01758cf6…67bb7`.
  - Freeze released as `FREEZE.lock.released-rc34-1702`, 0 changes during it.
- **Contents:** per-instance lamp/candle day/night emissive switch (`OPENHL_LAMP_SWITCH=0` = RC33).
- **Headless PASS:** suites client 708, server 196, shared 95, hlassets 132; rc-gate 6/6; smoke test;
  export 0 findings.
- **render-146:**
  - noon corridor lanterns are dark;
  - night matches RC33 (mean pixel difference ≤ 0.5);
  - no frame-time regression, though the first launch hitches once while the pipelines recompile;
  - tier merge intact (about 1,520 merged translucent parts; 477–493 lamp parts per instance).

## RC36 (2026-10-15): staged, gate PASS except one release-only unit test, render-148 GO
- RC35 is set aside as `0.1.0.RC35-323fa538ea09`. `0.1.0` = RC36 `0.1.0+e225fc39766c`.
  - openhl.exe `bcb8598b…dfd0`; openhl-server.exe `b3e5a6d1…12a8`. Protocol `0x…0022` (unchanged).
  - Freeze released as `FREEZE.lock.released-rc36-2346`. `world/levelfx.rs` was written 56 s into the freeze
    (an in-flight edit); the build and the stage's source hash both include it.
- **Contents:** freeze fix (vendored pipeline-cache concurrency cap 2 + idle save, warm-up slow-first,
  load-screen warm-up backlog wait, `stalldump.rs`); level VFX layer (`OPENHL_LEVEL_VFX=0`); trees fix
  (parked parts keep their world position, `OPENHL_PARKED_GLOBAL_TF=0`) and the off-by-default tree census.
- **Headless:** rc-gate 6/6; smoke test; export 0 findings; suites server 196, shared 95, hlassets 145 PASS.
  Client 732/733: `stalldump::tests::samples_a_blocked_thread` fails in release, because identical-code
  folding names the closure frame wrongly. The unwind itself works.
- **render-148** (`testqueue\results\render-148.md`, scripts `tester\r148`, about 7.5 min GPU):
  - smoke PASS;
  - cold-pipeline load: worst frame after placement 583 ms, with no stall dump;
  - forest: 08:00 mean 11.6 ms, 22:00 mean 12.15 ms (RC35 15.95), and fireflies visible;
  - trees present at the end of the owner's route.

## RC37 (2026-10-15): staged, headless PASS, render-149 NO-GO on defaults (red Cascade impact shards)
- RC36 is set aside as `0.1.0.RC36-e225fc39766c`. `0.1.0` = RC37 `0.1.0+2b1ab76dc776`, build start 10:35:12Z, **protocol `0x…0024`**
  (client and server `--version` agree). openhl.exe `e00594b3…00a1`; openhl-server.exe `8159bcf6…4e41`.
  - Freeze from 10:28:27Z, released as `FREEZE.lock.released-rc37-0646`. The only change during it was `docs/properties`
    regenerated by the release agent (README index counts plus `combat.unforgivables_unlocked`: 444 properties in 26 namespaces).
- **Contents:** Cascade particle runtime and waterfalls (`LEVEL_VFX_VERSION` 2, `OPENHL_CASCADE=0`); spell VFX/SFX fidelity
  (`OPENHL_SPELLVFX_STAGE_LIFETIME`, `OPENHL_SPELLVFX_CASCADE`, `OPENHL_SFX_WWISE_ACTIONS`, `OPENHL_CASCADE_LOCATION_EMITTER`);
  spell gameplay for every spell (`OPENHL_STATUS_ANIMS=0`, Unforgivables locked); enemy AI rewrite and combat barks
  (`OPENHL_ENEMY_AI=legacy`, `OPENHL_COMBAT_BARKS=0`); stalldump test fix.
- **Headless, all PASS:** suites client 749, server 217, shared 104, hlassets 147 (the stalldump test now passes in release);
  rc-gate 6/6 on `old13-rc32`; smoke test; export 0 findings (1,529 files).
- **render-149** (`testqueue\results\render-149.md`, scripts `tester\r149`): smoke PASS, fight/telegraphs/barks PASS, Incendio
  PASS, caster clean after a Protego release, play-mode waterfall PASS. **Blocker:** red flat shards about 3–5 s after the Cascade
  impacts `P_Levioso_Impact` / `VFX_P_Accio_Impact_Terrain`. **Watches:** an enemy shield dome orphaned by `/killenemies`; fight
  frame time 1.46x baseline (p99 92 ms) while moving. Levioso float and Accio pull are not verified (harness aim).
  - Level mode needs `OPENHL_LEVEL_SPELLVFX=1` before any level VFX play.

## RC38 (2026-10-15): staged, headless PASS, render-150 green except (c) combat frame time
- RC37 is set aside as `0.1.0.RC37-2b1ab76dc776`. `0.1.0` = RC38 `0.1.0+377209530802`, build start 15:34:10Z, protocol `0x…0024`
  (client and server `--version` agree). openhl.exe `dcf6e5f9…d903`; openhl-server.exe `174acd1f…8c04`.
  - Freeze from 15:26:34Z, released as `FREEZE.lock.released-rc38-1150`, with no source changes during it. `docs/properties`
    was already current (469 properties in 26 namespaces).
- **Contents:** the red-flash fix (vendored bevy_pbr `cluster/gpu.rs` + `decal/clustered.rs`: GPU clustering skips light-texture
  decals; `OPENHL_GPU_LIGHT_TEXTURE_DECALS=1` restores stock); shield/status VFX end when their owner despawns
  (`OPENHL_SPELLVFX_OWNER_END=0`) plus the bot's `castenemy`; spell fidelity (Transformation, Imperius aura, Arresto dilation,
  Descendo, wand glow, camera shakes, Wwise volume/pitch); SkinFX (`OPENHL_SKINFX=0`); Cascade ribbons (`OPENHL_CASCADE_RIBBON=0`);
  enemy AI extras and `creature_fx.rs` (`OPENHL_CREATURE_FX=0`).
- **Headless, all PASS:** suites client 771, server 229, shared 106, hlassets 152; rc-gate 6/6 on `old13-rc32`; smoke test; export 0 findings
  (1,534 files).
- **render-150** (`testqueue\results\render-150.md`, scripts `tester\r150`, 7.5 min GPU):
  - smoke PASS;
  - redbisect forest repro 0/63 red frames; no shards after Levioso or Accio;
  - enemies counter and apparate; Levioso floats and holds; Glacius SkinFX shows (over-bright);
  - killed enemies' shields are gone within 2.3 s; the caster is clean.
  - **Watch (c):** combat mean 20.7 ms vs RC37's 16.7 (hitches while streaming tiers; spell VFX draw is 0.24 ms). One gla_1 frame is
    dark under a breaking shield.
