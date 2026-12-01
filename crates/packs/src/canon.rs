// SPDX-License-Identifier: AGPL-3.0-or-later
//! The canonical record (§2.1): a 16-byte header, then the kind's payload. Little-endian.
//!
//! ```text
//! 0  "OHLP"            magic
//! 4  u16               DISARM_VERSION
//! 6  u8                kind (1 image, 2 sound, 3 music, 4 model)
//! 7  u8                reserved, 0
//! 8  u64               payload length; the record ends exactly after it
//! ```

use crate::bytes::Cur;
use crate::{Kind, Reject, Rule, reject};

/// Bumped on any rule tightening, decoder fix or canonical-form change; every older cached
/// record is then rejected and rebuilt.
pub const DISARM_VERSION: u16 = 1;

pub const MAGIC: [u8; 4] = *b"OHLP";
pub const HEADER_LEN: usize = 16;

pub fn wrap(kind: Kind, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
    out.extend_from_slice(&MAGIC);
    out.extend_from_slice(&DISARM_VERSION.to_le_bytes());
    out.push(kind.code());
    out.push(0);
    out.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

/// Strictly checks a record's header and returns its payload.
pub fn unwrap(kind: Kind, record: &[u8]) -> Result<&[u8], Reject> {
    let mut c = Cur::new(record, Rule::CanonicalHeader, "canonical record");
    if c.arr::<4>()? != MAGIC {
        return reject(Rule::CanonicalHeader, "canonical record: bad magic");
    }
    let version = c.u16le()?;
    if version != DISARM_VERSION {
        return reject(Rule::CanonicalHeader, format!("canonical record: disarm version {version}, this build writes {DISARM_VERSION}"));
    }
    let code = c.u8()?;
    if code != kind.code() {
        return reject(Rule::CanonicalHeader, format!("canonical record: kind byte {code}, expected {} ({kind})", kind.code()));
    }
    if c.u8()? != 0 {
        return reject(Rule::CanonicalHeader, "canonical record: reserved byte is not 0");
    }
    let len = c.u64le()?;
    if len != c.remaining() as u64 {
        return reject(Rule::CanonicalHeader, format!("canonical record: header says {len} payload bytes, the record has {}", c.remaining()));
    }
    c.take(c.remaining())
}
