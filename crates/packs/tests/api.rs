// SPDX-License-Identifier: AGPL-3.0-or-later
mod common;

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use common::*;
use packs::{Deadline, Kind, Limits, Rule, disarm, validate_with_panic_guard};

const L: Limits = Limits::DEFAULT;

#[test]
fn deadline_and_cancel_reject() {
    let expired = Deadline::after(Duration::ZERO);
    for (kind, bytes) in [(Kind::Image, png_rgba(2, 2)), (Kind::Sound, vorbis_file(&VorbisSpec::default())), (Kind::Model, triangle().build())] {
        assert_eq!(disarm(kind, &bytes, &L, &expired).unwrap_err().rule, Rule::Deadline);
    }
    let flag = Arc::new(AtomicBool::new(true));
    let cancelled = Deadline::after(Duration::from_secs(60)).with_cancel(flag);
    assert_eq!(disarm(Kind::Image, &png_rgba(2, 2), &L, &cancelled).unwrap_err().rule, Rule::Deadline);
    assert!(disarm(Kind::Image, &png_rgba(2, 2), &L, &Deadline::after(L.asset_deadline)).is_ok());
}

#[test]
fn panic_guard_maps_panics_to_rejections() {
    let r: Result<(), _> = validate_with_panic_guard(|| panic!("boom"));
    let e = r.unwrap_err();
    assert_eq!(e.rule, Rule::Panic);
    assert!(e.detail.contains("boom"));
    let ok = validate_with_panic_guard(|| disarm(Kind::Image, &png_rgba(1, 1), &L, &Deadline::none()));
    assert!(ok.is_ok());
}

#[test]
fn rule_ids_are_unique_and_display_carries_them() {
    let mut ids: Vec<&str> = Rule::ALL.iter().map(|r| r.id()).collect();
    let n = ids.len();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), n);
    let e = disarm(Kind::Image, b"nope", &L, &Deadline::none()).unwrap_err();
    assert_eq!(e.to_string(), format!("{} [png.signature]", e.detail));
}

#[test]
fn hashes_and_cache_keys() {
    let h = packs::sha256(b"abc");
    assert_eq!(packs::hex(&h), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    assert_eq!(packs::parse_sha256_hex(&packs::hex(&h)), Some(h));
    assert_eq!(packs::parse_sha256_hex(&packs::hex(&h).to_uppercase()), None);
    let a = packs::cache_key(Kind::Image, &h);
    assert_ne!(a, packs::cache_key(Kind::Model, &h));
    assert_ne!(a, packs::cache_key(Kind::Image, &packs::sha256(b"abd")));
    assert_eq!(a, packs::cache_key(Kind::Image, &h));
    for k in Kind::ALL {
        assert_eq!(Kind::from_code(k.code()), Some(k));
        assert_eq!(Kind::parse(k.as_str()), Some(k));
    }
    assert_eq!(Kind::Music.cache_ext(), "ogg");
}

#[test]
fn oversized_files_are_rejected_before_parsing() {
    for kind in Kind::ALL {
        let n = kind.file_max(&L) as usize + 1;
        assert_eq!(disarm(kind, &vec![0u8; n], &L, &Deadline::none()).unwrap_err().rule, Rule::FileTooLarge);
    }
}
