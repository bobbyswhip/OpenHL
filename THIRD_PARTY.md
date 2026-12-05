# Third-party notices

Crate dependencies (Cargo) carry their own license files. This file credits projects whose
*format knowledge* the runtime asset core (`crates/hlassets`, docs/design/runtime-assets.md)
was written against. Apart from the ACL / RTM headers below (vendored, MIT), no source file from
them is vendored or copied into this repository; the Rust readers are our own implementations, cross-checked against the references below and against
the real bytes of the game install. hlconv, the .NET reference converter mentioned below, is a
developer tool that is not part of this repository.

FModel (GPL-3.0) was **not** used or consulted.

## CUE4Parse (Apache-2.0)

<https://github.com/FabianFG/CUE4Parse>, reference snapshot b4e95441. Used as the reference for the
UE4.27 IoStore TOC/container layout, zen package summary / name batches / import-export maps,
tagged property serialization, `UTexture2D` platform data, `UStaticMesh` render data (including the
Hogwarts Legacy per-LOD and per-instance quirks), bulk data flags, and `FTransform` from a matrix.
Also the reference implementation behind hlconv (tools/hlconv), whose outputs `openhl assets verify`
compares against. The SFX runtime's Wwise HIRC reader (`crates/hlassets/src/wwise.rs`,
docs/design/sfx.md) was cross-checked against CUE4Parse's own `WwiseReader`/`Hierarchy` object
model via .NET reflection (field names/order only — no source read or copied) to confirm numeric
HIRC type ids and a few byte-layout details the public Wwise format write-ups leave ambiguous; the
Rust reader itself is an independent implementation, validated the same way the rest of this file
describes (cross-checked against the real bytes of the game install).

```
Licensed under the Apache License, Version 2.0 (the "License");
you may not use this file except in compliance with the License.
You may obtain a copy of the License at

    http://www.apache.org/licenses/LICENSE-2.0

Unless required by applicable law or agreed to in writing, software
distributed under the License is distributed on an "AS IS" BASIS,
WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
See the License for the specific language governing permissions and
limitations under the License.
```

CUE4Parse's own NOTICE lists the libraries it includes (UAssetAPI, DotNetZip, LZMA-SDK, …); none
of that material is used here.

## retoc (MIT)

<https://github.com/trumank/retoc>. Used as a second reference for the IoStore TOC (v3,
partitions, compressed-block encoding, chunk id layout) and the UE4.27 zen package header.

```
MIT License

Copyright (c) 2025 Truman Kilen and Archengius

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

## Block-compression decoding rules

`crates/hlassets/src/decode/bcn.rs` and `bc7.rs` are our own code. BC1/BC4 decoding follows the
rounding rules of the public-domain/MIT `bcdec` single-header library (the same rules AssetRipper's
decoder uses, which hlconv's imposter bake goes through) so baked textures match hlconv byte for byte;
the BC7 partition/anchor tables come from the Khronos Data Format / D3D BC7 specification.

## Oodle

No Oodle binary is shipped, fetched or loaded by default (docs/design/portability.md). Oodle
blocks are decoded by the **`oozextract`** crate (=0.5.5, <https://github.com/lvlvllvlvllvlvl/oozextract>),
a pure-Rust Kraken / Mermaid / Selkie / Leviathan decoder linked into `crates/oodle_shim`.

**Licence (owner decision 2026-10-08: GPL-3.0-or-later terms accepted).** `oozextract` is published on crates.io as **MIT**, but
its repository describes it as a "rust port of ooz", and powzix's `ooz`
(<https://github.com/powzix/ooz>) carries a **GPL-3.0-or-later** header in its sources
("Kraken Decompressor for Windows, Copyright (C) 2016, Powzix ... GNU General Public License ...
version 3"). A port is plausibly a derivative work, so the conservative reading is that the
client binary is then distributed under GPL-3.0 terms (everything else we link is MIT /
Apache-2.0 / ISC / BSD / MPL-2.0 / Zlib, all GPL-3.0-compatible; binkhelper is a separate
process and is not linked). Every open Oodle decoder found (`oozle`, GPL-3.0; `ooz-sys`;
`oozextract`) descends from `ooz`. The alternatives were a clean-room decoder of our own, or
the user-supplied DLL path below. **Decision:** the owner accepts GPL-3.0-or-later terms for
`oozextract` and the client binary it is linked into. The combined client is distributed under
AGPL-3.0-or-later, which is compatible (GPL-3.0 §13 / AGPL-3.0 §13). The vendored copy
(`vendor/oozextract/LICENSE`) carries the upstream MIT text plus this provenance note.

An Oodle core DLL is used only when the user points `OPENHL_OODLE` at one (dev cross-check);
`openhl assets oodle` compares it byte for byte with the built-in decoder. The SHA256 pinned
for that check is the one repak's `oodle_loader` (MIT/Apache-2.0) pins for Oodle 2.9.10.

## ACL — Animation Compression Library (MIT) and RTM — Realtime Math (MIT)

<https://github.com/nfrechette/acl> (ACL 2.1, commit 414689d5) and <https://github.com/nfrechette/rtm>
(commit d7982f2b), the pins hlconv's CUE4Parse-Natives build uses. Hogwarts Legacy's animations are
compressed with UE's ACL plugin, so `crates/hlassets` links ACL's header-only decompression natively:
the headers are vendored unmodified in `crates/hlassets/native/acl/includes` with their licences
(`native/acl/LICENSE-ACL`, `native/acl/LICENSE-RTM`), and `crates/hlassets/native/acl_bridge.cpp`
(ours) exposes the decode loop to Rust (`src/decode/acl.rs`), built by `crates/hlassets/build.rs`.
The bridge follows the behaviour of UE's ACL plugin and CUE4Parse-Natives (Apache-2.0,
`CUE4Parse-Natives/ACL`: bind-pose default sub-tracks, sample `i / rate` with nearest rounding, the
ACL 2.0 default-scale fix-up); no CUE4Parse-Natives source is copied.

```
MIT License

Copyright (c) 2017 Nicholas Frechette & Animation Compression Library contributors
Copyright (c) 2018 Nicholas Frechette (RTM)

Permission is hereby granted, free of charge, to any person obtaining a copy of this software and
associated documentation files (the "Software"), to deal in the Software without restriction,
including without limitation the rights to use, copy, modify, merge, publish, distribute,
sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions: The above copyright notice and this
permission notice shall be included in all copies or substantial portions of the Software.
THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND.
```

The skeletal mesh / skeleton / AnimSequence readers (`decode/skeletalmesh.rs`, `skeleton.rs`,
`anim.rs`, including UE's classic key codecs and `CompressedRichCurve` curves) are our own, written
against UE4.27's serialization with CUE4Parse (Apache-2.0, above) as the reference and checked
against hlconv's output (`openhl assets skelverify`).

## Patched crates: wgpu-core (MIT OR Apache-2.0) and bevy_render (MIT OR Apache-2.0)

`vendor/wgpu-core` (wgpu-core 29.0.4, <https://github.com/gfx-rs/wgpu>) and `vendor/bevy_render`
(bevy_render 0.19.1, <https://github.com/bevyengine/bevy>) are verbatim copies of the crates.io
releases, used through `[patch.crates-io]` in the root `Cargo.toml`, each with a small change
marked "OpenHL patch" (docs/design/render-performance.md): wgpu-core merges a bind group into a
render pass's usage scope once per pass; bevy_render's bindless slab limit is 8192. Each crate
keeps its own license files (`LICENSE.MIT` / `LICENSE.APACHE`, `LICENSE-MIT` / `LICENSE-APACHE`).

`vendor/bevy_camera`, `vendor/bevy_light`, `vendor/bevy_pbr`, `vendor/bevy_post_process`, `vendor/bevy_shader` (Bevy 0.19.1),
`vendor/gpu-allocator` (0.28.0, MIT OR Apache-2.0) and `vendor/oozextract` (0.5.5, see Oodle above)
are patched the same way. Each patch is described in the root `Cargo.toml` `[patch.crates-io]`
section and marked "OpenHL patch" or "OpenHL:" in the source.

**Our patches to every vendored Bevy / wgpu crate** (`vendor/bevy_camera`, `bevy_light`, `bevy_pbr`,
`bevy_post_process`, `bevy_render`, `bevy_shader`, `wgpu-core`) are licensed under the same terms as the crates
they patch, **MIT OR Apache-2.0**, so they can be upstreamed. They are not AGPL.

## Outfit font (SIL Open Font License 1.1)

The website (`site/`) uses Outfit, copyright 2021 The Outfit Project Authors
(<https://github.com/Outfitio/Outfit-Fonts>): unmodified Latin subsets in `site/src/fonts/`, with
the licence text in `site/src/fonts/OFL.txt`.

## flag-icons (MIT)

The website's country flags (`site/src/flags/*.svg`, the 4x3 set) are unmodified files from
flag-icons 7.6.0 by Panayiotis Lipiridis (<https://github.com/lipis/flag-icons>), with the licence
in `site/src/flags/LICENSE`. `site/src/flags/unknown.svg` is our own.

```
The MIT License (MIT)

Copyright (c) 2013 Panayiotis Lipiridis

Permission is hereby granted, free of charge, to any person obtaining a copy of
this software and associated documentation files (the "Software"), to deal in
the Software without restriction, including without limitation the rights to
use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies
of the Software, and to permit persons to whom the Software is furnished to do
so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

## country-flags (public domain)

The launcher's server-list flags (`assets/flags/<cc>.png`, 251 files, 100 px wide, about 250 KB in
all) are unmodified PNG renders from hampusborgos/country-flags
(<https://github.com/hampusborgos/country-flags>, `png100px/` at commit `ba2cf4101bf0`, the last
one that shipped PNGs). The project states that the flags are not under copyright protection since
flags are in the public domain (their use can be restricted otherwise, e.g. by national law). See
`assets/flags/LICENSE`.

## DB-IP country table (CC BY 4.0)

The server directory (`deploy/aws/`) bundles DB-IP's free IP-to-country table to pick a server's flag when the server
gives no country: IP Geolocation by DB-IP (<https://db-ip.com>), licensed under
[CC BY 4.0](https://creativecommons.org/licenses/by/4.0/). The Play pages credit it.

## Patched crates: lightyear_transport, lightyear_serde, lightyear_netcode (MIT OR Apache-2.0)

`vendor/lightyear_transport`, `vendor/lightyear_serde` and `vendor/lightyear_netcode` are copies of
the crates.io 0.30.1 releases of lightyear (<https://github.com/cBournhonesque/lightyear>, copyright
Charles Bournhonesque), used through `[patch.crates-io]` in the root `Cargo.toml`. They carry a
security fix marked "OpenHL:" (described there): bounded fragment reassembly, bounded collection
decoding and a netcode packet-prefix check, so a peer can no longer crash or exhaust the memory of
the other side. The published crates ship no licence files; `LICENSE-MIT` and `LICENSE-APACHE` in
each copy are the upstream repository's, from the commit the release was built from (`1352272`).
Our patches to these crates are licensed under the same terms, **MIT OR Apache-2.0**.
