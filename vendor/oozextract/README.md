

# oozextract

Open source Kraken / Mermaid / Selkie / Leviathan / LZNA / Bitknit decompressor

```
it's probably fuzz safe, you can trust the input if you like
```

## OpenHL patch

Verbatim copy of `oozextract` 0.5.5 from crates.io (MIT as published; a Rust port of powzix's
`ooz`, GPL-3.0-or-later — see the repository's THIRD_PARTY.md), used through `[patch.crates-io]`
in the root `Cargo.toml` as OpenHL's built-in Oodle decoder (docs/design/portability.md). Changes,
each marked "OpenHL patch", found by decoding every Oodle block of a Hogwarts Legacy install and
comparing with oo2core 2.9.10 (`openhl assets oodle --every 1`: 8 of 384,347 blocks failed before,
0 after):

- `src/ooz/mod.rs`: scratch / temp arenas are 0x6C000 bytes (C ooz's Kraken scratch size), not
  one 256 KiB block, and heap-allocated as slices.
- `src/decoder/pointer.rs`: u32 bit-reader loads that overrun the end of a quantum's input by up to
  3 bytes read zeros (C ooz reads the bytes beyond; they are never consumed); wide array writes /
  reads past a buffer's end drop / zero the overflow instead of panicking.
