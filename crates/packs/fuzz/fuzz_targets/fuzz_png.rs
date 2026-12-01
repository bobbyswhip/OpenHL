// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_main]

use libfuzzer_sys::fuzz_target;
use packs::{Deadline, Kind, Limits, disarm, load_canonical};

// Never panic; anything accepted loads back from its canonical record and is a fixed point.
fuzz_target!(|data: &[u8]| {
    let l = Limits::DEFAULT;
    if let Ok(c) = disarm(Kind::Image, data, &l, &Deadline::none()) {
        load_canonical(Kind::Image, &c.bytes, &l).expect("canonical image loads");
        let again = disarm(Kind::Image, c.payload(), &l, &Deadline::none()).expect("canonical image re-disarms");
        assert_eq!(again.bytes, c.bytes);
    }
});
