//! Little-endian cursor over a byte slice (UE `FArchive` loading semantics).

use anyhow::{Result, bail, ensure};

#[derive(Clone)]
pub struct Reader<'a> {
    buf: &'a [u8],
    pub pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Reader { buf, pos: 0 }
    }
    pub fn at(buf: &'a [u8], pos: usize) -> Self {
        Reader { buf, pos }
    }
    pub fn buf(&self) -> &'a [u8] {
        self.buf
    }
    pub fn len(&self) -> usize {
        self.buf.len()
    }
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }
    pub fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }
    pub fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let Some(end) = self.pos.checked_add(n).filter(|&e| e <= self.buf.len()) else {
            bail!("read past end: {} + {n} > {}", self.pos, self.buf.len())
        };
        let s = &self.buf[self.pos..end];
        self.pos = end;
        Ok(s)
    }
    pub fn skip(&mut self, n: usize) -> Result<()> {
        self.take(n).map(|_| ())
    }
    pub fn seek(&mut self, pos: usize) -> Result<()> {
        ensure!(pos <= self.buf.len(), "seek past end: {pos} > {}", self.buf.len());
        self.pos = pos;
        Ok(())
    }
    pub fn arr<const N: usize>(&mut self) -> Result<[u8; N]> {
        Ok(self.take(N)?.try_into().unwrap())
    }
    pub fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    pub fn i8(&mut self) -> Result<i8> {
        Ok(self.u8()? as i8)
    }
    pub fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.arr()?))
    }
    pub fn i16(&mut self) -> Result<i16> {
        Ok(i16::from_le_bytes(self.arr()?))
    }
    pub fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.arr()?))
    }
    pub fn i32(&mut self) -> Result<i32> {
        Ok(i32::from_le_bytes(self.arr()?))
    }
    pub fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.arr()?))
    }
    pub fn i64(&mut self) -> Result<i64> {
        Ok(i64::from_le_bytes(self.arr()?))
    }
    pub fn f32(&mut self) -> Result<f32> {
        Ok(f32::from_le_bytes(self.arr()?))
    }
    pub fn f64(&mut self) -> Result<f64> {
        Ok(f64::from_le_bytes(self.arr()?))
    }
    /// UE `bool` in an archive: 4 bytes.
    pub fn bool32(&mut self) -> Result<bool> {
        let v = self.u32()?;
        ensure!(v <= 1, "bad bool value {v} at {}", self.pos - 4);
        Ok(v == 1)
    }
    pub fn vec3(&mut self) -> Result<[f32; 3]> {
        Ok([self.f32()?, self.f32()?, self.f32()?])
    }
    pub fn vec4(&mut self) -> Result<[f32; 4]> {
        Ok([self.f32()?, self.f32()?, self.f32()?, self.f32()?])
    }
    /// `TArray` element count, sanity-checked against the bytes left (`min_elem` bytes each).
    pub fn count(&mut self, min_elem: usize) -> Result<usize> {
        let n = self.i32()?;
        ensure!(n >= 0, "negative array count {n} at {}", self.pos - 4);
        let n = n as usize;
        ensure!(n.saturating_mul(min_elem) <= self.remaining(), "array count {n} exceeds data at {}", self.pos - 4);
        Ok(n)
    }
    /// `FString`: i32 length including NUL; negative = UTF-16.
    pub fn fstring(&mut self) -> Result<String> {
        let n = self.i32()?;
        if n == 0 {
            return Ok(String::new());
        }
        let mut s = if n > 0 {
            String::from_utf8_lossy(self.take(n as usize)?).into_owned()
        } else {
            let raw = self.take(n.unsigned_abs() as usize * 2)?;
            let units: Vec<u16> = raw.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
            String::from_utf16_lossy(&units)
        };
        if s.ends_with('\0') {
            s.pop();
        }
        Ok(s)
    }
    /// UE "bulk array": i32 element size, i32 count, then the data. Returns (element size, count, bytes).
    pub fn bulk_array(&mut self) -> Result<(usize, usize, &'a [u8])> {
        let size = self.i32()?;
        let count = self.i32()?;
        ensure!(size >= 0 && count >= 0, "bad bulk array header {size} x {count}");
        let bytes = self.take(size as usize * count as usize)?;
        Ok((size as usize, count as usize, bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::Reader;

    #[test]
    fn primitives_and_strings() {
        let mut b = vec![1u8, 0, 0, 0, 5, 0, 0, 0];
        b.extend_from_slice(b"abcd\0");
        b.extend_from_slice(&(-3i32).to_le_bytes());
        b.extend_from_slice(&[b'h', 0, b'i', 0, 0, 0]);
        let mut r = Reader::new(&b);
        assert!(r.bool32().unwrap());
        assert_eq!(r.fstring().unwrap(), "abcd");
        assert_eq!(r.fstring().unwrap(), "hi");
        assert_eq!(r.remaining(), 0);
        assert!(r.u8().is_err());
    }
}
