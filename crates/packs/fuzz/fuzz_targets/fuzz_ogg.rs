// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_main]

use libfuzzer_sys::fuzz_target;
use packs::{Deadline, Kind, Limits, disarm, load_canonical};

// The same bytes as a sound (full decode to PCM) and as music (decode + remux).
fuzz_target!(|data: &[u8]| {
    let l = Limits::DEFAULT;
    if let Ok(c) = disarm(Kind::Sound, data, &l, &Deadline::none()) {
        load_canonical(Kind::Sound, &c.bytes, &l).expect("canonical sound loads");
    }
    if let Ok(c) = disarm(Kind::Music, data, &l, &Deadline::none()) {
        load_canonical(Kind::Music, &c.bytes, &l).expect("canonical music loads");
        let again = disarm(Kind::Music, c.payload(), &l, &Deadline::none()).expect("canonical music re-disarms");
        assert_eq!(again.bytes, c.bytes);
    }
});
