// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_main]

use libfuzzer_sys::fuzz_target;
use packs::{Kind, Limits, load_canonical};

// The cache read path: the first byte picks the kind, the rest is the record.
fuzz_target!(|data: &[u8]| {
    let Some((&k, record)) = data.split_first() else { return };
    let kind = Kind::ALL[usize::from(k) % Kind::ALL.len()];
    let _ = load_canonical(kind, record, &Limits::DEFAULT);
});
