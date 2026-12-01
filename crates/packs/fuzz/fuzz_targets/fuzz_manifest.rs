// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_main]

use libfuzzer_sys::fuzz_target;
use packs::Limits;
use packs::manifest::parse;

// Also `pack.toml` (host side): any accepted manifest re-serialises to an equal manifest.
fuzz_target!(|data: &[u8]| {
    let l = Limits::DEFAULT;
    if let Ok(m) = parse(data, &l) {
        assert_eq!(parse(&m.to_json(), &l).expect("canonical manifest parses"), m);
    }
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = packs::host::parse_pack_toml(text, &l);
        let _ = packs::host::asset_path(text);
    }
});
