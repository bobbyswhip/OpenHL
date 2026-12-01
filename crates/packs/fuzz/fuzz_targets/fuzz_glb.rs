// SPDX-License-Identifier: AGPL-3.0-or-later
#![no_main]

use libfuzzer_sys::fuzz_target;
use packs::{Deadline, Kind, Limits, Loaded, disarm, load_canonical};

fuzz_target!(|data: &[u8]| {
    let l = Limits::DEFAULT;
    if let Ok(c) = disarm(Kind::Model, data, &l, &Deadline::none()) {
        let Ok(Loaded::Model(m)) = load_canonical(Kind::Model, &c.bytes, &l) else { panic!("canonical model does not load") };
        assert_eq!(packs::model::encode(&m).expect("encode"), c.payload());
    }
});
