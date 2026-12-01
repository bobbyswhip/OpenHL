# Content packs: design (2026-12-01; approved with the recommended answers; implemented, see "As built")

**Owner direction (governing).** "Make a way for servers to add their own models/content/music/etc,
in a secure way so clients connecting don't have to worry about what servers have in their custom
data: no executables, no PDFs, nothing that can be an attack vector, only realistic game assets
[...] similar to how Minecraft servers accomplish this. People can play servers which have custom
content and it will load when the game opens without custom downloads. Make sure servers can never
perform exploits/RCE on clients."

**What this changes.** The approved plugin design says no asset bytes cross the wire and clients
download no assets (`docs/design/plugins.md:1600-1611`, `:72-74`). This design replaces that rule
for one narrow channel: a server may ship a **content pack** of four asset kinds, which the client
validates, rebuilds into its own canonical form and plays under client-side budgets. Plugins still
never get Hogwarts Legacy asset bytes (`plugins.md:1650-1651`), and clients still never run server
code.

Contents: 1 Pack and allow-list · 2 Content disarm · 3 Manifest, transport, cache · 4 Limits and
consent · 5 Using content in the world · 6 Runtime budgets · 7 Host workflow · 8 Shared validator
and tests · 9 Threats · 10 Phasing · 11 Open questions · 12 As built.

---

## 1. What a pack is and what it can contain

A pack is a set of assets one server serves, described by a JSON manifest. One pack per server in
v1 (one-line reason: one prompt, one size, one cache decision).

### 1.1 The allow-list

Exactly four kinds. Each has one container format and one pure-Rust decoder that is already in
`Cargo.lock`. **No new dependency** is added to any shipped binary.

| Kind | Format | Decoder (Cargo.lock) | Already reaches the client today via |
|---|---|---|---|
| `image` | PNG | `png` 0.18.1 (+ `fdeflate` 0.3.7, `miniz_oxide`) | `image` 0.25.10 under `bevy_image` (`crates/client/Cargo.toml:50` `png` feature) |
| `sound` | Ogg Vorbis | `symphonia-codec-vorbis` 0.6.1, fed by OpenHL's own strict Ogg page walk | `kira` 0.12.5, which plays every HL sound through it (`crates/client/Cargo.toml:82`, `audio/engine.rs:666`) |
| `music` | Ogg Vorbis | same as `sound` | same |
| `model` | binary glTF 2.0 (`.glb`) | `serde_json` into OpenHL's own glTF structs + OpenHL's own GLB chunk and accessor reader | `gltf` 1.4.1 in `shared` (`crates/shared/Cargo.toml:30`) |

Plus one non-file kind, **definition data**, which exists only as typed fields of a manifest entry
(§3.1): a model's collision mode and its validated bounds. There is no free-form data, no scripts
and no config blobs.

Decisions on the decoders:

- **symphonia for audio, not lewton.** Validation decodes with the same code that plays the sound
  (kira), so "validated" means "the playback decoder already accepted every packet once".
- **Own glTF structs, not `gltf::import`, `bevy_gltf` or `gltf-json`.** `import` resolves URIs
  from disk, and the Bevy loader goes through the asset server's path resolution and supports
  extensions we don't want. `gltf-json`'s extension fields exist only under cargo features that
  feature unification turns on from `bevy_gltf` in the client build but not in the server build, so
  the two could disagree about one file (implementation finding). We parse the JSON tree into our
  own serde structs and read every accessor ourselves with explicit bounds checks.
- **`png` directly, not `image` or `Image::from_buffer`.** `image` guesses formats; we want PNG or
  nothing. Pack bytes never reach `bevy_image`, `ktx2` or `ruzstd` (the accepted `ruzstd`
  advisory is justified by "decodes only local KTX2 files", `.github/workflows/ci.yml:65`; this
  design keeps that true).
- **Unsafe/FFI exposure.** All four decoders are pure Rust with no FFI. The `packs` crate itself is
  `#![forbid(unsafe_code)]`. The decoders' own `unsafe` counts are recorded by the implementation
  step (`cargo geiger` on `-p packs`) and re-checked on every decoder version bump; a decoder
  that grows FFI is a blocker.

### 1.2 Hard limits (validator constants; same on client and server)

| Kind | Limits |
|---|---|
| `image` (UI icon, prop texture) | File ≤ 8 MiB. Width and height 1..=2048 (UI use ≤ 1024, `plugins.md:1409-1410`). Pixels ≤ 4 Mpx. Any PNG colour type and bit depth, expanded to RGBA8. Interlaced allowed. **No APNG** (`acTL` present → reject). Text, ICC and other ancillary chunks are skipped unread and never kept. The decoder's allocation limit is set to the declared size, checked *before* inflating. |
| `sound` | File ≤ 4 MiB. ≤ 30 s. 1 or 2 channels. Sample rate 22050, 24000, 32000, 44100 or 48000. |
| `music` | File ≤ 16 MiB. ≤ 600 s. Channels and rates as `sound`. |
| `model` | File ≤ 32 MiB. JSON chunk ≤ 2 MiB, exactly one BIN chunk, no other chunks. Nodes ≤ 512, depth ≤ 16, no cycles. Meshes ≤ 128. Primitives ≤ 128 (one draw each). Vertices ≤ 250 000 and triangles ≤ 250 000 **after** node instancing. Materials ≤ 32. Embedded images ≤ 8, ≤ 16 Mpx together, each under the `image` rules. Any accessor ≤ 1 048 576 elements. All positions within ±128 m after node transforms. |
| Pack | Entries ≤ 1024. Manifest ≤ 256 KiB. Total ≤ 2 GiB (hard ceiling; the player's cap is lower, §4). |

### 1.3 Model details (v1 is static props)

- **Allowed:** triangle-list primitives (mode 4) with `POSITION` and `NORMAL` (required: "export
  with normals"), optional `TEXCOORD_0`; indexed or not; PBR metallic-roughness materials (base
  colour, metallic, roughness, normal, occlusion, emissive textures and factors), `alphaMode`
  OPAQUE / MASK / BLEND, `alphaCutoff`, `doubleSided`; samplers (filters, wrap modes); node TRS or
  affine matrices.
- **Extensions:** honoured: `KHR_mesh_quantization` (normalised integer attributes, dequantised to
  f32), `KHR_materials_unlit`, `KHR_materials_emissive_strength`. Anything else listed in
  `extensionsRequired` → reject. Anything else only in `extensionsUsed` is ignored and `pack check`
  warns (one-line reason: Blender adds `KHR_materials_specular` and friends; rejecting them would
  make every export fail, and the canonical writer never emits them anyway).
- **Rejected:** any `uri` on a buffer or image (including `data:` URIs: one-line reason: the BIN
  chunk is the only byte source we need); images that are not `image/png` in a bufferView; sparse
  accessors (abuse vector, unused by static props); skins, animations and morph targets (they would
  silently not animate); point, line, strip and fan modes; Draco, meshopt, BasisU, WebP (native or
  complex decoders, or decompression bombs).
- **Dropped silently:** names, `extras`, `asset.generator`, cameras, lights (`KHR_lights_punctual`
  is later).
- **Accessor rules:** component type and element type must match the attribute's spec table;
  `byteOffset + (count-1)*stride + elementSize ≤ bufferView.byteLength` and the view inside the BIN
  chunk; `byteStride` a multiple of 4 in 4..=252; every index `< vertex count`; index count a
  multiple of 3; every float finite; normals non-zero (normalised on rebuild); UVs within ±1024;
  node matrices finite with non-zero scale ≤ 1000.

### 1.4 Excluded, with the reason

| Excluded | Why |
|---|---|
| Native code, WASM, scripts, any interpreted data | The owner's rule; clients never run server code (`plugins.md:1652-1653`). |
| Shaders, WGSL, materials with custom code | GPU code is code. Materials map to `StandardMaterial` parameters only. |
| Archives (zip, 7z, tar) | Path traversal and bombs; transport fetches files one by one by hash (§3.2). |
| Documents (PDF, HTML, SVG) | Interpreters with scripting, external references and long CVE histories. |
| Fonts | Font parsers are a classic exploit surface (hinting VMs, table parsing) and Bevy's text stack (`swash`, `skrifa` in the lock) would parse them; custom glyphs also make UI spoofing easy. HL's own fonts are enough. Not planned. |
| Video | No pure-Rust decoders worth trusting at this size; large; little gameplay value. |
| JPEG, WebP, KTX2, DDS, BasisU | One format per kind. PNG covers icons and textures. |
| WAV, FLAC, MP3, Opus | One format per kind. Vorbis is what kira already plays. |
| FBX, OBJ, glTF with external files | One format per kind; `.glb` is self-contained. |

**Polyglots and trailing data.** Every format must start at byte 0 and end exactly at its last
structure: PNG must end at `IEND`'s CRC; a GLB header's length must equal the file size and its
chunks must tile the file exactly; Ogg pages must tile the file exactly with valid CRCs, one serial
number, BOS first and EOS last (OpenHL's own strict page walk runs before symphonia, which would
otherwise resync over junk). Any byte left over → reject. Polyglots therefore fail; and since only
client-built bytes go downstream (§2), a polyglot that somehow passed would still never reach
another parser.

---

## 2. Content disarm

The client never hands a server's bytes to the engine. Every asset goes **parse strictly → check
every limit → rebuild into OpenHL's canonical form**. The GPU, the audio device and the cache only
ever see bytes the client produced.

### 2.1 Canonical forms

All canonical files start with a 16-byte header: magic `OHLP`, `DISARM_VERSION: u16`, kind `u8`,
reserved, payload length `u64`. Little-endian throughout.

| Kind | Canonical form | Loaded by |
|---|---|---|
| `image` | A **client-encoded** PNG: IHDR (RGBA8, non-interlaced), one IDAT, IEND, nothing else. | `packs::image::load_canonical` → `Image::new(Extent3d, Rgba8UnormSrgb, …)` built directly from the decoded rows. Mips generated by the client (box filter). Never `Image::from_buffer`. |
| `sound` | Raw PCM: rate `u32`, channels `u8`, frames `u32`, then interleaved `i16`. | `kira::StaticSoundData { frames, sample_rate, … }` (the constructor `engine.rs:752` already uses in tests). No decoder runs at play time. |
| `music` | A **client-written** Ogg Vorbis stream: identification header rebuilt from the validated parameters, an empty comment header (vendor `OpenHL`), the validated setup header, then the audio packets re-paged by OpenHL with recomputed granule positions (OpenHL's own ~100-line page writer, the mirror of its strict page walk; the `ogg` crate is not needed). | `kira::StreamingSoundData` (as HL music, `engine.rs:666`). |
| `model` | `OHLM`: bounds, then per primitive: material index, `u32` counts, positions `f32×3`, normals `f32×3`, uv0 `f32×2` (zero when absent), `u32` indices; then materials (factors, alpha mode, double-sided, texture slots as indices into its own image list); then its images, each a canonical `image`. The node tree is flattened into model space. | `Mesh::new(TriangleList)` + `Assets<Mesh>::add`, tangents via Bevy's `generate_tangents` when a normal map is present; `StandardMaterial` from the factors. Never the asset server, never `bevy_gltf`. |

**Honest note on music.** Re-encoding Vorbis needs an encoder, and the only real one is libvorbis
(C, FFI). So music is *remuxed*, not re-encoded: the container, headers and framing are
client-made, but the codec packets are the server's, after a complete validating decode by the
exact decoder that will play them. Sounds (≤ 30 s) are fully decoded to PCM, so nothing of the
server's reaches playback.

### 2.2 Validation is total

- Any error in an asset rejects **that asset**: no partially decoded image, no "first 200
  primitives". It is replaced by its fallback (§5.6).
- The **whole pack** is rejected when: the manifest fails to parse or breaks a rule; the pack's
  total exceeds the player's cap and the player declines; or the manifest hash at join doesn't
  match the one downloaded (§3.4).
- On the **server**, any rejected file disables the whole pack (the host must fix it; §7).
- Validation runs on one worker thread at below-normal priority, inside `catch_unwind` (the release
  build unwinds: `crates/client/src/main.rs:431`), with every size checked before its allocation,
  every tree walk iterative and depth-bounded (a stack overflow can't be caught), and a 30 s
  deadline per asset after which the asset is rejected (§9 discusses the residual risk).

---

## 3. Manifest, transport and cache

### 3.1 Manifest

Built by the server at start from `packs/<id>/` (§7) and served byte-for-byte as built.

```json
{
  "format": 1,
  "validator": 1,
  "id": "hogsmeade-fair",
  "version": "1.2.0",
  "bytes": 88412345,
  "entries": [
    { "name": "fair/carousel", "kind": "model", "sha256": "9f2c…", "size": 4182016,
      "bounds": [[-3.1, 0.0, -3.1], [3.1, 6.4, 3.1]], "collision": "box" },
    { "name": "fair/theme", "kind": "music", "sha256": "41aa…", "size": 6120448 },
    { "name": "fair/ticket", "kind": "image", "sha256": "07be…", "size": 22811 }
  ]
}
```

- **Entries are sorted by `name`.** An entry's position is its **pack index** (`u16`), which is
  what goes on the wire (§5). Strings never cross the netcode.
- **Pack id:** `^[a-z0-9][a-z0-9-]{0,47}$` (the plugin id rule, `crates/plugin-host/src/manifest.rs:166-168`).
- **Logical names:** `^[a-z0-9][a-z0-9_-]{0,31}(/[a-z0-9][a-z0-9_-]{0,31}){0,3}$`. Names are
  lookup keys for plugins and `pack.toml`. They are **never** used as file names on the client.
- `sha256` is lowercase hex of the original file. `size` is its exact byte length. `bounds` and
  `collision` are computed by the server's validator from the model itself, never written by
  hand; the client recomputes `bounds` when it disarms the model and rejects the model on mismatch.
- `version` is display text (≤ 32 chars). `validator` is the server's `DISARM_VERSION`, logged only.
- Unknown keys → reject (`deny_unknown_fields`, as plugin manifests do, `manifest.rs:17`). An entry
  with an unknown `kind` (a newer server) is skipped and logged; the rest of the pack loads.

### 3.2 Transport

Over the server's existing account API: hand-rolled HTTP/1.1 over TLS, one request per connection
(`crates/server/src/auth/http.rs:1-5`), certificate pinned by SHA-256 with trust-on-first-use
(`crates/shared/src/account.rs:6-12`).

| Method | Path | Answer |
|---|---|---|
| GET | `/v1/health` | `ServerInfo` gains `pack: Option<PackInfo { id, version, bytes, required, sha256 }>` (`account.rs:155-186`; `serde(default)`, so older clients ignore it) |
| GET | `/v1/pack` | The manifest JSON (≤ 256 KiB: under the client's 1 MiB cap, `account.rs:36`) |
| GET | `/v1/pack/<sha256>` | The raw file, `application/octet-stream`; `Range: bytes=N-` → 206 with `Content-Range` |

- **The server resolves a hash, never a path.** `<sha256>` must be 64 lowercase hex characters and
  an exact key of the in-memory table built at start. Anything else is 404.
- **Unauthenticated, no Bearer.** The pack is public to anyone who can join; it lets the launcher
  fetch before sign-in, and blob requests can't be tied to an account beyond the IP the server
  already has.
- **Server side:** blobs stream from disk in 64 KiB chunks (today's handler buffers the whole JSON
  body and always sends `application/json`, `http.rs:148-151`, so blob serving is a second, small
  writer). Downloads get their own limits so they can't starve sign-ins, which share the 64
  connections and the per-IP bucket (`http.rs:48-51`, `auth/limit.rs:14-15`): at most 16 blob
  connections at once and 4 per IP, a separate per-IP bucket (burst 64, 8/s), and a connection
  is dropped below 16 KiB/s after the first 30 s. The file's size and mtime are re-checked on
  every serve; a file changed since start answers 503 (restart to republish).
- **Client side:** a new `AccountClient::download(path, offset, expected_len, sink)` in
  `shared::account`, using the same pin verifier as `request_timed` (`account.rs:456-517`): connect
  timeout 6 s, idle read timeout 20 s (`account.rs:468-471`), `Content-Length` mandatory and equal
  to `expected_len - offset`, bytes streamed to a temp file while hashing, abort at the first byte
  past `expected_len` or past the pack total, the same 16 KiB/s floor. **No redirects:** the client
  is a raw HTTP client, so any 3xx is an error. **No other hosts.** 4 downloads in parallel. One
  resume attempt (`Range`) per blob, then that blob fails. A finished blob whose SHA-256 differs is
  deleted and counts as failed.
- **External CDNs: no in v1.** Content addressing would keep integrity on any host, but a CDN learns
  every player's IP and which server they play, and the pinned-TLS rule would no longer cover the
  bytes. Later, if hosts need it: an opt-in mirror list in the manifest, hash-verified, shown in the
  consent prompt as "from <host>".

### 3.3 Client cache

- **Location:** `<openhl_home>/packs/` (`%LOCALAPPDATA%\OpenHL\packs`, `crates/hlassets/src/locate.rs:33-45`),
  beside the HL cache, not inside a per-build folder (`locate.rs:232-238`), so an HL update doesn't
  throw packs away.
- **Content-addressed, disarmed form only.** File name = hex SHA-256 of
  `"openhl-pack" ‖ DISARM_VERSION ‖ kind ‖ original_sha256`, in a two-hex-character subfolder, with
  a fixed extension per kind (`.ohli`, `.ohls`, `.ohlm`, `.ogg`). Server strings never name a file,
  so path traversal is impossible by construction. Original (undisarmed) bytes are deleted as soon
  as they are disarmed.
- **Index:** `packs/index.json`: per key the kind, size, disarmed SHA-256, last use and the set of
  servers (SHA-256 of their certificate fingerprint) that served it. Written atomically.
- **Fetch once per server, store once.** A blob already in the cache is reused only if *this*
  server is in its server set; otherwise it is downloaded again (and deduplicated on disk). One-line
  reason: otherwise a server could probe "did this player fetch blob X elsewhere" by watching which
  hashes it is asked for.
- **Atomic writes:** write `tmp/<random>.part`, `fsync`, rename into place (the pattern of
  `hlassets::export::world::write_atomic`, `crates/hlassets/src/export/world.rs:375`).
- **Verified on every load:** size equals the index; SHA-256 equals the recorded disarmed hash;
  header magic, `DISARM_VERSION` and kind match; the canonical parser re-checks every limit. Any
  failure deletes the entry and the asset is fetched again next join.
- **Size cap:** 4 GiB, LRU eviction; entries of the pack in use are never evicted. Settings has one
  button, "Clear downloaded content".
- **Never executed:** the cache holds data files only; nothing in it is ever opened by the OS shell
  or passed to another program.

### 3.4 Binding the pack to the session

At join the server sends `PackSync { sha256 }` (the manifest hash) before any pack reference. The
client compares it with the SHA-256 of the manifest bytes it downloaded. Mismatch, or a second
`PackSync` with a different hash during the session → the client treats the session as "no pack"
(fallbacks only) and logs it. The pack is built once at server start; it cannot change without a
restart, which is a new session.

---

## 4. Limits and consent

### 4.1 Player settings

One new setting in `Settings` (`crates/client/src/launcher/settings.rs:91-124`):
`custom_content: Ask | Always | Never`, default **Ask**.

| Setting | Optional pack | Required pack |
|---|---|---|
| Ask | Prompt before joining | Prompt; declining cancels the join |
| Always | No prompt up to 1 GiB per pack; above it, prompt | Same |
| Never | Join with fallbacks, no prompt | Can't join: "Needs custom content" |

- The answer is remembered per server (certificate fingerprint) until the pack id changes or the
  download grows past 1 GiB.
- Only what isn't cached-from-this-server counts toward the size shown.

### 4.2 Required vs optional

`packs.required` (server property, §7.3). The client sends the manifest hash it loaded in
`ConnectRequest.pack` (`account.rs:296-306`); a required-pack server answers a missing or wrong hash
with a 409 "This server needs its custom content." Required is a UX gate, not a security boundary
(a modified client can lie), and it never removes fallbacks.

### 4.3 What the player sees

Design rule: one line, one choice, no helper text.

- **Prompt** (launcher confirm, before the loading screen): title `<Server name>`, body
  `Custom content · 84 MB`, buttons **Download** / **Play without** (required: **Download** /
  **Cancel**).
- **Server list detail panel:** the pack size next to the player count. Nothing is fetched while
  browsing.
- **Loading screen:** downloads and disarm run in parallel with world streaming after
  `Request::Play` sets `GameState::Loading` (`crates/client/src/launcher/frontend.rs:1427-1447`).
  While content is the slowest thing, the stage line reads `Server content 41%`.
- **Bounded wait:** an optional pack holds the loading screen at most **20 s** after the world is
  ready (`loadscreen.rs` gates, `crates/client/src/loadscreen.rs:10-19`). Then the player enters;
  the rest finishes in the background and assets appear when ready (props swap from fallback box,
  music starts on its next request). A required pack holds until done, with **Cancel** always
  shown.
- **Failure:** optional: one toast in game, `Server content unavailable`. Required: one line on the
  loading screen, `Couldn't download server content.`, with **Try again** / **Back** (the
  `Fail` / `FailAction` pattern, `launcher/flow.rs:80-144`). Reasons go to the log only.

---

## 5. Using content in the world

Assets do nothing on their own. The server drives every use through data: a few protocol messages
and a small plugin interface. Every use names an asset by pack index; an index the client doesn't
have (declined, failed, rejected, unknown kind) falls back.

### 5.1 Overrides of stock content: later, not v1

Replacing a stock HL sound, texture or music cue is **v2**. Reasons: HL identities are huge and
path-shaped (a bounded allow-list of override slots is real design work); texture overrides
collide with `texstream`/`hlmaterial`; and a UI texture override could imitate launcher or system
UI. v2 proposal: an allow-list of override slots (music cues by region, ambient beds), never UI.

### 5.2 Plugin interface: a sibling WIT package, not a 0.1 edit

`openhl:plugin@0.1.0` is frozen (`crates/plugin-api/wit/plugin.wit:15-19`, `plugins.md:2088-2089`)
and WIT 0.2 isn't started (`plugins.md:2783`). So packs add a **new package**
`openhl:packs@0.1.0` in `crates/plugin-api/wit-packs/packs.wit`, and a world `plugin-packs` that
`include`s `openhl:plugin/plugin@0.1.0` and imports `packs`. The host adds the `packs` interface to
the same linker; 0.1 guests don't import it and instantiate as today; a packs guest still declares
`api = "0.1"`. Phase-3 day 1 probes this with wasmtime 49 before anything else (fallback if the
probe fails: ship `packs` as part of the 0.2 world).

```wit
package openhl:packs@0.1.0;

interface packs {
    use openhl:plugin/types@0.1.0.{vec3, entity-id, error};
    use openhl:plugin/host@0.1.0.{target};

    /// A logical name from the pack (`fair/theme`); the host resolves it to the pack index.
    type asset = string;
    record quat { x: f32, y: f32, z: f32, w: f32 }

    record sound-opts { volume-db: f32, pitch: f32, max-distance: f32, looped: bool }
    /// Positional when `at` or `follow` is set, else 2D. Returns a handle for stop-sound.
    /// cap: packs.audio (target all/zone: also ui.broadcast)
    play-sound: func(to: target, sound: asset, at: option<vec3>, follow: option<entity-id>, opts: sound-opts) -> result<u32, error>;
    stop-sound: func(to: target, handle: u32, fade-ms: u32);
    /// Replaces HL's music for the target until stop-music. cap: packs.audio
    play-music: func(to: target, track: asset, fade-ms: u32, looped: bool) -> result<_, error>;
    stop-music: func(to: target, fade-ms: u32);

    /// A static prop, replicated by distance. `texture` replaces every material's base colour
    /// texture. `collide` uses the model's manifest collision (box or none). cap: packs.props
    record prop { model: asset, texture: option<asset>, pos: vec3, rot: quat, scale: f32, collide: bool }
    spawn-prop: func(p: prop) -> result<u64, error>;
    move-prop: func(id: u64, pos: vec3, rot: quat, scale: f32) -> result<_, error>;
    remove-prop: func(id: u64);

    /// A pack image as an item cell's icon in this plugin's open window. cap: ui.send
    cell-icon: func(to: entity-id, window: string, cell: string, image: asset) -> result<_, error>;
}
```

- **Capabilities:** `packs.audio`, `packs.props` join `CAPABILITIES` (`manifest.rs:133-164`),
  granted by the owner as today (`plugins.md:1092-1104`). `cell-icon` rides `ui.send`.
- **Errors:** unknown asset or wrong kind → `invalid`; no pack loaded → `unavailable`; caps
  exceeded → `invalid` with the cap, as beacons do (`crates/server/src/plugins/ctx.rs:480-485`).
- **Ownership:** props belong to the plugin that spawned them and are removed when it is disabled
  (the `despawn_on_unload` rule, `plugins.md:203-204`, defaults to true for props).
- **Not offered:** "does this player have the pack?" (a server could then punish declining an
  *optional* pack, which would make optional meaningless).

### 5.3 Without plugins: `pack.toml` placements

So a host with no plugin can still use a pack, `pack.toml` may also declare:

```toml
[[place]]                 # static props spawned at server start
model = "fair/carousel"
pos = [12.0, 3.5, -40.0]  # world metres
yaw = 90.0
collide = true

[[region_music]]          # replaces HL music while a player is in the region
region = "hogsmeade"
track = "fair/theme"
```

Both run on the same server code paths and messages as the plugin calls.

### 5.4 Protocol changes (`PROTOCOL_ID` 003c → 003d, `crates/shared/src/net.rs:58`)

All in a new `crates/shared/src/packs.rs`, registered in `ProtocolPlugin` beside the plugin UI
messages (`net.rs:805-812`) on `ReliableChannel` (`net.rs:733-737`).

| Change | Direction | Contents |
|---|---|---|
| `PackSync { sha256: [u8; 32] }` (new message) | S→C, once at join | The manifest hash (§3.4) |
| `PackAudio` (new message) | S→C | `Play { handle: u32, sound: u16, at: Option<Vec3>, follow: Option<u64>, volume_db, pitch, max_distance, looped }`, `Stop { handle, fade_ms }`, `Music { track: Option<u16>, fade_ms, looped }` |
| `PackProp` (new replicated component, `.replicate()` like `net.rs:814-838`) | S→C | `model: u16`, `texture: Option<u16>`, `pos: Vec3`, `rot: Quat`, `scale: f32`, `bounds: (Vec3, Vec3)`, `collide: bool` |
| `PatchOp::SetIcon { cell: String, image: u16 }` (appended, `crates/shared/src/plugin_ui.rs:97-107`) | S→C | Pack icon for a cell |
| `ServerInfo.pack` (JSON, §3.2) | HTTPS | not netcode |
| `ConnectRequest.pack: Option<String>` (JSON, §4.2) | HTTPS | not netcode |

Props are ordinary replicated entities in the region rooms (`crates/server/src/main.rs:847`),
with distance relevance as bodies have (`crates/server/src/netstate.rs:14-18`) at
`packs.prop_relevance_m`. `bounds` and `collide` travel in the component, so a client without the
pack still gets the right box and the right collision.

### 5.5 Collision

Server-authoritative: the server inserts a static box collider from the model's validated bounds
(scaled) when `collide` is set. The client inserts the same box for its own movement prediction,
from the replicated `bounds`, never from its own copy of the mesh, so prediction and server agree
whether or not the pack loaded. v1 has `box` and `none`; triangle-mesh collision is later.

### 5.6 Fallbacks (what a client without the pack sees)

| Use | Fallback |
|---|---|
| Prop | A plain grey box of `bounds`, same transform, same collision |
| Prop texture | The model's own textures (or the grey box) |
| Sound | Silence |
| Music | HL's own music keeps playing |
| Cell icon | The cell's normal HL item icon (`hlui/vendor.rs:944-947`) |

So a server can't make safety or visibility depend on the pack: every collidable thing is visible
as a box, and text in windows stays text.

### 5.7 Quantity limits (server-side and client-side; the client enforces regardless)

| Limit | Value |
|---|---|
| Props per server (server) | 4096 |
| Prop spawn/move/remove (server, per plugin) | 200 ops/s |
| Sound starts per player (server) | 20/s |
| Live pack voices (client) | 16; the oldest-farthest stops first |
| Music streams (client) | 1 |
| Cell icons per window (client) | `WINDOW_CELLS` (`plugin_ui.rs:24`) |

---

## 6. Runtime budgets

Fixed client-side budgets, applied every 250 ms with 10 % hysteresis. Admission is deterministic:
props sorted by distance to the camera, ties by entity id, admitted until any budget is full.
Everything not admitted shows its fallback box (cheap, shared mesh) or nothing past the relevance
range.

| Budget | Value | Degradation |
|---|---|---|
| Props drawn | 1024 | Farthest become boxes |
| Triangles from pack models | 1.5 M | Farthest become boxes |
| Draw primitives | 2048 | Farthest become boxes |
| Resident models | 256 | LRU unload of models with no admitted prop |
| Pack texture VRAM (incl. mips) | min(512 MiB, 15 % of `vram::pool_cap`, `crates/client/src/render/vram.rs:840`) | Farthest props lose textures (base colour factor only) |
| Pack mesh memory | 192 MiB | Farthest become boxes |
| Decoded sound PCM in RAM | 256 MiB | LRU unload; replay reloads from cache |
| Audio voices | 16 + 1 music | Oldest-farthest stopped |

- **VRAM pressure.** When the live budget is exceeded (`vram.rs:9-12`), pack content degrades
  first: the pack texture budget halves (down to 64 MiB) before the HL texture pool is cut, and grows
  back with the pool's ramp (`vram.rs:142`). Pack textures and meshes are counted in their own
  stats, beside `GpuImageStats` (`vram.rs:197`).
- **Streaming.** Pack assets are not `texstream` assets: they upload whole (with client-made mips)
  when admitted and unload when dropped. Upload is rate-limited to 32 MiB per frame-second so
  admission bursts don't hitch.
- **Shared meshes.** Every prop of one model shares one `Mesh` and material handle, so Bevy batches
  them.

---

## 7. Server host workflow

### 7.1 Files

```
server/
  packs/
    fair/
      pack.toml
      models/carousel.glb
      sounds/bell.ogg
      music/theme.ogg
      images/ticket.png
```

- The folder decides the kind (`models/`, `sounds/`, `music/`, `images/`); the logical name is the
  path below it without the extension (`sounds/bell.ogg` → `bell`; `models/fair/carousel.glb` →
  `fair/carousel`). A name that breaks the grammar is rejected with the rule printed.
- `pack.toml`:

```toml
[pack]
id = "hogsmeade-fair"
version = "1.2.0"

[models."fair/carousel"]   # per-asset options (optional)
collision = "box"          # box | none (default none)
```

- Only regular files directly reachable inside the pack folder are read: no symlinks or junctions,
  no `..`, no absolute paths, each path checked after canonicalising to lie under the folder.
  Other files (`.blend`, `.txt`) are ignored with a warning.

### 7.2 `openhl-server pack check [<dir>]`

A subcommand beside `props dump` (`crates/server/src/main.rs:712-718`). It runs the **same**
`packs` validator the client runs, including the disarm, and prints one line per file:

```
ok      models/fair/carousel.glb   fair/carousel   model   4.0 MiB  18 402 tris  box 6.2×6.4×6.2 m
reject  images/poster.png          poster          image   APNG (acTL chunk): animated PNG is not allowed
reject  music/theme.ogg            theme           music   612.4 s: music is at most 600 s
warn    models/stall.glb           stall           model   ignored extension KHR_materials_specular
2 rejected · 41 ok · 88.4 MiB
```

Exit code 1 on any rejection. `--canonical <out>` writes the disarmed forms so a host can preview
exactly what players get.

### 7.3 At server start, and properties

At start the server runs the same check on `packs/<packs.pack>/`, hashes every file, builds and
sorts the manifest, and keeps an in-memory table of hash → (path, size, mtime). Any rejected file →
no pack is served, with each reason logged. New `packs.*` properties (generated into
`docs/properties/packs.md` by `props dump`, `docs/properties/README.md:3`):

| Key | Type | Default | Reload | Description |
|---|---|---|---|---|
| `packs.pack` | string | `""` | restart | The pack folder under `packs/` to serve. Empty: none. |
| `packs.required` | bool | `false` | restart | Players must load the pack to join. |
| `packs.max_downloads` | u32 | `16` | restart | Blob downloads served at once. |
| `packs.prop_relevance_m` | f32 | `120.0` | live | Clients receive props within this distance. |

### 7.4 What the docs tell hosts (licences)

A new "Custom content" section in `docs/legal/SERVER-HOSTS.md` (after "Good faith",
`docs/legal/SERVER-HOSTS.md:47-51`), and one line in the plugin guide:

- Ship only what you have the right to distribute (made by you, licensed to you, or under a licence
  that allows redistribution); keep its licence and credits in your listing.
- **No Hogwarts Legacy assets, and no assets extracted or converted from any game.** That is
  already "distributes game files" under the existing policy: the server can be removed from the
  public list or blocked (`docs/legal/TERMS.md:39-50`, `SERVER-HOSTS.md:49-51`), and players who
  have played on it can report it.
- Content must be legal where you and your players are; you answer for what you serve.
- `TERMS.md` "Community servers" gains: "Servers may send custom content (models, images, sounds,
  music). You choose whether to download it." `PRIVACY.md` gains: pack downloads go only to the
  server you join; nothing goes to OpenHL or third parties.

---

## 8. Shared validator

### 8.1 Crate

`crates/packs` (crate `packs`), used by the client and the server. No Bevy, no I/O except through
the caller's buffers, `#![forbid(unsafe_code)]`. Dependencies, all already locked: `png`,
`symphonia-core` + `symphonia-codec-vorbis`, `serde`, `serde_json`, `sha2`, `toml` (server
manifest only, behind feature `host`). As implemented (`crates/packs/README.md`):

```rust
pub const DISARM_VERSION: u16 = 1;
pub enum Kind { Image, Sound, Music, Model }
pub struct Canonical { pub kind: Kind, pub bytes: Vec<u8>, pub info: Info }  // Info: dims, frames, tris, bounds
pub struct Reject { pub rule: Rule, pub detail: String }                     // Rule::id(): stable id; Display "<detail> [<id>]"

pub fn disarm(kind: Kind, original: &[u8], limits: &Limits, deadline: &Deadline) -> Result<Canonical, Reject>;
pub fn load_canonical(kind: Kind, record: &[u8], limits: &Limits) -> Result<Loaded, Reject>;   // cache read path
pub fn validate_with_panic_guard<T>(f: impl FnOnce() -> Result<T, Reject>) -> Result<T, Reject>;
pub fn cache_key(kind: Kind, original_sha256: &[u8; 32]) -> [u8; 32];
pub mod manifest { pub fn parse(json: &[u8], limits: &Limits) -> Result<Manifest, Reject>; pub fn valid_name(s: &str) -> bool; /* Manifest::build */ }
#[cfg(feature = "host")] pub mod host { pub fn parse_pack_toml(..); pub fn asset_path(rel: &str) -> ..; }  // the folder walk stays in the server
```

The cache index and file handling (§3.3) stay in the client: the crate does no I/O.

`disarm` is pure (bytes in, bytes out), so moving it into a helper process later (§9.2) changes
the caller only.

### 8.2 Tests

- **Malicious corpus** (`crates/packs/tests/corpus/<kind>/`, each file named for the rule it must
  trip; a test asserts every file is rejected with exactly that rule and never panics):
  - PNG: truncated at each chunk; 65535×65535 IHDR in a 100-byte file; IDAT inflate bomb; APNG;
    CRC errors; trailing bytes after IEND; PNG+ZIP and PNG+GLB polyglots. (Huge zTXt/iCCP are
    accepted, skipped unread and stripped, per §1.2; the test asserts they are never inflated.)
  - Ogg/Vorbis: truncated pages; bad CRC; chained streams (second BOS); two interleaved serials;
    absurd blocksize exponents; 8 channels; 1 Hz and 384 kHz rates; a granule claiming 10 hours;
    a 1 MB comment header; junk between pages; a setup header with oversized codebooks.
  - GLB: header length ≠ file size; extra chunk; JSON nesting 10 000 deep (rejected by a byte-level
    depth scan, limit 32, before serde: serde_json skips unknown fields without recursing, so its
    limit of 128 never fires there, which the implementation's test showed); node cycle; node depth 17; index out of range; accessor past its
    view; stride 0 and 256; NaN/inf positions; sparse accessor; `uri` on a buffer; `data:` URI
    image; JPEG image in a bufferView; PNG image over the limits; Draco in `extensionsRequired`;
    skin and animation present; 250 001 triangles via node instancing of a small mesh.
  - Manifest: unknown keys; name grammar breaks (`..`, `/` leading, upper case, 33-char segment,
    `con`, NUL); duplicate names; duplicate hashes with different kinds; 1025 entries; sizes
    summing past 2 GiB.
- **Round-trip property tests** with `arbitrary` (1.4.2, already in the lock; no `proptest`):
  random valid PNG/GLB/Vorbis built in-test → `disarm` → `load_canonical` is the identity on
  pixels, PCM and geometry; `disarm(load(disarm(x)))` is byte-identical (canonical forms are
  fixed points).
- **Fuzzing:** `crates/packs/fuzz/` as its own workspace (like `plugins/`, excluded from the main
  build), `cargo fuzz` targets `fuzz_png`, `fuzz_ogg`, `fuzz_glb`, `fuzz_manifest`,
  `fuzz_canonical` (the cache read path), seeded from the corpus. Invariant: never panic, never
  allocate past 2× the declared limit (a counting allocator in the harness), always finish in 5 s.
  Crashes become corpus files.
- **CI:** the existing test job gains `-p packs` (`.github/workflows/ci.yml:47`). A new job
  `packs-fuzz` (ubuntu, nightly toolchain) runs each target for 120 s on changes under
  `crates/packs/` and nightly for 30 min, uploading any crash as an artifact. `cargo audit` already
  covers the decoders.

---

## 9. Threats and answers

### 9.1 Table

| Threat | Mechanism here | Residual risk |
|---|---|---|
| Malicious file exploits a decoder (RCE) | Four formats only; pure-Rust decoders, no FFI; `forbid(unsafe_code)` in our code; strict structure checks before decode; only client-built bytes reach the GPU, audio device and cache; nothing goes to `bevy_image`/`bevy_gltf`/`ktx2` | A memory-safety bug inside a decoder's own `unsafe` (measured, §1.1). For music, packets that passed symphonia once are decoded by symphonia again (same code, same result). |
| Decoder panic | `catch_unwind` on the worker; the asset is rejected | Stack overflow and allocation failure abort; prevented by iterative walks, serde_json's depth limit and pre-allocation size checks, and fuzzed. |
| Resource exhaustion (bombs, CPU, RAM, disk, VRAM) | Declared sizes checked before allocation; decoded output counted against caps while decoding; no compressed mesh formats; per-asset 30 s deadline; 1 worker thread at low priority; download caps enforced while streaming; cache LRU cap; runtime budgets (§6) | A decode loop that never returns keeps burning one core after its deadline (a thread can't be killed). The helper process (§9.2) fixes this. |
| Path traversal | The client names files by hash; the server resolves blobs by hash from a table built at start; pack paths canonicalised and symlinks refused | None known. |
| Cache poisoning across servers | Cache key = hash of the original bytes + kind + `DISARM_VERSION`; every blob verified against the manifest's SHA-256; disarmed hash verified on every load | Needs a SHA-256 second preimage. |
| Tracking players via downloads | Downloads only after the player chose to join; only from that server, over its pinned TLS; no Bearer; no third-party hosts; fetch-once-per-server defeats cache probing | The server sees the downloader's IP, which it has anyway once they join. |
| Offensive or illegal content | Content shows only on that server; consent prompt with "Never"; report and delisting (`TERMS.md:44-50`); "Clear downloaded content" | Images and audio a player agreed to download sit in their cache until evicted or cleared; OpenHL can't inspect content. Stated in TERMS. |
| Copyright | Host terms (§7.4); delisting of servers distributing game files | Enforcement is after the fact. |
| Pack imitates launcher or system UI | Pack images appear only as item-cell icons inside plugin windows (which carry the server's mark and never cover core screens, `plugins.md:1433-1454`); never in the launcher, loading screen, account screens or notices; no fonts; no stock-UI overrides | A server can draw a convincing picture inside its own window; it can't place it anywhere privileged. |
| Server swaps the pack mid-session | Pack fixed at server start; `PackSync` binds the session to the manifest hash; every blob hash-checked; a changed `PackSync` → fallbacks | None within a session. |
| Downgrade of validator versions | The validator is compiled into the client; the server's `validator` field is informational; bumping `DISARM_VERSION` (on any rule tightening or decoder fix) invalidates every older canonical file in the cache | An old client keeps its old rules; only updating fixes that (as for any client bug). |
| Required pack used to force downloads | Required only gates joining, after the size is shown; fallbacks remain | A player who wants that server must download its pack or not play there, as on Minecraft. |
| Blob downloads starve the server | Separate download connection cap, per-IP cap and bucket; slow connections dropped (§3.2) | Bandwidth flooding by many IPs (out of scope, `SECURITY.md` "flooding"). |
| Existing banner path | The server banner reaches Bevy's image decoder with a magic-byte check only (`auth/listing.rs:103-105`, `launcher/shell.rs:1305-1306`) | Not this design's change; flagged for the security review. Recommended: route banners through `packs::image` (PNG only). |

### 9.2 In-process vs helper process

| | In-process worker (pure Rust, `catch_unwind`) | Helper process (`openhl pack-disarm`, job object, restricted token) |
|---|---|---|
| Memory-corruption containment | None beyond Rust's safety | A compromised decoder holds a low-integrity, no-network, no-file-write process |
| Runaway CPU / memory | Pre-checks; a stuck thread can't be killed | Job object caps memory and CPU time; kill on deadline |
| Cost | ~0 | Windows job object + restricted token or AppContainer, stdin/stdout framing, Linux/macOS equivalents, a second code path to test |

**Recommendation: in-process for v1, helper process as the first hardening step after it.** The
four decoders are memory-safe Rust and `disarm` is a pure function, so v1 ships in days; the
helper changes only the caller (pipe bytes in, canonical bytes out) and removes the two honest
residuals above (decoder `unsafe`, unkillable loops).

---

## 10. Phasing

### 10.1 v1 scope

Custom music and sounds, static props with textures and optional box collision, pack icons in
plugin window cells, `pack.toml` placements and region music, consent prompt, cache, budgets,
`pack check`, the plugin `packs` interface.

**Later:** helper-process decoding; stock-content overrides (allow-listed slots); skinned and
animated models; triangle-mesh collision; lights; custom item icons in the inventory (with
`content.items`, `plugins.md:1616`); multiple packs per server; hot reload of a pack; CDN mirrors;
images in free plugin windows once `window`/`image` widgets exist (`plugins.md:1397-1398`).

### 10.2 Implementation plan (in order)

| # | Work | Files | Effort |
|---|---|---|---|
| 1 | Validator: limits, name grammar, manifest, PNG, strict Ogg walk + Vorbis decode/PCM/remux, GLB reader + accessor rebuild + `OHLM`, canonical loaders | new `crates/packs/` (`lib.rs`, `limits.rs`, `manifest.rs`, `image.rs`, `ogg.rs`, `audio.rs`, `model.rs`, `canon.rs`); root `Cargo.toml` members | 2 d |
| 2 | Corpus, property tests, fuzz workspace, CI | `crates/packs/tests/`, `crates/packs/fuzz/`, `.github/workflows/ci.yml` | 0.5 d (parallel with 3) |
| 3 | Server: `packs` property group, folder scan, manifest build, `pack check`, `/v1/pack` + blob streaming + download limiter, `ServerInfo.pack`, `ConnectRequest.pack` check, `PackSync` at join | new `crates/server/src/packs.rs`; `auth/http.rs`, `auth/limit.rs`, `main.rs`, `props_cfg.rs`; `crates/shared/src/account.rs` | 1.5 d |
| 4 | Protocol: `shared::packs` (`PackSync`, `PackAudio`, `PackProp`), `PatchOp::SetIcon`, `PROTOCOL_ID` 003d, `AccountClient::download` | new `crates/shared/src/packs.rs`; `net.rs`, `plugin_ui.rs`, `account.rs`, `lib.rs` | 0.5 d |
| 5 | Client fetch + cache + consent: setting, prompt, server-list size, download workers, disarm worker, cache index/LRU, loading-screen line and 20 s gate, failure lines, "Clear downloaded content" | new `crates/client/src/packs/{mod,fetch,cache}.rs`; `launcher/settings.rs`, `launcher/servers.rs`, `launcher/shell.rs`, `launcher/flow.rs`, `loadscreen.rs`, `hlui/settings.rs` | 2 d |
| 6 | Client runtime: props (mesh/material build, fallback box, mirrored collider, budgets), pack audio (sfx tracks, music takeover of the HL engine), cell icons | new `crates/client/src/packs/{props,audio}.rs`; `sfx/mod.rs`, `audio/mod.rs`, `hlui/plugin.rs`, `render/vram.rs` | 2 d |
| 7 | Server runtime + plugins: prop entities and colliders, `[[place]]`, `[[region_music]]`, `packs` WIT + linker probe, host impl, capabilities, SDK feature `packs`, an sdk-examples demo | `crates/plugin-api/wit-packs/packs.wit`; `crates/plugin-host/src/{lib,manifest}.rs`; `crates/server/src/plugins/{ctx,mod}.rs`, `crates/server/src/packs.rs`; `plugins/openhl-plugin-sdk/src/lib.rs`, `plugins/sdk-examples/` | 1.5 d |
| 8 | Docs: author guide section, generated `docs/properties/packs.md`, `SERVER-HOSTS.md`, `TERMS.md`, `PRIVACY.md`, `SECURITY.md` scope ("the client's handling of content packs"), a superseded note in `plugins.md` §14/§15 | `docs/` | 0.5 d |

About 10 agent-days in total; with two agents (validator + server, then client) about 5 calendar
days. Steps 1-2 gate everything; 3-4 and 5 can overlap once `shared::packs` is merged.

### 10.3 Every interface change, in one list

- **Netcode** (`PROTOCOL_ID` 003c → 003d): new `PackSync`, `PackAudio`, replicated `PackProp`;
  `PatchOp::SetIcon` appended.
- **HTTPS API:** new `GET /v1/pack`, `GET /v1/pack/<sha256>`; `ServerInfo.pack`;
  `ConnectRequest.pack`; new 409 "needs its custom content".
- **WIT:** new package `openhl:packs@0.1.0`; `openhl:plugin@0.1.0` unchanged.
- **Capabilities:** `packs.audio`, `packs.props`.
- **Properties:** `packs.pack`, `packs.required`, `packs.max_downloads`, `packs.prop_relevance_m`.
- **Client settings:** `custom_content`; per-server remembered answers; `packs/index.json`.
- **Server files:** `packs/<id>/pack.toml` and the four kind folders.

---

## 11. Open questions for the owner

| # | Question | Recommendation |
|---|---|---|
| 1 | This reverses "no asset bytes cross the wire" (`plugins.md:1600-1611`). Approve? | Yes, for these four kinds only. |
| 2 | Allow required packs? | Yes, gating the join only; fallbacks stay. |
| 3 | Share the cache across servers? | Store once, fetch once per server (privacy over bandwidth). |
| 4 | External CDNs? | No in v1. |
| 5 | Stock-content overrides? | Later, allow-listed slots only, never UI. |
| 6 | Decode in-process or in a helper process? | In-process for v1, helper process next. |
| 7 | Default caps: Always without prompt up to 1 GiB, cache 4 GiB? | Yes. |
| 8 | Show the pack size in the server list? | Yes, in the detail panel; no extra label. |

---

## 12. As built (2026-12-01)

Where the implementation differs from the sections above, the safer option was taken:

| Section | As built |
|---|---|
| §3.2 client | A downloading file is held **in memory** (at most 4 downloads plus 2 waiting for the disarm worker), never written to disk before disarm; the one resume (`Range: bytes=N-`) happens inside the same download. Server code: `crates/server/src/packs.rs`; client: `crates/client/src/packs/{mod,fetch,cache,world}.rs`; `AccountClient::download` / `pack_manifest` in `shared::account`. |
| §3.2 server | Only `Range: bytes=N-` is accepted (anything else is 416). The rate limit is decided once the request line is read: `/v1/pack/<hash>` spends the pack's own bucket and gives its sign-in connection slot back, everything else the sign-in bucket (a request that never reaches its path still costs a sign-in token). `--packs <dir>` sets the packs folder. |
| §3.3 | `index.json` also keeps the per-server prompt answers. |
| §4.3 | The prompt is the launcher's modal (title = server name, `Custom content · 84 MB`). A required pack whose manifest can't be read stops the join with `Couldn't download server content.`; a file that fails mid-download falls back (no toast yet; the reason is logged). The **Custom content** control and **Clear downloaded content** sit in Settings (Graphics tab). |
| §5.3 | `[[region_music]]` `region` is a world.json region key (case-insensitive), matched against the region the server has the player in. |
| §5.4 | `PackAudio::Play.follow` is a player id (as plugin beacons). Prop relevance uses the netstate distance bit, `packs.prop_relevance_m` with 10 % hysteresis, at 4 Hz. |
| §5.2 | The probe passed: one wasmtime 49 linker carries `openhl:plugin@0.1.0` and `openhl:packs/packs`; `plugin-host` binds `world plugin-packs` with `with: { "openhl:plugin": ... }`, so the 0.1 types are shared. The SDK's feature `packs` builds against `plugin-packs`; the sample `plugins/pack-demo` is its own cargo workspace so feature unification never gives other plugins the packs world. |
| §6 | Not built: the 32 MiB per frame-second upload rate limit (pack textures upload when admitted). A model's textures and mesh memory count once, at its nearest prop. |
| §7.2 | `--canonical` writes images as `.png`, music as `.ogg`, sounds as 16-bit `.wav` (for listening) and models as their `OHLM` record. |
