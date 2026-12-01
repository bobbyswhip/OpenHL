// SPDX-License-Identifier: AGPL-3.0-or-later
//! A bounds-checked cursor over untrusted bytes: every read is `get()`, never indexing.

use crate::{Reject, Rule, reject};

pub(crate) struct Cur<'a> {
    b: &'a [u8],
    pos: usize,
    /// The rule a short read is reported under.
    rule: Rule,
    what: &'static str,
}

impl<'a> Cur<'a> {
    pub fn new(b: &'a [u8], rule: Rule, what: &'static str) -> Cur<'a> {
        Cur { b, pos: 0, rule, what }
    }

    pub fn pos(&self) -> usize {
        self.pos
    }

    pub fn remaining(&self) -> usize {
        self.b.len().saturating_sub(self.pos)
    }

    pub fn is_empty(&self) -> bool {
        self.remaining() == 0
    }

    pub fn take(&mut self, n: usize) -> Result<&'a [u8], Reject> {
        let end = self.pos.checked_add(n);
        match end.and_then(|e| self.b.get(self.pos..e)) {
            Some(s) => {
                self.pos += n;
                Ok(s)
            }
            None => reject(self.rule, format!("{} ends early (needs {n} more bytes at offset {})", self.what, self.pos)),
        }
    }

    pub fn arr<const N: usize>(&mut self) -> Result<[u8; N], Reject> {
        let s = self.take(N)?;
        let mut a = [0u8; N];
        a.copy_from_slice(s);
        Ok(a)
    }

    pub fn u8(&mut self) -> Result<u8, Reject> {
        Ok(self.arr::<1>()?[0])
    }
    pub fn u16le(&mut self) -> Result<u16, Reject> {
        Ok(u16::from_le_bytes(self.arr()?))
    }
    pub fn u32le(&mut self) -> Result<u32, Reject> {
        Ok(u32::from_le_bytes(self.arr()?))
    }
    pub fn u64le(&mut self) -> Result<u64, Reject> {
        Ok(u64::from_le_bytes(self.arr()?))
    }
    pub fn u32be(&mut self) -> Result<u32, Reject> {
        Ok(u32::from_be_bytes(self.arr()?))
    }
    pub fn f32le(&mut self) -> Result<f32, Reject> {
        Ok(f32::from_le_bytes(self.arr()?))
    }

    /// Fails unless every byte was consumed.
    pub fn finish(&self, rule: Rule) -> Result<(), Reject> {
        if self.remaining() != 0 {
            return reject(rule, format!("{} has {} unexpected bytes after its end", self.what, self.remaining()));
        }
        Ok(())
    }
}

/// Little-endian writer helpers for canonical forms.
pub(crate) trait Put {
    fn put_u8(&mut self, v: u8);
    fn put_u32(&mut self, v: u32);
    fn put_u64(&mut self, v: u64);
    fn put_f32(&mut self, v: f32);
}

impl Put for Vec<u8> {
    fn put_u8(&mut self, v: u8) {
        self.push(v);
    }
    fn put_u32(&mut self, v: u32) {
        self.extend_from_slice(&v.to_le_bytes());
    }
    fn put_u64(&mut self, v: u64) {
        self.extend_from_slice(&v.to_le_bytes());
    }
    fn put_f32(&mut self, v: f32) {
        self.extend_from_slice(&v.to_le_bytes());
    }
}

/// True when JSON text never nests arrays/objects deeper than `max`. A plain byte scan run before
/// serde, so the limit holds even inside fields serde skips without recursing.
pub(crate) fn json_depth_ok(text: &[u8], max: u32) -> bool {
    let (mut depth, mut in_str, mut esc) = (0u32, false, false);
    for &b in text {
        if in_str {
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'[' | b'{' => {
                depth += 1;
                if depth > max {
                    return false;
                }
            }
            b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    true
}
