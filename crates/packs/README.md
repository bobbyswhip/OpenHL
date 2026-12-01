# packs

The validator and content disarm for server content packs, shared by the client and the server
(`docs/design/content-packs.md`). Bytes in, canonical bytes out: no I/O, no Bevy,
`#![forbid(unsafe_code)]`.

## Allow-list

| Kind | Format | Decoder |
|---|---|---|
| `image` | PNG (any colour type and depth, interlaced allowed, no APNG) | `png` 0.18, behind our own chunk walk |
| `sound` | Ogg Vorbis | `symphonia-codec-vorbis` 0.6, behind our own page walk and header checks |
| `music` | Ogg Vorbis | same |
| `model` | binary glTF 2.0 (`.glb`), static props | our GLB reader + serde structs over `serde_json` |

Every format starts at byte 0 and ends at its last structure; trailing bytes and polyglots are
rejected.

## Limits (`Limits::DEFAULT`)

| | |
|---|---|
| image | file 8 MiB, 1..=2048 px per side, 4 Mpx |
| sound | file 4 MiB, 30 s, 1-2 channels, 22050 / 24000 / 32000 / 44100 / 48000 Hz |
| music | file 16 MiB, 600 s, channels and rates as sound |
| Ogg | packet 64 KiB, comment header 64 KiB, codebooks 1 M entries and 4 M VQ values in total |
| model | file 32 MiB, JSON 2 MiB and 32 levels deep, 512 nodes, depth 16, 128 meshes, 128 primitives after instancing, 250 000 vertices and 250 000 triangles after instancing, 32 materials / textures / samplers, 8 images and 16 Mpx together, 4096 accessors / buffer views, 1 048 576 elements per accessor, positions within +-128 m, UVs within +-1024, node scale <= 1000 |
| manifest | 256 KiB, 1024 entries, 2 GiB total, version <= 32 printable ASCII |
| time | 30 s per asset (`asset_deadline`, enforced through `Deadline`) |

## Canonical forms

Every record: `"OHLP"`, `DISARM_VERSION: u16`, kind `u8` (1 image, 2 sound, 3 music, 4 model),
reserved `u8`, payload length `u64`, then the payload. Little-endian.

| Kind | Payload |
|---|---|
| image | PNG written by this crate: IHDR (RGBA8, non-interlaced), one IDAT, IEND |
| sound | `rate u32, channels u8, frames u32`, interleaved `i16` |
| music | Ogg Vorbis written by this crate: rebuilt identification header, empty comment header (vendor `OpenHL`), the validated setup header, the validated packets re-paged with recomputed granules |
| model | `OHLM`: bounds, primitives (material, positions, normals, uv0, `u32` indices), materials (factors, alpha, texture slots), images as canonical image records; layout in `src/model.rs` |

Canonical forms are fixed points: `disarm(kind, payload)` of an image or music payload returns the
same record; `model::encode(load(record))` returns the same payload.

## Errors

`Reject { rule, detail }`. `rule.id()` is stable; `Display` is `"<detail> [<id>]"`, e.g.
`accessor 0 reads past the end of buffer view 0 [gltf.accessor]`. Hosts prefix the file name.

`file.too-large` `file.truncated` `file.trailing-bytes` `deadline` `panic` `canonical.header`
`png.signature` `png.chunk` `png.crc` `png.header` `png.dimensions` `png.apng` `png.critical-chunk`
`png.decode` `ogg.page` `ogg.crc` `ogg.stream` `ogg.not-vorbis` `ogg.packet-size` `vorbis.header`
`vorbis.channels` `vorbis.sample-rate` `vorbis.blocksize` `vorbis.setup` `vorbis.decode`
`vorbis.granule` `audio.duration` `glb.header` `glb.chunk` `gltf.json` `gltf.extension` `gltf.uri`
`gltf.unsupported` `gltf.limit` `gltf.index` `gltf.accessor` `gltf.buffer-view` `gltf.attribute`
`gltf.value` `gltf.node` `gltf.image` `gltf.material` `manifest.json` `manifest.field`
`manifest.id` `manifest.name` `manifest.order` `manifest.hash` `manifest.size` `manifest.limit`
`pack.path`

## Calling it

Run every call on one worker thread at below-normal priority, wrapped in the panic guard:

```rust
let limits = packs::Limits::DEFAULT;
let deadline = packs::Deadline::after(limits.asset_deadline).with_cancel(cancel.clone());
let canonical = packs::validate_with_panic_guard(|| packs::disarm(kind, &original, &limits, &deadline))?;
// cache: write canonical.bytes at packs::cache_key(kind, &original_sha256), extension kind.cache_ext()
let loaded = packs::validate_with_panic_guard(|| packs::load_canonical(kind, &record, &limits))?;
```

- **Client:** `manifest::parse` the downloaded manifest (index = position; skip
  `EntryKind::Unknown`); verify each blob's SHA-256 and size against its entry, `disarm` it, compare
  a model's `Info::Model.bounds` with the entry's `bounds`, store `canonical.bytes`, drop the
  original. At use: `load_canonical` -> `Loaded::Image` (RGBA8 rows for `Image::new`),
  `Loaded::Sound` (PCM for `StaticSoundData`), `Loaded::Music` (`ogg` bytes for
  `StreamingSoundData`), `Loaded::Model` (triangle lists in glTF axes, +Y up, metres).
- **Server** (feature `host`): walk the pack folder (no symlinks), map each relative path with
  `host::asset_path`, read `pack.toml` with `host::parse_pack_toml`, `disarm` every file (any
  rejection disables the pack; `Info` gives the `pack check` line, `ignored_extensions` the warn
  lines), then `manifest::Manifest::build(id, version, entries)` returns the manifest and the exact
  JSON to serve.

## Tests and fuzzing

`cargo test -p packs --features packs/host` builds every input at test time: valid samples of each
kind, the hostile corpus, and seeded mutation loops (20 000 per kind; `PACKS_MUTATIONS=<n>` for
more) under a counting allocator.

Fuzz targets (`fuzz_png`, `fuzz_ogg`, `fuzz_glb`, `fuzz_manifest`, `fuzz_canonical`) live in
`fuzz/`, a separate workspace. With nightly and `cargo install cargo-fuzz`:

```sh
cd crates/packs
cp ../../Cargo.lock fuzz/Cargo.lock   # same decoder versions as the shipped build
cargo +nightly fuzz run fuzz_png -- -max_total_time=120 -timeout=5 -malloc_limit_mb=256 -rss_limit_mb=1024
```

Any crash lands in `fuzz/artifacts/<target>/`; turn it into a test in `tests/`.
